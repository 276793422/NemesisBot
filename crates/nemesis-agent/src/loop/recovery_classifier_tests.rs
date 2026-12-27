//! 错误分类器分派测试（扩展计划）：recovery.rs 错误入口消费
//! `nemesis_utils::llm_error_class::classify_llm_error` 后的分派：
//!
//! - Auth/Billing → 零重试零压缩环（单次调用终局，文案带可行动提示 +
//!   原始错误保真入 history/observer/capture）；
//! - Forbidden（403/内容风控）→ 零重试零压缩环单次终局 + 风控原文不进
//!   history（中性占位）——BUG-20261123-012（凭据卡循环重放根因分类）；
//! - "invalid api key" 不再误入 context 压缩环（旧词表 "invalid" 关键字
//!   误吞——回归锁，必须单次调用终局）；
//! - 词表盲区配额文案（Gemini "resource has been exhausted"）→ 限流环
//!   恢复（分类器覆盖盲区的增量收益）；
//! - 词表盲区 deadline 文案 → transient 环恢复；
//! - 传输层盖章（"connect error"）+ TLS 词（"invalid peer certificate"）→
//!   transient 环而非 context 压缩环（盖章错误无 HTTP 响应体，永远不是
//!   context 错误——2026-10-13 双保险的最后一条臂）；
//! - 含 "invalid" 的真实 context 溢出照旧进压缩环（闸的对照面）。
//!
//! 间隔 sleep 经 tokio `start_paused` 自动推进（零真实等待），同
//! rate_limit_retry_tests 形态。

use super::*;

fn test_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec![],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

/// 恒失败 provider（不可重试类断言「只被调一次」——压缩环耗尽同样只产出
/// 一个 Error 事件，事件数证明不了单次调用，必须看计数器）。
struct AlwaysFailing {
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    err_text: String,
}

/// 计数 provider：前 `fail_times` 次返回 `err_text`，之后成功。
struct ClassifiedThenSuccess {
    calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    fail_times: usize,
    err_text: String,
}

#[async_trait]
impl LlmProvider for AlwaysFailing {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(self.err_text.clone())
    }
}

#[async_trait]
impl LlmProvider for ClassifiedThenSuccess {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n < self.fail_times {
            Err(self.err_text.clone())
        } else {
            Ok(LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: "Recovered!".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }
}

fn single_error_text(events: &[AgentEvent]) -> &String {
    let errs: Vec<&String> = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Error(m) => Some(m),
            _ => None,
        })
        .collect();
    assert_eq!(errs.len(), 1, "必须恰好一次 Error 终局: {events:?}");
    errs.first().expect("asserted non-empty above")
}

// -- ① Auth：单次调用终局 ---------------------------------------------------

#[tokio::test(start_paused = true)]
async fn auth_error_terminates_without_retry() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = AlwaysFailing {
        calls: calls.clone(),
        err_text: "status 401: authentication failed for model".to_string(),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    let err_text = single_error_text(&events);
    assert!(
        err_text.contains("认证失败"),
        "用户文案必须带可行动提示: {err_text}"
    );
    assert!(
        err_text.contains("status 401"),
        "原始错误必须保留在用户文案（诊断保真）: {err_text}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, AgentEvent::Done(_))),
        "不可重试类不得有成功 Done"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "401 必须单次调用终局（零重试零压缩环）"
    );
}

// -- ② Billing：单次调用终局 -------------------------------------------------

#[tokio::test(start_paused = true)]
async fn billing_error_terminates_without_retry() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = AlwaysFailing {
        calls: calls.clone(),
        err_text: "status 402: payment required, insufficient credits".to_string(),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    let err_text = single_error_text(&events);
    assert!(
        err_text.contains("计费失败"),
        "用户文案必须带可行动提示: {err_text}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "402 必须单次调用终局"
    );
}

