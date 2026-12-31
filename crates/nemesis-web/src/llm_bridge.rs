//! LLM bridge types — adapt `nemesis_providers::LLMProvider` for downstream consumers.
//!
//! Two adapter types that bridge the concrete HTTP provider to trait interfaces
//! used by the agent loop and Forge subsystems (reflector/pipeline/learning engine).
//!
//! Shared by both nemesis-web handlers and the nemesisbot binary.
//! Previously duplicated in `agent_factory.rs` and `models.rs`.

use std::collections::HashMap;
use std::sync::Arc;

use tracing::warn;

// ProviderAdapter — providers → agent LlmProvider trait

/// （多模态，goal）：agent LlmMessage → provider Message 的统一
/// 转换。gateway 的 [`ProviderAdapter`] 与 CLI `agent` 命令的 adapter 共用
/// （统一定义，此前两处手写重复的转换收敛于此）。
///
/// 转换规则：`images` 为空 → 纯文本字符串形态（与历史请求逐字节一致，prompt
/// cache 前缀不破）；`images` 非空 → `MessageContent::Parts` 数组形态——文本
/// part 在前（非空时），每张图片产出 `[图片: <path>]` 标注 part + 图片 part
/// （Base64；`detail: None` 走服务端 auto，goal.2 锁定的线上形态）。
pub fn agent_message_to_provider(
    m: nemesis_agent::r#loop::LlmMessage,
) -> nemesis_providers::types::Message {
    use nemesis_providers::types::{ContentPart, ImageSource, MessageContent};

    let content = if m.images.is_empty() {
        MessageContent::Text(m.content)
    } else {
        let mut parts: Vec<ContentPart> = Vec::with_capacity(m.images.len() * 2 + 1);
        if !m.content.is_empty() {
            parts.push(ContentPart::Text { text: m.content });
        }
        for img in m.images {
            parts.push(ContentPart::Text {
                text: format!("[图片: {}]", img.path),
            });
            parts.push(ContentPart::Image {
                image: ImageSource::Base64 {
                    media_type: img.media_type,
                    data: img.data,
                },
                detail: None,
            });
        }
        MessageContent::Parts(parts)
    };

    nemesis_providers::types::Message {
        role: m.role,
        content,
        tool_calls: m
            .tool_calls
            .unwrap_or_default()
            .into_iter()
            .map(|tc| nemesis_providers::types::ToolCall {
                id: tc.id,
                call_type: Some("function".to_string()),
                function: Some(nemesis_providers::types::FunctionCall {
                    name: tc.name,
                    arguments: tc.arguments,
                }),
                name: None,
                arguments: None,
            })
            .collect(),
        tool_call_id: m.tool_call_id,
        timestamp: None,
        reasoning_content: m.reasoning_content,
        extra: HashMap::new(),
    }
}

/// Wraps a `nemesis_providers::LLMProvider` so it satisfies the agent's
/// `LlmProvider` trait.
///
/// Converts between provider and agent message/tool types and delegates
/// chat calls to the underlying HTTP provider.
pub struct ProviderAdapter {
    inner: Arc<dyn nemesis_providers::router::LLMProvider>,
    default_model: String,
    /// 降级注记槽（fallback 用户面标注）：chat / fallback_non_stream 每次
    /// Ok 都重写（last-call 覆盖，None=清）；trait 取件口
    /// [`LlmProvider::take_response_degradation`] 取件即清。盖章源 =
    /// FallbackProvider 备选级应答（extra `_served_by_fallback`）。
    degradation_slot: parking_lot::Mutex<Option<String>>,
}

impl ProviderAdapter {
    pub fn new(
        inner: Arc<dyn nemesis_providers::router::LLMProvider>,
        default_model: String,
    ) -> Self {
        Self {
            inner,
            default_model,
            degradation_slot: parking_lot::Mutex::new(None),
        }
    }
}

/// FallbackProvider 降级事实章取件：extra 内部键（盖章见 nemesis-providers
/// fallback_provider chat Ok 臂）取件即移除——extra 不携带内部键下行
/// （raw 日志 / 序列化面干净）。
const FALLBACK_STAMP_KEY: &str = "_served_by_fallback";

fn take_fallback_stamp(resp: &mut nemesis_providers::types::LLMResponse) -> Option<String> {
    resp.extra
        .remove(FALLBACK_STAMP_KEY)
        .and_then(|v| v.as_str().map(str::to_string))
}

