//! Web channel - WebSocket-based chat channel.
//!
//! Mirrors Go's `module/channels/web.go`. Uses dependency injection via
//! `WebServerOps` trait to avoid circular dependencies with nemesis-web.

use async_trait::async_trait;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tracing::{debug, error, info, warn};

use nemesis_types::channel::OutboundMessage;
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel, EventDedup};

// ---------------------------------------------------------------------------
// Web server operations trait (dependency injection)
// ---------------------------------------------------------------------------

/// Trait for web server operations needed by WebChannel.
///
/// Implemented by nemesis-web's WebServer or a test mock. This avoids
/// a direct dependency from nemesis-channels on nemesis-web.
pub trait WebServerOps: Send + Sync {
    /// Send a message to a specific WebSocket session.
    ///
    /// `model` carries the producing model (`provider/name`) for the web
    /// channel's per-message "供应商·模型名" badge; `None` for non-assistant /
    /// badge-less deliveries. Implementations that don't care (test mocks)
    /// accept it via `_: Option<&str>`.
    ///
    /// `session_key`（optional）为 agent 会话键——chat_event_log 断线补拉
    /// 环形缓冲的记录键；`None` 回退连接级 session_id。
    ///
    /// `source_node`（optional）为集群续行归属——实际干活的
    /// worker 节点名，web 前端据此渲染「节点 X」徽章；`None`（非集群回复）
    /// 不写帧键，与历史行为逐字节一致。
    ///
    /// `note_kind`（optional，2026-11-09 压缩提示徽标化）为压缩过程系统
    /// 注记标记——实现方以 role="system" 下发并携带帧键，前端渲染折叠
    /// 小徽标；`None` = 正常回合回复（role="assistant" 旧行为不变）。
    ///
    /// `occupies`（optional，2026-11-11 行号锚漂移根修）为帧占行真相——
    /// 前端行号锚三态计数（Some(true) 落盘占锚 / Some(false) 瞬态回执
    /// 不占锚 / None 旧规则 user/assistant 占行）；实现方以帧键下发，
    /// chat.sync 补拉同形态。
    fn send_to_session(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        model: Option<&str>,
        session_key: Option<&str>,
        source_node: Option<&str>,
        note_kind: Option<&str>,
        occupies: Option<bool>,
    ) -> std::result::Result<(), String>;

    /// Send history content to a specific session.
    fn send_history_to_session(
        &self,
        session_id: &str,
        content: &str,
    ) -> std::result::Result<(), String>;

    /// Broadcast a message to all active sessions.
    fn broadcast(&self, content: &str) -> std::result::Result<(), String>;

    /// Get all active session IDs.
    fn active_session_ids(&self) -> Vec<String>;

    /// Start the web server.
    fn start_server(&self) -> std::result::Result<(), String>;

    /// Stop the web server.
    fn stop_server(&self);

    /// Set the workspace path for API handlers.
    /// Mirrors Go's `web.Server.SetWorkspace()`.
    fn set_workspace(&self, workspace: &str) {
        let _ = workspace; // default no-op
    }

    /// Set the current LLM model name for display/status purposes.
    /// Mirrors Go's `web.Server.SetModelName()`.
    fn set_model_name(&self, name: &str) {
        let _ = name; // default no-op
    }
}

// ---------------------------------------------------------------------------
// Web channel configuration
// ---------------------------------------------------------------------------

/// Web channel configuration.
///
/// SEC-002（BUG-20261111-068）：手写 Debug 替代 derive——auth_token 脱敏
/// （与 nemesis-config 侧 WebChannelConfig 同字段同威胁模型；本侧此前是
/// 隔壁漏网）。
///
/// 曾经携带的 `session_timeout_secs`/`allow_from` 已移除（BUG-20261116-035）：
/// 二者在 WebChannel 内零消费——session_timeout 由装配点 web_init 直接
/// `WebServer::set_session_timeout` 接线（语义单一真相源
/// `SessionManager::timeout_from_config_secs`）；allow_from 对 web 无生效
/// 语义（入站身份是每连接临时会话 id，无稳定 sender 可门控），非空配置
/// 在 web_init 响亮 WARN。
#[derive(Clone)]
pub struct WebChannelConfig {
    pub host: String,
    pub port: u16,
    pub ws_path: String,
    pub auth_token: String,
}

crate::debug_redact::impl_redacted_debug!(WebChannelConfig {
    plain { host, port, ws_path }
    secret { auth_token }
});

impl Default for WebChannelConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 8080,
            ws_path: "/ws".to_string(),
            auth_token: String::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// WebChannel
// ---------------------------------------------------------------------------

