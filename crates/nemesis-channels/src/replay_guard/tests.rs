//! BUG-20261230-001 回归锁：重放防护原语（时效窗判定 / 有界 FIFO 去重表 /
//! 统一闸）契约钉。

use super::*;

// ---------------------------------------------------------------------------
// timestamp_fresh
// ---------------------------------------------------------------------------

#[test]
fn fresh_within_window_both_directions() {
    let now = 1_700_000_000i64;
    // 窗内（过去/未来双向容忍时钟偏差）
    assert!(timestamp_fresh("1700000000", now, 300));
    assert!(timestamp_fresh("1699999999", now, 300)); // 过去 1s
    assert!(timestamp_fresh("1700000300", now, 300)); // 未来 300s = 窗沿含
    assert!(timestamp_fresh("1699999700", now, 300)); // 过去 300s = 窗沿含
    // 窗外
    assert!(!timestamp_fresh("1699999699", now, 300)); // 过去 301s
    assert!(!timestamp_fresh("1700000301", now, 300)); // 未来 301s
}

#[test]
fn unparseable_or_empty_timestamp_fails_closed() {
    let now = 1_700_000_000i64;
    assert!(!timestamp_fresh("", now, 300));
    assert!(!timestamp_fresh("abc", now, 300));
    assert!(!timestamp_fresh("1700000000.5", now, 300));
    assert!(!timestamp_fresh(" 1700000000x", now, 300));
    // 前后空白容忍（trim）
    assert!(timestamp_fresh(" 1700000000 ", now, 300));
    // 溢出（checked_sub 反向溢出）fail-closed
    assert!(!timestamp_fresh("9223372036854775807", now, 300));
    assert!(!timestamp_fresh("-9223372036854775808", now, 300));
}

#[test]
fn zero_window_disables_freshness_check() {
    // window=0 = 防护关闭：陈旧/垃圾 timestamp 恒真（不解析）
    assert!(timestamp_fresh("1700000000", 1_700_050_000i64, 0));
    assert!(timestamp_fresh("", 1_700_050_000i64, 0));
    assert!(timestamp_fresh("garbage", 1_700_050_000i64, 0));
}

// ---------------------------------------------------------------------------
// SeenKeys
// ---------------------------------------------------------------------------

#[test]
fn admit_first_true_duplicate_false() {
    let mut keys = SeenKeys::new(10);
    assert!(keys.admit("n1"));
    assert!(!keys.admit("n1"), "重复键必须拒绝");
    assert!(keys.admit("n2"));
    assert_eq!(keys.len(), 2);
}

#[test]
fn empty_key_always_admitted_not_registered() {
    let mut keys = SeenKeys::new(10);
    assert!(keys.admit(""));
    assert!(keys.admit(""), "空键不可去重（放行不登记）");
    assert!(keys.is_empty(), "空键不占表");
}

#[test]
fn release_allows_readmission() {
    let mut keys = SeenKeys::new(10);
    assert!(keys.admit("n1"));
    keys.release("n1");
    assert!(keys.admit("n1"), "回滚后同键必须可再登记");
    assert!(!keys.admit("n1"), "再登记后重复必须拒绝（查重在场）");
    // release 未登记键 = 无害空操作
    keys.release("never-seen");
    assert_eq!(keys.len(), 1);
}

#[test]
fn capacity_zero_table_never_registers() {
    let mut keys = SeenKeys::new(0);
    assert!(keys.admit("n1"));
    assert!(keys.admit("n1"), "容量 0 = 表不登记恒放行");
    assert!(keys.is_empty());
}

#[test]
fn fifo_evicts_oldest_beyond_capacity() {
    let mut keys = SeenKeys::new(3);
    for k in ["a", "b", "c"] {
        assert!(keys.admit(k));
    }
    assert_eq!(keys.len(), 3);
    // 第 4 条挤掉最旧的 a
    assert!(keys.admit("d"));
    assert_eq!(keys.len(), 3);
    assert!(keys.admit("a"), "a 已被淘汰，可再登记");
    assert!(!keys.admit("c"), "c 仍在表内（比 a 新）");
    // 释放中间键后 FIFO 链保持一致（release 同步摘 order）
    keys.release("d");
    assert_eq!(keys.len(), 2);
    assert!(keys.admit("d"));
}

// ---------------------------------------------------------------------------
// ReplayShield 统一闸
// ---------------------------------------------------------------------------

#[test]
fn shield_disabled_admits_everything_without_registering() {
    let shield = ReplayShield::new(0);
    assert!(!shield.enabled());
    let now = unix_now_secs();
    let stale = (now - 10_000).to_string();
    // 陈旧 + 重复键全部放行（0 = 显式回退旧行为）
    assert_eq!(shield.admit(&stale, "n1"), Ok(()));
    assert_eq!(shield.admit(&stale, "n1"), Ok(()));
    assert_eq!(shield.admit("", "n1"), Ok(()));
    // 不登记：release 幂等空操作
    shield.release("n1");
}

#[test]
fn shield_rejects_stale_then_duplicate_in_order() {
    let shield = ReplayShield::new(300);
    assert!(shield.enabled());
    let now = unix_now_secs();
    let fresh = now.to_string();
    let stale = (now - 301).to_string();

    assert_eq!(
        shield.admit(&stale, "n1"),
        Err(ReplayReject::StaleTimestamp {
            timestamp: stale.clone()
        })
    );
    assert_eq!(shield.admit(&fresh, "n1"), Ok(()), "窗内首见放行");
    assert_eq!(
        shield.admit(&fresh, "n1"),
        Err(ReplayReject::DuplicateKey),
        "同键重放拒绝"
    );
    assert_eq!(
        shield.admit("garbage", "n2"),
        Err(ReplayReject::StaleTimestamp {
            timestamp: "garbage".to_string()
        }),
        "不可解析 timestamp fail-closed"
    );
    // 拒绝路径不登记（stale / garbage 的键都还没进表）
    assert_eq!(shield.admit(&fresh, "n2"), Ok(()));
    // 回滚后再放行
    shield.release("n2");
    assert_eq!(shield.admit(&fresh, "n2"), Ok(()));
}

#[test]
fn default_constants_pinned() {
    assert_eq!(DEFAULT_REPLAY_WINDOW_SECS, 300);
    assert_eq!(SEEN_KEYS_CAPACITY, 10000);
}
