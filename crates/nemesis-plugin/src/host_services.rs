//! Host services vtable — host 导出给 plugin 的通用能力接口。
//!
//! 这是 vtable 的**唯一权威定义**。Standalone plugin 通过复制此文件保持同步
//! （与 C header 模式相同）。
//!
//! 所有函数指针用 `Option` 包裹：
//! - `Some(fn)` = host 实现了此功能
//! - `None` = host 不支持（plugin 不应调用）
//!
//! 向前兼容：新函数追加在结构体末尾，旧字段位置不变。
//! Plugin 通过检查 `Option` 是否为 `None` 判断功能可用性。

use std::ffi::CStr;
use std::os::raw::{c_char, c_void};
use std::path::Path;
use std::sync::OnceLock;

use crate::ffi_barrier::barrier;

/// Host services vtable — host 导出给 plugin 的通用能力接口。
#[repr(C)]
pub struct HostServices {
    // ---- 版本 ----
    /// vtable 结构版本号，每新增一批函数 +1。
    /// Plugin 可检查此值判断 host 的新功能支持程度。
    pub version: u32,

    // ---- 日志 ----
    /// 通过 host 的 tracing 系统输出日志。
    /// level: 0=trace, 1=debug, 2=info, 3=warn, 4=error
    /// tag: 组件名 (如 "plugin-onnx")
    /// msg: 日志内容
    pub log: Option<extern "C" fn(level: i32, tag: *const c_char, msg: *const c_char)>,

    // ---- 路径解析 ----
    /// 获取 bot 的 workspace 根目录路径，写入 buf。
    /// 返回写入字节数（不含 \\0），负数为错误码。
    pub get_workspace_dir: Option<extern "C" fn(buf: *mut c_char, buf_len: usize) -> i32>,

    /// 获取 plugin 专属数据目录路径 (如 workspace/plugins/plugin-onnx/)。
    /// host 保证目录存在（自动创建）。
    /// 返回写入字节数（不含 \\0），负数为错误码。
    pub get_plugin_data_dir:
        Option<extern "C" fn(plugin_name: *const c_char, buf: *mut c_char, buf_len: usize) -> i32>,

    /// 获取 plugin 专属配置目录路径 (如 workspace/config/plugins/)。
    /// 返回写入字节数（不含 \\0），负数为错误码。
    pub get_plugin_config_dir: Option<extern "C" fn(buf: *mut c_char, buf_len: usize) -> i32>,

    // ---- 文件操作 ----
    /// 检查文件是否存在。1=存在, 0=不存在, 负数=错误。
    pub file_exists: Option<extern "C" fn(path: *const c_char) -> i32>,

    /// 获取文件大小（字节）。-1=文件不存在或错误。
    pub file_size: Option<extern "C" fn(path: *const c_char) -> i64>,

    /// 同步下载文件。host 负责重试、重定向、代理。
    /// 返回 0=成功, 负数=错误。
    pub download_file: Option<extern "C" fn(url: *const c_char, dest_path: *const c_char) -> i32>,

    // ---- 内存管理 ----
    /// 释放 host 分配的字符串内存。
    pub free_string: Option<extern "C" fn(ptr: *mut c_char)>,

    // ---- 图像解码 ----
    /// 解码 PNG 数据为 RGBA 像素。
    /// png_data/png_len: 输入 PNG 字节
    /// out_rgba: 输出缓冲区（调用者分配），写入 RGBA 数据
    /// out_rgba_len: 输出缓冲区大小（字节）
    /// out_width/out_height: 写入图像尺寸
    /// 返回: 0=成功, 负数=错误（-1=参数无效, -2=解码失败, -3=缓冲区不足）
    pub decode_png: Option<
        extern "C" fn(
            png_data: *const u8,
            png_len: usize,
            out_rgba: *mut u8,
            out_rgba_len: usize,
            out_width: *mut u32,
            out_height: *mut u32,
        ) -> i32,
    >,
}

// ---------------------------------------------------------------------------
// Host-side implementation
// ---------------------------------------------------------------------------

/// 当前 vtable 版本。每新增一批函数 +1。
pub const HOST_SERVICES_VERSION: u32 = 2;

/// barrier 兜底返回码（-9）：回调体内部 panic。负数=错误，与各回调既有
/// 错误码词汇（-1/-2/-3）不冲突。
const HOST_E_PANIC: i32 = -9;

// Static storage for path pointers (process-lifetime, set once)
// Wrap raw pointer in a Send+Sync newtype for static storage.
struct StaticPtr(*mut c_char);
unsafe impl Send for StaticPtr {}
unsafe impl Sync for StaticPtr {}

static WORKSPACE_DIR_PTR: OnceLock<StaticPtr> = OnceLock::new();
static CONFIG_DIR_PTR: OnceLock<StaticPtr> = OnceLock::new();

