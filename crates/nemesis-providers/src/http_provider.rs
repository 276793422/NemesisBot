//! HTTP-based LLM provider (OpenAI-compatible).

use crate::failover::FailoverError;
use crate::router::LLMProvider;
use crate::types::*;
use async_trait::async_trait;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Extract UsageInfo from a usage JSON value, including cached token metrics.
///
/// 账本不变量：`prompt_tokens` 归一为**非缓存纯输入**（Anthropic 语义），
/// 缓存读单列 `cache_read_tokens`。OpenAI/DeepSeek 族 wire 的 prompt/input
/// 均含缓存（子集语义），此处统一剥出；miss 段就是普通输入——OpenAI 族
/// 没有缓存写概念，恒不落 `cache_creation_tokens`（Anthropic 族除外）。
///
/// BUG-20261104-389：这是 OpenAI chat/completions 形态 usage 归一的**单一
/// 真相源**——openai_compat lane 的 `parse_response` 委托本函数（此前它自带
/// 第三份裸减法归一，缺 `.clamp(0, prompt_raw.max(0))` 守卫，畸形上游
/// cached > prompt_raw 时落负 prompt_tokens 记账；同族两处
/// （本函数 DeepSeek/OpenAI 臂 + codex lane Responses 形态）均有守卫）。
pub(crate) fn extract_usage(u: &serde_json::Value) -> UsageInfo {
    // 服务器可控 i64 同款敌意防御（BUG-20261119-175 饱和加同族）：负数
    // token 数不许流入计价——prompt/completion 负值钳 0；total 缺席或负值
    // 时以钳后 prompt+completion 饱和加兜底（部分中继只报两项不报 total，
    // 落 0 会把真实用量记成零）。
    let prompt_raw = u["prompt_tokens"].as_i64().unwrap_or(0).max(0);
    let completion_raw = u["completion_tokens"].as_i64().unwrap_or(0).max(0);

    // DeepSeek: prompt_cache_hit_tokens + prompt_cache_miss_tokens
    // （miss 段可由 prompt - hit 推导，不单独读取）
    let ds_hit = u.get("prompt_cache_hit_tokens").and_then(|v| v.as_i64());

    // OpenAI: usage.prompt_tokens_details.cached_tokens
    let oai_cached = u
        .get("prompt_tokens_details")
        .and_then(|d| d.get("cached_tokens"))
        .and_then(|v| v.as_i64());

    // Anthropic: cache_creation_input_tokens + cache_read_input_tokens
    let ant_creation = u
        .get("cache_creation_input_tokens")
        .and_then(|v| v.as_i64());
    let ant_read = u.get("cache_read_input_tokens").and_then(|v| v.as_i64());

    // OpenAI: usage.completion_tokens_details.reasoning_tokens（B74）。
    // completion_tokens 的子集（非加法项）——原样透传，缺报 = None。
    let reasoning = u
        .get("completion_tokens_details")
        .and_then(|d| d.get("reasoning_tokens"))
        .and_then(|v| v.as_i64())
        .map(|v| v.max(0));

    let (plain_prompt, cached, creation, read) = if let Some(hit) = ds_hit {
        // DeepSeek: prompt = hit + miss → 剥出 hit；miss 归普通输入。
        let hit = hit.clamp(0, prompt_raw.max(0));
        (prompt_raw - hit, Some(hit), None, Some(hit))
    } else if let Some(c) = oai_cached {
        // OpenAI: prompt_tokens 含 cached_tokens（子集）→ 同上剥出。
        let c = c.clamp(0, prompt_raw.max(0));
        (prompt_raw - c, Some(c), None, Some(c))
    } else if ant_creation.is_some() || ant_read.is_some() {
        // Anthropic: prompt_tokens 原生即非缓存纯输入，不动；读写单列（BUG-20261203-004：负报数钳 0）。
        (
            prompt_raw,
            None,
            ant_creation.map(|v| v.max(0)),
            ant_read.map(|v| v.max(0)),
        )
    } else {
        (prompt_raw, None, None, None)
    };

    UsageInfo {
        prompt_tokens: plain_prompt,
        completion_tokens: completion_raw,
        total_tokens: {
            let declared = u["total_tokens"].as_i64().unwrap_or(-1);
            if declared >= 0 {
                declared
            } else {
                plain_prompt.saturating_add(completion_raw)
            }
        },
        cached_tokens: cached,
        cache_creation_tokens: creation,
        cache_read_tokens: read,
        reasoning_tokens: reasoning,
    }
}

/// OpenAI wire `message.content` 文本提取（非流式解析出口）：string 直返；
/// 数组形态（部分兼容网关/多模态桥回 parts 数组——spec 外但实测存在）拼接
/// text 部分，拼接约定与 `MessageContent::to_text` 同款 `\n`；null（工具
/// 调用-only 响应的合法形态）/其他形态 → ""。此前 `as_str()` 对数组落
/// None → 模型真实产出静默丢成空串（finish=stop 空回复）。
fn content_text_from_wire(v: &serde_json::Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    if let Some(arr) = v.as_array() {
        return arr
            .iter()
            .filter_map(|p| p.get("text").and_then(|t| t.as_str()))
            .collect::<Vec<_>>()
            .join("\n");
    }
    String::new()
}

/// 文本形态工具调用修复（DSML/```json/XML 伪工具调用）——启发式恢复 +
/// 白名单过滤（BUG-20261025-16：恢复名必须 ∈ 本请求 tools，全滤空 = 维持
/// 原状宁可不修复不可误修复），恢复成功强改 finish_reason="tool_calls"。
/// 返回 true = 发生了修复。
///
/// 三条消费路径共用（单一真相源，BUG-20261106-007）：
/// - HttpProvider `chat()` 非流式解析出口；
/// - HttpProvider `chat()` `stream=yes` 内部流式化聚合出口；
/// - nemesis-web llm_bridge `chat_streamed` 真流式聚合分支（agent loop
///   对 stream=yes 模型的生产主路径；fallback_non_stream 走 `chat()` 已含）。
pub fn repair_text_tool_calls(
    provider: &str,
    model: &str,
    content: &str,
    tool_calls: &mut Vec<ToolCall>,
    finish_reason: &mut String,
    tools: &[ToolDefinition],
) -> bool {
    if !tool_calls.is_empty() || content.is_empty() {
        return false;
    }
    let repaired = crate::tool_call_repair::repair_tool_calls_in_whitelist(content, tools);
    if repaired.is_empty() {
        return false;
    }
    tracing::info!(
        provider = %provider,
        model = %model,
        repaired_count = repaired.len(),
        "[Provider] tool-call repair: recovered tool call(s) from content"
    );
    *tool_calls = repaired;
    *finish_reason = "tool_calls".to_string();
    true
}

/// 块内全部 data: 行载荷（按行保序）。SSE 规范 `data` 字段名后的空格
/// 可选——两种形态都识别；此前只认 `"data: "` 带空格形态，无空格上游
/// （合规服务存在）事件全被跳过 → 流式回复静默变空。
/// SSE 事件块的 data 载荷：块内全部 `data:` 行按 SSE 规范拼接为单一载荷
/// （每行值后接换行；单行形态与逐行解析字节等价）。逐行独立解析会把按行
/// 拆分发送的 JSON（pretty-print SSE 形态）拆成多个不完整载荷——from_str
/// 失败 continue **静默丢内容**；anthropic/codex lane 同位逻辑本就是拼接
/// 语义，本函数收口三 lane 一致。返回 None = 无 data 行（心跳/注释块）。
/// 用 `for data in data_payload(&block)` 消费（Option IntoIterator 惯用法）。
fn data_payload(block: &str) -> Option<String> {
    let mut data = String::new();
    for line in block.lines() {
        let line = line.trim();
        if let Some(rest) = line
            .strip_prefix("data: ")
            .or_else(|| line.strip_prefix("data:"))
        {
            data.push_str(rest);
            data.push('\n');
        }
    }
    if data.is_empty() { None } else { Some(data) }
}

