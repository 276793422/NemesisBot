use super::*;

// --- Session tests ---

#[test]
fn test_session_new() {
    let session = Session::new("web:chat1", "web", "chat1");
    assert_eq!(session.session_key, "web:chat1");
    assert_eq!(session.channel, "web");
    assert_eq!(session.chat_id, "chat1");
    assert!(!session.busy);
    assert!(session.last_channel.is_none());
    assert!(session.last_chat_id.is_none());
}

// --- SessionManager tests ---

#[test]
fn test_session_manager_get_or_create() {
    let mgr = SessionManager::with_default_timeout();
    assert!(mgr.is_empty());

    let session = mgr.get_or_create("web:chat1", "web", "chat1");
    assert_eq!(session.session_key, "web:chat1");
    assert_eq!(mgr.len(), 1);

    // Second call returns same session.
    let session2 = mgr.get_or_create("web:chat1", "web", "chat1");
    assert_eq!(mgr.len(), 1);
    assert_eq!(session2.session_key, session.session_key);
}

#[test]
fn test_session_manager_set_busy() {
    let mgr = SessionManager::with_default_timeout();
    mgr.get_or_create("web:chat1", "web", "chat1");

    assert_eq!(mgr.is_busy("web:chat1"), Some(false));
    assert!(mgr.set_busy("web:chat1", true));
    assert_eq!(mgr.is_busy("web:chat1"), Some(true));

    assert!(!mgr.set_busy("nonexistent", true));
    assert_eq!(mgr.is_busy("nonexistent"), None);
}

#[test]
fn test_session_manager_last_channel_chat_id() {
    let mgr = SessionManager::with_default_timeout();
    mgr.get_or_create("web:chat1", "web", "chat1");

    mgr.set_last_channel("web:chat1", "telegram");
    mgr.set_last_chat_id("web:chat1", "chat42");

    let session = mgr.get_or_create("web:chat1", "web", "chat1");
    assert_eq!(session.last_channel.as_deref(), Some("telegram"));
    assert_eq!(session.last_chat_id.as_deref(), Some("chat42"));
}

#[test]
fn test_session_manager_cleanup_expired() {
    let mgr = SessionManager::new(Duration::from_millis(50));
    mgr.get_or_create("web:chat1", "web", "chat1");

    // Force session into the past.
    {
        let mut session = mgr.sessions.get_mut("web:chat1").unwrap();
        session.last_active = Local::now() - chrono::Duration::seconds(60);
    }

    let removed = mgr.cleanup_expired();
    assert_eq!(removed.len(), 1);
    assert!(mgr.is_empty());
}

// --- SessionStore tests ---

#[test]
fn test_session_store_in_memory() {
    let store = SessionStore::new_in_memory();

    let session = store.get_or_create("test:key1");
    assert_eq!(session.key, "test:key1");
    assert!(session.messages.is_empty());
    assert!(session.summary.is_empty());
}

#[test]
fn test_session_store_history() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("test:key1");

    let messages = vec![
        StoredMessage {
            role: "user".to_string(),
            content: "Hello".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        StoredMessage {
            role: "assistant".to_string(),
            content: "Hi there!".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-01-01T00:00:01Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
    ];

    store.set_history("test:key1", messages.clone());
    let history = store.get_history("test:key1");
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].content, "Hello");
    assert_eq!(history[1].content, "Hi there!");
}

#[test]
fn test_session_store_summary() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("test:key1");

    assert!(store.get_summary("test:key1").is_empty());

    store.set_summary("test:key1", "This is a summary of the conversation.");
    assert_eq!(
        store.get_summary("test:key1"),
        "This is a summary of the conversation."
    );
}

#[test]
fn test_session_store_truncate() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("test:key1");

    let messages: Vec<StoredMessage> = (0..10)
        .map(|i| StoredMessage {
            role: "user".to_string(),
            content: format!("msg_{}", i),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        })
        .collect();

    store.set_history("test:key1", messages);
    store.truncate_history("test:key1", 4);

    let history = store.get_history("test:key1");
    assert_eq!(history.len(), 4);
    assert_eq!(history[0].content, "msg_6");
    assert_eq!(history[3].content, "msg_9");
}

#[test]
fn test_session_store_disk_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path());

    store.get_or_create("disk:key1");
    store.set_summary("disk:key1", "Test summary");
    store.set_history(
        "disk:key1",
        vec![StoredMessage {
            role: "user".to_string(),
            content: "Hello from disk".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        }],
    );
    store.save("disk:key1").unwrap();

    // Create a new store from the same directory.
    let store2 = SessionStore::new_with_storage(dir.path());
    assert!(store2.contains("disk:key1"));
    assert_eq!(store2.get_summary("disk:key1"), "Test summary");
    let history = store2.get_history("disk:key1");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].content, "Hello from disk");
}

#[test]
fn test_session_store_save_degenerate_key_normalizes() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path());
    // SAN-05 单一真相源契约：退化键不再报错，而是消毒成合法段落盘
    // （`..` → `__`，点守卫逐字符替换；save() 内 post-sanitize 守卫降级为
    // 不变量 tripwire，按契约不可达）。
    store.get_or_create("..");
    let result = store.save("..");
    assert!(
        result.is_ok(),
        "degenerate key normalizes, not errors: {result:?}"
    );
    assert!(dir.path().join("__.json").exists());
}

#[test]
fn test_session_store_no_persistence() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("mem:key1");
    // save should succeed silently when no storage dir.
    assert!(store.save("mem:key1").is_ok());
}

// --- Token estimation tests ---

#[test]
fn test_estimate_tokens_empty() {
    assert_eq!(estimate_tokens(""), 0);
}

#[test]
fn test_estimate_tokens_ascii() {
    // "Hello world" = 11 chars ASCII 无密集形态 → ceil(11/4) = 3
    assert_eq!(estimate_tokens("Hello world"), 3);
}

