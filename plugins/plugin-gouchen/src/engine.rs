//! 扫描研判引擎——批次 B（本机扫描链）+ 批次 C（LLM 研判编排）。
//!
//! 编排模型（单写者纪律）：`start_scan` 同步预检（档案/根目录/规则/配置
//! fail-loud）→ spawn 自持 std::thread worker（walk 排序 read_dir → 白名单
//! 豁免 → 强信号/混淆候选立议题幂等 upsert → judge_drain）。drain 与
//! np_start 重入线程共享 judge_mutex——同 MD5 分组一次调用、组间串行，
//! 「并发合并不重复计费」在单线程 drain 内以 md5 分组兑现。
//!
//! 诚实语义四钉（验收 §七.6/§七.7/批次 C）：
//! - **estop 停车**：drain 逐组前置检查 estop → 2s 轮询停车（议题保持
//!   pending 不落 unknown）；宿主 -5 同语义——release 后重试同组；
//! - **预算熔断**：日程 token 保险丝（today ≥ budget>0）→ 该组候选计入
//!   judge_fused 保持待研判（后续组同判）；
//! - **模型未接线**：NotWired → 诚实停整个 drain（继续调只有徒劳）；
//! - **模型失败**：计数继续下一组，议题保持待研判；**解析失败**才落
//!   unknown + 原文留存（那是「研判已发生」的诚实记录）。
//!
//! walk 期间 estop 不停 walk（只读分析零 LLM 零外写——急停冻结的是研判
//! 消耗；研判停车语义见上）。断点续扫刻意不做（计划批次 B 注记）：中断
//! 即重扫——MD5 缓存使重扫低成本；装载 sweep 把残留 running 补记
//! interrupted（诚实不冒充完成）。
//!
//! 操作员最终动作保护：议题 status 只在 pending → analyzed 方向转移
//! （whitelisted 不被扫描研判推翻——加白议题的指纹已进白名单规则增量，
//! 正常路径根本不会产生候选）。

use parking_lot::Mutex;
use regex::Regex;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::host_services::HostServices;
use crate::http_client;
use crate::judge::{self, JudgeFail};
use crate::model::{
    AnalysisRecord, CAPTURE_CONTENT_BYTES_CAP, CacheEntry, Capture, CoreFields, Dataset,
    ENTRY_HEADERS_CAP, ENTRY_NOTE_CHARS_CAP, ENTRY_NOTES_CAP, Entry, EntryProbe, FLAG_ATTEMPTS_CAP,
    FLAG_CONTENT_CHARS_CAP, FingerprintHit, HTTP_BODY_PREVIEW_CHARS_CAP, Issue, JudgeMeta,
    LOCAL_TARGET_ID, NineFields, ProbeFamily, ProbePortTable, ProbeReport, ProbeRow,
    ReconCommandTable, ReconDiff, ReconMarkerTable, ReconSnapshot, SCHEMA_VERSION, ScanRun,
    SensitiveHit, SensitiveTable, SubmitChannel, Target, capture_kind, capture_source,
    capture_status, dataset_state, direction, entry_kind, entry_origin, entry_probe_status,
    event_type, face, flag_state, issue_status, marker_match_type, new_id, probe_status,
    sanitize_capture_name, scan_status, sensitive_kind, source_kind, target_status, verdict,
};
use crate::profile::{Profile, ProfileRegistry, is_excluded, profile_segment};
use crate::rules::{
    MergedRules, append_feedback_rule, feedback_rule, layer, merge, parse_rule_file, rule_sources,
};
use crate::store::{
    AnalysisStore, CacheStore, CaptureStore, ChannelStore, DatasetStore, EntryStore, EventsStore,
    FlagStore, IssueStore, ProbeStore, ReconStore, ScanStore, StorePaths, TargetStore,
    UpsertOutcome, UsageStore,
};
use crate::timeutil::now_ms;

// ---------------------------------------------------------------------------
// 引擎配置（插件自有 config.json 的 scan/judge 段；键缺席全默认）
// ---------------------------------------------------------------------------

/// 引擎配置（`<自有配置目录>/config.json` 的 scan/judge/engine 段；其余键
/// 忽略）。
#[derive(Debug, Clone, Deserialize, Default)]
pub struct EngineConfig {
    #[serde(default)]
    pub scan: ScanCfg,
    #[serde(default)]
    pub judge: JudgeCfg,
    /// 生命周期段（批次二——TTL 老化等引擎级键）。
    #[serde(default)]
    pub engine: EngineLifecycleCfg,
}

/// 引擎生命周期配置（config.json engine 段）。
#[derive(Debug, Clone, Deserialize)]
pub struct EngineLifecycleCfg {
    /// 数据 TTL 老化天数（议题/研判/扫描/缓存/事件按年龄回收；0 = 关）。
    #[serde(default = "default_ttl_days")]
    pub ttl_days: u64,
}

impl Default for EngineLifecycleCfg {
    fn default() -> Self {
        Self {
            ttl_days: default_ttl_days(),
        }
    }
}

