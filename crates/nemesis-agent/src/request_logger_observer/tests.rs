use super::*;
use tempfile::TempDir;

fn test_config() -> LoggingConfig {
    LoggingConfig {
        enabled: true,
        detail_level: crate::request_logger::DetailLevel::Full,
        log_dir: "logs/llm".to_string(),
        save_raw: false,
    }
}

fn make_start_event(trace: &str, content: &str) -> ConversationEvent {
    ConversationEvent {
        event_type: EventType::ConversationStart,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::ConversationStart(ConversationStartData {
            session_key: "test:chat1".to_string(),
            channel: "web".to_string(),
            chat_id: "chat1".to_string(),
            sender_id: "user1".to_string(),
            content: content.to_string(),
        }),
    }
}

fn make_llm_request_event(trace: &str, round: usize) -> ConversationEvent {
    ConversationEvent {
        event_type: EventType::LLMRequest,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::LLMRequest(LLMRequestEventData {
            round,
            model: "gpt-4".to_string(),
            provider_name: "openai".to_string(),
            api_key: "sk-test".to_string(),
            api_base: "https://api.openai.com".to_string(),
            messages_count: 5,
            tools_count: 3,
            messages: vec![
                serde_json::json!({"role": "system", "content": "You are helpful"}),
                serde_json::json!({"role": "user", "content": "Hello"}),
            ],
            tools: vec![serde_json::json!({"type": "function", "function": {"name": "test_tool"}})],
        }),
    }
}

fn make_llm_response_event(trace: &str, round: usize) -> ConversationEvent {
    ConversationEvent {
        event_type: EventType::LLMResponse,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::LLMResponse(LLMResponseEventData {
            round,
            duration_ms: 1500,
            content: "Hello!".to_string(),
            tool_calls_count: 0,
            finish_reason: "stop".to_string(),
            tool_calls: vec![],
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cached_tokens: None,
            raw_request_body: None,
            raw_response_body: None,
        }),
    }
}

fn make_tool_call_event(trace: &str, round: usize, tool: &str, success: bool) -> ConversationEvent {
    ConversationEvent {
        event_type: EventType::ToolCall,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::ToolCall(ToolCallEventData {
            tool_name: tool.to_string(),
            success,
            duration_ms: 100,
            error: if success {
                String::new()
            } else {
                "error".to_string()
            },
            llm_round: round,
            arguments: String::new(),
            result: String::new(),
        }),
    }
}

fn make_end_event(trace: &str, rounds: usize) -> ConversationEvent {
    ConversationEvent {
        event_type: EventType::ConversationEnd,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::ConversationEnd(ConversationEndData {
            session_key: "test:chat1".to_string(),
            channel: "web".to_string(),
            chat_id: "chat1".to_string(),
            total_rounds: rounds,
            total_duration_ms: 3000,
            content: "Final answer.".to_string(),
            is_error: false,
        }),
    }
}

#[test]
fn full_conversation_lifecycle() {
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());

    assert_eq!(observer.name(), "request_logger");

    // Start conversation
    observer.on_event(&make_start_event("trace-1", "Hello"));
    assert_eq!(observer.active_count(), 1);

    // LLM round
    observer.on_event(&make_llm_request_event("trace-1", 1));
    observer.on_event(&make_llm_response_event("trace-1", 1));

    // End conversation
    observer.on_event(&make_end_event("trace-1", 1));
    assert_eq!(observer.active_count(), 0);

    // Verify files were created in the session directory
    let log_dir = tmp.path().join("logs").join("llm");
    assert!(log_dir.exists());

    // There should be a session directory
    let session_dirs: Vec<_> = std::fs::read_dir(&log_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
        .collect();

    // At least one session dir
    assert!(!session_dirs.is_empty());
}

#[test]
fn tool_calls_are_logged_on_end() {
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());

    observer.on_event(&make_start_event("trace-2", "Do something"));

    // Round 1: tool call
    observer.on_event(&make_tool_call_event("trace-2", 1, "calculator", true));
    observer.on_event(&make_tool_call_event("trace-2", 1, "search", false));

    // End
    observer.on_event(&make_end_event("trace-2", 1));
    assert_eq!(observer.active_count(), 0);
}

