//! (quality-hardening goal 冲刺, web): WsRouter::dispatch's
//! send-failure arm — a SendQueue whose receiver is dropped makes the response
//! send fail; dispatch must warn and return without panicking.
//! BUG-20261221-026 起兼覆盖 panic 臂：handler panic → 合成错误应答。

use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::protocol::ProtocolMessage;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext, WsRouter};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

struct EchoHandler;

#[async_trait::async_trait]
impl ModuleHandler for EchoHandler {
    fn module_name(&self) -> &str {
        "echo"
    }

    async fn handle_cmd(
        &self,
        _cmd: &str,
        data: Option<serde_json::Value>,
        _ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        Ok(data)
    }
}

fn make_ctx() -> RequestContext {
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: None,
        home: None,
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new(String::new())),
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
        #[cfg(feature = "workflow")]
        chat_secret_store: Arc::new(nemesis_workflow::chat_secrets::ChatSecretStore::in_memory()),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: Arc::new(()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    });
    RequestContext {
        session_id: "s10b".to_string(),
        chat_id: "chat".to_string(),
        workspace: None,
        home: None,
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

#[tokio::test]
async fn dispatch_with_dead_send_queue_warns_and_survives() {
    let mut router = WsRouter::new();
    router.register(Arc::new(EchoHandler));

    // Build a SendQueue whose receiving side is already dropped → the
    // response send fails into the warn arm.
    let (queue, hi_rx, _lo_rx, _done_tx) = crate::websocket_handler::SendQueue::test_channels(8);
    drop(hi_rx);

    let msg = ProtocolMessage::request("echo", "ping", "req-9", Some(serde_json::json!({"x":1})));

    // Must complete (not hang, not panic) despite the dead queue.
    let ctx = make_ctx();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        router.dispatch(&msg, &ctx, &queue),
    )
    .await
    .expect("dispatch returns promptly on send failure");
}

/// BUG-20261221-026 回归锁：handler panic 必须转合成错误应答而非静默吞掉
/// （旧形态 panic 后 reqId 永无应答=客户端假超时；同族纪律 tool_dispatch
/// 工具 future catch_unwind→合成错误的 WSAPI 分派面对齐）。
struct PanickyHandler;

#[async_trait::async_trait]
impl ModuleHandler for PanickyHandler {
    fn module_name(&self) -> &str {
        "panicky"
    }

    async fn handle_cmd(
        &self,
        _cmd: &str,
        _data: Option<serde_json::Value>,
        _ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        panic!("boom-r6459");
    }
}

#[tokio::test]
async fn dispatch_converts_handler_panic_into_synthetic_error_response() {
    let mut router = WsRouter::new();
    router.register(Arc::new(PanickyHandler));

    let (queue, mut hi_rx, _lo_rx, _done_tx) =
        crate::websocket_handler::SendQueue::test_channels(8);
    let msg = ProtocolMessage::request(
        "panicky",
        "explode",
        "req-panic-1",
        Some(serde_json::json!({})),
    );
    let ctx = make_ctx();

    // dispatch 本身必须完成（任务不死锁不外泄 panic）。
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        router.dispatch(&msg, &ctx, &queue),
    )
    .await
    .expect("dispatch must not hang on handler panic");

    // 响应帧必须是 response 错误帧（error 槽）且携带 reqId + 诚实 panic 注记。
    let bytes = tokio::time::timeout(std::time::Duration::from_secs(5), hi_rx.recv())
        .await
        .expect("response arrives")
        .expect("hi queue not closed");
    let text = String::from_utf8_lossy(&bytes);
    let frame: ProtocolMessage =
        serde_json::from_str(&text).expect("response is a valid protocol frame");
    assert_eq!(frame.msg_type, "response", "panic 必须有应答帧: {text}");
    assert!(
        frame.error.is_some(),
        "panic 合成应答必须走 error 槽: {text}"
    );
    assert_eq!(frame.req_id.as_deref(), Some("req-panic-1"));
    assert!(
        text.contains("handler panicked") && text.contains("panicky: explode"),
        "错误应答必须带诚实 panic 注记与 module: cmd 定位: {text}"
    );
    assert!(
        text.contains("boom-r6459"),
        "字符串 panic 载荷应如实透出: {text}"
    );
}