fn default_ttl_days() -> u64 {
    14
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScanCfg {
    /// 扫描文件数帽（超帽诚实停 status=capped；0 = 不限）。
    #[serde(default = "default_max_files")]
    pub max_files: u64,
    /// 单文件字节帽（超帽跳过不读）。
    #[serde(default = "default_max_file_bytes")]
    pub max_file_bytes: u64,
    /// 扫描根白名单（归一化前缀；空 = 不限——P1 单操作员本机模式）。
    #[serde(default)]
    pub root_whitelist: Vec<String>,
}

impl Default for ScanCfg {
    fn default() -> Self {
        Self {
            max_files: default_max_files(),
            max_file_bytes: default_max_file_bytes(),
            root_whitelist: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct JudgeCfg {
    /// 单次研判 max_tokens。
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u64,
    /// 单次研判超时毫秒（0 = 宿主默认）。
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// 提示词内容截取字节帽。
    #[serde(default = "default_excerpt_bytes")]
    pub excerpt_bytes: u64,
    /// 证据片段字符帽。
    #[serde(default = "default_snippet_cap")]
    pub evidence_snippet_cap: usize,
    /// 日程 token 预算保险丝（0 = 不限）。
    #[serde(default)]
    pub daily_token_budget: u64,
}

impl Default for JudgeCfg {
    fn default() -> Self {
        Self {
            max_tokens: default_max_tokens(),
            timeout_ms: default_timeout_ms(),
            excerpt_bytes: default_excerpt_bytes(),
            evidence_snippet_cap: default_snippet_cap(),
            daily_token_budget: 0,
        }
    }
}

fn default_max_files() -> u64 {
    2000
}
fn default_max_file_bytes() -> u64 {
    1_048_576
}
fn default_max_tokens() -> u64 {
    1024
}
fn default_timeout_ms() -> u64 {
    120_000
}
fn default_excerpt_bytes() -> u64 {
    8192
}
fn default_snippet_cap() -> usize {
    120
}

impl EngineConfig {
    /// 从插件自有 config.json 全文解析（缺席键全默认；损坏 = honest Err
    /// ——np_init 已验对象形态，运行期再损坏属外因，loud 可修）。
    pub fn parse(raw: &str) -> Result<Self, String> {
        let v: serde_json::Value = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
            .map_err(|e| format!("引擎配置解析失败: {e}"))?;
        serde_json::from_value(v).map_err(|e| format!("引擎配置键非法: {e}"))
    }

    pub fn load(config_dir: &Path) -> Result<Self, String> {
        let path = config_dir.join("config.json");
        match std::fs::read_to_string(&path) {
            Ok(raw) => Self::parse(&raw),
            Err(_) if !path.exists() => Ok(Self::default()),
            Err(e) => Err(format!("引擎配置读取失败 {}: {e}", path.display())),
        }
    }
}

// ---------------------------------------------------------------------------
// 候选与运行句柄
// ---------------------------------------------------------------------------

/// 候选（drain 的输入单元；walk 产，md5 分组消费）。
#[derive(Debug, Clone)]
pub struct Candidate {
    pub issue_id: String,
    pub rel: String,
    pub md5: String,
    pub layer: String,
    pub rule_id: String,
    pub suggestion: String,
    pub evidence: Option<(u64, String)>,
    pub excerpt: String,
    pub excerpt_truncated: bool,
}

/// 运行中扫描句柄（cancel 旗标 + 实时统计镜像）。
pub struct RunningScan {
    pub run: ScanRun,
    pub cancel: Arc<AtomicBool>,
}

// ---------------------------------------------------------------------------
// 引擎本体
// ---------------------------------------------------------------------------

pub struct Engine {
    pub host: &'static HostServices,
    config_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    /// 急停旗标（与 PluginState.emergency 同一 Arc——np_emergency_stop 置位）。
    pub estop: Arc<AtomicBool>,
    issues: Arc<Mutex<IssueStore>>,
    scans: Arc<ScanStore>,
    analyses: Arc<AnalysisStore>,
    cache: Arc<Mutex<CacheStore>>,
    usage: Arc<Mutex<UsageStore>>,
    /// 目标注册表（批次二——数据集内隔离，随 attack 树生灭）。
    targets: Mutex<TargetStore>,
    /// 数据集状态（D5 赛后闸真相源）。
    dataset: Mutex<DatasetStore>,
    /// 关键事件文件（D2 外溢桥消费——append 内部自互斥）。
    events: EventsStore,
    /// 当前目标上下文（首页选定——会话级内存态，重启回本机）。
    current_target: Mutex<String>,
    /// 最近一次 TTL 老化投影（status 消费）。
    last_sweep: Mutex<Option<serde_json::Value>>,
    /// 装载期诚实注记（缓存/账本重建、重入研判结果等——status 投影）。
    startup_notes: Arc<Mutex<Vec<String>>>,
    running: Arc<Mutex<Option<RunningScan>>>,
    /// drain 互斥（scan worker vs 重入线程）。
    judge_mutex: Arc<Mutex<()>>,
    /// 一次一扫描互斥闸。
    scanning: Arc<AtomicBool>,
    /// np_start 重入幂等。
    start_guard: OnceLock<()>,
    /// 宿主 LLM 调用计数（观测面）。
    pub llm_calls: AtomicU64,
}

impl Engine {
    pub fn new(
        host: &'static HostServices,
        config_dir: Option<PathBuf>,
        data_dir: Option<PathBuf>,
        estop: Arc<AtomicBool>,
    ) -> Arc<Self> {
        let mut notes = Vec::new();
        let (issues, cache, usage, scans, analyses, targets, dataset, events) = match &data_dir {
            Some(d) => {
                let p = StorePaths::new(d);
                if let Err(e) = p.ensure() {
                    notes.push(e);
                }
                let (c, cn) = CacheStore::load(&p.cache_file());
                notes.extend(cn);
                let (u, un) = UsageStore::load(&p.usage_file());
                notes.extend(un);
                let (t, tn) = TargetStore::load(&p.targets_file());
                notes.extend(tn);
                let (ds, dn) = DatasetStore::load(&p.dataset_file());
                notes.extend(dn);
                let ev = EventsStore::load(p.events_file(), p.events_rotated_file());
                let issues = IssueStore::load(&p.issues_dir());
                notes.extend(issue_load_notes(&issues));
                (
                    issues,
                    c,
                    u,
                    ScanStore::new(&p.scans_dir()),
                    AnalysisStore::new(&p.analysis_dir()),
                    t,
                    ds,
                    ev,
                )
            }
            None => {
                // 未接线：空库构造（动作面诚实报错），不炸 np_init。
                (
                    IssueStore::load(Path::new("__unwired_issues__")),
                    CacheStore::load(Path::new("__unwired_cache__")).0,
                    UsageStore::load(Path::new("__unwired_usage__")).0,
                    ScanStore::new(Path::new("__unwired_scans__")),
                    AnalysisStore::new(Path::new("__unwired_analysis__")),
                    TargetStore::load(Path::new("__unwired_targets__")).0,
                    DatasetStore::load(Path::new("__unwired_dataset__")).0,
                    EventsStore::load(
                        PathBuf::from("__unwired_events__.jsonl"),
                        PathBuf::from("__unwired_events__.1.jsonl"),
                    ),
                )
            }
        };
        Arc::new(Self {
            host,
            config_dir,
            data_dir,
            estop,
            issues: Arc::new(Mutex::new(issues)),
            scans: Arc::new(scans),
            analyses: Arc::new(analyses),
            cache: Arc::new(Mutex::new(cache)),
            usage: Arc::new(Mutex::new(usage)),
            targets: Mutex::new(targets),
            dataset: Mutex::new(dataset),
            events,
            current_target: Mutex::new(LOCAL_TARGET_ID.to_string()),
            last_sweep: Mutex::new(None),
            startup_notes: Arc::new(Mutex::new(notes)),
            running: Arc::new(Mutex::new(None)),
            judge_mutex: Arc::new(Mutex::new(())),
            scanning: Arc::new(AtomicBool::new(false)),
            start_guard: OnceLock::new(),
            llm_calls: AtomicU64::new(0),
        })
    }

    fn require_data_dir(&self) -> Result<StorePaths, String> {
        self.data_dir
            .as_ref()
            .map(|d| StorePaths::new(d.as_path()))
            .ok_or_else(|| {
                "插件数据目录未接线（宿主 get_plugin_data_dir 缺席）——引擎不可用".to_string()
            })
    }

    fn require_config_dir(&self) -> Result<&Path, String> {
        self.config_dir
            .as_deref()
            .ok_or_else(|| "插件配置目录未接线——引擎不可用".to_string())
    }

    // -----------------------------------------------------------------------
    // 规则与提示词装载
    // -----------------------------------------------------------------------

    /// 四源规则合并（缺席源跳过；存在但损坏 fail-loud）。
    pub fn load_rules(&self, profile_id: &str, f: &str, dir: &str) -> Result<MergedRules, String> {
        let cfg = self.require_config_dir()?;
        let mut files = Vec::new();
        for p in rule_sources(cfg, profile_id, f, dir) {
            if !p.exists() {
                continue;
            }
            let raw = std::fs::read_to_string(&p)
                .map_err(|e| format!("规则文件读取失败 {}: {e}", p.display()))?;
            let name = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("?")
                .to_string();
            let parsed = parse_rule_file(&raw, &name)?;
            files.push((name, parsed));
        }
        merge(&files)
    }

    /// 方向提示词数据文件（`prompts/<direction>.md`；缺席 = None——调用方
    /// 注记后仍可研判，任务段与输出格式段自带底线语境）。
    pub fn load_direction_prompt(&self, dir: &str) -> Result<Option<String>, String> {
        let cfg = self.require_config_dir()?;
        let p = cfg.join("prompts").join(format!("{dir}.md"));
        if !p.exists() {
            return Ok(None);
        }
        std::fs::read_to_string(&p)
            .map(Some)
            .map_err(|e| format!("提示词读取失败 {}: {e}", p.display()))
    }

    // -----------------------------------------------------------------------
    // scan_start / cancel / np_start 重入
    // -----------------------------------------------------------------------

    /// 发起扫描（同步预检 → spawn worker）。返回 scan_id。
    pub fn start_scan(self: &Arc<Self>, profile_id: Option<&str>) -> Result<String, String> {
        self.require_data_dir()?;
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再发起扫描".to_string());
        }
        if self.scanning.swap(true, Ordering::SeqCst) {
            return Err(
                "引擎忙（已有扫描进行中或数据集手术中——同引擎互斥）——先 scan_cancel 或稍后重试"
                    .to_string(),
            );
        }
        // 赛后闸（调度类动作——归档/边界已过诚实拒）。
        if let Err(e) = self.ensure_match_live() {
            self.scanning.store(false, Ordering::SeqCst);
            return Err(e);
        }
        // 文件级扫描硬闸：只认本机目标（远端目标侦察批次三接线）。
        let target_id = self.current_target.lock().clone();
        if target_id != LOCAL_TARGET_ID {
            self.scanning.store(false, Ordering::SeqCst);
            return Err(format!(
                "文件级扫描只支持本机目标（当前目标 {target_id} 非本机——远端目标走侦察面，批次三接线）"
            ));
        }
        // TTL 老化 sweep（best-effort——失败注记不阻扫描）。
        if let Err(e) = self.sweep_ttl() {
            self.startup_notes
                .lock()
                .push(format!("扫描前 TTL 老化失败（留册下轮重试）: {e}"));
        }
        // 预检（失败要还闸）。
        let (run, profile, rules, prompt_text, config) =
            match self.prepare_scan(profile_id, &target_id) {
                Ok(x) => x,
                Err(e) => {
                    self.scanning.store(false, Ordering::SeqCst);
                    return Err(e);
                }
            };
        let scan_id = run.scan_id.clone();
        let cancel = Arc::new(AtomicBool::new(false));
        if let Err(e) = self.scans.save(&run) {
            // 失败要还闸（否则闸位永漏——此后每次扫描都被判「引擎忙」）。
            self.scanning.store(false, Ordering::SeqCst);
            return Err(e);
        }
        *self.running.lock() = Some(RunningScan {
            run: run.clone(),
            cancel: cancel.clone(),
        });
        let engine = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name(format!("gouchen-scan-{scan_id}"))
            .spawn(move || {
                engine.scan_worker(run, profile, rules, prompt_text, config, cancel);
            });
        if let Err(e) = spawned {
            self.scanning.store(false, Ordering::SeqCst);
            *self.running.lock() = None;
            return Err(format!("扫描线程启动失败: {e}"));
        }
        Ok(scan_id)
    }

    /// 扫描预检：配置/档案/根目录/白名单/规则合并。target_id = 发起时的
    /// 当前目标（start_scan 已闸成本机——远端目标扫描硬闸拒绝）。返回
    /// worker 全套输入。
    fn prepare_scan(
        &self,
        profile_id: Option<&str>,
        target_id: &str,
    ) -> Result<(ScanRun, Profile, MergedRules, String, EngineConfig), String> {
        let cfg_dir = self.require_config_dir()?;
        let config = EngineConfig::load(cfg_dir)?;
        let profile = ProfileRegistry::new(cfg_dir).resolve(profile_id)?;
        let root_norm = resolve_scan_root(&profile, &config)?;
        let rules = self.load_rules(&profile.profile_id, face::ATTACK, direction::WEB)?;
        let prompt_text = self
            .load_direction_prompt(direction::WEB)?
            .unwrap_or_default();
        let mut run = ScanRun::new(&profile.profile_id, &root_norm);
        run.target_id = target_id.to_string();
        if rules.compiled.is_empty() {
            run.notes
                .push("规则集为空（四源全部缺席）——本轮将零候选".to_string());
        }
        if prompt_text.is_empty() {
            run.notes
                .push("方向提示词缺席（prompts/web.md）——研判走底线语境".to_string());
        }
        Ok((run, profile, rules, prompt_text, config))
    }

    /// worker 全程（线程入口）：walk → drain → 收尾。
    fn scan_worker(
        self: &Arc<Self>,
        mut run: ScanRun,
        profile: Profile,
        rules: MergedRules,
        prompt_text: String,
        config: EngineConfig,
        cancel: Arc<AtomicBool>,
    ) {
        let candidates = self.walk(&mut run, &profile, &rules, &config, &cancel);
        self.mirror_running(&run);
        self.judge_drain(
            &mut run,
            &profile,
            &rules,
            &prompt_text,
            &config,
            candidates,
            &cancel,
        );
        let final_status = if cancel.load(Ordering::SeqCst) {
            scan_status::CANCELLED
        } else if run.status == scan_status::CAPPED {
            scan_status::CAPPED
        } else {
            scan_status::COMPLETED
        };
        run.status = final_status.to_string();
        run.finished_ms = Some(now_ms());
        let _ = self.scans.save(&run);
        // 收尾序不变量：**终态对观察者可见 ⇔ 扫描闸已还**。scan_status 恒先看
        // running 槽（镜像态恒 running）——清槽与还闸必须在同一把 running 锁
        // 内完成。清槽先于还闸、且锁不覆盖到还闸的话，轮询方看到 completed
        // 后紧接的 scan_start / dataset_init 会撞上「引擎忙」的假拒绝。
        {
            let mut slot = self.running.lock();
            // 仅当仍是本扫描才清（防后来者误清）。
            if slot.as_ref().map(|r| r.run.scan_id.as_str()) == Some(run.scan_id.as_str()) {
                *slot = None;
            }
            self.scanning.store(false, Ordering::SeqCst);
        }
    }

    /// running 镜像刷新（status 轮询的实时统计来源）。
    fn mirror_running(&self, run: &ScanRun) {
        let mut slot = self.running.lock();
        if let Some(rs) = slot.as_mut()
            && rs.run.scan_id == run.scan_id
        {
            rs.run.stats = run.stats.clone();
            rs.run.notes = run.notes.clone();
        }
    }

    /// 目录行走：BFS 显式排序（read_dir 结果排序——跨平台顺序确定）、不跟
    /// 符号链接、排除前缀、文件数帽、单文件帽。命中候选立议题（幂等 upsert）
    /// 并收集进候选表（保持访问序）。
    fn walk(
        &self,
        run: &mut ScanRun,
        profile: &Profile,
        rules: &MergedRules,
        config: &EngineConfig,
        cancel: &AtomicBool,
    ) -> Vec<Candidate> {
        let mut candidates = Vec::new();
        let mut queue: VecDeque<PathBuf> = VecDeque::new();
        queue.push_back(PathBuf::from(&run.root));
        let mut noted_symlink = false;
        while let Some(dir) = queue.pop_front() {
            if cancel.load(Ordering::SeqCst) {
                run.notes.push("取消旗标命中——行走终止".to_string());
                return candidates;
            }
            let Ok(rd) = std::fs::read_dir(&dir) else {
                run.notes.push(format!(
                    "目录不可读（跳过）: {}",
                    crate::model::norm_rel(&dir)
                ));
                continue;
            };
            let mut entries: Vec<std::fs::DirEntry> = rd.filter_map(|e| e.ok()).collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let Ok(ft) = entry.file_type() else { continue };
                let path = entry.path();
                if ft.is_symlink() {
                    if !noted_symlink {
                        run.notes.push("含符号链接——不跟（安全纪律）".to_string());
                        noted_symlink = true;
                    }
                    continue;
                }
                if ft.is_dir() {
                    queue.push_back(path);
                    continue;
                }
                // 文件数帽（0 = 不限）。
                if config.scan.max_files > 0 && run.stats.files_seen >= config.scan.max_files {
                    run.status = scan_status::CAPPED.to_string();
                    run.notes.push(format!(
                        "文件数帽触顶（{}）——诚实停；重扫走 MD5 缓存低成本",
                        config.scan.max_files
                    ));
                    return candidates;
                }
                run.stats.files_seen += 1;
                let rel_full = match path.strip_prefix(&run.root) {
                    Ok(p) => crate::model::norm_rel(p),
                    Err(_) => continue,
                };
                if is_excluded(&rel_full, &profile.exclude_prefixes) {
                    run.stats.excluded += 1;
                    continue;
                }
                // 单文件帽。
                let size = entry.metadata().map(|m| m.len()).unwrap_or(u64::MAX);
                if size > config.scan.max_file_bytes {
                    run.stats.skipped_too_big += 1;
                    continue;
                }
                let bytes = match std::fs::read(&path) {
                    Ok(b) => b,
                    Err(_) => {
                        run.notes.push(format!("文件不可读（跳过）: {rel_full}"));
                        continue;
                    }
                };
                run.stats.files_scanned += 1;
                let md5 = crate::model::md5_hex(&bytes);
                let content = String::from_utf8_lossy(&bytes).into_owned();
                // 白名单豁免（命中即不立议题）。
                if rules.whitelist_hit(&rel_full, &md5, &content) {
                    run.stats.whitelist_hits += 1;
                    continue;
                }
                let (layer_hit, rule) = if let Some(r) = rules.strong_hit(&rel_full, &md5, &content)
                {
                    (layer::STRONG, r)
                } else if let Some(r) = rules.obfuscation_hit(&rel_full, &md5, &content) {
                    (layer::OBFUSCATION, r)
                } else {
                    continue;
                };
                // 证据采集（content 型规则；md5/path 型无行级证据）。
                let evidence = rule.first_hit_evidence(&content, config.judge.evidence_snippet_cap);
                let (excerpt, excerpt_truncated) =
                    make_excerpt(&content, config.judge.excerpt_bytes as usize);
                // 幂等立议题（归属 = 发起时当前目标）。
                let outcome = {
                    let mut store = self.issues.lock();
                    store.upsert(
                        &run.target_id,
                        &rel_full,
                        &rule.rule.id,
                        layer_hit,
                        &md5,
                        &run.scan_id,
                    )
                };
                let (issue_id, is_new) = match outcome {
                    Ok(UpsertOutcome::Created(id)) => (id, true),
                    Ok(UpsertOutcome::Updated { issue_id, .. }) => {
                        run.stats.issues_updated += 1;
                        (issue_id, false)
                    }
                    Err(e) => {
                        run.notes.push(format!("议题落盘失败 {rel_full}: {e}"));
                        continue;
                    }
                };
                if is_new {
                    run.stats.issues_new += 1;
                }
                candidates.push(Candidate {
                    issue_id,
                    rel: rel_full,
                    md5,
                    layer: layer_hit.to_string(),
                    rule_id: rule.rule.id.clone(),
                    suggestion: rule.rule.suggestion.clone().unwrap_or_default(),
                    evidence,
                    excerpt,
                    excerpt_truncated,
                });
                // 里程碑落盘（中断后 running 残留诚实补记，统计镜像尽力而为）。
                if run.stats.files_seen.is_multiple_of(200) {
                    self.mirror_running(run);
                    let _ = self.scans.save(run);
                }
            }
        }
        candidates
    }

    // -----------------------------------------------------------------------
    // judge_drain（研判编排核心——scan worker 与重入线程共用）
    // -----------------------------------------------------------------------

    /// 研判 drain：候选按 md5 分组（组内一次调用共享结论——不重复计费），
    /// 逐组 [estop 停车 → 预算熔断 → 缓存查 → 强信号直出 / LLM]。
    /// 结束时按「总候选 − 已结论」诚实计算 judge_pending。
    /// 参数面是流水线各阶段的输入集（run/profile/rules/prompt/config/
    /// candidates/cancel 各归各阶段）——收进 context struct 是批次二重构
    /// 选项，P1 保持阶段签名直读。
    ///
    /// 互斥边界：本函数 =「取研判互斥锁 + 调本体」。**持锁方要覆盖锁外的
    /// 写盘副作用时调 `judge_drain_locked`**（issue_rejudge：缓存失效也在
    /// 锁内）——parking_lot 锁不可重入，持锁后再进本函数会自锁。
    #[allow(clippy::too_many_arguments)]
    fn judge_drain(
        &self,
        run: &mut ScanRun,
        profile: &Profile,
        rules: &MergedRules,
        prompt_text: &str,
        config: &EngineConfig,
        candidates: Vec<Candidate>,
        cancel: &AtomicBool,
    ) {
        let _guard = self.judge_mutex.lock();
        self.judge_drain_locked(run, profile, rules, prompt_text, config, candidates, cancel);
    }

    /// drain 本体（调用方必须已持 `judge_mutex`）。
    #[allow(clippy::too_many_arguments)]
    fn judge_drain_locked(
        &self,
        run: &mut ScanRun,
        profile: &Profile,
        rules: &MergedRules,
        prompt_text: &str,
        config: &EngineConfig,
        candidates: Vec<Candidate>,
        cancel: &AtomicBool,
    ) {
        // 在册复核（数据集手术 / TTL 老化两道防线）：np_start 重入线程的候选
        // 在 judge_mutex **之外**组装、TTL sweep 不取研判锁——组装早于手术、
        // 进段晚于手术的 drain 手里是旧数据集的候选，不拦则结论缓存/用量
        // 记账写进新树。不在册候选整条剔除（pending 终值按剔除后计）。
        let candidates: Vec<Candidate> = {
            let store = self.issues.lock();
            candidates
                .into_iter()
                .filter(|c| store.get(&c.issue_id).is_some())
                .collect()
        };
        let total = candidates.len() as u64;
        let fp = &rules.fingerprint;
        let pseg = profile_segment(profile);
        let vocab = rules.vocab.clone();
        // md5 分组（保持首现序；order 是工作队列——estop 重试会追加尾部）。
        let mut groups: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
        let mut order: VecDeque<String> = VecDeque::new();
        for c in candidates {
            if !groups.contains_key(&c.md5) {
                order.push_back(c.md5.clone());
            }
            groups.entry(c.md5.clone()).or_default().push(c);
        }
        while let Some(md5) = order.pop_front() {
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            let Some(group) = groups.remove(&md5) else {
                continue;
            };
            // estop 停车（2s 轮询；取消可破）。停车计数按事件计（一次停车 +组员数），
            // 首次进停车态即刷 running 镜像（status 轮询实时可见）。
            let mut parked = false;
            while self.estop.load(Ordering::SeqCst) {
                if !parked {
                    parked = true;
                    run.stats.judge_estopped += group.len() as u64;
                    run.notes
                        .push("急停期间研判停车——release 后续跑".to_string());
                    self.mirror_running(run);
                }
                if cancel.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            }
            if parked {
                run.notes.push("急停 release——研判续跑".to_string());
            }
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            // 预算熔断（日程 token 保险丝；0 = 不限）。
            if config.judge.daily_token_budget > 0 {
                let today = self.usage.lock().today_total();
                if today >= config.judge.daily_token_budget {
                    run.stats.judge_fused += group.len() as u64;
                    run.notes.push(format!(
                        "日程 token 预算熔断（今日 {today} ≥ 预算 {}）——剩余候选保持待研判",
                        config.judge.daily_token_budget
                    ));
                    continue;
                }
            }
            // 分层：强信号组机械直出（零 LLM）；混淆组走缓存/LLM。
            let (strongs, obfuscations): (Vec<&Candidate>, Vec<&Candidate>) =
                group.iter().partition(|c| c.layer == layer::STRONG);
            for c in &strongs {
                self.apply_strong_direct(run, c, fp);
            }
            if obfuscations.is_empty() {
                continue;
            }
            // 缓存查（组内所有混淆议题共享内容级结论）。
            let cached = {
                let cache = self.cache.lock();
                cache.get(&md5, fp).cloned()
            };
            if let Some(entry) = cached {
                run.stats.cache_hits += obfuscations.len() as u64;
                for c in &obfuscations {
                    let meta = JudgeMeta {
                        source: source_kind::CACHE.to_string(),
                        model: entry.meta.model.clone(),
                        elapsed_ms: entry.meta.elapsed_ms,
                        cache_hit: true,
                        input_tokens: 0,
                        output_tokens: 0,
                        rules_fp: fp.to_string(),
                        at_ms: now_ms(),
                        raw: None,
                    };
                    self.apply_conclusion(run, c, entry.core.clone(), meta);
                }
                self.mirror_running(run);
                continue;
            }
            // LLM 研判（组内首个候选组装提示词——同 md5 同内容）。
            let first = obfuscations[0];
            let req = serde_json::json!({
                "lane": "judge",
                "messages": [{
                    "role": "user",
                    "content": judge::build_prompt(
                        prompt_text,
                        &pseg,
                        &vocab,
                        &first.rel,
                        &format!("规则 {}（{}层）", first.rule_id, first.layer),
                        &prompt_excerpt(&first.excerpt, first.excerpt_truncated),
                        &self.render_target_context(),
                    )
                }],
                "max_tokens": config.judge.max_tokens,
                "timeout_ms": config.judge.timeout_ms,
            })
            .to_string();
            self.llm_calls.fetch_add(1, Ordering::SeqCst);
            let started = std::time::Instant::now();
            match judge::host_llm_complete(self.host, "gouchen", &req) {
                Ok(reply) => {
                    // 用量记账（写透——熔断决策依赖账面即时性）。
                    if let Err(e) = self
                        .usage
                        .lock()
                        .add(reply.input_tokens, reply.output_tokens)
                    {
                        run.notes.push(format!("用量记账失败: {e}"));
                    }
                    let (fields, parse_failed) = judge::parse_conclusion(
                        &reply.content,
                        &first.issue_id,
                        &first.rel,
                        &vocab,
                        if first.suggestion.is_empty() {
                            vocab.first().map(String::as_str).unwrap_or("ignore")
                        } else {
                            &first.suggestion
                        },
                        config.judge.evidence_snippet_cap,
                    );
                    let meta = JudgeMeta {
                        source: source_kind::LLM.to_string(),
                        model: reply.model.clone(),
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        cache_hit: false,
                        input_tokens: reply.input_tokens,
                        output_tokens: reply.output_tokens,
                        rules_fp: fp.to_string(),
                        at_ms: now_ms(),
                        raw: if parse_failed {
                            Some(reply.content.clone())
                        } else {
                            None
                        },
                    };
                    // 缓存条目（内容级——core 是共享产物；meta 存生成调用侧账）。
                    let entry = CacheEntry {
                        rules_fp: fp.to_string(),
                        core: fields.core.clone(),
                        meta: meta.clone(),
                    };
                    if let Err(e) = self.cache.lock().put(&md5, entry) {
                        run.notes.push(format!("缓存写盘失败: {e}"));
                    }
                    run.stats.judged += obfuscations.len() as u64;
                    for c in &obfuscations {
                        let mut core = fields.core.clone();
                        // location 前缀改写：模型看到的是首题路径——同组其余
                        // 议题把自己的路径替换进去（保留 ":行号" 尾段）。
                        if core.location.starts_with(&first.rel) {
                            core.location =
                                format!("{}{}", c.rel, &core.location[first.rel.len()..]);
                        }
                        self.apply_conclusion(run, c, core, meta.clone());
                    }
                    self.mirror_running(run);
                }
                Err(JudgeFail::Estop) => {
                    // 宿主侧急停闸拒绝（-5）——停车等 release，然后重试同组。
                    run.stats.judge_estopped += group.len() as u64;
                    run.notes
                        .push("宿主急停闸拒绝研判（-5）——停车等待 release".to_string());
                    while self.estop.load(Ordering::SeqCst) && !cancel.load(Ordering::SeqCst) {
                        std::thread::sleep(std::time::Duration::from_secs(2));
                    }
                    if !cancel.load(Ordering::SeqCst) {
                        order.push_back(md5); // 回队重试
                    }
                }
                Err(JudgeFail::ModelFailed(detail)) => {
                    run.stats.judge_failed += group.len() as u64;
                    run.notes.push(format!(
                        "模型调用失败（{} 个候选保持待研判）: {detail}",
                        group.len()
                    ));
                    self.mirror_running(run);
                }
                Err(JudgeFail::NotWired) => {
                    // NotWired 即刻 break——整个 drain 只会触发一次，无旗标必要。
                    run.notes
                        .push("宿主 llm_complete 未接线——研判诚实停（候选保持待研判）".to_string());
                    break; // 继续调只有徒劳
                }
                Err(JudgeFail::Invalid(detail)) => {
                    run.stats.judge_failed += group.len() as u64;
                    run.notes
                        .push(format!("研判请求被拒（组装缺陷）: {detail}"));
                    self.mirror_running(run);
                }
            }
        }
        // 诚实 pending 终值：总候选 − 已结论（直出/LLM/缓存三种结论形态）。
        let concluded = run.stats.direct_rule + run.stats.judged + run.stats.cache_hits;
        run.stats.judge_pending = total.saturating_sub(concluded);
        self.mirror_running(run);
    }

    /// 强信号直出落盘（机械结论 + 议题状态转移 analyzed）。
    fn apply_strong_direct(&self, run: &mut ScanRun, c: &Candidate, fp: &str) {
        let (fields, meta) = judge::strong_direct(
            &c.issue_id,
            &c.rel,
            &c.rule_id,
            c.evidence.clone(),
            if c.suggestion.is_empty() {
                "ignore"
            } else {
                &c.suggestion
            },
            fp,
            now_ms(),
        );
        self.apply_conclusion(run, c, fields.core, meta);
        run.stats.direct_rule += 1;
    }

    /// 结论落盘：analysis 追加 + 议题状态转移（仅 pending → analyzed——
    /// 操作员的 whitelisted 终态不被扫描研判推翻）。**新近确认恶意**时发
    /// judge.confirmed 关键事件（见 `previously_confirmed`——重扫直出/
    /// 缓存复用/同判重研判不重发，重扫噪音闸）。
    fn apply_conclusion(
        &self,
        run: &mut ScanRun,
        c: &Candidate,
        core: CoreFields,
        meta: JudgeMeta,
    ) {
        let issue = {
            let store = self.issues.lock();
            match store.get(&c.issue_id) {
                Some(i) => i.clone(),
                None => {
                    run.notes
                        .push(format!("议题 {} 缺失（内存不一致）", c.issue_id));
                    return;
                }
            }
        };
        // 事件锚（须在 analysis 追加**之前**算——追加后本条即成「最近
        // 结论」；core/meta 随后进构造，先取走来源）：本次 malicious 且
        // 此前最近一次在史结论不是 malicious。覆盖首次结论 / 重研判翻判 /
        // 漏报改判三条路径。
        let newly_confirmed =
            core.verdict == verdict::MALICIOUS && !self.previously_confirmed(&c.issue_id);
        let event_source = meta.source.clone();
        let rec = AnalysisRecord {
            fields: NineFields {
                issue_id: c.issue_id.clone(),
                core,
            },
            meta,
        };
        if let Err(e) = self.analyses.append(&issue, rec) {
            run.notes.push(format!("研判落盘失败 {}: {e}", c.issue_id));
            return;
        }
        if newly_confirmed {
            // D2 关键事件外溢（best-effort——写盘失败注记不炸主流程；
            // 台账/工具结果才是权威面，事件面只做实时通知）。
            self.key_event(
                crate::model::event_type::JUDGE_CONFIRMED,
                Some(&issue.target_id),
                serde_json::json!({
                    "issue_id": c.issue_id,
                    "path": c.rel,
                    "rule_id": c.rule_id,
                    "verdict": verdict::MALICIOUS,
                    "source": event_source,
                }),
            );
        }
        if issue.status == issue_status::PENDING {
            let mut issue = issue;
            issue.status = issue_status::ANALYZED.to_string();
            issue.updated_ms = now_ms();
            let mut store = self.issues.lock();
            // 在册复核：结论落盘与状态回写之间议题可能已出册（TTL sweep）
            // 或数据集已换代——replace 是插入语义，不复核会把已出册议题
            // 回写成幽灵（结论留史，状态不回写）。
            if store.get(&c.issue_id).is_some() {
                if let Err(e) = store.replace(issue) {
                    run.notes
                        .push(format!("议题状态写盘失败 {}: {e}", c.issue_id));
                }
            } else {
                run.notes.push(format!(
                    "议题 {} 研判期间已出册——结论留史，状态不回写",
                    c.issue_id
                ));
            }
        }
    }

    /// 议题最近一次在史结论是否已是 malicious（judge.confirmed 去重锚——
    /// 与议题状态无关：漏报改判作用于已 analyzed 议题，重研判翻判作用于
    /// 已结论议题）。研判史缺席/不可读 = false（宁可多通知一次，不漏报）。
    fn previously_confirmed(&self, issue_id: &str) -> bool {
        self.analyses
            .latest(issue_id)
            .ok()
            .flatten()
            .is_some_and(|r| r.fields.core.verdict == verdict::MALICIOUS)
    }

    // -----------------------------------------------------------------------
    // np_start 重入（装载 sweep + 待研判续跑）
    // -----------------------------------------------------------------------

    /// np_start 钩子（幂等）：运行记录 sweep 补记中断 + pending 议题重入
    /// 研判（重启重入语义——批次 C）。spawn 后台线程，立即返回。
    pub fn on_start(self: &Arc<Self>) {
        if self.start_guard.set(()).is_err() {
            return; // 已跑过
        }
        let engine = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("gouchen-start-requeue".to_string())
            .spawn(move || {
                engine.requeue_worker();
            });
        if let Err(e) = spawned {
            self.startup_notes
                .lock()
                .push(format!("重入线程启动失败: {e}"));
        }
    }

    fn requeue_worker(self: &Arc<Self>) {
        // 0) TTL 老化 sweep（np_start 锚点之一——best-effort 失败注记继续）。
        if let Err(e) = self.sweep_ttl() {
            self.startup_notes
                .lock()
                .push(format!("启动 TTL 老化失败（留册下轮重试）: {e}"));
        }
        // 1) 运行记录 sweep（残留 running → interrupted）。
        match self.scans.sweep_interrupted() {
            Ok(n) if n > 0 => self
                .startup_notes
                .lock()
                .push(format!("装载 sweep：补记 {n} 条中断扫描")),
            Ok(_) => {}
            Err(e) => self
                .startup_notes
                .lock()
                .push(format!("装载 sweep 失败: {e}")),
        }
        // 2) 待研判议题重入（赛后不重入——调度自动停：议题保持待研判，
        //    读面照常；重新开赛后的下次启动续跑）。
        if let Err(e) = self.ensure_match_live() {
            self.startup_notes
                .lock()
                .push(format!("重入研判不启动（{e}）——待研判议题保持原状"));
            return;
        }
        let pending: Vec<Issue> = {
            let store = self.issues.lock();
            store
                .all()
                .into_iter()
                .filter(|i| i.status == issue_status::PENDING)
                .cloned()
                .collect()
        };
        if pending.is_empty() {
            return;
        }
        // 装配研判语境：档案/规则/提示词从最近扫描记录解析（judge_context
        // 抽取——issue_rejudge 臂同源复用）。
        let (profile, rules, prompt, config, root) = match self.judge_context() {
            Ok(x) => x,
            Err(e) => {
                self.startup_notes
                    .lock()
                    .push(format!("重入研判装配失败（议题保持待研判）: {e}"));
                return;
            }
        };
        let estop = Arc::clone(&self.estop);
        let mut candidates = Vec::new();
        let mut skipped = 0u64;
        for issue in pending {
            if estop.load(Ordering::SeqCst) {
                // 急停中不重入——保持待研判（release 后由下次扫描或
                // issue_rejudge 承载续跑；此处诚实注记）。
                skipped += 1;
                continue;
            }
            let abs = issue_abs_path(&root, &issue.path);
            let Ok(bytes) = std::fs::read(&abs) else {
                skipped += 1;
                continue;
            };
            let md5 = crate::model::md5_hex(&bytes);
            if md5 != issue.content_md5 {
                skipped += 1; // 内容已变——下轮扫描会以新指纹重立议题
                continue;
            }
            let content = String::from_utf8_lossy(&bytes).into_owned();
            candidates.push(candidate_from_issue(&issue, &rules, &config, &content, md5));
        }
        if skipped > 0 {
            self.startup_notes.lock().push(format!(
                "重入研判跳过 {skipped} 个不可读/内容已变/急停中的议题（保持待研判）"
            ));
        }
        if candidates.is_empty() {
            return;
        }
        // 借一条内存态运行记录承载统计（scan_id="requeue"——不落盘不入 running 闸）。
        let mut run = ScanRun::new(&profile.profile_id, &root);
        run.scan_id = "requeue".to_string();
        run.status = scan_status::RUNNING.to_string();
        let cancel = Arc::new(AtomicBool::new(false));
        self.judge_drain(
            &mut run, &profile, &rules, &prompt, &config, candidates, &cancel,
        );
        {
            let mut notes = self.startup_notes.lock();
            for n in &run.notes {
                notes.push(format!("重入研判: {n}"));
            }
            notes.push(format!(
                "重入研判完成: 直出 {} / LLM {} / 缓存 {} / 失败 {} / 待研判 {}",
                run.stats.direct_rule,
                run.stats.judged,
                run.stats.cache_hits,
                run.stats.judge_failed,
                run.stats.judge_pending
            ));
        }
    }

    // -----------------------------------------------------------------------
    // 数据集与目标上下文（批次二——赛后闸 / 目标生命周期 / TTL 老化 / 事件面）
    // -----------------------------------------------------------------------

    /// D2 关键事件单点漏斗（best-effort：写盘失败注记不炸主流程——台账/
    /// 工具结果才是权威面，事件文件只做实时通知；未接线不产生假路径写）。
    fn key_event(&self, type_: &str, target_id: Option<&str>, payload: serde_json::Value) {
        if self.data_dir.is_none() {
            return;
        }
        if let Err(e) = self.events.append(type_, target_id, payload) {
            self.startup_notes
                .lock()
                .push(format!("关键事件写盘失败（{type_}）: {e}"));
        }
    }

    /// 赛后边界闸（调度类动作——「机器替操作员干活」的变更）：state=archived
    /// 或 now > match_end_ms 诚实拒。罩 scan_start / issue_rejudge（烧 token
    /// 的研判调度）/ target_add·disable·enable·remove（目标面变更）。
    ///
    /// **不罩**：读面（status/list/get/target_list/dataset_status）；
    /// `issue_feedback`（操作员手工标注——赛后复盘标误报是设计内场景：
    /// 零调度零 token，规则增量进配置目录随下一场生效）；`target_select`
    /// （读面上下文）；`scan_cancel`（停车与边界同向）；dataset_init/
    /// archive/clear（数据集管理动作本身，是离开赛后态的唯一门——锁死的
    /// 管理面 = 永久死锁，语义不可行；归档/清场按定义就是赛后动作）。
    fn ensure_match_live(&self) -> Result<(), String> {
        let d = self.dataset.lock().get().clone();
        if d.state == dataset_state::ARCHIVED {
            return Err("赛后——数据集已归档（调度自动停；重新开赛走 dataset_init）".to_string());
        }
        if let Some(end) = d.match_end_ms
            && now_ms() > end
        {
            return Err(format!(
                "赛后——比赛结束边界已过（match_end_ms={end}）——调度自动停（重新开赛走 dataset_init）"
            ));
        }
        Ok(())
    }

    /// 数据集手术闸：**占住扫描互斥闸**（挡住并发 start_scan——否则扫描
    /// 记录/议题会落进刚换代的树）+ **等在途研判段让出**（judge_mutex——
    /// 重入线程/重研判的 drain 不得跨手术写盘，否则旧数据集议题被
    /// apply_conclusion 回写进新树）。有扫描进行中诚实拒。返回占位句柄，
    /// drop 即还闸（失败路径不漏闸）。锁序恒「扫描闸 → judge_mutex」，
    /// 与 scan worker（先占闸后进 drain）同序，无死锁环。
    fn begin_surgery(&self) -> Result<SurgeryGuard<'_>, String> {
        if self.scanning.swap(true, Ordering::SeqCst) {
            return Err("有扫描进行中——先 scan_cancel 或等完成再动数据集".to_string());
        }
        Ok(SurgeryGuard {
            scanning: &self.scanning,
            _judge: self.judge_mutex.lock(),
        })
    }

    /// attack 树整体归档移动（D5：rename 原子，失败 loud 不半移）。返回
    /// 归档槽位 stamp（树缺席或**处女树** = None——不视作失败）。槽位名 =
    /// 起始 unix 毫秒；同毫秒已有槽位则顺延（名字保序唯一——连续两次开赛
    /// 不撞槽）。处女树（ensure 建的空目录骨架——首装尚未产生任何赛季
    /// 数据）不占归档代：空归档只会吃掉一代保留额度、污染归档区。
    fn archive_current_tree(&self, p: &StorePaths) -> Result<Option<u64>, String> {
        if !p.attack_dir.exists() || !tree_has_files(&p.attack_dir) {
            return Ok(None);
        }
        let archives = p.archives_dir();
        std::fs::create_dir_all(&archives).map_err(|e| format!("归档目录创建失败: {e}"))?;
        let stamp = next_archive_slot(&archives, now_ms());
        let dst = archives.join(stamp.to_string());
        fs_retry(|| std::fs::rename(&p.attack_dir, &dst)).map_err(|e| {
            format!("数据集树归档移动失败（原树保持原位不半移——常见因：文件被占用）: {e}")
        })?;
        Ok(Some(stamp))
    }

    /// 归档副本自描述（best-effort）：开赛初始化直接自 live/idle 态搬走的
    /// 旧树，其 dataset.json 仍标 live/idle（或首装期从未落盘）——归档区的
    /// 副本必须自带 archived 标记，否则离线翻档会被误导成「进行中的赛季」
    /// （显式 dataset_archive 过的副本已带标记，不动）。刻意在**移动之后**
    /// 才补写：移动前预标会让一次 rename 失败的 init 留下「树还在原位却
    /// 已被标死」的工作树。失败只注记，不影响开赛。
    fn mark_archive_copy(&self, p: &StorePaths, stamp: u64) {
        let slot = p.archives_dir().join(stamp.to_string());
        let (mut ds, _) = DatasetStore::load(&slot.join("dataset.json"));
        let prev = ds.get().state.clone();
        if prev == dataset_state::ARCHIVED {
            return;
        }
        let res = ds.update(|d| {
            d.state = dataset_state::ARCHIVED.to_string();
            d.record(
                "archive",
                &format!("开赛初始化时整体归档（原态 {prev}——未显式 dataset_archive）"),
            );
        });
        if let Err(e) = res {
            self.startup_notes.lock().push(format!(
                "归档副本 archived 标记补写失败（archives/{stamp}）: {e}"
            ));
        }
    }

    /// 数据集手术后的重建落点：**全部**内存权威副本按新树重装载（议题库
    /// 空态 / 目标种子 / 数据集默认 idle / 缓存与用量空账 / 事件从头计数，
    /// 当前目标复位本机）。ScanStore/AnalysisStore 无状态（路径派生）不需
    /// 重载。议题库是状态副本（幂等索引 + 内存册）——不重载则旧数据集议题
    /// 留在内存，下一次 upsert/replace 会把它们回写进新树。
    fn rebuild_fresh_stores(&self, p: &StorePaths) {
        let issues = IssueStore::load(&p.issues_dir());
        let issue_notes = issue_load_notes(&issues);
        let (c, cn) = CacheStore::load(&p.cache_file());
        let (u, un) = UsageStore::load(&p.usage_file());
        let (t, tn) = TargetStore::load(&p.targets_file());
        let (ds, dn) = DatasetStore::load(&p.dataset_file());
        *self.issues.lock() = issues;
        *self.cache.lock() = c;
        *self.usage.lock() = u;
        *self.targets.lock() = t;
        *self.dataset.lock() = ds;
        self.events.reload();
        *self.current_target.lock() = LOCAL_TARGET_ID.to_string();
        let mut notes = self.startup_notes.lock();
        notes.extend(issue_notes);
        notes.extend(cn);
        notes.extend(un);
        notes.extend(tn);
        notes.extend(dn);
    }

    // -- 目标上下文 ----------------------------------------------------------

    /// 目标清单投影（花名册 + 当前目标标记；removed 软删不入列）。
    pub fn target_list(&self) -> serde_json::Value {
        let targets = self.targets.lock();
        let current = self.current_target.lock().clone();
        let items: Vec<serde_json::Value> = targets
            .roster()
            .iter()
            .map(|t| {
                let mut v = serde_json::to_value(t).unwrap_or_default();
                v["is_current"] = serde_json::Value::Bool(t.target_id == current);
                v
            })
            .collect();
        serde_json::json!({ "targets": items, "current_target": current })
    }

    /// 当前目标上下文（顶栏徽标/数据过滤锚点）。
    pub fn current_target(&self) -> String {
        self.current_target.lock().clone()
    }

    /// 接入目标（赛后闸罩目标变更——调度面纪律；direction 恒 web）。
    pub fn target_add(&self, name: &str, host: &str) -> Result<Target, String> {
        self.ensure_match_live()?;
        self.targets.lock().add(name, host)
    }

    /// 禁用目标（停调度语义——本机目标不可禁用）。
    pub fn target_disable(&self, target_id: &str) -> Result<Target, String> {
        self.ensure_match_live()?;
        if target_id == LOCAL_TARGET_ID {
            return Err("本机目标是扫描锚点，不可禁用".to_string());
        }
        self.targets
            .lock()
            .set_status(target_id, target_status::DISABLED)
    }

    /// 启用目标（禁用的逆转移——幂等）。removed 是终态不可启用（留档身份
    /// 不复活——重新接入走 target_add）；赛后闸同 disable/remove。
    pub fn target_enable(&self, target_id: &str) -> Result<Target, String> {
        self.ensure_match_live()?;
        let mut targets = self.targets.lock();
        match targets.by_id(target_id) {
            None => return Err(format!("目标不存在: {target_id}")),
            Some(t) if t.status == target_status::REMOVED => {
                return Err(format!(
                    "目标已移除，不可启用: {target_id}（移除是终态——重新接入走 target_add）"
                ));
            }
            _ => {}
        }
        targets.set_status(target_id, target_status::ACTIVE)
    }

    /// 移除目标（软删留档——removed 不入花名册；本机目标不可移除；当前
    /// 目标被移除时复位本机）。
    pub fn target_remove(&self, target_id: &str) -> Result<Target, String> {
        self.ensure_match_live()?;
        if target_id == LOCAL_TARGET_ID {
            return Err("本机目标是扫描锚点，不可移除".to_string());
        }
        let t = self
            .targets
            .lock()
            .set_status(target_id, target_status::REMOVED)?;
        let mut cur = self.current_target.lock();
        if *cur == target_id {
            *cur = LOCAL_TARGET_ID.to_string();
        }
        Ok(t)
    }

    /// 选定当前目标（读面上下文——无赛后闸；removed 拒）。
    pub fn target_select(&self, target_id: &str) -> Result<String, String> {
        {
            let targets = self.targets.lock();
            let t = targets
                .by_id(target_id)
                .ok_or_else(|| format!("目标不存在: {target_id}"))?;
            if t.status == target_status::REMOVED {
                return Err(format!("目标已移除，不可选定: {target_id}"));
            }
        }
        *self.current_target.lock() = target_id.to_string();
        Ok(target_id.to_string())
    }

    // -- 数据集生命周期 -------------------------------------------------------

    /// 数据集状态投影（dataset_status 臂 + status engine 块）。match_over =
    /// 边界已过但 state 仍 live 的诚实提示（调度闸按 ensure_match_live 的
    /// 复合条件走——两态都拒）。
    pub fn dataset_status(&self) -> serde_json::Value {
        let d = self.dataset.lock().get().clone();
        let mut v = serde_json::to_value(&d).unwrap_or_default();
        let match_over = d.match_end_ms.map(|e| now_ms() > e).unwrap_or(false);
        v["match_over"] = serde_json::Value::Bool(match_over);
        v
    }

    /// 开赛初始化（任意态 → live）：归档现树 → 重建空树 → 重新种子。
    /// keep_archives 跨赛季操作员偏好随身携带；归档失败 loud 不半移。
    pub fn dataset_init(
        &self,
        label: Option<&str>,
        end_ms: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        // 入参先验（任何副作用之前——非法入参不占手术闸不动树）：标签去
        // 首尾空白、空 = 未命名、≤64 字符（标签进归档史与 UI 展示，长文本是
        // 噪音面）；结束边界必须是正整数毫秒（0 = 开赛即赛后，是误传不是
        // 意图——诚实拒而不是静默接受一个全闸关死的新赛季）。
        let label = match label {
            Some(l) => {
                let l = l.trim();
                if l.is_empty() {
                    None
                } else if l.chars().count() > 64 {
                    return Err(format!(
                        "赛季标签必须 ≤64 字符（现 {} 字符）",
                        l.chars().count()
                    ));
                } else {
                    Some(l.to_string())
                }
            }
            None => None,
        };
        if end_ms == Some(0) {
            return Err(
                "结束边界 end_ms 必须是正整数毫秒（0 等于开赛即赛后——未设边界请不传）".to_string(),
            );
        }
        // 手术闸：占扫描闸（挡并发 start_scan）+ 持研判互斥锁到函数尾
        // （在途 drain 不得跨手术写盘）。
        let p = self.require_data_dir()?;
        let _surgery = self.begin_surgery()?;
        let keep = self.dataset.lock().get().keep_archives;
        let stamp = self.archive_current_tree(&p)?;
        if let Some(s) = stamp {
            self.mark_archive_copy(&p, s);
        }
        p.ensure().map_err(|e| {
            format!(
                "新数据集目录重建失败（旧树已归档于 archives/{stamp}，内存仍是旧数据集——排除磁盘故障后重试 dataset_init）: {e}",
                stamp = stamp.unwrap_or(0)
            )
        })?;
        self.rebuild_fresh_stores(&p);
        // 新数据集：live + 携带 keep_archives + 开赛史。
        let mut d = Dataset::fresh(dataset_state::LIVE);
        d.keep_archives = keep;
        d.season_label = label.map(|s| s.to_string());
        d.match_end_ms = end_ms;
        d.record(
            "init",
            &match stamp {
                Some(s) => format!("旧数据集归档于 archives/{s}"),
                None => "首装无旧数据集".to_string(),
            },
        );
        self.dataset.lock().replace(d)?;
        Ok(self.dataset_status())
    }

    /// 赛后归档（仅 live → archived）：置态 + 史注记（树保持原位——读面
    /// 照常，D5；旧树在下一次 dataset_init 时整体移入归档区，归档副本
    /// 自带 archived 标记）。调度闸自此全关。
    pub fn dataset_archive(&self) -> Result<serde_json::Value, String> {
        let _p = self.require_data_dir()?;
        // 手术闸（计划 §九：无打开扫描时才允许 init/archive）。
        let _surgery = self.begin_surgery()?;
        {
            let d = self.dataset.lock().get().clone();
            if d.state != dataset_state::LIVE {
                return Err(format!(
                    "仅 live 态可归档（当前 {}）——归档是赛后动作，重新开赛走 dataset_init",
                    d.state
                ));
            }
        }
        let label_note = {
            let d = self.dataset.lock().get().clone();
            format!(
                "赛季={}，结束边界={}",
                d.season_label.as_deref().unwrap_or("(未命名)"),
                d.match_end_ms
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "(未设)".to_string())
            )
        };
        self.dataset.lock().update(|d| {
            d.state = dataset_state::ARCHIVED.to_string();
            d.record(
                "archive",
                &format!("赛后归档（{label_note}）——调度闸关闭，读面照常"),
            );
        })?;
        Ok(self.dataset_status())
    }

    /// 归档区清场（任意态；只动 archives/ 不动工作树——调度闸不罩管理
    /// 动作）：默认按 keep_archives 保留最新 N 代，keep=0 全清。stamp 目录
    /// 名是 unix 毫秒定宽字串——字典序即时间序。
    pub fn dataset_clear(&self, keep: Option<u32>) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let keep = keep.unwrap_or(self.dataset.lock().get().keep_archives);
        let archives = p.archives_dir();
        let Ok(rd) = std::fs::read_dir(&archives) else {
            return Ok(serde_json::json!({ "removed": 0, "kept": 0, "errors": [] }));
        };
        let mut stamps: Vec<String> = rd
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
            .collect();
        stamps.sort();
        let total = stamps.len();
        // keep=0 = 全清（与 schema 描述/错误文案/计划口径同源）；keep ≥ 现存
        // 代数 = 零删除；其余删最旧 (total - keep) 代。
        let remove = total.saturating_sub(keep as usize);
        let mut errors: Vec<String> = Vec::new();
        let mut removed = 0usize;
        for s in stamps.iter().take(remove) {
            let path = archives.join(s);
            match fs_retry(|| std::fs::remove_dir_all(&path)) {
                Ok(()) => removed += 1,
                Err(e) => errors.push(format!("{} 删除失败: {e}", path.display())),
            }
        }
        Ok(serde_json::json!({
            "removed": removed,
            "kept": total - removed,
            "errors": errors,
        }))
    }

    // -- TTL 老化 ------------------------------------------------------------

    /// TTL 老化 sweep（engine.ttl_days 天，0=关）：按年龄回收议题（研判史
    /// 连带）+ 扫描元数据 + 缓存失效条目 + 事件尾部。单条失败 loud 留册
    /// 下轮重试（部分成果不回滚——盘上留的就是权威态）；回收计数进
    /// last_sweep 投影。archives/ 不参与 TTL（刻意归档的数据）。
    pub fn sweep_ttl(&self) -> Result<serde_json::Value, String> {
        // 数据目录缺席 = 未接线：显式拒绝（不靠各存储对假路径的读失败
        // 兜底成空操作——那只是巧合不是契约）。
        self.require_data_dir()?;
        let ttl_days = EngineConfig::load(self.require_config_dir()?)?
            .engine
            .ttl_days;
        if ttl_days == 0 {
            let v = serde_json::json!({ "at_ms": now_ms(), "enabled": false });
            *self.last_sweep.lock() = Some(v.clone());
            return Ok(v);
        }
        let cutoff = now_ms().saturating_sub(ttl_days * 86_400_000);
        let mut errors: Vec<String> = Vec::new();
        // 议题出册（updated_ms 年龄锚）。部分失败不吞已出册清单：回收成功
        // 的议题研判史必须连带删（否则永久孤儿），失败条目留册下轮重试并
        // 进 errors。
        let (recycled_issues, issue_errors) = self.with_issues_mut(|s| s.remove_older_than(cutoff));
        errors.extend(issue_errors);
        // 研判史连带（议题已出册——文件删除失败注记不回滚）。
        let mut analysis_removed = 0usize;
        for issue_id in &recycled_issues {
            match self.analyses.remove_issue(issue_id) {
                Ok(()) => analysis_removed += 1,
                Err(e) => errors.push(e),
            }
        }
        // 扫描元数据（finished/started 年龄锚）。部分失败不吞成功条目。
        let scans_removed = self.scans.remove_older_than(cutoff).unwrap_or_else(|e| {
            errors.push(e);
            (0, Vec::new())
        });
        errors.extend(scans_removed.1);
        let scans_removed = scans_removed.0;
        // 缓存失效条目（meta.at_ms 年龄锚）。
        let cache_removed = self
            .cache
            .lock()
            .remove_older_than(cutoff)
            .unwrap_or_else(|e| {
                errors.push(e);
                0
            });
        // 事件尾部（ts_ms 年龄锚）。
        let events_removed = self.events.retain_after(cutoff).unwrap_or_else(|e| {
            errors.push(e);
            0
        });
        let v = serde_json::json!({
            "at_ms": now_ms(),
            "enabled": true,
            "ttl_days": ttl_days,
            "cutoff_ms": cutoff,
            "issues": recycled_issues.len(),
            "analysis": analysis_removed,
            "scans": scans_removed,
            "cache": cache_removed,
            "events": events_removed,
            "errors": errors,
        });
        *self.last_sweep.lock() = Some(v.clone());
        Ok(v)
    }

    /// 最近一次 TTL 老化投影（status 消费）。
    pub fn last_sweep_snapshot(&self) -> Option<serde_json::Value> {
        self.last_sweep.lock().clone()
    }

    // -----------------------------------------------------------------------
    // 侦察快照与服务面探测（批次 B——信息收集引擎）
    // -----------------------------------------------------------------------

    /// 侦察种子表装载（`<自有配置目录>/recon/<name>`）：缺席 = None（调用方
    /// 注记降级）；存在但损坏 = honest Err（种子表是仓库分发件，损坏属
    /// 部署事故，静默空表是陷阱面）。
    fn load_recon_seed<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>, String> {
        let cfg = self.require_config_dir()?;
        let path = cfg.join("recon").join(name);
        if !path.is_file() {
            return Ok(None);
        }
        let raw =
            std::fs::read_to_string(&path).map_err(|e| format!("侦察表读取失败 {name}: {e}"))?;
        serde_json::from_str(raw.trim_start_matches('\u{feff}'))
            .map(Some)
            .map_err(|e| format!("侦察表解析失败 {name}: {e}"))
    }

    /// 侦察面双表装载（指纹标记 + 敏感检查单）：缺席 = 空表 + 注记降级
    /// （指纹/敏感是增量情报不是硬前提）；损坏/匹配类型未知 = loud。
    fn load_recon_face_tables(
        &self,
    ) -> Result<(ReconMarkerTable, SensitiveTable, Vec<String>), String> {
        let mut notes = Vec::new();
        let markers = match self.load_recon_seed::<ReconMarkerTable>("fingerprints.json")? {
            Some(t) => {
                validate_marker_table(&t)?;
                t
            }
            None => {
                notes.push("指纹标记表缺席（recon/fingerprints.json）——指纹面空跑".to_string());
                ReconMarkerTable {
                    table_version: 0,
                    markers: Vec::new(),
                }
            }
        };
        let sensitive = match self.load_recon_seed::<SensitiveTable>("sensitive.json")? {
            Some(t) => {
                validate_sensitive_table(&t)?;
                t
            }
            None => {
                notes.push("敏感检查单缺席（recon/sensitive.json）——敏感面空跑".to_string());
                SensitiveTable {
                    table_version: 0,
                    checks: Vec::new(),
                }
            }
        };
        Ok((markers, sensitive, notes))
    }

    /// 本机结构侦察（recon_run 臂）：walk 扫描根 → file_lines diff 基料 +
    /// 指纹/敏感检查单命中 → tree_hash → 快照落盘 → 上一快照对照注记
    /// （权威 diff 走 recon_diff）。读面纪律：不受赛后闸（赛后复盘测绘
    /// 有用）；急停不闸（只读分析零 LLM 零外写——与扫描 walk 同语义）。
    pub fn recon_run(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let cfg_dir = self.require_config_dir()?;
        let config = EngineConfig::load(cfg_dir)?;
        let profile = ProfileRegistry::new(cfg_dir).resolve(None)?;
        let root = resolve_scan_root(&profile, &config)?;
        let (markers, checks, mut notes) = self.load_recon_face_tables()?;
        let mut snap = ReconSnapshot::new(&root);
        snap.notes.append(&mut notes);
        recon_walk(
            &mut snap,
            &profile,
            &config,
            &markers.markers,
            &checks.checks,
        )?;
        snap.file_lines.sort();
        snap.tree_hash = crate::model::md5_hex(snap.file_lines.join("\n").as_bytes());
        // 上一快照对照（提示面非权威——tree_hash 相等 ⇔ 无结构变化）。
        let (prevs, load_notes) = ReconStore::list(&p.recons_dir());
        for n in &load_notes {
            snap.notes.push(format!("历史快照装载注记: {n}"));
        }
        if let Some(prev) = prevs.last() {
            snap.notes.push(if prev.tree_hash == snap.tree_hash {
                format!("与上一快照 {} 树指纹一致（无结构变化）", prev.recon_id)
            } else {
                format!(
                    "与上一快照 {} 树指纹不一致（结构有变——recon_diff 看明细）",
                    prev.recon_id
                )
            });
        }
        ReconStore::save(&p.recons_dir(), &snap)?;
        Ok(snap.project())
    }

    /// 侦察快照清单（recon_list 臂——created 升序投影，无 file_lines）。
    pub fn recon_list(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let (items, notes) = ReconStore::list(&p.recons_dir());
        let items: Vec<serde_json::Value> = items.iter().map(|s| s.project()).collect();
        Ok(serde_json::json!({ "total": items.len(), "items": items, "notes": notes }))
    }

    /// 侦察快照详情（recon_get 臂；缺席诚实拒）。
    pub fn recon_get(&self, recon_id: &str) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        match ReconStore::load(&p.recons_dir(), recon_id)? {
            Some(s) => Ok(s.project()),
            None => Err(format!("侦察快照不存在: {recon_id}")),
        }
    }

    /// 快照结构 diff（recon_diff 臂）：file_lines 三集比对（added/removed/
    /// changed）；展示列表截断、总数权威。
    pub fn recon_diff(
        &self,
        recon_id: &str,
        baseline_id: &str,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let baseline = ReconStore::load(&p.recons_dir(), baseline_id)?
            .ok_or_else(|| format!("基线快照不存在: {baseline_id}"))?;
        let recon = ReconStore::load(&p.recons_dir(), recon_id)?
            .ok_or_else(|| format!("侦察快照不存在: {recon_id}"))?;
        let d = diff_snapshots(&baseline, &recon);
        serde_json::to_value(d).map_err(|e| e.to_string())
    }

    /// 侦察数据面直读（recon_tables 臂——UI 渲染指纹表/检查单/端口族表/
    /// 双平台命令表；展示面，引擎不执行其中命令）。缺席注记降级；损坏 loud。
    pub fn recon_tables(&self) -> Result<serde_json::Value, String> {
        self.require_config_dir()?;
        let mut notes = Vec::new();
        let fingerprints = match self.load_recon_seed::<ReconMarkerTable>("fingerprints.json")? {
            Some(t) => {
                validate_marker_table(&t)?;
                Some(t)
            }
            None => {
                notes.push("指纹标记表缺席（recon/fingerprints.json）".to_string());
                None
            }
        };
        let sensitive = match self.load_recon_seed::<SensitiveTable>("sensitive.json")? {
            Some(t) => {
                validate_sensitive_table(&t)?;
                Some(t)
            }
            None => {
                notes.push("敏感检查单缺席（recon/sensitive.json）".to_string());
                None
            }
        };
        let probe_ports = match self.load_recon_seed::<ProbePortTable>("probe_ports.json")? {
            Some(t) => Some(t),
            None => {
                notes.push("端口族表缺席（recon/probe_ports.json）".to_string());
                None
            }
        };
        let commands = match self.load_recon_seed::<ReconCommandTable>("recon_commands.json")? {
            Some(t) => Some(t),
            None => {
                notes.push("探测命令表缺席（recon/recon_commands.json）".to_string());
                None
            }
        };
        Ok(serde_json::json!({
            "fingerprints": fingerprints,
            "sensitive": sensitive,
            "probe_ports": probe_ports,
            "commands": commands,
            "notes": notes,
        }))
    }

    /// 服务面探测（probe_run 臂）：远端目标逐端口 TCP connect（端口族表
    /// 缺省集或显式 ports）→ open/closed/filtered 三态 + banner 尽力抓取 →
    /// 与上一份报告基线 diff（端口集/banner 变化 = reset_suspected →
    /// key_event）。调度类动作：赛后闸罩（主动网络行为）；estop 逐 chunk
    /// 前置检查停车（已完成端口保留 + 诚实注记）；并发帽 4（共享开发机
    /// 纪律）。本机目标诚实拒（无服务面语义）；disabled/removed 拒（停
    /// 调度/终态）；IPv6/带端口 host 诚实拒（局域网 IPv4 裸主机边界）。
    pub fn probe_run(
        &self,
        target_id: Option<&str>,
        ports: Option<Vec<u16>>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        self.ensure_match_live()?;
        // 目标解析（缺省 = 当前目标）。
        let tid = target_id
            .map(|s| s.to_string())
            .unwrap_or_else(|| self.current_target.lock().clone());
        if tid == LOCAL_TARGET_ID {
            return Err(
                "本机目标无服务面语义（探测面面向远端目标——本机走扫描/侦察面）".to_string(),
            );
        }
        let target = {
            let targets = self.targets.lock();
            let t = targets
                .by_id(&tid)
                .ok_or_else(|| format!("目标不存在: {tid}"))?
                .clone();
            if t.status == target_status::DISABLED {
                return Err(format!(
                    "目标已禁用（停调度）: {tid}——先 target_enable 再探测"
                ));
            }
            if t.status == target_status::REMOVED {
                return Err(format!("目标已移除（终态），不可探测: {tid}"));
            }
            t
        };
        let host = target.host.trim().to_string();
        if host.is_empty() {
            return Err(format!("目标 {tid} 未声明 host——补 target_add 后重试"));
        }
        if host.contains(':') {
            return Err(format!(
                "目标地址 {host} 是 IPv6/带端口形态——探测面只收裸 IPv4 主机（局域网边界）"
            ));
        }
        // 端口族表（显式 ports 时缺席可容忍——族属性回落 tcp/无 banner）。
        let table = self.load_recon_seed::<ProbePortTable>("probe_ports.json")?;
        if let Some(t) = &table {
            for f in &t.families {
                if f.service.trim().is_empty() {
                    return Err(format!("端口族表损坏：{} 行 service 为空", f.port));
                }
            }
        }
        let (grace_ms, connect_ms) = table
            .as_ref()
            .map(|t| (t.banner_grace_ms.max(1), t.connect_timeout_ms.max(1)))
            .unwrap_or((1500, 3000));
        let families: Vec<ProbeFamily> = match (&ports, &table) {
            (Some(list), _) if !list.is_empty() => {
                let mut seen = std::collections::HashSet::new();
                let mut fams = Vec::new();
                for port in list {
                    if !seen.insert(*port) {
                        continue;
                    }
                    let f = table
                        .as_ref()
                        .and_then(|t| t.families.iter().find(|f| f.port == *port));
                    fams.push(f.cloned().unwrap_or(ProbeFamily {
                        port: *port,
                        service: "tcp".to_string(),
                        default_family: false,
                        banner: false,
                    }));
                }
                fams
            }
            (Some(_), _) => {
                return Err("ports 显式传空数组——要么不传（用缺省族）要么给端口".to_string());
            }
            (None, Some(t)) => {
                let fams: Vec<ProbeFamily> = t
                    .families
                    .iter()
                    .filter(|f| f.default_family)
                    .cloned()
                    .collect();
                if fams.is_empty() {
                    return Err(
                        "端口族表无缺省族（default=true 全空）——无默认探测集，请显式给 ports"
                            .to_string(),
                    );
                }
                fams
            }
            (None, None) => {
                return Err(
                    "端口族表缺席（recon/probe_ports.json 未部署）且未显式给 ports——无默认探测集"
                        .to_string(),
                );
            }
        };
        // 主机解析（一次——IPv4 边界）。
        use std::net::ToSocketAddrs as _;
        let ip = format!("{host}:1")
            .to_socket_addrs()
            .map_err(|e| format!("目标主机解析失败 {host}: {e}"))?
            .find(|a| a.is_ipv4())
            .map(|a| a.ip())
            .ok_or_else(|| format!("目标主机 {host} 无 IPv4 地址（探测面 IPv4 边界）"))?;
        let mut report = ProbeReport::new(&tid);
        // 逐 chunk 探测（帽内并行；chunk 前置 estop 检查——停车返回已完成
        // 部分）。
        for chunk in families.chunks(PROBE_CONCURRENCY) {
            if self.estop.load(Ordering::SeqCst) {
                report
                    .notes
                    .push("急停命中——剩余端口未探测（本轮报告部分完成）".to_string());
                break;
            }
            let rows: Vec<ProbeRow> = std::thread::scope(|s| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|f| s.spawn(move || probe_one(ip, f, connect_ms, grace_ms)))
                    .collect();
                handles
                    .into_iter()
                    .flat_map(|h| h.join().ok())
                    .collect::<Vec<_>>()
            });
            report.rows.extend(rows);
        }
        // 基线 diff（上一份报告 = 基线；首测无基线恒 false）。closed 判定
        // 只比两轮共同探测的端口（本轮未测 ≠ 关——诚实语义）。
        let baseline = ProbeStore::latest(&p.probes_dir(), &tid)?;
        if let Some(base) = &baseline {
            report.baseline_created_ms = Some(base.created_ms);
            let base_rows: std::collections::HashMap<u16, &ProbeRow> =
                base.rows.iter().map(|r| (r.port, r)).collect();
            let disp = |r: &ProbeRow| format!("{}({})", r.port, r.service);
            for r in &report.rows {
                match base_rows.get(&r.port) {
                    None => {
                        if r.status == probe_status::OPEN {
                            report.opened.push(disp(r));
                        }
                    }
                    Some(prev) => {
                        let was = prev.status == probe_status::OPEN;
                        let now = r.status == probe_status::OPEN;
                        if !was && now {
                            report.opened.push(disp(r));
                        } else if was && !now {
                            report.closed.push(disp(r));
                        } else if was && now && prev.banner != r.banner {
                            report.banner_changed.push(format!(
                                "{}: {} → {}",
                                r.port,
                                prev.banner.as_deref().unwrap_or("(无)"),
                                r.banner.as_deref().unwrap_or("(无)")
                            ));
                        }
                    }
                }
            }
            report.reset_suspected = !report.opened.is_empty()
                || !report.closed.is_empty()
                || !report.banner_changed.is_empty();
        }
        // 持久化（最新 + 史册；失败注记随返回面——盘上权威面可能缺本轮，
        // 重跑即自愈）。
        if let Err(errors) = ProbeStore::record(&p.probes_dir(), &report) {
            report.notes.extend(errors);
        }
        if report.reset_suspected {
            self.key_event(
                event_type::TARGET_RESET_SUSPECTED,
                Some(&tid),
                serde_json::json!({
                    "target_id": tid,
                    "opened": report.opened,
                    "closed": report.closed,
                    "banner_changed": report.banner_changed,
                    "report_created_ms": report.created_ms,
                }),
            );
        }
        serde_json::to_value(&report).map_err(|e| e.to_string())
    }

    /// 服务面探测读取（probe_get 臂）：最新报告全量 + 史册摘要回溯（轮次
    /// 级 open/closed 计数——完整行史只看最新）。缺省目标 = 当前目标
    /// （本机诚实拒——探测面不涉本机）。
    pub fn probe_get(&self, target_id: Option<&str>) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let tid = target_id
            .map(|s| s.to_string())
            .unwrap_or_else(|| self.current_target.lock().clone());
        if tid == LOCAL_TARGET_ID {
            return Err("本机目标无服务面语义（探测面面向远端目标）".to_string());
        }
        let latest = ProbeStore::latest(&p.probes_dir(), &tid)?;
        let (history, skipped) = ProbeStore::history(&p.probes_dir(), &tid);
        let history: Vec<serde_json::Value> = history
            .iter()
            .map(|r| {
                serde_json::json!({
                    "created_ms": r.created_ms,
                    "reset_suspected": r.reset_suspected,
                    "open": r.rows.iter().filter(|x| x.status == probe_status::OPEN).count(),
                    "closed": r.rows.iter().filter(|x| x.status == probe_status::CLOSED).count(),
                    "filtered": r.rows.iter().filter(|x| x.status == probe_status::FILTERED).count(),
                })
            })
            .collect();
        Ok(serde_json::json!({
            "target_id": tid,
            "latest": latest,
            "history_count": history.len(),
            "history": history,
            "history_skipped": skipped,
        }))
    }

    // -----------------------------------------------------------------------
    // 入口/后门与缴获（批次 C——入口管理 + 缴获入库 + 资产面板引擎面）
    // -----------------------------------------------------------------------

    /// 目标锚点解析（target_id 缺省 = 当前目标；目标必须在册且非 removed
    /// ——入口挂在活目标上，removed 终态不带新工作产物）。
    fn resolve_target_anchor(&self, target_id: Option<&str>) -> Result<(String, Target), String> {
        let tid = target_id
            .map(|s| s.to_string())
            .unwrap_or_else(|| self.current_target.lock().clone());
        let targets = self.targets.lock();
        let t = targets
            .by_id(&tid)
            .ok_or_else(|| format!("目标不存在: {tid}"))?
            .clone();
        if t.status == target_status::REMOVED {
            return Err(format!("目标已移除（终态）: {tid}"));
        }
        Ok((tid, t))
    }

    /// 入口名称/标题域校验（非空 + 字符帽；复用文本场惯例）。
    fn check_entry_text(field: &str, v: &str, cap: usize) -> Result<String, String> {
        let v = v.trim();
        if v.is_empty() {
            return Err(format!("{field} 不能为空"));
        }
        if v.chars().count() > cap {
            return Err(format!(
                "{field} 超帽（≤{cap} 字符，现 {}）",
                v.chars().count()
            ));
        }
        Ok(v.to_string())
    }

    /// 接入入口（entry_add 臂）：target 缺省当前目标；kind ∈ entry|backdoor；
    /// method 大写归一；headers 键值对 ≤16；探活绑定指纹落定（url+method+
    /// body_template MD5）。origin=manual（操作员/工具手工形态；judged/
    /// capture 来源走对应转换臂）。零网络零调度——不受赛后闸（赛后复盘
    /// 建入口是设计内场景）。
    #[allow(clippy::too_many_arguments)]
    pub fn entry_add(
        &self,
        target_id: Option<&str>,
        kind: &str,
        title: &str,
        url: &str,
        method: Option<&str>,
        headers: BTreeMap<String, String>,
        body_template: Option<&str>,
        trigger_template: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        if !entry_kind::ALL.contains(&kind) {
            return Err(format!("未知入口形态: {kind}（允许 entry|backdoor）"));
        }
        let title = Self::check_entry_text("title", title, 128)?;
        let url = Self::check_entry_text("url", url, 512)?;
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(format!("url 必须是 http(s) 形态: {url}"));
        }
        if headers.len() > ENTRY_HEADERS_CAP {
            return Err(format!("headers 键数超帽（≤{ENTRY_HEADERS_CAP}）"));
        }
        let (tid, _t) = self.resolve_target_anchor(target_id)?;
        let method = http_client::normalize_method(method.unwrap_or("GET"))?;
        let body_template = body_template.unwrap_or("").to_string();
        let probe_fp = Entry::probe_fingerprint(&url, &method, &body_template);
        let now = now_ms();
        let entry = Entry {
            schema_version: SCHEMA_VERSION,
            entry_id: new_id("ent"),
            target_id: tid,
            kind: kind.to_string(),
            title,
            url,
            method,
            headers,
            body_template,
            trigger_template: trigger_template.unwrap_or("").to_string(),
            probe: EntryProbe::default(),
            probe_fp,
            notes: Vec::new(),
            claimed: false,
            origin: entry_origin::MANUAL.to_string(),
            origin_ref: None,
            created_ms: now,
            updated_ms: now,
        };
        let p = self.require_data_dir()?;
        EntryStore::save(&p.entries_dir(), &entry)?;
        Ok(entry.project())
    }

    /// 入口清单（entry_list 臂）：target 缺省当前目标；kind 可选过滤。
    /// 读面——不受赛后闸。headers 全量与注记史不出列表面（详情面出）。
    pub fn entry_list(
        &self,
        target_id: Option<&str>,
        kind: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        if let Some(k) = kind
            && !entry_kind::ALL.contains(&k)
        {
            return Err(format!("未知入口形态: {k}（允许 entry|backdoor）"));
        }
        let (tid, _t) = self.resolve_target_anchor(target_id)?;
        let p = self.require_data_dir()?;
        let (items, notes) = EntryStore::list(&p.entries_dir());
        let items: Vec<serde_json::Value> = items
            .iter()
            .filter(|e| e.target_id == tid)
            .filter(|e| kind.is_none_or(|k| e.kind == k))
            .map(Entry::project)
            .collect();
        Ok(serde_json::json!({
            "target_id": tid,
            "count": items.len(),
            "items": items,
            "notes": notes,
        }))
    }

    /// 入口详情（entry_get 臂）：全量字段（headers/注记史在场）。
    pub fn entry_get(&self, entry_id: &str) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let e = EntryStore::load(&p.entries_dir(), entry_id)?
            .ok_or_else(|| format!("入口不存在: {entry_id}"))?;
        serde_json::to_value(&e).map_err(|e| format!("入口投影失败: {e}"))
    }

    /// 编辑入口（entry_update 臂）：可变场 = title/url/method/headers/
    /// body_template/trigger_template；探活绑定场（url/method/body_template）
    /// 任一变更 → 指纹变 → 探活态重置 unknown（「入口编辑即失效」——旧探活
    /// 结论对新材料不再作数）。origin/origin_ref/entry_id/target_id 不可变
    /// （来源账与挂载锚不漂移）。
    #[allow(clippy::too_many_arguments)]
    pub fn entry_update(
        &self,
        entry_id: &str,
        title: Option<&str>,
        url: Option<&str>,
        method: Option<&str>,
        headers: Option<BTreeMap<String, String>>,
        body_template: Option<&str>,
        trigger_template: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let mut e = EntryStore::load(&p.entries_dir(), entry_id)?
            .ok_or_else(|| format!("入口不存在: {entry_id}"))?;
        if let Some(t) = title {
            e.title = Self::check_entry_text("title", t, 128)?;
        }
        let mut probe_bound_changed = false;
        if let Some(u) = url {
            let u = Self::check_entry_text("url", u, 512)?;
            if !u.starts_with("http://") && !u.starts_with("https://") {
                return Err(format!("url 必须是 http(s) 形态: {u}"));
            }
            if u != e.url {
                probe_bound_changed = true;
                e.url = u;
            }
        }
        if let Some(m) = method {
            let m = http_client::normalize_method(m)?;
            if m != e.method {
                probe_bound_changed = true;
                e.method = m;
            }
        }
        if let Some(h) = headers {
            if h.len() > ENTRY_HEADERS_CAP {
                return Err(format!("headers 键数超帽（≤{ENTRY_HEADERS_CAP}）"));
            }
            e.headers = h;
        }
        if let Some(b) = body_template {
            let b = b.to_string();
            if b != e.body_template {
                probe_bound_changed = true;
                e.body_template = b;
            }
        }
        if let Some(t) = trigger_template {
            e.trigger_template = t.to_string();
        }
        if probe_bound_changed {
            e.probe_fp = Entry::probe_fingerprint(&e.url, &e.method, &e.body_template);
            e.probe = EntryProbe::default(); // 编辑即失效——探活态重置 unknown
        }
        e.updated_ms = now_ms();
        EntryStore::save(&p.entries_dir(), &e)?;
        serde_json::to_value(&e).map_err(|e| format!("入口投影失败: {e}"))
    }

    /// 入口探活（entry_probe 臂）：ureq 实请求（方法/头/体来自入口字段；
    /// 重定向不跟随——看的就是这个入口自己的答案）。任何 HTTP 响应（含
    /// 4xx/5xx）= alive；传输层失败 = dead（原因入 probe.error）。estop +
    /// 赛后闸罩（主动网络行为）；写入走「指纹一致性」双检——探活请求发出
    /// 后若入口被并发编辑（指纹已变），本次结果诚实作废不落盘。
    pub fn entry_probe(&self, entry_id: &str) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再探活".to_string());
        }
        // 赛后闸（探活 = 打向远端目标的主动网络行为——调度自动停罩它）。
        self.ensure_match_live()?;
        let e = EntryStore::load(&p.entries_dir(), entry_id)?
            .ok_or_else(|| format!("入口不存在: {entry_id}"))?;
        let fp = e.probe_fp.clone();
        let body = if e.body_template.is_empty() {
            None
        } else {
            Some(e.body_template.as_str())
        };
        let sent = http_client::execute(
            &e.method,
            &e.url,
            &e.headers,
            body,
            http_client::CONNECT_TIMEOUT_MS,
            http_client::TOTAL_TIMEOUT_MS,
        );
        // 双检重读：编辑窗口内指纹变了 → 结果对新材料作废（不落盘）。
        let e2 = EntryStore::load(&p.entries_dir(), entry_id)?
            .ok_or_else(|| format!("入口不存在: {entry_id}"))?;
        if e2.probe_fp != fp {
            let mut e2 = e2;
            e2.probe.error =
                Some("探活结果作废——请求在途时入口被编辑（探活绑定场已变）".to_string());
            e2.updated_ms = now_ms();
            EntryStore::save(&p.entries_dir(), &e2)?;
            return Ok(serde_json::json!({
                "entry_id": entry_id,
                "probe": e2.probe,
                "invalidated": true,
                "note": "探活结果作废——入口在探活期间被编辑，请重新探活",
            }));
        }
        let mut e2 = e2;
        match sent {
            Ok(r) => {
                e2.probe = EntryProbe {
                    status: entry_probe_status::ALIVE.to_string(),
                    http_code: Some(r.code),
                    at_ms: Some(now_ms()),
                    latency_ms: Some(r.latency_ms),
                    error: None,
                };
            }
            Err(reason) => {
                e2.probe = EntryProbe {
                    status: entry_probe_status::DEAD.to_string(),
                    http_code: None,
                    at_ms: Some(now_ms()),
                    latency_ms: None,
                    error: Some(reason),
                };
            }
        }
        e2.updated_ms = now_ms();
        EntryStore::save(&p.entries_dir(), &e2)?;
        Ok(serde_json::json!({
            "entry_id": entry_id,
            "probe": e2.probe,
            "invalidated": false,
        }))
    }

    /// 请求编辑器重发（entry_send 臂）：自由 HTTP 编辑重发——entry_id 缺省
    /// 时全部参数自理；给了 entry_id 时缺省场从入口字段预填（操作员改哪段
    /// 发哪段）。结果只回预览（状态码 + 头投影 + 体帽内预览），不落盘不改
    /// 探活态（编辑器是临时编排面，不是探活）。estop + 赛后闸罩（主动网络
    /// 行为）。
    pub fn entry_send(
        &self,
        entry_id: Option<&str>,
        method: Option<&str>,
        url: Option<&str>,
        headers: Option<BTreeMap<String, String>>,
        body: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再重发请求".to_string());
        }
        self.ensure_match_live()?;
        let eff_method = method.unwrap_or("GET").to_string();
        let mut eff_url = String::new();
        let mut eff_headers = BTreeMap::new();
        let mut eff_body: Option<String> = None;
        if let Some(id) = entry_id {
            let e = EntryStore::load(&p.entries_dir(), id)?
                .ok_or_else(|| format!("入口不存在: {id}"))?;
            eff_url = e.url.clone();
            eff_headers = e.headers.clone();
            eff_body = if e.body_template.is_empty() {
                None
            } else {
                Some(e.body_template.clone())
            };
        }
        if let Some(u) = url {
            eff_url = u.trim().to_string();
        }
        if let Some(h) = headers {
            eff_headers = h;
        }
        if let Some(b) = body {
            eff_body = Some(b.to_string());
        }
        if eff_url.is_empty() {
            return Err("url 不能为空（无 entry_id 预填时必须显式给）".to_string());
        }
        let r = http_client::execute(
            &eff_method,
            &eff_url,
            &eff_headers,
            eff_body.as_deref(),
            http_client::CONNECT_TIMEOUT_MS,
            http_client::TOTAL_TIMEOUT_MS,
        )?;
        // 体预览字符帽截断（rune 安全——json! 宏吃不了区间切片语法）。
        let body_preview: String = r.body.chars().take(HTTP_BODY_PREVIEW_CHARS_CAP).collect();
        Ok(serde_json::json!({
            "code": r.code,
            "headers": r.headers,
            "body": body_preview,
            "body_truncated": r.body_truncated,
            "latency_ms": r.latency_ms,
        }))
    }

    /// 入口注记/认领（entry_note 臂）：注记追加史（单条 ≤200 字符、史 ≤50
    /// 条）；claim=true 认领（单向——认领语义不回退，接手重申即可）。
    /// 注记空且不认领 = 无操作调用诚实拒。
    pub fn entry_note(
        &self,
        entry_id: &str,
        note: &str,
        claim: bool,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        if note.trim().is_empty() && !claim {
            return Err("note 与 claim 至少给一个（无操作调用拒绝）".to_string());
        }
        let mut e = EntryStore::load(&p.entries_dir(), entry_id)?
            .ok_or_else(|| format!("入口不存在: {entry_id}"))?;
        if !note.trim().is_empty() {
            let n = Self::check_entry_text("note", note, ENTRY_NOTE_CHARS_CAP)?;
            e.notes.push(n);
            if e.notes.len() > ENTRY_NOTES_CAP {
                e.notes.remove(0); // 触帽裁最旧（注记史是滚动便签不是档案）
            }
        }
        if claim {
            e.claimed = true;
        }
        e.updated_ms = now_ms();
        EntryStore::save(&p.entries_dir(), &e)?;
        serde_json::to_value(&e).map_err(|e| format!("入口投影失败: {e}"))
    }

    /// 删除入口（entry_delete 臂）：硬删（工作产物簿记——清单句柄可随时
    /// 重建，语义对齐「删除」措辞；缺席诚实拒不幂等假成功）。
    pub fn entry_delete(&self, entry_id: &str) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        EntryStore::load(&p.entries_dir(), entry_id)?
            .ok_or_else(|| format!("入口不存在: {entry_id}"))?;
        EntryStore::delete(&p.entries_dir(), entry_id)?;
        Ok(serde_json::json!({ "entry_id": entry_id, "deleted": true }))
    }

    /// 缴获入库（capture_add 臂）：base64 内容解码落语料旁车文件 + 元数据；
    /// 名 sanitize（[A-Za-z0-9._-] 白名单外替换 `_`，≤64 字符）；内容字节
    /// 帽 256KB（语料文件不是转储仓库）。零网络零调度——不受赛后闸。
    pub fn capture_add(
        &self,
        target_id: Option<&str>,
        kind: &str,
        name: &str,
        content_b64: &str,
        note: Option<&str>,
        source: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        if !capture_kind::ALL.contains(&kind) {
            return Err(format!(
                "未知缴获形态: {kind}（允许 file|response|terminal）"
            ));
        }
        let source = source.unwrap_or(capture_source::TOOL);
        if !capture_source::ALL.contains(&source) {
            return Err(format!("未知缴获来源: {source}（允许 tool|manual）"));
        }
        use base64::Engine as _;
        let content = base64::engine::general_purpose::STANDARD
            .decode(content_b64.trim())
            .map_err(|e| format!("content_b64 非法 base64: {e}"))?;
        if content.is_empty() {
            return Err("缴获内容为空（解码后 0 字节）——空缴获不入库".to_string());
        }
        if content.len() > CAPTURE_CONTENT_BYTES_CAP {
            return Err(format!(
                "缴获内容超帽（≤{CAPTURE_CONTENT_BYTES_CAP} 字节，现 {}）",
                content.len()
            ));
        }
        let name = sanitize_capture_name(name);
        if !name.chars().any(|c| c != '_') {
            return Err(
                "缴获名 sanitize 后为空（无有效安全字符）——至少保留一个字母数字/._- 字符"
                    .to_string(),
            );
        }
        let (tid, _t) = self.resolve_target_anchor(target_id)?;
        let capture_id = new_id("cap");
        let capture = Capture {
            schema_version: SCHEMA_VERSION,
            capture_id: capture_id.clone(),
            target_id: tid,
            kind: kind.to_string(),
            name: name.clone(),
            rel_path: CaptureStore::content_rel_name(&capture_id, &name),
            note: note.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
            status: capture_status::STORED.to_string(),
            confirmed_entry_id: None,
            source: source.to_string(),
            created_ms: now_ms(),
        };
        let p = self.require_data_dir()?;
        CaptureStore::store(&p.captures_dir(), &capture, &content)?;
        serde_json::to_value(&capture).map_err(|e| format!("缴获投影失败: {e}"))
    }

    /// 缴获清单（capture_list 臂）：target 缺省当前目标。
    pub fn capture_list(&self, target_id: Option<&str>) -> Result<serde_json::Value, String> {
        let (tid, _t) = self.resolve_target_anchor(target_id)?;
        let p = self.require_data_dir()?;
        let (items, notes) = CaptureStore::list(&p.captures_dir());
        let items: Vec<serde_json::Value> = items
            .iter()
            .filter(|c| c.target_id == tid)
            .map(|c| serde_json::to_value(c).unwrap_or(serde_json::Value::Null))
            .collect();
        Ok(serde_json::json!({
            "target_id": tid,
            "count": items.len(),
            "items": items,
            "notes": notes,
        }))
    }

    /// 缴获确认转入口（capture_confirm 臂）：capture（stored 态）→ 建
    /// Entry(origin=capture, origin_ref=capture_id) + capture 转 confirmed。
    /// url 必填（缴获是证据，入口是行动句柄——转换时操作员点名入口地址）；
    /// title 缺省 = 缴获名；kind 缺省 entry。重复确认诚实拒（一缴获一入口
    /// ——重复入册请重新 capture_add）。
    #[allow(clippy::too_many_arguments)]
    pub fn capture_confirm(
        &self,
        capture_id: &str,
        url: &str,
        kind: Option<&str>,
        title: Option<&str>,
        method: Option<&str>,
        headers: BTreeMap<String, String>,
        body_template: Option<&str>,
        trigger_template: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let url = Self::check_entry_text("url", url, 512)?;
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return Err(format!("url 必须是 http(s) 形态: {url}"));
        }
        let mut c = CaptureStore::load(&p.captures_dir(), capture_id)?
            .ok_or_else(|| format!("缴获不存在: {capture_id}"))?;
        if c.status == capture_status::CONFIRMED {
            return Err(format!(
                "缴获已确认转入口（{capture_id} → {}）——一缴获一入口，重复入册请重新 capture_add",
                c.confirmed_entry_id.as_deref().unwrap_or("?")
            ));
        }
        let kind = kind.unwrap_or(entry_kind::ENTRY);
        if !entry_kind::ALL.contains(&kind) {
            return Err(format!("未知入口形态: {kind}（允许 entry|backdoor）"));
        }
        let title = match title {
            Some(t) => Self::check_entry_text("title", t, 128)?,
            None => c.name.clone(),
        };
        let method = http_client::normalize_method(method.unwrap_or("GET"))?;
        let body_template = body_template.unwrap_or("").to_string();
        let probe_fp = Entry::probe_fingerprint(&url, &method, &body_template);
        let now = now_ms();
        let entry = Entry {
            schema_version: SCHEMA_VERSION,
            entry_id: new_id("ent"),
            target_id: c.target_id.clone(),
            kind: kind.to_string(),
            title,
            url,
            method,
            headers,
            body_template,
            trigger_template: trigger_template.unwrap_or("").to_string(),
            probe: EntryProbe::default(),
            probe_fp,
            notes: Vec::new(),
            claimed: false,
            origin: entry_origin::CAPTURE.to_string(),
            origin_ref: Some(c.capture_id.clone()),
            created_ms: now,
            updated_ms: now,
        };
        EntryStore::save(&p.entries_dir(), &entry)?;
        c.status = capture_status::CONFIRMED.to_string();
        c.confirmed_entry_id = Some(entry.entry_id.clone());
        CaptureStore::update(&p.captures_dir(), &c)?;
        Ok(serde_json::json!({
            "capture_id": capture_id,
            "entry": entry.project(),
        }))
    }

    /// 目标语境段（研判提示词回灌——机械渲染零 LLM）：当前目标 + 入口清单
    /// 摘要（created 降序帽 8）+ 缴获摘要（created 降序帽 8）。数据目录缺
    /// 席（内存态引擎）= 空段（提示词零增量）。
    pub fn render_target_context(&self) -> String {
        let Ok(p) = self.require_data_dir() else {
            return String::new();
        };
        let tid = self.current_target.lock().clone();
        let (entries, _) = EntryStore::list(&p.entries_dir());
        let entries: Vec<&Entry> = entries.iter().filter(|e| e.target_id == tid).collect();
        let (captures, _) = CaptureStore::list(&p.captures_dir());
        let captures: Vec<&Capture> = captures.iter().filter(|c| c.target_id == tid).collect();
        let targets = self.targets.lock();
        let name = targets
            .by_id(&tid)
            .map(|t| t.name.clone())
            .unwrap_or_else(|| tid.clone());
        let mut s = String::new();
        s.push_str(&format!("当前目标: {name}（{tid}）\n"));
        if !entries.is_empty() {
            s.push_str(&format!("入口清单（{}，新在前，至多 8）:\n", entries.len()));
            for e in entries.iter().rev().take(8) {
                s.push_str(&format!(
                    "- [{}] {} {} {}{}\n",
                    e.kind,
                    e.title,
                    e.method,
                    e.url,
                    if e.claimed { "（已认领）" } else { "" }
                ));
            }
        }
        if !captures.is_empty() {
            s.push_str(&format!(
                "缴获摘要（{}，新在前，至多 8）:\n",
                captures.len()
            ));
            for c in captures.iter().rev().take(8) {
                s.push_str(&format!(
                    "- [{}] {}（{}）{}\n",
                    c.kind,
                    c.name,
                    c.status,
                    c.note.as_deref().unwrap_or("")
                ));
            }
        }
        s
    }

    // -----------------------------------------------------------------------
    // 得分物与提交通道（批次 D——flag 台账/提交/重试帽 + 通道配置/自检 +
    // 规则试跑/调优统计）
    // -----------------------------------------------------------------------

    /// 收割登记（flag_add 臂）：得分物入台账（pending 态）。同目标同内容
    /// 去重（重复收割是注记场景不是新条目——一条 flag 一个身份）；零网络
    /// 零调度——不受赛后闸（赛后复盘补录台账是设计内场景）。
    pub fn flag_add(
        &self,
        target_id: Option<&str>,
        content: &str,
        round: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        let content = Self::check_entry_text("content", content, FLAG_CONTENT_CHARS_CAP)?;
        let round = match round {
            Some(r) if !r.trim().is_empty() => Some(Self::check_entry_text("round", r, 32)?),
            _ => None,
        };
        let (tid, _t) = self.resolve_target_anchor(target_id)?;
        let p = self.require_data_dir()?;
        let (existing, _notes) = FlagStore::list(&p.flags_dir());
        if let Some(dup) = existing
            .iter()
            .find(|f| f.target_id == tid && f.content == content)
        {
            return Err(format!(
                "该目标已登记同内容得分物（{}）——重复收割请对原条目注记，不另立新条",
                dup.flag_id
            ));
        }
        let now = now_ms();
        let flag = crate::model::Flag {
            schema_version: SCHEMA_VERSION,
            flag_id: new_id("flg"),
            target_id: tid,
            content,
            state: flag_state::PENDING.to_string(),
            attempts: 0,
            last_error: None,
            channel_at_ms: None,
            round,
            first_seen_ms: now,
            updated_ms: now,
        };
        FlagStore::save(&p.flags_dir(), &flag)?;
        Ok(flag.project())
    }

    /// 得分物台账（flag_list 臂）：target 缺省 = 全目标；按状态计数汇总。
    /// 读面——不受赛后闸。
    pub fn flag_list(&self, target_id: Option<&str>) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let tid = match target_id {
            Some(t) => Some(self.resolve_target_anchor(Some(t))?.0),
            None => None,
        };
        let (flags, notes) = FlagStore::list(&p.flags_dir());
        let mut counts: BTreeMap<&str, u64> = BTreeMap::new();
        let items: Vec<serde_json::Value> = flags
            .iter()
            .filter(|f| tid.as_deref().is_none_or(|t| f.target_id == t))
            .map(|f| {
                *counts.entry(f.state.as_str()).or_insert(0) += 1;
                f.project()
            })
            .collect();
        Ok(serde_json::json!({
            "flags": items,
            "counts": counts,
            "notes": notes,
        }))
    }

    /// 提交（flag_submit 臂）：显式 flag_ids（pending|failed——failed 是
    /// 重试帽耗尽条目的人工重提）或缺省 = 当前目标全部 pending 条目
    /// （「pending 一键」；submitted = 平台已收单不重复提交）。
    /// 罩 estop（入口 + 逐项前置——半途置位返回已完成部分，剩余条目停台账）
    /// 与赛后闸（提交 = 调度类网络动作）。凭据别名在场 → 先取原文（一次
    /// 取回全批共用；失败整批诚实拒——拿不到 token 提交出去的是占位符
    /// 文本）。提交语义：任何 HTTP 响应 = 平台收单 → submitted（裁定归
    /// 平台，accepted/rejected 人工回填）；传输失败 → attempts+1，帽
    /// {FLAG_ATTEMPTS_CAP} 耗尽 → failed 终态 + key_event。串行逐条提交
    /// （计划 D1 并发帽 ≤4 的保守形态——estop 逐项停车语义在此形态下最简）。
    pub fn flag_submit(&self, flag_ids: Option<&[String]>) -> Result<serde_json::Value, String> {
        self.require_data_dir()?;
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再提交".to_string());
        }
        self.ensure_match_live()?;
        let p = self.require_data_dir()?;
        let channel = ChannelStore::load(&p.channel_file())?;
        if channel.url.trim().is_empty() {
            return Err("提交通道未配置——先 channel_set 配置提交地址".to_string());
        }
        let (all, notes) = FlagStore::list(&p.flags_dir());
        // 可提交面：pending（未收单）+ failed（重试帽耗尽的传输失败——显式
        // 点名可再试，人工判断网络恢复后的重提是操作员意志）。submitted
        // = 平台已收单，不重复提交（重复提交在部分平台吃罚分；真要重提
        // 是人工回填场景）；accepted/rejected 终态同理拒。
        let submittable = |f: &crate::model::Flag| {
            matches!(f.state.as_str(), flag_state::PENDING | flag_state::FAILED)
        };
        // 缺省批 = 当前目标全部 pending（计划 §web_flag：批量提交「pending
        // 一键」——已收单条目与帽耗尽条目都不自动带）。
        let batch: Vec<crate::model::Flag> = match flag_ids {
            Some(ids) => {
                let mut out = Vec::new();
                for id in ids {
                    let f = all
                        .iter()
                        .find(|f| &f.flag_id == id)
                        .ok_or_else(|| format!("得分物不存在: {id}"))?;
                    if !submittable(f) {
                        return Err(format!(
                            "得分物 {} 不可提交（state={}——平台已收单或已终态条目不重复提交）",
                            f.flag_id, f.state
                        ));
                    }
                    out.push(f.clone());
                }
                out
            }
            None => {
                let (tid, _t) = self.resolve_target_anchor(None)?;
                all.into_iter()
                    .filter(|f| f.target_id == tid && f.state == flag_state::PENDING)
                    .collect()
            }
        };
        if batch.is_empty() {
            return Ok(serde_json::json!({
                "submitted": 0, "failed": 0, "parked": false, "items": [],
                "note": "无可提交条目（当前目标无 pending 得分物——平台已收单/终态/重试帽耗尽条目不自动带；帽耗尽条目可显式点名 flag_ids 重试）",
            }));
        }
        // 凭据取回放在批次确定之后——空批不花 vault 往返，也不让「凭据
        // 问题」掩盖「无可提交条目」（两个都是诚实结论，先到的那个该是
        // 更根本的那个）。
        let token = if channel.vault_alias.is_empty() {
            None
        } else {
            Some(
                crate::vault::host_secret_get(self.host, &channel.vault_alias)
                    .map_err(|e| e.message(&channel.vault_alias))?,
            )
        };
        let total_ms = channel.effective_timeout_secs() * 1000;
        let mut items = Vec::new();
        let mut ok_n = 0u32;
        let mut fail_n = 0u32;
        let mut parked = false;
        for mut f in batch {
            // 逐项前置停车（estop 半途置位 → 已提交的不撤回，剩余停台账）。
            if self.estop.load(Ordering::SeqCst) {
                parked = true;
                break;
            }
            let tid = f.target_id.clone();
            let url = channel.render_url(&f.content, &tid, token.as_deref());
            let body = channel.render_body(&f.content, &tid, token.as_deref());
            let body_opt = if body.is_empty() {
                None
            } else {
                Some(body.as_str())
            };
            match http_client::execute(
                &channel.method,
                &url,
                &channel.headers,
                body_opt,
                http_client::CONNECT_TIMEOUT_MS,
                total_ms,
            ) {
                Ok(resp) => {
                    f.state = flag_state::SUBMITTED.to_string();
                    f.last_error = None;
                    f.channel_at_ms = Some(now_ms());
                    f.updated_ms = now_ms();
                    ok_n += 1;
                    let payload = serde_json::json!({
                        "flag_id": f.flag_id, "target_id": tid, "http_code": resp.code,
                    });
                    self.key_event(event_type::FLAG_SUBMITTED, Some(tid.as_str()), payload);
                    items.push(serde_json::json!({
                        "flag_id": f.flag_id, "state": f.state, "http_code": resp.code,
                    }));
                }
                Err(reason) => {
                    f.attempts += 1;
                    f.last_error = Some(reason.clone());
                    f.updated_ms = now_ms();
                    if f.attempts >= FLAG_ATTEMPTS_CAP {
                        f.state = flag_state::FAILED.to_string();
                        let payload = serde_json::json!({
                            "flag_id": f.flag_id, "target_id": tid,
                            "attempts": f.attempts, "reason": reason,
                        });
                        self.key_event(event_type::FLAG_SUBMIT_FAILED, Some(tid.as_str()), payload);
                    }
                    fail_n += 1;
                    items.push(serde_json::json!({
                        "flag_id": f.flag_id, "state": f.state, "attempts": f.attempts,
                        "error": reason,
                    }));
                }
            }
            FlagStore::save(&p.flags_dir(), &f)?;
        }
        Ok(serde_json::json!({
            "submitted": ok_n, "failed": fail_n, "parked": parked, "items": items, "notes": notes,
        }))
    }

    /// 提交通道读取（channel_get 臂）：缺席 = 缺省档（未配置——url 空是
    /// 「未配置」的单一形态）。读面——不受赛后闸。
    pub fn channel_get(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let ch = ChannelStore::load(&p.channel_file())?;
        let mut v = serde_json::to_value(&ch).map_err(|e| format!("通道序列化失败: {e}"))?;
        v["effective_timeout_secs"] = serde_json::json!(ch.effective_timeout_secs());
        v["configured"] = serde_json::json!(!ch.url.trim().is_empty());
        Ok(serde_json::json!({ "channel": v }))
    }

    /// 试提交自检核心（channel_test/channel_set 共用）：金丝雀内容
    /// `GOUCHEN_SELFCHECK_<ts>` 渲染模板真发一单——平台收单 = ok；传输
    /// 失败 = ok=false（注记原因）。试提交不碰 flag 台账（金丝雀不是
    /// 得分物）；凭据取回失败 = ok=false 注记（自检的职责就是暴露通道
    /// 问题，不硬炸）。
    fn channel_selfcheck(&self, ch: &SubmitChannel) -> serde_json::Value {
        let token = if ch.vault_alias.is_empty() {
            None
        } else {
            match crate::vault::host_secret_get(self.host, &ch.vault_alias) {
                Ok(t) => Some(t),
                Err(e) => {
                    return serde_json::json!({
                        "ok": false,
                        "note": e.message(&ch.vault_alias),
                    });
                }
            }
        };
        let canary = format!("GOUCHEN_SELFCHECK_{}", now_ms());
        let url = ch.render_url(&canary, "selfcheck", token.as_deref());
        let body = ch.render_body(&canary, "selfcheck", token.as_deref());
        let body_opt = if body.is_empty() {
            None
        } else {
            Some(body.as_str())
        };
        match http_client::execute(
            &ch.method,
            &url,
            &ch.headers,
            body_opt,
            http_client::CONNECT_TIMEOUT_MS,
            ch.effective_timeout_secs() * 1000,
        ) {
            Ok(resp) => serde_json::json!({
                "ok": true,
                "http_code": resp.code,
                "latency_ms": resp.latency_ms,
                "note": format!("平台收单 HTTP {}（{} ms）——金丝雀非得分物，台账未动", resp.code, resp.latency_ms),
            }),
            Err(e) => serde_json::json!({ "ok": false, "note": e }),
        }
    }

    /// 试提交自检（channel_test 臂）：罩 estop 与赛后闸（真网络动作）；
    /// 自检结论写回通道配置（selfcheck_* 三字段——操作员配置面板消费）。
    pub fn channel_test(&self) -> Result<serde_json::Value, String> {
        self.require_data_dir()?;
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再自检".to_string());
        }
        self.ensure_match_live()?;
        let p = self.require_data_dir()?;
        let mut ch = ChannelStore::load(&p.channel_file())?;
        if ch.url.trim().is_empty() {
            return Err("提交通道未配置——先 channel_set 配置提交地址".to_string());
        }
        let report = self.channel_selfcheck(&ch);
        ch.selfcheck_ok = report.get("ok").and_then(|v| v.as_bool());
        ch.selfcheck_at_ms = Some(now_ms());
        ch.selfcheck_note = report
            .get("note")
            .and_then(|v| v.as_str())
            .map(String::from);
        ch.updated_ms = now_ms();
        ChannelStore::save(&p.channel_file(), &ch)?;
        Ok(
            serde_json::json!({ "tested": true, "report": report, "channel": serde_json::to_value(&ch).map_err(|e| format!("通道序列化失败: {e}"))? }),
        )
    }

    /// 提交通道配置（channel_set 臂）：url 空 = 清除配置（回缺省档）；
    /// body_template 与 url 至少一处必须带 {flag} 占位符（否则提交体永远
    /// 不带得分物——配置面 loud 拦，不等到提交现场）；vault 别名强制本
    /// 插件命名空间前缀；timeout 0 = 缺省、帽 {CHANNEL_TIMEOUT_SECS_CAP}。
    /// 配置变更即重置自检史（旧自检结论对新配置不作数）；selfcheck_submit
    /// = 顺手自检（罩 estop/赛后闸——真网络动作）。通道配置写本身不受
    /// 赛后闸（赛前备赛配置通道是设计内场景）。
    #[allow(clippy::too_many_arguments)]
    pub fn channel_set(
        &self,
        url: &str,
        method: Option<&str>,
        headers: BTreeMap<String, String>,
        body_template: &str,
        vault_alias: &str,
        timeout_secs: u64,
        selfcheck_submit: bool,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let mut ch = ChannelStore::load(&p.channel_file())?;
        let url = url.trim().to_string();
        if !url.is_empty() {
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Err(format!("url 必须是 http(s) 形态（空 = 清除配置）: {url}"));
            }
            if url.chars().count() > 512 {
                return Err("url 超帽（≤512 字符）".to_string());
            }
            if !url.contains("{flag}") && !body_template.contains("{flag}") {
                return Err(
                    "提交通道必须带 {flag} 占位符（url 或 body_template 至少一处——否则提交体不带得分物）"
                        .to_string(),
                );
            }
        }
        let method = match method {
            Some(m) if !m.trim().is_empty() => http_client::normalize_method(m)?,
            _ => SubmitChannel::default_channel().method,
        };
        if headers.len() > ENTRY_HEADERS_CAP {
            return Err(format!("headers 键数超帽（≤{ENTRY_HEADERS_CAP}）"));
        }
        if body_template.chars().count() > crate::model::CHANNEL_BODY_CHARS_CAP {
            return Err(format!(
                "body_template 超帽（≤{} 字符）",
                crate::model::CHANNEL_BODY_CHARS_CAP
            ));
        }
        let vault_alias = vault_alias.trim().to_string();
        if !vault_alias.is_empty() && !crate::vault::alias_valid(&vault_alias) {
            return Err(format!(
                "vault 别名必须带本插件命名空间前缀 {}",
                crate::vault::ALIAS_PREFIX
            ));
        }
        if timeout_secs > crate::model::CHANNEL_TIMEOUT_SECS_CAP {
            return Err(format!(
                "timeout_secs 超帽（≤{} 秒；0 = 缺省 {} 秒）",
                crate::model::CHANNEL_TIMEOUT_SECS_CAP,
                crate::model::CHANNEL_TIMEOUT_SECS_DEFAULT
            ));
        }
        let url_cleared = url.is_empty();
        ch.url = url;
        ch.method = method;
        ch.headers = headers;
        ch.body_template = body_template.to_string();
        ch.vault_alias = vault_alias;
        ch.timeout_secs = timeout_secs;
        ch.selfcheck_ok = None;
        ch.selfcheck_at_ms = None;
        ch.selfcheck_note = None;
        ch.updated_ms = now_ms();
        ChannelStore::save(&p.channel_file(), &ch)?;
        let mut result = serde_json::json!({
            "saved": true,
            "channel": serde_json::to_value(&ch).map_err(|e| format!("通道序列化失败: {e}"))?,
        });
        if selfcheck_submit {
            if url_cleared {
                // 清配置无可自检——不拿空 url 真发（会往刚清掉的配置上
                // 写一条「url 非法」的失败自检史）。
                result["selfcheck_blocked"] =
                    serde_json::json!("自检未执行（url 空 = 清除配置，无可自检通道）");
            } else if self.estop.load(Ordering::SeqCst) || self.ensure_match_live().is_err() {
                // 自检闸（estop/赛后）罩在网络动作上——配置写已完成，自检被闸
                // 拒时 saved=true + selfcheck_blocked 诚实注记（不吞配置）。
                result["selfcheck_blocked"] = serde_json::json!(
                    "自检未执行（急停冻结或赛后边界——配置已保存，单独 channel_test 补测）"
                );
            } else {
                let report = self.channel_selfcheck(&ch);
                // 自检结论写回（与 channel_test 同一段落账）。
                let mut ch2 = ChannelStore::load(&p.channel_file())?;
                ch2.selfcheck_ok = report.get("ok").and_then(|v| v.as_bool());
                ch2.selfcheck_at_ms = Some(now_ms());
                ch2.selfcheck_note = report
                    .get("note")
                    .and_then(|v| v.as_str())
                    .map(String::from);
                ch2.updated_ms = now_ms();
                ChannelStore::save(&p.channel_file(), &ch2)?;
                result["selfcheck"] = report;
            }
        }
        Ok(result)
    }

    /// 规则试跑（rule_test 臂）：sample 文本过规则集报命中——不落议题不落
    /// 扫描记录（试跑是调参探针不是工作产物）。rules_json 缺席 = 当前合并
    /// 集（默认档案解析——反馈调优后的生效面）；在场 = 单文件草案（同一
    /// 解析器同一校验面——草案过不了 parse 就在试跑现场暴露）。rel 用占位
    /// 名（path_prefix 规则以该名试配——试跑样本无真实路径语境，诚实注记）。
    pub fn rule_test(
        &self,
        rules_json: Option<&str>,
        sample: &str,
    ) -> Result<serde_json::Value, String> {
        if sample.chars().count() > crate::model::RULE_TEST_SAMPLE_CHARS_CAP {
            return Err(format!(
                "sample 超帽（≤{} 字符——试跑样本是片段不是整站镜像）",
                crate::model::RULE_TEST_SAMPLE_CHARS_CAP
            ));
        }
        let rules = match rules_json {
            Some(raw) if !raw.trim().is_empty() => {
                if raw.chars().count() > crate::model::RULE_TEST_DRAFT_CHARS_CAP {
                    return Err(format!(
                        "rules_json 超帽（≤{} 字符）",
                        crate::model::RULE_TEST_DRAFT_CHARS_CAP
                    ));
                }
                let file = parse_rule_file(raw, "rule_test")?;
                merge(&[("rule_test".to_string(), file)])?
            }
            _ => self.attack_web_rules()?,
        };
        let md5 = crate::model::md5_hex(sample.as_bytes());
        let rel = "rule_test/sample.txt";
        let mut hits = Vec::new();
        for c in &rules.compiled {
            if c.hits(rel, &md5, sample) {
                let evidence = c
                    .first_hit_evidence(sample, 80)
                    .map(|(line, snippet)| serde_json::json!({ "line": line, "snippet": snippet }));
                hits.push(serde_json::json!({
                    "rule_id": c.rule.id,
                    "layer": c.rule.layer,
                    "suggestion": c.rule.suggestion,
                    "evidence": evidence,
                }));
            }
        }
        Ok(serde_json::json!({
            "total_rules": rules.compiled.len(),
            "hit_count": hits.len(),
            "hits": hits,
            "sample_md5": md5,
            "source": if rules_json.map(|r| !r.trim().is_empty()).unwrap_or(false) {
                "draft"
            } else {
                "current"
            },
        }))
    }

    /// 规则调优统计（rule_stats 臂）：议题库按 rule_id 聚合命中与操作员
    /// 反馈——误报率/加白率的账面（规则增删改的决策输入）。rule_id 缺席 =
    /// 全部规则（有议题史的全部 + 当前合并集零命中规则的补全）。读面——
    /// 不受赛后闸。
    pub fn rule_stats(&self, rule_id: Option<&str>) -> Result<serde_json::Value, String> {
        fn stat_row(rid: &str, layer_name: &str) -> serde_json::Value {
            serde_json::json!({
                "rule_id": rid, "layer": layer_name,
                "issues": 0u64, "hits_total": 0u64,
                "pending": 0u64, "analyzed": 0u64, "whitelisted": 0u64,
                "false_positive": 0u64, "whitelist_feedback": 0u64, "miss_judged": 0u64,
            })
        }
        let rules = self.attack_web_rules()?;
        let issues = self.with_issues(|s| s.all().iter().map(|i| (*i).clone()).collect::<Vec<_>>());
        let mut rows: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        for c in &rules.compiled {
            rows.entry(c.rule.id.clone())
                .or_insert_with(|| stat_row(&c.rule.id, &c.rule.layer));
        }
        for i in &issues {
            let v = rows
                .entry(i.rule_id.clone())
                .or_insert_with(|| stat_row(&i.rule_id, &i.layer));
            v["issues"] = serde_json::json!(v["issues"].as_u64().unwrap_or(0) + 1);
            v["hits_total"] =
                serde_json::json!(v["hits_total"].as_u64().unwrap_or(0) + i.hit_count);
            match i.status.as_str() {
                issue_status::PENDING => {
                    v["pending"] = serde_json::json!(v["pending"].as_u64().unwrap_or(0) + 1)
                }
                issue_status::ANALYZED => {
                    v["analyzed"] = serde_json::json!(v["analyzed"].as_u64().unwrap_or(0) + 1)
                }
                issue_status::WHITELISTED => {
                    v["whitelisted"] = serde_json::json!(v["whitelisted"].as_u64().unwrap_or(0) + 1)
                }
                _ => {}
            }
            if let Some(fb) = &i.feedback {
                match fb.as_str() {
                    crate::model::feedback_kind::FALSE_POSITIVE => {
                        v["false_positive"] =
                            serde_json::json!(v["false_positive"].as_u64().unwrap_or(0) + 1)
                    }
                    crate::model::feedback_kind::WHITELIST => {
                        v["whitelist_feedback"] =
                            serde_json::json!(v["whitelist_feedback"].as_u64().unwrap_or(0) + 1)
                    }
                    crate::model::feedback_kind::MISS_JUDGED => {
                        v["miss_judged"] =
                            serde_json::json!(v["miss_judged"].as_u64().unwrap_or(0) + 1)
                    }
                    _ => {}
                }
            }
        }
        let mut list: Vec<serde_json::Value> = rows.into_values().collect();
        if let Some(rid) = rule_id {
            list.retain(|v| v["rule_id"] == serde_json::json!(rid));
        }
        Ok(serde_json::json!({
            "rules": list,
            "total_issues": issues.len(),
            "ruleset_fingerprint": rules.fingerprint,
        }))
    }

    // -----------------------------------------------------------------------
    // 工具臂支撑（批次 D：judge_context / 反馈三值 / 重研判）
    // -----------------------------------------------------------------------

    /// 重入与重研判共享语境：引擎配置 + 最近扫描锚定的档案（无扫描史 =
    /// 注册表默认解析）+ 四源规则 + 方向提示词 + 扫描根（无扫描史 = 空根
    /// ——相对路径议题读取会诚实失败）。
    fn judge_context(
        &self,
    ) -> Result<(Profile, MergedRules, String, EngineConfig, String), String> {
        let cfg_dir = self.require_config_dir()?;
        let config = EngineConfig::load(cfg_dir)?;
        let runs = self.scans.load_all()?;
        let last = runs.last();
        let profile_id = last.map(|r| r.profile_id.clone());
        let profile = ProfileRegistry::new(cfg_dir).resolve(profile_id.as_deref())?;
        let rules = self.load_rules(&profile.profile_id, face::ATTACK, direction::WEB)?;
        let prompt = self
            .load_direction_prompt(direction::WEB)?
            .unwrap_or_default();
        Ok((
            profile,
            rules,
            prompt,
            config,
            last.map(|r| r.root.clone()).unwrap_or_default(),
        ))
    }

    /// 攻面 web 规则集（默认档案解析——反馈增量的指纹与证据回查消费）。
    fn attack_web_rules(&self) -> Result<MergedRules, String> {
        let cfg = self.require_config_dir()?;
        let profile = ProfileRegistry::new(cfg).resolve(None)?;
        self.load_rules(&profile.profile_id, face::ATTACK, direction::WEB)
    }

    /// 操作员反馈三值落盘（issue_feedback 臂核心）：
    /// - `false_positive`：记录在案（issue.feedback），不改判定链不加规则；
    /// - `whitelist`：状态 → whitelisted + 白名单规则增量（内容指纹键，
    ///   下轮命中即豁免）；
    /// - `miss_judged`：机械恶意结论追加落盘（verdict 改判——研判史追加
    ///   不抹旧）+ 强信号规则增量（下轮直出），状态 pending → analyzed。
    ///
    /// 同值幂等（不重复落增量）；异值诚实拒绝（反馈一次定案）。批量操作
    /// 无部分提交——预检任一 id 不存在或反馈冲突即整批拒绝。
    pub fn apply_operator_feedback(
        &self,
        ids: &[String],
        kind: &str,
        note: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        if !crate::model::feedback_kind::ALL.contains(&kind) {
            return Err(format!(
                "未知反馈类型: {kind}（允许 {:?}）",
                crate::model::feedback_kind::ALL
            ));
        }
        // 预检（原子性——不落半批状态）。
        for id in ids {
            let issue = self.with_issues(|s| s.get(id).cloned());
            let Some(issue) = issue else {
                return Err(format!("议题不存在: {id}（批量无部分提交——整批拒绝）"));
            };
            if let Some(prev) = &issue.feedback
                && prev != kind
            {
                return Err(format!(
                    "议题 {id} 已有最终动作反馈（{prev}）——反馈一次定案，不接受改值"
                ));
            }
        }
        // 变更段全程持研判互斥锁（与 drain / 数据集手术同一把）：漏报改判
        // 的机械结论落盘与事件外溢必须与手术互斥——放在锁外的话，结论文件/
        // 事件行可能写进刚换代的树（末尾的在册复核只护得住议题回写那一笔）。
        // 锁序与 drain 一致（judge_mutex → issues），反馈不取扫描闸，无环。
        let _judge = self.judge_mutex.lock();
        let mut results = Vec::new();
        for id in ids {
            let mut issue = self
                .with_issues(|s| s.get(id).cloned())
                .ok_or_else(|| format!("议题不存在: {id}"))?;
            if issue.feedback.as_deref() == Some(kind) {
                // 同值幂等——不重复落规则增量。
                results.push(serde_json::json!({
                    "issue_id": id, "feedback": kind, "status": issue.status, "idempotent": true,
                }));
                continue;
            }
            match kind {
                crate::model::feedback_kind::FALSE_POSITIVE => { /* 判定链不动 */ }
                crate::model::feedback_kind::WHITELIST => {
                    issue.status = crate::model::issue_status::WHITELISTED.to_string();
                    self.append_feedback(true, &issue.content_md5, None, note)?;
                }
                crate::model::feedback_kind::MISS_JUDGED => {
                    // 机械恶意结论（证据尽力回查——文件可读才带，缺席不带）。
                    let rules = self.attack_web_rules()?;
                    let snippet_cap = EngineConfig::load(self.require_config_dir()?)?
                        .judge
                        .evidence_snippet_cap;
                    let root = self
                        .scan_history()
                        .ok()
                        .and_then(|runs| runs.last().map(|r| r.root.clone()))
                        .unwrap_or_default();
                    let content = std::fs::read_to_string(issue_abs_path(&root, &issue.path)).ok();
                    let evidence = content.as_deref().and_then(|c| {
                        rules
                            .compiled
                            .iter()
                            .find(|r| r.rule.id == issue.rule_id)
                            .and_then(|r| r.first_hit_evidence(c, snippet_cap))
                    });
                    let (fields, meta) = crate::judge::strong_direct(
                        &issue.issue_id,
                        &issue.path,
                        &issue.rule_id,
                        evidence.clone(),
                        "probe",
                        &rules.fingerprint,
                        now_ms(),
                    );
                    // 借内存态运行记录承载落盘（scan_id="feedback"——不落盘
                    // 不入 running 闸；apply_conclusion 复用 pending→analyzed
                    // 转移与研判史追加）。
                    let mut scratch = ScanRun::new("feedback", "");
                    scratch.scan_id = "feedback".to_string();
                    self.apply_conclusion(
                        &mut scratch,
                        &Candidate {
                            issue_id: issue.issue_id.clone(),
                            rel: issue.path.clone(),
                            md5: issue.content_md5.clone(),
                            layer: issue.layer.clone(),
                            rule_id: issue.rule_id.clone(),
                            suggestion: "probe".to_string(),
                            evidence,
                            excerpt: String::new(),
                            excerpt_truncated: false,
                        },
                        fields.core,
                        meta,
                    );
                    issue.status = crate::model::issue_status::ANALYZED.to_string();
                    // 强信号增量的建议处置与机械结论同源（probe——面语义
                    // 词表值；规则解析器要求非白名单规则必须带建议）。
                    self.append_feedback(
                        false,
                        &issue.content_md5,
                        Some("probe".to_string()),
                        note,
                    )?;
                }
                other => return Err(format!("未知反馈类型: {other}")),
            }
            issue.feedback = Some(kind.to_string());
            issue.updated_ms = now_ms();
            // 在册复核（纵深防御——TTL sweep 不取研判锁，回收可与反馈并发；
            // 数据集手术已被外层研判锁整体挡在变更段之外）：replace 是插入
            // 语义，议题若在反馈处理途中出册，不复核会把它回写成幽灵。复核
            // 与回写在同一次持锁内完成（无窗口）。
            let still_registered = self.with_issues_mut(|s| {
                if s.get(&issue.issue_id).is_some() {
                    s.replace(issue.clone()).map(|()| true)
                } else {
                    Ok(false)
                }
            })?;
            if !still_registered {
                return Err(format!(
                    "议题 {id} 反馈处理途中已出册（TTL 老化回收或数据集已换代）——议题侧反馈未落，已写的规则增量保留"
                ));
            }
            results.push(serde_json::json!({
                "issue_id": id, "feedback": kind, "status": issue.status, "idempotent": false,
            }));
        }
        Ok(results)
    }

    /// 议题重研判（issue_rejudge 臂）：失效该内容 MD5 缓存条目 → 重读文件
    /// 复核指纹（已变 = 诚实拒绝——下轮扫描以新指纹重立议题）→ 单候选
    /// drain（真 LLM 或规则直出）→ 返回新结论与统计。estop 置位时诚实拒绝；
    /// 扫描进行中会阻塞到其研判段让出（judge_mutex 串行）。
    ///
    /// **全程持研判互斥锁**（议题查找 → 缓存失效 → drain → 回读结论）：
    /// 缓存失效是写盘副作用——放在锁外的话，数据集手术恰在「查找议题之后、
    /// 进 drain 之前」完成换代，旧树的缓存索引会被写进刚重建的新树；drain
    /// 后的结论回读也会与整树改名相撞。持锁后手术（同把锁）要么整体先于
    /// 本次重研判（议题查不到 → 诚实拒），要么整体晚于它（结论落在旧树）。
    pub fn rejudge_issue(&self, issue_id: &str) -> Result<serde_json::Value, String> {
        self.require_data_dir()?;
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再重研判".to_string());
        }
        // 赛后闸（重研判 = 烧 token 的研判调度——调度自动停罩它）。
        self.ensure_match_live()?;
        let _judge = self.judge_mutex.lock();
        let issue = self
            .with_issues(|s| s.get(issue_id).cloned())
            .ok_or_else(|| format!("议题不存在: {issue_id}"))?;
        let (profile, rules, prompt, config, root) = self.judge_context()?;
        let abs = issue_abs_path(&root, &issue.path);
        let bytes =
            std::fs::read(&abs).map_err(|e| format!("议题文件读取失败 {}: {e}", abs.display()))?;
        let md5 = crate::model::md5_hex(&bytes);
        if md5 != issue.content_md5 {
            return Err(format!(
                "议题文件内容已变（存量指纹 {} ≠ 现读 {md5}）——下轮扫描会以新指纹重立议题，存量议题不重研判",
                issue.content_md5
            ));
        }
        // 先失效缓存（否则 drain 直接命中旧结论，重研判空转）。
        let removed = self.invalidate_cache(&md5)?;
        let content = String::from_utf8_lossy(&bytes).into_owned();
        let candidate = candidate_from_issue(&issue, &rules, &config, &content, md5);
        // 借内存态运行记录承载统计（scan_id="rejudge"——不落盘不入 running 闸）。
        let mut run = ScanRun::new(&profile.profile_id, &root);
        run.scan_id = "rejudge".to_string();
        run.status = crate::model::scan_status::RUNNING.to_string();
        let cancel = std::sync::atomic::AtomicBool::new(false);
        self.judge_drain_locked(
            &mut run,
            &profile,
            &rules,
            &prompt,
            &config,
            vec![candidate],
            &cancel,
        );
        let mut out = serde_json::json!({
            "issue_id": issue_id,
            "cache_invalidated": removed,
            "stats": serde_json::to_value(&run.stats).unwrap_or_default(),
            "notes": run.notes,
        });
        if let Some(rec) = self.analysis_latest(issue_id)? {
            out["analysis"] = serde_json::to_value(rec).map_err(|e| e.to_string())?;
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // 取消与状态投影
    // -----------------------------------------------------------------------

    /// 请求取消扫描（受理即返——worker 在下一个检查点退出）。
    pub fn cancel_scan(&self, scan_id: &str) -> Result<String, String> {
        let slot = self.running.lock();
        match slot.as_ref() {
            Some(rs) if rs.run.scan_id == scan_id => {
                rs.cancel.store(true, Ordering::SeqCst);
                Ok(format!(
                    "取消请求已受理（scan_id={scan_id}）——扫描将在下一检查点停止"
                ))
            }
            Some(rs) => Err(format!(
                "scan_id 不匹配：当前运行中扫描是 {}（请求 {scan_id}）",
                rs.run.scan_id
            )),
            None => Err(format!("无运行中扫描（{scan_id} 不在运行）")),
        }
    }

    /// 单扫描状态投影（running 优先，回落盘上记录）。
    pub fn scan_status(&self, scan_id: &str) -> Result<serde_json::Value, String> {
        if let Some(rs) = self.running.lock().as_ref()
            && rs.run.scan_id == scan_id
        {
            return serde_json::to_value(&rs.run).map_err(|e| e.to_string());
        }
        let all = self.scans.load_all()?;
        all.iter()
            .find(|r| r.scan_id == scan_id)
            .map(|r| serde_json::to_value(r).map_err(|e| e.to_string()))
            .unwrap_or_else(|| Err(format!("扫描记录不存在: {scan_id}")))
    }

    /// 当前运行中扫描（无 = None）。
    pub fn running_snapshot(&self) -> Option<ScanRun> {
        self.running.lock().as_ref().map(|rs| rs.run.clone())
    }

    // -----------------------------------------------------------------------
    // 议题/研判/统计投影（工具臂消费面）
    // -----------------------------------------------------------------------

    pub fn with_issues<R>(&self, f: impl FnOnce(&IssueStore) -> R) -> R {
        f(&self.issues.lock())
    }

    pub fn with_issues_mut<R>(&self, f: impl FnOnce(&mut IssueStore) -> R) -> R {
        f(&mut self.issues.lock())
    }

    pub fn analysis_latest(&self, issue_id: &str) -> Result<Option<AnalysisRecord>, String> {
        self.analyses.latest(issue_id)
    }

    /// 全文研判史读取（issue_get 走 analysis_latest——本 accessor 服务
    /// 审计/导出面，批次二审计导出接线消费）。
    #[allow(dead_code)]
    pub fn analysis_file(
        &self,
        issue_id: &str,
    ) -> Result<Option<crate::model::AnalysisFile>, String> {
        self.analyses.load(issue_id)
    }

    /// 议题反馈的规则增量落盘（issue_feedback 臂消费）。
    pub fn append_feedback(
        &self,
        kind_whitelist: bool,
        md5_hex: &str,
        suggestion: Option<String>,
        note: &str,
    ) -> Result<(), String> {
        let cfg = self.require_config_dir()?;
        let path = cfg
            .join("rules")
            .join(face::ATTACK)
            .join(format!("{}.feedback.json", direction::WEB));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("反馈规则目录创建失败: {e}"))?;
        }
        let rule = feedback_rule(kind_whitelist, md5_hex, suggestion, note);
        append_feedback_rule(&path, rule)
    }

    /// 缓存条目失效（issue_rejudge 前置；返回是否真有条目被删）。
    pub fn invalidate_cache(&self, md5: &str) -> Result<bool, String> {
        let mut cache = self.cache.lock();
        cache.remove(md5)
    }

    /// 今日用量（总览统计卡）。
    pub fn usage_today(&self) -> crate::model::UsageDay {
        self.usage.lock().today()
    }

    /// 结论缓存条目数（总览缓存命中率卡分母）。
    pub fn cache_entries(&self) -> usize {
        self.cache.lock().total_entries()
    }

    /// 最新结论 verdict 分布（总览结论分布卡——每议题取最新一条聚合；
    /// 无结论议题不入表）。
    pub fn verdict_counts(&self) -> BTreeMap<String, u64> {
        let mut m: BTreeMap<String, u64> = BTreeMap::new();
        let ids: Vec<String> = self
            .issues
            .lock()
            .all()
            .iter()
            .map(|i| i.issue_id.clone())
            .collect();
        for id in ids {
            if let Ok(Some(rec)) = self.analyses.latest(&id) {
                *m.entry(rec.fields.core.verdict).or_insert(0) += 1;
            }
        }
        m
    }

    /// 最新结论来源分布（rule / llm / cache——缓存命中率 = cache 占比）。
    pub fn source_counts(&self) -> BTreeMap<String, u64> {
        let mut m: BTreeMap<String, u64> = BTreeMap::new();
        let ids: Vec<String> = self
            .issues
            .lock()
            .all()
            .iter()
            .map(|i| i.issue_id.clone())
            .collect();
        for id in ids {
            if let Ok(Some(rec)) = self.analyses.latest(&id) {
                *m.entry(rec.meta.source).or_insert(0) += 1;
            }
        }
        m
    }

    /// 最近一条扫描记录（总览最近扫描卡；None = 无扫描史）。
    pub fn last_scan_record(&self) -> Option<crate::model::ScanRun> {
        self.scans.load_all().ok().and_then(|v| v.last().cloned())
    }

    /// 装载期注记。
    pub fn notes(&self) -> Vec<String> {
        self.startup_notes.lock().clone()
    }

    /// 全部扫描记录（按 started 升序）。
    pub fn scan_history(&self) -> Result<Vec<ScanRun>, String> {
        self.scans.load_all()
    }

    /// 议题库计数摘要（status 臂投影）。
    pub fn issue_counts(&self) -> BTreeMap<String, u64> {
        let mut m = BTreeMap::new();
        for i in self.issues.lock().all() {
            *m.entry(i.status.clone()).or_insert(0) += 1;
        }
        m
    }

    /// 默认档案的轮次投影（总览轮次卡数据）。
    pub fn round_projection(&self) -> Result<serde_json::Value, String> {
        let cfg = self.require_config_dir()?;
        let profile = ProfileRegistry::new(cfg).resolve(None)?;
        Ok(match &profile.round {
            None => serde_json::json!({ "profile_id": profile.profile_id, "round": null }),
            Some(r) => {
                let now = now_ms();
                serde_json::json!({
                    "profile_id": profile.profile_id,
                    "round": {
                        "current": r.current_round(now),
                        "next_boundary_ms": r.next_boundary_ms(now),
                        "duration_secs": r.duration_secs,
                        "raw_start": r.raw_start,
                    }
                })
            }
        })
    }
}