#[test]
fn disabled_config_does_not_create_session() {
    let config = LoggingConfig {
        enabled: false,
        detail_level: crate::request_logger::DetailLevel::Full,
        log_dir: "logs/llm".to_string(),
        save_raw: false,
    };
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(config, tmp.path());

    observer.on_event(&make_start_event("trace-3", "Hello"));
    assert_eq!(observer.active_count(), 0); // Not tracked when disabled
}

#[test]
fn unknown_trace_ignored() {
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());

    // These events reference a trace that was never started
    observer.on_event(&make_llm_request_event("unknown-trace", 1));
    observer.on_event(&make_llm_response_event("unknown-trace", 1));
    observer.on_event(&make_tool_call_event("unknown-trace", 1, "tool", true));
    observer.on_event(&make_end_event("unknown-trace", 1));

    assert_eq!(observer.active_count(), 0);
}

#[test]
fn multiple_concurrent_conversations() {
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());

    observer.on_event(&make_start_event("trace-a", "Hello A"));
    observer.on_event(&make_start_event("trace-b", "Hello B"));

    assert_eq!(observer.active_count(), 2);

    observer.on_event(&make_end_event("trace-a", 1));
    assert_eq!(observer.active_count(), 1);

    observer.on_event(&make_end_event("trace-b", 1));
    assert_eq!(observer.active_count(), 0);
}

#[test]
fn full_lifecycle_with_tool_calls_and_response() {
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());

    let trace = "trace-full";
    observer.on_event(&make_start_event(trace, "Calculate 2+2"));

    // Round 1: LLM request → response with tool calls
    observer.on_event(&make_llm_request_event(trace, 1));
    observer.on_event(&ConversationEvent {
        event_type: EventType::LLMResponse,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::LLMResponse(LLMResponseEventData {
            round: 1,
            duration_ms: 2000,
            content: "".to_string(),
            tool_calls_count: 2,
            finish_reason: "tool_calls".to_string(),
            tool_calls: vec![
                serde_json::json!({"id": "tc1", "function": {"name": "calculator", "arguments": "{\"expr\": \"2+2\"}"}}),
            ],
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cached_tokens: None,
            raw_request_body: None,
            raw_response_body: None,
        }),
    });

    // Tool call: success
    observer.on_event(&make_tool_call_event(trace, 1, "calculator", true));
    // Tool call: failure
    observer.on_event(&ConversationEvent {
        event_type: EventType::ToolCall,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::ToolCall(ToolCallEventData {
            tool_name: "search".to_string(),
            success: false,
            duration_ms: 500,
            error: "Network timeout".to_string(),
            llm_round: 1,
            arguments: "{\"query\": \"test\"}".to_string(),
            result: "Error: Network timeout".to_string(),
        }),
    });

    // Round 2: LLM request → response
    observer.on_event(&make_llm_request_event(trace, 2));
    observer.on_event(&make_llm_response_event(trace, 2));

    // End conversation with error
    observer.on_event(&ConversationEvent {
        event_type: EventType::ConversationEnd,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::ConversationEnd(ConversationEndData {
            session_key: "test:chat1".to_string(),
            channel: "web".to_string(),
            chat_id: "chat1".to_string(),
            total_rounds: 2,
            total_duration_ms: 5000,
            content: "The answer is 4.".to_string(),
            is_error: false,
        }),
    });

    assert_eq!(observer.active_count(), 0);
}

#[test]
fn conversation_end_with_error_flag() {
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());

    let trace = "trace-err";
    observer.on_event(&make_start_event(trace, "Do something"));

    observer.on_event(&ConversationEvent {
        event_type: EventType::ConversationEnd,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::ConversationEnd(ConversationEndData {
            session_key: "test:chat1".to_string(),
            channel: "web".to_string(),
            chat_id: "chat1".to_string(),
            total_rounds: 1,
            total_duration_ms: 1000,
            content: "Error: something went wrong".to_string(),
            is_error: true,
        }),
    });

    assert_eq!(observer.active_count(), 0);
}

