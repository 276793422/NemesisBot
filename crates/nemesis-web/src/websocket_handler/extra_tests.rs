//! Extra coverage tests for websocket_handler.rs focusing on:
//! - `handle_websocket_upgrade` auth flow (lines 131-148)
//! - `handle_websocket` connection lifecycle (lines 163-334)
//! - `SendQueue::new` with real WebSocket sink (lines 57-79)
//! - Various message dispatch paths through the full pipeline
//!
//! These tests spin up a real axum server bound to ephemeral ports and use
//! `tokio_tungstenite` as the client to exercise the full protocol stack.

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

// Test infrastructure: build an AppState for testing

fn make_state(
    auth_token: &str,
    inbound_tx: Option<mpsc::UnboundedSender<IncomingMessage>>,
    ws_router: Option<Arc<crate::ws_router::WsRouter>>,
) -> Arc<AppState> {
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: auth_token.to_string(),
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
        ws_router,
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

async fn bind_ephemeral() -> (std::net::SocketAddr, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    (addr, listener)
}

async fn start_test_server(
    listener: TcpListener,
    state: Arc<AppState>,
) -> tokio::task::JoinHandle<()> {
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
    })
}

/// S26 首帧认证客户端 helper：连接 → 发 auth 帧 → 等 auth_ok → 返回流。
/// `token: None` = 引导态无 token auth 帧（服务端空 token 任意放行）。
/// auth_ok 不到手即 panic——走本 helper 的测试路径必须先通过认证。
async fn ws_connect(
    addr: &std::net::SocketAddr,
    token: Option<&str>,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let url = format!("ws://{}/ws", addr);
    let mut ws = tokio_tungstenite::connect_async(url)
        .await
        .expect("ws connect should succeed")
        .0;
    let auth = match token {
        Some(t) => format!(r#"{{"type":"auth","token":"{t}"}}"#),
        None => r#"{"type":"auth"}"#.to_string(),
    };
    ws.send(WsMessage::Text(auth.into()))
        .await
        .expect("send auth frame");
    let first = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("auth reply within 3s")
        .expect("stream open")
        .expect("no ws error");
    match first {
        WsMessage::Text(t) => {
            assert_eq!(
                t.as_str(),
                nemesis_utils::ws_first_auth::AUTH_OK_TEXT,
                "auth must succeed; got: {t}"
            );
        }
        other => panic!("expected auth_ok text frame, got: {other:?}"),
    }
    ws
}

// handle_websocket_upgrade HTTP 层测试（S26：凭据闸下沉连接内首帧认证）

/// 裸连接 /ws（无认证——首帧认证语义测试用）。
async fn ws_connect_raw(
    addr: &std::net::SocketAddr,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    let url = format!("ws://{}/ws", addr);
    tokio_tungstenite::connect_async(url)
        .await
        .expect("ws connect should succeed")
        .0
}

#[tokio::test]
async fn test_upgrade_accepts_handshake_without_credentials() {
    // S26：升级层不再验凭据——无 token 的裸握手也 101（凭据裁决在
    // 连接内首帧认证态机，认证失败/超时才断开）。
    let state = make_state("secret-token", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = [0u8; 1024];
    let mut stream = stream;
    let req = b"GET /ws HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";
    stream.write_all(req).await.unwrap();
    let n = stream.read(&mut buf).await.unwrap();
    let resp = String::from_utf8_lossy(&buf[..n]);
    assert!(
        resp.starts_with("HTTP/1.1 101"),
        "handshake without credentials must be accepted (auth moved in-band), got: {}",
        resp.lines().next().unwrap_or("")
    );
}

#[tokio::test]
async fn test_upgrade_query_token_ignored_at_http_layer() {
    // S26 回归锁：URL 里的 token（无论对错）HTTP 层零语义——握手照样
    // 101，凭据只在 auth 帧体（不再有「错 query token → 401」臂）。
    let state = make_state("secret-token", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = [0u8; 1024];
    let mut stream = stream;
    let req = b"GET /ws?token=wrong-token HTTP/1.1\r\nHost: localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n";
    stream.write_all(req).await.unwrap();
    let n = stream.read(&mut buf).await.unwrap();
    let resp = String::from_utf8_lossy(&buf[..n]);
    assert!(
        resp.starts_with("HTTP/1.1 101"),
        "query token must be ignored at HTTP layer (101), got: {}",
        resp.lines().next().unwrap_or("")
    );
}

#[tokio::test]
async fn test_first_frame_auth_wrong_then_correct_token() {
    // S26 凭据语义主测试：错误 token auth 帧 → auth_err；改发正确
    // token → auth_ok；此后连接进入业务会话（心跳 ping → pong）。
    let state = make_state("secret-token", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect_raw(&addr).await;

    // 错误 token → auth_err。
    ws.send(WsMessage::Text(
        r#"{"type":"auth","token":"wrong"}"#.to_string().into(),
    ))
    .await
    .unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("auth_err within 3s")
        .expect("stream open")
        .expect("no ws error");
    match reply {
        WsMessage::Text(t) => assert_eq!(
            t.as_str(),
            nemesis_utils::ws_first_auth::AUTH_ERR_TEXT,
            "wrong token must yield auth_err; got: {t}"
        ),
        other => panic!("expected auth_err text frame, got: {other:?}"),
    }

    // 正确 token → auth_ok。
    ws.send(WsMessage::Text(
        r#"{"type":"auth","token":"secret-token"}"#.to_string().into(),
    ))
    .await
    .unwrap();
    let reply = tokio::time::timeout(Duration::from_secs(3), ws.next())
        .await
        .expect("auth_ok within 3s")
        .expect("stream open")
        .expect("no ws error");
    match reply {
        WsMessage::Text(t) => assert_eq!(
            t.as_str(),
            nemesis_utils::ws_first_auth::AUTH_OK_TEXT,
            "correct token must yield auth_ok; got: {t}"
        ),
        other => panic!("expected auth_ok text frame, got: {other:?}"),
    }

    // 业务会话可用（心跳 ping → pong）。
    let raw = r#"{"type":"system","module":"heartbeat","cmd":"ping","data":null}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();
    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timeout")
        .expect("closed")
        .expect("err");
    if let WsMessage::Text(t) = msg {
        let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert_eq!(parsed["cmd"], "pong");
    }
}

#[tokio::test]
async fn test_upgrade_no_auth_required_allows_connection() {
    // auth_token = "" disables auth — any connection should be allowed
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    // Connect without token — should succeed
    let _ws = ws_connect(&addr, None).await;
}

// handle_websocket full lifecycle tests

#[tokio::test]
async fn test_websocket_chat_send_message_round_trip() {
    let (tx, mut rx) = mpsc::unbounded_channel::<IncomingMessage>();
    let state = make_state("", Some(tx), None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw = r#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hello world","session_id":"rt-1"}}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    // Verify the message reached the inbound_tx channel
    let incoming = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timeout waiting for inbound message")
        .expect("inbound channel closed");
    assert_eq!(incoming.content, "hello world");
    assert!(!incoming.session_id.is_empty());
}

#[tokio::test]
async fn test_websocket_heartbeat_ping_receives_pong() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw = r#"{"type":"system","module":"heartbeat","cmd":"ping","data":null}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    // Server should respond with a pong message
    // 协议级 Ping（021 首 tick 立即）可先于 pong 到达——跳过非 Text 帧。
    let msg = loop {
        let m = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("timeout waiting for pong")
            .expect("stream closed")
            .expect("ws error");
        if let WsMessage::Text(t) = m {
            break t;
        }
    };

    let parsed: serde_json::Value = serde_json::from_str(&msg).unwrap();
    assert_eq!(parsed["type"], "system");
    assert_eq!(parsed["module"], "heartbeat");
    assert_eq!(parsed["cmd"], "pong");
}

#[tokio::test]
async fn test_websocket_invalid_json_sends_error_message() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    ws.send(WsMessage::Text("not valid json".into()))
        .await
        .unwrap();

    // BUG-20261120-021 tick 臂经 tokio interval 首 tick 立即触发——连接
    // 建立后服务器主动发协议级 Ping，可与错误响应竞速先到。跳过非 Text
    // 帧，只认 Text 错误帧（此前裸收首帧在全量负载下被 Ping 抢跑 panic）。
    let msg = loop {
        let m = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("timeout")
            .expect("closed")
            .expect("ws err");
        if let WsMessage::Text(t) = m {
            break t;
        }
    };

    let parsed: serde_json::Value = serde_json::from_str(&msg).unwrap();
    assert_eq!(parsed["type"], "system");
    assert_eq!(parsed["module"], "error");
    assert_eq!(parsed["cmd"], "notify");
    assert!(
        parsed["data"]["content"]
            .as_str()
            .unwrap()
            .contains("invalid")
    );
}

#[tokio::test]
async fn test_websocket_unknown_protocol_type_sends_error() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw = r#"{"type":"unknown_type","module":"test","cmd":"test"}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    // 同上：跳过协议级 Ping（首 tick 立即），只认 Text 错误帧。
    let msg = loop {
        let m = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("timeout")
            .expect("closed")
            .expect("err");
        if let WsMessage::Text(t) = m {
            break t;
        }
    };
    let parsed: serde_json::Value = serde_json::from_str(&msg).unwrap();
    assert!(
        parsed["data"]["content"]
            .as_str()
            .unwrap()
            .contains("unknown")
    );
}

#[tokio::test]
async fn test_websocket_close_frame_terminates_connection() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;
    ws.send(WsMessage::Close(None)).await.unwrap();

    // Next message should be a Close response or stream end
    let _ = tokio::time::timeout(Duration::from_secs(1), ws.next()).await;
}

#[tokio::test]
async fn test_websocket_binary_message_ignored() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    // Send binary — should be ignored (no response)
    ws.send(WsMessage::Binary(vec![1, 2, 3].into()))
        .await
        .unwrap();

    // Send a follow-up text message — should work normally
    let raw = r#"{"type":"system","module":"heartbeat","cmd":"ping","data":null}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timeout")
        .expect("closed")
        .expect("err");
    if let WsMessage::Text(t) = msg {
        let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert_eq!(parsed["cmd"], "pong");
    }
}

