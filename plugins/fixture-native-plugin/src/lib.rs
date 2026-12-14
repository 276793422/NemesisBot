//! fixture_native_plugin — 通用原生插件契约夹具（中性测试基建）。
//!
//! C-ABI 轨**正向全链**测试基建（此前只有负向 dlopen 证明与 mock 单测）：
//! 生命周期 7 符号 + 工具面 5 符号全导出，供装载器/工具桥/v3 宿主面/estop
//! 桥的集成测试真装载；同时是 C-ABI 插件开发指南（docs ⑦）的活样板。
//! 中性命名（零业务语义）——纯契约演示，不携带任何真实能力。
//!
//! # 工具清单（6 个，全部 min_tier=auto 最大化可测性）
//!
//! | 裸名 | mode | operation_type | 演示面 |
//! |------|------|----------------|--------|
//! | `echo_upper` | sync | read | 确定性同步结果（oracle：大写） |
//! | `exec_echo` | sync | exec | CRITICAL 档验收面（审批卡/审计链；oracle：EXEC+大写） |
//! | `slow_sum` | async | read | job 受理/轮询/取消全链 |
//! | `always_fails` | sync | read | 业务失败（is_error 路径） |
//! | `panic_tool` | sync | read | 导出内 catch_unwind 遏制纪律示范 |
//! | `llm_echo` | sync | network | 宿主 vtable v3 `llm_complete` 真调用 |
//!
//! # UI 面（v2 契约；P0.6 插件 UI 通用服务面夹具）
//!
//! `np_ui_manifest` + `np_ui_resource` 成对导出，演示「单 DLL 零外部文件」
//! 的资源内嵌形态：
//!
//! - 清单：2 分区（`overview` entry / `about`），版本 `1.0.0`（资源 URL
//!   缓存参数 `?v=` 数据源）；
//! - 资源：3 个内嵌文本资源（`index.html` / `style.css` / `app.js`）——
//!   最小 vanilla 页，演示票据桥全链（ready→ticket→exchange→作用域凭据→
//!   WS `plugins.ui.whoami` 自证）；
//! - 未知资源名 = NULL（宿主侧诚实 404 语义）；
//! - UI 面**不受 estop 冻结**——静态只读展示零动作语义，冻结只闸工具
//!   受理面（清单/资源经宿主进程级缓存，服务面不回落插件侧 FFI）。
//!
//! # 遏制纪律（开发指南强制的插件侧义务）
//!
//! 每个导出体 `catch_unwind`——panic 在插件侧转结构化返回值，**不跨 FFI
//! 边界**（`extern "C"` 导出 panic 跨界 = 进程 abort，宿主侧 catch_unwind
//! 物理拦不住；宿主侧遏制机制由工具桥单测经测试缝验证）。
//!
//! # estop 语义（通知即移交责任）
//!
//! `np_emergency_stop` 置位后：新工具执行/新 job 受理诚实拒绝（结构化
//! 错误明说冻结中）；**已受理 job 不杀**（running 继续到完成——插件自
//! 决定怎么兑现，宿主不做兜底强杀）。解除即恢复受理。
//!
//! # FFI 纪律
//!
//! - vtable/状态 init 后静态存活（Box::leak；Library 永不 unload）；
//! - 插件返回的 `*mut c_char` 全部经 `np_free_string` 归还（谁分配谁释放）；
//! - vtable `llm_complete` 的 out 信封经 host `free_string` 归还。

#[cfg(test)]
mod drift_tests;
mod host_services;
#[allow(dead_code)]
mod native_plugin; // 契约副本（与 crates/nemesis-plugin/src/native_plugin.rs 逐字节相等，drift 测试钉死）

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use host_services::HostServices;
use native_plugin::{
    NP_ERR_INTERNAL, NP_ERR_INVALID_ARG, NP_ERR_NOT_FOUND, NP_OK, NpJobStatus, NpUiResource,
};

// ---------------------------------------------------------------------------
// 插件状态（np_init 后进程生命周期存活）
// ---------------------------------------------------------------------------

/// 异步 job 记录（注册表在插件侧——宿主只经 np_job_poll/np_job_cancel 触达）。
struct JobRecord {
    /// 完成槽（工作线程写一次；None = running）。
    result: Arc<parking_lot::Mutex<Option<NpJobStatus>>>,
    /// 取消旗标（尽力语义——线程在睡醒后检查）。
    cancelled: Arc<AtomicBool>,
}

