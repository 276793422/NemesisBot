//! LLM 消息/响应/Provider trait（LlmMessage/LlmResponse/LlmProvider）、观察者消息值提取、chat_call_bounded、wait_estop_engaged。
//!
//! 自 `loop.rs` 物理搬迁；语义零变化。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

/// A simplified LLM message used for building requests.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmMessage {
    pub role: String,
    pub content: String,
    pub tool_calls: Option<Vec<ToolCallInfo>>,
    pub tool_call_id: Option<String>,
    /// Reasoning content from thinking-mode models, passed back to the API.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub reasoning_content: Option<String>,
    /// （多模态，goal）：本条消息携带的图片（已水合的
    /// base64 字节）。历史存储只留路径引用（`ConversationTurn.image_refs`），
    /// build_messages 组包时经 `hydrate_image_refs` 每轮重读填充；文件已删
    /// → 占位文本进 content。旧请求重放/下游适配器忽略此字段即纯文本路径，
    /// `#[serde(default)]` 保旧快照兼容。
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub images: Vec<crate::image_attach::LlmImage>,
}

/// F-J（四轮盲审）：observer 事件里 images[].data 的省略标记。
pub const OBSERVER_IMAGE_DATA_MARKER: &str =
    "[图片字节已省略：observer 事件不落 base64，路径见 path]";

/// observer 事件的 messages 序列化（F-J 统一定义）。
///
/// build_messages 水合后的 `LlmMessage.images[].data` 是完整图片 base64
/// （单图 ≤25MB、每消息 ≤8 张）。逐轮 `serde_json::to_value` 若原样发射，
/// 字节会被复制进 observer 事件下游（to_callback_json /
/// request_logger_observer 的 01.AI.Request.raw.json），8×25MB 图 ≈ 每轮
/// ~270MB JSON 的磁盘/内存放大。此处在**发射源**把非空 `data` 替换为
/// [`OBSERVER_IMAGE_DATA_MARKER`]（保留 path/media_type 供排障定位）——
/// 下游消费方（loop_executor::to_callback_json / request_logger_observer）
/// 序列化的是事件里的值，源头干净则全链干净。真实 LLM 请求不受影响
/// （只改序列化副本，`messages` 本体原样上行）。
pub fn observer_msg_values(msgs: &[LlmMessage]) -> Vec<serde_json::Value> {
    msgs.iter()
        .filter_map(|m| {
            let mut v = serde_json::to_value(m).ok()?;
            if let Some(images) = v.get_mut("images").and_then(|i| i.as_array_mut()) {
                for img in images.iter_mut() {
                    let has_data = img
                        .get("data")
                        .and_then(|d| d.as_str())
                        .is_some_and(|s| !s.is_empty());
                    if let (true, Some(obj)) = (has_data, img.as_object_mut()) {
                        obj.insert(
                            "data".to_string(),
                            serde_json::Value::String(OBSERVER_IMAGE_DATA_MARKER.to_string()),
                        );
                    }
                }
            }
            Some(v)
        })
        .collect()
}

/// A simplified LLM response.
#[derive(Debug, Clone)]
pub struct LlmResponse {
    /// Text content of the response. May be empty if tool_calls are present.
    pub content: String,
    /// Tool calls requested by the LLM, if any.
    pub tool_calls: Vec<ToolCallInfo>,
    /// Whether the LLM indicated it is finished (no more tool calls).
    pub finished: bool,
    /// Reasoning content from thinking-mode models.
    pub reasoning_content: Option<String>,
    /// （无人值守）：provider 归一化的停止原因
    /// （"stop"/"length"/...，anthropic/openai lane 均已归一）。翻倍阶梯
    /// （[`super::length_escalation`]）的判定输入；None = 适配器未提供。
    pub finish_reason: Option<String>,
    /// 翻倍阶梯实际生效的最后一次 max_tokens（仅当本调用发生过翻倍
    /// 重试才 Some）——`handle_length_continuation` 的 token_cap 判定与触顶
    /// 文案用它取代 st.chat_opts 的陈旧配置值。
    pub escalated_to: Option<u64>,
    /// Token usage from the provider response.
    pub usage: Option<crate::loop_executor::ObserverUsageInfo>,
    /// Raw HTTP request body (for raw logging mode).
    pub raw_request_body: Option<serde_json::Value>,
    /// Raw HTTP response body (for raw logging mode).
    pub raw_response_body: Option<String>,
}