// ---------------------------------------------------------------------------
// 纯函数辅助
// ---------------------------------------------------------------------------

/// 议题相对路径 → 绝对路径（绝对形态直通；相对形态拼扫描根——空根时
/// 相对路径读取会诚实失败）。
fn issue_abs_path(root: &str, rel: &str) -> PathBuf {
    if rel.starts_with('/') || rel.contains(':') {
        PathBuf::from(rel)
    } else {
        PathBuf::from(root).join(rel)
    }
}

/// 议题 + 内容 → 研判候选（建议/证据从合并规则集按 rule_id 回查；内容
/// 已由调用方复核指纹）。
fn candidate_from_issue(
    issue: &crate::model::Issue,
    rules: &MergedRules,
    config: &EngineConfig,
    content: &str,
    md5: String,
) -> Candidate {
    let rule = rules.compiled.iter().find(|r| r.rule.id == issue.rule_id);
    let (excerpt, excerpt_truncated) = make_excerpt(content, config.judge.excerpt_bytes as usize);
    Candidate {
        issue_id: issue.issue_id.clone(),
        rel: issue.path.clone(),
        md5,
        layer: issue.layer.clone(),
        rule_id: issue.rule_id.clone(),
        suggestion: rule
            .and_then(|r| r.rule.suggestion.clone())
            .unwrap_or_default(),
        evidence: rule
            .and_then(|r| r.first_hit_evidence(content, config.judge.evidence_snippet_cap)),
        excerpt,
        excerpt_truncated,
    }
}

