//! Cluster request logger observer.
//!
//! Logs full LLM request/response details for cluster agent (B-side of
//! peer_chat) — **双臂路由**（v3 批次 3 B6/B9 + 2026-11-28 cluster-uat
//! 根修）：
//!
//! - **任务臂**（worker 腿 execute_new_task/resume_task，`set_task_context`
//!   在场）：per-task 落 `workspace/logs/cluster_logs/{device_id}/
//!   {ts_ms}_{task_id}/`——这是看板档案回传的**功能数据源**（outbox 入队/
//!   启动清扫补入队/D5 兜底拉取都按 `nemesis_path` 固定的 `logs/cluster_logs`
//!   扫，且 task 粒度只有这里有——worker 会话键 `cluster_rpc:{source}/{chat}`
//!   跨任务共享，会话 home/llm/ 无法按 task_id 反查），不是调试日志。
//!   前车之鉴：本目录布局曾被 B9 当调试报文停写，cluster-uat T32/
//!   T-XFER-1~6 六连败实证档案管线全链死（outbox「cluster_logs 无该任务
//!   执行记录」→ 变更集不落地 → merge_and_maybe_review 永等 → 子单卡
//!   in_progress）。
//! - **会话臂**（Swarm 讨论轮等无 task 上下文的会话形态）：真实会话键 →
//!   会话 `home/llm/`（`get_or_create_session_home` 写位分配；解析失败落
//!   `{log_dir}/_no_session/` 安全网——生产配置 log_dir=logs/cluster_logs，
//!   尾缀规则与主 observer 同源）。
//!
//! Architecture:
//! - Reuses `RequestLogger` from `nemesis-agent` for all file writing logic
//!   (zero duplication of format/json/index logic).
//! - Reuses `convert_event` from `nemesis-agent::request_logger_observer`
//!   for event translation.
//! - Owns only the routing decision（任务臂设备目录命名 / 会话臂会话键解析）.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::Local;
use tracing::warn;

use nemesis_agent::request_logger::{
    FinalResponseInfo, LLMRequestInfo, LLMResponseInfo, LocalOperationInfo, LoggingConfig,
    OperationInfo, RequestLogger, UserRequestInfo, resolve_log_path,
};
use nemesis_agent::request_logger_observer::{
    ConversationEndData, ConversationEvent, ConversationStartData, EventData, EventType,
    LLMRequestEventData, LLMResponseEventData, ToolCallEventData, convert_event, in_session_tag,
    no_session_tag,
};

/// Fallback device_id directory name when source node is unknown.
const UNKNOWN_DEVICE_DIR: &str = "_unknown";

/// Current task context for task-arm path construction.
#[derive(Debug, Clone)]
struct TaskContext {
    task_id: String,
    device_id: String,
}

/// Per-conversation state tracked by the observer.
struct ConversationState {
    logger: RequestLogger,
    start_time: chrono::DateTime<Local>,
    last_request_time: Option<chrono::DateTime<Local>>,
}

/// Observer that routes cluster agent LLM activity: task arm → per-task
/// `logs/cluster_logs/{device}/{ts}_{task}/`; session arm → session
/// `home/llm/`.
pub struct ClusterRequestLoggerObserver {
    config: LoggingConfig,
    workspace: PathBuf,
    /// 任务臂路径上下文——worker 腿在 emit_conversation_start 前设置、
    /// 紧随其后清除（上下文只在 handle_conversation_start 消费一次，
    /// 紧括号保证任何退出臂都无泄漏；讨论轮不设置 = 走会话臂）。
    current_task: Mutex<Option<TaskContext>>,
    /// trace_id → conversation state.
    active: Mutex<HashMap<String, ConversationState>>,
}

impl ClusterRequestLoggerObserver {
    /// Create a new observer.
    pub fn new(config: LoggingConfig, workspace: &Path) -> Self {
        Self {
            config,
            workspace: workspace.to_path_buf(),
            current_task: Mutex::new(None),
            active: Mutex::new(HashMap::new()),
        }
    }

