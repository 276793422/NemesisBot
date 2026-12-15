//! Native Plugin ABI — 通用原生插件契约（`np_` 符号族）。
//!
//! **单一真相源**。Standalone plugin 通过复制此文件保持同步（roaming.rs
//! 同款纪律：插件侧持有逐字节副本 + drift 测试钉死）。修改本文件 =
//! 同时修改插件侧副本 + bump [`NATIVE_PLUGIN_ABI_VERSION`]。
//!
//! # 定位
//!
//! 既有 C-ABI 插件契约（roaming / mail / resources / vm_display）都是
//! 「宿主调插件」的 bespoke 服务面——每家一套符号、互不通用，且无一向
//! agent 注册工具。本契约让任意 C-ABI 插件以**统一形态**接入：
//!
//! 1. **生命周期**（7 符号必备）：`np_abi_version / np_init / np_start /
//!    np_stop / np_status / np_shutdown / np_emergency_stop`；
//! 2. **工具面**（5 符号可选，缺席 = 纯生命周期插件）：`np_tools_list /
//!    np_tool_execute / np_job_poll / np_job_cancel / np_free_string`——
//!    插件向 agent 注册工具，agent 面全名 `<前缀>_<裸名>` 由装载器拼装
//!    （前缀是装载参数，契约本身不知道任何具体插件名）；
//! 3. **UI 面**（2 符号可选，缺席 = 无自带 UI；v2 起）：`np_ui_manifest /
//!    np_ui_resource`——插件向 Dashboard 供给自带页面：清单（分区结构）
//!    与资源（HTML/CSS/JS，mime + base64）全部经接口取用，**单 DLL 发行
//!    零外部文件**（2026-12-04 用户裁决：插件就是一个 DLL，不该有外部
//!    文件支持）。宿主经 `/plugins/{name}/ui/*` 内存资源服务面透出。
//!
//! # FFI 纪律（roaming 三纪律同源，宿主侧装载器执行）
//!
//! - 插件持有 runtime 时 vtable/句柄静态存活（Box::leak，永不 unload）；
//! - 宿主侧跨 FFI 调用一律 `spawn_blocking`（装载链同步段除外——gateway
//!   启动装配上下文，毫秒级可容忍）；
//! - 宿主侧 FFI 边界 `catch_unwind` 只罩宿主侧胶水——插件在 `extern "C"`
//!   导出内 panic = 进程 abort（Rust ≥1.81 语义），宿主物理拦不住，插件
//!   导出内部必须自带 catch_unwind（夹具/勾陈示范该纪律，BUG-20261214-013）；
//! - 工具/UI/生命周期导出必须**线程安全**（P0.7 明示为契约义务）：宿主
//!   多入口并发进同一 DLL——agent 面多会话并行 + UI 直调数据面/资源
//!   服务面可与 agent 面同时调用；宿主不做运行期 FFI 全局串行化（仅
//!   装载链互斥），插件侧自持同步原语（Atomic*/Mutex）。
//!
//! # 字符串所有权（resources 先例同款：谁分配谁释放）
//!
//! - 插件返回的 `*mut c_char`（tools_list / tool_execute / job_poll /
//!   status / ui_manifest / ui_resource 的 JSON）：**插件侧分配**
//!   （`CString::into_raw`），宿主用完调插件导出的 `np_free_string` 归还；
//! - `np_init` 传入的 host vtable 与 `np_tool_execute` 传入的
//!   `*const c_char` 参数：调用期间有效，插件不得接管所有权；
//! - host vtable `llm_complete` 的 out 信封：**宿主分配**，插件经 host
//!   vtable `free_string` 释放。
//!
//! # 双向 ABI 闸（vm_display 模式：两侧相等校验）
//!
//! 装载器读 `np_abi_version()` 必须等于宿主侧 [`NATIVE_PLUGIN_ABI_VERSION`]，
//! 不等即拒载；插件侧 `np_init` 校验 host vtable `version >= 2`
//! （HostServices 尾插纪律下的兼容方向——v3 两函数用 `Option` 判断可用性）。
//!
//! # 版本史
//!
//! - v1（2026-12-03，通用基建轮）：生命周期 7 符号 + 工具面 5 符号 +
//!   tools_list 条目 schema（name/description/parameters/operation_type/
//!   min_tier/mode）+ job 信封（`{job_id}` 受理 / running|done|unknown 轮询）。
//! - v2（2026-12-04，P0.6 插件 UI 通用服务面）：UI 面 2 符号可选
//!   （`np_ui_manifest` / `np_ui_resource`）+ manifest/resource JSON
//!   schema。可选项——v1 插件缺席 UI 面照常装载（双向闸是**相等**闸，
//!   升 v2 后旧 DLL 必须随宿主重编，与工具面轮次同纪律）。
//! - v3（2026-12-05，P0.7 基建通用化）：UI manifest 新增 `ui_tool_scope`
//!   自声明字段（可选，缺省 read）——UI 直调信任阶梯的权限声明位。
//!   字段可缺省，但双向闸是**相等**闸：升 v3 后旧 DLL 必须随宿主重编。

