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

    // ---- LLM 完成（v3 尾插）----
    /// 以 host 配置的杂务模型链完成一次 LLM 调用（v3 尾插；真实调用器经
    /// [`set_llm_complete_invoker`] 装配期注入，未注入 = 诚实报 -4 未接线）。
    ///
    /// `request_json`：`{"lane":"judge|small","messages":[{"role":"user","content":"..."}],"max_tokens":N,"timeout_ms":N}`
    /// （lane 缺省 = judge；messages 至少一条；max_tokens > 0；timeout_ms 0 = 宿主默认）。
    /// `plugin_name`：记账主体——宿主把 usage 写现有账本（键 `plugin:<plugin_name>/llm`）。
    /// `out_response_json`：成功时宿主填响应信封指针；
    /// **调用失败（负返回值）且 error 细节可得时也填**——两种情况都归插件所有，
    /// 必须经 host vtable `free_string` 释放（信封：
    /// `{"content":"...","model":"...","usage":{"input_tokens":N,"output_tokens":N}}`
    /// 或 `{"error":"..."}`）。
    ///
    /// 返回：0=成功；-1=参数无效；-2=响应编码失败；-4=宿主未接线；-5=急停冻结
    /// （estop 闸经 [`set_llm_estop_gate`] 装配期注入）；-6=模型调用失败（error
    /// 细节在 out_response_json）。
    /// **同步阻塞调用**——插件侧不得在异步 executor 线程直呼（spawn_blocking 纪律）。
    pub llm_complete: Option<
        extern "C" fn(
            request_json: *const c_char,
            plugin_name: *const c_char,
            out_response_json: *mut *mut c_char,
        ) -> i32,
    >,

    // ---- 插件自有配置目录（v3 尾插）----
    /// 获取 plugin 专属配置**子目录**（`workspace/config/plugins/<plugin_name>/`），
    /// host 保证目录存在（自动创建）。v3 尾插——配置标准由 host 强制：
    /// `plugin_name` 必须是纯名段（拒绝路径分隔符 / `..` / `.` / Windows
    /// 保留名 / 空白，防插件可控输入越界写宿主文件系统）。
    /// 返回写入字节数（不含 \0），负数为错误码（-1=参数无效，-2=名段非法，
    /// -3=目录创建失败，-4=workspace 基准未就绪）。
    pub get_plugin_owned_config_dir:
        Option<extern "C" fn(plugin_name: *const c_char, buf: *mut c_char, buf_len: usize) -> i32>,

    // ---- 凭据取回（v4 尾插）----
    /// 从宿主凭据 vault 取回秘密原文（v4 尾插）。宿主把 vault 按
    /// `plugin/<注册名>/` 命名空间强制——alias 必须带本插件前缀
    /// （如 `plugin/plugin_example/platform_token`），越界别名宿主侧诚实拒
    /// （跨插件取凭据不给探测面）。
    /// `plugin_name`：记账主体（名段消毒与 [`validate_plugin_dir_name`] 同源）。
    /// out_value：成功时宿主填秘密字符串指针（调用方所有——经 `free_string`
    /// 释放）；失败且细节可得时也填（`{"error":...}` 信封，同样归调用方）。
    /// 返回：0=成功；-1=参数无效（空指针/名段非法/别名越界）；-3=别名不存在；
    /// -4=vault 不可用（未接线/锁定/IO）。
    /// **同步阻塞调用**——插件侧不得在异步 executor 线程直呼（spawn_blocking 纪律）。
    pub secret_get: Option<
        extern "C" fn(
            plugin_name: *const c_char,
            alias: *const c_char,
            out_value: *mut *mut c_char,
        ) -> i32,
    >,

    // ---- 消费方请求投递（v5 尾插）----
    /// 经宿主统一通道反连枢纽向消费方对端进程投递一行请求并等待回复（v5 尾插，
    /// 2026-12-25 桌宠统一通道反连批 B1）。宿主把请求以信封
    /// `{"reqId":N,"line":payload}` 写进该消费方反连连接的下行队列，对端进程的
    /// 响应帧（`{"reqId":N,"reply"|"error"}`）兑现为返回值。
    /// `plugin_name`：路由键——宿主按插件注册名校验路由到对应消费方枢纽
    /// （未注册名 = -6，不跨消费方误路由）。`payload`：原样一行载荷（协议
    /// 语义归插件与对端，宿主零解释）。`timeout_ms`：单超时（同时约束入队
    /// 背压与响应等待）。
    /// out_response：成功时宿主填回复行指针（调用方所有——经 `free_string`
    /// 释放）；失败且细节可得时也填（`{"error":...}` 信封，同样归调用方）。
    /// 返回：0=成功；-1=参数无效；-2=响应编码失败；-4=宿主未接线；-6=请求失败
    /// （无连接/超时/链路丢失，细节在 out_response）。
    /// **同步阻塞调用**——插件侧不得在异步 executor 线程直呼（spawn_blocking 纪律）。
    pub request_consumer: Option<
        extern "C" fn(
            plugin_name: *const c_char,
            payload: *const c_char,
            timeout_ms: u32,
            out_response: *mut *mut c_char,
        ) -> i32,
    >,
}

