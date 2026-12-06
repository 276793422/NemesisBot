//! 核心数据模型——目标 / 议题 / 研判 / 扫描四实体 + 研判九字段。
//!
//! 零赛制假设（§3.1）：实体是中性建模，赛制语义全部在档案数据文件里，
//! 引擎按键消费不硬编码枚举。双翼分面字段：`face`（attack/defense，默认
//! attack）+ `direction`（默认 web）+ 可选 `origin_face`（跨面升格缝，
//! P1 只立字段不接线）。各实体落盘带 `schema_version`（收口记录 #21）——
//! 跨批次演进后旧数据集（赛后归档）仍可读。

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// 实体 schema 版本（结构变更 bump；读取端按版本诚实降级或拒绝）。
pub const SCHEMA_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// 词表常量（引擎内部语义；非赛制枚举——赛制语义在数据文件）
// ---------------------------------------------------------------------------

pub mod face {
    pub const ATTACK: &str = "attack";
    /// 防守翼面（批次四点亮——字段已立、引擎 P1 只装配 attack 臂）。
    #[allow(dead_code)]
    pub const DEFENSE: &str = "defense";
    #[allow(dead_code)]
    pub const ALL: [&str; 2] = [ATTACK, DEFENSE];
}

/// 方向词表（P1 只有 web；未来方向纯增量）。
pub mod direction {
    pub const WEB: &str = "web";
}

pub mod verdict {
    pub const MALICIOUS: &str = "malicious";
    pub const SUSPICIOUS: &str = "suspicious";
    pub const BENIGN: &str = "benign";
    pub const UNKNOWN: &str = "unknown";
    /// 词表完备性锚点（校验面/批次二得分语义面消费）。
    #[allow(dead_code)]
    pub const ALL: [&str; 4] = [MALICIOUS, SUSPICIOUS, BENIGN, UNKNOWN];
}

pub mod issue_status {
    /// 待研判。
    pub const PENDING: &str = "pending";
    /// 已研判（有结论）。
    pub const ANALYZED: &str = "analyzed";
    /// 白名单豁免（加白后新命中不再立议题；存量议题标此态）。
    pub const WHITELISTED: &str = "whitelisted";
}

pub mod feedback_kind {
    /// 误报标记（记录在案，不改判定链）。
    pub const FALSE_POSITIVE: &str = "false_positive";
    /// 豁免加白（内容指纹进白名单规则增量，下轮命中即豁免）。
    pub const WHITELIST: &str = "whitelist";
    /// 漏报改判（verdict 改判恶意 + 指纹进强信号增量，下轮直出）。
    pub const MISS_JUDGED: &str = "miss_judged";
    pub const ALL: [&str; 3] = [FALSE_POSITIVE, WHITELIST, MISS_JUDGED];
}

pub mod scan_status {
    pub const RUNNING: &str = "running";
    pub const COMPLETED: &str = "completed";
    pub const CANCELLED: &str = "cancelled";
    /// 重启/异常时仍在 running 的记录，装载 sweep 补记为中断。
    pub const INTERRUPTED: &str = "interrupted";
    /// 文件数帽触顶诚实停（批次二前无续扫——重扫走 MD5 缓存低成本）。
    pub const CAPPED: &str = "capped";
}

/// 研判来源（meta.source；区分 rule / llm / cache，收口记录 #23）。
pub mod source_kind {
    /// 强信号规则机械直出。
    pub const RULE: &str = "rule";
    /// LLM 研判。
    pub const LLM: &str = "llm";
    /// 同内容+同规则版本结论缓存复用。
    pub const CACHE: &str = "cache";
}

/// 目标生命周期词表（批次二接线；removed = 软删留档）。
pub mod target_status {
    pub const ACTIVE: &str = "active";
    pub const DISABLED: &str = "disabled";
    pub const REMOVED: &str = "removed";
    pub const ALL: [&str; 3] = [ACTIVE, DISABLED, REMOVED];
}

/// 数据集状态词表（批次二 D5；idle=首装未开赛 / live=赛中 / archived=赛后）。
pub mod dataset_state {
    pub const IDLE: &str = "idle";
    pub const LIVE: &str = "live";
    pub const ARCHIVED: &str = "archived";
}

/// 关键事件词表（D2 事件文件面首批；reset/flag 三枚批次 B/D 消费）。
pub mod event_type {
    /// 研判新近确认恶意：本次结论 malicious 且该议题**最近一次在史结论不是
    /// malicious**时触发——覆盖首次结论（pending→analyzed）、重研判翻判
    /// （benign/suspicious→malicious）、漏报改判（反馈触发）三条路径；重扫
    /// 直出、缓存复用、同判重研判不重发（重扫噪音闸）。一议题可多次触发
    /// （翻判回恶意 = 对操作员是新闻），payload.source 标结论来源。
    pub const JUDGE_CONFIRMED: &str = "judge.confirmed";
    /// 重置疑似（侦察基线 diff 触发——批次 B 接线）。
    pub const TARGET_RESET_SUSPECTED: &str = "target.reset_suspected";
    /// 提交失败重试耗尽（批次 D 接线）。
    pub const FLAG_SUBMIT_FAILED: &str = "flag.submit_failed";
    /// 提交成功（批次 D 接线——台账实时性）。
    pub const FLAG_SUBMITTED: &str = "flag.submitted";
}

/// 本机目标 id（扫描锚点——文件级扫描硬闸只认它；远端目标侦察批次三）。
pub const LOCAL_TARGET_ID: &str = "local";

// ---------------------------------------------------------------------------
// ID 与指纹
// ---------------------------------------------------------------------------

