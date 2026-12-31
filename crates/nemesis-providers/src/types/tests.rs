use super::*;

#[test]
fn test_message_serialization() {
    let msg = Message {
        role: "user".to_string(),
        content: "Hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    };
    let json = serde_json::to_string(&msg).unwrap();
    assert!(json.contains("\"role\":\"user\""));
}

#[test]
fn test_tool_call_parsing() {
    let json = r#"{"id":"call_123","function":{"name":"read_file","arguments":"{\"path\":\"/tmp/test\"}"}}"#;
    let tc: ToolCall = serde_json::from_str(json).unwrap();
    assert_eq!(tc.id, "call_123");
    assert_eq!(tc.function.as_ref().unwrap().name, "read_file");
}

#[test]
fn test_llm_response_parsing() {
    let json = r#"{
        "content": "Hello!",
        "tool_calls": [],
        "finish_reason": "stop",
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    }"#;
    let resp: LLMResponse = serde_json::from_str(json).unwrap();
    assert_eq!(resp.content, "Hello!");
    assert_eq!(resp.usage.unwrap().total_tokens, 15);
}

#[test]
fn test_tool_definition() {
    let td = ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "read_file".to_string(),
            description: "Read a file".to_string(),
            parameters: serde_json::json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        },
    };
    let json = serde_json::to_string(&td).unwrap();
    assert!(json.contains("\"read_file\""));
}

#[test]
fn test_provider_model_config_new() {
    let cfg = ProviderModelConfig::new("gpt-4o");
    assert_eq!(cfg.primary, "gpt-4o");
    assert!(cfg.fallbacks.is_empty());
    assert!(!cfg.has_fallbacks());
}

#[test]
fn test_provider_model_config_with_fallbacks() {
    let cfg = ProviderModelConfig::with_fallbacks("gpt-4o", &["gpt-4o-mini", "gpt-3.5-turbo"]);
    assert_eq!(cfg.primary, "gpt-4o");
    assert_eq!(cfg.fallbacks, vec!["gpt-4o-mini", "gpt-3.5-turbo"]);
    assert!(cfg.has_fallbacks());
}

#[test]
fn test_provider_model_config_all_models() {
    let cfg = ProviderModelConfig::with_fallbacks("gpt-4o", &["gpt-4o-mini"]);
    let all = cfg.all_models();
    assert_eq!(all, vec!["gpt-4o", "gpt-4o-mini"]);
}

#[test]
fn test_provider_model_config_serialization() {
    let cfg = ProviderModelConfig::with_fallbacks("gpt-4o", &["gpt-4o-mini"]);
    let json = serde_json::to_string(&cfg).unwrap();
    assert!(json.contains("\"primary\":\"gpt-4o\""));
    assert!(json.contains("\"fallbacks\""));
}

#[test]
fn test_provider_model_config_deserialization() {
    let json = r#"{"primary":"claude-3","fallbacks":["claude-3-haiku"]}"#;
    let cfg: ProviderModelConfig = serde_json::from_str(json).unwrap();
    assert_eq!(cfg.primary, "claude-3");
    assert_eq!(cfg.fallbacks, vec!["claude-3-haiku"]);
}

// ============================================================
// Additional tests for missing coverage
// ============================================================

#[test]
fn test_message_with_tool_calls() {
    let msg = Message {
        role: "assistant".to_string(),
        content: "".into(),
        tool_calls: vec![ToolCall {
            id: "call_1".to_string(),
            call_type: Some("function".to_string()),
            function: Some(FunctionCall {
                name: "read_file".to_string(),
                arguments: r#"{"path":"/tmp"}"#.to_string(),
            }),
            name: None,
            arguments: None,
        }],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    };
    let json = serde_json::to_string(&msg).unwrap();
    let deserialized: Message = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.tool_calls.len(), 1);
}

#[test]
fn test_message_with_tool_call_id() {
    let msg = Message {
        role: "tool".to_string(),
        content: "file contents".into(),
        tool_calls: vec![],
        tool_call_id: Some("call_123".to_string()),
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    };
    let json = serde_json::to_string(&msg).unwrap();
    assert!(json.contains("call_123"));
    let deserialized: Message = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.tool_call_id, Some("call_123".to_string()));
}

