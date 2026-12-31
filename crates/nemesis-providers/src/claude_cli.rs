//! Claude CLI wrapper provider.

use crate::failover::FailoverError;
use crate::router::LLMProvider;
use crate::tool_call_extract::{extract_tool_calls_in_whitelist, strip_tool_calls_from_text};
use crate::types::*;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Claude CLI provider configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaudeCliConfig {
    #[serde(default = "default_command")]
    pub command: String,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub default_model: String,
}

fn default_command() -> String {
    "claude".to_string()
}

impl Default for ClaudeCliConfig {
    fn default() -> Self {
        Self {
            command: "claude".to_string(),
            workspace: String::new(),
            default_model: "claude-code".to_string(),
        }
    }
}

/// Claude CLI JSON response format (matches claude CLI v2.x output).
#[derive(Debug, Deserialize)]
struct ClaudeCliResponse {
    #[allow(dead_code)]
    #[serde(rename = "type", default)]
    resp_type: String,
    #[serde(default)]
    is_error: bool,
    #[serde(default)]
    result: String,
    #[serde(default)]
    usage: ClaudeCliUsage,
}

#[derive(Debug, Default, Deserialize)]
struct ClaudeCliUsage {
    #[serde(default)]
    input_tokens: i64,
    #[serde(default)]
    output_tokens: i64,
    #[serde(default)]
    cache_creation_input_tokens: i64,
    #[serde(default)]
    cache_read_input_tokens: i64,
}

/// Provider that wraps the `claude` CLI as a subprocess.
pub struct ClaudeCliProvider {
    config: ClaudeCliConfig,
}

impl ClaudeCliProvider {
    pub fn new(config: ClaudeCliConfig) -> Self {
        Self { config }
    }

    /// Build the system prompt from system messages and tool definitions.
    fn build_system_prompt(&self, messages: &[Message], tools: &[ToolDefinition]) -> String {
        let mut parts = Vec::new();

        for msg in messages {
            if msg.role == "system" {
                parts.push(msg.content.to_text());
            }
        }

        if !tools.is_empty() {
            parts.push(self.build_tools_prompt(tools));
        }

        parts.join("\n\n")
    }

