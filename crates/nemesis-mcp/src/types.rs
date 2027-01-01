//! MCP protocol types.
//!
//! Defines all types used in the Model Context Protocol (MCP),
//! including JSON-RPC message structures, tool/resource definitions,
//! and server capability advertisements.

use serde::{Deserialize, Serialize};
use std::fmt;

/// MCP protocol version string.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// JSON-RPC protocol version string.
pub const JSONRPC_VERSION: &str = "2.0";

// ---------------------------------------------------------------------------
// JSON-RPC message types
// ---------------------------------------------------------------------------

/// A JSON-RPC 2.0 request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JSONRPCRequest {
    /// JSON-RPC version — always "2.0".
    pub jsonrpc: String,
    /// Request identifier. May be a number or a string; `None` signals a
    /// notification (no response expected).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<serde_json::Value>,
    /// The method to invoke.
    pub method: String,
    /// Parameters for the method.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
}

impl JSONRPCRequest {
    /// Create a new request with an auto-generated string id.
    pub fn new(method: impl Into<String>, params: Option<serde_json::Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(serde_json::Value::String(uuid::Uuid::new_v4().to_string())),
            method: method.into(),
            params,
        }
    }

    /// Create a notification (no id, no response expected).
    pub fn notification(method: impl Into<String>, params: Option<serde_json::Value>) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: None,
            method: method.into(),
            params,
        }
    }
}

/// A JSON-RPC 2.0 response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JSONRPCResponse {
    /// JSON-RPC version — always "2.0".
    pub jsonrpc: String,
    /// Identifier matching the original request.
    pub id: serde_json::Value,
    /// The result payload (present on success).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    /// The error payload (present on failure).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JSONRPCError>,
}

impl JSONRPCResponse {
    /// Build a success response.
    pub fn success(id: serde_json::Value, result: serde_json::Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    /// Build an error response.
    pub fn error(id: serde_json::Value, error: JSONRPCError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id,
            result: None,
            error: Some(error),
        }
    }

    /// Returns `true` when the response carries an error.
    pub fn is_error(&self) -> bool {
        self.error.is_some()
    }
}

/// A JSON-RPC 2.0 error object.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JSONRPCError {
    /// Numeric error code.
    pub code: i32,
    /// Human-readable error message.
    pub message: String,
    /// Optional additional data.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

impl JSONRPCError {
    // Standard JSON-RPC error codes ----------------------------------------

    /// Invalid JSON was received.
    pub const PARSE_ERROR: i32 = -32700;
    /// The JSON sent is not a valid request object.
    pub const INVALID_REQUEST: i32 = -32600;
    /// The method does not exist / is not available.
    pub const METHOD_NOT_FOUND: i32 = -32601;
    /// Invalid method parameter(s).
    pub const INVALID_PARAMS: i32 = -32602;
    /// Internal JSON-RPC error.
    pub const INTERNAL_ERROR: i32 = -32603;

    // MCP protocol-reserved error codes --------------------------------------

    /// MCP spec 保留错误码：请求的资源不存在（resources/read 未知 URI
    /// 专用，server-defined；BUG-20261118-164 错误码规范化）。
    pub const RESOURCE_NOT_FOUND: i32 = -32002;

    /// Create a new error with the given code and message.
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Convenience: method-not-found error.
    pub fn method_not_found(method: &str) -> Self {
        Self::new(
            Self::METHOD_NOT_FOUND,
            format!("Method not found: {method}"),
        )
    }

    /// Convenience: invalid-params error.
    pub fn invalid_params(msg: impl Into<String>) -> Self {
        Self::new(Self::INVALID_PARAMS, msg)
    }

    /// Convenience: internal error.
    pub fn internal(msg: impl Into<String>) -> Self {
        Self::new(Self::INTERNAL_ERROR, msg)
    }
}

impl fmt::Display for JSONRPCError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "JSON-RPC error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for JSONRPCError {}

// ---------------------------------------------------------------------------
// MCP domain types
// ---------------------------------------------------------------------------

