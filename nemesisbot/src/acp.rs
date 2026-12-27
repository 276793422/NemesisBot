//! ACP server（devtool-upgrade）—— Agent Client Protocol agent 侧。
//!
//! `nemesisbot acp` 以 stdio JSON-RPC（ndjson 帧，一行一帧）说 ACP v1，
//! 编辑器等 ACP 客户端直接接入。每个 ACP session = 一次完整式装配
//! （`build_security_plugin` + `SharedResources` + `build_agent_loop`，
//! 与 `commands/run.rs` 逐行同构）——安全 8 层 + guardian + tier 过滤 +
//! spill + turn_guard 与 gateway **同源生效**，编辑器不是安全旁路。
//! session cwd 即 workspace（编辑器打开的项目目录），多轮对话靠 session
//! 持久 `AgentInstance`（与临时 instance 的唯一实质分叉）。
//!
//! 事件映射（broadcast + `run_with_trace` 返回 Vec，run.rs json 模式
//! 同款 select 模式）：
//! - `ToolStarted`（实时）→ `session/update` `tool_call`（status=in_progress）
//! - `ToolFinished`（实时）→ `tool_call_update`（completed/failed）
//! - `Done(final)` → `agent_message_chunk` + 响应 `stopReason=end_turn`
//! - `Error(e)` → 错误文本 chunk + `stopReason=refusal`
//! - cancel token 触发 → `stopReason=cancelled`
//!
//! permission 映射：[`AcpApprovalManager`] 实现
//! `nemesis_security::auditor::ApprovalManager`，审批请求经
//! `session/request_permission` 发给编辑器用户阻塞等裁决（ACP 进程无
//! dashboard，编辑器即唯一审批面；v1 只供 allow_once/reject_once 两选项
//! ——无规则表背书，不假供 always 记忆）。
//!
//! 诚实边界（v1）：
//! - **文本无增量流式**：`AgentEvent::Message`（nemesis-agent）在 loop.rs
//!   从未构造， broadcast 无文本事件——文本只在 Done 整段到达（
//!   NDJSON 同界）。工具流实时、文本收尾送达。
//! - `loadSession=false`：进程重启会话即失（instance 在内存）；
//!   session/resume/list/close/delete 不宣告，未知方法 → -32601。
//! - `image/audio/embeddedContext=false`：收到未宣告 block 即 -32602；
//!   resource_link（基线必选）降级为文本行拼入 prompt。
//! - session/new 的 `mcpServers` 忽略（warn）：per-session 动态 MCP 要动
//!   loop_tools 注册层，v1 只用 config.json 的 MCP。
//! - fs/read_text_file、fs/write_text_file、terminal/* 永不调用（agent 用
//!   自家工具）。
//! - 轮次预算耗尽 → end_turn（不伪造 max_tokens/max_turn_requests 保真度）。
//! - session/cancel 只作用于在飞 turn（排队中的下一轮不受影响）。
//! - 会话表有界（BUG-20261117-072）：超 [`MAX_ACP_SESSIONS`] 时 LRU 逐出
//!   空闲会话（cwd 存根保留——被逐会话再 prompt 时透明重装，历史按
//!   session_key 续上）；全部在飞时软上限放行新会话，宁超限不拒新。
//!
//! 测试 seams：transport 泛化 AsyncRead/AsyncWrite（duplex 全流程单测）；
//! session 装配注入 [`SessionFactory`]；协议逻辑与 [`PromptDriver`] 解耦。

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufWriter};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// 我们支持的协议版本（ACP v1；版本只随破坏性变更递增）。
pub const PROTOCOL_VERSION: u16 = 1;

/// 入站帧长度上限：成帧层必须有字节闸——失控客户端发一条无换行的超大
/// 「行」时，`lines()`/`next_line()` 会无限物化直到 OOM。
/// 64MB 远超合法帧所需（ACP session prompt 随上下文增长；mcp-serve 的
/// tools/call 载荷同量级）——两个 stdio 入口共用同帽（BUG-20261113-133
/// 起 mcp-serve 复用 [`LineReader`]，单一成帧纪律）。
pub(crate) const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;

// ---------------------------------------------------------------------------
// 纯函数映射层（测试对象）
// ---------------------------------------------------------------------------

/// 一轮 prompt 的结局（内部语义），映射 ACP StopReason。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    /// 正常完成，携带最终回复文本。
    Completed(String),
    /// agent 报错（映射 refusal——turn 未正常完成，诚实呈现）。
    Failed(String),
    /// 客户端取消。
    Cancelled,
}

impl TurnOutcome {
    /// ACP StopReason 字符串。
    pub fn stop_reason(&self) -> &'static str {
        match self {
            TurnOutcome::Completed(_) => "end_turn",
            TurnOutcome::Failed(_) => "refusal",
            TurnOutcome::Cancelled => "cancelled",
        }
    }

    /// 作为最终 `agent_message_chunk` 送达的文本（编辑器看得到原因）。
    /// Cancelled 无文本（客户端有自己的取消 UI）。
    pub fn final_text(&self) -> Option<&str> {
        match self {
            TurnOutcome::Completed(m) | TurnOutcome::Failed(m) => Some(m),
            TurnOutcome::Cancelled => None,
        }
    }
}

/// 工具名/操作名 → ACP ToolKind。保守映射：认得出的给语义 kind，认不出
/// 的一律 other（客户端按 other 渲染，不会错）。两族输入都要认——
/// session/update 路径喂工具名（exec/write_file），审批卡路径喂 auditor
/// 的 OperationType 名（process_exec/file_write）与哨兵串
/// （guardian_review，kind 由 gate 按 target 回落解析）。
/// BUG-20261227-068：此前只认工具名，审批卡 kind 恒 other。
pub fn map_tool_kind(tool: &str) -> &'static str {
    match tool {
        "exec" | "exec_async" | "shell" => "execute",
        "read_file" | "grep" | "ls" | "dir_list" | "lsp" => "read",
        "write_file" | "edit_file" | "edit" | "file_append" => "edit",
        "web_search" | "web_fetch" => "fetch",
        "todowrite" | "think" | "plan" => "think",
        // OperationType 名形态（auditor 审批路径的 operation 实参）：
        "process_exec" | "process_spawn" | "process_kill" | "process_suspend"
        | "system_shutdown" | "system_reboot" => "execute",
        "file_write" | "file_delete" | "dir_create" | "dir_delete" | "registry_write"
        | "registry_delete" | "system_config" | "system_install" | "system_service" => "edit",
        "file_read" | "dir_read" | "registry_read" => "read",
        "network_download" | "network_upload" | "network_request" => "fetch",
        _ => "other",
    }
}

/// ACP 会话资产区根（BUG-20261218-001）：bot home workspace（home 派生
/// 公式，与 path 单例 workspace 同源同值）。绝不取会话 cwd——编辑器打开
/// 的 cwd 是用户真实工作树，`agents/<id>/home` 资产树落进去 = 污染
/// （2026-11-16 会话资产区裁决；项目 loop 同款注入先例 spec.rs:472）。
pub fn acp_session_home_root(home: &std::path::Path) -> std::path::PathBuf {
    nemesis_path::workspace_dir(home)
}

/// session/prompt 的 content blocks → 任务文本。
///
/// 基线必选 text + resource_link；image/audio/resource 未宣告
/// （promptCapabilities 全 false），收到即 `Err`（客户端违约）。
/// resource_link 降级为文本行拼入（agent 用自家 fs 工具读得到同一文件）。
pub fn content_blocks_to_text(blocks: &[Value]) -> Result<String, String> {
    let mut parts: Vec<String> = Vec::new();
    for b in blocks {
        match b.get("type").and_then(|v| v.as_str()) {
            Some("text") => {
                let t = b.get("text").and_then(|v| v.as_str()).unwrap_or("");
                if !t.is_empty() {
                    parts.push(t.to_string());
                }
            }
            Some("resource_link") => {
                let uri = b.get("uri").and_then(|v| v.as_str()).unwrap_or("");
                let name = b
                    .get("title")
                    .or_else(|| b.get("name"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                parts.push(format!(
                    "[引用资源] {}{}",
                    uri,
                    if name.is_empty() {
                        String::new()
                    } else {
                        format!(" ({name})")
                    }
                ));
            }
            Some(other) => {
                return Err(format!(
                    "unsupported content block '{other}' (capability not advertised)"
                ));
            }
            None => return Err("content block missing 'type'".to_string()),
        }
    }
    if parts.is_empty() {
        return Err("empty prompt".to_string());
    }
    Ok(parts.join("\n"))
}

/// `ToolStarted` → `session/update` 载荷（tool_call，status=in_progress）。
pub fn tool_started_update(call_id: &str, tool: &str, args_preview: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call",
        "toolCallId": call_id,
        "title": tool,
        "kind": map_tool_kind(tool),
        "status": "in_progress",
        "rawInput": args_preview,
    })
}

