//! B70 同连接刷新（in-place refresh）集成面：python 假 MCP server（行分隔
//! JSON-RPC over stdio）真进程驱动 `McpManager::{discover_tools,
//! refresh_tools}` 与 client 触发③（unknown-tool 错误）。
//!
//! 背景：运行期目录变更信号的旧处置 = 摘除在册工具后**重启 server 进程**
//! 全新发现——有状态 server 的会话态、独占资源型 server 的单实例锁、启动
//! 即发 list_changed 的 server 的重启风暴面全被这一下放大；且刷新失败时
//! 在册工具已被摘空（模型侧工具凭空消失）。
//!
//! 修复后契约（本文件钉死）：
//! - `refresh_tools` 在**在册连接**上重拉目录：server 进程零重启、client
//!   句柄同一；
//! - 刷新失败 = 诚实 Err，在册连接句柄登记不动，server 恢复后**同一句柄**
//!   续用；
//! - 同名 server 全新发现失败不得顶掉在册旧 client 的旗标登记（死旗标）。
//!
//! 夹具 = `test-tools/mcp/fake/inplace_server.py`（编译期 include_str!，
//! 与 agent crate 的 loop 级用例同一份）。依赖外部 python → trivial 探针，
//! 缺席诚实 SKIP（同 manager_discovery_failures 惯例）。全部 tokio 异步
//! 用例 + 自备临时目录（无固定端口；nextest 一测一进程纪律：真子进程
//! spawn 只住异步用例）。

use std::sync::Arc;

use nemesis_mcp::adapter::Tool;
use nemesis_mcp::manager::McpManager;
use nemesis_mcp::types::ServerConfig;

/// 假 MCP server（argv = `<catalog> <starts> <die>`；目录每次 tools/list
/// 重读；die 在场 = 起不来 / 请求到达即退出）。
const FAKE_SERVER: &str = include_str!("../../../test-tools/mcp/fake/inplace_server.py");

/// trivial 探针找 python（仓库纪律：依赖外部工具先实跑探测，缺席诚实 SKIP）。
fn python_command() -> Option<String> {
    for cand in ["python", "python3"] {
        let ok = std::process::Command::new(cand)
            .arg("--version")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            return Some(cand.to_string());
        }
    }
    None
}

struct Fixture {
    dir: tempfile::TempDir,
    server: ServerConfig,
    catalog: std::path::PathBuf,
    starts: std::path::PathBuf,
    die: std::path::PathBuf,
}

impl Fixture {
    fn new(py: &str, catalog: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake_inplace_server.py");
        std::fs::write(&script, FAKE_SERVER).unwrap();
        let catalog_path = dir.path().join("catalog.txt");
        let starts = dir.path().join("starts.txt");
        let die = dir.path().join("die.flag");
        std::fs::write(&catalog_path, catalog).unwrap();

        let server = ServerConfig {
            name: "alpha".to_string(),
            transport_type: "stdio".to_string(),
            command: py.to_string(),
            args: vec![
                script.display().to_string(),
                catalog_path.display().to_string(),
                starts.display().to_string(),
                die.display().to_string(),
            ],
            timeout_secs: 10,
            ..Default::default()
        };
        Self {
            dir,
            server,
            catalog: catalog_path,
            starts,
            die,
        }
    }

    fn set_catalog(&self, catalog: &str) {
        std::fs::write(&self.catalog, catalog).unwrap();
    }

    fn start_count(&self) -> usize {
        std::fs::read_to_string(&self.starts)
            .map(|s| s.lines().filter(|l| !l.trim().is_empty()).count())
            .unwrap_or(0)
    }
}

fn names(tools: &[Box<dyn Tool>]) -> Vec<String> {
    tools.iter().map(|t| t.definition().name.clone()).collect()
}

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v
}

fn tool_by_name<'a>(tools: &'a [Box<dyn Tool>], name: &str) -> &'a dyn Tool {
    tools
        .iter()
        .find(|t| t.definition().name == name)
        .unwrap_or_else(|| panic!("工具 {name} 不在目录: {:?}", names(tools)))
        .as_ref()
}

