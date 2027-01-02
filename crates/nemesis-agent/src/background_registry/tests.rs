//! （2026-09-05）后台进程四动词测试（steer 为 2026-11-03 扩展）。
//!
//! 全部走真实子进程（cmd /C 或 sh -c），覆盖：echo 完成读回、退出码、
//! 增量分页、kill（含幂等）、上限拒绝与已完成任务淘汰、输出 cap 丢头部
//! 保尾部、cwd 工作区边界、注册表 Drop 树杀残余、注册接线四动词、
//! steer e2e 回执（stdin 环回）与诚实拒绝面。

use std::sync::Arc;
use std::time::Duration;

use tokio::time::{Instant, sleep};

use super::*;
use crate::context::RequestContext;
use crate::r#loop::Tool;
use crate::loop_tools::{SharedToolConfig, register_shared_tools};

/// 真实子进程用例的模块级串行闸：cargo 默认并行调度下多用例同时
/// spawn/树杀会放大进程创建与终止延迟（慢机上 taskkill 单发可达秒级），
/// 撞破 [`KILL_WAIT`] 的 5s 窗口 → kill() 诚实超时 → 断言假红。
/// 串行化保确定性（生产无此竞争：工具调用天然串行穿 dispatch）。
/// 纯逻辑用例（unknown_job_id_errors / tool_read_only_flags /
/// registration_requires_registry）不起进程，不参与。
/// chat_event_log GLOBAL_TABLE_LOCK。
static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn ctx() -> RequestContext {
    RequestContext::new("web", "chat1", "user1", "sess1")
}

/// 长跑命令（不会自己退出，靠 kill 收尸）。
fn long_cmd() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "ping -n 30 127.0.0.1"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "sleep 30"
    }
}

/// 两段输出、中间隔 ~1s 的增量命令。
fn incremental_cmd() -> String {
    #[cfg(target_os = "windows")]
    {
        "echo one_b4& ping -n 2 127.0.0.1 >nul& echo two_b4".to_string()
    }
    #[cfg(not(target_os = "windows"))]
    {
        "echo one_b4; sleep 1; echo two_b4".to_string()
    }
}

/// ~17KB 输出（超 4KB 测试 cap 用）。
fn big_output_cmd() -> String {
    #[cfg(target_os = "windows")]
    {
        "for /L %i in (1,1,800) do @echo abcdefghijklmnopqrst".to_string()
    }
    #[cfg(not(target_os = "windows"))]
    {
        "yes abcdefghijklmnopqrst | head -n 800".to_string()
    }
}

async fn wait_done(reg: &BackgroundProcessRegistry, id: u64, secs: u64) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let v = reg.output(id, 0).await.expect("output should exist");
        if !v["running"].as_bool().expect("running field") {
            return v;
        }
        assert!(
            Instant::now() < deadline,
            "job {} did not finish in time",
            id
        );
        sleep(Duration::from_millis(50)).await;
    }
}

// ---------------------------------------------------------------------------
// 基础：起、读、退
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_echo_completes_with_output() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg.start("echo hello_b4_marker", "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    let done = wait_done(&reg, id, 15).await;

    assert_eq!(done["exit_code"].as_i64(), Some(0));
    assert_eq!(done["success"].as_bool(), Some(true));
    assert_eq!(done["killed"].as_bool(), Some(false));
    let chunk = done["chunk"].as_str().unwrap();
    assert!(chunk.contains("hello_b4_marker"), "chunk: {}", chunk);
    // 元数据回显（模型用来辨认任务）。
    assert_eq!(done["command"].as_str(), Some("echo hello_b4_marker"));
    assert!(done["started_at_unix"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn exit_code_preserved() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg.start("exit 7", "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    let done = wait_done(&reg, id, 15).await;
    assert_eq!(done["exit_code"].as_i64(), Some(7));
    assert_eq!(done["success"].as_bool(), Some(false));
}

/// list() 投影：id 倒序、字段齐全、运行/终态两态正确、终态平铺。
#[tokio::test]
async fn list_projects_rows_newest_first_with_exit_flat() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let fin = reg
        .start("echo list_done_marker", "/", false)
        .await
        .unwrap();
    let fin_id = fin["job_id"].as_u64().unwrap();
    let long = reg.start(long_cmd(), "/", false).await.unwrap();
    let long_id = long["job_id"].as_u64().unwrap();
    wait_done(&reg, fin_id, 15).await;

    let rows = reg.list().await;
    assert!(rows.len() >= 2, "两任务都在册: {}", rows.len());
    let ids: Vec<u64> = rows.iter().map(|r| r["id"].as_u64().unwrap()).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    sorted.reverse();
    assert_eq!(ids, sorted, "id 倒序 = 新任务在前");

    let fin_row = rows
        .iter()
        .find(|r| r["id"].as_u64() == Some(fin_id))
        .unwrap();
    assert_eq!(fin_row["running"], serde_json::json!(false));
    assert_eq!(fin_row["exit_code"].as_i64(), Some(0));
    assert_eq!(fin_row["success"], serde_json::json!(true));
    assert_eq!(fin_row["killed"], serde_json::json!(false));
    assert_eq!(fin_row["steerable"], serde_json::json!(false));
    assert!(fin_row["total_bytes"].as_u64().unwrap() > 0);
    assert_eq!(fin_row["dropped_bytes"], serde_json::json!(0));
    assert!(fin_row["started_at_unix"].as_u64().unwrap() > 0);
    assert!(
        fin_row["command"]
            .as_str()
            .unwrap()
            .contains("list_done_marker")
    );

    let long_row = rows
        .iter()
        .find(|r| r["id"].as_u64() == Some(long_id))
        .unwrap();
    assert_eq!(long_row["running"], serde_json::json!(true));
    // 运行中行无终态字段平铺。
    assert!(long_row.get("exit_code").is_none());

    // kill 后行翻终态（killed=true 平铺）。
    reg.kill(long_id).await.unwrap();
    let rows = reg.list().await;
    let long_row = rows
        .iter()
        .find(|r| r["id"].as_u64() == Some(long_id))
        .unwrap();
    assert_eq!(long_row["running"], serde_json::json!(false));
    assert_eq!(long_row["killed"], serde_json::json!(true));
}

#[tokio::test]
async fn unknown_job_id_errors() {
    let reg = BackgroundProcessRegistry::new();
    assert!(reg.output(9999, 0).await.is_err());
    assert!(reg.kill(9999).await.is_err());
    assert!(reg.steer(9999, "x").await.is_err());
}

// ---------------------------------------------------------------------------
// kill：运行中、幂等
// ---------------------------------------------------------------------------

#[tokio::test]
async fn kill_running_job_reports_killed() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg.start(long_cmd(), "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();

    let running = reg.output(id, 0).await.unwrap();
    assert_eq!(running["running"].as_bool(), Some(true));

    let result = reg.kill(id).await.unwrap();
    assert_eq!(result["killed"].as_bool(), Some(true));
    assert_eq!(result["success"].as_bool(), Some(false));

    // 之后读输出也是完成态。
    let after = reg.output(id, 0).await.unwrap();
    assert_eq!(after["running"].as_bool(), Some(false));
}

#[tokio::test]
async fn kill_finished_job_is_idempotent() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg.start("echo quick_b4", "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    wait_done(&reg, id, 15).await;

    let result = reg.kill(id).await.unwrap();
    // 自然退出——killed 旗标没参与，如实标 false。
    assert_eq!(result["killed"].as_bool(), Some(false));
    assert_eq!(result["exit_code"].as_i64(), Some(0));
}

// ---------------------------------------------------------------------------
// 上限：全在跑拒绝；已完成淘汰
// ---------------------------------------------------------------------------

#[tokio::test]
async fn cap_rejects_when_all_running() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::with_limits(2, 64 * 1024);
    let j1 = reg.start(long_cmd(), "/", false).await.unwrap();
    let j2 = reg.start(long_cmd(), "/", false).await.unwrap();

    let err = reg.start(long_cmd(), "/", false).await.unwrap_err();
    assert!(err.contains("limit"), "err: {}", err);

    // 清场：杀掉两个长跑任务（不留 30s 孤儿给测试 runner）。
    reg.kill(j1["job_id"].as_u64().unwrap()).await.unwrap();
    reg.kill(j2["job_id"].as_u64().unwrap()).await.unwrap();
}

#[tokio::test]
async fn finished_job_evicted_at_cap() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::with_limits(2, 64 * 1024);
    let echo_id = reg.start("echo evict_b4", "/", false).await.unwrap()["job_id"]
        .as_u64()
        .unwrap();
    wait_done(&reg, echo_id, 15).await;

    let s1 = reg.start(long_cmd(), "/", false).await.unwrap();
    // 满员：echo 已完成 → 被淘汰，新任务顶上。
    let s2 = reg.start(long_cmd(), "/", false).await.unwrap();

    assert_eq!(reg.job_count().await, 2);
    assert!(
        reg.output(echo_id, 0).await.is_err(),
        "evicted job should be gone"
    );
    reg.kill(s1["job_id"].as_u64().unwrap()).await.unwrap();
    reg.kill(s2["job_id"].as_u64().unwrap()).await.unwrap();
}

// ---------------------------------------------------------------------------
// 输出：cap 丢头部保尾部 + 分页
// ---------------------------------------------------------------------------

#[tokio::test]
async fn output_cap_drops_head_keeps_tail() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::with_limits(1, 4096);
    let started = reg.start(&big_output_cmd(), "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    let done = wait_done(&reg, id, 20).await;

    let total = done["total_bytes"].as_u64().unwrap();
    let dropped = done["dropped_bytes"].as_u64().unwrap();
    assert!(
        total > 4096,
        "produced {} bytes, expected to exceed the 4096 test cap",
        total
    );
    assert!(dropped > 0, "head should have been dropped");

    // offset 0 落在被丢弃区间 → 钳到窗口起点 + 诚实注记。
    let head = reg.output(id, 0).await.unwrap();
    assert!(head["note"].as_str().is_some(), "skipped note present");
    assert_eq!(head["offset"].as_u64(), Some(0));

    // 尾部数据完好：从 (total - 64) 读，内容是行填充。
    let tail = reg.output(id, total - 64).await.unwrap();
    let chunk = tail["chunk"].as_str().unwrap();
    assert!(
        chunk.contains("abcdefghijklmnopqrst"),
        "tail chunk: {}",
        chunk
    );
}

