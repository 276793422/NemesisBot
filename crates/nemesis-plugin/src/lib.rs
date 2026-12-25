//! Plugin system for extending NemesisBot.

pub mod host_services;
pub mod plugin;
pub mod tool_wrapper;
// ⑤：FFI 边界 panic 屏障（宿主侧 extern "C" 回调/导出的单一真相源）。
pub mod ffi_barrier;
// ④：plugin-vm 显示通道 vtable（C-ABI 解冻首例 + 双向版本闸）。
pub mod vm_display;
// QUIC 漫游插件契约（C-ABI 解冻第二例：新式交互插件样板，分组函数表 + 双向回调）。
pub mod roaming;
// 附加资源插件契约（C-ABI 解冻第三例：纯数据资源载体，无 vtable 无回调）。
pub mod resources;
// 邮件基础设施插件契约（C-ABI 解冻第四例：SMTP/POP3 服务端 + 客户端发信 +
// maildir 分库存储 + 地址注册制；agent 面可发可收可读不可删）。
pub mod mail;
// 通用原生插件契约（Native Plugin ABI，`np_` 符号族）：生命周期 7 符号 +
// 可选工具面 5 符号，任意 C-ABI 插件以统一形态向 agent 注册工具。
pub mod native_plugin;
pub mod wrapper;

#[cfg(test)]
mod roaming_tests;

pub use host_services::{
    ConsumerRequestInvoker, HOST_SERVICES_VERSION, HostServices, LlmCompleteInvoker, LlmEstopGate,
    SecretGetInvoker, SecretLookupFail, build_host_services, native_plugin_config_root,
    native_plugin_owned_config_dir, set_consumer_request_invoker, set_llm_complete_invoker,
    set_llm_estop_gate, set_secret_get_invoker,
};
pub use mail::{HOST_MAIL_ABI_VERSION, HostMailVTable, MailPluginHandle};
pub use native_plugin::{
    NATIVE_PLUGIN_ABI_VERSION, NativePluginHandle, NpJobStatus, NpToolContext, NpToolDescriptor,
    NpToolResult, NpUiManifest, NpUiResource, NpUiSection, UiToolScope, parse_tools_list,
    parse_ui_manifest, validate_bare_name, validate_ui_resource_name,
};
pub use plugin::{BasePlugin, Plugin, PluginManager, ToolInvocation};
pub use resources::{
    HOST_RESOURCES_ABI_VERSION, PrsAbiVersionFn, PrsFreeFn, PrsGetFn, PrsStrFn, ResourceEntry,
    ResourcesManifest, ResourcesPluginHandle,
};
pub use roaming::{HOST_ROAMING_ABI_VERSION, HostRoamingVTable, RoamingPluginHandle};
pub use tool_wrapper::{PluginableTool, ToolExecutor, ToolWrapper};
pub use vm_display::{HOST_VM_DISPLAY_ABI_VERSION, HostVmDisplayVTable, PluginVmInfo};
pub use wrapper::PluginWrapper;
