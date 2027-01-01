//! MCP tool adapter.
//!
//! Bridges MCP tools to the NemesisBot tool system. Each MCP tool exposed by
//! a remote server is wrapped in an `McpAdapter` that translates between the
//! NemesisBot `ToolDefinition` format and MCP's JSON-RPC tool invocation
//! protocol.

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::time::timeout;

use crate::client::{Client, ClientError};
use crate::types::*;

// ---------------------------------------------------------------------------
// NemesisBot tool types (local to avoid circular dependency)
// ---------------------------------------------------------------------------
// The adapter defines its own lightweight tool interface rather than depending
// on the full nemesis-types crate. Higher-level code can bridge these types
// to the agent system.

/// A tool definition in NemesisBot format.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Unique tool name (prefixed with server name to avoid collisions).
    pub name: String,
    /// Human-readable description.
    pub description: String,
    /// JSON Schema describing the expected input parameters.
    pub parameters: serde_json::Value,
    /// Server 自述行为提示（从 McpTool.annotations 透传；老 server 不带
    /// = None）。消费点：连接器独占镜像基线定档（nemesis-connectors registry）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<super::types::McpToolAnnotations>,
}

/// The result of executing a tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolResult {
    /// The text content of the result.
    pub content: String,
    /// Whether the tool execution resulted in an error.
    pub is_error: bool,
}

impl ToolResult {
    /// Create a successful result.
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
        }
    }

    /// Create an error result.
    pub fn err(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
        }
    }
}

/// Trait for a tool that can be executed by the NemesisBot agent.
#[async_trait]
pub trait Tool: Send + Sync {
    /// Return the tool definition.
    fn definition(&self) -> &ToolDefinition;

    /// Execute the tool with the given arguments.
    async fn execute(&self, args: serde_json::Value) -> ToolResult;
}

/// MCP 图像落盘槽（Phase 5 F1）：adapter 收到 MCP server 返回的 image
/// content（base64 data）时调用——实现方把字节落盘为文件并返回绝对路径
/// 文本；返回 None = 落盘失败/拒收（超限/非图片字节），回落诚实元信息注记
/// （既有行为，零回归）。mime 参数是 server 自报的 `mimeType`（可能缺失
/// 或不准，实现方按字节 magic 自行校验）。
pub type McpImageSink = std::sync::Arc<dyn Fn(&str, &[u8]) -> Option<String> + Send + Sync>;

// ---------------------------------------------------------------------------
// McpAdapter
// ---------------------------------------------------------------------------

/// Adapter that wraps an MCP tool as a NemesisBot `Tool`.
///
/// The tool name is prefixed with the MCP server name (sanitized) to avoid
/// naming collisions when multiple MCP servers are connected.
///
/// Format: `mcp_<server_name>_<tool_name>`
pub struct McpAdapter {
    /// The MCP client used to invoke the tool (Arc<Mutex> for interior mutability).
    client: std::sync::Arc<tokio::sync::Mutex<Box<dyn Client>>>,
    /// The MCP tool definition.
    mcp_tool: McpTool,
    /// The cached NemesisBot tool definition.
    tool_def: ToolDefinition,
    /// Default execution timeout.
    timeout: Duration,
}

impl McpAdapter {
    /// Create a new adapter for the given MCP tool.
    ///
    /// The `client` must already be initialized (server info available).
    pub fn new(client: Box<dyn Client>, mcp_tool: McpTool) -> Self {
        let server_name = client
            .server_info()
            .map(|info| sanitize_name(&info.name))
            .unwrap_or_else(|| "unknown".to_string());

        let tool_name = sanitize_name(&mcp_tool.name);
        let prefixed_name = format!("mcp_{server_name}_{tool_name}");

        let description = match &mcp_tool.description {
            Some(desc) => format!("[MCP:{server_name}] {desc}"),
            None => format!("[MCP:{server_name}] MCP tool: {tool_name}"),
        };

        let parameters = sanitize_schema(mcp_tool.input_schema.clone());

        let tool_def = ToolDefinition {
            name: prefixed_name,
            description,
            parameters,
            annotations: mcp_tool.annotations.clone(),
        };

        Self {
            client: std::sync::Arc::new(tokio::sync::Mutex::new(client)),
            mcp_tool,
            tool_def,
            timeout: Duration::from_secs(30),
        }
    }