#[test]
fn test_estimate_tokens_for_turns() {
    let turns = vec![
        ConversationTurn {
            role: "user".to_string(),
            content: "Hello".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        ConversationTurn {
            role: "assistant".to_string(),
            content: "World".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
    ];
    // "Hello" → ceil(5/4) = 2, "World" → ceil(5/4) = 2, 逐轮求和 = 4
    assert_eq!(estimate_tokens_for_turns(&turns), 4);
}

// --- 五桶折算 + 密集补收口径表（2026-11-09 实报锚定 Layer 2）---

#[test]
fn test_estimate_tokens_common_cjk_one_token_per_char() {
    // 常见 CJK（基本汉字/假名/谚文/全角）= 1 token/字
    assert_eq!(estimate_tokens("你好"), 2);
    assert_eq!(estimate_tokens("こんにちは世界"), 7); // 7 字全在桶 1
    assert_eq!(estimate_tokens("안녕"), 2); // 谚文 AC00–D7AF 桶 1
    assert_eq!(estimate_tokens("ｈｅｌｌｏ"), 5); // 全角 FF01–FF60 桶 1：5×4=20 → ceil(20/4)=5
    assert_eq!(estimate_tokens(&"汉".repeat(1000)), 1000); // 千字文恰 1000 token
}

#[test]
fn test_estimate_tokens_rare_buckets_conservative() {
    // 罕见桶按保守加权：罕见 BMP ×12 → 3 token/字；补充区 ×16 → 4 token/字
    let yi = "\u{A000}"; // 彝文（桶 2，权重 12）→ ceil(12/4) = 3
    assert_eq!(estimate_tokens(yi), 3);
    let ext_b = "\u{20000}"; // CJK 扩展 B（桶 5，权重 16）→ ceil(16/4) = 4
    assert_eq!(estimate_tokens(ext_b), 4);
    let vertical = "\u{FE10}"; // 竖排标点（桶 3 twoToken，权重 8）→ 2
    assert_eq!(estimate_tokens(vertical), 2);
    let counting_rod = "\u{1D360}"; // 计数杆（桶 4，权重 12）→ 3
    assert_eq!(estimate_tokens(counting_rod), 3);
}

#[test]
fn test_estimate_tokens_ascii_fast_path_untouched_by_dense() {
    // 纯字母/空格 prose 走 len/4 基线，密集补收零收（连 ≥16 的长词切段
    // 后 dense == len/4，差额为 0）
    assert_eq!(estimate_tokens("internationalization"), 5); // ceil(20/4)=5
    assert_eq!(estimate_tokens("the quick brown fox jumps"), 7); // 25 字符 ceil(25/4)=7，空格断串无补收
}

#[test]
fn test_estimate_tokens_base64_long_run_extra() {
    // 18 字母 + 2 填充符（连续 ≥16 的 b64ish 长串）：切段 letters(18)→
    // ceil(18/4)=5、两个填充符各 1 → dense=7；基线 20/4=5 → 补收 2；
    // base = ceil(20/4) = 5 → 总 7（真实 BPE 对 16-18 位随机串 ≈ 5-7）
    let b64 = "abcdefghijklmnopqr==";
    assert_eq!(estimate_tokens(b64), 7);
    // 全字母长串（随机 base64 的字母段）不误收：dense == 基线 → 差额 0
    assert_eq!(estimate_tokens(&"a".repeat(1000)), 250);
    // ≥16 的纯字母长词（prose 罕见但合法）不误收：ceil/ceil 相等 → 0
    assert_eq!(estimate_tokens("abcdefghijklmnopq"), 5); // ceil(17/4)
}

#[test]
fn test_estimate_tokens_digit_runs() {
    // 长数字串（32 位）：数字组 1-3 位分段 11 组 dense=11 − 基线 8 = 补收 3；
    // base = ceil(32/4) = 8 → 总 11（数字约 3 字符/token）
    let digits = "12345678901234567890123456789012";
    assert_eq!(estimate_tokens(digits), 11);
    // ≥4 位短数字组：ceil(4/3)=2 − 基线 1 = 补收 1；base = ceil(4/4)=1 → 2
    assert_eq!(estimate_tokens("2026"), 2);
    // 1-3 位短数字不收（prose 保护）："v1" 走基线
    assert_eq!(estimate_tokens("v1"), 1);
}

#[test]
fn test_estimate_tokens_json_structural_chars() {
    // JSON 结构符 { } [ ] : , 各收 3/4 token 差额
    // `{"key": "value"}`（16 字符）：结构符 { : } = 3 个 × 3/4 = 2（9
    // quarters/4）；base = ceil(16/4) = 4 → 总 6（真实 BPE ≈ 6-7）
    assert_eq!(estimate_tokens("{\"key\": \"value\"}"), 6);
    // 纯 prose 标点（句号/逗号中文形式）不在结构符表，走普通折算
    assert_eq!(estimate_tokens("你好，世界。"), 6); // 6 个桶 1 字符
}

#[test]
fn test_estimate_tokens_empty_and_bounds() {
    assert_eq!(estimate_tokens(""), 0);
    // 单字符向上取整语义
    assert_eq!(estimate_tokens("a"), 1);
    assert_eq!(estimate_tokens("你"), 1);
    // 混合中英不重复计费且单调
    let mixed = "在 Rust 中 estimate_tokens 需要 usize";
    let e = estimate_tokens(mixed);
    assert!(e > 0);
    // 估算单调不减（追加文本）
    assert!(estimate_tokens(&format!("{mixed}更多内容")) >= e);
}

// --- Force compression tests ---

#[test]
fn test_force_compress_short() {
    let history: Vec<ConversationTurn> = (0..4)
        .map(|i| ConversationTurn {
            role: if i == 0 { "system" } else { "user" }.to_string(),
            content: format!("msg_{}", i),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        })
        .collect();

    let result = force_compress_turns(&history);
    assert_eq!(result.len(), 4);
    assert_eq!(result, history);
}

#[test]
fn test_force_compress_long() {
    let history: Vec<ConversationTurn> = (0..10)
        .map(|i| ConversationTurn {
            role: if i == 0 {
                "system".to_string()
            } else {
                format!("role_{}", i)
            },
            content: format!("msg_{}", i),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        })
        .collect();

    let result = force_compress_turns(&history);
    assert!(result.len() < history.len());
    assert_eq!(result[0].content, "msg_0"); // System prompt kept
    assert!(result[1].content.contains("Emergency compression")); // Compression note
    assert_eq!(result.last().unwrap().content, "msg_9"); // Last message kept
}

// --- Sanitize filename tests ---

#[test]
fn test_sanitize_filename() {
    assert_eq!(sanitize_filename("web:chat1"), "web_chat1");
    assert_eq!(sanitize_filename("rpc:12345"), "rpc_12345");
    assert_eq!(sanitize_filename("simple"), "simple");
    assert_eq!(sanitize_filename("a\\b/c:d"), "a_b_c_d");
}

// --- Internal channel tests ---

#[test]
fn test_is_internal_channel() {
    assert!(is_internal_channel("cli"));
    assert!(is_internal_channel("system"));
    assert!(is_internal_channel("subagent"));
    assert!(!is_internal_channel("web"));
    assert!(!is_internal_channel("rpc"));
    assert!(!is_internal_channel("discord"));
}

// --- StoredMessage conversion tests ---

#[test]
fn test_stored_message_roundtrip() {
    let turn = ConversationTurn {
        role: "assistant".to_string(),
        content: "Let me search for that.".to_string(),
        tool_calls: vec![crate::types::ToolCallInfo {
            id: "tc_1".to_string(),
            name: "search".to_string(),
            arguments: r#"{"query":"rust"}"#.to_string(),
        }],
        tool_call_id: None,
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    };

    let stored: StoredMessage = (&turn).into();
    assert_eq!(stored.role, "assistant");
    assert_eq!(stored.tool_calls.len(), 1);

    let back: ConversationTurn = stored.into();
    assert_eq!(back.role, "assistant");
    assert_eq!(back.tool_calls.len(), 1);
    assert_eq!(back.tool_calls[0].name, "search");
}

// --- Additional session coverage tests ---

#[test]
fn test_session_touch_updates_last_active() {
    let mut session = Session::new("web:chat1", "web", "chat1");
    let before = session.last_active;
    session.touch();
    assert!(session.last_active >= before);
}

#[test]
fn test_session_serialization_roundtrip() {
    let session = Session::new("web:chat1", "web", "chat1");
    let json = serde_json::to_string(&session).unwrap();
    let parsed: Session = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.session_key, "web:chat1");
    assert_eq!(parsed.channel, "web");
    assert_eq!(parsed.chat_id, "chat1");
}

#[test]
fn test_session_manager_contains() {
    let mgr = SessionManager::with_default_timeout();
    assert!(!mgr.contains("web:chat1"));
    mgr.get_or_create("web:chat1", "web", "chat1");
    assert!(mgr.contains("web:chat1"));
}

#[test]
fn test_session_manager_remove() {
    let mgr = SessionManager::with_default_timeout();
    mgr.get_or_create("web:chat1", "web", "chat1");
    assert!(mgr.contains("web:chat1"));

    let removed = mgr.remove("web:chat1");
    assert!(removed.is_some());
    assert!(!mgr.contains("web:chat1"));

    let removed_again = mgr.remove("web:chat1");
    assert!(removed_again.is_none());
}

#[test]
fn test_session_manager_cleanup_with_timeout_no_expired() {
    let mgr = SessionManager::new(Duration::from_secs(3600));
    mgr.get_or_create("web:chat1", "web", "chat1");
    let removed = mgr.cleanup_expired();
    assert!(removed.is_empty());
    assert_eq!(mgr.len(), 1);
}

#[test]
fn test_session_manager_set_last_channel_nonexistent() {
    let mgr = SessionManager::with_default_timeout();
    // Should not panic when setting channel on nonexistent session
    mgr.set_last_channel("nonexistent", "web");
    mgr.set_last_chat_id("nonexistent", "chat1");
}

#[test]
fn test_session_store_set_history_nonexistent() {
    let store = SessionStore::new_in_memory();
    // Setting history on nonexistent session should do nothing
    store.set_history(
        "nonexistent",
        vec![StoredMessage {
            role: "user".to_string(),
            content: "test".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        }],
    );
    assert!(store.get_history("nonexistent").is_empty());
}

#[test]
fn test_session_store_set_summary_nonexistent() {
    let store = SessionStore::new_in_memory();
    store.set_summary("nonexistent", "test summary");
    assert!(store.get_summary("nonexistent").is_empty());
}

#[test]
fn test_session_store_truncate_fewer_than_keep() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("test:trunc");
    store.set_history(
        "test:trunc",
        vec![StoredMessage {
            role: "user".to_string(),
            content: "msg".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        }],
    );
    store.truncate_history("test:trunc", 10);
    let history = store.get_history("test:trunc");
    assert_eq!(history.len(), 1); // not truncated
}

#[test]
fn test_session_store_contains() {
    let store = SessionStore::new_in_memory();
    assert!(!store.contains("test:contains"));
    store.get_or_create("test:contains");
    assert!(store.contains("test:contains"));
}

#[test]
fn test_session_store_remove() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("test:remove");
    assert!(store.contains("test:remove"));
    let removed = store.remove("test:remove");
    assert!(removed.is_some());
    assert!(!store.contains("test:remove"));
}

#[test]
fn test_session_store_len_and_empty() {
    let store = SessionStore::new_in_memory();
    assert!(store.is_empty());
    assert_eq!(store.len(), 0);
    store.get_or_create("test:1");
    assert!(!store.is_empty());
    assert_eq!(store.len(), 1);
    store.get_or_create("test:2");
    assert_eq!(store.len(), 2);
}

#[test]
fn test_session_store_save_nonexistent_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path());
    // Saving nonexistent session should succeed silently
    assert!(store.save("nonexistent").is_ok());
}

#[test]
fn test_stored_session_serialization() {
    let session = StoredSession {
        key: "test:ser".to_string(),
        messages: vec![StoredMessage {
            role: "user".to_string(),
            content: "hello".to_string(),
            tool_calls: vec![StoredToolCall {
                id: "tc_1".to_string(),
                name: "test".to_string(),
                arguments: "{}".to_string(),
            }],
            tool_call_id: Some("tc_1".to_string()),
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        }],
        summary: "test summary".to_string(),
        summary_covers_up_to: None,
        project_id: None,
        project_path: None,
        home_agent_id: None,
        created: Local::now(),
        updated: Local::now(),
    };
    let json = serde_json::to_string(&session).unwrap();
    let parsed: StoredSession = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.key, "test:ser");
    assert_eq!(parsed.messages.len(), 1);
    assert_eq!(parsed.messages[0].tool_calls.len(), 1);
}

#[test]
fn test_estimate_tokens_for_messages() {
    let messages = vec![StoredMessage {
        role: "user".to_string(),
        content: "Hello world".to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: String::new(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }];
    let tokens = estimate_tokens_for_messages(&messages);
    assert!(tokens > 0);
}

#[test]
fn test_force_compress_exact_boundary() {
    // Test with exactly 5 messages (boundary for the > 4 check)
    let history: Vec<ConversationTurn> = (0..5)
        .map(|i| ConversationTurn {
            role: if i == 0 { "system" } else { "user" }.to_string(),
            content: format!("msg_{}", i),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        })
        .collect();
    let result = force_compress_turns(&history);
    assert!(result.len() <= history.len());
}

#[test]
fn test_force_compress_empty_conversation() {
    // History with just system and one message (no "conversation" part)
    let history = vec![
        ConversationTurn {
            role: "system".to_string(),
            content: "You are helpful".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        ConversationTurn {
            role: "user".to_string(),
            content: "hello".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
    ];
    let result = force_compress_turns(&history);
    // With only 2 messages (<=4), should return unchanged
    assert_eq!(result.len(), 2);
}

// --- Additional session coverage tests ---

#[test]
fn test_session_fields_after_create() {
    let session = Session::new("web:chat1", "web", "chat1");
    assert_eq!(session.session_key, "web:chat1");
    assert_eq!(session.channel, "web");
    assert_eq!(session.chat_id, "chat1");
    assert!(!session.busy);
}

#[test]
fn test_session_json_roundtrip() {
    let session = Session::new("web:chat1", "web", "chat1");
    let json = serde_json::to_string(&session).unwrap();
    let parsed: Session = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.session_key, "web:chat1");
    assert_eq!(parsed.channel, "web");
    assert_eq!(parsed.chat_id, "chat1");
}

#[test]
fn test_session_manager_with_default_timeout() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.get_or_create("test-key", "web", "chat1");
    assert_eq!(session.session_key, "test-key");
    assert!(!session.busy);
}

#[test]
fn test_session_manager_set_last_channel() {
    let mgr = SessionManager::with_default_timeout();
    mgr.get_or_create("_default", "cli", "direct");
    mgr.set_last_channel("_default", "discord");
    let session = mgr.get_or_create("_default", "cli", "direct");
    assert_eq!(session.last_channel.as_deref(), Some("discord"));
}

#[test]
fn test_session_manager_set_last_chat_id() {
    let mgr = SessionManager::with_default_timeout();
    mgr.get_or_create("_default", "cli", "direct");
    mgr.set_last_chat_id("_default", "chat-99");
    let session = mgr.get_or_create("_default", "cli", "direct");
    assert_eq!(session.last_chat_id.as_deref(), Some("chat-99"));
}

#[test]
fn test_session_store_new_in_memory() {
    let store = SessionStore::new_in_memory();
    let data = store.get_or_create("test-key");
    assert!(data.messages.is_empty());
}

#[test]
fn test_session_store_set_and_get_history() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("test-key"); // Must create first
    let messages = vec![
        StoredMessage {
            role: "user".to_string(),
            content: "hello".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-01-01T00:00:00Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        StoredMessage {
            role: "assistant".to_string(),
            content: "hi there".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-01-01T00:00:01Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
    ];
    store.set_history("test-key", messages);
    let data = store.get_or_create("test-key");
    assert_eq!(data.messages.len(), 2);
    assert_eq!(data.messages[0].content, "hello");
}

#[test]
fn test_session_store_set_and_get_summary() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("test-key"); // Must create first
    store.set_summary("test-key", "This is a summary of the conversation.");
    let summary = store.get_summary("test-key");
    assert_eq!(summary, "This is a summary of the conversation.");
}

#[test]
fn test_session_store_get_summary_nonexistent() {
    let store = SessionStore::new_in_memory();
    let summary = store.get_summary("nonexistent");
    assert!(summary.is_empty());
}

#[test]
fn test_estimate_tokens_basic() {
    assert_eq!(estimate_tokens(""), 0);
    // ASCII 无密集形态走 len/4 基线，11 chars > 4 → > 0
    assert!(estimate_tokens("hello world") > 0);
}

#[test]
fn test_estimate_tokens_for_turns_basic() {
    let turns = vec![ConversationTurn {
        role: "user".to_string(),
        content: "Hello world".to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: String::new(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }];
    let tokens = estimate_tokens_for_turns(&turns);
    assert!(tokens > 0);
}

#[test]
fn test_estimate_tokens_for_turns_empty() {
    let turns: Vec<ConversationTurn> = vec![];
    let tokens = estimate_tokens_for_turns(&turns);
    assert_eq!(tokens, 0);
}

#[test]
fn test_stored_message_from_conversation_turn() {
    let turn = ConversationTurn {
        role: "user".to_string(),
        content: "hello".to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    };
    let stored: StoredMessage = StoredMessage::from(&turn);
    assert_eq!(stored.role, "user");
    assert_eq!(stored.content, "hello");
    assert_eq!(stored.timestamp, "2026-01-01T00:00:00Z");
}

// --- Additional session coverage ---

#[test]
fn test_session_store_truncate_history() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("test-key");
    let msgs: Vec<StoredMessage> = (0..10)
        .map(|i| StoredMessage {
            role: "user".to_string(),
            content: format!("msg {}", i),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        })
        .collect();
    store.set_history("test-key", msgs);
    store.truncate_history("test-key", 3);
    let data = store.get_or_create("test-key");
    assert_eq!(data.messages.len(), 3);
    assert_eq!(data.messages[0].content, "msg 7");
}

#[test]
fn test_session_store_truncate_empty() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("test-key");
    store.truncate_history("test-key", 5);
    let data = store.get_or_create("test-key");
    assert!(data.messages.is_empty());
}

