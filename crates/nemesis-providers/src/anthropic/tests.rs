use super::*;

#[test]
fn test_normalize_base_url() {
    assert_eq!(normalize_base_url(""), DEFAULT_BASE_URL);
    assert_eq!(
        normalize_base_url("https://api.anthropic.com/v1"),
        "https://api.anthropic.com"
    );
    assert_eq!(
        normalize_base_url("https://custom.api.com/"),
        "https://custom.api.com"
    );
    assert_eq!(
        normalize_base_url("  https://api.anthropic.com/v1/  "),
        "https://api.anthropic.com"
    );
}

#[test]
fn test_build_request_body_simple() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: "Hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    assert_eq!(body["model"], "claude-3");
    assert_eq!(body["messages"][0]["role"], "user");
    assert_eq!(body["max_tokens"], 4096);
}

#[test]
fn test_build_request_body_with_system() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![
        Message {
            role: "system".to_string(),
            content: "You are helpful".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "user".to_string(),
            content: "Hi".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ];
    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    assert!(body.get("system").is_some());
    let system = body["system"].as_array().unwrap();
    assert_eq!(system.len(), 1);
    assert_eq!(system[0]["type"], "text");
}

#[test]
fn test_translate_tools() {
    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }),
        },
    }];
    let translated = translate_tools(&tools);
    assert_eq!(translated.len(), 1);
    assert_eq!(translated[0]["name"], "read_file");
    assert_eq!(translated[0]["description"], "Read a file");
    assert!(translated[0].get("input_schema").is_some());
}

#[test]
fn test_parse_response_text_only() {
    let data = serde_json::json!({
        "content": [{"type": "text", "text": "Hello!"}],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 10, "output_tokens": 5}
    });
    let resp = parse_response(&data);
    assert_eq!(resp.content, "Hello!");
    assert_eq!(resp.finish_reason, "stop");
    assert!(resp.tool_calls.is_empty());
    assert_eq!(resp.usage.unwrap().total_tokens, 15);
}

#[test]
fn test_parse_response_tool_use() {
    let data = serde_json::json!({
        "content": [
            {"type": "text", "text": "Using tool"},
            {"type": "tool_use", "id": "tu_123", "name": "read_file", "input": {"path": "/tmp"}}
        ],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 20, "output_tokens": 10}
    });
    let resp = parse_response(&data);
    assert_eq!(resp.content, "Using tool");
    assert_eq!(resp.finish_reason, "tool_calls");
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].id, "tu_123");
    assert_eq!(resp.tool_calls[0].name.as_deref(), Some("read_file"));
}

#[test]
fn test_parse_response_max_tokens() {
    let data = serde_json::json!({
        "content": [{"type": "text", "text": "Truncated"}],
        "stop_reason": "max_tokens",
        "usage": {"input_tokens": 10, "output_tokens": 100}
    });
    let resp = parse_response(&data);
    assert_eq!(resp.finish_reason, "length");
}

#[test]
fn test_anthropic_config_default() {
    let config = AnthropicConfig::default();
    assert_eq!(config.base_url, DEFAULT_BASE_URL);
    assert_eq!(config.default_model, DEFAULT_MODEL);
    // P3A 超时对齐（2026-09-12）：全 lane 统一 600s（原 120s 与超时阶梯口径分裂）。
    assert_eq!(config.timeout_secs, 600);
}

#[test]
fn test_with_token_source_and_base_url() {
    let config = AnthropicConfig::default();
    let ts: Box<dyn Fn() -> Result<String, String> + Send + Sync> =
        Box::new(|| Ok("refreshed-token".to_string()));
    let provider =
        AnthropicProvider::with_token_source_and_base_url(config, ts, "https://custom.api.com/v1/");
    assert_eq!(provider.base_url(), "https://custom.api.com");
    assert!(provider.token_source.is_some());
}

#[test]
fn test_with_token_source_and_base_url_empty() {
    let config = AnthropicConfig::default();
    let ts: Box<dyn Fn() -> Result<String, String> + Send + Sync> =
        Box::new(|| Ok("token".to_string()));
    let provider = AnthropicProvider::with_token_source_and_base_url(config, ts, "");
    // Empty base_url should keep the config default
    assert_eq!(provider.base_url(), DEFAULT_BASE_URL);
}

#[test]
fn test_base_url_method() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    assert_eq!(provider.base_url(), DEFAULT_BASE_URL);
}

// -- Additional tests --

#[test]
fn test_anthropic_config_serialization_roundtrip() {
    let config = AnthropicConfig {
        api_key: "sk-ant-test".into(),
        base_url: "https://custom.api.com".into(),
        default_model: "claude-3-opus".into(),
        timeout_secs: 60,
        proxy: None,
        stream_mode: String::new(),
        cache_breakpoints: false,
    };
    let json = serde_json::to_string(&config).unwrap();
    let back: AnthropicConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(back.api_key, "sk-ant-test");
    assert_eq!(back.base_url, "https://custom.api.com");
    assert_eq!(back.default_model, "claude-3-opus");
    assert_eq!(back.timeout_secs, 60);
}

#[test]
fn test_anthropic_config_deserialization_partial() {
    let json = r#"{"api_key": "sk-ant-test"}"#;
    let config: AnthropicConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.api_key, "sk-ant-test");
    assert_eq!(config.base_url, ""); // serde default = empty string
    assert_eq!(config.default_model, ""); // serde default = empty string
    assert_eq!(config.timeout_secs, 600); // serde default = lane 统一默认
}

#[test]
fn test_normalize_base_url_trailing_slash() {
    assert_eq!(
        normalize_base_url("https://api.anthropic.com/"),
        "https://api.anthropic.com"
    );
    // /v1 gets stripped too
    assert_eq!(
        normalize_base_url("https://api.anthropic.com/v1/"),
        "https://api.anthropic.com"
    );
    assert_eq!(
        normalize_base_url("https://api.anthropic.com/v1"),
        "https://api.anthropic.com"
    );
}

#[test]
fn test_normalize_base_url_no_trailing_slash() {
    assert_eq!(
        normalize_base_url("https://api.anthropic.com"),
        "https://api.anthropic.com"
    );
}

#[test]
fn test_normalize_base_url_empty() {
    assert_eq!(normalize_base_url(""), DEFAULT_BASE_URL);
}

#[test]
fn test_parse_response_no_usage() {
    let data = serde_json::json!({
        "content": [{"type": "text", "text": "Hello!"}],
        "stop_reason": "end_turn"
    });
    let resp = parse_response(&data);
    assert_eq!(resp.content, "Hello!");
    assert!(resp.usage.is_none());
}

#[test]
fn test_parse_response_empty_content() {
    let data = serde_json::json!({
        "content": [],
        "stop_reason": "end_turn",
        "usage": {"input_tokens": 10, "output_tokens": 5}
    });
    let resp = parse_response(&data);
    assert_eq!(resp.content, "");
    assert!(resp.tool_calls.is_empty());
}

#[test]
fn test_parse_response_text_and_tool_use() {
    let data = serde_json::json!({
        "content": [
            {"type": "text", "text": "Let me check"},
            {"type": "tool_use", "id": "tu_1", "name": "search", "input": {"q": "test"}}
        ],
        "stop_reason": "tool_use",
        "usage": {"input_tokens": 15, "output_tokens": 8}
    });
    let resp = parse_response(&data);
    assert_eq!(resp.content, "Let me check");
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.finish_reason, "tool_calls");
    assert_eq!(resp.usage.unwrap().total_tokens, 23);
}

#[test]
fn test_translate_tools_empty() {
    let tools: Vec<ToolDefinition> = vec![];
    let translated = translate_tools(&tools);
    assert!(translated.is_empty());
}

#[test]
fn test_default_constants() {
    assert_eq!(DEFAULT_BASE_URL, "https://api.anthropic.com");
    assert_eq!(DEFAULT_MODEL, "claude-sonnet-4-5-20250929");
}

#[test]
fn test_provider_name() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    assert_eq!(provider.name(), "anthropic");
}

#[test]
fn test_provider_default_model() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    assert_eq!(provider.default_model(), DEFAULT_MODEL);
}

// ---- Additional coverage for edge cases ----

#[test]
fn test_build_request_body_user_with_tool_call_id() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: "file result data".into(),
        tool_calls: vec![],
        tool_call_id: Some("tu_123".to_string()),
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs[0]["role"], "user");
    let content = msgs[0]["content"].as_array().unwrap();
    assert_eq!(content[0]["type"], "tool_result");
    assert_eq!(content[0]["tool_use_id"], "tu_123");
}

#[test]
fn test_build_request_body_tool_with_call_id() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![Message {
        role: "tool".to_string(),
        content: "tool output".into(),
        tool_calls: vec![],
        tool_call_id: Some("tu_456".to_string()),
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs[0]["role"], "user");
    let content = msgs[0]["content"].as_array().unwrap();
    assert_eq!(content[0]["type"], "tool_result");
    assert_eq!(content[0]["tool_use_id"], "tu_456");
}

#[test]
fn test_build_request_body_tool_without_call_id() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![Message {
        role: "tool".to_string(),
        content: "orphan output".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let msgs = body["messages"].as_array().unwrap();
    assert!(msgs.is_empty());
}

#[test]
fn test_build_request_body_unknown_role() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![Message {
        role: "custom_role".to_string(),
        content: "ignored".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let msgs = body["messages"].as_array().unwrap();
    assert!(msgs.is_empty());
}

#[test]
fn test_build_request_body_with_temperature() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let body = provider.build_request_body(
        &[],
        &[],
        "claude-3",
        &ChatOptions {
            temperature: Some(0.5),
            ..Default::default()
        },
    );
    assert_eq!(body["temperature"], 0.5);
}

#[test]
fn test_build_request_body_with_tools() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "test_tool".to_string(),
            description: "A test tool".to_string(),
            parameters: serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}, "required": ["x"]}),
        },
    }];
    let body = provider.build_request_body(&[], &tools, "claude-3", &ChatOptions::default());
    assert!(body.get("tools").is_some());
    let tools_arr = body["tools"].as_array().unwrap();
    assert_eq!(tools_arr.len(), 1);
    assert_eq!(tools_arr[0]["name"], "test_tool");
    assert!(tools_arr[0]["input_schema"].get("required").is_some());
}

#[test]
fn test_translate_tools_non_function_skipped() {
    let tools = vec![ToolDefinition {
        tool_type: "other".to_string(),
        function: ToolFunctionDefinition {
            name: "skipped".to_string(),
            description: "Should be skipped".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];
    let translated = translate_tools(&tools);
    assert!(translated.is_empty());
}

#[test]
fn test_translate_tools_no_description() {
    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "no_desc".to_string(),
            description: String::new(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];
    let translated = translate_tools(&tools);
    assert_eq!(translated.len(), 1);
    assert!(translated[0].get("description").is_none());
}

#[test]
fn test_translate_tools_no_required_field() {
    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "no_req".to_string(),
            description: "No required field".to_string(),
            parameters: serde_json::json!({"type": "object", "properties": {"x": {"type": "string"}}}),
        },
    }];
    let translated = translate_tools(&tools);
    assert_eq!(translated.len(), 1);
    assert!(translated[0]["input_schema"].get("required").is_none());
}

#[test]
fn test_parse_response_tool_use_with_invalid_input() {
    let data = serde_json::json!({
        "content": [
            {"type": "tool_use", "id": "tu_bad", "name": "test", "input": "not an object"}
        ],
        "stop_reason": "tool_use"
    });
    let resp = parse_response(&data);
    assert_eq!(resp.tool_calls.len(), 1);
    // Invalid input should get raw fallback
    assert!(resp.tool_calls[0].arguments.is_some());
    assert!(
        resp.tool_calls[0]
            .arguments
            .as_ref()
            .unwrap()
            .contains_key("raw")
    );
}

#[test]
fn test_parse_response_unknown_block_type() {
    let data = serde_json::json!({
        "content": [
            {"type": "unknown_block", "data": "something"}
        ],
        "stop_reason": "end_turn"
    });
    let resp = parse_response(&data);
    assert_eq!(resp.content, "");
    assert!(resp.tool_calls.is_empty());
}

#[test]
fn test_parse_response_stop_reason_end_turn() {
    let data = serde_json::json!({
        "content": [{"type": "text", "text": "done"}],
        "stop_reason": "end_turn"
    });
    let resp = parse_response(&data);
    assert_eq!(resp.finish_reason, "stop");
}

#[test]
fn test_parse_response_stop_reason_unknown() {
    let data = serde_json::json!({
        "content": [{"type": "text", "text": "done"}],
        "stop_reason": "unknown_reason"
    });
    let resp = parse_response(&data);
    assert_eq!(resp.finish_reason, "stop");
}

