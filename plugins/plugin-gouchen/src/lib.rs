//! plugin-gouchen — 勾陈大帝系统 C-ABI 插件本体。
//!
//! 通用 Native Plugin ABI 契约生产消费者：**P0.7 基建通用化 Batch 3 起
//! 经纯轨装载**（目录扫描自动发现——`plugin_gouchen.dll` 库文件身份 +
//! `np_plugin_name` 自报 + 文件名一致性闸；开关键 `plugin_gouchen` 缺席 +
//! 签名 Valid = 缺省装载，签名锚定缺省纪律），工具面经通用工具桥注册为
//! `gouchen_<裸名>`。
//!
//! # 能力面
//!
//! - **工具面**：`status`（sync/read，运行态查询——急停/运行时长/自读配置摘要）；
//! - **UI 面**（P0.7 自升级）：`np_ui_manifest` / `np_ui_resource` 双导出
//!   ——单 DLL 零外部文件，index.html 服务端渲染时嵌入 `np_status` 快照
//!   （页面零 WSAPI 依赖，快照即取即渲染；刷新页面 = 重取快照）。
//!
//! # 自读配置纪律（裁决 c）
//!
//! host 只经 vtable `get_plugin_owned_config_dir` 给目录
//! （`workspace/config/plugins/gouchen/`），配置本体插件自读：
//! `<dir>/config.json` 缺席 = 默认档；**存在但损坏（非对象 JSON）=
//! fail-closed 拒载**（np_init 返回非 0，宿主侧装载失败日志可见）——
//! 不静默落默认，坏配置必须被人看见。
//!
//! # 同步-only 工具面（v1）
//!
//! v1 无异步长任务工具 → `np_job_poll`/`np_job_cancel` **不导出**（契约
//! 允许：工具面 5 符号可选，装载器仅对声明 async 的清单要求 job 符号）。
//! P1 引入长任务（扫描/巡检类）时随工具一并补导出。
//!
//! # estop 语义（通知即移交责任）
//!
//! `np_emergency_stop` 置位后：新工具执行诚实拒绝（结构化错误明说冻结
//! 中）；宿主不做兜底强杀——停不住是插件侧缺陷。解除即恢复。
//!
//! # FFI 纪律
//!
//! - 每个导出体 `catch_unwind`——panic 在插件侧转结构化返回值，不跨 FFI
//!   边界（跨界 = 进程 abort，宿主拦不住）；
//! - vtable np_init 时 deref-copy + Box::leak（传入指针只在调用期有效；
//!   Library 永不 unload）；
//! - 插件返回的 `*mut c_char` 全部经 `np_free_string` 归还（谁分配谁释放）。
//!
//! # 契约副本纪律
//!
//! `native_plugin.rs`（+测试模块）逐字节副本、`host_services.rs` 结构定义
//! 副本，drift 测试钉死与宿主真相源同步——漂移即 ABI/语义分叉。

#[cfg(test)]
mod drift_tests;
mod host_services;
#[allow(dead_code)]
mod native_plugin; // 契约副本（与 crates/nemesis-plugin/src/native_plugin.rs 逐字节相等，drift 测试钉死）

use host_services::HostServices;
use native_plugin::{NP_ERR_INTERNAL, NP_ERR_INVALID_ARG, NP_OK};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::panic::AssertUnwindSafe;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// 插件名（get_plugin_owned_config_dir 入参）——纯名段；自有配置目录 =
/// `workspace/config/plugins/gouchen/`。
const PLUGIN_NAME: &str = "gouchen";

// ---------------------------------------------------------------------------
// 插件状态（np_init 后进程生命周期存活）
// ---------------------------------------------------------------------------

