//! plugin_desktoppet — 桌宠插件壳（Native Plugin ABI v3，纯轨）。
//!
//! 形态 = **进程内薄壳 + 完整 pet 形态宿主进程**（2026-12-21 进程形态重构）：
//! 本 DLL 装进 gateway 进程，只做生命周期监督与工具面转发；拉起的执行体是
//! `nemesisbot.exe`（`NEMESISBOT_ROLE=desktoppet` 角色短路 → 完整 gateway
//! 装配 + 进程内 LoadLibrary 直载 `desktop_pet.dll` 桌宠 UI——winit + wgpu
//! 全在 dll 里），与本壳之间只走本机 TCP 行协议（协议真相源：
//! `../pet/INTEGRATION.md`）。壳零 GUI/GPU 依赖——桌宠的崩溃域、事件循环
//! 约束（winit 一进程一循环）都不进 gateway。
//!
//! # 导出面
//!
//! | 符号 | 说明 |
//! |------|------|
//! | `np_abi_version` / `np_plugin_name` | 身份（ABI 3 / 裸名 `desktoppet`） |
//! | `np_init` / `np_start` / `np_stop` / `np_shutdown` | 生命周期 |
//! | `np_status` | 运行态快照（监督器阶段 + 桌宠 pid/版本/端口 + 最近动态） |
//! | `np_emergency_stop` | 急停（冻结工具面 + 通知桌宠停止自主活动，不杀进程） |
//! | `np_tools_list` / `np_tool_execute` | 工具面（`query`/`act`/`launch`/`quit`，全同步） |
//! | `np_ui_manifest` / `np_ui_resource` | 内嵌控制面板（四分区，单 DLL 零外部文件） |
//! | `np_free_string` | 字符串归还 |
//!
//! 全同步（无 `np_job_poll`/`np_job_cancel`）——工具面最重操作也就一次
//! 行协议往返（秒级超时），异步 job 机制是给长任务留的，用不上。
//!
//! # 身份
//!
//! `np_plugin_name()` 返回 `"desktoppet"`（纯轨必读符号——工具前缀派生
//! 源）；库文件名 `plugin_desktoppet` 与之构成文件名一致性闸的两端，改
//! 任何一边 = 拒载。注册名 / 开关键 = 文件词干 `plugin_desktoppet`。
//!
//! # 遏制纪律（开发指南强制的插件侧义务）
//!
//! 每个导出体 `catch_unwind`——panic 在插件侧转结构化返回值，**不跨 FFI
//! 边界**（`extern "C"` 导出 panic 跨界 = 进程 abort）。
//!
//! # estop 语义（通知即移交责任）
//!
//! `np_emergency_stop` 置位后：新工具执行诚实拒绝（结构化错误明说冻结
//! 中）；解除即恢复受理。置位时顺手给桌宠发一条 `auto_stop`（停止自主
//! 活动），**不杀桌宠进程**——人可能还在看/用桌宠。
//!
//! # 状态机（导出面视角）
//!
//! - `np_init` 之前：`np_status` 返回 NULL、工具执行结构化拒绝；
//! - `np_stop` / `np_shutdown` 之后：监督器停机（只断监督者连接，不发
//!   quit——托管桌宠靠租约归零自退），工具执行回落到「已停机」拒绝；
//! - `np_start` 幂等：已在跑只 Kick；`np_stop` 后再 `np_start` = 全新
//!   监督线程。状态槽整体可替换（`np_init` 可重入——替换前停掉旧监督器）。
//!
//! # FFI 纪律
//!
//! - 状态 init 后静态存活（Library 永不 unload——宿主纪律）；
//! - 宿主 vtable deref-copy（传入指针只在调用期有效）；
//! - 插件返回的 `*mut c_char` 全部经 `np_free_string` 归还（谁分配谁释放）。

#[cfg(test)]
mod drift_tests;
mod executor;
#[allow(dead_code)]
mod host_services;
#[cfg(test)]
mod lib_tests;
mod logging;
#[allow(dead_code)]
mod native_plugin;
mod platform;
mod policy;
mod protocol;
mod runtime;
#[cfg(test)]
mod testutil;
mod tools;
mod ui;

use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::panic::AssertUnwindSafe;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use host_services::HostServices;
use native_plugin::{
    NATIVE_PLUGIN_ABI_VERSION, NP_ERR_INTERNAL, NP_ERR_INVALID_ARG, NP_OK, NpToolContext,
    NpToolResult,
};
use policy::{Phase, Timing};
use protocol::Reply;
use runtime::Runtime;

