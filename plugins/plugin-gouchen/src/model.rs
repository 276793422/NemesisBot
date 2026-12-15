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

/// 议题来源面（D2 语料分区——attack = 攻击扫描产；防守五源批次四渐次点亮）。
/// 与 `source_kind`（研判来源 rule/llm/cache）正交：一个讲议题从哪条语料
/// 面来，一个讲结论由谁得出。
pub mod issue_source {
    /// 攻击扫描产（默认——旧议题反序列化零迁移）。
    pub const ATTACK: &str = "attack";
    /// 文件监控（基线 diff 篡改/新增，批次四 A）。
    pub const MONITOR: &str = "monitor";
    /// 日志监听件（批次四 B）。
    #[allow(dead_code)]
    pub const LOG: &str = "log";
    /// 流量 tap（批次四 B）。
    #[allow(dead_code)]
    pub const TAP: &str = "tap";
    /// 得分物外流告警（批次四 C）。
    #[allow(dead_code)]
    pub const EXFIL: &str = "exfil";
    /// 哨兵拦截（批次四 E）。
    #[allow(dead_code)]
    pub const HOOK: &str = "hook";
    #[allow(dead_code)]
    pub const ALL: [&str; 6] = [ATTACK, MONITOR, LOG, TAP, EXFIL, HOOK];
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
    /// 人工回填（裁定归平台——操作员把平台裁定写回台账的审计面）。
    pub const FLAG_BACKFILLED: &str = "flag.backfilled";
    /// 回连监听服务状态迁移（监听起/停/急停解绑——审计面）。
    pub const CS_SERVER: &str = "cs.server";
    /// 回连会话建立（反弹执行件完成回连握手——token 校验过、身份行入册）。
    pub const CS_CONNECTED: &str = "cs.connected";
    /// 回连会话关闭（killed=操作员断开 / transport=传输断裂 / closed=对端
    /// 先断——审计面）。
    pub const CS_CLOSED: &str = "cs.closed";
    /// 回连执行件投放（cs_launch——模式/语言/落点留痕；不含执行件内容）。
    pub const CS_LAUNCHED: &str = "cs.launched";
    /// 回连会话单发命令（cs_exec——cmd/exit/字节量/耗时；会话内操作审计
    /// 面：「这台靶机上执行过什么」事后可重建）。
    pub const CS_EXEC: &str = "cs.exec";
    /// 调度发车成功（批次 C——发车留痕：sched_id/kind/plan_id/round/结果摘要）。
    pub const SCHED_FIRED: &str = "sched.fired";
    /// 调度发车失败（计划闸拒绝 / pipe_run 前置臂拒绝——错误原文进 payload）。
    pub const SCHED_FIRE_FAILED: &str = "sched.fire_failed";
    /// 调度跨轮错过（停机/暂停跨轮——错过轮次跳过不补，恢复轮可见）。
    pub const SCHED_MISSED: &str = "sched.missed";
    /// 调度/计划台账变更（enable/disable/批/撤/归档失效——审计面）。
    pub const SCHED_CHANGED: &str = "sched.changed";
    /// 计划台账变更（批次 C 与 SCHED_CHANGED 分流：计划动作走 PLAN_CHANGED）。
    pub const PLAN_CHANGED: &str = "plan.changed";
    /// 载荷分发服务状态迁移（批次 D——监听起/停/绑定失败，审计面）。
    pub const PAYLOAD_SERVER: &str = "payload.server";
    /// 敲门命中（批次 D——源 IP 开窗留痕；不含 token 值本身）。
    pub const PAYLOAD_KNOCK: &str = "payload.knock";
    /// 载荷拉取（批次 D——peer + 短哈希 + 体积留痕，不含内容）。
    pub const PAYLOAD_PULLED: &str = "payload.pulled";
    /// 文件监控变化命中（批次四 A——增/改/删三态计数 + run id；零变化
    /// 不发——巡逻周期事件噪音闸）。
    pub const DEF_MON_CHANGES: &str = "defense.mon_changes";
    /// 备份落库（批次四 A——条目数 + 跳过注记，审计面）。
    pub const DEF_BK_TAKE: &str = "defense.bk_take";
    /// 备份恢复写回（批次四 A——条目 + 版本，审计面）。
    pub const DEF_BK_RESTORE: &str = "defense.bk_restore";
    /// 日志收割规则命中（批次四 B——行数 + 命中数；零命中不发）。
    pub const DEF_LOG_HIT: &str = "defense.log_hit";
    /// 流量摘要规则命中（批次四 B——peer + 方法 + 规则；零命中不发）。
    pub const DEF_TAP_HIT: &str = "defense.tap_hit";
    /// 得分物外流告警（批次四 C——来源臂 + 内容指纹；同内容窗口去重后仍发）。
    pub const DEF_EXFIL_HIT: &str = "defense.exfil_hit";
    /// 跨面升格注记（批次四 C——防守议题确认 → 关联攻击面议题清单 + 复现
    /// 重推建议；审计面）。
    pub const DEF_PROMOTE: &str = "defense.promote";
    /// 议题挂起（批次四 D——目标文件改名隔离 + 到期自动恢复排程；审计面）。
    pub const DEF_SUSPEND: &str = "defense.suspend";
    /// 挂起恢复（批次四 D——手动或到期自动；审计面）。
    pub const DEF_RESUME: &str = "defense.resume";
    /// 复现重推（批次四 D——按备份版本写回工作区，委托备份恢复单一路径；
    /// 审计面）。
    pub const DEF_REPUSH: &str = "defense.repush";
    /// 哨兵件生命周期（批次四 E——下发/升级/卸载/巡检自愈重下发；审计面）。
    pub const DEF_ASSET: &str = "defense.asset";
    /// 哨兵拦截规则表更新（批次四 E——hook_set 下发即重渲染哨兵；审计面）。
    pub const DEF_HOOK: &str = "defense.hook";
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

/// 句柄 id 校验（BUG-20261214-015：caller id 拼 fs 路径前的单点闸——议题/
/// 扫描/研判/目标/入口/快照/运行/档案 id 全家族。禁路径分隔符与盘符冒号
/// （穿越与绝对路径 join 在此死掉，两平台一并）、禁控制字符、≤128 字符；
/// 自铸 id（new_id 族）与本机常量（如 "local"）、含点档案文件名天然通过。
pub fn check_id(id: &str, what: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err(format!("{what} id 为空"));
    }
    if id.chars().count() > 128 {
        return Err(format!(
            "{what} id 超长（>128）: {}…",
            crate::native_plugin::preview_head(id, 8) // BUG-20261216-007：字符边界安全截断
        ));
    }
    if id
        .chars()
        .any(|c| c == '/' || c == '\\' || c == ':' || c < ' ')
    {
        return Err(format!(
            "{what} id 含非法字符（禁路径分隔符/盘符冒号/控制字符）: {id}"
        ));
    }
    Ok(())
}

/// 内容指纹（MD5 hex；幂等键与缓存键成分——变更检测用途，非密码学承诺）。
pub fn md5_hex(bytes: &[u8]) -> String {
    format!("{:x}", md5::compute(bytes))
}

