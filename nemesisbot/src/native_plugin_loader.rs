//! 通用原生插件装载器（Native Plugin ABI / `np_` 符号族——C-ABI 解冻第五例：
//! 参数化装载 mechanics + estop 桥）。
//!
//! 与 bespoke 装载臂（vm_display / roaming / mail / resources）的关系：那些
//! 是「宿主调插件」的专属服务面，一家一套符号、互不通用；本装载器装的是
//! 实现 [`nemesis_plugin::native_plugin`] **通用契约**的插件——生命周期
//! 7 符号必备 + 可选工具面 5 符号（agent 工具全名 `<prefix>_<bare>` 由
//! 前缀参数拼装，契约与装载器不硬编码任何具体插件名）。装载纪律与 bespoke
//! 臂同源，policy 与 mechanics 分层：
//!
//! - **policy（闸）归 [`crate::plugins::native_plugins`] 统一闸**：名册开关
//!   （`config.plugin.native.json`）+ 三态签名矩阵——本装载器不重建开关
//!   与签名裁决，消费 [`gate_load`]（生产臂形态）/[`gate_load_path`]
//!   （自带查找规则的装载点/测试夹具形态——enforce 验的就是给定文件）。
//! - **mechanics（装载链）在本模块**，任一步失败 = 诚实拒绝 + error 留痕，
//!   绝不静默降级：
//!   1. dlopen → `Box::leak`（进程生命周期——插件持 runtime/线程，unload
//!      活着的东西是 UB，bespoke 臂同款）；
//!   2. `np_abi_version()` 双向闸 host 半边（≠ [`NATIVE_PLUGIN_ABI_VERSION`]
//!      即拒载；init 内插件侧再校验宿主 vtable——双向）；
//!   3. 生命周期 7 符号解析（缺一即拒，不做部分装载）；工具面 5 符号按
//!      存在性解析 + [`NativePluginHandle::tool_face_error`] 一致性校验
//!      （破损 = 整体拒载——**不做「纯生命周期降级」静默缩水**）；
//!   4. `np_init(host_vtable, config_json)`（v3 vtable 恒填 llm_complete /
//!      get_plugin_owned_config_dir；真实 llm 调用器经
//!      [`nemesis_plugin::set_llm_complete_invoker`] 装配期注入，未注入 =
//!      插件调用时诚实报未接线）；
//!   5. `np_start()`（常驻服务启动；失败 = shutdown 回滚 + 拒载）；
//!   6. 工具面在场则 `np_tools_list()` 解析校验（失败 = shutdown 回滚 +
//!      拒载）；
//!   7. UI 面（v2）在场则 `np_ui_manifest()` 装载期调用一次 + 解析校验
//!      缓存（失败 = shutdown 回滚 + 拒载；资源 `np_ui_resource` 按需
//!      FFI 取用 + 宿主进程级缓存，见 [`call_ui_resource`]）；
//!   8. 句柄 + 工具清单 + UI 面落 [`REGISTRY`]（幂等：已装载直接成功）。
//!
//! estop：[`spawn_estop_bridge`]——每插件一个 watcher 任务订阅
//! EstopState watch（WASM `spawn_estop_watcher` 同构时序：先订阅后读初值、
//! 初值读 AtomicBool），状态翻转 → `spawn_blocking` 调 `np_emergency_stop`，
//! 送达留痕。**通知即移交责任**（契约同文）：宿主保证通知可达并留痕，
//! 通知后停不住是插件侧缺陷——如实 error 上报，宿主不做兜底强杀。
//!
//! 停机：[`shutdown_all`]（gateway 进程终态链）——逐插件 `np_shutdown`
//! （幂等）；**不 unload 库**。
//!
//! 可选符号缺席的判定口径：dlopen 成功后的符号查找错误实际只有「不存在」
//! 一种（Windows GetProcAddress / Unix dlsym）——一律按 None 处理；真
//! 破损会在 [`NativePluginHandle::tool_face_error`] 一致性校验处诚实暴露，
//! 不会静默缩水。

use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use nemesis_config::plugins_native::NativePluginId;
use nemesis_plugin::native_plugin::{
    NATIVE_PLUGIN_ABI_VERSION, NP_ABI_VERSION_SYMBOL, NP_EMERGENCY_STOP_SYMBOL, NP_ERR_INTERNAL,
    NP_FREE_STRING_SYMBOL, NP_INIT_SYMBOL, NP_JOB_CANCEL_SYMBOL, NP_JOB_POLL_SYMBOL,
    NP_PLUGIN_NAME_SYMBOL, NP_SHUTDOWN_SYMBOL, NP_START_SYMBOL, NP_STATUS_SYMBOL, NP_STOP_SYMBOL,
    NP_TOOL_EXECUTE_SYMBOL, NP_TOOLS_LIST_SYMBOL, NP_UI_MANIFEST_SYMBOL, NP_UI_RESOURCE_SYMBOL,
    NpAbiVersionFn, NpEmergencyStopFn, NpFreeStringFn, NpInitFn, NpJobCancelFn, NpJobPollFn,
    NpPluginNameFn, NpShutdownFn, NpStartFn, NpStatusFn, NpStopFn, NpToolExecuteFn, NpToolsListFn,
    NpUiManifestFn, NpUiResourceFn,
};
use nemesis_plugin::{
    NativePluginHandle, NpToolDescriptor, NpUiManifest, NpUiResource, parse_ui_manifest,
    validate_bare_name, validate_ui_resource_name,
};