struct PluginState {
    /// 宿主 vtable 副本（np_init 时 deref-copy + Box::leak——契约语义：
    /// 传入指针只在调用期有效，插件持自己的副本）。
    host: &'static HostServices,
    /// 急停冻结旗标（np_emergency_stop 置/清）。
    emergency: AtomicBool,
    /// job 注册表（BTreeMap：job_id 有序，poll/cancel 确定性）。
    jobs: parking_lot::Mutex<BTreeMap<String, JobRecord>>,
    /// job 序号分配器。
    job_seq: AtomicU64,
    /// np_init 收到的配置 JSON（自读配置标准：host 不代读，插件自持；
    /// 夹具只存不解析——演示所有权即可）。
    init_config: parking_lot::Mutex<String>,
}

static STATE: OnceLock<PluginState> = OnceLock::new();

/// 状态访问（np_init 之前被调 = None，导出诚实失败）。
fn state() -> Option<&'static PluginState> {
    STATE.get()
}

// ---------------------------------------------------------------------------
// 遏制纪律 + 字符串所有权辅助
// ---------------------------------------------------------------------------

/// 指针返回型导出的统一遏制壳：panic → NULL（FFI 级失败，宿主侧报结构化
/// 错误——工具桥 `plugin_ptr_call` 消费）。
fn guard_ptr<F: FnOnce() -> *mut c_char>(f: F) -> *mut c_char {
    std::panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(std::ptr::null_mut())
}

/// 整数返回型导出的统一遏制壳：panic → NP_ERR_INTERNAL。
fn guard_code<F: FnOnce() -> c_int>(f: F) -> c_int {
    std::panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(NP_ERR_INTERNAL)
}

/// 分配插件侧返回字符串（CString::into_raw；宿主 np_free_string 归还）。
/// 内嵌 NUL = NULL（FFI 级失败——JSON 载荷不含 NUL，纯防御）。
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
// 工具实现（纯 Rust 面——导出壳调这里）
// ---------------------------------------------------------------------------

/// 工具声明清单（JSON 数组；宿主侧 parse_tools_list 解析校验）。
const TOOLS_LIST_JSON: &str = r#"[
  {
    "name": "echo_upper",
    "description": "把 text 参数转大写返回（确定性同步夹具）",
    "parameters": {
      "type": "object",
      "properties": {"text": {"type": "string"}},
      "required": ["text"]
    },
    "operation_type": "read",
    "min_tier": "auto",
    "mode": "sync"
  },
  {
    "name": "exec_echo",
    "description": "exec 档同步夹具（CRITICAL 审批卡/审计链验收面；oracle：EXEC+大写）",
    "parameters": {
      "type": "object",
      "properties": {"text": {"type": "string"}},
      "required": ["text"]
    },
    "operation_type": "exec",
    "min_tier": "auto",
    "mode": "sync"
  },
  {
    "name": "slow_sum",
    "description": "异步计算 a+b，约 ms 毫秒后完成（job 生命周期夹具）",
    "parameters": {
      "type": "object",
      "properties": {"a": {"type": "integer"}, "b": {"type": "integer"}, "ms": {"type": "integer"}},
      "required": ["a", "b"]
    },
    "operation_type": "read",
    "min_tier": "auto",
    "mode": "async"
  },
  {
    "name": "always_fails",
    "description": "恒返回业务失败（is_error 路径夹具）",
    "parameters": null,
    "operation_type": "read",
    "min_tier": "auto",
    "mode": "sync"
  },
  {
    "name": "panic_tool",
    "description": "内部真实 panic（导出内 catch_unwind 遏制纪律示范）",
    "parameters": null,
    "operation_type": "read",
    "min_tier": "auto",
    "mode": "sync"
  },
  {
    "name": "llm_echo",
    "description": "经宿主 vtable llm_complete 调一次杂务 LLM 并回传响应信封",
    "parameters": {
      "type": "object",
      "properties": {
        "prompt": {"type": "string"},
        "lane": {"type": "string"},
        "max_tokens": {"type": "integer"}
      },
      "required": ["prompt"]
    },
    "operation_type": "network",
    "min_tier": "auto",
    "mode": "sync"
  }
]"#;