    /// Set the execution timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Return a reference to the underlying MCP tool definition.
    pub fn mcp_tool(&self) -> &McpTool {
        &self.mcp_tool
    }
}

#[async_trait]
impl Tool for McpAdapter {
    fn definition(&self) -> &ToolDefinition {
        &self.tool_def
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        let args_map: HashMap<String, serde_json::Value> = if args.is_object() {
            serde_json::from_value(args).unwrap_or_default()
        } else {
            HashMap::new()
        };

        let args_value = serde_json::to_value(&args_map).unwrap_or(serde_json::json!({}));

        // Execute with timeout. 锁获取在超时窗外（BUG-20261128-028）：同
        // server 的全部 adapter 共享一把 client 锁，并行批内前序调用逼近
        // 超时会让后续调用在请求发出前就假报 "timed out"——排队等锁是
        // 调度语义，不计入执行预算。
        let mut guard = self.client.lock().await;
        let call = guard.call_tool(&self.mcp_tool.name, args_value);
        let result = match timeout(self.timeout, call).await {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => {
                return ToolResult::err(format!("MCP tool '{}' error: {}", self.mcp_tool.name, e));
            }
            Err(_) => {
                return ToolResult::err(format!(
                    "MCP tool '{}' timed out after {:?}",
                    self.mcp_tool.name, self.timeout
                ));
            }
        };

        // Check if tool returned an error.
        if result.is_error {
            let err_msg: String = result
                .content
                .iter()
                .filter(|c| c.content_type == "text")
                .filter_map(|c| c.text.as_deref())
                .collect::<Vec<&str>>()
                .join("; ");

            return ToolResult::err(format!(
                "MCP tool '{}' returned error: {}",
                self.mcp_tool.name,
                if err_msg.is_empty() {
                    "unknown error"
                } else {
                    &err_msg
                }
            ));
        }

        // Extract text content from result.
        let text_parts: Vec<String> = result
            .content
            .iter()
            .map(|c| match c.content_type.as_str() {
                "text" => c.text.clone().unwrap_or_default(),
                "image" => image_or_audio_note(c, "Image"),
                "audio" => image_or_audio_note(c, "Audio"),
                "resource" => resource_content_text(c),
                _ => c.text.clone().unwrap_or_default(),
            })
            .collect();

        ToolResult::ok(text_parts.join("\n"))
    }
}

// ---------------------------------------------------------------------------
// Factory: create adapters from a connected client
// ---------------------------------------------------------------------------

/// Create NemesisBot tool adapters for all tools available on an MCP server.
///
/// The client must already be initialized. On success, returns a vector of
/// boxed `Tool` trait objects, one for each MCP tool on the server.
pub async fn create_tools_from_client(
    client: Box<dyn Client>,
) -> Result<Vec<Box<dyn Tool>>, ClientError> {
    // We need a mutable reference to call list_tools, but we also need to
    // share the client across all adapters. We'll use a shared wrapper.
    let shared = std::sync::Arc::new(tokio::sync::Mutex::new(client));

    // List tools from the server.
    let tools = {
        let mut guard = shared.lock().await;
        guard.list_tools().await?
    };

    let mut adapters: Vec<Box<dyn Tool>> = Vec::new();

    for mcp_tool in tools {
        // For each tool, create a thin wrapper that clones the Arc.
        let adapter = ArcClientAdapter {
            client: shared.clone(),
            mcp_tool: mcp_tool.clone(),
            tool_def: {
                let guard = shared.lock().await;
                let server_name = guard
                    .server_info()
                    .map(|info| sanitize_name(&info.name))
                    .unwrap_or_else(|| "unknown".to_string());

                let tool_name = sanitize_name(&mcp_tool.name);
                let prefixed_name = format!("mcp_{server_name}_{tool_name}");

                let description = match &mcp_tool.description {
                    Some(desc) => format!("[MCP:{server_name}] {desc}"),
                    None => format!("[MCP:{server_name}] MCP tool: {tool_name}"),
                };

                let parameters = sanitize_schema(mcp_tool.input_schema.clone());

                ToolDefinition {
                    name: prefixed_name,
                    description,
                    parameters,
                    annotations: mcp_tool.annotations.clone(),
                }
            },
            timeout: Duration::from_secs(30),
            // 无槽工厂（既有调用方兼容路径）——图像回落旧注记行为。
            image_sink: None,
        };
        adapters.push(Box::new(adapter));
    }

    Ok(adapters)
}