/// A WebSocket-based chat channel that integrates with a web server.
///
/// Handles:
/// - Starting/stopping the web server via injected `WebServerOps`
/// - Routing outbound messages to WebSocket sessions
/// - Broadcasting to all active sessions
/// - Session-based message routing (web:<session-id>)
pub struct WebChannel {
    base: BaseChannel,
    config: WebChannelConfig,
    server: parking_lot::RwLock<Option<Arc<dyn WebServerOps>>>,
    running: AtomicBool,
    /// （死会话软失败）：已做过「目标会话不存在」一次性
    /// WARN 的 session_id 集合。标签页关闭/重连后旧 chat_id 失效是常态
    /// （ConvRouter latest-wins 设计的预期后果，正文已落 chat_log 可经
    /// 历史加载恢复），逐轮 ERROR 刷屏无信息量——每目标只 WARN 一次，
    /// 后续降 debug。BUG-20261209-010：改用 base::EventDedup（cap 1024
    /// 有界 FIFO）——旧 HashSet insert-only 形态在长跑网关上逐 reconnect
    /// 无界积累（websocket 同族 BUG-20261205-007 reader_tasks 泄漏教训）。
    dead_targets: EventDedup,
}

impl WebChannel {
    /// Creates a new `WebChannel` with the given configuration.
    pub fn new(config: WebChannelConfig) -> Self {
        Self {
            base: BaseChannel::new("web"),
            config,
            server: parking_lot::RwLock::new(None),
            running: AtomicBool::new(false),
            dead_targets: EventDedup::new(),
        }
    }

    /// Creates a new `WebChannel` with default configuration.
    pub fn with_defaults() -> Self {
        Self::new(WebChannelConfig::default())
    }

    /// Inject the web server implementation.
    pub fn set_server(&self, ops: Arc<dyn WebServerOps>) {
        *self.server.write() = Some(ops);
    }

    /// 死目标会话一次性留痕——同 session_id 首次 WARN
    /// （带恢复路径说明），之后 debug。跨消息去重靠 `dead_targets`
    /// （EventDedup 有界 FIFO，超窗淘汰后同一目标再 WARN 一次）。返回
    /// 是否首次记录（测试探针）。
    fn note_dead_target(&self, session_id: &str, chat_id: &str) -> bool {
        let first = self.dead_targets.check_and_record(session_id);
        if first {
            warn!(
                session_id = %session_id,
                chat_id = %chat_id,
                "[WebChannel] outbound target session is gone (tab closed / reconnected?); message kept in chat history only, further reports for this target downgraded to debug"
            );
        } else {
            debug!(
                session_id = %session_id,
                chat_id = %chat_id,
                "[WebChannel] outbound target session still gone; message kept in chat history only"
            );
        }
        first
    }

    /// Get a reference to the web server implementation, if set.
    ///
    /// Mirrors Go's `WebChannel.GetServer()`. Returns an `Option<Arc<..>>`
    /// so callers can interact with the server for external integration.
    pub fn get_server(&self) -> Option<Arc<dyn WebServerOps>> {
        self.server.read().clone()
    }

    /// Set the workspace path on the web server for API handlers.
    ///
    /// Mirrors Go's `WebChannel.SetWorkspace()`. Delegates to the server's
    /// `set_workspace()` method if a server is configured.
    pub fn set_workspace(&self, workspace: &str) {
        let server = self.server.read();
        if let Some(srv) = server.as_ref() {
            srv.set_workspace(workspace);
        }
    }

    /// Set the current LLM model name on the web server.
    ///
    /// Mirrors Go's `WebChannel.SetModelName()`. Delegates to the server's
    /// `set_model_name()` method if a server is configured.
    pub fn set_model_name(&self, name: &str) {
        let server = self.server.read();
        if let Some(srv) = server.as_ref() {
            srv.set_model_name(name);
        }
    }

    /// Returns whether the channel is running.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Broadcasts a message to all active web sessions.
    pub fn broadcast_to_all(&self, content: &str) -> Result<()> {
        let server = self.server.read();
        if let Some(srv) = server.as_ref() {
            srv.broadcast(content).map_err(NemesisError::Channel)
        } else {
            warn!("[WebChannel] no web server configured for broadcast");
            Ok(())
        }
    }

    /// Returns the listen address.
    pub fn listen_addr(&self) -> String {
        format!("{}:{}", self.config.host, self.config.port)
    }
}

impl Default for WebChannel {
    fn default() -> Self {
        Self::with_defaults()
    }
}

