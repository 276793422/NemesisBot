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
    // TestWorkspace 内部级（韧性 Drop）而非裸 TempDir：rustc 产物
    // sleeper.pdb 出炉即被 AV/索引器抓句柄是常态，单发删除静默弃树
    // （%TEMP% 泄漏实录 2026-12-26，四轮审查归因）。
    let fixture = TestWorkspace::new_internal().unwrap();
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
    // TestWorkspace 内部级（韧性 Drop）而非裸 TempDir：rustc 产物
    // sleeper.pdb 出炉即被 AV/索引器抓句柄是常态，单发删除静默弃树
    // （%TEMP% 泄漏实录 2026-12-26，四轮审查归因）。
    let fixture = TestWorkspace::new_internal().unwrap();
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
    // TestWorkspace 内部级（韧性 Drop）而非裸 TempDir：rustc 产物
    // sleeper.pdb 出炉即被 AV/索引器抓句柄是常态，单发删除静默弃树
    // （%TEMP% 泄漏实录 2026-12-26，四轮审查归因）。
    let fixture = TestWorkspace::new_internal().unwrap();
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
    let (p, marker) = {
        let ws = TestWorkspace::new().unwrap();
        let p = ws.path().to_path_buf();
        let marker = p.join("drop-marker.txt");
        std::fs::write(&marker, "x").unwrap();
        (p, marker)
    }; // Drop 在此发生（删除态）
    // 条目断言（根幻影免疫，见 remove_tree_resilient 测试注释）：根目录名
    // 在 Windows 上删除后可能短暂仍可枚举（挂起删除形态），断言树内条目
    // 删净才可靠；根则允许「已不在」或「幻影空壳」两态。
    assert!(
        !marker.exists(),
        "new() 的树必须在 Drop 时静默删除: marker {}",
        marker.display()
    );
    let root_gone_or_empty = std::fs::symlink_metadata(&p).is_err()
        || std::fs::read_dir(&p)
            .map(|mut d| d.next().is_none())
            .unwrap_or(true);
    assert!(
        root_gone_or_empty,
        "new() 的根应删净或只剩幻影空壳: {}",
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

// --- remove_tree_resilient / TestWorkspace::remove（tempdir 泄漏断根 2026-12-26）---

#[test]
fn remove_tree_resilient_deletes_nested_tree_and_is_idempotent() {
    let ws = TestWorkspace::new_internal().unwrap();
    let root = ws.path().to_path_buf();
    let deep = root.join(".nemesisbot/workspace/logs/a/b/c");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("leaf.txt"), "x").unwrap();
    std::fs::write(root.join("top.txt"), "y").unwrap();
    remove_tree_resilient(&root).unwrap();
    // 断言文件条目而非根目录存在性：Windows 删除挂起幻影（RemoveDirectory 已
    // 成功但名字仍可短暂可枚举）会让根 exists() 间歇假红；文件条目 unlink 后
    // 不受根幻影影响。
    assert!(
        !root.join("top.txt").exists(),
        "顶层条目应删净: {}",
        root.display()
    );
    assert!(
        !deep.join("leaf.txt").exists(),
        "深层条目应删净: {}",
        deep.display()
    );
    // 幂等：再删已不在的路径 = Ok（不报错）。
    remove_tree_resilient(&root).unwrap();
}

#[test]
fn remove_tree_resilient_deletes_tree_deeper_than_max_path() {
    // 深树是泄漏现场的常态（cluster_logs/board 归档类），本用例钉住「超
    // MAX_PATH 的树也删得净」。长路径能力来自 std 自己：Windows 上路径
    // ≥248 个 UTF-16 单位时 std 先 GetFullPathNameW 规范化、再挂 `\\?\`
    // 前缀（与系统 LongPathsEnabled 注册表和进程清单无关）——删除器不
    // 自己拼前缀，见下方非常规写法用例。
    let ws = TestWorkspace::new_internal().unwrap();
    let root = ws.path().to_path_buf();
    let seg = "s".repeat(40);
    let mut cur = root.join("deep");
    std::fs::create_dir_all(&cur).unwrap();
    while cur.to_string_lossy().len() < 300 {
        cur = cur.join(&seg);
        std::fs::create_dir_all(&cur).unwrap();
    }
    let leaf = cur.join("leaf.txt");
    std::fs::write(&leaf, "x").unwrap();
    assert!(
        leaf.to_string_lossy().len() > 260,
        "前置：叶路径必须超 MAX_PATH 才有判别力: {}",
        leaf.to_string_lossy().len()
    );
    remove_tree_resilient(&root).unwrap();
    // 文件条目断言（本批纪律：断言内容而非目录存在性——Windows 删除挂起
    // 幻影会让「已删目录」名字仍可枚举，目录存在性断言是假红源）；中间
    // 目录删没删由 unwrap()（任一删除失败即 Err）+ 叶条目断言共同钉死，
    // 不对 "deep" 目录做存在性断言。
    assert!(
        !leaf.exists(),
        "超 MAX_PATH 的深层条目应删净: {}",
        leaf.display()
    );
}