#[test]
fn llm_response_with_tool_call_details() {
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());

    let trace = "trace-tc";
    observer.on_event(&make_start_event(trace, "Search for info"));
    observer.on_event(&make_llm_request_event(trace, 1));

    // Response with tool calls
    observer.on_event(&ConversationEvent {
        event_type: EventType::LLMResponse,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::LLMResponse(LLMResponseEventData {
            round: 1,
            duration_ms: 3000,
            content: "Let me search for that.".to_string(),
            tool_calls_count: 1,
            finish_reason: "tool_calls".to_string(),
            tool_calls: vec![serde_json::json!({
                "id": "call_123",
                "type": "function",
                "function": {
                    "name": "web_search",
                    "arguments": "{\"query\": \"test query\"}"
                }
            })],
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cached_tokens: None,
            raw_request_body: None,
            raw_response_body: None,
        }),
    });

    observer.on_event(&make_end_event(trace, 1));
    assert_eq!(observer.active_count(), 0);
}

#[test]
fn tool_call_with_arguments_and_result() {
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());

    let trace = "trace-args";
    observer.on_event(&make_start_event(trace, "List files"));
    observer.on_event(&make_llm_request_event(trace, 1));
    observer.on_event(&make_llm_response_event(trace, 1));

    // Tool call with full data
    observer.on_event(&ConversationEvent {
        event_type: EventType::ToolCall,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::ToolCall(ToolCallEventData {
            tool_name: "list_dir".to_string(),
            success: true,
            duration_ms: 50,
            error: String::new(),
            llm_round: 1,
            arguments: "{\"path\": \"/tmp\"}".to_string(),
            result: "file1.txt\nfile2.txt".to_string(),
        }),
    });

    observer.on_event(&make_end_event(trace, 1));
    assert_eq!(observer.active_count(), 0);
}

// ===========================================================================
// Coverage gap tests — convert_event, save_raw mode, zero-duration fallback,
// and the Observer trait impl.
// ===========================================================================

use std::collections::HashMap;
use std::time::Duration;

fn src_event(
    event_type: nemesis_observer::EventType,
    trace: &str,
    data: nemesis_observer::EventData,
) -> nemesis_observer::ConversationEvent {
    nemesis_observer::ConversationEvent {
        event_type,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data,
    }
}

#[test]
fn convert_event_conversation_start() {
    let src = src_event(
        nemesis_observer::EventType::ConversationStart,
        "t",
        nemesis_observer::EventData::ConversationStart(nemesis_observer::ConversationStartData {
            session_key: "s:k".to_string(),
            channel: "web".to_string(),
            chat_id: "chat1".to_string(),
            sender_id: "u1".to_string(),
            content: "hi".to_string(),
        }),
    );
    let e = convert_event(&src).expect("start should convert");
    assert_eq!(e.event_type, EventType::ConversationStart);
    match e.data {
        EventData::ConversationStart(d) => {
            assert_eq!(d.channel, "web");
            assert_eq!(d.content, "hi");
        }
        _ => panic!("expected ConversationStart"),
    }
}

#[test]
fn convert_event_conversation_end_with_and_without_error() {
    let mut src = src_event(
        nemesis_observer::EventType::ConversationEnd,
        "t",
        nemesis_observer::EventData::ConversationEnd(nemesis_observer::ConversationEndData {
            session_key: "s".to_string(),
            channel: "web".to_string(),
            chat_id: "c".to_string(),
            total_rounds: 3,
            total_duration: Duration::from_millis(2500),
            content: "done".to_string(),
            error: None,
        }),
    );

    // Without error.
    let e = convert_event(&src).expect("end should convert");
    assert_eq!(e.event_type, EventType::ConversationEnd);
    match e.data {
        EventData::ConversationEnd(ref d) => {
            assert_eq!(d.total_rounds, 3);
            assert_eq!(d.total_duration_ms, 2500);
            assert!(!d.is_error);
        }
        _ => panic!("expected ConversationEnd"),
    }

    // With error → is_error true.
    if let nemesis_observer::EventData::ConversationEnd(ref mut d) = src.data {
        d.error = Some("boom".to_string());
    }
    let e2 = convert_event(&src).expect("end should convert");
    match e2.data {
        EventData::ConversationEnd(d) => assert!(d.is_error),
        _ => panic!("expected ConversationEnd"),
    }
}

