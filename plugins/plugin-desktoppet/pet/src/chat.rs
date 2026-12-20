//! 桌宠对话框：独立子进程跑 eframe（控制台同款进程形态）。winit 0.30 的
//! 事件循环是**进程级单例**（`EventLoopError::RecreationAttempt`），进程内
//! 第二线程跑 eframe 会在主线程建循环时 panic——对话窗与桌宠主窗不能共存
//! 于一个事件循环，控制台从来都是独立进程，对话框对齐同款。
//!
//! **主进程侧（控制面）**：[`init`](fn@init) 记端口并按形态拉起子进程
//! （exe 形态启动即带隐藏窗；DLL 形态 current_exe 是宿主程序不能自拉，
//! 开关关闭）；[`toggle`](fn@toggle) 双击/菜单呼出——子进程活着就广播
//! chat_toggle（子进程读线程转显隐位），死了就带 `--shown` 重拉（spawn 即
//! 显，免首轮对齐竞窗）。子进程的可见性经 `{"action":"chat_vis"}` 上行
//! 回报，主线程命令排水镜像进 [`VISIBLE`]（气泡呈现规则读这里）。
//!
//! **子进程侧（数据面）**：与本进程的 TCP 服务走行协议（对话窗就是一个
//! 普通客户端）：
//! - 上行：输入框发送 `{"event":"chat","text":..}` → 主线程 [`App`](crate::app)
//!   的命令排水拦截并广播给所有在线客户端（desktoppet 通道订阅后转发进总线）；
//! - 下行：通道发来的 `{"action":"chat_show","text":..}` 由主线程广播为
//!   `{"event":"chat_reply","text":..}`，本窗口订阅显示；
//! - 主进程 `{"event":"chat_toggle"}` = 呼出/收起；`{"event":"quit"}` =
//!   跟随退出。
//!
//! 显隐单一真相源是子进程内的 [`CHAT_VISIBLE`]，三路入口（主进程 toggle
//! 协议、窗口关闭钮、隐藏钮）统一「翻位 + Win32 ShowWindow + 直接回报」
//! 直接处置——隐藏窗口在 winit 0.30 下不跑 update 帧（活体验收实录：
//! request_repaint 不唤醒，任何依赖 egui 帧的消费点在隐藏态全是死路），
//! 显隐与退场都必须走事件循环之外的直接路径（[`set_chat_window_shown`] /
//! 进程级退场），egui 帧只在窗口可见后恢复承载数据面。
//!
//! 历史上限 200 条进程内存（见 [`HISTORY_CAP`]），不落盘——对话窗进程
//! 退出即失（主进程 quit 广播 → 子进程跟随退出）。

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

use egui::{Context, ViewportCommand};

// ---------------- 主进程侧：子进程控制面 ----------------

/// 子进程句柄（主进程；None = 未拉起/已退出）
static CHAT_CHILD: Mutex<Option<std::process::Child>> = Mutex::new(None);
/// 服务端口（主进程装配期记录；toggle 重拉复用）
static CHAT_PORT: std::sync::OnceLock<u16> = std::sync::OnceLock::new();
/// 子进程拉起开关：exe 形态 true；DLL 形态 false（current_exe 是宿主程序
/// 不能自拉——控制台同款边界）。false 时 toggle 是诚实 no-op。
static CHAT_SPAWN_ENABLED: AtomicBool = AtomicBool::new(false);
/// 子进程可见性镜像（主进程；气泡呈现规则读这里）。子进程每次显隐变化
/// 经 `{"action":"chat_vis"}` 上行回报，主线程命令排水写入。
static VISIBLE: AtomicBool = AtomicBool::new(false);

/// 对话框窗口当前期望可见性（子进程内；toggle 协议/关闭钮两路统一只写
/// 这个位，窗口侧每帧与它对齐）
static CHAT_VISIBLE: AtomicBool = AtomicBool::new(false);
/// 跨线程控制句柄（子进程内）：读线程 → 窗口显隐/唤醒。
/// RwLock<Option> 而非 OnceLock——run_native 收尾要摘除。
static CHAT_CTX: RwLock<Option<Context>> = RwLock::new(None);

