//! Additional tests for http_provider.rs focusing on uncovered code paths.
//!
//! Uses wiremock to test actual HTTP request/response handling, including:
//! - Request body construction (URL, headers, JSON body)
//! - Response parsing (success, partial, malformed JSON)
//! - Streaming SSE parsing (content, tool calls, reasoning, [DONE])
//! - Error mapping (4xx, 5xx, malformed body)
//! - Authentication header construction (Bearer token + custom headers)
//! - Model name normalization edge cases
//! - Tool call accumulation in streaming
//! - extract_usage() helper for various provider formats

use super::*;
use std::collections::HashMap;
use wiremock::matchers::{body_string_contains, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// ---------------------------------------------------------------------------
// Helper: minimal user message
// ---------------------------------------------------------------------------

fn user_message(content: &str) -> Message {
    Message {
        role: "user".to_string(),
        content: content.into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }
}

fn basic_config(base_url: String) -> HttpProviderConfig {
    HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url,
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 10,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    }
}

// ---------------------------------------------------------------------------
// Tests for extract_usage() helper
// ---------------------------------------------------------------------------

#[test]
fn test_extract_usage_deepseek_with_hit_and_miss() {
    let usage_json = serde_json::json!({
        "prompt_tokens": 100,
        "completion_tokens": 50,
        "total_tokens": 150,
        "prompt_cache_hit_tokens": 30,
        "prompt_cache_miss_tokens": 70
    });
    let usage = extract_usage(&usage_json);
    // 归一：prompt = 100-30 = 70 纯输入；miss 段是普通输入，不进 creation。
    assert_eq!(usage.prompt_tokens, 70);
    assert_eq!(usage.cached_tokens, Some(30));
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.cache_read_tokens, Some(30));
}

#[test]
fn test_extract_usage_deepseek_hit_only() {
    let usage_json = serde_json::json!({
        "prompt_tokens": 100,
        "completion_tokens": 50,
        "total_tokens": 150,
        "prompt_cache_hit_tokens": 40
    });
    let usage = extract_usage(&usage_json);
    assert_eq!(usage.prompt_tokens, 60);
    assert_eq!(usage.cached_tokens, Some(40));
    assert_eq!(usage.cache_read_tokens, Some(40));
    assert_eq!(usage.cache_creation_tokens, None);
}

#[test]
fn test_extract_usage_openai_with_negative_miss() {
    // cached > prompt_tokens：prompt 钳 0（异常报数不产生负纯输入）
    let usage_json = serde_json::json!({
        "prompt_tokens": 5,
        "completion_tokens": 1,
        "total_tokens": 6,
        "prompt_tokens_details": {
            "cached_tokens": 10
        }
    });
    let usage = extract_usage(&usage_json);
    assert_eq!(usage.prompt_tokens, 0);
    // cached 同步钳到 prompt_raw，保持 plain(0) + cache_read(5) = wire 总量(5)。
    assert_eq!(usage.cached_tokens, Some(5));
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.cache_read_tokens, Some(5));
}

#[test]
fn test_extract_usage_anthropic_creation_only() {
    let usage_json = serde_json::json!({
        "prompt_tokens": 100,
        "completion_tokens": 50,
        "total_tokens": 150,
        "cache_creation_input_tokens": 20
    });
    let usage = extract_usage(&usage_json);
    assert_eq!(usage.cached_tokens, None);
    assert_eq!(usage.cache_creation_tokens, Some(20));
    assert_eq!(usage.cache_read_tokens, None);
}

#[test]
fn test_extract_usage_anthropic_read_only() {
    let usage_json = serde_json::json!({
        "prompt_tokens": 100,
        "completion_tokens": 50,
        "total_tokens": 150,
        "cache_read_input_tokens": 15
    });
    let usage = extract_usage(&usage_json);
    assert_eq!(usage.cached_tokens, None);
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.cache_read_tokens, Some(15));
}

#[test]
fn test_extract_usage_anthropic_both() {
    let usage_json = serde_json::json!({
        "prompt_tokens": 100,
        "completion_tokens": 50,
        "total_tokens": 150,
        "cache_creation_input_tokens": 25,
        "cache_read_input_tokens": 35
    });
    let usage = extract_usage(&usage_json);
    assert_eq!(usage.cache_creation_tokens, Some(25));
    assert_eq!(usage.cache_read_tokens, Some(35));
}

#[test]
fn test_extract_usage_anthropic_negative_cache_tokens_clamped() {
    // BUG-20261203-004：anthropic 臂 cache 双键负报数钳 0。
    let usage_json = serde_json::json!({
        "prompt_tokens": 100,
        "completion_tokens": 50,
        "total_tokens": 150,
        "cache_creation_input_tokens": -7,
        "cache_read_input_tokens": -3
    });
    let usage = extract_usage(&usage_json);
    assert_eq!(usage.cached_tokens, None);
    assert_eq!(usage.cache_creation_tokens, Some(0));
    assert_eq!(usage.cache_read_tokens, Some(0));
}

#[test]
fn test_extract_usage_no_cache_info() {
    let usage_json = serde_json::json!({
        "prompt_tokens": 10,
        "completion_tokens": 5,
        "total_tokens": 15
    });
    let usage = extract_usage(&usage_json);
    assert_eq!(usage.cached_tokens, None);
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.cache_read_tokens, None);
}

#[test]
fn test_extract_usage_null_cached_tokens() {
    let usage_json = serde_json::json!({
        "prompt_tokens": 10,
        "completion_tokens": 5,
        "total_tokens": 15,
        "prompt_tokens_details": {
            "cached_tokens": null
        }
    });
    let usage = extract_usage(&usage_json);
    assert_eq!(usage.cached_tokens, None);
}

#[test]
fn test_extract_usage_reasoning_tokens_b74() {
    // B74：completion_tokens_details.reasoning_tokens 透传（completion 子集，
    // 非加法项——缺报 None 与 0 真零可区分）。
    let usage_json = serde_json::json!({
        "prompt_tokens": 100,
        "completion_tokens": 50,
        "total_tokens": 150,
        "completion_tokens_details": {
            "reasoning_tokens": 32
        }
    });
    let usage = extract_usage(&usage_json);
    assert_eq!(usage.reasoning_tokens, Some(32));
    assert_eq!(usage.completion_tokens, 50);
}

#[test]
fn test_extract_usage_reasoning_tokens_absent_and_negative() {
    // 缺 completion_tokens_details → None（未上报，非真零）；
    // 负报数钳 0（敌意报数不流入账本，与 cache 同族纪律）。
    let absent = extract_usage(&serde_json::json!({
        "prompt_tokens": 10,
        "completion_tokens": 5,
        "total_tokens": 15
    }));
    assert_eq!(absent.reasoning_tokens, None);

    let negative = extract_usage(&serde_json::json!({
        "prompt_tokens": 10,
        "completion_tokens": 5,
        "total_tokens": 15,
        "completion_tokens_details": {"reasoning_tokens": -7}
    }));
    assert_eq!(negative.reasoning_tokens, Some(0));
}

// ---------------------------------------------------------------------------
// HTTP chat() success/error path tests with wiremock
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_chat_success_basic_response() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let response_body = serde_json::json!({
        "id": "chatcmpl-123",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "Hello, world!"
            },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 5,
            "completion_tokens": 3,
            "total_tokens": 8
        }
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .expect("chat should succeed");

    assert_eq!(result.content, "Hello, world!");
    assert_eq!(result.finish_reason, "stop");
    assert_eq!(result.usage.as_ref().unwrap().prompt_tokens, 5);
    assert_eq!(result.usage.as_ref().unwrap().completion_tokens, 3);
    assert!(result.tool_calls.is_empty());
}

#[tokio::test]
async fn test_chat_success_with_reasoning_content() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let response_body = serde_json::json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "Answer",
                "reasoning_content": "thinking..."
            },
            "finish_reason": "stop"
        }]
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap();

    assert_eq!(result.content, "Answer");
    assert_eq!(result.reasoning_content.as_deref(), Some("thinking..."));
}

