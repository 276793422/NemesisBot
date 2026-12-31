//! Anthropic/Claude provider (Anthropic Messages API).

use crate::failover::{FailoverError, transport_error};
use crate::http_provider::StreamChunk;
use crate::router::LLMProvider;
use crate::stream_util::collect_stream_response;
use crate::types::*;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const DEFAULT_MODEL: &str = "claude-sonnet-4-5-20250929";

/// S15（2026-11-06 三方对比整改）：Anthropic ephemeral prompt cache 的默认
/// TTL（5 分钟）。断点闲置超过该值后下一轮请求 cache 命中失效，重建按
/// cache_creation 计价——只做可观测（WARN 一行），不做任何行为干预。
pub const PROMPT_CACHE_TTL_SECS: i64 = 300;

/// S15：断点闲置 gap 的预警判定（纯函数，测试钉契约）。`prev_ts == 0`
/// （实例首次请求，无前序）恒 None；gap < TTL 恒 None；`gap >= TTL` 返回
/// `Some(gap)`。调用方以 swap 语义取 prev（每次请求换新时间戳）——每个
/// 过期回合恰好一行 WARN，天然限频。
fn cache_ttl_gap_warn(prev_ts: i64, now_ts: i64) -> Option<i64> {
    if prev_ts <= 0 || now_ts <= prev_ts {
        return None;
    }
    let gap = now_ts - prev_ts;
    if gap >= PROMPT_CACHE_TTL_SECS {
        Some(gap)
    } else {
        None
    }
}

/// Anthropic provider configuration.
/// SEC-002（BUG-20261111-068 家族 providers 侧补漏）：api_key / proxy 脱敏。
#[derive(Clone, Serialize, Deserialize)]
pub struct AnthropicConfig {
    pub api_key: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub default_model: String,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
    /// 出站代理 URL（代理接线修复）：http/socks5（reqwest
    /// `Proxy::all`）；None = 直连。来自模型条目 `proxy` 字段，经
    /// FactoryConfig 透传。格式非法时 warn 回落直连（与 HttpProvider 同
    /// 策略——启动不能被一个坏代理 URL 杀死）。
    #[serde(default)]
    pub proxy: Option<String>,
    /// per-model 流式开关（stream 键）：空（auto）= 维持非流式
    /// （现状）；"yes" = `chat()` 内部走流式（聚合固有 `chat_stream`，对外
    /// 签名不变）——非流式请求等完整补全才回响应头，推理型模型 + 大上下文
    /// 会撞中转链路 ~120s 墙钟（gpt-5.6-sol 风暴根因，anthropic lane 同墙）。
    /// 经 FactoryConfig.stream_mode 透传，构造期消费。
    #[serde(default)]
    pub stream_mode: String,
    /// per-model 缓存断点显式化：true 时在
    /// request body 的 tools 清单尾 + system 尾各注入
    /// `cache_control:{type:"ephemeral"}`（Anthropic prompt caching 是手动
    /// 断点语义——无断点 = 零缓存命中，长 system prompt + 大工具清单每轮
    /// 全价重算）。缺省 false = 请求体字节与现网完全一致（回归锁钉死）。
    /// 经 FactoryConfig.cache_breakpoints 透传，构造期消费。
    #[serde(default)]
    pub cache_breakpoints: bool,
}

crate::debug_redact::impl_redacted_debug!(AnthropicConfig {
    plain {
        base_url,
        default_model,
        timeout_secs,
        stream_mode,
        cache_breakpoints,
    }
    secret {
        api_key,
    }
    opt_secret {
        proxy,
    }
});

// P3A 超时对齐：120s 曾与 openai 兼容 lane 的 600s 口径分裂
// （超时阶梯「provider 单请求 600s」只对 http lane 成立）——双端真机评审
// LLM 连续精确 120.01s 超时的根因。全 lane 统一 600s，per-model 可经模型
// 条目 extra `timeout_secs` 覆盖（provider_resolver → FactoryConfig 透传）。
fn default_timeout() -> u64 {
    600
}

impl Default for AnthropicConfig {
    fn default() -> Self {
        Self {
            api_key: String::new(),
            base_url: DEFAULT_BASE_URL.to_string(),
            default_model: DEFAULT_MODEL.to_string(),
            timeout_secs: 600,
            proxy: None,
            stream_mode: String::new(),
            cache_breakpoints: false,
        }
    }
}

/// reqwest client 构造单一出口（timeout + 可选出站代理）。代理 URL 非法
/// 时 warn 回落直连（启动不能被一个坏代理 URL 杀死——与 HttpProvider
/// 同策略）。
fn build_client(timeout_secs: u64, proxy: Option<&str>) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(timeout_secs))
        // x-api-key 不在 reqwest 跨主机重定向剥离名单（只剥标准四头）——
        // 302 会把 key 带去第三方主机。带凭据 client 统一同源跟随/跨源
        // 终停（单一真相源 nemesis-utils::http_redirect）。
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
                    "Anthropic provider: invalid proxy URL, using direct connection"
                );
            }
        }
    }
    builder.build().expect("failed to build HTTP client")
}

/// Anthropic Messages API provider.
pub struct AnthropicProvider {
    config: AnthropicConfig,
    client: reqwest::Client,
    token_source: Option<Box<dyn Fn() -> Result<String, String> + Send + Sync>>,
    /// S15：上次请求的 UNIX 秒（0 = 尚未发过请求）。swap 语义驱动 cache
    /// TTL 闲置预警（见 [`cache_ttl_gap_warn`]）；per-instance 不用全局
    /// static——测试隔离 + 多实例互不串扰。
    last_request_ts: std::sync::atomic::AtomicI64,
}

impl AnthropicProvider {
    pub fn new(mut config: AnthropicConfig) -> Self {
        // base_url 构造期归一：本 lane chat() 自拼 `/v1/messages`，
        // 而 preset 推断默认（anthropic/claude 前缀）带 `/v1` 尾缀，factory 原样
        // 传入 → `/v1/v1/messages` 每次 404。归一收在构造边界，任何构造方自动安全。
        config.base_url = normalize_base_url(&config.base_url);
        let client = build_client(config.timeout_secs, config.proxy.as_deref());
        Self {
            config,
            client,
            token_source: None,
            last_request_ts: std::sync::atomic::AtomicI64::new(0),
        }
    }

    /// Create with a token source for OAuth-style token refresh.
    pub fn with_token_source(
        mut config: AnthropicConfig,
        token_source: Box<dyn Fn() -> Result<String, String> + Send + Sync>,
    ) -> Self {
        config.base_url = normalize_base_url(&config.base_url);
        let client = build_client(config.timeout_secs, config.proxy.as_deref());
        Self {
            config,
            client,
            token_source: Some(token_source),
            last_request_ts: std::sync::atomic::AtomicI64::new(0),
        }
    }

    /// Create with a token source and a custom base URL.
    /// Equivalent to Go's NewProviderWithTokenSourceAndBaseURL.
    pub fn with_token_source_and_base_url(
        mut config: AnthropicConfig,
        token_source: Box<dyn Fn() -> Result<String, String> + Send + Sync>,
        base_url: &str,
    ) -> Self {
        if !base_url.is_empty() {
            config.base_url = normalize_base_url(base_url);
        }
        Self::with_token_source(config, token_source)
    }

    /// Get the configured base URL.
    /// Equivalent to Go's Provider.BaseURL().
    pub fn base_url(&self) -> &str {
        &self.config.base_url
    }

    /// Get the API key, potentially refreshing via token source.
    fn get_api_key(&self) -> Result<String, FailoverError> {
        if let Some(ref ts) = self.token_source {
            ts().map_err(|_| FailoverError::Auth {
                // provider 槽 = lane 名（对齐 codex lane token_source 同款
                // 与本 lane 全部 from_status 调用；此前误填 default_model，
                // 模型名进了 provider 槽——Display 把 auth 失败归因给模型）。
                provider: "anthropic".to_string(),
                model: self.config.default_model.clone(),
                status: 0,
            })
        } else {
            Ok(self.config.api_key.clone())
        }
    }