/// 急停冻结检查（每个工具执行入口）——冻结中结构化拒绝，明说原因。
fn emergency_guard(st: &PluginState) -> Option<String> {
    if st.emergency.load(Ordering::Acquire) {
        return Some(
            "急停冻结中（np_emergency_stop 已置位；通知即移交责任——插件拒绝新受理）".to_string(),
        );
    }
    None
}

fn tool_echo_upper(args: &str) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let v: serde_json::Value = match serde_json::from_str(args) {
        Ok(v) => v,
        Err(e) => return NpToolResult::err(format!("args JSON 解析失败: {e}")),
    };
    let Some(text) = v.get("text").and_then(|t| t.as_str()) else {
        return NpToolResult::err("缺必填参数 text");
    };
    NpToolResult::ok(text.to_uppercase())
}

fn tool_exec_echo(args: &str) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let v: serde_json::Value = match serde_json::from_str(args) {
        Ok(v) => v,
        Err(e) => return NpToolResult::err(format!("args JSON 解析失败: {e}")),
    };
    let Some(text) = v.get("text").and_then(|t| t.as_str()) else {
        return NpToolResult::err("缺必填参数 text");
    };
    NpToolResult::ok(format!("EXEC:{}", text.to_uppercase()))
}

fn tool_slow_sum(st: &PluginState, args: &str) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let v: serde_json::Value = match serde_json::from_str(args) {
        Ok(v) => v,
        Err(e) => return NpToolResult::err(format!("args JSON 解析失败: {e}")),
    };
    let Some(a) = v.get("a").and_then(|x| x.as_i64()) else {
        return NpToolResult::err("缺必填参数 a（integer）");
    };
    let Some(b) = v.get("b").and_then(|x| x.as_i64()) else {
        return NpToolResult::err("缺必填参数 b（integer）");
    };
    let ms = v.get("ms").and_then(|x| x.as_u64()).unwrap_or(300);
    let ms = ms.min(5_000); // 夹具墙钟帽（防测试挂死）

    let job_id = format!("job-{}", st.job_seq.fetch_add(1, Ordering::AcqRel));
    let result: Arc<parking_lot::Mutex<Option<NpJobStatus>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let cancelled = Arc::new(AtomicBool::new(false));
    st.jobs.lock().insert(
        job_id.clone(),
        JobRecord {
            result: Arc::clone(&result),
            cancelled: Arc::clone(&cancelled),
        },
    );

    let worker_result = Arc::clone(&result);
    let worker_cancelled = Arc::clone(&cancelled);
    let worker_job = job_id.clone();
    std::thread::Builder::new()
        .name(format!("fixture-{worker_job}"))
        .spawn(move || {
            std::thread::sleep(Duration::from_millis(ms));
            let done = if worker_cancelled.load(Ordering::Acquire) {
                NpJobStatus::done("cancelled（取消受理已兑现）", true)
            } else {
                NpJobStatus::done(format!("sum={}", a + b), false)
            };
            *worker_result.lock() = Some(done);
        })
        .map_err(|e| format!("job 线程 spawn 失败: {e}"))
        .map_or_else(NpToolResult::err, |_| NpToolResult::accepted(job_id))
}

fn tool_always_fails() -> native_plugin::NpToolResult {
    native_plugin::NpToolResult::err("fixture 故意失败（可失败路径夹具）")
}

fn tool_panic_tool() -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    // 真实 panic（不是模拟）——导出壳 catch_unwind 遏制后落 Err 臂。
    let r = std::panic::catch_unwind(AssertUnwindSafe(|| -> String {
        panic!("fixture panic_tool 真实 panic（遏制纪律示范）");
    }));
    match r {
        Ok(_) => NpToolResult::err("unreachable：panic 臂必落"),
        Err(_) => NpToolResult::err(
            "panic 已被插件侧导出内 catch_unwind 遏制（gateway 不倒；开发指南强制纪律）",
        ),
    }
}

