//! DLL 导出面（cdylib）：第三方宿主（或 AI Agent）加载后通过 C ABI 驱动桌宠。
//!
//! 导出：
//!   pet_abi_version() -> u32                // ABI 版本握手（宿主装载器校验）
//!   pet_start(config_json 或 NULL) -> bool   // 启动宿主（内部线程），幂等
//!   pet_command(json) -> resp*               // 下发 JSON 命令（引擎协议）
//!   pet_is_running() -> bool
//!   pet_stop()                               // 关闭桌宠
//!   pet_free_string(resp*)                   // 释放响应字符串
//!
//! 对话框不是导出面的一部分：它是桌宠宿主线程事件循环上的第二个窗口
//! （`chatwin.rs`），由双击/菜单的期望位驱动——v1 的 `pet_chat_start`
//! 导出（宿主 spawn 对话框子进程）已随子进程形态退役。
//!
//! 用法（Python ctypes 示例）：
//! ```python
//! import ctypes
//! lib = ctypes.CDLL("desktop_pet.dll")
//! lib.pet_start.argtypes = [ctypes.c_char_p]; lib.pet_start.restype = ctypes.c_bool
//! lib.pet_command.argtypes = [ctypes.c_char_p]; lib.pet_command.restype = ctypes.c_void_p
//! lib.pet_free_string.argtypes = [ctypes.c_void_p]
//! lib.pet_start(None)
//! p = lib.pet_command(b'{"action":"say","text":"你好"}')
//! lib.pet_free_string(p)
//! ```
//! 注意：restype 必须是 c_void_p（c_char_p 会导致堆损坏延迟崩溃）。
//!
//! 装载形态（2026-12-25 单 dll 融合）：NemesisBot 托管形态下 nemesisbot pet
//! 进程装载的是插件壳 `plugin_desktoppet.dll`——本模块的六导出经壳
//! `shell/src/lib.rs` 的 `#[used]` 锚表静态并入壳 cdylib（锚表承重：链接器对
//! 没被拉进链接的导出静默丢弃），在场性由壳 `tests/export_surface.rs` 钉死。
//! 本 crate 自身的 cdylib 产物 `desktop_pet.dll` 只服务上面这种独立直载。
//! ⚠ 增删/更名导出 = ABI 变更：bump [`PET_ABI_VERSION`] + 同步壳锚表与
//!   nemesisbot `pet_worker.rs` 握手消费点。

use std::ffi::{c_char, CStr, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

use crate::server::{LineReq, Shared};

static LINES: Mutex<Option<Sender<LineReq>>> = Mutex::new(None);
static SHARED: Mutex<Option<Arc<Mutex<Shared>>>> = Mutex::new(None);
static STARTED: AtomicBool = AtomicBool::new(false);
/// dll 宿主形态（pet_start 进来）标记：server::spawn 据此跳过控制台呼出器
/// 装配——宿主进程（nemesisbot pet 形态）不带 `--console` 短路径，菜单/热键
/// 呼出控制台拉不起来，诚实缺席（exe 托管形态照旧装配，不受影响）。
static DLL_HOST: AtomicBool = AtomicBool::new(false);

/// 是否处于 dll 宿主形态（server::spawn 控制台呼出器装配判定用）
pub(crate) fn dll_host() -> bool {
    DLL_HOST.load(Ordering::Relaxed)
}

/// C ABI 版本（宿主装载器握手用；不随 crate 版本漂移——ABI 面变更时手动
/// bump。与 resources/roaming 装载器家族同款「手工 ABI 常量 + 精确匹配」纪律）。
/// - v1：含 `pet_chat_start`（对话框子进程入口）
/// - v2：`pet_chat_start` 退役（对话框收编桌宠进程内，2026-12-22）——导出集
///   变了就是 ABI 变了：握手期精确匹配把「新宿主 + 旧 dll」挡在启动前
///   （旧 dll 呼出对话框时仍 spawn `nemesisbot --chat` 子进程，而新宿主已无
///   此臂——用到时才炸不如起不来）
pub const PET_ABI_VERSION: u32 = 2;

/// ABI 版本握手导出：宿主装载器在调 `pet_start` 前校验，不符诚实拒绝
/// （desktop_pet.dll 与 nemesisbot 版本错配防线，2026-12-21 进程形态重构批）。
#[no_mangle]
pub extern "C" fn pet_abi_version() -> u32 {
    PET_ABI_VERSION
}

/// 每次宿主启动时重装通道（支持 stop -> start 反复启停）
pub(crate) fn install_channels(lines: Sender<LineReq>, shared: Arc<Mutex<Shared>>) -> bool {
    *LINES.lock().unwrap_or_else(|e| e.into_inner()) = Some(lines);
    *SHARED.lock().unwrap_or_else(|e| e.into_inner()) = Some(shared);
    true
}

/// 取当前命令发送端（宿主未运行时返回 None）
fn current_lines() -> Option<Sender<LineReq>> {
    LINES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

unsafe fn cstr<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    CStr::from_ptr(p).to_str().ok()
}

/// 启动宿主（内部线程）。config_json 可选：
/// `{"mcp": "host:port" | "off"}` 覆盖 MCP 监听；
/// `"managed": true` 托管形态（壳拉起的 nemesisbot pet 形态用——监督者租约
/// 生死绑定 + 单实例互斥不强杀；2026-12-21 形态重构后这是托管唯一入口，
/// 旧 desktop-pet.exe `--managed` 启动参数已退役删除）。
/// 幂等：已启动时直接返回 true。
///
/// # Safety
/// `config_json` 必须是合法的以 NUL 结尾的 UTF-8 C 字符串（或 NULL）。
#[no_mangle]
pub unsafe extern "C" fn pet_start(config_json: *const c_char) -> bool {
    let mut mcp_addr: Option<String> = None;
    DLL_HOST.store(true, Ordering::Relaxed);
    if let Some(json) = cstr(config_json) {
        if !json.trim().is_empty() {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(json) {
                if let Some(m) = v.get("mcp").and_then(|x| x.as_str()) {
                    mcp_addr = Some(m.to_string());
                }
                if v.get("managed").and_then(|x| x.as_bool()) == Some(true) {
                    crate::managed::mark_managed();
                }
            }
        }
    }
    if STARTED.load(Ordering::Relaxed) {
        // 已在运行：恢复显示（pet_stop 的逆操作）
        if let Some(sh) = SHARED.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            sh.lock().unwrap_or_else(|e| e.into_inner()).stopped = false;
        }
        return true;
    }
    STARTED.store(true, Ordering::Relaxed);
    let handle = std::thread::Builder::new()
        .name("pet-host".into())
        .spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::run_host(false, mcp_addr); // DLL 模式：不自动拉起控制台进程
            }));
            if let Err(p) = r {
                let msg = p
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| p.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".into());
                eprintln!("[pet-host] panic: {msg}");
            }
            STARTED.store(false, Ordering::Relaxed);
        });
    if handle.is_err() {
        STARTED.store(false, Ordering::Relaxed);
        return false;
    }
    // 等待命令通道就绪（最多 5 秒）
    for _ in 0..500 {
        if current_lines().is_some() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    true
}

