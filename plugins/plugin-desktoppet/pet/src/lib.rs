//! 方块桌宠 —— 零贴图，方块、颜色、动画全部由代码生成。
//!
//! 编译形态：
//! - `desktop-pet.exe`：独立运行（`cargo run --release`）
//! - `desktop_pet.dll`（cdylib）：三方加载，C ABI 见 `ffi.rs`
//! - `desktop-pet.exe --managed`：托管形态（网关侧插件壳拉起，见 `managed.rs`）

pub mod actions;
pub mod anim;
pub mod app;
pub mod audio;
pub mod bubble;
pub mod chat;
pub mod console;
pub mod engine;
pub mod ffi;
pub mod gfx;
pub mod log;
pub mod managed;
pub mod mcp;
pub mod model;
pub mod persist;
pub mod server;
pub mod skins;

use app::App;
use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 端口文件落点：环境变量 `DESKTOP_PET_PORT_FILE`（非空）优先，否则系统临时
/// 目录下的 `desktop-pet.port`。环境变量是插件壳与测试的注入缝——壳在
/// 自己的覆盖变量（`NEMESIS_DESKTOPPET_PORT_FILE`）设了值时，经它把落点
/// 指到私有路径再拉起桌宠（隔离实例、测试）；不设则与独立运行时是同一个
/// 文件（同一个端口文件 = 同一个桌宠身份），壳据此找到已经在跑的桌宠。
pub fn port_file_path() -> std::path::PathBuf {
    port_file_path_from(std::env::var("DESKTOP_PET_PORT_FILE").ok())
}

/// [`port_file_path`] 的纯函数形态（环境变量值由调用方读入）
fn port_file_path_from(override_value: Option<String>) -> std::path::PathBuf {
    match override_value {
        Some(p) if !p.trim().is_empty() => std::path::PathBuf::from(p),
        _ => std::env::temp_dir().join("desktop-pet.port"),
    }
}

/// 能力声明行（`--check` 的标准输出）。监督者据此判定执行体是否支持托管：
/// 旧版执行体不认识 `--check`，不会打印这一行。
pub fn capability_line() -> String {
    format!(
        "desktop-pet caps managed=1 supervisor=1 version={}",
        env!("CARGO_PKG_VERSION")
    )
}

/// `--check` 入口：打印能力声明后返回（调用方随即退出）。
pub fn print_capabilities() {
    println!("{}", capability_line());
}

/// 托管形态入口：桌宠由网关侧插件壳拉起，不带控制台与 MCP 服务，生死绑定
/// 在线监督者连接（`{"hello":"supervisor"}` 握手的连接归零超时即自退）。
pub fn run_managed() {
    managed::mark_managed();
    run_host(false, Some("off".into()));
}

/// 单实例接管：端口文件里若记着一个还活着的旧桌宠，请它退出并等它离场。
/// 没有这一步时，旧实例会一直占着 MCP 端口 8808，新实例绑定失败又只打到没人看的
/// stderr——AI 的 say 全进了看不见的旧实例，用户盯着新桌宠等气泡（"弹不出来"实录）。
fn takeover_previous() {
    let port_file = port_file_path();
    let Ok(text) = std::fs::read_to_string(&port_file) else {
        return;
    };
    let Ok(port) = text.trim().parse::<u16>() else {
        return;
    };
    let Ok(addr) = format!("127.0.0.1:{port}").parse::<SocketAddr>() else {
        return;
    };
    // 远程请旧实例退出（quit 钩子会让它的事件循环自然退出、释放 MCP 端口）
    let asked = TcpStream::connect_timeout(&addr, Duration::from_millis(500))
        .is_ok_and(|mut s| s.write_all(b"{\"action\":\"quit\"}\n").is_ok() && s.flush().is_ok());
    if !asked {
        return; // 旧实例不在了（端口文件是陈旧的），直接启动
    }
    // 等旧实例的服务端口关闭（进程退出），最多 ~2.5s；MCP 端口的残余等待交给绑定重试
    for _ in 0..25 {
        if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_err() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    // 仍连得上 = 旧实例僵死（quit 写进没人读的 socket）。凭 pid 文件核对进程
    // 映像后强杀：否则双桌宠并存 + 新实例 MCP 8808 绑定失败（AI 遥控静默降级）。
    // 托管形态不强杀：被请退的实例若处于锁屏/睡眠挂起态，要等恢复才处理 quit
    // （可能是用户自己开的实例，不能替用户结束）；托管形态又不带 MCP 服务，
    // 并存期间没有端口可抢，等它恢复后自行离场。
    if TcpStream::connect_timeout(&addr, Duration::from_millis(100)).is_ok()
        && !managed::is_managed()
    {
        let pid_file = std::env::temp_dir().join("desktop-pet.pid");
        if let Ok(text) = std::fs::read_to_string(&pid_file) {
            if let Ok(pid) = text.trim().parse::<u32>() {
                if force_kill_if_ours(pid) {
                    log::error("旧实例僵死无响应，已强制结束并接管");
                }
            }
        }
    }
}

/// 强杀指定进程——仅当其映像与当前 exe 相同（pid 可能被系统复用，误杀不可承受）。
fn force_kill_if_ours(pid: u32) -> bool {
    use winapi::um::handleapi::CloseHandle;
    use winapi::um::processthreadsapi::{OpenProcess, TerminateProcess};
    use winapi::um::winbase::QueryFullProcessImageNameW;
    const PROCESS_TERMINATE: u32 = 0x0001;
    const PROCESS_QUERY_LIMITED: u32 = 0x1000;
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut killed = false;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        if QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 {
            let other = String::from_utf16_lossy(&buf[..len as usize]);
            let me = std::env::current_exe()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default();
            if !me.is_empty() && other.eq_ignore_ascii_case(&me) {
                killed = TerminateProcess(h, 1) != 0;
            }
        }
        CloseHandle(h);
        killed
    }
}