    /// Build the Anthropic Messages API request body.
    fn build_request_body(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> serde_json::Value {
        let mut system_parts = Vec::new();
        let mut api_messages = Vec::new();
        // 上一条 api message 是否为「纯 tool_result user 消息」（可并块）。
        // 官方并行工具合同（BUG-20261114-003）：一个 assistant 轮的 N 个
        // tool_use 的全部 tool_result 必须收回**同一条** user 消息——拆成
        // 多条连续 user 消息请求本身被接受，但官方文档明示会「silently
        // train Claude to stop making parallel calls」（行为劣化反模式）。
        // 历史流里 N 个工具结果是 N 条连续 role="tool"（或 user 携
        // tool_call_id）消息，此处并块归一为单条 user 多 tool_result。
        let mut last_is_toolresult_user = false;

        for msg in messages {
            match msg.role.as_str() {
                "system" => {
                    // 回归防御：system 位不支持图像 Parts，raw 序列化会产出
                    // wire 非法块。system 是内部指令位（无"用户附带"语义），
                    // 取纯文本视图即可，与 codex system 分支同语义。
                    system_parts.push(serde_json::json!({
                        "type": "text",
                        "text": msg.content.to_text()
                    }));
                    last_is_toolresult_user = false;
                }
                "user" => {
                    if let Some(ref tc_id) = msg.tool_call_id {
                        // Tool result。Phase 5 E1：含图 Parts 走 blocks 数组
                        // （图像随 tool_result 直通 vision 通路），纯文本保持
                        // JSON 字符串（历史 wire 字节不变）。并块语义见函数头
                        // 注释（BUG-20261114-003）。
                        push_tool_result_block(
                            &mut api_messages,
                            &mut last_is_toolresult_user,
                            serde_json::json!({
                                "type": "tool_result",
                                "tool_use_id": tc_id,
                                "content": tool_result_content_value(&msg.content)
                            }),
                        );
                    } else {
                        // anthropic_content_value：纯文本保持字符串（字节不变）；
                        // Parts 转 blocks（text / image base64|url）。
                        api_messages.push(serde_json::json!({
                            "role": "user",
                            "content": anthropic_content_value(&msg.content)
                        }));
                        last_is_toolresult_user = false;
                    }
                }
                "assistant" => {
                    if !msg.tool_calls.is_empty() {
                        let mut content: Vec<serde_json::Value> = Vec::new();
                        if !msg.content.is_empty() {
                            // 同族降级（回归）：assistant 不产出图像，Parts
                            // 降级为文本视图 + 诚实注记。
                            content.push(serde_json::json!({
                                "type": "text",
                                "text": msg.content.to_prompt_text_with_image_note()
                            }));
                        }
                        for tc in &msg.tool_calls {
                            let name = tc
                                .name
                                .as_deref()
                                .or_else(|| tc.function.as_ref().map(|f| f.name.as_str()))
                                .unwrap_or("");
                            // 参数单一权威 = function.arguments（String JSON）：
                            // LlmProvider 桥（llm_bridge::agent_message_to_provider /
                            // CLI agent adapter）只填这一份（arguments: None），
                            // OpenAI lane 的共享序列化同样只发它。此前这里只读
                            // HashMap 版 `tc.arguments` → 桥场景历史 assistant
                            // tool_use input 恒 `{}`，模型下一轮模仿历史空参形态
                            //（UAT glm-5.3-flash「write 后 exec 空参」根因，
                            // wire 抓包实锤：响应参数完整、进历史即丢）。
                            // 解析失败/缺失时回退 HashMap 版（部分内部路径直填），
                            // 非 object 结果不采纳（anthropic wire 要求 input 为
                            // object），两者皆缺才 {}。
                            let input = tc
                                .function
                                .as_ref()
                                .and_then(|f| {
                                    serde_json::from_str::<serde_json::Value>(&f.arguments).ok()
                                })
                                .filter(|v| v.is_object())
                                .or_else(|| {
                                    tc.arguments.as_ref().map(|args| {
                                        serde_json::Value::Object(
                                            args.iter()
                                                .map(|(k, v)| (k.clone(), v.clone()))
                                                .collect(),
                                        )
                                    })
                                })
                                .unwrap_or(serde_json::json!({}));
                            content.push(serde_json::json!({
                                "type": "tool_use",
                                "id": tc.id,
                                "name": name,
                                "input": input
                            }));
                        }
                        api_messages.push(serde_json::json!({
                            "role": "assistant",
                            "content": content
                        }));
                    } else {
                        // 同族降级（回归）：同上，Parts 防非法 wire 块。
                        api_messages.push(serde_json::json!({
                            "role": "assistant",
                            "content": msg.content.to_prompt_text_with_image_note()
                        }));
                    }
                    // assistant 轮打破 tool_result 连续段（并块只针对紧邻
                    // 的连续工具结果，见函数头注释）。
                    last_is_toolresult_user = false;
                }
                "tool" => {
                    if let Some(ref tc_id) = msg.tool_call_id {
                        // Phase 5 E1：同 user tool_result，含图 Parts 走
                        // blocks 数组直通 vision 通路，纯文本字节不变。
                        // 并块语义见函数头注释（BUG-20261114-003）。
                        push_tool_result_block(
                            &mut api_messages,
                            &mut last_is_toolresult_user,
                            serde_json::json!({
                                "type": "tool_result",
                                "tool_use_id": tc_id,
                                "content": tool_result_content_value(&msg.content)
                            }),
                        );
                    }
                }
                _ => {}
            }
        }

        let max_tokens = options.max_tokens.unwrap_or(4096);

        let mut body = serde_json::json!({
            "model": model,
            "messages": api_messages,
            "max_tokens": max_tokens,
        });

        if !system_parts.is_empty() {
            body["system"] = serde_json::json!(system_parts);
        }

        if let Some(temp) = options.temperature {
            // Anthropic API temperature 合法域 0..=1（越域=每请求 400，配置
            // 坏值会让 agent loop 整体瘫痪）。统一值域 0..=2 由 loop 侧
            // resolve_temperature 校验（BUG-20261204-023 温度键接活）；本 lane
            // 收窄到 API 实际接受域——钳制而非拒绝（配置值语义是「越高越
            // 发散」，1.5 的意图落在 1.0 上仍成立；诚实性由 loop 侧值域闸
            // 承担）。
            body["temperature"] = serde_json::json!(temp.clamp(0.0, 1.0));
        }

        if !tools.is_empty() {
            body["tools"] = serde_json::json!(translate_tools(tools));
        }

        // （cache_breakpoints）：Anthropic prompt
        // caching 是手动断点语义，无断点 = 零缓存命中（长 system prompt +
        // 大工具清单每轮全价重算）。开启时在三个稳定前缀的尾部各放一个
        // ephemeral 断点（≤4 上限用 3 个）：tools 清单尾 + system 尾（官方
        // 推荐顺序 tools → system → messages）+ messages 区历史末尾。
        // B2（2026-12-13）消息区断点：agent 侧每轮在最新 user 消息前重注
        // ephemeral 动态快照（merged digest，`<system-reminder>` 开头），
        // 快照自身及其后的动态内容确实缓存不住——但**快照之前的整个前缀**
        // （tools + system + 历史轮次）是 append-only 稳定的，把断点打在
        // 快照**前一条**消息上，上一轮命中过的前缀在下一轮请求里仍是前缀
        // （历史只增长不移位），滚动命中把历史区从全价重算变成增量计价。
        // 旧结论「消息区断点必 miss」只对打在动态块之后成立；打在动态块
        // 之前因历史 append-only 可命中。识别 = 第一条 content 以
        // `<system-reminder>` 开头的消息（digest 固定形态）；识别不到（无
        // 快照注入）不打消息断点，维持 tools+system 两断点。若用户消息
        // 恰好同前缀且先于 digest 出现，断点位置前移只缩小命中范围、
        // 语义仍正确（前缀稳定即命中）。缺省关 = 本分支整体不进，请求体
        // 字节与现网一致（回归锁测试钉死）。
        if self.config.cache_breakpoints {
            // S15（2026-11-06）：cache 断点闲置预警——上一请求距今超过
            // ephemeral TTL（300s）时本轮断点命中预期失效（重建按
            // cache_creation 计价）。swap 语义：每个过期回合恰好一行
            // WARN；断点关闭（cache_breakpoints=false）时无缓存可过期，
            // 整块不进（含观测），请求路径零额外开销。
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            let prev = self
                .last_request_ts
                .swap(now, std::sync::atomic::Ordering::Relaxed);
            if let Some(gap) = cache_ttl_gap_warn(prev, now) {
                tracing::warn!(
                    gap_secs = gap,
                    ttl_secs = PROMPT_CACHE_TTL_SECS,
                    "prompt cache 断点闲置 {}s ≥ TTL {}s——本轮 cache 命中预期失效（重建按 cache_creation 计价）",
                    gap,
                    PROMPT_CACHE_TTL_SECS
                );
            }
            if let Some(last_tool) = body
                .get_mut("tools")
                .and_then(|v| v.as_array_mut())
                .and_then(|a| a.last_mut())
            {
                last_tool["cache_control"] = serde_json::json!({"type": "ephemeral"});
            }
            if let Some(last_sys) = body
                .get_mut("system")
                .and_then(|v| v.as_array_mut())
                .and_then(|a| a.last_mut())
            {
                last_sys["cache_control"] = serde_json::json!({"type": "ephemeral"});
            }
            // B2 第 3 断点（滚动断点，官方 multi-turn 模式）：断点打在
            // digest（动态快照）**之前**、形态稳定的数组 content 消息上。
            // 两个约束缺一不可：
            // ① 位置——必须严格在 digest 之前（历史 append-only 前缀稳定，
            //    官方文档：滚动断点下 earlier breakpoints remain valid read
            //    points，逐轮增量命中）；
            // ② 形态——只打在 content 恒为 blocks 数组的消息（tool_use 段 /
            //    tool_result 并块 / 含图 Parts），数组形态是转换层确定性规则
            //    的产物，与断点无关，轮次间字节恒定；cache_control 键本身不
            //    参与前缀哈希（官方：the moving marker is not an invalidator，
            //    previously-marked blocks are still cache hits），本轮打了下
            //    轮不打不破坏匹配。字符串 content 的消息**不能包装成数组**——
            //    包装改变内容字节，下一轮该消息不再被选中时恢复字符串形态，
            //    前缀在其位置断裂 → 遇到字符串形态向前扫描找最近的数组消息。
            // 识别 digest = 第一条 content 以 `<system-reminder>` 开头的消息
            // （digest 固定形态）；识别不到（无快照注入）或扫描不到数组消息
            // （如纯文本首轮）不打消息断点，维持 tools+system 两断点。
            // （2026-12-14 F2 端点分派）**仅官方端点启用滚动断点**。GLM 实测
            // （2026-12-14 缓存命中率分析抓包 #34）证明官方「cache_control 键
            // 不参与前缀哈希」语义在 GLM 兼容端点不成立：滚动断点键被计入
            // 前缀 → 断点随 digest 在消息区前移时其后消息全价重算（39K 全价
            // 实证）。非官方端点只留 tools+system 两常驻断点（这两者位置
            // 恒定无移动伤害；GLM 的自动前缀缓存行为接管消息区）。
            // ⚠ 上面 json!({...}) 经 to_value(&api_messages) 深拷贝入 body——
            // 改 `api_messages` 源 Vec 不会进请求体（zz 调试实证：tools/system
            // 断点走 body.get_mut 命中、消息断点走源 Vec 丢失）。所以消息区
            // 断点必须从 body["messages"] 取数组改。
            if is_official_anthropic_base(&self.config.base_url)
                && let Some(body_msgs) = body.get_mut("messages").and_then(|v| v.as_array_mut())
            {
                let digest_idx = body_msgs.iter().position(|m| {
                    m.get("content")
                        .and_then(|c| c.as_str())
                        .is_some_and(|s| s.starts_with("<system-reminder>"))
                });
                if let Some(digest_idx) = digest_idx {
                    // digest 前面（不含 digest）向前找最近的 blocks 数组消息。
                    let last_block = body_msgs[..digest_idx]
                        .iter_mut()
                        .rev()
                        .find(|m| m.get("content").is_some_and(|c| c.is_array()))
                        .and_then(|a| a.get_mut("content"))
                        .and_then(|c| c.as_array_mut())
                        .and_then(|b| b.last_mut());
                    if let Some(last_block) = last_block {
                        last_block["cache_control"] = serde_json::json!({"type": "ephemeral"});
                    }
                }
            }
        }

        // (half): reasoning effort → Anthropic extended-thinking
        // budget. Anthropic has no "effort" wire field; it takes
        // `thinking: {type: "enabled", budget_tokens: N}`. Tier→budget is a
        // FIXED documented mapping (low=1024 / medium=4096 / high=16384).
        //
        // BUG-20261107-003：Anthropic wire 约束 budget_tokens 必须**严格小于**
        // max_tokens（违反 = 400 invalid_request_error，报文点名 thinking——
        // 非流式 chat() 的剥块自愈会把它误判为 adaptive-only 端点、静默丢掉
        // reasoning effort 并白烧一个 RTT；流式路径无自愈直接硬失败）。映射值
        // ≥ max_tokens 时收敛到 max_tokens/2（思考 token 计入 max_tokens，
        // 贴顶预算会把正文挤到个位数 token，留一半给答案）；max_tokens/2
        // 容不下 API 下限 1024 时诚实不发 thinking 块。合法请求（映射值 <
        // max_tokens）字节零改动，保 prompt cache。
        //
        // "off" = aux 杂务通道的显式禁思考标记（bypass_llm::aux_chat_options
        // 等组装点；aux_chat_options 的注释记载值空间专用化依据）→ 发
        // `thinking: {type: "disabled"}`——不发块的旧语义留给服务端默认，
        // 而 GLM 等兼容端点默认开思考，思考 token 计入 max_tokens 会烧穿
        // 杂务预算（真机 mt=64 5/5 空输出实证）。unknown 值
        // 仍发空（不猜）。主循环 effort = EFFORT_TIERS 七档（2026-11-09
        // 值域扩档）或 None。
        if let Some(ref effort) = options.reasoning_effort {
            match effort.as_str() {
                // 固定预算阶梯（×4 递进）：minimal 与 low 同 1024——API 思考
                // 预算下限就是 1024，更低不诚实；xhigh/max 给顶档真实增量。
                // budget ≥ max_tokens 的钳制由 thinking_budget_under_max 兜底。
                tier @ ("minimal" | "low" | "medium" | "high" | "xhigh" | "max") => {
                    let mapped: i64 = match tier {
                        "minimal" | "low" => 1024,
                        "medium" => 4096,
                        "high" => 16384,
                        "xhigh" => 32768,
                        _ => 65536,
                    };
                    if let Some(budget) = Self::thinking_budget_under_max(mapped, max_tokens) {
                        body["thinking"] = serde_json::json!({
                            "type": "enabled",
                            "budget_tokens": budget
                        });
                    }
                }
                "off" => {
                    body["thinking"] = serde_json::json!({ "type": "disabled" });
                }
                _ => {} // unknown → no thinking block
            }
        }

        body
    }

    /// BUG-20261107-003：把 effort 映射的 thinking 预算收敛进 Anthropic
    /// wire 约束——`budget_tokens` 必须严格小于 `max_tokens`（API 下限 1024，
    /// 违反 = 400 invalid_request_error）。映射值合法（< max_tokens）时原值
    /// 返回（请求字节不变）；超限时取 `max_tokens / 2`（思考 token 计入
    /// max_tokens 预算，贴顶会把正文挤到个位数 token，留一半给答案）；
    /// `max_tokens / 2` 也容不下 1024 下限（max_tokens < 2048）时返 None =
    /// 调用方不发 thinking 块（天花板容不下思考，诚实降级不伪装）。
    fn thinking_budget_under_max(mapped: i64, max_tokens: i64) -> Option<i64> {
        if mapped < max_tokens {
            return Some(mapped);
        }
        let half = max_tokens / 2;
        if half >= 1024 { Some(half) } else { None }
    }

    /// Anthropic Messages API 非流式 POST（headers 与流式路径同源：
    /// x-api-key + anthropic-version + JSON）。send 失败诚实
    /// 映射：真超时→Timeout；DNS/连接拒绝等传输错误→
    /// Unknown + "connect error: <根因链>"（可 failover，同族）。
    async fn post_messages(
        client: &reqwest::Client,
        url: &str,
        api_key: &str,
        model: &str,
        body: &serde_json::Value,
    ) -> Result<reqwest::Response, FailoverError> {
        client
            .post(url)
            .header("x-api-key", api_key)
            .header("anthropic-version", "2023-06-01")
            .header("Content-Type", "application/json")
            .json(body)
            .send()
            .await
            .map_err(|e| transport_error("anthropic", model, &e))
    }

    /// Anthropic Messages API 流式请求（B 根修）。
    ///
    /// wire：POST {base}/v1/messages + `stream: true`，SSE 事件族
    /// （message_start / content_block_start / content_block_delta /
    /// content_block_stop / message_delta / message_stop / ping / error）。
    /// 映射到 StreamChunk：text_delta → delta；input_json_delta 按 index
    /// 累积、content_block_stop 定稿；message_delta.stop_reason 归一化为
    /// OpenAI 风格 finish_reason（tool_use→tool_calls / max_tokens→length /
    /// 其余→stop），随 message_stop 发终态 chunk 并按 block 顺序 flush
    /// tool_calls；usage = message_start 的 input_tokens（含 cache 维度）+
    /// message_delta 的 output_tokens。EOF 无 message_stop 合成终态 chunk
    ///（对齐 HttpProvider 语义）；流读错误 → Timeout（可 failover，同族）；
    /// error 事件 → Format（overloaded_error → Overloaded）。
    /// 注：本流式路径**没有** thinking 块 wire 兼容回退（adaptive-only 端点
    /// 加用户显式 effort 档仍会 400——既有行为，非杂务通道回归面；杂务全走
    /// 非流式 [`chat`](Self::chat) 的回退）。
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

        let api_key = match self.get_api_key() {
            Ok(k) => k,
            Err(e) => {
                let (tx, rx) = tokio::sync::mpsc::channel(1);
                let _ = tx.try_send(Err(e));
                return rx;
            }
        };

        let url = format!("{}/v1/messages", self.config.base_url.trim_end_matches('/'));
        let mut body = self.build_request_body(messages, tools, &model, options);
        body["stream"] = serde_json::json!(true);

        let client = self.client.clone();
        let stream_timeout_secs = self.config.timeout_secs;
        let (tx, rx) = tokio::sync::mpsc::channel(64);

        tokio::spawn(async move {
            let resp = match client
                .post(&url)
                .header("x-api-key", &api_key)
                .header("anthropic-version", "2023-06-01")
                .header("Content-Type", "application/json")
                .json(&body)
                .send()
                .await
            {
                Ok(r) => r,
                Err(e) => {
                    // 诚实化：真超时→Timeout；其余传输错误→
                    // Unknown + "connect error: <根因链>"（不伪装）。
                    let _ = tx.send(Err(transport_error("anthropic", &model, &e))).await;
                    return;
                }
            };

            let status = resp.status().as_u16();
            if status >= 400 {
                // 先取 Retry-After 头再消费 body（text() 按值拿走 resp）。
                let retry_after = crate::failover::retry_after_from_headers(resp.headers());
                let text = nemesis_utils::http_cap::read_error_body(resp).await;
                let _ = tx
                    .send(Err(FailoverError::classify_http_error_body(
                        "anthropic",
                        &model,
                        status,
                        &text,
                        retry_after,
                    )))
                    .await;
                return;
            }

            // 200 但显式 application/json：不是 SSE 流。有 content 数组 =
            // 服务端忽略 stream:true 回了完整消息（兼容行为）→ parse_response
            // 合成流；否则亮出 body 真相（对齐 HttpProvider 的 200 守卫）。
            let content_type = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_ascii_lowercase();
            if content_type.contains("application/json") {
                // body 读传输失败诚实上抛（同族）：空串会让
                // 下方 from_str 落 Format 伪装应用层错误，fallback 链不轮转。
                // unwrap_or_default 只留给 4xx 路径（状态码本身已定类）。
                // 成功体走有帽读取（BUG-20261115-024）：超限在读入中途断开，
                // Unknown + "response body exceeds limit" 前缀（可重试换下一家）。
                // 读侧墙钟（NB-123 同族收口，2026-12-02 批 A）：chunk() 读
                // 循环 client 级 .timeout() 不兜底，与下方 SSE 臂同一根线。
                let raw = match crate::body_cap::read_success_body_deadline(
                    resp,
                    crate::body_cap::read_deadline(stream_timeout_secs),
                    "anthropic",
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
                match serde_json::from_str::<serde_json::Value>(&raw) {
                    Ok(v) => {
                        // 200-包装错误守卫（与非流式 chat() 同一谓词，
                        // codex_200_guard 同族）：error 体 / 缺 content 块的
                        // 网关包装体亮 Format——旧内联判据（content 非空）
                        // 语义同、报错文案统一走单一真相源。
                        if let Err(e) =
                            anthropic_200_guard(&v, &raw.chars().take(200).collect::<String>())
                        {
                            let _ = tx.send(Err(e)).await;
                            return;
                        }
                        let parsed = parse_response(&v);
                        if !parsed.content.is_empty() {
                            let _ = tx
                                .send(Ok(StreamChunk {
                                    delta: parsed.content.clone(),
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
                                tool_calls: parsed.tool_calls,
                                finish_reason: Some(parsed.finish_reason),
                                usage: parsed.usage,
                                // reasoning 同源透传：parse_response 已从
                                // thinking 块提取，合成流不再丢弃（对齐
                                // HttpProvider 合成流同款修复——该字段是
                                // 多轮回放的功能性输入，硬编码 None 会
                                // 静默丢 thinking）。
                                reasoning_content: parsed.reasoning_content,
                            }))
                            .await;
                    }
                    Err(e) => {
                        let _ = tx
                            .send(Err(FailoverError::Format {
                                provider: "anthropic".to_string(),
                                message: format!("non-SSE JSON body (model {}): {}", model, e),
                            }))
                            .await;
                    }
                }
                return;
            }

            // HTML 错误体守卫（BUG-20261212-070）：HTTP 200 + text/html
            // （认证门户/代理错误页）不是 SSE 流——SSE 解析零 data: 事件 →
            // EOF 合成终态 → 静默空成功，上游故障被吞。content-type 明确
            // 标注 HTML/xhtml 时诚实报 Format（可重试换下一家）；未标注
            // content-type 的端点（部分 mock）保留既有宽容走 SSE 解析。
            if content_type.contains("text/html") || content_type.contains("application/xhtml") {
                let _ = tx
                    .send(Err(FailoverError::Format {
                        provider: "anthropic".to_string(),
                        message: format!(
                            "expected text/event-stream for model {}, got content-type '{}'",
                            model, content_type
                        ),
                    }))
                    .await;
                return;
            }

            // SSE 解析。anthropic 每事件一个 data: 行（JSON 内带 type 字段，
            // event: 行冗余不依赖）。
            let mut stream = resp.bytes_stream();
            use futures::StreamExt;
            let mut buffer = String::new();
            // 增量 UTF-8 解码残尾（chunk 边界劈开的多字节字符）。
            let mut utf8_pending: Vec<u8> = Vec::new();
            // index -> (tool_use id, name, 累积 partial_json, start.input 物化种子)
            // 官方 wire：content_block_start.tool_use.input 恒空对象，参数经
            // input_json_delta 流式到达。部分中继（cc-switch 类）把完整 input
            // 物化在 start 帧且不发 delta——种子兜底（delta 与种子同在时 delta
            // 优先，绝不拼接两种来源）。
            let mut pending_tools: HashMap<usize, (String, String, String, Option<String>)> =
                HashMap::new();
            // content_block 出现顺序（终态按序 flush；HashMap 无序）
            let mut tool_order: Vec<usize> = Vec::new();
            let mut input_tokens: Option<i64> = None;
            let mut cache_creation: Option<i64> = None;
            let mut cache_read: Option<i64> = None;
            let mut output_tokens: Option<i64> = None;
            let mut stop_reason: Option<String> = None;
            let mut accumulated_reasoning = String::new();

            // 墙钟约束（实证根修，与 http_provider 同门）：
            // reqwest client 级 `.timeout()` 在 `bytes_stream()` 读路径不兜底
            // ——上游静默停流时整个任务在 `stream.next()` 挂死。以「请求起点
            // + timeout_secs」为绝对墙钟线，到线即 Timeout（可重试/可故障
            // 转移）。BUG-20261119-178：timeout_secs == 0 的「不限」语义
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
            loop {
                let next = match deadline {
                    Some(dl) => match tokio::time::timeout_at(dl, stream.next()).await {
                        Ok(v) => v,
                        Err(_) => {
                            tracing::error!(
                                provider = "anthropic",
                                model = %model,
                                timeout_secs = stream_timeout_secs,
                                "[Provider] Anthropic SSE stream exceeded total wall-clock deadline"
                            );
                            let _ = tx
                                .send(Err(FailoverError::Timeout {
                                    provider: "anthropic".to_string(),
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
                // pending 事件此前被静默丢弃（末段 text/thinking 增量 / 末
                // message_delta 的真实 stop_reason 与 usage / 收尾
                // input_json_delta 帧全丢）。SSE 规范：EOF 时 pending 事件必须
                // 派发。EOF drain 在 push 之后补虚拟终结空行，残余尾经下方
                // 同一事件分派体走完全部既有闸（message_stop 即真终态照常
                // return、error 事件照常映射）——零新增分派逻辑；EOF 无
                // message_stop 的合成 chunk 仍在 drain 之后（唯一终态不双发）。
                // 截断残尾里的不完整 UTF-8 半字符仍按既有纪律滞留
                // utf8_pending 不入缓冲。
                let eof = next.is_none();
                let bytes = match next {
                    Some(Ok(b)) => b,
                    Some(Err(e)) => {
                        tracing::error!(
                            provider = "anthropic",
                            error = %e,
                            "[Provider] Anthropic SSE stream read error"
                        );
                        // 诚实化：客户端超时→Timeout；其余
                        // 读错误→Unknown + "connect error: <根因链>"。
                        let _ = tx.send(Err(transport_error("anthropic", &model, &e))).await;
                        return;
                    }
                    // EOF：bytes 留空（push 为 no-op），drain 见下方 push 后。
                    None => Default::default(),
                };
                // 增量解码：劈在 chunk 边界上的多字节字符先 holdback，
                // 不逐 chunk 独立 lossy（那会把半个字符换成 U+FFFD）。
                crate::stream_util::push_chunk_incremental(&mut buffer, &mut utf8_pending, &bytes);

                // EOF drain（BUG-20261113-163）：pending 事件补终结空行派发。
                if eof && !buffer.is_empty() {
                    buffer.push_str("\n\n");
                }

                // 事件边界全形态（规范行终止 LF/CR/CRLF 三态逐行独立；
                // 单一真相源 stream_util::next_event_boundary）。
                while let Some((pos, sep)) = crate::stream_util::next_event_boundary(&buffer) {
                    let block = buffer[..pos].to_string();
                    buffer = buffer[pos + sep..].to_string();

                    // 拼接 block 内全部 data: 行（稳妥；anthropic 实际单行）。
                    let mut data = String::new();
                    for line in block.lines() {
                        let line = line.trim();
                        if let Some(rest) = line.strip_prefix("data: ") {
                            data.push_str(rest.trim());
                        } else if let Some(rest) = line.strip_prefix("data:") {
                            data.push_str(rest.trim());
                        }
                    }
                    if data.is_empty() {
                        continue;
                    }
                    let parsed: serde_json::Value = match serde_json::from_str(&data) {
                        Ok(v) => v,
                        Err(_) => continue,
                    };
                    let ev_type = parsed.get("type").and_then(|v| v.as_str()).unwrap_or("");

                    match ev_type {
                        "message_start" => {
                            let u = parsed.pointer("/message/usage");
                            input_tokens = u
                                .and_then(|u| u.get("input_tokens"))
                                .and_then(|v| v.as_i64());
                            cache_creation = u
                                .and_then(|u| u.get("cache_creation_input_tokens"))
                                .and_then(|v| v.as_i64());
                            cache_read = u
                                .and_then(|u| u.get("cache_read_input_tokens"))
                                .and_then(|v| v.as_i64());
                        }
                        "content_block_start" => {
                            let idx =
                                parsed.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                            let block = parsed.get("content_block").cloned();
                            if block
                                .as_ref()
                                .and_then(|b| b.get("type"))
                                .and_then(|v| v.as_str())
                                == Some("tool_use")
                            {
                                let b = block.unwrap_or_default();
                                let id = b.get("id").and_then(|v| v.as_str()).unwrap_or("");
                                let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
                                // start.input 物化种子（非空对象才记；官方 wire
                                // 恒空对象 → None）。中继形态：完整参数在 start
                                // 帧、无 input_json_delta——不记种子则参数恒落 "{}"。
                                let input_seed = b
                                    .get("input")
                                    .and_then(|v| v.as_object())
                                    .filter(|o| !o.is_empty())
                                    .and_then(|o| serde_json::to_string(o).ok());
                                if !tool_order.contains(&idx) {
                                    tool_order.push(idx);
                                }
                                pending_tools.entry(idx).or_insert_with(|| {
                                    (id.to_string(), name.to_string(), String::new(), input_seed)
                                });
                            }
                        }
                        "content_block_delta" => {
                            let idx =
                                parsed.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                            let delta = parsed.get("delta").cloned().unwrap_or_default();
                            match delta.get("type").and_then(|v| v.as_str()).unwrap_or("") {
                                "text_delta" => {
                                    let text =
                                        delta.get("text").and_then(|v| v.as_str()).unwrap_or("");
                                    if !text.is_empty() {
                                        let chunk = StreamChunk {
                                            delta: text.to_string(),
                                            tool_calls: vec![],
                                            finish_reason: None,
                                            usage: None,
                                            reasoning_content: None,
                                        };
                                        if tx.send(Ok(chunk)).await.is_err() {
                                            return;
                                        }
                                    }
                                }
                                "input_json_delta" => {
                                    if let Some(pj) =
                                        delta.get("partial_json").and_then(|v| v.as_str())
                                        && let Some(entry) = pending_tools.get_mut(&idx)
                                    {
                                        entry.2.push_str(pj);
                                    }
                                }
                                "thinking_delta" => {
                                    if let Some(th) = delta.get("thinking").and_then(|v| v.as_str())
                                    {
                                        accumulated_reasoning.push_str(th);
                                        // （2026-11-09） 思考增量即时放行——
                                        // fragment chunk 契约（delta 空 + finish
                                        // None + reasoning Some = 新增片段，聚合
                                        // 侧拼接消费）；message_stop 终态 chunk
                                        // 仍带全文覆盖兜底（出现即覆盖语义不变）。
                                        let chunk = StreamChunk {
                                            delta: String::new(),
                                            tool_calls: vec![],
                                            finish_reason: None,
                                            usage: None,
                                            reasoning_content: Some(th.to_string()),
                                        };
                                        if tx.send(Ok(chunk)).await.is_err() {
                                            return;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        "message_delta" => {
                            if let Some(sr) = parsed
                                .pointer("/delta/stop_reason")
                                .and_then(|v| v.as_str())
                            {
                                stop_reason = Some(sr.to_string());
                            }
                            // usage 累积口径：官方 API 与部分中继（cc-switch 等）
                            // 的 message_start 只带 0/缺省，真实值（或最终累积值）
                            // 在 message_delta.usage——后到覆盖，缺席保留
                            // message_start 值（与 output_tokens 同语义）。
                            if let Some(it) = parsed
                                .pointer("/usage/input_tokens")
                                .and_then(|v| v.as_i64())
                            {
                                input_tokens = Some(it);
                            }
                            if let Some(ot) = parsed
                                .pointer("/usage/output_tokens")
                                .and_then(|v| v.as_i64())
                            {
                                output_tokens = Some(ot);
                            }
                            if let Some(cc) = parsed
                                .pointer("/usage/cache_creation_input_tokens")
                                .and_then(|v| v.as_i64())
                            {
                                cache_creation = Some(cc);
                            }
                            if let Some(cr) = parsed
                                .pointer("/usage/cache_read_input_tokens")
                                .and_then(|v| v.as_i64())
                            {
                                cache_read = Some(cr);
                            }
                        }
                        "message_stop" => {
                            let chunk = anthropic_final_chunk(
                                stop_reason.as_deref(),
                                &tool_order,
                                &pending_tools,
                                input_tokens,
                                output_tokens,
                                cache_creation,
                                cache_read,
                                if accumulated_reasoning.is_empty() {
                                    None
                                } else {
                                    Some(accumulated_reasoning.clone())
                                },
                            );
                            let _ = tx.send(Ok(chunk)).await;
                            return;
                        }
                        "error" => {
                            // `classify_stream_error_payload` 统一入口（码探测
                            // → anthropic type 枚举 → 文案兜底）：原 lane 私有
                            // 映射表并入 failover.rs 单点（2026-11-17 治本批，
                            // openai 兼容 / codex lane 同源）。此前除
                            // overloaded_error 外全砸 Format（不可重试，fallback
                            // 放弃轮转），rate_limit_error / api_error 等瞬态
                            // 故障的流内处置与同类 HTTP 状态码（429→RateLimit /
                            // 500→Overloaded / 401→Auth）分裂：流内限流放弃
                            // 轮转、流外限流照常轮转。未收录 type 不判 Format，
                            // 语义交文案探测定夺（探测序与 openai 家族共用）。
                            let err = crate::failover::classify_stream_error_payload(
                                &parsed,
                                "anthropic",
                                &model,
                                "upstream Anthropic SSE error event".to_string(),
                            );
                            // 根因文案随日志保留（RateLimit/Auth 等变体槽位无
                            // message，Display 不含上游原文）。
                            let etype = parsed
                                .pointer("/error/type")
                                .and_then(|v| v.as_str())
                                .unwrap_or("");
                            let msg = parsed
                                .pointer("/error/message")
                                .and_then(|v| v.as_str())
                                .unwrap_or("stream error");
                            tracing::warn!(
                                provider = "anthropic",
                                model = %model,
                                error_type = etype,
                                error_message = msg,
                                classified = %err,
                                "[Provider] Anthropic SSE error event"
                            );
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                        // ping / content_block_stop / 未知事件：不产 chunk。
                        _ => {}
                    }
                }

                // EOF（BUG-20261113-163）：drain 已跑完一轮分派，退出循环。
                if eof {
                    break;
                }
            }

            // EOF 无 message_stop（半截流）——合成终态 chunk，对齐 HttpProvider
            // 的 EOF 语义（不悬挂 receiver，可能时 flush 已累积 tool_calls）。
            tracing::warn!(
                provider = "anthropic",
                model = %model,
                tool_call_count = tool_order.len(),
                "[Provider] Anthropic SSE stream ended without message_stop — synthesized termination chunk"
            );
            let chunk = anthropic_final_chunk(
                stop_reason.as_deref(),
                &tool_order,
                &pending_tools,
                input_tokens,
                output_tokens,
                cache_creation,
                cache_read,
                if accumulated_reasoning.is_empty() {
                    None
                } else {
                    Some(accumulated_reasoning)
                },
            );
            let _ = tx.send(Ok(chunk)).await;
        });

        rx
    }
}

/// anthropic 流式终态 chunk：finish_reason 归一化（tool_use→tool_calls /
/// max_tokens→length / 其余→stop；reason 缺失但有累积 tool → tool_calls）+
/// 按 content_block 顺序 flush tool_calls（arguments 为累积 partial_json，
/// 空 → start.input 物化种子，再空 → "{}"）+ usage 合成（input + output，
/// 含 cache 维度）。
fn anthropic_final_chunk(
    stop_reason: Option<&str>,
    tool_order: &[usize],
    pending: &HashMap<usize, (String, String, String, Option<String>)>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    cache_creation: Option<i64>,
    cache_read: Option<i64>,
    reasoning: Option<String>,
) -> StreamChunk {
    let tool_calls: Vec<ToolCall> = tool_order
        .iter()
        .filter_map(|i| {
            let (id, name, args_json, input_seed) = pending.get(i)?;
            // delta 累积优先；无 delta 时回落 start.input 物化种子；两空 →
            // "{}"（无参工具）。种子与 delta 绝不拼接（同在即畸形上游）。
            let args = if !args_json.trim().is_empty() {
                args_json.clone()
            } else if let Some(seed) = input_seed {
                seed.clone()
            } else {
                "{}".to_string()
            };
            Some(ToolCall {
                id: id.clone(),
                call_type: Some("tool_use".to_string()),
                function: Some(FunctionCall {
                    name: name.clone(),
                    arguments: args,
                }),
                name: Some(name.clone()),
                arguments: None,
            })
        })
        .collect();

    let finish_reason = match stop_reason.unwrap_or("") {
        "tool_use" => "tool_calls",
        "max_tokens" => "length",
        "" if !tool_calls.is_empty() => "tool_calls",
        _ => "stop",
    }
    .to_string();

    let usage = if input_tokens.is_some() || output_tokens.is_some() {
        // 服务器可控 i64 负值钳 0（BUG-20261119-175 饱和加同族，与 http lane
        // extract_usage 同口径）：敌意/故障端点负报数不流入计价。
        let prompt = input_tokens.unwrap_or(0).max(0);
        let completion = output_tokens.unwrap_or(0).max(0);
        Some(UsageInfo {
            prompt_tokens: prompt,
            completion_tokens: completion,
            // 饱和加：usage 数字是服务器可控 i64，敌意/故障端点报 i64::MAX
            // 级数值时裸加 debug panic / release 回绕成负 total 流入计价
            // （BUG-20261119-175）。
            total_tokens: prompt.saturating_add(completion),
            cached_tokens: None,
            cache_creation_tokens: cache_creation.map(|v| v.max(0)),
            cache_read_tokens: cache_read.map(|v| v.max(0)),
            // Anthropic wire 无 reasoning_tokens 字段——诚实 None（不猜）。
            reasoning_tokens: None,
        })
    } else {
        None
    };

    StreamChunk {
        delta: String::new(),
        tool_calls,
        finish_reason: Some(finish_reason),
        usage,
        reasoning_content: reasoning,
    }
}

/// 并块语义见 `build_request_body` 函数头注释（BUG-20261114-003）：紧邻
/// 的连续工具结果收回同一条 user 消息（官方并行工具合同），打破段（system/
/// 真 user 文本/assistant）后重新开条。
fn push_tool_result_block(
    api_messages: &mut Vec<serde_json::Value>,
    last_is_toolresult_user: &mut bool,
    block: serde_json::Value,
) {
    if *last_is_toolresult_user
        && let Some(last) = api_messages.last_mut()
        && let Some(arr) = last["content"].as_array_mut()
    {
        arr.push(block);
    } else {
        api_messages.push(serde_json::json!({
            "role": "user",
            "content": [block]
        }));
        *last_is_toolresult_user = true;
    }
}

/// tool_result content 值（Phase 5 E1）：纯文本 → JSON 字符串（与历史
/// wire 字节一致）；含图 Parts → blocks 数组（text 块 + image 块——
/// Anthropic tool_result content 原生支持 block 数组形态，图像随工具
/// 结果直通 vision 通路）。块形态与 [`anthropic_content_value`] 同构。
/// 旧「图像进 tool_result 属 → 文本注记降级」已废除：read_image/
/// screen_capture/MCP 产图工具的结果图像自此真实上行。
fn tool_result_content_value(content: &crate::types::MessageContent) -> serde_json::Value {
    if !content.has_image() {
        return serde_json::Value::String(content.to_text());
    }
    if let crate::types::MessageContent::Parts(parts) = content {
        serde_json::Value::Array(
            parts
                .iter()
                .map(|p| match p {
                    crate::types::ContentPart::Text { text } => {
                        serde_json::json!({ "type": "text", "text": text })
                    }
                    crate::types::ContentPart::Image { image, .. } => match image {
                        crate::types::ImageSource::Base64 { media_type, data } => {
                            serde_json::json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": media_type,
                                    "data": data
                                }
                            })
                        }
                        crate::types::ImageSource::Url(url) => {
                            serde_json::json!({
                                "type": "image",
                                "source": { "type": "url", "url": url }
                            })
                        }
                    },
                })
                .collect(),
        )
    } else {
        serde_json::Value::String(content.to_text())
    }
}

/// 单条消息 content → Anthropic Messages API content 值：
/// - `Text` → JSON 字符串（字节兼容现网请求，prompt cache 前缀不变）
/// - `Parts` → blocks 数组：Text → `{"type":"text",text}`；
///   Base64 图 → `{"type":"image","source":{"type":"base64",media_type,data}}`；
///   Url 图 → `{"type":"image","source":{"type":"url",url}}`。
///   （Anthropic image block 无 detail 字段—— 透传仅 OpenAI 形态适用。）
fn anthropic_content_value(content: &crate::types::MessageContent) -> serde_json::Value {
    match content {
        crate::types::MessageContent::Text(_) => {
            serde_json::to_value(content).expect("MessageContent serialize is infallible")
        }
        crate::types::MessageContent::Parts(parts) => serde_json::Value::Array(
            parts
                .iter()
                .map(|p| match p {
                    crate::types::ContentPart::Text { text } => {
                        serde_json::json!({ "type": "text", "text": text })
                    }
                    crate::types::ContentPart::Image { image, .. } => match image {
                        crate::types::ImageSource::Base64 { media_type, data } => {
                            serde_json::json!({
                                "type": "image",
                                "source": {
                                    "type": "base64",
                                    "media_type": media_type,
                                    "data": data
                                }
                            })
                        }
                        crate::types::ImageSource::Url(url) => {
                            serde_json::json!({
                                "type": "image",
                                "source": { "type": "url", "url": url }
                            })
                        }
                    },
                })
                .collect(),
        ),
    }
}

/// 200-包装错误诚实化（对齐 http lane 2026-09-17 CC Switch 根修与
/// codex lane `codex_200_guard` 同族）：部分网关对未知路径/上游故障回
/// HTTP 200 + 合法 JSON——anthropic 错误体形态 `{"type":"error",
/// "error":{...}}` 或任意缺 content 块的包装体（`{"code":500,...}`）。
/// 旧非流式出口 `parse_response` 对 content 缺失落空串、stop_reason
/// 缺失落 "stop"，上游真相被吞成静默空成功（content=""/finish=stop，
/// 不触发重试与 fallback 轮转）。现要求 error 字段缺席且 content 块
/// 数组非空（合法 message 响应至少一个 content 块；流式 JSON 臂既有
/// 同判据，此处统一为单一谓词）。消费点：非流式 `chat()` 与流式
/// JSON 臂——同一谓词两处共用。
fn anthropic_200_guard(data: &serde_json::Value, raw_excerpt: &str) -> Result<(), FailoverError> {
    if data.get("error").is_some_and(|e| !e.is_null()) {
        return Err(FailoverError::Format {
            provider: "anthropic".to_string(),
            message: format!("error body with HTTP 200: {raw_excerpt}"),
        });
    }
    let content_absent = data
        .get("content")
        .and_then(|c| c.as_array())
        .map(|a| a.is_empty())
        .unwrap_or(true);
    if content_absent {
        return Err(FailoverError::Format {
            provider: "anthropic".to_string(),
            message: format!("HTTP 200 response body missing content blocks: {raw_excerpt}"),
        });
    }
    Ok(())
}

/// Translate tool definitions to Anthropic format.
fn translate_tools(tools: &[ToolDefinition]) -> Vec<serde_json::Value> {
    tools
        .iter()
        .filter(|t| t.tool_type == "function")
        .map(|t| {
            let mut tool = serde_json::json!({
                "name": t.function.name,
                "input_schema": {
                    "type": "object",
                    "properties": t.function.parameters.get("properties").unwrap_or(&serde_json::json!({})),
                }
            });
            if !t.function.description.is_empty() {
                tool["description"] = serde_json::json!(t.function.description);
            }
            if let Some(req) = t.function.parameters.get("required").and_then(|r| r.as_array()) {
                let req_strs: Vec<&str> = req.iter().filter_map(|v| v.as_str()).collect();
                tool["input_schema"]["required"] = serde_json::json!(req_strs);
            }
            tool
        })
        .collect()
}

/// 思考块提取（思考链形态②，家族纯函数——定位是可测试性，非跨 lane 复用：
/// CLI lane 的 wire 不是 blocks 数组，无共享解析逻辑）。`type=="thinking"`
/// 的块取 `thinking` 字段文本（服务端摘要，API 不回传原文），多个块 `\n\n`
/// 拼接；`redacted_thinking`（上游加密块）跳过——API 语义即不可解，诚实边界。
fn thinking_from_blocks(blocks: &[serde_json::Value]) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    for block in blocks {
        if block.get("type").and_then(|t| t.as_str()) != Some("thinking") {
            continue;
        }
        if let Some(text) = block.get("thinking").and_then(|t| t.as_str())
            && !text.trim().is_empty()
        {
            parts.push(text);
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n\n"))
    }
}

/// Parse the Anthropic Messages API response.
fn parse_response(data: &serde_json::Value) -> LLMResponse {
    let mut content = String::new();
    let mut tool_calls = Vec::new();

    if let Some(blocks) = data.get("content").and_then(|c| c.as_array()) {
        for block in blocks {
            match block.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                "text" => {
                    if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                        content.push_str(text);
                    }
                }
                "tool_use" => {
                    let id = block
                        .get("id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let name = block
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let input = block.get("input").cloned().unwrap_or(serde_json::json!({}));

                    let arguments: HashMap<String, serde_json::Value> =
                        serde_json::from_value(input.clone()).unwrap_or_else(|_| {
                            let mut m = HashMap::new();
                            m.insert("raw".to_string(), input.clone());
                            m
                        });

                    tool_calls.push(ToolCall {
                        id,
                        call_type: Some("tool_use".to_string()),
                        function: Some(FunctionCall {
                            name: name.clone(),
                            arguments: serde_json::to_string(&input).unwrap_or_default(),
                        }),
                        name: Some(name),
                        arguments: Some(arguments),
                    });
                }
                // thinking / redacted_thinking 等块不走 content 累积——
                // thinking 由 thinking_from_blocks 统一收进 reasoning_content。
                _ => {}
            }
        }
    }

    let finish_reason = match data
        .get("stop_reason")
        .and_then(|r| r.as_str())
        .unwrap_or("stop")
    {
        "tool_use" => "tool_calls",
        "max_tokens" => "length",
        _ => "stop",
    };

    let usage = if let Some(u) = data.get("usage") {
        // 服务器可控 i64 负值钳 0（与流式 anthropic_final_chunk / http lane
        // extract_usage 同口径——敌意/故障端点负报数不流入计价）。
        let prompt = u
            .get("input_tokens")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .max(0);
        let completion = u
            .get("output_tokens")
            .and_then(|v| v.as_i64())
            .unwrap_or(0)
            .max(0);
        let cache_creation = u
            .get("cache_creation_input_tokens")
            .and_then(|v| v.as_i64())
            .map(|v| v.max(0));
        let cache_read = u
            .get("cache_read_input_tokens")
            .and_then(|v| v.as_i64())
            .map(|v| v.max(0));
        Some(UsageInfo {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: prompt.saturating_add(completion),
            // cached_tokens is intentionally None here; Anthropic uses cache_read_tokens
            // instead. The fallback chain in loop_executor.rs uses.or(cached_tokens).
            cached_tokens: None,
            cache_creation_tokens: cache_creation,
            cache_read_tokens: cache_read,
            reasoning_tokens: None,
        })
    } else {
        None
    };

    // 非流式 thinking 块提取（流式侧 thinking_delta 已有，此处补齐非流式
    // 通路——此前 `_ => {}` 直接丢弃）。
    let reasoning_content = data
        .get("content")
        .and_then(|c| c.as_array())
        .and_then(|blocks| thinking_from_blocks(blocks));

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

/// thinking 块 wire 兼容回退判定（aux 杂务通道回归根修）：
/// adaptive-thinking-only 模型（新 Claude 系，思考走服务端自适应）拒绝
/// **一切**显式 thinking 块——enabled 与 disabled 皆 400。三条件缺一
/// 不可：请求确实带了 thinking 块 + 4xx + 错误体点名 thinking 字段，
/// 避免把无关 4xx 误剥块重试。限 4xx：5xx 本就可 failover，不走剥块。
fn thinking_block_rejected(had_thinking: bool, status: u16, err_body: &str) -> bool {
    had_thinking
        && (400..500).contains(&status)
        && err_body.to_ascii_lowercase().contains("thinking")
}

/// Normalize the Anthropic base URL (strip trailing `/v1`).
pub fn normalize_base_url(url: &str) -> String {
    let base = url.trim().trim_end_matches('/');
    if base.is_empty() {
        return DEFAULT_BASE_URL.to_string();
    }
    let base = base.strip_suffix("/v1").unwrap_or(base);
    if base.is_empty() {
        DEFAULT_BASE_URL.to_string()
    } else {
        base.to_string()
    }
}

/// B2 端点分派判定（2026-12-14 F2）：该 api_base 是否指向 Anthropic 官方
/// 端点。与 `nemesis-config::provider_resolver::is_official_anthropic_base`
/// 同源逻辑（providers 不依赖 config，本地实现；两处语义须同步维护）。
/// 空串（= lane 默认 base，官方）或 host 恰为 `api.anthropic.com` → true；
/// 其他（中转站 / 自建代理 / 各家兼容网关）→ false。host 比较：剥 scheme、
/// 剥路径/查询、剥端口（端口不同 = 不同服务，不构成官方端点）、大小写
/// 不敏感。
fn is_official_anthropic_base(api_base: &str) -> bool {
    let trimmed = api_base.trim();
    if trimmed.is_empty() {
        return true;
    }
    let host_part = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let host_no_path = host_part.split(['/', '?', '#']).next().unwrap_or("");
    // 带端口：只有官方标准端口（443/80）按剥端口命中；其他端口 = 不同
    // 服务，不构成官方端点（无端口时回落**本段**剥路径结果，不回落
    // host_part——否则带路径形态整体判非官方）。
    match host_no_path.rsplit_once(':') {
        Some((h, port)) if port == "443" || port == "80" => {
            h.eq_ignore_ascii_case("api.anthropic.com")
        }
        Some(_) => false,
        None => host_no_path.eq_ignore_ascii_case("api.anthropic.com"),
    }
}

#[async_trait]
impl LLMProvider for AnthropicProvider {
    async fn chat(
        &self,
        messages: &[Message],
        tools: &[ToolDefinition],
        model: &str,
        options: &ChatOptions,
    ) -> Result<LLMResponse, FailoverError> {
        // 空模型名兜底先行（对内流式化与错误归因同源，与 http lane 同款）：
        // 此前兜底在 stream 分支之后，stream=yes + 空 model 时聚合器错误路径
        // 携带的是空串。
        let model = if model.is_empty() {
            &self.config.default_model
        } else {
            model
        };

        // per-model `stream` 键：`yes` = 内部流式化——复用固有
        // `chat_stream`（SSE 解析/tool_calls 累积/usage 全同源）聚合为非流式
        // `LLMResponse`，`chat()` 对调用方签名不变。语义对齐 protocol：构造期
        // 消费，改条目需重新设默认或重启。auto（缺省）维持非流式现状。
        if self.config.stream_mode == "yes" {
            let mut resp = collect_stream_response(
                "anthropic",
                model,
                AnthropicProvider::chat_stream(self, messages, tools, model, options),
            )
            .await?;
            // 文本形态工具调用修复与非流式同一出口语义（BUG-20261106-007
            // 同族——claude 协议中继后面的小模型同样会文本发射工具调用）。
            crate::http_provider::repair_text_tool_calls(
                "anthropic",
                model,
                &resp.content,
                &mut resp.tool_calls,
                &mut resp.finish_reason,
                tools,
            );
            return Ok(resp);
        }

        let api_key = self.get_api_key()?;

        let url = format!("{}/v1/messages", self.config.base_url.trim_end_matches('/'));
        let body = self.build_request_body(messages, tools, model, options);

        let mut resp = Self::post_messages(&self.client, &url, &api_key, model, &body).await?;

        let status = resp.status().as_u16();

        if status >= 400 {
            // 先取 Retry-After 头再消费 body（text() 按值拿走 resp）。
            let retry_after = crate::failover::retry_after_from_headers(resp.headers());
            let text = nemesis_utils::http_cap::read_error_body(resp).await;
            // thinking 块 wire 兼容回退（复查二轮发现）：adaptive-only
            // 模型（新 Claude 系）拒绝**一切**显式 thinking 块（400，enabled 与
            // disabled 皆然）——aux 杂务的 `thinking:{type:"disabled"}` 在这类
            // 模型上会从「服务端默认自适应思考」退化成两次 400 后诚实失败。
            // 带 thinking 块 + 4xx + 错误体点名 thinking 字段 → 剥块重试一次
            // （回落服务端默认语义，恢复旧行为）；GLM 等兼容端点 disabled 合法
            // 不受影响，非 thinking 拒绝的 4xx 照常上抛。
            if thinking_block_rejected(body.get("thinking").is_some(), status, &text) {
                tracing::warn!(
                    status,
                    model,
                    "anthropic lane: explicit thinking block rejected; retrying once without it (adaptive-thinking-only endpoint?)"
                );
                let mut retry_body = body.clone();
                if let Some(obj) = retry_body.as_object_mut() {
                    obj.remove("thinking");
                }
                resp =
                    Self::post_messages(&self.client, &url, &api_key, model, &retry_body).await?;
                let retry_status = resp.status().as_u16();
                if retry_status >= 400 {
                    let retry_after = crate::failover::retry_after_from_headers(resp.headers());
                    let retry_text = nemesis_utils::http_cap::read_error_body(resp).await;
                    return Err(FailoverError::classify_http_error_body(
                        "anthropic",
                        model,
                        retry_status,
                        &retry_text,
                        retry_after,
                    ));
                }
            } else {
                return Err(FailoverError::classify_http_error_body(
                    "anthropic",
                    model,
                    status,
                    &text,
                    retry_after,
                ));
            }
        }

        // body 读取与 JSON 解析拆分：resp.json() 一步把
        // 传输失败与解析失败混归 Format——body 中途断连伪装格式错误（不可
        // 重试），fallback 链直接终止不轮转。现传输失败→transport_error
        // （可重试，与 send/SSE 读路径同判）；解析失败→Format 带 body 摘要
        //（应用层，不可重试）。成功体有帽（BUG-20261115-024）：超限中途断开
        // →Unknown + "response body exceeds limit" 前缀（可重试）。
        // 读侧墙钟（NB-123 同族收口，2026-12-02 批 A）：非流式臂的 chunk()
        // 读循环同样不受 client 级 .timeout() 兜底。
        let raw = crate::body_cap::read_success_body_deadline(
            resp,
            crate::body_cap::read_deadline(self.config.timeout_secs),
            "anthropic",
            model,
        )
        .await?;
        let data: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| FailoverError::Format {
                provider: "anthropic".to_string(),
                message: format!(
                    "invalid JSON body: {} | body: {}",
                    e,
                    raw.chars().take(200).collect::<String>()
                ),
            })?;

        // 200-包装错误守卫（与流式 JSON 臂同一谓词，codex_200_guard 同族）：
        // error 体 / 缺 content 块的网关包装体在此亮 Format，不再落
        // parse_response 的空串静默成功。
        anthropic_200_guard(&data, &raw.chars().take(200).collect::<String>())?;

        // 文本形态工具调用修复（与 http lane 同一出口语义）：wire 未带
        // tool_use 块时从 content 恢复（DSML/JSON/XML 文本发射，白名单过滤
        // 宁可不修复不可误修复）。标准 tool_use 在场时 repair 短路零开销。
        let mut resp = parse_response(&data);
        crate::http_provider::repair_text_tool_calls(
            "anthropic",
            model,
            &resp.content,
            &mut resp.tool_calls,
            &mut resp.finish_reason,
            tools,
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
        // trait 投影（B 根修）：trait 默认实现是「不支持」，anthropic
        // lane 在此接通真流式（此前该协议整条 lane 无流式能力）。完全限定调用
        // 解析到本类型固有 impl。
        AnthropicProvider::chat_stream(self, messages, tools, model, options)
    }

    fn stream_preferred(&self, _model: &str) -> bool {
        // 与 chat() 的内部切换同判据（986 行）：anthropic lane auto = 非流式
        // （stream 键语义），显式 yes 才流式。
        self.config.stream_mode == "yes"
    }

    fn default_model(&self) -> &str {
        &self.config.default_model
    }

    fn name(&self) -> &str {
        "anthropic"
    }
}

#[cfg(test)]
mod tests;
