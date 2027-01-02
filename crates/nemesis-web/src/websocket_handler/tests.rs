use super::*;

#[test]
fn test_handle_chat_send() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hello"}}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw).unwrap();
    assert!(result.is_some());
    let msg = result.unwrap();
    assert_eq!(msg.content, "hello");
    assert_eq!(msg.session_id, "s1");
    assert_eq!(msg.sender_id, "web:s1");
    assert_eq!(msg.chat_id, "web:s1");
}

#[test]
fn test_handle_chat_send_empty_content() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":""}}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("empty"));
}

// BUG-1（二次回归）：纯图片消息合法——content 空但带 media 引用
// 放行；引用解析失败诚实注记进文本（测试环境无该上传文件 → 注记 + media 空）。
#[test]
fn test_handle_chat_send_pure_media_passes() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"","media":[{"id":"no_such_upload_zz.png"}]}}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw).unwrap();
    assert!(result.is_some(), "纯图片消息不应被空 content 检查拒绝");
    let msg = result.unwrap();
    assert!(
        msg.content.contains("[图片未附加:"),
        "无效引用应诚实注记: {:?}",
        msg.content
    );
    assert!(msg.media.is_empty(), "解析失败的引用不应进 media");
}

// BUG-1 反向：空 content + 空 media 数组 = 真空消息，仍拒绝。
#[test]
fn test_handle_chat_send_empty_content_with_empty_media_rejected() {
    let raw =
        br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"","media":[]}}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("empty"));
}

// 四轮盲审补强：真实可解析的上传 id → media 填充解析出的
// 路径（上方 BUG-1 测试只锚定失败臂——注记 + media 空；成功臂必须有测试
// 钉住，防止解析路径回归成「永远注记」）。
// 竞态纪律（env-test-race-lock-pattern）：resolve_media_ref 走 PathManager
// 单例 → 需重定向进程全局 home；持全 crate 共享的 test_home 锁串行 +
// RAII 恢复（模块内私有锁挡不住跨模块竞态）。
#[test]
fn test_handle_chat_send_resolvable_media_id_populates_media() {
    let _guard = crate::test_home::lock_home();
    let dir = tempfile::tempdir().unwrap();
    let old_home = nemesis_path::default_path_manager().home_dir();
    nemesis_path::default_path_manager().set_home_dir(dir.path().to_path_buf());

    // 在重定向后的 uploads 目录里放一张真实 PNG（magic 合法即可，水合在
    // agent 层，这里只验证引用解析）。
    let uploads_dir = nemesis_path::resolve_uploads_dir_in_workspace(
        &nemesis_path::default_path_manager().workspace(),
    );
    std::fs::create_dir_all(&uploads_dir).unwrap();
    let png: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];
    std::fs::write(uploads_dir.join("web_test_ok.png"), png).unwrap();

    let raw = r#"{"type":"message","module":"chat","cmd":"send","data":{"content":"看这张","media":[{"id":"web_test_ok.png"}]}}"#.as_bytes();
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    // RAII 恢复（断言前恢复，避免 panic 污染同进程其它测试）。
    nemesis_path::default_path_manager().set_home_dir(old_home);
    let msg = result.unwrap().expect("带可解析 media 的消息应放行");
    assert!(!msg.content.contains("[图片未附加"), "不应有失败注记");
    assert_eq!(msg.media.len(), 1, "解析成功 → media 填充");
    assert_eq!(msg.media[0].media_type, "image");
    let expected = uploads_dir.join("web_test_ok.png");
    assert_eq!(
        msg.media[0].url,
        expected.to_string_lossy(),
        "media.url = 解析出的落盘路径"
    );
}

// {url} 形态直通（BUG-20261222-017）：media 三形态的第三形态——url 原样
// 进 media（分类与 SSRF 闸真相源在 admission 层 fetch_url_media），不注记
// 不拒绝；此前该形态在此被注记「附件无效或已过期」，documented 的 URL
// 引用预取（T9）在唯一客户端入口成为死路径。纯内存形态，无 FS 依赖。
#[test]
fn test_handle_chat_send_url_media_passes_through() {
    let raw = r#"{"type":"message","module":"chat","cmd":"send","data":{"content":"看这张","media":[{"url":"https://example.com/cat.png"}]}}"#.as_bytes();
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    let msg = result.unwrap().expect("url 形态 media 应放行");
    assert!(
        !msg.content.contains("[图片未附加"),
        "url 直通不应有失败注记: {:?}",
        msg.content
    );
    assert_eq!(msg.media.len(), 1, "url 形态 → media 填充");
    assert_eq!(msg.media[0].media_type, "image");
    assert_eq!(msg.media[0].url, "https://example.com/cat.png");
}

#[test]
fn test_handle_heartbeat_ping() {
    let raw = br#"{"type":"system","module":"heartbeat","cmd":"ping","data":null}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw).unwrap();
    assert!(result.is_none());
}

#[test]
fn test_handle_error_notify() {
    let raw =
        br#"{"type":"system","module":"error","cmd":"notify","data":{"content":"test error"}}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw).unwrap();
    assert!(result.is_none());
}

