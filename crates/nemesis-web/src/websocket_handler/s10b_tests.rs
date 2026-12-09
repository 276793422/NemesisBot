//! (quality-hardening goal 冲刺, web): websocket_handler arms
//! that `extra_tests.rs` (auth/legacy happy paths) does not reach, all via a
//! real axum server on an ephemeral 127.0.0.1 port + tokio-tungstenite client:
//!
//! - workflow-chat 首帧认证 arm（S26：凭据在 auth 帧体）：wrong pwd →
//!   auth_err、correct pwd → auth_ok + workflow-chat 会话
//! - request-type message with no WS router configured → `response_err`
//!   "ws router not configured" echoed on the socket (286-295)
//! - workflow_chat module message spawn block (304-320; unknown cmd → warn,
//!   loop stays responsive)
//! - legacy chat.send with `inbound_tx = None` → dropped-message warn (344-347)
//! - legacy chat.send with a CLOSED inbound channel → forward-failure warn
//!   (331-335)
//! - protocol-level Ping frame → text pong (366-370)
//! - abrupt client drop → stream-ended arm + session cleanup (392-397)
//! - direct: chat.send / history_request `session_id` metadata arms
//! - plugin-ui scoped session gates（P0.6）：作用域凭据 auth_ok + legacy
//!   message 帧主循环闸（permission_denied）+ request 形态直通 router 层
//!
//! Not covered here (structural): SendQueue sink feed/flush failure arms
//! (68-79; need a sink that fails I/O deterministically) and the stream read
//! error arm (384-390; a compliant client cannot force a read error).

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use axum::Router;
use axum::routing::get;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as WsMessage;

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