/// 对话历史条数上限
pub(crate) const HISTORY_CAP: usize = 200;
/// 隐藏态头顶气泡的首行截断宽度（字符数，中文安全）
pub(crate) const BUBBLE_MAX_CHARS: usize = 40;

/// 读线程 → 窗口的消息（子进程内）。显隐与退场不走这里——隐藏窗口
/// update 不跑（winit 0.30 实录），这两路由读线程 dispatch 直接处置
/// （Win32 ShowWindow / process::exit），本通道只送显示态才能消费的数据。
enum Msg {
    /// bot 回复（`{"event":"chat_reply"}`）
    Reply(String),
    /// chat_status 应答（`{"ok":..,"channel_online":..}`）
    ChanStatus(bool),
    /// 连接建立（含重连）；携带新连接的写半边（旧流已死，写入必须换新）
    Connected(TcpStream),
    /// 连接断开（服务线程亡/半开超时）
    Disconnected,
}

/// 对话方角色
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Role {
    User,
    Bot,
}

/// 一条对话记录
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    pub role: Role,
    pub text: String,
}

/// 子进程可见性镜像读（诊断日志用；气泡已无条件冒——曾用于
/// 「隐藏态才冒泡」呈现规则，2026-12-21 翻转）
pub(crate) fn is_visible() -> bool {
    VISIBLE.load(Ordering::Relaxed)
}

/// 子进程可见性镜像写（主线程命令排水在收到 `{"action":"chat_vis"}` 上行时）
pub(crate) fn set_visible(v: bool) {
    let prev = VISIBLE.swap(v, Ordering::Relaxed);
    if prev != v {
        // 只在翻转时记日志：vis 心跳每 5s 重报同一值，逐条记会刷屏
        crate::log::info(&format!("[diag] VISIBLE {prev} -> {v}"));
    }
}

/// 装配期入口：记端口并按形态拉起子进程（exe 形态启动即带隐藏窗）。
/// `spawn_enabled`：exe 形态 true；DLL 形态 false（current_exe 是宿主程序
/// 不能自拉——控制台同款边界，DLL 模式对话面诚实缺席）。
pub(crate) fn init(port: u16, spawn_enabled: bool) {
    let _ = CHAT_PORT.set(port);
    CHAT_SPAWN_ENABLED.store(spawn_enabled, Ordering::Relaxed);
    if spawn_enabled {
        // 句柄必须存进 CHAT_CHILD：toggle 靠 try_wait 判活——不存的话
        // CHAT_CHILD 恒 None，每次 toggle 都走重拉分支再 spawn 一个新
        // `--shown` 子进程，旧隐藏窗永远不收 toggle（活体验收抓出：
        // 双击一次多一个窗口）
        let child = spawn_process(port, false); // 启动隐藏：双击桌宠/菜单呼出
        *CHAT_CHILD.lock().unwrap_or_else(|e| e.into_inner()) = child;
    }
}

/// 拉起对话框子进程（控制台 spawn 同款：CREATE_NO_WINDOW + 日志重定向）。
/// `shown`：true = 启动即显示（toggle 重拉路径）；false = 启动隐藏。
fn spawn_process(port: u16, shown: bool) -> Option<std::process::Child> {
    use std::os::windows::process::CommandExt;
    let exe = std::env::current_exe().ok()?;
    let addr = format!("127.0.0.1:{port}");
    let err = std::fs::File::create(std::env::temp_dir().join("chat_err.log")).ok();
    let out = std::fs::File::create(std::env::temp_dir().join("chat_out.log")).ok();
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["--chat", &addr]);
    if shown {
        cmd.arg("--shown");
    }
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    if let Some(e) = err {
        cmd.stderr(e);
    }
    if let Some(o) = out {
        cmd.stdout(o);
    }
    cmd.spawn().ok()
}