/// 触发③ → 同连接刷新：目录换版后调已下线工具 → unknown-tool 错误置旗
/// → `refresh_tools` 拿到新目录，**server 进程零重启**、client 句柄同一。
#[tokio::test]
async fn b70_unknown_tool_signal_refreshes_catalog_in_place_without_restart() {
    let Some(py) = python_command() else {
        eprintln!("SKIP: python/python3 不在 PATH —— 同连接刷新回归需要假 MCP server 进程");
        return;
    };
    let fx = Fixture::new(&py, "echo\ngone\n");
    let mgr = McpManager::new(fx.dir.path().join("config.mcp.json"));

    let mounted = mgr.discover_tools(&fx.server).await.unwrap();
    assert_eq!(
        sorted(names(&mounted)),
        ["mcp_alpha_echo", "mcp_alpha_gone"]
    );
    let handle = mgr
        .mounted_client("alpha")
        .expect("目录非空 = 在册连接句柄");
    assert_eq!(fx.start_count(), 1);

    // 目录换版（gone 下线、ping 上线）——server 未重启、未发 list_changed。
    fx.set_catalog("# v2\necho\nping\n");

    // 在册旧适配器调已下线工具：server 回 unknown-tool 错误（触发③）。
    let gone = tool_by_name(&mounted, "mcp_alpha_gone");
    let r = gone.execute(serde_json::json!({})).await;
    assert!(r.is_error, "已下线工具调用应失败，实际 {r:?}");
    assert_eq!(
        mgr.take_runtime_stale_servers(),
        vec!["alpha".to_string()],
        "unknown-tool 错误应置目录陈旧旗标"
    );

    let fresh = mgr.refresh_tools(&fx.server).await.unwrap();
    assert_eq!(sorted(names(&fresh)), ["mcp_alpha_echo", "mcp_alpha_ping"]);
    assert_eq!(fx.start_count(), 1, "同连接刷新不得重启 server 进程");
    let after = mgr.mounted_client("alpha").expect("刷新后句柄仍在册");
    assert!(
        Arc::ptr_eq(&handle, &after),
        "刷新前后应为同一 client 句柄（同一连接）"
    );
    let ping = tool_by_name(&fresh, "mcp_alpha_ping");
    let r = ping.execute(serde_json::json!({})).await;
    assert!(!r.is_error, "新上线工具应可调，实际 {r:?}");
    assert!(
        r.content.contains("pong:ping"),
        "新工具回执应为 pong:ping，实际 {:?}",
        r.content
    );

    // 目录清空 → 刷新返回空、句柄登记同步摘除（此后无适配器持连接）。
    fx.set_catalog("# emptied\n");
    let fresh = mgr.refresh_tools(&fx.server).await.unwrap();
    assert!(fresh.is_empty(), "空目录应得空适配器表");
    assert!(
        mgr.mounted_client("alpha").is_none(),
        "空目录后句柄登记应摘除"
    );
}

/// 刷新失败保留在册句柄：server 会话中途退出且起不来 → 工具调用失败 →
/// `refresh_tools` 诚实 Err、句柄登记不动；server 恢复后**同一句柄**重拉
/// 到新目录。
#[tokio::test]
async fn b70_refresh_failure_keeps_mounted_handle_then_recovers() {
    let Some(py) = python_command() else {
        eprintln!("SKIP: python/python3 不在 PATH —— 同连接刷新回归需要假 MCP server 进程");
        return;
    };
    let fx = Fixture::new(&py, "echo\n");
    let mgr = McpManager::new(fx.dir.path().join("config.mcp.json"));

    let mounted = mgr.discover_tools(&fx.server).await.unwrap();
    assert_eq!(names(&mounted), ["mcp_alpha_echo"]);
    let handle = mgr.mounted_client("alpha").unwrap();

    // server 起不来 + 会话中途退出：下一次请求到达即退出，恢复臂重 spawn
    // 也失败（启动即 exit 1；起不来的那次同样计入启动计数）。
    std::fs::write(&fx.die, "on").unwrap();
    let r = tool_by_name(&mounted, "mcp_alpha_echo")
        .execute(serde_json::json!({}))
        .await;
    assert!(r.is_error, "server 退出后调用应失败，实际 {r:?}");
    assert!(
        fx.start_count() > 1,
        "传输死亡恢复臂应 respawn 尝试一次（起不来也计），实际 {}",
        fx.start_count()
    );

    let err = mgr
        .refresh_tools(&fx.server)
        .await
        .err()
        .expect("server 起不来时刷新应诚实 Err");
    assert!(
        err.contains("catalog refresh failed"),
        "刷新失败文案应带根因类别，实际 {err}"
    );
    let after = mgr
        .mounted_client("alpha")
        .expect("刷新失败不得摘在册连接句柄登记");
    assert!(Arc::ptr_eq(&handle, &after), "刷新失败后句柄登记应原样保留");
    let failed_at = fx.start_count();

    // server 恢复 + 目录加新工具 → 同一句柄重拉成功（一次握手 = 一次
    // respawn；此前起不来的尝试不计入增量）。
    std::fs::remove_file(&fx.die).unwrap();
    fx.set_catalog("echo\nping\n");
    let fresh = mgr.refresh_tools(&fx.server).await.unwrap();
    assert_eq!(sorted(names(&fresh)), ["mcp_alpha_echo", "mcp_alpha_ping"]);
    let after = mgr.mounted_client("alpha").unwrap();
    assert!(Arc::ptr_eq(&handle, &after), "恢复后仍是同一 client 句柄");
    assert_eq!(fx.start_count(), failed_at + 1, "恢复 = 恰好一次 respawn");
    // 目录未再变：再刷新零重启。
    let again = mgr.refresh_tools(&fx.server).await.unwrap();
    assert_eq!(sorted(names(&again)), ["mcp_alpha_echo", "mcp_alpha_ping"]);
    assert_eq!(
        fx.start_count(),
        failed_at + 1,
        "目录未变的刷新不得重启 server"
    );
    let r = tool_by_name(&fresh, "mcp_alpha_ping")
        .execute(serde_json::json!({}))
        .await;
    assert!(
        !r.is_error && r.content.contains("pong:ping"),
        "恢复后新工具应可调，实际 {r:?}"
    );
}