/// 裸身份名（= 工具前缀 = `plugin_<本值>` 库名）。np_plugin_name 与
/// np_tools_list 工具前缀共同指向此值——纯轨身份单一真相源。
const PLUGIN_NAME: &str = "desktoppet";

/// 注册名 / 开关键 / 数据目录请求名（= 库文件词干）。
const PLUGIN_FILE_STEM: &str = "plugin_desktoppet";

/// 执行体 stderr 归档文件名（落插件数据目录）。
const ERR_LOG_NAME: &str = "executor.err.log";

/// 急停时发给桌宠的指令（停止自主活动，不结束进程）。
const AUTO_STOP_LINE: &str = r#"{"action":"auto_stop"}"#;

/// 宿主路径槽返回缓冲长度（Windows 最长路径 260+ 盘符前缀绰绰有余；
/// 超长路径按截断诚实丢弃，不用宿主给的路径）。
const PATH_BUF_LEN: usize = 1024;

/// 工具结果序列化失败的兜底信封（honest：不静默吞结果）。
const RESULT_SERIALIZE_FAILED: &str = r#"{"is_error":true,"content":"工具结果序列化失败"}"#;

/// 未初始化状态下工具执行的结构化拒绝。
const NOT_INITIALIZED: &str = "插件未初始化（np_init 未被调）";

/// 急停旗标（通知即移交责任：置位后工具受理面冻结，解除即恢复）。
static FROZEN: AtomicBool = AtomicBool::new(false);

/// 插件状态槽（`np_init` 装入；可整体替换——重 init 前先停旧监督器）。
static STATE: RwLock<Option<Arc<PluginState>>> = RwLock::new(None);

/// 插件运行期状态。
struct PluginState {
    /// 监督器（`np_start` 装入、`np_stop`/`np_shutdown` 取走）。
    runtime: Mutex<Option<Arc<Runtime>>>,
    /// 端口文件（测试缝 `NEMESIS_DESKTOPPET_PORT_FILE` 覆盖，缺省落全局临时目录）。
    port_file: PathBuf,
    /// 插件数据目录（宿主 vtable 给的 `<workspace>/plugins/plugin_desktoppet`）。
    data_dir: Option<PathBuf>,
    timing: Timing,
}

