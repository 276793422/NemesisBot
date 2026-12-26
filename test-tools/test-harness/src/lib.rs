//! Shared test harness for NemesisBot integration tests.
//!
//! Provides utilities for:
//! - Isolated temporary workspace management
//! - AI Server and Gateway process lifecycle
//! - WebSocket client with message protocol support
//! - CLI command execution with output capture
//! - HTTP health check polling
//! - Assertion helpers
//!
//! R9 additions: stdin-fed CLI runs ([`TestWorkspace::run_cli_with_stdin`])
//! and the scripted OpenAI-compatible responder ([`mock_ai::MockAiServer`]).

pub mod mock_ai;

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures::{SinkExt, StreamExt};
use notify::Watcher;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// TestAIServer 监听端口（runner 启动参数与被测 gateway 的 model base_url
/// 共用此值，三方保持一致）。默认 37105（2026-09-30 端口隔离迁移：<49152 避开
/// Windows 动态端口范围与他人 8080 TestAIServer 的碰撞面）；被外部程序占用时用
/// TESTAI_PORT 环境变量整体改道（如 `TESTAI_PORT=18081 cargo run -p integration-test`）。
pub fn ai_server_port() -> u16 {
    std::env::var("TESTAI_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(37105)
}
/// 41300（<49152，动态端口范围外）：2026-10-16 撞口案例后从 37300 迁出——
/// cluster-uat 的常驻/临时节点 web 口规划占 37300-37306 段，两套件并行跑时
/// cluster-uat 节点重启会在 IT 的 precheck 之后、bind 之前的秒级窗口抢占 37300
/// （IT 的 WS 全打到 cluster-uat 节点 = 6 个假 FAIL）。41300 与 cluster-uat
/// 全段（373xx/484xx/1879x/37105）不相交，并行跑也不再撞。
///
/// ⚠ 本端口的**串行复跑间隔 ≥4 分钟**（2026-11-01 agent-bench --compare 假红
/// 案例）：上一轮进程的连接进 TIME_WAIT（Windows 默认 240s），本轮 gateway
/// spawn 重绑 41300 撞 WSAEADDRINUSE → 重试拖 ~25s → gateway_restart 场景
/// p50 延迟假回退（对照门 +30% 必红）。pass_rate 不受影响；间隔拉开或等
/// `netstat` 无 41300 残留再跑即绿。
pub const WEB_PORT: u16 = 41300;
pub const WS_PORT: u16 = WEB_PORT;
/// Gateway/health port for spawned gateways. NOT 18790 — that value is the
/// production gateway default (GatewayConfig.port) and this dev machine has a
/// ghost socket orphaned on it (kernel LISTEN with no owning PID; TCP connect
/// succeeds but nothing answers — same family as the cluster-uat NODES note).
/// 18799 verified free (18791-18796 belong to e2e-tests).
pub const HEALTH_PORT: u16 = 18799;
pub const AUTH_TOKEN: &str = "276793422";

// ---------------------------------------------------------------------------
// Port pre-flight（fail-fast，T41 劫持教训的永久闭环）
// ---------------------------------------------------------------------------

/// 单个端口占用条目（netstat -ano 解析所得）。
#[derive(Debug, Clone)]
pub struct PortOccupant {
    pub port: u16,
    pub proto: String,
    pub state: String,
    pub pid: String,
}

/// 解析 `netstat -ano`，返回目标端口在 TCP+UDP 上的全部占用行。
///
/// UDP 双绑在 Windows 上是**劫持**不是共享（T41 实证：SO_REUSEADDR 下 datagram
/// 只投一个 socket）——除 TIME_WAIT 外任何占用行都算数，不区分
/// LISTEN/ESTABLISHED（TIME_WAIT 剔除理由见 [`parse_netstat_occupants`]）。
/// 中文系统的 netstat 输出是 GBK：表头乱码不影响解析（按空白切列，
/// 协议/地址/PID 列均为 ASCII/数字）。
pub fn scan_port_occupants(ports: &[u16]) -> Vec<PortOccupant> {
    let Ok(output) = std::process::Command::new("netstat")
        .args(["-ano"])
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&output.stdout);
    parse_netstat_occupants(&text, ports)
}

/// 纯解析（单测直测）：`netstat -ano` 文本 → 目标端口占用条目。
///
/// **TIME_WAIT 行剔除**（R3408 33 段补跑实录，BUG-20261129-060）：TIME_WAIT
/// 是主动关闭方的内核级垂死连接残迹（Windows 60~240s 自愈），PID 0
/// （System Idle Process）无进程持有、taskkill 无从下手、也不阻新
/// listener bind（占的是旧连接四元组，不是端口的 LISTEN 能力）。段间
/// 串行复跑实录：T40 退出 → T41 立即 precheck 撞 `:48449 TIME_WAIT`
/// exit 1 拦停，90s 后 U-Prep 同端口自然通过——纯时序假红。它不是可
/// 协调的占用者，解析期直接剔除（CLOSE_WAIT 仍保留：本地进程未关，
/// socket 有活体持有者，是真占用）。
pub(crate) fn parse_netstat_occupants(text: &str, ports: &[u16]) -> Vec<PortOccupant> {
    let mut found = Vec::new();
    for line in text.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        // 形态：TCP/UDP <local> <remote> [state] <pid>（UDP 无 state 列）
        if cols.len() < 3 {
            continue;
        }
        let (proto, local, pid) = (cols[0], cols[1], cols[cols.len() - 1]);
        if proto != "TCP" && proto != "UDP" {
            continue;
        }
        let Some((_ip, port_str)) = local.rsplit_once(':') else {
            continue;
        };
        let Ok(port) = port_str.parse::<u16>() else {
            continue;
        };
        if !ports.contains(&port) || pid.parse::<u32>().is_err() {
            continue;
        }
        let state = if cols.len() >= 5 {
            cols[cols.len() - 2].to_string()
        } else {
            "-".to_string()
        };
        if state.eq_ignore_ascii_case("TIME_WAIT") {
            continue;
        }
        found.push(PortOccupant {
            port,
            proto: proto.to_string(),
            state,
            pid: pid.to_string(),
        });
    }
    found
}

/// 占用明细的人类可读报告：PID → 进程名尽力解析；tasklist 查无此 PID = ghost。
fn pid_process_name(pid: &str) -> Option<String> {
    let output = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text.lines().find(|l| l.trim_start().starts_with('"'))?;
    first
        .split(',')
        .next()
        .map(|s| s.trim_matches('"').to_string())
}

/// 占用条目 → 多行报告（进程名 / ghost 标注），供 fail-fast 消息与日志用。
pub fn port_occupant_report(occ: &[PortOccupant]) -> String {
    let mut lines: Vec<String> = Vec::new();
    for o in occ {
        let name = match pid_process_name(&o.pid) {
            Some(n) => format!("proc={n}"),
            None => "proc=<GHOST — owning PID gone, 需重启或换端口>".to_string(),
        };
        lines.push(format!(
            "  {} :{} {} {} [{}]",
            o.proto, o.port, o.state, name, o.pid
        ));
    }
    lines.join("\n")
}

/// fail-fast 端口预检（协议感知）：仅当占用行的 proto 匹配该端口的
/// **规划协议**才致命——TCP/UDP 端口空间独立，UDP 占用者不阻 TCP bind
///（反之亦然）。T41 教训的正确范围 = UDP 规划口上的 UDP 占用（announce
/// 半死形态）；协议盲 fatal 会把共享机器上无害的外进程当成阻塞
///（BUG-20261214-030：模拟器 NAT 占 UDP :37300 拦停全量 UAT，而 37300
/// 规划是 TCP web 口）。TIME_WAIT 行已在解析期剔除（060）。
pub fn precheck_ports_planned(planned: &[(u16, &str)]) -> Result<(), String> {
    let ports: Vec<u16> = planned.iter().map(|(p, _)| *p).collect();
    let occ = scan_port_occupants(&ports);
    let collisions = plan_collisions(planned, &occ);
    if collisions.is_empty() {
        return Ok(());
    }
    let mut ports_sorted: Vec<u16> = collisions.iter().map(|o| o.port).collect();
    ports_sorted.sort_unstable();
    ports_sorted.dedup();
    Err(format!(
        "端口预检失败——以下端口清理后仍被**同协议**占用（协调占用者或换端口；GHOST 需重启）:\n{}",
        port_occupant_report(&collisions)
    ))
}

/// 纯匹配（单测直测）：占用条目中与规划 (端口, 协议) 同协议撞车的子集。
pub(crate) fn plan_collisions(planned: &[(u16, &str)], occ: &[PortOccupant]) -> Vec<PortOccupant> {
    occ.iter()
        .filter(|o| {
            planned
                .iter()
                .any(|(p, proto)| *p == o.port && proto.eq_ignore_ascii_case(&o.proto))
        })
        .cloned()
        .collect()
}

