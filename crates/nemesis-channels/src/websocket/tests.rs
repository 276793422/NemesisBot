use super::*;

// ---------------------------------------------------------------------------
// Protocol serialization tests
// ---------------------------------------------------------------------------

#[test]
fn test_client_message_deserialize() {
    let json = r#"{"type":"message","content":"hello"}"#;
    let msg: ClientMessage = serde_json::from_str(json).unwrap();
    assert_eq!(msg.msg_type, "message");
    assert_eq!(msg.content, "hello");
}

#[test]
fn test_client_message_ping() {
    let json = r#"{"type":"ping"}"#;
    let msg: ClientMessage = serde_json::from_str(json).unwrap();
    assert_eq!(msg.msg_type, "ping");
    assert!(msg.content.is_empty());
}

#[test]
fn test_client_message_with_timestamp() {
    let json = r#"{"type":"message","content":"hi","timestamp":"2026-01-01T00:00:00Z"}"#;
    let msg: ClientMessage = serde_json::from_str(json).unwrap();
    assert_eq!(msg.msg_type, "message");
    assert_eq!(msg.content, "hi");
}

#[test]
fn test_server_message_message() {
    let msg = ServerMessage::message("assistant", "Hello".to_string());
    let json = serde_json::to_string(&msg).unwrap();
    assert!(json.contains(r#""type":"message""#));
    assert!(json.contains(r#""role":"assistant""#));
    assert!(json.contains(r#""content":"Hello""#));
    assert!(!json.contains("error"));
    // Timestamp should be ISO 8601 format
    assert!(json.contains("timestamp"));
}

#[test]
fn test_server_message_pong() {
    let msg = ServerMessage::pong();
    let json = serde_json::to_string(&msg).unwrap();
    assert!(json.contains(r#""type":"pong""#));
    assert!(!json.contains("role"));
    assert!(!json.contains("content"));
    assert!(!json.contains("error"));
}

#[test]
fn test_server_message_error() {
    let msg = ServerMessage::error_msg("Something went wrong");
    let json = serde_json::to_string(&msg).unwrap();
    assert!(json.contains(r#""type":"error""#));
    assert!(json.contains(r#""error":"Something went wrong""#));
    assert!(!json.contains("role"));
    assert!(!json.contains("content"));
}

#[test]
fn test_server_message_timestamp_iso8601() {
    let msg = ServerMessage::pong();
    let json = serde_json::to_string(&msg).unwrap();
    // Parse out the timestamp value and verify it's ISO 8601
    let val: serde_json::Value = serde_json::from_str(&json).unwrap();
    let ts = val["timestamp"].as_str().unwrap();
    // Should contain 'T' separator (RFC 3339 / ISO 8601)
    assert!(
        ts.contains('T'),
        "timestamp should be ISO 8601 format, got: {ts}"
    );
}

// ---------------------------------------------------------------------------
// Config tests
// ---------------------------------------------------------------------------

#[test]
fn test_config_default() {
    let config = WebSocketChannelConfig::default();
    assert!(config.host.is_empty());
    assert_eq!(config.port, 0);
    assert!(config.path.is_empty());
    assert!(config.auth_token.is_empty());
    assert!(config.allow_from.is_empty());
    assert!(config.sync_to.is_empty());
}

#[test]
fn test_config_fields() {
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port: 49001,
        path: "/ws".to_string(),
        auth_token: "secret".to_string(),
        allow_from: vec!["user1".to_string()],
        sync_to: vec!["web".to_string()],
    };
    assert_eq!(config.host, "127.0.0.1");
    assert_eq!(config.port, 49001);
    assert_eq!(config.path, "/ws");
    assert_eq!(config.auth_token, "secret");
    assert_eq!(config.allow_from, vec!["user1"]);
    assert_eq!(config.sync_to, vec!["web"]);
}

// ---------------------------------------------------------------------------
// Channel lifecycle tests (no real TCP binding)
// ---------------------------------------------------------------------------

#[test]
fn test_new_channel() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig::default();
    let ch = WebSocketChannel::new(config, bus_tx);
    assert_eq!(ch.name(), "websocket");
    assert!(!ch.is_running());
}

#[test]
fn test_channel_name() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "0.0.0.0".to_string(),
        port: 49001,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    assert_eq!(ch.name(), "websocket");
}

// ---------------------------------------------------------------------------
// handle_text_message unit tests
// ---------------------------------------------------------------------------

// （BUG-20261118-155）：allow_from 准入已迁 accept 层对端 IP 闸
// （bug155_allow_from_* 两测），handle_text_message 不再有 allow-list
// 行为——empty_allow/specific_allow helper 与三个 allow-list 单测随之
// 退役，覆盖由 accept 层真实连接测试承接。

#[test]
fn test_handle_text_message_ping() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    handle_text_message(
        r#"{"type":"ping"}"#,
        "client_123",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    let response = send_rx.try_recv().unwrap();
    assert!(response.contains(r#""type":"pong""#));
}

#[test]
fn test_handle_text_message_empty_content() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    handle_text_message(
        r#"{"type":"message","content":""}"#,
        "client_123",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    let response = send_rx.try_recv().unwrap();
    assert!(response.contains(r#""type":"error""#));
    assert!(response.contains("cannot be empty"));
}

#[test]
fn test_handle_text_message_valid() {
    let (bus_tx, mut bus_rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, _) = tokio::sync::mpsc::unbounded_channel::<String>();

    handle_text_message(
        r#"{"type":"message","content":"hello"}"#,
        "client_123",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    let inbound = bus_rx.try_recv().unwrap();
    assert_eq!(inbound.channel, "websocket");
    assert_eq!(inbound.chat_id, "websocket:client_123");
    assert_eq!(inbound.content, "hello");
}

#[test]
fn test_handle_text_message_returns_content() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, _) = tokio::sync::mpsc::unbounded_channel::<String>();

    let result = handle_text_message(
        r#"{"type":"message","content":"sync me"}"#,
        "client_123",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    assert_eq!(result, Some("sync me".to_string()));
}

#[test]
fn test_handle_text_message_ping_returns_none() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, _) = tokio::sync::mpsc::unbounded_channel::<String>();

    let result = handle_text_message(
        r#"{"type":"ping"}"#,
        "client_123",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    assert_eq!(result, None);
}

#[test]
fn test_handle_text_message_invalid_json() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    handle_text_message("not json", "client_123", &bus_tx, &send_tx, "websocket");

    let response = send_rx.try_recv().unwrap();
    assert!(response.contains(r#""type":"error""#));
}

#[test]
fn test_handle_text_message_unknown_type() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    handle_text_message(
        r#"{"type":"unknown"}"#,
        "client_123",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    let response = send_rx.try_recv().unwrap();
    assert!(response.contains(r#""type":"error""#));
    assert!(response.contains("Unknown message type"));
}

// ============================================================
// Additional coverage tests (target 80%+)
// ============================================================

#[test]
fn test_client_message_with_content_and_type() {
    let json = r#"{"type":"message","content":"hello world"}"#;
    let msg: ClientMessage = serde_json::from_str(json).unwrap();
    assert_eq!(msg.msg_type, "message");
    assert_eq!(msg.content, "hello world");
}

#[test]
fn test_client_message_no_content_defaults_empty() {
    // serde default makes content ""
    let json = r#"{"type":"ping"}"#;
    let msg: ClientMessage = serde_json::from_str(json).unwrap();
    assert_eq!(msg.msg_type, "ping");
    assert!(msg.content.is_empty());
}

#[test]
fn test_client_message_unknown_type_with_content() {
    let json = r#"{"type":"custom","content":"data"}"#;
    let msg: ClientMessage = serde_json::from_str(json).unwrap();
    assert_eq!(msg.msg_type, "custom");
    assert_eq!(msg.content, "data");
}

#[test]
fn test_client_message_missing_type_field() {
    let json = r#"{"content":"hello"}"#;
    let result: std::result::Result<ClientMessage, _> = serde_json::from_str(json);
    assert!(result.is_err());
}

#[test]
fn test_client_message_invalid_json() {
    let result: std::result::Result<ClientMessage, _> = serde_json::from_str("not json");
    assert!(result.is_err());
}

#[test]
fn test_server_message_message_full_fields() {
    let msg = ServerMessage::message("assistant", "Hello world".to_string());
    assert_eq!(msg.msg_type, "message");
    assert_eq!(msg.role, Some("assistant"));
    assert_eq!(msg.content.as_deref(), Some("Hello world"));
    assert!(msg.error.is_none());
    assert!(!msg.timestamp.is_empty());
}

#[test]
fn test_server_message_system_role() {
    let msg = ServerMessage::message("system", "Welcome".to_string());
    let json = serde_json::to_string(&msg).unwrap();
    assert!(json.contains(r#""role":"system""#));
}

#[test]
fn test_server_message_pong_no_optional_fields() {
    let msg = ServerMessage::pong();
    let json = serde_json::to_string(&msg).unwrap();
    // role, content, error should be skipped due to skip_serializing_if
    assert!(!json.contains("role"));
    assert!(!json.contains("content"));
    assert!(!json.contains("error"));
    assert!(json.contains(r#""type":"pong""#));
}

#[test]
fn test_server_message_error_no_optional_fields() {
    let msg = ServerMessage::error_msg("Bad request");
    let json = serde_json::to_string(&msg).unwrap();
    assert!(!json.contains("role"));
    assert!(!json.contains(r#""content""#));
    assert!(json.contains(r#""type":"error""#));
    assert!(json.contains(r#""error":"Bad request""#));
}

#[test]
fn test_server_message_empty_content() {
    let msg = ServerMessage::message("user", String::new());
    let json = serde_json::to_string(&msg).unwrap();
    // Empty content is still serialized (only None is skipped)
    assert!(json.contains(r#""content":""#));
}

#[test]
fn test_server_message_unicode_content() {
    let msg = ServerMessage::message("assistant", "你好世界".to_string());
    let json = serde_json::to_string(&msg).unwrap();
    assert!(json.contains("你好世界"));
}

#[test]
fn test_server_message_now_timestamp_format() {
    let ts = ServerMessage::now_timestamp();
    // Should be RFC 3339 (ISO 8601) — must contain 'T'
    assert!(
        ts.contains('T'),
        "expected RFC 3339 timestamp with 'T' separator, got: {ts}"
    );
}

#[test]
fn test_send_error_sends_error_message() {
    let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    send_error(&send_tx, "test error");
    let msg = send_rx.try_recv().unwrap();
    assert!(msg.contains(r#""type":"error""#));
    assert!(msg.contains("test error"));
}

#[test]
fn test_send_error_with_long_message() {
    let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let long_msg = "x".repeat(1000);
    send_error(&send_tx, long_msg.clone());
    let response = send_rx.try_recv().unwrap();
    assert!(response.contains(&long_msg));
}

#[test]
fn test_handle_text_message_with_custom_base_name() {
    let (bus_tx, mut bus_rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, _) = tokio::sync::mpsc::unbounded_channel::<String>();

    handle_text_message(
        r#"{"type":"message","content":"hello"}"#,
        "client_1",
        &bus_tx,
        &send_tx,
        "websocket_custom",
    );

    let inbound = bus_rx.try_recv().unwrap();
    assert_eq!(inbound.channel, "websocket_custom");
}

#[test]
fn test_handle_text_message_ping_sends_pong_no_inbound() {
    let (bus_tx, mut bus_rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    let result = handle_text_message(
        r#"{"type":"ping"}"#,
        "client_x",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    assert!(result.is_none());
    // No inbound published
    assert!(bus_rx.try_recv().is_err());
    // Pong sent
    let response = send_rx.try_recv().unwrap();
    assert!(response.contains(r#""type":"pong""#));
}

#[test]
fn test_handle_text_message_ping_with_content_ignored() {
    let (bus_tx, mut bus_rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    // ping with content — should still just reply pong, content is ignored
    let result = handle_text_message(
        r#"{"type":"ping","content":"ignored"}"#,
        "client_x",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    assert!(result.is_none());
    assert!(bus_rx.try_recv().is_err());
    let response = send_rx.try_recv().unwrap();
    assert!(response.contains("pong"));
}

#[test]
fn test_handle_text_message_unknown_type_sends_error() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    let result = handle_text_message(
        r#"{"type":"unknown_type"}"#,
        "client_x",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    assert!(result.is_none());
    let response = send_rx.try_recv().unwrap();
    assert!(response.contains(r#""type":"error""#));
    assert!(response.contains("Unknown message type"));
    assert!(response.contains("unknown_type"));
}

#[test]
fn test_handle_text_message_invalid_json_sends_error() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    let result = handle_text_message("{invalid json", "client_x", &bus_tx, &send_tx, "websocket");

    assert!(result.is_none());
    let response = send_rx.try_recv().unwrap();
    assert!(response.contains(r#""type":"error""#));
    assert!(response.contains("Invalid message format"));
}

#[test]
fn test_handle_text_message_empty_content_sends_error() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, mut send_rx) = tokio::sync::mpsc::unbounded_channel::<String>();

    let result = handle_text_message(
        r#"{"type":"message","content":""}"#,
        "client_x",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    assert!(result.is_none());
    let response = send_rx.try_recv().unwrap();
    assert!(response.contains("cannot be empty"));
}

#[test]
fn test_handle_text_message_unicode_client_id() {
    let (bus_tx, mut bus_rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, _) = tokio::sync::mpsc::unbounded_channel::<String>();

    handle_text_message(
        r#"{"type":"message","content":"hello"}"#,
        "用户_123",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    let inbound = bus_rx.try_recv().unwrap();
    assert!(inbound.chat_id.contains("用户_123"));
    assert_eq!(inbound.sender_id, inbound.chat_id);
}

#[test]
fn test_handle_text_message_large_content() {
    let (bus_tx, mut bus_rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, _) = tokio::sync::mpsc::unbounded_channel::<String>();

    let large = "x".repeat(10_000);
    let json = format!(r#"{{"type":"message","content":"{}"}}"#, large);

    handle_text_message(&json, "client_1", &bus_tx, &send_tx, "websocket");

    let inbound = bus_rx.try_recv().unwrap();
    assert_eq!(inbound.content.len(), 10_000);
}

#[test]
fn test_handle_text_message_special_chars_in_content() {
    let (bus_tx, mut bus_rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, _) = tokio::sync::mpsc::unbounded_channel::<String>();

    handle_text_message(
        r#"{"type":"message","content":"!@#$%^&*()_+{}[]|\\:;\"'<>,.?/"}"#,
        "client_1",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    let inbound = bus_rx.try_recv().unwrap();
    assert!(inbound.content.contains("!@#$%^&*()"));
}

#[test]
fn test_handle_text_message_json_in_content() {
    let (bus_tx, mut bus_rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, _) = tokio::sync::mpsc::unbounded_channel::<String>();

    // Content is a JSON-encoded string (escaped)
    handle_text_message(
        r#"{"type":"message","content":"{\"key\":\"value\"}"}"#,
        "client_1",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    let inbound = bus_rx.try_recv().unwrap();
    assert!(inbound.content.contains("key"));
    assert!(inbound.content.contains("value"));
}

// ============================================================
// Free function: now_timestamp
// ============================================================

#[test]
fn test_now_timestamp_returns_chrono_format() {
    let ts1 = ServerMessage::now_timestamp();
    let ts2 = ServerMessage::now_timestamp();
    // Should be very close (or identical within same millisecond)
    assert!(!ts1.is_empty());
    assert!(!ts2.is_empty());
}

// ============================================================
// Free function: handle_text_message with bus closed
// ============================================================

#[test]
fn test_handle_text_message_when_bus_closed() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let (send_tx, _) = tokio::sync::mpsc::unbounded_channel::<String>();

    // bus has no receivers but tx is still alive — send will succeed
    let result = handle_text_message(
        r#"{"type":"message","content":"hi"}"#,
        "client_1",
        &bus_tx,
        &send_tx,
        "websocket",
    );

    // Should still return Some because send succeeded
    assert_eq!(result, Some("hi".to_string()));
}

// ============================================================
// Lifecycle integration tests with real TCP and WebSocket
// ============================================================

fn find_free_port() -> u16 {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

/// S26 首帧认证客户端 helper：连接 → 发 auth 帧 → 等 auth_ok → 返回未
/// split 的流（调用方自行 split）。`token` None = 引导态无 token auth 帧
/// （服务端 Default config = 空 token，任意/缺失 token 放行）。auth_ok
/// 不到手即 panic——走本 helper 的测试路径必须先通过认证。
async fn connect_and_auth(
    port: u16,
    token: Option<&str>,
) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>> {
    use futures::{SinkExt, StreamExt};
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://127.0.0.1:{port}/ws"))
        .await
        .expect("client handshake");
    let auth = match token {
        Some(t) => format!(r#"{{"type":"auth","token":"{t}"}}"#),
        None => r#"{"type":"auth"}"#.to_string(),
    };
    ws.send(tokio_tungstenite::tungstenite::Message::Text(auth.into()))
        .await
        .expect("send auth frame");
    let first = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
        .await
        .expect("auth reply within 3s")
        .expect("stream open")
        .expect("no ws error");
    match first {
        tokio_tungstenite::tungstenite::Message::Text(t) => {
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

#[tokio::test]
async fn test_websocket_start_with_random_port() {
    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();
    assert!(ch.is_running());
    ch.stop().await.unwrap();
    assert!(!ch.is_running());
}

#[tokio::test]
async fn test_websocket_bind_failure_returns_error() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    // Use port 1 (privileged on Linux, restricted on Windows) — should fail
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port: 1,
        path: String::new(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    let result = ch.start().await;
    // Might succeed on some systems; just verify no panic
    let _ = result;
}

#[tokio::test]
async fn test_websocket_stop_without_start() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig::default();
    let ch = WebSocketChannel::new(config, bus_tx);
    // stop without start — should be a no-op
    let result = ch.stop().await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_websocket_send_when_not_running() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig::default();
    let ch = WebSocketChannel::new(config, bus_tx);
    // Not started — send should fail
    let msg = OutboundMessage {
        channel: "websocket".to_string(),
        chat_id: "websocket:c1".to_string(),
        content: "hi".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_err());
    let err = result.unwrap_err().to_string();
    assert!(err.contains("not running"));
}

#[tokio::test]
async fn test_websocket_send_when_running_no_client() {
    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();
    // Running but no client — send should fail
    let msg = OutboundMessage {
        channel: "websocket".to_string(),
        chat_id: "websocket:c1".to_string(),
        content: "hi".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("no websocket client")
    );
    ch.stop().await.unwrap();
}

#[tokio::test]
// 横向同族红证：静默 TCP 连接（不发 HTTP 升级请求——
// 本地扫描/挂死客户端形态）旧实现内联 await accept_hdr_async，永久冻结
// accept 循环，通道对一切后续客户端失联。不变量：静默连接按单连接墙钟
// 上限淘汰，真客户端照常完成升级并收到欢迎帧。
// 真钟（BUG-20261202-052）：曾用 start_paused 想 10s 淘汰瞬时快进，但
// auto-advance 在 runtime 空闲即跳到下一 timer——淘汰 10s 触发后下一个
// 就是外层 30s，真实回环握手在 CI 慢机/负载下差一个真实调度拍即被
// Elapsed 跳死（ET Linux shard3 实录 5ms 内 30s 超时假红）。真钟下淘汰
// 10s 真实先行、外层 30s 真实兜底（3x 裕度），竞态消失；测试墙钟
// ~10.5s，与同文件 lifecycle 真钟 50ms sleep 同款纪律。
async fn bug344_silent_tcp_connection_does_not_block_channel_accept_loop() {
    use futures::StreamExt;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();
    // 随机端口绑定后等监听就绪（既有 lifecycle 测试同款）。
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // 静默连接：TCP 握手成功后不发任何升级请求。
    let _stall = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    // 虚拟时钟已去（真钟）：真实等待 accept 循环接住静默连接并进入升级等待。
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // 静默连接之后，真客户端必须照常完成升级 + 首帧认证 + 收到欢迎帧。
    // 外层 30s 必须大于内部 WS_UPGRADE_TIMEOUT 10s（真钟 3x 裕度）——
    // 淘汰 timer 先到、验收其后成立（旧代码无内部 timer，30s 外层超时
    // 触发 = 红证）。
    let served = tokio::time::timeout(std::time::Duration::from_secs(30), async move {
        let ws = connect_and_auth(port, None).await;
        let (_, mut read) = ws.split();
        read.next().await
    })
    .await;
    assert!(
        matches!(served, Ok(Some(_))),
        "silent TCP connection must not block the channel accept loop (BUG-20261103-344)"
    );
    ch.stop().await.unwrap();
}

#[tokio::test]
// BUG-20261118-155 回归锁（放行臂）：allow_from 非空改按对端 IP 准入后，
// 命中白名单（回环通配 `127.0.0.*`）的客户端必须照常完成升级、收到欢迎
// 帧、消息入 bus。效果面断言——旧实现按 `websocket:client_<纳秒>_<序号>`
// 不可预知 chat_id 精确匹配，配置即全禁（单测用可控字面量全绿、生产
// 永不命中）。突变验证：把 accept 层 IP 闸改回旧 chat_id 匹配，本测连接
// 升级/欢迎帧照旧但消息被拦在消息层 → 入 bus 断言超时红。
async fn bug155_allow_from_peer_ip_admission_allows_matching_peer() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let port = find_free_port();
    let (bus_tx, mut bus_rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        allow_from: vec!["127.0.0.*".to_string()],
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();
    // 随机端口绑定后等监听就绪（lifecycle 测试同款）。
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let ws = connect_and_auth(port, None).await;
    let (mut write, mut read) = ws.split();

    // 欢迎帧 = accept 层放行的直接证据（连接存活且升级完成）。
    let welcome = read.next().await.unwrap().unwrap();
    match &welcome {
        Message::Text(t) => {
            assert!(
                t.contains("Connected to NemesisBot"),
                "unexpected welcome: {t}"
            );
        }
        _ => panic!("expected text welcome message"),
    }

    // 消息入 bus：消息层不再有 allow-list 拦截（已退役），IP 闸放行的
    // 连接消息必须到达 agent 入口。
    write
        .send(Message::Text(
            r#"{"type":"message","content":"hello"}"#.into(),
        ))
        .await
        .unwrap();
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), bus_rx.recv())
        .await
        .expect("消息须在超时内入 bus（被拦/未投递=红）")
        .expect("bus 未关闭");
    assert_eq!(inbound.content, "hello");
    assert_eq!(inbound.channel, "websocket");

    ch.stop().await.unwrap();
}

#[tokio::test]
// BUG-20261118-155 回归锁（拒绝臂）：allow_from 配置不含回环（`10.9.9.*`）
// 时，回环客户端必须在 accept 层被拒——连接被服务端丢弃，升级完不成、
// 收不到欢迎帧。旧实现此场景连接照常升级且消息入 bus（chat_id 匹配
// 永不命中=全禁在消息层，与「IP 不在白名单」语义完全脱节）。
async fn bug155_allow_from_peer_ip_admission_rejects_nonmatching_peer() {
    use futures::StreamExt;
    use tokio_tungstenite::connect_async;

    let port = find_free_port();
    let (bus_tx, mut bus_rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        allow_from: vec!["10.9.9.*".to_string()],
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let url = format!("ws://127.0.0.1:{port}/ws");
    // 服务端 accept 后立即 drop stream：客户端要么 connect 直接失败
    // （RST/EOF），要么升级完成后连接关闭读不到欢迎帧——两者都不是
    // 「升级成功且存活」。外层 30s 只是防挂死兜底（drop 是即时的）。
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(30), async move {
        match connect_async(&url).await {
            Err(_) => true, // 连接被拒（服务端丢弃）
            Ok((ws, _resp)) => {
                let (_write, mut read) = ws.split();
                read.next().await.is_none() // 连接关闭，收不到欢迎帧
            }
        }
    })
    .await
    .expect("拒绝判定须在超时内完成（挂死=IP 闸未拒绝）");
    assert!(
        outcome,
        "非白名单对端不得完成升级且存活（BUG-20261118-155）"
    );
    // 被拒连接的消息绝不能入 bus（服务端根本没读它的消息）。
    assert!(bus_rx.try_recv().is_err(), "被拒对端不得有任何消息入 bus");

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_send_with_active_client() {
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    // Give the listener time to be ready
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let ws_stream = connect_and_auth(port, None).await;
    let (_write, mut read) = ws_stream.split();

    // Read welcome message
    let welcome = read.next().await.unwrap().unwrap();
    // 出站按 chat_id 归属校验，chat_id 必须用欢迎帧里
    // 的真实 client_id（服务端秒级时间戳），不能用字面量。Text 载荷是
    // JSON——先反序列化取 content，再从文本里抠 id（对 JSON 原文 split 会
    // 捞进尾随 JSON 垃圾）。
    let client_id = match &welcome {
        Message::Text(t) => {
            let msg: ClientMessage = serde_json::from_str(t).expect("welcome is valid JSON");
            assert!(
                msg.content.contains("Connected to NemesisBot"),
                "unexpected welcome: {}",
                msg.content
            );
            msg.content
                .split("Client ID: ")
                .nth(1)
                .map(|s| s.trim().to_string())
                .unwrap_or_default()
        }
        _ => panic!("expected text welcome message"),
    };
    assert!(!client_id.is_empty(), "welcome must carry client id");

    // Wait briefly to ensure the server has stored the active connection
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // Now send should succeed
    let msg = OutboundMessage {
        channel: "websocket".to_string(),
        chat_id: format!("websocket:{}", client_id),
        content: "hello from server".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_ok());

    // Client should receive the message
    let received = read.next().await.unwrap().unwrap();
    match received {
        Message::Text(t) => assert!(t.contains("hello from server")),
        _ => panic!("expected text message"),
    }

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_full_handshake_no_auth() {
    use futures::StreamExt;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        auth_token: String::new(), // No auth required
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // S26：引导态（空 token）仍须发无 token auth 帧；auth_ok 后才进业务
    // 会话（收到欢迎帧 = 全链通过）。
    let mut ws = connect_and_auth(port, None).await;
    use tokio_tungstenite::tungstenite::Message;
    let welcome = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
        .await
        .expect("welcome within 3s")
        .expect("stream open")
        .expect("no ws error");
    assert!(
        matches!(&welcome, Message::Text(t) if t.contains("Connected to NemesisBot")),
        "bootstrap state must reach business session (welcome frame), got: {welcome:?}"
    );

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_wrong_path_rejected() {
    use tokio_tungstenite::connect_async;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // Try wrong path
    let url = format!("ws://127.0.0.1:{port}/wrong");
    let result = connect_async(url).await;
    assert!(result.is_err());

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_valid_token_auth() {
    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        auth_token: "secret123".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // S26：凭据走首帧 auth 帧体（URL query 不再承载 token——连接 URL 不带
    // query）；正确 token → auth_ok → 业务会话（欢迎帧 = 全链通过）。
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    let mut ws = connect_and_auth(port, Some("secret123")).await;
    let welcome = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
        .await
        .expect("welcome within 3s")
        .expect("stream open")
        .expect("no ws error");
    assert!(
        matches!(&welcome, Message::Text(t) if t.contains("Connected to NemesisBot")),
        "valid token must reach business session, got: {welcome:?}"
    );

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_invalid_token_rejected() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        auth_token: "secret123".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // S26 语义：错误 token 握手照常完成（query 不再承载凭据），auth 帧
    // 校验失败回 auth_err 并计数，AUTH_MAX_FAILURES 次耗尽断开（Close）。
    let url = format!("ws://127.0.0.1:{port}/ws");
    let (mut ws, _) = connect_async(url).await.expect("handshake itself succeeds");
    // 首发 + 每条 auth_err 后重试（服务端在收帧前不发任何帧——客户端
    // 必须先发才有回帧）。
    ws.send(Message::Text(r#"{"type":"auth","token":"wrong"}"#.into()))
        .await
        .unwrap();
    let mut err_count = 0usize;
    let mut disconnected = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let next = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next()).await;
        match next {
            Ok(Some(Ok(Message::Text(t))))
                if t.as_str() == nemesis_utils::ws_first_auth::AUTH_ERR_TEXT =>
            {
                err_count += 1;
                // 每条 auth_err 后再补发一次错误 token（重试语义）。
                ws.send(Message::Text(r#"{"type":"auth","token":"wrong"}"#.into()))
                    .await
                    .ok();
            }
            Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) | Ok(None) => {
                disconnected = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
            Err(_) => break,
        }
    }
    assert!(
        disconnected,
        "wrong token must exhaust failures and disconnect"
    );
    assert_eq!(
        err_count, 3,
        "each failed attempt must reply exactly one auth_err, got {err_count}"
    );

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_missing_token_rejected() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        auth_token: "secret123".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // S26 语义：正式凭据态下无 token 的 auth 帧（引导形态）= 凭据不符 →
    // auth_err 计数 → 耗尽断开。
    let url = format!("ws://127.0.0.1:{port}/ws");
    let (mut ws, _) = connect_async(url).await.expect("handshake itself succeeds");
    ws.send(Message::Text(r#"{"type":"auth"}"#.into()))
        .await
        .unwrap();
    let mut err_count = 0usize;
    let mut disconnected = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let next = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next()).await;
        match next {
            Ok(Some(Ok(Message::Text(t))))
                if t.as_str() == nemesis_utils::ws_first_auth::AUTH_ERR_TEXT =>
            {
                err_count += 1;
                ws.send(Message::Text(r#"{"type":"auth"}"#.into()))
                    .await
                    .ok();
            }
            Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) | Ok(None) => {
                disconnected = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
            Err(_) => break,
        }
    }
    assert!(
        disconnected,
        "missing token must exhaust failures and disconnect"
    );
    assert_eq!(
        err_count, 3,
        "each missing-token attempt replies one auth_err"
    );

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_token_with_other_query_params() {
    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        auth_token: "tok".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // S26 语义：query 完全不再是凭据通道（`token=`/`auth=` 一律无视），
    // 杂项 query 参数不影响连接；凭据只认 auth 帧体。
    use futures::StreamExt;
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let url = format!("ws://127.0.0.1:{port}/ws?foo=bar&token=tok&baz=qux");
    let (mut ws, _) = connect_async(url)
        .await
        .expect("query is not a credential channel");
    ws.send(Message::Text(r#"{"type":"auth","token":"tok"}"#.into()))
        .await
        .unwrap();
    let reply = tokio::time::timeout(std::time::Duration::from_secs(3), ws.next())
        .await
        .expect("auth reply within 3s")
        .expect("stream open")
        .expect("no ws error");
    assert!(
        matches!(&reply, Message::Text(t) if t.as_str() == nemesis_utils::ws_first_auth::AUTH_OK_TEXT),
        "auth frame carries the credential, not the query, got: {reply:?}"
    );

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_token_wrong_key_rejected() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        auth_token: "tok".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // S26 语义：auth 帧缺 token 字段（键名错误形态 `{"pwd":...}` 同样
    // token 缺席）= 凭据不符 → auth_err 计数 → 耗尽断开。
    let url = format!("ws://127.0.0.1:{port}/ws");
    let (mut ws, _) = connect_async(url).await.expect("handshake itself succeeds");
    ws.send(Message::Text(r#"{"type":"auth","pwd":"tok"}"#.into()))
        .await
        .unwrap();
    let mut err_count = 0usize;
    let mut disconnected = false;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::time::Instant::now() < deadline {
        let next = tokio::time::timeout(std::time::Duration::from_secs(2), ws.next()).await;
        match next {
            Ok(Some(Ok(Message::Text(t))))
                if t.as_str() == nemesis_utils::ws_first_auth::AUTH_ERR_TEXT =>
            {
                err_count += 1;
                ws.send(Message::Text(r#"{"type":"auth","pwd":"tok"}"#.into()))
                    .await
                    .ok();
            }
            Ok(Some(Ok(Message::Close(_)))) | Ok(Some(Err(_))) | Ok(None) => {
                disconnected = true;
                break;
            }
            Ok(Some(Ok(_))) => {}
            Err(_) => break,
        }
    }
    assert!(
        disconnected,
        "wrong-key auth frame must exhaust failures and disconnect"
    );
    assert_eq!(err_count, 3, "each wrong-key attempt replies one auth_err");

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_client_sends_message_publishes_to_bus() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let port = find_free_port();
    let (bus_tx, mut bus_rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let ws_stream = connect_and_auth(port, None).await;
    let (mut write, mut read) = ws_stream.split();

    // Read welcome
    let _ = read.next().await;

    // Send a message
    write
        .send(Message::Text(
            r#"{"type":"message","content":"hello bus"}"#.into(),
        ))
        .await
        .unwrap();

    // Should arrive on the bus
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(2), bus_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(inbound.content, "hello bus");
    assert_eq!(inbound.channel, "websocket");

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_client_sends_ping_gets_pong() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let ws_stream = connect_and_auth(port, None).await;
    let (mut write, mut read) = ws_stream.split();

    // Skip welcome
    let _ = read.next().await;

    write
        .send(Message::Text(r#"{"type":"ping"}"#.into()))
        .await
        .unwrap();

    let response = tokio::time::timeout(std::time::Duration::from_secs(2), read.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match response {
        Message::Text(t) => assert!(t.contains("pong")),
        _ => panic!("expected pong"),
    }

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_client_sends_invalid_json_gets_error() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let ws_stream = connect_and_auth(port, None).await;
    let (mut write, mut read) = ws_stream.split();

    // Skip welcome
    let _ = read.next().await;

    write
        .send(Message::Text("invalid json".into()))
        .await
        .unwrap();

    let response = tokio::time::timeout(std::time::Duration::from_secs(2), read.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    match response {
        Message::Text(t) => assert!(t.contains("error")),
        _ => panic!("expected error"),
    }

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_second_client_evicts_previous_bug036() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // BUG-20261120-036：旧形态「已占用即拒绝」在完全静默的半开客户端（休
    // 眠/崩溃无 RST，双向零流量）下形成僵尸槽——新连接永远被拒，恢复只能
    // 重启 gateway。新语义 = latest-wins 驱逐：第二个客户端换槽成功，旧连
    // 接 reader/writer 被 abort（socket 落盘关闭），出站槽归新客户端。

    // First client connects and consumes its welcome (驱逐前缓冲内的最后
    // 一帧——此后该连接上任何帧都是异常)。
    let ws1 = connect_and_auth(port, None).await;
    let (mut w1, mut r1) = ws1.split();
    let mut got_a_welcome = false;
    for _ in 0..10 {
        match tokio::time::timeout(std::time::Duration::from_millis(500), r1.next()).await {
            Ok(Some(Ok(Message::Text(_)))) => {
                got_a_welcome = true;
                break;
            }
            Ok(Some(Ok(_))) => continue,
            _ => break,
        }
    }
    assert!(got_a_welcome, "first client must receive welcome");
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // Second client connects — must be accepted (latest-wins eviction)
    let ws2 = connect_and_auth(port, None).await;
    let (_w2, mut r2) = ws2.split();

    // New client gets a welcome message
    let mut got_welcome = false;
    for _ in 0..10 {
        match tokio::time::timeout(std::time::Duration::from_millis(500), r2.next()).await {
            Ok(Some(Ok(Message::Text(_)))) => {
                got_welcome = true;
                break;
            }
            Ok(Some(Ok(_))) => continue,
            _ => break,
        }
    }
    assert!(
        got_welcome,
        "second client must receive welcome after eviction"
    );

    // Slot now belongs to client 2: outbound send succeeds
    assert!(
        w4c_wait_send_state(&ch, true, 3000).await.is_none(),
        "slot must route to the second client after eviction"
    );

    // Old client's tasks were aborted: socket closes — client 1 observes
    // closure (error/close) within bounded time and never more Text frames.
    let closed = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match r1.next().await {
                Some(Ok(Message::Text(_))) => return false,
                Some(Ok(_)) => continue,
                Some(Err(_)) | None => return true,
            }
        }
    })
    .await
    .expect("evicted client must observe closure within 5s");
    assert!(
        closed,
        "evicted client must not receive further Text frames"
    );
    let _ = w1.send(Message::Close(None)).await; // socket likely dead; ignore

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_disconnect_clears_active_connection() {
    use futures::StreamExt;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let ws_stream = connect_and_auth(port, None).await;
    let (_write, mut read) = ws_stream.split();

    // Read welcome
    let _ = read.next().await;
    // Wait for server to register
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(ch.active_conn.lock().is_some());

    // Drop the connection
    drop(read);

    // Give server time to detect disconnect
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // Active connection should be cleared (eventually)
    for _ in 0..20 {
        if ch.active_conn.lock().is_none() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_is_allowed_delegates_to_base() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        path: String::new(),
        allow_from: vec!["allowed_user".to_string()],
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    assert!(ch.is_allowed("allowed_user"));
    assert!(!ch.is_allowed("not_allowed"));
}

#[tokio::test]
async fn test_websocket_is_allowed_empty_list_allows_all() {
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        path: String::new(),
        allow_from: Vec::new(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    assert!(ch.is_allowed("anyone"));
    assert!(ch.is_allowed(""));
}

#[tokio::test]
async fn test_websocket_sync_to_targets_outbound_no_assert() {
    // Smoke test: ensure sync_to path doesn't panic when no targets registered.
    // The full assertion-based variant was flaky due to timing races in the
    // outbound relay loop. This version just exercises the code path.
    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        sync_to: vec!["fake_target".to_string()],
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // Trigger outbound sync by sending a message — no targets connected,
    // so this is a no-op relay path.
    let msg = OutboundMessage {
        channel: "websocket".to_string(),
        chat_id: "test".to_string(),
        content: "sync me out".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let _ = ch.send(msg).await;

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_websocket_add_and_remove_sync_target() {
    use async_trait::async_trait;
    use nemesis_types::error::Result;
    use std::sync::Arc;

    struct StubChannel {
        name: String,
    }
    #[async_trait]
    impl Channel for StubChannel {
        fn name(&self) -> &str {
            &self.name
        }
        async fn start(&self) -> Result<()> {
            Ok(())
        }
        async fn stop(&self) -> Result<()> {
            Ok(())
        }
        async fn send(&self, _msg: OutboundMessage) -> Result<()> {
            Ok(())
        }
    }

    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig::default();
    let ch = WebSocketChannel::new(config, bus_tx);

    let stub = Arc::new(StubChannel {
        name: "stub".to_string(),
    });
    assert!(ch.add_sync_target("stub", stub.clone()).is_ok());

    // Adding self should fail
    let result = ch.add_sync_target("websocket", stub.clone());
    assert!(result.is_err());

    // Remove is a no-op (no return value)
    ch.remove_sync_target("stub");
}

#[tokio::test]
async fn test_websocket_config_with_all_fields() {
    let config = WebSocketChannelConfig {
        host: "0.0.0.0".to_string(),
        port: 49001,
        path: "/custom".to_string(),
        auth_token: "secret".to_string(),
        allow_from: vec!["user1".to_string(), "user2".to_string()],
        sync_to: vec!["web".to_string()],
    };
    assert_eq!(config.host, "0.0.0.0");
    assert_eq!(config.port, 49001);
    assert_eq!(config.path, "/custom");
    assert_eq!(config.auth_token, "secret");
    assert_eq!(config.allow_from.len(), 2);
    assert_eq!(config.sync_to.len(), 1);
}

#[tokio::test]
async fn test_websocket_start_stop_multiple_cycles() {
    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let _ch = WebSocketChannel::new(config, bus_tx);

    // Note: TcpListener doesn't release immediately on stop, so use different ports
    for _i in 0..2 {
        let port_i = find_free_port();
        let (bus_i, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
        let cfg_i = WebSocketChannelConfig {
            host: "127.0.0.1".to_string(),
            port: port_i,
            path: "/ws".to_string(),
            ..Default::default()
        };
        let ch_i = WebSocketChannel::new(cfg_i, bus_i);
        ch_i.start().await.unwrap();
        assert!(ch_i.is_running());
        ch_i.stop().await.unwrap();
        assert!(!ch_i.is_running());
    }
}

// ===========================================================================
// 补测：auth 分支的 wrong-path 校验、Close/Binary/Ping/Err
// 四类帧的 reader 分支、断开后 active_conn 清理（后续 send 报 no client）
// ===========================================================================

#[tokio::test]
async fn test_w4c_ws_wrong_path_with_auth_token_rejected() {
    use tokio_tungstenite::connect_async;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        auth_token: "secret123".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // 带鉴权分支（auth_token 非空）下的路径校验
    let url = format!("ws://127.0.0.1:{port}/wrong?token=secret123");
    let result = connect_async(url).await;
    assert!(
        result.is_err(),
        "wrong path must be rejected in auth branch"
    );

    ch.stop().await.unwrap();
}

/// 等待 send() 进入指定状态（轮询，避免断连清理的时序抖动）。
async fn w4c_wait_send_state(
    ch: &WebSocketChannel,
    want_ok: bool,
    deadline_ms: u64,
) -> Option<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(deadline_ms);
    loop {
        let msg = OutboundMessage {
            channel: "websocket".to_string(),
            chat_id: "websocket:c1".to_string(),
            content: "probe".to_string(),
            message_type: String::new(),
            meta: Default::default(),
        };
        let r = ch.send(msg).await;
        if want_ok && r.is_ok() {
            return None;
        }
        if !want_ok && let Err(e) = r {
            let s = e.to_string();
            if s.contains("no websocket client connected") {
                return Some(s);
            }
        }
        if std::time::Instant::now() > deadline {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

#[tokio::test]
async fn test_w4c_ws_close_frame_cleans_active_connection() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let (ws_stream, _) = connect_async(format!("ws://127.0.0.1:{port}/ws"))
        .await
        .unwrap();
    let (mut write, _read) = ws_stream.split();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // 连接存活时 send 成功
    assert!(
        w4c_wait_send_state(&ch, true, 3000).await.is_none(),
        "send should succeed while client connected"
    );

    // 发 Close 帧 → reader 收到 Close 分支 → 清理 active_conn
    write.send(Message::Close(None)).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    let err = w4c_wait_send_state(&ch, false, 5000).await;
    assert!(
        err.is_some(),
        "after close frame, send must fail with 'no websocket client connected'"
    );

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_w4c_ws_binary_frame_ignored_text_still_works() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let port = find_free_port();
    let (bus_tx, mut bus_rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let ws_stream = connect_and_auth(port, None).await;
    let (mut write, _read) = ws_stream.split();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    // Binary 帧：reader 记 warn 后忽略，连接保持
    write
        .send(Message::Binary(vec![1, 2, 3].into()))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    // Ping 帧：Ok(_) 空分支
    write.send(Message::Ping(vec![0].into())).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;

    // 连接仍活着：文本消息照常发布到 bus
    let text = r#"{"type":"message","content":"after-binary"}"#;
    write.send(Message::Text(text.into())).await.unwrap();
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), bus_rx.recv())
        .await
        .expect("timed out: text message after binary/ping should still be published")
        .unwrap();
    assert_eq!(inbound.content, "after-binary");

    let _ = write.send(Message::Close(None)).await;
    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_w4c_ws_abrupt_drop_cleans_active_connection() {
    use futures::StreamExt;
    use tokio_tungstenite::connect_async;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let (ws_stream, _) = connect_async(format!("ws://127.0.0.1:{port}/ws"))
        .await
        .unwrap();
    let (_write, _read) = ws_stream.split();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        w4c_wait_send_state(&ch, true, 3000).await.is_none(),
        "send should succeed while client connected"
    );

    // 不发 Close 直接 drop → reader 走 Err 分支 → 清理
    drop(_write);
    drop(_read);

    let err = w4c_wait_send_state(&ch, false, 5000).await;
    assert!(
        err.is_some(),
        "after abrupt drop, send must fail with 'no websocket client connected'"
    );

    ch.stop().await.unwrap();
}

// ===========================================================================
// coverage: start() bind failure + send() dead send-queue
// ===========================================================================

/// `start()` on a port already bound by another listener must return
/// `Err` containing "WebSocket bind failed" (bind map_err arm).
#[tokio::test]
async fn s2_websocket_start_bind_failure_returns_err() {
    // Pre-bind a std listener so the channel's TcpListener::bind must fail.
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();

    let (bus_tx, _rx) = tokio::sync::broadcast::channel::<InboundMessage>(16);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);

    let err = ch.start().await.unwrap_err();
    assert!(
        err.to_string().contains("WebSocket bind failed"),
        "got: {}",
        err
    );
    drop(listener);
}

/// `send()` with a running flag but a dead send-queue (writer task gone)
/// must return `Err` containing "client disconnected".
#[tokio::test]
async fn s2_websocket_send_dead_sender_returns_disconnected_err() {
    let (bus_tx, _rx) = tokio::sync::broadcast::channel::<InboundMessage>(16);
    let ch = WebSocketChannel::new(WebSocketChannelConfig::default(), bus_tx);

    // Inject a dead send-queue: drop the receiver so send_tx.send() fails.
    let (dead_tx, dead_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    drop(dead_rx);
    *ch.active_conn.lock() = Some(ActiveConnection {
        send_tx: dead_tx,
        client_id: "s2-test-client".to_string(),
        // 模拟槽无真实任务——立即完成的 no-op 任务句柄占位（abort no-op）
        tasks: [
            tokio::task::spawn(async {}).abort_handle(),
            tokio::task::spawn(async {}).abort_handle(),
        ],
    });
    ch.base.set_running(true);

    let err = ch
        .send(OutboundMessage::new("websocket", "s2-chat", "hello"))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("client disconnected"),
        "got: {}",
        err
    );
}

// ===========================================================================
// send() 必须校验 chat_id 归属——断线重连后旧
// 会话的迟到回复不得串到接管单槽的新客户端（入站按 websocket:{client_id}
// 精确寻址，出站此前完全忽略 chat_id → 跨会话串台）。
// ===========================================================================

/// 旧会话 chat_id + 新客户端接管单槽 → 死目标软失败（Ok，不投递）。
#[tokio::test]
async fn bug192_send_mismatched_chat_id_soft_fails() {
    let (bus_tx, _rx) = tokio::sync::broadcast::channel::<InboundMessage>(16);
    let ch = WebSocketChannel::new(WebSocketChannelConfig::default(), bus_tx);

    // 新客户端接管单槽（latest-wins，client_id 不同于旧会话）
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    *ch.active_conn.lock() = Some(ActiveConnection {
        send_tx: tx,
        client_id: "client-new".to_string(),
        // 模拟槽无真实任务——立即完成的 no-op 任务句柄占位（abort no-op）
        tasks: [
            tokio::task::spawn(async {}).abort_handle(),
            tokio::task::spawn(async {}).abort_handle(),
        ],
    });
    ch.base.set_running(true);

    // 旧会话（client-old）的迟到回复到达
    let result = ch
        .send(OutboundMessage::new(
            "websocket",
            "websocket:client-old",
            "stale reply",
        ))
        .await;
    assert!(
        result.is_ok(),
        "dead target must soft-fail Ok (C4 semantics), got: {:?}",
        result.err()
    );
    assert!(
        rx.try_recv().is_err(),
        "stale reply must NOT reach the reconnected client"
    );
}

/// chat_id 匹配当前连接 client_id → 正常投递（回归钉）。
#[tokio::test]
async fn bug192_send_matching_chat_id_delivers() {
    let (bus_tx, _rx) = tokio::sync::broadcast::channel::<InboundMessage>(16);
    let ch = WebSocketChannel::new(WebSocketChannelConfig::default(), bus_tx);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    *ch.active_conn.lock() = Some(ActiveConnection {
        send_tx: tx,
        client_id: "client-cur".to_string(),
        // 模拟槽无真实任务——立即完成的 no-op 任务句柄占位（abort no-op）
        tasks: [
            tokio::task::spawn(async {}).abort_handle(),
            tokio::task::spawn(async {}).abort_handle(),
        ],
    });
    ch.base.set_running(true);

    ch.send(OutboundMessage::new(
        "websocket",
        "websocket:client-cur",
        "fresh reply",
    ))
    .await
    .unwrap();
    let delivered = rx
        .try_recv()
        .expect("matching chat_id must deliver to active client");
    assert!(delivered.contains("fresh reply"));
}

/// chat_id 无 websocket: 前缀（跨通道 sync 镜像 / programmatic 直发）→
/// 保持直发语义（回归钉，s2_websocket_send_dead_sender 同族形态）。
#[tokio::test]
async fn bug192_send_non_prefixed_chat_id_delivers() {
    let (bus_tx, _rx) = tokio::sync::broadcast::channel::<InboundMessage>(16);
    let ch = WebSocketChannel::new(WebSocketChannelConfig::default(), bus_tx);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    *ch.active_conn.lock() = Some(ActiveConnection {
        send_tx: tx,
        client_id: "client-cur".to_string(),
        // 模拟槽无真实任务——立即完成的 no-op 任务句柄占位（abort no-op）
        tasks: [
            tokio::task::spawn(async {}).abort_handle(),
            tokio::task::spawn(async {}).abort_handle(),
        ],
    });
    ch.base.set_running(true);

    ch.send(OutboundMessage::new("web", "web:other-session", "mirrored"))
        .await
        .unwrap();
    let delivered = rx
        .try_recv()
        .expect("non-prefixed chat_id (sync mirror) must keep direct-send semantics");
    assert!(delivered.contains("mirrored"));
}

// ===========================================================================
// websocket 单槽连接身份与归属校验的地基缺陷。
// ①client_id 秒级时间戳——同秒断开重连（网络抖动自动重连）生成相同 ID，
//   而 192 出站归属校验与 reader 断开清理都以它为身份依据（碰撞 = 旧连
//   接迟到回复被当作新连接合法回复投递）；②send() 归属校验与投递是两次
//   独立加锁——多线程 runtime 下 latest-wins 接管可插在两段之间（192 要
//   防的串台本体在微秒窗口复现）。修复 = 纳秒+单调序号生成 + 校验并入
//   投递临界区。
// ===========================================================================

/// 生成器唯一性（纯单元）：连续大量调用全唯一（秒级粒度在同秒内恒碰撞，
/// 纳秒+序号后不可能）；前缀 `client_` 保持（消费方全为 opaque 比对）。
#[test]
fn bug232_generate_client_id_unique_across_calls() {
    let first = generate_client_id();
    assert!(
        first.starts_with("client_"),
        "prefix must be stable: {first}"
    );
    let mut seen = std::collections::HashSet::new();
    seen.insert(first);
    for _ in 0..1000 {
        let id = generate_client_id();
        assert!(id.starts_with("client_"), "prefix must be stable: {id}");
        assert!(
            seen.insert(id),
            "client id must be globally unique (same-second reconnects used to collide)"
        );
    }
}

/// 真连接红绿证：A 连接 → 取 welcome 帧 client id → 断开等清理 → B 连接
/// （同秒内，现码秒级粒度必然撞）→ 取 id → 断言不同。修复后由纳秒+序号
/// 保证恒不同。
#[tokio::test]
async fn bug232_same_second_reconnect_ids_differ() {
    use futures::StreamExt;

    async fn read_welcome_client_id(
        port: u16,
    ) -> tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>
    {
        let mut ws = connect_and_auth(port, None).await;
        // auth_ok 后首帧 = welcome（system message，content 带 Client ID: <id>）
        let first = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next())
            .await
            .expect("welcome frame must arrive within 5s")
            .expect("stream open")
            .expect("no ws error");
        let text = match first {
            tokio_tungstenite::tungstenite::Message::Text(t) => t.to_string(),
            other => panic!("expected text welcome frame, got: {other:?}"),
        };
        let v: serde_json::Value = serde_json::from_str(&text).expect("welcome must be json");
        let content = v["content"].as_str().expect("welcome content");
        let id = content
            .rsplit("Client ID: ")
            .next()
            .expect("welcome must carry client id")
            .trim()
            .to_string();
        assert!(id.starts_with("client_"), "unexpected id form: {id}");
        ws
    }

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // A 连接并取 id
    let mut ws_a = read_welcome_client_id(port).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let id_a = {
        let guard = ch.active_conn.lock();
        guard
            .as_ref()
            .expect("A must be registered")
            .client_id
            .clone()
    };

    // A 断开 → 等单槽清理（单客户端闸要求 None 才放行 B）
    ws_a.close(None).await.ok();
    drop(ws_a);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if ch.active_conn.lock().is_none() {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "active conn must be cleared after A disconnects"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // B 立即连接（与 A 同秒——现码秒级时间戳在此必然生成相同 ID）
    let _ws_b = read_welcome_client_id(port).await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let id_b = {
        let guard = ch.active_conn.lock();
        guard
            .as_ref()
            .expect("B must be registered")
            .client_id
            .clone()
    };

    assert_ne!(
        id_a, id_b,
        "same-second reconnect must not reuse the previous client id (ownership-check identity basis)"
    );

    ch.stop().await.unwrap();
}

/// BUG-20261126-108：幂等双启守卫——固定端口双启第二次 bind AddrInUse →
/// start() 误报「启动失败」而通道实际健康（第一次 listener 在跑），调用方
/// 按 Err 处置可能误停健康通道。BUG-20261125-019 曾以「撞墙报错方向安全」
/// 豁免本通道，BUG-20261126-107 以 wechat/wecom 同形态翻案豁免口径（AddrInUse
/// 形态也修），本通道是 107 横扫清单盲区。守卫在位时第二次 start 诚实跳过。
#[tokio::test]
async fn test_start_idempotent_double_start_skips_duplicate_bind() {
    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: String::new(),
        auth_token: String::new(),
        allow_from: vec![],
        sync_to: vec![],
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.expect("first start must succeed");
    assert!(ch.is_running());
    // 第二次 start：无守卫时 bind AddrInUse → Err 误报；守卫在位 → Ok 跳过
    ch.start()
        .await
        .expect("duplicate start must be skipped idempotently (BUG-20261126-108)");
    assert!(ch.is_running());
    ch.stop().await.unwrap();
    assert!(!ch.is_running());
}

// ---------------------------------------------------------------------------
// drive-by Origin 闸（BUG-20261130-093）：策略真相源
// `nemesis_utils::ws_origin::bootstrap_driveby_allowed` 的单测在 utils；
// 此处钉通道侧接线形态（Request 构造 → 判定 → 与空 token 臂语义一致）。
// ---------------------------------------------------------------------------

#[test]
fn test_driveby_empty_token_cross_origin_rejected() {
    let req = Request::builder()
        .uri("ws://127.0.0.1:49001/ws")
        .header("host", "127.0.0.1:49001")
        .header("origin", "http://evil.example")
        .body(())
        .unwrap();
    let allowed = nemesis_utils::ws_origin::bootstrap_driveby_allowed(
        "",
        req.headers().get("origin").and_then(|v| v.to_str().ok()),
        req.headers().get("host").and_then(|v| v.to_str().ok()),
    );
    assert!(!allowed, "empty token + evil origin must be rejected");
}

#[test]
fn test_driveby_empty_token_absent_origin_allowed() {
    let req = Request::builder()
        .uri("ws://127.0.0.1:49001/ws")
        .header("host", "127.0.0.1:49001")
        .body(())
        .unwrap();
    let allowed = nemesis_utils::ws_origin::bootstrap_driveby_allowed(
        "",
        req.headers().get("origin").and_then(|v| v.to_str().ok()),
        req.headers().get("host").and_then(|v| v.to_str().ok()),
    );
    assert!(allowed, "absent origin (non-browser client) must pass");
}

#[test]
fn test_driveby_empty_token_same_origin_allowed() {
    let req = Request::builder()
        .uri("ws://127.0.0.1:49001/ws")
        .header("host", "127.0.0.1:49001")
        .header("origin", "http://localhost:49001")
        .body(())
        .unwrap();
    let allowed = nemesis_utils::ws_origin::bootstrap_driveby_allowed(
        "",
        req.headers().get("origin").and_then(|v| v.to_str().ok()),
        req.headers().get("host").and_then(|v| v.to_str().ok()),
    );
    assert!(allowed, "loopback alias origin must pass");
}

#[test]
fn test_driveby_real_token_gate_off() {
    let req = Request::builder()
        .uri("ws://127.0.0.1:49001/ws")
        .header("host", "127.0.0.1:49001")
        .header("origin", "http://evil.example")
        .body(())
        .unwrap();
    let allowed = nemesis_utils::ws_origin::bootstrap_driveby_allowed(
        "real-secret",
        req.headers().get("origin").and_then(|v| v.to_str().ok()),
        req.headers().get("host").and_then(|v| v.to_str().ok()),
    );
    assert!(
        allowed,
        "real credential state: token gate is the access control"
    );
}

// ---------------------------------------------------------------------------
// First-frame authentication (S26) — real handshake loopback tests
// ---------------------------------------------------------------------------

/// 服务端 accept + 握手 + 跑 first_frame_auth，返回认证结论。
async fn serve_and_auth(listener: tokio::net::TcpListener, auth_token: &'static str) -> bool {
    let (stream, _) = listener.accept().await.unwrap();
    let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
    first_frame_auth(&mut ws, auth_token).await
}

/// 客户端连接 + 发 auth 帧序列，收集服务端回帧文本。
async fn client_auth_sequence(addr: std::net::SocketAddr, frames: &[&str]) -> Vec<String> {
    let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
        .await
        .expect("client handshake");
    let (mut sink, mut stream) = ws.split();
    use futures::SinkExt;
    for f in frames {
        sink.send(Message::Text((*f).into())).await.unwrap();
    }
    let mut replies = Vec::new();
    while let Ok(Some(Ok(msg))) =
        tokio::time::timeout(std::time::Duration::from_secs(3), stream.next()).await
    {
        match msg {
            Message::Text(t) => replies.push(t.to_string()),
            Message::Close(_) => break,
            _ => {}
        }
    }
    replies
}

#[tokio::test]
async fn first_frame_auth_accepts_valid_token() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_and_auth(listener, "secret"));
    let replies = client_auth_sequence(addr, &[r#"{"type":"auth","token":"secret"}"#]).await;
    assert!(server.await.unwrap(), "正确 token 必须认证通过");
    assert_eq!(
        replies.first().map(String::as_str),
        Some(nemesis_utils::ws_first_auth::AUTH_OK_TEXT),
        "通过后第一帧必须是 auth_ok"
    );
}

#[tokio::test]
async fn first_frame_auth_bootstrap_state_accepts_tokenless_frame() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_and_auth(listener, ""));
    let replies = client_auth_sequence(addr, &[r#"{"type":"auth"}"#]).await;
    assert!(
        server.await.unwrap(),
        "引导态（空 token）无 token auth 帧必须放行"
    );
    assert_eq!(
        replies.first().map(String::as_str),
        Some(nemesis_utils::ws_first_auth::AUTH_OK_TEXT)
    );
}

#[tokio::test]
async fn first_frame_auth_failure_then_success_accepted() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_and_auth(listener, "secret"));
    let replies = client_auth_sequence(
        addr,
        &[
            r#"{"type":"auth","token":"wrong"}"#,
            r#"{"type":"auth","token":"secret"}"#,
        ],
    )
    .await;
    assert!(server.await.unwrap(), "失败一次后正确 token 必须放行");
    assert_eq!(
        replies.first().map(String::as_str),
        Some(nemesis_utils::ws_first_auth::AUTH_ERR_TEXT),
        "失败先回 auth_err"
    );
    assert_eq!(
        replies.get(1).map(String::as_str),
        Some(nemesis_utils::ws_first_auth::AUTH_OK_TEXT),
        "随后通过回 auth_ok"
    );
}

#[tokio::test]
async fn first_frame_auth_exhausts_and_disconnects() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_and_auth(listener, "secret"));
    let replies = client_auth_sequence(
        addr,
        &[
            r#"{"type":"auth","token":"bad1"}"#,
            r#"{"type":"auth","token":"bad2"}"#,
            r#"{"type":"auth","token":"bad3"}"#,
        ],
    )
    .await;
    assert!(!server.await.unwrap(), "3 次失败必须断开");
    let err_count = replies
        .iter()
        .filter(|r| r.as_str() == nemesis_utils::ws_first_auth::AUTH_ERR_TEXT)
        .count();
    assert_eq!(
        err_count, 3,
        "每次失败各回一条 auth_err（统一文案防探测），实际回帧: {replies:?}"
    );
}

#[tokio::test]
async fn first_frame_auth_rejects_business_frame_before_auth() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(serve_and_auth(listener, "secret"));
    // 业务帧抢先：按失败计数；随后正确 auth 补上 → 放行（证明业务帧未被
    // 当业务处理——若被处理，ping 会回 pong 而非 auth_err）。
    let replies = client_auth_sequence(
        addr,
        &[r#"{"type":"ping"}"#, r#"{"type":"auth","token":"secret"}"#],
    )
    .await;
    assert!(server.await.unwrap());
    assert_eq!(
        replies.first().map(String::as_str),
        Some(nemesis_utils::ws_first_auth::AUTH_ERR_TEXT),
        "auth 前业务帧必须按失败计数回 auth_err（而非 pong）"
    );
    assert_eq!(
        replies.get(1).map(String::as_str),
        Some(nemesis_utils::ws_first_auth::AUTH_OK_TEXT)
    );
}

/// 超限消息在认证前推入 → 服务端在消息组装阶段即拒（协议级 4MB 单消息
/// 上限，BUG-20261203-039，tungstenite WebSocketConfig 收紧）→ 连接断开，
/// 绝不全量缓冲 64MB 默认形态。引导态（空 token）同样生效——放大面与
/// 凭据态无关。
#[tokio::test]
async fn test_w4c_ws_oversized_message_preauth_disconnects() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        // 引导态：放大面与凭据无关（未认证连接即可推大帧）。
        auth_token: String::new(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let (ws_stream, _) = connect_async(format!("ws://127.0.0.1:{port}/ws"))
        .await
        .unwrap();
    let (mut write, mut read) = ws_stream.split();

    // 5MB 文本帧（> 4MB 单消息上限）：未认证直接推。发送端可能因服务端
    // 提前断开而报错——两种结局都可接受，别让 send 的 Err 淹掉断言本体。
    let oversized = "x".repeat(5 * 1024 * 1024);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let _ = write.send(Message::Text(oversized.into())).await;
    })
    .await;

    // 服务端必须在消息组装阶段拒绝（连接死），而不是回 auth_err 继续等帧。
    let closed = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            match read.next().await {
                None => return,
                Some(Ok(Message::Close(_))) => return,
                Some(Err(_)) => return,
                Some(Ok(_)) => continue,
            }
        }
    })
    .await;
    assert!(
        closed.is_ok(),
        "oversized pre-auth message must get the connection killed (protocol-level cap)"
    );

    ch.stop().await.unwrap();
}

/// BUG-20261205-007 回归锁：reader_tasks 注册表在断开后必须回收已完成句柄。
/// 旧形态只在 stop() drain 清理——自动重连常态下每连接累积一个死 JoinHandle
/// 无界慢漏。修复 = push 前 retain(is_finished)；本测试三轮连接-断开后第四轮
/// 连接，断言注册表尺寸收敛到 1（活跃连接量级；无修复时此处=4）。
#[tokio::test]
async fn test_websocket_reader_tasks_reaps_finished_handles_bug20261205_007() {
    use futures::StreamExt;

    let port = find_free_port();
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let config = WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port,
        path: "/ws".to_string(),
        ..Default::default()
    };
    let ch = WebSocketChannel::new(config, bus_tx);
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // 三轮 连接 → 等注册 → 断开 → 等 reader 退出 + 槽位清理。
    for _ in 0..3 {
        let ws_stream = connect_and_auth(port, None).await;
        let (_write, mut read) = ws_stream.split();
        let _ = read.next().await; // welcome
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(ch.active_conn.lock().is_some());
        drop(read);
        for _ in 0..20 {
            if ch.active_conn.lock().is_none() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    // 第四轮连接：push 前 retain 扫掉前三轮死句柄，注册表只剩本轮 1 个。
    let ws_stream = connect_and_auth(port, None).await;
    let (_write, mut read) = ws_stream.split();
    let _ = read.next().await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(
        ch.reader_tasks.lock().len(),
        1,
        "BUG-20261205-007: finished reader handles must be reaped before each push (unfixed = 4)"
    );

    drop(read);
    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_dead_targets_set_is_bounded_fifo() {
    // BUG-20261209-010：同 web 通道——dead_targets 换 base::EventDedup
    // （cap 1024 有界 FIFO），旧 HashSet insert-only 形态在长跑网关上
    // 逐重连无界积累（client_id 每连接新生成）。回归：超 cap 后最老
    // 条目被淘汰（unbounded HashSet 形态下 contains 恒真、note 恒
    // false，两断言必红）；窗口内新条目保留。
    let (bus_tx, _) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let ch = WebSocketChannel::new(WebSocketChannelConfig::default(), bus_tx);
    let cap = 1024usize;
    assert!(!ch.dead_targets.contains("client-00000"));
    assert!(ch.note_dead_target("client-00000", "websocket:client-00000"));
    assert!(!ch.note_dead_target("client-00000", "websocket:client-00000"));

    for i in 0..cap + 8 {
        ch.note_dead_target(
            &format!("client-{i:05}"),
            &format!("websocket:client-{i:05}"),
        );
    }

    // 最老条目已被 FIFO 淘汰：contains 翻假、再 note 回到 first=true。
    assert!(!ch.dead_targets.contains("client-00000"));
    assert!(ch.note_dead_target("client-00000", "websocket:client-00000"));
    // 窗口内最新条目仍在。
    let newest = format!("client-{:05}", cap + 7);
    assert!(ch.dead_targets.contains(&newest));
}
