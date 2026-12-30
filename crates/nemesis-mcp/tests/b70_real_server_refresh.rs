//! B70 实机集成（2026-12-30 批次，PLAN `2026-12-30_r14缺口批次执行计划.md`
//! 门禁 5「B70 mcp-serve 场景」）：真 Go MCP server
//! （`test-tools/mcp/server/mcp-test-server.exe`）stdio 连接下，工具目录
//! 变更刷新的**真进程面**验证。
//!
//! 单测（client/tests.rs `b70_*` + stdio_transport/tests.rs 旗面）已钉逻辑面
//! （mock transport）；本文件补 mock 盖不住的进程事实——server 子进程被杀
//! 后同 client 恢复链（respawn + 重握手 + 目录刷新）在真管道上成立，且新
//! 进程读到**新目录**。配置未变、连接未死的运行期目录变更走同连接刷新
//! （`McpManager::refresh_tools`，进程面见 `tests/b70_inplace_refresh.rs`）。
//!
//! 场景支撑件（Go server 侧，2026-12-30 同批加入）：
//! - `MCP_TEST_TOOLS_FILE`：动态工具清单（一行一名），**每次 tools/list
//!   重读**——活连接上改文件即得新目录（真 server 报 list_changed 的同款
//!   效果），重启后的新进程同样读到改过的文件；
//! - `MCP_TEST_STARTS_FILE`：每次进程启动追加一行（启动计数）；
//! - `notify_list_changed` 工具：真响应**之前**先吐
//!   `notifications/tools/list_changed` 通知行。
//!
//! `#[ignore]`：真进程 spawn（exe 缺席 = 诚实 SKIP，fixture 纪律同
//! nemesis-plugins-wasm）。手动跑：
//! `cargo test -p nemesis-mcp b70_real -- --ignored --nocapture`

use std::path::PathBuf;
use std::time::Duration;

use nemesis_mcp::client::{Client, McpClient};
use nemesis_mcp::types::ServerConfig;

fn server_exe() -> Option<PathBuf> {
    // exe 相对仓库根定位（cargo test cwd = crate 根）。
    let p = PathBuf::from("../../test-tools/mcp/server/mcp-test-server.exe");
    if p.is_file() {
        Some(p.canonicalize().expect("canonicalize server exe"))
    } else {
        None
    }
}

fn unique_tag(name: &str) -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    format!(
        "b70real_{}_{}_{}",
        name,
        std::process::id(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

fn tools_file(tag: &str, names: &[&str]) -> PathBuf {
    let dir = std::env::temp_dir().join(tag);
    std::fs::create_dir_all(&dir).expect("mkdir tools dir");
    let f = dir.join("tools.txt");
    std::fs::write(&f, names.join("\n")).expect("write tools file");
    f
}

/// 杀本测试进程 spawn 的 server 子进程：按 `ParentProcessId = 当前测试
/// 进程 PID` 精确匹配（env 变量不出现在命令行，命令行匹配不可用；父 PID
/// 天然限定到本测试实例，不误伤其他进程；纪律：禁 //IM 全名杀）。
fn kill_server_children() -> usize {
    let my_pid = std::process::id();
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            &format!(
                "Get-CimInstance Win32_Process -Filter \"Name='mcp-test-server.exe' \
                 AND ParentProcessId={my_pid}\" | Select-Object ProcessId \
                 | ConvertTo-Json -Compress"
            ),
        ])
        .output()
        .expect("powershell query");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    // ConvertTo-Json 单对象非数组——统一包一层数组解析。
    let wrapped = if text.trim_start().starts_with('[') {
        text.clone()
    } else {
        format!("[{}]", text.trim())
    };
    let mut killed = 0usize;
    if let Ok(vals) = serde_json::from_str::<serde_json::Value>(&wrapped)
        && let Some(arr) = vals.as_array()
    {
        for v in arr {
            let pid = v.get("ProcessId").and_then(|p| p.as_u64()).unwrap_or(0);
            if pid > 0 {
                let _ = std::process::Command::new("taskkill")
                    .args(["/F", "/PID", &pid.to_string()])
                    .output();
                killed += 1;
            }
        }
    }
    killed
}