/// 呼出/收起对话框（双击桌宠/右键菜单「对话」）。子进程活着 = 广播
/// chat_toggle（子进程读线程转显隐位）；死了/没拉过 = 带 `--shown` 重拉。
/// DLL 形态（拉起开关关）是诚实 no-op。
pub(crate) fn toggle() {
    if !CHAT_SPAWN_ENABLED.load(Ordering::Relaxed) {
        return;
    }
    let Some(port) = CHAT_PORT.get() else {
        return;
    };
    let mut guard = CHAT_CHILD.lock().unwrap_or_else(|e| e.into_inner());
    let alive = match guard.as_mut() {
        Some(c) => matches!(c.try_wait(), Ok(None)),
        None => false,
    };
    if alive {
        drop(guard);
        crate::server::notify_chat_toggle();
    } else {
        match spawn_process(*port, true) {
            Some(c) => *guard = Some(c),
            None => crate::log::error("对话窗子进程拉起失败"),
        }
    }
}

/// 呼出/收起对话框窗口（Win32 直操，不依赖 egui 帧）。
///
/// **为什么绕过 egui**：隐藏窗口（with_visible(false)）在 winit 0.30 下
/// 不跑 update 帧（活体验收实证：request_repaint 不唤醒，Msg 排水/对齐
/// 块全部停摆），显隐处置必须走事件循环之外的直接路径——FindWindowW +
/// ShowWindow 与 egui 状态无耦合，窗口显示后 update 自然恢复。
/// 返回 false = 窗口未找到（子进程窗口尚未建立/已退出）。
#[cfg(windows)]
fn set_chat_window_shown(show: bool) -> bool {
    use winapi::um::winuser::{FindWindowW, ShowWindow, SW_HIDE, SW_SHOW};
    let title: Vec<u16> = "桌宠对话"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let hwnd = FindWindowW(std::ptr::null(), title.as_ptr());
        if hwnd.is_null() {
            return false;
        }
        ShowWindow(hwnd, if show { SW_SHOW } else { SW_HIDE });
    }
    true
}

#[cfg(not(windows))]
fn set_chat_window_shown(_show: bool) -> bool {
    false // 非 Windows 桌面窗不装配（本插件 Windows-only，防御臂）
}

/// 醒一下窗口（新消息/状态变化时；隐藏态下可能挂起，显示时会补排空）
fn wake_repaint() {
    let guard = CHAT_CTX.read().unwrap_or_else(|e| e.into_inner());
    if let Some(ctx) = guard.as_ref() {
        ctx.request_repaint();
    }
}

// ---------------- 子进程侧：--chat 入口（独立进程 = 独立事件循环） ----------------