/// Trait for LLM providers used by the agent loop.
#[async_trait]
pub trait LlmProvider: Send + Sync {
    /// Send a chat request and return the response, or an error if the call fails.
    ///
    /// The agent loop uses the `Err` variant to detect context-window errors
    /// (token limit, context length exceeded, etc.) and trigger history compression.
    ///
    /// The `options` parameter controls generation parameters (temperature, max_tokens, etc.).
    /// Pass `None` to use provider defaults.
    ///
    /// The `tools` parameter provides tool definitions for function calling.
    async fn chat(
        &self,
        model: &str,
        messages: Vec<LlmMessage>,
        options: Option<crate::types::ChatOptions>,
        tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String>;

    /// （内部专项）：流式增量 lane。语义与 [`Self::chat`]
    /// 完全一致（同参同返回），额外在**内容增量**到达时同步回调 `on_delta`
    /// （合并窗口在 sink 侧，实现方可按块直呼）。默认实现忽略回调、直接
    /// 委托 `chat()`——非流式 provider / CLI 型 provider / 测试桩行为字节
    /// 不变，无需逐一实现。
    ///
    /// 回调取 owned `String`：`#[async_trait]` 会给 `dyn Fn(&str)` 的参数
    /// 生命周期做显式展开（非 higher-ranked），跨函数传递与任意借用点调用
    /// 会撞 "one type is more general" 推断失败——owned 形态绕开整类问题，
    /// 每增量一次小串分配可忽略（deltas 本就是新串）。
    ///
    /// 实现约定：provider 不支持流式（`chat_stream` 缺省 = 首块即
    /// `FailoverError::Unknown`"not implemented"）时实现方应**静默回落**
    /// 非流式调用（成功后合成一条增量回调），调用方无感知。
    async fn chat_streamed(
        &self,
        model: &str,
        messages: Vec<LlmMessage>,
        options: Option<crate::types::ChatOptions>,
        tools: Vec<crate::types::ToolDefinition>,
        on_delta: &(dyn Fn(String) + Send + Sync),
    ) -> Result<LlmResponse, String> {
        let _ = on_delta;
        self.chat(model, messages, options, tools).await
    }

    /// （内部专项，B3 2026-11-09）：带**思考增量**的流式 lane。语义与
    /// [`Self::chat_streamed`] 完全一致，额外在思考片段到达时同步回调
    /// `on_reasoning_delta`（片段 = 新增文本，调用方拼接；终态
    /// `reasoning_content` 仍随响应整体携带全文——回调面与终态面不重复）。
    /// 默认实现忽略思考回调、委托 `chat_streamed`——CLI 型 provider、codex
    /// lane（无增量形态）、全部测试桩行为字节不变，无需逐一实现。
    async fn chat_streamed_with_reasoning(
        &self,
        model: &str,
        messages: Vec<LlmMessage>,
        options: Option<crate::types::ChatOptions>,
        tools: Vec<crate::types::ToolDefinition>,
        on_delta: &(dyn Fn(String) + Send + Sync),
        on_reasoning_delta: &(dyn Fn(String) + Send + Sync),
    ) -> Result<LlmResponse, String> {
        let _ = on_reasoning_delta;
        self.chat_streamed(model, messages, options, tools, on_delta)
            .await
    }

    /// Provider 标识名（gateway heartbeat 降级判定——
    /// NullProvider 返回 "null" 时心跳安静跳过，热切真实模型后自动恢复）。
    /// 默认空串：测试桩与不关心该判定的实现无需逐一实现。
    fn name(&self) -> &str {
        ""
    }

    /// 降级事实取件口（fallback 用户面标注链路第二跳）：本次响应若由
    /// 备选（fallback 链非首级）应答，返回「主模型 → 实际应答方」注记。
    /// **取件即清**（last-call 语义）——主路径每次成功调用后由
    /// [`AgentLoop::chat_call_escalating`] 统一取件，按调用所属会话键
    /// 存入 loop 注记表（BUG-20261120-013：按会话键隔离，跨会话并行
    /// turn 各写各键不串台）。默认 None：测试桩 / CLI 型 / 单模型装配
    /// （无链）行为字节不变，无需逐一实现。
    fn take_response_degradation(&self) -> Option<String> {
        None
    }
}

impl AgentLoop {
    /// 单次上游调用统一包超时——挂死连接（429/网络
    /// 黑洞后不回响应体）按超时失败计，不再无限等待（实测挂死 27 分钟）。
    /// 四个调用点（首捕 / 429 重试环 / transient 环 / hook 重呼）统一走
    /// 这里；`call_timeout` = 0 关闭超时（退回旧行为）。超时文案带
    /// "timed out"（transient 判定词表既有成员）：首捕挂死超时后自然落入
    /// transient 环有限重试，不会一次终局也不会无限挂。
    pub(crate) async fn chat_call_bounded(
        call_timeout: u64,
        provider: &std::sync::Arc<dyn LlmProvider>,
        model: &str,
        messages: Vec<LlmMessage>,
        options: Option<crate::types::ChatOptions>,
        tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        let call = provider.chat(model, messages, options, tools);
        let result = if call_timeout == 0 {
            call.await
        } else {
            match tokio::time::timeout(std::time::Duration::from_secs(call_timeout), call).await {
                Ok(r) => r,
                Err(_) => Err(format!(
                    "上游调用超时（{call_timeout}s 无响应，upstream timed out）"
                )),
            }
        };
        // #13 端点健康埋点（W3 批二）：主通道单一出口——首捕/429 环/
        // transient 环/hook 重呼/长度阶梯重发全经此（流式形态是 provider
        // 包装器，包装后同样从 chat() 进）。杂务通道（compact/标题/探针）
        // 不经此函数，不污染主模型健康判定。record 内部 fire-and-forget。
        // compliance 双闸（批 0 编译裁剪）：endpoint_health 模块属 W1-W6
        // 增强包射程（nemesis-security 侧挂 compliance cfg）。
        #[cfg(all(feature = "security", feature = "compliance"))]
        {
            let ok = result.is_ok();
            let alias = model.to_string();
            nemesis_security::endpoint_health::record(&alias, ok);
        }
        result
    }

