// BUG-20261212-060 回归锁（loop 级端到端）：fallback 链主级上下文溢出后，
// context 压缩环的重呼必须仍由**主级**服务——请求级错误不得把主级打入
// 冷却（否则压缩重试被链改道到 fallback 级：静默换模型 + 降级误盖章）。
//
// 夹具：真 FallbackProvider 链（主级 = 溢出一次后恢复的 lane mock，备级 =
// 计数成功 mock），经与 llm_bridge ProviderAdapter 同型的薄包装接入 loop
// trait（错误映射同款 `format!("{e}")`）；自持 provider 充当摘要器。

use super::*;
use nemesis_providers::failover::FailoverError;
use nemesis_providers::fallback_provider::{FallbackEntry, FallbackProvider};
use nemesis_providers::router::LLMProvider as ProviderLane;
use nemesis_providers::types::{
    ChatOptions as ProviderChatOptions, LLMResponse as ProviderResponse,
    Message as ProviderMessage, MessageContent, ToolDefinition as ProviderToolDef,
};
use std::sync::atomic::{AtomicUsize, Ordering};

fn lane_ok(name: &str) -> ProviderResponse {
    ProviderResponse {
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

/// 主级 lane：首调返回真实形态的溢出 400（经 `from_status` 单一构造点），
/// 之后成功。
struct OverflowOnceLane {
    calls: std::sync::Arc<AtomicUsize>,
}

#[async_trait]
impl ProviderLane for OverflowOnceLane {
    async fn chat(
        &self,
        _messages: &[ProviderMessage],
        _tools: &[ProviderToolDef],
        _model: &str,
        _options: &ProviderChatOptions,
    ) -> Result<ProviderResponse, FailoverError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Err(FailoverError::from_status(
                "p1",
                "m1",
                400,
                r#"{"error":{"code":"context_length_exceeded","message":"This model's maximum context length is 128000 tokens. However, you requested 150000 tokens."}}"#,
                None,
            ))
        } else {
            Ok(lane_ok("p1"))
        }
    }

    fn default_model(&self) -> &str {
        "m1"
    }

    fn name(&self) -> &str {
        "p1"
    }
}

/// 备级 lane：恒成功 + 计数。
struct CountingLane {
    calls: std::sync::Arc<AtomicUsize>,
}

#[async_trait]
impl ProviderLane for CountingLane {
    async fn chat(
        &self,
        _messages: &[ProviderMessage],
        _tools: &[ProviderToolDef],
        _model: &str,
        _options: &ProviderChatOptions,
    ) -> Result<ProviderResponse, FailoverError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(lane_ok("p2"))
    }

    fn default_model(&self) -> &str {
        "m2"
    }

    fn name(&self) -> &str {
        "p2"
    }
}

/// loop trait 薄包装：真 fallback 链 → agent 层 `LlmProvider`（与
/// ProviderAdapter::chat 同型的最小映射）。
#[derive(Clone)]
struct ChainProvider {
    chain: std::sync::Arc<FallbackProvider>,
}

#[async_trait]
impl LlmProvider for ChainProvider {
    async fn chat(
        &self,
        model: &str,
        messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        let msgs: Vec<ProviderMessage> = messages
            .into_iter()
            .map(|m| ProviderMessage {
                role: m.role,
                content: MessageContent::Text(m.content),
                tool_calls: vec![],
                tool_call_id: None,
                timestamp: None,
                reasoning_content: None,
                extra: std::collections::HashMap::new(),
            })
            .collect();
        self.chain
            .chat(&msgs, &[], model, &ProviderChatOptions::default())
            .await
            .map(|r| LlmResponse {
                content: r.content,
                tool_calls: Vec::new(),
                finished: true,
                finish_reason: Some(r.finish_reason),
                escalated_to: None,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
            .map_err(|e| format!("{e}"))
    }
}

/// 自持 provider：恒成功（充当压缩摘要器）。
struct SummarizerProvider;

#[async_trait]
impl LlmProvider for SummarizerProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "SUMMARY".to_string(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

fn chain_config() -> AgentConfig {
    AgentConfig {
        model: "m1".to_string(),
        system_prompt: Some("You are a test assistant.".to_string()),
        system_prompt_split: None,
        max_turns: 5,
        tools: vec![],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

fn user_msg(content: &str) -> LlmMessage {
    LlmMessage {
        role: "user".to_string(),
        content: content.to_string(),
        tool_calls: None,
        tool_call_id: None,
        reasoning_content: None,
        images: Vec::new(),
    }
}

#[tokio::test]
async fn context_retry_after_overflow_stays_on_fallback_chain_primary() {
    let primary_calls = std::sync::Arc::new(AtomicUsize::new(0));
    let fallback_calls = std::sync::Arc::new(AtomicUsize::new(0));
    let chain = std::sync::Arc::new(FallbackProvider::new(
        "auto:m1",
        vec![
            FallbackEntry {
                provider: std::sync::Arc::new(OverflowOnceLane {
                    calls: primary_calls.clone(),
                }),
                model: "m1".to_string(),
            },
            FallbackEntry {
                provider: std::sync::Arc::new(CountingLane {
                    calls: fallback_calls.clone(),
                }),
                model: "m2".to_string(),
            },
        ],
    ));
    let active = std::sync::Arc::new(ChainProvider {
        chain: chain.clone(),
    });

    // 首呼：主级溢出（不可重试，原样上抛——与主链路首呼同一条链）。
    let first_err = match active
        .chat("m1", vec![user_msg("hello")], None, Vec::new())
        .await
    {
        Err(e) => e,
        Ok(r) => panic!("溢出当次必须上抛，实际成功: {r:?}"),
    };
    assert!(
        nemesis_utils::llm_error_class::classify_llm_error(&first_err)
            == Some(nemesis_utils::llm_error_class::LlmErrorClass::ContextOverflow),
        "前置自检：错误文案必须被分类为 ContextOverflow: {first_err}"
    );

    // context 压缩环（自持 provider 充当摘要器，active 实参服务重呼）。
    let agent_loop = AgentLoop::new(Box::new(SummarizerProvider), chain_config());
    let instance = AgentInstance::new(chain_config());
    for i in 0..4 {
        instance.add_user_message(&format!("msg_{i}"));
    }
    let context = RequestContext::new("web", "chat1", "user1", "agent:main:session:fbchain");
    let cancel = tokio_util::sync::CancellationToken::new();
    let resp = agent_loop
        .retry_after_context_error(
            &instance,
            &context,
            "trace-fb",
            "m1",
            &crate::types::ChatOptions::default(),
            false,
            false,
            0,
            std::time::Instant::now(),
            &(active as std::sync::Arc<dyn LlmProvider>),
            &cancel,
            None,
            first_err,
        )
        .await
        .expect("溢出一次 + 压缩后重试必须恢复");

    assert_eq!(
        resp.content, "response from p1",
        "压缩后重试必须留在主级（不得被冷却改道到 fallback 级）"
    );
    assert_eq!(
        fallback_calls.load(Ordering::SeqCst),
        0,
        "fallback 级不得被触达"
    );
    assert_eq!(
        primary_calls.load(Ordering::SeqCst),
        2,
        "1 次溢出 + 1 次压缩后重试"
    );
}