#[test]
fn convert_event_llm_request() {
    let src = src_event(
        nemesis_observer::EventType::LlmRequest,
        "t",
        nemesis_observer::EventData::LlmRequest(nemesis_observer::LlmRequestData {
            round: 2,
            model: "gpt".to_string(),
            provider_name: "openai".to_string(),
            api_key: "k".to_string(),
            api_base: "b".to_string(),
            http_headers: HashMap::new(),
            full_config: None,
            messages: vec![serde_json::json!({"role": "system"})],
            tools: vec![serde_json::json!({"name": "t"})],
            messages_count: 1,
            tools_count: 1,
        }),
    );
    let e = convert_event(&src).expect("request should convert");
    assert_eq!(e.event_type, EventType::LLMRequest);
    match e.data {
        EventData::LLMRequest(d) => {
            assert_eq!(d.round, 2);
            assert_eq!(d.model, "gpt");
            assert_eq!(d.messages_count, 1);
            assert_eq!(d.tools_count, 1);
        }
        _ => panic!("expected LLMRequest"),
    }
}

#[test]
fn convert_event_llm_response_with_usage() {
    let src = src_event(
        nemesis_observer::EventType::LlmResponse,
        "t",
        nemesis_observer::EventData::LlmResponse(nemesis_observer::LlmResponseData {
            round: 1,
            duration: Duration::from_millis(500),
            content: "answer".to_string(),
            tool_calls: vec![],
            tool_calls_count: 0,
            usage: Some(nemesis_observer::UsageInfo {
                prompt_tokens: 10,
                completion_tokens: 5,
                total_tokens: 15,
                cached_tokens: Some(3),
                cache_creation_tokens: None,
                cache_read_tokens: None,
            }),
            finish_reason: Some("stop".to_string()),
            raw_request_body: None,
            raw_response_body: None,
        }),
    );
    let e = convert_event(&src).expect("response should convert");
    assert_eq!(e.event_type, EventType::LLMResponse);
    match e.data {
        EventData::LLMResponse(d) => {
            assert_eq!(d.duration_ms, 500);
            assert_eq!(d.finish_reason, "stop");
            assert_eq!(d.total_tokens, 15);
            assert_eq!(d.cached_tokens, Some(3));
        }
        _ => panic!("expected LLMResponse"),
    }
}

#[test]
fn convert_event_llm_response_without_usage_uses_defaults() {
    let src = src_event(
        nemesis_observer::EventType::LlmResponse,
        "t",
        nemesis_observer::EventData::LlmResponse(nemesis_observer::LlmResponseData {
            round: 1,
            duration: Duration::from_millis(100),
            content: "x".to_string(),
            tool_calls: vec![],
            tool_calls_count: 0,
            usage: None,
            finish_reason: None,
            raw_request_body: None,
            raw_response_body: None,
        }),
    );
    let e = convert_event(&src).expect("response should convert");
    match e.data {
        EventData::LLMResponse(d) => {
            assert_eq!(d.finish_reason, ""); // unwrap_or_default
            assert_eq!(d.total_tokens, 0); // usage None → 0
            assert_eq!(d.cached_tokens, None);
        }
        _ => panic!("expected LLMResponse"),
    }
}

#[test]
fn convert_event_tool_call() {
    let mut args = HashMap::new();
    args.insert("q".to_string(), serde_json::json!("rust"));
    let src = src_event(
        nemesis_observer::EventType::ToolCall,
        "t",
        nemesis_observer::EventData::ToolCall(nemesis_observer::ToolCallData {
            tool_name: "search".to_string(),
            arguments: args,
            success: false,
            duration: Duration::from_millis(50),
            error: Some("timeout".to_string()),
            llm_round: 1,
            chain_pos: 0,
            result: None,
        }),
    );
    let e = convert_event(&src).expect("tool call should convert");
    assert_eq!(e.event_type, EventType::ToolCall);
    match e.data {
        EventData::ToolCall(d) => {
            assert_eq!(d.tool_name, "search");
            assert!(!d.success);
            assert_eq!(d.error, "timeout");
            assert!(d.arguments.contains("\"q\""));
        }
        _ => panic!("expected ToolCall"),
    }
}

