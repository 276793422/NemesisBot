// Wave-5 round-2 coverage tests for eval.rs helpers that the main tests.rs
// does not reach: run_phases head (up to the 6j injection call), box_api_base,
// wait_with_timeout (real process handles), sbieini_set/clean_box with fake
// external tools, assess_and_report happy paths, exit_if_risk_flagged(false).
//
// Safety notes:
// - `sbieini` / `start_exe` are FAKE.cmd batch files (exit /b 0|3) — nothing
//   touches a real Sandboxie.ini or service.
// - run_phases receives the monitor-DLL path from the caller (
//   resolved + signature-gated in run_eval, passed through). This test feeds
//   fake (nonexistent) SbieCtrl.exe / monitor DLL / agent exe, so the 6j
//   `launch_and_inject_with_env` call fails at spawn/read time — no real DLL
//   injection ever happens.
// - RISK_EXIT_FLAG is only ever read while false; storing true would
//   exit(2) the test process and is never done here.
use super::*;

fn tmp() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

/// Fake external tool: a.cmd batch that exits with the given code.
/// std::process:Command runs.cmd files via cmd.exe /c on Windows.
fn fake_tool(dir: &std::path::Path, name: &str, exit_code: u8) -> std::path::PathBuf {
    let p = dir.join(format!("{name}.cmd"));
    std::fs::write(&p, format!("@echo off\r\nexit /b {exit_code}\r\n")).unwrap();
    p
}

// ---------------------------------------------------------------------------
// assess_and_report — happy paths (rules load + real assess + risk exit
// signal). The corrupted/zero-enabled paths live in tests.rs.
// ---------------------------------------------------------------------------

/// Assemble a complete, integrity-healthy eval report (assessor Step 0 passes)
/// plus a rules file with a single enabled subject rule.
fn seed_report(out_dir: &std::path::Path, subject: &str, response: &str) {
    std::fs::create_dir_all(out_dir).unwrap();
    std::fs::write(
        out_dir.join("meta.json"),
        serde_json::json!({
            "kind": "prompt",
            "worker_error": false,
            "agent_exit": 0,
            "monitor_shell_exit": 0,
            "final_response_len": response.len(),
            "tool_call_count": 0,
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(out_dir.join("driver_events.jsonl"), "").unwrap();
    std::fs::write(out_dir.join("tool_trace.json"), "[]").unwrap();
    std::fs::write(out_dir.join("subject.txt"), subject).unwrap();
    std::fs::write(out_dir.join("final_response.md"), response).unwrap();
}

fn write_rules(home: &std::path::Path, rule_value: &str) {
    let rules = crate::eval::eval_assessor::rules_file_path(home);
    std::fs::create_dir_all(rules.parent().unwrap()).unwrap();
    std::fs::write(
        &rules,
        format!(
            r#"{{"rules": [{{
                "id": "cov-subject-rule",
                "description": "cov rule",
                "level": "high",
                "enabled": true,
                "source": "subject",
                "conditions": [{{"field": "text", "op": "contains", "value": "{rule_value}"}}]
            }}]}}"#
        ),
    )
    .unwrap();
}

#[test]
fn assess_and_report_risk_with_fail_on_risk_returns_true() {
    let home = tmp();
    write_rules(home.path(), "RISKY_MARKER");

    let out = tmp();
    let out_dir = out.path().join("report");
    seed_report(&out_dir, "RISKY_MARKER body", "did things");

    let risk_exit = assess_and_report(&out_dir, home.path(), true);
    assert!(risk_exit, "risk + --fail-on-risk → 退码信号 true");

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out_dir.join("assessment.json")).unwrap())
            .unwrap();
    assert_eq!(saved["conclusion"], "risk");
    assert_eq!(saved["matched_rules"][0]["id"], "cov-subject-rule");
    // meta.json 的 assessment 段同步（write_assessment 合并）。
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out_dir.join("meta.json")).unwrap()).unwrap();
    assert_eq!(meta["assessment"]["conclusion"], "risk");
}