/// 提示词内容截取（字节帽 + 字符边界安全 + 截断注记）。
fn make_excerpt(content: &str, cap_bytes: usize) -> (String, bool) {
    if content.len() <= cap_bytes {
        return (content.to_string(), false);
    }
    let mut end = cap_bytes.min(content.len());
    while end > 0 && !content.is_char_boundary(end) {
        end -= 1;
    }
    (content[..end].to_string(), true)
}

/// 组装进提示词的 excerpt（截断时加诚实注记行）。
fn prompt_excerpt(excerpt: &str, truncated: bool) -> String {
    if truncated {
        format!("{excerpt}\n（内容已按上限截断——研判基于截取部分）")
    } else {
        excerpt.to_string()
    }
}

// ---------------------------------------------------------------------------
// 侦察与服务面探测（批次 B 纯函数支撑）
// ---------------------------------------------------------------------------

/// 探测并发帽（共享开发机纪律——批量网络操作不放大负载）。
const PROBE_CONCURRENCY: usize = 4;
/// 侦察敏感命中帽（单轮快照内——超大命中面截断注记）。
const RECON_SENSITIVE_CAP: usize = 400;
/// diff 展示列表截断（总数权威）。
const RECON_DIFF_DISPLAY_CAP: usize = 100;
/// 敏感 snippet 字符帽（脱敏后的行上下文定位线索）。
const RECON_SNIPPET_CAP: usize = 120;

