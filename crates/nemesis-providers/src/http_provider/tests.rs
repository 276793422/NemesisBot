use super::*;

/// 回归钉：SSE `data` 字段名后空格可选（规范语义）——此前
/// 只认 `"data: "` 带空格形态，无空格上游（`data:{...}`，合规服务存在）
/// 事件全被跳过 → 流式回复静默变空。anthropic lane 双臂 / codex lane
/// strip_prefix 单臂早已兼容，本 lane 是唯一缺口。
/// 多行 `data:` 行按规范拼接为单一载荷（每行值后接
/// 换行，serde_json 容忍）；旧行为逐行独立解析会把按行拆分的 JSON 拆碎。
#[test]
fn data_payload_recognizes_both_space_forms() {
    // 带空格（主流形态）。
    assert_eq!(
        data_payload("data: {\"a\":1}"),
        Some(r#"{"a":1}"#.to_string() + "\n")
    );
    // 无空格（规范允许；回归目标形态）。
    assert_eq!(
        data_payload("data:{\"a\":1}"),
        Some(r#"{"a":1}"#.to_string() + "\n")
    );
    // 混排：两种形态同块共存，按行保序拼接为单一载荷。
    assert_eq!(
        data_payload("data: {\"i\":0}\ndata:{\"i\":1}"),
        Some("{\"i\":0}\n{\"i\":1}\n".to_string())
    );
    // [DONE] 无空格形态同样可达 trim 判定。
    assert_eq!(data_payload("data:[DONE]"), Some("[DONE]\n".to_string()));
}

#[test]
fn data_payload_ignores_non_data_lines() {
    // event:/id:/注释行/空行不产载荷；行尾 CRLF 由 trim 消化。
    assert_eq!(
        data_payload("event: message\nid: 1\n: keep-alive\n\n"),
        None
    );
    assert_eq!(
        data_payload("event: delta\r\ndata: {\"x\":1}\r\n"),
        Some(r#"{"x":1}"#.to_string() + "\n")
    );
    // 多空格形态：strip 掉一个约定空格后交下游 serde（容忍前导空白）。
    assert_eq!(
        data_payload("data:  {\"a\":1}"),
        Some(r#" {"a":1}"#.to_string() + "\n")
    );
}

/// 功能钉：按行拆分发送的 JSON（pretty-print SSE 形态）
/// 拼接后可完整解析——旧行为逐行独立解析，每行 from_str 失败 continue
/// 静默丢全部内容。
#[test]
fn data_payload_joins_multiline_json() {
    let block = "data: {\ndata: \"choices\":[{\"delta\":{\"content\":\"hi\"}}]\ndata: }";
    let payload = data_payload(block).unwrap();
    let parsed: serde_json::Value =
        serde_json::from_str(&payload).expect("multi-line data must reassemble into valid JSON");
    assert_eq!(parsed["choices"][0]["delta"]["content"], "hi");
}

#[test]
fn test_build_request_body() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: "Hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: std::collections::HashMap::new(),
    }];

    let body = provider.build_request_body(&messages, &[], "gpt-4", &ChatOptions::default(), false);
    assert_eq!(body["model"], "gpt-4");
    assert_eq!(body["messages"][0]["role"], "user");
}

#[test]
fn test_deepseek_thinking_disabled_workaround_characterization() {
    // Characterization: deepseek + tools must NOT inject `thinking:disabled`.
    // The previous workaround (which did) was removed — it dropped
    // reasoning_content from the response while the API still required it to be
    // replayed in multi-turn history → HTTP 400. Thinking now runs normally.
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.example.com/v1".to_string(),
        api_key: "k".to_string(),
        default_model: "deepseek-v4-flash".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "read_file".to_string(),
            description: "Read".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];

    // deepseek + tools → thinking must NOT be disabled. The previous
    // `thinking:{type:disabled}` workaround was REMOVED: it put
    // deepseek-v4-flash in an inconsistent state (response dropped
    // reasoning_content, yet the API still required it to be replayed in
    // multi-turn history → HTTP 400 "reasoning_content must be passed back").
    // Thinking now runs normally so the response carries reasoning_content.
    let body = provider.build_request_body(
        &[],
        &tools,
        "deepseek-v4-flash",
        &ChatOptions::default(),
        false,
    );
    assert!(
        body.get("thinking").is_none(),
        "deepseek + tools must NOT disable thinking (workaround removed)"
    );

    // deepseek + NO tools → thinking NOT set (workaround is tools-gated).
    let body = provider.build_request_body(
        &[],
        &[],
        "deepseek-v4-flash",
        &ChatOptions::default(),
        false,
    );
    assert!(
        body.get("thinking").is_none(),
        "deepseek without tools should not set thinking"
    );

    // non-deepseek + tools → thinking NOT set.
    let body = provider.build_request_body(&[], &tools, "gpt-4", &ChatOptions::default(), false);
    assert!(
        body.get("thinking").is_none(),
        "non-deepseek models must never get thinking disabled"
    );
}

#[test]
fn test_build_request_with_tools() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];

    let body = provider.build_request_body(
        &[],
        &tools,
        "gpt-4",
        &ChatOptions {
            temperature: Some(0.7),
            max_tokens: Some(1000),
            ..Default::default()
        },
        false,
    );
    assert!(body.get("tools").is_some());
    assert_eq!(body["temperature"], 0.7);
    assert_eq!(body["max_tokens"], 1000);
}

#[test]
fn test_normalize_model() {
    assert_eq!(HttpProvider::normalize_model("openai/gpt-4"), "gpt-4");
    assert_eq!(HttpProvider::normalize_model("gpt4"), "gpt-4");
    assert_eq!(HttpProvider::normalize_model("gpt-4o"), "gpt-4o");
    assert_eq!(HttpProvider::normalize_model("gpt4o"), "gpt-4o");
    assert_eq!(
        HttpProvider::normalize_model("claude3"),
        "claude-3-sonnet-20240229"
    );
    assert_eq!(
        HttpProvider::normalize_model("anthropic/claude3-opus"),
        "claude-3-opus-20240229"
    );
    assert_eq!(
        HttpProvider::normalize_model("my-custom-model"),
        "my-custom-model"
    );
    assert_eq!(HttpProvider::normalize_model("  gpt-4  "), "gpt-4");
}

#[test]
fn test_uses_completion_tokens() {
    assert!(HttpProvider::uses_completion_tokens("o1-preview"));
    assert!(HttpProvider::uses_completion_tokens("o3-mini"));
    assert!(HttpProvider::uses_completion_tokens("gpt-5-turbo"));
    assert!(HttpProvider::uses_completion_tokens("glm-4"));
    assert!(!HttpProvider::uses_completion_tokens("gpt-4"));
    assert!(!HttpProvider::uses_completion_tokens("claude-3"));
}

#[test]
fn test_build_request_body_normalizes_model() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let body =
        provider.build_request_body(&[], &[], "openai/gpt-4", &ChatOptions::default(), false);
    assert_eq!(body["model"], "gpt-4");
}

#[test]
fn test_build_request_body_o1_no_temperature() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "o1".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let body = provider.build_request_body(
        &[],
        &[],
        "o1-preview",
        &ChatOptions {
            temperature: Some(0.7),
            ..Default::default()
        },
        false,
    );
    // o1 models should NOT have temperature
    assert!(body.get("temperature").is_none());
}

// ============================================================
// Additional tests for missing coverage
// ============================================================

#[test]
fn test_http_provider_config_serialization() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "sk-test".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 60,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let json = serde_json::to_string(&config).unwrap();
    let deserialized: HttpProviderConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.name, "test");
    assert_eq!(deserialized.api_key, "sk-test");
    assert_eq!(deserialized.timeout_secs, 60);
}

#[test]
fn test_http_provider_config_with_proxy() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: Some("http://proxy:8080".to_string()),
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    // Should not panic when creating with proxy
    let _provider = HttpProvider::new(config);
}

#[test]
fn test_http_provider_config_with_headers() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: {
            let mut h = HashMap::new();
            h.insert("X-Custom".to_string(), "value".to_string());
            h
        },
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let _provider = HttpProvider::new(config);
}