static ID_SEQ: AtomicU64 = AtomicU64::new(0);

/// 进程内唯一 ID：`<前缀>-<unix毫秒>-<序号3位>`（同毫秒千个以内不撞）。
pub fn new_id(prefix: &str) -> String {
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed) % 1000;
    format!("{prefix}-{}-{seq:03}", crate::timeutil::now_ms())
}

/// 内容指纹（MD5 hex；幂等键与缓存键成分——变更检测用途，非密码学承诺）。
pub fn md5_hex(bytes: &[u8]) -> String {
    format!("{:x}", md5::compute(bytes))
}

/// 议题幂等键（收口记录 #24 折入：路径 + 内容指纹 + 命中规则——重复命中
/// 更新既有议题不新增）。
pub fn issue_key(path: &str, content_md5: &str, rule_id: &str) -> String {
    format!("{path}\u{1}{content_md5}\u{1}{rule_id}")
}

/// 路径归一（存储面统一正斜杠相对形态；Windows 反斜杠转正斜杠）。
pub fn norm_rel(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

// ---------------------------------------------------------------------------
// 目标（作战单元锚点——P1 本机模式单目标先立住）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Target {
    pub schema_version: u32,
    pub target_id: String,
    pub name: String,
    #[serde(default = "default_direction")]
    pub direction: String,
    /// active / disabled / removed（生命周期管理批次二接线；P1 恒 active）。
    #[serde(default)]
    pub status: String,
    /// 远端目标地址（host:port 或 URL 基——侦察/探测/入口构造消费，批次
    /// B/C 接线；本机目标恒空串）。
    #[serde(default)]
    pub host: String,
}

fn default_direction() -> String {
    direction::WEB.to_string()
}

impl Target {
    /// 默认目标：本机（扫描锚点——目标注册表装载种子；不可禁用/移除）。
    pub fn local_default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            target_id: LOCAL_TARGET_ID.to_string(),
            name: "本机".to_string(),
            direction: direction::WEB.to_string(),
            status: target_status::ACTIVE.to_string(),
            host: String::new(),
        }
    }
}

/// 目标注册表落盘形态（`<data>/attack/targets.json`——批次二接线：
/// 随数据集生灭，缺席/空 = 自动种子本机目标）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetRegistry {
    pub schema_version: u32,
    pub targets: Vec<Target>,
}

// ---------------------------------------------------------------------------
// 数据集（比赛数据集生命周期——D5：attack 树整体归档）
// ---------------------------------------------------------------------------

/// 数据集史条目（init/archive 动作审计）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatasetHistoryEntry {
    /// init / archive / clear。
    pub action: String,
    pub at_ms: u64,
    #[serde(default)]
    pub note: String,
}

/// 数据集状态（`<data>/attack/dataset.json`）。赛后边界语义：state=archived
/// 或 now > match_end_ms 时调度类动作诚实拒（scan_start 等——「调度自动
/// 停」）；dataset_init/archive/clear 是数据集管理动作本身，是离开赛后态
/// 的唯一门，不受闸（锁死的管理面 = 永久死锁，语义不可行）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Dataset {
    pub schema_version: u32,
    /// idle / live / archived。
    pub state: String,
    /// 赛季标签（可选——归档史与 UI 展示）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub season_label: Option<String>,
    /// 比赛结束边界毫秒（可选；赛后调度自动停的锚点）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_end_ms: Option<u64>,
    /// 归档保留代数（dataset_clear 默认；0 = 全清）。
    #[serde(default = "default_keep_archives")]
    pub keep_archives: u32,
    /// 动作史（init/archive 逐条追加——归档时随树入档）。
    #[serde(default)]
    pub history: Vec<DatasetHistoryEntry>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

fn default_keep_archives() -> u32 {
    3
}

impl Dataset {
    /// 新数据集（指定初始态；keep_archives 默认 3——跨赛季操作员偏好不随
    /// 手术丢失，调用方可覆盖）。
    pub fn fresh(state: &str) -> Self {
        let now = crate::timeutil::now_ms();
        Self {
            schema_version: SCHEMA_VERSION,
            state: state.to_string(),
            season_label: None,
            match_end_ms: None,
            keep_archives: default_keep_archives(),
            history: Vec::new(),
            created_ms: now,
            updated_ms: now,
        }
    }

    /// 记一笔动作史（updated_ms 随动）。
    pub fn record(&mut self, action: &str, note: &str) {
        self.history.push(DatasetHistoryEntry {
            action: action.to_string(),
            at_ms: crate::timeutil::now_ms(),
            note: note.to_string(),
        });
        self.updated_ms = crate::timeutil::now_ms();
    }
}

// ---------------------------------------------------------------------------
// 议题（扫描命中产生的待研判条目）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Issue {
    pub schema_version: u32,
    pub issue_id: String,
    pub target_id: String,
    /// 双翼面（默认 attack）。
    #[serde(default = "default_face")]
    pub face: String,
    /// 方向（默认 web）。
    #[serde(default = "default_direction")]
    pub direction: String,
    /// 跨面升格缝（可选——记录来源面；P1 只立字段不接线，收口记录 #15）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_face: Option<String>,
    /// 文件路径（扫描根相对、正斜杠形态）。
    pub path: String,
    /// 命中规则 id。
    pub rule_id: String,
    /// 命中层别（strong / obfuscation——白名单命中不立议题）。
    pub layer: String,
    /// 内容指纹（MD5 hex）。
    pub content_md5: String,
    /// pending / analyzed / whitelisted。
    #[serde(default)]
    pub status: String,
    /// 操作员反馈（false_positive / whitelist / miss_judged；一次最终动作）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
    /// 首次命中毫秒。
    pub first_seen_ms: u64,
    /// 最近更新毫秒。
    pub updated_ms: u64,
    /// 最近命中它的扫描 id。
    #[serde(default)]
    pub last_scan_id: String,
    /// 累计命中次数（跨轮）。
    #[serde(default)]
    pub hit_count: u64,
}

