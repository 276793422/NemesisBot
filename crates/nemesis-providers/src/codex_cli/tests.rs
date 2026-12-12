use super::*;

#[test]
fn test_build_prompt_single_user() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let messages = vec![Message {
        role: "user".to_string(),
        content: "Hello".into(),
        tool_calls: vec![],
        tool_call_id: None,
        timestamp: None,
        reasoning_content: None,
        extra: std::collections::HashMap::new(),
    }];
    let prompt = provider.build_prompt(&messages, &[]);
    assert_eq!(prompt, "Hello");
}

#[test]
fn test_build_prompt_with_system() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let messages = vec![
        Message {
            role: "system".to_string(),
            content: "Be helpful".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        },
        Message {
            role: "user".to_string(),
            content: "Hello".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        },
    ];
    let prompt = provider.build_prompt(&messages, &[]);
    assert!(prompt.contains("System Instructions"));
    assert!(prompt.contains("Be helpful"));
}

#[test]
fn test_build_tools_prompt() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "read_file".to_string(),
            description: "Read".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];
    let prompt = provider.build_tools_prompt(&tools);
    assert!(prompt.contains("Available Tools"));
    assert!(prompt.contains("read_file"));
}

#[test]
fn test_parse_jsonl_agent_message() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let output = r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"Hello!"}}
{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":2,"output_tokens":5}}"#;
    let resp = provider.parse_jsonl_events(output, "", &[]).unwrap();
    assert_eq!(resp.content, "Hello!");
    assert_eq!(resp.usage.unwrap().total_tokens, 17);
}

#[test]
fn test_parse_jsonl_error_only() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let output = r#"{"type":"error","message":"something went wrong"}"#;
    let result = provider.parse_jsonl_events(output, "", &[]);
    assert!(result.is_err());
}

#[test]
fn test_parse_jsonl_error_with_content() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let output = r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"Partial result"}}
{"type":"turn.failed","error":{"message":"api error"}}"#;
    let resp = provider.parse_jsonl_events(output, "", &[]).unwrap();
    assert_eq!(resp.content, "Partial result"); // content wins over error
}

#[test]
fn test_parse_jsonl_empty() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let resp = provider.parse_jsonl_events("", "", &[]).unwrap();
    assert_eq!(resp.content, "");
    assert!(resp.tool_calls.is_empty());
}

#[test]
fn test_parse_jsonl_malformed_lines_skipped() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let output = "not json\n{\"type\":\"item.completed\",\"item\":{\"id\":\"i1\",\"type\":\"agent_message\",\"text\":\"OK\"}}\nalso not json";
    let resp = provider.parse_jsonl_events(output, "", &[]).unwrap();
    assert_eq!(resp.content, "OK");
}

#[test]
fn test_config_default() {
    let config = CodexCliConfig::default();
    assert_eq!(config.command, "codex");
    assert_eq!(config.default_model, "codex-cli");
}

// -- Additional tests --

#[test]
fn test_codex_cli_config_serialization_roundtrip() {
    let config = CodexCliConfig {
        command: "custom-codex".into(),
        workspace: "/tmp/workspace".into(),
        default_model: "o3-mini".into(),
    };
    let json = serde_json::to_string(&config).unwrap();
    let back: CodexCliConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(back.command, "custom-codex");
    assert_eq!(back.workspace, "/tmp/workspace");
    assert_eq!(back.default_model, "o3-mini");
}

#[test]
fn test_codex_cli_config_deserialization_defaults() {
    let json = r#"{}"#;
    let config: CodexCliConfig = serde_json::from_str(json).unwrap();
    assert_eq!(config.command, "codex"); // default via serde
    assert!(config.workspace.is_empty());
    assert!(config.default_model.is_empty());
}

#[test]
fn test_build_prompt_with_tools_and_system() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let messages = vec![
        Message {
            role: "system".to_string(),
            content: "Be helpful".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        },
        Message {
            role: "user".to_string(),
            content: "Hello".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        },
    ];
    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "calc".to_string(),
            description: "Calculate".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];
    let prompt = provider.build_prompt(&messages, &tools);
    assert!(prompt.contains("System Instructions"));
    assert!(prompt.contains("Available Tools"));
    assert!(prompt.contains("calc"));
    assert!(prompt.contains("Hello"));
}

#[test]
fn test_build_prompt_with_assistant_message() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let messages = vec![
        Message {
            role: "user".to_string(),
            content: "Hi".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        },
        Message {
            role: "assistant".to_string(),
            content: "Hello!".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        },
    ];
    let prompt = provider.build_prompt(&messages, &[]);
    assert!(prompt.contains("Assistant: Hello!"));
    assert!(prompt.contains("Hi"));
}

