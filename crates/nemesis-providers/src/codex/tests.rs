use super::*;

#[test]
fn test_resolve_model_default() {
    let r = resolve_codex_model("");
    assert_eq!(r.model, CODEX_DEFAULT_MODEL);
    assert_eq!(r.fallback_reason, "empty model");
    let r = resolve_codex_model("codex-cli");
    assert_eq!(r.model, CODEX_DEFAULT_MODEL);
}

#[test]
fn test_resolve_model_openai_prefix() {
    let r = resolve_codex_model("openai/gpt-4o");
    assert_eq!(r.model, "gpt-4o");
    assert!(r.fallback_reason.is_empty());
}

#[test]
fn test_resolve_model_unsupported() {
    let r = resolve_codex_model("anthropic/claude-3");
    assert_eq!(r.model, CODEX_DEFAULT_MODEL);
    assert_eq!(r.fallback_reason, "non-openai model namespace");
    let r = resolve_codex_model("deepseek/chat");
    assert_eq!(r.model, CODEX_DEFAULT_MODEL);
}

#[test]
fn test_resolve_model_supported() {
    let r = resolve_codex_model("gpt-4o");
    assert_eq!(r.model, "gpt-4o");
    assert!(r.fallback_reason.is_empty());
    let r = resolve_codex_model("o3-mini");
    assert_eq!(r.model, "o3-mini");
    assert!(r.fallback_reason.is_empty());
    let r = resolve_codex_model("o4-mini");
    assert_eq!(r.model, "o4-mini");
    assert!(r.fallback_reason.is_empty());
}

#[test]
fn test_translate_tools_for_codex() {
    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];
    let translated = translate_tools_for_codex(&tools, true);
    assert_eq!(translated.len(), 2); // function + web_search
    assert_eq!(translated[0]["type"], "function");
    assert_eq!(translated[1]["type"], "web_search");
}

#[test]
fn test_translate_tools_skips_web_search() {
    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "web_search".to_string(),
            description: "Search web".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];
    let translated = translate_tools_for_codex(&tools, true);
    assert_eq!(translated.len(), 1); // only the built-in web_search
    assert_eq!(translated[0]["type"], "web_search");
}

#[test]
fn test_parse_codex_response_text() {
    let data = serde_json::json!({
        "output": [
            {
                "type": "message",
                "content": [{"type": "output_text", "text": "Hello!"}]
            }
        ],
        "usage": {"input_tokens": 10, "output_tokens": 5}
    });
    let resp = parse_codex_response(&data);
    assert_eq!(resp.content, "Hello!");
    assert_eq!(resp.finish_reason, "stop");
    assert_eq!(resp.usage.unwrap().total_tokens, 15);
}

#[test]
fn test_parse_codex_response_cached_tokens() {
    // Responses API 子集语义：input_tokens 含 input_tokens_details.cached_tokens。
    // 归一（账本不变量）：prompt = 纯输入，缓存读单列——gpt 模型缓存统计
    // 恒 0 的根因修复回归锁（流式 response.completed 与非流式同汇于此）。
    let data = serde_json::json!({
        "output": [],
        "usage": {
            "input_tokens": 1000,
            "output_tokens": 50,
            "input_tokens_details": {"cached_tokens": 800}
        }
    });
    let resp = parse_codex_response(&data);
    let usage = resp.usage.expect("usage present");
    assert_eq!(usage.prompt_tokens, 200);
    assert_eq!(usage.completion_tokens, 50);
    assert_eq!(usage.total_tokens, 1050);
    assert_eq!(usage.cached_tokens, Some(800));
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.cache_read_tokens, Some(800));
}

#[test]
fn test_parse_codex_response_no_details_cache_defaults_zero() {
    // 旧端点不返回 input_tokens_details：缓存字段诚实归零，prompt 不动。
    let data = serde_json::json!({
        "output": [],
        "usage": {"input_tokens": 1000, "output_tokens": 50}
    });
    let resp = parse_codex_response(&data);
    let usage = resp.usage.expect("usage present");
    assert_eq!(usage.prompt_tokens, 1000);
    assert_eq!(usage.cached_tokens, Some(0));
    assert_eq!(usage.cache_read_tokens, Some(0));
    assert_eq!(usage.cache_creation_tokens, None);
}

#[test]
fn test_parse_codex_response_reasoning_tokens_b74() {
    // B74：output_tokens_details.reasoning_tokens 透传（output_tokens 子集，
    // 非加法项——缺报 None 与 0 真零可区分）。
    let data = serde_json::json!({
        "output": [],
        "usage": {
            "input_tokens": 1000,
            "output_tokens": 50,
            "output_tokens_details": {"reasoning_tokens": 32}
        }
    });
    let resp = parse_codex_response(&data);
    let usage = resp.usage.expect("usage present");
    assert_eq!(usage.reasoning_tokens, Some(32));
    assert_eq!(usage.completion_tokens, 50);
}

#[test]
fn test_parse_codex_response_reasoning_tokens_absent() {
    // 缺 output_tokens_details → reasoning_tokens None（未上报，非真零）。
    let data = serde_json::json!({
        "output": [],
        "usage": {"input_tokens": 1000, "output_tokens": 50}
    });
    let resp = parse_codex_response(&data);
    let usage = resp.usage.expect("usage present");
    assert_eq!(usage.reasoning_tokens, None);
}

#[test]
fn test_parse_codex_response_function_call() {
    let data = serde_json::json!({
        "output": [
            {
                "type": "function_call",
                "call_id": "fc_123",
                "name": "read_file",
                "arguments": "{\"path\":\"/tmp\"}"
            }
        ],
        "usage": {"input_tokens": 20, "output_tokens": 10}
    });
    let resp = parse_codex_response(&data);
    assert_eq!(resp.tool_calls.len(), 1);
    assert_eq!(resp.tool_calls[0].id, "fc_123");
    assert_eq!(resp.finish_reason, "tool_calls");
}

#[test]
fn test_parse_codex_response_incomplete() {
    let data = serde_json::json!({
        "status": "incomplete",
        "output": [],
        "usage": {"input_tokens": 10, "output_tokens": 0}
    });
    let resp = parse_codex_response(&data);
    assert_eq!(resp.finish_reason, "length");
}

#[test]
fn test_build_request_body() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: "Hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    assert_eq!(body["model"], "gpt-4o");
    assert_eq!(body["instructions"], CODEX_DEFAULT_INSTRUCTIONS);
    assert_eq!(body["store"], false);
}

