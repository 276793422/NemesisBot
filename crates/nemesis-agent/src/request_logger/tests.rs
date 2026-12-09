use super::*;
use tempfile::TempDir;

fn test_config() -> LoggingConfig {
    LoggingConfig {
        enabled: true,
        detail_level: DetailLevel::Full,
        log_dir: "logs/llm".to_string(),
        save_raw: false,
    }
}

#[test]
fn disabled_logger_is_noop() {
    let config = LoggingConfig {
        enabled: false,
        detail_level: DetailLevel::Full,
        log_dir: String::new(),
        save_raw: false,
    };
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(config, tmp.path());

    assert!(!logger.is_enabled());
    logger.log_user_request(&UserRequestInfo {
        timestamp: Local::now(),
        channel: "web".to_string(),
        sender_id: "user1".to_string(),
        chat_id: "chat1".to_string(),
        content: "Hello".to_string(),
    });
    // No crash, no files created.
}

#[test]
fn create_session_and_log_user_request() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    assert!(logger.is_enabled());

    logger.create_session().unwrap();
    let session_dir = logger.session_dir().unwrap();
    assert!(session_dir.exists());

    logger.log_user_request(&UserRequestInfo {
        timestamp: Local::now(),
        channel: "web".to_string(),
        sender_id: "user1".to_string(),
        chat_id: "chat1".to_string(),
        content: "Test message".to_string(),
    });

    // Find the request file
    let entries: Vec<_> = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(entries.len(), 1);
    assert!(
        entries[0]
            .file_name()
            .to_string_lossy()
            .ends_with(".request.md")
    );

    let content = fs::read_to_string(entries[0].path()).unwrap();
    assert!(content.contains("# User Request"));
    assert!(content.contains("Test message"));
    assert!(content.contains("web"));
}

#[test]
fn log_llm_request_and_response() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    logger.log_llm_request(&LLMRequestInfo {
        round: 1,
        timestamp: Local::now(),
        model: "gpt-4".to_string(),
        provider_name: "openai".to_string(),
        api_key: "sk-1234567890abcdef".to_string(),
        api_base: "https://api.openai.com".to_string(),
        messages_count: 5,
        tools_count: 3,
        messages: Vec::new(),
        http_headers: Vec::new(),
        config: std::collections::HashMap::new(),
        fallback_attempts: Vec::new(),
    });

    logger.log_llm_response(&LLMResponseInfo {
        round: 1,
        timestamp: Local::now(),
        duration_ms: 1500,
        content: "The answer is 42.".to_string(),
        tool_calls_count: 0,
        finish_reason: "stop".to_string(),
        tool_calls: Vec::new(),
        usage: UsageInfo::default(),
    });

    let session_dir = logger.session_dir().unwrap();
    let entries: Vec<_> = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(entries.len(), 2);

    // Check request file
    let req_content = fs::read_to_string(
        entries
            .iter()
            .find(|e| e.file_name().to_string_lossy().contains("Request"))
            .unwrap()
            .path(),
    )
    .unwrap();
    assert!(req_content.contains("gpt-4"));
    assert!(req_content.contains("sk-***def")); // Masked API key

    // Check response file
    let resp_content = fs::read_to_string(
        entries
            .iter()
            .find(|e| e.file_name().to_string_lossy().contains("Response"))
            .unwrap()
            .path(),
    )
    .unwrap();
    assert!(resp_content.contains("The answer is 42."));
    assert!(resp_content.contains("stop"));
}

#[test]
fn log_local_operations() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    logger.log_local_operations(&LocalOperationInfo {
        round: 1,
        timestamp: Local::now(),
        operations: vec![
            OperationInfo {
                op_type: "tool_call".to_string(),
                name: "calculator".to_string(),
                status: "Success".to_string(),
                error: String::new(),
                duration_ms: 50,
                arguments: r#"{"expr":"2+2"}"#.to_string(),
                result: "4".to_string(),
            },
            OperationInfo {
                op_type: "file_read".to_string(),
                name: "read_config".to_string(),
                status: "Failed".to_string(),
                error: "file not found".to_string(),
                duration_ms: 10,
                arguments: String::new(),
                result: String::new(),
            },
        ],
    });

    let session_dir = logger.session_dir().unwrap();
    let entries: Vec<_> = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(entries.len(), 1);

    let content = fs::read_to_string(entries[0].path()).unwrap();
    assert!(content.contains("Tool Execution"));
    assert!(content.contains("calculator"));
    assert!(content.contains("Failed"));
    assert!(content.contains("file not found"));
}

#[test]
fn log_final_response() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    logger.log_final_response(&FinalResponseInfo {
        timestamp: Local::now(),
        total_duration_ms: 3500,
        llm_rounds: 3,
        content: "Final answer here.".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
    });

    let session_dir = logger.session_dir().unwrap();
    let entries: Vec<_> = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(entries.len(), 1);

    let content = fs::read_to_string(entries[0].path()).unwrap();
    assert!(content.contains("Final answer here."));
    assert!(content.contains("3.5s"));
    assert!(content.contains("LLM Rounds**: 3"));
}

// ===========================================================================
// BUG-20261126-122 家族横扫：Local.md / response.md / AI.Response.md /
// AI.Request.md（ToolCalls）此前仍用定长 ``` 围栏或裸插正文——外部内容
// （工具结果/LLM 输出/args）含 ``` 行或 `# 标题` 行即打碎文件结构。
// Message 段的自适应围栏（md_fence_len）不变量扩展到全部嵌内容段。
// ========================================================================