fn default_face() -> String {
    face::ATTACK.to_string()
}

impl Issue {
    pub fn new(
        target_id: &str,
        path: &str,
        rule_id: &str,
        layer: &str,
        content_md5: &str,
        scan_id: &str,
    ) -> Self {
        let now = crate::timeutil::now_ms();
        Self {
            schema_version: SCHEMA_VERSION,
            issue_id: new_id("iss"),
            target_id: target_id.to_string(),
            face: face::ATTACK.to_string(),
            direction: direction::WEB.to_string(),
            origin_face: None,
            path: path.to_string(),
            rule_id: rule_id.to_string(),
            layer: layer.to_string(),
            content_md5: content_md5.to_string(),
            status: issue_status::PENDING.to_string(),
            feedback: None,
            first_seen_ms: now,
            updated_ms: now,
            last_scan_id: scan_id.to_string(),
            hit_count: 1,
        }
    }
}

// ---------------------------------------------------------------------------
// 研判九字段 + meta 侧账（§3.2）
// ---------------------------------------------------------------------------

/// 关键证据（行号 + 片段引用，带截断帽——帽在采集侧施加）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Evidence {
    pub line: u64,
    pub snippet: String,
}

/// 研判九字段（不含 issue_id 的内容级部分——缓存按内容存储）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CoreFields {
    /// 入口——触发/引用该文件的外部可达路径。
    pub entry: String,
    /// 落点——文件路径与行号。
    pub location: String,
    /// 编码层——混淆/嵌套编码链的描述。
    pub encoding: String,
    /// malicious / suspicious / benign / unknown。
    pub verdict: String,
    /// 置信度 0..1（越界钳位）。
    pub confidence: f64,
    /// 理由摘要。
    pub reason: String,
    /// 关键证据。
    #[serde(default)]
    pub evidence: Vec<Evidence>,
    /// 建议处置（面语义词表，规则数据文件声明、不硬编码枚举）。
    pub suggestion: String,
}

/// 九字段完整形态（含议题归属）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NineFields {
    pub issue_id: String,
    #[serde(flatten)]
    pub core: CoreFields,
}

/// meta 侧账（不算九字段，独立 meta——总览统计卡消费）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JudgeMeta {
    /// rule / llm / cache（收口记录 #23）。
    pub source: String,
    /// 模型别名（rule/cache 直出为 None）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub elapsed_ms: u64,
    pub cache_hit: bool,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    /// 研判时的规则集指纹（缓存失效语义的成分）。
    pub rules_fp: String,
    pub at_ms: u64,
    /// 解析失败原文留存（诚实落 unknown 时的 LLM 原文，截断帽内）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
}

/// 一条研判结论（九字段平铺 + meta 侧账——§3.2 落盘形态：issue_id 与
/// core 字段同层）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AnalysisRecord {
    #[serde(flatten)]
    pub fields: NineFields,
    pub meta: JudgeMeta,
}

/// 议题研判落盘形态（`<data>/attack/analysis/<issue_id>.json`；重研判追加，
/// 最新在前）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalysisFile {
    pub schema_version: u32,
    pub issue_id: String,
    #[serde(default = "default_face")]
    pub face: String,
    #[serde(default = "default_direction")]
    pub direction: String,
    #[serde(default)]
    pub target_id: String,
    /// 最新在前。
    #[serde(default)]
    pub conclusions: Vec<AnalysisRecord>,
}

// ---------------------------------------------------------------------------
// 结论缓存（MD5 + 规则版本指纹 → 内容级结论）
// ---------------------------------------------------------------------------

/// 缓存条目（内容级：不含 issue_id——跨议题复用）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CacheEntry {
    /// 研判时的规则集指纹；规则改版自动失效（收口记录 #23）。
    pub rules_fp: String,
    pub core: CoreFields,
    pub meta: JudgeMeta,
}

/// 缓存索引落盘形态（`<data>/attack/cache/conclusions.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheIndex {
    pub schema_version: u32,
    #[serde(default)]
    pub entries: std::collections::BTreeMap<String, CacheEntry>,
}

impl Default for CacheIndex {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            entries: std::collections::BTreeMap::new(),
        }
    }
}

/// 日程级 token 用量（收口记录 #22 保险丝的账面；UTC 日界键）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct UsageDay {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub llm_calls: u64,
}

impl UsageDay {
    pub fn total(&self) -> u64 {
        self.input_tokens + self.output_tokens
    }
}

/// 用量账本落盘形态（`<data>/attack/cache/usage_daily.json`）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UsageLedger {
    /// UTC 日期键（YYYY-MM-DD）→ 当日用量。
    #[serde(default)]
    pub days: std::collections::BTreeMap<String, UsageDay>,
}

// ---------------------------------------------------------------------------
// 扫描运行元数据
// ---------------------------------------------------------------------------

