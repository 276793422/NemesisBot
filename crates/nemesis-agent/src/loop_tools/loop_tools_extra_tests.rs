//! Extra coverage tests for `loop_tools.rs`.
//!
//! Targets specific code paths that have low/no coverage in the existing
//! `loop_tools/tests.rs` and `loop_tools/coverage_boost_tests.rs`. Focus:
//! - `cli_detail()` for every supported command (each match arm)
//! - `format_discovery_result()` non-empty paths (tools, resources, prompts)
//! - `extract_name_arg()` direct tests
//! - `ForgeBridgeTool` execution path via `register_shared_tools`
//! - `SharedToolConfig` Debug impl
//! - `McpListTool` / `McpDiscoverTool` description/params
//! - ClusterRpcTool peer name with colon stripping
//! - `WebSearchConfig` Default behavior combinations
//! - `register_peer_chat_handler` callback content extraction

use super::*;
use crate::context::RequestContext;
use std::sync::Arc;

// ===========================================================================
// cli_detail: each match arm needs at least one test to drive coverage
// ===========================================================================

#[test]
fn test_cli_detail_model_arm() {
    let s = cli_detail("model").unwrap();
    assert!(s.contains("model"));
    assert!(s.contains("add"));
    assert!(s.contains("--default"));
}

#[test]
fn test_cli_detail_model_case_insensitive() {
    // .to_lowercase() on the command should make uppercase still match
    let s = cli_detail("MODEL").unwrap();
    assert!(s.contains("model"));
}

#[test]
fn test_cli_detail_mcp_arm() {
    let s = cli_detail("mcp").unwrap();
    assert!(s.contains("mcp"));
    assert!(s.contains("discover"));
    assert!(s.contains("tools"));
    assert!(s.contains("prompts"));
}

#[test]
fn test_cli_detail_channel_arm() {
    let s = cli_detail("channel").unwrap();
    assert!(s.contains("channel"));
    assert!(s.contains("enable"));
    // 真实 clap 子命令名是 `web-socket`（BUG-20261128-023 漂移修复：旧目录
    // 写 `websocket`，worker 按目录拼命令会假阴性）。
    assert!(s.contains("web-socket"));
    assert!(s.contains("external"));
}

#[test]
fn test_cli_detail_cluster_arm() {
    let s = cli_detail("cluster").unwrap();
    assert!(s.contains("cluster"));
    assert!(s.contains("peers"));
    assert!(s.contains("token"));
    assert!(s.contains("init"));
}

#[test]
fn test_cli_detail_skills_arm() {
    let s = cli_detail("skills").unwrap();
    assert!(s.contains("skills"));
    assert!(s.contains("search"));
    assert!(s.contains("install"));
    assert!(s.contains("add-source"));
}

#[test]
fn test_cli_detail_forge_arm() {
    let s = cli_detail("forge").unwrap();
    assert!(s.contains("forge"));
    assert!(s.contains("reflect"));
    assert!(s.contains("learning"));
}

#[test]
fn test_cli_detail_cron_arm() {
    let s = cli_detail("cron").unwrap();
    assert!(s.contains("cron"));
    assert!(s.contains("--every"));
    assert!(s.contains("--cron"));
}

#[test]
fn test_cli_detail_security_arm() {
    let s = cli_detail("security").unwrap();
    assert!(s.contains("security"));
    assert!(s.contains("audit"));
    assert!(s.contains("rules"));
    assert!(s.contains("approve"));
}

#[test]
fn test_cli_detail_scanner_arm() {
    let s = cli_detail("scanner").unwrap();
    assert!(s.contains("scanner"));
    assert!(s.contains("clamav"));
    assert!(s.contains("install"));
}

#[test]
fn test_cli_detail_log_arm() {
    let s = cli_detail("log").unwrap();
    assert!(s.contains("log"));
    assert!(s.contains("llm"));
    assert!(s.contains("general"));
}

#[test]
fn test_cli_detail_auth_arm() {
    let s = cli_detail("auth").unwrap();
    assert!(s.contains("auth"));
    assert!(s.contains("login"));
    assert!(s.contains("logout"));
}

#[test]
fn test_cli_detail_memory_arm() {
    let s = cli_detail("memory").unwrap();
    assert!(s.contains("memory"));
    assert!(s.contains("enable"));
    assert!(s.contains("disable"));
    assert!(s.contains("status"));
}

#[test]
fn test_cli_detail_workflow_arm() {
    let s = cli_detail("workflow").unwrap();
    assert!(s.contains("workflow"));
    assert!(s.contains("list"));
    assert!(s.contains("run"));
    assert!(s.contains("template"));
}

#[test]
fn test_cli_detail_cors_arm() {
    let s = cli_detail("cors").unwrap();
    assert!(s.contains("cors"));
    assert!(s.contains("dev-mode"));
    assert!(s.contains("validate"));
}

#[test]
fn test_cli_detail_status_arm() {
    let s = cli_detail("status").unwrap();
    assert!(s.contains("status"));
}

#[test]
fn test_cli_detail_version_arm() {
    let s = cli_detail("version").unwrap();
    assert!(s.contains("version"));
}

#[test]
fn test_cli_detail_unknown_command() {
    let r = cli_detail("definitely_not_a_command_xyz");
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("Unknown command"));
}

#[test]
fn test_cli_overview_contains_all_commands() {
    let s = cli_overview();
    for keyword in [
        "model", "mcp", "channel", "cluster", "skills", "forge", "cron", "security", "scanner",
        "log", "auth", "memory", "workflow", "cors", "status", "version",
    ] {
        assert!(s.contains(keyword), "overview missing '{}'", keyword);
    }
}

// ===========================================================================
// format_discovery_result: branches for non-empty tools/resources/prompts
// ===========================================================================

fn make_tool(
    name: &str,
    desc: Option<&str>,
    schema: serde_json::Value,
) -> nemesis_mcp::types::McpTool {
    nemesis_mcp::types::McpTool {
        name: name.to_string(),
        description: desc.map(String::from),
        input_schema: schema,
        ..Default::default()
    }
}

#[test]
fn test_format_discovery_result_tool_without_description() {
    let result = nemesis_mcp::manager::DiscoveryResult {
        server_info: Some(nemesis_mcp::types::ServerInfo {
            name: "srv".to_string(),
            version: "0.1.0".to_string(),
        }),
        tools: vec![make_tool(
            "nameless",
            None,
            serde_json::json!({"type": "object", "properties": {}}),
        )],
        resources: vec![],
        prompts: vec![],
        failed_lists: Vec::new(),
    };
    let out = format_discovery_result(&result);
    assert!(out.contains("no description"));
    assert!(out.contains("nameless"));
}

#[test]
fn test_format_discovery_result_tool_no_properties() {
    let result = nemesis_mcp::manager::DiscoveryResult {
        server_info: None,
        tools: vec![make_tool(
            "t1",
            Some("desc"),
            serde_json::json!({"type": "object"}), // no "properties"
        )],
        resources: vec![],
        prompts: vec![],
        failed_lists: Vec::new(),
    };
    let out = format_discovery_result(&result);
    assert!(out.contains("t1"));
    assert!(out.contains("(unknown)"));
}

#[test]
fn test_format_discovery_result_tool_param_without_type() {
    // schema entry without "type" -> defaults to "any"
    let result = nemesis_mcp::manager::DiscoveryResult {
        server_info: None,
        tools: vec![make_tool(
            "t2",
            Some("d"),
            serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"description": "no type info"}
                },
                "required": ["query"]
            }),
        )],
        resources: vec![],
        prompts: vec![],
        failed_lists: Vec::new(),
    };
    let out = format_discovery_result(&result);
    assert!(out.contains("query* (any)"));
}