/// `--chat` 进程主体：连服务 → 起读线程 → eframe 窗口（阻塞至退出）。
/// 退出路径：主进程 quit 广播（跟随退出）；服务持续不可达 15s（宿主已死，
/// 不留孤儿窗——主进程回来时 toggle 会重拉新的）。
pub fn run_chat_process(addr: &str, shown: bool) {
    let Ok(server) = addr.parse::<SocketAddr>() else {
        crate::log::error("对话窗地址解析失败");
        return;
    };
    CHAT_VISIBLE.store(shown, Ordering::Relaxed);
    // 连接重试环：主进程先 server::spawn 再拉本进程，通常一次即中；
    // 15s 窗口外 = 宿主不在了，进程自行退场
    let t0 = Instant::now();
    let stream = loop {
        match TcpStream::connect_timeout(&server, Duration::from_millis(500)) {
            Ok(s) => break s,
            Err(_) => {
                if t0.elapsed() > Duration::from_secs(15) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(300));
            }
        }
    };
    let _ = stream.set_nodelay(true);
    let writer = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    let (tx, rx) = mpsc::channel::<Msg>();
    let reader_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let _ = std::thread::Builder::new()
        .name("pet-chat-reader".into())
        .spawn(move || reader_main(server, reader_stream, tx));

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("桌宠对话")
            .with_inner_size([380.0, 520.0])
            .with_visible(shown) // 缺省隐藏：双击桌宠/菜单呼出（--shown 直显）
            .with_always_on_top(), // 与桌宠/控制台一致：干别的事也能看到回复
        event_loop_builder: Some(Box::new(|builder| {
            #[cfg(target_os = "windows")]
            {
                use winit::platform::windows::EventLoopBuilderExtWindows;
                builder.with_any_thread(true);
            }
        })),
        ..Default::default()
    };
    let result = eframe::run_native(
        "pet-chat",
        options,
        Box::new(move |cc| {
            crate::console::install_cjk_font(&cc.egui_ctx);
            // 正文 14px（egui 默认 12.5px 中文偏小）
            cc.egui_ctx.style_mut(|style| {
                style
                    .text_styles
                    .insert(egui::TextStyle::Body, egui::FontId::proportional(14.0));
                style
                    .text_styles
                    .insert(egui::TextStyle::Button, egui::FontId::proportional(14.0));
            });
            *CHAT_CTX.write().unwrap_or_else(|e| e.into_inner()) = Some(cc.egui_ctx.clone());
            // 启动隐藏补刀：eframe 0.32/winit 0.30 下 with_visible(false)
            // 不可靠（2026-12-21 活体复现：fresh spawn 窗口照样在屏，
            // 镜像却报隐藏——toggle 首击因此看似无效、气泡呈现规则被
            // 假状态误导）。创建闭包运行时 Win32 窗口已存在，按 shown
            // 显式补一次 SW_HIDE；首击未命中（句柄就绪竞态，罕见）转
            // 后台短重试，不阻塞 UI 线程。
            if !shown && !set_chat_window_shown(false) {
                let _ = std::thread::Builder::new()
                    .name("pet-chat-spawn-hide".into())
                    .spawn(|| {
                        for _ in 0..40 {
                            std::thread::sleep(Duration::from_millis(50));
                            if set_chat_window_shown(false) {
                                return;
                            }
                        }
                        crate::log::error("对话窗启动隐藏失败（FindWindowW 未命中）");
                    });
            }
            Ok(Box::new(ChatApp {
                writer,
                rx,
                history: Vec::new(),
                input: String::new(),
                awaiting: false,
                channel_online: false,
                offline: true, // 首个 Connected 帧落地前按离线显示
                last_probe: Instant::now(),
            }))
        }),
    );
    if let Err(e) = result {
        crate::log::error(&format!("对话窗口异常退出: {e}"));
    }
    // 进程收尾：摘句柄（进程退出在即，静态复位只为对称）
    *CHAT_CTX.write().unwrap_or_else(|e| e.into_inner()) = None;
}

/// 读线程：连接生命周期全权管理（断线重连），帧分发给窗口。
/// 首个连接由进程主体建好传入；此后断线在原地重连并把新连接的
/// 写半边经 [`Msg::Connected`] 交给窗口（旧流已死，写入必须换新）。
/// 重连持续 15s 失败 = 宿主已死，请求窗口退场（不留孤儿窗）。
fn reader_main(server: SocketAddr, first: TcpStream, tx: Sender<Msg>) {
    let mut current = Some(first);
    loop {
        let conn = match current.take() {
            Some(s) => s,
            None => {
                let t0 = Instant::now();
                loop {
                    match TcpStream::connect_timeout(&server, Duration::from_millis(500)) {
                        Ok(s) => break s,
                        Err(_) => {
                            if t0.elapsed() > Duration::from_secs(15) {
                                // 宿主已死：进程级退场（窗口可能隐藏——
                                // Msg 排水收不了场，孤儿窗实录）
                                std::process::exit(0);
                            }
                            std::thread::sleep(Duration::from_millis(500));
                        }
                    }
                }
            }
        };
        let _ = conn.set_nodelay(true);
        // 半开连接防线：服务端同样 600s 读超时；对端僵死不发 FIN 时
        // 读会超时断开进入重连环，不会永久挂死
        let _ = conn.set_read_timeout(Some(Duration::from_secs(600)));
        let writer = match conn.try_clone() {
            Ok(w) => w,
            Err(_) => return,
        };
        // 读线程自留写半边（可见性回报直接发，绕开隐藏态停摆的窗口帧）
        let mut report = match conn.try_clone() {
            Ok(w) => w,
            Err(_) => return,
        };
        let _ = tx.send(Msg::Connected(writer));
        wake_repaint();
        // 显隐镜像重同步三件套：连接即报一次（覆盖 --shown 直显与重连态），
        // 再由 vis 心跳线程每 5s 重报（覆盖丢失回报后的镜像卡死——气泡
        // 呈现规则读主进程镜像，一份丢失的回报不该永久杀死气泡）。心跳
        // 线程写失败自然退场；重连环起新连接时再起新心跳。
        {
            let mut sync = conn.try_clone().expect("vis 重同步句柄克隆失败");
            let _ = report_vis(&mut sync, CHAT_VISIBLE.load(Ordering::Relaxed));
            let _ = std::thread::Builder::new()
                .name("pet-chat-vistick".into())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_secs(5));
                    if report_vis(&mut sync, CHAT_VISIBLE.load(Ordering::Relaxed)).is_err() {
                        return; // 连接亡：心跳退场（重连环起新心跳）
                    }
                });
        }
        let mut reader = BufReader::new(conn);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if !dispatch_frame(line.trim(), &tx, &mut report) {
                        return; // 连接亡：转入重连环
                    }
                }
            }
        }
        let _ = tx.send(Msg::Disconnected);
        wake_repaint();
        // 回到连接环重连（500ms 节流在环内；15s 死线在环内）
    }
}