/// MCP protocol tool annotations（治理补全）：server 对工具
/// 行为的自述提示（hint——**不是承诺**，纯声明供宿主定基线）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct McpToolAnnotations {
    /// 只读提示：true = 不改环境（查询/列出类）。缺省 None = 未声明。
    #[serde(rename = "readOnlyHint", skip_serializing_if = "Option::is_none")]
    pub read_only_hint: Option<bool>,
    /// 破坏性提示：true = 可能破坏性/不可逆。缺省 None = 未声明。
    #[serde(rename = "destructiveHint", skip_serializing_if = "Option::is_none")]
    pub destructive_hint: Option<bool>,
}

/// Description of a tool exposed by an MCP server.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpTool {
    /// The tool name.
    pub name: String,
    /// Human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// JSON Schema describing the expected input.
    #[serde(rename = "inputSchema")]
    pub input_schema: serde_json::Value,
    /// Server 自述行为提示；老 server 不带 = None，反序列化零破坏。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<McpToolAnnotations>,
    /// 工具级 task 协商（规范 2025-11-25 Tasks：`execution.taskSupport`）；
    /// 老 server / 不支持 Tasks 的 server 不带 = None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution: Option<McpToolExecution>,
}

/// `tools/list` 工具的 `execution` 对象（规范 2025-11-25 Tasks 的工具级
/// 协商）。解析视图见 [`crate::tasks::TaskSupport::from_tool`]。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct McpToolExecution {
    /// `"required" | "optional" | "forbidden"`。保留原文不枚举化：未知值
    /// 按「不可走 task」处理（调用侧判定），不因 server 多带一个值把整张
    /// tools/list 打挂。
    #[serde(rename = "taskSupport", skip_serializing_if = "Option::is_none")]
    pub task_support: Option<String>,
}

/// MCP 规范 EmbeddedResource——tools/call 返回的 resource content 的嵌套对象
/// （此前 ToolContent 缺 resource 字段，真实 server 的资源
/// content 反序列化后被静默丢弃，adapter 恒产空占位）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddedResource {
    /// URI identifying the embedded resource.
    pub uri: String,
    /// Optional MIME type of the resource.
    #[serde(default, rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Text payload（文本资源内容——可透传 LLM 文本通道的真内容）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Base64 payload（二进制资源——不透传，只给元信息注记）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
}

/// A single content item returned from a tool call.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolContent {
    /// MIME type of the content (e.g. "text/plain").
    #[serde(rename = "type")]
    pub content_type: String,
    /// Text payload (used when `content_type` is text-based).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Image/audio content 的 base64 载荷（MCP 规范 `data` 字段；
    /// 此前缺字段，真实 server 的图像 content 数据被
    /// serde 静默丢弃）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// MIME type（MCP 规范 `mimeType` 字段，image/audio content 携带）。
    #[serde(default, rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// EmbeddedResource content（MCP 规范 `resource` 字段，见
    /// [`EmbeddedResource`]）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<EmbeddedResource>,
}

impl ToolContent {
    /// Convenience constructor for plain-text content.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content_type: "text".to_string(),
            text: Some(text.into()),
            ..Default::default()
        }
    }
}

/// The result of invoking a tool.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ToolCallResult {
    /// Content items returned by the tool.
    #[serde(default)]
    pub content: Vec<ToolContent>,
    /// Whether the tool execution resulted in an error.
    #[serde(default, rename = "isError")]
    pub is_error: bool,
}

impl ToolCallResult {
    /// Build a successful text-only result.
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::text(text)],
            is_error: false,
        }
    }

    /// Build an error result.
    pub fn err(text: impl Into<String>) -> Self {
        Self {
            content: vec![ToolContent::text(text)],
            is_error: true,
        }
    }
}

/// MRTR（Multi Round-Trip Requests，2026-07-28）`InputRequiredResult` 的
/// 客户端侧解析视图：server 处理 `tools/call` 等请求期间需要补充输入时，
/// 以 `resultType: "input_required"` 的正常 result（非 JSON-RPC error）回
/// 应，客户端收集应答后以**新 JSON-RPC id** 重试原请求。
#[derive(Debug, Clone)]
pub struct InputRequiredInfo {
    /// 服务器发起的请求映射（key = server 分配的标识，value = 请求对象，
    /// 规范允许 `elicitation/create` / `sampling/createMessage` /
    /// `roots/list`）。保留原始 Value：处理时才按 `method` 分派，
    /// 解析层不深挖。
    pub input_requests: Option<serde_json::Map<String, serde_json::Value>>,
    /// 不透明状态串，**只回显**：客户端 MUST NOT inspect/parse/modify
    /// （规范原文）；重试时原样带回，缺席时重试 MUST NOT 携带。
    pub request_state: Option<String>,
}

