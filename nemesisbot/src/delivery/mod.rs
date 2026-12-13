//! 交付域（域收敛批0 2026-12-11）：交付闸/卫生闸/账本件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// （持久 Agent 实体）：worker 侧交付分支捕获——
/// 仅 cluster 形态消费（execute_new_task/resume_task 成功收口）。
#[cfg(feature = "cluster")]
pub(crate) mod delivery_gate;

/// 交付面卫生闸（BUG 2026-12-01 #3）：本地派发捕获前把基线以来变更面中
/// 的 bot 运行状态特征件 quarantine-move 出交付树（机器兜底臂；消费点在
/// crate::board::local_dispatch::capture_delivery）。扫描面 = 基线以来 git diff
///（checkpoint-git 门，BUG-20261202-019 矩阵 minimal-iot 实录：git2 裸引
/// E0433）——关 = 变更面不存在，卫生闸诚实缺席，捕获主链路零变化。
#[cfg(feature = "checkpoint-git")]
pub(crate) mod delivery_hygiene;

/// A 端交付账本 web 面（deliveries bridge 实现）——
/// 以 tasks.db deliveries 表为准，无 feature 依赖，裁剪形态下查空账本诚实
/// 可用（写入面只在 cluster 回调/评审里产生）。
pub(crate) mod delivery_ledger;