#[tokio::test]
async fn offset_paging_covers_output() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let cmd = incremental_cmd();
    let started = reg.start(&cmd, "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    let done = wait_done(&reg, id, 20).await;
    let total = done["total_bytes"].as_u64().unwrap();

    // 从 offset 0 一页页读到尾，拼接应覆盖全部字节。
    let mut offset = 0u64;
    let mut joined = String::new();
    for _ in 0..100 {
        let page = reg.output(id, offset).await.unwrap();
        assert_eq!(page["offset"].as_u64(), Some(offset));
        let chunk = page["chunk"].as_str().unwrap().to_string();
        joined.push_str(&chunk);
        let next = page["next_offset"].as_u64().unwrap();
        if chunk.is_empty() && next == offset {
            break;
        }
        offset = next;
        if offset >= total {
            break;
        }
    }
    assert!(joined.contains("one_b4"), "joined: {}", joined);
    assert!(joined.contains("two_b4"), "joined: {}", joined);
}

// ---------------------------------------------------------------------------
// 工具层：cwd 边界 + read-only 旗标 + 注册接线
// ---------------------------------------------------------------------------

fn temp_ws(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "b4ws_{}_{}_{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn cwd_outside_workspace_rejected() {
    let _serial = TEST_LOCK.lock().await;
    let ws = temp_ws("inside");
    let outside = temp_ws("outside");
    let reg = Arc::new(BackgroundProcessRegistry::new());
    let tool = BackgroundStartTool::new(&ws.to_string_lossy(), true, reg.clone());

    let args = serde_json::json!({
        "command": "echo hi",
        "cwd": outside.to_string_lossy(),
    });
    let err = tool.execute(&args.to_string(), &ctx()).await.unwrap_err();
    assert!(err.contains("outside workspace"), "err: {}", err);

    // 相对 cwd 解析到工作区内 → 放行（真实起进程），解析后的绝对路径回显。
    std::fs::create_dir_all(ws.join("sub")).unwrap();
    let args = serde_json::json!({"command": "echo rel_b4", "cwd": "sub"});
    let out = tool.execute(&args.to_string(), &ctx()).await.unwrap();
    let started = serde_json::from_str::<serde_json::Value>(&out).unwrap();
    assert!(
        started["cwd"].as_str().unwrap().contains("sub"),
        "resolved cwd should be the workspace-joined absolute path: {}",
        started["cwd"]
    );
    let done = wait_done(&reg, started["job_id"].as_u64().unwrap(), 15).await;
    assert!(done["chunk"].as_str().unwrap().contains("rel_b4"));

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&outside);
}

#[tokio::test]
async fn tool_read_only_flags() {
    let reg = Arc::new(BackgroundProcessRegistry::new());
    assert!(BackgroundOutputTool::new(reg.clone()).is_read_only());
    assert!(!BackgroundStartTool::new("/", true, reg.clone()).is_read_only());
    assert!(!BackgroundKillTool::new(reg.clone()).is_read_only());
    // steer 是写动作（stdin 注入）。
    assert!(!BackgroundSteerTool::new(reg).is_read_only());
}

#[tokio::test]
async fn registration_requires_registry() {
    let ws = "/tmp".to_string();

    // None → 四动词不注册（exec_worker / 基线形态）。
    let cfg = SharedToolConfig {
        exec_output_tx: None,
        workspace: Some(ws.clone()),
        background_registry: None,
        ..Default::default()
    };
    let tools = register_shared_tools(&cfg);
    assert!(!tools.contains_key("background_start"));
    assert!(!tools.contains_key("background_output"));
    assert!(!tools.contains_key("background_kill"));
    assert!(!tools.contains_key("background_steer"));

    // Some → 四动词齐全（起含 steer）。
    let cfg = SharedToolConfig {
        exec_output_tx: None,
        workspace: Some(ws),
        background_registry: Some(Arc::new(BackgroundProcessRegistry::new())),
        ..Default::default()
    };
    let tools = register_shared_tools(&cfg);
    assert!(tools.contains_key("background_start"));
    assert!(tools.contains_key("background_output"));
    assert!(tools.contains_key("background_kill"));
    assert!(tools.contains_key("background_steer"));
}

// ---------------------------------------------------------------------------
// steer 动词：stdin 活管道 + 注入回执
// ---------------------------------------------------------------------------

/// stdin→stdout 回显过滤器（steer e2e 的回执语义载体：注入什么回什么）。
/// Windows 用 `more`（管道形态无分页提示，逐块流式回显）；Unix 用 `cat`。
fn echo_filter_cmd() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "more"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "cat"
    }
}

/// 轮询任务输出直到出现 `needle`（steer 回执等待）。
async fn wait_output_contains(
    reg: &BackgroundProcessRegistry,
    id: u64,
    needle: &str,
    secs: u64,
) -> String {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let v = reg.output(id, 0).await.expect("output should exist");
        let chunk = v["chunk"].as_str().unwrap_or("").to_string();
        if chunk.contains(needle) {
            return chunk;
        }
        assert!(
            Instant::now() < deadline,
            "steer receipt '{}' did not appear within {}s; last chunk: {}",
            needle,
            secs,
            chunk
        );
        sleep(Duration::from_millis(100)).await;
    }
}

/// 验收 e2e：spawn 可操控常驻进程 → steer 注入 → 回执语义断言（注入文本
/// 经 stdin→stdout 环回出现在输出缓冲）。回执出现即证「stdin 活管道 +
/// 写入 + flush」全链路真实打通。
#[tokio::test]
async fn steer_e2e_echo_receipt() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg.start(echo_filter_cmd(), "/", true).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    assert_eq!(started["steerable"].as_bool(), Some(true));

    let receipt = reg.steer(id, "steer_l11_marker_xyz").await.unwrap();
    assert_eq!(receipt["job_id"].as_u64(), Some(id));
    assert_eq!(receipt["running"].as_bool(), Some(true));

    let chunk = wait_output_contains(&reg, id, "steer_l11_marker_xyz", 10).await;
    // 回执原样环回（字节级写入，无协议封装痕迹）。
    assert!(chunk.contains("steer_l11_marker_xyz"));

    // 二连注入（写入队列串行形态）：两行先后落盘都可回读。
    reg.steer(id, "second_line_b4").await.unwrap();
    wait_output_contains(&reg, id, "second_line_b4", 10).await;

    // 清场（不留常驻进程给测试 runner）。
    let killed = reg.kill(id).await.unwrap();
    assert_eq!(killed["killed"].as_bool(), Some(true));
}

/// 非 steerable 任务 steer = 诚实拒绝（不是静默吞掉）。
#[tokio::test]
async fn steer_rejects_non_steerable_job() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg.start(long_cmd(), "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    assert_eq!(started["steerable"].as_bool(), Some(false));

    let err = reg.steer(id, "hello").await.unwrap_err();
    assert!(err.contains("steerable"), "err: {}", err);

    reg.kill(id).await.unwrap();
}

/// 已结束任务 steer = 诚实拒绝（not running 检查在 steerable 检查之前）。
#[tokio::test]
async fn steer_finished_job_errors() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg.start("echo done_b4", "/", true).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    wait_done(&reg, id, 15).await;

    let err = reg.steer(id, "late").await.unwrap_err();
    assert!(err.contains("not running"), "err: {}", err);
}

/// 工具层参数面：空文本拒绝 + 缺字段拒绝（不起进程）。
#[tokio::test]
async fn steer_tool_arg_guards() {
    let tool = BackgroundSteerTool::new(Arc::new(BackgroundProcessRegistry::new()));
    let empty = serde_json::json!({"job_id": 1, "text": "  "});
    let err = tool.execute(&empty.to_string(), &ctx()).await.unwrap_err();
    assert!(err.contains("empty"), "err: {}", err);

    let missing = serde_json::json!({"job_id": 1});
    let err = tool
        .execute(&missing.to_string(), &ctx())
        .await
        .unwrap_err();
    assert!(err.contains("text"), "err: {}", err);
}

// ---------------------------------------------------------------------------
// Drop 树杀：注册表销毁后进程活不过 SUPERVISE_INTERVAL + tree_kill
// ---------------------------------------------------------------------------

#[tokio::test]
async fn drop_kills_residual_process() {
    let _serial = TEST_LOCK.lock().await;
    let reg = Arc::new(BackgroundProcessRegistry::new());
    let started = reg.start(long_cmd(), "/", false).await.unwrap();
    let pid = started["pid"].as_u64().expect("pid present") as u32;

    drop(reg);
    sleep(Duration::from_millis(
        // SUPERVISE_INTERVAL + tree_kill 上限 + 余量。
        300 + 2_500,
    ))
    .await;

    assert!(!process_alive(pid), "pid {} should be dead after drop", pid);
}

/// 平台进程存活检查（locale 无关）。
#[cfg(target_os = "windows")]
fn process_alive(pid: u32) -> bool {
    let out = std::process::Command::new("tasklist")
        .args(["/FO", "CSV", "/NH", "/FI", &format!("PID eq {}", pid)])
        .output()
        .expect("tasklist");
    let text = String::from_utf8_lossy(&out.stdout);
    // CSV 第二列是 PID；引号包裹精确匹配，避免撞上内存列里的数字。
    text.contains(&format!("\"{}\"", pid))
}

#[cfg(not(target_os = "windows"))]
fn process_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .args(["-0", &pid.to_string()])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// kill_all：进程退出前批量收尾（BUG-20261130-092）
// ---------------------------------------------------------------------------

/// 空注册表：0 收割、不空等。
#[tokio::test]
async fn kill_all_empty_registry_returns_zero() {
    let reg = BackgroundProcessRegistry::new();
    assert_eq!(reg.kill_all().await, 0);
}