/// 议题幂等键（收口记录 #24 折入：语料面 + 路径 + 内容指纹 + 命中规则
/// ——重复命中更新既有议题不新增；face+source 前置使攻/防语料互不吞并
/// ——同文件同规则在攻击扫描与文件监控各自立账，批次四 D2）。
pub fn issue_key(face: &str, source: &str, path: &str, content_md5: &str, rule_id: &str) -> String {
    format!("{face}\u{1}{source}\u{1}{path}\u{1}{content_md5}\u{1}{rule_id}")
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
    /// 语料来源面（issue_source 词表；默认 attack——旧议题反序列化零迁移）。
    #[serde(default = "default_issue_source")]
    pub source: String,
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

fn default_issue_source() -> String {
    issue_source::ATTACK.to_string()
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
            source: issue_source::ATTACK.to_string(),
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

    /// 防守语料议题构造（D2——face=defense + source 标签；target_id 恒
    /// 本机：防守翼只看操作机自身现场）。
    pub fn defense(
        source: &str,
        rule_id: &str,
        layer: &str,
        path: &str,
        content_md5: &str,
        ref_id: &str,
    ) -> Self {
        let mut iss = Self::new(
            crate::model::LOCAL_TARGET_ID,
            path,
            rule_id,
            layer,
            content_md5,
            ref_id,
        );
        iss.face = face::DEFENSE.to_string();
        iss.source = source.to_string();
        iss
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

/// 利用候选生成来源词表（capture_leverage——LLM 臂 / 机械兜底臂）。
pub mod leverage_source {
    pub const LLM: &str = "llm";
    pub const MECHANICAL: &str = "mechanical";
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

/// 入口执行通道参数落位词表（query = URL 查询串 / body = 请求体 / header =
/// 请求头——`{param}` 名即落位键）。
pub mod entry_exec_place {
    pub const QUERY: &str = "query";
    pub const BODY: &str = "body";
    pub const HEADER: &str = "header";
    pub const ALL: [&str; 3] = [QUERY, BODY, HEADER];
}

/// 入口执行通道命令值编码词表（raw = 原样 / base64 = 标准字母表——payload
/// 过滤与 WAF 形态的常见绕形；解码侧由靶机语言包执行臂声明）。
pub mod entry_exec_encode {
    pub const RAW: &str = "raw";
    pub const BASE64: &str = "base64";
    pub const ALL: [&str; 2] = [RAW, BASE64];
}

/// 入口执行通道声明（Entry 可选段——`#[serde(default)]` 缺席 = 无执行
/// 通道，旧条目零迁移）。单发执行循环（entry_exec）的渲染契约：命令值按
/// `encode` 编码后落 `place` 声明的位置（键 = `param`）；响应按 `out_prefix`
/// / `out_suffix` 双 marker 切取输出（缺省全 body）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EntryExec {
    /// 命令注入参数名（如 cmd / 1 / c——语言包执行臂声明形态）。
    pub param: String,
    /// 参数落位（query / body / header）。
    pub place: String,
    /// 命令值编码（raw / base64）。
    pub encode: String,
    /// 输出切取起 marker（可选——靶机模板回显包裹形态用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_prefix: Option<String>,
    /// 输出切取止 marker（可选——与 out_prefix 配对使用）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_suffix: Option<String>,
}

impl EntryExec {
    /// 结构校验（param 非空 ≤64 / place+encode 词表内 / 双 marker 配对——
    /// 只给一边 = 半配置，诚实拒）。
    pub fn validate(&self) -> Result<(), String> {
        let param = self.param.trim();
        if param.is_empty() || param.chars().count() > 64 {
            return Err("exec.param 必须非空且 ≤64 字符".to_string());
        }
        if !entry_exec_place::ALL.contains(&self.place.as_str()) {
            return Err(format!(
                "exec.place 必须是 {} 之一",
                entry_exec_place::ALL.join("|")
            ));
        }
        if !entry_exec_encode::ALL.contains(&self.encode.as_str()) {
            return Err(format!(
                "exec.encode 必须是 {} 之一",
                entry_exec_encode::ALL.join("|")
            ));
        }
        if self.out_prefix.is_some() != self.out_suffix.is_some() {
            return Err("exec.out_prefix/out_suffix 必须配对给出（半配置诚实拒）".to_string());
        }
        Ok(())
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
    /// 执行通道声明（批次三——可选；缺席 = 无执行通道，entry_exec 诚实拒）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exec: Option<EntryExec>,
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
            "has_exec": self.exec.is_some(),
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
/// 平台回执预览字符帽（台账存截断短串——裁定文本是证据不是整页镜像；
/// e2e 现场纪律：回执原样呈现，操作员无需上计分板对账）。
pub const FLAG_RESP_PREVIEW_CHARS_CAP: usize = 200;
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

/// 载荷混淆形态词表（批次五 D——流量形态掩护非加密：被动指纹面变薄，
/// 不抵抗定向分析；none 恒可用=现状兼容）。
pub mod payload_obf {
    pub const NONE: &str = "none";
    pub const B64: &str = "b64";
    pub const XOR: &str = "xor";
    /// 词表完备性锚点（payload_add/validate 消费）。
    pub const ALL: [&str; 3] = [NONE, B64, XOR];
}

/// 混淆单一真相源（入库即混淆：blob 与 sha256 都是混淆后字节——内容
/// 寻址不变式保持：serve 读什么发什么零热路径开销）。xor = 循环密钥
/// 异或；b64 = 标准 base64（字节形态）；none = 原样（含 legacy 空串）。
pub fn obf_encode(obf: &str, key: &[u8], content: &[u8]) -> Vec<u8> {
    match obf {
        payload_obf::B64 => {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD
                .encode(content)
                .into_bytes()
        }
        payload_obf::XOR => content
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ key[i % key.len()])
            .collect(),
        _ => content.to_vec(),
    }
}

/// 消费端解码（script_run / pipe script 步——操作机端透明）。xor 清单
/// 缺 key = honest Err（手编破损不猜）；b64 破损 = honest Err。
pub fn obf_decode(obf: &str, key: Option<&[u8]>, blob: &[u8]) -> Result<Vec<u8>, String> {
    match obf {
        payload_obf::B64 => {
            use base64::Engine as _;
            base64::engine::general_purpose::STANDARD
                .decode(blob)
                .map_err(|e| format!("b64 解码失败: {e}"))
        }
        payload_obf::XOR => {
            let key = key
                .filter(|k| !k.is_empty())
                .ok_or_else(|| "xor 载荷清单缺 obf_key——无法解码（清单手编破损？）".to_string())?;
            Ok(blob
                .iter()
                .enumerate()
                .map(|(i, b)| b ^ key[i % key.len()])
                .collect())
        }
        _ => Ok(blob.to_vec()),
    }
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
    /// 平台回执预览（最近一次提交响应体截断短串——裁定文本原样呈现，
    /// 不解析不裁定；旧条目缺席兼容）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_resp: Option<String>,
    /// 操作员注记（人工回填裁定等留痕——flag_backfill 写入）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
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
            "last_resp": self.last_resp,
            "note": self.note,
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

/// 动作步骤类别词表（动作数据文件 `seeds/actions` 与用户数据目录同 schema；
/// category 是 UI 分组与审计叙述面——引擎零类别假设）。
pub mod action_category {
    pub const STRIKE: &str = "strike";
    pub const RECON: &str = "recon";
    pub const PRIVILEGE: &str = "privilege";
    pub const CREDENTIAL: &str = "credential";
    pub const CUSTOM: &str = "custom";
    pub const ALL: [&str; 5] = [STRIKE, RECON, PRIVILEGE, CREDENTIAL, CUSTOM];
}

/// 动作风险分档词表（与宿主操作风险级别同词汇——CRITICAL 在 agent 工具
/// 路径由宿主审批卡闸承接，插件侧只做声明与 UI 分档展示）。
pub mod action_risk {
    pub const LOW: &str = "low";
    pub const MEDIUM: &str = "medium";
    pub const HIGH: &str = "high";
    pub const CRITICAL: &str = "critical";
    pub const ALL: [&str; 4] = [LOW, MEDIUM, HIGH, CRITICAL];
}

/// 动作步骤类型词表（v1 两型：exec = 经挂载入口执行通道发命令 / request =
/// 直发 HTTP 请求——两者共用占位符模板渲染）。
pub mod action_step_kind {
    pub const EXEC: &str = "exec";
    pub const REQUEST: &str = "request";
    pub const ALL: [&str; 2] = [EXEC, REQUEST];
}

/// 动作步骤失败处置词表（abort = 停止后续步 / continue = 记失败继续）。
pub mod action_on_fail {
    pub const ABORT: &str = "abort";
    pub const CONTINUE: &str = "continue";
    pub const ALL: [&str; 2] = [ABORT, CONTINUE];
}

/// 动作步骤期望后置条件（v1 = 输出包含子串全命中——诊断巡检喂料面，
/// 批次五 AI 巡检消费步骤记录）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ActionExpect {
    #[serde(default)]
    pub output_contains: Vec<String>,
}

/// 动作步骤（动作数据文件的执行单元）。args 为参数模板表：exec 型键 =
/// `cmd`（命令本体，可含占位符）；request 型键 = `url`/`method`/`body` +
/// `headers`（「Key: Value」多行文本，同入口编辑面形态）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionStep {
    pub step_id: String,
    pub title: String,
    /// exec / request。
    pub kind: String,
    #[serde(default)]
    pub args: BTreeMap<String, String>,
    #[serde(default)]
    pub expect: ActionExpect,
    /// abort / continue。
    #[serde(default = "default_action_on_fail")]
    pub on_fail: String,
}

fn default_action_on_fail() -> String {
    action_on_fail::ABORT.to_string()
}

/// 动作定义（`<config>/actions/<action_id>.json`——种子包部署拷贝 +
/// 用户自造同 schema，与规则/档案同住自有配置目录；数据文件 mtime 热加载
/// 语义见批次三统一）。数据驱动纪律：动作即数据，新打法入库即可用，
/// 引擎零动作假设。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionDef {
    pub schema_version: u32,
    pub action_id: String,
    pub title: String,
    /// strike / recon / privilege / credential / custom。
    pub category: String,
    /// low / medium / high / critical。
    pub risk: String,
    #[serde(default)]
    pub note: String,
    pub steps: Vec<ActionStep>,
}

impl ActionDef {
    /// 结构校验（fail-loud——坏动作在装载/运行前被看见，不半执行）。
    pub fn validate(&self) -> Result<(), String> {
        crate::native_plugin::validate_bare_name(&self.action_id)
            .map_err(|e| format!("动作 {} action_id 非法（进文件名）: {e}", self.action_id))?;
        if !action_category::ALL.contains(&self.category.as_str()) {
            return Err(format!(
                "动作 {} category 必须是 {} 之一",
                self.action_id,
                action_category::ALL.join("|")
            ));
        }
        if !action_risk::ALL.contains(&self.risk.as_str()) {
            return Err(format!(
                "动作 {} risk 必须是 {} 之一",
                self.action_id,
                action_risk::ALL.join("|")
            ));
        }
        if self.steps.is_empty() {
            return Err(format!("动作 {} steps 不能为空", self.action_id));
        }
        if self.steps.len() > 32 {
            return Err(format!("动作 {} steps 超帽（≤32）", self.action_id));
        }
        let mut seen = std::collections::BTreeSet::new();
        for s in &self.steps {
            if !action_step_kind::ALL.contains(&s.kind.as_str()) {
                return Err(format!(
                    "动作 {} 步骤 {} kind 必须是 {} 之一",
                    self.action_id,
                    s.step_id,
                    action_step_kind::ALL.join("|")
                ));
            }
            if !action_on_fail::ALL.contains(&s.on_fail.as_str()) {
                return Err(format!(
                    "动作 {} 步骤 {} on_fail 必须是 {} 之一",
                    self.action_id,
                    s.step_id,
                    action_on_fail::ALL.join("|")
                ));
            }
            if s.title.trim().is_empty() || s.title.chars().count() > 128 {
                return Err(format!(
                    "动作 {} 步骤 {} title 必须非空且 ≤128 字符",
                    self.action_id, s.step_id
                ));
            }
            if s.kind == action_step_kind::REQUEST
                && s.args.get("url").is_none_or(|u| u.trim().is_empty())
            {
                return Err(format!(
                    "动作 {} 步骤 {} 是 request 型——args.url 必填",
                    self.action_id, s.step_id
                ));
            }
            if !seen.insert(s.step_id.as_str()) {
                return Err(format!(
                    "动作 {} 步骤 step_id 重复: {}",
                    self.action_id, s.step_id
                ));
            }
        }
        Ok(())
    }

    /// 列表投影（steps 不出列表面——详情面出）。
    pub fn project(&self) -> serde_json::Value {
        serde_json::json!({
            "schema_version": self.schema_version,
            "action_id": self.action_id,
            "title": self.title,
            "category": self.category,
            "risk": self.risk,
            "note": self.note,
            "steps_count": self.steps.len(),
        })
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

/// 通用占位符渲染（动作/契约步骤参数模板面）。vars 是变量表——渲染为
/// 单遍扫描：命中 `{key}`（key ∈ vars）换成值并跳过整段占位符，**替换
/// 产物不参与后续匹配**（与 render_template 同纪律）；未识别的 `{...}`
/// 原样保留。值原样替换不编码——编码是落位方职责（url 走 percent、
/// body 字面）。变量名合法性随数据文件校验面（见管道契约校验）。
pub fn render_placeholders(template: &str, vars: &BTreeMap<String, String>) -> String {
    if vars.is_empty() {
        return template.to_string();
    }
    let mut out = String::with_capacity(template.len() + 32);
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
                // 占位符键 ≤64 字符（数据校验面同帽）——窗内找闭合 `}`。
                let close = tail.find('}').filter(|&i| i <= 65);
                let hit = close.and_then(|i| {
                    let key = &tail[1..i];
                    vars.get(key).map(|v| (v.clone(), i + 1))
                });
                match hit {
                    Some((v, len)) => {
                        out.push_str(&v);
                        rest = &tail[len..];
                    }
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

/// 动作运行记录 schema 版本。
pub const ACTION_RUN_SCHEMA_VERSION: u32 = 1;

/// 动作运行单步记录（act_run 落档面——输出按帽截断，全量在现场响应里）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionRunStep {
    pub step_id: String,
    pub title: String,
    pub kind: String,
    pub ok: bool,
    /// expect 后置条件判定（true = 满足 / 未声明；false = output_contains 未命中）。
    pub expect_ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    pub output: String,
    pub output_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 动作运行记录（`<data>/attack/action_runs/<run_id>.json`——历史持久 +
/// 帽裁最旧；动作执行是同步的，记录落档供动作面板历史页与审计回查）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActionRun {
    pub schema_version: u32,
    pub run_id: String,
    pub action_id: String,
    pub action_title: String,
    pub category: String,
    pub risk: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    pub started_ms: u64,
    pub finished_ms: u64,
    pub ok: bool,
    pub steps: Vec<ActionRunStep>,
}

impl ActionRun {
    /// 历史投影（steps 不出列表页——详情面出）。
    pub fn project(&self) -> serde_json::Value {
        serde_json::json!({
            "run_id": self.run_id,
            "action_id": self.action_id,
            "action_title": self.action_title,
            "category": self.category,
            "risk": self.risk,
            "entry_id": self.entry_id,
            "target_id": self.target_id,
            "started_ms": self.started_ms,
            "finished_ms": self.finished_ms,
            "ok": self.ok,
            "steps_count": self.steps.len(),
        })
    }
}

/// 流水线步骤类型词表（批次三 B——动作两型上加声明位）：exec = 经入口
/// 执行通道发命令 / request = 直发 HTTP（执行臂本批落地）；script = 操作机
/// 本地脚本（D6 接入缝，批次 D 落地执行臂）/ harvest = 缴获收割（批次 E
/// 接线）——后两型契约可声明，pipe_run 前置诚实拒（不半执行）。
pub mod pipe_step_kind {
    pub const EXEC: &str = "exec";
    pub const REQUEST: &str = "request";
    pub const SCRIPT: &str = "script";
    pub const HARVEST: &str = "harvest";
    pub const ALL: [&str; 4] = [EXEC, REQUEST, SCRIPT, HARVEST];
}

/// 流水线运行实例状态词表（running = 步进中 / done = 全步成功 /
/// failed = 有步败 / cancelled = 取消或急停中止）。
pub mod pipe_run_status {
    pub const RUNNING: &str = "running";
    pub const DONE: &str = "done";
    pub const FAILED: &str = "failed";
    pub const CANCELLED: &str = "cancelled";
    /// 值域清单（schema 文档面；Rust 侧无 validate 消费点——终态是
    /// worker 收口单向推导，不校验）。
    #[allow(dead_code)]
    pub const ALL: [&str; 4] = [RUNNING, DONE, FAILED, CANCELLED];
}

/// 流水线契约占位符单一真相源（D2 拍板七键）——pipe_validate 按此表 +
/// 契约声明 vars 查占位符拼写；表外占位符 = 拒存（typo 保存时被看见，
/// 不静默留字面）。payload_base/payload_token 属载荷分发面（批次 D 注入
/// 真实值——本批运行期原样保留 + 诚实注记）。cmd = exec 步调用方命令
/// 注入位（运行期由 cmd 参数填）。
pub const PIPE_PLACEHOLDERS_KNOWN: [&str; 7] = [
    "target",
    "target_host",
    "entry_id",
    "flag_dir",
    "payload_base",
    "payload_token",
    "round",
];

/// 流水线步骤期望后置条件（输出包含子串全命中 + 可选期望状态码）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PipeExpect {
    #[serde(default)]
    pub output_contains: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expects_code: Option<u16>,
}

/// 流水线步骤（契约执行单元）。args 为参数模板表：exec 型键 = `cmd`；
/// request 型键 = `url`/`method`/`body`/`headers`/`timeout_secs`。degrade
/// 为声明降级链 v1 = `["retry:N"]`（N 1..=10——步败重试 N 次；备用端点/
/// 备用方式两臂 schema 预留，执行面批次五随 AI 代班落地）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipeStep {
    pub step_id: String,
    pub title: String,
    /// exec / request / script / harvest。
    pub kind: String,
    #[serde(default)]
    pub args: BTreeMap<String, String>,
    #[serde(default)]
    pub expect: PipeExpect,
    /// abort / continue。
    #[serde(default = "default_action_on_fail")]
    pub on_fail: String,
    #[serde(default)]
    pub degrade: Vec<String>,
}

/// 流水线契约（`<config>/pipes/<pipe_id>.json`——pipe_save 保存即校验，
/// 非法拒存；手编文件走 pipe_list 装载同 fail-loud 列 errors）。扇出 =
/// 契约 × 目标清单，每目标一个运行实例（执行实例控制面）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipeDef {
    pub schema_version: u32,
    pub pipe_id: String,
    pub title: String,
    /// low / medium / high / critical（UI 分档展示；宿主审批闸照常）。
    pub risk: String,
    #[serde(default)]
    pub note: String,
    /// 契约声明的调用方变量名（{user}/{pass} 类——占位符校验放行集；
    /// 运行期由调用方 vars 注入，未注入原样保留 + 诚实注记）。
    #[serde(default)]
    pub vars: Vec<String>,
    pub steps: Vec<PipeStep>,
    /// AI 代班确认标记（默认 false = 代班禁用——§2.4 红线「开关默认禁止」
    /// 的契约层形态）。任一步骤降级链声明 ai:takeover 臂时必须 true（校验
    /// 闸）；运行期还有审批两路（显式当场批 / 挂靠已批计划预授权）。
    #[serde(default)]
    pub takeover_ack: bool,
}

/// 降级链臂（v2 声明式穷尽序列——重试 → 备用端点 → 备用方式 AI 代班）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DegradeArm {
    /// `retry:N`——首发后的重试预算（1..=10）。
    Retry(u32),
    /// `entry:alt` 备用端点臂——exec 步换同目标下一入口重跑。
    EntryAlt,
    /// `ai:takeover` 备用方式臂——恒链尾；AI 现场生成命令经同入口机械执行。
    AiTakeover,
}

/// 降级链 v2 臂表解析（声明式穷尽判据——穷尽 = 声明臂序列全跑完，纯声明
/// 驱动无模糊判断）。语法：`retry:N`（至多一条）/ `entry:alt`（仅 exec 步）
/// / `ai:takeover`（恒链尾 + 契约 takeover_ack 确认）；同臂重复 / 链长 >4 拒。
pub fn parse_degrade_arms(
    pipe_id: &str,
    step_id: &str,
    kind: &str,
    degrade: &[String],
) -> Result<Vec<DegradeArm>, String> {
    const DEGRADE_ARMS_CAP: usize = 4;
    if degrade.len() > DEGRADE_ARMS_CAP {
        return Err(format!(
            "契约 {pipe_id} 步骤 {step_id} degrade 链超帽（≤{DEGRADE_ARMS_CAP} 臂，现 {}）",
            degrade.len()
        ));
    }
    let mut arms: Vec<DegradeArm> = Vec::new();
    for d in degrade {
        let arm = if let Some(n) = d.strip_prefix("retry:") {
            if arms.iter().any(|a| matches!(a, DegradeArm::Retry(_))) {
                return Err(format!(
                    "契约 {pipe_id} 步骤 {step_id} degrade retry 臂至多一条（多段重试合并为单条 retry:N）"
                ));
            }
            let n: u32 = n.parse().map_err(|_| {
                format!(
                    "契约 {pipe_id} 步骤 {step_id} degrade 项非法: {d}（语法 = retry:N / entry:alt / ai:takeover）"
                )
            })?;
            if !(1..=10).contains(&n) {
                return Err(format!(
                    "契约 {pipe_id} 步骤 {step_id} degrade retry:N 的 N 越域（1..=10，现 {n}）"
                ));
            }
            DegradeArm::Retry(n)
        } else if d == "entry:alt" {
            if kind != pipe_step_kind::EXEC {
                return Err(format!(
                    "契约 {pipe_id} 步骤 {step_id} degrade entry:alt 备用端点臂仅 exec 步合法（现 kind={kind}）"
                ));
            }
            DegradeArm::EntryAlt
        } else if d == "ai:takeover" {
            DegradeArm::AiTakeover
        } else {
            return Err(format!(
                "契约 {pipe_id} 步骤 {step_id} degrade 项非法: {d}（语法 = retry:N / entry:alt / ai:takeover）"
            ));
        };
        if arms.contains(&DegradeArm::AiTakeover) {
            return Err(format!(
                "契约 {pipe_id} 步骤 {step_id} degrade ai:takeover 必须是链尾臂（其后不得再声明）"
            ));
        }
        if arms.contains(&arm) {
            return Err(format!("契约 {pipe_id} 步骤 {step_id} degrade 臂重复: {d}"));
        }
        arms.push(arm);
    }
    Ok(arms)
}

/// 扫描文本里的 `{ident}` 占位符（ident = 小写开头的 `[a-z_][a-z0-9_]*`；
/// `${ident}` shell 变量语法豁免——花括号紧随 `$` 不算占位符）。占位符
/// 校验与渲染共用此口径：大写/花体不是占位符（字面保留），args 模板里
/// 写小写花括号串（如 flag{} 样例字面）会被当占位符——契约模板按约定
/// 不放字面样例。
pub fn scan_placeholders(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '{' && (i == 0 || chars[i - 1] != '$') {
            let mut j = i + 1;
            let mut name = String::new();
            while j < chars.len()
                && name.chars().count() < 64
                && (chars[j].is_ascii_alphanumeric() || chars[j] == '_')
            {
                name.push(chars[j]);
                j += 1;
            }
            let ident_ok = name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c == '_');
            if ident_ok && j < chars.len() && chars[j] == '}' {
                out.push(name);
                i = j; // 循环尾 +1 = 跳过闭括号
            }
        }
        i += 1;
    }
    out
}

