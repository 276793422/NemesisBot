//! BUG-20261211-016 回归锁：超限淘汰按插入序号（最旧出局、最新保留），
//! 修复前 HashMap 迭代序随机 → 淘汰哪一半每次进程都不同。

use super::evict_oldest_by_seq;
use std::collections::HashMap;

#[test]
fn evicts_the_smallest_seq_entries() {
    let mut map: HashMap<String, u64> = HashMap::new();
    // 插入顺序与序号刻意错开：淘汰必须按 value 序号，而非插入结构或其他偶然序。
    let order = [
        7u64, 3, 11, 0, 15, 5, 19, 1, 13, 8, 2, 17, 9, 4, 14, 6, 10, 12, 16, 18,
    ];
    for (i, &seq) in order.iter().enumerate() {
        map.insert(format!("k{i:02}"), seq);
    }
    evict_oldest_by_seq(&mut map, 10, 10);
    assert_eq!(map.len(), 10);
    // 序号 0-9（最小的 10 条）出局、10-19 保留
    for (i, &seq) in order.iter().enumerate() {
        let present = map.contains_key(&format!("k{i:02}"));
        assert_eq!(present, seq >= 10, "k{i:02}（seq={seq}）在场={present}");
    }
}

#[test]
fn no_op_when_not_above_limit() {
    let mut map: HashMap<u32, u64> = HashMap::new();
    for i in 0..5u32 {
        map.insert(i, i as u64);
    }
    evict_oldest_by_seq(&mut map, 10, 10);
    assert_eq!(map.len(), 5, "未超限不动");
}

#[test]
fn no_op_at_exact_limit_boundary() {
    let mut map: HashMap<u32, u64> = HashMap::new();
    for i in 0..10u32 {
        map.insert(i, i as u64);
    }
    evict_oldest_by_seq(&mut map, 10, 5);
    assert_eq!(map.len(), 10, "len == limit 边界不动（触发是严格大于）");
}
