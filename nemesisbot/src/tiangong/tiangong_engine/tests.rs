//! 天工引擎单测（计划 §十二 B1 验收面）。
//!
//! 覆盖：清单/映射纯函数、状态机推进、meta round-trip + history cap、
//! 盘点 JSON 解析、全链 stub 流水线（伴生写入/分层综合/聚合消费）、
//! 保险丝停车 + 续跑、取消、调用器失效分臂（Absent→paused 不进 gap）、
//! 内容性失败重试 + 兜底轮恢复、estop 停车、诚实拒绝（未启用/共享
//! info_root/busy/未注册根）、截断注记、装配期 interrupted 标记。
//!
//! StubInvoker 按提示词角色分派回复（盘点员→盘点 JSON / 摘要员→摘要 /
//! 其余→综合 markdown），盘点回复从输入投影的 `D ` 行自动生成全纳入
//! 清单——stub 不需要理解语义，只验证引擎机械面的正确性。

use std::path::Path;
use std::time::{Duration, Instant};

use nemesis_agent::estop::EstopState;
use serde_json::json;
use tempfile::TempDir;
use tokio::sync::mpsc;

use super::*;

// ── StubInvoker ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StubMode {
    Auto,
    Absent,
}

#[derive(Default)]
struct StubInner {
    /// 预置盘点 JSON（None = 从投影 `D ` 行自动生成全纳入）。
    inventory_json: Option<String>,
    /// 自动盘点 JSON 生成时，路径含任一 needle 的目录置 include=false
    /// （模拟 LLM 对 vendor/构建目录的正确裁决——SCSDK 形态测试用）。
    exclude_needles: Vec<String>,
    /// path → 前 K 次摘要调用注入内容性失败（测重试 + 兜底轮）。
    fail_first_k: HashMap<String, usize>,
    /// 盘点角色前 K 次调用注入内容性失败（测 stall 停车 + resume 重跑盘点）。
    fail_inventory_first_k: usize,
    /// 盘点角色前 K 次调用返回非法 JSON 文本（测分片内重试 + 逐尝试留痕）。
    garbage_inventory_first_k: usize,
    /// 摘要角色前 K 次调用返回推脱/元话语文本（测输出校验弃置重试）。
    chatter_first_k: usize,
    /// 综合角色前 K 次调用注入内容性失败（测 stall 停车 + 断点续跑收口）。
    fail_synthesis_first_k: usize,
    /// (role, user prompt) 调用记录（断言材料拼装用）。
    calls: Vec<(String, String)>,
    /// 每次调用的墙钟延迟（busy 竞态确定性用）。
    delay_ms: u64,
    /// `model_name()` 返回值（Some = 留痕记真名；None = 调用器说不准）。
    model_name: Option<String>,
}

struct StubInvoker {
    mode: StubMode,
    inner: StdMutex<StubInner>,
}

fn role_of(system: &str) -> &'static str {
    if system.contains("盘点员") {
        "inventory"
    } else if system.contains("摘要员") {
        "summary"
    } else {
        "synthesis"
    }
}

fn auto_inventory_json(tree_user: &str, exclude_needles: &[String]) -> String {
    let mut dirs: Vec<serde_json::Value> = Vec::new();
    for line in tree_user.lines() {
        let Some(rest) = line.strip_prefix("D ") else {
            continue;
        };
        let p = rest.trim();
        if p.is_empty() {
            continue;
        }
        let include = !exclude_needles.iter().any(|n| p.contains(n.as_str()));
        dirs.push(json!({
            "path": p,
            "category": "code",
            "include": include,
            "reason": if include { "stub 自动纳入" } else { "stub 裁决：vendor/垃圾目录" }
        }));
    }
    serde_json::to_string(&json!({ "dirs": dirs })).unwrap()
}

fn extract_path(user: &str) -> Option<String> {
    let idx = user.find("文件路径：")?;
    let rest = &user[idx + "文件路径：".len()..];
    let end = rest.find('\n').unwrap_or(rest.len());
    Some(rest[..end].trim().to_string())
}

impl StubInvoker {
    fn auto() -> Self {
        Self {
            mode: StubMode::Auto,
            inner: StdMutex::new(StubInner::default()),
        }
    }

    fn absent() -> Self {
        Self {
            mode: StubMode::Absent,
            inner: StdMutex::new(StubInner::default()),
        }
    }

    fn delay_ms(self, ms: u64) -> Self {
        self.inner.lock().unwrap().delay_ms = ms;
        self
    }

    /// 自动盘点 JSON 里路径含 needle 的目录裁决为 include=false。
    fn exclude_dirs_containing(self, needle: &str) -> Self {
        self.inner
            .lock()
            .unwrap()
            .exclude_needles
            .push(needle.to_string());
        self
    }

    /// 盘点角色前 K 次调用返回非法 JSON（Ok 文本但解析必败）。
    fn garbage_inventory_first_k(self, k: usize) -> Self {
        self.inner.lock().unwrap().garbage_inventory_first_k = k;
        self
    }

    /// 摘要角色前 K 次调用返回推脱话术（输出校验测试用）。
    fn chatter_first_k(self, k: usize) -> Self {
        self.inner.lock().unwrap().chatter_first_k = k;
        self
    }

    fn fail_file_first_k(self, path: &str, k: usize) -> Self {
        self.inner
            .lock()
            .unwrap()
            .fail_first_k
            .insert(path.to_string(), k);
        self
    }

    fn fail_inventory_first_k(self, k: usize) -> Self {
        self.inner.lock().unwrap().fail_inventory_first_k = k;
        self
    }

    fn fail_synthesis_first_k(self, k: usize) -> Self {
        self.inner.lock().unwrap().fail_synthesis_first_k = k;
        self
    }

    /// 钉死 `model_name()`（留痕真名测试用）。
    fn with_model_name(self, name: &str) -> Self {
        self.inner.lock().unwrap().model_name = Some(name.to_string());
        self
    }

    fn arc(self) -> Arc<Self> {
        Arc::new(self)
    }

    fn calls(&self) -> Vec<(String, String)> {
        self.inner.lock().unwrap().calls.clone()
    }
}

impl TiangongLlmInvoker for StubInvoker {
    fn complete<'a>(
        &'a self,
        system: &'a str,
        user: String,
        _max_tokens: u32,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<String, InvokerError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let role = role_of(system);
            if self.mode == StubMode::Absent {
                return Err(InvokerError::Absent);
            }
            let delay = { self.inner.lock().unwrap().delay_ms };
            if delay > 0 {
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
            {
                let mut inner = self.inner.lock().unwrap();
                inner.calls.push((role.to_string(), user.clone()));
            }
            match role {
                "inventory" => {
                    {
                        let mut inner = self.inner.lock().unwrap();
                        if inner.fail_inventory_first_k > 0 {
                            inner.fail_inventory_first_k -= 1;
                            return Err(InvokerError::Content("stub 注入盘点失败".into()));
                        }
                        if inner.garbage_inventory_first_k > 0 {
                            inner.garbage_inventory_first_k -= 1;
                            return Ok("这不是 JSON——stub 注入的畸形盘点响应".into());
                        }
                    }
                    let preset = { self.inner.lock().unwrap().inventory_json.clone() };
                    let needles = { self.inner.lock().unwrap().exclude_needles.clone() };
                    Ok(preset.unwrap_or_else(|| auto_inventory_json(&user, &needles)))
                }
                "summary" => {
                    let path = extract_path(&user).unwrap_or_default();
                    let injected = {
                        let mut inner = self.inner.lock().unwrap();
                        let k = inner.fail_first_k.get(&path).copied().unwrap_or(0);
                        if k > 0 {
                            inner.fail_first_k.insert(path.clone(), k - 1);
                            Some(Err(InvokerError::Content(format!("stub 注入失败: {path}"))))
                        } else if inner.chatter_first_k > 0 {
                            inner.chatter_first_k -= 1;
                            // 真实事故同款推脱话术（cluster-uat main.rs 超长
                            // 截断喂入后模型首试回的元话语）。
                            Some(Ok(
                                "无法提供摘要：该文件并非新的待摘要文件。若您希望我重新生成该文件的摘要，请明确确认；也可以直接请提供下一个文件。".into(),
                            ))
                        } else {
                            None
                        }
                    };
                    match injected {
                        Some(Err(e)) => return Err(e),
                        Some(Ok(t)) => return Ok(t),
                        None => {}
                    }
                    Ok(format!("摘要：{path}——stub 生成的技术摘要。"))
                }
                _ => {
                    {
                        let mut inner = self.inner.lock().unwrap();
                        if inner.fail_synthesis_first_k > 0 {
                            inner.fail_synthesis_first_k -= 1;
                            return Err(InvokerError::Content("stub 注入综合失败".into()));
                        }
                    }
                    Ok(format!(
                        "# 综合文档\n\nstub 综合输出（材料 {} 字符）。\n",
                        user.len()
                    ))
                }
            }
        })
    }

    fn model_name(&self) -> Option<String> {
        self.inner.lock().unwrap().model_name.clone()
    }
}

// ── 夹具 ─────────────────────────────────────────────────────────────────

struct Rig {
    engine: Arc<TiangongEngine>,
    code_root: PathBuf,
    info_root: PathBuf,
    _ws: TempDir,
    _code: TempDir,
    _info: TempDir,
}

fn pair_json(code: &Path, info: &Path) -> serde_json::Value {
    json!({
        "code_root": code.to_string_lossy(),
        "info_root": info.to_string_lossy(),
        "tiangong_load": "pointer"
    })
}

fn default_pair(code: &Path, info: &Path) -> serde_json::Value {
    json!({
        "enabled": true,
        "pairs": [pair_json(code, info)],
        "tiangong": {
            "max_files_per_run": 2000,
            "concurrency": 4,
            "file_retry": 2,
            "single_file_read_cap_bytes": 524288
        }
    })
}

fn write_knowledge_config(ws_root: &Path, body: &serde_json::Value) {
    let dir = ws_root.join("config");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("config.knowledge.json"),
        serde_json::to_string_pretty(body).unwrap(),
    )
    .unwrap();
}

fn write_file(root: &Path, rel: &str, content: &str) {
    let abs = root.join(rel);
    std::fs::create_dir_all(abs.parent().unwrap()).unwrap();
    std::fs::write(abs, content).unwrap();
}

fn make_rig(
    stub: Arc<StubInvoker>,
    tweak: impl FnOnce(serde_json::Value) -> serde_json::Value,
) -> Rig {
    let ws = TempDir::new().unwrap();
    let code = TempDir::new().unwrap();
    let info = TempDir::new().unwrap();
    let body = tweak(default_pair(code.path(), info.path()));
    write_knowledge_config(ws.path(), &body);
    let (tx, _rx) = mpsc::unbounded_channel();
    let engine = Arc::new(TiangongEngine::new(
        ws.path().to_path_buf(),
        stub,
        Arc::new(EstopState::new()),
        "stub-model".to_string(),
        Some(tx),
    ));
    Rig {
        engine,
        code_root: code.path().to_path_buf(),
        info_root: info.path().to_path_buf(),
        _ws: ws,
        _code: code,
        _info: info,
    }
}

fn rig(stub: Arc<StubInvoker>) -> Rig {
    make_rig(stub, |b| b)
}

fn root_of(rig: &Rig) -> String {
    rig.code_root.to_string_lossy().into_owned()
}

