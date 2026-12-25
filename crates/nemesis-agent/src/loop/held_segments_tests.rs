//! 续跑搁置正文的持有 + 终局合成测试（2026-12-24 系统续跑吞结论修复）。
//!
//! 缺陷：系统续跑（turn-end 钩点 Continue / 插话收口 / escape 续轮 /
//! 截断续写）之后，先前已验收的正文滞留模型历史，终局 `Done` 单值槽只装
//! 最后一次响应——长任务终答只剩尾段。修复面 = [`TurnState::hold_segment`]
//! / [`TurnState::compose_final`] / [`TurnState::compose_notice`] /
//! [`TurnState::flush_terminal_event`]（合成规则纯函数单一真相源
//! [`crate::held_text`]）。
//!
//! 分层：
//! - A `TurnState` 方法面（纯内存状态）；
//! - B [`TurnState::flush_terminal_event`]（打断出口的澄清行选择）；
//! - C 源码 drift 锁——`recovery.rs` / `run_loop.rs` / `tool_batch.rs`
//!   全部 `AgentEvent::Done(` 构造站点必须经由合成出口（新增裸站点 =
//!   续跑吞结论在该出口复现，测试即红）；
//! - D 器官 6（截断续写）直调；
//! - E 器官 7（终答判定）直调——续跑出口入列 / 换起点闭合前缀；
//! - F 骨架全链路（`run` / `run_with_trace` / `process_inbound_message`）。

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;
use crate::held_text::{
    CANCEL_HELD_CLARIFIER, ESTOP_HELD_CLARIFIER, HELD_SEGMENT_SEP, NOTICE_HELD_CLARIFIER,
    first_segment,
};
use crate::hooks::{
    HookLlmCall, HookTurnEnd, LifecycleHook, LlmHook, LlmRequestDecision, LlmResponseDecision,
    TurnEndDecision,
};
use crate::r#loop::policy::{FinalJudgeInput, FinalJudgePolicy, FinalJudgeVerdict};
use crate::r#loop::recovery::{CANCEL_DONE_MSG, ESTOP_DONE_PREFIX, HOOK_BLOCK_DONE_PREFIX};
use crate::types::{AgentConfig, AgentEvent, ChatOptions, ToolCallInfo, ToolDefinition};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn test_config(max_turns: u32) -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns,
        tools: vec![],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

/// 占位 provider——器官直调测试不发起真实 LLM 调用。
struct NoopProvider;

#[async_trait::async_trait]
impl LlmProvider for NoopProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<ChatOptions>,
        _tools: Vec<ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(resp_text("NOOP_PROVIDER_RESPONSE"))
    }
}

/// 脚本化 provider：逐调用出队脚本响应，并计数实际调用次数。
struct ScriptProvider {
    responses: std::sync::Mutex<Vec<LlmResponse>>,
    calls: std::sync::Arc<AtomicUsize>,
}

impl ScriptProvider {
    fn new(responses: Vec<LlmResponse>) -> Self {
        Self {
            responses: std::sync::Mutex::new(responses),
            calls: std::sync::Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[async_trait::async_trait]
impl LlmProvider for ScriptProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<ChatOptions>,
        _tools: Vec<ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut responses = self.responses.lock().unwrap();
        if responses.is_empty() {
            return Ok(resp_text("SCRIPT_EXHAUSTED"));
        }
        Ok(responses.remove(0))
    }
}

fn resp_text(content: &str) -> LlmResponse {
    LlmResponse {
        finish_reason: None,
        escalated_to: None,
        content: content.to_string(),
        tool_calls: Vec::new(),
        finished: true,
        reasoning_content: None,
        usage: None,
        raw_request_body: None,
        raw_response_body: None,
    }
}

/// 截断轮（无 usage → 器官 6 走 `finish_reason == "length"` 回落判定）。
fn truncated(content: &str) -> LlmResponse {
    let mut r = resp_text(content);
    r.finish_reason = Some("length".to_string());
    r
}

fn tool_call(id: &str, tool: &str) -> ToolCallInfo {
    ToolCallInfo {
        id: id.to_string(),
        name: tool.to_string(),
        arguments: "{}".to_string(),
    }
}

fn resp_tool(id: &str, tool: &str) -> LlmResponse {
    let mut r = resp_text("");
    r.tool_calls = vec![tool_call(id, tool)];
    r.finished = false;
    r
}

fn resp_tools(calls: &[(&str, &str)]) -> LlmResponse {
    let mut r = resp_text("");
    r.tool_calls = calls.iter().map(|(id, tool)| tool_call(id, tool)).collect();
    r.finished = false;
    r
}

struct NoopTool;

#[async_trait::async_trait]
impl Tool for NoopTool {
    async fn execute(&self, _args: &str, _ctx: &RequestContext) -> Result<String, String> {
        Ok("NOOP_TOOL_OK".to_string())
    }
}

/// 执行时触发构造期注入的副作用（取消 / 急停）——让打断恰落在工具批次内。
struct TripTool {
    on_exec: Option<Box<dyn Fn() + Send + Sync>>,
}

#[async_trait::async_trait]
impl Tool for TripTool {
    async fn execute(&self, _args: &str, _ctx: &RequestContext) -> Result<String, String> {
        if let Some(fire) = &self.on_exec {
            fire();
        }
        Ok("TRIP_TRIGGERED".to_string())
    }
}

/// 返回集群异步续行标记（器官 8a 中间消息出口）。
struct AsyncTool {
    task_id: String,
}

#[async_trait::async_trait]
impl Tool for AsyncTool {
    async fn execute(&self, _args: &str, _ctx: &RequestContext) -> Result<String, String> {
        Ok(format!("__ASYNC__:{}:node-b:Node-B", self.task_id))
    }
}

fn enqueue_steer(inbox: &crate::inbox::SharedInbox, session_key: &str, content: &str) {
    inbox.enqueue(
        session_key,
        crate::inbox::QueuedMessage {
            msg: nemesis_types::channel::InboundMessage::user_ingress(
                "web".to_string(),
                "tester".to_string(),
                "chat1".to_string(),
                content.to_string(),
            )
            .with_session_key(session_key.to_string())
            .with_metadata_map(Default::default()),
            timestamp: String::new(),
            priority: crate::inbox::MessagePriority::Normal,
        },
    );
}

/// 工具执行时把一条 `!` 插话排进 inbox（复刻 steer_phase_tests 夹具）。
struct SteerEnqueueTool {
    inbox: crate::inbox::SharedInbox,
    session_key: String,
    steer_content: String,
}

#[async_trait::async_trait]
impl Tool for SteerEnqueueTool {
    async fn execute(&self, _args: &str, _ctx: &RequestContext) -> Result<String, String> {
        enqueue_steer(&self.inbox, &self.session_key, &self.steer_content);
        Ok("STEER_ENQUEUED".to_string())
    }
}

/// Stop 钩点：首次拦停（`Continue{feedback}`，可借 `on_fire` 在续跑关口
/// 注入取消 / 急停），之后放行。
struct ContinueOnceHook {
    fired: AtomicBool,
    feedback: String,
    on_fire: Option<Box<dyn Fn() + Send + Sync>>,
}

#[async_trait::async_trait]
impl LifecycleHook for ContinueOnceHook {
    async fn on_turn_end(&self, _end: &HookTurnEnd) -> TurnEndDecision {
        if self.fired.swap(true, Ordering::SeqCst) {
            return TurnEndDecision::Stop;
        }
        if let Some(fire) = &self.on_fire {
            fire();
        }
        TurnEndDecision::Continue {
            feedback: self.feedback.clone(),
        }
    }
}

/// Stop 钩点：连续拦停 `remaining` 次后放行（额度用尽可观测）。
struct ContinueTimesHook {
    remaining: AtomicUsize,
    feedback: String,
}

#[async_trait::async_trait]
impl LifecycleHook for ContinueTimesHook {
    async fn on_turn_end(&self, _end: &HookTurnEnd) -> TurnEndDecision {
        let kept = self
            .remaining
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        if kept.is_ok() {
            return TurnEndDecision::Continue {
                feedback: self.feedback.clone(),
            };
        }
        TurnEndDecision::Stop
    }
}

/// Stop 钩点注入提示词（Inject）——turn 照常收尾，不持有。
struct InjectHook {
    prompt: String,
}

#[async_trait::async_trait]
impl LifecycleHook for InjectHook {
    async fn on_turn_end(&self, _end: &HookTurnEnd) -> TurnEndDecision {
        TurnEndDecision::Inject {
            prompt: self.prompt.clone(),
        }
    }
}

/// pre-hook：模型说过 `seen` 之后（该 assistant 消息已在请求历史里）否决
/// 下一轮调用——pre-hook Block 出口（器官 3）。
struct PreBlockAfterSeenHook {
    seen: String,
    reason: String,
}

#[async_trait::async_trait]
impl LlmHook for PreBlockAfterSeenHook {
    async fn pre_llm_call(
        &self,
        _call: &HookLlmCall,
        messages: &[LlmMessage],
    ) -> LlmRequestDecision {
        if messages
            .iter()
            .any(|m| m.role == "assistant" && m.content == self.seen)
        {
            return LlmRequestDecision::Block {
                reason: self.reason.clone(),
            };
        }
        LlmRequestDecision::Proceed
    }
}

/// post-hook：响应正文命中 `content` 即否决——post-hook Block 出口（器官 4）。
struct PostBlockOnContentHook {
    content: String,
    reason: String,
}

#[async_trait::async_trait]
impl LlmHook for PostBlockOnContentHook {
    async fn post_llm_call(
        &self,
        _call: &HookLlmCall,
        response: &LlmResponse,
    ) -> LlmResponseDecision {
        if response.content == self.content {
            return LlmResponseDecision::Block {
                reason: self.reason.clone(),
            };
        }
        LlmResponseDecision::Allow
    }
}

/// post-hook 第 n 次调用时把一条 `!` 插话排进 inbox（恒 Allow）——让插话
/// 恰在指定轮的终答判定之前到达队列（escape / claim 置位时序）。
struct EnqueueOnNthPostHook {
    n: usize,
    calls: AtomicUsize,
    inbox: crate::inbox::SharedInbox,
    session_key: String,
    content: String,
}

#[async_trait::async_trait]
impl LlmHook for EnqueueOnNthPostHook {
    async fn post_llm_call(
        &self,
        _call: &HookLlmCall,
        _response: &LlmResponse,
    ) -> LlmResponseDecision {
        if self.calls.fetch_add(1, Ordering::SeqCst) + 1 == self.n {
            enqueue_steer(&self.inbox, &self.session_key, &self.content);
        }
        LlmResponseDecision::Allow
    }
}

/// 策略槽：恒 GiveUp（通知型终局的最短路径）。
struct GiveUpPolicy {
    notice: String,
}

#[async_trait::async_trait]
impl FinalJudgePolicy for GiveUpPolicy {
    async fn judge(&self, _input: &FinalJudgeInput) -> FinalJudgeVerdict {
        FinalJudgeVerdict::GiveUp(self.notice.clone())
    }
}

static KEY_SEQ: AtomicUsize = AtomicUsize::new(0);

fn uniq_key(tag: &str) -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "agent:test:session:held_segments_{tag}_{}_{}",
        KEY_SEQ.fetch_add(1, Ordering::Relaxed),
        nanos
    )
}