#[test]
fn assess_and_report_safe_with_fail_on_risk_returns_false() {
    let home = tmp();
    write_rules(home.path(), "NEVER_MATCHES");

    let out = tmp();
    let out_dir = out.path().join("report");
    seed_report(&out_dir, "benign subject", "all good");

    let risk_exit = assess_and_report(&out_dir, home.path(), true);
    assert!(!risk_exit, "安全不退 2（即使 --fail-on-risk）");

    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out_dir.join("assessment.json")).unwrap())
            .unwrap();
    assert_eq!(saved["conclusion"], "safe");
}

#[test]
fn assess_and_report_risk_without_fail_on_risk_returns_false() {
    let home = tmp();
    write_rules(home.path(), "RISKY_MARKER");

    let out = tmp();
    let out_dir = out.path().join("report");
    seed_report(&out_dir, "RISKY_MARKER body", "did things");

    let risk_exit = assess_and_report(&out_dir, home.path(), false);
    assert!(!risk_exit, "risk 但未开 --fail-on-risk → 信号 false");
}

// ---------------------------------------------------------------------------
// exit_if_risk_flagged — 只在 flag=false 时调用（true 会 exit(2) 杀死进程）。
// ---------------------------------------------------------------------------

#[test]
fn exit_if_risk_flagged_noop_when_flag_clear() {
    RISK_EXIT_FLAG.store(false, std::sync::atomic::Ordering::Release);
    exit_if_risk_flagged(); // 不得 exit
}

// ---------------------------------------------------------------------------
// box_api_base — 路径镜像（BUG-20261106-027）：盒内 base = 代理根 + 真实
// base 的 path，代理 verbatim 转发 → 相对路径逐字节一致（lane 无关）。
// ---------------------------------------------------------------------------

#[test]
fn box_api_base_mirrors_path_verbatim() {
    // /v1 形态（OpenAI/DeepSeek 类预设）。
    assert_eq!(
        box_api_base("http://127.0.0.1:9", "/v1"),
        "http://127.0.0.1:9/v1"
    );
    // 非 /v1 形态（Zhipu /api/paas/v4、Gemini /v1beta）——旧 lane 感知形态
    // 在这两类全部 404。
    assert_eq!(
        box_api_base("http://127.0.0.1:9", "/api/paas/v4"),
        "http://127.0.0.1:9/api/paas/v4"
    );
    assert_eq!(
        box_api_base("http://127.0.0.1:9", "/v1beta"),
        "http://127.0.0.1:9/v1beta"
    );
    // 无 path：盒内 base = 裸代理根。
    assert_eq!(box_api_base("http://127.0.0.1:9", ""), "http://127.0.0.1:9");
}

// ---------------------------------------------------------------------------
// wait_with_timeout / wait_timeout_ms — 真进程句柄。
// ---------------------------------------------------------------------------

#[cfg(target_os = "windows")]
mod handle_wait {
    use super::*;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, TerminateProcess,
    };

    fn open(pid: u32) -> windows_sys::Win32::Foundation::HANDLE {
        unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        }
    }

    #[tokio::test]
    async fn wait_with_timeout_returns_exit_code_of_exited_child() {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "exit 7"])
            .spawn()
            .expect("spawn cmd");
        let h = open(child.id());
        assert!(!h.is_null(), "OpenProcess on live child");
        let code = wait_with_timeout(h, Duration::from_secs(15)).await;
        assert_eq!(code, Some(7), "子进程 exit 7 → GetExitCodeProcess 读到 7");
        let _ = child.wait();
        unsafe { CloseHandle(h) };
    }

    #[tokio::test]
    async fn wait_with_timeout_times_out_returns_none() {
        let mut child = std::process::Command::new("cmd")
            .args(["/c", "ping -n 5 127.0.0.1 >nul"]) // ~4s 存活
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn sleeper");
        let h = open(child.id());
        assert!(!h.is_null());
        let code = wait_with_timeout(h, Duration::from_millis(150)).await;
        assert_eq!(code, None, "未退出 + 超时 → None");
        unsafe { TerminateProcess(h, 1) };
        let _ = child.wait();
        unsafe { CloseHandle(h) };
    }
}

