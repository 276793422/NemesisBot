//! BUG-20261212-060 回归锁：级冷却的作用域 = provider 健康信号。
//!
//! 上下文溢出是**请求级**错误（provider 健康且如实应答 400）——不得计入
//! 级冷却。否则 loop 侧设计恢复路径「压缩上下文后**同 provider** 重试」
//! 被冷却改道到 fallback 级（静默换模型 + 降级误盖章）。账户级终态错误
//! （认证/计费）维持既有冷却语义——后续请求故障转移到下一级是刻意的。

use super::*;
use crate::failover::FailoverReason;
use std::sync::atomic::{AtomicUsize, Ordering};

fn ok_response(name: &str) -> LLMResponse {
    LLMResponse {
        content: format!("response from {name}"),
        tool_calls: vec![],
        finish_reason: "stop".to_string(),
        usage: None,
        reasoning_content: None,
        extra: std::collections::HashMap::new(),
        raw_request_body: None,
        raw_response_body: None,
    }
}

/// 固定错误失败 `fail_times` 次后成功（模拟「请求被修正后同级可服务」，
/// 如压缩后的重试）。
struct MockFailNTimesProvider {
    name: String,
    model: String,
    fail_times: usize,
    err: FailoverError,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl LLMProvider for MockFailNTimesProvider {
    async fn chat(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _model: &str,
        _options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n < self.fail_times {
            Err(self.err.clone())
        } else {
            Ok(ok_response(&self.name))
        }
    }

    fn default_model(&self) -> &str {
        &self.model
    }

    fn name(&self) -> &str {
        &self.name
    }
}

struct MockCountingProvider {
    name: String,
    model: String,
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl LLMProvider for MockCountingProvider {
    async fn chat(
        &self,
        _messages: &[Message],
        _tools: &[ToolDefinition],
        _model: &str,
        _options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(ok_response(&self.name))
    }

    fn default_model(&self) -> &str {
        &self.model
    }

    fn name(&self) -> &str {
        &self.name
    }
}

/// 真实 lane 形态的溢出 400（经 `from_status` 单一构造点——
/// ContextOverflow 类落 `Unknown{"status 400: ..."}`，不可重试）。
fn context_overflow_400(provider: &str, model: &str) -> FailoverError {
    FailoverError::from_status(
        provider,
        model,
        400,
        r#"{"error":{"code":"context_length_exceeded","message":"This model's maximum context length is 128000 tokens. However, you requested 150000 tokens."}}"#,
        None,
    )
}

fn two_level_chain(
    primary_calls: Arc<AtomicUsize>,
    fail_times: usize,
    err: FailoverError,
) -> (FallbackProvider, Arc<AtomicUsize>) {
    let fallback_calls = Arc::new(AtomicUsize::new(0));
    let provider = FallbackProvider::new(
        "auto:primary",
        vec![
            FallbackEntry {
                provider: Arc::new(MockFailNTimesProvider {
                    name: "p1".to_string(),
                    model: "m1".to_string(),
                    fail_times,
                    err,
                    calls: primary_calls,
                }),
                model: "m1".to_string(),
            },
            FallbackEntry {
                provider: Arc::new(MockCountingProvider {
                    name: "p2".to_string(),
                    model: "m2".to_string(),
                    calls: fallback_calls.clone(),
                }),
                model: "m2".to_string(),
            },
        ],
    );
    (provider, fallback_calls)
}

/// 溢出 400 → 当次不可重试原样上抛；**下一发**（loop 压缩后重试）必须
/// 仍由主级服务——不盖降级章、fallback 级零调用。
#[tokio::test]
async fn context_overflow_does_not_cool_down_primary_retry_stays_on_primary() {
    let primary_calls = Arc::new(AtomicUsize::new(0));
    let (provider, fallback_calls) =
        two_level_chain(primary_calls.clone(), 1, context_overflow_400("p1", "m1"));

    let first = provider.chat(&[], &[], "m1", &ChatOptions::default()).await;
    assert!(
        matches!(first, Err(FailoverError::Unknown { .. })),
        "溢出当次不可重试，原样上抛"
    );
    assert_eq!(primary_calls.load(Ordering::SeqCst), 1);

    let resp = provider
        .chat(&[], &[], "m1", &ChatOptions::default())
        .await
        .expect("压缩后重试必须成功");
    assert_eq!(
        resp.content, "response from p1",
        "压缩后重试必须留在主级（不得被冷却改道）"
    );
    assert!(
        !resp.extra.contains_key("_served_by_fallback"),
        "主级应答不得盖降级章: {:?}",
        resp.extra
    );
    assert_eq!(
        fallback_calls.load(Ordering::SeqCst),
        0,
        "fallback 级不得被触达"
    );
}

/// 对照：账户级终态错误（认证 401）维持既有冷却语义——当次原样上抛，
/// 下一发故障转移到 fallback 级（冷却作用域收窄不得波及此类）。
#[tokio::test]
async fn auth_failure_still_cools_down_primary_next_request_fails_over() {
    let primary_calls = Arc::new(AtomicUsize::new(0));
    let (provider, fallback_calls) = two_level_chain(
        primary_calls.clone(),
        1,
        FailoverError::Auth {
            provider: "p1".to_string(),
            model: "m1".to_string(),
            status: 401,
        },
    );

    let first = provider.chat(&[], &[], "m1", &ChatOptions::default()).await;
    assert!(
        matches!(first, Err(FailoverError::Auth { .. })),
        "认证失败当次不可重试，原样上抛"
    );

    let resp = provider
        .chat(&[], &[], "m1", &ChatOptions::default())
        .await
        .expect("fallback 级必须接住");
    assert_eq!(resp.content, "response from p2", "账户级终态错误仍冷却主级");
    assert_eq!(
        primary_calls.load(Ordering::SeqCst),
        1,
        "主级在冷却中被跳过"
    );
    assert_eq!(fallback_calls.load(Ordering::SeqCst), 1);
}

/// 同规则钉在 `execute_detailed`（同链语义 + 冷却，与 chat 对称）。
#[tokio::test]
async fn execute_detailed_context_overflow_does_not_cool_down_primary() {
    let primary_calls = Arc::new(AtomicUsize::new(0));
    let (provider, fallback_calls) =
        two_level_chain(primary_calls.clone(), 1, context_overflow_400("p1", "m1"));

    let first = provider
        .execute_detailed(&[], &[], "m1", &ChatOptions::default())
        .await;
    assert!(first.response.is_none());
    assert_eq!(first.attempts.len(), 1, "当次不可重试立即返回");

    let second = provider
        .execute_detailed(&[], &[], "m1", &ChatOptions::default())
        .await;
    let resp = second.response.expect("压缩后重试必须成功");
    assert_eq!(resp.content, "response from p1", "execute_detailed 同规则");
    assert_eq!(fallback_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        provider
            .cooldown()
            .failure_count("p1:m1", FailoverReason::Unknown),
        0,
        "溢出不得记入主级失败计数"
    );
}

/// 边界：`StreamInterrupted` 的 Display 尾段携带模型任意文本——partial 里
/// 出现溢出文案不得误判为请求级错误而免冷却（分类器头行前缀短路归
/// Timeout：可重试照常轮转 + 计入冷却）。
#[tokio::test]
async fn stream_interrupted_with_overflow_text_in_partial_still_cools_down() {
    let primary_calls = Arc::new(AtomicUsize::new(0));
    let (provider, fallback_calls) = two_level_chain(
        primary_calls.clone(),
        1,
        FailoverError::StreamInterrupted {
            provider: "p1".to_string(),
            model: "m1".to_string(),
            reason: "stream closed without finish_reason".to_string(),
            partial_content: "This model's maximum context length is 128000 tokens. However, ..."
                .to_string(),
            has_partial_tool_calls: false,
        },
    );

    // 可重试：同一请求内轮转到 fallback 级。
    let resp = provider
        .chat(&[], &[], "m1", &ChatOptions::default())
        .await
        .expect("轮转必须成功");
    assert_eq!(resp.content, "response from p2");
    assert_eq!(
        provider
            .cooldown()
            .failure_count("p1:m1", FailoverReason::Timeout),
        1,
        "流中断仍计入冷却"
    );

    // 冷却窗口内主级被跳过。
    let second = provider
        .chat(&[], &[], "m1", &ChatOptions::default())
        .await
        .expect("冷却窗口内 fallback 级接住");
    assert_eq!(second.content, "response from p2");
    assert_eq!(
        primary_calls.load(Ordering::SeqCst),
        1,
        "主级在冷却中被跳过"
    );
    assert_eq!(fallback_calls.load(Ordering::SeqCst), 2);
}

/// 边界：非溢出的 Format 400 维持既有冷却语义（作用域收窄只放行溢出）。
#[tokio::test]
async fn format_400_still_cools_down_primary() {
    let primary_calls = Arc::new(AtomicUsize::new(0));
    let (provider, _fallback_calls) = two_level_chain(
        primary_calls.clone(),
        1,
        FailoverError::from_status(
            "p1",
            "m1",
            400,
            r#"{"error":{"code":"invalid_request_error","message":"Unsupported parameter: 'tool_choice'"}}"#,
            None,
        ),
    );

    let first = provider.chat(&[], &[], "m1", &ChatOptions::default()).await;
    assert!(
        matches!(first, Err(FailoverError::Unknown { .. })),
        "Format 400 当次不可重试，原样上抛"
    );

    let resp = provider
        .chat(&[], &[], "m1", &ChatOptions::default())
        .await
        .expect("fallback 级必须接住");
    assert_eq!(
        resp.content, "response from p2",
        "普通 Format 400 仍冷却主级"
    );
    assert_eq!(
        primary_calls.load(Ordering::SeqCst),
        1,
        "主级在冷却中被跳过"
    );
}