/// 两个在跑 + 一个已完成：kill_all 只收割在跑两个（诚实计数），pid 死透。
#[tokio::test]
async fn kill_all_reaps_running_jobs_honest_count() {
    let _serial = TEST_LOCK.lock().await;
    let reg = Arc::new(BackgroundProcessRegistry::new());
    let s1 = reg.start(long_cmd(), "/", false).await.unwrap();
    let s2 = reg.start(long_cmd(), "/", false).await.unwrap();
    let done = reg
        .start("echo kill_all_baseline_b4", "/", false)
        .await
        .unwrap();
    wait_done(&reg, done["job_id"].as_u64().unwrap(), 15).await;

    let reaped = reg.kill_all().await;
    assert_eq!(reaped, 2, "exactly the 2 running jobs should be reaped");

    // 终态已记 → 子进程已退；Child handle 随监督任务返回 drop 后
    // pid 从进程表消失（同 drop 测试的收尸余量）。
    sleep(Duration::from_millis(300)).await;
    let p1 = s1["pid"].as_u64().unwrap() as u32;
    let p2 = s2["pid"].as_u64().unwrap() as u32;
    assert!(
        !process_alive(p1),
        "pid {} should be dead after kill_all",
        p1
    );
    assert!(
        !process_alive(p2),
        "pid {} should be dead after kill_all",
        p2
    );
}

// ---------------------------------------------------------------------------
// 停止阶梯：优雅停 → 宽限窗 → 强杀升级
// ---------------------------------------------------------------------------

/// TERM-忽略命令（POSIX 阶梯升级的前提：trap 掉 TERM 后必须靠 SIGKILL
/// 收场；Windows 无优雅通道，等价长跑命令）。
fn stubborn_cmd() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "ping -n 30 127.0.0.1"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "trap '' TERM; sleep 30"
    }
}

/// 直接 spawn 一个 shell 子进程（测 stop_ladder 本体，不经注册表）。
async fn spawn_shell(cmd: &str) -> (u32, Arc<tokio::sync::Mutex<tokio::process::Child>>) {
    let child = build_platform_shell(cmd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn shell");
    let pid = child.id().expect("pid before exit");
    (pid, Arc::new(tokio::sync::Mutex::new(child)))
}

#[tokio::test]
async fn stop_ladder_terminates_stubborn_process() {
    let _serial = TEST_LOCK.lock().await;
    let (pid, child) = spawn_shell(stubborn_cmd()).await;
    let started = Instant::now();
    stop_ladder(pid, &child, Duration::from_millis(500)).await;
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "ladder must finish promptly, took {:?}",
        started.elapsed()
    );
    let mut c = child.lock().await;
    // 阶梯契约 = 杀指令发完即返回，不等内核收割（见 stop_ladder 文档
    // 「调用方随后照常 try_wait 收尸」）。高载 runner 上 graceful 段 kill
    // 二进制 spawn 可吃掉大半宽限窗，升级段 KILL 投递→收割延迟几十 ms——
    // 返回后立即断言 = Ok(None) 假红（ET Linux，3107 过
    // 仅此 1 挂）。给有界收割窗，超窗才判死。
    let reap_deadline = Instant::now() + Duration::from_secs(10);
    let st = loop {
        if let Some(s) = c.try_wait().expect("wait ok") {
            break s;
        }
        assert!(
            Instant::now() < reap_deadline,
            "stubborn process must be dead after ladder (10s reap window exhausted)"
        );
        sleep(Duration::from_millis(50)).await;
    };
    #[cfg(not(target_os = "windows"))]
    assert!(
        st.code().is_none(),
        "TERM-ignoring process must die by SIGKILL (code None), got {:?}",
        st.code()
    );
    #[cfg(target_os = "windows")]
    assert!(!st.success(), "force-killed process must not be success");
}

#[cfg(not(target_os = "windows"))]
#[tokio::test]
async fn stop_ladder_graceful_exit_within_window_no_escalation() {
    let _serial = TEST_LOCK.lock().await;
    // trap TERM → exit 0：优雅段信号即走，窗内自退，绝不升级强杀。
    // 竞态闸：spawn 返回只保证 exec(sh) 完成，不保证 trap 已装——TERM 落在
    // exec 与 trap 之间按默认处置死（code()=None 假红；高载 runner 上
    // 动态链接/启动被调度延迟，窗口可拉到几十 ms）。trap 装好后写 marker，
    // 等 marker 出现再发车：首记 TERM 必落在 trap 生效后。
    let tmp = tempfile::tempdir().expect("tempdir");
    let marker = tmp.path().join("trap_ready");
    let (pid, child) = spawn_shell(&format!(
        "trap 'exit 0' TERM; : > '{}'; sleep 30",
        marker.display()
    ))
    .await;
    let ready_deadline = Instant::now() + Duration::from_secs(10);
    while !marker.exists() {
        assert!(
            Instant::now() < ready_deadline,
            "trap 未就绪（marker 未出现）"
        );
        sleep(Duration::from_millis(20)).await;
    }
    let started = Instant::now();
    stop_ladder(pid, &child, Duration::from_secs(5)).await;
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "graceful exit must be fast, took {:?}",
        started.elapsed()
    );
    let mut c = child.lock().await;
    let st = c
        .try_wait()
        .expect("wait ok")
        .expect("graceful process must have exited within window");
    assert_eq!(
        st.code(),
        Some(0),
        "clean exit-0 proves no SIGKILL escalation fired"
    );
}

#[tokio::test]
async fn background_kill_ladder_terminates_stubborn_job_end_to_end() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg.start(stubborn_cmd(), "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    // 阶梯升级前（TERM-only）：POSIX 上 TERM-忽略进程永远收不掉，kill()
    // 必落 KILL_WAIT 超时 Err；升级后 3s 宽限 + SIGKILL 落在 5s 窗内。
    let result = reg
        .kill(id)
        .await
        .expect("kill must succeed within KILL_WAIT now that the ladder escalates");
    assert_eq!(result["killed"].as_bool(), Some(true));
    assert_eq!(result["success"].as_bool(), Some(false));
}

/// 回归锁：background_start 的平台 shell 与 ExecTool
/// 「同语义」（本模块注释原文），语义含环境凭据剥离——此前漏接。
/// 敏感探针变量必须剥、非敏感探针必须可见（探针管道自证）。
#[tokio::test]
async fn build_platform_shell_strips_sensitive_env() {
    // 变量名带 _BG 后缀：与 loop_tools 探针四测试同二进制并行跑，同名
    // 进程环境条目会被并行的快测试 Drop 拆走（ET 42559524697 交错实录），
    // 每测试独立后缀根除互踩。
    nemesis_utils::env_sanitize::set_child_env_sanitize_enabled(true);
    unsafe { std::env::set_var("NB_BUG178_PROBE_KEY_BG", "sensitive-marker") };
    unsafe { std::env::set_var("NB_BUG178_PROBE_PLAIN_BG", "plain-marker") };
    #[cfg(windows)]
    let mut c =
        build_platform_shell("echo SENS=%NB_BUG178_PROBE_KEY_BG% PLAIN=%NB_BUG178_PROBE_PLAIN_BG%");
    #[cfg(not(windows))]
    let mut c =
        build_platform_shell("echo SENS=$NB_BUG178_PROBE_KEY_BG PLAIN=$NB_BUG178_PROBE_PLAIN_BG");
    c.stdout(std::process::Stdio::piped());
    let out = c
        .spawn()
        .expect("spawn ok")
        .wait_with_output()
        .await
        .expect("wait ok");
    unsafe { std::env::remove_var("NB_BUG178_PROBE_KEY_BG") };
    unsafe { std::env::remove_var("NB_BUG178_PROBE_PLAIN_BG") };
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        text.contains("PLAIN=plain-marker"),
        "非敏感变量必须原样可见（探针管道自证）: {text}"
    );
    assert!(
        !text.contains("sensitive-marker"),
        "敏感变量必须被 T4 剥离，不得进入后台命令环境: {text}"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261108-027：chunk 边界劈开多字节 UTF-8 字符 → 替换符 mojibake
// ---------------------------------------------------------------------------

/// 静默长跑命令（无 stdout 输出）：e2e 测试需要向运行中任务的缓冲注入
/// 合成字节，真实进程若同时产出会污染劈字符的确定性断言。
fn silent_cmd() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "ping -n 30 127.0.0.1 > nul"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "sleep 30"
    }
}

/// `utf8_safe_len` 判定矩阵：完整 UTF-8 全长消费；尾部不完整序列截到
/// 合法前缀末尾（整段就是半截 → 0）；中段真非法序列不截（lossy 诚实
/// 降级 + 保证推进）。
#[test]
fn utf8_safe_len_matrix_bug_20261108_027() {
    use super::utf8_safe_len;
    // 完整 UTF-8（ASCII / CJK / emoji 混排）→ 全长。
    assert_eq!(utf8_safe_len("ab".as_bytes()), 2);
    assert_eq!(utf8_safe_len("你好".as_bytes()), 6);
    assert_eq!(utf8_safe_len("x🦀z".as_bytes()), "x🦀z".len());
    // 「你」= E4 BD A0 劈尾：合法前缀 + 尾部不完整序列 → 截到前缀末尾。
    assert_eq!(utf8_safe_len(&[0x61, 0xE4, 0xBD]), 1); // 'a' + 半个你
    assert_eq!(utf8_safe_len(&[0xE4, 0xBD]), 0); // 整段就是半截 → 空消费
    assert_eq!(utf8_safe_len(&[0xE4]), 0);
    // emoji 🦀 = F0 9F A6 80 劈在各中段 → 整段属于不完整序列 → 0。
    assert_eq!(utf8_safe_len(&[0xF0, 0x9F]), 0);
    assert_eq!(utf8_safe_len(&[0xF0, 0x9F, 0xA6]), 0);
    // 中段真非法序列（error_len Some）不截：continuation 字节开头（头部
    // 钳制落进字符中间的诚实降级面）与裸非法字节。
    assert_eq!(utf8_safe_len(&[0xBD, 0xA0]), 2);
    assert_eq!(utf8_safe_len(&[0x61, 0xFF, 0x62]), 3);
}