    /// Set the current task context（任务臂开关）。
    ///
    /// 由 cluster_agent.rs 在 emit_conversation_start **之前**调用；start
    /// 同步消费上下文构造任务目录，调用方须**紧随其后** clear（见
    /// [`Self::clear_task_context`]）——任何退出臂（cancel/async/error）
    /// 都在 start 之后，紧括号天然无泄漏。
    pub fn set_task_context(&self, task_id: String, device_id: String) {
        let mut ctx = self.current_task.lock().unwrap_or_else(|e| e.into_inner());
        *ctx = Some(TaskContext { task_id, device_id });
    }

    /// Clear the current task context（回到会话臂）。
    ///
    /// 不清 = 后续无上下文事件（讨论轮）继承上一次任务的设备目录——
    /// 讨论报文混进任务档案是数据污染，调用方契约：start 后立即 clear。
    pub fn clear_task_context(&self) {
        let mut ctx = self.current_task.lock().unwrap_or_else(|e| e.into_inner());
        *ctx = None;
    }

    /// Emit a synthetic ConversationStart event.
    ///
    /// Why this exists: `AgentLoop::run_with_trace()` and `resume_execution()`
    /// emit LlmRequest/LlmResponse/ToolCall events but NOT ConversationStart.
    /// The main agent's wrapper (`run_agent_loop`) emits start/end around the
    /// run_with_trace call. Cluster agent calls run_with_trace directly, so it
    /// must emit start/end itself — otherwise the observer's `active` map never
    /// gets the trace_id registered and every subsequent event is dropped.
    ///
    /// `session_key` is the real worker session key（v3 批次 3：合成事件不再拼
    /// `channel:chat_id`——真实键驱动 B6 路由，报文落会话 `home/llm/`）.
    pub fn emit_conversation_start(
        &self,
        trace_id: &str,
        session_key: &str,
        channel: &str,
        chat_id: &str,
        sender_id: &str,
        content: &str,
    ) {
        let event = ConversationEvent {
            event_type: EventType::ConversationStart,
            trace_id: trace_id.to_string(),
            timestamp: chrono::Local::now(),
            data: EventData::ConversationStart(ConversationStartData {
                session_key: session_key.to_string(),
                channel: channel.to_string(),
                chat_id: chat_id.to_string(),
                sender_id: sender_id.to_string(),
                content: content.to_string(),
            }),
        };
        self.dispatch(&event);
    }

    /// Emit a synthetic ConversationEnd event.
    ///
    /// Companion to `emit_conversation_start`. Must be called on every exit
    /// path (success, async, error) to remove the trace_id from the active
    /// map and write the final response file.
    pub fn emit_conversation_end(
        &self,
        trace_id: &str,
        session_key: &str,
        channel: &str,
        chat_id: &str,
        total_rounds: usize,
        content: &str,
        is_error: bool,
    ) {
        let event = ConversationEvent {
            event_type: EventType::ConversationEnd,
            trace_id: trace_id.to_string(),
            timestamp: chrono::Local::now(),
            data: EventData::ConversationEnd(ConversationEndData {
                session_key: session_key.to_string(),
                channel: channel.to_string(),
                chat_id: chat_id.to_string(),
                total_rounds,
                total_duration_ms: 0,
                content: content.to_string(),
                is_error,
            }),
        };
        self.dispatch(&event);
    }

