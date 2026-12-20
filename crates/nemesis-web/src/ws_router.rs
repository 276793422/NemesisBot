//! WebSocket API router for request/response dispatch.
//!
//! Provides a modular handler registry where each module (models, channels, etc.)
//! registers a `ModuleHandler`. Incoming `type="request"` messages are dispatched
//! to the matching handler, and responses (with `reqId` correlation) are sent back.

use crate::api_handlers::AppState;
use crate::protocol::ProtocolMessage;
use crate::server::WS_BROADCAST_TIMEOUT;
use crate::session::AuthMethod;
use crate::websocket_handler::SendQueue;
use std::collections::HashMap;
use std::sync::Arc;

// ModuleHandler trait

/// A handler for a specific module's commands.
///
/// Implementations contain business logic and are transport-agnostic.
#[async_trait::async_trait]
pub trait ModuleHandler: Send + Sync {
    /// The module name this handler responds to (e.g., "models", "channels").
    fn module_name(&self) -> &str;

    /// （devtool-upgrade）：本模块的静态命令清单（统一定义——
    /// 与 `handle_cmd` 的 `match cmd` 臂保持一致，运行时 debug warn 纠偏）。
    /// 默认空（渐进补齐）；只列**可枚举的字面量命令**——chat.send 这类走
    /// message 帧不经 request dispatch 的、以及守卫臂动态前缀（如
    /// `board.issue.*` 若改为前缀匹配）不进清单。
    fn commands(&self) -> &'static [&'static str] {
        &[]
    }

    /// Handle a command within this module.
    ///
    /// Returns `Ok(Some(data))` for success with payload, `Ok(None)` for success
    /// with no payload, or `Err(msg)` for failures.
    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String>;
}

// Request context

/// Context provided to each handler invocation.
#[derive(Clone)]
pub struct RequestContext {
    /// The WebSocket session ID.
    pub session_id: String,
    /// Chat ID derived from the WebSocket session (e.g. "web:{uuid}").
    /// Used by handlers that need to propagate chat identity to peer_chat
    /// or other downstream tasks that require per-conversation isolation.
    pub chat_id: String,
    /// Optional workspace path.
    pub workspace: Option<String>,
    /// Home directory where config.json resides.
    pub home: Option<String>,
    /// Shared application state.
    pub state: Arc<AppState>,
    /// How this session authenticated at WS upgrade time.
    ///
    /// Gates dashboard-only commands (e.g. `workflow.set_chat_password`)
    /// so a session that connected via the standalone workflow-chat page
    /// cannot mutate passwords.
    pub auth_method: AuthMethod,
}

// WsRouter

/// Router that dispatches `type="request"` messages to the appropriate module handler.
pub struct WsRouter {
    handlers: HashMap<String, Arc<dyn ModuleHandler>>,
}

impl WsRouter {
    /// Create a new empty router.
    pub fn new() -> Self {
        Self {
            handlers: HashMap::new(),
        }
    }

    /// Register a module handler.
    pub fn register(&mut self, handler: Arc<dyn ModuleHandler>) {
        self.handlers
            .insert(handler.module_name().to_string(), handler);
    }