#[tokio::test]
async fn test_chat_success_with_tool_calls() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let response_body = serde_json::json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call_abc",
                    "type": "function",
                    "function": {
                        "name": "get_weather",
                        "arguments": "{\"location\":\"SF\"}"
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }]
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(&server)
        .await;

    let result = provider
        .chat(
            &[user_message("weather?")],
            &[],
            "gpt-4",
            &ChatOptions::default(),
        )
        .await
        .unwrap();

    assert_eq!(result.finish_reason, "tool_calls");
    assert_eq!(result.tool_calls.len(), 1);
    let tc = &result.tool_calls[0];
    assert_eq!(tc.id, "call_abc");
    assert_eq!(tc.call_type.as_deref(), Some("function"));
    assert_eq!(tc.function.as_ref().unwrap().name, "get_weather");
    assert_eq!(
        tc.function.as_ref().unwrap().arguments,
        "{\"location\":\"SF\"}"
    );
}

#[tokio::test]
async fn test_chat_tool_calls_filtered_when_id_or_function_missing() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    // The filter_map uses `?` on id/function.name/function.arguments — so any
    // entry missing these fields gets filtered out. Entries with empty-string
    // values still pass (Some("") is Some).
    let response_body = serde_json::json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "skipped",
                "tool_calls": [
                    { "function": {} },
                    { "id": "x", "function": { "arguments": "{}" } },
                    { "id": "valid", "type": "function",
                      "function": { "name": "ok", "arguments": "{}" } }
                ]
            },
            "finish_reason": "tool_calls"
        }]
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap();

    // First (no id), second (no function.name), third (full) -> third only passes filter
    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(result.tool_calls[0].id, "valid");
    assert_eq!(result.tool_calls[0].function.as_ref().unwrap().name, "ok");
}

#[tokio::test]
async fn test_chat_finish_reason_defaults_to_stop() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let response_body = serde_json::json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "Hi"
            }
            // finish_reason missing
        }]
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap();

    assert_eq!(result.finish_reason, "stop");
}

#[tokio::test]
async fn test_chat_no_usage_when_field_absent() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let response_body = serde_json::json!({"choices": [{"message": {"role": "assistant", "content": "x"}, "finish_reason": "stop"}]});

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap();
    assert!(result.usage.is_none());
}

#[tokio::test]
async fn test_chat_content_defaults_to_empty_when_missing() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let response_body = serde_json::json!({"choices": [{"message": {"role": "assistant"}, "finish_reason": "stop"}]});

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap();
    assert_eq!(result.content, "");
}

#[tokio::test]
async fn test_chat_error_401_auth() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(401).set_body_string("invalid api key"))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await;

    match result {
        Err(FailoverError::Auth { status, .. }) => assert_eq!(status, 401),
        other => panic!("Expected Auth error, got: {:?}", other),
    }
}

#[tokio::test]
async fn test_chat_error_403_forbidden() {
    // BUG-20261123-012：HTTP 403 → Forbidden（与 401 Auth 分家——已认证
    // 但被拒，重放必然再拒）。
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(403).set_body_string("forbidden"))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await;
    assert!(matches!(
        result,
        Err(FailoverError::Forbidden { status: 403, .. })
    ));
}

#[tokio::test]
async fn test_chat_error_429_rate_limit() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(429).set_body_string("slow down"))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await;
    assert!(matches!(result, Err(FailoverError::RateLimit { .. })));
}

#[tokio::test]
async fn test_chat_error_402_billing() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(402).set_body_string("payment required"))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await;
    assert!(matches!(result, Err(FailoverError::Billing { .. })));
}

#[tokio::test]
async fn test_chat_error_502_overloaded() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(502).set_body_string("bad gateway"))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await;
    assert!(matches!(result, Err(FailoverError::Overloaded { .. })));
}

#[tokio::test]
async fn test_chat_error_503_overloaded() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(503).set_body_string("unavailable"))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await;
    assert!(matches!(result, Err(FailoverError::Overloaded { .. })));
}

#[tokio::test]
async fn test_chat_error_500_overloaded() {
    // BUG-20261025-83：500 必须归 Overloaded（可重试可轮转）——此前落
    // Unknown 时 fallback 链在主级间歇 500 时永不轮转（文本分类路径与
    // loop 词表同口径判 500 可重试，结构化路径漏对齐）。
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(500).set_body_string("internal error"))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await;
    assert!(matches!(result, Err(FailoverError::Overloaded { .. })));
}

#[tokio::test]
async fn test_chat_error_400_unknown() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(400).set_body_string("bad request"))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await;
    assert!(matches!(result, Err(FailoverError::Unknown { .. })));
}

#[tokio::test]
async fn test_chat_malformed_json_returns_format_error() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not valid json {"))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await;
    assert!(matches!(result, Err(FailoverError::Format { .. })));
}

// ---------------------------------------------------------------------------
// Header / auth construction tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_chat_sends_bearer_auth_header() {
    let server = MockServer::start().await;
    let mut config = basic_config(server.uri());
    config.api_key = "sk-secret-123".to_string();
    let provider = HttpProvider::new(config);

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("Authorization", "Bearer sk-secret-123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
        })))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_chat_sends_custom_headers() {
    let server = MockServer::start().await;
    let mut config = basic_config(server.uri());
    config
        .headers
        .insert("X-Trace-Id".to_string(), "abc-123".to_string());
    let provider = HttpProvider::new(config);

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("X-Trace-Id", "abc-123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
        })))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_chat_sends_content_type_header() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(header("Content-Type", "application/json"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
        })))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_chat_raw_request_and_response_captured() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let response_json = serde_json::json!({
        "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}]
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_json))
        .mount(&server)
        .await;

    let result = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap();

    assert!(result.raw_request_body.is_some());
    assert_eq!(result.raw_request_body.unwrap()["model"], "gpt-4");
    assert!(result.raw_response_body.is_some());
    assert!(result.raw_response_body.unwrap().contains("ok"));
}

// ---------------------------------------------------------------------------
// chat_stream tests with wiremock SSE responses
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_chat_stream_success_content_done() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\", world\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":2,\"total_tokens\":3}}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut received_content = String::new();
    let mut got_usage = false;
    let mut stop_count = 0;
    while let Some(chunk_result) = rx.recv().await {
        match chunk_result {
            Ok(chunk) => {
                received_content.push_str(&chunk.delta);
                if chunk.finish_reason.as_deref() == Some("stop") {
                    stop_count += 1;
                    if let Some(usage) = chunk.usage.as_ref() {
                        got_usage = true;
                        assert_eq!(usage.total_tokens, 3);
                    }
                }
            }
            Err(e) => panic!("unexpected stream error: {:?}", e),
        }
    }
    assert_eq!(received_content, "Hello, world");
    // 终态帧单发（2026-10-13 根修）：finish chunk 即终态，[DONE] 只关闭
    // 通道不再补发第二发合成 stop——二连发会把聚合侧已收的 finish_reason
    // 覆盖掉（覆盖式消费的下游丢 tool_calls，wal_crash 实证）。
    assert_eq!(stop_count, 1);
    assert!(got_usage);
}

/// BUG-20261029-191 红证：SSE 事件块内多行 `data:` 行按规范拼接为单一载荷
/// （W3C SSE；anthropic/codex lane 同语义）。此前逐行独立解析会把按行拆分
/// 发送的 JSON（pretty-print SSE 形态）拆成多个不完整载荷——from_str 失败
/// continue 静默丢全部内容。
#[tokio::test]
async fn test_chat_stream_multiline_data_event_content_survives() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    // 第一个事件的 JSON 按行拆分（3 行 data:）；第二个事件单行正常形态对照。
    let sse_body = concat!(
        "data: {\n",
        "data: \"choices\":[{\"delta\":{\"content\":\"Split\"}}]\n",
        "data: }\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut received_content = String::new();
    while let Some(chunk_result) = rx.recv().await {
        match chunk_result {
            Ok(chunk) => received_content.push_str(&chunk.delta),
            Err(e) => panic!("unexpected stream error: {:?}", e),
        }
    }
    assert_eq!(
        received_content, "Split",
        "multi-line data event content must survive (BUG-20261029-191)"
    );
}