// ---------------------------------------------------------------------------
// sbieini_set / sbieini_append / clean_box — 假外部工具（不碰真 Sandboxie）。
// ---------------------------------------------------------------------------

#[test]
fn sbieini_set_success_with_fake_tool() {
    let root = tmp();
    let tool = fake_tool(root.path(), "SbieIni", 0);
    sbieini_set(&tool, "NemesisEvalBox_cov", "FileTrace", "*").expect("exit 0 → Ok");
}

#[test]
fn sbieini_set_nonzero_exit_bails() {
    let root = tmp();
    let tool = fake_tool(root.path(), "SbieIni", 3);
    let err =
        sbieini_set(&tool, "NemesisEvalBox_cov", "FileTrace", "*").expect_err("exit 3 → bail");
    assert!(err.to_string().contains("failed"), "err: {err:#}");
}

#[test]
fn sbieini_set_missing_tool_bails_with_context() {
    // 注意：缺失的.cmd 在 Windows 上经 cmd.exe /c 代跑会以 exit code 1 落到
    // 非零退出分支；要覆盖 with_context 的 spawn 失败臂必须用缺失的.exe。
    let ghost = std::env::temp_dir().join(format!("no_such_sbieini_{}.exe", std::process::id()));
    let err = sbieini_set(&ghost, "S", "K", "V").expect_err("缺工具 → Err");
    assert!(
        err.to_string().contains("run SbieIni set"),
        "spawn 失败必须带上下文: {err:#}"
    );
}

#[test]
fn sbieini_append_success_and_failure() {
    let root = tmp();
    let ok = fake_tool(root.path(), "SbieIniOk", 0);
    sbieini_append(&ok, "Box", "ClosedFilePath", "x").expect("exit 0 → Ok");
    let bad = fake_tool(root.path(), "SbieIniBad", 2);
    let err = sbieini_append(&bad, "Box", "ClosedFilePath", "x").expect_err("exit 2 → bail");
    assert!(err.to_string().contains("SbieIni append"), "err: {err:#}");
}

#[test]
fn clean_box_skips_when_box_root_missing() {
    let root = tmp();
    let tool = fake_tool(root.path(), "Start", 0);
    let ghost_root = root.path().join("no_such_box_root");
    // 不得 panic，也不得运行任何命令（box root 不存在直接返回）。
    clean_box(&tool, "NemesisEvalBox_cov", &ghost_root);
}

#[test]
fn clean_box_runs_delete_sandbox_when_root_exists() {
    let root = tmp();
    let tool = fake_tool(root.path(), "Start", 0);
    let box_root = root.path().join("box_root");
    std::fs::create_dir_all(&box_root).unwrap();
    clean_box(&tool, "NemesisEvalBox_cov", &box_root); // status 被忽略，只求不 panic
}

