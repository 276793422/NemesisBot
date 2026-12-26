use super::*;

#[test]
fn test_base_channel_new() {
    let ch = BaseChannel::new("test-channel");
    assert_eq!(ch.name(), "test-channel");
    assert!(ch.is_enabled());
    assert_eq!(ch.messages_sent(), 0);
    assert_eq!(ch.messages_received(), 0);
}

#[test]
fn test_base_channel_enabled_toggle() {
    let ch = BaseChannel::new("toggle");
    assert!(ch.is_enabled());

    ch.set_enabled(false);
    assert!(!ch.is_enabled());

    ch.set_enabled(true);
    assert!(ch.is_enabled());
}

#[test]
fn test_base_channel_stats() {
    let ch = BaseChannel::new("stats");

    ch.record_sent();
    ch.record_sent();
    ch.record_sent();
    ch.record_received();

    assert_eq!(ch.messages_sent(), 3);
    assert_eq!(ch.messages_received(), 1);
}

// ---- is_allowed tests ----

#[test]
fn test_is_allowed_empty_list_allows_all() {
    let ch = BaseChannel::new("test");
    assert!(ch.is_allowed("any-user"));
}

#[test]
fn test_is_allowed_exact_match() {
    let ch = BaseChannel::with_allow_list("test", vec!["user1".into(), "user2".into()]);
    assert!(ch.is_allowed("user1"));
    assert!(!ch.is_allowed("user3"));
}

#[test]
fn test_is_allowed_compound_sender_id() {
    // Compound senderID "123456|username" with simple ID in allowlist
    let ch = BaseChannel::with_allow_list("test", vec!["123456".into(), "user1".into()]);
    assert!(ch.is_allowed("123456|username"));
}

#[test]
fn test_is_allowed_compound_both_sides() {
    // Both senderID and allowlist entry are compound
    let ch = BaseChannel::with_allow_list("test", vec!["123456|username".into(), "user2".into()]);
    assert!(ch.is_allowed("123456|username"));
}

#[test]
fn test_is_allowed_at_prefix() {
    // Allowlist with @ prefix should match username
    let ch = BaseChannel::with_allow_list("test", vec!["@user1".into(), "@user2".into()]);
    assert!(ch.is_allowed("user1"));
}

#[test]
fn test_is_allowed_at_prefix_compound_sender() {
    // @username in allowlist matches compound senderID username part
    let ch = BaseChannel::with_allow_list("test", vec!["@username".into()]);
    assert!(ch.is_allowed("123456|username"));
}

// BUG-20261121-057 回归锁：条目侧卫生 trim——配置手滑空白（前导/尾随）
// 不得静默击穿白名单（同文件 peer_allowed 已确立条目 trim 口径，此前
// 两族闸卫生标准分裂）。trim 只加宽不收紧：无空白条目行为逐字节不变。

#[test]
fn test_is_allowed_entry_whitespace_still_matches() {
    let ch = BaseChannel::with_allow_list(
        "test",
        vec![" alice".into(), "bob ".into(), "\tcarol\t".into()],
    );
    assert!(ch.is_allowed("alice"), "前导空白条目必须命中");
    assert!(ch.is_allowed("bob"), "尾随空白条目必须命中");
    assert!(ch.is_allowed("carol"), "两侧 Tab 空白条目必须命中");
    assert!(!ch.is_allowed("dave"), "非白名单仍拒绝");
}

#[test]
fn test_is_allowed_entry_whitespace_with_at_prefix() {
    // trim 先于 @ 剥离：`" @alice"` → trim → `@alice` → 剥 @ → alice
    let ch = BaseChannel::with_allow_list("test", vec![" @alice".into()]);
    assert!(ch.is_allowed("alice"));
    assert!(ch.is_allowed("123|alice"), "@ 剥离后的用户名臂照常");
}

#[test]
fn allow_list_contains_trims_entries() {
    let list = vec![" u1 ".to_string(), "u2".to_string()];
    assert!(crate::base::allow_list_contains(&list, "u1"));
    assert!(crate::base::allow_list_contains(&list, "u2"));
    assert!(!crate::base::allow_list_contains(&list, "u3"));
    // 空表 = 无条目可命中（「空=全放行」语义在调用点的 is_empty 闸，
    // helper 只做条目匹配——与各调用点 `!allow_from.is_empty() &&` 联动）。
    assert!(!crate::base::allow_list_contains(&[], "any"));
}

#[test]
fn test_is_allowed_compound_allowlist_matches_id_part() {
    // Compound allowlist entry "123456|correct_user" matches senderID "123456|username"
    // because id_part (123456) == allowed_id (123456)
    let ch = BaseChannel::with_allow_list("test", vec!["123456|correct_user".into()]);
    assert!(ch.is_allowed("123456|username"));
}

#[test]
fn test_is_allowed_username_part_match() {
    // Simple "username" in allowlist matches the user part of compound senderID
    let ch = BaseChannel::with_allow_list("test", vec!["username".into()]);
    assert!(ch.is_allowed("123456|username"));
}

#[test]
fn test_is_allowed_not_in_list() {
    let ch = BaseChannel::with_allow_list("test", vec!["user1".into(), "user2".into()]);
    assert!(!ch.is_allowed("user3"));
}

// ---- split_sender_id tests ----

#[test]
fn test_split_sender_id_simple() {
    let (id, user) = split_sender_id("123456");
    assert_eq!(id, "123456");
    assert_eq!(user, "");
}

#[test]
fn test_split_sender_id_compound() {
    let (id, user) = split_sender_id("123456|username");
    assert_eq!(id, "123456");
    assert_eq!(user, "username");
}

#[test]
fn test_split_sender_id_pipe_at_start() {
    // Pipe at position 0, so idx > 0 fails, returns whole string as id
    let (id, user) = split_sender_id("|value");
    assert_eq!(id, "|value");
    assert_eq!(user, "");
}

// ---- add_sync_target / remove_sync_target tests ----

#[test]
fn test_add_sync_target() {
    let ch = BaseChannel::new("test");
    let target = Arc::new(MockChannel::new("target"));
    assert!(ch.add_sync_target("target", target).is_ok());
}