/// reasoning_effort 翻译（空摘要根修回归锁）："off" 按模型族
/// 落 minimal[gpt-]/low[o 系]；low/medium/high 透传；None 与未知值不发
/// reasoning 字段（字节兼容现网无 effort 请求）。
#[test]
fn test_build_request_body_reasoning_effort_translation() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages: Vec<Message> = Vec::new();

    // "off" + gpt 系 → minimal（gpt-5 空摘要根因形态）。
    let body = provider.build_request_body(
        &messages,
        &[],
        "gpt-5.2",
        &ChatOptions {
            reasoning_effort: Some("off".into()),
            ..Default::default()
        },
    );
    assert_eq!(body["reasoning"]["effort"], "minimal", "{}", body);

    // "off" + o 系（不支持 minimal）→ low。
    let body = provider.build_request_body(
        &messages,
        &[],
        "o4-mini",
        &ChatOptions {
            reasoning_effort: Some("off".into()),
            ..Default::default()
        },
    );
    assert_eq!(body["reasoning"]["effort"], "low", "{}", body);

    // 合法档原样透传（2026-11-09 七档扩档：minimal/xhigh/max 入统一值域；
    // 端点词表缺口由 effort_downgrade_target 自愈降档兜底）。
    for tier in ["minimal", "low", "medium", "high", "xhigh", "max"] {
        let body = provider.build_request_body(
            &messages,
            &[],
            "gpt-5.2",
            &ChatOptions {
                reasoning_effort: Some(tier.into()),
                ..Default::default()
            },
        );
        assert_eq!(body["reasoning"]["effort"], tier, "{}", body);
    }

    // None → 无 reasoning 键；未知值 → 同样不发（不猜）。
    let body = provider.build_request_body(&messages, &[], "gpt-5.2", &ChatOptions::default());
    assert!(body.get("reasoning").is_none(), "{}", body);
    let body = provider.build_request_body(
        &messages,
        &[],
        "gpt-5.2",
        &ChatOptions {
            reasoning_effort: Some("turbo".into()),
            ..Default::default()
        },
    );
    assert!(body.get("reasoning").is_none(), "{}", body);
}

/// effort 词表自愈（真机实证回归锁）：400 unsupported_value 按
/// 上游自带词表降档——gpt-6.1-sol 实测词表 low/medium/high/xhigh/max，
/// cc-switch 包装错误逐字取自该机上游。
#[test]
fn test_effort_downgrade_target_from_error() {
    let body = serde_json::json!({ "reasoning": { "effort": "minimal" } });
    // cc-switch 包装形态（真机案例逐字）：解析出权威词表 → 最低档 low。
    let wrapped = r#"{"error":{"message":"CC Switch local proxy failed while handling Codex endpoint /responses. Provider: 公司的; model: gpt-6.1-sol; upstream_status: HTTP 400; cause: Unsupported value: 'none' is not supported with the 'gpt-6.1-sol' model. Supported values are: 'low', 'medium', 'high', 'xhigh', and 'max'.","type":"invalid_request_error","code":"unsupported_value","param":"reasoning.effort","provider":"公司的"}}"#;
    assert_eq!(
        effort_downgrade_target(&body, wrapped).as_deref(),
        Some("low")
    );

    // param 非 reasoning.effort → None（别的参数不支持不归本机制管）。
    let other_param = r#"{"error":{"message":"Unsupported value: 'x'. Supported values are: 'low'.","code":"unsupported_value","param":"temperature"}}"#;
    assert_eq!(effort_downgrade_target(&body, other_param), None);

    // code 非 unsupported_value → None。
    let other_code =
        r#"{"error":{"message":"boom","code":"invalid_api_key","param":"reasoning.effort"}}"#;
    assert_eq!(effort_downgrade_target(&body, other_code), None);

    // 缺 Supported values 句 → None（不猜词表）。
    let no_list = r#"{"error":{"message":"Unsupported value: 'none' is not supported.","code":"unsupported_value","param":"reasoning.effort"}}"#;
    assert_eq!(effort_downgrade_target(&body, no_list), None);

    // 首跳未发 reasoning.effort（auto/未知值形态）→ None（无从降档）。
    let bare = serde_json::json!({});
    assert_eq!(effort_downgrade_target(&bare, wrapped), None);

    // 当前已是词表最低档 → None（不重试，防循环）。
    let low_body = serde_json::json!({ "reasoning": { "effort": "low" } });
    assert_eq!(effort_downgrade_target(&low_body, wrapped), None);

    // 词表乱序给出 → 仍按档位序取最低，与给出顺序无关。
    let shuffled = r#"{"error":{"message":"Unsupported value: 'none' is not supported. Supported values are: 'max', 'xhigh', 'high', 'medium', 'low'.","code":"unsupported_value","param":"reasoning.effort"}}"#;
    assert_eq!(
        effort_downgrade_target(&body, shuffled).as_deref(),
        Some("low")
    );

    // 词表全是未知档名（未来新词表）→ None（宁可失败不瞎降）。
    let future = r#"{"error":{"message":"Unsupported value: 'none' is not supported. Supported values are: 'nano', 'micro'.","code":"unsupported_value","param":"reasoning.effort"}}"#;
    assert_eq!(effort_downgrade_target(&body, future), None);

    // o 系首跳 low 撞新词表 → 降无可降之外的情形：词表含 minimal 时
    // minimal 优先于 low（gpt-5 系错误指名 minimal 不合法时不会出现本
    // 情形，但解析器按序取最低是对的）。
    let with_minimal = r#"{"error":{"message":"Unsupported value: 'none' is not supported. Supported values are: 'minimal', 'low', 'medium', 'high'.","code":"unsupported_value","param":"reasoning.effort"}}"#;
    let medium_body = serde_json::json!({ "reasoning": { "effort": "medium" } });
    assert_eq!(
        effort_downgrade_target(&medium_body, with_minimal).as_deref(),
        Some("minimal")
    );
}

#[test]
fn test_config_default() {
    let config = CodexConfig::default();
    assert_eq!(config.default_model, CODEX_DEFAULT_MODEL);
    assert_eq!(config.base_url, CODEX_BASE_URL);
    assert!(config.enable_web_search);
}

// -- Additional tests --

#[test]
fn test_codex_config_serialization_roundtrip() {
    let config = CodexConfig {
        default_model: "gpt-4o".into(),
        base_url: "https://api.example.com".into(),
        api_key: "sk-test".into(),
        account_id: "acct-123".into(),
        enable_web_search: false,
        timeout_secs: 120,
        proxy: None,
        stream_mode: String::new(),
    };
    let json = serde_json::to_string(&config).unwrap();
    let back: CodexConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(back.default_model, "gpt-4o");
    assert_eq!(back.base_url, "https://api.example.com");
    assert_eq!(back.api_key, "sk-test");
    assert_eq!(back.account_id, "acct-123");
    assert!(!back.enable_web_search);
}

#[test]
fn test_codex_config_deserialization_partial() {
    // Fields with #[serde(default)] get empty string defaults, not CODEX_BASE_URL
    let json = r#"{"api_key": "sk-test", "default_model": "o3-mini"}"#;
    let config: CodexConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.api_key, "sk-test");
    assert_eq!(config.default_model, "o3-mini");
    assert_eq!(config.base_url, ""); // serde default = empty string
    assert!(config.enable_web_search); // default_true
}