/// FailoverError → loop 层 String 的单一映射源（chat /
/// chat_streamed 共用）。429 Retry-After 保真
/// ` (retry_after=Ns)` 后缀供 loop 层子串提取后取 max（上游要求 vs 本地
/// 阶梯），不引入跨 crate 依赖。
fn map_provider_error(e: &nemesis_providers::failover::FailoverError) -> String {
    match e {
        nemesis_providers::failover::FailoverError::RateLimit {
            retry_after: Some(secs),
            ..
        } => format!("{} (retry_after={}s)", e, secs),
        _ => format!("{}", e),
    }
}

/// agent 层 ChatOptions → provider 层（chat / chat_streamed 共用转换，
/// 单一权威定义——此前内联在 chat()）。
fn agent_options_to_provider(
    options: Option<nemesis_agent::types::ChatOptions>,
) -> nemesis_providers::types::ChatOptions {
    match options {
        Some(opts) => nemesis_providers::types::ChatOptions {
            temperature: opts.temperature.map(|t| t as f64),
            max_tokens: opts.max_tokens.map(|t| t as i64),
            top_p: opts.top_p.map(|p| p as f64),
            stop: opts.stop,
            reasoning_effort: opts.reasoning_effort.clone(), // tier passes through
            // per-request extra_body 仅 effort probe 消费（agent 层无此概念）。
            per_request_extra_body: None,
            extra: HashMap::new(),
        },
        None => nemesis_providers::types::ChatOptions {
            temperature: Some(0.7),
            max_tokens: Some(8192),
            top_p: None,
            stop: None,
            reasoning_effort: None,
            per_request_extra_body: None,
            extra: HashMap::new(),
        },
    }
}

/// agent 层 ToolDefinition → provider 层（同上共用转换）。
fn agent_tools_to_provider(
    tools: Vec<nemesis_agent::types::ToolDefinition>,
) -> Vec<nemesis_providers::types::ToolDefinition> {
    tools
        .into_iter()
        .map(|t| nemesis_providers::types::ToolDefinition {
            tool_type: t.tool_type,
            function: nemesis_providers::types::ToolFunctionDefinition {
                name: t.function.name,
                description: t.function.description,
                parameters: t.function.parameters,
            },
        })
        .collect()
}

/// provider LLMResponse → agent LlmResponse（同上共用映射；finished
/// 判定见函数内注记——工具调用在场恒未终答）。
fn provider_response_to_agent(
    resp: nemesis_providers::types::LLMResponse,
) -> nemesis_agent::r#loop::LlmResponse {
    use nemesis_agent::types::ToolCallInfo as AgentToolCallInfo;

    let tool_calls: Vec<AgentToolCallInfo> = resp
        .tool_calls
        .into_iter()
        .filter_map(|tc| {
            let func = tc.function?;
            Some(AgentToolCallInfo {
                id: tc.id,
                name: func.name,
                arguments: func.arguments,
            })
        })
        .collect();
    // finished 判定：工具调用在场 ⇒ 恒未终答（loop 侧必须 dispatch）。此前
    // `|| finish_reason == "stop"` 会被异常上游（stop 邮票 + tools 在场）静默
    // 丢掉工具调用——judge_final_answer 见 finished=true 直接当终答
    // （wal_crash 实证；与 chat() 共用同源语义）。
    let finished = tool_calls.is_empty();
    nemesis_agent::r#loop::LlmResponse {
        content: resp.content,
        tool_calls,
        finished,
        reasoning_content: resp.reasoning_content,
        // 归一化停止原因透传（主 loop 输出翻倍阶梯判定输入）。
        finish_reason: Some(resp.finish_reason),
        escalated_to: None,
        usage: resp
            .usage
            .map(|u| nemesis_agent::loop_executor::ObserverUsageInfo {
                prompt_tokens: u.prompt_tokens,
                completion_tokens: u.completion_tokens,
                total_tokens: u.total_tokens,
                cached_tokens: u.cached_tokens,
                cache_creation_tokens: u.cache_creation_tokens,
                cache_read_tokens: u.cache_read_tokens,
                reasoning_tokens: u.reasoning_tokens,
            }),
        raw_request_body: resp.raw_request_body,
        raw_response_body: resp.raw_response_body,
    }
}