/// 分发一帧；返回 false = 应退出读线程（连接亡，非 quit——quit 由
/// 本函数直接进程级退场，见 chat_toggle/quit 臂注释）。
/// `report`：读线程自留的写半边——可见性回报必须从这条线直接发
/// （隐藏态 update 不跑，窗口侧 writer 排不出）。
fn dispatch_frame(line: &str, tx: &Sender<Msg>, report: &mut TcpStream) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return true; // 非 JSON：忽略
    };
    match v.get("event").and_then(|e| e.as_str()) {
        Some("chat_reply") => {
            let text = v
                .get("text")
                .and_then(|t| t.as_str())
                .unwrap_or("")
                .to_string();
            let _ = tx.send(Msg::Reply(text));
            wake_repaint();
            true
        }
        Some("quit") => {
            // 进程级退场：隐藏窗口 update 不跑，Msg 排水收不了场
            // （孤儿窗实录）——唯一可靠路径是直接退进程。历史在进程
            // 内存里，退出即弃，符合「不落盘」设计。
            std::process::exit(0);
        }
        // 自己发送的 chat 事件广播回声：发送时已本地入列，忽略防双显
        Some("chat") => true,
        // 主进程呼出/收起（双击桌宠/右键菜单）：直接翻位 + Win32 显隐 +
        // 直接回报（隐藏态 update 不跑，这条链路全部绕开事件循环）
        Some("chat_toggle") => {
            let next = !CHAT_VISIBLE.load(Ordering::Relaxed);
            CHAT_VISIBLE.store(next, Ordering::Relaxed);
            set_chat_window_shown(next);
            report_vis(report, next).ok();
            wake_repaint();
            if next {
                // 坏首帧自愈：SW_SHOW 后第一帧渲染时布局尺度可能未就绪
                // （avail 异常小 → 短词一字一行，first_frame 实录），且此后
                // 无重绘事件则画面停留坏帧。延迟两枪各触发一次重绘。
                if let Some(ctx) = CHAT_CTX
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .cloned()
                {
                    std::thread::spawn(move || {
                        for delay in [80u64, 200u64] {
                            std::thread::sleep(std::time::Duration::from_millis(delay));
                            ctx.request_repaint();
                        }
                    });
                }
            }
            true
        }
        Some("show") => true, // 控制台事件：对话窗不消费
        _ => {
            // 应答帧（chat_status 等）：{"ok":..,"channel_online":..}
            if let Some(online) = v.get("channel_online").and_then(|o| o.as_bool()) {
                let _ = tx.send(Msg::ChanStatus(online));
                wake_repaint();
            }
            true
        }
    }
}

// ---------------- 纯函数（供测试与主线程拦截共用） ----------------

/// 对话平面行分类——命令排水拦截的单一裁决点。
/// 这四类行不是精灵动作，不进引擎动作表（桌宠工具面词汇不受影响）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChatLine {
    /// 通道下行的 bot 回复（`{"action":"chat_show","text":..}`）
    ShowReply(String),
    /// 对话窗输入上行（`{"event":"chat","text":..}`）
    UpstreamChat(String),
    /// 通道在线态探测（`{"action":"chat_status"}`）
    StatusQuery,
    /// 对话窗子进程的可见性回报（`{"action":"chat_vis","value":..}`）——
    /// 主线程命令排水镜像进 [`VISIBLE`](fn@is_visible)（诊断日志读）
    VisReport(bool),
}