async fn wait_status(rig: &Rig, want: &str, timeout_ms: u64) -> TiangongMeta {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let mut last_err = String::new();
    loop {
        match rig.engine.status_of(&rig.code_root.to_string_lossy()) {
            Ok(meta) => {
                if meta.status == want {
                    return meta;
                }
                last_err.clear();
            }
            // 初次 meta 落盘前的轮询窗口（「尚未生成过知识库」）——继续等
            Err(e) => last_err = e,
        }
        assert!(
            Instant::now() < deadline,
            "等待状态 {want} 超时（last_err={last_err}）"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

/// 续代等待门：done 且 history 已超过 prev——终态均落账（BUG-20261231-021）
/// 后 history 单调不减的性质不变，以此排除「盘上已是上一代 done」的陈旧
/// 即时命中（B3 增量/二次 full 都从 done 态再发起，裸 wait_status 会立刻
/// 拿到旧 meta、文件断言跑在任务真正推进之前）。
async fn wait_done_after(rig: &Rig, prev_history: usize, timeout_ms: u64) -> TiangongMeta {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    loop {
        if let Ok(meta) = rig.engine.status_of(&rig.code_root.to_string_lossy())
            && meta.status == TaskStatus::Done.as_str()
            && meta.history.len() > prev_history
        {
            return meta;
        }
        assert!(
            Instant::now() < deadline,
            "等待 done（history>{prev_history}）超时"
        );
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}

fn history_len_of(rig: &Rig) -> usize {
    TiangongMeta::load(&rig.info_root)
        .map(|m| m.history.len())
        .unwrap_or(0)
}

/// BUG-20270101-008 回归锁：接缝期收口旧任务的 cleanup_running 不得按
/// code_root 同路径抹掉同 pair 新任务的槽（身份判据 = finishing Arc
/// ptr_eq）。复现序列 = BUG-021 修复放行的接缝形态：finishing 旧槽在场 →
/// slot_effectively_busy 放行同 pair 新任务入槽 → 旧任务收尾清槽——
/// pre-fix 把新槽清成 None（串行不变量破：第三任务可入、cancel 报
/// 「当前没有在跑的生成任务」、投影谎报未在跑）。
#[test]
fn cleanup_running_identity_does_not_erase_seam_successor_slot() {
    let rig = rig(Arc::new(StubInvoker::auto()));
    let root = root_of(&rig);
    let old_finishing = Arc::new(AtomicBool::new(true));
    // 收口态旧任务槽（finishing=true，只差清槽）。
    *rig.engine.running.lock().unwrap() = Some(RunningTask {
        code_root: rig.code_root.clone(),
        cancel: Arc::new(AtomicBool::new(false)),
        finishing: old_finishing.clone(),
    });
    // 接缝期同 pair 新任务入槽（与 generate() 的存储形态一致；不起真任务
    // ——spawn 会跑真管线，本测试钉的是槽纪律本体）。
    let new_finishing = Arc::new(AtomicBool::new(false));
    *rig.engine.running.lock().unwrap() = Some(RunningTask {
        code_root: rig.code_root.clone(),
        cancel: Arc::new(AtomicBool::new(false)),
        finishing: new_finishing.clone(),
    });
    // 旧任务收尾清槽：身份不符必须不清，槽内仍是新任务。
    rig.engine.cleanup_running(&root, &old_finishing);
    {
        let guard = rig.engine.running.lock().unwrap();
        let rt = guard.as_ref().expect("接缝后继槽不得被旧任务清槽抹掉");
        assert!(
            Arc::ptr_eq(&rt.finishing, &new_finishing),
            "槽内必须是接缝期新任务"
        );
        assert!(!rt.finishing.load(Ordering::SeqCst));
    }
    // 自身清槽：身份相符照常清（正常收尾路径不回归）。
    rig.engine.cleanup_running(&root, &new_finishing);
    assert!(rig.engine.running.lock().unwrap().is_none());
}

// ── 纯函数面 ─────────────────────────────────────────────────────────────

#[test]
fn ignore_and_whitelist_pure_fns() {
    // 目录黑名单（CI）
    assert!(is_ignored_dir("node_modules"));
    assert!(is_ignored_dir(".git"));
    assert!(is_ignored_dir("Target"));
    assert!(!is_ignored_dir("src"));
    // BUG-20261231-021: 槽占用裁决 stale 容忍（finishing 置位=僵尸槽放行）
    {
        let rt = RunningTask {
            code_root: std::path::PathBuf::from("x"),
            cancel: Arc::new(AtomicBool::new(false)),
            finishing: Arc::new(AtomicBool::new(false)),
        };
        assert!(TiangongEngine::slot_effectively_busy(Some(&rt)));
        rt.finishing
            .store(true, std::sync::atomic::Ordering::SeqCst);
        assert!(!TiangongEngine::slot_effectively_busy(Some(&rt)));
        assert!(!TiangongEngine::slot_effectively_busy(None));
    }
    // 文件黑名单
    assert!(is_ignored_file("Cargo.lock"));
    assert!(is_ignored_file("pnpm-lock.yaml"));
    assert!(!is_ignored_file("main.rs"));
    // 代码白名单：扩展名
    assert!(is_code_file("lib.rs"));
    assert!(is_code_file("src/Main.swift"));
    assert!(is_code_file("web/app.vue"));
    // 代码白名单：知名无扩展名文件名（CI）
    assert!(is_code_file("Makefile"));
    assert!(is_code_file("dockerfile"));
    // 非代码
    assert!(!is_code_file("README.md"));
    assert!(!is_code_file("logo.png"));
    // 聚合文本面
    assert!(is_text_aggregate_file("docs/guide.md"));
    assert!(is_text_aggregate_file(".gitignore"));
    assert!(is_text_aggregate_file("config/app.toml"));
    assert!(!is_text_aggregate_file("main.rs"));
    // 黑名单常量必须全小写（匹配侧对输入 to_ascii_lowercase 后精确比较，
    // 混入大写会静默失配——Cargo.lock 首跑实录）
    for d in IGNORE_DIRS {
        assert_eq!(*d, d.to_ascii_lowercase(), "IGNORE_DIRS 混入大写: {d}");
    }
    for f in IGNORE_FILES {
        assert_eq!(*f, f.to_ascii_lowercase(), "IGNORE_FILES 混入大写: {f}");
    }
}

#[test]
fn companion_mapping_and_rejects() {
    assert_eq!(
        companion_rel_for(Path::new("src/lib.rs")).unwrap(),
        PathBuf::from("src/lib.rs.md")
    );
    assert_eq!(
        companion_rel_for(Path::new("lib.rs")).unwrap(),
        PathBuf::from("lib.rs.md")
    );
    // "./" 前缀组件被剥
    assert_eq!(
        companion_rel_for(Path::new("./lib.rs")).unwrap(),
        PathBuf::from("lib.rs.md")
    );
    // ".." 越界拒绝（写侧还有 info_root 前缀校验兜底）
    assert!(companion_rel_for(Path::new("../escape.rs")).is_err());
    assert!(companion_rel_for(Path::new("a/../../x.rs")).is_err());
    // 空路径（无文件名）
    assert!(companion_rel_for(Path::new("")).is_err());
}

#[test]
fn history_mode_reflects_incremental_provenance() {
    // 台账 mode 单一真相源。回归锁（2026-12-04 真增量首跑）：增量经
    // resume 续跑收口后曾记 mode:"resume" 且 done 时 incremental 置
    // None——增量出身在台账上无痕；现按增量状态在场性派生（done 块
    // 在置 None **之前**派生），resume 续跑收口的增量照记 incremental。
    assert_eq!(history_mode_for(true), "incremental");
    assert_eq!(history_mode_for(false), "full");
    // 词表与 GenMode::as_str 对齐（前端 OUTCOME_LABEL 按这两个键翻译）。
    assert_eq!(history_mode_for(false), GenMode::Full.as_str());
    assert_eq!(history_mode_for(true), GenMode::Incremental.as_str());
}

#[test]
fn legal_phase_transitions_linear_chain() {
    use TaskPhase::{BottomRound, Done, Idle, Inventorying, Summarizing, Synthesizing};
    // 线性链全通
    assert!(legal_phase_transition(Idle, Inventorying));
    assert!(legal_phase_transition(Inventorying, Summarizing));
    assert!(legal_phase_transition(Summarizing, BottomRound));
    assert!(legal_phase_transition(BottomRound, Synthesizing));
    assert!(legal_phase_transition(Synthesizing, Done));
    // 跳步/倒退/自环全部非法
    assert!(!legal_phase_transition(Inventorying, Synthesizing));
    assert!(!legal_phase_transition(Summarizing, Synthesizing));
    assert!(!legal_phase_transition(Synthesizing, Summarizing));
    assert!(!legal_phase_transition(Synthesizing, Synthesizing));
    assert!(!legal_phase_transition(Done, Synthesizing));
    assert!(!legal_phase_transition(Idle, Summarizing));
}

#[test]
fn meta_roundtrip_and_history_cap() {
    let dir = TempDir::new().unwrap();
    let mut meta = TiangongMeta::fresh();
    meta.version = 7;
    meta.status = "done".to_string();
    meta.phase = "done".to_string();
    for i in 0..(HISTORY_CAP + 5) {
        meta.history.push(HistoryEntry {
            version: i as u64,
            mode: "full".to_string(),
            at: "t".to_string(),
            outcome: "done".to_string(),
            files_done: i,
            gap: 0,
        });
    }
    meta.save(dir.path()).unwrap();
    let loaded = TiangongMeta::load(dir.path()).unwrap();
    assert_eq!(loaded.version, 7);
    assert_eq!(loaded.history.len(), HISTORY_CAP);
    assert_eq!(loaded.history[0].version, 5, "最旧的 5 条被截掉");
    // 缺席 → None（不炸）
    let empty = TempDir::new().unwrap();
    assert!(TiangongMeta::load(empty.path()).is_none());
}

#[test]
fn parse_inventory_tolerates_fences_and_normalizes() {
    let fenced = "```json\n{\"dirs\":[{\"path\":\"src/\",\"category\":\"code\",\
                  \"include\":true,\"reason\":\"r\"}]}\n```";
    let dirs = parse_inventory_json(fenced).unwrap();
    assert_eq!(dirs.len(), 1);
    assert_eq!(dirs[0].path, "src", "norm_rel 应剥尾 /");
    let weird = r#"{"dirs":[{"path":"./x","category":"alien"}]}"#;
    let dirs = parse_inventory_json(weird).unwrap();
    assert_eq!(dirs[0].path, "x", "norm_rel 应剥 ./ 前缀");
    assert_eq!(dirs[0].category, "other", "非法分类收敛 other");
    assert!(dirs[0].include, "include 缺省 true（serde default）");
    assert!(parse_inventory_json("完全不是 JSON").is_err());
    assert!(parse_inventory_json("{\"dirs\":\"不是数组\"}").is_err());
}

#[test]
fn synthesis_order_bottom_up() {
    let done = vec![
        "src/lib.rs".to_string(),
        "src/util/deep.rs".to_string(),
        "lib.rs".to_string(),
    ];
    let order = synthesis_dir_order(&done);
    // 自底向上：深度降序、同深字典序、根（深度 0）殿后
    assert_eq!(
        order,
        vec!["src/util".to_string(), "src".to_string(), ".".to_string()]
    );
}

#[test]
fn select_code_files_longest_ancestor_decides() {
    let listing = TreeListing {
        dirs: vec![".".into(), "a".into(), "a/b".into()],
        files: vec!["a/b/x.rs".into(), "a/y.rs".into(), "z.rs".into()],
        truncated: false,
    };
    let inv = vec![
        DirClass {
            path: ".".into(),
            category: "code".into(),
            include: true,
            reason: String::new(),
        },
        DirClass {
            path: "a".into(),
            category: "code".into(),
            include: true,
            reason: String::new(),
        },
        DirClass {
            path: "a/b".into(),
            category: "third-party".into(),
            include: false,
            reason: String::new(),
        },
    ];
    let got = select_code_files(&listing, &inv);
    // a/b/x.rs 被 a/b 的 include=false 拦（最近祖先最长匹配），其余纳入
    assert_eq!(got, vec!["a/y.rs".to_string(), "z.rs".to_string()]);
    // 盘点漏项（无任何记录）→ 防御性纳入
    let got = select_code_files(&listing, &[]);
    assert_eq!(got.len(), 3);
}

#[test]
fn enumerate_tree_prunes_and_sorts() {
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "src/lib.rs", "fn main() {}");
    write_file(dir.path(), "src/util/mod.rs", "");
    write_file(dir.path(), "README.md", "# demo");
    write_file(dir.path(), "node_modules/pkg/index.js", "");
    write_file(dir.path(), ".git/HEAD", "ref");
    write_file(dir.path(), "Cargo.lock", "lock");
    let listing = enumerate_tree(dir.path()).unwrap();
    // 黑名单目录/文件硬剪枝 + 显式排序
    assert_eq!(
        listing.dirs,
        vec![".".to_string(), "src".to_string(), "src/util".to_string()]
    );
    assert_eq!(
        listing.files,
        vec![
            "README.md".to_string(),
            "src/lib.rs".to_string(),
            "src/util/mod.rs".to_string()
        ]
    );
    assert!(!listing.truncated);
}

// ── ② symlink 防线（2026-12-04 边界批）──────────────────────────────────
// file_type() 不穿越链接：界外内容不得经枚举面进知识库、清理面不得跟出
// info_root 实体子树（walk/collect/sweep/zip_walk/prune 五处同款防线，
// 此处锁枚举入口与最危险的 sweep）。

/// Windows 优先真 symlink_dir（需管理员），失败回落 junction（mklink /J
/// 免提权；knowledge_redirect_tests 同款降级链）；Unix 直接 symlink。
fn make_dir_link_local(target: &Path, link: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::fs::symlink_dir;
        if symlink_dir(target, link).is_ok() {
            return;
        }
        let out = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("spawn cmd mklink");
        assert!(
            out.status.success(),
            "创建目录链接失败: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn enumerate_tree_skips_symlink_entries() {
    let dir = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    write_file(dir.path(), "src/lib.rs", "fn main() {}");
    write_file(outside.path(), "leak.rs", "界外内容");
    // 目录链接目标在界外：walk 不下钻、链接条目不进清单（防环 + 界外
    // 内容不入库）。
    make_dir_link_local(outside.path(), &dir.path().join("link_dir"));
    // 文件链接 Windows 创建需管理员，只在 Unix 验（防线同 file_type()）。
    #[cfg(unix)]
    std::os::unix::fs::symlink(
        outside.path().join("leak.rs"),
        dir.path().join("link_file.rs"),
    )
    .unwrap();
    let listing = enumerate_tree(dir.path()).unwrap();
    assert_eq!(listing.dirs, vec![".".to_string(), "src".to_string()]);
    assert_eq!(listing.files, vec!["src/lib.rs".to_string()]);
}

#[test]
fn sweep_does_not_follow_symlink_dirs() {
    // sweep 是五处防线里最危险的一处（跟出去会删界外 *.md）：链接目录
    // 不下钻——界外 *.md 不进清理面，实体孤儿照常清理。
    let info = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    std::fs::write(info.path().join("orphan.md"), "实体孤儿").unwrap();
    std::fs::write(outside.path().join("outside.md"), "界外文件").unwrap();
    make_dir_link_local(outside.path(), &info.path().join("linked"));
    let selected = BTreeSet::new();
    let removed = sweep_orphan_companions(info.path(), &selected);
    assert_eq!(removed.len(), 1, "实体孤儿应被清理：{removed:?}");
    assert!(!info.path().join("orphan.md").exists());
    assert!(
        outside.path().join("outside.md").exists(),
        "界外文件不得被清（链接下钻防线）"
    );
}

// ── 引擎流水线 ───────────────────────────────────────────────────────────

#[tokio::test]
async fn full_pipeline_end_to_end() {
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub.clone());
    write_file(&rig.code_root, "src/lib.rs", "pub fn core() {}");
    write_file(&rig.code_root, "src/util.rs", "pub fn helper() {}");
    write_file(
        &rig.code_root,
        "README.md",
        "# 项目说明\n这是一个演示项目。",
    );
    write_file(&rig.code_root, "docs/guide.md", "使用指南");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert_eq!(meta.version, 1);
    let mut done = meta.files.done.clone();
    done.sort();
    assert_eq!(
        done,
        vec!["src/lib.rs".to_string(), "src/util.rs".to_string()]
    );
    assert!(meta.files.gap.is_empty());
    // 伴生文件落位（同层伴生映射 <code_rel>.md）
    assert!(rig.info_root.join("src/lib.rs.md").exists());
    assert!(rig.info_root.join("src/util.rs.md").exists());
    // 分层综合产物（子目录 + 根）
    assert!(rig.info_root.join("src/TIANGONG.md").exists());
    assert!(rig.info_root.join("TIANGONG.md").exists());
    // history 入账（BUG-20261231-021 后终态均落账；干净跑即单条 done）
    assert_eq!(meta.history.len(), 1);
    assert_eq!(meta.history[0].outcome, "done");
    assert_eq!(meta.history[0].files_done, 2);
    // README 走聚合消费（不逐文件摘要）
    assert!(!rig.info_root.join("README.md.md").exists());
    let calls = stub.calls();
    assert!(
        calls.iter().any(|(_, u)| u.contains("# 项目说明")),
        "根综合材料应含 README 聚合节选"
    );
    assert!(
        calls
            .iter()
            .all(|(_, u)| !u.contains("文件路径：README.md")),
        "README.md 不应被逐文件摘要"
    );
}

#[tokio::test]
async fn fuse_parks_then_resume_completes() {
    let stub = StubInvoker::auto().arc();
    let rig = make_rig(stub, |mut b| {
        b["tiangong"]["max_files_per_run"] = json!(1);
        b["tiangong"]["concurrency"] = json!(1);
        b
    });
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "budget_parked", 15_000).await;
    assert_eq!(meta.files.done.len(), 1, "保险丝窗口只处理 1 个文件");
    assert_eq!(meta.version, 0, "停车不加版本");
    assert_eq!(
        meta.history.len(),
        1,
        "停车落 history 账（BUG-20261231-021）"
    );
    assert_eq!(meta.history[0].outcome, "budget_parked");
    assert_eq!(meta.history[0].files_done, 1);
    // 续跑 → done（跳过已完成，处理剩余 1 个）
    rig.engine.resume(&root_of(&rig)).unwrap();
    let meta = wait_status(&rig, "done", 15_000).await;
    assert_eq!(meta.files.done.len(), 2);
    assert_eq!(meta.version, 1);
    assert_eq!(meta.history.len(), 2);
    assert_eq!(meta.history[0].outcome, "budget_parked");
    assert_eq!(meta.history[1].outcome, "done");
    assert_eq!(meta.history[1].files_done, 2);
}

#[tokio::test]
async fn cancel_marks_cancelled_without_files() {
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    // 生成发起后立即取消（worker 循环顶检查点必然命中）
    rig.engine.cancel(&root_of(&rig)).unwrap();
    let meta = wait_status(&rig, "cancelled", 15_000).await;
    assert!(meta.files.done.is_empty());
    // BUG-20261231-021: 取消是终态，必须落 history 账（带零进度快照）。
    assert_eq!(meta.history.len(), 1);
    assert_eq!(meta.history[0].outcome, "cancelled");
    assert_eq!(meta.history[0].files_done, 0);
    assert!(!rig.info_root.join("src/a.rs.md").exists());
}

#[tokio::test]
async fn absent_invoker_pauses_without_gap_flood() {
    let rig = rig(StubInvoker::absent().arc());
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "paused", 15_000).await;
    // 调用器失效分臂：paused 且不逐文件进 gap（盘点段缺席即停）
    assert!(meta.files.gap.is_empty());
    assert!(meta.files.done.is_empty());
    assert!(meta.inventory.dirs.is_empty());
    assert!(TaskStatus::parse(&meta.status).unwrap().resumable());
    // BUG-20261231-021: 停车落 history 账。
    assert_eq!(meta.history.len(), 1);
    assert_eq!(meta.history[0].outcome, "paused");
}

#[tokio::test]
async fn content_failure_retries_then_bottom_round_recovers() {
    let stub = StubInvoker::auto()
        // 主窗口 attempts = 1 + file_retry(2) = 3 → 全耗尽进 gap；兜底轮第 4 次成功
        .fail_file_first_k("src/a.rs", 3)
        .arc();
    let rig = make_rig(stub.clone(), |mut b| {
        b["tiangong"]["concurrency"] = json!(1);
        b
    });
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert!(
        meta.files.gap.is_empty(),
        "兜底轮应清空 gap：{:?}",
        meta.files.gap
    );
    let mut done = meta.files.done.clone();
    done.sort();
    assert_eq!(done, vec!["src/a.rs".to_string(), "src/b.rs".to_string()]);
    let calls = stub.calls();
    let a_calls = calls
        .iter()
        .filter(|(_, u)| u.contains("文件路径：src/a.rs"))
        .count();
    assert!(
        a_calls >= 4,
        "a.rs 主窗口 3 次耗尽 + 兜底轮 1 次，实际 {a_calls}"
    );
}

#[tokio::test]
async fn synthesis_stall_pauses_then_resume_completes() {
    // ① 限流死局根修回归锁（2026-12-04 边界批）：LLM 调用重试耗尽 =
    // Stalled → paused（可续跑），不再落 failed 死局（failed 不可续跑 ×
    // 仅 done 可增量 × 无在跑任务不可取消——三面撞死只能全量重建，
    // 2026-12-04 真机实证）。观察面 = meta.pause_reason 持久化。
    let stub = StubInvoker::auto()
        // k 取大值：单次 invoke_with_retry 3 attempts 全耗尽即停车。
        .fail_synthesis_first_k(10)
        .arc();
    let rig = rig(stub.clone());
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "paused", 15_000).await;
    // 摘要已完成（断点面），综合期停车：phase 留在 synthesizing + 原因在场。
    assert_eq!(meta.phase, "synthesizing");
    assert!(
        !meta.files.done.is_empty(),
        "摘要断点应在场，实际 done={:?}",
        meta.files.done
    );
    let reason = meta
        .pause_reason
        .clone()
        .expect("stall 停车须带 pause_reason");
    assert!(reason.contains("stub"), "原因应含 stub 注入文案: {reason}");
    // 上游恢复 → resume 正门从断点收口，pause_reason 清空。
    stub.inner.lock().unwrap().fail_synthesis_first_k = 0;
    rig.engine.resume(&root_of(&rig)).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert_eq!(meta.phase, TaskPhase::Done.as_str());
    assert!(meta.pause_reason.is_none(), "done 后停车原因须清空");
}

#[tokio::test]
async fn inventory_stall_resume_reruns_inventory() {
    // 盘点期 stall 停车 → resume 必须**重跑盘点**（相位映射回归锁——旧
    // 映射把 Inventorying 压成 Summarizing，会带空/旧清单跳过盘点裁决
    // 直接摘要；既有 Absent→Pause 盘点期停车同样踩此洞）。stub 盘点从
    // 投影 `D ` 行自动生成：重跑成功后清单必须在场。
    let stub = StubInvoker::auto().fail_inventory_first_k(10).arc();
    let rig = rig(stub.clone());
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "paused", 15_000).await;
    assert_eq!(meta.phase, "inventorying");
    assert!(
        meta.inventory.dirs.is_empty(),
        "盘点未完成，清单应为空：{:?}",
        meta.inventory.dirs
    );
    // 上游恢复 → resume 重入 Inventorying。
    stub.inner.lock().unwrap().fail_inventory_first_k = 0;
    rig.engine.resume(&root_of(&rig)).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert!(
        !meta.inventory.dirs.is_empty(),
        "resume 必须重跑盘点（旧映射会带空清单跳进摘要）"
    );
}

#[tokio::test]
async fn estop_pauses_running_task() {
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    // 急停先于任务起点：worker 循环顶检查点必然命中
    rig.engine.estop.trigger();
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "paused", 15_000).await;
    assert!(meta.files.done.is_empty());
    assert!(TaskStatus::parse(&meta.status).unwrap().resumable());
}