/// Build a `HostServices` vtable for the given workspace directory.
///
/// Stores the workspace and config paths in process-lifetime statics
/// and returns function pointers that read from them.
pub fn build_host_services(workspace_dir: &Path) -> HostServices {
    // Store workspace dir (leaked CString — valid for process lifetime)
    // Lossy conversion (BUG-20261125-014 family): a workspace path with
    // unpaired surrogates must degrade to U+FFFD (downstream FS ops fail
    // honestly) rather than panic the executor child process.
    let ws_cstring = std::ffi::CString::new(workspace_dir.to_string_lossy().into_owned())
        .expect("no null bytes in workspace path");
    let _ = WORKSPACE_DIR_PTR.set(StaticPtr(ws_cstring.into_raw()));

    // Store config dir: workspace/config/plugins/
    let config_dir = workspace_dir.join("config").join("plugins");
    let config_cstring = std::ffi::CString::new(config_dir.to_string_lossy().into_owned())
        .expect("no null bytes in config path");
    let _ = CONFIG_DIR_PTR.set(StaticPtr(config_cstring.into_raw()));

    HostServices {
        version: HOST_SERVICES_VERSION,
        log: Some(host_log),
        get_workspace_dir: Some(host_get_workspace_dir),
        get_plugin_data_dir: Some(host_get_plugin_data_dir),
        get_plugin_config_dir: Some(host_get_plugin_config_dir),
        file_exists: Some(host_file_exists),
        file_size: Some(host_file_size),
        download_file: Some(host_download_file),
        free_string: Some(host_free_string),
        decode_png: None, // caller must set if available
    }
}

// ---- Log implementation ----

extern "C" fn host_log(level: i32, tag: *const c_char, msg: *const c_char) {
    barrier("host_log", || {
        if tag.is_null() || msg.is_null() {
            return;
        }
        let tag = unsafe { CStr::from_ptr(tag) }.to_string_lossy();
        let msg = unsafe { CStr::from_ptr(msg) }.to_string_lossy();
        match level {
            0 => tracing::trace!(tag = %tag, "{}", msg),
            1 => tracing::debug!(tag = %tag, "{}", msg),
            2 => tracing::info!(tag = %tag, "{}", msg),
            3 => tracing::warn!(tag = %tag, "{}", msg),
            _ => tracing::error!(tag = %tag, "{}", msg),
        }
    });
}

// ---- Path implementations ----

extern "C" fn host_get_workspace_dir(buf: *mut c_char, buf_len: usize) -> i32 {
    barrier("host_get_workspace_dir", || {
        let ptr = WORKSPACE_DIR_PTR
            .get()
            .map(|s| s.0)
            .unwrap_or(std::ptr::null_mut());
        write_cstr_to_buf(ptr, buf, buf_len)
    })
    .unwrap_or(HOST_E_PANIC)
}

extern "C" fn host_get_plugin_config_dir(buf: *mut c_char, buf_len: usize) -> i32 {
    barrier("host_get_plugin_config_dir", || {
        let ptr = CONFIG_DIR_PTR
            .get()
            .map(|s| s.0)
            .unwrap_or(std::ptr::null_mut());
        write_cstr_to_buf(ptr, buf, buf_len)
    })
    .unwrap_or(HOST_E_PANIC)
}

extern "C" fn host_get_plugin_data_dir(
    plugin_name: *const c_char,
    buf: *mut c_char,
    buf_len: usize,
) -> i32 {
    if plugin_name.is_null() || buf.is_null() {
        return -1;
    }
    barrier("host_get_plugin_data_dir", || {
        let plugin = unsafe { CStr::from_ptr(plugin_name) }.to_string_lossy();
        let ws_ptr = WORKSPACE_DIR_PTR
            .get()
            .map(|s| s.0)
            .unwrap_or(std::ptr::null_mut());
        let ws = if ws_ptr.is_null() {
            return -2;
        } else {
            unsafe { CStr::from_ptr(ws_ptr) }
                .to_string_lossy()
                .to_string()
        };

        let data_dir = Path::new(&*ws).join("plugins").join(&*plugin);
        let _ = std::fs::create_dir_all(&data_dir);

        let cstr = match std::ffi::CString::new(data_dir.to_str().unwrap_or("")) {
            Ok(c) => c,
            Err(_) => return -3,
        };
        write_cstr_to_buf(cstr.as_ptr(), buf, buf_len)
    })
    .unwrap_or(HOST_E_PANIC)
}

// ---- File operations ----

extern "C" fn host_file_exists(path: *const c_char) -> i32 {
    if path.is_null() {
        return -1;
    }
    barrier("host_file_exists", || {
        let p = unsafe { CStr::from_ptr(path) }.to_string_lossy();
        if Path::new(&*p).exists() { 1 } else { 0 }
    })
    .unwrap_or(HOST_E_PANIC)
}

extern "C" fn host_file_size(path: *const c_char) -> i64 {
    if path.is_null() {
        return -1;
    }
    barrier("host_file_size", || {
        let p = unsafe { CStr::from_ptr(path) }.to_string_lossy();
        match std::fs::metadata(&*p) {
            Ok(meta) => meta.len() as i64,
            Err(_) => -1,
        }
    })
    .unwrap_or(HOST_E_PANIC as i64)
}