/// `ToolFinished` → `session/update` 载荷（tool_call_update）。
pub fn tool_finished_update(call_id: &str, ok: bool, result_preview: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": call_id,
        "status": if ok { "completed" } else { "failed" },
        "rawOutput": result_preview,
    })
}

/// 客户端对 `session/request_permission` 的响应 result → 内部裁决。
/// `None` = 载荷不可解析（按拒绝处理是调用方语义——失败关闭）。
pub fn parse_permission_outcome(result: &Value) -> Option<PermissionOutcome> {
    let outcome = result.get("outcome")?;
    match outcome.get("outcome").and_then(|v| v.as_str()) {
        Some("cancelled") => Some(PermissionOutcome::Denied),
        Some("selected") => match outcome.get("optionId").and_then(|v| v.as_str()) {
            Some("allow_once") | Some("allow_always") => Some(PermissionOutcome::Allowed),
            Some("reject_once") | Some("reject_always") => Some(PermissionOutcome::Denied),
            _ => None,
        },
        _ => None,
    }
}

/// session/new 的 cwd 校验（纯函数）：绝对路径 + 存在且是目录。
pub fn validate_cwd(cwd: &str) -> Result<PathBuf, String> {
    let p = PathBuf::from(cwd);
    if !p.is_absolute() {
        return Err(format!("cwd must be an absolute path: {cwd}"));
    }
    if !p.is_dir() {
        return Err(format!("cwd does not exist or is not a directory: {cwd}"));
    }
    Ok(p)
}

// ---------------------------------------------------------------------------
// JSON-RPC 帧构造（纯函数）
// ---------------------------------------------------------------------------

pub fn make_result(id: Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub fn make_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

pub fn make_notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

// security feature off 时无生产调用方（AcpApprovalManager 桥被裁）——
// 协议层机制随测试保留，--no-default-features 编译不告警。
#[allow(dead_code)]
pub fn make_request(id: &str, method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
}

// ---------------------------------------------------------------------------
// permission 闸（ACP 桥）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionOutcome {
    Allowed,
    /// 编辑器给出明确否定裁决（reject / cancelled）——真实用户决定。
    Denied,
    /// 未获得用户决定（超时 / 编辑器断连 / 响应不可解析）——失败关闭。
    /// BUG-20261210-004：与显式拒绝区分，审计归因不得伪造用户动作。
    FailClosed,
}

/// 在飞的 permission 请求登记表（server 持有；响应帧按 JSON-RPC id 回灌）。
#[derive(Default)]
pub struct PendingPermissions {
    inner: Mutex<HashMap<String, oneshot::Sender<PermissionOutcome>>>,
    /// 全局 rpc_id 计数：id 铸造收编到登记表本体——
    /// per-gate 计数在共享登记表上撞车（两个 session 的首个审批同为
    /// "perm-0"，insert 互相覆盖 oneshot sender）。
    next_id: AtomicU64,
}

impl PendingPermissions {
    pub fn new() -> Self {
        Self::default()
    }

    /// 铸造全局唯一 rpc_id。id 由登记表统一发放：铸造器与登记表同体，
    /// 结构上杜绝跨 gate 撞车（旧实现每 gate 各自从
    /// "perm-0" 起计数，两个 session 的并发审批在共享登记表上互相覆盖——
    /// 前者的 oneshot sender 被 insert 顶掉 = 未经裁决即 Denied，其失败
    /// 清理臂再误摘后者的条目；用户对 A 卡的裁决也可能路由进 B 的在飞
    /// 请求）。同会话审批被 turn_lock 串行化不受影响；跨 session 并发
    /// （ACP 进程多 session 是协议常规形态）必撞。
    pub fn mint_id(&self) -> String {
        format!("perm-{}", self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    // 同上：security off 时仅 PermissionGate::request 与测试使用。
    #[allow(dead_code)]
    fn register(&self, rpc_id: &str) -> oneshot::Receiver<PermissionOutcome> {
        let (tx, rx) = oneshot::channel();
        self.inner
            .lock()
            .expect("pending permissions lock poisoned")
            .insert(rpc_id.to_string(), tx);
        rx
    }

    /// server 收到响应帧时路由。`result=None`（error 响应/丢帧）按失败关闭
    /// （BUG-20261210-004：无用户决定 ≠ 用户拒绝）。
    /// 返回 false = 无人等待（迟到/未知 id，诚实丢弃）。
    pub fn resolve(&self, rpc_id: &str, result: Option<&Value>) -> bool {
        let outcome = result
            .and_then(parse_permission_outcome)
            .unwrap_or(PermissionOutcome::FailClosed);
        if let Some(tx) = self
            .inner
            .lock()
            .expect("pending permissions lock poisoned")
            .remove(rpc_id)
        {
            tx.send(outcome).is_ok()
        } else {
            false
        }
    }
}

/// 单个 ACP session 的 permission 出口：发 `session/request_permission`
/// 请求帧给客户端（编辑器），阻塞等裁决。
// security off 时 request 无生产调用方（同 make_request 注释）。
#[allow(dead_code)]
pub struct PermissionGate {
    session_id: String,
    outbound: mpsc::Sender<Value>,
    pending: Arc<PendingPermissions>,
}

impl PermissionGate {
    pub fn new(
        session_id: String,
        outbound: mpsc::Sender<Value>,
        pending: Arc<PendingPermissions>,
    ) -> Self {
        Self {
            session_id,
            outbound,
            pending,
        }
    }

    /// 发起 permission 请求并等裁决。超时 / 通道断开 / 载荷不可解析一律
    /// `Denied`（失败关闭——审批语境下永不放行兜底）。
    #[allow(dead_code)]
    pub async fn request(
        &self,
        tool: &str,
        target: &str,
        risk_level: &str,
        reason: &str,
        timeout: Duration,
    ) -> PermissionOutcome {
        let rpc_id = self.pending.mint_id();
        let rx = self.pending.register(&rpc_id);
        // BUG-20261227-068：tool 实参是 auditor 的 operation 名（process_exec
        // 等）或哨兵串（guardian_review 等）；哨兵串映射落 other 时按
        // target（该路径下 = 真实工具名）回落，让审批卡 kind 语义化。
        let kind = {
            let k = map_tool_kind(tool);
            if k == "other" {
                map_tool_kind(target)
            } else {
                k
            }
        };
        let params = json!({
            "sessionId": self.session_id,
            "toolCall": {
                "toolCallId": rpc_id,
                "title": tool,
                "kind": kind,
                "rawInput": target,
            },
            "options": [
                {"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"},
                {"optionId": "reject_once", "name": "Reject once", "kind": "reject_once"},
            ],
            "_meta": {
                "nemesisbot": {"risk_level": risk_level, "reason": reason},
            },
        });
        let frame = make_request(&rpc_id, "session/request_permission", params);
        if self.outbound.send(frame).await.is_err() {
            // 客户端已断开：登记表同步自清（同族——register 先于 send，
            // 失败早退不摘条目就是泄漏）。
            self.pending.resolve(&rpc_id, None);
            return PermissionOutcome::FailClosed;
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(outcome)) => outcome,
            // 超时 / oneshot 发送端已 drop（登记表被清）/ 接收失败 → 失败
            // 关闭（BUG-20261210-004：未获用户决定 ≠ 用户拒绝）。
            // 失败臂摘除自身 rpc_id（复用
            // resolve 的 remove 路径，传 None = 结果 FailClosed、sender 丢弃）
            // ——否则编辑器侧从不回帧时超时条目滞留登记表恒久泄漏。
            _ => {
                self.pending.resolve(&rpc_id, None);
                PermissionOutcome::FailClosed
            }
        }
    }
}

/// 审批 → ACP permission 桥：实现
/// `nemesis_security::auditor::ApprovalManager`（sync 阻塞 trait）。
/// 装配进该 session 的 `approval_slot`——auditor 发起审批时经
/// [`PermissionGate`] 走 `session/request_permission`，编辑器即审批 UI。
/// 阻塞桥接用 block_in_place（WebQuestionBroker 同款；要求 multi-thread
/// runtime——`nemesisbot acp` 经 `#[tokio::main]` 默认 multi-thread）。
/// security feature off（IoT 裁剪构建）时整个桥不存在——协议层（gate/
/// permission 往返）不依赖它，照常工作。
#[cfg(feature = "security")]
pub struct AcpApprovalManager {
    gate: Arc<PermissionGate>,
    /// 审批台账（tasks.db approvals 表；broker="acp"）。None = 本工作区
    /// tasks.db 打不开（open 失败已 loud warn）——审批照常走编辑器，仅丢
    /// 重启补裁记账能力（诚实降级）。
    journal: Option<std::sync::Arc<dyn nemesis_types::approval_journal::ApprovalJournal>>,
}

#[cfg(feature = "security")]
impl nemesis_security::auditor::ApprovalManager for AcpApprovalManager {
    fn is_running(&self) -> bool {
        true
    }