#[test]
fn test_message_with_timestamp() {
    let now = chrono::Local::now();
    let msg = Message {
        role: "user".to_string(),
        content: "hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: Some(now),
        reasoning_content: None,
        extra: HashMap::new(),
    };
    let json = serde_json::to_string(&msg).unwrap();
    let deserialized: Message = serde_json::from_str(&json).unwrap();
    assert!(deserialized.timestamp.is_some());
}

#[test]
fn test_message_skip_empty_tool_calls() {
    let msg = Message {
        role: "user".to_string(),
        content: "hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    };
    let json = serde_json::to_string(&msg).unwrap();
    // Empty tool_calls should be skipped
    assert!(!json.contains("tool_calls"));
}

#[test]
fn test_message_skip_none_fields() {
    let msg = Message {
        role: "user".to_string(),
        content: "hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: HashMap::new(),
    };
    let json = serde_json::to_string(&msg).unwrap();
    assert!(!json.contains("tool_call_id"));
    assert!(!json.contains("timestamp"));
}

#[test]
fn test_tool_call_serialization_roundtrip() {
    let tc = ToolCall {
        id: "call_abc".to_string(),
        call_type: Some("function".to_string()),
        function: Some(FunctionCall {
            name: "read_file".to_string(),
            arguments: r#"{"path":"/test"}"#.to_string(),
        }),
        name: Some("read_file".to_string()),
        arguments: Some({
            let mut m = HashMap::new();
            m.insert("path".to_string(), serde_json::json!("/test"));
            m
        }),
    };
    let json = serde_json::to_string(&tc).unwrap();
    let deserialized: ToolCall = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.id, "call_abc");
    assert_eq!(deserialized.call_type, Some("function".to_string()));
    assert_eq!(deserialized.name, Some("read_file".to_string()));
}

#[test]
fn test_tool_call_skip_none_fields() {
    let tc = ToolCall {
        id: "call_1".to_string(),
        call_type: None,
        function: None,
        name: None,
        arguments: None,
    };
    let json = serde_json::to_string(&tc).unwrap();
    assert!(!json.contains("type"));
    assert!(!json.contains("function"));
    assert!(!json.contains("name"));
    assert!(!json.contains("arguments"));
}

#[test]
fn test_function_call_serialization() {
    let fc = FunctionCall {
        name: "test".to_string(),
        arguments: "{}".to_string(),
    };
    let json = serde_json::to_string(&fc).unwrap();
    let deserialized: FunctionCall = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.name, "test");
    assert_eq!(deserialized.arguments, "{}");
}

#[test]
fn test_llm_response_no_usage_serialization() {
    let resp = LLMResponse {
        content: "Hello".into(),
        tool_calls: vec![],
        finish_reason: "stop".to_string(),
        usage: None,
        reasoning_content: None,
        extra: HashMap::new(),
        raw_request_body: None,
        raw_response_body: None,
    };
    let json = serde_json::to_string(&resp).unwrap();
    assert!(!json.contains("usage"));
}

#[test]
fn test_llm_response_with_tool_calls_serialization() {
    let resp = LLMResponse {
        content: "".into(),
        tool_calls: vec![ToolCall {
            id: "c1".to_string(),
            call_type: Some("function".to_string()),
            function: Some(FunctionCall {
                name: "tool1".to_string(),
                arguments: "{}".to_string(),
            }),
            name: None,
            arguments: None,
        }],
        finish_reason: "tool_calls".to_string(),
        usage: Some(UsageInfo {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            cached_tokens: None,
            cache_creation_tokens: None,
            cache_read_tokens: None,
            reasoning_tokens: None,
        }),
        reasoning_content: None,
        extra: HashMap::new(),
        raw_request_body: None,
        raw_response_body: None,
    };
    let json = serde_json::to_string(&resp).unwrap();
    let deserialized: LLMResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.tool_calls.len(), 1);
    assert_eq!(deserialized.usage.unwrap().total_tokens, 15);
}