#[test]
fn remove_tree_resilient_normalizes_non_canonical_root_spelling() {
    // 根路径的非常规写法（正斜杠 / `..` 段）必须照常删净。`\\?\` 前缀会
    // 关掉系统规范化，所以前缀必须由 std 在规范化**之后**挂；自己拼前缀
    // 会得到 `\\?\D:/x/a/../b` 这种非法路径——stat 回 NotFound 被当
    // 「目标达成」→ 静默泄漏整棵树。NEMESIS_UAT_WS_ROOT 的取值就可能是
    // 这种写法。
    let ws = TestWorkspace::new_internal().unwrap();
    let inner = ws.path().join("sub").join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(inner.join("leaf.txt"), "x").unwrap();
    let sibling = ws.path().join("sub").join("sibling.txt");
    std::fs::write(&sibling, "s").unwrap();
    let base = ws.path().to_string_lossy().replace('\\', "/");
    let spelled = PathBuf::from(format!("{base}/sub/../sub/inner"));
    remove_tree_resilient(&spelled).unwrap();
    assert!(
        !inner.join("leaf.txt").exists(),
        "非常规写法的根应删净: {}",
        spelled.display()
    );
    assert!(
        sibling.exists(),
        "`..` 只参与路径解析，不应越界删到兄弟条目: {}",
        sibling.display()
    );
}

#[test]
fn remove_tree_resilient_clears_readonly_entries() {
    let ws = TestWorkspace::new_internal().unwrap();
    let root = ws.path().to_path_buf();
    let ro = root.join("ro.txt");
    std::fs::write(&ro, "locked").unwrap();
    let mut perms = std::fs::metadata(&ro).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&ro, perms).unwrap();
    remove_tree_resilient(&root).unwrap();
    // 条目断言（根幻影免疫，见上则注释）。
    assert!(!ro.exists(), "只读条目应清位后删净: {}", ro.display());
}

#[test]
fn remove_tree_resilient_missing_path_is_ok() {
    // 不依赖「Z: 盘不存在」这类机器布局假设（哪天真挂了个 Z 盘就假红）：
    // 用真实工作区内不存在的子路径。
    let ws = TestWorkspace::new_internal().unwrap();
    remove_tree_resilient(&ws.path().join("no-such-subtree")).unwrap();
}

#[test]
fn workspace_remove_disarms_deletes_and_is_idempotent() {
    let mut ws = TestWorkspace::new_internal().unwrap();
    let root = ws.path().to_path_buf();
    std::fs::write(root.join("f.txt"), "x").unwrap();
    ws.remove().unwrap();
    // 条目断言（根幻影免疫，见 remove_tree_resilient 测试注释）。
    assert!(
        !root.join("f.txt").exists(),
        "remove() 后条目应不在: {}",
        root.display()
    );
    // 幂等（内部 TempDir 已 disarm）。
    ws.remove().unwrap();
    // path() 在 remove 后仍可读（root 字段独立于 TempDir）。
    assert_eq!(ws.path(), root);
}

// 链接臂（2026-12-26 评审修复）：junction / dir-symlink 只删链接本体、绝不
// 深入目标树；junction 形态的根走目录删语义（remove_file 删不动目录重解析点）。

#[cfg(windows)]
#[test]
fn remove_tree_resilient_deletes_junction_without_following_root_and_entry() {
    let ws = TestWorkspace::new_internal().unwrap();
    let target = ws.path().join("target-dir");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("f.txt"), "x").unwrap();
    let mk = |link: &Path| {
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(&target)
            .output()
            .expect("spawn cmd mklink");
        assert!(
            out.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    // ① 树内 junction 条目：删链接本体，目标树不动。
    let as_entry = ws.path().join("junction-entry");
    mk(&as_entry);
    remove_tree_resilient(&as_entry).unwrap();
    // 链接本体断言用 symlink_metadata（不跟随链接）：exists() 会跟随链接
    // 解析目标，链接已删但目标还在时判读受跟随语义干扰。
    assert!(
        std::fs::symlink_metadata(&as_entry).is_err(),
        "junction 链接本体应删净"
    );
    assert!(
        target.join("f.txt").exists(),
        "junction 目标树不应被深入: {}",
        target.display()
    );
    // ② junction 作为根：同语义（目录删探形态命中，不深入）。
    let as_root = ws.path().join("junction-root");
    mk(&as_root);
    remove_tree_resilient(&as_root).unwrap();
    assert!(
        std::fs::symlink_metadata(&as_root).is_err(),
        "根 junction 链接本体应删净"
    );
    assert!(
        target.join("f.txt").exists(),
        "根 junction 目标树不应被深入: {}",
        target.display()
    );
}

#[cfg(unix)]
#[test]
fn remove_tree_resilient_deletes_dir_symlink_without_following() {
    let ws = TestWorkspace::new_internal().unwrap();
    let target = ws.path().join("target-dir");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("f.txt"), "x").unwrap();
    let link = ws.path().join("dir-link");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    remove_tree_resilient(&link).unwrap();
    assert!(
        std::fs::symlink_metadata(&link).is_err(),
        "symlink 链接本体应删净"
    );
    assert!(
        target.join("f.txt").exists(),
        "symlink 目标树不应被深入: {}",
        target.display()
    );
}