fn state() -> Option<Arc<PluginState>> {
    STATE.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// 当前监督器（槽内克隆——调用方不持锁跨阻塞操作）。
fn current_runtime(st: &PluginState) -> Option<Arc<Runtime>> {
    st.runtime.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn is_frozen() -> bool {
    FROZEN.load(Ordering::Acquire)
}

/// 清空状态槽（导出面状态机测试用——全局槽无天然隔离，测试一律取
/// `testutil::global_lock()` 串行后再动它）。
#[cfg(test)]
fn reset_state_for_tests() {
    let previous = {
        let mut slot = STATE.write().unwrap_or_else(|e| e.into_inner());
        slot.take()
    };
    if let Some(previous) = previous {
        stop_runtime(Some(&previous));
    }
}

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

/// 读一个以 \0 结尾的 C 字符串（null → None）。
///
/// # Safety
///
/// `ptr` 须在调用期有效且以 \0 结尾（FFI 入参契约）。
unsafe fn read_c(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: 调用方保证指针在调用期有效且以 \0 结尾
    unsafe { Some(CStr::from_ptr(ptr).to_string_lossy().into_owned()) }
}

/// 宿主路径槽写入的字节（c_char → u8；补码截断对路径字节无损——路径
/// 里的字节本来就 < 0x80，宿主写的是 UTF-8）。
fn cbuf_byte(c: c_char) -> u8 {
    c.to_le_bytes()[0]
}

/// 把宿主路径槽的一次写入还原成路径。
///
/// 宿主契约：成功返回写入字节数（不含 \0），负数 = 错误码，缓冲不足 =
/// `-(src_len+1)`（截断形态）。任一非成功形态都诚实丢弃（None）——
/// 宁可走「宿主没给路径」的缺省行为，不用半个路径。
fn path_from_cbuf(buf: &[c_char], written: i32) -> Option<PathBuf> {
    if written <= 0 {
        return None;
    }
    let len = usize::try_from(written).ok()?;
    // 写满 = 连 \0 的位置都没有（宿主契约：截断返回负数，正常写入必然
    // 留出 \0 槽位）——照单全收会采纳半个路径
    if len >= buf.len() {
        return None;
    }
    let bytes: Vec<u8> = buf[..len].iter().map(|c| cbuf_byte(*c)).collect();
    let text = String::from_utf8(bytes).ok()?;
    if text.contains('\0') || text.trim().is_empty() {
        return None;
    }
    Some(PathBuf::from(text))
}

/// 插件数据目录（宿主 vtable；拿不到 = None——err 归档面自动缺席）。
fn plugin_data_dir(host: &HostServices) -> Option<PathBuf> {
    let get = host.get_plugin_data_dir?;
    let name = CString::new(PLUGIN_FILE_STEM).ok()?;
    let mut buf = vec![0 as c_char; PATH_BUF_LEN];
    let written = get(name.as_ptr(), buf.as_mut_ptr(), buf.len());
    path_from_cbuf(&buf, written)
}

// ---------------------------------------------------------------------------
// 生命周期 7 符号（必备面）
// ---------------------------------------------------------------------------

/// ABI 版本（双向闸 host 半边）。
#[unsafe(no_mangle)]
pub extern "C" fn np_abi_version() -> u32 {
    NATIVE_PLUGIN_ABI_VERSION
}

/// 初始化：deref-copy 宿主 vtable + 装状态槽。重复调用 = 重置（旧监督器
/// 先停，新状态顶替）。`config_json` 当前版本不消费（保留参数位——后续
/// 如需插件配置项在此解析；自读配置标准 = host 不代读）。
///
/// # Safety
///
/// `host` 指向调用期有效的 HostServices（可为 null = 拒绝）；
/// `config_json` 调用期有效，不接管。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_init(host: *const HostServices, config_json: *const c_char) -> c_int {
    // SAFETY: 两指针由宿主保证调用期有效（host 可 null）。解引用成 owned
    // 值发生在 guard 之前——闭包里只持副本，不碰裸指针（edition 2024：
    // unsafe 块不延伸进闭包）。
    unsafe {
        let host = if host.is_null() { None } else { Some(*host) };
        let config = read_c(config_json);
        guard_code(|| init_state(host, config.as_deref()))
    }
}

/// init 主体（返回 NP_OK / NP_ERR_INVALID_ARG）。
fn init_state(host: Option<HostServices>, config: Option<&str>) -> c_int {
    let Some(host) = host else {
        return NP_ERR_INVALID_ARG;
    };
    if host.version == 0 {
        // vtable 版本 0 = 宿主没给 vtable（全 None 槽）——按无效参数拒。
        return NP_ERR_INVALID_ARG;
    }
    let _ = config;
    logging::install(&host);
    let data_dir = plugin_data_dir(&host);
    let port_file = executor::port_file_from(
        executor::override_from(std::env::var(executor::PORT_FILE_OVERRIDE_ENV).ok()),
        &std::env::temp_dir(),
    );
    let fresh = Arc::new(PluginState {
        runtime: Mutex::new(None),
        port_file: port_file.clone(),
        data_dir: data_dir.clone(),
        timing: Timing::default(),
    });
    let previous = {
        let mut slot = STATE.write().unwrap_or_else(|e| e.into_inner());
        slot.replace(Arc::clone(&fresh))
    };
    // 旧状态里的监督器在全局锁之外停（stop 要等线程退出，不占全局锁）。
    if let Some(previous) = previous {
        stop_runtime(Some(&previous));
    }
    match data_dir {
        Some(dir) => logging::info(&format!(
            "桌宠插件已初始化（端口文件 {}，数据目录 {}）",
            port_file.display(),
            dir.display()
        )),
        None => logging::info(&format!(
            "桌宠插件已初始化（端口文件 {}，宿主未提供数据目录）",
            port_file.display()
        )),
    }
    NP_OK
}

/// 取走槽内监督器并停机。返回 `None` = 没有在跑的监督器；
/// `Some(bool)` = 监督线程是否在限时内退出。
fn stop_runtime(st: Option<&PluginState>) -> Option<bool> {
    let st = st?;
    let rt = st
        .runtime
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()?;
    Some(rt.stop())
}

/// 启动监督线程（幂等：已在跑只 Kick 重读状态）。
fn start_supervisor() -> c_int {
    let Some(st) = state() else {
        return NP_ERR_INTERNAL;
    };
    let rt = {
        let mut slot = st.runtime.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(
            slot.get_or_insert_with(|| Arc::new(Runtime::new(st.port_file.clone(), st.timing))),
        )
    };
    let mut executor =
        executor::LocalExecutor::new(st.port_file.clone(), st.timing).with_env_override();
    if let Some(dir) = &st.data_dir {
        executor = executor.with_err_log(dir.join(ERR_LOG_NAME));
    }
    if !rt.start(Arc::new(executor)) {
        stop_runtime(Some(&st));
        return NP_ERR_INTERNAL;
    }
    // 并发停机竞态：start 期间槽被 np_stop/重 init 换走 → 本次启动作废，
    // 停掉刚起的线程回失败（宿主拒载）。
    if !current_runtime(&st).is_some_and(|cur| Arc::ptr_eq(&cur, &rt)) {
        rt.stop();
        return NP_ERR_INTERNAL;
    }
    logging::info("桌宠监督器已启动");
    NP_OK
}

/// 启动常驻服务（spawn 监督线程；失败 = 非零，宿主拒载）。
#[unsafe(no_mangle)]
pub extern "C" fn np_start() -> c_int {
    guard_code(start_supervisor)
}

/// 停止常驻服务（gateway 停机链；estop 不走这里）。只断监督者连接——
/// 托管桌宠靠租约归零自退，独立形态的桌宠原样留着。幂等。
#[unsafe(no_mangle)]
pub extern "C" fn np_stop() -> c_int {
    guard_code(|| halt(state().as_deref()))
}

/// 停机主体（np_stop / np_shutdown 共用；恒 NP_OK）。
fn halt(st: Option<&PluginState>) -> c_int {
    match stop_runtime(st) {
        None => {}
        Some(true) => logging::info("桌宠监督器已停机（只断开监督者连接，不结束桌宠进程）"),
        Some(false) => {
            logging::warn("监督线程没有在限时内退出（停机指令已送达，它随后会自行退出）")
        }
    }
    NP_OK
}

/// 优雅停机（幂等）。停监督器 + 复位急停旗标。
#[unsafe(no_mangle)]
pub extern "C" fn np_shutdown() -> c_int {
    guard_code(|| {
        let rc = halt(state().as_deref());
        FROZEN.store(false, Ordering::Release);
        rc
    })
}

// ---------------------------------------------------------------------------
// 状态与急停
// ---------------------------------------------------------------------------

/// 运行态 JSON（宿主只透传不解析；np_free_string 归还）。未 init = NULL。
///
/// # Safety
///
/// 返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_status() -> *mut c_char {
    guard_ptr(|| {
        let Some(st) = state() else {
            return std::ptr::null_mut();
        };
        alloc_json(&status_payload(&st))
    })
}