/// e2e 回归锁（真实运行中任务 + 注入合成字节）：劈在轮询边界的 CJK
/// 三字节字符必须跨轮拼回完整字符，不得渲染替换符；运行中 next_offset
/// 停在字符边界（不越过半截字节），终态语义（推进到底）由既有
/// offset_paging_covers_output / output_cap_drops_head_keeps_tail 覆盖。
#[tokio::test]
async fn split_cjk_char_composes_across_polls_bug_20261108_027() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg.start(silent_cmd(), "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();

    // 向运行中任务的输出缓冲注入「你」的前两个字节（绕过真实进程输出
    // 时机的非确定性，确定性构造「字符劈在 chunk 边界」场景）。
    let output_buf = {
        let jobs = reg.jobs.lock().await;
        jobs.get(&id).expect("job entry").output.clone() // Arc<Mutex<OutputBuffer>> —— guard 必须先放（output 会再锁 jobs）
    };
    output_buf.lock().await.append(&[0xE4, 0xBD]);

    // 第一轮：尾部不完整序列被截住——不渲染替换符，offset 不越过半截
    // 字节（等下一轮与后续输出拼齐）。
    let first = reg.output(id, 0).await.expect("first poll");
    let chunk1 = first["chunk"].as_str().unwrap().to_string();
    let off1 = first["next_offset"].as_u64().unwrap();
    let total1 = first["total_bytes"].as_u64().unwrap();
    assert_eq!(
        total1, 2,
        "silent cmd must produce no output of its own: total={total1}"
    );
    assert!(
        !chunk1.contains('\u{FFFD}'),
        "running job must not render the split tail: {chunk1:?}"
    );
    assert_eq!(
        off1,
        total1 - 2,
        "next_offset must stop before the incomplete 3-byte char"
    );

    // 注入剩余字节：字符拼齐后下一轮读回完整「你」。
    output_buf.lock().await.append(&[0xA0]);
    let second = reg.output(id, off1).await.expect("second poll");
    let chunk2 = second["chunk"].as_str().unwrap();
    assert_eq!(
        chunk2, "你",
        "split char must compose across polls: {chunk2:?}"
    );
    assert_eq!(second["next_offset"].as_u64(), Some(off1 + 3));

    // 收尾：树杀长跑命令，不留挂任务。
    let result = reg.kill(id).await.expect("kill within KILL_WAIT");
    assert_eq!(result["killed"].as_bool(), Some(true));
}

// ---------------------------------------------------------------------------
// 完成唤醒 + wait 等待语义（2026-11-08 子进程实时输出与完成唤醒）
// ---------------------------------------------------------------------------

/// wait_secs=0 → 即取即返（旧行为字节不变）：长跑任务上立即返回 running=true。
#[tokio::test]
async fn output_with_wait_zero_returns_immediately() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg.start(long_cmd(), "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    let t0 = Instant::now();
    let v = reg.output_with_wait(id, 0, 0).await.unwrap();
    assert!(
        t0.elapsed() < Duration::from_millis(500),
        "wait_secs=0 must not block (elapsed {:?})",
        t0.elapsed()
    );
    assert_eq!(v["running"].as_bool(), Some(true));
    // 清理：不留 30s 的 ping 挂着。
    reg.kill(id).await.unwrap();
}

/// wait_secs>0 → 阻塞等**退出**：echo 任务秒退，等待路径返回终态平铺
/// （success=true）+ 全量 chunk。
#[tokio::test]
async fn output_with_wait_blocks_until_exit() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg
        .start("echo wait_exit_marker_b4", "/", false)
        .await
        .unwrap();
    let id = started["job_id"].as_u64().unwrap();
    let v = reg.output_with_wait(id, 0, 10).await.unwrap();
    assert_eq!(v["running"].as_bool(), Some(false));
    assert_eq!(v["success"].as_bool(), Some(true));
    let chunk = v["chunk"].as_str().unwrap();
    assert!(chunk.contains("wait_exit_marker_b4"), "chunk: {}", chunk);
}

/// wait_secs>0 + 任务不退 → 超窗返回 running=true 的现势 payload（诚实
/// 不编造终态）。
#[tokio::test]
async fn output_with_wait_times_out_with_running_payload() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg.start(long_cmd(), "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    let v = reg.output_with_wait(id, 0, 2).await.unwrap();
    assert_eq!(v["running"].as_bool(), Some(true));
    assert!(v.get("success").is_none(), "未退出不得平铺 success");
    reg.kill(id).await.unwrap();
}

/// 会话资源看板回归锁（2026-11-19 G1 定性修复）：start_with_origin 的
/// origin 必须落条目——`list_by_session_snapshot(origin.session_key)`
/// 能盘到该任务、其他会话键盘不到；基线 `start()`（origin=None）不进
/// 任何会话的盘点。（2026-11-22 完成唤醒摘除后 origin 只服务盘点面。）
#[tokio::test]
async fn start_with_origin_lands_on_entry_for_session_snapshot() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let origin = JobOrigin {
        channel: "web".to_string(),
        chat_id: "chat-snap".to_string(),
        session_key: "agent:main:session:snap-origin".to_string(),
    };
    let started = reg
        .start_with_origin(
            "echo snap_origin_b4",
            "/",
            false,
            Some(origin),
            None,
            Arc::new(Vec::new()),
        )
        .await
        .unwrap();
    let id = started["job_id"].as_u64().unwrap();

    // 发起会话视角 → 1 行（行形状同 list：job_id/cmd 在场）。
    let rows = reg
        .list_by_session_snapshot("agent:main:session:snap-origin")
        .expect("snapshot ok");
    assert_eq!(rows.len(), 1, "发起会话必须盘到任务: {rows:?}");
    assert_eq!(rows[0]["id"], serde_json::json!(id));
    assert_eq!(rows[0]["command"], serde_json::json!("echo snap_origin_b4"));

    // 其他会话视角 → 0 行（精确匹配，无跨会话泄漏）。
    let other = reg
        .list_by_session_snapshot("agent:main:session:someone-else")
        .expect("snapshot ok");
    assert!(other.is_empty(), "他会话不得盘到: {other:?}");

    // 基线 start()（origin=None）→ 不进任何会话的盘点。
    let baseline = reg
        .start("echo snap_baseline_b4", "/", false)
        .await
        .unwrap();
    let bid = baseline["job_id"].as_u64().unwrap();
    let rows = reg
        .list_by_session_snapshot("agent:main:session:snap-origin")
        .expect("snapshot ok");
    assert_eq!(rows.len(), 1, "基线任务不得进任何会话盘点: {rows:?}");
    assert_ne!(rows[0]["id"], serde_json::json!(bid));

    reg.kill(id).await.unwrap();
    reg.kill(bid).await.unwrap();
}

/// 工具层 e2e：background_start 工具从 RequestContext 捕获 origin →
/// 任务条目锚定发起会话（list_by_session_snapshot 可盘）；返回 note 是
/// 轮询指引（完成唤醒已摘除，note 恒轮询语义）。
#[tokio::test]
async fn background_start_tool_captures_origin_for_session_snapshot() {
    let _serial = TEST_LOCK.lock().await;
    let reg = Arc::new(BackgroundProcessRegistry::new());
    let cfg = SharedToolConfig {
        workspace: Some("/".to_string()),
        background_registry: Some(Arc::clone(&reg)),
        exec_output_tx: None,
        ..Default::default()
    };
    let tools = register_shared_tools(&cfg);
    let start_tool = tools.get("background_start").expect("registered");
    let out_tool = tools.get("background_output").expect("registered");

    let out = start_tool
        .execute(r#"{"command": "echo tool_origin_b4"}"#, &ctx())
        .await
        .unwrap();
    let payload: serde_json::Value = serde_json::from_str(&out).unwrap();
    let id = payload["job_id"].as_u64().unwrap();
    assert!(
        payload["note"]
            .as_str()
            .unwrap()
            .contains("poll background_output"),
        "工具路径 note 必须是轮询指引（无完成唤醒）: {}",
        payload["note"]
    );
    // origin 落条目（盘点面）：工具 ctx() 的会话键（sess1）可盘到本任务。
    let rows = reg.list_by_session_snapshot("sess1").expect("snapshot ok");
    assert!(
        rows.iter().any(|r| r["id"] == serde_json::json!(id)),
        "工具发起的任务必须进发起会话盘点: {rows:?}"
    );

    // output 工具 wait 路径：等退出 + 终态平铺（要终态就显式 wait，
    // 2026-11-22 完成唤醒摘除后的标准跟进方式）。
    let args = format!(r#"{{"job_id": {id}, "wait_secs": 10}}"#);
    let out = out_tool.execute(&args, &ctx()).await.unwrap();
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["running"].as_bool(), Some(false));
    assert_eq!(v["success"].as_bool(), Some(true));
}

/// vault 计划 P2++（2026-11-11）回归锁：env 槽凭据真值被后台任务回显时，
/// 读出面（background_output 分页读）必须就地遮蔽——明文不落工具结果
/// （session_log / LLM 上下文零暴露）；空池 job 原样直通（既有行为零
/// 变化）。**tee 镜像面是原始字节直写不过掩码**（设计如此，见
/// [`TeeFile`] 文档——文件头有敏感信息注记，read_file 读出照常过凭据
/// 扫描层），本锁只钉工具结果面。
#[tokio::test]
async fn job_secret_echo_masked_in_output() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let secret = "E2E-SECRET-VAL-BGMASK-DO-NOT-USE";
    let origin = JobOrigin {
        channel: "web".to_string(),
        chat_id: "chat-bgmask".to_string(),
        session_key: "sess-bgmask".to_string(),
    };
    let started = reg
        .start_with_origin(
            &format!("echo {}", secret),
            "/",
            false,
            Some(origin),
            None,
            Arc::new(vec![secret.to_string()]),
        )
        .await
        .unwrap();
    let id = started["job_id"].as_u64().unwrap();
    let done = wait_done(&reg, id, 15).await;

    // 读出面：分页读遮蔽。
    let chunk = done["chunk"].as_str().unwrap_or_default();
    assert!(!chunk.contains(secret), "分页读不得残留明文: {}", chunk);
    assert!(
        chunk.contains("[凭据已掩码]"),
        "分页读必须出现掩码文本: {}",
        chunk
    );

    // 空池直通：普通文本原样返回、无掩码文本（既有行为零变化）。
    let plain = reg
        .start("echo bgmask_passthru_marker_b4", "/", false)
        .await
        .unwrap();
    let done2 = wait_done(&reg, plain["job_id"].as_u64().unwrap(), 15).await;
    let chunk2 = done2["chunk"].as_str().unwrap_or_default();
    assert!(
        chunk2.contains("bgmask_passthru_marker_b4"),
        "空池直通不得改写: {}",
        chunk2
    );
    assert!(
        !chunk2.contains("[凭据已掩码]"),
        "空池直通不得出现掩码文本: {}",
        chunk2
    );
}