#[test]
fn test_session_store_truncate_to_zero() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("test-key");
    let msgs: Vec<StoredMessage> = (0..5)
        .map(|i| StoredMessage {
            role: "user".to_string(),
            content: format!("msg {}", i),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        })
        .collect();
    store.set_history("test-key", msgs);
    store.truncate_history("test-key", 0);
    let data = store.get_or_create("test-key");
    assert!(data.messages.is_empty());
}

/// 锁：truncate_history 从头部丢弃 → summary_covers_up_to
/// 同步前移（与 trim_to_limit 同一不变量）。covers 是 1-based（0=仅盖住
/// system prompt），消费端 clamp(1, len)：陈旧大值在截短历史上会 clamp 到
/// len → 整段历史被误判已摘要而丢弃；归零（saturating）= 历史全文发送 +
/// 摘要作浮动上下文，是截断后的诚实形态。
#[test]
fn test_truncate_history_adjusts_summary_covers_up_to() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("tk");

    // 场景 1：covers(6) > 丢弃数(2)，keep 8 → covers 前移到 4。
    store.set_history("tk", stored_msgs(10));
    store.set_summary("tk", "s");
    store.set_summary_covers_up_to("tk", Some(6));
    store.truncate_history("tk", 8);
    let data = store.get_or_create("tk");
    assert_eq!(data.messages.len(), 8);
    assert_eq!(data.summary_covers_up_to, Some(4));

    // 场景 2：covers(6) ≤ 丢弃数(7)，keep 3 → covers 归零（saturating）。
    store.set_history("tk", stored_msgs(10));
    store.set_summary_covers_up_to("tk", Some(6));
    store.truncate_history("tk", 3);
    let data = store.get_or_create("tk");
    assert_eq!(data.messages.len(), 3);
    assert_eq!(data.summary_covers_up_to, Some(0));
}

#[test]
fn test_session_manager_get_or_create_default() {
    let mgr = SessionManager::with_default_timeout();
    let s1 = mgr.get_or_create("_default", "cli", "direct");
    let s2 = mgr.get_or_create("_default", "web", "chat1");
    assert_eq!(s1.session_key, s2.session_key);
}

#[test]
fn test_force_compress_with_many_messages() {
    let mut history: Vec<ConversationTurn> = vec![ConversationTurn {
        role: "system".to_string(),
        content: "You are helpful".to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: String::new(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }];
    for i in 0..20 {
        history.push(ConversationTurn {
            role: if i % 2 == 0 { "user" } else { "assistant" }.to_string(),
            content: format!("message {}", i),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        });
    }
    let result = force_compress_turns(&history);
    // Should be compressed: system + compression note + kept half of conversation + last
    // Original: 1 system + 20 messages = 21 total
    // conversation = 19 messages, mid = 9, kept = 10, plus system + note + last = 13
    assert!(result.len() < history.len());
    assert!(result.len() <= 14);
    assert_eq!(result[0].role, "system");
}

#[test]
fn test_session_store_get_summary_default_empty() {
    let store = SessionStore::new_in_memory();
    let data = store.get_or_create("test-key");
    assert!(data.summary.is_empty());
}

#[test]
fn test_stored_session_debug() {
    let session = StoredSession {
        key: "test-key".to_string(),
        messages: Vec::new(),
        summary: String::new(),
        summary_covers_up_to: None,
        project_id: None,
        project_path: None,
        home_agent_id: None,
        created: chrono::Local::now(),
        updated: chrono::Local::now(),
    };
    let debug_str = format!("{:?}", session);
    assert!(debug_str.contains("test-key"));
}

// ---: summary_covers_up_to field (zero-behavior addition) ---

#[test]
fn test_stored_session_legacy_json_loads_covers_none() {
    // A session file written before `summary_covers_up_to` existed must load
    // without error and default the new field to None (serde default). This is
    // the backward-compatibility guarantee for the refactor.
    let session = StoredSession {
        key: "legacy:key".to_string(),
        messages: Vec::new(),
        summary: "legacy summary".to_string(),
        summary_covers_up_to: Some(7), // set, then strip from JSON below
        project_id: None,
        project_path: None,
        home_agent_id: None,
        created: Local::now(),
        updated: Local::now(),
    };
    let json = serde_json::to_string(&session).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    // Simulate a legacy file: remove the new field entirely.
    assert!(
        value
            .as_object_mut()
            .unwrap()
            .remove("summary_covers_up_to")
            .is_some()
    );
    let legacy_json = serde_json::to_string(&value).unwrap();

    let loaded: StoredSession = serde_json::from_str(&legacy_json).unwrap();
    assert_eq!(loaded.summary, "legacy summary");
    assert!(loaded.summary_covers_up_to.is_none());
}

#[test]
fn test_session_store_summary_covers_up_to_get_set() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("test:key");

    // Default is None.
    assert!(store.get_summary_covers_up_to("test:key").is_none());

    store.set_summary_covers_up_to("test:key", Some(12));
    assert_eq!(store.get_summary_covers_up_to("test:key"), Some(12));

    // Clear back to None.
    store.set_summary_covers_up_to("test:key", None);
    assert!(store.get_summary_covers_up_to("test:key").is_none());
}

#[test]
fn test_session_store_summary_covers_up_to_disk_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    {
        let store = SessionStore::new_with_storage(dir.path());
        store.get_or_create("disk:key");
        store.set_summary("disk:key", "persisted summary");
        store.set_summary_covers_up_to("disk:key", Some(9));
        store.save("disk:key").unwrap();
    }
    // Re-open from disk.
    let store2 = SessionStore::new_with_storage(dir.path());
    assert_eq!(store2.get_summary("disk:key"), "persisted summary");
    assert_eq!(store2.get_summary_covers_up_to("disk:key"), Some(9));
}

#[test]
fn test_session_store_clear_resets_covers_up_to() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("clear:key");
    store.set_summary("clear:key", "temp");
    store.set_summary_covers_up_to("clear:key", Some(5));

    store.clear_session("clear:key");
    assert!(store.get_summary("clear:key").is_empty());
    assert!(store.get_summary_covers_up_to("clear:key").is_none());
}

/// FIX (两存储分叉摸底): "clear" must wipe the on-disk file too.
/// The old version only cleared the in-memory entry, so a gateway restart
/// reloaded the full history from `sessions/*.json` while chat_log had been
/// truncated — the model "remembered" a conversation the user just cleared.
#[test]
fn test_session_store_clear_removes_disk_file_no_revival_after_reload() {
    let dir = tempfile::tempdir().unwrap();
    let key = "clear:disk";
    {
        let store = SessionStore::new_with_storage(dir.path());
        store.get_or_create(key);
        store.set_history(key, stored_msgs(3));
        store.save(key).unwrap();
        assert!(dir.path().join("clear_disk.json").exists(), "seed file");
    }

    let store2 = SessionStore::new_with_storage(dir.path());
    assert_eq!(store2.get_history(key).len(), 3, "seed round-trips");
    store2.clear_session(key);
    // Disk file gone (not just the in-memory copy)…
    assert!(
        !dir.path().join("clear_disk.json").exists(),
        "clear must remove the on-disk store file"
    );
    // …and a fresh store (simulating a gateway restart) sees an EMPTY
    // session — no revival.
    let store3 = SessionStore::new_with_storage(dir.path());
    assert!(
        store3.get_history(key).is_empty(),
        "history must not come back to life after reload"
    );
    // The key stays usable (next turn lazily rebuilds an empty session).
    store3.get_or_create(key);
    assert!(store3.get_history(key).is_empty());
}

// ---.1: store-level C-aware trimming (MAX_STORED_MESSAGES = 1000) ---

fn stored_msgs(n: usize) -> Vec<StoredMessage> {
    (0..n)
        .map(|i| StoredMessage {
            role: "user".to_string(),
            content: format!("m{}", i),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        })
        .collect()
}