#[tokio::test]
async fn engine_busy_rejects_second_generate() {
    let stub = StubInvoker::auto().delay_ms(80).arc();
    let rig = make_rig(stub, |b| b);
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let err = rig
        .engine
        .generate(&root_of(&rig), GenMode::Full)
        .unwrap_err();
    assert!(err.contains("已有生成任务"), "实际错误: {err}");
    // 收尾：取消并等终态（防泄漏任务写已删临时目录）
    rig.engine.cancel(&root_of(&rig)).unwrap();
    wait_status(&rig, "cancelled", 15_000).await;
}

#[test]
fn engine_honest_rejects_disabled_shared_and_unknown() {
    let ws = TempDir::new().unwrap();
    let code = TempDir::new().unwrap();
    let code2 = TempDir::new().unwrap();
    let info = TempDir::new().unwrap();
    // enabled=false → 拒绝
    write_knowledge_config(
        ws.path(),
        &json!({
            "enabled": false,
            "pairs": [pair_json(code.path(), info.path())],
            "tiangong": {}
        }),
    );
    let engine = Arc::new(TiangongEngine::new(
        ws.path().to_path_buf(),
        StubInvoker::auto().arc(),
        Arc::new(EstopState::new()),
        "stub-model".to_string(),
        None,
    ));
    let err = engine
        .generate(&code.path().to_string_lossy(), GenMode::Full)
        .unwrap_err();
    assert!(err.contains("未启用"), "实际错误: {err}");
    // info_root 多 pair 共享 → 拒绝（生成会互相覆盖）
    write_knowledge_config(
        ws.path(),
        &json!({
            "enabled": true,
            "pairs": [
                pair_json(code.path(), info.path()),
                pair_json(code2.path(), info.path())
            ],
            "tiangong": {}
        }),
    );
    let err = engine
        .generate(&code.path().to_string_lossy(), GenMode::Full)
        .unwrap_err();
    assert!(err.contains("共享"), "实际错误: {err}");
    // 未注册 code_root → 拒绝
    let stranger = TempDir::new().unwrap();
    let err = engine
        .generate(&stranger.path().to_string_lossy(), GenMode::Full)
        .unwrap_err();
    assert!(err.contains("未找到"), "实际错误: {err}");
}

#[tokio::test]
async fn oversize_file_truncation_note_reaches_prompt() {
    let stub = StubInvoker::auto().arc();
    let rig = make_rig(stub.clone(), |mut b| {
        b["tiangong"]["single_file_read_cap_bytes"] = json!(16);
        b
    });
    write_file(&rig.code_root, "src/big.rs", &"x".repeat(4096));
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    wait_status(&rig, "done", 15_000).await;
    let calls = stub.calls();
    let (_, user) = calls
        .iter()
        .find(|(_, u)| u.contains("文件路径：src/big.rs"))
        .expect("应存在 big.rs 摘要调用");
    assert!(user.contains("已截断"), "截断注记应进提示词：{user}");
    assert!(!user.contains(&"x".repeat(100)), "只应注入 16 字节前缀");
}

#[test]
fn mark_interrupted_on_boot_marks_running_meta() {
    let ws = TempDir::new().unwrap();
    let code = TempDir::new().unwrap();
    let info = TempDir::new().unwrap();
    write_knowledge_config(ws.path(), &default_pair(code.path(), info.path()));
    let mut meta = TiangongMeta::fresh();
    meta.status = TaskStatus::Running.as_str().to_string();
    meta.phase = TaskPhase::Summarizing.as_str().to_string();
    meta.save(info.path()).unwrap();

    let engine = TiangongEngine::new(
        ws.path().to_path_buf(),
        StubInvoker::auto().arc(),
        Arc::new(EstopState::new()),
        "stub-model".to_string(),
        None,
    );
    assert_eq!(engine.mark_interrupted_on_boot(), 1);
    let loaded = TiangongMeta::load(info.path()).unwrap();
    assert_eq!(loaded.status, "interrupted");
    assert!(TaskStatus::parse(&loaded.status).unwrap().resumable());
    // BUG-20261231-021: boot 中断落 history 账。
    assert_eq!(loaded.history.len(), 1);
    assert_eq!(loaded.history[0].outcome, "interrupted");
    // 幂等：二次扫描 0
    assert_eq!(engine.mark_interrupted_on_boot(), 0);
}

// ── B3：git 锚定增量 / 备份 / 清扫 / estop 自动续跑 ──────────────────────

fn git_available() -> bool {
    std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn git(cwd: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("git 预检已通过");
    assert!(
        out.status.success(),
        "git {args:?} 失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn commit_all(cwd: &Path, msg: &str) -> String {
    git(cwd, &["add", "-A"]);
    git(
        cwd,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "-m",
            msg,
        ],
    );
    git(cwd, &["rev-parse", "HEAD"]).trim().to_string()
}

/// git 仓库形态的 rig（code_root 本身是仓库根；git 不可用由调用方 SKIP）。
fn git_rig(stub: Arc<StubInvoker>) -> Rig {
    let r = rig(stub);
    git(&r.code_root, &["init", "-q"]);
    git(&r.code_root, &["config", "core.autocrlf", "false"]);
    r
}

fn backup_names(ws: &Path) -> Vec<String> {
    let dir = backup_dir_of(ws);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter(|e| e.path().is_file())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn skip_no_git() -> bool {
    if git_available() {
        return false;
    }
    eprintln!("SKIP: git 不可用（B3 增量测试需要 git）");
    true
}

#[test]
fn parse_name_status_and_repo_prefix_strip() {
    // -z 流：状态 + 1~2 路径；R/C 双路径；畸形尾诚实截断
    let raw = "M\0src/a.rs\0D\0src/b.rs\0R100\0src/c.rs\0src/d.rs\0A\0n.rs\0TRUNC\0";
    let ch = parse_name_status_z(raw);
    assert_eq!(ch.len(), 4, "尾部畸形条目截断不 panic");
    assert_eq!(ch[0].status, 'M');
    assert_eq!(ch[0].path_old, "src/a.rs");
    assert_eq!(ch[1].status, 'D');
    assert_eq!(ch[2].status, 'R', "R100 取首字符");
    assert_eq!(ch[2].path_new.as_deref(), Some("src/d.rs"));
    assert_eq!(ch[3].status, 'A');
    // 畸形：R 缺新路径 → 该条目起截断
    assert_eq!(parse_name_status_z("M\0a.rs\0R100\0only-old\0").len(), 1);

    // 前缀剥离（canonicalize 后的纯函数核）
    let repo = Path::new("/repo");
    assert_eq!(
        strip_repo_prefix_ci(repo, repo, "src/a.rs").as_deref(),
        Some("src/a.rs"),
        "code_root==仓库根：strip=0 原样"
    );
    let code = Path::new("/repo/proj");
    assert_eq!(
        strip_repo_prefix_ci(repo, code, "proj/src/a.rs").as_deref(),
        Some("src/a.rs"),
        "剥仓库前缀映射 code_root 相对"
    );
    assert_eq!(
        strip_repo_prefix_ci(repo, code, "other/x.rs"),
        None,
        "仓库内 code_root 外 → 跳过"
    );
    assert_eq!(
        strip_repo_prefix_ci(repo, code, "proj"),
        None,
        "rel 组件数 < strip → None"
    );
    // 大小写不敏感比对（Windows 常态），输出保 rel 原字节
    assert_eq!(
        strip_repo_prefix_ci(
            Path::new("c:/Repo"),
            Path::new("C:/REPO/proj"),
            "PROJ/src/a.rs"
        )
        .as_deref(),
        Some("src/a.rs")
    );
}

#[tokio::test]
async fn incremental_full_chain_modify_add_delete_rename() {
    if skip_no_git() {
        return;
    }
    let stub = StubInvoker::auto().arc();
    let rig = git_rig(stub.clone());
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    write_file(&rig.code_root, "src/c.rs", "c");
    let head1 = commit_all(&rig.code_root, "init");

    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert_eq!(meta.version, 1);
    assert_eq!(meta.history[0].mode, "full");
    assert_eq!(
        meta.anchored_commit.as_deref(),
        Some(head1.as_str()),
        "full 锚 HEAD"
    );

    // 变更集：改 a、删 b、改名 c→d、增 new
    write_file(&rig.code_root, "src/a.rs", "a2");
    std::fs::remove_file(rig.code_root.join("src/b.rs")).unwrap();
    std::fs::rename(
        rig.code_root.join("src/c.rs"),
        rig.code_root.join("src/d.rs"),
    )
    .unwrap();
    write_file(&rig.code_root, "src/new.rs", "n");
    let head2 = commit_all(&rig.code_root, "changes");

    let prev = history_len_of(&rig);
    rig.engine
        .generate(&root_of(&rig), GenMode::Incremental)
        .unwrap();
    let meta = wait_done_after(&rig, prev, 20_000).await;
    assert_eq!(meta.version, 2);
    assert_eq!(
        meta.anchored_commit.as_deref(),
        Some(head2.as_str()),
        "增量 done 后锚=目标提交"
    );
    assert!(meta.incremental.is_none(), "done 收口置 None");
    assert_eq!(meta.history.len(), 2);
    assert_eq!(meta.history[1].mode, "incremental");
    // 删除镜像：D 臂 + R 旧臂伴生删除；R 新臂/A 臂重摘要
    assert!(!rig.info_root.join("src/b.rs.md").exists(), "D 臂伴生删除");
    assert!(
        !rig.info_root.join("src/c.rs.md").exists(),
        "改名旧臂伴生删除"
    );
    assert!(rig.info_root.join("src/d.rs.md").exists(), "改名新臂重摘要");
    assert!(rig.info_root.join("src/new.rs.md").exists());
    let mut done = meta.files.done.clone();
    done.sort();
    assert_eq!(
        done,
        vec![
            "src/a.rs".to_string(),
            "src/d.rs".to_string(),
            "src/new.rs".to_string()
        ]
    );
    // a.rs 确实被重摘要（full 1 次 + 增量 1 次）
    let calls = stub.calls();
    let a_calls = calls
        .iter()
        .filter(|(_, u)| extract_path(u).as_deref() == Some("src/a.rs"))
        .count();
    assert!(a_calls >= 2, "a.rs 应重摘要，实际 {a_calls}");
    // 增量不备份（备份只在 full 前；首次 full 时 info_root 空也无备份）
    assert!(
        backup_names(rig._ws.path()).is_empty(),
        "增量不产生备份，首次 full 空库也不备份"
    );
}

#[tokio::test]
async fn incremental_stale_inventory_convergence() {
    if skip_no_git() {
        return;
    }
    let preset = json!({"dirs":[
        {"path":".","category":"code","include":true,"reason":"r"},
        {"path":"vendor","category":"third-party","include":false,"reason":"三方"}
    ]})
    .to_string();
    let stub = StubInvoker::auto().arc();
    stub.inner.lock().unwrap().inventory_json = Some(preset);
    let rig = git_rig(stub.clone());
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "vendor/v.rs", "v");
    commit_all(&rig.code_root, "init");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert_eq!(
        meta.files.done,
        vec!["src/a.rs".to_string()],
        "vendor 被盘点剔除"
    );
    assert!(!rig.info_root.join("vendor/v.rs.md").exists());

    // vendor 内修改（剔除目录沿用盘点裁决跳过）+ 新目录纳入 + 文档变更 touch
    write_file(&rig.code_root, "vendor/v.rs", "v2");
    write_file(&rig.code_root, "newdir/n.rs", "n");
    write_file(&rig.code_root, "docs/g.md", "指南内容");
    commit_all(&rig.code_root, "changes");
    let prev = history_len_of(&rig);
    rig.engine
        .generate(&root_of(&rig), GenMode::Incremental)
        .unwrap();
    let meta = wait_done_after(&rig, prev, 20_000).await;
    assert!(
        !rig.info_root.join("vendor/v.rs.md").exists(),
        "剔除目录变更不摘要（stale inventory 收敛）"
    );
    assert!(
        rig.info_root.join("newdir/n.rs.md").exists(),
        "inventory 无记录新目录 → 确定性规则纳入"
    );
    assert!(
        !rig.info_root.join("docs/g.md.md").exists(),
        "touch 无伴生面"
    );
    let mut done = meta.files.done.clone();
    done.sort();
    assert_eq!(
        done,
        vec!["newdir/n.rs".to_string(), "src/a.rs".to_string()]
    );
    // touch 触发重综合（目录综合聚合消费文档内容）
    let touched = stub
        .calls()
        .iter()
        .filter(|(_, u)| u.contains("指南内容"))
        .count();
    assert!(touched >= 1, "touch 应触发重综合消费文档内容");
}

#[tokio::test]
async fn incremental_honest_rejects() {
    if skip_no_git() {
        return;
    }
    let stub = StubInvoker::auto().arc();
    let rig = git_rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    commit_all(&rig.code_root, "init");
    let code = root_of(&rig);
    // ① 无 meta
    let err = rig
        .engine
        .generate(&code, GenMode::Incremental)
        .unwrap_err();
    assert!(err.contains("尚未生成过知识库"), "{err}");
    // ② 非 done 状态
    let mut meta = TiangongMeta::fresh();
    meta.status = "budget_parked".to_string();
    meta.save(&rig.info_root).unwrap();
    let err = rig
        .engine
        .generate(&code, GenMode::Incremental)
        .unwrap_err();
    assert!(err.contains("不可增量"), "{err}");
    // ③ 无锚（旧版生成或无 git 环境）
    let mut meta = TiangongMeta::fresh();
    meta.status = "done".to_string();
    meta.save(&rig.info_root).unwrap();
    let err = rig
        .engine
        .generate(&code, GenMode::Incremental)
        .unwrap_err();
    assert!(err.contains("无版本锚定"), "{err}");
    // ④ 无新提交（真跑 full 后直接增量）
    let prev = history_len_of(&rig);
    rig.engine.generate(&code, GenMode::Full).unwrap();
    wait_done_after(&rig, prev, 20_000).await;
    let err = rig
        .engine
        .generate(&code, GenMode::Incremental)
        .unwrap_err();
    assert!(err.contains("无新提交"), "{err}");
    // ⑤ 锚漂移（orphan 分支重写历史 → base 不在当前历史）
    git(&rig.code_root, &["checkout", "--orphan", "reborn"]);
    commit_all(&rig.code_root, "reborn");
    let err = rig
        .engine
        .generate(&code, GenMode::Incremental)
        .unwrap_err();
    assert!(err.contains("漂移"), "{err}");
}

#[tokio::test]
async fn incremental_parks_then_resume_completes() {
    if skip_no_git() {
        return;
    }
    let stub = StubInvoker::auto().arc();
    let rig = git_rig(stub.clone());
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    commit_all(&rig.code_root, "init");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    wait_status(&rig, "done", 20_000).await;

    // 调小保险丝 + 两文件都改 → 增量窗口处理 1 个即停车
    write_knowledge_config(
        rig._ws.path(),
        &json!({
            "enabled": true,
            "pairs": [pair_json(&rig.code_root, &rig.info_root)],
            "tiangong": {
                "max_files_per_run": 1,
                "concurrency": 1,
                "file_retry": 2,
                "single_file_read_cap_bytes": 524288
            }
        }),
    );
    write_file(&rig.code_root, "src/a.rs", "a2");
    write_file(&rig.code_root, "src/b.rs", "b2");
    commit_all(&rig.code_root, "changes");
    rig.engine
        .generate(&root_of(&rig), GenMode::Incremental)
        .unwrap();
    let meta = wait_status(&rig, "budget_parked", 15_000).await;
    assert_eq!(meta.version, 1, "停车不加版本");
    assert!(
        meta.incremental.is_some(),
        "增量状态持久挂 meta（磁盘=真相）"
    );
    assert_eq!(meta.files.done.len(), 1, "保险丝窗口只摘要 1 个");
    // 续跑：窗口 = resummarize − done → 补完另一个；受影响链重综合；收口
    rig.engine.resume(&root_of(&rig)).unwrap();
    let meta = wait_status(&rig, "done", 15_000).await;
    assert_eq!(meta.version, 2);
    assert!(meta.incremental.is_none(), "done 收口置 None");
    assert_eq!(meta.files.done.len(), 2);
    // 全量 done + 增量停车（BUG-20261231-021 落账）+ 续跑收口 done = 3 条。
    assert_eq!(meta.history.len(), 3);
    assert_eq!(meta.history[1].outcome, "budget_parked");
    // 增量经 resume 续跑收口：台账按产出方式记 incremental（回归锁——
    // 旧形态记 "resume"，增量出身在台账无痕）。
    assert_eq!(meta.history[2].mode, "incremental");
    assert!(rig.info_root.join("src/a.rs.md").exists());
    assert!(rig.info_root.join("src/b.rs.md").exists());
    assert!(rig.info_root.join("src/TIANGONG.md").exists());
    assert!(rig.info_root.join("TIANGONG.md").exists());
}

#[tokio::test]
async fn interrupted_incremental_resume_replays_delete_arm() {
    // 续跑路径不触 git——普通 rig + 手写 meta 即可
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    let mut meta = TiangongMeta::fresh();
    meta.version = 1;
    meta.status = TaskStatus::Interrupted.as_str().to_string();
    meta.phase = TaskPhase::Summarizing.as_str().to_string();
    meta.anchored_commit = Some("target".to_string());
    meta.files.done = vec!["src/old.rs".to_string(), "src/a.rs".to_string()];
    meta.files.synth_done = vec!["src".to_string()];
    meta.incremental = Some(IncrementalState {
        base_commit: "base".to_string(),
        target_commit: "target".to_string(),
        target_dirty: false,
        resummarize: vec!["src/a.rs".to_string()],
        delete: vec!["src/old.rs".to_string()],
        touch: vec![],
    });
    meta.save(&rig.info_root).unwrap();
    // 中断现场：删除臂伴生还在（崩溃在 remove_companions_for 之后落 meta
    // 之前/中皆可）+ a.rs 伴生陈旧
    write_file(&rig.info_root, "src/old.rs.md", "stale old");
    write_file(&rig.info_root, "src/a.rs.md", "stale a");

    rig.engine.resume(&root_of(&rig)).unwrap();
    let meta = wait_status(&rig, "done", 15_000).await;
    assert!(
        !rig.info_root.join("src/old.rs.md").exists(),
        "resume 幂等重放删除臂（崩溃安全）"
    );
    assert!(rig.info_root.join("src/a.rs.md").exists());
    let mut done = meta.files.done.clone();
    done.sort();
    assert_eq!(done, vec!["src/a.rs".to_string()], "删除臂摘出 done");
    assert!(meta.incremental.is_none());
    assert_eq!(meta.version, 2);
    // 中断增量经 resume 收口：台账记 incremental（产出方式），非 "resume"。
    assert_eq!(meta.history[0].mode, "incremental");
}

#[tokio::test]
async fn incremental_merges_surviving_gap_files() {
    if skip_no_git() {
        return;
    }
    // 主窗口 3 次 + 兜底轮 3 次全失败 → gap 保留（任务仍 done）
    let stub = StubInvoker::auto()
        .fail_file_first_k("src/broken.rs", 6)
        .arc();
    let rig = git_rig(stub.clone());
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/broken.rs", "broken");
    commit_all(&rig.code_root, "init");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert_eq!(meta.files.gap.len(), 1, "兜底轮耗尽后 gap 诚实保留");

    // 修改 a + broken 并提交 → 增量把仍在盘的 gap 文件并入重试
    write_file(&rig.code_root, "src/a.rs", "a2");
    write_file(&rig.code_root, "src/broken.rs", "fixed");
    commit_all(&rig.code_root, "changes");
    let prev = history_len_of(&rig);
    rig.engine
        .generate(&root_of(&rig), GenMode::Incremental)
        .unwrap();
    let meta = wait_done_after(&rig, prev, 20_000).await;
    assert!(
        meta.files.gap.is_empty(),
        "gap 并入后本轮成功 → 清空：{:?}",
        meta.files.gap
    );
    let mut done = meta.files.done.clone();
    done.sort();
    assert_eq!(
        done,
        vec!["src/a.rs".to_string(), "src/broken.rs".to_string()]
    );
    assert_eq!(meta.version, 2);
    assert_eq!(meta.history[1].mode, "incremental");
}

#[tokio::test]
async fn incremental_pure_gap_topup_without_new_commits() {
    if skip_no_git() {
        return;
    }
    // 主窗口 + 兜底轮全失败 → done with gap；此后**无新提交**（head ==
    // base）。P2（2026-12-04 第二轮自查）：LLM 故障造成的 gap 与文件变更
    // 无关，故障恢复后无新提交也应可增量补跑——旧行为此处「无新提交」
    // 诚实拒绝，gap 冻结至全量重建（死局）。
    let stub = StubInvoker::auto()
        .fail_file_first_k("src/broken.rs", 6)
        .arc();
    let rig = git_rig(stub.clone());
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/broken.rs", "broken");
    let base = commit_all(&rig.code_root, "init");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert_eq!(meta.files.gap.len(), 1, "兜底轮耗尽后 gap 诚实保留");

    // 无新提交 + 存量 gap → 纯 gap 补跑放行（窗口仅 gap 文件，锚不动）。
    let prev = history_len_of(&rig);
    rig.engine
        .generate(&root_of(&rig), GenMode::Incremental)
        .unwrap();
    let meta = wait_done_after(&rig, prev, 20_000).await;
    assert!(
        meta.files.gap.is_empty(),
        "纯 gap 补跑成功 → gap 清空：{:?}",
        meta.files.gap
    );
    assert_eq!(
        meta.anchored_commit.as_deref(),
        Some(base.as_str()),
        "纯 gap 补跑锚不动（无变更可前移）"
    );
    assert_eq!(meta.version, 2);

    // 收口后 gap 已空 → 下一次无新提交增量回归旧语义诚实拒绝。
    let err = rig
        .engine
        .generate(&root_of(&rig), GenMode::Incremental)
        .unwrap_err();
    assert!(err.contains("无新提交"), "gap 清空后拒绝应回归: {err}");
}

#[test]
fn sweep_stale_tiangong_docs_removes_dead_dirs() {
    let dir = TempDir::new().unwrap();
    write_file(dir.path(), "src/TIANGONG.md", "s");
    write_file(dir.path(), "util/TIANGONG.md", "u");
    write_file(dir.path(), "TIANGONG.md", "root");
    write_file(dir.path(), "src/lib.rs.md", "伴生不在清扫面");
    sweep_stale_tiangong_docs(dir.path(), &BTreeSet::from([".".to_string()]));
    assert!(!dir.path().join("src/TIANGONG.md").exists());
    assert!(!dir.path().join("util/TIANGONG.md").exists());
    assert!(dir.path().join("TIANGONG.md").exists(), "根文档保留");
    assert!(
        dir.path().join("src/lib.rs.md").exists(),
        "清扫只动 TIANGONG.md"
    );
    // live 集合内的目录文档保留
    write_file(dir.path(), "src/TIANGONG.md", "s2");
    sweep_stale_tiangong_docs(
        dir.path(),
        &BTreeSet::from([".".to_string(), "src".to_string()]),
    );
    assert!(dir.path().join("src/TIANGONG.md").exists());
    assert!(!dir.path().join("util/TIANGONG.md").exists());
}

#[tokio::test]
async fn full_family_sweeps_orphan_companions() {
    // 无 git——full 孤儿清扫是删除收敛兜底（无锚库也能自愈）
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert_eq!(meta.files.done.len(), 2);
    // 源文件删除后全量重跑 → 孤儿伴生清扫
    std::fs::remove_file(rig.code_root.join("src/a.rs")).unwrap();
    let prev = history_len_of(&rig);
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_done_after(&rig, prev, 20_000).await;
    assert!(
        !rig.info_root.join("src/a.rs.md").exists(),
        "孤儿伴生随 full 清扫"
    );
    let mut done = meta.files.done.clone();
    done.sort();
    assert_eq!(done, vec!["src/b.rs".to_string()]);
    assert_eq!(meta.version, 2);
}

#[tokio::test]
async fn full_backs_up_and_incremental_does_not() {
    if skip_no_git() {
        return;
    }
    let stub = StubInvoker::auto().arc();
    let rig = git_rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    commit_all(&rig.code_root, "init");
    // 首次 full：info_root 空 → 无备份对象
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    wait_status(&rig, "done", 20_000).await;
    assert!(backup_names(rig._ws.path()).is_empty());
    // 第二次 full：备份 v1 → 覆盖重建
    write_file(&rig.code_root, "src/a.rs", "a2");
    commit_all(&rig.code_root, "changes");
    let prev = history_len_of(&rig);
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    wait_done_after(&rig, prev, 20_000).await;
    let names = backup_names(rig._ws.path());
    assert_eq!(names.len(), 1, "full 前备份一份：{names:?}");
    assert!(names[0].contains("_v000001_"), "备份名带版本：{names:?}");
    // 增量：非破坏性 → 不备份
    write_file(&rig.code_root, "src/a.rs", "a3");
    commit_all(&rig.code_root, "changes2");
    let prev = history_len_of(&rig);
    rig.engine
        .generate(&root_of(&rig), GenMode::Incremental)
        .unwrap();
    wait_done_after(&rig, prev, 20_000).await;
    assert_eq!(backup_names(rig._ws.path()).len(), 1, "增量不备份");
}

#[test]
fn zip_backup_content_and_prune_keep_five() {
    let ws = TempDir::new().unwrap();
    let info = TempDir::new().unwrap();
    write_file(info.path(), "src/lib.rs.md", "companion");
    write_file(info.path(), "TIANGONG.md", "root doc");
    for v in 1..=6u64 {
        zip_backup_library(ws.path(), "label", info.path(), v).unwrap();
    }
    let names = backup_names(ws.path());
    assert_eq!(names.len(), 5, "保留最近 5 份：{names:?}");
    assert!(
        !names.iter().any(|n| n.contains("_v000001_")),
        "最旧被清：{names:?}"
    );
    assert!(names.iter().any(|n| n.contains("_v000006_")));
    // zip 内容可读回（zip 9 name() 返回 Result——失败条目当无此条）
    let f = std::fs::File::open(backup_dir_of(ws.path()).join(&names[0])).unwrap();
    let mut z = zip::ZipArchive::new(std::io::BufReader::new(f)).unwrap();
    let mut entries: Vec<String> = (0..z.len())
        .filter_map(|i| z.by_index(i).ok()?.name().ok().map(|s| s.to_string()))
        .collect();
    entries.sort();
    assert_eq!(
        entries,
        vec!["TIANGONG.md", "src/lib.rs.md"],
        "嵌套路径保平铺相对形态"
    );
}

#[test]
fn prune_backups_zero_padded_version_ordering() {
    // 回归锁：版本补零前「v9 > v10」字典序翻转会误删最新备份
    let dir = TempDir::new().unwrap();
    let owner = backup_owner_id("p", "info");
    for (v, ts) in [
        ("000009", "20260101-000000.000"),
        ("000010", "20260102-000000.000"),
        ("000002", "20260103-000000.000"),
    ] {
        let path = dir.path().join(format!("{owner}_v{v}_{ts}-test.zip"));
        let mut archive = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        archive.set_comment(owner.as_str()).unwrap();
        archive.finish().unwrap();
    }
    prune_backups(dir.path(), &owner, 1);
    let names: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec![format!("{owner}_v000010_20260102-000000.000-test.zip")],
        "保留时间最新（数值序 v10）"
    );
}