fn tool_llm_echo(st: &PluginState, args: &str, plugin_name: &str) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    let Some(complete) = st.host.llm_complete else {
        return NpToolResult::err("宿主 vtable llm_complete 缺席（None 槽——v3 尾插语义）");
    };
    let v: serde_json::Value = match serde_json::from_str(args) {
        Ok(v) => v,
        Err(e) => return NpToolResult::err(format!("args JSON 解析失败: {e}")),
    };
    let Some(prompt) = v.get("prompt").and_then(|p| p.as_str()) else {
        return NpToolResult::err("缺必填参数 prompt");
    };
    let request = serde_json::json!({
        "lane": v.get("lane").and_then(|l| l.as_str()).unwrap_or("judge"),
        "messages": [{"role": "user", "content": prompt}],
        "max_tokens": v.get("max_tokens").and_then(|m| m.as_i64()).unwrap_or(256),
        "timeout_ms": 0,
    });
    let req_c = match CString::new(request.to_string()) {
        Ok(c) => c,
        Err(_) => return NpToolResult::err("request JSON 含 NUL（不可编码）"),
    };
    let name_c = match CString::new(plugin_name) {
        Ok(c) => c,
        Err(_) => return NpToolResult::err("插件名含 NUL（不可编码）"),
    };
    let mut out: *mut c_char = std::ptr::null_mut();
    let code = complete(req_c.as_ptr(), name_c.as_ptr(), &mut out);
    // 信封（成功与失败细节两态）都归插件所有——host free_string 归还。
    let body = if out.is_null() {
        None
    } else {
        let s = unsafe { CStr::from_ptr(out) }
            .to_string_lossy()
            .into_owned();
        if let Some(free) = st.host.free_string {
            free(out);
        }
        Some(s)
    };
    if code == 0 {
        return match body {
            Some(b) => NpToolResult::ok(b),
            None => NpToolResult::err("llm_complete 返回 0 但信封为空（宿主契约缺陷方向）"),
        };
    }
    NpToolResult::err(format!(
        "llm_complete 返回 {code}；信封: {}",
        body.as_deref().unwrap_or("<空>")
    ))
}

/// 工具分发（裸名；前缀在宿主侧拼装，插件内只见裸名）。
fn dispatch_tool(
    st: &PluginState,
    name: &str,
    args: &str,
    plugin_name: &str,
) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    if let Some(frozen) = emergency_guard(st) {
        return NpToolResult::err(frozen);
    }
    match name {
        "echo_upper" => tool_echo_upper(args),
        "exec_echo" => tool_exec_echo(args),
        "slow_sum" => tool_slow_sum(st, args),
        "always_fails" => tool_always_fails(),
        "panic_tool" => tool_panic_tool(),
        "llm_echo" => tool_llm_echo(st, args, plugin_name),
        other => NpToolResult::err(format!("未知工具裸名: {other}")),
    }
}

// ---------------------------------------------------------------------------
// 生命周期导出（7 符号必备）
// ---------------------------------------------------------------------------

/// 纯轨身份自报（BUG-20261214-017：纯轨装载闸必读符号——此前缺失导致
/// 夹具纯轨装载恒拒、真装载 e2e 恒 SKIP）。返回裸名 `fixture`（= 文件
/// 词干 plugin_fixture.dll 的 `plugin_` 后段，一致性闸要求）；经
/// np_free_string 归还宿主；不依赖 init 态（身份核验先于一切副作用）。
///
/// # Safety
///
/// 返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_plugin_name() -> *mut c_char {
    guard_ptr(|| alloc_json("fixture"))
}

/// 读 ABI 版本（双向闸：必须等于宿主侧 NATIVE_PLUGIN_ABI_VERSION）。
#[unsafe(no_mangle)]
pub extern "C" fn np_abi_version() -> u32 {
    native_plugin::NATIVE_PLUGIN_ABI_VERSION
}

