//! NemesisBot - Observer Framework
//!
//! Event-driven observation system for tracking agent conversation lifecycle.
//! Supports both async (Emit) and sync (EmitSync) event delivery.

use async_trait::async_trait;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tracing::warn;

/// Event type identifiers for conversation lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventType {
    ConversationStart,
    ConversationEnd,
    LlmRequest,
    LlmResponse,
    ToolCall,
}

impl std::fmt::Display for EventType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ConversationStart => write!(f, "conversation_start"),
            Self::ConversationEnd => write!(f, "conversation_end"),
            Self::LlmRequest => write!(f, "llm_request"),
            Self::LlmResponse => write!(f, "llm_response"),
            Self::ToolCall => write!(f, "tool_call"),
        }
    }
}

/// A conversation event with typed data.
#[derive(Debug, Clone)]
pub struct ConversationEvent {
    pub event_type: EventType,
    pub trace_id: String,
    pub timestamp: chrono::DateTime<chrono::Local>,
    pub data: EventData,
}

/// Typed event data payloads.
#[derive(Debug, Clone)]
pub enum EventData {
    ConversationStart(ConversationStartData),
    ConversationEnd(ConversationEndData),
    LlmRequest(LlmRequestData),
    LlmResponse(LlmResponseData),
    ToolCall(ToolCallData),
}

/// Data for conversation start events.
#[derive(Debug, Clone)]
pub struct ConversationStartData {
    pub session_key: String,
    pub channel: String,
    pub chat_id: String,
    pub sender_id: String,
    pub content: String,
}

/// Data for conversation end events.
#[derive(Debug, Clone)]
pub struct ConversationEndData {
    pub session_key: String,
    pub channel: String,
    pub chat_id: String,
    pub total_rounds: u32,
    pub total_duration: Duration,
    pub content: String,
    pub error: Option<String>,
}

/// Data for LLM request events.
///
/// Mirrors Go `LLMRequestData` from module/observer/observer.go.
/// The `messages` and `tools` fields contain the full conversation context
/// sent to the LLM, while `messages_count` and `tools_count` are convenience
/// fields for quick access.
#[derive(Clone)]
pub struct LlmRequestData {
    pub round: u32,
    pub model: String,
    pub provider_name: String,
    pub api_key: String,
    pub api_base: String,
    pub http_headers: HashMap<String, String>,
    /// Full provider configuration as a JSON value.
    pub full_config: Option<serde_json::Value>,
    /// Full message list sent to the LLM (serialized as JSON values).
    pub messages: Vec<serde_json::Value>,
    /// Full tool definitions sent to the LLM (serialized as JSON values).
    pub tools: Vec<serde_json::Value>,
    /// Convenience: number of messages (mirrors Go's len(Messages)).
    pub messages_count: usize,
    /// Convenience: number of tools (mirrors Go's len(Tools)).
    pub tools_count: usize,
}

impl std::fmt::Debug for LlmRequestData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // SEC-002（BUG-20261228-100，BUG-20261207-034 挂账 api_key 观察链族）：
        // api_key / http_headers（可携带 Authorization）/ full_config（可内嵌
        // api_key）三个凭据面字段非空整体脱敏不逐键判断（空集合/None 传真实
        // 容器保留原形态），其余字段原样保留诊断价值。
        let headers_redacted = format!("<redacted {} headers>", self.http_headers.len());
        let config_redacted = "<redacted>".to_string();
        let headers_dbg: &dyn std::fmt::Debug = if self.http_headers.is_empty() {
            &self.http_headers
        } else {
            &headers_redacted
        };
        let config_dbg: &dyn std::fmt::Debug = if self.full_config.is_some() {
            &config_redacted
        } else {
            &self.full_config
        };
        f.debug_struct("LlmRequestData")
            .field("round", &self.round)
            .field("model", &self.model)
            .field("provider_name", &self.provider_name)
            .field(
                "api_key",
                &if self.api_key.is_empty() {
                    "<empty>"
                } else {
                    "<redacted>"
                },
            )
            .field("api_base", &self.api_base)
            .field("http_headers", headers_dbg)
            .field("full_config", config_dbg)
            .field("messages", &self.messages)
            .field("tools", &self.tools)
            .field("messages_count", &self.messages_count)
            .field("tools_count", &self.tools_count)
            .finish()
    }
}

/// Data for LLM response events.
///
/// Mirrors Go `LLMResponseData` from module/observer/observer.go.
/// Contains the full tool calls list and usage info in addition to
/// the convenience `tool_calls_count` field.
#[derive(Debug, Clone)]
pub struct LlmResponseData {
    pub round: u32,
    pub duration: Duration,
    pub content: String,
    /// Full tool calls from the LLM response (serialized as JSON values).
    pub tool_calls: Vec<serde_json::Value>,
    /// Convenience: number of tool calls.
    pub tool_calls_count: usize,
    /// Token usage information.
    pub usage: Option<UsageInfo>,
    pub finish_reason: Option<String>,
    /// Raw HTTP request body sent to the LLM API (for logging).
    pub raw_request_body: Option<serde_json::Value>,
    /// Raw HTTP response body received from the LLM API (for logging).
    pub raw_response_body: Option<String>,
}

