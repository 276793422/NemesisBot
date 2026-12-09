//! OpenAI-compatible provider adapter.
//!
//! Implements a provider that works with any OpenAI-compatible API endpoint,
//! including providers like Groq, DeepSeek, Zhipu, Moonshot, OpenRouter, etc.
//!
//! Handles:
//! - Chat completion API calls (`/chat/completions`)
//! - Model name normalization (strips provider prefix where appropriate)
//! - Special handling for models that use `max_completion_tokens` vs `max_tokens`
//! - Tool call parsing from OpenAI-format responses

use crate::failover::FailoverError;
use crate::router::LLMProvider;
use crate::types::*;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// OpenAI-compatible provider configuration.
/// SEC-002（BUG-20261111-068 家族 providers 侧补漏）：api_key / proxy 脱敏。
#[derive(Clone, Serialize, Deserialize)]
pub struct OpenAICompatConfig {
    /// Provider display name.
    pub name: String,
    /// API base URL (e.g., "https://api.openai.com/v1").
    pub base_url: String,
    /// API key for authentication.
    pub api_key: String,
    /// Default model to use if none specified.
    #[serde(default)]
    pub default_model: String,
    /// Request timeout in seconds.
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// Optional HTTP proxy URL.
    #[serde(default)]
    pub proxy: Option<String>,
}

crate::debug_redact::impl_redacted_debug!(OpenAICompatConfig {
    plain {
        name,
        base_url,
        default_model,
        timeout_secs,
    }
    secret {
        api_key,
    }
    opt_secret {
        proxy,
    }
});

fn default_timeout() -> u64 {
    600 // 10 minutes (matches Go implementation)
}

impl Default for OpenAICompatConfig {
    fn default() -> Self {
        Self {
            name: "openai-compat".to_string(),
            base_url: String::new(),
            api_key: String::new(),
            default_model: String::new(),
            timeout_secs: 600,
            proxy: None,
        }
    }
}

/// OpenAI-compatible API provider.
///
/// Works with any API that follows the OpenAI chat completions format,
/// including but not limited to: OpenAI, Groq, DeepSeek, Zhipu, Moonshot,
/// OpenRouter, Together, Fireworks, etc.
pub struct OpenAICompatProvider {
    config: OpenAICompatConfig,
    client: reqwest::Client,
}

impl OpenAICompatProvider {
    /// Create a new OpenAI-compatible provider.
    pub fn new(config: OpenAICompatConfig) -> Self {
        let mut builder = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(config.timeout_secs))
            // 凭据随重定向跨主机泄漏防线（nemesis-utils::http_redirect 单一
            // 真相源——同源跟随/跨源终停）。
            .redirect(nemesis_utils::http_redirect::no_cross_host_redirect_policy());

        // BUG-20261120-019：非法代理不得静默丢弃——同族三 lane（anthropic/
        // codex/http_provider）全部 loud warn 后回落直连，唯独本 lane 用
        // `let Ok` 把 Err 整臂吞掉，坏代理配置与「未配置代理」不可分辨，
        // 流量静默直连零诊断（proxy_file 模块文档点名的诊断面）。日志走
        // nemesis_utils::proxy_redact 单一真相源（userinfo 凭据面 SEC-002，
        // BUG-20261120-018 同批收口）。
        if let Some(ref proxy_url) = config.proxy {
            match reqwest::Proxy::all(proxy_url) {
                Ok(proxy) => builder = builder.proxy(proxy),
                Err(e) => tracing::warn!(
                    provider = %config.name,
                    proxy = %nemesis_utils::proxy_redact::redact_proxy_for_log(proxy_url),
                    error = %e,
                    "OpenAI-compat provider: invalid proxy URL, using direct connection"
                ),
            }
        }