use serde::{Deserialize, Serialize};
use std::os::raw::{c_char, c_int};

use crate::host_services::HostServices;

/// 宿主侧 ABI 版本（插件侧同款常量双向闸，两侧相等才装载）。
pub const NATIVE_PLUGIN_ABI_VERSION: u32 = 3;

// ---------------------------------------------------------------------------
// 错误码（生命周期与 cancel 返回值；负数 = 错误，对齐 host_services buf 语义）
// ---------------------------------------------------------------------------

/// 成功。
pub const NP_OK: c_int = 0;
/// 参数无效（null 指针 / 不可编码）。
pub const NP_ERR_INVALID_ARG: c_int = -1;
/// 插件内部错误。
pub const NP_ERR_INTERNAL: c_int = -2;
/// 插件不支持该操作（如工具面缺席时被调）。
pub const NP_ERR_UNSUPPORTED: c_int = -3;
/// 插件处于急停冻结态，拒绝执行（通知即移交责任的插件侧兑现面）。
pub const NP_ERR_STOPPED: c_int = -4;
/// 工具 / job 不存在（名字拼错或 job 已过 TTL 被回收）。
pub const NP_ERR_NOT_FOUND: c_int = -5;

// ---------------------------------------------------------------------------
// 导出符号名（装载器 `Library::get` 的单一真相源）
// ---------------------------------------------------------------------------

pub const NP_ABI_VERSION_SYMBOL: &str = "np_abi_version";
pub const NP_INIT_SYMBOL: &str = "np_init";
pub const NP_START_SYMBOL: &str = "np_start";
pub const NP_STOP_SYMBOL: &str = "np_stop";
pub const NP_STATUS_SYMBOL: &str = "np_status";
pub const NP_SHUTDOWN_SYMBOL: &str = "np_shutdown";
pub const NP_EMERGENCY_STOP_SYMBOL: &str = "np_emergency_stop";
/// 插件自声明名（可选；返回裸名 C 串，非 JSON）。宿主与库文件名派生名做
/// 一致性校验（文件名约定 `plugin_<name>.dll` / Unix `libplugin_<name>.so`；
/// 不一致拒载），并取作工具面前缀。混合轨装载（宿主显式传 prefix）不消费；
/// **纯轨装载（prefix=None）必需**——缺席诚实拒载。返回指针归宿主所有，
/// 经 `np_free_string` 释放。
pub const NP_PLUGIN_NAME_SYMBOL: &str = "np_plugin_name";
pub const NP_TOOLS_LIST_SYMBOL: &str = "np_tools_list";
pub const NP_TOOL_EXECUTE_SYMBOL: &str = "np_tool_execute";
pub const NP_JOB_POLL_SYMBOL: &str = "np_job_poll";
pub const NP_JOB_CANCEL_SYMBOL: &str = "np_job_cancel";
pub const NP_FREE_STRING_SYMBOL: &str = "np_free_string";
/// UI 清单导出（v2 可选；返回 [`NpUiManifest`] JSON）。
pub const NP_UI_MANIFEST_SYMBOL: &str = "np_ui_manifest";
/// UI 资源导出（v2 可选；入参资源名，返回 [`NpUiResource`] JSON）。
pub const NP_UI_RESOURCE_SYMBOL: &str = "np_ui_resource";

// ---------------------------------------------------------------------------
// 符号签名
// ---------------------------------------------------------------------------

/// 读 ABI 版本（装载闸第一道；双向闸宿主侧锚点）。
pub type NpAbiVersionFn = extern "C" fn() -> u32;