#[test]
fn test_build_prompt_with_tool_result() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let messages = vec![
        Message {
            role: "user".to_string(),
            content: "Read file".into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        },
        Message {
            role: "tool".to_string(),
            content: "file content here".into(),
            tool_calls: vec![],
            tool_call_id: Some("call_123".into()),
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        },
    ];
    let prompt = provider.build_prompt(&messages, &[]);
    assert!(prompt.contains("[Tool Result for call_123]: file content here"));
}

#[test]
fn test_build_tools_prompt_non_function_type() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let tools = vec![ToolDefinition {
        tool_type: "non_function".to_string(),
        function: ToolFunctionDefinition {
            name: "ignored".to_string(),
            description: "Should be ignored".to_string(),
            parameters: serde_json::json!({"type": "object"}),
        },
    }];
    let prompt = provider.build_tools_prompt(&tools);
    // Non-function tools should be skipped
    assert!(prompt.contains("Available Tools"));
    assert!(!prompt.contains("ignored"));
}

#[test]
fn test_build_tools_prompt_no_params() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let tools = vec![ToolDefinition {
        tool_type: "function".to_string(),
        function: ToolFunctionDefinition {
            name: "simple".to_string(),
            description: "Simple tool".to_string(),
            parameters: serde_json::Value::Null,
        },
    }];
    let prompt = provider.build_tools_prompt(&tools);
    assert!(prompt.contains("simple"));
    assert!(prompt.contains("Simple tool"));
    // Should not contain Parameters section when params is null
    assert!(!prompt.contains("Parameters:\n"));
}

#[test]
fn test_parse_jsonl_turn_completed_no_usage() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let output = r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":"Hello!"}}
{"type":"turn.completed"}"#;
    let resp = provider.parse_jsonl_events(output, "", &[]).unwrap();
    assert_eq!(resp.content, "Hello!");
    assert!(resp.usage.is_none());
}

#[test]
fn test_parse_jsonl_turn_failed_no_error() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let output = r#"{"type":"turn.failed"}"#;
    // turn.failed without error field, no content - returns empty response (not error)
    let resp = provider.parse_jsonl_events(output, "", &[]).unwrap();
    assert_eq!(resp.content, "");
}

#[test]
fn test_parse_jsonl_non_agent_message_item() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let output = r#"{"type":"item.completed","item":{"id":"i1","type":"tool_call","text":"ignored"}}
{"type":"turn.completed","usage":{"input_tokens":5,"cached_input_tokens":0,"output_tokens":2}}"#;
    let resp = provider.parse_jsonl_events(output, "", &[]).unwrap();
    // Non agent_message items are skipped
    assert_eq!(resp.content, "");
}

#[test]
fn test_parse_jsonl_item_completed_empty_text() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let output = r#"{"type":"item.completed","item":{"id":"i1","type":"agent_message","text":""}}"#;
    let resp = provider.parse_jsonl_events(output, "", &[]).unwrap();
    // Empty text is skipped
    assert_eq!(resp.content, "");
}

#[test]
fn test_parse_jsonl_cached_tokens_in_usage() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let output = r#"{"type":"turn.completed","usage":{"input_tokens":10,"cached_input_tokens":5,"output_tokens":3}}"#;
    let resp = provider.parse_jsonl_events(output, "", &[]).unwrap();
    let usage = resp.usage.unwrap();
    // 账本不变量：CLI wire 的 input_tokens 本就是纯输入（加法语义），
    // 透传不折缓存；缓存读单列。
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 3);
    assert_eq!(usage.total_tokens, 18);
    assert_eq!(usage.cached_tokens, Some(5));
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.cache_read_tokens, Some(5));
}

#[test]
fn test_provider_name_and_default_model() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    assert_eq!(provider.name(), "codex-cli");
    assert_eq!(provider.default_model(), "codex-cli");
}

// ============================================================
// CLI 委派降级——图像 → 文字占位，不静默
// ============================================================

#[test]
fn test_build_prompt_image_degrades_to_note() {
    let config = CodexCliConfig::default();
    let provider = CodexCliProvider::new(config);
    let messages = vec![Message::parts(
        "user",
        vec![
            ContentPart::Text {
                text: "描述一下".to_string(),
            },
            ContentPart::Image {
                image: ImageSource::Url("https://example.com/a.png".to_string()),
                detail: None,
            },
        ],
    )];
    let prompt = provider.build_prompt(&messages, &[]);
    assert!(prompt.contains("描述一下"));
    assert!(prompt.contains("[用户附带 1 张图片（当前委派通道不支持视觉输入）]"));
}

// ============================================================
// BUG-20261114-061：chat() 输出裁决编排（decide_output）形态矩阵。
// 横向面：stdout-first 的解析 Err（turn.failed 已交真相源分类）被
// `let Ok(resp)` 吞掉——非零退出 + stderr 空时已分类错误丢成
// Unknown "exited with status"。红证 = 复刻旧编排跑本矩阵。
// ============================================================