/// schema 回归锁（2026-11-22 完成唤醒摘除）：notify 参数从 schema 整体
/// 退役——properties 不得再有 notify；工具 description 不再带 notify
/// 引导、改带轮询/落盘指引。纯逻辑用例，不起进程。
#[tokio::test]
async fn background_start_schema_notify_param_retired() {
    let tool = BackgroundStartTool::new("/", false, Arc::new(BackgroundProcessRegistry::new()));
    let schema = tool.parameters();
    assert!(
        schema["properties"].get("notify").is_none(),
        "notify 参数已摘除，schema 不得复活: {}",
        schema["properties"]
    );
    let desc = tool.description();
    assert!(
        !desc.contains("notify"),
        "工具 description 不得再带 notify 引导: {}",
        desc
    );
    assert!(
        desc.contains("background_output") && desc.contains("log_path"),
        "description 必须带轮询与落盘路径指引: {}",
        desc
    );
}

// ---------------------------------------------------------------------------
// exec 超时收编（2026-11-16 B43）
// ---------------------------------------------------------------------------

/// 把管道排水进 unbounded 通道（模拟 exec 侧收编式排水的转发段：排水
/// 任务每 chunk 送通道，注册侧 pump_forward 消费）。
fn forward_pipe(
    pipe: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>,
    tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
) {
    tokio::spawn(async move {
        let Some(mut p) = pipe else {
            return;
        };
        let mut buf = [0u8; 8192];
        loop {
            match tokio::io::AsyncReadExt::read(&mut p, &mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => {
                    if tx.send(buf[..n].to_vec()).is_err() {
                        return;
                    }
                }
            }
        }
    });
}

/// spawn 一个 piped 形态的 shell 子进程（收编测试的 child 来源；与
/// ExecTool 同款树杀前提：kill_on_drop + Unix 进程组）。
fn spawn_piped_shell(command: &str) -> (tokio::process::Child, Option<u32>) {
    let mut cmd = build_platform_shell(command);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    cmd.process_group(0);
    let child = cmd.spawn().expect("spawn piped shell");
    let pid = child.id();
    (child, pid)
}

/// 收编生命周期：seed 先入缓冲（超时前输出不丢）、转发流可达
/// （收编后输出实时进注册表缓冲）、kill 树杀、终态 killed 如实。
#[tokio::test]
async fn adopt_exec_seed_forward_kill_lifecycle() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let cmd_str = {
        #[cfg(target_os = "windows")]
        {
            "echo adopt_echo_b4& ping -n 30 127.0.0.1 >nul".to_string()
        }
        #[cfg(not(target_os = "windows"))]
        {
            "echo adopt_echo_b4; sleep 30".to_string()
        }
    };
    let (mut child, pid) = spawn_piped_shell(&cmd_str);
    let (out_tx, out_rx) = tokio::sync::mpsc::unbounded_channel();
    let (err_tx, err_rx) = tokio::sync::mpsc::unbounded_channel();
    forward_pipe(child.stdout.take(), out_tx);
    forward_pipe(child.stderr.take(), err_tx);

    let payload = reg
        .adopt_exec(
            &cmd_str,
            "/",
            child,
            pid,
            b"seed_before_adopt_b4".to_vec(),
            out_rx,
            err_rx,
            None,
            Arc::new(Vec::new()),
        )
        .await
        .expect("adopt must succeed");
    assert_eq!(payload["adopted"].as_bool(), Some(true));
    assert_eq!(payload["running"].as_bool(), Some(true));
    assert_eq!(
        payload["steerable"].as_bool(),
        Some(false),
        "exec 收编无 stdin，steer 诚实拒绝"
    );
    let id = payload["job_id"].as_u64().unwrap();

    // seed 立即可读（超时前输出不丢）。
    let out = reg.output(id, 0).await.unwrap();
    assert!(
        out["chunk"]
            .as_str()
            .unwrap()
            .contains("seed_before_adopt_b4"),
        "seed 必须立即可读: {}",
        out["chunk"]
    );

    // 转发流可达（shell echo 进 stdout 通道 → pump_forward → 缓冲）。
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw = false;
    while Instant::now() < deadline {
        let v = reg.output(id, 0).await.unwrap();
        if v["chunk"].as_str().unwrap().contains("adopt_echo_b4") {
            saw = true;
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    assert!(saw, "转发流必须把收编后的输出送进注册表缓冲");

    // kill 生命周期照常（收编任务 = 正式条目）。
    let killed = reg.kill(id).await.unwrap();
    assert_eq!(killed["killed"].as_bool(), Some(true));
    let done = reg.output(id, 0).await.unwrap();
    assert_eq!(done["running"].as_bool(), Some(false));
    assert_eq!(done["killed"].as_bool(), Some(true));
}

/// 收编满员（全在跑）诚实拒绝；Err 带 limit reached 文案（exec 侧据此
/// 回落树杀旧路径）。
#[tokio::test]
async fn adopt_exec_rejects_when_full_and_all_running() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::with_limits(1, DEFAULT_MAX_OUTPUT_BYTES);
    let started = reg.start(long_cmd(), "/", false).await.unwrap();
    let holder = started["job_id"].as_u64().unwrap();

    let (child, pid) = spawn_piped_shell("echo adopt_reject_probe_b4");
    let (_out_tx, out_rx) = tokio::sync::mpsc::unbounded_channel();
    let (_err_tx, err_rx) = tokio::sync::mpsc::unbounded_channel();
    let r = reg
        .adopt_exec(
            "echo adopt_reject_probe_b4",
            "/",
            child,
            pid,
            Vec::new(),
            out_rx,
            err_rx,
            None,
            Arc::new(Vec::new()),
        )
        .await;
    let err = r.expect_err("满员全在跑必须拒绝收编");
    assert!(err.contains("limit reached"), "err: {}", err);
    reg.kill(holder).await.unwrap();
}