#[test]
fn test_add_sync_target_prevents_self_sync() {
    let ch = BaseChannel::new("source");
    let target = Arc::new(MockChannel::new("source"));
    let result = ch.add_sync_target("source", target);
    assert!(result.is_err());
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("cannot sync to itself")
    );
}

#[test]
fn test_remove_sync_target() {
    let ch = BaseChannel::new("test");
    let target = Arc::new(MockChannel::new("target"));
    ch.add_sync_target("target", target).unwrap();

    ch.remove_sync_target("target");
    // Removing non-existent should not panic
    ch.remove_sync_target("non-existent");
}

#[test]
fn test_remove_sync_target_noop_for_missing() {
    let ch = BaseChannel::new("test");
    // Should not panic
    ch.remove_sync_target("nonexistent");
}

// ---- sync_to_targets tests ----

#[tokio::test]
async fn test_sync_to_targets_no_targets() {
    let ch = BaseChannel::new("source");
    // Should not panic or block
    ch.sync_to_targets("test message").await;
}

#[tokio::test]
async fn test_sync_to_targets_sends_to_all() {
    let ch = BaseChannel::new("source");
    let target1 = Arc::new(MockChannel::new("target1"));
    let target2 = Arc::new(MockChannel::new("target2"));

    ch.add_sync_target("target1", Arc::clone(&target1) as Arc<dyn Channel>)
        .unwrap();
    ch.add_sync_target("target2", Arc::clone(&target2) as Arc<dyn Channel>)
        .unwrap();

    ch.sync_to_targets("Test message").await;

    let msgs1 = target1.sent_messages();
    let msgs2 = target2.sent_messages();

    assert_eq!(msgs1.len(), 1);
    assert_eq!(msgs1[0].content, "Test message");
    assert_eq!(msgs2.len(), 1);
    assert_eq!(msgs2[0].content, "Test message");
}

#[tokio::test]
async fn test_sync_to_targets_web_broadcast() {
    let ch = BaseChannel::new("source");
    let web_target = Arc::new(MockChannel::new("web"));

    ch.add_sync_target("web", Arc::clone(&web_target) as Arc<dyn Channel>)
        .unwrap();

    ch.sync_to_targets("Broadcast message").await;

    let msgs = web_target.sent_messages();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].chat_id, "web:broadcast");
    assert_eq!(msgs[0].content, "Broadcast message");
}

// ---- handle_message tests ----

#[test]
fn test_handle_message_allowed() {
    let ch = BaseChannel::new("test");
    assert!(ch.handle_message("sender123"));
    assert_eq!(ch.messages_received(), 1);
}

#[test]
fn test_handle_message_blocked() {
    let ch = BaseChannel::with_allow_list("test", vec!["allowed-user".into()]);
    assert!(!ch.handle_message("blocked-user"));
    assert_eq!(ch.messages_received(), 0);
}

// ---- Debug impl test ----

#[test]
fn test_is_running_default_false() {
    let ch = BaseChannel::new("test");
    assert!(!ch.is_running());
}

#[test]
fn test_set_running_toggle() {
    let ch = BaseChannel::new("test");
    assert!(!ch.is_running());

    ch.set_running(true);
    assert!(ch.is_running());

    ch.set_running(false);
    assert!(!ch.is_running());
}

#[test]
fn test_debug_impl() {
    let ch = BaseChannel::new("test-debug");
    let debug_str = format!("{:?}", ch);
    assert!(debug_str.contains("test-debug"));
}

#[test]
fn test_with_allow_list_creates_properly() {
    let ch = BaseChannel::with_allow_list("test", vec!["user1".into(), "user2".into()]);
    assert_eq!(ch.name(), "test");
    assert!(ch.is_enabled());
    assert!(ch.is_allowed("user1"));
    assert!(ch.is_allowed("user2"));
    assert!(!ch.is_allowed("user3"));
}

#[test]
fn test_handle_message_records_stats() {
    let ch = BaseChannel::new("test");
    assert!(ch.handle_message("sender1"));
    assert!(ch.handle_message("sender2"));
    assert!(ch.handle_message("sender3"));
    assert_eq!(ch.messages_received(), 3);
}

#[test]
fn test_handle_message_blocked_no_stats() {
    let ch = BaseChannel::with_allow_list("test", vec!["allowed".into()]);
    assert!(!ch.handle_message("blocked1"));
    assert!(!ch.handle_message("blocked2"));
    assert!(ch.handle_message("allowed"));
    assert_eq!(ch.messages_received(), 1);
}

#[test]
fn test_stats_increment_independent() {
    let ch = BaseChannel::new("test");
    ch.record_sent();
    ch.record_sent();
    ch.record_received();
    ch.record_received();
    ch.record_received();
    assert_eq!(ch.messages_sent(), 2);
    assert_eq!(ch.messages_received(), 3);
}

#[tokio::test]
async fn test_sync_to_targets_with_failing_target() {
    let ch = BaseChannel::new("source");
    let failing_target = Arc::new(FailingMockChannel::new("fail"));
    ch.add_sync_target("fail", failing_target as Arc<dyn Channel>)
        .unwrap();

    // Should not panic when target fails
    ch.sync_to_targets("test message").await;
}

#[tokio::test]
async fn test_sync_to_targets_skips_self() {
    let ch = BaseChannel::new("self");

    let other = Arc::new(MockChannel::new("other"));
    ch.add_sync_target("other", other.clone() as Arc<dyn Channel>)
        .unwrap();

    ch.sync_to_targets("test").await;
    let msgs = other.sent_messages();
    assert_eq!(msgs.len(), 1);
}

#[test]
fn test_split_sender_id_no_pipe() {
    let (id, user) = split_sender_id("simple");
    assert_eq!(id, "simple");
    assert_eq!(user, "");
}

#[test]
fn test_split_sender_id_multiple_pipes() {
    let (id, user) = split_sender_id("123|user|extra");
    assert_eq!(id, "123");
    assert_eq!(user, "user|extra");
}

#[test]
fn test_is_allowed_empty_string_sender() {
    let ch = BaseChannel::with_allow_list("test", vec!["user1".into()]);
    assert!(!ch.is_allowed(""));
}