// ---------------------------------------------------------------------------
// Host-side implementation
// ---------------------------------------------------------------------------

/// 当前 vtable 版本。每新增一批函数 +1。
///
/// 版本史：
/// - v1→v2：decode_png 图像解码槽（plugin-ui webview）；
/// - v2→v3（2026-12-03，Native Plugin ABI 基建轮）：尾插 `llm_complete`
///   （杂务模型链调用 + usage 记账，真实调用器经 [`set_llm_complete_invoker`]
///   装配期注入——nemesis-plugin 不依赖 web 层）+ `get_plugin_owned_config_dir`
///   （每插件配置子目录，host 强制名段消毒）。尾插纪律：旧插件副本读
///   prefix 布局不受影响（`#[repr(C)]` 只追加），version 字段仅作功能
///   支持度判断、无相等闸（三个相等闸全在各插件专属 vtable 的 abi_version）。
/// - v3→v4（2026-12-06，得分物提交通道轮）：尾插 `secret_get`
///   （凭据 vault 按插件命名空间取回，真实调用器经 [`set_secret_get_invoker`]
///   装配期注入——nemesis-plugin 不依赖 vault 实现）。命名空间由 host
///   单点强制：alias 必须带 `plugin/<plugin_name>/` 前缀，越界 = -1。
/// - v4→v5（2026-12-25，桌宠统一通道反连批 B1）：尾插 `request_consumer`
///   （经宿主统一通道反连枢纽向消费方对端进程投递一行请求，真实调用器经
///   [`set_consumer_request_invoker`] 装配期注入——nemesis-plugin 不依赖
///   web 层。`plugin_name` 是路由键：宿主侧按插件注册名校验，未注册名
///   诚实拒绝，不跨消费方误路由）。
pub const HOST_SERVICES_VERSION: u32 = 5;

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

    // Store config dir: workspace/config/plugins/ (单一派生函数)
    let config_dir = native_plugin_config_root(workspace_dir);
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
        decode_png: None,                      // caller must set if available
        llm_complete: Some(host_llm_complete), // 调用器未注入 = 调用时诚实报 -4
        get_plugin_owned_config_dir: Some(host_get_plugin_owned_config_dir),
        secret_get: Some(host_secret_get), // 调用器未注入 = 调用时诚实报 -4
        request_consumer: Some(host_request_consumer), // 调用器未注入 = 调用时诚实报 -4
    }
}

// ---------------------------------------------------------------------------
// v3: LLM 完成调用器注入点（decode_png 同款「caller wires the real impl」）
// ---------------------------------------------------------------------------

/// LLM 完成调用器（gateway 装配期注入）。入参 `(request_json, plugin_name)`，
/// 返回响应信封 JSON 或错误消息。nemesis-plugin 不依赖 web 层——
/// judge 链解析、estop 闸、usage 记账全部住在注入侧（nemesisbot 装载器）。
pub type LlmCompleteInvoker =
    std::sync::Arc<dyn Fn(&str, &str) -> Result<String, String> + Send + Sync>;

static LLM_COMPLETE_INVOKER: OnceLock<parking_lot::RwLock<Option<LlmCompleteInvoker>>> =
    OnceLock::new();

fn llm_invoker_slot() -> &'static parking_lot::RwLock<Option<LlmCompleteInvoker>> {
    LLM_COMPLETE_INVOKER.get_or_init(|| parking_lot::RwLock::new(None))
}

/// 注入/更换 LLM 完成调用器（gateway 装配期调用；None = 摘除，之后
/// `llm_complete` 调用诚实报 -4 未接线）。
pub fn set_llm_complete_invoker(invoker: Option<LlmCompleteInvoker>) {
    *llm_invoker_slot().write() = invoker;
}

/// estop 闸（gateway 装配期注入）：返回 true = 急停冻结中。与调用器分开
/// 注入——闸是「花销闸」（急停不授 LLM 花销，冻结语义），调用器是「能力
/// 面」；闸命中 = 机器可读 -5 码（插件据此区分「冻结勿重试」与「业务失败
/// 可重试」，字符串匹配错误文案是脆弱契约，不给）。
pub type LlmEstopGate = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