/// 初始化：传宿主服务面 + 配置 JSON。返回 0 = 成功；非 0 = 拒载。
/// config_json 内容由插件自定（配置目录经 vtable
/// `get_plugin_owned_config_dir` 自读——自读配置是永续标准，host 不代读）。
pub type NpInitFn =
    unsafe extern "C" fn(host: *const HostServices, config_json: *const c_char) -> c_int;

/// 启动常驻服务（插件自持 runtime 的后台面）。0 = 成功。
pub type NpStartFn = extern "C" fn() -> c_int;

/// 停止常驻服务（gateway 停机链用；estop 不走这里——走 emergency_stop）。
/// 0 = 成功。
pub type NpStopFn = extern "C" fn() -> c_int;

/// 返回运行态 JSON（插件自定结构；宿主只透传不解析）。
/// NULL = 失败。返回指针归宿主所有，经 `np_free_string` 释放。
pub type NpStatusFn = unsafe extern "C" fn() -> *mut c_char;

/// 优雅停机并释放插件自持资源（gateway 进程停机链专用；**不卸库**——
/// Library 进程生命周期，防 UB）。0 = 成功。
pub type NpShutdownFn = extern "C" fn() -> c_int;

/// 急停通知（on: 非 0 = 冻结 / 0 = 解除恢复）。**契约 = 通知即移交责任**：
/// 宿主保证通知可达并留痕，通知后停不住是插件侧缺陷——宿主不做兜底强杀。
/// 返回 0 = 已兑现（冻结/恢复完成）；非 0 = 兑现失败（宿主留痕上报）。
pub type NpEmergencyStopFn = extern "C" fn(on: c_int) -> c_int;

/// 返回工具声明清单 JSON（[`NpToolDescriptor`] 数组；解析校验在宿主侧
/// [`parse_tools_list`]）。NULL = 失败。
pub type NpToolsListFn = unsafe extern "C" fn() -> *mut c_char;

/// 执行一个裸名工具。
/// - `name`：[`NpToolDescriptor::name`]（插件内裸名，无前缀）；
/// - `args_json`：调用参数（parameters schema 形态）；
/// - `ctx_json`：调用上下文投影（[`NpToolContext`] 序列化，只读）。
///
/// 返回 JSON 信封（[`NpToolResult`]）：同步工具 = content 形态；异步工具 =
/// `{"is_error":false,"job_id":"..."}` 受理形态（job 注册表在插件侧，
/// 宿主经 `np_job_poll` / `np_job_cancel` 轮询/取消）。NULL = FFI 级失败。
pub type NpToolExecuteFn = unsafe extern "C" fn(
    name: *const c_char,
    args_json: *const c_char,
    ctx_json: *const c_char,
) -> *mut c_char;

/// 轮询异步 job 状态。返回 [`NpJobStatus`] JSON 信封；NULL = FFI 级失败。
pub type NpJobPollFn = unsafe extern "C" fn(job_id: *const c_char) -> *mut c_char;

/// 请求取消异步 job（尽力语义——插件侧兑现，取消是否成功看后续 poll）。
/// 0 = 取消请求已受理；NP_ERR_NOT_FOUND = job 不存在/已回收。
pub type NpJobCancelFn = unsafe extern "C" fn(job_id: *const c_char) -> c_int;

/// 释放插件分配的字符串（tools_list / tool_execute / job_poll / status /
/// ui_manifest / ui_resource 的返回指针全部经此归还）。工具面或 UI 面在场
/// 时**必备**——这是宿主归还内存的唯一途径。
pub type NpFreeStringFn = unsafe extern "C" fn(ptr: *mut c_char);

/// 返回 UI 清单 JSON（[`NpUiManifest`]；解析校验在宿主侧
/// [`parse_ui_manifest`]）。装载期调用一次缓存——插件永不 unload，清单
/// 进程生命周期稳定。NULL = 失败。
pub type NpUiManifestFn = unsafe extern "C" fn() -> *mut c_char;

/// 返回插件自声明名（裸名 C 串，UTF-8；NULL = 失败）。装载期一次性调用
/// ——返回值宿主取走后进程生命周期持有，插件侧无需驻留。
pub type NpPluginNameFn = unsafe extern "C" fn() -> *mut c_char;