#[test]
fn zip_entry_rel_name_slip_defense() {
    // slip 防御单点——合法相对路径归一放行，越界形态全拒。
    assert_eq!(zip_entry_rel_name("src/a.rs"), Some("src/a.rs".to_string()));
    assert_eq!(
        zip_entry_rel_name("src\\a.rs"),
        Some("src/a.rs".to_string())
    );
    assert_eq!(zip_entry_rel_name("./a/./b.rs"), Some("a/b.rs".to_string()));
    assert_eq!(zip_entry_rel_name("a//b"), Some("a/b".to_string()));
    assert_eq!(zip_entry_rel_name("../evil"), None);
    assert_eq!(zip_entry_rel_name("a/../b"), None);
    assert_eq!(zip_entry_rel_name("/abs"), None);
    // 冒号防线平台感知（C，2026-12-04 第三轮自查）：Windows 恒拒（盘符
    // /ADS `file:stream`）；Unix 冒号是合法文件名字符——放行（恢复目标
    // 平台语义，由恢复侧平台决定）。
    if cfg!(windows) {
        assert_eq!(zip_entry_rel_name("C:/evil"), None);
        assert_eq!(zip_entry_rel_name("src/a:b.md"), None);
    } else {
        assert_eq!(zip_entry_rel_name("C:/evil"), Some("C:/evil".to_string()));
        assert_eq!(
            zip_entry_rel_name("src/a:b.md"),
            Some("src/a:b.md".to_string())
        );
    }
    assert_eq!(zip_entry_rel_name(""), None);
    assert_eq!(zip_entry_rel_name("."), None);
    // BUG-20261208-058：保留设备名主干恒拒（跨平台一致，真相源 zip_util）；
    // 带扩展名的保留主干（nul.txt）同拒；形近合法名（console.md）不误伤。
    assert_eq!(zip_entry_rel_name("CON"), None);
    assert_eq!(zip_entry_rel_name("src/CON"), None);
    assert_eq!(zip_entry_rel_name("nul.txt"), None);
    assert_eq!(zip_entry_rel_name("com1/aux.md"), None);
    assert_eq!(
        zip_entry_rel_name("console.md"),
        Some("console.md".to_string())
    );
    assert_eq!(
        zip_entry_rel_name("src/a.con"),
        Some("src/a.con".to_string())
    );
    // BUG-20261218-017：主干带尾随空格（Win32 先剥尾随再比对设备名）+ 尾随
    // 点/空格组件（落盘别名互覆）恒拒；`.` 归一臂不受影响。
    assert_eq!(zip_entry_rel_name("NUL "), None);
    assert_eq!(zip_entry_rel_name("nul .txt"), None);
    assert_eq!(zip_entry_rel_name("a.md."), None);
    assert_eq!(zip_entry_rel_name("src/b.md "), None);
    assert_eq!(zip_entry_rel_name("dir."), None);
    assert_eq!(zip_entry_rel_name("./a/./b.md"), Some("a/b.md".to_string()));
    assert_eq!(
        zip_entry_rel_name("a.b .c.txt"),
        Some("a.b .c.txt".to_string()),
        "段间空格合法，不误伤"
    );
}

#[test]
fn parse_backup_name_and_archive_validation() {
    // 引擎产物文件名从尾部解析（prefix 内含 `_`）+ 入口闸拒绝形态。
    let (v, ts) = parse_backup_name("C__code_x_v000003_20261204-153012.123.zip");
    assert_eq!(v, Some(3));
    assert_eq!(ts.as_deref(), Some("20261204-153012.123"));
    assert_eq!(parse_backup_name("random.zip").0, None, "非引擎形态");
    assert_eq!(parse_backup_name("x_vabc_2026.zip").0, None, "版本非数字");
    assert_eq!(parse_backup_name("x_v1_2026.zip").0, None, "版本非 6 位");
    assert!(validate_archive_name("a_b_v000001_2026.zip").is_ok());
    assert!(validate_archive_name("../evil.zip").is_err());
    assert!(validate_archive_name("a/b.zip").is_err());
    assert!(validate_archive_name("a\\b.zip").is_err());
    assert!(validate_archive_name("noext").is_err());
    assert!(validate_archive_name("").is_err());
}

#[tokio::test]
async fn backup_list_restore_delete_roundtrip() {
    // 备份清单（归属正算 + 版本/时间解析）→ 恢复（旧 meta 回带 +
    // 当前库自动备份 + 第二代伴生清扫）→ 删除（含非法名/不存在拒绝）。
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub.clone());
    write_file(&rig.code_root, "src/a.rs", "a");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    wait_status(&rig, "done", 20_000).await;
    // 首代空库无备份；改文件后二次 full → v1 备份落库。
    write_file(&rig.code_root, "src/a.rs", "a2");
    write_file(&rig.code_root, "src/new.rs", "n");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    wait_done_after(&rig, 1, 20_000).await;
    let list = rig.engine.backups().unwrap();
    assert_eq!(list.len(), 1, "二次 full 产生一份备份: {list:?}");
    assert_eq!(
        list[0].matched_code_root.as_deref(),
        Some(root_of(&rig).as_str()),
        "归属正算命中本配对"
    );
    assert_eq!(list[0].version, Some(1));
    assert!(list[0].created_at.is_some());
    let archive = list[0].archive.clone();

    // 恢复 → 库回第一代（meta version=1、第二代伴生消失）；恢复前当前
    // 库（第二代）自动备份 → 清单 2 份。
    rig.engine.backup_restore(&root_of(&rig), &archive).unwrap();
    let meta = TiangongMeta::load(&rig.info_root).unwrap();
    assert_eq!(meta.version, 1, "恢复带回旧 meta");
    assert!(
        !rig.info_root.join("src/new.rs.md").exists(),
        "第二代伴生随恢复消失"
    );
    let restored = std::fs::read_to_string(rig.info_root.join("src/a.rs.md")).unwrap();
    assert!(
        restored.contains("src/a.rs"),
        "第一代摘要内容回带: {restored}"
    );
    let list2 = rig.engine.backups().unwrap();
    assert_eq!(list2.len(), 2, "恢复前自动备份当前库: {list2:?}");

    // 删除：合法删除一份；不存在/非法名诚实拒绝；跨库恢复拒绝。
    rig.engine.backup_delete(&list2[0].archive).unwrap();
    assert_eq!(rig.engine.backups().unwrap().len(), 1);
    assert!(rig.engine.backup_delete("ghost.zip").is_err());
    assert!(rig.engine.backup_delete("../evil.zip").is_err());
    let foreign = "not_this_pair_v000001_20261204-000000.000.zip".to_string();
    assert!(
        rig.engine.backup_restore(&root_of(&rig), &foreign).is_err(),
        "跨库恢复拒绝"
    );
    // 孤儿标记：手放一个异前缀 zip → 清单里 matched=None。
    let orphan = backup_dir_of(rig._ws.path()).join("orphan_v000001_2026.zip");
    std::fs::write(&orphan, b"z").unwrap();
    let list3 = rig.engine.backups().unwrap();
    let entry = list3
        .iter()
        .find(|e| e.archive == "orphan_v000001_2026.zip");
    assert!(entry.is_some(), "孤儿条目在清单: {list3:?}");
    assert_eq!(entry.unwrap().matched_code_root, None, "孤儿标记");
}