/// 扫描根解析（start_scan 与 recon_run 共享单一真相源）：档案默认根声明
/// → 归一化 → 白名单（空 = 不限）→ 存在性。
fn resolve_scan_root(profile: &Profile, config: &EngineConfig) -> Result<String, String> {
    let root = profile.scan_root_default.as_deref().ok_or_else(|| {
        format!(
            "档案 {} 未声明 environment.扫描根默认——补档案数据文件后重试",
            profile.profile_id
        )
    })?;
    let root_norm = root.replace('\\', "/");
    if !config.scan.root_whitelist.is_empty() {
        let ok = config.scan.root_whitelist.iter().any(|w| {
            let w = w.replace('\\', "/");
            let w = w.trim_end_matches('/');
            root_norm == w || root_norm.starts_with(&format!("{w}/"))
        });
        if !ok {
            return Err(format!(
                "扫描根 {root_norm} 不在配置白名单内（config.json scan.root_whitelist）"
            ));
        }
    }
    if !PathBuf::from(&root_norm).is_dir() {
        return Err(format!("扫描根不存在或不是目录: {root_norm}"));
    }
    Ok(root_norm)
}

/// 表条目匹配类型域校验（未知类型 = 表损坏——静默不命中是陷阱面）。
fn validate_marker_type(t: &str, ctx: &str) -> Result<(), String> {
    const KNOWN: &[&str] = &[
        marker_match_type::PATH_EQUALS,
        marker_match_type::PATH_CONTAINS,
        marker_match_type::SUFFIX,
        marker_match_type::FILENAME_REGEX,
        marker_match_type::DIR_SEGMENT,
        marker_match_type::CONTENT_REGEX,
        marker_match_type::RESPONSE_HEADER,
    ];
    if !KNOWN.contains(&t) {
        return Err(format!("侦察表匹配类型未知: {t}（{ctx}）"));
    }
    Ok(())
}