#[tokio::test]
async fn test_chat_stream_done_without_prior_content() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let sse_body = "data: [DONE]\n\n";

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut count = 0;
    while let Some(Ok(chunk)) = rx.recv().await {
        assert!(chunk.delta.is_empty());
        assert_eq!(chunk.finish_reason.as_deref(), Some("stop"));
        count += 1;
    }
    assert_eq!(
        count, 1,
        "[DONE] alone should produce exactly one stop chunk"
    );
}

#[tokio::test]
async fn test_chat_stream_with_reasoning_content() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking step 1. \"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"step 2.\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"final answer\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut final_chunk: Option<StreamChunk> = None;
    while let Some(Ok(chunk)) = rx.recv().await {
        // Track the chunk that has actual content + finish_reason (the API's real finish chunk,
        // before [DONE] synthesizes an empty stop chunk).
        if chunk.finish_reason.is_some() && (!chunk.delta.is_empty() || chunk.usage.is_some()) {
            final_chunk = Some(chunk);
        }
    }
    let final_chunk = final_chunk.expect("should have a finish chunk with content");
    assert_eq!(
        final_chunk.reasoning_content.as_deref(),
        Some("thinking step 1. step 2.")
    );
    assert_eq!(final_chunk.delta, "final answer");
}

#[tokio::test]
async fn test_chat_stream_accumulates_tool_calls() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    // Simulate a streaming tool call split across chunks
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"loc\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"SF\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(
        &[user_message("weather?")],
        &[],
        "gpt-4",
        &ChatOptions::default(),
    );

    let mut got_tool_call_chunk = false;
    while let Some(Ok(chunk)) = rx.recv().await {
        if chunk.finish_reason.as_deref() == Some("tool_calls") {
            assert_eq!(chunk.tool_calls.len(), 1);
            let tc = &chunk.tool_calls[0];
            assert_eq!(tc.id, "call_1");
            assert_eq!(tc.function.as_ref().unwrap().name, "get_weather");
            assert_eq!(tc.function.as_ref().unwrap().arguments, "{\"loc\":\"SF\"}");
            got_tool_call_chunk = true;
        }
    }
    assert!(got_tool_call_chunk);
}

// 2026-10-13 wal_crash 回归钉：TestAIServer 形态的完整 SSE 工具调用序列
// （role chunk → 完整 tool_calls chunk → finish chunk("tool_calls") →
// [DONE]）。修复前 [DONE] 补发第二发 finish_reason="stop" 的合成帧，聚合侧
// 取最后 finish_reason → finished=true + 空文本 → agent 把工具调用轮当空终答
// （degenerate nudge ×3 → give up）。修复后终态帧单发，finish_reason 保真。
#[tokio::test]
async fn test_chat_stream_tool_calls_done_no_stop_clobber() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"content\":\"\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-wal\",\"type\":\"function\",\"function\":{\"name\":\"sleep\",\"arguments\":\"{\\\"seconds\\\":20}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(
        &[user_message("start long task")],
        &[],
        "testai-wal-1.0",
        &ChatOptions::default(),
    );

    let mut final_chunks: Vec<StreamChunk> = Vec::new();
    while let Some(Ok(chunk)) = rx.recv().await {
        if chunk.finish_reason.is_some() {
            final_chunks.push(chunk);
        }
    }
    assert_eq!(
        final_chunks.len(),
        1,
        "final chunk must be emitted exactly once (finish chunk only; [DONE] closes without a duplicate)"
    );
    let final_chunk = &final_chunks[0];
    assert_eq!(final_chunk.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(final_chunk.tool_calls.len(), 1);
    assert_eq!(
        final_chunk.tool_calls[0].function.as_ref().unwrap().name,
        "sleep"
    );
}

// 200-JSON 兼容路径（服务端忽略 stream:true 回完整 JSON）的 tool_calls 保真：
// 此前该路径只取 content、终帧 tool_calls 写死空数组——工具调用模型在此路径
// 被静默丢弃（anthropic 同路径一直保留，此处对齐）。
#[tokio::test]
async fn test_chat_stream_json_wrap_preserves_tool_calls() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let body = serde_json::json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "",
                "tool_calls": [{
                    "id": "call-json",
                    "type": "function",
                    "function": {"name": "sleep", "arguments": "{\"seconds\":20}"}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": {"prompt_tokens": 5, "completion_tokens": 1, "total_tokens": 6}
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(
        &[user_message("start long task")],
        &[],
        "testai-wal-1.0",
        &ChatOptions::default(),
    );

    let mut final_chunk: Option<StreamChunk> = None;
    let mut content = String::new();
    while let Some(Ok(chunk)) = rx.recv().await {
        content.push_str(&chunk.delta);
        if chunk.finish_reason.is_some() {
            final_chunk = Some(chunk);
        }
    }
    let final_chunk = final_chunk.expect("JSON-wrap path must emit a final chunk");
    assert_eq!(final_chunk.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(final_chunk.tool_calls.len(), 1);
    let tc = &final_chunk.tool_calls[0];
    assert_eq!(tc.id, "call-json");
    assert_eq!(tc.function.as_ref().unwrap().name, "sleep");
    assert_eq!(tc.function.as_ref().unwrap().arguments, "{\"seconds\":20}");
}

#[tokio::test]
async fn test_chat_stream_multiple_tool_calls_with_index() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"a\",\"function\":{\"name\":\"tool_a\",\"arguments\":\"{}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"b\",\"function\":{\"name\":\"tool_b\",\"arguments\":\"{}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(
        &[user_message("run two tools")],
        &[],
        "gpt-4",
        &ChatOptions::default(),
    );

    while let Some(Ok(chunk)) = rx.recv().await {
        if chunk.finish_reason.as_deref() == Some("tool_calls") {
            assert_eq!(chunk.tool_calls.len(), 2);
            let names: Vec<&str> = chunk
                .tool_calls
                .iter()
                .map(|tc| tc.function.as_ref().unwrap().name.as_str())
                .collect();
            assert!(names.contains(&"tool_a"));
            assert!(names.contains(&"tool_b"));
            return;
        }
    }
    panic!("never received tool_calls finish chunk");
}

/// BUG-20261025-53 回归锁：多工具调用终态 flush 必须按模型 index 升序
/// （index 序 = 执行顺序语义；非流式路径按 JSON 数组序保留，anthropic lane
/// 用显式 tool_order 同语义）。旧形态用 HashMap 累积 + .iter() 展开——迭代序
/// 不定，多工具调用顺序被打乱（执行乱序且逐次运行不同）。本测试让 6 个
/// index 乱序到达：修复后确定性绿；旧 HashMap 形态下恰好按升序迭代的概率
/// 仅 1/720（近似确定性红）。
#[tokio::test]
async fn test_chat_stream_multiple_tool_calls_flush_in_index_order() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    // 到达顺序故意打乱（5,2,4,0,3,1）：既证「按 index 排序」也证「不按到达序」。
    let arrival = [5usize, 2, 4, 0, 3, 1];
    let mut sse = String::new();
    for &i in &arrival {
        sse.push_str(&format!(
            "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":{i},\"id\":\"id{i}\",\"function\":{{\"name\":\"tool_{i}\",\"arguments\":\"{{}}\"}}}}]}}}}]}}\n\n"
        ));
    }
    sse.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n");
    sse.push_str("data: [DONE]\n\n");

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(
        &[user_message("run six tools")],
        &[],
        "gpt-4",
        &ChatOptions::default(),
    );

    while let Some(Ok(chunk)) = rx.recv().await {
        if chunk.finish_reason.as_deref() == Some("tool_calls") {
            assert_eq!(chunk.tool_calls.len(), 6);
            let names: Vec<&str> = chunk
                .tool_calls
                .iter()
                .map(|tc| tc.function.as_ref().unwrap().name.as_str())
                .collect();
            assert_eq!(
                names,
                ["tool_0", "tool_1", "tool_2", "tool_3", "tool_4", "tool_5"],
                "终态 flush 必须按 index 升序（执行顺序语义）"
            );
            return;
        }
    }
    panic!("never received tool_calls finish chunk");
}