struct PluginState {
    /// 宿主 vtable 副本（np_init 时 deref-copy + Box::leak——契约语义：
    /// 传入指针只在调用期有效，插件持自己的副本）。P0.5 尚无 init 后的
    /// vtable 消费点（llm_complete 等归 P1 工具）——持副本本身是契约
    /// 义务，P1 首个宿主调用进场即活。
    #[allow(dead_code)]
    host: &'static HostServices,
    /// 急停冻结旗标（np_emergency_stop 置/清）。
    emergency: AtomicBool,
    /// np_start 时刻（运行时长投影；None = 未 start）。
    started_at: parking_lot::Mutex<Option<Instant>>,
    /// 自有配置目录（np_init 时经 vtable 解析；None = host 未接线——运行
    /// 态诚实投影，配置面降级为默认档）。
    config_dir: Option<String>,
    /// 自读 config.json 的字节数（0 = 缺席/未接线，默认档生效）。
    own_config_bytes: usize,
    /// np_init 收到的装载配置 JSON（roster 层入参；存档投影字节数）。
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
/// v1 同步-only：清单里零 async 工具 → job 符号不导出（见模块 doc）。
const TOOLS_LIST_JSON: &str = r#"[
  {
    "name": "status",
    "description": "勾陈运行态查询（急停/运行时长/自读配置摘要）",
    "parameters": null,
    "operation_type": "read",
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

/// 运行态投影（np_status 与 status 工具共用单一真相源）。
fn status_payload(st: &PluginState) -> serde_json::Value {
    let uptime_secs = (*st.started_at.lock()).map(|t| t.elapsed().as_secs());
    serde_json::json!({
        "plugin": PLUGIN_NAME,
        "abi_version": native_plugin::NATIVE_PLUGIN_ABI_VERSION,
        "phase": "p0.5-skeleton",
        "emergency": st.emergency.load(Ordering::Acquire),
        "uptime_secs": uptime_secs,
        // 自有配置目录（None = host 未接线，诚实 null）。
        "config_dir": st.config_dir,
        // 自读配置归档面的运行态投影（字节数；配置本体插件自持不外泄）。
        "own_config_bytes": st.own_config_bytes,
        "init_config_bytes": st.init_config.lock().len(),
    })
}

fn tool_status(st: &PluginState) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    NpToolResult::ok(status_payload(st).to_string())
}

/// 工具分发（裸名；前缀在宿主侧拼装，插件内只见裸名）。
fn dispatch_tool(st: &PluginState, name: &str, args: &str) -> native_plugin::NpToolResult {
    use native_plugin::NpToolResult;
    if let Some(frozen) = emergency_guard(st) {
        return NpToolResult::err(frozen);
    }
    // args 目前无消费工具（status 无参数）——签名预留，P1 工具消费。
    let _ = args;
    match name {
        "status" => tool_status(st),
        other => NpToolResult::err(format!("未知工具裸名: {other}")),
    }
}

// ---------------------------------------------------------------------------
// 生命周期导出（7 符号必备）
// ---------------------------------------------------------------------------

/// 读 ABI 版本（双向闸：必须等于宿主侧 NATIVE_PLUGIN_ABI_VERSION）。
#[unsafe(no_mangle)]
pub extern "C" fn np_abi_version() -> u32 {
    native_plugin::NATIVE_PLUGIN_ABI_VERSION
}

/// 初始化：deref-copy 宿主 vtable + 自读配置 + Box::leak 状态。返回 0 = 成功。
///
/// 自读配置纪律（裁决 c）：先经 vtable `get_plugin_owned_config_dir` 解析
/// 自有目录（host 未接线 = None，诚实降级默认档），再读 `<dir>/config.json`
/// ——缺席 = 默认档；存在但损坏（非法 JSON / 非对象）= **fail-closed 拒载**
/// （返回 NP_ERR_INTERNAL，宿主侧装载失败日志可见，坏配置不静默吞掉）。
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
        // 装载配置必须是合法 JSON（roster 层默认 "{}"；坏输入早失败）。
        if !serde_json::from_str::<serde_json::Value>(&config)
            .map(|v| v.is_object())
            .unwrap_or(false)
        {
            return NP_ERR_INVALID_ARG;
        }
        // deref-copy vtable（契约：传入指针只在调用期有效）→ leak 存活。
        let copied: &'static HostServices = Box::leak(Box::new(*host_ref));
        // 自有配置目录解析（v3 尾插函数；None 槽 = host 未接线）。
        let config_dir = copied.get_plugin_owned_config_dir.and_then(|f| {
            let name = CString::new(PLUGIN_NAME).ok()?;
            let mut buf = vec![0 as c_char; 4096];
            let n = f(name.as_ptr(), buf.as_mut_ptr(), buf.len());
            if n <= 0 {
                // 负数 = host 侧错误码（-1/-2/-3/-4）；0 = 空路径同样不可用。
                // 运行态投影诚实 null，不 fail init（配置缺席 ≠ 环境损坏）。
                return None;
            }
            let bytes: Vec<u8> = buf[..n as usize].iter().map(|&c| c as u8).collect();
            String::from_utf8(bytes).ok()
        });
        // 自读配置（缺席 = 默认档；损坏 = fail-closed 拒载）。
        let mut own_config_bytes = 0usize;
        if let Some(dir) = &config_dir {
            let path = std::path::Path::new(dir).join("config.json");
            if let Ok(raw) = std::fs::read_to_string(&path) {
                let parsed: Option<serde_json::Value> =
                    serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok();
                if !parsed.is_some_and(|v| v.is_object()) {
                    return NP_ERR_INTERNAL; // 拒载：坏配置必须被人看见
                }
                own_config_bytes = raw.len();
            }
        }
        let _ = STATE.set(PluginState {
            host: copied,
            emergency: AtomicBool::new(false),
            started_at: parking_lot::Mutex::new(None),
            config_dir,
            own_config_bytes,
            init_config: parking_lot::Mutex::new(config),
        });
        NP_OK
    })
}