    fn request_approval_sync(
        &self,
        request_id: &str,
        operation: &str,
        target: &str,
        risk_level: &str,
        reason: &str,
        timeout_secs: u64,
    ) -> Result<nemesis_security::auditor::ApprovalVerdict, String> {
        // pending 记账（尽力而为，失败 loud error 不阻断审批主链路）。
        if let Some(j) = self.journal.as_ref() {
            let entry = nemesis_types::approval_journal::ApprovalJournalEntry {
                id: request_id.to_string(),
                broker: "acp".to_string(),
                short_id: None,
                operation: operation.to_string(),
                target: target.to_string(),
                risk_level: risk_level.to_string(),
                reason: reason.to_string(),
                payload: serde_json::json!({ "timeout_secs": timeout_secs }),
                status: nemesis_types::approval_journal::status::PENDING.to_string(),
                created_at: chrono::Local::now().to_rfc3339(),
                decided_at: None,
                decision_note: None,
                decided_by: None,
            };
            if let Err(e) = j.record_pending(&entry) {
                tracing::error!(
                    "[AcpApproval] approval journal record_pending failed for {request_id}: {e}"
                );
            }
        }
        let handle = tokio::runtime::Handle::current();
        let gate = Arc::clone(&self.gate);
        let outcome = tokio::task::block_in_place(|| {
            handle.block_on(async move {
                gate.request(
                    operation,
                    target,
                    risk_level,
                    reason,
                    Duration::from_secs(timeout_secs.max(1)),
                )
                .await
            })
        });
        // 裁决记账（幂等条件更新；失败 warn 不阻断——裁决已生效）。
        // BUG-20261210-006：台账状态对齐 web/channel 超时臂口径——FailClosed
        // （未获用户决策）归 Expired + note 留真实归因 + decided_by "timeout"；
        // 显式拒绝仍归 Denied（journal 头注释钦定「超时归 Expired」）。
        if let Some(j) = self.journal.as_ref() {
            let (decision, note, decided_by) = match outcome {
                PermissionOutcome::Allowed => (
                    nemesis_types::approval_journal::ApprovalDecision::Approved,
                    None,
                    "acp-editor",
                ),
                PermissionOutcome::Denied => (
                    nemesis_types::approval_journal::ApprovalDecision::Denied,
                    None,
                    "acp-editor",
                ),
                PermissionOutcome::FailClosed => (
                    nemesis_types::approval_journal::ApprovalDecision::Expired,
                    Some(format!(
                        "编辑器 {timeout_secs}s 预算内无决策，fail-closed 自动拒绝"
                    )),
                    "timeout",
                ),
            };
            if let Err(e) = j.record_decision(request_id, decision, note.as_deref(), decided_by) {
                tracing::warn!(
                    "[AcpApproval] approval journal decision record failed for {request_id}: {e}"
                );
            }
        }
        Ok(match outcome {
            PermissionOutcome::Allowed => nemesis_security::auditor::ApprovalVerdict::approved(),
            // BUG-20261221-022：「user rejected」语义由 auditor 侧统一注入
            // （来源分流）——note 不再自述，避免链上双重前缀
            // （"user rejected: user rejected via editor (ACP)"）。
            PermissionOutcome::Denied => nemesis_security::auditor::ApprovalVerdict::denied(),
            // BUG-20261210-004：超时/断连/不可解析归因「未获用户裁决」，
            // 不伪造「user rejected」——对齐 web/channel 桥的 timed out 话术。
            // BUG-20261221-022：denied_system——fail-closed 是系统裁决，
            // 审计链如实归因（不再被一刀切拼成「user rejected: …」）。
            PermissionOutcome::FailClosed => {
                nemesis_security::auditor::ApprovalVerdict::denied_system(format!(
                    "no user decision from editor within {timeout_secs}s budget (fail-closed)"
                ))
            }
        })
    }
}

/// 审批桥装配单点（session 装配与回归测试共用）：创建
/// [`AcpApprovalManager`] 并**双写**两处槽——auditor 自身的
/// `approval_manager` 槽（ABAC ask 判词的唯一读取点，gateway
/// runtime.rs:742 同款）+ `shared.approval_slot`（memory/skills 闸的
/// 延迟解析槽）。缺 auditor 侧写入 = ask 规则 fail-closed 立拒，
/// `session/request_permission` 永不发出（BUG-20261201-161）。
#[cfg(feature = "security")]
fn wire_approval_bridge(
    shared: &crate::agent_factory::SharedResources,
    gate: &Arc<PermissionGate>,
    journal: Option<std::sync::Arc<dyn nemesis_types::approval_journal::ApprovalJournal>>,
) {
    let approval_mgr = Arc::new(AcpApprovalManager {
        gate: Arc::clone(gate),
        journal,
    });
    if let Some(plugin) = shared.security_plugin.as_ref() {
        let mgr_for_auditor =
            Arc::clone(&approval_mgr) as Arc<dyn nemesis_security::auditor::ApprovalManager>;
        plugin.auditor().set_approval_manager(mgr_for_auditor);
    }
    *shared.approval_slot.write() = Some(approval_mgr);
}

// ---------------------------------------------------------------------------
// 驱动 seams（协议层 ⇄ agent 装配层解耦）
// ---------------------------------------------------------------------------

/// turn 期间 update 载荷的出口；server 包装成 `session/update` 帧
/// （sessionId 由 server 盖章，驱动不感知）。
pub type UpdateSink = mpsc::Sender<Value>;

/// 一轮 prompt 的执行方（生产 = LoopDriver，测试 = 假驱动）。
/// dyn 兼容：手写 boxed future（项目无 async_trait 依赖）。
pub trait PromptDriver: Send + Sync {
    fn prompt<'a>(
        &'a self,
        text: String,
        sink: UpdateSink,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = TurnOutcome> + Send + 'a>>;
}

/// session 装配方（生产 = RealSessionFactory 的同源装配；测试 = 假）。
pub trait SessionFactory: Send + Sync {
    fn create<'a>(
        &'a self,
        cwd: PathBuf,
        session_id: String,
        gate: Arc<PermissionGate>,
    ) -> Pin<Box<dyn Future<Output = Result<Box<dyn PromptDriver>, String>> + Send + 'a>>;
}

// ---------------------------------------------------------------------------
// Server 核心
// ---------------------------------------------------------------------------

struct AcpSession {
    driver: Box<dyn PromptDriver>,
    /// 在飞 turn 的取消令牌（cancel 通知取走并触发；轮间清空）。
    cancel: Mutex<Option<CancellationToken>>,
    /// 同会话串行（spec：一轮未完不发下一轮）；Arc 化见 BUG-20261208-069。
    turn_lock: Arc<tokio::sync::Mutex<()>>,
}

/// 会话表容量上限（BUG-20261117-072）：每个 session/new 走一次完整 K1
/// 装配（security 8 层 + SQLite 审批台账 + 事件泵），MB 级驻留/会话；
/// dispatch 无 session/close，stdio EOF 前表只增不减——编辑器进程寿命
/// 内无界增长。超限按 LRU 逐出空闲会话；cwd 存根保留使被逐会话下次
/// prompt 透明重装。
const MAX_ACP_SESSIONS: usize = 32;