static LLM_ESTOP_GATE: OnceLock<parking_lot::RwLock<Option<LlmEstopGate>>> = OnceLock::new();

fn llm_estop_gate_slot() -> &'static parking_lot::RwLock<Option<LlmEstopGate>> {
    LLM_ESTOP_GATE.get_or_init(|| parking_lot::RwLock::new(None))
}

/// 注入/更换 estop 闸（gateway 装配期调用；None = 摘除，之后急停不再经
/// vtable 拦截）。
pub fn set_llm_estop_gate(gate: Option<LlmEstopGate>) {
    *llm_estop_gate_slot().write() = gate;
}

extern "C" fn host_llm_complete(
    request_json: *const c_char,
    plugin_name: *const c_char,
    out_response_json: *mut *mut c_char,
) -> i32 {
    barrier("host_llm_complete", || {
        if request_json.is_null() || plugin_name.is_null() || out_response_json.is_null() {
            return -1;
        }
        let invoker = llm_invoker_slot().read().clone();
        let Some(invoker) = invoker else {
            // 信封留空——未接线无细节可给。
            return -4;
        };
        // estop 闸（接线面之后——未接线是能力缺席与急停无关，冻结的是已装配
        // 能力）。
        let gate = llm_estop_gate_slot().read().clone();
        if let Some(g) = gate
            && g()
        {
            if fill_error_envelope(
                out_response_json,
                "estop engaged（急停冻结中，LLM 花销不授）",
            ) {
                return -5;
            }
            return -2;
        }
        let req = unsafe { CStr::from_ptr(request_json) }
            .to_string_lossy()
            .into_owned();
        let name = unsafe { CStr::from_ptr(plugin_name) }
            .to_string_lossy()
            .into_owned();
        let payload = match invoker(&req, &name) {
            Ok(resp) => resp,
            Err(e) => {
                // 失败信封（{"error":...}）也经宿主分配器，插件 free_string 归还。
                if fill_error_envelope(out_response_json, &e) {
                    return -6;
                }
                return -2;
            }
        };
        match std::ffi::CString::new(payload) {
            Ok(c) => {
                unsafe { *out_response_json = c.into_raw() };
                0
            }
            Err(_) => -2,
        }
    })
    .unwrap_or(HOST_E_PANIC)
}

/// 失败信封填充（`{"error":...}` 经宿主分配器，插件 free_string 归还）。
fn fill_error_envelope(out_response_json: *mut *mut c_char, msg: &str) -> bool {
    let envelope = serde_json::json!({ "error": msg }).to_string();
    match std::ffi::CString::new(envelope) {
        Ok(c) => {
            unsafe { *out_response_json = c.into_raw() };
            true
        }
        Err(_) => false,
    }
}

// ---- v3: 插件自有配置子目录 ----

/// 配置子目录名段校验（单一裁决：插件可控输入决定 host 路径，必须消毒）。
/// 纪律与 image_gen_tool 路径消毒同族：名段字符白名单 + Windows 保留名清单。
/// 原生插件配置根目录（全部插件自有目录的父级）：`<workspace>/config/plugins/`。
/// `build_host_services` 的 vtable 静态根由此派生——自有目录派生
/// （[`native_plugin_owned_config_dir`]）与 vtable 根必须同源，分叉即 bug。
pub fn native_plugin_config_root(workspace_dir: &Path) -> std::path::PathBuf {
    workspace_dir.join("config").join("plugins")
}

/// 插件自有配置目录的**单一派生函数**：`<workspace>/config/plugins/<name>/`。
///
/// `build_host_services`（vtable 的 CONFIG_DIR_PTR 静态根）与
/// `host_get_plugin_owned_config_dir`（运行时按名 join）都必须经由本函数族
/// 派生——宿主侧（如 nemesisbot web_init 为桌宠通道填私有会合路径）与
/// 插件侧（如桌宠壳）各自独立推导时，同名字符串必须得到同一路径，
/// 分叉即 bug（2026-12-25 桌宠属主绑定修复的根锚）。
/// 调用方自行消毒 `plugin_name`（vtable 路径走 [`validate_plugin_dir_name`]）。
pub fn native_plugin_owned_config_dir(
    workspace_dir: &Path,
    plugin_name: &str,
) -> std::path::PathBuf {
    native_plugin_config_root(workspace_dir).join(plugin_name)
}

