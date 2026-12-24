//! 窗口生命周期、交互（拖拽/双击/滚轮/右键菜单/悬停穿透）、引擎接线与每帧驱动。
//! 桌宠可在整个桌面自由移动：窗口位置 = 桌宠落地点 − 窗口半宽/窗高。

use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use muda::{CheckMenuItem, ContextMenu, Menu, MenuEvent, MenuItem, PredefinedMenuItem, Submenu};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde_json::json;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow};
use winit::platform::windows::WindowAttributesExtWindows;
use winit::window::{Window, WindowLevel};

use crate::anim::{Anim, PetState, FALL_G, PET_H, U};
use crate::bubble::BubbleRenderer;
use crate::engine::{ConfigSetVerdict, Effect, Engine};
use crate::gfx::Gfx;
use crate::model::{self, DanceStyle};
use crate::server::{notify_quit, notify_show, LineReq, Shared};
use crate::skins;

const WIN_W: f64 = 260.0;
const WIN_H: f64 = 380.0;

/// 头顶气泡预览行数
const BUBBLE_LINES: usize = 3;
/// 气泡底边与头端的间隙（逻辑 px）
const BUBBLE_GAP: f32 = 3.0;
/// 气泡上带（逻辑 px，与 pet 缩放无关）：窗口高 = 上带 + 宠物区（WIN_H×scale）。
/// 旧窗口没有上带，头顶可用空间随缩放缩水（scale 0.7 时仅 ~54px），气泡四
/// 边形钳窗顶被纵向压扁——排版几何单一真相源 = bubble::band_room。
fn bubble_room() -> f64 {
    (crate::bubble::band_room(BUBBLE_LINES) + BUBBLE_GAP) as f64
}

/// 显示器缓存：rect=全局逻辑矩形 (x,y,w,h)（物理/各自缩放，与 anim.pos 同参照），
/// phys=物理矩形（归属判定的唯一依据——物理桌面无缝拼接无歧义）
#[derive(Clone, Copy)]
struct MonCache {
    rect: (f32, f32, f32, f32),
    phys: (i32, i32, u32, u32),
    scale: f64,
}

pub struct App {
    shared: Arc<Mutex<Shared>>,
    lines_rx: Receiver<LineReq>,
    engine: Engine,

    /// 当前生效的皮肤索引（用于右键菜单勾选与状态显示）
    active: usize,
    /// 已应用的桌宠缩放（检测变化后重设窗口大小）
    scale: f32,
    status_ticker: f32,
    /// DLL 暂停：窗口已移出屏幕
    stop_hidden: bool,

    window: Option<Arc<Window>>,
    gfx: Option<Gfx>,
    bubble_renderer: Option<BubbleRenderer>,
    last_bubble_key: Option<(String, f64)>,
    bubble_size: (f32, f32),

    anim: Anim,
    win_pos: PhysicalPosition<i32>,
    dpi: f64,
    screen: (i32, i32, u32, u32), // 显示器 x, y, w, h（物理像素）
    dragging: bool,
    grab: (f64, f64),
    cursor_phys: (f64, f64),
    last_click: Option<Instant>,
    /// 悬停穿透：光标不在桌宠上时窗口对点击透明
    transparent: bool,
    /// 当前帧人物像素包围盒（逻辑像素，窗口内坐标）：model::vertex_bounds
    /// 逐帧产出，命中判定的精确依据（点空白不再误响应）。
    hit_box: Option<(f32, f32, f32, f32)>,
    /// 穿透判定遥测：本帧 (光标在人物盒内, 窗口当前是否穿透态)
    click_dbg: (bool, bool),
    /// 全局热键实际生效键（None=注册全败，禁止进入全局穿透）
    hotkey_now: Option<String>,
    /// 上次注册所用的配置串（帧轮询检测 console_hotkey 变更后重注册）
    hotkey_want: String,
    /// 已应用的窗口层级（帧轮询 always_on_top 变化后切换，避免每帧系统调用）
    topmost_applied: Option<bool>,
    /// 已下发给 anim 的步行范围（帧轮询 roam_area 变化后同步；None=尚未应用过）
    roam_applied: Option<Option<[f32; 4]>>,
    /// 上次落盘的配置快照（帧轮询对比，变化才写盘）
    persist_snapshot: Option<serde_json::Value>,
    /// 跳舞音频当前播放的风格（None=静音）；frame 每帧与 anim.dance 对比启停
    audio_now: Option<DanceStyle>,
    menu: Option<Menu>,
    skin_items: Vec<CheckMenuItem>,
    skin_ids: Vec<String>,
    last_frame: Option<Instant>,
    /// 显示器缓存（enum_mons 产出）：归属判定/跨屏钳制/遥测的单一事实来源
    mons: Vec<MonCache>,
    /// 上次显示器轮询时刻（poll_monitor 按状态节流：Walk 150ms/其余 500ms）
    last_poll: Option<Instant>,
    /// 窗口中心连续未命中任何显示器的次数（≥2 才判真拔屏——条带穿越/投影
    /// 抖动会产生单次误报）
    miss_streak: u32,
    /// 对话框窗口（桌宠事件循环上的第二个窗口；首次呼出才创建，见
    /// `chat_service`）
    chat_win: Option<crate::chatwin::ChatWin>,
}

// ==== 全局热键（呼出控制台）：系统级 RegisterHotKey + 子类化窗口过程 ====
// WM_HOTKEY 消息 winit 的窗口过程不识别（交 DefWindowProc 被吞），子类化截获
// 后其余消息原样转发给原过程——winit 无感知，主线程完成，零新线程。热键是
// 全局穿透（click_through）的唯一出口通道：注册失败将禁止进入穿透（防死局）。

const HOTKEY_ID: i32 = 0x1D1;
/// 期望键注册失败时的内置降级候选（依次尝试，全败则热键不可用）
const HOTKEY_FALLBACKS: [&str; 4] = ["Ctrl+Alt+P", "Ctrl+Alt+O", "Ctrl+Alt+0", "Ctrl+Shift+Alt+P"];

static ORIG_WNDPROC: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// "Ctrl+Alt+P" → (MOD_CONTROL|MOD_ALT, 'P')。支持 Ctrl/Shift/Alt/Win + A-Z 0-9 F1-F12。
/// 裸键（无修饰键）拒绝（BUG-20261224-018：注册成全局热键会在桌宠运行期
/// 间把该按键系统级吞掉，用户打字丢键且难排查）。
pub(crate) fn parse_hotkey(s: &str) -> Option<(u32, u32)> {
    use winapi::um::winuser::{MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_F1};
    let mut mods = 0u32;
    let mut key = None;
    for part in s.split('+') {
        match part.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL as u32,
            "shift" => mods |= MOD_SHIFT as u32,
            "alt" => mods |= MOD_ALT as u32,
            "win" => mods |= MOD_WIN as u32,
            k => {
                let u = k.to_ascii_uppercase();
                key = Some(if u.len() == 1 && u.as_bytes()[0].is_ascii_alphanumeric() {
                    u.as_bytes()[0] as u32
                } else if u.len() >= 2
                    && u.starts_with('F')
                    && u[1..]
                        .parse::<u32>()
                        .map(|n| (1..=12).contains(&n))
                        .unwrap_or(false)
                {
                    VK_F1 as u32 + u[1..].parse::<u32>().unwrap() - 1
                } else {
                    return None;
                });
            }
        }
    }
    if mods == 0 {
        return None; // BUG-20261224-018
    }
    key.map(|vk| (mods, vk))
}

/// (MOD_CONTROL|MOD_ALT, 'P') → "Ctrl+Alt+P"（注册结果的可读名）
fn hotkey_name(mods: u32, vk: u32) -> String {
    use winapi::um::winuser::{MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN, VK_F1};
    let mut s = String::new();
    if mods & MOD_CONTROL as u32 != 0 {
        s.push_str("Ctrl+");
    }
    if mods & MOD_SHIFT as u32 != 0 {
        s.push_str("Shift+");
    }
    if mods & MOD_ALT as u32 != 0 {
        s.push_str("Alt+");
    }
    if mods & MOD_WIN as u32 != 0 {
        s.push_str("Win+");
    }
    if (VK_F1 as u32..=VK_F1 as u32 + 11).contains(&vk) {
        s.push_str(&format!("F{}", vk - VK_F1 as u32 + 1));
    } else {
        s.push(vk as u8 as char);
    }
    s
}

// ==== 系统托盘（仅 exe 形态）：Shell_NotifyIconW，点击呼出控制台 ====
// DLL 模式（三方宿主加载）不加托盘——宿主进程不该被塞图标。图标复用
// build.rs 嵌入的资源图标（ID=1）；托盘生命周期随桌宠窗口（WM_DESTROY 删）。

