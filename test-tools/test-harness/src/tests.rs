use super::*;
use std::sync::Mutex;

// These tests poke the shared global counters. Without serialization, a
// parallel `pass/fail/skip` increment races with `reset_counters()`+`get_counters()`
// and the reset assertion can see (1,1,1) instead of (0,0,0); symmetrically, a
// parallel naked `reset_counters()` wipes the locked test's increments mid-window
// (`failed: 0`, Windows CI 案例 2026-09-02). The contract is bilateral: EVERY
// test that touches the counters (increment or reset) must hold this lock.
static COUNTER_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn workspace_paths_are_consistent() {
    // BUG-20261210-033：测试作用域用 new_internal，套件级 Drop 是异常观测点。
    let ws = TestWorkspace::new_internal().unwrap();
    assert!(ws.path().exists());
    let home = ws.home().to_string_lossy().to_string();
    assert!(home.ends_with(".nemesisbot"), "home: {}", home);
    assert!(ws.config_path().to_string_lossy().ends_with("config.json"));
    assert!(ws.workspace().to_string_lossy().contains("workspace"));
    assert!(ws.forge_dir().to_string_lossy().ends_with("forge"));
    assert!(
        ws.security_config_path()
            .to_string_lossy()
            .ends_with("config.security.json")
    );
}

#[test]
fn cli_output_success_and_contains() {
    let out = CliOutput {
        exit_code: 0,
        stdout: "hello world\nline2".to_string(),
        stderr: "a warning".to_string(),
    };
    assert!(out.success());
    assert!(out.stdout_contains("hello"));
    assert!(!out.stdout_contains("missing"));
    assert!(out.stderr_contains("warning"));
}

#[test]
fn cli_output_nonzero_is_failure() {
    let out = CliOutput {
        exit_code: 1,
        stdout: String::new(),
        stderr: "e".into(),
    };
    assert!(!out.success());
}

#[test]
fn cli_output_first_line_trims_and_truncates() {
    let out = CliOutput {
        exit_code: 0,
        stdout: "   first line   \nsecond".to_string(),
        stderr: String::new(),
    };
    assert_eq!(out.stdout_first_line(), "first line");

    // truncation at 120 chars
    let long = "x".repeat(200);
    let out = CliOutput {
        exit_code: 0,
        stdout: long,
        stderr: String::new(),
    };
    assert_eq!(out.stdout_first_line().len(), 120);

    // empty stdout → ""
    let out = CliOutput {
        exit_code: 0,
        stdout: String::new(),
        stderr: String::new(),
    };
    assert_eq!(out.stdout_first_line(), "");
}

#[test]
fn counters_reset_to_zero() {
    let _g = COUNTER_TEST_LOCK.lock().unwrap();
    reset_counters();
    assert_eq!(get_counters(), (0, 0, 0));
}

#[test]
fn pass_fail_skip_increment_counters() {
    let _g = COUNTER_TEST_LOCK.lock().unwrap();
    reset_counters();
    let _ = pass("p1", "ok");
    let _ = fail("f1", "bad");
    let _ = skip("s1", "later");
    let (p, f, s) = get_counters();
    assert!(p >= 1, "passed: {}", p);
    assert!(f >= 1, "failed: {}", f);
    assert!(s >= 1, "skipped: {}", s);
}

#[test]
fn test_result_variants_fields() {
    let _g = COUNTER_TEST_LOCK.lock().unwrap();
    let r = pass("n", "m");
    assert!(r.passed);
    assert_eq!(r.name, "n");
    assert_eq!(r.message, "m");

    let r = fail("n", "m");
    assert!(!r.passed);

    let r = skip("n", "reason");
    // skip counts as passed=true but message prefixed SKIP:
    assert!(r.passed);
    assert!(r.message.starts_with("SKIP:"));
}

#[test]
fn print_results_all_passed_returns_true() {
    let _g = COUNTER_TEST_LOCK.lock().unwrap();
    reset_counters();
    let results = vec![pass("a", "ok"), pass("b", "ok")];
    assert!(print_results(&results));
}