/// 启动常驻服务（记录运行起点；P0.5 无常驻任务面）。
#[unsafe(no_mangle)]
pub extern "C" fn np_start() -> c_int {
    guard_code(|| {
        if let Some(st) = state() {
            *st.started_at.lock() = Some(Instant::now());
        }
        NP_OK
    })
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
        alloc_json(&status_payload(st).to_string())
    })
}

/// 优雅停机（幂等；P0.5 无需清理面——句柄进程生命周期，shutdown 后再调 =
/// 插件侧幂等承接）。
#[unsafe(no_mangle)]
pub extern "C" fn np_shutdown() -> c_int {
    guard_code(|| NP_OK)
}

/// 急停通知（on: 非 0 = 冻结 / 0 = 解除）。0 = 已兑现（通知即移交责任）。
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

/// 纯轨身份符号（P0.7：`np_plugin_name` 可选契约符号——纯轨装载闸必读，
/// 混合轨不消费）。返回裸身份名（= 工具前缀）；经 np_free_string 归还。
/// 不依赖 init 态（装载闸在 np_init 之前读——身份核验先于一切副作用）。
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
// UI 面（v2 契约，P0.7 自升级）：np_ui_manifest / np_ui_resource 双导出
// ---------------------------------------------------------------------------

/// UI 清单 JSON（宿主侧 parse_ui_manifest 解析校验；装载期调用一次缓存）。
/// `ui_tool_scope` 缺省 read（本插件工具面只有 status 查询——read 恰当）。
const UI_MANIFEST_JSON: &str = r#"{
  "version": "0.2.0",
  "title": "勾陈大帝",
  "sections": [
    {"id": "overview", "label": "运行总览", "icon": "✦", "entry": true},
    {"id": "about", "label": "关于", "icon": "ℹ", "group": "信息"}
  ]
}"#;

