//! 事件载荷全量落盘（批 C 记录账本，2026-12-09 会话自管工具族计划 §四）。
//!
//! 缺陷定性（计划 C1）：消息是载荷唯一载体——webhook 内联截 1024B、proc 行
//! 截 512B、fs 合并清单只列 8 条、三闸丢弃不留底——被截断部分与被闸丢弃事件
//! **完全不可回查**。修复 = pump flush 处理每个 pending 时落一条全量记录，
//! `gate_result` 标注闸裁决——同一份账既解决「交付不全」又解决「被闸丢弃
//! 不可解释」。
//!
//! 路径：`<ws>/logs/events/<rule_id>/<ts_ms>_<seq>.json`（原子写：同目录
//! tmp + rename）。宿主侧直接 IO（不走工具层，logs 树宿主写既有语义）。
//!
//! 体积护栏（双保险）：
//! - 每规则 rolling keep-last-100（[`RecordSink`] 内存 FIFO + 盘上 seed，
//!   重启后首个 reserve 自愈对账）；
//! - logs_sweeper Events 族 TTL（`logs/events/{rule_id}/` 规则目录整删，
//!   目录 mtime 随新记录刷新——活跃规则保命、冷规则整目录清）。
//!
//! 最坏盘量 ≈ 50 规则 × 100 文件 × 8KB ≈ 40MB 有界。
//!
//! 诚实边界：
//! - **estop 冻结丢弃 / 热重载丢弃不落记录**——两者发生在 pending 原始积累
//!   层，flush 从未发生（release 后事件重新积累 / 消失规则 pending 原样
//!   清空，丢弃均已计入 stats）；
//! - entry 上界 [`MAX_ENTRIES_PER_RECORD`]：合并窗内条目超出时记录诚实计数
//!   `extra.omitted`（计划「全量不受 8 条限制」的上界化——把最坏单记录体积
//!   钉在 8KB×256 量级，体积护栏的落地形态）；
//! - webhook full_payload 落 logs 树为明文——与 logs 树既有信任级一致
//!   （审计链 / cluster request 同级），不新增暴露面；
//! - 写失败 = Err → 调用方 WARN 不影响交付（账本有损可容忍，交付优先）。

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

/// 记录 schema 版本（字段演进时递增；读方按版本分派）。
pub const RECORD_VERSION: u32 = 1;

/// 单事件 full 文本上限（字节；与 webhook HTTP body 8KB 上限对齐）。proc
/// 行超长截断到此——截断注记诚实标注实际保留字节数。
pub const FULL_PAYLOAD_ENTRY_MAX: usize = 8 * 1024;

/// 单条记录事件条目上限（extra.paths / full_payload 拼接条数）。超出诚实
/// 计数 `extra.omitted`——把最坏单记录体积钉在 8KB×256 量级。
pub const MAX_ENTRIES_PER_RECORD: usize = 256;

/// 每规则 rolling keep-last-N（写后清超额最老）。
pub const KEEP_PER_RULE: usize = 100;

/// 闸裁决标注（记录的核心字段——「为什么没收到」的答案）。
///
/// 计划钦定四值（delivered / dropped_cooldown / dropped_hourly /
/// dropped_global）之外的诚实扩展：`dropped_delivery` = 三闸全过但注入
/// 闭包 false（目标会话缺席）——同一份账里它也是「为什么没收到」的答案，
/// 记成 delivered 就是谎报。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GateResult {
    /// 交付成功（三闸全过 + 注入闭包 true）。
    Delivered,
    /// per-rule 冷却期内爆发，丢弃不排队。
    DroppedCooldown,
    /// per-rule 小时窗配额耗尽。
    DroppedHourly,
    /// 全局小时窗配额耗尽（跨规则合计）。
    DroppedGlobal,
    /// 三闸全过但注入失败（目标会话缺席）——不消耗配额不启动冷却。
    DroppedDelivery,
}

/// 单条记录的 extra 段（结构化全量面）。
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RecordExtra {
    /// 全量条目列表（fs=去重全路径；webhook/proc/sys/probe=逐事件原文；
    /// 上限 [`MAX_ENTRIES_PER_RECORD`]，超出 `omitted` 计数）。
    #[serde(default)]
    pub paths: Vec<String>,
    /// entry 上界之外被省略的条目数（0 = 无省略——「全量」的诚实缺口注记）。
    #[serde(default)]
    pub omitted: u32,
    /// proc 事件源任务 id（background_registry 坐标）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<u64>,
}