use crate::plugins::native_plugins::{GateOutcome, GateSignature, gate_load_path};

/// 装载结果（roaming 同款四态 + 纯轨缺省态）。`Loaded`/`Rejected` 携带
/// 注册名/拒因供调用方留痕与测试断言（测试态 + 纯轨循环消费）。
#[derive(Debug, Clone)]
pub enum NativeLoadOutcome {
    /// 库文件缺席（常态，静默——降级路径由调用方决定）。
    Absent,
    /// 装载成功（携带注册名）。
    Loaded(String),
    /// 在场但装载被拒（签名/ABI/符号面/init/start/清单失败——原因已留痕）。
    Rejected(String),
    /// 名册开关停用（`config.plugin.native.json`，关了就是不装）。
    DisabledBySwitch,
    /// 纯轨缺省不装载（键缺席 + 签名锚定缺省不启用——「缺省不装」是
    /// 纪律不是故障；gate 侧已 info 留痕）。
    DefaultOff,
}

// ---------------------------------------------------------------------------
// 注册表（多插件通用装载——bespoke 臂的单 HANDLE 槽在此泛化为按名册表）
// ---------------------------------------------------------------------------

/// UI 资源缓存条目（解码后字节 + mime；进程生命周期——插件永不 unload，
/// 缓存无失效语义）。
#[derive(Debug, Clone)]
pub struct CachedResource {
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// UI 面（v2 契约可选面）：清单装载期解析缓存 + 资源按需取用后的进程级
/// 缓存。`Arc` 共享（`LoadedNativePlugin` 克隆共享同一份缓存——快照语义
/// 不复制资源字节）。
#[derive(Debug, Clone)]
pub struct PluginUiFace {
    pub manifest: NpUiManifest,
    resources: std::sync::Arc<parking_lot::RwLock<BTreeMap<String, CachedResource>>>,
}

impl PluginUiFace {
    /// 读缓存（None = miss，调用方走 FFI 取用）。
    fn cache_get(&self, name: &str) -> Option<CachedResource> {
        self.resources.read().get(name).cloned()
    }

    /// 写缓存（FFI 取用成功后）。
    fn cache_put(&self, name: &str, res: CachedResource) {
        self.resources.write().insert(name.to_string(), res);
    }
}

/// 装载成功的插件快照。句柄是 Copy fn 指针，指向 Box::leak 的库——进程
/// 生命周期有效（契约纪律：永不 unload）。
#[derive(Debug, Clone)]
pub struct LoadedNativePlugin {
    /// 注册名（装载 id 的 `NativePluginId::id()`）。
    pub name: String,
    /// agent 面工具全名前缀（`<prefix>_<bare>`，工具面插件消费）。
    pub prefix: String,
    /// 装载的库文件路径（enforce 态验签的就是它——与闸同文件）。
    pub path: PathBuf,
    /// 插件侧 ABI 版本（双向闸通过后的留档）。
    pub abi_version: u32,
    pub handle: NativePluginHandle,
    /// 工具面清单（装载期 `np_tools_list` 解析校验产物；纯生命周期插件
    /// = 空表）。
    pub tools: Vec<NpToolDescriptor>,
    /// UI 面（v2；无 UI 插件 = None——通用形态，不 gate 任何 feature）。
    pub ui: Option<PluginUiFace>,
    /// 装载闸签名裁定（P0.7 UI 直调信任阶梯消费：只有 Valid 静默信
    /// 自声明；Abnormal/Dormant 逐启动显式信）。
    pub signature: GateSignature,
    /// 装载轨道（P0.7 纯轨面判别的单一真相源——装载核亲知，不做名字
    /// 猜测：名册目录 ALL 与枚举成员集不同（夹具刻意不在册），按名解析
    /// 会把混合轨夹具误判成纯轨）。
    pub track: LoadTrack,
}

/// 装载轨道（P0.7）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadTrack {
    /// 混合轨：名册枚举点名装载（生产名册 + 夹具；prefix 显式传入）。
    Mixed,
    /// 纯轨：目录扫描自动发现装载（`plugin_<name>` 库文件——Windows
    /// `plugin_<name>.dll` / Unix `libplugin_<name>.so`——+ `np_plugin_name`
    /// 自报派生前缀 + 文件名一致性闸）。
    Pure,
}

static REGISTRY: OnceLock<parking_lot::RwLock<BTreeMap<String, LoadedNativePlugin>>> =
    OnceLock::new();

fn registry() -> &'static parking_lot::RwLock<BTreeMap<String, LoadedNativePlugin>> {
    REGISTRY.get_or_init(|| parking_lot::RwLock::new(BTreeMap::new()))
}

/// 装载互斥闸（mail 同款纪律）：装配点与（未来）热装载入口都会进装载链，
/// 幂等检查防不了两个并发首装同时过检查后双跑 init/start——锁罩全链。
/// 临界区含 FFI（毫秒级，正确性优先）；锁内无重入路径。
static LOAD_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// 已装载快照（`None` = 未装载——缺席/开关关/装载被拒）。
pub fn loaded(name: &str) -> Option<LoadedNativePlugin> {
    registry().read().get(name).cloned()
}

/// 全部已装载插件快照（注册名序）。
pub fn list_loaded() -> Vec<LoadedNativePlugin> {
    registry().read().values().cloned().collect()
}

