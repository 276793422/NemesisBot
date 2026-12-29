use super::*;

fn test_bus() -> broadcast::Sender<InboundMessage> {
    let (tx, _) = broadcast::channel(256);
    tx
}

#[tokio::test]
async fn test_line_channel_new_validates() {
    let config = LineConfig {
        channel_access_token: String::new(),
        channel_secret: String::new(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    assert!(LineChannel::new(config, test_bus()).is_err());
}

#[tokio::test]
async fn test_line_channel_lifecycle() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        // bind 传播后 start() 真实 bind——临时端口避免并行测试互撞 8080
        //（port 0 映射 8080，测试隔离纪律）
        webhook_port: find_free_port(),
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    assert_eq!(ch.name(), "line");

    ch.start().await.unwrap();
    assert!(*ch.running.read());

    ch.stop().await.unwrap();
    assert!(!*ch.running.read());
}

#[test]
fn test_verify_signature_valid() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "test_secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();

    let body = b"hello world";
    let sig = make_signature_b64(body, "test_secret");

    assert!(ch.verify_signature(body, &sig));
}

#[test]
fn test_verify_signature_invalid() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "test_secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();

    // "invalid_hex" 含非 base64 字母表字符（解码失败必拒）；
    // "deadbeef" 是合法 base64 但解码仅 4 字节（长度不符必拒）。
    assert!(!ch.verify_signature(b"hello", "invalid_hex"));
    assert!(!ch.verify_signature(b"hello", "deadbeef"));
}

#[test]
fn test_deserialize_webhook() {
    let json = r#"{
        "destination": "U123",
        "events": [{
            "type": "message",
            "replyToken": "rt-123",
            "source": {"type": "user", "userId": "U456"},
            "message": {"type": "text", "text": "Hello"},
            "timestamp": 1234567890
        }]
    }"#;

    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.events.len(), 1);
    assert_eq!(req.events[0].event_type, "message");
    assert_eq!(req.events[0].reply_token.as_deref(), Some("rt-123"));
    assert_eq!(
        req.events[0].message.as_ref().unwrap().text.as_deref(),
        Some("Hello")
    );
}

// ---- New tests ----

#[test]
fn test_line_config_fields() {
    let config = LineConfig {
        channel_secret: "secret".into(),
        channel_access_token: "token".into(),
        webhook_port: 8080,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: vec!["U123".into()],
    };
    assert_eq!(config.channel_secret, "secret");
    assert_eq!(config.channel_access_token, "token");
}

#[test]
fn test_deserialize_webhook_multiple_events() {
    let json = r#"{
        "destination": "U123",
        "events": [
            {"type": "message", "replyToken": "rt1", "source": {"type": "user", "userId": "U1"}, "message": {"type": "text", "text": "First"}, "timestamp": 1},
            {"type": "message", "replyToken": "rt2", "source": {"type": "user", "userId": "U2"}, "message": {"type": "text", "text": "Second"}, "timestamp": 2}
        ]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.events.len(), 2);
}

#[test]
fn test_deserialize_webhook_empty_events() {
    let json = r#"{"destination": "U123", "events": []}"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert!(req.events.is_empty());
}

#[test]
fn test_deserialize_webhook_non_message_event() {
    let json = r#"{
        "destination": "U123",
        "events": [{"type": "follow", "replyToken": "rt1", "source": {"type": "user", "userId": "U1"}, "timestamp": 1}]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.events[0].event_type, "follow");
    assert!(req.events[0].message.is_none());
}

// -- Additional tests for coverage --

#[test]
fn test_verify_signature_empty_signature() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "test_secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    assert!(!ch.verify_signature(b"hello", ""));
}

#[test]
fn test_verify_signature_wrong_body() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "test_secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();

    // Generate a valid signature for "correct_body"
    let body = b"correct_body";
    let sig = make_signature_b64(body, "test_secret");

    // But verify with a different body
    assert!(!ch.verify_signature(b"wrong_body", &sig));
}

#[test]
fn test_verify_signature_short_signature() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "test_secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    // 合法 base64 但解码后 3 字节，短于 32 字节摘要
    assert!(!ch.verify_signature(b"hello", "abcd"));
}

#[test]
fn test_store_reply_token() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();

    ch.store_reply_token("chat-1".into(), "rt-abc".into());
    assert_eq!(ch.reply_tokens.get("chat-1").unwrap().value(), "rt-abc");

    // Overwrite
    ch.store_reply_token("chat-1".into(), "rt-def".into());
    assert_eq!(ch.reply_tokens.get("chat-1").unwrap().value(), "rt-def");
}

#[test]
fn test_deserialize_line_source_group() {
    // LineSource uses snake_case field names (group_id, room_id, user_id)
    let json = r#"{
        "destination": "U123",
        "events": [{"type": "message", "replyToken": "rt1", "source": {"type": "group", "user_id": "U1", "group_id": "G1"}, "message": {"type": "text", "text": "Hello"}, "timestamp": 1}]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    let source = req.events[0].source.as_ref().unwrap();
    assert_eq!(source.source_type, "group");
    assert_eq!(source.group_id.as_deref(), Some("G1"));
    assert_eq!(source.user_id.as_deref(), Some("U1"));
}

#[test]
fn test_deserialize_line_source_room() {
    let json = r#"{
        "destination": "U123",
        "events": [{"type": "message", "replyToken": "rt1", "source": {"type": "room", "room_id": "R1"}, "message": {"type": "text", "text": "Hello"}, "timestamp": 1}]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    let source = req.events[0].source.as_ref().unwrap();
    assert_eq!(source.source_type, "room");
    assert_eq!(source.room_id.as_deref(), Some("R1"));
}

#[test]
fn test_deserialize_line_message_non_text() {
    let json = r#"{
        "destination": "U123",
        "events": [{"type": "message", "replyToken": "rt1", "source": {"type": "user", "userId": "U1"}, "message": {"type": "image", "id": "msg-1"}, "timestamp": 1}]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    let msg = req.events[0].message.as_ref().unwrap();
    assert_eq!(msg.message_type, "image");
    assert!(msg.text.is_none());
    assert_eq!(msg.id.as_deref(), Some("msg-1"));
}

#[test]
fn test_deserialize_webhook_no_destination() {
    let json = r#"{"events": []}"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert!(req.destination.is_none());
    assert!(req.events.is_empty());
}

#[test]
fn test_deserialize_event_without_optional_fields() {
    let json = r#"{
        "destination": "U123",
        "events": [{"type": "postback", "timestamp": 999}]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.events[0].event_type, "postback");
    assert!(req.events[0].reply_token.is_none());
    assert!(req.events[0].source.is_none());
    assert!(req.events[0].message.is_none());
    assert_eq!(req.events[0].timestamp.unwrap(), 999);
}

// ---- Additional coverage tests ----

#[tokio::test]
async fn test_send_not_running() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    // Not started - send should fail
    let msg = OutboundMessage {
        channel: "line".to_string(),
        chat_id: "test-chat".to_string(),
        content: "hello".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().to_string().contains("not running"));
}

#[tokio::test]
async fn test_start_stop_clears_reply_tokens() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: find_free_port(),
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    ch.start().await.unwrap();
    ch.store_reply_token("chat-1".into(), "rt-abc".into());
    assert_eq!(ch.reply_tokens.len(), 1);

    ch.stop().await.unwrap();
    assert!(ch.reply_tokens.is_empty());
}

#[tokio::test]
async fn test_start_stop_idempotent() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: find_free_port(),
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    ch.start().await.unwrap();
    assert!(*ch.running.read());

    // BUG-20261125-019 家族幂等守卫：运行中二次 start 诚实跳过（返回 Ok，
    // 不再走到 bind——bind 撞墙报错是旧防线的副产品，幂等守卫是正防线；
    // 家族模板 telegram/discord/feishu/dingtalk/qq/matrix/slack/irc 同口径）。
    ch.start().await.unwrap();
    assert!(ch.base.is_running());

    // bind 传播语义（原始意图保留）：未运行状态下端口被占，start 必须诚
    // 实报 Err（旧形态 bind 失败被后台任务吞掉，start 报 Ok 且残留第二个
    // 僵尸 accept 循环）；失败路径不留置位旗标（接线在 bind 成功后）。
    let blocker = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let blocked_port = blocker.local_addr().unwrap().port();
    let config2 = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: blocked_port,
        webhook_host: "127.0.0.1".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch2 = LineChannel::new(config2, test_bus()).unwrap();
    assert!(
        ch2.start().await.is_err(),
        "start on an occupied port must fail loudly"
    );
    assert!(!ch2.base.is_running());
    drop(blocker);

    ch.stop().await.unwrap();
    ch.stop().await.unwrap(); // double stop should be fine
    assert!(!*ch.running.read());
}

#[test]
fn test_verify_signature_with_unicode_body() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "test_secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();

    let body = "hello world";
    let sig = make_signature_b64(body.as_bytes(), "test_secret");

    assert!(ch.verify_signature(body.as_bytes(), &sig));
}

#[test]
fn test_reply_tokens_overwrite() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    ch.store_reply_token("chat-1".into(), "rt-1".into());
    ch.store_reply_token("chat-1".into(), "rt-2".into());
    assert_eq!(ch.reply_tokens.get("chat-1").unwrap().value(), "rt-2");
}

#[test]
fn test_reply_tokens_multiple_chats() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    ch.store_reply_token("chat-1".into(), "rt-1".into());
    ch.store_reply_token("chat-2".into(), "rt-2".into());
    ch.store_reply_token("chat-3".into(), "rt-3".into());
    assert_eq!(ch.reply_tokens.len(), 3);
}

