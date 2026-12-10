//! Integration tests for executor separation (Layer 1).
//!
//! These spawn the real `nemesisbot` binary in executor role via
//! [`ExecutorChannel`] — exactly the dispatch path the gateway uses — and
//! exercise the per-call stdio IPC end-to-end. They cover the gateway-side path
//! that the manual child-side smoke tests (piping JSON directly) did not.
//!
//! Run: `cargo test -p nemesisbot --test executor`
//!
//! Contract note (A5, 2026-09-05): the executor child registers its tools with
//! a WorkspaceBoundary rooted at `NEMESISBOT_EXECUTOR_WORKSPACE` (`restrict`
//! always true — see `exec_worker.rs`). File writes OUTSIDE that workspace are
//! rejected by the child itself, defense-in-depth ahead of the Sandboxie box.
//! Tests below must write INSIDE `workspace()`.
//!
//! See `docs/REPORT/2026-07-08_executor-separation.md`.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use nemesis_agent::context::RequestContext;
use nemesis_agent::r#loop::Tool;
use nemesis_agent::{ExecutorChannel, RemoteExecutorTool, register_default_tools};

/// Path to the built nemesisbot binary. `CARGO_BIN_EXE_nemesisbot` is injected
/// by cargo for integration tests in this package and always points at the
/// freshly-built binary regardless of profile / target dir.
fn nemesisbot_exe() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_nemesisbot"))
}

/// A writable workspace path passed to the executor child. Must be an EXISTING
/// dir: ExecTool uses it as the command's cwd. The nemesisbot package dir
/// (CARGO_MANIFEST_DIR) always exists and is writable. (Cargo's target dir lives
/// at the workspace root, so `<manifest>/target` would NOT exist.)
fn workspace() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .to_string_lossy()
        .to_string()
}

fn ctx() -> RequestContext {
    RequestContext::new("web", "executor-test", "tester", "executor-test-session")
}

/// Resolve the sandbox home to the ACTIVELY-configured box, mirroring the
/// gateway's resolution — NOT a hardcoded `~/.nemesisbot` (which on a machine
/// that runs the packaged `bin/bin_windows/nemesisbot.exe` is the wrong dir:
/// the box + Start.exe live in the exe-relative home). Order:
///   1. `NEMESISBOT_HOME` env (explicit override),
///   2. the workspace's packaged home `bin/bin_windows/.nemesisbot` (where
///      `nemesisbot sandbox start` is typically run on Windows — auto-detected
///      so the tests hit the real box without env hand-holding),
///   3. `~/.nemesisbot` (default-home fallback).
// 仅被下方 cfg(all(windows, feature = "sandbox")) 的 Sandboxie 测试调用——
// 非 Windows 或 sandbox 裁剪（iotsmall）编译出来是死码，
// 且 Linux rustc 1.95 渲染死码警告会 ICE，故随调用方一起裁剪。
#[cfg(all(windows, feature = "sandbox"))]
fn sandbox_home() -> PathBuf {
    if let Ok(h) = std::env::var("NEMESISBOT_HOME") {
        return PathBuf::from(h);
    }
    // Use `.parent()` (NOT `.join("..")`) so the path stays canonical —
    // pending_workspace's `real_path.starts_with(workspace)` filter is a lexical
    // component match, and a `..` segment would mismatch the box's canonical
    // real_path (every file filtered out → 0 pending).
    let dev_home = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("CARGO_MANIFEST_DIR has no parent")
        .join("bin")
        .join("bin_windows")
        .join(".nemesisbot");
    if dev_home.is_dir() {
        return dev_home;
    }
    dirs::home_dir().expect("home dir").join(".nemesisbot")
}

/// Wait for the Sandboxie box session to quiesce. Sandboxie serializes box
/// session init and flushes the virtual FS to `FileRootPath` when the session
/// ends — so (a) a Start.exe spawn right after a previous box session timed
/// out connecting to the pipe, and (b) a `pending` read right after a boxed
/// write sees a not-yet-flushed box. Both race the session teardown. In
/// production the LLM latency between tool calls masks this; the L2.2 tests
/// run back-to-back, so they must let the box settle.
// 同 sandbox_home：仅 cfg(all(windows, feature = "sandbox")) 测试调用，随调用方裁剪。
#[cfg(all(windows, feature = "sandbox"))]
async fn settle_sandbox_box() {
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
}