/// 全部带 UI 面的已装载插件快照（注册名序）——`plugins.ui.list` WSAPI 与
/// 前端 shell 消费（通用面，不 gate 任何 feature）。
pub fn list_ui_plugins() -> Vec<LoadedNativePlugin> {
    registry()
        .read()
        .values()
        .filter(|e| e.ui.is_some())
        .cloned()
        .collect()
}

/// 查前缀占用者（None = 空闲）。装载链入册前的互踩闸消费。
fn prefix_owner(prefix: &str) -> Option<String> {
    registry()
        .read()
        .values()
        .find(|e| e.prefix == prefix)
        .map(|e| e.name.clone())
}

// ---------------------------------------------------------------------------
// 宿主 vtable（v3——进程生命周期静态，Box::leak 一次）
// ---------------------------------------------------------------------------

/// 宿主 v3 vtable。`build_host_services` 内部 OnceLock 静态先到先得
/// （workspace 全进程单值——gateway 单工作区是常态；多 workspace 测试以
/// 先建者为准，host_services 测试同款已知情竞态）。gateway 若已为
/// plugin-ui 构建过同 workspace 的 vtable，此处静态 set 为 no-op（同值）。
static HOST_VTABLE: OnceLock<&'static nemesis_plugin::HostServices> = OnceLock::new();

fn host_vtable(workspace: &Path) -> &'static nemesis_plugin::HostServices {
    HOST_VTABLE.get_or_init(|| Box::leak(Box::new(nemesis_plugin::build_host_services(workspace))))
}

/// 读插件返回的 C 字符串并经 `np_free_string` 归还（所有权纪律：插件分配、
/// 插件的 free 释放）。NULL = None。
fn take_plugin_string(h: &NativePluginHandle, ptr: *mut c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(ptr) }
        .to_string_lossy()
        .into_owned();
    if let Some(free) = h.free_string {
        unsafe { free(ptr) };
    }
    Some(s)
}

// ---------------------------------------------------------------------------
// 装载主流程（mechanics）
// ---------------------------------------------------------------------------

/// 纯轨文件侧身份词干（文件名一致性闸的「文件半边」）：平台归一词干
/// （[`nemesis_utils::plugin_library_stem`]——Unix 产物 `libplugin_<name>.so`
/// 的身份是 `plugin_<name>`，与候选扫描同一映射；按原始词干比对则 Unix 上
/// 自家产物恒判不一致）。空词干 = 无法解析 = Err。平台参数化形态供任意
/// 平台的单测钉 Unix 分支。
fn pure_identity_stem_on(file_name: &str, unix: bool) -> Result<String, String> {
    let stem = nemesis_utils::plugin_library_stem_on(file_name, unix);
    if stem.is_empty() {
        Err("库文件名无法解析出词干（纯轨要求 plugin_<name> 命名）".to_string())
    } else {
        Ok(stem)
    }
}