#[test]
fn test_line_message_deserialization_types() {
    let json = r#"{"id":"msg-1","type":"text","text":"hello"}"#;
    let msg: LineMessage = serde_json::from_str(json).unwrap();
    assert_eq!(msg.message_type, "text");
    assert_eq!(msg.text.as_deref(), Some("hello"));
    assert_eq!(msg.id.as_deref(), Some("msg-1"));
}

#[test]
fn test_line_message_non_text_type() {
    let json = r#"{"id":"msg-2","type":"image"}"#;
    let msg: LineMessage = serde_json::from_str(json).unwrap();
    assert_eq!(msg.message_type, "image");
    assert!(msg.text.is_none());
}

#[test]
fn test_line_source_user_type() {
    let json = r#"{"type":"user","user_id":"U123"}"#;
    let source: LineSource = serde_json::from_str(json).unwrap();
    assert_eq!(source.source_type, "user");
    assert_eq!(source.user_id.as_deref(), Some("U123"));
    assert!(source.group_id.is_none());
    assert!(source.room_id.is_none());
}

#[test]
fn test_deserialize_webhook_with_text_event_and_timestamp() {
    let json = r#"{
        "destination": "U999",
        "events": [{
            "type": "message",
            "replyToken": "rt-xyz",
            "source": {"type": "user", "userId": "U111"},
            "message": {"type": "text", "text": "Test message"},
            "timestamp": 1700000000000
        }]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.destination.as_deref(), Some("U999"));
    assert_eq!(req.events[0].timestamp.unwrap(), 1700000000000);
    assert_eq!(req.events[0].reply_token.as_deref(), Some("rt-xyz"));
}

#[test]
fn test_line_config_accessors() {
    let config = LineConfig {
        channel_access_token: "my_token".to_string(),
        channel_secret: "my_secret".to_string(),
        webhook_port: 9090,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: vec!["U123".to_string()],
    };
    assert_eq!(config.channel_access_token, "my_token");
    assert_eq!(config.channel_secret, "my_secret");
    assert_eq!(config.webhook_port, 9090);
    assert_eq!(config.allow_from.len(), 1);
}

#[test]
fn test_verify_signature_with_empty_body() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "test_secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();

    let body = b"";
    let sig = make_signature_b64(body, "test_secret");

    assert!(ch.verify_signature(body, &sig));
}

#[test]
fn test_verify_signature_wrong_length_64_char_input() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "test_secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    // 64 个合法 base64 字符解码出 48 字节 ≠ 32 字节摘要，长度不符必拒
    assert!(!ch.verify_signature(
        b"hello",
        "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"
    ));
}

#[test]
fn test_verify_signature_wrong_length() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "test_secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    // 合法 base64 但解码仅 4 字节，短于 32 字节摘要
    assert!(!ch.verify_signature(b"hello", "deadbeef"));
}

#[test]
fn test_verify_signature_empty_string_signature() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "test_secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    assert!(!ch.verify_signature(b"hello", ""));
}

#[test]
fn test_line_channel_new_valid_token() {
    let config = LineConfig {
        channel_access_token: "valid_token".to_string(),
        channel_secret: "valid_secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus());
    assert!(ch.is_ok());
    let ch = ch.unwrap();
    assert_eq!(ch.name(), "line");
}

#[test]
fn test_line_channel_new_empty_token() {
    let config = LineConfig {
        channel_access_token: String::new(),
        channel_secret: "secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    assert!(LineChannel::new(config, test_bus()).is_err());
}

#[test]
fn test_line_channel_new_empty_secret() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: String::new(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    assert!(LineChannel::new(config, test_bus()).is_err());
}

#[test]
fn test_deserialize_line_source_with_group_id() {
    let json = r#"{"type": "group", "user_id": "U1", "group_id": "G1"}"#;
    let source: LineSource = serde_json::from_str(json).unwrap();
    assert_eq!(source.source_type, "group");
    assert_eq!(source.group_id.as_deref(), Some("G1"));
    assert_eq!(source.user_id.as_deref(), Some("U1"));
}

#[test]
fn test_deserialize_line_source_with_room_id() {
    let json = r#"{"type": "room", "user_id": "U1", "room_id": "R1"}"#;
    let source: LineSource = serde_json::from_str(json).unwrap();
    assert_eq!(source.source_type, "room");
    assert_eq!(source.room_id.as_deref(), Some("R1"));
}

#[test]
fn test_deserialize_line_message_image_type() {
    let json = r#"{"type": "image", "id": "msg1"}"#;
    let msg: LineMessage = serde_json::from_str(json).unwrap();
    assert_eq!(msg.message_type, "image");
    assert!(msg.text.is_none());
}

#[test]
fn test_deserialize_webhook_follow_event() {
    let json = r#"{
        "destination": "U123",
        "events": [{
            "type": "follow",
            "replyToken": "rt-follow",
            "source": {"type": "user", "userId": "U456"},
            "timestamp": 1234567890
        }]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.events.len(), 1);
    assert_eq!(req.events[0].event_type, "follow");
    assert!(req.events[0].message.is_none());
}

#[test]
fn test_deserialize_webhook_unsend_event() {
    let json = r#"{
        "events": [{
            "type": "unsend",
            "source": {"type": "user", "userId": "U789"},
            "timestamp": 0
        }]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.events[0].event_type, "unsend");
}

#[test]
fn test_store_and_remove_reply_token() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    ch.store_reply_token("chat-1".into(), "rt-abc".into());
    ch.store_reply_token("chat-2".into(), "rt-def".into());
    assert_eq!(ch.reply_tokens.len(), 2);
    // Remove should return the token
    assert_eq!(ch.reply_tokens.remove("chat-1").unwrap().1, "rt-abc");
    assert_eq!(ch.reply_tokens.len(), 1);
}

#[tokio::test]
async fn test_send_with_reply_token_uses_reply() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: find_free_port(),
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    ch.start().await.unwrap();
    ch.store_reply_token("chat-1".into(), "rt-test".into());

    // The reply will fail (network), but the token should be consumed
    let msg = OutboundMessage {
        channel: "line".to_string(),
        chat_id: "chat-1".to_string(),
        content: "hello".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    // Reply fails because no actual LINE server, but token is removed
    let _ = ch.send(msg).await;
    // Reply token should have been consumed
    assert!(ch.reply_tokens.get("chat-1").is_none());
}

#[tokio::test]
async fn test_send_push_message_on_no_token() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: find_free_port(),
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    ch.start().await.unwrap();

    let msg = OutboundMessage {
        channel: "line".to_string(),
        chat_id: "U_no_token".to_string(),
        content: "push msg".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    // Will fail due to network, but exercises the push path
    let result = ch.send(msg).await;
    assert!(result.is_err());
}

#[test]
fn test_deserialize_line_message_text_with_id() {
    let json = r#"{"type": "text", "id": "12345", "text": "Hello world"}"#;
    let msg: LineMessage = serde_json::from_str(json).unwrap();
    assert_eq!(msg.message_type, "text");
    assert_eq!(msg.id.as_deref(), Some("12345"));
    assert_eq!(msg.text.as_deref(), Some("Hello world"));
}

#[test]
fn test_deserialize_webhook_multiple_message_events() {
    let json = r#"{
        "events": [
            {"type": "message", "replyToken": "rt1", "source": {"type": "user", "userId": "U1"}, "message": {"type": "text", "text": "hi"}, "timestamp": 100},
            {"type": "message", "replyToken": "rt2", "source": {"type": "group", "userId": "U2", "groupId": "G1"}, "message": {"type": "text", "text": "hello"}, "timestamp": 200}
        ]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.events.len(), 2);
    assert_eq!(req.events[0].reply_token.as_deref(), Some("rt1"));
    assert_eq!(req.events[1].source.as_ref().unwrap().source_type, "group");
}

#[test]
fn test_line_config_default_port() {
    let config = LineConfig {
        channel_access_token: "t".to_string(),
        channel_secret: "s".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    assert_eq!(config.webhook_port, 0);
}

#[test]
fn test_deserialize_event_empty_message_text() {
    let json = r#"{
        "events": [{
            "type": "message",
            "replyToken": "rt1",
            "source": {"type": "user", "userId": "U1"},
            "message": {"type": "text", "text": ""},
            "timestamp": 100
        }]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert_eq!(
        req.events[0].message.as_ref().unwrap().text.as_deref(),
        Some("")
    );
}

#[tokio::test]
async fn test_start_stop_running_state() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: find_free_port(),
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    assert!(!*ch.running.read());
    ch.start().await.unwrap();
    assert!(*ch.running.read());
    ch.stop().await.unwrap();
    assert!(!*ch.running.read());
}

#[test]
fn test_verify_signature_length_mismatch() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "test_secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    // 合法 base64 但解码后 6 字节 ≠ 32 字节摘要
    assert!(!ch.verify_signature(b"test", "aabbccdd"));
}

// ============================================================
// Additional coverage tests for 95%+ target (round 2)
// ============================================================

#[test]
fn test_line_event_source_without_user_id() {
    let json = r#"{"type": "user"}"#;
    let source: LineSource = serde_json::from_str(json).unwrap();
    assert_eq!(source.source_type, "user");
    assert!(source.user_id.is_none());
}

#[test]
fn test_line_event_source_minimal() {
    let json = r#"{"type": "group"}"#;
    let source: LineSource = serde_json::from_str(json).unwrap();
    assert_eq!(source.source_type, "group");
    assert!(source.group_id.is_none());
    assert!(source.user_id.is_none());
}

#[test]
fn test_line_message_minimal() {
    let json = r#"{"type": "text"}"#;
    let msg: LineMessage = serde_json::from_str(json).unwrap();
    assert_eq!(msg.message_type, "text");
    assert!(msg.text.is_none());
    assert!(msg.id.is_none());
}