/// 下发 JSON 命令（动作引擎协议），返回 JSON 响应（pet_free_string 释放）。
///
/// # Safety
/// `json` 必须是合法的以 NUL 结尾的 UTF-8 C 字符串。
#[no_mangle]
pub unsafe extern "C" fn pet_command(json: *const c_char) -> *mut c_char {
    let resp = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(line) = cstr(json) else {
            return r#"{"ok":false,"err":"json 为空"}"#.to_string();
        };
        let Some(tx) = current_lines() else {
            return r#"{"ok":false,"err":"未启动"}"#.to_string();
        };
        let (resp_tx, resp_rx) = std::sync::mpsc::channel();
        if tx.send(LineReq(line.to_string(), resp_tx)).is_err() {
            return r#"{"ok":false,"err":"宿主离线"}"#.to_string();
        }
        resp_rx
            .recv_timeout(std::time::Duration::from_secs(2))
            .unwrap_or_else(|_| r#"{"ok":false,"err":"timeout"}"#.into())
    }))
    .unwrap_or_else(|_| r#"{"ok":false,"err":"panic"}"#.to_string());
    CString::new(resp).unwrap().into_raw()
}

/// 宿主是否在运行。
#[no_mangle]
pub extern "C" fn pet_is_running() -> bool {
    STARTED.load(Ordering::Relaxed) && current_lines().is_some()
}

/// 停止/隐藏桌宠（winit 一进程一循环：循环常驻，停止 = 暂停并移出屏幕；
/// 再次 pet_start 恢复显示。幂等。）
#[no_mangle]
pub extern "C" fn pet_stop() {
    if let Some(tx) = current_lines() {
        let (resp_tx, resp_rx) = std::sync::mpsc::channel();
        if tx
            .send(LineReq("{\"action\":\"stop\"}".into(), resp_tx))
            .is_ok()
        {
            let _ = resp_rx.recv_timeout(std::time::Duration::from_millis(300));
        }
        if let Some(sh) = SHARED.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            sh.lock().unwrap_or_else(|e| e.into_inner()).stopped = true;
        }
    }
}

/// 释放本 DLL 返回的字符串。
///
/// # Safety
/// `p` 必须是本 DLL 返回的指针，且只能释放一次。
#[no_mangle]
pub unsafe extern "C" fn pet_free_string(p: *mut c_char) {
    if !p.is_null() {
        drop(CString::from_raw(p));
    }
}