// -- ②.5 Forbidden（403/内容风控）：单次调用终局 + 风控原文不进 history -----
// BUG-20261123-012：403 内容风控此前误归 Auth → 凭据卡循环重放被拒请求
// （key 无关，重放必然再拒）。Forbidden 臂 = 不进任何重试环直接终局；
// history 落中性占位（flag 文本反复进入模型上下文会让后续轮次被上游
// 风控连带拒绝——风控原文成了触发物）；出站用户文案保留原始错误全文
// （诊断保真只封模型上下文面）。

#[tokio::test(start_paused = true)]
async fn forbidden_error_terminates_without_retry() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = AlwaysFailing {
        calls: calls.clone(),
        err_text: "status 403: This content was flagged per our content policy \
                   and cannot be processed"
            .to_string(),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    let err_text = single_error_text(&events);
    assert!(
        err_text.contains("上游拒绝访问"),
        "用户文案必须带 Forbidden 可行动提示（非 key 指引）: {err_text}"
    );
    assert!(
        err_text.contains("content was flagged"),
        "原始错误必须保留在用户文案（诊断保真）: {err_text}"
    );
    assert!(
        !events.iter().any(|e| matches!(e, AgentEvent::Done(_))),
        "不可重试类不得有成功 Done"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "403 必须单次调用终局（零重试零压缩环——重放必然再拒）"
    );
}

#[tokio::test(start_paused = true)]
async fn forbidden_daybreak_wording_without_status_never_enters_history() {
    // Daybreak 实报形态（纯词表命中、无状态码）：词表必须独立把该文案
    // 归 Forbidden；且风控原文**不进对话历史**（history 落中性占位），
    // 出站文案仍保留原文全文——分层断言两面都要钉。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    const FLAG_TEXT: &str =
        "This content was flagged per our content policy and cannot be processed";
    let provider = AlwaysFailing {
        calls: calls.clone(),
        err_text: FLAG_TEXT.to_string(),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    let err_text = single_error_text(&events);
    assert!(
        err_text.contains("上游拒绝访问"),
        "纯词表形态（无状态码）必须归 Forbidden 终局: {err_text}"
    );
    assert!(
        err_text.contains(FLAG_TEXT),
        "出站文案保留风控原文全文（诊断保真）: {err_text}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "词表命中必须单次调用终局"
    );

    let history = instance.get_history();
    let last_assistant = history
        .iter()
        .rev()
        .find(|t| t.role == "assistant")
        .expect("终局必须落一条 assistant 错误行");
    assert!(
        last_assistant.content.contains("不写入对话历史"),
        "history 落中性占位: {:?}",
        last_assistant.content
    );
    assert!(
        !last_assistant.content.contains("flagged"),
        "风控原文不得进 history（flag 文本是后续轮次的连带触发物）: {:?}",
        last_assistant.content
    );
    assert!(
        !last_assistant.content.contains("content policy"),
        "风控策略原句不得进 history: {:?}",
        last_assistant.content
    );
}

// -- ③ "invalid api key" 回归：不得误入 context 压缩环 ------------------------

#[tokio::test(start_paused = true)]
async fn invalid_api_key_skips_context_compression_ring() {
    // 旧词表病灶：'invalid api key' 含 'invalid' → is_context_error 命中
    // → force_compression × 2 白烧。分类器 Auth 优先拦截后必须单次调用
    // （旧行为计数为 3：首呼 + 2 次压缩重试）。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = AlwaysFailing {
        calls: calls.clone(),
        err_text: "invalid api key provided for this model".to_string(),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    let err_text = single_error_text(&events);
    assert!(
        err_text.contains("认证失败"),
        "'invalid api key' 必须被分类器识别为认证失败: {err_text}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "不得进入 context 压缩环（旧行为 = 3 次调用）"
    );
}

// -- ④ 配额文案（词表盲区）→ 限流环恢复 --------------------------------------

#[tokio::test(start_paused = true)]
async fn quota_wording_enters_rate_limit_ring_and_recovers() {
    // "resource has been exhausted" 是 error_classifier 的限流模式，但不在
    // loop 侧 RATE_LIMIT_ERROR_KEYWORDS 词表——分类器接入前该文案一次终局。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 1,
        err_text: "Resource has been exhausted (e.g. check quota).".to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m == "Recovered!")),
        "配额文案必须进限流环并恢复: {events:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "首败 + 限流环重试成功 = 恰好 2 次调用"
    );
    // 限流环显式进度可见——证明走的是限流环而非词表兜底终局。
    let mut saw_progress = false;
    while let Ok(msg) = rx.try_recv() {
        if msg.content.contains("重试") {
            saw_progress = true;
        }
    }
    assert!(saw_progress, "限流环进度通知必须发出");
}

