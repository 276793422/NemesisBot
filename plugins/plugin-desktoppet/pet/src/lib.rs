//! 方块桌宠 —— 零贴图，方块、颜色、动画全部由代码生成。
//!
//! 编译形态（B3 起 `[[bin]]` 退役；2026-12-27 起 cdylib target 撤除，crate
//! = 纯 rlib——pet_* 导出经静态并入从 plugin_desktoppet.dll 出面）：
//! - `pet_*` 宿主 ABI（见 `ffi.rs`）：托管形态的入口——nemesisbot pet 进程
//!   LoadLibrary 直载。2026-12-25 单 dll 融合后宿主装载的是插件壳
//!   `plugin_desktoppet.dll`（本 crate 的六导出经壳的 `#[used]` 锚静态并入
//!   壳 cdylib）。独立 cdylib 产物 `desktop_pet.dll`（三方 ctypes 直载通道）
//!   2026-12-27 随 MCP 停用批一并撤除（外部直驱面全收）。对话框是
//!   **本进程的第二个窗口**，挂在桌宠同一个事件循环上（`chatwin.rs`）——
//!   唤出桌宠只起这一个子进程，不再有对话框子进程
//!
//! 命令/事件面：统一通道反连（`ws_link.rs` 直连 gateway /ws）是唯一对外
//! 通道。MCP Server（`mcp.rs`，HTTP）2026-12-27 用户拍板停用——无鉴权裸
//! HTTP 面不保留，`run_host` 不再拉起；代码整体保留（恢复方式见 run_host
//! 内注释）。

pub mod actions;
pub mod anim;
pub mod app;
pub mod audio;
pub mod bubble;
pub mod chat;
pub mod chatwin;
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
pub mod ws_link;

use app::App;
use std::sync::{Arc, Mutex};

/// 能力声明行。形态契约锁：nemesisbot 的 `--pet-check` 预解析臂打印**字节
/// 相同**的一行（零依赖硬编码，版本段取宿主版本；见 nemesisbot/src/main.rs
/// 桌宠 UI 子进程臂注释）——壳 executor 的 `parse_capability_line` 据此判定
/// 执行体可用。本函数与 `managed/tests.rs::capability_line_shape` 把行形态
/// 钉在这里，两侧任一漂移测试即红。
pub fn capability_line() -> String {
    format!(
        "desktop-pet caps managed=1 supervisor=1 version={}",
        env!("CARGO_PKG_VERSION")
    )
}

/// 启动桌宠宿主（阻塞当前线程直到退出）。
/// `mcp_addr`：MCP Server（HTTP）监听地址——2026-12-27 拍板停用后形参仅
/// 保持 FFI 契约兼容，不再消费（不传、传值、传 "off" 行为一致：不起 MCP）。
pub fn run_host(mcp_addr: Option<String>) {
    log::init();
    log::info("桌宠启动");
    let shared = Arc::new(Mutex::new(server::Shared::default()));
    // 配置持久化：文件值合并进默认 Shared（副作用由帧轮询接管，见 persist.rs）
    if let (Some(v), Ok(mut guard)) = (persist::load_config(), shared.try_lock()) {
        persist::apply_saved(&mut guard, &v);
    }
    let (lines_tx, lines_rx) = std::sync::mpsc::channel::<server::LineReq>();
    let _ = ffi::install_channels(lines_tx.clone(), shared.clone());

    // 监督者租约装配（托管形态带失去监督者自退动作）：server::spawn 把租约
    // 交出来，ws_link auth 成功授予、serve 终态归还。
    let lease = server::spawn(shared.clone());

    // 统一通道反连（2026-12-25 批 B1 接入、B2 起承载全部对话流量，B3 起是
    // 唯一对外命令/事件面）：桌宠作为 consumer 直连 gateway /ws 端点
    // （Dashboard 同款鉴权与帧协议）。env 指向反连配置文件路径（gateway
    // 装配期落盘 desktop-pet.ws.json）；缺席 = 未启用，安静返回。
    ws_link::spawn(lease, lines_tx.clone());

    // 对话框不在这里起：它是桌宠事件循环上的第二个窗口，首次呼出才创建
    // （chat.rs 模块头 + app.rs `chat_service`）。

    // 2026-12-27 用户拍板：MCP 外部直驱面停用（无鉴权裸 HTTP——同机任意
    // 进程可免密遥控桌宠，暴露面不值得为保留一个可选通道承担）。`mcp::spawn`
    // 调用整体注释，代码保留：恢复缺省 0.0.0.0:8808 监听时取消下方注释即可
    // （`mcp.rs` 模块与 ffi.rs 的 mcp 键解析原样保留，pet_start 接口契约
    // 不变——传 mcp 键不再起服务，诚实停用）：
    // let addr = mcp_addr
    //     .or_else(|| std::env::var("DESKTOP_PET_MCP").ok())
    //     .unwrap_or_else(|| "0.0.0.0:8808".into());
    // if addr != "off" {
    //     mcp::spawn(&addr, lines_tx.clone(), shared.clone());
    // }
    let _ = mcp_addr; // 停用期占位：形参保留（FFI 契约不变），不消费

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