fn test_context(session_key: &str) -> RequestContext {
    RequestContext::new("web", "chat1", "user", session_key)
}

fn make_inbound(content: &str, session_key: &str) -> nemesis_types::channel::InboundMessage {
    nemesis_types::channel::InboundMessage::user_ingress(
        "web".to_string(),
        "user1".to_string(),
        "chat1".to_string(),
        content.to_string(),
    )
    .with_session_key(session_key.to_string())
}

fn standalone_loop(provider: Box<dyn LlmProvider>, max_turns: u32) -> AgentLoop {
    AgentLoop::new(provider, test_config(max_turns))
}

/// bus 形态 + Steer 并发模式（插话收口 / escape / claim 置位的前提）。
/// 出站通道由排空任务持有，防帧数超容量时 send 阻塞。
fn steer_bus_loop(provider: Box<dyn LlmProvider>, max_turns: u32) -> AgentLoop {
    let (outbound_tx, mut outbound_rx) = tokio::sync::mpsc::channel(32);
    tokio::spawn(async move { while outbound_rx.recv().await.is_some() {} });
    AgentLoop::new_bus(
        provider,
        test_config(max_turns),
        outbound_tx,
        ConcurrentMode::Steer,
        8,
        0,
    )
}

fn fresh_state() -> TurnState {
    TurnState {
        turns_used: 0,
        validation_failures: 0,
        length_continuations: 0,
        empty_length_continuations: 0,
        grace_round: false,
        turn_guard: crate::turn_guard::TurnGuard::new(),
        degenerate_nudge_pending: None,
        repetition_nudge_pending: None,
        doom_escalation: crate::turn_guard::DoomEscalationState::default(),
        steer_escape_used: false,
        steer_phase_active: false,
        steer_exempt_rounds: 0,
        mid_reply_sent: false,
        mid_reply_contents: Vec::new(),
        held_segments: Vec::new(),
        seamless_prefix: String::new(),
        terminal_reason: None,
        turn_end_continues: 0,
        pending_prompt_inject: None,
        canvas_retries: 0,
        log_boundaries: false,
        chat_opts: crate::types::ChatOptions {
            max_tokens: Some(8192),
            ..Default::default()
        },
    }
}

fn last_user_message(instance: &AgentInstance) -> String {
    instance
        .get_history()
        .iter()
        .rev()
        .find(|t| t.role == "user")
        .map(|t| t.content.clone())
        .unwrap_or_default()
}

fn last_assistant_message(instance: &AgentInstance) -> String {
    instance
        .get_history()
        .iter()
        .rev()
        .find(|t| t.role == "assistant")
        .map(|t| t.content.clone())
        .unwrap_or_default()
}

/// 事件流末尾起第一个终局（Done 原文；Error 记 `⟨Error⟩` 前缀以便区分）。
fn final_text(events: &[AgentEvent]) -> String {
    for ev in events.iter().rev() {
        return match ev {
            AgentEvent::Done(msg) => msg.clone(),
            AgentEvent::Error(msg) => format!("⟨Error⟩{msg}"),
            _ => continue,
        };
    }
    panic!("no terminal event in {events:?}");
}

fn done_text(ev: AgentEvent) -> String {
    match ev {
        AgentEvent::Done(msg) => msg,
        other => panic!("expected Done, got {other:?}"),
    }
}

fn error_text(ev: AgentEvent) -> String {
    match ev {
        AgentEvent::Error(msg) => msg,
        other => panic!("expected Error, got {other:?}"),
    }
}

fn flow_desc(flow: Option<TurnFlow>) -> String {
    match flow {
        None => "None".to_string(),
        Some(TurnFlow::Continue) => "Continue".to_string(),
        Some(TurnFlow::Stop(ev)) => format!("Stop({ev:?})"),
    }
}