#[test]
fn test_resolve_model_with_provider_prefix() {
    let r = resolve_codex_model("openai/o4-mini");
    assert_eq!(r.model, "o4-mini");
    assert!(r.fallback_reason.is_empty());
}

#[test]
fn test_translate_tools_no_web_search() {
    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];
    let translated = translate_tools_for_codex(&tools, false);
    // Without web_search enabled, should only have the function tool
    assert_eq!(translated.len(), 1);
    assert_eq!(translated[0]["type"], "function");
}

#[test]
fn test_parse_codex_response_empty_output() {
    let data = serde_json::json!({
        "output": [],
        "usage": {"input_tokens": 5, "output_tokens": 0}
    });
    let resp = parse_codex_response(&data);
    assert_eq!(resp.content, "");
    assert!(resp.tool_calls.is_empty());
    assert_eq!(resp.finish_reason, "stop");
}

#[test]
fn test_parse_codex_response_no_usage() {
    let data = serde_json::json!({
        "output": [
            {"type": "message", "content": [{"type": "output_text", "text": "Hi!"}]}
        ]
    });
    let resp = parse_codex_response(&data);
    assert_eq!(resp.content, "Hi!");
    assert!(resp.usage.is_none());
}

#[test]
fn test_build_request_body_with_tools() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: "Hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "test_tool".to_string(),
            description: "A test tool".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];
    let body = provider.build_request_body(&messages, &tools, "gpt-4o", &ChatOptions::default());
    assert!(body.get("tools").is_some());
    let tools_arr = body["tools"].as_array().unwrap();
    assert!(!tools_arr.is_empty());
}

#[test]
fn test_default_model_constant() {
    assert_eq!(CODEX_DEFAULT_MODEL, "gpt-5.2");
}

#[test]
fn test_base_url_constant() {
    assert_eq!(CODEX_BASE_URL, "https://chatgpt.com/backend-api/codex");
}

// ---- Additional coverage tests for 95%+ ----

#[test]
fn test_build_request_body_with_system_message() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![
        Message {
            role: "system".to_string(),
            content: "You are a code reviewer".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "user".to_string(),
            content: "Review this code".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    assert_eq!(body["instructions"], "You are a code reviewer");
}

#[test]
fn test_build_request_body_with_assistant_tool_calls() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "assistant".to_string(),
        content: "Let me read the file".into(),
        tool_calls: vec![ToolCall {
            id: "call_1".to_string(),
            call_type: Some("function".to_string()),
            function: Some(FunctionCall {
                name: "read_file".to_string(),
                arguments: r#"{"path":"/tmp/test"}"#.to_string(),
            }),
            name: Some("read_file".to_string()),
            arguments: None,
        }],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let input = body["input"].as_array().unwrap();
    // Should have: message + function_call
    assert!(!input.is_empty());
}

#[test]
fn test_build_request_body_with_assistant_tool_calls_empty_content() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "assistant".to_string(),
        content: String::new().into(),
        tool_calls: vec![ToolCall {
            id: "call_1".to_string(),
            call_type: Some("function".to_string()),
            function: Some(FunctionCall {
                name: "read_file".to_string(),
                arguments: "{}".to_string(),
            }),
            name: None,
            arguments: None,
        }],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let input = body["input"].as_array().unwrap();
    // Empty content should not produce a message item, only function_call
    assert!(!input.is_empty());
}

#[test]
fn test_build_request_body_with_assistant_no_tool_calls() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "assistant".to_string(),
        content: "I can help with that".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let input = body["input"].as_array().unwrap();
    assert_eq!(input[0]["type"], "message");
    assert_eq!(input[0]["role"], "assistant");
}

#[test]
fn test_build_request_body_with_user_tool_call_id() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: "file contents here".into(),
        tool_calls: vec![],
        tool_call_id: Some("call_1".to_string()),
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let input = body["input"].as_array().unwrap();
    assert_eq!(input[0]["type"], "function_call_output");
    assert_eq!(input[0]["call_id"], "call_1");
}

#[test]
fn test_build_request_body_with_tool_message() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "tool".to_string(),
        content: "tool result".into(),
        tool_calls: vec![],
        tool_call_id: Some("call_1".to_string()),
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let input = body["input"].as_array().unwrap();
    assert_eq!(input[0]["type"], "function_call_output");
}

#[test]
fn test_build_request_body_with_tool_message_no_call_id() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "tool".to_string(),
        content: "orphan result".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let input = body["input"].as_array().unwrap();
    assert!(input.is_empty());
}

#[test]
fn test_build_request_body_with_options() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: "Hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(
        &messages,
        &[],
        "gpt-4o",
        &ChatOptions {
            max_tokens: Some(2048),
            temperature: Some(0.7),
            ..Default::default()
        },
    );
    assert_eq!(body["max_output_tokens"], 2048);
    assert_eq!(body["temperature"], 0.7);
}

#[test]
fn test_build_request_body_with_unknown_role() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "custom_role".to_string(),
        content: "custom content".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let input = body["input"].as_array().unwrap();
    assert!(input.is_empty()); // Unknown roles are skipped
}

