//! 宿主执行环境探测（看板标准有效性闸批 1）。
//!
//! [`host_env_facts`] 输出 [`nemesis_board::HostEnvFacts`]：进程级
//! `OnceLock` 轻量无弹窗客观探测（管理员权限 / GUI 会话 / 网络隔离能力 /
//! PATH 工具链），`allow_out_of_env_criteria` 用户开关每次现读 config
//! （热生效）。探测异常一律保守回落 false——宁可少写不可谎报能力。
//!
//! 消费点：planner 拆解 / replan / 本地派发 / 集群 worker（B 端本地探测，
//! 不跨 RPC 传大文本）/ 评审注入链。单一真相源 = 探测本体在本模块，
//! 事实形状与渲染在 `nemesis_board::host_env`。
//!
//! 探测口径：
//! - Windows 提权 = `net session` 退出码 0（需 SeDebug/管理员 token 才
//!   成功）；Linux/macOS = `id -u` == 0。
//! - GUI 会话 = Windows `SESSIONNAME` 在场且非 `Services`；unix
//!   `DISPLAY` / `WAYLAND_DISPLAY` 在场。
//! - 网络隔离能力 = Windows 同提权（防火墙级隔离需管理员）；Linux =
//!   `bwrap --unshare-net` 试跑探针（限时 4s）；macOS 无内核级隔离 =
//!   false。
//! - 工具链 = PATH 目录枚举固定名单（cargo/rustc/node/npm/python/
//!   python3/go/java/git/dotnet）。

use std::path::Path;
use std::sync::OnceLock;

/// 探测产物（不含 config 开关——开关每次现读，不缓存）。
struct ProbeFacts {
    is_elevated: bool,
    has_gui_session: bool,
    network_isolation_available: bool,
    toolchains: Vec<String>,
}

fn probe_cache() -> &'static ProbeFacts {
    static P: OnceLock<ProbeFacts> = OnceLock::new();
    P.get_or_init(probe)
}

fn probe() -> ProbeFacts {
    let is_elevated = probe_elevated();
    ProbeFacts {
        is_elevated,
        has_gui_session: probe_gui_session(),
        network_isolation_available: probe_network_isolation(is_elevated),
        toolchains: detect_toolchains(),
    }
}

/// 组装 [`nemesis_board::HostEnvFacts`]：探测缓存 + config 现读旗标。
/// `home` = config.json 所在目录（None / 读失败 = 开关 false）。
pub fn host_env_facts(home: Option<&Path>) -> nemesis_board::HostEnvFacts {
    let p = probe_cache();
    let mut f = nemesis_board::HostEnvFacts::fallback();
    f.is_elevated = p.is_elevated;
    f.has_gui_session = p.has_gui_session;
    f.network_isolation_available = p.network_isolation_available;
    f.available_toolchains = p.toolchains.clone();
    f.allow_out_of_env_criteria = read_allow_flag(home);
    f
}

/// 渲染好的 `# 宿主执行环境事实` 段（注入面便捷封装）。
pub fn host_env_context(home: Option<&Path>) -> Option<String> {
    Some(nemesis_board::render_host_env_facts(&host_env_facts(home)))
}

fn read_allow_flag(home: Option<&Path>) -> bool {
    home.and_then(|h| nemesis_config::load_config(&h.join("config.json")).ok())
        .and_then(|c| c.board)
        .map(|b| b.plan.allow_out_of_env_criteria)
        .unwrap_or(false)
}

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(target_os = "windows")]
fn spawn_quiet(cmd: &mut std::process::Command) -> Option<std::process::ExitStatus> {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(CREATE_NO_WINDOW);
    match cmd.output() {
        Ok(out) => Some(out.status),
        Err(_) => None,
    }
}

#[cfg(target_os = "windows")]
fn probe_elevated() -> bool {
    spawn_quiet(std::process::Command::new("net").arg("session"))
        .map(|s| s.success())
        .unwrap_or(false)
}

#[cfg(not(target_os = "windows"))]
fn probe_elevated() -> bool {
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim() == "0")
        .unwrap_or(false)
}

#[cfg(target_os = "windows")]
fn probe_gui_session() -> bool {
    match std::env::var("SESSIONNAME") {
        Ok(s) => !s.is_empty() && !s.eq_ignore_ascii_case("Services"),
        Err(_) => false,
    }
}

#[cfg(not(target_os = "windows"))]
fn probe_gui_session() -> bool {
    ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|k| std::env::var(k).map(|v| !v.is_empty()).unwrap_or(false))
}

#[cfg(target_os = "windows")]
fn probe_network_isolation(is_elevated: bool) -> bool {
    // Windows 防火墙级隔离（netsh advfirewall）需管理员——同提权口径。
    is_elevated
}

#[cfg(not(target_os = "windows"))]
fn probe_network_isolation(_is_elevated: bool) -> bool {
    // Linux：bubblewrap `--unshare-net` 试跑探针（限时 4s；超时/失败 =
    // 无能力）。macOS：无内核级隔离，恒 false。
    if std::env::consts::OS != "linux" {
        return false;
    }
    let bwrap = ["bwrap", "/usr/bin/bwrap"]
        .iter()
        .find(|n| which_exists(n))
        .cloned();
    let Some(bwrap) = bwrap else {
        return false;
    };
    let Ok(mut child) = std::process::Command::new(bwrap)
        .args(["--unshare-net", "--dev-bind", "/", "/", "/bin/true"])
        .spawn()
    else {
        return false;
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(_) => return false,
        }
    }
}

fn which_exists(name: &str) -> bool {
    let exe_suffix = if std::env::consts::OS == "windows" {
        ".exe"
    } else {
        ""
    };
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .any(|dir| dir.join(format!("{name}{exe_suffix}")).is_file())
}

const TOOLCHAIN_NAMES: &[&str] = &[
    "cargo", "rustc", "node", "npm", "python", "python3", "go", "java", "git", "dotnet",
];

fn detect_toolchains() -> Vec<String> {
    TOOLCHAIN_NAMES
        .iter()
        .filter(|n| which_exists(n))
        .map(|n| (*n).to_string())
        .collect()
}