/// 取一个 UI 资源。`name` 是插件内资源名（如 `index.html`）——宿主侧先过
/// [`validate_ui_resource_name`] 路径安全闸再调。返回 [`NpUiResource`]
/// JSON（mime + base64 内容）。NULL = 资源不存在/失败（宿主诚实 404）。
pub type NpUiResourceFn = unsafe extern "C" fn(name: *const c_char) -> *mut c_char;

// ---------------------------------------------------------------------------
// 解析后的句柄（装载器符号解析成功后的持有物）
// ---------------------------------------------------------------------------

/// 装载器解析成功的契约句柄：生命周期 7 符号必备（缺席 = 装载失败），
/// 工具面 5 符号可选（按存在性判定有无工具面）。
#[derive(Debug, Clone, Copy)]
pub struct NativePluginHandle {
    pub abi_version: NpAbiVersionFn,
    pub init: NpInitFn,
    pub start: NpStartFn,
    pub stop: NpStopFn,
    pub status: NpStatusFn,
    pub shutdown: NpShutdownFn,
    pub emergency_stop: NpEmergencyStopFn,
    pub tools_list: Option<NpToolsListFn>,
    pub tool_execute: Option<NpToolExecuteFn>,
    pub job_poll: Option<NpJobPollFn>,
    pub job_cancel: Option<NpJobCancelFn>,
    pub free_string: Option<NpFreeStringFn>,
    /// UI 清单导出（v2 可选；与 `ui_resource` 成对——见 [`Self::ui_face_error`]）。
    pub ui_manifest: Option<NpUiManifestFn>,
    /// UI 资源导出（v2 可选）。
    pub ui_resource: Option<NpUiResourceFn>,
    /// 插件自声明名（可选；纯轨装载必需——见 [`NP_PLUGIN_NAME_SYMBOL`]）。
    pub plugin_name: Option<NpPluginNameFn>,
}

impl NativePluginHandle {
    /// 工具面内部一致性校验（装载器注册工具面之前调用）。
    ///
    /// - `None` = 可用（完整工具面，或纯生命周期插件——四个工具符号全缺席）；
    /// - `Some(原因)` = 契约破损，诚实拒载工具面（**不是静默缩水**）。
    pub fn tool_face_error(&self) -> Option<&'static str> {
        if self.tools_list.is_none()
            && self.tool_execute.is_none()
            && self.job_poll.is_none()
            && self.job_cancel.is_none()
        {
            return None; // 纯生命周期插件——合法形态
        }
        if self.tools_list.is_none() || self.tool_execute.is_none() {
            return Some("np_tools_list 与 np_tool_execute 必须成对导出");
        }
        if self.free_string.is_none() {
            return Some("工具面在场时 np_free_string 必备（宿主归还插件字符串的唯一途径）");
        }
        None
    }

    /// UI 面内部一致性校验（装载器解析 UI 符号后调用）。
    ///
    /// - `None` = 可用（完整 UI 面，或纯无 UI 插件——两符号全缺席）；
    /// - `Some(原因)` = 契约破损，诚实拒载（**不是静默缩水**）。
    pub fn ui_face_error(&self) -> Option<&'static str> {
        if self.ui_manifest.is_none() && self.ui_resource.is_none() {
            return None; // 无 UI 插件——合法形态
        }
        if self.ui_manifest.is_none() || self.ui_resource.is_none() {
            return Some("np_ui_manifest 与 np_ui_resource 必须成对导出");
        }
        if self.free_string.is_none() {
            return Some("UI 面在场时 np_free_string 必备（宿主归还插件字符串的唯一途径）");
        }
        None
    }
}

// ---------------------------------------------------------------------------
// 工具声明清单（np_tools_list JSON 的 schema 与校验）
// ---------------------------------------------------------------------------

/// tools_list 条目。`name` 是插件内**裸名**——agent 面全名 `<前缀>_<裸名>`
/// 由装载器拼装，契约与桥都不硬编码任何具体插件前缀。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NpToolDescriptor {
    /// 插件内裸名：`[a-z0-9_-]+`、≤64 字符（ professions slug 段纪律对齐）。
    pub name: String,
    /// 一句话说明（LLM 可读；帽 4000 字节防提示词过载）。
    #[serde(default)]
    pub description: String,
    /// 参数 JSON Schema（object 形态）；`null` = 无参工具。
    #[serde(default)]
    pub parameters: serde_json::Value,
    /// 声明式 ABAC 操作类型：`read | write | exec | network`
    /// （对齐 WASM manifest 四档；dispatch 据此映射安全操作类）。
    pub operation_type: String,
    /// 最低模型档位：`auto | mini | normal | big`（缺省 big 最保守，
    /// 对齐 WASM manifest default_min_tier；tier 闸语义照抄）。
    #[serde(default = "default_np_min_tier")]
    pub min_tier: String,
    /// 执行接口形态：`sync`（直返结果）| `async`（受理返 job_id）。
    pub mode: String,
}

