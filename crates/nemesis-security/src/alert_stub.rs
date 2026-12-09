//! alert 裁剪态 no-op shim（批 0 编译裁剪，2026-12-06）。
//!
//! alert 模块三态的第二态：`security` × `compliance` 恰好只开一个时，
//! 以本 shim 顶替真实现同名模块（真实现要求 `all(security, compliance)`
//! ——W1-W6 增强包与 8 层底座同在）。行为 = **恒静默**：
//! - [`emit`]/[`emit_attributed`]/[`emit_event`] 丢弃事件（不落盘、不出
//!   口、不跑 tap）——事件面是合规增强包的观测通道，裁剪态用户显式关闭，
//!   静默是诚实语义（不 warn 不 report degraded，与 storage_enc stub 同纪律）；
//! - 类型面（AlertLevel/AlertKind/SecurityAlertEvent/AlertDigest）经
//!   `alert_types` 单一真相源完整保留——`crate::alert::AlertKind` 等消费
//!   路径两态逐字节一致，8 层核心 emit 点（pipeline/integrity）零织入；
//! - 注册/配置/水泵/测试辅助全部 no-op（签名与真实现逐一对齐）。
//!
//! 缺席态：`security` 与 `compliance` 全关 → 模块整个不编译（emit 点
//! 所属模块同缺席，无悬空引用）。

use std::path::PathBuf;
use std::sync::Arc;

// 类型面单一真相源 re-export（pub use 兼引入作用域；消费路径
// `crate::alert::AlertKind` 两态零漂移）。
pub use crate::alert_types::{AlertDigest, AlertKind, AlertLevel, SecurityAlertEvent};

/// 装配告警 hub（no-op）。
pub fn configure(_cfg: &nemesis_config::SecurityAlertsConfig, _jsonl_dir: PathBuf) {}

/// 注册具名出口（no-op）。
pub fn register_outlet(_name: &str, _handler: Arc<dyn Fn(&SecurityAlertEvent) + Send + Sync>) {}

/// 注册处置联动 tap（no-op）。
pub fn register_response_tap(_handler: Arc<dyn Fn(&SecurityAlertEvent) + Send + Sync>) {}

/// 便捷发射入口：恒丢弃。
pub fn emit(
    _kind: AlertKind,
    _level: AlertLevel,
    _session_key: &str,
    _tool: &str,
    _summary: impl Into<String>,
) {
}

/// 带归因发射入口：恒丢弃。
pub fn emit_attributed(
    _kind: AlertKind,
    _level: AlertLevel,
    _session_key: &str,
    _tool: &str,
    _tool_name: &str,
    _target: &str,
    _summary: impl Into<String>,
) {
}

/// 完整事件发射：恒丢弃。
pub fn emit_event(_event: SecurityAlertEvent) {}

/// 水泵取 digest：恒空。
pub fn take_pending_digests() -> Vec<AlertDigest> {
    Vec::new()
}

/// 清空 hub 状态（no-op：无状态）。
pub fn reset_for_tests() {}

/// 当前规则数与出口名（恒 (0, [])）。
pub fn status_for_tests() -> (usize, Vec<String>) {
    (0, Vec::new())
}

/// 裁剪态行为契约测试（本 shim 只在单 feature 态编译——测试自动跟随
/// 正确状态）。显式 `#[path]` 钉死子模块位置：本文件经 lib.rs 的
/// `#[path = "alert_stub.rs"]` 装载，rustfmt 对 path 装载模块的子目录
/// 推导与 rustc 不一致（曾把 `mod tests` 解析到 src/tests.rs 报「does
/// not exist」卡死 cargo fmt）——显式路径两侧一致。
#[cfg(test)]
#[path = "alert_stub/tests.rs"]
mod tests;