/// exec 超时收编 e2e：ExecTool + 注册表装配 → 超时文本保持失败
/// 形态前缀（exec_output_passed 判定依赖），带 job_id 与四动词指引；
/// 注册表恰一条在跑；seed（超时前 echo）进缓冲；kill 收尾。
#[tokio::test]
async fn exec_timeout_adopts_into_registry_end_to_end() {
    let _serial = TEST_LOCK.lock().await;
    let reg = Arc::new(BackgroundProcessRegistry::new());
    let tool = crate::loop_tools::ExecTool::new(".", false)
        .with_background_registry(Some(Arc::clone(&reg)));
    // 纯内建死循环（无孙进程——exec 侧测试纪律）+ 前置 echo（seed 可验）。
    #[cfg(target_os = "windows")]
    let cmd = "echo adopt_e2e_b4 & for /l %i in (0,0,1) do @rem";
    #[cfg(not(target_os = "windows"))]
    let cmd = "echo adopt_e2e_b4; while :; do :; done";

    let out = tool
        .execute(
            &serde_json::json!({ "command": cmd, "timeout": 1 }).to_string(),
            &ctx(),
        )
        .await
        .expect("adoption notice must be Ok");
    assert!(
        out.starts_with("Command timed out"),
        "失败形态前缀保持: {out}"
    );
    assert!(
        out.contains("moved to the background"),
        "收编标注在场: {out}"
    );
    assert!(out.contains("background_output"), "读输出指引在场: {out}");
    assert!(out.contains("background_kill"), "停止指引在场: {out}");

    let job_id = out
        .split("job_id ")
        .nth(1)
        .and_then(|s| s.split([')', ' ', '\n']).next())
        .and_then(|s| s.parse::<u64>().ok())
        .expect("notice carries job_id");
    assert_eq!(reg.job_count().await, 1, "收编后注册表恰一条");

    // seed（超时前的 echo）进了注册表缓冲。
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw_seed = false;
    while Instant::now() < deadline {
        let v = reg.output(job_id, 0).await.unwrap();
        if v["chunk"].as_str().unwrap().contains("adopt_e2e_b4") {
            saw_seed = true;
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    assert!(saw_seed, "超时前输出必须随 seed 进入注册表缓冲");

    let killed = reg.kill(job_id).await.unwrap();
    assert_eq!(killed["killed"].as_bool(), Some(true));
}

/// exec 超时收编失败回落 e2e：注册表满员全在跑 → 超时文本保持
/// 旧失败形态（进程被杀），带收编失败原因与残余输出；注册表不收垃圾。
#[tokio::test]
async fn exec_timeout_falls_back_to_kill_when_adopt_rejected() {
    let _serial = TEST_LOCK.lock().await;
    let reg = Arc::new(BackgroundProcessRegistry::with_limits(
        1,
        DEFAULT_MAX_OUTPUT_BYTES,
    ));
    let holder_started = reg.start(long_cmd(), "/", false).await.unwrap();
    let holder = holder_started["job_id"].as_u64().unwrap();

    let tool = crate::loop_tools::ExecTool::new(".", false)
        .with_background_registry(Some(Arc::clone(&reg)));
    #[cfg(target_os = "windows")]
    let cmd = "echo fallback_b4 & for /l %i in (0,0,1) do @rem";
    #[cfg(not(target_os = "windows"))]
    let cmd = "echo fallback_b4; while :; do :; done";

    let out = tool
        .execute(
            &serde_json::json!({ "command": cmd, "timeout": 1 }).to_string(),
            &ctx(),
        )
        .await
        .expect("fallback notice must be Ok");
    assert!(
        out.starts_with("Command timed out"),
        "失败形态前缀保持: {out}"
    );
    assert!(
        out.contains("attempted to move it to the background but failed"),
        "收编失败原因在场: {out}"
    );
    assert!(out.contains("fallback_b4"), "残余输出仍在: {out}");
    assert_eq!(reg.job_count().await, 1, "收编失败不占注册表");
    reg.kill(holder).await.unwrap();
}

// ---------------------------------------------------------------------------
// 输出落盘 tee（2026-11-22 完成唤醒摘除批）
// ---------------------------------------------------------------------------

/// tee 镜像面 e2e：log_dir 注入 → 任务输出双写 append-only 文件；
/// start/output 响应带 log_path（模型可发现的「最差读文件」面）；文件头
/// 带敏感信息注记；registry drop（gateway 退出语义）后文件保留不删。
#[tokio::test]
async fn tee_file_mirrors_output_and_survives_registry_drop() {
    let _serial = TEST_LOCK.lock().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let log_dir = tmp.path().join("bg");
    let reg = BackgroundProcessRegistry::new().with_log_dir(log_dir.clone());
    let started = reg.start("echo tee_mirror_b4", "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    // start 响应带 log_path。
    let log_path = started["log_path"]
        .as_str()
        .expect("start 响应必须带 log_path")
        .to_string();
    let done = wait_done(&reg, id, 15).await;
    // output 响应同样带 log_path。
    assert_eq!(done["log_path"].as_str(), Some(log_path.as_str()));

    // 镜像内容完整：输出 + 命令头 + cwd 头 + 敏感信息注记。
    let content = std::fs::read_to_string(&log_path).expect("tee file readable");
    assert!(
        content.contains("tee_mirror_b4"),
        "输出必须在镜像: {content}"
    );
    assert!(
        content.contains("echo tee_mirror_b4"),
        "命令头必须在镜像: {content}"
    );
    assert!(content.contains("cwd: /"), "cwd 头必须在镜像: {content}");
    assert!(
        content.contains("敏感"),
        "敏感信息注记必须在镜像头: {content}"
    );

    // registry drop（gateway 退出语义）：文件保留不删（本批的意义所在）。
    drop(reg);
    let content2 = std::fs::read_to_string(&log_path).expect("tee file survives drop");
    assert!(
        content2.contains("tee_mirror_b4"),
        "drop 后镜像内容必须还在: {content2}"
    );
}

/// tee 关（默认形态）：无 log_dir → start/output 响应不带 log_path
/// （executor 分离子进程 / 单测零磁盘副作用）。
#[tokio::test]
async fn tee_disabled_when_no_log_dir() {
    let _serial = TEST_LOCK.lock().await;
    let reg = BackgroundProcessRegistry::new();
    let started = reg.start("echo tee_off_b4", "/", false).await.unwrap();
    assert!(
        started.get("log_path").is_none(),
        "tee 关不得透出 log_path: {}",
        started
    );
    let id = started["job_id"].as_u64().unwrap();
    let done = wait_done(&reg, id, 15).await;
    assert!(
        done.get("log_path").is_none(),
        "output 响应同样不得透出 log_path: {}",
        done
    );
}

/// 收编同样 tee（× 2026-11-22）：收编即建镜像文件 + seed 双写；转发
/// 泵输出随 chunk 进镜像。
#[tokio::test]
async fn adopt_exec_teeds_seed_and_forwarded_output() {
    let _serial = TEST_LOCK.lock().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let log_dir = tmp.path().join("bg");
    let reg = BackgroundProcessRegistry::new().with_log_dir(log_dir.clone());
    let cmd_str = {
        #[cfg(target_os = "windows")]
        {
            "echo adopt_tee_b4& ping -n 30 127.0.0.1 >nul".to_string()
        }
        #[cfg(not(target_os = "windows"))]
        {
            "echo adopt_tee_b4; sleep 30".to_string()
        }
    };
    let (mut child, pid) = spawn_piped_shell(&cmd_str);
    let (out_tx, out_rx) = tokio::sync::mpsc::unbounded_channel();
    let (err_tx, err_rx) = tokio::sync::mpsc::unbounded_channel();
    forward_pipe(child.stdout.take(), out_tx);
    forward_pipe(child.stderr.take(), err_tx);

    let payload = reg
        .adopt_exec(
            &cmd_str,
            "/",
            child,
            pid,
            b"adopt_seed_tee_b4".to_vec(),
            out_rx,
            err_rx,
            None,
            Arc::new(Vec::new()),
        )
        .await
        .expect("adopt must succeed");
    let log_path = payload["log_path"]
        .as_str()
        .expect("adopt 响应必须带 log_path")
        .to_string();
    let id = payload["job_id"].as_u64().unwrap();

    // seed 已在镜像（收编即建文件 + seed 双写）。
    let content = std::fs::read_to_string(&log_path).expect("tee file readable");
    assert!(
        content.contains("adopt_seed_tee_b4"),
        "seed 必须随收编进镜像: {content}"
    );

    // 转发泵输出随 chunk 进镜像。
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut saw = false;
    while Instant::now() < deadline {
        let c = std::fs::read_to_string(&log_path).unwrap_or_default();
        if c.contains("adopt_tee_b4") {
            saw = true;
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    assert!(saw, "转发流输出必须进镜像");

    reg.kill(id).await.unwrap();
}

// ---- tee 日志 7 天 TTL 清扫（BUG-20261123-005）----
// 纯文件系统用例，不起子进程，不参与 TEST_LOCK。

/// 写一个镜像文件并回拨 mtime 模拟年龄（spill tests 同款 set_modified）。
fn make_tee_log(dir: &std::path::Path, name: &str, age_secs: u64, body: &str) {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    backdate_mtime(&path, age_secs);
}

/// 已存在文件的 mtime 回拨（同一打开-写改形态的复用点）。
fn backdate_mtime(path: &std::path::Path, age_secs: u64) {
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
    let f = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    f.set_modified(past).unwrap();
}

#[tokio::test]
async fn test_tee_log_sweep_deletes_expired_keeps_fresh_and_foreign() {
    let dir = tempfile::tempdir().expect("tempdir");
    make_tee_log(dir.path(), "bg_1000_1.log", 10 * 24 * 3600, "old");
    make_tee_log(dir.path(), "bg_2000_2.log", 24 * 3600, "fresh");
    make_tee_log(dir.path(), "unrelated_old.txt", 30 * 24 * 3600, "foreign");
    let deleted = sweep_expired_tee_logs(dir.path(), 7);
    assert_eq!(deleted, 1, "only the expired tee mirror is deleted");
    assert!(!dir.path().join("bg_1000_1.log").exists());
    assert!(
        dir.path().join("bg_2000_2.log").exists(),
        "fresh mirror kept"
    );
    assert!(
        dir.path().join("unrelated_old.txt").exists(),
        "non bg_*.log file untouched by pattern guard"
    );
}

#[tokio::test]
async fn test_tee_log_sweep_zero_days_disables() {
    let dir = tempfile::tempdir().expect("tempdir");
    make_tee_log(dir.path(), "bg_1_1.log", 365 * 24 * 3600, "ancient");
    assert_eq!(
        sweep_expired_tee_logs(dir.path(), 0),
        0,
        "0 = disabled, nothing touched"
    );
    assert!(dir.path().join("bg_1_1.log").exists());
}

#[tokio::test]
async fn test_tee_log_sweep_missing_dir_is_noop() {
    let dir = tempfile::tempdir().expect("tempdir");
    let absent = dir.path().join("no_such_dir");
    assert_eq!(sweep_expired_tee_logs(&absent, 7), 0);
}

#[tokio::test]
async fn test_tee_log_sweep_spares_active_job_mirror() {
    // BUG-20261126-112 回归锁：「活着但静默」的任务（超 TTL 无输出 →
    // mtime 停在最后 append）的活跃镜像必须被守卫跳过——mtime 恒新鲜
    // 假设只对有输出的任务成立，Unix unlink 不受打开句柄阻挡（Windows
    // sharing-violation 是平台巧合不是保护）。句柄退场后恢复可清扫。
    let dir = tempfile::tempdir().expect("tempdir");
    let tee = TeeFile::create(dir.path(), 42, "long-running-silent-job", ".").unwrap();
    backdate_mtime(tee.path(), 10 * 24 * 3600);
    assert_eq!(
        sweep_expired_tee_logs(dir.path(), 7),
        0,
        "活跃守卫在册：超龄镜像跳过不删"
    );
    assert!(tee.path().exists(), "活跃镜像保留");
    let path = tee.path().to_path_buf();
    drop(tee); // 等价 pump 管道 EOF：守卫注销
    assert_eq!(
        sweep_expired_tee_logs(dir.path(), 7),
        1,
        "守卫注销后超龄镜像恢复可清扫"
    );
    assert!(!path.exists());
}

/// BUG-20261205-004 回归锁：estop engage = 全部在跑后台任务收杀
/// （watcher 置 kill 旗标、监督任务走停止阶梯收尸）；release 不复活。
/// 冻结广度对齐 PTY/delegate/exec_tree/vm_display 先例——B4 此前是
/// 唯一未接 estop 的执行体家族。
#[tokio::test]
async fn estop_engage_kills_running_jobs() {
    let _serial = TEST_LOCK.lock().await;
    let reg = std::sync::Arc::new(BackgroundProcessRegistry::new());
    let estop = std::sync::Arc::new(crate::estop::EstopState::new());
    reg.attach_estop(estop.clone());

    let started = reg.start(long_cmd(), "/", false).await.unwrap();
    let id = started["job_id"].as_u64().unwrap();
    assert_eq!(
        reg.output(id, 0).await.unwrap()["running"].as_bool(),
        Some(true)
    );

    estop.trigger();

    // watcher 置旗 + 监督任务停止阶梯收尸。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let out = reg.output(id, 0).await.unwrap();
        if out["running"].as_bool() == Some(false) {
            assert_eq!(out["killed"].as_bool(), Some(true));
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "estop engage should terminate running background job"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    // release 不复活：条目终态保持（对齐 exec_tree watcher「释放不动作」）。
    estop.release();
    let after = reg.output(id, 0).await.unwrap();
    assert_eq!(after["running"].as_bool(), Some(false));
}

// ---------------------------------------------------------------------------
// detach 跨重启存活（2026-12-31）：persist / 收养 / 豁免面
// ---------------------------------------------------------------------------

/// detach 长跑命令（会先产出一行输出再常驻——backfill 断言要有实际字节）。
fn detach_long_cmd() -> &'static str {
    #[cfg(target_os = "windows")]
    {
        "ping -n 30 127.0.0.1"
    }
    #[cfg(not(target_os = "windows"))]
    {
        "echo adopt_b4_marker; sleep 30"
    }
}

fn persist_jobs(path: &std::path::Path) -> Vec<serde_json::Value> {
    let raw = std::fs::read_to_string(path).expect("registry.json readable");
    let v: serde_json::Value = serde_json::from_str(&raw).expect("registry.json parses");
    v["jobs"].as_array().cloned().unwrap_or_default()
}

async fn wait_record_gone(path: &std::path::Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if persist_jobs(path).is_empty() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "death cleaner should empty registry.json"
        );
        sleep(Duration::from_millis(100)).await;
    }
}

/// 并发收档竞态回归锁：两个 death-cleaner 并发 mutate retain 各删一条。
/// 时序钉法：A 进入闭包（= load 已完成）写信号文件才放行 B——修前
/// （锁只护 path clone）B 在 A 的 store 前用同一旧快照落盘，A 的删除被
/// 覆盖、j2 复活；修后（全程持锁）B 等锁拿到的是 A 写后的盘面。
#[tokio::test]
async fn persist_mutate_concurrent_no_lost_update() {
    // 不起进程——不进 TEST_LOCK。
    let tmp = tempfile::tempdir().expect("tempdir");
    let persist = tmp.path().join("registry.json");
    let mk = |id: u64, pid: u32| super::PersistedJob {
        id,
        pid,
        cmd: format!("job{id}"),
        cwd: ".".to_string(),
        started_at_unix_ms: 0,
        log_path: String::new(),
        log_offset: 0,
    };
    let handle = std::sync::Arc::new(super::PersistHandle {
        path: parking_lot::Mutex::new(Some(persist.clone())),
    });
    handle.mutate(|jobs| {
        jobs.push(mk(1, 100));
        jobs.push(mk(2, 200));
        true
    });

    let sig = tmp.path().join("a_in_closure");
    let sig_in = sig.clone();
    let h1 = std::sync::Arc::clone(&handle);
    let t1 = tokio::task::spawn_blocking(move || {
        h1.mutate(|jobs| {
            std::fs::write(&sig_in, b"in").ok();
            let before = jobs.len();
            jobs.retain(|j| j.id != 1);
            // 挂在 store 前：给 B 留出完整跑完 load→retain→store 的窗口。
            std::thread::sleep(Duration::from_millis(200));
            before != jobs.len()
        });
    });
    // A 已 load（进了闭包）才放 B：修前 B 必然读到 A store 前的旧盘面。
    let deadline = Instant::now() + Duration::from_secs(5);
    while !sig.exists() {
        assert!(
            Instant::now() < deadline,
            "A never entered its mutate closure"
        );
        sleep(Duration::from_millis(5)).await;
    }
    let h2 = std::sync::Arc::clone(&handle);
    let t2 = tokio::task::spawn_blocking(move || {
        h2.mutate(|jobs| {
            let before = jobs.len();
            jobs.retain(|j| j.id != 2);
            before != jobs.len()
        });
    });
    t1.await.expect("cleaner A joins");
    t2.await.expect("cleaner B joins");
    let left = persist_jobs(&persist);
    assert!(
        left.is_empty(),
        "concurrent death-cleaners must not resurrect entries: {left:?}"
    );
}

#[tokio::test]
async fn detach_gate_disabled_rejects_honestly() {
    // 不起进程（闸在 spawn 前拒绝）——不进 TEST_LOCK。
    let tmp = tempfile::tempdir().expect("tempdir");
    let persist = tmp.path().join("registry.json");
    // ① 总闸关（persist 路径在但 enabled=false）。
    let reg = BackgroundProcessRegistry::new()
        .with_log_dir(tmp.path().to_path_buf())
        .with_detach(persist.clone(), false);
    let err = reg
        .start_detached_with_origin("echo x", "/", None, None, Arc::new(Vec::new()))
        .await
        .unwrap_err();
    assert!(
        err.contains("background_detach"),
        "gate-off error should name the config key: {err}"
    );
    // ② 完全未装配（headless/测试形态）。
    let bare = BackgroundProcessRegistry::new();
    let err = bare
        .start_detached_with_origin("echo x", "/", None, None, Arc::new(Vec::new()))
        .await
        .unwrap_err();
    assert!(
        err.contains("not enabled"),
        "unwired registry rejects honestly: {err}"
    );
}

#[tokio::test]
async fn detach_persist_roundtrip_write_and_death_cleanup() {
    let _serial = TEST_LOCK.lock().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let persist = tmp.path().join("registry.json");
    let reg = Arc::new(
        BackgroundProcessRegistry::new()
            .with_log_dir(tmp.path().to_path_buf())
            .with_detach(persist.clone(), true),
    );
    // 长跑任务：记录的存活窗口要盖过下面的断言序列（echo 秒退会被死亡
    // 清理器抢先收档——首版时序实录）。
    let started = reg
        .start_detached_with_origin(detach_long_cmd(), "/", None, None, Arc::new(Vec::new()))
        .await
        .unwrap();
    assert_eq!(started["detached"].as_bool(), Some(true));
    assert_eq!(started["steerable"].as_bool(), Some(false));
    assert!(
        started["note"]
            .as_str()
            .unwrap()
            .contains("survives gateway restarts"),
        "start note explains the detach semantics"
    );
    let id = started["job_id"].as_u64().unwrap();
    let log_path = started["log_path"].as_str().unwrap().to_string();
    assert!(
        !log_path.is_empty(),
        "detach start exposes the tee log path"
    );

    // persist 记录在册：id/pid/cmd/坐标齐全，log_offset 越过头注记（>0）。
    let jobs = persist_jobs(&persist);
    assert_eq!(jobs.len(), 1, "detach start writes exactly one record");
    assert_eq!(jobs[0]["id"].as_u64(), Some(id));
    assert_eq!(jobs[0]["pid"].as_u64(), started["pid"].as_u64());
    let expected_cmd = detach_long_cmd();
    assert_eq!(jobs[0]["cmd"].as_str(), Some(expected_cmd));
    assert!(
        jobs[0]["log_offset"].as_u64().unwrap_or(0) > 0,
        "offset past header"
    );
    assert_eq!(jobs[0]["log_path"].as_str(), Some(log_path.as_str()));

    // 非 detach 任务零漂移：普通 start 不产生记录。
    reg.start("exit 0", "/", false).await.unwrap();
    let _ = wait_done(&reg, id + 1, 15).await;
    assert_eq!(
        persist_jobs(&persist).len(),
        1,
        "non-detach start adds no record"
    );

    // kill → 死亡清理器删记录（盘上不再有活进程条目）。
    reg.kill(id).await.unwrap();
    wait_record_gone(&persist).await;
    assert_eq!(persist_jobs(&persist).len(), 0);
}

#[tokio::test]
async fn adopt_adopts_alive_job_backfills_and_kill_works() {
    let _serial = TEST_LOCK.lock().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let persist = tmp.path().join("registry.json");
    // A：起 detach 任务 → drop（豁免——进程存活）。
    let reg_a = Arc::new(
        BackgroundProcessRegistry::new()
            .with_log_dir(tmp.path().to_path_buf())
            .with_detach(persist.clone(), true),
    );
    let started = reg_a
        .start_detached_with_origin(detach_long_cmd(), "/", None, None, Arc::new(Vec::new()))
        .await
        .unwrap();
    let id = started["job_id"].as_u64().unwrap();
    let pid = started["pid"].as_u64().unwrap() as u32;
    drop(reg_a);
    // Drop 豁免确认：进程还活着。
    sleep(Duration::from_millis(700)).await;
    assert!(pid_alive(pid), "detached job survives registry drop");

    // B（新 gateway 形态）：收养 → 回灌 → kill 生效 → 记录清理。
    let reg_b = Arc::new(
        BackgroundProcessRegistry::new()
            .with_log_dir(tmp.path().to_path_buf())
            .with_detach(persist.clone(), true),
    );
    let adopted = reg_b.adopt_persisted().await;
    assert_eq!(adopted, 1, "alive + fingerprint-matching record is adopted");

    let row = reg_b
        .list()
        .await
        .into_iter()
        .find(|r| r["id"].as_u64() == Some(id))
        .expect("adopted job listed");
    assert_eq!(row["detached"].as_bool(), Some(true));
    assert_eq!(row["running"].as_bool(), Some(true));

    // 回灌：启动后子进程写入的输出（offset 之外）已进内存缓冲。
    let out = reg_b.output(id, 0).await.unwrap();
    assert_eq!(out["detached"].as_bool(), Some(true));
    let chunk = out["chunk"].as_str().unwrap();
    #[cfg(target_os = "windows")]
    assert!(
        !chunk.is_empty(),
        "backfilled ping output present: {chunk:?}"
    );
    #[cfg(not(target_os = "windows"))]
    assert!(
        chunk.contains("adopt_b4_marker"),
        "backfilled marker present: {chunk:?}"
    );

    // 泵接缝（BUG-20270102-005 回归锁）：等泵 ≥1 轮 poll（200ms 间隔）
    // 后重读——tee 头注记不得进模型可见输出（旧行为泵从文件 0 起读，
    // 整个镜像含头注记 + 已回灌段被重复入缓冲）。
    sleep(Duration::from_millis(700)).await;
    let out2 = reg_b.output(id, 0).await.unwrap();
    let chunk2 = out2["chunk"].as_str().unwrap();
    assert!(
        !chunk2.contains("# NemesisBot background job log"),
        "tee header must never leak into model-visible output: {chunk2:?}"
    );

    // kill（无句柄形态的收养监督）→ 进程死 + 记录清理。
    reg_b.kill(id).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while pid_alive(pid) {
        assert!(
            Instant::now() < deadline,
            "adopted kill should reap the pid"
        );
        sleep(Duration::from_millis(100)).await;
    }
    wait_record_gone(&persist).await;
}

#[tokio::test]
async fn tail_pump_resumes_at_start_offset_seam_is_clean() {
    // BUG-20270102-005 回归锁（泵接缝，纯文件级——不起真实进程）：收养
    // 回灌 [log_offset, EOF) 之后泵必须从回灌终点续读。旧行为泵从 0 起
    // = 整个镜像文件（tee 头注记 + 已回灌段）重读一遍进缓冲：头注记污
    // 染模型可见输出 + 重启前输出全量重复 + produced 坐标虚增。
    let tmp = tempfile::tempdir().unwrap();
    let log_path = tmp.path().join("bg_seam.log");
    let header = "# NemesisBot background job log (raw output mirror)\njob: 7\ncmd: x\n\n";
    let body = "line-a\nline-b\n";
    std::fs::write(&log_path, format!("{header}{body}")).unwrap();

    let output = Arc::new(tokio::sync::Mutex::new(OutputBuffer::new(256 * 1024)));
    // 有界回灌的产物形态：坐标对齐 span，缓冲只装尾部。
    output
        .lock()
        .await
        .seed_tail(body.len() as u64, body.as_bytes());
    let status: Arc<tokio::sync::Mutex<Option<JobStatus>>> =
        Arc::new(tokio::sync::Mutex::new(None));
    let start_offset = (header.len() + body.len()) as u64;
    let pump = tokio::spawn(file_tail_pump(
        log_path.clone(),
        output.clone(),
        status.clone(),
        start_offset,
    ));

    // 子进程继续产出：泵下一轮 poll 应只补新字节（"line-c\n"）。
    std::fs::write(&log_path, format!("{header}{body}line-c\n")).unwrap();

    let expected = (body.len() + "line-c\n".len()) as u64;
    let deadline = Instant::now() + Duration::from_secs(5);
    while output.lock().await.produced() < expected {
        assert!(Instant::now() < deadline, "pump never picked up new bytes");
        sleep(Duration::from_millis(50)).await;
    }
    // 退场：置终态（泵先读后查，本轮排干后退出）。
    *status.lock().await = Some(JobStatus {
        exit_code: Some(0),
        success: true,
        killed: false,
    });
    let _ = tokio::time::timeout(Duration::from_secs(5), pump).await;

    // 全量读回：坐标 = 回灌 + 新字节，零头注记零重复。
    let (chunk, _) = output.lock().await.read_chunk(0);
    let text = String::from_utf8_lossy(&chunk).to_string();
    assert_eq!(
        text,
        format!("{body}line-c\n"),
        "seam must be exactly backfill + new bytes"
    );
    assert!(
        !text.contains("# NemesisBot"),
        "tee header must never leak into model-visible output: {text:?}"
    );
}

#[test]
fn read_backfill_tail_clamps_to_tail_with_true_span() {
    // BUG-20270102-005 回归锁（超帽钳位接线）：span > max_output 时只读
    // 尾部 ≤max 字节，但坐标 span 必须报真实 span（首版实现 got==want≠span
    // 落「部分读失败」臂 → produced 缩水成帽值——恰是本修复主打的超帽场
    // 景走错路，此测试钉死）。小文件形态与 IO 短读形态一并覆盖。
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("bg_clamp.log");
    let header = "# NemesisBot background job log (raw output mirror)\n\n";
    // 1MB 体量 > 测试 max=64KB：应只回灌尾部 64KB，坐标=真实 span。
    let body: Vec<u8> = (0..1024 * 1024).map(|i| b'a' + (i % 26) as u8).collect();
    std::fs::write(&path, [header.as_bytes(), body.as_slice()].concat()).unwrap();
    let mut f = std::fs::File::open(&path).unwrap();
    use std::io::Seek;
    // 预 seek 到头注记处：辅助函数必须自带尾窗 seek，不依赖调用方位置
    // （首版漏 seek 读成 span 头部——超帽场景走错位，此行即位置无关钉）。
    f.seek(std::io::SeekFrom::Start(header.len() as u64))
        .unwrap();
    let (span, tail, end) = super::read_backfill_tail(&mut f, header.len() as u64, 64 * 1024);
    assert_eq!(span, body.len() as u64, "coord span must be the TRUE span");
    assert_eq!(tail.len(), 64 * 1024, "tail must clamp to max_output");
    assert_eq!(
        &tail[..],
        &body[body.len() - 64 * 1024..],
        "tail must be the LAST max_output bytes of the span"
    );
    assert_eq!(end, (header.len() + body.len()) as u64, "end = EOF");
    // 端到端接线形态：seed_tail(span, tail) → produced=span、读到尾段。
    let mut buf = OutputBuffer::new(64 * 1024);
    buf.seed_tail(span, &tail);
    assert_eq!(buf.produced(), span);
    let (chunk, skipped) = buf.read_chunk(0);
    assert!(skipped);
    let page_end = (64 * 1024).min(super::MAX_CHUNK_BYTES);
    assert_eq!(
        &chunk[..],
        &body[body.len() - 64 * 1024..body.len() - 64 * 1024 + page_end],
        "offset 0 clamps to dropped and reads the retained tail"
    );
    // 小文件（span ≤ max）：完整读到，坐标同为真实 span。
    std::fs::write(&path, b"ABCD").unwrap();
    let mut f2 = std::fs::File::open(&path).unwrap();
    let (span2, tail2, end2) = super::read_backfill_tail(&mut f2, 0, 64 * 1024);
    assert_eq!(span2, 4);
    assert_eq!(tail2, b"ABCD");
    assert_eq!(end2, 4);
}

#[test]
fn seed_tail_aligns_span_coordinates_and_keeps_tail() {
    // BUG-20270102-005 回归锁（有界回灌坐标）：seed_tail 终态必须与「无
    // 界整读全量 append 后被环形挤掉头部」逐坐标等价——produced=真实
    // span（total_bytes 诚实不缩水）、缓冲只装尾部 ≤max、dropped 补齐。
    let mut buf = OutputBuffer::new(16);
    let tail: Vec<u8> = (0..100u8).collect();
    buf.seed_tail(100, &tail);
    assert_eq!(buf.produced(), 100, "produced must equal true span");
    assert_eq!(buf.buf_bytes().len(), 16, "buffer keeps only tail ≤ max");
    assert_eq!(buf.buf_bytes(), &tail[84..]);
    // 头部钳制：offset 0 读到 dropped 起点，skipped=true。
    let (chunk, skipped) = buf.read_chunk(0);
    assert!(skipped, "offset 0 below dropped must report clamping");
    assert_eq!(chunk, tail[84..]);
    assert_eq!(buf.next_read_offset(0, 16), 100);
    // tail 超过 max：取末尾 max 字节。
    let mut buf2 = OutputBuffer::new(8);
    buf2.seed_tail(50, &tail);
    assert_eq!(buf2.buf_bytes(), &tail[92..]);
    assert_eq!(buf2.produced(), 50);
    // tail 短于 span（部分读失败形态）：全保留，坐标仍对齐 span。
    let mut buf3 = OutputBuffer::new(64);
    buf3.seed_tail(40, &tail[..20]);
    assert_eq!(buf3.buf_bytes(), &tail[..20]);
    assert_eq!(buf3.produced(), 40);
}

#[tokio::test]
async fn adopt_skips_dead_pid_and_cleans_record() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let persist = tmp.path().join("registry.json");
    let log_file = tmp.path().join("bg_1_1.log");
    std::fs::write(&log_file, "stale bytes").unwrap();
    // 手写一条死 pid 记录（探活必失败的大 pid；不走真进程）。
    let rec = serde_json::json!({
        "version": 1,
        "jobs": [{
            "id": 7,
            "pid": 4_294_967_260u64,
            "cmd": "echo whatever",
            "cwd": "/",
            "started_at_unix_ms": 1,
            "log_path": log_file.to_string_lossy(),
            "log_offset": 0
        }]
    });
    std::fs::write(&persist, rec.to_string()).unwrap();
    let reg = BackgroundProcessRegistry::new()
        .with_log_dir(tmp.path().to_path_buf())
        .with_detach(persist.clone(), true);
    assert_eq!(reg.adopt_persisted().await, 0, "dead pid is not adopted");
    assert!(
        persist_jobs(&persist).is_empty(),
        "dead record dropped from disk"
    );
    assert!(
        reg.list().await.is_empty(),
        "no phantom entry in the registry"
    );
}

#[cfg(target_family = "unix")]
#[tokio::test]
async fn adopt_skips_fingerprint_mismatch_and_cleans_record() {
    // PID 复用防御：pid 活着（本测试进程）但命令行指纹不符 → 拒收。
    // Unix 臂（/proc 直读）；Windows 同逻辑走 PowerShell 探针，形态
    // 测试由实机 e2e 覆盖（CI 慢机上 powershell spawn 易碎）。
    let tmp = tempfile::tempdir().expect("tempdir");
    let persist = tmp.path().join("registry.json");
    let rec = serde_json::json!({
        "version": 1,
        "jobs": [{
            "id": 9,
            "pid": std::process::id(),
            "cmd": "no-such-command-fingerprint-xyz",
            "cwd": "/",
            "started_at_unix_ms": 1,
            "log_path": tmp.path().join("bg_2_9.log").to_string_lossy(),
            "log_offset": 0
        }]
    });
    std::fs::write(&persist, rec.to_string()).unwrap();
    let reg = BackgroundProcessRegistry::new()
        .with_log_dir(tmp.path().to_path_buf())
        .with_detach(persist.clone(), true);
    assert_eq!(
        reg.adopt_persisted().await,
        0,
        "fingerprint mismatch rejects"
    );
    assert!(
        persist_jobs(&persist).is_empty(),
        "mismatched record dropped"
    );
}

#[tokio::test]
async fn drop_exempts_detached_jobs() {
    let _serial = TEST_LOCK.lock().await;
    let tmp = tempfile::tempdir().expect("tempdir");
    let persist = tmp.path().join("registry.json");
    let reg = BackgroundProcessRegistry::new()
        .with_log_dir(tmp.path().to_path_buf())
        .with_detach(persist.clone(), true);
    let started = reg
        .start_detached_with_origin(detach_long_cmd(), "/", None, None, Arc::new(Vec::new()))
        .await
        .unwrap();
    let pid = started["pid"].as_u64().unwrap() as u32;
    drop(reg);
    sleep(Duration::from_millis(700)).await;
    assert!(
        pid_alive(pid),
        "registry drop must not kill detached jobs (survival is the feature)"
    );
    // 测试清理：直接树杀残余。
    tree_kill(pid).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    while pid_alive(pid) {
        assert!(Instant::now() < deadline, "cleanup tree_kill should reap");
        sleep(Duration::from_millis(100)).await;
    }
}
