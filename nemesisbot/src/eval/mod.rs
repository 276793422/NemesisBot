//! eval 域（域收敛批0 2026-12-11）：评估器/加固/沙盒 worker 件归拢。
//! 域门不带 cfg；条目 cfg 逐字随迁（形态统一，闸住条目不住门）。

/// eval 结果评估器（规则驱动三分类；纯函数读报告，无 Windows API——
/// rules 管理命令在所有平台可用）。
#[cfg(feature = "eval")]
pub(crate) mod eval_assessor;

/// 自动加固（安全图谱）：eval 风险结论 → LLM 加固建议生成/落盘/
/// 人工确认写回。模块本体纯逻辑跨平台（apply 是纯文件操作），生成侧
/// 只被 Windows-only 的 eval 评估链调用。eval × compliance 双闸（批 0
/// 编译裁剪 2026-12-06）：W5 合规增强包射程——eval-only 组合下整模块缺席。
#[cfg(all(feature = "eval", feature = "compliance"))]
pub(crate) mod eval_hardening;

#[cfg(feature = "eval")]
pub(crate) mod eval_worker;