impl PipeDef {
    /// 结构校验（fail-loud——pipe_save 保存即校验非法拒存；手编文件装载
    /// 时同此口径）。占位符全查：args 模板里每个 `{ident}` 必须在已知表
    /// ∪ 契约声明 vars ∪ {cmd} 内（script 型步额外放行运行期注入位
    /// {payload_path}）。
    pub fn validate(&self) -> Result<(), String> {
        crate::native_plugin::validate_bare_name(&self.pipe_id)
            .map_err(|e| format!("契约 {} pipe_id 非法（进文件名）: {e}", self.pipe_id))?;
        if self.title.trim().is_empty() || self.title.chars().count() > 128 {
            return Err(format!("契约 {} title 必须非空且 ≤128 字符", self.pipe_id));
        }
        if !action_risk::ALL.contains(&self.risk.as_str()) {
            return Err(format!(
                "契约 {} risk 必须是 {} 之一",
                self.pipe_id,
                action_risk::ALL.join("|")
            ));
        }
        if self.steps.is_empty() {
            return Err(format!("契约 {} steps 不能为空", self.pipe_id));
        }
        if self.steps.len() > 32 {
            return Err(format!("契约 {} steps 超帽（≤32）", self.pipe_id));
        }
        let mut seen = std::collections::BTreeSet::new();
        for s in &self.steps {
            if !pipe_step_kind::ALL.contains(&s.kind.as_str()) {
                return Err(format!(
                    "契约 {} 步骤 {} kind 必须是 {} 之一",
                    self.pipe_id,
                    s.step_id,
                    pipe_step_kind::ALL.join("|")
                ));
            }
            if !action_on_fail::ALL.contains(&s.on_fail.as_str()) {
                return Err(format!(
                    "契约 {} 步骤 {} on_fail 必须是 {} 之一",
                    self.pipe_id, s.step_id, s.on_fail
                ));
            }
            if s.title.trim().is_empty() || s.title.chars().count() > 128 {
                return Err(format!(
                    "契约 {} 步骤 {} title 必须非空且 ≤128 字符",
                    self.pipe_id, s.step_id
                ));
            }
            if s.kind == pipe_step_kind::REQUEST
                && s.args.get("url").is_none_or(|u| u.trim().is_empty())
            {
                return Err(format!(
                    "契约 {} 步骤 {} 是 request 型——args.url 必填",
                    self.pipe_id, s.step_id
                ));
            }
            // 降级链 v2：声明式穷尽序列（重试 → 备用端点 → 备用方式 AI 代
            // 班）；代班臂契约层确认闸（§2.4 红线——开关默认禁止）。
            if !s.degrade.is_empty() {
                let has_takeover = s.degrade.iter().any(|d| d == "ai:takeover");
                parse_degrade_arms(&self.pipe_id, &s.step_id, &s.kind, &s.degrade)?;
                if has_takeover && !self.takeover_ack {
                    return Err(format!(
                        "契约 {} 步骤 {} 声明 ai:takeover 代班臂但契约未带确认标记（takeover_ack=true）——AI 代班默认禁止，契约确认后随运行期审批两路生效",
                        self.pipe_id, s.step_id
                    ));
                }
            }
            if !seen.insert(s.step_id.as_str()) {
                return Err(format!(
                    "契约 {} 步骤 step_id 重复: {}",
                    self.pipe_id, s.step_id
                ));
            }
        }
        let mut allow: std::collections::BTreeSet<&str> =
            PIPE_PLACEHOLDERS_KNOWN.iter().copied().collect();
        allow.insert("cmd");
        for v in &self.vars {
            crate::native_plugin::validate_bare_name(v)
                .map_err(|e| format!("契约 {} 声明变量 {v} 非法: {e}", self.pipe_id))?;
            allow.insert(v.as_str());
        }
        for s in &self.steps {
            // script 型运行期注入位：{payload_path}（script_execute 落临时
            // 文件后注入实际路径）——仅 script 型步合法，其余型仍拒。
            let mut allow_step = allow.clone();
            if s.kind == pipe_step_kind::SCRIPT {
                allow_step.insert("payload_path");
            }
            for (k, val) in &s.args {
                for ph in scan_placeholders(val) {
                    if !allow_step.contains(ph.as_str()) {
                        return Err(format!(
                            "契约 {} 步骤 {} args.{k} 含未知占位符 {{{ph}}}——已知表 {} + 声明 vars（{}）；字面花括号样例不要写进模板",
                            self.pipe_id,
                            s.step_id,
                            PIPE_PLACEHOLDERS_KNOWN.join("/"),
                            self.vars.join("/")
                        ));
                    }
                }
            }
        }
        Ok(())
    }

