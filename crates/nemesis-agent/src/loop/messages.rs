//! 消息组装：shell 注入族、expand_shell_injections、build_messages*、prefetch_memory_context、note_read_for_instructions、invalidate_context_digests、render_workflow_edit_section。
//!
//! 自 `loop.rs` 物理搬迁；语义零变化。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

// -------------------------------------------------------------------------
// （devtool-upgrade）：`` !`cmd` `` shell 注入
// -------------------------------------------------------------------------

/// `` !`cmd` `` 注入的超时（秒）——模板注入是"顺手拿点上下文"，不是
/// 长任务入口；卡死命令 3s 收尸。
const SHELL_INJECTION_TIMEOUT_SECS: u64 = 3;
/// 注入 stdout 的字符上限（超出按字符边界截断——byte 切片会在多字节
/// 字符上 panic，见 str-slice 教训）。
pub(crate) const SHELL_INJECTION_OUTPUT_CAP: usize = 4096;

/// 格式化项目附加放行目录的 `# Environment` 快照片段（2026-12-08）。
///
/// 空清单返回空串（主/集群/headless/无附加目录项目逐字节不变）；
/// 非空时逐条给出完整绝对路径（2026-12-23 统一围栏后口径更新：文件
/// 工具与执行工具——exec/run_script/run_checks/background_start/
/// delegate_start/git——均可直接使用；判定单一真相源
/// `WorkspaceBoundary::allows_cwd`）。
pub(crate) fn format_extra_dirs_snapshot(extra_dirs: &[std::path::PathBuf]) -> String {
    let non_empty: Vec<&std::path::PathBuf> = extra_dirs
        .iter()
        .filter(|d| !d.as_os_str().is_empty())
        .collect();
    if non_empty.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\nextra_dirs (用户为本项目添加的附加目录，文件与执行工具均可直接用完整绝对路径访问):",
    );
    for dir in non_empty {
        out.push_str(&format!("\n  - {}", dir.display()));
    }
    out
}

/// 扫描文本中所有 `` !`cmd` `` token，返回（token 全长 span, 命令原文
/// trim 后）。扫描按 byte 找 `!` + `` ` ``（都是单字节 ASCII，不会落在多字
/// 节序列内部，切片安全）；无闭合反引号的 `!` 按字面保留（不进列表）。
fn shell_injection_spans(text: &str) -> Vec<(std::ops::Range<usize>, &str)> {
    let mut out = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'!'
            && bytes[i + 1] == b'`'
            && let Some(j) = text[i + 2..].find('`')
        {
            let end = i + 2 + j + 1;
            out.push((i..end, text[i + 2..end - 1].trim()));
            i = end;
            continue;
        }
        i += 1;
    }
    out
}

/// 提取去重后的注入命令清单（首次出现序）。
pub(crate) fn extract_shell_injections(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (_, cmd) in shell_injection_spans(text) {
        if !cmd.is_empty() && !out.iter().any(|c| c == cmd) {
            out.push(cmd.to_string());
        }
    }
    out
}

/// 把每个 `` !`cmd` `` token 替换为 `resolve(cmd)` 的产物（纯函数，
/// 测试对象）。空命令 token 与未闭合 token 保持字面不动（与
/// [`extract_shell_injections`] 的跳过语义对齐，两边永不分歧）。
pub(crate) fn substitute_shell_injections(text: &str, resolve: &dyn Fn(&str) -> String) -> String {
    let spans = shell_injection_spans(text);
    if spans.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (span, cmd) in spans {
        out.push_str(&text[last..span.start]);
        if cmd.is_empty() {
            out.push_str(&text[span.start..span.end]);
        } else {
            out.push_str(&resolve(cmd));
        }
        last = span.end;
    }
    out.push_str(&text[last..]);
    out
}

/// 执行单个注入命令并产出替换文本。成功（exit 0）→ stdout 去尾随空白
/// 并截断（空输出给 `(no output)` 占位，让 LLM/模板有确定内容）；spawn 失败、
/// 超时或非零退出 → `[command failed: <cmd>: <原因>]` 注记（stderr 尾部
/// 随注记带上，≤200 字符，便于人诊断）。
async fn exec_shell_injection(cmd: &str, cwd: Option<&std::path::Path>) -> String {
    let (code, stdout, stderr, timed_out) =
        crate::loop_tools::run_one_stage(cmd, cwd, SHELL_INJECTION_TIMEOUT_SECS).await;
    if timed_out {
        return format!("[command failed: {cmd}: timed out after {SHELL_INJECTION_TIMEOUT_SECS}s]");
    }
    match code {
        Some(0) => {
            let trimmed = stdout.trim_end();
            if trimmed.is_empty() {
                "(no output)".to_string()
            } else {
                cap_injection_output(trimmed)
            }
        }
        Some(c) => {
            let reason = tail_line(&stderr, 200);
            if reason.is_empty() {
                format!("[command failed: {cmd}: exit {c}]")
            } else {
                format!("[command failed: {cmd}: exit {c}: {reason}]")
            }
        }
        None => {
            let reason = tail_line(&stderr, 200);
            format!("[command failed: {cmd}: {reason}]")
        }
    }
}

/// 注入输出按字符数截断（头 4096 字符 + 截断注记）。
pub(crate) fn cap_injection_output(s: &str) -> String {
    if s.chars().count() <= SHELL_INJECTION_OUTPUT_CAP {
        return s.to_string();
    }
    let mut out: String = s.chars().take(SHELL_INJECTION_OUTPUT_CAP).collect();
    out.push_str("…[truncated]");
    out
}

/// 取 stderr 的最后一个非空行并按字符数截断（注记保持单行可读）。
pub(crate) fn tail_line(s: &str, cap: usize) -> String {
    let line = s.lines().rev().map(str::trim).find(|l| !l.is_empty());
    let line = line.unwrap_or("");
    if line.chars().count() <= cap {
        line.to_string()
    } else {
        let mut out: String = line.chars().take(cap).collect();
        out.push('…');
        out
    }
}

// BUG-20261222-007：以下三项唯一生产消费点在 memory 特性块内——memory 关的裁剪构建保持零告警（闸形态同 textwise_similar）。
/// 自动记忆注入单条内容的内联上限（字符）。
#[cfg_attr(not(feature = "memory"), allow(dead_code))]
pub(crate) const MEMORY_INJECT_ENTRY_CHARS: usize = 300;

/// [`MEMORY_INJECT_ENTRY_CHARS`] 截断时的显式标记。
#[cfg_attr(not(feature = "memory"), allow(dead_code))]
pub(crate) const MEMORY_INJECT_TRUNCATION_MARK: &str = "…（已截断）";

/// 自动记忆注入的单条内容截断（2026-12-18 三方巡检自查 S30）：超
/// `max_chars` 字符取前缀并追加截断标记。此前静默截断——模型无从得知
/// 条目不完整，可能把被截掉的后半段当作不存在。字符边界切片（CJK 安
/// 全）；未超限逐字节原样（缺省路径零变化）。
///
/// 诚实边界：每条独立截断，无跨条全局预算——条数由 `top_k` 封顶，不会
/// 出现「预算超限按字母序丢弃条目」那类静默丢失。
#[cfg_attr(not(feature = "memory"), allow(dead_code))]
pub(crate) fn clip_auto_inject_entry(content: &str, max_chars: usize) -> String {
    match content.char_indices().nth(max_chars) {
        Some((i, _)) => {
            let mut out = String::with_capacity(i + MEMORY_INJECT_TRUNCATION_MARK.len());
            out.push_str(&content[..i]);
            out.push_str(MEMORY_INJECT_TRUNCATION_MARK);
            out
        }
        None => content.to_string(),
    }
}

impl AgentLoop {
    /// 对文本中的 `` !`cmd` `` 逐个执行并替换（相同命令只执行一次）。
    /// 无注入时零开销直返；cwd 取 workspace_root（未设则继承进程 cwd）。
    pub(crate) async fn expand_shell_injections(&self, text: String) -> String {
        let cmds = extract_shell_injections(&text);
        if cmds.is_empty() {
            return text;
        }
        let cwd = self.workspace_root.read().clone();
        let mut results: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for c in &cmds {
            let replaced = exec_shell_injection(c, cwd.as_deref()).await;
            results.insert(c.clone(), replaced);
        }
        substitute_shell_injections(&text, &|c| results.get(c).cloned().unwrap_or_default())
    }

