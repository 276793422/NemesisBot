//! Codex CLI wrapper provider.

use crate::failover::FailoverError;
use crate::router::LLMProvider;
use crate::tool_call_extract::{extract_tool_calls_in_whitelist, strip_tool_calls_from_text};
use crate::types::*;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// Codex CLI provider configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexCliConfig {
    #[serde(default = "default_command")]
    pub command: String,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub default_model: String,
}

fn default_command() -> String {
    "codex".to_string()
}

impl Default for CodexCliConfig {
    fn default() -> Self {
        Self {
            command: "codex".to_string(),
            workspace: String::new(),
            default_model: "codex-cli".to_string(),
        }
    }
}

/// A single JSONL event from `codex exec --json`.
#[derive(Debug, Deserialize)]
struct CodexEvent {
    #[serde(rename = "type", default)]
    event_type: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    item: Option<CodexEventItem>,
    #[serde(default)]
    usage: Option<CodexUsage>,
    #[serde(default)]
    error: Option<CodexEventErr>,
}

#[derive(Debug, Deserialize)]
struct CodexEventItem {
    #[serde(rename = "type", default)]
    item_type: String,
    #[serde(default)]
    text: String,
}

#[derive(Debug, Deserialize)]
struct CodexUsage {
    #[serde(default)]
    input_tokens: i64,
    #[serde(default)]
    cached_input_tokens: i64,
    #[serde(default)]
    output_tokens: i64,
}

#[derive(Debug, Deserialize)]
struct CodexEventErr {
    #[serde(default)]
    message: String,
}

/// Provider that wraps the `codex` CLI as a subprocess.
pub struct CodexCliProvider {
    config: CodexCliConfig,
}

impl CodexCliProvider {
    pub fn new(config: CodexCliConfig) -> Self {
        Self { config }
    }

    /// Build prompt from messages, combining system messages and tool definitions.
    fn build_prompt(&self, messages: &[Message], tools: &[ToolDefinition]) -> String {
        let mut system_parts = Vec::new();
        let mut conversation_parts = Vec::new();

        for msg in messages {
            match msg.role.as_str() {
                "system" => system_parts.push(msg.content.to_prompt_text_with_image_note()),
                "user" => conversation_parts.push(msg.content.to_prompt_text_with_image_note()),
                "assistant" => conversation_parts.push(format!(
                    "Assistant: {}",
                    msg.content.to_prompt_text_with_image_note()
                )),
                "tool" => {
                    if let Some(ref tc_id) = msg.tool_call_id {
                        conversation_parts.push(format!(
                            "[Tool Result for {}]: {}",
                            tc_id,
                            msg.content.to_prompt_text_with_image_note()
                        ));
                    }
                }
                _ => {}
            }
        }

        let mut sb = String::new();

        if !system_parts.is_empty() {
            sb.push_str("## System Instructions\n\n");
            sb.push_str(&system_parts.join("\n\n"));
            sb.push_str("\n\n## Task\n\n");
        }

        if !tools.is_empty() {
            sb.push_str(&self.build_tools_prompt(tools));
            sb.push_str("\n\n");
        }

        // Simplify single user message (no prefix)
        if conversation_parts.len() == 1 && system_parts.is_empty() && tools.is_empty() {
            return conversation_parts[0].clone();
        }

        sb.push_str(&conversation_parts.join("\n"));
        sb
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

    /// Parse JSONL events from codex exec --json output.
    fn parse_jsonl_events(
        &self,
        output: &str,
        model: &str,
        tools: &[ToolDefinition],
    ) -> Result<LLMResponse, FailoverError> {
        let mut content_parts = Vec::new();
        let mut usage = None;
        let mut last_error = String::new();

        for line in output.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }

            let event: CodexEvent = match serde_json::from_str(line) {
                Ok(e) => e,
                Err(_) => continue, // skip malformed lines
            };

            match event.event_type.as_str() {
                "item.completed" => {
                    if let Some(item) = event.item
                        && item.item_type == "agent_message"
                        && !item.text.is_empty()
                    {
                        content_parts.push(item.text);
                    }
                }
                "turn.completed" => {
                    if let Some(u) = event.usage {
                        // 负值钳 0（BUG-20261212-072，HTTP lane extract_usage
                        // 同款敌意防御横扫补齐）：分量字段与 total 同防，
                        // 饱和加此前只护了 total 自身。
                        let input = u.input_tokens.max(0);
                        let output = u.output_tokens.max(0);
                        let cached = u.cached_input_tokens.max(0);
                        // CLI JSONL 的 input_tokens 与 cached_input_tokens 是
                        // 加法语义（input 不含缓存）。按账本不变量归一：prompt
                        // = 纯输入原样透传，缓存读单列（不再折进 prompt——
                        // 旧行为是为迁就「计价 input 含缓存总量」旧公式）。
                        usage = Some(UsageInfo {
                            prompt_tokens: input,
                            completion_tokens: output,
                            // 饱和加：CLI stdout JSONL 外部可控，i64::MAX
                            // 级上报裸加 debug panic / release 负值流入计价
                            // （BUG-20261119-175）。
                            total_tokens: input.saturating_add(cached).saturating_add(output),
                            cached_tokens: Some(cached),
                            cache_creation_tokens: None,
                            cache_read_tokens: Some(cached),
                            reasoning_tokens: None,
                        });
                    }
                }
                "error" => {
                    last_error = event.message;
                }
                "turn.failed" => {
                    if let Some(err) = event.error {
                        last_error = err.message;
                    }
                }
                _ => {}
            }
        }