/// 逐出后保留的最小存根：cwd（透明重装入参）+ last_used（LRU 记账，
/// prompt 命中与重装都盖章）。
struct SessionStub {
    cwd: PathBuf,
    last_used: Instant,
}

/// prompt 侧会话解析失败两态：真未知（-32602，原语义）vs 逐出后重装
/// 失败（-32603，装配层错误——该会话确实存在过，错误语义必须可区分）。
#[derive(Debug)]
enum SessionLookupFailure {
    Unknown,
    RebuildFailed(String),
}

struct AcpServerCore {
    sessions: Mutex<HashMap<String, Arc<AcpSession>>>,
    /// cwd 存根表：session_id → 装配 cwd。会话被 LRU 逐出后存根仍在，
    /// prompt 命中存根即透明重装（每条仅一个 PathBuf + Instant）。
    session_stubs: Mutex<HashMap<String, SessionStub>>,
    outbound: mpsc::Sender<Value>,
    pending: Arc<PendingPermissions>,
    factory: Arc<dyn SessionFactory>,
    version: String,
}

impl AcpServerCore {
    async fn send(&self, frame: Value) {
        let _ = self.outbound.send(frame).await;
    }

    fn initialize_result(&self, client_version: u16) -> Value {
        // 版本协商：client 版本 = 我们支持的 → 原样回；否则回我们最新（1），
        // 客户端不支持则自行断开（spec 语义）。
        let negotiated = if client_version == PROTOCOL_VERSION {
            client_version
        } else {
            PROTOCOL_VERSION
        };
        json!({
            "protocolVersion": negotiated,
            "agentInfo": {"name": "nemesisbot", "version": self.version},
            "agentCapabilities": {
                "loadSession": false,
                "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
                "mcpCapabilities": {"http": false, "sse": false},
            },
            "authMethods": [],
        })
    }