fn make_state(
    inbound_tx: Option<mpsc::UnboundedSender<IncomingMessage>>,
    engine: Option<Arc<nemesis_workflow::engine::WorkflowEngine>>,
) -> Arc<AppState> {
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
        inbound_tx,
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
        workflow_engine: engine,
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

/// 注册一个可聊天测试工作流（单个 0 秒 delay 节点），返回其规范 chat index。
/// workflow-chat 升级闸要求 index 能解析到已注册工作流（加固）。
fn register_chat_wf(engine: &nemesis_workflow::engine::WorkflowEngine, name: &str) -> String {
    use std::collections::HashMap;
    let mut cfg = HashMap::new();
    cfg.insert("seconds".to_string(), serde_json::json!(0));
    let wf = nemesis_workflow::types::Workflow {
        name: name.to_string(),
        description: String::new(),
        version: "1.0.0".to_string(),
        triggers: vec![],
        nodes: vec![nemesis_workflow::types::NodeDef {
            id: "n1".to_string(),
            node_type: "delay".to_string(),
            config: cfg,
            depends_on: vec![],
            retry_count: 0,
            timeout: None,
            is_terminal: false,
        }],
        edges: vec![],
        variables: HashMap::new(),
        metadata: HashMap::new(),
    };
    engine.register_workflow(wf).expect("register workflow");
    nemesis_workflow::engine::WorkflowEngine::chat_index(name)
}

async fn start_server(state: Arc<AppState>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/ws", get(handle_websocket_upgrade))
        .with_state(state);
    tokio::spawn(async move {
        // BUG-20261206-086：与生产 server.rs 同形挂载（ConnectInfo 扩展在位）——
        // 裸 Router 形态下夹具与生产静默分叉，handler 一旦提取 ConnectInfo
        //（限流/审计）测试必 500。
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    addr
}

/// 裸连接 /ws（无认证——workflow-chat 首帧认证语义测试用）。
async fn connect_raw(addr: &std::net::SocketAddr) -> WsStream {
    let url = format!("ws://{}/ws", addr);
    tokio_tungstenite::connect_async(url)
        .await
        .expect("connect")
        .0
}

/// 发一条 auth 帧并等回执（返回服务端第一帧文本）。
async fn send_auth_and_read(ws: &mut WsStream, frame: String) -> String {
    ws.send(WsMessage::Text(frame.into())).await.unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("auth reply within 3s")
        .expect("stream open")
        .expect("ws ok");
    match reply {
        WsMessage::Text(t) => t.to_string(),
        other => panic!("expected text auth reply, got {other:?}"),
    }
}

/// S26 首帧认证客户端 helper：连接 → 发引导态 auth 帧（服务端空 token
/// 任意放行）→ 等 auth_ok → 返回流。auth_ok 不到手即 panic。
async fn connect_url(addr: &std::net::SocketAddr) -> WsStream {
    let mut ws = connect_raw(addr).await;
    let reply = send_auth_and_read(&mut ws, r#"{"type":"auth"}"#.to_string()).await;
    assert_eq!(
        reply,
        nemesis_utils::ws_first_auth::AUTH_OK_TEXT,
        "bootstrap auth must succeed; got: {reply}"
    );
    ws
}

/// Read the next TEXT message, skipping protocol-level Pong/Ping frames.
async fn next_text(ws: &mut WsStream) -> String {
    let deadline = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws.next().await.expect("stream open").expect("ws ok") {
                WsMessage::Text(t) => return t.to_string(),
                WsMessage::Pong(_) | WsMessage::Ping(_) => continue,
                other => panic!("expected text, got {:?}", other),
            }
        }
    });
    deadline.await.expect("timeout waiting for text message")
}

/// Send a heartbeat JSON ping and expect the pong reply — proves the read
/// loop is still alive after an arm that only warns.
async fn assert_loop_alive(ws: &mut WsStream) {
    ws.send(WsMessage::Text(
        r#"{"type":"system","module":"heartbeat","cmd":"ping","data":null}"#.into(),
    ))
    .await
    .unwrap();
    let pong = next_text(ws).await;
    let v: serde_json::Value = serde_json::from_str(&pong).unwrap();
    assert_eq!(v["cmd"], "pong", "loop must still respond, got: {}", pong);
}

// workflow-chat password auth（S26 首帧认证：凭据在 auth 帧体）

#[tokio::test]
async fn workflow_chat_wrong_password_yields_auth_err() {
    // auth 态机要求 index 能解析到已注册工作流（engine 缺失/未知 index 都在
    // 密码检查之前就被拒），所以这里必须先注册一个真工作流拿规范 index。
    let engine = Arc::new(nemesis_workflow::engine::WorkflowEngine::new());
    let index = register_chat_wf(&engine, "PwdWf");
    let state = make_state(None, Some(engine));
    state
        .chat_secret_store
        .set_password(&index, "s3cret")
        .expect("set password");
    let addr = start_server(state).await;

    // 升级照常放行（HTTP 层无凭据闸）；错误 pwd 的 auth 帧 → auth_err。
    let mut ws = connect_raw(&addr).await;
    let reply = send_auth_and_read(
        &mut ws,
        format!(r#"{{"type":"auth","workflow_chat":"{index}","pwd":"wrong"}}"#),
    )
    .await;
    assert_eq!(
        reply,
        nemesis_utils::ws_first_auth::AUTH_ERR_TEXT,
        "wrong workflow-chat pwd must auth_err, got: {reply}"
    );
}

#[tokio::test]
async fn workflow_chat_correct_password_authenticates_session() {
    // 同上：先注册真工作流拿规范 index，auth 裁决才能通过解析进入密码检查。
    let engine = Arc::new(nemesis_workflow::engine::WorkflowEngine::new());
    let index = register_chat_wf(&engine, "PwdOkWf");
    let state = make_state(None, Some(engine));
    state
        .chat_secret_store
        .set_password(&index, "s3cret")
        .expect("set password");
    let addr = start_server(state).await;

    let mut ws = connect_raw(&addr).await;
    let reply = send_auth_and_read(
        &mut ws,
        format!(r#"{{"type":"auth","workflow_chat":"{index}","pwd":"s3cret"}}"#),
    )
    .await;
    assert_eq!(
        reply,
        nemesis_utils::ws_first_auth::AUTH_OK_TEXT,
        "correct pwd must auth_ok, got: {reply}"
    );
    // 认证后的会话是 workflow-chat 会话。Probe the
    // loop with a workflow_chat-module frame (heartbeat and every other
    // module is capability-denied for this auth method) — the bound session
    // resolves history_request against its own workflow without an index.
    ws.send(WsMessage::Text(
        r#"{"type":"message","module":"workflow_chat","cmd":"history_request","data":{"request_id":"up1"}}"#.into(),
    ))
    .await
    .unwrap();
    let resp = next_text(&mut ws).await;
    let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
    assert_eq!(
        v["cmd"], "history_response",
        "workflow-chat loop must respond on its own module, got: {resp}"
    );
    assert_eq!(v["data"]["request_id"], "up1");
    ws.send(WsMessage::Close(None)).await.unwrap();
}

// request dispatch with no router + workflow_chat module spawn

#[tokio::test]
async fn request_without_router_gets_error_response() {
    let state = make_state(None, None); // ws_router = None
    let addr = start_server(state).await;
    let mut ws = connect_url(&addr).await;

    ws.send(WsMessage::Text(
        r#"{"type":"request","module":"chat","cmd":"list","id":"r1","data":{}}"#.into(),
    ))
    .await
    .unwrap();

    let resp = next_text(&mut ws).await;
    let v: serde_json::Value = serde_json::from_str(&resp).unwrap();
    assert_eq!(v["type"], "response", "got: {}", resp);
    assert!(
        resp.contains("ws router not configured"),
        "expected router-missing error, got: {}",
        resp
    );
    // Loop survives the error arm.
    assert_loop_alive(&mut ws).await;
}

#[tokio::test]
async fn workflow_chat_module_message_is_spawned_and_loop_survives() {
    let state = make_state(None, None); // workflow_engine = None
    let addr = start_server(state).await;
    let mut ws = connect_url(&addr).await;

    // Unknown cmd → the spawned handler returns Err → warn; no reply is sent.
    ws.send(WsMessage::Text(
        r#"{"type":"message","module":"workflow_chat","cmd":"bogus","data":{}}"#.into(),
    ))
    .await
    .unwrap();
    // Give the spawned task a beat to run, then prove the loop is responsive.
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_loop_alive(&mut ws).await;
}

// legacy path inbound-channel arms

#[tokio::test]
async fn chat_send_with_no_inbound_channel_is_dropped_with_warning() {
    let state = make_state(None, None); // inbound_tx = None
    let addr = start_server(state).await;
    let mut ws = connect_url(&addr).await;

    ws.send(WsMessage::Text(
        r#"{"type":"message","module":"chat","cmd":"send","data":{"content":"dropped","session_id":"s10b-drop"}}"#.into(),
    ))
    .await
    .unwrap();
    // No response is expected; the loop must stay alive.
    assert_loop_alive(&mut ws).await;
}

#[tokio::test]
async fn chat_send_with_closed_inbound_channel_warns_and_survives() {
    let (tx, rx) = mpsc::unbounded_channel::<IncomingMessage>();
    drop(rx); // channel closed → tx.send fails
    let state = make_state(Some(tx), None);
    let addr = start_server(state).await;
    let mut ws = connect_url(&addr).await;

    ws.send(WsMessage::Text(
        r#"{"type":"message","module":"chat","cmd":"send","data":{"content":"to closed bus","session_id":"s10b-bus"}}"#
            .into(),
    ))
    .await
    .unwrap();
    assert_loop_alive(&mut ws).await;
}

// protocol frame arms

#[tokio::test]
async fn protocol_ping_frame_receives_text_pong() {
    let state = make_state(None, None);
    let addr = start_server(state).await;
    let mut ws = connect_url(&addr).await;

    ws.send(WsMessage::Ping(vec![1, 2, 3].into()))
        .await
        .unwrap();
    let pong = next_text(&mut ws).await;
    let v: serde_json::Value = serde_json::from_str(&pong).unwrap();
    assert_eq!(v["module"], "heartbeat", "got: {}", pong);
    assert_eq!(v["cmd"], "pong", "got: {}", pong);
}

#[tokio::test]
async fn abrupt_client_drop_ends_stream_and_cleans_up_session() {
    let state = make_state(None, None);
    let addr = start_server(state.clone()).await;
    let mut ws = connect_url(&addr).await;

    // Connection is up → session count is 1.
    assert_eq!(
        state
            .session_count
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );

    // Abrupt drop (no close frame) → server read returns None → stream-ended
    // arm → cleanup decrements the count.
    ws.send(WsMessage::Text(
        r#"{"type":"system","module":"heartbeat","cmd":"ping","data":null}"#.into(),
    ))
    .await
    .unwrap(); // ensure the server is fully inside the read loop
    drop(ws);

    let deadline = Instant::now() + Duration::from_secs(5);
    while state
        .session_count
        .load(std::sync::atomic::Ordering::SeqCst)
        != 0
    {
        assert!(
            Instant::now() < deadline,
            "session count never returned to 0"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

// plugin-ui scoped session gates（P0.6 通用服务面：作用域凭据 fail-closed）

/// 作用域凭据 auth（websocket_handler registry-first 臂）→ auth_ok +
/// PluginUi 会话；legacy chat.send 帧被主循环闸（permission_denied 错误帧，
/// 不进主 agent 总线）；request 形态不受此闸（无 router 态落结构性错误，
/// 路由层按认证方法的命令面过滤归 ws_router PluginUi 臂 / plugins_ui 测试）。
#[tokio::test]
async fn plugin_ui_scoped_session_denies_legacy_message_frame() {
    let state = make_state(None, None);
    let addr = start_server(state).await;
    let mut ws = connect_raw(&addr).await;

    let cred = crate::plugins_ui::issue_credential("plugin-a");
    let reply = send_auth_and_read(&mut ws, format!(r#"{{"type":"auth","token":"{cred}"}}"#)).await;
    assert_eq!(
        reply,
        nemesis_utils::ws_first_auth::AUTH_OK_TEXT,
        "scoped credential must auth_ok, got: {reply}"
    );

    // legacy chat.send → 闸：permission_denied 错误帧（绝不落总线）
    ws.send(WsMessage::Text(
        r#"{"type":"message","module":"chat","cmd":"send","data":{"content":"escape"}}"#.into(),
    ))
    .await
    .unwrap();
    let resp = next_text(&mut ws).await;
    assert!(
        resp.contains("permission_denied"),
        "plugin-ui scoped session must be denied legacy message frames, got: {resp}"
    );

    // request 形态不受主循环闸（此处无 router → 结构性错误而非
    // permission_denied——两种拒绝来自不同层，语义要分清）
    ws.send(WsMessage::Text(
        r#"{"type":"request","module":"plugins.ui","cmd":"whoami","id":"w1","data":null}"#.into(),
    ))
    .await
    .unwrap();
    let resp = next_text(&mut ws).await;
    assert!(
        resp.contains("ws router not configured"),
        "request frames must reach the router path untouched, got: {resp}"
    );
    // 凭据留在进程级注册表（uuid 键空间无跨测试碰撞面；无删除 API，
    // 12h TTL 惰性清扫）——测试卫生可接受。
}

// direct metadata arms (session_id passthrough)

#[test]
fn chat_send_and_history_request_pass_session_id_metadata() {
    let incoming = handle_text_message(
        "sess-1",
        "user-1",
        "chat-1",
        br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hi","session_id":"sess-x"}}"#,
    )
    .expect("chat.send parses")
    .expect("Some for chat.send");
    assert_eq!(incoming.metadata.get("session_id").unwrap(), "sess-x");
    assert_eq!(incoming.content, "hi");

    let hist = handle_text_message(
        "sess-1",
        "user-1",
        "chat-1",
        br#"{"type":"message","module":"chat","cmd":"history_request","data":{"request_id":"r9","session_id":"sess-y","limit":5,"before_index":2}}"#,
    )
    .expect("history_request parses")
    .expect("Some for history_request");
    assert_eq!(hist.metadata.get("request_type").unwrap(), "history");
    assert_eq!(hist.metadata.get("session_id").unwrap(), "sess-y");
}