#[tokio::test]
async fn test_chat_stream_http_error_returns_error_chunk() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(429).set_body_string("rate limited"))
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let result = rx.recv().await.expect("should get a message");
    match result {
        Err(FailoverError::RateLimit { .. }) => {}
        other => panic!("Expected RateLimit, got {:?}", other),
    }
}

#[tokio::test]
async fn test_chat_stream_skips_malformed_sse_lines() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let sse_body = concat!(
        "data: not json\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut received = String::new();
    while let Some(Ok(chunk)) = rx.recv().await {
        received.push_str(&chunk.delta);
    }
    assert_eq!(received, "ok");
}

#[tokio::test]
async fn test_chat_stream_skips_empty_delta_chunks() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    // Chunks with empty delta, no finish, no tool calls should not emit
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut count = 0;
    while let Some(Ok(_)) = rx.recv().await {
        count += 1;
    }
    // Should be exactly 2: content chunk + [DONE] stop chunk
    assert_eq!(count, 2);
}

#[tokio::test]
async fn test_chat_stream_ignores_non_data_lines() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let sse_body = concat!(
        ": comment line\n\n",
        "event: ping\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"x\"}}]}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut content = String::new();
    while let Some(Ok(chunk)) = rx.recv().await {
        content.push_str(&chunk.delta);
    }
    assert_eq!(content, "x");
}

#[tokio::test]
async fn test_chat_stream_empty_model_uses_default() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string("data: [DONE]\n\n"),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "", &ChatOptions::default());

    // Should produce a single stop chunk
    let chunk = rx
        .recv()
        .await
        .expect("should get a chunk")
        .expect("should be ok");
    assert_eq!(chunk.finish_reason.as_deref(), Some("stop"));
}

// ---------------------------------------------------------------------------
// Additional normalize_model edge cases
// ---------------------------------------------------------------------------

#[test]
fn test_normalize_model_empty_string() {
    assert_eq!(HttpProvider::normalize_model(""), "");
}

#[test]
fn test_normalize_model_only_slash() {
    // Just a slash should leave empty string after the slash
    assert_eq!(HttpProvider::normalize_model("/"), "");
}

#[test]
fn test_normalize_model_multiple_slashes() {
    // Only the first slash splits off prefix
    assert_eq!(HttpProvider::normalize_model("a/b/c"), "b/c");
}

#[test]
fn test_normalize_model_just_whitespace() {
    assert_eq!(HttpProvider::normalize_model("    "), "");
}

#[test]
fn test_normalize_model_preserves_dashes() {
    assert_eq!(
        HttpProvider::normalize_model("deepseek-r1-distill-qwen"),
        "deepseek-r1-distill-qwen"
    );
}

// ---------------------------------------------------------------------------
// Request body construction edge cases
// ---------------------------------------------------------------------------

#[test]
fn test_build_request_body_no_temperature_for_o_series_only() {
    let provider = HttpProvider::new(basic_config("https://api.test/v1".to_string()));

    // Only o1- and o3- prefixes suppress temperature; gpt-5 does NOT.
    let body = provider.build_request_body(
        &[],
        &[],
        "gpt-5",
        &ChatOptions {
            temperature: Some(0.7),
            ..Default::default()
        },
        false,
    );
    assert_eq!(body["temperature"], 0.7);

    let body2 = provider.build_request_body(
        &[],
        &[],
        "o1-preview",
        &ChatOptions {
            temperature: Some(0.7),
            ..Default::default()
        },
        false,
    );
    assert!(body2.get("temperature").is_none());
}

#[test]
fn test_build_request_body_sets_tool_choice_auto() {
    let provider = HttpProvider::new(basic_config("https://api.test/v1".to_string()));
    let tool = ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "x".to_string(),
            description: "y".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    };

    let body = provider.build_request_body(&[], &[tool], "gpt-4", &ChatOptions::default(), false);
    assert_eq!(body["tool_choice"], "auto");
}

#[test]
fn test_build_request_body_no_tool_choice_without_tools() {
    let provider = HttpProvider::new(basic_config("https://api.test/v1".to_string()));

    let body = provider.build_request_body(&[], &[], "gpt-4", &ChatOptions::default(), false);
    assert!(body.get("tool_choice").is_none());
}

#[test]
fn test_build_request_body_includes_messages() {
    let provider = HttpProvider::new(basic_config("https://api.test/v1".to_string()));
    let messages = vec![
        user_message("hello"),
        Message {
            role: "assistant".to_string(),
            content: "hi there".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ];

    let body = provider.build_request_body(&messages, &[], "gpt-4", &ChatOptions::default(), false);
    let arr = body["messages"].as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["content"], "hello");
    assert_eq!(arr[1]["content"], "hi there");
}

#[test]
fn test_default_timeout_constant() {
    // default_timeout() is used via serde when timeout_secs is absent
    let json = r#"{"name":"x","base_url":"u","api_key":"k"}"#;
    let config: HttpProviderConfig = serde_json::from_str(json).unwrap();
    // P3A 超时对齐（2026-09-12）：lane 统一默认 600s。
    assert_eq!(config.timeout_secs, 600);
}

#[test]
fn test_http_provider_config_timeout_default_when_missing() {
    let json = r#"{"name":"x","base_url":"u","api_key":"k","default_model":"m"}"#;
    let config: HttpProviderConfig = serde_json::from_str(json).unwrap();
    // timeout_secs missing -> serde default applies
    assert_eq!(config.timeout_secs, 600);
    assert_eq!(config.default_model, "m");
    // headers missing -> default empty map
    assert!(config.headers.is_empty());
    // proxy missing -> default None
    assert!(config.proxy.is_none());
    // preserve_prefix missing -> default false
    assert!(!config.preserve_prefix);
}

// ---------------------------------------------------------------------------
// Config deserialization tests
// ---------------------------------------------------------------------------

#[test]
fn test_http_provider_config_deserialize_with_proxy() {
    let json = r#"{
        "name": "p",
        "base_url": "http://x",
        "api_key": "k",
        "proxy": "http://proxy:8080",
        "preserve_prefix": true
    }"#;
    let config: HttpProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.proxy.as_deref(), Some("http://proxy:8080"));
    assert!(config.preserve_prefix);
}

#[test]
fn test_http_provider_config_deserialize_with_headers() {
    let json = r#"{
        "name": "p",
        "base_url": "http://x",
        "api_key": "k",
        "headers": {"X-A": "1", "X-B": "2"}
    }"#;
    let config: HttpProviderConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.headers.len(), 2);
    assert_eq!(config.headers.get("X-A").unwrap(), "1");
}

#[test]
fn test_http_provider_config_proxy_defaults_none() {
    let json = r#"{"name":"x","base_url":"u","api_key":"k"}"#;
    let config: HttpProviderConfig = serde_json::from_str(json).unwrap();
    assert!(config.proxy.is_none());
    assert!(!config.preserve_prefix);
}

#[test]
fn test_http_provider_config_headers_default_empty() {
    let json = r#"{"name":"x","base_url":"u","api_key":"k"}"#;
    let config: HttpProviderConfig = serde_json::from_str(json).unwrap();
    assert!(config.headers.is_empty());
}