#[tokio::test]
async fn test_websocket_history_request_forwarded_to_bus() {
    let (tx, mut rx) = mpsc::unbounded_channel::<IncomingMessage>();
    let state = make_state("", Some(tx), None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw = r#"{"type":"message","module":"chat","cmd":"history_request","data":{"request_id":"r-1","limit":5}}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    let incoming = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("timeout")
        .expect("closed");
    assert_eq!(
        incoming.metadata.get("request_type"),
        Some(&"history".to_string())
    );
}

#[tokio::test]
async fn test_websocket_error_notify_triggers_pong_response() {
    // error.notify returns Ok(None) at the dispatch layer, which causes the
    // handle_websocket outer loop to send a pong response (same as heartbeat ping).
    // This test verifies the actual behavior.
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw = r#"{"type":"system","module":"error","cmd":"notify","data":{"content":"client-side issue"}}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    // Server responds with a pong (because Ok(None) maps to pong in the outer loop)
    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timeout")
        .expect("closed")
        .expect("err");
    if let WsMessage::Text(t) = msg {
        let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert_eq!(parsed["module"], "heartbeat");
        assert_eq!(parsed["cmd"], "pong");
    }
}

#[tokio::test]
async fn test_websocket_session_count_increments_and_decrements() {
    let state = make_state("", None, None);
    let initial_count = state
        .session_count
        .load(std::sync::atomic::Ordering::SeqCst);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state.clone()).await;

    {
        let mut ws = ws_connect(&addr, None).await;
        // Give the server time to increment
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mid_count = state
            .session_count
            .load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(mid_count, initial_count + 1);

        // Disconnect
        let _ = ws.close(None).await;
    }

    // Wait for cleanup
    tokio::time::sleep(Duration::from_millis(200)).await;
    let final_count = state
        .session_count
        .load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(final_count, initial_count);
}

