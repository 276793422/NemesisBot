//! webchat 域（网页聊天驱动通道，2026-12-11 计划 M1/M1.5；域收敛并入
//! 2026-12-12）：进程内 Provider + gateway 装配桥归拢。域门不带 cfg；
//! 条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// webchat 进程内 Provider（M1.5）：`protocol = "webchat"` 模型条目的
/// 执行体——gateway 装配期经 lane hook 注入（独立子命令保留第三方
/// OpenAI 借用面，两形态同一 Engine）。
#[cfg(feature = "webchat")]
pub(crate) mod provider;

/// webchat gateway 装配桥（M1.5）：引擎单例构造 + lane hook 注入 +
/// WSAPI 面适配器（`webchat.*` 三命令后端）。tiangong_gateway 同构。
#[cfg(feature = "webchat")]
pub(crate) mod gateway;