/// Create tool adapters using an explicit server name (instead of server_info).
///
/// Use this when the config name differs from the server's self-reported name.
pub async fn create_tools_from_client_named(
    client: Box<dyn Client>,
    server_name: &str,
    timeout_secs: u64,
) -> Result<Vec<Box<dyn Tool>>, ClientError> {
    create_tools_from_client_named_with_sink(client, server_name, timeout_secs, None).await
}

/// 一个 server 的全部工具适配器共享的 client 句柄（同 server 工具调用经
/// 这把锁串行）。B70 同连接刷新（manager `refresh_tools`）沿用**同一**
/// 句柄重拉目录重建适配器——在册旧适配器与新适配器同源，不新建连接、
/// 不重启 server 进程。
pub type SharedClient = std::sync::Arc<tokio::sync::Mutex<Box<dyn Client>>>;

/// [`create_tools_from_client_named`] 的带槽变体（Phase 5 F1）：
/// `image_sink` 注入每个适配器——MCP server 返回 image content 时经槽
/// 落盘（`[Image saved: <path>]` 注记），None = 旧占位行为。
pub async fn create_tools_from_client_named_with_sink(
    client: Box<dyn Client>,
    server_name: &str,
    timeout_secs: u64,
    image_sink: Option<McpImageSink>,
) -> Result<Vec<Box<dyn Tool>>, ClientError> {
    let shared: SharedClient = std::sync::Arc::new(tokio::sync::Mutex::new(client));
    create_tools_from_shared_named_with_sink(shared, server_name, timeout_secs, image_sink).await
}

/// [`create_tools_from_client_named_with_sink`] 的共享句柄形态（B70）：
/// 调用方要保留 client 句柄时用——manager 发现路径登记句柄供后续同连接
/// 刷新消费。client 须已 initialize；内部等锁无界（全新 client 天然无
/// 并发持锁者；在册连接的刷新走 manager `refresh_tools` 的有界等锁 +
/// [`build_adapters_from_shared`]）。
pub async fn create_tools_from_shared_named_with_sink(
    shared: SharedClient,
    server_name: &str,
    timeout_secs: u64,
    image_sink: Option<McpImageSink>,
) -> Result<Vec<Box<dyn Tool>>, ClientError> {
    let tools = {
        let mut guard = shared.lock().await;
        guard.list_tools().await?
    };
    Ok(build_adapters_from_shared(
        tools,
        shared,
        server_name,
        timeout_secs,
        image_sink,
    ))
}