/// 初始化：deref-copy 宿主 vtable + Box::leak 状态。返回 0 = 成功。
/// config_json：自读配置入口（契约标准：host 不代读）——夹具存档即可。
/// 特殊配置 `{"fail_init": true}` = 返回非 0（装载失败路径夹具）。
///
/// # Safety
///
/// `host` 指向调用期有效的 HostServices（本函数内 deref-copy）；
/// `config_json` 调用期有效，不接管。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_init(host: *const HostServices, config_json: *const c_char) -> c_int {
    guard_code(|| {
        let Some(host_ref) = (if host.is_null() {
            None
        } else {
            Some(unsafe { &*host })
        }) else {
            return NP_ERR_INVALID_ARG;
        };
        let config = unsafe { read_c(config_json) }.unwrap_or_default();
        if serde_json::from_str::<serde_json::Value>(&config)
            .ok()
            .and_then(|v| v.get("fail_init").and_then(|f| f.as_bool()))
            .unwrap_or(false)
        {
            return NP_ERR_INTERNAL;
        }
        // deref-copy vtable（契约：传入指针只在调用期有效）→ leak 存活。
        let copied: &'static HostServices = Box::leak(Box::new(*host_ref));
        let _ = STATE.set(PluginState {
            host: copied,
            emergency: AtomicBool::new(false),
            jobs: parking_lot::Mutex::new(BTreeMap::new()),
            job_seq: AtomicU64::new(1),
            init_config: parking_lot::Mutex::new(config),
        });
        NP_OK
    })
}

/// 启动常驻服务（夹具无常驻面——直接成功）。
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
        let Some(st) = state() else {
            return std::ptr::null_mut();
        };
        let running = st
            .jobs
            .lock()
            .values()
            .filter(|j| j.result.lock().is_none())
            .count();
        let payload = serde_json::json!({
            "plugin": "fixture-native-plugin",
            "emergency": st.emergency.load(Ordering::Acquire),
            "jobs_total": st.jobs.lock().len(),
            "jobs_running": running,
            // 自读配置归档面的运行态投影（字节数；配置本体插件自持不外泄）。
            "init_config_bytes": st.init_config.lock().len(),
        });
        alloc_json(&payload.to_string())
    })
}

/// 优雅停机（幂等；不清注册表——句柄进程生命周期，shutdown 后再调 =
/// 插件侧幂等承接）。
#[unsafe(no_mangle)]
pub extern "C" fn np_shutdown() -> c_int {
    guard_code(|| {
        if let Some(st) = state() {
            st.jobs.lock().clear();
        }
        NP_OK
    })
}

/// 急停通知（on: 非 0 = 冻结 / 0 = 解除）。0 = 已兑现。
#[unsafe(no_mangle)]
pub extern "C" fn np_emergency_stop(on: c_int) -> c_int {
    guard_code(|| {
        let Some(st) = state() else {
            return NP_ERR_INTERNAL;
        };
        st.emergency.store(on != 0, Ordering::Release);
        NP_OK
    })
}

// ---------------------------------------------------------------------------
// 工具面导出（5 符号；缺席 = 纯生命周期插件——本夹具全导出）
// ---------------------------------------------------------------------------

/// 工具声明清单 JSON。
///
/// # Safety
///
/// 返回指针归宿主所有，经 np_free_string 归还。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_tools_list() -> *mut c_char {
    guard_ptr(|| alloc_json(TOOLS_LIST_JSON))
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
    ctx_json: *const c_char,
) -> *mut c_char {
    guard_ptr(|| {
        let Some(st) = state() else {
            return alloc_json(
                &serde_json::to_string(&native_plugin::NpToolResult::err(
                    "插件未初始化（np_init 未被调）",
                ))
                .unwrap_or_default(),
            );
        };
        // let-else 的 scrutinee 含块表达式（unsafe{}）必须括号包裹——
        // 否则右花括号被解析为 let-else 块尾（rustc loud 拒）。
        let Some(name) = (unsafe { read_c(name) }) else {
            return std::ptr::null_mut(); // NP_ERR_INVALID_ARG 形态（FFI 级）
        };
        let args = unsafe { read_c(args_json) }.unwrap_or_else(|| "{}".to_string());
        // ctx_json 只读透传（契约：NpToolContext 投影，无凭据）——夹具记录
        // session_key 演示消费面即可，不落盘。
        let _ctx = unsafe { read_c(ctx_json) }.unwrap_or_default();
        let result = dispatch_tool(st, &name, &args, "fixture-native-plugin");
        alloc_json(&serde_json::to_string(&result).unwrap_or_default())
    })
}

