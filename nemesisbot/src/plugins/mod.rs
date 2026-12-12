//! 插件宿主域（域收敛批0 2026-12-11）：WASM 桥/自举/原生闸/C-ABI 装载器件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// 原生插件装载闸 + 签名策略（四个本地 C-ABI 插件 DLL 的统一裁决点）：
/// 开关文件 `<workspace>/config/plugins_native.json`（nemesis-config
/// plugins_native）+ 与 exe 自验同源的三态签名矩阵（enforce=拒载 /
/// warn=放行示警 / dormant=放行不验）+ Dashboard 本地插件库清单
///（status_list / scan_unrecognized）。
pub(crate) mod native_plugins;

/// agent 自举插件（项6）：plugin_search / plugin_propose 两工具 +
/// SelfBootstrapApprover（auto_approve 资格裁决）+ 源清单/策略/配额。
/// 依赖 plugin_bridge 的 LateInstallApprover 与 web 侧 enable_with_face_sync
///（热装 ToolSync），随 `plugins-wasm` 同闸。
#[cfg(feature = "plugins-wasm")]
pub(crate) mod plugin_bootstrap;

#[cfg(all(test, feature = "plugins-wasm"))]
pub(crate) mod plugin_bootstrap_tests;

/// WASM 插件框架 ↔ gateway 桥：agent 工具桥 / 宿主调用面 / vault
/// 凭据解析 / 安装审批晚绑 / estop 联动。随 `plugins-wasm` feature 门控
/// （该 feature implies security——信任/审计/扫描机制依赖 nemesis-security）。
#[cfg(feature = "plugins-wasm")]
pub(crate) mod plugin_bridge;

/// ④：plugin-vm 宿主装载器（vm-display feature 门控，implies vm
/// ——display_port_query 数据源是 VmSupervisor）。
#[cfg(feature = "vm-display")]
pub(crate) mod vm_display_loader;

/// plugin-vm 库文件查找 + v4 签名闸（vm feature 门控）——装载臂
/// （vm_display_loader）与资源释放臂（vm_resources）的统一定义。
#[cfg(feature = "vm")]
pub(crate) mod vm_plugin_lib;

/// 插件库文件查找 + v4 签名闸（无 feature 门；PluginLibSpec 参数化
/// 插件名）——VM（vm_plugin_lib 薄壳）与 roaming（roaming_plugin_loader）
/// 两个装载臂的统一定义。
pub(crate) mod plugin_lib;

/// plugin_roaming 宿主装载器（C-ABI 解冻第二例：新式交互插件样板——
/// 常驻服务 + 同步 FFI + vtable 双向回调；起 feature 门已删，恒编译）。
/// 装载/调用/停机三面：QUIC 中继服务端面自起经本装载器
/// 走插件（iroh 家族重依赖随迁出主二进制）。
pub(crate) mod roaming_plugin_loader;

/// plugin_mail 宿主装载器（C-ABI 解冻第四例：邮件基础设施——SMTP/POP3
/// 服务端 + 客户端发信；roaming 同款装载纪律，恒编译）。双闸：总闸
/// `config.mail.json` enabled（缺省 false）+ 名册开关（config.plugin.native.json）；
/// password_ref 宿主解析注入（插件不见 vault）；notify/audit 经静态槽分发。
pub(crate) mod mail_plugin_loader;

/// plugin_resources 宿主装载器（C-ABI 解冻第三例：纯数据资源载体——无
/// init/vtable/停机语义，装载即静止）。附加资源统一载体（首例 persona-catalog
/// 快照），缺席 = 消费方诚实降级纯在线。
pub(crate) mod resources_plugin_loader;

#[cfg(test)]
pub(crate) mod native_plugins_tests;