#[test]
fn test_parse_response_no_stop_reason() {
    let data = serde_json::json!({
        "content": [{"type": "text", "text": "no stop"}]
    });
    let resp = parse_response(&data);
    assert_eq!(resp.finish_reason, "stop");
}

#[test]
fn test_get_api_key_no_token_source() {
    let provider = AnthropicProvider::new(AnthropicConfig {
        api_key: "direct-key".to_string(),
        ..Default::default()
    });
    assert_eq!(provider.get_api_key().unwrap(), "direct-key");
}

#[test]
fn test_get_api_key_with_token_source() {
    let ts: Box<dyn Fn() -> Result<String, String> + Send + Sync> =
        Box::new(|| Ok("dynamic-key".to_string()));
    let provider = AnthropicProvider::with_token_source(AnthropicConfig::default(), ts);
    assert_eq!(provider.get_api_key().unwrap(), "dynamic-key");
}

#[test]
fn test_get_api_key_with_failing_token_source() {
    let ts: Box<dyn Fn() -> Result<String, String> + Send + Sync> =
        Box::new(|| Err("token refresh failed".to_string()));
    let provider = AnthropicProvider::with_token_source(AnthropicConfig::default(), ts);
    let err = provider.get_api_key().unwrap_err();
    // provider 槽 = lane 名，不是 default_model（BUG-20261102-303 回归锁：
    // 此前误填 default_model——模型名进了 provider 槽，Display 把 auth
    // 失败归因给模型）。
    assert!(
        matches!(err, crate::failover::FailoverError::Auth { ref provider, .. } if provider == "anthropic")
    );
    let msg = format!("{err}");
    assert!(
        msg.contains("anthropic"),
        "display must name the lane: {msg}"
    );
}

#[test]
fn test_normalize_base_url_only_v1() {
    assert_eq!(normalize_base_url("/v1"), DEFAULT_BASE_URL);
    assert_eq!(normalize_base_url("  /v1/  "), DEFAULT_BASE_URL);
}

#[test]
fn test_assistant_with_tool_calls_and_function_fallback() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    // ToolCall with no name field, but has function.name
    let messages = vec![Message {
        role: "assistant".to_string(),
        content: String::new().into(),
        tool_calls: vec![ToolCall {
            id: "tc_1".to_string(),
            call_type: Some("function".to_string()),
            function: Some(FunctionCall {
                name: "search".to_string(),
                arguments: r#"{"q":"test"}"#.to_string(),
            }),
            name: None,      // name is None, should fallback to function.name
            arguments: None, // arguments is None, should produce empty json
        }],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs[0]["role"], "assistant");
    let content = msgs[0]["content"].as_array().unwrap();
    // Empty content should not produce text block, only tool_use block
    assert_eq!(content.len(), 1);
    assert_eq!(content[0]["type"], "tool_use");
    assert_eq!(content[0]["name"], "search"); // from function.name fallback
}

// H4 (half): reasoning effort → thinking budget mapping
#[test]
fn test_effort_anthropic_budget_mapping() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: "Hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let mk = |tier: Option<&str>, max_tokens: Option<i64>| {
        let mut o = ChatOptions::default();
        o.reasoning_effort = tier.map(|t| t.to_string());
        o.max_tokens = max_tokens;
        provider.build_request_body(&messages, &[], "claude-3", &o)
    };
    // Fixed tier→budget map（max_tokens 给足余量——主循环默认底座 64K，
    // BUG-20261107-003 后映射值 ≥ max_tokens 会走钳制，不再是纯映射）。
    // 2026-11-09 七档扩档阶梯：minimal=low=1024（API 思考预算下限）、
    // xhigh=32768、max=65536（budget ≥ max_tokens 由钳制臂兜底）。
    for (tier, budget) in [
        ("minimal", 1024),
        ("low", 1024),
        ("medium", 4096),
        ("high", 16384),
        ("xhigh", 32768),
        ("max", 65536),
    ] {
        let b = mk(Some(tier), Some(131072));
        assert_eq!(b["thinking"]["type"], "enabled", "tier {tier}");
        assert_eq!(b["thinking"]["budget_tokens"], budget, "tier {tier}");
    }
    // "off"（aux 杂务通道显式禁思考标记，2026-09-28）→ 显式 disabled 块。
    let off = mk(Some("off"), None);
    assert_eq!(off["thinking"]["type"], "disabled");
    assert!(off["thinking"].get("budget_tokens").is_none());
    // None / unknown → no thinking block（服务端默认，不猜）。
    for none_case in [mk(None, None), mk(Some("banana"), None)] {
        assert!(
            none_case.get("thinking").is_none(),
            "no thinking block for unset/unknown"
        );
    }
}

// BUG-20261107-003：effort 映射预算 ≥ max_tokens 时收敛进 wire 约束
// （budget_tokens 必须严格小于 max_tokens，API 下限 1024）。
#[test]
fn test_bug_003_budget_clamped_when_max_tokens_too_small() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: "Hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let mk = |tier: &str, max_tokens: i64| {
        let mut o = ChatOptions::default();
        o.reasoning_effort = Some(tier.to_string());
        o.max_tokens = Some(max_tokens);
        provider.build_request_body(&messages, &[], "claude-3", &o)
    };
    // 超限收敛到 max_tokens/2（留一半给正文——思考 token 计入 max_tokens）。
    // 修前这些组合发出 budget ≥ max_tokens 的 wire-invalid 请求（每请求必
    // 400；非流式被剥块自愈静默丢 effort，流式硬失败）。
    assert_eq!(mk("high", 8192)["thinking"]["budget_tokens"], 4096);
    assert_eq!(mk("high", 16384)["thinking"]["budget_tokens"], 8192);
    assert_eq!(mk("medium", 4096)["thinking"]["budget_tokens"], 2048);
    // 恰好等于下限：max_tokens=2048 → 预算 1024（API 下限，仍严格 < max）。
    assert_eq!(mk("high", 2048)["thinking"]["budget_tokens"], 1024);
    assert_eq!(mk("medium", 2048)["thinking"]["budget_tokens"], 1024);
    // max_tokens/2 容不下 1024 下限 → 诚实不发 thinking 块（降级不伪装）。
    assert!(mk("high", 2047).get("thinking").is_none());
    assert!(mk("medium", 1024).get("thinking").is_none());
    assert!(mk("low", 1024).get("thinking").is_none());
}

// BUG-20261107-003：合法请求（映射值 < max_tokens）字节零改动。
#[test]
fn test_bug_003_legal_budget_byte_unchanged() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: "Hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let mk = |tier: &str, max_tokens: i64| {
        let mut o = ChatOptions::default();
        o.reasoning_effort = Some(tier.to_string());
        o.max_tokens = Some(max_tokens);
        provider.build_request_body(&messages, &[], "claude-3", &o)
    };
    // 主循环默认底座（agents.defaults.max_tokens=65536）全部原值。
    for (tier, budget) in [("low", 1024), ("medium", 4096), ("high", 16384)] {
        assert_eq!(
            mk(tier, 65536)["thinking"]["budget_tokens"],
            budget,
            "tier {tier}"
        );
    }
    // 贴边合法（映射值恰好 < max_tokens）也原值——不多事。
    assert_eq!(mk("high", 16385)["thinking"]["budget_tokens"], 16384);
    assert_eq!(mk("medium", 8193)["thinking"]["budget_tokens"], 4096);
    assert_eq!(mk("low", 2048)["thinking"]["budget_tokens"], 1024);
}

use serde_json::json;

// ===========================================================================
// W4c 补测（2026-08-25）：chat() HTTP 矩阵（wiremock）+ build_request_body
// assistant/tool 消息分支
// ===========================================================================

use wiremock::matchers::{body_partial_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn anth_config(base: &str) -> AnthropicConfig {
    AnthropicConfig {
        api_key: "ak-test".to_string(),
        base_url: base.to_string(),
        default_model: "claude-default".to_string(),
        timeout_secs: 10,
        proxy: None,
        stream_mode: String::new(),
        cache_breakpoints: false,
    }
}

fn anth_messages() -> Vec<Message> {
    vec![Message {
        role: "user".to_string(),
        content: "hi".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }]
}

#[tokio::test]
async fn test_w4c_anth_chat_success_headers_and_default_model() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(header("x-api-key", "ak-test"))
        .and(header("anthropic-version", "2023-06-01"))
        .and(body_partial_json(json!({"model": "claude-default"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": [
                {"type": "text", "text": "hello-from-anthropic"}
            ],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 2, "output_tokens": 3}
        })))
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    // model 空 → default_model
    let resp = provider
        .chat(&anth_messages(), &[], "", &ChatOptions::default())
        .await
        .unwrap();
    assert_eq!(resp.content, "hello-from-anthropic");
    // anthropic 的 end_turn 归一化为 openai 风格的 "stop"
    assert_eq!(resp.finish_reason, "stop");
}

#[tokio::test]
async fn test_w4c_anth_chat_429_maps_rate_limit() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(429).set_body_string("slow down"))
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let err = provider
        .chat(&anth_messages(), &[], "m", &ChatOptions::default())
        .await
        .unwrap_err();
    assert!(matches!(err, FailoverError::RateLimit { .. }));
}

#[tokio::test]
async fn test_w4c_anth_chat_invalid_json_maps_format() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<<<garbage"))
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let err = provider
        .chat(&anth_messages(), &[], "m", &ChatOptions::default())
        .await
        .unwrap_err();
    assert!(matches!(err, FailoverError::Format { .. }));
}

#[tokio::test]
async fn test_w4c_anth_chat_dead_port_maps_connect_error() {
    // 诚实化（2026-10-13）：连接拒绝（端口 1 无监听）不是超时——
    // Unknown + "connect error: <根因链>"（可重试归宿经前缀词表保证）。
    let provider = AnthropicProvider::new(anth_config("http://127.0.0.1:1"));
    let err = provider
        .chat(&anth_messages(), &[], "m", &ChatOptions::default())
        .await
        .unwrap_err();
    match err {
        FailoverError::Unknown { message, .. } => {
            assert!(
                message.starts_with("connect error"),
                "必须带 connect error 前缀: {message}"
            );
        }
        other => panic!("预期 Unknown(connect error)，得到 {other:?}"),
    }
}

/// per-model `stream=yes`（2026-10-13 stream 键）：`chat()` 内部走流式
/// （SSE wire 契约），聚合回非流式 `LLMResponse`——内容/finish_reason/usage
/// 与非流式路径同构，对外签名不变。
#[tokio::test]
async fn test_stream_yes_chat_aggregates_sse_into_llm_response() {
    let server = MockServer::start().await;
    // 请求侧钉 stream:true wire 契约（流式化确实发生）。
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({"stream": true})))
        .respond_with(sse_response(concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let mut cfg = anth_config(&server.uri());
    cfg.stream_mode = "yes".to_string();
    let provider = AnthropicProvider::new(cfg);
    let resp = provider
        .chat(&anth_messages(), &[], "m", &ChatOptions::default())
        .await
        .unwrap();
    assert_eq!(resp.content, "Hello");
    assert_eq!(resp.finish_reason, "stop");
    let u = resp.usage.as_ref().expect("usage 聚合自 SSE");
    assert_eq!(u.prompt_tokens, 5);
    assert_eq!(u.completion_tokens, 3);
}

/// cc-switch 等中继形态（2026-11-09 V3 真模型实测）：message_start.usage
/// 只带 0，真实 input/cache 值在 message_delta.usage（累积口径）——
/// 后到覆盖。不覆盖则 input=0 被当实报，零锚点把 used 塌缩成纯增量估算。
#[tokio::test]
async fn test_stream_delta_usage_overrides_message_start_zero() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({"stream": true})))
        .respond_with(sse_response(concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":0,\"output_tokens\":0}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hi\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"input_tokens\":16,\"output_tokens\":64,\"cache_read_input_tokens\":7}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let mut cfg = anth_config(&server.uri());
    cfg.stream_mode = "yes".to_string();
    let provider = AnthropicProvider::new(cfg);
    let resp = provider
        .chat(&anth_messages(), &[], "m", &ChatOptions::default())
        .await
        .unwrap();
    let u = resp.usage.as_ref().expect("usage 聚合自 SSE");
    assert_eq!(
        u.prompt_tokens, 16,
        "message_delta 累积 input 覆盖 message_start 的 0"
    );
    assert_eq!(u.completion_tokens, 64);
    assert_eq!(
        u.cache_read_tokens,
        Some(7),
        "message_delta cache 列同样覆盖"
    );
}

/// auto（缺省）维持非流式现状：wire 上请求 body **不带** stream:true
///（stream:true 匹配器 expect(0)），走整包 JSON 响应路径。
#[tokio::test]
async fn test_stream_auto_keeps_non_streaming_wire() {
    let server = MockServer::start().await;
    // 无请求允许携带 stream:true（auto = 非流式 wire 契约不变）。
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({"stream": true})))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": [{"type": "text", "text": "plain"}],
            "stop_reason": "end_turn",
        })))
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let resp = provider
        .chat(&anth_messages(), &[], "m", &ChatOptions::default())
        .await
        .unwrap();
    assert_eq!(resp.content, "plain");
}

