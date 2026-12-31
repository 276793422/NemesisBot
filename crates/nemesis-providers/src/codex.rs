//! Codex/OpenAI provider (Responses API streaming).

use crate::failover::{FailoverError, transport_error};
use crate::router::LLMProvider;
use crate::types::*;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const CODEX_DEFAULT_MODEL: &str = "gpt-5.2";
const CODEX_DEFAULT_INSTRUCTIONS: &str = "You are Codex, a coding assistant.";
const CODEX_BASE_URL: &str = "https://chatgpt.com/backend-api/codex";

/// Codex provider configuration.
/// SEC-002（BUG-20261111-068 家族 providers 侧补漏）：api_key / proxy 脱敏。
#[derive(Clone, Serialize, Deserialize)]
pub struct CodexConfig {
    pub api_key: String,
    #[serde(default)]
    pub account_id: String,
    #[serde(default)]
    pub default_model: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default = "default_true")]
    pub enable_web_search: bool,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// 出站代理 URL（代理接线修复）：http/socks5；None = 直连。
    /// 来自模型条目 `proxy` 字段经 FactoryConfig 透传；非法 URL warn 回落
    /// 直连（与 HttpProvider/Anthropic 同策略）。
    #[serde(default)]
    pub proxy: Option<String>,
    /// per-model 流式开关（stream 键）：空（auto）= 流式（默认，
    /// 墙钟根因修复的形态）；"no" = 逃生门强制非流式（body 不带 stream 字段，
    /// 等完整响应）。经 FactoryConfig.stream_mode 透传，构造期消费。
    #[serde(default)]
    pub stream_mode: String,
}

crate::debug_redact::impl_redacted_debug!(CodexConfig {
    plain {
        account_id,
        default_model,
        base_url,
        enable_web_search,
        timeout_secs,
        stream_mode,
    }
    secret {
        api_key,
    }
    opt_secret {
        proxy,
    }
});

fn default_true() -> bool {
    true
}

/// reqwest client 构造单一出口（timeout + 可选出站代理；非法代理 warn
/// 回落直连——与 HttpProvider/Anthropic 同策略）。
fn build_client(timeout_secs: u64, proxy: Option<&str>) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        // 凭据随重定向跨主机泄漏防线（与 anthropic/http_provider 同源：
        // nemesis-utils::http_redirect——同源跟随/跨源终停）。
        .redirect(nemesis_utils::http_redirect::no_cross_host_redirect_policy());
    if let Some(proxy_url) = proxy
        && !proxy_url.is_empty()
    {
        match reqwest::Proxy::all(proxy_url) {
            Ok(p) => builder = builder.proxy(p),
            Err(e) => {
                tracing::warn!(
                    // proxy 是 userinfo 凭据面（SEC-002 口径）——结构化字段
                    // 只落脱敏形态，不落原值（BUG-20261120-018：005 横扫
                    // 漏网位点；单一真相源 nemesis_utils::proxy_redact）。
                    proxy = %nemesis_utils::proxy_redact::redact_proxy_for_log(proxy_url),
                    error = %e,
                    "Codex provider: invalid proxy URL, using direct connection"
                );
            }
        }
    }
    builder.build().expect("failed to build HTTP client")
}

// P3A 超时对齐：与 anthropic/http lane 统一 600s（原 120s，
// 超时阶梯口径分裂的一半）。per-model 覆盖经模型条目 extra `timeout_secs`。
fn default_timeout() -> u64 {
    600
}

impl Default for CodexConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            account_id: String::new(),
            default_model: CODEX_DEFAULT_MODEL.to_string(),
            base_url: CODEX_BASE_URL.to_string(),
            enable_web_search: true,
            timeout_secs: 600,
            proxy: None,
            stream_mode: String::new(),
        }
    }
}

/// Codex/OpenAI Responses API provider.
pub struct CodexProvider {
    config: CodexConfig,
    client: reqwest::Client,
    token_source: Option<Box<dyn Fn() -> Result<(String, String), String> + Send + Sync>>,
}

impl CodexProvider {
    pub fn new(config: CodexConfig) -> Self {
        let client = build_client(config.timeout_secs, config.proxy.as_deref());
        Self {
            config,
            client,
            token_source: None,
        }
    }

    /// Create with a token source for OAuth token refresh.
    /// The source returns `(token, account_id)`.
    pub fn with_token_source(
        config: CodexConfig,
        token_source: Box<dyn Fn() -> Result<(String, String), String> + Send + Sync>,
    ) -> Self {
        let client = build_client(config.timeout_secs, config.proxy.as_deref());
        Self {
            config,
            client,
            token_source: Some(token_source),
        }
    }