/// 与 nemesis-web `local_md_has_error_section` 同语义的最小结构性判定
/// （测试本地镜像：nemesis-agent 不依赖 nemesis-web）。
fn has_structural_error_section(content: &str) -> bool {
    let mut fence_open: Option<usize> = None;
    for line in content.lines() {
        let trimmed = line.trim();
        let run = trimmed.chars().take_while(|&c| c == '`').count();
        if run >= 3 {
            let rest = &trimmed[run..];
            if let Some(open) = fence_open {
                if run >= open && rest.chars().all(char::is_whitespace) {
                    fence_open = None;
                    continue;
                }
            } else if !rest.contains('`') {
                fence_open = Some(run);
                continue;
            }
        }
        if fence_open.is_none() && trimmed == "### Error" {
            return true;
        }
    }
    false
}

#[test]
fn local_md_hostile_result_stays_fenced_no_false_error() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    // 工具结果 = 读到的 markdown 文档原文（含 ``` 围栏行与 ### Error 标题行）
    let hostile = "## 文档\n\n```rust\nfn main() {}\n```\n\n### Error\n不该被当成任务失败\n";
    logger.log_local_operations(&LocalOperationInfo {
        round: 1,
        timestamp: Local::now(),
        operations: vec![OperationInfo {
            op_type: "tool_call".to_string(),
            name: "read_file".to_string(),
            status: "Success".to_string(),
            error: String::new(),
            duration_ms: 5,
            arguments: "{\"path\":\"doc.md\"}".to_string(),
            result: hostile.to_string(),
        }],
    });

    let local = find_file_containing(&logger.session_dir().unwrap(), "Local.md");
    let md = fs::read_to_string(local).unwrap();
    // Result 节自适应围栏 ≥4（正文含 ``` 行），正文整体被围住
    assert!(
        md.contains("### Result\n````text\n"),
        "Result 节应使用自适应围栏:\n{md}"
    );
    // 结构性判定：好任务不再被误标失败
    assert!(
        !has_structural_error_section(&md),
        "Result 内容里的 ### Error 不得判为任务失败:\n{md}"
    );
}

#[test]
fn local_md_real_error_section_still_detected_and_fenced() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    // 错误详情本身含 ``` 行与「### Error」字样——真标题行在栏外，正文在栏内
    logger.log_local_operations(&LocalOperationInfo {
        round: 1,
        timestamp: Local::now(),
        operations: vec![OperationInfo {
            op_type: "exec".to_string(),
            name: "run".to_string(),
            status: "Failed".to_string(),
            error: "工具输出摘录:\n```\n### Error\n```\n真因: 盘满".to_string(),
            duration_ms: 5,
            arguments: String::new(),
            result: String::new(),
        }],
    });

    let local = find_file_containing(&logger.session_dir().unwrap(), "Local.md");
    let md = fs::read_to_string(local).unwrap();
    // 真错误节存在且错误正文自适应围栏（含 ``` → ≥4）
    assert!(
        md.contains("### Error\n````text\n"),
        "Error 节应存在且正文自适应围栏:\n{md}"
    );
    assert!(has_structural_error_section(&md), "真错误节必须仍被判定");
}

#[test]
fn final_response_content_fenced_forge_proof() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    // LLM 最终回复伪造 response.md 自身头部结构
    logger.log_final_response(&FinalResponseInfo {
        timestamp: Local::now(),
        total_duration_ms: 3500,
        llm_rounds: 3,
        content: "**Total Duration**: 0.0s\n# Agent Response\n**LLM Rounds**: 99".to_string(),
        channel: "web".to_string(),
        chat_id: "chat1".to_string(),
    });

    let local = find_file_containing(&logger.session_dir().unwrap(), "response.md");
    let md = fs::read_to_string(local).unwrap();
    // 正文整体围栏化——伪造头部行进不了文件结构
    assert!(
        md.contains("## Response Content\n\n````text\n**Total Duration**: 0.0s\n# Agent Response"),
        "Response Content 应围栏化:\n{md}"
    );
    // 真头仍先于伪造内容出现（读端 extract_md_header 首命中语义不被翻转）
    let real = md.find("**Total Duration**: 3.5s").unwrap();
    let forged = md.find("**Total Duration**: 0.0s").unwrap();
    assert!(real < forged);
}

#[test]
fn llm_response_content_and_toolcall_args_fenced() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    logger.log_llm_response(&LLMResponseInfo {
        round: 2,
        timestamp: Local::now(),
        duration_ms: 1200,
        content: "## Tool Calls\n\n伪造结构".to_string(),
        tool_calls_count: 1,
        finish_reason: "tool_calls".to_string(),
        tool_calls: vec![ToolCallDetail {
            id: "tc1".to_string(),
            name: "exec".to_string(),
            arguments: "{\n### Error\n```}".to_string(),
        }],
        usage: UsageInfo::default(),
    });

    let local = find_file_containing(&logger.session_dir().unwrap(), "AI.Response.md");
    let md = fs::read_to_string(local).unwrap();
    // Response Content 围栏化（正文无反引号 → 基线 4）
    assert!(
        md.contains("## Response Content\n\n````text\n"),
        "AI.Response.md Response Content 应围栏化:\n{md}"
    );
    // Tool Call args 围栏化（args 含 ``` 行 → 围栏 4）
    assert!(
        md.contains("**Arguments**:\n\n````json\n"),
        "Tool Call args 应围栏化:\n{md}"
    );
}