/// 事件载荷记录（`<ws>/logs/events/<rule_id>/<ts_ms>_<seq>.json`）。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EventRecord {
    pub version: u32,
    pub ts_ms: u64,
    pub seq: u64,
    pub rule_id: String,
    pub kind: String,
    /// 投递目标会话（规则 deliver.session_key）。
    pub session_key: String,
    pub gate_result: GateResult,
    /// 批内事件总数（含被 entry 上界/去重省略的——诚实总量）。
    pub count: u32,
    /// 内联预览原文（交付消息正文 = 渲染后 prompt，不含徽标与「完整载荷」
    /// 行——消息里看到的预览就是它）。
    pub summary: String,
    /// 全量文本（extra.paths 换行拼接——单一构造不漂移）。
    pub full_payload: String,
    pub extra: RecordExtra,
}

/// 组装一条记录。`dedupe_entries` = fs 语义（同路径突发窗内重复折叠为一次
/// 条目）；webhook/proc 逐事件原文不去重（相同载荷是不同事件）。entry 上界
/// 双层生效：MergeBuffer 侧已省略的（`full_omitted`）并入 `extra.omitted`。
#[allow(clippy::too_many_arguments)]
pub fn assemble(
    seq: u64,
    ts_ms: u64,
    gate_result: GateResult,
    rule_id: &str,
    kind: &str,
    session_key: &str,
    count: u32,
    summary: &str,
    full_entries: &[String],
    full_omitted: u32,
    dedupe_entries: bool,
    job_id: Option<u64>,
) -> EventRecord {
    let mut extra = RecordExtra {
        job_id,
        ..RecordExtra::default()
    };
    let mut seen = HashSet::new();
    for e in full_entries {
        if dedupe_entries && !seen.insert(e.as_str()) {
            continue;
        }
        if extra.paths.len() < MAX_ENTRIES_PER_RECORD {
            extra.paths.push(e.clone());
        } else {
            extra.omitted += 1;
        }
    }
    extra.omitted += full_omitted;
    let full_payload = extra.paths.join("\n");
    EventRecord {
        version: RECORD_VERSION,
        ts_ms,
        seq,
        rule_id: rule_id.to_string(),
        kind: kind.to_string(),
        session_key: session_key.to_string(),
        gate_result,
        count,
        summary: summary.to_string(),
        full_payload,
        extra,
    }
}

/// 原子写一条记录到 `path`。委托全仓唯一权威 helper
/// [`nemesis_utils::write_file_atomic`]（BUG-20261211-029：此前自制
/// tmp+rename 用固定临时名 `with_extension("tmp")` + 裸 write——
/// BUG-20261118-152 收敛前同族形态，双 gateway 同 workspace 异常态下同名
/// tmp 交错可把半截 JSON 提交成正式记录，且缺 sync_all 单进程崩溃窗口
/// 同样撕裂）。调用方 Err → WARN，不影响交付。
pub fn commit(path: &Path, rec: &EventRecord) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(rec).map_err(|e| format!("serialize record: {e}"))?;
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), &bytes, 0o644)
}

/// 记录目录段净化：规则 id 来自 events.json（校验只管非空唯一，不管字符
/// 集）——路径段只放行 `[A-Za-z0-9._-]`，其余折叠 `_`（记录 body 的
/// `rule_id` 字段保留真名；净化折叠理论上可碰撞，碰撞只混目录不混账——
/// 记录自证身份）。**纯点形态 `".."`/`"."` 折 `_`**（BUG-20261212-037）：
/// `/` 已折叠使斜杠越权不可达，但 `..` 恰好整段存活 → `root.join("..")`
/// 逃出 events 根一级（records 写进 `<ws>/logs/`）——净化器没守住自己的
/// 包容契约。
fn sanitize_rule_dir(rule_id: &str) -> String {
    let mut out: String = rule_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if out.is_empty() || out == "." || out == ".." {
        out = "_".to_string();
    }
    out
}

/// 记录文件名解析：`{ts_ms}_{seq}.json` → (ts_ms, seq)。非本族形态
/// （外来文件/残片）→ None（永不清理——不是我们的账）。
fn parse_record_name(name: &str) -> Option<(u64, u64)> {
    let stem = name.strip_suffix(".json")?;
    let (ts, seq) = stem.split_once('_')?;
    Some((ts.parse().ok()?, seq.parse().ok()?))
}

/// 规则的记录目录（root = `<ws>/logs/events`）。RecordSink 写侧与
/// events_tool history/list 读侧同源推导（单一真相源——读侧各自净化
/// 会让「写侧在 A 目录、读侧找 B 目录」的静默扑空）。
pub fn rule_record_dir(root: &Path, rule_id: &str) -> PathBuf {
    root.join(sanitize_rule_dir(rule_id))
}