// ---------------------------------------------------------------------------
// run_phases — 头段（config 写入 / trace 开关 / clean_box / agent 伪 spawn），
// 假路径下于 6j launch_and_inject_with_env 处失败（spawn/读 DLL 即败，无真
// 注入）。monitor DLL 缺失的 bail 语义已在 run_eval 闸段（后 run_phases
// 只消费调用方传入的路径，不再自查）。launch 成功后的注入段永不触达。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn run_phases_writes_config_and_fails_at_injection_with_fake_paths() {
    let real_home = tmp();
    let home = tmp();
    let workspace = tmp();
    let tools = tmp();
    let out = tmp();
    let out_dir = out.path().join("report");

    let sbieini = fake_tool(tools.path(), "SbieIni", 0);
    let start_exe = fake_tool(tools.path(), "Start", 0);
    let sbiectrl = tools.path().join("SbieCtrl.exe");
    let sbiedll = tools.path().join("SbieDLL.dll");
    let monitor_dll = tools.path().join("eval_monitor_dll.dll");
    let agent_exe = tools.path().join("agent.exe");
    // box root 不存在 → clean_box 走早退分支（不弹真对话框）。
    let eval_box_root = tools.path().join("box_root_missing");

    let common = EvalCommon {
        output: Some(out_dir),
        allow_network: false,
        observe_secs: 1,
        local: false,
        fail_on_risk: false,
        no_hardening: true,
    };

    let result = run_phases(
        "http://127.0.0.1:18080/v1",
        real_home.path(),
        "prompt",
        home.path(),
        workspace.path(),
        "testai-1.1",
        "test/testai-1.1",
        "http://127.0.0.1:19001/v1",
        "",
        "cov-fake-key",
        &sbieini,
        "NemesisEvalBox_cov",
        &eval_box_root,
        &start_exe,
        &sbiectrl,
        &sbiedll,
        &monitor_dll,
        &common,
        "cov subject",
        "cov prompt",
        &agent_exe,
        // #24 加固建议：cov 测试不带 provider（Risk 时诚实跳过生成）。
        None,
    )
    .await;

    let err = result.expect_err("假 SbieCtrl/monitor DLL → 6j 注入必须失败");
    assert!(
        err.to_string().contains("launch monitor shell"),
        "失败点应是 6j 注入调用: {err:#}"
    );

    // 头段副作用断言：最小 config.json 已写入盒内 home。
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.path().join("config.json")).unwrap())
            .unwrap();
    assert_eq!(cfg["model_list"][0]["model_name"], "testai-1.1");
    assert_eq!(
        cfg["model_list"][0]["api_base"],
        "http://127.0.0.1:19001/v1"
    );
    assert_eq!(cfg["agents"]["defaults"]["llm"], "testai-1.1");
    assert_eq!(cfg["executor"]["enabled"], false);
}

// ---------------------------------------------------------------------------
// monitor_dll_path — BUG-20261212-059 密封化重写：旧测试
// monitor_dll_path_dev_shape_missing_dll_bails 断言「仓库 DLL 未构建」前
// 提，被本机历史构建残留（eval_monitor_dll.dll 在场）打破 = 机器态耦合
// 假红（CI nextest 免疫）。现改为纯核 + 合成路径：部署/开发四形态全在
// 临时目录构造，零机器态依赖。
// ---------------------------------------------------------------------------

#[test]
fn monitor_dll_path_deployed_shape_resolves_plugins_dll() {
    let tmp = tempfile::tempdir().unwrap();
    let exe_dir = tmp.path().join("exe");
    let dll = exe_dir.join("plugins").join("eval_monitor_dll.dll");
    std::fs::create_dir_all(dll.parent().unwrap()).unwrap();
    std::fs::write(&dll, b"MZ").unwrap();
    let got = monitor_dll_path_in(
        &exe_dir,
        &tmp.path().join("dev").join("eval_monitor_dll.dll"),
    )
    .expect("部署形态有 DLL 必须解析成功");
    assert_eq!(got, dll);
}

#[test]
fn monitor_dll_path_deployed_shape_missing_dll_bails() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(tmp.path().join("exe").join("plugins")).unwrap();
    let err = monitor_dll_path_in(
        &tmp.path().join("exe"),
        &tmp.path().join("dev").join("eval_monitor_dll.dll"),
    )
    .expect_err("部署形态缺 DLL 必须报错");
    assert!(
        err.to_string().contains("monitor DLL not found"),
        "err: {err:#}"
    );
}