    /// 列表投影（steps 不出列表面——详情面出）。
    pub fn project(&self) -> serde_json::Value {
        serde_json::json!({
            "schema_version": self.schema_version,
            "pipe_id": self.pipe_id,
            "title": self.title,
            "risk": self.risk,
            "note": self.note,
            "vars": self.vars,
            "steps_count": self.steps.len(),
        })
    }
}

pub const PIPE_RUN_SCHEMA_VERSION: u32 = 1;

/// 流水线运行实例单步记录（attempts 记声明降级链实耗次数——含首发）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipeRunStep {
    pub step_id: String,
    pub title: String,
    pub kind: String,
    pub ok: bool,
    pub expect_ok: bool,
    pub attempts: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    pub output: String,
    pub output_truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// AI 代班执行标记（ai:takeover 臂过闸执行 = true——§2.4 红线「标记待
    /// 修」；机械修复后人工重跑交还，插件不自动交还）。
    #[serde(default)]
    pub taken_over: bool,
}

/// 流水线运行实例（执行实例控制面：pipe_runs 历史 + pipe_cancel 句柄 +
/// pipe_run_get 进度/详情；每步完成即写透——运行中可读进度）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PipeRun {
    pub schema_version: u32,
    pub run_id: String,
    pub pipe_id: String,
    pub pipe_title: String,
    pub risk: String,
    /// running / done / failed / cancelled。
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    pub steps_total: u32,
    pub started_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_ms: Option<u64>,
    pub ok: bool,
    pub steps: Vec<PipeRunStep>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl PipeRun {
    /// 历史投影（steps 不出列表页——详情面出）。
    pub fn project(&self) -> serde_json::Value {
        serde_json::json!({
            "run_id": self.run_id,
            "pipe_id": self.pipe_id,
            "pipe_title": self.pipe_title,
            "risk": self.risk,
            "status": self.status,
            "entry_id": self.entry_id,
            "target_id": self.target_id,
            "steps_total": self.steps_total,
            "steps_done": self.steps.len(),
            "started_ms": self.started_ms,
            "finished_ms": self.finished_ms,
            "ok": self.ok,
        })
    }
}