    /// Returns the number of active conversations being tracked.
    #[allow(dead_code)]
    pub fn active_count(&self) -> usize {
        self.active.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    /// Handle conversation start: create logger, build session dir, log user request.
    fn handle_conversation_start(
        &self,
        trace_id: &str,
        timestamp: chrono::DateTime<Local>,
        data: &ConversationStartData,
    ) {
        // enabled 闸先行——禁用态不碰任何写位（零磁盘副作用，与主 observer
        // 闸序同源）。
        if !self.config.enabled {
            return;
        }
        // 双臂路由（模块文档是语义真相源）：任务臂上下文在场 → per-task
        // cluster_logs（档案功能数据源，2026-11-28 cluster-uat 根修恢复）；
        // 否则会话臂（Swarm 讨论轮等会话形态 → home/llm/ 或 _no_session
        // 安全网，B6 语义不变）。
        let logger = {
            let ctx = self
                .current_task
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            if let Some(c) = ctx {
                let device_id = if c.device_id.is_empty() {
                    UNKNOWN_DEVICE_DIR.to_string()
                } else {
                    c.device_id.clone()
                };
                // 委托 nemesis-path 唯一拼接点（web Logs 页 cluster 源同
                // 源读取；outbox 入队按同根扫）。
                let base_dir = nemesis_path::resolve_cluster_logs_dir_in_workspace(&self.workspace)
                    .join(RequestLogger::sanitize_filename(&device_id));
                let ts = Local::now().format("%Y-%m-%d_%H-%M-%S-%3f").to_string();
                let task_part = RequestLogger::sanitize_filename(&c.task_id);
                RequestLogger::new_with_paths(
                    self.config.clone(),
                    base_dir,
                    Some(format!("{}_{}", ts, task_part)),
                )
            } else {
                // 会话臂：worker 腿不经过这里（走任务臂）；讨论轮首轮 emit
                // 时会话尚未定形——此处是写位分配点（get_or_create；真实
                // 会话键无幻影风险）。
                let (base_dir, tag) = match nemesis_agent::session_home::get_or_create_session_home(
                    &data.session_key,
                ) {
                    Some(home) => (
                        home.join("llm"),
                        in_session_tag(&data.sender_id).map(str::to_string),
                    ),
                    None => (
                        resolve_log_path(&self.config.log_dir, &self.workspace).join("_no_session"),
                        no_session_tag(&data.session_key, &data.sender_id),
                    ),
                };
                RequestLogger::new_with_base_and_suffix(
                    self.config.clone(),
                    base_dir,
                    tag.as_deref(),
                )
            }
        };
        if !logger.is_enabled() {
            return;
        }
        if let Err(e) = logger.create_session() {
            warn!(
                "[ClusterRequestLoggerObserver] Failed to create session for trace {}: {}",
                trace_id, e
            );
            return;
        }
        logger.log_user_request(&UserRequestInfo {
            timestamp,
            channel: data.channel.clone(),
            sender_id: data.sender_id.clone(),
            chat_id: data.chat_id.clone(),
            content: data.content.clone(),
        });

        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        active.insert(
            trace_id.to_string(),
            ConversationState {
                logger,
                start_time: timestamp,
                last_request_time: None,
            },
        );
    }

    fn handle_llm_request(&self, trace_id: &str, data: &LLMRequestEventData) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = active.get_mut(trace_id) {
            state.last_request_time = Some(Local::now());

            if self.config.save_raw {
                // Raw mode: log full envelope including raw messages and tools.
                let envelope = serde_json::json!({
                    "timestamp": chrono::Local::now().to_rfc3339(),
                    "round": data.round,
                    "body": {
                        "model": data.model,
                        "messages": data.messages,
                        "tools": data.tools,
                        "messages_count": data.messages_count,
                        "tools_count": data.tools_count,
                    }
                });
                state.logger.log_raw_request_envelope(&envelope);
            } else {
                // Markdown mode: convert serde_json::Value messages to LlmMessage structs.
                let messages: Vec<nemesis_agent::r#loop::LlmMessage> = data
                    .messages
                    .iter()
                    .filter_map(|v| serde_json::from_value(v.clone()).ok())
                    .collect();

                state.logger.log_llm_request(&LLMRequestInfo {
                    round: data.round,
                    timestamp: Local::now(),
                    model: data.model.clone(),
                    provider_name: data.provider_name.clone(),
                    api_key: data.api_key.clone(),
                    api_base: data.api_base.clone(),
                    messages_count: data.messages_count,
                    tools_count: data.tools_count,
                    messages,
                    http_headers: Vec::new(),
                    config: std::collections::HashMap::new(),
                    fallback_attempts: Vec::new(),
                });
            }
        }
    }