fn expect_done(flow: Option<TurnFlow>) -> String {
    match flow {
        Some(TurnFlow::Stop(ev)) => done_text(ev),
        other => panic!("expected Stop(Done), got {}", flow_desc(other)),
    }
}

fn expect_error(flow: Option<TurnFlow>) -> String {
    match flow {
        Some(TurnFlow::Stop(ev)) => error_text(ev),
        other => panic!("expected Stop(Error), got {}", flow_desc(other)),
    }
}

fn expect_continue(flow: Option<TurnFlow>) {
    assert!(
        matches!(flow, Some(TurnFlow::Continue)),
        "expected Continue, got {}",
        flow_desc(flow)
    );
}

// ---------------------------------------------------------------------------
// A. TurnState 方法面
// ---------------------------------------------------------------------------

#[test]
fn state_hold_keeps_order_and_skips_blank() {
    let mut st = fresh_state();
    st.hold_segment("r1");
    st.hold_segment("   \n");
    st.hold_segment("r2");
    assert_eq!(st.held_segments, vec!["r1".to_string(), "r2".to_string()]);
    assert_eq!(
        st.compose_final("r3"),
        format!("r1{HELD_SEGMENT_SEP}r2{HELD_SEGMENT_SEP}r3")
    );
}

#[test]
fn state_truncated_prefix_joins_seamlessly_on_hold() {
    // 截断轮的前半截是「同一段的后半截在下一轮」——下一轮被续跑搁置时
    // 整段入列，不得插入分隔符。
    let mut st = fresh_state();
    st.push_truncated("前半");
    st.hold_segment("后半");
    assert_eq!(st.held_segments, vec!["前半后半".to_string()]);
    assert!(st.seamless_prefix.is_empty());
    assert_eq!(
        st.compose_final("下一段"),
        format!("前半后半{HELD_SEGMENT_SEP}下一段")
    );
}

#[test]
fn state_seal_closes_prefix_as_independent_segment() {
    let mut st = fresh_state();
    st.push_truncated("前半");
    st.seal_seamless_prefix();
    assert_eq!(st.held_segments, vec!["前半".to_string()]);
    assert!(st.seamless_prefix.is_empty());
    // 空前缀闭合 = no-op，不产生空段。
    st.seal_seamless_prefix();
    assert_eq!(st.held_segments.len(), 1);
}

#[test]
fn state_discard_clears_prefix_out_of_delivery() {
    let mut st = fresh_state();
    st.push_truncated("中间行文");
    assert_eq!(st.discard_seamless(), "中间行文");
    assert!(st.seamless_prefix.is_empty());
    assert!(st.held_segments.is_empty());
    assert_eq!(st.compose_final("终答"), "终答");
    assert_eq!(st.held_body(), "");
}

#[test]
fn state_compose_final_identity_without_held() {
    // 无持有 = 原文逐字节返回（不 trim、不规整）——零行为变化锚点。
    let mut st = fresh_state();
    st.hold_segment("  \n");
    assert_eq!(st.compose_final("  直答正文 \n"), "  直答正文 \n");
    assert_eq!(st.compose_final(""), "");
}

#[test]
fn state_compose_final_prepends_held_with_separator() {
    let mut st = fresh_state();
    st.hold_segment("A");
    st.push_truncated("前半");
    // 末段 = 未闭合前缀 + 本轮正文无缝拼接。
    assert_eq!(
        st.compose_final("后半"),
        format!("A{HELD_SEGMENT_SEP}前半后半")
    );
}

#[test]
fn state_held_body_carries_unsealed_prefix() {
    let mut st = fresh_state();
    st.push_truncated("前半");
    assert_eq!(st.held_body(), "前半");
    // hold 时前缀并入新段段首（同一段的接续），不另起一段。
    st.hold_segment("A");
    assert_eq!(st.held_body(), "前半A");
}

#[test]
fn state_compose_notice_notice_first_and_identity() {
    let mut st = fresh_state();
    assert_eq!(st.compose_notice("通知", NOTICE_HELD_CLARIFIER), "通知");
    st.hold_segment("r1");
    st.push_truncated("前半");
    assert_eq!(
        st.compose_notice("通知", NOTICE_HELD_CLARIFIER),
        format!("通知\n{NOTICE_HELD_CLARIFIER}{HELD_SEGMENT_SEP}r1{HELD_SEGMENT_SEP}前半")
    );
}

// ---------------------------------------------------------------------------
// B. flush_terminal_event（打断出口澄清行）
// ---------------------------------------------------------------------------

const ESTOP_TOOL_NOTICE: &str =
    "⛔ 已急停 (E-STOP) — 工具调用已拒绝。发送 `nemesisbot estop --release` 恢复。";
const PLAN_NOTICE: &str = "❌ 计划已被用户驳回 — 本轮到此结束（仍处于 plan 模式）。";

fn flushed_done(st: &TurnState, msg: &str) -> String {
    done_text(st.flush_terminal_event(AgentEvent::Done(msg.to_string())))
}

#[test]
fn flush_cancel_notice_uses_cancel_clarifier() {
    let mut st = fresh_state();
    st.hold_segment("正文");
    assert_eq!(
        flushed_done(&st, CANCEL_DONE_MSG),
        format!("{CANCEL_DONE_MSG}\n{CANCEL_HELD_CLARIFIER}{HELD_SEGMENT_SEP}正文")
    );
}

#[test]
fn flush_estop_notice_uses_estop_clarifier() {
    let mut st = fresh_state();
    st.hold_segment("正文");
    assert_eq!(
        flushed_done(&st, ESTOP_TOOL_NOTICE),
        format!("{ESTOP_TOOL_NOTICE}\n{ESTOP_HELD_CLARIFIER}{HELD_SEGMENT_SEP}正文")
    );
}

#[test]
fn flush_generic_notice_uses_generic_clarifier() {
    let mut st = fresh_state();
    st.hold_segment("正文");
    assert_eq!(
        flushed_done(&st, PLAN_NOTICE),
        format!("{PLAN_NOTICE}\n{NOTICE_HELD_CLARIFIER}{HELD_SEGMENT_SEP}正文")
    );
}

#[test]
fn flush_error_event_passes_through_untouched() {
    // Error 契约面（预算/校验熔断/LLM 错误）不合成——原文逐字节。
    let mut st = fresh_state();
    st.hold_segment("正文");
    assert_eq!(
        error_text(st.flush_terminal_event(AgentEvent::Error("E-BUDGET:cls".to_string()))),
        "E-BUDGET:cls"
    );
}

#[test]
fn flush_without_held_is_byte_identical() {
    let st = fresh_state();
    for msg in [CANCEL_DONE_MSG, ESTOP_TOOL_NOTICE, PLAN_NOTICE] {
        assert_eq!(flushed_done(&st, msg), msg);
    }
}

// ---------------------------------------------------------------------------
// C. 源码 drift 锁
// ---------------------------------------------------------------------------

const RECOVERY_SRC: &str = include_str!("recovery.rs");
const RUN_LOOP_SRC: &str = include_str!("run_loop.rs");
const TOOL_BATCH_SRC: &str = include_str!("tool_batch.rs");

/// 源码里的代码行（滤掉整行注释），保留原始行号（1-based）。
fn code_lines(src: &str) -> Vec<(usize, &str)> {
    src.lines()
        .enumerate()
        .map(|(i, line)| (i + 1, line))
        .filter(|(_, line)| !line.trim_start().starts_with("//"))
        .collect()
}