// -- ⑤ 传输层盖章 + TLS 词 → transient 环，不进 context 压缩环 ---------------

#[tokio::test(start_paused = true)]
async fn connect_error_with_invalid_word_enters_transient_ring_not_compression() {
    // 诚实化盖章的遗留缝隙：TLS 失败根因链含 rustls 文案
    // "invalid peer certificate: Expired"——'invalid' 命中 is_context_error
    // 词表，会把传输层错误劫进 context 压缩环（2 次立即重呼 + summary
    // cache 强制推进），正确归宿是 transient 环（3 次重试预算）。用
    // fail_times=3 区分：旧路由（压缩环只有 2 发子弹）= 3 次调用后 Error
    // 终局；修复后（transient 环 3 发）= 第 4 次调用成功恢复。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 3,
        err_text: "unknown error from provider anthropic: connect error (model m): \
                   error sending request for url (https://api.example.com/v1): \
                   error trying to connect: invalid peer certificate: Expired"
            .to_string(),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m == "Recovered!")),
        "传输层盖章错误必须进 transient 环并恢复: {events:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        4,
        "首败 + transient 环 3 次重试 = 恰好 4 次调用（压缩环路由 = 3 次即 Error 终局）"
    );
}

// -- ⑥ 真实 context 溢出不受传输层闸影响（闸的对照面） ------------------------

#[tokio::test(start_paused = true)]
async fn genuine_context_error_still_enters_compression_ring() {
    // 传输层闸只拦 "connect error" 盖章——真实 context 溢出（应用层响应体
    // 文案，无盖章）必须照旧进压缩环恢复（l3_guess_too_big… 已锁机制，
    // 这里锁的是闸没有误伤含 "invalid" 的 context 文案这一对照面）。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 1,
        err_text: "invalid request: this model's maximum context length is \
                   32768 tokens, however you requested 40000"
            .to_string(),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m == "Recovered!")),
        "含 'invalid' 的真实 context 溢出必须照旧进压缩环恢复: {events:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        3,
        "首败 + 压缩环摘要生成 + 压缩环重呼成功 = 恰好 3 次调用（force_compression \
         推进摘要缓存时经 resolve_summary_provider(false) 走主 provider 发一次真实 \
         摘要 LLM 调用，被同一计数器计入；限流/transient 环不压缩故无此臂）"
    );
}

// -- ⑦ deadline 文案（词表盲区）→ transient 环恢复 ----------------------------

#[tokio::test(start_paused = true)]
async fn deadline_wording_enters_transient_ring_and_recovers() {
    // "deadline exceeded" 在 error_classifier 的 timeout 模式，不在 loop 侧
    // transient 词表（且刻意避开 "context deadline exceeded"——那含 "context"
    // 会先进压缩环，属既有语义不动）。分类器接入前该文案一次终局。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 1,
        err_text: "rpc error: upstream deadline exceeded".to_string(),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m == "Recovered!")),
        "deadline 文案必须进 transient 环并恢复: {events:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "首败 + transient 环重试成功 = 恰好 2 次调用"
    );
}

// -- ⑧ StreamInterrupted Display 前缀短路 → transient 环 ------------------