fn default_np_min_tier() -> String {
    "big".to_string()
}

/// 错误面预览截断（字符边界安全）：取前 `max_bytes` 字节内最近的字符
/// 边界——直接字节切片在多字节输入上 panic（长度闸先于词表闸的校验门
/// 错误文案是多字节可达面，BUG-20261216-007）。定义在契约副本模块
/// （nemesis-plugin 同源字节级复制）——两个 crate 的校验门共用单点。
pub fn preview_head(s: &str, max_bytes: usize) -> &str {
    let mut end = max_bytes.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// 裸名合法性（`[a-z0-9_-]+`，≤64 字符，非空）。
pub fn validate_bare_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("裸名为空".to_string());
    }
    if name.chars().count() > 64 {
        return Err(format!(
            "裸名超长（>64）: {}…",
            preview_head(name, 8) // BUG-20261216-007：字符边界安全截断
        ));
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return Err(format!("裸名含非法字符（允许 [a-z0-9_-]）: {name}"));
    }
    Ok(())
}

/// 解析并校验 tools_list JSON（装载期诚实拒绝——含非法条目 = 整清单失败，
/// 插件作者修了再来；不做「装载成功但工具面静默缩水」）。
///
/// 校验点：JSON 数组；每条 name 裸名合法且不重复；operation_type ∈
/// {read,write,exec,network}；min_tier ∈ {auto,mini,normal,big}；
/// mode ∈ {sync,async}；parameters 为 object 或 null；description ≤4000 字节。
pub fn parse_tools_list(raw: &str) -> Result<Vec<NpToolDescriptor>, String> {
    let list: Vec<NpToolDescriptor> =
        serde_json::from_str(raw).map_err(|e| format!("tools_list JSON 解析失败: {e}"))?;
    let mut seen = std::collections::BTreeSet::new();
    for d in &list {
        validate_bare_name(&d.name).map_err(|e| format!("工具裸名非法（{}）: {e}", d.name))?;
        if !matches!(
            d.operation_type.as_str(),
            "read" | "write" | "exec" | "network"
        ) {
            return Err(format!(
                "工具 {} 的 operation_type 非法: {:?}（允许 read|write|exec|network）",
                d.name, d.operation_type
            ));
        }
        if !matches!(d.min_tier.as_str(), "auto" | "mini" | "normal" | "big") {
            return Err(format!(
                "工具 {} 的 min_tier 非法: {:?}（允许 auto|mini|normal|big）",
                d.name, d.min_tier
            ));
        }
        if !matches!(d.mode.as_str(), "sync" | "async") {
            return Err(format!(
                "工具 {} 的 mode 非法: {:?}（允许 sync|async）",
                d.name, d.mode
            ));
        }
        match &d.parameters {
            serde_json::Value::Null | serde_json::Value::Object(_) => {}
            _ => {
                return Err(format!(
                    "工具 {} 的 parameters 必须是 object 或 null",
                    d.name
                ));
            }
        }
        if d.description.len() > 4000 {
            return Err(format!("工具 {} 的 description 超 4000 字节帽", d.name));
        }
        if !seen.insert(d.name.clone()) {
            return Err(format!("裸名重复: {}", d.name));
        }
    }
    Ok(list)
}

// ---------------------------------------------------------------------------
// UI 清单（np_ui_manifest JSON 的 schema 与校验）与 UI 资源信封
// ---------------------------------------------------------------------------

/// UI 清单分区条目——竖导航的一个按钮。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NpUiSection {
    /// 分区 id：`[a-z0-9_-]+` ≤64（裸名词表复用）——进 URL hash 段与
    /// 资源路径，词表纪律与工具裸名同源。
    pub id: String,
    /// 导航按钮文本（人读），1..=64 字符。
    pub label: String,
    /// 导航图标（短文本/emoji），≤8 字符；空 = 无图标。
    #[serde(default)]
    pub icon: String,
    /// 分组头文本（空 = 无分组；同组分区渲染在同一组头下，组序 = 首现序）。
    #[serde(default)]
    pub group: String,
    /// 导航按钮角标短标记（空 = 无徽标；非空 ≤16 字符）——灰置分区的
    /// 批次注记（如「三」/「四」），点亮分区空。
    #[serde(default)]
    pub badge: String,
    /// 默认分区（进入工作台先展示；全清单至多一个 true，零 true = 首分区）。
    #[serde(default)]
    pub entry: bool,
}