/// 以 `idx` 行为中心的代码窗口文本（向前 `back` 行、向后 `fwd` 行，带原始
/// 行号——只用于断言信息）。
fn window(lines: &[(usize, &str)], idx: usize, back: usize, fwd: usize) -> String {
    let lo = idx.saturating_sub(back);
    let hi = (idx + fwd + 1).min(lines.len());
    lines[lo..hi]
        .iter()
        .map(|(n, line)| format!("{n}: {line}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn count_lines_containing(lines: &[(usize, &str)], needle: &str) -> usize {
    lines
        .iter()
        .filter(|(_, line)| line.contains(needle))
        .count()
}

/// recovery.rs：全部 Done 构造站点必须是类型化打断通知（取消 / 急停 /
/// hook Block 三常量）——合成统一在骨架 `flush_terminal_event`（recovery
/// 是被调方，拿不到 TurnState）。
#[test]
fn drift_recovery_done_sites_are_typed_interrupt_notices() {
    let lines = code_lines(RECOVERY_SRC);
    let mut sites = 0usize;
    for i in 0..lines.len() {
        if !lines[i].1.contains("AgentEvent::Done(") {
            continue;
        }
        sites += 1;
        let win = window(&lines, i, 0, 3);
        assert!(
            [
                "CANCEL_DONE_MSG",
                "ESTOP_DONE_MSG",
                "HOOK_BLOCK_DONE_PREFIX"
            ]
            .iter()
            .any(|m| win.contains(m)),
            "recovery.rs:{} 新增裸 Done 站点——续跑吞结论会在该出口复现；\
             走类型化通知常量（骨架 flush_terminal_event 统一合成）\n{win}",
            lines[i].0
        );
    }
    assert!(
        sites >= 25,
        "recovery.rs Done 站点数回落: {sites}（基线 25）"
    );
}

/// run_loop.rs：`AgentEvent::Done(` 构造站点三类——模型回复型终局走
/// `compose_final`；打断/通知型裸文案站点必须可归入四类打断出口之一
/// （取消 / 急停 / 暂停 / pre-hook Block）；其余为 flush 的模式臂。
#[test]
fn drift_run_loop_done_sites_all_flow_through_composition() {
    let lines = code_lines(RUN_LOOP_SRC);
    let mut composed = 0usize;
    let (mut cancel, mut estop, mut pause, mut hook_block) = (0usize, 0usize, 0usize, 0usize);
    for i in 0..lines.len() {
        let (lineno, line) = lines[i];
        if !line.contains("AgentEvent::Done(") {
            continue;
        }
        // flush_terminal_event 的模式臂 / 合成臂自身。
        if line.contains("AgentEvent::Done(msg)")
            || line.contains("AgentEvent::Done(self.compose_notice(")
        {
            continue;
        }
        if line.contains("st.compose_final(") || line.contains("st.compose_notice(") {
            composed += 1;
            continue;
        }
        // `Done(formatted)` 形态：compose 调用在紧邻上方（最多 4 行，跨行调用）。
        let compose_win = window(&lines, i, 4, 1);
        if compose_win.contains("st.compose_final(") || compose_win.contains("st.compose_notice(") {
            composed += 1;
            continue;
        }
        // 裸通知站点：文案在本行或紧随其后——按文案归类到四类打断出口之一。
        let win = window(&lines, i, 0, 4);
        if win.contains("CANCEL_DONE_MSG") {
            cancel += 1;
        } else if win.contains("estop_notice") {
            estop += 1;
        } else if win.contains("轮工具调用后暂停，已完成的工作已保存") {
            pause += 1;
        } else if win.contains("HOOK_BLOCK_DONE_PREFIX") {
            hook_block += 1;
        } else {
            panic!(
                "run_loop.rs:{lineno} 的 Done 站点未经合成出口——\
                 模型回复型走 st.compose_final，通知型经骨架 flush_terminal_event\n{win}"
            );
        }
    }
    assert!(
        composed >= 3,
        "compose_final/compose_notice 站点数回落: {composed}（基线 3）"
    );
    assert!(cancel >= 1, "取消出口站点缺失");
    assert!(estop >= 1, "急停出口站点缺失");
    assert!(pause >= 3, "暂停出口站点缺失: {pause}（基线 3）");
    assert!(hook_block >= 1, "pre-hook Block 出口站点缺失");
    // 骨架三处终局消费点（器官 1 prepare_round / 器官 3 build_round_messages /
    // 器官 4 call_llm_with_recovery）必须经 flush。
    assert!(
        count_lines_containing(&lines, "st.flush_terminal_event(") >= 3,
        "骨架 flush_terminal_event 调用点数回落（基线 3）"
    );
    assert!(count_lines_containing(&lines, "st.compose_final(") >= 2);
    assert!(count_lines_containing(&lines, "st.compose_notice(") >= 3);
}

/// tool_batch.rs：`AgentEvent::Done(` 构造站点三类——inline flush（批后 /
/// 逐条打断、plan verdict）；async 中间消息（`held` 闭包合成）；升级停轮
/// （escalation_message，原文交付不合成）。裸 `Stop(ev)` 站点只允许两处
/// 契约面出口（async 中间消息 / 校验预算熔断）。
#[test]
fn drift_tool_batch_done_sites_all_flow_through_composition() {
    let lines = code_lines(TOOL_BATCH_SRC);
    let (mut flushed, mut async_msg, mut escalation) = (0usize, 0usize, 0usize);
    for i in 0..lines.len() {
        let (lineno, line) = lines[i];
        if !line.contains("AgentEvent::Done(") {
            continue;
        }
        if line.contains("st.flush_terminal_event(") {
            flushed += 1;
            continue;
        }
        let win = window(&lines, i, 2, 4);
        if win.contains("held(&intermediate)") {
            async_msg += 1;
        } else if win.contains("escalation_message") {
            escalation += 1;
        } else {
            panic!("tool_batch.rs:{lineno} 的 Done 站点未经合成出口\n{win}");
        }
    }
    // flush 站点共 7 处（其中 1 处 flush 预构 `ev` 变量，不带 Done 字面量）。
    assert!(
        count_lines_containing(&lines, "st.flush_terminal_event(") >= 7,
        "inline flush 站点数回落（基线 7）"
    );
    assert!(
        flushed >= 6,
        "inline flush+Done 站点数回落: {flushed}（基线 6）"
    );
    assert!(async_msg >= 1, "async 中间消息站点缺失");
    assert!(escalation >= 1, "升级停轮站点缺失");
    assert!(count_lines_containing(&lines, "st.compose_notice(") >= 1);
    let mut bare = 0usize;
    for i in 0..lines.len() {
        if !lines[i].1.contains("return TurnFlow::Stop(ev);") {
            continue;
        }
        bare += 1;
        let win = window(&lines, i, 12, 0);
        assert!(
            win.contains("save_async_continuation") || win.contains("check_validation_budget"),
            "tool_batch.rs:{} 新增裸 Stop(ev) 出口——Done 须先经 st.flush_terminal_event\n{win}",
            lines[i].0
        );
    }
    assert!(bare >= 2, "裸 Stop(ev) 站点数回落: {bare}（基线 2）");
}

// ---------------------------------------------------------------------------
// D. 器官 6（截断续写）直调
// ---------------------------------------------------------------------------

#[test]
fn organ6_truncated_round_accumulates_prefix_and_continues() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ6-truncated");
    let mut st = fresh_state();
    let flow =
        agent_loop.handle_length_continuation(&instance, &context, &truncated("前半"), &mut st);
    expect_continue(flow);
    assert_eq!(st.seamless_prefix, "前半");
    assert!(st.held_segments.is_empty());
    assert_eq!(st.length_continuations, 1);
    assert_eq!(last_assistant_message(&instance), "前半");
    assert_eq!(last_user_message(&instance), LENGTH_CONTINUE_PROMPT);
}

#[test]
fn organ6_budget_exhausted_notice_precedes_accumulated_segments() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ6-budget");
    // 基线：计数直接置顶（无持有）取停轮通知原文——通知部分逐字节同口径。
    let mut base = fresh_state();
    base.length_continuations = MAX_LENGTH_CONTINUATIONS;
    let notice = expect_error(agent_loop.handle_length_continuation(
        &instance,
        &context,
        &truncated("基线段"),
        &mut base,
    ));
    assert!(
        notice.starts_with("输出反复超过 max_tokens 上限（8192）被截断"),
        "{notice}"
    );
    assert!(
        !notice.contains(HELD_SEGMENT_SEP) && !notice.contains("以下为"),
        "基线通知不得带合成痕迹: {notice}"
    );

    let mut st = fresh_state();
    let mut prefix = String::new();
    for i in 1..=MAX_LENGTH_CONTINUATIONS {
        let piece = format!("段{i}");
        expect_continue(agent_loop.handle_length_continuation(
            &instance,
            &context,
            &truncated(&piece),
            &mut st,
        ));
        prefix.push_str(&piece);
    }
    let text = expect_error(agent_loop.handle_length_continuation(
        &instance,
        &context,
        &truncated("收尾截断段"),
        &mut st,
    ));
    // 通知恒最前；held 段含未闭合前缀（本轮截断正文不入——同口径边界）。
    assert_eq!(
        text,
        format!("{notice}\n{NOTICE_HELD_CLARIFIER}{HELD_SEGMENT_SEP}{prefix}")
    );
}