pub fn validate_plugin_dir_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 64 {
        return false;
    }
    if name == "." || name == ".." {
        return false;
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return false;
    }
    const WINDOWS_RESERVED: [&str; 22] = [
        "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
        "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
    ];
    !WINDOWS_RESERVED.contains(&name)
}

extern "C" fn host_get_plugin_owned_config_dir(
    plugin_name: *const c_char,
    buf: *mut c_char,
    buf_len: usize,
) -> i32 {
    barrier("host_get_plugin_owned_config_dir", || {
        if plugin_name.is_null() || buf.is_null() {
            return -1;
        }
        let name = unsafe { CStr::from_ptr(plugin_name) }.to_string_lossy();
        if !validate_plugin_dir_name(&name) {
            return -2;
        }
        let cfg_ptr = CONFIG_DIR_PTR
            .get()
            .map(|s| s.0)
            .unwrap_or(std::ptr::null_mut());
        if cfg_ptr.is_null() {
            return -4;
        }
        let cfg_root = unsafe { CStr::from_ptr(cfg_ptr) }.to_string_lossy();
        let dir = Path::new(&*cfg_root).join(&*name);
        if std::fs::create_dir_all(&dir).is_err() {
            return -3;
        }
        let cstr = match std::ffi::CString::new(dir.to_str().unwrap_or("")) {
            Ok(c) => c,
            Err(_) => return -3,
        };
        write_cstr_to_buf(cstr.as_ptr(), buf, buf_len)
    })
    .unwrap_or(HOST_E_PANIC)
}

// ---------------------------------------------------------------------------
// v4: 凭据取回调用器注入点（llm_complete 同款「caller wires the real impl」）
// ---------------------------------------------------------------------------

/// vault 查找失败语义（机器可读码跨插件边界稳定锚定：AliasMissing→-3 /
/// Unavailable→-4——错误文案字符串是脆弱契约，不给；细节走 `{"error":...}`
/// 信封与宿主日志）。
pub enum SecretLookupFail {
    /// 别名在 vault 无存储条目。
    AliasMissing,
    /// vault 不可用（后端未开/锁定/解密失败/IO 失败）。
    Unavailable(String),
}

/// 秘密取回调用器（gateway 装配期注入）。入参 `(plugin_name, alias)`，
/// 返回秘密原文或查找失败语义。命名空间强制、vault 读取、审计记账全部
/// 住在注入侧（nemesisbot 装载器）——nemesis-plugin 不依赖 vault 实现。
pub type SecretGetInvoker =
    std::sync::Arc<dyn Fn(&str, &str) -> Result<String, SecretLookupFail> + Send + Sync>;

static SECRET_GET_INVOKER: OnceLock<parking_lot::RwLock<Option<SecretGetInvoker>>> =
    OnceLock::new();

fn secret_invoker_slot() -> &'static parking_lot::RwLock<Option<SecretGetInvoker>> {
    SECRET_GET_INVOKER.get_or_init(|| parking_lot::RwLock::new(None))
}

/// 注入/更换秘密取回调用器（gateway 装配期调用；None = 摘除，之后
/// `secret_get` 调用诚实报 -4 未接线）。
pub fn set_secret_get_invoker(invoker: Option<SecretGetInvoker>) {
    *secret_invoker_slot().write() = invoker;
}

extern "C" fn host_secret_get(
    plugin_name: *const c_char,
    alias: *const c_char,
    out_value: *mut *mut c_char,
) -> i32 {
    barrier("host_secret_get", || {
        if plugin_name.is_null() || alias.is_null() || out_value.is_null() {
            return -1;
        }
        let name = unsafe { CStr::from_ptr(plugin_name) }.to_string_lossy();
        // 命名空间单点强制（宿主权威）：名段消毒与 get_plugin_owned_config_dir
        // 同源；alias 必须带本插件自己的 `plugin/<名>/` 前缀且前缀后非空——
        // 跨插件/越界别名一律 -1，不给跨插件取凭据的探测面。
        if !validate_plugin_dir_name(&name) {
            return -1;
        }
        let alias_s = unsafe { CStr::from_ptr(alias) }.to_string_lossy();
        let ns = format!("plugin/{name}/");
        if !alias_s.starts_with(&ns) || alias_s.len() <= ns.len() {
            return -1;
        }
        let invoker = secret_invoker_slot().read().clone();
        let Some(invoker) = invoker else {
            // 信封留空——未接线无细节可给。
            return -4;
        };
        let code_and_detail = match invoker(&name, &alias_s) {
            Ok(v) => match std::ffi::CString::new(v) {
                Ok(c) => {
                    unsafe { *out_value = c.into_raw() };
                    return 0;
                }
                Err(_) => (-4, "秘密原文含 NUL 字节，无法经 C ABI 传递".to_string()),
            },
            Err(SecretLookupFail::AliasMissing) => (-3, format!("别名不存在: {alias_s}")),
            Err(SecretLookupFail::Unavailable(d)) => (-4, d),
        };
        // 失败信封（{"error":...}）也经宿主分配器，插件 free_string 归还；填充
        // 失败不改变失败码（信封是细节增益不是语义面）。
        let _ = fill_error_envelope(out_value, &code_and_detail.1);
        code_and_detail.0
    })
    .unwrap_or(HOST_E_PANIC)
}

