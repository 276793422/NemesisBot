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
//!    （前缀是装载参数，契约本身不知道任何具体插件名）。
//!
//! # FFI 纪律（roaming 三纪律同源，宿主侧装载器执行）
//!
//! - 插件持有 runtime 时 vtable/句柄静态存活（Box::leak，永不 unload）；
//! - 宿主侧跨 FFI 调用一律 `spawn_blocking`，不卡 async executor 线程；
//! - 宿主侧 FFI 边界 `catch_unwind`（插件 panic 转结构化错误，gateway 不倒）。
//!
//! # 字符串所有权（resources 先例同款：谁分配谁释放）
//!
//! - 插件返回的 `*mut c_char`（tools_list / tool_execute / job_poll /
//!   status 的 JSON）：**插件侧分配**（`CString::into_raw`），宿主用完调
//!   插件导出的 `np_free_string` 归还；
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

use serde::{Deserialize, Serialize};
use std::os::raw::{c_char, c_int};

use crate::host_services::HostServices;

/// 宿主侧 ABI 版本（插件侧同款常量双向闸，两侧相等才装载）。
pub const NATIVE_PLUGIN_ABI_VERSION: u32 = 1;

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
pub const NP_TOOLS_LIST_SYMBOL: &str = "np_tools_list";
pub const NP_TOOL_EXECUTE_SYMBOL: &str = "np_tool_execute";
pub const NP_JOB_POLL_SYMBOL: &str = "np_job_poll";
pub const NP_JOB_CANCEL_SYMBOL: &str = "np_job_cancel";
pub const NP_FREE_STRING_SYMBOL: &str = "np_free_string";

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

/// 释放插件分配的字符串（tools_list / tool_execute / job_poll / status 的
/// 返回指针全部经此归还）。工具面在场时**必备**——这是宿主归还内存的
/// 唯一途径。
pub type NpFreeStringFn = unsafe extern "C" fn(ptr: *mut c_char);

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

/// 裸名合法性（`[a-z0-9_-]+`，≤64 字符，非空）。
pub fn validate_bare_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("裸名为空".to_string());
    }
    if name.chars().count() > 64 {
        return Err(format!("裸名超长（>64）: {}…", &name[..8.min(name.len())]));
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