    /// (devtool-upgrade): lazy sub-directory instruction discovery.
    /// Called on a SUCCESSFUL read_file whose path resolves inside the
    /// workspace: walk the file's ANCESTOR directory chain from its direct
    /// parent up to (but excluding) the workspace root — the root chain is
    /// always injected by the startup discovery — and queue every level that
    /// carries AGENTS.md/CLAUDE.md and was never claimed this session for
    /// the next build's one-shot injection (B79: 只扫直接父目录会漏掉中间
    /// 各级祖先——读 `docs/PLAN/x.md` 时 `docs/CLAUDE.md` 永不进链).
    ///
    /// Directories without instruction files stay UNCLAIMED so instructions
    /// added later (agent or user-authored) are still discovered on a later
    /// read. Relative paths resolve against the workspace root (read_file
    /// accepts them); outside-root paths (incl. symlink-resolved escapes)
    /// are silently ignored. Dedup state is loop-level keyed by
    /// `session_key`（BUG-20261202-022：此前挂 AgentInstance——实例每次
    /// 消息 mint 新建，claims 跨轮即失，同目录后续每轮重读都整段重注入；
    /// 现挂 loop 级会话桶，跨轮持久、跨会话互不串扰）。
    pub(crate) fn note_read_for_instructions(&self, session_key: &str, path: &str) {
        use nemesis_path::paths::canonicalize_for_compare;
        // 病态深路径（深嵌套依赖目录尾部）扫描上限：24 级祖先足以覆盖任意
        // 合理工作区布局，超出不再逐级 stat。
        const MAX_INSTRUCTION_ANCESTOR_SCAN: usize = 24;
        let root = match self.workspace_root.read().clone() {
            Some(r) => r,
            None => return,
        };
        let p = std::path::Path::new(path);
        let abs = if p.is_absolute() {
            p.to_path_buf()
        } else {
            root.join(p)
        };
        let Some(parent) = abs.parent() else {
            return;
        };
        let root_canon = canonicalize_for_compare(&root);
        // 认领检查与入桶在同一把锁内（含逐级目录 fs 读）原子完成——检查-
        // 入桶之间无窗口。每级一次 canonicalize + 两个文件的 stat+read，短
        // 临界区；纯同步函数，无 await 持锁风险。
        let handle = self.knowledge_handle.read().clone();
        // 按层收集（下标 0 = 最深层），层内保持加载器原序 [AGENTS.md,
        // CLAUDE.md]（与启动发现链同序）。
        let mut levels: Vec<Vec<(std::path::PathBuf, String)>> = Vec::new();
        let mut scanned = 0usize;
        {
            let mut claims = self.instruction_claims.lock();
            // 逐级向上：直接父目录 → … → 工作区根（不含根——根链常驻注入，
            // 不重复）。fs 读用词法路径形态（与挂载 code_root 注册形态一致，
            // redirect 子树判定按词法归一）；认领键用 canonical 归一（跨
            // 8.3 短名/大小写变体去重）。
            let mut dir = parent.to_path_buf();
            loop {
                if scanned >= MAX_INSTRUCTION_ANCESTOR_SCAN {
                    break;
                }
                scanned += 1;
                let dir_canon = canonicalize_for_compare(&dir);
                // 等于根（根链常驻）或越出工作区（含符号链接解析出界）→ 停。
                if dir_canon == root_canon || !dir_canon.starts_with(&root_canon) {
                    break;
                }
                let already = claims
                    .get(session_key)
                    .is_some_and(|s| s.contains(&dir_canon));
                let level_files = if already {
                    // 已认领层级跳过 fs 读。
                    Vec::new()
                } else {
                    // 镜像优先（2026-12-07 发现②）：懒发现子目录指令同样走
                    // redirect-aware 读——三件套镜像在场读镜像，条目路径 =
                    // 实际生效源。None（未接线）= 本地直读旧形态。
                    crate::workspace_instructions::load_dir_instruction_files_with_redirect(
                        &dir,
                        handle.as_deref(),
                    )
                };
                if !level_files.is_empty() {
                    claims
                        .entry(session_key.to_string())
                        .or_default()
                        .insert(dir_canon);
                    levels.push(level_files);
                }
                // 空目录不认领：指令后到（agent/用户新写）仍可在后续 read
                // 时被发现。
                match dir.parent() {
                    Some(up) => dir = up.to_path_buf(),
                    None => break,
                }
            }
        }
        if levels.is_empty() {
            return;
        }
        // 注入顺序与启动发现链一致：层间浅→深（越深越靠后，更具体的指令
        // 后读）。收集是深→浅，按**层**反转归位——层内顺序不动（整表
        // reverse 会把同层 [AGENTS.md, CLAUDE.md] 一并翻成 [CLAUDE.md,
        // AGENTS.md]，与启动链不同序）。
        self.pending_instructions
            .lock()
            .entry(session_key.to_string())
            .or_default()
            .extend(levels.into_iter().rev().flatten());
        info!(
            "[AgentLoop] I3 lazy instructions: ancestor chain from {} ({} levels scanned) queued for next build",
            parent.display(),
            scanned
        );
    }

    /// 会话桶排空待注入指令（build_messages_inner 消费；`None` 兼容路径
    /// 落 "" 键，与发现侧的 key 约定一致）。drain 后桶删除 ⇒ 合并消息
    /// 字节回稳。
    pub(crate) fn drain_pending_instructions(
        &self,
        session_key: Option<&str>,
    ) -> Vec<(std::path::PathBuf, String)> {
        self.pending_instructions
            .lock()
            .remove(session_key.unwrap_or(""))
            .unwrap_or_default()
    }

    /// touch-driven digest invalidation — SKILLS-DIGEST BASELINE RE-ANCHOR
    /// ONLY (three-round correction, 2026-12-08). Called by the dispatch
    /// path when a read/write/edit call touches a file that is on the
    /// session's instruction chain. Scope-of-effect, precisely: this clears
    /// the P2-1 skills-digest name-set snapshot (`skills_digest_state`), so
    /// the next build re-injects the skills reminder baseline. The
    /// instruction-chain sections do NOT depend on this — they are re-read
    /// from disk on EVERY build_messages regardless, so chain freshness is
    /// structural, not invalidation-driven; for the chain this call is a
    /// no-op anchor (its observable effects: the skills reminder refresh +
    /// the info log at the call site). `session_key` is the stable key
    /// build_messages derived (first-user-content hash); the dispatch path
    /// does not know it, so this drops the WHOLE digest state entry list is
    /// not viable — instead we clear all session keys whose chain contains
    /// the touched path. Simplest correct form given the keying: clear ALL
    /// entries (re-inject once for every live session on the next build) —
    /// file touches on the chain are rare, so over-invalidation is cheap.
    pub fn invalidate_context_digests(&self) {
        self.skills_digest_state.clear_all();
    }