#[async_trait]
impl Channel for WebChannel {
    fn name(&self) -> &str {
        self.base.name()
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    async fn start(&self) -> Result<()> {
        info!(
            host = %self.config.host,
            port = self.config.port,
            path = %self.config.ws_path,
            "[WebChannel] starting"
        );

        // Start the web server if configured
        {
            let server = self.server.read();
            if let Some(srv) = server.as_ref() {
                srv.start_server().map_err(|e| {
                    error!(error = %e, "[WebChannel] server failed to start");
                    NemesisError::Channel(e)
                })?;
            }
        }

        // Brief wait to ensure server starts
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        self.running.store(true, Ordering::SeqCst);
        self.base.set_enabled(true);
        // BUG-20261119-194 横向（BUG-20261110-037 同族漏网）：此前从未
        // set_running——trait is_running()（读 base 旗标）恒 false，违反
        // 「start 成功后、stop 前为 running」契约，manager 的运行中守卫
        // （start_all 重复调用跳过）对本通道失效。
        self.base.set_running(true);

        info!(
            url = format!("http://{}:{}", self.config.host, self.config.port),
            "[WebChannel] started"
        );

        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[WebChannel] stopping");

        self.running.store(false, Ordering::SeqCst);
        self.base.set_enabled(false);
        self.base.set_running(false);

        let server = self.server.read();
        if let Some(srv) = server.as_ref() {
            srv.stop_server();
        }

        info!("[WebChannel] stopped");
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !self.is_running() {
            warn!(
                chat_id = %msg.chat_id,
                content_len = msg.content.len(),
                "[WebChannel] not running, cannot send message"
            );
            return Err(NemesisError::Channel("web channel not running".to_string()));
        }

        self.base.record_sent();

        let server = self.server.read();
        let srv = match server.as_ref() {
            Some(s) => s,
            None => {
                warn!("[WebChannel] no web server configured, dropping message");
                return Ok(());
            }
        };

        // Handle broadcast to all sessions
        if msg.chat_id == "web:broadcast" {
            debug!(
                content_len = msg.content.len(),
                "[WebChannel] broadcasting to all sessions"
            );
            return srv.broadcast(&msg.content).map_err(NemesisError::Channel);
        }

        // Extract session ID from chat ID (format: web:<session-id>)
        let session_id = if msg.chat_id.starts_with("web:") {
            &msg.chat_id[4..]
        } else {
            error!(
                chat_id = %msg.chat_id,
                expected_format = "web:<session-id>",
                "[WebChannel] invalid chat ID format"
            );
            return Err(NemesisError::Channel(format!(
                "invalid chat ID format: {}",
                msg.chat_id
            )));
        };

        // Handle history responses via dedicated method
        if msg.message_type == "history" {
            debug!(session_id = %session_id, "[WebChannel] sending history to session");
            return srv
                .send_history_to_session(session_id, &msg.content)
                .map_err(NemesisError::Channel);
        }

        // Send message to session
        debug!(
            session_id = %session_id,
            chat_id = %msg.chat_id,
            content_len = msg.content.len(),
            "[WebChannel] sending message to session"
        );

        // 压缩过程注记帧（2026-11-09）：note_kind 在场 → role="system" +
        // 帧键透传，前端渲染小徽标（不触发回合完成语义——压缩发生在轮中）。
        // None = 正常回复，role="assistant" 逐字节不变。
        let role = if msg.meta.note_kind.is_some() {
            "system"
        } else {
            "assistant"
        };
        if let Err(e) = srv.send_to_session(
            session_id,
            role,
            &msg.content,
            msg.meta.model.as_deref(),
            msg.meta.session_key.as_deref(),
            msg.meta.source_node.as_deref(),
            msg.meta.note_kind.as_deref(),
            msg.meta.occupies,
        ) {
            // （死会话软失败）：目标会话已不在（标签页关闭/
            // 重连换新 session id，ConvRouter latest-wins 残留旧绑定）——
            // 不进 manager 错误路径（dispatch loop WARN + 重试箱），一次性
            // WARN + 后续 debug，返回 Ok。正文已由 agent 落 chat_log，历史
            // 加载即恢复。字符串是 nemesis-web session.rs 的稳定产物。
            if e.contains("session not found or no send queue") {
                self.note_dead_target(session_id, &msg.chat_id);
                return Ok(());
            }
            error!(
                error = %e,
                session_id = %session_id,
                chat_id = %msg.chat_id,
                "[WebChannel] failed to send message to session"
            );
            return Err(NemesisError::Channel(e));
        }

        info!(
            session_id = %session_id,
            chat_id = %msg.chat_id,
            "[WebChannel] message sent to session successfully"
        );

        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