#[test]
fn test_normalize_model_aliases() {
    assert_eq!(HttpProvider::normalize_model("gpt4"), "gpt-4");
    assert_eq!(HttpProvider::normalize_model("gpt4o"), "gpt-4o");
    assert_eq!(HttpProvider::normalize_model("gpt4-turbo"), "gpt-4-turbo");
    assert_eq!(
        HttpProvider::normalize_model("gpt35-turbo"),
        "gpt-3.5-turbo"
    );
    assert_eq!(
        HttpProvider::normalize_model("claude3"),
        "claude-3-sonnet-20240229"
    );
    assert_eq!(
        HttpProvider::normalize_model("claude3-opus"),
        "claude-3-opus-20240229"
    );
    assert_eq!(
        HttpProvider::normalize_model("claude3-sonnet"),
        "claude-3-sonnet-20240229"
    );
    assert_eq!(
        HttpProvider::normalize_model("claude3-haiku"),
        "claude-3-haiku-20240307"
    );
}

#[test]
fn test_normalize_model_preserves_unknown() {
    assert_eq!(
        HttpProvider::normalize_model("my-custom-model"),
        "my-custom-model"
    );
    assert_eq!(
        HttpProvider::normalize_model("deepseek-chat"),
        "deepseek-chat"
    );
}

#[test]
fn test_normalize_model_strips_prefix() {
    assert_eq!(HttpProvider::normalize_model("openai/gpt-4"), "gpt-4");
    assert_eq!(
        HttpProvider::normalize_model("anthropic/claude-3"),
        "claude-3"
    );
    assert_eq!(
        HttpProvider::normalize_model("deepseek/deepseek-chat"),
        "deepseek-chat"
    );
}

#[test]
fn test_normalize_model_whitespace() {
    assert_eq!(HttpProvider::normalize_model("  gpt-4  "), "gpt-4");
    assert_eq!(HttpProvider::normalize_model("  openai/gpt-4  "), "gpt-4");
}

#[test]
fn test_uses_completion_tokens_various() {
    assert!(HttpProvider::uses_completion_tokens("o1-preview"));
    assert!(HttpProvider::uses_completion_tokens("o1-mini"));
    assert!(HttpProvider::uses_completion_tokens("o3-mini"));
    assert!(HttpProvider::uses_completion_tokens("o3-high"));
    assert!(HttpProvider::uses_completion_tokens("gpt-5"));
    assert!(HttpProvider::uses_completion_tokens("gpt-5-turbo"));
    assert!(HttpProvider::uses_completion_tokens("glm-4"));
    assert!(HttpProvider::uses_completion_tokens("glm-4-plus"));
    assert!(!HttpProvider::uses_completion_tokens("gpt-4"));
    assert!(!HttpProvider::uses_completion_tokens("gpt-4o"));
    assert!(!HttpProvider::uses_completion_tokens("claude-3"));
    assert!(!HttpProvider::uses_completion_tokens("deepseek-chat"));
}

/// BUG-20261208-048 回归锁：裸名 o1/o3 与 o4 系列此前漏识别
/// （starts_with("o1-")/("o3-") 带连字符口径，且无 o4 臂）→ 误发
/// max_tokens，OpenAI 端点 400。修复后无连字符前缀 + o4 臂全命中。
#[test]
fn test_uses_completion_tokens_bare_and_o4_family() {
    // 裸名（无后缀）——OpenAI 官方模型阵容真实形态
    assert!(HttpProvider::uses_completion_tokens("o1"));
    assert!(HttpProvider::uses_completion_tokens("o3"));
    // o4 系列整族（此前零臂命中）
    assert!(HttpProvider::uses_completion_tokens("o4"));
    assert!(HttpProvider::uses_completion_tokens("o4-mini"));
    assert!(HttpProvider::uses_completion_tokens("O4-MINI")); // 大小写不敏感
    // 前缀形态经 normalize 剥离后命中（真实调用链：build_request_body
    // 先 normalize 再判定——uses_completion_tokens 消费 normalized 裸名）
    let normalized = HttpProvider::normalize_model("openai/o1");
    assert!(HttpProvider::uses_completion_tokens(&normalized));
    // 误命中防线：o1/o3/o4 词根不吞其他常见模型名
    assert!(!HttpProvider::uses_completion_tokens("gpt-4o"));
    assert!(!HttpProvider::uses_completion_tokens("ollama/llama3"));
    assert!(!HttpProvider::uses_completion_tokens("grok-1"));
}

/// BUG-20261208-048 回归锁（temperature 豁免同款口径）：裸名 o1/o3 与
/// o4-mini 不发 temperature（reasoning 系端点 400）；非 o 系照发。
#[test]
fn test_build_request_body_temperature_o_family_exemption() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);
    for model in ["o1", "o3", "o4-mini", "o1-preview"] {
        let body = provider.build_request_body(
            &[],
            &[],
            model,
            &ChatOptions {
                temperature: Some(0.7),
                ..Default::default()
            },
            false,
        );
        assert!(
            body.get("temperature").is_none(),
            "model {model} must not carry temperature"
        );
    }
    let body = provider.build_request_body(
        &[],
        &[],
        "gpt-4",
        &ChatOptions {
            temperature: Some(0.7),
            ..Default::default()
        },
        false,
    );
    assert_eq!(body["temperature"], serde_json::json!(0.7));
}

#[test]
fn test_build_request_body_completion_tokens() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    // o1 model should use max_completion_tokens
    let body = provider.build_request_body(
        &[],
        &[],
        "o1-preview",
        &ChatOptions {
            max_tokens: Some(4096),
            ..Default::default()
        },
        false,
    );
    assert!(body.get("max_completion_tokens").is_some());
    assert!(body.get("max_tokens").is_none());
    assert_eq!(body["max_completion_tokens"], 4096);
}

#[test]
fn test_build_request_body_regular_max_tokens() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    // Regular model uses max_tokens
    let body = provider.build_request_body(
        &[],
        &[],
        "gpt-4",
        &ChatOptions {
            max_tokens: Some(2048),
            ..Default::default()
        },
        false,
    );
    assert!(body.get("max_tokens").is_some());
    assert!(body.get("max_completion_tokens").is_none());
    assert_eq!(body["max_tokens"], 2048);
}

#[test]
fn test_build_request_body_top_p() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let body = provider.build_request_body(
        &[],
        &[],
        "gpt-4",
        &ChatOptions {
            top_p: Some(0.9),
            ..Default::default()
        },
        false,
    );
    assert_eq!(body["top_p"], 0.9);
}

#[test]
fn test_build_request_body_stop() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let body = provider.build_request_body(
        &[],
        &[],
        "gpt-4",
        &ChatOptions {
            stop: Some(vec!["stop1".to_string(), "stop2".to_string()]),
            ..Default::default()
        },
        false,
    );
    assert!(body.get("stop").is_some());
}

#[test]
fn test_build_request_body_no_optional_fields() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let body = provider.build_request_body(&[], &[], "gpt-4", &ChatOptions::default(), false);
    assert!(body.get("temperature").is_none());
    assert!(body.get("max_tokens").is_none());
    assert!(body.get("top_p").is_none());
    assert!(body.get("stop").is_none());
    assert!(body.get("tools").is_none());
}

#[test]
fn test_build_request_body_kimi_temperature() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    // Kimi models should auto-set temperature=1.0 when not specified
    let body = provider.build_request_body(&[], &[], "moonshot-v1", &ChatOptions::default(), false);
    // "moonshot" triggers Kimi logic
    assert_eq!(body["temperature"], 1.0);
}

#[test]
fn test_build_request_body_preserve_prefix() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: true,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let body =
        provider.build_request_body(&[], &[], "openai/gpt-4", &ChatOptions::default(), false);
    assert_eq!(body["model"], "openai/gpt-4");
}

#[test]
fn test_build_request_body_o3_no_temperature() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let body = provider.build_request_body(
        &[],
        &[],
        "o3-mini",
        &ChatOptions {
            temperature: Some(0.5),
            ..Default::default()
        },
        false,
    );
    assert!(body.get("temperature").is_none());
}

