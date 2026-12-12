//! webchat 进程内 Provider（M1.5）：`protocol = "webchat"` 模型条目的
//! 执行体。gateway 装配期经 lane hook（`nemesis-providers::lane_hook`）
//! 注入构造闭包——本文件是闭包的产物，工厂解析不经此（依赖倒挂闭合点）。
//!
//! 语义对齐独立网关 lane（同一 Engine、同一拍平、同一错误分诊）：
//! - 模型名解析 / 变体路由 = `Engine::resolve_site_variant`（与独立网关
//!   assemble 路由表同源）；
//! - 拍平 = `nemesis_webchat::flatten::flatten_messages`（单一真相源，
//!   max_chars 取适配器 input.max_chars）；
//! - 错误映射 = `FailoverError::from_status` 为基线（HTTP lane 唯一转
//!   换点——400 族 Format / 403 Forbidden / 503 Overloaded / 504 Timeout
//!   语义与 HTTP wire 逐字节一致），**唯一特例 Upstream(502) → Unknown
//!   终态不重试**（见 map_err 文档：webchat 的 502 是确定性驱动失败，
//!   retry=重跑注入+发送，站点重复发送风险；Overloaded 槽还会吞原因）。
//! - usage 恒 None（网页无 token 计量，诚实不编造——依赖 token 计量的
//!   功能对本 lane 不生效）；
//! - tools 忽略（网页无 function calling）；
//! - finish_reason 恒 "stop"，中断语义走 INTERRUPT_NOTE（独立网关同款）。
//!
//! 取消边界（M1.5 诚实声明）：chat_stream 不接外部取消通道——estop 对
//! 本 lane 的冻结发生在 dispatch 瀑布层（provider 调用根本不会发起），
//! 已在途的 turn 跑完即弃（receiver drop 后增量帧 send 失败静默弃）。

use std::collections::HashMap;
use std::sync::Arc;

use nemesis_providers::failover::FailoverError;
use nemesis_providers::http_provider::StreamChunk;
use nemesis_providers::router::LLMProvider;
use nemesis_providers::types::{ChatOptions, LLMResponse, Message, ToolDefinition};
use nemesis_webchat::WebChatError;
use nemesis_webchat::engine::Engine;
use nemesis_webchat::error::ErrorKind;
use nemesis_webchat::flatten::{self, FlatMessage};
use nemesis_webchat::openai;

pub struct WebChatProvider {
    engine: Arc<Engine>,
    default_model: String,
}

impl WebChatProvider {
    pub fn new(engine: Arc<Engine>, default_model: String) -> Self {
        Self {
            engine,
            default_model,
        }
    }
}

/// providers `Message` → 拍平输入（role + 纯文本投影；Parts 连接文本部分
/// ——webchat 网页输入框只接受文本，图片 part 在 vision 层已被剥）。
fn to_flat(messages: &[Message]) -> Vec<FlatMessage> {
    messages
        .iter()
        .map(|m| FlatMessage {
            role: m.role.clone(),
            text: m.content_str(),
        })
        .collect()
}

/// WebChatError → FailoverError。基线走 `from_status`（状态码分诊 + 文本
/// 截断语义与 HTTP lane 逐字节一致），**唯一特例 Upstream(502)**：
///
/// webchat 的 502 是确定性驱动失败（导航失败/求值异常/tab 丢失——reason
/// 文本即现场），不是 HTTP 语义的「上游过载」。此前经 from_status 落
/// `Overloaded`（is_retriable=true + message 槽丢弃）→ agent loop 按
/// rate-limit 词表连发重试，而 webchat turn 非幂等（重试=重跑注入+发送，
/// 站点重复发送风险），用户侧看到「持续过载」且原因被吞——双缺陷根修
/// （2026-12-11 实测批）。Unknown 的 message 不带 "connect error" 前缀
/// → is_retriable=false，原因直达用户。
///
/// Busy(503)/HandlerTimeout(504) 保留 from_status 原判：排队满/等待超预
/// 算确属瞬时（引擎在这两类不产生站点副作用），可重试语义成立。
fn map_err(e: &WebChatError, model: &str) -> FailoverError {
    if e.kind == ErrorKind::Upstream {
        // Unknown 投影上限 200 字符（与 from_status Unknown 臂同标）：
        // 前缀压短，reason 截 160 保余量。
        let reason: String = e.message.chars().take(160).collect();
        return FailoverError::Unknown {
            provider: "webchat".to_string(),
            message: format!("webchat 驱动失败（{model}）: {reason}"),
        };
    }
    FailoverError::from_status("webchat", model, e.kind.status(), &e.message, None)
}