/// 装载 mechanics（闸已过的单插件装载链）。`name` = 注册表键，`prefix` =
/// agent 面工具全名前缀——`Some(p)` = 混合轨形态（调用方点名前缀）；
/// `None` = **纯轨形态**（P0.7）：`np_plugin_name` 必读派生前缀（身份
/// 核验先于 `np_init`——一切插件副作用之前）+ 文件名词干一致性闸
/// （`plugin_<name>` 命名）。失败 = Err（原因已留痕由调用方写日志）。
fn load_core(
    name: &str,
    path: &Path,
    prefix: Option<&str>,
    workspace: &Path,
    config_json: &str,
) -> Result<LoadedNativePlugin, String> {
    // ---- 注册名 / 前缀校验（同一词表：[a-z0-9_-]+ ≤64；先于一切 FFI）。
    //      纯轨前缀派生自插件自报（FFI 后），词表校验随派生点走。 ----
    validate_bare_name(name).map_err(|e| format!("注册名非法: {e}"))?;
    if let Some(p) = prefix {
        validate_bare_name(p).map_err(|e| format!("工具面前缀非法: {e}"))?;
    }
    // config_json 的 NUL 在 dlopen 之前拦截（fail fast，不留半装载库）。
    let cfg_c = CString::new(config_json).map_err(|_| "config_json 含 NUL 字节".to_string())?;

    // ---- dlopen（进程生命周期，Box::leak 刻意泄漏） ----
    let lib = unsafe { libloading::Library::new(path) }
        .map_err(|e| format!("库加载失败（{}）：{e}", path.display()))?;
    let lib: &'static libloading::Library = Box::leak(Box::new(lib));

    // ---- 符号解析 ----
    // 生命周期 7 符号必备（缺一即拒——ABI 冻结面不做部分装载）；工具面
    // 5 符号可选（缺席 = None，一致性由 tool_face_error 校验兜住）。
    macro_rules! need_sym {
        ($sym:expr, $ty:ty) => {
            match unsafe { lib.get::<$ty>($sym.as_bytes()) } {
                Ok(s) => *s,
                Err(e) => {
                    return Err(format!(
                        "插件缺 {} 导出（ABI v{} 冻结面不完整）：{e}",
                        $sym, NATIVE_PLUGIN_ABI_VERSION
                    ));
                }
            }
        };
    }
    macro_rules! opt_sym {
        ($sym:expr, $ty:ty) => {
            match unsafe { lib.get::<$ty>($sym.as_bytes()) } {
                Ok(s) => Some(*s),
                Err(_) => None, // 见模块文档「可选符号缺席的判定口径」
            }
        };
    }

    // ---- 双向闸 host 半边：abi_version 先查 ----
    let abi_version: NpAbiVersionFn = need_sym!(NP_ABI_VERSION_SYMBOL, NpAbiVersionFn);
    let plugin_abi = abi_version();
    if plugin_abi != NATIVE_PLUGIN_ABI_VERSION {
        return Err(format!(
            "插件 ABI 版本不匹配：插件 v{plugin_abi}，宿主 v{NATIVE_PLUGIN_ABI_VERSION}\
             （升级或降级插件到匹配版本）"
        ));
    }

    let handle = NativePluginHandle {
        abi_version,
        init: need_sym!(NP_INIT_SYMBOL, NpInitFn),
        start: need_sym!(NP_START_SYMBOL, NpStartFn),
        stop: need_sym!(NP_STOP_SYMBOL, NpStopFn),
        status: need_sym!(NP_STATUS_SYMBOL, NpStatusFn),
        shutdown: need_sym!(NP_SHUTDOWN_SYMBOL, NpShutdownFn),
        emergency_stop: need_sym!(NP_EMERGENCY_STOP_SYMBOL, NpEmergencyStopFn),
        tools_list: opt_sym!(NP_TOOLS_LIST_SYMBOL, NpToolsListFn),
        tool_execute: opt_sym!(NP_TOOL_EXECUTE_SYMBOL, NpToolExecuteFn),
        job_poll: opt_sym!(NP_JOB_POLL_SYMBOL, NpJobPollFn),
        job_cancel: opt_sym!(NP_JOB_CANCEL_SYMBOL, NpJobCancelFn),
        free_string: opt_sym!(NP_FREE_STRING_SYMBOL, NpFreeStringFn),
        ui_manifest: opt_sym!(NP_UI_MANIFEST_SYMBOL, NpUiManifestFn),
        ui_resource: opt_sym!(NP_UI_RESOURCE_SYMBOL, NpUiResourceFn),
        plugin_name: opt_sym!(NP_PLUGIN_NAME_SYMBOL, NpPluginNameFn),
    };
    // ---- 工具面一致性（破损 = 整体拒载，不做纯生命周期静默降级） ----
    if let Some(err) = handle.tool_face_error() {
        return Err(format!("工具面契约破损：{err}"));
    }
    // ---- UI 面一致性（v2；破损 = 整体拒载，同工具面纪律） ----
    if let Some(err) = handle.ui_face_error() {
        return Err(format!("UI 面契约破损：{err}"));
    }

    // ---- 前缀解析（纯轨 None 臂）：`np_plugin_name` 必读（纯轨身份符号
    //      ——混合轨可选不消费）。核验链：符号在场 → 非 NULL → 词表合法
    //      → 文件词干一致性（`plugin_<name>` 命名，防改名冒充/错装）。
    //      全部先于 np_init——身份核验先于一切插件副作用。 ----
    let (prefix, track) = match prefix {
        Some(p) => (p.to_string(), LoadTrack::Mixed),
        None => {
            let Some(f) = handle.plugin_name else {
                return Err(
                    "纯轨装载要求 np_plugin_name 导出（纯轨身份符号必读）——缺符号拒载".to_string(),
                );
            };
            let ptr = unsafe { f() };
            let bare = take_plugin_string(&handle, ptr)
                .ok_or_else(|| "np_plugin_name 返回 NULL——纯轨身份缺失，拒载".to_string())?;
            validate_bare_name(&bare)
                .map_err(|e| format!("np_plugin_name 值非法（{bare:?}）: {e}"))?;
            let file = path.file_name().and_then(|s| s.to_str()).ok_or_else(|| {
                "库文件名无法解析出词干（纯轨要求 plugin_<name> 命名）".to_string()
            })?;
            let stem = pure_identity_stem_on(file, cfg!(unix))?;
            if stem != format!("plugin_{bare}") {
                return Err(format!(
                    "文件名与 np_plugin_name 不一致：文件词干 {stem:?}，插件自报 {bare:?}\
                     （要求 plugin_{bare} 形态命名）——拒载"
                ));
            }
            (bare, LoadTrack::Pure)
        }
    };

    // ---- init（配置装载；插件侧校验宿主 vtable version——双向闸） ----
    let rc = unsafe { (handle.init)(host_vtable(workspace), cfg_c.as_ptr()) };
    if rc != 0 {
        return Err(format!(
            "np_init 失败（rc={rc}）：-1 空指针 / -2 ABI 失配 / -3 配置解析失败"
        ));
    }

    // ---- start（常驻服务；失败 = shutdown 回滚 + 拒载） ----
    let rc = (handle.start)();
    if rc != 0 {
        (handle.shutdown)();
        return Err(format!("np_start 失败（rc={rc}）——已回滚 shutdown，拒载"));
    }

    // ---- 工具清单（装载期解析校验；失败 = shutdown 回滚 + 拒载） ----
    let tools = match handle.tools_list {
        Some(f) => {
            let ptr = unsafe { f() };
            let Some(raw) = take_plugin_string(&handle, ptr) else {
                (handle.shutdown)();
                return Err("np_tools_list 返回 NULL——已回滚 shutdown，拒载".to_string());
            };
            match nemesis_plugin::parse_tools_list(&raw) {
                Ok(t) => t,
                Err(e) => {
                    (handle.shutdown)();
                    return Err(format!("tools_list 校验失败（已回滚 shutdown，拒载）: {e}"));
                }
            }
        }
        None => Vec::new(),
    };

    // ---- 异步面一致性：async 工具在场则轮询/取消符号必备（否则受理后无
    //      取回通路 = 半截流程；装载期整体拒载，同工具面纪律） ----
    if tools.iter().any(|d| d.mode == "async")
        && (handle.job_poll.is_none() || handle.job_cancel.is_none())
    {
        (handle.shutdown)();
        return Err(
            "存在 async 工具但 np_job_poll / np_job_cancel 缺席——异步面契约破损（已回滚 shutdown，拒载）"
                .to_string(),
        );
    }

    // ---- UI 面（v2）：清单装载期调用一次 + 解析校验缓存（失败 = shutdown
    //      回滚 + 拒载；ui_face_error 已保证 manifest/resource/free 三位齐
    //      全，此处只管 manifest 内容诚实性） ----
    let ui = match handle.ui_manifest {
        Some(f) => {
            let ptr = unsafe { f() };
            let Some(raw) = take_plugin_string(&handle, ptr) else {
                (handle.shutdown)();
                return Err("np_ui_manifest 返回 NULL——已回滚 shutdown，拒载".to_string());
            };
            match parse_ui_manifest(&raw) {
                Ok(m) => Some(PluginUiFace {
                    manifest: m,
                    resources: std::sync::Arc::new(parking_lot::RwLock::new(BTreeMap::new())),
                }),
                Err(e) => {
                    (handle.shutdown)();
                    return Err(format!(
                        "ui manifest 校验失败（已回滚 shutdown，拒载）: {e}"
                    ));
                }
            }
        }
        None => None,
    };

    Ok(LoadedNativePlugin {
        name: name.to_string(),
        prefix,
        path: path.to_path_buf(),
        abi_version: plugin_abi,
        handle,
        tools,
        ui,
        // 占位——闸的裁定由 load_with_gate 落快照（load_core 看不到闸）。
        signature: GateSignature::Dormant,
        track,
    })
}