#[tokio::test]
async fn test_websocket_chat_send_empty_content_sends_error() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw = r#"{"type":"message","module":"chat","cmd":"send","data":{"content":""}}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timeout")
        .expect("closed")
        .expect("err");
    if let WsMessage::Text(t) = msg {
        let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert_eq!(parsed["module"], "error");
        assert!(
            parsed["data"]["content"]
                .as_str()
                .unwrap()
                .contains("empty")
        );
    }
}

#[tokio::test]
async fn test_websocket_unknown_chat_cmd_sends_error() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw = r#"{"type":"message","module":"chat","cmd":"nonexistent","data":{}}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timeout")
        .expect("closed")
        .expect("err");
    if let WsMessage::Text(t) = msg {
        let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert!(
            parsed["data"]["content"]
                .as_str()
                .unwrap()
                .contains("unknown")
        );
    }
}

#[tokio::test]
async fn test_websocket_unknown_message_module_sends_error() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw = r#"{"type":"message","module":"email","cmd":"send","data":{"content":"hi"}}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timeout")
        .expect("closed")
        .expect("err");
    if let WsMessage::Text(t) = msg {
        let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert!(
            parsed["data"]["content"]
                .as_str()
                .unwrap()
                .contains("unknown message module")
        );
    }
}