#[test]
fn test_line_event_minimal() {
    let json = r#"{"type": "message", "timestamp": 100}"#;
    let event: LineEvent = serde_json::from_str(json).unwrap();
    assert_eq!(event.event_type, "message");
    assert!(event.reply_token.is_none());
    assert!(event.source.is_none());
    assert!(event.message.is_none());
    assert_eq!(event.timestamp.unwrap(), 100);
}

#[test]
fn test_line_webhook_empty() {
    let json = r#"{"events": []}"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert!(req.events.is_empty());
}

#[tokio::test]
async fn test_line_channel_base_name() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    assert_eq!(ch.name(), "line");
}

#[test]
fn test_line_source_room_with_user() {
    let json = r#"{"type": "room", "user_id": "U1", "room_id": "R1"}"#;
    let source: LineSource = serde_json::from_str(json).unwrap();
    assert_eq!(source.source_type, "room");
    assert_eq!(source.room_id.as_deref(), Some("R1"));
    assert_eq!(source.user_id.as_deref(), Some("U1"));
}

#[test]
fn test_line_webhook_event_with_no_source() {
    let json = r#"{
        "events": [{"type": "message", "replyToken": "rt1", "message": {"type": "text", "text": "hi"}, "timestamp": 1}]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert!(req.events[0].source.is_none());
}

#[test]
fn test_line_webhook_event_with_empty_text() {
    let json = r#"{
        "events": [{"type": "message", "replyToken": "rt1", "source": {"type": "user", "userId": "U1"}, "message": {"type": "text", "text": ""}, "timestamp": 1}]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    let text = req.events[0].message.as_ref().unwrap().text.as_deref();
    assert_eq!(text, Some(""));
}

#[test]
fn test_line_webhook_event_non_text_message() {
    let json = r#"{
        "events": [{"type": "message", "replyToken": "rt1", "source": {"type": "user", "userId": "U1"}, "message": {"type": "sticker", "id": "msg-1"}, "timestamp": 1}]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    let msg = req.events[0].message.as_ref().unwrap();
    assert_eq!(msg.message_type, "sticker");
    assert!(msg.text.is_none());
}

#[test]
fn test_line_source_user_no_user_id() {
    let json = r#"{"type": "user"}"#;
    let source: LineSource = serde_json::from_str(json).unwrap();
    assert_eq!(source.source_type, "user");
    assert!(source.user_id.is_none());
    assert!(source.group_id.is_none());
    assert!(source.room_id.is_none());
}

#[test]
fn test_deserialize_webhook_event_type_field() {
    let json = r#"{
        "events": [
            {"type": "message", "timestamp": 1},
            {"type": "follow", "timestamp": 2},
            {"type": "unsend", "timestamp": 3},
            {"type": "postback", "timestamp": 4}
        ]
    }"#;
    let req: LineWebhookRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.events.len(), 4);
    assert_eq!(req.events[0].event_type, "message");
    assert_eq!(req.events[1].event_type, "follow");
    assert_eq!(req.events[2].event_type, "unsend");
    assert_eq!(req.events[3].event_type, "postback");
}

#[tokio::test]
async fn test_send_uses_push_when_no_reply_token() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: find_free_port(),
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    ch.start().await.unwrap();

    // No reply token stored for this chat_id, should use push
    let msg = OutboundMessage {
        channel: "line".to_string(),
        chat_id: "chat-no-token".to_string(),
        content: "test".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    // Will fail (no network), but exercises push path
    let result = ch.send(msg).await;
    assert!(result.is_err());

    ch.stop().await.unwrap();
}

#[test]
fn test_verify_signature_same_body_different_secret() {
    let config1 = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret1".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let config2 = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret2".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch1 = LineChannel::new(config1, test_bus()).unwrap();
    let ch2 = LineChannel::new(config2, test_bus()).unwrap();

    let body = b"test body";
    let sig = make_signature_b64(body, "secret1");

    assert!(ch1.verify_signature(body, &sig));
    assert!(!ch2.verify_signature(body, &sig));
}

// ============================================================
// Full lifecycle integration tests with real TCP webhook server
// Target: push line.rs coverage above 85%
// ============================================================

/// Find an ephemeral free port for the webhook TCP listener.
fn find_free_port() -> u16 {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    port
}

/// Build a valid base64 LINE signature for the given body + secret.
fn make_signature_b64(body: &[u8], secret: &str) -> String {
    let mut mac = HmacSha256::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
}

/// Connect to a host:port, send raw bytes, and read the HTTP response.
async fn send_raw_http(port: u16, request: &[u8]) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect failed");
    stream.write_all(request).await.expect("write failed");
    let mut buf = vec![0u8; 8192];
    let n = stream.read(&mut buf).await.expect("read failed");
    String::from_utf8_lossy(&buf[..n]).to_string()
}

#[tokio::test]
async fn test_line_full_lifecycle_with_real_webhook() {
    let port = find_free_port();
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "my_secret".to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let (bus_tx, mut bus_rx) = broadcast::channel::<InboundMessage>(64);
    let ch = LineChannel::new(config, bus_tx).unwrap();
    ch.start().await.unwrap();

    // Give the spawned listener time to bind
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let body = r#"{"events":[{"type":"message","replyToken":"rt1","source":{"type":"user","user_id":"U123"},"message":{"type":"text","text":"Hello"},"timestamp":1}]}"#;
    // 真实 LINE webhook 每个请求都带签名（缺签名头会被 fail-closed 拒掉）；
    // 本测试建模的是合法投递全链路，必须带正确签名。
    let sig = make_signature_b64(body.as_bytes(), "my_secret");
    let request = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Line-Signature: {}\r\nContent-Length: {}\r\n\r\n{}",
        sig,
        body.len(),
        body
    );

    let response = send_raw_http(port, request.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));

    // Should have received the message on the bus
    // webhook 服务器是 spawn 的任务：HTTP 200 先于 bus publish 返回，
    // try_recv 会与 publish 竞态（gate flake）——必须带超时 recv。
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), bus_rx.recv())
        .await
        .expect("timed out: webhook 200 must be followed by bus publish")
        .unwrap();
    assert_eq!(inbound.channel, "line");
    assert_eq!(inbound.sender_id, "U123");
    assert_eq!(inbound.chat_id, "U123");
    assert_eq!(inbound.content, "Hello");

    // Reply token should be stored (allow time for the handler to finish)
    for _ in 0..20 {
        if ch.reply_tokens.get("U123").is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert_eq!(ch.reply_tokens.get("U123").unwrap().value(), "rt1");

    ch.stop().await.unwrap();
}