// ---------------------------------------------------------------------------
// StreamChunk serialization/deserialization with serde attrs
// ---------------------------------------------------------------------------

#[test]
fn test_stream_chunk_skip_serializing_none() {
    let chunk = StreamChunk {
        delta: "x".to_string(),
        tool_calls: vec![],
        finish_reason: None,
        usage: None,
        reasoning_content: None,
    };
    let json = serde_json::to_string(&chunk).unwrap();
    // None fields should be skipped
    assert!(!json.contains("finish_reason"));
    assert!(!json.contains("usage"));
    assert!(!json.contains("reasoning_content"));
}

#[test]
fn test_stream_chunk_full_roundtrip() {
    let original = StreamChunk {
        delta: "delta text".to_string(),
        tool_calls: vec![ToolCall {
            id: "id1".to_string(),
            call_type: Some("function".to_string()),
            function: Some(FunctionCall {
                name: "fn".to_string(),
                arguments: "{}".to_string(),
            }),
            name: None,
            arguments: None,
        }],
        finish_reason: Some("length".to_string()),
        usage: Some(UsageInfo {
            prompt_tokens: 1,
            completion_tokens: 2,
            total_tokens: 3,
            cached_tokens: Some(4),
            cache_creation_tokens: None,
            cache_read_tokens: Some(4),
            reasoning_tokens: None,
        }),
        reasoning_content: Some("thinking".to_string()),
    };

    let json = serde_json::to_string(&original).unwrap();
    let deserialized: StreamChunk = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.delta, original.delta);
    assert_eq!(deserialized.tool_calls.len(), 1);
    assert_eq!(deserialized.finish_reason, original.finish_reason);
    assert_eq!(deserialized.usage.as_ref().unwrap().total_tokens, 3);
    assert_eq!(deserialized.reasoning_content, original.reasoning_content);
}

// ---------------------------------------------------------------------------
// Tool-call repair integration tests (Phase 1)
// Mock HTTP server returns DSML/JSON-text/XML in content, no tool_calls →
// http_provider.chat() should repair → LLMResponse.tool_calls populated.
// ---------------------------------------------------------------------------

fn tool_def(name: &str) -> ToolDefinition {
    ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: name.to_string(),
            description: "test tool".to_string(),
            parameters: serde_json::json!({"type":"object","properties":{}}),
        },
    }
}

#[tokio::test]
async fn test_repair_dsml_in_chat_response() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    // Server returns DSML in content, NO tool_calls structure, finish_reason=stop.
    let dsml = format!(
        "<{d}tool_calls>\n<{d}invoke name=\"read_file\">\n\
         <{d}parameter name=\"path\" string=\"true\">/tmp/test.rs</{d}parameter>\n\
         </{d}invoke>\n</{d}tool_calls>",
        d = "\u{ff5c}\u{ff5c}DSML\u{ff5c}\u{ff5c}"
    );
    let response_body = serde_json::json!({
        "choices": [{
            "message": { "role": "assistant", "content": dsml },
            "finish_reason": "stop"
        }]
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(&server)
        .await;

    let result = provider
        .chat(
            &[user_message("read the file")],
            &[tool_def("read_file")],
            "deepseek-v4-flash",
            &ChatOptions::default(),
        )
        .await
        .expect("chat should succeed");

    // Repair should have recovered the tool call from DSML content.
    assert_eq!(result.finish_reason, "tool_calls");
    assert_eq!(
        result.tool_calls.len(),
        1,
        "should have 1 repaired tool call"
    );
    assert_eq!(
        result.tool_calls[0].function.as_ref().unwrap().name,
        "read_file"
    );
    let args: serde_json::Value =
        serde_json::from_str(&result.tool_calls[0].function.as_ref().unwrap().arguments).unwrap();
    assert_eq!(args["path"], "/tmp/test.rs");
}

#[tokio::test]
async fn test_repair_json_text_in_chat_response() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let response_body = serde_json::json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "I'll use the tool:\n```json\n[{\"name\": \"grep\", \"arguments\": {\"pattern\": \"TODO\"}}]\n```\ndone"
            },
            "finish_reason": "stop"
        }]
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(&server)
        .await;

    let result = provider
        .chat(
            &[user_message("search")],
            &[tool_def("grep")],
            "deepseek-v4-flash",
            &ChatOptions::default(),
        )
        .await
        .expect("chat should succeed");

    assert_eq!(result.finish_reason, "tool_calls");
    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(result.tool_calls[0].function.as_ref().unwrap().name, "grep");
    let args: serde_json::Value =
        serde_json::from_str(&result.tool_calls[0].function.as_ref().unwrap().arguments).unwrap();
    assert_eq!(args["pattern"], "TODO");
}

#[tokio::test]
async fn test_no_repair_when_standard_tool_calls_present() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    // Standard OpenAI tool_calls → repair should NOT fire (tool_calls already populated).
    let response_body = serde_json::json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": "Let me help",
                "tool_calls": [{
                    "id": "call_abc",
                    "type": "function",
                    "function": {
                        "name": "read_file",
                        "arguments": "{\"path\": \"/real.rs\"}"
                    }
                }]
            },
            "finish_reason": "tool_calls"
        }]
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(&server)
        .await;

    let result = provider
        .chat(
            &[user_message("read")],
            &[tool_def("read_file")],
            "deepseek-v4-flash",
            &ChatOptions::default(),
        )
        .await
        .unwrap();

    // Standard tool_calls preserved as-is (not repaired).
    assert_eq!(result.tool_calls.len(), 1);
    assert_eq!(result.tool_calls[0].id, "call_abc");
    assert_eq!(
        result.tool_calls[0].function.as_ref().unwrap().name,
        "read_file"
    );
}

#[tokio::test]
async fn test_no_repair_when_content_is_plain_text() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let response_body = serde_json::json!({
        "choices": [{
            "message": { "role": "assistant", "content": "Hello! I can help with that." },
            "finish_reason": "stop"
        }]
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(&server)
        .await;

    let result = provider
        .chat(
            &[user_message("hi")],
            &[tool_def("test")],
            "gpt-4",
            &ChatOptions::default(),
        )
        .await
        .unwrap();

    // Plain text → no tool calls, no repair.
    assert!(result.tool_calls.is_empty());
    assert_eq!(result.finish_reason, "stop");
}

// ---------------------------------------------------------------------------
// Retry-After 头 + 流式中断恢复
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_chat_429_with_retry_after_header_populates_error() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "30")
                .set_body_string("rate limited"),
        )
        .mount(&server)
        .await;

    let err = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap_err();
    match err {
        FailoverError::RateLimit { retry_after, .. } => assert_eq!(retry_after, Some(30)),
        other => panic!("expected RateLimit, got {:?}", other),
    }
}

#[tokio::test]
async fn test_chat_stream_429_with_retry_after_header_populates_error() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "45")
                .set_body_string("rate limited"),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());
    let first = rx.recv().await.expect("channel should yield the error");
    match first {
        Err(FailoverError::RateLimit { retry_after, .. }) => assert_eq!(retry_after, Some(45)),
        other => panic!("expected RateLimit error, got {:?}", other),
    }
}

#[tokio::test]
async fn test_chat_stream_eof_without_done_flushes_tool_calls() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    // 半截流：tool_calls 分片累积后连接结束——无 finish_reason、无 [DONE]。
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_eof\",\"function\":{\"name\":\"get_weather\",\"arguments\":\"{\\\"loc\\\":\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\\\"SF\\\"}\"}}]}}]}\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut chunks = Vec::new();
    while let Some(chunk_result) = rx.recv().await {
        chunks.push(chunk_result.expect("EOF flush should not error"));
    }
    assert_eq!(
        chunks.len(),
        1,
        "single synthesized final chunk: {:?}",
        chunks
    );
    let final_chunk = &chunks[0];
    assert_eq!(final_chunk.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(final_chunk.tool_calls.len(), 1);
    let tc = &final_chunk.tool_calls[0];
    assert_eq!(tc.id, "call_eof");
    let func = tc.function.as_ref().expect("function field");
    assert_eq!(func.name, "get_weather");
    assert_eq!(func.arguments, "{\"loc\":\"SF\"}");
}