#[test]
fn test_default_model_and_name() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "my-provider".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4o".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);
    assert_eq!(provider.default_model(), "gpt-4o");
    assert_eq!(provider.name(), "my-provider");
}

#[test]
fn test_build_request_body_with_multiple_messages() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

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
            content: "Hello".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "assistant".to_string(),
            content: "Hi".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "user".to_string(),
            content: "How are you?".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ];

    let body = provider.build_request_body(&messages, &[], "gpt-4", &ChatOptions::default(), false);
    assert_eq!(body["messages"].as_array().unwrap().len(), 4);
}

// --- StreamChunk tests ---

#[test]
fn test_stream_chunk_serialize() {
    let chunk = StreamChunk {
        delta: "Hello".to_string(),
        tool_calls: vec![],
        finish_reason: None,
        usage: None,
        reasoning_content: None,
    };
    let json = serde_json::to_string(&chunk).unwrap();
    assert!(json.contains("Hello"));
    assert!(!json.contains("finish_reason"));
}

#[test]
fn test_stream_chunk_with_finish() {
    let chunk = StreamChunk {
        delta: String::new(),
        tool_calls: vec![],
        finish_reason: Some("stop".to_string()),
        usage: Some(UsageInfo {
            prompt_tokens: 10,
            completion_tokens: 20,
            total_tokens: 30,
            cached_tokens: None,
            cache_creation_tokens: None,
            cache_read_tokens: None,
            reasoning_tokens: None,
        }),
        reasoning_content: None,
    };
    let json = serde_json::to_string(&chunk).unwrap();
    assert!(json.contains("stop"));
    assert!(json.contains("30"));
}

#[test]
fn test_stream_chunk_with_tool_calls() {
    let chunk = StreamChunk {
        delta: String::new(),
        tool_calls: vec![ToolCall {
            id: "call_123".to_string(),
            call_type: Some("function".to_string()),
            function: Some(FunctionCall {
                name: "read_file".to_string(),
                arguments: r#"{"path": "/test"}"#.to_string(),
            }),
            name: None,
            arguments: None,
        }],
        finish_reason: Some("tool_calls".to_string()),
        usage: None,
        reasoning_content: None,
    };
    let json = serde_json::to_string(&chunk).unwrap();
    assert!(json.contains("call_123"));
    assert!(json.contains("read_file"));
    assert!(json.contains("tool_calls"));
}

#[test]
fn test_stream_chunk_deserialize() {
    let json = r#"{"delta":" world","tool_calls":[],"finish_reason":null}"#;
    let chunk: StreamChunk = serde_json::from_str(json).unwrap();
    assert_eq!(chunk.delta, " world");
    assert!(chunk.tool_calls.is_empty());
    assert!(chunk.finish_reason.is_none());
}

#[tokio::test]
async fn test_chat_stream_returns_channel() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:1".to_string(), // non-existent
        api_key: "test".to_string(),
        default_model: "test".to_string(),
        timeout_secs: 1,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: std::collections::HashMap::new(),
    }];

    let mut rx = provider.chat_stream(&messages, &[], "test", &ChatOptions::default());

    // Should eventually get an error (connection refused / timeout).
    // Use tokio::time:timeout to avoid hanging.
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await;

    // The channel should return something (likely an error).
    match result {
        Ok(Some(Err(_))) => { /* expected — connection error */ }
        Ok(Some(Ok(chunk))) => {
            // Got a chunk — unlikely with port 1, but not a failure
            assert!(!chunk.delta.is_empty() || chunk.finish_reason.is_some());
        }
        Ok(None) => { /* channel closed */ }
        Err(_) => { /* timeout — acceptable, the spawned task might be slow */ }
    }
}

// ============================================================
// Additional coverage tests
// ============================================================

#[test]
fn test_build_request_body_empty_model_stays_empty() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4o".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    // Empty model string stays empty after normalize (no special handling)
    let body = provider.build_request_body(&[], &[], "", &ChatOptions::default(), false);
    assert_eq!(body["model"], "");
}

#[test]
fn test_build_request_body_with_stop_strings() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let body = provider.build_request_body(
        &[],
        &[],
        "gpt-4",
        &ChatOptions {
            stop: Some(vec!["\n\n".to_string(), "END".to_string()]),
            ..Default::default()
        },
        false,
    );
    let stop = body["stop"].as_array().unwrap();
    assert_eq!(stop.len(), 2);
    assert_eq!(stop[0], "\n\n");
    assert_eq!(stop[1], "END");
}

#[test]
fn test_normalize_model_deepseek() {
    assert_eq!(
        HttpProvider::normalize_model("deepseek-chat"),
        "deepseek-chat"
    );
    assert_eq!(
        HttpProvider::normalize_model("deepseek/deepseek-chat"),
        "deepseek-chat"
    );
}

#[test]
fn test_normalize_model_gpt35_aliases() {
    assert_eq!(
        HttpProvider::normalize_model("gpt35-turbo"),
        "gpt-3.5-turbo"
    );
    // "gpt35" without -turbo is not an alias, stays as-is
    assert_eq!(HttpProvider::normalize_model("gpt35"), "gpt35");
}

#[test]
fn test_normalize_model_o_series() {
    assert_eq!(HttpProvider::normalize_model("o1"), "o1");
    assert_eq!(HttpProvider::normalize_model("o3-mini"), "o3-mini");
}

#[test]
fn test_uses_completion_tokens_negative_cases() {
    assert!(!HttpProvider::uses_completion_tokens("gpt-3.5-turbo"));
    assert!(!HttpProvider::uses_completion_tokens("gpt-4"));
    assert!(!HttpProvider::uses_completion_tokens("gpt-4o"));
    assert!(!HttpProvider::uses_completion_tokens("gpt-4o-mini"));
    assert!(!HttpProvider::uses_completion_tokens("claude-3-sonnet"));
    assert!(!HttpProvider::uses_completion_tokens("deepseek-chat"));
}

#[test]
fn test_http_provider_new_creates_client() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.example.com/v1".to_string(),
        api_key: "key".to_string(),
        default_model: "model".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);
    assert_eq!(provider.default_model(), "model");
    assert_eq!(provider.name(), "test");
}

#[test]
fn test_http_provider_config_with_multiple_headers() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: {
            let mut h = HashMap::new();
            h.insert("X-Api-Key".to_string(), "abc123".to_string());
            h.insert("X-Request-Id".to_string(), "req-1".to_string());
            h.insert("Authorization".to_string(), "Bearer override".to_string());
            h
        },
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);
    assert_eq!(provider.name(), "test");
}

#[test]
fn test_build_request_body_with_tool_calls_message() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "assistant".to_string(),
        content: "".into(),
        tool_calls: vec![ToolCall {
            id: "call_1".to_string(),
            call_type: Some("function".to_string()),
            function: Some(FunctionCall {
                name: "read_file".to_string(),
                arguments: r#"{"path":"/test.txt"}"#.to_string(),
            }),
            name: None,
            arguments: None,
        }],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: std::collections::HashMap::new(),
    }];

    let body = provider.build_request_body(&messages, &[], "gpt-4", &ChatOptions::default(), false);
    let msg = &body["messages"][0];
    assert!(msg.get("tool_calls").is_some());
    let tc = msg["tool_calls"].as_array().unwrap();
    assert_eq!(tc.len(), 1);
    assert_eq!(tc[0]["function"]["name"], "read_file");
}

#[test]
fn test_build_request_body_with_tool_result_message() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "tool".to_string(),
        content: "file contents here".into(),
        tool_calls: vec![],
        tool_call_id: Some("call_1".to_string()),
        timestamp: None,
        reasoning_content: None,
        extra: std::collections::HashMap::new(),
    }];

    let body = provider.build_request_body(&messages, &[], "gpt-4", &ChatOptions::default(), false);
    let msg = &body["messages"][0];
    assert_eq!(msg["role"], "tool");
    assert_eq!(msg["tool_call_id"], "call_1");
    assert_eq!(msg["content"], "file contents here");
}

#[test]
fn test_build_request_body_kimi_with_custom_temperature() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    // Kimi model with explicit temperature should keep it
    let body = provider.build_request_body(
        &[],
        &[],
        "moonshot-v1",
        &ChatOptions {
            temperature: Some(0.5),
            ..Default::default()
        },
        false,
    );
    assert_eq!(body["temperature"], 0.5);
}