#[tokio::test]
async fn test_websocket_unknown_system_module_sends_error() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw = r#"{"type":"system","module":"unknown_mod","cmd":"test"}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timeout")
        .expect("closed")
        .expect("err");
    if let WsMessage::Text(t) = msg {
        let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert!(
            parsed["data"]["content"]
                .as_str()
                .unwrap()
                .contains("unknown system module")
        );
    }
}

#[tokio::test]
async fn test_websocket_chat_send_missing_content_sends_error() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw = r#"{"type":"message","module":"chat","cmd":"send","data":{}}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timeout")
        .expect("closed")
        .expect("err");
    if let WsMessage::Text(t) = msg {
        let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert_eq!(parsed["module"], "error");
    }
}

// SendQueue tests with real WebSocket sink (covers lines 57-79)

#[tokio::test]
async fn test_send_queue_integrates_with_websocket() {
    // SendQueue::new is exercised by handle_websocket itself. Here we verify
    // that an end-to-end connection can send multiple queued messages back
    // to the client in order.
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    // Send two pings — server's SendQueue will write two pongs back to back
    let raw = r#"{"type":"system","module":"heartbeat","cmd":"ping","data":null}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    for _ in 0..2 {
        // 读循环 tick 臂（BUG-20261120-021 ping 信号线）经 tokio interval
        // 首 tick 立即触发——每条连接建立后服务器会主动发一个协议级
        // Ping 帧（排在排队客户端帧之后）。跳过非 Text 帧，只数 pong。
        let mut text = None;
        while text.is_none() {
            let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .expect("timeout")
                .expect("closed")
                .expect("err");
            if let WsMessage::Text(t) = msg {
                text = Some(t);
            }
        }
        let parsed: serde_json::Value = serde_json::from_str(&text.unwrap()).unwrap();
        assert_eq!(parsed["cmd"], "pong");
    }
}

#[tokio::test]
async fn test_websocket_server_sends_protocol_ping_on_connect() {
    // BUG-20261120-021：读循环 tick 臂经 tokio interval 首 tick 立即触发，
    // 连接建立后服务器应主动发协议级 Ping 帧（此前本臂空操作、
    // `channels.web.heartbeat_interval` 配置零语义）。客户端协议栈自动
    // 回 pong，业务层无感。
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let got_ping = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let msg = ws.next().await.expect("closed").expect("err");
            if let WsMessage::Ping(_) = msg {
                return true;
            }
        }
    })
    .await;
    assert!(
        got_ping.is_ok(),
        "server must send a protocol-level ping right after connect"
    );
}

#[tokio::test]
async fn test_send_queue_handles_broadcast_and_pong_interleaved() {
    // Mix outbound broadcast with pong to verify queue serializes correctly
    let state = make_state("", None, None);
    let session_mgr = state.session_manager.clone();
    let (addr, listener) = bind_ephemeral().await;
    let server_state = state.clone();
    let _server = start_test_server(listener, server_state).await;

    let mut ws = ws_connect(&addr, None).await;
    // Allow session to be established
    tokio::time::sleep(Duration::from_millis(100)).await;

    // Send a ping to trigger pong response
    let raw = r#"{"type":"system","module":"heartbeat","cmd":"ping","data":null}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    // Receive the pong
    let _ = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timeout")
        .expect("closed")
        .expect("err");

    // Try broadcasting to the new session
    let sessions = session_mgr.all_sessions();
    if !sessions.is_empty() {
        let sid = sessions[0].id.clone();
        let result = broadcast_to_session(&session_mgr, &sid, "assistant", "broadcast msg").await;
        assert!(result.is_ok());
        let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("timeout")
            .expect("closed")
            .expect("err");
        if let WsMessage::Text(t) = msg {
            let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
            assert_eq!(parsed["cmd"], "receive");
        }
    }
}

#[tokio::test]
async fn test_broadcast_to_session_with_no_send_queue_fails() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    // No send queue set
    let result = broadcast_to_session(&mgr, &session.id, "assistant", "msg").await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("session not found"));
}