#[async_trait::async_trait]
impl nemesis_agent::r#loop::LlmProvider for ProviderAdapter {
    /// 委托内层 provider（NullProvider → "null"，gateway heartbeat 降级判定）。
    fn name(&self) -> &str {
        self.inner.name()
    }

    /// 降级注记取件（fallback 用户面标注链路）：槽取件即清。
    fn take_response_degradation(&self) -> Option<String> {
        self.degradation_slot.lock().take()
    }

    async fn chat(
        &self,
        model: &str,
        messages: Vec<nemesis_agent::r#loop::LlmMessage>,
        options: Option<nemesis_agent::types::ChatOptions>,
        tools: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> std::result::Result<nemesis_agent::r#loop::LlmResponse, String> {
        let model_to_use = if model.is_empty() {
            &self.default_model
        } else {
            model
        };

        // 转换收敛到统一 helper（含多模态 images → Parts 分支）。
        let provider_messages: Vec<nemesis_providers::types::Message> = messages
            .into_iter()
            .map(agent_message_to_provider)
            .collect();
        let provider_options = agent_options_to_provider(options);
        let provider_tools = agent_tools_to_provider(tools);

        match self
            .inner
            .chat(
                &provider_messages,
                &provider_tools,
                model_to_use,
                &provider_options,
            )
            .await
        {
            Ok(mut resp) => {
                // 降级事实入槽（last-call 覆盖）：备选级应答时 FallbackProvider
                // 盖章，这里取件（章随取件从 extra 移除）再转 agent 形态。
                *self.degradation_slot.lock() = take_fallback_stamp(&mut resp);
                Ok(provider_response_to_agent(resp))
            }
            Err(e) => {
                warn!("[LlmBridge] LLM provider error: {}", e);
                Err(map_provider_error(&e))
            }
        }
    }

    /// 流式 lane 覆写。真实流式经 `inner.chat_stream`（SSE 逐块）→
    /// 增量同步回调 `on_delta` + 聚合成 [`LlmResponse`]（语义与 `chat` 一致：
    /// 同参同返回，finished 判定同源）。三个诚实回落：
    /// - 首块即 "not implemented"（trait 缺省实现）→ 该 provider 无流式
    ///   lane，静默回落 `inner.chat`（非流式），成功后合成一条全量增量；
    /// - 流中途 Err → 已聚合 partial 非空则包装 `StreamInterrupted`（
    ///   契约，对齐 collect_stream_response Err 臂：partial 随错误携带不
    ///   丢），空则 `map_provider_error` 原样上抛（429 保真）；
    /// - EOF 无 finish_reason（上游早断）→ 按 tool_calls 推导 finished，
    ///   不虚构终止原因。
    /// raw_request_body / raw_response_body 恒 None（流式路径不缓存原文——
    /// raw 日志模式在此类调用下显示缺省，诚实边界）。
    async fn chat_streamed(
        &self,
        model: &str,
        messages: Vec<nemesis_agent::r#loop::LlmMessage>,
        options: Option<nemesis_agent::types::ChatOptions>,
        tools: Vec<nemesis_agent::types::ToolDefinition>,
        on_delta: &(dyn Fn(String) + Send + Sync),
    ) -> std::result::Result<nemesis_agent::r#loop::LlmResponse, String> {
        // （2026-11-09） 无思考回调的消费方（provider_stream 缺省路径）
        // 走 no-op 思考回调，真实逻辑单点在 chat_streamed_with_reasoning。
        self.chat_streamed_with_reasoning(model, messages, options, tools, on_delta, &|_| {})
            .await
    }

    /// （2026-11-09） 带思考增量的真实现。fragment chunk 契约（lane 侧
    /// 放行：delta 空 + finish None + reasoning Some = 新增片段）在此消费——
    /// `on_reasoning_delta` 逐片段回调；终态 chunk（finish_reason Some）只进
    /// 聚合不进回调（全文覆盖兜底，回调面与终态面不重复）。
    async fn chat_streamed_with_reasoning(
        &self,
        model: &str,
        messages: Vec<nemesis_agent::r#loop::LlmMessage>,
        options: Option<nemesis_agent::types::ChatOptions>,
        tools: Vec<nemesis_agent::types::ToolDefinition>,
        on_delta: &(dyn Fn(String) + Send + Sync),
        on_reasoning_delta: &(dyn Fn(String) + Send + Sync),
    ) -> std::result::Result<nemesis_agent::r#loop::LlmResponse, String> {
        let model_to_use = if model.is_empty() {
            &self.default_model
        } else {
            model
        };
        let provider_messages: Vec<nemesis_providers::types::Message> = messages
            .into_iter()
            .map(agent_message_to_provider)
            .collect();
        let provider_options = agent_options_to_provider(options);
        let provider_tools = agent_tools_to_provider(tools);

        // wire 语义闸（根修）：provider 偏好非流式（显式
        // stream=no，或 auto 且 lane 缺省非流式——anthropic/openai 兼容）时
        // 静默回落 chat()。此前本 lane 无条件走 chat_stream 真流式，越权覆盖
        // 了 chat() 内部的 stream_mode 语义：流式路径 raw 请求/响应体恒 None
        // 且 usage 依赖上游 chunk 自带（多数兼容端点不带）→ 集群 usage 回传
        // 断粮（账本 0 行）+ raw 日志响应件缺失，观测 lane 不得改写 wire 语义。
        // 前端增量面由 fallback_non_stream 合成全量 delta，消费点无差别。
        if !self.inner.stream_preferred(model_to_use) {
            return self
                .fallback_non_stream(
                    &provider_messages,
                    &provider_tools,
                    model_to_use,
                    &provider_options,
                    on_delta,
                )
                .await;
        }

        let mut rx = self.inner.chat_stream(
            &provider_messages,
            &provider_tools,
            model_to_use,
            &provider_options,
        );

        // 显式 HRTB 重绑不再需要：回调取 owned String（见 trait 方法头），
        // async_trait 的生命周期展开不再制造 trait object 统一失败。

        // 首块探测（见方法头回落①）。
        let mut content = String::new();
        let mut last_tool_calls: Vec<nemesis_providers::types::ToolCall> = Vec::new();
        let mut usage: Option<nemesis_providers::types::UsageInfo> = None;
        let mut reasoning_content: Option<String> = None;
        let mut finish_reason: Option<String> = None;
        let first = match rx.recv().await {
            None => {
                // 空流（发送端即断）：与"流不支持"同判——回落非流式。
                tracing::debug!(
                    "[LlmBridge] stream closed before first chunk, falling back to non-stream"
                );
                return self
                    .fallback_non_stream(
                        &provider_messages,
                        &provider_tools,
                        model_to_use,
                        &provider_options,
                        on_delta,
                    )
                    .await;
            }
            Some(item) => item,
        };
        if let Err(e) = &first {
            if nemesis_providers::router::is_stream_unsupported(e) {
                return self
                    .fallback_non_stream(
                        &provider_messages,
                        &provider_tools,
                        model_to_use,
                        &provider_options,
                        on_delta,
                    )
                    .await;
            }
            warn!("[LlmBridge] LLM stream error: {}", e);
            return Err(map_provider_error(e));
        }
        let mut chunk = first.ok();
        loop {
            if let Some(c) = chunk.take() {
                if !c.delta.is_empty() {
                    on_delta(c.delta.clone());
                    content.push_str(&c.delta);
                }
                if !c.tool_calls.is_empty() {
                    last_tool_calls = c.tool_calls;
                }
                if c.usage.is_some() {
                    usage = c.usage;
                }
                if c.reasoning_content.is_some() {
                    // fragment chunk（delta 空 + finish None）→ 增量回调；
                    // 终态 chunk 只进聚合（全文覆盖兜底，回调面不重复）。
                    if c.delta.is_empty() && c.finish_reason.is_none() {
                        on_reasoning_delta(c.reasoning_content.clone().unwrap_or_default());
                    }
                    reasoning_content = c.reasoning_content;
                }
                // 终态块的归一化停止原因（输出翻倍阶梯判定输入）。
                if c.finish_reason.is_some() {
                    finish_reason = c.finish_reason;
                }
            }
            match rx.recv().await {
                Some(Ok(next)) => chunk = Some(next),
                Some(Err(e)) => {
                    // 终态唯一性契约（BUG-20261120-003，与
                    // collect_stream_response Err 臂同款）：finish_reason 已
                    // 聚合后再到的 Err 是终态后传输噪音（http lane SSE 读
                    // 错误/deadline 臂在 finish_emitted 后仍可发射）——wire
                    // 语义下响应已完成，改写 StreamInterrupted 会触发拼接
                    // 续写把完整回复当半截去续写。break 走正常收尾（Ok）。
                    if finish_reason.is_some() {
                        tracing::debug!(
                            "[LlmBridge] ignoring post-terminal stream error — finish_reason already aggregated: {}",
                            e
                        );
                        break;
                    }
                    // 契约对齐（stream_util::collect_stream_response Err 臂
                    // 同款语义）：流中断但已聚合非空部分内容/工具调用 → 包装
                    // StreamInterrupted（partial 随错误 Display 携带不丢——
                    // recovery 按 "stream interrupted from provider" 前缀短路进
                    // transient 重试环，重试=全新请求 partial 不回灌；重试耗尽
                    // 终局通知保留全文）。空 → lane 原错误原样上抛（诚实分类
                    // 不吞）。⚠ 本聚合循环是 chat_streamed 自带的（不走
                    // provider.chat 内部的 collect_stream_response），漏接即
                    // partial 丢弃—— agent-bench stream_break 终局臂实证
                    if content.trim().is_empty() && last_tool_calls.is_empty() {
                        warn!("[LlmBridge] LLM stream error: {}", e);
                        return Err(map_provider_error(&e));
                    }
                    // LLM-ERR-B（2026-11-17 治本批，与 collect_stream_response
                    // 同款透传）：确定性应用层错误（限流/认证/计费）是上游对
                    // 本次请求的明确拒绝——partial 是被拒请求的半成品不是可续
                    // 写成果，**透传不包 StreamInterrupted**。包装会把分类拍扁
                    // 进 reason 文本（Display 前缀短路恒判 Timeout → 限流信号
                    // 被当传输抖动零退避立即重试，429 风暴）且触发拼接续写
                    // 把半截文本缝进重试后的完整回复（缝合怪终答，基线实测）。
                    // Forbidden（BUG-20261123-012）同门透传：403 重放必然再拒，
                    // 包装 = 前缀短路判 Timeout 可重试 → 被拒请求循环重放
                    // （凭据卡风暴同族形态）。
                    if matches!(
                        e,
                        nemesis_providers::failover::FailoverError::RateLimit { .. }
                            | nemesis_providers::failover::FailoverError::Auth { .. }
                            | nemesis_providers::failover::FailoverError::Forbidden { .. }
                            | nemesis_providers::failover::FailoverError::Billing { .. }
                    ) {
                        warn!(
                            "[LlmBridge] LLM stream definitive error, passing through: {}",
                            e
                        );
                        return Err(map_provider_error(&e));
                    }
                    let chars = content.chars().count();
                    let wrapped = nemesis_providers::failover::FailoverError::StreamInterrupted {
                        provider: self.inner.name().to_string(),
                        model: model_to_use.to_string(),
                        reason: e.to_string(),
                        partial_content: content,
                        has_partial_tool_calls: !last_tool_calls.is_empty(),
                    };
                    warn!(
                        "[LlmBridge] LLM stream interrupted with partial content ({} chars): provider={} model={}",
                        chars,
                        self.inner.name(),
                        model_to_use
                    );
                    return Err(map_provider_error(&wrapped));
                }
                None => break,
            }
        }

        // BUG-20261106-007 同族：文本形态工具调用修复与非流式同一出口语义。
        // fallback_non_stream 走 inner.chat()（http / anthropic lane 出口已含
        // 修复；codex lane 出口无——Responses API 结构化 output items 面，文本
        // 发射不属该 lane 的已知模型形态）；真流式聚合分支此前漏接——stream=yes
        // 模型在 agent loop 流式主路径下，正文里的文本形态工具调用静默降级成
        // 纯文本轮。仅恢复成功才回写 finish_reason（None 语义不变）。
        let mut finish_for_repair = finish_reason.clone().unwrap_or_default();
        if nemesis_providers::http_provider::repair_text_tool_calls(
            self.inner.name(),
            model_to_use,
            &content,
            &mut last_tool_calls,
            &mut finish_for_repair,
            &provider_tools,
        ) {
            finish_reason = Some(finish_for_repair);
        }

        let tool_calls: Vec<nemesis_agent::types::ToolCallInfo> = last_tool_calls
            .into_iter()
            .filter_map(|tc| {
                let func = tc.function?;
                Some(nemesis_agent::types::ToolCallInfo {
                    id: tc.id,
                    name: func.name,
                    arguments: func.arguments,
                })
            })
            .collect();
        // finished 与 provider_response_to_agent 同源：工具调用在场恒未终答
        // （"stop" 邮票 + tools 在场 = 异常上游，不丢工具调用，
        // wal_crash 实证）。
        let finished = tool_calls.is_empty();
        Ok(nemesis_agent::r#loop::LlmResponse {
            content,
            tool_calls,
            finished,
            reasoning_content,
            // 归一化停止原因透传；EOF 无 finish_reason（上游早断）=
            // None（不虚构终止原因，阶梯判定按缺省走）。
            finish_reason,
            escalated_to: None,
            usage: usage.map(|u| nemesis_agent::loop_executor::ObserverUsageInfo {
                prompt_tokens: u.prompt_tokens,
                completion_tokens: u.completion_tokens,
                total_tokens: u.total_tokens,
                cached_tokens: u.cached_tokens,
                cache_creation_tokens: u.cache_creation_tokens,
                cache_read_tokens: u.cache_read_tokens,
                reasoning_tokens: u.reasoning_tokens,
            }),
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

impl ProviderAdapter {
    /// chat_streamed 的非流式回落（provider 无流式 lane / 空流）。
    /// 复用已转换的 provider 侧入参（不重复拷贝 agent 层 messages）；成功后
    /// 合成一条全量增量（loop 侧 StreamingLlmProvider 约定——非流式 provider
    /// 也产生一次完整「流」）。
    async fn fallback_non_stream(
        &self,
        provider_messages: &[nemesis_providers::types::Message],
        provider_tools: &[nemesis_providers::types::ToolDefinition],
        model_to_use: &str,
        provider_options: &nemesis_providers::types::ChatOptions,
        on_delta: &(dyn Fn(String) + Send + Sync),
    ) -> std::result::Result<nemesis_agent::r#loop::LlmResponse, String> {
        match self
            .inner
            .chat(
                provider_messages,
                provider_tools,
                model_to_use,
                provider_options,
            )
            .await
        {
            Ok(mut resp) => {
                // 与 chat() 同款降级事实入槽（last-call 覆盖）——流式 lane
                // 的非流式回落也过这里（FallbackProvider 无流式 lane →
                // 首块即 not implemented → 本路径全链轮转）。
                *self.degradation_slot.lock() = take_fallback_stamp(&mut resp);
                let mapped = provider_response_to_agent(resp);
                if !mapped.content.is_empty() {
                    on_delta(mapped.content.clone());
                }
                Ok(mapped)
            }
            Err(e) => {
                warn!("[LlmBridge] LLM provider error: {}", e);
                Err(map_provider_error(&e))
            }
        }
    }
}