/// HTTP provider configuration.
/// SEC-002（BUG-20261111-068 家族 providers 侧补漏）：api_key / proxy /
/// headers（可带 Authorization 类私有凭据头，map 整体脱敏）。
#[derive(Clone, Serialize, Deserialize)]
pub struct HttpProviderConfig {
    pub name: String,
    pub base_url: String,
    pub api_key: String,
    #[serde(default)]
    pub default_model: String,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Optional HTTP proxy URL (e.g. "http://proxy:8080", "socks5://proxy:1080").
    #[serde(default)]
    pub proxy: Option<String>,
    /// If true, preserve the provider prefix in model names (e.g. "openrouter/model").
    #[serde(default)]
    pub preserve_prefix: bool,
    /// per-model 流式开关（2026-10-13 stream 键）：空（auto）= 维持非流式
    /// （现状）；"yes" = `chat()` 内部走流式（聚合固有 `chat_stream`，对外
    /// 签名不变）——非流式请求等完整补全才回响应头，推理型模型 + 大上下文
    /// 会撞中转链路 ~120s 墙钟（gpt-5.6-sol 风暴根因，openai 兼容 lane 同墙）。
    /// 经 FactoryConfig.stream_mode 透传，构造期消费。
    #[serde(default)]
    pub stream_mode: String,
    /// per-model 请求体逃生舱（2026-11-09 extra_body 键，U1 强度翻译配套）：
    /// 模型条目 extra 的 `extra_body`（对象）。构造请求体末段浅合并到 body
    /// 顶层——显式键 > effort 自动翻译（用户意志最大），可填任意厂商私有
    /// 参数（不止思考）。缺省 Null = 零合并（请求体字节与现网一致）。
    #[serde(default)]
    pub extra_body: serde_json::Value,
}

crate::debug_redact::impl_redacted_debug!(HttpProviderConfig {
    plain {
        name,
        base_url,
        default_model,
        timeout_secs,
        preserve_prefix,
        stream_mode,
        extra_body,
    }
    secret {
        api_key,
    }
    opt_secret {
        proxy,
    }
    secret_map {
        headers,
    }
});

// P3A 超时对齐（2026-09-12）：serde 缺省与 factory 显式值统一 600s
// （原 120s——评审 LLM 连续 120s 超时根因的 http 分支）。
fn default_timeout() -> u64 {
    600
}

/// OpenAI-compatible HTTP LLM provider.
pub struct HttpProvider {
    config: HttpProviderConfig,
    client: reqwest::Client,
}

impl HttpProvider {
    pub fn new(config: HttpProviderConfig) -> Self {
        tracing::info!(
            name = %config.name,
            base_url = %config.base_url,
            default_model = %config.default_model,
            timeout_secs = config.timeout_secs,
            "[Provider] Initialized HTTP provider"
        );
        let mut builder = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(config.timeout_secs))
            // 凭据随重定向跨主机泄漏防线（nemesis-utils::http_redirect 单一
            // 真相源——同源跟随/跨源终停；自定义 extra headers 同样不在
            // reqwest 剥离名单）。
            .redirect(nemesis_utils::http_redirect::no_cross_host_redirect_policy());

        // Configure HTTP proxy if specified.
        if let Some(ref proxy_url) = config.proxy {
            match reqwest::Proxy::all(proxy_url) {
                Ok(proxy) => {
                    builder = builder.proxy(proxy);
                    tracing::info!(
                        provider = %config.name,
                        // proxy 是 userinfo 凭据面（SEC-002 口径）——Ok 臂
                        // 同样只落脱敏形态（BUG-20261120-018：005 横扫漏网
                        // 位点；单一真相源 nemesis_utils::proxy_redact）。
                        proxy = %nemesis_utils::proxy_redact::redact_proxy_for_log(proxy_url),
                        "HTTP provider using proxy"
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        provider = %config.name,
                        proxy = %nemesis_utils::proxy_redact::redact_proxy_for_log(proxy_url),
                        error = %e,
                        "Failed to configure proxy, using direct connection"
                    );
                }
            }
        }