#[tokio::test]
async fn test_broadcast_to_session_with_nonexistent_session_fails() {
    let mgr = SessionManager::with_default_timeout();
    let result = broadcast_to_session(&mgr, "no-such-session", "user", "msg").await;
    assert!(result.is_err());
}

// auth 帧解析边界（S26：WsQuery 已退役，凭据载体换成 AuthFrame）

#[test]
fn test_auth_frame_parse_with_unicode_token() {
    let frame = nemesis_utils::ws_first_auth::parse_auth_frame(
        r#"{"type":"auth","token":"token-中文-🚀"}"#,
    )
    .expect("unicode token must parse");
    assert_eq!(frame.token.as_deref(), Some("token-中文-🚀"));
}

#[test]
fn test_auth_frame_parse_with_long_token() {
    let long_token = "a".repeat(1000);
    let json = format!(r#"{{"type":"auth","token":"{long_token}"}}"#);
    let frame =
        nemesis_utils::ws_first_auth::parse_auth_frame(&json).expect("long token must parse");
    assert_eq!(frame.token.unwrap().len(), 1000);
}

#[test]
fn test_auth_frame_parse_with_null_token() {
    // null 显式反序列化为 None（与缺席等价——引导态放行语义一致）。
    let frame = nemesis_utils::ws_first_auth::parse_auth_frame(r#"{"type":"auth","token":null}"#)
        .expect("null token must parse");
    assert!(frame.token.is_none());
}

#[test]
fn test_auth_frame_parse_invalid_payload_type() {
    // token 类型错（数字）/缺 type/type 不是 auth → 一律 None（按失败
    // 计数处理，不区分「token 错」与「格式错」的探测信号）。
    assert!(
        nemesis_utils::ws_first_auth::parse_auth_frame(r#"{"type":"auth","token":123}"#).is_none()
    );
    assert!(nemesis_utils::ws_first_auth::parse_auth_frame(r#"{"token":"x"}"#).is_none());
    assert!(nemesis_utils::ws_first_auth::parse_auth_frame(r#"{"type":"message"}"#).is_none());
    assert!(nemesis_utils::ws_first_auth::parse_auth_frame("not json").is_none());
}

// handle_text_message additional dispatch tests

#[test]
fn test_handle_request_type_returns_none() {
    // "request" type should return Ok(None) — handled by WsRouter, not legacy dispatch
    let raw = br#"{"type":"request","module":"models","cmd":"list","reqId":"r1"}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
    assert!(result.unwrap().is_none());
}

#[test]
fn test_handle_chat_send_with_voice_playback_true() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"speak this","voice_playback":true}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw)
        .unwrap()
        .unwrap();
    assert_eq!(result.voice_playback, Some(true));
    assert_eq!(result.content, "speak this");
}

#[test]
fn test_handle_chat_send_with_voice_playback_false() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"don't speak","voice_playback":false}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw)
        .unwrap()
        .unwrap();
    assert_eq!(result.voice_playback, Some(false));
}

#[test]
fn test_handle_chat_send_with_voice_playback_null() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hi","voice_playback":null}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw)
        .unwrap()
        .unwrap();
    assert_eq!(result.voice_playback, None);
}

// （devtool-upgrade）：chat.send data.open_files → metadata

#[test]
fn test_handle_chat_send_open_files_into_metadata() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"fix this","open_files":[" /ws/src/main.rs ","/ws/src/main.rs","/ws/lib.rs"]}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw)
        .unwrap()
        .unwrap();
    let raw_meta = result.metadata.get("open_files").expect("open_files key");
    let parsed: Vec<String> = serde_json::from_str(raw_meta).unwrap();
    // 清洗单点生效：trim + 去重保序。
    assert_eq!(parsed, vec!["/ws/src/main.rs", "/ws/lib.rs"]);
}

#[test]
fn test_handle_chat_send_without_open_files_has_no_key() {
    // 老客户端零影响：不带 open_files → metadata 无该键。
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hello"}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw)
        .unwrap()
        .unwrap();
    assert!(!result.metadata.contains_key("open_files"));
}

#[test]
fn test_handle_chat_send_all_garbage_open_files_dropped() {
    // 全垃圾（空串 + 重复空白）→ 清洗后为空 → 不写键。
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hi","open_files":["", "   "]}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw)
        .unwrap()
        .unwrap();
    assert!(!result.metadata.contains_key("open_files"));
}

