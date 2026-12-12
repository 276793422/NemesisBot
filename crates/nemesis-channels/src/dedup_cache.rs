//! 通道去重缓存超限淘汰（BUG-20261211-016）。
//!
//! std `HashMap` 迭代序随进程随机种子漂移（`RandomState`），裸
//! `keys().take(n)` 每次进程淘汰的是随机的一半——新近消息的去重记录可能被
//! 错杀（relay 重连重放窗口内事件时去重失效 → 重复投递），最旧记录反而可能
//! 保留。统一语义：**超限按插入序淘汰最旧、保留最新**。
//!
//! 插入序由 value 里的递增序号承载（`AtomicU64::fetch_add` 取号，锁外取号
//! 安全——序号只区分登记先后）：mastodon 通知 id 是跨位数数字串、nostr 事件
//! id 是内容哈希、qq msg_id 形态不受控，key 本身都不可排序；key 天然有序的
//! 通道（signal 时间戳）直接按键升序淘汰，不经本模块。
//!
//! 序号按调用序单调递增：取号在查重前（`fetch_add` 先于写锁），重复事件
//! 已取号但不落表（查重命中即返回）也无妨——被跳过的序号只影响绝对值
//! 不影响相对次序（BUG-20261211-019：初版误述「不消耗序号」，与三处
//! `fetch_add` 先于查重的实现矛盾）。

use std::collections::HashMap;

/// 超限淘汰（触发闸内聚的单一真相源）：`map.len()` 超过 `limit` 时，按
/// value（插入序号）升序删除最旧 `keep` 条；未超限为无害空操作。返回被
/// 淘汰的键（未超限返回空）——供只持快照不持真表的调用方（DashMap 等）
/// 按清单同步删除。
pub(crate) fn evict_oldest_by_seq<K: Eq + std::hash::Hash + Clone>(
    map: &mut HashMap<K, u64>,
    limit: usize,
    keep: usize,
) -> Vec<K> {
    if map.len() <= limit {
        return Vec::new();
    }
    let mut by_seq: Vec<(u64, K)> = map.iter().map(|(k, &v)| (v, k.clone())).collect();
    by_seq.sort_by_key(|(seq, _)| *seq);
    let evicted: Vec<K> = by_seq.into_iter().take(keep).map(|(_, key)| key).collect();
    for key in &evicted {
        map.remove(key);
    }
    evicted
}

#[cfg(test)]
mod tests;