/// Post-bind 身份核验：网关报告就绪后，核对 web 端口的 LISTEN 持有者确实是
/// 自己 spawn 的那个进程。
///
/// `precheck_ports` 只能拦「启动前已被占」；「precheck 之后、bind 之前的
/// 秒级窗口被别的套件节点抢跑」只有事后核验能拦（2026-10-16 案例：
/// cluster-uat 长跑中节点重启在 IT 预检后抢占 37300，IT 网关 web bind
/// 静默失败而 health 照常 200，全部 WS 套件跟幽灵节点说话 = 6 个假 FAIL）。
/// LISTEN 持有者 = bind 成功者，netstat 不会撒谎；gateway.json 的
/// pid/web_port **不能**当身份证据——bind 失败时 fallback 仍把期望端口写进
/// json（`services.rs` 的 `real_port = web_port` 臂），json 会自证清白。
pub fn verify_gateway_web_identity(port: u16, expected_pid: Option<u32>) -> Result<(), String> {
    let Some(pid) = expected_pid else {
        return Err("gateway 子进程无 PID（可能已退场）".to_string());
    };
    let occ = scan_port_occupants(&[port]);
    // 只认 LISTEN 行：ESTABLISHED 行的 PID 是连接方（任何客户端连上都会
    // 出现外进程 PID 行），不代表 bind 持有者。
    let listeners: Vec<&PortOccupant> = occ.iter().filter(|o| o.state == "LISTENING").collect();
    // 判「全部 LISTEN 行都是本 PID」而非「恰好一行」：Windows 上双栈绑定
    // （0.0.0.0 与 [::] 各一行）会出两行 LISTENING，按行数==1 会误报。
    let owned = !listeners.is_empty() && listeners.iter().all(|o| o.pid == pid.to_string());
    if owned {
        return Ok(());
    }
    let detail = if occ.is_empty() {
        "端口上无任何占用（gateway web bind 失败且未持有端口）".to_string()
    } else {
        port_occupant_report(&occ)
    };
    Err(format!(
        "web 端口 {port} 身份核验失败：LISTEN 持有者不是本次 spawn 的 gateway（期望 PID {pid}）。\
         另一实例/ghost 抢占了端口，本次 gateway 的 web 面已废（health 200 不代表 web 可用）。\n{detail}"
    ))
}

// ---------------------------------------------------------------------------
// Process management
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Coverage plumbing (R2 measurement reform)
// ---------------------------------------------------------------------------

/// Per-process LLVM profile path injected into spawned nemesisbot processes.
///
/// Set `NEMESISBOT_COVERAGE_DIR` in the outer `cargo test` environment to
/// make every [`ManagedProcess::spawn`] gateway write its counters to
/// `<dir>/<slug>-%p-%m.profraw`. The `%p` placeholder keeps concurrent
/// gateways from clobbering each other; a clean exit (graceful shutdown, not
/// TerminateProcess) is what actually flushes them — see
/// [`ManagedProcess::wait_for_exit`] and [`graceful_shutdown_gateway`].
///
/// Gateway long-run processes cover the bulk of nemesisbot's runtime surface
/// (web handlers / channels / agent loop / security pipeline all live in the
/// gateway process), which the plain-L2 runs previously measured as zero.
///
/// CLI child processes (via [`TestWorkspace::run_cli`]) additionally require
/// `NEMESISBOT_COVERAGE_CLI=1`: every instrumented process writes a full
/// (~55MB) counter image regardless of how little it executed, so collecting
/// the dozens of short-lived CLI invocations costs gigabytes of %TEMP%.
pub fn coverage_profile_file(slug: &str) -> Option<String> {
    let dir = std::env::var("NEMESISBOT_COVERAGE_DIR").ok()?;
    let safe: String = slug
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '_'
            }
        })
        .collect();
    // A bare `%p-%m` pattern is NOT unique across a long measurement run:
    // Windows recycles PIDs aggressively, so among the hundreds of short-lived
    // CLI subprocesses spawned by one full bin-suite pass, later processes can
    // be handed the pid of an earlier one and silently overwrite that earlier
    // process's profraw (last-writer-wins). The R9 B1 leg lost most of its CLI
    // coverage this way (eval happened to survive; skills/cluster/scanner/
    // channel/dashboard/exec_worker all came back near-zero). Stamp every spawn
    // with a nanosecond tick + pid so filenames never collide.
    //
    // R10（2026-08-27 覆盖率终测）：模板里再去掉 `%m`（merge-pool 模式）。
    // `%m` 让同一条 LLVM_PROFILE_FILE 的多个写入方走 LLVM 内置池合并——但本
    // 工具链的父子继承场景会互相吃掉计数器（实证：dashboard r9_spawn_fail 里
    // CLI 子进程 start_and_wait 再 spawn 孙辈 gateway，两代继承同一文件名，
    // 终态文件里只剩孙辈 gateway.rs 的运行时计数，CLI 子进程自己的
    // dashboard.rs 计数全部丢失——llvm-profdata show 该函数零条目）。
    // 我们的协议本来就是离线 `llvm-profdata merge` 求和，每个进程写一份
    // 独立完整镜像即可；时间戳纳秒 + %p 已保证唯一，不需要池模式。
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some(format!(
        "{}\\{}-{}-%p.profraw",
        dir.trim_end_matches(['\\', '/']),
        safe,
        stamp
    ))
}

/// CLI-gated profile environment: empty unless BOTH `NEMESISBOT_COVERAGE_DIR`
/// and `NEMESISBOT_COVERAGE_CLI=1` are set (see [`coverage_profile_file`] for
/// why CLI collection is opt-in — every short-lived instrumented invocation
/// still writes a full counter image, so this is disk-budgeted per run).
pub fn coverage_cli_env() -> Vec<(String, String)> {
    if std::env::var("NEMESISBOT_COVERAGE_CLI").as_deref() != Ok("1") {
        return Vec::new();
    }
    match coverage_profile_file("cli") {
        Some(profile) => vec![("LLVM_PROFILE_FILE".to_string(), profile)],
        None => Vec::new(),
    }
}

/// `NEMESISBOT_*` 前缀 env 从子进程环境剥离（BUG-20261206-092）。
///
/// cargo test 同进程多线程下，env 钉住测试（R4119 纪律族：GLOBAL_STATE_LOCK
/// 与 RAII Reset 只串行锁内用例）在置值窗口内会让进程级环境携带 `NEMESISBOT_*`
/// 钉住值；并发跑的子进程测试整环境继承父进程，撞上窗口就把钉住值带进
/// `--local` 子进程（实录：`model probe ""` 空名子进程继承
/// `NEMESISBOT_AGENTS_DEFAULTS_LLM` 钉住值，空名按 env 钉住解析导致假红）。
/// `--local` cwd 隔离子进程对父进程 env 脚手架无语义，全部剥离；
/// `NEMESISBOT_COVERAGE_*` 由 harness 父侧读取后经 [`coverage_cli_env`]
/// 显式回灌（只设 `LLVM_PROFILE_FILE`），不受影响。
///
/// 顺序无关（BUG-20261206-094）：调用方已显式 `.env` 的键恒保留——`env_remove`
/// 是后写胜出的移除标记，裸剥离会把显式 set 静默降级成移除。
///
/// 附加副作用：末尾调 [`isolate_desktop_pet_port_file`]——`channels.desktoppet`
/// 缺省开（2026-12-25）后，测试拉起的 gateway 不得连上本机真实桌宠（见该函数
/// 文档）。调用方已显式设过（或显式移除过）`DESKTOP_PET_PORT_FILE` 时不注入。
pub fn strip_nemesisbot_env(cmd: &mut std::process::Command) {
    let explicit: Vec<std::ffi::OsString> = cmd
        .get_envs()
        .filter_map(|(k, v)| v.map(|_| k.to_os_string()))
        .collect();
    for (k, _) in std::env::vars_os() {
        if k.to_string_lossy().starts_with("NEMESISBOT_")
            && !explicit.iter().any(|e| env_key_eq(e, &k))
        {
            cmd.env_remove(k);
        }
    }
    isolate_desktop_pet_port_file(cmd);
}

/// 桌宠通道端口文件隔离键（与桌宠执行体/通道共用同一解析链的 env 名）。
pub const DESKTOP_PET_PORT_FILE_ENV: &str = "DESKTOP_PET_PORT_FILE";

/// 隔离落点：临时目录下带本进程 PID 的**永不创建**的文件名——通道读不到
/// 端口文件 = 纯空转（连接循环按「桌宠还没起」诚实等待，debug 级不刷日志）。
pub fn isolated_desktop_pet_port_file() -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "nemesis-test-isolated-desktop-pet-{}.port",
        std::process::id()
    ))
}