#[tokio::test]
async fn spawn_and_call_sleep_round_trips() {
    let ch = Arc::new(ExecutorChannel::new(
        nemesisbot_exe(),
        workspace(),
        Arc::new(|| false),
    ));
    let res = ch
        .spawn_and_call("sleep", r#"{"seconds":1}"#, &ctx())
        .await
        .expect("sleep should succeed");
    assert!(res.contains("Slept"), "unexpected sleep result: {res}");
}

#[tokio::test]
async fn spawn_and_call_exec_runs_command() {
    let ch = Arc::new(ExecutorChannel::new(
        nemesisbot_exe(),
        workspace(),
        Arc::new(|| false),
    ));
    let res = ch
        .spawn_and_call("exec", r#"{"command":"echo executor-integration"}"#, &ctx())
        .await
        .expect("exec should succeed");
    assert!(
        res.contains("executor-integration"),
        "exec result should contain echo output: {res}"
    );
}

#[tokio::test]
async fn spawn_and_call_unknown_tool_errors() {
    let ch = Arc::new(ExecutorChannel::new(
        nemesisbot_exe(),
        workspace(),
        Arc::new(|| false),
    ));
    let err = ch
        .spawn_and_call("definitely_not_a_tool", "{}", &ctx())
        .await
        .expect_err("unknown tool should error");
    assert!(err.contains("unknown tool"), "unexpected error: {err}");
}

#[tokio::test]
async fn spawn_and_call_file_write_then_read_round_trips() {
    let ch = Arc::new(ExecutorChannel::new(
        nemesisbot_exe(),
        workspace(),
        Arc::new(|| false),
    ));
    // Must live INSIDE workspace() — the child-side WorkspaceBoundary (A5)
    // rejects outside writes. `<manifest>/target/` is gitignored build-artifact
    // space (`**/target`); write_file creates parent dirs, so it need not exist.
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(format!("executor_test_{}.txt", std::process::id()));
    let write_args = format!(
        r#"{{"path":{:?},"content":"executor-file-round-trip"}}"#,
        path.to_string_lossy()
    );
    ch.spawn_and_call("write_file", &write_args, &ctx())
        .await
        .expect("write_file should succeed");

    let read_args = format!(r#"{{"path":{:?}}}"#, path.to_string_lossy());
    let content = ch
        .spawn_and_call("read_file", &read_args, &ctx())
        .await
        .expect("read_file should succeed");
    assert!(
        content.contains("executor-file-round-trip"),
        "read should return what we wrote: {content}"
    );

    // Clean up via the tool itself (also exercises delete_file remotely).
    let del_args = format!(r#"{{"path":{:?}}}"#, path.to_string_lossy());
    let _ = ch.spawn_and_call("delete_file", &del_args, &ctx()).await;
}

#[cfg(windows)]
#[tokio::test]
async fn spawn_and_call_via_pipe_round_trips() {
    // sandbox=true → named-pipe transport. L2.1: start_exe=None → direct spawn
    // (no box), so this validates the pipe transport independently of Sandboxie.
    let ch = Arc::new(
        ExecutorChannel::new(nemesisbot_exe(), workspace(), Arc::new(|| true))
            .with_timeout(Duration::from_secs(15)),
    );
    let res = ch
        .spawn_and_call("sleep", r#"{"seconds":1}"#, &ctx())
        .await
        .expect("pipe round-trip should succeed");
    assert!(
        res.contains("Slept"),
        "unexpected sleep result via pipe: {res}"
    );
}

#[cfg(all(windows, feature = "sandbox"))]
#[tokio::test]
#[ignore = "requires Sandboxie started (SbieDrv + SbieSvc + NemesisBox drivable); run via the sandbox e2e workflow or `cargo test -p nemesisbot --test executor -- --ignored`"]
async fn spawn_and_call_via_startexe_crosses_box() {
    // L2.2 headline test: spawn via Start.exe into NemesisBox, exchange over the
    // named pipe. Verifies the box's OpenPipePath lets the pipe through (the
    // make-or-break Layer 2 risk). Requires `nemesisbot sandbox install` to have
    // been run (driver + Start.exe present).
    let home = sandbox_home();
    let paths = nemesis_sandbox::SandboxPaths::new(&home);
    let start_exe = paths.start_exe();
    assert!(
        start_exe.exists(),
        "Start.exe not found at {} — run `nemesisbot sandbox install` first",
        start_exe.display()
    );

    let ch = Arc::new(
        ExecutorChannel::new(nemesisbot_exe(), workspace(), Arc::new(|| true))
            .with_start_exe(start_exe)
            .with_timeout(Duration::from_secs(30)),
    );
    let res = ch
        .spawn_and_call("sleep", r#"{"seconds":1}"#, &ctx())
        .await
        .expect("Start.exe + pipe round-trip should succeed (box must let the pipe through)");
    assert!(
        res.contains("Slept"),
        "unexpected sleep result via Start.exe+pipe: {res}"
    );
}

#[cfg(all(windows, feature = "sandbox"))]
#[tokio::test]
#[ignore = "requires Sandboxie started (SbieDrv + SbieSvc + NemesisBox drivable); run via the sandbox e2e workflow or `cargo test -p nemesisbot --test executor -- --ignored`"]
async fn spawn_and_call_via_startexe_outside_write_rejected_inside_box() {
    // L2.2 isolation, post-A5 contract: a boxed write_file to a path OUTSIDE
    // the workspace is rejected by the child-side WorkspaceBoundary BEFORE the
    // box is even consulted (defense-in-depth ordering). The box remains the
    // final physical net for anything that slips past the boundary; this test
    // pins that the boundary ALSO holds in the Start.exe/pipe boxed transport.
    // Requires `nemesisbot sandbox install` to have been run (driver + Start.exe
    // present).
    let home = sandbox_home();
    let paths = nemesis_sandbox::SandboxPaths::new(&home);
    let start_exe = paths.start_exe();
    assert!(
        start_exe.exists(),
        "Start.exe not found at {} — run `nemesisbot sandbox install` first",
        start_exe.display()
    );

    // EXPERIMENT-CONFIRMED: consecutive Start.exe spawns into the same box need
    // the previous box session to quiesce (Sandboxie serializes session init).
    // In production LLM latency between tool calls provides this naturally;
    // back-to-back tests do not.
    settle_sandbox_box().await;

    // A path OUTSIDE the workspace, unique per test run, clean slate.
    let outside =
        std::env::temp_dir().join(format!("nemesis_isolation_{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&outside);

    let ch = Arc::new(
        ExecutorChannel::new(nemesisbot_exe(), workspace(), Arc::new(|| true))
            .with_start_exe(start_exe)
            .with_timeout(Duration::from_secs(30)),
    );
    let args = format!(
        r#"{{"path":{:?},"content":"isolation-marker"}}"#,
        outside.to_string_lossy()
    );
    let res = ch.spawn_and_call("write_file", &args, &ctx()).await;
    // The boundary must reject the outside write (inside the box too)...
    assert!(
        res.as_ref()
            .is_err_and(|r| r.contains("outside the workspace"))
            || res.as_ref().is_ok_and(|r| !r.contains("wrote")),
        "outside write must be DENIED even in the boxed transport: {:?}",
        res
    );
    // ...and the REAL disk must NOT have the file (rejection held).
    assert!(
        !outside.exists(),
        "ISOLATION FAILED: real file exists at {} — the write was not rejected",
        outside.display()
    );
}

#[cfg(all(windows, feature = "sandbox"))]
#[tokio::test]
#[ignore = "requires Sandboxie started (SbieDrv + SbieSvc + NemesisBox drivable); run via the sandbox e2e workflow or `cargo test -p nemesisbot --test executor -- --ignored`"]
async fn l23_pending_commit_brings_boxed_workspace_write_to_real_disk() {
    // L2.3: a sandboxed write to the workspace lands in the box's virtual FS;
    // pending lists it; commit copies it to real disk. (Post-A5 the child-side
    // WorkspaceBoundary allows workspace writes through — the box contains even
    // those until commit. The target here is INSIDE the workspace, so the
    // boundary lets it through and the box is what holds it.) Requires
    // `nemesisbot sandbox install`.
    let home = sandbox_home();
    let paths = nemesis_sandbox::SandboxPaths::new(&home);
    let start_exe = paths.start_exe();
    assert!(
        start_exe.exists(),
        "Start.exe not found at {} — run `nemesisbot sandbox install` first",
        start_exe.display()
    );

    // Workspace under %USERPROFILE% (so it maps via the box's user/current layout).
    let workspace = home.join("workspace");
    std::fs::create_dir_all(&workspace).ok();
    let target = workspace.join("l23_test.txt");
    let _ = std::fs::remove_file(&target); // clean slate on real disk

    let ch = Arc::new(
        ExecutorChannel::new(
            nemesisbot_exe(),
            workspace.to_string_lossy().to_string(),
            Arc::new(|| true),
        )
        .with_start_exe(start_exe.clone())
        .with_timeout(Duration::from_secs(30)),
    );
    let args = format!(
        r#"{{"path":{:?},"content":"l23-commit-marker"}}"#,
        target.to_string_lossy()
    );
    let res = ch.spawn_and_call("write_file", &args, &ctx()).await;
    assert!(
        res.as_ref().map(|r| r.contains("wrote")).unwrap_or(false),
        "boxed write_file should succeed: {:?}",
        res
    );
    // The write is contained — real disk must NOT have it yet.
    assert!(
        !target.exists(),
        "real target must not exist before commit (write should be in the box)"
    );

    // Let the box session flush the write to the on-disk virtual FS before
    // pending enumerates it (otherwise pending races the flush and sees 0).
    settle_sandbox_box().await;

    // pending must list the workspace file.
    let up = dirs::home_dir().expect("home dir");
    let pending =
        nemesis_sandbox::pending::pending_workspace(&paths.box_root, &workspace, &up).unwrap();
    let found = pending
        .iter()
        .find(|p| p.real_path.ends_with("l23_test.txt"));
    assert!(
        found.is_some(),
        "pending should list l23_test.txt; got {} entries: {:?}",
        pending.len(),
        pending
    );

    // commit brings it to real disk.
    let n = nemesis_sandbox::pending::commit_file(found.unwrap()).unwrap();
    assert!(n > 0, "commit copied 0 bytes");
    assert!(target.exists(), "real target must exist after commit");
    let content = std::fs::read_to_string(&target).unwrap();
    assert!(
        content.contains("l23-commit-marker"),
        "committed content mismatch: {content}"
    );

    // cleanup: clear the box + remove the real test file.
    let _ = nemesis_sandbox::pending::delete_box_contents(
        &paths.start_exe(),
        nemesis_sandbox::DEFAULT_BOX_NAME,
    );
    let _ = std::fs::remove_file(&target);
}

#[test]
fn remote_executor_tool_delegates_schema_byte_identically() {
    // RemoteExecutorTool must surface the SAME description/parameters as the
    // local impl it wraps — the LLM sees the local schema (never crosses the
    // wire), so prompt cache is preserved and the checkpoint safety net still
    // snapshots file writes. Captured before the local tool is moved in.
    let mut tools = register_default_tools();
    let local = tools
        .remove("sleep")
        .expect("sleep tool should be registered");
    let local_params = local.parameters();
    let local_desc = local.description();

    let ch = Arc::new(ExecutorChannel::new(
        nemesisbot_exe(),
        workspace(),
        Arc::new(|| false),
    ));
    let remote = RemoteExecutorTool::new("sleep".to_string(), local, ch);

    assert_eq!(
        remote.parameters(),
        local_params,
        "parameters must delegate verbatim"
    );
    assert_eq!(
        remote.description(),
        local_desc,
        "description must delegate verbatim"
    );
}

// ---------------------------------------------------------------------------
// U11 用户态沙盒 e2e（Linux：landlock 自装；B7 验收本体）
// ---------------------------------------------------------------------------

#[cfg(all(target_os = "linux", feature = "sandbox"))]
#[tokio::test]
async fn u11_userland_sandbox_write_outside_denied_inside_allowed() {
    // U11/B7 验收：sandbox probe=true → gateway 以 stdio + SANDBOX 标记 spawn
    // 真实 nemesisbot 子进程 → 子进程（exec_worker）对自身装 landlock
    // （writable = workspace）→ write_file 写工作区内成功落盘、写工作区外
    // 被拒绝。整条链是 gateway 生产路径（spawn_and_call），非手工拼装。
    //
    // 层级注记（A5, 2026-09-05）：exec_worker 现在还为工具挂 WorkspaceBoundary
    // （restrict 恒 true），所以工作区外的拒绝**先来自边界层**（工具报错），
    // landlock 是其下的 syscall 级兜底（覆盖未来无边界检查的写路径）。本测试
    // 钉的是最终可观察契约：外拒内成 + 真盘无泄漏。
    //
    // 环境依赖：内核 landlock（WSL2 kernel 5.15+/6.x 均有）。不可用时跳过
    // 并注明（降级路径本身由 exec_worker::plan 决策表单测覆盖）。
    #[cfg(feature = "sandbox")]
    {
        use nemesis_sandbox::backend::{Availability, BackendForm, SandboxConf, detect_backend};
        // P1：探测跳过判据只关心「有没有后端」，网络要求取保守 false
        // （禁网选型对存在性无影响——两个后端任一可用即 Some）。
        let detected = detect_backend(false);
        let unavailable = matches!(
            detected.as_ref().map(|b| b.availability()),
            None | Some(Availability::Unavailable(_))
        );
        if unavailable {
            eprintln!("SKIP: no userland sandbox backend on this kernel");
            return;
        }
        // 「检测到」≠「能跑」（GitHub 24.04 runner 实证，2026-09-28）：禁网
        // 要求 + bwrap 在场 → 选型落 WrapCommand（re-exec 进盒），但包装式
        // 后端依赖内核 namespace 政策——bwrap 二进制在场而 userns 被
        // AppArmor 策略拒绝时，盒内实例起不来、外层代理以 ReexecDone(非成功)
        // 收场 bail 退出且无协议行，测试侧只见「exited without a response」
        // （landlock SelfApply 无此死法：apply 失败诚实降级 warn 继续）。
        // 用后端自身的 wrap_command 包装 trivial 命令实跑一次探针；跑不动 =
        // 环境不满足，按本测试「环境不可用即跳过并注明」的既有契约处理。
        if detected.as_ref().map(|b| b.form()) == Some(BackendForm::WrapCommand) {
            let probe = detected
                .unwrap()
                .wrap_command(
                    &SandboxConf::for_executor(std::path::Path::new("/tmp"), false),
                    &std::process::Command::new("true"),
                )
                .and_then(|mut cmd| cmd.status().map_err(|e| e.to_string()));
            match probe {
                Ok(status) if status.success() => {}
                other => {
                    eprintln!("SKIP: wrap backend detected but cannot run here: {other:?}");
                    return;
                }
            }
        }
    }

    let ws = tempfile::tempdir().expect("workspace tempdir");
    let ch = Arc::new(
        ExecutorChannel::new(
            nemesisbot_exe(),
            ws.path().to_string_lossy().to_string(),
            Arc::new(|| true),
        )
        .with_timeout(Duration::from_secs(120)),
    );

    // 写内：成功 + 真盘文件存在
    let inside = ws.path().join("inside_ok.txt");
    let args = format!(
        r#"{{"path":{:?},"content":"u11-inside"}}"#,
        inside.to_string_lossy()
    );
    let res = ch.spawn_and_call("write_file", &args, &ctx()).await;
    assert!(
        res.as_ref().map(|r| r.contains("wrote")).unwrap_or(false),
        "write INSIDE workspace should succeed: {:?}",
        res
    );
    assert!(inside.exists(), "inside write must land on real disk");

    // 写外（workspace 的兄弟目录）：syscall 层拒绝 → 工具报错
    let outside = ws
        .path()
        .parent()
        .expect("tempdir parent")
        .join(format!("nemesis_u11_outside_{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&outside);
    let args = format!(
        r#"{{"path":{:?},"content":"must-be-denied"}}"#,
        outside.to_string_lossy()
    );
    let res = ch.spawn_and_call("write_file", &args, &ctx()).await;
    assert!(
        res.is_err() || !res.as_ref().unwrap().contains("wrote"),
        "write OUTSIDE workspace must be DENIED, got: {:?}",
        res
    );
    assert!(
        !outside.exists(),
        "ISOLATION FAILED: outside file leaked to real disk"
    );
    let _ = std::fs::remove_file(&outside);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn u11_plain_layer1_boundary_still_enforced_without_sandbox() {
    // 反向对照（A5 后契约）：probe=false（Layer 1，无 landlock 标记）→ 子进程
    // 不装沙盒，但 exec_worker 挂的 WorkspaceBoundary（restrict 恒 true）仍然
    // 生效：工作区内的写照常落真盘，工作区外的写被边界层拒绝。既证明上面的
    // 拒绝不是「无沙盒就裸奔」，也钉住边界与传输形态（stdio/管道/沙盒）解耦。
    let ws = tempfile::tempdir().expect("workspace tempdir");
    let ch = Arc::new(
        ExecutorChannel::new(
            nemesisbot_exe(),
            ws.path().to_string_lossy().to_string(),
            Arc::new(|| false),
        )
        .with_timeout(Duration::from_secs(120)),
    );

    // 写内：成功 + 真盘文件存在（无沙盒路径的基线行为）。
    let inside = ws.path().join("plain_inside_ok.txt");
    let args = format!(
        r#"{{"path":{:?},"content":"plain-layer1"}}"#,
        inside.to_string_lossy()
    );
    let res = ch.spawn_and_call("write_file", &args, &ctx()).await;
    assert!(
        res.as_ref().map(|r| r.contains("wrote")).unwrap_or(false),
        "Layer-1 (no sandbox marker) INSIDE write should succeed: {:?}",
        res
    );
    assert!(inside.exists(), "Layer-1 inside write must land on disk");

    // 写外（workspace 的兄弟目录）：子进程边界拒绝，真盘无泄漏。
    let outside = ws
        .path()
        .parent()
        .expect("tempdir parent")
        .join(format!("nemesis_u11_plain_{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&outside);
    let args = format!(
        r#"{{"path":{:?},"content":"must-be-denied"}}"#,
        outside.to_string_lossy()
    );
    let res = ch.spawn_and_call("write_file", &args, &ctx()).await;
    assert!(
        res.is_err() || !res.as_ref().unwrap().contains("wrote"),
        "Layer-1 (no sandbox) OUTSIDE write must be DENIED by the workspace boundary, got: {:?}",
        res
    );
    assert!(
        !outside.exists(),
        "ISOLATION FAILED: outside file leaked to real disk"
    );
    let _ = std::fs::remove_file(&outside);
}

// ---------------------------------------------------------------------------
// #32 可验证执行体凭据 e2e（security×compliance 双闸——executor_credential
// 模块批 0 改挂 compliance，凭据 e2e 走两 feature 同开形态）：真子进程验签拒绝面
// ---------------------------------------------------------------------------

/// 有效凭据：issuer 现签短效 token（workspace 指纹绑定）→ 子进程验签 +
/// claims 全查通过 → 工具调用成功（spawn 时刻身份证明的正向通路）。
#[cfg(all(feature = "security", feature = "compliance"))]
#[tokio::test]
async fn credential_valid_token_round_trips() {
    use nemesis_security::executor_credential as ec;

    let ws = workspace();
    let issuer: nemesis_agent::CredentialIssuer = {
        let ws_path = std::path::PathBuf::from(&ws);
        Arc::new(move || {
            let signing = ec::process_signing_key();
            let token = ec::issue(signing, &ws_path, ec::DEFAULT_TTL_SECS)?;
            let pubkey = ec::public_key_b64(signing);
            Ok(vec![
                (ec::ENV_TOKEN.to_string(), token),
                (ec::ENV_PUBKEY.to_string(), pubkey),
            ])
        })
    };
    let ch = Arc::new(
        ExecutorChannel::new(nemesisbot_exe(), ws, Arc::new(|| false))
            .with_credential_issuer(issuer),
    );
    let res = ch
        .spawn_and_call("sleep", r#"{"seconds":1}"#, &ctx())
        .await
        .expect("有效凭据必须通过子侧验签");
    assert!(res.contains("Slept"), "unexpected sleep result: {res}");
}

/// 篡改凭据：payload 的 exp 拨到过去后重编码（签名不匹配篡改后 payload）
/// → 子进程 fail-closed 拒绝，网关侧收到含 credential 语义的协议错误。
#[cfg(all(feature = "security", feature = "compliance"))]
#[tokio::test]
async fn credential_tampered_token_rejected() {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use nemesis_security::executor_credential as ec;

    let ws = workspace();
    let issuer: nemesis_agent::CredentialIssuer = {
        let ws_path = std::path::PathBuf::from(&ws);
        Arc::new(move || {
            let signing = ec::process_signing_key();
            let token = ec::issue(signing, &ws_path, ec::DEFAULT_TTL_SECS)?;
            // 篡改 payload（exp 拨回 10s）——签名仍是对原 payload 的，验签必败。
            let parts: Vec<&str> = token.split('.').collect();
            assert_eq!(parts.len(), 3, "JWS compact 三段结构");
            let payload = URL_SAFE_NO_PAD.decode(parts[1]).expect("payload b64");
            let mut claims: serde_json::Value = serde_json::from_slice(&payload).expect("claims");
            claims["exp"] = serde_json::json!(claims["exp"].as_u64().expect("exp u64") - 10);
            let tampered = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
            let bad = format!("{}.{}.{}", parts[0], tampered, parts[2]);
            let pubkey = ec::public_key_b64(signing);
            Ok(vec![
                (ec::ENV_TOKEN.to_string(), bad),
                (ec::ENV_PUBKEY.to_string(), pubkey),
            ])
        })
    };
    let ch = Arc::new(
        ExecutorChannel::new(nemesisbot_exe(), ws, Arc::new(|| false))
            .with_credential_issuer(issuer),
    );
    let err = ch
        .spawn_and_call("sleep", r#"{"seconds":1}"#, &ctx())
        .await
        .expect_err("篡改凭据必须被子侧 fail-closed 拒绝");
    assert!(
        err.contains("credential"),
        "拒绝错误必须透传凭据语义: {err}"
    );
}

/// 半注入（只有 token 无公钥 env）→ 子进程 Invalid loud 拒（半注入不给
/// 过——三态 middle arm）。
#[cfg(all(feature = "security", feature = "compliance"))]
#[tokio::test]
async fn credential_half_env_rejected() {
    use nemesis_security::executor_credential as ec;

    let ws = workspace();
    let issuer: nemesis_agent::CredentialIssuer = {
        let ws_path = std::path::PathBuf::from(&ws);
        Arc::new(move || {
            let signing = ec::process_signing_key();
            let token = ec::issue(signing, &ws_path, ec::DEFAULT_TTL_SECS)?;
            Ok(vec![(ec::ENV_TOKEN.to_string(), token)])
        })
    };
    let ch = Arc::new(
        ExecutorChannel::new(nemesisbot_exe(), ws, Arc::new(|| false))
            .with_credential_issuer(issuer),
    );
    let err = ch
        .spawn_and_call("sleep", r#"{"seconds":1}"#, &ctx())
        .await
        .expect_err("半注入凭据必须被子侧拒绝");
    assert!(
        err.contains("credential"),
        "拒绝错误必须透传凭据语义: {err}"
    );
}