/// 插件 host 下载硬上限（BUG-20261119-183）：此前走无帽 `download_file`
/// （u64::MAX = 全量缓冲进内存再落盘），恶意/失控 URL 可把任意大响应灌进
/// gateway 内存。2GiB 对齐 embedding 模型下载帽（nemesis-memory
/// `MAX_MODEL_DOWNLOAD_BYTES`——同 workload 同类路径，家族口径一致）。
const PLUGIN_DOWNLOAD_MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

extern "C" fn host_download_file(url: *const c_char, dest_path: *const c_char) -> i32 {
    if url.is_null() || dest_path.is_null() {
        return -1;
    }
    barrier("host_download_file", || {
        let url_str = unsafe { CStr::from_ptr(url) }.to_string_lossy();
        let dest_str = unsafe { CStr::from_ptr(dest_path) }.to_string_lossy();
        host_download_file_impl(&url_str, &dest_str, PLUGIN_DOWNLOAD_MAX_BYTES)
    })
    .unwrap_or(HOST_E_PANIC)
}

/// 实现体（测试缝：max_bytes 显式传入，测试用小帽实跑帽闸）。
/// 走 [`nemesis_http_pool::pool::ConnectionPool::download_file_capped`]：
/// Content-Length 预检 + 分块累积硬上限双闸。
fn host_download_file_impl(url: &str, dest_path: &str, max_bytes: u64) -> i32 {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => return -2,
    };

    let pool = nemesis_http_pool::pool::shared_pool();
    match rt.block_on(pool.download_file_capped(url, dest_path, max_bytes)) {
        Ok(()) => 0,
        Err(_) => -3,
    }
}

extern "C" fn host_free_string(ptr: *mut c_char) {
    if ptr.is_null() {
        return;
    }
    // BUG-20261211-005：体本身无 panic 路径，屏障按「每个 shim catch_unwind」
    // 纪律统一接线（void 回调——panic 吞掉后不穿插件帧）。
    barrier("host_free_string", || unsafe {
        let _ = std::ffi::CString::from_raw(ptr);
    });
}

// ---- Helpers ----

/// Write a C string (src) into a caller-provided buffer (buf of buf_len bytes).
/// Returns the number of bytes written (excluding null terminator), or negative on error.
fn write_cstr_to_buf(src: *const c_char, buf: *mut c_char, buf_len: usize) -> i32 {
    // src null 必须在此拦截——OnceLock 未 set 时
    // host_get_workspace_dir / host_get_plugin_config_dir 会传 null 进来；
    // libc_strlen 的 null→0 守卫反而把 0 长度放行到 copy_nonoverlapping，
    // 从空指针读 1 字节 = UB。同文件 host_get_plugin_data_dir 对 ws 指针
    // 有 null 检查，守卫统一收敛在漏斗单点。
    if src.is_null() || buf.is_null() || buf_len == 0 {
        return -1;
    }
    let src_len = unsafe { libc_strlen(src) };
    if src_len + 1 > buf_len {
        return -(src_len as i32 + 1);
    }
    unsafe {
        std::ptr::copy_nonoverlapping(src as *const u8, buf as *mut u8, src_len + 1);
    }
    src_len as i32
}

/// Calculate the length of a C string (like libc strlen).
unsafe fn libc_strlen(ptr: *const c_char) -> usize {
    if ptr.is_null() {
        return 0;
    }
    let mut len = 0usize;
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
    }
    len
}

// ---------------------------------------------------------------------------
// Tray callbacks — plugin-ui → nemesis-desktop 的事件通知
// ---------------------------------------------------------------------------

/// Tray 菜单点击回调表。
///
/// 定义在 nemesis-plugin（权威位置），plugin-ui 保持副本同步。
/// plugin-ui 在用户点击菜单项时调用 `on_menu_click`，
/// nemesis-desktop 解释 menu_id 并执行对应业务逻辑。
#[repr(C)]
pub struct TrayCallbacks {
    /// 由 nemesis-desktop 分配的回调上下文指针。
    /// 传给 on_menu_click 的第一个参数。plugin-ui 不解释此值。
    pub user_data: *mut c_void,
    /// 菜单点击回调。menu_id 是 UTF-8 C 字符串，如 "start"、"quit"。
    /// 含义由 nemesis-desktop 定义，plugin-ui 不参与。
    ///
    /// **生命周期约束**：menu_id 指针只在回调期间有效。
    /// 调用方拥有该内存，回调内不得调用 CString::from_raw 接管所有权。
    pub on_menu_click: extern "C" fn(user_data: *mut c_void, menu_id: *const c_char),
}

// user_data 指向的 Callbacks 结构体所有字段都是 Send + Sync。
// on_menu_click 是函数指针，天生 Send + Sync。
unsafe impl Send for TrayCallbacks {}
unsafe impl Sync for TrayCallbacks {}
impl Copy for TrayCallbacks {}
impl Clone for TrayCallbacks {
    fn clone(&self) -> Self {
        *self
    }
}

#[cfg(test)]
mod tests;