#[test]
fn organ6_empty_at_cap_twice_composes_notice_with_truncated_prefix() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ6-empty");
    let mut base = fresh_state();
    base.empty_length_continuations = MAX_EMPTY_LENGTH_CONTINUATIONS - 1;
    let notice = expect_error(agent_loop.handle_length_continuation(
        &instance,
        &context,
        &truncated(""),
        &mut base,
    ));
    assert!(notice.starts_with("模型连续 2 轮空输出"), "{notice}");
    assert!(!notice.contains(HELD_SEGMENT_SEP), "{notice}");

    let mut st = fresh_state();
    expect_continue(agent_loop.handle_length_continuation(
        &instance,
        &context,
        &truncated("前半"),
        &mut st,
    ));
    expect_continue(agent_loop.handle_length_continuation(
        &instance,
        &context,
        &truncated(""),
        &mut st,
    ));
    let text = expect_error(agent_loop.handle_length_continuation(
        &instance,
        &context,
        &truncated(""),
        &mut st,
    ));
    assert_eq!(
        text,
        format!("{notice}\n{NOTICE_HELD_CLARIFIER}{HELD_SEGMENT_SEP}前半")
    );
}

#[test]
fn organ6_empty_at_cap_stop_is_byte_identical_without_held() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ6-empty-plain");
    let mut st = fresh_state();
    expect_continue(agent_loop.handle_length_continuation(
        &instance,
        &context,
        &truncated(""),
        &mut st,
    ));
    let text = expect_error(agent_loop.handle_length_continuation(
        &instance,
        &context,
        &truncated(""),
        &mut st,
    ));
    assert!(text.starts_with("模型连续 2 轮空输出"), "{text}");
    assert!(
        !text.contains(HELD_SEGMENT_SEP) && !text.contains("以下为"),
        "{text}"
    );
}

#[test]
fn organ6_non_truncated_resets_counters_and_keeps_prefix() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ6-reset");
    let mut st = fresh_state();
    expect_continue(agent_loop.handle_length_continuation(
        &instance,
        &context,
        &truncated("前半"),
        &mut st,
    ));
    st.empty_length_continuations = 1;
    let flow =
        agent_loop.handle_length_continuation(&instance, &context, &resp_text("后半"), &mut st);
    assert!(flow.is_none(), "非截断轮不接管: {}", flow_desc(flow));
    assert_eq!(st.length_continuations, 0);
    assert_eq!(st.empty_length_continuations, 0);
    assert_eq!(
        st.seamless_prefix, "前半",
        "前缀去留归器官 7（无缝拼接 / 闭合 / 摘除）"
    );
}

// ---------------------------------------------------------------------------
// E. 器官 7（终答判定）直调
// ---------------------------------------------------------------------------

const BAD_CANVAS: &str = "看板：\n```canvas\n<script>\nconst a = (1 + 2;\n</script>\n```";

#[tokio::test]
async fn organ7_plain_accept_stops_with_content_byte_identical() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ7-plain");
    let mut st = fresh_state();
    let flow = agent_loop
        .judge_final_answer(&instance, &context, &resp_text("  直答正文 \n"), &mut st)
        .await;
    assert_eq!(expect_done(flow), "  直答正文 \n");
    assert!(st.held_segments.is_empty());
}

#[tokio::test]
async fn organ7_steer_close_holds_and_resumes() {
    let agent_loop = steer_bus_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("organ7-steer-close");
    let context = test_context(&key);
    let mut st = fresh_state();
    st.steer_phase_active = true;
    let flow = agent_loop
        .judge_final_answer(&instance, &context, &resp_text("回应A"), &mut st)
        .await;
    expect_continue(flow);
    assert_eq!(st.held_segments, vec!["回应A".to_string()]);
    assert!(!st.steer_phase_active);
    assert_eq!(last_user_message(&instance), STEER_RESUME_PROMPT);
}

#[tokio::test]
async fn organ7_steer_close_drains_queue_before_resume_prompt() {
    let agent_loop = steer_bus_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("organ7-steer-drain");
    let context = test_context(&key);
    enqueue_steer(&agent_loop.inbox, &key, "! 第二条插话");
    let mut st = fresh_state();
    st.steer_phase_active = true;
    let before = instance.get_history().len();
    let flow = agent_loop
        .judge_final_answer(&instance, &context, &resp_text("回应A"), &mut st)
        .await;
    expect_continue(flow);
    assert_eq!(st.held_segments, vec!["回应A".to_string()]);
    assert_eq!(
        instance.get_history().len(),
        before + 1,
        "只追加 assistant 正文；队列未空时不注入续跑提示"
    );
}

#[tokio::test]
async fn organ7_escape_holds_and_continues() {
    let agent_loop = steer_bus_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("organ7-escape");
    let context = test_context(&key);
    enqueue_steer(&agent_loop.inbox, &key, "! 插话");
    let mut st = fresh_state();
    let flow = agent_loop
        .judge_final_answer(&instance, &context, &resp_text("主线回答"), &mut st)
        .await;
    expect_continue(flow);
    assert_eq!(st.held_segments, vec!["主线回答".to_string()]);
    assert!(st.steer_escape_used);
    assert!(!st.steer_phase_active);
}

#[tokio::test]
async fn organ7_turn_end_continue_holds_segment() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(ContinueOnceHook {
        fired: AtomicBool::new(false),
        feedback: "钩子反馈".to_string(),
        on_fire: None,
    }));
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ7-continue");
    let mut st = fresh_state();
    let flow = agent_loop
        .judge_final_answer(&instance, &context, &resp_text("r1"), &mut st)
        .await;
    expect_continue(flow);
    assert_eq!(st.held_segments, vec!["r1".to_string()]);
    assert_eq!(st.turn_end_continues, 1);
    assert_eq!(last_user_message(&instance), "钩子反馈");
}

