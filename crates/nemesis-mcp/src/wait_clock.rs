//! 等待时钟（用户应答时间不计入工具超时）。
//!
//! MCP server→client 实时请求（`elicitation/create`）要等用户在 Dashboard
//! 问题卡上作答，等待期可能远超工具调用的常规超时（默认 30s）。如果这段
//! 时间照常计入超时，用户还没来得及看卡工具调用就先超时失败——server
//! 永远等不到应答，提问能力形同虚设。
//!
//! 解法 = 调用级「暂停时钟」：一次工具调用开始时归零
//! （[`WaitClock::begin_call`]），入站请求等待用户期间持
//! [`PauseGuard`]（Drop 即恢复，取消安全），超时判定方按
//! 「预算 + 累计暂停时长」外推截止时刻。
//!
//! 活性上限：每调用累计暂停封顶 [`MAX_PAUSE_PER_CALL`]（10 分钟）——超限
//! 后暂停失效、时钟照走，调用最终仍会超时；否则一个循环发请求的 server
//! 能借用户侧的不应答把调用拖成永挂。
//!
//! 并发语义：同一时刻至多一个有效暂停（嵌套/并发 `pause()` 拿到的是
//! 无效守卫，外层守卫说了算——内层提前 Drop 不会提前恢复时钟）。

use std::sync::Mutex;
use std::time::Duration;

use tokio::time::Instant;

/// 每次调用累计暂停上限（10 分钟）。
pub const MAX_PAUSE_PER_CALL: Duration = Duration::from_secs(600);

#[derive(Debug, Default)]
struct WaitState {
    /// 已结束的暂停累计（已按上限钳制）。
    accumulated: Duration,
    /// 进行中暂停的起点。
    paused_since: Option<Instant>,
    /// 本调用是否已因触顶告警（每调用至多一次，防刷屏）。
    cap_warned: bool,
}

/// 调用级暂停时钟。一个 client 一只，全部调用串行复用（adapter 侧同
/// server 工具调用经 client 锁串行）。
#[derive(Debug)]
pub struct WaitClock {
    state: Mutex<WaitState>,
    max_pause: Duration,
}

impl Default for WaitClock {
    fn default() -> Self {
        Self::new()
    }
}

impl WaitClock {
    /// 上限取 [`MAX_PAUSE_PER_CALL`]。
    pub fn new() -> Self {
        Self::with_cap(MAX_PAUSE_PER_CALL)
    }

    /// 自定义每调用累计暂停上限（测试用小值）。
    pub fn with_cap(max_pause: Duration) -> Self {
        Self {
            state: Mutex::new(WaitState::default()),
            max_pause,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, WaitState> {
        // 临界区内不 panic；中毒态按最后已知值继续（时钟是尽力而为的
        // 辅助件，不该因它让工具调用失败）。
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 新一次工具调用开始：累计与告警标记归零。进行中的暂停一并作废
    /// （上一次调用的守卫若仍存活，其 Drop 变成 no-op）。
    pub fn begin_call(&self) {
        *self.lock() = WaitState::default();
    }

    /// 开始暂停，返回的守卫 Drop 时恢复。以下情形返回**无效守卫**
    /// （时钟照走，Drop 无副作用）：已在暂停中；本调用累计暂停已触顶。
    pub fn pause(&self) -> PauseGuard<'_> {
        let mut st = self.lock();
        if st.paused_since.is_some() {
            return PauseGuard {
                clock: self,
                since: None,
            };
        }
        if st.accumulated >= self.max_pause {
            if !st.cap_warned {
                st.cap_warned = true;
                tracing::warn!(
                    max_pause_secs = self.max_pause.as_secs(),
                    "MCP wait clock: per-call pause cap reached; user answer time now counts against the tool timeout"
                );
            }
            return PauseGuard {
                clock: self,
                since: None,
            };
        }
        let since = Instant::now();
        st.paused_since = Some(since);
        PauseGuard {
            clock: self,
            since: Some(since),
        }
    }

    /// 累计暂停时长（含进行中的暂停），已按上限钳制。
    pub fn paused_total(&self) -> Duration {
        let st = self.lock();
        let mut total = st.accumulated;
        if let Some(since) = st.paused_since {
            total = total.saturating_add(since.elapsed());
        }
        total.min(self.max_pause)
    }

    /// 当前是否处于有效暂停中。
    pub fn is_paused(&self) -> bool {
        self.lock().paused_since.is_some()
    }

    /// 每调用累计暂停上限。
    pub fn max_pause(&self) -> Duration {
        self.max_pause
    }

    /// 结束自 `since` 起的那次暂停并计入累计（按上限钳制）。起点对不上
    /// （`begin_call` 已作废 / 已是别的暂停）= no-op，不误伤新暂停。
    fn resume(&self, since: Instant) {
        let mut st = self.lock();
        if st.paused_since != Some(since) {
            return;
        }
        st.paused_since = None;
        st.accumulated = st
            .accumulated
            .saturating_add(since.elapsed())
            .min(self.max_pause);
    }
}

/// 暂停守卫：存活期间时钟停走，Drop 恢复（取消安全——future 被 drop 时
/// 守卫随之析构，时钟不会卡在暂停态）。无效守卫（见
/// [`WaitClock::pause`]，`since` 为 None）Drop 无副作用。
#[derive(Debug)]
pub struct PauseGuard<'a> {
    clock: &'a WaitClock,
    since: Option<Instant>,
}

impl PauseGuard<'_> {
    /// 是否为有效暂停（无效守卫见 [`WaitClock::pause`]）。
    pub fn is_active(&self) -> bool {
        self.since.is_some()
    }
}

impl Drop for PauseGuard<'_> {
    fn drop(&mut self) {
        if let Some(since) = self.since {
            self.clock.resume(since);
        }
    }
}

#[cfg(test)]
mod tests;