        let client = builder.build().expect("failed to build HTTP client");
        Self { config, client }
    }

    /// Normalize model using the instance's base URL.
    fn normalize_model_with_base(&self, model: &str) -> String {
        let idx = match model.find('/') {
            Some(i) => i,
            None => return model.to_string(),
        };

        let base_lower = self.config.base_url.to_lowercase();
        // OpenRouter keeps the full path.
        if base_lower.contains("openrouter.ai") {
            return model.to_string();
        }

        let prefix = &model[..idx];
        let prefix_lower = prefix.to_lowercase();
        match prefix_lower.as_str() {
            "moonshot" | "nvidia" | "groq" | "ollama" | "deepseek" | "google" | "openrouter"
            | "zhipu" => model[idx + 1..].to_string(),
            _ => model.to_string(),
        }
    }

    /// Check if model uses `max_completion_tokens` instead of `max_tokens`.
    fn uses_completion_tokens(model: &str) -> bool {
        let lower = model.to_lowercase();
        lower.contains("glm") || lower.contains("o1") || lower.contains("gpt-5")
    }

    /// Check if model requires temperature=1 (Kimi k2).
    fn requires_fixed_temperature(model: &str) -> bool {
        let lower = model.to_lowercase();
        lower.contains("kimi") && lower.contains("k2")
    }

    /// Build the request body for the OpenAI-compatible chat completions API.
    fn build_request_body(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> serde_json::Value {
        let normalized_model = self.normalize_model_with_base(model);

        // messages_to_openai_json：纯文本 content 保持字符串（字节不变）；
        // Parts 消息转 OpenAI vision 数组（text / image_url，detail 透传）。
        let mut body = serde_json::json!({
            "model": normalized_model,
            "messages": crate::types::messages_to_openai_json(messages),
        });

        if !tools.is_empty() {
            body["tools"] = serde_json::json!(tools);
            body["tool_choice"] = serde_json::json!("auto");
        }

        // Max tokens handling.
        if let Some(max_tokens) = options.max_tokens {
            if Self::uses_completion_tokens(&normalized_model) {
                body["max_completion_tokens"] = serde_json::json!(max_tokens);
            } else {
                body["max_tokens"] = serde_json::json!(max_tokens);
            }
        }

        // Temperature handling.
        if let Some(temp) = options.temperature {
            if Self::requires_fixed_temperature(&normalized_model) {
                body["temperature"] = serde_json::json!(1.0);
            } else {
                body["temperature"] = serde_json::json!(temp);
            }
        }

        if let Some(top_p) = options.top_p {
            body["top_p"] = serde_json::json!(top_p);
        }

        if let Some(stop) = &options.stop {
            body["stop"] = serde_json::json!(stop);
        }

        // (half): reasoning effort — OpenAI-compatible wire field.
        // We send the field whenever a tier is set; models/gateways that do
        // not support it decide on their side (per goal: no client-side
        // model gating).
        //
        // "off" 过滤（aux 杂务三层治理）：`Some("off")` 是
        // anthropic lane 的显式禁思考 wire 标记（thinking:{type:"disabled"}）；
        // 本 lane 无禁思考 wire 字段，且 "off" 不是 OpenAI 合法枚举值——严格
        // 端点会 400。此处不透传，由预算护栏 + 重试兜底（本 lane 的服务端
        // 思考行为保持默认）。
        if let Some(ref effort) = options.reasoning_effort
            && !effort.is_empty()
            && effort != "off"
        {
            body["reasoning_effort"] = serde_json::json!(effort);
        }

        body
    }
}