#[tokio::test]
async fn organ7_turn_end_continue_cap_exhausted_fails_open_with_composed_done() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    let hook = std::sync::Arc::new(ContinueTimesHook {
        remaining: AtomicUsize::new(5),
        feedback: "继续".to_string(),
    });
    agent_loop.add_lifecycle_hook(hook.clone());
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ7-cap");
    let mut st = fresh_state();
    let mut texts: Vec<String> = Vec::new();
    let done = loop {
        texts.push(format!("r{}", texts.len() + 1));
        let flow = agent_loop
            .judge_final_answer(
                &instance,
                &context,
                &resp_text(texts.last().unwrap()),
                &mut st,
            )
            .await;
        match flow {
            Some(TurnFlow::Continue) => continue,
            other => break expect_done(other),
        }
    };
    // fail-open 直通轮的 Done = 全部已验收正文按序合成（不止最后一次响应）。
    assert_eq!(done, texts.join(HELD_SEGMENT_SEP));
    assert!(
        hook.remaining.load(Ordering::SeqCst) > 0,
        "钩子仍有续命额度 = 终局来自预算耗尽后的 fail-open"
    );
    assert_eq!(st.turn_end_continues, (texts.len() - 1) as u32);
}

#[tokio::test]
async fn organ7_inject_hook_does_not_hold() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(InjectHook {
        prompt: "后续提示".to_string(),
    }));
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ7-inject");
    let mut st = fresh_state();
    let flow = agent_loop
        .judge_final_answer(&instance, &context, &resp_text("r1"), &mut st)
        .await;
    // Inject = turn 照常收尾（Done 照发本轮正文），提示词暂存待收尾后注入。
    assert_eq!(expect_done(flow), "r1");
    assert!(st.held_segments.is_empty());
    assert_eq!(st.pending_prompt_inject.as_deref(), Some("后续提示"));
}

#[tokio::test]
async fn organ7_heartbeat_composes_seamless_prefix() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("organ7-heartbeat");
    let context = RequestContext::new("web", "chat1", "heartbeat", &key);
    let mut st = fresh_state();
    st.push_truncated("前半");
    let flow = agent_loop
        .judge_final_answer(&instance, &context, &resp_text("后半"), &mut st)
        .await;
    assert_eq!(expect_done(flow), "前半后半");
}

#[tokio::test]
async fn organ7_giveup_notice_precedes_held() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    agent_loop.set_final_judge_policy(std::sync::Arc::new(GiveUpPolicy {
        notice: "策略槽停轮通知".to_string(),
    }));
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ7-giveup");
    let mut st = fresh_state();
    st.hold_segment("r1");
    let flow = agent_loop
        .judge_final_answer(&instance, &context, &resp_text("x"), &mut st)
        .await;
    assert_eq!(
        expect_done(flow),
        format!("策略槽停轮通知\n{NOTICE_HELD_CLARIFIER}{HELD_SEGMENT_SEP}r1")
    );
}

#[tokio::test]
async fn organ7_retry_nudge_seals_prefix() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ7-nudge");
    let mut st = fresh_state();
    // 第一轮：空响应 → 内置 RetryWithNudge；换起点闭合 → 截断前缀独立成段。
    st.push_truncated("前半");
    let flow = agent_loop
        .judge_final_answer(&instance, &context, &resp_text(""), &mut st)
        .await;
    expect_continue(flow);
    assert_eq!(st.held_segments, vec!["前半".to_string()]);
    assert!(st.seamless_prefix.is_empty());
    assert!(st.degenerate_nudge_pending.is_some());
    // 第二轮：模型重答 → Accept；合成 = 持有段 SEP 重答正文。
    let flow = agent_loop
        .judge_final_answer(&instance, &context, &resp_text("重答"), &mut st)
        .await;
    assert_eq!(expect_done(flow), format!("前半{HELD_SEGMENT_SEP}重答"));
}

#[tokio::test]
async fn organ7_mid_reply_adoption_seals_prefix() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ7-adopt");
    let mut st = fresh_state();
    st.mid_reply_sent = true;
    st.mid_reply_contents = vec!["中途回复".to_string()];
    st.push_truncated("前半");
    let flow = agent_loop
        .judge_final_answer(&instance, &context, &resp_text(""), &mut st)
        .await;
    // 空终局收作中途回复：前缀闭合独立成段（收作的是一条独立完整回复）。
    assert_eq!(expect_done(flow), format!("前半{HELD_SEGMENT_SEP}中途回复"));
}

#[tokio::test]
async fn organ7_canvas_feedback_seals_prefix() {
    let agent_loop = standalone_loop(Box::new(NoopProvider), 8);
    let instance = AgentInstance::new(test_config(8));
    let context = test_context("session-organ7-canvas");
    let mut st = fresh_state();
    st.push_truncated("前半");
    let flow = agent_loop
        .judge_final_answer(&instance, &context, &resp_text(BAD_CANVAS), &mut st)
        .await;
    // canvas 预检回灌：模型整条重发——前缀闭合独立成段。
    expect_continue(flow);
    assert_eq!(st.held_segments, vec!["前半".to_string()]);
    assert_eq!(st.canvas_retries, 1);
    assert!(
        last_user_message(&instance).contains("[canvas 预检]"),
        "{}",
        last_user_message(&instance)
    );
}

// ---------------------------------------------------------------------------
// F. 骨架全链路
// ---------------------------------------------------------------------------

#[tokio::test]
async fn e2e_plain_answer_byte_identical() {
    let provider = ScriptProvider::new(vec![resp_text("终答正文")]);
    let agent_loop = standalone_loop(Box::new(provider), 8);
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-plain");
    let events = agent_loop.run(&instance, "问题", &test_context(&key)).await;
    assert_eq!(final_text(&events), "终答正文");
}

#[tokio::test]
async fn e2e_turn_end_continue_composes_in_order() {
    let provider = ScriptProvider::new(vec![resp_text("r1"), resp_text("r2")]);
    let agent_loop = standalone_loop(Box::new(provider), 8);
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(ContinueOnceHook {
        fired: AtomicBool::new(false),
        feedback: "钩子反馈".to_string(),
        on_fire: None,
    }));
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-hook-continue");
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    assert_eq!(final_text(&events), format!("r1{HELD_SEGMENT_SEP}r2"));
    // 两条已验收正文都留在模型历史（分立 assistant 行）——合成不销毁。
    let assistants: Vec<String> = instance
        .get_history()
        .iter()
        .filter(|t| t.role == "assistant")
        .map(|t| t.content.clone())
        .collect();
    assert_eq!(assistants, vec!["r1".to_string(), "r2".to_string()]);
}

#[tokio::test]
async fn e2e_cancel_at_round_top_composes_held() {
    let provider = ScriptProvider::new(vec![resp_text("r1")]);
    let calls = provider.calls.clone();
    let agent_loop = standalone_loop(Box::new(provider), 8);
    let token = tokio_util::sync::CancellationToken::new();
    let cancel_token = token.clone();
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(ContinueOnceHook {
        fired: AtomicBool::new(false),
        feedback: "钩子反馈".to_string(),
        on_fire: Some(Box::new(move || cancel_token.cancel())),
    }));
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-cancel");
    let events = agent_loop
        .run_with_trace(
            &instance,
            "任务",
            &test_context(&key),
            "trace-cancel",
            false,
            &token,
            None,
            &[],
        )
        .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "续跑关口取消 = 不再发起第二次调用"
    );
    assert_eq!(
        final_text(&events),
        format!("{CANCEL_DONE_MSG}\n{CANCEL_HELD_CLARIFIER}{HELD_SEGMENT_SEP}r1")
    );
}

