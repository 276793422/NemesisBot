//! 无人值守自动放行守卫（RAII 任务窗）。
//!
//! BUG 背景（2026-12-03_无人值守看板worker会话不自动挂审批放行：BUG 原件
//! 未独立成文，发现记录见 2026-12-02_看板需求级挑战回路与修订涟漪计划 项2；
//! BUG-20261221-031）：
//! 「无人值守」考勤模式只管派发节奏，不管审批面——无人值守派发的 worker
//! 会话（本地 detached / 集群 B 端 / 主端评审取证）遇到 High/Critical 操作
//! 照样逐张弹审批卡，300s 超时自动拒绝 × N = 任务窗内全军覆没。本守卫给
//! 三处无人值守执行窗挂「会话级全部放行」（[`SessionAllowAllState`] 内存
//! 态），任务窗结束 RAII 摘除；审计归因保持 `session_allow_all` 不变
//! （auditor 臂不感知是谁挂的，审批卡语义零改动）。
//!
//! **边界（刻意收窄）**：
//! - 只翻内存态，不写 sidecar——派发/评审会话是一次性任务会话
//!   （run_detached 不写 session store/chat_log），sidecar 双写会留下永不
//!   重跑会话的 hydrate 残留（重启后僵尸放行条目）。任务窗语义 = 内存态
//!   随任务生灭。
//! - 用户意志优先：arm 前已手工启用 = 不接管（任务窗结束也不摘）；任务窗
//!   内用户重开的条目 Drop 时 since 失配不删（后写的用户意志不被任务窗
//!   回收覆盖）。
//! - 状态槽缺席（headless run/acp / 单测环境未注入）= [`Self::arm`] 返回
//!   `None` 无守卫（诚实降级，不 panic 不报错）。
//! - 硬 deny / estop / fail-closed 不在射程（auditor 判定序里 session
//!   allow-all 只折 RequireApproval 卡，硬拦截优先级更高）。

use std::sync::Arc;

use nemesis_security::session_allow_all::SessionAllowAllState;

/// 单次无人值守执行窗的放行守卫：`arm()` 挂、`Drop` 摘；`None` = 未挂
/// （状态槽缺席 / 用户已手工接管 / 空 session key），Drop 无操作。
pub struct UnattendedApprovalGuard {
    state: Arc<SessionAllowAllState>,
    key: String,
    /// arm 时 `set` 返回的 since——Drop 只摘自己挂的条目（失配 = 用户重开）。
    since: String,
}

impl UnattendedApprovalGuard {
    /// 生产入口：读 gateway 装配的全局状态槽（headless/单测 = None 无守卫）。
    pub fn arm(session_key: &str) -> Option<Self> {
        if session_key.is_empty() {
            return None;
        }
        let Some(state) = nemesis_web::handlers::security::session_allow_all_state() else {
            tracing::debug!(
                "[UnattendedApproval] 状态槽缺席（headless/单测），不挂自动放行: {session_key}"
            );
            return None;
        };
        Self::arm_with_state(&state, session_key)
    }

    /// 可注入核心（单测驱动；生产由 [`Self::arm`] 供槽）。
    pub fn arm_with_state(state: &Arc<SessionAllowAllState>, session_key: &str) -> Option<Self> {
        if session_key.is_empty() {
            return None;
        }
        // 用户意志优先：已手工启用 = 不接管（任务窗结束也不摘）。
        if let Some((true, _, _)) = state.status(session_key) {
            tracing::info!("[UnattendedApproval] 会话已是手工放行态，不接管: {session_key}");
            return None;
        }
        let (since, _) = state.set(session_key, true);
        tracing::info!(
            "[UnattendedApproval] 无人值守会话自动挂全部放行: {session_key}（任务窗 RAII 摘除）"
        );
        Some(Self {
            state: Arc::clone(state),
            key: session_key.to_string(),
            since,
        })
    }
}

impl Drop for UnattendedApprovalGuard {
    fn drop(&mut self) {
        // 只摘自己挂的条目：任务窗内用户重开（since 被覆盖）= 失配不删。
        if let Some((true, since, count)) = self.state.status(&self.key)
            && since == self.since
        {
            self.state.remove(&self.key);
            tracing::info!(
                "[UnattendedApproval] 任务窗结束摘除自动放行: {}（本期自动批准 {count} 条）",
                self.key
            );
        }
    }
}

#[cfg(test)]
mod tests;