fn raw_config() -> LoggingConfig {
    LoggingConfig {
        enabled: true,
        detail_level: crate::request_logger::DetailLevel::Full,
        log_dir: "logs/llm".to_string(),
        save_raw: true,
    }
}

/// 解析夹具轮目录（v3 批次 3 B6 后夹具键未绑定 → 落 `_no_session`
/// 安全网；兼容直接会话目录旧形态）。
fn resolve_round_dir(log_dir: &Path) -> std::path::PathBuf {
    let first = std::fs::read_dir(log_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
        .map(|e| e.path())
        .expect("session dir exists");
    if first.file_name().is_some_and(|n| n == "_no_session") {
        std::fs::read_dir(&first)
            .unwrap()
            .filter_map(|e| e.ok())
            .find(|e| e.file_type().is_ok_and(|ft| ft.is_dir()))
            .map(|e| e.path())
            .expect("session dir under _no_session")
    } else {
        first
    }
}

/// Collect all filenames inside the (single) session directory under `log_dir`.
fn collect_session_files(log_dir: &Path) -> Vec<String> {
    let session = resolve_round_dir(log_dir);
    std::fs::read_dir(&session)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect()
}

#[test]
fn save_raw_mode_writes_raw_request_and_response_files() {
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(raw_config(), tmp.path());

    observer.on_event(&make_start_event("trace-raw", "hi"));
    observer.on_event(&ConversationEvent {
        event_type: EventType::LLMRequest,
        trace_id: "trace-raw".to_string(),
        timestamp: Local::now(),
        data: EventData::LLMRequest(LLMRequestEventData {
            round: 1,
            model: "gpt-4".to_string(),
            provider_name: "openai".to_string(),
            api_key: "k".to_string(),
            api_base: "b".to_string(),
            messages_count: 1,
            tools_count: 1,
            messages: vec![serde_json::json!({"role": "user", "content": "hi"})],
            tools: vec![serde_json::json!({"name": "t"})],
        }),
    });
    observer.on_event(&ConversationEvent {
        event_type: EventType::LLMResponse,
        trace_id: "trace-raw".to_string(),
        timestamp: Local::now(),
        data: EventData::LLMResponse(LLMResponseEventData {
            round: 1,
            duration_ms: 100,
            content: "ok".to_string(),
            tool_calls_count: 0,
            finish_reason: "stop".to_string(),
            tool_calls: vec![],
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cached_tokens: None,
            raw_request_body: None,
            raw_response_body: Some(r#"{"id":"x"}"#.to_string()),
        }),
    });
    observer.on_event(&make_end_event("trace-raw", 1));

    let log_dir = tmp.path().join("logs").join("llm");
    let names = collect_session_files(&log_dir);
    assert!(
        names.iter().any(|n| n.contains("AI.Request.raw.json")),
        "raw request file missing: {:?}",
        names
    );
    assert!(
        names.iter().any(|n| n.contains("AI.Response.raw.json")),
        "raw response file missing: {:?}",
        names
    );
}

#[test]
fn conversation_end_with_zero_duration_uses_start_time_fallback() {
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());
    observer.on_event(&make_start_event("trace-zero", "hi"));

    observer.on_event(&ConversationEvent {
        event_type: EventType::ConversationEnd,
        trace_id: "trace-zero".to_string(),
        timestamp: Local::now(),
        data: EventData::ConversationEnd(ConversationEndData {
            session_key: "test:chat1".to_string(),
            channel: "web".to_string(),
            chat_id: "chat1".to_string(),
            total_rounds: 1,
            total_duration_ms: 0, // triggers start_time fallback branch
            content: "done".to_string(),
            is_error: false,
        }),
    });
    assert_eq!(observer.active_count(), 0);
}

#[tokio::test]
async fn observer_trait_name_and_dispatch() {
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());

    // Trait impl name() (distinct from the inherent name()).
    assert_eq!(
        nemesis_observer::Observer::name(&observer),
        "request_logger"
    );

    // Dispatch a conversation_start via the Observer trait → convert_event → internal on_event.
    let src = nemesis_observer::ConversationEvent {
        event_type: nemesis_observer::EventType::ConversationStart,
        trace_id: "trait-trace".to_string(),
        timestamp: Local::now(),
        data: nemesis_observer::EventData::ConversationStart(
            nemesis_observer::ConversationStartData {
                session_key: "s:k".to_string(),
                channel: "web".to_string(),
                chat_id: "chat1".to_string(),
                sender_id: "u".to_string(),
                content: "via trait".to_string(),
            },
        ),
    };
    nemesis_observer::Observer::on_event(&observer, src).await;
    assert_eq!(observer.active_count(), 1);

    // End via trait.
    let end = nemesis_observer::ConversationEvent {
        event_type: nemesis_observer::EventType::ConversationEnd,
        trace_id: "trait-trace".to_string(),
        timestamp: Local::now(),
        data: nemesis_observer::EventData::ConversationEnd(nemesis_observer::ConversationEndData {
            session_key: "s:k".to_string(),
            channel: "web".to_string(),
            chat_id: "chat1".to_string(),
            total_rounds: 1,
            total_duration: Duration::from_millis(100),
            content: "y".to_string(),
            error: None,
        }),
    };
    nemesis_observer::Observer::on_event(&observer, end).await;
    assert_eq!(observer.active_count(), 0);
}

