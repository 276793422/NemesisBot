//! 投诉举报通道（国标 6.4，批 3；`compliance` 门控）handler —
//! `feedback.submit/list/get/resolve/config_get/config_set` 六命令。
//!
//! 职责：接收用户/运维的投诉举报，落工作区台账（磁盘=真相），台账查询
//! 与处理闭环，处理时限规则配置（台账 meta 自持，改即生效——不进
//! config.json schema，typed-save 无涉），全程审计留痕。
//!
//! 审计形态（estop_audit 同款）：本 crate 不持 SecurityPlugin——gateway
//! 装配期经 [`set_audit_hook`] 注入闭包（持 plugin 真身走
//! `append_direct_audit_event`）；未注入/审计链未启用 = 诚实降级
//! （tracing 兜底，投诉受理本身不受影响——审计是记录面不是执行闸）。
//!
//! 存储：`<workspace>/feedback/ledger.json` 单文件台账（v1——投诉量级
//! 预期低；`{"version","deadline_hours","next_id","entries":[...]}`），
//! 进程内互斥串行写；损坏 = Err 拒读写（BUG-20261218-005，goals 注册表
//! 同纪律——台账是唯一历史副本，fail-open 会被下次写覆盖销毁）。裁剪态
//! （compliance off）= 六命令与模块整体缺席（「裁剪=功能不存在」语义）。

use crate::handlers::estop::EstopAuditHook;
use crate::ws_router::{ModuleHandler, RequestContext};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Mutex;

/// 投诉审计钩子槽（gateway 注入；`Mutex<Option<_>>` 可换——OnceLock 不可
/// 复位对测试不友好）。参数 (action, detail)：action ∈ {"submit",
/// "resolve", "config_set"}；detail = 人类可读现场（id/category/新值）。
static AUDIT_HOOK: Mutex<Option<FeedbackAuditHook>> = Mutex::new(None);

pub type FeedbackAuditHook = EstopAuditHook;

/// gateway 装配期注入（post_agent.rs 与 estop hook 同点）。
pub fn set_audit_hook(hook: FeedbackAuditHook) {
    *AUDIT_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = Some(hook);
}

fn audit(action: &str, detail: &str) {
    if let Some(hook) = AUDIT_HOOK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        hook(action, detail);
    }
}

/// 台账条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackEntry {
    /// 展示 id（`FB-<n>` 自增，台账 meta `next_id` 持久化）。
    pub id: String,
    /// 类目（自由文本，建议值：投诉/举报/内容问题/功能问题/其他）。
    pub category: String,
    /// 投诉内容（≤8000 字符，超限诚实拒绝）。
    pub content: String,
    /// 来源标注（submit 入参，缺省 "dashboard"）。
    pub source: String,
    /// `pending` / `resolved`。
    pub status: String,
    /// 创建时间（毫秒 epoch）。
    pub created_ts_ms: i64,
    /// 处理时限（毫秒 epoch）= created + deadline_hours。
    pub deadline_ts_ms: i64,
    /// 处理完成时间（未处理 = None）。
    pub resolved_ts_ms: Option<i64>,
    /// 处理注记。
    pub note: Option<String>,
}

/// 台账文件结构（磁盘=真相）。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Ledger {
    version: u32,
    /// 处理时限规则（小时；config_set 改即生效，只影响**新**条目——
    /// 已建条目的 deadline 不回溯改写，处置承诺以受理时点为准）。
    deadline_hours: u64,
    /// 自增计数器（下一可用 id）。
    next_id: u64,
    entries: Vec<FeedbackEntry>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self {
            version: 1,
            deadline_hours: 72,
            next_id: 1,
            entries: Vec::new(),
        }
    }
}

const CONTENT_CAP_CHARS: usize = 8000;
const DEADLINE_MIN_HOURS: u64 = 1;
const DEADLINE_MAX_HOURS: u64 = 24 * 365;