#[tokio::test(start_paused = true)]
async fn stream_interrupted_display_enters_transient_ring_not_rate_limit_or_compression() {
    // 对抗 /：partial 全文含 "429"/"rate limit"/"token"/"expired"
    // 污染词（模型任意输出）。前缀短路必须把错误路由进 transient 环
    // （recovery is_stream_interrupted starts_with + classify_llm_error
    // 入口短路双保险）：误入限流环会发「重试」进度通知、误入压缩环会
    // 多烧一次摘要调用（calls==3）。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 1,
        err_text: "stream interrupted from provider openai/gpt-4: connection reset\
                   （已接收 88 字符，中断前部分文本随错误通知保留）\n\n--- 以下为中断前已生成的部分内容 ---\n\
                   上游 status: 429 rate limit，token 总量 999999，凭证已 expired unauthorized"
            .to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    // 拼接续写（默认开）：partial（含污染词）会前拼进恢复回复——
    // Done 断言锚恢复段结尾而非全文等值；路由正确性由 calls==2（非压缩
    // 环）与无限流进度通知（下方 rx 扫描）继续钉住。
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m.ends_with("Recovered!"))),
        "流中断 Display 必须进 transient 环并恢复: {events:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "首败 + transient 环重试成功 = 恰好 2 次调用（压缩环路由 = 3 次）"
    );
    let mut saw_rate_limit_progress = false;
    while let Ok(msg) = rx.try_recv() {
        if msg.content.contains("重试") {
            saw_rate_limit_progress = true;
        }
    }
    assert!(
        !saw_rate_limit_progress,
        "不得进限流环（partial 的 429/rate limit 词是内容污染，非真实限流）"
    );
}

// -- ⑧b 黑名单前缀 Unknown → transient 环（2026-11-24 C1）------------------

#[tokio::test(start_paused = true)]
async fn stream_failure_prefix_unknown_enters_transient_ring_not_rate_limit_or_compression() {
    // 黑名单架构（2026-11-24 C1）：流内失败事件未收录文案/无 message →
    // "stream failure (model X):" 前缀化 Unknown（failover 侧翻转），
    // Display 展平 = "unknown error from provider codex: stream failure
    // (model m): <上游原文>"。三面同判进 transient 环：
    // - recovery is_stream_interrupted contains 锚（context/限流环排除）；
    // - classify_llm_error C1 contains 短路 → Timeout（classified 联合）；
    // - loop 瞬态词表 "stream failure" contains（独立命中）。
    // 上游 excerpt 携带污染面（429 数字 / "tokens" / "expired"）不得误入
    // 限流环（进度通知）或压缩环（calls==3）。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 1,
        err_text: "unknown error from provider codex: stream failure (model gpt-5.6-sol): \
                   totally novel upstream hiccup {\"remaining\":429,\"tokens\":999999,\"reason\":\"expired\"}"
            .to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m.ends_with("Recovered!"))),
        "黑名单前缀 Unknown 必须进 transient 环并恢复: {events:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "首败 + transient 环重试成功 = 恰好 2 次调用（压缩环路由 = 3 次）"
    );
    let mut saw_rate_limit_progress = false;
    while let Ok(msg) = rx.try_recv() {
        if msg.content.contains("重试") {
            saw_rate_limit_progress = true;
        }
    }
    assert!(
        !saw_rate_limit_progress,
        "excerpt 的 429 数字是污染，不得误入限流环"
    );
}

// -- ⑨ 终局 history 瘦身（头行进 history / 全文出站）----------------------