#[tokio::test]
async fn test_chat_stream_eof_plain_text_synthesizes_stop() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    // 半截流：只有 content delta，无 finish_reason、无 [DONE]。
    let sse_body = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut deltas = String::new();
    let mut finals = 0;
    while let Some(Ok(chunk)) = rx.recv().await {
        deltas.push_str(&chunk.delta);
        if chunk.finish_reason.is_some() {
            finals += 1;
            assert_eq!(chunk.finish_reason.as_deref(), Some("stop"));
        }
    }
    assert_eq!(deltas, "partial");
    assert_eq!(finals, 1, "exactly one synthesized stop chunk");
}

/// BUG-20261113-163 红证：服务端在末事件文本与终结空行之间断流（半截
/// 响应的截断形态——body 末尾无 `\n\n`）时，缓冲里的 pending 事件此前被
/// 静默丢弃（末段正文增量丢失，EOF 合成只补 "stop"）。SSE 规范：EOF 时
/// pending 事件必须派发。修复后 EOF drain 补虚拟终结空行，残余尾经同一
/// 分派体正常发射（delta 不丢），随后 EOF 合成照常补唯一终态。
#[tokio::test]
async fn test_chat_stream_eof_drains_truncated_pending_event() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    // 第二个事件的终结空行缺席（连接在此截断）。
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"keep\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"-tail\"}}]}"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut deltas = String::new();
    let mut finals = 0;
    while let Some(chunk_result) = rx.recv().await {
        match chunk_result {
            Ok(chunk) => {
                deltas.push_str(&chunk.delta);
                if chunk.finish_reason.is_some() {
                    finals += 1;
                    assert_eq!(chunk.finish_reason.as_deref(), Some("stop"));
                }
            }
            Err(e) => panic!("unexpected stream error: {:?}", e),
        }
    }
    assert_eq!(
        deltas, "keep-tail",
        "truncated final event content must be dispatched at EOF (BUG-20261113-163)"
    );
    assert_eq!(finals, 1, "exactly one synthesized stop chunk");
}

/// BUG-20261113-163 红证（usage 变体）：截断发生在 finish 帧文本与终结
/// 空行之间时，真实 finish_reason + usage 此前整帧丢失（EOF 合成的
/// "stop" 不带 usage → 记账缺行）。修复后该帧经 EOF drain 正常派发，
/// finish_emitted 闸随后让 EOF 合成跳过——终态仍单发，usage 到账。
#[tokio::test]
async fn test_chat_stream_eof_drains_truncated_finish_frame_usage_survives() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"body\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":8,\"total_tokens\":15}}"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut deltas = String::new();
    let mut finals = 0;
    let mut usage_total: Option<i64> = None;
    while let Some(chunk_result) = rx.recv().await {
        match chunk_result {
            Ok(chunk) => {
                deltas.push_str(&chunk.delta);
                if chunk.finish_reason.is_some() {
                    finals += 1;
                    if let Some(usage) = chunk.usage.as_ref() {
                        usage_total = Some(usage.total_tokens);
                    }
                }
            }
            Err(e) => panic!("unexpected stream error: {:?}", e),
        }
    }
    assert_eq!(deltas, "body");
    assert_eq!(finals, 1, "finish frame must be the single terminal");
    assert_eq!(
        usage_total,
        Some(15),
        "usage in the truncated finish frame must reach the terminal chunk (BUG-20261113-163)"
    );
}

/// SSE 流中途真读错误（Content-Length 谎报 + 提前关闭连接）→ 诚实
/// connect error（2026-10-13 transport_error 映射），而非旧分类 Format
/// （不可重试、直接放弃整条链）。可重试性锚点从变体（Timeout）移到
/// message 前缀（"connect error"）——llm_error_class 早判把它归 Timeout
/// 类，failover 语义不变。
#[tokio::test]
async fn test_chat_stream_read_error_classified_as_timeout() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut sock, _)) = listener.accept() {
            use std::io::Write;
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 5000\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"par",
            );
            // drop sock → FIN；body 声称 5000 字节实际 ~90 → hyper 中途读错误。
        }
    });

    let provider = HttpProvider::new(basic_config(format!("http://{}", addr)));
    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut got_err: Option<FailoverError> = None;
    while let Some(chunk_result) = rx.recv().await {
        if let Err(e) = chunk_result {
            got_err = Some(e);
            break;
        }
    }
    match got_err {
        Some(FailoverError::Unknown { message, .. }) => {
            assert!(
                message.starts_with("connect error"),
                "read error must map to honest connect error, got: {message}"
            );
            assert!(message.contains("gpt-4"), "model in message: {message}");
        }
        other => panic!("expected Unknown connect error, got {:?}", other),
    }
    // 纪律另一半（2026-10-13 B10 审计补钉）：错误已是终态——Err 之后
    // 不得再出现任何合成 Ok chunk（EOF flush 路径被 return 短路），通道
    // 应直接关闭。二次产物会让聚合侧把错误消费成「部分成功」。
    if let Some(chunk_result) = rx.recv().await {
        panic!(
            "no chunk may follow the terminal stream error, got {:?}",
            chunk_result
        );
    }
    // recv() 返回 None = 所有发送端已 drop 且无二次 chunk = 契约成立。
}

// ---------------------------------------------------------------------------
// include_usage（2026-10-23 R30 根修）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_chat_stream_trailing_usage_chunk_forwarded() {
    // OpenAI include_usage 形态：usage 在终态 finish chunk **之后**的
    // choices:[] 专用 chunk。旧实现既不请求该 flag（body 断言为闸）也把
    // 该 chunk 当噪音丢弃 → stream=yes 模型账本恒按 0 记。修后端到端
    // （stream=yes 走 chat() → collect_stream_response）必须收下 usage。
    let server = MockServer::start().await;

    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"答案\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":5,\"total_tokens\":15}}\n\n",
        "data: [DONE]\n\n"
    );

    // body 断言 = 请求必须带 include_usage（不带则 mock 404 → 诚实报错）。
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("include_usage"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut cfg = basic_config(server.uri());
    cfg.stream_mode = "yes".to_string();
    let provider = HttpProvider::new(cfg);

    let resp = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap();

    assert_eq!(resp.content, "答案");
    assert_eq!(resp.finish_reason, "stop");
    let usage = resp.usage.expect("trailing usage chunk must be captured");
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 5);
    assert_eq!(usage.total_tokens, 15);
}

#[tokio::test]
async fn test_chat_stream_trailing_usage_after_tool_calls() {
    // 工具调用轮 + 终态后 usage chunk：finish_reason 必须保持
    // "tool_calls"（usage chunk 不回写 finish），tool_calls 与 usage 双收。
    let server = MockServer::start().await;

    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"exec\",\"arguments\":\"{\\\"cmd\\\"\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\":\\\"ls\\\"}\"}}]}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":9,\"total_tokens\":16}}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut cfg = basic_config(server.uri());
    cfg.stream_mode = "yes".to_string();
    let provider = HttpProvider::new(cfg);

    let resp = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap();

    assert_eq!(
        resp.finish_reason, "tool_calls",
        "usage chunk 不回写 finish"
    );
    assert_eq!(resp.tool_calls.len(), 1);
    let tc = &resp.tool_calls[0];
    assert_eq!(tc.id, "call-1");
    assert_eq!(
        tc.function.as_ref().unwrap().arguments,
        "{\"cmd\":\"ls\"}",
        "参数片段跨 chunk 拼接不受 usage chunk 影响"
    );
    let usage = resp.usage.expect("usage captured after tool_calls finish");
    assert_eq!(usage.total_tokens, 16);
}