#[test]
fn test_trim_to_limit_drops_oldest_adjusts_covers() {
    let mut session = StoredSession {
        key: "k".to_string(),
        messages: stored_msgs(1050),
        summary: "sum".to_string(),
        summary_covers_up_to: Some(1040),
        project_id: None,
        project_path: None,
        home_agent_id: None,
        created: Local::now(),
        updated: Local::now(),
    };
    // overflow = 50, all within the covered prefix (1040 >= 50) → drop 50,
    // covers -= 50. The verbatim tail (original [1040..1050]) survives intact.
    SessionStore::trim_to_limit(&mut session);
    assert_eq!(session.messages.len(), SessionStore::MAX_STORED_MESSAGES);
    assert_eq!(session.summary_covers_up_to, Some(1040 - 50));
    // Oldest 50 dropped → first remaining is m50.
    assert_eq!(session.messages[0].content, "m50");
    // Tail preserved (last message unchanged).
    assert_eq!(session.messages.last().unwrap().content, "m1049");
}

#[test]
fn test_trim_to_limit_no_drop_without_summary() {
    let mut session = StoredSession {
        key: "k".to_string(),
        messages: stored_msgs(1050),
        summary: String::new(),
        summary_covers_up_to: None,
        project_id: None,
        project_path: None,
        home_agent_id: None,
        created: Local::now(),
        updated: Local::now(),
    };
    // No summary → no covered prefix → dropping would lose verbatim context.
    // Refuse to trim rather than silently lose data.
    SessionStore::trim_to_limit(&mut session);
    assert_eq!(session.messages.len(), 1050);
    assert!(session.summary_covers_up_to.is_none());
}

#[test]
fn test_trim_to_limit_never_touches_verbatim_tail() {
    // covers (10) < overflow (50): can only drop 10 (the covered prefix),
    // never reach into the verbatim tail. (Degenerate config — in practice
    // tail ≈ K_target ≪ 1000 so overflow < covers always — but the clamp must
    // hold defensively.)
    let mut session = StoredSession {
        key: "k".to_string(),
        messages: stored_msgs(1050),
        summary: "sum".to_string(),
        summary_covers_up_to: Some(10),
        project_id: None,
        project_path: None,
        home_agent_id: None,
        created: Local::now(),
        updated: Local::now(),
    };
    SessionStore::trim_to_limit(&mut session);
    assert_eq!(session.messages.len(), 1040); // dropped only 10
    assert_eq!(session.summary_covers_up_to, Some(0));
    // First 10 dropped → first remaining is m10.
    assert_eq!(session.messages[0].content, "m10");
}

#[test]
fn test_trim_to_limit_under_limit_noop() {
    let mut session = StoredSession {
        key: "k".to_string(),
        messages: stored_msgs(500),
        summary: "sum".to_string(),
        summary_covers_up_to: Some(100),
        project_id: None,
        project_path: None,
        home_agent_id: None,
        created: Local::now(),
        updated: Local::now(),
    };
    SessionStore::trim_to_limit(&mut session);
    assert_eq!(session.messages.len(), 500);
    assert_eq!(session.summary_covers_up_to, Some(100));
}

#[test]
fn test_set_history_trims_and_adjusts_covers() {
    // Integration: set_history applies trim; accessors reflect it.
    let store = SessionStore::new_in_memory();
    store.get_or_create("k");
    store.set_summary_covers_up_to("k", Some(1040));
    store.set_history("k", stored_msgs(1050));
    assert_eq!(
        store.get_history("k").len(),
        SessionStore::MAX_STORED_MESSAGES
    );
    assert_eq!(store.get_summary_covers_up_to("k"), Some(1040 - 50));
}

#[test]
fn test_save_path_order_keeps_covers_coherent_after_trim() {
    // Regression for the save-clobbers-trim bug found in verification: the
    // AgentLoop save path must set the cache BEFORE set_history. Replicates
    // that ordering and verifies a long history (>MAX_STORED_MESSAGES) trims
    // coherently — covers_up_to is decremented to match the dropped oldest
    // messages, so the verbatim tail survives. The OLD order (history then
    // cache) overwrote the trim's adjustment, leaving covers too large and
    // dropping the verbatim tail.
    // 注：这里模拟的是 store 层的纯 trim 数学——`instance_covers` 是任意
    // 模拟值（6 只是个示意尾巴长度），真实边界由 compact 域按 token 预算
    // （compact_keep_recent_tokens，缺省 20000）算出，与本测试无关。
    let store = SessionStore::new_in_memory();
    store.get_or_create("long:k");
    let instance_covers = 1050 - 6; // 模拟任意 covers（尾巴 6 条）
    // Save-path order: cache first, then history.
    store.set_summary("long:k", "summary text");
    store.set_summary_covers_up_to("long:k", Some(instance_covers));
    store.set_history("long:k", stored_msgs(1050));

    let final_covers = store
        .get_summary_covers_up_to("long:k")
        .expect("covers set");
    let final_len = store.get_history("long:k").len();
    assert_eq!(final_len, SessionStore::MAX_STORED_MESSAGES); // trimmed to 1000
    // covers decremented by the 50 dropped oldest: 1044 -> 994.
    assert_eq!(final_covers, instance_covers - 50);
    // Verbatim tail (simulated 6-message tail) survives: len - covers == 6.
    assert_eq!(
        final_len - final_covers,
        6,
        "verbatim tail must survive trim"
    );
}

#[test]
fn test_session_store_disk_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(tmp.path());

    store.get_or_create("web:chat1");
    let messages: Vec<StoredMessage> = (0..5)
        .map(|i| StoredMessage {
            role: if i % 2 == 0 { "user" } else { "assistant" }.to_string(),
            content: format!("Message {}", i),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: chrono::Local::now().to_rfc3339(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        })
        .collect();
    store.set_history("web:chat1", messages);
    store.set_summary("web:chat1", "A summary of the conversation");
    store.save("web:chat1").unwrap();

    // Create a new store from the same disk to verify persistence
    let store2 = SessionStore::new_with_storage(tmp.path());
    let loaded = store2.get_history("web:chat1");
    assert_eq!(loaded.len(), 5);
    assert_eq!(
        store2.get_summary("web:chat1"),
        "A summary of the conversation"
    );
}

#[test]
fn test_session_store_disk_corrupted_file() {
    let tmp = tempfile::tempdir().unwrap();
    // Write a corrupted JSON file
    let corrupted_path = tmp.path().join("corrupted.json");
    std::fs::write(&corrupted_path, "not valid json").unwrap();

    // Should not panic on load
    let store = SessionStore::new_with_storage(tmp.path());
    assert!(store.is_empty());
}

#[test]
fn test_session_store_disk_save_invalid_chars() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(tmp.path());
    store.get_or_create("test/session");

    // Keys with slashes should be sanitized for filename
    let result = store.save("test/session");
    assert!(result.is_ok());
}

#[test]
fn test_session_store_remove_with_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(tmp.path());
    store.get_or_create("key1");
    store.set_summary("key1", "summary1");

    let removed = store.remove("key1");
    assert!(removed.is_some());
    assert!(!store.contains("key1"));
    assert!(store.get_history("key1").is_empty());
}