#[test]
fn test_format_discovery_result_tool_optional_param() {
    let result = nemesis_mcp::manager::DiscoveryResult {
        server_info: None,
        tools: vec![make_tool(
            "t3",
            None,
            serde_json::json!({
                "type": "object",
                "properties": {
                    "limit": {"type": "integer"}
                }
            }),
        )],
        resources: vec![],
        prompts: vec![],
        failed_lists: Vec::new(),
    };
    let out = format_discovery_result(&result);
    // Optional (no asterisk): "limit (integer)"
    assert!(out.contains("limit (integer)"));
}

#[test]
fn test_format_discovery_result_resource_without_description() {
    let result = nemesis_mcp::manager::DiscoveryResult {
        server_info: None,
        tools: vec![],
        resources: vec![nemesis_mcp::types::Resource {
            uri: "file:///r.txt".to_string(),
            name: "r".to_string(),
            description: None,
            mime_type: None,
        }],
        prompts: vec![],
        failed_lists: Vec::new(),
    };
    let out = format_discovery_result(&result);
    // No description branch -> "- **r** (file:///r.txt)" without colon description
    assert!(out.contains("file:///r.txt"));
    assert!(out.contains("- **r** (file:///r.txt)"));
}

#[test]
fn test_format_discovery_result_resource_with_description() {
    let result = nemesis_mcp::manager::DiscoveryResult {
        server_info: None,
        tools: vec![],
        resources: vec![nemesis_mcp::types::Resource {
            uri: "file:///x.txt".to_string(),
            name: "x".to_string(),
            description: Some("a file".to_string()),
            mime_type: None,
        }],
        prompts: vec![],
        failed_lists: Vec::new(),
    };
    let out = format_discovery_result(&result);
    assert!(out.contains("- **x** (file:///x.txt): a file"));
}

#[test]
fn test_format_discovery_result_prompt_with_arguments() {
    let result = nemesis_mcp::manager::DiscoveryResult {
        server_info: None,
        tools: vec![],
        resources: vec![],
        prompts: vec![nemesis_mcp::types::Prompt {
            name: "code_review".to_string(),
            description: Some("Reviews code".to_string()),
            arguments: vec![
                nemesis_mcp::types::PromptArgument {
                    name: "lang".to_string(),
                    description: Some("programming language".to_string()),
                    required: Some(true),
                },
                nemesis_mcp::types::PromptArgument {
                    name: "style".to_string(),
                    description: None,
                    required: None,
                },
            ],
        }],
        failed_lists: Vec::new(),
    };
    let out = format_discovery_result(&result);
    assert!(out.contains("code_review"));
    assert!(out.contains("lang* (programming language)"));
    assert!(out.contains("style"));
    assert!(out.contains("* = required"));
}

#[test]
fn test_format_discovery_result_prompt_without_description() {
    let result = nemesis_mcp::manager::DiscoveryResult {
        server_info: None,
        tools: vec![],
        resources: vec![],
        prompts: vec![nemesis_mcp::types::Prompt {
            name: "p".to_string(),
            description: None,
            arguments: vec![],
        }],
        failed_lists: Vec::new(),
    };
    let out = format_discovery_result(&result);
    assert!(out.contains("- **p**: no description"));
}

#[test]
fn test_format_discovery_result_full() {
    // Combines all non-empty sections to walk through every formatting branch.
    let result = nemesis_mcp::manager::DiscoveryResult {
        server_info: Some(nemesis_mcp::types::ServerInfo {
            name: "full".to_string(),
            version: "9.9".to_string(),
        }),
        tools: vec![
            make_tool(
                "tool_a",
                Some("A tool"),
                serde_json::json!({
                    "type": "object",
                    "properties": {"x": {"type": "string"}},
                    "required": ["x"]
                }),
            ),
            make_tool("tool_b", None, serde_json::json!({"type": "object"})),
        ],
        resources: vec![nemesis_mcp::types::Resource {
            uri: "file:///1".to_string(),
            name: "r1".to_string(),
            description: Some("desc".to_string()),
            mime_type: None,
        }],
        prompts: vec![nemesis_mcp::types::Prompt {
            name: "prompt_a".to_string(),
            description: Some("hello".to_string()),
            arguments: vec![nemesis_mcp::types::PromptArgument {
                name: "arg1".to_string(),
                description: Some("an arg".to_string()),
                required: Some(true),
            }],
        }],
        failed_lists: Vec::new(),
    };
    let out = format_discovery_result(&result);
    assert!(out.contains("MCP Server: full v9.9"));
    assert!(out.contains("### Tools (2)"));
    assert!(out.contains("### Resources (1)"));
    assert!(out.contains("### Prompts (1)"));
}

// ===========================================================================
// extract_name_arg: direct tests
// ===========================================================================