#[test]
fn test_handle_history_request() {
    let raw = br#"{"type":"message","module":"chat","cmd":"history_request","data":{"request_id":"r1","limit":10}}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw).unwrap();
    assert!(result.is_some());
    let msg = result.unwrap();
    assert_eq!(
        msg.metadata.get("request_type"),
        Some(&"history".to_string())
    );
}

#[test]
fn test_unknown_protocol_type() {
    let raw = br#"{"type":"unknown","module":"test","cmd":"test"}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unknown protocol type"));
}

#[test]
fn test_unknown_chat_cmd() {
    let raw = br#"{"type":"message","module":"chat","cmd":"unknown","data":{}}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unknown chat cmd"));
}

#[test]
fn test_unknown_message_module() {
    let raw = br#"{"type":"message","module":"unknown","cmd":"test","data":{}}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unknown message module"));
}

#[test]
fn test_unknown_system_module() {
    let raw = br#"{"type":"system","module":"unknown","cmd":"test"}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unknown system module"));
}

#[test]
fn test_unknown_heartbeat_cmd() {
    let raw = br#"{"type":"system","module":"heartbeat","cmd":"unknown"}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    assert!(result.is_err());
}

#[test]
fn test_unknown_error_cmd() {
    let raw = br#"{"type":"system","module":"error","cmd":"unknown"}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    assert!(result.is_err());
}

#[test]
fn test_invalid_json() {
    let raw = b"not valid json";
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("invalid protocol message"));
}

#[test]
fn test_build_broadcast() {
    let bytes = build_broadcast_message("assistant", "hi there").unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.msg_type, "message");
    assert_eq!(msg.module, "chat");
    assert_eq!(msg.cmd, "receive");
}

#[test]
fn test_build_pong() {
    let bytes = build_pong().unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.msg_type, "system");
    assert_eq!(msg.module, "heartbeat");
    assert_eq!(msg.cmd, "pong");
}

#[test]
fn test_build_error_message() {
    let bytes = build_error_message("test error");
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.msg_type, "system");
    assert_eq!(msg.module, "error");
    assert_eq!(msg.cmd, "notify");
}

#[test]
fn test_build_broadcast_message_content() {
    let bytes = build_broadcast_message("user", "hello world").unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    let data = msg.data.unwrap();
    assert_eq!(data["role"], "user");
    assert_eq!(data["content"], "hello world");
}

#[test]
fn test_handle_chat_send_with_metadata() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hello"}}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw)
        .unwrap()
        .unwrap();
    assert!(result.metadata.is_empty());
}

#[test]
fn test_handle_chat_send_invalid_data() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":"not an object"}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    assert!(result.is_err());
}

#[test]
fn test_handle_history_request_invalid_data() {
    let raw = br#"{"type":"message","module":"chat","cmd":"history_request","data":"bad"}"#;
    let result = handle_text_message("s1", "web:s1", "web:s1", raw);
    assert!(result.is_err());
}

#[test]
fn test_handle_text_message_preserves_session_info() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"test"}}"#;
    let msg = handle_text_message("my-session", "my-sender", "my-chat", raw)
        .unwrap()
        .unwrap();
    assert_eq!(msg.session_id, "my-session");
    assert_eq!(msg.sender_id, "my-sender");
    assert_eq!(msg.chat_id, "my-chat");
}

#[test]
fn test_handle_chat_send_with_special_characters() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hello <b>world</b> & 'friends'"}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
    let msg = result.unwrap().unwrap();
    assert!(msg.content.contains("<b>world</b>"));
}

#[test]
fn test_handle_chat_send_unicode_content() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"Hello \u4e16\u754c \ud83d\ude00"}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
}

#[test]
fn test_build_broadcast_message_roles() {
    // Test with assistant role
    let bytes = build_broadcast_message("assistant", "response text").unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.data.as_ref().unwrap()["role"], "assistant");

    // Test with user role
    let bytes = build_broadcast_message("user", "user message").unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.data.as_ref().unwrap()["role"], "user");

    // Test with system role
    let bytes = build_broadcast_message("system", "system note").unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.data.as_ref().unwrap()["role"], "system");
}

#[test]
fn test_build_error_message_contains_error_text() {
    let bytes = build_error_message("something went wrong");
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.data.unwrap()["content"], "something went wrong");
}

#[test]
fn test_build_pong_has_empty_data() {
    let bytes = build_pong().unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.data.unwrap(), serde_json::json!({}));
}

#[test]
fn test_handle_text_message_empty_data_chat_send() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    // Missing content field should fail
    assert!(result.is_err());
}

#[test]
fn test_handle_history_request_with_all_fields() {
    let raw = br#"{"type":"message","module":"chat","cmd":"history_request","data":{"request_id":"req-123","limit":50,"before_index":100}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw)
        .unwrap()
        .unwrap();
    assert_eq!(
        result.metadata.get("request_type"),
        Some(&"history".to_string())
    );
    // Content should contain the request data as JSON
    let content: serde_json::Value = serde_json::from_str(&result.content).unwrap();
    assert_eq!(content["request_id"], "req-123");
    assert_eq!(content["limit"], 50);
    assert_eq!(content["before_index"], 100);
}