#[test]
fn test_cleanup_old_sessions_keeps_recent_deletes_old() {
    use chrono::Duration;
    use std::fs;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let store = SessionStore::new_with_storage(&dir);

    // Save a recent session normally.
    store.get_or_create("recent:key");
    store.set_history(
        "recent:key",
        vec![StoredMessage {
            role: "user".to_string(),
            content: "hi".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-06-18T00:00:00Z".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        }],
    );
    store.save("recent:key").unwrap();

    // Manually craft an old session file by saving then back-dating the
    // `updated` field to 30 days ago.
    let old_key = "old:key".to_string();
    let old_filename = sanitize_filename(&old_key) + ".json";
    let old_path = dir.join(&old_filename);
    let old_snapshot = serde_json::json!({
        "key": old_key,
        "messages": [],
        "summary": "",
        "created": (Local::now() - Duration::days(40)).to_rfc3339(),
        "updated": (Local::now() - Duration::days(30)).to_rfc3339(),
    });
    fs::write(&old_path, old_snapshot.to_string()).unwrap();

    // Sanity: both files exist before cleanup.
    assert!(dir.join(sanitize_filename("recent:key") + ".json").exists());
    assert!(old_path.exists());

    let deleted = store.cleanup_old_sessions(7);

    // Only the old file should be removed.
    assert_eq!(deleted, 1);
    assert!(dir.join(sanitize_filename("recent:key") + ".json").exists());
    assert!(!old_path.exists());
    // The recent session should still be present.
    assert!(store.contains("recent:key"));
    // The old session was never loaded into memory by us, but if it had been,
    // cleanup would have dropped it.
}

#[test]
fn test_cleanup_old_sessions_in_memory_returns_zero() {
    // In-memory stores have no disk to clean; must return 0 without panicking.
    let store = SessionStore::new_in_memory();
    store.get_or_create("mem:key");
    let deleted = store.cleanup_old_sessions(7);
    assert_eq!(deleted, 0);
    assert!(store.contains("mem:key"));
}

#[test]
fn test_cleanup_old_sessions_skips_corrupt_json() {
    use std::fs;

    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let store = SessionStore::new_with_storage(&dir);

    // Write a corrupt JSON file (invalid syntax) — cleanup should skip it.
    let corrupt_path = dir.join("corrupt.json");
    fs::write(&corrupt_path, "{not valid json}").unwrap();

    // Write a valid JSON missing the `updated` field — cleanup should skip it too.
    let no_updated_path = dir.join("no_updated.json");
    fs::write(&no_updated_path, r#"{"key":"x","messages":[]}"#).unwrap();

    let deleted = store.cleanup_old_sessions(7);

    // Neither file should be deleted.
    assert_eq!(deleted, 0);
    assert!(corrupt_path.exists());
    assert!(no_updated_path.exists());
}

#[test]
fn test_session_store_len_empty_combined() {
    let store = SessionStore::new_in_memory();
    assert!(store.is_empty());
    assert_eq!(store.len(), 0);

    store.get_or_create("key1");
    assert!(!store.is_empty());
    assert_eq!(store.len(), 1);

    store.get_or_create("key2");
    assert_eq!(store.len(), 2);
}

#[test]
fn test_session_store_get_or_create_multiple() {
    let store = SessionStore::new_in_memory();
    let s1 = store.get_or_create("key1");
    assert!(s1.messages.is_empty());

    // Second call returns existing
    let s2 = store.get_or_create("key1");
    assert!(s2.messages.is_empty());
}

#[test]
fn test_session_store_truncate_exact() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("key1");
    let msgs: Vec<StoredMessage> = (0..5)
        .map(|i| StoredMessage {
            role: "user".to_string(),
            content: format!("msg {}", i),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        })
        .collect();
    store.set_history("key1", msgs);

    // Truncate to exactly 3
    store.truncate_history("key1", 3);
    let history = store.get_history("key1");
    assert_eq!(history.len(), 3);
    assert_eq!(history[0].content, "msg 2");
    assert_eq!(history[2].content, "msg 4");
}

#[test]
fn test_stored_message_from_conversation_turn_with_tools() {
    let turn = ConversationTurn {
        role: "assistant".to_string(),
        content: "Using tool".to_string(),
        tool_calls: vec![crate::types::ToolCallInfo {
            id: "tc_1".to_string(),
            name: "read_file".to_string(),
            arguments: r#"{"path":"/test"}"#.to_string(),
        }],
        tool_call_id: Some("tc_1".to_string()),
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    };

    let stored: StoredMessage = StoredMessage::from(&turn);
    assert_eq!(stored.role, "assistant");
    assert_eq!(stored.content, "Using tool");
    assert_eq!(stored.tool_calls.len(), 1);
    assert_eq!(stored.tool_calls[0].id, "tc_1");
    assert_eq!(stored.tool_call_id, Some("tc_1".to_string()));
}

#[test]
fn test_stored_message_into_conversation_turn() {
    let stored = StoredMessage {
        role: "user".to_string(),
        content: "Hello".to_string(),
        tool_calls: vec![StoredToolCall {
            id: "tc_1".to_string(),
            name: "echo".to_string(),
            arguments: "{}".to_string(),
        }],
        tool_call_id: None,
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    };

    let turn: ConversationTurn = ConversationTurn::from(stored);
    assert_eq!(turn.role, "user");
    assert_eq!(turn.content, "Hello");
    assert_eq!(turn.tool_calls.len(), 1);
    assert_eq!(turn.tool_calls[0].name, "echo");
}

#[test]
fn test_stored_tool_call_debug() {
    let tc = StoredToolCall {
        id: "tc_1".to_string(),
        name: "tool1".to_string(),
        arguments: "{}".to_string(),
    };
    let debug_str = format!("{:?}", tc);
    assert!(debug_str.contains("tc_1"));
    assert!(debug_str.contains("tool1"));
}

#[test]
fn test_estimate_tokens_for_messages_empty() {
    let messages: Vec<StoredMessage> = Vec::new();
    assert_eq!(estimate_tokens_for_messages(&messages), 0);
}

#[test]
fn test_estimate_tokens_for_messages_with_content() {
    let messages = vec![StoredMessage {
        role: "user".to_string(),
        content: "Hello world".to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: String::new(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }];
    let tokens = estimate_tokens_for_messages(&messages);
    assert!(tokens > 0);
}

#[test]
fn test_session_manager_cleanup_with_custom_timeout() {
    let manager = SessionManager::new(std::time::Duration::from_secs(0)); // Immediate timeout
    manager.get_or_create("s1", "web", "chat1");
    manager.get_or_create("s2", "web", "chat2");

    // With 0 timeout, sessions should be expired immediately
    // Just verify it doesn't panic
    manager.cleanup_expired();
}

#[test]
fn test_session_manager_set_busy_and_check() {
    let manager = SessionManager::new(std::time::Duration::from_secs(3600));
    let session = manager.get_or_create("s1", "web", "chat1");
    assert!(!session.busy);

    manager.set_busy("s1", true);
    assert_eq!(manager.is_busy("s1"), Some(true));

    manager.set_busy("s1", false);
    assert_eq!(manager.is_busy("s1"), Some(false));
}

#[test]
fn test_session_manager_set_busy_nonexistent() {
    let manager = SessionManager::new(std::time::Duration::from_secs(3600));
    // Should not panic, returns false
    assert!(!manager.set_busy("nonexistent", true));
}

#[test]
fn test_session_manager_get_session_nonexistent() {
    let manager = SessionManager::new(std::time::Duration::from_secs(3600));
    assert!(manager.is_busy("nonexistent").is_none());
}

#[test]
fn test_sanitize_filename_special_chars() {
    assert_eq!(sanitize_filename("web:chat1"), "web_chat1");
    assert_eq!(sanitize_filename("a/b\\c"), "a_b_c");
    assert_eq!(sanitize_filename("normal"), "normal");
}

#[test]
fn test_session_store_new_with_storage_creates_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let sub_dir = tmp.path().join("sessions");
    let store = SessionStore::new_with_storage(&sub_dir);
    assert!(sub_dir.exists());
    assert!(store.is_empty());
}

#[test]
fn test_force_compress_three_messages() {
    let history = vec![
        ConversationTurn {
            role: "system".to_string(),
            content: "You are helpful".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        ConversationTurn {
            role: "user".to_string(),
            content: "hello".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
        ConversationTurn {
            role: "assistant".to_string(),
            content: "hi".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        },
    ];
    // 3 messages (<=4), should return unchanged
    let result = force_compress_turns(&history);
    assert_eq!(result.len(), 3);
}

#[test]
fn test_force_compress_preserves_system_and_last() {
    let mut history: Vec<ConversationTurn> = vec![ConversationTurn {
        role: "system".to_string(),
        content: "System prompt".to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: String::new(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }];
    for i in 0..10 {
        history.push(ConversationTurn {
            role: "user".to_string(),
            content: format!("msg {}", i),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: String::new(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        });
    }
    let result = force_compress_turns(&history);
    assert_eq!(result[0].content, "System prompt");
    assert!(result[1].content.contains("Emergency compression"));
    assert_eq!(result.last().unwrap().content, "msg 9");
}

#[test]
fn test_session_store_get_or_create_creates_with_timestamps() {
    let store = SessionStore::new_in_memory();
    let session = store.get_or_create("test:ts");
    assert!(session.created <= Local::now());
    assert!(session.updated <= Local::now());
}

#[test]
fn test_session_store_get_history_nonexistent_key() {
    let store = SessionStore::new_in_memory();
    let history = store.get_history("nonexistent");
    assert!(history.is_empty());
}

#[test]
fn test_stored_session_default_summary() {
    let store = SessionStore::new_in_memory();
    let session = store.get_or_create("test:default");
    assert!(session.summary.is_empty());
}

#[test]
fn test_session_manager_cleanup_expired_with_timeout_expired() {
    let mgr = SessionManager::new(Duration::from_millis(10));
    mgr.get_or_create("web:chat1", "web", "chat1");
    mgr.get_or_create("web:chat2", "web", "chat2");

    // Force sessions into the past
    {
        let mut s1 = mgr.sessions.get_mut("web:chat1").unwrap();
        s1.last_active = Local::now() - chrono::Duration::seconds(60);
    }
    {
        let mut s2 = mgr.sessions.get_mut("web:chat2").unwrap();
        s2.last_active = Local::now() - chrono::Duration::seconds(60);
    }

    let removed = mgr.cleanup_expired_with_timeout(Duration::from_millis(10));
    assert_eq!(removed.len(), 2);
    assert!(mgr.is_empty());
}

/// 红证：时钟回拨（last_active 在未来）不得误清活跃会话。
/// 修复前 `elapsed.num_seconds() as u64` 把负差值回绕成巨值恒真——NTP 步进
/// 校正、跨机 workspace 迁移恢复（他机时钟超前）场景下，刚活跃的会话被
/// cleanup_expired_with_timeout 立即摘除（对话上下文丢失）。与
/// （cron next_run 裸加法回绕）同族：有符号差值严禁塞进
/// 无符号比较。保号比较后负差值 → false（保留）。
#[test]
fn test_session_manager_cleanup_keeps_session_with_future_last_active() {
    let mgr = SessionManager::new(Duration::from_secs(30));
    mgr.get_or_create("web:chat1", "web", "chat1");

    // 时钟回拨场景：last_active 在「本地 now」之后 1 小时。
    {
        let mut s = mgr.sessions.get_mut("web:chat1").unwrap();
        s.last_active = Local::now() + chrono::Duration::hours(1);
    }

    let removed = mgr.cleanup_expired_with_timeout(Duration::from_secs(30));
    assert!(
        removed.is_empty(),
        "last_active 在未来的会话（时钟回拨/跨机迁移）不得被误清"
    );
    assert!(mgr.contains("web:chat1"));
}

#[test]
fn test_session_manager_multiple_sessions() {
    let mgr = SessionManager::with_default_timeout();
    mgr.get_or_create("web:chat1", "web", "chat1");
    mgr.get_or_create("web:chat2", "web", "chat2");
    mgr.get_or_create("rpc:chat3", "rpc", "chat3");

    assert_eq!(mgr.len(), 3);
    assert!(mgr.contains("web:chat1"));
    assert!(mgr.contains("web:chat2"));
    assert!(mgr.contains("rpc:chat3"));

    mgr.remove("web:chat1");
    assert_eq!(mgr.len(), 2);
    assert!(!mgr.contains("web:chat1"));
}

#[test]
fn test_session_store_disk_save_and_reload_multiple() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path());

    for i in 0..3 {
        let key = format!("multi:key{}", i);
        store.get_or_create(&key);
        store.set_summary(&key, &format!("Summary {}", i));
        store.save(&key).unwrap();
    }

    // Reload
    let store2 = SessionStore::new_with_storage(dir.path());
    assert_eq!(store2.len(), 3);
    for i in 0..3 {
        let key = format!("multi:key{}", i);
        assert!(store2.contains(&key));
        assert_eq!(store2.get_summary(&key), format!("Summary {}", i));
    }
}

// ---------------------------------------------------------------------------
// (projection prune): compaction pressure measures the projection.
// ---------------------------------------------------------------------------

/// Compaction decisions must reflect what the PROVIDER sees (the folded
/// projection), not the raw originals - otherwise large originals kept in
/// history would over-trigger summarization even though the request context
/// stays bounded.
#[test]
fn test_estimate_tokens_projected_bounded() {
    let big: String = "k".repeat(20_000);
    let turns = vec![ConversationTurn {
        role: "tool".to_string(),
        content: big.clone(),
        tool_calls: Vec::new(),
        tool_call_id: Some("tc_1".to_string()),
        timestamp: String::new(),
        reasoning_content: None,
        tool_name: Some("exec".to_string()),
        tool_result_projection: None,
        image_refs: Vec::new(),
    }];
    let raw = super::estimate_tokens(&big);
    let projected = super::estimate_tokens_for_turns_projected(&turns);
    assert!(
        projected < raw,
        "projected estimate ({projected}) must be below the raw estimate ({raw})"
    );
    // The projection itself is bounded by the prune budget (head+marker+tail).
    assert!(projected < 3_000, "projected estimate stays bounded");
    // Non-tool content is estimated verbatim.
    let plain = vec![ConversationTurn {
        role: "user".to_string(),
        content: big.clone(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: String::new(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }];
    assert_eq!(
        super::estimate_tokens_for_turns_projected(&plain),
        super::estimate_tokens(&big)
    );
}

// ---------------------------------------------------------------------------
// 自愈重建（TTL 生命周期不对称修复）: store json 被 7 天 TTL 清理
// （或缺失）而 chat_log 还活着 → get_or_create 重放 jsonl，而不是新建一个
// 空的失忆会话。夹具刻意是"脏数据"（不对称机制在野外产出的真实状态）——
// 干净夹具正是这类 bug 在此前几轮测试里始终不可见的原因。
// ---------------------------------------------------------------------------

/// Store 缺 + jsonl 在 → 重放 user/assistant 行（空 assistant 跳过），
/// 时间戳沿用 jsonl 原值，重建立即落盘（crash-safe），二次访问走内存。
#[test]
fn test_get_or_create_rebuilds_from_chat_log_when_store_missing() {
    let key = "test:rebuild:store-missing";
    crate::chat_log::delete_chat_log(key); // clean slate
    crate::chat_log::append_chat_log(key, "user", "第一问");
    // 纯 tool_calls 中间态（空 assistant）：chat_log 里可能有，重放必须跳过
    crate::chat_log::append_chat_log(key, "assistant", "");
    crate::chat_log::append_chat_log(key, "assistant", "第一答");
    let (rows, total, _, _) = crate::chat_log::read_chat_log(key, 10, None);
    assert_eq!(total, 3);

    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path()); // 空目录：无 store 文件
    let session = store.get_or_create(key);

    assert_eq!(session.messages.len(), 2, "空 assistant 中间态必须被跳过");
    assert_eq!(session.messages[0].role, "user");
    assert_eq!(session.messages[0].content, "第一问");
    assert_eq!(session.messages[1].role, "assistant");
    assert_eq!(session.messages[1].content, "第一答");
    // 时间戳沿用 jsonl 原值（重建不得重盖时间戳）
    assert_eq!(
        session.messages[0].timestamp,
        rows[0]["timestamp"].as_str().unwrap()
    );
    assert_eq!(
        session.messages[1].timestamp,
        rows[2]["timestamp"].as_str().unwrap()
    );
    // TTL 记账：updated=now，重建后的文件能活过新一轮 7 天
    assert!(session.updated > session.created);

    // 重建立即持久化：第二个实例直接从磁盘加载，不发生二次重建
    assert!(store.file_exists(key));
    let store2 = SessionStore::new_with_storage(dir.path());
    assert_eq!(store2.get_or_create(key).messages.len(), 2);

    crate::chat_log::delete_chat_log(key); // cleanup
}

/// Store 文件在（场景：文件在 store 构造后才出现）→ 磁盘回退获胜，
/// 绝不用 jsonl 重放覆盖活上下文。
#[test]
fn test_get_or_create_no_rebuild_when_store_file_exists() {
    let key = "test:rebuild:store-wins";
    crate::chat_log::delete_chat_log(key);
    // jsonl 内容与 store 内容刻意不同：谁赢一目了然
    crate::chat_log::append_chat_log(key, "user", "jsonl 独有内容");

    let dir = tempfile::tempdir().unwrap();
    // 先构造（目录为空，不加载任何东西），再让文件出现 → 走磁盘回退层。
    // 种子直接手写 store 文件：任何走 get_or_create 的种子路径都会先撞上
    // 重建层（jsonl 已在），把夹具污染成"jsonl 内容 + 追加"的混合体。
    let store = SessionStore::new_with_storage(dir.path());
    let store_path = dir.path().join(format!("{}.json", sanitize_filename(key)));
    let session_json = serde_json::to_string_pretty(&StoredSession {
        key: key.to_string(),
        messages: vec![StoredMessage {
            role: "user".to_string(),
            content: "store 独有内容".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-08-25T00:00:00+08:00".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        }],
        summary: String::new(),
        summary_covers_up_to: None,
        project_id: None,
        project_path: None,
        home_agent_id: None,
        created: Local::now(),
        updated: Local::now(),
    })
    .unwrap();
    std::fs::write(&store_path, session_json).unwrap();

    let session = store.get_or_create(key);
    assert_eq!(session.messages.len(), 1);
    assert_eq!(session.messages[0].content, "store 独有内容");
    assert!(
        !session.messages.iter().any(|m| m.content.contains("jsonl")),
        "jsonl 重放不得覆盖在盘的 store 上下文"
    );

    crate::chat_log::delete_chat_log(key); // cleanup
}

/// 双侧都没有 → 行为不变：空会话，且不落盘空文件。
#[test]
fn test_get_or_create_fresh_key_without_log_stays_empty() {
    let key = "test:rebuild:fresh-no-log";
    crate::chat_log::delete_chat_log(key); // 确保无 jsonl
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path());
    let session = store.get_or_create(key);
    assert!(session.messages.is_empty());
    assert!(
        !store.file_exists(key),
        "无内容可重放时不得写出空 store 文件"
    );
    crate::chat_log::delete_chat_log(key); // cleanup
}

/// BUG-20261115-021：sidecar 损坏（非法 JSON）时 get_or_create 必须走
/// 自愈重建（chat_log 重放）而非静默空会话。修复前 Z1 回退臂
/// `if let Ok(..) && let Ok(..)` 双重静默吞掉解析失败、静默落穿——函数
/// 行为上重建路径本来就通，但损坏信号完全不可见，且随后的 save 会用
/// 重建内容覆盖原文件、销毁损坏证据。本测试锁函数性行为：损坏 sidecar
/// 不得吞掉 chat_log 历史，重建后照常持久化（warn 信号由代码审查保证，
/// tracing 断言不进单测）。
#[test]
fn test_get_or_create_corrupt_sidecar_rebuilds_from_chat_log() {
    let key = "test:rebuild:corrupt-sidecar";
    crate::chat_log::delete_chat_log(key); // clean slate
    crate::chat_log::append_chat_log(key, "user", "损坏前的问题");
    crate::chat_log::append_chat_log(key, "assistant", "损坏前的回答");

    let dir = tempfile::tempdir().unwrap();
    // 先构造（目录空，不加载任何东西），再让损坏的 store 文件出现 →
    // get_or_create 走 Z1 磁盘回退臂撞损坏文件，必须落穿自愈重建。
    let store = SessionStore::new_with_storage(dir.path());
    let store_path = dir.path().join(format!("{}.json", sanitize_filename(key)));
    std::fs::write(&store_path, "{corrupted sidecar").unwrap();

    let session = store.get_or_create(key);
    assert_eq!(
        session.messages.len(),
        2,
        "损坏 sidecar 不得吞掉 chat_log 历史"
    );
    assert_eq!(session.messages[0].content, "损坏前的问题");
    assert_eq!(session.messages[1].content, "损坏前的回答");
    // 重建后立即持久化（覆盖损坏文件，crash-safe）；第二个实例直接从
    // 磁盘拿到重建结果，不再二次重建。
    assert!(store.file_exists(key));
    let store2 = SessionStore::new_with_storage(dir.path());
    assert_eq!(store2.get_or_create(key).messages.len(), 2);

    crate::chat_log::delete_chat_log(key); // cleanup
}

/// BUG-20261115-021：load_from_disk 一坏一好 → 好的照常载入、坏的跳过。
/// 装载语义与修复前一致（跳坏文件不 panic），warn 是唯一新增信号——
/// 本测试钉语义不变：损坏文件不得拖累同目录健康 sidecar 的装载。
#[test]
fn test_load_from_disk_corrupt_sidecar_skipped_good_loaded() {
    let dir = tempfile::tempdir().unwrap();
    let good_key = "test:load:good";
    let good_path = dir
        .path()
        .join(format!("{}.json", sanitize_filename(good_key)));
    let good = StoredSession {
        key: good_key.to_string(),
        messages: vec![StoredMessage {
            role: "user".to_string(),
            content: "好的会话".to_string(),
            tool_calls: Vec::new(),
            tool_call_id: None,
            timestamp: "2026-11-15T00:00:00+08:00".to_string(),
            reasoning_content: None,
            tool_name: None,
            tool_result_projection: None,
            image_refs: Vec::new(),
        }],
        summary: String::new(),
        summary_covers_up_to: None,
        project_id: None,
        project_path: None,
        home_agent_id: None,
        created: Local::now(),
        updated: Local::now(),
    };
    std::fs::write(&good_path, serde_json::to_string(&good).unwrap()).unwrap();
    let corrupt_path = dir
        .path()
        .join(format!("{}.json", sanitize_filename("test:load:corrupt")));
    std::fs::write(&corrupt_path, "not valid json").unwrap();

    let store = SessionStore::new_with_storage(dir.path());
    assert_eq!(store.len(), 1, "损坏 sidecar 跳过、好的照常载入");
    assert_eq!(store.get_or_create(good_key).messages.len(), 1);
}

/// 纯内存 store（无 storage_dir）不做重建——它既不落盘也不被 TTL 清理，
/// 且重放会触碰全局路径管理器（测试环境下即真实 sessions_log_dir）。
#[test]
fn test_in_memory_store_never_rebuilds_from_chat_log() {
    let key = "test:rebuild:in-memory-gate";
    crate::chat_log::delete_chat_log(key);
    crate::chat_log::append_chat_log(key, "user", "有 jsonl 但 store 无盘目录");
    let store = SessionStore::new_in_memory();
    let session = store.get_or_create(key);
    assert!(session.messages.is_empty(), "重建必须门控在 storage_dir 上");
    crate::chat_log::delete_chat_log(key); // cleanup
}

/// ×self-heal 交互修复回归锁（agent-bench context_integrity 实证，
/// ）：process_admitted 的物化顺序契约——`get_or_create` 必须先于
/// 本轮 user 行落盘。物化先行 ⇒ 内存命中短路 ⇒ 重建分支不可达 ⇒ 本轮 user
/// 行不被回放进模型上下文（run_with_trace 只 add 一次）。不物化则重建把它
/// 回放 + 再 add = 首轮请求用户消息重复（生产 bug 形态）。
#[test]
fn test_materialize_before_user_row_write_prevents_inflight_replay() {
    let key = "test:rebuild:materialize-first";
    crate::chat_log::delete_chat_log(key);
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path());

    // ① 物化先行（process_admitted 修复后的顺序）：store 条目先进内存。
    let materialized = store.get_or_create(key);
    assert!(materialized.messages.is_empty());
    // 空条目只进内存，不落盘（与 fresh-key 行为一致）
    assert!(!store.file_exists(key));

    // ② 早落盘：本轮 user 行进 chat_log。
    crate::chat_log::append_chat_log(key, "user", "本轮用户消息");

    // ③ get_or_create_instance 同款调用：内存命中 → 不得触发重建回放。
    let session = store.get_or_create(key);
    assert!(
        session.messages.is_empty(),
        "物化后本轮 user 行不得经重建回放进模型上下文（否则 run_with_trace 再 add 一次 = 首轮重复）"
    );

    // 对照组：不物化的 store 撞同一 jsonl → 重建回放发生（旧行为，即 bug 形态）。
    let store2 = SessionStore::new_with_storage(dir.path());
    let replayed = store2.get_or_create(key);
    assert_eq!(
        replayed.messages.len(),
        1,
        "对照组必须复现回放，否则回归锁失效"
    );
    assert_eq!(replayed.messages[0].content, "本轮用户消息");

    crate::chat_log::delete_chat_log(key); // cleanup
}

/// 超长 jsonl 只重放最新 MAX_STORED_MESSAGES 行（与 store 自身的截断上限
/// 同源）——重建恢复的是模型的工作尾部，不是无界档案。
#[test]
fn test_rebuild_caps_at_max_stored_messages_keeps_newest() {
    let key = "test:rebuild:cap";
    crate::chat_log::delete_chat_log(key);
    // 一次性写入 MAX+5 行（逐行 append 会对真实 sessions_log_dir 开关文件
    // 1000+ 次，没必要）
    let log_path = nemesis_path::default_path_manager()
        .sessions_log_dir()
        .join(format!("{}.jsonl", key.replace(':', "_")));
    std::fs::create_dir_all(log_path.parent().unwrap()).unwrap();
    let mut lines = String::new();
    for i in 0..(SessionStore::MAX_STORED_MESSAGES + 5) {
        let entry = serde_json::json!({
            "role": "user",
            "content": format!("row {}", i),
            "timestamp": "2026-08-25T00:00:00+08:00",
        });
        lines.push_str(&entry.to_string());
        lines.push('\n');
    }
    std::fs::write(&log_path, lines).unwrap();

    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path());
    let session = store.get_or_create(key);

    assert_eq!(session.messages.len(), SessionStore::MAX_STORED_MESSAGES);
    // 留下的是最新尾部
    assert_eq!(
        session.messages.last().unwrap().content,
        format!("row {}", SessionStore::MAX_STORED_MESSAGES + 4)
    );

    crate::chat_log::delete_chat_log(key); // cleanup
}

// ---------------------------------------------------------------------------
// management-op regression pins: clear/delete must leave BOTH
// stores empty, and the self-heal rebuild layer must NOT resurrect content
// the user asked to remove. The compositions below mirror the exact call
// sequences the Dashboard handlers run (handlers/sessions.rs).
// ---------------------------------------------------------------------------

#[test]
fn test_cleared_session_does_not_resurrect_via_rebuild() {
    // Handler "clear" sequence: truncate jsonl FIRST, then drop the store
    // entry. A subsequent get_or_create must yield an EMPTY session — the
    // truncated jsonl has nothing to replay.
    let key = format!(
        "test:mgmt:clear:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    crate::chat_log::append_chat_log(&key, "user", "secret to forget");
    crate::chat_log::append_chat_log(&key, "assistant", "ok noted");

    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path());
    // Materialize + persist so the store json exists (dirty-data shape).
    store.get_or_create(&key);
    store.add_message(&key, "user", "secret to forget");
    store.add_message(&key, "assistant", "ok noted");
    let _ = store.save(&key);

    // The clear sequence.
    crate::chat_log::clear_chat_log(&key).unwrap();
    store.clear_session(&key);

    let after = store.get_or_create(&key);
    assert!(
        after.messages.is_empty(),
        "cleared session resurrected via rebuild: {:?}",
        after.messages
    );
    crate::chat_log::delete_chat_log(&key); // cleanup
}

#[test]
fn test_deleted_session_does_not_resurrect_via_rebuild() {
    // Handler "delete" sequence: store.delete_session removes the in-memory
    // entry, the store json AND the jsonl. A subsequent get_or_create must
    // yield an EMPTY session.
    let key = format!(
        "test:mgmt:delete:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    crate::chat_log::append_chat_log(&key, "user", "gone after delete");

    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path());
    store.get_or_create(&key);
    store.add_message(&key, "user", "gone after delete");
    let _ = store.save(&key);

    store.delete_session(&key);

    let after = store.get_or_create(&key);
    assert!(
        after.messages.is_empty(),
        "deleted session resurrected via rebuild: {:?}",
        after.messages
    );
    crate::chat_log::delete_chat_log(&key); // cleanup
}

// ---------------------------------------------------------------------------
// branch coverage (capture, save/load edge arms, migrate, cleanup)
// ---------------------------------------------------------------------------

/// The ONLY `CaptureSink::init` caller in this test binary: after it runs the
/// capture branches in set_history/add_message are live, and a shrinking
/// set_history must auto-flush the write timeline to disk.
#[test]
fn test_capture_records_session_writes_when_enabled() {
    let cap_dir = tempfile::tempdir().unwrap();
    crate::capture_sink::CaptureSink::init(cap_dir.path().to_path_buf(), true);
    assert!(crate::capture_sink::CaptureSink::enabled());

    let store = SessionStore::new_in_memory();
    store.get_or_create("cap:key");
    store.set_history("cap:key", stored_msgs(3)); // growth: overwrite=false
    store.add_message("cap:key", "user", "hello"); // append capture
    // Shrink -> overwrite_detected=true -> immediate flush to disk.
    store.set_history("cap:key", stored_msgs(1));

    let base = cap_dir.path().join("logs").join("capture").join("cap_key");
    let entries: Vec<_> = std::fs::read_dir(&base).unwrap().collect();
    assert_eq!(
        entries.len(),
        1,
        "overwrite should have flushed exactly once"
    );
    let edir = entries[0].as_ref().unwrap().path();
    assert!(
        edir.to_string_lossy().contains("session_overwrite"),
        "flush dir: {}",
        edir.display()
    );
    assert!(
        edir.join("02.session_writes.jsonl").exists(),
        "write timeline must be on disk"
    );
}

/// `hash_messages` is stable for identical (role, content) sequences and
/// distinct for different ones.
#[test]
fn test_hash_messages_stable_and_distinct() {
    let a = stored_msgs(2);
    let b = stored_msgs(2);
    assert_eq!(
        SessionStore::hash_messages(&a),
        SessionStore::hash_messages(&b)
    );
    let c = stored_msgs(3);
    assert_ne!(
        SessionStore::hash_messages(&a),
        SessionStore::hash_messages(&c)
    );
    assert!(
        !SessionStore::hash_messages(&[]).is_empty(),
        "16-hex digits"
    );
}

/// `sanitize_session_id` keeps [A-Za-z0-9_-] and collapses everything else
/// (per char, multi-byte safe).
#[test]
fn test_sanitize_session_id_charset() {
    assert_eq!(SessionStore::sanitize_session_id("abc-123_X"), "abc-123_X");
    assert_eq!(SessionStore::sanitize_session_id(r"a:b/c\d"), "a_b_c_d");
    assert_eq!(SessionStore::sanitize_session_id("中文.key"), "___key");
    assert_eq!(SessionStore::sanitize_session_id(""), "");
}

/// save(): rename failure (destination path is a DIRECTORY on Windows) ->
/// Err（底层 rename 失败，文案经 write_file_atomic 冒泡）and the temp file is
/// cleaned up. 后落盘走 nemesis_utils::file:write_file_atomic，
/// 错误形状为 `save session <path>: atomic write <path>: rename:...`；断言
/// `contains("rename")`（新旧实现都含，兼容两形态）。残留检查不依赖 tmp 命名：
/// 失败后目录里除目标 DIRECTORY 外应无任何常规文件（helper 内部自清理）。
#[test]
fn test_save_rename_failure_returns_error_and_cleans_temp() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path());
    store.get_or_create("rn:key");
    std::fs::create_dir_all(dir.path().join("rn_key.json")).unwrap();
    let err = store.save("rn:key").unwrap_err();
    assert!(err.contains("rename"), "unexpected error: {err}");
    let leftover_files: Vec<String> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_file()).unwrap_or(false))
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        leftover_files.is_empty(),
        "temp removed: {leftover_files:?}"
    );
}