/// 测试拉起的 gateway 与本机真实桌宠隔离：`channels.desktoppet` 缺省开
/// （2026-12-25）后，任何测试 gateway 都会每拍读机器全局的
/// `%TEMP%\desktop-pet.port`，本机真实桌宠在跑就真连上——对话窗上行广播
/// 每台 gateway 各收一份、回复各写一份（用户的桌宠对话框被测试网关答题）。
///
/// 注入一条指向不存在路径的私有 `DESKTOP_PET_PORT_FILE`，除非调用方已
/// 显式 `.env` 设过该键（含显式 `env_remove`——调用方的表态照留；显式指向
/// 私有端口文件的桌宠测试不受影响）。harness 内所有子进程出口统一接线：
/// [`strip_nemesisbot_env`]（CLI/网关 spawn 的环境卫生函数）与
/// [`ManagedProcess::spawn`]。
pub fn isolate_desktop_pet_port_file(cmd: &mut std::process::Command) {
    let explicit = cmd
        .get_envs()
        .any(|(k, _)| env_key_eq(k, std::ffi::OsStr::new(DESKTOP_PET_PORT_FILE_ENV)));
    if explicit {
        return;
    }
    cmd.env(DESKTOP_PET_PORT_FILE_ENV, isolated_desktop_pet_port_file());
}

/// env 键比较：Windows 环境变量名大小写不敏感（镜像 std `EnvKey` 语义）。
fn env_key_eq(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
    if cfg!(windows) {
        a.to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy())
    } else {
        a == b
    }
}

/// [`strip_nemesisbot_env`] 的 tokio 形态（经 `as_std_mut` 复用同一实现）。
pub fn strip_nemesisbot_env_tokio(cmd: &mut tokio::process::Command) {
    strip_nemesisbot_env(cmd.as_std_mut());
}

/// A managed child process that is killed on drop.
pub struct ManagedProcess {
    child: Option<tokio::process::Child>,
    name: &'static str,
}

impl ManagedProcess {
    /// Spawn a new managed process. stderr is inherited so error messages are visible.
    pub fn spawn(name: &'static str, program: &Path, args: &[&str], cwd: &Path) -> Result<Self> {
        println!("  Starting {}...", name);
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args)
            .current_dir(cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        if let Some(profile) = coverage_profile_file(name) {
            cmd.env("LLVM_PROFILE_FILE", &profile);
        }
        // 桌宠通道隔离（channels.desktoppet 缺省开）：不经 strip 路径的
        // spawn（如 TestAIServer）也统一注入私有端口文件落点。
        isolate_desktop_pet_port_file(cmd.as_std_mut());
        let mut child = cmd
            .spawn()
            .with_context(|| format!("Failed to spawn {}: {}", name, program.display()))?;
        // 后台抽干 stdout（2026-11-06 ET core T49 根修）：piped 无人读取，
        // 子进程（TestAIServer：gin Logger 每请求一行访问日志写 stdout）
        // 在 ~540 请求后撑满 OS 管道缓冲——Logger 中间件在 c.Next() 之后
        // 阻塞，net/http 链路不收尾、响应永不 flush，全桩「收请求、零响应」，
        // 四节点 agent loop 顺序卡死在途 LLM 调用（15:17:55.906 起实测）。
        // 详细请求日志在子进程自己的 stub-requests/ 文件侧，stdout 量级
        // ~60KB，读到内存弃置即可。
        if let Some(mut stdout) = child.stdout.take() {
            tokio::spawn(async move {
                use tokio::io::AsyncReadExt;
                let mut sink = Vec::new();
                let _ = stdout.read_to_end(&mut sink).await;
            });
        }
        println!("  {} started (PID: {:?})", name, child.id());
        Ok(Self {
            child: Some(child),
            name,
        })
    }

    /// OS PID of the managed child（[`verify_gateway_web_identity`] 的期望方）。
    pub fn id(&self) -> Option<u32> {
        self.child.as_ref().and_then(|c| c.id())
    }

    /// Check if the process is still running.
    pub async fn is_running(&mut self) -> bool {
        if let Some(child) = self.child.as_mut() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    println!("  {} exited with: {}", self.name, status);
                    false
                }
                Ok(None) => true,
                Err(_) => false,
            }
        } else {
            false
        }
    }

    /// Kill the managed process.
    pub async fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill().await;
            println!("  {} stopped", self.name);
        }
    }

    /// Wait for the managed process to exit on its own (post graceful shutdown).
    ///
    /// Unlike [`Self::kill`] / the Drop terminator — both of which TerminateProcess
    /// the child and therefore skip its atexit handlers — this lets an LLVM
    /// coverage-instrumented binary flush its `.profraw` counters to disk.
    pub async fn wait_for_exit(&mut self, timeout: std::time::Duration) -> Result<()> {
        let Some(child) = self.child.as_mut() else {
            bail!("{} already stopped", self.name);
        };
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            match child.try_wait().context("try_wait failed")? {
                Some(status) => {
                    println!("  {} exited with: {}", self.name, status);
                    self.child = None;
                    return Ok(());
                }
                None => {
                    if tokio::time::Instant::now() >= deadline {
                        bail!(
                            "{} did not exit within {:?} after graceful shutdown",
                            self.name,
                            timeout
                        );
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
            }
        }
    }
}

impl Drop for ManagedProcess {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.start_kill();
        }
    }
}

// ---------------------------------------------------------------------------
// Graceful gateway shutdown (coverage-safe teardown)
// ---------------------------------------------------------------------------

/// Ask a running nemesisbot gateway to shut down cleanly.
///
/// POSTs `{"cmd":"shutdown"}` to `/api/internal` — the same mpsc path Ctrl+C
/// takes (BUG #31 fix, quality-hardening goal S11e), so the process exits
/// through its normal atexit chain. A coverage-instrumented binary only
/// writes `.profraw` on that clean-exit path; [`ManagedProcess::kill`]/Drop
/// (TerminateProcess) would lose the counters.
///
/// Returns Ok once the server ack'd the command. Wait for actual process exit
/// with [`ManagedProcess::wait_for_exit`].
pub async fn graceful_shutdown_gateway(port: u16, token: &str) -> Result<()> {
    let url = format!("http://127.0.0.1:{}/api/internal", port);
    let client = reqwest::Client::new();
    let resp = client
        .post(&url)
        .header("X-Auth-Token", token)
        .json(&serde_json::json!({"cmd": "shutdown"}))
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
        .with_context(|| format!("POST {url} failed"))?;
    if !resp.status().is_success() {
        bail!("POST {url} returned {}", resp.status());
    }
    println!("  graceful shutdown requested via {url}");
    Ok(())
}

// ---------------------------------------------------------------------------
// Test workspace
// ---------------------------------------------------------------------------

/// 带删除观测的 TempDir 包装（2026-12-06 节点 config.json 单文件删除取证仪器）。
///
/// 背景：cluster-uat 全量多轮出现「节点 `<home>/config.json` 消失」（全程
/// 静默无日志；2026-12-06 run6 仪器实跑后定性反转——home 顶层健康形态就是
/// `{config.json, workspace}`，不存在整树擦除）。套件 main 以
/// `std::process::exit` 收尾（不 unwind）→ **套件级** TestWorkspace（四节点
/// ws_a..ws_d）正常流程**永不 Drop**——Drop 打印 = 必然异常析构通道，打印带
/// 调用回溯；异常 Drop 同时 `keep()` 放弃删除责任（保护现场）。
/// **内部级**（VM/T-MIG 等测试自建、测试函数作用域内正常析构）走
/// [`TrackedTempDir::new_internal`]——Drop 静默走 tempfile 默认删除，不产
/// 假阳性（run6 首跑 8 次全部为内部级正常析构的教训）。
struct TrackedTempDir {
    inner: Option<tempfile::TempDir>,
    /// true = 内部级（测试作用域内正常析构，Drop 静默删除）；
    /// false = 套件级（永不 Drop，Drop = 异常观测点）。
    internal: bool,
}

impl TrackedTempDir {
    fn new() -> Result<Self> {
        Self::with_internal(false)
    }

    /// 内部级：测试函数自建自清的工作区（正常 Drop = 生命周期语义）。
    fn new_internal() -> Result<Self> {
        Self::with_internal(true)
    }

    fn with_internal(internal: bool) -> Result<Self> {
        // NEMESIS_UAT_WS_ROOT：root 迁出 %TEMP%（隔离「按 .tmp* 路径形态
        // 狩猎的外部删除者」假设空间；现场留在项目目录，随时可取证）。
        let inner = match std::env::var_os("NEMESIS_UAT_WS_ROOT") {
            Some(dir) => {
                let dir = PathBuf::from(dir);
                std::fs::create_dir_all(&dir)
                    .with_context(|| format!("create ws root {}", dir.display()))?;
                tempfile::Builder::new()
                    .prefix("nbws-")
                    .tempdir_in(&dir)
                    .context("create tracked tempdir")?
            }
            None => tempfile::TempDir::new().context("create tracked tempdir")?,
        };
        Ok(Self {
            inner: Some(inner),
            internal,
        })
    }