const TRAY_ID: u32 = 1;
/// 托盘回调消息（WM_APP 区段，不与系统/子类化链冲突）
const WM_TRAYICON: u32 = winapi::um::winuser::WM_APP + 7;
static TRAY_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn add_tray(hwnd: winapi::shared::windef::HWND) {
    use winapi::um::libloaderapi::GetModuleHandleW;
    use winapi::um::shellapi::{
        Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NOTIFYICONDATAW,
    };
    use winapi::um::winuser::{
        GetSystemMetrics, LoadImageW, IMAGE_ICON, LR_SHARED, SM_CXSMICON, SM_CYSMICON,
    };
    unsafe {
        let hmod = GetModuleHandleW(std::ptr::null());
        let sm = GetSystemMetrics(SM_CXSMICON);
        let hicon = LoadImageW(
            hmod,
            TRAY_ID as *const u16,
            IMAGE_ICON,
            sm,
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        );
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ID;
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        nid.uCallbackMessage = WM_TRAYICON;
        nid.hIcon = if !hicon.is_null() {
            hicon as winapi::shared::windef::HICON
        } else {
            // 资源图标缺失时退回系统默认（不该发生，托盘总得有脸）
            winapi::um::winuser::LoadIconW(
                std::ptr::null_mut(),
                winapi::um::winuser::IDI_APPLICATION,
            )
        };
        let tip = "方块桌宠（点击呼出控制台）";
        for (i, u) in tip.encode_utf16().take(127).chain([0]).enumerate() {
            nid.szTip[i] = u;
        }
        if Shell_NotifyIconW(NIM_ADD, &mut nid) != 0 {
            TRAY_ON.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// 删除托盘图标（WM_DESTROY 统一走这里；未添加过则空操作）
fn remove_tray(hwnd: winapi::shared::windef::HWND) {
    use winapi::um::shellapi::{Shell_NotifyIconW, NIM_DELETE, NOTIFYICONDATAW};
    if !TRAY_ON.swap(false, std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    unsafe {
        let mut nid: NOTIFYICONDATAW = std::mem::zeroed();
        nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = TRAY_ID;
        Shell_NotifyIconW(NIM_DELETE, &mut nid);
    }
}

/// 息屏/睡眠/锁屏暂停：true 时 about_to_wait 不再 request_redraw（完全停帧
/// 省电）。恢复靠系统消息本身泵活事件循环，自然恢复。
static SUSPENDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// 注册锁屏/解锁会话通知。winapi 0.3.9 未收录该函数，动态加载 wtsapi32：
/// 注册失败只损失"锁屏停帧"，不影响运行。
unsafe fn register_session_notify(hwnd: winapi::shared::windef::HWND) {
    use winapi::um::libloaderapi::{GetProcAddress, LoadLibraryW};
    let name: Vec<u16> = "wtsapi32.dll".encode_utf16().chain([0]).collect();
    let lib = LoadLibraryW(name.as_ptr());
    if lib.is_null() {
        return;
    }
    let sym = b"WTSRegisterSessionNotification ".to_vec();
    let f = GetProcAddress(lib, sym.as_ptr() as *const i8);
    if !f.is_null() {
        type FnT = unsafe extern "system" fn(winapi::shared::windef::HWND, u32) -> i32;
        let f: FnT = std::mem::transmute(f);
        f(hwnd, 0); // NOTIFY_FOR_THIS_SESSION = 0
    }
}

/// 子类化窗口过程：只截 WM_HOTKEY，其余全部转发原过程
unsafe extern "system" fn hotkey_wndproc(
    hwnd: winapi::shared::windef::HWND,
    msg: u32,
    w: usize,
    l: isize,
) -> isize {
    use winapi::um::winuser::{CallWindowProcW, WM_HOTKEY};
    if msg == WM_HOTKEY && w as i32 == HOTKEY_ID {
        crate::server::notify_show(); // 呼出控制台（全局穿透的唯一出口）
        return 0;
    }
    if msg == WM_TRAYICON {
        // 托盘单击（左/右键抬起）：呼出控制台——控制台是全功能 UI，托盘
        // 不复制菜单（皮肤/缩放/开关在里面都有）
        let ev = (l & 0xFFFF) as u32;
        if ev == winapi::um::winuser::WM_LBUTTONUP || ev == winapi::um::winuser::WM_RBUTTONUP {
            crate::server::notify_show();
            return 0;
        }
    }
    if msg == winapi::um::winuser::WM_POWERBROADCAST {
        use winapi::um::winuser::{PBT_APMRESUMEAUTOMATIC, PBT_APMSUSPEND};
        // 睡眠挂起→停帧；恢复消息（AUTOMATIC，多数系统只发它）→恢复
        if w as winapi::shared::minwindef::WPARAM == PBT_APMSUSPEND {
            SUSPENDED.store(true, std::sync::atomic::Ordering::Relaxed);
        } else if w as winapi::shared::minwindef::WPARAM == PBT_APMRESUMEAUTOMATIC {
            SUSPENDED.store(false, std::sync::atomic::Ordering::Relaxed);
        }
    }
    if msg == winapi::um::winuser::WM_WTSSESSION_CHANGE {
        // 0x07=WTS_SESSION_LOCK 锁屏、0x08=WTS_SESSION_UNLOCK 解锁
        //（常量 winapi 未收录，字面量+注释）
        match w {
            0x07 => SUSPENDED.store(true, std::sync::atomic::Ordering::Relaxed),
            0x08 => SUSPENDED.store(false, std::sync::atomic::Ordering::Relaxed),
            _ => {}
        }
    }
    if msg == winapi::um::winuser::WM_DESTROY {
        // 所有退出路径（X/quit 命令/崩溃外的正常退场）都经窗口销毁
        remove_tray(hwnd);
        // 继续转发，销毁流程照常
    }
    let orig = ORIG_WNDPROC.load(std::sync::atomic::Ordering::Relaxed);
    CallWindowProcW(
        std::mem::transmute::<isize, winapi::um::winuser::WNDPROC>(orig),
        hwnd,
        msg,
        w,
        l,
    )
}

/// 注册全局热键：先试 want，失败沿内置降级链。返回实际生效的键描述（None=全败）。
unsafe fn register_hotkey(hwnd: winapi::shared::windef::HWND, want: &str) -> Option<String> {
    use winapi::um::winuser::{RegisterHotKey, UnregisterHotKey};
    UnregisterHotKey(hwnd, HOTKEY_ID); // 幂等清理（重注册路径）
    let mut chain = vec![want.to_string()];
    chain.extend(HOTKEY_FALLBACKS.iter().map(|s| s.to_string()));
    let mut seen = std::collections::HashSet::new();
    for name in chain {
        if !seen.insert(name.clone()) {
            continue;
        }
        if let Some((mods, vk)) = parse_hotkey(&name) {
            if RegisterHotKey(hwnd, HOTKEY_ID, mods, vk) != 0 {
                return Some(hotkey_name(mods, vk));
            }
        }
    }
    None
}

/// 开机自启：HKCU\Software\Microsoft\Windows\CurrentVersion\Run 写/删
/// "DesktopPet" 值（REG_SZ，带引号 exe 路径防空格断裂）。false 幂等（键不存在
/// 也算成功）。只动 HKCU——无需管理员，卸载即删。
fn set_auto_run(on: bool) -> bool {
    use winapi::um::winnt::REG_SZ;
    use winapi::um::winreg::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER};
    const SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
    const VALUE: &str = "DesktopPet";
    unsafe {
        if !on {
            let sub: Vec<u16> = SUBKEY.encode_utf16().chain([0]).collect();
            let val: Vec<u16> = VALUE.encode_utf16().chain([0]).collect();
            // 删不存在的键返回错误——视为成功（幂等）
            RegDeleteKeyValueW(HKEY_CURRENT_USER, sub.as_ptr(), val.as_ptr());
            return true;
        }
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let path = format!("\"{}\"", exe.display());
        let sub: Vec<u16> = SUBKEY.encode_utf16().chain([0]).collect();
        let val: Vec<u16> = VALUE.encode_utf16().chain([0]).collect();
        let data: Vec<u16> = path.encode_utf16().chain([0]).collect();
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            sub.as_ptr(),
            val.as_ptr(),
            REG_SZ,
            data.as_ptr() as *const _,
            (data.len() * 2) as u32,
        ) == 0
    }
}

/// 窗口图标：32x32 方块小人（圆角大头+大眼+青衫，与 tools/app.ico 同形象）。
/// 逐像素程序化画（零贴图纪律：仓库里的 ico 只给 exe 资源用）。
pub(crate) fn pet_window_icon() -> winit::window::Icon {
    const S: usize = 32;
    let mut px = vec![0u8; S * S * 4];
    let mut put = |x: usize, y: usize, c: [u8; 4]| {
        if x < S && y < S {
            let i = (y * S + x) * 4;
            px[i..i + 4].copy_from_slice(&c);
        }
    };
    // 圆角矩形填充（方块小人的基本形状）
    let rrect = |x0: i32,
                 y0: i32,
                 x1: i32,
                 y1: i32,
                 r: i32,
                 c: [u8; 4],
                 put: &mut dyn FnMut(usize, usize, [u8; 4])| {
        for y in y0..y1 {
            for x in x0..x1 {
                let (dx, dy) = (
                    (x - (x0 + r))
                        .max((x0 + x1) / 2 - x)
                        .max(-(x0 + x1) / 2 + x + r),
                    (y - (y0 + r))
                        .max((y0 + y1) / 2 - y)
                        .max(-(y0 + y1) / 2 + y + r),
                );
                let inside = (x >= x0 + r && x < x1 - r)
                    || (y >= y0 + r && y < y1 - r)
                    || dx * dx + dy * dy <= r * r;
                if inside {
                    put(x.max(0) as usize, y.max(0) as usize, c);
                }
            }
        }
    };
    let skin = [159u8, 178, 168, 255];
    let skin_d = [125u8, 146, 138, 255];
    let shirt = [15u8, 158, 158, 255];
    let eye = [30u8, 34, 40, 255];
    let eye_hi = [240u8, 248, 245, 255];
    rrect(6, 20, 26, 30, 4, shirt, &mut put); // 身体
    rrect(5, 3, 27, 22, 5, skin, &mut put); // 头
    rrect(5, 3, 27, 8, 5, skin_d, &mut put); // 发际
    rrect(9, 11, 15, 16, 2, eye, &mut put); // 左眼
    rrect(17, 11, 23, 16, 2, eye, &mut put); // 右眼
    put(11, 12, eye_hi); // 高光
    put(19, 12, eye_hi);
    winit::window::Icon::from_rgba(px, S as u32, S as u32).expect("窗口图标")
}

/// 影子贴图：白色 + 径向 alpha 渐变（预乘），绘制时乘黑色
fn radial_shadow_pixels(w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let nx = (x as f32 + 0.5) / w as f32 * 2.0 - 1.0;
            let ny = (y as f32 + 0.5) / h as f32 * 2.0 - 1.0;
            let d2 = nx * nx + ny * ny;
            let a = if d2 < 1.0 { (1.0 - d2).powf(1.4) } else { 0.0 };
            let i = ((y * w + x) * 4) as usize;
            let ai = (a * 255.0) as u8;
            px[i] = ai;
            px[i + 1] = ai;
            px[i + 2] = ai;
            px[i + 3] = ai; // 预乘
        }
    }
    px
}
impl App {
    pub fn new(shared: Arc<Mutex<Shared>>, lines_rx: Receiver<LineReq>) -> Self {
        let mut engine = Engine::new();
        // define 动作持久化：启动导入上次会话教的动作
        if let Some(v) = crate::persist::load_actions() {
            engine.import_defines(&v);
        }
        // 配置钩子：引擎的 config_get/config_set 直接落到共享设置
        let sh = shared.clone();
        engine.hooks.config_get = Box::new(move |key| {
            let s = sh.lock().unwrap_or_else(|e| e.into_inner());
            match key {
                "scale" => json!(s.scale),
                "anim_speed" => json!(s.anim_speed),
                "auto_roam" => json!(s.auto_roam),
                "autonomy" => json!(s.autonomy),
                "gravity" => json!(s.gravity),
                "follow" => json!(s.follow),
                "sound" => json!(s.sound),
                "click_through" => json!(s.click_through),
                "always_on_top" => json!(s.always_on_top),
                "console_hotkey" => json!(s.console_hotkey),
                "hotkey_ok" => json!(s.hotkey_ok),
                "scheme" => json!(s.scheme),
                "long_hair" => json!(s.appearance.long_hair),
                "roam_area" => json!(s.roam_area.map(|r| [r[0], r[1], r[2], r[3]])),
                "dress" => json!(s.appearance.dress),
                "colors" => json!(s.colors),
                "status" => json!(s.status),
                "auto_run" => json!(s.auto_run),
                // 桌宠程序版本（Agent 能力协商用；与 Cargo.toml 同步）
                "version" => json!(env!("CARGO_PKG_VERSION")),
                _ => json!(null),
            }
        });
        let sh = shared.clone();
        engine.hooks.config_set = Box::new(move |key, value| {
            let mut s = sh.lock().unwrap_or_else(|e| e.into_inner());
            apply_config_key(&mut s, key, value)
        });
        let sh = shared.clone();
        engine.hooks.quit = Box::new(move || {
            sh.lock().unwrap_or_else(|e| e.into_inner()).quit = true;
            notify_quit(); // 控制台进程立即跟随退出，不留幽灵进程
        });
        let sh = shared.clone();
        engine.hooks.set_autonomy = Box::new(move |v| {
            set_autonomy_impl(&mut sh.lock().unwrap_or_else(|e| e.into_inner()), v);
        });
        engine.hooks.show_console = Box::new(move || {
            crate::server::notify_show();
        });
        engine.hooks.action_event = Box::new(|phase, name| {
            crate::server::notify_action(name, phase);
        });

        // 初值读 Shared.scheme：启动加载过 config 时首帧不触发 scheme 变化
        // （否则 apply_scheme 会把加载的自定义配色重置回皮肤默认）
        let active0 = shared.lock().unwrap_or_else(|e| e.into_inner()).scheme;
        Self {
            shared,
            lines_rx,
            engine,
            active: active0,
            persist_snapshot: None,
            scale: 1.0,
            status_ticker: 0.0,
            stop_hidden: false,
            audio_now: None,
            window: None,
            gfx: None,
            bubble_renderer: BubbleRenderer::new(),
            last_bubble_key: None,
            bubble_size: (0.0, 0.0),
            anim: Anim::new(),
            win_pos: PhysicalPosition::new(0, 0),
            dpi: 1.0,
            screen: (0, 0, 0, 0),
            dragging: false,
            grab: (0.0, 0.0),
            cursor_phys: (0.0, 0.0),
            last_click: None,
            transparent: false,
            hit_box: None,
            click_dbg: (false, false),
            hotkey_now: None,
            hotkey_want: String::new(),
            topmost_applied: None,
            roam_applied: None,
            menu: None,
            skin_items: Vec::new(),
            skin_ids: Vec::new(),
            last_frame: None,
            mons: Vec::new(),
            last_poll: None,
            miss_streak: 0,
            chat_win: None,
        }
    }

