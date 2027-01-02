//! 目标证据捕获注册表（提案式评估闸 P2，2027-01-01 改造计划 §2.3）。
//!
//! 评估闸从「每轮审查者」变「申报核证者」后，证据面不再靠引擎订阅
//! ToolStarted/ToolFinished 事件 + 1KB 预览，而是由 hook 在 dispatch 出侧
//! 把**全量**工具调用证据（中截压缩后）捕获进本注册表；评估引擎按会话键
//! 读窥（snapshot 不清）拼窗，结论路径（accept/reject/停车/注入落定）整段
//! 清除。捕获恒开：键过滤（[`nemesis_goals::should_record_tool_event`]，
//! subagent:/cluster_rpc: 两族不捕获——BUG-20261217-002 同族）+ 记录中截
//! （result >8KB 头 3KB+标记+尾 4KB；args 4KB 帽）+ 会话缓冲字节预算
//! （256KB，超限逐出最旧）+ 会话数上限（LRU 逐出，无界增长家族防线）。
//!
//! 装配形态：gateway 在 [`crate::agent_factory`] 的 SharedResources 建一个
//! Arc 单例，主 loop + 项目 loop 的 ToolEventHook 与评估引擎共用同一实例
//! （会话键天然隔离）；集群 loop 传 None（worker 永无 goal 绑定，捕获只进
//! 不出）；headless/非 goals feature 构建 None = 零捕获。

use std::collections::{HashMap, VecDeque};

/// result 捕获中截预算：≤8KB 原样；超限头 [`RESULT_CAPTURE_HEAD_BYTES`] +
/// [`nemesis_goals::TOOL_RESULT_MIDDLE_TRUNCATED_MARKER`] + 尾
/// [`RESULT_CAPTURE_TAIL_BYTES`]（尾大份额——结果开头是命令/路径、结尾是
/// summary/统计行）。
pub const RESULT_CAPTURE_HEAD_BYTES: usize = 3 * 1024;
pub const RESULT_CAPTURE_TAIL_BYTES: usize = 4 * 1024;
/// args 捕获中截帽（4KB——args 也可能是长载荷，如 write_file 全文）。
pub const ARGS_CAPTURE_HEAD_BYTES: usize = 2 * 1024;
pub const ARGS_CAPTURE_TAIL_BYTES: usize = 2 * 1024;
/// 会话缓冲字节预算（§2.3）：记录按时间顺序入队，超限逐出最旧。
pub const SESSION_BUDGET_BYTES: usize = 256 * 1024;
/// 会话数上限（LRU 逐出）：256KB/会话 × 无上限会话数仍是无界增长
/// （BUG-20261116-001 同族防线）——goal-less 会话的缓冲永无结论清除点，
/// 以会话数上界封顶总量（128 × 256KB ≤ 32MB 最坏情形，实际远小于此）。
pub const MAX_SESSIONS: usize = 128;

/// result/args 中截压缩（byte 预算 + char 边界安全）：≤ 预算和原样返回
/// （不打标记）；超限头尾原样 + 中段以
/// [`nemesis_goals::TOOL_RESULT_MIDDLE_TRUNCATED_MARKER`] 替换。
pub fn truncate_middle(s: &str, head_bytes: usize, tail_bytes: usize) -> String {
    let marker = nemesis_goals::TOOL_RESULT_MIDDLE_TRUNCATED_MARKER;
    if s.len() <= head_bytes + tail_bytes + marker.len() {
        return s.to_string();
    }
    let head_end = floor_char_boundary(s, head_bytes);
    let tail_start = ceil_char_boundary(s, s.len().saturating_sub(tail_bytes));
    format!("{}{}{}", &s[..head_end], marker, &s[tail_start..])
}

