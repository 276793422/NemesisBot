//! 集成测试共享件：确保 cdylib/执行体已构建，经 libloading 装载真实 DLL，
//! 自声明与宿主完全一致的 repr(C) vtable 副本（副本字节漂移即 ABI 回归）。

#![allow(dead_code)]

use std::ffi::c_char;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

/// 嵌套 workspace 根（plugins/plugin-desktoppet）。
pub fn ws_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("shell 目录必有父级")
        .to_path_buf()
}

pub fn dll_file_name() -> &'static str {
    if cfg!(windows) {
        "plugin_desktoppet.dll"
    } else if cfg!(target_os = "macos") {
        "libplugin_desktoppet.dylib"
    } else {
        "libplugin_desktoppet.so"
    }
}

pub fn target_dir() -> PathBuf {
    std::env::var("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| ws_root().join("target"))
}

/// 测试二进制自身的 cargo profile 目录名：`cargo test` = debug，
/// `cargo test --release` = release（release 下 debug_assertions 关）。
pub fn test_profile() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    }
}

/// 嵌套 cargo 构建（同 target 目录，增量极快）。profile 跟随测试二进制自身：
/// 测试与被测 DLL 必须同 profile——`cargo test --release` 时构建并装载
/// release DLL，验的就是出货 profile（thin LTO 下的导出面与 debug 不是
/// 一回事；CI 以 `--release` 跑本套测试）。此前恒建 debug：release 测试
/// 装的是 debug DLL，出货形态从未被验过，release job 里还多一次全量
/// debug 构建（2026-12-25 复查修）。
fn nested_build(crate_name: &str) {
    let mut cargo = Command::new("cargo");
    cargo.args(["build", "-p", crate_name]);
    if test_profile() == "release" {
        cargo.arg("--release");
    }
    let status = cargo
        .current_dir(ws_root())
        .status()
        .expect("嵌套 cargo 启动");
    assert!(status.success(), "嵌套构建 {crate_name} 失败");
}

/// 确保壳 cdylib 已构建并返回其路径（测试二进制与 DLL 是不同产物，
/// cargo test 不自动产出 DLL，必须显式构建）。路径与测试二进制同 profile。
pub fn ensure_dll() -> PathBuf {
    nested_build("plugin-desktoppet");
    target_dir().join(test_profile()).join(dll_file_name())
}

/// pet_* 宿主 ABI 导出名单（真相源 `pet/src/ffi.rs`；与壳
/// `src/lib.rs` 的 PET_ANCHOR_* 锚表一一对应——改导出面三处同步）。
pub const PET_EXPORTS: [&str; 6] = [
    "pet_abi_version",
    "pet_command",
    "pet_free_string",
    "pet_is_running",
    "pet_start",
    "pet_stop",
];

/// 与 host_services::HostServices 逐字节一致的最小 vtable 副本。
/// 漂移即 ABI 回归（这个副本本身就是要测的对象之一）。
pub type LogFn = extern "C" fn(level: i32, tag: *const c_char, msg: *const c_char);
pub type GetDirFn = extern "C" fn(buf: *mut c_char, buf_len: usize) -> i32;
pub type GetPluginDirFn =
    extern "C" fn(plugin_name: *const c_char, buf: *mut c_char, buf_len: usize) -> i32;
pub type FileExistsFn = extern "C" fn(path: *const c_char) -> i32;
pub type FileSizeFn = extern "C" fn(path: *const c_char) -> i64;
pub type DownloadFn = extern "C" fn(url: *const c_char, dest: *const c_char) -> i32;
pub type FreeStrFn = extern "C" fn(s: *mut c_char);
pub type DecodePngFn = extern "C" fn(
    data: *const u8,
    len: usize,
    out: *mut u8,
    out_cap: usize,
    out_w: *mut u32,
    out_h: *mut u32,
) -> i32;
pub type LlmCompleteFn =
    extern "C" fn(system: *const c_char, prompt: *const c_char, out: *mut *mut c_char) -> i32;