#[test]
fn test_usage_info_serialization() {
    let usage = UsageInfo {
        prompt_tokens: 100,
        completion_tokens: 50,
        total_tokens: 150,
        cached_tokens: None,
        cache_creation_tokens: None,
        cache_read_tokens: None,
        reasoning_tokens: None,
    };
    let json = serde_json::to_string(&usage).unwrap();
    let deserialized: UsageInfo = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.prompt_tokens, 100);
    assert_eq!(deserialized.completion_tokens, 50);
    assert_eq!(deserialized.total_tokens, 150);
}

#[test]
fn test_tool_definition_default_type() {
    let json =
        r#"{"function":{"name":"test","description":"a test","parameters":{"type":"object"}}}"#;
    let td: ToolDefinition = serde_json::from_str(json).unwrap();
    assert_eq!(td.tool_type, "function");
}

#[test]
fn test_tool_definition_explicit_type() {
    let json =
        r#"{"type":"custom","function":{"name":"test","description":"a test","parameters":{}}}"#;
    let td: ToolDefinition = serde_json::from_str(json).unwrap();
    assert_eq!(td.tool_type, "custom");
}

#[test]
fn test_tool_function_definition() {
    let tfd = ToolFunctionDefinition {
        name: "my_tool".to_string(),
        description: "A test tool".to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File path" }
            },
            "required": ["path"]
        }),
    };
    let json = serde_json::to_string(&tfd).unwrap();
    let deserialized: ToolFunctionDefinition = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.name, "my_tool");
}

#[test]
fn test_chat_options_default() {
    let opts = ChatOptions::default();
    assert!(opts.temperature.is_none());
    assert!(opts.max_tokens.is_none());
    assert!(opts.top_p.is_none());
    assert!(opts.stop.is_none());
    assert!(opts.extra.is_empty());
}

#[test]
fn test_chat_options_with_extra() {
    let mut extra = HashMap::new();
    extra.insert(
        "custom_field".to_string(),
        serde_json::json!("custom_value"),
    );
    let opts = ChatOptions {
        temperature: Some(0.7),
        max_tokens: Some(4096),
        top_p: Some(0.9),
        stop: Some(vec!["END".to_string()]),
        reasoning_effort: None,
        per_request_extra_body: None,
        extra,
    };
    assert_eq!(opts.temperature, Some(0.7));
    assert_eq!(opts.extra.get("custom_field").unwrap(), "custom_value");
}

#[test]
fn test_provider_model_config_deserialization_defaults() {
    let json = r#"{}"#;
    let cfg: ProviderModelConfig = serde_json::from_str(json).unwrap();
    assert_eq!(cfg.primary, "");
    assert!(cfg.fallbacks.is_empty());
    assert!(!cfg.has_fallbacks());
}

#[test]
fn test_provider_model_config_all_models_empty_fallbacks() {
    let cfg = ProviderModelConfig::new("gpt-4");
    let all = cfg.all_models();
    assert_eq!(all, vec!["gpt-4"]);
}

#[test]
fn test_provider_model_config_all_models_order() {
    let cfg = ProviderModelConfig::with_fallbacks("primary", &["fb1", "fb2", "fb3"]);
    let all = cfg.all_models();
    assert_eq!(all, vec!["primary", "fb1", "fb2", "fb3"]);
}

#[test]
fn test_token_source_type_serialization() {
    let ts = TokenSourceType::Static;
    let json = serde_json::to_string(&ts).unwrap();
    assert!(json.contains("Static"));

    let ts = TokenSourceType::OAuth;
    let json = serde_json::to_string(&ts).unwrap();
    assert!(json.contains("OAuth"));

    let ts = TokenSourceType::CliCredentials;
    let json = serde_json::to_string(&ts).unwrap();
    assert!(json.contains("CliCredentials"));
}