    fn path(&self) -> &Path {
        self.inner
            .as_ref()
            .map(|t| t.path())
            .unwrap_or_else(|| Path::new(""))
    }
}

impl Drop for TrackedTempDir {
    fn drop(&mut self) {
        let Some(t) = self.inner.take() else {
            return;
        };
        // 内部级：Drop = 测试函数作用域结束的正常生命周期。韧性删除
        // （2026-12-26 断根：tempfile 单发删除撞 AV/索引器/垂死进程句柄即
        // 静默弃树——空根形态的来源；退避重试覆盖瞬时窗口，删不净
        // eprintln 路径留给清扫脚本兜底，不影响测试结果）。
        if self.internal {
            let path = t.keep();
            if let Err(e) = remove_tree_resilient(&path) {
                eprintln!(
                    "  warn: tempdir cleanup incomplete: {} ({e:#})",
                    path.display()
                );
            }
            return;
        }
        // 套件级正常流程永不走到这里（套件 main 以 process::exit 收尾）。
        // 走到 = 异常析构通道，回溯直接点名调用方；保留现场不删。
        let kept = t.keep();
        let bt = std::backtrace::Backtrace::capture();
        eprintln!(
            "!! UNEXPECTED-WS-DROP !! suite-level TestWorkspace dropped while suite alive — tree KEPT for forensics: {}\nbacktrace:\n{}",
            kept.display(),
            bt
        );
    }
}

/// 韧性整树删除（tempdir 泄漏断根单一真相源，2026-12-26）。
///
/// 自写递归而非 std 单发 `remove_dir_all`：每个删除动作独立退避重试（6 次、
/// 间隔 0.25s 起递增，累计 ≈3.75s 上限，覆盖 AV/索引器瞬时句柄与垂死子进程
/// 的句柄释放窗口）、只读位清除后再删、目标不存在=成功、并发删除者竞态容忍
/// （read_dir 间目标消失=目标达成）。语义对齐兜底清扫脚本
/// `scripts/clean-test-temp.py`。symlink/junction 条目只删链接本身不深入
/// （测试工作区树本无链接形态，防御性兜底）。
///
/// 长路径（超 MAX_PATH 的深树）**不自己拼 `\\?\` 前缀**：Windows 上 std 对
/// ≥248 个 UTF-16 单位的路径自动先规范化再挂前缀（与系统注册表和进程
/// 清单无关）。自己拼会关掉规范化——根路径含正斜杠或 `..` 时拼出的是
/// 非法路径，stat 回 NotFound 被当作「目标达成」，整棵树静默泄漏
/// （2026-12-26 探针实证后撤回；清扫脚本的 longpath 是 Python 侧自己的
/// 事——它没有 std 这层转换，且先 abspath 再拼前缀）。
pub fn remove_tree_resilient(root: &Path) -> Result<()> {
    const ATTEMPTS: u32 = 6;

    fn retry_io<F>(mut op: F) -> Result<()>
    where
        F: FnMut() -> std::io::Result<()>,
    {
        let mut last: Option<std::io::Error> = None;
        for i in 0..ATTEMPTS {
            match op() {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(e) => {
                    last = Some(e);
                    // 末次失败不再睡：重试只发生在尝试之间（对齐清扫脚本
                    // remove_with_retry 的 `if i < attempts - 1` 守卫）。
                    if i + 1 < ATTEMPTS {
                        std::thread::sleep(std::time::Duration::from_millis(
                            250u64 * (i as u64 + 1),
                        ));
                    }
                }
            }
        }
        Err(anyhow::Error::new(
            last.expect("at least one failed attempt"),
        ))
    }

    fn clear_readonly(p: &Path) {
        let Ok(md) = std::fs::symlink_metadata(p) else {
            return;
        };
        if md.is_symlink() {
            // 链接本体（含 junction）：跳过清位。set_permissions 跟随链接
            // 解引用，会 chmod 树外目标；删链接本身不需要动目标的权限位。
            return;
        }
        let mut perms = md.permissions();
        // 测试树清理：清只读位是删除的前置动作，不是写意图。
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        let _ = std::fs::set_permissions(p, perms);
    }

    fn remove_entry(p: &Path, is_dir: bool) -> Result<()> {
        // 清位放进每次重试尝试内：AV/索引器持句柄期间 set_permissions 可能
        // 失败，句柄释放后的重试必须重新清位再删（只清一次 = 后续重试全对
        // 只读目标空删；对齐 Python 孪生 remove_with_retry 的每次重清）。
        retry_io(|| {
            clear_readonly(p);
            if is_dir {
                std::fs::remove_dir(p)
            } else {
                std::fs::remove_file(p)
            }
        })
    }

    fn walk(p: &Path) -> Result<()> {
        // 并发删除者竞态容忍（清扫脚本与套件收尾同时跑是目标环境形态）：
        // read_dir 时目录已被并发清掉 = 目标达成，与下方 stat 的
        // NotFound→skip 同款语义，不算失败。
        let entries = match std::fs::read_dir(p) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => {
                return Err(anyhow::Error::new(e).context(format!("read_dir {}", p.display())));
            }
        };
        for entry in entries {
            let entry = entry.with_context(|| format!("read_dir entry {}", p.display()))?;
            let child = entry.path();
            let md = match std::fs::symlink_metadata(&child) {
                Ok(md) => md,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(anyhow::Error::new(e).context(format!("stat {}", child.display())));
                }
            };
            if md.is_symlink() {
                // 链接本体（含 junction）：先单发按目录删探形态。失败按
                // kind 分派：NotADirectory = 文件型 symlink（形态错误，不付
                // 退避）转带重试的文件删；其他 kind = 瞬时句柄（AV 正摸着
                // 目录 junction，形态仍是目录链接）转回带重试的目录删，耗尽
                // 再转文件删兜底。测试工作区树本无链接形态，此臂是防御性
                // 兜底。
                match std::fs::remove_dir(&child) {
                    Ok(()) => continue,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => {
                        remove_entry(&child, false)?
                    }
                    Err(_) => {
                        if remove_entry(&child, true).is_err() {
                            remove_entry(&child, false)?;
                        }
                    }
                }
            } else if md.is_dir() {
                walk(&child)?;
            } else {
                remove_entry(&child, false)?;
            }
        }
        remove_entry(p, true)
    }

    match std::fs::symlink_metadata(root) {
        Ok(md) if md.is_symlink() => {
            // 根即链接本体（junction / dir-symlink）：与 walk() 的链接臂同构
            // ——先按目录删（junction 只有 rmdir 语义能删掉），失败按 kind
            // 分派（NotADirectory=文件形态转文件删；其他=瞬时句柄转回带
            // 重试的目录删，耗尽再转文件删兜底）。
            match std::fs::remove_dir(root) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotADirectory => {
                    remove_entry(root, false)
                }
                Err(_) => {
                    if remove_entry(root, true).is_err() {
                        remove_entry(root, false)?;
                    }
                    Ok(())
                }
            }
        }
        Ok(md) if md.is_dir() => walk(root),
        Ok(_) => remove_entry(root, false), // 裸文件
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(anyhow::Error::new(e).context(format!("stat {}", root.display()))),
    }
}