    /// Build the Responses API request body.
    fn build_request_body(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> serde_json::Value {
        let mut input_items = Vec::new();
        let mut instructions = String::new();
        // 工具输出图缓冲（Phase 5 E2 同构，本 lane 视觉支持）：Responses wire
        // 的 function_call_output.output 必须是字符串，图不能内嵌——工具结果
        // 消息的图像 part 逐条缓冲，工具结果组结束（下一条非 tool-result
        // 元素 / 流末）时合成一条 user message（input_image）插入，图照常
        // 到达模型 vision 通路。无图像的消息流零变化（缓冲恒空，不插合成）。
        let mut pending_tool_images: Vec<ContentPart> = Vec::new();

        for msg in messages {
            let is_tool_result = msg.role == "tool" || msg.tool_call_id.is_some();
            if !is_tool_result && !pending_tool_images.is_empty() {
                // 工具结果组结束：先插合成 user 消息（图像），再排本条。
                input_items.push(codex_hoisted_image_message(&pending_tool_images));
                pending_tool_images.clear();
            }
            match msg.role.as_str() {
                "system" => {
                    // 多条 system 合并（非 last-wins 覆写）：hook 重呼会在
                    // 消息尾部追加一条 system 角色 "# Hook feedback: ..."
                    //（nemesis-agent loop/recovery.rs），覆写形态会把 persona
                    // 整个顶掉——instructions 只剩 hook 文案，模型失去身份
                    // 与行为契约。anthropic lane（system_parts 全收集合并）
                    // 与 http lane（多条 system 原样透传）都保留全部 system
                    // 内容，本 lane 是唯一覆写者——对齐合并语义。空段不拼
                    //（避免悬空分隔符，全空仍回落默认 instructions）。
                    let text = msg.content.to_text();
                    if !text.is_empty() {
                        if !instructions.is_empty() {
                            instructions.push_str("\n\n");
                        }
                        instructions.push_str(&text);
                    }
                }
                "user" => {
                    if let Some(ref tc_id) = msg.tool_call_id {
                        // function_call_output 的 output 必须是字符串：纯文本
                        // 视图（`[图片: <path>]` 标注 part 随文本保留，模型能
                        // 对应图与工具结果），图像缓冲待提升（下方合成消息）。
                        input_items.push(serde_json::json!({
                            "type": "function_call_output",
                            "call_id": tc_id,
                            "output": msg.content.to_text()
                        }));
                        buffer_image_parts(&msg.content, &mut pending_tool_images);
                    } else {
                        input_items.push(serde_json::json!({
                            "type": "message",
                            "role": "user",
                            // 视觉通路（codex lane 补齐）：带图 Parts →
                            // input_text + input_image 数组（ Responses API
                            // 官方形态）；无图保持字符串（字节不变，prompt
                            // cache 前缀不动）。
                            "content": codex_user_content_value(&msg.content)
                        }));
                    }
                }
                "assistant" => {
                    if !msg.tool_calls.is_empty() {
                        if !msg.content.is_empty() {
                            input_items.push(serde_json::json!({
                                "type": "message",
                                "role": "assistant",
                                "content": msg.content.to_prompt_text_with_image_note()
                            }));
                        }
                        for tc in &msg.tool_calls {
                            let name = tc
                                .name
                                .as_deref()
                                .or_else(|| tc.function.as_ref().map(|f| f.name.as_str()))
                                .unwrap_or("");
                            let args = tc
                                .function
                                .as_ref()
                                .map(|f| f.arguments.as_str())
                                .unwrap_or("{}");
                            input_items.push(serde_json::json!({
                                "type": "function_call",
                                "call_id": tc.id,
                                "name": name,
                                "arguments": args
                            }));
                        }
                    } else {
                        input_items.push(serde_json::json!({
                            "type": "message",
                            "role": "assistant",
                            "content": msg.content.to_prompt_text_with_image_note()
                        }));
                    }
                }
                "tool" => {
                    if let Some(ref tc_id) = msg.tool_call_id {
                        // function_call_output 的 output 必须是字符串：纯文本
                        // 视图（标注 part 随文本保留），图像缓冲待提升。
                        // 携 tool_call_id 的 user 同构（上方 user 分支）。
                        input_items.push(serde_json::json!({
                            "type": "function_call_output",
                            "call_id": tc_id,
                            "output": msg.content.to_text()
                        }));
                        buffer_image_parts(&msg.content, &mut pending_tool_images);
                    }
                }
                _ => {}
            }
        }

        if !pending_tool_images.is_empty() {
            // 流末仍挂着未提升图像（历史以工具结果收尾的罕见形态）——补插。
            input_items.push(codex_hoisted_image_message(&pending_tool_images));
        }

        let effective_instructions = if instructions.is_empty() {
            CODEX_DEFAULT_INSTRUCTIONS
        } else {
            &instructions
        };

        let mut body = serde_json::json!({
            "model": model,
            "input": input_items,
            "instructions": effective_instructions,
            "store": false,
        });

        // 流式线缆（根因修复）：非流式请求要等模型补全完才回响应
        // 头，推理型模型 + 大上下文（工作流对话生成实测 ~150s）必撞中转链路
        // 的 ~120s 墙钟超时 → 连接被掐 → 上游 502 "error sending request"，
        // bot 侧归为 Overloaded 进限流环，重试恒撞同一堵墙永不自愈。Codex
        // 官方客户端恒走流式，号池只伺候流式形态。SSE 首包秒回、事件持续
        // 流出，不受该超时约束。服务端忽略 stream 回整包 JSON 时按
        // content-type 在 chat() 走既有解析路径（字节兼容）。
        // per-model `stream` 键（同日）：默认（auto/空）流式；"no" = 逃生门
        // 强制非流式形态（body 不带 stream 字段，resp.json() 等完整响应）。
        if self.config.stream_mode != "no" {
            body["stream"] = serde_json::json!(true);
        }

        if let Some(max_tokens) = options.max_tokens {
            body["max_output_tokens"] = serde_json::json!(max_tokens);
        }

        if let Some(temp) = options.temperature {
            body["temperature"] = serde_json::json!(temp);
        }

        // reasoning_effort 翻译（空摘要根修）：Responses API 的
        // reasoning.effort 此前被本 lane 完全忽略——aux_chat_options 发的
        // "off"（关思考省输出预算，压缩摘要等杂务调用）被静默丢弃，gpt-5 系
        // 默认 effort 会把 max_output_tokens 整个烧在思考上、正文为空
        // （8192 摘要预算空文本四连）。翻译规则：统一值域六档
        // minimal/low/medium/high/xhigh/max（2026-11-09 扩档）原样透传；
        // "off" → gpt 系用 minimal（该族支持的最低档）、o 系
        // （o3*/o4*，不支持 minimal）退 low；其余未知值不发字段（不猜，
        // 对齐 anthropic lane 的 unknown 语义——留给服务端默认）。
        // 词表漂移（真机实证）：gpt-6 系已砍掉 minimal（词表
        // low/medium/high/xhigh/max），部分代理还会把 minimal 映射成 none
        // 再发上游 → 400 unsupported_value。chat() 对该类错误按上游错误
        // 信息自带的权威词表降档重试一次（见 effort_downgrade_target），
        // 不在静态翻译里按模型名猜代际——透传新档撞词表缺口也走同一自愈。
        if let Some(ref effort) = options.reasoning_effort {
            let translated = match effort.as_str() {
                "minimal" | "low" | "medium" | "high" | "xhigh" | "max" => Some(effort.as_str()),
                "off" => {
                    if model.starts_with("gpt-") {
                        Some("minimal")
                    } else {
                        Some("low")
                    }
                }
                _ => None,
            };
            if let Some(e) = translated {
                body["reasoning"] = serde_json::json!({ "effort": e });
            }
        }

        // Translate tools
        if !tools.is_empty() || self.config.enable_web_search {
            let api_tools = translate_tools_for_codex(tools, self.config.enable_web_search);
            if !api_tools.is_empty() {
                body["tools"] = serde_json::json!(api_tools);
            }
        }

        body
    }

    /// 发送 /responses 请求（chat() 主跳与 effort 降档重试跳共用同一 wire
    /// 形态——头/鉴权/错误诚实化单点，两跳不得漂移）。
    async fn send_responses_request(
        &self,
        body: &serde_json::Value,
        api_key: &str,
        account_id: &str,
        url: &str,
        model: &str,
    ) -> Result<reqwest::Response, FailoverError> {
        let mut req = self
            .client
            .post(url)
            .header("Authorization", format!("Bearer {api_key}"))
            .header("Content-Type", "application/json")
            .header("originator", "codex_cli_rs")
            .header("OpenAI-Beta", "responses=experimental");
        if !account_id.is_empty() {
            req = req.header("Chatgpt-Account-Id", account_id);
        }
        req.json(body)
            .send()
            .await
            // 诚实化：真超时→Timeout；DNS/连接拒绝/SYN 黑洞等
            // 传输错误→Unknown + "connect error: <根因链>"（此前一律伪装
            // Timeout——21s 恒定超时误导排查两天）。
            .map_err(|e| transport_error("codex", model, &e))
    }
}

/// user message content 值（codex lane 视觉支持）：
/// - 无图（`Text` 或纯 text Parts）→ 字符串文本视图，与历史 wire 字节一致
///   （prompt cache 前缀不动）；
/// - 带图 Parts → parts 数组：Text → `input_text`；Image → `input_image`
///   （Responses API 官方 user message 视觉形态，data URI / Url 原样）。
fn codex_user_content_value(content: &MessageContent) -> serde_json::Value {
    let has_image = match content {
        MessageContent::Parts(parts) => {
            parts.iter().any(|p| matches!(p, ContentPart::Image { .. }))
        }
        MessageContent::Text(_) => false,
    };
    if !has_image {
        return serde_json::Value::String(content.to_prompt_text_with_image_note());
    }
    let MessageContent::Parts(parts) = content else {
        return serde_json::Value::String(content.to_prompt_text_with_image_note());
    };
    serde_json::Value::Array(
        parts
            .iter()
            .map(|p| match p {
                ContentPart::Text { text } => {
                    serde_json::json!({ "type": "input_text", "text": text })
                }
                ContentPart::Image { image, detail } => codex_input_image_value(image, *detail),
            })
            .collect(),
    )
}

/// `ContentPart::Image` → Responses API `input_image` 值（平铺形态——
/// 与 chat/completions 的嵌套 `image_url` 对象不同，Responses 的
/// image_url 是平铺字符串；Base64 → data URI，Url 原样；detail 透传）。
fn codex_input_image_value(image: &ImageSource, detail: Option<ImageDetail>) -> serde_json::Value {
    let url = match image {
        ImageSource::Url(u) => u.clone(),
        ImageSource::Base64 { media_type, data } => format!("data:{media_type};base64,{data}"),
    };
    let mut v = serde_json::json!({ "type": "input_image", "image_url": url });
    if let Some(d) = detail {
        v["detail"] = serde_json::json!(d);
    }
    v
}

/// 工具结果消息的图像 part 入缓冲（提升机制，见 build_request_body 注释）。
fn buffer_image_parts(content: &MessageContent, buf: &mut Vec<ContentPart>) {
    if let MessageContent::Parts(parts) = content {
        buf.extend(
            parts
                .iter()
                .filter(|p| matches!(p, ContentPart::Image { .. }))
                .cloned(),
        );
    }
}

/// 工具结果组结束的合成 user message：`[工具输出图片]` 标注 + 全部缓冲图像
/// 的 input_image（与 HttpCompat hoisting 语义一致——多图并一条合成消息）。
fn codex_hoisted_image_message(images: &[ContentPart]) -> serde_json::Value {
    let mut content = vec![serde_json::json!({
        "type": "input_text",
        "text": "[工具输出图片]",
    })];
    content.extend(images.iter().map(|p| match p {
        ContentPart::Text { text } => {
            serde_json::json!({ "type": "input_text", "text": text })
        }
        ContentPart::Image { image, detail } => codex_input_image_value(image, *detail),
    }));
    serde_json::json!({
        "type": "message",
        "role": "user",
        "content": content,
    })
}

/// Result of resolving a model name for the Codex backend.
#[derive(Debug, Clone)]
pub struct ResolvedCodexModel {
    /// The resolved model name.
    pub model: String,
    /// If non-empty, explains why the original model was replaced with a fallback.
    pub fallback_reason: String,
}

/// Resolve a model name for the Codex backend, returning both the resolved
/// model and an optional fallback reason.
///
/// This is the public equivalent of the internal resolve logic with
/// additional diagnostic information about why a model was mapped to a fallback.
///
/// # Logic
/// 1. Empty model -> default (`gpt-5.2`), reason "empty model"
/// 2. `openai/` prefix -> strip it
/// 3. Any other namespace (`vendor/model`) -> default, reason "non-openai model namespace"
/// 4. Unsupported prefixes (claude, gemini, deepseek, etc.) -> default, reason "unsupported model prefix"
/// 5. Supported families (`gpt-*`, `o3*`, `o4*`) -> pass through, no reason
/// 6. Anything else -> default, reason "unsupported model family"
pub fn resolve_codex_model(model: &str) -> ResolvedCodexModel {
    let m = model.trim().to_lowercase();
    if m.is_empty() {
        return ResolvedCodexModel {
            model: CODEX_DEFAULT_MODEL.to_string(),
            fallback_reason: "empty model".to_string(),
        };
    }

    // Strip openai/ prefix
    let m = if let Some(stripped) = m.strip_prefix("openai/") {
        stripped
    } else if m.contains('/') {
        return ResolvedCodexModel {
            model: CODEX_DEFAULT_MODEL.to_string(),
            fallback_reason: "non-openai model namespace".to_string(),
        };
    } else {
        &m
    };

    // Unsupported model prefixes
    let unsupported = [
        "glm",
        "claude",
        "anthropic",
        "gemini",
        "google",
        "moonshot",
        "kimi",
        "qwen",
        "deepseek",
        "llama",
        "meta-llama",
        "mistral",
        "grok",
        "xai",
        "zhipu",
    ];
    for prefix in &unsupported {
        if m.starts_with(prefix) {
            return ResolvedCodexModel {
                model: CODEX_DEFAULT_MODEL.to_string(),
                fallback_reason: "unsupported model prefix".to_string(),
            };
        }
    }

    if m.starts_with("gpt-") || m.starts_with("o3") || m.starts_with("o4") {
        return ResolvedCodexModel {
            model: m.to_string(),
            fallback_reason: String::new(),
        };
    }

    ResolvedCodexModel {
        model: CODEX_DEFAULT_MODEL.to_string(),
        fallback_reason: "unsupported model family".to_string(),
    }
}

/// Translate tool definitions for the Codex/Responses API format.
fn translate_tools_for_codex(
    tools: &[ToolDefinition],
    enable_web_search: bool,
) -> Vec<serde_json::Value> {
    let mut result = Vec::new();

    for t in tools {
        if t.tool_type != "function" {
            continue;
        }
        // Skip web_search if we add it ourselves
        if enable_web_search && t.function.name.eq_ignore_ascii_case("web_search") {
            continue;
        }
        let mut ft = serde_json::json!({
            "type": "function",
            "name": t.function.name,
            "parameters": t.function.parameters,
            "strict": false,
        });
        if !t.function.description.is_empty() {
            ft["description"] = serde_json::json!(t.function.description);
        }
        result.push(ft);
    }

    if enable_web_search {
        result.push(serde_json::json!({
            "type": "web_search"
        }));
    }

    result
}

/// reasoning summary 提取（思考链形态④，家族纯函数——定位是可测试性，非跨
/// lane 复用）：`output[]` 中 `type=="reasoning"` 条目的 `summary[].text`
/// 非空段拼接（服务端摘要，部分请求参数下不回传 = None 诚实）。非流式响应
/// 与流式终态 `response` 对象同构（`parse_sse_text` 终态事件直送本解析器
/// 同一函数），一处修复两条通路。
fn reasoning_from_output(output: &[serde_json::Value]) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for item in output {
        if item.get("type").and_then(|t| t.as_str()) != Some("reasoning") {
            continue;
        }
        if let Some(summary) = item.get("summary").and_then(|s| s.as_array()) {
            for s in summary {
                if let Some(text) = s.get("text").and_then(|t| t.as_str())
                    && !text.trim().is_empty()
                {
                    parts.push(text.to_string());
                }
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

/// Parse the Codex Responses API response.
fn parse_codex_response(data: &serde_json::Value) -> LLMResponse {
    let mut content = String::new();
    let mut tool_calls = Vec::new();

    if let Some(output) = data.get("output").and_then(|o| o.as_array()) {
        for item in output {
            match item.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                "message" => {
                    if let Some(content_arr) = item.get("content").and_then(|c| c.as_array()) {
                        for c in content_arr {
                            if c.get("type").and_then(|t| t.as_str()) == Some("output_text")
                                && let Some(text) = c.get("text").and_then(|t| t.as_str())
                            {
                                content.push_str(text);
                            }
                        }
                    }
                }
                "function_call" => {
                    let id = item
                        .get("call_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let arguments_str = item
                        .get("arguments")
                        .and_then(|v| v.as_str())
                        .unwrap_or("{}");

                    let arguments: HashMap<String, serde_json::Value> =
                        serde_json::from_str(arguments_str).unwrap_or_else(|_| {
                            let mut m = HashMap::new();
                            m.insert(
                                "raw".to_string(),
                                serde_json::Value::String(arguments_str.to_string()),
                            );
                            m
                        });

                    tool_calls.push(ToolCall {
                        id,
                        call_type: Some("function_call".to_string()),
                        function: Some(FunctionCall {
                            name: name.clone(),
                            arguments: arguments_str.to_string(),
                        }),
                        name: Some(name),
                        arguments: Some(arguments),
                    });
                }
                // reasoning 条目不走 content 累积——summary 由
                // reasoning_from_output 统一收进 reasoning_content。
                _ => {}
            }
        }
    }

    // reasoning summary（流式终态对象与非流式同构，共用此提取）。
    let reasoning_content = data
        .get("output")
        .and_then(|o| o.as_array())
        .and_then(|output| reasoning_from_output(output));

    let finish_reason = if data.get("status").and_then(|s| s.as_str()) == Some("incomplete") {
        "length"
    } else if !tool_calls.is_empty() {
        "tool_calls"
    } else {
        "stop"
    };

    let usage = if let Some(u) = data.get("usage") {
        // 服务器可控 i64 负值钳 0（BUG-20261119-175 饱和加同族，与 http lane
        // extract_usage 同口径）：敌意/故障端点负报数不流入计价。
        let prompt_raw = u
            .get("input_tokens")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .max(0);
        let completion = u
            .get("output_tokens")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .max(0);
        // Responses API 的 input_tokens 含 input_tokens_details.cached_tokens
        // （子集语义，与 chat/completions 的 prompt_tokens 同族）。归一到
        // Anthropic 语义（账本不变量）：prompt = 非缓存纯输入，缓存读单列
        // ——落账/聚合/预算链路统一按 input+cache_read 还原总量，计价公式
        // plain=input 直接相乘，缓存折扣不再丢失。
        let cached = u
            .get("input_tokens_details")
            .and_then(|d| d.get("cached_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .clamp(0, prompt_raw.max(0));
        let prompt = prompt_raw - cached;
        // Responses API 的 output_tokens 含 output_tokens_details.reasoning_tokens
        // （子集语义，B74）——缺报 None，负报钳 0。
        let reasoning = u
            .get("output_tokens_details")
            .and_then(|d| d.get("reasoning_tokens"))
            .and_then(|v| v.as_i64())
            .map(|v| v.max(0));
        Some(UsageInfo {
            prompt_tokens: prompt,
            completion_tokens: completion,
            // 饱和加：usage 数字服务器可控 i64（BUG-20261119-175 同族）。
            total_tokens: prompt_raw.saturating_add(completion),
            cached_tokens: Some(cached),
            cache_creation_tokens: None,
            cache_read_tokens: Some(cached),
            reasoning_tokens: reasoning,
        })
    } else {
        None
    };

    LLMResponse {
        content,
        tool_calls,
        finish_reason: finish_reason.to_string(),
        usage,
        reasoning_content,
        extra: HashMap::new(),
        raw_request_body: None,
        raw_response_body: None,
    }
}

/// SSE 单事件块的处理结果。
#[derive(Debug, Clone, PartialEq)]
enum SseOutcome {
    /// `response.completed` / `response.incomplete`——携带最终 response 对象
    /// （与非流式响应体同构，可直送 `parse_codex_response`）。
    Finished(serde_json::Value),
    /// `response.failed` / `error`——上游显式失败，携**完整事件载荷**
    /// （2026-11-17 治本批：此前只携 message 文案丢 code/status——统一
    /// 分类入口 `classify_stream_error_payload` 需要整个事件做码探测）。
    Failed(serde_json::Value),
    /// 中间事件（response.created / in_progress / output_text.delta 等）继续收。
    Continue,
}

/// 拼接单个 SSE 事件块内的全部 `data:` 行（`event:`/`id:` 行忽略，CRLF 容错），
/// JSON 解析失败或空块返回 None（心跳注释行等静默跳过）。
fn parse_sse_block(block: &str) -> Option<serde_json::Value> {
    let mut data = String::new();
    for line in block.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("data:") {
            data.push_str(rest.trim_start());
        }
    }
    if data.is_empty() {
        return None;
    }
    serde_json::from_str(&data).ok()
}

/// 按事件 type 分派（单事件语义抽出便于单测）。
fn handle_sse_event(ev: &serde_json::Value) -> SseOutcome {
    match ev.get("type").and_then(|t| t.as_str()).unwrap_or("") {
        "response.completed" | "response.incomplete" => SseOutcome::Finished(
            ev.get("response")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        ),
        "response.failed" | "error" => SseOutcome::Failed(ev.clone()),
        _ => SseOutcome::Continue,
    }
}

/// 200-包装错误诚实化（对齐 http lane 2026-09-17 CC Switch 根修与
/// anthropic lane content-array 守卫）：部分网关对未知路径/上游故障回
/// HTTP 200 + 合法 JSON 错误体（实测形态 {"code":500,"msg":"404 NOT_FOUND"}）。
/// Responses wire 的合法 200 响应体必带 output 数组（空数组 = 合法空响应，
/// 既有测试钉住）；error 字段在场或 output 缺席/非数组 → 上游真相被吞成
/// 静默空成功（content=""/finish=stop），现响亮报 Format 带 body 摘要。
/// 消费点：decode_codex_response（非流式 JSON 臂）与 parse_sse_text
/// （response.completed/incomplete 终态臂）——同一谓词两处共用。
fn codex_200_guard(data: &serde_json::Value, raw_excerpt: &str) -> Result<(), FailoverError> {
    if data.get("error").is_some_and(|e| !e.is_null()) {
        return Err(FailoverError::Format {
            provider: "codex".to_string(),
            message: format!("error body with HTTP 200: {raw_excerpt}"),
        });
    }
    if data.get("output").and_then(|o| o.as_array()).is_none() {
        return Err(FailoverError::Format {
            provider: "codex".to_string(),
            message: format!("HTTP 200 response body missing output array: {raw_excerpt}"),
        });
    }
    Ok(())
}

/// 解析完整 SSE 文本流（聚合模式：找终态事件出结果）。
/// 流自然结束仍无终态事件（中途断流）= 补全不完整，按 Timeout 计——
/// 诚实不可交付，且重试环可安全重抽。
fn parse_sse_text(text: &str, model: &str) -> Result<crate::types::LLMResponse, FailoverError> {
    // 事件分隔符按协议是空行；规范行终止 LF/CR/CRLF 三态逐行独立
    //（判定逻辑单一真相源在 stream_util::next_event_boundary）。
    let mut rest = text;
    while !rest.is_empty() {
        let (block, next): (&str, &str) = match crate::stream_util::next_event_boundary(rest) {
            Some((pos, sep)) => (&rest[..pos], &rest[pos + sep..]),
            None => (rest, ""),
        };
        rest = next;
        let Some(ev) = parse_sse_block(block) else {
            continue;
        };
        match handle_sse_event(&ev) {
            SseOutcome::Finished(response) => {
                // 终态载荷同过 200-guard（codex_200_guard）：网关把错误
                // 包成 completed 事件（response 对象缺 output/error 在场）
                // 时上游真相不静默——空 output 数组仍合法放行。
                let excerpt = serde_json::to_string(&response)
                    .unwrap_or_else(|_| "<unserializable response>".to_string());
                codex_200_guard(&response, &excerpt.chars().take(200).collect::<String>())?;
                return Ok(parse_codex_response(&response));
            }
            SseOutcome::Failed(ev) => {
                // 流内 failed/error 事件经 `classify_stream_error_payload`
                // 统一入口（码探测 → type 枚举 → 文案兜底；2026-11-17 治本
                // 批）——此前只抽 message 文案丢 code/status，`Failed` 只携
                // String。根因文案随日志保留（RateLimit/Auth 等变体槽位无
                // message，Display 不含上游原文）。
                let log_msg = ev
                    .pointer("/response/error/message")
                    .or_else(|| ev.pointer("/response/status"))
                    .or_else(|| ev.get("message"))
                    .and_then(|m| m.as_str())
                    .unwrap_or("upstream reported response.failed");
                tracing::warn!(
                    provider = "codex",
                    model = %model,
                    error_message = %log_msg,
                    "[Provider] Codex SSE stream failed"
                );
                let excerpt = serde_json::to_string(&ev)
                    .unwrap_or_else(|_| "upstream SSE failed event (unserializable)".to_string());
                return Err(crate::failover::classify_stream_error_payload(
                    &ev,
                    "codex",
                    model,
                    format!(
                        "upstream SSE failed event: {}",
                        excerpt.chars().take(200).collect::<String>()
                    ),
                ));
            }
            SseOutcome::Continue => {}
        }
    }
    Err(FailoverError::Timeout {
        provider: "codex".to_string(),
        model: model.to_string(),
    })
}

/// SSE 聚合解析入口：读完整事件流文本后走 `parse_sse_text`。
/// 本接口（`chat()`）本就等完整补全才返回，增量处理无收益；关键在请求侧
/// `stream: true` 让响应头/事件块持续到达，绕开中转链路的墙钟超时。
/// `deadline` = 读侧绝对墙钟线（`body_cap::read_deadline`）——SSE 聚合读
/// 走 `chunk()` 循环，client 级 `.timeout()` 不兜底（NB-123），到线即
/// Timeout（可重试/可故障转移）。
async fn parse_sse_response(
    resp: reqwest::Response,
    model: &str,
    deadline: Option<tokio::time::Instant>,
) -> Result<crate::types::LLMResponse, FailoverError> {
    // 中途断流：客户端超时→Timeout；其余读错误诚实携带根因链（同 send 臂）。
    // 成功体有帽（BUG-20261115-024）：超限中途断开→Unknown + 前缀锚（可重试）。
    let text = crate::body_cap::read_success_body_deadline(resp, deadline, "codex", model).await?;
    parse_sse_text(&text, model)
}

/// 响应解码（自 chat() 抽出，effort 降档重试跳复用同一分派）。
/// Content-type 分派（流式线缆）：SSE 走聚合解析；
/// application/json（服务端忽略 stream 回整包）走既有 json 路径。
/// `deadline` 语义见 [`parse_sse_response`]（NB-123 同族收口）。
async fn decode_codex_response(
    resp: reqwest::Response,
    model: &str,
    deadline: Option<tokio::time::Instant>,
) -> Result<LLMResponse, FailoverError> {
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if content_type.contains("text/event-stream") {
        return parse_sse_response(resp, model, deadline).await;
    }

    // body 读取与 JSON 解析拆分：resp.json() 一步把
    // 传输失败与解析失败混归 Format——body 中途断连伪装格式错误（不可
    // 重试），fallback 链直接终止不轮转（本文件 parse_sse_response 的
    // SSE 聚合路径早已 transport_error，此路径此前未对齐）。现传输失败
    // →transport_error（可重试）；解析失败→Format 带 body 摘要。
    // 成功体有帽（BUG-20261115-024）：超限中途断开→Unknown + 前缀锚。
    let raw = crate::body_cap::read_success_body_deadline(resp, deadline, "codex", model).await?;
    let data: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| FailoverError::Format {
            provider: "codex".to_string(),
            message: format!(
                "invalid JSON body: {} | body: {}",
                e,
                raw.chars().take(200).collect::<String>()
            ),
        })?;

    codex_200_guard(&data, &raw.chars().take(200).collect::<String>())?;
    Ok(parse_codex_response(&data))
}

/// effort 词表自愈降档目标（真机实证）：gpt-6 系词表已变为
/// low/medium/high/xhigh/max（minimal 被砍；部分代理还会把 minimal 映射成
/// none 再发上游），上游 400 unsupported_value 的 message 自带权威词表
///（"Supported values are: 'low',... 'max'."）。从错误里解析词表、按已知
/// 档位排序取最低档作为降档目标。非本类错误 / 缺词表句 / 首跳未发
/// reasoning.effort / 当前已是最低档（无从降档且防循环）→ None（诚实失败，
/// 不猜）。词表真相源交给服务端，不在代码里按模型名猜代际。
fn effort_downgrade_target(body: &serde_json::Value, error_text: &str) -> Option<String> {
    let current = body
        .get("reasoning")
        .and_then(|r| r.get("effort"))
        .and_then(|e| e.as_str())
        .map(str::to_string)?;
    // 错误形态闸：error.code=unsupported_value + error.param=reasoning.effort
    //（cc-switch 包装层与 OpenAI 直连都保留这两键）。
    let parsed: serde_json::Value = serde_json::from_str(error_text).ok()?;
    let err = parsed.get("error")?;
    if err.get("code").and_then(|c| c.as_str()) != Some("unsupported_value") {
        return None;
    }
    if err.get("param").and_then(|p| p.as_str()) != Some("reasoning.effort") {
        return None;
    }
    let message = err.get("message").and_then(|m| m.as_str())?;
    let idx = message.find("Supported values are:")?;
    // 引号内段提取：按 ' 切分后奇数段即档名（跳过首段前缀、隔段取值）。
    let tail = &message[idx + "Supported values are:".len()..];
    let rank = |e: &str| match e {
        "minimal" => 0,
        "low" => 1,
        "medium" => 2,
        "high" => 3,
        "xhigh" => 4,
        "max" => 5,
        _ => 99, // 未知档不选（未来新档名出现时宁可失败也不瞎降）
    };
    tail.split('\'')
        .skip(1)
        .step_by(2)
        .filter(|s| rank(s) < 99)
        .min_by_key(|s| rank(s))
        .map(str::to_string)
        .filter(|lowest| lowest != &current)
}

#[async_trait]
impl LLMProvider for CodexProvider {
    async fn chat(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        let resolved_model = if model.is_empty() {
            &self.config.default_model
        } else {
            model
        };
        let resolved = resolve_codex_model(resolved_model);
        // 静默替换可观测化（BUG-20261212-071）：protocol="responses" 开放
        // 自定义 api_base 后，非 gpt/o3/o4 模型名（自建端点自有命名）在此
        // 被无声换成默认模型发往用户端点——fallback_reason 此前被整体丢弃
        // 零观测。替换语义本身是钉住的契约（Responses 官方 lane 只认
        // gpt/o3/o4 族），保留行为、只补 warn。
        if !resolved.fallback_reason.is_empty() {
            tracing::warn!(
                provider = "codex",
                requested = %resolved_model,
                wire_model = %resolved.model,
                reason = %resolved.fallback_reason,
                "[Provider] codex lane substituted requested model — wire request will use the substituted name"
            );
        }
        let resolved_model = resolved.model;

        let (api_key, account_id) = if let Some(ref ts) = self.token_source {
            ts().map_err(|_| FailoverError::Auth {
                provider: "codex".to_string(),
                model: resolved_model.clone(),
                status: 0,
            })?
        } else {
            (self.config.api_key.clone(), self.config.account_id.clone())
        };

        let url = format!("{}/responses", self.config.base_url.trim_end_matches('/'));
        let body = self.build_request_body(messages, tools, &resolved_model, options);

        let resp = self
            .send_responses_request(&body, &api_key, &account_id, &url, &resolved_model)
            .await?;

        let status = resp.status().as_u16();
        if status >= 400 {
            // 先取 Retry-After 头再消费 body（text() 按值拿走 resp）。
            let retry_after = crate::failover::retry_after_from_headers(resp.headers());
            let text = nemesis_utils::http_cap::read_error_body(resp).await;
            // effort 词表自愈（真机实证）：gpt-6 系砍掉 minimal
            // 后首跳 off→minimal 撞 400 unsupported_value；上游错误信息自带
            // 权威词表，按其最低档降档重试一次（仅此一跳，不循环——重试跳
            // 再错即诚实上报）。
            if status == 400
                && let Some(lowest) = effort_downgrade_target(&body, &text)
            {
                let mut retry_body = body.clone();
                retry_body["reasoning"] = serde_json::json!({ "effort": lowest });
                let resp2 = self
                    .send_responses_request(
                        &retry_body,
                        &api_key,
                        &account_id,
                        &url,
                        &resolved_model,
                    )
                    .await?;
                let status2 = resp2.status().as_u16();
                if status2 >= 400 {
                    let retry_after2 = crate::failover::retry_after_from_headers(resp2.headers());
                    let text2 = nemesis_utils::http_cap::read_error_body(resp2).await;
                    return Err(FailoverError::classify_http_error_body(
                        "codex",
                        &resolved_model,
                        status2,
                        &text2,
                        retry_after2,
                    ));
                }
                return decode_codex_response(
                    resp2,
                    &resolved_model,
                    // 重试跳复用同一读侧墙钟线（effort 降档重试与主跳同约束）。
                    crate::body_cap::read_deadline(self.config.timeout_secs),
                )
                .await;
            }
            return Err(FailoverError::classify_http_error_body(
                "codex",
                &resolved_model,
                status,
                &text,
                retry_after,
            ));
        }

        decode_codex_response(
            resp,
            &resolved_model,
            // 读侧墙钟（NB-123 同族收口）：SSE 聚合/JSON 两臂的 chunk() 读
            // 循环 client 级 .timeout() 不兜底，到线即 Timeout（可重试）。
            crate::body_cap::read_deadline(self.config.timeout_secs),
        )
        .await
    }

    fn stream_preferred(&self, _model: &str) -> bool {
        // 与 chat() 的内部切换同判据（226 行）：codex lane auto = 流式
        // （stream 键语义——上游排队墙钟根因修复形态），显式
        // no 才非流式。
        self.config.stream_mode != "no"
    }

    fn default_model(&self) -> &str {
        &self.config.default_model
    }

    fn name(&self) -> &str {
        "codex"
    }
}

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;
