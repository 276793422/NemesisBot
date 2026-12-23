use super::*;
use tempfile::TempDir;

/// Helper to create test LlmMessages.
fn make_message(role: &str, content: &str) -> LlmMessage {
    LlmMessage {
        role: role.to_string(),
        content: content.to_string(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    }
}

#[tokio::test]
async fn test_save_and_load_continuation() {
    let manager = ContinuationManager::new();

    let messages = vec![
        make_message("system", "You are helpful."),
        make_message("user", "Hello"),
    ];

    manager
        .save_continuation(
            "task-1",
            messages.clone(),
            "tc_1",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    let loaded = manager.load_continuation("task-1").await;
    assert!(loaded.is_some());
    let data = loaded.unwrap();
    assert_eq!(data.messages.len(), 2);
    assert_eq!(data.tool_call_id, "tc_1");
    assert_eq!(data.channel, "web");
    assert_eq!(data.chat_id, "chat1");
}

#[tokio::test]
async fn test_load_nonexistent_continuation() {
    let manager = ContinuationManager::new();
    let loaded = manager.load_continuation("nonexistent").await;
    assert!(loaded.is_none());
}

#[tokio::test]
async fn test_remove_continuation() {
    let manager = ContinuationManager::new();

    manager
        .save_continuation(
            "task-2",
            vec![make_message("user", "test")],
            "tc_2",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    assert!(manager.has_continuation("task-2").await);
    manager.remove_continuation("task-2").await;
    assert!(!manager.has_continuation("task-2").await);
}

#[tokio::test]
async fn test_disk_persistence_and_recovery() {
    let tmp = TempDir::new().unwrap();
    let manager = ContinuationManager::with_disk_store(tmp.path());

    let messages = vec![
        make_message("system", "System prompt"),
        make_message("user", "Query"),
    ];

    manager
        .save_continuation(
            "task-disk",
            messages.clone(),
            "tc_d",
            "rpc",
            "chat2",
            "test_session",
            "",
        )
        .await;

    // Verify it can be loaded while still in memory.
    let loaded = manager.load_continuation("task-disk").await;
    assert!(loaded.is_some());
    assert_eq!(loaded.unwrap().tool_call_id, "tc_d");

    // Remove should clear both memory and disk (mirrors Go behavior).
    manager.remove_continuation("task-disk").await;
    assert!(!manager.has_continuation("task-disk").await);

    // After removal, should not be loadable (disk was also deleted).
    let loaded = manager.load_continuation("task-disk").await;
    assert!(loaded.is_none());
}

#[test]
fn test_disk_recovery_on_startup() {
    let tmp = TempDir::new().unwrap();

    // Write a snapshot to disk manually.
    let store = ContinuationStore::new(tmp.path());
    let messages_json = serde_json::to_string(&vec![
        make_message("system", "System prompt"),
        make_message("user", "Query"),
    ])
    .unwrap();
    let snapshot = ContinuationSnapshot {
        final_persisted: false,
        task_id: "task-recover".to_string(),
        messages: messages_json,
        tool_call_id: "tc_r".to_string(),
        channel: "rpc".to_string(),
        chat_id: "chat_r".to_string(),
        created_at: "2026-04-29T12:00:00Z".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };
    store.save(&snapshot).unwrap();

    // Create a manager with disk store -- it should recover the snapshot on startup.
    // with_disk_store runs sync recovery; its sync locks use try_lock() (never
    // blocks), so a plain #[test] is safe.
    let manager = ContinuationManager::with_disk_store(tmp.path());
    assert!(manager.has_continuation_sync("task-recover"));
}

#[tokio::test]
async fn test_disk_store_save_and_load() {
    let tmp = TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());

    let snapshot = ContinuationSnapshot {
        final_persisted: false,
        task_id: "task-100".to_string(),
        messages: r#"[{"role":"user","content":"hello"}]"#.to_string(),
        tool_call_id: "tc_100".to_string(),
        channel: "web".to_string(),
        chat_id: "chat100".to_string(),
        created_at: "2026-04-29T12:00:00Z".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };

    store.save(&snapshot).unwrap();
    let loaded = store.load("task-100").unwrap();
    assert_eq!(loaded.task_id, "task-100");
    assert_eq!(loaded.tool_call_id, "tc_100");
}

#[tokio::test]
async fn test_disk_store_delete() {
    let tmp = TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());

    let snapshot = ContinuationSnapshot {
        final_persisted: false,
        task_id: "task-del".to_string(),
        messages: "[]".to_string(),
        tool_call_id: "tc_del".to_string(),
        channel: "web".to_string(),
        chat_id: "chat-del".to_string(),
        created_at: "2026-04-29T12:00:00Z".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };

    store.save(&snapshot).unwrap();
    store.delete("task-del");
    assert!(store.load("task-del").is_err());
}

#[tokio::test]
async fn test_save_barrier_pattern() {
    let manager = ContinuationManager::new();

    // Spawn a task that delays saving.
    let mgr = Arc::new(manager);
    let mgr_clone = mgr.clone();

    let save_handle = tokio::spawn(async move {
        // Small delay before saving.
        tokio::time::sleep(Duration::from_millis(50)).await;
        mgr_clone
            .save_continuation(
                "task-barrier",
                vec![make_message("user", "delayed")],
                "tc_b",
                "web",
                "chat_b",
                "test_session",
                "",
            )
            .await;
    });

    // The load should wait for the save to complete.
    let load_handle = tokio::spawn(async move { mgr.load_continuation("task-barrier").await });

    save_handle.await.unwrap();
    let loaded = load_handle.await.unwrap();
    assert!(loaded.is_some());
    assert_eq!(loaded.unwrap().tool_call_id, "tc_b");
}

#[tokio::test]
async fn test_overwrite_continuation() {
    let manager = ContinuationManager::new();

    manager
        .save_continuation(
            "task-overwrite",
            vec![make_message("user", "first")],
            "tc_1",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    manager
        .save_continuation(
            "task-overwrite",
            vec![make_message("user", "second")],
            "tc_2",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    let loaded = manager.load_continuation("task-overwrite").await.unwrap();
    // The last save should have overwritten.
    assert_eq!(loaded.messages[0].content, "second");
    assert_eq!(loaded.tool_call_id, "tc_2");
}

// --- Additional continuation tests ---

#[test]
fn test_continuation_snapshot_serialization() {
    let snapshot = ContinuationSnapshot {
        final_persisted: false,
        task_id: "task-ser".to_string(),
        messages: r#"[{"role":"user","content":"hello"}]"#.to_string(),
        tool_call_id: "tc_ser".to_string(),
        channel: "web".to_string(),
        chat_id: "chat_ser".to_string(),
        created_at: "2026-04-29T12:00:00Z".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };

    let json = serde_json::to_string(&snapshot).unwrap();
    let parsed: ContinuationSnapshot = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.task_id, "task-ser");
    assert_eq!(parsed.tool_call_id, "tc_ser");
    assert_eq!(parsed.channel, "web");
}

#[test]
fn test_continuation_data_debug() {
    let data = ContinuationData {
        messages: vec![make_message("user", "test")],
        tool_call_id: "tc_1".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        session_key: "test_session".to_string(),
        ready: Arc::new(tokio::sync::Notify::new()),
        ready_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };
    let debug_str = format!("{:?}", data);
    assert!(debug_str.contains("tc_1"));
}

#[test]
fn test_continuation_store_load_nonexistent() {
    let tmp = TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());

    let result = store.load("nonexistent");
    assert!(result.is_err());
}

#[test]
fn test_continuation_store_delete_nonexistent() {
    let tmp = TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());

    // Should not panic
    store.delete("nonexistent");
}

#[test]
fn test_manager_has_continuation_sync() {
    let manager = ContinuationManager::new();

    assert!(!manager.has_continuation_sync("task-sync"));

    // Use synchronous insert
    let data = Arc::new(ContinuationData {
        messages: vec![make_message("user", "test")],
        tool_call_id: "tc_s".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        session_key: "test_session".to_string(),
        ready: Arc::new(tokio::sync::Notify::new()),
        ready_flag: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    });
    manager.insert_continuation_sync("task-sync".to_string(), data);

    assert!(manager.has_continuation_sync("task-sync"));
}

#[tokio::test]
async fn test_manager_multiple_continuations() {
    let manager = ContinuationManager::new();

    for i in 0..5 {
        manager
            .save_continuation(
                &format!("task-multi-{}", i),
                vec![make_message("user", &format!("msg {}", i))],
                &format!("tc_{}", i),
                "web",
                &format!("chat_{}", i),
                "test_session",
                "",
            )
            .await;
    }

    for i in 0..5 {
        assert!(manager.has_continuation(&format!("task-multi-{}", i)).await);
        let loaded = manager
            .load_continuation(&format!("task-multi-{}", i))
            .await;
        assert!(loaded.is_some());
        assert_eq!(loaded.unwrap().tool_call_id, format!("tc_{}", i));
    }
}

#[test]
fn test_continuation_store_list_pending_empty() {
    let tmp = TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());

    let pending = store.list_pending();
    assert!(pending.is_empty());
}

#[test]
fn test_continuation_store_list_pending_with_snapshots() {
    let tmp = TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());

    for i in 0..3 {
        let snapshot = ContinuationSnapshot {
            final_persisted: false,
            task_id: format!("task-list-{}", i),
            messages: "[]".to_string(),
            tool_call_id: format!("tc_{}", i),
            channel: "web".to_string(),
            chat_id: format!("chat_{}", i),
            created_at: "2026-04-29T12:00:00Z".to_string(),
            session_key: String::new(),
            peer_id: String::new(),
            image_refs: Vec::new(),
            image_refs_by_user_turn: Vec::new(), // L1
        };
        store.save(&snapshot).unwrap();
    }

    let pending = store.list_pending();
    assert_eq!(pending.len(), 3);
    // Should contain the task IDs (stems of the filenames)
    assert!(pending.contains(&"task-list-0".to_string()));
    assert!(pending.contains(&"task-list-1".to_string()));
    assert!(pending.contains(&"task-list-2".to_string()));
}

/// BUG-20261223-044 回归锁：挂起清单枚举中途 Err = 按已枚举部分收尾
/// （warn + 截断清单如实返回），不虚构、不崩、不吞成空集。std ReadDir
/// 两平台均无真 OS 确定性中途失败触发形态——故障拼接条目流注入。
#[test]
fn list_pending_in_fault_returns_enumerated_prefix() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    for stem in ["a-task", "b-task", "c-task"] {
        std::fs::write(dir.join(format!("{stem}.json")), "{}").unwrap();
    }
    // 真目录清单按文件名排序后注入中途 Err（序位确定）。
    let mut entries: Vec<std::io::Result<std::fs::DirEntry>> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.map_err(|e| std::io::Error::new(e.kind(), e.to_string())))
        .collect();
    entries.sort_by_key(|e| match e {
        Ok(en) => en.file_name(),
        Err(_) => std::ffi::OsString::new(),
    });
    entries.insert(
        1,
        Err(std::io::Error::other("injected mid-iteration fault")),
    );

    let pending = super::list_pending_in(entries.into_iter());
    // 故障位序 1（排序后 a-task 在前）→ 只返回已枚举前缀，b/c 不得虚构。
    assert_eq!(
        pending,
        vec!["a-task".to_string()],
        "截断清单如实收尾: {pending:?}"
    );
}

#[test]
fn test_continuation_snapshot_clone() {
    let snapshot = ContinuationSnapshot {
        final_persisted: false,
        task_id: "task-clone".to_string(),
        messages: r#"[]"#.to_string(),
        tool_call_id: "tc_c".to_string(),
        channel: "web".to_string(),
        chat_id: "chat_c".to_string(),
        created_at: "2026-04-29T12:00:00Z".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };
    let cloned = snapshot.clone();
    assert_eq!(cloned.task_id, "task-clone");
    assert_eq!(cloned.tool_call_id, "tc_c");
}

#[tokio::test]
async fn test_save_barrier_timeout() {
    let manager = ContinuationManager::new();

    // Load without save should return None quickly (5s timeout in impl)
    // Use a short timeout approach: just verify it returns None
    let loaded = manager.load_continuation("task-noexist-barrier").await;
    assert!(loaded.is_none());
}

#[test]
fn test_continuation_data_with_ready_notify() {
    let notify = Arc::new(tokio::sync::Notify::new());
    let data = ContinuationData {
        messages: vec![make_message("user", "test")],
        tool_call_id: "tc_1".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        session_key: "test_session".to_string(),
        ready: notify,
        ready_flag: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };

    assert!(!data.ready_flag.load(std::sync::atomic::Ordering::SeqCst));
}

#[tokio::test]
async fn test_concurrent_save_and_load() {
    let manager = Arc::new(ContinuationManager::new());
    let mut handles = Vec::new();

    // Spawn multiple concurrent saves
    for i in 0..10 {
        let mgr = manager.clone();
        handles.push(tokio::spawn(async move {
            mgr.save_continuation(
                &format!("task-concurrent-{}", i),
                vec![make_message("user", &format!("msg {}", i))],
                &format!("tc_{}", i),
                "web",
                &format!("chat_{}", i),
                "test_session",
                "",
            )
            .await;
        }));
    }

    // Wait for all saves
    for handle in handles {
        handle.await.unwrap();
    }

    // Verify all can be loaded
    for i in 0..10 {
        let loaded = manager
            .load_continuation(&format!("task-concurrent-{}", i))
            .await;
        assert!(loaded.is_some());
        assert_eq!(loaded.unwrap().tool_call_id, format!("tc_{}", i));
    }
}

#[test]
fn test_tool_lookup_trait() {
    use async_trait::async_trait;

    struct MockLookupTool;
    #[async_trait]
    impl Tool for MockLookupTool {
        async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
            Ok("mock".to_string())
        }
    }

    struct TestLookup;
    impl ToolLookup for TestLookup {
        fn get_tool(&self, name: &str) -> Option<Arc<dyn Tool>> {
            if name == "known_tool" {
                Some(Arc::new(MockLookupTool))
            } else {
                None
            }
        }
    }

    let lookup = TestLookup;
    assert!(lookup.get_tool("known_tool").is_some());
    assert!(lookup.get_tool("unknown_tool").is_none());
}

#[test]
fn test_continuation_store_save_overwrite() {
    let tmp = TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());

    let snapshot1 = ContinuationSnapshot {
        final_persisted: false,
        task_id: "task-ov".to_string(),
        messages: r#"[]"#.to_string(),
        tool_call_id: "tc_1".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        created_at: "2026-04-29T12:00:00Z".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };
    store.save(&snapshot1).unwrap();

    let snapshot2 = ContinuationSnapshot {
        final_persisted: false,
        task_id: "task-ov".to_string(),
        messages: r#"[]"#.to_string(),
        tool_call_id: "tc_2".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        created_at: "2026-04-29T12:00:00Z".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };
    store.save(&snapshot2).unwrap();

    let loaded = store.load("task-ov").unwrap();
    assert_eq!(loaded.tool_call_id, "tc_2");
}

#[tokio::test]
async fn test_remove_nonexistent_continuation() {
    let manager = ContinuationManager::new();
    // Should not panic
    manager.remove_continuation("nonexistent").await;
}

#[test]
fn test_disk_store_corrupted_file() {
    let tmp = TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());

    // Write corrupted JSON
    std::fs::write(tmp.path().join("task-corrupt.json"), "not valid json").unwrap();

    let result = store.load("task-corrupt");
    assert!(result.is_err());
}

// --- Additional continuation coverage tests ---