#[test]
fn test_is_allowed_empty_string_allowed() {
    let ch = BaseChannel::with_allow_list("test", vec![String::new()]);
    assert!(ch.is_allowed(""));
}

// ---- Mock channel that always fails ----

struct FailingMockChannel {
    name: String,
}

impl FailingMockChannel {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
        }
    }
}

impl fmt::Debug for FailingMockChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FailingMockChannel")
            .field("name", &self.name)
            .finish()
    }
}

#[async_trait]
impl Channel for FailingMockChannel {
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
        Err(NemesisError::Channel("send always fails".to_string()))
    }
}

// ---- Mock channel for testing ----

/// A minimal mock channel for testing sync targets.
struct MockChannel {
    name: String,
    sent: parking_lot::RwLock<Vec<OutboundMessage>>,
}

impl MockChannel {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            sent: parking_lot::RwLock::new(Vec::new()),
        }
    }

    fn sent_messages(&self) -> Vec<OutboundMessage> {
        self.sent.read().clone()
    }
}

impl fmt::Debug for MockChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MockChannel")
            .field("name", &self.name)
            .finish()
    }
}

#[async_trait]
impl Channel for MockChannel {
    fn name(&self) -> &str {
        &self.name
    }

    async fn start(&self) -> Result<()> {
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        self.sent.write().push(msg);
        Ok(())
    }
}

// ---- Additional comprehensive tests ----

// === Allow-list edge cases ===

#[test]
fn test_is_allowed_pipe_only_sender() {
    // Pipe at position 0 should be treated as whole string
    let ch = BaseChannel::with_allow_list("test", vec!["|value".into()]);
    assert!(ch.is_allowed("|value"));
    assert!(!ch.is_allowed("value"));
}

#[test]
fn test_is_allowed_sender_with_at_prefix() {
    let ch = BaseChannel::with_allow_list("test", vec!["@user1".into()]);
    assert!(ch.is_allowed("@user1"));
    // @ prefix requires matching @ in allowlist
}

#[test]
fn test_is_allowed_at_prefix_in_both() {
    let ch = BaseChannel::with_allow_list("test", vec!["@user1".into()]);
    assert!(ch.is_allowed("@user1"));
}

#[test]
fn test_is_allowed_compound_sender_username_part_match() {
    // "username" in allowlist matches user_part of "123456|username"
    let ch = BaseChannel::with_allow_list("test", vec!["alice".into()]);
    assert!(ch.is_allowed("999|alice"));
}

#[test]
fn test_is_allowed_compound_sender_no_match() {
    let ch = BaseChannel::with_allow_list("test", vec!["bob".into()]);
    assert!(!ch.is_allowed("999|alice"));
}

#[test]
fn test_is_allowed_compound_allowlist_id_match() {
    // "123" in allowlist matches id_part of "123|username"
    let ch = BaseChannel::with_allow_list("test", vec!["123".into()]);
    assert!(ch.is_allowed("123|someone"));
}

#[test]
fn test_is_allowed_long_sender_id() {
    let ch = BaseChannel::with_allow_list("test", vec!["user123".into()]);
    assert!(ch.is_allowed("user123"));
}

#[test]
fn test_is_allowed_multiple_entries_partial() {
    let ch =
        BaseChannel::with_allow_list("test", vec!["user1".into(), "user2".into(), "user3".into()]);
    assert!(ch.is_allowed("user2"));
    assert!(!ch.is_allowed("user4"));
}

#[test]
fn test_is_allowed_case_sensitive() {
    let ch = BaseChannel::with_allow_list("test", vec!["User1".into()]);
    assert!(!ch.is_allowed("user1"));
    assert!(ch.is_allowed("User1"));
}

#[test]
fn test_is_allowed_at_username_matches_compound_user_part() {
    // @alice in allowlist matches "123|alice" via user_part == allowed_user
    let ch = BaseChannel::with_allow_list("test", vec!["@alice".into()]);
    assert!(ch.is_allowed("123|alice"));
}

#[test]
fn test_is_allowed_at_username_no_match_different_user() {
    let ch = BaseChannel::with_allow_list("test", vec!["@alice".into()]);
    assert!(!ch.is_allowed("123|bob"));
}

// === split_sender_id edge cases ===

#[test]
fn test_split_sender_id_single_char_id() {
    let (id, user) = split_sender_id("a|bob");
    assert_eq!(id, "a");
    assert_eq!(user, "bob");
}

#[test]
fn test_split_sender_id_pipe_at_end() {
    let (id, user) = split_sender_id("12345|");
    assert_eq!(id, "12345");
    assert_eq!(user, "");
}

#[test]
fn test_split_sender_id_many_pipes() {
    let (id, user) = split_sender_id("1|2|3|4");
    assert_eq!(id, "1");
    assert_eq!(user, "2|3|4");
}

// === Stats edge cases ===

#[test]
fn test_stats_large_count() {
    let ch = BaseChannel::new("test");
    for _ in 0..1000 {
        ch.record_sent();
    }
    for _ in 0..500 {
        ch.record_received();
    }
    assert_eq!(ch.messages_sent(), 1000);
    assert_eq!(ch.messages_received(), 500);
}

#[test]
fn test_stats_concurrent_increment() {
    use std::sync::Arc;
    use std::thread;

    let ch = Arc::new(BaseChannel::new("test"));
    let mut handles = vec![];

    for _ in 0..10 {
        let ch_clone = Arc::clone(&ch);
        handles.push(thread::spawn(move || {
            for _ in 0..100 {
                ch_clone.record_sent();
                ch_clone.record_received();
            }
        }));
    }

    for h in handles {
        h.join().unwrap();
    }

    assert_eq!(ch.messages_sent(), 1000);
    assert_eq!(ch.messages_received(), 1000);
}

// === Sync target edge cases ===

#[tokio::test]
async fn test_add_sync_target_replaces_existing() {
    let ch = BaseChannel::new("source");
    let target1 = Arc::new(MockChannel::new("target"));
    let target2 = Arc::new(MockChannel::new("target"));

    ch.add_sync_target("target", target1).unwrap();
    ch.add_sync_target("target", target2).unwrap();

    // Should replace - only one target with that name
    ch.sync_to_targets("test").await;
    // Not crashing is the test
}