/// 文件系统删除哨兵（2026-12-06 整树擦除取证仪器）：递归 watch 给定目录，
/// 所有 Remove 类事件实时打 stdout（毫秒时间戳 + 归属标签 + 路径）。
///
/// 删除者的行动序列（文件级 + 精确顺序）与套件/gateway 活动对时 = 定性
/// 依据；ReadDirectoryChangesW 用户态实现，不需要管理员权限。Create/
/// Modify 不打（gateway 运行时 wal/log/chat_log 每秒都在写，噪声淹没）。
/// 返回 watcher 保活句柄集——drop 即停表；单根 init 失败 = 打印跳过
/// （观测缺失诚实报告，不阻塞套件）。
pub fn spawn_fs_sentinels(roots: Vec<(&'static str, PathBuf)>) -> Vec<notify::RecommendedWatcher> {
    let mut out = Vec::new();
    for (label, root) in roots {
        let cb_label = label.to_string();
        let watcher =
            notify::recommended_watcher(move |res: Result<notify::Event, notify::Error>| {
                let Ok(ev) = res else { return };
                if !matches!(ev.kind, notify::EventKind::Remove(_)) {
                    return;
                }
                let ts = chrono::Local::now().format("%H:%M:%S%.3f");
                for p in &ev.paths {
                    println!("[FS-DEL] {ts} [{cb_label}] {}", p.display());
                }
            });
        let mut watcher = match watcher {
            Ok(w) => w,
            Err(e) => {
                println!("  [FS-SENTINEL] {label} init failed: {e}（观测缺失）");
                continue;
            }
        };
        if let Err(e) = watcher.watch(&root, notify::RecursiveMode::Recursive) {
            println!("  [FS-SENTINEL] {label} watch failed: {e}（观测缺失）");
            continue;
        }
        println!(
            "  [FS-SENTINEL] {label} armed: {} (recursive, Remove-only)",
            root.display()
        );
        out.push(watcher);
    }
    out
}

/// An isolated test workspace with a .nemesisbot directory.
pub struct TestWorkspace {
    /// 仅保活：Drop 语义由构造形态决定——[`TestWorkspace::new`]（默认）/
    /// [`TestWorkspace::new_internal`] = 静默删除；[`TestWorkspace::new_suite_level`]
    /// = keep-on-drop 取证观测（见 [`TrackedTempDir`]）。路径读取一律走
    /// [`Self::root`]，禁止再摸 `temp_dir.path()`。
    #[allow(dead_code)]
    temp_dir: TrackedTempDir,
    /// 长名形态的工作区根（无 8.3 短名组件、无 `\\?\` 前缀）。
    ///
    /// 本机 TEMP 常见 8.3 短名形态（`C:\Users\LOCALA~1\AppData\Local\Temp`），
    /// tempfile 原样继承 → gateway cwd / CLI 委派 cwd 全是短名。claude CLI
    /// 子进程的安全检查把 8.3 短名路径判为「可疑路径模式、需人工批准」，
    /// 非交互 `-p` 模式无人批准 → 一切写入被拒（V4 委派 e2e 真机案例
    /// 2026-10-15：DELEGATION 文本声称完成而 cli_probe.txt 全工作区不存在）。
    /// 所有 getter 一律走 [`Self::path`]，禁止再摸 `temp_dir.path()`。
    root: PathBuf,
}

/// 长名化：canonicalize（消解 8.3 短名组件）后剥掉 Windows verbatim 前缀
/// `\\?\`（子进程对 verbatim 路径的兼容面更差，普通长名形态最稳）。
/// canonicalize 失败（目录尚不存在等）回落原路径——尽力而为，不添堵。
fn long_form_path(p: &Path) -> PathBuf {
    match std::fs::canonicalize(p) {
        Ok(canon) => PathBuf::from(strip_verbatim(&canon.to_string_lossy())),
        Err(_) => p.to_path_buf(),
    }
}

/// 剥 canonicalize 的 verbatim 前缀还原常规形态（纯函数，单测直测）。
/// 本地盘：`\\?\C:\...` → `C:\...`；UNC 目标：verbatim 形态是
/// `\\?\UNC\host\share\...`，直接剥前缀会得到非法的 `UNC\host\share\...`
/// ——先映射回 `\\host\share`；无前缀原样返回。
fn strip_verbatim(s: &str) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.to_string()
    }
}

impl TestWorkspace {
    /// Create a new isolated test workspace.
    ///
    /// **安全默认（删除态）**：Drop 静默删除工作区树（pre-033 长期语义）。
    /// BUG-20261221-057：此前 new() 是套件级 keep-on-drop 形态，cargo-test
    /// 作用域的用例（69 处）每跑一次触发 UNEXPECTED-WS-DROP 假阳性 +
    /// `%TEMP%` 树泄漏（实测存量 2156 棵）。取证观测形态只归 bin 套件
    /// main（process::exit 收尾、正常流程永不 Drop）——用
    /// [`TestWorkspace::new_suite_level`] 显式取用。
    pub fn new() -> Result<Self> {
        let temp_dir = TrackedTempDir::new_internal()?;
        let root = long_form_path(temp_dir.path());
        Ok(Self { temp_dir, root })
    }

    /// 套件级工作区（keep-on-drop 取证观测）：Drop 打印 UNEXPECTED-WS-DROP
    /// 回溯并保现场。**只归 bin 套件 main**（cluster-uat/integration-test/
    /// agent-bench，`std::process::exit` 收尾故正常流程永不 Drop）；
    /// cargo-test 作用域一律用 [`TestWorkspace::new`]（删除态）。
    pub fn new_suite_level() -> Result<Self> {
        let temp_dir = TrackedTempDir::new()?;
        let root = long_form_path(temp_dir.path());
        Ok(Self { temp_dir, root })
    }

    /// 内部级工作区：测试函数作用域内正常析构（Drop = 静默删除，不产
    /// 异常观测假阳性）。与 [`TestWorkspace::new`] 同语义（new 自
    /// BUG-20261221-057 起即删除态；保留本名为既有调用点零改动）。
    pub fn new_internal() -> Result<Self> {
        let temp_dir = TrackedTempDir::new_internal()?;
        let root = long_form_path(temp_dir.path());
        Ok(Self { temp_dir, root })
    }

    /// 显式收尾：disarm 内部 TempDir 并韧性删除整树（tempdir 泄漏断根
    /// 2026-12-26，删除走 [`remove_tree_resilient`]）。套件级形态
    /// （[`Self::new_suite_level`]）的正常删除路径——套件 main 以
    /// `std::process::exit` 收尾、Drop 永不跑，此前每轮全量稳定泄漏树；
    /// **全过轮**收尾调用本方法，失败轮不调（保现场取证 / CI 证据归集）。
    /// 幂等：内部 TempDir 已取走或树已不在 = `Ok(())`。
    pub fn remove(&mut self) -> Result<()> {
        match self.temp_dir.inner.take() {
            Some(t) => {
                let path = t.keep();
                remove_tree_resilient(&path)
            }
            None => Ok(()),
        }
    }

    /// Path to the workspace root (where nemesisbot commands run).
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Path to the .nemesisbot home directory.
    pub fn home(&self) -> PathBuf {
        self.path().join(".nemesisbot")
    }

    /// Path to config.json.
    pub fn config_path(&self) -> PathBuf {
        self.home().join("config.json")
    }

    /// Path to workspace directory.
    pub fn workspace(&self) -> PathBuf {
        self.home().join("workspace")
    }

    /// Path to forge directory.
    pub fn forge_dir(&self) -> PathBuf {
        self.workspace().join("forge")
    }

    /// Path to security config.
    pub fn security_config_path(&self) -> PathBuf {
        self.home()
            .join("workspace")
            .join("config")
            .join("config.security.json")
    }

    /// Run a nemesisbot CLI command in this workspace (--local mode).
    /// Returns CliOutput with exit_code=-1 if the process fails to start.
    /// Includes a 15-second timeout to prevent hanging on interactive commands.
    pub async fn run_cli(&self, nemesisbot_bin: &Path, args: &[&str]) -> CliOutput {
        self.run_cli_with_timeout(nemesisbot_bin, args, 15).await
    }

    /// `run_cli` variant that feeds `stdin_input` to the child's stdin and
    /// then closes it (the child sees the scripted bytes followed by EOF).
    ///
    /// This is what makes piped-stdin interactive flows testable: the REPL
    /// (rustyline falls back to `readline_direct` on a pipe — no TTY gating),
    /// the eval-rules wizard (`ask`/`ask_choice` are plain `print!` +
    /// `stdin().read_line`), and y/N confirms all walk their whole flow on a
    /// pipe. Tests drive them by scripting every answer, ending the input
    /// with the quit/EOF path where the flow expects it.
    pub async fn run_cli_with_stdin(
        &self,
        nemesisbot_bin: &Path,
        args: &[&str],
        stdin_input: &str,
        timeout_secs: u64,
    ) -> CliOutput {
        self.run_cli_with_stdin_env(nemesisbot_bin, args, stdin_input, timeout_secs, &[])
            .await
    }