#[tokio::test(start_paused = true)]
async fn stream_interrupted_exhausted_history_pruned_but_outbound_full() {
    // 终局臂拆分：history（add_assistant_message）只取 Display 头行
    // （半截文本永不单独成为 assistant turn，不进模型上下文）；出站
    // Error 事件保留全文（partial 到用户）。
    const PARTIAL: &str = "半截回复内容 status: 429 token expired";
    let provider = AlwaysFailing {
        calls: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        err_text: format!(
            "stream interrupted from provider openai/gpt-4: connection reset\
             （已接收 {} 字符，中断前部分文本随错误通知保留）\n\n\
             --- 以下为中断前已生成的部分内容 ---\n{}",
            PARTIAL.chars().count(),
            PARTIAL
        ),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    let err_text = single_error_text(&events);
    assert!(
        err_text.contains(PARTIAL),
        "出站文本保留 partial 全文: {err_text}"
    );
    assert!(
        err_text.contains("已接收"),
        "出站文本保留注记框架头行: {err_text}"
    );

    let history = instance.get_history();
    let last_assistant = history
        .iter()
        .rev()
        .find(|t| t.role == "assistant")
        .expect("终局必须落一条 assistant 错误行");
    assert!(
        last_assistant
            .content
            .starts_with("Error: stream interrupted from provider"),
        "history 错误行保留头行前缀: {:?}",
        last_assistant.content
    );
    assert!(
        !last_assistant.content.contains(PARTIAL),
        "partial 全文不进 history（半截文本不进模型上下文）: {:?}",
        last_assistant.content
    );
    assert!(
        !last_assistant.content.contains('\n'),
        "history 只含头行（首个 \n 之前）: {:?}",
        last_assistant.content
    );
}

// -- ⑩ BUG-20261107-019：数字关键词词边界——长数字嵌 429 不得进限流环 -------

#[tokio::test(start_paused = true)]
async fn connect_error_with_429_in_port_enters_transient_ring_not_rate_limit() {
    // 红证：裸 contains("429") 把 URL 端口号 ":8429/" 里的 429 当限流——
    // connect error 本应走 transient 环快速重试，误入限流环 = 退避梯子
    // （5→210s）+「上游限流」误标 + FallbackProvider cooldown 记账。
    // 词边界后："connect error" 词命中 → transient 环。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 1,
        err_text: "unknown error from provider relay/m: connect error (model m): \
                   error sending request for url (http://127.0.0.1:8429/v1): \
                   error trying to connect: tcp connect error: os error 10061"
            .to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m == "Recovered!")),
        "端口嵌 429 的 connect error 必须进 transient 环并恢复: {events:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "首败 + transient 环重试成功 = 恰好 2 次调用"
    );
    let mut saw_rate_limit_progress = false;
    while let Ok(msg) = rx.try_recv() {
        if msg.content.contains("重试") {
            saw_rate_limit_progress = true;
        }
    }
    assert!(
        !saw_rate_limit_progress,
        "不得进限流环（端口号里的 429 是数字巧合，非真实限流）"
    );
}

#[tokio::test(start_paused = true)]
async fn timeout_with_429_in_duration_enters_transient_ring_not_rate_limit() {
    // 毫秒时长形态："timed out after 2429ms"——裸 contains("429") 误判限流
    // （loop 词表先于 transient 判定），词边界后归 transient。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 1,
        err_text: "request timed out after 2429ms: upstream deadline exceeded".to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m == "Recovered!")),
        "毫秒时长嵌 429 的 timeout 必须进 transient 环并恢复: {events:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "首败 + transient 环重试成功 = 恰好 2 次调用"
    );
    let mut saw_rate_limit_progress = false;
    while let Ok(msg) = rx.try_recv() {
        if msg.content.contains("重试") {
            saw_rate_limit_progress = true;
        }
    }
    assert!(
        !saw_rate_limit_progress,
        "不得进限流环（时长里的 429 是数字巧合，非真实限流）"
    );
}