#[tokio::test]
async fn test_sync_to_targets_empty_content() {
    let ch = BaseChannel::new("source");
    let target = Arc::new(MockChannel::new("target"));
    ch.add_sync_target("target", target.clone() as Arc<dyn Channel>)
        .unwrap();

    ch.sync_to_targets("").await;
    let msgs = target.sent_messages();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].content, "");
}

#[tokio::test]
async fn test_sync_to_targets_large_content() {
    let ch = BaseChannel::new("source");
    let target = Arc::new(MockChannel::new("target"));
    ch.add_sync_target("target", target.clone() as Arc<dyn Channel>)
        .unwrap();

    let large = "x".repeat(1_000_000);
    ch.sync_to_targets(&large).await;
    let msgs = target.sent_messages();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].content.len(), 1_000_000);
}

#[tokio::test]
async fn test_sync_to_targets_unicode_content() {
    let ch = BaseChannel::new("source");
    let target = Arc::new(MockChannel::new("target"));
    ch.add_sync_target("target", target.clone() as Arc<dyn Channel>)
        .unwrap();

    let unicode_content = "Hello 世界 🌍 مرحبا";
    ch.sync_to_targets(unicode_content).await;
    let msgs = target.sent_messages();
    assert_eq!(msgs[0].content, unicode_content);
}

#[tokio::test]
async fn test_sync_to_targets_special_chars_content() {
    let ch = BaseChannel::new("source");
    let target = Arc::new(MockChannel::new("target"));
    ch.add_sync_target("target", target.clone() as Arc<dyn Channel>)
        .unwrap();

    let special = "Test <>&\"'`\n\t\r";
    ch.sync_to_targets(special).await;
    let msgs = target.sent_messages();
    assert_eq!(msgs[0].content, special);
}

#[tokio::test]
async fn test_sync_multiple_targets() {
    let ch = BaseChannel::new("source");
    let t1 = Arc::new(MockChannel::new("t1"));
    let t2 = Arc::new(MockChannel::new("t2"));
    let t3 = Arc::new(MockChannel::new("t3"));

    ch.add_sync_target("t1", t1.clone() as Arc<dyn Channel>)
        .unwrap();
    ch.add_sync_target("t2", t2.clone() as Arc<dyn Channel>)
        .unwrap();
    ch.add_sync_target("t3", t3.clone() as Arc<dyn Channel>)
        .unwrap();

    ch.sync_to_targets("multi-target").await;

    assert_eq!(t1.sent_messages().len(), 1);
    assert_eq!(t2.sent_messages().len(), 1);
    assert_eq!(t3.sent_messages().len(), 1);
}

#[tokio::test]
async fn test_sync_failing_target_does_not_block_others() {
    let ch = BaseChannel::new("source");
    let fail_target = Arc::new(FailingMockChannel::new("fail"));
    let ok_target = Arc::new(MockChannel::new("ok"));

    ch.add_sync_target("fail", fail_target as Arc<dyn Channel>)
        .unwrap();
    ch.add_sync_target("ok", ok_target.clone() as Arc<dyn Channel>)
        .unwrap();

    ch.sync_to_targets("test").await;

    // ok_target should still get the message even though fail_target fails
    assert_eq!(ok_target.sent_messages().len(), 1);
}

#[test]
fn test_sync_target_self_name_filtered() {
    let ch = BaseChannel::new("source");
    // Cannot add self as sync target
    let target = Arc::new(MockChannel::new("source"));
    assert!(ch.add_sync_target("source", target).is_err());
}

// === handle_message edge cases ===

#[test]
fn test_handle_message_empty_sender() {
    let ch = BaseChannel::new("test");
    assert!(ch.handle_message(""));
    assert_eq!(ch.messages_received(), 1);
}

#[test]
fn test_handle_message_empty_sender_with_allowlist() {
    let ch = BaseChannel::with_allow_list("test", vec!["user1".into()]);
    assert!(!ch.handle_message(""));
}

#[test]
fn test_handle_message_unicode_sender() {
    let ch = BaseChannel::with_allow_list("test", vec!["用户123".into()]);
    assert!(ch.handle_message("用户123"));
    assert!(!ch.handle_message("用户456"));
}

#[test]
fn test_handle_message_rapid_calls() {
    let ch = BaseChannel::new("test");
    for i in 0..1000 {
        assert!(ch.handle_message(&format!("sender{}", i)));
    }
    assert_eq!(ch.messages_received(), 1000);
}

// === Running state tests ===

#[test]
fn test_running_state_transitions() {
    let ch = BaseChannel::new("test");
    assert!(!ch.is_running());

    ch.set_running(true);
    assert!(ch.is_running());

    ch.set_running(true); // idempotent
    assert!(ch.is_running());

    ch.set_running(false);
    assert!(!ch.is_running());
}

// === Enabled state tests ===

#[test]
fn test_enabled_state_transitions() {
    let ch = BaseChannel::new("test");
    assert!(ch.is_enabled());

    ch.set_enabled(false);
    assert!(!ch.is_enabled());

    ch.set_enabled(false); // idempotent
    assert!(!ch.is_enabled());

    ch.set_enabled(true);
    assert!(ch.is_enabled());
}

// === Debug format tests ===

#[test]
fn test_debug_format_includes_sync_targets() {
    let ch = BaseChannel::new("debug-test");
    let target = Arc::new(MockChannel::new("tgt"));
    ch.add_sync_target("tgt", target as Arc<dyn Channel>)
        .unwrap();

    let debug_str = format!("{:?}", ch);
    assert!(debug_str.contains("debug-test"));
    assert!(debug_str.contains("tgt"));
}

#[test]
fn test_debug_format_empty_sync_targets() {
    let ch = BaseChannel::new("empty-sync");
    let debug_str = format!("{:?}", ch);
    assert!(debug_str.contains("empty-sync"));
}

#[test]
fn test_debug_format_disabled() {
    let ch = BaseChannel::new("disabled-ch");
    ch.set_enabled(false);
    let debug_str = format!("{:?}", ch);
    assert!(debug_str.contains("enabled: false"));
}