#[test]
fn test_handle_chat_send_with_extra_unknown_fields() {
    // Extra fields in data should be ignored
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hello","extra":"ignored","number":42}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
    assert_eq!(result.unwrap().unwrap().content, "hello");
}

#[test]
fn test_handle_chat_send_data_array_invalid() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":["array","not","object"]}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_err());
}

#[test]
fn test_handle_chat_send_data_number_invalid() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":123}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_err());
}

#[test]
fn test_handle_chat_send_data_bool_invalid() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":true}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_err());
}

#[test]
fn test_handle_chat_send_with_content_array_invalid() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":["a","b"]}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_err());
}

#[test]
fn test_handle_chat_send_with_content_number_invalid() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":42}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_err());
}

#[test]
fn test_handle_history_request_missing_request_id() {
    let raw = br#"{"type":"message","module":"chat","cmd":"history_request","data":{}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_err());
}

#[test]
fn test_handle_history_request_with_negative_limit() {
    let raw = br#"{"type":"message","module":"chat","cmd":"history_request","data":{"request_id":"r1","limit":-5}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
}

#[test]
fn test_handle_history_request_with_huge_limit() {
    let raw = br#"{"type":"message","module":"chat","cmd":"history_request","data":{"request_id":"r1","limit":99999}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw)
        .unwrap()
        .unwrap();
    let content: serde_json::Value = serde_json::from_str(&result.content).unwrap();
    assert_eq!(content["limit"], 99999);
}

#[test]
fn test_handle_history_request_with_null_optional_fields() {
    let raw = br#"{"type":"message","module":"chat","cmd":"history_request","data":{"request_id":"r1","limit":null,"before_index":null}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw)
        .unwrap()
        .unwrap();
    let content: serde_json::Value = serde_json::from_str(&result.content).unwrap();
    assert!(content["limit"].is_null());
    assert!(content["before_index"].is_null());
}

// Protocol message parser edge cases

#[test]
fn test_handle_text_message_empty_bytes() {
    let result = handle_text_message("s1", "w:s1", "w:s1", b"");
    assert!(result.is_err());
}

#[test]
fn test_handle_text_message_just_braces() {
    let result = handle_text_message("s1", "w:s1", "w:s1", b"{}");
    // Empty JSON object — fields missing, "type" defaults to empty string via serde
    // The match on empty msg_type should hit the unknown arm
    assert!(result.is_err());
}

#[test]
fn test_handle_text_message_with_bom() {
    let raw = b"\xef\xbb\xbf{\"type\":\"message\",\"module\":\"chat\",\"cmd\":\"send\",\"data\":{\"content\":\"x\"}}";
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    // BOM might or might not be tolerated by serde_json — either way it shouldn't panic
    let _ = result;
}

#[test]
fn test_handle_text_message_with_trailing_whitespace() {
    let raw =
        b"{\"type\":\"system\",\"module\":\"heartbeat\",\"cmd\":\"ping\",\"data\":null}   \n  ";
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    // Trailing whitespace should be tolerated by serde_json
    assert!(result.is_ok());
}

// build_broadcast_message and build_pong content tests

#[test]
fn test_build_broadcast_message_unicode_content() {
    let bytes = build_broadcast_message("assistant", "你好，世界 🌍").unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.data.unwrap()["content"], "你好，世界 🌍");
}

#[test]
fn test_build_broadcast_message_with_special_role_chars() {
    let bytes = build_broadcast_message("user-custom", "msg").unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.data.unwrap()["role"], "user-custom");
}

#[test]
fn test_build_broadcast_message_long_role() {
    let long_role = "x".repeat(500);
    let bytes = build_broadcast_message(&long_role, "msg").unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.data.unwrap()["role"].as_str().unwrap().len(), 500);
}

#[test]
fn test_build_pong_includes_timestamp() {
    let bytes = build_pong().unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert!(msg.timestamp.is_some());
}

#[test]
fn test_build_error_message_includes_timestamp() {
    let bytes = build_error_message("test");
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert!(msg.timestamp.is_some());
}

#[test]
fn test_build_broadcast_message_includes_timestamp() {
    let bytes = build_broadcast_message("assistant", "hi").unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert!(msg.timestamp.is_some());
}

// Stress tests