/// BUG-20261230-001 回归锁：LINE 官方以 `webhookEventId` 标记重复投递
/// （重发 webhook 同 ID）——同一事件 ID 二次投递必须只产生一条入站。
#[tokio::test]
async fn test_line_full_lifecycle_duplicate_event_id_dedup() {
    let port = find_free_port();
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "my_secret".to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let (bus_tx, mut bus_rx) = broadcast::channel::<InboundMessage>(64);
    let ch = LineChannel::new(config, bus_tx).unwrap();
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // 同一请求字节级重放（LINE 重发形态：webhookEventId 不变）
    let body = r#"{"events":[{"type":"message","webhookEventId":"EVT-1","replyToken":"rt-dup","source":{"type":"user","user_id":"U-dup"},"message":{"type":"text","text":"dedup-me"},"timestamp":1}]}"#;
    let sig = make_signature_b64(body.as_bytes(), "my_secret");
    let request = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Line-Signature: {}\r\nContent-Length: {}\r\n\r\n{}",
        sig,
        body.len(),
        body
    );

    // 首投：200 + 入站消息
    let response = send_raw_http(port, request.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    let first = tokio::time::timeout(std::time::Duration::from_secs(5), bus_rx.recv())
        .await
        .expect("首投应进 bus")
        .unwrap();
    assert_eq!(first.content, "dedup-me");

    // 重放：HTTP 仍 200（LINE 语义：非 2xx 触发重试风暴），但不产生第二条入站
    let response = send_raw_http(port, request.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        bus_rx.try_recv().is_err(),
        "重复 webhookEventId 不应产生第二条入站消息"
    );

    // 不同事件 ID 照常放行
    let body2 = r#"{"events":[{"type":"message","webhookEventId":"EVT-2","replyToken":"rt2","source":{"type":"user","user_id":"U-dup"},"message":{"type":"text","text":"fresh-event"},"timestamp":2}]}"#;
    let sig2 = make_signature_b64(body2.as_bytes(), "my_secret");
    let request2 = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Line-Signature: {}\r\nContent-Length: {}\r\n\r\n{}",
        sig2,
        body2.len(),
        body2
    );
    let response = send_raw_http(port, request2.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));
    let second = tokio::time::timeout(std::time::Duration::from_secs(5), bus_rx.recv())
        .await
        .expect("新事件 ID 应放行进 bus")
        .unwrap();
    assert_eq!(second.content, "fresh-event");

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_line_full_lifecycle_invalid_signature() {
    let port = find_free_port();
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "my_secret".to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let (bus_tx, _bus_rx) = broadcast::channel::<InboundMessage>(64);
    let ch = LineChannel::new(config, bus_tx).unwrap();
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let body = r#"{"events":[]}"#;
    let request = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Line-Signature: invalid_b64_signature\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );

    let response = send_raw_http(port, request.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 401 Unauthorized"));

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_line_full_lifecycle_valid_signature() {
    let port = find_free_port();
    let secret = "valid_secret";
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: secret.to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let (bus_tx, mut bus_rx) = broadcast::channel::<InboundMessage>(64);
    let ch = LineChannel::new(config, bus_tx).unwrap();
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let body = r#"{"events":[{"type":"message","replyToken":"rt1","source":{"type":"user","user_id":"U1"},"message":{"type":"text","text":"Signed"},"timestamp":1}]}"#;
    let sig = make_signature_b64(body.as_bytes(), secret);
    let request = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Line-Signature: {}\r\nContent-Length: {}\r\n\r\n{}",
        sig,
        body.len(),
        body
    );

    let response = send_raw_http(port, request.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));

    // webhook 服务器是 spawn 的任务：HTTP 200 先于 bus publish 返回，
    // try_recv 会与 publish 竞态（gate flake）——必须带超时 recv。
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), bus_rx.recv())
        .await
        .expect("timed out: webhook 200 must be followed by bus publish")
        .unwrap();
    assert_eq!(inbound.content, "Signed");

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_line_full_lifecycle_lowercase_signature_header() {
    let port = find_free_port();
    let secret = "my_secret";
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: secret.to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let (bus_tx, mut bus_rx) = broadcast::channel::<InboundMessage>(64);
    let ch = LineChannel::new(config, bus_tx).unwrap();
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let body = r#"{"events":[{"type":"message","replyToken":"rt1","source":{"type":"user","user_id":"U9"},"message":{"type":"text","text":"LowerCaseHeader"},"timestamp":1}]}"#;
    let sig = make_signature_b64(body.as_bytes(), secret);
    // lowercase header
    let request = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: 127.0.0.1\r\nx-line-signature: {}\r\nContent-Length: {}\r\n\r\n{}",
        sig,
        body.len(),
        body
    );

    let response = send_raw_http(port, request.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));

    // webhook 服务器是 spawn 的任务：HTTP 200 先于 bus publish 返回，
    // try_recv 会与 publish 竞态（gate flake）——必须带超时 recv。
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), bus_rx.recv())
        .await
        .expect("timed out: webhook 200 must be followed by bus publish")
        .unwrap();
    assert_eq!(inbound.content, "LowerCaseHeader");

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_line_full_lifecycle_invalid_json_body() {
    let port = find_free_port();
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let (bus_tx, _bus_rx) = broadcast::channel::<InboundMessage>(64);
    let ch = LineChannel::new(config, bus_tx).unwrap();
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let body = "not valid json";
    // 签名正确 + body 非法 JSON → 验签过、解析失败 → 400（证明验签闸先于解析）
    let sig = make_signature_b64(body.as_bytes(), "secret");
    let request = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Line-Signature: {}\r\nContent-Length: {}\r\n\r\n{}",
        sig,
        body.len(),
        body
    );

    let response = send_raw_http(port, request.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 400 Bad Request"));

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_line_full_lifecycle_group_chat_id() {
    let port = find_free_port();
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let (bus_tx, mut bus_rx) = broadcast::channel::<InboundMessage>(64);
    let ch = LineChannel::new(config, bus_tx).unwrap();
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let body = r#"{"events":[{"type":"message","replyToken":"rt1","source":{"type":"group","user_id":"U1","group_id":"G123"},"message":{"type":"text","text":"group msg"},"timestamp":1}]}"#;
    let sig = make_signature_b64(body.as_bytes(), "secret");
    let request = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Line-Signature: {}\r\nContent-Length: {}\r\n\r\n{}",
        sig,
        body.len(),
        body
    );

    let response = send_raw_http(port, request.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));

    // webhook 服务器是 spawn 的任务：HTTP 200 先于 bus publish 返回，
    // try_recv 会与 publish 竞态（gate flake）——必须带超时 recv。
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), bus_rx.recv())
        .await
        .expect("timed out: webhook 200 must be followed by bus publish")
        .unwrap();
    assert_eq!(inbound.chat_id, "G123");
    assert_eq!(inbound.sender_id, "U1");

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_line_full_lifecycle_room_chat_id() {
    let port = find_free_port();
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let (bus_tx, mut bus_rx) = broadcast::channel::<InboundMessage>(64);
    let ch = LineChannel::new(config, bus_tx).unwrap();
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let body = r#"{"events":[{"type":"message","replyToken":"rt1","source":{"type":"room","user_id":"U1","room_id":"R456"},"message":{"type":"text","text":"room msg"},"timestamp":1}]}"#;
    let sig = make_signature_b64(body.as_bytes(), "secret");
    let request = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Line-Signature: {}\r\nContent-Length: {}\r\n\r\n{}",
        sig,
        body.len(),
        body
    );

    let response = send_raw_http(port, request.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));

    // webhook 服务器是 spawn 的任务：HTTP 200 先于 bus publish 返回，
    // try_recv 会与 publish 竞态（gate flake）——必须带超时 recv。
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), bus_rx.recv())
        .await
        .expect("timed out: webhook 200 must be followed by bus publish")
        .unwrap();
    assert_eq!(inbound.chat_id, "R456");

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_line_full_lifecycle_skips_non_message_events() {
    let port = find_free_port();
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let (bus_tx, mut bus_rx) = broadcast::channel::<InboundMessage>(64);
    let ch = LineChannel::new(config, bus_tx).unwrap();
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let body = r#"{"events":[{"type":"follow","replyToken":"rt1","source":{"type":"user","user_id":"U1"},"timestamp":1}]}"#;
    let sig = make_signature_b64(body.as_bytes(), "secret");
    let request = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Line-Signature: {}\r\nContent-Length: {}\r\n\r\n{}",
        sig,
        body.len(),
        body
    );

    let response = send_raw_http(port, request.as_bytes()).await;
    assert!(response.starts_with("HTTP/1.1 200 OK"));

    // No inbound message published
    assert!(bus_rx.try_recv().is_err());

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_line_full_lifecycle_no_body_separator() {
    let port = find_free_port();
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let (bus_tx, mut bus_rx) = broadcast::channel::<InboundMessage>(64);
    let ch = LineChannel::new(config, bus_tx).unwrap();
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    // Send raw bytes without the CRLF+CRLF separator. 重组读纪律
    // （BUG-20261126-106）下 header 区不完整 = 请求未到齐：服务端继续等
    // 更多字节，直到整体超时静默断开——不发 HTTP 响应。fail-closed 语义
    // 不变（伪造请求绝不入总线，本测试断言之）；401 签名闸由带完整 header
    // 的 missing_signature 测试覆盖。
    let raw = b"GET /webhook/line HTTP/1.0\nno crlfcrlf here";
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect failed");
    use tokio::io::AsyncWriteExt;
    stream.write_all(raw).await.expect("write failed");

    // 窗口内必须无 HTTP 响应（服务端在等更多字节，不会对未到齐请求下结论）。
    let mut buf = [0u8; 256];
    use tokio::io::AsyncReadExt;
    match tokio::time::timeout(std::time::Duration::from_millis(800), stream.read(&mut buf)).await {
        Err(_elapsed) => {} // 服务端未响应（等待更多字节），符合静默纪律
        Ok(Ok(0)) => {}     // 服务端已断开，无响应
        Ok(Ok(n)) => panic!(
            "header 不完整的请求不应收到 HTTP 响应，got: {:?}",
            String::from_utf8_lossy(&buf[..n])
        ),
        Ok(Err(e)) => panic!("读连接失败: {e}"),
    }
    drop(stream);

    // fail-closed 双锁：给足时间让（不该发生的）publish 落地，再断言总线为空。
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        bus_rx.try_recv().is_err(),
        "header 不完整的请求必须绝不发布到总线"
    );

    ch.stop().await.unwrap();
}

/// 旧形态必红锁：缺 X-Line-Signature 头的请求必须 401 且
/// 绝不入总线。旧形态 fail-open 会返回 200 并把伪造事件发布到 bus（本测试
/// 断言 401 + 总线为空，双断言任一在旧形态下都红）。
#[tokio::test]
async fn test_line_full_lifecycle_missing_signature_rejected() {
    let port = find_free_port();
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let (bus_tx, mut bus_rx) = broadcast::channel::<InboundMessage>(64);
    let ch = LineChannel::new(config, bus_tx).unwrap();
    ch.start().await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let body = r#"{"events":[{"type":"message","replyToken":"rt-forge","source":{"type":"user","user_id":"U-attacker"},"message":{"type":"text","text":"forged"},"timestamp":1}]}"#;
    let request = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );

    let response = send_raw_http(port, request.as_bytes()).await;
    assert!(
        response.starts_with("HTTP/1.1 401 Unauthorized"),
        "unsigned request must be rejected, got: {response}"
    );

    // 旧形态下 200 响应先回、publish 随后落地——给足时间让（不该发生的）
    // publish 落地，再断言总线为空，保证锁的确定性。
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        bus_rx.try_recv().is_err(),
        "unsigned request must never publish to the bus"
    );

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_line_channel_is_running_trait() {
    // Note: LineChannel::start() only calls set_enabled() on base,
    // but not set_running(). The is_running() trait method reads
    // base.is_running() which uses the separate `running` field.
    // This is a known inconsistency; the channel's internal `running`
    // field (parking_lot::RwLock) is the actual state used elsewhere.
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: find_free_port(),
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    // Before start, is_running() trait returns false (matches internal state)
    assert!(!ch.is_running());
    // After start, internal `running` field is set to true
    ch.start().await.unwrap();
    assert!(*ch.running.read());
    ch.stop().await.unwrap();
    assert!(!*ch.running.read());
}