#[test]
fn backup_prefix_collision_isolation() {
    let ws = TempDir::new().unwrap();
    let base = TempDir::new().unwrap();
    let work = base.path().join("team").join("app");
    let workflow = base.path().join("team_app");
    let kb1 = base.path().join("kb-a");
    let kb2 = base.path().join("kb-b");
    for d in [&work, &workflow, &kb1, &kb2] {
        std::fs::create_dir_all(d).unwrap();
    }
    write_knowledge_config(
        ws.path(),
        &json!({
            "enabled": true,
            "pairs": [pair_json(&work, &kb1), pair_json(&workflow, &kb2)],
            "tiangong": {}
        }),
    );
    let engine = TiangongEngine::new(
        ws.path().to_path_buf(),
        StubInvoker::auto().arc(),
        Arc::new(EstopState::new()),
        "stub-model".to_string(),
        None,
    );
    let work_root = work.to_string_lossy();
    let workflow_root = workflow.to_string_lossy();
    let legacy_prefix = nemesis_utils::sanitize_path_segment(&work_root);
    assert_eq!(
        legacy_prefix,
        nemesis_utils::sanitize_path_segment(&workflow_root)
    );
    write_file(&kb1, "note.md", "first project");
    write_file(&kb2, "note.md", "second project");
    let file_work = zip_backup_library(ws.path(), &work_root, &kb1, 1).unwrap();
    let file_flow = zip_backup_library(ws.path(), &workflow_root, &kb2, 1).unwrap();
    let arch_work = file_work.file_name().unwrap().to_str().unwrap();
    let arch_flow = file_flow.file_name().unwrap().to_str().unwrap();
    assert_ne!(arch_work, arch_flow);
    let dir = backup_dir_of(ws.path());
    let legacy = format!("{legacy_prefix}_v000001_20261204-000000.000.zip");
    let mut zip = zip::ZipWriter::new(std::fs::File::create(dir.join(&legacy)).unwrap());
    zip.start_file("note.md", zip::write::SimpleFileOptions::default())
        .unwrap();
    zip.write_all(b"legacy without an owner record").unwrap();
    zip.finish().unwrap();
    let renamed = format!(
        "{}_v000001_20261204-000000.000-test.zip",
        backup_owner_id(&work_root, &kb1.to_string_lossy())
    );
    std::fs::copy(&file_flow, dir.join(&renamed)).unwrap();

    let list = engine.backups().unwrap();
    let m_work = list.iter().find(|e| e.archive == arch_work).unwrap();
    let m_flow = list.iter().find(|e| e.archive == arch_flow).unwrap();
    assert_eq!(
        m_work.matched_code_root.as_deref(),
        Some(work_root.as_ref())
    );
    assert_eq!(
        m_flow.matched_code_root.as_deref(),
        Some(workflow_root.as_ref()),
    );
    for (name, reason) in [
        (arch_flow, "不属于该配对"),
        (&legacy, "缺少可验证的项目归属"),
        (&renamed, "项目归属不一致"),
    ] {
        let err = engine.backup_restore(&work_root, name).unwrap_err();
        assert!(err.contains(reason), "实际: {err}");
    }
    assert!(
        list.iter()
            .any(|e| e.archive == legacy && e.matched_code_root.is_none())
    );
    assert!(
        list.iter()
            .any(|e| e.archive == renamed && e.matched_code_root.is_none())
    );
    assert_eq!(
        std::fs::read_to_string(kb1.join("note.md")).unwrap(),
        "first project"
    );
    assert_eq!(
        std::fs::read_to_string(kb2.join("note.md")).unwrap(),
        "second project"
    );

    write_file(&kb1, "note.md", "changed");
    engine.backup_restore(&work_root, arch_work).unwrap();
    assert_eq!(
        std::fs::read_to_string(kb1.join("note.md")).unwrap(),
        "first project"
    );
    for version in 2..=6 {
        zip_backup_library(ws.path(), &work_root, &kb1, version).unwrap();
    }
    assert!(!file_work.exists());
    assert!(file_flow.exists());
    assert!(dir.join(&legacy).exists());
    assert!(dir.join(&renamed).exists());
    assert_eq!(
        engine
            .backups()
            .unwrap()
            .iter()
            .filter(|e| e.matched_code_root.as_deref() == Some(work_root.as_ref()))
            .count(),
        5
    );

    // 删除另一个配对不能让旧备份被猜成当前项目所有。
    write_knowledge_config(ws.path(), &default_pair(&work, &kb1));
    assert!(
        engine
            .backup_restore(&work_root, &legacy)
            .unwrap_err()
            .contains("缺少可验证的项目归属")
    );
    assert!(
        engine
            .backups()
            .unwrap()
            .iter()
            .any(|e| e.archive == legacy && e.matched_code_root.is_none())
    );

    // 同一代码目录改配另一知识库时，原库备份也不能写入新库。
    write_knowledge_config(ws.path(), &default_pair(&work, &kb2));
    let list = engine.backups().unwrap();
    let old_library_backup = list
        .iter()
        .find(|e| {
            backup_name_owner(&e.archive)
                == Some(backup_owner_id(&work_root, &kb1.to_string_lossy()).as_str())
                && e.version == Some(6)
        })
        .unwrap();
    assert!(old_library_backup.matched_code_root.is_none());
    let err = engine
        .backup_restore(&work_root, &old_library_backup.archive)
        .unwrap_err();
    assert!(err.contains("不属于该配对"), "实际: {err}");
    assert_eq!(
        std::fs::read_to_string(kb2.join("note.md")).unwrap(),
        "second project"
    );
}

#[test]
fn backup_restore_rejects_parked_and_running_meta() {
    // B（2026-12-04 第三轮自查）：恢复整库覆盖 meta——停车现场
    // （paused/budget_parked/interrupted，resume 集恰是这三态）与遗留
    // running meta 必须拒；done 放行（既有 roundtrip 用例覆盖成功链）。
    let ws = TempDir::new().unwrap();
    let code = TempDir::new().unwrap();
    let info = TempDir::new().unwrap();
    write_knowledge_config(ws.path(), &default_pair(code.path(), info.path()));
    let engine = TiangongEngine::new(
        ws.path().to_path_buf(),
        StubInvoker::auto().arc(),
        Arc::new(EstopState::new()),
        "stub-model".to_string(),
        None,
    );
    let owner = backup_owner_id(
        &code.path().to_string_lossy(),
        &info.path().to_string_lossy(),
    );
    let dir = backup_dir_of(ws.path());
    std::fs::create_dir_all(&dir).unwrap();
    let archive = format!("{owner}_v000001_20261204-000000.000-test.zip");
    std::fs::write(dir.join(&archive), b"z").unwrap();
    for st in ["paused", "budget_parked", "interrupted", "running"] {
        let mut meta = TiangongMeta::fresh();
        meta.status = st.to_string();
        meta.save(info.path()).unwrap();
        let err = engine
            .backup_restore(code.path().to_string_lossy().as_ref(), &archive)
            .unwrap_err();
        if st == "running" {
            assert!(err.contains("遗留 running"), "({st}) 实际: {err}");
        } else {
            assert!(err.contains("停车任务"), "({st}) 实际: {err}");
        }
        assert!(err.contains(st), "错误文案带状态（{st}）: {err}");
    }
    // done 态放行（闸只挡未完成态）：真 zip 单条目 → 恢复成功落盘。
    let mut meta = TiangongMeta::fresh();
    meta.status = TaskStatus::Done.as_str().to_string();
    meta.save(info.path()).unwrap();
    let zf = std::fs::File::create(dir.join(&archive)).unwrap();
    let mut zw = zip::ZipWriter::new(zf);
    zw.set_comment(owner.as_str()).unwrap();
    zw.start_file("note.md", zip::write::SimpleFileOptions::default())
        .unwrap();
    use std::io::Write as _;
    zw.write_all(b"restored").unwrap();
    zw.finish().unwrap();
    engine
        .backup_restore(code.path().to_string_lossy().as_ref(), &archive)
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(info.path().join("note.md")).unwrap(),
        "restored",
        "done 态闸放行、恢复落盘"
    );
}

#[test]
fn resolve_pair_rejects_workspace_overlap() {
    // （2026-12-04 第二轮自查） 项目目录落在工作区内 → 拒（生成会把
    // 工作区扫描进库）；info_root ⊆ workspace 是合法形态（隔离部署惯例）。
    let stub = StubInvoker::auto().arc();
    let ws = TempDir::new().unwrap();
    let info = TempDir::new().unwrap();
    let code_inside = ws.path().join("proj");
    std::fs::create_dir_all(&code_inside).unwrap();
    write_knowledge_config(ws.path(), &default_pair(&code_inside, info.path()));
    let (tx, _rx) = mpsc::unbounded_channel();
    let engine = Arc::new(TiangongEngine::new(
        ws.path().to_path_buf(),
        stub,
        Arc::new(EstopState::new()),
        "stub-model".to_string(),
        Some(tx),
    ));
    let err = engine
        .resolve_pair(&code_inside.to_string_lossy())
        .unwrap_err();
    assert!(err.contains("工作区重叠"), "拒绝应说明工作区重叠: {err}");
    // info_root ⊆ workspace 合法（code 仍在工作区外）。
    let code2 = TempDir::new().unwrap();
    let info_inside = ws.path().join("kb");
    std::fs::create_dir_all(&info_inside).unwrap();
    write_knowledge_config(ws.path(), &default_pair(code2.path(), &info_inside));
    assert!(
        engine.resolve_pair(&code2.path().to_string_lossy()).is_ok(),
        "info_root ⊆ workspace 不应被拒"
    );
    // BUG-20261204-052：info_root 反含工作区（祖先方向）→ 拒——full 族
    // 清扫面会删到工作区无关 .md。info 取 ws 父目录（纯路径判定无 IO）。
    let code3 = TempDir::new().unwrap();
    let info_parent = ws.path().parent().unwrap().to_path_buf();
    write_knowledge_config(ws.path(), &default_pair(code3.path(), &info_parent));
    let err = engine
        .resolve_pair(&code3.path().to_string_lossy())
        .unwrap_err();
    assert!(
        err.contains("包含 bot 工作区"),
        "拒绝应说明知识库目录包含工作区: {err}"
    );
    // 相等同罪（info_root == workspace = 清扫面就是工作区）。
    let code4 = TempDir::new().unwrap();
    write_knowledge_config(ws.path(), &default_pair(code4.path(), ws.path()));
    let err = engine
        .resolve_pair(&code4.path().to_string_lossy())
        .unwrap_err();
    assert!(
        err.contains("包含 bot 工作区"),
        "info_root == workspace 应同拒: {err}"
    );
}

#[tokio::test]
async fn estop_release_auto_resumes() {
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    // tokio 上下文内 attach（无 runtime 时诚实跳过——同步测试不 spawn）
    rig.engine.attach_estop_release_watcher();
    rig.engine.estop.trigger();
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    wait_status(&rig, "paused", 15_000).await;
    // 注册发生在 finish_by_stop（meta 保存后同步注册）——留一拍
    tokio::time::sleep(Duration::from_millis(100)).await;
    rig.engine.estop.release();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert_eq!(meta.version, 1);
    // estop 停车落账（BUG-20261231-021）+ 自动续跑收口 = 2 条；台账均记
    // full（产出方式；resume 只是执行细节，不进台账）。
    assert_eq!(meta.history.len(), 2);
    assert_eq!(meta.history[0].outcome, "paused");
    assert_eq!(meta.history[1].outcome, "done");
    assert_eq!(meta.history[1].mode, "full");
}

// ── 盘点分片（真仓库试点规模根修）─────────────────────────────────────

fn synthetic_listing(dirs: &[&str], files: &[&str]) -> TreeListing {
    TreeListing {
        dirs: dirs.iter().map(|s| s.to_string()).collect(),
        files: files.iter().map(|s| s.to_string()).collect(),
        truncated: false,
    }
}

#[test]
fn inventory_chunks_small_tree_single_chunk_with_hints() {
    let listing = synthetic_listing(
        &[".", "src", "docs"],
        &["a.rs", "src/a.rs", "src/b.rs", "src/inner/c.rs"],
    );
    let chunks = build_inventory_chunks(&listing);
    assert_eq!(chunks.len(), 1, "小树单分片");
    let c = &chunks[0];
    assert!(c.contains("D ."));
    assert!(c.contains("D src"));
    assert!(c.contains("D docs"));
    // 直系文件提示：src 的直系文件是 a.rs/b.rs（inner/c.rs 属 inner 不属 src）
    assert!(c.contains("· a.rs, b.rs"), "src 提示行缺失: {c}");
    assert!(!c.contains("inner/c.rs"), "提示只带 basename 不带子路径");
    // 提示行不得以 "D " 开头（桩判别只扫 D 行——提示行必须不被误当目录）
    for line in c.lines() {
        assert!(
            !line.starts_with("D ") || !line.contains('·'),
            "提示行形态破坏 D 行契约: {line}"
        );
    }
}

#[test]
fn inventory_chunks_hint_folds_overflow_with_count() {
    let files: Vec<String> = (0..10).map(|i| format!("src/f{i:02}.rs")).collect();
    let refs: Vec<&str> = files.iter().map(|s| s.as_str()).collect();
    let listing = synthetic_listing(&[".", "src"], &refs);
    let chunks = build_inventory_chunks(&listing);
    let c = &chunks[0];
    assert!(c.contains("f07.rs"), "应展示前 8 个名字");
    assert!(!c.contains("f08.rs"), "超出 8 个折叠");
    assert!(c.contains("(+2)"), "溢出计数注记缺失: {c}");
}

#[test]
fn inventory_chunks_split_oversized_bucket_by_subtree() {
    // 单一顶层桶超限：400 个 long-name 子目录 ≈ 400×90 = 36K > 16K → 必分片；
    // 同级组件各不相同 → 按子组件细分；每目录恰好出现一次、每片 ≤ cap。
    let mut dirs: Vec<String> = (0..400)
        .map(|i| {
            format!(
                "big/segment-{i:03}/{}-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                i
            )
        })
        .collect();
    dirs.insert(0, ".".to_string());
    let listing = TreeListing {
        dirs,
        files: vec!["big/segment-000/x.rs".to_string()],
        truncated: false,
    };
    let chunks = build_inventory_chunks(&listing);
    assert!(chunks.len() >= 2, "超限桶必须分片，实得 {}", chunks.len());
    for c in &chunks {
        assert!(c.len() <= INVENTORY_CHUNK_CAP_CHARS, "分片超帽 {}", c.len());
    }
    // 每目录恰好一次、全覆盖
    let mut seen: Vec<&str> = Vec::new();
    for c in &chunks {
        for line in c.lines() {
            if let Some(p) = line.strip_prefix("D ") {
                seen.push(p.trim());
            }
        }
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), listing.dirs.len(), "去重后应全覆盖");
    for d in &listing.dirs {
        assert!(seen.binary_search(&d.as_str()).is_ok(), "缺目录 {d}");
    }
}

#[test]
fn inventory_chunks_flat_oversized_splits_without_subtree() {
    // 平坦超限（大量根级 long-name 目录）：单行组不可再分 → 逐行装片；
    // 断言分片数、帽、全覆盖。
    let dirs: Vec<String> = (0..300)
        .map(|i| {
            format!(
                "{}-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                i
            )
        })
        .collect();
    let listing = TreeListing {
        dirs: {
            let mut v = vec![".".to_string()];
            v.extend(dirs.iter().cloned());
            v
        },
        files: Vec::new(),
        truncated: false,
    };
    let chunks = build_inventory_chunks(&listing);
    assert!(chunks.len() >= 2);
    let mut count = 0usize;
    for c in &chunks {
        assert!(
            c.len() <= INVENTORY_CHUNK_CAP_CHARS + 64,
            "分片超帽 {}",
            c.len()
        );
        count += c.lines().filter(|l| l.starts_with("D ")).count();
    }
    assert_eq!(count, listing.dirs.len(), "全覆盖");
}

#[test]
fn merge_inventory_dedupes_keep_first() {
    let mk = |p: &str| DirClass {
        path: p.to_string(),
        category: "code".to_string(),
        include: true,
        reason: "r".to_string(),
    };
    // 片 2 重复 src（模型跨片自补条目）→ keep-first；未入投影条目
    // （ghost / 黑名单剪枝目录）**刻意保留**——stale 收敛契约依赖
    // 枚举外目录的裁决（见 merge_inventory_dirs 文档注记）。
    let parts = vec![vec![mk("."), mk("src")], vec![mk("src"), mk("ghost")]];
    let mut merged = Vec::new();
    merge_inventory_dirs(parts, &mut merged);
    let paths: Vec<&str> = merged.iter().map(|d| d.path.as_str()).collect();
    assert_eq!(
        paths,
        vec![".", "src", "ghost"],
        "keep-first 去重，枚举外条目保留"
    );
}

#[tokio::test]
async fn multi_chunk_inventory_full_run_completes() {
    // 真实目录树 >16K 字符 → 盘点分多片 → 全链跑通、台账全覆盖、
    // meta 有界截断投影正确（total_dirs 全量、dirs ≤ 512）。
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub.clone());
    // big/ 下 600 个双子目录（dir-XXXX + inner）≈ 1200 目录 ≈ 36K+ 字符
    let mut expected = 2usize; // "." + "big"（create_dir_all 隐式建的父目录）
    for i in 0..600u32 {
        let d = format!("big/dir-{i:04}");
        std::fs::create_dir_all(rig.code_root.join(&d)).unwrap();
        std::fs::create_dir_all(rig.code_root.join(format!("{d}/inner"))).unwrap();
        expected += 2;
        if i % 200 == 0 {
            write_file(&rig.code_root, &format!("{d}/inner/f{i}.rs"), "x");
        }
    }
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 60_000).await;
    assert_eq!(meta.inventory.total_dirs, expected, "盘点台账全量计数");
    assert!(
        meta.inventory.truncated || meta.inventory.dirs.len() == expected.min(512),
        "有界投影一致"
    );
    let inv_calls = stub
        .calls()
        .iter()
        .filter(|(r, _)| r == "inventory")
        .count();
    assert!(inv_calls >= 2, "应分多片调用盘点，实得 {inv_calls}");
    // done 面覆盖全部实文件（3 个 inner 文件）
    assert_eq!(meta.files.done.len(), 3);
    assert_eq!(meta.files.gap.len(), 0);
}

// ── 多作用域 pair 解析纯函数（2026-12-07 发现①跨作用域生成）──────────────
// ScopeConfig 直接构造（bridge 槽是 nemesis-web pub(crate)，nemesisbot
// 测试够不着——纯函数面测试喂输入即可，bridge 接线是薄层不加测试后门）。