    /// [`Self::run_cli_with_stdin`] + 显式注入子进程 env（BUG-20261207-037）。
    ///
    /// `extra_env` 逐键 `.env(k, v)`——显式键按 strip_nemesisbot_env 的豁免
    /// 语义（BUG-20261206-094：调用方已显式 `.env` 的键恒保留）在
    /// `NEMESISBOT_*` 剥离后存活。用例：`NEMESISBOT_OAUTH_ISSUER` 这类
    /// 生产面 seam 必须进 `--local` 子进程，而父进程级 env 钉住
    /// （`EnvVarSet` 等进程级 RAII）会被 092 剥离吞掉——seam 注入必须走
    /// 本方法的显式键通道，不能靠父进程环境继承。
    pub async fn run_cli_with_stdin_env(
        &self,
        nemesisbot_bin: &Path,
        args: &[&str],
        stdin_input: &str,
        timeout_secs: u64,
        extra_env: &[(&str, &str)],
    ) -> CliOutput {
        let mut full_args = vec!["--local"];
        full_args.extend(args);

        let mut cmd = tokio::process::Command::new(nemesisbot_bin);
        cmd.args(&full_args)
            .current_dir(self.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .stdin(Stdio::piped())
            .kill_on_drop(true)
            .envs(coverage_cli_env());
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        strip_nemesisbot_env_tokio(&mut cmd); // BUG-20261206-092（显式键豁免见 094）
        let spawned = cmd.spawn();
        let child = match spawned {
            Ok(c) => c,
            Err(e) => {
                return CliOutput {
                    exit_code: -1,
                    stdout: String::new(),
                    stderr: format!("Failed to execute: {}", e),
                };
            }
        };
        // Write the script, then drop stdin so the child observes EOF —
        // that's the only way a REPL/wizard reading until EOF can terminate.
        // The write happens INSIDE the same timeout guard as wait_with_output
        // (BUG-20261106-012): a child that never reads stdin (e.g. a long
        // assembly phase before the REPL starts) can let `write_all` block on
        // a full OS pipe buffer forever — with the write outside the guard the
        // timeout never fired, kill_on_drop never triggered (the Child wasn't
        // dropped), and the whole runner hung with no protection.
        let mut child_opt = Some(child);
        let wait_fut = async {
            let mut c = child_opt.take().expect("child consumed twice");
            if let Some(mut stdin) = c.stdin.take() {
                use tokio::io::AsyncWriteExt;
                let _ = stdin.write_all(stdin_input.as_bytes()).await;
                let _ = stdin.shutdown().await;
                drop(stdin);
            }
            // kill_on_drop(true) means a timeout (which drops the future,
            // which drops the Child) kills the child instead of leaking it.
            c.wait_with_output().await
        };
        match tokio::time::timeout(Duration::from_secs(timeout_secs), wait_fut).await {
            Ok(Ok(output)) => CliOutput {
                exit_code: output.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            },
            Ok(Err(e)) => CliOutput {
                exit_code: -1,
                stdout: String::new(),
                stderr: format!("Failed to execute: {}", e),
            },
            Err(_) => CliOutput {
                exit_code: -2,
                stdout: String::new(),
                stderr: format!("Command timed out ({}s)", timeout_secs),
            },
        }
    }

    /// `run_cli` with an explicit per-command timeout (seconds) — for
    /// commands that legitimately take longer than the 15s default
    /// (e.g. `model catalog-update` fetching the online catalog).
    pub async fn run_cli_with_timeout(
        &self,
        nemesisbot_bin: &Path,
        args: &[&str],
        timeout_secs: u64,
    ) -> CliOutput {
        let mut full_args = vec!["--local"];
        full_args.extend(args);

        let mut cmd = tokio::process::Command::new(nemesisbot_bin);
        cmd.args(&full_args)
            .current_dir(self.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .envs(coverage_cli_env())
            // BUG-20261129-042：超时臂的收尸语义与 stdin 版本
            // （BUG-20261106-012）对齐——timeout 到点 drop future →
            // Child drop → kill_on_drop 杀掉子进程。没有这一行，卡死
            // 的 CLI（网络挂起/死锁）超时返回 -2 后进程泄漏：占住
            // workspace 目录（TempDir 删不掉）、ghost socket 干扰后续
            // 轮次、CI runner 上跑满剩余 job 时间。
            .kill_on_drop(true);
        strip_nemesisbot_env_tokio(&mut cmd); // BUG-20261206-092
        let result = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output()).await;

        match result {
            Ok(Ok(output)) => CliOutput {
                exit_code: output.status.code().unwrap_or(-1),
                stdout: String::from_utf8_lossy(&output.stdout).to_string(),
                stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            },
            Ok(Err(e)) => CliOutput {
                exit_code: -1,
                stdout: String::new(),
                stderr: format!("Failed to execute: {}", e),
            },
            Err(_) => CliOutput {
                exit_code: -2,
                stdout: String::new(),
                stderr: format!("Command timed out ({}s)", timeout_secs),
            },
        }
    }
}

// ---------------------------------------------------------------------------
// CLI output
// ---------------------------------------------------------------------------

/// Result of a CLI command execution.
#[derive(Debug, Clone)]
pub struct CliOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl CliOutput {
    /// Check if the command succeeded (exit code 0).
    pub fn success(&self) -> bool {
        self.exit_code == 0
    }

    /// Check if stdout contains the given text.
    pub fn stdout_contains(&self, text: &str) -> bool {
        self.stdout.contains(text)
    }

    /// Check if stderr contains the given text.
    pub fn stderr_contains(&self, text: &str) -> bool {
        self.stderr.contains(text)
    }

    /// Get the first line of stdout (trimmed), truncated to max_len chars.
    pub fn stdout_first_line(&self) -> String {
        self.stdout
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .chars()
            .take(120)
            .collect()
    }
}

// ---------------------------------------------------------------------------
// HTTP helpers
// ---------------------------------------------------------------------------

/// Create an HTTP client with reasonable timeouts.
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

/// 预览截断的字节安全版：把 `n` 回退到 `s` 内最近的 char boundary。
/// pub：家族共享（str-slice-multibyte-panic 家族纪律，agent-bench 等
/// test-tools 失败现场截断同源复用，不各抄本地副本）。
///
/// BUG-20261105-029：[`http_get_json`] 的错误预览曾用裸
/// `&body[..len.min(200)]`——中文错误体（gateway 错误消息经 serde_json
/// 原样 UTF-8）第 200 字节落在多字节字符中间直接 panic，把「HTTP 错误
/// 报告」变成「测试工具崩溃」（str-slice-multibyte-panic 家族，
/// BUG-20261029-185 同款写法在测试基建的漏网点；ws-send/ws-api-send
/// 同款修复先例）。
pub fn floor_char_boundary(s: &str, mut n: usize) -> usize {
    if n >= s.len() {
        return s.len();
    }
    while n > 0 && !s.is_char_boundary(n) {
        n -= 1;
    }
    n
}

/// 单次 GET 并把 2xx 响应体解析为 JSON（非 2xx / 超时 / 非 JSON = Err）。
/// 供契约探针类前置检查使用（如 agent-bench 的 /v1/models 模型面核查）。
pub async fn http_get_json(url: &str, timeout: Duration) -> Result<Value> {
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .context("build http client")?;
    let resp = client.get(url).send().await.context(format!("GET {url}"))?;
    let status = resp.status();
    let body = resp.text().await.context("read response body")?;
    if !status.is_success() {
        let cut = floor_char_boundary(&body, body.len().min(200));
        bail!("GET {url} -> {status}: {}", &body[..cut]);
    }
    serde_json::from_str(&body).context(format!("parse JSON from {url}"))
}

/// Poll an HTTP endpoint until it returns 200 or timeout.
pub async fn wait_for_http(url: &str, timeout: Duration) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(2))
        .build()?;
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Ok(resp) = client.get(url).send().await
            && resp.status().is_success()
        {
            return Ok(());
        }
        if tokio::time::Instant::now() > deadline {
            bail!("Timeout waiting for {}", url);
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

// ---------------------------------------------------------------------------
// WebSocket helpers
// ---------------------------------------------------------------------------

/// The WebSocket stream type returned by [`ws_connect`] (named so callers can
/// hold one across await points without spelling out the full generic type).
pub type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// S26 首帧认证握手：连接建立后发 auth 文本帧（凭据在帧体），等服务端
/// `auth_ok` 才返回——调用方拿到即已认证，业务帧可直发。`auth_err`、断开
/// 或 10s（与服务端 AUTH_TIMEOUT_SECS 同量级）无回执均报错。空 token 发裸
/// `{"type":"auth"}`（引导态形态，与前端 buildAuthFrame 对齐）。
async fn ws_first_auth(stream: &mut WsStream, token: &str, ctx: &str) -> Result<()> {
    let frame = if token.is_empty() {
        serde_json::json!({ "type": "auth" })
    } else {
        serde_json::json!({ "type": "auth", "token": token })
    };
    stream
        .send(Message::Text(frame.to_string().into()))
        .await
        .with_context(|| format!("auth frame send failed: {}", ctx))?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let next = tokio::time::timeout_at(deadline, stream.next())
            .await
            .map_err(|_| anyhow::anyhow!("auth handshake timed out after 10s: {}", ctx))?;
        match next {
            Some(Ok(Message::Text(text))) => {
                let v: serde_json::Value = serde_json::from_str(&text)
                    .with_context(|| format!("auth reply not JSON: {}", text))?;
                match v.get("type").and_then(|t| t.as_str()) {
                    Some("auth_ok") => return Ok(()),
                    Some("auth_err") => {
                        anyhow::bail!("authentication rejected ({}): {}", ctx, text)
                    }
                    _ => continue, // 认证窗口抢跑的其它帧：跳过继续等回执
                }
            }
            Some(Ok(_)) => continue,
            Some(Err(e)) => anyhow::bail!("WS error while awaiting auth_ok ({}): {}", ctx, e),
            None => anyhow::bail!("connection closed during auth handshake: {}", ctx),
        }
    }
}