    /// Wait until the e-stop watch flips to engaged, or forever if no
    /// receiver is wired (`None` → pending, i.e. the select arm never fires).
    ///
    /// Extracted verbatim from the estop arm of the primary LLM-call select
    /// — the post-LLM hook retry re-call needs the identical
    /// subscribe-window-safe wait (if already engaged at subscribe time,
    /// return immediately instead of waiting for the NEXT change).
    pub(crate) async fn wait_estop_engaged(rx: Option<&mut tokio::sync::watch::Receiver<bool>>) {
        match rx {
            Some(rx) => {
                // 订阅时已经 engaged（checkpoint A → subscribe 之间的窗口）
                // → 立刻 return，否则 changed() 会干等下一次变化、漏掉这次。
                if *rx.borrow() {
                    return;
                }
                while rx.changed().await.is_ok() {
                    if *rx.borrow() {
                        return;
                    }
                }
            }
            None => {
                std::future::pending::<()>().await;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 自由函数归位（c 自 loop.rs 根搬迁；仅增 pub(crate) 可见性标注）
// ---------------------------------------------------------------------------

/// Format messages for log output, truncating long content.
///
/// Returns a human-readable multi-line representation of the message list
/// suitable for debug logging.
#[cfg(test)]
pub fn format_messages_for_log(messages: &[LlmMessage]) -> String {
    if messages.is_empty() {
        return "[]".to_string();
    }

    let mut result = String::from("[\n");
    for (i, msg) in messages.iter().enumerate() {
        result.push_str(&format!("  [{}] Role: {}\n", i, msg.role));

        if let Some(ref tool_calls) = msg.tool_calls {
            result.push_str("  ToolCalls:\n");
            for tc in tool_calls {
                let args_preview = truncate(&tc.arguments, 200);
                result.push_str(&format!("    - ID: {}, Name: {}\n", tc.id, tc.name));
                result.push_str(&format!("      Arguments: {}\n", args_preview));
            }
        }

        if !msg.content.is_empty() {
            let content_preview = truncate(&msg.content, 200);
            result.push_str(&format!("  Content: {}\n", content_preview));
        }

        if let Some(ref tcid) = msg.tool_call_id {
            result.push_str(&format!("  ToolCallID: {}\n", tcid));
        }

        result.push('\n');
    }
    result.push(']');
    result
}

/// Format tools for log output.
#[cfg(test)]
pub fn format_tools_for_log(tools: &[ToolCallInfo]) -> String {
    if tools.is_empty() {
        return "[]".to_string();
    }
    let mut result = String::from("[\n");
    for tc in tools {
        let args_preview = truncate(&tc.arguments, 200);
        result.push_str(&format!(
            "  - ID: {}, Name: {}, Args: {}\n",
            tc.id, tc.name, args_preview
        ));
    }
    result.push(']');
    result
}

/// Truncate a string to a maximum byte length, appending "..." if truncated.
/// UTF-8 safe: finds the nearest char boundary before slicing.
pub fn truncate(s: &str, max_len: usize) -> String {
    nemesis_types::utils::truncate(s, max_len)
}