    async fn handle_session_new(&self, id: Option<Value>, params: Value) {
        let Some(id) = id else { return };
        let cwd = params.get("cwd").and_then(|v| v.as_str()).unwrap_or("");
        let cwd = match validate_cwd(cwd) {
            Ok(p) => p,
            Err(e) => {
                self.send(make_error(id, -32602, &e)).await;
                return;
            }
        };
        let mcp_servers = params
            .get("mcpServers")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0);
        if mcp_servers > 0 {
            // 诚实边界：per-session 动态 MCP v1 不支持（见模块头）。
            eprintln!(
                "acp: session mcpServers ({mcp_servers}) ignored in v1; configure MCP via config.json"
            );
        }
        let session_id = uuid::Uuid::new_v4().simple().to_string();
        let gate = Arc::new(PermissionGate::new(
            session_id.clone(),
            self.outbound.clone(),
            Arc::clone(&self.pending),
        ));
        match self
            .factory
            .create(cwd.clone(), session_id.clone(), gate)
            .await
        {
            Ok(driver) => {
                // 会话表有界化（BUG-20261117-072）：先逐出再入册，稳态
                // 表长 = cap；cwd 存根随会话入册（LRU 记账基准戳）。
                self.evict_idle_session(None);
                self.session_stubs
                    .lock()
                    .expect("session stubs lock poisoned")
                    .insert(
                        session_id.clone(),
                        SessionStub {
                            cwd,
                            last_used: Instant::now(),
                        },
                    );
                self.sessions
                    .lock()
                    .expect("sessions lock poisoned")
                    .insert(
                        session_id.clone(),
                        Arc::new(AcpSession {
                            driver,
                            cancel: Mutex::new(None),
                            turn_lock: Arc::new(tokio::sync::Mutex::new(())),
                        }),
                    );
                self.send(make_result(id, json!({"sessionId": session_id})))
                    .await;
            }
            Err(e) => {
                self.send(make_error(
                    id,
                    -32603,
                    &format!("session create failed: {e}"),
                ))
                .await;
            }
        }
    }

    async fn handle_prompt(&self, id: Option<Value>, params: Value) {
        let Some(id) = id else { return };
        let Some(sid) = params
            .get("sessionId")
            .and_then(|v| v.as_str())
            .map(str::to_string)
        else {
            self.send(make_error(id, -32602, "missing sessionId")).await;
            return;
        };
        // BUG-20261208-069：返回即持 turn_lock owned guard，防窗内被并发逐出成孤儿 Arc。
        let (session, _guard) = match self.get_or_rebuild_session(&sid).await {
            Ok(pair) => pair,
            Err(SessionLookupFailure::Unknown) => {
                self.send(make_error(id, -32602, &format!("unknown sessionId: {sid}")))
                    .await;
                return;
            }
            Err(SessionLookupFailure::RebuildFailed(e)) => {
                self.send(make_error(
                    id,
                    -32603,
                    &format!("session rebuild failed: {e}"),
                ))
                .await;
                return;
            }
        };
        let blocks = params
            .get("prompt")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let text = match content_blocks_to_text(&blocks) {
            Ok(t) => t,
            Err(e) => {
                self.send(make_error(id, -32602, &e)).await;
                return;
            }
        };

        // guard 已由 get_or_rebuild_session 持有；锁住后才登记本轮 cancel token。
        let token = CancellationToken::new();
        *session.cancel.lock().expect("cancel lock poisoned") = Some(token.clone());

        // update 泵：驱动 → session/update 帧（sessionId 盖章），FIFO 保证
        // 全部 update 先于 prompt 响应出站（spec：updates before response）。
        let (utx, mut urx) = mpsc::channel::<Value>(64);
        let pump_sid = sid.clone();
        let pump_out = self.outbound.clone();
        let pump = tokio::spawn(async move {
            while let Some(u) = urx.recv().await {
                let frame = make_notification(
                    "session/update",
                    json!({"sessionId": pump_sid, "update": u}),
                );
                if pump_out.send(frame).await.is_err() {
                    break;
                }
            }
        });

        let outcome = session.driver.prompt(text, utx, token).await;
        // prompt 返回时 utx 已 drop；泵排干缓冲后自行退出——await 它即
        // 保证「update 全部出站后才发响应」。
        let _ = pump.await;
        *session.cancel.lock().expect("cancel lock poisoned") = None;

        // 最终文本（Done/Error）作为收尾 chunk 诚实送达。
        if let Some(text) = outcome.final_text() {
            self.send(make_notification(
                "session/update",
                json!({"sessionId": sid, "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": text},
                }}),
            ))
            .await;
        }
        self.send(make_result(
            id,
            json!({"stopReason": outcome.stop_reason()}),
        ))
        .await;
    }

    fn handle_cancel(&self, params: &Value) {
        let Some(sid) = params.get("sessionId").and_then(|v| v.as_str()) else {
            return;
        };
        if let Some(session) = self
            .sessions
            .lock()
            .expect("sessions lock poisoned")
            .get(sid)
            .cloned()
            && let Some(token) = session.cancel.lock().expect("cancel lock poisoned").take()
        {
            token.cancel();
        }
    }

    /// 会话表有界化逐出扫描（BUG-20261117-072）。表长达到
    /// [`MAX_ACP_SESSIONS`] 时按 LRU（存根 last_used）逐出空闲会话：
    /// - turn 在飞者不可逐（`turn_lock.try_lock()` 即取即放探针，
    ///   `agents/runtime.rs` watchdog_tick 同款避让）——逐出在飞会话 =
    ///   Arc 虽仍存活但 cancel 令牌永失联，session/cancel 表现成挂死；
    ///   已返回给 prompt 的会话 guard 已在手（BUG-20261208-069），同样避让；
    /// - cwd 存根不删：被逐会话下次 prompt 走 [`Self::get_or_rebuild_session`]
    ///   透明重装（session_key 持久在 session_logs，历史续上）；
    /// - 全部在飞（无可逐受害者）= 软上限：warn 留痕、照常放行新会话，
    ///   宁超限不拒新（编辑器多窗口并发属正常形态）。
    ///
    /// `exclude`：刚入册的新会话/重装会话（其 turn_lock 必然空闲，若不
    /// 排除会在「其余全忙」的窄竞态下被当作唯一受害者逐出，令调用方
    /// 拿着孤儿 Arc 跑轮次）。锁序：sessions（外）→ stubs（内），全仓
    /// 无反向嵌套。
    fn evict_idle_session(&self, exclude: Option<&str>) {
        loop {
            let victim = {
                let sessions = self.sessions.lock().expect("sessions lock poisoned");
                if sessions.len() < MAX_ACP_SESSIONS {
                    return;
                }
                let stubs = self
                    .session_stubs
                    .lock()
                    .expect("session stubs lock poisoned");
                let mut victim: Option<(String, Instant)> = None;
                for (id, stub) in stubs.iter() {
                    if Some(id.as_str()) == exclude {
                        continue;
                    }
                    let Some(sess) = sessions.get(id) else {
                        // 已逐出（存根保留）或装配窗口——跳过。
                        continue;
                    };
                    // BUG-20261208-069：借用 try_lock 与 owned guard 互斥，已返回会话同样避让。
                    if sess.turn_lock.try_lock().is_err() {
                        continue; // turn 在飞，避让
                    }
                    if victim.as_ref().is_none_or(|(_, t)| stub.last_used < *t) {
                        victim = Some((id.clone(), stub.last_used));
                    }
                }
                victim.map(|(id, _)| id)
            };
            let Some(id) = victim else {
                tracing::warn!(
                    cap = MAX_ACP_SESSIONS,
                    "[ACP] 会话表达软上限且全部在飞轮，放行新会话（不逐出不拒绝）"
                );
                return;
            };
            self.sessions
                .lock()
                .expect("sessions lock poisoned")
                .remove(&id);
            tracing::info!(
                session = %id,
                cap = MAX_ACP_SESSIONS,
                "[ACP] 会话表满，LRU 逐出空闲会话（cwd 存根保留，后续 prompt 透明重装）"
            );
        }
    }

    /// prompt 侧会话解析：命中即盖章 LRU；miss 而存根在 = 被 LRU 逐出
    /// 的会话，用存根 cwd 透明重装（完整 K1 装配；session_key `acp:{id}`
    /// 持久在 session_logs——对话历史自动续上，对编辑器 UX 无感）。
    /// 并发同 sid 双 prompt 重装：`entry()` 竞态败者丢弃自装结果复用
    /// 胜者（`agents/runtime.rs` get_or_spawn 同款形态）。重装全程不持
    /// std 锁跨 await（factory.create 内部完整装配耗时不受限）。
    ///
    /// 返回 `(session, owned guard)`（BUG-20261208-069）：sessions 锁内取锁，
    /// 杜绝返回窗及等待窗内的孤儿 Arc 逐出竞态。
    async fn get_or_rebuild_session(
        &self,
        sid: &str,
    ) -> Result<(Arc<AcpSession>, tokio::sync::OwnedMutexGuard<()>), SessionLookupFailure> {
        loop {
            // 命中：sessions 锁内取 Arc + try_lock_owned；stubs 盖章单独碰（锁序不嵌套反向）。
            let (existing, guard) = {
                let sessions = self.sessions.lock().expect("sessions lock poisoned");
                let s = sessions.get(sid).cloned();
                let guard = s
                    .as_ref()
                    .and_then(|s| Arc::clone(&s.turn_lock).try_lock_owned().ok());
                (s, guard)
            };
            if let Some(s) = existing {
                let guard = match guard {
                    Some(g) => g,
                    None => {
                        let g = Arc::clone(&s.turn_lock).lock_owned().await;
                        // 等锁期间若会话已被并发逐出，释锁重试避免返回孤儿 Arc。
                        let still_present = self
                            .sessions
                            .lock()
                            .expect("sessions lock poisoned")
                            .get(sid)
                            .is_some_and(|cur| Arc::ptr_eq(cur, &s));
                        if !still_present {
                            drop(g);
                            continue;
                        }
                        g
                    }
                };
                if let Some(stub) = self
                    .session_stubs
                    .lock()
                    .expect("session stubs lock poisoned")
                    .get_mut(sid)
                {
                    stub.last_used = Instant::now();
                }
                return Ok((s, guard));
            }
            // miss：查 cwd 存根——真未知会话维持 -32602 语义。
            let cwd = {
                let stubs = self
                    .session_stubs
                    .lock()
                    .expect("session stubs lock poisoned");
                stubs.get(sid).map(|s| s.cwd.clone())
            };
            let Some(cwd) = cwd else {
                return Err(SessionLookupFailure::Unknown);
            };
            // 存根命中：透明重装（不持锁跨 await）。
            let gate = Arc::new(PermissionGate::new(
                sid.to_string(),
                self.outbound.clone(),
                Arc::clone(&self.pending),
            ));
            let driver = self
                .factory
                .create(cwd, sid.to_string(), gate)
                .await
                .map_err(SessionLookupFailure::RebuildFailed)?;
            let fresh = Arc::new(AcpSession {
                driver,
                cancel: Mutex::new(None),
                turn_lock: Arc::new(tokio::sync::Mutex::new(())),
            });
            // 入册（竞态败者复用胜者）+ 同锁取 guard + 回到有界纪律（排除自身防窄竞态自逐）。
            let (session, guard) = {
                let mut sessions = self.sessions.lock().expect("sessions lock poisoned");
                match sessions.entry(sid.to_string()) {
                    Entry::Occupied(e) => {
                        let s = e.get().clone();
                        let guard = Arc::clone(&s.turn_lock).try_lock_owned().ok();
                        (s, guard)
                    }
                    Entry::Vacant(e) => {
                        e.insert(Arc::clone(&fresh));
                        let guard = Arc::clone(&fresh.turn_lock)
                            .try_lock_owned()
                            .expect("fresh turn_lock must be unlocked");
                        (fresh, Some(guard))
                    }
                }
            };
            let guard = match guard {
                Some(g) => g,
                None => {
                    let g = Arc::clone(&session.turn_lock).lock_owned().await;
                    let still_present = self
                        .sessions
                        .lock()
                        .expect("sessions lock poisoned")
                        .get(sid)
                        .is_some_and(|cur| Arc::ptr_eq(cur, &session));
                    if !still_present {
                        drop(g);
                        continue;
                    }
                    g
                }
            };
            if let Some(stub) = self
                .session_stubs
                .lock()
                .expect("session stubs lock poisoned")
                .get_mut(sid)
            {
                stub.last_used = Instant::now();
            }
            self.evict_idle_session(Some(sid));
            return Ok((session, guard));
        }
    }

    async fn dispatch(self: &Arc<Self>, msg: Value) {
        let Some(method) = msg
            .get("method")
            .and_then(|v| v.as_str())
            .map(str::to_string)
        else {
            // 无 method = 对端响应帧：permission 裁决回灌按 JSON-RPC id 路由。
            if let Some(id) = msg.get("id").and_then(|v| v.as_str()) {
                let result = msg.get("result");
                self.pending.resolve(id, result);
            }
            return;
        };
        let id = msg.get("id").cloned().filter(|v| !v.is_null());
        let params = msg.get("params").cloned().unwrap_or(Value::Null);
        match method.as_str() {
            "initialize" => {
                let client_version = params
                    .get("protocolVersion")
                    .and_then(|v| v.as_u64())
                    // BUG-20261124-015：越域值按「未报版本」落缺省，拒绝裸
                    // `as u16` 截断——截断值恰好等于 PROTOCOL_VERSION 时，
                    // 本应走协商回退臂的未知版本被误判为「匹配」（协商面
                    // 语义反转）。
                    .filter(|v| *v <= u16::MAX as u64)
                    .unwrap_or(PROTOCOL_VERSION as u64) as u16;
                if let Some(id) = id {
                    self.send(make_result(id, self.initialize_result(client_version)))
                        .await;
                }
            }
            "session/new" => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.handle_session_new(id, params).await;
                });
            }
            "session/prompt" => {
                let this = Arc::clone(self);
                tokio::spawn(async move {
                    this.handle_prompt(id, params).await;
                });
            }
            "session/cancel" => self.handle_cancel(&params),
            _ => {
                // 未知/未宣告方法：请求回 -32601（session/load 等不宣告的
                // 方法同此——诚实 method not found）；通知无 id，静默忽略。
                if let Some(id) = id {
                    self.send(make_error(
                        id,
                        -32601,
                        &format!("Method not found: {method}"),
                    ))
                    .await;
                }
            }
        }
    }
}

