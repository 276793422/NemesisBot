//! 统一回执（感知层核心信物，PLAN）。
//!
//! 每个关键动作一条带编号凭条，append-only jsonl 落
//! `<workspace>/data/receipts/receipts-YYYYMMDD.jsonl`（UTC 日轮换）。
//! 这是行动账本（LogsView「行动账本」tab）、`connectors.receipts.list`
//! （WSAPI）与 `connector receipts`（CLI）的**同一数据源，单点不双写**。
//!
//! 回执记「动作的账」：args 只存 digest（sha256 前 16 hex）不存原文——
//! 凭据/敏感参数永不落回执（与审计链 hash-only 同纪律）。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// 回执主结构。`risk`/`class`/`outcome` 存字符串形态（与清单/管线词汇一致，
/// 跨 crate 不拖类型依赖）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Receipt {
    /// `RCPT-<millis>-<seq:04>-p<pid>`，进程内单调，pid 段提供实例熵。
    pub receipt_id: String,
    /// RFC3339 UTC。
    pub ts: String,
    pub connector: String,
    pub op: String,
    /// low | medium | high | critical
    pub risk: String,
    /// read | write | exec | network
    pub class: String,
    /// executed | denied_approval | budget_blocked | trust_blocked |
    /// disabled | error | unknown（结果未知——远程回执 envelope 缺 outcome
    /// 时 master 侧落此值，预算占用保留不回吐，见决策表第四臂）
    pub outcome: String,
    /// sha256(canonical args json) 前 16 hex（args 原文不落盘）。
    pub args_digest: String,
    /// 人话结果摘要（消费方截断，存层不截）。
    pub summary: String,
    /// 回执主键字段名（如 `order_id`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_consumed: Option<BudgetConsumed>,
    /// 审批卡引用（有审批的 op 必带）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    /// 是否可撤销（决定回执卡上的「可撤销」提示）。
    /// default：撤销动词之前落盘的历史行没有本字段——
    /// 缺 default 会把全部存量合法回执行解析成损坏行静默跳过（IT 实证）。
    #[serde(default)]
    pub undoable: bool,
}

/// 本次执行消耗的预算快照（凭条上的「额度余量」素材）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BudgetConsumed {
    pub ops_last_hour: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finance_orders_today: Option<u32>,
}

fn receipt_seq() -> u64 {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed) + 1
}

/// 生成回执编号（`now_ms` 由调用方传，保证可测）。
///
/// 形态 `RCPT-<millis>-<seq:04>-p<pid>`：末段进程 pid 提供实例熵——
/// seq 是进程内计数器（重启归零、多实例各自从 1 起），仅靠
/// `<millis>-<seq>` 在「时钟回拨 + 重启后同毫秒铸单」或「同 workspace
/// 双进程同毫秒铸单」两个窗口下可碰撞；而 cmd_undo 按 receipt_id
/// first-match 定位凭条，碰撞 = 对错误凭条执行反向 op（外部副作用，
/// 双退款形态）。pid 段把两个窗口的碰撞面打到可忽略（重启 pid 复用
/// 且恰回原毫秒 = 熵仍剩 pid 循环周期量级）；存量旧形态行
/// （无 pid 段）照常可读可撤销——id 是整串精确匹配，无形态解析。
pub fn new_receipt_id(now_ms: i64) -> String {
    format!("RCPT-{now_ms}-{:04}-p{}", receipt_seq(), std::process::id())
}

/// args digest（canonical JSON 字节序，同 args 同 digest）。
pub fn args_digest(args: &serde_json::Value) -> String {
    let mut h = Sha256::new();
    h.update(args.to_string().as_bytes());
    hex::encode(h.finalize())[..16].to_string()
}

/// 回执目录：`<workspace>/data/receipts/`。
pub fn receipts_dir(workspace: &Path) -> PathBuf {
    workspace.join("data").join("receipts")
}

fn day_file_name(date: chrono::NaiveDate) -> String {
    format!("receipts-{}.jsonl", date.format("%Y%m%d"))
}

/// 追加一条回执（append-only；目录按需创建）。
pub fn append_receipt(workspace: &Path, r: &Receipt) -> Result<(), String> {
    let dir = receipts_dir(workspace);
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建回执目录失败: {e}"))?;
    let path = dir.join(day_file_name(Utc::now().date_naive()));
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("打开回执文件失败 {}: {e}", path.display()))?;
    // 逐条撕裂尾修复撤除（BUG-20261222-019，chat_log BUG-20261222-012 同
    // 判据）：回执文件无锁多写者（多会话 agent loop 并发执行 connector
    // 工具），补尾的探测+写与他写者 write_all 半途不可区分，补出的 `\n`
    // 劈行。崩溃残留尾行由读端逐行隔离兜底（list_receipts lossy 解码 +
    // 逐行 parse 跳过，粘行只损失粘住那条）。
    let line = serde_json::to_string(r).map_err(|e| format!("序列化回执失败: {e}"))?;
    // 整行（含换行）单次 write_all 行原子性——多会话
    // agent loop 并发执行 connector 工具时无锁 append 的 `writeln!`（正文
    // 与 "\n" 两次 write）可粘行，回执（可撤销凭据）读端损坏行静默跳过 =
    // 撤销面缺口。与 auditor audit.jsonl（chat_log 同族）同修法。
    let mut buf = line;
    buf.push('\n');
    f.write_all(buf.as_bytes())
        .map_err(|e| format!("写回执失败: {e}"))?;
    Ok(())
}

/// 列出回执（新→旧），可按 connector 过滤，最多 `limit` 条。
/// 损坏行 warn + 跳过（不中断流水读取）。
pub fn list_receipts(
    workspace: &Path,
    limit: usize,
    connector: Option<&str>,
) -> Result<Vec<Receipt>, String> {
    let dir = receipts_dir(workspace);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    // 文件名降序 = 日期新→旧（read_dir 显式排序纪律）。
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .map_err(|e| format!("读回执目录失败: {e}"))?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("receipts-") && n.ends_with(".jsonl"))
        .collect();
    names.sort();
    names.reverse();

    let mut out = Vec::new();
    for name in names {
        let path = dir.join(&name);
        // BUG-20261205-016：read_to_string 对无效 UTF-8 全量失败 = 整个回执
        // 文件静默丢失；lossy 解码让坏行落进既有逐行 JSON 容错。
        let raw =
            std::fs::read(&path).map_err(|e| format!("读回执文件失败 {}: {e}", path.display()))?;
        let text = String::from_utf8_lossy(&raw);
        for line in text.lines().rev() {
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Receipt>(line) {
                Ok(r) => {
                    if connector.map(|c| r.connector == c).unwrap_or(true) {
                        out.push(r);
                        if out.len() >= limit {
                            return Ok(out);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("[Receipts] 跳过损坏行 {}: {e}", path.display());
                }
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