#[tokio::test(start_paused = true)]
async fn genuine_429_still_enters_rate_limit_ring() {
    // 对照面：独立成词的真 429 照旧进限流环（keyword_hit 词边界不误伤）。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 1,
        err_text: "upstream 429: slow down".to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m == "Recovered!")),
        "真 429 必须进限流环并恢复: {events:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "首败 + 限流环重试成功 = 恰好 2 次调用"
    );
    let mut saw_progress = false;
    while let Ok(msg) = rx.try_recv() {
        if msg.content.contains("重试") {
            saw_progress = true;
        }
    }
    assert!(saw_progress, "限流环进度通知必须发出（对照面）");
}

// -- ⑨ 网络不可达等待环（2026-11-03 BUG a 面；B66 起语义升级为网络等待环
//    探测） ---------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn unreachable_error_backs_off_despite_sub_second_failure() {
    // os error 10051（网络不可达）11ms 内失败——2026-11-03 修复前会被纯耗时
    // 判据误归「立即拒绝」零退避盲烧 3 次瞬发。B66（2026-12-27）起该形态
    // 首呼分流进**网络等待环**：探测梯子首档 10s 真等待后重试同一调用，
    // 探测成功即出环恢复（2026-11-03 的形态资格语义整体迁移至此）。
    // 虚拟时钟推进 ≥10s = 梯子首档真发生了（立即拒绝形态零 sleep）。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 1,
        err_text: "connect error (model test-model): error sending request for url \
                   (http://10.255.255.1/v1): os error 10051: 网络不可达。"
            .to_string(),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let vstart = tokio::time::Instant::now();
    let events = agent_loop.run(&instance, "Hello", &context).await;
    let velapsed = vstart.elapsed();

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m == "Recovered!")),
        "网络不可达必须进网络等待环探测后恢复: {events:?}"
    );
    assert!(
        velapsed >= std::time::Duration::from_secs(10),
        "<1s 失败的网络不可达必须真等待（梯子首档 10s；虚拟时钟未推进 = 没睡）: {velapsed:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "首败 + 首档探测成功 = 恰好 2 次调用"
    );
}

/// 对照面：连接拒绝（os error 10061）维持「立即拒绝」零退避语义——门已关
/// 上等待无效，且 CI mock 立即失败链依赖瞬发不膨胀墙钟。虚拟时钟不推进
/// （<1s）= 没有退避 sleep。
#[tokio::test(start_paused = true)]
async fn connection_refused_stays_instant_retry_without_backoff() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 1,
        err_text: "connect error (model test-model): error sending request for url \
                   (http://127.0.0.1:9/v1): os error 10061: 由于目标计算机积极拒绝，无法连接。"
            .to_string(),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let vstart = tokio::time::Instant::now();
    let events = agent_loop.run(&instance, "Hello", &context).await;
    let velapsed = vstart.elapsed();

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m == "Recovered!")),
        "连接拒绝必须进 transient 环并恢复: {events:?}"
    );
    assert!(
        velapsed < std::time::Duration::from_secs(1),
        "连接拒绝维持零退避（虚拟时钟推进 ≥1s = 多睡了退避档，CI 实调护栏会被拖爆）: {velapsed:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "首败 + 立即重试成功 = 恰好 2 次调用"
    );
}

// -- ⑩ connect error 耗尽终局文案分层（2026-11-03 BUG b 面） ------------------

