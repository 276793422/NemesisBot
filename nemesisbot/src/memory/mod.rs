//! 记忆域（域收敛批0 2026-12-11）：召回质量闸/内容闸件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// 记忆投毒隔离的内容闸桥（批三）：注入检测 + eval 规则双信号
/// 扫描，挂 `MemoryManager::set_content_gate`——可疑记忆入库隔离留取证。
#[cfg(all(feature = "memory", feature = "security"))]
pub(crate) mod memory_content_gate;

/// 项2 P2 召回质量闸 gateway 侧装配（memory.recall_gate → 小模型判定
/// 通道 → RecallGate）。消费点 = agent_factory set_memory_inject 块；
/// 无 memory feature 时模块空置（装配块不编译）。
#[cfg(feature = "memory")]
pub(crate) mod recall_gate;

#[cfg(all(test, feature = "memory"))]
pub(crate) mod recall_gate_tests;

#[cfg(all(test, feature = "memory", feature = "security"))]
pub(crate) mod memory_content_gate_tests;