/// UI 直调工具范围自声明（P0.7 唯一新增契约位）：累计阶梯
/// `read`（缺省）⊂ `write` ⊂ `all`。安全字段——未知值（含非字符串
/// 类型）反序列化期 fail-closed 归 [`UiToolScope::Read`]（越界告警在
/// parse_ui_manifest 归一点补可见性；反序列化须保持纯函数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum UiToolScope {
    /// 只读：UI 直调仅放行声明 `read` 的工具。
    #[default]
    Read,
    /// 读 + 写（文档/记录类插件无需被迫声明 all 过度放权）。
    Write,
    /// 全部（含 `exec` / `network`）。
    All,
}

impl<'de> Deserialize<'de> for UiToolScope {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // 先落 Value 保总函数：非字符串类型（数字/对象等）同属「未知值」
        // ——声明面类型异常也是 fail-closed 归 read，不拒载（声明面不
        // 给插件判死刑；WARN 可见性在 parse_ui_manifest 归一点补）。
        let v = serde_json::Value::deserialize(d)?;
        Ok(match v.as_str() {
            Some("read") => UiToolScope::Read,
            Some("write") => UiToolScope::Write,
            Some("all") => UiToolScope::All,
            _ => UiToolScope::Read, // 未知值 fail-closed（保守最小）
        })
    }
}

impl UiToolScope {
    pub fn as_str(self) -> &'static str {
        match self {
            UiToolScope::Read => "read",
            UiToolScope::Write => "write",
            UiToolScope::All => "all",
        }
    }

    /// UI 直调范围预筛（单一真相源）：累计阶梯对工具声明的
    /// `operation_type` 裁决。未知 op 串只被 `all` 放行（保守）——
    /// `read`/`write` 档不猜。
    pub fn allows(self, operation_type: &str) -> bool {
        matches!(
            (self, operation_type),
            (UiToolScope::All, _)
                | (UiToolScope::Read, "read")
                | (UiToolScope::Write, "read" | "write")
        )
    }
}

/// UI 清单——插件自带页面的分区结构（框架照此画导航，页面本体归插件）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NpUiManifest {
    /// 版本串（资源 URL 缓存参数 `?v=`；≤32 字符）。
    pub version: String,
    /// 工作台标题（shell 头部/导航分组标题），1..=64 字符。
    pub title: String,
    /// 侧栏短名（可选）——标签列空间有限，长标题插件自报短导航名；
    /// 缺席 = 宿主回落 title。1..=16 字符。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nav_label: Option<String>,
    /// 分区清单（非空——空清单 = 没有可展示分区，诚实拒载）。
    pub sections: Vec<NpUiSection>,
    /// UI 直调工具范围自声明（缺省 [`UiToolScope::Read`]）。信任语义：
    /// 只有签名 Valid（或用户本运行期显式信任）才按此声明预筛；
    /// 不信任 = 预筛不做、每笔照走完整安全管线（宿主侧裁决）。
    #[serde(default)]
    pub ui_tool_scope: UiToolScope,
}