/// stream=yes 撞上忽略 stream 的端点（回 200 application/json 完整消息）：
/// 合成流的终态 chunk 必须透传 parse_response 提取的 reasoning_content
///（thinking 块）——此前硬编码 None 静默丢 thinking（BUG-20261102-303，
/// 对齐 HttpProvider 合成流同款修复）。
#[tokio::test]
async fn test_stream_yes_json_wrapped_body_carries_reasoning() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": [
                {"type": "thinking", "thinking": "consider carefully"},
                {"type": "text", "text": "wrapped"}
            ],
            "stop_reason": "end_turn"
        })))
        .mount(&server)
        .await;

    let mut cfg = anth_config(&server.uri());
    cfg.stream_mode = "yes".to_string();
    let provider = AnthropicProvider::new(cfg);
    let resp = provider
        .chat(&anth_messages(), &[], "m", &ChatOptions::default())
        .await
        .unwrap();
    assert_eq!(resp.content, "wrapped");
    assert_eq!(
        resp.reasoning_content.as_deref(),
        Some("consider carefully"),
        "JSON-wrapped synth path must carry thinking blocks into reasoning_content"
    );
}

// ===========================================================================
// thinking 块 wire 兼容回退（2026-09-28 aux 杂务通道回归根修）：
// adaptive-thinking-only 模型（新 Claude 系）拒绝一切显式 thinking 块
// （enabled/disabled 皆 400）——aux 的 `thinking:{type:"disabled"}` 在这类
// 端点上剥块重试一次回落服务端默认语义。
// ===========================================================================

#[test]
fn test_thinking_block_rejected_predicate() {
    // 三条件缺一不可。
    assert!(thinking_block_rejected(
        true,
        400,
        r#"{"error":"thinking is not supported"}"#
    ));
    // 无 thinking 块 → 不剥。
    assert!(!thinking_block_rejected(false, 400, "thinking rejected"));
    // 非 4xx → 不走剥块（5xx 本就可 failover）。
    assert!(!thinking_block_rejected(true, 500, "thinking rejected"));
    assert!(!thinking_block_rejected(true, 503, "thinking rejected"));
    // 错误体不点名 thinking → 不误剥（无关 4xx）。
    assert!(!thinking_block_rejected(
        true,
        400,
        r#"{"error":"max_tokens too small"}"#
    ));
    // 大小写不敏感（Thinking / THINKING 皆认）。
    assert!(thinking_block_rejected(
        true,
        400,
        "THINKING disabled not allowed"
    ));
}

#[tokio::test]
async fn test_anth_chat_thinking_rejected_retries_without_block() {
    let server = MockServer::start().await;
    // 先挂带 thinking 块匹配的 mock（挂载序优先）：400 + 错误体点名 thinking。
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({"thinking": {"type": "disabled"}})))
        .respond_with(ResponseTemplate::new(400).set_body_string(
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"thinking parameter is not supported by this model"}}"#,
        ))
        .mount(&server)
        .await;
    // 再挂无 body 匹配的 mock：剥块重试请求（无 thinking）→ 200。
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": [{"type": "text", "text": "fallback-ok"}],
            "stop_reason": "end_turn"
        })))
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let mut options = ChatOptions::default();
    options.reasoning_effort = Some("off".to_string());
    let resp = provider
        .chat(&anth_messages(), &[], "m", &options)
        .await
        .unwrap();
    assert_eq!(resp.content, "fallback-ok");

    // 恰两次请求：首次带 disabled 块，重试已剥块。
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 2, "must retry exactly once after stripping");
    let first_body: serde_json::Value =
        serde_json::from_slice(&reqs[0].body).expect("first request body json");
    let retry_body: serde_json::Value =
        serde_json::from_slice(&reqs[1].body).expect("retry request body json");
    assert_eq!(first_body["thinking"]["type"], "disabled");
    assert!(
        retry_body.get("thinking").is_none(),
        "retry must strip the thinking block"
    );
}

#[tokio::test]
async fn test_anth_chat_non_thinking_4xx_does_not_retry() {
    let server = MockServer::start().await;
    // 错误体不点名 thinking（无关 4xx）→ 不剥块、不重试，错误照常上抛。
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({"thinking": {"type": "disabled"}})))
        .respond_with(ResponseTemplate::new(400).set_body_string(
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"max_tokens: exceeds model cap"}}"#,
        ))
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let mut options = ChatOptions::default();
    options.reasoning_effort = Some("off".to_string());
    let err = provider
        .chat(&anth_messages(), &[], "m", &options)
        .await
        .unwrap_err();
    assert!(matches!(err, FailoverError::Unknown { .. }), "err: {err:?}");
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 1, "non-thinking 4xx must fail without retry");
}

#[tokio::test]
async fn test_anth_chat_thinking_retry_also_fails_propagates_retry_error() {
    let server = MockServer::start().await;
    // 剥块重试仍 4xx → 上抛**重试**的错误（非首错）。
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(400).set_body_string(
            r#"{"type":"error","error":{"type":"invalid_request_error","message":"thinking rejected again"}}"#,
        ))
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let mut options = ChatOptions::default();
    options.reasoning_effort = Some("off".to_string());
    let err = provider
        .chat(&anth_messages(), &[], "m", &options)
        .await
        .unwrap_err();
    let msg = match err {
        FailoverError::Unknown { message, .. } => message,
        other => panic!("expected Unknown, got {other:?}"),
    };
    assert!(
        msg.contains("thinking rejected again"),
        "must surface the RETRY error: {msg}"
    );
    let reqs = server.received_requests().await.unwrap();
    assert_eq!(reqs.len(), 2);
}

#[test]
fn test_w4c_anth_build_body_assistant_tool_calls_and_tool_result() {
    let provider = AnthropicProvider::new(anth_config("http://unused"));

    let mut tc = ToolCall {
        id: "tc-1".to_string(),
        call_type: None,
        function: None,
        name: Some("get_weather".to_string()),
        arguments: Some(HashMap::from([(
            "city".to_string(),
            serde_json::json!("北京"),
        )])),
    };
    let messages = vec![
        Message {
            role: "assistant".to_string(),
            content: "let me check".into(),
            tool_calls: vec![tc.clone()],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "assistant".to_string(),
            content: String::new().into(),
            tool_calls: vec![tc.clone()],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "tool".to_string(),
            content: "{\"temp\": 25}".into(),
            tool_calls: vec![],
            tool_call_id: Some("tc-1".to_string()),
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ];

    let body = provider.build_request_body(&messages, &[], "m", &ChatOptions::default());
    let api_msgs = body["messages"].as_array().unwrap();

    // 第一条 assistant：text 块 + tool_use 块
    let first = &api_msgs[0];
    assert_eq!(first["role"], "assistant");
    let blocks = first["content"].as_array().unwrap();
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(blocks[0]["text"], "let me check");
    assert_eq!(blocks[1]["type"], "tool_use");
    assert_eq!(blocks[1]["id"], "tc-1");
    assert_eq!(blocks[1]["name"], "get_weather");
    assert_eq!(blocks[1]["input"]["city"], "北京");

    // 第二条 assistant：content 为空 → 只有 tool_use 块（无空 text 块）
    let second = &api_msgs[1];
    let blocks2 = second["content"].as_array().unwrap();
    assert_eq!(blocks2.len(), 1);
    assert_eq!(blocks2[0]["type"], "tool_use");

    // tool 结果 → role=user + tool_result
    let third = &api_msgs[2];
    assert_eq!(third["role"], "user");
    let blocks3 = third["content"].as_array().unwrap();
    assert_eq!(blocks3[0]["type"], "tool_result");
    assert_eq!(blocks3[0]["tool_use_id"], "tc-1");
    assert_eq!(blocks3[0]["content"], "{\"temp\": 25}");

    // name 兜底链：function.name 路径
    tc.name = None;
    tc.arguments = None;
    tc.function = Some(FunctionCall {
        name: "fn-name".to_string(),
        arguments: "{}".to_string(),
    });
    let msgs2 = vec![Message {
        role: "assistant".to_string(),
        content: String::new().into(),
        tool_calls: vec![tc],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body2 = provider.build_request_body(&msgs2, &[], "m", &ChatOptions::default());
    let b = body2["messages"][0]["content"][0].clone();
    assert_eq!(b["name"], "fn-name");
    // arguments 为 None → 空 object
    assert_eq!(b["input"], serde_json::json!({}));
}

// ============================================================
// 字节快照（goal T1/T3 纪律 6）：content 类型多态化
// （String → MessageContent）前后，纯文本请求体必须逐字节一致
// ——这是 prompt cache 前缀契约（真相源 §1.5.2）。本测试先于
// 类型改动写好并锁死当前字节；类型改动后必须原样保持绿。
// 注：请求体经 serde_json::Value（无 preserve_order → BTreeMap），
// 键序为字母序——快照锁定的是"当前真实字节"而非声明序。
// ============================================================

#[test]
fn test_request_body_bytesnapshot_pure_text() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![
        Message {
            role: "system".to_string(),
            content: "You are helpful.".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "user".to_string(),
            content: "Hello".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "assistant".to_string(),
            content: "Hi there!".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ];

    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let serialized = serde_json::to_string(&body).unwrap();
    assert_eq!(
        serialized,
        r#"{"max_tokens":4096,"messages":[{"content":"Hello","role":"user"},{"content":"Hi there!","role":"assistant"}],"model":"claude-3","system":[{"text":"You are helpful.","type":"text"}]}"#
    );
}

// ============================================================
// Anthropic image blocks（goal T3）
// ============================================================

#[test]
fn test_request_body_image_parts_anthropic_blocks() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: MessageContent::Parts(vec![
            ContentPart::Text {
                text: "这是什么".to_string(),
            },
            ContentPart::Image {
                image: ImageSource::Base64 {
                    media_type: "image/png".to_string(),
                    data: "aGVsbG8=".to_string(),
                },
                detail: Some(ImageDetail::Low), // Anthropic 无 detail 字段 → 不透传
            },
            ContentPart::Image {
                image: ImageSource::Url("https://example.com/b.jpg".to_string()),
                detail: None,
            },
        ]),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let content = body["messages"][0]["content"]
        .as_array()
        .expect("blocks 数组");
    assert_eq!(content.len(), 3);

    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[0]["text"], "这是什么");

    assert_eq!(content[1]["type"], "image");
    assert_eq!(content[1]["source"]["type"], "base64");
    assert_eq!(content[1]["source"]["media_type"], "image/png");
    assert_eq!(content[1]["source"]["data"], "aGVsbG8=");
    assert!(content[1].get("detail").is_none());

    assert_eq!(content[2]["type"], "image");
    assert_eq!(content[2]["source"]["type"], "url");
    assert_eq!(content[2]["source"]["url"], "https://example.com/b.jpg");
}

#[test]
fn test_request_body_tool_result_content_stays_string() {
    // tool result content 不转 blocks（工具结果文本;MCP 图像属 P5 范围）
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: MessageContent::Text("工具输出".to_string()),
        tool_calls: vec![],
        tool_call_id: Some("call_1".to_string()),
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let msg = &body["messages"][0];
    assert_eq!(msg["content"][0]["type"], "tool_result");
    assert_eq!(msg["content"][0]["content"], "工具输出");
}

// BUG-20261114-003 回归锁：并行工具批的 tool_result 必须收回同一条 user
// 消息（官方并行工具合同——拆成多条连续 user 消息会「silently train
// Claude to stop making parallel calls」）。assistant 多 tool_use → N 条
// 连续 tool 消息 → 单条 user 多 tool_result 块（保 tool_use 顺序）；
// 真 user 文本消息不并块（打破段后重新开条）。
#[test]
fn test_request_body_parallel_tool_results_merge_into_single_user_message() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let tc = |id: &str| ToolCall {
        id: id.to_string(),
        call_type: None,
        function: None,
        name: Some("web_fetch".to_string()),
        arguments: Some(HashMap::from([(
            "url".to_string(),
            serde_json::json!("https://example.com"),
        )])),
    };
    let tr = |id: &str, body: &str| Message {
        role: "tool".to_string(),
        content: MessageContent::Text(body.to_string()),
        tool_calls: vec![],
        tool_call_id: Some(id.to_string()),
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    };
    let messages = vec![
        Message {
            role: "user".to_string(),
            content: MessageContent::Text("抓两个页面".to_string()),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "assistant".to_string(),
            content: String::new().into(),
            tool_calls: vec![tc("tc-1"), tc("tc-2")],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        tr("tc-1", "page A"),
        tr("tc-2", "page B"),
    ];
    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let api_msgs = body["messages"].as_array().unwrap();
    assert_eq!(api_msgs.len(), 3, "两工具结果必须并成一条 user 消息");
    assert_eq!(api_msgs[2]["role"], "user");
    let blocks = api_msgs[2]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "tool_result");
    assert_eq!(blocks[0]["tool_use_id"], "tc-1");
    assert_eq!(blocks[0]["content"], "page A");
    assert_eq!(blocks[1]["type"], "tool_result");
    assert_eq!(blocks[1]["tool_use_id"], "tc-2");
    assert_eq!(blocks[1]["content"], "page B");
}

