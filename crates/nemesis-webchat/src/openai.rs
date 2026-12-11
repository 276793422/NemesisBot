//! OpenAI 兼容面类型与合成：请求解析、响应/chunk 构造。
//!
//! 消费方是我们的 HttpCompat lane（+ 任意 OpenAI 兼容客户端），字段按
//! 惯例最小实现；无 usage（网页站不暴露 token，假零会污染 token 预算
//! 记账——诚实缺省）。
//!
//! SSE 事件构造只产出「裸 JSON 载荷」，`data: ` 帧封装统一在 gateway
//! （`data_event` 单点）——帧纪律不在类型层分裂。

use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::WebChatError;
use crate::flatten::FlatMessage;

#[derive(Debug, Clone, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    /// string 或 parts 数组（vision 形态）。
    #[serde(default)]
    pub content: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ChatCompletionRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    /// 透传声明；网关两种形态都真流式/真非流式生成。
    #[serde(default)]
    pub stream: bool,
    /// temperature/top_p/max_tokens 等字段接受但忽略（网页站无可调旋钮，
    /// 拒绝会让 loop 侧默认参数炸 400，收下忽略更诚实——文档注明）。
    #[serde(flatten)]
    pub _extra: Value,
}

impl ChatCompletionRequest {
    /// 消息表 → 拍平输入（content 归一为纯文本）。
    pub fn to_flat(&self) -> Vec<FlatMessage> {
        self.messages
            .iter()
            .map(|m| FlatMessage {
                role: m.role.clone(),
                text: crate::flatten::content_to_text(&m.content),
            })
            .collect()
    }
}

/// 模型名解析：接受 `webchat/<site>-<variant>` 与裸形态；**先去空白再剥
/// 前缀**（`" webchat/x "` 这类带空白输入同样归一到变体段）。
pub fn variant_of_model(model: &str) -> &str {
    let m = model.trim();
    m.strip_prefix("webchat/").unwrap_or(m).trim()
}

/// 模型名归一路由键（单一形态）：`webchat/` + 去前缀去空白段。gateway
/// 路由表查找与响应回显同用此形态（调用方写裸形/带空白都收敛一致）。
pub fn normalize_model(model: &str) -> String {
    format!("webchat/{}", variant_of_model(model))
}

/// 模型 id 构造（/v1/models 投影与响应回显同源）。
pub fn model_id(site_id: &str, variant: &str) -> String {
    format!("webchat/{site_id}-{variant}")
}

/// 从 `webchat/<site>-<variant>` 形态反解 (site, variant)。
/// 变体可含连字符（deepseek-chat），site 段取首个 `-` 前——site id 不含
/// 连字符由适配器 slug 校验保证。
pub fn split_model_id(model_id: &str) -> Option<(String, String)> {
    let rest = model_id.strip_prefix("webchat/")?;
    let (site, variant) = rest.split_once('-')?;
    Some((site.to_string(), variant.to_string()))
}

/// 墙钟中断诚实注记（响应体与 SSE 收尾共用，单一真相源）。
pub const INTERRUPT_NOTE: &str = "\n\n[生成被中断：达到单 turn 墙钟上限，以上为部分输出]";

/// 站点改写已投递内容的续接注记（emitter 改写对账时内嵌进增量流）。
pub const REWRITE_NOTE: &str = "\n\n[webchat 注：站点改写了此前已输出的内容，自分歧处续接如下]";

/// 非流式响应体。finish_reason 恒 "stop"——中断语义走 INTERRUPT_NOTE 注
/// 记而非 "length"：length 会触发 loop 侧续写（每轮续写都开新网页会话，
/// 烧站点配额且有不可逆操作重复风险）。
pub fn completion_response(model: &str, content: &str, interrupted: bool) -> Value {
    let mut text = content.to_string();
    if interrupted {
        text.push_str(INTERRUPT_NOTE);
    }
    json!({
        "id": format!("chatcmpl-webchat-{}", chrono_millis()),
        "object": "chat.completion",
        "created": chrono_secs(),
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop",
        }],
    })
}

/// SSE chunk JSON 裸载荷（gateway `data_event` 封帧直用——不带 `data:`
/// 前缀、不带尾随换行）。
pub fn chunk_payload(model: &str, delta: Value, finish: Value) -> String {
    serde_json::to_string(&json!({
        "id": format!("chatcmpl-webchat-{}", chrono_millis()),
        "object": "chat.completion.chunk",
        "created": chrono_secs(),
        "model": model,
        "choices": [{
            "index": 0,
            "delta": delta,
            "finish_reason": finish,
        }],
    }))
    .unwrap_or_else(|_| "{}".to_string())
}

/// SSE 首块裸载荷（role 声明）。
pub fn role_chunk_payload(model: &str) -> String {
    chunk_payload(
        model,
        json!({ "role": "assistant", "content": "" }),
        Value::Null,
    )
}

/// SSE 增量裸载荷。
pub fn content_chunk_payload(model: &str, content: &str) -> String {
    chunk_payload(model, json!({ "content": content }), Value::Null)
}

/// SSE 收尾裸载荷（finish_reason=stop；interrupted 附诚实注记增量）。
pub fn finish_chunk_payload(model: &str, interrupted: bool) -> String {
    let note = if interrupted { INTERRUPT_NOTE } else { "" };
    chunk_payload(model, json!({ "content": note }), json!("stop"))
}

/// 流中错误事件裸载荷：单事件 `data: {"error": …}` 随后流终止、**不发
/// [DONE]**——消费 lane 把带 error 的 data 事件判为流错误并按数字 code
/// 分诊可重试性；而「断流无终态」会被 lane 当可重试 Timeout（假象，绝
/// 不制造）。
pub fn stream_error_payload(e: &WebChatError) -> String {
    e.openai_body().to_string()
}

fn chrono_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn chrono_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