/// 分类一行；非对话平面返回 None（归引擎处理）。
pub(crate) fn classify(line: &str) -> Option<ChatLine> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
        return None;
    };
    let action = v.get("action").and_then(|a| a.as_str());
    let event = v.get("event").and_then(|e| e.as_str());
    if action == Some("chat_show") {
        let text = v.get("text").and_then(|t| t.as_str())?;
        return Some(ChatLine::ShowReply(text.to_string()));
    }
    if event == Some("chat") {
        let text = v.get("text").and_then(|t| t.as_str())?;
        return Some(ChatLine::UpstreamChat(text.to_string()));
    }
    if action == Some("chat_status") {
        return Some(ChatLine::StatusQuery);
    }
    if action == Some("chat_vis") {
        let value = v.get("value").and_then(|x| x.as_bool())?;
        return Some(ChatLine::VisReport(value));
    }
    None
}

/// chat_status 应答（通道在线态现读进程级计数）
pub(crate) fn chat_status_response() -> String {
    serde_json::json!({
        "ok": true,
        "channel_online": crate::server::channels_online() > 0,
    })
    .to_string()
}

/// 隐藏态气泡文本：首行预览（中文安全）。首行字符截断或后续行被丢弃时
/// 补省略号；行数超上限的省略号由 bubble::compose 统一补（单一真相源），
/// 此处尾部已是 … 时 compose 不重复加。
pub(crate) fn bubble_preview(text: &str, max_chars: usize) -> String {
    let first = text.lines().next().unwrap_or("");
    let more_lines = text.lines().count() > 1;
    let truncated = first.chars().count() > max_chars;
    let mut out: String = first.chars().take(max_chars).collect();
    if truncated || more_lines {
        out.push('…');
    }
    out
}

/// 历史裁旧：超上限从头丢弃
pub(crate) fn trim_history(history: &mut Vec<Entry>, cap: usize) {
    while history.len() > cap {
        history.remove(0);
    }
}

// ---------------- 窗口 ----------------

struct ChatApp {
    /// 当前连接的写半边（重连时由 Connected 消息换新）
    writer: TcpStream,
    rx: mpsc::Receiver<Msg>,
    history: Vec<Entry>,
    input: String,
    /// 已发送未回复（「…」指示）
    awaiting: bool,
    /// desktoppet 通道是否在线（chat_status 探测结果）
    channel_online: bool,
    /// 与桌宠服务的连接断开（横幅提示）
    offline: bool,
    /// 上次通道在线态探测时刻（周期探测节流）
    last_probe: Instant,
}

/// 显隐回报：主进程镜像（气泡呈现规则读）。返回写结果——vis 心跳线程
/// 靠它发现连接亡并退场。
fn report_vis(writer: &mut TcpStream, v: bool) -> std::io::Result<()> {
    let line = serde_json::json!({"action": "chat_vis", "value": v}).to_string();
    writer.write_all(format!("{line}\n").as_bytes())?;
    writer.flush()
}

impl ChatApp {
    /// 发送输入（本地立刻入列；回声广播忽略防双显）+ 刷新通道在线态
    fn send_msg(&mut self) {
        let text = self.input.trim().to_string();
        if text.is_empty() {
            return;
        }
        let line = serde_json::json!({"event": "chat", "text": text}).to_string();
        if self
            .writer
            .write_all(format!("{line}\n").as_bytes())
            .is_err()
        {
            self.offline = true;
            return;
        }
        self.history.push(Entry {
            role: Role::User,
            text,
        });
        trim_history(&mut self.history, HISTORY_CAP);
        self.input.clear();
        self.awaiting = true;
        // 发送时刷新通道在线态：未连接的诚实提示跟着每条消息现读
        let _ = self.writer.write_all(b"{\"action\":\"chat_status\"}\n");
    }
}