fn stdio_config(tools_file: &std::path::Path) -> ServerConfig {
    ServerConfig {
        name: "b70real".to_string(),
        transport_type: "stdio".to_string(),
        command: server_exe()
            .expect("server exe present")
            .to_string_lossy()
            .to_string(),
        env: vec![format!("MCP_TEST_TOOLS_FILE={}", tools_file.display())],
        timeout_secs: 30,
        ..Default::default()
    }
}

fn tool_names(tools: &[nemesis_mcp::types::McpTool]) -> Vec<String> {
    tools.iter().map(|t| t.name.clone()).collect()
}

/// 场景 A（B70 触发①真进程面）：v1 目录（dyn_a）→ 杀 server 子进程 →
/// 文件改 v2（dyn_b）→ 同 client 再 list_tools → 传输死亡恢复臂
/// （respawn + 重握手 + 触发①置旗）→ 原请求重试返回**新目录**。
#[tokio::test]
#[ignore = "B70 实机：真 Go server 进程面（exe 缺席 SKIP）——手动跑，非 CI 门禁"]
async fn b70_real_restart_reconnects_with_new_catalog() {
    let Some(_exe) = server_exe() else {
        eprintln!("SKIP: mcp-test-server.exe 未构建（cargo 无 Go 工具链责任）");
        return;
    };
    let tag = unique_tag("restart");
    let f = tools_file(&tag, &["dyn_a"]);
    let mut client = McpClient::from_server_config(&stdio_config(&f)).expect("client builds");
    client.initialize().await.expect("handshake v1");

    let v1 = tool_names(&client.list_tools().await.expect("list v1"));
    assert!(
        v1.iter().any(|n| n == "dyn_a"),
        "v1 目录应含 dyn_a，实际 {v1:?}"
    );

    // 杀子进程（父 PID 精确匹配）→ 改目录文件 → 同 client 重拉。
    let killed = kill_server_children();
    assert_eq!(killed, 1, "应精确杀到本测试 spawn 的 1 个 server 实例");
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(&f, "dyn_b").expect("rewrite tools file to v2");

    let v2 = tool_names(&client.list_tools().await.expect("list after restart"));
    assert!(
        v2.iter().any(|n| n == "dyn_b"),
        "重启后应读到 v2 目录（dyn_b），实际 {v2:?}"
    );
    assert!(
        !v2.iter().any(|n| n == "dyn_a"),
        "v2 目录不应再含 dyn_a（新进程新文件），实际 {v2:?}"
    );

    let _ = client.close().await;
    let _ = std::fs::remove_dir_all(f.parent().expect("dir"));
}

/// 场景 B（B70 触发②真进程面）：`notify_list_changed` 工具在真响应**之前**
/// 先吐 `notifications/tools/list_changed`——通知与响应混行到达，读循环
/// 扫到通知置旗、响应照常返回（client 存活不串帧）；随后目录照常可拉。
#[tokio::test]
#[ignore = "B70 实机：真 Go server 进程面（exe 缺席 SKIP）——手动跑，非 CI 门禁"]
async fn b70_real_list_changed_notification_before_response() {
    let Some(_exe) = server_exe() else {
        eprintln!("SKIP: mcp-test-server.exe 未构建（cargo 无 Go 工具链责任）");
        return;
    };
    let tag = unique_tag("notify");
    let f = tools_file(&tag, &[]);
    let mut client = McpClient::from_server_config(&stdio_config(&f)).expect("client builds");
    client.initialize().await.expect("handshake");

    let result = client
        .call_tool("notify_list_changed", serde_json::json!({}))
        .await
        .expect("notify_list_changed 响应不被前置通知干扰");
    let text = result
        .content
        .iter()
        .filter_map(|c| c.text.as_deref())
        .collect::<Vec<_>>()
        .join("");
    assert!(
        text.contains("list_changed notification sent"),
        "工具回执应含确认文本，实际 {text:?}"
    );

    // 通知消费后 client 状态不坏：目录照常可拉（内置 echo 工具仍在）。
    let tools = tool_names(&client.list_tools().await.expect("list after notify"));
    assert!(
        !tools.is_empty(),
        "通知消费后目录拉取应正常（client 未串帧）"
    );

    let _ = client.close().await;
    let _ = std::fs::remove_dir_all(f.parent().expect("dir"));
}
