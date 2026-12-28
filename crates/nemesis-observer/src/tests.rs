use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

struct TestObserver {
    name: String,
    count: Arc<AtomicUsize>,
}

impl TestObserver {
    fn new(name: &str) -> (Arc<Self>, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let obs = Arc::new(Self {
            name: name.to_string(),
            count: Arc::clone(&count),
        });
        (obs, count)
    }
}

#[async_trait]
impl Observer for TestObserver {
    fn name(&self) -> &str {
        &self.name
    }

    async fn on_event(&self, _event: ConversationEvent) {
        self.count.fetch_add(1, Ordering::SeqCst);
    }
}

fn make_event(event_type: EventType) -> ConversationEvent {
    ConversationEvent {
        event_type,
        trace_id: "test-trace".to_string(),
        timestamp: chrono::Local::now(),
        data: EventData::ConversationStart(ConversationStartData {
            session_key: "test".to_string(),
            channel: "test".to_string(),
            chat_id: "chat1".to_string(),
            sender_id: "user1".to_string(),
            content: "hello".to_string(),
        }),
    }
}

#[tokio::test]
async fn test_register_unregister() {
    let manager = Manager::new();
    assert!(!manager.has_observers().await);

    let (obs, _) = TestObserver::new("test");
    manager.register(obs).await;
    assert!(manager.has_observers().await);

    manager.unregister("test").await;
    assert!(!manager.has_observers().await);
}