    /// .1 (sixth batch): retrieve relevant long-term memories for the
    /// LATEST user message (vector top-K, score-thresholded, deduped by
    /// pairwise cosine > 0.92 — goal §三 semantics). `None` whenever the
    /// feature is off (default), the manager/vector store is absent, or no
    /// hit clears the bar — `None` keeps build_messages byte-identical.
    ///
    /// v3 批次 4（①）：`session_key` 驱动域感知选域——解析器在场 = 按会话
    /// 解析（`Some(m)`=私有域 manager；`None`=回落固定臂，主 loop=主域、
    /// 项目 loop=项目域）；解析器缺省 = 固定臂（装配未升级前的行为零
    /// 变化）。与 memory 工具四件套同源（同一解析真相源
    /// `session_home::resolve_session_memory_domain` + 同一域构造单点
    /// `memory_manager_for_data_dir`——recall gate/内容闸随域自动生效）。
    #[cfg_attr(not(feature = "memory"), allow(unused_variables))]
    pub(crate) async fn prefetch_memory_context(
        &self,
        instance: &AgentInstance,
        session_key: &str,
    ) -> Option<Vec<String>> {
        #[cfg(feature = "memory")]
        {
            let (auto, top_k) = *self.memory.memory_inject_cfg.read();
            if !auto {
                return None;
            }
            // Latest USER message is the retrieval signal.
            let history = instance.get_history();
            let query = history
                .iter()
                .rev()
                .find(|t| t.role == "user")
                .map(|t| t.content.clone())?;
            if query.trim().is_empty() {
                return None;
            }
            let fixed = self.memory.memory_inject_manager.read().clone();
            let mgr = match self.memory.memory_inject_domain_resolver.read().clone() {
                Some(resolver) => resolver(session_key).or(fixed),
                None => fixed,
            }?;
            // AUTO_INJECT_MIN_SCORE (0.35) gates INSIDE search_auto_inject —
            // the plain search() runs the store's 0.7 bar (memory_search
            // tuning), which silently emptied loosely-related injection hits
            // (根因).
            let result = mgr
                .search_auto_inject(&query, top_k.max(1) + 2)
                .await
                .ok()?;
            let mut scored: Vec<(f64, String)> = result
                .entries
                .into_iter()
                .map(|e| {
                    // auto-inject 召回同样带日期
                    // 戳（时效判断不靠运气）；位于动态注入段尾部，稳定前缀
                    // 字节不受影响。
                    (
                        e.score,
                        format!(
                            "[{}] {}",
                            e.entry.created_at.format("%Y-%m-%d"),
                            clip_auto_inject_entry(&e.entry.content, MEMORY_INJECT_ENTRY_CHARS)
                        ),
                    )
                })
                .collect();
            // Sort best-first, cap at top_k.
            scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
            // Pairwise dedup: drop a weaker hit whose cosine with a kept hit
            // exceeds 0.92. Cheap at top_k+2 candidates.
            let mut kept: Vec<(f64, String)> = Vec::new();
            'cand: for cand in scored {
                for k in &kept {
                    if textwise_similar(&cand.1, &k.1) > 0.92 {
                        continue 'cand;
                    }
                }
                kept.push(cand);
                if kept.len() >= top_k.max(1) {
                    break;
                }
            }
            if kept.is_empty() {
                return None;
            }
            // 项2 P2 召回质量闸：一次批量小模型判相关后过滤。闸缺席 =
            // 原样返回（默认关，字节不变）；判定失败 fail-open 全保留；
            // 全部判为不相关 = 合法空集（无注入段）。
            let hits: Vec<String> = kept.into_iter().map(|(_, c)| c).collect();
            let hits = mgr.filter_recall_hits(&query, hits).await;
            if hits.is_empty() {
                return None;
            }
            Some(hits)
        }
        #[cfg(not(feature = "memory"))]
        {
            None
        }
    }

    /// Build the LLM message list from the instance conversation history.
    ///
    /// Injects an ephemeral "# Current Time / # Environment" system message
    /// immediately before the latest user message. The prefix through the
    /// pre-digest history stays byte-identical across requests and turns, so
    /// provider prefix caches always cover [system + history up to the digest
    /// slot]. Honest cross-turn cost shape: the digest slot MOVES FORWARD as
    /// history grows, so the whole previous turn's exchange (user message +
    /// assistant tool calls + tool results) sits after the divergence point
    /// and re-bills uncached once on the following turn; from the turn after
    /// that it lives inside the shared prefix and is cached. Within a turn,
    /// every iteration shares [prefix + digest + last user message]
    /// (minute-stable digest, steer relocation aside), so tool-loop
    /// iterations only miss on genuinely new content. This is the local
    /// optimum for an UNPERSISTED injection: persisting the digest would
    /// extend the cached prefix by the full previous turn, at the cost of
    /// polluting session files/replay/UI (deliberate non-goal); end-of-array
    /// placement trades the digest out of the within-turn shared prefix for
    /// one extra cached message cross-turn (equivalent-or-worse). The
    /// platform/shell hint steers the model away from interactive commands
    /// that hang the exec tool (e.g. bare Windows `date` vs `date /t`) —
    /// small-model-tool-robustness plan.
    ///
    /// .1 (sixth batch): `memory_hits` (caller-side async prefetch — search
    /// is async, this fn is sync) renders a `# Memory Context` section into
    /// the merged snapshot. `None`/empty = no section, byte-identical to
    /// pre-.1 output.
    pub fn build_messages(&self, instance: &AgentInstance) -> Vec<LlmMessage> {
        self.build_messages_with_memory(instance, None)
    }

    /// .1 companion: same as [`build_messages`] plus an optional
    /// pre-fetched memory-hit section.
    pub fn build_messages_with_memory(
        &self,
        instance: &AgentInstance,
        memory_hits: Option<&[String]>,
    ) -> Vec<LlmMessage> {
        self.build_messages_with_memory_annotated(instance, memory_hits, None)
            .0
    }

    /// B 线动态注入：用户画像段（mtime 门控每轮重渲染）。
    ///
    /// - 门控：`<workspace>/config/user_profile.json` **与 config.json 的
    ///   mtime 双键**任一未变 → 走缓存（字节稳定）；变了 → 重读并重渲染。
    ///   config.json 的 `user_profile.enabled` 开关翻转**只动 config 不动
    ///   画像文件**，且 disable 后 sweep no-op 永不再写画像（mtime 冻结）
    ///   ——单键时代缓存永不过期，关闭的开关在进程生命周期内不生效
    ///   （disable 后画像段仍持续注入每条消息）。config
    ///   mtime 每轮一次 stat，与 `check_config_reload` 同款成本。
    /// - 失败语义：workspace 未设 / profile 文件不存在 / config 读取失败
    ///   → 空 section（诚实降级，不炸构建）；profile 解析失败 → 空 +
    ///   warn（损坏画像不注入，等用户修复或 sweep 重建）。
    /// - 内容纯状态派生（文件内容渲染）：两次变更之间字节稳定 → prompt
    ///   cache 前缀不受损；随 InjectionRecord 台账回放一致（同机制）。
    pub(crate) fn user_profile_section_now(&self) -> String {
        // Forge 化重构（2026-11-24）：画像存储/渲染迁
        // `nemesis-forge::userprofile::store`（与挖掘器/反思/遥测同族），
        // 本体只剩 mtime 门控缓存壳。无 forge feature = 画像子系统整体
        // 裁掉（nemesis-forge 不进依赖图），恒空段。
        #[cfg(not(feature = "forge"))]
        {
            String::new()
        }
        #[cfg(feature = "forge")]
        {
            // 画像根（2026-11-24 项目会话注入修复）：显式注入优先（项目
            // loop = 主 workspace），回落 workspace_root（主/集群/headless
            // 旧行为）。scope（双 scope 拆分 2026-11-25）：项目 loop 注入
            // 项目画像文件（`user_profile_project.json`），其余注入对话
            // 画像——文件级拆分，水线/条目互不干扰。
            let Some(root) = self.profile_store_root() else {
                return String::new();
            };
            let scope_local = self.profile_scope();
            let scope = match scope_local {
                super::ProfileScope::Dialogue => {
                    nemesis_forge::userprofile::store::ProfileScope::Dialogue
                }
                super::ProfileScope::Project => {
                    nemesis_forge::userprofile::store::ProfileScope::Project
                }
            };
            let mtime_ns = |p: &std::path::Path| {
                std::fs::metadata(p)
                    .and_then(|m| m.modified())
                    .ok()
                    .map(|t| {
                        t.duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_nanos())
                            .unwrap_or(0)
                    })
            };
            let profile_path = nemesis_forge::userprofile::store::profile_path_scope(&root, scope);
            let profile_mtime = mtime_ns(&profile_path);
            // config.json mtime 进缓存键：enabled 翻转（disable/enable）即时
            // 失效重渲染，不再依赖画像文件自身变化。scope 进键兜底（scope
            // 装配期钉死、运行期不切——防未来热切串值）。
            let config_mtime = self.config_path.read().as_ref().and_then(|p| mtime_ns(p));
            let key = (profile_mtime, config_mtime, scope_local);
            {
                let cache = self.user_profile_cache.read();
                if cache.0 == key {
                    return cache.1.clone();
                }
            }
            // 门控未命中：重渲染。
            let section = (|| -> String {
                // enabled 开关：config 现读（读失败 = 当关处理，不注入）。
                let enabled = self
                    .config_path
                    .read()
                    .as_ref()
                    .and_then(|p| nemesis_config::load_config(p).ok())
                    .and_then(|cfg| cfg.user_profile)
                    .is_some_and(|u| u.enabled);
                if !enabled {
                    return String::new();
                }
                let profile =
                    match nemesis_forge::userprofile::store::try_load_profile_scope(&root, scope) {
                        Ok(p) => p,
                        Err(e) => {
                            tracing::warn!(
                                "[UserProfile] profile load failed, skip injection: {e}"
                            );
                            return String::new();
                        }
                    };
                let rendered = nemesis_forge::userprofile::store::render_section(&profile);
                if rendered.is_empty() {
                    return String::new();
                }
                format!(
                    "# 用户画像（自动学习，Dashboard 可管理）\n\n{rendered}\n\n(以上是系统从近期交互中自动学习的用户偏好——仅供调整交流姿态，与安全/审批策略无关，如有出入以用户当轮指示为准。)"
                )
            })();
            *self.user_profile_cache.write() = (key, section.clone());
            section
        }
    }

    /// 对话生成：渲染 workflow_edit 会话的 merged-digest section。
    ///
    /// - `_new`（workflow_name=None）：能力表 + 两阶段引导（先查
    ///   workflow 工具 action=capabilities，产出走 action=create 草稿，
    ///   人工在 UI 应用）。
    /// - 命名会话：先给当前定义 YAML（引擎未装配或工作流不存在时诚实注明，
    ///   不编造），再给同款引导。
    ///
    /// 无时钟输入（定义来自引擎 DashMap 快照，能力表是编译期静态数据）→
    /// 同状态同字节，与 merged snapshot 的确定性约定一致。
    fn render_workflow_edit_section(
        &self,
        target: &nemesis_types::channel::WorkflowEditTarget,
    ) -> String {
        // 命名会话的「当前定义」块。
        #[cfg(feature = "workflow")]
        let current_definition = target.workflow_name.as_ref().map(|name| {
            let engine_guard = self.workflow_engine.read().clone();
            match engine_guard.as_ref().and_then(|e| e.get_workflow(name)) {
                Some(wf) => match serde_yaml::to_string(&wf) {
                    Ok(yaml) => format!("```yaml\n{yaml}```"),
                    Err(e) => format!("(当前定义序列化失败: {e})"),
                },
                None => format!(
                    "(工作流 {name:?} 当前不存在——可能是新名字，或已被删除。\
                     把这当作全新创建处理。)"
                ),
            }
        });
        #[cfg(not(feature = "workflow"))]
        let current_definition: Option<String> = None;

        let mut out = String::from("# Workflow Editor Session (对话生成)\n\n");
        out.push_str(
            "这是工作流编辑/生成会话。目标：帮助用户创建或修改一个 NemesisBot 工作流定义。\n\n",
        );
        match (&target.workflow_name, &current_definition) {
            (Some(name), Some(def)) => {
                out.push_str(&format!("## 当前工作流：{name}\n\n{def}\n\n"));
            }
            (Some(name), None) => {
                out.push_str(&format!(
                    "## 当前工作流：{name}\n\n(工作流引擎未装配，无法读取当前定义。)\n\n"
                ));
            }
            (None, _) => {
                out.push_str("## 目标：新建工作流\n\n先用 workflow 工具（action=capabilities）查看可用的节点类型、config 字段与结构规则，再动手写定义。\n\n");
            }
        }
        out.push_str(
            "## 产出流程（两阶段，必须遵守）\n\n\
             1. 用 workflow 工具（action=capabilities）查看节点/触发器能力表（每次会话至少一次）。\n\
             2. 把完整定义交给 workflow 工具（action=create）——它只落**草稿**，不会影响任何已注册工作流。\n\
             3. 草稿保存后把结果告诉用户：用户需要在「工作流页 → 对话生成 → 草稿面板」点「应用」草稿才真正生效。\n\
             4. 响应里 validation_errors 非空时，修正定义并用同名重新保存。\n\n\
             (本 section 每轮由系统注入；修改工作流不在此处直接执行——执行仍走安全策略。)",
        );
        out
    }

    /// companion: [`build_messages_with_memory`] plus a
    /// [`crate::replay::BuildAnnotation`] recording everything a later
    /// byte-exact replay needs that is NOT derivable from the final session
    /// file — the digest injection's final-vec position, the folded history
    /// length, and the summary-cache state AS OF this build (the session
    /// file's final summary may have advanced later in the same turn).
    /// Byte-identical output to the unannotated build; the annotation rides
    /// alongside and never feeds the provider.
    ///
    /// prompt-pack pro：`channel` = 本回合来源通道（RequestContext
    /// 传入；None = 未知/调用方不提供）。Pro 体系下非 web 的外部通道触发
    /// 来源降权节；Classic 体系无论传什么都字节不变。
    pub fn build_messages_with_memory_annotated(
        &self,
        instance: &AgentInstance,
        memory_hits: Option<&[String]>,
        channel: Option<&str>,
    ) -> (Vec<LlmMessage>, crate::replay::BuildAnnotation) {
        self.build_messages_inner(instance, memory_hits, None, channel)
    }

    /// ：session_key 感知变体——生产路径（`run_loop.rs` 的
    /// `build_round_messages`）传 `Some(&context.session_key)` 以注入分支
    /// 前情提要节；测试/replay 兼容路径继续走无 key 的旧签名（其余字节
    /// 路径完全一致）。`channel` 同穿（prompt-pack pro 外部来源降权节）；
    /// 传 None = 不注入（与旧签名等价）。
    pub fn build_messages_with_memory_annotated_for(
        &self,
        instance: &AgentInstance,
        memory_hits: Option<&[String]>,
        session_key: Option<&str>,
        channel: Option<&str>,
    ) -> (Vec<LlmMessage>, crate::replay::BuildAnnotation) {
        self.build_messages_inner(instance, memory_hits, session_key, channel)
    }

    /// 构建本体（旧签名与 `_for` 变体的共享实现）。
    fn build_messages_inner(
        &self,
        instance: &AgentInstance,
        memory_hits: Option<&[String]>,
        session_key: Option<&str>,
        channel: Option<&str>,
    ) -> (Vec<LlmMessage>, crate::replay::BuildAnnotation) {
        let history = instance.get_history();

        // Inline-summary pipeline. When a summary cache is active, its `text`
        // folds the covered prefix `history[..covers_up_to]` into the leading
        // system message, and `history[covers_up_to..]` is sent verbatim. Every
        // message is either summarized (in `text`) or verbatim — no gap, no
        // overlap. With no active cache this degrades to sending the entire
        // history verbatim, byte-identical to pre-refactor behavior.
        let cache = instance.get_summary_cache();
        let active_cache = cache
            .as_ref()
            .filter(|c| !c.text.is_empty() && c.covers_up_to >= 1);

        let turns = project_history_for_request(
            &history,
            active_cache.map(|c| (c.text.as_str(), c.covers_up_to)),
        );

        // （多模态）：最新 user 注入点的判定提前——vision 投影与后面的
        // digest 注入共用同一个 index（纯 turns 派生，与注入内容无关）。
        let last_user_idx = turns
            .iter()
            .rposition(|t| t.role == "user")
            .filter(|&i| i > 0)
            .filter(|_| turns.first().is_some_and(|t| t.role == "system"));

        // （多模态）：vision=no 时把 image_refs 投影为稳定占位文本
        // （当前轮拒绝注明 / 历史轮已省略）。supported（默认放行含）零改动
        // ——纯文本请求字节不受影响（字节兼容验收 #2）。投影发生在
        // turn → 请求消息转换**之前**，图片字节根本不进请求；占位写入的是
        // 投影视图，历史持久化不动（切回 vision 模型图片原样回来）。投影
        // 标志随投影台账落盘，replay 用同一共享纯函数重放。
        let mut turns = turns;
        // BUG-20261208-074：detached 覆盖模型按实效模型解析 vision，避免读到主模型开关。
        // （vision 闸 lane 感知）：resolution 已折入通道维度（CLI 型 lane
        // 判否 source=Lane），文案按 source 分叉。
        let vision = self.current_vision_override(instance.detached_model_name().as_deref());
        let vision_projected = !vision.supported;
        if vision_projected {
            project_turns_for_no_vision(&mut turns, last_user_idx, vision.source);
        }

        let mut annotation = crate::replay::BuildAnnotation {
            digest_index: None,
            stable_index: None,
            branch_index: None,
            time_index: None,
            history_len: turns.len(),
            summary_as_of: active_cache.map(|c| crate::replay::SummaryAsOf {
                covers_up_to: c.covers_up_to,
                text: c.text.clone(),
            }),
            vision_projected,
            vision_source: if vision_projected {
                Some(vision.source)
            } else {
                None
            },
        };

        // （2026-12-14 缓存命中修复 F1）时间节从合并快照拆出为独立恒尾消息
        //（组装处 extend 之后 push）——根因：GLM 实测（2026-12-14 缓存命中率
        // 分析，31 调用抓包）digest 内嵌分钟时间节是前缀断裂主因之一：分钟
        // 翻动 → digest 起点之后历史全价重算。拆出后请求间分叉点=恒尾时间
        // 消息（上次请求末尾）→ 历史前缀恒命中，digest 只重计自身。
        // 分钟粒度保留：恒尾位置使其翻动零缓存损失（其后无内容），粒度只
        // 影响模型读到的稳定性。
        let now = chrono::Local::now()
            .format("%Y-%m-%d %H:%M (%A)")
            .to_string();
        #[cfg(target_os = "windows")]
        let env_hint = "platform: windows\ndefault_shell: cmd\ntime_cmd: use `date /t` or `echo %date% %time%` or PowerShell `Get-Date`";
        #[cfg(not(target_os = "windows"))]
        let env_hint = "platform: unix\ndefault_shell: sh\ntime_cmd: use `date`";
        // 前置稳定块（2026-12-13 稳定上下文前置与缓存命中优化）：每轮重发的
        // 合并快照里「用户不改且系统也不自己改」的稳定节搬到独立第 2 条
        // system 消息（紧跟 system#1、压缩摘要/历史之前）——它们此前排在
        // 合并快照第一节（含每轮变化的时间戳）之后，快照其后一切内容每轮
        // 全价重算；前置到 system 区后 provider 前缀缓存可命中整个稳定块。
        // 归属裁决（计划文档 2026-12-13）：前置 = Environment/extra_dirs/VM
        // 注记/File References/untrusted 声明/dev_env/指令链/TIANGONG/
        // workflow_edit/skills 目录（带启动快照去重）/tier 档位/Runtime
        // Policy 三项/Pro paste_data；尾部 = 时间戳+取代注记/skills 变更
        // 提醒/forge 洞察/惰性发现/Memory/外部变更/Open Files/WIP/mode/
        // voice/用户画像/Pro external_channel/lazy schema。15/16（洞察/
        // 画像）刻意留尾部——用户拍板不能会话内冻结；9/10（TIANGONG/
        // 指令链）不冻结、放前面。
        let mut stable_env_section = format!("# Environment\n{env_hint}");
        // 项目附加放行目录（2026-12-08）：直接把用户为本项目添加的 extra_dirs
        // 写入 Environment 节，让模型无需盲搜即可一次性定位目录。路径整个
        // 会话不变 → 字节稳定。workspace 路径行删除（2026-12-13 去重）：
        // system#1 的 ## Workspace 已含同一信息（ContextBuilder 渲染），
        // 快照里重复一行每轮全价重算无收益。
        let extra_dirs = self.workspace_extra_dirs.read().clone();
        if !extra_dirs.is_empty() {
            stable_env_section.push_str(&format_extra_dirs_snapshot(&extra_dirs));
        }
        // VM 档执行环境注记（审计收口）：resolver 每 build 现查档位
        //（与 BackendRoutingExecutor 同源语义——切档下一轮即真），vm 档
        // 追加 guest 路径语义行，process 档空串不追加（字节不变，golden
        // 快照不受扰）。常量文本跨轮稳定。
        let mut is_vm_exec_env = false;
        if let Some(resolver) = self.exec_env_resolver.read().as_ref() {
            let note = resolver();
            if !note.is_empty() {
                is_vm_exec_env = true;
                stable_env_section.push_str(&format!("\n{note}"));
            }
        }
        // 文件引用规范（2026-11-14 BUG 提示词半边）：LLM 列界外目录时
        // 习惯转述裸文件名，前端链接按工作区相对解析必败 → 祖先回退误导。
        // 规则钉进前置块（常量文本跨轮稳定）。
        stable_env_section.push_str(
            "\n# File References\n\
             - 工作区内文件：用相对路径引用。\n\
             - 工作区外文件：必须用完整绝对路径（如 C:/path/file.md），相对路径或裸文件名无法被前端链接解析。\n\
             - 罗列文件清单（列目录/表格式回复）时：逐条带完整路径，不要只写文件名。",
        );
        // （2026-11-19 安全图谱批） 内容隔离边界声明——告知模型
        // <untrusted_content> 标记语义（chat_guard::UNTRUSTED_DECLARATION，
        // 常量文本跨轮字节稳定）。开关关时不注入——声明与实际包裹行为
        // 一致，不撒谎。
        if self.current_untrusted_wrap() {
            stable_env_section.push_str(chat_guard::UNTRUSTED_DECLARATION);
        }
        // （2026-12-14 F1）原尾部时间戳节已拆出为独立恒尾消息（time_
        // snapshot_msg，组装处构造）——动态快照不再内嵌每轮必变的时间戳。

        // /（多模态）：turn → 请求消息统一走 `turn_to_request_message`
        // （与 replay 重建共用；image_refs 每轮水合重读，失效 → 占位文本）。
        // ⑥ hydrate 回退查找：fallback 根 = 自会话 home（fork copy-on-fork
        // 语义——源路径失效时自 home 副本命中）。未绑定/根缺席 = None，
        // 行为零变化；根一致性同 plans/uploads/images——会话资产区根统一
        // 走 session_homes_root（2026-11-16 污染修复：项目会话 home 在主
        // workspace，不再随项目 loop 落项目目录）。
        let hydrate_home = session_key.and_then(|sk| {
            let root = self.session_homes_root();
            crate::session_home::resolve_session_home(&root, sk)
        });
        let turn_to_msg = |turn: &crate::types::ConversationTurn| {
            turn_to_request_message_in(turn, hydrate_home.as_deref())
        };

        // Inject dyn_msg just before the last user message, but only when there
        // is a system prompt at turns[0] to protect (otherwise there's no
        // cached prefix to preserve).
        //
        // (.2) + +: the skills-catalog digest, the
        // workspace instruction chain, AND the time/env snapshot ride ONE
        // injection point as a single MERGED message (sections inside one
        // <system-reminder> wrapper), with the same prefix-protection
        // condition. Re-emitted on EVERY build (not persisted in history) —
        // deterministic rendering keeps it byte-identical while nothing
        // changed, which is what preserves the provider prefix. Sections
        // re-read from disk each build, so file touches are picked up
        // naturally ('s invalidate call is a structural no-op).
        // （2026-12-13 稳定上下文前置与缓存命中优化）三层注入拆分：
        //
        //   stable_msg   —— 前置稳定块：独立第 2 条 system 消息（messages[1]，
        //                  system#1 之后、压缩摘要/历史之前）。装「用户不改且
        //                  系统也不自己改」的稳定节——指令链/TIANGONG/dev_env/
        //                  tier/Runtime Policy 三行/Pro paste_data/skills 目录
        //                  （启动快照去重）。此前它们排在合并快照（含每轮变化
        //                  的时间戳）之后、且位于历史之后 → 每轮全价重算；
        //                  前置后落进 provider 前缀缓存覆盖区（anthropic lane
        //                  收进 system[]），大块指令链从每轮全价变缓存命中。
        //   branch_msg   —— Branch Context 独立消息（messages[2]，role=
        //                  snapshot_role，不包帧——拍板形态）。内容落盘在
        //                  会话 sidecar meta（branch_summary），写定后不变
        //                  ⇒ 字节稳定。
        //   context_digest_msg —— 动态快照（原合并消息瘦身版；包装/role/
        //                  注入位置不变）：时间戳+取代注记打头、动态节跟随。
        //                  时间戳之后的尾部内容本来就缓存不住，动态节留尾部
        //                  零额外成本。
        //
        // 三层均每 build 重渲（磁盘=真相），字节稳定纪律不变；历史节选区
        //（指令链/TIANGONG）与动态节逐节迁移，节内渲染代码不动（trust
        // 三分闸/逃逸/注释原样）。
        let (stable_msg, branch_msg, context_digest_msg): (
            Option<LlmMessage>,
            Option<LlmMessage>,
            Option<LlmMessage>,
        ) = {
            let loader = self.skills_loader.read().clone();
            let ws_root = self.workspace_root.read().clone();
            // 一次取技能清单：稳定块（目录去重）与动态块（变更提醒）共用。
            let skills_infos = loader.as_ref().map(|l| l.list_skills()).unwrap_or_default();
            // 共享运行时状态（稳定块 Runtime Policy 三行 + 动态块 mode/voice
            // 都要读；一次计算两处消费，逐 build 现读——热切下一轮生效不变）。
            #[cfg(feature = "security")]
            let guardian_on = self
                .security
                .security_plugin
                .as_ref()
                .is_some_and(|p| p.judge().is_some());
            #[cfg(not(feature = "security"))]
            let guardian_on = false;
            let approval_on = *self.interactive_approval.read();
            let tier_now = *self.tier.read();
            // （devtool-upgrade）：模式进快照——Plan 时模型当轮就
            // 能读到「不许改文件」，与供给/分发双闸互补（提醒是软约束）。
            let mode_now = self.mode();
            // plan 放行目录动态写入（统一定义 plan_products_dir_for——
            // 绑定会话 = <session_home>/plans，项目会话 = <agent_home>/plans，
            // 主会话 = <workspace>/plans）。静态旧文案「plans/」会把项目
            // 会话的模型引向已禁写的项目目录 plans/，必吃一次拒绝回灌才能
            // 自纠。session_key 缺席（系统消息）= loop 级回落。
            let plan_dir_line = (match session_key {
                Some(sk) => self.plan_products_dir_for(sk),
                None => self.plan_products_dir(),
            })
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "plans/".to_string());
            let mode_line = match mode_now {
                crate::types::AgentMode::Plan => format!(
                    "plan（PLAN mode: do not modify files. Present your plan as text; write_file under {plan_dir_line} is the only write allowed. User can switch back with /build.）"
                ),
                crate::types::AgentMode::Build => "build（正常全量工具）".to_string(),
            };
            // 语音 realtime：语音对话模式提示词。热态经
            // voice_prompt Arc<AtomicBool>（gateway `set_voice_prompt` 注入，
            // `chat_config_set` 改内存热态即被下轮读到）。
            let voice_prompt_on = self
                .voice_prompt
                .read()
                .as_ref()
                .is_some_and(|f| f.load(std::sync::atomic::Ordering::Relaxed));

            // ============ 前置稳定块（缓存命中优化主收益面）============
            // 节序：Environment（env_hint+extra_dirs+VM 注记+File References+
            // untrusted 声明）→ skills 目录（启动快照去重）→ dev_env → 指令链
            // → TIANGONG → workflow_edit → tier 档位 → Runtime Policy 三行 →
            // Pro paste_data。forge 洞察/用户画像刻意不在——用户拍板不能会话
            // 内冻结（否则会话内 LLM 永远无法更了解用户）。
            let mut stable_sections: Vec<String> = vec![stable_env_section];
            // skills 目录（启动快照去重）：system#1 已有 ## Loaded Skills
            // （ContextBuilder bullet 形态）——当前目录与启动快照逐字节相等 →
            // 本节零字节（去重）；中途装卸过技能 → 渲染完整当前目录 + 更新
            // 注记（变更可见，同时取代 system#1 的陈旧 bullet）。基线 =
            // 每会话首次 build 无条件落（含空目录/loader 缺席的 "" 基线
            // ——0→N 装也能出更新节），会话内不漂移。loader 中途接入的
            // 假更新窗在现有装配序下不可达（工厂在首 build 前接线）。
            // （BUG-20261218-032：旧段描述退役 OnceLock 机制且虚构
            // 「loader 缺席不取基线」守卫——该守卫从未实现。）
            let skills_catalog = crate::skills_digest::catalog_from_skills_infos(&skills_infos);
            let skills_rows = crate::skills_digest::render_skills_digest(&skills_catalog);
            // 会话级基线（BUG-20261217-010）：entry 首见落基线——每会话的
            // 「启动时刻」各自成立，跨会话互不污染（loop 级 OnceLock 会让
            // 后开会话拿先开会话的基线，首轮即见失实更新节）。
            let skills_startup = self
                .skills_startup_digest
                .write()
                .entry(session_key.unwrap_or("").to_string())
                .or_insert_with(|| skills_rows.clone())
                .clone();
            if !skills_rows.is_empty() && skills_rows != skills_startup {
                stable_sections.push(format!(
                "# Available Skills（运行期更新）\n{skills_rows}\n(以上是当前技能目录——与本会话启动时的快照不同（中途装卸过技能），以此为准。)"
            ));
            }
            // 本机开发环境工具链资源库（`config.dev_env.json`，mtime 热缓存）：
            // 属本机用户可信资源配置，不受外部仓库 `InstructionTrust::Isolated` 过滤；
            // 仅当处于 VM Guest 档（`is_vm_exec_env`）时跳过宿主机工具链段，避免误导
            // 模型在 Linux VM 中调用宿主机路径。开关关或未装配返回 None，零字节变化。
            if !is_vm_exec_env
                && let Some(section) = self
                    .dev_env_section_source
                    .read()
                    .as_ref()
                    .and_then(|source| source())
            {
                stable_sections.push(section);
            }

            // ============ 动态快照（每轮变化，留在尾部）============
            // （2026-12-14 F1）时间节已拆出为独立恒尾消息——此处各节只在
            // 有内容时出现（字节稳定纪律：无变化轮 = 与上一轮逐字节一致）。
            let mut sections: Vec<String> = Vec::new();
            // P2-1（2026-11-19）：技能集变更提醒——会话
            // 首启=落基线零提醒；装/卸后下一轮一行「+x/-y」；无变化
            // None 零字节（cache 纪律：提醒只在变化轮出现，而那轮目
            // 录字节本来就变，零额外失效）。空目录也过闸：0→N 装 /
            // N→0 卸两臂都值得提醒（卸空时目录节本身消失，提醒行是
            // 唯一信号）。session_key None（旧签名/兼容路径）落 ""
            // 键自成一基线，与会话互不串扰。
            let skill_names: Vec<String> = skills_infos.iter().map(|s| s.name.clone()).collect();
            if let Some(reminder) = self
                .skills_digest_state
                .change_reminder(session_key.unwrap_or(""), &skill_names)
            {
                sections.push(reminder);
            }
            // 自学习铺路批次一（2026-11-24）：active 洞察常驻段（forge
            // 台账 <workspace>/forge/insights.json）。闭包缺席（headless/
            // 测试/forge 裁剪装配）或台账空/损坏 fail-closed = 段缺席零
            // 字节（cache 纪律）；每 build 从盘重渲，文件不变 ⇒ 输出字节
            // 不变（与 skills digest 同款字节稳定语义）。渲染异常不炸
            // loop（闭包内部已吞错降级 None）。留尾部（2026-12-13 拍板：
            // 洞察不能会话内冻结）。
            if let Some(section) = self
                .insights_section_source
                .read()
                .as_ref()
                .and_then(|source| source())
            {
                sections.push(section);
            }
            if let Some(ref root) = ws_root {
                // 信任档三分——isolated 整段跳过（指令链
                // 完全不进上下文）；annotate 注入但前置不可信来源横幅；
                // trusted verbatim（主循环行为，缺省）。区块逐 build 重渲染
                // ——运行中 `projects.trust` 热更新下一轮即生效，无残留。
                let trust = *self.instruction_trust.read();
                if trust != crate::workspace_instructions::InstructionTrust::Isolated {
                    let cwd = root.clone(); // workspace root ≈ conversation cwd
                    // 镜像优先（2026-12-07 发现②）：链水合同走「以知识库
                    // 为主」读形态——三件套镜像在场读镜像，条目路径 = 实际
                    // 生效源。None（未接线）= 本地直读旧形态逐字节一致。
                    let handle = self.knowledge_handle.read().clone();
                    let chain = crate::workspace_instructions::load_instruction_chain_with_redirect(
                        root,
                        &cwd,
                        handle.as_deref(),
                    );
                    let mut rendered =
                        crate::workspace_instructions::render_instructions_section(&chain);
                    if !rendered.is_empty() {
                        if trust == crate::workspace_instructions::InstructionTrust::Annotate {
                            rendered = format!(
                                "{}

{}",
                                crate::workspace_instructions::UNTRUSTED_INSTRUCTIONS_BANNER,
                                rendered
                            );
                        }
                        // （2026-12-13 前置迁移）指令链节 → 前置稳定块。
                        stable_sections.push(rendered);
                    }
                }
            }
            // 知识库重定向（天工系统 v1，2026-11-26）：TIANGONG 存在性
            // 声明段（闭包缺席 = 段缺席零字节；开关关 fail-closed 同样
            // None）。与现有注入链并列小段——现有链零改动。每 build 从盘
            // 重渲（KnowledgeHandle mtime 缓存），knowledge.set 写盘后下
            // 一轮即生效。
            // 信任档三分（v1 备案②落地，知识库项目臂 D1 2026-12-01）：
            // TIANGONG.md 是项目域外部内容——声明段与指令链/惰性发现
            // 同款三分闸（isolated 整段跳过 / annotate 前置同款横幅 /
            // trusted verbatim）。主对话与 selfbuilt 恒 Trusted = 行为
            // 零变化；项目会话 per-project 信任档经 projects.trust 热更
            // 新即时生效（同上方指令链——区块逐 build 重渲染，无残留）。
            // 闸只裁上下文声明面：四工具路径重定向是程序行为不进上下文
            // （配置的读写一致性机制，非内容注入），不受信任档影响。
            if let Some(section) = self
                .knowledge_section_source
                .read()
                .as_ref()
                .and_then(|source| source())
            {
                let trust = *self.instruction_trust.read();
                if trust != crate::workspace_instructions::InstructionTrust::Isolated {
                    let section =
                        if trust == crate::workspace_instructions::InstructionTrust::Annotate {
                            format!(
                                "{}

{}",
                                crate::workspace_instructions::UNTRUSTED_INSTRUCTIONS_BANNER,
                                section
                            )
                        } else {
                            section
                        };
                    // （2026-12-13 前置迁移）TIANGONG 声明节 → 前置稳定块。
                    stable_sections.push(section);
                }
            }
            // (devtool-upgrade): lazily discovered sub-directory
            // instructions — one-shot section drained from the instance
            // (same channel shape as the external_changes section below;
            // empty between discoveries keeps the merged message
            // byte-stable). Claims live on the instance, so dedup is
            // session-scoped.
            // 惰性发现区块同样受信任档约束——isolated 只排空不渲染
            // （缓冲有界，内容不进上下文）；annotate 前置同款横幅。恒排空
            // （claims 是 session 级一次性），trust 决定的是渲染与否。
            // （BUG-20261202-022：排空走 loop 级会话桶，不再挂 instance。）
            let pending_instructions = self.drain_pending_instructions(session_key);
            if !pending_instructions.is_empty() {
                let trust = *self.instruction_trust.read();
                if trust != crate::workspace_instructions::InstructionTrust::Isolated {
                    let mut rendered =
                        crate::workspace_instructions::render_new_instructions_section(
                            &pending_instructions,
                        );
                    if trust == crate::workspace_instructions::InstructionTrust::Annotate {
                        rendered = format!(
                            "{}

{}",
                            crate::workspace_instructions::UNTRUSTED_INSTRUCTIONS_BANNER,
                            rendered
                        );
                    }
                    sections.push(rendered);
                }
            }
            // .1 (sixth batch): pre-fetched memory hits as a section. The
            // caller (run_llm_loop) did the async search against the CURRENT
            // user message; here we only render. Empty/None ⇒ no section ⇒
            // byte-identical output to auto_inject=false.
            if let Some(hits) = memory_hits
                && !hits.is_empty()
            {
                let body = hits
                    .iter()
                    .map(|h| format!("- {}", h))
                    .collect::<Vec<_>>()
                    .join("\n");
                sections.push(format!(
                        "# Memory Context\n{body}\n\n(以上是自动检索到的相关长期记忆，可能与当前对话有关，也可能无关——自行判断取舍。)"
                    ));
            }
            // (devtool-upgrade): externally-changed workspace
            // files since the last build — one-shot section (drained here;
            // absent when nothing changed, keeping the message byte-stable
            // between turns). The watcher-side ignore table + self-write
            // window keep this quiet; ≤10 entries per flush, ≤32 buffered.
            let external_changes = self.drain_external_changes();
            if !external_changes.is_empty() {
                sections.push(crate::fs_watcher::render_external_changes_section(
                    &external_changes,
                ));
            }
            // （devtool-upgrade）：当前轮客户端上报的打开文件路径
            // —— per-turn ephemeral 状态（process_admitted 按会话键 set /
            // 出轮 remove，BUG-20261125-068 分桶：只取本会话键；None 键
            // 兼容路径落 "" 键，与 skills_digest_state 先例同形）。
            // 只渲染路径不读内容（annotation 语义；agent 真正读文件仍走
            // read_file 工具与安全 8 层，零新增信任面）。空 = 无 section
            // （字节稳定）；turn 内多迭代状态不变 → 每次构建字节一致；
            // 回放走 InjectionRecord 台账记录的 digest 内容（transient
            // 注入既有机制，零额外回放工作）。
            let open_files = self
                .pending_open_files
                .lock()
                .get(session_key.unwrap_or(""))
                .cloned()
                .unwrap_or_default();
            if !open_files.is_empty() {
                let body = open_files
                    .iter()
                    .map(|p| format!("- {}", p))
                    .collect::<Vec<_>>()
                    .join("\n");
                sections.push(format!(
                    "# Open Files (client-reported)\n{body}\n\n(以上是客户端上报的当前打开文件路径，顺序=上报顺序，仅供参考——读取文件仍受安全策略约束。)"
                ));
            }
            // 对话生成：workflow_edit 会话上下文。命名会话渲染
            // 当前定义 YAML（引擎未装配/未找到时诚实注明）；_new 会话渲染
            // 能力表引导块。空目标 = 无 section（字节稳定）。内容随既有
            // InjectionRecord 台账落账 → 回放免费一致（同机制）。
            let wf_edit_target = self
                .pending_workflow_edit
                .lock()
                .get(session_key.unwrap_or(""))
                .cloned();
            if let Some(target) = wf_edit_target {
                // （2026-12-13 前置迁移）workflow_edit 节 → 前置稳定块
                //（编辑会话内定义 YAML 相对稳定；变更一次性打断缓存尾部
                // 之后自动重建，换取轮内多次 build 的命中）。
                stable_sections.push(self.render_workflow_edit_section(&target));
            }
            // /：分支前情提要（Branch Context）已上移为独立消息
            // （2026-12-13 缓存命中优化）：fork 遗弃后缀 ≥3 轮时由
            // small_model 生成的结构化摘要（compact 七节 schema），落盘在新会话 sidecar meta
            // 的 branch_summary 字段；内容/闸（session_key None 不注入、
            // meta 无摘要/摘要为空不注入）逐字节保持，见块尾 branch_msg
            // 构造——role=snapshot_role、不包帧、messages[2]。rewind 已于
            // 2026-11-24 撤除生成并 purge 已有（删除语义：已删内容衍生物
            // 不回流模型上下文）。
            // wip 侧车「中断现场恢复」节（批二 A，2026-11-22）：上一 turn
            // 被硬杀（gateway 重启/崩溃）时，turn 起点消费暂存的执行现场
            // （逐事件事实记录）整 turn 注入。peek 语义——同一 turn 多轮
            // 构建注入同一文本（字节稳定，续轮上下文不丢现场）；清理收口
            // 在 finalize_turn_shared 折叠。内容随既有 InjectionRecord 台账
            // 落账 → replay 一致（同 transient 注入既有机制）。
            if let Some(sk) = session_key
                && let Some(scene) = self.wip_journal.pending_for(sk)
            {
                sections.push(crate::wip_journal::render_injection_section(&scene));
            }
            // （2026-12-13 前置迁移）guardian/approval/tier/mode/plan_dir/
            // mode_line/voice_prompt 七项共享状态已上移到块头一次计算
            // （稳定块 Runtime Policy 三行与动态块 mode/voice 两处消费）。
            if voice_prompt_on && tier_now != nemesis_types::capability::ModelTier::Mini {
                sections.push(
                    "# Voice Dialogue Mode（语音对话）\n当前处于语音对话模式：你的回复将被朗读给用户听。\n- 用口语化的短句回复，避免书面腔和长段落\n- 不要使用 markdown（标题、列表、粗体、表格等符号念不出来）\n- 代码、链接、长列表用一句话概括（例如「完整代码我放在了回复里，请在屏幕上查看」）\n(以上是宿主按语音对话开关注入的模式提示，非用户发言。)".to_string(),
                );
            }
            // B 线动态注入：用户画像段——mtime 门控每轮重渲染，
            // sweep 学习 / veto / disable 即时生效（原挂 ContextBuilder build
            // 时冻结，仅 classic 路径覆盖；迁入 snapshot 后 classic/pro 与所有
            // loop 统一）。内容纯状态派生 → 字节稳定；随 InjectionRecord 台账
            // 回放一致（同机制）；空 = 无 section。
            let profile_section = self.user_profile_section_now();
            if !profile_section.is_empty() {
                sections.push(profile_section);
            }
            // E 线动态注入：tier 档位段——每轮从 live tier 渲染
            // （`check_config_reload` 热切后下轮即生效，原 build 时冻结会滞后
            // 到重启）。纯状态派生字节稳定；Standard 档 = 零字节无 section。
            // （2026-12-13 前置迁移）→ 前置稳定块。
            let tier_section = crate::context::prompt_profile_section(
                crate::context::PromptProfile::from_tier(tier_now),
            );
            if !tier_section.is_empty() {
                stable_sections.push(tier_section);
            }
            // Runtime Policy 稳定三行 → 前置稳定块（2026-12-13 拆分）：
            // approval/guardian/model_tier 极少变（热切 tier 才动一次）；
            // mode 切换是会话内常态动作 → 留尾部独立 # Runtime Mode 节
            //（切模式只打断动态尾部，稳定块缓存不动）。
            stable_sections.push(format!(
                "# Runtime Policy\napproval: {}\nguardian: {}\nmodel_tier: {}\n(当前审批/守护/模型档位运行时策略快照；策略变更后下一次构建生效。)",
                if approval_on {
                    "interactive（ask 规则触发弹窗审批）"
                } else {
                    "off（无交互审批，ask 规则按默认策略处理）"
                },
                if guardian_on {
                    "on（CRITICAL 操作语义二审）"
                } else {
                    "off"
                },
                tier_now,
            ));
            // prompt-pack pro：输入数据声明（稳定，2026-12-13 → 前置稳定
            // 块）+ 外部来源降权（channel 跨会话可变 → 留尾部），只在 Pro
            // 体系渲染（Classic 体系字节不变承诺——golden 特征测试钉住
            // messages 全文）。内容纯状态派生 → 字节稳定纪律成立。
            if *self.prompt_system.read() == crate::prompt::PromptSystem::Pro {
                stable_sections.push(crate::prompt::render_paste_data_section());
                if let Some(ch) = channel
                    && ch != "web"
                    && !crate::session::is_internal_channel(ch)
                {
                    sections.push(crate::prompt::render_external_channel_section(ch));
                }
            }
            // # Runtime Mode（2026-12-13 从 Runtime Policy 拆出的尾部节）。
            sections.push(format!(
                "# Runtime Mode\nmode: {mode_line}\n(当前工作模式快照；模式切换后下一次构建生效。)"
            ));
            // 建设：已解锁 schema 注记节——惰性
            // 供给下模型经 tools_schema_get 取回过的 schema 在这里持续携带。
            // 累积渲染（append-only 前缀稳定，新增只失效 cache 尾部）；lazy
            // 关 = 无节零字节；session_key None 不注入（Branch Context 同款
            // 先例）。内容纯状态派生（解锁账+registry）→ 字节稳定；随
            // InjectionRecord 台账回放一致。
            if self.current_lazy_tool_schema() {
                let unlock_section = self.schema_unlock_section(session_key);
                if !unlock_section.is_empty() {
                    sections.push(unlock_section);
                }
            }
            // 帧级闭合标签逃逸（BUG-20261123-006）：动态 sections 在
            // 唯一包装点统一过 `</system-reminder>`（大小写折叠）逃逸
            // ——memory hits / 用户画像等各 section 的内容源含对话派生
            // 文本，散点逐段逃逸会漏（未来新增 section 同样自动覆盖）。
            // 良性内容零命中 → 字节不变，prompt cache 前缀不受影响；
            // 已逃逸形态（`<\/...>`）不匹配 needle，双层逃逸不会叠加。
            // （前置稳定块/branch 消息不包帧 → 无闭合标签可逃逸，不进
            // 本包装点。）
            let context_digest_msg: Option<LlmMessage> = {
                // （2026-12-14 F1）sections 全空（防御：当前 Runtime Mode 节
                // 恒在，理论不可达）= digest 消息缺席——不发空壳包帧。
                if sections.is_empty() {
                    None
                } else {
                    let merged = format!(
                        "<system-reminder>\n{}\n</system-reminder>",
                        nemesis_utils::sanitize::escape_closing_tag(
                            &sections.join("\n\n"),
                            "system-reminder"
                        )
                    );
                    self.skills_digest_state
                        .should_inject("", &merged) // stateless since round-5
                        .map(|m| LlmMessage {
                            // user-role snapshot (was system) — the
                            // system prompt stays byte-frozen; dynamic facts
                            // arrive as conversation messages.: role is
                            // configurable for strict chat templates that
                            // reject adjacent user/user pairs.
                            role: self.snapshot_role.read().clone(),
                            content: m,
                            tool_calls: None,
                            tool_call_id: None,
                            reasoning_content: None,
                            images: Vec::new(),
                        })
                }
            };
            // 前置稳定块消息：恒在（stable_sections 至少含 Environment
            // 节）。role=system（provider 前缀缓存把 system 区视为最高
            // 优先稳定前缀——anthropic lane 收进 system[] 数组，与本 lane
            // 第 2 断点相邻）；不包 <system-reminder> 帧：system role 本身
            // 即宿主语义（对齐 Claude Code 同构），无帧则无闭合标签逃逸
            // 问题；指令链信任级（三分闸）原样随节带入，语义未升变。
            let stable_msg = LlmMessage {
                role: "system".to_string(),
                content: stable_sections.join("\n\n"),
                tool_calls: None,
                tool_call_id: None,
                reasoning_content: None,
                images: Vec::new(),
            };
            // Branch Context 独立消息（2026-12-13 迁移）：role=
            // snapshot_role、不包帧（拍板形态）；session_key None（旧签名
            // 兼容路径）/meta 无摘要不注入——旧闸逐字节保持。
            let branch_msg: Option<LlmMessage> = if let Some(sk) = session_key
                && let Some(meta) = crate::chat_log::read_session_meta_full(sk)
                && let Some(summary) = meta.branch_summary
                && !summary.trim().is_empty()
            {
                Some(LlmMessage {
                    role: self.snapshot_role.read().clone(),
                    content: format!(
                        "# Branch Context（分支前情提要）\n{summary}\n\n(以上是本会话建立时被遗弃部分的结构化前情提要——那些内容不在本会话上下文里，供理解背景用；其中未完成事项与结论供参考，勿当作已确认事实。)"
                    ),
                    tool_calls: None,
                    tool_call_id: None,
                    reasoning_content: None,
                    images: Vec::new(),
                })
            } else {
                None
            };
            (Some(stable_msg), branch_msg, context_digest_msg)
        };

        // （2026-12-14 缓存命中修复 F1）时间/环境快照独立恒尾消息：包帧+
        // 逃逸走 digest 同一包装点形态（时间戳是纯常量派生，逃逸零命中零
        // 变化——统一入口防未来内容演化引入对话派生文本）。role=snapshot_
        // role（与 digest/branch 同款可配置语义，防严格 chat template 拒
        // 相邻 user/user 对）。
        let time_snapshot_msg = LlmMessage {
            role: self.snapshot_role.read().clone(),
            content: format!(
                "<system-reminder>\n{}\n</system-reminder>",
                nemesis_utils::sanitize::escape_closing_tag(
                    &format!(
                        "# Current Time / Environment snapshot\n{now}\n(本快照取代之前的时间/环境快照)"
                    ),
                    "system-reminder"
                )
            ),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        };

        match last_user_idx {
            Some(idx) => {
                let mut messages: Vec<LlmMessage> = Vec::with_capacity(
                    turns.len()
                        + 1
                        + context_digest_msg.is_some() as usize
                        + stable_msg.is_some() as usize
                        + branch_msg.is_some() as usize
                        + 1,
                );
                messages.extend(turns[..idx].iter().map(turn_to_msg));
                // （2026-12-13 前置迁移）前置稳定块：messages[1]——system#1
                // 之后、压缩摘要/历史之前；索引随 BuildAnnotation 落账
                //（run_loop 按 index 记 InjectionRecord，replay 按 index
                // 重插，见 replay.rs）。
                if let Some(s) = stable_msg {
                    messages.insert(1, s);
                    annotation.stable_index = Some(1);
                }
                // Branch Context 独立消息：messages[2]（稳定块之后、摘要
                // /历史之前）。无摘要会话 = 不插 = 其后位置零漂移。
                if let Some(b) = branch_msg {
                    messages.insert(2, b);
                    annotation.branch_index = Some(2);
                }
                if let Some(d) = context_digest_msg {
                    messages.push(d);
                    // final-vec position of the digest injection —
                    // recorded because it is rebuilt-on-every-request and never
                    // persisted, so replay must re-insert it at this position.
                    annotation.digest_index = Some(messages.len() - 1);
                }
                messages.extend(turns[idx..].iter().map(turn_to_msg));
                // （2026-12-14 F1）时间/环境快照恒尾消息：最后一条——请求间
                // 分叉点由它决定=上次请求末尾（其后无内容）→ 分钟翻动只重计
                // 自身零字节，digest/历史前缀全在分叉点前恒命中。voice_append
                // 等按 role 定位最后 user 的消费点须排除本消息（run_loop 按
                // time_index 排除）。
                messages.push(time_snapshot_msg);
                annotation.time_index = Some(messages.len() - 1);
                (messages, annotation)
            }
            None => (turns.iter().map(turn_to_msg).collect(), annotation),
        }
    }

    // -----------------------------------------------------------------------
    // Slash command handling
    // -----------------------------------------------------------------------
}