#[tokio::test]
async fn test_chat_stream_usage_chunk_without_choices_key_forwarded() {
    // BUG-20261104-366：兼容端点的 usage 专用 chunk 常省略 choices 键
    //（旧闸只认「choices 在场且为空数组」→ 该形态被当噪音丢弃，stream=yes
    // 账本断粮）。缺失视同空数组，端到端必须收下 usage。
    let server = MockServer::start().await;

    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"答案\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":6,\"total_tokens\":17}}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut cfg = basic_config(server.uri());
    cfg.stream_mode = "yes".to_string();
    let provider = HttpProvider::new(cfg);

    let resp = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap();

    assert_eq!(resp.content, "答案");
    assert_eq!(resp.finish_reason, "stop");
    let usage = resp
        .usage
        .expect("usage chunk without choices key must be captured");
    assert_eq!(usage.prompt_tokens, 11);
    assert_eq!(usage.completion_tokens, 6);
    assert_eq!(usage.total_tokens, 17);
}

#[tokio::test]
async fn test_chat_stream_null_usage_not_fabricated_as_zero_row() {
    // BUG-20261104-366 同族：OpenAI 形态每个 chunk 带 "usage":null（含
    // finish chunk）。端点不支持 include_usage 时旧代码把 null 提取成
    // 0/0/0 行当最终记账（假 0 token 账本）——null 必须视作无 usage。
    let server = MockServer::start().await;

    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":null}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut cfg = basic_config(server.uri());
    cfg.stream_mode = "yes".to_string();
    let provider = HttpProvider::new(cfg);

    let resp = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap();

    assert_eq!(resp.content, "hi");
    assert!(resp.usage.is_none(), "usage:null 不得被伪造为 0/0/0 记账行");
}

#[tokio::test]
async fn test_chat_null_usage_field_not_fabricated_as_zero_row() {
    // BUG-20261104-366 同族（非流式）：body "usage":null → None，不造 0 行。
    let server = MockServer::start().await;

    let response_body = serde_json::json!({
        "choices": [{"message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
        "usage": null
    });

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(response_body))
        .mount(&server)
        .await;

    let provider = HttpProvider::new(basic_config(server.uri()));
    let resp = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap();
    assert_eq!(resp.content, "ok");
    assert!(resp.usage.is_none());
}

// ---------------------------------------------------------------------------
// BUG-20261106-007 回归锁：stream=yes 内部流式化同样跑文本形态工具调用修复
// ---------------------------------------------------------------------------

/// BUG-20261106-007：stream=yes 聚合结果与非流式解析同一出口语义——正文
/// 伪工具调用（白名单内）必须被修复成结构化调用 + finish_reason 强改
/// "tool_calls"（此前修复启发式只在非流式路径跑，同 lane 显式流式键下
/// 小模型的文本发射静默降级成纯文本轮）。
#[tokio::test]
async fn test_chat_stream_yes_text_form_tool_call_repaired() {
    let server = MockServer::start().await;

    let tool_json = r#"[{"name": "exec", "arguments": {"cmd": "ls -la"}}]"#;
    let delta1 = serde_json::json!({
        "choices": [{"delta": {"content": format!("I'll run it now.\n```json\n{tool_json}\n```")}}]
    })
    .to_string();
    let finish = serde_json::json!({
        "choices": [{"delta": {}, "finish_reason": "stop"}]
    })
    .to_string();
    let sse_body = format!("data: {delta1}\n\ndata: {finish}\n\ndata: [DONE]\n\n");

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut cfg = basic_config(server.uri());
    cfg.stream_mode = "yes".to_string();
    let provider = HttpProvider::new(cfg);

    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "exec".to_string(),
            description: String::new(),
            parameters: serde_json::json!({}),
        },
    }];

    let resp = provider
        .chat(
            &[user_message("hi")],
            &tools,
            "gpt-4",
            &ChatOptions::default(),
        )
        .await
        .unwrap();

    assert_eq!(
        resp.finish_reason, "tool_calls",
        "流式路径修复必须强改 finish_reason"
    );
    assert_eq!(resp.tool_calls.len(), 1);
    let tc = &resp.tool_calls[0];
    assert_eq!(tc.function.as_ref().unwrap().name, "exec");
    let args: serde_json::Value =
        serde_json::from_str(&tc.function.as_ref().unwrap().arguments).unwrap();
    assert_eq!(args["cmd"], "ls -la");
}

/// 对照臂：stream=yes 下白名单外的名字照旧滤净（宁可不修复不可误修复，
/// BUG-20261025-16 不变量在流式路径同样成立）。
#[tokio::test]
async fn test_chat_stream_yes_phantom_tool_call_not_repaired() {
    let server = MockServer::start().await;

    let tool_json = r#"{"name": "my-app", "version": "1.0"}"#;
    let delta1 = serde_json::json!({
        "choices": [{"delta": {"content": format!("配置这样写：\n```json\n{tool_json}\n```")}}]
    })
    .to_string();
    let finish = serde_json::json!({
        "choices": [{"delta": {}, "finish_reason": "stop"}]
    })
    .to_string();
    let sse_body = format!("data: {delta1}\n\ndata: {finish}\n\ndata: [DONE]\n\n");

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut cfg = basic_config(server.uri());
    cfg.stream_mode = "yes".to_string();
    let provider = HttpProvider::new(cfg);

    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "exec".to_string(),
            description: String::new(),
            parameters: serde_json::json!({}),
        },
    }];

    let resp = provider
        .chat(
            &[user_message("hi")],
            &tools,
            "gpt-4",
            &ChatOptions::default(),
        )
        .await
        .unwrap();

    assert_eq!(
        resp.finish_reason, "stop",
        "白名单外名字滤净，维持原 finish"
    );
    assert!(
        resp.tool_calls.is_empty(),
        "文档性 JSON 不得在流式路径被劫持成幻影工具调用"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261029-153 回归锁：非流式 200 body 读传输失败 ≠ Format
// ---------------------------------------------------------------------------

/// BUG-20261029-153：非流式 200 响应 body 读取传输失败（连接中途断开）必须
/// 诚实上抛 transport_error（Unknown + "connect error" 前缀，可重试），而非
/// 旧 resp.json() 一步混合传输/解析两类错误伪装 Format（不可重试，fallback
/// 链/轮转直接终止）。可读的坏 JSON 仍走 from_str→Format（应用层），见既有
/// malformed-json 测试——本测只锁传输失败这一族。
#[tokio::test]
async fn test_chat_body_read_error_is_retriable_connect_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut sock, _)) = listener.accept() {
            // 必须先读掉整个请求再 close：Windows 下带未读数据 close 会发
            // RST（把客户端尚未读取的响应头一起冲掉），错误就会在 send()
            // 面前浮现而非 body 读路径——新旧代码在 send() 都映射
            // transport_error，红证区分度归零（实测踩坑）。读完 → 写半截
            // 响应 → drop = 干净 FIN，EOF 落在 Content-Length 中途。
            drain_request(&mut sock);
            use std::io::Write;
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 5000\r\n\r\n{\"choices\":[{\"message\":{\"content\":\"par",
            );
        }
    });

    let provider = HttpProvider::new(basic_config(format!("http://{}", addr)));
    let err = provider
        .chat(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap_err();
    match &err {
        FailoverError::Unknown { message, .. } => {
            assert!(
                message.starts_with("connect error"),
                "body read error must map to honest connect error, got: {message}"
            );
            assert!(message.contains("gpt-4"), "model in message: {message}");
        }
        other => panic!("expected Unknown connect error, got {:?}", other),
    }
    assert!(
        err.is_retriable(),
        "fallback chain must keep rotating on body-read transport failure"
    );
}