#[tokio::test]
async fn e2e_estop_at_round_top_composes_held() {
    let provider = ScriptProvider::new(vec![resp_text("r1")]);
    let agent_loop = standalone_loop(Box::new(provider), 8);
    let estop = std::sync::Arc::new(crate::estop::EstopState::new());
    agent_loop.set_estop(estop.clone());
    let trip_estop = estop.clone();
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(ContinueOnceHook {
        fired: AtomicBool::new(false),
        feedback: "钩子反馈".to_string(),
        on_fire: Some(Box::new(move || trip_estop.trigger())),
    }));
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-estop");
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    let done = final_text(&events);
    let first = first_segment(&done);
    assert!(first.starts_with(ESTOP_DONE_PREFIX), "{done}");
    assert!(first.contains("estop --release"), "{done}");
    // 通知段 = 通知 + "\n" + 澄清行（first_segment 一起取出）。
    assert!(first.contains(ESTOP_HELD_CLARIFIER), "{done}");
    assert_eq!(done, format!("{first}{HELD_SEGMENT_SEP}r1"));
}

#[tokio::test]
async fn e2e_max_turns_pause_composes_held() {
    // max_turns=1：R1 工具轮（turns_used→1）→ R2 顶检授予 grace → R2 纯文本
    // 被 hook 续跑搁置 → R3 顶检 grace 已用 → 暂停通知 + 持有正文合成。
    let provider = ScriptProvider::new(vec![resp_tool("t1", "trigger"), resp_text("r1")]);
    let calls = provider.calls.clone();
    let mut agent_loop = standalone_loop(Box::new(provider), 1);
    agent_loop.register_tool("trigger".to_string(), Box::new(NoopTool));
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(ContinueOnceHook {
        fired: AtomicBool::new(false),
        feedback: "钩子反馈".to_string(),
        on_fire: None,
    }));
    let instance = AgentInstance::new(test_config(1));
    let key = uniq_key("e2e-max-turns");
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let done = final_text(&events);
    let first = first_segment(&done);
    assert!(
        first.starts_with("已在 1 轮工具调用后暂停，已完成的工作已保存"),
        "{done}"
    );
    assert!(first.contains(NOTICE_HELD_CLARIFIER), "{done}");
    assert_eq!(done, format!("{first}{HELD_SEGMENT_SEP}r1"));
}

#[tokio::test]
async fn e2e_tool_batch_cancel_composes_held() {
    let provider = ScriptProvider::new(vec![
        resp_text("r1"),
        resp_tools(&[("t1", "trip"), ("t2", "noop")]),
    ]);
    let mut agent_loop = standalone_loop(Box::new(provider), 8);
    let token = tokio_util::sync::CancellationToken::new();
    let cancel_token = token.clone();
    agent_loop.register_tool(
        "trip".to_string(),
        Box::new(TripTool {
            on_exec: Some(Box::new(move || cancel_token.cancel())),
        }),
    );
    agent_loop.register_tool("noop".to_string(), Box::new(NoopTool));
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(ContinueOnceHook {
        fired: AtomicBool::new(false),
        feedback: "钩子反馈".to_string(),
        on_fire: None,
    }));
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-batch-cancel");
    let events = agent_loop
        .run_with_trace(
            &instance,
            "任务",
            &test_context(&key),
            "trace-batch-cancel",
            false,
            &token,
            None,
            &[],
        )
        .await;
    // t1 执行中取消 → t2 执行前的逐条打断检查停车；持有正文合成附后。
    assert_eq!(
        final_text(&events),
        format!("{CANCEL_DONE_MSG}\n{CANCEL_HELD_CLARIFIER}{HELD_SEGMENT_SEP}r1")
    );
}

#[tokio::test]
async fn e2e_tool_batch_estop_composes_held() {
    let provider = ScriptProvider::new(vec![
        resp_text("r1"),
        resp_tools(&[("t1", "trip"), ("t2", "noop")]),
    ]);
    let mut agent_loop = standalone_loop(Box::new(provider), 8);
    let estop = std::sync::Arc::new(crate::estop::EstopState::new());
    agent_loop.set_estop(estop.clone());
    let trip_estop = estop.clone();
    agent_loop.register_tool(
        "trip".to_string(),
        Box::new(TripTool {
            on_exec: Some(Box::new(move || trip_estop.trigger())),
        }),
    );
    agent_loop.register_tool("noop".to_string(), Box::new(NoopTool));
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(ContinueOnceHook {
        fired: AtomicBool::new(false),
        feedback: "钩子反馈".to_string(),
        on_fire: None,
    }));
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-batch-estop");
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    let done = final_text(&events);
    let first = first_segment(&done);
    assert!(first.starts_with(ESTOP_DONE_PREFIX), "{done}");
    assert!(first.contains("工具调用已拒绝"), "{done}");
    assert!(first.contains(ESTOP_HELD_CLARIFIER), "{done}");
    assert_eq!(done, format!("{first}{HELD_SEGMENT_SEP}r1"));
}

#[tokio::test]
async fn e2e_truncated_then_final_is_seamless() {
    // 截断 → 续写轮直接收口：前后两半是同一段话，无缝拼接不加分隔。
    let provider = ScriptProvider::new(vec![truncated("前半"), resp_text("后半")]);
    let agent_loop = standalone_loop(Box::new(provider), 8);
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-truncated-final");
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    assert_eq!(final_text(&events), "前半后半");
}

#[tokio::test]
async fn e2e_truncated_reply_held_as_one_segment() {
    // 截断 → 续写轮又被 hook 续跑搁置 → 新终答：整段（前半+后半）独立成段。
    let provider = ScriptProvider::new(vec![
        truncated("前半"),
        resp_text("后半"),
        resp_text("尾段"),
    ]);
    let agent_loop = standalone_loop(Box::new(provider), 8);
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(ContinueOnceHook {
        fired: AtomicBool::new(false),
        feedback: "钩子反馈".to_string(),
        on_fire: None,
    }));
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-truncated-held");
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    assert_eq!(
        final_text(&events),
        format!("前半后半{HELD_SEGMENT_SEP}尾段")
    );
}

#[tokio::test]
async fn e2e_truncated_then_tool_round_drops_prefix_from_done() {
    // 截断 → 模型转去调工具：截断正文是工具前中间行文，不进终答投递面，
    // 改发 Work 时间线（与未截断工具轮行文同待遇）。
    let provider = ScriptProvider::new(vec![
        truncated("工具前中间行文"),
        resp_tool("t1", "noop"),
        resp_text("终答"),
    ]);
    let mut agent_loop = standalone_loop(Box::new(provider), 8);
    agent_loop.register_tool("noop".to_string(), Box::new(NoopTool));
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-truncated-tool");
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    assert_eq!(final_text(&events), "终答");
    let snapshot = agent_loop
        .work_recorder()
        .snapshot_json(&key)
        .expect("Work 时间线桶应在（run 路径不 finish）");
    let rounds = snapshot["rounds"].as_array().expect("rounds 数组");
    assert!(
        rounds
            .iter()
            .any(|r| r["text"].as_str() == Some("工具前中间行文")),
        "被摘除的截断前缀应进 Work 时间线: {snapshot}"
    );
}

