//! cli_child 真子进程测试：stdin 送达 + EOF 收尾 + 早退容错。
//!
//! 回显命令跨平台选择（不引入外部依赖、不碰.cmd）：
//! - unix: `sh -c 'cat'`（cat 原样回显，EOF 退出——若 stdin 未关闭则
//!   永远不退，timeout 守卫会让测试红而不是挂）；
//! - windows: `cmd /c findstr NEMESIS_STDIN_PROBE`（findstr 从 stdin 逐行
//!   读、回显含模式的行，同样 EOF 退出）。CRLF/模式过滤导致字节级回显
//!   不可比，故 windows 只断言哨兵行全部送达。

use super::*;
use std::process::Stdio;

const PROBE_A: &str = "NEMESIS_STDIN_PROBE_ALPHA_7f3a";
const PROBE_B: &str = "NEMESIS_STDIN_PROBE_BETA_c21e";

fn echo_command() -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" });
    if cfg!(windows) {
        cmd.args(["/c", "findstr", "NEMESIS_STDIN_PROBE"]);
    } else {
        cmd.args(["-c", "cat"]);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// stdin 全量送达 + 写完关管道触发 EOF：子进程在 timeout 内自然退出。
/// （修复前等价形态：stdin 只 pipe 不写 → 子进程等 EOF 到超时 → 这里红。）
#[tokio::test]
async fn stdin_is_delivered_and_eof_terminates_child() {
    let prompt = format!("{PROBE_A}\n{PROBE_B}\n");
    let fut = run_with_stdin(echo_command(), &prompt);
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), fut)
        .await
        .expect("child must terminate after stdin EOF (timeout = EOF never delivered)")
        .expect("spawn failed");

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains(PROBE_A),
        "probe A missing from stdout: {stdout:?}"
    );
    assert!(
        stdout.contains(PROBE_B),
        "probe B missing from stdout: {stdout:?}"
    );
    if cfg!(not(windows)) {
        // cat 是字节级回显：非 windows 平台钉死逐字节一致（含换行形态）。
        assert_eq!(stdout, prompt);
    }
}

/// 子进程提前退出（根本不读 stdin）：写端断裂是子进程死亡的表征，
/// 必须被忽略——函数照常返回输出，退出码诚实上报，不挂不 panic。
#[tokio::test]
async fn early_exiting_child_does_not_hang_or_error() {
    let mut cmd = tokio::process::Command::new(if cfg!(windows) { "cmd" } else { "sh" });
    if cfg!(windows) {
        cmd.args(["/c", "exit", "3"]);
    } else {
        cmd.args(["-c", "exit 3"]);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let fut = run_with_stdin(cmd, "nobody will read this");
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), fut)
        .await
        .expect("early-exiting child must not hang")
        .expect("wait_with_output failed");

    assert!(!output.status.success());
    assert_eq!(output.status.code(), Some(3));
}