/// 读一行帧 → dispatch，直到 EOF。行解析失败回 -32700（id 未知 → null）；
/// 超限帧（> `frame_cap`，成帧字节闸）同样回 -32700 并**继续服务**。
async fn read_dispatch_loop(
    reader: impl AsyncRead + Unpin,
    core: Arc<AcpServerCore>,
    frame_cap: usize,
) -> Result<(), String> {
    let mut lines = LineReader::new(reader, frame_cap);
    while let Some((oversized, line)) = lines.next_line().await? {
        if oversized {
            core.send(make_error(
                Value::Null,
                -32700,
                "Parse error: frame exceeds size limit",
            ))
            .await;
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(&line) {
            Ok(msg) => core.dispatch(msg).await,
            Err(_) => {
                core.send(make_error(Value::Null, -32700, "Parse error"))
                    .await
            }
        }
    }
    Ok(())
}

/// 带字节上限的行读取器：跨调用持久 pending 缓冲（换行之后的字节保留
/// 到下次结算——合块多帧不丢），单行物化上限 `cap`，超限转入丢弃模式
/// （消费至换行、不物化）。
///
/// 无效 UTF-8 以 lossy 替换（U+FFFD）——后续解析必失败回 -32700，服务
/// 存活；旧 `lines()` 形态遇无效 UTF-8 直接终止整个 server（同族脆弱点，
/// 一并收敛）。ACP 与 mcp-serve 两个 stdio 入口共享（crate 内唯一实现）。
pub(crate) struct LineReader<R: AsyncRead + Unpin> {
    reader: R,
    /// 已从 reader 消费、尚未结算的字节（跨 `next_line` 持久）。
    pending: Vec<u8>,
    cap: usize,
    /// 超限丢弃模式：消费 pending 直到换行为止（只消费不物化）。
    dropping: bool,
    /// 已确认「无换行」的前缀长度（字节）。超大无换行行按 8KB chunk 渐进
    /// 累积时，每轮全量重扫 pending 是 O(n²)（BUG-20261126-110：生产
    /// cap=64MB 时 ≈275GB 字节扫描——实测 debug 构建烧 704 CPU 秒不回帧；
    /// 读循环单线程队头阻塞，扫描期间所有帧无法处理）。cursor 化后每字节
    /// 只扫一次；任何 drain/clear/take 缩短 pending 的路径一律归零。
    scanned: usize,
}

impl<R: AsyncRead + Unpin> LineReader<R> {
    pub(crate) fn new(reader: R, cap: usize) -> Self {
        Self {
            reader,
            pending: Vec::new(),
            cap,
            dropping: false,
            scanned: 0,
        }
    }

    /// 结算一行。返回 `Ok(None)` = EOF 且无残余；`Some((oversized, line))`
    /// = 一行（不含 `\n`，超过 cap 截断）；`Err` = IO 错误。
    pub(crate) async fn next_line(&mut self) -> Result<Option<(bool, String)>, String> {
        loop {
            if self.dropping {
                // 超限残余：丢到换行为止（cursor 只扫未扫区段——
                // `[..scanned]` 已在早前迭代证明无换行，cursor 前不可能藏）。
                if let Some(pos) = self.pending[self.scanned..]
                    .iter()
                    .position(|&b| b == b'\n')
                {
                    let abs = self.scanned + pos;
                    self.pending.drain(..=abs);
                    self.dropping = false;
                    self.scanned = 0;
                } else {
                    // 无换行可丢：整段皆弃物，清空（原语义）。
                    self.pending.clear();
                    self.scanned = 0;
                }
            }
            if let Some(pos) = self.pending[self.scanned..]
                .iter()
                .position(|&b| b == b'\n')
            {
                let abs = self.scanned + pos;
                let mut line: Vec<u8> = self.pending.drain(..abs).collect();
                self.pending.remove(0); // 吃掉 '\n'
                self.scanned = 0;
                let oversized = line.len() > self.cap;
                line.truncate(self.cap);
                return Ok(Some((
                    oversized,
                    String::from_utf8_lossy(&line).into_owned(),
                )));
            }
            // 全部 pending 均无换行：cursor 推进到 len，下轮只扫新 chunk。
            self.scanned = self.pending.len();
            if self.pending.len() > self.cap {
                // 无换行累积已超限：截断物化到 cap 即刻结算（服务端持有
                // 内存封顶 cap + 单个 read chunk），转入丢弃模式消费残余。
                let mut line = std::mem::take(&mut self.pending);
                self.scanned = 0;
                line.truncate(self.cap);
                self.dropping = true;
                return Ok(Some((true, String::from_utf8_lossy(&line).into_owned())));
            }
            let mut chunk = [0u8; 8192];
            let n = self
                .reader
                .read(&mut chunk)
                .await
                .map_err(|e| format!("stdin read failed: {e}"))?;
            if n == 0 {
                // EOF：有残余则结算为最后一行（无换行结尾），否则读尽。
                return if self.pending.is_empty() {
                    Ok(None)
                } else {
                    let oversized = self.pending.len() > self.cap;
                    let mut line = std::mem::take(&mut self.pending);
                    self.scanned = 0;
                    line.truncate(self.cap);
                    Ok(Some((
                        oversized,
                        String::from_utf8_lossy(&line).into_owned(),
                    )))
                };
            }
            self.pending.extend_from_slice(&chunk[..n]);
        }
    }
}

/// 跑 server 直到入站 EOF。transport 泛化（生产 stdio，测试 duplex）。
pub async fn serve(
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin + Send + 'static,
    factory: Arc<dyn SessionFactory>,
    version: String,
) -> Result<(), String> {
    serve_with_frame_cap(reader, writer, factory, version, MAX_FRAME_BYTES).await
}

/// `serve` 的帧上限参数化形态（测试 seam：小 cap 直接测超限拒绝）。
async fn serve_with_frame_cap(
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin + Send + 'static,
    factory: Arc<dyn SessionFactory>,
    version: String,
    frame_cap: usize,
) -> Result<(), String> {
    let (out_tx, mut out_rx) = mpsc::channel::<Value>(256);
    // 出站写者：一行一帧、逐行 flush。core drop（EOF 且在飞 turn 收尾）后
    // 所有 sender 归零 → 通道关闭 → 排干缓冲、flush、退出。
    let writer_task = tokio::spawn(async move {
        let mut w = BufWriter::new(writer);
        while let Some(frame) = out_rx.recv().await {
            let Ok(mut line) = serde_json::to_string(&frame) else {
                continue;
            };
            line.push('\n');
            if w.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if w.flush().await.is_err() {
                break;
            }
        }
    });

    let core = Arc::new(AcpServerCore {
        sessions: Mutex::new(HashMap::new()),
        session_stubs: Mutex::new(HashMap::new()),
        outbound: out_tx,
        pending: Arc::new(PendingPermissions::new()),
        factory,
        version,
    });
    let result = read_dispatch_loop(reader, Arc::clone(&core), frame_cap).await;
    drop(core); // sessions/gates/在飞任务持有的 Arc 归零后通道关闭
    let _ = writer_task.await;
    result
}

// ---------------------------------------------------------------------------
// 生产装配：RealSessionFactory + LoopDriver（同源）
// ---------------------------------------------------------------------------

/// 生产 session 装配：以 cwd 为 workspace 走完整式装配
/// （run.rs 逐行同构），审批槽填 [`AcpApprovalManager`]（ACP 桥）。
pub struct RealSessionFactory {
    pub home: PathBuf,
    /// BUG-20261215-001：记忆面与 gateway 同源接线——server 级单次构建
    /// （run_server_with_io），每会话装配 clone Arc（MemoryManager 含
    /// embedding 模型实例，per-session 重建不可接受）。闸未放行 = None
    /// （诚实缺席，与 gateway 逐字节同判定）。
    #[cfg(feature = "memory")]
    memory_manager: Option<std::sync::Arc<nemesis_memory::manager::MemoryManager>>,
    #[cfg(not(feature = "memory"))]
    memory_manager: Option<()>,
}

impl SessionFactory for RealSessionFactory {
    fn create<'a>(
        &'a self,
        cwd: PathBuf,
        session_id: String,
        gate: Arc<PermissionGate>,
    ) -> Pin<Box<dyn Future<Output = Result<Box<dyn PromptDriver>, String>> + Send + 'a>> {
        Box::pin(async move {
            // 配置必须存在（headless 不隐式 onboard，与 run.rs 同纪律）。
            let config_path = crate::common::config_path(&self.home);
            if !config_path.exists() {
                return Err(format!(
                    "Configuration not found: {}. Run 'nemesisbot onboard default' first.",
                    config_path.display()
                ));
            }
            let cfg = nemesis_config::load_config(&config_path)
                .map_err(|e| format!("failed to load config: {e}"))?;
            // 模型 API key 走 credentials.yaml（与 gateway 同一解析路径）。
            nemesis_config::credentials::set_global_credentials_path(
                nemesis_config::credentials::credentials_path_for_home(&self.home),
            );
            // vault：`vault:<alias>` 解析器同点注入。
            #[cfg(feature = "security")]
            crate::security::vault_runtime::install(&self.home);
            // 主闸裁决已内聚（off 档批）：内部读 raw config.json。
            let security_plugin =
                crate::security::security_setup::build_security_plugin(&self.home).await;

            // 专家模式策略现读源（agents.experts fresh-read；ConfigStore
            // 会 move config_path，先 clone）。
            let experts_config_path = config_path.clone();
            let config_store = Arc::new(nemesis_config::ConfigStore::from_config(
                cfg.clone(),
                config_path,
            ));
            let (event_tx, event_rx) = tokio::sync::broadcast::channel(256);
            // bot 资产锚定根（BUG-20261226-027）：专家定义/错误记录/dev_env
            // 配置/审批台账等 bot 自有持久资产锚 bot home workspace——编辑器
            // cwd 是执行围栏/用户工作树，不是 bot 资产落位（2026-11-16 裁决；
            // BUG-20261218-001 五族修复的同教义 workspace 根级补齐）。
            let asset_ws = acp_session_home_root(&self.home);
            // 专家子代理资源层（2026-11-13）：与 gateway 同型装配——ACP
            // 出口不是专家旁路。专家定义是 bot 域资产，锚 bot home workspace
            //（BUG-20261226-027 前误锚 cwd——写面（建/存专家）会落用户项目树）。
            let experts_store = Arc::new(
                crate::board::experts_store::ExpertsStore::new(&asset_ws)
                    .with_config_path(experts_config_path),
            );
            // 会话错误记录（v1 纯追加旁路，与 gateway/run 同源装配）。
            // 锚 bot 资产根（logs/session_errors 不落编辑器 cwd）。
            let se_enabled = cfg
                .session_error
                .as_ref()
                .map(|s| s.recording)
                .unwrap_or(true);
            nemesis_agent::r#loop::session_error_recorder::init(asset_ws.clone(), se_enabled);
            // 本机开发环境工具链启动锚点自检（与 gateway/run 同源策略，同步
            // await——ACP 会话装配本来就有进程级一次性成本；首扫只发生一次，
            // 后续会话走轻量锚点校验）。失败诚实 warn 不阻塞会话装配。
            // 配置锚 bot 资产根（config/config.dev_env.json 是 bot 域工具链
            // 资源库，不落编辑器 cwd——BUG-20261226-027）。
            {
                let dev_env_cfg_path =
                    nemesis_path::resolve_dev_env_config_path_in_workspace(&asset_ws);
                match nemesis_agent::dev_env::verify_and_repair_on_startup(&dev_env_cfg_path).await
                {
                    Ok(report) => {
                        if report.initial_full_scan {
                            tracing::info!(
                                "[DevEnv] acp session: initial host toolchain scan completed"
                            );
                        } else {
                            tracing::debug!(
                                reprobed = ?report.reprobed_builtins,
                                "[DevEnv] acp session: anchor verify settled"
                            );
                        }
                    }
                    Err(e) => tracing::warn!("[DevEnv] acp session: startup verify failed: {e}"),
                }
            }
            // BUG-20261216-022：ACP skills 面与 gateway 同源接线（loader 恒建 +
            // registry 按 config.skills.json 装配）——此前字面量漏两字段 = 恒
            // None，skills 族四工具在 ACP 会话全部缺席（编辑器出口不是旁路）。
            let (skills_loader, skills_registry) =
                crate::agent_factory::maybe_skills_family(&self.home, &cfg);
            let shared = Arc::new(crate::agent_factory::SharedResources {
                home: self.home.clone(),
                workspace: cwd,
                // bot 资产锚定根（BUG-20261226-027）：build_agent_loop 内的
                // workspace 根级资产族经 asset_workspace_dir() 取 bot home
                // workspace，与下方 build 后的 set_session_home_root 同源。
                asset_workspace: asset_ws,
                config_store,
                security_plugin,
                mcp_enabled: cfg.mcp.as_ref().map(|m| m.enabled).unwrap_or(false),
                mcp_config_path: crate::common::mcp_config_path(&self.home),
                agent_event_tx: Some(event_tx),
                // 入口形态（gap ⑤）：ACP 编辑器接入——面向编辑器协作的
                // 语境说明随身份基座注入（pro 体系；classic 忽略）。
                entrance: nemesis_agent::prompt::Entrance::Acp,
                // 急停态：进程级共享 EstopState（每会话装配各自 new 会变孤岛；
                // gateway 急停经 estop_follower 镜像到共享态——ACP 出口与
                // mcp-serve 同样不是急停旁路）。
                estop: crate::estop_follower::shared_estop(),
                experts: Some(experts_store),
                // BUG-20261215-001：记忆面接线（server 级单次构建的
                // Arc 克隆进每会话装配；None = 闸未放行诚实缺席）。
                memory_manager: self.memory_manager.clone(),
                // BUG-20261216-022：skills 面（loader + registry）接线，同上纪律。
                skills_loader,
                skills_registry,
                ..Default::default()
            });
            let agent_loop = crate::agent_factory::build_agent_loop(&shared)
                .map_err(|e| format!("failed to build agent loop: {e}"))?;
            // 会话资产区根（BUG-20261218-001）：显式锚 bot home workspace。
            // ACP 的 workspace = 编辑器 cwd（用户真实工作树），主装配臂
            // workspace_root 注入 = cwd——未注入时 session_homes_root 走
            // 二层回落 = cwd，uploads 预取/记忆域/hydrate 回退等五族消费
            // 会把 `agents/<id>/home` 资产树写进用户项目目录且无 TTL 清扫
            // 覆盖（2026-11-16 裁决红线；gateway 各形态 workspace 本就是
            // bot home，不受影响）。
            agent_loop.set_session_home_root(acp_session_home_root(&self.home));
            // 安全分级：ACP 是编辑面（用户开编辑器就是来改代码的），
            // 且 ACP v1 无模式切换入口——strict 档的 plan 起步默认（工厂
            // apply_default_chat_mode 已应用）在这里显式重置回 build，否则
            // 编辑会话被写闸砖死（写类工具全被 plan 供给闸拦）。
            agent_loop.set_mode_with_event(nemesis_agent::AgentMode::Build, "", "");
            // 急停跟随任务进程级一次性 spawn（幂等，每会话装配都调也不泄漏）。
            crate::estop_follower::ensure_spawned(self.home.clone());
            // 审批桥：ACP 进程无 dashboard，编辑器即唯一审批面。
            // security feature 关闭时槽是占位，审批整层不存在。
            #[cfg(feature = "security")]
            {
                // 审批台账（bot 资产根的 tasks.db——BUG-20261226-027 前误锚
                // 编辑器 cwd，审批卡一弹用户项目树就长出 tasks.db*；开失败
                // 诚实降级为 None——审批照常，仅丢重启补裁记账）。
                let journal = {
                    let db_path = nemesis_path::resolve_tasks_db_path_in_workspace(
                        &shared.asset_workspace_dir(),
                    );
                    match nemesis_taskstore::TaskDb::open(&db_path) {
                        Ok(db) => Some(std::sync::Arc::new(
                            nemesis_taskstore::SqliteApprovalJournal::from_db(db),
                        )
                            as std::sync::Arc<
                                dyn nemesis_types::approval_journal::ApprovalJournal,
                            >),
                        Err(e) => {
                            tracing::warn!(
                                "[AcpApproval] tasks.db unavailable at {}, approval journal \
                                 disabled (approvals stay memory-only): {e}",
                                db_path.display()
                            );
                            None
                        }
                    }
                };
                wire_approval_bridge(&shared, &gate, journal);
            }
            let _ = &gate; // no-security 编译下 gate 仍被 session 持有语义引用
            let instance = nemesis_agent::instance::AgentInstance::new(agent_loop.config().clone());
            let session_key = format!("acp:{session_id}");
            Ok(Box::new(LoopDriver {
                agent_loop,
                instance: Arc::new(instance),
                event_rx,
                session_key,
            }) as Box<dyn PromptDriver>)
        })
    }
}