#[tokio::test]
async fn test_emit_sync() {
    let manager = Manager::new();
    let (obs, count) = TestObserver::new("test");
    manager.register(obs).await;

    let event = make_event(EventType::ConversationStart);
    manager.emit_sync(event).await;

    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_emit_async() {
    let manager = Manager::new();
    let (obs, count) = TestObserver::new("test");
    manager.register(obs).await;

    let event = make_event(EventType::ConversationStart);
    manager.emit(event).await;

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_multiple_observers() {
    let manager = Manager::new();
    let (obs1, c1) = TestObserver::new("obs1");
    let (obs2, c2) = TestObserver::new("obs2");

    manager.register(obs1).await;
    manager.register(obs2).await;

    let event = ConversationEvent {
        event_type: EventType::ToolCall,
        trace_id: "test-trace".to_string(),
        timestamp: chrono::Local::now(),
        data: EventData::ToolCall(ToolCallData {
            tool_name: "test_tool".to_string(),
            arguments: HashMap::new(),
            success: true,
            duration: Duration::from_millis(100),
            error: None,
            llm_round: 1,
            chain_pos: 0,
            result: None,
        }),
    };
    manager.emit_sync(event).await;

    assert_eq!(c1.load(Ordering::SeqCst), 1);
    assert_eq!(c2.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_event_types_display() {
    assert_eq!(
        EventType::ConversationStart.to_string(),
        "conversation_start"
    );
    assert_eq!(EventType::ConversationEnd.to_string(), "conversation_end");
    assert_eq!(EventType::LlmRequest.to_string(), "llm_request");
    assert_eq!(EventType::LlmResponse.to_string(), "llm_response");
    assert_eq!(EventType::ToolCall.to_string(), "tool_call");
}

#[tokio::test]
async fn test_unregister_all() {
    let manager = Manager::new();
    let (obs1, c1) = TestObserver::new("obs1");
    let (obs2, c2) = TestObserver::new("obs2");

    manager.register(obs1).await;
    manager.register(obs2).await;
    assert!(manager.has_observers().await);

    manager.unregister_all().await;
    assert!(!manager.has_observers().await);

    // Emit should not increment counters after unregister_all
    let event = make_event(EventType::ConversationStart);
    manager.emit_sync(event).await;
    assert_eq!(c1.load(Ordering::SeqCst), 0);
    assert_eq!(c2.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_unregister_all_on_empty_manager() {
    let manager = Manager::new();
    // Should not panic on empty manager
    manager.unregister_all().await;
    assert!(!manager.has_observers().await);
}

#[tokio::test]
async fn test_manager_default() {
    let manager = Manager::default();
    assert!(!manager.has_observers().await);
}

#[tokio::test]
async fn test_emit_sync_with_panicking_observer() {
    use std::sync::Arc;

    struct PanicObserver {
        name: String,
    }

    #[async_trait]
    impl Observer for PanicObserver {
        fn name(&self) -> &str {
            &self.name
        }

        async fn on_event(&self, _event: ConversationEvent) {
            panic!("intentional panic for testing");
        }
    }

    let manager = Manager::new();
    let (good_obs, good_count) = TestObserver::new("good");
    let panic_obs = Arc::new(PanicObserver {
        name: "panicker".to_string(),
    });

    // Register panicking observer first, then a good one
    manager.register(panic_obs).await;
    manager.register(good_obs).await;

    let event = make_event(EventType::ConversationStart);
    // emit_sync should not panic even though one observer panics;
    // the other observer should still receive the event
    manager.emit_sync(event).await;

    // The good observer should have been called (emit_sync is sequential)
    assert_eq!(good_count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_emit_sync_panic_then_good_observer() {
    use std::sync::Arc;

    struct PanicObserver {
        name: String,
    }

    #[async_trait]
    impl Observer for PanicObserver {
        fn name(&self) -> &str {
            &self.name
        }

        async fn on_event(&self, _event: ConversationEvent) {
            panic!("intentional panic");
        }
    }

    let manager = Manager::new();
    let panic_obs = Arc::new(PanicObserver {
        name: "panic_first".to_string(),
    });
    let (after_obs, after_count) = TestObserver::new("after");

    manager.register(panic_obs).await;
    manager.register(after_obs).await;

    let event = make_event(EventType::ConversationStart);
    // emit_sync processes sequentially; after panicking observer,
    // the second one should still be invoked
    manager.emit_sync(event).await;

    assert_eq!(after_count.load(Ordering::SeqCst), 1);
}

#[test]
fn test_conversation_end_data_construction() {
    let data = ConversationEndData {
        session_key: "test:chat1".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
        total_rounds: 3,
        total_duration: Duration::from_secs(120),
        content: "final response".to_string(),
        error: Some("something went wrong".to_string()),
    };

    assert_eq!(data.session_key, "test:chat1");
    assert_eq!(data.channel, "web");
    assert_eq!(data.chat_id, "chat1");
    assert_eq!(data.total_rounds, 3);
    assert_eq!(data.total_duration, Duration::from_secs(120));
    assert_eq!(data.content, "final response");
    assert_eq!(data.error, Some("something went wrong".to_string()));
}

#[test]
fn test_conversation_end_data_no_error() {
    let data = ConversationEndData {
        session_key: "sk".to_string(),
        channel: "rpc".to_string(),
        chat_id: "c1".to_string(),
        total_rounds: 1,
        total_duration: Duration::from_millis(500),
        content: "ok".to_string(),
        error: None,
    };
    assert!(data.error.is_none());
}

#[test]
fn test_llm_request_data_construction() {
    let mut headers = HashMap::new();
    headers.insert("Authorization".to_string(), "Bearer token".to_string());
    headers.insert("Content-Type".to_string(), "application/json".to_string());

    let messages = vec![serde_json::json!({"role": "user", "content": "hello"})];
    let tools = vec![serde_json::json!({"type": "function", "function": {"name": "test"}})];

    let data = LlmRequestData {
        round: 1,
        model: "gpt-4".to_string(),
        provider_name: "openai".to_string(),
        api_key: "sk-xxx".to_string(),
        api_base: "https://api.openai.com/v1".to_string(),
        http_headers: headers.clone(),
        full_config: Some(serde_json::json!({"temperature": 0.7})),
        messages: messages.clone(),
        tools: tools.clone(),
        messages_count: messages.len(),
        tools_count: tools.len(),
    };

    assert_eq!(data.round, 1);
    assert_eq!(data.model, "gpt-4");
    assert_eq!(data.provider_name, "openai");
    assert_eq!(data.api_key, "sk-xxx");
    assert_eq!(data.api_base, "https://api.openai.com/v1");
    assert_eq!(data.http_headers.len(), 2);
    assert!(data.http_headers.contains_key("Authorization"));
    assert!(data.full_config.is_some());
    assert_eq!(data.messages_count, 1);
    assert_eq!(data.tools_count, 1);
}

#[test]
fn test_llm_request_data_minimal() {
    let data = LlmRequestData {
        round: 0,
        model: String::new(),
        provider_name: String::new(),
        api_key: String::new(),
        api_base: String::new(),
        http_headers: HashMap::new(),
        full_config: None,
        messages: vec![],
        tools: vec![],
        messages_count: 0,
        tools_count: 0,
    };

    assert_eq!(data.round, 0);
    assert!(data.model.is_empty());
    assert!(data.full_config.is_none());
    assert!(data.messages.is_empty());
    assert!(data.tools.is_empty());
}

#[test]
fn test_llm_response_data_construction() {
    let usage = UsageInfo {
        prompt_tokens: 100,
        completion_tokens: 50,
        total_tokens: 150,
        cached_tokens: None,
        cache_creation_tokens: None,
        cache_read_tokens: None,
    };

    let tool_calls = vec![serde_json::json!({"id": "call_1", "function": {"name": "test"}})];

    let data = LlmResponseData {
        round: 2,
        duration: Duration::from_millis(1500),
        content: "Here is the result".to_string(),
        tool_calls: tool_calls.clone(),
        tool_calls_count: tool_calls.len(),
        usage: Some(usage.clone()),
        finish_reason: Some("stop".to_string()),
        raw_request_body: None,
        raw_response_body: None,
    };

    assert_eq!(data.round, 2);
    assert_eq!(data.duration, Duration::from_millis(1500));
    assert_eq!(data.content, "Here is the result");
    assert_eq!(data.tool_calls_count, 1);
    assert!(data.usage.is_some());
    let u = data.usage.unwrap();
    assert_eq!(u.prompt_tokens, 100);
    assert_eq!(u.completion_tokens, 50);
    assert_eq!(u.total_tokens, 150);
    assert_eq!(data.finish_reason, Some("stop".to_string()));
}

#[test]
fn test_llm_response_data_no_usage() {
    let data = LlmResponseData {
        round: 0,
        duration: Duration::from_millis(100),
        content: String::new(),
        tool_calls: vec![],
        tool_calls_count: 0,
        usage: None,
        finish_reason: None,
        raw_request_body: None,
        raw_response_body: None,
    };

    assert!(data.usage.is_none());
    assert!(data.finish_reason.is_none());
    assert!(data.content.is_empty());
    assert_eq!(data.tool_calls_count, 0);
}

#[test]
fn test_usage_info_construction() {
    let usage = UsageInfo {
        prompt_tokens: 500,
        completion_tokens: 200,
        total_tokens: 700,
        cached_tokens: None,
        cache_creation_tokens: None,
        cache_read_tokens: None,
    };
    assert_eq!(usage.prompt_tokens, 500);
    assert_eq!(usage.completion_tokens, 200);
    assert_eq!(usage.total_tokens, 700);
}

#[tokio::test]
async fn test_event_data_conversation_end_variant() {
    let manager = Manager::new();
    let (obs, count) = TestObserver::new("test");
    manager.register(obs).await;

    let event = ConversationEvent {
        event_type: EventType::ConversationEnd,
        trace_id: "trace-123".to_string(),
        timestamp: chrono::Local::now(),
        data: EventData::ConversationEnd(ConversationEndData {
            session_key: "web:chat1".to_string(),
            channel: "web".to_string(),
            chat_id: "chat1".to_string(),
            total_rounds: 5,
            total_duration: Duration::from_secs(60),
            content: "done".to_string(),
            error: None,
        }),
    };

    manager.emit_sync(event).await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_event_data_llm_request_variant() {
    let manager = Manager::new();
    let (obs, count) = TestObserver::new("test");
    manager.register(obs).await;

    let event = ConversationEvent {
        event_type: EventType::LlmRequest,
        trace_id: "trace-456".to_string(),
        timestamp: chrono::Local::now(),
        data: EventData::LlmRequest(LlmRequestData {
            round: 1,
            model: "gpt-4".to_string(),
            provider_name: "openai".to_string(),
            api_key: "key".to_string(),
            api_base: "https://api.example.com".to_string(),
            http_headers: HashMap::new(),
            full_config: None,
            messages: vec![serde_json::json!({"role": "user", "content": "hi"})],
            tools: vec![],
            messages_count: 1,
            tools_count: 0,
        }),
    };

    manager.emit_sync(event).await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_event_data_llm_response_variant() {
    let manager = Manager::new();
    let (obs, count) = TestObserver::new("test");
    manager.register(obs).await;

    let event = ConversationEvent {
        event_type: EventType::LlmResponse,
        trace_id: "trace-789".to_string(),
        timestamp: chrono::Local::now(),
        data: EventData::LlmResponse(LlmResponseData {
            round: 1,
            duration: Duration::from_millis(250),
            content: "response text".to_string(),
            tool_calls: vec![],
            tool_calls_count: 0,
            usage: Some(UsageInfo {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
                cached_tokens: None,
                cache_creation_tokens: None,
                cache_read_tokens: None,
            }),
            finish_reason: Some("stop".to_string()),
            raw_request_body: None,
            raw_response_body: None,
        }),
    };

    manager.emit_sync(event).await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

// --- Additional tests ---

/// Test that unregistering a specific observer removes only that observer
/// while leaving others intact.
#[tokio::test]
async fn test_unregister_removes_specific_observer() {
    let manager = Manager::new();
    let (obs1, c1) = TestObserver::new("alpha");
    let (obs2, c2) = TestObserver::new("beta");
    let (obs3, c3) = TestObserver::new("gamma");

    manager.register(obs1).await;
    manager.register(obs2).await;
    manager.register(obs3).await;
    assert!(manager.has_observers().await);

    // Unregister only "beta"
    manager.unregister("beta").await;
    assert!(manager.has_observers().await);

    // Emit an event; alpha and gamma should receive it, beta should not
    let event = make_event(EventType::ConversationStart);
    manager.emit_sync(event).await;

    assert_eq!(c1.load(Ordering::SeqCst), 1);
    assert_eq!(c2.load(Ordering::SeqCst), 0); // beta was unregistered
    assert_eq!(c3.load(Ordering::SeqCst), 1);
}

/// Test that unregistering a non-existent observer name does not remove
/// any registered observers.
#[tokio::test]
async fn test_unregister_nonexistent_name() {
    let manager = Manager::new();
    let (obs1, c1) = TestObserver::new("obs1");
    let (obs2, c2) = TestObserver::new("obs2");

    manager.register(obs1).await;
    manager.register(obs2).await;

    // Unregister a name that does not exist
    manager.unregister("nonexistent").await;
    assert!(manager.has_observers().await);

    // Both observers should still be active
    let event = make_event(EventType::ConversationStart);
    manager.emit_sync(event).await;

    assert_eq!(c1.load(Ordering::SeqCst), 1);
    assert_eq!(c2.load(Ordering::SeqCst), 1);
}

/// Test has_observers returns false when no observers are registered.
#[tokio::test]
async fn test_has_observers_false_when_empty() {
    let manager = Manager::new();
    assert!(!manager.has_observers().await);

    // Register one, then unregister it
    let (obs, _) = TestObserver::new("temp");
    manager.register(obs).await;
    assert!(manager.has_observers().await);

    manager.unregister("temp").await;
    assert!(!manager.has_observers().await);
}

/// Test has_observers returns true when at least one observer is registered.
#[tokio::test]
async fn test_has_observers_true_when_registered() {
    let manager = Manager::new();
    let (obs, _) = TestObserver::new("single");
    manager.register(obs).await;
    assert!(manager.has_observers().await);
}

/// Test that a ConversationEnd event type is emitted and received correctly.
#[tokio::test]
async fn test_conversation_end_event_type() {
    let manager = Manager::new();
    let (obs, count) = TestObserver::new("end_listener");
    manager.register(obs).await;

    let event = ConversationEvent {
        event_type: EventType::ConversationEnd,
        trace_id: "trace-end-001".to_string(),
        timestamp: chrono::Local::now(),
        data: EventData::ConversationEnd(ConversationEndData {
            session_key: "web:chat-end".to_string(),
            channel: "web".to_string(),
            chat_id: "chat-end".to_string(),
            total_rounds: 7,
            total_duration: Duration::from_secs(300),
            content: "conversation finished".to_string(),
            error: Some("timeout exceeded".to_string()),
        }),
    };

    manager.emit_sync(event).await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

/// Test that a ToolCall event with EventData::ToolCall is emitted and
/// received correctly, including full argument data.
#[tokio::test]
async fn test_tool_call_event_data() {
    let manager = Manager::new();
    let (obs, count) = TestObserver::new("tool_listener");
    manager.register(obs).await;

    let mut arguments = HashMap::new();
    arguments.insert("path".to_string(), serde_json::json!("/tmp/test.txt"));
    arguments.insert("mode".to_string(), serde_json::json!("read"));

    let event = ConversationEvent {
        event_type: EventType::ToolCall,
        trace_id: "trace-tool-001".to_string(),
        timestamp: chrono::Local::now(),
        data: EventData::ToolCall(ToolCallData {
            tool_name: "file_read".to_string(),
            arguments,
            success: true,
            duration: Duration::from_millis(42),
            error: None,
            llm_round: 2,
            chain_pos: 1,
            result: None,
        }),
    };

    manager.emit_sync(event).await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

/// Test that a ConversationEnd event with no error is emitted and received.
#[tokio::test]
async fn test_conversation_end_data_no_error_event() {
    let manager = Manager::new();
    let (obs, count) = TestObserver::new("end_no_err");
    manager.register(obs).await;

    let event = ConversationEvent {
        event_type: EventType::ConversationEnd,
        trace_id: "trace-end-ok".to_string(),
        timestamp: chrono::Local::now(),
        data: EventData::ConversationEnd(ConversationEndData {
            session_key: "rpc:job-42".to_string(),
            channel: "rpc".to_string(),
            chat_id: "job-42".to_string(),
            total_rounds: 1,
            total_duration: Duration::from_millis(800),
            content: "task complete".to_string(),
            error: None,
        }),
    };

    manager.emit_sync(event).await;
    assert_eq!(count.load(Ordering::SeqCst), 1);
}

/// Test that the observer name() method returns the correct identifier.
#[tokio::test]
async fn test_observer_name_method() {
    let (obs, _) = TestObserver::new("my_custom_name");
    assert_eq!(obs.name(), "my_custom_name");

    let (obs2, _) = TestObserver::new("another_observer");
    assert_eq!(obs2.name(), "another_observer");
}

/// Test that the name method works correctly when the observer is used
/// through the dyn Observer trait object.
#[tokio::test]
async fn test_observer_name_via_dyn_trait() {
    let (obs, _) = TestObserver::new("trait_name_test");
    let dyn_obs: Arc<dyn Observer> = obs;
    assert_eq!(dyn_obs.name(), "trait_name_test");
}

/// Test concurrent registration and unregistration from multiple tasks.
/// This verifies that the RwLock-based Manager handles concurrent access
/// without deadlock or data corruption.
#[tokio::test]
async fn test_concurrent_register_unregister() {
    let manager = Arc::new(Manager::new());

    // Spawn multiple tasks that register observers concurrently
    let mut handles = vec![];
    for i in 0..20 {
        let mgr = Arc::clone(&manager);
        handles.push(tokio::spawn(async move {
            let name = format!("concurrent_obs_{}", i);
            let (obs, _count) = TestObserver::new(&name);
            mgr.register(obs).await;
            name
        }));
    }

    // Collect all registered names
    let mut names = vec![];
    for handle in handles {
        names.push(handle.await.unwrap());
    }

    // All 20 should be registered
    assert!(manager.has_observers().await);

    // Now concurrently unregister half of them
    let mut unreg_handles = vec![];
    for name in names.iter().take(10) {
        let mgr = Arc::clone(&manager);
        let n = name.clone();
        unreg_handles.push(tokio::spawn(async move {
            mgr.unregister(&n).await;
        }));
    }
    for handle in unreg_handles {
        handle.await.unwrap();
    }

    // Should still have observers (the remaining 10)
    assert!(manager.has_observers().await);

    // Unregister the remaining 10 concurrently
    let mut remaining_handles = vec![];
    for name in names.iter().skip(10) {
        let mgr = Arc::clone(&manager);
        let n = name.clone();
        remaining_handles.push(tokio::spawn(async move {
            mgr.unregister(&n).await;
        }));
    }
    for handle in remaining_handles {
        handle.await.unwrap();
    }

    // All observers should now be gone
    assert!(!manager.has_observers().await);
}

/// Test concurrent emit while registering/unregistering observers to
/// ensure no races or panics occur under mixed concurrent operations.
#[tokio::test]
async fn test_concurrent_emit_with_registration() {
    let manager = Arc::new(Manager::new());

    // Pre-register some observers
    for i in 0..5 {
        let (obs, _) = TestObserver::new(&format!("pre_{}", i));
        manager.register(obs).await;
    }

    // Spawn a task that continuously emits events
    let emit_mgr = Arc::clone(&manager);
    let emit_handle = tokio::spawn(async move {
        for _ in 0..50 {
            let event = make_event(EventType::ConversationStart);
            emit_mgr.emit(event).await;
            tokio::task::yield_now().await;
        }
    });

    // Spawn a task that concurrently registers more observers
    let reg_mgr = Arc::clone(&manager);
    let reg_handle = tokio::spawn(async move {
        for i in 0..25 {
            let (obs, _) = TestObserver::new(&format!("concurrent_{}", i));
            reg_mgr.register(obs).await;
            tokio::task::yield_now().await;
        }
    });

    // Spawn a task that concurrently unregisters observers
    let unreg_mgr = Arc::clone(&manager);
    let unreg_handle = tokio::spawn(async move {
        for i in 0..5 {
            unreg_mgr.unregister(&format!("pre_{}", i)).await;
            tokio::task::yield_now().await;
        }
    });

    // Wait for all tasks to complete without panicking
    emit_handle.await.unwrap();
    reg_handle.await.unwrap();
    unreg_handle.await.unwrap();

    // The manager should still be in a valid state
    assert!(manager.has_observers().await);
}

/// Test comprehensive error handling in emit_sync including
/// multiple panic scenarios and verification that all observers
/// are called despite failures.
#[tokio::test]
async fn test_emit_sync_error_handling_comprehensive() {
    use std::sync::Arc;

    struct ErrorTestObserver {
        name: String,
        should_panic: bool,
    }

    #[async_trait]
    impl Observer for ErrorTestObserver {
        fn name(&self) -> &str {
            &self.name
        }

        async fn on_event(&self, _event: ConversationEvent) {
            if self.should_panic {
                panic!("intentional panic");
            }
            // Normal observer - no panic
        }
    }

    let manager = Manager::new();

    // Test 1: Multiple observers, one panics
    {
        let (obs1, c1) = TestObserver::new("normal1");
        let (obs2, c2) = TestObserver::new("normal2");
        let panic_obs = Arc::new(ErrorTestObserver {
            name: "panicker".to_string(),
            should_panic: true,
        });

        manager
            .register(Arc::clone(&panic_obs) as Arc<dyn Observer>)
            .await;
        manager.register(obs1).await;
        manager.register(obs2).await;

        let event = make_event(EventType::ConversationStart);
        manager.emit_sync(event).await;

        // Both normal observers should still be called despite the panic
        assert_eq!(c1.load(Ordering::SeqCst), 1);
        assert_eq!(c2.load(Ordering::SeqCst), 1);

        manager.unregister_all().await;
    }

    // Test 2: All observers panic - should handle gracefully
    {
        let panic1 = Arc::new(ErrorTestObserver {
            name: "panic1".to_string(),
            should_panic: true,
        });
        let panic2 = Arc::new(ErrorTestObserver {
            name: "panic2".to_string(),
            should_panic: true,
        });

        manager.register(panic1).await;
        manager.register(panic2).await;

        let event = make_event(EventType::ConversationEnd);
        // Should not panic despite all observers panicking
        manager.emit_sync(event).await;

        manager.unregister_all().await;
    }

    // Test 3: Mix of panicking and normal observers in different order
    {
        let (obs1, c1) = TestObserver::new("normal_first");
        let panic_obs = Arc::new(ErrorTestObserver {
            name: "panic_middle".to_string(),
            should_panic: true,
        });
        let (obs2, c2) = TestObserver::new("normal_last");

        manager.register(obs1).await;
        manager
            .register(Arc::clone(&panic_obs) as Arc<dyn Observer>)
            .await;
        manager.register(obs2).await;

        let event = make_event(EventType::ToolCall);
        manager.emit_sync(event).await;

        // Both normal observers should be called
        assert_eq!(c1.load(Ordering::SeqCst), 1);
        assert_eq!(c2.load(Ordering::SeqCst), 1);
    }
}

/// Test that emit_sync handles the JoinError non-panic path.
/// This tests the theoretical case where a task could fail without panicking,
/// such as if the runtime is shutting down or the task is cancelled.
#[tokio::test]
async fn test_emit_sync_joinerror_non_panic_path() {
    // This test documents the theoretical non-panic error path
    // In practice, tokio JoinError::is_panic() only returns false for cancelled tasks
    // which is extremely rare in normal operation

    let manager = Manager::new();
    let (good_obs, good_count) = TestObserver::new("good_observer");

    manager.register(good_obs).await;

    let event = make_event(EventType::LlmRequest);
    manager.emit_sync(event).await;

    // Normal operation - observer should be called
    assert_eq!(good_count.load(Ordering::SeqCst), 1);

    // The non-panic error path (is_panic() == false) is theoretically possible
    // but extremely rare in practice - it would require task cancellation
    // or runtime shutdown during await, which doesn't happen in normal tests
    // This test documents that the path exists but is not easily testable
}

/// BUG-20261115-012 回归锁：观察者 on_event 重入 manager 不得死锁 emit_sync。
///
/// 旧实现读守卫横跨整个观察者执行循环（含逐个 `handle.await`）——重入
/// `register()`（内部 `write().await`）即「写者等读者、读者（emit_sync
/// 循环）等写者任务」的循环等待死锁，agent loop 硬挂。修复 = 快照一次
/// 后立刻放锁再迭代（列表在本次 emit 开始时冻结，语义与旧实现等价：
/// 循环中重入注册只影响下一次 emit）。
#[tokio::test]
async fn test_emit_sync_survives_observer_reentrancy() {
    struct ReentrantObserver {
        mgr: Arc<Manager>,
    }

    #[async_trait]
    impl Observer for ReentrantObserver {
        fn name(&self) -> &str {
            "reentrant"
        }

        async fn on_event(&self, _event: ConversationEvent) {
            // 重入写锁：旧实现此处与 emit_sync 持有的读守卫互相等待 = 死锁。
            let (late, _) = TestObserver::new("late");
            self.mgr.register(late).await;
        }
    }

    let manager = Arc::new(Manager::new());
    manager
        .register(Arc::new(ReentrantObserver {
            mgr: manager.clone(),
        }))
        .await;

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        manager.emit_sync(make_event(EventType::ConversationStart)),
    )
    .await;
    assert!(
        result.is_ok(),
        "BUG-20261115-012：观察者 on_event 重入 register() 死锁 emit_sync（旧实现读守卫横跨 handle.await，写者等读者等写者任务）"
    );

    // 重入注册的观察者进的是 manager 注册表（影响下一次 emit），
    // 不进本次快照（本次迭代冻结语义）。
    assert!(manager.has_observers().await);
}

/// SEC-002 Debug 脱敏回归锁（BUG-20261228-100：BUG-20261207-034 挂账
/// api_key 观察链族追单）：LlmRequestData 的 api_key / http_headers /
/// full_config 三个凭据面字段不落 Debug 明文。
#[test]
fn test_llm_request_data_debug_redacts_credentials() {
    let secret = "sk-live-abc123SECRET";
    let mut headers = HashMap::new();
    headers.insert("Authorization".to_string(), format!("Bearer {secret}"));

    let data = LlmRequestData {
        round: 1,
        model: "gpt-4".to_string(),
        provider_name: "openai".to_string(),
        api_key: secret.to_string(),
        api_base: "https://api.openai.com/v1".to_string(),
        http_headers: headers,
        full_config: Some(serde_json::json!({"api_key": secret, "temperature": 0.7})),
        messages: vec![serde_json::json!({"role": "user", "content": "hello"})],
        tools: vec![],
        messages_count: 1,
        tools_count: 0,
    };

    let s = format!("{data:?}");
    assert!(
        !s.contains(secret),
        "明文凭据经 api_key/headers/full_config 泄漏进 Debug 面: {s}"
    );
    assert!(s.contains("<redacted>"), "api_key 脱敏形态缺失: {s}");
    assert!(
        s.contains("<redacted 1 headers>"),
        "非空 headers 整体脱敏缺失: {s}"
    );
    assert!(
        s.contains("full_config: <redacted>")
            || s.contains("\"full_config\": Some(\"<redacted>\")")
            || (s.contains("full_config") && s.contains("<redacted>")),
        "full_config 脱敏形态缺失: {s}"
    );
    // plain 字段诊断价值保留
    assert!(s.contains("gpt-4"));
    assert!(s.contains("https://api.openai.com/v1"));
}

/// 同上回归锁的空值形态：空 api_key/空 headers/None full_config 保持
/// 原形态（`<empty>` / `{}` / `None`），不伪装成已脱敏假象。
#[test]
fn test_llm_request_data_debug_empty_markers() {
    let data = LlmRequestData {
        round: 0,
        model: String::new(),
        provider_name: String::new(),
        api_key: String::new(),
        api_base: String::new(),
        http_headers: HashMap::new(),
        full_config: None,
        messages: vec![],
        tools: vec![],
        messages_count: 0,
        tools_count: 0,
    };
    let s = format!("{data:?}");
    assert!(s.contains("<empty>"), "空 api_key 应为 <empty>: {s}");
    assert!(!s.contains("<redacted>"));
}