#[test]
fn test_http_provider_config_default_model_accessor() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "my-provider".to_string(),
        base_url: "https://api.custom.com".to_string(),
        api_key: "key".to_string(),
        default_model: "custom-model".to_string(),
        timeout_secs: 60,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: true,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);
    assert_eq!(provider.default_model(), "custom-model");
}

// ============================================================
// Integration-style tests for chat() method
// ============================================================

#[tokio::test]
async fn test_chat_connection_error() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:1".to_string(), // non-existent
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        // 10s：本机（过滤器驱动环境）回环连接拒绝延迟可达 ~2s，1s 会先
        // 触发真超时（那是另一条错误路径）；拒绝先浮出才落到被测的 connect error。
        timeout_secs: 10,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let result = provider
        .chat(&messages, &[], "gpt-4", &ChatOptions::default())
        .await;
    assert!(result.is_err());
    match result {
        // 诚实传输错误映射：reqwest 连接失败（非超时）不再伪装成
        // Timeout，落 Unknown + "connect error" 前缀（provider/model 编进
        // message——Unknown 变体无 model 槽位）。
        Err(FailoverError::Unknown { provider, message }) => {
            assert_eq!(provider, "test");
            assert!(message.starts_with("connect error"), "got: {message}");
            assert!(
                message.contains("gpt-4"),
                "model must be in message: {message}"
            );
        }
        Err(other) => panic!("Expected connect error, got: {:?}", other),
        Ok(_) => panic!("Expected error for non-existent server"),
    }
}

#[tokio::test]
async fn test_chat_http_401_error() {
    // Use mock-server pattern via reqwest::Response:builder
    // We'll test error handling logic by simulating HTTP errors

    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:12345".to_string(), // non-existent mock server
        api_key: "invalid-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 1,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let result = provider
        .chat(&messages, &[], "gpt-4", &ChatOptions::default())
        .await;
    // Should get timeout/connection error since server doesn't exist
    assert!(result.is_err());
}

#[tokio::test]
async fn test_chat_empty_model_uses_default() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4o".to_string(),
        // 10s：本机（过滤器驱动环境）回环连接拒绝延迟可达 ~2s，1s 会先
        // 触发真超时（那是另一条错误路径）；拒绝先浮出才落到被测的 connect error。
        timeout_secs: 10,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    // Pass empty string for model - should use default "gpt-4o"
    let result = provider
        .chat(&messages, &[], "", &ChatOptions::default())
        .await;
    assert!(result.is_err());
    match result {
        // 空模型名回落 default_model 的可断言性：model 编进 connect error
        // message（Unknown 变体无 model 槽位）。
        Err(FailoverError::Unknown { message, .. }) => {
            assert!(
                message.contains("(model gpt-4o)"),
                "default model must appear in message: {message}"
            );
        }
        Err(_) => { /* other errors acceptable */ }
        Ok(_) => panic!("Expected error for non-existent server"),
    }
}

#[tokio::test]
async fn test_chat_stream_connection_error() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        // 10s：本机（过滤器驱动环境）回环连接拒绝延迟可达 ~2s，1s 会先
        // 触发真超时（那是另一条错误路径）；拒绝先浮出才落到被测的 connect error。
        timeout_secs: 10,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let mut rx = provider.chat_stream(&messages, &[], "gpt-4", &ChatOptions::default());

    // Should receive error via channel
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await;

    match result {
        Ok(Some(Err(e))) => {
            // Expected: connection error（诚实映射，非 Timeout 伪装）
            match e {
                FailoverError::Unknown { provider, message } => {
                    assert_eq!(provider, "test");
                    assert!(message.starts_with("connect error"), "got: {message}");
                }
                other => panic!("Expected Unknown connect error, got: {:?}", other),
            }
        }
        Ok(Some(Ok(_))) => {
            panic!("Unexpected success with non-existent server");
        }
        Ok(None) => {
            // Channel closed - acceptable for connection error
        }
        Err(_) => {
            // Timeout - acceptable, connection may be slow to fail
        }
    }
}

#[tokio::test]
async fn test_chat_stream_empty_model_uses_default() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4o".to_string(),
        // 10s：本机（过滤器驱动环境）回环连接拒绝延迟可达 ~2s，1s 会先
        // 触发真超时（那是另一条错误路径）；拒绝先浮出才落到被测的 connect error。
        timeout_secs: 10,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    // Empty model string should use default
    let mut rx = provider.chat_stream(&messages, &[], "", &ChatOptions::default());

    let result = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await;

    // Just verify it doesn't panic and uses default model logic
    match result {
        // 空模型名回落 default_model：model 编进 connect error message。
        Ok(Some(Err(FailoverError::Unknown { message, .. }))) => {
            assert!(
                message.contains("(model gpt-4o)"),
                "default model must appear in message: {message}"
            );
        }
        _ => { /* other outcomes acceptable */ }
    }
}

#[tokio::test]
async fn test_chat_stream_with_tools() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 1,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "test_tool".to_string(),
            description: "Test tool".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let mut rx = provider.chat_stream(&messages, &tools, "gpt-4", &ChatOptions::default());

    // Should handle tools in request (will fail connection, but request is built correctly)
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await;

    // Just verify it doesn't panic
    match result {
        Ok(Some(_)) => { /* got some response */ }
        Ok(None) => { /* channel closed */ }
        Err(_) => { /* timeout */ }
    }
}

#[tokio::test]
async fn test_chat_stream_with_custom_options() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 1,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let options = ChatOptions {
        temperature: Some(0.5),
        max_tokens: Some(1000),
        top_p: Some(0.9),
        stop: Some(vec!["END".to_string()]),
        reasoning_effort: None,
        per_request_extra_body: None,
        extra: HashMap::new(),
    };

    let mut rx = provider.chat_stream(&messages, &[], "gpt-4", &options);

    // Just verify it builds request without panic (will fail connection)
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await;

    // Verify we got something (likely error, but request was built)
    match result {
        Ok(Some(_)) => { /* got response */ }
        Ok(None) => { /* channel closed */ }
        Err(_) => { /* timeout */ }
    }
}

#[tokio::test]
async fn test_chat_with_tools() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 1,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let result = provider
        .chat(&messages, &tools, "gpt-4", &ChatOptions::default())
        .await;
    // Should fail with connection error, but request was built with tools
    assert!(result.is_err());
}

#[tokio::test]
async fn test_chat_with_custom_options() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 1,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let options = ChatOptions {
        temperature: Some(0.7),
        max_tokens: Some(2048),
        top_p: Some(0.9),
        stop: Some(vec!["STOP".to_string()]),
        reasoning_effort: None,
        per_request_extra_body: None,
        extra: HashMap::new(),
    };

    let result = provider.chat(&messages, &[], "gpt-4", &options).await;
    // Should fail with connection error, but request was built with custom options
    assert!(result.is_err());
}

#[tokio::test]
async fn test_chat_with_proxy_config() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 1,
        headers: HashMap::new(),
        proxy: Some("http://proxy:8080".to_string()),
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let result = provider
        .chat(&messages, &[], "gpt-4", &ChatOptions::default())
        .await;
    // Should fail (proxy doesn't exist), but provider was created with proxy config
    assert!(result.is_err());
}

#[tokio::test]
async fn test_chat_with_custom_headers() {
    let mut headers = HashMap::new();
    headers.insert("X-Custom-Header".to_string(), "custom-value".to_string());
    headers.insert("X-Request-ID".to_string(), "req-123".to_string());

    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 1,
        headers,
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let result = provider
        .chat(&messages, &[], "gpt-4", &ChatOptions::default())
        .await;
    // Should fail connection, but request was built with custom headers
    assert!(result.is_err());
}

#[tokio::test]
async fn test_chat_stream_reasoning_model() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "http://127.0.0.1:1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "o1-preview".to_string(),
        timeout_secs: 1,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];

    let mut rx = provider.chat_stream(&messages, &[], "o1-preview", &ChatOptions::default());

    // Just verify it builds request correctly (no temperature for o1)
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await;

    match result {
        Ok(Some(_)) => { /* got response */ }
        Ok(None) => { /* channel closed */ }
        Err(_) => { /* timeout */ }
    }
}