#[tokio::test]
async fn test_websocket_multiple_messages_in_sequence() {
    let (tx, mut rx) = mpsc::unbounded_channel::<IncomingMessage>();
    let state = make_state("", Some(tx), None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    for i in 0..10 {
        let raw = format!(
            r#"{{"type":"message","module":"chat","cmd":"send","data":{{"content":"msg-{}","session_id":"seq-1"}}}}"#,
            i
        );
        ws.send(WsMessage::Text(raw.into())).await.unwrap();
    }

    for i in 0..10 {
        let incoming = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timeout")
            .expect("closed");
        assert_eq!(incoming.content, format!("msg-{}", i));
    }
}

#[tokio::test]
async fn test_multiple_concurrent_websocket_sessions() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state.clone()).await;

    let mut clients = Vec::new();
    for _ in 0..5 {
        let ws = ws_connect(&addr, None).await;
        clients.push(ws);
    }

    tokio::time::sleep(Duration::from_millis(200)).await;
    let count = state
        .session_count
        .load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(count, 5);

    // Close all
    for mut c in clients {
        let _ = c.close(None).await;
    }

    tokio::time::sleep(Duration::from_millis(300)).await;
    let final_count = state
        .session_count
        .load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(final_count, 0);
}

// Authenticated WebSocket flow integration tests

#[tokio::test]
async fn test_websocket_with_correct_token_connects_and_works() {
    let state = make_state("my-secret", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, Some("my-secret")).await;

    let raw = r#"{"type":"system","module":"heartbeat","cmd":"ping","data":null}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timeout")
        .expect("closed")
        .expect("err");
    if let WsMessage::Text(t) = msg {
        let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert_eq!(parsed["cmd"], "pong");
    }
}

// Integration: WS API router request dispatch (covers lines 201-237)

#[tokio::test]
async fn test_websocket_request_type_without_router_sends_error() {
    // When ws_router is None, request messages should get an error response
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw = r#"{"type":"request","module":"models","cmd":"list","reqId":"r-1"}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timeout")
        .expect("closed")
        .expect("err");
    if let WsMessage::Text(t) = msg {
        let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert_eq!(parsed["type"], "response");
        assert!(parsed.get("error").is_some());
        assert_eq!(parsed["reqId"], "r-1");
        assert!(
            parsed["error"]
                .as_str()
                .unwrap()
                .contains("router not configured")
        );
    }
}

#[tokio::test]
async fn test_websocket_request_type_with_router_dispatches() {
    // Register a simple handler that responds to a custom module
    use crate::ws_router::{ModuleHandler, RequestContext, WsRouter};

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

    let mut router = WsRouter::new();
    router.register(Arc::new(EchoHandler));
    let router = Arc::new(router);

    let state = make_state("", None, Some(router));
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw =
        r#"{"type":"request","module":"echo","cmd":"ping","reqId":"r-2","data":{"hello":"world"}}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("timeout")
        .expect("closed")
        .expect("err");
    if let WsMessage::Text(t) = msg {
        let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert_eq!(parsed["type"], "response");
        assert_eq!(parsed["reqId"], "r-2");
        assert!(parsed.get("error").is_none() || parsed["error"].is_null());
        assert_eq!(parsed["data"]["hello"], "world");
    }
}

// （引入）：chat.send data.priority → metadata
//（与 open_files 同款单点模式；队列侧 `inbox::priority_of` 同口径解析）

#[test]
fn test_handle_chat_send_priority_into_metadata() {
    // 清洗单点生效：trim + 小写。
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"urgent","priority":" HIGH "}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw)
        .unwrap()
        .unwrap();
    assert_eq!(
        result.metadata.get("priority").map(String::as_str),
        Some("high")
    );
}

#[test]
fn test_handle_chat_send_without_priority_has_no_key() {
    // 老客户端零影响：不带 priority → metadata 无该键。
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hello"}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw)
        .unwrap()
        .unwrap();
    assert!(!result.metadata.contains_key("priority"));
}

#[test]
fn test_handle_chat_send_blank_priority_dropped() {
    // 空白值 = 未指定 → 不写键（不产空串垃圾提示）。
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hi","priority":"   "}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw)
        .unwrap()
        .unwrap();
    assert!(!result.metadata.contains_key("priority"));
}