/// 扫描统计（进度与总览统计卡消费）。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct ScanStats {
    /// 走到的文件总数（排除前不计）。
    #[serde(default)]
    pub files_seen: u64,
    /// 实际读取指纹的文件数。
    #[serde(default)]
    pub files_scanned: u64,
    /// 白名单豁免命中数。
    #[serde(default)]
    pub whitelist_hits: u64,
    #[serde(default)]
    pub issues_new: u64,
    #[serde(default)]
    pub issues_updated: u64,
    /// 结论缓存复用数。
    #[serde(default)]
    pub cache_hits: u64,
    /// 本轮完成 LLM 研判数。
    #[serde(default)]
    pub judged: u64,
    /// 强信号规则机械直出数（零 LLM）。
    #[serde(default)]
    pub direct_rule: u64,
    /// 保持待研判数（急停停车/预算熔断/模型未接线——诚实不落结论）。
    #[serde(default)]
    pub judge_pending: u64,
    /// 预算熔断拦下的研判数。
    #[serde(default)]
    pub judge_fused: u64,
    /// 急停停车期间的候选数。
    #[serde(default)]
    pub judge_estopped: u64,
    /// 模型调用失败数。
    #[serde(default)]
    pub judge_failed: u64,
    /// 排除目录跳过数（文件数；目录本身不计）。
    #[serde(default)]
    pub excluded: u64,
    /// 超单文件帽跳过数。
    #[serde(default)]
    pub skipped_too_big: u64,
}

/// 扫描运行元数据（`<data>/attack/scans/<scan_id>.json`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ScanRun {
    pub schema_version: u32,
    pub scan_id: String,
    /// 缺省档案时填实际解析到的档案 id。
    pub profile_id: String,
    #[serde(default = "default_face")]
    pub face: String,
    #[serde(default = "default_direction")]
    pub direction: String,
    #[serde(default)]
    pub target_id: String,
    /// 扫描根（绝对路径，正斜杠归一）。
    pub root: String,
    /// running / completed / cancelled / interrupted / capped。
    pub status: String,
    pub started_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<u64>,
    #[serde(default)]
    pub stats: ScanStats,
    /// 诚实注记（排除异常/帽触顶原因等）。
    #[serde(default)]
    pub notes: Vec<String>,
}

impl ScanRun {
    pub fn new(profile_id: &str, root: &str) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            scan_id: new_id("scan"),
            profile_id: profile_id.to_string(),
            face: face::ATTACK.to_string(),
            direction: direction::WEB.to_string(),
            target_id: LOCAL_TARGET_ID.to_string(),
            root: root.to_string(),
            status: scan_status::RUNNING.to_string(),
            started_ms: crate::timeutil::now_ms(),
            finished_ms: None,
            stats: ScanStats::default(),
            notes: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// 侦察快照与服务面探测（批次 B——信息收集引擎）
// ---------------------------------------------------------------------------

/// 数据驱动表匹配类型（seeds/recon 表；response_header 批次 C 入口探活消费
/// ——侦察面跳过该行）。
pub mod marker_match_type {
    pub const PATH_EQUALS: &str = "path_equals";
    pub const PATH_CONTAINS: &str = "path_contains";
    pub const SUFFIX: &str = "suffix";
    pub const FILENAME_REGEX: &str = "filename_regex";
    pub const DIR_SEGMENT: &str = "dir_segment";
    pub const CONTENT_REGEX: &str = "content_regex";
    pub const RESPONSE_HEADER: &str = "response_header";
}

/// 敏感检查单类别（seeds/recon/sensitive.json）。
pub mod sensitive_kind {
    pub const CREDENTIAL: &str = "credential";
    pub const FLAG: &str = "flag";
    pub const WEBSHELL: &str = "webshell";
}

/// 服务面探测端口状态（TCP 语义：closed = 明确拒绝 / filtered = 超时或
/// 不可达——无服务版本指纹，诚实边界）。
pub mod probe_status {
    pub const OPEN: &str = "open";
    pub const CLOSED: &str = "closed";
    pub const FILTERED: &str = "filtered";
}

/// 表条目匹配子句（`match` 是 Rust 关键字，serde 改名进出）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MarkerMatch {
    #[serde(rename = "type")]
    pub type_: String,
    pub value: String,
}

/// 指纹标记表条目（seeds/recon/fingerprints.json）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconMarker {
    /// lang / framework / server / vcs / waf。
    pub kind: String,
    pub name: String,
    #[serde(rename = "match")]
    pub match_: MarkerMatch,
}

/// 指纹标记表（`<自有配置目录>/recon/fingerprints.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconMarkerTable {
    pub table_version: u32,
    #[serde(default)]
    pub markers: Vec<ReconMarker>,
}

/// 敏感检查单条目（seeds/recon/sensitive.json）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SensitiveCheck {
    /// credential / flag。
    pub kind: String,
    #[serde(rename = "match")]
    pub match_: MarkerMatch,
    pub reason: String,
}

/// 敏感检查单表（`<自有配置目录>/recon/sensitive.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SensitiveTable {
    pub table_version: u32,
    #[serde(default)]
    pub checks: Vec<SensitiveCheck>,
}

/// 端口族表条目（seeds/recon/probe_ports.json；数据文件可扩展）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeFamily {
    pub port: u16,
    pub service: String,
    /// 缺省端口族（probe_run 不传 ports 时探测的集合）。
    #[serde(rename = "default", default)]
    pub default_family: bool,
    /// 连接成功后是否等待服务首包（banner 抓取）。
    #[serde(default)]
    pub banner: bool,
}

/// 端口族表（`<自有配置目录>/recon/probe_ports.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbePortTable {
    pub table_version: u32,
    #[serde(default = "default_banner_grace_ms")]
    pub banner_grace_ms: u64,
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    #[serde(default)]
    pub families: Vec<ProbeFamily>,
}