// ============================================================
// Tests for error handling and edge cases
// ============================================================

#[test]
fn test_extract_usage_basic() {
    let usage_json = serde_json::json!({
        "prompt_tokens": 10,
        "completion_tokens": 20,
        "total_tokens": 30
    });

    let usage = extract_usage(&usage_json);
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 20);
    assert_eq!(usage.total_tokens, 30);
    assert_eq!(usage.cached_tokens, None);
}

#[test]
fn test_extract_usage_with_cached_tokens() {
    let usage_json = serde_json::json!({
        "prompt_tokens": 10,
        "completion_tokens": 20,
        "total_tokens": 30,
        "prompt_cache_hit_tokens": 5
    });

    let usage = extract_usage(&usage_json);
    // DeepSeek hit-only：prompt 归一为非缓存纯输入（10-5），读单列。
    assert_eq!(usage.prompt_tokens, 5);
    assert_eq!(usage.completion_tokens, 20);
    assert_eq!(usage.total_tokens, 30);
    assert_eq!(usage.cached_tokens, Some(5));
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.cache_read_tokens, Some(5));
}

#[test]
fn test_extract_usage_with_cached_tokens_openai_format() {
    let usage_json = serde_json::json!({
        "prompt_tokens": 10,
        "completion_tokens": 20,
        "total_tokens": 30,
        "prompt_tokens_details": {
            "cached_tokens": 8
        }
    });

    let usage = extract_usage(&usage_json);
    // OpenAI 子集语义：prompt 剥出缓存（10-8=2 纯输入），读单列，
    // 无缓存写概念（miss=普通输入，不进 creation）。
    assert_eq!(usage.prompt_tokens, 2);
    assert_eq!(usage.completion_tokens, 20);
    assert_eq!(usage.total_tokens, 30);
    assert_eq!(usage.cached_tokens, Some(8));
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.cache_read_tokens, Some(8));
}

#[test]
fn test_extract_usage_zero_tokens() {
    let usage_json = serde_json::json!({
        "prompt_tokens": 0,
        "completion_tokens": 0,
        "total_tokens": 0
    });

    let usage = extract_usage(&usage_json);
    assert_eq!(usage.prompt_tokens, 0);
    assert_eq!(usage.completion_tokens, 0);
    assert_eq!(usage.total_tokens, 0);
}

#[test]
fn test_extract_usage_missing_fields() {
    let usage_json = serde_json::json!({});

    let usage = extract_usage(&usage_json);
    // Missing fields should default to 0
    assert_eq!(usage.prompt_tokens, 0);
    assert_eq!(usage.completion_tokens, 0);
    assert_eq!(usage.total_tokens, 0);
}

#[test]
fn test_stream_chunk_serialization_with_all_fields() {
    let chunk = StreamChunk {
        delta: "Hello".to_string(),
        tool_calls: vec![ToolCall {
            id: "call_123".to_string(),
            call_type: Some("function".to_string()),
            function: Some(FunctionCall {
                name: "test_tool".to_string(),
                arguments: r#"{"arg":"value"}"#.to_string(),
            }),
            name: None,
            arguments: None,
        }],
        finish_reason: Some("stop".to_string()),
        usage: Some(UsageInfo {
            prompt_tokens: 10,
            completion_tokens: 20,
            total_tokens: 30,
            cached_tokens: Some(5),
            cache_creation_tokens: None,
            cache_read_tokens: Some(5),
            reasoning_tokens: None,
        }),
        reasoning_content: Some("thinking process".to_string()),
    };

    let json = serde_json::to_string(&chunk).unwrap();
    assert!(json.contains("Hello"));
    assert!(json.contains("call_123"));
    assert!(json.contains("test_tool"));
    assert!(json.contains("stop"));
    assert!(json.contains("30"));
    assert!(json.contains("thinking"));
}

#[test]
fn test_stream_chunk_default_fields() {
    let chunk = StreamChunk::default();

    assert!(chunk.delta.is_empty());
    assert!(chunk.tool_calls.is_empty());
    assert!(chunk.finish_reason.is_none());
    assert!(chunk.usage.is_none());
    assert!(chunk.reasoning_content.is_none());
}

#[test]
fn test_http_provider_config_default_timeout() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 600, // P3A 超时对齐后的 lane 统一默认
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };

    let provider = HttpProvider::new(config);
    assert_eq!(provider.name(), "test");
    assert_eq!(provider.default_model(), "gpt-4");
}

#[test]
fn test_http_provider_config_socks_proxy() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: Some("socks5://proxy:1080".to_string()),
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };

    // Should not panic when creating with SOCKS proxy
    let _provider = HttpProvider::new(config);
}

#[test]
fn test_build_request_body_multiple_tools() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let tools = vec![
        ToolDefinition {
            tool_type: "function".to_string(),
            function: ToolFunctionDefinition {
                name: "read_file".to_string(),
                description: "Read a file".to_string(),
                parameters: serde_json::json!({"type": "object"}),
            },
        },
        ToolDefinition {
            tool_type: "function".to_string(),
            function: ToolFunctionDefinition {
                name: "write_file".to_string(),
                description: "Write a file".to_string(),
                parameters: serde_json::json!({"type": "object"}),
            },
        },
    ];

    let body = provider.build_request_body(&[], &tools, "gpt-4", &ChatOptions::default(), false);
    assert!(body.get("tools").is_some());
    assert_eq!(body["tool_choice"], "auto");
    let tools_array = body["tools"].as_array().unwrap();
    assert_eq!(tools_array.len(), 2);
}

#[test]
fn test_build_request_body_glm_model() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    // GLM models should use max_completion_tokens
    let body = provider.build_request_body(
        &[],
        &[],
        "glm-4-plus",
        &ChatOptions {
            max_tokens: Some(4096),
            ..Default::default()
        },
        false,
    );
    assert!(body.get("max_completion_tokens").is_some());
    assert!(body.get("max_tokens").is_none());
    assert_eq!(body["max_completion_tokens"], 4096);
}

#[test]
fn test_normalize_model_gpt5_variants() {
    assert_eq!(HttpProvider::normalize_model("gpt-5"), "gpt-5");
    assert_eq!(HttpProvider::normalize_model("gpt-5-turbo"), "gpt-5-turbo");
    assert_eq!(HttpProvider::normalize_model("gpt-5-mini"), "gpt-5-mini");
}

#[test]
fn test_uses_completion_tokens_edge_cases() {
    // Test case sensitivity
    assert!(HttpProvider::uses_completion_tokens("O1-PREVIEW"));
    assert!(HttpProvider::uses_completion_tokens("O3-MINI"));

    // Test model name containing "glm-" but not at start
    assert!(HttpProvider::uses_completion_tokens("glm-4"));
    assert!(HttpProvider::uses_completion_tokens("glm-3-turbo"));

    // Test gpt-5 at start
    assert!(HttpProvider::uses_completion_tokens("gpt-5"));
    assert!(HttpProvider::uses_completion_tokens("gpt-5-turbo"));

    // Test negative cases
    assert!(!HttpProvider::uses_completion_tokens("gpt-4"));
    assert!(!HttpProvider::uses_completion_tokens("gla"));
    assert!(!HttpProvider::uses_completion_tokens("model"));
}

#[test]
fn test_build_request_body_with_system_and_user_messages() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.openai.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![
        Message {
            role: "system".to_string(),
            content: "You are helpful assistant".into(),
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
    ];

    let body = provider.build_request_body(&messages, &[], "gpt-4", &ChatOptions::default(), false);
    let messages_array = body["messages"].as_array().unwrap();
    assert_eq!(messages_array.len(), 2);
    assert_eq!(messages_array[0]["role"], "system");
    assert_eq!(messages_array[1]["role"], "user");
}

// ============================================================
// http_provider 跟随 openai_compat 的 vision 数组适配（共享 helper）
// ============================================================