// ---------------------------------------------------------------------------
// 装载入口（policy 闸 + mechanics）
// ---------------------------------------------------------------------------

/// 统一收尾：gate 裁决 → 幂等检查 → mechanics → 注册表落槽。`name` =
/// 注册表键（混合轨 = `NativePluginId::id()`；纯轨 = 文件词干
/// `plugin_<name>`）；`prefix` = `Some` 混合轨点名 / `None` 纯轨自报派生。
fn load_with_gate(
    name: &str,
    outcome: GateOutcome,
    workspace: &Path,
    config_json: &str,
    prefix: Option<&str>,
) -> NativeLoadOutcome {
    match outcome {
        GateOutcome::DisabledBySwitch => NativeLoadOutcome::DisabledBySwitch,
        GateOutcome::DefaultOff => {
            tracing::info!(
                target: "native_plugin",
                "[{name}] 缺省不装载（无用户开关意志 + 签名未验过编译期根 Valid——如需启用请置开关）"
            );
            NativeLoadOutcome::DefaultOff
        }
        GateOutcome::BlockedBySignature(reason) => {
            let msg = format!("签名策略拦截：{reason}");
            tracing::error!(target: "native_plugin", "[{name}] {msg}");
            NativeLoadOutcome::Rejected(msg)
        }
        GateOutcome::Allow { path, signature } => {
            let Some(path) = path else {
                return NativeLoadOutcome::Absent;
            };
            let _serial = LOAD_LOCK.lock();
            if let Some(existing) = loaded(name) {
                // 幂等只对**同路径重入**成立：显式路径装载 = 调用方点名
                // 「装这个文件」，同名插件已从别处在册时静默顶回旧实例 =
                // 路径参数被无视（诚实性缺口，全量套件实录暴露）。不同路径
                // = 配置矛盾，拒载点名两边的来源。
                if existing.path == path {
                    return NativeLoadOutcome::Loaded(name.to_string()); // 真幂等：不重复 dlopen
                }
                let msg = format!(
                    "插件 {name} 已在册（来源 {}），显式路径 {} 装载拒绝——同名不同路径是配置矛盾（装载即常驻，无运行期换路径）",
                    existing.path.display(),
                    path.display()
                );
                tracing::error!(target: "native_plugin", "[{name}] {msg}");
                return NativeLoadOutcome::Rejected(msg);
            }
            match load_core(name, &path, prefix, workspace, config_json) {
                Ok(mut entry) => {
                    // 签名裁定随闸落快照（闸验的就是这个文件——单一真相源，
                    // UI 直调信任阶梯零二次验签）。
                    entry.signature = signature;
                    // 前缀占用闸（工具名互踩防线）：注册名唯一之外，前缀也
                    // 必须唯一——两插件同前缀 = agent 面工具名 `<prefix>_<bare>`
                    // 互踩，后注册者静默覆盖前者的供给面。装配点自律之外，
                    // 装载链兜底诚实拒载（load_core 已 init/start 的实例回滚）。
                    // 纯轨前缀在 load_core 内派生——消费 entry.prefix 单源。
                    if let Some(other) = prefix_owner(&entry.prefix) {
                        (entry.handle.shutdown)();
                        let msg = format!(
                            "工具面前缀 {} 已被插件 {other} 占用（同前缀双插件 = 工具名互踩）——拒载",
                            entry.prefix
                        );
                        tracing::error!(target: "native_plugin", "[{name}] {msg}");
                        return NativeLoadOutcome::Rejected(msg);
                    }
                    let abi = entry.abi_version;
                    match registry().write().insert(entry.name.clone(), entry) {
                        Some(_) => NativeLoadOutcome::Loaded(name.to_string()), // 并发竞态：先到者已落槽，等价成功
                        None => {
                            tracing::info!(
                                target: "native_plugin",
                                "[{name}] 装载成功（ABI v{abi}）：{}",
                                path.display()
                            );
                            NativeLoadOutcome::Loaded(name.to_string())
                        }
                    }
                }
                Err(e) => {
                    tracing::error!(target: "native_plugin", "[{name}] 装载被拒：{e}");
                    NativeLoadOutcome::Rejected(e)
                }
            }
        }
    }
}

