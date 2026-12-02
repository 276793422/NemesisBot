//! GitHub Copilot provider.

use crate::failover::FailoverError;
use crate::router::LLMProvider;
use crate::types::*;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

const DEFAULT_COPILOT_MODEL: &str = "gpt-4.1";

/// GitHub Copilot provider configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitHubCopilotConfig {
    #[serde(default)]
    pub uri: String,
    #[serde(default)]
    pub connect_mode: String,
    #[serde(default)]
    pub default_model: String,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

fn default_timeout() -> u64 {
    // P3A 超时对齐（BUG-20261120-014 横向收口）：全 lane 统一默认 600s。
    // 旧值 120 与 anthropic/codex/http-compat 三 lane 的分裂同款（P3A 修复
    // 当时只收了那三条），serde 默认对齐防未来直接反序列化路径绕过工厂时
    // 与阶梯契约再分叉。
    600
}

impl Default for GitHubCopilotConfig {
    fn default() -> Self {
        Self {
            uri: String::new(),
            connect_mode: "grpc".to_string(),
            default_model: DEFAULT_COPILOT_MODEL.to_string(),
            timeout_secs: 600,
        }
    }
}

/// GitHub Copilot provider.
///
/// Note: The real Go implementation uses the `copilot-sdk-go` library for gRPC
/// communication. This Rust implementation provides an HTTP-based bridge that
/// communicates with the Copilot CLI server via HTTP. The gRPC path would require
/// additional proto definitions and the `tonic` crate.
pub struct GitHubCopilotProvider {
    config: GitHubCopilotConfig,
    client: reqwest::Client,
}

impl GitHubCopilotProvider {
    pub fn new(config: GitHubCopilotConfig) -> Self {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(config.timeout_secs))
            // 凭据随重定向跨主机泄漏防线（nemesis-utils::http_redirect 单一
            // 真相源——同源跟随/跨源终停）。
            .redirect(nemesis_utils::http_redirect::no_cross_host_redirect_policy())
            .build()
            .expect("failed to build HTTP client");
        Self { config, client }
    }

    /// Serialize messages to a prompt string for Copilot.
    /// 图像部分按 降级为文字占位（该通道不支持视觉输入，诚实注明不静默）。
    fn messages_to_prompt(&self, messages: &[Message]) -> String {
        let prompt_messages: Vec<serde_json::Value> = messages
            .iter()
            .map(|msg| {
                serde_json::json!({
                    "role": msg.role,
                    "content": msg.content.to_prompt_text_with_image_note()
                })
            })
            .collect();

        serde_json::to_string(&prompt_messages).unwrap_or_default()
    }
}

#[async_trait]
impl LLMProvider for GitHubCopilotProvider {
    async fn chat(
        &self,
        messages: &[Message],
        _tools: &[ToolDefinition],
        _model: &str,
        _options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        let prompt = self.messages_to_prompt(messages);

        let url = if self.config.uri.is_empty() {
            "http://localhost:8080/copilot/chat".to_string()
        } else {
            format!("{}/copilot/chat", self.config.uri.trim_end_matches('/'))
        };

        let body = serde_json::json!({
            "prompt": prompt,
        });

        let resp = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            // 诚实化：真超时→Timeout；连接失败等→Unknown +
            // "connect error" 前缀（与全 lane 口径一致，错误链不再丢弃）。
            .map_err(|e| {
                crate::failover::transport_error("github-copilot", &self.config.default_model, &e)
            })?;

        let status = resp.status().as_u16();
        if status >= 400 {
            // 先取 Retry-After 头再消费 body（text() 按值拿走 resp）。
            let retry_after = crate::failover::retry_after_from_headers(resp.headers());
            let text = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(FailoverError::classify_http_error_body(
                "github-copilot",
                &self.config.default_model,
                status,
                &text,
                retry_after,
            ));
        }

        // body 读传输失败诚实上抛（同族）：unwrap_or_default
        // 会把断连伪装成「空内容 + 成功」假成功（finish_reason=stop、零报错）
        // ——比伪装 Format 更糟，agent 拿到空回复无从重试。
        // 成功体有帽（BUG-20261115-024）：超限中途断开→Unknown + 前缀锚（可重试）。
        // 读侧墙钟（NB-123 同族收口，2026-12-02 批 A）：本 lane 只有
        // client 级 .timeout()，chunk() 读循环上游静默停流时永久挂死——
        // deadline 到线即 Timeout（可重试/可故障转移）。
        let content: String = crate::body_cap::read_success_body_deadline(
            resp,
            crate::body_cap::read_deadline(self.config.timeout_secs),
            "github-copilot",
            &self.config.default_model,
        )
        .await?;

        Ok(LLMResponse {
            content,
            tool_calls: vec![],
            finish_reason: "stop".to_string(),
            usage: None,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
            raw_request_body: None,
            raw_response_body: None,
        })
    }

    fn default_model(&self) -> &str {
        &self.config.default_model
    }

    fn name(&self) -> &str {
        "github-copilot"
    }
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
