//! B70（MCP 工具目录变更刷新）真子进程 reconcile 实机测试。
//!
//! 全链：Go mcp-test-server 真子进程 + 动态工具文件（env
//! MCP_TEST_TOOLS_FILE，一行一个名字，**每次 tools/list 重读**）+ 静态工具
//! notify_list_changed（调用时 server 先打 list_changed 通知行再回真响应）
//! → bridge execute 驱动 client 置 stale 旗 → manager 记账 →
//! check_mcp_reload 消费 → 同连接刷新（在册连接上重拉目录，server 进程
//! **不重启**——启动计数文件钉死）→ 目录确有变化才摘旧挂新 → 新工具落册。
//!
//! 环境依赖：Go 服务器二进制缺失 = SKIP（机器依赖测试惯例）；二进制
//! 过旧（不含 notify_list_changed / 每次重读动态工具 / 启动计数）= 诚实
//! SKIP 注记。重建：`cd test-tools/mcp/server && go build -o
//! mcp-test-server.exe .`

use super::*;
use crate::test_support::capture_logs;
use async_trait::async_trait;

// ---------- 本地 mock（与 s9_tests 同构，模块私有不可共享） ----------

struct MockLlmProvider;

#[async_trait]
impl LlmProvider for MockLlmProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: String::new(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

fn b70_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec![],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn go_server_path() -> Option<std::path::PathBuf> {
    let candidates = [
        std::path::PathBuf::from("../../test-tools/mcp/server/mcp-test-server.exe"),
        std::path::PathBuf::from("../../test-tools/mcp/server/mcp-test-server"),
    ];
    candidates.into_iter().find(|p| p.exists())
}

/// server 进程启动计数（env MCP_TEST_STARTS_FILE，每次进程启动追加一行；
/// 二进制过旧不写该文件 = 0）。
fn start_count(starts_file: &std::path::Path) -> usize {
    std::fs::read_to_string(starts_file)
        .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}

/// 全链：v1 工具文件（无 ping）挂载 → notify_list_changed bridge execute
/// 驱动通知旗 → 写 v2（加 ping）→ check_mcp_reload 同连接刷新 → ping
/// 落册（server 进程零重启）→ 再一轮对账幂等（无 ghost/无 changed/无
/// stale 残留）。
#[tokio::test(flavor = "multi_thread")]
async fn b70_runtime_list_changed_triggers_remount_with_new_tools() {
    let _logs = capture_logs();

    // 环境探测：Go 二进制缺失 → SKIP。
    let exe = match go_server_path() {
        Some(p) => p.canonicalize().unwrap_or(p),
        None => {
            eprintln!("Skipping b70: Go mcp-test-server binary not built");
            return;
        }
    };

    // 工具文件 v1：动态集为空（只有注释行）。
    let dir = tempfile::tempdir().unwrap();
    let tools_file = dir.path().join("tools.txt");
    std::fs::write(&tools_file, "# v1: no dynamic tools\n").unwrap();
    let starts_file = dir.path().join("starts.txt");

    // config.mcp.json：真子进程 + env 指向工具文件 / 启动计数文件。
    // 指纹含 env → 测试全程不重写 config → 无 changed 分支，纯 B70 路径。
    let cfg = dir.path().join("config.mcp.json");
    let config_json = serde_json::json!({
        "enabled": true,
        "timeout": 15,
        "servers": [{
            "name": "test",
            "command": exe.to_string_lossy(),
            "args": [],
            "timeout_secs": 15,
            "env": [
                format!(
                    "MCP_TEST_TOOLS_FILE={}",
                    tools_file.canonicalize().unwrap().to_string_lossy()
                ),
                format!("MCP_TEST_STARTS_FILE={}", starts_file.display())
            ]
        }]
    });
    std::fs::write(&cfg, config_json.to_string()).unwrap();

    // 挂载（真子进程 discover + initialize + tools/list）。
    let mut agent_loop = AgentLoop::new(Box::new(MockLlmProvider), b70_config());
    agent_loop.enable_mcp_reload(cfg.clone());

    let snapshot_names = || -> Vec<String> {
        agent_loop
            .mcp_tool_snapshot()
            .read()
            .iter()
            .map(|e| e.name.clone())
            .collect()
    };
    let names = snapshot_names();
    let has_notify = names.iter().any(|n| n == "mcp_test_notify_list_changed");
    if !has_notify {
        // 旧二进制守卫：不含 notify_list_changed 静态工具（或动态装载
        // 未实现）→ 诚实 SKIP（eprintln 注记，非失败）。
        eprintln!(
            "Skipping b70: mcp-test-server binary predates notify_list_changed/dynamic tools support (snapshot: {names:?})"
        );
        return;
    }
    // 构建特征守卫：描述带「每次 tools/list 重读」标记 = 支持同连接刷新
    // （过旧二进制启动时读一次工具文件，原地刷新拿不到新目录）。
    let notify_desc = agent_loop
        .mcp_tool_snapshot()
        .read()
        .iter()
        .find(|e| e.name == "mcp_test_notify_list_changed")
        .map(|e| e.description.clone())
        .unwrap_or_default();
    let starts = start_count(&starts_file);
    if !notify_desc.contains("re-read on every tools/list") || starts != 1 {
        eprintln!(
            "Skipping b70: mcp-test-server binary predates in-place refresh support (starts={starts}, desc={notify_desc:?}); rebuild it: cd test-tools/mcp/server && go build -o mcp-test-server.exe ."
        );
        return;
    }
    assert!(
        !names.iter().any(|n| n == "mcp_test_ping"),
        "v1 工具文件无 ping，落册名单不得含 mcp_test_ping，实际 {names:?}"
    );

    // bridge execute：server 先打 list_changed 通知再回响应 → transport
    // 置旗 → send_request_raw 出口传播 → client 置 stale 旗 →（manager
    // 记账点在 discover_tools，挂载期已记）。
    let tool = agent_loop
        .tools
        .read()
        .get("mcp_test_notify_list_changed")
        .cloned()
        .expect("bridge tool must be in registry");
    let ctx = RequestContext::new("web", "chat1", "user1", "sess1");
    let out = tool.execute("{}", &ctx).await;
    assert!(
        out.is_ok(),
        "notify_list_changed bridge execute failed: {:?}",
        out.err()
    );

    // 同连接刷新：写 v2（加 ping）→ check_mcp_reload 消费 stale 旗 →
    // refresh_tools 在在册连接上重拉（读 v2）→ 目录变了才摘旧挂新；
    // server 进程不重启（启动计数不变）。
    std::fs::write(&tools_file, "# v2\nping\n").unwrap();
    agent_loop.check_mcp_reload();

    let names = snapshot_names();
    assert!(
        names.iter().any(|n| n == "mcp_test_ping"),
        "同连接刷新后 ping 必须落册，实际 {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "mcp_test_notify_list_changed"),
        "静态工具刷新后仍在册，实际 {names:?}"
    );
    assert_eq!(
        start_count(&starts_file),
        1,
        "同连接刷新不得重启 server 进程"
    );

    // 一次性：旗标已消费 → 再一轮对账无目标（幂等，不炸不改清单）。
    agent_loop.check_mcp_reload();
    let names_after = snapshot_names();
    assert_eq!(names, names_after, "无残留信号的再对账不得改动清单");
    assert_eq!(start_count(&starts_file), 1, "空对账不得重启 server 进程");
}