#[test]
fn test_translate_tools_for_codex_non_function_type() {
    let tools = vec![ToolDefinition {
        tool_type: "non_function".to_string(),
        function: ToolFunctionDefinition {
            name: "ignored".to_string(),
            description: "Should be ignored".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];
    let translated = translate_tools_for_codex(&tools, false);
    assert!(translated.is_empty()); // non-function tools are skipped
}

#[test]
fn test_translate_tools_for_codex_no_description() {
    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "no_desc".to_string(),
            description: String::new(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];
    let translated = translate_tools_for_codex(&tools, false);
    assert_eq!(translated.len(), 1);
    assert!(translated[0].get("description").is_none());
}

#[test]
fn test_parse_codex_response_function_call_bad_args() {
    let data = serde_json::json!({
        "output": [
            {
                "type": "function_call",
                "call_id": "fc_bad",
                "name": "bad_args",
                "arguments": "not valid json"
            }
        ]
    });
    let resp = parse_codex_response(&data);
    assert_eq!(resp.tool_calls.len(), 1);
    // Arguments that fail to parse should get raw fallback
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
fn test_parse_codex_response_unknown_output_type() {
    let data = serde_json::json!({
        "output": [
            {
                "type": "unknown_type",
                "data": "something"
            }
        ]
    });
    let resp = parse_codex_response(&data);
    assert_eq!(resp.content, "");
    assert!(resp.tool_calls.is_empty());
}

#[test]
fn test_resolve_codex_model_all_unsupported_prefixes() {
    let unsupported = [
        "glm-4",
        "claude-3",
        "anthropic-1",
        "gemini-pro",
        "google-1",
        "moonshot-v1",
        "kimi-chat",
        "qwen-7b",
        "deepseek-chat",
        "llama-3",
        "meta-llama-3",
        "mistral-7b",
        "grok-1",
        "xai-1",
        "zhipu-4",
    ];
    for model in &unsupported {
        let r = resolve_codex_model(model);
        assert_eq!(
            r.model, CODEX_DEFAULT_MODEL,
            "Expected default for {}",
            model
        );
        assert_eq!(
            r.fallback_reason, "unsupported model prefix",
            "Expected prefix reason for {}",
            model
        );
    }
}

#[test]
fn test_resolve_codex_model_unsupported_family() {
    let r = resolve_codex_model("my-custom-model");
    assert_eq!(r.model, CODEX_DEFAULT_MODEL);
    assert_eq!(r.fallback_reason, "unsupported model family");
}

#[test]
fn test_resolve_codex_model_whitespace() {
    let r = resolve_codex_model("  gpt-4o  ");
    assert_eq!(r.model, "gpt-4o");
    assert!(r.fallback_reason.is_empty());
}

#[test]
fn test_resolve_codex_model_case_insensitive() {
    let r = resolve_codex_model("GPT-4O");
    assert_eq!(r.model, "gpt-4o");
    assert!(r.fallback_reason.is_empty());
}

#[test]
fn test_codex_with_token_source() {
    let ts: Box<dyn Fn() -> Result<(String, String), String> + Send + Sync> =
        Box::new(|| Ok(("token".to_string(), "account".to_string())));
    let provider = CodexProvider::with_token_source(CodexConfig::default(), ts);
    assert_eq!(provider.name(), "codex");
    assert_eq!(provider.default_model(), CODEX_DEFAULT_MODEL);
}

#[test]
fn test_resolved_codex_model_debug() {
    let r = resolve_codex_model("gpt-4o");
    let debug = format!("{:?}", r);
    assert!(debug.contains("gpt-4o"));
}

// 回归锁（codex lane 视觉支持 2026-12-09，取代旧「降级注记」锁）：
// function_call_output 的 output 仍是字符串（wire 合法约束不放松），纯文本
// 视图（`[图片: <path>]` 标注 part 随文本保留）；图像不再降级注记，缓冲至
// 工具组结束合成 user 消息（input_image data URI）上行。连续两条带图工具
// 结果 → 单次 flush 合并。
#[test]
fn test_build_request_body_tool_output_with_parts_hoists_images() {
    let provider = CodexProvider::new(CodexConfig::default());
    let mk = |tool_call_id: Option<String>| Message {
        role: "tool".to_string(),
        content: MessageContent::Parts(vec![
            ContentPart::Text {
                text: "工具输出".to_string(),
            },
            ContentPart::Image {
                image: ImageSource::Base64 {
                    media_type: "image/png".to_string(),
                    data: "aGVsbG8=".to_string(),
                },
                detail: None,
            },
        ]),
        tool_calls: vec![],
        tool_call_id,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    };

    let messages = vec![
        mk(Some("call_1".to_string())),
        mk(Some("call_2".to_string())),
    ];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let raw = serde_json::to_string(&body).unwrap();
    // 占位注记退役：有真图上行时不再产「不支持视觉输入」文案。
    assert!(!raw.contains("不支持视觉输入"), "占位注记应退役: {raw}");
    let input = body["input"].as_array().unwrap();
    // 两条 function_call_output（文本视图）+ 流末一条合成 user（两图合并）。
    assert_eq!(input.len(), 3, "2 fco + 1 合成消息: {input:?}");
    assert_eq!(input[0]["type"], "function_call_output");
    assert_eq!(input[1]["type"], "function_call_output");
    let out = input[0]["output"].as_str().expect("output 必须是字符串");
    assert!(out.starts_with("工具输出"));
    // output 内无 base64（图在合成消息的 input_image 里，不拼进字符串）。
    assert!(!out.contains("aGVsbG8="), "base64 不得拼进 output: {out}");
    // 合成 user：content 数组 = input_text 标注 + 两张 input_image。
    assert_eq!(input[2]["type"], "message");
    assert_eq!(input[2]["role"], "user");
    let content = input[2]["content"].as_array().expect("合成 content 为数组");
    assert_eq!(content[0]["type"], "input_text");
    assert_eq!(content[0]["text"], "[工具输出图片]");
    assert_eq!(content.len(), 3, "标注 + 两图: {content:?}");
    for part in content.iter().skip(1) {
        assert_eq!(part["type"], "input_image");
        assert_eq!(
            part["image_url"], "data:image/png;base64,aGVsbG8=",
            "data URI 形态"
        );
    }
}

#[test]
fn test_build_request_body_requests_streaming() {
    let provider = CodexProvider::new(CodexConfig {
        api_key: "k".into(),
        account_id: String::new(),
        default_model: String::new(),
        base_url: "http://127.0.0.1:9/v1".into(),
        enable_web_search: false,
        timeout_secs: 10,
        proxy: None,
        stream_mode: String::new(),
    });
    let body = provider.build_request_body(&[], &[], "gpt-4o", &ChatOptions::default());
    assert_eq!(
        body["stream"],
        serde_json::json!(true),
        "非流式请求会撞中转链路墙钟超时（2026-10-13 根因）"
    );
}

/// per-model `stream` 键："no" = 逃生门，body 不带 stream
/// 字段（恢复非流式形态，等完整响应）。
#[test]
fn test_build_request_body_stream_no_omits_stream_field() {
    let provider = CodexProvider::new(CodexConfig {
        api_key: "k".into(),
        account_id: String::new(),
        default_model: String::new(),
        base_url: "http://127.0.0.1:9/v1".into(),
        enable_web_search: false,
        timeout_secs: 10,
        proxy: None,
        stream_mode: "no".into(),
    });
    let body = provider.build_request_body(&[], &[], "gpt-4o", &ChatOptions::default());
    assert!(
        body.get("stream").is_none(),
        "stream=no 必须省略 stream 字段: {body}"
    );
}

/// 传输错误诚实化：连接拒绝（端口 1 无监听）→ Unknown 且
/// message 带 "connect error" 前缀（loop transient 词表成员，可重试），
/// 不再伪装 Timeout。真超时仍归 Timeout（reqwest is_timeout）。
#[tokio::test]
async fn test_chat_transport_error_is_honest_connect_error() {
    let provider = CodexProvider::new(CodexConfig {
        api_key: "k".into(),
        account_id: String::new(),
        default_model: String::new(),
        base_url: "http://127.0.0.1:1".into(),
        enable_web_search: false,
        timeout_secs: 10,
        proxy: None,
        stream_mode: String::new(),
    });
    let messages = vec![Message::text("user", "hi")];
    let err = provider
        .chat(&messages, &[], "gpt-4o", &ChatOptions::default())
        .await
        .unwrap_err();
    match err {
        FailoverError::Unknown { message, .. } => {
            assert!(
                message.starts_with("connect error"),
                "必须带 connect error 前缀: {message}"
            );
            assert!(
                message.contains("127.0.0.1:1"),
                "根因链必须携带目标 URL: {message}"
            );
        }
        other => panic!("预期 Unknown(connect error)，得到 {other:?}"),
    }
}

#[test]
fn test_parse_sse_block_basic() {
    let ev =
        parse_sse_block("event: response.completed\ndata: {\"type\":\"response.completed\"}\n\n");
    assert!(ev.is_some());
    assert_eq!(ev.unwrap()["type"], "response.completed");
}

#[test]
fn test_parse_sse_block_crlf_and_multi_data() {
    // CRLF 行尾 + 多 data: 行拼接（长 JSON 被 SSE 分行是合法形态）
    let ev = parse_sse_block("data: {\"a\":1 bad\r\ndata: token}\r\n\r\n");
    assert!(ev.is_none(), "拼接后非法 JSON 应返回 None");
    let ev = parse_sse_block("data: {\"a\":\r\ndata: 1}\r\n\r\n").expect("拼接后应可解析");
    assert_eq!(ev["a"], serde_json::json!(1));
}

#[test]
fn test_parse_sse_block_ignores_comments_and_non_json() {
    assert!(parse_sse_block(": keep-alive\n\n").is_none());
    assert!(parse_sse_block("data: not-json\n\n").is_none());
    assert!(parse_sse_block("\n\n").is_none());
}

#[test]
fn test_handle_sse_event_completed_yields_response() {
    let ev = serde_json::json!({
        "type": "response.completed",
        "response": {"status": "completed", "output": [
            {"type": "message", "content": [{"type": "output_text", "text": "你好"}]}
        ]}
    });
    match handle_sse_event(&ev) {
        SseOutcome::Finished(resp) => {
            let r = parse_codex_response(&resp);
            assert_eq!(r.content, "你好");
            assert_eq!(r.finish_reason, "stop");
        }
        other => panic!("应 Finished，实际 {other:?}"),
    }
}

#[test]
fn test_handle_sse_event_failed_and_error() {
    // 2026-11-17 治本批：Failed 携完整事件载荷（统一分类入口需要整个事件
    // 做码探测），不再只携 message 文案。
    let failed = serde_json::json!({
        "type": "response.failed",
        "response": {"status": "failed", "error": {"message": "boom"}}
    });
    assert_eq!(
        handle_sse_event(&failed),
        SseOutcome::Failed(failed.clone())
    );
    let err = serde_json::json!({"type": "error", "message": "concURRENCY limit"});
    assert_eq!(handle_sse_event(&err), SseOutcome::Failed(err.clone()));
    // 中间事件全部 Continue
    let delta = serde_json::json!({"type": "response.output_text.delta", "delta": "x"});
    assert_eq!(handle_sse_event(&delta), SseOutcome::Continue);
    let created = serde_json::json!({"type": "response.created", "response": {}});
    assert_eq!(handle_sse_event(&created), SseOutcome::Continue);
}

#[test]
fn test_parse_sse_text_aggregates_completed() {
    let text = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"你\"}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"好\"}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",",
        "\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"你好\"}]}],",
        "\"usage\":{\"input_tokens\":10,\"output_tokens\":2}}}\n\n",
    );
    let r = parse_sse_text(text, "gpt-5.6-sol").expect("终态事件应出结果");
    assert_eq!(r.content, "你好");
    assert_eq!(r.finish_reason, "stop");
    let usage = r.usage.expect("usage 应透传");
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 2);
}

#[test]
fn test_parse_sse_text_crlf_blocks() {
    let text = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[]}}\r\n\r\n";
    let r = parse_sse_text(text, "gpt-4o").expect("CRLF 分块应同样可解析");
    assert_eq!(r.finish_reason, "stop");
}