// ForgeProviderBridge — providers → forge LLMCaller trait (async)

/// Async LLM provider adapter for Forge's Reflector + Pipeline.
///
/// Implements `LLMCaller` trait by delegating to the shared LLM provider.
#[cfg(feature = "forge")]
pub struct ForgeProviderBridge {
    provider: Arc<dyn nemesis_providers::router::LLMProvider>,
    model: String,
    /// S8（2026-11-06 B29/B30 设计 §4）：aux 账本归因——Forge 评审/反思成
    /// 功调用落 RequestLog（`provider_type="forge_review"`）。`None` =
    /// 不落账（测试/探针形态）。
    data_store: Option<Arc<nemesis_data::DataStore>>,
}

#[cfg(feature = "forge")]
impl ForgeProviderBridge {
    pub fn new(provider: Arc<dyn nemesis_providers::router::LLMProvider>, model: String) -> Self {
        Self {
            provider,
            model,
            data_store: None,
        }
    }

    /// S8：挂账本（生产接线：gateway 装配点 shared.data_store + forge
    /// handler 经 resolve_judge_caller 链穿线）。
    pub fn with_data_store(mut self, ds: Option<Arc<nemesis_data::DataStore>>) -> Self {
        self.data_store = ds;
        self
    }
}

/// forge 杂务链 max_tokens 归一（BUG-20261227-075）：caller 侧
/// `budget_tokens` 是 u32 配置（`forge.learn.budget_tokens` /
/// `forge.llm_budget_tokens` 等），显式写 0 会经 `Some(0 as i64)` 原样
/// 下行 → wire `max_tokens: 0`（anthropic lane `unwrap_or(4096)` 只兜
/// None，Some(0) 照发）→ 端点 400（max_tokens ≥ 1），learn/评审/草稿/
/// judge 链全断。归一对齐全仓 max_tokens resolver 家族惯例
/// （`resolve_max_output_tokens` / `resolve_agents_default_max_tokens` /
/// env overlay 均 `.filter(|v| *v > 0)`；plugin wasm 桥同值显式
/// `max_tokens == 0 → Err`）：≤0 = 未设 → None → provider lane 默认
/// （anthropic 4096 / openai-compat 缺省不透传）。本桥是 forge
/// `LLMCaller` 单一漏斗体——learn dialogue / skill gate / reflector /
/// judge / profile 全经此，未来入口自动继承。
#[cfg(feature = "forge")]
fn normalize_caller_max_tokens(max_tokens: Option<i64>) -> Option<i64> {
    max_tokens.filter(|t| *t > 0)
}