/// Parse the OpenAI-format response body.
fn parse_response(data: &serde_json::Value) -> LLMResponse {
    let choices = data.get("choices").and_then(|c| c.as_array());

    let content = choices
        .and_then(|c| c.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();

    let finish_reason = choices
        .and_then(|c| c.first())
        .and_then(|c| c.get("finish_reason"))
        .and_then(|f| f.as_str())
        .unwrap_or("stop")
        .to_string();

    // usage 归一委托统一定义：此前这里自带第三份
    // 缓存子集剥出归一（DeepSeek hit / OpenAI cached 两源 or 链），且缺
    // `.clamp(0, prompt_raw.max(0))` 守卫——畸形上游 cached > prompt_tokens
    // 时落**负 prompt_tokens** 记账（usage 面板/审计/board token 预算保险
    // 丝全吃进负数；同族两处 http_provider::extract_usage 与 codex lane
    // Responses 形态归一均有守卫，唯此处裸减）。委托后 DeepSeek/OpenAI/
    // Anthropic 三源字段识别与 clamp 守卫随真相源统一。
    let usage = data
        .get("usage")
        .filter(|u| u.is_object())
        .map(crate::http_provider::extract_usage);

    let tool_calls = choices
        .and_then(|c| c.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("tool_calls"))
        .and_then(|tc| tc.as_array())
        .map(|tc_array| {
            tc_array
                .iter()
                .filter_map(|tc| {
                    let id = tc["id"].as_str()?.to_string();
                    let func = tc.get("function")?;
                    let name = func["name"].as_str()?.to_string();
                    let arguments_str = func["arguments"].as_str().unwrap_or("{}").to_string();

                    // Parse arguments from JSON string
                    let arguments: HashMap<String, serde_json::Value> =
                        serde_json::from_str(&arguments_str).unwrap_or_else(|_| {
                            let mut m = HashMap::new();
                            m.insert(
                                "raw".to_string(),
                                serde_json::Value::String(arguments_str.clone()),
                            );
                            m
                        });

                    Some(ToolCall {
                        id,
                        call_type: Some("function".to_string()),
                        function: Some(FunctionCall {
                            name,
                            arguments: arguments_str,
                        }),
                        name: None,
                        arguments: Some(arguments),
                    })
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    // Extract reasoning_content from thinking-mode models (DeepSeek, GLM, etc.)
    let reasoning_content = choices
        .and_then(|c| c.first())
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("reasoning_content"))
        .and_then(|rc| rc.as_str())
        .map(|s| s.to_string());

    LLMResponse {
        content,
        tool_calls,
        finish_reason,
        usage,
        reasoning_content,
        extra: HashMap::new(),
        raw_request_body: None,
        raw_response_body: None,
    }
}

#[async_trait]
impl LLMProvider for OpenAICompatProvider {
    async fn chat(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        if self.config.base_url.is_empty() {
            return Err(FailoverError::Format {
                provider: self.config.name.clone(),
                message: "API base URL not configured".to_string(),
            });
        }

        let model = if model.is_empty() {
            &self.config.default_model
        } else {
            model
        };

        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );
        let body = self.build_request_body(messages, tools, model, options);

        let mut req = self
            .client
            .post(&url)
            .header("Content-Type", "application/json");

        if !self.config.api_key.is_empty() {
            req = req.header("Authorization", format!("Bearer {}", self.config.api_key));
        }

        let resp = req
            .json(&body)
            .send()
            .await
            // 诚实化：真超时→Timeout；DNS/连接拒绝等传输
            // 错误→Unknown + "connect error: <根因链>"（全 lane 口径统一）。
            .map_err(|e| crate::failover::transport_error(&self.config.name, model, &e))?;

        let status = resp.status().as_u16();

        if status >= 400 {
            // 先取 Retry-After 头再消费 body（text() 按值拿走 resp）。
            let retry_after = crate::failover::retry_after_from_headers(resp.headers());
            let text = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(FailoverError::classify_http_error_body(
                &self.config.name,
                model,
                status,
                &text,
                retry_after,
            ));
        }

        // body 读取与 JSON 解析拆分：resp.json() 一步把
        // 传输失败与解析失败混归 Format——body 中途断连伪装格式错误（不可
        // 重试），fallback 链直接终止不轮转。现传输失败→transport_error
        // （可重试，与 send 路径同判）；解析失败→Format 带 body 摘要
        //（应用层，不可重试）。成功体有帽（BUG-20261115-024）：超限中途
        // 断开→Unknown + "response body exceeds limit" 前缀（可重试）。
        // 读侧墙钟（NB-123 同族收口，2026-12-02 批 A）：本 lane 只有
        // client 级 .timeout()，chunk() 读循环上游静默停流时永久挂死。
        let raw = crate::body_cap::read_success_body_deadline(
            resp,
            crate::body_cap::read_deadline(self.config.timeout_secs),
            &self.config.name,
            model,
        )
        .await?;
        let data: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| FailoverError::Format {
                provider: self.config.name.clone(),
                message: format!(
                    "invalid JSON body: {} | body: {}",
                    e,
                    raw.chars().take(200).collect::<String>()
                ),
            })?;

        Ok(parse_response(&data))
    }

    fn default_model(&self) -> &str {
        &self.config.default_model
    }

    fn name(&self) -> &str {
        &self.config.name
    }
}

/// Normalize model name (static utility).
///
/// Strips the provider prefix for known providers.
/// Preserves the prefix for OpenRouter.
pub fn normalize_model(model: &str, api_base: &str) -> String {
    let idx = match model.find('/') {
        Some(i) => i,
        None => return model.to_string(),
    };

    if api_base.to_lowercase().contains("openrouter.ai") {
        return model.to_string();
    }

    let prefix = &model[..idx];
    let prefix_lower = prefix.to_lowercase();
    match prefix_lower.as_str() {
        "moonshot" | "nvidia" | "groq" | "ollama" | "deepseek" | "google" | "openrouter"
        | "zhipu" => model[idx + 1..].to_string(),
        _ => model.to_string(),
    }
}

#[cfg(test)]
mod tests;
