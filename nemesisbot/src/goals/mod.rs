//! 目标域（域收敛批0 2026-12-11）：goal 工具/评估闸驱动器件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// 目标系统 agent 工具面（feature=`goals`）：`goal` 单工具三 action
/// （add/delete/disable）——防自锁（无 enable/done，完成只归评估闸），
/// 人建目标 delete 恒拒、disable 受 `goals.allow_agent_disable` 开关。
#[cfg(feature = "goals")]
pub(crate) mod goal_tool;

/// 目标系统评估闸驱动器（feature=`goals`）：bus outbound 订阅触发 turn
/// 末评估（LLM 独立评审 goal.md → DONE 落状态 / CONTINUE 注入 goal 轮）
/// + 文件保护闭包供给面（workspace_goals_guard）。裁决逻辑单一真相源在
/// nemesis-goals crate；本模块只管 IO/LLM/注入。`workspace_goals_guard`
/// 非 goals feature 构建恒 None（文件保护不设防——feature 裁剪形态）。
pub(crate) mod goals_engine;