#[test]
fn test_request_body_real_user_message_breaks_tool_result_merge() {
    // 真 user 文本（无 tool_call_id）在两条工具结果之间：不得把文本并入
    // tool_result 块，也不得把第二条工具结果并进文本消息。
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let messages = vec![
        Message {
            role: "tool".to_string(),
            content: MessageContent::Text("result A".to_string()),
            tool_calls: vec![],
            tool_call_id: Some("tc-1".to_string()),
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "user".to_string(),
            content: MessageContent::Text("用户新输入".to_string()),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "tool".to_string(),
            content: MessageContent::Text("result B".to_string()),
            tool_calls: vec![],
            tool_call_id: Some("tc-2".to_string()),
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ];
    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let api_msgs = body["messages"].as_array().unwrap();
    assert_eq!(api_msgs.len(), 3);
    assert_eq!(api_msgs[0]["content"][0]["tool_use_id"], "tc-1");
    assert_eq!(api_msgs[1]["content"], "用户新输入");
    assert_eq!(api_msgs[2]["content"][0]["tool_use_id"], "tc-2");
}

// 2026-09-03 二次回归 F1 回归锁（Phase 5 E1 更约）：非 user 位携带 Parts
// 时 system / assistant 仍降级为文本视图（+诚实注记），不得产出非法 wire 块；
// **tool_result 位图像随 blocks 数组直通**（E1：read_image/screen_capture/
// MCP 产图工具的结果图像真实上行 vision 通路）；Text 形态保持原字节。
#[test]
fn test_request_body_non_user_roles_with_parts_degrade_to_text_note() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let mk = |role: &str, content: MessageContent, tool_call_id: Option<String>| Message {
        role: role.to_string(),
        content,
        tool_calls: vec![],
        tool_call_id,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    };
    let parts = |text: &str, b64: &str| {
        MessageContent::Parts(vec![
            ContentPart::Text {
                text: text.to_string(),
            },
            ContentPart::Image {
                image: ImageSource::Base64 {
                    media_type: "image/png".to_string(),
                    data: b64.to_string(),
                },
                detail: None,
            },
        ])
    };

    let messages = vec![
        mk("system", parts("系统指令", "aGVsbG8="), None),
        // user 位正常转 blocks（对照组；用独立 base64 标记区分「正常保留」与「泄漏」）
        mk("user", parts("看看这张图", "Y29udHJvbA=="), None),
        mk("assistant", parts("回答", "aGVsbG8="), None),
        mk(
            "user",
            parts("工具结果", "aGVsbG8="),
            Some("call_1".to_string()),
        ),
        mk(
            "tool",
            parts("工具结果2", "aGVsbG8="),
            Some("call_2".to_string()),
        ),
    ];

    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let raw = serde_json::to_string(&body).unwrap();

    // Phase 5 E1 更约：tool_result 位图像随 blocks 数组**直通**——`aGVsbG8=`
    // （两个 tool_result 的图）恰好出现 2 次；system/assistant 位仍降级为
    // 文本视图（不得出现）。
    assert_eq!(
        raw.matches("aGVsbG8=").count(),
        2,
        "tool_result 图像应恰好 2 处直通: {raw}"
    );
    // user 位对照组的图片照常保留。
    assert!(raw.contains("Y29udHJvbA=="), "user 位图片被误剥: {raw}");

    // system：**纯文本视图**（to_text）——system 是内部指令位，无"用户附带"
    // 语义，故无注记（与 codex system 分支同语义；回归 F1 的一致性修正）。
    assert_eq!(body["system"][0]["type"], "text");
    let sys_text = body["system"][0]["text"].as_str().unwrap();
    assert_eq!(sys_text, "系统指令", "system 位应取纯文本、无图片注记");

    // assistant 无 tool_calls：content 保持字符串 + 注记
    let asst = &body["messages"][1];
    assert_eq!(asst["role"], "assistant");
    assert!(asst["content"].is_string());
    assert!(asst["content"].as_str().unwrap().contains("1 张图片"));

    // user/tool 两个 tool_result 位（Phase 5 E1）：紧邻连续 → 并成**同一条**
    // user 消息（BUG-20261114-003 并块语义）；各块 content 为 blocks 数组
    // （text 块 + image 块），图像直通 vision 通路、无降级注记。
    let tr = &body["messages"][2];
    assert_eq!(tr["role"], "user");
    let tr_blocks = tr["content"].as_array().unwrap();
    assert_eq!(tr_blocks.len(), 2);
    let expected_texts = ["工具结果", "工具结果2"];
    for (b, exp) in tr_blocks.iter().zip(expected_texts) {
        assert_eq!(b["type"], "tool_result");
        let content = b["content"].as_array().expect("E1: content blocks 数组");
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], exp);
        assert_eq!(content[1]["type"], "image");
        assert_eq!(content[1]["source"]["type"], "base64");
        assert_eq!(content[1]["source"]["data"], "aGVsbG8=");
    }

    // 对照组：user 位 Parts 正常转 blocks（image block 仍在）
    let user = &body["messages"][0];
    let ucontent = user["content"].as_array().expect("user 位 blocks 数组");
    assert_eq!(ucontent[1]["type"], "image");
}

// ---------------------------------------------------------------------------
// F-U3-3（UAT U3 round-2 wire 抓包实锤，2026-09-15）：历史 assistant tool_use
// input 恒 `{}` —— LlmProvider 桥（llm_bridge::agent_message_to_provider /
// CLI agent adapter）只填 `function.arguments`（String），`arguments`
// （HashMap）恒 None；而 build_request_body 此前只读 HashMap 版 → 桥场景
// 下一轮请求历史里全部 tool_use input 变 `{}`，模型模仿历史空参形态
//（glm-5.3-flash「write_file 后 exec 空参」根因）。修后参数源优先
// function.arguments（与 OpenAI lane 共享序列化同源），HashMap 版兜底。
// ---------------------------------------------------------------------------

/// 桥形态消息构造器：只填 function.arguments（String），HashMap 版 None ——
/// 与 llm_bridge::agent_message_to_provider 的输出形态逐字段一致。
fn bridged_tool_call(id: &str, name: &str, arguments_json: &str) -> ToolCall {
    ToolCall {
        id: id.to_string(),
        call_type: Some("function".to_string()),
        function: Some(FunctionCall {
            name: name.to_string(),
            arguments: arguments_json.to_string(),
        }),
        name: None,
        arguments: None,
    }
}