/// load_from_disk: non-`.json` entries skipped; a `.json`-named DIRECTORY
/// (unreadable) skipped; the valid file still loads.
#[test]
fn test_load_from_disk_skips_non_json_and_unreadable_entries() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("notes.txt"), "ignore").unwrap();
    std::fs::create_dir_all(dir.path().join("dir_named.json")).unwrap();
    let good = StoredSession {
        key: "good:key".to_string(),
        messages: vec![],
        summary: String::new(),
        summary_covers_up_to: None,
        project_id: None,
        project_path: None,
        home_agent_id: None,
        created: Local::now(),
        updated: Local::now(),
    };
    std::fs::write(
        dir.path().join("good_key.json"),
        serde_json::to_string(&good).unwrap(),
    )
    .unwrap();

    let store = SessionStore::new_with_storage(dir.path());
    assert_eq!(store.len(), 1, "only the valid json loads");
    assert!(store.contains("good:key"));
}

/// load_from_disk with an uncreatable storage dir (parent is a FILE): the
/// read_dir error arm is tolerated (empty store, no panic).
#[test]
fn test_load_from_disk_unreadable_dir_is_tolerated() {
    let tmp = tempfile::tempdir().unwrap();
    let blocker = tmp.path().join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    let store = SessionStore::new_with_storage(blocker.join("sessions"));
    assert!(store.is_empty());
}

