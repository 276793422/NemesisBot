//! SSE chat streaming endpoint.
//!
//! Provides `/api/chat/stream` — a Server-Sent Events endpoint that streams
//! LLM response chunks directly to HTTP clients. This is useful for:
//! - Web UI chat with real-time token streaming
//! - API consumers that prefer SSE over WebSocket
//! - Future long-running data fetching from nemesisbot
//!
//! Unlike the WebSocket channel (which goes through the full AgentLoop with
//! tools, memory, etc.), this endpoint does a direct LLM call and streams
//! the response. For full agent capabilities, use the WebSocket channel.

use crate::api_handlers::AppState;
use crate::proxy_keys::{ProxyCaller, proxy_lane_session_key};
use crate::proxy_usage::{
    ProxyUsageRecord, UsageTailOutcome, proxy_execution_model, receive_terminal_with_usage_tail,
    record_proxy_usage,
};
use axum::Json;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use futures::stream::Stream;
use nemesis_providers::types::{ChatOptions, Message};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Instant;

// Request / Response types

/// Request body for `/api/chat/stream`.
#[derive(Debug, serde::Deserialize)]
pub struct ChatStreamRequest {
    /// Conversation messages (role + content).
    pub messages: Vec<MessageEntry>,
    /// Model name (optional — uses provider default if empty).
    #[serde(default)]
    pub model: String,
    /// Temperature (optional).
    pub temperature: Option<f64>,
    /// Max tokens (optional).
    pub max_tokens: Option<i64>,
}

/// A single message in the chat stream request.
#[derive(Debug, serde::Deserialize)]
pub struct MessageEntry {
    pub role: String,
    pub content: String,
}

/// A chunk emitted as an SSE event.
#[derive(Debug, serde::Serialize)]
pub struct ChatStreamEvent {
    /// Incremental text content.
    pub delta: String,
    /// Finish reason (present only on the final chunk).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// Token usage (present only on the final chunk).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

/// Token usage info in SSE events.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Usage {
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub total_tokens: i64,
}

// Handler