// ---: raw 模式失败兜底 envelope、无 name 的 tool_call 过滤 ---

#[test]
fn raw_mode_failure_fallback_writes_error_envelope() {
    // raw 模式下 LLM 失败（raw_response_body=None + finish_reason="error"）
    // 必须合成 failure_fallback envelope 落盘，而不是静默丢掉这一轮。
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(raw_config(), tmp.path());

    observer.on_event(&make_start_event("trace-rawfail", "hi"));
    observer.on_event(&ConversationEvent {
        event_type: EventType::LLMResponse,
        trace_id: "trace-rawfail".to_string(),
        timestamp: Local::now(),
        data: EventData::LLMResponse(LLMResponseEventData {
            round: 1,
            duration_ms: 250,
            content: "Error: provider timeout".to_string(),
            tool_calls_count: 0,
            finish_reason: "error".to_string(),
            tool_calls: vec![],
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cached_tokens: None,
            raw_request_body: None,
            raw_response_body: None, // 失败路径硬编码 None（loop.rs）
        }),
    });
    observer.on_event(&make_end_event("trace-rawfail", 1));

    let log_dir = tmp.path().join("logs").join("llm");
    let session = resolve_round_dir(&log_dir);
    let raw = std::fs::read_dir(&session)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| {
            e.file_name()
                .to_string_lossy()
                .contains("AI.Response.raw.json")
        })
        .expect("failure fallback response file must exist");
    let body = std::fs::read_to_string(raw.path()).unwrap();
    assert!(body.contains("failure_fallback"), "body: {body}");
    assert!(body.contains("provider timeout"), "body: {body}");
}

#[test]
fn llm_response_skips_tool_calls_without_name() {
    // markdown 模式：缺 name 的 tool_call 条目必须整条过滤（连 arguments 都不写）。
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());

    observer.on_event(&make_start_event("trace-noname", "hi"));
    observer.on_event(&ConversationEvent {
        event_type: EventType::LLMResponse,
        trace_id: "trace-noname".to_string(),
        timestamp: Local::now(),
        data: EventData::LLMResponse(LLMResponseEventData {
            round: 1,
            duration_ms: 100,
            content: "calling tools".to_string(),
            tool_calls_count: 2,
            finish_reason: "tool_calls".to_string(),
            tool_calls: vec![
                // 无 name（顶层和 function.name 都缺）→ 应被过滤
                serde_json::json!({
                    "id": "tc_anon",
                    "arguments": "{\"poison_marker\": true}"
                }),
                // 正常带 name → 保留
                serde_json::json!({
                    "id": "tc_ok",
                    "function": {"name": "web_search", "arguments": "{\"q\": \"rust\"}"}
                }),
            ],
            prompt_tokens: 0,
            completion_tokens: 0,
            total_tokens: 0,
            cached_tokens: None,
            raw_request_body: None,
            raw_response_body: None,
        }),
    });
    observer.on_event(&make_end_event("trace-noname", 1));

    let log_dir = tmp.path().join("logs").join("llm");
    let session = resolve_round_dir(&log_dir);
    let resp = std::fs::read_dir(&session)
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().ends_with(".AI.Response.md"))
        .expect("response md exists");
    let md = std::fs::read_to_string(resp.path()).unwrap();
    assert!(md.contains("web_search"), "valid call kept: {md}");
    assert!(
        !md.contains("poison_marker"),
        "nameless call must be filtered entirely: {md}"
    );
}