// ---------------------------------------------------------------------------
// v5: 消费方请求投递调用器注入点（llm_complete 同款「caller wires the real impl」）
// ---------------------------------------------------------------------------

/// 消费方请求投递调用器（gateway 装配期注入）。入参 `(plugin_name, payload,
/// timeout_ms)`，返回回复行或错误消息。nemesis-plugin 不依赖 web 层——
/// 反连枢纽（ConsumerHub）、消费方路由校验、超时全部住在注入侧
/// （nemesisbot 装配器）。
pub type ConsumerRequestInvoker =
    std::sync::Arc<dyn Fn(&str, &str, u64) -> Result<String, String> + Send + Sync>;

static CONSUMER_REQUEST_INVOKER: OnceLock<parking_lot::RwLock<Option<ConsumerRequestInvoker>>> =
    OnceLock::new();

fn consumer_request_invoker_slot() -> &'static parking_lot::RwLock<Option<ConsumerRequestInvoker>> {
    CONSUMER_REQUEST_INVOKER.get_or_init(|| parking_lot::RwLock::new(None))
}

/// 注入/更换消费方请求投递调用器（gateway 装配期调用；None = 摘除，之后
/// `request_consumer` 调用诚实报 -4 未接线）。多消费方路由（未来第三 UI）
/// 由注入侧闭包内部按 `plugin_name` 分发——本槽恒单调用器。
pub fn set_consumer_request_invoker(invoker: Option<ConsumerRequestInvoker>) {
    *consumer_request_invoker_slot().write() = invoker;
}

extern "C" fn host_request_consumer(
    plugin_name: *const c_char,
    payload: *const c_char,
    timeout_ms: u32,
    out_response: *mut *mut c_char,
) -> i32 {
    barrier("host_request_consumer", || {
        if plugin_name.is_null() || payload.is_null() || out_response.is_null() {
            return -1;
        }
        let invoker = consumer_request_invoker_slot().read().clone();
        let Some(invoker) = invoker else {
            // 信封留空——未接线无细节可给。
            return -4;
        };
        let name = unsafe { CStr::from_ptr(plugin_name) }
            .to_string_lossy()
            .into_owned();
        let line = unsafe { CStr::from_ptr(payload) }
            .to_string_lossy()
            .into_owned();
        match invoker(&name, &line, timeout_ms as u64) {
            Ok(resp) => match std::ffi::CString::new(resp) {
                Ok(c) => {
                    unsafe { *out_response = c.into_raw() };
                    0
                }
                Err(_) => -2,
            },
            Err(e) => {
                // 失败信封（{"error":...}）也经宿主分配器，插件 free_string 归还。
                if fill_error_envelope(out_response, &e) {
                    -6
                } else {
                    -2
                }
            }
        }
    })
    .unwrap_or(HOST_E_PANIC)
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

/// 并行分片段大小（8MiB——71MB 级档案拆 ~9 段帽 8 路并发；节流路径上
/// 每路独立拿吞吐，长连接失速脆弱性按分片粒度消解）。
const PLUGIN_DOWNLOAD_SEGMENT_BYTES: u64 = 8 * 1024 * 1024;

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
/// 走 [`nemesis_http_pool::pool::ConnectionPool::download_file_capped_parallel`]：
/// 并行分片 + 长预算 client（默认 1h 封顶）+ Content-Range 总长预检 +
/// 段帽双闸。服务器不支持 Range 时方法内部回落单连接 lenient（语义零
/// 损失）。分片对策背景：单连接拉 71MB 级档案在本网络反复失速（30s/
/// 600s/693s 三次三形态），多路并发各自拿满每路吞吐。
fn host_download_file_impl(url: &str, dest_path: &str, max_bytes: u64) -> i32 {
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(_) => return -2,
    };

    let pool = nemesis_http_pool::pool::shared_pool();
    match rt.block_on(pool.download_file_capped_parallel(
        url,
        dest_path,
        max_bytes,
        PLUGIN_DOWNLOAD_SEGMENT_BYTES,
    )) {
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