// ---------------------------------------------------------------------------
// 自由函数归位（c 自 loop.rs 根搬迁；仅增 pub(crate) 可见性标注）
// ---------------------------------------------------------------------------

/// .1 (sixth batch): cheap text similarity (char-bigram Jaccard) for the
/// auto-inject dedup pass. Approximates "same memory, near-identical text"
/// without another embedding call — the dedup bar (0.92) is deliberately
/// high so only true near-duplicates are dropped.
// Only called from the `#[cfg(feature = "memory")]` dedup pass — same gate
// pattern as `prefetch_memory_context` above, so memory-off builds stay
// warning-free.
#[cfg_attr(not(feature = "memory"), allow(dead_code))]
pub(crate) fn textwise_similar(a: &str, b: &str) -> f64 {
    let bigrams = |s: &str| -> std::collections::HashSet<(char, char)> {
        let t: Vec<char> = s.chars().collect();
        t.windows(2).map(|w| (w[0], w[1])).collect()
    };
    let (ba, bb) = (bigrams(a), bigrams(b));
    if ba.is_empty() && bb.is_empty() {
        return 1.0; // both empty (or single-char) → identical
    }
    if ba.is_empty() || bb.is_empty() {
        return 0.0;
    }
    let inter = ba.intersection(&bb).count() as f64;
    let union = ba.union(&bb).count() as f64;
    inter / union
}