pub type SecretGetFn =
    extern "C" fn(scope: *const c_char, name: *const c_char, out: *mut *mut c_char) -> i32;
pub type RequestConsumerFn = extern "C" fn(
    plugin_name: *const c_char,
    payload: *const c_char,
    timeout_ms: u32,
    out_response: *mut *mut c_char,
) -> i32;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct HostVtable {
    pub version: u32,
    pub log: Option<LogFn>,
    pub get_workspace_dir: Option<GetDirFn>,
    pub get_plugin_data_dir: Option<GetPluginDirFn>,
    pub get_plugin_config_dir: Option<GetDirFn>,
    pub file_exists: Option<FileExistsFn>,
    pub file_size: Option<FileSizeFn>,
    pub download_file: Option<DownloadFn>,
    pub free_string: Option<FreeStrFn>,
    pub decode_png: Option<DecodePngFn>,
    pub llm_complete: Option<LlmCompleteFn>,
    pub get_plugin_owned_config_dir: Option<GetPluginDirFn>,
    pub secret_get: Option<SecretGetFn>,
    pub request_consumer: Option<RequestConsumerFn>,
}

/// 测试宿主捕获槽（跨 np_init 调用收集日志与 data-dir 请求）。
pub static CAPTURED_LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
pub static DATA_DIR_REQUESTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

pub extern "C" fn capture_log(level: i32, tag: *const c_char, msg: *const c_char) {
    let (tag, msg) = unsafe { (read_c(tag), read_c(msg)) };
    CAPTURED_LOG
        .lock()
        .expect("日志捕获锁")
        .push(format!("{level}|{tag}|{msg}"));
}

pub extern "C" fn capture_data_dir(
    plugin_name: *const c_char,
    buf: *mut c_char,
    buf_len: usize,
) -> i32 {
    let _name = unsafe { read_c(plugin_name) };
    let path = "C:\\desktoppet-it-data";
    DATA_DIR_REQUESTS
        .lock()
        .expect("data dir 捕获锁")
        .push(path.to_string());
    write_path(buf, buf_len, path)
}

/// 读宿主传入的 C 字符串（含坏指针容忍——集成测试不测坏指针形态）。
///
/// # Safety
/// `p` 必须指向合法 C 字符串或为 null。
pub unsafe fn read_c(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    let slice = unsafe { std::slice::from_raw_parts(p.cast::<u8>(), len) };
    String::from_utf8_lossy(slice).into_owned()
}

fn write_path(buf: *mut c_char, buf_len: usize, path: &str) -> i32 {
    if buf.is_null() || buf_len == 0 {
        return -1;
    }
    let bytes = path.as_bytes();
    if bytes.len() + 1 > buf_len {
        return -1;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), buf, bytes.len());
        *buf.add(bytes.len()) = 0;
    }
    bytes.len() as i32
}

/// 常量初始化的最小 vtable：只接日志与 data-dir，其余槽 None。
pub fn test_host() -> HostVtable {
    HostVtable {
        version: 3,
        log: Some(capture_log),
        get_workspace_dir: None,
        get_plugin_data_dir: Some(capture_data_dir),
        get_plugin_config_dir: None,
        file_exists: None,
        file_size: None,
        download_file: None,
        free_string: None,
        decode_png: None,
        llm_complete: None,
        get_plugin_owned_config_dir: None,
        secret_get: None,
        request_consumer: None,
    }
}

/// DLL 句柄 + 常用符号的薄包装。
pub struct PluginDll {
    lib: libloading::Library,
}

impl PluginDll {
    pub fn load(path: &Path) -> Self {
        let lib =
            unsafe { libloading::Library::new(path) }.expect("装载壳 DLL（LoadLibrary 全链）");
        Self { lib }
    }

    /// 容错装载（清场兜底用——装载失败返回 None 不 panic）。
    pub fn try_load(path: &Path) -> Option<Self> {
        let lib = unsafe { libloading::Library::new(path) }.ok()?;
        Some(Self { lib })
    }