/// Connect to WebSocket and complete S26 first-frame auth with the token.
///
/// URL 恒净（query token 载体已退役）；凭据走连接内 auth 帧。Bounded at
/// 15s（TCP+握手）+ 10s（auth 回执）。Without this, connecting to a
/// half-dead port (e.g. a kernel-orphaned LISTEN socket whose owning
/// process is gone — TCP connect succeeds but nothing ever completes the
/// WS handshake) hangs forever and freezes the whole suite.
pub async fn ws_connect(port: u16, token: &str) -> Result<WsStream> {
    let url = format!("ws://127.0.0.1:{}/ws", port);
    let connect = tokio_tungstenite::connect_async(&url);
    let (mut stream, _) = tokio::time::timeout(Duration::from_secs(15), connect)
        .await
        .map_err(|_| anyhow::anyhow!("WebSocket connect timed out after 15s: {}", url))?
        .with_context(|| format!("WebSocket connect failed: {}", url))?;
    ws_first_auth(&mut stream, token, &url).await?;
    Ok(stream)
}

/// Per-process stable session id for harness-sent `chat.send` frames.
///
/// 无锚拒绝守卫配套（2026-12-04 legacy 大桶根修）：服务端已拒绝不带
/// session_id 的 chat.send。harness 侧每进程铸造一个稳定 sid（pid + 进程
/// 启动毫秒）全程复用——旧「全体共享 legacy 大桶」的多轮连续性语义由
/// 「全体共享一个命名会话」等价承接，消费方零改动；pid+启动毫秒保证
/// 跨进程唯一。
pub fn harness_session_id() -> String {
    static HARNESS_SID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    HARNESS_SID
        .get_or_init(|| {
            let millis = chrono::Utc::now().timestamp_millis();
            format!("harness-{}-{}", std::process::id(), millis)
        })
        .clone()
}

/// Send a chat message via WebSocket and wait for a response.
pub async fn ws_send_and_recv(
    stream: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    content: &str,
    timeout_secs: u64,
) -> Result<String> {
    // 无锚拒绝守卫配套（2026-12-04 legacy 大桶根修）：服务端已拒绝不带
    // session_id 的 chat.send——每进程铸造一个稳定 sid 全程复用。旧语义
    // （全部调用共享 legacy 大桶、多轮连续性成立）由「全体共享一个命名
    // 会话」等价承接，消费方零改动；pid+启动毫秒保证跨进程唯一。
    let msg = json!({
        "type": "message",
        "module": "chat",
        "cmd": "send",
        "data": {
            "content": content,
            "session_id": harness_session_id(),
        },
        "timestamp": chrono::Local::now().to_rfc3339()
    });
    stream.send(Message::Text(msg.to_string().into())).await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    loop {
        let resp = tokio::time::timeout_at(deadline, stream.next()).await;
        match resp {
            Ok(Some(Ok(Message::Text(text)))) => {
                let text = text.to_string();
                if let Ok(v) = serde_json::from_str::<Value>(&text) {
                    let msg_type = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    let module = v.get("module").and_then(|m| m.as_str()).unwrap_or("");
                    let cmd = v.get("cmd").and_then(|c| c.as_str()).unwrap_or("");

                    if msg_type == "message" && module == "chat" && cmd == "receive" {
                        // user 回声帧（发送确认，server 广播给发起连接）不是
                        // 回复——跳过继续等 assistant 帧；否则回声抢跑被误读
                        // 为回复（收到的「reply」是测试自己发的内容）。
                        if v["data"]["role"].as_str() == Some("user") {
                            continue;
                        }
                        let content = v["data"]["content"].as_str().unwrap_or("").to_string();
                        return Ok(content);
                    }
                    if msg_type == "system" && module == "error" {
                        let err = v["data"]["content"]
                            .as_str()
                            .unwrap_or("unknown error")
                            .to_string();
                        bail!("Error response: {}", err);
                    }
                    continue;
                }
                return Ok(text);
            }
            Ok(Some(Ok(Message::Ping(_)))) => continue,
            Ok(Some(Ok(Message::Pong(_)))) => continue,
            Ok(Some(Ok(other))) => return Ok(other.to_string()),
            Ok(Some(Err(e))) => bail!("WebSocket error: {}", e),
            Ok(None) => bail!("WebSocket closed"),
            Err(_) => bail!("Timeout waiting for response ({}s)", timeout_secs),
        }
    }
}

// ---------------------------------------------------------------------------
// 持久 WS 连接驱动（场景级真机测试，2026-09-23 多会话并行清账批）
// ---------------------------------------------------------------------------

/// 在**已建立的** WS 连接上发送一帧 JSON 协议消息。
///
/// 与 [`ws_send_and_recv`] 的「一连接一请求」形态不同，场景测试需要单连接
/// 内交织多发（chat.send + WSAPI request）多收（echo/回执/assistant 帧/
/// response 帧）——这里只管发送，接收方用 [`ws_recv_matching`] 按谓词取帧。
pub async fn ws_send_json(stream: &mut WsStream, frame: &Value) -> Result<()> {
    stream
        .send(Message::Text(frame.to_string().into()))
        .await
        .map_err(|e| anyhow::anyhow!("ws send failed: {e}"))
}

/// 在持久连接上逐帧读取，直到出现谓词命中的帧或超时。
///
/// 命中帧返回；其余帧（user 回声、回执、无关推送、Ping/Pong）**被丢弃**——
/// 需要保留沿途帧的断言请按真实到达次序依次调用本函数（帧序即断言序）。
pub async fn ws_recv_matching(
    stream: &mut WsStream,
    timeout: Duration,
    what: &str,
    mut pred: impl FnMut(&Value) -> bool,
) -> Result<Value> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let next = tokio::time::timeout_at(deadline, stream.next())
            .await
            .map_err(|_| anyhow::anyhow!("timeout ({timeout:?}) waiting for {what}"))?;
        match next {
            Some(Ok(Message::Text(text))) => {
                let Ok(v) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if pred(&v) {
                    return Ok(v);
                }
            }
            Some(Ok(Message::Ping(_))) | Some(Ok(Message::Pong(_))) => continue,
            Some(Ok(_)) => continue,
            Some(Err(e)) => bail!("ws error while waiting for {what}: {e}"),
            None => bail!("ws closed while waiting for {what}"),
        }
    }
}

/// chat.receive 帧谓词：type=message + module=chat + cmd=receive，且
/// （None = 不限该维度）会话 id / 角色匹配、内容包含 `contains`。
pub fn chat_receive_match(
    v: &Value,
    session_id: Option<&str>,
    role: Option<&str>,
    contains: &str,
) -> bool {
    v.get("type").and_then(|t| t.as_str()) == Some("message")
        && v.get("module").and_then(|m| m.as_str()) == Some("chat")
        && v.get("cmd").and_then(|c| c.as_str()) == Some("receive")
        && role.is_none_or(|r| v["data"]["role"].as_str() == Some(r))
        && session_id.is_none_or(|s| v["data"]["session_id"].as_str() == Some(s))
        && v["data"]["content"]
            .as_str()
            .is_some_and(|c| c.contains(contains))
}

// ---------------------------------------------------------------------------
// Test result tracking
// ---------------------------------------------------------------------------

use std::sync::atomic::{AtomicUsize, Ordering};

static PASSED: AtomicUsize = AtomicUsize::new(0);
static FAILED: AtomicUsize = AtomicUsize::new(0);
static SKIPPED: AtomicUsize = AtomicUsize::new(0);

/// Reset the global test counters.
pub fn reset_counters() {
    PASSED.store(0, Ordering::SeqCst);
    FAILED.store(0, Ordering::SeqCst);
    SKIPPED.store(0, Ordering::SeqCst);
}

/// Get the current test counters.
pub fn get_counters() -> (usize, usize, usize) {
    (
        PASSED.load(Ordering::SeqCst),
        FAILED.load(Ordering::SeqCst),
        SKIPPED.load(Ordering::SeqCst),
    )
}

/// A single test result.
#[derive(Debug, Clone)]
pub struct TestResult {
    pub name: String,
    pub passed: bool,
    pub message: String,
}

/// Record a passing test.
pub fn pass(name: &str, msg: impl Into<String>) -> TestResult {
    PASSED.fetch_add(1, Ordering::SeqCst);
    TestResult {
        name: name.to_string(),
        passed: true,
        message: msg.into(),
    }
}

/// Record a failing test.
pub fn fail(name: &str, msg: impl Into<String>) -> TestResult {
    FAILED.fetch_add(1, Ordering::SeqCst);
    TestResult {
        name: name.to_string(),
        passed: false,
        message: msg.into(),
    }
}

/// Record a skipped test.
pub fn skip(name: &str, msg: impl Into<String>) -> TestResult {
    SKIPPED.fetch_add(1, Ordering::SeqCst);
    TestResult {
        name: name.to_string(),
        passed: true,
        message: format!("SKIP: {}", msg.into()),
    }
}

