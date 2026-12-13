//! VM 域（域收敛批0 2026-12-11）：同步引擎/资源释放/浏览器工具件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// browser 工具（VM 档 guest 内 headless chromium 的宿主侧入口；
/// 仅 VM 档诚实执行，注册闸 = persistent 路由在场）。
pub(crate) mod browser_tool;

/// （VM 项目工作副本）：gateway 同步引擎——宿主项目目录 ↔ VM
/// /workspace 的工作树对齐（开工全量 + 基线账本 + 排除规则/路径翻译
/// 单点）。消费方 = 项目路由开工闸（projects manager）+ WSAPI/CLI
/// 强制重扫。
#[cfg(feature = "vm")]
pub(crate) mod vm_sync;

/// plugin-vm 内嵌资源释放臂（vm feature 门控）：dlopen 取内嵌资源
/// （镜像构建脚本 + guest 双架构 ELF）落盘 workspace/tools/vm/released/
/// ——「用的时候释放」，分发面只剩单个插件库文件。
#[cfg(feature = "vm")]
pub(crate) mod vm_resources;