/// 压缩杂务目录隔离（BUG-3）回归锁：sender_id="summarizer"
/// 的 observer 事件落 `{秒.微秒}_{rand}_aux` 尾缀会话目录（此前照常落
/// `{timestamp}_{rand}` 对话目录——空消息空回复看着像「bot 在跟谁说话」）；
/// 普通用户对话照旧默认命名（带微秒、不带 _aux 尾缀）不受影响。
/// v3 批次 3（B6）后夹具键未绑定 → 落 `_no_session` 安全网，断言随之
/// 深一层（安全网目录内找会话目录）。
#[test]
fn summarizer_events_land_in_aux_tagged_dir() {
    let tmp = TempDir::new().unwrap();
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());

    let mut ev = make_start_event("aux-trace", "");
    if let EventData::ConversationStart(ref mut d) = ev.data {
        d.sender_id = "summarizer".to_string();
    }
    observer.on_event(&ev);

    let net = tmp.path().join("logs").join("llm").join("_no_session");
    let entries: Vec<String> = std::fs::read_dir(&net)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries.len(), 1, "恰一个会话目录: {entries:?}");
    assert!(
        entries[0].ends_with("_aux"),
        "summarizer 会话目录应带 _aux 尾缀: {entries:?}"
    );

    // 对照：普通用户对话照旧默认命名（时间戳段带微秒、不带 _aux 尾缀）。
    let tmp2 = TempDir::new().unwrap();
    let observer2 = RequestLoggerObserver::new(test_config(), tmp2.path());
    observer2.on_event(&make_start_event("user-trace", "hello"));
    let net2 = tmp2.path().join("logs").join("llm").join("_no_session");
    let entries2: Vec<String> = std::fs::read_dir(&net2)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries2.len(), 1, "恰一个会话目录: {entries2:?}");
    assert!(
        !entries2[0].ends_with("_aux"),
        "普通对话不受影响: {entries2:?}"
    );
    let ts_part = entries2[0].split('_').nth(1).unwrap_or_default();
    assert!(
        ts_part.contains('.'),
        "常规目录时间戳段应带微秒: {entries2:?}"
    );
}

// ===========================================================================
// v3 批次 3（B6）：报文路由三臂测试——可解析键 → 会话 home/llm/；
// 未绑定/不分配键 → `_no_session` 安全网（尾缀 = 会话键消毒段）；
// in-session 杂务尾缀（_aux/_subagent）。test_home 重定向保护内的
// Some 臂真实落盘断言（nemesisbot 侧测试无此机制，只测 None 臂）。
// ===========================================================================

fn unique_llm_key(prefix: &str) -> String {
    format!("test:reqlog:{prefix}:{}", uuid::Uuid::new_v4().simple())
}

/// 带自定义会话键/发送者的 start 事件夹具。
fn make_start_event_with(
    trace: &str,
    session_key: &str,
    sender_id: &str,
    content: &str,
) -> ConversationEvent {
    ConversationEvent {
        event_type: EventType::ConversationStart,
        trace_id: trace.to_string(),
        timestamp: Local::now(),
        data: EventData::ConversationStart(ConversationStartData {
            session_key: session_key.to_string(),
            channel: "web".to_string(),
            chat_id: "chat1".to_string(),
            sender_id: sender_id.to_string(),
            content: content.to_string(),
        }),
    }
}

fn dir_names(dir: &std::path::Path) -> Vec<String> {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect()
}