/// `np_status` 载荷：监督器快照 + 插件身份键。
fn status_payload(st: &PluginState) -> String {
    let snapshot = current_runtime(st)
        .map(|rt| rt.snapshot())
        .unwrap_or_else(runtime::Snapshot::stopped);
    let mut payload = snapshot.to_json(is_frozen());
    if let Some(obj) = payload.as_object_mut() {
        obj.insert("plugin".into(), serde_json::json!(PLUGIN_NAME));
        obj.insert(
            "port_file".into(),
            serde_json::json!(st.port_file.display().to_string()),
        );
        obj.insert("relaunches".into(), serde_json::json!(snapshot.relaunches));
        obj.insert(
            "failed_attempts".into(),
            serde_json::json!(snapshot.failed_attempts),
        );
    }
    payload.to_string()
}

/// 急停通知（on: 非 0 = 冻结 / 0 = 解除）。0 = 已兑现。重复通知同一状态
/// 不重复动作（auto_stop 只在「未冻结 → 冻结」沿上发一次）。
#[unsafe(no_mangle)]
pub extern "C" fn np_emergency_stop(on: c_int) -> c_int {
    guard_code(|| set_frozen(on != 0))
}

/// 冻结/解除（恒 NP_OK——急停是通知不是请求，宿主只管知道收到了）。
fn set_frozen(on: bool) -> c_int {
    let was = FROZEN.swap(on, Ordering::AcqRel);
    if was == on {
        return NP_OK;
    }
    if on {
        if let Some(st) = state() {
            estop_autostop(&st);
        } else {
            logging::info("急停：桌宠工具已冻结（插件未初始化，桌宠进程未动）");
        }
    } else {
        logging::info("急停解除：桌宠工具已恢复受理");
    }
    NP_OK
}

/// 急停沿上的 auto_stop：桌宠在场就发（超时/拒绝/连不上都只记日志——
/// 工具面已经冻结，失败不改变急停的兑现）。
fn estop_autostop(st: &PluginState) {
    let Some(rt) = current_runtime(st) else {
        logging::info("急停：桌宠工具已冻结（监督器未启动，桌宠进程未动）");
        return;
    };
    let Some(port) = rt.snapshot().port else {
        logging::info("急停：桌宠工具已冻结（桌宠当前不在场，桌宠进程未动）");
        return;
    };
    match protocol::request(port, AUTO_STOP_LINE, rt.timing().estop_stop_timeout) {
        Reply::Ok(_) => logging::info("急停：已通知桌宠停止自主活动；桌宠工具已冻结，桌宠进程未动"),
        Reply::Timeout => {
            logging::warn("急停：桌宠没有在限时内应答 auto_stop；桌宠工具已冻结，桌宠进程未动")
        }
        Reply::Err(err) => logging::warn(&format!(
            "急停：桌宠拒绝了 auto_stop（{err}）；桌宠工具已冻结，桌宠进程未动"
        )),
        Reply::Unreachable(why) => logging::warn(&format!(
            "急停：连不上桌宠（{why}）；桌宠工具已冻结，桌宠进程未动"
        )),
    }
}