#[test]
fn test_build_request_body_bridged_tool_call_arguments_not_lost() {
    let provider = AnthropicProvider::new(anth_config("http://unused"));
    let messages = vec![
        Message {
            role: "user".to_string(),
            content: "run it".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        // 桥形态 assistant 历史：参数只在 function.arguments（String）
        Message {
            role: "assistant".to_string(),
            content: String::new().into(),
            tool_calls: vec![bridged_tool_call(
                "call_1",
                "exec",
                r#"{"command":"ls -la && pwd"}"#,
            )],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ];

    let body = provider.build_request_body(&messages, &[], "m", &ChatOptions::default());
    let blocks = body["messages"][1]["content"].as_array().unwrap();
    assert_eq!(blocks[0]["type"], "tool_use");
    assert_eq!(blocks[0]["name"], "exec");
    // 事故形态回归锁：修复前这里断言必然失败（input == {}）
    assert_eq!(
        blocks[0]["input"],
        serde_json::json!({"command": "ls -la && pwd"}),
        "桥形态（function.arguments 版）历史参数不得丢失"
    );
}

#[test]
fn test_build_request_body_function_arguments_takes_priority() {
    let provider = AnthropicProvider::new(anth_config("http://unused"));
    // 两版并存且不同：以 function.arguments（String，权威）为准
    let tc = ToolCall {
        id: "tc-p".to_string(),
        call_type: None,
        function: Some(FunctionCall {
            name: "write_file".to_string(),
            arguments: r#"{"path":"a.py"}"#.to_string(),
        }),
        name: None,
        arguments: Some(HashMap::from([(
            "path".to_string(),
            serde_json::json!("stale.py"),
        )])),
    };
    let messages = vec![Message {
        role: "assistant".to_string(),
        content: String::new().into(),
        tool_calls: vec![tc],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let body = provider.build_request_body(&messages, &[], "m", &ChatOptions::default());
    let blocks = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(blocks[0]["input"]["path"], "a.py", "String 版是权威参数源");
}

#[test]
fn test_build_request_body_bridged_invalid_json_falls_back_to_hashmap() {
    let provider = AnthropicProvider::new(anth_config("http://unused"));
    // String 版非法 JSON → 回退 HashMap 版
    let tc = ToolCall {
        id: "tc-b".to_string(),
        call_type: None,
        function: Some(FunctionCall {
            name: "exec".to_string(),
            arguments: "{not-json".to_string(),
        }),
        name: None,
        arguments: Some(HashMap::from([(
            "command".to_string(),
            serde_json::json!("echo hi"),
        )])),
    };
    let messages = vec![Message {
        role: "assistant".to_string(),
        content: String::new().into(),
        tool_calls: vec![tc],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let body = provider.build_request_body(&messages, &[], "m", &ChatOptions::default());
    let blocks = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(
        blocks[0]["input"]["command"], "echo hi",
        "非法 String 回退 HashMap 版"
    );
}

#[test]
fn test_build_request_body_non_object_string_arguments_not_adopted() {
    let provider = AnthropicProvider::new(anth_config("http://unused"));
    // String 版解析成非 object（anthropic wire 要求 input 为 object）→
    // 不采纳，HashMap 版兜底
    let tc = ToolCall {
        id: "tc-n".to_string(),
        call_type: None,
        function: Some(FunctionCall {
            name: "exec".to_string(),
            arguments: "42".to_string(),
        }),
        name: None,
        arguments: Some(HashMap::from([(
            "command".to_string(),
            serde_json::json!("echo ok"),
        )])),
    };
    let messages = vec![Message {
        role: "assistant".to_string(),
        content: String::new().into(),
        tool_calls: vec![tc],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let body = provider.build_request_body(&messages, &[], "m", &ChatOptions::default());
    let blocks = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(
        blocks[0]["input"]["command"], "echo ok",
        "非 object String 不采纳"
    );
}

#[test]
fn test_build_request_body_both_argument_sources_missing_stays_empty_object() {
    let provider = AnthropicProvider::new(anth_config("http://unused"));
    let tc = ToolCall {
        id: "tc-e".to_string(),
        call_type: None,
        function: Some(FunctionCall {
            name: "exec".to_string(),
            arguments: "{}".to_string(),
        }),
        name: None,
        arguments: None,
    };
    let messages = vec![Message {
        role: "assistant".to_string(),
        content: String::new().into(),
        tool_calls: vec![tc],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let body = provider.build_request_body(&messages, &[], "m", &ChatOptions::default());
    let blocks = body["messages"][0]["content"].as_array().unwrap();
    assert_eq!(blocks[0]["input"], serde_json::json!({}));
}

// ===========================================================================
// B 根修（2026-09-17）：chat_stream 流式测试（wiremock）。persona 生成 lane
// 此前只有 HttpProvider（OpenAI wire），主模型切 anthropic 协议后断粮——
// 这里钉死 AnthropicProvider::chat_stream 的完整语义：SSE 事件族解析 /
// tool_use 累积+按序 flush / 200-JSON 双守卫（忽略 stream:true 的兼容合成
// vs CC Switch 错误包装的 Format 报错）/ error 事件 / EOF 半截流合成终态。
// ===========================================================================

use crate::http_provider::StreamChunk;

/// 收干 receiver：chunk 流以 tx drop（spawn 任务 return）为终点。
async fn collect_stream(
    mut rx: tokio::sync::mpsc::Receiver<Result<StreamChunk, FailoverError>>,
) -> Vec<Result<StreamChunk, FailoverError>> {
    let mut out = vec![];
    while let Some(v) = rx.recv().await {
        out.push(v);
    }
    out
}

fn sse_response(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .set_body_string(body.to_string())
        .insert_header("content-type", "text/event-stream")
}

#[tokio::test]
async fn test_b_stream_happy_path_text_usage_stop() {
    let server = MockServer::start().await;
    // 请求侧钉 stream:true wire 契约。
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({"stream": true, "model": "m"})))
        .respond_with(sse_response(concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":5,\"cache_read_input_tokens\":2}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hel\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"lo\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":3}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let rx = provider.chat_stream(&anth_messages(), &[], "m", &ChatOptions::default());
    let chunks = collect_stream(rx).await;

    assert_eq!(chunks.len(), 3);
    // 前两块纯文本 delta。
    assert_eq!(chunks[0].as_ref().unwrap().delta, "Hel");
    assert_eq!(chunks[1].as_ref().unwrap().delta, "lo");
    // 终态块：end_turn → stop；usage = message_start input + message_delta output。
    let fin = chunks[2].as_ref().unwrap();
    assert_eq!(fin.finish_reason.as_deref(), Some("stop"));
    let u = fin.usage.as_ref().expect("final chunk carries usage");
    assert_eq!(u.prompt_tokens, 5);
    assert_eq!(u.completion_tokens, 3);
    assert_eq!(u.total_tokens, 8);
    assert_eq!(u.cache_read_tokens, Some(2));
    assert!(fin.tool_calls.is_empty());
}

#[tokio::test]
async fn test_b_stream_tool_use_accumulates_and_flushes_in_order() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_response(concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":4}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"查一下\"}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"get_weather\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"查一下\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"city\\\":\\\"北\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"京\\\"}\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"},\"usage\":{\"output_tokens\":6}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let rx = provider.chat_stream(&anth_messages(), &[], "m", &ChatOptions::default());
    let chunks = collect_stream(rx).await;

    // 一块文本 delta + 终态块。
    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].as_ref().unwrap().delta, "查一下");
    let fin = chunks[1].as_ref().unwrap();
    // stop_reason=tool_use → OpenAI 风格 tool_calls；tool_call 按 block 顺序 flush。
    assert_eq!(fin.finish_reason.as_deref(), Some("tool_calls"));
    assert_eq!(fin.tool_calls.len(), 1);
    let tc = &fin.tool_calls[0];
    assert_eq!(tc.id, "toolu_1");
    assert_eq!(tc.call_type.as_deref(), Some("tool_use"));
    let f = tc.function.as_ref().unwrap();
    assert_eq!(f.name, "get_weather");
    // 两个 partial_json 片段拼成完整 arguments。
    assert_eq!(f.arguments, "{\"city\":\"北京\"}");
}

#[tokio::test]
async fn test_b_stream_json_200_with_content_synthesizes_stream() {
    // 服务端忽略 stream:true 回完整 JSON 消息（application/json）→ 合成流。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": [{"type": "text", "text": "hello-full"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 2, "output_tokens": 3}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let rx = provider.chat_stream(&anth_messages(), &[], "m", &ChatOptions::default());
    let chunks = collect_stream(rx).await;

    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].as_ref().unwrap().delta, "hello-full");
    let fin = chunks[1].as_ref().unwrap();
    assert_eq!(fin.finish_reason.as_deref(), Some("stop"));
    assert_eq!(fin.usage.as_ref().unwrap().total_tokens, 5);
}

#[tokio::test]
async fn test_b_stream_json_200_no_content_maps_format() {
    // CC Switch 错误包装形态：HTTP 200 + application/json + 无 content 数组
    // → 亮出 body 真相的 Format 错（persona 断粮根因的守卫面）。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 500, "msg": "404 NOT_FOUND", "success": false
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let rx = provider.chat_stream(&anth_messages(), &[], "m", &ChatOptions::default());
    let chunks = collect_stream(rx).await;

    assert_eq!(chunks.len(), 1);
    match chunks[0].as_ref().unwrap_err() {
        FailoverError::Format { message, .. } => {
            assert!(message.contains("404 NOT_FOUND"), "{}", message);
        }
        other => panic!("expected Format, got {:?}", other),
    }
}

// ---------------------------------------------------------------------------
// BUG-20261212-069：anthropic 非流式出口 200-包装错误守卫
// （anthropic_200_guard 与流式 JSON 臂同一谓词）。此前 error 体 /
// 缺 content 包装体落 parse_response 的 content=""/finish="stop"
// 静默空成功，上游故障不触发重试与 fallback 轮转。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_b_nonstream_200_anthropic_error_body_maps_format() {
    // anthropic 错误体形态 {"type":"error","error":{...}} 于 HTTP 200 之下。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "type": "error",
            "error": {"type": "overloaded_error", "message": "Overloaded gateway"}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let err = provider
        .chat(&anth_messages(), &[], "m", &ChatOptions::default())
        .await
        .unwrap_err();
    match err {
        FailoverError::Format { message, .. } => {
            assert!(message.contains("error body with HTTP 200"), "{}", message);
            assert!(message.contains("Overloaded gateway"), "{}", message);
        }
        other => panic!("expected Format, got {:?}", other),
    }
}

#[tokio::test]
async fn test_b_nonstream_200_gateway_wrapper_maps_format() {
    // 网关自包装错误形态（http lane CC Switch 同款）：无 content 块数组。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "code": 500, "msg": "404 NOT_FOUND", "success": false
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let err = provider
        .chat(&anth_messages(), &[], "m", &ChatOptions::default())
        .await
        .unwrap_err();
    match err {
        FailoverError::Format { message, .. } => {
            assert!(message.contains("missing content blocks"), "{}", message);
            assert!(message.contains("404 NOT_FOUND"), "{}", message);
        }
        other => panic!("expected Format, got {:?}", other),
    }
}

#[test]
fn test_anthropic_200_guard_predicates() {
    // 合法 message 形态放行。
    let legit = json!({
        "id": "msg_1", "type": "message", "role": "assistant",
        "content": [{"type": "text", "text": "hi"}],
        "stop_reason": "end_turn"
    });
    assert!(anthropic_200_guard(&legit, "excerpt").is_ok());
    // anthropic 错误体 → error 臂。
    let err_body = json!({"type": "error", "error": {"type": "api_error"}});
    match anthropic_200_guard(&err_body, "excerpt").unwrap_err() {
        FailoverError::Format { message, .. } => {
            assert!(message.contains("error body with HTTP 200"), "{}", message);
        }
        other => panic!("expected Format, got {:?}", other),
    }
    // 空 content 数组 → 缺块臂。
    let empty = json!({"content": []});
    match anthropic_200_guard(&empty, "excerpt").unwrap_err() {
        FailoverError::Format { message, .. } => {
            assert!(message.contains("missing content blocks"), "{}", message);
        }
        other => panic!("expected Format, got {:?}", other),
    }
}

// ---------------------------------------------------------------------------
// BUG-20261212-070：流式 200 + HTML 错误体守卫——content-type 明确标注
// text/html（认证门户/代理错误页）时诚实报 Format，不再落 SSE 零事件
// → EOF 合成 stop 的静默空成功。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_b_stream_html_body_maps_format() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(
            // set_body_raw 而非 insert_header+set_body_string：后者 wiremock
            // 侧 mime=text/plain 并存，content-type 首值非 html。
            ResponseTemplate::new(200).set_body_raw(
                "<html><body>please login</body></html>".as_bytes().to_vec(),
                "text/html; charset=utf-8",
            ),
        )
        .expect(1)
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let rx = provider.chat_stream(&anth_messages(), &[], "m", &ChatOptions::default());
    let chunks = collect_stream(rx).await;

    assert_eq!(chunks.len(), 1);
    match chunks[0].as_ref().unwrap_err() {
        FailoverError::Format { message, .. } => {
            assert!(message.contains("text/html"), "{}", message);
        }
        other => panic!("expected Format, got {:?}", other),
    }
}

#[tokio::test]
async fn test_b_stream_error_event_overloaded_maps_overloaded() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_response(concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\n",
            "event: error\n",
            "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"Overloaded\"}}\n\n",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let rx = provider.chat_stream(&anth_messages(), &[], "m", &ChatOptions::default());
    let chunks = collect_stream(rx).await;

    assert_eq!(chunks.len(), 1);
    assert!(matches!(
        chunks[0].as_ref().unwrap_err(),
        FailoverError::Overloaded { .. }
    ));
}

// BUG-20261103-351 回归锁：流内 error 事件与真相源（llm_error_class）同判。
// 此前除 overloaded_error 外全砸 Format（不可重试，fallback 放弃轮转）——
// rate_limit_error / api_error / authentication_error 等在流内形态的处置与
// 同类 HTTP 状态码（429→RateLimit / 500→Overloaded / 401→Auth，from_status
// 真相源）分裂：流内限流放弃轮转、流外限流照常轮转。按官方错误 type 全集
// 映射；未收录 type 维持 Format 兜底（invalid_request_error 既有测试不变）。
#[tokio::test]
async fn test_b_stream_error_event_rate_limit_maps_retriable() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_response(concat!(
            "event: error\n",
            "data: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"Number of request tokens has exceeded your per-minute rate limit\"}}\n\n",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let rx = provider.chat_stream(&anth_messages(), &[], "m", &ChatOptions::default());
    let chunks = collect_stream(rx).await;

    assert_eq!(chunks.len(), 1);
    match chunks[0].as_ref().unwrap_err() {
        FailoverError::RateLimit { retry_after, .. } => {
            assert!(retry_after.is_none(), "SSE error 事件无 Retry-After 头");
        }
        other => panic!("rate_limit_error 应归 RateLimit（可轮转），实际 {other:?}"),
    }
}

#[tokio::test]
async fn test_b_stream_error_event_api_error_maps_overloaded() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_response(concat!(
            "event: error\n",
            "data: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"Internal server error\"}}\n\n",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let rx = provider.chat_stream(&anth_messages(), &[], "m", &ChatOptions::default());
    let chunks = collect_stream(rx).await;

    assert_eq!(chunks.len(), 1);
    assert!(
        matches!(
            chunks[0].as_ref().unwrap_err(),
            FailoverError::Overloaded { .. }
        ),
        "api_error（官方 5xx 族）应归 Overloaded（可轮转），与 HTTP 500 同判"
    );
}

#[tokio::test]
async fn test_b_stream_error_event_auth_maps_auth_not_format() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_response(concat!(
            "event: error\n",
            "data: {\"type\":\"error\",\"error\":{\"type\":\"authentication_error\",\"message\":\"invalid x-api-key\"}}\n\n",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let rx = provider.chat_stream(&anth_messages(), &[], "m", &ChatOptions::default());
    let chunks = collect_stream(rx).await;

    assert_eq!(chunks.len(), 1);
    assert!(
        matches!(chunks[0].as_ref().unwrap_err(), FailoverError::Auth { .. }),
        "authentication_error 应归 Auth（诚实归因），不可砸 Format"
    );
}

#[tokio::test]
async fn test_b_stream_eof_without_message_stop_synthesizes_final() {
    // 半截流：只有 message_start + 一块文本 delta，无 message_stop 就 EOF →
    // 合成终态 chunk（finish_reason 默认 stop），receiver 不悬挂。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(sse_response(concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":9}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let rx = provider.chat_stream(&anth_messages(), &[], "m", &ChatOptions::default());
    let chunks = collect_stream(rx).await;

    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].as_ref().unwrap().delta, "partial");
    let fin = chunks[1].as_ref().unwrap();
    assert_eq!(fin.finish_reason.as_deref(), Some("stop"));
    assert!(fin.delta.is_empty());
    // message_delta 未到（output_tokens None）但 message_start 已给 input → usage 仍有。
    assert_eq!(fin.usage.as_ref().unwrap().prompt_tokens, 9);
}

#[tokio::test]
async fn test_b_anthropic_stream_silent_stall_hits_wall_clock_deadline() {
    // NB-123 实证根修（2026-10-16，与 http_provider 同门）：上游静默停流时
    // reqwest client 级 `.timeout()` 在 bytes_stream() 读路径不兜底。契约：
    // SSE 读受 timeout_secs 绝对墙钟线约束，到线产 Timeout（可重试）。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        use tokio::io::AsyncWriteExt;
        sock.write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
        )
        .await
        .unwrap();
        // 一帧 anthropic SSE 事件后永久静默（120s 挂住 >> 测试墙钟）。
        let frame = b"data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"partial\"}}\n\n";
        sock.write_all(format!("{:x}\r\n", frame.len()).as_bytes())
            .await
            .unwrap();
        sock.write_all(frame).await.unwrap();
        sock.write_all(b"\r\n").await.unwrap();
        let _ = sock.flush().await;
        tokio::time::sleep(std::time::Duration::from_secs(120)).await;
    });

    let config = AnthropicConfig {
        api_key: "ak-test".to_string(),
        base_url: format!("http://{addr}"),
        default_model: "claude-default".to_string(),
        timeout_secs: 2,
        proxy: None,
        stream_mode: String::new(),
        cache_breakpoints: false,
    };
    let provider = AnthropicProvider::new(config);
    let mut rx = provider.chat_stream(&anth_messages(), &[], "m", &ChatOptions::default());
    let wait = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        match tokio::time::timeout_at(wait, rx.recv()).await {
            Err(_) => panic!("silent stall neither completed nor errored within 15s"),
            Ok(None) => panic!("channel closed without Timeout (stall unbounded again)"),
            Ok(Some(Ok(_))) => continue,
            Ok(Some(Err(FailoverError::Timeout { provider, model }))) => {
                assert_eq!(provider, "anthropic");
                assert_eq!(model, "m");
                break;
            }
            Ok(Some(Err(e))) => panic!("expected Timeout on wall-clock deadline, got: {e:?}"),
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-20261115-024 成功体有帽（body_cap）：>64MB application/json 成功体
// 必须在读入中途断开并归 Unknown + "response body exceeds limit" 前缀
// （可重试，fallback 轮转换下一家），而不是把失控 body 全量灌进内存。
// 灌流「中途停止」的传输级语义由 http_cap 的同名测试钉死，这里钉的是
// lane 装配（错误分型 + provider/model 归位 + is_retriable）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_bug_20261115_024_success_body_over_cap_maps_unknown_retriable() {
    // 服务器宣告 64MB+1 的 200 JSON 成功体并持续灌流（「服务端忽略
    // stream 回整包」分支的极端形态）。
    const BODY: usize = 64 * 1024 * 1024 + 1;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let Ok((mut sock, _)) = listener.accept().await else {
            return;
        };
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // 读掉请求头（\r\n\r\n 为止）再写响应——规范 HTTP 时序。
        let mut req = vec![0u8; 8192];
        let mut got = 0usize;
        loop {
            let n = sock.read(&mut req[got..]).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            got += n;
            if req[..got].windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {BODY}\r\nconnection: close\r\n\r\n"
        );
        if sock.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        let chunk = vec![b'x'; 64 * 1024];
        let mut sent = 0usize;
        while sent < BODY {
            let n = chunk.len().min(BODY - sent);
            if sock.write_all(&chunk[..n]).await.is_err() {
                // 客户端帽化中途断开 → 写失败退出（不是挂满 120s）。
                break;
            }
            sent += n;
        }
    });

    // 墙钟 120s >> loopback 灌 64MB 的时间：错误必须来自帽，不是超时。
    let config = AnthropicConfig {
        api_key: "ak-test".to_string(),
        base_url: format!("http://{addr}"),
        default_model: "claude-default".to_string(),
        timeout_secs: 120,
        proxy: None,
        stream_mode: String::new(),
        cache_breakpoints: false,
    };
    let provider = AnthropicProvider::new(config);
    let err = provider
        .chat(&anth_messages(), &[], "m", &ChatOptions::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err, FailoverError::Unknown { ref provider, .. } if provider == "anthropic"),
        "expected Unknown body-limit error, got: {err:?}"
    );
    let FailoverError::Unknown { message, .. } = &err else {
        unreachable!("just asserted Unknown")
    };
    assert!(
        message.starts_with("response body exceeds limit"),
        "prefix anchor missing: {message}"
    );
    assert!(
        message.contains("(model m)"),
        "model must be embedded in message: {message}"
    );
    assert!(
        err.is_retriable(),
        "body-limit unknown must rotate fallback chain"
    );
}