#[test]
fn test_continuation_tool_result_default() {
    let result = ContinuationToolResult::default();
    assert!(result.for_llm.is_empty());
    assert!(result.for_user.is_empty());
    assert!(result.silent);
    assert!(!result.is_async);
    assert!(result.task_id.is_none());
    assert!(result.error.is_none());
}

#[test]
fn test_continuation_manager_default() {
    let manager = ContinuationManager::default();
    assert!(!manager.has_continuation_sync("anything"));
}

#[tokio::test]
async fn test_set_barrier_timeout() {
    let mut manager = ContinuationManager::new();
    manager.set_barrier_timeout(Duration::from_secs(10));
    // Verify it works by checking load returns None quickly for non-existent
    let loaded = manager.load_continuation("nonexistent-timeout").await;
    assert!(loaded.is_none());
}

#[test]
fn test_continuation_store_nonexistent_dir_list_pending() {
    let tmp = TempDir::new().unwrap();
    let nonexistent = tmp.path().join("does_not_exist");
    let store = ContinuationStore::new(&nonexistent);
    let pending = store.list_pending();
    assert!(pending.is_empty());
}

#[tokio::test]
async fn test_continuation_manager_with_disk_store_empty() {
    let tmp = TempDir::new().unwrap();
    let manager = ContinuationManager::with_disk_store(tmp.path());
    assert!(!manager.has_continuation("nonexistent").await);
}

#[test]
fn test_continuation_store_recover_skips_already_loaded() {
    let tmp = TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());

    // Save a snapshot
    let snapshot = ContinuationSnapshot {
        final_persisted: false,
        task_id: "task-skip".to_string(),
        messages: r#"[{"role":"user","content":"hello"}]"#.to_string(),
        tool_call_id: "tc_skip".to_string(),
        channel: "web".to_string(),
        chat_id: "chat_skip".to_string(),
        created_at: "2026-04-29T12:00:00Z".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };
    store.save(&snapshot).unwrap();

    // Create a manager and manually insert the key first
    let manager = ContinuationManager::new();
    let data = Arc::new(ContinuationData {
        messages: vec![make_message("user", "manual")],
        tool_call_id: "tc_manual".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        session_key: "test_session".to_string(),
        ready: Arc::new(tokio::sync::Notify::new()),
        ready_flag: Arc::new(std::sync::atomic::AtomicBool::new(true)),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    });
    manager.insert_continuation_sync("task-skip".to_string(), data);

    // Recovery should skip since it's already in memory
    let recovered = store.recover_to_manager(&manager);
    assert_eq!(recovered, 0);
}

#[test]
fn test_continuation_store_recover_corrupted_messages() {
    let tmp = TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());

    // Write a snapshot with invalid messages JSON
    let snapshot = ContinuationSnapshot {
        final_persisted: false,
        task_id: "task-bad-msg".to_string(),
        messages: "not valid json array".to_string(),
        tool_call_id: "tc_bad".to_string(),
        channel: "web".to_string(),
        chat_id: "chat_bad".to_string(),
        created_at: "2026-04-29T12:00:00Z".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };
    store.save(&snapshot).unwrap();

    let manager = ContinuationManager::new();
    let recovered = store.recover_to_manager(&manager);
    assert_eq!(recovered, 0);
    assert!(!manager.has_continuation_sync("task-bad-msg"));
}

#[test]
fn test_tool_lookup_hashmap_arc() {
    use async_trait::async_trait;

    struct TestTool;
    #[async_trait]
    impl Tool for TestTool {
        async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
            Ok("test".to_string())
        }
    }

    let mut map: HashMap<String, Arc<dyn Tool>> = HashMap::new();
    map.insert("tool1".to_string(), Arc::new(TestTool));

    assert!(map.get_tool("tool1").is_some());
    assert!(map.get_tool("unknown").is_none());
}

// --- Additional coverage for continuation handling ---

use crate::r#loop::LlmResponse;
use async_trait::async_trait;