    unsafe fn sym<T: Copy>(&self, name: &'static str) -> libloading::Symbol<'_, T> {
        unsafe { self.lib.get::<T>(name.as_bytes()) }.expect(name)
    }

    pub fn abi_version(&self) -> u32 {
        let f: libloading::Symbol<'_, extern "C" fn() -> u32> =
            unsafe { self.sym("np_abi_version") };
        f()
    }

    pub fn plugin_name(&self) -> String {
        let f: libloading::Symbol<'_, unsafe extern "C" fn() -> *mut c_char> =
            unsafe { self.sym("np_plugin_name") };
        let p = unsafe { f() };
        let s = unsafe { read_c(p) };
        let free: Option<libloading::Symbol<'_, FreeStrFn>> =
            unsafe { self.lib.get("np_free_string".as_bytes()) }.ok();
        if let (Some(free), true) = (free, !p.is_null()) {
            free(p);
        }
        s
    }

    /// np_status：返回 owned C 字符串（None=未初始化）。
    pub fn status(&self) -> Option<String> {
        let f: libloading::Symbol<'_, unsafe extern "C" fn() -> *mut c_char> =
            unsafe { self.sym("np_status") };
        let p = unsafe { f() };
        if p.is_null() {
            return None;
        }
        let s = unsafe { read_c(p) };
        let free: libloading::Symbol<'_, FreeStrFn> = unsafe { self.sym("np_free_string") };
        free(p);
        Some(s)
    }

    pub fn np_start(&self) -> i32 {
        let f: libloading::Symbol<'_, unsafe extern "C" fn() -> i32> =
            unsafe { self.sym("np_start") };
        unsafe { f() }
    }

    pub fn np_stop(&self) -> i32 {
        let f: libloading::Symbol<'_, unsafe extern "C" fn() -> i32> =
            unsafe { self.sym("np_stop") };
        unsafe { f() }
    }

    pub fn np_shutdown(&self) -> i32 {
        let f: libloading::Symbol<'_, unsafe extern "C" fn() -> i32> =
            unsafe { self.sym("np_shutdown") };
        unsafe { f() }
    }

    pub fn np_init(&self, host: *const HostVtable) -> i32 {
        let f: libloading::Symbol<'_, unsafe extern "C" fn(*const HostVtable) -> i32> =
            unsafe { self.sym("np_init") };
        unsafe { f(host) }
    }

    pub fn emergency_stop(&self, on: i32) -> i32 {
        let f: libloading::Symbol<'_, unsafe extern "C" fn(i32) -> i32> =
            unsafe { self.sym("np_emergency_stop") };
        unsafe { f(on) }
    }

    pub fn tools_list(&self) -> String {
        let f: libloading::Symbol<'_, unsafe extern "C" fn() -> *mut c_char> =
            unsafe { self.sym("np_tools_list") };
        let p = unsafe { f() };
        assert!(!p.is_null(), "tools_list 不应为 null");
        let s = unsafe { read_c(p) };
        let free: libloading::Symbol<'_, FreeStrFn> = unsafe { self.sym("np_free_string") };
        free(p);
        s
    }

    pub fn ui_manifest(&self) -> String {
        let f: libloading::Symbol<'_, unsafe extern "C" fn() -> *mut c_char> =
            unsafe { self.sym("np_ui_manifest") };
        let p = unsafe { f() };
        assert!(!p.is_null(), "ui_manifest 不应为 null");
        let s = unsafe { read_c(p) };
        let free: libloading::Symbol<'_, FreeStrFn> = unsafe { self.sym("np_free_string") };
        free(p);
        s
    }

    pub fn ui_resource(&self, name: &str) -> Option<String> {
        let f: libloading::Symbol<'_, unsafe extern "C" fn(*const c_char) -> *mut c_char> =
            unsafe { self.sym("np_ui_resource") };
        let c = std::ffi::CString::new(name).expect("资源名无内嵌 NUL");
        let p = unsafe { f(c.as_ptr()) };
        if p.is_null() {
            return None;
        }
        let s = unsafe { read_c(p) };
        let free: libloading::Symbol<'_, FreeStrFn> = unsafe { self.sym("np_free_string") };
        free(p);
        Some(s)
    }

    pub fn tool_execute(&self, tool: &str, args: &str, ctx: &str) -> String {
        let f: libloading::Symbol<
            '_,
            unsafe extern "C" fn(*const c_char, *const c_char, *const c_char) -> *mut c_char,
        > = unsafe { self.sym("np_tool_execute") };
        let t = std::ffi::CString::new(tool).expect("工具名无内嵌 NUL");
        let a = std::ffi::CString::new(args).expect("args 无内嵌 NUL");
        let c = std::ffi::CString::new(ctx).expect("ctx 无内嵌 NUL");
        let p = unsafe { f(t.as_ptr(), a.as_ptr(), c.as_ptr()) };
        assert!(!p.is_null(), "tool_execute 不应返回 null");
        let s = unsafe { read_c(p) };
        let free: libloading::Symbol<'_, FreeStrFn> = unsafe { self.sym("np_free_string") };
        free(p);
        s
    }

    // ---- pet_* 宿主 ABI（单 dll 融合面：与 np_* 同住一个 cdylib）----

    /// pet_* 六导出里取不到符号的名单（空 = 全在场）。只走 GetProcAddress
    /// 不调用——pet_start 会真起 winit 宿主线程，不在导出面测试里碰。
    /// 符号类型取指针宽度（`libloading` 0.8 的 `get::<T>` 先比 `size_of::<T>()`
    /// 与 FARPROC，零尺寸的 `()` 恒报 IncompatibleSize——拿它探在场性=恒缺席假红，
    /// 2026-12-25 复查首跑实录）。
    pub fn missing_pet_exports(&self) -> Vec<&'static str> {
        PET_EXPORTS
            .iter()
            .copied()
            .filter(|name| {
                unsafe { self.lib.get::<*const std::ffi::c_void>(name.as_bytes()) }.is_err()
            })
            .collect()
    }