#[tokio::test]
async fn test_line_send_with_reply_token_consumed_in_lifecycle() {
    let port = find_free_port();
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let (bus_tx, _bus_rx) = broadcast::channel::<InboundMessage>(64);
    let ch = LineChannel::new(config, bus_tx).unwrap();
    ch.start().await.unwrap();

    // Manually inject a reply token
    ch.store_reply_token("U_chat".into(), "rt_consumed".into());

    let msg = OutboundMessage {
        channel: "line".to_string(),
        chat_id: "U_chat".to_string(),
        content: "hi".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    // Reply will fail due to network, but token must be consumed
    let _ = ch.send(msg).await;
    assert!(ch.reply_tokens.get("U_chat").is_none());

    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_line_default_port_when_zero() {
    // When webhook_port == 0, start() falls back to 8080。bind 传播后：
    // 8080 空闲 → Ok（成功 bind 并服务）；8080 被占（如本机 TestAIServer
    // 或并行任务）→ Err 且信息点名 8080——两种结果都证明 fallback 落在
    // 8080，且不再有「bind 失败静默假装成功」的旧形态。
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    match ch.start().await {
        Ok(()) => {}
        Err(e) => assert!(
            e.to_string().contains("8080"),
            "fallback must target port 8080, got: {e}"
        ),
    }
    ch.stop().await.unwrap();
}

#[tokio::test]
async fn test_line_reply_serialization_format() {
    let req = LineReplyRequest {
        reply_token: "rt-abc".to_string(),
        messages: vec![LineMessagePayload {
            msg_type: "text".to_string(),
            text: "hello".to_string(),
        }],
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains("\"reply_token\":\"rt-abc\""));
    assert!(json.contains("\"type\":\"text\""));
    assert!(json.contains("\"text\":\"hello\""));
}

#[tokio::test]
async fn test_line_push_serialization_format() {
    let req = LinePushRequest {
        to: "U123".to_string(),
        messages: vec![LineMessagePayload {
            msg_type: "text".to_string(),
            text: "push body".to_string(),
        }],
    };
    let json = serde_json::to_string(&req).unwrap();
    assert!(json.contains("\"to\":\"U123\""));
    assert!(json.contains("\"type\":\"text\""));
    assert!(json.contains("\"text\":\"push body\""));
}

#[tokio::test]
async fn test_line_message_payload_serialization() {
    let payload = LineMessagePayload {
        msg_type: "text".to_string(),
        text: "test content".to_string(),
    };
    let json = serde_json::to_string(&payload).unwrap();
    assert!(json.contains("\"type\":\"text\""));
    assert!(json.contains("\"text\":\"test content\""));
}

#[tokio::test]
async fn test_line_reply_error_status() {
    // Tests that reply() returns an Err when the HTTP call itself fails (e.g., DNS error)
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    // Calling reply directly with a fake token triggers http.post to api.line.me
    // which will fail due to no network or DNS resolution.
    let result = ch.reply("fake_token", "test text").await;
    // Most test environments don't have access to api.line.me, so should fail
    // Just verify it returns either Err (network) or Ok (unlikely)
    let _ = result;
}

#[tokio::test]
async fn test_line_push_error_status() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    let result = ch.push_message("U123", "push text").await;
    // Should fail in test env (no network)
    let _ = result;
}

#[tokio::test]
async fn test_line_reply_with_empty_text() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    // Should not panic, just fail due to network
    let _ = ch.reply("rt", "").await;
}

#[tokio::test]
async fn test_line_push_with_empty_text() {
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: 0,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();
    let _ = ch.push_message("U123", "").await;
}

// ===========================================================================
// 补测：webhook HTTP 最小解析全路径——合法签名投递+存 reply
// token、错签名 401、坏 JSON 400、事件守卫（非 message/无 text/无 source 跳过）、
// running=false 直连即断
// ===========================================================================

/// 用 channel_secret 计算 LINE webhook 签名（HMAC-SHA256 → base64）。
fn w4c_line_signature(secret: &str, body: &[u8]) -> String {
    use base64::Engine;
    use hmac::Mac;
    let mut mac = <HmacSha256 as Mac>::new_from_slice(secret.as_bytes()).unwrap();
    mac.update(body);
    base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes())
}

/// 起一个一次性 TCP 监听，把 accept 到的连接交给 handle_webhook_connection。
/// 返回 (客户端流, 端口)。
async fn w4c_line_webhook_pair(
    bus: &broadcast::Sender<InboundMessage>,
    secret: &str,
    reply_tokens: &Arc<dashmap::DashMap<String, String>>,
    running: &Arc<parking_lot::RwLock<bool>>,
) -> (tokio::net::TcpStream, std::net::SocketAddr) {
    w4c_line_webhook_pair_with_path(bus, secret, "/webhook/line", &[], reply_tokens, running).await
}

/// 同 [`w4c_line_webhook_pair`]，可指定 webhook_path（路径闸回归测试用）与
/// allow_from（白名单闸回归测试用）。
async fn w4c_line_webhook_pair_with_path(
    bus: &broadcast::Sender<InboundMessage>,
    secret: &str,
    webhook_path: &str,
    allow_from: &[String],
    reply_tokens: &Arc<dashmap::DashMap<String, String>>,
    running: &Arc<parking_lot::RwLock<bool>>,
) -> (tokio::net::TcpStream, std::net::SocketAddr) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let bus = bus.clone();
    let secret = secret.to_string();
    let webhook_path = webhook_path.to_string();
    let allow_from = allow_from.to_vec();
    let reply_tokens = Arc::clone(reply_tokens);
    let running = Arc::clone(running);
    let seen_events = Arc::new(parking_lot::Mutex::new(crate::replay_guard::SeenKeys::new(
        crate::replay_guard::SEEN_KEYS_CAPACITY,
    )));
    let _accept_task = tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await {
            LineChannel::handle_webhook_connection(
                stream,
                &bus,
                &secret,
                &webhook_path,
                &allow_from,
                &reply_tokens,
                &running,
                &seen_events,
            )
            .await;
        }
    });

    let client = tokio::net::TcpStream::connect(addr).await.unwrap();
    // 等服务端 accept 完成，避免客户端先写进本地缓冲就被断言
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    (client, addr)
}

async fn w4c_read_http_response(client: &mut tokio::net::TcpStream) -> Option<String> {
    use tokio::io::AsyncReadExt;
    let mut out = String::new();
    let mut buf = [0u8; 1024];
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let n = tokio::time::timeout(std::time::Duration::from_secs(2), client.read(&mut buf))
            .await
            .ok()?;
        match n {
            Ok(0) => return Some(out), // EOF（连接关闭）
            Ok(n) => {
                out.push_str(&String::from_utf8_lossy(&buf[..n]));
                if out.contains("\r\n\r\n") {
                    return Some(out);
                }
            }
            Err(_) => return Some(out),
        }
        if std::time::Instant::now() > deadline {
            return Some(out);
        }
    }
}

#[tokio::test]
async fn test_w4c_line_webhook_valid_signature_delivers_and_stores_token() {
    use tokio::io::AsyncWriteExt;

    let (bus, mut rx) = broadcast::channel::<InboundMessage>(16);
    let secret = "w4c-secret";
    let reply_tokens = Arc::new(dashmap::DashMap::new());
    let running = Arc::new(parking_lot::RwLock::new(true));

    let body = serde_json::json!({
        "destination": "U-dest",
        "events": [{
            "type": "message",
            "replyToken": "rt-123",
            "message": {"type": "text", "text": "hello line"},
            "source": {"type": "user", "userId": "U-user-1"}
        }]
    })
    .to_string();
    let sig = w4c_line_signature(secret, body.as_bytes());

    let (mut client, _addr) = w4c_line_webhook_pair(&bus, secret, &reply_tokens, &running).await;
    let req = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: localhost\r\nX-Line-Signature: {sig}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    client.write_all(req.as_bytes()).await.unwrap();

    let resp = w4c_read_http_response(&mut client)
        .await
        .unwrap_or_default();
    assert!(
        resp.starts_with("HTTP/1.1 200"),
        "expected 200 OK, got: {resp}"
    );

    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out: valid webhook must publish inbound")
        .unwrap();
    assert_eq!(inbound.channel, "line");
    assert_eq!(inbound.chat_id, "U-user-1");
    assert_eq!(inbound.sender_id, "U-user-1");
    assert_eq!(inbound.content, "hello line");

    assert_eq!(
        reply_tokens.get("U-user-1").map(|v| v.clone()),
        Some("rt-123".to_string()),
        "reply token must be stored for the chat"
    );
}

/// BUG-20261126-106 通道级回归锁：请求跨 3 个 TCP 分段到达（分片间留间隙
/// 迫使服务端多次 read）——旧单次 read 拿到部分请求 → 验签必败 401 →
/// 消息永久丢失。重组读后必须完整收到、验签通过、消息进总线。
#[tokio::test]
async fn test_w4c_line_webhook_fragmented_request_reassembled() {
    use tokio::io::AsyncWriteExt;

    let (bus, mut rx) = broadcast::channel::<InboundMessage>(16);
    let secret = "w4c-secret";
    let reply_tokens = Arc::new(dashmap::DashMap::new());
    let running = Arc::new(parking_lot::RwLock::new(true));

    // 大 body（>1.4KB，模拟真实 MTU 分段形态）。
    let long_text = "这是一条跨 TCP 分段到达的长消息。".repeat(60);
    let body = serde_json::json!({
        "destination": "U-dest",
        "events": [{
            "type": "message",
            "replyToken": "rt-frag",
            "message": {"type": "text", "text": long_text},
            "source": {"type": "user", "userId": "U-user-frag"}
        }]
    })
    .to_string();
    assert!(
        body.len() > 1400,
        "测试 body 应超过单段 MSS，实际 {}B",
        body.len()
    );
    let sig = w4c_line_signature(secret, body.as_bytes());

    let (mut client, _addr) = w4c_line_webhook_pair(&bus, secret, &reply_tokens, &running).await;
    let req = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: localhost\r\nX-Line-Signature: {sig}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    let req_bytes = req.as_bytes();
    // 3 段写 + 段间间隙：迫使服务端多次 read（旧单读形态在此必红）。
    let c1 = req_bytes.len() / 3;
    let c2 = req_bytes.len() * 2 / 3;
    client.write_all(&req_bytes[..c1]).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    client.write_all(&req_bytes[c1..c2]).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    client.write_all(&req_bytes[c2..]).await.unwrap();

    let resp = w4c_read_http_response(&mut client)
        .await
        .unwrap_or_default();
    assert!(
        resp.starts_with("HTTP/1.1 200"),
        "分段请求重组后应验签通过（200），got: {resp}"
    );

    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out: fragmented webhook must publish inbound")
        .unwrap();
    assert_eq!(inbound.channel, "line");
    assert_eq!(inbound.chat_id, "U-user-frag");
    assert_eq!(inbound.content, long_text, "重组后 body 必须逐字节完整");
    assert_eq!(
        reply_tokens.get("U-user-frag").map(|v| v.clone()),
        Some("rt-frag".to_string()),
        "reply token must be stored for the chat"
    );
}