    fn logical_size(&self, window: &Window) -> (f32, f32) {
        let s = window.inner_size();
        (
            (s.width as f64 / self.dpi) as f32,
            (s.height as f64 / self.dpi) as f32,
        )
    }

    fn hwnd_isize(window: &Window) -> Option<isize> {
        match window.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => Some(h.hwnd.get()),
            _ => None,
        }
    }

    fn state_json(&self) -> serde_json::Value {
        let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        let (sleep_fx, sleep_ph) = self.anim.sleep_info();
        json!({
            "status": s.status,
            "scheme": s.scheme,
            "scale": s.scale,
            "anim_speed": s.anim_speed,
            "auto_roam": s.auto_roam,
            "autonomy": s.autonomy,
            "gravity": s.gravity,
            "follow": s.follow,
            "sound": s.sound,
            "long_hair": s.appearance.long_hair,
            "dress": s.appearance.dress,
            "colors": s.colors,
            "pos": [self.anim.pos.0, self.anim.pos.1],
            "pet_state": format!("{:?}", self.anim.state),
            // 程序版本（Agent 能力协商；config_get "version" 同源）
            "version": env!("CARGO_PKG_VERSION"),
            // 进程号与形态（监督者接管时读取：独立/托管）
            "pid": std::process::id(),
            "managed": crate::managed::is_managed(),
            "auto_run": s.auto_run,
            "lean": self.anim.lean_val(),
            "bubble": self.anim.bubble().map(|b| b.text.clone()),
            "queue": self.engine.queue_len(),
            "current": self.engine.current_action(),
            // set_joint 关节覆盖遥测：[[关节名, 角度deg, 权重], ...]（空 = 无覆盖）
            "joint_ovr": self
                .anim
                .joint_ovr_info()
                .iter()
                .map(|(n, d, w)| json!([n, (*d * 10.0).round() / 10.0, (*w * 100.0).round() / 100.0]))
                .collect::<Vec<_>>(),
            // 跳舞遥测：t/dur 秒、style、beat 浮点拍数（conformance/Agent 观测用）
            "dance": self.anim.dance_info().map(|(t, dur, st)| {
                json!({"t": t, "dur": dur, "style": st.name(),
                       "beat": if t < dur { t / st.beat_len() } else { (dur / st.beat_len()).floor() }})
            }),
            // 睡眠特效遥测：fx 0=站睡 / 1=棺材故事线，phase=故事钟秒数（倒放中>0 且 state≠Sleep）
            "sleep_fx": {"fx": sleep_fx as i32, "phase": (sleep_ph * 100.0).round() / 100.0},
            // 命中盒遥测：当前帧人物像素包围盒（窗口内逻辑像素）+ 换算事实
            //（穿透判定/回归观测用；None = 本帧无可见件）
            "hit_box": self.hit_box.map(|(x0, y0, x1, y1)| [
                (x0 * 10.0).round() / 10.0, (y0 * 10.0).round() / 10.0,
                (x1 * 10.0).round() / 10.0, (y1 * 10.0).round() / 10.0]),
            "dpi": self.dpi,
            // 多显示器遥测：全部屏幕全局逻辑矩形 [x,y,w,h] + 当前归属下标
            //（Agent 跨屏坐标换算/verify 脚本断言用）
            "monitors": self
                .anim
                .monitors()
                .iter()
                .map(|m| [m.0, m.1, m.2, m.3])
                .collect::<Vec<_>>(),
            "mon": self.anim.mon_index_of(self.anim.pos.0, self.anim.pos.1),
            "win_pos": [self.win_pos.x, self.win_pos.y],
            "click_dbg": {"inside": self.click_dbg.0, "transparent": self.click_dbg.1},
            "click_through": s.click_through,
            "always_on_top": s.always_on_top,
            "hotkey": {"want": s.console_hotkey, "now": self.hotkey_now, "ok": s.hotkey_ok},
        })
    }

    /// 交互音效（D5）：sound 开关放行 + 跳舞鼓点不在播时才响
    /// （PlaySoundW 单通道，响了会打断伴奏）。kind: jump / land / pickup
    fn play_sfx(&self, kind: &'static str) {
        let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        if !s.sound || s.stopped || self.anim.dance_info().is_some() {
            return;
        }
        drop(s);
        crate::audio::sfx(kind);
    }

    /// 应用引擎效果到动画/共享状态
    fn apply_effect(&mut self, e: Effect) {
        match e {
            Effect::Say { text, dur_ms } => self.anim.say(text, dur_ms),
            Effect::Jump { height, dur_ms } => {
                self.anim.start_jump(height, dur_ms);
                self.play_sfx("jump");
            }
            Effect::Pose {
                name,
                dur_ms,
                style,
            } => {
                if name == "work" {
                    self.anim.work_for(dur_ms); // 办公坐姿走专用状态机（含桌椅道具）
                                                // 办公开场台词查皮肤表（僵尸"巡逻中"，其他不说）
                    if let Some(say) = skins::all()
                        [self.shared.lock().unwrap_or_else(|e| e.into_inner()).scheme]
                        .office_say
                    {
                        self.anim
                            .say(say.to_string(), (dur_ms * 0.8).clamp(2000.0, 8000.0));
                    }
                } else if name == "dance" {
                    // 真跳舞：会话状态机 + 合成鼓点（音频在 frame 每帧同步）。
                    // 缺省风格查皮肤表（僵尸=绕篝火蹦跳，其他=disco）
                    let st = style
                        .as_deref()
                        .and_then(DanceStyle::from_name)
                        .or_else(|| {
                            skins::all()
                                [self.shared.lock().unwrap_or_else(|e| e.into_inner()).scheme]
                                .dance_default
                                .and_then(DanceStyle::from_name)
                        })
                        .unwrap_or(DanceStyle::Disco);
                    self.anim.dance_for(dur_ms, st);
                } else {
                    self.anim.play_pose(&name, dur_ms);
                }
            }
            Effect::Look { x, y, dur_ms } => self.anim.look(x, y, dur_ms),
            Effect::SetJoint { id, rad, dur_ms } => self.anim.set_joint(id, rad, dur_ms),
            Effect::SetColor { part, hex } => {
                let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                let slot = match part.as_str() {
                    "skin" => 0,
                    "hair" => 1,
                    "shirt" => 2,
                    "pants" => 3,
                    "shoes" => 4,
                    "eye" => 5,
                    _ => return,
                };
                // set_color 动作入队前已过 #RRGGBB 校验（BUG-20261224-006），
                // 这里防御性收尾——校验层失守时拒绝应用而非落灰假成功
                let _ = set_part_color(&mut s, slot, &json!(hex));
            }
            Effect::MoveStep { dx, dy } => self.anim.apply_move_step(dx, dy),
            Effect::Sleep { dur_ms, style } => {
                // style 名查 SLEEP_FX 注册表（stand/coffin/stand_coffin +
                // 中文别名）；None/未知名 = 按皮肤掷骰池抽选
                self.anim.sleep_for(
                    dur_ms,
                    style.as_deref().and_then(crate::model::sleep_fx_by_name),
                )
            }
            Effect::Wake => self.anim.wake(),
            Effect::Idle => {
                self.anim.wake();
                self.anim.release_stay();
                // 回待机 = 结束会话态动作：办公起立收桌 / 跳舞谢幕归位（优雅退场）
                self.anim.leave_work();
                self.anim.leave_dance();
            }
            Effect::Reset => self.anim.reset_fx(),
            Effect::Console => crate::server::notify_show(),
            Effect::WalkTo { x, y } => self.anim.walk_to(x, y),
            Effect::Emote { kind, dur_ms } => self.anim.play_emote(&kind, dur_ms),
            Effect::Speed { v } => {
                let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                Self::apply_speed(&mut s, &mut self.anim.anim_speed, v);
            }
            Effect::Quit => {}
        }
    }

    /// speed 生效单一入口：双写 Shared（配置真相源）与 anim（运行态）。
    /// 背景：frame 每帧 `anim.anim_speed = s.anim_speed`（Shared → anim）
    /// 同步会把只写 anim 态的命令效果覆盖回——speed 命令若只改 anim 态
    /// 则效果只活 1 帧（pet3 原生缺陷，pet3 app.rs:737+1338 同款）。
    /// 双写后同步变幂等。config_set "anim_speed" 键只写 Shared（经同一
    /// 同步传导生效），两路消费时机不同、clamp 值域同源 0.25..3.0。
    fn apply_speed(shared: &mut crate::server::Shared, anim_speed: &mut f32, v: f32) {
        let clamped = v.clamp(0.25, 3.0);
        shared.anim_speed = clamped;
        *anim_speed = clamped;
    }

    /// 悬停穿透：光标不在当前帧人物包围盒上时，窗口对鼠标点击透明
    fn update_click_through(&mut self, window: &Window) {
        unsafe {
            let mut pt = winapi::shared::windef::POINT { x: 0, y: 0 };
            if winapi::um::winuser::GetCursorPos(&mut pt) == 0 {
                return;
            }
            // 全屏光标喂给视线跟随（逻辑坐标）
            self.anim.set_gaze_cursor((
                (pt.x as f64 / self.dpi) as f32,
                (pt.y as f64 / self.dpi) as f32,
            ));
            let Some(hwnd) = Self::hwnd_isize(window) else {
                return;
            };
            let win_left = self.win_pos.x as f64;
            let win_top = self.win_pos.y as f64;
            // 命中盒：当前帧人物顶点精确包络（model::vertex_bounds，逐帧跟随
            // 动画——跳跃离地时脚下空白、站姿两侧空白都不再命中）+ 手感余量
            // （物理像素，贴着轮廓点击不误穿透）。None = 本帧无可见件 → 穿透。
            let pad = 3.0 * self.dpi;
            let inside = self.hit_box.is_some_and(|(x0, y0, x1, y1)| {
                let bx0 = win_left + x0 as f64 * self.dpi - pad;
                let by0 = win_top + y0 as f64 * self.dpi - pad;
                let bx1 = win_left + x1 as f64 * self.dpi + pad;
                let by1 = win_top + y1 as f64 * self.dpi + pad;
                (pt.x as f64) >= bx0
                    && (pt.x as f64) <= bx1
                    && (pt.y as f64) >= by0
                    && (pt.y as f64) <= by1
            });
            // 全局穿透门控：开关开且热键健康 → 恒穿透（点击全落桌面，
            // 桌宠本体零捕获；出口=全局热键呼出控制台）
            let force_through = {
                let s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                s.click_through && s.hotkey_ok
            };
            let want_transparent = force_through || (!inside && !self.dragging);
            // 样式确保（幂等，替代"状态翻转才切"）：winit 的 set_window_level
            // 会按它自己缓存的 flags 全量重写 EXSTYLE——运行中补的 LAYERED/
            // TRANSPARENT 位在 topmost 切换（config/控制台/启动首帧）瞬间被整批
            // 抹掉，而翻转检测看的是标志位（未变），样式丢了也不再补 → 全局
            // 穿透静默失效。改为每帧读回比对，漂移即补：TRANSPARENT 按穿透态
            // 挂/摘，LAYERED 恒保（裸 TRANSPARENT 不跨进程，hit-test 透传全靠它）。
            let h = hwnd as winapi::shared::windef::HWND;
            let cur = winapi::um::winuser::GetWindowLongPtrW(h, winapi::um::winuser::GWL_EXSTYLE);
            let layered = winapi::um::winuser::WS_EX_LAYERED as isize;
            let want_style = if want_transparent {
                cur | (winapi::um::winuser::WS_EX_TRANSPARENT as isize)
            } else {
                cur & !(winapi::um::winuser::WS_EX_TRANSPARENT as isize)
            } | layered;
            if want_style != cur {
                let had_layered = cur & layered != 0;
                winapi::um::winuser::SetWindowLongPtrW(
                    h,
                    winapi::um::winuser::GWL_EXSTYLE,
                    want_style,
                );
                if !had_layered {
                    // LAYERED 重挂后分层属性回默认：钉回全不透明 alpha（纯为
                    // hit-test 服务，不改 DComp 合成画面）
                    winapi::um::winuser::SetLayeredWindowAttributes(
                        h,
                        0,
                        255,
                        winapi::um::winuser::LWA_ALPHA,
                    );
                }
                self.transparent = want_transparent;
            }
            self.click_dbg = (inside, want_transparent);
        }
    }

    /// 事件时刻实时取光标：GetCursorPos 屏幕物理坐标 → 窗口内坐标。
    /// 不读 CursorMoved 缓存 cursor_phys——穿透态下 WM_MOUSEMOVE 投给下层
    /// 窗口，样式切回非穿透后 Windows 不补发，缓存可能整段滞后；点击
    /// 判定与拖拽起点必须以按下瞬间的实时光标为准。
    fn cursor_now(&self) -> Option<(f64, f64)> {
        unsafe {
            let mut pt = winapi::shared::windef::POINT { x: 0, y: 0 };
            if winapi::um::winuser::GetCursorPos(&mut pt) == 0 {
                return None;
            }
            Some((
                pt.x as f64 - self.win_pos.x as f64,
                pt.y as f64 - self.win_pos.y as f64,
            ))
        }
    }

    /// 事件时刻双保险：按下瞬间光标是否落在当前帧人物包围盒上
    /// （含与 update_click_through 相同的手感余量）。拦截穿透样式轮询
    /// 切换前的漏网空白点击——点空白不再触发拖拽/双击跳/右键菜单。
    fn cursor_on_pet(&self) -> bool {
        let dpi = self.dpi;
        let pad = 3.0 * dpi;
        self.cursor_now().is_some_and(|(cx, cy)| {
            self.hit_box.is_some_and(|(x0, y0, x1, y1)| {
                cx >= x0 as f64 * dpi - pad
                    && cx <= x1 as f64 * dpi + pad
                    && cy >= y0 as f64 * dpi - pad
                    && cy <= y1 as f64 * dpi + pad
            })
        })
    }

    fn build_menu(
        active: usize,
        skin_items: &mut Vec<CheckMenuItem>,
        skin_ids: &mut Vec<String>,
    ) -> Menu {
        let menu = Menu::new();
        let chat = MenuItem::with_id("chat", "💬 对话", true, None);
        menu.append(&chat).expect("append");
        let console = MenuItem::with_id("console", "控制台", true, None);
        menu.append(&console).expect("append");
        menu.append(&PredefinedMenuItem::separator())
            .expect("append");
        let skins = Submenu::new("皮肤", true);
        for (i, s) in skins::all().iter().enumerate() {
            let id = format!("skin_{}", s.id);
            let item = CheckMenuItem::with_id(id.clone(), s.name, true, i == active, None);
            skins.append(&item).expect("append");
            skin_ids.push(id);
            skin_items.push(item);
        }
        menu.append(&skins).expect("append");
        menu.append(&PredefinedMenuItem::separator())
            .expect("append");
        let quit = MenuItem::with_id("quit", "退出", true, None);
        menu.append(&quit).expect("append");
        menu
    }
}