// === Constructor edge cases ===

#[test]
fn test_new_with_empty_name() {
    let ch = BaseChannel::new("");
    assert_eq!(ch.name(), "");
}

#[test]
fn test_new_with_special_chars_name() {
    let ch = BaseChannel::new("test-channel_v2.0");
    assert_eq!(ch.name(), "test-channel_v2.0");
}

#[test]
fn test_with_allow_list_empty_vec() {
    let ch = BaseChannel::with_allow_list("test", vec![]);
    assert!(ch.is_allowed("anyone")); // empty list = all allowed
}

#[test]
fn test_with_allow_list_single_entry() {
    let ch = BaseChannel::with_allow_list("test", vec!["only-me".into()]);
    assert!(ch.is_allowed("only-me"));
    assert!(!ch.is_allowed("not-me"));
}

#[test]
fn test_with_allow_list_many_entries() {
    let entries: Vec<String> = (0..100).map(|i| format!("user{}", i)).collect();
    let ch = BaseChannel::with_allow_list("test", entries);
    assert!(ch.is_allowed("user50"));
    assert!(!ch.is_allowed("user100"));
}

// === Remove sync target edge cases ===

#[test]
fn test_remove_sync_target_twice() {
    let ch = BaseChannel::new("test");
    let target = Arc::new(MockChannel::new("tgt"));
    ch.add_sync_target("tgt", target as Arc<dyn Channel>)
        .unwrap();

    ch.remove_sync_target("tgt");
    ch.remove_sync_target("tgt"); // second removal - no panic
}

#[test]
fn test_add_remove_add_sync_target() {
    let ch = BaseChannel::new("test");
    let t1 = Arc::new(MockChannel::new("tgt"));
    let t2 = Arc::new(MockChannel::new("tgt"));

    ch.add_sync_target("tgt", t1 as Arc<dyn Channel>).unwrap();
    ch.remove_sync_target("tgt");
    ch.add_sync_target("tgt", t2 as Arc<dyn Channel>).unwrap();
}

// ---- New tests for coverage improvement ----

// === Channel trait default implementations ===

struct BareChannel;

#[async_trait]
impl Channel for BareChannel {
    fn name(&self) -> &str {
        "bare"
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

#[test]
fn test_channel_default_is_allowed() {
    let ch = BareChannel;
    // Default is_allowed should return true for any sender
    assert!(ch.is_allowed("anyone"));
    assert!(ch.is_allowed(""));
    assert!(ch.is_allowed("user@domain"));
}

#[test]
fn test_channel_default_is_running() {
    let ch = BareChannel;
    // Default is_running should return false
    assert!(!ch.is_running());
}

#[test]
fn test_channel_default_add_sync_target() {
    let ch = BareChannel;
    let target = Arc::new(MockChannel::new("target"));
    // Default add_sync_target should return Ok
    assert!(
        ch.add_sync_target("target", target as Arc<dyn Channel>)
            .is_ok()
    );
}

#[test]
fn test_channel_default_remove_sync_target() {
    let ch = BareChannel;
    // Default remove_sync_target should be a no-op (not panic)
    ch.remove_sync_target("anything");
}

// === Slow mock for sync timeout ===

struct SlowMockChannel {
    name: String,
    sent: parking_lot::RwLock<Vec<OutboundMessage>>,
}

impl SlowMockChannel {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            sent: parking_lot::RwLock::new(Vec::new()),
        }
    }
}

impl fmt::Debug for SlowMockChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SlowMockChannel")
            .field("name", &self.name)
            .finish()
    }
}

#[async_trait]
impl Channel for SlowMockChannel {
    fn name(&self) -> &str {
        &self.name
    }
    async fn start(&self) -> Result<()> {
        Ok(())
    }
    async fn stop(&self) -> Result<()> {
        Ok(())
    }
    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        // Sleep longer than the 3-second sync timeout
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        self.sent.write().push(msg);
        Ok(())
    }
}

#[tokio::test]
async fn test_sync_to_targets_timeout() {
    let ch = BaseChannel::new("source");
    let slow_target = Arc::new(SlowMockChannel::new("slow"));
    ch.add_sync_target("slow", slow_target as Arc<dyn Channel>)
        .unwrap();

    // This should timeout after 3 seconds but not block forever
    let start = tokio::time::Instant::now();
    ch.sync_to_targets("timeout test").await;
    let elapsed = start.elapsed();

    // Should have timed out within ~4 seconds
    assert!(elapsed < std::time::Duration::from_secs(4));
}

// === sync_to_targets with mix of fast, slow, and failing ===

#[tokio::test]
async fn test_sync_to_targets_mixed_quality() {
    let ch = BaseChannel::new("source");
    let ok = Arc::new(MockChannel::new("ok"));
    let fail = Arc::new(FailingMockChannel::new("fail"));
    let slow = Arc::new(SlowMockChannel::new("slow"));

    ch.add_sync_target("ok", ok.clone() as Arc<dyn Channel>)
        .unwrap();
    ch.add_sync_target("fail", fail as Arc<dyn Channel>)
        .unwrap();
    ch.add_sync_target("slow", slow as Arc<dyn Channel>)
        .unwrap();

    // Should complete (with timeout on slow, error on fail, success on ok)
    let start = tokio::time::Instant::now();
    ch.sync_to_targets("mixed test").await;
    let elapsed = start.elapsed();

    // ok target should have received the message
    assert_eq!(ok.sent_messages().len(), 1);
    assert!(elapsed < std::time::Duration::from_secs(4));
}

// === BaseChannel with special name characters ===

#[test]
fn test_base_channel_unicode_name() {
    let ch = BaseChannel::new("テスト-channel");
    assert_eq!(ch.name(), "テスト-channel");
}

#[test]
fn test_base_channel_name_with_spaces() {
    let ch = BaseChannel::new("test channel");
    assert_eq!(ch.name(), "test channel");
}

// === sync_to_targets with target named same as source but added via map ===