    /// Build tools prompt section for the CLI.
    fn build_tools_prompt(&self, tools: &[ToolDefinition]) -> String {
        let mut sb = String::new();
        sb.push_str("## Available Tools\n\n");
        sb.push_str("When you need to use a tool, respond with ONLY a JSON object:\n\n");
        sb.push_str("```json\n");
        sb.push_str(r#"{"tool_calls":[{"id":"call_xxx","type":"function","function":{"name":"tool_name","arguments":"{...}"}}]}"#);
        sb.push_str("\n```\n\n");
        sb.push_str("CRITICAL: The 'arguments' field MUST be a JSON-encoded STRING.\n\n");
        sb.push_str("### Tool Definitions:\n\n");

        for tool in tools {
            if tool.tool_type != "function" {
                continue;
            }
            sb.push_str(&format!("#### {}\n", tool.function.name));
            if !tool.function.description.is_empty() {
                sb.push_str(&format!("Description: {}\n", tool.function.description));
            }
            if !tool.function.parameters.is_null() {
                let params_json =
                    serde_json::to_string_pretty(&tool.function.parameters).unwrap_or_default();
                sb.push_str(&format!("Parameters:\n```json\n{}\n```\n", params_json));
            }
            sb.push('\n');
        }

        sb
    }

    /// Convert messages to CLI-compatible prompt string.
    fn messages_to_prompt(&self, messages: &[Message]) -> String {
        let mut parts = Vec::new();

        for msg in messages {
            match msg.role.as_str() {
                "system" => { /* handled via --system-prompt flag */ }
                "user" => parts.push(format!(
                    "User: {}",
                    msg.content.to_prompt_text_with_image_note()
                )),
                "assistant" => parts.push(format!(
                    "Assistant: {}",
                    msg.content.to_prompt_text_with_image_note()
                )),
                "tool" => {
                    if let Some(ref tc_id) = msg.tool_call_id {
                        parts.push(format!(
                            "[Tool Result for {}]: {}",
                            tc_id,
                            msg.content.to_prompt_text_with_image_note()
                        ));
                    }
                }
                _ => {}
            }
        }

        // Simplify single user message
        if parts.len() == 1 && parts[0].starts_with("User: ") {
            return parts[0].strip_prefix("User: ").unwrap().to_string();
        }

        parts.join("\n")
    }

    /// Parse the JSON output from the claude CLI.
    fn parse_response(
        &self,
        output: &str,
        tools: &[ToolDefinition],
        model: &str,
    ) -> Result<LLMResponse, FailoverError> {
        let resp: ClaudeCliResponse =
            serde_json::from_str(output).map_err(|e| FailoverError::Format {
                provider: "claude-cli".to_string(),
                message: format!("failed to parse claude cli response: {}", e),
            })?;

        if resp.is_error {
            // result 字段是 claude CLI 对上游 API 错误的透传（429/overloaded/
            // auth 等瞬态文案常只出现在这里、stderr 为空）——与 codex-cli lane
            // 的 turn.failed/error 事件同源同待遇：交真相源分类（瞬态文案可
            // 轮转 fallback 链），分类不出维持 Unknown 兜底（BUG-20261114-052：
            // 原先裸 Unknown 恒不可重试，同族 codex-cli 均已分类）。
            return Err(crate::failover::classify_message_error(
                "claude-cli",
                model,
                &format!("claude cli error: {}", resp.result),
            ));
        }

        // 白名单过滤（同款不变量）：提取器
        // 对 `{"tool_calls"` 文本零校验，文档性 JSON 会被劫持成幻影工具调用
        // + finish 强改 "tool_calls" + 正文剥离（用户要看的示例被静默删掉）。
        // 恢出的名字必须命中本请求的 tools 白名单；全滤空 = 维持原 finish
        // 与原文，宁可不修复不可误修复。
        let tool_calls = extract_tool_calls_in_whitelist(&resp.result, tools);
        let finish_reason = if !tool_calls.is_empty() {
            "tool_calls"
        } else {
            "stop"
        };
        let content = if !tool_calls.is_empty() {
            strip_tool_calls_from_text(&resp.result)
        } else {
            resp.result.clone()
        };

        let usage = if resp.usage.input_tokens > 0 || resp.usage.output_tokens > 0 {
            // 负值钳 0（BUG-20261212-072，HTTP lane extract_usage /
            // anthropic parse_response 同款敌意防御横扫补齐）：CLI stdout
            // JSONL 外部可控，分量字段与 total 同防——total 饱和加此前
            // 只护了自身，分量负值直落账本。
            let input = resp.usage.input_tokens.max(0);
            let output = resp.usage.output_tokens.max(0);
            let cache_creation = resp.usage.cache_creation_input_tokens.max(0);
            let cache_read = resp.usage.cache_read_input_tokens.max(0);
            // Anthropic wire 的 input_tokens 本就是非缓存纯输入（加法语义，
            // 缓存读写单列）——透传不折缓存；total 按账本口径还原全量。
            Some(UsageInfo {
                prompt_tokens: input,
                completion_tokens: output,
                // 饱和加：CLI stdout JSONL 外部可控，i64::MAX 级上报裸加
                // debug panic / release 回绕负值（BUG-20261119-175）。
                total_tokens: input
                    .saturating_add(cache_creation)
                    .saturating_add(cache_read)
                    .saturating_add(output),
                cached_tokens: Some(cache_read),
                cache_creation_tokens: Some(cache_creation),
                cache_read_tokens: Some(cache_read),
                // CLI JSONL 无 reasoning_tokens 字段——诚实 None（不猜）。
                reasoning_tokens: None,
            })
        } else {
            None
        };

        Ok(LLMResponse {
            content: content.trim().to_string(),
            tool_calls,
            finish_reason: finish_reason.to_string(),
            usage,
            reasoning_content: None,
            extra: std::collections::HashMap::new(),
            raw_request_body: None,
            raw_response_body: None,
        })
    }

    /// chat() 的输出裁决编排（从 chat() 提取为纯函数，形态矩阵可测——
    /// CLI 子进程编排依赖 spawn，直接测不了裁决顺序）。
    ///
    /// 裁决序（BUG-20261114-061 修正）：stdout 先解析（052 宣称序，此处
    /// 真正落实——052 修复把 stdout-first 插在了退出码拦截之后，宣称的
    /// 「解析不出或为空才走退出码」从未生效）；解析成功且有内容即 Ok；
    /// 解析 Err 暂存不吞，非零退出 + stderr 空时送达（stderr 优先保留）。
    fn decide_output(
        &self,
        status_success: bool,
        stdout: &str,
        stderr: &str,
        status_display: &str,
        tools: &[ToolDefinition],
        model: &str,
    ) -> Result<LLMResponse, FailoverError> {
        // stdout 先解析（与 codex-cli lane 同序，「even if exit code is
        // non-zero」）：--output-format json 下错误详情在 stdout 的 is_error
        // JSON 里、stderr 常为空——退出码先拦会把错误详情（含 429/overloaded
        // 等瞬态文案）丢成「exited with status」，既不分类也不轮转
        //（BUG-20261114-052/061）。
        let mut stdout_err: Option<FailoverError> = None;
        if !stdout.is_empty() {
            match self.parse_response(stdout, tools, model) {
                Ok(resp) if !resp.content.is_empty() || !resp.tool_calls.is_empty() => {
                    return Ok(resp);
                }
                Err(e) => stdout_err = Some(e),
                _ => {}
            }
        }

        if !status_success {
            if !stderr.is_empty() {
                // stderr 是 CLI 对上游/API 错误的透传主通道——stderr 优先，
                // 交真相源分类（瞬态文案可轮转），分类不出维持 Unknown 兜底。
                return Err(crate::failover::classify_message_error(
                    "claude-cli",
                    model,
                    &format!("claude cli error: {stderr}"),
                ));
            }
            // stderr 常为空（claude CLI --output-format json 下错误详情在
            // stdout 的 is_error JSON 里）——stdout 里已分类的错误不得丢成
            // 「exited with status」（052 宣称主场景，061 残留修复）。
            if let Some(e) = stdout_err {
                return Err(e);
            }
            return Err(FailoverError::Unknown {
                provider: "claude-cli".to_string(),
                message: format!("claude cli exited with status: {status_display}"),
            });
        }

        // 零退出：stdout 解析 Err（is_error 分类 / Format）由最终解析送达
        // 同一 Err（纯函数等价）；stdout 有效内容已提前返回；空内容维持
        // 空响应语义。
        self.parse_response(stdout, tools, model)
    }
}

#[async_trait]
impl LLMProvider for ClaudeCliProvider {
    async fn chat(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        _options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        let system_prompt = self.build_system_prompt(messages, tools);
        // prompt 走 stdin（修复：此前 `let _prompt = …` 死绑定
        // 丢弃、stdin 只 pipe 不写 → claude CLI 等 EOF 挂到超时）。
        let prompt = self.messages_to_prompt(messages);

        let mut args = vec![
            "-p".to_string(),
            "--output-format".to_string(),
            "json".to_string(),
            "--dangerously-skip-permissions".to_string(),
            "--no-chrome".to_string(),
        ];

        if !system_prompt.is_empty() {
            args.push("--system-prompt".to_string());
            args.push(system_prompt);
        }

        let effective_model = if model.is_empty() || model == "claude-code" {
            ""
        } else {
            model
        };
        if !effective_model.is_empty() {
            args.push("--model".to_string());
            args.push(effective_model.to_string());
        }

        args.push("-".to_string()); // read from stdin

        // CLI 子进程是 console 程序；gateway 托盘/无控制台运行（release
        // windows 子系统）时压掉弹窗（stdio 全走管道不受影响）。
        let mut cmd = tokio::process::Command::new(&self.config.command);
        cmd.args(&args)
            .current_dir(if self.config.workspace.is_empty() {
                "."
            } else {
                &self.config.workspace
            })
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        #[cfg(target_os = "windows")]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let output = crate::cli_child::run_with_stdin(cmd, &prompt)
            .await
            .map_err(|e| FailoverError::Unknown {
                provider: "claude-cli".to_string(),
                message: format!("failed to execute claude cli: {}", e),
            })?;

        self.decide_output(
            output.status.success(),
            // 解码走单一真相源（BUG-20261129-018，与 cli_delegation 同契约）：
            // CLI 经 .cmd 包装时 cmd 层码页文本就地恢复。
            &nemesis_utils::child_decode::decode_child_output(&output.stdout),
            &nemesis_utils::child_decode::decode_child_output(&output.stderr),
            &output.status.to_string(),
            tools,
            model,
        )
    }

    fn default_model(&self) -> &str {
        &self.config.default_model
    }

    fn name(&self) -> &str {
        "claude-cli"
    }
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