        let client = builder.build().expect("failed to build HTTP client");
        Self { config, client }
    }

    /// Normalize model name for API compatibility.
    ///
    /// Handles common provider-specific model naming conventions:
    /// - Strips "provider/" prefix (e.g. "openai/gpt-4" → "gpt-4")
    /// - Maps aliases (e.g. "gpt4" → "gpt-4")
    pub fn normalize_model(model: &str) -> String {
        let model = model.trim();

        // Strip provider prefix if present (e.g. "openai/gpt-4" → "gpt-4")
        let model = if let Some(slash_pos) = model.find('/') {
            &model[slash_pos + 1..]
        } else {
            model
        };

        // Common alias normalization
        match model {
            "gpt4" => "gpt-4".to_string(),
            "gpt4o" => "gpt-4o".to_string(),
            "gpt4-turbo" => "gpt-4-turbo".to_string(),
            "gpt35-turbo" => "gpt-3.5-turbo".to_string(),
            "claude3" => "claude-3-sonnet-20240229".to_string(),
            "claude3-opus" => "claude-3-opus-20240229".to_string(),
            "claude3-sonnet" => "claude-3-sonnet-20240229".to_string(),
            "claude3-haiku" => "claude-3-haiku-20240307".to_string(),
            _ => model.to_string(),
        }
    }

    /// Check if model uses max_completion_tokens instead of max_tokens.
    ///
    /// BUG-20261208-048：o 系 reasoning 模型识别用无连字符前缀——OpenAI
    /// 官方存在裸名 "o1"/"o3"，且 o4 系列（o4-mini 等）此前整族漏识别
    /// （starts_with("o3-") 不命中 "o4-*"）→ 误发 max_tokens，OpenAI 端点
    /// 400（reasoning 系 Unsupported parameter，要求 max_completion_tokens）。
    /// 与 codex lane 模型族白名单（codex.rs o3/o4 无连字符形态）对齐口径。
    fn uses_completion_tokens(model: &str) -> bool {
        let lower = model.to_lowercase();
        lower.starts_with("o1")
            || lower.starts_with("o3")
            || lower.starts_with("o4")
            || lower.starts_with("gpt-5")
            || lower.contains("glm-")
    }

    /// Build request body for OpenAI-compatible API.
    ///
    /// `streaming`：本次请求是否流式（强度翻译消费——Qwen3 enable_thinking
    /// 仅流式可开）。`chat_stream` 传 true，`chat` 传 false。
    fn build_request_body(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
        streaming: bool,
    ) -> serde_json::Value {
        let normalized = if self.config.preserve_prefix {
            model.trim().to_string()
        } else {
            Self::normalize_model(model)
        };

        // 与 openai_compat 同一转换（crate 共享 helper）：纯文本 content
        // 保持字符串（字节不变）；Parts 消息转 OpenAI vision 数组。
        let mut body = serde_json::json!({
            "model": normalized,
            "messages": crate::types::messages_to_openai_json(messages),
        });

        if !tools.is_empty() {
            body["tools"] = serde_json::json!(tools);
            // When tools are provided, set tool_choice to "auto" by default.
            body["tool_choice"] = serde_json::json!("auto");
        }

        // Temperature handling.
        if let Some(temp) = options.temperature {
            let lower = normalized.to_lowercase();
            // Some models don't support temperature (o 系 reasoning 族——
            // BUG-20261208-048 同款识别口径：裸名 o1/o3 与 o4 系列一并豁免，
            // 非默认值会被端点 400 拒绝)。
            if !lower.starts_with("o1") && !lower.starts_with("o3") && !lower.starts_with("o4") {
                body["temperature"] = serde_json::json!(temp);
            }
        } else {
            // Kimi k2 models require temperature = 1.0
            let lower = normalized.to_lowercase();
            if lower.contains("kimi") || lower.contains("moonshot") {
                body["temperature"] = serde_json::json!(1.0);
            }
        }

        if let Some(max_tokens) = options.max_tokens {
            if Self::uses_completion_tokens(&normalized) {
                body["max_completion_tokens"] = serde_json::json!(max_tokens);
            } else {
                body["max_tokens"] = serde_json::json!(max_tokens);
            }
        }
        if let Some(top_p) = options.top_p {
            body["top_p"] = serde_json::json!(top_p);
        }
        if let Some(stop) = &options.stop {
            body["stop"] = serde_json::json!(stop);
        }

        // (Removed) Previously forced `thinking: {type: "disabled"}` for deepseek
        // + tools. That put deepseek-v4-flash in an inconsistent state: it stopped
        // returning `reasoning_content`, yet the API still requires `reasoning_content`
        // to be passed back in multi-turn history → HTTP 400 ("The reasoning_content
        // in the thinking mode must be passed back") on the 2nd turn. With thinking
        // left on, the response carries `reasoning_content` (extracted at the parse
        // site below), stored on the turn and replayed — correct for thinking models.

        // 强度翻译（2026-11-09）：reasoning_effort 配置此前在本 lane 零
        // 消费——配置静默无效、杂务省 token 闸（aux 强制 off）落空。厂商
        // 保守翻译（GLM thinking / Qwen3 enable_thinking / DeepSeek 诚实跳过
        // / 未知走官方 reasoning_effort）+ extra_body 显式逃生舱（键级覆盖
        // 自动翻译）。effort 未配置 → 零注入，请求体与现网字节一致。
        crate::effort_translate::apply_effort_to_body(
            &mut body,
            &normalized,
            &self.config.base_url,
            options.reasoning_effort.as_deref().unwrap_or(""),
            streaming,
            &self.config.extra_body,
        );

        // per-request extra_body（effort probe 专用，2026-11-09）：最末段
        // 合并 = 级别最高（键级覆盖方言翻译与条目 extra_body）——探测请求
        // 的原始 wire 值不被任何层改写。None = 无操作（生产链路零变化）。
        if let Some(extra) = &options.per_request_extra_body
            && let Some(map) = extra.as_object()
        {
            for (k, v) in map {
                body[k] = v.clone();
            }
        }

        body
    }

    /// Send a streaming chat completion request.
    ///
    /// Sets `stream: true` in the request body and returns a channel receiver
    /// that yields `StreamChunk`s as they arrive from the LLM API.
    ///
    /// The returned `tokio::sync::mpsc::Receiver` will be closed when the
    /// stream ends (either naturally on `[DONE]` or on error).
    ///
    /// 流式边界：
    /// - HTTP 错误（status≥400）携带 `Retry-After` 头解析出的秒数（failover
    ///   侧冷却据此优先于公式退避）。
    /// - SSE 读错误分类为 `Timeout`（可 failover）而非 `Format`（不可重试）——
    ///   连接中断是暂时性故障，换 provider/重试是正确反应。
    /// - EOF 无 `[DONE]`（半截响应）：flush 已累积的 tool_calls + 发一个合成
    ///   终止 chunk（finish_reason 有 tool_calls 时为 `tool_calls`，否则
    ///   `stop`）——receiver 消费者看到唯一 final chunk，不再悬挂等待。
    ///   内容可能不完整，整请求级重试由调用方（agent loop 的 context-error
    ///   压缩重试路径）负责，provider 层不重放半截流。
    pub fn chat_stream(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> tokio::sync::mpsc::Receiver<Result<StreamChunk, FailoverError>> {
        let model = if model.is_empty() {
            self.config.default_model.clone()
        } else {
            model.to_string()
        };

        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );
        let mut body = self.build_request_body(messages, tools, &model, options, true);
        body["stream"] = serde_json::json!(true);
        // include_usage（2026-10-23 根修）：OpenAI 语义下流式 usage 只在请求
        // 带 stream_options.include_usage 时出现——终态 finish chunk 之后、
        // choices:[] 的专用 usage chunk。此前既不请求也不转发，stream=yes
        // 模型在严格 OpenAI 形态端点上账本恒按 0 记（usage 面板/审计/
        // board token 预算保险丝漏记）；usage 内嵌 finish chunk 的端点
        // （DeepSeek 等）不受影响。主流兼容实现均支持该键；个别严格端点
        // 若拒绝（400 unknown parameter 点名 stream_options），下方任务内
        // 剥掉该键重试一次（BUG-20261114-051：原注释声称「诚实 400 走故障
        // 转移」，实际 400 归 Unknown 不可重试、fallback/router 均不轮转，
        // stream=yes 模型在这类端点上从「可用零记账」变「每次硬失败」；
        // 降级形态与 anthropic 剥 thinking 块 / images 剥 response_format
        // 同族——可选参数被端点拒绝时由本 lane 负责收回）。
        body["stream_options"] = serde_json::json!({ "include_usage": true });

        let api_key = self.config.api_key.clone();
        let headers = self.config.headers.clone();
        let client = self.client.clone();
        let provider_name = self.config.name.clone();
        let stream_timeout_secs = self.config.timeout_secs;

        let (tx, rx) = tokio::sync::mpsc::channel(64);

        tracing::debug!(
            provider = %provider_name,
            model = %model,
            url = %url,
            message_count = messages.len(),
            "[Provider] Starting streaming request"
        );

        tokio::spawn(async move {
            // stream_options 拒绝降级（BUG-20261114-051）：400 + body 点名
            // 抱怨该参数 → 剥掉重试一次。对接受该键的端点零影响（重试只在
            // 立即拒绝的快路径上，不占流式时长）；其余 400（额度/模型不存在）
            // 与一切非 400 错误照旧走 from_status 定类。
            let mut stream_options_attached = true;
            let resp = loop {
                let mut req = client
                    .post(&url)
                    .header("Authorization", format!("Bearer {}", api_key))
                    .header("Content-Type", "application/json");

                for (key, value) in &headers {
                    req = req.header(key.as_str(), value.as_str());
                }

                let resp = match req.json(&body).send().await {
                    Ok(r) => r,
                    Err(e) => {
                        // 诚实化（2026-10-13）：真超时→Timeout；其余传输错误→
                        // Unknown + "connect error: <根因链>"（不伪装）。
                        let _ = tx
                            .send(Err(crate::failover::transport_error(
                                &provider_name,
                                &model,
                                &e,
                            )))
                            .await;
                        return;
                    }
                };

                let status = resp.status().as_u16();
                if status >= 400 {
                    // 先取 Retry-After 头再消费 body（text() 按值拿走 resp）。
                    let retry_after = crate::failover::retry_after_from_headers(resp.headers());
                    let text = nemesis_utils::http_cap::read_error_body(resp).await;
                    // 降级闸：仅 400 + 点名抱怨 stream_options + 尚未剥过
                    //（一次性——剥后仍 400 说明拒绝另有其因，原样定类上抛）。
                    if status == 400
                        && stream_options_attached
                        && complains_about_stream_options(&text)
                    {
                        tracing::warn!(
                            provider = %provider_name,
                            model = %model,
                            "[Provider] endpoint rejected stream_options — stripping it and retrying once"
                        );
                        stream_options_attached = false;
                        if let Some(obj) = body.as_object_mut() {
                            obj.remove("stream_options");
                        }
                        continue;
                    }
                    tracing::error!(
                        provider = %provider_name,
                        model = %model,
                        status = status,
                        "[Provider] Streaming request failed with HTTP error"
                    );
                    let _ = tx
                        .send(Err(FailoverError::classify_http_error_body(
                            &provider_name,
                            &model,
                            status,
                            &text,
                            retry_after,
                        )))
                        .await;
                    return;
                }
                break resp;
            };

            // 200-包装错误诚实化（同 chat() 根修，2026-09-17）：显式
            // application/json 的 200 响应不是 SSE 流——两种可能：
            // ① 网关错误包装体（CC Switch 实测 {"code":500,"msg":"404
            //    NOT_FOUND"}，旧逻辑静默产出空流）→ Format 错误带 body 摘要；
            // ② 服务端忽略 stream:true 回了完整 JSON（兼容行为）→ 合成
            //    单 delta + 终态 chunk，等价流式消费。
            // 其余 content-type（含未标注，如部分 mock）走原 SSE 解析不变。
            let content_type = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if content_type.contains("application/json") {
                // body 读传输失败诚实上抛（BUG-20261029-153 同族）：空串会让
                // 下方 from_str 落 Format("non-SSE JSON body") 伪装应用层错误，
                // fallback 链不轮转。unwrap_or_default 只留给 4xx 路径（状态码
                // 本身已定类）。成功体有帽（BUG-20261115-024）：超限中途断开
                // →Unknown + "response body exceeds limit" 前缀（可重试）。
                // 读侧墙钟（NB-123 同族收口，2026-12-02 批 A）：chunk() 读
                // 循环 client 级 .timeout() 不兜底，与下方 SSE 臂同一根线。
                let body = match crate::body_cap::read_success_body_deadline(
                    resp,
                    crate::body_cap::read_deadline(stream_timeout_secs),
                    &provider_name,
                    &model,
                )
                .await
                {
                    Ok(b) => b,
                    Err(e) => {
                        let _ = tx.send(Err(e)).await;
                        return;
                    }
                };
                let parsed: serde_json::Value = match serde_json::from_str(&body) {
                    Ok(v) => v,
                    Err(e) => {
                        let _ = tx
                            .send(Err(FailoverError::Format {
                                provider: provider_name.clone(),
                                message: format!("non-SSE JSON body (model {}): {}", model, e),
                            }))
                            .await;
                        return;
                    }
                };
                let has_choices = parsed
                    .get("choices")
                    .and_then(|c| c.as_array())
                    .is_some_and(|a| !a.is_empty());
                if has_choices {
                    // ② 忽略 stream 的兼容端点：完整 JSON → 合成流。
                    // content 数组形态同非流式出口提取（BUG-20261121-017 横向）。
                    let content =
                        content_text_from_wire(&parsed["choices"][0]["message"]["content"]);
                    let finish = parsed["choices"][0]["finish_reason"]
                        .as_str()
                        .unwrap_or("stop")
                        .to_string();
                    // 非流式完整形态的 message.tool_calls 原样带上（2026-10-13
                    // wal_crash 实证修）：工具调用模型在此路径此前被丢弃成
                    // tool_calls=[]，agent 侧只见空文本终答。anthropic 同路径
                    // （parse_response）一直保留，此处对齐。
                    let msg_tool_calls: Vec<ToolCall> =
                        parsed["choices"][0]["message"]["tool_calls"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|tc| {
                                        Some(ToolCall {
                                            id: tc["id"].as_str()?.to_string(),
                                            call_type: Some(
                                                tc["type"]
                                                    .as_str()
                                                    .unwrap_or("function")
                                                    .to_string(),
                                            ),
                                            function: Some(FunctionCall {
                                                name: tc["function"]["name"]
                                                    .as_str()
                                                    .unwrap_or_default()
                                                    .to_string(),
                                                arguments: tc["function"]["arguments"]
                                                    .as_str()
                                                    .unwrap_or_default()
                                                    .to_string(),
                                            }),
                                            name: None,
                                            arguments: None,
                                        })
                                    })
                                    .collect()
                            })
                            .unwrap_or_default();
                    // "usage":null 不伪造 0 行（与 SSE 路径同口径）。
                    let usage = parsed
                        .get("usage")
                        .filter(|u| u.is_object())
                        .map(extract_usage);
                    // message.reasoning_content 同源提取（对齐非流式 parse
                    // 的字段口径）：该字段是多轮回放的功能性输入——deepseek
                    // 形态 API 第二轮缺它直接 400；合成路径此前硬编码 None，
                    // stream=yes 撞上忽略 stream 的端点时静默丢 reasoning。
                    let reasoning_content = parsed["choices"][0]["message"]["reasoning_content"]
                        .as_str()
                        .map(|s| s.to_string());
                    // 完整 JSON 单次成型：内联 <think> 用非流式纯函数一次剥离
                    //（形态③，与 SSE 路径同一归一出口）；剥出思考并入下方终态
                    // chunk 的 reasoning_content（与 message 字段并存拼接）。
                    let (content, inline_thinking) =
                        crate::think_strip::strip_inline_thinking(&content);
                    let reasoning_content =
                        crate::think_strip::merge_reasoning(reasoning_content, inline_thinking);
                    if !content.is_empty() {
                        let _ = tx
                            .send(Ok(StreamChunk {
                                delta: content,
                                tool_calls: vec![],
                                finish_reason: None,
                                usage: None,
                                reasoning_content: None,
                            }))
                            .await;
                    }
                    let _ = tx
                        .send(Ok(StreamChunk {
                            delta: String::new(),
                            tool_calls: msg_tool_calls,
                            finish_reason: Some(finish),
                            usage,
                            reasoning_content,
                        }))
                        .await;
                } else {
                    // ① 错误包装体（或异常形态）——亮出 body 真相。
                    tracing::error!(
                        provider = %provider_name,
                        model = %model,
                        "[Provider] Streaming request got non-SSE JSON body"
                    );
                    let _ = tx
                        .send(Err(FailoverError::Format {
                            provider: provider_name.clone(),
                            message: format!(
                                "expected text/event-stream for model {}, got JSON body: {}",
                                model,
                                body.chars().take(200).collect::<String>()
                            ),
                        }))
                        .await;
                }
                return;
            }

            // HTML 错误体守卫（BUG-20261212-070）：HTTP 200 + text/html
            // （认证门户/代理错误页）不是 SSE 流——SSE 解析零 data: 事件 →
            // EOF 合成终态 → 静默空成功，上游故障被吞（与 anthropic lane
            // 同批同修复）。content-type 明确标注 HTML/xhtml 时诚实报
            // Format（可重试换下一家）；未标注 content-type 的端点（部分
            // mock）保留既有宽容走 SSE 解析。
            if content_type.contains("text/html") || content_type.contains("application/xhtml") {
                let _ = tx
                    .send(Err(FailoverError::Format {
                        provider: provider_name.clone(),
                        message: format!(
                            "expected text/event-stream for model {}, got content-type '{}'",
                            model, content_type
                        ),
                    }))
                    .await;
                return;
            }

            // Parse the SSE stream from the response body.
            let mut stream = resp.bytes_stream();
            // 墙钟约束（2026-10-16 NB-123 实证根修）：reqwest client 级
            // `.timeout()` 在 `bytes_stream()` 读路径不兜底（0.12.28 实测：
            // 上游静默停流时整个任务在 `stream.next()` 挂死，1800s 配置形同
            // 虚设，直到 B 端 2h 兜底才解）。以「请求起点 + timeout_secs」为
            // 绝对墙钟线，SSE 每次读都在线内——到线即 Timeout（可重试/可
            // 故障转移），超时阶梯「provider 单请求墙钟」在流式 lane 真正
            // 落地。BUG-20261119-178：timeout_secs == 0 的「不限」语义
            // **不存在**——生产构造链 0 恒被 factory `effective_timeout`
            // 归一为 lane 默认 600（config「0/缺省 = lane 默认」权威口径）；
            // 直接构造本 config 传 0 时，client 级挂 `.timeout(ZERO)`（reqwest
            // 0.12.28 `total_timeout.map(tokio::time::sleep)` 无 ZERO 特判）
            // = 连接阶段立即超时，与「不限」相反。下方 deadline 分支仅为
            // 防御保留，勿按旧注释当逃生口使用。
            let deadline = if stream_timeout_secs == 0 {
                None
            } else {
                Some(
                    tokio::time::Instant::now()
                        + std::time::Duration::from_secs(stream_timeout_secs),
                )
            };
            let mut buffer = String::new();
            // 增量 UTF-8 解码残尾（chunk 边界劈开的多字节字符，BUG-HUNT R38）。
            let mut utf8_pending: Vec<u8> = Vec::new();
            // Accumulated tool calls across chunks (index -> partial ToolCall).
            // BTreeMap 而非 HashMap：终态 flush 三处（finish 帧 / [DONE] 合成 /
            // EOF 合成）直接 .iter() 展开——模型下发的 index 序就是执行顺序语义
            // （非流式路径按 JSON 数组序保留；anthropic lane 用显式 tool_order
            // 同语义），HashMap 迭代序不定会把多工具调用顺序打乱（执行乱序、
            // 且逐次运行不同）。BUG-20261025-53。
            let mut pending_tool_calls: std::collections::BTreeMap<
                usize,
                (String, String, String),
            > = std::collections::BTreeMap::new();
            // Accumulated reasoning content from thinking-mode models.
            let mut accumulated_reasoning = String::new();
            // 内联 <think> 剥离状态机（思考链形态③，跨 chunk；见
            // think_strip 模块）：content delta 过滤，剥出并入上方累积。
            let mut think_stripper = crate::think_strip::ThinkStripper::new();
            // 终态帧是否已发（finish chunk 正常先行，[DONE] 只收尾不再补发；
            // 2026-10-13 wal_crash 实证根修——[DONE] 硬编码 "stop" 二连发会把
            // 聚合侧已收的 finish_reason="tool_calls" 覆盖成 "stop"，工具调用
            // 轮被判成空终答）。
            let mut finish_emitted = false;

            loop {
                let next = match deadline {
                    Some(dl) => match tokio::time::timeout_at(dl, stream.next()).await {
                        Ok(v) => v,
                        Err(_) => {
                            tracing::error!(
                                provider = %provider_name,
                                model = %model,
                                timeout_secs = stream_timeout_secs,
                                "[Provider] SSE stream exceeded total wall-clock deadline"
                            );
                            let _ = tx
                                .send(Err(FailoverError::Timeout {
                                    provider: provider_name.clone(),
                                    model: model.clone(),
                                }))
                                .await;
                            return;
                        }
                    },
                    None => stream.next().await,
                };
                // BUG-20261113-163：EOF（next=None）不再直接 break——服务端在
                // 末事件文本与终结空行之间断流（半截响应）时，缓冲里的
                // pending 事件此前被静默丢弃（末段正文增量 / 末 usage 帧 /
                // 收尾 tool_calls 帧全丢）。SSE 规范：EOF 时 pending 事件必须
                // 派发。EOF drain 在 push 之后补虚拟终结空行，残余尾经下方
                // 同一事件分派体走完全部既有闸（终态后帧闸 / finish_emitted /
                // [DONE] 纪律 / think-strip 定谳）——零新增分派逻辑；EOF 合成
                // chunk 仍在 drain 之后（唯一终态不双发）。截断残尾里的不完整
                // UTF-8 半字符仍按既有纪律滞留 utf8_pending 不入缓冲。
                let eof = next.is_none();
                let bytes = match next {
                    Some(Ok(b)) => b,
                    Some(Err(e)) => {
                        tracing::error!(
                            provider = %provider_name,
                            error = %e,
                            "[Provider] SSE stream read error"
                        );
                        // 读错误（连接中断）是暂时性故障 → 可 failover；
                        // 诚实化（2026-10-13）：客户端超时→Timeout，其余读
                        // 错误→Unknown + "connect error: <根因链>"。旧分类
                        // Format 会直接放弃整条链。终止后 return（不走下方
                        // EOF flush——错误已是终态，不再发合成 chunk 混淆
                        // 消费者）。
                        let _ = tx
                            .send(Err(crate::failover::transport_error(
                                &provider_name,
                                &model,
                                &e,
                            )))
                            .await;
                        return;
                    }
                    // EOF：bytes 留空（push 为 no-op），drain 见下方 push 后。
                    None => Default::default(),
                };

                // 增量解码（R38）：劈在 chunk 边界上的多字节字符先 holdback，
                // 不逐 chunk 独立 lossy（那会把半个字符换成 U+FFFD）。
                crate::stream_util::push_chunk_incremental(&mut buffer, &mut utf8_pending, &bytes);

                // EOF drain（BUG-20261113-163）：pending 事件补终结空行派发。
                if eof && !buffer.is_empty() {
                    buffer.push_str("\n\n");
                }

                // Process complete SSE lines. 事件边界全形态（规范行终止
                // LF/CR/CRLF 三态逐行独立；判定单一真相源在
                // stream_util::next_event_boundary → nemesis_utils::sse）。
                while let Some((pos, sep)) = crate::stream_util::next_event_boundary(&buffer) {
                    let block = buffer[..pos].to_string();
                    buffer = buffer[pos + sep..].to_string();

                    for data in data_payload(&block).into_iter() {
                        if data.trim() == "[DONE]" {
                            if finish_emitted {
                                // 正常收尾（OpenAI 语义 finish → [DONE]）：终态
                                // 帧已随 finish chunk 发出，这里只关闭通道。与
                                // EOF 路径同一条纪律——final chunk 单发，二连发
                                // 会让覆盖式消费的下游丢 tool_calls。
                                tracing::debug!(
                                    provider = %provider_name,
                                    model = %model,
                                    "[Provider] SSE stream completed ([DONE]) — final chunk already emitted"
                                );
                                return;
                            }
                            // 异常形态：[DONE] 前没有 finish 帧——合成唯一终态
                            // （flush 已累积 tool_calls），语义对齐 EOF 路径。
                            let done_calls: Vec<ToolCall> = pending_tool_calls
                                .iter()
                                .map(|(_, (id, name, args))| ToolCall {
                                    id: id.clone(),
                                    call_type: Some("function".to_string()),
                                    function: Some(FunctionCall {
                                        name: name.clone(),
                                        arguments: args.clone(),
                                    }),
                                    name: None,
                                    arguments: None,
                                })
                                .collect();
                            tracing::debug!(
                                provider = %provider_name,
                                model = %model,
                                "[Provider] SSE [DONE] without finish chunk — synthesizing termination chunk"
                            );
                            // [DONE] 也是终态：剥离器残留在此定谳（holdback
                            // 正文补发 + 未闭合思考归 reasoning），与下方
                            // finish 帧路径同一出口。
                            let flushed_delta = think_stripper.finish(&mut accumulated_reasoning);
                            let _ = tx
                                .send(Ok(StreamChunk {
                                    delta: flushed_delta,
                                    tool_calls: done_calls,
                                    finish_reason: Some(
                                        if !pending_tool_calls.is_empty() {
                                            "tool_calls"
                                        } else {
                                            "stop"
                                        }
                                        .to_string(),
                                    ),
                                    usage: None,
                                    reasoning_content: if accumulated_reasoning.is_empty() {
                                        None
                                    } else {
                                        Some(accumulated_reasoning.clone())
                                    },
                                }))
                                .await;
                            return;
                        }

                        let parsed: serde_json::Value = match serde_json::from_str(&data) {
                            Ok(v) => v,
                            Err(_) => continue,
                        };

                        // 终态后帧闸（BUG-20261105-026）：finish_emitted 后只认
                        // include_usage 尾帧（choices 空缺/缺失 + usage 对象）
                        // 转发 usage，其余一律丢弃。重复 finish 帧（代理双序列
                        // 无 [DONE] 分隔 / 网关聚合形态）会再发一个终态 chunk，
                        // 覆盖式消费端（collect_stream_response /
                        // llm_bridge::chat_streamed 同契约「出现即覆盖」）已收的
                        // finish_reason 被第二发覆盖——如首终 "length" 被覆盖成
                        // "stop" 后 length 升档（length_escalation）与 usage 缺
                        // 失回落判定（run_loop）双双静默失效。这是 wal_crash
                        // （2026-10-13）双终态覆盖根因的第三形态：[DONE]/EOF
                        // 两路已闸，finish 帧本体此前漏闸。终后文本增量同属
                        // 异常形态，一并拦截。
                        if finish_emitted {
                            let usage_tail = parsed
                                .get("choices")
                                .and_then(|c| c.as_array())
                                .is_none_or(|a| a.is_empty());
                            if usage_tail
                                && let Some(usage) = parsed
                                    .get("usage")
                                    .filter(|u| u.is_object())
                                    .map(extract_usage)
                            {
                                let chunk = StreamChunk {
                                    delta: String::new(),
                                    tool_calls: vec![],
                                    finish_reason: None,
                                    usage: Some(usage),
                                    reasoning_content: None,
                                };
                                if tx.send(Ok(chunk)).await.is_err() {
                                    return;
                                }
                            }
                            continue;
                        }

                        // BUG-20261114-030：SSE 流内 error 事件与真相源同判
                        //（failover.rs「流内错误事件」家族——anthropic `error`
                        // 事件 / codex `response.failed` 已各自映射，本 lane
                        // 此前漏网：error 事件落进全空闸被静默吞掉，EOF 合成
                        // 干净 "stop"，网关 200 后流中途上游故障（one-api /
                        // LiteLLM / CC Switch 实测形态）被当成完整终答，瞬态
                        // 故障永不触发重试/故障转移。分类命中 → 对应变体
                        // （限流/过载文案可轮转）；未收录文案 → Unknown 原样
                        // 保留。位处终态后帧闸之后：finish 已发后到达的
                        // error 事件被闸吞掉（终态唯一性契约——二次 Err 会让
                        // 覆盖式聚合侧把干净终态改写成 StreamInterrupted）。
                        // `"error": null`（部分 Azure 形态每 chunk 带该键）
                        // 不误判。partial 正文已作为 Ok chunk 发出的部分随
                        // StreamInterrupted 携带（聚合侧既有语义），不丢。
                        // `classify_stream_error_payload` 统一入口（码探测
                        // → type 枚举 → 文案兜底）。2026-11-17 治本：此前
                        // 只抽 message 丢 code——cc-switch 实测流内
                        // `{"error":{"code":429,...}}` 的状态码被丢弃，文案
                        // 不在两级词表 → Unknown 不可重试，429 信号永不进
                        // 限流退避环（零退避立即重试打回限流上游 = 风暴）。
                        // 位处终态后帧闸之后：finish 已发后到达的
                        // error 事件被闸吞掉（终态唯一性契约——二次 Err 会让
                        // 覆盖式聚合侧把干净终态改写成 StreamInterrupted）。
                        // `"error": null`（部分 Azure 形态每 chunk 带该键）
                        // 不误判。
                        if parsed.get("error").is_some_and(|e| !e.is_null()) {
                            // 日志现场：上游原始文案（RateLimit/Auth 等变体
                            // 槽位无 message，Display 不含上游原文）。
                            let raw_msg = parsed
                                .pointer("/error/message")
                                .and_then(|m| m.as_str())
                                .or_else(|| parsed.get("error").and_then(|e| e.as_str()))
                                .unwrap_or("<no message field>");
                            let err = crate::failover::classify_stream_error_payload(
                                &parsed,
                                &provider_name,
                                &model,
                                format!(
                                    "upstream SSE error event: {}",
                                    data.chars().take(200).collect::<String>()
                                ),
                            );
                            tracing::warn!(
                                provider = %provider_name,
                                model = %model,
                                error_message = %raw_msg,
                                classified = %err,
                                "[Provider] SSE stream error event"
                            );
                            let _ = tx.send(Err(err)).await;
                            return;
                        }

                        let delta_content = parsed["choices"][0]["delta"]["content"]
                            .as_str()
                            .unwrap_or("")
                            .to_string();

                        // <think> 内联剥离（形态③，状态机跨 chunk）：净正文
                        // 替换发射；剥出的思考并入 accumulated_reasoning——随
                        // 终态 chunk 既有 reasoning 出口带出，聚合器「出现即
                        // 覆盖」语义不变。块闭合才交出（take_thinking 门闩），
                        // holdback 疑似标签前缀在终态 finish 定谳。
                        let delta_content = {
                            let cleaned = think_stripper.feed(&delta_content);
                            if let Some(th) = think_stripper.take_thinking() {
                                if !accumulated_reasoning.is_empty() {
                                    accumulated_reasoning.push_str("\n\n");
                                }
                                accumulated_reasoning.push_str(&th);
                                // （2026-11-09） 剥离段同契约即时放行——
                                // fragment chunk（delta 空 + finish None +
                                // reasoning Some = 新增片段）；终态 chunk 仍带
                                // 全文覆盖兜底。
                                let chunk = StreamChunk {
                                    delta: String::new(),
                                    tool_calls: vec![],
                                    finish_reason: None,
                                    usage: None,
                                    reasoning_content: Some(th),
                                };
                                if tx.send(Ok(chunk)).await.is_err() {
                                    return;
                                }
                            }
                            cleaned
                        };

                        // Accumulate reasoning_content from thinking-mode models.
                        if let Some(rc) =
                            parsed["choices"][0]["delta"]["reasoning_content"].as_str()
                        {
                            accumulated_reasoning.push_str(rc);
                            // reasoning_content 增量同契约即时放行（此前
                            // 全攒到终态一次发——high 档长思考期间界面静默）。
                            let chunk = StreamChunk {
                                delta: String::new(),
                                tool_calls: vec![],
                                finish_reason: None,
                                usage: None,
                                reasoning_content: Some(rc.to_string()),
                            };
                            if tx.send(Ok(chunk)).await.is_err() {
                                return;
                            }
                        }

                        let finish_reason = parsed["choices"][0]["finish_reason"]
                            .as_str()
                            .map(|s| s.to_string());

                        // 终态到达：剥离器残留定谳并补发（flush 只在终态做——
                        // 流中途会把真标签前缀提前当正文放走）。
                        let delta_content = if finish_reason.is_some() {
                            let flushed = think_stripper.finish(&mut accumulated_reasoning);
                            format!("{flushed}{delta_content}")
                        } else {
                            delta_content
                        };

                        // Handle streaming tool calls.
                        if let Some(tc_array) =
                            parsed["choices"][0]["delta"]["tool_calls"].as_array()
                        {
                            for tc in tc_array {
                                let idx = tc["index"].as_u64().unwrap_or(0) as usize;
                                let entry = pending_tool_calls.entry(idx).or_insert_with(|| {
                                    (String::new(), String::new(), String::new())
                                });

                                if let Some(id) = tc["id"].as_str() {
                                    entry.0 = id.to_string();
                                }
                                if let Some(name) = tc["function"]["name"].as_str() {
                                    entry.1 = name.to_string();
                                }
                                if let Some(args) = tc["function"]["arguments"].as_str() {
                                    entry.2.push_str(args);
                                }
                            }
                        }

                        // Only emit a chunk if there's content, a finish, or accumulated tool calls at finish.
                        let tool_calls: Vec<ToolCall> = if finish_reason.is_some() {
                            pending_tool_calls
                                .iter()
                                .map(|(_, (id, name, args))| ToolCall {
                                    id: id.clone(),
                                    call_type: Some("function".to_string()),
                                    function: Some(FunctionCall {
                                        name: name.clone(),
                                        arguments: args.clone(),
                                    }),
                                    name: None,
                                    arguments: None,
                                })
                                .collect()
                        } else {
                            vec![]
                        };

                        if delta_content.is_empty()
                            && finish_reason.is_none()
                            && tool_calls.is_empty()
                        {
                            // 终态后 usage 专用 chunk（include_usage 形态：
                            // choices 空数组或键缺失 + usage，finish 已随前一
                            // 帧发出）——转发 usage 给覆盖式聚合侧（stream_util
                            // 出现即覆盖收下）；其余无内容 chunk 照旧丢弃。不碰
                            // finish_emitted（终态已发，[DONE]/EOF 收尾不变）。
                            // choices 键缺失视同空数组（兼容端点常见省略形态，
                            // 旧闸只认 choices 在场 → usage 静默丢失）；usage
                            // 必须是对象（"usage":null 不造 0 行）。
                            let usage_only = parsed
                                .get("choices")
                                .and_then(|c| c.as_array())
                                .is_none_or(|a| a.is_empty());
                            if usage_only
                                && let Some(usage) = parsed
                                    .get("usage")
                                    .filter(|u| u.is_object())
                                    .map(extract_usage)
                            {
                                let chunk = StreamChunk {
                                    delta: String::new(),
                                    tool_calls: vec![],
                                    finish_reason: None,
                                    usage: Some(usage),
                                    reasoning_content: None,
                                };
                                if tx.send(Ok(chunk)).await.is_err() {
                                    return;
                                }
                            }
                            continue;
                        }

                        // OpenAI 形态每个 chunk 带 "usage":null（含 finish
                        // chunk）——null 提取会伪造 0/0/0 行；端点不支持
                        // include_usage 时该 0 行就是最终记账（假 0 token
                        // 账本）。null 视作无 usage。
                        let usage = if finish_reason.is_some() {
                            parsed
                                .get("usage")
                                .filter(|u| u.is_object())
                                .map(extract_usage)
                        } else {
                            None
                        };

                        let chunk = StreamChunk {
                            delta: delta_content,
                            tool_calls,
                            finish_reason: finish_reason.clone(),
                            usage,
                            reasoning_content: if finish_reason.is_some()
                                && !accumulated_reasoning.is_empty()
                            {
                                Some(accumulated_reasoning.clone())
                            } else {
                                None
                            },
                        };
                        if tx.send(Ok(chunk)).await.is_err() {
                            // Receiver dropped, stop streaming.
                            return;
                        }
                        if finish_reason.is_some() {
                            finish_emitted = true;
                        }
                    }
                }

                // EOF（BUG-20261113-163）：drain 已跑完一轮分派，退出循环。
                if eof {
                    break;
                }
            }

            // EOF 无 [DONE]（半截响应）——不悬挂 receiver。合成唯一
            // final chunk：有累积 tool_calls 时一并 flush（finish_reason=
            // "tool_calls"，OpenAI 语义），否则纯 "stop"。单 chunk 而非
            // tool_calls chunk + stop chunk 两连发——覆盖式消费 final chunk
            // 的下游会在第二发丢掉 tool_calls。
            // 终态帧已发（finish chunk 正常收尾后服务端直接断流）→ 不再补发：
            // 二连发会让聚合侧把已收的 "tool_calls" 覆盖成 "stop"（2026-10-13
            // wal_crash 实证根修）。
            if finish_emitted {
                tracing::debug!(
                    provider = %provider_name,
                    model = %model,
                    "[Provider] SSE stream ended after final chunk — no synthesized duplicate"
                );
                return;
            }
            let flushed_calls: Vec<ToolCall> = pending_tool_calls
                .iter()
                .map(|(_, (id, name, args))| ToolCall {
                    id: id.clone(),
                    call_type: Some("function".to_string()),
                    function: Some(FunctionCall {
                        name: name.clone(),
                        arguments: args.clone(),
                    }),
                    name: None,
                    arguments: None,
                })
                .collect();
            tracing::warn!(
                provider = %provider_name,
                model = %model,
                tool_call_count = flushed_calls.len(),
                "[Provider] SSE stream ended without [DONE] — synthesized termination chunk"
            );
            // EOF 同为终态：剥离器残留定谳（截断流的未闭合思考在此归
            // reasoning，holdback 正文补发），与 finish/[DONE] 路径同出口。
            let flushed_delta = think_stripper.finish(&mut accumulated_reasoning);
            let _ = tx
                .send(Ok(StreamChunk {
                    delta: flushed_delta,
                    finish_reason: Some(
                        if !flushed_calls.is_empty() {
                            "tool_calls"
                        } else {
                            "stop"
                        }
                        .to_string(),
                    ),
                    tool_calls: flushed_calls,
                    usage: None,
                    reasoning_content: if accumulated_reasoning.is_empty() {
                        None
                    } else {
                        Some(accumulated_reasoning.clone())
                    },
                }))
                .await;
        });

        rx
    }
}