#[test]
fn test_parse_sse_text_truncated_stream_maps_to_timeout() {
    // 流中途断（无终态事件）→ Timeout（可重试），不是假成功
    let text = concat!(
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"半截\"}\n\n",
    );
    match parse_sse_text(text, "gpt-4o") {
        Err(FailoverError::Timeout { provider, model }) => {
            assert_eq!(provider, "codex");
            assert_eq!(model, "gpt-4o");
        }
        other => panic!("应 Timeout，实际 {other:?}"),
    }
}

// 回归锁：流内 failed/error 文案与真相源（llm_error_class）
// 同判——此前恒 Unknown（不带 connect error 前缀 = 不可重试），上游显式限流
// 文案（"quota exceeded"）反而放弃 fallback 轮转，比断流（Timeout 可重试）
// 处置更差。分类命中 → 对应变体（可轮转语义与 HTTP 429/500 同判）；分类
// 不出维持 Unknown 兜底（不可重试语义不变）。
#[test]
fn test_parse_sse_text_failed_event_classified_by_truth_source() {
    // 限流文案 → RateLimit（可轮转；此前被钉死在 Unknown）。
    let text = concat!(
        "data: {\"type\":\"response.created\",\"response\":{}}\n\n",
        "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",",
        "\"error\":{\"message\":\" quota exceeded \"}}}\n\n",
    );
    match parse_sse_text(text, "gpt-4o") {
        Err(FailoverError::RateLimit { retry_after, .. }) => {
            assert!(retry_after.is_none(), "SSE 事件无 Retry-After 头");
        }
        other => panic!("quota exceeded 应归 RateLimit（可轮转），实际 {other:?}"),
    }

    // 过载文案 → RateLimit（「overloaded 文案按限流对待」是 class_by_message
    // 既有约定——文本层两者同判，处置与 HTTP 429 一致可轮转）。
    let text =
        "data: {\"type\":\"error\",\"message\":\"The model is overloaded, please try again\"}\n\n";
    assert!(matches!(
        parse_sse_text(text, "gpt-4o"),
        Err(FailoverError::RateLimit { .. })
    ));

    // 认证文案 → Auth（诚实归因）。
    let text = "data: {\"type\":\"error\",\"message\":\"invalid api key\"}\n\n";
    assert!(matches!(
        parse_sse_text(text, "gpt-4o"),
        Err(FailoverError::Auth { .. })
    ));

    // 分类不出的未知文案 → "stream failure" 前缀化 Unknown 可重试
    //（2026-11-24 黑名单架构 C1：未识别默认可重试，原文案随前缀保留）。
    let text = concat!(
        "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",",
        "\"error\":{\"message\":\"totally novel failure mode\"}}}\n\n",
    );
    let err = match parse_sse_text(text, "gpt-4o") {
        Err(e) => e,
        Ok(r) => panic!("应分类为错误，实际 {r:?}"),
    };
    match &err {
        FailoverError::Unknown { message, .. } => {
            assert_eq!(
                message,
                "stream failure (model gpt-4o): totally novel failure mode"
            );
        }
        other => panic!("未收录文案应落前缀化 Unknown，实际 {other:?}"),
    }
}