#[test]
fn print_results_with_failure_returns_false() {
    let _g = COUNTER_TEST_LOCK.lock().unwrap();
    let results = vec![pass("a", "ok"), fail("b", "bad")];
    assert!(!print_results(&results));
}

#[test]
fn print_results_skip_does_not_fail() {
    let _g = COUNTER_TEST_LOCK.lock().unwrap();
    let results = vec![skip("a", "no-op"), pass("b", "ok")];
    assert!(print_results(&results));
}

#[test]
fn resolve_project_root_finds_workspace() {
    // Running from the test binary, walk up should find the workspace root.
    let root = resolve_project_root();
    assert!(root.is_ok(), "expected to resolve workspace root");
    let root = root.unwrap();
    assert!(root.join("Cargo.toml").exists());
    assert!(
        std::fs::read_to_string(root.join("Cargo.toml"))
            .unwrap()
            .contains("[workspace]")
    );
}

#[test]
fn http_client_builds_without_panic() {
    let _client = http_client();
}

#[test]
fn suite_header_prints() {
    // Just ensure it doesn't panic.
    print_suite_header("My Suite");
}

#[test]
fn strip_verbatim_local_drive_prefix() {
    assert_eq!(
        strip_verbatim(r"\\?\C:\Users\foo\AppData\Local\Temp\x"),
        r"C:\Users\foo\AppData\Local\Temp\x"
    );
}

#[test]
fn strip_verbatim_unc_maps_back_to_share_form() {
    // canonicalize 对 UNC 目标返回 \\?\UNC\host\share\...——直接剥前缀会
    // 得到非法的 UNC\host\share（回归锁：企业锁定环境 TEMP 指网络盘）。
    assert_eq!(
        strip_verbatim(r"\\?\UNC\fileserver\share\tmp\ws"),
        r"\\fileserver\share\tmp\ws"
    );
}

#[test]
fn strip_verbatim_passthrough_without_prefix() {
    assert_eq!(strip_verbatim(r"C:\plain\path"), r"C:\plain\path");
    assert_eq!(strip_verbatim("/tmp/plain"), "/tmp/plain");
}