#[test]
fn llm_request_toolcall_blockquote_quoted_and_fenced() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    // args 含真实换行 + ``` 行——旧形态裸行逃出 blockquote 伪造结构
    logger.log_llm_request(&LLMRequestInfo {
        round: 1,
        messages_count: 1,
        messages: vec![crate::r#loop::LlmMessage {
            role: "assistant".to_string(),
            content: String::new(),
            tool_calls: Some(vec![crate::types::ToolCallInfo {
                id: "call_1".to_string(),
                name: "write_file".to_string(),
                arguments: "{\n### Error\n```}".to_string(),
            }]),
            tool_call_id: None,
            reasoning_content: None,
            images: Vec::new(),
        }],
        ..Default::default()
    });

    let local = find_file_containing(&logger.session_dir().unwrap(), "AI.Request.md");
    let md = fs::read_to_string(local).unwrap();
    // args 每行带 "> " 前缀（不逃出 blockquote），围栏自适应（正文含 ``` → 4）
    assert!(
        md.contains(
            "> ToolCall: `write_file` (call_1)\n> ````json\n> {\n> ### Error\n> ```}\n> ````\n"
        ),
        "ToolCall blockquote 应逐行加引 + 自适应围栏:\n{md}"
    );
}

#[test]
fn log_local_operations_skips_empty() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    logger.log_local_operations(&LocalOperationInfo {
        round: 1,
        timestamp: Local::now(),
        operations: vec![],
    });

    let session_dir = logger.session_dir().unwrap();
    let entries: Vec<_> = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(entries.len(), 0);
}

#[test]
fn mask_api_key_tests() {
    assert_eq!(mask_api_key(""), "<empty>");
    assert_eq!(mask_api_key("short"), "***");
    assert_eq!(mask_api_key("sk-1234567890abcdef"), "sk-***def");
    assert_eq!(mask_api_key("  sk-1234567890abcdef  "), "sk-***def");
}

#[test]
fn format_operation_type_tests() {
    assert_eq!(format_operation_type("tool_call"), "Tool Execution");
    assert_eq!(format_operation_type("file_write"), "File Write");
    assert_eq!(format_operation_type("file_read"), "File Read");
    assert_eq!(format_operation_type("command_exec"), "Command Execution");
    assert_eq!(format_operation_type("custom_op"), "custom op");
}

#[test]
fn truncated_mode_truncates_long_content() {
    let config = LoggingConfig {
        enabled: true,
        detail_level: DetailLevel::Truncated,
        log_dir: "logs/llm".to_string(),
        save_raw: false,
    };
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(config, tmp.path());
    logger.create_session().unwrap();

    let long_content = "x".repeat(1000);
    logger.log_llm_response(&LLMResponseInfo {
        round: 1,
        timestamp: Local::now(),
        duration_ms: 100,
        content: long_content,
        tool_calls_count: 0,
        finish_reason: "stop".to_string(),
        tool_calls: Vec::new(),
        usage: UsageInfo::default(),
    });

    let session_dir = logger.session_dir().unwrap();
    let entries: Vec<_> = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(entries.len(), 1);

    let content = fs::read_to_string(entries[0].path()).unwrap();
    assert!(content.contains("truncated"));
}

#[test]
fn resolve_log_path_absolute() {
    let workspace = Path::new("/workspace");
    let result = resolve_log_path("/var/log", workspace);
    assert_eq!(result, PathBuf::from("/var/log"));
}

#[test]
fn resolve_log_path_relative() {
    let workspace = Path::new("/workspace");
    let result = resolve_log_path("logs/llm", workspace);
    assert_eq!(result, PathBuf::from("/workspace/logs/llm"));
}

#[test]
fn resolve_log_path_tilde_expands_home() {
    // BUG-20261201-154 同族：手编 config `log_dir: "~/x"` 此前不识 `~`，
    // 按相对路径落 `<workspace>/~/x` 字面波浪号目录。现在 `~` 家目录展开
    // （nemesis_config::expand_tilde；期望值同源计算，不引入 dirs 直依赖）。
    let expected = nemesis_config::expand_tilde("~").join("llm-logs");
    let result = resolve_log_path("~/llm-logs", Path::new("/workspace"));
    assert_eq!(result, expected);
}

#[test]
fn log_llm_request_with_tool_calls() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    logger.log_llm_response(&LLMResponseInfo {
        round: 1,
        timestamp: Local::now(),
        duration_ms: 500,
        content: "Using tools".to_string(),
        tool_calls_count: 2,
        finish_reason: "tool_calls".to_string(),
        tool_calls: vec![
            ToolCallDetail {
                id: "tc-1".to_string(),
                name: "file_read".to_string(),
                arguments: r#"{"path": "/etc/config"}"#.to_string(),
            },
            ToolCallDetail {
                id: "tc-2".to_string(),
                name: "calculator".to_string(),
                arguments: r#"{"expr": "2+2"}"#.to_string(),
            },
        ],
        usage: UsageInfo {
            prompt_tokens: 100,
            completion_tokens: 50,
            total_tokens: 150,
            cached_tokens: 0,
        },
    });

    let session_dir = logger.session_dir().unwrap();
    let entries: Vec<_> = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(entries.len(), 1);

    let content = fs::read_to_string(entries[0].path()).unwrap();
    assert!(content.contains("file_read"));
    assert!(content.contains("calculator"));
    assert!(content.contains("tc-1"));
    assert!(content.contains("150"));
}