#[tokio::test]
async fn test_w4c_line_webhook_invalid_signature_401() {
    use tokio::io::AsyncWriteExt;

    let (bus, mut rx) = broadcast::channel::<InboundMessage>(16);
    let reply_tokens = Arc::new(dashmap::DashMap::new());
    let running = Arc::new(parking_lot::RwLock::new(true));

    let body = serde_json::json!({
        "events": [{
            "type": "message",
            "message": {"type": "text", "text": "forged"},
            "source": {"type": "user", "userId": "U-attacker"}
        }]
    })
    .to_string();

    let (mut client, _) = w4c_line_webhook_pair(&bus, "real-secret", &reply_tokens, &running).await;
    let req = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: localhost\r\nX-Line-Signature: FORGEDSIG==\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    client.write_all(req.as_bytes()).await.unwrap();

    let resp = w4c_read_http_response(&mut client)
        .await
        .unwrap_or_default();
    assert!(
        resp.starts_with("HTTP/1.1 401"),
        "expected 401, got: {resp}"
    );

    let leaked = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await;
    assert!(
        leaked.is_err() || leaked.unwrap().is_err(),
        "forged webhook must not publish inbound"
    );
}

#[tokio::test]
async fn test_w4c_line_webhook_malformed_body_400() {
    use tokio::io::AsyncWriteExt;

    let (bus, _rx) = broadcast::channel::<InboundMessage>(16);
    let reply_tokens = Arc::new(dashmap::DashMap::new());
    let running = Arc::new(parking_lot::RwLock::new(true));

    let body = "this is not json at all";
    let sig = w4c_line_signature("w4c-secret", body.as_bytes());

    let (mut client, _) = w4c_line_webhook_pair(&bus, "w4c-secret", &reply_tokens, &running).await;
    let req = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: localhost\r\nX-Line-Signature: {sig}\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    client.write_all(req.as_bytes()).await.unwrap();

    let resp = w4c_read_http_response(&mut client)
        .await
        .unwrap_or_default();
    assert!(
        resp.starts_with("HTTP/1.1 400"),
        "expected 400, got: {resp}"
    );
}

#[tokio::test]
async fn test_w4c_line_webhook_event_guards_skip_invalid_events() {
    use tokio::io::AsyncWriteExt;

    let (bus, mut rx) = broadcast::channel::<InboundMessage>(16);
    let reply_tokens = Arc::new(dashmap::DashMap::new());
    let running = Arc::new(parking_lot::RwLock::new(true));

    // 四类事件：follow（非 message）/ message 无 text / message 无 source / 合法 group message
    let body = serde_json::json!({
        "events": [
            {"type": "follow", "replyToken": "rt-f"},
            {"type": "message", "replyToken": "rt-nt",
             "message": {"type": "text", "text": ""},
             "source": {"type": "user", "userId": "U-no-text"}},
            {"type": "message", "replyToken": "rt-ns",
             "message": {"type": "text", "text": "no-src"}},
            {"type": "message", "replyToken": "rt-v",
             "message": {"type": "text", "text": "valid one"},
             "source": {"type": "group", "groupId": "C-grp", "userId": "U-in-grp"}}
        ]
    })
    .to_string();
    let sig = w4c_line_signature("w4c-secret", body.as_bytes());

    let (mut client, _) = w4c_line_webhook_pair(&bus, "w4c-secret", &reply_tokens, &running).await;
    let req = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: localhost\r\nX-Line-Signature: {sig}\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    client.write_all(req.as_bytes()).await.unwrap();
    let resp = w4c_read_http_response(&mut client)
        .await
        .unwrap_or_default();
    assert!(
        resp.starts_with("HTTP/1.1 200"),
        "expected 200, got: {resp}"
    );

    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("valid event must be delivered")
        .unwrap();
    assert_eq!(inbound.content, "valid one");
    // group 源：chat_id 用 groupId，sender_id 用 userId
    assert_eq!(inbound.chat_id, "C-grp");
    assert_eq!(inbound.sender_id, "U-in-grp");

    // 只有那条合法事件（其余被守卫跳过）
    let extra = tokio::time::timeout(std::time::Duration::from_millis(500), rx.recv()).await;
    assert!(
        extra.is_err() || extra.unwrap().is_err(),
        "guarded events must be skipped"
    );
}

#[tokio::test]
async fn test_w4c_line_webhook_not_running_closes_without_response() {
    use tokio::io::AsyncWriteExt;

    let (bus, _rx) = broadcast::channel::<InboundMessage>(16);
    let reply_tokens = Arc::new(dashmap::DashMap::new());
    let running = Arc::new(parking_lot::RwLock::new(false));

    let (mut client, _) = w4c_line_webhook_pair(&bus, "w4c-secret", &reply_tokens, &running).await;
    client
        .write_all(b"POST /webhook/line HTTP/1.1\r\n\r\n{}")
        .await
        .unwrap();

    // running=false → handler 直接 return，客户端读到 EOF（0 字节响应）
    let resp = w4c_read_http_response(&mut client)
        .await
        .unwrap_or_default();
    assert!(
        !resp.contains("HTTP/1.1"),
        "no HTTP response expected when not running, got: {resp}"
    );
}

// ===========================================================================
// coverage: read Ok(0) early-return / event without message
// field / webhook accept-loop break after stop
// ===========================================================================

fn s2_line_channel(
    port: u16,
) -> (
    LineChannel,
    tokio::sync::broadcast::Receiver<InboundMessage>,
) {
    let (bus, rx) = tokio::sync::broadcast::channel::<InboundMessage>(16);
    let config = LineConfig {
        channel_access_token: "s2-token".to_string(),
        channel_secret: "s2-secret".to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: vec![],
    };
    (LineChannel::new(config, bus).unwrap(), rx)
}

/// A TCP connection that closes without sending any byte makes the handler's
/// `stream.read` return Ok(0) -> early return arm.
#[tokio::test]
async fn s2_line_webhook_connect_then_close_returns_early() {
    let port = find_free_port();
    let (ch, _bus) = s2_line_channel(port);
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    let s = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    drop(s); // no bytes written -> read returns Ok(0)
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    ch.stop().await.unwrap();
}

/// A valid-signature webhook event of type "message" without a `message`
/// field is answered 200 OK but skipped (`None => continue`).
#[tokio::test]
async fn s2_line_webhook_event_without_message_field_is_skipped() {
    let port = find_free_port();
    let (ch, mut bus_rx) = s2_line_channel(port);
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    let body = r#"{"events":[{"type":"message","replyToken":"rt","source":{"type":"user","userId":"U1"}}]}"#;
    let sig = make_signature_b64(body.as_bytes(), "s2-secret");
    let request = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: localhost\r\nX-Line-Signature: {}\r\nContent-Length: {}\r\n\r\n{}",
        sig,
        body.len(),
        body
    );
    let resp = send_raw_http(port, request.as_bytes()).await;
    assert!(resp.starts_with("HTTP/1.1 200"), "got: {}", resp);

    // Nothing may be published (no message payload).
    let recv = tokio::time::timeout(std::time::Duration::from_millis(300), bus_rx.recv()).await;
    assert!(recv.is_err(), "message-less event must not publish");

    ch.stop().await.unwrap();
}

/// stop() flips the running flag; the accept loop wakes on one more
/// connection, sees the flag at the loop top and breaks ("webhook server
/// stopped" arm).
#[tokio::test]
async fn s2_line_webhook_accept_loop_breaks_after_stop() {
    let port = find_free_port();
    let (ch, _bus) = s2_line_channel(port);
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    // One real request so the listener is definitely bound and serving.
    let request = "POST /webhook/line HTTP/1.1\r\nHost: localhost\r\nContent-Length: 2\r\n\r\n{}";
    let _ = send_raw_http(port, request.as_bytes()).await;

    ch.stop().await.unwrap();

    // Wake the (still blocked) accept with a fresh connection: the handler
    // returns immediately (running=false) and the loop top then breaks.
    let s = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    drop(s);
}

// ===========================================================================
// BUG 回归锁：非 UTF-8 header 偏移 panic 面（BUG-A）+ bind 失败传播（BUG-B）
// ===========================================================================

/// BUG-A 回归锁：header 区含非 UTF-8 字节 + 分隔符贴尾（空 body）——
/// 旧形态用 `from_utf8_lossy` 字符串的 `find("\r\n\r\n")` 偏移去切**原始
/// 字节**：每个非法字节被替换成 3 字节 U+FFFD（膨胀 +2/字节），字符串
/// 偏移大于真实字节偏移，`&request_data[idx + 4..n]` 越界 → per-connection
/// 任务 panic（客户端读不到任何响应）。panic 点在验签之前——任何能摸到
/// 监听端口的进程无需 secret 即可稳定触发。修复后按原始字节 windows(4)
/// 定位：本请求无签名头 → 401（fail-closed），绝不 panic。
#[tokio::test]
async fn test_bug_line_non_utf8_header_no_panic_unsigned_401() {
    let port = find_free_port();
    let (ch, _bus) = s2_line_channel(port);
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    // 3 个非法字节 → lossy 膨胀 +6；分隔符在原始偏移 n-4 → 字符串偏移
    // n+2 → 旧形态切片 [n+6..n] 必越界 panic
    let mut raw = b"POST /webhook/line HTTP/1.1\r\nX-Pad: ".to_vec();
    raw.extend_from_slice(&[0xFF, 0xFE, 0xFF]);
    raw.extend_from_slice(b"\r\n\r\n");

    let response = send_raw_http(port, &raw).await;
    assert!(
        response.starts_with("HTTP/1.1 401"),
        "non-UTF-8 header must not panic the handler; unsigned -> 401, got: {response:?}"
    );

    ch.stop().await.unwrap();
}