// ---------------------------------------------------------------------------
// 缓存断点显式化（2026-10-18 B 级清零）：cache_breakpoints 只在
// anthropic lane 的 request body 注入 ephemeral 断点；缺省关 = 字节兼容。
// ---------------------------------------------------------------------------

fn b13_messages() -> Vec<Message> {
    // 两条 system：单块时 [0] 就是尾部，「非尾部块不打断点」断言退化成
    // 与尾断言自相矛盾（实测假红）——两块起该断言才有区分度。
    vec![
        Message {
            role: "system".to_string(),
            content: "You are helpful".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "system".to_string(),
            content: "Be concise".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "user".to_string(),
            content: "Hi".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ]
}

fn b13_tools() -> Vec<ToolDefinition> {
    vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }),
        },
    }]
}

/// 回归锁：缺省关（Default）= 请求体不含 cache_control——字节与现网一致，
/// 关闭态用户的 wire 流量零变化。
#[test]
fn b13_cache_breakpoints_off_body_stays_byte_compatible() {
    let provider = AnthropicProvider::new(AnthropicConfig::default());
    let body = provider.build_request_body(
        &b13_messages(),
        &b13_tools(),
        "claude-3",
        &ChatOptions::default(),
    );
    assert!(
        !body.to_string().contains("cache_control"),
        "关闭态请求体不得出现 cache_control: {body}"
    );
}

/// 开启：断点各落 tools 清单尾 + system 尾（稳定前缀尾部，官方推荐顺序
/// tools → system；非尾部元素不打断点）。
#[test]
fn b13_cache_breakpoints_on_marks_tools_and_system_tail() {
    let provider = AnthropicProvider::new(AnthropicConfig {
        cache_breakpoints: true,
        ..Default::default()
    });
    let body = provider.build_request_body(
        &b13_messages(),
        &b13_tools(),
        "claude-3",
        &ChatOptions::default(),
    );
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(
        tools.last().unwrap()["cache_control"]["type"],
        "ephemeral",
        "tools 尾带断点"
    );
    let system = body["system"].as_array().unwrap();
    assert_eq!(
        system.last().unwrap()["cache_control"]["type"],
        "ephemeral",
        "system 尾带断点"
    );
    assert!(
        system[0].get("cache_control").is_none(),
        "非尾部 system 块不打断点"
    );
}

/// 无 tools 时只标 system 尾；tools 字段整体不出现在 body（无内容可标，
/// 不造假断点）。
#[test]
fn b13_cache_breakpoints_on_without_tools_marks_system_only() {
    let provider = AnthropicProvider::new(AnthropicConfig {
        cache_breakpoints: true,
        ..Default::default()
    });
    let body =
        provider.build_request_body(&b13_messages(), &[], "claude-3", &ChatOptions::default());
    assert!(body.get("tools").is_none(), "无 tools 不发空数组");
    let system = body["system"].as_array().unwrap();
    assert_eq!(system.last().unwrap()["cache_control"]["type"], "ephemeral");
}

// ---------------------------------------------------------------------------
// B2 第 3 断点（2026-12-13 滚动断点，官方 multi-turn 模式）：agent 侧每轮在
// 最新 user 前重注 ephemeral 动态快照（digest，`<system-reminder>` 开头的
// 字符串 content 消息）。快照之前的整个前缀 append-only 稳定——断点打在
// digest **前一条**最近的 blocks 数组消息上，历史区从全价重算变增量计价。
// ---------------------------------------------------------------------------

/// digest 消息（agent 侧动态快照的 provider 入口形态：user 位字符串 content，
/// 以 `<system-reminder>` 开头——识别锚）。
fn b2_digest() -> Message {
    Message::text(
        "user",
        "<system-reminder>\n# Current Time\n2026-12-13T00:00:00\n</system-reminder>",
    )
}

/// 数组形态消息（Parts 纯文本 → blocks 数组——转换层确定性产物，字节恒定）。
fn b2_array_message(text: &str) -> Message {
    Message {
        role: "user".to_string(),
        content: crate::types::MessageContent::Parts(vec![crate::types::ContentPart::Text {
            text: text.to_string(),
        }]),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }
}

fn b2_msg(role: &str, text: &str) -> Message {
    Message::text(role, text)
}

/// 开启：断点打在 digest 前最近的数组消息尾块；digest 自身与之后的消息不
/// 打（动态内容缓存不住）；system 尾断点照常。
#[test]
fn b2_third_breakpoint_lands_on_nearest_array_message_before_digest() {
    let provider = AnthropicProvider::new(AnthropicConfig {
        cache_breakpoints: true,
        ..Default::default()
    });
    // 历史：数组消息（历史轮 user 带图/Parts）→ 字符串 user → digest →
    // 最新 user。
    let messages = vec![
        b2_msg("user", "Hi"),
        b2_array_message("历史轮内容（数组形态）"),
        b2_msg("user", "字符串形态历史轮"),
        b2_digest(),
        b2_msg("user", "最新问题"),
    ];
    let body =
        provider.build_request_body(&messages, &b13_tools(), "claude-3", &ChatOptions::default());
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 5, "消息数不变（并块不发生：各消息独立）");
    // 断点锚 = digest（index 3）之前最近的数组消息 = index 1。
    let anchor = &msgs[1];
    assert!(anchor["content"].is_array(), "锚必须是数组形态消息");
    assert_eq!(
        anchor["content"].as_array().unwrap().last().unwrap()["cache_control"]["type"],
        "ephemeral",
        "digest 前最近数组消息的尾块带断点"
    );
    // digest 与最新 user 不打断点（字符串形态也不包装）。
    assert_eq!(
        msgs[3]["content"].as_str().unwrap(),
        "<system-reminder>\n# Current Time\n2026-12-13T00:00:00\n</system-reminder>",
        "digest 字符串 content 逐字节不变"
    );
    assert!(msgs[3]["content"].as_str().is_some(), "digest 不包装成数组");
    assert!(
        body.to_string().matches("cache_control").count() == 2,
        "恰好 2 个断点：tools 尾 + 消息区锚（fixture 无 system 消息）"
    );
}

/// 无 digest（无快照注入的请求）不打消息断点——维持 tools+system 两断点。
#[test]
fn b2_no_digest_no_message_breakpoint() {
    let provider = AnthropicProvider::new(AnthropicConfig {
        cache_breakpoints: true,
        ..Default::default()
    });
    let messages = vec![
        b2_msg("user", "Hi"),
        b2_array_message("数组形态历史轮"),
        b2_msg("user", "最新问题"),
    ];
    let body =
        provider.build_request_body(&messages, &b13_tools(), "claude-3", &ChatOptions::default());
    let msgs = body["messages"].as_array().unwrap();
    for (i, m) in msgs.iter().enumerate() {
        let blocks = m["content"].as_array();
        if let Some(blocks) = blocks {
            for (j, b) in blocks.iter().enumerate() {
                assert!(
                    b.get("cache_control").is_none(),
                    "无 digest 时消息区不得有断点（msgs[{i}] block {j}）"
                );
            }
        }
    }
    // tools 断点照常（fixture 无 system 消息，system 断点由 b13 系列钉）。
    assert_eq!(
        body["tools"].as_array().unwrap().last().unwrap()["cache_control"]["type"],
        "ephemeral"
    );
}

/// digest 前全是字符串消息（纯文本首轮形态）→ 扫描不到数组锚 → 不打消息
/// 断点；字符串消息不被包装（包装改字节 = 下一轮前缀断裂，红线）。
#[test]
fn b2_no_array_anchor_before_digest_skips_message_breakpoint() {
    let provider = AnthropicProvider::new(AnthropicConfig {
        cache_breakpoints: true,
        ..Default::default()
    });
    let messages = vec![
        b2_msg("user", "Hi"),
        b2_digest(),
        b2_msg("user", "最新问题"),
    ];
    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 3, "消息数不变");
    for (i, m) in msgs.iter().enumerate() {
        assert!(
            m["content"].as_str().is_some(),
            "字符串 content 不得被包装成数组（msgs[{i}]）"
        );
    }
    assert!(
        !msgs.iter().any(|m| m.to_string().contains("cache_control")),
        "无数组锚时不打消息断点"
    );
}

/// 扫描方向：digest 紧邻前是字符串消息时向前越过字符串找到最近数组消息
/// （跳过 ≠ 停止）；断点落在数组消息而非字符串消息上。
#[test]
fn b2_scan_skips_string_messages_to_nearest_array_anchor() {
    let provider = AnthropicProvider::new(AnthropicConfig {
        cache_breakpoints: true,
        ..Default::default()
    });
    // 两条数组消息夹字符串：锚必须是**最近**的那条（index 2），不是最早的
    // （index 0）——最早锚会缓存 digest 之后才注入的内容之间的大段动态。
    let messages = vec![
        b2_array_message("更早的数组轮"),
        b2_msg("user", "字符串轮"),
        b2_array_message("最近的数组轮"),
        b2_msg("user", "紧邻字符串轮"),
        b2_digest(),
        b2_msg("user", "最新问题"),
    ];
    let body = provider.build_request_body(&messages, &[], "claude-3", &ChatOptions::default());
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(
        msgs[2]["content"].as_array().unwrap().last().unwrap()["cache_control"]["type"],
        "ephemeral",
        "锚 = digest 前最近的数组消息（index 2）"
    );
    assert!(
        msgs[0]["content"][0].get("cache_control").is_none(),
        "更早的数组消息不打（断点越靠后命中范围越大）"
    );
    assert!(
        msgs[3]["content"].as_str().is_some(),
        "紧邻 digest 的字符串消息不被包装也不打断点"
    );
}