#[test]
fn test_handle_history_request_minimal_fields() {
    let raw =
        br#"{"type":"message","module":"chat","cmd":"history_request","data":{"request_id":"r1"}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
    let msg = result.unwrap().unwrap();
    let content: serde_json::Value = serde_json::from_str(&msg.content).unwrap();
    assert_eq!(content["request_id"], "r1");
    assert!(content["limit"].is_null());
}

#[test]
fn test_incoming_message_debug() {
    let msg = IncomingMessage {
        session_id: "s1".to_string(),
        sender_id: "web:s1".to_string(),
        chat_id: "web:s1".to_string(),
        content: "hello".to_string(),
        metadata: HashMap::new(),
        voice_playback: None,
        media: Vec::new(),
    };
    let debug_str = format!("{:?}", msg);
    assert!(debug_str.contains("s1"));
    assert!(debug_str.contains("hello"));
}

#[test]
fn test_incoming_message_clone() {
    let msg = IncomingMessage {
        session_id: "s1".to_string(),
        sender_id: "web:s1".to_string(),
        chat_id: "web:s1".to_string(),
        content: "hello".to_string(),
        metadata: HashMap::new(),
        voice_playback: None,
        media: Vec::new(),
    };
    let cloned = msg.clone();
    assert_eq!(cloned.session_id, msg.session_id);
    assert_eq!(cloned.content, msg.content);
}

#[test]
fn test_broadcast_to_session_no_queue() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    let result = rt.block_on(broadcast_to_session(
        &mgr,
        &session.id,
        "assistant",
        "hello",
    ));
    assert!(result.is_err());
}

#[test]
fn test_auth_frame_parse_with_token() {
    let frame =
        nemesis_utils::ws_first_auth::parse_auth_frame(r#"{"type":"auth","token":"my-token"}"#)
            .expect("auth frame must parse");
    assert_eq!(frame.token.as_deref(), Some("my-token"));
}

#[test]
fn test_auth_frame_parse_no_token() {
    let frame = nemesis_utils::ws_first_auth::parse_auth_frame(r#"{"type":"auth"}"#)
        .expect("bare auth frame must parse (bootstrap state)");
    assert_eq!(frame.token, None);
}

#[test]
fn test_handle_text_message_chat_send_long_content() {
    let content = "a".repeat(10000);
    let raw = format!(
        r#"{{"type":"message","module":"chat","cmd":"send","data":{{"content":"{}"}}}}"#,
        content
    );
    let result = handle_text_message("s1", "w:s1", "w:s1", raw.as_bytes());
    assert!(result.is_ok());
    let msg = result.unwrap().unwrap();
    assert_eq!(msg.content.len(), 10000);
}

#[test]
fn test_handle_text_message_preserves_newlines() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"line1\nline2\nline3"}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
    let msg = result.unwrap().unwrap();
    assert!(msg.content.contains("line1"));
}

#[test]
fn test_incoming_message_with_metadata() {
    let mut metadata = HashMap::new();
    metadata.insert("key1".to_string(), "val1".to_string());
    let msg = IncomingMessage {
        session_id: "s1".to_string(),
        sender_id: "web:s1".to_string(),
        chat_id: "web:s1".to_string(),
        content: "hello".to_string(),
        metadata,
        voice_playback: None,
        media: Vec::new(),
    };
    assert_eq!(msg.metadata.get("key1"), Some(&"val1".to_string()));
}

#[test]
fn test_incoming_message_equality() {
    let msg1 = IncomingMessage {
        session_id: "s1".to_string(),
        sender_id: "web:s1".to_string(),
        chat_id: "web:s1".to_string(),
        content: "hello".to_string(),
        metadata: HashMap::new(),
        voice_playback: None,
        media: Vec::new(),
    };
    let msg2 = msg1.clone();
    assert_eq!(msg1.session_id, msg2.session_id);
    assert_eq!(msg1.content, msg2.content);
}

#[test]
fn test_incoming_message_voice_playback_field() {
    let msg_none = IncomingMessage {
        session_id: "s1".to_string(),
        sender_id: "web:s1".to_string(),
        chat_id: "web:s1".to_string(),
        content: "hello".to_string(),
        metadata: HashMap::new(),
        voice_playback: None,
        media: Vec::new(),
    };
    assert!(msg_none.voice_playback.is_none());

    let msg_enabled = IncomingMessage {
        session_id: "s1".to_string(),
        sender_id: "web:s1".to_string(),
        chat_id: "web:s1".to_string(),
        content: "hello".to_string(),
        metadata: HashMap::new(),
        voice_playback: Some(true),
        media: Vec::new(),
    };
    assert_eq!(msg_enabled.voice_playback, Some(true));
}

#[test]
fn test_build_broadcast_message_with_special_chars() {
    let bytes = build_broadcast_message("assistant", "Hello <b>world</b>").unwrap();
    let parsed = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(parsed.data.unwrap()["content"], "Hello <b>world</b>");
}

#[test]
fn test_build_broadcast_message_empty_content() {
    let bytes = build_broadcast_message("user", "").unwrap();
    let parsed = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(parsed.data.unwrap()["content"], "");
}

#[test]
fn test_build_error_message_with_special_chars() {
    let bytes = build_error_message("error: <tag> & \"quotes\"");
    let parsed = ProtocolMessage::parse(&bytes).unwrap();
    assert!(
        parsed.data.unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("<tag>")
    );
}

