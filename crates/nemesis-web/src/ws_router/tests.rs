use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

/// A simple test handler for the "test" module.
struct TestHandler {
    module: String,
}

impl TestHandler {
    fn new(module: &str) -> Self {
        Self {
            module: module.to_string(),
        }
    }
}

#[async_trait::async_trait]
impl ModuleHandler for TestHandler {
    fn module_name(&self) -> &str {
        &self.module
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        _data: Option<serde_json::Value>,
        _ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        match cmd {
            "ping" => Ok(Some(serde_json::json!({"pong": true}))),
            "fail" => Err("intentional failure".to_string()),
            "noop" => Ok(None),
            _ => Err(format!("unknown cmd: {}", cmd)),
        }
    }
}

fn make_test_state() -> Arc<AppState> {
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: None,
        home: None,
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: None,
        memory_manager: None,
        forge: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster: None,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    })
}

#[test]
fn test_router_new() {
    let router = WsRouter::new();
    assert!(router.handlers.is_empty());
}

#[test]
fn test_router_register() {
    let mut router = WsRouter::new();
    router.register(Arc::new(TestHandler::new("test")));
    assert!(router.handlers.contains_key("test"));
}

#[test]
fn test_router_default() {
    let router = WsRouter::default();
    assert!(router.handlers.is_empty());
}

#[tokio::test]
async fn test_dispatch_unknown_module() {
    let router = WsRouter::new();
    let state = make_test_state();
    let ctx = RequestContext {
        session_id: "s1".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: None,
        home: None,
        state,
        auth_method: crate::session::AuthMethod::default(),
    };

    let (send_queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);

    let msg = ProtocolMessage::request("nonexistent", "cmd", "req-1", None);
    router.dispatch(&msg, &ctx, &send_queue).await;

    let response_bytes = rx.recv().await.unwrap();
    let resp: serde_json::Value = serde_json::from_slice(&response_bytes).unwrap();
    assert_eq!(resp["type"], "response");
    assert_eq!(resp["reqId"], "req-1");
    assert!(resp["error"].as_str().unwrap().contains("unknown module"));
}

#[tokio::test]
async fn test_dispatch_success() {
    let mut router = WsRouter::new();
    router.register(Arc::new(TestHandler::new("test")));
    let state = make_test_state();
    let ctx = RequestContext {
        session_id: "s1".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: None,
        home: None,
        state,
        auth_method: crate::session::AuthMethod::default(),
    };

    let (send_queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);

    let msg = ProtocolMessage::request("test", "ping", "req-2", None);
    router.dispatch(&msg, &ctx, &send_queue).await;

    let response_bytes = rx.recv().await.unwrap();
    let resp: serde_json::Value = serde_json::from_slice(&response_bytes).unwrap();
    assert_eq!(resp["type"], "response");
    assert_eq!(resp["reqId"], "req-2");
    assert!(resp["error"].is_null());
    assert_eq!(resp["data"]["pong"], true);
}

#[tokio::test]
async fn test_dispatch_handler_error() {
    let mut router = WsRouter::new();
    router.register(Arc::new(TestHandler::new("test")));
    let state = make_test_state();
    let ctx = RequestContext {
        session_id: "s1".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: None,
        home: None,
        state,
        auth_method: crate::session::AuthMethod::default(),
    };

    let (send_queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);

    let msg = ProtocolMessage::request("test", "fail", "req-3", None);
    router.dispatch(&msg, &ctx, &send_queue).await;

    let response_bytes = rx.recv().await.unwrap();
    let resp: serde_json::Value = serde_json::from_slice(&response_bytes).unwrap();
    assert_eq!(resp["type"], "response");
    assert_eq!(resp["reqId"], "req-3");
    assert_eq!(resp["error"], "intentional failure");
}

#[tokio::test]
async fn test_dispatch_no_data_response() {
    let mut router = WsRouter::new();
    router.register(Arc::new(TestHandler::new("test")));
    let state = make_test_state();
    let ctx = RequestContext {
        session_id: "s1".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: None,
        home: None,
        state,
        auth_method: crate::session::AuthMethod::default(),
    };

    let (send_queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);

    let msg = ProtocolMessage::request("test", "noop", "req-4", None);
    router.dispatch(&msg, &ctx, &send_queue).await;

    let response_bytes = rx.recv().await.unwrap();
    let resp: serde_json::Value = serde_json::from_slice(&response_bytes).unwrap();
    assert_eq!(resp["type"], "response");
    assert!(resp["data"].is_null());
}