#[tokio::test(start_paused = true)]
async fn connect_error_exhaustion_gets_actionable_hint_with_raw_in_history() {
    // b 面：connect error 类耗尽终局不再裸抛 `Error: connect error (…)`——
    // 用户面换可行动提示（含已自动重试次数），原始错误保真进 history。
    // 错误形态用 connection refused（os error 111）：B66 起裸 unreachable
    // 首呼分流进网络等待环，refused 刻意留在 transient 环（门已关上等待
    // 无意义）——本测试要测的是 transient 环耗尽的文案分层，refused 是
    // 能走到「connect error 耗尽」终局的最短形态。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = AlwaysFailing {
        calls: calls.clone(),
        err_text: "connect error (model test-model): error sending request for url \
                   (http://127.0.0.1:1/v1): connection refused (os error 111)"
            .to_string(),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    let err_text = single_error_text(&events);
    assert!(
        err_text.contains("无法连接模型服务"),
        "用户文案必须带可行动提示: {err_text}"
    );
    assert!(
        err_text.contains("已自动重试 3 次"),
        "提示必须注明已自动重试次数（1 首败 + 3 环内重试 = MAX）: {err_text}"
    );
    assert!(
        err_text.contains("os error 111"),
        "原始错误必须保留在用户文案（诊断保真）: {err_text}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        4,
        "首败 + MAX_TRANSIENT_RETRIES=3 次重试 = 恰好 4 次调用"
    );
    // history 保真：assistant 落账行保留原始错误全文，不含用户面提示词
    // （提示只进出站文案——与 finish_llm_error_no_retry 同款分层）。
    let hist = instance.get_history();
    let assistant_err = hist
        .iter()
        .rfind(|t| t.role == "assistant" && t.content.starts_with("Error:"))
        .expect("耗尽终局必须落一条 assistant Error 行");
    assert!(
        assistant_err.content.contains("connect error"),
        "history 必须保留原始错误: {}",
        assistant_err.content
    );
    assert!(
        !assistant_err.content.contains("无法连接模型服务"),
        "history 不得混入用户面提示词: {}",
        assistant_err.content
    );
}

// -- BUG-20261123-011 回归锁：限流/超时文案携带 token 字样不得进压缩环 -------

#[tokio::test(start_paused = true)]
async fn anthropic_rate_limit_wording_with_token_enters_rate_limit_ring_not_compression() {
    // Anthropic RPM 限流原文含 "request tokens"——泛词臂 contains("token")
    // 会把分类器已定性 RateLimit（status 429）的错误抢在限流环之前送进
    // 压缩环：2 次必败重呼 + summary cache 强制推进 + 限流退避梯子不走。
    // fail_times=3 区分两环：压缩环 2 发子弹 = 3 次调用 Error 终局；
    // 限流环梯子 = 第 4 次调用成功恢复。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 3,
        err_text: "status 429: Number of request tokens has exceeded your \
                   per-minute rate limit. Please retry in 23 seconds."
            .to_string(),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m == "Recovered!")),
        "限流文案含 token 必须进限流环并恢复: {events:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        4,
        "首败 + 限流环 3 次重试 = 恰好 4 次调用（压缩环截胡路由 = 3 次即 Error 终局）"
    );
    let mut saw_rate_limit_label = false;
    while let Ok(msg) = rx.try_recv() {
        if msg.content.contains("上游限流") {
            saw_rate_limit_label = true;
        }
    }
    assert!(
        saw_rate_limit_label,
        "进度通知必须带「上游限流」标签（钉限流环归属，非压缩/transient 环）"
    );
}

#[tokio::test(start_paused = true)]
async fn timeout_wording_with_token_enters_transient_ring_not_compression() {
    // 同族对照面：超时文案携带 "tokens" 字样——分类器 Timeout（status 504）
    // 必须压过泛词臂，进 transient 环（3 发预算）而非压缩环（2 发）。
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = ClassifiedThenSuccess {
        calls: calls.clone(),
        fail_times: 3,
        err_text: "status 504: gateway timed out while streaming tokens for \
                   the requested model"
            .to_string(),
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let agent_loop = AgentLoop::new_bus(
        Box::new(provider),
        test_config(),
        tx,
        ConcurrentMode::Reject,
        8,
        0,
    );
    let instance = AgentInstance::new(test_config());
    let context = RequestContext::new("web", "chat1", "user1", "session1");

    let events = agent_loop.run(&instance, "Hello", &context).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(m) if m == "Recovered!")),
        "超时文案含 token 必须进 transient 环并恢复: {events:?}"
    );
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        4,
        "首败 + transient 环 3 次重试 = 恰好 4 次调用（压缩环截胡路由 = 3 次即 Error 终局）"
    );
}