/// Token usage information, mirroring Go's `providers.UsageInfo`.
#[derive(Debug, Clone, Default)]
pub struct UsageInfo {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
    /// Cached prompt tokens (DeepSeek: prompt_cache_hit_tokens, OpenAI: cached_tokens).
    pub cached_tokens: Option<i64>,
    /// Cache creation tokens (Anthropic: cache_creation_input_tokens).
    pub cache_creation_tokens: Option<i64>,
    /// Cache read tokens (Anthropic: cache_read_input_tokens).
    pub cache_read_tokens: Option<i64>,
}

/// Data for tool call events.
///
/// Mirrors Go `ToolCallData` from module/observer/observer.go.
#[derive(Debug, Clone)]
pub struct ToolCallData {
    pub tool_name: String,
    /// Full tool call arguments as a JSON object (mirrors Go's `Arguments map[string]interface{}`).
    pub arguments: HashMap<String, serde_json::Value>,
    pub success: bool,
    pub duration: Duration,
    pub error: Option<String>,
    pub llm_round: u32,
    pub chain_pos: u32,
    /// Full tool execution result (also kept on the success path).
    ///
    /// Historically the ToolCall conversion only kept the result string in
    /// `error` on failure and dropped it on success, so observers could never
    /// scan tool outputs (credentials / DLP / sensitive-page detection).
    /// `None` for constructors that predate the field.
    pub result: Option<String>,
}

/// Observer trait for receiving conversation events.
#[async_trait]
pub trait Observer: Send + Sync {
    /// Name of the observer for identification.
    fn name(&self) -> &str;

    /// Handle a conversation event.
    async fn on_event(&self, event: ConversationEvent);
}

/// Manager for multiple observers with async and sync delivery.
pub struct Manager {
    observers: Arc<RwLock<Vec<Arc<dyn Observer>>>>,
}

impl Manager {
    /// Create a new observer manager.
    pub fn new() -> Self {
        Self {
            observers: Arc::new(RwLock::new(Vec::new())),
        }
    }

    /// Register an observer.
    pub async fn register(&self, observer: Arc<dyn Observer>) {
        let mut obs = self.observers.write().await;
        obs.push(observer);
    }

    /// Register an observer synchronously（`try_write` 快路——供 sync 构造
    /// 上下文用，如 agent_factory；不走 block_in_place，current-thread
    /// runtime 也安全）。锁被占/有等待者时返回 false（调用方诚实处置）。
    pub fn try_register(&self, observer: Arc<dyn Observer>) -> bool {
        match self.observers.try_write() {
            Ok(mut obs) => {
                obs.push(observer);
                true
            }
            Err(_) => false,
        }
    }

    /// Unregister an observer by name.
    pub async fn unregister(&self, name: &str) {
        let mut obs = self.observers.write().await;
        obs.retain(|o| o.name() != name);
    }

    /// Emit an event to all observers asynchronously.
    /// Each observer runs in its own tokio task.
    /// Matches Go's `Emit()` which spawns a goroutine with `defer recover()`.
    /// Tokio's task runtime already catches panics in spawned tasks.
    pub async fn emit(&self, event: ConversationEvent) {
        let observers = self.observers.read().await;
        for obs in observers.iter() {
            let o = Arc::clone(obs);
            let e = event.clone();
            tokio::spawn(async move {
                o.on_event(e).await;
            });
        }
    }

    /// Emit an event to all observers synchronously.
    /// Use for events where all observers must complete before proceeding.
    /// Matches Go's `EmitSync()` with `defer recover()` wrapping each call.
    /// Each observer is spawned in its own task; if one panics, the rest still run.
    pub async fn emit_sync(&self, event: ConversationEvent) {
        // BUG-20261115-012：快照一次后**立刻放锁**——旧实现读守卫横跨整个
        // 观察者执行循环（含逐个 handle.await），任何观察者在 on_event 里
        // 重入本 manager（register/unregister/unregister_all，内部
        // write().await）即构成「写者等读者、读者（本循环）等写者任务」
        // 的循环等待死锁，agent loop 硬挂。快照语义与旧实现等价（列表在
        // 本次 emit 开始时冻结；循环中重入注册只影响下一次 emit，不会让
        // 本次迭代无限增长）。
        let observers: Vec<Arc<dyn Observer>> = {
            let observers = self.observers.read().await;
            observers.iter().cloned().collect()
        };
        for o in observers {
            let e = event.clone();
            let name = o.name().to_string();
            // Spawn and await sequentially, with panic recovery via JoinHandle
            let handle = tokio::spawn(async move {
                o.on_event(e).await;
            });
            if let Err(err) = handle.await
                && err.is_panic()
            {
                warn!("Observer {} panicked during emit_sync", name);
            }
        }
    }

    /// Unregister all observers.
    pub async fn unregister_all(&self) {
        let mut obs = self.observers.write().await;
        obs.clear();
    }

    /// Check if any observers are registered.
    pub async fn has_observers(&self) -> bool {
        let obs = self.observers.read().await;
        !obs.is_empty()
    }
}

impl Default for Manager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