#[test]
fn test_parse_sse_text_incomplete_treated_as_finished() {
    // incomplete（如 length 截断）也是终态：走既有 parse_codex_response 的
    // finish_reason=length 语义，不按断流处理
    let text = concat!(
        "data: {\"type\":\"response.incomplete\",\"response\":{\"status\":\"incomplete\",",
        "\"output\":[{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"截断\"}]}]}}\n\n",
    );
    let r = parse_sse_text(text, "gpt-4o").expect("incomplete 是合法终态");
    assert_eq!(r.finish_reason, "length");
    assert_eq!(r.content, "截断");
}

// ---------------------------------------------------------------------------
// 思考链捕获（形态④）：output[] reasoning summary（非流式与流式终态同构）
// ---------------------------------------------------------------------------

#[test]
fn test_parse_codex_response_reasoning_summary() {
    // output[] 的 reasoning 条目 summary[].text 收进 reasoning_content。
    let data = serde_json::json!({
        "status": "completed",
        "output": [
            {"type": "reasoning", "summary": [
                {"type": "summary_text", "text": "need to read config first"},
                {"type": "summary_text", "text": "then patch the parser"}
            ]},
            {"type": "message", "content": [{"type": "output_text", "text": "done"}]}
        ]
    });
    let resp = parse_codex_response(&data);
    assert_eq!(resp.content, "done");
    assert_eq!(
        resp.reasoning_content.as_deref(),
        Some("need to read config first\n\nthen patch the parser")
    );
}

#[test]
fn test_parse_codex_response_reasoning_only() {
    // 纯 reasoning（无 message）——content 空、reasoning 有值。
    let data = serde_json::json!({
        "status": "completed",
        "output": [
            {"type": "reasoning", "summary": [{"type": "summary_text", "text": "just thinking"}]}
        ]
    });
    let resp = parse_codex_response(&data);
    assert_eq!(resp.content, "");
    assert_eq!(resp.reasoning_content.as_deref(), Some("just thinking"));
}

#[test]
fn test_parse_codex_response_no_reasoning_none() {
    // 无 reasoning 条目 = None（部分请求参数下上游不回传，诚实）。
    let data = serde_json::json!({
        "status": "completed",
        "output": [
            {"type": "message", "content": [{"type": "output_text", "text": "plain"}]}
        ]
    });
    let resp = parse_codex_response(&data);
    assert_eq!(resp.reasoning_content, None);
}

#[test]
fn test_parse_codex_response_reasoning_empty_summary_none() {
    // summary 空/空白段不产壳。
    let data = serde_json::json!({
        "status": "completed",
        "output": [
            {"type": "reasoning", "summary": [{"type": "summary_text", "text": "  "}]},
            {"type": "reasoning"}
        ]
    });
    let resp = parse_codex_response(&data);
    assert_eq!(resp.reasoning_content, None);
}

#[test]
fn test_parse_sse_text_terminal_carries_reasoning() {
    // 流式终态对象与非流式同构：response.completed 的 response 直送
    // parse_codex_response——同一提取器双通路（一处修复两条通路断言）。
    let text = concat!(
        "data: {\"type\":\"response.created\",\"response\":{}}\n\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"mid-stream dropped\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",",
        "\"output\":[{\"type\":\"reasoning\",\"summary\":[{\"type\":\"summary_text\",\"text\":\"terminal summary\"}]},",
        "{\"type\":\"message\",\"content\":[{\"type\":\"output_text\",\"text\":\"answer\"}]}]}}\n\n",
    );
    let r = parse_sse_text(text, "gpt-4o").expect("completed 是合法终态");
    assert_eq!(r.content, "answer");
    assert_eq!(r.reasoning_content.as_deref(), Some("terminal summary"));
}

// ---- 回归锁（BUG-20261114-009）：多条 system 合并而非 last-wins 覆写 ----
// hook 重呼在消息尾部追加 system 角色 "# Hook feedback: ..."（nemesis-agent
// loop/recovery.rs），旧 last-wins 覆写会把 persona 整个顶掉——instructions
// 只剩 hook 文案，模型失去身份与行为契约（anthropic/http lane 都保留全部
// system 内容，本 lane 是唯一覆写者）。
#[test]
fn test_build_request_body_multi_system_merges_not_overwrites() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![
        Message {
            role: "system".to_string(),
            content: "You are nemesis.".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "user".to_string(),
            content: "hi".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "system".to_string(),
            content: "# Hook feedback: fix format".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ];
    let body = provider.build_request_body(&messages, &[], "gpt-5.2", &ChatOptions::default());
    assert_eq!(
        body["instructions"],
        "You are nemesis.\n\n# Hook feedback: fix format"
    );
}