#[test]
fn test_handle_system_heartbeat_pong() {
    let raw = br#"{"type":"system","module":"heartbeat","cmd":"ping","data":{}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw).unwrap();
    assert!(result.is_none());
}

#[test]
fn test_handle_system_error_notify_no_data() {
    let raw = br#"{"type":"system","module":"error","cmd":"notify"}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
}

#[test]
fn test_handle_message_unknown_module_error() {
    let raw = br#"{"type":"message","module":"email","cmd":"send","data":{"content":"test"}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unknown message module"));
}

#[test]
fn test_handle_chat_send_whitespace_content() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"   "}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    // Whitespace-only content should succeed (only empty is rejected)
    assert!(result.is_ok());
}

#[test]
fn test_handle_history_request_no_data() {
    let raw =
        br#"{"type":"message","module":"chat","cmd":"history_request","data":"string not object"}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_err());
}

#[test]
fn test_broadcast_to_session_nonexistent() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mgr = SessionManager::with_default_timeout();
    let result = rt.block_on(broadcast_to_session(
        &mgr,
        "fake-session",
        "assistant",
        "hello",
    ));
    assert!(result.is_err());
}

#[test]
fn test_auth_frame_with_empty_token() {
    let frame = nemesis_utils::ws_first_auth::parse_auth_frame(r#"{"type":"auth","token":""}"#)
        .expect("empty-string token must parse");
    assert_eq!(frame.token.as_deref(), Some(""));
}

#[test]
fn test_build_pong_is_valid_json() {
    let bytes = build_pong().unwrap();
    let json_str = String::from_utf8(bytes).unwrap();
    let _: serde_json::Value = serde_json::from_str(&json_str).unwrap();
}

#[test]
fn test_build_broadcast_is_valid_json() {
    let bytes = build_broadcast_message("user", "test message").unwrap();
    let json_str = String::from_utf8(bytes).unwrap();
    let _: serde_json::Value = serde_json::from_str(&json_str).unwrap();
}

#[test]
fn test_build_error_is_valid_json() {
    let bytes = build_error_message("some error");
    let json_str = String::from_utf8(bytes).unwrap();
    let _: serde_json::Value = serde_json::from_str(&json_str).unwrap();
}

#[test]
fn test_handle_chat_send_with_json_content() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"{\"key\":\"value\"}"}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
    let msg = result.unwrap().unwrap();
    assert!(msg.content.contains("key"));
}

#[test]
fn test_handle_system_unknown_module() {
    let raw = br#"{"type":"system","module":"unknown_module","cmd":"test"}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unknown system module"));
}

#[test]
fn test_handle_heartbeat_unknown_cmd() {
    let raw = br#"{"type":"system","module":"heartbeat","cmd":"restart"}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unknown heartbeat cmd"));
}

// ============================================================
// Additional tests for 95%+ coverage - SendQueue + broadcast
// ============================================================

#[tokio::test]
async fn test_send_queue_broadcast_no_queue() {
    use crate::session::SessionManager;
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    // No send queue set - should return error
    let result = broadcast_to_session(&mgr, &session.id, "assistant", "test msg").await;
    assert!(result.is_err());
}

#[test]
fn test_handle_text_message_with_null_data() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":null}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_err());
}

#[test]
fn test_handle_error_notify_with_null_data() {
    let raw = br#"{"type":"system","module":"error","cmd":"notify","data":null}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
    assert!(result.unwrap().is_none());
}

#[test]
fn test_handle_heartbeat_ping_with_data() {
    let raw = br#"{"type":"system","module":"heartbeat","cmd":"ping","data":{"ts":12345}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
    assert!(result.unwrap().is_none());
}

#[test]
fn test_build_broadcast_message_with_empty_role() {
    let bytes = build_broadcast_message("", "content").unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.data.unwrap()["role"], "");
}

#[test]
fn test_build_broadcast_message_with_multiline_content() {
    let content = "line1\nline2\nline3";
    let bytes = build_broadcast_message("assistant", content).unwrap();
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.data.unwrap()["content"], content);
}

#[test]
fn test_build_error_message_with_empty_string() {
    let bytes = build_error_message("");
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.data.unwrap()["content"], "");
}

#[test]
fn test_build_error_message_with_long_error() {
    let long_error = "x".repeat(10000);
    let bytes = build_error_message(&long_error);
    let msg = ProtocolMessage::parse(&bytes).unwrap();
    assert_eq!(msg.data.unwrap()["content"].as_str().unwrap().len(), 10000);
}

#[test]
fn test_handle_chat_send_with_numbers_in_content() {
    let raw =
        br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"123 + 456 = 579"}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
    assert_eq!(result.unwrap().unwrap().content, "123 + 456 = 579");
}

#[test]
fn test_handle_history_request_with_string_before_index() {
    let raw = br#"{"type":"message","module":"chat","cmd":"history_request","data":{"request_id":"r1","before_index":"not_a_number"}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    // 确定性重钉（BUG-20270102-008）：HistoryReqData.before_index 是
    // Option<i64>，字符串值反序列化必失败 → decode_data Err → `?` 传播
    // = 恒 Err（旧注释「Should still work」与实现相反 + `is_ok ||
    // is_err` 恒真零验证）。诚实报错把畸形载荷显式回给前端，不静默吞。
    assert!(
        result.is_err(),
        "字符串 before_index 必须反序列化失败报 Err: {result:?}"
    );
    let err = result.unwrap_err();
    assert!(err.contains("invalid type"), "{err}");
}