    /// pet_abi_version：宿主装载器的握手值。
    pub fn pet_abi_version(&self) -> u32 {
        let f: libloading::Symbol<'_, extern "C" fn() -> u32> =
            unsafe { self.sym("pet_abi_version") };
        f()
    }

    /// pet_is_running：本进程内桌宠宿主是否在跑。
    pub fn pet_is_running(&self) -> bool {
        let f: libloading::Symbol<'_, extern "C" fn() -> bool> =
            unsafe { self.sym("pet_is_running") };
        f()
    }

    /// pet_command 往返：响应串经 pet_free_string 归还（宿主消费点同款纪律）。
    pub fn pet_command(&self, json: &str) -> String {
        let f: libloading::Symbol<'_, unsafe extern "C" fn(*const c_char) -> *mut c_char> =
            unsafe { self.sym("pet_command") };
        let c = std::ffi::CString::new(json).expect("命令无内嵌 NUL");
        let p = unsafe { f(c.as_ptr()) };
        assert!(!p.is_null(), "pet_command 不应返回 null");
        let s = unsafe { read_c(p) };
        let free: libloading::Symbol<'_, unsafe extern "C" fn(*mut c_char)> =
            unsafe { self.sym("pet_free_string") };
        unsafe { free(p) };
        s
    }
}

/// 轮询直至闭包为真。
pub fn wait_until(dur: Duration, step: Duration, mut pred: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + dur;
    loop {
        if pred() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(step);
    }
}

/// 独立 TempDir（drop 时带重试删除——Windows 句柄延迟）。
pub struct TempDir(PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("dp-it-{tag}-{}-{}", std::process::id(), nano()));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        for _ in 0..5 {
            if std::fs::remove_dir_all(&self.0).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

fn nano() -> u128 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u128)
        .unwrap_or(0)
}