/// `tools/call` 响应 result 的三态解析结果（B68 另半件 / MRTR / Tasks）。
#[derive(Debug, Clone)]
pub enum ToolCallOutcome {
    /// 常规终态：工具执行完成（既有 [`ToolCallResult`] 路径，字节不变）。
    Completed(ToolCallResult),
    /// MRTR 中间态：需要客户端补输入后重试。
    InputRequired(InputRequiredInfo),
    /// Tasks（规范 2025-11-25）中间态：请求以 task 形态受理，返回任务
    /// 句柄——后续轮询 `tasks/get` / 取数 `tasks/result`（`client.rs`）。
    /// result 形态 = `CreateTaskResult = { task: Task }`（无 `content`）。
    TaskCreated(crate::tasks::TaskView),
}

/// 解析 `tools/call`（等）响应 result → 三态。
///
/// - `resultType == "input_required"` → [`ToolCallOutcome::InputRequired`]
///   （MRTR；提取 `inputRequests` / `requestState`，规范：server 至少携带
///   其一，双缺 = 形状非法响亮报错）。
/// - result 的 `task` 键下有字符串 `taskId` 且没有 `content` →
///   [`ToolCallOutcome::TaskCreated`]（规范 2025-11-25 Tasks；任务字段
///   缺失 / 状态越界响亮报错）。
/// - 其余 → 常规 [`ToolCallResult`] 反序列化（解析失败响亮，沿缺陷 19
///   纪律）。
///
/// 分派与「客户端是否请求过 task」无关：未请求却收到任务形态也要能识别
/// 出来（调用侧据此响亮报错，而不是当空结果吞掉）。
pub fn parse_tool_call_outcome(
    raw: serde_json::Value,
) -> std::result::Result<ToolCallOutcome, String> {
    let is_input_required =
        raw.get("resultType").and_then(|v| v.as_str()) == Some("input_required");
    if !is_input_required {
        // `is_create_task_result` 吃整个 result 信封（内部自己 `.get("task")`
        // 探测）——传 task 字段本身恒 false，任务形态会静默落 Completed(空)。
        if let Some(task) = raw
            .get("task")
            .filter(|_| raw.get("content").is_none() && crate::tasks::is_create_task_result(&raw))
        {
            return crate::tasks::parse_task(task).map(ToolCallOutcome::TaskCreated);
        }
        let result: ToolCallResult = serde_json::from_value(raw)
            .map_err(|e| format!("tools/call result parse failed: {e}"))?;
        return Ok(ToolCallOutcome::Completed(result));
    }
    let input_requests = match raw.get("inputRequests") {
        None | Some(serde_json::Value::Null) => None,
        Some(v) => match v.as_object() {
            Some(m) => Some(m.clone()),
            None => return Err("input_required result: inputRequests is not an object".into()),
        },
    };
    let request_state = match raw.get("requestState") {
        None | Some(serde_json::Value::Null) => None,
        Some(v) => match v.as_str() {
            Some(s) => Some(s.to_string()),
            None => return Err("input_required result: requestState is not a string".into()),
        },
    };
    if input_requests.is_none() && request_state.is_none() {
        return Err(
            "input_required result carries neither inputRequests nor requestState \
             (spec requires at least one)"
                .into(),
        );
    }
    Ok(ToolCallOutcome::InputRequired(InputRequiredInfo {
        input_requests,
        request_state,
    }))
}

/// Description of a resource exposed by an MCP server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Resource {
    /// URI identifying the resource.
    pub uri: String,
    /// Human-readable name.
    pub name: String,
    /// Optional description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// MIME type (e.g. "text/plain").
    #[serde(skip_serializing_if = "Option::is_none", rename = "mimeType")]
    pub mime_type: Option<String>,
}

/// Contents of a resource returned by the server.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResourceContent {
    /// URI of the resource.
    #[serde(default)]
    pub uri: String,
    /// MIME type.
    #[serde(skip_serializing_if = "Option::is_none", rename = "mimeType")]
    pub mime_type: Option<String>,
    /// Text content (for text-based resources).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

// ---------------------------------------------------------------------------
// Capability types
// ---------------------------------------------------------------------------