#[test]
fn resolvable_key_routes_llm_logs_into_session_home() {
    crate::test_home::ensure_redirected();
    let key = unique_llm_key("routed");
    // 写位分配点铸 home（与 B 端集群 observer 同语义）；workspace 从
    // home 四层 parent 推导（home = ws/agents/{type}/{id}/home）。
    let home = crate::session_home::get_or_create_session_home(&key).expect("新分配档键必须进树");
    let workspace = home
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .expect("home 层级 = ws/agents/{type}/{id}/home")
        .to_path_buf();

    let observer = RequestLoggerObserver::new(test_config(), &workspace);
    observer.on_event(&make_start_event_with(
        "route-trace",
        &key,
        "user1",
        "归属会话的报文",
    ));

    // 报文落会话 home/llm/（读侧解析，零铸 home 副作用）。
    let llm_dir = home.join("llm");
    assert!(llm_dir.exists(), "home/llm/ 应存在: {}", llm_dir.display());
    let rounds = dir_names(&llm_dir);
    assert_eq!(rounds.len(), 1, "恰一轮目录: {rounds:?}");
    assert!(
        !rounds[0].ends_with("_aux") && !rounds[0].ends_with("_subagent"),
        "普通轮目录默认时间戳命名: {rounds:?}"
    );
}

#[test]
fn summarizer_sender_routes_aux_round_into_session_home() {
    crate::test_home::ensure_redirected();
    let key = unique_llm_key("aux");
    let home = crate::session_home::get_or_create_session_home(&key).expect("新分配档键必须进树");
    let workspace = home
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .expect("home 层级")
        .to_path_buf();

    let observer = RequestLoggerObserver::new(test_config(), &workspace);
    observer.on_event(&make_start_event_with("aux-trace", &key, "summarizer", ""));

    let rounds = dir_names(&home.join("llm"));
    assert_eq!(rounds.len(), 1, "恰一轮目录: {rounds:?}");
    assert!(
        rounds[0].ends_with("_aux"),
        "压缩杂务轮目录应带 _aux 尾缀: {rounds:?}"
    );
}

#[test]
fn subagent_sender_routes_subagent_round_into_session_home() {
    crate::test_home::ensure_redirected();
    let key = unique_llm_key("sub");
    let home = crate::session_home::get_or_create_session_home(&key).expect("新分配档键必须进树");
    let workspace = home
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .expect("home 层级")
        .to_path_buf();

    let observer = RequestLoggerObserver::new(test_config(), &workspace);
    observer.on_event(&make_start_event_with(
        "sub-trace",
        &key,
        "subagent",
        "子代理报文",
    ));

    let rounds = dir_names(&home.join("llm"));
    assert_eq!(rounds.len(), 1, "恰一轮目录: {rounds:?}");
    assert!(
        rounds[0].ends_with("_subagent"),
        "子代理轮目录应带 _subagent 尾缀: {rounds:?}"
    );
}

#[test]
fn unassigned_kind_key_routes_to_no_session_safety_net() {
    // 不分配档（workflow: 前缀）→ resolve_llm_log_dir 恒 None → 安全网，
    // 尾缀 = 会话键消毒段（来源一眼可辨）。零 IO 侧副作用断言：
    // 观察路径不许为归因键铸 home（workspace 下无 agents/ 树）。
    let tmp = TempDir::new().unwrap();
    let key = format!("workflow:node-{}", uuid::Uuid::new_v4().simple());
    let observer = RequestLoggerObserver::new(test_config(), tmp.path());
    observer.on_event(&make_start_event_with("net-trace", &key, "user1", "hello"));

    let net = tmp.path().join("logs").join("llm").join("_no_session");
    assert!(net.exists(), "安全网目录应存在");
    let sanitized = nemesis_utils::sanitize::sanitize_path_segment(&key);
    let rounds = dir_names(&net);
    assert_eq!(rounds.len(), 1, "恰一轮目录: {rounds:?}");
    assert!(
        rounds[0].ends_with(&format!("_{sanitized}")),
        "安全网轮目录尾缀应为会话键消毒段: {rounds:?} (want _{sanitized})"
    );
    assert!(
        !tmp.path().join("agents").exists(),
        "读侧解析零副作用：观察路径不得铸 home"
    );
}