/// 解析并校验 UI 清单 JSON（装载期诚实拒绝——破损清单 = 整体拒载）。
///
/// 校验点：sections 非空；每条 id 裸名合法且不重复；label 1..=64 字符；
/// icon ≤8 字符；group ≤32 字符；badge ≤16 字符；entry 全清单至多一个
/// true；version 1..=32 字符；title 1..=64 字符；nav_label（可选）
/// 1..=16 字符。
/// `ui_tool_scope` 非法值不拒载——
/// 反序列化已 fail-closed 归 read，此处只补越界告警（安全字段保守
/// 处理可见性）。
pub fn parse_ui_manifest(raw: &str) -> Result<NpUiManifest, String> {
    // 越界可见性：typed 反序列化吞掉原始串，先看一眼 Value 原样声明。
    // eprintln 而非宿主 tracing：契约文件是三方插件逐字节副本，零依赖
    // 纪律（宿主/插件两侧装载 stderr 同可见）。
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw)
        && let Some(scope) = v.get("ui_tool_scope")
    {
        match scope.as_str() {
            Some("read" | "write" | "all") => {}
            other => eprintln!(
                "ui manifest ui_tool_scope={other:?} 越值域（read|write|all）——按 read 保守处理（fail-closed）"
            ),
        }
    }
    let m: NpUiManifest =
        serde_json::from_str(raw).map_err(|e| format!("ui manifest JSON 解析失败: {e}"))?;
    if m.sections.is_empty() {
        return Err("ui manifest sections 不能为空（无可展示分区）".to_string());
    }
    if m.version.is_empty() || m.version.chars().count() > 32 {
        return Err(format!(
            "ui manifest version 必须 1..=32 字符，实际 {} 字节",
            m.version.len()
        ));
    }
    if m.title.is_empty() || m.title.chars().count() > 64 {
        return Err("ui manifest title 必须 1..=64 字符".to_string());
    }
    if let Some(n) = &m.nav_label
        && (n.is_empty() || n.chars().count() > 16)
    {
        return Err("ui manifest nav_label 必须 1..=16 字符（侧栏短名）".to_string());
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut entry_count = 0usize;
    for s in &m.sections {
        validate_bare_name(&s.id).map_err(|e| format!("分区 id 非法（{}）: {e}", s.id))?;
        if s.label.is_empty() || s.label.chars().count() > 64 {
            return Err(format!("分区 {} 的 label 必须 1..=64 字符", s.id));
        }
        if s.icon.chars().count() > 8 {
            return Err(format!("分区 {} 的 icon 超 8 字符", s.id));
        }
        if s.group.chars().count() > 32 {
            return Err(format!("分区 {} 的 group 超 32 字符", s.id));
        }
        if s.badge.chars().count() > 16 {
            return Err(format!("分区 {} 的 badge 超 16 字符", s.id));
        }
        if s.entry {
            entry_count += 1;
        }
        if !seen.insert(s.id.clone()) {
            return Err(format!("分区 id 重复: {}", s.id));
        }
    }
    if entry_count > 1 {
        return Err(format!(
            "ui manifest entry 分区至多一个，实际 {entry_count} 个"
        ));
    }
    Ok(m)
}

/// `np_ui_resource` 返回信封：mime + base64（standard，含 padding）内容。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NpUiResource {
    /// MIME 类型（如 `text/html`），1..=128 字符，必须含 `/`。
    pub mime: String,
    /// 资源字节（base64 编码；解码与大小校验在宿主侧）。
    pub data_base64: String,
}

impl NpUiResource {
    /// 解析 + 信封校验（mime 形态 + base64 可解码）。
    pub fn parse(raw: &str) -> Result<Self, String> {
        let r: Self =
            serde_json::from_str(raw).map_err(|e| format!("ui resource JSON 解析失败: {e}"))?;
        if r.mime.is_empty() || r.mime.len() > 128 || !r.mime.contains('/') {
            return Err(format!("ui resource mime 非法: {:?}", r.mime));
        }
        if r.data_base64.is_empty() {
            return Err(
                "ui resource data_base64 为空（资源不存在请返回 NULL，不发空信封）".to_string(),
            );
        }
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(&r.data_base64)
            .map_err(|e| format!("ui resource data_base64 解码失败: {e}"))?;
        Ok(r)
    }
}