impl eframe::App for ChatApp {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        // ---- 启动隐藏补刀（帧内自愈）----
        // eframe 0.32/winit 0.30 下 with_visible(false) 不可靠，创建闭包
        // 里的 SW_HIDE 也会被首帧绘制再显示（2026-12-21 活体实录：补刀
        // 后窗口回屏、镜像仍报隐藏——呈现规则被假状态误导、toggle 首
        // 击看似无效）。窗口可见才会跑帧——帧内发现状态是隐藏就再补
        // SW_HIDE；隐藏后帧停，天然收敛不刷屏。toggle 显式翻位
        // （CHAT_VISIBLE=true）不受影响。
        if !CHAT_VISIBLE.load(Ordering::Relaxed) {
            set_chat_window_shown(false);
        }

        // ---- 通道在线态周期探测 ----
        // 重启场景实录：子进程先连上服务、desktoppet 通道后到，首测
        // channel_online=false 后无触发点 → 黄点「未连接」卡死。可见窗
        // 无事件不重绘（egui 事件驱动），主动排期唤醒 + 每 3s 现读一次，
        // 在线态显示滞后上限 3s（发消息/重连时的即时探测保留）。
        ctx.request_repaint_after(std::time::Duration::from_secs(3));
        if self.last_probe.elapsed() > std::time::Duration::from_secs(3) {
            self.last_probe = Instant::now();
            let _ = self.writer.write_all(b"{\"action\":\"chat_status\"}\n");
        }