#[test]
fn long_form_path_resolves_short_name_via_verbatim_strip() {
    // 8.3 短名环境（如 LOCALA~1）：canonicalize 得到 verbatim 长名，剥前缀
    // 后必须是存在的常规路径（真实 canonicalize 往返，覆盖纯函数测试之外
    // 的组合路径）。
    let ws = TestWorkspace::new_internal().unwrap(); // BUG-20261210-033
    let root = ws.root;
    assert!(root.exists(), "root must exist: {}", root.display());
    assert!(!root.as_os_str().to_string_lossy().starts_with(r"\\?\"));
}

#[test]
fn floor_char_boundary_ascii_and_multibyte() {
    // ASCII：恒等。
    assert_eq!(super::floor_char_boundary("abc", 3), 3);
    assert_eq!(super::floor_char_boundary("abc", 1), 1);
    assert_eq!(super::floor_char_boundary("abc", 10), 3); // n ≥ len → floor 到 len
    assert_eq!(super::floor_char_boundary("", 200), 0);
    // 多字节：中文每字符 3 字节，切点 200 落在第 68 个"中"的中间 → 回退到 199。
    let s = format!("{}a{}", "中".repeat(66), "中".repeat(10));
    assert_eq!(s.len(), 229);
    assert_eq!(super::floor_char_boundary(&s, 200), 199);
    // 切点恰在边界 → 原样返回。
    assert_eq!(super::floor_char_boundary(&s, 198), 198);
}

/// 编译一个「忽略一切参数、不读 stdin、睡 60s」的微型 sleeper（回归锁
/// 共享辅助）。现成 Windows 工具都不行——`--local` 恒前缀让 ping/cmd/
/// whoami 类要么 usage 快退要么直接退出，永远构造不出目标场景；rustc
/// 在跑 cargo test 的机器上恒存在，5 行源码秒级编译，TempDir 随测试
/// 结束自清理。`exe_name` 传唯一名（含测试 pid）：需要按进程名检索
/// 进程表的测试（BUG-20261129-042）必须与并行测试互不撞名。
#[cfg(windows)]
fn compile_sleeper(dir: &Path, exe_name: &str) -> PathBuf {
    let src = dir.join("sleeper.rs");
    std::fs::write(
        &src,
        "fn main() { std::thread::sleep(std::time::Duration::from_secs(60)); }",
    )
    .unwrap();
    let out = dir.join(exe_name);
    let st = std::process::Command::new("rustc")
        .args(["--edition", "2021", "-o"])
        .arg(&out)
        .arg(&src)
        .output()
        .expect("rustc must exist on a machine running cargo test");
    assert!(
        st.status.success(),
        "rustc failed: {}",
        String::from_utf8_lossy(&st.stderr)
    );
    out
}

/// BUG-20261106-012 回归锁辅助（stdin 形态，固定名——该测试不做进程表
/// 检索，固定名无撞车面）。
#[cfg(windows)]
fn compile_stdin_sleeper(dir: &Path) -> PathBuf {
    compile_sleeper(dir, "sleeper.exe")
}

/// BUG-20261106-012 回归锁：stdin 写入必须在 timeout 保护圈内。
/// sleeper 不读 stdin + 200KB 输入远超 OS 管道缓冲 → write_all 阻塞。
/// 修复前该写入在 timeout 圈外，整个 runner 永久挂死（kill_on_drop 也不
/// 触发——Child 尚未被 drop）；修复后 2s 超时触发 → future drop → Child
/// drop → kill_on_drop 收尸，诚实返回 exit -2，耗时有界。
#[cfg(windows)]
#[tokio::test]
async fn run_cli_with_stdin_timeout_covers_stdin_write_phase() {
    let ws = TestWorkspace::new().unwrap();
    let fixture = tempfile::TempDir::new().unwrap();
    let sleeper = compile_stdin_sleeper(fixture.path());
    let started = std::time::Instant::now();
    let out = ws
        .run_cli_with_stdin(&sleeper, &[], &"x".repeat(200_000), 2)
        .await;
    let elapsed = started.elapsed();
    assert_eq!(out.exit_code, -2, "timeout arm, stderr: {}", out.stderr);
    assert!(
        elapsed < std::time::Duration::from_secs(15),
        "stdin write phase must sit under the timeout guard, took {elapsed:?}"
    );
}

/// BUG-20261105-029 回归锁：`http_get_json` 对非 2xx 响应的预览截断曾用裸
/// `&body[..len.min(200)]` 字节切片——中文错误体（gateway 错误消息原样
/// UTF-8）第 200 字节落在多字节字符中间直接 panic，把「HTTP 错误报告」
/// 变成「测试工具崩溃」。修复后必须诚实 bail（str-slice-multibyte-panic
/// 家族，BUG-20261029-185 同款写法的测试基建漏网点）。
#[tokio::test]
async fn http_get_json_non2xx_multibyte_body_reports_not_panics() {
    // mini HTTP server：返回 500 + 229 字节 body，字节 200 恰在多字节字符中间。
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let body = format!("{}a{}", "中".repeat(66), "中".repeat(10)); // 229B
    let server_body = body.clone();
    std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut buf = [0u8; 4096];
        let _ = std::io::Read::read(&mut sock, &mut buf); // 读掉请求头
        let resp = format!(
            "HTTP/1.1 500 Internal Server Error\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            server_body.len(),
            server_body
        );
        let _ = std::io::Write::write_all(&mut sock, resp.as_bytes());
    });

    let err = super::http_get_json(
        &format!("http://127.0.0.1:{port}/v1/models"),
        std::time::Duration::from_secs(5),
    )
    .await
    .expect_err("500 must be Err");
    let msg = format!("{err:#}");
    assert!(msg.contains("500"), "status in message: {msg}");
    // 截断预览保留到字节边界（66 个中文字符 + 'a' = 199B），而非 panic。
    assert!(msg.contains(&"中".repeat(66)), "preview prefix kept: {msg}");
}