/// 应用皮肤预设：scheme 索引 + 配色 + 外观三件套一起换
/// （右键菜单曾只改索引不动外观——"换皮肤不立刻生效"实录）
fn apply_scheme(s: &mut Shared, i: usize) {
    let i = i.min(skins::all().len() - 1);
    s.scheme = i;
    s.colors = skins::all()[i].colors;
    s.appearance = skins::all()[i].appearance;
}

/// 自主模式开关（MCP/TCP/FFI/控制台四通道统一落点）：
/// 开启时强制关掉本地闲逛（auto_roam），避免两套随机行为抢方向盘
fn set_autonomy_impl(s: &mut Shared, v: bool) {
    s.autonomy = v;
    if v {
        s.auto_roam = false;
    }
}

/// config_set 单键应用（BUG-20261224-006：值类型不合法诚实拒绝返回
/// BadValue，不许静默取缺省值=假成功；键未识别报 UnknownKey）。
/// 从 hooks 闭包抽成自由函数，单测可直测。
fn apply_config_key(s: &mut Shared, key: &str, value: &serde_json::Value) -> ConfigSetVerdict {
    match key {
        "scale" => match value.as_f64() {
            Some(v) => {
                s.scale = v.clamp(0.6, 1.6) as f32;
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要数字"),
        },
        "anim_speed" => match value.as_f64() {
            Some(v) => {
                s.anim_speed = v.clamp(0.25, 3.0) as f32;
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要数字"),
        },
        "auto_roam" => match value.as_bool() {
            Some(v) => {
                s.auto_roam = v;
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要布尔值"),
        },
        "autonomy" => match value.as_bool() {
            Some(v) => {
                set_autonomy_impl(s, v);
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要布尔值"),
        },
        "gravity" => match value.as_bool() {
            Some(v) => {
                s.gravity = v;
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要布尔值"),
        },
        "follow" => match value.as_bool() {
            Some(v) => {
                s.follow = v;
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要布尔值"),
        },
        "sound" => match value.as_bool() {
            Some(v) => {
                s.sound = v;
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要布尔值"),
        },
        // 全局穿透：热键不可用时拒绝开启（出口不存在=死局），气泡说明
        "click_through" => match value.as_bool() {
            Some(v) => {
                if v && !s.hotkey_ok {
                    s.toast = Some("热键不可用，无法开启全局穿透；请先在控制台修改热键".into());
                } else {
                    s.click_through = v;
                }
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要布尔值"),
        },
        // 总在最前：App 帧轮询此值变化后切换窗口层级
        "always_on_top" => match value.as_bool() {
            Some(v) => {
                s.always_on_top = v;
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要布尔值"),
        },
        // 开机自启：写/删 HKCU Run 键（DLL 模式 current_exe 是宿主，
        // 注册表操作只认 exe 形态——拒绝写入防宿主被自启；托管形态
        // 桌宠随网关启停，拒绝开启。关闭方向各形态都放行）
        "auto_run" => match value.as_bool() {
            Some(v) => {
                let exe_form = std::env::current_exe()
                    .map(|p| p.extension().map(|e| e == "exe").unwrap_or(false))
                    .unwrap_or(false);
                match crate::managed::auto_run_verdict(v, crate::managed::is_managed(), exe_form) {
                    crate::managed::AutoRunVerdict::Proceed => {
                        if set_auto_run(v) {
                            s.auto_run = v;
                        } else {
                            s.toast = Some("开机自启设置失败（注册表写入被拒？）".into());
                        }
                    }
                    crate::managed::AutoRunVerdict::RejectManaged => {
                        s.toast = Some("托管形态不支持开机自启（桌宠随网关启停）".into());
                    }
                    crate::managed::AutoRunVerdict::RejectDll => {
                        s.toast = Some("DLL 模式不支持开机自启".into());
                    }
                }
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要布尔值"),
        },
        // 期望热键：解析合法才接受；App 帧轮询检测变更后重新注册
        "console_hotkey" => match value.as_str() {
            Some(k) => {
                if parse_hotkey(k).is_some() {
                    s.console_hotkey = k.to_string();
                } else {
                    s.toast =
                        Some("无法识别热键（支持 Ctrl/Shift/Alt/Win + 字母/数字/F1-F12）".into());
                }
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要热键字符串"),
        },
        "scheme" => match value.as_u64() {
            Some(v) => {
                apply_scheme(s, v as usize);
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要非负整数（主题编号）"),
        },
        "long_hair" => match value.as_bool() {
            Some(v) => {
                s.appearance.long_hair = v;
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要布尔值"),
        },
        "dress" => match value.as_bool() {
            Some(v) => {
                s.appearance.dress = v;
                ConfigSetVerdict::Applied
            }
            None => ConfigSetVerdict::BadValue("需要布尔值"),
        },
        "color.skin" => color_verdict(set_part_color(s, 0, value)),
        "color.hair" => color_verdict(set_part_color(s, 1, value)),
        "color.shirt" => color_verdict(set_part_color(s, 2, value)),
        "color.pants" => color_verdict(set_part_color(s, 3, value)),
        "color.shoes" => color_verdict(set_part_color(s, 4, value)),
        "color.eye" => color_verdict(set_part_color(s, 5, value)),
        "roam_area" => {
            // 校验/应用单一真相源 parse_roam_area（BUG-20261224-017）：
            // 两种 set 形式等价（数组=config_get 回写原样）、null=清除、
            // 缺席元素落默认；非数字/非有限/负宽高诚实拒绝（BUG-20261224-006）
            match parse_roam_area(value) {
                Ok(r) => {
                    s.roam_area = r;
                    ConfigSetVerdict::Applied
                }
                Err(msg) => ConfigSetVerdict::BadValue(msg),
            }
        }
        _ => ConfigSetVerdict::UnknownKey,
    }
}

/// roam_area 值校验（BUG-20261224-017 单一真相源，config_set 与落盘加载
/// 共用）：Null=清除；[x,y,w,h] / {x,y,w,h}（缺席元素落默认 0,0,800,600）；
/// 分量必须可表示为有限 f32（JSON 1e39 经 f32 落 inf 会炸 anim 的变量边界
/// clamp）且宽高非负。
pub(crate) fn parse_roam_area(value: &serde_json::Value) -> Result<Option<[f32; 4]>, &'static str> {
    const DEFAULTS: [f64; 4] = [0.0, 0.0, 800.0, 600.0];
    let nums: [f64; 4] = match value {
        serde_json::Value::Null => return Ok(None),
        serde_json::Value::Array(a) => {
            let mut n = DEFAULTS;
            for (i, item) in a.iter().enumerate().take(4) {
                n[i] = item.as_f64().ok_or("数组元素需要数字（[x,y,w,h]）")?;
            }
            n
        }
        serde_json::Value::Object(o) => {
            let mut n = DEFAULTS;
            for (i, k) in ["x", "y", "w", "h"].iter().enumerate() {
                if let Some(item) = o.get(*k) {
                    n[i] = item.as_f64().ok_or("字段需要数字（{x,y,w,h}）")?;
                }
            }
            n
        }
        _ => return Err("需要 null、[x,y,w,h] 数组或 {x,y,w,h} 对象"),
    };
    for v in nums {
        if !(v as f32).is_finite() {
            return Err("数值超出可表示范围（需要有限数）");
        }
    }
    if nums[2] < 0.0 || nums[3] < 0.0 {
        return Err("宽高不能为负");
    }
    Ok(Some([
        nums[0] as f32,
        nums[1] as f32,
        nums[2] as f32,
        nums[3] as f32,
    ]))
}

/// set_part_color 结果 → config_set 裁决
fn color_verdict(r: Result<(), &'static str>) -> ConfigSetVerdict {
    match r {
        Ok(()) => ConfigSetVerdict::Applied,
        Err(why) => ConfigSetVerdict::BadValue(why),
    }
}

/// 设置部位颜色（slot 0..5）。值必须是 "#RRGGBB"（# 可省）颜色字符串，
/// 非字符串 / 长度不对 / 非十六进制字符一律 Err（BUG-20261224-006：
/// 旧实现坏值静默落灰 0x888888 = 假成功）。
fn set_part_color(
    s: &mut Shared,
    slot: usize,
    value: &serde_json::Value,
) -> Result<(), &'static str> {
    let serde_json::Value::String(hex) = value else {
        return Err("需要 #RRGGBB 颜色字符串");
    };
    let h = hex.trim_start_matches('#');
    if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("需要 #RRGGBB 颜色字符串");
    }
    let n = u32::from_str_radix(h, 16).unwrap_or(0x888888); // 已过字符校验，兜底不可达
    let c = [
        ((n >> 16) & 255) as f32 / 255.0,
        ((n >> 8) & 255) as f32 / 255.0,
        (n & 255) as f32 / 255.0,
    ];
    let mut pc = s.colors;
    match slot {
        0 => pc.skin = c,
        1 => pc.hair = c,
        2 => pc.shirt = c,
        3 => pc.pants = c,
        4 => pc.shoes = c,
        _ => pc.eye = c,
    }
    s.colors = pc;
    Ok(())
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let attrs = Window::default_attributes()
            .with_title("方块桌宠")
            .with_inner_size(LogicalSize::new(WIN_W, WIN_H + bubble_room()))
            .with_decorations(false)
            .with_transparent(true)
            .with_no_redirection_bitmap(true) // 配合 DComp 交换链：去掉白色 GDI 底板
            .with_resizable(false)
            .with_window_level(WindowLevel::AlwaysOnTop)
            .with_skip_taskbar(true);
        let window = Arc::new(el.create_window(attrs).expect("创建窗口失败"));
        self.dpi = window.scale_factor();
        crate::log::info(&format!(
            "[diag] resumed: dpi={} win={}x{} phys={:?}",
            window.scale_factor(),
            WIN_W,
            WIN_H,
            window.inner_size()
        ));

        // WS_EX_TRANSPARENT 的鼠标穿透只对 layered 窗口跨进程生效（裸用时仅
        // 透传给同线程兄弟窗口）——补 LAYERED 位 + 全不透明 alpha（255，纯为
        // hit-test 服务，不改 DWM 合成画面）。此后 update_click_through 的
        // 穿透样式切换才真正把点击放行到桌面。
        if let Some(h) = Self::hwnd_isize(&window) {
            unsafe {
                let h = h as winapi::shared::windef::HWND;
                winapi::um::winuser::SetLayeredWindowAttributes(
                    h,
                    0,
                    255,
                    winapi::um::winuser::LWA_ALPHA,
                );
                let style =
                    winapi::um::winuser::GetWindowLongPtrW(h, winapi::um::winuser::GWL_EXSTYLE);
                winapi::um::winuser::SetWindowLongPtrW(
                    h,
                    winapi::um::winuser::GWL_EXSTYLE,
                    style | (winapi::um::winuser::WS_EX_LAYERED as isize),
                );
                // 全局热键：注册（失败沿降级链）+ 子类化窗口过程截获 WM_HOTKEY。
                // 热键不可用 → Shared.hotkey_ok=false → 禁止进入全局穿透。
                let hwnd = h as winapi::shared::windef::HWND;
                let want = self
                    .shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .console_hotkey
                    .clone();
                self.hotkey_now = register_hotkey(hwnd, &want);
                self.hotkey_want = want;
                self.shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .hotkey_ok = self.hotkey_now.is_some();
                let orig = winapi::um::winuser::SetWindowLongPtrW(
                    hwnd,
                    winapi::um::winuser::GWLP_WNDPROC,
                    hotkey_wndproc as *const () as isize,
                );
                ORIG_WNDPROC.store(orig, std::sync::atomic::Ordering::Relaxed);
            }
        }
        // 系统托盘：仅独立 exe 形态（DLL 模式宿主进程不加）
        let standalone = std::env::current_exe()
            .ok()
            .and_then(|p| {
                p.file_name()
                    .map(|n| n.eq_ignore_ascii_case("desktop-pet.exe"))
            })
            .unwrap_or(false);
        if standalone {
            if let Some(h) = Self::hwnd_isize(&window) {
                add_tray(h as winapi::shared::windef::HWND);
            }
        }
        // 锁屏/解锁通知（停帧省电；失败只损失停帧）
        if let Some(h) = Self::hwnd_isize(&window) {
            unsafe { register_session_notify(h as winapi::shared::windef::HWND) };
        }

        // 多屏表注入（跨屏漫游/拔屏自愈的依据）；单屏时行为与旧路径逐点等价
        self.refresh_mons(&window);
        let mon = window
            .current_monitor()
            .or_else(|| el.primary_monitor())
            .expect("找不到显示器");
        let mp = mon.position();
        let ms = mon.size();
        self.screen = (mp.x, mp.y, ms.width, ms.height);
        let mw_l = ms.width as f32 / self.dpi as f32;
        let mh_l = ms.height as f32 / self.dpi as f32;
        // 全局逻辑系：pos/边界都以虚拟桌面为参照（副屏负坐标正确工作）
        let ox = mp.x as f32 / self.dpi as f32;
        let oy = mp.y as f32 / self.dpi as f32;
        self.anim.set_monitor(ox, oy, mw_l, mh_l);
        // 初始位置：屏幕底部中央
        self.anim.pos = (ox + mw_l * 0.5, oy + mh_l - 6.0);

        let (lw, lh) = self.logical_size(&window);
        self.anim.set_view(lw, lh - bubble_room() as f32);

        self.gfx = Some(pollster::block_on(Gfx::new(window.clone())));
        if let Some(g) = self.gfx.as_mut() {
            g.set_shadow_texture(&radial_shadow_pixels(128, 64), 128, 64);
        }
        self.menu = Some(Self::build_menu(
            self.active,
            &mut self.skin_items,
            &mut self.skin_ids,
        ));
        self.window = Some(window.clone());
        // 窗口图标（Alt-Tab/任务栏）：程序化画一个方块小人（零贴图纪律），
        // 与 exe 资源图标（build.rs 嵌 tools/app.ico）同风格
        window.set_window_icon(Some(pet_window_icon()));

        self.sync_window(&window);
    }

    fn window_event(
        &mut self,
        el: &ActiveEventLoop,
        wid: winit::window::WindowId,
        ev: WindowEvent,
    ) {
        // 对话窗（桌宠事件循环上的第二个窗口）：整窗转交，不进桌宠的交互
        // 逻辑（拖拽/双击/滚轮缩放都是桌宠主窗的语义）
        if let Some(chat) = self.chat_win.as_mut() {
            if chat.id() == wid {
                if matches!(ev, WindowEvent::RedrawRequested) {
                    chat.redraw();
                } else if chat.on_window_event(&ev) {
                    chat.request_redraw();
                }
                return;
            }
        }
        let Some(window) = self.window.clone() else {
            return;
        };
        if window.id() != wid {
            return;
        }
        match ev {
            WindowEvent::Resized(size) => {
                if let Some(g) = &mut self.gfx {
                    g.resize(size.width.max(1), size.height.max(1));
                }
                let (lw, lh) = self.logical_size(&window);
                self.anim.set_view(lw, lh - bubble_room() as f32);
                // 归属/几何收敛（缓存命中优先——current_monitor 跨屏瞬间可能
                // 返回 None 或旧屏，不能用它写归属）
                self.sync_monitor_geom(&window, false);
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                // mixed-DPI 跨屏：窗口中心物理 = pos·dpi 必须守恒，翻转瞬间
                // rebasis（pos *= old/new）；拖拽/下落中 pos 每帧由 win_pos
                // 重导出，不能动。
                if !self.dragging && self.anim.state != PetState::Fall {
                    self.anim.rebasis(self.dpi, scale_factor);
                }
                self.dpi = scale_factor;
                let _ = window.request_inner_size(LogicalSize::new(
                    WIN_W * self.scale as f64,
                    WIN_H * self.scale as f64 + bubble_room(),
                ));
            }
            WindowEvent::CursorMoved { position, .. } => {
                let gx = self.win_pos.x as f64 + position.x;
                let gy = self.win_pos.y as f64 + position.y;
                self.cursor_phys = (position.x, position.y);
                self.anim.set_cursor(Some((
                    (position.x / self.dpi) as f32,
                    (position.y / self.dpi) as f32,
                )));
                if self.dragging {
                    let nx = (gx - self.grab.0).round() as i32;
                    let ny = (gy - self.grab.1).round() as i32;
                    if nx != self.win_pos.x || ny != self.win_pos.y {
                        self.win_pos = PhysicalPosition::new(nx, ny);
                        window.set_outer_position(self.win_pos);
                        let (lw, lh) = self.anim.view;
                        self.anim.set_pos((
                            nx as f32 / self.dpi as f32 + lw * 0.5,
                            // 窗口顶 = 宠物区顶 + 气泡上带：脚底 = 窗顶 + 上带 + 宠物区
                            ny as f32 / self.dpi as f32 + lh + bubble_room() as f32,
                        ));
                    }
                }
            }
            WindowEvent::CursorLeft { .. } => {
                self.anim.set_cursor(None);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y,
                    MouseScrollDelta::PixelDelta(p) => p.y as f32 / 40.0,
                };
                if dy != 0.0 {
                    let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                    s.scale = (s.scale + dy * 0.06).clamp(0.6, 1.6);
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state: ElementState::Pressed,
                ..
            } => {
                // 双保险：光标不在人物包围盒上 = 空白点击，零响应
                if !self.cursor_on_pet() {
                    return;
                }
                let now = Instant::now();
                if self
                    .last_click
                    .map(|t| now.duration_since(t) < Duration::from_millis(350))
                    .unwrap_or(false)
                {
                    self.last_click = None;
                    // 双击 = 呼出/收起对话框；跳跃保留为反馈动画
                    crate::chat::toggle();
                    self.anim.start_jump(6.0, 640.0);
                } else {
                    self.last_click = Some(now);
                    self.dragging = true;
                    self.anim.start_drag();
                    self.play_sfx("pickup");
                    self.grab = self.cursor_now().unwrap_or(self.cursor_phys);
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Left,
                state: ElementState::Released,
                ..
            } if self.dragging => {
                self.dragging = false;
                // 可能被拖到了另一台显示器：多屏表刷新 + 归属/DPI 按新屏
                // 收敛 + pos 钳回该屏（旧实现 current_monitor 跨屏瞬间不可靠）
                self.refresh_mons(&window);
                self.sync_monitor_geom(&window, true);
                let gravity = self
                    .shared
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .gravity;
                if gravity {
                    let vy = self.anim.rel_vy;
                    self.anim.release_fall(vy);
                } else {
                    self.anim.release_stay();
                    self.play_sfx("land"); // 放下（轻放；重力路径等落地时响）
                }
            }
            WindowEvent::MouseInput {
                button: MouseButton::Right,
                state: ElementState::Pressed,
                ..
            } => {
                // 双保险：空白右键不弹菜单
                if !self.cursor_on_pet() {
                    return;
                }
                if let Some(hwnd) = Self::hwnd_isize(&window) {
                    if let Some(menu) = &self.menu {
                        unsafe {
                            menu.show_context_menu_for_hwnd(hwnd, None::<muda::dpi::Position>)
                        };
                    }
                }
            }
            WindowEvent::CloseRequested => {
                self.shared.lock().unwrap_or_else(|e| e.into_inner()).quit = true;
                notify_quit();
                el.exit();
            }
            WindowEvent::RedrawRequested => self.frame(&window),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        while let Ok(mev) = MenuEvent::receiver().try_recv() {
            if mev.id.0 == "quit" {
                self.shared.lock().unwrap_or_else(|e| e.into_inner()).quit = true;
                notify_quit(); // 控制台进程立即跟随退出
                el.exit();
            } else if mev.id.0 == "console" {
                notify_show();
            } else if mev.id.0 == "chat" {
                crate::chat::toggle();
            } else if let Some(i) = self.skin_ids.iter().position(|id| *id == mev.id.0) {
                self.shared.lock().unwrap_or_else(|e| e.into_inner()).scheme = i;
                for (j, item) in self.skin_items.iter().enumerate() {
                    item.set_checked(j == i);
                }
            }
        }
        if self.shared.lock().unwrap_or_else(|e| e.into_inner()).quit {
            el.exit();
            return;
        }
        self.chat_service(el);
        if let Some(w) = &self.window {
            // 息屏/睡眠/锁屏：完全停帧（渲染无人看，纯烧 CPU/电）。不留闹钟；
            // 恢复靠电源/会话消息唤醒循环（wait 模式下任何窗口消息都走一圈回调）。
            if SUSPENDED.load(std::sync::atomic::Ordering::Relaxed) {
                el.set_control_flow(ControlFlow::Wait);
                return;
            }
            // 空闲降帧：高动态（走/跳/落/舞/拖拽）保持满帧；静态（呼吸/
            // 睡觉/办公坐姿）降到 20fps——恒满帧是待机 CPU 占用的主因。
            // 跳过的帧由 dt 墙钟计时自然补上，动画连续性不受影响。
            let hi_dyn = self.dragging
                || !matches!(self.anim.state, PetState::Idle | PetState::Sleep)
                || self.anim.dance_info().is_some();
            let due = hi_dyn
                || self
                    .last_frame
                    .map(|t| t.elapsed() >= Duration::from_millis(50))
                    .unwrap_or(true);
            if due {
                w.request_redraw();
            } else {
                // 事件循环默认 Wait（无事件睡在 GetMessage），request_redraw
                // 的 WM_PAINT 是唯一的帧唤醒源：空闲节流跳过它时必须留
                // WaitUntil 闹钟保底，否则循环睡死、TCP 命令无人排水
                // （conformance 80 FAIL 回归实录）。
                let next = self.last_frame.unwrap_or_else(Instant::now) + Duration::from_millis(50);
                el.set_control_flow(ControlFlow::WaitUntil(next));
                // 对话窗的延时重绘（滚动动画/光标闪烁）早于桌宠闹钟时收紧——
                // 不收紧的话桌宠静止时对话窗的延时帧最晚迟到 50ms
                if let Some(t) = self.chat_win.as_ref().and_then(|c| c.repaint_deadline()) {
                    if t < next {
                        el.set_control_flow(ControlFlow::WaitUntil(t));
                    }
                }
            }
        }
    }
}

impl App {
    /// 引擎命令通道排水：TCP / FFI 的命令在此进入引擎并同步应答。
    /// 对话平面（chat_show / chat 上行 / chat_status）在进引擎前拦截——
    /// 它们不是精灵动作，不进引擎动作表，桌宠工具面词汇不受影响。
    /// 拦截裁决集中在 `chat::classify`（测试同源）。
    /// 桌宠窗口矩形（物理像素，桌面坐标）：对话窗落位参照
    fn pet_rect(&self) -> (i32, i32, u32, u32) {
        let Some(w) = &self.window else {
            return (0, 0, 0, 0);
        };
        let (x, y) = w
            .outer_position()
            .map(|p| (p.x, p.y))
            .unwrap_or((self.win_pos.x, self.win_pos.y));
        let s = w.inner_size();
        (x, y, s.width, s.height)
    }

    /// 对话窗服务（主循环每圈）：按开合期望位（`chat::CORE.want_open`，单一
    /// 真相源）创建/显隐**真实窗口句柄**；可见时按 egui 的重绘请求排帧。
    /// 放在息屏早退之前——锁屏/睡眠期间期望位可能被改（菜单、通道回复），
    /// 恢复后首圈就要对齐；帧调度与显隐铁律见 `chatwin.rs` 模块头。
    fn chat_service(&mut self, el: &ActiveEventLoop) {
        use crate::chat;
        let want = chat::want_open();
        if want && self.chat_win.is_none() {
            let anchor = crate::chatwin::Anchor {
                pet: self.pet_rect(),
                monitor: self.screen,
            };
            match crate::chatwin::ChatWin::create(el, &anchor, self.dpi) {
                Ok(w) => self.chat_win = Some(w),
                Err(e) => {
                    // 回滚期望位：否则每圈重试一次（无显卡环境刷屏），且
                    // 「双击没反应」连一条错误日志都没有
                    chat::close();
                    crate::log::error(&format!("对话窗创建失败: {e}"));
                }
            }
        }
        let Some(cw) = self.chat_win.as_mut() else {
            return;
        };
        if cw.is_visible() != want {
            cw.set_visible(want);
        }
        // 最小化：不出帧（还原时的 Resized 事件补一帧）。不停下来的话
        // 「排帧 → 最小化丢弃 → 下一圈再排」每圈打转
        if !want || SUSPENDED.load(std::sync::atomic::Ordering::Relaxed) || cw.is_minimized() {
            return;
        }
        cw.sync_online(crate::server::channels_online() > 0);
        if cw.repaint_due() {
            cw.request_redraw();
        }
    }

    fn drain_lines(&mut self) {
        while let Ok(LineReq(line, resp)) = self.lines_rx.try_recv() {
            use crate::chat::{chat_status_response, classify, ChatLine};
            match classify(&line) {
                // ① 通道下行的 bot 回复：广播 chat_reply 给所有客户端
                //  （对话窗显示）+ 无条件冒头顶短气泡（首行截断）。曾经
                //  「对话窗可见就跳过气泡」，实况打脸：用户开着对话框聊天，
                //  桌宠全程哑巴——冒泡说话是桌宠的主表达，对话框只是
                //  存档面，两者并存（2026-12-21 用户实报「气泡没了」翻转）。
                Some(ChatLine::ShowReply(reply)) => {
                    crate::server::notify_chat_reply(&reply);
                    // 对话窗入史（同进程直调）+ 补排一帧：入史发生在 egui 帧
                    // 之外，不排帧的话新回复要等下一次交互才画出来
                    crate::chat::push_reply(&reply);
                    if let Some(cw) = &self.chat_win {
                        cw.request_redraw();
                    }
                    let vis = crate::chat::is_visible();
                    crate::log::info(&format!(
                        "[diag] ShowReply vis={} reply={}",
                        vis,
                        &reply.chars().take(24).collect::<String>()
                    ));
                    self.anim.say(
                        crate::chat::bubble_preview(&reply, crate::chat::BUBBLE_MAX_CHARS),
                        5000.0,
                    );
                    let _ = resp.send("{\"ok\":true}".to_string());
                }
                // ② 外部客户端的对话上行（FFI/MCP/测试注入）：广播给所有
                //  客户端（desktoppet 通道订阅转发进总线；其他客户端如控制台
                //  忽略未知事件）。对话窗自身输入不经行协议（chat::send_msg
                //  直接广播）
                Some(ChatLine::UpstreamChat(text)) => {
                    crate::server::notify_chat_message(&text);
                    let _ = resp.send("{\"ok\":true}".to_string());
                }
                // ③ 通道在线态探测（外部客户端/测试用；对话窗状态条同进程
                //  直读 server::channels_online，不走这条）
                Some(ChatLine::StatusQuery) => {
                    let _ = resp.send(chat_status_response());
                }
                // 非对话平面：进引擎
                None => {
                    let sj = self.state_json();
                    self.engine.state_snapshot = sj;
                    let r = self.engine.handle_json(&line);
                    let _ = resp.send(r);
                    // scheme 变化由 frame() 每帧统一应用（配色+外观+菜单勾选）
                }
            }
        }
    }

    fn frame(&mut self, window: &Window) {
        let now = Instant::now();
        // 软帽 0.5s：正常帧率下就是真实 dt；低帧率/节流时计时器仍走墙钟，
        // 只有极端卡顿（>0.5s）才截断防跳变。物理积分的 0.06 帽在 anim.update 内部保留。
        let dt = self
            .last_frame
            .map(|t| now.duration_since(t).as_secs_f32())
            .unwrap_or(0.016)
            .min(0.5);
        self.last_frame = Some(now);

        // ---- 总在最前：配置变化时切换窗口层级（默认开=创建时的 AlwaysOnTop） ----
        let want_top = self
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .always_on_top;
        if self.topmost_applied != Some(want_top) {
            window.set_window_level(if want_top {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            });
            self.topmost_applied = Some(want_top);
        }
        // ---- 步行范围：config_set 只写 Shared，这里帧轮询同步给 anim ----
        let want_roam = self
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .roam_area;
        if self.roam_applied.as_ref() != Some(&want_roam) {
            let r = want_roam.map(|a| (a[0], a[1], a[2], a[3]));
            self.anim.set_roam_area(r);
            self.roam_applied = Some(want_roam);
        }
        // ---- 持久化：配置快照变化才写盘（覆盖 config_set/set_color/菜单全路径）；
        // define/undefine 见脏即导出 ----
        let snap = crate::persist::shared_persist_json(
            &self.shared.lock().unwrap_or_else(|e| e.into_inner()),
        );
        if self.persist_snapshot.as_ref() != Some(&snap) {
            crate::persist::save_config(&snap);
            self.persist_snapshot = Some(snap);
        }
        if self.engine.defines_dirty {
            let defs = self.engine.export_defines();
            crate::persist::save_actions(&defs);
            self.engine.defines_dirty = false;
        }

        // ---- DLL 暂停态：窗口移出屏幕，行为冻结（命令通道继续工作） ----
        let stopped = self
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stopped;
        // ---- 跳舞音频同步：所有打断路径最终都汇聚到 anim.dance 字段变化，
        //      这里每帧对比一处全覆盖（暂停态强制静音；sound 开关默认关，
        //      关=压成 None——正在播的也会立即停，切换即时生效）----
        let sound_on = self.shared.lock().unwrap_or_else(|e| e.into_inner()).sound;
        let want = if stopped || !sound_on {
            None
        } else {
            self.anim.dance_info().map(|(_, _, st)| st)
        };
        if want != self.audio_now {
            match want {
                Some(st) => crate::audio::start(st),
                None => crate::audio::stop(),
            }
            self.audio_now = want;
        }
        // ---- 下行通知：Shared.toast 取出显示为气泡（一次性提示） ----
        if let Some(t) = self
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .toast
            .take()
        {
            self.anim.say(t, 4000.0);
        }
        // ---- 热键变更检测：控制台/MCP 改 console_hotkey 后重新注册 ----
        let want_key = self
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .console_hotkey
            .clone();
        if want_key != self.hotkey_want {
            if let Some(w) = &self.window {
                if let Some(h) = Self::hwnd_isize(w) {
                    unsafe {
                        self.hotkey_now =
                            register_hotkey(h as winapi::shared::windef::HWND, &want_key);
                    }
                    self.hotkey_want = want_key.clone();
                    let (ok, now) = (self.hotkey_now.is_some(), self.hotkey_now.clone());
                    let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
                    s.hotkey_ok = ok;
                    s.toast = Some(match now {
                        Some(k) => format!("控制台热键已设为 {k}"),
                        None => "热键注册失败（全被占用），全局穿透不可用".into(),
                    });
                }
            }
        }
        if stopped {
            self.drain_lines();
            if !self.stop_hidden {
                self.stop_hidden = true;
                self.anim.reset_fx();
                let sz = window.inner_size();
                let p = PhysicalPosition::new(-30000 - sz.width as i32, -30000);
                self.win_pos = p;
                window.set_outer_position(p);
            }
            self.shared.lock().unwrap_or_else(|e| e.into_inner()).status = "已停止".into();
            return;
        }
        if self.stop_hidden {
            // 恢复：窗口移回桌宠落地点
            self.stop_hidden = false;
        }

        // ---- 显示器轮询：插拔/DPI 变化/越界自愈（stopped 早退已挡掉暂停态） ----
        self.poll_monitor(window);

        // ---- 应用共享设置到动画 ----
        let mut new_scheme = None;
        let mut new_scale = None;
        {
            let mut s = self.shared.lock().unwrap_or_else(|e| e.into_inner());
            self.anim.auto = s.auto_roam;
            self.anim.anim_speed = s.anim_speed;
            self.anim.follow = s.follow;
            // 皮肤行为字段每帧同步（apply_scheme/config/菜单/初始加载全走这一个
            // 通道）：Walk 态变形目标（夜刀=跑车，其余=战斗机）+ 睡眠特效掷骰
            // （按皮肤动作表：僵尸三选一，其他站睡）
            let skin = &skins::all()[s.scheme];
            self.anim.walk_alt = skin.walk_alt;
            self.anim.set_sleep_actions(skin.actions);
            // 自主模式：开关 + 活动矩形同步给引擎（矩形以 anim 为单一事实来源）
            self.engine.autonomy = s.autonomy;
            self.engine.auto_area = self.anim.roam_rect();
            // 多屏散步表：anim 的 eff 矩形集变化才下发（自主散步等权选屏跨屏走）
            let mons_rects = self.anim.monitors_eff_rects();
            if self.engine.auto_mons != mons_rects {
                self.engine.auto_mons = mons_rects;
            }
            if s.scheme != self.active {
                // scheme 变了（右键菜单/MCP config_set）：立即应用配色+外观
                let i = s.scheme;
                apply_scheme(&mut s, i);
                new_scheme = Some(i);
            }
            // scale 变了（滚轮/config_set/控制台）：同步渲染缩放并重设窗口尺寸。
            // （此前 Shared.scale 与 App.scale 两套存储从不同步——config_set 与
            //   滚轮缩放一直只改 state 值，画面不动）
            if (s.scale - self.scale).abs() > 1e-6 {
                self.scale = s.scale;
                new_scale = Some(s.scale);
            }
        }
        if let Some(sc) = new_scale {
            let _ = window.request_inner_size(LogicalSize::new(
                WIN_W * sc as f64,
                WIN_H * sc as f64 + bubble_room(),
            ));
        }
        if let Some(i) = new_scheme {
            self.active = i;
            for (j, item) in self.skin_items.iter().enumerate() {
                item.set_checked(j == i);
            }
        }

        // ---- 引擎命令通道（TCP / FFI） ----
        self.drain_lines();

        // ---- 动画与引擎时间线 ----
        self.anim.update(dt);
        // 外部持续态（时间线看不见的）：行走中/被拖拽/下落 → 自主模式让路
        self.engine.auto_ext_busy = matches!(
            self.anim.state,
            PetState::Walk | PetState::Drag | PetState::Fall
        );
        // 睡眠收场门控信号：是否睡着的定格 / 退场倒放是否进行中——
        // engine 据此等"真醒+棺材收场"才放行下一个指令
        self.engine.anim_sleeping = self.anim.state == PetState::Sleep;
        self.engine.tail_busy = self.anim.sleeping_tail();
        let effects = self.engine.update(dt);
        for e in effects {
            self.apply_effect(e);
        }

        let sz = window.inner_size();
        let (_sx, sy, _sw, sh_h) = self.screen;
        if self.anim.state == PetState::Fall && !self.dragging {
            self.anim.vy_win += FALL_G * dt;
            let dy = (self.anim.vy_win * dt * self.dpi as f32).round() as i32;
            let mut y = self.win_pos.y + dy;
            let bottom = sy + sh_h as i32;
            if y + sz.height as i32 >= bottom {
                y = bottom - sz.height as i32;
                self.anim.land_fall();
                self.play_sfx("land");
            }
            self.win_pos = PhysicalPosition::new(self.win_pos.x, y);
            window.set_outer_position(self.win_pos);
            let (lw, lh) = self.anim.view;
            self.anim.set_pos((
                self.win_pos.x as f32 / self.dpi as f32 + lw * 0.5,
                self.win_pos.y as f32 / self.dpi as f32 + lh + bubble_room() as f32,
            ));
        }

        // 自由移动：窗口跟随桌宠落地点
        self.sync_window(window);
        self.update_click_through(window);

        // ---- 状态摘要（低频刷新） ----
        self.status_ticker -= dt;
        if self.status_ticker <= 0.0 {
            self.status_ticker = 0.4;
            let name = match self.anim.state {
                PetState::Idle => "待机",
                PetState::Walk => "散步",
                PetState::Sleep => "睡觉",
                PetState::Drag => "被拎着",
                PetState::Hop => "跳跃",
                PetState::Fall => "下落",
            };
            let cur = self.engine.current_action();
            self.shared.lock().unwrap_or_else(|e| e.into_inner()).status = if cur == "-" {
                format!(
                    "{name} · 屏幕 ({:.0}, {:.0})",
                    self.anim.pos.0, self.anim.pos.1
                )
            } else {
                format!("{name} · {cur}")
            };
        }

        // ---- 渲染 ----
        // view 每帧对齐真实窗口尺寸：request_inner_size 的同步路径不派发
        // Resized 事件，只靠事件更新 anim.view 会停留在旧值——画面内容按
        // 旧视口裁剪（悬浮饰件被窗口顶切掉的实录）。
        {
            let (lw, lh) = self.logical_size(window);
            let want_h = lh - bubble_room() as f32;
            if (lw - self.anim.view.0).abs() > 0.5 || (want_h - self.anim.view.1).abs() > 0.5 {
                self.anim.set_view(lw, want_h);
            }
        }
        let colors = self.shared.lock().unwrap_or_else(|e| e.into_inner()).colors;
        let appearance = self
            .shared
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .appearance;
        let view = model::View {
            w: self.anim.view.0,
            h: self.anim.view.1,
            u: U * self.scale,
        };
        let skin = &skins::all()[self.shared.lock().unwrap_or_else(|e| e.into_inner()).scheme];
        let mut pose = self.anim.pose();
        pose.work_drop = skin.work_geo.0; // 坐深按皮肤几何注入
                                          // 表面高 = 宠物区 + 气泡上带：模型 NDC/影子/命中盒都以表面高映射——
                                          // 模型若按宠物区高（view.h）除会拉满全窗（人物 1.42× 纵向拉伸、
                                          // 头顶侵入气泡带、气泡看着「位置不对」）。加带前表面==宠物区，
                                          // 旧除法恰好正确；加带后所有网格 NDC 必须同用表面高。
        let surf_h = view.h + bubble_room() as f32;
        let verts = model::build(
            skin,
            &colors,
            &appearance,
            &pose,
            &model::View {
                w: view.w,
                h: surf_h,
                u: view.u,
            },
        );
        // 命中盒：当前帧人物顶点精确包络（逐帧跟随动画；道具一并计入）。
        // 悬停穿透与鼠标事件双保险共用（见 update_click_through / cursor_on_pet）
        // 坐标系换算在此一处：顶点 NDC 按 surf_h（窗高+气泡区）投影，
        // vertex_bounds 的 y 输出是"带系"（0=气泡区顶），减 bubble_room
        // 转成窗口内逻辑坐标（0=窗口顶）——消费端（穿透判定/鼠标双保险/
        // 遥测）直接按窗口系用，不各自换算。
        self.hit_box = model::vertex_bounds(
            &verts,
            &model::View {
                w: view.w,
                h: surf_h,
                u: view.u,
            },
        )
        .map(|(x0, y0, x1, y1)| {
            let band = bubble_room() as f32;
            (x0, y0 - band, x1, y1 - band)
        });

        // 影子：屏幕空间软椭圆（中心深、边缘淡），画在角色脚下
        let mut shadow_tverts: Vec<crate::gfx::TVertex> = Vec::new();
        {
            let sh = pose.shadow;
            // 跑车形态影子按车长加宽（20u 人影 → 34u 车影），min 钳制防越窗
            let wq = ((20.0 + 14.0 * model::car_amount(&pose)) * view.u * sh).min(view.w * 0.96);
            let hq = 7.0 * view.u * sh;
            let cx = view.w * 0.5;
            let cy_from_bottom = 6.0 + hq * 0.3;
            let nx = |x: f32| (x - view.w * 0.5) / (view.w * 0.5);
            let ny = |y: f32| y / surf_h * 2.0 - 1.0;
            let a = (0.4 * sh).clamp(0.0, 0.5);
            let col = [0.0f32, 0.0, 0.0, a];
            let (p00, p10, p01, p11) = (
                [nx(cx - wq / 2.0), ny(cy_from_bottom - hq / 2.0), 0.0, 1.0],
                [nx(cx + wq / 2.0), ny(cy_from_bottom - hq / 2.0), 0.0, 1.0],
                [nx(cx - wq / 2.0), ny(cy_from_bottom + hq / 2.0), 0.0, 1.0],
                [nx(cx + wq / 2.0), ny(cy_from_bottom + hq / 2.0), 0.0, 1.0],
            );
            for (v, uv) in [
                (p00, [0.0f32, 1.0]),
                (p10, [1.0, 1.0]),
                (p01, [0.0, 0.0]),
                (p01, [0.0, 0.0]),
                (p10, [1.0, 1.0]),
                (p11, [1.0, 0.0]),
            ] {
                shadow_tverts.push(crate::gfx::TVertex { pos: v, col, uv });
            }
        }
        // 气泡顶点（先更新纹理，再生成顶点）
        let bubble_snap = self.anim.bubble().map(|b| (b.text.clone(), b.t, b.dur));
        if let Some((text, _, _)) = &bubble_snap {
            let key = (text.clone(), self.dpi);
            if self.last_bubble_key.as_ref() != Some(&key) {
                match &mut self.bubble_renderer {
                    Some(r) => {
                        let dpi = self.dpi as f32;
                        // 气泡可用高 = 上带 − 头顶间隙（BUBBLE_LINES 行封顶，
                        // 尾巴伸向 head_top；不进宠物区盖脸）。桌宠贴屏幕顶时
                        // 上带伸出屏外，按屏内部分收窄（行数截断交给 compose）
                        let band = bubble_room() as f32 + (self.win_pos.y as f32 / dpi).min(0.0);
                        let max_h = (band - BUBBLE_GAP).max(crate::bubble::band_room(1));
                        let (px, w, h) = r.compose(text, (view.w * 0.96) as u32, max_h as u32, dpi);
                        if let Some(g) = self.gfx.as_mut() {
                            g.set_bubble_texture(&px, w, h);
                        }
                        self.bubble_size = (w as f32 / dpi, h as f32 / dpi);
                        crate::log::info(&format!(
                            "[diag] bubble compose {}x{} max_h={}",
                            w, h, max_h as u32
                        ));
                    }
                    None => crate::log::warn("[diag] 气泡激活但 bubble_renderer=None"),
                }
                self.last_bubble_key = Some(key);
            }
        }
        let mut tverts: Vec<crate::gfx::TVertex> = Vec::new();
        if let Some((_, b_t, b_dur)) = &bubble_snap {
            let bw = self.bubble_size.0;
            let bh = self.bubble_size.1;
            if bw > 1.0 {
                let (w, h) = self.anim.view;
                let surf_h = h + bubble_room() as f32;
                let head_top = 6.0 + (PET_H + 0.5) * view.u + BUBBLE_GAP;
                let cx = w * 0.5;
                let mut x0 = cx - bw / 2.0;
                let mut x1 = cx + bw / 2.0;
                if x0 < 4.0 {
                    x1 += 4.0 - x0;
                    x0 = 4.0;
                }
                if x1 > w - 4.0 {
                    let d = x1 - (w - 4.0);
                    x1 = w - 4.0;
                    x0 -= d;
                }
                let y0 = head_top; // 从底边算
                                   // 永不压扁：气泡按原尺寸完整放置（空间由上带 + compose 行数
                                   // 截断保证；旧 min(h-1.0) 钳窗顶会把 uv 0..1 压成扁片）
                let y1 = (y0 + bh).min(surf_h - 1.0);
                let nx = |x: f32| (x - w * 0.5) / (w * 0.5);
                let ny = |y: f32| y / surf_h * 2.0 - 1.0;
                let a =
                    ((*b_t / 0.15).min(1.0) * ((*b_dur - *b_t) / 0.25).min(1.0)).clamp(0.0, 1.0);
                let col = [a, a, a, a];
                let (p00, p10, p01, p11) = (
                    [nx(x0), ny(y0), 0.0, 1.0],
                    [nx(x1), ny(y0), 0.0, 1.0],
                    [nx(x0), ny(y1), 0.0, 1.0],
                    [nx(x1), ny(y1), 0.0, 1.0],
                );
                for (v, uv) in [
                    (p00, [0.0, 1.0]),
                    (p10, [1.0, 1.0]),
                    (p01, [0.0, 0.0]),
                    (p01, [0.0, 0.0]),
                    (p10, [1.0, 1.0]),
                    (p11, [1.0, 0.0]),
                ] {
                    tverts.push(crate::gfx::TVertex { pos: v, col, uv });
                }
            }
        }

        if let Some(g) = &mut self.gfx {
            g.render(&verts, &shadow_tverts, &tverts);
        }
    }

    /// 枚举全部显示器（逻辑矩形 = 物理/各自缩放，与 anim.pos 同一全局参照）
    fn enum_mons(window: &Window) -> Vec<MonCache> {
        window
            .available_monitors()
            .map(|m| {
                let p = m.position();
                let s = m.size();
                let scale = m.scale_factor();
                MonCache {
                    rect: (
                        p.x as f32 / scale as f32,
                        p.y as f32 / scale as f32,
                        s.width as f32 / scale as f32,
                        s.height as f32 / scale as f32,
                    ),
                    phys: (p.x, p.y, s.width, s.height),
                    scale,
                }
            })
            .collect()
    }

    /// 重建显示器缓存并注入 anim（启动/拖拽松手/轮询发现插拔时调用）
    fn refresh_mons(&mut self, window: &Window) {
        self.mons = Self::enum_mons(window);
        self.anim
            .set_monitors(self.mons.iter().map(|m| m.rect).collect());
    }

    /// 归属/几何收敛——**唯一写 self.dpi/self.screen/anim.mon_origin 的路径**：
    /// 窗口中心物理命中缓存显示器；未中（正穿越 mixed-DPI 逻辑间隙）按 anim
    /// 逻辑坐标取最近屏。scale 变化先 rebasis 保物理连续（中心物理 = pos·dpi），
    /// clamp=true 才把 pos 钳回该屏（拖拽松手/拔屏恢复；漫游行走中不钳）。
    fn sync_monitor_geom(&mut self, window: &Window, clamp: bool) {
        if self.mons.is_empty() {
            return; // 枚举空（异常）：保持现状，等下轮
        }
        let sz = window.inner_size();
        let wx = self.win_pos.x as f64 + sz.width as f64 / 2.0;
        // 归属中心锚宠物区中心（窗口含气泡上带，几何中心会随上带上移）
        let wy = self.win_pos.y as f64 + (sz.height as f64 + bubble_room() * self.dpi) / 2.0;
        let hit_idx = self.mons.iter().position(|m| {
            let (mx, my, mw, mh) = m.phys;
            wx >= mx as f64
                && wx < (mx + mw as i32) as f64
                && wy >= my as f64
                && wy < (my + mh as i32) as f64
        });
        let idx = match hit_idx {
            Some(i) => i,
            None => {
                // 未命中：按逻辑坐标点到矩形距离取最近屏
                let (px, py) = self.anim.pos;
                let dist_sq = |r: (f32, f32, f32, f32)| -> f32 {
                    let dx = if px < r.0 {
                        r.0 - px
                    } else if px > r.0 + r.2 {
                        px - (r.0 + r.2)
                    } else {
                        0.0
                    };
                    let dy = if py < r.1 {
                        r.1 - py
                    } else if py > r.1 + r.3 {
                        py - (r.1 + r.3)
                    } else {
                        0.0
                    };
                    dx * dx + dy * dy
                };
                (0..self.mons.len())
                    .min_by(|&a, &b| {
                        dist_sq(self.mons[a].rect)
                            .partial_cmp(&dist_sq(self.mons[b].rect))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .expect("mons 非空已在函数头挡掉")
            }
        };
        let m = self.mons[idx];
        if (self.dpi - m.scale).abs() > 1e-6 && !self.dragging && self.anim.state != PetState::Fall
        {
            self.anim.rebasis(self.dpi, m.scale);
        }
        self.dpi = m.scale;
        self.screen = m.phys;
        self.anim
            .set_monitor(m.rect.0, m.rect.1, m.rect.2, m.rect.3);
        let (lw, lh) = self.logical_size(window);
        // view=宠物区（全窗逻辑高 − 气泡上带）：漏减 room 会让本 tick 灌入全窗高、
        // 下帧对齐块改回宠物区，sync_window 按两态各挪一次窗 → 每 tick 上下闪
        self.anim.set_view(lw, lh - bubble_room() as f32); // DPI 变了窗口逻辑尺寸跟着变（先于钳制）
        if clamp {
            self.anim.clamp_to_monitor();
        }
    }

    /// 帧轮询显示器（插拔/DPI 变化/位置越界自愈）：
    /// - 枚举变化 → 重注入 anim + 拔屏吸附最近屏 + 归属收敛；
    /// - 窗口中心连续 ≥2 次未命中任何屏且 Idle → 钳回最近屏（去抖：物理未
    ///   覆盖条带穿越/投影切换抖动会产生单次误报，不钳）。
    ///
    /// 按状态时间节流（Walk 150ms 跟脚/其余 500ms）；挂载在 stopped 早退之后——
    /// DLL 暂停态窗口移 -30000，走不到这里。
    fn poll_monitor(&mut self, window: &Window) {
        if self.dragging || self.anim.state == PetState::Fall {
            return;
        }
        let now = Instant::now();
        let period = if self.anim.state == PetState::Walk {
            150
        } else {
            500
        };
        if self
            .last_poll
            .map(|t| now.duration_since(t).as_millis() < period)
            .unwrap_or(false)
        {
            return;
        }
        self.last_poll = Some(now);

        // 插拔/DPI 变化检测：物理矩形或缩放变了才算变（位置无关）
        let new_mons = Self::enum_mons(window);
        let changed = new_mons.len() != self.mons.len()
            || new_mons
                .iter()
                .zip(&self.mons)
                .any(|(a, b)| a.phys != b.phys || (a.scale - b.scale).abs() > 1e-9);
        if changed {
            self.mons = new_mons;
            self.anim
                .set_monitors(self.mons.iter().map(|m| m.rect).collect());
            // 原位置可能悬空（屏被拔）：立即吸附最近存活屏
            self.anim.clamp_to_nearest_monitor();
        }
        self.sync_monitor_geom(window, false);

        // 中心命中去抖：连续未命中才判真拔屏（Idle 才钳——Walk 中只计数）
        let sz = window.inner_size();
        let wx = self.win_pos.x as f64 + sz.width as f64 / 2.0;
        // 归属中心锚宠物区中心（窗口含气泡上带，几何中心会随上带上移）
        let wy = self.win_pos.y as f64 + (sz.height as f64 + bubble_room() * self.dpi) / 2.0;
        let hit = self.mons.iter().any(|m| {
            let (mx, my, mw, mh) = m.phys;
            wx >= mx as f64
                && wx < (mx + mw as i32) as f64
                && wy >= my as f64
                && wy < (my + mh as i32) as f64
        });
        if hit {
            self.miss_streak = 0;
        } else {
            self.miss_streak += 1;
            if self.miss_streak >= 2 && self.anim.state == PetState::Idle {
                self.miss_streak = 0;
                self.anim.clamp_to_nearest_monitor();
                self.sync_monitor_geom(window, true);
            }
        }
    }

    fn sync_window(&mut self, window: &Window) {
        if self.dragging || self.anim.state == PetState::Fall {
            return;
        }
        let (lw, lh) = self.anim.view;
        let want = PhysicalPosition::new(
            ((self.anim.pos.0 - lw * 0.5) * self.dpi as f32).round() as i32,
            ((self.anim.pos.1 - lh - bubble_room() as f32) * self.dpi as f32).round() as i32,
        );
        if want != self.win_pos {
            self.win_pos = want;
            window.set_outer_position(want);
        }
    }
}

#[cfg(test)]
mod tests;