// ---------------------------------------------------------------------------
// 诊断档（批次五 B——失败流水线巡检落档：机械首坏步先行 + AI 臂结论与
// 契约修订提案。红线：提案只落档供人执行 pipe_save，插件永不自动应用）
// ---------------------------------------------------------------------------

pub const DIAG_SCHEMA_VERSION: u32 = 1;

/// 诊断档记录（一诊断一文件——`diagnostics/d<ts_ms>_<run_id>.json`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagRecord {
    pub schema_version: u32,
    pub diag_id: String,
    pub run_id: String,
    pub pipe_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_id: Option<String>,
    /// 源实例终态（failed / cancelled——running 拒诊）。
    pub status: String,
    pub created_ms: u64,
    /// 首坏步（首个 `!ok || !expect_ok` 的 step_id；全绿实例不会落档）。
    pub first_bad_step: String,
    /// 机械症状标记（exit code / expect 未命中子串 / error 原文）。
    pub symptoms: Vec<String>,
    /// 全步紧凑概览（诊断视图 + AI 臂输入同源）。
    pub steps_summary: Vec<DiagStep>,
    /// AI 臂结论（机械兜底或不可解析 = None——诚实缺位）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ai: Option<serde_json::Value>,
    pub notes: Vec<String>,
}

/// 诊断档单步紧凑概览。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagStep {
    pub step_id: String,
    pub kind: String,
    pub ok: bool,
    pub expect_ok: bool,
    pub attempts: u32,
    #[serde(default)]
    pub taken_over: bool,
}

// ---------------------------------------------------------------------------
// 周期调度 + 行动计划（批次 C——调度表/计划表同数据文件语义：保存即校验 +
// mtime 热重载，执行中用已加载版本、下一轮生效）
// ---------------------------------------------------------------------------

pub const SCHED_SCHEMA_VERSION: u32 = 1;

/// 调度触发三型词表。
pub mod sched_kind {
    /// 轮次锚定（档案 RoundAnchor + 轮内偏移；维护窗口避让推迟到窗口尾）。
    pub const ROUND: &str = "round_anchored";
    /// 固定间隔（装载即重臂——锚点 = 装载/启用时刻，历史欠账不补）。
    pub const INTERVAL: &str = "interval";
    /// 事件触发（重置疑似 → 冷却窗口内自动重打）。
    pub const EVENT_RESET: &str = "event_reset";
    pub const ALL: [&str; 3] = [ROUND, INTERVAL, EVENT_RESET];
}

/// 调度触发参数域（保存即校验硬闸——防风暴/防漂移配置）。
pub const SCHED_INTERVAL_MIN_SECS: u64 = 30;
pub const SCHED_INTERVAL_MAX_SECS: u64 = 86_400;
pub const SCHED_OFFSET_MAX_SECS: u64 = 86_400;
pub const SCHED_COOLDOWN_MAX_SECS: u64 = 86_400;

/// 调度条目（schedules.json 单条）。计划挂靠 = 免审自动化存在的唯一凭证
/// （红线：启用必须挂 approved 计划——无批拒臂）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Schedule {
    #[serde(default = "default_sched_schema_version")]
    pub schema_version: u32,
    pub sched_id: String,
    pub title: String,
    pub kind: String,
    /// 运行闸（启用走 schedule_enable——计划批准闸在臂上，保存恒 false；
    /// default 兼容工具入参省略形态）。
    #[serde(default)]
    pub enabled: bool,
    /// 挂靠计划（enable 闸验 approved 且 cover 含本调度）。
    pub plan_id: String,
    /// 发什么：流水线契约 + 扇出目标/入口 + 调用方变量（fire = pipe_run 同参）。
    pub pipe_id: String,
    pub target_ids: Vec<String>,
    #[serde(default)]
    pub entry_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    /// round_anchored：轮内偏移秒（0 = 轮首发车；落维护窗口推迟到窗口尾）。
    #[serde(default)]
    pub round_offset_secs: u64,
    /// interval：间隔秒。
    #[serde(default)]
    pub interval_secs: u64,
    /// event_reset：冷却秒（窗口内重复重置疑似不再排队）。
    #[serde(default)]
    pub cooldown_secs: u64,
    // ---- 引擎写回运行态（操作员手写可省——热重载/引擎回写兼容）----
    /// 上次发车点消费毫秒（引擎回写；**成败同记**——last_result 区分成败；
    /// 发车点一次性消费，闸拒不会逐 tick 重试）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_fired_ms: Option<u64>,
    /// round_anchored 型上次发车点所属轮次（引擎回写；成败同记；缺席 =
    /// 从未到点消费）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_round_fired: Option<u64>,
    /// 最近一次发车摘要（run_ids / 错误原文——诚实面；引擎回写）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_result: Option<serde_json::Value>,
}

fn default_sched_schema_version() -> u32 {
    SCHED_SCHEMA_VERSION
}