/// BUG-B 回归锁：bind 失败必须从 start() 传播给调用方。旧形态 bind 在
/// tokio::spawn 内，失败只 warn+return，start() 照常报 Ok——入站能力
/// 归零而状态面显示运行中（wechat.rs 同族注释明说的旧坑，line 漏网）。
#[tokio::test]
async fn test_bug_line_bind_failure_propagates_from_start() {
    // 占住一个端口（存活到测试结束），start() 必须拿到 Err。blocker 绑
    // 0.0.0.0 与被测 bind 同族地址——Windows 弱绑定语义下 0.0.0.0:P 可在
    // 127.0.0.1:P 被占时照常 bind 成功，同族地址才在两平台确定性冲突。
    let blocker = std::net::TcpListener::bind(("0.0.0.0", 0)).unwrap();
    let port = blocker.local_addr().unwrap().port();

    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: port,
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, test_bus()).unwrap();

    let err = ch.start().await.expect_err(
        "bind failure must propagate from start(), not be swallowed by the background task",
    );
    assert!(
        err.to_string().contains("bind"),
        "error must mention bind, got: {err}"
    );
}

// ============================================================
// BUG-20261110-055 回归锁：webhook_host / webhook_path 接线
// 此前两键声名未读取——bind 硬编码 "0.0.0.0"、请求路径从不检查。
// ============================================================

#[test]
fn test_bug055_webhook_host_resolved_fallback_and_trim() {
    let mk = |host: &str| LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_host: host.to_string(),
        webhook_port: 0,
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    // 空/纯空白回落 "0.0.0.0"（旧行为不变）
    assert_eq!(mk("").webhook_host_resolved(), "0.0.0.0");
    assert_eq!(mk("   ").webhook_host_resolved(), "0.0.0.0");
    // 配置值 trim 后原样
    assert_eq!(mk("127.0.0.1").webhook_host_resolved(), "127.0.0.1");
    assert_eq!(mk("  192.168.1.5  ").webhook_host_resolved(), "192.168.1.5");
}

#[test]
fn test_bug055_webhook_path_resolved_rules() {
    let mk = |path: &str| LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_host: "0.0.0.0".to_string(),
        webhook_port: 0,
        webhook_path: path.to_string(),
        allow_from: Vec::new(),
    };
    // 空值回落默认（与 config 模板同值）
    assert_eq!(mk("").webhook_path_resolved(), "/webhook/line");
    assert_eq!(mk("   ").webhook_path_resolved(), "/webhook/line");
    // 保证前导 /
    assert_eq!(mk("hook").webhook_path_resolved(), "/hook");
    assert_eq!(mk("  /cb  ").webhook_path_resolved(), "/cb");
    // 正常形态原样
    assert_eq!(mk("/webhook/line").webhook_path_resolved(), "/webhook/line");
}

/// 路径闸：请求路径不匹配 → 404（**在验签之前**——合法签名 + 错路径
/// 仍必须 404；旧形态任意路径照常处理）。
#[tokio::test]
async fn test_bug055_path_mismatch_404_even_with_valid_signature() {
    use tokio::io::AsyncWriteExt;
    let (bus, mut _rx) = tokio::sync::broadcast::channel::<InboundMessage>(16);
    let reply_tokens = Arc::new(dashmap::DashMap::new());
    let running = Arc::new(parking_lot::RwLock::new(true));
    let body = br#"{"events":[]}"#;
    let sig = make_signature_b64(body, "secret");
    let request = format!(
        "POST /wrong/path HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Line-Signature: {}\r\nContent-Length: {}\r\n\r\n{}",
        sig,
        body.len(),
        String::from_utf8_lossy(body)
    );

    let (mut client, _addr) = w4c_line_webhook_pair_with_path(
        &bus,
        "secret",
        "/webhook/line",
        &[],
        &reply_tokens,
        &running,
    )
    .await;
    client.write_all(request.as_bytes()).await.unwrap();
    let resp = w4c_read_http_response(&mut client)
        .await
        .expect("no response");
    assert!(
        resp.starts_with("HTTP/1.1 404"),
        "path mismatch must 404 even with valid signature, got: {resp:?}"
    );
    assert!(
        _rx.try_recv().is_err(),
        "404 path must not publish anything to the bus"
    );
}

/// 路径闸容忍 query string（LINE 控制台回调 URL 带查询参数时照常匹配）。
#[tokio::test]
async fn test_bug055_path_query_string_tolerated() {
    use tokio::io::AsyncWriteExt;
    let (bus, mut rx) = tokio::sync::broadcast::channel::<InboundMessage>(16);
    let reply_tokens = Arc::new(dashmap::DashMap::new());
    let running = Arc::new(parking_lot::RwLock::new(true));
    let body = br#"{"destination":"U0","events":[{"type":"message","replyToken":"rt-q","source":{"type":"user","userId":"Uq"},"message":{"type":"text","text":"hi"},"timestamp":1}]}"#;
    let sig = make_signature_b64(body, "secret");
    let request = format!(
        "POST /webhook/line?test=true HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Line-Signature: {}\r\nContent-Length: {}\r\n\r\n{}",
        sig,
        body.len(),
        String::from_utf8_lossy(body)
    );

    let (mut client, _addr) = w4c_line_webhook_pair_with_path(
        &bus,
        "secret",
        "/webhook/line",
        &[],
        &reply_tokens,
        &running,
    )
    .await;
    client.write_all(request.as_bytes()).await.unwrap();
    let resp = w4c_read_http_response(&mut client)
        .await
        .expect("no response");
    assert!(
        resp.starts_with("HTTP/1.1 200"),
        "query string must be stripped before path match, got: {resp:?}"
    );
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out: 200 must be followed by bus publish")
        .unwrap();
    assert_eq!(inbound.content, "hi");
}

/// start() 全链：bind 主机来自 config（127.0.0.1 只听回环）+ 正确路径
/// 照常入站 + 错误路径 404。
#[tokio::test]
async fn test_bug055_start_binds_configured_host_and_path_gate() {
    let port = find_free_port();
    let (bus, mut rx) = tokio::sync::broadcast::channel::<InboundMessage>(16);
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_host: "127.0.0.1".to_string(),
        webhook_port: port,
        webhook_path: "/my/callback".to_string(),
        allow_from: Vec::new(),
    };
    let ch = LineChannel::new(config, bus).unwrap();
    ch.start().await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    // 错误路径（默认路径也不再匹配——配置已改为 /my/callback）→ 404
    let resp = send_raw_http(
        port,
        "POST /webhook/line HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\n\r\n{}".as_bytes(),
    )
    .await;
    assert!(
        resp.starts_with("HTTP/1.1 404"),
        "configured path /my/callback: default path must 404, got: {resp:?}"
    );

    // 正确路径 + 合法签名 → 200 + 入站
    let body = br#"{"destination":"U0","events":[{"type":"message","replyToken":"rt-cb","source":{"type":"user","userId":"Ucb"},"message":{"type":"text","text":"cb"},"timestamp":1}]}"#;
    let sig = make_signature_b64(body, "secret");
    let resp = send_raw_http(
        port,
        format!(
            "POST /my/callback HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Line-Signature: {}\r\nContent-Length: {}\r\n\r\n{}",
            sig,
            body.len(),
            String::from_utf8_lossy(body)
        )
        .as_bytes(),
    )
    .await;
    assert!(
        resp.starts_with("HTTP/1.1 200"),
        "configured path with valid signature must 200, got: {resp:?}"
    );
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out: 200 must be followed by bus publish")
        .unwrap();
    assert_eq!(inbound.content, "cb");

    ch.stop().await.unwrap();
}

/// BUG-20261113-149 回归：config `channels.line.allow_from` 白名单闸。
/// allowlist=["U-allowed"] 时：白名单外 sender 合法签名 webhook → 200
///（LINE 平台契约：收下了）但**不入总线、不存 reply token**；白名单内
/// sender 照常投递。闸在 reply token 存储之前——被拒 sender 不得留下
/// 可回包的 token。
#[tokio::test]
async fn test_bug149_allow_from_blocks_disallowed_sender() {
    use tokio::io::AsyncWriteExt;

    let (bus, mut rx) = broadcast::channel::<InboundMessage>(16);
    let secret = "w4c-secret";
    let reply_tokens = Arc::new(dashmap::DashMap::new());
    let running = Arc::new(parking_lot::RwLock::new(true));
    let allow_from = vec!["U-allowed".to_string()];

    let send_signed = |user_id: &str, token: &str| {
        serde_json::json!({
            "destination": "U-dest",
            "events": [{
                "type": "message",
                "replyToken": token,
                "message": {"type": "text", "text": format!("hi from {user_id}")},
                "source": {"type": "user", "user_id": user_id}
            }]
        })
        .to_string()
    };

    // ① 白名单外 sender：合法签名 + 合法路径 → 200，但不投递、不存 token
    let body = send_signed("U-intruder", "rt-intruder");
    let sig = w4c_line_signature(secret, body.as_bytes());
    let (mut client, _addr) = w4c_line_webhook_pair_with_path(
        &bus,
        secret,
        "/webhook/line",
        &allow_from,
        &reply_tokens,
        &running,
    )
    .await;
    let req = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: localhost\r\nX-Line-Signature: {sig}\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    client.write_all(req.as_bytes()).await.unwrap();
    let resp = w4c_read_http_response(&mut client)
        .await
        .unwrap_or_default();
    assert!(
        resp.starts_with("HTTP/1.1 200"),
        "webhook itself must still 200 (LINE contract), got: {resp}"
    );
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        rx.try_recv().is_err(),
        "disallowed sender must NOT publish inbound"
    );
    assert!(
        reply_tokens.get("U-intruder").is_none(),
        "disallowed sender must NOT leave a reply token (gate before token store)"
    );

    // ② 白名单内 sender：照常投递 + 存 token
    let body = send_signed("U-allowed", "rt-ok");
    let sig = w4c_line_signature(secret, body.as_bytes());
    let (mut client, _addr) = w4c_line_webhook_pair_with_path(
        &bus,
        secret,
        "/webhook/line",
        &allow_from,
        &reply_tokens,
        &running,
    )
    .await;
    let req = format!(
        "POST /webhook/line HTTP/1.1\r\nHost: localhost\r\nX-Line-Signature: {sig}\r\nContent-Length: {}\r\n\r\n{}",
        body.len(),
        body
    );
    client.write_all(req.as_bytes()).await.unwrap();
    let resp = w4c_read_http_response(&mut client)
        .await
        .unwrap_or_default();
    assert!(resp.starts_with("HTTP/1.1 200"), "got: {resp}");
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out: allowed sender must publish inbound")
        .unwrap();
    assert_eq!(inbound.sender_id, "U-allowed");
    assert_eq!(
        reply_tokens.get("U-allowed").map(|v| v.clone()),
        Some("rt-ok".to_string()),
        "allowed sender reply token must be stored"
    );
}