/// 向下取最近 char 边界（截头安全——多字节 UTF-8 中部不可切）。
fn floor_char_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// 向上取最近 char 边界（截尾安全）。
fn ceil_char_boundary(s: &str, mut i: usize) -> usize {
    if i >= s.len() {
        return s.len();
    }
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[derive(Default)]
struct SessionBuffer {
    /// 按时间顺序（旧→新；push_back 追加新记录）。
    records: VecDeque<nemesis_goals::ToolResultRecord>,
    total_bytes: usize,
    last_touch_ms: i64,
}

fn record_bytes(rec: &nemesis_goals::ToolResultRecord) -> usize {
    rec.call_id.len() + rec.tool.len() + rec.args.len() + rec.result.len() + 16
}

fn system_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 目标证据捕获注册表（线程安全；gateway 单例 Arc 共享）。
pub struct GoalMaterialRegistry {
    sessions: std::sync::Mutex<HashMap<String, SessionBuffer>>,
    /// 时钟注入点（LRU 逐出序；生产 system_now_ms，测试注入确定性时钟）。
    now_ms: fn() -> i64,
}

impl Default for GoalMaterialRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl GoalMaterialRegistry {
    pub fn new() -> Self {
        Self {
            sessions: std::sync::Mutex::new(HashMap::new()),
            now_ms: system_now_ms,
        }
    }

    /// hook 捕获入口（dispatch 出侧调用）：键过滤 → args/result 中截 →
    /// 入队 → 会话预算逐出最旧 → 会话数 LRU 逐出。锁内全同步，无阻塞面。
    pub fn record(
        &self,
        session_key: &str,
        call_id: &str,
        tool: &str,
        args: &str,
        ok: bool,
        result: &str,
    ) {
        // 键过滤（单一真相源在 nemesis-goals gate——subagent:/cluster_rpc:
        // 两族不捕获，BUG-20261217-002 同族）。
        if !nemesis_goals::should_record_tool_event(session_key) {
            return;
        }
        let record = nemesis_goals::ToolResultRecord {
            call_id: call_id.to_string(),
            tool: tool.to_string(),
            args: truncate_middle(args, ARGS_CAPTURE_HEAD_BYTES, ARGS_CAPTURE_TAIL_BYTES),
            ok,
            result: truncate_middle(result, RESULT_CAPTURE_HEAD_BYTES, RESULT_CAPTURE_TAIL_BYTES),
        };
        let rb = record_bytes(&record);
        let now = (self.now_ms)();
        let mut sessions = self.lock_sessions();
        let buf = sessions.entry(session_key.to_string()).or_default();
        buf.total_bytes += rb;
        buf.records.push_back(record);
        buf.last_touch_ms = now;
        // 会话预算：逐出最旧记录（记录级预算收口在评估拼窗再收 32KB）
        while buf.total_bytes > SESSION_BUDGET_BYTES {
            let Some(front) = buf.records.pop_front() else {
                break;
            };
            buf.total_bytes = buf.total_bytes.saturating_sub(record_bytes(&front));
        }
        // 会话数上限：超限 LRU 逐出最久未触碰的**其他**会话缓冲
        // （静默进行，无日志面——捕获路径零噪声；逐出仅在极端并发形态
        // 发生，证据窗口以最新为准是设计语义）
        while sessions.len() > MAX_SESSIONS {
            let Some(victim) = sessions
                .iter()
                .filter(|(k, _)| k.as_str() != session_key)
                .min_by_key(|(_, b)| b.last_touch_ms)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            sessions.remove(&victim);
        }
    }

    /// 读窥（§2.3 ⚠ 二轮修订）：时序 clone 不清——无结论路径（LLM 传输
    /// 失败 / parse 重试 / 停机窗口 / estop 丢弃）不消费本轮证据。
    pub fn snapshot(&self, session_key: &str) -> Vec<nemesis_goals::ToolResultRecord> {
        let sessions = self.lock_sessions();
        sessions
            .get(session_key)
            .map(|b| b.records.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// 结论时清（§2.3）：accept/reject/停车/注入落定等结论路径整段清除；
    /// snapshot 与 clear 之间的并发追加记录同被清除——按计划接受（下一轮
    /// 尾部记录仍存活，窗口从新到旧装入）。
    pub fn clear(&self, session_key: &str) {
        let mut sessions = self.lock_sessions();
        sessions.remove(session_key);
    }

    /// 仅供测试/观测：当前有缓冲的会话数。
    pub fn session_count(&self) -> usize {
        self.lock_sessions().len()
    }

    /// 锁获取（毒锁 fail-open：unwrap_or_else into_inner——捕获面绝不让
    /// 一次 poison 卡死整个证据链）。
    fn lock_sessions(&self) -> std::sync::MutexGuard<'_, HashMap<String, SessionBuffer>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests;