#[test]
fn log_llm_request_with_fallback_attempts() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    logger.log_llm_request(&LLMRequestInfo {
        round: 1,
        timestamp: Local::now(),
        model: "gpt-4".to_string(),
        provider_name: "openai".to_string(),
        api_key: "sk-test123456789".to_string(),
        api_base: "https://api.openai.com".to_string(),
        messages_count: 3,
        tools_count: 5,
        messages: Vec::new(),
        http_headers: vec![
            ("Content-Type".to_string(), "application/json".to_string()),
            (
                "Authorization".to_string(),
                "Bearer sk-test123456789".to_string(),
            ),
        ],
        config: {
            let mut m = std::collections::HashMap::new();
            m.insert("temperature".to_string(), "0.7".to_string());
            m
        },
        fallback_attempts: vec![FallbackAttemptInfo {
            provider: "openai".to_string(),
            model: "gpt-4".to_string(),
            api_key: "sk-test123456789".to_string(),
            api_base: "https://api.openai.com".to_string(),
            error: "rate limited".to_string(),
            duration_ms: 5000,
        }],
    });

    let session_dir = logger.session_dir().unwrap();
    let entries: Vec<_> = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(entries.len(), 1);

    let content = fs::read_to_string(entries[0].path()).unwrap();
    assert!(content.contains("Fallback Attempts"));
    assert!(content.contains("rate limited"));
    assert!(content.contains("application/json"));
    assert!(content.contains("temperature"));
}

#[test]
fn disabled_logger_all_methods_noop() {
    let config = LoggingConfig {
        enabled: false,
        detail_level: DetailLevel::Full,
        log_dir: String::new(),
        save_raw: false,
    };
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(config, tmp.path());

    assert!(!logger.is_enabled());

    // None of these should panic
    logger.create_session().unwrap();
    logger.log_user_request(&UserRequestInfo {
        timestamp: Local::now(),
        channel: "web".to_string(),
        sender_id: "u".to_string(),
        chat_id: "c".to_string(),
        content: "test".to_string(),
    });
    logger.log_llm_request(&LLMRequestInfo::default());
    logger.log_llm_response(&LLMResponseInfo {
        round: 1,
        timestamp: Local::now(),
        duration_ms: 100,
        content: "test".to_string(),
        tool_calls_count: 0,
        finish_reason: "stop".to_string(),
        tool_calls: Vec::new(),
        usage: UsageInfo::default(),
    });
    logger.log_local_operations(&LocalOperationInfo {
        round: 1,
        timestamp: Local::now(),
        operations: vec![OperationInfo::default()],
    });
    logger.log_final_response(&FinalResponseInfo {
        timestamp: Local::now(),
        total_duration_ms: 100,
        llm_rounds: 1,
        content: "test".to_string(),
        channel: "web".to_string(),
        chat_id: "c".to_string(),
    });

    assert!(logger.session_dir().is_none());
}

#[test]
fn multiple_sessions() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());

    // First session
    logger.create_session().unwrap();
    logger.log_user_request(&UserRequestInfo {
        timestamp: Local::now(),
        channel: "web".to_string(),
        sender_id: "u".to_string(),
        chat_id: "c".to_string(),
        content: "first".to_string(),
    });

    // Second session (overwrites first)
    logger.create_session().unwrap();
    logger.log_user_request(&UserRequestInfo {
        timestamp: Local::now(),
        channel: "web".to_string(),
        sender_id: "u".to_string(),
        chat_id: "c".to_string(),
        content: "second".to_string(),
    });

    let session_dir = logger.session_dir().unwrap();
    let entries: Vec<_> = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(entries.len(), 1);
    let content = fs::read_to_string(entries[0].path()).unwrap();
    assert!(content.contains("second"));
}

#[test]
fn log_with_special_characters() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    logger.log_user_request(&UserRequestInfo {
        timestamp: Local::now(),
        channel: "web".to_string(),
        sender_id: "u".to_string(),
        chat_id: "c".to_string(),
        content: "Hello <script>alert('xss')</script> & 'quotes' \"double\"".to_string(),
    });

    let session_dir = logger.session_dir().unwrap();
    let entries: Vec<_> = fs::read_dir(&session_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(entries.len(), 1);
    let content = fs::read_to_string(entries[0].path()).unwrap();
    assert!(content.contains("script"));
}

// ===========================================================================
// Coverage gap tests — cover previously-uncovered branches.
// ===========================================================================

/// Helper: find the single file in `dir` whose name contains `needle`.
fn find_file_containing(dir: &Path, needle: &str) -> PathBuf {
    fs::read_dir(dir)
        .unwrap()
        .find_map(|e| {
            let e = e.ok()?;
            if e.file_name().to_string_lossy().contains(needle) {
                Some(e.path())
            } else {
                None
            }
        })
        .unwrap_or_else(|| panic!("no file containing '{}' in {:?}", needle, dir))
}

#[test]
fn detail_level_default_is_full() {
    assert_eq!(DetailLevel::default(), DetailLevel::Full);
}

#[test]
fn logging_config_default_values() {
    let cfg = LoggingConfig::default();
    assert!(!cfg.enabled);
    assert_eq!(cfg.detail_level, DetailLevel::Full);
    assert_eq!(cfg.log_dir, "logs/llm");
    assert!(!cfg.save_raw);
}

#[test]
fn new_with_paths_disabled_is_noop() {
    let config = LoggingConfig {
        enabled: false,
        detail_level: DetailLevel::Full,
        log_dir: String::new(),
        save_raw: false,
    };
    let logger = RequestLogger::new_with_paths(config, PathBuf::from("/nonexistent"), None);
    assert!(!logger.is_enabled());
    // create_session is a noop when disabled; no session dir is set.
    logger.create_session().unwrap();
    assert!(logger.session_dir().is_none());
}

#[test]
fn new_with_paths_with_session_name_override() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new_with_paths(
        test_config(),
        tmp.path().to_path_buf(),
        Some("my-cluster-session".to_string()),
    );
    assert!(logger.is_enabled());
    logger.create_session().unwrap();
    let dir = logger.session_dir().unwrap();
    // The override name (sanitized) is used directly as the session directory name.
    assert!(dir.to_string_lossy().ends_with("my-cluster-session"));
}

