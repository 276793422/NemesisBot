//! Additional tests to boost code coverage in nemesis-agent loop_tools module
//!
//! This test file targets specific areas with low coverage:
//! - Error handling paths
//! - Edge cases in tool execution
//! - Message tool extraction scenarios（2026-12-07 接线批：callback 场景随
//!   死字段清理退役——投递三连在 loop 侧接线点，工具本体纯提取）
//! - File tool edge cases
//! - Async execution tool paths

use super::*;
use std::time::Duration;
use tempfile::TempDir;

#[tokio::test]
async fn test_message_tool_pure_extraction() {
    let tool = MessageTool::new();
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

    // JSON content 提取；工具本体零投递零置位（callback 机制已随
    // BUG-20261126-100 清理退役，投递由 loop 侧接线点完成）。结果带
    // 投递确认前缀（BUG-20261210-009）。
    let result = tool
        .execute(r#"{"content": "test message"}"#, &ctx)
        .await
        .unwrap();
    assert_eq!(result, format!("{}test message", MID_REPLY_RESULT_PREFIX));
}

#[tokio::test]
async fn test_message_tool_empty_context_channels_ignored() {
    let tool = MessageTool::new();

    // 空 channel/chat_id 的 RequestContext 照常执行（工具本体无 stored
    // fallback 依赖——上下文由接线点消费，非工具本体）。
    let ctx = RequestContext::new("", "", "user1", "sess1");
    let result = tool
        .execute(r#"{"content": "fallback test"}"#, &ctx)
        .await
        .unwrap();
    assert_eq!(result, format!("{}fallback test", MID_REPLY_RESULT_PREFIX));
}

#[tokio::test]
async fn test_message_tool_rpc_formatting() {
    let tool = MessageTool::new();

    // Test RPC correlation ID formatting
    let mut ctx = RequestContext::new("rpc", "chat1", "user1", "sess1");
    ctx.correlation_id = Some("test-correlation-123".to_string());

    // Test the format_rpc_message method directly
    let formatted = ctx.format_rpc_message("response");
    assert!(formatted.contains("[rpc:test-correlation-123]"));
    assert!(formatted.contains("response"));

    // Test execution——工具本体不做 RPC 前缀（接线点投递干净文本；RPC
    // 格式化只在 rpc 通道响应路径由 finish_message 消费）。结果带投递
    // 确认前缀（BUG-20261210-009）。
    let result = tool
        .execute(r#"{"content": "response"}"#, &ctx)
        .await
        .unwrap();
    assert_eq!(result, format!("{}response", MID_REPLY_RESULT_PREFIX));
    assert!(!result.contains("[rpc:"));
}

#[tokio::test]
async fn test_read_file_not_found() {
    let tool = ReadFileTool::default();
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

    let args = serde_json::json!({ "path": "/nonexistent/file.txt" }).to_string();
    let result = tool.execute(&args, &ctx).await;

    assert!(result.is_err());
    assert!(result.unwrap_err().contains("File not found"));
}

#[tokio::test]
async fn test_write_file_creates_directories() {
    let tmp = TempDir::new().unwrap();
    let nested_path = tmp.path().join("nested/dir/file.txt");
    let path_str = nested_path.to_string_lossy().to_string();

    let tool = WriteFileTool::default();
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

    let args = serde_json::json!({
        "path": path_str,
        "content": "nested content"
    })
    .to_string();

    let result = tool.execute(&args, &ctx).await.unwrap();
    assert!(result.contains("Successfully wrote"));
    assert!(nested_path.exists());
    assert!(nested_path.parent().unwrap().exists());
}

#[tokio::test]
async fn test_list_directory_not_directory() {
    let tmp = TempDir::new().unwrap();
    let file_path = tmp.path().join("not_a_dir.txt");
    tokio::fs::write(&file_path, "content").await.unwrap();

    let tool = ListDirectoryTool::default();
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

    let args = serde_json::json!({ "path": file_path }).to_string();
    let result = tool.execute(&args, &ctx).await;

    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not a directory"));
}

#[tokio::test]
async fn test_list_directory_not_found() {
    let tool = ListDirectoryTool::default();
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

    let args = serde_json::json!({ "path": "/nonexistent/directory" }).to_string();
    let result = tool.execute(&args, &ctx).await;

    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Directory not found"));
}

#[tokio::test]
async fn test_list_empty_directory() {
    let tmp = TempDir::new().unwrap();
    let tool = ListDirectoryTool::default();
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

    let args = serde_json::json!({ "path": tmp.path() }).to_string();
    let result = tool.execute(&args, &ctx).await.unwrap();

    assert_eq!(result, "(empty directory)");
}

#[tokio::test]
async fn test_sleep_tool() {
    let tool = SleepTool::default();
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

    // Test with seconds (minimum 1 second)
    let start = std::time::Instant::now();
    let args = serde_json::json!({ "seconds": 1 }).to_string();
    let result = tool.execute(&args, &ctx).await.unwrap();
    assert!(result.contains("Slept for"));

    let elapsed = start.elapsed();
    assert!(elapsed >= Duration::from_millis(1000)); // Should sleep for at least 1 second
}

#[tokio::test]
async fn test_sleep_tool_invalid_duration() {
    let tool = SleepTool::default();
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

    // Test with invalid duration (should still work but handle parsing)
    let args = serde_json::json!({ "seconds": "invalid" }).to_string();
    let result = tool.execute(&args, &ctx).await;

    assert!(result.is_err());
}

#[tokio::test]
async fn test_exec_tool_command_execution() {
    let tmp = TempDir::new().unwrap();
    let tool = ExecTool::new(tmp.path().to_str().unwrap(), false);
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

    // Test simple echo command (cross-platform)
    let args = serde_json::json!({
        "command": if cfg!(windows) { "cmd" } else { "echo" },
        "args": if cfg!(windows) { vec!["/c", "echo", "test"] } else { vec!["test"] }
    })
    .to_string();

    let result = tool.execute(&args, &ctx).await.unwrap();
    assert!(result.contains("test") || !result.is_empty());
}

#[tokio::test]
async fn test_exec_tool_command_failure() {
    let tmp = TempDir::new().unwrap();
    let tool = ExecTool::new(tmp.path().to_str().unwrap(), false);
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

    // 确定性重钉（BUG-20270102-008）：旧 `is_ok() || is_err()` 恒真断言
    // 零验证，且 `args` 字段不被 ExecTool 消费（schema 单 command 字符串）
    // ——旧用例两个平台臂实际跑的都是裸成功命令，从未到达失败路径。
    // 失败命令直接写入 command 字符串；非零退出契约（exec.rs Ok 分支）
    // = Ok 带 "Exit code:" 结构化前缀文本，绝不 Err（spawn 失败才 Err）。
    let command = if cfg!(windows) {
        "cmd /c dir C:\\definitely_nonexistent_dir_r7107"
    } else {
        "ls -la /definitely_nonexistent_dir_r7107"
    };
    let args = serde_json::json!({ "command": command }).to_string();

    let result = tool.execute(&args, &ctx).await;
    let out = result.expect("非零退出必须 Ok（结构化 Exit code 文本）");
    assert!(
        out.starts_with("Exit code:"),
        "命令失败必须回 Exit code 前缀文本（非 Err 形态）: {out}"
    );
}

#[tokio::test]
async fn test_async_exec_tool_basic() {
    let tmp = TempDir::new().unwrap();
    let tool = AsyncExecTool::new(tmp.path().to_str().unwrap(), false);
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

    // Test with timeout
    let args = serde_json::json!({
        "command": if cfg!(windows) { "cmd" } else { "echo" },
        "args": if cfg!(windows) { vec!["/c", "echo", "async"] } else { vec!["async"] },
        "timeout_secs": 5
    })
    .to_string();

    let result = tool.execute(&args, &ctx).await.unwrap();
    assert!(!result.is_empty());
}

#[tokio::test]
async fn test_async_exec_tool_timeout() {
    let tmp = TempDir::new().unwrap();
    let tool = AsyncExecTool::new(tmp.path().to_str().unwrap(), false);
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

    // 确定性重钉（BUG-20270102-008）：旧恒真断言 + 双重失效夹具——
    // ① `args` 字段不被消费，旧用例实际跑的是裸 cmd / 裸 sleep（秒退）；
    // ② 真实等待键是 `wait_seconds`（旧用例传的 timeout_secs 不在读取
    // 面）。修正为短驻留命令 + wait_seconds=1：wait 窗口内未退出 =
    // 异步「仍在跑」臂，契约 = Ok("started successfully (still
    // running)")，与秒退确认臂（"confirmed running"）措辞可区分。
    let command = if cfg!(windows) {
        "ping -n 3 127.0.0.1"
    } else {
        "sleep 2"
    };
    let args = serde_json::json!({ "command": command, "wait_seconds": 1 }).to_string();

    let result = tool.execute(&args, &ctx).await;
    let out = result.expect("wait 窗口内仍在跑必须 Ok");
    assert!(
        out.contains("still running"),
        "wait 窗口内未退出必须回 still running 臂: {out}"
    );
}

mod message_tool_edge_cases {
    use super::*;

    #[tokio::test]
    async fn test_message_tool_empty_content() {
        let tool = MessageTool::new();
        let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

        let result = tool.execute(r#"{"content": ""}"#, &ctx).await.unwrap();
        // 空载荷同带前缀（BUG-20261210-009：前缀在场 = execute 真跑过；
        // 接线点 filter 空白载荷不投递）。
        assert_eq!(result, MID_REPLY_RESULT_PREFIX);
    }

    #[tokio::test]
    async fn test_message_tool_special_characters() {
        let tool = MessageTool::new();
        let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

        let special_content = "Test with \"quotes\" and 'apostrophes' and \n newlines";
        let args = serde_json::json!({"content": special_content}).to_string();

        let result = tool.execute(&args, &ctx).await.unwrap();
        assert!(result.contains("quotes"));
    }

    #[tokio::test]
    async fn test_message_tool_unicode() {
        let tool = MessageTool::new();
        let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

        let unicode_content = "Test with emoji 🎉 and chinese 中文";
        let args = serde_json::json!({"content": unicode_content}).to_string();

        let result = tool.execute(&args, &ctx).await.unwrap();
        assert!(result.contains("emoji"));
    }
}

mod file_tool_edge_cases {
    use super::*;

    #[tokio::test]
    async fn test_write_file_binary_content() {
        let tmp = TempDir::new().unwrap();
        let file_path = tmp.path().join("binary.bin");
        let path_str = file_path.to_string_lossy().to_string();

        let tool = WriteFileTool::default();
        let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

        // Create some binary-like content
        let binary_content = [0u8, 255, 128, 64, 32]
            .iter()
            .map(|&b| format!("{:02x}", b))
            .collect::<String>();

        let args = serde_json::json!({
            "path": path_str,
            "content": binary_content
        })
        .to_string();

        let result = tool.execute(&args, &ctx).await.unwrap();
        assert!(result.contains("Successfully wrote"));
    }

    #[tokio::test]
    async fn test_read_file_permission_error() {
        let tool = ReadFileTool::default();
        let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

        // Try to read a system directory that should be inaccessible
        let system_path = if cfg!(windows) {
            "C:\\Windows\\System32\\config\\SAM"
        } else {
            "/root/.ssh/id_rsa"
        };

        let args = serde_json::json!({ "path": system_path }).to_string();
        let result = tool.execute(&args, &ctx).await;

        // Should either fail with permission error or file not found
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn test_list_directory_with_many_files() {
        let tmp = TempDir::new().unwrap();

        // Create many files
        for i in 0..20 {
            tokio::fs::write(
                tmp.path().join(format!("file{}.txt", i)),
                format!("content{}", i),
            )
            .await
            .unwrap();
        }

        let tool = ListDirectoryTool::default();
        let ctx = RequestContext::new("web", "chat1", "user1", "sess1");

        let args = serde_json::json!({ "path": tmp.path() }).to_string();
        let result = tool.execute(&args, &ctx).await.unwrap();

        // Should contain multiple file entries
        assert!(result.lines().count() >= 20);
    }
}

mod tool_registration_tests {
    use super::*;

    #[tokio::test]
    async fn test_register_default_tools_contains_all_tools() {
        let tools = register_default_tools();

        // Verify essential tools are registered
        // 2026-12-07 接线批：message 移出基线集（register_shared_tools
        // 总闸注册），基线断言同步摘除。
        assert!(tools.contains_key("read_file"));
        assert!(tools.contains_key("write_file"));
        assert!(tools.contains_key("list_dir"));
        assert!(tools.contains_key("edit_file"));
        assert!(tools.contains_key("delete_file"));
        assert!(tools.contains_key("create_dir"));
        assert!(tools.contains_key("delete_dir"));
        assert!(tools.contains_key("sleep"));
        // Note: exec and async_exec might not be registered by default
        // Verify basic tools exist and there are many
        assert!(
            tools.len() >= 10,
            "Expected at least 10 default tools, got {}",
            tools.len()
        );

        // Print tool count for debugging
        println!("Registered {} tools", tools.len());
        for key in tools.keys() {
            println!("  - {}", key);
        }
    }

    #[tokio::test]
    async fn test_tool_descriptions_are_valid() {
        let tools = register_default_tools();

        // Verify all tools have valid descriptions
        for (name, tool) in tools.iter() {
            let description = tool.description();
            assert!(
                !description.is_empty(),
                "Tool {} has empty description",
                name
            );
            assert!(
                description.len() < 1000,
                "Tool {} description too long",
                name
            );
        }
    }

    #[tokio::test]
    async fn test_tool_parameters_are_valid_json() {
        let tools = register_default_tools();

        // Verify all tools have valid parameter JSON schemas
        for (name, tool) in tools.iter() {
            let params = tool.parameters();
            // Should be valid JSON object
            if let Some(obj) = params.as_object() {
                assert!(
                    obj.contains_key("type"),
                    "Tool {} missing type in parameters",
                    name
                );
                assert!(
                    obj.contains_key("properties"),
                    "Tool {} missing properties in parameters",
                    name
                );
            } else {
                panic!("Tool {} parameters is not a JSON object", name);
            }
        }
    }
}