#[test]
fn test_build_request_body_image_parts_openai_format() {
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://api.example.com/v1".to_string(),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);

    let messages = vec![Message {
        role: "user".to_string(),
        content: MessageContent::Parts(vec![
            ContentPart::Text {
                text: "看".to_string(),
            },
            ContentPart::Image {
                image: ImageSource::Url("https://example.com/a.png".to_string()),
                detail: None,
            },
        ]),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: std::collections::HashMap::new(),
    }];

    let body = provider.build_request_body(&messages, &[], "gpt-4", &ChatOptions::default(), false);
    let content = body["messages"][0]["content"]
        .as_array()
        .expect("content 数组");
    assert_eq!(content.len(), 2);
    assert_eq!(content[0]["type"], "text");
    assert_eq!(content[1]["type"], "image_url");
    assert_eq!(content[1]["image_url"]["url"], "https://example.com/a.png");
}

// ===========================================================================
// B 根修补测：200-包装错误诚实化守卫。CC Switch 实测对未知
// 路径回 HTTP 200 + 错误 JSON（{"code":500,"msg":"404 NOT_FOUND"}），旧
// 逻辑 chat() 静默空响应 / chat_stream() 静默空流——集群人格生成 0.4s 假
// 失败根因链的一环。这里钉死：chat() 两分支（error 键 / choices 缺失）+
// chat_stream() 两分支（忽略 stream:true 的兼容合成 / 错误包装体报 Format）。
// ===========================================================================

use wiremock::matchers::{body_string_contains, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn b_wire_provider(base_url: String) -> HttpProvider {
    HttpProvider::new(HttpProviderConfig {
        stream_mode: String::new(),
        name: "b-guard".to_string(),
        base_url,
        api_key: "k".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 10,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    })
}

fn b_one_message() -> Vec<Message> {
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

async fn b_collect_stream(
    mut rx: tokio::sync::mpsc::Receiver<Result<StreamChunk, FailoverError>>,
) -> Vec<Result<StreamChunk, FailoverError>> {
    let mut out = vec![];
    while let Some(v) = rx.recv().await {
        out.push(v);
    }
    out
}

#[tokio::test]
async fn test_b_chat_200_wrapped_error_no_choices_maps_format() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "code": 500, "msg": "404 NOT_FOUND", "success": false
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = b_wire_provider(server.uri());
    let err = provider
        .chat(&b_one_message(), &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap_err();
    match &err {
        FailoverError::Format { message, .. } => {
            assert!(message.contains("no choices"), "{}", message);
            assert!(message.contains("404 NOT_FOUND"), "{}", message);
        }
        other => panic!("expected Format, got {:?}", other),
    }
}

#[tokio::test]
async fn test_b_chat_200_error_key_maps_format() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "error": {"message": "invalid api key", "type": "auth"}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = b_wire_provider(server.uri());
    let err = provider
        .chat(&b_one_message(), &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap_err();
    match &err {
        FailoverError::Format { message, .. } => {
            assert!(message.contains("error body with HTTP 200"), "{}", message);
            assert!(message.contains("invalid api key"), "{}", message);
        }
        other => panic!("expected Format, got {:?}", other),
    }
}

#[tokio::test]
async fn test_b_chat_stream_json_200_with_choices_synthesizes_stream() {
    // 服务端忽略 stream:true 回完整 JSON（application/json）→ 合成等价流。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{"message": {"content": "full-text"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    assert_eq!(chunks.len(), 2);
    assert_eq!(chunks[0].as_ref().unwrap().delta, "full-text");
    let fin = chunks[1].as_ref().unwrap();
    assert_eq!(fin.finish_reason.as_deref(), Some("stop"));
    assert_eq!(fin.usage.as_ref().unwrap().total_tokens, 5);
    // 无 reasoning 字段 → 终态帧 None（不误造）。
    assert_eq!(fin.reasoning_content, None);
}

#[tokio::test]
async fn test_b_chat_stream_json_200_carries_reasoning_content() {
    // 合成路径此前硬编码 reasoning_content=None，stream=yes
    // 撞上忽略 stream 的思考型模型端点时丢 reasoning——该字段是多轮回放的
    // 功能性输入（deepseek 形态 API 缺它直接 400）。契约：合成终态帧
    // 与非流式 parse 同源携带 message.reasoning_content。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{
                "message": {
                    "content": "answer",
                    "reasoning_content": "step 1: think; step 2: answer"
                },
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    assert_eq!(chunks.len(), 2);
    // 增量帧不携带（对齐 SSE 正常路径「reasoning 只在终态帧」契约）。
    assert_eq!(chunks[0].as_ref().unwrap().reasoning_content, None);
    let fin = chunks[1].as_ref().unwrap();
    assert_eq!(
        fin.reasoning_content.as_deref(),
        Some("step 1: think; step 2: answer")
    );
}

#[tokio::test]
async fn test_b_chat_yes_mode_json_200_response_keeps_reasoning_content() {
    // chat() 层（stream=yes 内部流式化）端到端：聚合后的 LLMResponse 必须
    // 保留 reasoning_content——agent 侧多轮 replay 链路的直接输入形态。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "choices": [{
                "message": {"content": "ok", "reasoning_content": "why"},
                "finish_reason": "stop"
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = HttpProvider::new(HttpProviderConfig {
        stream_mode: "yes".to_string(),
        ..b_wire_provider(server.uri()).config
    });
    let resp = provider
        .chat(&b_one_message(), &[], "gpt-4", &ChatOptions::default())
        .await
        .unwrap();
    assert_eq!(resp.content, "ok");
    assert_eq!(resp.reasoning_content.as_deref(), Some("why"));
}

#[tokio::test]
async fn test_b_chat_stream_json_200_no_choices_maps_format() {
    // CC Switch 错误包装体：200 + application/json + 无 choices → 亮出 body
    // 真相的 Format 错（旧逻辑静默产出空流的根修面）。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "code": 500, "msg": "404 NOT_FOUND", "success": false
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    assert_eq!(chunks.len(), 1);
    match chunks[0].as_ref().unwrap_err() {
        FailoverError::Format { message, .. } => {
            assert!(message.contains("404 NOT_FOUND"), "{}", message);
        }
        other => panic!("expected Format, got {:?}", other),
    }
}

#[tokio::test]
async fn test_b_chat_stream_silent_stall_hits_wall_clock_deadline() {
    // 实证根修：上游静默停流（连而不答、不发 [DONE]、
    // 不断连）时，reqwest client 级 `.timeout()` 在 bytes_stream() 读路径不
    // 兜底——旧代码整个任务在 stream.next() 挂死。契约：SSE 读必须受
    // timeout_secs 绝对墙钟线约束，到线产 Timeout（可重试/可故障转移）。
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
        // 一帧 SSE 数据后永久静默（120s 挂住 >> 测试墙钟）。
        let frame = b"data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
        sock.write_all(format!("{:x}\r\n", frame.len()).as_bytes())
            .await
            .unwrap();
        sock.write_all(frame).await.unwrap();
        sock.write_all(b"\r\n").await.unwrap();
        let _ = sock.flush().await;
        tokio::time::sleep(std::time::Duration::from_secs(120)).await;
    });

    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: format!("http://{addr}"),
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 2,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    };
    let provider = HttpProvider::new(config);
    let messages = vec![Message {
        role: "user".to_string(),
        content: "test".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: std::collections::HashMap::new(),
    }];

    let mut rx = provider.chat_stream(&messages, &[], "gpt-4", &ChatOptions::default());
    let wait = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        match tokio::time::timeout_at(wait, rx.recv()).await {
            Err(_) => panic!("silent stall neither completed nor errored within 15s"),
            Ok(None) => panic!("channel closed without Timeout (stall unbounded again)"),
            Ok(Some(Ok(_))) => continue,
            Ok(Some(Err(FailoverError::Timeout { provider, model }))) => {
                assert_eq!(provider, "test");
                assert_eq!(model, "gpt-4");
                break;
            }
            Ok(Some(Err(e))) => panic!("expected Timeout on wall-clock deadline, got: {e:?}"),
        }
    }
}

