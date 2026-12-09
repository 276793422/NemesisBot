//! 评审回复等待注册表（看板评审等待事件化，2026-12-02）。
//!
//! 背景（NB-5 实录）：本地派发 worker 等评审回复此前靠「sleep 预算 + 醒后
//! 轮询」的盲睡节奏——回复在睡眠期第 N 秒到达，worker 仍睡满剩余预算。
//! 本模块提供「阻塞等待原语」的事件内核：worker 注册等待后阻塞（tokio
//! await，零 token 零 LLM 轮），新评论到达即唤醒。
//!
//! **内核单点铁律**（计划 §集群档边界）：唤醒判定（[`ReplyWaitRegistry::
//! accept_comment`])是 self/system 过滤的单一真相源——进程内事件臂（store
//! 收口 notify）与外部写入兜底轮询臂（工具侧）共用同一判定函数，严禁两套。
//!
//! 唤醒源（两臂，同判定）：
//! - **进程内事件臂**：[`crate::BoardStore`] 的评论写收口（[`crate::
//!   BoardStore::add_comment`] / [`crate::BoardStore::post_message`] ISSUE
//!   臂）成功后调 [`ReplyWaitRegistry::notify_comment`]——同进程写入
//!   （Dashboard comment.add、评审链系统评论）秒级唤醒；
//! - **外部写入兜底臂**：CLI 进程（`nemesisbot issue comment`）与集群同步
//!   不经 gateway 进程的 store 实例——工具侧轮询臂（~5s 一次 SQLite 增量
//!   查）兜底捞起；注册表空转（无 waiter）时轮询不启动，零开销。
//!
//! 过滤语义（计划书原文「排除 self/system actor」）：
//! - **self**：注册时声明的作者身份（worker 自己）与评论作者精确等值
//!   （kind+id）→ 不唤醒（worker 发完邀请评论立刻进入等待，自己的邀请
//!   评论不能把自己吵醒；同单其他身份的 agent/admin 评论正常唤醒）；
//! - **system actor**：`author.kind == "system"`（autopilot/回流/停车注记
//!   等机械写入）不唤醒——worker 等的是人（admin）或评审 agent（agent）。
//!
//! 集群档边界：跨节点事件传导（回复在 A 端、worker 在 B 端）首批不做，
//! 集群 worker loop 不注册等待工具；本注册表是未来集群档接入的同一内核
//! （callback 通道接 [`ReplyWaitRegistry`] 即可，不得另起炉灶）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::assignment::Actor;
use crate::models::Comment;

/// 唤醒判定 + self/system 过滤（**单一真相源**）：两臂（进程内 notify 与
/// 外部写入轮询）必须共用本函数，字面量漂移 = 两臂行为分裂。
///
/// 返回 true = 该评论应唤醒等待者。
pub fn accept_comment(comment: &Comment, exclude_author: &Actor) -> bool {
    // system actor 机械写入不唤醒（停车注记/回流/autopilot）。
    if comment.author.kind == "system" {
        return false;
    }
    // worker 自己的评论不唤醒（邀请评论自发自收）。
    if comment.author == *exclude_author {
        return false;
    }
    true
}

/// 等待者在注册表里的行。`tx` 为有界通道（唤醒即醒即 drop，有界(8) 足够；
/// 满时丢事件——轮询兜底臂可捞，不阻塞 store 写路径）。
struct WaiterEntry {
    tx: tokio::sync::mpsc::Sender<WaitReply>,
    exclude_author: Actor,
    token: u64,
}

/// 唤醒消息：携带触发唤醒的评论全文（作者 + 内容）——worker 拿到即可裁决，
/// 无需二次查询。
#[derive(Debug, Clone)]
pub struct WaitReply {
    pub comment: Comment,
}

/// 评审回复等待注册表（进程级单例，[`crate::BoardStore`] 直建直持——免装
/// 配、空转零开销：HashMap 空 + Mutex 无竞争）。
#[derive(Default)]
pub struct ReplyWaitRegistry {
    waiters: Mutex<HashMap<i64, Vec<WaiterEntry>>>,
    token_seq: std::sync::atomic::AtomicU64,
}

/// 等待注册的 RAII 注销守卫：drop 时从注册表摘除本等待者（正常唤醒返回 /
/// 超时返回 / estop-取消 chokepoint drop 在飞 future 三条路径统一收口）。
pub struct WaitRegistration {
    registry: Arc<ReplyWaitRegistry>,
    issue_id: i64,
    token: u64,
}

impl std::fmt::Debug for WaitRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WaitRegistration")
            .field("issue_id", &self.issue_id)
            .field("token", &self.token)
            .finish()
    }
}

impl Drop for WaitRegistration {
    fn drop(&mut self) {
        self.registry.unregister(self.issue_id, self.token);
    }
}

impl ReplyWaitRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册等待者：`issue_id` 维度；`exclude_author` = 注册方自身身份
    /// （self 过滤锚）。返回（接收端，RAII 守卫）——守卫 drop 即注销。
    pub fn register(
        self: &Arc<Self>,
        issue_id: i64,
        exclude_author: Actor,
    ) -> (tokio::sync::mpsc::Receiver<WaitReply>, WaitRegistration) {
        let token = self
            .token_seq
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let mut map = self.waiters.lock().expect("wait registry poisoned");
        map.entry(issue_id).or_default().push(WaiterEntry {
            tx,
            exclude_author,
            token,
        });
        let reg = WaitRegistration {
            registry: Arc::clone(self),
            issue_id,
            token,
        };
        (rx, reg)
    }

    /// store 评论写收口调用（进程内事件臂）。无 waiter = 立即返回（零开销）。
    pub fn notify_comment(&self, comment: &Comment) {
        let mut map = self.waiters.lock().expect("wait registry poisoned");
        let Some(entries) = map.get_mut(&comment.issue_id) else {
            return;
        };
        entries.retain(|e| {
            if !accept_comment(comment, &e.exclude_author) {
                return true; // 不唤醒，等待者保留
            }
            // try_send 失败（接收端已 drop / 满）= 等待者已不在等待，摘除。
            e.tx.try_send(WaitReply {
                comment: comment.clone(),
            })
            .is_ok()
        });
    }

    /// 在途等待者总数（可观测 + 轮询兜底开关联动）。
    pub fn waiter_count(&self) -> usize {
        let map = self.waiters.lock().expect("wait registry poisoned");
        map.values().map(|v| v.len()).sum()
    }

    fn unregister(&self, issue_id: i64, token: u64) {
        let mut map = self.waiters.lock().expect("wait registry poisoned");
        if let Some(entries) = map.get_mut(&issue_id) {
            entries.retain(|e| e.token != token);
            if entries.is_empty() {
                map.remove(&issue_id);
            }
        }
    }
}

#[cfg(test)]
mod tests;