// ---------------------------------------------------------------------------
// Binary resolution
// ---------------------------------------------------------------------------

/// Resolve the project root directory from the current executable location.
pub fn resolve_project_root() -> Result<PathBuf> {
    let exe_dir = std::env::current_exe()?.parent().unwrap().to_path_buf();

    // Try going up from test-tools/integration-test/target/release/.
    // 12 层覆盖 cargo llvm-cov 的嵌套产物目录（<covdir>/llvm-cov-target/debug/deps
    // 比标准 target/debug/deps 深 2 层；5 层上限会差一轮 check 不到 workspace root，
    // 曾致 llvm-cov 下 254 个 spawn 子进程的测试连环失败）。
    let mut dir = exe_dir.clone();
    for _ in 0..12 {
        if dir.join("Cargo.toml").exists()
            && std::fs::read_to_string(dir.join("Cargo.toml"))?.contains("[workspace]")
        {
            return Ok(dir);
        }
        if !dir.pop() {
            break;
        }
    }
    bail!("Could not find workspace root from {}", exe_dir.display());
}

/// Resolve the nemesisbot binary path.
///
/// `NEMESISBOT_TEST_BIN` overrides the default target-dir resolution so a
/// coverage-instrumented build (`cargo llvm-cov -p nemesisbot --no-run`,
/// which lands in its own target dir) can be driven through the same L2
/// pipeline. Falls back to the normal lookup when unset or missing.
pub fn resolve_nemesisbot_bin() -> Result<PathBuf> {
    if let Ok(bin) = std::env::var("NEMESISBOT_TEST_BIN") {
        let bin = PathBuf::from(bin);
        if bin.exists() {
            return Ok(bin);
        }
        bail!(
            "NEMESISBOT_TEST_BIN={} does not exist; refusing silent fallback",
            bin.display()
        );
    }
    let root = resolve_project_root()?;
    let bin = root.join("target/release/nemesisbot.exe");
    if bin.exists() {
        return Ok(bin);
    }
    let bin = root.join("target/debug/nemesisbot.exe");
    if bin.exists() {
        return Ok(bin);
    }
    bail!("nemesisbot binary not found in target/release or target/debug");
}

/// 陈旧桩错误标记（BUG 2026-12-12：消费点 `unwrap_or_else` 一刀切兜底把本闸
/// 缴械——stale 拒绝与 not-found 共用 `Err` 通道，调用方无法区分，fallback 回落
/// 到同一个陈旧路径。消费点必须经 [`require_fresh_ai_server_bin`] 或用
/// [`is_stale_oracle_error`] 分道：stale 硬失败，仅 not-found 可回落）。
pub const STALE_ORACLE_MARKER: &str = "TestAIServer binary is STALE";

/// 判定解析 Err 是否为「桩陈旧」硬失败类。stale 禁任何回落（fallback=同一陈旧
/// 路径，闸缴械＝静默判错）；仅 not-found 类 Err 允许走标准路径 fallback。
pub fn is_stale_oracle_error(err: &anyhow::Error) -> bool {
    err.to_string().contains(STALE_ORACLE_MARKER)
}

/// 测试工具消费点统一入口：解析 TestAIServer 桩路径并强制新鲜度。
/// - 解析成功 → 路径；
/// - 陈旧（含 [`STALE_ORACLE_MARKER`]）→ eprintln 闸完整文案 + `exit(2)` 硬失败，
///   绝不回落（回落=同一陈旧路径，正是 BUG 2026-12-12 缴械形态）；
/// - 仅 not-found → 回落标准路径（旧行为，legacy 布局兜底）。
pub fn require_fresh_ai_server_bin() -> PathBuf {
    match resolve_ai_server_bin() {
        Ok(p) => p,
        Err(e) if is_stale_oracle_error(&e) => {
            eprintln!("ERROR: {e:#}");
            std::process::exit(2);
        }
        Err(_) => {
            let root = resolve_project_root().unwrap_or_else(|_| PathBuf::from("."));
            root.join("test-tools/TestAIServer/testaiserver.exe")
        }
    }
}

/// Resolve the AI server binary path (Go TestAIServer).
pub fn resolve_ai_server_bin() -> Result<PathBuf> {
    let root = resolve_project_root()?;
    // Go TestAIServer in test-tools/
    let bin = root.join("test-tools/TestAIServer/testaiserver.exe");
    if bin.exists() {
        check_ai_server_bin_freshness(&bin, &root)?;
        return Ok(bin);
    }
    // Fallback: check target/ for any legacy builds
    let bin = root.join("target/release/ai-server.exe");
    if bin.exists() {
        return Ok(bin);
    }
    let bin = root.join("target/debug/ai-server.exe");
    if bin.exists() {
        return Ok(bin);
    }
    bail!(
        "AI server binary not found (checked test-tools/TestAIServer/testaiserver.exe and target/)"
    );
}

/// BUG-20261203-019 防线：预构建 oracle 二进制陈旧 = 静默判错（v5b steer
/// 三连败根因——exe 早于 v_models.go 尾部 strip 修复 1.5h，旧 oracle 把
/// steer-phase contract 当 last message 落 help 文本兜底臂）。任一 .go 源
/// 比 exe 新超 60s 容差即 loud 拒绝（60s 容差：全新 git checkout 各文件
/// mtime 只差秒级，不误伤）。legacy target/ 回落路径无源码对应关系，不查。
fn check_ai_server_bin_freshness(bin: &Path, root: &Path) -> Result<()> {
    let bin_mtime = std::fs::metadata(bin)
        .with_context(|| format!("stat {}", bin.display()))?
        .modified()?;
    let src_dir = root.join("test-tools/TestAIServer");
    let newest = newest_go_source(&src_dir)?;
    if let Some((src, mtime)) = newest
        && mtime > bin_mtime + Duration::from_secs(60)
    {
        bail!(
            "{STALE_ORACLE_MARKER}: {} is older than {} — the prebuilt oracle binary no longer matches its Go sources (silent-wrong oracle behavior, BUG-20261203-019). Rebuild first:\n  cd test-tools/TestAIServer && go build -o testaiserver.exe .",
            bin.display(),
            src.display()
        );
    }
    Ok(())
}

/// 递归找 test-tools/TestAIServer 下 mtime 最新的 .go 源文件（目录树很小，
/// std::fs 手写递归，不引依赖）。
fn newest_go_source(dir: &Path) -> Result<Option<(PathBuf, std::time::SystemTime)>> {
    let mut best: Option<(PathBuf, std::time::SystemTime)> = None;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = match std::fs::read_dir(&d) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().and_then(|e| e.to_str()) == Some("go")
                && let Ok(md) = entry.metadata()
                && let Ok(mtime) = md.modified()
                && best.as_ref().is_none_or(|(_, t)| mtime > *t)
            {
                best = Some((p, mtime));
            }
        }
    }
    Ok(best)
}

// ---------------------------------------------------------------------------
// Port cleanup (Windows)
// ---------------------------------------------------------------------------

/// Kill processes listening on the specified ports.
pub fn cleanup_ports(ports: &[u16]) {
    for port in ports {
        // Use netstat to find PIDs, then taskkill
        let output = std::process::Command::new("cmd")
            .args([
                "/c",
                &format!("netstat -ano | findstr :{} | findstr LISTENING", port),
            ])
            .output();
        if let Ok(out) = output {
            let stdout = String::from_utf8_lossy(&out.stdout);
            for line in stdout.lines() {
                let parts: Vec<&str> = line.split_whitespace().collect();
                if let Some(pid) = parts.last()
                    && let Ok(pid_num) = pid.parse::<u32>()
                {
                    let _ = std::process::Command::new("taskkill")
                        .args(["/F", "/PID", &pid_num.to_string()])
                        .output();
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Print helpers
// ---------------------------------------------------------------------------

/// Print a test suite header.
pub fn print_suite_header(name: &str) {
    println!("\n--- {} ---", name);
}

/// Print test results summary and return whether all passed.
pub fn print_results(results: &[TestResult]) -> bool {
    let mut pass_count = 0;
    let mut fail_count = 0;
    let mut skip_count = 0;

    for result in results {
        let status = if result.message.starts_with("SKIP:") {
            skip_count += 1;
            "SKIP"
        } else if result.passed {
            pass_count += 1;
            "PASS"
        } else {
            fail_count += 1;
            "FAIL"
        };
        println!("  [{:<4}] {} - {}", status, result.name, result.message);
    }

    println!("{}", "-".repeat(60));
    println!(
        "  Total: {} | Passed: {} | Failed: {} | Skipped: {}",
        pass_count + fail_count + skip_count,
        pass_count,
        fail_count,
        skip_count
    );

    fail_count == 0
}

#[cfg(test)]
mod tests;