fn sc(scope: &str, scope_name: &str, enabled: bool, pairs: Vec<(&str, &str)>) -> ScopeConfig {
    ScopeConfig {
        scope: scope.to_string(),
        scope_name: scope_name.to_string(),
        cfg: KnowledgeConfig {
            enabled,
            pairs: pairs
                .into_iter()
                .map(|(c, i)| KnowledgePair {
                    code_root: c.to_string(),
                    info_root: i.to_string(),
                    tiangong_load: nemesis_config::knowledge::TIANGONG_LOAD_POINTER.to_string(),
                })
                .collect(),
            tiangong: None,
        },
    }
}

#[test]
fn scopes_first_hit_enabled_scope_wins() {
    // main + 项目两作用域各有一条同 code_root 配对（不同 info_root）——
    // 两个 enabled → first-hit（main 在前）胜出，scope 标签返回 main。
    let tmp = TempDir::new().unwrap();
    let code = tmp.path().join("proj-a");
    std::fs::create_dir_all(&code).unwrap();
    let ws = TempDir::new().unwrap();
    let code_s = code.to_string_lossy().replace('\\', "/");
    let scopes = vec![
        sc("main", "main", true, vec![(&code_s, "D:/kb/a-main")]),
        sc("p1", "项目一", true, vec![(&code_s, "D:/kb/a-proj")]),
    ];
    let (scope, pair, _) =
        resolve_pair_from_scopes(&scopes, &code_s, ws.path()).expect("main 先命中");
    assert_eq!(scope, "main");
    assert_eq!(pair.info_root, "D:/kb/a-main");
}

#[test]
fn scopes_disabled_match_reports_scope_label() {
    // 只存在于 disabled 作用域的匹配 → 精确文案带作用域显示名（比笼统
    // 「未找到」可诊断）。
    let tmp = TempDir::new().unwrap();
    let code = tmp.path().join("proj-b");
    std::fs::create_dir_all(&code).unwrap();
    let ws = TempDir::new().unwrap();
    let code_s = code.to_string_lossy().replace('\\', "/");
    let scopes = vec![
        sc("main", "main", true, vec![]),
        sc("p2", "项目二", false, vec![(&code_s, "D:/kb/b")]),
    ];
    let err = resolve_pair_from_scopes(&scopes, &code_s, ws.path()).unwrap_err();
    assert!(
        err.contains("项目二") && err.contains("未启用"),
        "应带作用域显示名的精确文案：{err}"
    );
}

#[test]
fn scopes_all_miss_reports_not_found() {
    let ws = TempDir::new().unwrap();
    let scopes = vec![
        sc("main", "main", true, vec![]),
        sc("p3", "项目三", true, vec![("C:/other/proj", "D:/kb/x")]),
    ];
    let err = resolve_pair_from_scopes(&scopes, "C:/nowhere/proj", ws.path()).unwrap_err();
    assert!(err.contains("未找到该项目目录对应的配对"), "实际：{err}");
}

#[test]
fn scopes_shared_info_root_across_scopes_rejected() {
    // 跨作用域 info_root 共享（另一条在不同作用域、不同 code_root）→ 拒。
    // disabled 作用域的共享同样拒（写互踩与开关无关）。
    let tmp = TempDir::new().unwrap();
    let code = tmp.path().join("proj-c");
    std::fs::create_dir_all(&code).unwrap();
    let ws = TempDir::new().unwrap();
    let code_s = code.to_string_lossy().replace('\\', "/");
    let scopes = vec![
        sc("main", "main", true, vec![(&code_s, "D:/kb/shared")]),
        sc(
            "p4",
            "项目四",
            false,
            vec![("C:/other/proj", "D:/kb/shared")],
        ),
    ];
    let err = resolve_pair_from_scopes(&scopes, &code_s, ws.path()).unwrap_err();
    assert!(
        err.contains("被多个配对共享"),
        "跨作用域共享必须拒（含 disabled 作用域）：{err}"
    );
}

#[test]
fn scopes_project_scope_resolution_returns_project_label() {
    // 项目作用域内命中（main 无此配对）→ scope 标签 = 项目 id，pair 与
    // tiangong 配置从该作用域取。
    let tmp = TempDir::new().unwrap();
    let code = tmp.path().join("proj-d");
    std::fs::create_dir_all(&code).unwrap();
    let ws = TempDir::new().unwrap();
    let code_s = code.to_string_lossy().replace('\\', "/");
    let mut with_tiangong = sc("p5", "项目五", true, vec![(&code_s, "D:/kb/d")]);
    with_tiangong.cfg.tiangong = Some(TiangongConfig {
        max_files_per_run: 7,
        ..Default::default()
    });
    let scopes = vec![sc("main", "main", true, vec![]), with_tiangong];
    let (scope, pair, tg) =
        resolve_pair_from_scopes(&scopes, &code_s, ws.path()).expect("项目作用域命中");
    assert_eq!(scope, "p5");
    assert_eq!(pair.info_root, "D:/kb/d");
    assert_eq!(tg.max_files_per_run, 7, "tiangong 配置随作用域取");
}

// ── 盘点裁决 sidecar（全量落盘）+ 运行留痕（2026-12-08 批）───────────────

#[test]
fn gocache_in_dir_blacklist() {
    // SCSDK 真仓实证：.gocache 哈希分片目录吃光盘点配额——两种形态都收。
    assert!(is_ignored_dir(".gocache"));
    assert!(is_ignored_dir("gocache"));
    // 同族阴性对照（不在黑名单的目录名）
    assert!(!is_ignored_dir(".evd"));
    assert!(!is_ignored_dir("gocachex"));
}

#[test]
fn load_full_inventory_sidecar_priority_and_fallback() {
    let info = TempDir::new().unwrap();
    let meta_inv = InventoryMeta {
        dirs: vec![DirClass {
            path: "meta/only".into(),
            category: "code".into(),
            include: true,
            reason: "m".into(),
        }],
        truncated: false,
        total_dirs: 1,
    };
    // sidecar 缺席 → 回落 meta 投影（旧任务兼容，行为与旧版一致）
    let got = load_full_inventory(info.path(), &meta_inv);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].path, "meta/only");
    // sidecar 在场 → 全量裁决（含 meta 投影装不下的条目）压过 meta
    let sc = InventorySidecar {
        anchored_commit: Some("abc".into()),
        total_dirs: 2,
        dirs: vec![
            DirClass {
                path: "side/car".into(),
                category: "code".into(),
                include: true,
                reason: "s".into(),
            },
            DirClass {
                path: "vendor/deep/x".into(),
                category: "third-party".into(),
                include: false,
                reason: "v".into(),
            },
        ],
    };
    std::fs::write(
        info.path().join(INVENTORY_SIDECAR_FILE),
        serde_json::to_string_pretty(&sc).unwrap(),
    )
    .unwrap();
    let got = load_full_inventory(info.path(), &meta_inv);
    assert_eq!(got.len(), 2, "sidecar 全量压过 meta 投影");
    assert!(
        got.iter().any(|d| d.path == "vendor/deep/x" && !d.include),
        "include=false 裁决必须从 sidecar 活下来"
    );
    // sidecar 损坏 → 回落 meta（诚实降级不崩）
    std::fs::write(info.path().join(INVENTORY_SIDECAR_FILE), "{not json").unwrap();
    let got = load_full_inventory(info.path(), &meta_inv);
    assert_eq!(got.len(), 1, "损坏 sidecar 回落 meta 投影");
}

/// 核心回归（SCSDK 真仓形态）：600 个排序靠前的垃圾目录吃满 meta 512 条
/// 投影配额，3rdLibs/src 的裁决**只**住在 sidecar——Phase 2 必须按 sidecar
/// 收敛（vendor 头文件不摘要、项目源码照常摘要），防御性纳入不得复活。
#[tokio::test]
async fn inventory_verdicts_survive_meta_clipping_scsdk_form() {
    let stub = StubInvoker::auto().exclude_dirs_containing("3rdLibs").arc();
    let rig = rig(stub);
    // 600 个垃圾叶目录（dot 前缀排序最前，模拟 .bug_hunter/evidence 哈希分片）
    for i in 0..600 {
        let d = rig.code_root.join(format!(".evd/e{i:03}"));
        std::fs::create_dir_all(&d).unwrap();
    }
    write_file(&rig.code_root, "3rdLibs/OpenSSL/aes.h", "AES_HEADER");
    write_file(&rig.code_root, "3rdLibs/OpenSSL/sha.h", "SHA_HEADER");
    write_file(&rig.code_root, "src/main.cpp", "int main() { return 0; }");
    write_file(&rig.code_root, "src/deep/util.rs", "pub fn u() {}");

    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 30_000).await;

    // 目录总数 = "." + .evd + 600 垃圾 + 3rdLibs×2 + src×2 = 606；
    // meta 投影被 512 剪裁，且 512 条全是 dot 路径（垃圾吃满配额）。
    assert_eq!(meta.inventory.total_dirs, 606);
    assert!(meta.inventory.truncated);
    assert_eq!(meta.inventory.dirs.len(), 512);
    assert!(
        meta.inventory.dirs.iter().all(|d| d.path.starts_with('.')),
        "512 条投影应全被排序靠前的 dot 垃圾目录占满"
    );
    assert!(
        meta.inventory
            .dirs
            .iter()
            .all(|d| !d.path.contains("3rdLibs")),
        "3rdLibs 裁决必须被剪出 meta 投影（复现事故前提）"
    );

    // sidecar 全量落盘：606 条 + vendor include=false 裁决存活
    let sc: InventorySidecar = serde_json::from_str(
        &std::fs::read_to_string(rig.info_root.join(INVENTORY_SIDECAR_FILE)).unwrap(),
    )
    .unwrap();
    assert_eq!(sc.dirs.len(), 606);
    assert_eq!(sc.total_dirs, 606);
    let excluded: Vec<&DirClass> = sc.dirs.iter().filter(|d| !d.include).collect();
    assert_eq!(
        excluded.len(),
        2,
        "恰 3rdLibs 两级目录被裁决排除：{:?}",
        excluded.iter().map(|d| &d.path).collect::<Vec<_>>()
    );
    assert!(excluded.iter().all(|d| d.path.contains("3rdLibs")));

    // 消费端：项目源码照常摘要（伴生在场），vendor 头文件不被防御性纳入
    assert!(rig.info_root.join("src/main.cpp.md").exists());
    assert!(rig.info_root.join("src/deep/util.rs.md").exists());
    assert!(
        !rig.info_root.join("3rdLibs/OpenSSL/aes.h.md").exists(),
        "vendor 头文件必须被 sidecar 裁决挡掉（回归：剪裁丢裁决→防御性纳入）"
    );
    assert!(!rig.info_root.join("3rdLibs/OpenSSL/sha.h.md").exists());
    let mut done = meta.files.done.clone();
    done.sort();
    assert_eq!(
        done,
        vec!["src/deep/util.rs".to_string(), "src/main.cpp".to_string()]
    );
}

/// 保险丝停车 → 续跑跨过 Phase 2 重入边界：sidecar 裁决仍然生效
///（resume 不重跑盘点、不重置裁决，vendor 依旧不摘要）。
#[tokio::test]
async fn clipped_verdicts_survive_resume_park() {
    let stub = StubInvoker::auto().exclude_dirs_containing("3rdLibs").arc();
    let rig = make_rig(stub, |mut b| {
        b["tiangong"]["max_files_per_run"] = json!(1);
        b["tiangong"]["concurrency"] = json!(1);
        b
    });
    write_file(&rig.code_root, "3rdLibs/OpenSSL/aes.h", "AES_HEADER");
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "src/b.rs", "b");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "budget_parked", 15_000).await;
    assert_eq!(
        meta.files.done.len(),
        1,
        "vendor 已被裁决挡掉，窗口只摘项目源码"
    );
    // 首跑留痕目录（续跑 prev_run 回链断言用）。
    let parked_run_dir = meta.run_dir.clone().expect("首跑 run_dir 必须落 meta");
    assert!(
        rig.info_root.join(INVENTORY_SIDECAR_FILE).exists(),
        "盘点收口即落 sidecar（停车点之前）"
    );
    rig.engine.resume(&root_of(&rig)).unwrap();
    let meta = wait_status(&rig, "done", 15_000).await;
    let mut done = meta.files.done.clone();
    done.sort();
    assert_eq!(done, vec!["src/a.rs".to_string(), "src/b.rs".to_string()]);
    assert!(
        !rig.info_root.join("3rdLibs/OpenSSL/aes.h.md").exists(),
        "续跑后 vendor 仍不摘要（裁决跨停车边界存活）"
    );
    // 留痕接力回链：续跑簿的 prev_run = 首跑簿（「从哪一棒续的」）。
    let first_run = parked_run_dir.clone();
    let rel = meta.run_dir.clone().expect("续跑 run_dir 必须落 meta");
    assert!(rel.ends_with("_resume"), "续跑开新簿：{rel}");
    let events = read_journal(&rig.engine.workspace.join(&rel));
    assert_eq!(events[0]["op"], "RunStart");
    assert_eq!(events[0]["kind"], "resume");
    assert_eq!(
        events[0]["prev_run"].as_str(),
        Some(first_run.as_str()),
        "续跑回链首跑留痕目录"
    );
    assert_eq!(events[1]["op"], "Phase");
    assert_eq!(events[1]["from"], "summarizing");
    assert_eq!(events[1]["to"], "summarizing");
}

/// full 重置必须摘除陈旧 sidecar（防「meta 已空、sidecar 还带上一代
/// 裁决」的错配窗口——重置后盘点重跑前崩溃会被续跑误消费）。
#[tokio::test]
async fn full_reset_removes_stale_sidecar() {
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub.clone());
    write_file(&rig.code_root, "src/a.rs", "a");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    wait_status(&rig, "done", 20_000).await;
    assert!(rig.info_root.join(INVENTORY_SIDECAR_FILE).exists());
    // 伪造陈旧裁决（上一代遗留的 vendor 排除）
    std::fs::write(
        rig.info_root.join(INVENTORY_SIDECAR_FILE),
        r#"{"anchored_commit":null,"total_dirs":1,"dirs":[{"path":"stale/vendor","category":"third-party","include":false,"reason":"old gen"}]}"#,
    )
    .unwrap();

    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    wait_done_after(&rig, 1, 20_000).await;
    let raw = std::fs::read_to_string(rig.info_root.join(INVENTORY_SIDECAR_FILE)).unwrap();
    assert!(
        !raw.contains("stale/vendor"),
        "full 重置后 sidecar 必须被本轮重写：{raw}"
    );
    assert!(raw.contains("src"), "新裁决应含 src 目录：{raw}");
}

fn read_journal(run_dir: &Path) -> Vec<serde_json::Value> {
    let raw = std::fs::read_to_string(run_dir.join("journal.jsonl")).unwrap();
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            serde_json::from_str::<serde_json::Value>(l)
                .unwrap_or_else(|e| panic!("journal 行非法 JSON: {e}: {l}"))
        })
        .collect()
}

fn read_journal_ops(run_dir: &Path) -> Vec<String> {
    read_journal(run_dir)
        .iter()
        .map(|v| v["op"].as_str().unwrap_or("<missing>").to_string())
        .collect()
}

/// 运行留痕生命周期：run_dir 落 meta、事件链完整、分片原文附件在场。
#[tokio::test]
async fn run_journal_records_lifecycle() {
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    write_file(&rig.code_root, "README.md", "# 说明");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;

    // meta.run_dir 指向真实目录（workspace 相对、'/' 分隔）
    let rel = meta.run_dir.clone().expect("run_dir 必须落 meta");
    assert!(!rel.contains('\\'), "run_dir 用 '/' 分隔：{rel}");
    assert!(
        rel.starts_with("logs/tiangong/runs/"),
        "run_dir 形态：{rel}"
    );
    let run_dir = rig.engine.workspace.join(&rel);
    assert!(run_dir.is_dir(), "留痕目录必须存在：{}", run_dir.display());

    // 事件链：启动→相位→盘点分片/收口→选码→单文件→综合→完成收口
    let ops = read_journal_ops(&run_dir);
    for want in [
        "RunStart",
        "Phase",
        "InventoryChunk",
        "InventoryDone",
        "SelectFiles",
        "FileDone",
        "Synth",
        "Done",
    ] {
        assert!(ops.contains(&want.to_string()), "事件链缺 {want}：{ops:?}");
    }
    assert!(
        !ops.contains(&"Stop".to_string()),
        "done 收口不走 Stop：{ops:?}"
    );
    assert_eq!(*ops.last().unwrap(), "Done", "收口事件必须压轴：{ops:?}");

    // 事件链头部画像：启动 → 起点相位（盘上前值 idle → inventorying）
    // RunStart.model = 调用器真名；stub 缺省 model_name()=None → 回落展示
    // 标签（真名路径在 inventory_chunk_journal_keeps_each_attempt 断言）。
    let events = read_journal(&run_dir);
    assert_eq!(events[0]["op"], "RunStart");
    assert_eq!(events[0]["kind"], "full");
    assert_eq!(events[0]["model"], "stub-model");
    assert!(
        events[0]["prev_run"].is_null(),
        "full 首跑不回链上一棒：{}",
        events[0]
    );
    let cfg = &events[0]["cfg"];
    assert!(cfg.is_object(), "RunStart 必须带 cfg 快照：{}", events[0]);
    assert!(cfg["max_files_per_run"].is_u64());
    assert!(cfg["concurrency"].is_u64());
    assert_eq!(events[1]["op"], "Phase");
    assert_eq!(events[1]["from"], "idle");
    assert_eq!(events[1]["to"], "inventorying");
    // 头部序列：启动 → 起点相位 → 锚点 → 枚举 → 盘点分片（锚点/枚举
    // 留痕插在相位与分片之间）。
    let head: Vec<&str> = events[..=4]
        .iter()
        .map(|e| e["op"].as_str().unwrap())
        .collect();
    assert_eq!(
        head,
        vec![
            "RunStart",
            "Phase",
            "Anchor",
            "TreeListed",
            "InventoryChunk"
        ],
        "事件链头部序列：{:?}",
        events.iter().map(|e| &e["op"]).collect::<Vec<_>>()
    );
    // 每条事件带信封层时间戳
    assert!(
        events
            .iter()
            .all(|e| e["at"].as_str().is_some_and(|s| !s.is_empty())),
        "每条事件必须带 at 时间戳"
    );

    // 盘点分片原文附件（提示词原文 + 模型响应原文——裁决溯源第一现场）
    assert!(
        run_dir.join("inventory").join("chunk_01.user.txt").exists(),
        "盘点分片提示词原文必须留附件"
    );
    assert!(
        run_dir
            .join("inventory")
            .join("chunk_01.attempt1.response.txt")
            .exists(),
        "盘点分片逐尝试响应原文必须留附件"
    );
    // 分片画像：输入目录数 = 该片 D 行数、一次尝试成功
    let chunk = events
        .iter()
        .find(|e| e["op"] == "InventoryChunk")
        .expect("InventoryChunk 事件");
    assert_eq!(chunk["idx"], 1);
    assert_eq!(chunk["total"], 1);
    assert_eq!(chunk["dirs_in"], 2, "树内目录 = 根 '.' + src");
    assert_eq!(chunk["attempts"], 1);
    assert_eq!(chunk["ok"], true);
}