/// delete_session for a key whose store file was never written: the json
/// removal hits NotFound (no warn), still deletes the jsonl best-effort and
/// reports the in-memory presence.
#[test]
fn test_delete_session_missing_files_is_quiet() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path());
    store.get_or_create("gone:key");
    assert!(store.delete_session("gone:key"));
    assert!(!store.contains("gone:key"));
    assert!(!store.file_exists("gone:key"));
}

/// cleanup_old_sessions skips non-json entries, `.json`-named directories
/// (unreadable), and files whose `updated` is not valid RFC3339.
#[test]
fn test_cleanup_skips_non_json_unreadable_and_bad_timestamp() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let store = SessionStore::new_with_storage(&dir);
    std::fs::write(dir.join("notes.txt"), "x").unwrap();
    std::fs::create_dir_all(dir.join("weird.json")).unwrap();
    let bad = serde_json::json!({"key":"bad:ts","messages":[],"updated":"not-a-date"});
    std::fs::write(dir.join("bad_ts.json"), bad.to_string()).unwrap();

    assert_eq!(store.cleanup_old_sessions(0), 0);
    assert!(dir.join("notes.txt").exists());
    assert!(dir.join("weird.json").exists());
    assert!(dir.join("bad_ts.json").exists());
}

/// cleanup_old_sessions with an unreadable storage dir: warns and returns 0.
#[test]
fn test_cleanup_unreadable_dir_returns_zero() {
    let tmp = tempfile::tempdir().unwrap();
    let blocker = tmp.path().join("f");
    std::fs::write(&blocker, b"x").unwrap();
    let store = SessionStore::new_with_storage(blocker.join("s"));
    assert_eq!(store.cleanup_old_sessions(7), 0);
}