/// 路径感知装载（自带查找规则的装载点 / 测试夹具形态）：policy 仍走统一
/// 闸的 [`gate_load_path`]——enforce 态验的就是本路径，与实际装载同文件
/// （「验了 A 装 B」的解耦在闸侧已封死，本入口保持同源）。
#[allow(dead_code)] // 夹具全链验证（⑥/P0 验收）消费；先行落位
pub fn gated_load_at_path(
    id: NativePluginId,
    path: &Path,
    config_dir: &Path,
    workspace: &Path,
    config_json: &str,
    prefix: &str,
) -> NativeLoadOutcome {
    load_with_gate(
        id.id(),
        gate_load_path(config_dir, id, Some(path)),
        workspace,
        config_json,
        Some(prefix),
    )
}

// ---------------------------------------------------------------------------
// 纯轨装载循环（P0.7 基建通用化：任意 plugin_<name> 库文件 + 一行开关 = 插件）
// ---------------------------------------------------------------------------

/// 纯轨装载循环：扫描 exe 旁 `plugins/` 的 `plugin_<name>` 候选（非混合
/// 名册库文件，[`crate::plugins::native_plugins::scan_pure_candidates`]——文件名按
/// 平台归一，Windows `plugin_<name>.dll` / Unix `libplugin_<name>.so`），
/// 逐个过纯轨闸（三态开关 + 签名锚定缺省）装载。注册名 = 开关键 = 文件
/// 身份词干 `plugin_<name>`；工具前缀 = 插件自报 `np_plugin_name`
/// （load_core 内一致性闸保证 = 裸名）。已装载同名 = 幂等跳过（防与显式
/// 臂双装）。返回逐候选 `(注册名, 结果)` 供装配点留痕；返回序 = 扫描序
/// （稳定）。
pub fn load_pure_track(
    config_dir: &Path,
    workspace: &Path,
    config_json: &str,
    exe_dir: &Path,
) -> Vec<(String, NativeLoadOutcome)> {
    let mut results = Vec::new();
    for (path, bare) in crate::plugins::native_plugins::scan_pure_candidates(exe_dir) {
        let name = format!("plugin_{bare}");
        if loaded(&name).is_some() {
            results.push((name.clone(), NativeLoadOutcome::Loaded(name)));
            continue;
        }
        let outcome = load_with_gate(
            &name,
            crate::plugins::native_plugins::gate_load_pure(config_dir, &name, Some(&path)),
            workspace,
            config_json,
            None,
        );
        results.push((name, outcome));
    }
    results
}

// ---------------------------------------------------------------------------
// estop 桥（③：watch 订阅 → np_emergency_stop）
// ---------------------------------------------------------------------------

/// 单次送达（FFI 走 spawn_blocking + 送达留痕）。兑现失败 = error 上报
/// （通知即移交责任——宿主不兜底强杀）。
async fn deliver_estop(h: NativePluginHandle, name: &str, engaged: bool) {
    let rc = tokio::task::spawn_blocking(move || (h.emergency_stop)(engaged as c_int))
        .await
        .unwrap_or(NP_ERR_INTERNAL); // join 失败（任务 panic）按内部错误计
    match rc {
        0 => tracing::info!(
            target: "native_plugin",
            "[{name}] estop 通知已送达（{}）",
            if engaged { "冻结" } else { "恢复" }
        ),
        rc => tracing::error!(
            target: "native_plugin",
            "[{name}] np_emergency_stop({engaged}) 兑现失败 rc={rc}\
             ——通知即移交责任（宿主不兜底强杀），插件侧缺陷如实上报"
        ),
    }
}

/// 每插件 estop 桥：订阅 [`nemesis_agent::EstopState`] watch，状态翻转
/// → `np_emergency_stop(on)`。装载成功后由装配点调用（每插件恰一次）。
///
/// 时序与 WASM `spawn_estop_watcher` 同构：**先订阅后读初值**（任何
/// trigger/release 的 send 都有 receiver 记账，无错过窗口）；初值读
/// AtomicBool（watch 零订阅者时 send 不落值——订阅前已急停的历史态只有
/// AtomicBool 承载）；任务开头显式通知一次初始态（两侧无歧义对齐），此后
/// 仅 changed 驱动。句柄进程生命周期有效（永不 unload），任务无须管理。
pub fn spawn_estop_bridge(
    handle: &NativePluginHandle,
    plugin_name: &str,
    estop: &std::sync::Arc<nemesis_agent::EstopState>,
) {
    let mut rx = estop.subscribe(); // 先订阅（无错过窗口）
    let initial = estop.is_engaged(); // 初值读 AtomicBool（非 watch）
    let h = *handle;
    let name = plugin_name.to_string();
    tokio::spawn(async move {
        deliver_estop(h, &name, initial).await;
        while rx.changed().await.is_ok() {
            let engaged = *rx.borrow();
            deliver_estop(h, &name, engaged).await;
        }
        // rx 挂（sender drop = EstopState 已弃）——gateway 进程内不发生；
        // 任务自然结束。
    });
}