/// 轮询异步 job。NpJobStatus JSON 信封（running|done|unknown）。
///
/// # Safety
///
/// `job_id` 调用期有效；返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_job_poll(job_id: *const c_char) -> *mut c_char {
    guard_ptr(|| {
        let Some(st) = state() else {
            return alloc_json(&serde_json::to_string(&NpJobStatus::unknown()).unwrap_or_default());
        };
        let Some(job_id) = (unsafe { read_c(job_id) }) else {
            return std::ptr::null_mut();
        };
        let jobs = st.jobs.lock();
        let status = match jobs.get(&job_id) {
            None => NpJobStatus::unknown(),
            Some(rec) => rec
                .result
                .lock()
                .clone()
                .unwrap_or_else(NpJobStatus::running),
        };
        alloc_json(&serde_json::to_string(&status).unwrap_or_default())
    })
}

/// 请求取消异步 job（尽力语义——兑现与否看后续 poll）。
///
/// # Safety
///
/// `job_id` 调用期有效（解引用裸指针参数的导出必须标 unsafe——内部
/// unsafe 块不够，调用方无法从签名识别安全性）。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_job_cancel(job_id: *const c_char) -> c_int {
    guard_code(|| {
        let Some(st) = state() else {
            return NP_ERR_INTERNAL;
        };
        let Some(job_id) = (unsafe { read_c(job_id) }) else {
            return NP_ERR_INVALID_ARG;
        };
        match st.jobs.lock().get(&job_id) {
            None => NP_ERR_NOT_FOUND,
            Some(rec) => {
                rec.cancelled.store(true, Ordering::Release);
                NP_OK
            }
        }
    })
}

// ---------------------------------------------------------------------------
// UI 面（v2 契约）：内嵌资源 + np_ui_manifest / np_ui_resource 导出
// ---------------------------------------------------------------------------

/// UI 清单 JSON（宿主侧 parse_ui_manifest 解析校验；装载期调用一次缓存）。
const UI_MANIFEST_JSON: &str = r#"{
  "version": "1.0.0",
  "title": "夹具工作台",
  "sections": [
    {"id": "overview", "label": "总览", "icon": "◈", "entry": true},
    {"id": "about", "label": "关于", "icon": "ℹ", "group": "信息"}
  ]
}"#;

/// 内嵌 UI 资源（单 DLL 零外部文件裁决的夹具演示形态——资源全部编译进
/// 本体，运行期经 np_ui_resource 按名取用）。
const UI_INDEX_HTML: &str = r#"<!doctype html>
<html lang="zh">
<head>
<meta charset="utf-8">
<title>夹具工作台</title>
<link rel="stylesheet" href="style.css">
</head>
<body>
<main id="app">
  <h1>夹具工作台</h1>
  <p id="section">加载中…</p>
  <dl>
    <dt>资源服务</dt><dd id="res-status">…</dd>
    <dt>票据兑换</dt><dd id="exch-status">…</dd>
    <dt>作用域凭据</dt><dd id="cred-status">…</dd>
  </dl>
</main>
<script src="app.js"></script>
</body>
</html>
"#;