// ---------------------------------------------------------------------------
// F2 端点分派（2026-12-14）：滚动断点仅官方端点启用。GLM 实测（2026-12-14
// 缓存命中率分析抓包 #34）证明官方「cache_control 键不参与前缀哈希」语义
// 在 GLM 兼容端点不成立——滚动断点键被计入前缀，断点随 digest 前移时其后
// 消息全价重算（39K 全价实证）。非官方端点只留 tools+system 两常驻断点。
// ---------------------------------------------------------------------------

/// 非官方端点（GLM 兼容网关）：digest 前有数组锚也不打消息区滚动断点；
/// tools 尾常驻断点保留（GLM 无断点全 miss 画像只对官方手动断点语义成立，
/// GLM 自动前缀缓存靠常驻锚点+自身行为接管消息区）。
#[test]
fn f2_non_official_base_skips_rolling_breakpoint() {
    let provider = AnthropicProvider::new(AnthropicConfig {
        base_url: "http://127.0.0.1:15721".to_string(),
        cache_breakpoints: true,
        ..Default::default()
    });
    let messages = vec![
        b2_msg("user", "Hi"),
        b2_array_message("历史轮内容（数组形态）"),
        b2_digest(),
        b2_msg("user", "最新问题"),
    ];
    let body =
        provider.build_request_body(&messages, &b13_tools(), "claude-3", &ChatOptions::default());
    let msgs = body["messages"].as_array().unwrap();
    assert!(
        !msgs.iter().any(|m| m.to_string().contains("cache_control")),
        "非官方端点消息区不得有任何断点（滚动断点键计入 GLM 前缀=移动伤害）"
    );
    // tools 尾常驻断点照常（位置恒定，无移动伤害）。
    assert_eq!(
        body["tools"].as_array().unwrap().last().unwrap()["cache_control"]["type"],
        "ephemeral",
        "非官方端点 tools 尾断点保留"
    );
}

/// `is_official_anthropic_base` 判定矩阵：空串=官方 lane 默认；官方 host
/// 精确命中（含标准端口剥除、大小写不敏感）；非官方 host / 非标准端口 /
/// 相似域名 / 路径形态一律 false。
#[test]
fn f2_official_base_detection_matrix() {
    assert!(super::is_official_anthropic_base(""), "空串=官方默认 base");
    assert!(super::is_official_anthropic_base(
        "https://api.anthropic.com"
    ));
    assert!(super::is_official_anthropic_base(
        "https://api.anthropic.com/v1"
    ));
    assert!(
        super::is_official_anthropic_base("https://API.Anthropic.COM"),
        "host 大小写不敏感"
    );
    assert!(
        super::is_official_anthropic_base("https://api.anthropic.com:443"),
        "官方标准端口剥除"
    );
    assert!(super::is_official_anthropic_base(
        "http://api.anthropic.com:80"
    ));
    assert!(
        !super::is_official_anthropic_base("http://127.0.0.1:15721"),
        "中转/兼容网关非官方"
    );
    assert!(
        !super::is_official_anthropic_base("https://api.anthropic.com:8443"),
        "非标准端口=不同服务，不构成官方端点"
    );
    assert!(
        !super::is_official_anthropic_base("https://api.anthropic.com.evil.example"),
        "相似域名不命中"
    );
    assert!(
        !super::is_official_anthropic_base("https://not-anthropic.com"),
        "其他 host 非官方"
    );
}

// ===========================================================================
// base_url 构造期归一回归（2026-10-23）：preset 推断默认（anthropic/claude
// 前缀，provider_resolver PROVIDER_PRESETS）带 `/v1` 尾缀，factory 原样传
// AnthropicProvider::new，chat() 再自拼 `/v1/messages` → `/v1/v1/messages`
// 每次 404。归一收在构造边界（new / with_token_source）。
// ===========================================================================

#[test]
fn test_new_normalizes_v1_suffix_base() {
    let provider = AnthropicProvider::new(anth_config("https://api.anthropic.com/v1"));
    assert_eq!(provider.base_url(), "https://api.anthropic.com");
    let provider = AnthropicProvider::new(anth_config("https://proxy.example.com/v1/"));
    assert_eq!(provider.base_url(), "https://proxy.example.com");
}

#[test]
fn test_with_token_source_normalizes_v1_suffix_base() {
    let ts: Box<dyn Fn() -> Result<String, String> + Send + Sync> =
        Box::new(|| Ok("t".to_string()));
    let provider =
        AnthropicProvider::with_token_source(anth_config("https://custom.api.com/v1"), ts);
    assert_eq!(provider.base_url(), "https://custom.api.com");
}

#[tokio::test]
async fn test_v1_suffixed_base_hits_v1_messages_not_v1_v1() {
    let server = MockServer::start().await;
    // 只挂 /v1/messages：归一前请求会打到 /v1/v1/messages（无 mock → 404 → Err）。
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": [{"type": "text", "text": "ok"}],
            "stop_reason": "end_turn",
            "usage": {"input_tokens": 1, "output_tokens": 1}
        })))
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&format!("{}/v1", server.uri())));
    let resp = provider
        .chat(
            &anth_messages(),
            &[],
            "claude-default",
            &ChatOptions::default(),
        )
        .await
        .expect("带 /v1 尾缀的 base 必须归一后命中 /v1/messages，而非 /v1/v1/messages");
    assert_eq!(resp.content, "ok");
}

/// BUG-20261029-153（anthropic lane 同族）：200 后 body 读传输失败（连接
/// 中途断开）→ transport_error（Unknown + "connect error" 前缀，可重试），
/// 而非旧 resp.json() 伪装 Format 不可重试。可读的坏 JSON 仍走
/// from_str→Format，见 test_w4c_anth_chat_invalid_json_maps_format。
#[tokio::test]
async fn test_anth_chat_body_read_error_is_retriable_connect_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        if let Ok((mut sock, _)) = listener.accept() {
            // 先读掉整个请求再 close：Windows 下带未读数据 close 发 RST
            // 会把客户端未读的响应头一起冲掉，错误浮现在 send() 而非
            // body 读——新旧代码在 send() 都映射 transport_error，红证
            // 无区分度（实测踩坑）。读完 → 写半截响应 → 干净 FIN。
            drain_request(&mut sock);
            use std::io::Write;
            let _ = sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 5000\r\n\r\n{\"content\":[{\"type\":\"text\",\"text\":\"par",
            );
        }
    });

    let provider = AnthropicProvider::new(anth_config(&format!("http://{}", addr)));
    let err = provider
        .chat(&anth_messages(), &[], "m", &ChatOptions::default())
        .await
        .unwrap_err();
    match &err {
        FailoverError::Unknown { message, .. } => {
            assert!(
                message.starts_with("connect error"),
                "body read error must map to honest connect error, got: {message}"
            );
        }
        other => panic!("expected Unknown connect error, got {:?}", other),
    }
    assert!(
        err.is_retriable(),
        "fallback chain must keep rotating on body-read transport failure"
    );
}

/// 读满请求（头 + Content-Length 声明的 body 字节），使 close 成为干净 FIN。
/// （与 http_provider_extra_tests::drain_request 同构；两 mod 无共享测试
/// util，按既有惯例各自成套。）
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

// ---------------------------------------------------------------------------
// 思考链捕获（形态②）：非流式 thinking 块提取
// ---------------------------------------------------------------------------

#[test]
fn test_parse_response_thinking_block() {
    // thinking 块收进 reasoning_content，不进 content。
    let data = serde_json::json!({
        "content": [
            {"type": "thinking", "thinking": "  need to check the file first  "},
            {"type": "text", "text": "answer"}
        ],
        "stop_reason": "end_turn"
    });
    let resp = parse_response(&data);
    assert_eq!(resp.content, "answer");
    assert_eq!(
        resp.reasoning_content.as_deref(),
        Some("  need to check the file first  ")
    );
}

#[test]
fn test_parse_response_thinking_and_tool_use_mix() {
    // thinking + tool_use 混合轮（思考后调工具的典型形态）。
    let data = serde_json::json!({
        "content": [
            {"type": "thinking", "thinking": "step one"},
            {"type": "thinking", "thinking": "step two"},
            {"type": "tool_use", "id": "t1", "name": "read_file", "input": {"path": "a.txt"}}
        ],
        "stop_reason": "tool_use"
    });
    let resp = parse_response(&data);
    assert_eq!(resp.finish_reason, "tool_calls");
    assert_eq!(
        resp.reasoning_content.as_deref(),
        Some("step one\n\nstep two")
    );
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.content, "");
}

#[test]
fn test_parse_response_redacted_thinking_skipped() {
    // redacted_thinking（上游加密块）跳过——API 语义即不可解。
    let data = serde_json::json!({
        "content": [
            {"type": "redacted_thinking", "data": "encrypted-blob"},
            {"type": "text", "text": "ok"}
        ],
        "stop_reason": "end_turn"
    });
    let resp = parse_response(&data);
    assert_eq!(resp.content, "ok");
    assert_eq!(resp.reasoning_content, None);
}

#[test]
fn test_parse_response_no_thinking_blocks_none() {
    // 纯文本响应：reasoning_content 恒 None（不造空壳）。
    let data = serde_json::json!({
        "content": [{"type": "text", "text": "plain"}],
        "stop_reason": "end_turn"
    });
    let resp = parse_response(&data);
    assert_eq!(resp.reasoning_content, None);
}

#[test]
fn test_parse_response_empty_thinking_block_none() {
    // 空思考块（whitespace-only）不产壳。
    let data = serde_json::json!({
        "content": [
            {"type": "thinking", "thinking": "   "},
            {"type": "text", "text": "x"}
        ],
        "stop_reason": "end_turn"
    });
    let resp = parse_response(&data);
    assert_eq!(resp.reasoning_content, None);
}

// ---------------------------------------------------------------------------
// S15（2026-11-06 三方对比整改）prompt-cache TTL 可观测：gap 判定纯函数
// 契约 + build_request_body 集成（断点开 = 时间戳被换新；断点关 = 块整体
// 不进，观测面与请求路径同闸）。
// ---------------------------------------------------------------------------

#[test]
fn s15_cache_ttl_gap_warn_pure_contract() {
    // 首次请求（prev=0）恒不预警——无前序就无「闲置」语义。
    assert_eq!(cache_ttl_gap_warn(0, 1_000_000), None);
    // 时间倒流 / 同刻（时钟回拨防御）不预警。
    assert_eq!(cache_ttl_gap_warn(1_000_000, 999_999), None);
    assert_eq!(cache_ttl_gap_warn(1_000_000, 1_000_000), None);
    // gap < TTL 不预警。
    assert_eq!(
        cache_ttl_gap_warn(1_000_000, 1_000_000 + PROMPT_CACHE_TTL_SECS - 1),
        None
    );
    // gap == TTL 预警（闲置恰好到期即失效，>= 语义）。
    assert_eq!(
        cache_ttl_gap_warn(1_000_000, 1_000_000 + PROMPT_CACHE_TTL_SECS),
        Some(PROMPT_CACHE_TTL_SECS)
    );
    // gap > TTL 带真实 gap。
    assert_eq!(
        cache_ttl_gap_warn(1_000_000, 1_000_000 + PROMPT_CACHE_TTL_SECS + 130),
        Some(PROMPT_CACHE_TTL_SECS + 130)
    );
}