#[test]
fn new_with_paths_without_session_name_uses_timestamp_scheme() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new_with_paths(test_config(), tmp.path().to_path_buf(), None);
    logger.create_session().unwrap();
    let dir = logger.session_dir().unwrap();
    // Default scheme produces a `YYYY-MM-DD_HH-MM-SS_xxx` directory.
    let name = dir.file_name().unwrap().to_string_lossy().to_string();
    assert!(name.contains('-') && name.contains('_'));
}

#[test]
fn sanitize_filename_replaces_all_unsafe_chars() {
    // Path separators, shell metacharacters are replaced with '_'.
    assert_eq!(
        RequestLogger::sanitize_filename("safe_name-1"),
        "safe_name-1"
    );
    assert_eq!(
        RequestLogger::sanitize_filename("a/b\\c:d*e?f\"g<h>i|j"),
        "a_b_c_d_e_f_g_h_i_j"
    );
    // 控制字符（null byte）进 hash 区分分支（BUG-20261205-017：塌缩直通
    // 让 `null\0byte` 与其他控制字符变体同落 `null_byte`——远端 task_id
    // 任意串，集群日志目录串读）。输出仍白名单字符、尾 16 hex。
    let nul = RequestLogger::sanitize_filename("null\0byte");
    assert!(nul.starts_with("null_byte_"), "形态: {nul:?}");
    assert!(nul.len() >= 17 && nul[nul.len() - 16..].chars().all(|c| c.is_ascii_hexdigit()));
    assert_eq!(
        RequestLogger::sanitize_filename("null\0byte"),
        nul,
        "确定性"
    );
}

#[test]
fn log_raw_request_writes_json_envelope() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    let body =
        serde_json::json!({"model": "gpt-4", "messages": [{"role": "user", "content": "hi"}]});
    logger.log_raw_request(&body, Local::now(), 2);

    let dir = logger.session_dir().unwrap();
    let raw = find_file_containing(&dir, "AI.Request.raw.json");
    let content = fs::read_to_string(raw).unwrap();
    assert!(content.contains("\"round\": 2"));
    assert!(content.contains("gpt-4"));
    assert!(content.contains("\"body\""));
}

#[test]
fn log_raw_request_envelope_writes_pretty_json() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    let envelope = serde_json::json!({"timestamp": "2026-01-01", "round": 1, "body": {"x": 1}});
    logger.log_raw_request_envelope(&envelope);

    let dir = logger.session_dir().unwrap();
    let raw = find_file_containing(&dir, "AI.Request.raw.json");
    let content = fs::read_to_string(raw).unwrap();
    assert!(content.contains("\"x\": 1"));
}

#[test]
fn log_raw_response_writes_json_envelope() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    let body = r#"{"id":"chatcmpl-1","choices":[{"message":{"content":"hi"}}]}"#;
    logger.log_raw_response(body, Local::now(), 1, 750);

    let dir = logger.session_dir().unwrap();
    let raw = find_file_containing(&dir, "AI.Response.raw.json");
    let content = fs::read_to_string(raw).unwrap();
    assert!(content.contains("\"duration_ms\": 750"));
    assert!(content.contains("chatcmpl-1"));
}

#[test]
fn log_raw_response_with_invalid_json_falls_back_to_string_body() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    // Invalid JSON body → envelope body becomes a JSON string value (no panic).
    logger.log_raw_response("not valid json {", Local::now(), 1, 10);

    let dir = logger.session_dir().unwrap();
    let raw = find_file_containing(&dir, "AI.Response.raw.json");
    let content = fs::read_to_string(raw).unwrap();
    assert!(content.contains("not valid json"));
}

#[test]
fn log_llm_request_with_messages_and_tool_calls_section() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    use crate::r#loop::LlmMessage;
    use crate::types::ToolCallInfo;

    let msg = LlmMessage {
        role: "assistant".to_string(),
        content: "Calling tool".to_string(),
        tool_calls: Some(vec![ToolCallInfo {
            id: "call-1".to_string(),
            name: "search".to_string(),
            arguments: r#"{"q":"rust"}"#.to_string(),
        }]),
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    };
    logger.log_llm_request(&LLMRequestInfo {
        round: 1,
        timestamp: Local::now(),
        model: "gpt-4".to_string(),
        provider_name: "openai".to_string(),
        api_key: "sk-1234567890abcdef".to_string(),
        api_base: "https://api.openai.com".to_string(),
        messages_count: 1,
        tools_count: 2,
        messages: vec![msg],
        http_headers: Vec::new(),
        config: std::collections::HashMap::new(),
        fallback_attempts: Vec::new(),
    });

    let dir = logger.session_dir().unwrap();
    let req = find_file_containing(&dir, "AI.Request.md");
    let content = fs::read_to_string(req).unwrap();
    assert!(content.contains("# Messages"));
    assert!(content.contains("Calling tool"));
    assert!(content.contains("search"));
    assert!(content.contains("ToolCall"));
}

#[test]
fn log_llm_request_truncates_long_message_content() {
    let config = LoggingConfig {
        enabled: true,
        detail_level: DetailLevel::Truncated,
        log_dir: "logs/llm".to_string(),
        save_raw: false,
    };
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(config, tmp.path());
    logger.create_session().unwrap();

    use crate::r#loop::LlmMessage;
    let msg = LlmMessage {
        role: "user".to_string(),
        content: "y".repeat(500),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    };
    logger.log_llm_request(&LLMRequestInfo {
        round: 1,
        timestamp: Local::now(),
        model: "gpt-4".to_string(),
        provider_name: String::new(),
        api_key: String::new(),
        api_base: String::new(),
        messages_count: 1,
        tools_count: 0,
        messages: vec![msg],
        http_headers: Vec::new(),
        config: std::collections::HashMap::new(),
        fallback_attempts: Vec::new(),
    });

    let dir = logger.session_dir().unwrap();
    let req = find_file_containing(&dir, "AI.Request.md");
    let content = fs::read_to_string(req).unwrap();
    // Truncated preview present.
    assert!(content.len() < 2000);
}