#[test]
fn test_build_request_body_empty_system_section_not_separators() {
    // 空段不拼（悬空分隔符防线）：空 system + 非空 system → 无前导 "\n\n"。
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![
        Message {
            role: "system".to_string(),
            content: String::new().into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "system".to_string(),
            content: "only real section".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ];
    let body = provider.build_request_body(&messages, &[], "gpt-5.2", &ChatOptions::default());
    assert_eq!(body["instructions"], "only real section");
}

// ---- 回归锁（BUG-20261114-010）：200-包装错误/缺 output 响应体不静默成功 ----
// 网关对未知路径回 HTTP 200 + 合法 JSON 错误体（CC Switch 实测形态），旧逻辑
// parse_codex_response 对无 output 载荷 unwrap_or_default → 静默空成功
//（content=""/finish=stop），上游真相被吞。对齐 http lane 2026-09-17 根修。
#[test]
fn test_codex_200_guard_error_body_is_format() {
    let data = serde_json::json!({"code": 500, "msg": "404 NOT_FOUND"});
    match codex_200_guard(&data, &data.to_string()) {
        Err(FailoverError::Format { message, .. }) => {
            assert!(message.contains("missing output array"));
            assert!(message.contains("404 NOT_FOUND"));
        }
        other => panic!("应 Format，实际 {other:?}"),
    }
    // error 字段在场（非 null）→ Format（摘要在场）
    let with_error = serde_json::json!({"error": {"message": "upstream exploded"}});
    match codex_200_guard(&with_error, "EXCERPT") {
        Err(FailoverError::Format { message, .. }) => {
            assert!(message.contains("error body with HTTP 200"));
            assert!(message.contains("EXCERPT"));
        }
        other => panic!("应 Format，实际 {other:?}"),
    }
}

#[test]
fn test_codex_200_guard_legit_shapes_pass() {
    // error:null 视作缺席（http lane 同口径）
    assert!(codex_200_guard(&serde_json::json!({"error": null, "output": []}), "").is_ok());
    // output:[] = 合法空响应（既有 test_parse_codex_response_empty_output 钉住的形态）
    assert!(codex_200_guard(&serde_json::json!({"output": []}), "").is_ok());
    // 正常带内容响应
    assert!(codex_200_guard(&serde_json::json!({"output": [{"type": "message"}]}), "").is_ok());
    // 缺席 → Format
    assert!(
        codex_200_guard(
            &serde_json::json!({"id": "resp_1", "status": "completed"}),
            ""
        )
        .is_err()
    );
    // 非数组（畸形）→ Format
    assert!(codex_200_guard(&serde_json::json!({"output": "text"}), "").is_err());
    // SSE completed 无 response 对象（unwrap_or(Null) 形态）→ Format 不静默
    assert!(codex_200_guard(&serde_json::Value::Null, "null").is_err());
}

// SSE 终态臂同一谓词：completed 载荷缺 output → Format（不静默空成功）；
// 空 output 数组仍合法放行（CRLF 测试钉住的形态不回退）。
#[test]
fn test_parse_sse_text_completed_without_output_is_format() {
    let text = "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"code\":500,\"msg\":\"upstream down\"}}\n\n";
    match parse_sse_text(text, "gpt-4o") {
        Err(FailoverError::Format { message, .. }) => {
            assert!(message.contains("missing output array"));
            assert!(message.contains("upstream down"));
        }
        other => panic!("应 Format，实际 {other:?}"),
    }
}

// BUG-20261119-175：服务器可控 usage i64 满量级——裸加曾 debug panic / 回绕。
#[test]
fn test_parse_codex_response_hostile_usage_saturates_no_panic() {
    let data = serde_json::json!({
        "output": [{ "type": "message", "content": [{ "type": "output_text", "text": "x" }] }],
        "usage": {
            "input_tokens": 9223372036854775807i64,
            "output_tokens": 9223372036854775807i64,
            "cached_input_tokens": 9223372036854775807i64
        }
    });
    let resp = parse_codex_response(&data);
    let u = resp.usage.expect("usage 应存在");
    assert_eq!(u.total_tokens, i64::MAX, "饱和加钳在 i64::MAX");
    assert!(u.prompt_tokens > 0);
}

// ---------------------------------------------------------------------------
// NB-123 同族收口（2026-12-02 批 A）：成功体读路径（SSE 聚合 chunk() 循环 /
// JSON 臂）加读侧绝对墙钟（body_cap::read_success_body_deadline）——上游
// 响应头已到后静默停流时，client 级 .timeout() 不兜底（reqwest 0.12.28
// 实证），到线必须产 Timeout（可重试），不再永久挂死。
// ---------------------------------------------------------------------------

/// 挂死服务器：发 200 响应头 + 可选首块后永久静默（120s >> 测试墙钟）。
async fn spawn_stalling_server(content_type: &str, first_chunk: &[u8]) -> std::net::SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let ct = content_type.to_string();
    let first = first_chunk.to_vec();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        // 先读掉请求头（\r\n\r\n 为止）再写响应——规范 HTTP 时序。
        let mut req = vec![0u8; 8192];
        let _ = sock.read(&mut req).await;
        sock.write_all(
            format!("HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nTransfer-Encoding: chunked\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        if !first.is_empty() {
            sock.write_all(format!("{:x}\r\n", first.len()).as_bytes())
                .await
                .unwrap();
            sock.write_all(&first).await.unwrap();
            sock.write_all(b"\r\n").await.unwrap();
        }
        let _ = sock.flush().await;
        tokio::time::sleep(std::time::Duration::from_secs(120)).await;
    });
    addr
}

/// 挂死流契约断言：15s 内必须收 Timeout{provider="codex"}。
async fn assert_codex_stall_yields_timeout(base_url: String) {
    let provider = CodexProvider::new(CodexConfig {
        api_key: "k".into(),
        account_id: String::new(),
        default_model: String::new(),
        base_url,
        enable_web_search: false,
        timeout_secs: 2,
        proxy: None,
        stream_mode: String::new(),
    });
    let messages = vec![Message::text("user", "hi")];
    let wait = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
    let result = tokio::time::timeout_at(
        wait,
        provider.chat(&messages, &[], "gpt-4o", &ChatOptions::default()),
    )
    .await
    .unwrap_or_else(|_| panic!("挂死流既未完成也未报错（15s 墙钟失效，读路径仍无界）"));
    let err = result.unwrap_err();
    match err {
        FailoverError::Timeout { provider, model } => {
            assert_eq!(provider, "codex");
            assert_eq!(model, "gpt-4o");
        }
        other => panic!("预期 Timeout，得到 {other:?}"),
    }
}

#[tokio::test]
async fn test_codex_sse_stall_hits_wall_clock_deadline() {
    // SSE 臂：响应头 + 一帧事件后静默停流（auto 语义 stream:true 线缆）。
    let addr = spawn_stalling_server(
        "text/event-stream",
        b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
    )
    .await;
    assert_codex_stall_yields_timeout(format!("http://{addr}")).await;
}

#[tokio::test]
async fn test_codex_json_body_stall_hits_wall_clock_deadline() {
    // JSON 臂（服务端忽略 stream 回整包）：半截 body 后静默。
    let addr = spawn_stalling_server("application/json", b"{\"id\":").await;
    assert_codex_stall_yields_timeout(format!("http://{addr}")).await;
}

// R2099 横向排查（BUG-20261121-016 同族）：codex lane Responses usage
// 负值钳 0——敌意/故障端点负报数不流入计价。
#[test]
fn test_parse_codex_response_negative_usage_clamped() {
    let data = serde_json::json!({
        "output": [{"type": "message", "role": "assistant",
                    "content": [{"type": "output_text", "text": "hi"}]}],
        "usage": {
            "input_tokens": -5,
            "output_tokens": -3,
            "input_tokens_details": {"cached_tokens": -8}
        }
    });
    let resp = parse_codex_response(&data);
    let u = resp.usage.expect("usage 应存在");
    assert_eq!(u.prompt_tokens, 0, "负 input 钳 0");
    assert_eq!(u.completion_tokens, 0, "负 output 钳 0");
    assert_eq!(
        u.cached_tokens,
        Some(0),
        "负 cached 钳 0（既有 clamp 上界联动）"
    );
    assert_eq!(u.total_tokens, 0);
}

// ---------------------------------------------------------------------------
// codex lane 视觉支持（2026-12-09 看图 BUG 修复）：user 带图 input_image、
// 工具图 hoisting、无图字节零漂移。
// ---------------------------------------------------------------------------

/// user Parts 带图 → content 数组（input_text + input_image data URI），
/// 占位注记退役。
#[test]
fn test_build_request_body_user_image_parts_input_image() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: MessageContent::Parts(vec![
            ContentPart::Text {
                text: "看这张图".to_string(),
            },
            ContentPart::Image {
                image: ImageSource::Base64 {
                    media_type: "image/png".to_string(),
                    data: "aGVsbG8=".to_string(),
                },
                detail: Some(ImageDetail::High),
            },
        ]),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let raw = serde_json::to_string(&body).unwrap();
    assert!(!raw.contains("不支持视觉输入"), "占位注记应退役: {raw}");
    let input = body["input"].as_array().unwrap();
    assert_eq!(input.len(), 1);
    assert_eq!(input[0]["type"], "message");
    assert_eq!(input[0]["role"], "user");
    let content = input[0]["content"].as_array().expect("带图 content 为数组");
    assert_eq!(content.len(), 2);
    assert_eq!(
        content[0],
        serde_json::json!({"type": "input_text", "text": "看这张图"})
    );
    assert_eq!(content[1]["type"], "input_image");
    assert_eq!(content[1]["image_url"], "data:image/png;base64,aGVsbG8=");
    assert_eq!(
        content[1]["detail"], "high",
        "detail 透传（Responses 平铺）"
    );
}