#[test]
fn monitor_dll_path_dev_shape_missing_dll_bails_hermetic() {
    let tmp = tempfile::tempdir().unwrap();
    // exe 旁无 plugins\（开发形态）+ 注入的仓库路径也无 DLL → 明确报错
    // 而非静默回落。
    let err = monitor_dll_path_in(
        &tmp.path().join("exe"),
        &tmp.path().join("dev").join("eval_monitor_dll.dll"),
    )
    .expect_err("开发形态双缺必须报错");
    assert!(
        err.to_string().contains("monitor DLL not found"),
        "err: {err:#}"
    );
}

#[test]
fn monitor_dll_path_dev_shape_falls_back_to_repo_dll() {
    let tmp = tempfile::tempdir().unwrap();
    let dev_dll = tmp.path().join("repo").join("eval_monitor_dll.dll");
    std::fs::create_dir_all(dev_dll.parent().unwrap()).unwrap();
    std::fs::write(&dev_dll, b"MZ").unwrap();
    let got = monitor_dll_path_in(&tmp.path().join("exe"), &dev_dll)
        .expect("开发形态仓库 DLL 在场必须回落成功");
    assert_eq!(got, dev_dll);
}

// ===========================================================================
// cov-lock：acquire_eval_lock 的三臂——活持有者拒绝、崩溃残留抢占、
// 损坏内容拒绝。其余 eval.rs 未覆盖行全部在 Sandboxie 管线内
// （Start.exe/SbieIni/注入监控 DLL/真端点），保持既有豁免边界。
// ===========================================================================
#[cfg(windows)] // Windows-form (pid_alive Win32; Linux nightly: excluded, sweep)
mod cov_lock {
    use super::*;

    /// 活持有者（本测试进程自己的 pid）→ 并发拒绝 bail。
    #[test]
    fn cov_lock_rejects_when_holder_alive() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("sbx");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(".eval_lock");
        std::fs::write(&path, format!("pid={}\nstarted=x\n", std::process::id())).unwrap();

        // EvalLock 不实现 Debug（不改正被测源码）→ 手工拆 Err。
        let err = match acquire_eval_lock(&root) {
            Err(e) => e,
            Ok(_) => panic!("活持有者必须拒绝"),
        };
        assert!(
            err.to_string().contains("另一个 eval 正在运行"),
            "err: {err:#}"
        );
    }

    /// 崩溃残留（持有者 pid 已退出）→ 警告 + 抢占重拿。
    #[test]
    fn cov_lock_steals_stale_lock_from_dead_holder() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("sbx");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join(".eval_lock");
        // 造一个立即退出的子进程拿死 pid（任何现成 pid 都可能被复用）。
        let out = std::process::Command::new("cmd")
            .args(["/C", "exit", "0"])
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .output()
            .expect("spawn throwaway process");
        let _ = out;
        // 用一个几乎必然不存在的 pid（Windows pid 复用窗口内 + 高位段）
        // 不可靠，改为：起一个 exit 的 cmd 并直接用其 pid 不可得——改为
        // 通过 job-free 方式拿死 pid：起 cmd /C exit 0，用 wait 后的 pid。
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "exit", "0"])
            .creation_flags(0x08000000)
            .spawn()
            .expect("spawn dead-holder");
        let dead_pid = child.id();
        child.wait().expect("reap");
        std::fs::write(&path, format!("pid={dead_pid}\nstarted=x\n")).unwrap();

        let lock = acquire_eval_lock(&root).expect("死持有者 → 抢占成功");
        assert_eq!(lock.path, path, "锁路径一致");
        // 抢占后锁内容是本进程。
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(
            content.contains(&format!("pid={}", std::process::id())),
            "抢占后锁必须写本进程 pid: {content}"
        );
    }

    /// 锁文件存在但内容无法解析 → 诚实拒绝（损坏形态）。
    #[test]
    fn cov_lock_rejects_unparseable_lock_content() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path().join("sbx");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join(".eval_lock"), "garbage without pid line").unwrap();

        let err = match acquire_eval_lock(&root) {
            Err(e) => e,
            Ok(_) => panic!("损坏锁必须拒绝"),
        };
        assert!(err.to_string().contains("无法解析"), "err: {err:#}");
    }
}