/// 页面壳（快照占位符在构建时替换——服务端渲染纪律：`np_ui_resource` 每次
/// 调用现取 `np_status` 快照嵌入 `window.__NP_STATUS__`，页面零 WSAPI 依赖）。
const UI_INDEX_TEMPLATE: &str = r#"<!doctype html>
<html lang="zh">
<head>
<meta charset="utf-8">
<title>勾陈大帝</title>
<style>
:root { color-scheme: light dark; }
body { font-family: system-ui, sans-serif; margin: 0; padding: 24px; }
h1 { font-size: 20px; margin: 0 0 4px; }
#section { color: #7a6; font-size: 13px; margin-bottom: 14px; }
dl { display: grid; grid-template-columns: auto 1fr; gap: 6px 18px; font-size: 13px; }
dt { color: #888; }
dd { margin: 0; font-family: ui-monospace, monospace; word-break: break-all; }
.ok { color: #3a7; } .frozen { color: #c44; }
.muted { color: #999; }
button { font: inherit; padding: 4px 14px; cursor: pointer; margin-bottom: 14px; }
</style>
</head>
<body>
<h1>勾陈大帝 · 运行总览</h1>
<div id="section"></div>
<button onclick="location.reload()">↻ 刷新快照</button>
<dl id="grid"></dl>
<script>__NP_STATUS__</script>
<script src="app.js"></script>
</body>
</html>
"#;

const UI_ABOUT_HTML: &str = r#"<!doctype html>
<html lang="zh">
<head><meta charset="utf-8"><title>勾陈大帝 · 关于</title>
<style>body { font-family: system-ui, sans-serif; margin: 0; padding: 24px; font-size: 13px; }
h1 { font-size: 18px; } li { margin: 6px 0; } code { font-family: ui-monospace, monospace; }</style>
</head>
<body>
<h1>关于</h1>
<ul>
<li>本页由 plugin_gouchen DLL 内嵌资源服务（np_ui_resource，单 DLL 零外部文件）。</li>
<li>宿主侧通用服务面：清单/票据/作用域凭据由 Dashboard PluginUiShell 承载——机制通用，不认识具体插件。</li>
<li>工具面：gouchen_status（sync/read）经通用工具桥注册；UI 直调走 <code>plugins.native.call</code>（信任阶梯裁决）。</li>
<li>P0.7 基建通用化：本插件经纯轨装载（目录扫描自动发现 + 文件名一致性闸），宿主零勾陈专属代码。</li>
</ul>
</body>
</html>
"#;

const UI_STYLE_CSS: &str = "/* 样式内嵌于各页面 <style>（页面级自足，无共享文件） */\n";

/// 桥接演示脚本：ready 握手对齐 shell 协议（npui-ready / npui-ticket——
/// 本页无 WSAPI 消费面，握手只为协议一致性；shell 收 ready 回投票据，页面
/// 收到即完成兑换即可）。渲染逻辑：把服务端嵌入的 `window.__NP_STATUS__`
/// 快照投影成键值表格。
const UI_APP_JS: &str = r#"(function () {
  var section = 'overview';
  try { section = (location.hash || '#/overview').replace(/^#\//, '') || 'overview'; } catch (e) {}
  document.getElementById('section').textContent = '分区: ' + section;
  // ready 握手（shell 协议对齐；插件名 = 宿主注册名 plugin_gouchen）。
  var tries = 0;
  var timer = setInterval(function () {
    parent.postMessage({ type: 'npui-ready', plugin: 'plugin_gouchen' }, '*');
    if (++tries > 120) clearInterval(timer);
  }, 500);
  window.addEventListener('message', function (ev) {
    if ((ev.data || {}).type === 'npui-ticket') { clearInterval(timer); }
  });
  // 快照投影（np_ui_resource 服务端渲染嵌入；无快照 = 诚实占位）。
  var st = window.__NP_STATUS__;
  var grid = document.getElementById('grid');
  if (!st) { grid.innerHTML = '<dt class="muted">快照缺席</dt><dd class="muted">np_status 未返回（插件未初始化？）</dd>'; return; }
  Object.keys(st).forEach(function (k) {
    var dt = document.createElement('dt'); dt.textContent = k;
    var dd = document.createElement('dd'); dd.textContent = JSON.stringify(st[k]);
    if (k === 'emergency') { dd.className = st[k] ? 'frozen' : 'ok'; }
    grid.appendChild(dt); grid.appendChild(dd);
  });
})();
"#;

/// 构建 index.html：现取 `np_status` 快照嵌入模板（服务端渲染；每请求
/// 重取——刷新页面即新快照）。未初始化态（state() = None）嵌 null，页面
/// 诚实占位不假装成功。
fn ui_index_html() -> String {
    let snapshot = state()
        .map(status_payload)
        .map(|v| v.to_string())
        .unwrap_or_else(|| "null".to_string());
    UI_INDEX_TEMPLATE.replace("__NP_STATUS__", &format!("window.__NP_STATUS__ = {snapshot};"))
}

/// 资源名 → NpUiResource JSON 信封（base64 上行）；未知名 = None（宿主 404）。
fn ui_resource_payload(name: &str) -> Option<String> {
    let (mime, body): (&str, String) = match name {
        "index.html" => ("text/html", ui_index_html()),
        "about.html" => ("text/html", UI_ABOUT_HTML.to_string()),
        "style.css" => ("text/css", UI_STYLE_CSS.to_string()),
        "app.js" => ("application/javascript", UI_APP_JS.to_string()),
        _ => return None,
    };
    use base64::Engine as _;
    let envelope = native_plugin::NpUiResource {
        mime: mime.to_string(),
        data_base64: base64::engine::general_purpose::STANDARD.encode(body),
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

// ---------------------------------------------------------------------------
// 工具面导出（5 符号可选；v1 同步-only = 3 符号，job 符号缺席见模块 doc）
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
        // ctx_json 只读透传（契约：NpToolContext 投影，无凭据）——P0.5
        // 无会话语义消费面，P1 工具按需读取。
        let _ctx = unsafe { read_c(ctx_json) }.unwrap_or_default();
        let result = dispatch_tool(st, &name, &args);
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