#[test]
fn s15_build_request_body_updates_timestamp_when_breakpoints_on() {
    let mut cfg = AnthropicConfig::default();
    cfg.cache_breakpoints = true;
    let provider = AnthropicProvider::new(cfg);
    // 首次 build：prev=0 不预警，但时间戳被换新（>0）。
    assert_eq!(
        provider
            .last_request_ts
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    let _ = provider.build_request_body(
        &[Message {
            role: "user".to_string(),
            content: "hi".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        }],
        &[],
        "claude-x",
        &ChatOptions::default(),
    );
    assert!(
        provider
            .last_request_ts
            .load(std::sync::atomic::Ordering::Relaxed)
            > 0,
        "断点开：build_request_body 必须换新 last_request_ts（S15 观测面接线）"
    );

    // 断点关：块整体不进，时间戳保持 0（观测面与功能面同闸）。
    let mut cfg_off = AnthropicConfig::default();
    cfg_off.cache_breakpoints = false;
    let provider_off = AnthropicProvider::new(cfg_off);
    let _ = provider_off.build_request_body(
        &[Message {
            role: "user".to_string(),
            content: "hi".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        }],
        &[],
        "claude-x",
        &ChatOptions::default(),
    );
    assert_eq!(
        provider_off
            .last_request_ts
            .load(std::sync::atomic::Ordering::Relaxed),
        0,
        "断点关：不进观测块，last_request_ts 保持 0"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261113-163：EOF pending 事件派发（半截流末事件不再静默丢失）
// ---------------------------------------------------------------------------

async fn mount_sse(server: &MockServer, body: &str) {
    Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::path("/v1/messages"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(body),
        )
        .mount(server)
        .await;
}

fn eof_test_provider(base_url: String) -> AnthropicProvider {
    let mut cfg = AnthropicConfig::default();
    cfg.api_key = "test-key".to_string();
    cfg.base_url = base_url;
    AnthropicProvider::new(cfg)
}

fn eof_test_message() -> Message {
    Message {
        role: "user".to_string(),
        content: "hi".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }
}

/// BUG-20261113-163 红证：末事件文本与终结空行之间断流（body 末尾无
/// `\n\n`）时，缓冲里的 pending text_delta 此前被静默丢弃（EOF 合成只补
/// 终态，正文增量丢失）。SSE 规范：EOF 时 pending 事件必须派发。修复后
/// EOF drain 补虚拟终结空行，残余尾经同一分派体正常发射。
#[tokio::test]
async fn test_chat_stream_eof_drains_truncated_pending_event() {
    let server = MockServer::start().await;
    let provider = eof_test_provider(server.uri());

    let sse_body = concat!(
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"keep\"}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"-tail\"}}"
    );
    mount_sse(&server, sse_body).await;

    let mut rx = provider.chat_stream(
        &[eof_test_message()],
        &[],
        "claude-x",
        &ChatOptions::default(),
    );

    let mut deltas = String::new();
    let mut finals = 0;
    while let Some(chunk_result) = rx.recv().await {
        match chunk_result {
            Ok(chunk) => {
                deltas.push_str(&chunk.delta);
                if chunk.finish_reason.is_some() {
                    finals += 1;
                }
            }
            Err(e) => panic!("unexpected stream error: {:?}", e),
        }
    }
    assert_eq!(
        deltas, "keep-tail",
        "truncated final event content must be dispatched at EOF (BUG-20261113-163)"
    );
    assert_eq!(finals, 1, "exactly one synthesized terminal chunk");
}

/// BUG-20261113-163 红证（usage/stop_reason 变体）：截断发生在
/// message_delta 与终结空行之间时，真实 stop_reason（end_turn）与
/// output_tokens（21）此前整帧丢失——EOF 合成拿默认值（stop_reason 空、
/// output=0）。修复后该帧经 EOF drain 正常派发更新状态，EOF 合成按真实
/// 值出终态（end_turn→stop 归一 + usage 10+21=31）。
#[tokio::test]
async fn test_chat_stream_eof_drains_truncated_message_delta_usage_survives() {
    let server = MockServer::start().await;
    let provider = eof_test_provider(server.uri());

    let sse_body = concat!(
        "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":10}}}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"body\"}}\n\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":21}}"
    );
    mount_sse(&server, sse_body).await;

    let mut rx = provider.chat_stream(
        &[eof_test_message()],
        &[],
        "claude-x",
        &ChatOptions::default(),
    );

    let mut deltas = String::new();
    let mut finals = 0;
    let mut terminal_usage: Option<(i64, i64)> = None;
    let mut terminal_finish: Option<String> = None;
    while let Some(chunk_result) = rx.recv().await {
        match chunk_result {
            Ok(chunk) => {
                deltas.push_str(&chunk.delta);
                if chunk.finish_reason.is_some() {
                    finals += 1;
                    terminal_finish = chunk.finish_reason.clone();
                    if let Some(usage) = chunk.usage.as_ref() {
                        terminal_usage = Some((usage.prompt_tokens, usage.completion_tokens));
                    }
                }
            }
            Err(e) => panic!("unexpected stream error: {:?}", e),
        }
    }
    assert_eq!(deltas, "body");
    assert_eq!(finals, 1, "exactly one synthesized terminal chunk");
    assert_eq!(terminal_finish.as_deref(), Some("stop"));
    assert_eq!(
        terminal_usage,
        Some((10, 21)),
        "usage from the truncated message_delta must reach the terminal chunk (BUG-20261113-163)"
    );
}

// BUG-20261119-175：服务器可控 usage i64 满量级——裸加曾 debug panic /
// release 回绕负 total 流入计价。
#[test]
fn test_final_chunk_hostile_usage_saturates_no_panic() {
    let chunk = anthropic_final_chunk(
        Some("end_turn"),
        &[],
        &HashMap::new(),
        Some(i64::MAX),
        Some(i64::MAX),
        Some(i64::MAX),
        Some(i64::MAX),
        None,
    );
    let u = chunk.usage.expect("usage 应存在");
    assert_eq!(u.total_tokens, i64::MAX, "饱和加钳在 i64::MAX");
}

#[test]
fn test_parse_response_hostile_usage_saturates_no_panic() {
    let data = serde_json::json!({
        "content": [{ "type": "text", "text": "hi" }],
        "stop_reason": "end_turn",
        "usage": {
            "input_tokens": 9223372036854775807i64,
            "output_tokens": 9223372036854775807i64,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": 0
        }
    });
    let resp = parse_response(&data);
    let u = resp.usage.expect("usage 应存在");
    assert_eq!(u.total_tokens, i64::MAX, "饱和加钳在 i64::MAX");
}

// ===========================================================================
// R2099（BUG-20261121-013/014）：content_block_start.input 物化种子 +
// anthropic lane 文本形态工具调用修复出口
// ===========================================================================

fn one_tool(name: &str) -> Vec<ToolDefinition> {
    vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: name.to_string(),
            description: "test tool".to_string(),
            parameters: serde_json::json!({"type": "object", "properties": {}}),
        },
    }]
}

/// BUG-20261121-013：部分中继（cc-switch 类）把完整参数物化在
/// content_block_start.tool_use.input 且不发 input_json_delta——官方 wire
/// 恒空对象、参数走 delta，旧实现只认 delta → 参数恒落 "{}"。种子兜底。
#[tokio::test]
async fn test_stream_start_input_seed_reaches_tool_arguments() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({"stream": true})))
        .respond_with(sse_response(concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_file\",\"input\":{\"path\":\"C:/x.txt\"}}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let mut cfg = anth_config(&server.uri());
    cfg.stream_mode = "yes".to_string();
    let provider = AnthropicProvider::new(cfg);
    let resp = provider
        .chat(
            &anth_messages(),
            &one_tool("read_file"),
            "m",
            &ChatOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(resp.finish_reason, "tool_calls");
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].id, "toolu_1");
    assert_eq!(
        resp.tool_calls[0].function.as_ref().unwrap().arguments,
        r#"{"path":"C:/x.txt"}"#,
        "start.input 物化种子必须落到 arguments（中继不发 input_json_delta 的形态）"
    );
}

/// 混合形态守卫：start.input 种子与 input_json_delta 同在时 delta 累积
/// 优先（两种来源绝不拼接——拼接会产生非法 JSON 参数）。
#[tokio::test]
async fn test_stream_delta_wins_over_start_input_seed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({"stream": true})))
        .respond_with(sse_response(concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu_2\",\"name\":\"read_file\",\"input\":{\"path\":\"SEED\"}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"path\\\":\\\"DELTA\\\"}\"}}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\"}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n",
        )))
        .expect(1)
        .mount(&server)
        .await;

    let mut cfg = anth_config(&server.uri());
    cfg.stream_mode = "yes".to_string();
    let provider = AnthropicProvider::new(cfg);
    let resp = provider
        .chat(
            &anth_messages(),
            &one_tool("read_file"),
            "m",
            &ChatOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(
        resp.tool_calls[0].function.as_ref().unwrap().arguments,
        r#"{"path":"DELTA"}"#,
        "delta 与种子同在时 delta 优先，不拼接"
    );
}

/// BUG-20261121-014（stream=yes 臂）：claude 协议中继后面的小模型文本
/// 发射工具调用——聚合出口与非流式同一修复语义（白名单过滤）。
#[tokio::test]
async fn test_stream_yes_repairs_text_tool_calls() {
    let server = MockServer::start().await;
    let call_json = json!([
        {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}
    ]);
    let text = format!("```json\n{}\n```", call_json);
    let data_line = json!({
        "type": "content_block_delta",
        "index": 0,
        "delta": {"type": "text_delta", "text": text}
    })
    .to_string();
    let body = format!(
        "event: message_start\ndata: {{\"type\":\"message_start\",\"message\":{{}}}}\n\nevent: content_block_delta\ndata: {}\n\nevent: message_delta\ndata: {{\"type\":\"message_delta\",\"delta\":{{\"stop_reason\":\"end_turn\"}}}}\n\nevent: message_stop\ndata: {{\"type\":\"message_stop\"}}\n\n",
        data_line
    );
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .and(body_partial_json(json!({"stream": true})))
        .respond_with(sse_response(&body))
        .expect(1)
        .mount(&server)
        .await;

    let mut cfg = anth_config(&server.uri());
    cfg.stream_mode = "yes".to_string();
    let provider = AnthropicProvider::new(cfg);
    let resp = provider
        .chat(
            &anth_messages(),
            &one_tool("read_file"),
            "m",
            &ChatOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp.finish_reason, "tool_calls",
        "恢复成功必须强改 finish_reason（聚合出口与非流式同语义）"
    );
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(
        resp.tool_calls[0].function.as_ref().unwrap().name,
        "read_file"
    );
}

/// BUG-20261121-014（非流式臂）：wire 无 tool_use 块时从 content 恢复；
/// 白名单外的名字不恢复（宁可不修复不可误修复）。
#[tokio::test]
async fn test_non_stream_repairs_text_tool_calls_whitelist() {
    let server = MockServer::start().await;
    let call_json = json!([
        {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"},
        {"name": "not_a_real_tool", "arguments": "{}"}
    ]);
    let content_text = format!("```json\n{}\n```", call_json);
    Mock::given(method("POST"))
        .and(path("/v1/messages"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "content": [{"type": "text", "text": content_text}],
            "stop_reason": "end_turn",
        })))
        .mount(&server)
        .await;

    let provider = AnthropicProvider::new(anth_config(&server.uri()));
    let resp = provider
        .chat(
            &anth_messages(),
            &one_tool("read_file"),
            "m",
            &ChatOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!(resp.finish_reason, "tool_calls");
    assert_eq!(resp.tool_calls.len(), 1, "白名单外的伪调用必须被滤掉");
    assert_eq!(
        resp.tool_calls[0].function.as_ref().unwrap().name,
        "read_file"
    );
}

// R2099 横向排查（BUG-20261121-016 同族）：anthropic lane 两处 usage
// 构造点负值钳 0——敌意/故障端点负报数不流入计价。
#[test]
fn test_final_chunk_negative_usage_clamped() {
    let mut pending = HashMap::new();
    pending.insert(
        0usize,
        (
            "t1".to_string(),
            "read_file".to_string(),
            String::new(),
            None,
        ),
    );
    let chunk = anthropic_final_chunk(
        Some("tool_use"),
        &[0],
        &pending,
        Some(-5),
        Some(-3),
        Some(-2),
        Some(-1),
        None,
    );
    let u = chunk.usage.expect("usage 应存在");
    assert_eq!(u.prompt_tokens, 0);
    assert_eq!(u.completion_tokens, 0);
    assert_eq!(u.total_tokens, 0);
    assert_eq!(u.cache_creation_tokens, Some(0));
    assert_eq!(u.cache_read_tokens, Some(0));
}

#[test]
fn test_parse_response_negative_usage_clamped() {
    let data = serde_json::json!({
        "content": [{ "type": "text", "text": "hi" }],
        "stop_reason": "end_turn",
        "usage": {
            "input_tokens": -9,
            "output_tokens": -7,
            "cache_creation_input_tokens": -1,
            "cache_read_input_tokens": -2
        }
    });
    let resp = parse_response(&data);
    let u = resp.usage.expect("usage 应存在");
    assert_eq!(u.prompt_tokens, 0);
    assert_eq!(u.completion_tokens, 0);
    assert_eq!(u.total_tokens, 0);
    assert_eq!(u.cache_creation_tokens, Some(0));
    assert_eq!(u.cache_read_tokens, Some(0));
}