/// 早退失败臂（full 前备份 fail-closed）也必须留 Stop——留痕不能在
/// RunStart 后断头。
#[tokio::test]
async fn run_journal_records_stop_on_early_failure() {
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    // info_root 非空 → full 前走备份；备份根被文件占位 → 备份必败
    std::fs::create_dir_all(&rig.info_root).unwrap();
    std::fs::write(rig.info_root.join("old.md"), "上一代产物").unwrap();
    let backups_root = backup_dir_of(&rig.engine.workspace);
    std::fs::create_dir_all(backups_root.parent().unwrap()).unwrap();
    std::fs::write(&backups_root, "not a dir").unwrap();

    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    // 早退臂不落 meta（装配之前）——以留痕落盘为完成信号轮询
    let runs_root = runs_dir_of(&rig.engine.workspace);
    let deadline = Instant::now() + Duration::from_secs(15);
    let events = loop {
        if let Ok(mut it) = std::fs::read_dir(&runs_root)
            && let Some(e) = it.next().and_then(|e| e.ok())
        {
            let p = e.path().join("journal.jsonl");
            if let Ok(raw) = std::fs::read_to_string(&p) {
                let evs: Vec<serde_json::Value> = raw
                    .lines()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| serde_json::from_str(l).unwrap())
                    .collect();
                if evs.iter().any(|e| e["op"] == "Stop") {
                    break evs;
                }
            }
        }
        assert!(Instant::now() < deadline, "早退失败 Stop 事件超时未落盘");
        tokio::time::sleep(Duration::from_millis(15)).await;
    };
    assert_eq!(events[0]["op"], "RunStart");
    assert_eq!(events[1]["op"], "Stop");
    assert_eq!(events[1]["status"], "failed");
    let reason = events[1]["reason"].as_str().unwrap_or_default();
    assert!(
        reason.contains("全量前备份失败"),
        "Stop 必须带失败原因原文：{reason}"
    );
    // fail-closed：上一代产物原样保留
    assert!(rig.info_root.join("old.md").exists());
    assert!(!rig.info_root.join("src/a.rs.md").exists());
}

/// 留痕保留 5 份（同 pair 前缀归组，镜像备份保留语义）。
#[tokio::test]
async fn run_journal_retention_keeps_five() {
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    let prefix = run_dir_prefix(&root_of(&rig));
    let runs_root = runs_dir_of(&rig.engine.workspace);
    // 7 个陈旧假目录（时间戳老于本轮——字典序即时间序；形态与生产一致：
    // chrono `%Y%m%d-%H%M%S%.3f` 的 19 位 ts + kind 词表，严格归属才认）
    for i in 0..7 {
        let d = runs_root.join(format!("{prefix}_20260101-000000.00{i}_full"));
        std::fs::create_dir_all(d.join("inventory")).unwrap();
    }
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    wait_status(&rig, "done", 20_000).await;
    let remaining: Vec<String> = std::fs::read_dir(&runs_root)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(&format!("{prefix}_")))
        .collect();
    assert_eq!(
        remaining.len(),
        RUN_JOURNAL_KEEP,
        "同前缀留痕应只剩 5 份：{remaining:?}"
    );
    assert!(
        remaining
            .iter()
            .any(|n| !n.starts_with(&format!("{prefix}_20260101"))),
        "本轮真实留痕必须存活：{remaining:?}"
    );
}

/// 留痕是 best-effort：目录不可用（runs 被文件占位）只降级不留痕，
/// 任务照常完成——留痕失败绝不绑架生成任务。
#[tokio::test]
async fn run_journal_failure_does_not_block_task() {
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    // runs 根被普通文件占位 → 留痕目录创建必然失败
    let runs_root = runs_dir_of(&rig.engine.workspace);
    std::fs::create_dir_all(runs_root.parent().unwrap()).unwrap();
    std::fs::write(&runs_root, "not a dir").unwrap();

    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert!(
        rig.info_root.join("src/a.rs.md").exists(),
        "任务必须照常完成"
    );
    assert!(meta.files.gap.is_empty());
    // run_dir 仍落 meta（rel_label 纯词法），但目录内无 journal
    assert!(meta.run_dir.is_some());
    assert!(!runs_root.join("journal.jsonl").exists());
}

/// 盘点分片逐尝试留痕（成功路）：畸形响应两轮 + 第三轮成功——
/// attempt1/2/3 三份原文都在场（畸形现场可查）、旧命名不复用、
/// 事件 attempts=3/ok=true、留痕记调用器真名。
#[tokio::test]
async fn inventory_chunk_journal_keeps_each_attempt() {
    let stub = StubInvoker::auto()
        .garbage_inventory_first_k(2)
        .with_model_name("stub-real-model")
        .arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    let run_dir = rig
        .engine
        .workspace
        .join(meta.run_dir.clone().expect("run_dir 落 meta"));
    let inv = run_dir.join("inventory");
    for name in [
        "chunk_01.attempt1.response.txt",
        "chunk_01.attempt2.response.txt",
        "chunk_01.attempt3.response.txt",
    ] {
        assert!(inv.join(name).exists(), "逐尝试响应必须留附件：{name}");
    }
    let a1 = std::fs::read_to_string(inv.join("chunk_01.attempt1.response.txt")).unwrap();
    let a3 = std::fs::read_to_string(inv.join("chunk_01.attempt3.response.txt")).unwrap();
    assert!(a1.contains("这不是 JSON"), "attempt1 = 畸形响应原文：{a1}");
    assert!(
        !a3.contains("这不是 JSON") && a3.contains("dirs"),
        "attempt3 = 合法裁决 JSON：{a3}"
    );
    assert!(
        !inv.join("chunk_01.response.txt").exists(),
        "旧命名（覆盖式单文件）不得复用"
    );
    let events = read_journal(&run_dir);
    assert_eq!(
        events[0]["model"], "stub-real-model",
        "留痕记调用器真名（model_name 覆盖展示标签）"
    );
    let chunk = events
        .iter()
        .find(|e| e["op"] == "InventoryChunk")
        .expect("InventoryChunk 事件");
    assert_eq!(chunk["attempts"], 3);
    assert_eq!(chunk["ok"], true);
    assert!(chunk["error"].is_null(), "成功片不带 error");
}

/// 盘点分片逐尝试留痕（耗尽路）：三连畸形 → 任务诚实停车（paused +
/// pause_reason），三份失败尝试原文全留、无 attempt4、事件 ok=false 带
/// 解析错误、收尾 Stop 注记停车原因。
#[tokio::test]
async fn inventory_chunk_journal_keeps_failed_attempts() {
    let stub = StubInvoker::auto().garbage_inventory_first_k(10).arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "paused", 20_000).await;
    let reason = meta.pause_reason.clone().expect("停车原因必须落 meta");
    assert!(
        reason.contains("盘点分片 1/1 失败"),
        "reason 注记失败分片：{reason}"
    );
    let run_dir = rig
        .engine
        .workspace
        .join(meta.run_dir.clone().expect("run_dir 落 meta"));
    let inv = run_dir.join("inventory");
    for name in [
        "chunk_01.attempt1.response.txt",
        "chunk_01.attempt2.response.txt",
        "chunk_01.attempt3.response.txt",
    ] {
        assert!(inv.join(name).exists(), "失败尝试也留原文：{name}");
    }
    assert!(!inv.join("chunk_01.attempt4.response.txt").exists());
    let events = read_journal(&run_dir);
    let chunk = events
        .iter()
        .find(|e| e["op"] == "InventoryChunk")
        .expect("InventoryChunk 事件");
    assert_eq!(chunk["attempts"], 3);
    assert_eq!(chunk["ok"], false);
    assert!(
        chunk["error"].as_str().unwrap().contains("JSON"),
        "error 带解析失败原文：{}",
        chunk["error"]
    );
    let last = events.last().expect("Stop 压轴");
    assert_eq!(last["op"], "Stop");
    assert_eq!(last["status"], "paused");
    assert!(
        last["reason"].as_str().unwrap().contains("盘点分片"),
        "Stop 注记停车原因：{}",
        last["reason"]
    );
}

/// 盘点漏裁 / 防御性纳入报警器：枚举 3 目录、裁决只覆盖 lib——
/// InventoryDone 记 shown=3/missing=2（漏裁计数），选码逐文件留依据
///（selected_files.txt），无记录文件单列 undecided 并注记防御性纳入。
#[tokio::test]
async fn inventory_missing_and_undecided_are_journaled() {
    let preset = json!({"dirs":[
        {"path":"lib","category":"third-party","include":true,"reason":"预设裁决"}
    ]})
    .to_string();
    let stub = StubInvoker::auto().arc();
    stub.inner.lock().unwrap().inventory_json = Some(preset);
    let rig = rig(stub);
    write_file(&rig.code_root, "lib/b.rs", "b");
    write_file(&rig.code_root, "src/a.rs", "a");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    let run_dir = rig
        .engine
        .workspace
        .join(meta.run_dir.clone().expect("run_dir 落 meta"));
    let events = read_journal(&run_dir);
    let done_ev = events
        .iter()
        .find(|e| e["op"] == "InventoryDone")
        .expect("InventoryDone 事件");
    assert_eq!(done_ev["total_dirs"], 1, "裁决面只有 lib");
    assert_eq!(done_ev["shown"], 3, "枚举面 = 根 '.' + lib + src");
    assert_eq!(
        done_ev["missing"], 2,
        "漏裁 = 无裁决记录的目录数（'.' + src）"
    );
    let sel = events
        .iter()
        .find(|e| e["op"] == "SelectFiles")
        .expect("SelectFiles 事件");
    assert_eq!(
        sel["undecided"], 1,
        "src/a.rs 无任何祖先裁决 → 防御性纳入计数"
    );
    let basis =
        std::fs::read_to_string(run_dir.join("selected_files.txt")).expect("选码依据留痕在场");
    let lines: Vec<&str> = basis.lines().collect();
    assert!(
        lines.contains(&"lib/b.rs\tlib"),
        "裁决依据逐文件留痕：{basis}"
    );
    assert!(
        lines.contains(&"src/a.rs\t<无盘点记录·防御性纳入>"),
        "防御性纳入显式注记：{basis}"
    );
}

/// 删除留痕：孤儿伴生清扫逐条进 removed-orphan_companions.txt +
/// Removed 事件（count 对账）。
#[tokio::test]
async fn removals_are_journaled_with_lists() {
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    // 陈旧伴生：源文件已删、伴生还在 → full 孤儿清扫应删并留痕
    std::fs::create_dir_all(rig.info_root.join("gone")).unwrap();
    std::fs::write(rig.info_root.join("gone/x.rs.md"), "旧伴生").unwrap();

    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert!(!rig.info_root.join("gone/x.rs.md").exists(), "孤儿伴生已删");
    let run_dir = rig
        .engine
        .workspace
        .join(meta.run_dir.clone().expect("run_dir 落 meta"));
    let removed_raw =
        std::fs::read_to_string(run_dir.join("removed-orphan_companions.txt")).unwrap();
    assert!(
        removed_raw.contains("gone/x.rs"),
        "逐条清单记源路径：{removed_raw}"
    );
    let events = read_journal(&run_dir);
    let rm = events
        .iter()
        .find(|e| e["op"] == "Removed" && e["reason"] == "orphan_companions")
        .expect("Removed 事件");
    assert_eq!(rm["count"], 1);
}

// ── 留痕 prune 严格归属（sanitize 前缀碰撞防线）──────────────────────────