/// 启动桌宠宿主（阻塞当前线程直到退出）。
/// `auto_console`：是否自动拉起控制台进程（exe 模式 true；DLL 模式 false，
/// 因为 current_exe 是三方宿主程序）。
/// `mcp_addr`：MCP Server（HTTP）监听地址；None = 读环境变量 `DESKTOP_PET_MCP`，
/// 默认 `0.0.0.0:8808`；传 "off" 关闭。
pub fn run_host(auto_console: bool, mcp_addr: Option<String>) {
    log::init();
    log::info("桌宠启动");
    // 接管先于写 pid：takeover 僵死强杀读的是 pid 文件，若先写自己会被
    // 自己覆盖（然后强杀自己、卡死旧实例永生——实测四进程并存实录）。
    takeover_previous();
    let _ = std::fs::write(
        std::env::temp_dir().join("desktop-pet.pid"),
        std::process::id().to_string(),
    );
    let shared = Arc::new(Mutex::new(server::Shared::default()));
    // 配置持久化：文件值合并进默认 Shared（副作用由帧轮询接管，见 persist.rs）
    if let (Some(v), Ok(mut guard)) = (persist::load_config(), shared.try_lock()) {
        persist::apply_saved(&mut guard, &v);
    }
    let (lines_tx, lines_rx) = std::sync::mpsc::channel::<server::LineReq>();
    let _ = ffi::install_channels(lines_tx.clone(), shared.clone());

    let _port = server::spawn(shared.clone(), lines_tx.clone(), auto_console);

    // 对话框子进程：winit 0.30 事件循环进程级单例，进程内第二线程跑
    // eframe 会 RecreationAttempt panic（活体验收实录）——控制台同款
    // 独立进程形态。exe 形态（含托管）启动即带隐藏窗；DLL 形态诚实缺席
    // （current_exe 是宿主程序不能自拉，拉起开关关）
    chat::init(_port, auto_console || managed::is_managed());

    let addr = mcp_addr
        .or_else(|| std::env::var("DESKTOP_PET_MCP").ok())
        .unwrap_or_else(|| "0.0.0.0:8808".into());
    if addr != "off" {
        mcp::spawn(&addr, lines_tx.clone(), shared.clone());
    }

    let mut app = App::new(shared, lines_rx);
    let el = {
        use winit::platform::windows::EventLoopBuilderExtWindows;
        winit::event_loop::EventLoop::builder()
            .with_any_thread(true) // DLL 模式下宿主跑在内部线程
            .build()
            .expect("创建事件循环失败")
    };
    el.run_app(&mut app).expect("事件循环退出异常");
}

/// 独立 exe 入口。
pub fn run_standalone(mcp_addr: Option<String>) {
    run_host(true, mcp_addr);
}