/// build an LLM wire message from a ConversationTurn preserving the
/// original structure (role/content/tool_calls/tool_call_id/reasoning) — the
/// same projection `build_messages`'s `turn_to_msg` performs. Shared by the
/// summarizers so the summary request's prefix messages are byte-equal to the
/// main loop's.
///
/// （多模态）：摘要请求**不发图片字节**（摘要模型可能是不支持视觉的廉价
/// 档，且图片字节会破坏前缀复用的字节等价前提）——历史 turn 的
/// `image_refs` 在此不水合，`images` 恒空。失效图片的占位文本也只出现在
/// 主循环请求（`turn_to_request_message`）里，摘要请求保持纯文本。
pub(crate) fn conversation_turn_to_llm_message(
    turn: &crate::types::ConversationTurn,
) -> LlmMessage {
    LlmMessage {
        role: turn.role.clone(),
        content: turn.content.clone(),
        tool_calls: if turn.tool_calls.is_empty() {
            None
        } else {
            Some(turn.tool_calls.clone())
        },
        tool_call_id: turn.tool_call_id.clone(),
        reasoning_content: turn.reasoning_content.clone(),
        images: Vec::new(),
    }
}

/// （多模态）：主循环请求的 history turn → 请求消息转换（`build_messages`
/// 与 replay 重建共用，水合语义单点）。路径引用**每轮重读**：验真通过 →
/// base64 字节进 `LlmMessage.images`；文件已删/失效 → 占位文本行
/// `[图片已失效: <path>]` 追加进 content（诚实降级，不静默、不炸）。
pub(crate) fn turn_to_request_message(turn: &crate::types::ConversationTurn) -> LlmMessage {
    turn_to_request_message_in(turn, None)
}