#[test]
fn test_incoming_message_default_metadata() {
    let msg = IncomingMessage {
        session_id: "s".to_string(),
        sender_id: "w:s".to_string(),
        chat_id: "w:s".to_string(),
        content: "hi".to_string(),
        metadata: HashMap::new(),
        voice_playback: None,
        media: Vec::new(),
    };
    assert!(msg.metadata.is_empty());
    assert_eq!(msg.session_id, "s");
}

#[tokio::test]
async fn test_broadcast_to_session_empty_id() {
    let mgr = SessionManager::with_default_timeout();
    let result = broadcast_to_session(&mgr, "", "assistant", "hello").await;
    assert!(result.is_err());
}

// ============================================================
// Additional coverage tests for SendQueue and broadcast
// ============================================================

#[tokio::test]
async fn test_send_queue_send_success() {
    let (queue, mut hi_rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);

    // Send a message
    let result = queue.send(b"test message".to_vec()).await;
    assert!(result.is_ok());

    // Verify it was received
    let received = hi_rx.recv().await.unwrap();
    assert_eq!(received, b"test message".to_vec());
}

#[tokio::test]
async fn test_send_queue_send_droppable_success() {
    let (queue, _hi_rx, mut lo_rx, _done_tx) = SendQueue::test_channels(16);

    // 可丢消息走 lo 通道（非阻塞）
    let result = queue.send_droppable(b"try message".to_vec());
    assert!(result.is_ok());

    let received = lo_rx.recv().await.unwrap();
    assert_eq!(received, b"try message".to_vec());
    assert_eq!(queue.dropped_count(), 0);
}

#[tokio::test]
async fn test_send_queue_send_droppable_full() {
    let (queue, _hi_rx, _lo_rx, _done_tx) = SendQueue::test_channels(1);

    // Fill the channel
    let _ = queue.send_droppable(b"first".to_vec());
    // Second send should fail immediately (full) and count as dropped
    let result = queue.send_droppable(b"second".to_vec());
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("send queue dropped"));
    assert_eq!(queue.dropped_count(), 1);
}

#[test]
fn test_send_queue_is_done_initially_false() {
    let (queue, _hi_rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    assert!(!queue.is_done());
}

#[test]
fn test_send_queue_is_done_when_signaled() {
    let (queue, _hi_rx, _lo_rx, done_tx) = SendQueue::test_channels(16);
    assert!(!queue.is_done());

    // Signal done
    done_tx.send(true).unwrap();
    assert!(queue.is_done());
}

#[test]
fn test_incoming_message_clone_equality() {
    let msg = IncomingMessage {
        session_id: "s1".to_string(),
        sender_id: "web:s1".to_string(),
        chat_id: "web:s1".to_string(),
        content: "hello".to_string(),
        metadata: {
            let mut m = HashMap::new();
            m.insert("key".to_string(), "value".to_string());
            m
        },
        voice_playback: None,
        media: Vec::new(),
    };
    let cloned = msg.clone();
    assert_eq!(cloned.session_id, msg.session_id);
    assert_eq!(cloned.sender_id, msg.sender_id);
    assert_eq!(cloned.chat_id, msg.chat_id);
    assert_eq!(cloned.content, msg.content);
    assert_eq!(cloned.metadata, msg.metadata);
}

#[test]
fn test_handle_text_message_chat_send_long_content_2() {
    let content = "x".repeat(10000);
    let raw = format!(
        r#"{{"type":"message","module":"chat","cmd":"send","data":{{"content":"{}"}}}}"#,
        content
    );
    let result = handle_text_message("s1", "w:s1", "w:s1", raw.as_bytes());
    assert!(result.is_ok());
    let msg = result.unwrap().unwrap();
    assert_eq!(msg.content.len(), 10000);
}

#[test]
fn test_handle_text_message_history_request_no_limit() {
    let raw =
        br#"{"type":"message","module":"chat","cmd":"history_request","data":{"request_id":"r2"}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    assert!(result.is_ok());
    let msg = result.unwrap().unwrap();
    let content: serde_json::Value = serde_json::from_str(&msg.content).unwrap();
    assert_eq!(content["request_id"], "r2");
    assert!(content["limit"].is_null());
    assert!(content["before_index"].is_null());
}

#[test]
fn test_build_broadcast_message_various_roles() {
    for role in &["assistant", "user", "system", "tool"] {
        let bytes = build_broadcast_message(role, "test message").unwrap();
        let msg = ProtocolMessage::parse(&bytes).unwrap();
        assert_eq!(msg.data.as_ref().unwrap()["role"], *role);
    }
}

#[test]
fn test_build_pong_is_valid() {
    let bytes = build_pong().unwrap();
    let text = String::from_utf8(bytes).unwrap();
    let _: serde_json::Value = serde_json::from_str(&text).unwrap();
}

#[test]
fn test_build_error_message_with_quotes() {
    let bytes = build_error_message("error with \"quotes\" and 'apostrophes'");
    let text = String::from_utf8(bytes).unwrap();
    let _: serde_json::Value = serde_json::from_str(&text).unwrap();
}

#[tokio::test]
async fn test_send_queue_send_after_drop() {
    let (queue, hi_rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);

    // Receiver 已丢（只保留发送端）：send 应诚实报错（send queue stopped）。
    drop(hi_rx);
    let result = queue.send(b"hello".to_vec()).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("send queue stopped"));
}