#[test]
fn test_token_source_type_deserialization() {
    let ts: TokenSourceType = serde_json::from_str("\"Static\"").unwrap();
    assert!(matches!(ts, TokenSourceType::Static));

    let ts: TokenSourceType = serde_json::from_str("\"OAuth\"").unwrap();
    assert!(matches!(ts, TokenSourceType::OAuth));

    let ts: TokenSourceType = serde_json::from_str("\"CliCredentials\"").unwrap();
    assert!(matches!(ts, TokenSourceType::CliCredentials));
}

// ---- Additional coverage tests for 95%+ ----

#[test]
fn test_tool_call_serialization() {
    let tc = ToolCall {
        id: "call_123".to_string(),
        call_type: Some("function".to_string()),
        function: Some(FunctionCall {
            name: "file_read".to_string(),
            arguments: "{\"path\": \"/tmp/test\"}".to_string(),
        }),
        name: None,
        arguments: None,
    };
    let json = serde_json::to_string(&tc).unwrap();
    let parsed: ToolCall = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.id, "call_123");
    assert!(parsed.function.is_some());
    assert_eq!(parsed.function.unwrap().name, "file_read");
}

#[test]
fn test_tool_call_minimal() {
    let tc = ToolCall {
        id: "call_456".to_string(),
        call_type: None,
        function: None,
        name: Some("direct_tool".to_string()),
        arguments: Some({
            let mut m = HashMap::new();
            m.insert("key".to_string(), serde_json::json!("value"));
            m
        }),
    };
    let json = serde_json::to_string(&tc).unwrap();
    let parsed: ToolCall = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.name, Some("direct_tool".to_string()));
    assert!(parsed.arguments.is_some());
}

#[test]
fn test_llm_response_serialization() {
    let resp = LLMResponse {
        content: "Hello!".into(),
        tool_calls: vec![],
        finish_reason: "stop".to_string(),
        usage: Some(UsageInfo {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            cached_tokens: None,
            cache_creation_tokens: None,
            cache_read_tokens: None,
            reasoning_tokens: None,
        }),
        reasoning_content: None,
        extra: HashMap::new(),
        raw_request_body: None,
        raw_response_body: None,
    };
    let json = serde_json::to_string(&resp).unwrap();
    let parsed: LLMResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.content, "Hello!");
    assert_eq!(parsed.finish_reason, "stop");
    assert!(resp.usage.is_some());
}

#[test]
fn test_provider_model_config_has_fallbacks_v2() {
    let cfg = ProviderModelConfig::with_fallbacks("primary", &["fb1"]);
    assert!(cfg.has_fallbacks());
}

#[test]
fn test_provider_model_config_no_fallbacks_v2() {
    let cfg = ProviderModelConfig::new("only_model");
    assert!(!cfg.has_fallbacks());
}

#[test]
fn test_tool_definition_serialization() {
    let td = ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "test_tool".to_string(),
            description: "test description".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    };
    let json = serde_json::to_string(&td).unwrap();
    assert!(json.contains("test_tool"));
    assert!(json.contains("function"));
}

// ============================================================
// 内容类型多态（=A）验证：serde 三态 + 旧快照兼容 + helper
// ============================================================