/// 把已 list 到的目录建成适配器（同步 builder，两条工厂共用的语义单点）：
/// 配置名前缀 / 描述 / schema 清洗 / 同 server 工具名 sanitize 互撞保首个。
pub(crate) fn build_adapters_from_shared(
    tools: Vec<McpTool>,
    shared: SharedClient,
    server_name: &str,
    timeout_secs: u64,
    image_sink: Option<McpImageSink>,
) -> Vec<Box<dyn Tool>> {
    let srv = sanitize_name(server_name);

    let mut adapters: Vec<Box<dyn Tool>> = Vec::new();
    // 同 server 工具名 sanitize 互撞检测（缺陷 17 同族——server 名前缀互撞
    // 已有 sanitize_prefix_collisions 三面检测，server 内工具名层面此前无人管）：
    // MCP 工具名允许 `.`/`-` 等字符，`file.read` 与 `file_read` sanitize 后
    // 前缀名逐字节相同——无检测时注册 map 后到者覆盖，一个工具静默死亡且
    // 名字路由到错误执行体（描述与行为错配）。处置对齐缺陷 17 先例：
    // 首个挂载（list_tools 顺序，确定性），后续丢弃 + loud warn。
    let mut seen_prefixed: std::collections::HashSet<String> = Default::default();

    for mcp_tool in tools {
        let tool_name = sanitize_name(&mcp_tool.name);
        let prefixed_name = format!("mcp_{srv}_{tool_name}");
        if !seen_prefixed.insert(prefixed_name.clone()) {
            tracing::warn!(
                server = %server_name,
                tool = %mcp_tool.name,
                prefixed = %prefixed_name,
                "[McpManager] Tool names collide after sanitization — keeping the first listed tool, dropping this one; rename one on the server"
            );
            continue;
        }

        let description = match &mcp_tool.description {
            Some(desc) => format!("[MCP:{server_name}] {desc}"),
            None => format!("[MCP:{server_name}] MCP tool: {tool_name}"),
        };

        let parameters = sanitize_schema(mcp_tool.input_schema.clone());

        let tool_def = ToolDefinition {
            name: prefixed_name,
            description,
            parameters,
            annotations: mcp_tool.annotations.clone(),
        };

        let adapter = ArcClientAdapter {
            client: shared.clone(),
            mcp_tool,
            tool_def,
            timeout: Duration::from_secs(if timeout_secs > 0 { timeout_secs } else { 30 }),
            image_sink: image_sink.clone(),
        };
        adapters.push(Box::new(adapter));
    }

    adapters
}

/// Internal adapter that uses an Arc<Mutex<Client>> for shared access.
struct ArcClientAdapter {
    client: SharedClient,
    mcp_tool: McpTool,
    tool_def: ToolDefinition,
    timeout: Duration,
    /// 图像落盘槽（Phase 5 F1）。None = 旧行为（诚实元信息注记，字节
    /// 不透传）——构造路径默认 None，仅 manager 显式 set 后经
    /// `create_tools_from_client_named_with_sink` 注入。
    image_sink: Option<super::adapter::McpImageSink>,
}

#[async_trait]
impl Tool for ArcClientAdapter {
    fn definition(&self) -> &ToolDefinition {
        &self.tool_def
    }

