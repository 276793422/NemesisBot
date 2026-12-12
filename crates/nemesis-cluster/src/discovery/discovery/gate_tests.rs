//! [`AnnounceWarnGate`] 限频闸门单测。

use super::{AnnounceWarnGate, DRIFT_WARN_THRESHOLD_SECS};
use std::time::Duration;

#[test]
fn test_first_admit_always_allowed() {
    let gate = AnnounceWarnGate::new();
    assert!(gate.admit("node-a"));
}

#[test]
fn test_second_admit_within_cooldown_blocked() {
    let gate = AnnounceWarnGate::new();
    assert!(gate.admit("node-a"));
    assert!(!gate.admit("node-a"), "同一 key 在 cooldown 窗口内应被拦");
}

#[test]
fn test_different_keys_independent() {
    let gate = AnnounceWarnGate::new();
    assert!(gate.admit("node-a"));
    assert!(gate.admit("node-b"), "不同 key 互不影响");
}

#[test]
fn test_custom_short_cooldown_allows_after_expiry() {
    let gate = AnnounceWarnGate::with_cooldown(Duration::from_millis(50));
    assert!(gate.admit("node-a"));
    assert!(!gate.admit("node-a"));
    std::thread::sleep(Duration::from_millis(80));
    assert!(gate.admit("node-a"), "cooldown 过后应重新放行");
}

#[test]
fn test_default_impl() {
    let _: AnnounceWarnGate = AnnounceWarnGate::default();
}

#[test]
fn test_drift_threshold_value() {
    assert_eq!(DRIFT_WARN_THRESHOLD_SECS, 60);
}

// BUG-20261212-075 回归：键空间有界（node_id 攻击者可控，明文模式无
// token 校验，过期/漂移丢弃路径每包 admit 一个新键——旧实现永不淘汰，
// 按 UDP 包速率无界增长）。
#[test]
fn test_admit_key_space_bounded() {
    let gate = AnnounceWarnGate::new();
    // 超灌 CAP 两倍的随机 key，断言长度帽在上限附近（清扫后仍满则
    // 每次逐出一条 → 稳态 ≤ CAP + 少量新插入余量）。
    let total = AnnounceWarnGate::CAP * 2;
    for i in 0..total {
        gate.admit(&format!("rogue-node-{i:06}"));
    }
    assert!(
        gate.len() <= AnnounceWarnGate::CAP + 16,
        "键空间必须有界：len={} 上限={}+清扫余量",
        gate.len(),
        AnnounceWarnGate::CAP
    );
    // 注：幸存 key（未被逐出）在 cooldown 内重新 admit 恒 false——那是
    // 限频闸本职语义（test_second_admit_within_cooldown_blocked 已钉），
    // 被逐出 key 的后果只是下一条同 key 多一条 WARN（日志卫生，非正确性），
    // 无独立断言面。
}

#[test]
fn test_admit_sweep_reclaims_expired_entries() {
    let gate = AnnounceWarnGate::with_cooldown(Duration::from_millis(40));
    // 灌满 CAP 个短 cooldown key，等它们全部过期后再灌新 key——过期
    // 清扫应整体回收，新 key 全部可放行且长度回落。
    for i in 0..AnnounceWarnGate::CAP {
        assert!(gate.admit(&format!("exp-node-{i:06}")));
    }
    std::thread::sleep(Duration::from_millis(60));
    // 触发清扫：插一个新 key
    assert!(gate.admit("fresh-node"));
    assert!(
        gate.len() < AnnounceWarnGate::CAP,
        "过期清扫应回收满屏过期条目：len={}",
        gate.len()
    );
}