/// Capabilities advertised by an MCP server during initialization.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServerCapabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolCapabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resources: Option<ResourceCapabilities>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts: Option<PromptCapabilities>,
    /// Tasks 能力（规范 2025-11-25 实验性扩展）：保留原始 JSON——解析入口
    /// [`crate::tasks::server_tasks_capability`]（不在 = server 无 Tasks）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tasks: Option<serde_json::Value>,
}

/// Tool-related capabilities.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCapabilities {
    #[serde(skip_serializing_if = "Option::is_none", rename = "listChanged")]
    pub list_changed: Option<bool>,
}

/// Resource-related capabilities.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceCapabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscribe: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "listChanged")]
    pub list_changed: Option<bool>,
}

/// Prompt-related capabilities.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptCapabilities {
    #[serde(skip_serializing_if = "Option::is_none", rename = "listChanged")]
    pub list_changed: Option<bool>,
}

/// Server identity sent during the initialize handshake.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    pub version: String,
}

/// Client identity sent during the initialize handshake.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientInfo {
    pub name: String,
    pub version: String,
}

/// Client capabilities sent during the initialize handshake.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClientCapabilities {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resources: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompts: Option<serde_json::Value>,
}

/// Parameters for the initialize request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitializeParams {
    #[serde(rename = "protocolVersion")]
    pub protocol_version: String,
    pub capabilities: ClientCapabilities,
    #[serde(rename = "clientInfo")]
    pub client_info: ClientInfo,
}

/// Result of the initialize request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitializeResult {
    #[serde(rename = "protocolVersion")]
    pub protocol_version: String,
    pub capabilities: ServerCapabilities,
    #[serde(rename = "serverInfo")]
    pub server_info: ServerInfo,
}

// ---------------------------------------------------------------------------
// Prompt API types
// ---------------------------------------------------------------------------

/// A prompt template available on the MCP server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Prompt {
    /// Name of the prompt.
    pub name: String,
    /// Human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Arguments that the prompt accepts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<PromptArgument>,
}

/// An argument for a prompt template.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptArgument {
    /// Name of the argument.
    pub name: String,
    /// Human-readable description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Whether this argument is required.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
}

/// A message in a prompt result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptMessage {
    /// Role of the message sender: "user", "assistant", or "system".
    pub role: String,
    /// Content of the message.
    pub content: PromptMessageContent,
}

/// Content within a prompt message.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptMessageContent {
    /// Content type: "text", "image", or "resource".
    #[serde(rename = "type")]
    pub content_type: String,
    /// Text payload (for text content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Base64-encoded data (for image/resource content).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// Embedded resource (for resource content, MCP spec 形态；
    /// BUG-20261128-029：此前缺此字段——resource 形态的 prompt 消息
    /// serde 静默丢键，text/data 双 None 空载。对齐
    /// [`ToolContent::resource`] / [`EmbeddedResource`] 同族已修先例）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<EmbeddedResource>,
}

impl PromptMessageContent {
    /// Convenience constructor for text content.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            content_type: "text".to_string(),
            text: Some(text.into()),
            data: None,
            resource: None,
        }
    }
}

/// Result of getting a prompt from the server.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PromptResult {
    /// Messages that make up the prompt.
    #[serde(default)]
    pub messages: Vec<PromptMessage>,
    /// Optional description of the prompt result.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Configuration for spawning an external MCP server process (or connecting
/// to an HTTP one).
///
/// ** 单一真相源收敛**：本 crate 与 nemesis-config 曾各自定义一份
/// MCP 服务器配置结构（`env: Option<Vec<_>>` vs `Vec<_>`、`timeout_secs` vs
/// `timeout`）——同一份 config.mcp.json 出现两种解析结果，Dashboard 侧的
/// `"env": null` 直接解析崩溃而 runtime 一切正常。现在唯一定义在
/// [`nemesis_config::McpServerConfig`]（宽容反序列化 + builder 全套），本
/// 模块仅保留类型别名，存量 API（`ServerConfig::new/arg/env/timeout`）经
/// canonical 类型原样可用。Merge 方向说明：nemesis-mcp → nemesis-config
/// 单向依赖（反向会把 MCP 协议拖进所有 config 消费方）。
pub type ServerConfig = nemesis_config::McpServerConfig;

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests;
