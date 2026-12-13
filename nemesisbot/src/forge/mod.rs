//! Forge 域（域收敛批0 2026-12-11）：行为回归执行器/习惯画像服务件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// Forge A 线行为回归执行器（SkillTestRunner 实现 + C 线重放执行面，feature=forge）。
#[cfg(feature = "forge")]
pub(crate) mod forge_test_runner;

/// 用户习惯画像周期任务（自进化升级 B 线）。唯一消费者 = agent_factory
/// 的 forge 闸装配块（反思通道依赖 nemesis-forge）——随 forge feature
/// 同闸，无 forge 构建整模块缺席。
#[cfg(feature = "forge")]
pub(crate) mod profile_service;