/// 生产驱动：持久 `AgentInstance` 跑 `run_with_trace`（多轮上下文延续），
/// broadcast 实时消费工具事件（run.rs json 模式同款 select 模式——
/// JoinHandle 完成态在 select 分支内接住，完成后再 poll 即 panic）。
struct LoopDriver {
    agent_loop: Arc<nemesis_agent::r#loop::AgentLoop>,
    instance: Arc<nemesis_agent::instance::AgentInstance>,
    event_rx: tokio::sync::broadcast::Receiver<nemesis_types::agent::AgentEvent>,
    session_key: String,
}

/// hook 事件 → `session/update` 载荷。TodoUpdated/ModeChanged/审批/
/// 提问事件 v1 不透（审批走 request_permission 交互；TodoUpdated 无 ACP
/// 对应 update 形态，诚实跳过）。
fn map_hook_event(ev: &nemesis_types::agent::AgentEvent) -> Option<Value> {
    match ev {
        nemesis_types::agent::AgentEvent::ToolStarted {
            call_id,
            tool,
            args_preview,
            ..
        } => Some(tool_started_update(call_id, tool, args_preview)),
        nemesis_types::agent::AgentEvent::ToolFinished {
            call_id,
            ok,
            result_preview,
            ..
        } => Some(tool_finished_update(call_id, *ok, result_preview)),
        _ => None,
    }
}