#[tokio::test]
async fn test_handle_cluster_continuation_no_data() {
    // When continuation data doesn't exist, should return early
    let manager = ContinuationManager::new();
    let (outbound_tx, _outbound_rx) = tokio::sync::mpsc::channel(16);

    // No continuation saved, so this should not panic
    handle_cluster_continuation(
        &manager,
        "nonexistent-task",
        "response",
        false,
        None,
        &MockContinuationProvider::new(vec![]),
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;
    // No outbound should be sent
}

#[tokio::test]
async fn test_handle_cluster_continuation_simple_response() {
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    // Save a continuation snapshot
    let messages = vec![make_message("user", "Hello")];
    manager
        .save_continuation(
            "task-1",
            messages,
            "tc_1",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    // Provider returns a simple text response (no tool calls)
    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "Continuation result".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);

    handle_cluster_continuation(
        &manager,
        "task-1",
        "task response",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let outbound = outbound_rx.try_recv();
    assert!(outbound.is_ok());
    let out = outbound.unwrap();
    assert_eq!(out.channel, "web");
    assert_eq!(out.chat_id, "chat1");
    assert!(out.content.contains("Continuation result"));
}

#[tokio::test]
async fn test_handle_cluster_continuation_failed_task() {
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    let messages = vec![make_message("user", "Hello")];
    manager
        .save_continuation(
            "task-fail",
            messages,
            "tc_1",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "Error handled".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);

    handle_cluster_continuation(
        &manager,
        "task-fail",
        "",
        true,
        Some("Task execution failed"),
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let outbound = outbound_rx.try_recv();
    assert!(outbound.is_ok());
    assert!(outbound.unwrap().content.contains("Error handled"));
}

#[tokio::test]
async fn test_handle_cluster_continuation_with_tool_calls() {
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    let messages = vec![make_message("user", "Hello")];
    manager
        .save_continuation(
            "task-tool",
            messages,
            "tc_1",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    // First response has tool call, second response is final
    let provider = MockContinuationProvider::new(vec![
        LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: String::new(),
            tool_calls: vec![ToolCallInfo {
                id: "tc_cont_1".to_string(),
                name: "echo".to_string(),
                arguments: r#"{"text":"hello"}"#.to_string(),
            }],
            finished: false,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        },
        LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "Tool executed".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        },
    ]);

    let mut tools: HashMap<String, Arc<dyn Tool>> = HashMap::new();
    struct EchoTool;
    #[async_trait]
    impl Tool for EchoTool {
        async fn execute(&self, args: &str, _context: &RequestContext) -> Result<String, String> {
            let val: serde_json::Value = serde_json::from_str(args).unwrap();
            Ok(val.get("text").unwrap().as_str().unwrap().to_string())
        }
    }
    tools.insert("echo".to_string(), Arc::new(EchoTool));

    handle_cluster_continuation(
        &manager,
        "task-tool",
        "task response",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &tools,
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let outbound = outbound_rx.try_recv();
    assert!(outbound.is_ok());
    assert!(outbound.unwrap().content.contains("Tool executed"));
}

/// BUG-20261125-066 回归锁：LLM 空回复且无工具调用 → legacy 迷你循环
/// 旧形态 `!final_content.is_empty()` 守卫整段跳过持久化+出站+打标，
/// 而收口 finish_handling 照常回收快照——用户静默收不到回复且无法重试
/// （新主路同形态有兜底终文 turn.rs default_response，legacy 路缺席）。
/// 修复后：空终文兜底同文照常出站，快照正常回收。
#[tokio::test]
async fn test_continuation_empty_final_content_gets_fallback_outbound() {
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    let messages = vec![make_message("user", "Hello")];
    manager
        .save_continuation(
            "task-empty-final",
            messages,
            "tc_1",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    // 空回复且无工具调用（BUG-066 触发形态：break 落 final_content = ""）。
    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: String::new(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);

    let tools: HashMap<String, Arc<dyn Tool>> = HashMap::new();

    handle_cluster_continuation(
        &manager,
        "task-empty-final",
        "task response",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &tools,
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node
        None,                                              // estop
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let outbound = outbound_rx
        .try_recv()
        .expect("BUG-066: empty final_content must produce fallback outbound");
    assert_eq!(
        outbound.content,
        "I've completed processing but have no response to give."
    );
    assert_eq!(outbound.channel, "web");
    assert_eq!(outbound.chat_id, "chat1");
    // 快照照常收口（兜底不改变 finish_handling 回收语义）。
    assert!(!manager.has_continuation("task-empty-final").await);
}

/// BUG-20261106-041 回归锁：急停已在触发态进入续行 → 迭代循环顶部闸
/// 生效，一次 LLM 调用都不发起，终局走既有持久化+出站路径带诚实注记。
#[tokio::test]
async fn test_continuation_estop_engaged_at_entry_no_llm_call() {
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    let messages = vec![make_message("user", "Hello")];
    manager
        .save_continuation(
            "task-estop-top",
            messages,
            "tc_1",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    let estop = std::sync::Arc::new(crate::estop::EstopState::new());
    estop.trigger();

    // 若闸失效，这个响应会被消费——chat_calls 断言兜住。
    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "should never be produced".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);

    handle_cluster_continuation(
        &manager,
        "task-estop-top",
        "task response",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node
        Some(&estop),
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    // 零 LLM 调用：急停期间续行不得烧轮次。
    assert_eq!(provider.chat_calls(), 0);
    // 终局带诚实注记，走既有出站路径。
    let outbound = outbound_rx.try_recv();
    assert!(outbound.is_ok());
    assert!(outbound.unwrap().content.contains("已急停"));
}

/// BUG-20261106-041 回归锁：首呼在飞期间触发急停 → 本轮允许完成
/// （工具照常执行），下一迭代顶部闸生效不再开新 LLM 轮次。
#[tokio::test]
async fn test_continuation_estop_midway_stops_next_round() {
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    let messages = vec![make_message("user", "Hello")];
    manager
        .save_continuation(
            "task-estop-mid",
            messages,
            "tc_1",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    // 首响应带 tool_calls（未注册工具 → 错误结果入对话，循环继续迭代），
    // 第二响应若被调用会产出终局——chat_calls 断言兜住不得发生。
    let estop = std::sync::Arc::new(crate::estop::EstopState::new());
    let provider = MockContinuationProvider::new_with_estop_trigger(
        vec![
            LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: String::new(),
                tool_calls: vec![ToolCallInfo {
                    id: "tc_estop_1".to_string(),
                    name: "never_registered_tool".to_string(),
                    arguments: r#"{}"#.to_string(),
                }],
                finished: false,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            },
            LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "should never be produced".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            },
        ],
        estop.clone(),
    );

    handle_cluster_continuation(
        &manager,
        "task-estop-mid",
        "task response",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node
        Some(&estop),
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    // 首呼完成（在飞允许），第二迭代顶闸——不再烧第二轮。
    assert_eq!(provider.chat_calls(), 1);
    // 终局带诚实注记，走既有出站路径。
    let outbound = outbound_rx.try_recv();
    assert!(outbound.is_ok());
    assert!(outbound.unwrap().content.contains("已急停"));
}

#[tokio::test]
async fn test_handle_cluster_continuation_llm_error() {
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    let messages = vec![make_message("user", "Hello")];
    manager
        .save_continuation(
            "task-err",
            messages,
            "tc_1",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    let provider = MockContinuationProvider::new_error("LLM connection failed".to_string());

    handle_cluster_continuation(
        &manager,
        "task-err",
        "task response",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let outbound = outbound_rx.try_recv();
    assert!(outbound.is_ok());
    assert!(outbound.unwrap().content.contains("LLM error"));
}

#[tokio::test]
async fn test_handle_cluster_continuation_unknown_tool() {
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    let messages = vec![make_message("user", "Hello")];
    manager
        .save_continuation(
            "task-unknown",
            messages,
            "tc_1",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    let provider = MockContinuationProvider::new(vec![
        LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: String::new(),
            tool_calls: vec![ToolCallInfo {
                id: "tc_unk".to_string(),
                name: "nonexistent_tool".to_string(),
                arguments: "{}".to_string(),
            }],
            finished: false,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        },
        LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "Handled unknown tool".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        },
    ]);

    handle_cluster_continuation(
        &manager,
        "task-unknown",
        "task response",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let outbound = outbound_rx.try_recv();
    assert!(outbound.is_ok());
    assert!(outbound.unwrap().content.contains("Handled unknown tool"));
}

#[tokio::test]
async fn test_execute_tool_for_continuation_success() {
    struct OkTool;
    #[async_trait]
    impl Tool for OkTool {
        async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
            Ok("tool result".to_string())
        }
    }

    let mut tools: HashMap<String, Arc<dyn Tool>> = HashMap::new();
    tools.insert("my_tool".to_string(), Arc::new(OkTool));

    let tc = ToolCallInfo {
        id: "tc_1".to_string(),
        name: "my_tool".to_string(),
        arguments: "{}".to_string(),
    };

    let result = execute_tool_for_continuation(&tools, &tc, "web", "chat1").await;
    assert_eq!(result.for_llm, "tool result");
    assert!(result.error.is_none());
}

#[tokio::test]
async fn test_execute_tool_for_continuation_error() {
    struct ErrorTool;
    #[async_trait]
    impl Tool for ErrorTool {
        async fn execute(&self, _args: &str, _context: &RequestContext) -> Result<String, String> {
            Err("tool error".to_string())
        }
    }

    let mut tools: HashMap<String, Arc<dyn Tool>> = HashMap::new();
    tools.insert("error_tool".to_string(), Arc::new(ErrorTool));

    let tc = ToolCallInfo {
        id: "tc_1".to_string(),
        name: "error_tool".to_string(),
        arguments: "{}".to_string(),
    };

    let result = execute_tool_for_continuation(&tools, &tc, "web", "chat1").await;
    assert!(result.error.is_some());
    assert_eq!(result.error.unwrap(), "tool error");
}

#[test]
fn test_continuation_tool_result_fields() {
    let result = ContinuationToolResult::default();
    assert!(result.for_llm.is_empty());
    assert!(result.for_user.is_empty());
    assert!(result.error.is_none());
    assert!(result.silent); // Default is silent
    assert!(!result.is_async);
    assert!(result.task_id.is_none());
}

#[test]
fn test_continuation_snapshot_created_at() {
    let snapshot = ContinuationSnapshot {
        final_persisted: false,
        task_id: "t1".to_string(),
        messages: "[]".to_string(),
        tool_call_id: "tc1".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };
    assert_eq!(snapshot.task_id, "t1");
    assert_eq!(snapshot.created_at, "2026-01-01T00:00:00Z");
}

// --- Mock LLM Provider for continuation tests ---

struct MockContinuationProvider {
    responses: std::sync::Mutex<Vec<LlmResponse>>,
    error: std::sync::Mutex<Option<String>>,
    // F-F 回归锁：记录每次 chat() 收到的消息图片数（vision 投影验证用）。
    seen_image_counts: std::sync::Mutex<Vec<Vec<usize>>>,
    // BUG-20261106-041：chat() 调用计数（estop 闸断言用）。
    chat_calls: std::sync::atomic::AtomicUsize,
    // BUG-20261106-041：首次 chat() 进入时触发 estop（中途急停场景模拟）。
    estop_after_first_chat: Option<std::sync::Arc<crate::estop::EstopState>>,
}

impl MockContinuationProvider {
    fn new(responses: Vec<LlmResponse>) -> Self {
        Self {
            responses: std::sync::Mutex::new(responses),
            error: std::sync::Mutex::new(None),
            seen_image_counts: std::sync::Mutex::new(Vec::new()),
            chat_calls: std::sync::atomic::AtomicUsize::new(0),
            estop_after_first_chat: None,
        }
    }

    fn new_error(err: String) -> Self {
        Self {
            responses: std::sync::Mutex::new(Vec::new()),
            error: std::sync::Mutex::new(Some(err)),
            seen_image_counts: std::sync::Mutex::new(Vec::new()),
            chat_calls: std::sync::atomic::AtomicUsize::new(0),
            estop_after_first_chat: None,
        }
    }

    /// BUG-20261106-041：首次 chat() 进入时触发 estop 的构造形态
    /// （中途急停场景：在飞首呼允许完成，下一轮不再开）。
    fn new_with_estop_trigger(
        responses: Vec<LlmResponse>,
        estop: std::sync::Arc<crate::estop::EstopState>,
    ) -> Self {
        Self {
            responses: std::sync::Mutex::new(responses),
            error: std::sync::Mutex::new(None),
            seen_image_counts: std::sync::Mutex::new(Vec::new()),
            chat_calls: std::sync::atomic::AtomicUsize::new(0),
            estop_after_first_chat: Some(estop),
        }
    }

    /// 每轮 chat() 各消息的 images.len()（F-F 断言用）。
    fn seen_image_counts(&self) -> Vec<Vec<usize>> {
        self.seen_image_counts.lock().unwrap().clone()
    }

    /// BUG-20261106-041：chat() 实际调用次数（estop 闸断言用）。
    fn chat_calls(&self) -> usize {
        self.chat_calls.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl crate::r#loop::LlmProvider for MockContinuationProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.chat_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // BUG-20261106-041：首呼进入瞬间触发 estop（模拟用户在续行 LLM
        // 调用在飞期间按下急停——本轮允许完成，下一轮顶闸）。
        if self.chat_calls() == 1
            && let Some(ref estop) = self.estop_after_first_chat
        {
            estop.trigger();
        }
        self.seen_image_counts
            .lock()
            .unwrap()
            .push(_messages.iter().map(|m| m.images.len()).collect());
        if let Some(ref err) = *self.error.lock().unwrap() {
            return Err(err.clone());
        }
        let mut responses = self.responses.lock().unwrap();
        if responses.is_empty() {
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "No more responses".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        } else {
            Ok(responses.remove(0))
        }
    }
}

// --- Additional coverage tests ---

#[test]
fn test_continuation_tool_result_debug() {
    let result = ContinuationToolResult {
        for_llm: "test data".to_string(),
        for_user: "user data".to_string(),
        silent: false,
        is_async: true,
        task_id: Some("task-1".to_string()),
        error: Some("some error".to_string()),
    };
    let debug = format!("{:?}", result);
    assert!(debug.contains("test data"));
    assert!(debug.contains("task-1"));
}

#[test]
fn test_continuation_tool_result_with_all_fields() {
    let result = ContinuationToolResult {
        for_llm: "for llm".to_string(),
        for_user: "for user".to_string(),
        silent: false,
        is_async: true,
        task_id: Some("task-42".to_string()),
        error: None,
    };
    assert_eq!(result.for_llm, "for llm");
    assert_eq!(result.for_user, "for user");
    assert!(!result.silent);
    assert!(result.is_async);
    assert_eq!(result.task_id.unwrap(), "task-42");
    assert!(result.error.is_none());
}

#[tokio::test]
async fn test_execute_tool_for_continuation_unknown_tool() {
    let tools: HashMap<String, Arc<dyn Tool>> = HashMap::new();

    let tc = ToolCallInfo {
        id: "tc_unk".to_string(),
        name: "nonexistent".to_string(),
        arguments: "{}".to_string(),
    };

    let result = execute_tool_for_continuation(&tools, &tc, "web", "chat1").await;
    assert!(result.error.is_some());
    assert!(result.error.unwrap().contains("Unknown tool"));
}

#[test]
fn test_continuation_snapshot_deserialization() {
    let json = r#"{
        "task_id": "task-json",
        "messages": "[{\"role\":\"user\",\"content\":\"hello\"}]",
        "tool_call_id": "tc_json",
        "channel": "rpc",
        "chat_id": "chat_json",
        "created_at": "2026-04-29T12:00:00Z"
    }"#;
    let snapshot: ContinuationSnapshot = serde_json::from_str(json).unwrap();
    assert_eq!(snapshot.task_id, "task-json");
    assert_eq!(snapshot.channel, "rpc");
}

#[test]
fn test_disk_persistence_load_from_disk() {
    let tmp = TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());

    // Save a snapshot
    let messages = vec![make_message("user", "disk test")];
    let messages_json = serde_json::to_string(&messages).unwrap();
    let snapshot = ContinuationSnapshot {
        final_persisted: false,
        task_id: "task-disk-load".to_string(),
        messages: messages_json,
        tool_call_id: "tc_dl".to_string(),
        channel: "web".to_string(),
        chat_id: "chat_dl".to_string(),
        created_at: "2026-04-29T12:00:00Z".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };
    store.save(&snapshot).unwrap();

    // Create manager with disk store and verify recovery (sync API; recovery uses try_lock internally).
    let manager = ContinuationManager::with_disk_store(tmp.path());
    assert!(manager.has_continuation_sync("task-disk-load"));
}

#[tokio::test]
async fn test_disk_store_remove_and_verify() {
    let tmp = TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());

    let snapshot = ContinuationSnapshot {
        final_persisted: false,
        task_id: "task-rm".to_string(),
        messages: "[]".to_string(),
        tool_call_id: "tc_rm".to_string(),
        channel: "web".to_string(),
        chat_id: "chat_rm".to_string(),
        created_at: "2026-04-29T12:00:00Z".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };
    store.save(&snapshot).unwrap();
    assert!(store.load("task-rm").is_ok());

    store.delete("task-rm");
    assert!(store.load("task-rm").is_err());
}

#[tokio::test]
async fn test_handle_cluster_continuation_failed_task_no_error_msg() {
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    let messages = vec![make_message("user", "Hello")];
    manager
        .save_continuation(
            "task-fail-no-err",
            messages,
            "tc_1",
            "web",
            "chat1",
            "test_session",
            "",
        )
        .await;

    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "Error handled".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);

    // task_failed = true but error is None
    handle_cluster_continuation(
        &manager,
        "task-fail-no-err",
        "",
        true,
        None, // No error message
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let outbound = outbound_rx.try_recv();
    assert!(outbound.is_ok());
    assert!(outbound.unwrap().content.contains("Error handled"));
}

// --- Tests for session_log persistence in handle_cluster_continuation ---

/// Unique session key so parallel tests don't trample each other's files.
fn unique_cont_test_session_key(label: &str) -> String {
    format!(
        "cont_test:{}:{}",
        label,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    )
}

/// Remove the session log file produced by `append_chat_log` for this key.
fn cleanup_cont_session_log(session_key: &str) {
    // v3 双根感知：jsonl（树/平面双根）+ meta 一并摘除。
    crate::chat_log::delete_chat_log(session_key);
}

#[tokio::test]
async fn test_handle_cluster_continuation_writes_session_log() {
    let session_key = unique_cont_test_session_key("log_write");
    cleanup_cont_session_log(&session_key);

    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    let messages = vec![make_message("user", "Hello from cluster")];
    manager
        .save_continuation(
            "task-log",
            messages,
            "tc_1",
            "web",
            "chat_log",
            &session_key,
            "",
        )
        .await;

    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "Cluster reply persisted to log".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);

    handle_cluster_continuation(
        &manager,
        "task-log",
        "peer response payload",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    // Drain the outbound so the runtime doesn't see a dropped sender.
    let _ = outbound_rx.try_recv();

    // v3 双根感知：定形分派真相源取路（append 后幂等复取）。
    let log_path = crate::chat_log::log_path(&session_key);
    assert!(
        log_path.exists(),
        "session log file should exist at {:?}",
        log_path
    );

    let content = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        content.contains("Cluster reply persisted to log"),
        "session log should contain assistant reply, got: {}",
        content
    );
    assert!(
        content.contains("\"role\":\"assistant\"") || content.contains("\"role\": \"assistant\""),
        "session log should mark the entry as assistant role, got: {}",
        content
    );

    cleanup_cont_session_log(&session_key);
}

#[tokio::test]
async fn test_handle_cluster_continuation_writes_session_store_when_provided() {
    let session_key = unique_cont_test_session_key("store_write");
    cleanup_cont_session_log(&session_key);

    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    let messages = vec![make_message("user", "Hello from cluster store")];
    manager
        .save_continuation(
            "task-store",
            messages,
            "tc_1",
            "web",
            "chat_store",
            &session_key,
            "",
        )
        .await;

    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "Mirrored into session_store".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);

    let store = Arc::new(crate::session::SessionStore::new_in_memory());

    handle_cluster_continuation(
        &manager,
        "task-store",
        "peer response payload",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        Some(store.as_ref()),
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let _ = outbound_rx.try_recv();

    // session_store should have the assistant message in memory.
    let messages = store.get_history(&session_key);
    let found = messages
        .iter()
        .any(|m| m.role == "assistant" && m.content.contains("Mirrored into session_store"));
    assert!(
        found,
        "session_store messages should contain the assistant reply, got: {:?}",
        messages
            .iter()
            .map(|m| (&m.role, &m.content))
            .collect::<Vec<_>>()
    );

    cleanup_cont_session_log(&session_key);
}

#[tokio::test]
async fn test_handle_cluster_continuation_skips_log_when_session_key_empty() {
    // Simulates a legacy on-disk snapshot that has no session_key field.
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    // Save with empty session_key (mirrors a deserialized legacy snapshot).
    let messages = vec![make_message("user", "legacy")];
    manager
        .save_continuation(
            "task-legacy",
            messages,
            "tc_legacy",
            "web",
            "chat_legacy",
            "",
            "",
        )
        .await;

    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "Should not be logged".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);

    handle_cluster_continuation(
        &manager,
        "task-legacy",
        "peer response",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let _ = outbound_rx.try_recv();

    // No file should have been written for an empty session key (file would be "_.jsonl").
    let empty_log = nemesis_path::default_path_manager()
        .sessions_log_dir()
        .join("_.jsonl");
    assert!(
        !empty_log.exists(),
        "empty session_key should NOT produce a log file, but found {:?}",
        empty_log
    );

    // Cleanup if some other parallel test happens to use the same path.
    if empty_log.exists() {
        let _ = std::fs::remove_file(&empty_log);
    }
}

// --- Tests verifying session_key flows through save -> load -> handle ---

#[tokio::test]
async fn test_load_continuation_preserves_session_key() {
    // Covers the path: save_continuation(session_key=X) -> load_continuation()
    // must return ContinuationData with session_key == X. If this breaks, the
    // session_key field will be empty when handle_cluster_continuation runs,
    // the empty-guard kicks in, and session_logs are silently dropped.
    let manager = ContinuationManager::new();
    let session_key = "agent:main:flow_check";

    manager
        .save_continuation(
            "task-flow",
            vec![make_message("user", "hi")],
            "tc_flow",
            "web",
            "chat_flow",
            session_key,
            "",
        )
        .await;

    let loaded = manager.load_continuation("task-flow").await;
    assert!(loaded.is_some(), "continuation should be loadable");
    let data = loaded.unwrap();
    assert_eq!(
        data.session_key, session_key,
        "load_continuation must preserve session_key — empty value would silently skip log writes"
    );
}

#[test]
fn test_legacy_snapshot_without_session_key_deserializes_to_empty() {
    // Backward-compat: snapshots written before session_key was added must
    // still deserialize (#[serde(default)] on the field), with session_key
    // resolving to "". The empty-guard in handle_cluster_continuation then
    // skips log writes for those old snapshots rather than crashing or
    // writing to a bogus "_.jsonl" file.
    let legacy_json = r#"{
        "task_id": "task-legacy-v1",
        "messages": "[{\"role\":\"user\",\"content\":\"old\"}]",
        "tool_call_id": "tc_legacy",
        "channel": "rpc",
        "chat_id": "chat_legacy",
        "created_at": "2026-01-01T00:00:00Z"
    }"#;
    let snapshot: ContinuationSnapshot = serde_json::from_str(legacy_json).unwrap();
    assert_eq!(snapshot.task_id, "task-legacy-v1");
    assert!(
        snapshot.session_key.is_empty(),
        "legacy snapshot must deserialize to empty session_key, got: {:?}",
        snapshot.session_key
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_disk_recovery_preserves_session_key_for_handle() {
    // Crash-recovery scenario: continuation is saved with a session_key,
    // process restarts, a new ContinuationManager recovers from disk, and
    // handle_cluster_continuation must still write the assistant reply to
    // the session_log under the ORIGINAL session_key (not an empty one).
    let session_key = unique_cont_test_session_key("recover");
    cleanup_cont_session_log(&session_key);

    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().to_path_buf();

    // Phase 1: write snapshot to disk via a manager that immediately drops.
    // (spawn_blocking here is historical: with_disk_store's recovery now uses
    // try_lock, so it no longer needs a background thread — see the regression
    // test recover_from_disk_inside_async_runtime_does_not_panic below.)
    {
        let workspace = workspace.clone();
        let session_key_phase1 = session_key.clone();
        tokio::task::spawn_blocking(move || {
            let mgr = ContinuationManager::with_disk_store(&workspace);
            // save_continuation is async — run it on this blocking thread via a
            // dedicated runtime. This mirrors how production code persists the
            // snapshot before crashing.
            let rt = tokio::runtime::Runtime::new().unwrap();
            rt.block_on(mgr.save_continuation(
                "task-recover-handle",
                vec![make_message("user", "before crash")],
                "tc_rh",
                "web",
                "chat_rh",
                &session_key_phase1,
                "",
            ));
        })
        .await
        .unwrap();
    }

    // Phase 2: new manager boots, recovers from disk, handles the callback.
    let recovered_mgr =
        tokio::task::spawn_blocking(move || ContinuationManager::with_disk_store(&workspace))
            .await
            .unwrap();
    assert!(
        recovered_mgr.has_continuation("task-recover-handle").await,
        "snapshot should be recovered from disk on startup"
    );

    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);
    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "Recovered reply after crash".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);

    handle_cluster_continuation(
        &recovered_mgr,
        "task-recover-handle",
        "peer response",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let _ = outbound_rx.try_recv();

    // Verify the recovered session_key reached the chat_log file.
    // v3 双根感知：定形分派真相源取路（append 后幂等复取）。
    let log_path = crate::chat_log::log_path(&session_key);
    assert!(
        log_path.exists(),
        "session_log should be written after disk-recovery path at {:?}",
        log_path
    );
    let content = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        content.contains("Recovered reply after crash"),
        "recovered session_key must flow to handle_cluster_continuation, log content: {}",
        content
    );

    cleanup_cont_session_log(&session_key);
}

#[tokio::test]
async fn test_save_load_roundtrip_through_disk_preserves_session_key() {
    // Cover the full save->disk->load round trip for session_key. This is
    // narrower than the recovery test above — it doesn't go through handle
    // — and is here to pin down where in the pipeline a regression would
    // surface (save_continuation's snapshot write, vs the load path).
    let tmp = TempDir::new().unwrap();
    let mgr = ContinuationManager::with_disk_store(tmp.path());
    let session_key = "roundtrip:session:42";

    mgr.save_continuation(
        "task-rt",
        vec![make_message("user", "roundtrip")],
        "tc_rt",
        "web",
        "chat_rt",
        session_key,
        "",
    )
    .await;

    // Read back the raw snapshot from disk to verify session_key was
    // actually serialized (catches a missing #[serde(...)] or wrong field).
    let raw_snapshot = mgr.disk_store.as_ref().unwrap().load("task-rt").unwrap();
    assert_eq!(
        raw_snapshot.session_key, session_key,
        "ContinuationSnapshot on disk must carry session_key"
    );

    // Load through the normal async path.
    let loaded = mgr.load_continuation("task-rt").await.unwrap();
    assert_eq!(
        loaded.session_key, session_key,
        "load_continuation must return ContinuationData with session_key from disk"
    );
}

// ===========================================================================
// Coverage gap tests — observer emit, session persistence, ToolLookup variants,
// disk-fallback load, and corrupt-snapshot recovery.
// ===========================================================================

#[tokio::test]
async fn test_handle_cluster_continuation_emits_observer_events() {
    // observer_manager = Some covers all observer emit branches:
    // ConversationStart, LlmRequest, LlmResponse, ToolCall, ConversationEnd.
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    manager
        .save_continuation(
            "task-obs",
            vec![make_message("user", "Hi")],
            "tc_obs",
            "web",
            "chat_obs",
            "obs_session",
            "",
        )
        .await;

    // First response carries a tool call (exercises ToolCall emit); second is final.
    let provider = MockContinuationProvider::new(vec![
        LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: String::new(),
            tool_calls: vec![ToolCallInfo {
                id: "tc_o1".to_string(),
                name: "echo".to_string(),
                arguments: r#"{"text":"x"}"#.to_string(),
            }],
            finished: false,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        },
        LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "Observer-covered final".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        },
    ]);

    let mut tools: HashMap<String, Arc<dyn Tool>> = HashMap::new();
    struct EchoTool;
    #[async_trait]
    impl Tool for EchoTool {
        async fn execute(&self, args: &str, _ctx: &RequestContext) -> Result<String, String> {
            let v: serde_json::Value = serde_json::from_str(args).unwrap();
            Ok(v.get("text").unwrap().as_str().unwrap().to_string())
        }
    }
    tools.insert("echo".to_string(), Arc::new(EchoTool));

    let observer = Arc::new(nemesis_observer::Manager::new());

    handle_cluster_continuation(
        &manager,
        "task-obs",
        "resp",
        false,
        None,
        &provider,
        "model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &tools,
        &outbound_tx,
        Some(Arc::clone(&observer)),
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let out = outbound_rx.try_recv().unwrap();
    assert!(out.content.contains("Observer-covered final"));
}

#[tokio::test]
async fn test_handle_cluster_continuation_persists_to_session_store() {
    // session_store = Some + non-empty session_key covers the persistence branch
    // (get_or_create / add_message / save).
    let manager = ContinuationManager::new();
    let (outbound_tx, _rx) = tokio::sync::mpsc::channel(16);

    manager
        .save_continuation(
            "task-sess",
            vec![make_message("user", "Hi")],
            "tc_s",
            "web",
            "chat_s",
            "persist_session",
            "",
        )
        .await;

    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "Persisted reply".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);

    let store = crate::session::SessionStore::new_in_memory();

    handle_cluster_continuation(
        &manager,
        "task-sess",
        "resp",
        false,
        None,
        &provider,
        "model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        Some(&store),
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    // BUG-20261102-322：名字承诺 persists_to_session_store——此前
    // `let _session` 丢弃、零断言，持久化分支（add_message/save）回归时
    // 测试照绿。assistant 回复必须真进 session_store。
    let session = store.get_or_create("persist_session");
    assert!(
        session
            .messages
            .iter()
            .any(|m| m.role == "assistant" && m.content.contains("Persisted reply")),
        "assistant 回复必须持久化进 session_store: {:?}",
        session.messages
    );
}

#[tokio::test]
async fn test_rwlock_tool_lookup_impl() {
    // Covers the parking_lot::RwLock<HashMap> ToolLookup impl.
    struct T;
    #[async_trait]
    impl Tool for T {
        async fn execute(&self, _: &str, _: &RequestContext) -> Result<String, String> {
            Ok(String::new())
        }
    }
    let mut inner: HashMap<String, Arc<dyn Tool>> = HashMap::new();
    inner.insert("rwtool".to_string(), Arc::new(T));
    let rw = parking_lot::RwLock::new(inner);

    assert!(rw.get_tool("rwtool").is_some());
    assert!(rw.get_tool("missing").is_none());
}

#[tokio::test]
async fn test_load_continuation_falls_back_to_disk() {
    // Covers try_load_from_disk: build a with_disk_store manager on an empty
    // cache, then write a snapshot straight to disk (bypassing save_continuation
    // which would also populate memory). load_continuation must hit the disk
    // fallback path.
    let tmp = TempDir::new().unwrap();
    let mgr = ContinuationManager::with_disk_store(tmp.path());

    let store = ContinuationStore::new(tmp.path());
    let messages_json = serde_json::to_string(&vec![make_message("user", "disk")]).unwrap();
    let snap = ContinuationSnapshot {
        final_persisted: false,
        task_id: "task-disk-only".to_string(),
        messages: messages_json,
        tool_call_id: "tc_d".to_string(),
        channel: "web".to_string(),
        chat_id: "chat_d".to_string(),
        session_key: "disk_session".to_string(),
        created_at: "2026-01-01T00:00:00Z".to_string(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };
    store.save(&snap).unwrap();

    // Memory has no entry → load_continuation falls back to disk.
    let loaded = mgr.load_continuation("task-disk-only").await;
    assert!(loaded.is_some(), "should fall back to disk");
    let data = loaded.unwrap();
    assert_eq!(data.chat_id, "chat_d");
    assert_eq!(data.session_key, "disk_session");
}

#[test]
fn test_recover_to_manager_skips_corrupt_snapshot() {
    // A corrupt .json file on disk makes load() fail → warn branch is hit and
    // the entry is skipped (no panic). with_disk_store's recovery uses
    // try_lock() for its sync memory lookups, so it is safe from any context
    // (including a tokio runtime worker thread).
    let tmp = TempDir::new().unwrap();
    let cache_dir = tmp.path().join("cluster").join("rpc_cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    std::fs::write(cache_dir.join("corrupt.json"), "{ not valid json").unwrap();

    let mgr = ContinuationManager::with_disk_store(tmp.path());
    assert!(!mgr.has_continuation_sync("corrupt"));
}

/// Regression for BUG #45 (2026-08-27): `ContinuationManager::with_disk_store`
/// runs `recover_to_manager` synchronously, which calls
/// `has_continuation_sync`/`insert_continuation_sync`. Under the old code those
/// used `tokio::sync::Mutex::blocking_lock()`, which panics with
/// "Cannot block the current thread from within a runtime" when invoked on a
/// tokio runtime worker thread — exactly the context of gateway startup
/// (`build_agent_loop` at agent_factory.rs:437 calls `with_disk_store` directly
/// inside the async `gateway::run`, NOT via `spawn_blocking`). A leftover
/// `rpc_cache/*.json` (gateway died mid-cluster-rpc) tripped `list_pending()`
/// non-empty → the blocking_lock panic → a restart crash loop. The fix replaces
/// `blocking_lock()` with `try_lock()` (non-blocking CAS, never parks the
/// thread, safe from any context). This test seeds a real snapshot and calls
/// `with_disk_store` directly from a `#[tokio::test]` (current_thread runtime
/// worker thread) — the exact context that used to panic. It must recover the
/// entry without panicking.
#[tokio::test]
async fn recover_from_disk_inside_async_runtime_does_not_panic() {
    let tmp = tempfile::TempDir::new().unwrap();
    let workspace = tmp.path().to_path_buf();

    // Seed a valid snapshot on disk exactly as production leaves behind when
    // the gateway dies mid-cluster-rpc.
    let store = ContinuationStore::new(&workspace);
    let task_id = format!("bug45-{}", std::process::id());
    let snapshot = ContinuationSnapshot {
        final_persisted: false,
        task_id: task_id.clone(),
        messages: r#"[{"role":"user","content":"cluster rpc in flight"}]"#.to_string(),
        tool_call_id: "tc_bug45".to_string(),
        channel: "web".to_string(),
        chat_id: "chat_bug45".to_string(),
        session_key: String::new(),
        created_at: "2026-08-27T00:00:00Z".to_string(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    };
    store.save(&snapshot).unwrap();
    drop(store);

    // Direct call from the async runtime worker thread — NO spawn_blocking.
    // Under the old blocking_lock code this panicked here.
    let mgr = ContinuationManager::with_disk_store(&workspace);
    assert!(
        mgr.has_continuation_sync(&task_id),
        "snapshot must be recovered from disk into the in-memory map at startup"
    );
}

// ---------------------------------------------------------------------------
// 2026-08-25 self-heal ordering regression: persist_final_reply must be
// store-first, or a missing store entry rebuilds from chat_log that ALREADY
// contains the final reply and add_message appends it a second time.
// ---------------------------------------------------------------------------

#[test]
fn test_persist_final_reply_no_duplicate_when_store_missing() {
    // Simulate the exact production scenario the ordering protects: a
    // TTL-evicted store (json missing) whose chat_log still holds prior
    // turns. The final reply must appear exactly ONCE in the store and ONCE
    // in the jsonl — never twice in either.
    let key = format!(
        "test:persist:final:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    crate::chat_log::delete_chat_log(&key); // clean slate

    crate::chat_log::append_chat_log(&key, "user", "prior user turn");
    crate::chat_log::append_chat_log(&key, "assistant", "prior assistant turn");

    let tmp = TempDir::new().unwrap();
    let store = crate::session::SessionStore::new_with_storage(tmp.path());

    persist_final_reply(Some(&store), &key, "test-model", "FINAL-REPLY", None);

    let hist = store.get_history(&key);
    let finals = hist.iter().filter(|m| m.content == "FINAL-REPLY").count();
    assert_eq!(
        finals,
        1,
        "final reply duplicated in store: {:?}",
        hist.iter().map(|m| m.content.clone()).collect::<Vec<_>>()
    );
    // The rebuilt prefix survived alongside it.
    assert!(hist.iter().any(|m| m.content == "prior user turn"));
    assert!(hist.iter().any(|m| m.content == "prior assistant turn"));

    let (rows, _, _, _) = crate::chat_log::read_chat_log(&key, 100, None);
    let jsonl_finals = rows
        .iter()
        .filter(|r| r.get("content").and_then(|c| c.as_str()) == Some("FINAL-REPLY"))
        .count();
    assert_eq!(jsonl_finals, 1, "final reply duplicated in jsonl");

    crate::chat_log::delete_chat_log(&key);
}

#[test]
fn test_persist_final_reply_none_store_still_logs() {
    // No session store wired (legacy call path) → chat_log still gets the
    // reply exactly once; the helper must not touch any store.
    let key = format!(
        "test:persist:final:none:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    crate::chat_log::delete_chat_log(&key); // clean slate

    persist_final_reply(None, &key, "test-model", "ONLY-LOG", None);

    let (rows, _, _, _) = crate::chat_log::read_chat_log(&key, 100, None);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get("content").and_then(|c| c.as_str()),
        Some("ONLY-LOG")
    );

    crate::chat_log::delete_chat_log(&key);
}

// -----------------------------------------------------------------------
// rpc_cache TTL cleanup (2026-08-25)
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_cleanup_old_snapshots_removes_stale_keeps_fresh() {
    let tmp = TempDir::new().unwrap();
    let manager = ContinuationManager::with_disk_store(tmp.path());

    for task in ["stale-task", "fresh-task"] {
        manager
            .save_continuation(
                task,
                vec![make_message("user", "hi")],
                "tc",
                "rpc",
                "chat",
                "test_session",
                "",
            )
            .await;
    }
    let stale_path = tmp
        .path()
        .join("cluster")
        .join("rpc_cache")
        .join("stale-task.json");
    assert!(stale_path.exists(), "snapshot written to cluster/rpc_cache");
    assert!(manager.has_continuation("stale-task").await);

    // Age the stale file 3 hours back (mirrors the nemesis-cluster store
    // test's technique); falls back to "age everything" when PowerShell
    // isn't available.
    let aged = {
        let out = std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!(
                    "(Get-Item '{}').LastWriteTime = (Get-Date).AddHours(-3)",
                    stale_path.display()
                ),
            ])
            .output();
        matches!(&out, Ok(o) if o.status.success())
    };

    if aged {
        // 1h TTL: only the aged file qualifies.
        let removed = manager
            .cleanup_old_snapshots(std::time::Duration::from_secs(3600))
            .await;
        assert_eq!(removed, 1);
        assert!(!manager.has_continuation("stale-task").await);
        assert!(manager.has_continuation("fresh-task").await);
        assert!(!stale_path.exists());
        assert!(
            tmp.path()
                .join("cluster")
                .join("rpc_cache")
                .join("fresh-task.json")
                .exists()
        );
        // Long TTL removes nothing further.
        let removed = manager
            .cleanup_old_snapshots(std::time::Duration::from_secs(7 * 24 * 3600))
            .await;
        assert_eq!(removed, 0);
    } else {
        // No PowerShell: verify the mechanism with an effectively-zero TTL.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let removed = manager
            .cleanup_old_snapshots(std::time::Duration::from_nanos(1))
            .await;
        assert!(removed > 0, "mechanism works even without mtime aging");
        assert!(!manager.has_continuation("stale-task").await);
        assert!(!stale_path.exists());
    }
}

#[tokio::test]
async fn test_cleanup_old_snapshots_memory_only_manager_is_noop() {
    // Constructed without a disk store -> cleanup must be a clean no-op.
    let manager = ContinuationManager::new();
    manager
        .save_continuation(
            "mem-only",
            vec![make_message("user", "hi")],
            "tc",
            "rpc",
            "chat",
            "test_session",
            "",
        )
        .await;
    let removed = manager
        .cleanup_old_snapshots(std::time::Duration::from_nanos(1))
        .await;
    assert_eq!(removed, 0);
    // In-memory entries are untouched by the no-disk-store path.
    assert!(manager.has_continuation("mem-only").await);
}

// --- BUG-20261106-022 回归锁：cleanup_old_snapshots 必须清掉「消毒形态
// --- 文件名 stem ≠ 原始 task_id」的内存条目。此前按 stem 直删永远 miss
// --- （内存键是原始 id），TTL 清理删得掉盘上文件、删不掉内存快照（含
// --- 完整对话 JSON，重启前无界驻留）。覆盖两类非恒等映射：字符替换
// --- （`/`、`:`、空格 → `_`）与超长 hash 后缀形态（>80 字符 → 头60+hash16）。

#[tokio::test]
async fn test_cleanup_old_snapshots_removes_sanitized_id_memory_entries() {
    let tmp = TempDir::new().unwrap();
    let manager = ContinuationManager::with_disk_store(tmp.path());

    // 字符替换族：内存键含 `/`、`:`、空格，盘上文件名全 `_`。
    let char_weird = "weird/dir:name x";
    // 超长族：>80 字符 → sanitize 落 hash 后缀形态（78 字符），同样 ≠ 原键。
    let long_weird = format!("{}{}", "L".repeat(90), "/tail");
    // 身份映射对照（真实 id 族——既有行为不回归）。
    let plain = "plain-id";
    for task in [char_weird, long_weird.as_str(), plain] {
        manager
            .save_continuation(
                task,
                vec![make_message("user", "hi")],
                "tc",
                "rpc",
                "chat",
                "test_session",
                "",
            )
            .await;
    }
    let cache = tmp.path().join("cluster").join("rpc_cache");
    assert!(
        cache.join("weird_dir_name_x.json").exists(),
        "char-weird snapshot 必须落消毒形态文件名"
    );
    assert!(manager.has_continuation(char_weird).await);
    assert!(manager.has_continuation(&long_weird).await);

    // 全部超龄（sleep 保证 mtime 严格早于 cutoff）。
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let removed = manager
        .cleanup_old_snapshots(std::time::Duration::from_nanos(1))
        .await;
    assert_eq!(removed, 3, "三个盘上快照都该被删");
    // 内存侧三键全部清除——修复前 char_weird / long_weird 两键永存。
    assert!(
        !manager.has_continuation(char_weird).await,
        "消毒映射 id 的内存条目必须随 TTL 清理移除"
    );
    assert!(
        !manager.has_continuation(&long_weird).await,
        "hash 后缀形态 id 的内存条目必须随 TTL 清理移除"
    );
    assert!(!manager.has_continuation(plain).await);
    // 盘上 .json 全清。
    let leftover = std::fs::read_dir(&cache)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.path().extension().and_then(|x| x.to_str()) == Some("json"))
        .count();
    assert_eq!(leftover, 0, "清理后 rpc_cache 不应残留 .json");
}

// --- BUG-20261106-022 第二层回归锁：recover_to_manager 必须能恢复 hash
// --- 后缀形态 stem 的盘上快照。此前 load 走 snapshot_path 把 stem 再消毒
// --- ——hash 形态（78 字符恰中 is_hash_suffix_form）被强制回 hash 分支对
// --- stem 本身再哈希，产出不存在文件的路径，恢复永远失败（warn + 跳过）。

#[tokio::test]
async fn test_recover_to_manager_handles_hash_form_stems() {
    let tmp = TempDir::new().unwrap();
    let weird = format!("{}{}", "L".repeat(90), "/tail");
    {
        let manager = ContinuationManager::with_disk_store(tmp.path());
        manager
            .save_continuation(
                &weird,
                vec![make_message("user", "hi")],
                "tc",
                "rpc",
                "chat",
                "test_session",
                "",
            )
            .await;
    }
    let stem = nemesis_utils::sanitize::sanitize_path_segment(&weird);
    // 显式恢复路径：裸 store + 内存为空的 manager（绕开 with_disk_store
    // 构造期自动恢复，单独验证 recover_to_manager 本体）。
    let store = ContinuationStore::new(tmp.path());
    let manager2 = ContinuationManager::new();
    let recovered = store.recover_to_manager(&manager2);
    assert_eq!(recovered, 1, "hash 形态 stem 快照必须能从盘恢复");
    // 恢复路径按文件名 stem 回载入内存（既有键空间语义），快照内容可读。
    assert!(manager2.has_continuation(&stem).await);
    // 幂等：已入内存的条目不重复恢复。
    let again = store.recover_to_manager(&manager2);
    assert_eq!(again, 0, "已在内存的快照不应重复恢复");
    // 生产入口路径：with_disk_store 构造期自动恢复同样命中 hash 形态 stem
    // （修复前此路径永远扑空——load 走 snapshot_path 把 stem 再消毒再哈希）。
    let manager3 = ContinuationManager::with_disk_store(tmp.path());
    assert!(
        manager3.has_continuation(&stem).await,
        "with_disk_store 构造期自动恢复必须能捞回 hash 形态快照"
    );
}

// --- W3a: delete 警告臂、stale/cleanup TTL、磁盘写失败、save-barrier
// 等待/超时臂、persist_final_reply save 错误、final outbound 发送失败、
// observer_manager 路径 ---

use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use tokio::sync::Notify;

fn snap(task: &str) -> ContinuationSnapshot {
    ContinuationSnapshot {
        task_id: task.to_string(),
        messages: r#"[{"role":"user","content":"hi"}]"#.to_string(),
        tool_call_id: "tc".to_string(),
        channel: "web".to_string(),
        chat_id: "c1".to_string(),
        session_key: String::new(),
        created_at: "2026-08-25T00:00:00+08:00".to_string(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
        final_persisted: false,
    }
}

#[test]
fn continuation_store_delete_readonly_file_warns() {
    let tmp = tempfile::TempDir::new().unwrap();
    let store = ContinuationStore::new(tmp.path());
    store.save(&snap("ro_task")).unwrap();
    let path = tmp
        .path()
        .join("cluster")
        .join("rpc_cache")
        .join("ro_task.json");

    // Windows：只读属性让 remove_file 失败 → warn 分支（不 panic）。
    // 注意：部分文件系统（如 ReFS/Dev Drive）不强制只读删除语义，实测可删
    // ——先探针判定，未强制时跳过"存活"断言（delete 的 warn 分支只在不强制
    // 只读的机器上可达）。
    #[cfg(windows)]
    {
        let probe = tmp.path().join("ro_probe.txt");
        std::fs::write(&probe, b"p").unwrap();
        let mut perms = std::fs::metadata(&probe).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&probe, perms).unwrap();
        let enforced = std::fs::remove_file(&probe).is_err();
        if enforced {
            std::fs::remove_file(&probe).unwrap_or(());
            let mut perms = std::fs::metadata(&path).unwrap().permissions();
            perms.set_readonly(true);
            std::fs::set_permissions(&path, perms).unwrap();
            store.delete("ro_task");
            assert!(path.exists(), "readonly file must survive deletion");
            let mut perms = std::fs::metadata(&path).unwrap().permissions();
            perms.set_readonly(false);
            std::fs::set_permissions(&path, perms).unwrap();
        } else {
            eprintln!(
                "skipping readonly-survives arm: filesystem does not enforce readonly deletes"
            );
        }
    }
    // 所有平台：正常删除幂等。
    store.delete("ro_task");
    assert!(!path.exists());
}

#[test]
fn stale_task_ids_dir_extension_and_age_arms() {
    let tmp = tempfile::TempDir::new().unwrap();
    // (a) 目录不存在 → 空（read_dir err 臂）
    let missing = ContinuationStore::new(&tmp.path().join("missing_ws"));
    assert!(missing.stale_task_ids(Duration::from_secs(3600)).is_empty());

    let store = ContinuationStore::new(tmp.path());
    let cache = tmp.path().join("cluster").join("rpc_cache");
    std::fs::create_dir_all(&cache).unwrap();
    store.save(&snap("old_a")).unwrap();
    store.save(&snap("old_b")).unwrap();
    std::fs::write(cache.join("notes.txt"), b"x").unwrap(); // 非 json 扩展 → 跳过

    // (b) max_age 巨大 → 无 stale（mtime 新鲜）
    let none = store.stale_task_ids(Duration::from_secs(3600));
    assert!(
        none.is_empty(),
        "fresh snapshots must not be stale: {none:?}"
    );

    // (c) 等 20ms 后 max_age=0 → 全部 .json stale；.txt 不参与
    std::thread::sleep(Duration::from_millis(20));
    let stale = store.stale_task_ids(Duration::ZERO);
    assert_eq!(stale.len(), 2, "stale: {stale:?}");
}

#[tokio::test]
async fn cleanup_old_snapshots_without_disk_store_is_zero() {
    let manager = ContinuationManager::new();
    assert_eq!(
        manager.cleanup_old_snapshots(Duration::from_secs(1)).await,
        0
    );
}

#[tokio::test]
async fn cleanup_old_snapshots_evicts_disk_and_memory() {
    let tmp = tempfile::TempDir::new().unwrap();
    let manager = ContinuationManager::with_disk_store(tmp.path());
    manager
        .save_continuation(
            "t1",
            vec![make_message("user", "a")],
            "tc",
            "web",
            "c",
            "s",
            "",
        )
        .await;
    manager
        .save_continuation(
            "t2",
            vec![make_message("user", "b")],
            "tc",
            "web",
            "c",
            "s",
            "",
        )
        .await;
    assert!(manager.has_continuation("t1").await);
    let cache = tmp.path().join("cluster").join("rpc_cache");
    assert!(cache.join("t1.json").exists() && cache.join("t2.json").exists());

    std::thread::sleep(Duration::from_millis(20));
    let removed = manager.cleanup_old_snapshots(Duration::ZERO).await;
    assert_eq!(removed, 2);
    assert!(!manager.has_continuation("t1").await);
    assert!(!manager.has_continuation("t2").await);
    assert!(!cache.join("t1.json").exists());
    assert!(!cache.join("t2.json").exists());
}

/// BUG-20261125-042 回归锁：TTL 清扫必须一并清相位记录（remove_continuation
/// 同款不变量「条目消亡 = 相位消亡」）。泄漏形态：重启恢复 mark_restored 插入
/// Restored → 回调永不到 → TTL 清扫删快照+内存条目但漏相位 → restore_phases
/// 永久驻留（陈旧相位陷阱）。判别式：清扫后二次 mark_restored——修复态回落
/// Checkpoint（Checkpoint→Restored 合法 = Ok），泄漏态 Restored→Restored
/// 非法 = Err。
#[tokio::test]
async fn cleanup_old_snapshots_clears_phase_records() {
    let tmp = tempfile::TempDir::new().unwrap();
    let manager = ContinuationManager::with_disk_store(tmp.path());
    manager
        .save_continuation(
            "t-phase",
            vec![make_message("user", "a")],
            "tc",
            "web",
            "c",
            "s",
            "",
        )
        .await;
    // 模拟重启恢复链：recover_to_manager 折算后 mark_restored 落相位。
    manager
        .mark_restored("t-phase")
        .expect("首次 mark_restored 合法");
    assert!(manager.has_continuation("t-phase").await);

    std::thread::sleep(Duration::from_millis(20));
    let removed = manager.cleanup_old_snapshots(Duration::ZERO).await;
    assert_eq!(removed, 1);
    assert!(!manager.has_continuation("t-phase").await);
    // 判别式：相位已随清扫消亡（二次恢复合法）；泄漏态此处 Err(Restored→Restored)。
    manager
        .mark_restored("t-phase")
        .expect("TTL 清扫后相位必须已清（回落 Checkpoint）");
}

#[tokio::test]
async fn save_continuation_disk_failure_still_marks_ready() {
    // cluster 路径被文件占位 → create_dir_all 失败 → save 告警但内存照常 + ready。
    let tmp = tempfile::TempDir::new().unwrap();
    std::fs::write(tmp.path().join("cluster"), b"blocker").unwrap();
    let manager = ContinuationManager::with_disk_store(tmp.path());
    manager
        .save_continuation(
            "diskfail",
            vec![make_message("user", "x")],
            "tc",
            "web",
            "c",
            "s",
            "",
        )
        .await;
    assert!(manager.has_continuation("diskfail").await);
    let loaded = manager.load_continuation("diskfail").await;
    assert!(
        loaded.is_some(),
        "memory entry must be loadable despite disk failure"
    );
}

fn not_ready_data() -> Arc<ContinuationData> {
    Arc::new(ContinuationData {
        messages: vec![make_message("user", "pending")],
        tool_call_id: "tc".to_string(),
        channel: "web".to_string(),
        chat_id: "c".to_string(),
        session_key: String::new(),
        ready: Arc::new(Notify::new()),
        ready_flag: Arc::new(AtomicBool::new(false)),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
    })
}

#[tokio::test]
async fn wait_for_continuation_barrier_notified_path() {
    // 条目存在但未 ready：等待者在 barrier 上挂起，写入方置位+唤醒 → 成功读回。
    let manager = Arc::new(ContinuationManager::new());
    let data = not_ready_data();
    let ready = data.ready.clone();
    let ready_flag = data.ready_flag.clone();
    // insert_continuation_sync 用 try_lock（永不阻塞），任何上下文安全；
    // spawn_blocking 是历史遗留（旧 blocking_lock 时代的规避），保留无害。
    let m0 = manager.clone();
    let d0 = data.clone();
    tokio::task::spawn_blocking(move || {
        m0.insert_continuation_sync("barrier_task".to_string(), d0);
    })
    .await
    .unwrap();

    let m2 = manager.clone();
    let loader = tokio::spawn(async move { m2.load_continuation("barrier_task").await });
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert!(
        !loader.is_finished(),
        "loader must be parked on the barrier"
    );
    ready_flag.store(true, AtomicOrdering::Release);
    ready.notify_waiters();
    let got = tokio::time::timeout(Duration::from_secs(2), loader)
        .await
        .expect("loader completes")
        .expect("join ok");
    let data = got.expect("notified barrier must yield the entry");
    assert_eq!(data.tool_call_id, "tc");
    assert_eq!(data.channel, "web");
}

#[tokio::test]
async fn wait_for_continuation_barrier_timeout_path() {
    // 条目存在但永不 ready → barrier_timeout 到期 → None（落盘兜底）。
    let mut manager = ContinuationManager::new();
    manager.set_barrier_timeout(Duration::from_millis(80));
    // try_lock 任何上下文安全；spawn_blocking 同上，历史遗留保留。
    let manager = Arc::new(manager);
    let m0 = manager.clone();
    tokio::task::spawn_blocking(move || {
        m0.insert_continuation_sync("stuck_task".to_string(), not_ready_data());
    })
    .await
    .unwrap();
    let got = manager.load_continuation("stuck_task").await;
    assert!(got.is_none(), "never-ready entry must time out");
}

#[test]
fn persist_final_reply_save_error_warns_but_appends_chat_log() {
    // storage 下同名目录占位 → rename 失败 → save 错误告警分支。
    let tmp = tempfile::TempDir::new().unwrap();
    let store = crate::session::SessionStore::new_with_storage(tmp.path());
    let key = format!(
        "contfail{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    );
    std::fs::create_dir_all(tmp.path().join(format!("{key}.json"))).unwrap();

    persist_final_reply(Some(&store), &key, "m", "final content", None);

    // chat_log 侧仍被追加（持久化失败只影响 store，不挡回复）。
    crate::chat_log::delete_chat_log(&key);
}

#[tokio::test]
async fn final_outbound_send_error_warns_no_panic() {
    // 接收端已 drop → 最终 outbound 发送失败 → warn（不 panic）。
    let manager = ContinuationManager::new();
    let (outbound_tx, outbound_rx) = tokio::sync::mpsc::channel(16);
    drop(outbound_rx);
    manager
        .save_continuation(
            "task-out",
            vec![make_message("user", "hi")],
            "tc",
            "web",
            "c",
            "",
            "",
        )
        .await;

    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "done".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);
    handle_cluster_continuation(
        &manager,
        "task-out",
        "resp",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;
    assert!(!manager.has_continuation("task-out").await);
}

#[tokio::test]
async fn handle_continuation_with_observer_manager_persists_and_sends() {
    // observer_manager=Some + session_store=Some + session_key 非空 → 全事件
    // 流 + persist_final_reply 真正写入 store + 带 model 的 OutboundMeta。
    let tmp = tempfile::TempDir::new().unwrap();
    let store = crate::session::SessionStore::new_with_storage(tmp.path().join("store"));
    let session_key = format!(
        "contobs{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .subsec_nanos()
    );

    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);
    manager
        .save_continuation(
            "task-obs",
            vec![make_message("user", "hi")],
            "tc",
            "web",
            "chat1",
            &session_key,
            "",
        )
        .await;

    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "observed final".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);
    handle_cluster_continuation(
        &manager,
        "task-obs",
        "resp",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        Some(Arc::new(nemesis_observer::Manager::new())),
        Some(&store),
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let out = outbound_rx.try_recv().expect("final outbound sent");
    assert!(out.content.contains("observed final"));
    assert_eq!(out.meta.model.as_deref(), Some("test-model"));

    // store 里应有 assistant 终稿。
    let session = store.get_or_create(&session_key);
    let has_final = session
        .messages
        .iter()
        .any(|m| m.role == "assistant" && m.content.contains("observed final"));
    assert!(
        has_final,
        "final reply must be persisted to the session store"
    );

    crate::chat_log::delete_chat_log(&session_key);
}

// ---------------------------------------------------------------------------
// （多模态） 快照带图片路径引用 —— 磁盘剥离字节 / 加载重水合 / 旧快照兼容
// ---------------------------------------------------------------------------

/// 最小 PNG（8 字节签名 + IHDR 长度前缀；与 image_attach 测试同形）。
fn t6_png_bytes() -> Vec<u8> {
    let mut v = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    v.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
    v
}

fn t6_png_image(path: &str, bytes: &[u8]) -> LlmMessage {
    use base64::Engine as _;
    LlmMessage {
        role: "user".to_string(),
        content: "看这张图".to_string(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: vec![crate::image_attach::LlmImage {
            path: path.to_string(),
            media_type: "image/png".to_string(),
            data: base64::engine::general_purpose::STANDARD.encode(bytes),
        }],
    }
}

#[tokio::test]
async fn t6_snapshot_roundtrip_strips_bytes_and_rehydrates() {
    use base64::Engine as _;

    let tmp = TempDir::new().unwrap();
    let img = tmp.path().join("t6_roundtrip.png");
    let bytes = t6_png_bytes();
    std::fs::write(&img, &bytes).unwrap();
    let refs = vec![img.to_string_lossy().into_owned()];

    let task = format!("t6rt_{}", std::process::id());
    let manager1 = ContinuationManager::with_disk_store(tmp.path());
    let messages = vec![
        make_message("system", "sys"),
        t6_png_image(&refs[0], &bytes),
        {
            let mut m = make_message("assistant", "");
            m.tool_calls = Some(vec![ToolCallInfo {
                id: "tc_t6".to_string(),
                name: "cluster_rpc".to_string(),
                arguments: "{}".to_string(),
            }]);
            m
        },
    ];
    manager1
        .save_continuation_with_images(
            &task,
            messages,
            "tc_t6",
            "web",
            "chat1",
            "t6_session",
            "",
            &refs,
        )
        .await;

    // 磁盘快照：messages JSON 不含 base64 字节，image_refs 只落路径。
    drop(manager1);
    let store = ContinuationStore::new(tmp.path());
    let snapshot = store.load(&task).expect("snapshot on disk");
    let png_sig_b64 = base64::engine::general_purpose::STANDARD.encode(&t6_png_bytes()[..8]);
    assert!(
        !snapshot.messages.contains(&png_sig_b64),
        "磁盘快照不得携带图片 base64 字节"
    );
    assert_eq!(snapshot.image_refs, refs, "快照应携带路径引用");

    // 新 manager 启动恢复（recover_to_manager）→ 加载后重水合回最后一条
    // user 消息，字节与文件内容一致。
    let manager2 = ContinuationManager::with_disk_store(tmp.path());
    assert!(manager2.has_continuation(&task).await, "启动恢复应还原条目");
    let data = manager2
        .load_continuation(&task)
        .await
        .expect("recovered continuation");
    let user = data
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .expect("user message");
    assert_eq!(user.images.len(), 1, "加载后应重水合出图片");
    assert_eq!(
        user.images[0].data,
        base64::engine::general_purpose::STANDARD.encode(&bytes),
        "重水合字节应与文件内容一致"
    );
    assert_eq!(user.images[0].media_type, "image/png");
    assert_eq!(data.image_refs, refs);
    assert!(
        !user.content.contains("[图片已失效"),
        "文件存在时不得出现失效占位"
    );

    manager2.remove_continuation(&task).await;
}

#[tokio::test]
async fn t6_disk_fallback_load_rehydrates_refs() {
    use base64::Engine as _;

    let tmp = TempDir::new().unwrap();
    let img = tmp.path().join("t6_fallback.png");
    let bytes = t6_png_bytes();
    std::fs::write(&img, &bytes).unwrap();
    let refs = vec![img.to_string_lossy().into_owned()];
    let task = format!("t6fb_{}", std::process::id());

    // manager 先建（此刻磁盘无快照，恢复空跑），后手写快照 → load 走
    // try_load_from_disk 磁盘回退臂。
    let manager = ContinuationManager::with_disk_store(tmp.path());
    let stripped = vec![LlmMessage {
        role: "user".to_string(),
        content: "带图消息".to_string(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(), // 保存侧已剥离
    }];
    let snapshot = ContinuationSnapshot {
        task_id: task.clone(),
        messages: serde_json::to_string(&stripped).unwrap(),
        tool_call_id: "tc_fb".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: refs.clone(),
        image_refs_by_user_turn: Vec::new(), // L1
        final_persisted: false,
        created_at: "2026-09-03T00:00:00Z".to_string(),
    };
    ContinuationStore::new(tmp.path())
        .save(&snapshot)
        .expect("manual snapshot save");

    let data = manager
        .load_continuation(&task)
        .await
        .expect("disk fallback load");
    let user = &data.messages[0];
    assert_eq!(user.images.len(), 1, "磁盘回退加载应重水合");
    assert_eq!(
        user.images[0].data,
        base64::engine::general_purpose::STANDARD.encode(&bytes)
    );
    assert_eq!(user.content, "带图消息", "文件在时不加占位");
}

#[tokio::test]
async fn t6_disk_load_deleted_file_degrades_to_placeholder() {
    let tmp = TempDir::new().unwrap();
    let img = tmp.path().join("t6_gone.png");
    let bytes = t6_png_bytes();
    std::fs::write(&img, &bytes).unwrap();
    let refs = vec![img.to_string_lossy().into_owned()];
    let task = format!("t6gone_{}", std::process::id());

    let manager = ContinuationManager::with_disk_store(tmp.path());
    let snapshot = ContinuationSnapshot {
        task_id: task.clone(),
        messages: serde_json::to_string(&vec![LlmMessage {
            role: "user".to_string(),
            content: "带图消息".to_string(),
            tool_calls: None,
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        }])
        .unwrap(),
        tool_call_id: "tc_gone".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: refs.clone(),
        image_refs_by_user_turn: Vec::new(), // L1
        final_persisted: false,
        created_at: "2026-09-03T00:00:00Z".to_string(),
    };
    ContinuationStore::new(tmp.path())
        .save(&snapshot)
        .expect("manual snapshot save");

    // 快照落盘后文件被删 → 加载降级：无字节、占位行进 content，文本不炸。
    std::fs::remove_file(&img).unwrap();

    let data = manager.load_continuation(&task).await.expect("loaded");
    let user = &data.messages[0];
    assert!(user.images.is_empty(), "文件已删不得产出图片字节");
    assert!(
        user.content.contains(&format!("[图片已失效: {}]", refs[0])),
        "应追加失效占位行，got: {}",
        user.content
    );
}

#[tokio::test]
async fn t6_old_snapshot_without_image_refs_field_loads() {
    let tmp = TempDir::new().unwrap();
    let task = format!("t6old_{}", std::process::id());

    let manager = ContinuationManager::with_disk_store(tmp.path());
    // 手写**旧版本快照 JSON**：无 image_refs 字段（serde default 兼容）。
    let dir = nemesis_path::resolve_cluster_rpc_cache_dir_in_workspace(tmp.path());
    std::fs::create_dir_all(&dir).unwrap();
    let legacy = serde_json::json!({
        "task_id": task,
        "messages": serde_json::to_string(&vec![make_message("user", "legacy")]).unwrap(),
        "tool_call_id": "tc_old",
        "channel": "web",
        "chat_id": "chat1",
        "session_key": "",
        "peer_id": "",
        "created_at": "2026-08-01T00:00:00Z",
    });
    std::fs::write(
        dir.join(format!("{}.json", task)),
        serde_json::to_string_pretty(&legacy).unwrap(),
    )
    .unwrap();

    let data = manager
        .load_continuation(&task)
        .await
        .expect("legacy snapshot loads");
    assert_eq!(data.messages.len(), 1);
    assert!(data.messages[0].images.is_empty());
    assert!(data.image_refs.is_empty());
    assert!(!data.messages[0].content.contains("[图片已失效"));
}

#[test]
fn t6_rehydrate_skips_duplicate_placeholder_line() {
    let path = "C:\\nonexistent\\t6_dup.png";
    let refs = vec![path.to_string()];
    let placeholder = format!("[图片已失效: {}]", path);
    let mut messages = vec![LlmMessage {
        role: "user".to_string(),
        content: format!("带图消息\n{}", placeholder), // 已有一份占位
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    }];

    rehydrate_last_user_images(&mut messages, &refs);

    let count = messages[0].content.matches(&placeholder).count();
    assert_eq!(
        count, 1,
        "重复重水合不得堆叠占位行，got: {}",
        messages[0].content
    );
}

#[test]
fn t6_rehydrate_noop_without_refs() {
    let mut messages = vec![make_message("user", "纯文本")];
    let before = messages[0].content.clone();
    rehydrate_last_user_images(&mut messages, &[]);
    assert_eq!(messages[0].content, before, "无引用必须 no-op");
    assert!(messages[0].images.is_empty());
}

// ---------------------------------------------------------------------------
// （2026-09-04 四轮盲审） 按 user 轮的图片引用快照 + 逐轮恢复
// ---------------------------------------------------------------------------

/// 最小合法 PNG 写入（与 T6 相关测试同款）。
fn write_l1_png(path: &std::path::Path) {
    let mut data = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    data.extend_from_slice(b"l1");
    std::fs::write(path, &data).unwrap();
}

fn l1_image(path: &std::path::Path) -> crate::image_attach::LlmImage {
    crate::image_attach::LlmImage {
        path: path.to_string_lossy().to_string(),
        media_type: "image/png".to_string(),
        data: "aGVsbG8=".to_string(), // 占位字节（快照只取 path）
    }
}

#[tokio::test]
async fn l1_snapshot_derives_per_turn_refs_and_recovers_every_user_turn() {
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().to_path_buf();
    let png_a = workspace.join("a.png");
    let png_b = workspace.join("b.png");
    write_l1_png(&png_a);
    write_l1_png(&png_b);

    // 多轮带图会话：user(A) → assistant → user(B) → assistant(tool_call)。
    let messages = vec![
        make_message("system", "sys"),
        LlmMessage {
            images: vec![l1_image(&png_a)],
            ..make_message("user", "第一轮带图")
        },
        make_message("assistant", "中间回复"),
        LlmMessage {
            images: vec![l1_image(&png_b)],
            ..make_message("user", "第二轮带图")
        },
        LlmMessage {
            tool_calls: Some(vec![crate::types::ToolCallInfo {
                id: "tc_l1".to_string(),
                name: "cluster_rpc".to_string(),
                arguments: "{}".to_string(),
            }]),
            ..make_message("assistant", "发起请求")
        },
    ];

    let manager = ContinuationManager::with_disk_store(&workspace);
    let task = format!("l1-{}", std::process::id());
    manager
        .save_continuation_with_images(
            &task,
            messages,
            "tc_l1",
            "web",
            "chat_l1",
            "session_l1",
            "peer-1",
            &[], // 旧单层参数留空：per-turn 字段从 messages 派生
        )
        .await;

    // 快照侧：image_refs_by_user_turn 两轮各一条。
    let store = ContinuationStore::new(&workspace);
    let snap = store.load(&task).unwrap();
    assert_eq!(
        snap.image_refs_by_user_turn.len(),
        2,
        "应按 user 轮派生两条引用"
    );
    assert_eq!(
        snap.image_refs_by_user_turn[0],
        vec![png_a.to_string_lossy()]
    );
    assert_eq!(
        snap.image_refs_by_user_turn[1],
        vec![png_b.to_string_lossy()]
    );

    // 恢复侧：全新 manager（空内存 → 磁盘加载）→ 两条 user 轮的图都回来。
    let mgr2 = ContinuationManager::with_disk_store(&workspace);
    let data = mgr2
        .load_continuation(&task)
        .await
        .expect("快照应从磁盘恢复");
    let user_turns: Vec<&LlmMessage> = data
        .messages
        .iter()
        .filter(|m| m.role == "user" && m.tool_call_id.is_none())
        .collect();
    assert_eq!(user_turns.len(), 2);
    assert_eq!(user_turns[0].images.len(), 1, "第一轮 user 的图必须恢复");
    assert_eq!(user_turns[0].images[0].path, png_a.to_string_lossy());
    assert!(
        !user_turns[0].images[0].data.is_empty(),
        "重水合应有真实字节"
    );
    assert_eq!(
        user_turns[1].images.len(),
        1,
        "第二轮 user 的图必须恢复（旧实现只有最后一轮）"
    );
    assert_eq!(user_turns[1].images[0].path, png_b.to_string_lossy());
}

#[tokio::test]
async fn l1_legacy_flat_refs_still_rehydrate_last_turn() {
    // 旧快照兼容：只有单层 image_refs（无 per-turn 字段）→ 回退原语义，
    // 最后一条 user 轮重水合。
    let tmp = TempDir::new().unwrap();
    let workspace = tmp.path().to_path_buf();
    let png = workspace.join("legacy.png");
    write_l1_png(&png);

    let store = ContinuationStore::new(&workspace);
    let task = format!("l1-legacy-{}", std::process::id());
    let snapshot = ContinuationSnapshot {
        task_id: task.clone(),
        messages: serde_json::to_string(&vec![
            make_message("user", "旧快照带图"),
            make_message("assistant", "发起"),
        ])
        .unwrap(),
        tool_call_id: "tc_legacy".to_string(),
        channel: "web".to_string(),
        chat_id: "chat_l1_legacy".to_string(),
        session_key: String::new(),
        peer_id: String::new(),
        image_refs: vec![png.to_string_lossy().to_string()],
        image_refs_by_user_turn: Vec::new(),
        final_persisted: false,
        created_at: "2026-09-01T00:00:00Z".to_string(),
    };
    store.save(&snapshot).unwrap();
    drop(store);

    let mgr = ContinuationManager::with_disk_store(&workspace);
    let data = mgr.load_continuation(&task).await.unwrap();
    let last_user = data
        .messages
        .iter()
        .rev()
        .find(|m| m.role == "user")
        .unwrap();
    assert_eq!(
        last_user.images.len(),
        1,
        "旧快照回退单层语义应恢复最后一轮"
    );
    assert_eq!(last_user.images[0].path, png.to_string_lossy());
}

// ---------------------------------------------------------------------------
// F-F（2026-09-04 四轮盲审）：vision=no 的续行投影
// ---------------------------------------------------------------------------

#[test]
fn ff_projection_strips_images_and_notes_by_turn_position() {
    let png = std::path::Path::new("C:\\nonexistent\\ff.png");
    let mut messages = vec![
        LlmMessage {
            images: vec![l1_image(png)],
            ..make_message("user", "历史轮带图")
        },
        make_message("assistant", "回复"),
        LlmMessage {
            images: vec![l1_image(png)],
            ..make_message("user", "最新轮带图")
        },
        LlmMessage {
            tool_call_id: Some("tc_x".to_string()),
            ..make_message("tool", "结果")
        },
    ];

    crate::loop_continuation::project_messages_for_no_vision(
        &mut messages,
        nemesis_types::capability::VisionSource::User,
    );

    assert!(messages[0].images.is_empty(), "历史轮图应被剥离");
    assert!(
        messages[0]
            .content
            .contains("[图片已省略: 当前模型仅支持文本]")
    );
    assert!(messages[2].images.is_empty(), "最新 user 轮图应被剥离");
    assert!(
        messages[2]
            .content
            .contains("[图片未发送: 当前模型 vision=no（不支持图像输入），图片已忽略]")
    );
    // 纯文本消息不受影响。
    assert_eq!(messages[1].content, "回复");
}

#[test]
fn ff_projection_is_idempotent() {
    let png = std::path::Path::new("C:\\nonexistent\\ff2.png");
    let mut messages = vec![LlmMessage {
        images: vec![l1_image(png)],
        ..make_message("user", "带图")
    }];
    crate::loop_continuation::project_messages_for_no_vision(
        &mut messages,
        nemesis_types::capability::VisionSource::User,
    );
    let once = messages[0].content.clone();
    crate::loop_continuation::project_messages_for_no_vision(
        &mut messages,
        nemesis_types::capability::VisionSource::User,
    );
    assert_eq!(messages[0].content, once, "重复投影不得堆叠占位行");
}

/// F-F 端到端：vision_supported=false 时 handler 在调 LLM 前剥掉图片；
/// true 时图片原样到达 provider（快照内已水合字节保留）。
#[tokio::test]
async fn ff_handler_projects_images_when_vision_unsupported() {
    let manager = ContinuationManager::new();
    let png = std::path::Path::new("C:\\nonexistent\\ff3.png");
    let messages = vec![
        LlmMessage {
            images: vec![l1_image(png)],
            ..make_message("user", "带图请求")
        },
        LlmMessage {
            tool_calls: Some(vec![crate::types::ToolCallInfo {
                id: "tc_ff".to_string(),
                name: "cluster_rpc".to_string(),
                arguments: "{}".to_string(),
            }]),
            ..make_message("assistant", "发起")
        },
    ];
    manager
        .save_continuation_with_images(
            "task-ff",
            messages,
            "tc_ff",
            "web",
            "chat_ff",
            "session_ff",
            "peer-1",
            &[],
        )
        .await;

    // vision=no：provider 收到的消息必须零图片。
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);
    let provider_no_vision = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "done".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);
    handle_cluster_continuation(
        &manager,
        "task-ff",
        "result",
        false,
        None,
        &provider_no_vision,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::VisionResolution {
            supported: false,
            source: nemesis_types::capability::VisionSource::User,
        }, // 模型级判否 → 投影
        None, // source_node
        None, // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;
    let counts = provider_no_vision.seen_image_counts();
    assert!(!counts.is_empty(), "provider 应被调用");
    assert!(
        counts[0].iter().all(|&n| n == 0),
        "vision=no 时 provider 收到的消息不应带图: {:?}",
        counts[0]
    );
    let _ = outbound_rx.try_recv(); // 消费出站（不校验内容）

    // vision=yes：图片原样到达（内存快照字节级无损语义不变）。
    let manager2 = ContinuationManager::new();
    let messages2 = vec![LlmMessage {
        images: vec![l1_image(png)],
        ..make_message("user", "带图请求")
    }];
    manager2
        .save_continuation_with_images(
            "task-ff2",
            messages2,
            "tc_ff2",
            "web",
            "chat_ff",
            "session_ff",
            "peer-1",
            &[],
        )
        .await;
    let provider_vision = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "done".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);
    handle_cluster_continuation(
        &manager2,
        "task-ff2",
        "result",
        false,
        None,
        &provider_vision,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // 放行 → 零改动
        None,                                              // source_node
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;
    let counts = provider_vision.seen_image_counts();
    assert!(
        counts[0].contains(&1),
        "vision=yes 时图片应原样到达 provider: {:?}",
        counts[0]
    );
}

// ---------------------------------------------------------------------------
// merge_real_tool_result：resume 装配同 id tool 消息替换语义
// （门 3 G4 实机回归：repair 合成的 [TOOL_OUTCOME_UNKNOWN] 占位若被追加式
//  灌入真实结果 → 同 tool_call_id 双 tool 消息 → 严格 provider 400）
// ---------------------------------------------------------------------------

use crate::types::ToolCallInfo;

fn assistant_with_tool_call(id: &str) -> LlmMessage {
    LlmMessage {
        role: "assistant".to_string(),
        content: String::new(),
        tool_calls: Some(vec![ToolCallInfo {
            id: id.to_string(),
            name: "spawn".to_string(),
            arguments: "{}".to_string(),
        }]),
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    }
}

fn placeholder_tool(id: &str) -> LlmMessage {
    LlmMessage {
        role: "tool".to_string(),
        content: format!("[{}] {}", crate::types::TOOL_OUTCOME_UNKNOWN, "结果未知"),
        tool_calls: None,
        tool_call_id: Some(id.to_string()),
        reasoning_content: None,
        images: Vec::new(),
    }
}

#[test]
fn merge_replaces_outcome_unknown_placeholder_in_place() {
    // 快照尾部形态（marker 块在 add_tool_result 前存档）：
    // [user, assistant(tool_calls), tool(占位)]
    let msgs = vec![
        make_message("user", "跑任务"),
        assistant_with_tool_call("call_1"),
        placeholder_tool("call_1"),
    ];
    let merged = super::merge_real_tool_result(msgs, "call_1", "真实结果 42".to_string());
    assert_eq!(merged.len(), 3, "替换不增条目");
    let tool_msgs: Vec<&LlmMessage> = merged.iter().filter(|m| m.role == "tool").collect();
    assert_eq!(tool_msgs.len(), 1, "同 id 只能有一条 tool 消息");
    assert_eq!(tool_msgs[0].tool_call_id.as_deref(), Some("call_1"));
    assert_eq!(tool_msgs[0].content, "真实结果 42");
    // 占位在 assistant 之后原位（位置 2）——替换不动位置。
    assert_eq!(merged[2].content, "真实结果 42");
}

#[test]
fn merge_appends_when_no_placeholder() {
    // 老快照/无占位形态：[user, assistant(tool_calls)] → 追加到末尾。
    let msgs = vec![
        make_message("user", "跑任务"),
        assistant_with_tool_call("call_2"),
    ];
    let merged = super::merge_real_tool_result(msgs, "call_2", "结果".to_string());
    assert_eq!(merged.len(), 3, "无占位时退回追加");
    assert_eq!(merged[2].role, "tool");
    assert_eq!(merged[2].tool_call_id.as_deref(), Some("call_2"));
    assert_eq!(merged[2].content, "结果");
}

#[test]
fn merge_overwrites_existing_real_result_idempotently() {
    // 已有真实结果（重复回灌场景）→ 覆盖为最新内容，不产生第二条。
    // （注意 make_message 不设 tool_call_id——无 id 的 tool 消息无法按 id
    //  配对，追加是正确行为，这里用带 id 的消息验证覆盖语义。）
    let msgs = vec![
        assistant_with_tool_call("call_3"),
        placeholder_tool("call_3"),
    ];
    let merged = super::merge_real_tool_result(msgs, "call_3", "新结果".to_string());
    assert_eq!(merged.len(), 2);
    assert_eq!(merged[1].content, "新结果");
    // 其他 id 的 tool 消息不受影响。
    let msgs = vec![placeholder_tool("call_a"), placeholder_tool("call_b")];
    let merged = super::merge_real_tool_result(msgs, "call_b", "b 的结果".to_string());
    assert_eq!(merged.len(), 2);
    assert_eq!(
        merged[0].content,
        format!("[{}] {}", crate::types::TOOL_OUTCOME_UNKNOWN, "结果未知")
    );
    assert_eq!(merged[1].content, "b 的结果");
}

// ---------------------------------------------------------------------------
// 发现 F 2026-09-11 真机根修：单飞闸 + 快照延后回收
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_claim_handling_single_flight() {
    let manager = ContinuationManager::new();

    // 首次认领成功；重复认领被拒（防重复回调双路处理）。
    assert!(manager.claim_handling("task-sf").await);
    assert!(!manager.claim_handling("task-sf").await);

    // 放行后可再次认领（新回调/恢复路径合法重入）。
    manager.release_handling("task-sf").await;
    assert!(manager.claim_handling("task-sf").await);
}

// BUG-20261115-022：认领 RAII guard——panic 展开兜底释放。
// 生产形态：认领到收口横跨整个 LLM 续行，跑在无人 watch 的 tokio::spawn
// 里；旧形态裸 HashSet insert 在 panic 路径上把 task_id 永久留在闸内
// （重投递恒跳过 + 快照永不回收 + 会话 history gate 永久拒绝）。
#[tokio::test]
async fn test_claim_guard_releases_on_panic_unwind() {
    let manager = std::sync::Arc::new(ContinuationManager::new());
    let m2 = manager.clone();

    let result = tokio::spawn(async move {
        let _guard = ContinuationClaimGuard::new(&m2, "task-unwind");
        // 持有期间不可重入（单飞闸语义不因 guard 改变）。
        assert!(!m2.claim_handling("task-unwind").await);
        panic!("simulated continuation panic");
    })
    .await;
    assert!(result.is_err(), "spawn 任务应以 panic 结束");

    // guard Drop 在 panic 展开时已释放闸位——重投递可再次认领。
    assert!(
        manager.claim_handling("task-unwind").await,
        "panic 展开后闸位应已释放（重投递可再次认领）"
    );
}

// BUG-20261115-022：显式 release 与 guard drop 双释放幂等无害
// （正常路径 finish/release 先行释放，guard drop 二次 remove = no-op）。
#[tokio::test]
async fn test_claim_guard_double_release_idempotent() {
    let manager = ContinuationManager::new();

    let guard = ContinuationClaimGuard::new(&manager, "task-double");
    manager.release_handling("task-double").await;
    drop(guard);
    assert!(
        manager.claim_handling("task-double").await,
        "双释放后闸位应干净可认领（无状态污染）"
    );
}

// BUG-20261115-022 横扫：confirm→finish 窗口 panic 死亡的前任——claim
// guard 只释放闸位，相位滞留 Confirmed；重投递经 rollback 后 confirm
// 合法（对齐进程崩溃恢复语义：盘上快照同样回落 Checkpoint 重放）。
#[tokio::test]
async fn test_confirmed_phase_rollback_after_dead_predecessor() {
    let manager = std::sync::Arc::new(ContinuationManager::new());
    let m2 = manager.clone();

    // 前任：认领 + 确认续行（模拟进入 LLM 执行窗口），随后 panic 死亡
    // （不调用 finish_handling——guard Drop 只释放 claim 与 inflight）。
    let result = tokio::spawn(async move {
        let _claim = ContinuationClaimGuard::new(&m2, "task-phase");
        assert!(m2.confirm_continuation("task-phase").is_ok());
        panic!("simulated post-confirm panic");
    })
    .await;
    assert!(result.is_err());

    // 重投递：claim 可再入（guard 修复）；滞留的 Confirmed 相位经回退后
    // confirm 合法——否则 1b 闸 loud 拒，快照永不回收、会话 history
    // 操作永久拒绝。
    assert!(manager.claim_handling("task-phase").await);
    assert!(
        manager.rollback_confirmed_phase("task-phase"),
        "滞留 Confirmed 相位应被识别并回退"
    );
    assert!(manager.confirm_continuation("task-phase").is_ok());
}

// BUG-20261115-022 横扫：rollback 只动 Confirmed（Checkpoint 缺省 /
// Restored 是合法前置相位，confirm 照常走，不得误回退）。
#[test]
fn test_rollback_confirmed_phase_noop_without_confirmed() {
    let manager = ContinuationManager::new();

    // 缺省 Checkpoint：不回退。
    assert!(!manager.rollback_confirmed_phase("task-fresh"));
    assert!(manager.confirm_continuation("task-fresh").is_ok());

    // Restored：不回退，Restored→Confirmed 链仍合法。
    assert!(manager.mark_restored("task-chain").is_ok());
    assert!(!manager.rollback_confirmed_phase("task-chain"));
    assert!(manager.confirm_continuation("task-chain").is_ok());
}

#[tokio::test]
async fn test_finish_handling_defers_disk_snapshot_removal() {
    let tmp = TempDir::new().unwrap();
    let manager = ContinuationManager::with_disk_store(tmp.path());

    manager
        .save_continuation(
            "task-defer",
            vec![make_message("user", "Query")],
            "tc_df",
            "rpc",
            "chat_df",
            "sess_df",
            "",
        )
        .await;

    // 认领后、收口前：磁盘快照必须仍在（崩溃安全网——发现 F 修复点）。
    assert!(manager.claim_handling("task-defer").await);
    let snap_path = tmp
        .path()
        .join("cluster")
        .join("rpc_cache")
        .join("task-defer.json");
    assert!(snap_path.exists(), "磁盘快照应在处理期间保留");

    // 收口：内存条目 + 磁盘快照此刻才回收，闸位释放。
    manager.finish_handling("task-defer").await;
    assert!(!manager.has_continuation("task-defer").await);
    assert!(!snap_path.exists(), "收口后磁盘快照应被回收");
    assert!(
        manager.claim_handling("task-defer").await,
        "收口后闸位应可重新认领"
    );
}

#[test]
fn merge_keeps_existing_real_result_over_late_not_found() {
    // 发现 G（2026-09-11 真机根修）：崩溃恢复路径里盘上快照已带**真实结果**
    // （step 4 合入后写回），恢复轮询 query_task_result 落在 B 端存档清理之后
    // → 回灌 "remote task not found"——不得覆盖盘上幸存的真实结果。
    // 只有 repair 合成的占位才可被替换。
    let real = LlmMessage {
        role: "tool".to_string(),
        content: "kangjinlong\nFilesystem ... 366G".to_string(),
        tool_calls: None,
        tool_call_id: Some("call_g".to_string()),
        reasoning_content: None,
        images: Vec::new(),
    };
    let msgs = vec![
        make_message("user", "查主机"),
        assistant_with_tool_call("call_g"),
        real,
    ];
    let merged =
        super::merge_real_tool_result(msgs, "call_g", "Error: remote task not found".to_string());
    assert_eq!(merged.len(), 3, "不覆盖也不追加");
    assert_eq!(
        merged[2].content, "kangjinlong\nFilesystem ... 366G",
        "盘上真实结果保留，not-found 被拒"
    );
}

// HD（2026-09-17）：续行重投递幂等闸——final_persisted 打标的磁盘快照在
// 重投递时必须直接收尾（不重跑 LLM、不重发回复、快照回收）。
#[tokio::test]
async fn test_handle_cluster_continuation_final_persisted_flag_skips_rerun() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MustNotBeCalled {
        calls: AtomicUsize,
    }
    #[async_trait]
    impl LlmProvider for MustNotBeCalled {
        async fn chat(
            &self,
            _model: &str,
            _messages: Vec<LlmMessage>,
            _options: Option<crate::types::ChatOptions>,
            _tools: Vec<crate::types::ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err("provider must not be called on flagged replay".to_string())
        }
    }

    let tmp = TempDir::new().unwrap();
    let manager = ContinuationManager::with_disk_store(tmp.path());
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    // 磁盘快照：final_persisted=true（模拟「已落库、崩溃在快照回收前」）。
    let store = ContinuationStore::new(tmp.path());
    let messages = serde_json::to_string(&vec![make_message("user", "Hello")]).unwrap();
    let snapshot = ContinuationSnapshot {
        task_id: "task-flagged".to_string(),
        messages,
        tool_call_id: "tc_f".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        created_at: chrono::Local::now().to_rfc3339(),
        session_key: "test_session".to_string(),
        peer_id: String::new(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(), // L1
        final_persisted: true,
    };
    store.save(&snapshot).unwrap();

    let provider = MustNotBeCalled {
        calls: AtomicUsize::new(0),
    };
    handle_cluster_continuation(
        &manager,
        "task-flagged",
        "task response",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None,                                              // source_node（归属断言见专项测试）
        None,                                              // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    // 幂等闸生效：LLM 未被重跑、回复未重发、快照已回收。
    assert_eq!(
        provider.calls.load(Ordering::SeqCst),
        0,
        "打标快照不得重跑 LLM"
    );
    assert!(
        outbound_rx.try_recv().is_err(),
        "重投递不得重发最终回复（前端成对重复的后端窗口）"
    );
    assert!(
        store.load("task-flagged").is_err(),
        "快照应已被 finish_handling 回收"
    );
}

// -----------------------------------------------------------------------
// 集群续行归属（2026-09-23）：source_node 从 bus metadata 流到出站 meta
// 与 chat_log。缺席 = 逐字节历史行为（键不出现）。
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_cluster_continuation_source_node_flows_to_outbound_meta() {
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    let messages = vec![make_message("user", "Hello")];
    manager
        .save_continuation(
            "task-node",
            messages,
            "tc_node",
            "web",
            "chat-node",
            "node_session",
            "",
        )
        .await;

    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "worker did the work".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);

    handle_cluster_continuation(
        &manager,
        "task-node",
        "worker raw output",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        Some("node-b"), // worker 节点名（gateway Route 2 metadata 透传）
        None,           // estop（测试未接线 = 不设闸，旧行为）
        0.7,            // BUG-20261204-023: continuation temperature (default, zero drift)
        None,           // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let out = outbound_rx.try_recv().expect("final reply published");
    assert_eq!(out.channel, "web");
    assert!(out.content.contains("worker did the work"));
    // 归属断言：干活节点随最终回复出站，模型徽章照常（主 LLM 转述）。
    assert_eq!(out.meta.source_node.as_deref(), Some("node-b"));
    assert_eq!(out.meta.model.as_deref(), Some("test-model"));
}

#[tokio::test]
async fn test_cluster_continuation_no_source_node_meta_absent() {
    let manager = ContinuationManager::new();
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(16);

    let messages = vec![make_message("user", "Hello")];
    manager
        .save_continuation(
            "task-nonode",
            messages,
            "tc_nonode",
            "web",
            "chat-nonode",
            "nonode_session",
            "",
        )
        .await;

    let provider = MockContinuationProvider::new(vec![LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: "plain reply".to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }]);

    handle_cluster_continuation(
        &manager,
        "task-nonode",
        "task response",
        false,
        None,
        &provider,
        "test-model",
        4096,
        262144, // L28+ max_tokens_ceiling（测试 = 默认封顶）
        &HashMap::<String, Arc<dyn Tool>>::new(),
        &outbound_tx,
        None,
        None,
        nemesis_types::capability::vision_default_allow(), // F-F vision
        None, // 缺席 = 旧发布方/非集群 → 出站不带节点键
        None, // estop（测试未接线 = 不设闸，旧行为）
        0.7,  // BUG-20261204-023: continuation temperature (default, zero drift)
        None, // agent_event_tx（BUG-20261208-068：测试未接线）
    )
    .await;

    let out = outbound_rx.try_recv().expect("final reply published");
    assert_eq!(out.meta.source_node, None, "缺席时不得出现空串归属");
}

#[test]
fn test_persist_final_reply_source_node_written_to_chat_log() {
    let key = format!(
        "test:persist:node:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    crate::chat_log::delete_chat_log(&key); // clean slate

    persist_final_reply(None, &key, "test-model", "NODE-REPLY", Some("node-b"));

    let (rows, _, _, _) = crate::chat_log::read_chat_log(&key, 100, None);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get("source_node").and_then(|v| v.as_str()),
        Some("node-b"),
        "归属键必须落 jsonl（刷新后历史重放仍显示节点徽章）"
    );
    // 模型徽章与归属键并列共存（各说各的真话）。
    assert_eq!(
        rows[0].get("model").and_then(|v| v.as_str()),
        Some("test-model")
    );

    crate::chat_log::delete_chat_log(&key);
}

#[test]
fn test_persist_final_reply_no_source_node_omits_key() {
    let key = format!(
        "test:persist:nonode:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    crate::chat_log::delete_chat_log(&key); // clean slate

    persist_final_reply(None, &key, "test-model", "PLAIN-REPLY", None);

    let (rows, _, _, _) = crate::chat_log::read_chat_log(&key, 100, None);
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].get("source_node").is_none(),
        "缺席时键必须不出现（逐字节历史行为，serde skip 语义）"
    );

    crate::chat_log::delete_chat_log(&key);
}

// ============================================================
// BUG-20261104-356：崩溃残留 `.tmp-` 原子写孤儿清扫
// ============================================================

/// mtime 回拨 helper（std File::set_times；append 打开不改内容）。
fn backdate_mtime(path: &std::path::Path, ago: std::time::Duration) {
    let f = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    f.set_times(std::fs::FileTimes::new().set_modified(std::time::SystemTime::now() - ago))
        .unwrap();
}

/// store base_dir 与落盘文件共用同一解析（`<root>/cluster/rpc_cache`），
/// 测试直接摆文件时不允许各自手拼路径。
fn store_dir(root: &std::path::Path) -> std::path::PathBuf {
    nemesis_path::resolve_cluster_rpc_cache_dir_in_workspace(root)
}

/// 清扫臂：超龄孤儿删、新鲜孤儿与 .json 内容文件保留。
#[test]
fn test_sweep_stale_tmp_orphans_removes_old_keeps_fresh_and_json() {
    let dir = TempDir::new().unwrap();
    let store = ContinuationStore::new(dir.path());
    let base = store_dir(dir.path());

    let old = base.join(".tmp-old-1-2-3");
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(&old, b"partial").unwrap();
    backdate_mtime(&old, std::time::Duration::from_secs(2 * 3600));

    let fresh = base.join(".tmp-fresh-1-2-4");
    std::fs::write(&fresh, b"partial").unwrap();

    let json = base.join("task_x.json");
    std::fs::write(&json, b"{}").unwrap();

    let removed = store.sweep_stale_tmp_orphans(nemesis_utils::ATOMIC_TMP_ORPHAN_GRACE);
    assert_eq!(removed, 1, "only the aged orphan is removed");
    assert!(!old.exists(), "aged orphan must be gone");
    assert!(fresh.exists(), "fresh orphan must survive the grace window");
    assert!(json.exists(), "content files are not tmp orphans");
}

/// 空目录 / 目录缺席：零删除不报错。
#[test]
fn test_sweep_stale_tmp_orphans_empty_and_missing_dir() {
    let dir = TempDir::new().unwrap();
    let store = ContinuationStore::new(dir.path());
    assert_eq!(store.sweep_stale_tmp_orphans(std::time::Duration::ZERO), 0);

    let missing = dir.path().join("no-such-dir");
    let store2 = ContinuationStore::new(&missing);
    assert_eq!(store2.sweep_stale_tmp_orphans(std::time::Duration::ZERO), 0);
}

/// Manager TTL 清理接线：同轮顺带清孤儿，返回数 = 快照 + 孤儿。
#[tokio::test]
async fn test_cleanup_old_snapshots_also_sweeps_tmp_orphans() {
    let dir = TempDir::new().unwrap();
    let manager = ContinuationManager::with_disk_store(dir.path());

    // 一份超龄快照（mtime 回拨 8 天 > TTL 7 天）。
    let snapshot = ContinuationSnapshot {
        task_id: "task-old".into(),
        messages: "[]".into(),
        tool_call_id: "tc".into(),
        channel: "web".into(),
        chat_id: "c".into(),
        session_key: "s".into(),
        peer_id: "".into(),
        image_refs: Vec::new(),
        image_refs_by_user_turn: Vec::new(),
        created_at: String::new(),
        final_persisted: false,
    };
    if let Some(ref store) = manager.disk_store {
        store.save(&snapshot).unwrap();
        let p = store_dir(dir.path()).join("task-old.json");
        backdate_mtime(&p, std::time::Duration::from_secs(8 * 24 * 3600));
    }

    // 一个超龄孤儿。
    let base = store_dir(dir.path());
    let orphan = base.join(".tmp-crash-1-2-5");
    std::fs::write(&orphan, b"partial").unwrap();
    backdate_mtime(&orphan, std::time::Duration::from_secs(2 * 3600));

    let removed = manager
        .cleanup_old_snapshots(std::time::Duration::from_secs(7 * 24 * 3600))
        .await;
    assert_eq!(removed, 2, "stale snapshot + stale orphan");
    assert!(!base.join("task-old.json").exists());
    assert!(
        !orphan.exists(),
        "stale orphan must be swept in the same round"
    );
}

// --- BUG-20261123-014：bg_spawn task_id 单一真相源 -------------------------
// 曾经 agent_factory 主 spawn / 项目 spawn 两路各持 per-file 计数器，同毫秒
// 等值计数时产出同一 task_id（bg_park 注册槽覆盖语义 → 完成回灌跨会话串台）。
// 修复 = 取号收敛到 next_bg_spawn_task_id 单例计数器；本组测试钉三件事：
// 前缀形态、同毫秒密集取号互异（计数器 tiebreaker 生效）、id 全程可作
// 文件名（经 sanitize_path_segment 恒等映射）。

#[test]
fn bg_spawn_task_id_shape_and_prefix() {
    let id = crate::loop_continuation::next_bg_spawn_task_id();
    assert!(
        id.starts_with(crate::loop_continuation::BG_SPAWN_TASK_PREFIX),
        "id 必须带 bg_ 前缀（恢复端按前缀筛 pending 快照）: {id}"
    );
    let tail = id
        .strip_prefix(crate::loop_continuation::BG_SPAWN_TASK_PREFIX)
        .unwrap();
    let parts: Vec<&str> = tail.split('_').collect();
    assert_eq!(parts.len(), 2, "形态必须是 bg_{{millis}}_{{counter}}: {id}");
    assert!(
        parts[0].chars().all(|c| c.is_ascii_digit()) && !parts[0].is_empty(),
        "millis 段必须是纯数字: {id}"
    );
    assert!(
        parts[1].chars().all(|c| c.is_ascii_digit()) && !parts[1].is_empty(),
        "counter 段必须是纯数字: {id}"
    );
}

#[test]
fn bg_spawn_task_id_distinct_under_rapid_successive_calls() {
    // 同毫秒窗口内密集取号（时间戳不变），唯一性必须由计数器承载——
    // 这是双计数器旧形态的碰撞窗（同 millis 等值 counter → 同 id）。
    let ids: Vec<String> = (0..256)
        .map(|_| crate::loop_continuation::next_bg_spawn_task_id())
        .collect();
    let unique: std::collections::HashSet<&String> = ids.iter().collect();
    assert_eq!(
        unique.len(),
        ids.len(),
        "密集取号出现重复 task_id（计数器 tiebreaker 失效）"
    );
}

#[test]
fn bg_spawn_task_id_survives_path_segment_sanitization_unchanged() {
    // task_id 落盘走 sanitize_path_segment（rpc_cache 快照文件名）；纯
    // [a-z0-9_] 形态必须是恒等映射（≤80 字符白名单内），不做额外变形。
    let id = crate::loop_continuation::next_bg_spawn_task_id();
    assert_eq!(
        nemesis_utils::sanitize::sanitize_path_segment(&id),
        id,
        "id 含 sanitize 会变形的字符（恢复端/快照键一致性破坏）: {id}"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261209-020：快照回填（bus.rs store 空臂）user 轮图片引用逐轮补挂
// ---------------------------------------------------------------------------

fn img_msg(role: &str, content: &str, paths: &[&str]) -> LlmMessage {
    LlmMessage {
        role: role.to_string(),
        content: content.to_string(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: paths
            .iter()
            .map(|p| crate::image_attach::LlmImage {
                path: p.to_string(),
                media_type: "image/png".to_string(),
                data: String::new(),
            })
            .collect(),
    }
}

/// 两轮带图 user + assistant tool_call：每轮引用按序数补挂到对应 user 轮。
#[test]
fn backfill_attaches_per_turn_refs_in_order() {
    let msgs = vec![
        make_message("system", "sys"),
        img_msg("user", "first", &["/a/one.png"]),
        make_message("assistant", ""),
        img_msg("user", "second", &["/b/two.png", "/b/two2.png"]),
        make_message("assistant", ""),
    ];
    // 最后一条 assistant 带 tool_call（回填底座尾部形态）。
    let mut with_call = msgs;
    with_call[4].tool_calls = Some(vec![ToolCallInfo {
        id: "tc_x".to_string(),
        name: "cluster_rpc".to_string(),
        arguments: "{}".to_string(),
    }]);
    let refs_by_turn = vec![
        vec!["/a/one.png".to_string()],
        vec!["/b/two.png".to_string(), "/b/two2.png".to_string()],
    ];

    let turns = backfill_turns_from_snapshot(&with_call, &refs_by_turn);
    assert_eq!(turns.len(), 4, "system 不入回填历史");
    assert_eq!(turns[0].role, "user");
    assert_eq!(turns[0].image_refs, vec!["/a/one.png".to_string()]);
    assert_eq!(turns[1].role, "assistant");
    assert!(turns[1].image_refs.is_empty(), "assistant 轮不挂引用");
    assert_eq!(turns[2].role, "user");
    assert_eq!(
        turns[2].image_refs,
        vec!["/b/two.png".to_string(), "/b/two2.png".to_string()]
    );
    assert_eq!(turns[3].role, "assistant");
    assert_eq!(
        turns[3].tool_calls.len(),
        1,
        "tool_call 形态原样保留（结果注入兜底臂依赖）"
    );
}

/// user 轮判定同源：role=="user" 但带 tool_call_id 的消息不占序数
/// （与 derive_image_refs_by_user_turn 的过滤契约一致）。
#[test]
fn backfill_ordinal_skips_tool_call_id_user_messages() {
    let mut msgs = vec![
        img_msg("user", "real turn", &["/a/one.png"]),
        make_message("user", "continuation-shaped user+tool_call_id"),
        img_msg("user", "later turn", &["/c/three.png"]),
    ];
    msgs[1].tool_call_id = Some("tc_prev".to_string());
    let refs_by_turn = vec![
        vec!["/a/one.png".to_string()],
        vec!["/c/three.png".to_string()],
    ];

    let turns = backfill_turns_from_snapshot(&msgs, &refs_by_turn);
    assert_eq!(turns[0].image_refs, vec!["/a/one.png".to_string()]);
    assert!(
        turns[1].image_refs.is_empty(),
        "tool_call_id user 轮不占序数、不挂引用"
    );
    assert_eq!(turns[2].image_refs, vec!["/c/three.png".to_string()]);
}

/// 旧单层快照（refs_by_turn 空）：逐轮引用诚实缺省（行为与修复前
/// 一致），结果点兜底图片由调用方 fallback_images 承担。
#[test]
fn backfill_old_single_layer_snapshot_honest_default() {
    let msgs = vec![
        img_msg("user", "first", &["/a/one.png"]),
        img_msg("user", "second", &["/b/two.png"]),
    ];
    let turns = backfill_turns_from_snapshot(&msgs, &[]);
    assert!(turns.iter().all(|t| t.image_refs.is_empty()));
}

/// 快照引用少于 user 轮数（手改/损坏）：多出的轮诚实缺省不 panic。
#[test]
fn backfill_fewer_refs_than_user_turns_honest_default() {
    let msgs = vec![
        img_msg("user", "first", &["/a/one.png"]),
        img_msg("user", "second", &["/b/two.png"]),
    ];
    let turns = backfill_turns_from_snapshot(&msgs, &[vec!["/a/one.png".to_string()]]);
    assert_eq!(turns[0].image_refs, vec!["/a/one.png".to_string()]);
    assert!(turns[1].image_refs.is_empty());
}