// ---------------------------------------------------------------------------
// 工具面
// ---------------------------------------------------------------------------

/// 工具清单 JSON（宿主装载期调用一次缓存；进程生命周期稳定）。
///
/// # Safety
///
/// 返回指针归宿主所有，经 np_free_string 归还。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_tools_list() -> *mut c_char {
    guard_ptr(|| alloc_json(&tools::tools_json()))
}

/// 执行一个裸名工具。返回 NpToolResult JSON 信封；`name` 为 null = NULL。
///
/// # Safety
///
/// `name`/`args_json`/`ctx_json` 调用期有效；返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_tool_execute(
    name: *const c_char,
    args_json: *const c_char,
    ctx_json: *const c_char,
) -> *mut c_char {
    // SAFETY: 入参为调用期有效的 C 字符串或 null（读成 owned 值再进 guard
    // ——unsafe 块不延伸进闭包）。
    unsafe {
        let name = read_c(name);
        let args = read_c(args_json);
        let ctx = read_c(ctx_json);
        guard_ptr(|| match name {
            Some(name) => alloc_json(&dispatch_tool(&name, args.as_deref(), ctx.as_deref())),
            None => std::ptr::null_mut(),
        })
    }
}

/// 工具执行 + 结果信封化（panic 已被 guard_ptr 兜住，序列化失败有兜底文案）。
fn dispatch_tool(name: &str, args: Option<&str>, ctx: Option<&str>) -> String {
    let result = match dispatch_checked(name, args, ctx) {
        Ok(value) => NpToolResult::ok(value.to_string()),
        Err(message) => NpToolResult::err(message),
    };
    serde_json::to_string(&result).unwrap_or_else(|_| RESULT_SERIALIZE_FAILED.to_string())
}

/// 工具执行检查链：未 init → 急停 → 参数/上下文解析 → 停机 → 派发。
fn dispatch_checked(
    name: &str,
    args: Option<&str>,
    ctx: Option<&str>,
) -> Result<serde_json::Value, String> {
    let Some(st) = state() else {
        return Err(NOT_INITIALIZED.to_string());
    };
    if is_frozen() {
        return Err(tools::FROZEN_MESSAGE.to_string());
    }
    let args = match args {
        None => serde_json::Value::Null,
        Some(raw) => {
            serde_json::from_str(raw).map_err(|why| format!("工具参数不是合法 JSON：{why}"))?
        }
    };
    let ctx: NpToolContext = match ctx {
        Some(raw) => serde_json::from_str(raw).unwrap_or_default(),
        None => NpToolContext::default(),
    };
    let Some(rt) = current_runtime(&st) else {
        return Err(policy::refused_reason(Phase::Stopped, None));
    };
    tools::dispatch(&rt, is_frozen(), name, &args, &ctx)
}

// ---------------------------------------------------------------------------
// 纯轨身份符号（纯轨必读；混合轨不消费）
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
// UI 面（内嵌控制面板）
// ---------------------------------------------------------------------------

/// UI 清单 JSON（宿主装载期调用一次缓存；进程生命周期稳定）。
///
/// # Safety
///
/// 返回指针归宿主所有，经 np_free_string 归还。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_ui_manifest() -> *mut c_char {
    guard_ptr(|| alloc_json(ui::MANIFEST_JSON))
}

/// 取一个 UI 资源（mime + base64 信封）。未知名 = NULL（宿主诚实 404）。
///
/// # Safety
///
/// `name` 调用期有效；返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_ui_resource(name: *const c_char) -> *mut c_char {
    // SAFETY: name 为调用期有效的 C 字符串或 null（读成 owned 值再进 guard）。
    unsafe {
        let name = read_c(name);
        guard_ptr(|| match name.as_deref().and_then(ui::resource) {
            Some(json) => alloc_json(&json),
            None => std::ptr::null_mut(),
        })
    }
}

// ---------------------------------------------------------------------------
// 字符串归还（所有指针返回型导出共用的宿主通道）
// ---------------------------------------------------------------------------

/// 释放插件分配的字符串。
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