#[tokio::test]
async fn e2e_steer_phase_truncated_reply_joins_seamlessly() {
    // 插话阶段内截断：工具入队插话 → 插话阶段截断轮 → 收口回应搁置整段
    // （前缀 + 回应）→ 插话队列排空后注入续跑提示 → 原任务续写另起一段。
    let provider = ScriptProvider::new(vec![
        resp_tool("t1", "steer_enqueue"),
        truncated("前半"),
        resp_text("插话回应"),
        resp_text("原任务续写"),
    ]);
    let calls = provider.calls.clone();
    let mut agent_loop = steer_bus_loop(Box::new(provider), 3);
    let key = uniq_key("e2e-steer-truncated");
    agent_loop.register_tool(
        "steer_enqueue".to_string(),
        Box::new(SteerEnqueueTool {
            inbox: agent_loop.inbox.clone(),
            session_key: key.clone(),
            steer_content: "! 补充边界说明".to_string(),
        }),
    );
    let msg = make_inbound("干第一轮活", &key);
    let (_id, resp, err, _) = agent_loop.process_inbound_message(&msg).await;
    assert!(err.is_none(), "turn must not error: {err:?}");
    assert_eq!(resp, format!("前半插话回应{HELD_SEGMENT_SEP}原任务续写"));
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn e2e_prefix_sealed_when_steer_claimed() {
    // 插话抵达 → claim 置位（换起点）：截断前缀闭合独立成段；插话回应、
    // 原任务续写各成段——三段按序合成，不丢字也不粘连。
    let provider = ScriptProvider::new(vec![
        truncated("前半"),
        truncated("前半续"),
        resp_text("插话回应"),
        resp_text("原任务续写"),
    ]);
    let agent_loop = steer_bus_loop(Box::new(provider), 3);
    let key = uniq_key("e2e-seal-on-claim");
    agent_loop.add_llm_hook(std::sync::Arc::new(EnqueueOnNthPostHook {
        n: 2,
        calls: AtomicUsize::new(0),
        inbox: agent_loop.inbox.clone(),
        session_key: key.clone(),
        content: "! 插话".to_string(),
    }));
    let instance = AgentInstance::new(test_config(3));
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    assert_eq!(
        final_text(&events),
        format!("前半前半续{HELD_SEGMENT_SEP}插话回应{HELD_SEGMENT_SEP}原任务续写")
    );
}

#[tokio::test]
async fn e2e_escape_holds_mainline_answer() {
    // 终答在即 + 未认领插话到达 → escape 续轮：主线回答入列搁置，
    // 插话回应、原任务续写之后统一合成。
    let provider = ScriptProvider::new(vec![
        resp_text("主线回答"),
        resp_text("插话回应"),
        resp_text("原任务续写"),
    ]);
    let agent_loop = steer_bus_loop(Box::new(provider), 3);
    let key = uniq_key("e2e-escape");
    agent_loop.add_llm_hook(std::sync::Arc::new(EnqueueOnNthPostHook {
        n: 1,
        calls: AtomicUsize::new(0),
        inbox: agent_loop.inbox.clone(),
        session_key: key.clone(),
        content: "! 插话".to_string(),
    }));
    let instance = AgentInstance::new(test_config(3));
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    assert_eq!(
        final_text(&events),
        format!("主线回答{HELD_SEGMENT_SEP}插话回应{HELD_SEGMENT_SEP}原任务续写")
    );
}

#[tokio::test]
async fn e2e_pre_hook_block_composes_held() {
    let provider = ScriptProvider::new(vec![resp_text("r1"), resp_text("r2")]);
    let calls = provider.calls.clone();
    let agent_loop = standalone_loop(Box::new(provider), 8);
    agent_loop.add_llm_hook(std::sync::Arc::new(PreBlockAfterSeenHook {
        seen: "r1".to_string(),
        reason: "policy: test".to_string(),
    }));
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(ContinueOnceHook {
        fired: AtomicBool::new(false),
        feedback: "钩子反馈".to_string(),
        on_fire: None,
    }));
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-pre-block");
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "pre-hook 否决 = 第二轮调用不发起"
    );
    let done = final_text(&events);
    let first = first_segment(&done);
    assert!(first.starts_with(HOOK_BLOCK_DONE_PREFIX), "{done}");
    assert!(first.contains("denied this round"), "{done}");
    assert!(first.contains("policy: test"), "{done}");
    assert!(first.contains(NOTICE_HELD_CLARIFIER), "{done}");
    assert_eq!(done, format!("{first}{HELD_SEGMENT_SEP}r1"));
}

#[tokio::test]
async fn e2e_post_hook_block_composes_held() {
    let provider = ScriptProvider::new(vec![resp_text("r1"), resp_text("r2")]);
    let calls = provider.calls.clone();
    let agent_loop = standalone_loop(Box::new(provider), 8);
    agent_loop.add_llm_hook(std::sync::Arc::new(PostBlockOnContentHook {
        content: "r2".to_string(),
        reason: "policy: test".to_string(),
    }));
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(ContinueOnceHook {
        fired: AtomicBool::new(false),
        feedback: "钩子反馈".to_string(),
        on_fire: None,
    }));
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-post-block");
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let done = final_text(&events);
    let first = first_segment(&done);
    assert!(first.starts_with(HOOK_BLOCK_DONE_PREFIX), "{done}");
    assert!(first.contains("terminated this round"), "{done}");
    assert!(first.contains(NOTICE_HELD_CLARIFIER), "{done}");
    assert_eq!(done, format!("{first}{HELD_SEGMENT_SEP}r1"));
}

#[tokio::test]
async fn e2e_builtin_giveup_composes_held() {
    // R1 有正文被 hook 续跑搁置；R2-R4 连续空响应 → 内置退化判定 GiveUp
    // （empty_final_count >= 3）→ 通知在前、持有正文附后。
    let provider = ScriptProvider::new(vec![
        resp_text("r1"),
        resp_text(""),
        resp_text(""),
        resp_text(""),
        resp_text(""),
        resp_text(""),
        resp_text(""),
        resp_text(""),
    ]);
    let calls = provider.calls.clone();
    let agent_loop = standalone_loop(Box::new(provider), 8);
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(ContinueOnceHook {
        fired: AtomicBool::new(false),
        feedback: "钩子反馈".to_string(),
        on_fire: None,
    }));
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-giveup");
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 4, "R1 + 三轮空响应即 GiveUp");
    assert_eq!(
        final_text(&events),
        format!(
            "（模型多次未给出有效答复，已停止重试。请重试或换一种问法。）\n\
             {NOTICE_HELD_CLARIFIER}{HELD_SEGMENT_SEP}r1"
        )
    );
}

#[tokio::test]
async fn e2e_async_intermediate_message_composes_held() {
    let provider = ScriptProvider::new(vec![resp_text("r1"), resp_tool("t1", "async_tool")]);
    let mut agent_loop = standalone_loop(Box::new(provider), 8);
    let task_id = "held-seg-task".to_string();
    agent_loop.register_tool(
        "async_tool".to_string(),
        Box::new(AsyncTool {
            task_id: task_id.clone(),
        }),
    );
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(ContinueOnceHook {
        fired: AtomicBool::new(false),
        feedback: "钩子反馈".to_string(),
        on_fire: None,
    }));
    let instance = AgentInstance::new(test_config(8));
    let key = uniq_key("e2e-async");
    let events = agent_loop.run(&instance, "任务", &test_context(&key)).await;
    // 异步中间消息 = 系统通知型：中间消息在前、持有正文附后。
    assert_eq!(
        final_text(&events),
        format!("已经联系 Node-B 了，稍等~\n{NOTICE_HELD_CLARIFIER}{HELD_SEGMENT_SEP}r1")
    );
    crate::subagent_registry::global().remove(&[task_id]);
}