/// user 带图（ImageSource::Url）→ image_url 原样透传（不做 data URI 包装）。
#[test]
fn test_build_request_body_user_url_image_passthrough() {
    let provider = CodexProvider::new(CodexConfig::default());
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
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let content = body["input"][0]["content"].as_array().unwrap();
    assert_eq!(content[1]["type"], "input_image");
    assert_eq!(content[1]["image_url"], "https://example.com/a.png");
    assert!(content[1].get("detail").is_none(), "None 不传 detail");
}

/// user 纯文本 → content 保持字符串（字节兼容现网请求，prompt cache 前缀）。
#[test]
fn test_build_request_body_user_plain_text_string_unchanged() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: "Hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let input = body["input"].as_array().unwrap();
    assert_eq!(input.len(), 1);
    assert_eq!(
        input[0]["content"],
        serde_json::Value::String("Hello".to_string()),
        "无图 content 必须保持字符串形态"
    );
}

/// 全无图混合序列（system/user/assistant(tool_calls)/tool/user）→
/// input 序列与修复前形态逐项相等（golden：视觉支持不得扰动无图流）。
#[test]
fn test_build_request_body_no_image_golden() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![
        Message {
            role: "system".to_string(),
            content: "sys".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "user".to_string(),
            content: "ask".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "assistant".to_string(),
            content: "let me check".into(),
            tool_calls: vec![ToolCall {
                id: "call_1".to_string(),
                call_type: Some("function".to_string()),
                function: Some(FunctionCall {
                    name: "read_image".to_string(),
                    arguments: "{}".to_string(),
                }),
                name: Some("read_image".to_string()),
                arguments: None,
            }],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "tool".to_string(),
            content: "tool result".into(),
            tool_calls: vec![],
            tool_call_id: Some("call_1".to_string()),
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
        Message {
            role: "user".to_string(),
            content: "next".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let input = body["input"].as_array().unwrap();
    // 无图流不插合成消息：user / assistant 正文 / function_call / tool(fco) / user。
    // （assistant 携 tool_calls 且正文非空 → message + function_call 两元素，
    // 修复前既有行为。）
    let types: Vec<&str> = input.iter().filter_map(|v| v["type"].as_str()).collect();
    assert_eq!(
        types,
        vec![
            "message",
            "message",
            "function_call",
            "function_call_output",
            "message"
        ],
        "无图流零变化: {input:?}"
    );
    assert_eq!(input[0]["content"], "ask");
    assert_eq!(input[1]["content"], "let me check");
    assert_eq!(input[3]["output"], "tool result");
    assert_eq!(input[4]["content"], "next");
    // instructions 合并语义不变（system "sys" → body.instructions）。
    assert_eq!(body["instructions"], "sys");
}

/// flush 时机：tool 带图后跟 user → 合成消息插在 user 之前（非流末补插），
/// 且 assistant(下一轮) 之前同样生效。
#[test]
fn test_build_request_body_tool_group_flush_before_next_message() {
    let provider = CodexProvider::new(CodexConfig::default());
    let mk_tool = |call_id: &str| Message {
        role: "tool".to_string(),
        content: MessageContent::Parts(vec![
            ContentPart::Text {
                text: "结果".to_string(),
            },
            ContentPart::Image {
                image: ImageSource::Base64 {
                    media_type: "image/jpeg".to_string(),
                    data: "anM=".to_string(),
                },
                detail: None,
            },
        ]),
        tool_calls: vec![],
        tool_call_id: Some(call_id.to_string()),
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    };
    let messages = vec![
        mk_tool("call_1"),
        Message {
            role: "user".to_string(),
            content: "继续".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: HashMap::new(),
        },
    ];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let input = body["input"].as_array().unwrap();
    assert_eq!(input.len(), 3, "fco + 合成user + user: {input:?}");
    assert_eq!(input[0]["type"], "function_call_output");
    assert_eq!(input[1]["type"], "message");
    assert_eq!(input[1]["role"], "user", "合成消息");
    assert_eq!(
        input[1]["content"][1]["image_url"],
        "data:image/jpeg;base64,anM="
    );
    assert_eq!(input[2]["content"], "继续", "真实 user 排在合成消息之后");
}

/// user 携 tool_call_id 带图（tool-result 双形态之二）：output 字符串 +
/// 图 hoisting，同样不再产注记。
#[test]
fn test_build_request_body_user_tool_call_id_with_image_hoists() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: MessageContent::Parts(vec![
            ContentPart::Text {
                text: "输出".to_string(),
            },
            ContentPart::Image {
                image: ImageSource::Base64 {
                    media_type: "image/png".to_string(),
                    data: "aGVsbG8=".to_string(),
                },
                detail: None,
            },
        ]),
        tool_calls: vec![],
        tool_call_id: Some("call_9".to_string()),
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let raw = serde_json::to_string(&body).unwrap();
    assert!(!raw.contains("不支持视觉输入"), "占位注记应退役: {raw}");
    let input = body["input"].as_array().unwrap();
    assert_eq!(input.len(), 2, "fco + 流末合成: {input:?}");
    assert_eq!(input[0]["type"], "function_call_output");
    assert_eq!(input[0]["call_id"], "call_9");
    assert_eq!(input[0]["output"], "输出", "output 为纯文本视图");
    assert_eq!(input[1]["role"], "user");
    assert_eq!(
        input[1]["content"][1]["image_url"],
        "data:image/png;base64,aGVsbG8="
    );
}

/// assistant 带图（防御位，agent 侧不产此形态）→ 保留诚实注记、无
/// input_image（与 anthropic lane 同口径，最小 diff）。
#[test]
fn test_build_request_body_assistant_image_defensive_note() {
    let provider = CodexProvider::new(CodexConfig::default());
    let messages = vec![Message {
        role: "assistant".to_string(),
        content: MessageContent::Parts(vec![
            ContentPart::Text {
                text: "嗯".to_string(),
            },
            ContentPart::Image {
                image: ImageSource::Base64 {
                    media_type: "image/png".to_string(),
                    data: "aGVsbG8=".to_string(),
                },
                detail: None,
            },
        ]),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    }];
    let body = provider.build_request_body(&messages, &[], "gpt-4o", &ChatOptions::default());
    let raw = serde_json::to_string(&body).unwrap();
    assert!(raw.contains("1 张图片"), "assistant 防御位注记保留: {raw}");
    assert!(!raw.contains("aGVsbG8="), "防御位图不上行: {raw}");
}
