// ---------------------------------------------------------------------------
// （B77，r14 巡检缺口批次）模型侧「剩余上下文」只读工具。
//
// 现状改前：上下文余量只有 Dashboard 的 WSAPI `chat.context_status` 能查
// （`loop/compact.rs::session_context_status`），模型自己看不到——长会话里
// 模型无法判断「还能塞多少工作」。
//
// 形态：`session_context_status` 工具经共享槽注入读数闭包（与 spawn/
// steer 槽同款：factory 建 `Arc<OnceLock>`，loop Arc 定型后以
// `Weak<AgentLoop>` 注入闭包调 `AgentLoop::session_context_status`）。
// 取数单一真相源 = loop 方法本身，WSAPI 与工具两入口同源不漂移。
// `None` 槽 = 工具不注册（register_shared_tools 条件注册家族纪律——
// register_extended_tools / exec_worker 基线形态模型看不到；cluster worker
// 显式置 None）。槽接线但闭包未填（重建窗口）= execute 诚实报错。
//
// 安全分档：Internal（LOW）——纯进程内状态读，无外部副作用面（nemesis-
// security types.rs 静态表 Internal 臂；Plan 模式读面放行同款）。
// tier：Normal+ 白名单（mini 不给——纯观测面，小模型轮次价值低；
// big 全量天然含）。
// ---------------------------------------------------------------------------

use super::*;

/// 上下文状态读数闭包：`(session_key) -> serde_json::Value`。
/// 生产接线 = agent_factory 组装后向 [`ContextStatusTool`] 的共享槽注入
/// （持 `Weak<AgentLoop>` 调 [`AgentLoop::session_context_status`]——
/// 取数单一真相源在 loop 侧，WSAPI `chat.context_status` 与本工具同源）。
pub type ContextStatusFn = Arc<dyn Fn(&str) -> serde_json::Value + Send + Sync>;

/// 模型侧会话上下文状态只读工具。
pub struct ContextStatusTool {
    slot: Arc<std::sync::OnceLock<ContextStatusFn>>,
}

impl ContextStatusTool {
    pub fn new(slot: Arc<std::sync::OnceLock<ContextStatusFn>>) -> Self {
        Self { slot }
    }
}

#[async_trait::async_trait]
impl Tool for ContextStatusTool {
    async fn execute(&self, _args: &str, context: &RequestContext) -> Result<String, String> {
        let read = self.slot.get().ok_or_else(|| {
            "not available: context status reader is not wired in this loop".to_string()
        })?;
        let value = read(&context.session_key);
        serde_json::to_string_pretty(&value)
            .map_err(|e| format!("context status serialize failed: {e}"))
    }

    fn description(&self) -> String {
        "Read the current session's context-window status: token usage so far, \
         the configured context window, remaining headroom, and compression \
         (summary) state. Zero side effects — pure in-memory introspection. \
         Use it to decide how much work still fits in this conversation: before \
         large batch operations (bulk edits, big file reads, long outputs), or \
         when responses start getting truncated and you suspect context \
         pressure. Returns a JSON object; an error field inside the JSON means \
         the status reader is momentarily unavailable (e.g. the agent loop is \
         being rebuilt) — retry shortly."
            .to_string()
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    fn is_read_only(&self) -> bool {
        true
    }
}
