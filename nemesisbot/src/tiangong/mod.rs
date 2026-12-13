//! 天工域（域收敛批0 2026-12-11）：知识库引擎/gateway 装配桥件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// 天工知识库引擎（feature=`tiangong`，2026-12-03 计划）：三阶段流水线
/// （盘点→逐文件摘要→分层综合）程序主导生成知识库。磁盘=真相（meta 全
/// 落盘，重启即恢复）、gate=manual（用户点击=授权）、estop 冻结。裁决
/// 纯函数（ignore/白名单/伴生映射/状态机）与本模块同文件单测。
#[cfg(feature = "tiangong")]
pub(crate) mod tiangong_engine;

/// 天工 gateway 装配桥（feature=`tiangong`，2026-12-03 计划 B2）：LLM
/// 调用器（动态 loop 槽 + estop）+ WSAPI 面适配器（窄 trait 槽）+ SSE
/// 泵 + post_agent 装配入口。
#[cfg(feature = "tiangong")]
pub(crate) mod tiangong_gateway;