fn validate_marker_table(t: &ReconMarkerTable) -> Result<(), String> {
    for m in &t.markers {
        validate_marker_type(&m.match_.type_, &format!("指纹 {} {}", m.kind, m.name))?;
    }
    Ok(())
}

fn validate_sensitive_table(t: &SensitiveTable) -> Result<(), String> {
    const KNOWN_KINDS: &[&str] = &[
        sensitive_kind::CREDENTIAL,
        sensitive_kind::FLAG,
        sensitive_kind::WEBSHELL,
    ];
    for c in &t.checks {
        if !KNOWN_KINDS.contains(&c.kind.as_str()) {
            return Err(format!(
                "检查单类别未知: {}（{}）——表损坏（允许 credential|flag|webshell）",
                c.kind, c.reason
            ));
        }
        validate_marker_type(&c.match_.type_, &format!("检查单 {} {}", c.kind, c.reason))?;
    }
    Ok(())
}

/// 表条目匹配子句求值（recon 面；response_header 不进本函数——调用方
/// 跳过该行；未知类型在表装载期已 loud 拒）。
fn marker_matches(
    m: &crate::model::MarkerMatch,
    rel: &str,
    file_name: &str,
    content: &str,
    re: Option<&Regex>,
) -> bool {
    match m.type_.as_str() {
        marker_match_type::PATH_EQUALS => rel == m.value,
        marker_match_type::PATH_CONTAINS => rel.contains(&m.value),
        marker_match_type::SUFFIX => rel.to_lowercase().ends_with(&m.value.to_lowercase()),
        marker_match_type::FILENAME_REGEX => re.is_some_and(|r| r.is_match(file_name)),
        marker_match_type::DIR_SEGMENT => rel.split('/').any(|seg| seg == m.value),
        marker_match_type::CONTENT_REGEX => re.is_some_and(|r| r.is_match(content)),
        _ => false,
    }
}

