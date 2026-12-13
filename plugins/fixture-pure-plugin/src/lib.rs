//! plugin_purefixture — 纯轨夹具（P0.7 基建通用化）。
//!
//! C-ABI 轨**纯轨**（目录扫描自动发现）正向全链验证件：与混合轨夹具
//! （fixture-native-plugin，显式装载臂消费）互补——本 crate 验证「任意
//! `plugin_<name>` 库文件（Windows `plugin_<name>.dll` / Unix
//! `libplugin_<name>.so`）+ 一行开关 = 插件」的通用形态：
//!
//! - **身份自报**：`np_plugin_name()` 返回 `"purefixture"`（纯轨必读符号
//!   ——工具前缀派生源；库文件名 `plugin_purefixture` 与之构成文件名
//!   一致性闸的两端，改任何一边 = 拒载）；
//! - **最小工具面**：1 个 sync/read 工具 `ping`（确定性回显——纯轨装载
//!   →注册→执行链的 oracle，maximize 可测性 min_tier=auto）；
//! - **生命周期 7 符号全导出**（纯轨与混合轨同一装载核 load_core）。
//!
//! # 遏制纪律（开发指南强制的插件侧义务）
//!
//! 每个导出体 `catch_unwind`——panic 在插件侧转结构化返回值，**不跨 FFI
//! 边界**（`extern "C"` 导出 panic 跨界 = 进程 abort）。
//!
//! # estop 语义（通知即移交责任）
//!
//! `np_emergency_stop` 置位后：新工具执行诚实拒绝（结构化错误明说冻结
//! 中）；解除即恢复受理。
//!
//! # FFI 纪律
//!
//! - 状态 init 后静态存活（插件不持线程，无 Box::leak 面）；Library 永不
//!   unload（宿主纪律）；
//! - 插件返回的 `*mut c_char` 全部经 `np_free_string` 归还（谁分配谁释放）。

#[cfg(test)]
mod drift_tests;
mod host_services; // 仅结构定义副本（fixture 同款纪律；drift 测试钉 ABI 布局）
#[allow(dead_code)]
mod native_plugin; // 契约副本（与 crates/nemesis-plugin/src/native_plugin.rs 逐字节相等，drift 测试钉死）

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};

use native_plugin::{NATIVE_PLUGIN_ABI_VERSION, NP_ERR_INTERNAL, NP_OK, NpToolResult};

/// 裸身份名（= 工具前缀 = `plugin_<本值>` 库名）。np_plugin_name 与
/// np_tools_list 工具前缀共同指向此值——纯轨身份单一真相源。
const PLUGIN_NAME: &str = "purefixture";

/// 急停旗标（通知即移交责任：置位后工具受理面冻结，解除即恢复）。
static FROZEN: AtomicBool = AtomicBool::new(false);

// ---------------------------------------------------------------------------
// 统一遏制壳 + 字符串分配（夹具同款纪律）
// ---------------------------------------------------------------------------

/// 整数返回型导出的统一遏制壳：panic → NP_ERR_INTERNAL。
fn guard_code<F: FnOnce() -> c_int>(f: F) -> c_int {
    std::panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(NP_ERR_INTERNAL)
}

/// 指针返回型导出的统一遏制壳：panic → NULL（FFI 级失败）。
fn guard_ptr<F: FnOnce() -> *mut c_char>(f: F) -> *mut c_char {
    std::panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(std::ptr::null_mut())
}

/// 分配插件侧返回字符串（CString::into_raw；宿主 np_free_string 归还）。
fn alloc_json(payload: &str) -> *mut c_char {
    match CString::new(payload) {
        Ok(c) => c.into_raw(),
        Err(_) => std::ptr::null_mut(),
    }
}

/// 读宿主传入的 C 字符串（调用期有效，不接管所有权）。
unsafe fn read_c(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    Some(
        unsafe { CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned(),
    )
}

// ---------------------------------------------------------------------------
// 生命周期 7 符号（必备面）
// ---------------------------------------------------------------------------

/// ABI 版本（双向闸 host 半边；插件侧半边在 np_init 内校验宿主 vtable）。
#[unsafe(no_mangle)]
pub extern "C" fn np_abi_version() -> u32 {
    NATIVE_PLUGIN_ABI_VERSION
}

/// 初始化（宿主 vtable + config JSON）。最小夹具：两参皆不持有（vtable
/// 借用语义——调用期有效；config 空对象透传即弃）。恒成功。
///
/// # Safety
///
/// `host`/`config` 调用期有效；本插件不保存指针。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_init(
    _host: *const host_services::HostServices,
    _config: *const c_char,
) -> c_int {
    guard_code(|| NP_OK)
}