#[tokio::test]
async fn test_sync_to_targets_filters_self_name_in_entries() {
    let ch = BaseChannel::new("self");
    // Directly insert into sync_targets map to bypass the self-sync check
    // This tests the double-check filter in sync_to_targets
    let other = Arc::new(MockChannel::new("other"));
    let self_target = Arc::new(MockChannel::new("self"));
    ch.sync_targets
        .write()
        .insert("other".to_string(), other.clone() as Arc<dyn Channel>);
    ch.sync_targets
        .write()
        .insert("self".to_string(), self_target as Arc<dyn Channel>);

    ch.sync_to_targets("test").await;

    // "other" should get the message, "self" should be filtered out
    assert_eq!(other.sent_messages().len(), 1);
}

// === Stats with reset (via new) ===

#[test]
fn test_stats_independent_per_channel() {
    let ch1 = BaseChannel::new("ch1");
    let ch2 = BaseChannel::new("ch2");

    ch1.record_sent();
    ch1.record_sent();
    ch2.record_received();

    assert_eq!(ch1.messages_sent(), 2);
    assert_eq!(ch2.messages_sent(), 0);
    assert_eq!(ch1.messages_received(), 0);
    assert_eq!(ch2.messages_received(), 1);
}

// === is_allowed with pipe at position 0 in sender ===

#[test]
fn test_is_allowed_pipe_at_start_sender() {
    let ch = BaseChannel::with_allow_list("test", vec!["|value".into()]);
    // "|value" as sender - pipe at position 0, split_sender_id returns ("|value", "")
    assert!(ch.is_allowed("|value"));
}

// === is_allowed with allowed_user matching user_part ===

#[test]
fn test_is_allowed_allowed_user_matches_user_part() {
    // When allowlist has compound entry "123|alice", and sender is "456|alice"
    // allowed_user = "alice" should match user_part "alice"
    let ch = BaseChannel::with_allow_list("test", vec!["123|alice".into()]);
    // This matches because id_part("456") != allowed_id("123")
    // but user_part("alice") == allowed_user("alice")
    assert!(ch.is_allowed("456|alice"));
}

// === is_allowed with @trimmed matching id_part ===

#[test]
fn test_is_allowed_at_trimmed_matches_id_part() {
    // @123 in allowlist, trimmed to "123", matches id_part of "123|user"
    let ch = BaseChannel::with_allow_list("test", vec!["@123".into()]);
    assert!(ch.is_allowed("123|user"));
}

// === handle_message boundary ===

#[test]
fn test_handle_message_with_allowed_user() {
    let ch = BaseChannel::with_allow_list("test", vec!["alice".into()]);
    assert!(ch.handle_message("alice"));
    assert_eq!(ch.messages_received(), 1);
}

// ===========================================================================
// 补测：BaseChannel Clone 保留运行态（enabled/running 快照 +
// stats Arc 共享 + sync_targets 独立副本）
// ===========================================================================

#[tokio::test]
async fn test_w4c_clone_preserves_state_and_shares_stats() {
    let ch = BaseChannel::new("w4c-clone-src");
    ch.set_enabled(true);
    ch.set_running(true);
    ch.record_sent();
    ch.record_received();

    let cloned = ch.clone();

    // 快照字段随克隆走
    assert!(cloned.is_running());
    // stats 是 Arc：两边共享同一份计数
    assert_eq!(cloned.messages_sent(), 1);
    assert_eq!(cloned.messages_received(), 1);
    ch.record_sent();
    assert_eq!(
        cloned.messages_sent(),
        2,
        "stats must be Arc-shared across clones"
    );

    // sync_targets 是独立副本：加到克隆上不影响原件
    let target = MockChannel::new("w4c-clone-tgt");
    cloned
        .add_sync_target("w4c-clone-tgt", Arc::new(target))
        .unwrap();
    let sent_before = ch.messages_sent();
    ch.sync_to_targets("should go nowhere").await;
    assert_eq!(
        ch.messages_sent(),
        sent_before,
        "original must not have the clone's target"
    );
}

// ===========================================================================
// coverage: tracing field arms in sync_to_targets
// ===========================================================================

/// Enable a global tracing subscriber for this test binary (idempotent).
/// Tracing macro field expressions only evaluate when a subscriber is
/// active; existing tests already exercise the code path but without a
/// subscriber the `content_len =...`-style field lines never run.
fn s2_enable_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(std::io::sink)
        .try_init();
}

#[tokio::test]
async fn s2_sync_to_targets_logs_field_arms_with_subscriber() {
    s2_enable_tracing();
    let ch = BaseChannel::new("source");
    let target1 = Arc::new(MockChannel::new("target1"));
    ch.add_sync_target("target1", Arc::clone(&target1) as Arc<dyn Channel>)
        .unwrap();

    ch.sync_to_targets("subscriber field coverage").await;

    let msgs = target1.sent_messages();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].content, "subscriber field coverage");
}

// ===========================================================================
// sync 镜像语义（sync_via 盖章单一真相源 send_sync_mirror；出站扇出已
// 集中到 manager dispatch_outbound——守卫/乒乓回归锁在 manager/tests.rs）
// ===========================================================================

#[tokio::test]
async fn bug57_sync_to_targets_marks_mirror_messages() {
    let ch = BaseChannel::new("source");
    let target1 = Arc::new(MockChannel::new("target1"));
    ch.add_sync_target("target1", Arc::clone(&target1) as Arc<dyn Channel>)
        .unwrap();

    ch.sync_to_targets("marked mirror").await;

    let msgs = target1.sent_messages();
    assert_eq!(msgs.len(), 1);
    // 镜像消息带发起方盖章——接收通道的 send() 据此不再二次扩散。
    assert_eq!(msgs[0].meta.sync_via.as_deref(), Some("source"));
}

#[tokio::test]
async fn bug57_send_sync_mirror_stamps_and_web_broadcast() {
    // 单一真相源直测（通道侧入站扇出与 manager 出站扇出共用）：盖章 +
    // web:broadcast 特例。回环守卫/乒乓回归锁迁到 manager 层测试。
    let target = Arc::new(MockChannel::new("web"));
    send_sync_mirror(
        "source",
        "web",
        Arc::clone(&target) as Arc<dyn Channel>,
        "mirror payload",
    )
    .await;
    let msgs = target.sent_messages();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].content, "mirror payload");
    assert_eq!(msgs[0].chat_id, "web:broadcast");
    assert_eq!(msgs[0].meta.sync_via.as_deref(), Some("source"));
}