    /// 全 router 的命令注册表（module → 静态清单）。按 module 名排序——
    /// 内部是 HashMap，迭代顺序不定；不排序则 OnceLock 快照与文档每次漂移。
    /// `system.commands` 与文档生成的单一数据源。
    pub fn commands_registry(&self) -> Vec<(String, Vec<&'static str>)> {
        let mut out: Vec<(String, Vec<&'static str>)> = self
            .handlers
            .values()
            .map(|h| (h.module_name().to_string(), h.commands().to_vec()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Dispatch a request message to the appropriate handler and send the response.
    ///
    /// If no handler is found for the module, sends an error response.
    ///
    /// Capability gate (hardening): workflow-chat sessions get
    /// **nothing** from this router. Their `workflow_chat` module frames are
    /// handled before the router in the WS message loop; every routed module
    /// here is dashboard scope (workflow create/delete/run, board, connectors,
    /// sessions, …), so a weakly-authenticated chat session must never reach
    /// any of them — deny wholesale rather than maintaining a per-command
    /// allowlist that silently rots as modules grow.
    pub async fn dispatch(
        &self,
        msg: &ProtocolMessage,
        ctx: &RequestContext,
        send_queue: &SendQueue,
    ) {
        let req_id = msg.req_id.as_deref().unwrap_or("");

        if let crate::session::AuthMethod::WorkflowChat { workflow } = &ctx.auth_method {
            tracing::warn!(
                session_id = %ctx.session_id,
                module = %msg.module,
                cmd = %msg.cmd,
                workflow = %workflow,
                "[WSAPI] workflow_chat session denied router access"
            );
            let response = ProtocolMessage::response_err(
                &msg.module,
                &msg.cmd,
                req_id,
                "permission_denied: workflow-chat sessions cannot use dashboard WSAPI modules",
            );
            if let Ok(bytes) = response.to_json()
                && let Err(e) = send_queue.send_bounded(bytes, WS_BROADCAST_TIMEOUT).await
            {
                tracing::warn!(
                    req_id = %req_id,
                    error = %e,
                    "[WebSocket] Failed to send WS API response"
                );
            }
            return;
        }

        // 插件 UI 作用域会话（P0.6）：fail-closed 白名单——只放行**本插件
        // 模块**（module == 绑定插件注册名，即 `plugin_<裸名>` 词干）+
        // `plugins.ui.*`（whoami 自证/ticket 列表面——模块内部再按作用域拒
        // list/ticket）+ `plugins.native.*`（P0.7 直调数据面——模块内部再拒
        // 跨插件 call/status 与一切 trust 自信任）。其余 dashboard 模块
        // permission_denied（与 WorkflowChat 全禁臂同构的整体闸，不逐命令
        // 维护清单）。
        if let crate::session::AuthMethod::PluginUi { plugin } = &ctx.auth_method {
            let allowed = msg.module == *plugin
                || msg.module == "plugins.ui"
                || msg.module == "plugins.native";
            if !allowed {
                tracing::warn!(
                    session_id = %ctx.session_id,
                    module = %msg.module,
                    cmd = %msg.cmd,
                    plugin = %plugin,
                    "[WSAPI] plugin-ui scoped session denied out-of-scope module"
                );
                let response = ProtocolMessage::response_err(
                    &msg.module,
                    &msg.cmd,
                    req_id,
                    "permission_denied: plugin-ui scoped session is limited to its own plugin module, plugins.ui and plugins.native",
                );
                if let Ok(bytes) = response.to_json()
                    && let Err(e) = send_queue.send_bounded(bytes, WS_BROADCAST_TIMEOUT).await
                {
                    tracing::warn!(
                        req_id = %req_id,
                        error = %e,
                        "[WebSocket] Failed to send WS API response"
                    );
                }
                return;
            }
        }

        let result = match self.handlers.get(&msg.module) {
            Some(handler) => {
                // 渐进纠偏：debug 构建下 dispatch 到清单外命令时 warn
                //（清单与 match 臂漂移的运行时信号；release 零开销）。
                #[cfg(debug_assertions)]
                {
                    let listed = handler.commands();
                    if !listed.is_empty() && !listed.contains(&msg.cmd.as_str()) {
                        tracing::warn!(
                            module = %msg.module,
                            cmd = %msg.cmd,
                            "[WSAPI] dispatched command not in static commands() list (list drift)"
                        );
                    }
                }
                // BUG-20261221-026：handler panic 不再静默吞掉。同族纪律
                // （AgentLoop tool_dispatch 工具 future catch_unwind→合成
                // 错误）在 WSAPI 分派面缺位——76 模块任一 handler panic
                // = 本 reqId 永无应答（客户端假超时）。panic → 合成 Err
                // 诚实应答；panic 明细经全局 hook 仍落日志。
                let call = handler.handle_cmd(&msg.cmd, msg.data.clone(), ctx);
                match futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(call)).await {
                    Ok(r) => r,
                    Err(panic_payload) => {
                        let detail = if let Some(s) = panic_payload.downcast_ref::<&str>() {
                            (*s).to_string()
                        } else if let Some(s) = panic_payload.downcast_ref::<String>() {
                            s.clone()
                        } else {
                            "opaque panic".to_string()
                        };
                        tracing::error!(
                            module = %msg.module,
                            cmd = %msg.cmd,
                            detail = %detail,
                            "[WSAPI] handler panicked; replying synthetic error"
                        );
                        Err(format!(
                            "handler panicked: {}: {}: {detail}",
                            msg.module, msg.cmd
                        ))
                    }
                }
            }
            None => Err(format!("unknown module: {}", msg.module)),
        };

        // UI 行为遥测（Forge 化重构 G6）：dispatch 流落盘
        // `<ws>/logs/wsapi_usage.jsonl`（用户画像挖掘器的例 2 数据源——
        // 此前 WSAPI 调用零持久化，「使用集群前先去诊断页点一遍」这类
        // UI 行为完全学不到）。fire-and-forget：内部全静默，绝不影响
        // dispatch 主路径；30s 去重压缩 Dashboard 轮询；config
        // `user_profile.ui_telemetry` 门控（存储即隐私闸）。
        #[cfg(feature = "forge")]
        nemesis_forge::userprofile::telemetry::record_wsapi_call(
            ctx.workspace.as_deref(),
            ctx.home.as_deref(),
            &msg.module,
            &msg.cmd,
            result.is_ok(),
        );

        let response = match result {
            Ok(data) => ProtocolMessage::response_ok(&msg.module, &msg.cmd, req_id, data),
            Err(e) => ProtocolMessage::response_err(&msg.module, &msg.cmd, req_id, &e),
        };

        if let Ok(bytes) = response.to_json()
            && let Err(e) = send_queue.send_bounded(bytes, WS_BROADCAST_TIMEOUT).await
        {
            tracing::warn!(
                req_id = %req_id,
                error = %e,
                "[WebSocket] Failed to send WS API response"
            );
        }
    }
}

impl Default for WsRouter {
    fn default() -> Self {
        Self::new()
    }
}

// Tests

#[cfg(all(test, feature = "workflow"))]
mod tests;

// (, quality-hardening goal 冲刺 web): dispatch
// send-failure arm (dead SendQueue → warn, no panic).
#[cfg(test)]
mod s10b_tests;