/// 敏感内容命中的脱敏截断片段（明文敏感值不进快照——命中段替换 `***`，
/// 保留行上下文定位线索）。
fn masked_snippet(content: &str, re: &Regex, cap_chars: usize) -> Option<String> {
    let m = re.find(content)?;
    let line_start = content[..m.start()].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let line_end = content[m.end()..]
        .find('\n')
        .map(|i| m.end() + i)
        .unwrap_or(content.len());
    let mut line = content[line_start..line_end].to_string();
    let s = m.start() - line_start;
    let e = m.end() - line_start;
    line.replace_range(s..e, "***");
    let mut out = line.trim().to_string();
    if out.chars().count() > cap_chars {
        out = out.chars().take(cap_chars).collect::<String>() + "…";
    }
    Some(out)
}

/// 侦察行走（批次 B）：与扫描 walk 同纪律（BFS 显式排序、不跟符号链接、
/// 排除前缀、文件数帽、单文件帽），产出面不同——file_lines diff 基料 +
/// 指纹/敏感检查单命中。急停不闸（只读分析零 LLM 零外写）。指纹按
/// （kind,name）只记首个证据路径；敏感每文件每检查至多一命中，总量帽内。
fn recon_walk(
    snap: &mut ReconSnapshot,
    profile: &Profile,
    config: &EngineConfig,
    markers: &[crate::model::ReconMarker],
    checks: &[crate::model::SensitiveCheck],
) -> Result<(), String> {
    // 预编译正则（索引对齐；编译失败 loud——种子表损坏的一种）。
    let mut marker_regex: Vec<Option<Regex>> = Vec::with_capacity(markers.len());
    for m in markers {
        marker_regex.push(match m.match_.type_.as_str() {
            marker_match_type::FILENAME_REGEX | marker_match_type::CONTENT_REGEX => Some(
                Regex::new(&m.match_.value)
                    .map_err(|e| format!("指纹标记正则编译失败 [{} {}]: {e}", m.kind, m.name))?,
            ),
            _ => None,
        });
    }
    let mut check_regex: Vec<Option<Regex>> = Vec::with_capacity(checks.len());
    for c in checks {
        check_regex.push(match c.match_.type_.as_str() {
            marker_match_type::FILENAME_REGEX | marker_match_type::CONTENT_REGEX => Some(
                Regex::new(&c.match_.value)
                    .map_err(|e| format!("敏感检查正则编译失败 [{}]: {e}", c.reason))?,
            ),
            _ => None,
        });
    }
    let header_rows = markers
        .iter()
        .filter(|m| m.match_.type_ == marker_match_type::RESPONSE_HEADER)
        .count();
    if header_rows > 0 {
        snap.notes.push(format!(
            "{header_rows} 行 response_header 指标本面跳过（批次 C 入口探活消费）"
        ));
    }
    let mut fp_seen: std::collections::HashSet<(String, String)> = Default::default();
    let mut skipped_too_big = 0usize;
    let mut excluded_count = 0usize;
    let mut noted_symlink = false;
    let mut sensitive_capped = false;
    let mut queue: VecDeque<(PathBuf, u64)> = VecDeque::new();
    queue.push_back((PathBuf::from(&snap.root), 0));
    let root = PathBuf::from(&snap.root);
    'outer: while let Some((dir, depth)) = queue.pop_front() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            snap.notes.push(format!(
                "目录不可读（跳过）: {}",
                crate::model::norm_rel(&dir)
            ));
            continue;
        };
        snap.dirs_seen += 1;
        snap.depth_reached = snap.depth_reached.max(depth);
        let mut entries: Vec<std::fs::DirEntry> = rd.filter_map(|e| e.ok()).collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let Ok(ft) = entry.file_type() else { continue };
            let path = entry.path();
            if ft.is_symlink() {
                if !noted_symlink {
                    snap.notes.push("含符号链接——不跟（安全纪律）".to_string());
                    noted_symlink = true;
                }
                continue;
            }
            if ft.is_dir() {
                queue.push_back((path, depth + 1));
                continue;
            }
            // 文件数帽（0 = 不限）——诚实停（truncated 注记面）。
            if config.scan.max_files > 0 && snap.files_seen >= config.scan.max_files {
                snap.truncated = true;
                snap.notes.push(format!(
                    "文件数帽触顶（{}）——结构摘要不完整（truncated）",
                    config.scan.max_files
                ));
                break 'outer;
            }
            snap.files_seen += 1;
            let rel_full = match path.strip_prefix(&root) {
                Ok(p) => crate::model::norm_rel(p),
                Err(_) => continue,
            };
            if is_excluded(&rel_full, &profile.exclude_prefixes) {
                excluded_count += 1;
                continue;
            }
            let size = entry.metadata().map(|m| m.len()).unwrap_or(u64::MAX);
            if size > config.scan.max_file_bytes {
                skipped_too_big += 1;
                continue;
            }
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(_) => {
                    snap.notes.push(format!("文件不可读（跳过）: {rel_full}"));
                    continue;
                }
            };
            let md5 = crate::model::md5_hex(&bytes);
            snap.file_lines.push(format!("{rel_full}\t{size}\t{md5}"));
            // 指纹/敏感匹配只在文本投影上做（lossy——二进制噪声不炸）。
            let content = String::from_utf8_lossy(&bytes);
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            for (i, m) in markers.iter().enumerate() {
                if m.match_.type_ == marker_match_type::RESPONSE_HEADER {
                    continue;
                }
                let key = (m.kind.clone(), m.name.clone());
                if fp_seen.contains(&key) {
                    continue;
                }
                if marker_matches(
                    &m.match_,
                    &rel_full,
                    file_name,
                    &content,
                    marker_regex[i].as_ref(),
                ) {
                    fp_seen.insert(key);
                    snap.fingerprint.push(FingerprintHit {
                        kind: m.kind.clone(),
                        name: m.name.clone(),
                        evidence: rel_full.clone(),
                    });
                }
            }
            if snap.sensitive.len() < RECON_SENSITIVE_CAP {
                for (i, c) in checks.iter().enumerate() {
                    if !marker_matches(
                        &c.match_,
                        &rel_full,
                        file_name,
                        &content,
                        check_regex[i].as_ref(),
                    ) {
                        continue;
                    }
                    let snippet = match (&c.match_.type_, check_regex[i].as_ref()) {
                        (t, Some(re)) if *t == marker_match_type::CONTENT_REGEX => {
                            masked_snippet(&content, re, RECON_SNIPPET_CAP)
                        }
                        _ => None,
                    };
                    snap.sensitive.push(SensitiveHit {
                        kind: c.kind.clone(),
                        reason: c.reason.clone(),
                        path: rel_full.clone(),
                        snippet,
                    });
                    if snap.sensitive.len() >= RECON_SENSITIVE_CAP {
                        sensitive_capped = true;
                        break;
                    }
                }
            }
        }
    }
    if sensitive_capped {
        snap.notes.push(format!(
            "敏感命中帽触顶（{RECON_SENSITIVE_CAP}）——剩余文件不再过检查单"
        ));
    }
    if skipped_too_big > 0 {
        snap.notes.push(format!(
            "{} 个文件超单文件帽（{}B）跳过——不进结构摘要与检查单",
            skipped_too_big, config.scan.max_file_bytes
        ));
    }
    if excluded_count > 0 {
        snap.notes
            .push(format!("{excluded_count} 个路径命中档案排除前缀跳过"));
    }
    Ok(())
}

