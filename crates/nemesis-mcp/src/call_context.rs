//! MCP 调用会话上下文（task-local）。
//!
//! MCP server→client 的实时请求（`elicitation/create`）要落 Dashboard
//! 问题卡时，必须知道「是哪个会话的工具调用触发的」——卡按 session_key
//! 投递/路由。工具 trait 的 `execute(args)` 签名不带会话身份，入站请求
//! 又在 transport 读循环深处被同步 await（client 层无从沿调用链传参），
//! 所以用 tokio task-local 隐式传递：agent 侧桥（`mcp_bridge`）在每次
//! `execute` 外包一层 [`with_call_context`]，client 的入站分发器在处理
//! server→client 请求的**同一 task 内**用 [`current_call_context`] 取回。
//!
//! 没有包裹（CLI 直连 / 一次性探测 / 测试）= 全 None，调用方诚实降级
//! （卡不带会话路由）。注意 task-local 不跨 `spawn`：包裹必须落在被
//! 等待的那个 future 的内侧——agent 桥在 `execute` 内部包裹，天然满足。

/// 一次工具调用的会话身份。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CallContext {
    /// 触发本次调用的会话键（问题卡按它路由/投递）。
    pub session_key: Option<String>,
    /// 触发本次调用的对话 id。
    pub chat_id: Option<String>,
}

tokio::task_local! {
    static CALL_CONTEXT: CallContext;
}

/// 在 `ctx` 作用域内轮询 `fut`：`fut` 内部（含其在同一 task 上同步
/// await 的子 future）调用 [`current_call_context`] 取到的是 `ctx`。
pub fn with_call_context<F: std::future::Future>(
    ctx: CallContext,
    fut: F,
) -> impl std::future::Future<Output = F::Output> {
    CALL_CONTEXT.scope(ctx, fut)
}

/// 当前调用的会话上下文；不在 [`with_call_context`] 作用域内 = 全 None。
pub fn current_call_context() -> CallContext {
    CALL_CONTEXT.try_with(|c| c.clone()).unwrap_or_default()
}

#[cfg(test)]
mod tests;