impl Schedule {
    /// 字段域校验（装载与保存**共用单一真相源**）：词表/参数域/挂靠形态全查。
    /// 不含「草稿闸」——装载期启用中调度是引擎回写的盘上常态（enable 后
    /// save_schedules 落盘），enabled 闸只在工具保存路径生效。
    pub fn validate_fields(&self) -> Result<(), String> {
        if self.schema_version != SCHED_SCHEMA_VERSION {
            return Err(format!(
                "调度 {} schema_version={}：本引擎只认 v{SCHED_SCHEMA_VERSION}",
                self.sched_id, self.schema_version
            ));
        }
        crate::native_plugin::validate_bare_name(&self.sched_id)
            .map_err(|e| format!("sched_id 非法: {e}"))?;
        if self.title.trim().is_empty() || self.title.chars().count() > 128 {
            return Err(format!("调度 {} title 必须非空且 ≤128 字符", self.sched_id));
        }
        if !sched_kind::ALL.contains(&self.kind.as_str()) {
            return Err(format!(
                "调度 {} kind 必须是 {} 之一",
                self.sched_id,
                sched_kind::ALL.join("|")
            ));
        }
        crate::native_plugin::validate_bare_name(&self.plan_id)
            .map_err(|e| format!("调度 {} plan_id 非法: {e}", self.sched_id))?;
        crate::native_plugin::validate_bare_name(&self.pipe_id)
            .map_err(|e| format!("调度 {} pipe_id 非法: {e}", self.sched_id))?;
        if self.target_ids.is_empty() || self.target_ids.len() > 16 {
            return Err(format!(
                "调度 {} target_ids 必须 1..=16 条（扇出帽对齐 pipe_run）",
                self.sched_id
            ));
        }
        match self.kind.as_str() {
            sched_kind::ROUND if self.round_offset_secs > SCHED_OFFSET_MAX_SECS => {
                return Err(format!(
                    "调度 {} round_offset_secs 越域（≤{SCHED_OFFSET_MAX_SECS}）",
                    self.sched_id
                ));
            }
            sched_kind::INTERVAL
                if !(SCHED_INTERVAL_MIN_SECS..=SCHED_INTERVAL_MAX_SECS)
                    .contains(&self.interval_secs) =>
            {
                return Err(format!(
                    "调度 {} interval_secs 越域（{SCHED_INTERVAL_MIN_SECS}..={SCHED_INTERVAL_MAX_SECS} 秒——下限防风暴）",
                    self.sched_id
                ));
            }
            sched_kind::EVENT_RESET if self.cooldown_secs > SCHED_COOLDOWN_MAX_SECS => {
                return Err(format!(
                    "调度 {} cooldown_secs 越域（≤{SCHED_COOLDOWN_MAX_SECS}）",
                    self.sched_id
                ));
            }
            _ => {}
        }
        for v in self.vars.keys() {
            crate::native_plugin::validate_bare_name(v)
                .map_err(|e| format!("调度 {} 声明变量 {v} 非法: {e}", self.sched_id))?;
        }
        Ok(())
    }

    /// 保存即校验（schedule_save 同源）：字段域 + 草稿闸（enabled 必 false
    /// ——启用走 schedule_enable 臂，计划批准闸在臂上）。
    pub fn validate(&self) -> Result<(), String> {
        self.validate_fields()?;
        if self.enabled {
            return Err(format!(
                "调度 {} enabled 必须为 false（草稿保存；启用走 schedule_enable——计划批准闸在臂上）",
                self.sched_id
            ));
        }
        Ok(())
    }

    /// 列表投影（运行态在场——调度器停走原因见 schedule_list 投影）。
    pub fn project(&self) -> serde_json::Value {
        serde_json::json!({
            "sched_id": self.sched_id,
            "title": self.title,
            "kind": self.kind,
            "enabled": self.enabled,
            "plan_id": self.plan_id,
            "pipe_id": self.pipe_id,
            "targets": self.target_ids.len(),
            "entry_id": self.entry_id,
            "last_fired_ms": self.last_fired_ms,
            "last_round_fired": self.last_round_fired,
            "last_result": self.last_result,
        })
    }
}

pub const PLAN_SCHEMA_VERSION: u32 = 1;

/// 行动计划状态词表。
pub mod plan_status {
    /// 已提案（待批）。
    pub const PROPOSED: &str = "proposed";
    /// 已批准（免审自动化凭证）。
    pub const APPROVED: &str = "approved";
    /// 已撤销（操作员撤 / 被新批准计划覆盖自动撤）。
    pub const REVOKED: &str = "revoked";
    /// 已失效（赛后归档整体失效）。
    pub const INVALID: &str = "invalid";
    pub const ALL: [&str; 4] = [PROPOSED, APPROVED, REVOKED, INVALID];
}

/// 行动计划（plans.json 单条）——批量预授权凭证：批准即对 cover 清单内的
/// 调度放行免逐发审批；全程 key_event 留痕；超计划动作照走逐发。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Plan {
    #[serde(default = "default_plan_schema_version")]
    pub schema_version: u32,
    /// 计划号（缺席/空串 = plan_save 臂自动生成——工具入参省略形态与数据
    /// 文件同解；盘上条目漏写仍被 validate 的裸名闸诚实拒）。
    #[serde(default)]
    pub plan_id: String,
    pub title: String,
    #[serde(default)]
    pub note: String,
    /// 覆盖的调度 id 清单（enable 闸验在场；批准时覆盖面交集旧批自动撤）。
    #[serde(default)]
    pub cover: Vec<String>,
    /// 凭证态（引擎管理——plan_save 恒 proposed；default 兼容工具入参形态）。
    #[serde(default)]
    pub status: String,
    /// 批准留痕（at_ms + 操作员署名）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approved: Option<serde_json::Value>,
    /// 撤销/失效留痕（reason 必带）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked: Option<serde_json::Value>,
    #[serde(default)]
    pub created_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_ms: Option<u64>,
}

fn default_plan_schema_version() -> u32 {
    PLAN_SCHEMA_VERSION
}

impl Plan {
    /// 结构校验（plan_save 同源；状态机转移在 engine 臂）。
    pub fn validate(&self) -> Result<(), String> {
        if self.schema_version != PLAN_SCHEMA_VERSION {
            return Err(format!(
                "计划 {} schema_version={}：本引擎只认 v{PLAN_SCHEMA_VERSION}",
                self.plan_id, self.schema_version
            ));
        }
        crate::native_plugin::validate_bare_name(&self.plan_id)
            .map_err(|e| format!("plan_id 非法: {e}"))?;
        if self.title.trim().is_empty() || self.title.chars().count() > 128 {
            return Err(format!("计划 {} title 必须非空且 ≤128 字符", self.plan_id));
        }
        if !plan_status::ALL.contains(&self.status.as_str()) {
            return Err(format!(
                "计划 {} status 必须是 {} 之一",
                self.plan_id,
                plan_status::ALL.join("|")
            ));
        }
        for c in &self.cover {
            crate::native_plugin::validate_bare_name(c)
                .map_err(|e| format!("计划 {} cover 项 {c} 非法: {e}", self.plan_id))?;
        }
        Ok(())
    }

    /// 列表投影。
    pub fn project(&self) -> serde_json::Value {
        serde_json::json!({
            "plan_id": self.plan_id,
            "title": self.title,
            "note": self.note,
            "cover": self.cover,
            "status": self.status,
            "approved": self.approved,
            "revoked": self.revoked,
            "created_ms": self.created_ms,
        })
    }
}

// ---------------------------------------------------------------------------
// 载荷库 + 分发服务 + 情报库（批次 D）
// ---------------------------------------------------------------------------

pub const PAYLOAD_SCHEMA_VERSION: u32 = 1;

/// 载荷单条体积帽（1 MiB——脚本/小件库；不是固件仓库，截在此诚实报错）。
pub const PAYLOAD_MAX_BYTES: usize = 1024 * 1024;

/// 拉取/敲门 token 长度（hex 字符数——256 位摘要空间取前 40 位十六进制）。
pub const PAYLOAD_TOKEN_HEX_LEN: usize = 40;

/// 敲门开放窗口秒数（/k/ 命中后源 IP 可拉取 /p/ 的时长；进程内存态）。
pub const PAYLOAD_KNOCK_WINDOW_SECS: u64 = 300;

/// 分发服务默认监听口（payload_serve 显式 port=0 走系统临时口）。
pub const PAYLOAD_DEFAULT_PORT: u16 = 47777;