// 出站 client 单一构造点必须可构造（TLS backend 初始化
// 成功路径）。超时值本身 reqwest 不暴露 getter，行为由 reqwest 保证；
// 此处钉的是「构造不 panic + 返回 Result 通道错误形态」这一契约。
#[test]
fn outbound_http_client_builds_with_timeout() {
    let client = outbound_http_client().expect("outbound HTTP client must build");
    _ = client;
    // builder 形态（proxy 注入通道用）也必须可链式取用。
    let _builder = outbound_http_builder();
}

// ---------------------------------------------------------------------------
// redact_url_secrets（BUG-20261109-006 同族横向修复：webhook URL 凭据脱敏）
// ---------------------------------------------------------------------------

#[test]
fn redact_url_secrets_masks_key_query_param() {
    let msg = "wecom webhook 请求失败: error sending request for url (https://qyapi.weixin.qq.com/cgi-bin/webhook/send?key=SECRET-UUID-42)";
    let out = super::redact_url_secrets(msg);
    assert!(!out.contains("SECRET-UUID-42"));
    assert!(out.contains("key=<redacted>"));
    // host/path 保留诊断价值
    assert!(out.contains("qyapi.weixin.qq.com/cgi-bin/webhook/send"));
}

#[test]
fn redact_url_secrets_masks_access_token_and_bearer_shapes() {
    let out = super::redact_url_secrets(
        "dingtalk reply failed: error for url (https://oapi.dingtalk.com/robot/send?access_token=AT-99&x=1)",
    );
    assert!(!out.contains("AT-99"));
    assert!(out.contains("access_token=<redacted>"));
    // 非凭据参数原样保留
    assert!(out.contains("x=1"));
}

#[test]
fn redact_url_secrets_boundary_guards_prefix_collisions() {
    // access_token= 中的 token= 子串（前面是 `_`）不得二次命中残撞
    let out = super::redact_url_secrets("u?access_token=AAA&token=BBB");
    assert_eq!(out, "u?access_token=<redacted>&token=<redacted>");
    // webhook_key= 中的 key= 同理
    let out2 = super::redact_url_secrets("u?webhook_key=KKK");
    assert!(!out2.contains("KKK"));
    assert!(out2.contains("webhook_key=<redacted>"));
}

// BUG-20261119-182：钉钉 stream endpoint / 飞书 WS endpoint 都是
// `wss://…?ticket=<连接凭据>` 形态，凭据随 URL 进日志即泄露。
#[test]
fn redact_url_secrets_masks_ticket_stream_endpoint() {
    // 钉钉 stream 连接响应形态：ticket 在中段
    let out = super::redact_url_secrets(
        r#"{"data":{"endpoint":"wss://wss.api.dingtalk.com/connect?ticket=TK-77&ua=bot"}}"#,
    );
    assert!(!out.contains("TK-77"));
    assert!(out.contains("ticket=<redacted>"));
    // 非凭据参数原样保留
    assert!(out.contains("ua=bot"));

    // 飞书 endpoint 形态：ticket 在末段（截断到串尾）
    let out2 = super::redact_url_secrets(
        "connecting to wss://open.feishu.cn/callback/ws/endpoint?ticket=FS-1",
    );
    assert!(!out2.contains("FS-1"));
    assert!(out2.contains("ticket=<redacted>"));

    // 路径段 tickets/（无 =）不得误伤
    let out3 = super::redact_url_secrets("GET https://h.example/tickets/list failed");
    assert!(out3.contains("/tickets/list"));

    // 参数名残撞（`?x=ticket=`，ticket= 前面是 `=`）不命中
    let out4 = super::redact_url_secrets("u?x=ticket=PLAIN");
    assert!(out4.contains("PLAIN"));
}

#[test]
fn redact_url_secrets_preserves_non_secret_strings() {
    // 无凭据参数的普通字符串透传；含 "token" 字样但非 ?/& 起头参数不误伤
    assert_eq!(super::redact_url_secrets("plain failure"), "plain failure");
    assert_eq!(
        super::redact_url_secrets("session token expired"),
        "session token expired"
    );
    assert_eq!(
        super::redact_url_secrets("u?foo=bar&baz=qux"),
        "u?foo=bar&baz=qux"
    );
}

// ---------------------------------------------------------------------------
// ws_connect_bounded（BUG-20261116-041）：握手超时帽
// ---------------------------------------------------------------------------

// 半开服务端：accept TCP 后保持静默不回 HTTP 101——裸 connect_async 会在此
// 永久挂起；带帽 helper 必须在超时处有界返回，错误形态含 "handshake timeout"。
#[tokio::test]
async fn test_ws_connect_bounded_handshake_timeout() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        // 接受连接后故意不读写（挂起对端握手）；短持有即 drop
        let (_sock, _) = listener.accept().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    });

    let started = std::time::Instant::now();
    let result = ws_connect_bounded_with_timeout(
        format!("ws://{addr}"),
        std::time::Duration::from_millis(400),
    )
    .await;
    let elapsed = started.elapsed();

    let err = result.expect_err("stalled handshake must fail with timeout");
    assert!(
        err.contains("handshake timeout"),
        "unexpected error shape: {err}"
    );
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "handshake wait must be bounded by the cap, got {elapsed:?}"
    );
}

// 真实 WS 服务端（accept_async 完成握手）：happy path 正常连通——帽子只拦
// 半开形态，不误杀合法握手。
#[tokio::test]
async fn test_ws_connect_bounded_ok_against_real_ws_server() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((sock, _)) = listener.accept().await {
            let _ = tokio_tungstenite::accept_async(sock).await;
        }
    });

    let result =
        ws_connect_bounded_with_timeout(format!("ws://{addr}"), std::time::Duration::from_secs(5))
            .await;
    assert!(
        result.is_ok(),
        "expected successful handshake against a real WS server, got {result:?}"
    );
}