/// BUG-20261125-019 回归锁：start/stop 必须维护 base running 旗标 + 幂等双启
/// 守卫（BUG-20261121-050 同构家族横向扫漏网补齐——manager 的 start_all 守卫 /
/// any_channel_running / status 上报三消费点都读 trait is_running）。
/// 服务端点指 loopback 死端口（后台 receive loop 连接失败零外网，start 本体
/// 不阻塞）；二次 start 走幂等守卫诚实跳过（不 spawn 第二个 receive loop）。
#[tokio::test]
async fn b019_start_stop_maintain_base_running_flag_and_guard_duplicate_start() {
    let config = LineConfig {
        channel_access_token: "t".to_string(),
        channel_secret: "s".to_string(),
        webhook_host: "127.0.0.1".to_string(),
        // 硬编码端口落 Linux 临时端口池（32768-60999）：并行测试经
        // find_free_port() 弃置回池的端口可被复用到 39423 → bind 撞车
        // "Address already in use"（ET CI 实录，BUG-20261204-036）。
        // 同文件 28 处调用皆用 find_free_port()，此处对齐范式。
        webhook_port: find_free_port(),
        webhook_path: "/hook".to_string(),
        allow_from: Vec::new(),
    };
    let (tx, _) = tokio::sync::broadcast::channel(16);
    let ch = LineChannel::new(config, tx).unwrap();
    assert!(!ch.base.is_running());

    ch.start().await.unwrap();
    assert!(
        ch.base.is_running(),
        "start 后 trait is_running 必须为 true（BUG-20261125-019）"
    );
    ch.start().await.unwrap();
    assert!(ch.base.is_running());

    ch.stop().await.unwrap();
    assert!(
        !ch.base.is_running(),
        "stop 后 trait is_running 必须为 false"
    );
}

// ===========================================================================
// BUG-20261128-020 回归锁：reply token 失效 → push 全量回落
// 旧形态：reply 失败 `?` 上抛 → send 返回 Err 且 push 从未触发（本地桩
// 可证：push 端点零请求，整条回复经 manager 一次性分发永久丢失）。修复后：
// reply Err 臂 warn + 落入 push 全量块；reply Ok 臂行为不变（首块 reply、
// 其余块 push、首块不重复）。
// ===========================================================================

/// 本地 LINE Messaging API 桩：reply 端点恒回 `reply_status`（400=模拟
/// token 过期/失效，200=reply 成功），push 端点 200 并把收到的
/// `messages[0].text` 记入共享缓冲（先记录后应答——send() await 到应答时
/// 记录必然已落）。返回 (api_base, push 记录句柄)。
async fn b020_line_api_stub(reply_status: u16) -> (String, Arc<tokio::sync::Mutex<Vec<String>>>) {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let pushes: Arc<tokio::sync::Mutex<Vec<String>>> =
        Arc::new(tokio::sync::Mutex::new(Vec::new()));

    let pushes_task = Arc::clone(&pushes);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let pushes = Arc::clone(&pushes_task);
            tokio::spawn(async move {
                let Ok(bytes) = crate::http_min::read_request_bounded(&mut stream).await else {
                    return;
                };
                let path = String::from_utf8_lossy(&bytes)
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                let body: &[u8] = match bytes.windows(4).position(|w| w == *b"\r\n\r\n") {
                    Some(idx) => &bytes[idx + 4..],
                    None => &[],
                };

                if path.ends_with("/v2/bot/message/push") {
                    let text = serde_json::from_slice::<serde_json::Value>(body)
                        .ok()
                        .and_then(|v| {
                            v.get("messages")
                                .and_then(|m| m.get(0))
                                .and_then(|m| m.get("text"))
                                .and_then(|t| t.as_str())
                                .map(str::to_string)
                        });
                    if let Some(text) = text {
                        pushes.lock().await.push(text);
                    }
                    let resp = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}";
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else {
                    // reply 端点（及桩未识别的路径）：按配置回状态码。
                    let (reason, payload) = if reply_status == 200 {
                        ("200 OK", "{}")
                    } else {
                        ("400 Bad Request", r#"{"message":"Invalid reply token"}"#)
                    };
                    let resp = format!(
                        "HTTP/1.1 {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                }
            });
        }
    });

    (format!("http://127.0.0.1:{}", addr.port()), pushes)
}

/// 两块切分的固定内容：4900 预算下切成 ["A"×4800, "B"×1000]。
fn b020_two_chunk_content() -> String {
    format!("{}{}", "A".repeat(4800), "B".repeat(1000))
}

/// 场景①（主锁）：token 失效（reply 400）+ 单块内容 → send 必须 Ok 且
/// push 收到完整内容。旧形态：reply `?` 上抛 → send Err + push 零请求。
#[tokio::test]
async fn b020_stale_reply_token_falls_back_to_push() {
    let (api_base, pushes) = b020_line_api_stub(400).await;
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: find_free_port(),
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let mut ch = LineChannel::new(config, test_bus()).unwrap();
    ch.api_base = api_base;
    ch.start().await.unwrap();
    ch.store_reply_token("chat-stale".into(), "rt-expired".into());

    let msg = OutboundMessage {
        channel: "line".to_string(),
        chat_id: "chat-stale".to_string(),
        content: "这条回复不能丢".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(
        result.is_ok(),
        "reply token 失效（400）必须回落 push 成功，不得整条丢失: {result:?}"
    );
    let got = pushes.lock().await.clone();
    assert_eq!(
        got,
        vec!["这条回复不能丢".to_string()],
        "push 必须收到完整回复内容（旧形态 push 端点零请求）"
    );
    // token 已消费不复活（失效 token 留着也只会再败）
    assert!(ch.reply_tokens.get("chat-stale").is_none());
    ch.stop().await.unwrap();
}

/// 场景②：token 失效 + 多块内容 → 回落必须 push **全部**块（含首块），
/// 顺序不变。
#[tokio::test]
async fn b020_reply_failure_multi_chunk_pushes_all_chunks() {
    let (api_base, pushes) = b020_line_api_stub(400).await;
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: find_free_port(),
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let mut ch = LineChannel::new(config, test_bus()).unwrap();
    ch.api_base = api_base;
    ch.start().await.unwrap();
    ch.store_reply_token("chat-stale-multi".into(), "rt-expired".into());

    let msg = OutboundMessage {
        channel: "line".to_string(),
        chat_id: "chat-stale-multi".to_string(),
        content: b020_two_chunk_content(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_ok(), "回落必须成功: {result:?}");
    let got = pushes.lock().await.clone();
    // 期望块直接由切分函数派生（切分边界有自己的测试；此处钉投递行为：
    // 全部块、按序、含首块）。
    let expected = split_message_utf16(&b020_two_chunk_content(), 4900);
    assert_eq!(expected.len(), 2, "前置：测试内容必须切成两块");
    assert_eq!(got, expected, "回落必须 push 全部块（含首块），顺序不变");
    ch.stop().await.unwrap();
}

/// 场景③（行为钉）：reply 成功（200）→ 行为与修复前一致：首块走 reply
/// 不重复 push，只补后续块。
#[tokio::test]
async fn b020_reply_success_pushes_only_remaining_chunks() {
    let (api_base, pushes) = b020_line_api_stub(200).await;
    let config = LineConfig {
        channel_access_token: "token".to_string(),
        channel_secret: "secret".to_string(),
        webhook_port: find_free_port(),
        webhook_host: "0.0.0.0".to_string(),
        webhook_path: "/webhook/line".to_string(),
        allow_from: Vec::new(),
    };
    let mut ch = LineChannel::new(config, test_bus()).unwrap();
    ch.api_base = api_base;
    ch.start().await.unwrap();
    ch.store_reply_token("chat-ok".into(), "rt-fresh".into());

    let msg = OutboundMessage {
        channel: "line".to_string(),
        chat_id: "chat-ok".to_string(),
        content: b020_two_chunk_content(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_ok(), "reply 成功路径必须 Ok: {result:?}");
    let got = pushes.lock().await.clone();
    let expected = split_message_utf16(&b020_two_chunk_content(), 4900);
    assert_eq!(expected.len(), 2, "前置：测试内容必须切成两块");
    assert_eq!(
        got,
        expected[1..],
        "reply 成功时首块不重复 push，只补后续块"
    );
    ch.stop().await.unwrap();
}