/// 载荷库条目（payloads/manifest.json 清单单条 + payloads/blobs/<sha256>
/// 内容寻址 blob）。payload_id 是操作员引用名；sha256 是 blob 真相——同
/// 内容多 id 共享同一 blob，移除按引用计数（最后一引用才删盘）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PayloadEntry {
    pub payload_id: String,
    pub sha256: String,
    pub size: u64,
    #[serde(default)]
    pub note: String,
    /// 混淆形态（none|b64|xor；空 = legacy none——旧清单零迁移）。
    #[serde(default)]
    pub obf: String,
    /// xor 循环密钥（16..=64 字符——操作机本地清单留存；project 投影
    /// 不回 key：拉取端随 key 预置，清单/serve 响应永不携带）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obf_key: Option<String>,
    pub added_ms: u64,
}

impl PayloadEntry {
    /// 条目校验（装载与写入口共用——manifest 是引擎写入面，手编文件
    /// 装载同口径诚实拒）。
    pub fn validate(&self) -> Result<(), String> {
        crate::native_plugin::validate_bare_name(&self.payload_id)
            .map_err(|e| format!("payload_id 非法: {e}"))?;
        if self.sha256.len() != 64 || !self.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "载荷 {} sha256 必须是 64 位十六进制",
                self.payload_id
            ));
        }
        if self.size == 0 {
            return Err(format!("载荷 {} size 必须大于 0", self.payload_id));
        }
        let obf = if self.obf.is_empty() {
            payload_obf::NONE
        } else {
            self.obf.as_str()
        };
        if !payload_obf::ALL.contains(&obf) {
            return Err(format!(
                "载荷 {} obf 词表越界: {}（允许 none|b64|xor；空 = none 兼容旧清单）",
                self.payload_id, self.obf
            ));
        }
        if obf == payload_obf::XOR {
            match &self.obf_key {
                Some(k) if (16..=64).contains(&k.chars().count()) => {}
                Some(k) => {
                    return Err(format!(
                        "载荷 {} xor obf_key 须 16..=64 字符（现 {}）",
                        self.payload_id,
                        k.chars().count()
                    ));
                }
                None => {
                    return Err(format!("载荷 {} obf=xor 必须带 obf_key", self.payload_id));
                }
            }
        }
        Ok(())
    }

    /// 列表投影（sha256 截前 16 位——完整性真相在 blob 文件名，展示层短哈希）。
    pub fn project(&self) -> serde_json::Value {
        serde_json::json!({
            "payload_id": self.payload_id,
            "sha256": self.sha256,
            "sha16": &self.sha256[..16],
            "size": self.size,
            "note": self.note,
            "obf": if self.obf.is_empty() {
                payload_obf::NONE
            } else {
                &self.obf
            },
            "added_ms": self.added_ms,
        })
    }
}

/// 脚本临时文件扩展名（script 步/script_run 共用）：缺省 bin（sh 不挑
/// 后缀）；cmd 形态必须 bat/cmd（Windows 批处理按扩展名认执行语义）。
pub fn script_ext_valid(ext: &str) -> Result<(), String> {
    if ext.is_empty() || !ext.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(format!(
            "ext 非法: {ext}（只放行字母数字——防路径拼接；cmd 形态给 bat）"
        ));
    }
    Ok(())
}

pub const PAYLOAD_SERVER_SCHEMA_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// 回连监听（CS——反弹执行件回连的接受面；flag 之外的第二种交付物：
// 靶站无得分物时，交付物 = 会话控制面）
// ---------------------------------------------------------------------------

/// 回连监听服务状态（`<data>/cshell.json`——重启恢复上次启停态，payload_server
/// 同形态）。会话是活连接资源——进程内存态不落盘（重启丢会话 = 诚实边界；
/// 执行件仍在目标侧，重触发即重建会话）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CsServerState {
    pub schema_version: u32,
    pub enabled: bool,
    pub port: u16,
    /// 回连预共享 token（执行件问候行首段比对——监听面不被网络扫描器白嫖；
    /// 首次启用生成，状态文件在场即复用；轮换 = 手删该文件后重新 cs_listen）。
    #[serde(default)]
    pub token: String,
}

pub const CS_SERVER_SCHEMA_VERSION: u32 = 1;
/// 回连监听缺省口。
pub const CS_DEFAULT_PORT: u16 = 4444;
/// cs_exec 命令字符帽（控制面短句——超帽走脚本缝/payload 通道）。
pub const CS_CMD_CHARS_CAP: usize = 512;
/// cs_exec 回读输出字符帽（会话预览面——整量取证走 entry_exec/缴获链）。
pub const CS_EXEC_OUTPUT_CAP: usize = 4096;
/// 问候行字符帽（身份行是单行短串——超帽截断）。
pub const CS_GREETING_CHARS_CAP: usize = 256;
/// cs_wait 等待窗帽（秒——执行件触发到回连通常亚秒级）。
pub const CS_WAIT_CAP_SECS: u64 = 120;
/// cs_exec 单命令超时帽（秒——交互命令不是长任务承载面）。
pub const CS_EXEC_TIMEOUT_CAP_SECS: u64 = 120;
/// 活会话数帽（连接资源上限——超帽拒新会话不挤占既有）。
pub const CS_SESSIONS_CAP: usize = 16;
/// 握手并发帽（问候 8s 窗内同时在途的连接数——线程数上限，防握手洪泛）。
pub const CS_HANDSHAKE_CAP: usize = 32;
/// 问候行魔数（协议版本段——`GC1 <token> <identity>`）。
pub const CS_MAGIC_GREETING: &str = "GC1";
/// 结果帧头魔数（`GC2 <exit_code> <output_len>\n` + output_len 字节输出——
/// 长度前缀切帧，输出正文不含协议标记，命令输出再像协议也不会误切）。
pub const CS_MAGIC_FRAME: &str = "GC2";
/// 结果帧头行字节帽（`GC2 <i64> <u32>\n` 远小于此——超帽 = 异端）。
pub const CS_FRAME_HEADER_BYTES_CAP: usize = 64;
/// 结果帧长度字段合法上限（字节——执行件自帽同值；超帽 = 异端断链）。
pub const CS_FRAME_OUTPUT_BYTES_MAX: u64 = 65536;
/// cs_exec 回读输出保留字节帽（帽内字节进 UTF-8 lossy 转换后再按
/// 字符帽裁——多字节字符不被字符帽截成乱码的前提是字节窗够宽）。
pub const CS_FRAME_KEEP_BYTES: usize = CS_EXEC_OUTPUT_CAP * 4;

// ---------------------------------------------------------------------------
// 回连执行件语言包（cs.tmpl——占位符契约与投放形态单一真相源）
// ---------------------------------------------------------------------------

/// 回连执行件模板文件名（`<config>/language/<lang>/cs.tmpl`——与 bd/gd
/// 同目录约定；三件不同文件名不同标记）。
pub const CS_TEMPLATE_FILE: &str = "cs.tmpl";
/// cs.tmpl 占位符全集（渲染器只认这三枚——其余 `{ident}` 形态 loud 拒）。
pub const CS_PLACEHOLDERS: [&str; 3] = ["callback_host", "callback_port", "token"];

/// 回连执行件投放形态词表。
pub mod cs_launch_mode {
    /// http-drop：multipart 投送执行件到无校验上传面 + GET 触发（执行件
    /// 由 Web 容器解析运行——php/jsp/asp/aspx）。
    pub const HTTP_DROP: &str = "http-drop";
    /// exec-drop：经执行通道写入目标侧 + 后台脱管拉起（bash/python/node/
    /// php/powershell——已有命令执行面时的进程形态；不占 Web worker）。
    pub const EXEC_DROP: &str = "exec-drop";
    /// 全量词表（测试消费——新形态落表即被 CS_LANG_LAUNCH 全量扫描钉住）。
    #[cfg(test)]
    pub const ALL: [&str; 2] = [HTTP_DROP, EXEC_DROP];
}

/// 语言包 → 回连执行件投放形态 + 文件扩展（cs_launch 投放臂查表；
/// 未列语言 = 该包无 cs.tmpl 或不适用投放臂，诚实拒）。`bash` 包是
/// bash 方言执行件（`/dev/tcp` 回连）——dash/sh 无 `/dev/tcp`，包名点名
/// 解释器（exec-drop 拉起形态 `nohup bash '<path>' &`）。
pub const CS_LANG_LAUNCH: [(&str, &str, &[&str]); 8] = [
    ("php", ".php", &["http-drop", "exec-drop"]),
    ("jsp", ".jsp", &["http-drop"]),
    ("asp", ".asp", &["http-drop"]),
    ("aspx", ".aspx", &["http-drop"]),
    ("python", ".py", &["exec-drop"]),
    ("node", ".js", &["exec-drop"]),
    ("bash", ".sh", &["exec-drop"]),
    ("powershell", ".ps1", &["exec-drop"]),
];