// ---------------------------------------------------------------------------
// Streaming types
// ---------------------------------------------------------------------------

/// A chunk of streamed LLM response.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StreamChunk {
    /// Incremental text content (may be empty for tool_call or usage chunks).
    #[serde(default)]
    pub delta: String,
    /// Tool calls being streamed (partial, accumulated across chunks).
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    /// Finish reason — present only on the final chunk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// Token usage — present on the final chunk if provided by the API.
    /// include_usage 形态下在 finish chunk **之后**的独立 chunk 上
    ///（本帧 `finish_reason` 为空）——消费方须「终帧 + 宽限收尾帧」
    ///（BUG-20261208-051）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<UsageInfo>,
    /// Accumulated reasoning content from thinking-mode models.
    /// Present only on the final chunk (not streamed incrementally).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
}

/// 400 响应体是否明确抱怨 `stream_options` 参数：body 同时点名参数名与
/// 抱怨措辞（unknown/unrecognized/not supported/invalid 族，大小写不敏感，
/// 覆盖 OpenAI `"code": "unknown_parameter"` 与 message 两种承载形态）。
/// 从严激活——只认端点点名该参数的 400，额度/模型不存在类不触发剥键重试
/// （images.rs `complains_about_response_format` 同款谓词形态，同族互锚）。
fn complains_about_stream_options(text: &str) -> bool {
    let lower = text.to_lowercase();
    lower.contains("stream_options")
        && [
            "unknown parameter",
            "unknown_parameter",
            "unrecognized",
            "not supported",
            "unsupported",
            "invalid parameter",
        ]
        .iter()
        .any(|m| lower.contains(m))
}