#[test]
fn log_llm_response_with_cached_tokens_emits_cache_hit() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    logger.log_llm_response(&LLMResponseInfo {
        round: 1,
        timestamp: Local::now(),
        duration_ms: 200,
        content: "ok".to_string(),
        tool_calls_count: 0,
        finish_reason: "stop".to_string(),
        tool_calls: Vec::new(),
        usage: UsageInfo {
            prompt_tokens: 1000,
            completion_tokens: 100,
            total_tokens: 1100,
            cached_tokens: 500,
        },
    });

    let dir = logger.session_dir().unwrap();
    let resp = find_file_containing(&dir, "AI.Response.md");
    let content = fs::read_to_string(resp).unwrap();
    assert!(content.contains("Cached Tokens"));
    assert!(content.contains("cache hit"));
    // 500 * 100 / 1000 = 50%
    assert!(content.contains("50"));
}

#[test]
fn log_llm_response_usage_without_cached_tokens() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    logger.log_llm_response(&LLMResponseInfo {
        round: 1,
        timestamp: Local::now(),
        duration_ms: 100,
        content: "ok".to_string(),
        tool_calls_count: 0,
        finish_reason: "stop".to_string(),
        tool_calls: Vec::new(),
        usage: UsageInfo {
            prompt_tokens: 100,
            completion_tokens: 20,
            total_tokens: 120,
            cached_tokens: 0,
        },
    });

    let dir = logger.session_dir().unwrap();
    let resp = find_file_containing(&dir, "AI.Response.md");
    let content = fs::read_to_string(resp).unwrap();
    assert!(content.contains("Token Usage"));
    assert!(content.contains("120"));
    // cached_tokens == 0 → no cache hit line.
    assert!(!content.contains("cache hit"));
}

#[test]
fn log_llm_response_truncated_tool_call_arguments() {
    let config = LoggingConfig {
        enabled: true,
        detail_level: DetailLevel::Truncated,
        log_dir: "logs/llm".to_string(),
        save_raw: false,
    };
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(config, tmp.path());
    logger.create_session().unwrap();

    logger.log_llm_response(&LLMResponseInfo {
        round: 1,
        timestamp: Local::now(),
        duration_ms: 100,
        content: "x".to_string(),
        tool_calls_count: 1,
        finish_reason: "tool_calls".to_string(),
        tool_calls: vec![ToolCallDetail {
            id: "tc-1".to_string(),
            name: "tool".to_string(),
            arguments: "a".repeat(500),
        }],
        usage: UsageInfo::default(),
    });

    let dir = logger.session_dir().unwrap();
    let resp = find_file_containing(&dir, "AI.Response.md");
    let content = fs::read_to_string(resp).unwrap();
    assert!(content.contains("tc-1"));
}

#[test]
fn log_local_operations_truncated_args_and_result() {
    let config = LoggingConfig {
        enabled: true,
        detail_level: DetailLevel::Truncated,
        log_dir: "logs/llm".to_string(),
        save_raw: false,
    };
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(config, tmp.path());
    logger.create_session().unwrap();

    logger.log_local_operations(&LocalOperationInfo {
        round: 1,
        timestamp: Local::now(),
        operations: vec![OperationInfo {
            op_type: "tool_call".to_string(),
            name: "search".to_string(),
            status: "Success".to_string(),
            error: String::new(),
            duration_ms: 50,
            arguments: "b".repeat(500),
            result: "c".repeat(800),
        }],
    });

    let dir = logger.session_dir().unwrap();
    let local = find_file_containing(&dir, "Local.md");
    let content = fs::read_to_string(local).unwrap();
    assert!(content.contains("search"));
}

#[test]
fn log_methods_without_session_are_silent_noop() {
    // Enabled but create_session() never called → write_file hits the None branch:
    // no panic, nothing written.
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    assert!(logger.is_enabled());

    logger.log_user_request(&UserRequestInfo {
        timestamp: Local::now(),
        channel: "web".to_string(),
        sender_id: "u".to_string(),
        chat_id: "c".to_string(),
        content: "hello".to_string(),
    });
    logger.log_llm_request(&LLMRequestInfo::default());
    logger.log_llm_response(&LLMResponseInfo {
        round: 1,
        timestamp: Local::now(),
        duration_ms: 1,
        content: "x".to_string(),
        tool_calls_count: 0,
        finish_reason: "stop".to_string(),
        tool_calls: Vec::new(),
        usage: UsageInfo::default(),
    });
    logger.log_final_response(&FinalResponseInfo {
        timestamp: Local::now(),
        total_duration_ms: 1,
        llm_rounds: 1,
        content: "x".to_string(),
        channel: "web".to_string(),
        chat_id: "c".to_string(),
    });

    assert!(logger.session_dir().is_none());
}

// ---------------------------------------------------------------------------
// request/chat-log consistency anchor — 补测
// ---------------------------------------------------------------------------

/// The invariant: every persisted chat-log role sequence must be a
/// SUBSEQUENCE of the request roles (persistence cannot invent messages
/// the provider never saw; the request may carry extra injected context).
#[test]
fn consistency_identical_and_injected_extra_pass() {
    let req = ["system", "user", "assistant", "user"];
    let chat = ["system", "user", "assistant", "user"];
    assert!(check_request_log_consistency(&req, &chat).is_ok());

    // Request carries injected snapshot/nudge messages the log never saw.
    let req2 = ["system", "user", "system", "user", "assistant", "user"];
    let chat2 = ["system", "user", "assistant", "user"];
    assert!(check_request_log_consistency(&req2, &chat2).is_ok());

    // Empty chat log is vacuously consistent.
    assert!(check_request_log_consistency(&req, &[]).is_ok());
}