/// 分发服务持久化状态（data_root/payload_server.json）——重启恢复上次
/// 启停态（enabled=true → supervisor 接管监听）；token/knock_token 首次
/// 启用时生成，数据文件在场即复用（轮换 = 手删该文件后重新 serve）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PayloadServerState {
    pub schema_version: u32,
    pub enabled: bool,
    pub port: u16,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub knock_token: String,
}

pub const INTEL_SCHEMA_VERSION: u32 = 1;

/// 情报条目（intel.json 单条）——指纹匹配键 → CVE → POC 载荷引用 → 攻击
/// 候选（「指纹→打法」机械主干：recon/probe 指纹集喂 intel_match 出候选；
/// AI 选型接入点批次五；在线源检索批次五）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntelEntry {
    pub intel_id: String,
    pub title: String,
    /// CVE 编号（可空——打法不一定挂 CVE）。
    #[serde(default)]
    pub cve: String,
    /// 指纹匹配键（≥1 条；匹配口径 = 双向大小写不敏感子串——输入指纹
    /// 含键或键含输入指纹都算命中，Web 根指纹粗粒度可用）。
    pub fingerprints: Vec<String>,
    /// POC 载荷引用（payload_id 或外部脚本名——候选只给引用不自动执行）。
    #[serde(default)]
    pub poc_ref: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub added_ms: u64,
}

impl IntelEntry {
    /// 条目校验（intel_add 与 intel.json 装载同源——手编热重载同口径诚实拒）。
    pub fn validate(&self) -> Result<(), String> {
        crate::native_plugin::validate_bare_name(&self.intel_id)
            .map_err(|e| format!("intel_id 非法: {e}"))?;
        if self.title.trim().is_empty() || self.title.chars().count() > 128 {
            return Err(format!("情报 {} title 必须非空且 ≤128 字符", self.intel_id));
        }
        if self.fingerprints.is_empty() {
            return Err(format!(
                "情报 {} fingerprints 必须 ≥1 条（无匹配键的条目不可命中）",
                self.intel_id
            ));
        }
        for f in &self.fingerprints {
            if f.trim().is_empty() || f.chars().count() > 128 {
                return Err(format!(
                    "情报 {} fingerprint 必须非空且 ≤128 字符: {f}",
                    self.intel_id
                ));
            }
        }
        Ok(())
    }

    /// 列表/候选投影。
    pub fn project(&self) -> serde_json::Value {
        serde_json::json!({
            "intel_id": self.intel_id,
            "title": self.title,
            "cve": self.cve,
            "fingerprints": self.fingerprints,
            "poc_ref": self.poc_ref,
            "note": self.note,
            "added_ms": self.added_ms,
        })
    }
}

/// percent-encoding（RFC 3986）：unreserved `A-Z a-z 0-9 - _ . ~` 之外
/// 全部按 UTF-8 字节编成 `%XX` 大写十六进制。
pub fn percent_encode(v: &str) -> String {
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

// ---------------------------------------------------------------------------
// 防守翼模型（批次四 A：文件监控 + 备份恢复）
// ---------------------------------------------------------------------------

/// 文件监控变化三态词表。
pub mod mon_change_kind {
    pub const ADDED: &str = "added";
    pub const MODIFIED: &str = "modified";
    pub const REMOVED: &str = "removed";
    /// 词表完备性锚点（投影面/审计面按名取态）。
    #[allow(dead_code)]
    pub const ALL: [&str; 3] = [ADDED, MODIFIED, REMOVED];
}

/// 基线条目（相对路径键；sha256 = 内容完整性真相；partial = 内容哈希
/// 越帽只记 size/mtime——诚实标注哈希不完整）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MonEntry {
    pub rel: String,
    pub size: u64,
    pub mtime_ms: u64,
    pub sha256: String,
    #[serde(default)]
    pub partial: bool,
}

/// 监控基线快照（`defense/monitor/baseline.json`——同根重采覆盖，无版本）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MonBaseline {
    pub schema_version: u32,
    /// 监控根（绝对路径、正斜杠归一）。
    pub root: String,
    pub taken_ms: u64,
    pub entries: Vec<MonEntry>,
    /// 采集期跳过条目注记（越帽/不可读——诚实面）。
    #[serde(default)]
    pub skipped: Vec<String>,
}

/// 自动巡逻欲态（`defense/monitor/watch.json`——重启恢复，payload_server
/// 先例：线程常驻读欲态，文件是唯一真相源）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MonWatchState {
    pub enabled: bool,
    /// 巡逻间隔秒（30..=3600）。
    pub interval_secs: u64,
    pub updated_ms: u64,
}

/// 备份版本记录（版本号 = 备份时刻 unix 毫秒——文件名即版本）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackupVersion {
    pub v: u64,
    pub sha256: String,
    pub size: u64,
}

/// 备份条目元数据（`defense/backups/<条目哈希>/meta.json`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackupMeta {
    /// 条目相对路径（监控根相对、正斜杠）。
    pub rel: String,
    pub versions: Vec<BackupVersion>,
}

/// 备份轮转策略（`defense/backups/policy.json`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct BackupPolicy {
    /// 每条目保留版本数（1..=50）。
    pub keep: u32,
    pub updated_ms: u64,
}

impl Default for BackupPolicy {
    fn default() -> Self {
        Self {
            keep: 5,
            updated_ms: 0,
        }
    }
}

/// 日志监听欲态（`defense/logtail.json`——重启恢复；线程常驻读欲态，
/// tail-only：首见路径从当前末尾起步，历史不回放）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LogTailState {
    pub enabled: bool,
    /// tail 路径表（绝对路径；access/auth/DB 日志可配）。
    #[serde(default)]
    pub paths: Vec<String>,
    pub updated_ms: u64,
}

/// 流量 tap 欲态（`defense/tap.json`——重启恢复；estop 停听纪律：急停期
/// 监听摘除端口释放，release 后下个周期重绑）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TapState {
    pub enabled: bool,
    /// 绑定地址（缺省回环——对外可见需显式给 0.0.0.0）。
    pub bind: String,
    /// 监听端口（0 = 系统临时端口——测试/临时形态）。
    pub listen_port: u16,
    /// 上游 host:port（转发目标）。
    pub upstream: String,
    pub updated_ms: u64,
}

/// 得分物外流告警欲态（`defense/exfil.json`——D9 形态规则：正则可配 +
/// 频控窗口去重；缺省通用 `flag{...}` 形）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExfilState {
    pub enabled: bool,
    /// 形态正则（None = 缺省通用 flag 形；启用时给定必须可编译）。
    #[serde(default)]
    pub pattern: Option<String>,
    pub updated_ms: u64,
}

/// 单条挂起记录（批次四 D——维护模式：目标改名隔离 + 到期自动恢复）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SuspendRow {
    /// 监控根相对路径（正斜杠归一；恢复时定位原文件）。
    pub rel: String,
    pub suspended_ms: u64,
    /// 到期恢复时刻（0 = 无到期——仅手动恢复）。
    #[serde(default)]
    pub resume_at_ms: u64,
}

/// 挂起清单（`defense/suspends.json`——持久化跨重启；调度扫描到期自动恢复）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SuspendLedger {
    pub rows: Vec<SuspendRow>,
    pub updated_ms: u64,
}

/// 单条哨兵台账行（批次四 E——记录件注册表；规则表全量在册以支撑
/// 升级覆盖/自愈重下发时重渲染，不回读哨兵文件反解析）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AssetRow {
    pub asset_id: String,
    /// 语言（语言包目录名——模板 `<config>/language/<lang>/gd.tmpl`）。
    pub lang: String,
    /// 哨兵文件绝对路径（正斜杠归一——台账主键）。
    pub path: String,
    /// 事件档路径（哨兵同目录 `<文件名>.events.jsonl`——哨兵运行时落盘面）。
    pub events_path: String,
    /// 拦截策略档（record=只记录 | block=命中阻断——记录+阻断两档）。
    pub mode: String,
    /// 规则表（`kind:needle` 复合串全量——重渲染单一真相源）。
    #[serde(default)]
    pub rules: Vec<String>,
    pub rules_version: u64,
    pub deployed_ms: u64,
    pub updated_ms: u64,
}

/// 哨兵台账（`defense/assets.json`——持久化跨重启；卸载即摘行）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AssetsLedger {
    pub rows: Vec<AssetRow>,
    pub updated_ms: u64,
}

#[cfg(test)]
mod tests;