/// BUG-20261129-042 回归锁：`run_cli_with_timeout` 超时臂必须收尸子进程
/// （kill_on_drop 语义与同文件 stdin 版本 BUG-20261106-012 对齐——同族
/// 纪律，`.output()` 链漏配）。sleeper 睡 60s、忽略参数 → 2s 超时诚实
/// 返回 exit -2；随后唯一名 exe 必须从进程表消失。修复前 Child 被 drop
/// 但 kill_on_drop=false → sleeper 泄漏睡满 60s（红证）；修复后 future
/// drop → Child drop → kill_on_drop 立即收尸。
#[cfg(windows)]
#[tokio::test]
async fn run_cli_with_timeout_kills_child_on_timeout() {
    let ws = TestWorkspace::new().unwrap();
    let fixture = tempfile::TempDir::new().unwrap();
    let sleeper = compile_sleeper(
        fixture.path(),
        &format!("sleeper_kill_{}.exe", std::process::id()),
    );
    let name = sleeper.file_name().unwrap().to_string_lossy().into_owned();
    let out = ws.run_cli_with_timeout(&sleeper, &[], 2).await;
    assert_eq!(out.exit_code, -2, "timeout arm, stderr: {}", out.stderr);
    // kill 是异步的，进程表项回收需要几百 ms——轮询宽限窗 5s。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut listing = String::from("(no tasklist probe ran)");
    while std::time::Instant::now() < deadline {
        let st = std::process::Command::new("tasklist")
            .args(["/FI", &format!("IMAGENAME eq {name}"), "/FO", "CSV", "/NH"])
            .output()
            .expect("tasklist must exist on Windows");
        listing = String::from_utf8_lossy(&st.stdout).into_owned();
        if !listing.contains(&name) {
            return; // 收尸成功
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    // 兜底清理（红证轮防泄漏 sleeper 睡满 60s 干扰后续；修复后此行幂等无效）
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/IM", &name])
        .output();
    panic!(
        "sleeper {name} still alive 5s after run_cli_with_timeout returned -2 — \
         child leaked (kill_on_drop missing on the .output() chain); last listing: {listing}"
    );
}

/// BUG-20261206-092 回归锁：run_cli 两个 spawn 臂都必须把父进程的
/// `NEMESISBOT_*` env 钉住值从子进程环境剥离。实录形态：env 钉住测试
/// （R4119 纪律族）置值窗口与并发子进程测试重叠时，`--local` 子进程整
/// 环境继承钉住值 → `model probe ""` 空名解析被 env 钉住带偏 → 假红
/// （首跑绿二跑红）。env-printer 子进程把可见的 `NEMESISBOT_*` 全打进
/// stdout，钉住键在场 = 红证。
#[cfg(windows)]
#[tokio::test]
async fn run_cli_child_env_has_no_nemesisbot_pins() {
    let ws = TestWorkspace::new().unwrap();
    let fixture = tempfile::TempDir::new().unwrap();
    let src = fixture.path().join("envprint.rs");
    std::fs::write(
        &src,
        r#"fn main() { for (k, v) in std::env::vars() { if k.starts_with("NEMESISBOT_") { println!("{k}={v}"); } } }"#,
    )
    .unwrap();
    let exe = fixture.path().join("envprint.exe");
    let st = std::process::Command::new("rustc")
        .args(["--edition", "2021", "-o"])
        .arg(&exe)
        .arg(&src)
        .output()
        .expect("rustc must exist on a machine running cargo test");
    assert!(
        st.status.success(),
        "rustc failed: {}",
        String::from_utf8_lossy(&st.stderr)
    );

    // SAFETY: edition 2024 env 写；钉住键只为本测试存在，读完即撤。
    unsafe { std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_LLM", "zz-envpin-b092") };
    let out = ws.run_cli_with_timeout(&exe, &[], 10).await;
    let out2 = ws.run_cli_with_stdin(&exe, &[], "", 10).await;
    // SAFETY: 同上。
    unsafe { std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_LLM") };
    assert!(
        out.success() && out2.success(),
        "env-printer must exit 0: {} / {}",
        out.stderr,
        out2.stderr
    );
    assert!(
        !out.stdout.contains("NEMESISBOT_AGENTS_DEFAULTS_LLM"),
        "timeout-arm child inherited the pin: {}",
        out.stdout
    );
    assert!(
        !out2.stdout.contains("NEMESISBOT_AGENTS_DEFAULTS_LLM"),
        "stdin-arm child inherited the pin: {}",
        out2.stdout
    );
}

/// BUG-20261206-094 回归锁：显式 set 的 `NEMESISBOT_*` 键不得被 strip 剥掉。
/// 实录形态：调用点先 `.env(NEMESISBOT_EXECUTOR_WORKSPACE, ..)` 后调 strip，
/// 并行测试瞬态 set_var 让同键落进父 env 快照 → `env_remove` 后写胜出 →
/// 子进程丢工作区、零协议行（隔离跑必绿，只在全量并行下假红）。纯 env
/// 表断言，零 spawn。
#[test]
fn strip_keeps_explicit_nemesisbot_keys_regardless_of_call_order() {
    const K_EXPLICIT: &str = "NEMESISBOT_STRIP_PROBE_EXPLICIT";
    const K_INHERIT: &str = "NEMESISBOT_STRIP_PROBE_INHERIT";
    // SAFETY: 本测试专用键，置值窗口内无其他读者。
    unsafe {
        std::env::set_var(K_EXPLICIT, "from-parent");
        std::env::set_var(K_INHERIT, "from-parent");
    }
    let mut cmd = std::process::Command::new("nemesisbot-strip-probe-never-spawned");
    cmd.env(K_EXPLICIT, "explicit-value"); // 显式 set 在 strip 之前（实录形态）
    strip_nemesisbot_env(&mut cmd);
    // SAFETY: 同上。
    unsafe {
        std::env::remove_var(K_EXPLICIT);
        std::env::remove_var(K_INHERIT);
    }
    let envs: Vec<(std::ffi::OsString, Option<std::ffi::OsString>)> = cmd
        .get_envs()
        .map(|(k, v)| (k.to_os_string(), v.map(|v| v.to_os_string())))
        .collect();
    let get = |k: &str| -> Option<Option<std::ffi::OsString>> {
        envs.iter()
            .find(|(ek, _)| ek.to_string_lossy().eq_ignore_ascii_case(k))
            .map(|(_, v)| v.clone())
    };
    assert_eq!(
        get(K_EXPLICIT),
        Some(Some("explicit-value".into())),
        "显式 set 的键必须保留显式值（env_remove 后写胜出会把它降级成移除）"
    );
    assert_eq!(
        get(K_INHERIT),
        Some(None),
        "未显式设置的 NEMESISBOT_* 继承键必须被剥除"
    );
}

/// 桌宠通道端口文件隔离（channels.desktoppet 缺省开，2026-12-25）：strip 后
/// 未显式指过 `DESKTOP_PET_PORT_FILE` 的子进程必须注入私有落点；显式 set /
/// 显式 remove 是调用方的表态，照留。纯 env 表断言，零 spawn。
#[test]
fn desktoppet_port_file_isolated_unless_explicit() {
    const K: &str = "DESKTOP_PET_PORT_FILE";
    fn find(cmd: &std::process::Command) -> Option<(&std::ffi::OsStr, Option<&std::ffi::OsStr>)> {
        cmd.get_envs()
            .find(|(k, _)| k.to_string_lossy().eq_ignore_ascii_case(K))
    }
    // ① 未指过 → 注入隔离落点（strip 与裸 isolate 两入口同效）。
    let mut cmd = std::process::Command::new("never-spawned");
    strip_nemesisbot_env(&mut cmd);
    assert_eq!(
        find(&cmd).and_then(|(_, v)| v.map(|v| v.to_os_string())),
        Some(isolated_desktop_pet_port_file().into_os_string()),
        "未显式指过端口文件的子进程必须注入隔离落点"
    );
    // ② 显式 set → 照留原值（私有端口文件的桌宠测试不受影响）。
    let mut cmd = std::process::Command::new("never-spawned");
    cmd.env(K, "C:/my/private-port.file");
    strip_nemesisbot_env(&mut cmd);
    assert_eq!(
        find(&cmd).and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned())),
        Some("C:/my/private-port.file".to_string()),
        "显式 set 的端口文件键必须保留"
    );
    // ③ 显式 remove → 照留为移除标记（后写胜出语义不被覆盖注入复活）。
    let mut cmd = std::process::Command::new("never-spawned");
    cmd.env_remove(K);
    isolate_desktop_pet_port_file(&mut cmd);
    assert!(
        matches!(find(&cmd), Some((_, None))),
        "显式移除的端口文件键不得被注入复活"
    );
}

// ===========================================================================
// 端口占用解析（BUG-20261129-060，R3409）：TIME_WAIT 剔除 + 真占用保留
// ===========================================================================

/// R3408 实录形态：T40 退出后 :48449 残留 TIME_WAIT（PID 0）——
/// 解析必须剔除 TIME_WAIT、保留 LISTENING（precheck 不再时序假红）。
#[test]
fn netstat_parse_time_wait_row_excluded() {
    let text = "\
  Proto  Local Address          Foreign Address        State           PID
  TCP    127.0.0.1:48449        127.0.0.1:52134        TIME_WAIT       0
  TCP    127.0.0.1:48449        127.0.0.1:52135        TIME_WAIT       0
  TCP    127.0.0.1:48449        0.0.0.0:0              LISTENING       4321
";
    let occ = parse_netstat_occupants(text, &[48449]);
    assert_eq!(
        occ.len(),
        1,
        "TIME_WAIT 行必须剔除，LISTENING 保留: {occ:?}"
    );
    assert_eq!(occ[0].state, "LISTENING");
    assert_eq!(occ[0].pid, "4321");
}

/// LISTEN/ESTABLISHED/UDP（无 state 列）三类真占用全保留。
#[test]
fn netstat_parse_live_occupants_kept() {
    let text = "\
  TCP    0.0.0.0:37300          0.0.0.0:0              LISTENING       999
  TCP    127.0.0.1:37300        127.0.0.1:60000        ESTABLISHED     888
  UDP    127.0.0.1:38449        *:*                                    777
";
    let occ = parse_netstat_occupants(text, &[37300, 38449]);
    assert_eq!(occ.len(), 3, "LISTEN/ESTABLISHED/UDP 全保留: {occ:?}");
    assert!(
        occ.iter()
            .any(|o| o.proto == "UDP" && o.state == "-" && o.pid == "777")
    );
    assert!(
        occ.iter()
            .any(|o| o.state == "ESTABLISHED" && o.pid == "888")
    );
}

/// CLOSE_WAIT = 本地进程未关、socket 有活体持有者 → 真占用，不剔除。
#[test]
fn netstat_parse_close_wait_is_real_occupancy() {
    let text = "\
  TCP    127.0.0.1:48450        127.0.0.1:53000        CLOSE_WAIT      555
";
    let occ = parse_netstat_occupants(text, &[48450]);
    assert_eq!(occ.len(), 1);
    assert_eq!(occ[0].state, "CLOSE_WAIT");
}

/// 非目标端口行 / GBK 表头乱码行 / 垃圾行 / 无冒号地址行全部忽略。
#[test]
fn netstat_parse_filters_ports_and_garbage() {
    let text = "\
  活动连接

  协议  本地地址          外部地址        状态           PID
  TCP    127.0.0.1:9999         0.0.0.0:0              LISTENING       111
  TCP    [::]:37305             [::]:0                 LISTENING       222
  junk line without cols
  TCP    notanaddress           0.0.0.0:0              LISTENING       333
";
    let occ = parse_netstat_occupants(text, &[37305]);
    assert_eq!(occ.len(), 1, "只留目标端口行: {occ:?}");
    assert_eq!(occ[0].pid, "222");
}

// ---- BUG-20261214-030 回归锁：协议感知预检（plan_collisions 四臂） ----
// 协议盲 fatal 会把无害外进程当阻塞（dnplayer 占 UDP :37300 拦停全量
// UAT，而 37300 规划是 TCP web 口——TCP/UDP 端口空间独立互不阻 bind）。

/// 同协议撞车才致命：UDP 占 TCP 规划口 = 放行（不误杀共享机器外进程）。
#[test]
fn plan_collisions_udp_on_tcp_plan_passes() {
    let text = "  UDP    127.0.0.1:37300        *:*                                    777\n";
    let occ = parse_netstat_occupants(text, &[37300]);
    let collisions = super::plan_collisions(&[(37300, "TCP")], &occ);
    assert!(
        collisions.is_empty(),
        "UDP 占 TCP 规划口应放行: {collisions:?}"
    );
}

/// T41 教训本体保持致命：UDP 规划口（发现口）上的 UDP 占用必须拦。
#[test]
fn plan_collisions_udp_on_udp_plan_blocks() {
    let text = "  UDP    127.0.0.1:38449        *:*                                    777\n";
    let occ = parse_netstat_occupants(text, &[38449]);
    let collisions = super::plan_collisions(&[(38449, "UDP")], &occ);
    assert_eq!(
        collisions.len(),
        1,
        "UDP 占 UDP 规划口必须拦: {collisions:?}"
    );
    assert_eq!(collisions[0].pid, "777");
}

/// TCP 规划口上的 TCP 占用（含 LISTEN/ESTABLISHED/CLOSE_WAIT）保持致命。
#[test]
fn plan_collisions_tcp_on_tcp_plan_blocks() {
    let text = "\
  TCP    0.0.0.0:37300          0.0.0.0:0              LISTENING       999
  TCP    127.0.0.1:37300        127.0.0.1:60000        ESTABLISHED     888
";
    let occ = parse_netstat_occupants(text, &[37300]);
    let collisions = super::plan_collisions(&[(37300, "TCP")], &occ);
    assert_eq!(
        collisions.len(),
        2,
        "TCP 占 TCP 规划口两行全拦: {collisions:?}"
    );
}

/// 反向亦放行：TCP 占 UDP 规划口不阻 UDP bind（对称纪律）。
#[test]
fn plan_collisions_tcp_on_udp_plan_passes() {
    let text = "  TCP    0.0.0.0:38449          0.0.0.0:0              LISTENING       999\n";
    let occ = parse_netstat_occupants(text, &[38449]);
    let collisions = super::plan_collisions(&[(38449, "UDP")], &occ);
    assert!(
        collisions.is_empty(),
        "TCP 占 UDP 规划口应放行: {collisions:?}"
    );
}

/// 多端口混合规划只拦同协议撞车者（UAT 全量 17 口形态缩影）。
#[test]
fn plan_collisions_mixed_plan_only_proto_match_blocks() {
    let text = "\
  UDP    127.0.0.1:37300        *:*                                    777
  UDP    127.0.0.1:38449        *:*                                    777
";
    let occ = parse_netstat_occupants(text, &[37300, 38449]);
    let planned = [(37300, "TCP"), (38449, "UDP")];
    let collisions = super::plan_collisions(&planned, &occ);
    assert_eq!(
        collisions.len(),
        1,
        "只拦 UDP 规划口的 UDP 占用: {collisions:?}"
    );
    assert_eq!(collisions[0].port, 38449);
}

// ---- BUG 2026-12-12 回归锁：新鲜度闸分级（stale 硬失败 / not-found 可回落） ----
// 陈旧桩=29 假红+3h 墙钟实录；unwrap_or_else 一刀切兜底把闸缴械。

/// 在隔离根下伪造 test-tools/TestAIServer 目录与两个文件并设 mtime。
fn seed_oracle_dir(root: &Path, exe_age_secs: u64, go_age_secs: u64) -> (PathBuf, PathBuf) {
    let dir = root.join("test-tools/TestAIServer");
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("testaiserver.exe");
    let go = dir.join("main.go");
    for (p, age) in [(&exe, exe_age_secs), (&go, go_age_secs)] {
        let f = std::fs::File::create(p).unwrap();
        f.set_modified(std::time::SystemTime::now() - Duration::from_secs(age))
            .unwrap();
    }
    (exe, go)
}

/// 陈旧桩必须带 STALE 标记 loud 拒绝——标记是消费点分道的唯一依据，
/// 标记丢了分级就瞎（unwrap_or_else 缴械的根因是 Err 通道不可区分）。
#[test]
fn freshness_gate_rejects_stale_oracle_with_marker() {
    let ws = TestWorkspace::new_internal().unwrap();
    let (exe, go) = seed_oracle_dir(ws.path(), 600, 0);
    let err = check_ai_server_bin_freshness(&exe, ws.path()).unwrap_err();
    let msg = err.to_string();
    assert!(
        msg.contains(STALE_ORACLE_MARKER),
        "闸文案必须带可识别标记: {msg}"
    );
    assert!(
        is_stale_oracle_error(&anyhow::anyhow!("{msg}")),
        "is_stale_oracle_error 必须认得自家闸的报错"
    );
    assert!(msg.contains("go build"), "闸文案必须带重建指引: {msg}");
    let _ = go;
}

/// 新鲜桩（exe 比 .go 新）与容差内微陈旧（<60s，全新 checkout 形态）都放行。
#[test]
fn freshness_gate_passes_fresh_and_within_tolerance() {
    let ws = TestWorkspace::new_internal().unwrap();
    let (exe, go) = seed_oracle_dir(ws.path(), 0, 600);
    check_ai_server_bin_freshness(&exe, ws.path()).unwrap();
    // 30s 微陈旧：60s 容差内，不误伤。
    let (exe2, go2) = seed_oracle_dir(&ws.path().join("tolerance"), 30, 0);
    std::fs::create_dir_all(exe2.parent().unwrap()).unwrap();
    check_ai_server_bin_freshness(&exe2, &ws.path().join("tolerance")).unwrap();
    let _ = (go, go2);
}

/// 非 stale 类 Err（not-found 等）不得被误判为硬失败类——否则 fallback 永远走不到。
#[test]
fn is_stale_oracle_error_rejects_unrelated_errors() {
    assert!(!is_stale_oracle_error(&anyhow::anyhow!(
        "AI server binary not found (checked test-tools/TestAIServer/testaiserver.exe and target/)"
    )));
    assert!(!is_stale_oracle_error(&anyhow::anyhow!(
        "stat failed: 权限不足"
    )));
}

// ---------------------------------------------------------------------------
// BUG-20261221-057 回归锁：new() 是删除态安全默认（Drop 静默删树），
// new_suite_level() 是套件级取证形态（Drop keep 现场）。两形态自清理
// 零残留（套件级用例 assert 在场后自行 remove 清场）。
// ---------------------------------------------------------------------------

#[test]
fn new_default_drops_silently_and_deletes_tree() {
    let p = {
        let ws = TestWorkspace::new().unwrap();
        let p = ws.path().to_path_buf();
        assert!(p.exists());
        p
    }; // Drop 在此发生（删除态）
    assert!(
        !p.exists(),
        "new() 的树必须在 Drop 时静默删除: {}",
        p.display()
    );
}

#[test]
fn new_suite_level_keeps_tree_for_forensics_then_self_cleans() {
    let p = {
        let ws = TestWorkspace::new_suite_level().unwrap();
        let p = ws.path().to_path_buf();
        assert!(p.exists());
        p
    }; // Drop 在此发生（取证形态：keep + 打 UNEXPECTED-WS-DROP 观测标记）
    assert!(
        p.exists(),
        "new_suite_level() 的树必须在 Drop 后保留（取证现场）: {}",
        p.display()
    );
    // 本用例自清理：观测语义已 assert，不留泄漏树。
    std::fs::remove_dir_all(&p).expect("self-cleanup");
    assert!(!p.exists());
}