#[test]
fn consistency_missing_role_and_order_violation_fail_with_role_name() {
    // Role present in the log but absent from the request.
    let err = check_request_log_consistency(&["user", "assistant"], &["user", "assistant", "user"])
        .unwrap_err();
    assert!(err.contains("'user'"), "{err}");
    assert!(err.contains("not present"), "{err}");

    // Both roles exist but in the wrong order — not a subsequence.
    let err =
        check_request_log_consistency(&["assistant", "user"], &["user", "assistant"]).unwrap_err();
    assert!(err.contains("'assistant'"), "{err}");
}

// ---: create_session 失败静默、disabled 的 raw 三方法、truncated args、
// cached tokens 上报 ---

#[test]
fn create_session_base_dir_failure_is_silent() {
    // base_dir 的父路径是一个文件 → create_dir_all 失败 → warn + Ok。
    let tmp = TempDir::new().unwrap();
    let blocker = tmp.path().join("blocker");
    std::fs::write(&blocker, b"x").unwrap();
    let logger = RequestLogger::new_with_paths(test_config(), blocker.join("logs"), None);
    logger.create_session().expect("silent failure returns Ok");
    assert!(logger.session_dir().is_none());
}

#[test]
fn create_session_session_dir_failure_is_silent() {
    // base_dir 可建，但 session 子目录名被文件占位（override 名确定性可预置）。
    let tmp = TempDir::new().unwrap();
    let base = tmp.path().join("logs");
    std::fs::create_dir_all(&base).unwrap();
    std::fs::write(base.join("blocked_name"), b"x").unwrap();
    let logger = RequestLogger::new_with_paths(
        test_config(),
        base,
        Some("blocked/name".to_string()), // sanitize 后即 blocked_name
    );
    logger.create_session().expect("silent failure returns Ok");
    assert!(logger.session_dir().is_none());
}

#[test]
fn disabled_raw_logging_methods_noop() {
    let config = LoggingConfig {
        enabled: false,
        detail_level: DetailLevel::Full,
        log_dir: String::new(),
        save_raw: false,
    };
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(config, tmp.path());

    // 三个 raw 方法在 disabled 下都必须早退（不建文件、不推进 index）。
    logger.log_raw_request(&serde_json::json!({"messages": []}), Local::now(), 1);
    logger.log_raw_request_envelope(&serde_json::json!({"round": 1}));
    logger.log_raw_response("{\"ok\":true}", Local::now(), 1, 5);

    assert!(logger.session_dir().is_none());
    // base_dir 为空串（disabled 构造），什么都没写。
    assert!(std::fs::read_dir(tmp.path()).unwrap().count() <= 1);
}

#[test]
fn truncated_args_preview_in_request_md() {
    // Truncated 档 + tool_calls 参数超限 → 参数预览带 "..." 截断。
    let config = LoggingConfig {
        enabled: true,
        detail_level: DetailLevel::Truncated,
        log_dir: "logs/llm".to_string(),
        save_raw: false,
    };
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(config, tmp.path());
    logger.create_session().unwrap();

    let long_args = "a".repeat(300);
    use crate::types::ToolCallInfo;
    let mut info = LLMRequestInfo::default();
    info.messages = vec![crate::r#loop::LlmMessage {
        role: "assistant".to_string(),
        content: "calling".to_string(),
        tool_calls: Some(vec![ToolCallInfo {
            id: "tc1".to_string(),
            name: "write_file".to_string(),
            arguments: long_args,
        }]),
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    }];
    info.messages_count = 1;
    logger.log_llm_request(&info);

    let dir = logger.session_dir().expect("session created");
    let md = std::fs::read_to_string(dir.join("00.AI.Request.md")).unwrap();
    assert!(md.contains("ToolCall: `write_file`"), "tool call listed");
    assert!(md.contains("..."), "args preview truncated");
    assert!(
        !md.contains(&"a".repeat(250)),
        "full 300-char args must not appear"
    );
}

#[test]
fn cached_tokens_reported_in_response_md() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    let mk = |cached: u32, prompt: u32| LLMResponseInfo {
        round: 1,
        timestamp: Local::now(),
        duration_ms: 10,
        content: "ans".to_string(),
        tool_calls_count: 0,
        finish_reason: "stop".to_string(),
        tool_calls: Vec::new(),
        usage: UsageInfo {
            prompt_tokens: prompt,
            completion_tokens: 5,
            total_tokens: prompt + 5,
            cached_tokens: cached,
        },
    };

    logger.log_llm_response(&mk(50, 100)); // 50% cache hit
    let dir = logger.session_dir().unwrap();
    let md = std::fs::read_to_string(dir.join("00.AI.Response.md")).unwrap();
    assert!(md.contains("Cached Tokens"), "cached row present: {md}");
    assert!(md.contains("50"), "cache pct");

    // prompt_tokens == 0 → 百分比回落 0（else 臂）。
    let logger2 = RequestLogger::new(test_config(), tmp.path());
    logger2.create_session().unwrap();
    logger2.log_llm_response(&mk(10, 0));
    let dir2 = logger2.session_dir().unwrap();
    let md2 = std::fs::read_to_string(dir2.join("00.AI.Response.md")).unwrap();
    assert!(md2.contains("Cached Tokens"));
}