/// An expired file that cannot be deleted (read-only on Windows): the sweep
/// warns per-file and continues; the count stays honest.
#[cfg(windows)]
#[test]
fn test_cleanup_readonly_expired_file_survives() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let store = SessionStore::new_with_storage(&dir);
    let v = serde_json::json!({
        "key": "ro:key",
        "messages": [],
        "updated": "2020-01-01T00:00:00+00:00",
    });
    let p = dir.join("ro_key.json");
    std::fs::write(&p, v.to_string()).unwrap();

    // 探针判定只读删除语义：部分文件系统（ReFS/Dev Drive）不强制，实测可删
    // ——未强制时跳过存活断言（该 warn 分支只在不强制只读的机器上可达）。
    let probe = dir.join("ro_probe.txt");
    std::fs::write(&probe, b"p").unwrap();
    let mut perm = std::fs::metadata(&probe).unwrap().permissions();
    perm.set_readonly(true);
    std::fs::set_permissions(&probe, perm).unwrap();
    let enforced = std::fs::remove_file(&probe).is_err();
    if !enforced {
        eprintln!("skipping readonly-survives arm: filesystem does not enforce readonly deletes");
        return;
    }

    let mut perm = std::fs::metadata(&p).unwrap().permissions();
    perm.set_readonly(true);
    std::fs::set_permissions(&p, perm).unwrap();

    let deleted = store.cleanup_old_sessions(7);
    assert_eq!(deleted, 0, "read-only file could not be deleted");
    assert!(p.exists(), "locked file survives");

    // cleanup: clear readonly so the tempdir can be removed.
    let mut perm = std::fs::metadata(&p).unwrap().permissions();
    perm.set_readonly(false);
    std::fs::set_permissions(&p, perm).unwrap();
}

/// migrate_legacy_main happy path: jsonl renamed, store json rewritten with
/// the old file removed; second call is a no-op.
/// jsonl 侧经 DI 形态 migrate_legacy_main_in 注入私有目录——重定向
/// （test_home）后守卫恒假曾让本测试成为共享 agent_main_main.jsonl 的
/// rename 竞争者，改 DI 与 append-only 测试零竞争（2026-11-19）。
#[test]
fn test_migrate_legacy_main_happy_path() {
    let dir = tempfile::tempdir().unwrap();
    let store_dir = dir.path().join("session_store");
    std::fs::create_dir_all(&store_dir).unwrap();
    let logs_dir = dir.path().join("session_logs");
    std::fs::create_dir_all(&logs_dir).unwrap();
    let main_log = logs_dir.join("agent_main_main.jsonl");
    let legacy_log = logs_dir.join("agent_main_session_legacy.jsonl");
    std::fs::write(&main_log, "{\"role\":\"user\",\"content\":\"legacy q\"}\n").unwrap();

    std::fs::write(
        store_dir.join("agent_main_main.json"),
        serde_json::json!({
            "key": "agent:main:main",
            "messages": [],
            "summary": "",
            "created": "2026-01-01T00:00:00+08:00",
            "updated": "2026-01-01T00:00:00+08:00",
        })
        .to_string(),
    )
    .unwrap();

    SessionStore::migrate_legacy_main_in(&store_dir, &logs_dir);

    assert!(legacy_log.exists(), "jsonl renamed to legacy name");
    assert!(!main_log.exists());
    let legacy_json = store_dir.join("agent_main_session_legacy.json");
    assert!(legacy_json.exists(), "store json rewritten");
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&legacy_json).unwrap()).unwrap();
    assert_eq!(v["key"], "agent:main:session:legacy");
    assert!(!store_dir.join("agent_main_main.json").exists());

    // Idempotent: nothing left to migrate, no panic.
    SessionStore::migrate_legacy_main_in(&store_dir, &logs_dir);
}

/// migrate_legacy_main json-side edge arms: corrupt source kept; a source
/// whose key does not match `agent:main:main` is still moved but its key is
/// NOT rewritten.
#[test]
fn test_migrate_legacy_main_json_edge_arms() {
    // jsonl 侧走私有空目录：main_log 不存在 = no-op（DI 后守卫退役 2026-11-19）。
    let logs_dir = tempfile::tempdir().unwrap();
    let logs = logs_dir.path().to_path_buf();

    // Corrupt json: read ok, parse fails -> warn, source untouched.
    let dir1 = tempfile::tempdir().unwrap();
    std::fs::write(dir1.path().join("agent_main_main.json"), "NOT JSON").unwrap();
    SessionStore::migrate_legacy_main_in(dir1.path(), &logs);
    assert!(
        dir1.path().join("agent_main_main.json").exists(),
        "corrupt source kept (data not lost)"
    );
    assert!(!dir1.path().join("agent_main_session_legacy.json").exists());

    // Non-matching key: file migrated verbatim, key NOT rewritten.
    let dir2 = tempfile::tempdir().unwrap();
    std::fs::write(
        dir2.path().join("agent_main_main.json"),
        r#"{"key":"other:key","x":1}"#,
    )
    .unwrap();
    SessionStore::migrate_legacy_main_in(dir2.path(), &logs);
    let p = dir2.path().join("agent_main_session_legacy.json");
    assert!(p.exists(), "migrated regardless of key value");
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    assert_eq!(v["key"], "other:key", "non-matching key left as-is");
    assert!(!dir2.path().join("agent_main_main.json").exists());
}

/// clear_session: in-memory entry dropped AND the on-disk json removed; the
/// key lazily rebuilds empty; clearing a never-saved key is a quiet no-op.
#[test]
fn test_clear_session_empties_memory_and_disk() {
    let dir = tempfile::tempdir().unwrap();
    let store = SessionStore::new_with_storage(dir.path());
    store.get_or_create("clr:key");
    store.set_history("clr:key", stored_msgs(2));
    store.save("clr:key").unwrap();
    assert!(dir.path().join("clr_key.json").exists());

    store.clear_session("clr:key");
    assert!(
        !dir.path().join("clr_key.json").exists(),
        "disk file removed"
    );
    assert!(!store.contains("clr:key"));

    // NotFound arm: clearing again (no file) must not panic or warn.
    store.clear_session("clr:key");

    // Key rebuilds lazily as an empty session.
    store.get_or_create("clr:key");
    assert!(store.get_history("clr:key").is_empty());
}

/// load_from_disk on an in-memory store: returns immediately (None arm).
#[test]
fn test_load_from_disk_in_memory_store_is_noop() {
    let store = SessionStore::new_in_memory();
    store.get_or_create("mem:key");
    store.load_from_disk(); // must not panic or drop in-memory sessions
    assert!(store.contains("mem:key"));
}

// F-E（四轮盲审）：chat_log 行的 "images" 数组必须还原进
// image_refs——硬编码 Vec::new() 会让 self-heal 重建 / fork 的图片引用
// 凭空消失（两套存储分叉）。
#[test]
fn fe_projected_rows_restore_image_refs() {
    let rows = vec![
        serde_json::json!({
            "role": "user",
            "content": "看这张图",
            "timestamp": "2026-09-04T10:00:00+08:00",
            "images": ["/ws/uploads/a.png", "/ws/uploads/b.jpg"]
        }),
        serde_json::json!({
            "role": "assistant",
            "content": "好的，我看到了",
            "timestamp": "2026-09-04T10:00:05+08:00"
        }),
        serde_json::json!({
            "role": "user",
            "content": "纯文本后续",
            "timestamp": "2026-09-04T10:00:10+08:00"
        }),
    ];

    let msgs = super::projected_messages_from_rows(&rows);

    assert_eq!(msgs.len(), 3, "可投影行数不变");
    assert_eq!(
        msgs[0].image_refs,
        vec![
            "/ws/uploads/a.png".to_string(),
            "/ws/uploads/b.jpg".to_string()
        ],
        "images 数组必须还原进 image_refs"
    );
    assert!(msgs[1].image_refs.is_empty(), "无 images 字段的行 = 无图");
    assert!(msgs[2].image_refs.is_empty());
}

/// images 字段形态异常时诚实降级（非字符串条目跳过，不炸）。
#[test]
fn fe_projected_rows_tolerates_malformed_images() {
    let rows = vec![serde_json::json!({
        "role": "user",
        "content": "坏形态",
        "images": ["/ok.png", 42, null, "/also_ok.png"]
    })];

    let msgs = super::projected_messages_from_rows(&rows);

    assert_eq!(msgs.len(), 1);
    assert_eq!(
        msgs[0].image_refs,
        vec!["/ok.png".to_string(), "/also_ok.png".to_string()],
        "非字符串条目跳过"
    );
}

/// 测试用 tracing 捕获 writer（红证配套）。
#[derive(Clone)]
struct TraceCapture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for TraceCapture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl tracing_subscriber::fmt::MakeWriter<'_> for TraceCapture {
    type Writer = TraceCapture;
    fn make_writer(&self) -> Self::Writer {
        self.clone()
    }
}

/// 红证：自愈重建（rebuild_from_chat_log）后的立即持久化
/// 失败不得静默——旧行为 `let _ = self.save(key)`，失忆自愈产物落盘失败
/// （磁盘满/权限）时下一次 get_or_create 又要重建一遍，故障完全不可见。
/// 造法：store json 位置被同名**目录**占住 → read_to_string 失败走 rebuild
/// → save 的原子 rename 撞目录必 Err。
#[test]
fn rebuild_persist_failure_warns_not_silent() {
    let dir = tempfile::tempdir().unwrap();
    // v3 双根感知（D21）：sabotage 必须落在真实写触点——store save 的写位
    // 分派（store_json_write_path）对**已定形**（分配档）键落 singleton 树
    // `home/session.json`，tempdir 平面占位形同虚设（save 成功进树 → 无
    // warn → 假红）。改用不分配档 legacy 键（写位恒平面 `dir/{safe}.json`），
    // 占位目录才能真正卡住 rename。
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let key = format!("agent:rw{nanos}:session:legacy");
    // rebuild 数据源：chat_log 有行（store json 缺失 + 内存缺失）。
    crate::chat_log::append_chat_log(&key, "user", "rebuild source row");

    // 盘上 json 位置换成目录：读取失败走 rebuild；写入 rename 必败。
    let blocker = dir.path().join(format!(
        "{}.json",
        nemesis_utils::sanitize::sanitize_path_segment(&key)
    ));
    std::fs::create_dir_all(&blocker).unwrap();

    let captured = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(TraceCapture(captured.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let store = SessionStore::new_with_storage(dir.path());
    let session = store.get_or_create(&key);
    assert!(
        !session.messages.is_empty(),
        "前置：rebuild 必须命中（否则测试造数失败）"
    );

    let logs = String::from_utf8(captured.lock().unwrap().clone()).unwrap();
    assert!(
        logs.contains("Failed to persist rebuilt session"),
        "rebuild 落盘失败必须有可见信号（warn），实际日志: {logs}"
    );

    crate::chat_log::delete_chat_log(&key);
    let _ = std::fs::remove_dir_all(&blocker);
}