/// 读取某规则的记录（按 (ts_ms, seq) 降序 = 最新在前，取前 `limit` 条）。
/// 目录缺席 = 空 Vec（无记录是正常态非错误）；个别文件读取/解析失败跳过
/// （外来文件/半写残片不致命——账本读面有损可容忍，与写面 WARN 不阻塞
/// 交付同一哲学）。
pub fn read_rule_records(root: &Path, rule_id: &str, limit: usize) -> Vec<EventRecord> {
    let dir = rule_record_dir(root, rule_id);
    let mut keys: Vec<(u64, u64)> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter_map(|e| parse_record_name(&e.file_name().to_string_lossy()))
        .collect();
    keys.sort_by(|a, b| b.cmp(a));
    keys.into_iter()
        .take(limit)
        .filter_map(|(ts, seq)| {
            let p = dir.join(format!("{ts}_{seq}.json"));
            std::fs::read(&p)
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
        })
        .collect()
}

/// 记录账本写入器（泵单线程所有）。`disabled()`（缺省装配/测试）= 全部
/// no-op，交付消息不带「完整载荷」行（既有消息形态锚定不变）。
///
/// seq 进程级单调 + 盘上 seed 抬基（`{ts_ms}_{seq}` 跨重启构造性不撞——
/// seed 时 next_seq 抬到盘上最大 seq，不是概率性不撞）；rolling prune 基准
/// = 内存 FIFO + 盘上 seed（重启后首个 reserve 一次性 readdir 对账，
/// keep-100 语义跨重启自愈）。
pub struct RecordSink {
    root: Option<PathBuf>,
    next_seq: u64,
    /// rule_id（净化目录名）→ 已登记记录 (ts_ms, seq) FIFO。
    written: HashMap<String, VecDeque<(u64, u64)>>,
    seeded: HashSet<String>,
}

impl RecordSink {
    /// 落盘关闭（缺省装配 / 既有测试锚定形态）。
    pub fn disabled() -> Self {
        Self {
            root: None,
            next_seq: 0,
            written: HashMap::new(),
            seeded: HashSet::new(),
        }
    }

    /// 落盘开启（root = `<ws>/logs/events`）。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: Some(root.into()),
            ..Self::disabled()
        }
    }

    pub fn enabled(&self) -> bool {
        self.root.is_some()
    }

    /// 分配 (seq, 记录路径) 并登记 rolling 队列 + keep-last-N 修剪。
    /// disabled → None。**只分配不写盘**——交付消息要引用路径，落盘在闸
    /// 裁决后 commit（写失败 WARN 不影响交付）。
    pub fn reserve(&mut self, rule_id: &str, ts_ms: u64) -> Option<(u64, PathBuf)> {
        let root = self.root.clone()?;
        let dir = rule_record_dir(&root, rule_id);
        // 盘上 seed（每规则每进程一次）：readdir 既有记录并入 FIFO——
        // keep-100 是对「账本现状」的语义，不是对「本进程写过多少」的；
        // next_seq 同时抬到盘上最大 seq（跨重启文件名构造性不撞）。
        // read_dir Err（目录未建/不可读）= 空 seed，不致命。
        if self.seeded.insert(rule_id.to_string()) {
            let mut disk: Vec<(u64, u64)> = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .filter_map(|e| e.ok())
                .filter_map(|e| parse_record_name(&e.file_name().to_string_lossy()))
                .collect();
            disk.sort_by_key(|&(ts, s)| (ts, s));
            for (_, s) in &disk {
                self.next_seq = self.next_seq.max(*s);
            }
            let q = self.written.entry(rule_id.to_string()).or_default();
            for k in disk {
                if !q.contains(&k) {
                    q.push_back(k);
                }
            }
        }
        self.next_seq += 1;
        let seq = self.next_seq;
        let q = self.written.entry(rule_id.to_string()).or_default();
        q.push_back((ts_ms, seq));
        while q.len() > KEEP_PER_RULE {
            let (ts, s) = q.pop_front().expect("len > KEEP checked");
            let p = dir.join(format!("{ts}_{s}.json"));
            if let Err(e) = std::fs::remove_file(&p) {
                // NotFound = sweeper/人工已删（正常）；其他 debug 留痕不致命
                // （下一拍 seed 对账会重新收敛）。
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::debug!("[Events] rule {rule_id}: 记录清理失败 {}: {e}", p.display());
                }
            }
        }
        Some((seq, dir.join(format!("{ts_ms}_{seq}.json"))))
    }
}

#[cfg(test)]
mod tests;
