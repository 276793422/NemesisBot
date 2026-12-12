//! 审批与提问域（域收敛批0 2026-12-11）：审批卡/IM 审批/提问 broker/预览/无人值守放行件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// 审批卡 diff 预览生成（挂起点把「将要发生的变化」算
/// 成 unified diff / 命令现场）。同 web_approval 门（唯一消费方）。
#[cfg(feature = "security")]
pub(crate) mod approval_preview;

/// （devtool-upgrade）：Dashboard 结构化提问 broker——question
/// 工具的阻塞端 + WSAPI question.respond/pending 端（同审批 broker 形态）。
pub(crate) mod question_broker;

/// 无人值守自动放行守卫（BUG 2026-12-03 无人值守看板worker会话不自动挂审批
/// 放行）：三处无人值守执行窗（本地派发 detached / 集群 B 端 / 主端评审
/// 取证）给任务会话挂「会话级全部放行」内存态，任务窗 RAII 摘除。消费方
/// 全在 cluster 面（local_dispatch / cluster_agent / board_review），
/// 类型面随 nemesis-security——双门同闭。
#[cfg(all(feature = "cluster", feature = "security"))]
pub(crate) mod unattended_approval;

/// 门控随消费方：唯一生产调用点在 gateway 的 security cfg 装配块内，
/// feature off 时整块消失，本模块必须同门（no-default-features 编译）。
#[cfg(feature = "security")]
pub(crate) mod web_approval;

/// (b)（devtool-upgrade）：IM 通道审批卡管理器 + 组合分流。
/// web_approval 同门（依赖 nemesis_security::auditor trait）。
#[cfg(feature = "security")]
pub(crate) mod channel_approval;