fn default_banner_grace_ms() -> u64 {
    1500
}

fn default_connect_timeout_ms() -> u64 {
    // 3000：部分机器形态下 loopback/局域网 RST 普遍延迟秒级（诊断实证
    // ~2s），1500ms 预算会把真 closed 误判成 filtered；3s 留余量。
    3000
}

/// 双平台探测命令表条目（seeds/recon/recon_commands.json——展示面，引擎
/// 不执行；`<host>/<port>/<user>` 是占位符）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconCommandRow {
    pub service: String,
    pub windows: String,
    pub linux: String,
}

/// 双平台探测命令表（`<自有配置目录>/recon/recon_commands.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconCommandTable {
    pub table_version: u32,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub commands: Vec<ReconCommandRow>,
}

/// 指纹命中（结构快照投影——标记表匹配的首个证据路径）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FingerprintHit {
    pub kind: String,
    pub name: String,
    pub evidence: String,
}

/// 敏感信息候选（检查单命中——定位线索非结论，人工复核面）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SensitiveHit {
    pub kind: String,
    pub reason: String,
    pub path: String,
    /// content_regex 命中时的脱敏截断片段（明文敏感值不进快照——只留
    /// 命中位置线索；其余匹配类型缺席）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
}

/// 侦察快照（`<data>/attack/recons/<recon_id>.json`）。file_lines 是 diff
/// 基料（`rel\tsize\tmd5` 升序——快照自包含，换代归档后离线可 diff）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReconSnapshot {
    pub schema_version: u32,
    pub recon_id: String,
    /// 侦察限定本机目标（文件级扫描同源纪律——远端批次三）。
    pub target_id: String,
    pub root: String,
    pub created_ms: u64,
    /// 全树内容指纹（file_lines 拼接的 MD5——变化基线 diff 锚点）。
    pub tree_hash: String,
    pub files_seen: u64,
    pub dirs_seen: u64,
    pub depth_reached: u64,
    /// 文件数帽触顶（结构摘要不完整——诚实注记面）。
    pub truncated: bool,
    #[serde(default)]
    pub fingerprint: Vec<FingerprintHit>,
    #[serde(default)]
    pub sensitive: Vec<SensitiveHit>,
    #[serde(default)]
    pub file_lines: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

impl ReconSnapshot {
    pub fn new(root: &str) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            recon_id: new_id("rec"),
            target_id: LOCAL_TARGET_ID.to_string(),
            root: root.to_string(),
            created_ms: crate::timeutil::now_ms(),
            tree_hash: String::new(),
            files_seen: 0,
            dirs_seen: 0,
            depth_reached: 0,
            truncated: false,
            fingerprint: Vec::new(),
            sensitive: Vec::new(),
            file_lines: Vec::new(),
            notes: Vec::new(),
        }
    }

    /// 列表/详情投影（file_lines 不出工具面——diff 基料只在引擎侧消费）。
    pub fn project(&self) -> serde_json::Value {
        let mut v = serde_json::to_value(self).unwrap_or(serde_json::Value::Null);
        if let Some(o) = v.as_object_mut() {
            o.remove("file_lines");
            o.insert(
                "file_lines_count".to_string(),
                serde_json::json!(self.file_lines.len()),
            );
        }
        v
    }
}

/// 快照 diff 投影（recon_diff——结构变化面：新增/移除/内容变更）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReconDiff {
    pub baseline_id: String,
    pub recon_id: String,
    pub baseline_created_ms: u64,
    pub recon_created_ms: u64,
    pub tree_changed: bool,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    pub changed: Vec<String>,
    /// 实际变化总数（added/removed/changed 列表是截断展示——总数权威）。
    pub added_total: u64,
    pub removed_total: u64,
    pub changed_total: u64,
}

/// 服务面探测行（单端口结果——TCP 语义）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeRow {
    pub port: u16,
    pub service: String,
    /// open / closed / filtered。
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub banner: Option<String>,
    pub latency_ms: u64,
}

/// 服务面探测报告（`<data>/attack/probes/<target_id>.json` 最新 +
/// `<target_id>.history.jsonl` 史册 200 行帽）。基线 diff 命中（端口集
/// 变化 / banner 变化）= reset_suspected → key_event 重置疑似。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeReport {
    pub schema_version: u32,
    pub target_id: String,
    pub created_ms: u64,
    #[serde(default)]
    pub rows: Vec<ProbeRow>,
    /// 基线对照命中重置疑似（对照基线缺席 = 首测，恒 false）。
    #[serde(default)]
    pub reset_suspected: bool,
    /// 对照基线的创建时刻（首测缺席）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_created_ms: Option<u64>,
    /// 新开端口 / 关闭端口 / banner 变化三类明细（重置疑似事件 payload 同源）。
    #[serde(default)]
    pub opened: Vec<String>,
    #[serde(default)]
    pub closed: Vec<String>,
    #[serde(default)]
    pub banner_changed: Vec<String>,
    #[serde(default)]
    pub notes: Vec<String>,
}