/// sanitize 前缀碰撞下 prune 不越界：`D:\work` 与 `D:\work\x` 的前缀
/// `D__work` 是邻库目录名 `D__work_x_<ts>_<kind>` 的真前缀——裸
/// starts_with 会把邻库留痕计数进来一起删（backup_belongs_to 同族教训）。
#[test]
fn run_dir_prune_respects_prefix_boundary() {
    let root = tempfile::tempdir().unwrap();
    let mk = |name: &str| {
        std::fs::create_dir_all(root.path().join(name)).unwrap();
    };
    // 自族 6 簿（keep=5 应删字典序最旧 1 份）+ 邻族 3 簿（一个不许动）
    // + 2 个非引擎形态杂物（严格归属不识别 → 不删，镜像备份面语义）。
    // ts 形态与生产一致（8 位日期，严格归属才认）。
    for (i, kind) in ["full", "resume", "incremental"]
        .iter()
        .cycle()
        .take(6)
        .enumerate()
    {
        mk(&format!("D__work_2026120{i}-120000.000_{kind}"));
    }
    for i in 0..3 {
        mk(&format!("D__work_x_2026120{i}-120000.000_full"));
    }
    mk("D__work_randomjunk");
    mk("D__workx_20261201-120000.000_full");

    prune_run_dirs(root.path(), "D__work", RUN_JOURNAL_KEEP);

    let left: Vec<String> = std::fs::read_dir(root.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    // 邻族 3 簿 + 2 杂物全在（裸 starts_with 会把邻族 3 簿连同自族 2 份
    // 旧簿一起删——回归锁）。
    for i in 0..3 {
        assert!(
            left.contains(&format!("D__work_x_2026120{i}-120000.000_full")),
            "邻库留痕簿被 prune 误删：{left:?}"
        );
    }
    assert!(
        left.contains(&"D__work_randomjunk".to_string()),
        "非引擎形态杂物不识别不删：{left:?}"
    );
    assert!(left.contains(&"D__workx_20261201-120000.000_full".to_string()));
    // 自族：合法簿剩 5（最旧的 20261200 被删）+ 杂物 1。
    assert!(
        !left.contains(&"D__work_20261200-120000.000_full".to_string()),
        "自族最旧簿应被 prune 删除：{left:?}"
    );
    // 注意不能用 starts_with("D__work_") 计数——邻族 D__work_x_… 同样
    // 命中该前缀（正是本测试要防的碰撞语义）；用合法 ts 起始段计数。
    assert_eq!(
        left.iter()
            .filter(|n| n.starts_with("D__work_2026"))
            .count(),
        5,
        "自族剩合法簿 5：{left:?}"
    );
}

/// `run_dir_belongs_to` 归属判定形态面：三类 kind 认、ts 形态校验、
/// 前缀边界外拒。
#[test]
fn run_dir_belongs_to_shape_matrix() {
    let ts = "20261208-120000.000";
    // 合法三类
    for kind in RUN_KINDS {
        assert!(run_dir_belongs_to(&format!("P_{ts}_{kind}"), "P"));
    }
    // 前缀自身含 `_` 的 sanitize 形态
    assert!(run_dir_belongs_to(&format!("D__work_{ts}_full"), "D__work"));
    // 拒：裸前缀自身 / 未知 kind / ts 缺毫秒段 / 非日期段 / 尾段缺 ts /
    // 邻库（前缀是另一 code root 的真前缀）
    assert!(!run_dir_belongs_to("P", "P"));
    assert!(!run_dir_belongs_to(&format!("P_{ts}_unknown"), "P"));
    assert!(!run_dir_belongs_to("P_20261208_120000_full", "P"));
    assert!(!run_dir_belongs_to("P_2026-1208-120000.000_full", "P"));
    assert!(!run_dir_belongs_to(&format!("P_x_{ts}_full"), "P"));
    assert!(!run_dir_belongs_to(
        &format!("D__work_x_{ts}_full"),
        "D__work"
    ));
}

// ── 内容质量批（2026-12-08）：枢纽页喂入缩水保底 / 引擎导航节 /
// 摘要输出校验 / Synth·FileDone 留痕补齐 ─────────────────────────────────

fn child_page(info: &Path, dir: &str, body: &str) {
    write_file(info, &format!("{dir}/TIANGONG.md"), body);
}

#[test]
fn child_dir_rels_filters_and_sorts_direct_children() {
    let listing = TreeListing {
        dirs: vec![
            "src/util".to_string(),
            "src".to_string(),
            "docs".to_string(),
            ".".to_string(),
            "src/deep/inner".to_string(),
        ],
        files: vec![],
        truncated: false,
    };
    assert_eq!(
        child_dir_rels(&listing, "."),
        vec!["docs".to_string(), "src".to_string()]
    );
    // 只认直接子目录（parent_rel 是紧邻父）：孙目录 src/deep/inner 的
    // 父是 src/deep，不算 src 的直接子目录（它由 src/deep 页自己喂）。
    assert_eq!(
        child_dir_rels(&listing, "src"),
        vec!["src/util".to_string()]
    );
    assert!(child_dir_rels(&listing, "docs").is_empty());
}

/// 旧形态回归锁：48KB 字典序硬断把 crates/ 56 个子页喂到第 19 个后整份
/// 丢弃（模型把其余写成「留白——详情待整理」假缺口）。缩水保底下 60 份
/// 3KB 子页必须全部进场且全部计缩水。
#[test]
fn feed_child_docs_shrinks_instead_of_dropping() {
    let info = TempDir::new().unwrap();
    let mut docs = Vec::new();
    for i in 0..60 {
        let name = format!("c{i:02}");
        child_page(
            info.path(),
            &name,
            &format!("# 头部{name}\n{}", "x".repeat(3000)),
        );
        docs.push(name.clone());
    }
    let (sections, stats) = feed_child_docs(info.path(), &docs);
    assert_eq!(stats.paged, 60);
    assert_eq!(stats.clipped, 60, "每份 3KB 超均摊预算 → 全部计缩水");
    for name in &docs {
        assert!(
            sections.contains(&format!("### 子目录 {name} 的 TIANGONG.md")),
            "子页 {name} 被硬断丢弃（旧形态复发）"
        );
    }
    assert!(sections.contains("缩水截取"));
}

#[test]
fn feed_child_docs_no_clip_under_budget_and_empty_case() {
    let info = TempDir::new().unwrap();
    let docs = vec!["a".to_string(), "b".to_string()];
    child_page(info.path(), "a", "# A\n内容甲");
    child_page(info.path(), "b", "# B\n内容乙");
    let (sections, stats) = feed_child_docs(info.path(), &docs);
    assert_eq!((stats.paged, stats.clipped), (2, 0));
    assert!(sections.contains("内容甲") && sections.contains("内容乙"));
    assert!(!sections.contains("缩水截取"));
    let (empty_sections, empty_stats) = feed_child_docs(info.path(), &[]);
    assert!(empty_sections.is_empty());
    assert_eq!(empty_stats.paged, 0);
}

#[test]
fn child_page_first_line_strips_heading_and_cuts() {
    let info = TempDir::new().unwrap();
    assert_eq!(child_page_first_line(info.path(), "a"), None);
    child_page(info.path(), "a", "\n\n# 模块 A：核心逻辑\n正文");
    assert_eq!(
        child_page_first_line(info.path(), "a").as_deref(),
        Some("模块 A：核心逻辑")
    );
    child_page(info.path(), "b", &format!("# {}", "长".repeat(100)));
    let got = child_page_first_line(info.path(), "b").unwrap();
    assert!(got.ends_with('…'));
    assert_eq!(got.chars().count(), 81, "80 字符 + 省略号");
}

#[test]
fn build_child_listing_section_lists_all_with_first_lines() {
    let info = TempDir::new().unwrap();
    assert!(build_child_listing_section(info.path(), &[]).is_none());
    child_page(info.path(), "a", "# 摘要一");
    let section =
        build_child_listing_section(info.path(), &["a".to_string(), "b".to_string()]).unwrap();
    assert!(section.starts_with("## 子目录\n"));
    assert!(section.contains("- `a/`：摘要一"));
    assert!(
        section.contains("- `b/`\n"),
        "无子页目录只列名字：{section}"
    );
}

#[test]
fn strip_model_child_listing_exact_heading_only() {
    assert_eq!(
        strip_model_child_listing("# 根文档\n\n正文段。\n\n## 子目录\n- a/\n- b/\n"),
        "# 根文档\n\n正文段。"
    );
    assert_eq!(strip_model_child_listing("正文\n###子目录\n垃圾"), "正文");
    // 内容性标题（材料节标题同形态）不误吃
    let keep = "# 报告\n\n## 子目录文档\n材料里有一节。\n";
    assert_eq!(strip_model_child_listing(keep), keep.trim_end());
    assert_eq!(strip_model_child_listing("正文段。"), "正文段。");
}

#[test]
fn summary_is_chatter_matrix() {
    // 真实事故同款（cluster-uat main.rs 首试回复，多词齐现）
    let real = "无法提供摘要：该文件并非新的待摘要文件。若您希望我重新生成该文件的摘要，请明确确认；也可以直接请提供下一个文件。";
    assert!(summary_is_chatter(real));
    // 单命中 + 短文本 → 推脱
    assert!(summary_is_chatter("若您希望继续，请回复。"));
    // 单命中但长文本（正文引用中文注释）→ 不误伤
    let long_quoting = format!(
        "摘要：该文件实现了审批流。开头注释「请明确确认」……{}",
        "详".repeat(500)
    );
    assert!(!summary_is_chatter(&long_quoting));
    // 零命中 → 正常摘要
    assert!(!summary_is_chatter("摘要：src/lib.rs——核心调度逻辑说明。"));
}

#[test]
fn strip_outer_code_fence_matrix() {
    // 整篇围栏剥除（真实事故形态：4 篇整篇包在 ```markdown 里）
    assert_eq!(
        strip_outer_code_fence("```markdown\n# 标题\n正文。\n```"),
        "# 标题\n正文。"
    );
    // 未闭合围栏不动（store.rs.md 事故形态）
    let unclosed = "```rust\nfn main() {}\n";
    assert_eq!(strip_outer_code_fence(unclosed), unclosed);
    // 围栏闭合后还有正文不动
    let trailing = "```\n代码\n```\n后续说明。";
    assert_eq!(strip_outer_code_fence(trailing), trailing);
    // 正文内围栏不动（首行非围栏）
    let inner = "# 标题\n```rust\nfn a() {}\n```\n结尾。";
    assert_eq!(strip_outer_code_fence(inner), inner);
    // 裸三行围栏剥除
    assert_eq!(strip_outer_code_fence("```\n短内容\n```"), "短内容");
    // 两行以内不动
    assert_eq!(strip_outer_code_fence("```\n短\n"), "```\n短\n");
}

#[test]
fn mark_if_cut_matrix() {
    let long_cut = format!("开头。{}", "中".repeat(2100));
    let marked = mark_if_cut(&long_cut);
    assert!(marked.contains("[摘要可能因输出上限被截断]"));
    // 正常收笔（终止标点）不误标
    let long_ok = format!("{}。", "文".repeat(2100));
    assert_eq!(mark_if_cut(&long_ok), long_ok);
    let short = "短摘要。";
    assert_eq!(mark_if_cut(short), short);
}

/// 推脱首试被弃置重试：二试正常摘要记 done，journal FileDone 带
/// attempts=2 + 摘要字符数。
#[tokio::test]
async fn chatter_summary_rejected_then_retried() {
    let stub = StubInvoker::auto().chatter_first_k(1).arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/a.rs", "a");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert!(meta.files.done.contains(&"src/a.rs".to_string()));
    assert!(meta.files.gap.is_empty());
    let comp = std::fs::read_to_string(rig.info_root.join("src/a.rs.md")).unwrap();
    assert!(comp.starts_with("摘要："), "落盘的必须是正常摘要：{comp}");
    let run_dir = rig.engine.workspace.join(meta.run_dir.as_deref().unwrap());
    let events = read_journal(&run_dir);
    let done_ev = events
        .iter()
        .find(|e| e["op"] == "FileDone" && e["path"] == "src/a.rs")
        .expect("journal 必须有 src/a.rs 的 FileDone");
    assert_eq!(done_ev["attempts"], 2, "首试推脱弃置，二试成功");
    assert_eq!(done_ev["chars"], comp.chars().count());
}

/// 全部尝试都推脱 → 进 gap 且原因自带「推脱」（不静默吞）。
#[tokio::test]
async fn chatter_summary_all_attempts_fail_gaps_with_reason() {
    let stub = StubInvoker::auto().chatter_first_k(99).arc();
    let rig = make_rig(stub, |mut b| {
        b["tiangong"]["file_retry"] = json!(1);
        b
    });
    write_file(&rig.code_root, "src/a.rs", "a");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    assert!(meta.files.done.is_empty());
    assert_eq!(meta.files.gap.len(), 1);
    assert!(
        meta.files.gap[0].reason.contains("推脱"),
        "gap 原因须自带定性：{}",
        meta.files.gap[0].reason
    );
}

/// 引擎确定性导航节：根页恰一个「## 子目录」节（stub 不写该节），
/// 带子页首行描述；Synth 留痕带喂入三计数 + 输出字符数 + 追加旗标。
#[tokio::test]
async fn synth_journal_records_child_feed_and_listing() {
    let stub = StubInvoker::auto().arc();
    let rig = rig(stub);
    write_file(&rig.code_root, "src/lib.rs", "pub fn a() {}");
    rig.engine.generate(&root_of(&rig), GenMode::Full).unwrap();
    let meta = wait_status(&rig, "done", 20_000).await;
    let run_dir = rig.engine.workspace.join(meta.run_dir.as_deref().unwrap());
    let events = read_journal(&run_dir);
    let root_synth = events
        .iter()
        .find(|e| e["op"] == "Synth" && e["dir"] == ".")
        .expect("journal 必须有根目录 Synth");
    assert_eq!(root_synth["children_total"], 1);
    assert_eq!(root_synth["children_paged"], 1);
    assert_eq!(root_synth["children_clipped"], 0);
    assert_eq!(root_synth["listing_appended"], true);
    assert!(root_synth["output_chars"].as_u64().unwrap() > 0);
    let root_doc = std::fs::read_to_string(rig.info_root.join("TIANGONG.md")).unwrap();
    assert_eq!(root_doc.matches("## 子目录").count(), 1, "导航节恰一份");
    assert!(
        root_doc.contains("- `src/`：综合文档"),
        "导航行带子页首行：{root_doc}"
    );
}

// ── git 助手真 spawn 回归锁（BUG-20261223-021）─────────────────────────────
//
// git_command 是引擎全部 git spawn 的单一出口，Windows 挂 CREATE_NO_WINDOW
// （release gateway 无 console）。flags 进程内不可内省，这里锁的是
// 「flags 不破坏 spawn、退出码与管道 IO 三者完整」——先例 vm_sync
// `git_available_probe_survives_no_window_flags` 同款锁法。

/// 临时仓库形态：base 提交 → child 提交（HEAD），另有自 base 分叉的
/// divergent 提交（与 child 无祖先关系）。
struct GitRepo {
    _dir: TempDir,
    path: std::path::PathBuf,
    base: String,
    child: String,
    divergent: String,
}

/// 测试夹具自身的 git 调用（直连，不经被测助手）：身份内联（CI 机器
/// 可无全局 user.name）、禁签名（全局 commit.gpgsign 不干扰）。
fn fixture_git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .arg("-c")
        .arg("commit.gpgsign=false")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git spawn 失败");
    assert!(
        out.status.success(),
        "git {args:?} 失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// git 不在场（非 CI 的极简机器）→ None，调用方跳过。
fn init_git_repo() -> Option<GitRepo> {
    let dir = TempDir::new().unwrap();
    let path = dir.path().to_path_buf();
    let version = std::process::Command::new("git")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    if !matches!(version, Ok(s) if s.success()) {
        eprintln!("SKIP: git 不在场，git 助手回归锁未执行");
        return None;
    }
    fixture_git(&path, &["init", "-q"]);
    std::fs::write(path.join("a.txt"), "a\n").unwrap();
    fixture_git(&path, &["add", "-A"]);
    fixture_git(&path, &["commit", "-q", "-m", "base"]);
    let base = fixture_git(&path, &["rev-parse", "HEAD"]);
    fixture_git(&path, &["checkout", "-q", "-b", "child"]);
    std::fs::write(path.join("b.txt"), "b\n").unwrap();
    fixture_git(&path, &["add", "-A"]);
    fixture_git(&path, &["commit", "-q", "-m", "child"]);
    let child = fixture_git(&path, &["rev-parse", "HEAD"]);
    fixture_git(&path, &["checkout", "-q", "-b", "divergent", &base]);
    std::fs::write(path.join("c.txt"), "c\n").unwrap();
    fixture_git(&path, &["add", "-A"]);
    fixture_git(&path, &["commit", "-q", "-m", "divergent"]);
    let divergent = fixture_git(&path, &["rev-parse", "HEAD"]);
    fixture_git(&path, &["checkout", "-q", "child"]);
    Some(GitRepo {
        _dir: dir,
        path,
        base,
        child,
        divergent,
    })
}

/// merge-base --is-ancestor 三态：祖先 → Ok(true)、分叉 → Ok(false)
/// （退出码 1）、bad object → Err（诚实上抛，不得归入「漂移」false）。
#[test]
fn git_is_ancestor_three_states_survive_no_window_flags() {
    let Some(repo) = init_git_repo() else {
        return;
    };
    assert!(git_is_ancestor(&repo.path, &repo.base).unwrap());
    assert!(git_is_ancestor(&repo.path, &repo.child).unwrap());
    assert!(!git_is_ancestor(&repo.path, &repo.divergent).unwrap());
    let err = git_is_ancestor(&repo.path, "0000000000000000000000000000000000000000").unwrap_err();
    assert!(
        err.contains("git merge-base --is-ancestor 失败"),
        "bad object 必须诚实上抛：{err}"
    );
}

/// run_git 成功臂：stdout 全量回传（仓库根 canonical 等价、HEAD sha 精确）；
/// 失败臂：Err 前缀带命令、stderr 正文经管道存活。
#[test]
fn run_git_piped_io_and_error_tail_survive_no_window_flags() {
    let Some(repo) = init_git_repo() else {
        return;
    };
    let root = git_repo_root(&repo.path).unwrap();
    assert_eq!(
        root.canonicalize().unwrap(),
        repo.path.canonicalize().unwrap()
    );
    assert_eq!(git_head(&repo.path).unwrap(), repo.child);
    let err = run_git(&repo.path, &["rev-parse", "--verify", "no-such-ref"]).unwrap_err();
    assert!(
        err.starts_with("git rev-parse --verify no-such-ref 失败: "),
        "Err 须自带命令：{err}"
    );
    assert!(err.contains("fatal:"), "stderr 正文须经管道回传：{err}");
}

/// git_dirty：干净工作区 false、落未跟踪文件后 true（status --porcelain）。
#[test]
fn git_dirty_reflects_worktree_state() {
    let Some(repo) = init_git_repo() else {
        return;
    };
    assert!(!git_dirty(&repo.path));
    std::fs::write(repo.path.join("untracked.txt"), "u\n").unwrap();
    assert!(git_dirty(&repo.path));
}

/// BUG-20261223-048 回归锁：清空清单枚举中途 Err = 整体失败（不得吞成
/// Ok 让半清空态静默混入恢复）。std ReadDir 两平台均无真 OS 确定性中途
/// 失败触发形态——故障拼接条目流注入。
#[test]
fn clear_info_root_in_fault_is_wholesale_failure() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("info_root");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "a").unwrap();
    std::fs::write(dir.join("b.txt"), "b").unwrap();

    let mut entries: Vec<std::io::Result<std::fs::DirEntry>> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.map_err(|e| std::io::Error::new(e.kind(), e.to_string())))
        .collect();
    entries.sort_by_key(|e| match e {
        Ok(en) => en.file_name(),
        Err(_) => std::ffi::OsString::new(),
    });
    entries.insert(
        1,
        Err(std::io::Error::other("injected mid-iteration fault")),
    );

    let err = clear_info_root_in(entries.into_iter()).expect_err("枚举不可信必须整体失败");
    assert!(err.contains("清单不可信"), "{err}");
    // 前缀条目可能已删（与删不动失败同一兜底语义：半清空态可重试）。
    assert!(
        dir.join("b.txt").exists() || dir.join("a.txt").exists(),
        "整体失败面不要求回滚已删前缀（恢复前自动备份兜底）"
    );

    // 健康对照：可信清单全清 = Ok。
    let entries: Vec<std::io::Result<std::fs::DirEntry>> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.map_err(|e| std::io::Error::new(e.kind(), e.to_string())))
        .collect();
    clear_info_root_in(entries.into_iter()).expect("healthy clear must be Ok");
    let rest: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(rest.is_empty(), "健康清空后目录必须为空: {rest:?}");
}

// BUG-20261223-056：备份闸三态——「读不出」不得混同「空库」。
#[test]
fn info_root_has_content_three_state_real_fs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // 目录缺席 = Ok(false)（空库 = 首次生成，无备份对象）。
    assert!(!info_root_has_content(&root.join("absent")).unwrap());

    // 空目录 = Ok(false)。
    let empty = root.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    assert!(!info_root_has_content(&empty).unwrap());

    // 含文件 = Ok(true)。
    let with_file = root.join("with_file");
    std::fs::create_dir_all(&with_file).unwrap();
    std::fs::write(with_file.join("a.txt"), "a").unwrap();
    assert!(info_root_has_content(&with_file).unwrap());

    // 只含子目录 = Ok(true)。
    let with_dir = root.join("with_dir");
    std::fs::create_dir_all(with_dir.join("sub")).unwrap();
    assert!(info_root_has_content(&with_dir).unwrap());

    // 路径是普通文件（打开失败非 NotFound）= Err，不得当空库。
    let file = root.join("plain.txt");
    std::fs::write(&file, "x").unwrap();
    let err = info_root_has_content(&file).expect_err("非目录路径必须 Err 而非空库");
    assert_eq!(err.kind(), std::io::ErrorKind::NotADirectory, "{err:?}");
}

// 首条目读不出 = Err（不落「空库」也不猜「有内容」）。
#[test]
fn has_content_from_first_entry_err_is_err_not_empty() {
    assert!(!has_content_from_first(None).unwrap());
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("d");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.txt"), "a").unwrap();
    let entry = std::fs::read_dir(&dir).unwrap().next().unwrap().unwrap();
    assert!(has_content_from_first(Some(Ok(entry))).unwrap());
    let err = has_content_from_first(Some(Err(std::io::Error::other("injected"))))
        .expect_err("首条目读不出必须 Err");
    assert_eq!(err.kind(), std::io::ErrorKind::Other);
}