    fn handle_llm_response(&self, trace_id: &str, data: &LLMResponseEventData) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = active.get_mut(trace_id) {
            if self.config.save_raw {
                let response_time = chrono::Local::now();
                if let Some(ref resp_body) = data.raw_response_body {
                    state.logger.log_raw_response(
                        resp_body,
                        response_time,
                        data.round,
                        data.duration_ms,
                    );
                }
            } else {
                let tool_calls: Vec<nemesis_agent::request_logger::ToolCallDetail> = data
                    .tool_calls
                    .iter()
                    .filter_map(|v| {
                        let id = v
                            .get("id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let name = v
                            .get("name")
                            .or_else(|| v.get("function").and_then(|f| f.get("name")))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let arguments = v
                            .get("arguments")
                            .or_else(|| v.get("function").and_then(|f| f.get("arguments")))
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        if name.is_empty() {
                            None
                        } else {
                            Some(nemesis_agent::request_logger::ToolCallDetail {
                                id,
                                name,
                                arguments,
                            })
                        }
                    })
                    .collect();

                state.logger.log_llm_response(&LLMResponseInfo {
                    round: data.round,
                    timestamp: Local::now(),
                    duration_ms: data.duration_ms,
                    content: data.content.clone(),
                    tool_calls_count: data.tool_calls_count,
                    finish_reason: data.finish_reason.clone(),
                    tool_calls,
                    usage: nemesis_agent::request_logger::UsageInfo {
                        prompt_tokens: data.prompt_tokens as u32,
                        completion_tokens: data.completion_tokens as u32,
                        total_tokens: data.total_tokens as u32,
                        cached_tokens: data.cached_tokens.unwrap_or(0) as u32,
                    },
                });
            }
        }
    }

    fn handle_tool_call(&self, trace_id: &str, data: &ToolCallEventData) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = active.get_mut(trace_id) {
            let op = OperationInfo {
                op_type: "tool_call".to_string(),
                name: data.tool_name.clone(),
                status: if data.success {
                    "Success".to_string()
                } else {
                    "Failed".to_string()
                },
                error: if data.success {
                    String::new()
                } else {
                    data.error.clone()
                },
                duration_ms: data.duration_ms,
                arguments: data.arguments.clone(),
                result: data.result.clone(),
            };
            state.logger.log_local_operations(&LocalOperationInfo {
                round: data.llm_round,
                timestamp: chrono::Local::now(),
                operations: vec![op],
            });
        }
    }

    fn handle_conversation_end(
        &self,
        trace_id: &str,
        timestamp: chrono::DateTime<Local>,
        data: &ConversationEndData,
    ) {
        let mut active = self.active.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(state) = active.remove(trace_id) {
            let total_duration_ms = if data.total_duration_ms == 0 {
                timestamp
                    .signed_duration_since(state.start_time)
                    .num_milliseconds()
                    .max(0) as u64
            } else {
                data.total_duration_ms
            };

            state.logger.log_final_response(&FinalResponseInfo {
                timestamp,
                total_duration_ms,
                llm_rounds: data.total_rounds,
                content: data.content.clone(),
                channel: data.channel.clone(),
                chat_id: data.chat_id.clone(),
            });
        }
    }

    /// Internal synchronous event dispatch.
    fn dispatch(&self, event: &ConversationEvent) {
        match event.event_type {
            EventType::ConversationStart => {
                if let EventData::ConversationStart(ref data) = event.data {
                    self.handle_conversation_start(&event.trace_id, event.timestamp, data);
                }
            }
            EventType::LLMRequest => {
                if let EventData::LLMRequest(ref data) = event.data {
                    self.handle_llm_request(&event.trace_id, data);
                }
            }
            EventType::LLMResponse => {
                if let EventData::LLMResponse(ref data) = event.data {
                    self.handle_llm_response(&event.trace_id, data);
                }
            }
            EventType::ToolCall => {
                if let EventData::ToolCall(ref data) = event.data {
                    self.handle_tool_call(&event.trace_id, data);
                }
            }
            EventType::ConversationEnd => {
                if let EventData::ConversationEnd(ref data) = event.data {
                    self.handle_conversation_end(&event.trace_id, event.timestamp, data);
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl nemesis_observer::Observer for ClusterRequestLoggerObserver {
    fn name(&self) -> &str {
        "cluster_request_logger"
    }

    async fn on_event(&self, event: nemesis_observer::ConversationEvent) {
        let internal = match convert_event(&event) {
            Some(e) => e,
            None => return,
        };
        self.dispatch(&internal);
    }
}

#[cfg(test)]
mod tests;
