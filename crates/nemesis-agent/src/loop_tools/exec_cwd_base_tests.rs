//! exec 族三工具（exec / run_script / exec_async）cwd 围栏/锚定基准
//! 分裂回归（BUG-20261205-060）。
//!
//! 修复前缺陷：围栏校验按 workspace/<rel> 验界，spawn 却把原始相对串
//! 传给 `Command::current_dir`（按父进程 cwd 解释）——围栏验 A 处、
//! 进程跑 B 处，相对 cwd 可把执行锚出工作区（--local 形态必然分裂）。
//! 修复 = 三工具统一走 `resolve_cwd` 单点（workspace 锚定绝对路径，
//! 围栏校验值即 spawn 锚定值，与 background_start/delegate_start 同源）。
//!
//! 本文件钉两形态：①相对 cwd 实际落在 workspace 内（marker 文件内容
//! 断言，不做路径格式比较；老缺陷形态下进程 cwd 无 sub/marker.txt，
//! 必然 Err 或内容不符）；②界外 cwd 恒拒绝（围栏语义不随修复漂移）。

use super::{AsyncExecTool, ExecTool, RunScriptTool, Tool};
use crate::context::RequestContext;

fn ctx() -> RequestContext {
    RequestContext::new("web", "chat1", "user1", "sess1")
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis_lt_cwd60_{}_{}_{}",
        tag,
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn type_marker_cmd() -> &'static str {
    if cfg!(windows) {
        "type marker.txt"
    } else {
        "cat marker.txt"
    }
}

// ---------------------------------------------------------------------------
// exec：相对 cwd = workspace/<rel>（锚定值与围栏校验值同基准）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn exec_relative_cwd_resolves_against_workspace() {
    let base = temp_dir("exec_ws");
    let ws = base.join("ws");
    let sub = ws.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("marker.txt"), "CWD60").unwrap();

    let tool = ExecTool::new(&ws.to_string_lossy(), true);
    // 相对 cwd：老缺陷按父进程 cwd 解释「sub」（本测试进程 cwd 下无
    // sub/marker.txt）→ spawn 失败或读不到 marker；修复后落在 ws/sub。
    let args = serde_json::json!({"command": type_marker_cmd(), "cwd": "sub"}).to_string();
    let out = tool
        .execute(&args, &ctx())
        .await
        .expect("相对 cwd 必须锚定 workspace 内执行");
    assert!(out.contains("CWD60"), "{out}");
    // 绝对 cwd 臂不回归。
    let args =
        serde_json::json!({"command": type_marker_cmd(), "cwd": sub.to_string_lossy()}).to_string();
    let out = tool.execute(&args, &ctx()).await.unwrap();
    assert!(out.contains("CWD60"), "{out}");
    // 围栏负路径恒拒绝（语义不随修复漂移）。
    let args = serde_json::json!({"command": "echo hi", "cwd": "../outside60"}).to_string();
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("outside workspace"), "{err}");

    let _ = std::fs::remove_dir_all(&base);
}

// ---------------------------------------------------------------------------
// run_script：相对 cwd 同基准（结构化 JSON 契约）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_script_relative_cwd_resolves_against_workspace() {
    let base = temp_dir("rs_ws");
    let ws = base.join("ws");
    let sub = ws.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("marker.txt"), "CWD60").unwrap();

    let tool = RunScriptTool::new(&ws.to_string_lossy(), true);
    let (interpreter, flag, script) = if cfg!(windows) {
        ("cmd", "/C", "type marker.txt")
    } else {
        ("bash", "-c", "cat marker.txt")
    };
    let args = serde_json::json!({
        "interpreter": interpreter, "flag": flag, "script": script, "cwd": "sub",
    })
    .to_string();
    let out = tool
        .execute(&args, &ctx())
        .await
        .expect("相对 cwd 必须锚定 workspace 内执行");
    let parsed: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(parsed["exit_code"], 0, "{out}");
    assert!(
        parsed["stdout"].as_str().unwrap().contains("CWD60"),
        "{out}"
    );
    // 围栏负路径恒拒绝。
    let args = serde_json::json!({
        "interpreter": interpreter, "flag": flag, "script": script,
        "cwd": "../outside60",
    })
    .to_string();
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("outside workspace"), "{err}");

    let _ = std::fs::remove_dir_all(&base);
}

// ---------------------------------------------------------------------------
// exec_async：相对 working_dir 同基准（效果面断言：proof 文件落 workspace）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn exec_async_relative_cwd_anchors_workspace() {
    let base = temp_dir("ax_ws");
    let ws = base.join("ws");
    let sub = ws.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("marker.txt"), "CWD60").unwrap();

    let tool = AsyncExecTool::new(&ws.to_string_lossy(), true);
    let (copy_cmd, proof) = if cfg!(windows) {
        ("copy marker.txt proof.txt", "proof.txt")
    } else {
        ("cp marker.txt proof.txt", "proof.txt")
    };
    let args = serde_json::json!({
        "command": copy_cmd, "working_dir": "sub", "wait_seconds": 1,
    })
    .to_string();
    let out = tool
        .execute(&args, &ctx())
        .await
        .expect("相对 working_dir 必须锚定 workspace 内执行");
    assert!(
        !out.contains("Access denied"),
        "界内相对 cwd 不得拒绝：{out}"
    );
    // BUG-20261208-063：效果断言与 wait 窗口解耦（轮询 30s）——timeout 臂合法、子进程后台落盘。
    let landed = sub.join(proof);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while !landed.is_file() && std::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        landed.is_file(),
        "proof 必须落在 workspace/sub（实际执行锚点证据）：{out}"
    );
    assert_eq!(std::fs::read_to_string(&landed).unwrap(), "CWD60");
    // 围栏负路径恒拒绝。
    let args = serde_json::json!({"command": copy_cmd, "working_dir": "../outside60"}).to_string();
    let err = tool.execute(&args, &ctx()).await.unwrap_err();
    assert!(err.contains("outside workspace"), "{err}");

    let _ = std::fs::remove_dir_all(&base);
}
