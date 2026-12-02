//! Webhook inbound channel (HTTP POST, API key auth, request-response blocking).
//!
//! ⚠ **状态（2026-11-18 用户裁定）：未接线保留件——不删、暂不接线，未来会有用。**
//! - 生产装配面全缺是**有意现状**（manager 无配置段、gateway 无构造点、
//!   nemesis-config 无配置段、config 模板无键），非待修缺陷；零件级测试
//!   全部保留。BUG-20261031-247 排除项「半成品死通道」的处置以此注记为准。
//! - 与 events 系统的 webhook **重名不同物**：活的 webhook 在
//!   nemesis-web `handlers/events_webhook.rs` + `nemesis-events`
//!   （`POST /api/events/webhook/{token}`，token→规则→投递进绑定会话，
//!   只回成败）。本模块是另一形态：阻塞请求-响应式通用 webhook API
//!   通道（LLM 回复作 HTTP 响应体返回）。
//! - 未来接线时按当轮设计重审语义（阻塞响应/会话路由/鉴权默认不照本
//!   模块现状默认采信）；装配五件套与参考先例（LINE 总线注入 /
//!   wecom axum 端点）已在 2026-11-18 调查中摸清。
//! - msg_class 单轨的语义伪造键剥离面已对齐（2026-11-22
//!   BUG-20261122-031：process_request 对调用方 body metadata 过
//!   strip_forge_keys，与 web ingress 同清单同函数）。
//!
//! Original design intent: Receives HTTP POST requests, publishes them to
//! the message bus as InboundMessages, and returns the resulting
//! OutboundMessage content as the HTTP response. Supports API key
//! authentication and path-based routing.

use async_trait::async_trait;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, info, warn};

use nemesis_types::channel::OutboundMessage;
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel};

/// Webhook inbound channel configuration.
/// SEC-002（BUG-20261111-068）：api_key 脱敏。
#[derive(Clone)]
pub struct WebhookInboundConfig {
    /// Listen address (e.g. ":9090").
    pub listen_addr: String,
    /// Webhook path (e.g. "/webhook/incoming").
    pub path: String,
    /// API key for authentication (empty = fail-closed, all requests rejected).
    pub api_key: String,
    /// Allowed sender IDs.
    pub allow_from: Vec<String>,
}

crate::debug_redact::impl_redacted_debug!(WebhookInboundConfig {
    plain { listen_addr, path, allow_from }
    secret { api_key }
});

impl Default for WebhookInboundConfig {
    fn default() -> Self {
        Self {
            listen_addr: ":9090".to_string(),
            path: "/webhook/incoming".to_string(),
            api_key: String::new(),
            allow_from: Vec::new(),
        }
    }
}

/// Webhook request body.
#[derive(Debug, Deserialize)]
pub struct WebhookRequest {
    pub content: String,
    pub sender_id: Option<String>,
    pub chat_id: Option<String>,
    pub metadata: Option<HashMap<String, serde_json::Value>>,
}

/// Webhook response body.
#[derive(Serialize)]
pub struct WebhookResponse {
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Pending request waiting for response.
struct PendingRequest {
    tx: tokio::sync::oneshot::Sender<String>,
    deadline: tokio::time::Instant,
}

/// Webhook inbound channel.
pub struct WebhookInboundChannel {
    base: BaseChannel,
    config: WebhookInboundConfig,
    running: Arc<parking_lot::RwLock<bool>>,
    pending: dashmap::DashMap<String, PendingRequest>,
    outbound_queue: RwLock<Vec<OutboundMessage>>,
}

impl WebhookInboundChannel {
    /// Creates a new `WebhookInboundChannel`.
    pub fn new(config: WebhookInboundConfig) -> Result<Self> {
        let listen_addr = if config.listen_addr.is_empty() {
            ":9090".to_string()
        } else {
            config.listen_addr.clone()
        };
        let path = if config.path.is_empty() {
            "/webhook/incoming".to_string()
        } else {
            config.path.clone()
        };

        Ok(Self {
            base: BaseChannel::new("webhook"),
            config: WebhookInboundConfig {
                listen_addr,
                path,
                ..config
            },
            running: Arc::new(parking_lot::RwLock::new(false)),
            pending: dashmap::DashMap::new(),
            outbound_queue: RwLock::new(Vec::new()),
        })
    }

    /// Returns the listen address.
    pub fn listen_addr(&self) -> &str {
        &self.config.listen_addr
    }

    /// Returns the webhook path.
    pub fn path(&self) -> &str {
        &self.config.path
    }