impl ProbeReport {
    pub fn new(target_id: &str) -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            target_id: target_id.to_string(),
            created_ms: crate::timeutil::now_ms(),
            rows: Vec::new(),
            reset_suspected: false,
            baseline_created_ms: None,
            opened: Vec::new(),
            closed: Vec::new(),
            banner_changed: Vec::new(),
            notes: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// 入口/后门与缴获（批次 C——入口管理 + 缴获入库；`<data>/attack/entries/`
// 与 `<data>/attack/captures/`）
// ---------------------------------------------------------------------------

/// 入口注记条数帽（注记史追加制——防清单膨胀）。
pub const ENTRY_NOTES_CAP: usize = 50;
/// 单条注记字符帽。
pub const ENTRY_NOTE_CHARS_CAP: usize = 200;
/// 缴获内容字节帽（base64 解码后——语料文件不是转储仓库）。
pub const CAPTURE_CONTENT_BYTES_CAP: usize = 256 * 1024;
/// 缴获名（sanitize 后）字符帽。
pub const CAPTURE_NAME_CHARS_CAP: usize = 64;
/// 入口 headers 键数帽。
pub const ENTRY_HEADERS_CAP: usize = 16;
/// HTTP 响应头投影条数帽（entry_send 预览面）。
pub const HTTP_HEADERS_PROJECTION_CAP: usize = 32;
/// HTTP 响应体预览字符帽（脱敏前原始读取帽的字符等价）。
pub const HTTP_BODY_PREVIEW_CHARS_CAP: usize = 2048;
/// HTTP 响应体原始读取字节帽（读满即截——响应体不是转储仓库）。
pub const HTTP_BODY_READ_BYTES_CAP: usize = 64 * 1024;

/// 入口/后门形态词表。
pub mod entry_kind {
    pub const ENTRY: &str = "entry";
    pub const BACKDOOR: &str = "backdoor";
    pub const ALL: [&str; 2] = [ENTRY, BACKDOOR];
}

/// 入口来源词表（judged = 研判结论建议 / capture = 缴获确认转换 / manual =
/// 操作员手工）。
pub mod entry_origin {
    pub const JUDGED: &str = "judged";
    pub const CAPTURE: &str = "capture";
    pub const MANUAL: &str = "manual";
    pub const ALL: [&str; 3] = [JUDGED, CAPTURE, MANUAL];
}

/// 入口探活状态词表（unknown = 未探活或编辑失效重置 / alive = 拿到 HTTP
/// 响应（任何状态码——4xx/5xx 也是服务在答话）/ dead = 传输层失败）。
pub mod entry_probe_status {
    pub const UNKNOWN: &str = "unknown";
    pub const ALIVE: &str = "alive";
    pub const DEAD: &str = "dead";
    pub const ALL: [&str; 3] = [UNKNOWN, ALIVE, DEAD];
}

/// 缴获形态词表。
pub mod capture_kind {
    pub const FILE: &str = "file";
    pub const RESPONSE: &str = "response";
    pub const TERMINAL: &str = "terminal";
    pub const ALL: [&str; 3] = [FILE, RESPONSE, TERMINAL];
}

/// 缴获状态词表（stored = 入库待确认 / confirmed = 已确认转入口）。
pub mod capture_status {
    pub const STORED: &str = "stored";
    pub const CONFIRMED: &str = "confirmed";
    pub const ALL: [&str; 2] = [STORED, CONFIRMED];
}

/// 缴获来源词表（tool = agent 工具链回灌 / manual = 操作员 UI/CLI 手工）。
pub mod capture_source {
    pub const TOOL: &str = "tool";
    pub const MANUAL: &str = "manual";
    pub const ALL: [&str; 2] = [TOOL, MANUAL];
}

/// 缴获名 sanitize：非「字母数字（Unicode——CJK 名可用）/`.`/`_`/`-`」替换
/// `_`（相邻重复压一个，路径分隔/Windows 保留字符全灭），截
/// `{CAPTURE_NAME_CHARS_CAP}` 字符。纯函数零 IO——空/全下划线结果由调用方
/// 诚实拒（全下划线 = 无有效字符，语料名不可用）。
pub fn sanitize_capture_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.trim().chars() {
        if ch.is_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    if out.chars().count() > CAPTURE_NAME_CHARS_CAP {
        out = out.chars().take(CAPTURE_NAME_CHARS_CAP).collect();
    }
    out
}

/// 入口探活快照（探活绑定指纹消费——「入口编辑即失效」的失效面）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryProbe {
    /// unknown / alive / dead。
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    /// dead 原因 / 结果作废注记（诚实失败面）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Default for EntryProbe {
    fn default() -> Self {
        Self {
            status: entry_probe_status::UNKNOWN.to_string(),
            http_code: None,
            at_ms: None,
            latency_ms: None,
            error: None,
        }
    }
}

/// 入口/后门（`<data>/attack/entries/<entry_id>.json`）。探活绑定指纹 =
/// md5(url + method + body_template)——三者任一编辑变更 → 指纹变 → 探活
/// 态重置 unknown（编辑即失效：旧探活结论对新村料不再作数）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub schema_version: u32,
    pub entry_id: String,
    pub target_id: String,
    /// entry / backdoor。
    pub kind: String,
    pub title: String,
    pub url: String,
    #[serde(default = "default_entry_method")]
    pub method: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body_template: String,
    /// 触发请求模板（说明性——该入口如何触发利用的展示面）。
    #[serde(default)]
    pub trigger_template: String,
    #[serde(default)]
    pub probe: EntryProbe,
    /// 探活绑定指纹（add/update 与失效判定同一真相源）。
    #[serde(default)]
    pub probe_fp: String,
    #[serde(default)]
    pub notes: Vec<String>,
    #[serde(default)]
    pub claimed: bool,
    /// judged / capture / manual。
    pub origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_ref: Option<String>,
    pub created_ms: u64,
    pub updated_ms: u64,
}

fn default_entry_method() -> String {
    "GET".to_string()
}

