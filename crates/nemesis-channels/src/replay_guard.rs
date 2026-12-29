//! 入站回调重放防护共享件（BUG-20261230-001）。
//!
//! 自托管入站 HTTP 回调面（wechat / wecom / line）此前只做验签——签名是
//! **防伪造**而非防重放：截获的合法回调可无限原样重放（wechat/wecom 把
//! timestamp/nonce 收进签名摘要但没有时效窗与去重；line 的 body-HMAC 对
//! 同一 body 恒定）。本模块是三面共用的两个原语 + wechat/wecom 统一闸：
//!
//! - [`timestamp_fresh`]：时效窗判定（`|now − ts| ≤ window` 秒；window=0 =
//!   防护关闭恒真；空/非整数/溢出 = fail-closed 拒绝）。
//! - [`SeenKeys`]：重放键有界 FIFO 去重表（查重与登记同一调用内完成；
//!   超容量淘汰最旧——与 crate 去重惯例同语义：保留最新）。
//! - [`ReplayShield`]：wechat/wecom 统一闸（时效窗 → 键去重；window=0 =
//!   防护全关不登记——完全回退旧行为的显式开关，start 时 loud warn）。
//!
//! line 不走 [`ReplayShield`]：LINE 协议签名无时效分量，官方重放/重复
//! 投递防护机制是按事件对象的 `webhookEventId` 去重（官方文档「To detect
//! duplicates, use webhookEventId」），通道侧直接用 [`SeenKeys`] 按事件
//! ID 去重。
//!
//! 与 [`crate::dedup_cache`] 的关系：那边是 HashMap 快照的「超限淘汰最旧
//! 一半」助手（调用方持 map 快照，超限时批量淘汰一半）；本模块是有界 FIFO
//! 表本体（容量精确、逐条淘汰 O(1)）。淘汰语义同源（最旧出局、最新保留），
//! 实现不共用——FIFO 场景批量淘汰助手反而引入排序开销。
//!
//! 窗口缺省 300s（[`DEFAULT_REPLAY_WINDOW_SECS`]）。typed 配置段
//! （nemesis-config）因依赖方向（config ← channels）不能引通道侧常量，
//! 两侧各写 300，由 nemesisbot 侧同步钉防漂移。

use std::collections::{HashSet, VecDeque};
use std::time::{SystemTime, UNIX_EPOCH};

/// 重放防护时效窗缺省（秒）；`0` = 关闭重放防护。typed 配置段同值写死
/// （依赖方向不能引本常量），nemesisbot 侧同步钉防漂移。
pub const DEFAULT_REPLAY_WINDOW_SECS: u64 = 300;

/// 重放键去重表容量（wechat/wecom nonce、line webhookEventId 共用）。
/// 量级对齐 crate 去重惯例（email/mastodon/nostr/qq 的 10000/5000）。
pub const SEEN_KEYS_CAPACITY: usize = 10000;

/// 当前 UNIX 时间（秒）；时钟早于纪元按 0 处理（不 panic）。
pub fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 时效窗判定：`|now − ts| ≤ window_secs`（边界含窗沿）。
///
/// - `window_secs == 0`：防护关闭，恒真（不解析）；
/// - ts 空 / 非十进制整数 / 溢出：fail-closed 拒绝（假 `false`）；
/// - 秒级时间戳（微信/企业微信回调形态）。
pub fn timestamp_fresh(ts: &str, now_unix: i64, window_secs: u64) -> bool {
    if window_secs == 0 {
        return true;
    }
    let Ok(ts) = ts.trim().parse::<i64>() else {
        return false;
    };
    match now_unix.checked_sub(ts) {
        Some(delta) => delta.unsigned_abs() <= window_secs,
        None => false,
    }
}

/// 重放键有界 FIFO 去重表：首见登记、重复拒绝、超容量淘汰最旧。
#[derive(Default)]
pub struct SeenKeys {
    seen: HashSet<String>,
    order: VecDeque<String>,
    capacity: usize,
}

impl SeenKeys {
    /// `capacity == 0` = 表不登记（[`Self::admit`] 恒放行）。
    pub fn new(capacity: usize) -> Self {
        Self {
            seen: HashSet::new(),
            order: VecDeque::new(),
            capacity,
        }
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }

    /// 首见登记并返回 `true`；重复返回 `false`（查重与登记同一调用，原子）。
    /// 空键恒放行不登记——无键可查，若把空键也登记，所有无键请求会被折叠
    /// 成一条（qq should_dispatch 空 msg_id 同款判据）。
    pub fn admit(&mut self, key: &str) -> bool {
        if key.is_empty() {
            return true;
        }
        if self.seen.contains(key) {
            return false;
        }
        if self.capacity == 0 {
            return true;
        }
        self.seen.insert(key.to_string());
        self.order.push_back(key.to_string());
        while self.order.len() > self.capacity {
            if let Some(oldest) = self.order.pop_front() {
                self.seen.remove(&oldest);
            }
        }
        true
    }

    /// 回滚登记（发布失败让平台重试同键可达；未登记过为无害空操作）。
    pub fn release(&mut self, key: &str) {
        if self.seen.remove(key) {
            self.order.retain(|k| k != key);
        }
    }
}

/// wechat/wecom 统一重放闸：时效窗 + nonce 去重。
pub struct ReplayShield {
    window_secs: u64,
    seen: parking_lot::Mutex<SeenKeys>,
}

/// 统一闸拒绝原因（调用方按变体给 warn 日志）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplayReject {
    /// timestamp 在时效窗外（含不可解析——fail-closed）。
    StaleTimestamp { timestamp: String },
    /// 重放键已见（重放/重复投递）。
    DuplicateKey,
}

impl ReplayShield {
    pub fn new(window_secs: u64) -> Self {
        Self {
            window_secs,
            seen: parking_lot::Mutex::new(SeenKeys::new(SEEN_KEYS_CAPACITY)),
        }
    }

    pub fn window_secs(&self) -> u64 {
        self.window_secs
    }

    /// 防护是否在场（`window_secs == 0` = 显式关闭）。
    pub fn enabled(&self) -> bool {
        self.window_secs != 0
    }

    /// 统一闸：`window_secs == 0` = 全部放行且不登记；否则先时效窗后键去重
    /// （查重与登记同一互斥锁内，原子）。`Err` = 拒绝；`Ok(())` = 已登记——
    /// 本笔回复失败路径（平台会重试）需调 [`Self::release`] 回滚。
    pub fn admit(&self, timestamp: &str, key: &str) -> Result<(), ReplayReject> {
        if !self.enabled() {
            return Ok(());
        }
        if !timestamp_fresh(timestamp, unix_now_secs(), self.window_secs) {
            return Err(ReplayReject::StaleTimestamp {
                timestamp: timestamp.to_string(),
            });
        }
        if !self.seen.lock().admit(key) {
            return Err(ReplayReject::DuplicateKey);
        }
        Ok(())
    }

    /// 回滚登记（`window_secs == 0` 时无登记，幂等空操作）。
    pub fn release(&self, key: &str) {
        if self.enabled() {
            self.seen.lock().release(key);
        }
    }
}

#[cfg(test)]
mod tests;