#[cfg(feature = "forge")]
#[async_trait::async_trait]
impl nemesis_forge::reflector_llm::LLMCaller for ForgeProviderBridge {
    async fn chat(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        max_tokens: Option<i64>,
    ) -> std::result::Result<String, String> {
        let messages = vec![
            nemesis_providers::types::Message {
                role: "system".to_string(),
                content: system_prompt.to_string().into(),
                tool_calls: vec![],
                tool_call_id: None,
                timestamp: None,
                reasoning_content: None,
                extra: HashMap::new(),
            },
            nemesis_providers::types::Message {
                role: "user".to_string(),
                content: user_prompt.to_string().into(),
                tool_calls: vec![],
                tool_call_id: None,
                timestamp: None,
                reasoning_content: None,
                extra: HashMap::new(),
            },
        ];

        let options = nemesis_providers::types::ChatOptions {
            temperature: Some(0.7),
            // BUG-20261227-075：≤0 归一 None（漏斗体单点，见
            // normalize_caller_max_tokens 文档）。
            max_tokens: normalize_caller_max_tokens(max_tokens),
            top_p: None,
            stop: None,
            // 显式禁思考（aux 杂务三层治理）：forge 草稿/评审/
            // 修复/语义反思都是杂务短输出，思考 token 计入 max_tokens 只会
            // 烧穿预算（真机 mt=500 间歇烧穿实证）。anthropic lane 映射为
            // thinking:{type:"disabled"}；openai-compat lane 过滤不透传。
            reasoning_effort: Some("off".to_string()),
            per_request_extra_body: None,
            extra: HashMap::new(),
        };

        // 杂务旁路护栏（nemesis_agent::loop::bypass_llm，重试落账版）：墙钟
        // 超时 + 空输出校验 + 空输出/瞬态失败同窗口重试一次——Forge 评审/
        // 反思/草稿是千 token 级短输出，挂死连接不拖住后台学习循环；空文本
        // 不再当成功结果透传（下游本就把空串当无效），采样抖动由重试兜底。
        // S8：成功路径落 aux 账本行（usage 字段 providers/agent 两侧同名
        // 直搬，不丢维度）。
        let ledger = nemesis_agent::r#loop::AuxLedger {
            aux_kind: "forge_review",
            model: &self.model,
            session_key: None,
            data_store: self.data_store.as_ref(),
        };
        let model = self.model.clone();
        let provider = self.provider.clone();
        nemesis_agent::r#loop::guarded_llm_call_retrying_ledgered(
            "forge-llm",
            nemesis_agent::r#loop::AUX_FORGE_TIMEOUT,
            ledger,
            move || {
                let messages = messages.clone();
                let options = options.clone();
                let provider = provider.clone();
                let model = model.clone();
                async move {
                    provider
                        .chat(&messages, &[], &model, &options)
                        .await
                        .map_err(|e| format!("{:?}", e))
                        .map(|r| nemesis_agent::r#loop::AuxOutcome {
                            content: r.content,
                            usage: r.usage.map(|u| {
                                nemesis_agent::loop_executor::ObserverUsageInfo {
                                    prompt_tokens: u.prompt_tokens,
                                    completion_tokens: u.completion_tokens,
                                    total_tokens: u.total_tokens,
                                    cached_tokens: u.cached_tokens,
                                    cache_creation_tokens: u.cache_creation_tokens,
                                    cache_read_tokens: u.cache_read_tokens,
                                    reasoning_tokens: u.reasoning_tokens,
                                }
                            }),
                        })
                }
            },
        )
        .await
    }
}

#[cfg(test)]
mod llm_bridge_tests;