// ---------------------------------------------------------------------------
// 消费辅助 / 停机
// ---------------------------------------------------------------------------

/// 读插件运行态 JSON（`np_status`，spawn_blocking + free_string 归还）。
/// `None` = 未装载。`plugins.native.status` 数据源消费（P0.7 通用化：
/// 取代 P0.5 时代的插件专属状态探针）。
///
/// 注：free_string 缺席的纯生命周期插件若 status 返回非空指针，字符串
/// 无法归还——进程生命周期泄漏（量小、插件契约缺陷方向，诚实豁免）。
pub async fn call_status(name: &str) -> Option<Result<String, String>> {
    let entry = loaded(name)?;
    let h = entry.handle;
    Some(
        tokio::task::spawn_blocking(move || {
            let ptr = unsafe { (h.status)() };
            if ptr.is_null() {
                return Err("np_status 返回 NULL".to_string());
            }
            let s = unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned();
            if let Some(free) = h.free_string {
                unsafe { free(ptr) };
            }
            Ok(s)
        })
        .await
        .unwrap_or_else(|e| Err(format!("spawn_blocking join 失败: {e}"))),
    )
}

/// 取一个 UI 资源（缓存优先；miss → spawn_blocking FFI → 解码 → 入缓存）。
/// - `None` = 插件未装载或无 UI 面（调用方诚实 404）；
/// - `Some(Err)` = 资源名非法 / 插件侧拒绝（NULL）/ 坏信封 / 解码失败——
///   全部诚实留痕，不做静默降级。
///
/// 缓存为进程生命周期（插件永不 unload，无失效语义）；成功结果在 FFI 后
/// 入缓存，后续同名片直接命中（静态只读展示面，资源不变性由契约保证——
/// 版本变化 = 插件换版 = 重启装载，缓存天然重置）。
pub async fn call_ui_resource(plugin: &str, name: &str) -> Option<Result<CachedResource, String>> {
    // 资源名词表先于 FFI（fail fast：坏名不进插件）。
    if let Err(e) = validate_ui_resource_name(name) {
        return Some(Err(format!("UI 资源名非法: {e}")));
    }
    let entry = loaded(plugin)?;
    let ui = entry.ui.as_ref()?;
    if let Some(hit) = ui.cache_get(name) {
        return Some(Ok(hit));
    }
    let Some(f) = entry.handle.ui_resource else {
        // ui_face_error 保证 manifest 在场 ⇔ resource 在场；防御性兜底。
        return Some(Err("插件 UI 面缺 np_ui_resource（契约破损）".to_string()));
    };
    let h = entry.handle;
    let cname = match CString::new(name) {
        Ok(c) => c,
        Err(_) => return Some(Err("UI 资源名含 NUL 字节".to_string())),
    };
    let raw = match tokio::task::spawn_blocking(move || -> Result<Option<String>, String> {
        let ptr = unsafe { (f)(cname.as_ptr()) };
        Ok(take_plugin_string(&h, ptr))
    })
    .await
    {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => return Some(Err(e)),
        Err(e) => return Some(Err(format!("spawn_blocking join 失败: {e}"))),
    };
    let Some(raw) = raw else {
        return Some(Err(format!(
            "np_ui_resource({name}) 返回 NULL——资源不存在（插件侧拒绝）"
        )));
    };
    let envelope = match NpUiResource::parse(&raw) {
        Ok(v) => v,
        Err(e) => return Some(Err(format!("ui resource 信封校验失败（{name}）: {e}"))),
    };
    let bytes = {
        use base64::Engine as _;
        match base64::engine::general_purpose::STANDARD.decode(&envelope.data_base64) {
            Ok(b) => b,
            Err(e) => return Some(Err(format!("ui resource base64 解码失败（{name}）: {e}"))),
        }
    };
    let cached = CachedResource {
        mime: envelope.mime,
        bytes,
    };
    ui.cache_put(name, cached.clone());
    Some(Ok(cached))
}

/// 停机链：逐插件 `np_shutdown`（幂等；未装载 = no-op）。**不 unload 库**
/// （unload 活线程是 UB——bespoke 臂同款）。注册表不清（句柄进程生命周期，
/// shutdown 后再调 = 插件侧幂等承接）。
pub fn shutdown_all() {
    for entry in list_loaded() {
        let rc = (entry.handle.shutdown)();
        tracing::info!(target: "native_plugin", "[{}] np_shutdown rc={rc}", entry.name);
    }
}

// ---------------------------------------------------------------------------
// per-plugin 审计 / 事件两槽通用 helper（裁决 b：一插件一通道一命名空间，
// 把 mail 手写静态槽模式抽成按插件名隔离的通用件；不进 vtable）
// ---------------------------------------------------------------------------