// ===========================================================================
// （2026-11-09） 思考增量 lane 契约：fragment chunk（delta 空 + finish
// None + reasoning Some）= 新增片段即时放行；终态 chunk 仍带全文覆盖兜底。
// 两发射源：delta.reasoning_content 字段（思考型模型）+ <think> 剥离器
// （内联思考形态）。聚合侧最终结果与片段流之前完全一致。
// ===========================================================================

#[tokio::test]
async fn test_b3_stream_reasoning_content_fragments_incremental() {
    // delta.reasoning_content 形态：片段即时放行 + 终态全文兜底。
    let server = MockServer::start().await;
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think part 1.\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"think part 2.\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{\"content\":\"the answer\"}}]}\n\n",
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

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    // 片段 chunk：delta 空 + finish None + reasoning Some，在终态之前。
    let fragments: Vec<&StreamChunk> = chunks
        .iter()
        .filter_map(|c| c.as_ref().ok())
        .filter(|c| {
            c.delta.is_empty() && c.finish_reason.is_none() && c.reasoning_content.is_some()
        })
        .collect();
    let frag_texts: Vec<&str> = fragments
        .iter()
        .map(|c| c.reasoning_content.as_deref().unwrap())
        .collect();
    assert_eq!(
        frag_texts,
        vec!["think part 1.", "think part 2."],
        "两个 reasoning 片段按序即时放行"
    );

    // 正文不受影响。
    let content: String = chunks
        .iter()
        .filter_map(|c| c.as_ref().ok())
        .map(|c| c.delta.as_str())
        .collect();
    assert_eq!(content, "the answer");

    // 终态帧仍带全文（覆盖兜底，聚合侧权威值）。
    let fin = chunks
        .iter()
        .filter_map(|c| c.as_ref().ok())
        .find(|c| c.finish_reason.is_some())
        .expect("must have final chunk");
    assert_eq!(fin.finish_reason.as_deref(), Some("stop"));
    assert_eq!(
        fin.reasoning_content.as_deref(),
        Some("think part 1.think part 2."),
        "终态全文 = 片段拼接（权威覆盖）"
    );
}

#[tokio::test]
async fn test_b3_stream_think_stripper_emits_closed_block_fragment() {
    // <think> 内联剥离形态：块闭合即交出思考片段（delta 空帧），净正文照常。
    let server = MockServer::start().await;
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"<think>secret plan</think>visible answer\"}}]}\n\n",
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

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    // 剥离片段帧：思考文本走 reasoning，delta 恒空。
    let fragments: Vec<&StreamChunk> = chunks
        .iter()
        .filter_map(|c| c.as_ref().ok())
        .filter(|c| {
            c.delta.is_empty() && c.finish_reason.is_none() && c.reasoning_content.is_some()
        })
        .collect();
    assert_eq!(fragments.len(), 1, "闭合块一次交出");
    assert_eq!(
        fragments[0].reasoning_content.as_deref(),
        Some("secret plan")
    );

    // 净正文照常流动。
    let content: String = chunks
        .iter()
        .filter_map(|c| c.as_ref().ok())
        .map(|c| c.delta.as_str())
        .collect();
    assert_eq!(content, "visible answer");

    // 终态全文兜底（剥离段并入 accumulated_reasoning）。
    let fin = chunks
        .iter()
        .filter_map(|c| c.as_ref().ok())
        .find(|c| c.finish_reason.is_some())
        .expect("must have final chunk");
    assert_eq!(fin.reasoning_content.as_deref(), Some("secret plan"));
}

#[tokio::test]
async fn test_b3_stream_think_stripper_multi_block_single_chunk_joined() {
    // 单 chunk 双闭合块（代理/网关聚合形态）：终态 reasoning 带 \n\n
    // 分隔——状态机逐段归一，调用方 per-take join 补不进来
    //（BUG-20261205-065）。
    let server = MockServer::start().await;
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"<think>aa</think><think>bb</think>visible\"}}]}\n\n",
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

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    // 净正文照常流动（两块全剥净）。
    let content: String = chunks
        .iter()
        .filter_map(|c| c.as_ref().ok())
        .map(|c| c.delta.as_str())
        .collect();
    assert_eq!(content, "visible");

    // 终态全文：双块 \n\n 拼接（非流式同内容产出一致）。
    let fin = chunks
        .iter()
        .filter_map(|c| c.as_ref().ok())
        .find(|c| c.finish_reason.is_some())
        .expect("must have final chunk");
    assert_eq!(fin.reasoning_content.as_deref(), Some("aa\n\nbb"));
}

// ---- per-request extra_body 合并（effort probe 消费面，2026-11-09 二期）----

#[test]
fn test_per_request_extra_body_overrides_config_pin_and_dialect() {
    // 探测请求必须把原始 wire 值字节精确送上线：级别最高（键级覆盖方言
    // 翻译与条目 extra_body 逃生舱）。三重覆盖验证：
    // ① 方言翻译产物（GLM thinking 合流）被覆盖；
    // ② 条目 extra_body 钉档被覆盖；
    // ③ 对照假值 zzz-not-a-tier 原样通过（不被任何层清洗）。
    let config = HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url: "https://open.bigmodel.cn/api/paas/v4".to_string(),
        api_key: "k".to_string(),
        default_model: "glm-5.3-flash".to_string(),
        timeout_secs: 30,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        // 条目逃生舱钉档（用户配置）——探测必须能盖过它。
        extra_body: serde_json::json!({ "reasoning_effort": "low" }),
    };
    let provider = HttpProvider::new(config.clone());
    let messages = vec![Message::text("user", "hi")];

    let options = ChatOptions {
        reasoning_effort: Some("high".to_string()), // 会触发方言翻译 high
        per_request_extra_body: Some(serde_json::json!({ "reasoning_effort": "zzz-not-a-tier" })),
        ..Default::default()
    };
    let body = provider.build_request_body(&messages, &[], "glm-5.3-flash", &options, false);
    assert_eq!(
        body["reasoning_effort"],
        serde_json::json!("zzz-not-a-tier"),
        "per-request 必须盖过方言翻译与条目钉档"
    );

    // None = 无操作：钉档照常赢过方言翻译（一期既有语义——extra_body
    // 逃生舱级别高于方言合并；per-request 只在最末段再盖一层）。
    let options_plain = ChatOptions {
        reasoning_effort: Some("high".to_string()),
        ..Default::default()
    };
    let body_plain =
        provider.build_request_body(&messages, &[], "glm-5.3-flash", &options_plain, false);
    assert_eq!(
        body_plain["reasoning_effort"],
        serde_json::json!("low"),
        "无 per-request 时条目钉档保持最高（生产链路字节不变）"
    );

    // 无钉档 provider + None → 方言翻译正常生效（GLM ceil：high→high）。
    let provider_nopin = HttpProvider::new(HttpProviderConfig {
        extra_body: serde_json::Value::Null,
        ..config.clone()
    });
    let body_dialect =
        provider_nopin.build_request_body(&messages, &[], "glm-5.3-flash", &options_plain, false);
    assert_eq!(
        body_dialect["reasoning_effort"],
        serde_json::json!("high"),
        "无钉档时方言翻译产物不变（生产零影响回归面）"
    );

    // 无 reasoning_effort 配置 + None → 零注入（body 无该键；用无钉档
    // provider——钉档自身会注入键，不能混用）。
    let options_none = ChatOptions::default();
    let body_none =
        provider_nopin.build_request_body(&messages, &[], "glm-5.3-flash", &options_none, false);
    assert!(body_none.get("reasoning_effort").is_none());
}

// ------------------------------------------------------------------
// BUG-20261114-030：SSE 流内 error 事件处理（同族对齐 anthropic/codex lane）
// ------------------------------------------------------------------
// failover.rs「流内错误事件与真相源同判」家族（anthropic `error` 事件 /
// codex `response.failed` 已各自映射）在 openai 兼容 lane SSE 循环的漏网
// 点：`data: {"error": {...}}` 事件此前落进全空闸（choices Null → delta
// 空 → 无 finish → usage_only 查 usage 缺席 → continue）被静默吞掉，
// EOF 合成干净 "stop"——网关 200 后流中途上游故障（one-api / LiteLLM /
// CC Switch 实测形态）被当成完整终答，瞬态故障（限流/过载）永不触发
// 重试/故障转移；空内容流更是产出「finish=stop + 空文本」假成功。