const UI_STYLE_CSS: &str = r#":root { color-scheme: light dark; }
body { font-family: system-ui, sans-serif; margin: 0; padding: 24px; }
h1 { font-size: 20px; margin: 0 0 8px; }
#section { color: #5a8; font-size: 14px; }
dl { display: grid; grid-template-columns: auto 1fr; gap: 4px 16px; margin-top: 16px; font-size: 13px; }
dt { color: #888; }
dd { margin: 0; font-family: ui-monospace, monospace; }
.ok { color: #3a7; } .bad { color: #c44; }
"#;

/// 桥接演示脚本：ready 握手 → 票据 → 兑换 → 作用域凭据 WS 自证。
/// postMessage 协议与 shell 侧对齐（npui-ready / npui-ticket）。
const UI_APP_JS: &str = r#"(function () {
  var section = 'overview';
  try { section = (location.hash || '#/overview').replace(/^#\//, '') || 'overview'; } catch (e) {}
  document.getElementById('section').textContent = '分区: ' + section;
  function mark(id, ok, text) {
    var el = document.getElementById(id);
    el.textContent = text;
    el.className = ok ? 'ok' : 'bad';
  }
  // 资源服务自证：本页能跑说明 index.html 已达（cookie 在则子资源同源）。
  mark('res-status', true, 'index.html 已服务（本页）');
  // ready 握手：shell 收到后回投 npui-ticket。插件名 = 宿主注册名
  // （NativePluginId → plugin_fixture），不是 crate 名。
  var tries = 0;
  var timer = setInterval(function () {
    parent.postMessage({ type: 'npui-ready', plugin: 'plugin_fixture' }, '*');
    if (++tries > 120) clearInterval(timer);
  }, 500);
  window.addEventListener('message', function (ev) {
    var d = ev.data || {};
    if (d.type !== 'npui-ticket') return;
    clearInterval(timer);
    exchange(d.ticket);
  });
  function exchange(ticket) {
    fetch('/api/plugins/plugin_fixture/ui/exchange', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ ticket: ticket })
    }).then(function (r) {
      if (!r.ok) throw new Error('HTTP ' + r.status);
      return r.json();
    }).then(function (j) {
      mark('exch-status', true, '已兑换（一次性票据作废）');
      whoami(j.credential);
    }).catch(function (e) {
      mark('exch-status', false, '兑换失败: ' + e.message);
    });
  }
  // 作用域凭据 WS 自证：首帧 auth(token=凭据) → plugins.ui.whoami。
  function whoami(cred) {
    var proto = location.protocol === 'https:' ? 'wss' : 'ws';
    var ws = new WebSocket(proto + '://' + location.host + '/ws');
    ws.onopen = function () {
      ws.send(JSON.stringify({ type: 'auth', token: cred }));
    };
    ws.onmessage = function (ev) {
      var frame = {};
      try { frame = JSON.parse(ev.data); } catch (e) {}
      if (frame.type === 'auth_err') {
        mark('cred-status', false, 'WS 认证被拒');
        ws.close();
        return;
      }
      if (frame.type !== 'auth_ok') return;
      ws.send(JSON.stringify({
        type: 'request', module: 'plugins.ui', cmd: 'whoami',
        reqId: 'fx-' + Date.now(), data: {}
      }));
    };
    ws.addEventListener('message', function (ev) {
      var m = {};
      try { m = JSON.parse(ev.data); } catch (e) { return; }
      if (m.module !== 'plugins.ui' || m.cmd !== 'whoami') return;
      var bound = m.data && m.data.plugin;
      if (m.ok !== false && bound === 'plugin_fixture') {
        mark('cred-status', true, 'whoami=' + bound + '（作用域生效）');
      } else {
        mark('cred-status', false, 'whoami 异常: ' + JSON.stringify(m));
      }
      ws.close();
    });
  }
})();
"#;

/// 资源注册表（名 → (mime, 内容)；BTreeMap 确定性遍历）。
fn ui_resources() -> &'static std::collections::BTreeMap<&'static str, (&'static str, &'static str)>
{
    use std::collections::BTreeMap;
    use std::sync::OnceLock;
    static TABLE: OnceLock<BTreeMap<&'static str, (&'static str, &'static str)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        BTreeMap::from([
            ("index.html", ("text/html", UI_INDEX_HTML)),
            ("style.css", ("text/css", UI_STYLE_CSS)),
            ("app.js", ("text/javascript", UI_APP_JS)),
        ])
    })
}

/// 资源名 → NpUiResource JSON（base64 编码上行）；未知名 = None（宿主 404）。
fn ui_resource_payload(name: &str) -> Option<String> {
    let (mime, body) = ui_resources().get(name)?;
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(body);
    let envelope = NpUiResource {
        mime: (*mime).to_string(),
        data_base64: encoded,
    };
    Some(serde_json::to_string(&envelope).unwrap_or_default())
}

/// UI 清单 JSON（宿主装载期调用一次缓存；进程生命周期稳定）。
///
/// # Safety
///
/// 返回指针归宿主所有，经 np_free_string 归还。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_ui_manifest() -> *mut c_char {
    guard_ptr(|| alloc_json(UI_MANIFEST_JSON))
}

/// 取一个 UI 资源（mime + base64 信封）。未知名 = NULL（宿主诚实 404）。
///
/// # Safety
///
/// `name` 调用期有效；返回指针归宿主所有。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn np_ui_resource(name: *const c_char) -> *mut c_char {
    guard_ptr(|| {
        let Some(name) = (unsafe { read_c(name) }) else {
            return std::ptr::null_mut();
        };
        match ui_resource_payload(&name) {
            Some(json) => alloc_json(&json),
            None => std::ptr::null_mut(),
        }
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