#[tokio::test]
async fn test_dispatch_req_id_roundtrip() {
    let mut router = WsRouter::new();
    router.register(Arc::new(TestHandler::new("mymod")));
    let state = make_test_state();
    let ctx = RequestContext {
        session_id: "s1".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: None,
        home: None,
        state,
        auth_method: crate::session::AuthMethod::default(),
    };

    let (send_queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);

    let custom_id = "uuid-abc-123-def";
    let msg = ProtocolMessage::request("mymod", "ping", custom_id, None);
    router.dispatch(&msg, &ctx, &send_queue).await;

    let response_bytes = rx.recv().await.unwrap();
    let resp: serde_json::Value = serde_json::from_slice(&response_bytes).unwrap();
    assert_eq!(resp["reqId"], custom_id);
}

// hardening: workflow_chat sessions are bound to the
// chat surface only. Even though dispatch no longer trusts the auth check
// happening elsewhere, the router itself must refuse every module access —
// here the handler IS registered and reachable, and must still be denied.
#[tokio::test]
async fn test_dispatch_denies_workflow_chat_auth_method() {
    let mut router = WsRouter::new();
    router.register(Arc::new(TestHandler::new("test")));
    let state = make_test_state();
    let ctx = RequestContext {
        session_id: "s1".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: None,
        home: None,
        state,
        auth_method: crate::session::AuthMethod::WorkflowChat {
            workflow: "myflow".to_string(),
        },
    };

    let (send_queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);

    let msg = ProtocolMessage::request("test", "ping", "req-wc-1", None);
    router.dispatch(&msg, &ctx, &send_queue).await;

    let response_bytes = rx.recv().await.unwrap();
    let resp: serde_json::Value = serde_json::from_slice(&response_bytes).unwrap();
    assert_eq!(resp["reqId"], "req-wc-1");
    let err = resp["error"].as_str().unwrap();
    assert!(
        err.starts_with("permission_denied"),
        "expected permission_denied, got: {}",
        err
    );
    // The handler must never have run — no data leaked through.
    assert!(resp["data"].is_null());
}

// P0.6: plugin-ui scoped sessions are capability-bound to their own plugin
// module + `plugins.ui`. Out-of-scope dashboard modules are denied wholesale
// even though the handler IS registered (fail-closed，不是「没注册才拒」);
// own-plugin and `plugins.ui` modules pass through to the dispatch path.
#[tokio::test]
async fn test_dispatch_plugin_ui_scope_allowlist() {
    let mut router = WsRouter::new();
    // 绑定插件自己的模块：放行应真的到达 handler。
    router.register(Arc::new(TestHandler::new("plugin-a")));
    // 界外 dashboard 模块也在册——被拒是因为闸，不是因为没注册。
    router.register(Arc::new(TestHandler::new("dashboard-ish")));
    let state = make_test_state();
    let ctx = RequestContext {
        session_id: "s1".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: None,
        home: None,
        state,
        auth_method: crate::session::AuthMethod::PluginUi {
            plugin: "plugin-a".to_string(),
        },
    };

    // ① 界外模块：handler 在册仍拒（permission_denied，data 恒 null）。
    let (send_queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    let msg = ProtocolMessage::request("dashboard-ish", "ping", "req-pui-1", None);
    router.dispatch(&msg, &ctx, &send_queue).await;
    let resp: serde_json::Value = serde_json::from_slice(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(resp["reqId"], "req-pui-1");
    let err = resp["error"].as_str().unwrap();
    assert!(
        err.starts_with("permission_denied"),
        "out-of-scope module must be denied, got: {err}"
    );
    assert!(resp["data"].is_null(), "denied frame must not leak data");

    // ② 本插件模块：过闸 + 到 handler（pong 回来）。
    let (send_queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    let msg = ProtocolMessage::request("plugin-a", "ping", "req-pui-2", None);
    router.dispatch(&msg, &ctx, &send_queue).await;
    let resp: serde_json::Value = serde_json::from_slice(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(resp["reqId"], "req-pui-2");
    assert!(
        resp["error"].is_null(),
        "own-plugin module must pass the gate, got: {}",
        resp["error"]
    );
    assert_eq!(resp["data"]["pong"], true);

    // ③ `plugins.ui` 模块：过闸（未注册 handler → unknown module 结构性
    //    错误而非 permission_denied——闸放行了，缺 handler 是另一层的事）。
    let (send_queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    let msg = ProtocolMessage::request("plugins.ui", "whoami", "req-pui-3", None);
    router.dispatch(&msg, &ctx, &send_queue).await;
    let resp: serde_json::Value = serde_json::from_slice(&rx.recv().await.unwrap()).unwrap();
    assert_eq!(resp["reqId"], "req-pui-3");
    let err = resp["error"].as_str().unwrap();
    assert!(
        err.contains("unknown module"),
        "plugins.ui must pass the scope gate, got: {err}"
    );
    assert!(
        !err.contains("permission_denied"),
        "scope gate must not fire for plugins.ui, got: {err}"
    );
}