fn ledger_path(ctx: &RequestContext) -> Result<PathBuf, String> {
    let ws = ctx
        .workspace
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or("workspace not available")?;
    Ok(std::path::Path::new(ws)
        .join("feedback")
        .join("ledger.json"))
}

fn load_ledger(path: &std::path::Path) -> Result<Ledger, String> {
    match nemesis_utils::fsutil::read_config_string(path) {
        Ok(body) => serde_json::from_str(&body)
            .map_err(|e| format!("投诉台账损坏（{}）: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::default()),
        Err(e) => Err(format!("投诉台账读取失败（{}）: {e}", path.display())),
    }
}

/// 写路径读腿：损坏 = 拒绝执行（绝不覆盖历史）。错误自带恢复指引——
/// 报错引导删文件的形态会把唯一历史副本真的删掉（goals 注册表同族教训）。
fn load_ledger_for_write(path: &std::path::Path) -> Result<Ledger, String> {
    load_ledger(path).map_err(|e| {
        format!("{e}——写路径已拒绝执行以免覆盖历史记录；请手工修正该文件（勿删除，内含历史投诉）")
    })
}

fn save_ledger(path: &std::path::Path, ledger: &Ledger) -> Result<(), String> {
    let bytes = serde_json::to_vec_pretty(ledger).map_err(|e| format!("台账序列化失败: {e}"))?;
    // BUG-20261210-043：原子写家族（BUG-20261115-037 同款失败链）——旧形态
    // 裸 std::fs::write 截断覆写，写一半（进程被杀/磁盘满）残留半截 JSON。
    // 前提是读腿诚实（BUG-20261218-005：损坏 = Err 拒写，绝不把空台账
    // 固化到盘上）。统一走 write_file_atomic 单一真相源（内建
    // create_dir_all + 同目录原子 rename）。
    nemesis_utils::write_file_atomic(&path.to_string_lossy(), &bytes, 0o644)
        .map_err(|e| format!("写台账失败: {e}"))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// list 投影：补算 `overdue`（pending 且已过处理时限）。
fn project_entry(entry: &FeedbackEntry, now: i64) -> serde_json::Value {
    let mut v = serde_json::to_value(entry).unwrap_or(serde_json::Value::Null);
    v["overdue"] = serde_json::Value::Bool(entry.status == "pending" && now > entry.deadline_ts_ms);
    v
}

pub struct FeedbackHandler;

#[async_trait::async_trait]
impl ModuleHandler for FeedbackHandler {
    fn module_name(&self) -> &str {
        "feedback"
    }

    fn commands(&self) -> &'static [&'static str] {
        &[
            "submit",
            "list",
            "get",
            "resolve",
            "config_get",
            "config_set",
        ]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        let data = data.unwrap_or(serde_json::Value::Null);
        match cmd {
            "submit" => {
                let category = data
                    .get("category")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("missing 'category'")?
                    .to_string();
                let content = data
                    .get("content")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or("missing 'content'")?;
                if content.chars().count() > CONTENT_CAP_CHARS {
                    return Err(format!(
                        "content 超限（> {CONTENT_CAP_CHARS} 字符）——请精简后重提"
                    ));
                }
                let source = data
                    .get("source")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("dashboard")
                    .to_string();

                let path = ledger_path(ctx)?;
                let created = now_ms();
                // 文件 IO 同步短临界区——进程内互斥防撕裂。
                let entry = {
                    let _g = LEDGER_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    let mut ledger = load_ledger_for_write(&path)?;
                    let id = format!("FB-{}", ledger.next_id);
                    ledger.next_id += 1;
                    let entry = FeedbackEntry {
                        id,
                        category,
                        content: content.to_string(),
                        source,
                        status: "pending".to_string(),
                        created_ts_ms: created,
                        deadline_ts_ms: created + (ledger.deadline_hours as i64) * 3_600_000,
                        resolved_ts_ms: None,
                        note: None,
                    };
                    ledger.entries.push(entry.clone());
                    save_ledger(&path, &ledger)?;
                    entry
                };
                audit(
                    "submit",
                    &format!(
                        "id={} category={} source={}",
                        entry.id, entry.category, entry.source
                    ),
                );
                tracing::info!("[feedback] {} submitted ({})", entry.id, entry.category);
                Ok(Some(project_entry(&entry, created)))
            }
            "list" => {
                let status_filter = data
                    .get("status")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let path = ledger_path(ctx)?;
                let ledger = load_ledger(&path)?;
                let now = now_ms();
                let entries: Vec<serde_json::Value> = ledger
                    .entries
                    .iter()
                    .filter(|e| status_filter.is_none_or(|f| e.status == f))
                    .rev() // 新单在前
                    .map(|e| project_entry(e, now))
                    .collect();
                let pending = ledger
                    .entries
                    .iter()
                    .filter(|e| e.status == "pending")
                    .count();
                let overdue = ledger
                    .entries
                    .iter()
                    .filter(|e| e.status == "pending" && now > e.deadline_ts_ms)
                    .count();
                Ok(Some(serde_json::json!({
                    "total": ledger.entries.len(),
                    "pending": pending,
                    "overdue": overdue,
                    "entries": entries,
                })))
            }
            "get" => {
                let id = data
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("missing 'id'")?;
                let path = ledger_path(ctx)?;
                let ledger = load_ledger(&path)?;
                let now = now_ms();
                ledger
                    .entries
                    .iter()
                    .find(|e| e.id == id)
                    .map(|e| project_entry(e, now))
                    .map(Some)
                    .ok_or_else(|| format!("投诉单不存在: {id}"))
            }
            "resolve" => {
                let id = data
                    .get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("missing 'id'")?;
                let note = data
                    .get("note")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let path = ledger_path(ctx)?;
                let resolved = now_ms();
                let entry = {
                    let _g = LEDGER_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    let mut ledger = load_ledger_for_write(&path)?;
                    let entry = ledger
                        .entries
                        .iter_mut()
                        .find(|e| e.id == id)
                        .ok_or_else(|| format!("投诉单不存在: {id}"))?;
                    if entry.status == "resolved" {
                        return Err(format!("{} 已处理，不可重复处置", entry.id));
                    }
                    entry.status = "resolved".to_string();
                    entry.resolved_ts_ms = Some(resolved);
                    entry.note = note;
                    let snapshot = entry.clone();
                    save_ledger(&path, &ledger)?;
                    snapshot
                };
                audit("resolve", &format!("id={} note={:?}", entry.id, entry.note));
                tracing::info!("[feedback] {} resolved", entry.id);
                Ok(Some(project_entry(&entry, resolved)))
            }
            "config_get" => {
                let path = ledger_path(ctx)?;
                let ledger = load_ledger(&path)?;
                Ok(Some(serde_json::json!({
                    "deadline_hours": ledger.deadline_hours,
                })))
            }
            "config_set" => {
                let hours = data
                    .get("deadline_hours")
                    .and_then(|v| v.as_u64())
                    .ok_or("missing 'deadline_hours' (u64)")?;
                if !(DEADLINE_MIN_HOURS..=DEADLINE_MAX_HOURS).contains(&hours) {
                    return Err(format!(
                        "deadline_hours 越界（{DEADLINE_MIN_HOURS}..={DEADLINE_MAX_HOURS}）"
                    ));
                }
                let path = ledger_path(ctx)?;
                {
                    let _g = LEDGER_WRITE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                    let mut ledger = load_ledger_for_write(&path)?;
                    ledger.deadline_hours = hours;
                    save_ledger(&path, &ledger)?;
                }
                audit("config_set", &format!("deadline_hours={hours}"));
                Ok(Some(serde_json::json!({ "deadline_hours": hours })))
            }
            _ => Err(format!("unknown command: feedback.{}", cmd)),
        }
    }
}

/// 台账写互斥（进程内；跨进程不承诺——单 gateway 部署形态假设）。
static LEDGER_WRITE_LOCK: Mutex<()> = Mutex::new(());

#[cfg(all(test, feature = "compliance"))]
mod tests;