#[test]
fn test_extract_name_arg_with_json() {
    assert_eq!(
        extract_name_arg(r#"{"name": "skill-1"}"#).unwrap(),
        "skill-1"
    );
}

#[test]
fn test_extract_name_arg_no_name_field_returns_raw() {
    // JSON without "name" falls back to raw args (trimmed)
    let r = extract_name_arg(r#"{"foo": "bar"}"#).unwrap();
    assert_eq!(r, r#"{"foo": "bar"}"#);
}

#[test]
fn test_extract_name_arg_raw_string() {
    assert_eq!(extract_name_arg("  plain-name  ").unwrap(), "plain-name");
}

#[test]
fn test_extract_name_arg_empty() {
    assert_eq!(extract_name_arg("").unwrap(), "");
}

#[test]
fn test_extract_name_arg_invalid_json() {
    // Invalid JSON falls back to raw args
    assert_eq!(extract_name_arg("not_json").unwrap(), "not_json");
}

// ===========================================================================
// ForgeBridgeTool: drive execute() through register_shared_tools result
// ===========================================================================

#[cfg(feature = "forge")]
fn make_forge_executor() -> Arc<nemesis_forge::forge_tools::ForgeToolExecutor> {
    let tmp = tempfile::tempdir().unwrap();
    let forge = nemesis_forge::forge::Forge::new(
        nemesis_forge::config::ForgeConfig::default(),
        tmp.path().to_path_buf(),
    );
    // Leak the tempdir so it lives for the test's lifetime.
    // (Forge holds no open handles that require cleanup within the test.)
    std::mem::forget(tmp);
    Arc::new(nemesis_forge::forge_tools::ForgeToolExecutor::new(
        Arc::new(forge),
    ))
}

#[cfg(feature = "forge")]
#[tokio::test]
async fn test_forge_bridge_tool_execute_list_success() {
    let executor = make_forge_executor();
    let tools = register_shared_tools(&SharedToolConfig {
        exec_output_tx: None,
        forge_executor: Some(executor),
        ..Default::default()
    });
    // 2026-11-06 单工具收编：注册名是 `forge`，子命令走 action 判别字段。
    let forge_tool = tools.get("forge").expect("forge should be registered");
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let result = forge_tool.execute(r#"{"action": "list"}"#, &ctx).await;
    assert!(result.is_ok(), "expected Ok, got: {:?}", result);
}

#[cfg(feature = "forge")]
#[tokio::test]
async fn test_forge_bridge_tool_invalid_json_missing_action_is_err() {
    let executor = make_forge_executor();
    let tools = register_shared_tools(&SharedToolConfig {
        exec_output_tx: None,
        forge_executor: Some(executor),
        ..Default::default()
    });
    let forge_tool = tools.get("forge").unwrap();
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    // 非法 JSON → args 退化为 Null → action 缺失 → 诚实报错（收编前旧名
    // forge_reflect 对 Null args 也能出 reflection，收编后缺判别字段必须
    // 显式失败，不许静默猜子命令）。
    let result = forge_tool.execute("not json", &ctx).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        err.contains("valid actions"),
        "err should list actions: {}",
        err
    );
}

#[cfg(feature = "forge")]
#[tokio::test]
async fn test_forge_bridge_tool_description_and_parameters() {
    let executor = make_forge_executor();
    let tools = register_shared_tools(&SharedToolConfig {
        exec_output_tx: None,
        forge_executor: Some(executor),
        ..Default::default()
    });
    // 2026-11-06 收编后注册面只有单个 `forge` 工具（旧 8 名不再注册）。
    assert!(
        tools.contains_key("forge"),
        "merged forge tool should be registered"
    );
    assert!(
        !tools.keys().any(|k| k.starts_with("forge_")),
        "legacy forge_* names must no longer register, got: {:?}",
        tools
            .keys()
            .filter(|k| k.starts_with("forge_"))
            .collect::<Vec<_>>()
    );
    let t = tools.get("forge").unwrap();
    let d = t.description();
    assert!(!d.is_empty(), "forge has empty description");
    let p = t.parameters();
    assert!(p.is_object(), "forge parameters not object");
}

#[cfg(feature = "forge")]
#[tokio::test]
async fn test_forge_bridge_tool_create_validation_failure() {
    // Missing required fields should produce an Err from the executor.
    let executor = make_forge_executor();
    let tools = register_shared_tools(&SharedToolConfig {
        exec_output_tx: None,
        forge_executor: Some(executor),
        ..Default::default()
    });
    let forge_tool = tools.get("forge").unwrap();
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let result = forge_tool.execute(r#"{"action": "create"}"#, &ctx).await;
    assert!(result.is_err());
}

// ===========================================================================
// SharedToolConfig Debug impl
// ===========================================================================

#[test]
fn test_shared_tool_config_debug_minimal() {
    let cfg = SharedToolConfig::default();
    let s = format!("{:?}", cfg);
    assert!(s.contains("SharedToolConfig"));
    assert!(s.contains("web_search: None"));
}

#[test]
fn test_shared_tool_config_debug_with_web() {
    let cfg = SharedToolConfig {
        exec_output_tx: None,
        web_search: Some(WebSearchConfig::default()),
        ..Default::default()
    };
    let s = format!("{:?}", cfg);
    assert!(s.contains("WebSearchConfig"));
}

#[cfg(feature = "memory")]
#[test]
fn test_shared_tool_config_debug_with_skills_and_memory() {
    let tmp = tempfile::tempdir().unwrap();
    let mem_config = nemesis_memory::manager::Config::new(tmp.path());
    let mgr = Arc::new(nemesis_memory::manager::MemoryManager::new(&mem_config));
    let exec = Arc::new(nemesis_memory::memory_tools::MemoryToolExecutor::new(mgr));
    let cfg = SharedToolConfig {
        exec_output_tx: None,
        memory_executor: Some(exec),
        ..Default::default()
    };
    let s = format!("{:?}", cfg);
    assert!(s.contains("MemoryToolExecutor"));
}

#[test]
fn test_shared_tool_config_debug_with_workspace_and_cluster() {
    let cfg = SharedToolConfig {
        exec_output_tx: None,
        workspace: Some("/tmp/ws".to_string()),
        cluster_rpc: Some(ClusterRpcConfig::default()),
        spawn: Some(SpawnConfig {
            default_model: "m".to_string(),
            max_concurrent: 3,
            max_depth: 1,
        }),
        ..Default::default()
    };
    let s = format!("{:?}", cfg);
    assert!(s.contains("/tmp/ws"));
    assert!(s.contains("ClusterRpcConfig"));
    assert!(s.contains("SpawnConfig"));
}

// ===========================================================================
// McpDiscoverTool / McpListTool / CliReferenceTool descriptions
// ===========================================================================

#[test]
fn test_mcp_discover_tool_description_and_params() {
    let t = McpDiscoverTool::new();
    let d = t.description();
    assert!(d.contains("Discover"));
    let p = t.parameters();
    assert!(p["properties"]["command"].is_object());
    assert!(p["properties"]["url"].is_object());
    assert!(p["properties"]["args"]["type"] == "array");
    assert!(p["properties"]["timeout"]["type"] == "number");
}

#[test]
fn test_mcp_list_tool_description_and_params() {
    let t = McpListTool;
    let d = t.description();
    assert!(d.contains("MCP tools"));
    let p = t.parameters();
    assert_eq!(p["type"], "object");
    // 唯一可选属性 name（按名查单个工具的完整 schema）。
    let props = p["properties"].as_object().unwrap();
    assert_eq!(props.len(), 1, "仅 name 一个属性: {props:?}");
    assert!(props.contains_key("name"));
    assert_eq!(props["name"]["type"], "string");
    assert!(
        !p["required"]
            .as_array()
            .map(|a| !a.is_empty())
            .unwrap_or(false)
    );
}

// ===========================================================================
// ClusterRpcTool: peer name containing colon gets stripped from __ASYNC__
// ===========================================================================

#[tokio::test]
async fn test_cluster_rpc_async_ack_strips_colon_from_name() {
    // When the peer display name contains a colon, the marker must strip it
    // because the marker itself is colon-delimited.
    let config = ClusterRpcConfig {
        local_node_id: "self".to_string(),
        timeout_secs: 30,
        local_rpc_port: 21949,
    };
    let mut tool = ClusterRpcTool::new(config);
    tool.set_rpc_call_fn(Arc::new(|_, _, _| {
        Box::pin(async { Ok(serde_json::json!({"status": "accepted", "task_id": "tid"})) })
    }));
    tool.set_peers_fn(Arc::new(|| {
        vec![(
            "peer-1".to_string(),
            "Name:With:Colons".to_string(),
            vec!["cap1".to_string()],
        )]
    }));

    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let result = tool
        .execute(r#"{"target_node": "peer-1", "message": "hi"}"#, &ctx)
        .await
        .unwrap();
    // Marker should be __ASYNC__:tid:peer-1:NameWithColons (colons removed from name)
    assert_eq!(result, "__ASYNC__:tid:peer-1:NameWithColons");
}

#[tokio::test]
async fn test_cluster_rpc_async_ack_empty_name_falls_back_to_node() {
    // If peer name resolves to empty string, fall back to target node id.
    let config = ClusterRpcConfig {
        local_node_id: "self".to_string(),
        timeout_secs: 30,
        local_rpc_port: 21949,
    };
    let mut tool = ClusterRpcTool::new(config);
    tool.set_rpc_call_fn(Arc::new(|_, _, _| {
        Box::pin(async { Ok(serde_json::json!({"status": "accepted", "task_id": "tid2"})) })
    }));
    tool.set_peers_fn(Arc::new(|| {
        vec![(
            "peer-2".to_string(),
            "".to_string(), // empty name -> fall back to node id
            vec![],
        )]
    }));

    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let result = tool
        .execute(r#"{"target_node": "peer-2", "message": "hi"}"#, &ctx)
        .await
        .unwrap();
    assert_eq!(result, "__ASYNC__:tid2:peer-2:peer-2");
}

// ===========================================================================
// ClusterRpcTool enabled flag toggling
// ===========================================================================

#[tokio::test]
async fn test_cluster_rpc_tool_disabled_returns_immediate_error() {
    let config = ClusterRpcConfig {
        local_node_id: "self".to_string(),
        timeout_secs: 30,
        local_rpc_port: 21949,
    };
    let tool = ClusterRpcTool::new(config);
    assert!(tool.is_enabled());
    tool.set_enabled(false);
    assert!(!tool.is_enabled());

    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let result = tool
        .execute(r#"{"target_node": "other", "message": "hi"}"#, &ctx)
        .await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("集群功能未启用"));
}

#[test]
fn test_cluster_rpc_tool_enabled_arc_initial_true() {
    let tool = ClusterRpcTool::new(ClusterRpcConfig::default());
    let arc = tool.enabled_arc();
    assert!(arc.load(std::sync::atomic::Ordering::Relaxed));
    arc.store(false, std::sync::atomic::Ordering::Relaxed);
    // The arc is shared — tool.is_enabled() should reflect the change.
    assert!(!tool.is_enabled());
}

// ===========================================================================
// CliReferenceTool: more command coverage
// ===========================================================================

#[tokio::test]
async fn test_cli_reference_tool_whitespace_only_command() {
    let tool = CliReferenceTool::new();
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool.execute(r#"{"command": "   "}"#, &ctx).await.unwrap();
    // Whitespace-only command should fall through to overview
    assert!(r.contains("model"));
}

// ===========================================================================
// register_peer_chat_handler: callback extracts task_id/content properly
// ===========================================================================

#[test]
fn test_register_peer_chat_handler_callback_missing_fields() {
    let mut handlers: HashMap<
        String,
        Box<dyn Fn(serde_json::Value) -> Result<serde_json::Value, String> + Send + Sync>,
    > = HashMap::new();
    register_peer_chat_handler(&mut handlers, |_| Ok(serde_json::json!({"ok": 1})));

    let cb = handlers.get("peer_chat_callback").unwrap();
    // Missing task_id and content -> defaults to "unknown" and ""
    let r = cb(serde_json::json!({})).unwrap();
    assert_eq!(r["status"], "received");
    assert_eq!(r["task_id"], "unknown");
}

#[test]
fn test_register_peer_chat_handler_overwrites_existing() {
    let mut handlers: HashMap<
        String,
        Box<dyn Fn(serde_json::Value) -> Result<serde_json::Value, String> + Send + Sync>,
    > = HashMap::new();
    // Pre-insert something to verify register_peer_chat_handler overwrites it.
    handlers.insert(
        "peer_chat".to_string(),
        Box::new(|_| Ok(serde_json::json!({"old": true}))),
    );
    register_peer_chat_handler(&mut handlers, |_| Ok(serde_json::json!({"new": true})));
    let cb = handlers.get("peer_chat").unwrap();
    let r = cb(serde_json::json!({})).unwrap();
    assert_eq!(r["new"], true);
}

// ===========================================================================
// SkillsListTool / SkillsInfoTool with loader but no skills / unknown skill
// ===========================================================================

#[tokio::test]
async fn test_skills_list_tool_with_loader_no_skills() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();
    let global = tmp.path().join("g").to_string_lossy().to_string();
    let builtin = tmp.path().join("b").to_string_lossy().to_string();
    let loader = Arc::new(nemesis_skills::loader::SkillsLoader::new(
        &workspace, &global, &builtin,
    ));
    let tool = SkillsListTool::new(Some(loader));
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool.execute("{}", &ctx).await.unwrap();
    assert!(r.contains("No skills installed"));
}

#[tokio::test]
async fn test_skills_info_tool_with_loader_unknown_skill() {
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();
    let global = tmp.path().join("g").to_string_lossy().to_string();
    let builtin = tmp.path().join("b").to_string_lossy().to_string();
    let loader = Arc::new(nemesis_skills::loader::SkillsLoader::new(
        &workspace, &global, &builtin,
    ));
    let tool = SkillsInfoTool::new(Some(loader));
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool.execute(r#"{"name": "nope"}"#, &ctx).await;
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("not found"));
}

#[tokio::test]
async fn test_skills_list_tool_description_and_params() {
    let tool = SkillsListTool::new(None);
    assert!(tool.description().contains("skills"));
    let p = tool.parameters();
    // BUG-20261225-015 回归锁：category 死字段不得回归（无实现不声明）。
    assert!(p["properties"].as_object().unwrap().is_empty());
    assert!(p["properties"].get("category").is_none());
}

#[tokio::test]
async fn test_skills_info_tool_description_and_params() {
    let tool = SkillsInfoTool::new(None);
    assert!(!tool.description().is_empty());
    let p = tool.parameters();
    assert!(p["properties"]["name"].is_object());
    let req = p["required"].as_array().unwrap();
    assert!(req.iter().any(|v| v == "name"));
}

// ===========================================================================
// InstallSkillTool: additional coverage (force=true bypasses existence check,
// version parameter, registry name)
// ===========================================================================

#[tokio::test]
async fn test_install_skill_tool_force_with_existing_dir_attempts_install() {
    // Force=true should skip the "already exists" check and try to install,
    // which will fail because the registry is empty.
    let tmp = tempfile::tempdir().unwrap();
    let workspace = tmp.path().to_string_lossy().to_string();
    std::fs::create_dir_all(tmp.path().join("skills").join("present")).unwrap();

    let registry = Arc::new(nemesis_skills::registry::RegistryManager::new_empty());
    let tool = InstallSkillTool::new(registry, workspace, None);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool
        .execute(r#"{"slug": "present", "force": true}"#, &ctx)
        .await;
    // Force=true skips the existence check, so we should NOT see "already exists".
    assert!(r.is_err());
    let err = r.unwrap_err();
    assert!(!err.contains("already exists"));
}

#[tokio::test]
async fn test_install_skill_tool_with_version_and_registry() {
    // Both "version" and "registry" fields are accepted (default registry="github").
    let registry = Arc::new(nemesis_skills::registry::RegistryManager::new_empty());
    let tool = InstallSkillTool::new(registry, "/tmp/ws".to_string(), None);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool
        .execute(
            r#"{"slug": "myskill", "version": "1.0.0", "registry": "custom"}"#,
            &ctx,
        )
        .await;
    assert!(r.is_err());
    // Should reach install attempt (not validation error)
    let err = r.unwrap_err();
    assert!(!err.contains("invalid slug"));
}

#[tokio::test]
async fn test_install_skill_tool_empty_name_field() {
    let registry = Arc::new(nemesis_skills::registry::RegistryManager::new_empty());
    let tool = InstallSkillTool::new(registry, "/tmp/ws".to_string(), None);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool.execute(r#"{"name": ""}"#, &ctx).await;
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("slug parameter is required"));
}

#[tokio::test]
async fn test_install_skill_tool_slug_with_slash_rejected() {
    let registry = Arc::new(nemesis_skills::registry::RegistryManager::new_empty());
    let tool = InstallSkillTool::new(registry, "/tmp/ws".to_string(), None);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool.execute(r#"{"slug": "a/b"}"#, &ctx).await;
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("invalid slug"));
}

// ===========================================================================
// FindSkillsTool: limit clamping
// ===========================================================================

/// 测试假注册表：恒有 51 个匹配技能（slug skill-0..skill-50），limit 由
/// 调用方语义截取——clamp 上/下沿的观测点（BUG-20270102-008 确定性重钉）。
struct FiftyOneSkillRegistry;

fn make_search_result(i: usize) -> nemesis_skills::types::SkillSearchResult {
    nemesis_skills::types::SkillSearchResult {
        score: 1.0 - i as f64 * 0.001,
        slug: format!("skill-{}", i),
        display_name: format!("Skill {}", i),
        summary: "fake".to_string(),
        version: "1.0.0".to_string(),
        registry_name: "fake".to_string(),
        source_repo: String::new(),
        download_path: String::new(),
        downloads: 0,
        truncated: false,
    }
}

#[async_trait::async_trait]
impl nemesis_skills::registry::SkillRegistry for FiftyOneSkillRegistry {
    fn name(&self) -> &str {
        "fake"
    }

    async fn search(
        &self,
        _query: &str,
        limit: usize,
    ) -> Result<Vec<nemesis_skills::types::SkillSearchResult>, nemesis_types::error::NemesisError>
    {
        let all: Vec<_> = (0..51).map(make_search_result).collect();
        Ok(all.into_iter().take(limit).collect())
    }

    async fn get_skill_meta(
        &self,
        _slug: &str,
    ) -> Result<nemesis_skills::types::SkillMeta, nemesis_types::error::NemesisError> {
        Err(nemesis_types::error::NemesisError::Other(
            "not used".to_string(),
        ))
    }

    async fn download_and_install(
        &self,
        _slug: &str,
        _version: &str,
        _target_dir: &str,
    ) -> Result<nemesis_skills::types::InstallResult, nemesis_types::error::NemesisError> {
        Err(nemesis_types::error::NemesisError::Other(
            "not used".to_string(),
        ))
    }
}

#[tokio::test]
async fn test_find_skills_tool_with_limit_zero_clamped_to_one() {
    // 确定性重钉（BUG-20270102-008）：旧 `is_ok() || is_err()` 恒真断言
    // 零验证，且罩着的是「空注册表 = 确定性 Err(no registries
    // configured)」（registry.rs search_all 空表臂）。limit=0 被
    // memory_skills.rs clamp(1,50) 到 1：假注册表 51 条下——clamp 失效
    // （limit 直传）→ take(0) = 空 → "No skills found"；clamp 生效 →
    // 恰 1 条 → "Found 1 skill(s)"。上/下沿计数可观测。
    let registry = Arc::new(nemesis_skills::registry::RegistryManager::new_empty());
    registry.add_registry(Arc::new(FiftyOneSkillRegistry));
    let tool = FindSkillsTool::new(registry);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool.execute(r#"{"query": "x", "limit": 0}"#, &ctx).await;
    let out = r.expect("limit=0 clamp 后必须照常执行成功");
    assert!(
        out.contains("Found 1 skill(s)"),
        "limit=0 必须 clamp 到 1（假注册表 51 条可观测）: {out}"
    );
}

#[tokio::test]
async fn test_find_skills_tool_with_limit_above_max_clamped() {
    // 确定性重钉（BUG-20270102-008，同上）：limit=9999 被 clamp 到 50。
    // 假注册表 51 条下——clamp 失效（9999 直传）→ 51 条全回
    // "Found 51 skill(s)"；clamp 生效 → 恰 50 条 "Found 50 skill(s)"。
    let registry = Arc::new(nemesis_skills::registry::RegistryManager::new_empty());
    registry.add_registry(Arc::new(FiftyOneSkillRegistry));
    let tool = FindSkillsTool::new(registry);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool
        .execute(r#"{"query": "test", "limit": 9999}"#, &ctx)
        .await;
    let out = r.expect("limit=9999 clamp 后必须照常执行成功");
    assert!(
        out.contains("Found 50 skill(s)"),
        "limit=9999 必须 clamp 到 50（假注册表 51 条可观测）: {out}"
    );
}

// ===========================================================================
// Memory tools: invalid JSON handling
// ===========================================================================

#[cfg(feature = "memory")]
#[tokio::test]
async fn test_memory_search_tool_invalid_json_no_executor() {
    let tool = MemorySearchTool::new(None);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool.execute("not json", &ctx).await;
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("not available"));
}

#[cfg(feature = "memory")]
#[tokio::test]
async fn test_memory_store_tool_invalid_json_no_executor() {
    let tool = MemoryStoreTool::new(None);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool.execute("not json", &ctx).await;
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("not available"));
}

#[cfg(feature = "memory")]
#[tokio::test]
async fn test_memory_forget_tool_invalid_json_no_executor() {
    let tool = MemoryForgetTool::new(None);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool.execute("not json", &ctx).await;
    assert!(r.is_err());
}

#[cfg(feature = "memory")]
#[tokio::test]
async fn test_memory_list_tool_invalid_json_no_executor() {
    let tool = MemoryListTool::new(None);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool.execute("not json", &ctx).await;
    assert!(r.is_err());
}

#[cfg(feature = "memory")]
#[test]
fn test_memory_search_tool_description_and_params() {
    let tool = MemorySearchTool::new(None);
    // Schemas derive from nemesis-memory's memory_tool_definitions() (single
    // source of truth; see test_memory_tool_schemas_match_executor_definitions).
    assert!(tool.description().to_lowercase().contains("memor"));
    let p = tool.parameters();
    assert!(p["properties"]["query"].is_object());
    assert!(p["properties"]["memory_type"].is_object());
}

#[cfg(feature = "memory")]
#[test]
fn test_memory_store_tool_description_and_params() {
    let tool = MemoryStoreTool::new(None);
    assert!(tool.description().contains("Store"));
    let p = tool.parameters();
    assert!(p["properties"]["memory_type"].is_object());
    assert!(p["properties"]["content"].is_object());
    assert!(p["properties"]["tags"].is_object());
}

#[cfg(feature = "memory")]
#[test]
fn test_memory_forget_tool_description_and_params() {
    let tool = MemoryForgetTool::new(None);
    assert!(!tool.description().is_empty());
    let p = tool.parameters();
    assert!(p["properties"]["action"].is_object());
}

#[cfg(feature = "memory")]
#[test]
fn test_memory_list_tool_description_and_params() {
    let tool = MemoryListTool::new(None);
    assert!(!tool.description().is_empty());
    let p = tool.parameters();
    assert!(p["properties"]["list_type"].is_object());
    assert!(p["properties"]["limit"].is_object());
}

// ===========================================================================
// register_shared_tools: cron_service variant + workspace-driven exec_async
// ===========================================================================

#[test]
fn test_register_shared_tools_with_cron_service_present() {
    let cron_svc = Arc::new(std::sync::Mutex::new(
        nemesis_cron::service::CronService::new(":memory:"),
    ));
    let cfg = SharedToolConfig {
        exec_output_tx: None,
        cron_service: Some(cron_svc),
        ..Default::default()
    };
    let tools = register_shared_tools(&cfg);
    assert!(tools.contains_key("cron"));
    let cron_tool = tools.get("cron").unwrap();
    assert!(cron_tool.description().contains("cron"));
    let p = cron_tool.parameters();
    assert!(p["properties"]["action"].is_object());
}

#[test]
fn test_register_shared_tools_i2c_spi_gated_off_by_default() {
    // 2026-11-06：i2c/spi 走 `hardware_tools_enabled` 总闸，默认关（用户拍板
    // 桌面/服务器部署不为硬件长尾付出工具面存在感）——缺省不注册。
    let tools = register_shared_tools(&SharedToolConfig::default());
    assert!(
        !tools.contains_key("i2c"),
        "i2c must NOT register by default (hardware_tools_enabled=false)"
    );
    assert!(
        !tools.contains_key("spi"),
        "spi must NOT register by default"
    );

    // 显式开闸 → 恢复注册 + 元数据完好。
    let tools = register_shared_tools(&SharedToolConfig {
        exec_output_tx: None,
        hardware_tools_enabled: true,
        ..Default::default()
    });
    assert!(tools.contains_key("i2c"));
    assert!(tools.contains_key("spi"));
    let i2c = tools.get("i2c").unwrap();
    assert!(i2c.description().contains("I2C"));
    let spi = tools.get("spi").unwrap();
    assert!(spi.description().contains("SPI"));
}

#[test]
fn test_register_shared_tools_message_gated_off_by_default() {
    // 2026-12-07 中途回复接线批：message 走 `message_tools_enabled` 总闸
    // （i2c 同款形态），默认关——缺席不注册、接线点按名识别永不命中；
    // 显式 `tools.message.enabled=true` 才注册。tier 白名单 Mini/Normal
    // 名单已含 message（开启后分级供给零额外动作）。
    let tools = register_shared_tools(&SharedToolConfig::default());
    assert!(
        !tools.contains_key("message"),
        "message must NOT register by default (message_tools_enabled=false)"
    );

    // 显式开闸 → 恢复注册 + 元数据完好（描述含中途回复投递语义）。
    let tools = register_shared_tools(&SharedToolConfig {
        message_tools_enabled: true,
        ..Default::default()
    });
    assert!(tools.contains_key("message"));
    let m = tools.get("message").unwrap();
    assert!(m.description().contains("Deliver a mid-turn message"));
    assert_eq!(m.limit_categories(), &["mass_message"]);
}

// （BUG-20261118-095）原 test_register_shared_tools_with_mcp_snapshot_provided
// 已删：SharedToolConfig.mcp_tool_snapshot 槽随 mcp_list 拦截化一并移除
// （注册恒在由既有 register_shared_tools 冒烟覆盖）。

// ===========================================================================
// ExecTool: description and parameters
// ===========================================================================

#[test]
fn test_exec_tool_description_and_params() {
    let t = ExecTool::new("/tmp", false);
    assert!(t.description().contains("shell"));
    let p = t.parameters();
    assert!(p["properties"]["command"].is_object());
    assert!(p["properties"]["timeout"]["type"] == "integer");
    assert!(p["properties"]["cwd"]["type"] == "string");
}

#[test]
fn test_async_exec_tool_params_includes_clamp_range() {
    let t = AsyncExecTool::new("/tmp", false);
    let p = t.parameters();
    assert!(p["properties"]["wait_seconds"]["type"] == "integer");
    assert!(p["properties"]["working_dir"]["type"] == "string");
}

// ===========================================================================
// WebSearchTool: extract_query direct method
// ===========================================================================

#[test]
fn test_web_search_tool_extract_query_with_complex_json() {
    let t = WebSearchTool::new(WebSearchConfig::default());
    let q = t
        .extract_query(r#"{"query": "complex (search) [query]"}"#)
        .unwrap();
    assert_eq!(q, "complex (search) [query]");
}

// ===========================================================================
// WebFetchTool: parameters and size field
// ===========================================================================

#[test]
fn test_web_fetch_tool_parameters_schema() {
    let t = WebFetchTool::new(12345);
    assert_eq!(t.max_size, 12345);
    let p = t.parameters();
    assert!(p["properties"]["url"].is_object());
    let req = p["required"].as_array().unwrap();
    assert!(req.iter().any(|v| v == "url"));
}

// ===========================================================================
// ClusterRpcChannelConfig / ClusterRpcChannelSetup fields
// ===========================================================================

#[test]
fn test_cluster_rpc_channel_config_default_values_nonzero() {
    let c = ClusterRpcChannelConfig::default();
    assert!(c.request_timeout.as_secs() > 0);
    assert!(c.cleanup_interval.as_secs() > 0);
}

#[test]
fn test_setup_cluster_rpc_channel_with_config_no_continuation() {
    let cfg = ClusterRpcConfig {
        local_node_id: "n1".to_string(),
        timeout_secs: 60,
        local_rpc_port: 21949,
    };
    let channel_cfg = setup_cluster_rpc_channel_with_config(&cfg);
    assert!(channel_cfg.request_timeout.as_secs() > 0);
}

#[test]
fn test_setup_cluster_rpc_channel_setup_carries_continuation_manager() {
    let cm = Arc::new(crate::loop_continuation::ContinuationManager::new());
    let cm_clone = cm.clone();
    let setup = setup_cluster_rpc_channel(Some(cm_clone));
    assert!(setup.continuation_manager.is_some());
    assert!(Arc::ptr_eq(&setup.continuation_manager.unwrap(), &cm));
}

// ===========================================================================
// I2CTool / SPITool parameters schema (no Linux restriction)
// ===========================================================================

#[test]
fn test_i2c_tool_parameters_schema() {
    let t = I2CTool::default();
    let p = t.parameters();
    assert!(p["properties"]["action"].is_object());
    assert!(p["properties"]["bus"].is_object());
    assert!(p["properties"]["address"].is_object());
}

#[test]
fn test_spi_tool_parameters_schema() {
    let t = SPITool;
    let p = t.parameters();
    assert!(p["properties"]["action"].is_object());
    assert!(p["properties"]["device"].is_object());
}

// ===========================================================================
// MessageTool: parameters, set_context doesn't panic with rapid calls
// ===========================================================================

#[test]
fn test_message_tool_parameters_schema() {
    let t = MessageTool::new();
    let p = t.parameters();
    assert_eq!(p["type"], "object");
    assert!(p["properties"]["content"]["type"] == "string");
    let req = p["required"].as_array().unwrap();
    assert!(req.iter().any(|v| v == "content"));
}

#[tokio::test]
async fn test_message_tool_set_context_idempotent() {
    let t = MessageTool::new();
    // 2026-12-07 接线批：set_context 走 Tool trait 默认 no-op（状态面已删），
    // 重复调用不 panic；执行零上下文依赖。
    t.set_context("a", "b");
    t.set_context("c", "d");
    let ctx = RequestContext::new("", "", "u1", "s1");
    let result = t.execute(r#"{"content": "x"}"#, &ctx).await;
    assert!(result.is_ok());
}

// ===========================================================================
// SleepTool: parameters
// ===========================================================================

#[test]
fn test_sleep_tool_parameters_schema() {
    let t = SleepTool::default();
    let p = t.parameters();
    assert!(p["properties"]["seconds"]["type"] == "number");
    let req = p["required"].as_array().unwrap();
    assert!(req.iter().any(|v| v == "seconds"));
}

// ===========================================================================
// CronTool: parameters, no_service actions
// ===========================================================================

#[test]
fn test_cron_tool_description_and_params() {
    let svc = Arc::new(std::sync::Mutex::new(
        nemesis_cron::service::CronService::new(":memory:"),
    ));
    let t = CronTool::new(svc);
    let d = t.description();
    assert!(d.contains("at_seconds") || d.contains("every_seconds") || d.contains("cron_expr"));
    let p = t.parameters();
    assert!(p["properties"]["action"].is_object());
    assert!(p["properties"]["at_seconds"].is_object());
    assert!(p["properties"]["every_seconds"].is_object());
    assert!(p["properties"]["cron_expr"].is_object());
}

// ===========================================================================
// WebSearchConfig: Default + clone
// ===========================================================================

#[test]
fn test_web_search_config_clone() {
    let c = WebSearchConfig {
        brave_api_key: Some("k".to_string()),
        brave_max_results: 7,
        brave_enabled: true,
        duckduckgo_max_results: 6,
        duckduckgo_enabled: false,
        perplexity_api_key: Some("p".to_string()),
        perplexity_max_results: 8,
        perplexity_enabled: true,
    };
    let cloned = c.clone();
    assert_eq!(cloned.brave_max_results, 7);
    assert!(!cloned.duckduckgo_enabled);
    assert!(cloned.perplexity_enabled);
}

// ===========================================================================
// SpawnConfig: Debug and clone
// ===========================================================================

#[test]
fn test_spawn_config_clone() {
    let c = SpawnConfig {
        default_model: "model-x".to_string(),
        max_concurrent: 9,
        max_depth: 1,
    };
    let cloned = c.clone();
    assert_eq!(cloned.default_model, "model-x");
    assert_eq!(cloned.max_concurrent, 9);
    assert_eq!(cloned.max_depth, 1);
}

// ===========================================================================
// BootstrapTool: parameters, default constructor
// ===========================================================================

#[test]
fn test_bootstrap_tool_parameters_required_confirmed() {
    let t = BootstrapTool::new("/tmp");
    let p = t.parameters();
    assert!(p["properties"]["confirmed"]["type"] == "boolean");
    let req = p["required"].as_array().unwrap();
    assert!(req.iter().any(|v| v == "confirmed"));
}

// ===========================================================================
// WebSearchTool: providers configured but api_key empty string (Some("") is treated as None)
// ===========================================================================

#[tokio::test]
async fn test_web_search_tool_brave_empty_key_falls_through() {
    let cfg = WebSearchConfig {
        brave_enabled: true,
        brave_api_key: Some("".to_string()), // empty key
        duckduckgo_enabled: true,
        ..Default::default()
    };
    let _t = WebSearchTool::new(cfg); // constructed to pin the cfg-driven branch under test
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    // Brave enabled but key empty -> falls through to DuckDuckGo (would attempt network).
    // We don't run the live request, but we can verify it doesn't go down the
    // "no provider" path.
    // Instead, configure with no duckduckgo to force the empty-key branch.
    let cfg2 = WebSearchConfig {
        brave_enabled: true,
        brave_api_key: Some("".to_string()),
        duckduckgo_enabled: false,
        perplexity_enabled: false,
        ..Default::default()
    };
    let t2 = WebSearchTool::new(cfg2);
    let r = t2.execute(r#"{"query": "anything"}"#, &ctx).await;
    assert!(r.is_err());
    // Empty key treated like None: returns "Brave API key not configured"
    assert!(r.unwrap_err().contains("Brave API key not configured"));
}

#[tokio::test]
async fn test_web_search_tool_perplexity_empty_key() {
    let cfg = WebSearchConfig {
        brave_enabled: false,
        duckduckgo_enabled: false,
        perplexity_enabled: true,
        perplexity_api_key: Some("".to_string()),
        ..Default::default()
    };
    let t = WebSearchTool::new(cfg);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = t.execute(r#"{"query": "x"}"#, &ctx).await;
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("Perplexity API key not configured"));
}

// ===========================================================================
// ExecTool: no "command" returns Err
// ===========================================================================

#[tokio::test]
async fn test_exec_tool_no_command_field_returns_err() {
    let t = ExecTool::new("/tmp", false);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = t.execute(r#"{"cwd": "/tmp"}"#, &ctx).await;
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("Missing 'command'"));
}

// ===========================================================================
// AsyncExecTool: missing command
// ===========================================================================

#[tokio::test]
async fn test_async_exec_tool_no_command_returns_err() {
    let t = AsyncExecTool::new("/tmp", false);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = t.execute(r#"{"working_dir": "/tmp"}"#, &ctx).await;
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("Missing 'command'"));
}

// ===========================================================================
// I2CTool / SPITool action handling on Linux (only triggers Linux branches
// when actually on Linux; on other platforms they return Err)
// ===========================================================================

#[tokio::test]
async fn test_i2c_tool_with_confirm_write() {
    let t = I2CTool::default();
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    // BUG-13 接线后走真实实现：write 缺 bus = 确定性诚实报错（校验先于
    // 真实 I/O，与硬件在否无关）；非 Linux 平台闸先挡。
    let r = t
        .execute(
            r#"{"action": "write", "address": 56, "confirm": true}"#,
            &ctx,
        )
        .await;
    if cfg!(target_os = "linux") {
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("bus is required"));
    } else {
        assert!(r.is_err());
    }
}

#[tokio::test]
async fn test_spi_tool_with_confirm_transfer() {
    let t = SPITool;
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    // BUG-13 接线后走真实实现：device 必须是 "X.Y" 数字形态（完整路径
    // /dev/spidev0.0 = 确定性诚实报错，与硬件在否无关）。
    let r = t
        .execute(
            r#"{"action": "transfer", "device": "/dev/spidev0.0", "confirm": true}"#,
            &ctx,
        )
        .await;
    if cfg!(target_os = "linux") {
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("invalid device identifier"));
    } else {
        assert!(r.is_err());
    }
}

#[tokio::test]
async fn test_i2c_tool_unknown_action_on_linux() {
    let t = I2CTool::default();
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = t.execute(r#"{"action": "bogus"}"#, &ctx).await;
    if cfg!(target_os = "linux") {
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("unknown action"));
    } else {
        assert!(r.is_err());
    }
}

#[tokio::test]
async fn test_spi_tool_unknown_action_on_linux() {
    let t = SPITool;
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = t.execute(r#"{"action": "bogus"}"#, &ctx).await;
    if cfg!(target_os = "linux") {
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("unknown action"));
    } else {
        assert!(r.is_err());
    }
}

#[tokio::test]
async fn test_i2c_tool_write_without_confirm() {
    let t = I2CTool::default();
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    // 地址用白名单内的 0x38（同上：5=0x05 属保留段，后会被策略先拒）
    let r = t
        .execute(r#"{"action": "write", "address": 56}"#, &ctx)
        .await;
    if cfg!(target_os = "linux") {
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("confirm: true"));
    } else {
        assert!(r.is_err());
    }
}

#[tokio::test]
async fn test_spi_tool_transfer_without_confirm() {
    let t = SPITool;
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = t
        .execute(
            r#"{"action": "transfer", "device": "/dev/spidev0.0"}"#,
            &ctx,
        )
        .await;
    if cfg!(target_os = "linux") {
        assert!(r.is_err());
        assert!(r.unwrap_err().contains("confirm: true"));
    } else {
        assert!(r.is_err());
    }
}

// ===========================================================================
// register_extended_tools: complete param matrix
// ===========================================================================

#[test]
fn test_register_extended_tools_all_three_provided() {
    let tools = register_extended_tools(
        Some(WebSearchConfig::default()),
        Some(ClusterRpcConfig::default()),
        Some(SpawnConfig {
            default_model: "m".to_string(),
            max_concurrent: 2,
            max_depth: 1,
        }),
    );
    assert!(tools.contains_key("web_search"));
    assert!(tools.contains_key("cluster_rpc"));
    assert!(tools.contains_key("spawn"));
    assert!(tools.contains_key("web_fetch"));
}

// ===========================================================================
// MessageTool: 纯提取语义（2026-12-07 接线批——callback 机制随死字段清理
// 退役；投递上下文与三连在 loop 侧接线点，工具本体零投递零状态）
// ===========================================================================

#[tokio::test]
async fn test_message_tool_callback_called_with_non_rpc_channel() {
    let tool = MessageTool::new();
    let ctx = RequestContext::new("discord", "ch-1", "u", "s");
    let r = tool.execute(r#"{"content": "hello"}"#, &ctx).await.unwrap();
    // BUG-20261210-009：结果 = 投递确认前缀 + content（接线点剥前缀取
    // 投递内容）；无 RPC 前缀、无 callback 面。
    assert_eq!(r, format!("{}hello", MID_REPLY_RESULT_PREFIX));
    // rpc 通道同形态（前缀只在 finish_message 响应路径由通道侧消费）。
    let mut rpc_ctx = RequestContext::new("rpc", "ch-1", "u", "s");
    rpc_ctx.correlation_id = Some("corr-x".to_string());
    let r2 = tool
        .execute(r#"{"content": "hello"}"#, &rpc_ctx)
        .await
        .unwrap();
    assert_eq!(r2, format!("{}hello", MID_REPLY_RESULT_PREFIX));
    assert!(!r2.contains("[rpc:"));
}

// ===========================================================================
// ClusterRpcTool: empty target_node error path (missing required field)
// ===========================================================================

#[tokio::test]
async fn test_cluster_rpc_tool_with_only_message_no_target() {
    let cfg = ClusterRpcConfig {
        local_node_id: "self".to_string(),
        timeout_secs: 60,
        local_rpc_port: 21949,
    };
    let tool = ClusterRpcTool::new(cfg);
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool.execute(r#"{"message": "hello"}"#, &ctx).await;
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("Missing 'target_node'"));
}

// ===========================================================================
// Extract edge cases
// ===========================================================================

#[test]
fn test_extract_path_with_array_value_returns_err() {
    // path field is an array, not string -> falls to "Missing 'path'" path
    let r = extract_path(r#"{"path": [1, 2, 3]}"#);
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("Missing 'path'"));
}

#[test]
fn test_extract_path_with_non_string_path() {
    let r = extract_path(r#"{"path": 42}"#);
    assert!(r.is_err());
}

#[test]
fn test_extract_path_and_content_with_non_string_content() {
    let r = extract_path_and_content(r#"{"path": "/a", "content": 5}"#);
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("Missing 'content'"));
}

#[test]
fn test_extract_edit_args_with_non_string_path() {
    let r = extract_edit_args(r#"{"path": 1, "old_text": "a", "new_text": "b"}"#);
    assert!(r.is_err());
}

// ===========================================================================
// ClusterRpcTool set_rpc_call_fn wired to a failing future
// ===========================================================================

#[tokio::test]
async fn test_cluster_rpc_tool_rpc_fn_returns_err() {
    let cfg = ClusterRpcConfig {
        local_node_id: "self".to_string(),
        timeout_secs: 60,
        local_rpc_port: 21949,
    };
    let mut tool = ClusterRpcTool::new(cfg);
    tool.set_rpc_call_fn(Arc::new(|_n, _a, _p| {
        Box::pin(async { Err("network unreachable".to_string()) })
    }));
    let ctx = RequestContext::new("web", "c1", "u1", "s1");
    let r = tool
        .execute(r#"{"target_node": "other", "message": "hi"}"#, &ctx)
        .await;
    assert!(r.is_err());
    assert!(r.unwrap_err().contains("network unreachable"));
}

// ===========================================================================
// ClusterRpcTool: parameters with empty local_node_id (no self_id_note)
// ===========================================================================

#[test]
fn test_cluster_rpc_params_empty_local_node_id_omits_note() {
    let cfg = ClusterRpcConfig {
        local_node_id: String::new(),
        timeout_secs: 60,
        local_rpc_port: 21949,
    };
    let tool = ClusterRpcTool::new(cfg);
    let p = tool.parameters();
    let desc = p["properties"]["target"]["description"].as_str().unwrap();
    assert!(!desc.contains("your own node_id"));
    assert!(desc.starts_with("Target bot ID"));
}

// ===========================================================================
// ForgeToolExecutor: unknown tool returns Err
// ===========================================================================

#[cfg(feature = "forge")]
#[tokio::test]
async fn test_forge_bridge_unknown_tool_name_returns_err() {
    // Manually wire a ForgeBridgeTool for an unknown name via register_shared_tools
    // and then call it (no such tool will be in the result, so we use a different approach).
    let executor = make_forge_executor();
    let result = executor
        .execute("forge_nonexistent", &serde_json::Value::Null)
        .await;
    assert!(!result.success);
    assert!(result.content.contains("Unknown forge tool"));
}

// ===========================================================================
// CronTool continue_session
// ===========================================================================

#[tokio::test]
async fn test_cron_create_continue_session_uses_ext() {
    use crate::context::RequestContext;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = Arc::new(std::sync::Mutex::new(
        nemesis_cron::service::CronService::new(&path),
    ));
    let t = CronTool::new(Arc::clone(&svc));

    let ctx = RequestContext {
        channel: "web".to_string(),
        chat_id: "chat9".to_string(),
        user: "u".to_string(),
        session_key: "agent:convo-42".to_string(),
        root_session_key: "agent:convo-42".to_string(),
        correlation_id: None,
        async_callback: None,
        tool_path_base: None,
        approval_ref: None,
        secrets: std::sync::Arc::new(Vec::new()),
        tool_images: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        log_session_key: None,
    };

    // continue_session=true → job payload carries the CALLER's session_key.
    let out = t
        .execute(
            r#"{"action":"create","name":"cont","schedule":"every:60s","content":"check in","deliver":false,"continue_session":true}"#,
            &ctx,
        )
        .await
        .unwrap();
    assert!(out.contains("continues this session"), "out: {out}");
    {
        let jobs = svc.lock().unwrap().list_jobs(true);
        let j = jobs.iter().find(|j| j.name == "cont").expect("job created");
        assert_eq!(
            j.payload.session_key.as_deref(),
            Some("agent:convo-42"),
            "session_key from calling context"
        );
        assert!(!j.payload.deliver);
    }

    // continue_session absent/false → legacy add_job path, session_key None.
    let out2 = t
        .execute(
            r#"{"action":"create","name":"fresh","schedule":"every:60s","content":"ping","deliver":false}"#,
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out2.contains("continues this session"));
    {
        let jobs = svc.lock().unwrap().list_jobs(true);
        let j = jobs.iter().find(|j| j.name == "fresh").expect("job2");
        assert_eq!(j.payload.session_key, None, "default stays fresh-session");
    }
}

/// continue_session + max_rounds — the budget lands in the job
/// payload (explicit tier, default 10 when omitted, ignored when not
/// continuing the session).
#[tokio::test]
async fn test_cron_create_continue_session_max_rounds() {
    use crate::context::RequestContext;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = Arc::new(std::sync::Mutex::new(
        nemesis_cron::service::CronService::new(&path),
    ));
    let t = CronTool::new(Arc::clone(&svc));

    let ctx = RequestContext {
        channel: "web".to_string(),
        chat_id: "chat9".to_string(),
        user: "u".to_string(),
        session_key: "agent:convo-b".to_string(),
        root_session_key: "agent:convo-b".to_string(),
        correlation_id: None,
        async_callback: None,
        tool_path_base: None,
        approval_ref: None,
        secrets: std::sync::Arc::new(Vec::new()),
        tool_images: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        log_session_key: None,
    };

    // Explicit tier → payload carries it.
    t.execute(
        r#"{"action":"create","name":"b5","schedule":"every:60s","content":"c","deliver":false,"continue_session":true,"max_rounds":5}"#,
        &ctx,
    )
    .await
    .unwrap();
    // Omitted → schema default 10.
    t.execute(
        r#"{"action":"create","name":"bdef","schedule":"every:60s","content":"c","deliver":false,"continue_session":true}"#,
        &ctx,
    )
    .await
    .unwrap();
    // continue_session=false → budget ignored (fresh-session path has no
    // per-fire budget).
    t.execute(
        r#"{"action":"create","name":"bnone","schedule":"every:60s","content":"c","deliver":false,"max_rounds":20}"#,
        &ctx,
    )
    .await
    .unwrap();

    let jobs = svc.lock().unwrap().list_jobs(true);
    let by_name = |n: &str| {
        jobs.iter()
            .find(|j| j.name == n)
            .unwrap_or_else(|| panic!("{n}"))
    };
    assert_eq!(by_name("b5").payload.max_rounds, Some(5), "explicit tier");
    assert_eq!(
        by_name("bdef").payload.max_rounds,
        Some(10),
        "default tier when omitted"
    );
    assert_eq!(
        by_name("bnone").payload.max_rounds,
        None,
        "budget ignored without continue_session"
    );
}

// ===========================================================================
// (half): Codex tool registration gate
// ===========================================================================

#[test]
fn test_codex_tool_not_registered_default() {
    use crate::loop_tools::SharedToolConfig;
    let tools = crate::loop_tools::register_shared_tools(&SharedToolConfig::default());
    assert!(
        !tools.contains_key("codex_delegate"),
        "default (disabled) config must not register codex_delegate"
    );
    // Enabled but CLI absent (this test host) → still not registered.
    let mut cfg = SharedToolConfig::default();
    cfg.codex_tool_enabled = true;
    let tools2 = crate::loop_tools::register_shared_tools(&cfg);
    if crate::loop_tools::codex_tool::find_codex_cli().is_none() {
        assert!(!tools2.contains_key("codex_delegate"));
    }
}