/// 启动常驻服务（本夹具无常驻线程——空操作）。
#[unsafe(no_mangle)]
pub extern "C" fn np_start() -> c_int {
    NP_OK
}

/// 停止常驻服务（gateway 停机链；estop 不走这里）。
#[unsafe(no_mangle)]
pub extern "C" fn np_stop() -> c_int {
    NP_OK
}

/// 运行态 JSON（宿主只透传不解析；np_free_string 归还）。
///
/// # Safety
///
/// 返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_status() -> *mut c_char {
    guard_ptr(|| {
        let payload = serde_json::json!({
            "plugin": PLUGIN_NAME,
            "status": "ok",
            "frozen": FROZEN.load(Ordering::Acquire),
        });
        alloc_json(&payload.to_string())
    })
}

/// 优雅停机（幂等；最小夹具无清理面）。
#[unsafe(no_mangle)]
pub extern "C" fn np_shutdown() -> c_int {
    guard_code(|| {
        FROZEN.store(false, Ordering::Release);
        NP_OK
    })
}

/// 急停通知（on: 非 0 = 冻结 / 0 = 解除）。0 = 已兑现（通知即移交责任）。
#[unsafe(no_mangle)]
pub extern "C" fn np_emergency_stop(on: c_int) -> c_int {
    guard_code(|| {
        FROZEN.store(on != 0, Ordering::Release);
        NP_OK
    })
}

// ---------------------------------------------------------------------------
// 纯轨身份符号（P0.7：纯轨必读；混合轨不消费）
// ---------------------------------------------------------------------------

/// 纯轨身份自报：返回裸身份名（工具前缀）。不依赖 init 态（纯轨装载闸在
/// np_init 之前读——身份核验先于一切副作用）；经 np_free_string 归还。
///
/// # Safety
///
/// 返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_plugin_name() -> *mut c_char {
    guard_ptr(|| match CString::new(PLUGIN_NAME) {
        Ok(s) => s.into_raw(),
        Err(_) => std::ptr::null_mut(),
    })
}

// ---------------------------------------------------------------------------
// 工具面（tools_list + tool_execute + free_string 三位一体；无 async 面）
// ---------------------------------------------------------------------------

/// 工具声明清单 JSON（1 个 sync/read 工具，min_tier=auto 最大化可测性）。
///
/// # Safety
///
/// 返回指针归宿主所有，经 np_free_string 归还。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_tools_list() -> *mut c_char {
    guard_ptr(|| {
        let list = vec![native_plugin::NpToolDescriptor {
            name: "ping".to_string(),
            description: "纯轨全链验证：确定性回显（echo: <入参 echo 字段或 pong>）".to_string(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "echo": {"type": "string", "description": "原样回显的文本"}
                }
            }),
            operation_type: "read".to_string(),
            min_tier: "auto".to_string(),
            mode: "sync".to_string(),
        }];
        alloc_json(&serde_json::to_string(&list).unwrap_or_default())
    })
}

/// 执行一个裸名工具。返回 NpToolResult JSON 信封。
///
/// # Safety
///
/// `name`/`args_json`/`ctx_json` 调用期有效；返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_tool_execute(
    name: *const c_char,
    args_json: *const c_char,
    _ctx_json: *const c_char,
) -> *mut c_char {
    guard_ptr(|| {
        if FROZEN.load(Ordering::Acquire) {
            return alloc_json(
                &serde_json::to_string(&NpToolResult::err("插件冻结中（estop）——受理面已停"))
                    .unwrap_or_default(),
            );
        }
        let Some(name) = (unsafe { read_c(name) }) else {
            return std::ptr::null_mut(); // NP_ERR_INVALID_ARG 形态（FFI 级）
        };
        let args = unsafe { read_c(args_json) }.unwrap_or_else(|| "{}".to_string());
        let result = match name.as_str() {
            "ping" => {
                let echo = serde_json::from_str::<serde_json::Value>(&args)
                    .ok()
                    .and_then(|v| v.get("echo").and_then(|e| e.as_str()).map(str::to_string))
                    .unwrap_or_else(|| "pong".to_string());
                NpToolResult::ok(echo)
            }
            other => NpToolResult::err(format!("未知工具: {other}")),
        };
        alloc_json(&serde_json::to_string(&result).unwrap_or_default())
    })
}

/// 释放插件分配的字符串（工具面在场时必备——宿主归还内存的唯一途径）。
///
/// # Safety
///
/// `ptr` 必须是本插件分配的指针（alloc_json/into_raw 产物）。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            drop(CString::from_raw(ptr));
        }
    }
}