impl PromptDriver for LoopDriver {
    fn prompt<'a>(
        &'a self,
        text: String,
        sink: UpdateSink,
        cancel: CancellationToken,
    ) -> Pin<Box<dyn Future<Output = TurnOutcome> + Send + 'a>> {
        Box::pin(async move {
            let context = nemesis_agent::context::RequestContext::new(
                "acp",
                &self.session_key,
                "acp",
                &self.session_key,
            );
            let trace_id = format!("acp-{}", uuid::Uuid::new_v4().simple());
            let loop_ = Arc::clone(&self.agent_loop);
            let inst = Arc::clone(&self.instance);
            let cancel_for_run = cancel.clone();
            // run 用的克隆进 spawn（loop_ 本体留给收尾的 work 桶收口，
            // BUG-20261207-031）。
            let loop_for_run = Arc::clone(&loop_);
            let mut handle = tokio::spawn(async move {
                loop_for_run
                    .run_with_trace(
                        &inst,
                        &text,
                        &context,
                        &trace_id,
                        false,
                        &cancel_for_run,
                        None,
                        &[],
                    )
                    .await
            });
            let mut rx = self.event_rx.resubscribe();
            // sender 全部消失（session 被拆）后 recv() 恒即时返回
            // Err(Closed)：用标志禁用 recv 臂，select 只剩 run 收尾一个
            // 可完成分支。不能留空臂（Closed 后每次 loop 迭代立即
            // Ready → 热空转烧 CPU 直到 run 结束，BUG-20261117-060），
            // 也不能在 handler 体里 pending 挂起——select 进入 handler
            // 后只 poll handler，其他分支（handle）会被饿死成永久死锁。
            // （crate::board::local_dispatch::wait_estop 的 pending 挂起之所以成立，
            // 是它作为**分支表达式**只挂自己那条臂。）
            let mut rx_closed = false;
            let events = loop {
                tokio::select! {
                    biased;
                    res = &mut handle => break res.unwrap_or_default(),
                    ev = rx.recv(), if !rx_closed => match ev {
                        Ok(ev) => {
                            // 出站通道关闭（客户端断开）：继续跑完，结局
                            // 无人接收而已（`let _ =` 显式吞错）。
                            if let Some(u) = map_hook_event(&ev) {
                                let _ = sink.send(u).await;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            eprintln!("acp: {n} live events dropped (consumer too slow)");
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            rx_closed = true;
                        }
                    },
                }
            };
            // BUG-20261207-031 work 桶收口：prompt 直调 run_with_trace（不经
            // finalize_turn_shared 的 finish 收口点），turn 结束取走桶防残留
            // 到进程结束（编辑器长会话同键多轮，begin 逐轮重置不兜底）。
            let _ = loop_.work_recorder().finish(&self.session_key);
            // 收尾排干残余工具事件（完成先行发生于 try_recv——最后的
            // tool_end 不丢，编辑器侧不留悬空 in_progress 工具卡；排干后
            // future 结束、sink drop、泵排尽退出，顺序即「update 先于响应」）。
            // drain_residual 穿透 Lagged：环形缓冲被覆盖时尾部事件仍可读，
            // 不在首个 Lagged 处提前终止把配对 tool_end 整体丢弃。
            for ev in crate::session::event_drain::drain_residual(&mut rx) {
                if let Some(u) = map_hook_event(&ev) {
                    let _ = sink.send(u).await;
                }
            }

            // fold（run_detached 同序：Done 优先；取消优先于一切——token 已
            // 触发时结局必为 cancelled，符合 spec「即使底层异常也回 cancelled」）。
            if cancel.is_cancelled() {
                return TurnOutcome::Cancelled;
            }
            let mut done: Option<String> = None;
            let mut error: Option<String> = None;
            for e in events {
                match e {
                    nemesis_agent::types::AgentEvent::Done(m) => done = Some(m),
                    nemesis_agent::types::AgentEvent::Error(e) => error = Some(e),
                    _ => {}
                }
            }
            match (done, error) {
                (Some(m), _) => TurnOutcome::Completed(m),
                (None, Some(e)) => TurnOutcome::Failed(e),
                (None, None) => TurnOutcome::Failed("agent produced no output".to_string()),
            }
        })
    }
}

// ---------------------------------------------------------------------------
// 入口
// ---------------------------------------------------------------------------

/// `nemesisbot acp`：stdio 上跑 ACP server 直到 EOF。日志全走 stderr
/// （main 侧 `ensure_default_logger` 为 stderr 形态；stdout 是协议帧专用
/// 通道，任何打印都会污染协议流）。生产 transport 在 [`Self::commands`] 层
/// `run()` 接线（stdin/stdout）；本函数即 transport 注入版单一入口。
///
/// 测试纪律：测试不得借用本函数的默认 stdio 形态——宿主给 cargo test 一条
/// 「打开、无数据、永不 EOF」的管道时，serve 的 blocking 读会永久占住
/// stdin 锁并拖死整个测试进程
/// （stdin-eof-assumption-test-deadlock-fix），
/// 测试一律走 `commands::acp::run_with_io` 喂 duplex。
pub async fn run_server_with_io(
    home: PathBuf,
    reader: impl AsyncRead + Unpin,
    writer: impl AsyncWrite + Unpin + Send + 'static,
) -> Result<(), String> {
    // D-3（复核）：会话日志平化迁移（SAN-01）与 gateway 同源
    // （幂等 best-effort）——ACP 每会话式装配会读写 session_logs，
    // 旧嵌套目录历史先平化再服务。
    nemesis_agent::chat_log::migrate_nested_session_logs();
    // BUG-20261215-001：记忆面 server 级单次构建（闸未放行/未启用 =
    // None 诚实缺席）。config 读失败 best-effort None——配置缺席的
    // fail-loud 语义归 session create（原路径不变）。
    let memory_manager = match nemesis_config::load_config(&crate::common::config_path(&home)) {
        Ok(cfg) => crate::agent_factory::maybe_memory_manager(&home, &cfg)
            .await
            .unwrap_or(None),
        Err(_) => None,
    };
    let factory = Arc::new(RealSessionFactory {
        home,
        memory_manager,
    });
    let version = crate::common::format_version();
    serve(reader, writer, factory, version).await
}

#[cfg(test)]
mod tests;