/// 读满请求（头 + Content-Length 声明的 body 字节），使 close 成为干净 FIN。
fn drain_request(sock: &mut std::net::TcpStream) {
    use std::io::Read;
    let mut acc = Vec::new();
    let mut buf = [0u8; 1024];
    let header_end = loop {
        match sock.read(&mut buf) {
            Ok(0) | Err(_) => break acc.len(),
            Ok(n) => {
                acc.extend_from_slice(&buf[..n]);
                if let Some(p) = acc.windows(4).position(|w| w == b"\r\n\r\n") {
                    break p + 4;
                }
            }
        }
    };
    let content_len: usize = std::str::from_utf8(&acc[..header_end])
        .ok()
        .and_then(|h| {
            h.to_ascii_lowercase().lines().find_map(|l| {
                l.strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse().ok())
            })
        })
        .unwrap_or(0);
    while acc.len() < header_end + content_len {
        match sock.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => acc.extend_from_slice(&buf[..n]),
        }
    }
}

/// BUG-20261105-026 红证：重复 finish 帧（代理双序列无 [DONE] 分隔形态）
/// 不得发第二终态 chunk——覆盖式消费端（collect_stream_response /
/// llm_bridge::chat_streamed 同契约「出现即覆盖」）已收的 finish_reason 会被
/// 第二发覆盖（首终 "length" 被覆盖成 "stop" 后 length 升档与 usage 缺失
/// 回落判定双双失效；wal_crash 双终态覆盖根因第三形态：[DONE]/EOF 已闸、
/// finish 帧本体此前漏闸）。终态后只认 include_usage 尾帧（choices 空缺 +
/// usage 对象）转发 usage。
#[tokio::test]
async fn test_chat_stream_duplicate_finish_frame_does_not_override_terminal() {
    let server = MockServer::start().await;
    let provider = HttpProvider::new(basic_config(server.uri()));

    // 序列：delta + finish "length"（第一终态）→ 重复 finish "stop"（异常
    // 第二发）→ include_usage 尾帧（choices 缺失 + usage）→ [DONE]。
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial te\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":9,\"total_tokens\":16}}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "gpt-4", &ChatOptions::default());

    let mut finish_frames: Vec<String> = Vec::new();
    let mut content = String::new();
    let mut usage_total: Option<i64> = None;
    while let Some(chunk_result) = rx.recv().await {
        match chunk_result {
            Ok(chunk) => {
                content.push_str(&chunk.delta);
                if let Some(fr) = chunk.finish_reason.as_deref() {
                    finish_frames.push(fr.to_string());
                }
                if let Some(u) = chunk.usage.as_ref() {
                    usage_total = Some(u.total_tokens);
                }
            }
            Err(e) => panic!("unexpected stream error: {:?}", e),
        }
    }
    assert_eq!(content, "partial te");
    // 终态帧恰好一发且首个 finish_reason 幸存（旧形态：第二发把 "length"
    // 覆盖成 "stop"，length 升档静默失效）。
    assert_eq!(finish_frames, vec!["length".to_string()]);
    // include_usage 尾帧照常转发（终态闸不吞 usage）。
    assert_eq!(usage_total, Some(16));
}

// ===========================================================================
// R2099（BUG-20261121-016/017）：usage 敌意数值钳制 + content 数组形态提取
// ===========================================================================

// BUG-20261121-016：服务器可控 i64 负值不许流入计价（BUG-20261119-175
// 饱和加同族）——prompt/completion 负值钳 0，total 缺席/负值以钳后
// prompt+completion 饱和加兜底（落 0 会把真实用量记成零）。
#[test]
fn test_extract_usage_negative_tokens_clamped() {
    let usage_json = serde_json::json!({
        "prompt_tokens": -5,
        "completion_tokens": -3,
        "total_tokens": -8
    });
    let usage = extract_usage(&usage_json);
    assert_eq!(usage.prompt_tokens, 0);
    assert_eq!(usage.completion_tokens, 0);
    assert_eq!(usage.total_tokens, 0, "负 total 不透传，钳后 0+0 兜底");
}

#[test]
fn test_extract_usage_missing_total_falls_back_to_sum() {
    // 部分中继只报两项不报 total——落 0 会把真实用量记成零。
    let usage_json = serde_json::json!({
        "prompt_tokens": 100,
        "completion_tokens": 50
    });
    let usage = extract_usage(&usage_json);
    assert_eq!(usage.prompt_tokens, 100);
    assert_eq!(usage.completion_tokens, 50);
    assert_eq!(usage.total_tokens, 150, "total 缺席 → 饱和加兜底");
}

#[test]
fn test_extract_usage_negative_total_falls_back_to_sum() {
    let usage_json = serde_json::json!({
        "prompt_tokens": 100,
        "completion_tokens": 50,
        "total_tokens": -1
    });
    let usage = extract_usage(&usage_json);
    assert_eq!(usage.total_tokens, 150, "负 total → 饱和加兜底");
}

// BUG-20261121-017：OpenAI wire `message.content` 数组形态（spec 外但部分
// 兼容桥实测存在）——拼接 text 部分而非静默丢成空串。
#[test]
fn test_content_text_from_wire_array_parts_joined() {
    let v = serde_json::json!([
        {"type": "text", "text": "array-form "},
        {"type": "text", "text": "content"},
        {"type": "image_url", "image_url": {"url": "data:image/png;base64,x"}}
    ]);
    assert_eq!(
        content_text_from_wire(&v),
        "array-form \ncontent",
        "text 部分按 to_text 同款 \n 拼接，非 text 部分忽略"
    );
}

#[test]
fn test_content_text_from_wire_string_null_and_other() {
    assert_eq!(content_text_from_wire(&serde_json::json!("plain")), "plain");
    // null 是工具调用-only 响应的合法 wire 形态 → ""。
    assert_eq!(content_text_from_wire(&serde_json::json!(null)), "");
    assert_eq!(content_text_from_wire(&serde_json::json!(123)), "");
    // 缺失键（Value::Null 索引产物）同 null。
    let data = serde_json::json!({});
    assert_eq!(
        content_text_from_wire(&data["choices"][0]["message"]["content"]),
        ""
    );
}

#[tokio::test]
async fn test_chat_array_content_response_not_silently_empty() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{
                "message": {
                    "content": [
                        {"type": "text", "text": "array-form "},
                        {"type": "text", "text": "content"}
                    ]
                },
                "finish_reason": "stop"
            }]
        })))
        .mount(&server)
        .await;

    let provider = HttpProvider::new(basic_config(server.uri()));
    let resp = provider
        .chat(&[user_message("hi")], &[], "m", &ChatOptions::default())
        .await
        .unwrap();
    assert_eq!(
        resp.content, "array-form \ncontent",
        "数组形态 content 必须提取 text 部分，不得静默丢成空回复"
    );
}

// R2099 横向排查（BUG-20261121-017 同族）：流式请求撞「忽略 stream 回
// 完整 JSON」的兼容端点时，合成路径的 content 数组形态同样要提取。
#[tokio::test]
async fn test_chat_stream_json_200_array_content_extracted() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{
                "message": {"content": [
                    {"type": "text", "text": "part-a"},
                    {"type": "text", "text": "part-b"}
                ]},
                "finish_reason": "stop"
            }]
        })))
        .mount(&server)
        .await;

    let provider = HttpProvider::new(basic_config(server.uri()));
    let mut rx = provider.chat_stream(&[user_message("hi")], &[], "m", &ChatOptions::default());
    let mut content = String::new();
    let mut finish: Option<String> = None;
    while let Some(chunk_result) = rx.recv().await {
        match chunk_result {
            Ok(chunk) => {
                content.push_str(&chunk.delta);
                if let Some(fr) = chunk.finish_reason.clone() {
                    finish = Some(fr);
                }
            }
            Err(e) => panic!("unexpected stream error: {:?}", e),
        }
    }
    assert_eq!(
        content, "part-a\npart-b",
        "合成路径数组 content 必须提取 text 部分"
    );
    assert_eq!(finish.as_deref(), Some("stop"));
}