// BUG-20261128-015（R3208 实机资源曲线审计发现）：RFC 6455 §5.5.1 close
// handshake——客户端发 Close 帧后服务端必须回发 Close 帧完成双向握手。
// 缺陷形态：read loop 的 `Message::Close(_)` 分支直接 break → socket 读侧
// drop，writer 未被置位 close → 对端只收到 TCP 断开（close code 失真 1006、
// 关闭握手超时、依赖正常关闭语义的三方 WS 客户端误报连接错误）。
#[tokio::test]
async fn test_client_close_frame_gets_server_close_reply() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;
    let mut ws = ws_connect(&addr, None).await;

    // 排掉服务端在途欢迎帧（会话建立消息），再主动发 Close。
    let drain_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < drain_deadline {
        match tokio::time::timeout(std::time::Duration::from_millis(200), ws.next()).await {
            Ok(Some(Ok(WsMessage::Text(_)))) => break,
            Ok(Some(Ok(_))) => continue,
            _ => break,
        }
    }
    ws.send(WsMessage::Close(None)).await.unwrap();

    // 服务端必须回发 Close 帧（RFC 6455 §5.5.1）；其他帧跳过。
    let mut got_close = false;
    let mut saw = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(std::time::Duration::from_millis(500), ws.next()).await {
            Ok(Some(Ok(WsMessage::Close(_)))) => {
                got_close = true;
                break;
            }
            Ok(Some(Ok(other))) => saw.push(format!("{other:?}")),
            Ok(Some(Err(e))) => {
                saw.push(format!("Err({e})"));
                break;
            }
            Ok(None) => {
                saw.push("None(stream-end)".to_string());
                break;
            }
            Err(_) => {
                saw.push("timeout".to_string());
                break;
            }
        }
    }
    assert!(
        got_close,
        "server must reply with a Close frame after receiving client Close (RFC 6455 §5.5.1); saw: {saw:?}"
    );
}

// 2026-12-04 legacy 大桶根修：无锚 chat.send 守卫——裸 send（不带
// session_id）回 system/error 直发帧，不再进 bus 物化进全局共享
// legacy 大桶（inbound_tx=None 环境下守卫先于转发，等价断言）。
#[tokio::test]
async fn test_websocket_unanchored_chat_send_rejected() {
    let state = make_state("", None, None);
    let (addr, listener) = bind_ephemeral().await;
    let _server = start_test_server(listener, state).await;

    let mut ws = ws_connect(&addr, None).await;

    let raw = r#"{"type":"message","module":"chat","cmd":"send","data":{"content":"no anchor"}}"#;
    ws.send(WsMessage::Text(raw.into())).await.unwrap();

    // 跳过协议级 Ping/控制帧（021 首 tick 立即），等第一个 Text 帧 = 守卫错误帧。
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(2), ws.next())
            .await
            .expect("timeout waiting for guard error frame")
            .expect("closed")
            .expect("err");
        let WsMessage::Text(t) = msg else { continue };
        let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
        assert_eq!(parsed["module"], "error");
        let content = parsed["data"]["content"].as_str().unwrap();
        assert!(content.contains("session_id"), "{content}");
        break;
    }

    // 对照：带 session_id 的 send 不触发守卫（无 inbound_tx 时静默转发，
    // 无 error 帧回到本连接——等价断言「有锚不受守卫影响」；协议级
    // Ping 帧照常可能到达，只把 Text error 帧当守卫误伤证据）。
    let mut ws2 = ws_connect(&addr, None).await;
    let raw = r#"{"type":"message","module":"chat","cmd":"send","data":{"content":"anchored","session_id":"conv-x"}}"#;
    ws2.send(WsMessage::Text(raw.into())).await.unwrap();
    let deadline = std::time::Instant::now() + Duration::from_millis(600);
    loop {
        let wait = deadline.saturating_duration_since(std::time::Instant::now());
        if wait.is_zero() {
            break; // 超时 = 没有 error 帧 = 守卫未误伤（预期）
        }
        match tokio::time::timeout(wait, ws2.next()).await {
            Err(_) => break,
            Ok(Some(Ok(WsMessage::Text(t)))) => {
                let parsed: serde_json::Value = serde_json::from_str(&t).unwrap();
                assert_ne!(
                    parsed["module"], "error",
                    "anchored send must not be rejected by the guard"
                );
                break;
            }
            Ok(_) => continue, // Ping/控制帧跳过
        }
    }
}
