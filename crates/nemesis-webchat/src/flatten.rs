//! `messages[]` → 单条 prompt 拍平（纯函数）。
//!
//! 网页聊天站只接受「发一条消息」，OpenAI 请求的多条 messages 必须拍平。
//! 语义：API 无状态 = 每请求新开网页会话，拍平后的 prompt 自带全部上下文。
//! 超限诚实报错不截断（长上下文治理归 loop 侧 compaction，provider 不
//! 静默丢内容）。

/// 入站消息（openai.rs 的最小投影，拍平只看 role + 文本）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlatMessage {
    pub role: String,
    pub text: String,
}

/// 拍平错误：空消息表 / 输入超限。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlattenError {
    pub reason: String,
}

impl std::fmt::Display for FlattenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.reason)
    }
}

/// 拍平规则：
/// - system 全部置顶合并成一个 `<system>` 块（通常至多一条）。
/// - user/assistant 按序渲染成对白（`User:` / `Assistant:`）。
/// - 未知 role（tool 等）：按 user 处理并附 `[role:{r}]` 注记（诚实可见，
///   不静默丢）。
/// - 单条 user 且无 system：原文直发（最常见的单轮场景零包装污染）。
/// - 总长（含格式开销）超 `max_chars` → Err（带上限值）。
pub fn flatten_messages(
    messages: &[FlatMessage],
    max_chars: usize,
) -> Result<String, FlattenError> {
    if messages.is_empty() {
        return Err(FlattenError {
            reason: "messages 为空：至少需要一条 user 消息".to_string(),
        });
    }

    let systems: Vec<&str> = messages
        .iter()
        .filter(|m| m.role == "system")
        .map(|m| m.text.as_str())
        .collect();
    let dialogue: Vec<&FlatMessage> = messages.iter().filter(|m| m.role != "system").collect();

    // 单轮快路径：无 system 且只有一条 user。
    if systems.is_empty() && dialogue.len() == 1 && dialogue[0].role == "user" {
        let text = dialogue[0].text.trim().to_string();
        if text.is_empty() {
            return Err(FlattenError {
                reason: "user 消息为空".to_string(),
            });
        }
        return check_len(text, max_chars);
    }

    let mut out = String::new();
    if !systems.is_empty() {
        out.push_str("<system>\n");
        out.push_str(systems.join("\n\n").trim());
        out.push_str("\n</system>\n\n");
    }
    if dialogue.len() > 1 {
        out.push_str("以下是此前的对话记录，请接着最后一条用户消息继续回复：\n\n");
    }
    for m in &dialogue {
        let speaker = match m.role.as_str() {
            "assistant" => "Assistant",
            "user" => "User",
            other => {
                // 未知 role 按 user 处理 + 注记。
                out.push_str(&format!("[role:{other}] "));
                "User"
            }
        };
        out.push_str(speaker);
        out.push_str(": ");
        out.push_str(m.text.trim());
        out.push_str("\n\n");
    }
    let prompt = out.trim_end().to_string();
    check_len(prompt, max_chars)
}

fn check_len(prompt: String, max_chars: usize) -> Result<String, FlattenError> {
    let len = prompt.chars().count();
    if len > max_chars {
        return Err(FlattenError {
            reason: format!(
                "拍平后 prompt {len} 字符超过站点输入上限 {max_chars}：请压缩上下文（/compact）或换 API 直连模型"
            ),
        });
    }
    Ok(prompt)
}

/// OpenAI content 字段 → 纯文本（string 直取；parts 数组拼接 text part，
/// image_url part 注记忽略——webchat 通道 v1 不支持图像上行；未知类型/
/// 缺 type/文本段缺 text 字段同样注记忽略——诚实可见，不静默丢）。
pub fn content_to_text(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(parts) => {
            let mut out = String::new();
            for p in parts {
                match p.get("type").and_then(|t| t.as_str()) {
                    Some("text") => {
                        if let Some(t) = p.get("text").and_then(|t| t.as_str()) {
                            if !out.is_empty() {
                                out.push('\n');
                            }
                            out.push_str(t);
                        } else {
                            out.push_str("\n[文本段缺 text 字段已忽略]");
                        }
                    }
                    Some("image_url") => {
                        out.push_str("\n[图片已忽略：webchat 通道不支持图像输入]");
                    }
                    // BUG-20261226-036：未知内容段注记可见，不静默丢。
                    Some(other) => out.push_str(&format!(
                        "\n[未支持的内容段 {other} 已忽略：webchat 通道仅支持文本输入]"
                    )),
                    None => out.push_str("\n[内容段缺 type 字段已忽略]"),
                }
            }
            out
        }
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests;
