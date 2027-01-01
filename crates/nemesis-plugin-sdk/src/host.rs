//! 宿主能力面（WIT `nemesis::plugin/host` 导入）的封装。
//!
//! **guest 插件请勿使用本模块实现 Guest trait**：Guest 生成 trait 的签名
//! 类型来自插件 crate 自身的 generate! 绑定（`nemesis::plugin::host`），
//! 与本模块的镜像类型是不同名义类型（Rust 类型系统不认跨 crate 同形）。
//! 正确写法见 crate 根文档示例：`use nemesis::plugin::host;`。
//!
//! 本模块的定位：SDK 自身绑定的独立组件场景（只调宿主、无导出的辅助
//! 组件）与 SDK 内部测试；底层绑定由 SDK crate 内的 bindgen 生成（WIT 来源
//! = 宿主 crate 的权威合同目录 `nemesis-plugins-wasm/wit/`，无本地副本；
//! 组件级同名导入合并，与插件 crate 自身生成的导入互不冲突）；本模块提供
//! 稳定签名 + 文档。原始形态在 [`raw`]（`nemesis::plugin::host` 生成绑定的
//! 整体再导出；BUG-20270101-016：包装面未覆盖的合同函数可经此直调）。

#![allow(clippy::module_name_repetitions)]

// SDK 自身的合同绑定（host 导入侧）。非 wasm 目标编译时 wit-bindgen 生成
// 会 panic 的桩——workspace `cargo check` 仍可通过（真实语义只在 wasm32-wasip2
// 组件内生效）。生成物不带文档注释，missing_docs 在此模块内豁免。
#[allow(missing_docs)]
mod wire {
    wit_bindgen::generate!({
        path: concat!(env!("CARGO_MANIFEST_DIR"), "/../nemesis-plugins-wasm/wit"),
        world: "plugin-tool",
    });
    pub use nemesis::plugin::host as raw;
}

pub use wire::raw::{HostError, HttpRequest, HttpResponse, LogLevel};

/// 原始生成绑定整体再导出（`nemesis::plugin::host` 的完整面）：本模块
/// 包装函数未覆盖的合同函数（含未来 minor 演进新增）可直接经
/// `raw::xxx` 直调，无文档、签名随合同。
pub use wire::raw;

/// 结构化日志（宿主背压：队列满丢弃并计数，永不反压 guest）。
pub fn log(level: LogLevel, message: &str) {
    wire::raw::log(level, message);
}

/// 当前 Unix 毫秒时间。
#[must_use]
pub fn now_millis() -> u64 {
    wire::raw::now_millis()
}

/// 实例配置读取（manifest config-schema 声明的普通键；`Ok(None)` = 键未
/// 设置。x-secret 键走此通道返回 `HostError::PolicyDenied`——配置面与凭据
/// 面分离）。
pub fn config_get(key: &str) -> Result<Option<String>, HostError> {
    wire::raw::config_get(key)
}

/// 凭据读取（仅 manifest `x-secret` 声明过的名字；宿主经
/// `vault:plugin/<slug>/<name>` 别名取值）。
pub fn secret_get(name: &str) -> Result<String, HostError> {
    wire::raw::secret_get(name)
}

/// 工作区只读（相对路径锚定工作区根；越界/绝对路径/8.3 短名拒绝）。
pub fn workspace_read(rel_path: &str) -> Result<Vec<u8>, HostError> {
    wire::raw::workspace_read(rel_path)
}

/// 插件私有数据目录的 WASI 挂载点（仅本插件可读写；持久化写这里）。
pub fn data_dir_path() -> Result<String, HostError> {
    wire::raw::data_dir_path()
}

/// 出站 HTTP（deny-by-default：manifest egress 无 allowlist 即
/// `HostError::NoPermission`；重定向禁用、DNS 钉地址、响应体超限截断）。
pub fn http_send(req: HttpRequest) -> Result<HttpResponse, HostError> {
    wire::raw::http_send(&req)
}

/// 调用其它宿主工具（深度 1：`plugin.` 前缀目标拒绝——插件不可互相调用）。
pub fn tool_invoke(tool: &str, args_json: &str) -> Result<String, HostError> {
    wire::raw::tool_invoke(tool, args_json)
}

/// 杂务 LLM 补全（组件内调 LLM 的唯一通道）。帧纪律：policy 帧与 panel 帧
/// （manifest `[permissions] x-llm` 声明 × 宿主总闸双闸）可用；tool /
/// observer 帧调用恒 `Unavailable`。`max_tokens` 宿主钳 8192 上限；模型 =
/// `agents.small_model` 杂务槽（未配置诚实回落主模型）；fail-closed：
/// estop → `Unavailable`。预算计入每帧宿主调用预算。
pub fn llm_complete(prompt: &str, max_tokens: u32) -> Result<String, HostError> {
    wire::raw::llm_complete(prompt, max_tokens)
}

/// 实例凭据写回（[`secret_get`] 的对偶）。仅 Panel 帧授予（tool / observer /
/// policy / flow-step 帧调用恒 `Unavailable`）；权限 = manifest
/// `permissions.x-secret` 声明 namespace（未声明名 → `PolicyDenied`，与
/// get 同语义）；写入 vault `plugin/<slug>/<name>` 别名（upsert；空值合法）。
pub fn secret_set(name: &str, value: &str) -> Result<(), HostError> {
    wire::raw::secret_set(name, value)
}

/// 实例配置写回（[`config_get`] 的对偶）。帧纪律同 [`secret_set`]：仅
/// Panel 帧授予。权限 = manifest `config-schema` 声明键集（未声明键 →
/// `NotFound`，与 get 未声明键同语义；x-secret 声明键 → `PolicyDenied`
/// ——配置面与凭据面分离不破）。
pub fn config_set(key: &str, value: &str) -> Result<(), HostError> {
    wire::raw::config_set(key, value)
}