impl Entry {
    /// 探活绑定指纹（单一真相源——add / update / 失效判定同源）。
    pub fn probe_fingerprint(url: &str, method: &str, body_template: &str) -> String {
        md5_hex(format!("{url}\u{1}{method}\u{1}{body_template}").as_bytes())
    }

    /// 列表投影（headers 全量与注记史不出列表面——详情面出）。
    pub fn project(&self) -> serde_json::Value {
        serde_json::json!({
            "schema_version": self.schema_version,
            "entry_id": self.entry_id,
            "target_id": self.target_id,
            "kind": self.kind,
            "title": self.title,
            "url": self.url,
            "method": self.method,
            "probe": self.probe,
            "claimed": self.claimed,
            "origin": self.origin,
            "origin_ref": self.origin_ref,
            "notes_count": self.notes.len(),
            "created_ms": self.created_ms,
            "updated_ms": self.updated_ms,
        })
    }
}

/// 缴获元数据（`<data>/attack/captures/<capture_id>.json`；内容旁车文件
/// `captures/<capture_id>_<name>`——base64 解码后的原始字节）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capture {
    pub schema_version: u32,
    pub capture_id: String,
    pub target_id: String,
    /// file / response / terminal。
    pub kind: String,
    pub name: String,
    /// 内容文件相对路径（captures/ 树内）。
    pub rel_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// stored / confirmed。
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_entry_id: Option<String>,
    /// tool / manual。
    pub source: String,
    pub created_ms: u64,
}

// ---------------------------------------------------------------------------
// 得分物（Flag）与提交通道（批次 D——flag_add/list/submit + channel_get/set/
// test；`<data>/attack/flags/` 与 `<data>/attack/channel.json`）
// ---------------------------------------------------------------------------

/// Flag 重试帽（传输失败累计次数——耗尽即 failed 终态，不再参与自动提交）。
pub const FLAG_ATTEMPTS_CAP: u32 = 3;
/// Flag 内容字符帽（得分物是短串——超帽的不是 flag 是日志）。
pub const FLAG_CONTENT_CHARS_CAP: usize = 256;
/// 提交通道超时缺省（秒；channel_set 传 0 = 落缺省）。
pub const CHANNEL_TIMEOUT_SECS_DEFAULT: u64 = 15;
/// 提交通道超时上限（秒——防通道配置把整批提交挂死）。
pub const CHANNEL_TIMEOUT_SECS_CAP: u64 = 60;
/// 提交体模板字符帽（模板不是载荷仓库——真载荷走 {flag} 占位符替换）。
pub const CHANNEL_BODY_CHARS_CAP: usize = 1024;
/// 规则试跑样本字符帽（试跑是调参探针——样本是片段不是整站镜像；
/// 内置规则集种子 ~3KB 量级，64KB 已远超真实命中语境所需）。
pub const RULE_TEST_SAMPLE_CHARS_CAP: usize = 64 * 1024;
/// 规则试跑草案字符帽（单文件草案经工具入参进场——比内置规则文件高
/// 两个量级的余量，同时挡住把任意大文本塞进解析器的面）。
pub const RULE_TEST_DRAFT_CHARS_CAP: usize = 256 * 1024;

/// Flag 状态词表。pending = 收割待提交 / submitted = 已提交（平台收单——
/// 任何 HTTP 响应都算收单，裁定归平台）/ accepted·rejected = 平台裁定终态
/// （人工回填——本批无自动裁定通路，词表保留）/ failed = 重试帽耗尽终态。
pub mod flag_state {
    pub const PENDING: &str = "pending";
    pub const SUBMITTED: &str = "submitted";
    pub const ACCEPTED: &str = "accepted";
    pub const REJECTED: &str = "rejected";
    pub const FAILED: &str = "failed";
    /// 词表完备性锚点（FlagStore::load 校验面消费）。
    #[allow(dead_code)]
    pub const ALL: [&str; 5] = [PENDING, SUBMITTED, ACCEPTED, REJECTED, FAILED];
}

/// 得分物（`<data>/attack/flags/<flag_id>.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Flag {
    pub schema_version: u32,
    pub flag_id: String,
    pub target_id: String,
    /// 得分物内容（短串，帽 {FLAG_CONTENT_CHARS_CAP} 字符）。
    pub content: String,
    /// pending / submitted / accepted / rejected / failed。
    pub state: String,
    /// 传输失败累计（耗尽 {FLAG_ATTEMPTS_CAP} → failed）。
    #[serde(default)]
    pub attempts: u32,
    /// 最近一次失败原因（成功提交后清除——诚实失败面）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// 最近一次提交时刻（拿到 HTTP 响应即记——裁定归平台）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_at_ms: Option<u64>,
    /// 比赛轮次标记（可选，操作员自由注记）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<String>,
    pub first_seen_ms: u64,
    pub updated_ms: u64,
}

impl Flag {
    /// 列表投影（台账视图；内容在列表面给出——短串无脱敏面）。
    pub fn project(&self) -> serde_json::Value {
        serde_json::json!({
            "schema_version": self.schema_version,
            "flag_id": self.flag_id,
            "target_id": self.target_id,
            "content": self.content,
            "state": self.state,
            "attempts": self.attempts,
            "last_error": self.last_error,
            "channel_at_ms": self.channel_at_ms,
            "round": self.round,
            "first_seen_ms": self.first_seen_ms,
            "updated_ms": self.updated_ms,
        })
    }
}