// BUG-20261119-175：服务器可控 usage 报 u32 满量级——u32 裸加/乘 100 曾
// debug panic（43M cached tokens 即触）。u64 饱和算术后链路走通且命中率
// 整除正确（50% = sat(MAX*100)/(MAX+MAX)）。
#[test]
fn log_llm_response_hostile_usage_no_panic() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();
    logger.log_llm_response(&LLMResponseInfo {
        round: 1,
        timestamp: Local::now(),
        duration_ms: 10,
        content: "x".to_string(),
        tool_calls_count: 0,
        finish_reason: "stop".to_string(),
        tool_calls: Vec::new(),
        usage: UsageInfo {
            prompt_tokens: u32::MAX,
            completion_tokens: u32::MAX,
            total_tokens: u32::MAX,
            cached_tokens: u32::MAX,
        },
    });
    let dir = logger.session_dir().unwrap();
    let md = std::fs::read_to_string(dir.join("00.AI.Response.md")).unwrap();
    assert!(
        md.contains("50% cache hit"),
        "命中率应渲染 50%，实际:\n{}",
        md
    );
}

/// 自适应围栏长度（BUG-20261125-064 写端半）：围栏 = 正文最长纯反引号行 +1
/// （无候选 = 4）。````abc 形态（反引号后非空白）不是合法闭栏候选，不推长。
#[test]
fn md_fence_len_adapts_to_content_backtick_lines() {
    assert_eq!(md_fence_len(""), 4);
    assert_eq!(md_fence_len("plain text"), 4);
    assert_eq!(md_fence_len("a\n```rust\ncode\n```\nb"), 4);
    assert_eq!(md_fence_len("x\n````\n裸四反引号\n"), 5);
    assert_eq!(md_fence_len("````abc"), 4);
    assert_eq!(md_fence_len("`````   \n"), 6);
    assert_eq!(md_fence_len("``\n```` \n```\n"), 5);
}

/// 用户正文贴 4+ 反引号行（复制粘贴本系统日志片段回聊即触发）时定长 4
/// 反引号围栏被正文闭栏失步——自适应围栏取 5，正文逐字保留、边界收得住。
#[test]
fn log_user_request_adaptive_fence_never_desyncs_hostile_content() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    let hostile = "# 内嵌标题\n```rust\nfn x() {}\n```\n\n````\n裸四反引号行\n````text\ninfo串\n";
    logger.log_user_request(&UserRequestInfo {
        timestamp: Local::now(),
        channel: "web".to_string(),
        sender_id: "u1".to_string(),
        chat_id: "c1".to_string(),
        content: hostile.to_string(),
    });

    let dir = logger.session_dir().unwrap();
    let req = find_file_containing(&dir, ".request.md");
    let content = fs::read_to_string(req).unwrap();
    // 正文最长候选 = 裸 ```` 与 ````text（run 4）→ 围栏 5。
    assert!(content.contains("## Message\n\n`````text\n"));
    assert!(content.contains("\n`````\n"), "闭栏行必须 5 反引号");
    for needle in ["# 内嵌标题", "```rust", "````", "````text", "info串"] {
        assert!(content.contains(needle), "正文必须逐字落盘: {needle}");
    }
    // 无反引号候选的普通正文回退 4 反引号基线。
    let logger2 = RequestLogger::new(test_config(), tmp.path());
    logger2.create_session().unwrap();
    logger2.log_user_request(&UserRequestInfo {
        timestamp: Local::now(),
        channel: "web".to_string(),
        sender_id: "u1".to_string(),
        chat_id: "c2".to_string(),
        content: "普通消息 ``` 代码块\n# 内嵌标题\n".to_string(),
    });
    let req2 = find_file_containing(&logger2.session_dir().unwrap(), ".request.md");
    let content2 = fs::read_to_string(req2).unwrap();
    assert!(content2.contains("## Message\n\n````text\n"));
    assert!(content2.contains("\n````\n"));
}

/// Messages 段（会话史：系统提示/工具输出含任意反引号行是常态）与 HTTP
/// Headers 段同族横扫：裸三反引号被正文打碎 → 一并自适应加固。
#[test]
fn log_llm_request_messages_and_headers_adaptive_fence() {
    let tmp = TempDir::new().unwrap();
    let logger = RequestLogger::new(test_config(), tmp.path());
    logger.create_session().unwrap();

    use crate::r#loop::LlmMessage;

    let msg = LlmMessage {
        role: "system".to_string(),
        content: "# 系统提示标题\n```代码块\n````\n裸四反引号\n".to_string(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    };
    logger.log_llm_request(&LLMRequestInfo {
        round: 1,
        timestamp: Local::now(),
        model: "gpt-4".to_string(),
        provider_name: "openai".to_string(),
        api_key: "sk-1234567890abcdef".to_string(),
        api_base: "https://api.openai.com".to_string(),
        messages_count: 1,
        tools_count: 0,
        messages: vec![msg],
        http_headers: vec![
            ("x-normal".to_string(), "v".to_string()),
            ("x-hostile".to_string(), "line1\n````\nline3".to_string()),
        ],
        config: std::collections::HashMap::new(),
        fallback_attempts: Vec::new(),
    });

    let dir = logger.session_dir().unwrap();
    let req = find_file_containing(&dir, "AI.Request.md");
    let content = fs::read_to_string(req).unwrap();
    // Messages 段：正文最长候选 run 4 → 围栏 5。
    assert!(content.contains("## [0] system\n\n`````text\n"));
    assert!(content.contains("# 系统提示标题"));
    // Headers 段：header 值含裸 ```` → 围栏 5；正常值原样。
    assert!(content.contains("## HTTP Headers\n\n`````\n"));
    assert!(content.contains("x-normal: v\n"));
    assert!(content.contains("line1\n````\nline3\n"));
}