    /// Validates the API key from a request header.
    ///
    /// F9（fail-closed）：未配置 `api_key`（空串）时一律拒绝所有请求，
    /// 不走 `verify_token` 的「expected 空 = 不设闸」约定，避免部署者忘配
    /// key 时端点匿名暴露；非空时走 `nemesis-utils` 单一真相源恒时比较。
    pub fn validate_api_key(&self, provided_key: &str) -> bool {
        if self.config.api_key.is_empty() {
            return false;
        }
        nemesis_utils::verify::verify_token(provided_key, &self.config.api_key)
    }

    /// Registers a pending request and returns the receiver.
    pub fn register_pending(
        &self,
        chat_id: String,
        timeout: Duration,
    ) -> tokio::sync::oneshot::Receiver<String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending.insert(
            chat_id,
            PendingRequest {
                tx,
                deadline: tokio::time::Instant::now() + timeout,
            },
        );
        rx
    }

    /// Extracts path segments for routing.
    /// Pattern: /webhook/{channel_name}/{chat_id}
    pub fn extract_routing<'a>(
        path: &'a str,
        base_path: &str,
    ) -> (Option<&'a str>, Option<&'a str>) {
        let base = base_path.trim_end_matches('/');
        let remaining = match path.strip_prefix(base) {
            Some(r) => r,
            None => return (None, None),
        };
        let remaining = remaining.trim_start_matches('/');
        if remaining.is_empty() {
            return (None, None);
        }

        let parts: Vec<&str> = remaining.splitn(2, '/').collect();
        let channel = parts.first().copied().filter(|s| !s.is_empty());
        let chat_id = parts.get(1).copied().filter(|s| !s.is_empty());

        (channel, chat_id)
    }

    /// Processes a webhook request.
    pub fn process_request(
        &self,
        req: &WebhookRequest,
    ) -> (String, String, HashMap<String, String>) {
        let sender_id = req
            .sender_id
            .clone()
            .unwrap_or_else(|| "webhook".to_string());
        let chat_id = req
            .chat_id
            .clone()
            .unwrap_or_else(|| "webhook:default".to_string());

        let mut metadata = HashMap::new();
        metadata.insert("platform".to_string(), "webhook_inbound".to_string());

        if let Some(ref extra) = req.metadata {
            for (k, v) in extra {
                let val = match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                metadata.insert(k.clone(), val);
            }
        }

        // 语义伪造键剥离（msg_class 单轨 §10-6 对齐，BUG-20261122-031）：
        // 调用方 body 的 metadata 键完全外部可控——`system_notice` 可伪造
        // 系统通告落盘章与实时 SystemNotice 事件、`cron_job_id`/
        // `turn_wal_resume`/`instruction_kind` 是闸门/改判语义键、
        // `hook_prompt` 是直塞门识别键。与 web ingress（nemesis-web
        // server.rs chat.send）同一清单同一函数（strip_forge_keys 单一
        // 真相源）；未接线保留件先补闸，未来接线时不再依赖「接线当轮
        // 重审」兜住本面。
        let metadata = nemesis_types::channel::strip_forge_keys(metadata);

        (sender_id, chat_id, metadata)
    }

    /// Drains all queued outbound messages (for testing).
    pub fn drain_outbound(&self) -> Vec<OutboundMessage> {
        self.outbound_queue.write().drain(..).collect()
    }

    /// Cleans up expired pending requests.
    pub fn cleanup_expired(&self) {
        let now = tokio::time::Instant::now();
        self.pending.retain(|_, pr| now < pr.deadline);
    }
}

#[async_trait]
impl Channel for WebhookInboundChannel {
    fn name(&self) -> &str {
        self.base.name()
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    async fn start(&self) -> Result<()> {
        if self.config.api_key.is_empty() {
            warn!(
                listen_addr = %self.config.listen_addr,
                path = %self.config.path,
                "[WebhookInboundChannel] api_key is empty — fail-closed: all inbound webhook requests will be rejected until api_key is configured"
            );
        }
        info!(
            listen_addr = %self.config.listen_addr,
            path = %self.config.path,
            auth = !self.config.api_key.is_empty(),
            "[WebhookInboundChannel] starting webhook inbound channel"
        );
        *self.running.write() = true;
        self.base.set_enabled(true);
        info!("[WebhookInboundChannel] Webhook inbound channel started");
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[WebhookInboundChannel] stopping webhook inbound channel");
        *self.running.write() = false;
        self.base.set_enabled(false);
        self.pending.clear();
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !*self.running.read() {
            return Err(NemesisError::Channel(
                "webhook inbound channel not running".to_string(),
            ));
        }

        self.base.record_sent();

        // Try to resolve a pending request
        if let Some((_, pending)) = self.pending.remove(&msg.chat_id) {
            let _ = pending.tx.send(msg.content);
            return Ok(());
        }

        // No pending request, queue for testing
        debug!(chat_id = %msg.chat_id, "[WebhookInboundChannel] no pending request, queueing");
        self.outbound_queue.write().push(msg);
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