/// 同名 server 全新发现失败不得顶掉在册旧 client 的旗标登记：失败臂的
/// client 被丢弃、旗标永不置位——记在 initialize 之前 = 旧 client 之后的
/// 真目录信号对不上号。
#[tokio::test]
async fn b70_failed_rediscovery_keeps_previous_stale_flag_entry() {
    let Some(py) = python_command() else {
        eprintln!("SKIP: python/python3 不在 PATH —— 同连接刷新回归需要假 MCP server 进程");
        return;
    };
    let fx = Fixture::new(&py, "echo\ngone\n");
    let mgr = McpManager::new(fx.dir.path().join("config.mcp.json"));

    let mounted = mgr.discover_tools(&fx.server).await.unwrap();
    assert_eq!(
        sorted(names(&mounted)),
        ["mcp_alpha_echo", "mcp_alpha_gone"]
    );
    let handle = mgr.mounted_client("alpha").unwrap();

    // 在册旧 client 的目录信号（触发③：目录换掉 gone 后再调 gone）。
    fx.set_catalog("# v2\necho\nping\n");
    let r = tool_by_name(&mounted, "mcp_alpha_gone")
        .execute(serde_json::json!({}))
        .await;
    assert!(r.is_error, "已下线工具调用应失败，实际 {r:?}");

    // 同名 server 的重新发现失败（命令换成不存在的可执行文件）。
    let server_bad = ServerConfig {
        name: "alpha".to_string(),
        transport_type: "stdio".to_string(),
        command: "/absolutely/nonexistent/command/xyz".to_string(),
        ..Default::default()
    };
    let err = mgr
        .discover_tools(&server_bad)
        .await
        .err()
        .expect("不存在的命令应发现失败");
    assert!(
        err.contains("initialization failed"),
        "失败文案应带初始化类别，实际 {err}"
    );

    // 失败臂不得顶掉在册旧 client 的旗标登记，也不得动其连接句柄。
    assert_eq!(
        mgr.take_runtime_stale_servers(),
        vec!["alpha".to_string()],
        "在册旧 client 的目录信号不得被失败发现顶掉"
    );
    let after = mgr.mounted_client("alpha").unwrap();
    assert!(Arc::ptr_eq(&handle, &after), "失败发现不得动在册连接句柄");
    // 一次性消费。
    assert!(mgr.take_runtime_stale_servers().is_empty());
}

/// `release_server`（配置对账释放）= 清 ack + 遗忘旗标登记 + 摘句柄，三合一。
#[tokio::test]
async fn release_server_clears_ack_flag_and_mounted_client() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    std::fs::write(
        &cfg,
        serde_json::json!({ "enabled": true, "servers": [
            { "name": "alpha", "command": "cmd-a", "args": [] }
        ] })
        .to_string(),
    )
    .unwrap();
    let mut mgr = McpManager::new(cfg);

    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    mgr.note_runtime_stale_flag("alpha", flag.clone());
    let client: Box<dyn nemesis_mcp::client::Client> =
        Box::new(nemesis_mcp::client::McpClient::new(Box::new(
            nemesis_mcp::transport::SharedMockTransport::new(),
        )));
    let shared: nemesis_mcp::adapter::SharedClient = Arc::new(tokio::sync::Mutex::new(client));
    mgr.note_mounted_client("alpha", Some(shared));
    mgr.ack_server("alpha");

    assert!(mgr.release_server("alpha"), "确有 ack 记录应返回 true");
    assert!(
        mgr.mounted_client("alpha").is_none(),
        "释放后句柄登记应摘除"
    );
    // 旗标登记已遗忘：旧 client 之后的置位不再进对账。
    flag.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(
        mgr.take_runtime_stale_servers().is_empty(),
        "释放后旧旗标置位不得再进对账"
    );
    assert!(!mgr.release_server("alpha"), "重复释放 = 幂等 false");
}

/// `refresh_tools` 无在册连接（零工具 server / 从未挂载成功）回落全新发现。
#[tokio::test]
async fn refresh_without_mounted_client_falls_back_to_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = McpManager::new(dir.path().join("config.mcp.json"));
    assert!(mgr.mounted_client("alpha").is_none());

    // server 配置本身不可用 → 回落全新发现 → 发现失败的文案形态（而非
    // 刷新失败形态）。
    let server = ServerConfig {
        name: "alpha".to_string(),
        transport_type: "stdio".to_string(),
        command: "/absolutely/nonexistent/command/xyz".to_string(),
        ..Default::default()
    };
    let err = mgr
        .refresh_tools(&server)
        .await
        .err()
        .expect("无在册连接 + 命令不存在应 Err");
    assert!(
        err.contains("initialization failed"),
        "无在册连接应回落全新发现（初始化失败文案），实际 {err}"
    );
}