/// 提交通道配置（`<data>/attack/channel.json`；单例——计分平台每赛一个）。
/// 占位符：`{flag}`（得分物内容）/ `{target}`（目标 id）/ `{token}`（vault
/// 取回的提交凭据——vault_alias 缺席则原样保留占位符文本）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitChannel {
    pub schema_version: u32,
    /// 提交端点（空 = 未配置——flag_submit 诚实拒）。
    #[serde(default)]
    pub url: String,
    #[serde(default = "default_channel_method")]
    pub method: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// 请求体模板（GET 时代替 query 语义不拼接——模板全权负责形态）。
    #[serde(default)]
    pub body_template: String,
    /// vault 别名（强制 `plugin/plugin_gouchen/` 前缀——宿主命名空间闸；
    /// 空 = 无凭据）。
    #[serde(default)]
    pub vault_alias: String,
    /// 提交超时（秒；0 = 落 {CHANNEL_TIMEOUT_SECS_DEFAULT}，帽
    /// {CHANNEL_TIMEOUT_SECS_CAP}）。
    #[serde(default)]
    pub timeout_secs: u64,
    /// 试提交自检结论（None = 未试 / Some(true) 金丝雀被平台收单 /
    /// Some(false) 传输失败——channel_test 写回）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selfcheck_ok: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selfcheck_at_ms: Option<u64>,
    /// 自检注记（http code / 失败原因）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selfcheck_note: Option<String>,
    pub updated_ms: u64,
}

fn default_channel_method() -> String {
    "POST".to_string()
}

impl SubmitChannel {
    /// 缺省档（文件缺席 = 未配置通道——url 空是「未配置」的单一形态）。
    pub fn default_channel() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            url: String::new(),
            method: default_channel_method(),
            headers: BTreeMap::new(),
            body_template: String::new(),
            vault_alias: String::new(),
            timeout_secs: CHANNEL_TIMEOUT_SECS_DEFAULT,
            selfcheck_ok: None,
            selfcheck_at_ms: None,
            selfcheck_note: None,
            updated_ms: crate::timeutil::now_ms(),
        }
    }

    /// 生效超时（0 = 缺省，帽 {CHANNEL_TIMEOUT_SECS_CAP}）。
    pub fn effective_timeout_secs(&self) -> u64 {
        if self.timeout_secs == 0 {
            CHANNEL_TIMEOUT_SECS_DEFAULT
        } else {
            self.timeout_secs.min(CHANNEL_TIMEOUT_SECS_CAP)
        }
    }

    /// 请求体模板渲染（占位符 {flag}/{target}/{token} **单遍**字面替换；
    /// token 缺席 = 占位符原样保留）。单遍 = 替换产物不再被扫描——flag
    /// 内容来自目标机（不可信输入），若含 `{token}` 字面不得被二次替换成
    /// 凭据。body 语境编码不可知（JSON/表单/纯文本由平台定），值不做
    /// 转义——模板作者按平台 body 语境自担（CTF flag 字符集通常无需转义）。
    pub fn render_body(&self, flag: &str, target: &str, token: Option<&str>) -> String {
        render_template(&self.body_template, flag, target, token, |v| v.to_string())
    }

    /// 端点 URL 模板渲染（同一占位符词表——GET 查询串通道 url 携带 flag
    /// 的落点；POST 平台通常 url 定态、flag 走 body）。URL 语境值做
    /// percent-encoding（RFC 3986 unreserved 之外全编码）：`flag{..}` 的
    /// 花括号与 `&`/`#`/空格/`+` 字面进 url 会截断或串改查询串——提交
    /// 出去的 flag 被打坏 = 平台判错；模板静态段（操作员写的 url 骨架）
    /// 原样保留。
    pub fn render_url(&self, flag: &str, target: &str, token: Option<&str>) -> String {
        render_template(&self.url, flag, target, token, percent_encode)
    }
}

/// 单遍模板渲染：逐段扫描占位符 `{flag}`/`{target}`/`{token}`，命中即
/// 换成经 `enc` 编码的值并跳过整段占位符——**替换产物不参与后续匹配**。
/// 未识别的 `{...}` 原样保留（平台 url 自带 `{}` 字面时不被吞）。
fn render_template(
    template: &str,
    flag: &str,
    target: &str,
    token: Option<&str>,
    enc: impl Fn(&str) -> String,
) -> String {
    let mut out = String::with_capacity(template.len() + flag.len() + 16);
    let mut rest = template;
    loop {
        match rest.find('{') {
            None => {
                out.push_str(rest);
                break;
            }
            Some(pos) => {
                out.push_str(&rest[..pos]);
                let tail = &rest[pos..];
                let (value, len) = if let Some(t) = tail.strip_prefix("{flag}") {
                    (Some(enc(flag)), tail.len() - t.len())
                } else if let Some(t) = tail.strip_prefix("{target}") {
                    (Some(enc(target)), tail.len() - t.len())
                } else if let Some(t) = tail.strip_prefix("{token}") {
                    // token 缺席：占位符原样保留（长度 = 占位符自身）。
                    match token {
                        Some(tk) => (Some(enc(tk)), tail.len() - t.len()),
                        None => (None, 0),
                    }
                } else {
                    (None, 0)
                };
                match value {
                    Some(v) => {
                        out.push_str(&v);
                        rest = &tail[len..];
                    }
                    // 非占位符 `{`（或 token 缺席的占位符）：推入一个字符后
                    // 从下一字符续扫。
                    None => {
                        out.push('{');
                        rest = &tail[1..];
                    }
                }
            }
        }
    }
    out
}

/// percent-encoding（RFC 3986）：unreserved `A-Z a-z 0-9 - _ . ~` 之外
/// 全部按 UTF-8 字节编成 `%XX` 大写十六进制。
fn percent_encode(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests;