// 写者循环语义（mock sink 直测 run_send_writer） ----

/// 测试替身 sink：记录帧序与 flush 次数；可注入 feed/flush 失败。
#[derive(Default, Clone)]
struct MockSink {
    frames: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<String>>>,
    flushes: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    fail_feed: bool,
}

impl futures::Sink<axum::extract::ws::Message> for MockSink {
    type Error = std::io::Error;

    fn poll_ready(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn start_send(
        self: std::pin::Pin<&mut Self>,
        item: axum::extract::ws::Message,
    ) -> Result<(), Self::Error> {
        let this = self.get_mut();
        if this.fail_feed {
            return Err(std::io::Error::other("mock feed failure"));
        }
        match item {
            axum::extract::ws::Message::Text(t) => {
                this.frames.lock().unwrap().push_back(t.to_string());
            }
            axum::extract::ws::Message::Close(_) => {
                // Close 帧记哨兵串——帧序断言能覆盖「在途帧先于 Close」。
                this.frames
                    .lock()
                    .unwrap()
                    .push_back("__CLOSE__".to_string());
            }
            axum::extract::ws::Message::Ping(_) => {
                // Ping 帧同款哨兵（BUG-20261120-021 ping 信号线契约面）。
                this.frames
                    .lock()
                    .unwrap()
                    .push_back("__PING__".to_string());
            }
            _ => {}
        }
        Ok(())
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        self.get_mut().flushes.fetch_add(1, Ordering::SeqCst);
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_close(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Result<(), Self::Error>> {
        // 模拟 tokio-tungstenite poll_close 真实契约（BUG-20261128-015：
        // writer 礼貌收尾走 SinkExt::close 而非 send(Message::Close)）——
        // tungstenite close() 对 Active 态 = queue close frame + flush
        // （对端可观察效果与 send(Message::Close) 一致），ConnectionClosed
        // 归一 Ok。哨兵记录沿用 __CLOSE__（帧序断言覆盖「在途帧先于
        // Close」），flush 计数同步。
        let this = self.get_mut();
        this.frames
            .lock()
            .unwrap()
            .push_back("__CLOSE__".to_string());
        this.flushes.fetch_add(1, Ordering::SeqCst);
        std::task::Poll::Ready(Ok(()))
    }
}

/// hi 优先 + 合批：hi 与 lo 同时就绪时 hi 帧先出，且整批只 flush 一次。
#[tokio::test]
async fn writer_prioritizes_hi_over_lo_and_batches_flush() {
    let (hi_tx, hi_rx) = mpsc::channel::<Vec<u8>>(16);
    let (lo_tx, lo_rx) = mpsc::channel::<Vec<u8>>(16);
    let (_ping_tx, ping_rx) = mpsc::channel::<()>(1);
    let (done_tx, _done_rx) = tokio::sync::watch::channel(false);
    let (_close_tx, close_rx) = tokio::sync::watch::channel(false);

    // 全部先入队再起写者：时序确定，无竞态。
    hi_tx.send(b"hi-first".to_vec()).await.unwrap();
    for i in 0..4 {
        lo_tx.try_send(format!("lo-{i}").into_bytes()).unwrap();
    }
    drop(hi_tx);
    drop(lo_tx);

    let sink = MockSink::default();
    let frames = sink.frames.clone();
    let flushes = sink.flushes.clone();
    tokio::spawn(super::run_send_writer(
        sink,
        hi_rx,
        lo_rx,
        ping_rx,
        close_rx,
        done_tx,
        "t".into(),
    ));

    for _ in 0..100 {
        if frames.lock().unwrap().len() == 5 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let frames = frames.lock().unwrap();
    assert_eq!(frames.len(), 5, "全部 5 帧都要送达: {frames:?}");
    assert_eq!(frames.front().unwrap(), "hi-first", "hi 必须越过 lo 排最前");
    assert_eq!(
        flushes.load(Ordering::SeqCst),
        1,
        "预排队的 5 帧必须合批单次 flush"
    );

    let ordered: Vec<&String> = frames.iter().collect();
    assert_eq!(
        ordered,
        vec![
            &"hi-first".to_string(),
            &"lo-0".to_string(),
            &"lo-1".to_string(),
            &"lo-2".to_string(),
            &"lo-3".to_string(),
        ]
    );
}

/// 两通道全关（含已排空）→ 写者退出并置 done。
#[tokio::test]
async fn writer_exits_when_channels_closed_and_signals_done() {
    let (hi_tx, hi_rx) = mpsc::channel::<Vec<u8>>(4);
    let (lo_tx, lo_rx) = mpsc::channel::<Vec<u8>>(4);
    let (_ping_tx, ping_rx) = mpsc::channel::<()>(1);
    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
    let (_close_tx, close_rx) = tokio::sync::watch::channel(false);

    drop(hi_tx);
    drop(lo_tx);

    tokio::spawn(super::run_send_writer(
        MockSink::default(),
        hi_rx,
        lo_rx,
        ping_rx,
        close_rx,
        done_tx,
        "t".into(),
    ));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !*done_rx.borrow() {
        assert!(
            std::time::Instant::now() < deadline,
            "writer must signal done after channels close"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// feed 失败 → 写者立即收尾并置 done（现行为：sink 写失败即 break）。
#[tokio::test]
async fn writer_feed_failure_signals_done() {
    let (hi_tx, hi_rx) = mpsc::channel::<Vec<u8>>(4);
    let (lo_tx, lo_rx) = mpsc::channel::<Vec<u8>>(4);
    let (_ping_tx, ping_rx) = mpsc::channel::<()>(1);
    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
    let (_close_tx, close_rx) = tokio::sync::watch::channel(false);

    hi_tx.send(b"boom".to_vec()).await.unwrap();
    drop(hi_tx);
    drop(lo_tx);

    let sink = MockSink {
        fail_feed: true,
        ..Default::default()
    };
    tokio::spawn(super::run_send_writer(
        sink,
        hi_rx,
        lo_rx,
        ping_rx,
        close_rx,
        done_tx,
        "t".into(),
    ));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !*done_rx.borrow() {
        assert!(
            std::time::Instant::now() < deadline,
            "feed failure must close the queue"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// close 请求（SessionManager 逐出路径）：biased 序 close 臂排在 hi/lo 之后
/// → 在途必达帧先排空，再发 Close 帧收尾。僵尸逐出根修的
/// 契约面：客户端必须收到 Close 才会走 onclose 自动重连。
#[tokio::test]
async fn writer_close_request_drains_pending_then_sends_close_frame() {
    let (hi_tx, hi_rx) = mpsc::channel::<Vec<u8>>(4);
    let (_lo_tx, lo_rx) = mpsc::channel::<Vec<u8>>(4);
    let (_ping_tx, ping_rx) = mpsc::channel::<()>(1);
    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
    let (close_tx, close_rx) = tokio::sync::watch::channel(false);

    // 1 帧在途 + 信号 close（不关发送端——模拟存活连接被逐出）。
    hi_tx.send(b"hi-frame".to_vec()).await.unwrap();
    close_tx.send(true).unwrap();

    let sink = MockSink::default();
    let frames = sink.frames.clone();
    tokio::spawn(super::run_send_writer(
        sink,
        hi_rx,
        lo_rx,
        ping_rx,
        close_rx,
        done_tx,
        "t".into(),
    ));

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !*done_rx.borrow() {
        assert!(
            std::time::Instant::now() < deadline,
            "writer must exit after close request"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let got: Vec<_> = frames.lock().unwrap().drain(..).collect();
    assert_eq!(
        got,
        vec!["hi-frame".to_string(), "__CLOSE__".to_string()],
        "在途 hi 帧先送达，Close 帧最后（biased 序 close 臂不抢在途必达帧）"
    );
}

/// ping 信号线（BUG-20261120-021）：ping 臂 biased 序最低——已排队数据帧
/// 先出，随后 Ping 帧出站；ping_tx 单独 drop 不退出 writer（退出判定只看
/// 数据通道），数据通道关了才收尾。
#[tokio::test]
async fn writer_sends_ping_frame_after_pending_data() {
    let (hi_tx, hi_rx) = mpsc::channel::<Vec<u8>>(4);
    let (lo_tx, lo_rx) = mpsc::channel::<Vec<u8>>(4);
    let (ping_tx, ping_rx) = mpsc::channel::<()>(1);
    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
    let (_close_tx, close_rx) = tokio::sync::watch::channel(false);

    hi_tx.send(b"first".to_vec()).await.unwrap();
    ping_tx.try_send(()).unwrap();

    let sink = MockSink::default();
    let frames = sink.frames.clone();
    tokio::spawn(super::run_send_writer(
        sink,
        hi_rx,
        lo_rx,
        ping_rx,
        close_rx,
        done_tx,
        "t".into(),
    ));

    // Ping 帧哨兵到达 = ping 臂已消费信号；此时数据帧必须已先行。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let saw_ping = loop {
        let snapshot: Vec<String> = frames.lock().unwrap().iter().cloned().collect();
        if snapshot.iter().any(|f| f == "__PING__") {
            break snapshot;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "ping frame must be delivered, got {snapshot:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    assert_eq!(
        saw_ping,
        vec!["first".to_string(), "__PING__".to_string()],
        "数据帧先于 ping（biased 序 ping 臂最低优先）"
    );

    // ping_tx drop 不退出 writer（数据通道仍活——ping 通道不参与退出判定）。
    drop(ping_tx);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(
        !*done_rx.borrow(),
        "ping channel close alone must not exit writer"
    );

    // 数据通道关闭才收尾。
    drop(hi_tx);
    drop(lo_tx);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !*done_rx.borrow() {
        assert!(
            std::time::Instant::now() < deadline,
            "writer must exit after data channels close"
        );
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// send_bounded：空通道即刻入队（Ok）；满通道短超时 Err（慢客户端隔离墙，
/// 错误信息带语义标签）；消费后恢复可写。
#[tokio::test]
async fn test_send_queue_send_bounded_ok_and_timeout() {
    let (queue, mut hi_rx, _lo_rx, _done_tx) = SendQueue::test_channels(1);

    queue
        .send_bounded(b"one".to_vec(), std::time::Duration::from_secs(1))
        .await
        .expect("empty channel: immediate enqueue");

    // 满通道（cap=1 且唯一槽未被消费）：短超时必 Err。
    let t0 = std::time::Instant::now();
    let err = queue
        .send_bounded(b"two".to_vec(), std::time::Duration::from_millis(80))
        .await
        .unwrap_err();
    assert!(err.contains("backlog timeout"), "err: {err}");
    assert!(err.contains("slow/dead client isolation"), "err: {err}");
    assert!(
        t0.elapsed() >= std::time::Duration::from_millis(60),
        "must actually wait the timeout, elapsed={:?}",
        t0.elapsed()
    );

    // 消费腾出槽位后恢复可写。
    assert_eq!(hi_rx.recv().await.unwrap(), b"one".to_vec());
    queue
        .send_bounded(b"three".to_vec(), std::time::Duration::from_secs(1))
        .await
        .expect("drained channel: writable again");
}

/// SendQueue::ping()：非阻塞不 panic（cap 1 连发两次，第二次槽满即弃）；
/// 信号进 ping 通道，不经 hi/lo 数据通道。
#[tokio::test]
async fn test_send_queue_ping_nonblocking_not_hi_channel() {
    let (queue, mut hi_rx, mut lo_rx, _done_tx) = SendQueue::test_channels(16);

    queue.ping();
    queue.ping(); // cap 1：第二次槽满即弃，不 panic 不阻塞。

    // 数据通道无帧（ping 走独立信号线）。
    assert!(
        hi_rx.try_recv().is_err(),
        "ping must not go through the hi channel"
    );
    assert!(
        lo_rx.try_recv().is_err(),
        "ping must not go through the lo channel"
    );
}

#[test]
fn test_auth_frame_parse_with_special_chars_token() {
    let frame =
        nemesis_utils::ws_first_auth::parse_auth_frame(r#"{"type":"auth","token":"abc123!@#$"}"#)
            .expect("special-chars token must parse");
    assert_eq!(frame.token.as_deref(), Some("abc123!@#$"));
}

#[tokio::test]
async fn test_broadcast_to_session_with_session() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    // Session exists but no send queue set, so broadcast should fail
    let result = broadcast_to_session(&mgr, &session.id, "assistant", "test message").await;
    assert!(result.is_err());
}

#[test]
fn test_handle_text_message_whitespace_content() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"   "}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    // Whitespace-only should succeed
    assert!(result.is_ok());
}

#[test]
fn test_handle_text_message_empty_string_content() {
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":""}}"#;
    let result = handle_text_message("s1", "w:s1", "w:s1", raw);
    // Empty content should fail
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("empty"));
}

// ---- BUG-20261110-055 回归锁：channels.web.heartbeat_interval 接线 ----

#[test]
fn test_bug055_ws_ping_interval_configure_and_fallback() {
    // 0 = 缺省回落 30（tokio interval(0) panic 防护）
    configure_ws_ping_interval(0);
    assert_eq!(ws_ping_interval_secs(), DEFAULT_WS_PING_INTERVAL_SECS);

    // 合法值原样生效
    configure_ws_ping_interval(45);
    assert_eq!(ws_ping_interval_secs(), 45);

    // 恢复缺省，不污染后续测试
    configure_ws_ping_interval(DEFAULT_WS_PING_INTERVAL_SECS);
    assert_eq!(ws_ping_interval_secs(), DEFAULT_WS_PING_INTERVAL_SECS);
}

// ---- 2026-12-04 legacy 大桶根修：无锚 chat.send 守卫判定矩阵 ----

#[test]
fn test_unanchored_chat_send_guard_matrix() {
    // 裸 chat.send（无 session_id）= 无锚 → 拒绝
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hi"}}"#;
    let incoming = handle_text_message("s1", "web:s1", "web:s1", raw)
        .unwrap()
        .unwrap();
    assert!(is_unanchored_chat_send(&incoming));

    // 空 session_id 同判（只判 is_empty、不 trim——与 server.rs 咽喉点同口径）
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hi","session_id":""}}"#;
    let incoming = handle_text_message("s1", "web:s1", "web:s1", raw)
        .unwrap()
        .unwrap();
    assert!(is_unanchored_chat_send(&incoming));

    // 带 session_id = 有锚 → 放行
    let raw = br#"{"type":"message","module":"chat","cmd":"send","data":{"content":"hi","session_id":"conv-1"}}"#;
    let incoming = handle_text_message("s1", "web:s1", "web:s1", raw)
        .unwrap()
        .unwrap();
    assert!(!is_unanchored_chat_send(&incoming));
    assert_eq!(incoming.metadata.get("session_id").unwrap(), "conv-1");

    // history_request 恒带 request_type metadata → 守卫不误伤（即使无 session_id）
    let raw = br#"{"type":"message","module":"chat","cmd":"history_request","data":{"request_id":"r1","limit":10}}"#;
    let incoming = handle_text_message("s1", "web:s1", "web:s1", raw)
        .unwrap()
        .unwrap();
    assert!(!is_unanchored_chat_send(&incoming));
}