/// 会话 home 感知变体（⑥ hydrate 回退查找，build_messages 生产路径专用）：
/// `fallback_home` = 自会话资产区 home，字面路径失效时同形相对文件兜底。
/// replay/摘要路径走单参形态（None）——重放不追认 fallback（审计面诚实
/// 边界：字面文件被清扫后的重建按占位降级，与既有「活体后删除」同類）。
pub(crate) fn turn_to_request_message_in(
    turn: &crate::types::ConversationTurn,
    fallback_home: Option<&std::path::Path>,
) -> LlmMessage {
    let mut msg = conversation_turn_to_llm_message(turn);
    if turn.image_refs.is_empty() {
        return msg;
    }
    let (images, placeholders) =
        crate::image_attach::hydrate_image_refs_in(&turn.image_refs, fallback_home);
    if !placeholders.is_empty() {
        msg.content.push('\n');
        msg.content.push_str(&placeholders.join("\n"));
    }
    msg.images = images;
    msg
}

/// （多模态）：vision=no 模型的 image_refs 确定性投影（纯函数，生产
/// build 与 replay 重建共用）。带引用的 turn 一律清空 `image_refs` 并把占位
/// 文本行追加进 content：
/// - 最新 user 轮（本轮要发的图）→ `[图片未发送: 当前模型 vision=no（不支持
///   图像输入），图片已忽略]`（拒绝注明，文本照常处理，与失败路径同构）；
/// - 其余（历史）轮 → `[图片已省略: 当前模型仅支持文本]`（模型中途切换不
///   砖会话）。
///
/// 同输入同输出（无时钟/无 IO）：历史前缀字节稳定保 prompt cache；占位写入
/// 的是**投影视图**——历史持久化的 image_refs 不动，切回 vision 模型图片
/// 原样回来。`last_user_idx` 用与 build 注入点判定完全相同的表达式。
/// `source` 选注记形态（[`vision_projection_notes`] 单一出口）。
pub(crate) fn project_turns_for_no_vision(
    turns: &mut [crate::types::ConversationTurn],
    last_user_idx: Option<usize>,
    source: nemesis_types::capability::VisionSource,
) {
    let (note_current, note_history) = vision_projection_notes(source);
    for (i, turn) in turns.iter_mut().enumerate() {
        if turn.image_refs.is_empty() {
            continue;
        }
        turn.image_refs.clear();
        let note = if Some(i) == last_user_idx {
            note_current
        } else {
            note_history
        };
        if turn.content.trim().is_empty() {
            turn.content.push_str(note);
        } else {
            turn.content.push('\n');
            turn.content.push_str(note);
        }
    }
}

/// （vision 闸 lane 感知）判否注记**单一出口**：按判定来源分叉文案——
/// 模型级判否说模型（历史形态逐字节不变，replay 字节一致回归锁），
/// 通道级判否（source=Lane，CLI 型接入 wire 载不了图）说通道。两点消费
/// （上方 turn 级投影 / loop_continuation 的 message 级投影）一律经此
/// 取文案，杜绝劈叉。返回（本轮注记, 历史轮注记）。
pub(crate) fn vision_projection_notes(
    source: nemesis_types::capability::VisionSource,
) -> (&'static str, &'static str) {
    match source {
        nemesis_types::capability::VisionSource::Lane => (
            "[图片未发送: 当前通道不支持图像传输，图片已忽略]",
            "[图片已省略: 当前通道仅支持文本]",
        ),
        _ => (
            "[图片未发送: 当前模型 vision=no（不支持图像输入），图片已忽略]",
            "[图片已省略: 当前模型仅支持文本]",
        ),
    }
}