        // ---- 消息排水 ----
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Reply(text) => {
                    self.history.push(Entry {
                        role: Role::Bot,
                        text,
                    });
                    trim_history(&mut self.history, HISTORY_CAP);
                    self.awaiting = false;
                }
                Msg::ChanStatus(online) => self.channel_online = online,
                Msg::Connected(w) => {
                    self.writer = w;
                    self.offline = false;
                    // 重连后补一次通道在线态探测
                    let _ = self.writer.write_all(b"{\"action\":\"chat_status\"}\n");
                }
                Msg::Disconnected => self.offline = true,
            }
        }

        // ---- 可见性：三路径（toggle 广播 / 关闭钮 / 隐藏钮）全部直接
        //      处置（翻位 + Win32 ShowWindow + 直接回报），见各臂注释。
        //      这里不再有对齐块——隐藏窗口 update 不跑，egui Visible
        //      命令路径在隐藏态是死路（活体验收实录），已整体移除。

        // ---- 关闭处理：用户点 X = 隐藏（历史保留）；quit 程序性关闭
        //      已改读线程进程级退场，不再经过这里 ----
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            // 用户点 X：直接处置（Win32 隐藏 + 直接回报；窗口此刻可见、
            // update 在跑，但走同一条直接路径保持单一路径纪律）
            CHAT_VISIBLE.store(false, Ordering::Relaxed);
            set_chat_window_shown(false);
            report_vis(&mut self.writer, false).ok();
            ctx.request_repaint();
        }

        // ---- 顶部状态条 ----
        egui::TopBottomPanel::top("chat_status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                let (color, label) = if self.offline {
                    (egui::Color32::GRAY, "连接断开，重连中…")
                } else if self.channel_online {
                    (egui::Color32::from_rgb(76, 175, 80), "已连接网关")
                } else {
                    (egui::Color32::from_rgb(255, 152, 0), "网关通道未连接")
                };
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter().circle_filled(rect.center(), 5.0, color);
                ui.label(label);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("隐藏").clicked() {
                        // 直接处置（同关闭钮路径）：翻位 + Win32 隐藏 + 回报
                        CHAT_VISIBLE.store(false, Ordering::Relaxed);
                        set_chat_window_shown(false);
                        report_vis(&mut self.writer, false).ok();
                        ctx.request_repaint();
                    }
                });
            });
        });

        // ---- 输入区（bottom panel：先于 CentralPanel 预留空间）----
        egui::TopBottomPanel::bottom("chat_input_bar").show(ctx, |ui| {
            ui.add_space(2.0);
            if !self.channel_online && !self.offline {
                ui.label(
                    egui::RichText::new("⚠ 网关通道未连接：消息暂时无人接收")
                        .small()
                        .color(egui::Color32::from_rgb(255, 152, 0)),
                );
            }
            ui.horizontal(|ui| {
                let resp = ui.add(
                    egui::TextEdit::singleline(&mut self.input)
                        .hint_text("输入消息，Enter 发送…")
                        .desired_width(ui.available_width() - 64.0),
                );
                let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let clicked = ui.button("发送").clicked();
                if enter || clicked {
                    self.send_msg();
                    resp.request_focus();
                }
            });
            ui.add_space(2.0);
        });

        // ---- 对话历史 ----
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .stick_to_bottom(true)
                .auto_shrink(false)
                .show(ui, |ui| {
                    ui.add_space(4.0);
                    // 手画气泡：行矩形由顶层布局每帧 allocate 重算，不建 RTL
                    // 子 ui。此前的 with_layout(right_to_left)+set_max_width 组
                    // 合在窗口显隐循环后会把 user 气泡推出裁剪区（活体验收实
                    // 录：窄窗不可见、最大化全部复现；数据面完好纯布局裁剪）。
                    // 此写法不依赖 ScrollArea 的横向记忆状态，任何窗口状态都
                    // 稳定。
                    let font = egui::TextStyle::Body.resolve(ui.style());
                    // 首帧可用宽可能异常小（呼出后立即渲染的坏首帧实录：短词
                    // 按 wrap 兜底一字一行并停留，无后续重绘不自愈）——宽度下
                    // 限保底，延迟双 wake（chat_toggle 臂）负责第二帧自愈
                    let avail = ui.available_width().max(200.0);
                    let margin = 10.0_f32; // 气泡离窗口左右缘的边距
                    let pad_x = 8.0_f32;
                    let pad_y = 6.0_f32;
                    let gap = 8.0_f32;
                    for entry in &self.history {
                        let (fill, text_color, right_align) = match entry.role {
                            Role::User => (
                                egui::Color32::from_rgb(46, 94, 170),
                                egui::Color32::WHITE,
                                true,
                            ),
                            Role::Bot => (
                                egui::Color32::from_rgb(58, 58, 62),
                                egui::Color32::WHITE,
                                false,
                            ),
                        };
                        let galley = ui.painter().layout(
                            entry.text.clone(),
                            font.clone(),
                            text_color,
                            (avail - margin * 2.0) * 0.8 - pad_x * 2.0, // 文本 wrap 上限
                        );
                        let bubble_w = galley.size().x + pad_x * 2.0;
                        let bubble_h = galley.size().y + pad_y * 2.0;
                        let (row_rect, _) = ui
                            .allocate_exact_size(egui::vec2(avail, bubble_h), egui::Sense::hover());
                        let bubble_rect = if right_align {
                            egui::Rect::from_min_size(
                                egui::pos2(row_rect.right() - margin - bubble_w, row_rect.top()),
                                egui::vec2(bubble_w, bubble_h),
                            )
                        } else {
                            egui::Rect::from_min_size(
                                egui::pos2(row_rect.left() + margin, row_rect.top()),
                                egui::vec2(bubble_w, bubble_h),
                            )
                        };
                        ui.painter().rect_filled(bubble_rect, 6.0, fill);
                        // 文本改放可选中 Label（选中/复制是 egui widget 层的
                        // 能力；此前 painter 直绘 galley 无 Response，用户实报
                        // 「字选不中」）。手画布局保留（RTL 裁剪 bug 教训）：
                        // 底色 rect 与行占位照旧，只把文本换进绝对定位子 ui
                        // （max_rect 内缩 = 原文本 rect，wrap 宽与量宽一致）。
                        // selectable 显式给——ScrollArea 内 Label 不吃全局
                        // selectable_labels 默认，必须逐个声明。
                        ui.scope_builder(
                            egui::UiBuilder::new()
                                .max_rect(bubble_rect.shrink2(egui::vec2(pad_x, pad_y))),
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(&entry.text).color(text_color),
                                    )
                                    .selectable(true)
                                    .wrap(),
                                );
                            },
                        );
                        ui.add_space(gap);
                    }
                    if self.awaiting {
                        ui.label(egui::RichText::new("…").weak());
                    }
                    ui.add_space(4.0);
                });
        });
    }
}

// ---------------- 测试 ----------------

#[cfg(test)]
mod tests;