        if !last_error.is_empty() && content_parts.is_empty() {
            // turn.failed/error 事件是 codex CLI 对上游
            // API 错误的透传（CLI 成功启动后的交互失败），与 SSE lane 的
            // response.failed 同源——交真相源分类（瞬态文案可轮转），分类
            // 不出维持 Unknown 兜底。
            return Err(crate::failover::classify_message_error(
                "codex-cli",
                model,
                &format!("codex cli: {last_error}"),
            ));
        }

        let content = content_parts.join("\n");
        // 白名单过滤（同款不变量）：提取器
        // 对 `{"tool_calls"` 文本零校验，文档性 JSON 会被劫持成幻影工具调用
        // + finish 强改 "tool_calls" + 正文剥离（用户要看的示例被静默删掉）。
        // 恢出的名字必须命中本请求的 tools 白名单；全滤空 = 维持原 finish
        // 与原文，宁可不修复不可误修复。
        let tool_calls = extract_tool_calls_in_whitelist(&content, tools);

        let finish_reason = if !tool_calls.is_empty() {
            "tool_calls"
        } else {
            "stop"
        };
        let content = if !tool_calls.is_empty() {
            strip_tool_calls_from_text(&content)
        } else {
            content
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

    /// chat() 的输出裁决编排（从 chat() 提取为纯函数，形态矩阵可测）。
    ///
    /// 裁决序（BUG-20261114-061 修正）：stdout 先解析；解析成功且有内容
    /// 即 Ok；解析 Err 暂存不吞——非零退出 + stderr 空时送达（stderr 优先
    /// 保留）。旧编排 `let Ok(resp)` 把 turn.failed/error 已分类的 Err 吞掉，
    /// 非零退出 + stderr 空时落 Unknown exited（分类与轮转双丢失）。
    fn decide_output(
        &self,
        status_success: bool,
        stdout: &str,
        stderr: &str,
        status_display: &str,
        tools: &[ToolDefinition],
        model: &str,
    ) -> Result<LLMResponse, FailoverError> {
        // Parse JSONL from stdout even if exit code is non-zero
        let mut stdout_err: Option<FailoverError> = None;
        if !stdout.is_empty() {
            match self.parse_jsonl_events(stdout, model, tools) {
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
                // 交真相源分类。
                return Err(crate::failover::classify_message_error(
                    "codex-cli",
                    model,
                    &format!("codex cli error: {stderr}"),
                ));
            }
            // stderr 空时 stdout 里已分类的错误（turn.failed/error 事件）
            // 不得丢成「exited with status」（BUG-20261114-061）。
            if let Some(e) = stdout_err {
                return Err(e);
            }
            return Err(FailoverError::Unknown {
                provider: "codex-cli".to_string(),
                message: format!("codex cli exited with status: {status_display}"),
            });
        }

        // 零退出：stdout 解析 Err（turn.failed 分类 / 格式噪声）由最终解析
        // 送达同一 Err（纯函数等价）；有效内容已提前返回；空内容维持空响应
        // 语义。
        self.parse_jsonl_events(stdout, model, tools)
    }
}

#[async_trait]
impl LLMProvider for CodexCliProvider {
    async fn chat(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        _options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        if self.config.command.is_empty() {
            return Err(FailoverError::Unknown {
                provider: "codex-cli".to_string(),
                message: "codex command not configured".to_string(),
            });
        }

        // prompt 走 stdin（修复：此前 `let _prompt = …` 死绑定
        // 丢弃、stdin 只 pipe 不写 → codex CLI 等 EOF 挂到超时）。
        let prompt = self.build_prompt(messages, tools);

        let mut args = vec![
            "exec".to_string(),
            "--json".to_string(),
            "--dangerously-bypass-approvals-and-sandbox".to_string(),
            "--skip-git-repo-check".to_string(),
            "--color".to_string(),
            "never".to_string(),
        ];

        let effective_model = if model.is_empty() || model == "codex-cli" {
            ""
        } else {
            model
        };
        if !effective_model.is_empty() {
            args.push("-m".to_string());
            args.push(effective_model.to_string());
        }
        if !self.config.workspace.is_empty() {
            args.push("-C".to_string());
            args.push(self.config.workspace.clone());
        }
        args.push("-".to_string()); // read prompt from stdin

        // CLI 子进程是 console 程序；gateway 托盘/无控制台运行（release
        // windows 子系统）时压掉弹窗（stdio 全走管道不受影响）。
        let mut cmd = tokio::process::Command::new(&self.config.command);
        cmd.args(&args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        #[cfg(target_os = "windows")]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let output = crate::cli_child::run_with_stdin(cmd, &prompt)
            .await
            .map_err(|e| FailoverError::Unknown {
                provider: "codex-cli".to_string(),
                message: format!("failed to execute codex cli: {}", e),
            })?;

        self.decide_output(
            output.status.success(),
            // 解码走单一真相源（BUG-20261129-018，与 cli_delegation 同契约）。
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
        "codex-cli"
    }
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