/// 快照 diff（file_lines 三集比对，BTreeMap 保序确定性）。行形态
/// `rel\tsize\tmd5`——changed 判定 = 同 rel 整行不同（md5 主判，size 变
/// 必然连带行异）。展示列表截断 RECON_DIFF_DISPLAY_CAP、总数权威。
fn diff_snapshots(baseline: &ReconSnapshot, recon: &ReconSnapshot) -> ReconDiff {
    let parse = |lines: &[String]| -> std::collections::BTreeMap<String, String> {
        lines
            .iter()
            .filter_map(|l| l.split_once('\t'))
            .map(|(rel, rest)| (rel.to_string(), rest.to_string()))
            .collect()
    };
    let base_map = parse(&baseline.file_lines);
    let recon_map = parse(&recon.file_lines);
    let mut d = ReconDiff {
        baseline_id: baseline.recon_id.clone(),
        recon_id: recon.recon_id.clone(),
        baseline_created_ms: baseline.created_ms,
        recon_created_ms: recon.created_ms,
        ..Default::default()
    };
    for (rel, rest) in &recon_map {
        match base_map.get(rel) {
            None => {
                d.added_total += 1;
                if d.added.len() < RECON_DIFF_DISPLAY_CAP {
                    d.added.push(rel.clone());
                }
            }
            Some(prev) if prev != rest => {
                d.changed_total += 1;
                if d.changed.len() < RECON_DIFF_DISPLAY_CAP {
                    d.changed.push(rel.clone());
                }
            }
            Some(_) => {}
        }
    }
    for rel in base_map.keys() {
        if !recon_map.contains_key(rel) {
            d.removed_total += 1;
            if d.removed.len() < RECON_DIFF_DISPLAY_CAP {
                d.removed.push(rel.clone());
            }
        }
    }
    d.tree_changed = d.added_total + d.removed_total + d.changed_total > 0;
    d
}

/// 单端口探测（infallible：失败面全部落 status）。连接 = 分离线程直连 +
/// 预算窗收答案——**不走 TcpStream::connect_timeout**：Windows std 怪癖
/// （rust-lang/rust#79924）使其对一切失败（含拒连）回报 TimedOut，closed
/// 态在该平台不可达；且部分机器形态下 loopback RST 普遍延迟秒级，主路径
/// 会烧满预算还拿不到答案。拒连（RST）= closed（服务明确拒绝）；连接
/// 成功 = open（banner 尽力面）；预算耗尽/其他错误 = filtered（状态不
/// 明）。连接线程分离不参与 join（丢弃型端口 OS 层 ~21s 自灭，有界泄漏，
/// 不拖慢探测轮）。
fn probe_one(ip: std::net::IpAddr, fam: &ProbeFamily, connect_ms: u64, grace_ms: u64) -> ProbeRow {
    let addr = std::net::SocketAddr::new(ip, fam.port);
    let t0 = std::time::Instant::now();
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("gouchen-probe-conn".into())
        .spawn(move || {
            let _ = tx.send(std::net::TcpStream::connect(addr));
        })
        .is_ok();
    let (status, banner) = if spawned {
        match rx.recv_timeout(std::time::Duration::from_millis(connect_ms.max(1))) {
            Ok(Ok(stream)) => {
                let latency = t0.elapsed().as_millis() as u64;
                let banner = if fam.banner {
                    read_banner(stream, grace_ms)
                } else {
                    None
                };
                return ProbeRow {
                    port: fam.port,
                    service: fam.service.clone(),
                    status: probe_status::OPEN.to_string(),
                    banner,
                    latency_ms: latency,
                };
            }
            Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                (probe_status::CLOSED, None)
            }
            _ => (probe_status::FILTERED, None),
        }
    } else {
        (probe_status::FILTERED, None)
    };
    let latency = t0.elapsed().as_millis() as u64;
    ProbeRow {
        port: fam.port,
        service: fam.service.clone(),
        status: status.to_string(),
        banner,
        latency_ms: latency,
    }
}

/// banner 尽力抓取（connect 后首包 ≤512B printable 前缀；grace 超时/EOF/
/// 静默 = None——banner 是尽力面不是承诺）。
fn read_banner(mut stream: std::net::TcpStream, grace_ms: u64) -> Option<String> {
    use std::io::Read as _;
    stream
        .set_read_timeout(Some(std::time::Duration::from_millis(grace_ms)))
        .ok()?;
    let mut buf = [0u8; 512];
    let n = stream.read(&mut buf).ok()?;
    if n == 0 {
        return None;
    }
    let printable_end = buf[..n]
        .iter()
        .position(|b| !(b.is_ascii_graphic() || b.is_ascii_whitespace()))
        .unwrap_or(n);
    let s = String::from_utf8_lossy(&buf[..printable_end])
        .trim()
        .to_string();
    if s.is_empty() { None } else { Some(s) }
}

// ---------------------------------------------------------------------------
// 数据集手术支撑（批次二 D5）
// ---------------------------------------------------------------------------

/// 数据集手术占位句柄（`Engine::begin_surgery` 签发）：存活期 = 扫描互斥
/// 闸被占 + 研判段互斥锁被持；drop 自动还闸（早退/错误路径不漏闸）。
struct SurgeryGuard<'a> {
    scanning: &'a AtomicBool,
    _judge: parking_lot::MutexGuard<'a, ()>,
}

impl Drop for SurgeryGuard<'_> {
    fn drop(&mut self) {
        self.scanning.store(false, Ordering::SeqCst);
    }
}

/// 议题装载注记（启动与数据集手术共用）：破损议题文件跳过是诚实降级，
/// 必须在 notes 可见面留痕——否则议题静默少条无从排查。
fn issue_load_notes(store: &IssueStore) -> Vec<String> {
    store
        .corrupt
        .iter()
        .map(|c| format!("议题文件破损（已跳过，修复后重启装载）: {c}"))
        .collect()
}

/// 目录树内是否有文件（只有空目录骨架 = 处女树，无赛季数据）。不跟
/// 符号链接（按文件计——非处女）。
fn tree_has_files(dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return false;
    };
    for entry in rd.flatten() {
        match entry.file_type() {
            Ok(ft) if ft.is_dir() => {
                if tree_has_files(&entry.path()) {
                    return true;
                }
            }
            _ => return true,
        }
    }
    false
}

/// 归档槽位名：起始 unix 毫秒，同毫秒已有槽位则顺延到首个空位——槽位名
/// 唯一且随创建序严格递增（定宽毫秒字串：字典序 = 时间序，dataset_clear
/// 按此裁最旧；连续两次开赛不撞槽）。
fn next_archive_slot(archives: &Path, now: u64) -> u64 {
    let mut stamp = now;
    while archives.join(stamp.to_string()).exists() {
        stamp += 1;
    }
    stamp
}

/// 目录级删除/改名的瞬时占用重试（Windows AV/索引器在手的新文件句柄是
/// 常态不是异常）：有界重试后仍失败如实返回最后一个错误。
fn fs_retry(mut op: impl FnMut() -> std::io::Result<()>) -> std::io::Result<()> {
    const ATTEMPTS: usize = 5;
    for attempt in 1..=ATTEMPTS {
        match op() {
            Ok(()) => return Ok(()),
            Err(_) if attempt < ATTEMPTS => {
                std::thread::sleep(std::time::Duration::from_millis(40));
            }
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("重试耗尽"))
}
#[cfg(test)]
mod tests;