    async fn execute(&self, args: serde_json::Value) -> ToolResult {
        let args_map: HashMap<String, serde_json::Value> = if args.is_object() {
            serde_json::from_value(args).unwrap_or_default()
        } else {
            HashMap::new()
        };

        let args_value = serde_json::to_value(&args_map).unwrap_or(serde_json::json!({}));

        // 锁获取在超时窗外（BUG-20261128-028，与 McpAdapter::execute 同族）：
        // 排队等锁是调度语义，不计入执行预算。
        let mut guard = self.client.lock().await;
        // B63：等待时钟在场 = 任务轮询路径——用户在问题卡上作答的时间经
        // begin_call/paused_total 从执行预算扣除（外推超时闸）。
        let clock = guard.wait_clock();
        if let Some(clock) = &clock {
            clock.begin_call();
        }
        let budget = guard.call_budget(&self.mcp_tool).unwrap_or(self.timeout);
        let call = guard.call_tool_with_task_support(
            &self.mcp_tool.name,
            args_value,
            crate::tasks::TaskSupport::from_tool(&self.mcp_tool),
        );

        let result = match clock {
            None => {
                // 无等待时钟（mock/测试双与不装钩子的实现）= 既有路径：
                // 单层 timeout 包裹。
                match timeout(self.timeout.max(budget), call).await {
                    Ok(Ok(result)) => result,
                    Ok(Err(e)) => {
                        return ToolResult::err(format!(
                            "MCP tool '{}' error: {}",
                            self.mcp_tool.name, e
                        ));
                    }
                    Err(_) => {
                        return ToolResult::err(format!(
                            "MCP tool '{}' timed out after {:?}",
                            self.mcp_tool.name, self.timeout
                        ));
                    }
                }
            }
            Some(clock) => {
                // 任务路径：超时闸 = 预算 + 累计暂停（deadline 每轮重算——
                // 暂停发生在循环中途也要顺延）；暂停期间只睡短切片（恢复
                // 即醒），非暂停期睡到 deadline。绝不 timeout-drop 内层
                // call future（任务轮询被 drop = server 侧任务悬挂无主）。
                let started = std::time::Instant::now();
                tokio::pin!(call);
                loop {
                    let deadline = started + budget + clock.paused_total();
                    let now = std::time::Instant::now();
                    if now >= deadline && !clock.is_paused() {
                        return ToolResult::err(format!(
                            "MCP tool '{}' timed out after {:?}",
                            self.mcp_tool.name, budget
                        ));
                    }
                    let nap = if clock.is_paused() {
                        Duration::from_millis(250)
                    } else {
                        deadline.saturating_duration_since(now)
                    };
                    tokio::select! {
                        biased;
                        r = &mut call => match r {
                            Ok(result) => break result,
                            Err(e) => {
                                return ToolResult::err(format!(
                                    "MCP tool '{}' error: {}",
                                    self.mcp_tool.name, e
                                ));
                            }
                        },
                        _ = tokio::time::sleep(nap) => {}
                    }
                }
            }
        };

        if result.is_error {
            let err_msg: String = result
                .content
                .iter()
                .filter(|c| c.content_type == "text")
                .filter_map(|c| c.text.as_deref())
                .collect::<Vec<&str>>()
                .join("; ");

            return ToolResult::err(format!(
                "MCP tool '{}' returned error: {}",
                self.mcp_tool.name,
                if err_msg.is_empty() {
                    "unknown error"
                } else {
                    &err_msg
                }
            ));
        }

        let text_parts: Vec<String> = result
            .content
            .iter()
            .map(|c| match c.content_type.as_str() {
                "text" => c.text.clone().unwrap_or_default(),
                "image" => image_content_note(c, self.image_sink.as_ref()),
                "audio" => image_or_audio_note(c, "Audio"),
                "resource" => resource_content_text(c),
                _ => c.text.clone().unwrap_or_default(),
            })
            .collect();

        ToolResult::ok(text_parts.join("\n"))
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// image/audio content 按规范消费 `data`（base64）+
/// `mimeType` 字段——此前 ToolContent 缺这两个字段、臂从规范不存在的 `text`
/// 取数，真实 server（按 MCP 规范把 base64 放 `data`）的图像 content 反序列
/// 化后恒产空占位 `[Image: ]`。base64 不透传 LLM 文本通道（token 爆炸且非
/// vision 链路），给诚实元信息注记；无 `data` 时回落 `text`（兼容违例
/// server 与既有 fixture 形态），双无 → `(no data)`。
fn image_or_audio_note(c: &crate::types::ToolContent, kind: &str) -> String {
    match (&c.data, &c.mime_type) {
        (Some(d), Some(m)) => format!(
            "[{kind}: {m}, {} bytes base64 (data not passed through)]",
            d.len()
        ),
        (Some(d), None) => format!(
            "[{kind}: unknown type, {} bytes base64 (data not passed through)]",
            d.len()
        ),
        (None, _) => match &c.text {
            Some(t) => format!("[{kind}: {t}]"),
            None => format!("[{kind}: (no data)]"),
        },
    }
}

/// image content 注记（Phase 5 F1）：有落盘槽且 base64 解码成功 → 槽落盘
/// Some(路径) = 产出 `[Image saved: <path>]`（下游 bridge 解析该标记把
/// 路径推进 tool_images 槽，随 tool 轮进 vision 通路）；槽缺席 / 解码失败
/// / 落盘拒收（None）= 回落 [`image_or_audio_note`] 诚实元信息注记
/// （字节不透传，行为与旧版一致）。
fn image_content_note(c: &crate::types::ToolContent, sink: Option<&McpImageSink>) -> String {
    let (Some(sink), Some(data)) = (sink, &c.data) else {
        return image_or_audio_note(c, "Image");
    };
    use base64::Engine;
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(data.as_bytes()) else {
        return image_or_audio_note(c, "Image");
    };
    let mime = c.mime_type.as_deref().unwrap_or("");
    match sink(mime, &bytes) {
        Some(path) => format!("[Image saved: {path}]"),
        None => image_or_audio_note(c, "Image"),
    }
}

/// resource content 按规范消费嵌套 `resource` 对象——
/// 文本资源（`text`）真内容透传给 LLM（资源嵌入的本意），二进制资源（`blob`）
/// 给诚实元信息注记不透传；此前 ToolContent 缺 `resource` 字段，真实 server
/// 的 resource content 反序列化后恒产空占位 `[Resource: ]`。无嵌套对象时
/// 回落 `text`（兼容违例 server 与既有 fixture 形态）。
fn resource_content_text(c: &crate::types::ToolContent) -> String {
    match &c.resource {
        Some(r) => {
            let head = format!("[Resource {}]", r.uri);
            if let Some(t) = &r.text {
                format!("{head}\n{t}")
            } else if let Some(b) = &r.blob {
                format!(
                    "{head} binary ({} bytes base64, data not passed through)",
                    b.len()
                )
            } else {
                head
            }
        }
        None => match &c.text {
            Some(t) => format!("[Resource: {t}]"),
            None => "[Resource: (no data)]".to_string(),
        },
    }
}

/// Sanitize a string for use as a tool identifier component.
///
/// Lowercases the input and replaces any character that's not alphanumeric
/// or an underscore with an underscore.
pub fn sanitize_name(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// 检测 server 名单中 sanitize 后工具前缀相撞的分组（
/// 缺陷 17）：`pet.v2` 与 `pet-v2` 都归一为 `mcp_pet_v2_`——热重载
/// `find_new_servers` 会把第二个当「已注册」静默过滤（永不挂载），启动
/// 全量挂载则工具键互相覆盖（后注册者胜）。检测统一定义：加载面
/// （`McpManager::load_config`，覆盖启动 + 热重载）与写面（CLI `mcp add`
/// / Dashboard server_add）共用本函数。吃名字迭代器（manager 传类型化
/// 名单、CLI/web 传 raw JSON 名字，免 serde 往返）。返回只含冲突组的
/// `(prefix, colliding names)` 列表。
pub fn sanitize_prefix_collisions<'a>(
    names: impl IntoIterator<Item = &'a str>,
) -> Vec<(String, Vec<String>)> {
    let mut groups: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for name in names {
        let prefix = format!("mcp_{}_", sanitize_name(name));
        groups.entry(prefix).or_default().push(name.to_string());
    }
    groups
        .into_iter()
        .filter(|(_, names)| names.len() > 1)
        .collect()
}

/// Sanitize an MCP input_schema for use as a function-calling parameters schema.
///
/// Some MCP servers return schemas with constructs that certain LLM providers
/// reject (e.g. `type: ["string", "null"]` as an array). This function ensures
/// the schema is compatible by:
/// - Flattening `type` arrays to the first type
/// - Recursively cleaning nested property schemas
/// - Ensuring top-level has `type: "object"` and `additionalProperties: false`
fn sanitize_schema(mut schema: serde_json::Value) -> serde_json::Value {
    // Ensure top-level is an object
    if !schema.is_object() {
        return serde_json::json!({"type": "object", "properties": {}, "additionalProperties": false});
    }

    // Ensure type is "object" at top level
    schema["type"] = serde_json::Value::String("object".to_string());

    // Ensure additionalProperties is set
    if schema.get("additionalProperties").is_none() {
        schema["additionalProperties"] = serde_json::json!(false);
    }

    // Sanitize nested property schemas
    // flatten_type 递归覆盖 properties/items
    // 全深度（含数组元素）；收编复合关键字
    // （anyOf/oneOf/allOf、对象形态 additionalProperties、$defs/definitions、
    // patternProperties/prefixItems）。此处一遍调用即可，无需分层手抄。
    flatten_type(&mut schema);

    schema
}

/// Flatten `type` arrays to the first element (e.g. `["string", "null"]` → `"string"`),
/// recursing at full depth: `properties`/`patternProperties`/`$defs`/`definitions`
/// (map-of-schema), `items`/`prefixItems` (single schema, tuple array), and the
/// composition keywords `anyOf`/`oneOf`/`allOf` plus object-form
/// `additionalProperties`.
///
/// 背景：部分 LLM provider 拒绝数组形态的 `type`；旧实现
/// 只处理两层 properties 且完全不碰 `items`——深层嵌套或数组项带
/// `type: ["x","null"]` 时原样透传，provider 侧报 schema 非法。
///
/// 背景：BUG-47 的收编面仍漏复合关键字——`anyOf`/
/// `oneOf`/`allOf` 分支（可空联合的常见载体）、对象形态 `additionalProperties`
/// （map 值 schema）、`$defs`/`definitions`（随 `$ref` 一起整体上行给
/// provider）、`patternProperties`/`prefixItems`——这些位置里的数组形态
/// `type` 照样穿透。布尔形态 `additionalProperties`（true/false）不是
/// schema，跳过不碰。
fn flatten_type(schema: &mut serde_json::Value) {
    if let Some(types) = schema.get("type").and_then(|t| t.as_array())
        && let Some(first) = types.first()
    {
        schema["type"] = first.clone();
    }
    let Some(obj) = schema.as_object_mut() else {
        return;
    };
    if let Some(props) = obj.get_mut("properties").and_then(|p| p.as_object_mut()) {
        for prop in props.values_mut() {
            flatten_type(prop);
        }
    }
    if let Some(props) = obj
        .get_mut("patternProperties")
        .and_then(|p| p.as_object_mut())
    {
        for prop in props.values_mut() {
            flatten_type(prop);
        }
    }
    if let Some(defs) = obj.get_mut("$defs").and_then(|d| d.as_object_mut()) {
        for def in defs.values_mut() {
            flatten_type(def);
        }
    }
    if let Some(defs) = obj.get_mut("definitions").and_then(|d| d.as_object_mut()) {
        for def in defs.values_mut() {
            flatten_type(def);
        }
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(branches) = obj.get_mut(key).and_then(|b| b.as_array_mut()) {
            for branch in branches.iter_mut() {
                flatten_type(branch);
            }
        }
    }
    // 对象形态 additionalProperties = map 值的 schema；布尔形态（惯例的
    // 严/松开关）不是 schema，跳过。
    if let Some(ap) = obj.get_mut("additionalProperties")
        && ap.is_object()
    {
        flatten_type(ap);
    }
    // 数组项 schema：items/prefixItems 可能是单个 schema 或按位置排列的
    // schema 数组（tuple validation 形态）。
    for key in ["items", "prefixItems"] {
        match obj.get_mut(key) {
            Some(serde_json::Value::Array(items)) => {
                for item in items.iter_mut() {
                    flatten_type(item);
                }
            }
            Some(item @ serde_json::Value::Object(_)) => flatten_type(item),
            _ => {}
        }
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests;