#[tokio::test]
async fn test_b_stream_error_event_midstream_maps_retriable() {
    let server = MockServer::start().await;
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"partial answ\"}}]}\n\n",
        "data: {\"error\": {\"message\": \"Rate limit exceeded\", \"code\": \"rate_limit_exceeded\"}}\n\n",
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

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    assert!(
        chunks.iter().any(|c| c.is_err()),
        "流内 error 事件必须以 Err 终结，不得静默吞掉（got {} chunks）",
        chunks.len()
    );
    let err = chunks.iter().find_map(|c| c.as_ref().err()).unwrap();
    assert!(
        err.is_retriable(),
        "限流文案必须落可重试变体（RateLimit），瞬态故障要能轮转：{:?}",
        err
    );
}

#[tokio::test]
async fn test_b_stream_error_event_empty_stream_is_error_not_clean_stop() {
    // 空内容流 + error 事件：旧行为 EOF 合成 finish="stop" + 空文本干净终答
    //（agent 拿到空回复无从重试，比截断更糟的假成功）。
    let server = MockServer::start().await;
    let sse_body =
        "data: {\"error\": {\"message\": \"upstream overloaded\", \"type\": \"server_error\"}}\n\n";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&server)
        .await;

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    let err = chunks
        .iter()
        .find_map(|c| c.as_ref().err())
        .unwrap_or_else(|| panic!("error 事件不得产出干净 stop 终态（got {chunks:?}）"));
    assert!(
        err.is_retriable(),
        "overloaded 文案按限流同门对待（可轮转）：{:?}",
        err
    );
}

#[tokio::test]
async fn test_b_stream_error_event_after_finish_is_swallowed() {
    // 终态后帧闸（BUG-20261105-026）语义保持：finish 已发，后到 error
    // 事件被闸吞掉——终态 chunk 唯一性契约不被错误帧污染（终端已定，
    // 二次 Err 会让覆盖式聚合侧把干净终态改写成 StreamInterrupted）。
    let server = MockServer::start().await;
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"done\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"error\": {\"message\": \"late failure\"}}\n\n",
        "data: [DONE]\n\n",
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

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    assert!(
        chunks.iter().all(|c| c.is_ok()),
        "终态后 error 事件必须被后帧闸吞掉，不得改写已发终态（got {chunks:?}）"
    );
    let fin = chunks
        .iter()
        .filter_map(|c| c.as_ref().ok())
        .find(|c| c.finish_reason.is_some())
        .expect("必须有终态 chunk");
    assert_eq!(fin.finish_reason.as_deref(), Some("stop"));
}

#[tokio::test]
async fn test_b_stream_error_null_field_is_ignored() {
    // 老形态兼容块 `"error": null` 与 choices 并存（部分 Azure 形态端点
    // 每 chunk 带该键）→ 照常处理正文，不得误判成错误。
    let server = MockServer::start().await;
    let sse_body = concat!(
        "data: {\"error\": null, \"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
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

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    assert!(
        chunks.iter().all(|c| c.is_ok()),
        "error:null 不得误判成错误（got {chunks:?}）"
    );
    let text: String = chunks
        .iter()
        .filter_map(|c| c.as_ref().ok())
        .map(|c| c.delta.as_str())
        .collect();
    assert_eq!(text, "hello");
}

// ===========================================================================
// B51（BUG-20261114-051）stream_options 拒绝降级：include_usage 键（2026-10-23
// 根修）对严格端点可能 400 unknown parameter——400 归 Unknown 不可重试，
// fallback/router 均不轮转（原注释「诚实 400 走故障转移」三处消费面都不
// 成立），stream=yes 模型在这类端点上从「可用零记账」变「每次硬失败」。
// 契约：400 + body 点名抱怨 stream_options → 剥键重试一次；其余 400 不剥。
// ===========================================================================

#[test]
fn test_b51_complains_about_stream_options_predicate() {
    // 点名 + 抱怨：OpenAI unknown parameter 形态 / code 字段承载形态 /
    // not supported 文案形态。
    assert!(complains_about_stream_options(
        "{\"error\":{\"message\":\"Unknown parameter: 'stream_options'.\",\"type\":\"invalid_request_error\"}}"
    ));
    assert!(complains_about_stream_options(
        "{\"error\":{\"code\":\"unknown_parameter\",\"message\":\"stream_options\"}}"
    ));
    assert!(complains_about_stream_options(
        "stream_options is not supported by this endpoint"
    ));
    // 点名但非抱怨（错误文案回显请求字段，如模型不存在）不触发。
    assert!(!complains_about_stream_options(
        "{\"error\":{\"message\":\"model stream_options-test not found\"}}"
    ));
    // 抱怨但未点名（别的原因 400）不触发。
    assert!(!complains_about_stream_options(
        "{\"error\":{\"message\":\"Invalid parameter: temperature\"}}"
    ));
    // 无关错误文案不触发。
    assert!(!complains_about_stream_options("internal server error"));
}

#[tokio::test]
async fn test_b51_stream_options_rejected_400_stripped_and_retried() {
    // 严格端点：带 stream_options 的请求 400 unknown parameter；剥键后的
    // 请求回 SSE 正常流。契约：最终流成功 + 两 mock 各命中一次（首试 400 +
    // 剥键重试 200）。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("stream_options"))
        .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
            "error": {
                "message": "Unknown parameter: 'stream_options'.",
                "type": "invalid_request_error",
                "code": "unknown_parameter"
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    let sse_body = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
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
        .expect(1)
        .mount(&server)
        .await;

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    let errs: Vec<&FailoverError> = chunks.iter().filter_map(|c| c.as_ref().err()).collect();
    assert!(
        errs.is_empty(),
        "400 抱怨形态剥键重试后不得作为错误上抛（got {errs:?}）"
    );
    let content: String = chunks
        .iter()
        .filter_map(|c| c.as_ref().ok())
        .map(|c| c.delta.as_str())
        .collect();
    assert_eq!(content, "ok", "剥键重试后正常出流");
    server.verify().await;
}

#[tokio::test]
async fn test_b51_stream_400_not_naming_stream_options_no_retry() {
    // 从严对照：非 stream_options 抱怨的 400（模型不存在形态）不触发剥键
    // 重试——原样 from_status 定类上抛（Unknown 非 retriable，fallback
    // 语义不变），且只发一次请求。
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(400).set_body_json(serde_json::json!({
            "error": {"message": "model gpt-4 does not exist", "type": "invalid_request_error"}
        })))
        .expect(1)
        .mount(&server)
        .await;

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    assert_eq!(chunks.len(), 1, "不重试：单错误帧后通道关闭");
    match chunks[0].as_ref().unwrap_err() {
        FailoverError::Unknown { message, .. } => {
            assert!(message.starts_with("status 400"), "{}", message);
            assert!(message.contains("does not exist"), "{}", message);
        }
        other => panic!("expected Unknown status 400, got {other:?}"),
    }
    server.verify().await;
}

// BUG-20261212-070 回归锁：流式 200 + text/html（认证门户/代理错误页）
// 诚实报 Format——旧路径 SSE 解析零事件 → EOF 合成 stop 静默空成功。
#[tokio::test]
async fn test_b_stream_html_body_maps_format() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(
            // set_body_raw 而非 insert_header+set_body_string：后者 wiremock
            // 侧 mime=text/plain 并存，content-type 首值非 html。
            ResponseTemplate::new(200).set_body_raw(
                "<html><body>proxy auth required</body></html>"
                    .as_bytes()
                    .to_vec(),
                "text/html",
            ),
        )
        .expect(1)
        .mount(&server)
        .await;

    let provider = b_wire_provider(server.uri());
    let rx = provider.chat_stream(&b_one_message(), &[], "gpt-4", &ChatOptions::default());
    let chunks = b_collect_stream(rx).await;

    assert_eq!(chunks.len(), 1);
    match chunks[0].as_ref().unwrap_err() {
        FailoverError::Format { message, .. } => {
            assert!(message.contains("text/html"), "{}", message);
        }
        other => panic!("expected Format, got {:?}", other),
    }
    server.verify().await;
}