#[test]
fn test_message_content_text_serializes_as_json_string() {
    // 纯文本形态必须序列化为 JSON 字符串（字节兼容现网请求，快照契约）
    let c = MessageContent::Text("hello 世界".to_string());
    let json = serde_json::to_string(&c).unwrap();
    assert_eq!(json, r#""hello 世界""#);
}

#[test]
fn test_message_content_parts_serialize_as_array() {
    let c = MessageContent::Parts(vec![
        ContentPart::Text {
            text: "看这张图".to_string(),
        },
        ContentPart::Image {
            image: ImageSource::Url("https://example.com/a.png".to_string()),
            detail: None,
        },
    ]);
    let json = serde_json::to_string(&c).unwrap();
    assert_eq!(
        json,
        r#"[{"type":"text","text":"看这张图"},{"type":"image","image":{"url":"https://example.com/a.png"}}]"#
    );
}

#[test]
fn test_message_content_serde_roundtrip_three_forms() {
    // 形态 1：纯字符串
    let c: MessageContent = serde_json::from_str(r#""plain text""#).unwrap();
    assert_eq!(c, MessageContent::Text("plain text".to_string()));

    // 形态 2：纯文本数组
    let c: MessageContent =
        serde_json::from_str(r#"[{"type":"text","text":"a"},{"type":"text","text":"b"}]"#).unwrap();
    match c {
        MessageContent::Parts(parts) => {
            assert_eq!(parts.len(), 2);
            assert_eq!(parts[0], ContentPart::Text { text: "a".into() });
        }
        other => panic!("expected Parts, got {:?}", other),
    }

    // 形态 3：混合（文本 + base64 图 + detail）round-trip
    let original = MessageContent::Parts(vec![
        ContentPart::Text {
            text: "这是什么".to_string(),
        },
        ContentPart::Image {
            image: ImageSource::Base64 {
                media_type: "image/png".to_string(),
                data: "aGVsbG8=".to_string(),
            },
            detail: Some(ImageDetail::Low),
        },
    ]);
    let json = serde_json::to_string(&original).unwrap();
    let back: MessageContent = serde_json::from_str(&json).unwrap();
    assert_eq!(back, original);
    // detail 序列化形态
    assert!(json.contains(r#""detail":"low""#));
    assert!(json.contains(r#""base64""#));
    assert!(json.contains(r#""media_type":"image/png""#));
}

#[test]
fn test_legacy_continuation_snapshot_string_content_loads() {
    // 旧集群续行快照 messages 字段存 provider Message 的 raw JSON，
    // content 恒为字符串（goal 向后兼容红线）：from_value 加载路径必须可用
    let legacy = serde_json::json!([
        { "role": "user", "content": "看看这个" },
        {
            "role": "assistant",
            "content": "",
            "tool_calls": [
                {
                    "id": "call_1",
                    "type": "function",
                    "function": { "name": "cluster_rpc", "arguments": "{}" }
                }
            ]
        },
        { "role": "user", "content": "工具结果文本", "tool_call_id": "call_1" }
    ]);
    let messages: Vec<Message> = serde_json::from_value(legacy).unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].content, "看看这个");
    assert!(messages[0].content.is_pure_text());
    assert_eq!(messages[2].tool_call_id.as_deref(), Some("call_1"));

    // null content 兜底宽容 → Text("")
    let nulled: MessageContent = serde_json::from_str("null").unwrap();
    assert_eq!(nulled, MessageContent::Text(String::new()));
}

#[test]
fn test_message_content_helpers() {
    let text = MessageContent::Text("abc".to_string());
    assert_eq!(text.as_text(), Some("abc"));
    assert_eq!(text.to_text(), "abc");
    assert!(text.is_pure_text());
    assert!(!text.is_empty());
    assert!(!text.has_image());
    assert!(text.contains("bc"));
    // Display（format! 兼容）
    assert_eq!(format!("{}", text), "abc");
    // From / PartialEq<&str>
    let from_str: MessageContent = "xyz".into();
    let from_string: MessageContent = String::from("xyz").into();
    assert_eq!(from_str, from_string);
    assert_eq!(from_str, "xyz");

    let parts = MessageContent::Parts(vec![
        ContentPart::Text {
            text: "行1".to_string(),
        },
        ContentPart::Image {
            image: ImageSource::Url("https://x/y.png".to_string()),
            detail: None,
        },
        ContentPart::Text {
            text: "行2".to_string(),
        },
    ]);
    // Parts 不是纯文本形态；as_text 返回 None
    assert_eq!(parts.as_text(), None);
    assert!(!parts.is_pure_text());
    // to_text 拼 text part、跳过图片
    assert_eq!(parts.to_text(), "行1\n行2");
    // 图片查询
    assert!(parts.has_image());
    assert_eq!(parts.images().len(), 1);
    // 空判断
    assert!(MessageContent::Text(String::new()).is_empty());
    assert!(MessageContent::Parts(vec![]).is_empty());
    // contains 走文本视图
    assert!(parts.contains("行2"));
    assert!(!parts.contains("https"));
}

#[test]
fn test_message_with_parts_serde_roundtrip() {
    let msg = Message::parts(
        "user",
        vec![
            ContentPart::Text {
                text: "看看".to_string(),
            },
            ContentPart::Image {
                image: ImageSource::Base64 {
                    media_type: "image/jpeg".to_string(),
                    data: "Zml2ZQ==".to_string(),
                },
                detail: Some(ImageDetail::High),
            },
        ],
    );
    let json = serde_json::to_string(&msg).unwrap();
    // content 字段内联为数组（Message 序列化不受多态影响）
    assert!(json.contains(r#""content":[{"type":"text","text":"看看"},{"type":"image""#));
    let back: Message = serde_json::from_str(&json).unwrap();
    assert_eq!(back.role, "user");
    assert!(back.content.has_image());
    assert_eq!(back.content.to_text(), "看看");

    // 便捷构造器
    let plain = Message::text("user", "hi");
    assert_eq!(plain.content, "hi");
    assert!(plain.content.is_pure_text());
    assert!(plain.tool_calls.is_empty());
    assert_eq!(plain.content_str(), "hi");
}

#[test]
fn test_to_prompt_text_with_image_note_degrade() {
    // 纯文本：原样，无占位
    let text = MessageContent::Text("hello".to_string());
    assert_eq!(text.to_prompt_text_with_image_note(), "hello");

    // 含图：追加占位（诚实降级）
    let with_img = MessageContent::Parts(vec![
        ContentPart::Text {
            text: "看".to_string(),
        },
        ContentPart::Image {
            image: ImageSource::Url("https://x/y.png".to_string()),
            detail: None,
        },
    ]);
    assert_eq!(
        with_img.to_prompt_text_with_image_note(),
        "看\n[用户附带 1 张图片（当前委派通道不支持视觉输入）]"
    );

    // 两张图计数正确
    let two = MessageContent::Parts(vec![
        ContentPart::Image {
            image: ImageSource::Url("https://x/1.png".to_string()),
            detail: None,
        },
        ContentPart::Image {
            image: ImageSource::Url("https://x/2.png".to_string()),
            detail: None,
        },
    ]);
    assert!(two.to_prompt_text_with_image_note().contains("2 张图片"));
}

// ---------------------------------------------------------------------------
// Phase 5 E2：messages_to_openai_json 工具结果图像提升
// ---------------------------------------------------------------------------

use crate::types::{ContentPart, ImageSource, Message, MessageContent};

fn e2_img(b64: &str) -> ContentPart {
    ContentPart::Image {
        image: ImageSource::Base64 {
            media_type: "image/png".to_string(),
            data: b64.to_string(),
        },
        detail: None,
    }
}

/// 纯文本流（无图）零变化：不插合成 user 消息，字节形态与旧版一致。
#[test]
fn e2_text_only_flow_unchanged() {
    let messages = vec![
        Message {
            role: "user".to_string(),
            content: MessageContent::Text("hi".to_string()),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: Default::default(),
        },
        Message {
            role: "assistant".to_string(),
            content: MessageContent::Text("ok".to_string()),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: Default::default(),
        },
    ];
    let v = messages_to_openai_json(&messages);
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["content"], "hi");
    assert_eq!(arr[1]["content"], "ok");
}

/// 工具结果组（两条 role=tool 带图）→ 图像合并提升为组后**一条**合成
/// user 消息；工具消息本体 content = 纯文本视图（[图片: <path>] 标注
/// 随文本保留），无 image_url part 泄漏进 tool 消息。
#[test]
fn e2_tool_images_hoisted_after_group() {
    let messages = vec![
        Message {
            role: "user".to_string(),
            content: MessageContent::Text("看图".to_string()),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: Default::default(),
        },
        // assistant 带 tool_calls（组头）
        Message {
            role: "assistant".to_string(),
            content: MessageContent::Text("".to_string()),
            tool_calls: vec![crate::types::ToolCall {
                id: "call_1".to_string(),
                call_type: Some("function".to_string()),
                function: Some(crate::types::FunctionCall {
                    name: "read_image".to_string(),
                    arguments: "{}".to_string(),
                }),
                name: None,
                arguments: None,
            }],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: Default::default(),
        },
        // 工具结果 1：文本 + [图片:] 标注 + 图
        Message {
            role: "tool".to_string(),
            content: MessageContent::Parts(vec![
                ContentPart::Text {
                    text: "Image attached".to_string(),
                },
                ContentPart::Text {
                    text: "[图片: /tmp/a.png]".to_string(),
                },
                e2_img("QUFB"),
            ]),
            tool_calls: vec![],
            tool_call_id: Some("call_1".to_string()),
            timestamp: None,
            reasoning_content: None,
            extra: Default::default(),
        },
        // 工具结果 2：仅图
        Message {
            role: "tool".to_string(),
            content: MessageContent::Parts(vec![e2_img("QkJC")]),
            tool_calls: vec![],
            tool_call_id: Some("call_2".to_string()),
            timestamp: None,
            reasoning_content: None,
            extra: Default::default(),
        },
        // 组后消息（触发提升点）
        Message {
            role: "assistant".to_string(),
            content: MessageContent::Text("看到了".to_string()),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: Default::default(),
        },
    ];
    let v = messages_to_openai_json(&messages);
    let arr = v.as_array().unwrap();
    // user, assistant, tool1, tool2, 合成 user(图), assistant = 6
    assert_eq!(arr.len(), 6);
    // 工具消息本体：纯文本视图，无 image_url
    assert_eq!(arr[2]["role"], "tool");
    assert_eq!(arr[2]["tool_call_id"], "call_1");
    let t1 = arr[2]["content"].as_str().unwrap();
    assert!(t1.contains("Image attached"));
    assert!(t1.contains("[图片: /tmp/a.png]"));
    assert!(!t1.contains("QUFB"), "图字节不得留在 tool 消息");
    assert_eq!(arr[3]["content"], "");
    // 合成 user 消息：两图依序（QUFB、QkJC）
    assert_eq!(arr[4]["role"], "user");
    let imgs = arr[4]["content"].as_array().unwrap();
    let urls: Vec<&str> = imgs
        .iter()
        .map(|p| p["image_url"]["url"].as_str().unwrap())
        .collect();
    assert_eq!(urls.len(), 2);
    assert!(urls[0].ends_with("base64,QUFB"));
    assert!(urls[1].ends_with("base64,QkJC"));
    // 组后 assistant 排在合成消息之后
    assert_eq!(arr[5]["role"], "assistant");
    assert_eq!(arr[5]["content"], "看到了");
}

/// 流末仍挂未提升图像（历史以工具结果收尾）→ 尾部补插合成 user。
#[test]
fn e2_trailing_tool_images_flushed_at_end() {
    let messages = vec![Message {
        role: "tool".to_string(),
        content: MessageContent::Parts(vec![e2_img("WEdE")]),
        tool_calls: vec![],
        tool_call_id: Some("call_9".to_string()),
        timestamp: None,
        reasoning_content: None,
        extra: Default::default(),
    }];
    let v = messages_to_openai_json(&messages);
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[1]["role"], "user");
    assert!(
        arr[1]["content"][0]["image_url"]["url"]
            .as_str()
            .unwrap()
            .ends_with("base64,WEdE")
    );
}

/// user 轮 Parts（正常多模态消息）不受提升逻辑影响：content 数组原位保留。
#[test]
fn e2_user_parts_stay_inplace() {
    let messages = vec![Message {
        role: "user".to_string(),
        content: MessageContent::Parts(vec![
            ContentPart::Text {
                text: "看".to_string(),
            },
            e2_img("VVNFUg=="),
        ]),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: Default::default(),
    }];
    let v = messages_to_openai_json(&messages);
    let arr = v.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    let c = arr[0]["content"].as_array().unwrap();
    assert_eq!(c[0]["type"], "text");
    assert!(
        c[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .contains("VVNFUg==")
    );
}