/// 非零退出 + stderr 空 + stdout turn.failed 限流 → 已分类错误必须送达
/// RateLimit（可轮转），不得被 Err 吞没后落 Unknown exited。
#[test]
fn test_decide_nonzero_empty_stderr_turn_failed_classified() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let stdout =
        r#"{"type":"turn.failed","error":{"message":"API Error: 429 rate_limit exceeded"}}"#;
    let err = provider
        .decide_output(false, stdout, "", "exit code: 1", &[], "m")
        .unwrap_err();
    match err {
        FailoverError::RateLimit {
            provider: p, model, ..
        } => {
            assert_eq!(p, "codex-cli");
            assert_eq!(model, "m");
        }
        other => panic!("预期 RateLimit（stdout turn.failed 分类送达），得到 {other:?}"),
    }
}

/// 非零退出 + stderr 空 + stdout 有效内容 → 内容送达（既有语义不变）。
#[test]
fn test_decide_nonzero_empty_stderr_stdout_content_ok() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let stdout =
        r#"{"type":"item.completed","item":{"type":"agent_message","text":"Answer here"}}"#;
    let resp = provider
        .decide_output(false, stdout, "", "exit code: 1", &[], "m")
        .expect("stdout 有效内容必须送达");
    assert_eq!(resp.content.trim(), "Answer here");
}

/// 非零退出 + stderr 有内容 → stderr 分类语义不变（stderr 优先保留）。
#[test]
fn test_decide_nonzero_stderr_still_classified() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let err = provider
        .decide_output(
            false,
            "",
            "API Error: 429 rate_limit exceeded",
            "exit code: 1",
            &[],
            "m",
        )
        .unwrap_err();
    assert!(
        matches!(err, FailoverError::RateLimit { .. }),
        "得到 {err:?}"
    );
}

/// 非零退出 + 双空 → Unknown exited with status 兜底不变。
#[test]
fn test_decide_nonzero_both_empty_unknown() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let err = provider
        .decide_output(false, "", "", "exit code: 1", &[], "m")
        .unwrap_err();
    match err {
        FailoverError::Unknown { message, .. } => {
            assert!(message.contains("exited with status"), "得到 {message}");
        }
        other => panic!("预期 Unknown exited，得到 {other:?}"),
    }
}

/// 零退出 + stdout turn.failed 限流 → RateLimit（最终解析送达，语义不变）。
#[test]
fn test_decide_zero_turn_failed_classified() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let stdout =
        r#"{"type":"turn.failed","error":{"message":"API Error: 429 rate_limit exceeded"}}"#;
    let err = provider
        .decide_output(true, stdout, "", "exit code: 0", &[], "m")
        .unwrap_err();
    assert!(
        matches!(err, FailoverError::RateLimit { .. }),
        "得到 {err:?}"
    );
}

// BUG-20261119-175：CLI stdout JSONL 外部可控——i64::MAX 级 usage 上报
// 裸加曾 debug panic / release 回绕负 total 流入计价。
#[test]
fn test_parse_jsonl_hostile_usage_saturates_no_panic() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let output = r#"{"type":"turn.completed","usage":{"input_tokens":9223372036854775807,"cached_input_tokens":9223372036854775807,"output_tokens":9223372036854775807}}"#;
    let resp = provider.parse_jsonl_events(output, "", &[]).unwrap();
    let u = resp.usage.expect("usage 应解析成功");
    assert_eq!(u.total_tokens, i64::MAX, "饱和加钳在 i64::MAX");
    assert!(u.prompt_tokens > 0);
}

// BUG-20261212-072 回归锁：CLI stdout JSONL 外部可控，usage 分量负值钳 0
// （HTTP lane extract_usage 同款敌意防御横扫补齐）——此前只 total 有饱和加，
// prompt/completion/cached 分量负值直落账本。
#[test]
fn test_parse_jsonl_negative_usage_clamped() {
    let provider = CodexCliProvider::new(CodexCliConfig::default());
    let output = r#"{"type":"turn.completed","usage":{"input_tokens":-3,"cached_input_tokens":-9,"output_tokens":-5}}"#;
    let resp = provider.parse_jsonl_events(output, "", &[]).unwrap();
    let usage = resp.usage.expect("usage 段在场应进 usage");
    assert_eq!(usage.prompt_tokens, 0);
    assert_eq!(usage.completion_tokens, 0);
    assert_eq!(usage.cached_tokens, Some(0));
    assert_eq!(usage.cache_creation_tokens, None);
    assert_eq!(usage.cache_read_tokens, Some(0));
    assert_eq!(usage.total_tokens, 0);
}