// ---------------------------------------------------------------------------
// ws_message_or_stop（BUG-20261127-018）：内层 WS 读循环的 stop() 即时生效
// 原语（200ms 粒度轮询家族，nostr/mattermost inline 语义的单一实现）。
// ---------------------------------------------------------------------------

// stop 已置位 + 流永不来消息（pending）→ 原语在一个 tick 内返回 Stopped，
// 不依赖消息臂唤醒（旧形态纯旗标检查只在重连决策点，stop 后旧会话无限
// 期继续收发的根因即此）。
#[tokio::test]
async fn test_ws_message_or_stop_returns_stopped_when_flag_cleared() {
    let running = Arc::new(parking_lot::RwLock::new(false));
    let mut rx = futures::stream::pending::<Option<std::result::Result<u8, ()>>>();
    assert!(
        matches!(
            ws_message_or_stop(&mut rx, &running, &LoopEpoch::new(), 0).await,
            WsWait::Stopped
        ),
        "stop 置位时必须返回 Stopped（不等消息）"
    );
}

// running=true + 流有消息 → Item 透传（与裸 next() 的 Item 一致）；
// 流耗尽 → Item(None)（不是 Stopped——流结束照旧走消费方重连臂，
// 与 stop 的「不重连」语义严格区分）。
#[tokio::test]
async fn test_ws_message_or_stop_item_and_stream_end_verbatim() {
    let running = Arc::new(parking_lot::RwLock::new(true));
    // 流元素 = 裸 Result（镜像 ws_rx 的 Item=Result<Message,Error>），
    // next() 产出 Option<Result>——WsWait::Item 持有的正是它。
    let mut rx = futures::stream::iter(vec![Ok::<u8, ()>(7u8)]);
    assert_eq!(
        ws_message_or_stop(&mut rx, &running, &LoopEpoch::new(), 0).await,
        WsWait::Item(Some(Ok(7u8)))
    );
    assert!(
        matches!(
            ws_message_or_stop(&mut rx, &running, &LoopEpoch::new(), 0).await,
            WsWait::Item(None)
        ),
        "流耗尽必须以 Item(None) 透传（不能并入 Stopped，否则服务器关连接后通道不再重连）"
    );
}

// running=true 全程 + 流挂起 → 跨过多个 200ms tick 也不返回
// （消息臂挂起是正确形态；若每 tick 误返回会破坏长连接语义）。
#[tokio::test(start_paused = true)]
async fn test_ws_message_or_stop_running_true_keeps_waiting() {
    let running = Arc::new(parking_lot::RwLock::new(true));
    let mut rx = futures::stream::pending::<Option<std::result::Result<u8, ()>>>();
    let res = tokio::time::timeout(
        std::time::Duration::from_millis(450),
        ws_message_or_stop(&mut rx, &running, &LoopEpoch::new(), 0),
    )
    .await;
    assert!(
        res.is_err(),
        "running=true 时不得提前返回（须继续等消息臂），got {res:?}"
    );
}

// stop 在挂起中途置位（250ms 处）→ 下一个 200ms tick（400ms 处）返回
// Stopped：上界=置位后至多一个 tick。
#[tokio::test(start_paused = true)]
async fn test_ws_message_or_stop_interrupts_pending_stream_mid_wait() {
    let running = Arc::new(parking_lot::RwLock::new(true));
    let mut rx = futures::stream::pending::<Option<std::result::Result<u8, ()>>>();
    let flag = Arc::clone(&running);
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        *flag.write() = false;
    });
    let start = tokio::time::Instant::now();
    assert!(
        matches!(
            ws_message_or_stop(&mut rx, &running, &LoopEpoch::new(), 0).await,
            WsWait::Stopped
        ),
        "stop 置位后必须返回 Stopped"
    );
    let elapsed = start.elapsed();
    assert!(
        elapsed >= std::time::Duration::from_millis(400),
        "250ms 才置位 → 最早在第二个 tick（400ms）返回，got {elapsed:?}"
    );
    assert!(
        elapsed <= std::time::Duration::from_millis(600),
        "stop 置位后至多一个 200ms tick 必须退出，got {elapsed:?}"
    );
}

// BUG-20261226-005：代际失配（running=true 但捕获代号已过期）→ Stopped。
// 退避窗内 stop→start 把 running 置回 true，旧会话只有代际能识别
// 自己已死——这是 ws_message_or_stop epoch 臂的存在理由。
#[tokio::test(start_paused = true)]
async fn test_ws_message_or_stop_epoch_mismatch_returns_stopped() {
    let running = Arc::new(parking_lot::RwLock::new(true));
    let epoch = LoopEpoch::new();
    let my_epoch = epoch.bump(); // 本代循环捕获 1
    epoch.bump(); // 期间发生 stop→start：代际推进到 2
    let mut rx = futures::stream::pending::<Option<std::result::Result<u8, ()>>>();
    assert!(
        matches!(
            ws_message_or_stop(&mut rx, &running, &epoch, my_epoch).await,
            WsWait::Stopped
        ),
        "代际失配必须返回 Stopped（running=true 也不例外）"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261226-005：LoopEpoch 代际
// ---------------------------------------------------------------------------

#[test]
fn loop_epoch_bump_advances_and_is_current_tracks_generation() {
    let e = super::LoopEpoch::new();
    assert!(e.is_current(0), "初始代 = 0：0 号捕获视为当前代");
    let g1 = e.bump();
    assert_eq!(g1, 1, "首次 bump 返回 1");
    assert!(!e.is_current(0), "bump 后旧代号 0 失配（旧循环退出条件）");
    assert!(e.is_current(1), "当前代号 1 视为存活");
    let g2 = e.bump();
    assert_eq!(g2, 2, "再次 bump 递增");
    assert!(!e.is_current(g1), "前一代号随新 bump 失配");
    assert!(e.is_current(g2));
}

#[test]
fn loop_epoch_clone_shares_counter() {
    let e = super::LoopEpoch::new();
    let e2 = e.clone();
    let g = e2.bump();
    assert_eq!(g, 1, "克隆共享同一计数器（跨持有方可见）");
    assert!(!e.is_current(0), "原持有方同样看到代际推进");
    assert!(e.is_current(g));
}