/// 每插件独立审计事件回调（`(event, detail)`，对齐 mail `AuditSink` 签名）。
pub type PluginAuditSink = std::sync::Arc<dyn Fn(&str, &str) + Send + Sync>;
/// 每插件独立事件发布回调（`(event_type, data)`）。
pub type PluginEventSink = std::sync::Arc<dyn Fn(&str, serde_json::Value) + Send + Sync>;

static AUDIT_SINKS: OnceLock<parking_lot::RwLock<BTreeMap<String, PluginAuditSink>>> =
    OnceLock::new();
static EVENT_SINKS: OnceLock<parking_lot::RwLock<BTreeMap<String, PluginEventSink>>> =
    OnceLock::new();

fn audit_sinks() -> &'static parking_lot::RwLock<BTreeMap<String, PluginAuditSink>> {
    AUDIT_SINKS.get_or_init(|| parking_lot::RwLock::new(BTreeMap::new()))
}

fn event_sinks() -> &'static parking_lot::RwLock<BTreeMap<String, PluginEventSink>> {
    EVENT_SINKS.get_or_init(|| parking_lot::RwLock::new(BTreeMap::new()))
}

/// 为指定插件注入专属审计 sink（覆盖同名旧槽，不影响其他插件）。
pub fn register_audit_sink(plugin_name: &str, sink: PluginAuditSink) {
    audit_sinks().write().insert(plugin_name.to_string(), sink);
}

/// 清除指定插件的审计 sink（测试隔离清理用）。
#[allow(dead_code)]
pub fn clear_audit_sink(plugin_name: &str) {
    audit_sinks().write().remove(plugin_name);
}

/// 向指定插件专属审计槽发射一条审计事件：
/// - 该插件已注入专属 sink → 仅调该插件 sink（永不串台到其他插件）；
/// - 未注入 → tracing 兜底留痕（事件不丢形态，对齐 mail 语义）。
pub fn emit_audit(plugin_name: &str, event: &str, detail: &str) {
    let sink = audit_sinks().read().get(plugin_name).cloned();
    if let Some(s) = sink {
        s(event, detail);
    } else {
        tracing::info!(
            target: "native_plugin",
            plugin = plugin_name,
            event,
            detail,
            "[NativePlugin] audit event (no dedicated sink installed; tracing fallback)"
        );
    }
}

/// gateway 装配期便捷构造器：把某插件的审计槽直连安全审计链（Merkle
/// append-only），抽取自 `mail_plugin_loader` 手写模式。
#[cfg(feature = "security")]
pub fn make_security_chain_audit_sink(
    plugin_name: &str,
    security: std::sync::Arc<nemesis_security::pipeline::SecurityPlugin>,
) -> PluginAuditSink {
    let tool_tag = plugin_name.to_string();
    let reason = format!("{plugin_name} native plugin event");
    std::sync::Arc::new(move |event: &str, detail: &str| {
        if security
            .append_direct_audit_event(
                event, &tool_tag, "system", "plugin", detail, "allow", &reason,
            )
            .is_none()
        {
            tracing::debug!(
                target: "native_plugin",
                plugin = %tool_tag,
                event,
                "[NativePlugin] audit event not recorded (chain disabled); tracing fallback only"
            );
        }
    })
}

/// 为指定插件注入专属事件 sink（覆盖同名旧槽，不影响其他插件）。
pub fn register_event_sink(plugin_name: &str, sink: PluginEventSink) {
    event_sinks().write().insert(plugin_name.to_string(), sink);
}

/// 清除指定插件的事件 sink（测试隔离清理用）。
#[allow(dead_code)]
pub fn clear_event_sink(plugin_name: &str) {
    event_sinks().write().remove(plugin_name);
}

/// 向指定插件专属事件通道发射一条事件：
/// - 该插件已注入专属 sink → 仅投递该插件通道（绝不落主 EventHub）；
/// - 未注入 → tracing debug 留痕（诚实降级）。
#[allow(dead_code)] // P0.5 消费轮装载臂 + 单测消费；先行落位
pub fn emit_event(plugin_name: &str, event_type: &str, data: serde_json::Value) {
    let sink = event_sinks().read().get(plugin_name).cloned();
    if let Some(s) = sink {
        s(event_type, data);
    } else {
        tracing::debug!(
            target: "native_plugin",
            plugin = plugin_name,
            event_type,
            "[NativePlugin] event dropped (no dedicated event sink installed)"
        );
    }
}

/// gateway 装配期便捷入口：为该插件向 `nemesis_web::plugin_channels` 注册
/// 独立 [`EventHub`]（暴露于 `GET /api/plugins/{plugin_name}/events/stream`）
/// 并自动接通其专属事件 sink。
pub fn connect_plugin_event_hub(
    plugin_name: &str,
) -> Result<std::sync::Arc<nemesis_web::events::EventHub>, String> {
    let hub = nemesis_web::plugin_channels::register_plugin_event_hub(plugin_name)?;
    let hub_for_sink = std::sync::Arc::clone(&hub);
    register_event_sink(
        plugin_name,
        std::sync::Arc::new(move |event_type: &str, data: serde_json::Value| {
            hub_for_sink.publish(event_type, data);
        }),
    );
    Ok(hub)
}

#[cfg(test)]
mod pure_e2e_tests;
#[cfg(test)]
mod tests;