/// `POST /api/chat/stream` — SSE streaming chat endpoint.
///
/// Accepts a JSON body with messages and streams LLM response chunks
/// as SSE events. The stream ends with a `[DONE]` event.
pub(crate) async fn handle_chat_stream(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    caller: Option<axum::Extension<ProxyCaller>>,
    Json(req): Json<ChatStreamRequest>,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let provider = state.streaming_provider.clone();
    // 记账身份 + 执行模型（调用方点名优先，空 = 活跃模型/默认槽文本；
    // 与 bare lane 同语义——账本 model 记真实执行模型）。发请求仍用
    // `model` 原值（空名 = default-following 槽路由），不受影响。
    let started = Instant::now();
    let execution_model = proxy_execution_model(&state, Some(req.model.as_str()));
    let model = if req.model.is_empty() {
        "".to_string()
    } else {
        req.model
    };
    // 记账身份：带代理 caller 时 session_key 插 caller 段
    // `proxy:{caller}:chat-stream:...`（使用统计页按调用方分行）；
    // 共享 token 老形态不变。
    let proxy_ids = uuid::Uuid::new_v4().simple();
    let proxy_session_key = proxy_lane_session_key(caller.as_deref(), "chat-stream", proxy_ids);
    let proxy_trace_id = format!("chat-stream-proxy-{proxy_ids}");
    // async_stream 块 'static，借不了 state——clone 进块。
    let ds_block = state.data_store.clone();
    let estop_block = state.estop.clone();
    let shutdown_token = state.event_hub.shutdown_token();
    let em_block = execution_model.clone();
    let sk_block = proxy_session_key.clone();
    let tid_block = proxy_trace_id.clone();

    let messages: Vec<Message> = req
        .messages
        .into_iter()
        .map(|m| Message {
            role: m.role,
            content: m.content.into(),
            tool_calls: vec![],
            tool_call_id: None,
            timestamp: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
        })
        .collect();

    let options = ChatOptions {
        temperature: req.temperature,
        max_tokens: req.max_tokens,
        ..Default::default()
    };

    let stream = async_stream::stream! {
        if shutdown_token.is_cancelled() {
            yield Ok(SseEvent::default()
                .event("error")
                .data(r#"{"error":"server shutting down"}"#));
            yield Ok(SseEvent::default().event("done").data("[DONE]"));
            return;
        }
        // BUG-20261128-016：急停冻结裸 LLM 代理 lane——openai_compat 同款
        // 纪律：急停时不让请求进 provider 烧 token。闸在 provider 检查
        // 之前（急停语义优先于任何配置状态）；error + done 双事件收尾
        // 对齐流式契约（done 缺席客户端会挂在等终态）。
        if estop_block.as_ref().is_some_and(|e| e.is_engaged()) {
            yield Ok(SseEvent::default()
                .event("error")
                .data(r#"{"error":"急停（estop）已触发：agent 活动已冻结，释放急停后恢复"}"#));
            yield Ok(SseEvent::default().event("done").data("[DONE]"));
            return;
        }
        let Some(provider) = provider else {
            // BUG-20261201-133：error + done 双事件收尾（本文件流式契约——
            // estop 臂同款、文件头「The stream ends with a [DONE] event」同
            // 源）；此前裸 return 无 done，按 OpenAI 惯例把 EOF-无-[DONE]
            // 视为断流的客户端会重试/挂等终态。
            yield Ok(SseEvent::default()
                .event("error")
                .data(r#"{"error":"No streaming provider configured"}"#));
            yield Ok(SseEvent::default().event("done").data("[DONE]"));
            return;
        };

        let mut rx = provider.chat_stream(&messages, &[], &model, &options);

        // 已转发增量的自累积——error 帧据此携带
        // retained_partial，客户端已收到的 chunk 不因错误作废（SSE 追加
        // 语义下错误帧在 chunk 之后追加，累积值 = 可恢复的半截文本）。
        let mut forwarded = String::new();

        loop {
            let result = tokio::select! {
                biased;
                _ = shutdown_token.cancelled() => {
                    tracing::debug!("[SseChat] Stream closing on server shutdown");
                    yield Ok(SseEvent::default()
                        .event("error")
                        .data(r#"{"error":"server shutting down"}"#));
                    yield Ok(SseEvent::default().event("done").data("[DONE]"));
                    return;
                }
                item = rx.recv() => match item {
                    Some(res) => res,
                    None => break,
                }
            };
            match result {
                Ok(chunk) => {
                    let is_done = chunk.finish_reason.is_some();
                    forwarded.push_str(&chunk.delta);

                    // 终帧先持有：宽限接收 usage 尾帧后再记账/投递
                    //（BUG-20261208-051）；停机令牌触发则回循环顶的
                    // biased 停机臂收口。
                    let chunk = if is_done {
                        match receive_terminal_with_usage_tail(&mut rx, chunk, &shutdown_token)
                            .await
                        {
                            UsageTailOutcome::Terminal(c) => c,
                            UsageTailOutcome::Shutdown => continue,
                        }
                    } else {
                        chunk
                    };

                    // 终帧记账（usage 取 providers UsageInfo 原值——下方
                    // map 会 move 掉 cache 字段）。
                    if is_done {
                        record_proxy_usage(
                            ds_block.as_deref(),
                            ProxyUsageRecord {
                                execution_model: &em_block,
                                usage: chunk.usage.as_ref(),
                                latency_ms: started.elapsed().as_millis() as u64,
                                is_streaming: true,
                                status_code: 200,
                                error_message: None,
                                session_key: sk_block.clone(),
                                trace_id: tid_block.clone(),
                            },
                        );
                    }

                    let event = ChatStreamEvent {
                        delta: chunk.delta,
                        finish_reason: chunk.finish_reason,
                        usage: chunk.usage.map(|u| Usage {
                            prompt_tokens: u.prompt_tokens,
                            completion_tokens: u.completion_tokens,
                            total_tokens: u.total_tokens,
                        }),
                    };

                    let data = serde_json::to_string(&event).unwrap_or_default();
                    yield Ok(SseEvent::default().event("chunk").data(data));

                    if is_done {
                        yield Ok(SseEvent::default().event("done").data("[DONE]"));
                        return;
                    }
                }
                // BUG-20261221-039：流式不被该 provider 支持（trait 缺省首帧
                // Err——codex/CLI 型 lane 无 chat_stream 覆写）且零已转发增量
                // 时，回落非流式 chat() 合成 SSE，不把本地能力缺口伪装成上游
                // 故障（请求从未出网却对客户端报 error）。与 llm_bridge /
                // openai_compat 两条既有回落链路同判同源（is_stream_unsupported）
                // ——三条裸代理链路行为对齐。严格 forwarded.is_empty() 闸：
                // 已转发任何字节绝不回落（合成全量会与已收 chunk 重复）。
                Err(e) if forwarded.is_empty()
                    && nemesis_providers::router::is_stream_unsupported(&e) =>
                {
                    tracing::info!(
                        "[SseChat] streaming unsupported by provider, falling back to non-stream"
                    );
                    match provider.chat(&messages, &[], &model, &options).await {
                        Ok(resp) => {
                            record_proxy_usage(
                                ds_block.as_deref(),
                                ProxyUsageRecord {
                                    execution_model: &em_block,
                                    usage: resp.usage.as_ref(),
                                    latency_ms: started.elapsed().as_millis() as u64,
                                    // 请求形态是流式（回落是合成流的实现细节，
                                    // openai_compat 回落同口径）。
                                    is_streaming: true,
                                    status_code: 200,
                                    error_message: None,
                                    session_key: sk_block.clone(),
                                    trace_id: tid_block.clone(),
                                },
                            );
                            // 终帧无条件发（空 delta 也携带 finish_reason/usage
                            // ——与流式路径终帧行为一致）。
                            let event = ChatStreamEvent {
                                delta: resp.content,
                                finish_reason: Some(resp.finish_reason),
                                usage: resp.usage.map(|u| Usage {
                                    prompt_tokens: u.prompt_tokens,
                                    completion_tokens: u.completion_tokens,
                                    total_tokens: u.total_tokens,
                                }),
                            };
                            let data = serde_json::to_string(&event).unwrap_or_default();
                            yield Ok(SseEvent::default().event("chunk").data(data));
                            yield Ok(SseEvent::default().event("done").data("[DONE]"));
                            return;
                        }
                        Err(e2) => {
                            // 回落本身失败：诚实报非流式调用的根因
                            // （openai_compat 回落失败同口径——不回卷成
                            // 原始「not implemented」形态）。
                            let err_msg = e2.to_string();
                            record_proxy_usage(
                                ds_block.as_deref(),
                                ProxyUsageRecord {
                                    execution_model: &em_block,
                                    usage: None,
                                    latency_ms: started.elapsed().as_millis() as u64,
                                    is_streaming: true,
                                    status_code: 500,
                                    error_message: Some(&err_msg),
                                    session_key: sk_block.clone(),
                                    trace_id: tid_block.clone(),
                                },
                            );
                            yield Ok(SseEvent::default()
                                .event("error")
                                .data(serde_json::json!({ "error": err_msg }).to_string()));
                            yield Ok(SseEvent::default().event("done").data("[DONE]"));
                            return;
                        }
                    }
                }
                Err(e) => {
                    // error 帧携带 retained_partial（仅累积非空白时
                    // 出现——空白增量无恢复价值，与 stream_util 判空口径
                    // 一致）；无累积维持纯 {"error": …} 旧形态（兼容）。
                    let err_msg = e.to_string();
                    record_proxy_usage(
                        ds_block.as_deref(),
                        ProxyUsageRecord {
                            execution_model: &em_block,
                            usage: None,
                            latency_ms: started.elapsed().as_millis() as u64,
                            is_streaming: true,
                            status_code: 500,
                            error_message: Some(&err_msg),
                            session_key: sk_block.clone(),
                            trace_id: tid_block.clone(),
                        },
                    );
                    let mut error_json = serde_json::json!({ "error": err_msg });
                    if !forwarded.trim().is_empty() {
                        error_json["retained_partial"] =
                            serde_json::Value::String(forwarded.clone());
                    }
                    yield Ok(SseEvent::default()
                        .event("error")
                        .data(error_json.to_string()));
                    // BUG-20261201-133：error 后仍发 done 终态（estop 臂同款
                    // 契约——错误帧之后流必须以 [DONE] 收口，客户端拿到
                    // retained_partial 恢复半截文本后有序终结，不挂等终态、
                    // 不按 OpenAI 惯例把 EOF-无-[DONE] 当断流重试烧 token）。
                    yield Ok(SseEvent::default().event("done").data("[DONE]"));
                    return;
                }
            }
        }

        // Stream ended without [DONE] — send it anyway. 无终态 = 上游断流
        // 或 client 已断（后者 stream 被 drop 记不到账，v1 诚实边界）——
        // 记一笔 500 空 token 错误账，请求事件不消失。
        record_proxy_usage(
            ds_block.as_deref(),
            ProxyUsageRecord {
                execution_model: &em_block,
                usage: None,
                latency_ms: started.elapsed().as_millis() as u64,
                is_streaming: true,
                status_code: 500,
                error_message: Some("upstream stream ended without a terminal chunk"),
                session_key: sk_block,
                trace_id: tid_block,
            },
        );
        yield Ok(SseEvent::default().event("done").data("[DONE]"));
    };

    Sse::new(stream).keep_alive(KeepAlive::default())
}

// Tests

#[cfg(test)]
mod tests;

// (, quality-hardening goal 冲刺 web): explicit-model
// passthrough arm + unterminated backend stream still gets handler done event.
#[cfg(test)]
mod s10b_tests;