/// UI 资源名合法性（宿主调 `np_ui_resource` 前的路径安全闸）。
///
/// 词表：`[a-z0-9_-./]`；相对路径形态——拒绝对路径（`/` 头）、反斜杠、
/// `..` 段、空段（`//`）、头/尾 `/`、超长（>256）。注意这是**请求名**闸，
/// 不代表资源内容安全（内容由 mime 决定响应头，body 原样透传）。
pub fn validate_ui_resource_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("UI 资源名为空".to_string());
    }
    if name.len() > 256 {
        return Err(format!(
            "UI 资源名超长（>256）: {}…",
            preview_head(name, 8) // BUG-20261216-007：字符边界安全截断
        ));
    }
    if name.starts_with('/') || name.ends_with('/') || name.contains('\\') {
        return Err(format!("UI 资源名含绝对路径/反斜杠/首尾斜杠: {name:?}"));
    }
    if !name.bytes().all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-' | b'.' | b'/')
    }) {
        return Err(format!(
            "UI 资源名含非法字符（允许 [a-z0-9_-./]）: {name:?}"
        ));
    }
    for seg in name.split('/') {
        if seg.is_empty() {
            return Err(format!("UI 资源名含空段（//）: {name:?}"));
        }
        if seg == ".." || seg == "." {
            return Err(format!("UI 资源名含 . / .. 段: {name:?}"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 执行信封（np_tool_execute 返回）与 job 信封（np_job_poll 返回）
// ---------------------------------------------------------------------------

/// `np_tool_execute` 返回信封。两种形态：
/// - **同步完成**：`job_id == None`，`content` 为结果文本（`is_error` 标记
///   业务失败——LLM 收到 tool error 风格，PluginToolBridge 同语义）；
/// - **异步受理**：`job_id == Some(非空)`，job 注册表在插件侧，宿主经
///   `np_job_poll` / `np_job_cancel` 轮询/取消。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NpToolResult {
    #[serde(default)]
    pub is_error: bool,
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
}

impl NpToolResult {
    /// 解析 + 信封校验（job_id 在场必须非空）。
    pub fn parse(raw: &str) -> Result<Self, String> {
        let r: Self =
            serde_json::from_str(raw).map_err(|e| format!("tool result JSON 解析失败: {e}"))?;
        if r.job_id.as_ref().is_some_and(|j| j.is_empty()) {
            return Err("job_id 在场但为空".to_string());
        }
        Ok(r)
    }

    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            is_error: false,
            content: content.into(),
            job_id: None,
        }
    }

    pub fn err(content: impl Into<String>) -> Self {
        Self {
            is_error: true,
            content: content.into(),
            job_id: None,
        }
    }

    pub fn accepted(job_id: impl Into<String>) -> Self {
        Self {
            is_error: false,
            content: String::new(),
            job_id: Some(job_id.into()),
        }
    }
}

/// `np_job_poll` 返回信封。
/// - `running`：未完成（content 应为空）；
/// - `done`：已完成（content = 结果文本，is_error 标记业务失败）；
/// - `unknown`：job_id 不认识（TTL 回收 / 从未存在——诚实上报，不猜）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct NpJobStatus {
    pub status: String,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub is_error: bool,
}

impl NpJobStatus {
    pub const RUNNING: &'static str = "running";
    pub const DONE: &'static str = "done";
    pub const UNKNOWN: &'static str = "unknown";

    /// 解析 + 状态枚举校验（未知值 loud 拒，不静默当 running）。
    pub fn parse(raw: &str) -> Result<Self, String> {
        let r: Self =
            serde_json::from_str(raw).map_err(|e| format!("job status JSON 解析失败: {e}"))?;
        if !matches!(
            r.status.as_str(),
            Self::RUNNING | Self::DONE | Self::UNKNOWN
        ) {
            return Err(format!(
                "job status 非法: {:?}（允许 running|done|unknown）",
                r.status
            ));
        }
        Ok(r)
    }

    pub fn running() -> Self {
        Self {
            status: Self::RUNNING.to_string(),
            content: String::new(),
            is_error: false,
        }
    }

    pub fn done(content: impl Into<String>, is_error: bool) -> Self {
        Self {
            status: Self::DONE.to_string(),
            content: content.into(),
            is_error,
        }
    }

    pub fn unknown() -> Self {
        Self {
            status: Self::UNKNOWN.to_string(),
            content: String::new(),
            is_error: false,
        }
    }
}

// ---------------------------------------------------------------------------
// 调用上下文投影（np_tool_execute 的 ctx_json，只读）
// ---------------------------------------------------------------------------

/// 调用上下文投影——宿主填充、插件只读。刻意精简：不含可变面
/// （result/metadata），不带凭据（插件需要秘密走自读配置/vault 通道）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NpToolContext {
    /// 发起会话键（如 `agent:main:session:<id>` / `cluster_rpc:<src>/<chat>`）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub session_key: String,
    /// 来源通道名（web / rpc / telegram / …）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// 发起者标识（脱敏由宿主侧负责）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    /// workspace 根绝对路径（与 vtable get_workspace_dir 同源）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub workspace: String,
}

impl NpToolContext {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
    }
}

#[cfg(test)]
mod tests;