/// 超时取消（drop future）必须击杀挂死子进程（BUG-20261111-082 回归锁）：
/// agent loop 首捕统一包 call_timeout，超时即 drop run_with_stdin 的
/// future——无 kill_on_drop 时子进程成孤儿继续跑（烧 token/持锁）。这里
/// 用「sleep 后建 marker 文件」的子进程验证击杀：kill_on_drop 生效 →
/// 子进程死在 sleep 期间 → marker 永不出现；回归（无 kill_on_drop）→
/// 子进程活过 sleep → marker 出现 → 测试红。
#[tokio::test]
async fn timeout_cancellation_kills_hanging_child() {
    let marker = std::env::temp_dir().join(format!(
        "nemesis_kod_probe_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    // 清理守卫：无论断言成败，结束前删掉 marker（若回归形态产生了它）。
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(marker.clone());

    let mut cmd = if cfg!(windows) {
        // 直接子进程 = powershell.exe（不经 cmd 包装：kill_on_drop 只杀
        // 直接子进程）。路径嵌 PS 单引号字面量（反斜杠字面、免转义）。
        let mut c = tokio::process::Command::new("powershell");
        c.args([
            "-NoProfile",
            "-Command",
            &format!(
                "Start-Sleep -Seconds 2; New-Item -ItemType File -Path '{}' | Out-Null",
                marker.display()
            ),
        ]);
        c
    } else {
        // sh 被杀 = 脚本死 = touch 不执行（sleep 孙进程孤儿无害）。
        let mut c = tokio::process::Command::new("sh");
        c.args(["-c", &format!("sleep 2; touch '{}'", marker.display())]);
        c
    };
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // 子进程 sleep 2s > 1.2s 预算 → timeout 必然触发（= loop 层 call_timeout
    // 截断挂死上游的真实形态）。
    let fut = run_with_stdin(cmd, "hang");
    let elapsed = tokio::time::timeout(std::time::Duration::from_millis(1200), fut).await;
    assert!(
        elapsed.is_err(),
        "hanging child must outlive the 1.2s budget (test precondition broken)"
    );

    // 击杀生效：marker 在子进程的自然寿命（2s）+ 余量内不得出现。
    for _ in 0..24 {
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        assert!(
            !marker.exists(),
            "orphan kill failed: child survived past cancellation and created {} \
             (kill_on_drop missing in run_with_stdin?)",
            marker.display()
        );
    }
}

/// CLI 子进程环境剥离（BUG-20261226-032 回归锁）：`run_with_stdin` 必须
/// 对 Command 施窄版 env_sanitize——NEMESISBOT_* 命名空间变量不得进入
/// 子进程环境（旧形态继承 gateway 全量环境 → 泄漏 → 红）。
/// 注入走 `std::env::set_var`（闸枚举的是**当前进程环境**——cmd.env()
/// 只设 Command 增量、不在枚举域，测不到闸的作用面）。阳性对照：非
/// 命名空间探针必须**存活**到子进程（证明子进程确实打印了环境列表且
/// 闸只剥命名空间——零命中须阳性对照纪律）。断言只钉两个注入探针，
/// 不断言宿主 shell 可能合法携带的其他变量（非确定性）。
#[tokio::test]
async fn nemesisbot_namespaced_env_is_stripped_from_child() {
    const STRIP_KEY: &str = "NEMESISBOT_TEST_STRIP_PROBE_7f3a";
    const STRIP_VALUE: &str = "LEAK_MARKER_MUST_NOT_REACH_CHILD";
    const KEEP_KEY: &str = "NEMESIS_TEST_KEEP_PROBE_b21e";
    const KEEP_VALUE: &str = "KEEP_MARKER_MUST_SURVIVE";

    // SAFETY：测试专用注入（edition 2024 起 set_var 为 unsafe）。两个探针
    // 名全仓唯一、无其他测试读取——并行兄弟测试不受影响；不重装 std 环境
    // 语义，仅为本进程内后续 spawn 提供可断言变量。
    unsafe {
        std::env::set_var(STRIP_KEY, STRIP_VALUE);
        std::env::set_var(KEEP_KEY, KEEP_VALUE);
    }

    let mut cmd = if cfg!(windows) {
        // `set NEMESIS` 前缀列出全部 NEMESIS* 变量（无匹配也退码 0）。
        let mut c = tokio::process::Command::new("cmd");
        c.args(["/c", "set", "NEMESIS"]);
        c
    } else {
        let mut c = tokio::process::Command::new("sh");
        c.args(["-c", "env"]);
        c
    };
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let fut = run_with_stdin(cmd, "env probe");
    let output = tokio::time::timeout(std::time::Duration::from_secs(30), fut)
        .await
        .expect("env probe child must terminate after stdin EOF")
        .expect("spawn failed");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains(KEEP_VALUE),
        "positive control failed: non-namespaced probe must survive into the \
         child env listing (child didn't print env or strip over-reached): {stdout:?}"
    );
    assert!(
        !stdout.contains(STRIP_VALUE),
        "NEMESISBOT_* namespaced env leaked to third-party CLI child \
         (narrow env_sanitize missing in run_with_stdin?): {stdout:?}"
    );
}
