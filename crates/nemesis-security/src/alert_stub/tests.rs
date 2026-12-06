//! alert 裁剪态 no-op shim 行为契约（批 0 编译裁剪 2026-12-06）。
//!
//! 本测试文件随 shim 模块只在「security × compliance 恰好只开一个」态进
//! 编译（真实现测试在 `alert/` 下，三态互斥不重复跑）。契约 = **恒静默**：
//! emit 三入口丢弃事件且不触碰已注册出口/tap，水泵恒空、状态恒零。

use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// emit 全入口静默：注册过的出口与 tap 收不到任何回调，
/// 水泵 digest 恒空、状态恒 (0, [])。
#[test]
fn emit_all_entries_silent_no_outlet_calls() {
    reset_for_tests();
    let outlet_calls = Arc::new(AtomicUsize::new(0));
    let tap_calls = Arc::new(AtomicUsize::new(0));
    let o = outlet_calls.clone();
    register_outlet(
        "probe",
        Arc::new(move |_e| {
            o.fetch_add(1, Ordering::SeqCst);
        }),
    );
    let t = tap_calls.clone();
    register_response_tap(Arc::new(move |_e| {
        t.fetch_add(1, Ordering::SeqCst);
    }));
    // 三入口各发一发（便捷/带归因/完整事件）。
    emit(
        AlertKind::PipelineIntercept,
        AlertLevel::Medium,
        "session-1",
        "exec",
        "stub 契约探针",
    );
    emit_attributed(
        AlertKind::EstopTriggered,
        AlertLevel::Critical,
        "session-1",
        "exec",
        "process_exec",
        "target-x",
        "stub 契约探针·归因",
    );
    let event = SecurityAlertEvent::now(
        AlertKind::ApprovalDenied,
        AlertLevel::High,
        "session-1",
        "write_file",
        "stub 契约探针·完整".to_string(),
    );
    emit_event(event);
    // 出口/tap 零回调（事件被丢弃——裁剪态用户显式关闭了事件面）。
    assert_eq!(outlet_calls.load(Ordering::SeqCst), 0, "出口不应收到回调");
    assert_eq!(tap_calls.load(Ordering::SeqCst), 0, "tap 不应收到回调");
    // 水泵与状态投影恒空。
    assert!(take_pending_digests().is_empty(), "水泵恒空");
    let (rules, outlets) = status_for_tests();
    assert_eq!(rules, 0, "规则数恒 0");
    assert!(
        outlets.iter().all(|n| n != "probe"),
        "出口名册不投影注册（no-op 注册面）"
    );
}

/// 类型面零漂移：parse/as_str 往返与真实现同源（alert_types 单一真相源）。
#[test]
fn type_surface_roundtrip_intact() {
    assert_eq!(AlertLevel::parse("critical"), Some(AlertLevel::Critical));
    assert_eq!(AlertKind::ChainVerifyFailed.as_str(), "chain_verify_failed");
}