#[async_trait]
impl LLMProvider for HttpProvider {
    async fn chat(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        // 空模型名兜底先行（对内流式化与错误归因同源）：此前兜底在 stream
        // 分支之后，stream=yes + 空 model 时聚合器错误路径携带的是空串——
        // chat_stream 内部虽有同款兜底（请求体正确），但 StreamInterrupted /
        // Timeout 的 model 槽位取自本层入参。
        let model = if model.is_empty() {
            &self.config.default_model
        } else {
            model
        };

        // per-model `stream` 键（2026-10-13）：`yes` = 内部流式化——复用固有
        // `chat_stream`（SSE 解析/tool_calls 累积/usage 全同源）聚合为非流式
        // `LLMResponse`，`chat()` 对调用方签名不变。语义对齐 protocol：构造期
        // 消费，改条目需重新设默认或重启。auto（缺省）维持非流式现状。
        // 聚合结果与非流式解析同一出口语义：文本形态工具调用修复照常跑
        // （BUG-20261106-007——修复此前只在非流式路径，同 lane 显式流式键
        // 下小模型的文本发射静默降级成纯文本轮）。
        if self.config.stream_mode == "yes" {
            let mut resp = crate::stream_util::collect_stream_response(
                &self.config.name,
                model,
                HttpProvider::chat_stream(self, messages, tools, model, options),
            )
            .await?;
            repair_text_tool_calls(
                &self.config.name,
                model,
                &resp.content,
                &mut resp.tool_calls,
                &mut resp.finish_reason,
                tools,
            );
            return Ok(resp);
        }

        let url = format!(
            "{}/chat/completions",
            self.config.base_url.trim_end_matches('/')
        );
        let body = self.build_request_body(messages, tools, model, options, false);

        tracing::debug!(
            provider = %self.config.name,
            model = %model,
            message_count = messages.len(),
            tool_count = tools.len(),
            "[Provider] Sending non-streaming request"
        );

        let mut req = self
            .client
            .post(&url)
            .header("Authorization", format!("Bearer {}", self.config.api_key))
            .header("Content-Type", "application/json");

        for (key, value) in &self.config.headers {
            req = req.header(key.as_str(), value.as_str());
        }

        let resp = req
            .json(&body)
            .send()
            .await
            // 诚实化（2026-10-13）：真超时→Timeout；DNS/连接拒绝/SYN 黑洞等
            // 传输错误→Unknown + "connect error: <根因链>"（此前一律伪装
            // Timeout，连接失败与上游慢处置不同却不可区分）。
            .map_err(|e| crate::failover::transport_error(&self.config.name, model, &e))?;

        let status = resp.status().as_u16();

        if status >= 400 {
            // 先取 Retry-After 头再消费 body（text() 按值拿走 resp）。
            let retry_after = crate::failover::retry_after_from_headers(resp.headers());
            let text = nemesis_utils::http_cap::read_error_body(resp).await;
            tracing::error!(
                provider = %self.config.name,
                model = model,
                status = status,
                response = %text.chars().take(200).collect::<String>(),
                "[Provider] Request failed with HTTP error"
            );
            return Err(FailoverError::classify_http_error_body(
                &self.config.name,
                model,
                status,
                &text,
                retry_after,
            ));
        }

        // 200 后 body 读传输失败（连接中途断开等）≠ 格式错误：真超时→Timeout，
        // 其余→Unknown + "connect error" 前缀（可重试，与 send 路径同判——
        // BUG-20261029-153：此前归 Format 不可重试，fallback 链在 body 断连
        // 时直接终止不轮转）。下方 from_str 的解析错误才是 Format（应用层）。
        // 成功体有帽（BUG-20261115-024）：超限中途断开→Unknown + 前缀锚。
        // 读侧墙钟（NB-123 同族收口，2026-12-02 批 A）：非流式臂的 chunk()
        // 读循环同样不受 client 级 .timeout() 兜底。
        let raw_response_text = crate::body_cap::read_success_body_deadline(
            resp,
            crate::body_cap::read_deadline(self.config.timeout_secs),
            &self.config.name,
            model,
        )
        .await?;
        let data: serde_json::Value =
            serde_json::from_str(&raw_response_text).map_err(|e| FailoverError::Format {
                provider: self.config.name.clone(),
                message: e.to_string(),
            })?;

        // 200-包装错误诚实化（2026-09-17 根修附带）：部分网关（实测 CC Switch）
        // 对未知路径回 HTTP 200 + 错误 JSON（如 {"code":500,"msg":"404 NOT_FOUND"}）。
        // 旧逻辑 choices 缺失时 unwrap_or("") → 空响应静默成功，上游真相被吞
        //（集群人格生成 0.4s 假失败根因链的一环）。现要求响应体含非空 choices
        // 数组；OpenAI wire 的合法响应至少 1 条 choice，空/缺失即报 Format 并
        // 带 body 摘要，把网关的 200 包装错误亮出来。
        if data.get("error").is_some_and(|e| !e.is_null()) {
            return Err(FailoverError::Format {
                provider: self.config.name.clone(),
                message: format!(
                    "error body with HTTP 200: {}",
                    raw_response_text.chars().take(200).collect::<String>()
                ),
            });
        }
        let choices_absent = data
            .get("choices")
            .and_then(|c| c.as_array())
            .map(|a| a.is_empty())
            .unwrap_or(true);
        if choices_absent {
            return Err(FailoverError::Format {
                provider: self.config.name.clone(),
                message: format!(
                    "HTTP 200 but no choices in response body: {}",
                    raw_response_text.chars().take(200).collect::<String>()
                ),
            });
        }

        // Parse OpenAI-compatible response
        let raw_content = content_text_from_wire(&data["choices"][0]["message"]["content"]);
        // 内联 <think> 剥离（思考链形态③）——必须在 tool-call repair 之前：
        // 思考文本里的伪工具调用 JSON 不该喂给 repair 启发式。剥出的思考
        // 在下方 LLMResponse 构造处与 reasoning_content 字段合并（\n\n）。
        let (content, inline_thinking) = crate::think_strip::strip_inline_thinking(&raw_content);

        let finish_reason = data["choices"][0]["finish_reason"]
            .as_str()
            .unwrap_or("stop")
            .to_string();

        // "usage":null 不伪造 0 行（与流式路径同口径）。
        let usage = data
            .get("usage")
            .filter(|u| u.is_object())
            .map(extract_usage);

        let tool_calls =
            if let Some(tc_array) = data["choices"][0]["message"]["tool_calls"].as_array() {
                tc_array
                    .iter()
                    .filter_map(|tc| {
                        let id = tc["id"].as_str()?.to_string();
                        let name = tc["function"]["name"].as_str()?.to_string();
                        let arguments = tc["function"]["arguments"].as_str()?.to_string();
                        Some(ToolCall {
                            id,
                            call_type: Some("function".to_string()),
                            function: Some(FunctionCall { name, arguments }),
                            name: None,
                            arguments: None,
                        })
                    })
                    .collect()
            } else {
                vec![]
            };

        // Tool-call repair: some models (especially smaller local models) emit
        // tool calls as plain text in `content` (DSML / JSON / XML) instead of the
        // standard `tool_calls` structure. When the standard field is empty,
        // recover tool calls from the content so the agent loop still runs them.
        // 白名单过滤（BUG-20261025-16）；与 stream=yes 内部流式化共用
        // repair_text_tool_calls 单一真相源（BUG-20261106-007）。
        let mut resp = LLMResponse {
            content,
            tool_calls,
            finish_reason,
            usage,
            reasoning_content: crate::think_strip::merge_reasoning(
                data["choices"][0]["message"]["reasoning_content"]
                    .as_str()
                    .map(|s| s.to_string()),
                inline_thinking,
            ),
            extra: HashMap::new(),
            raw_request_body: Some(body),
            raw_response_body: Some(raw_response_text),
        };
        repair_text_tool_calls(
            &self.config.name,
            model,
            &resp.content,
            &mut resp.tool_calls,
            &mut resp.finish_reason,
            tools,
        );

        tracing::debug!(
            provider = %self.config.name,
            model = model,
            finish_reason = %resp.finish_reason,
            tool_call_count = resp.tool_calls.len(),
            prompt_tokens = resp.usage.as_ref().map(|u| u.prompt_tokens).unwrap_or(0),
            completion_tokens = resp.usage.as_ref().map(|u| u.completion_tokens).unwrap_or(0),
            total_tokens = resp.usage.as_ref().map(|u| u.total_tokens).unwrap_or(0),
            "[Provider] Response received"
        );

        Ok(resp)
    }

    fn chat_stream(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> tokio::sync::mpsc::Receiver<Result<StreamChunk, FailoverError>> {
        // trait 投影（B 根修 2026-09-17）：trait 默认实现是「不支持」，OpenAI
        // wire lane 在此接通真流式。完全限定调用解析到本类型固有 impl（固有
        // 方法优先于 trait 方法）。
        HttpProvider::chat_stream(self, messages, tools, model, options)
    }

    fn stream_preferred(&self, _model: &str) -> bool {
        // 与 chat() 的内部切换同判据（767 行）：openai 兼容 lane auto =
        // 非流式（2026-10-13 stream 键语义），显式 yes 才流式。
        self.config.stream_mode == "yes"
    }

    fn default_model(&self) -> &str {
        &self.config.default_model
    }

    fn name(&self) -> &str {
        &self.config.name
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod http_provider_extra_tests;