/// 空模型名回落 default_model（调用方契约：显式名优先）。
fn effective_model<'a>(provider: &'a WebChatProvider, model: &'a str) -> &'a str {
    if model.is_empty() {
        &provider.default_model
    } else {
        model
    }
}

/// 解析 + 拍平（chat / chat_stream 两路共用）。
async fn resolve_prompt(
    engine: &Engine,
    model: &str,
    flat: &[FlatMessage],
) -> Result<(String, String, String), FailoverError> {
    let (site, variant) = engine
        .resolve_site_variant(model)
        .map_err(|e| map_err(&e, model))?;
    let max_chars = engine
        .adapter(&site)
        .map(|s| s.input.max_chars)
        // resolve 已验证站点在册——防御臂兜底值。
        .unwrap_or(200_000);
    let prompt = flatten::flatten_messages(flat, max_chars).map_err(|e| {
        FailoverError::from_status("webchat", model, 400, &format!("拍平失败: {e}"), None)
    })?;
    Ok((site, variant, prompt))
}

fn response(content: String) -> LLMResponse {
    LLMResponse {
        content,
        tool_calls: Vec::new(),
        finish_reason: "stop".to_string(),
        usage: None,
        reasoning_content: None,
        extra: HashMap::new(),
        raw_request_body: None,
        raw_response_body: None,
    }
}

#[async_trait::async_trait]
impl LLMProvider for WebChatProvider {
    async fn chat(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
        model: &str,
        _options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        let model = effective_model(self, model);
        let flat = to_flat(messages);
        let (site, variant, prompt) = resolve_prompt(&self.engine, model, &flat).await?;
        let output = self
            .engine
            .run_turn(&site, &variant, &prompt, &mut |_: &str| {}, &(|| false))
            .await
            .map_err(|e| map_err(&e, model))?;
        let mut content = output.content;
        if output.interrupted {
            content.push_str(openai::INTERRUPT_NOTE);
        }
        Ok(response(content))
    }

    fn chat_stream(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
        model: &str,
        _options: &ChatOptions,
    ) -> tokio::sync::mpsc::Receiver<Result<StreamChunk, FailoverError>> {
        let model = effective_model(self, model).to_string();
        let flat = to_flat(messages);
        let engine = self.engine.clone();
        let (tx, rx) = tokio::sync::mpsc::channel(64);
        // on_delta 是同步 FnMut——经非有界内桥转正（外层任务 await 转发，
        // 保序 + 有界背压）。
        let (delta_tx, mut delta_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            let (site, variant, prompt) = match resolve_prompt(&engine, &model, &flat).await {
                Ok(x) => x,
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    return;
                }
            };
            let inner = {
                let engine = engine.clone();
                let delta_tx = delta_tx.clone();
                tokio::spawn(async move {
                    engine
                        .run_turn(
                            &site,
                            &variant,
                            &prompt,
                            &mut |d: &str| {
                                let _ = delta_tx.send(d.to_string());
                            },
                            &(|| false),
                        )
                        .await
                })
            };
            drop(delta_tx);
            while let Some(d) = delta_rx.recv().await {
                if tx
                    .send(Ok(StreamChunk {
                        delta: d,
                        ..Default::default()
                    }))
                    .await
                    .is_err()
                {
                    // 消费者离场：turn 继续跑完即弃（estop 语义见模块头）。
                }
            }
            match inner.await {
                Ok(Ok(output)) => {
                    if output.interrupted
                        && tx
                            .send(Ok(StreamChunk {
                                delta: openai::INTERRUPT_NOTE.to_string(),
                                ..Default::default()
                            }))
                            .await
                            .is_err()
                    {
                        return;
                    }
                    let _ = tx
                        .send(Ok(StreamChunk {
                            finish_reason: Some("stop".to_string()),
                            ..Default::default()
                        }))
                        .await;
                }
                Ok(Err(e)) => {
                    let _ = tx.send(Err(map_err(&e, &model))).await;
                }
                Err(join) => {
                    let _ = tx
                        .send(Err(FailoverError::Unknown {
                            provider: "webchat".to_string(),
                            message: format!("turn 任务异常退出: {join}"),
                        }))
                        .await;
                }
            }
        });
        rx
    }

    /// 原生流式（引擎 on_delta 即增量源）。
    fn stream_preferred(&self, _model: &str) -> bool {
        true
    }

    fn default_model(&self) -> &str {
        &self.default_model
    }

    fn name(&self) -> &str {
        "webchat"
    }
}

#[cfg(test)]
mod tests;
