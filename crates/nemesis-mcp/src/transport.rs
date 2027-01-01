//! MCP transport abstraction.
//!
//! Defines the `Transport` trait that all MCP communication mechanisms must
//! implement, along with a mock transport suitable for testing.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

use crate::types::*;

// ---------------------------------------------------------------------------
// Transport-level JSON-RPC types
// ---------------------------------------------------------------------------
// These mirror the MCP-level types but are kept separate so the transport
// layer does not depend on higher-level domain types. The conversion between
// the two is handled by the client.

/// Transport-level JSON-RPC request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransportRequest {
    pub jsonrpc: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<serde_json::Value>,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<serde_json::Value>,
}

/// Transport-level JSON-RPC response.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransportResponse {
    pub jsonrpc: String,
    pub id: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<TransportError>,
}

/// Transport-level JSON-RPC error.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransportError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<serde_json::Value>,
}

// ---------------------------------------------------------------------------
// Conversion helpers
// ---------------------------------------------------------------------------

/// Convert an MCP-level `JSONRPCRequest` into a transport-level request.
pub fn to_transport_request(req: &JSONRPCRequest) -> TransportRequest {
    TransportRequest {
        jsonrpc: req.jsonrpc.clone(),
        id: req.id.clone(),
        method: req.method.clone(),
        params: req.params.clone(),
    }
}

/// Convert a transport-level response into an MCP-level `JSONRPCResponse`.
pub fn from_transport_response(resp: &TransportResponse) -> JSONRPCResponse {
    let error = resp.error.as_ref().map(|e| JSONRPCError {
        code: e.code,
        message: e.message.clone(),
        data: e.data.clone(),
    });
    JSONRPCResponse {
        jsonrpc: resp.jsonrpc.clone(),
        id: resp.id.clone(),
        result: resp.result.clone(),
        error,
    }
}

/// server→client 请求的回执（stdio / HTTP 两传输单一真相源，B68）。
///
/// - `ping`：MCP 规范要求接收方「MUST respond promptly with an empty
///   response」——回 `result: {}`（心跳保活型 server 周期发 ping，回错误
///   = 判保活失败，与不回只差快慢；复查修复：此前对一切 server 请求
///   一律 -32601）。
/// - 其余（sampling/roots/elicitation 等能力类请求）：客户端未宣告对应
///   能力，回 JSON-RPC `-32601 Method not found` + 带方法名的 data——让
///   server 立即降级，不干等到自己超时。
///
/// `id` 原样回填（数字 / 字符串两态）。
pub(crate) fn server_request_reply(id: &serde_json::Value, method: &str) -> serde_json::Value {
    if method == "ping" {
        return serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": {} });
    }
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": -32601,
            "message": "Method not found",
            "data": format!("client does not support '{method}' (capability not declared)"),
        }
    })
}

/// server→client 请求的处理结局（[`InboundRequestHandler::handle_inbound`]
/// 的返回值）。
#[derive(Debug, Clone)]
pub enum InboundReply {
    /// 以该 result 应答。
    Result(serde_json::Value),
    /// 以该 JSON-RPC 错误应答（客户端明确拒绝——规范要求回 -32602 的
    /// 场景等）。
    Error(TransportError),
    /// 交传输层默认处置（[`server_request_reply`]：ping 回空结果，其余
    /// -32601 能力未声明）。
    Default,
}

/// server→client 请求（`elicitation/create` 等）的入站处理器。
///
/// client 层实现并经 [`Transport::set_inbound_handler`] 装进传输：传输在
/// 读循环里扫到带 id 的 server 请求时**同步 await** 本处理器，用其结局
/// 回执。处理器内部可以等很久（如等用户在 Dashboard 问题卡上作答）——
/// 传输等待它的这段时间不计入本次请求的超时预算（读循环 deadline 回补；
/// 上限见各传输的等待回补封顶）。
///
/// 未装处理器 = 既有行为零变化：一律 [`server_request_reply`]。
#[async_trait]
pub trait InboundRequestHandler: Send + Sync {
    /// `params` 为 server 请求的 params（缺失 = None）。
    async fn handle_inbound(&self, method: &str, params: Option<serde_json::Value>)
    -> InboundReply;
}

/// 单次 send 里等待入站处理器的 deadline 回补上限（stdio / HTTP 两传输
/// 单一真相源）。处理器等了多久就把本次请求的读循环 deadline 外推多久
/// ——用户没答完不能先超时；但额度有界，循环发请求的 server 不能把一次
/// 调用拖成永挂。
///
/// 与 [`crate::wait_clock::MAX_PAUSE_PER_CALL`]（调用级累计暂停上限）
/// **同值**：一次工具调用通常只有一次 send 在等用户，两处上限对齐才不会
/// 出现「传输层允许等 10 分钟、调用级只算 5 分钟」的错位。
pub(crate) const MAX_INBOUND_WAIT_EXTENSION: Duration = crate::wait_clock::MAX_PAUSE_PER_CALL;

/// 入站处理器等待时长的回补算法（stdio / HTTP 两传输单一真相源）：本次
/// 回补量 = `min(等待时长, 剩余额度)`，并从 `wait_budget` 里扣掉——同一次
/// send 里 server 连发多条请求时累计回补不越过封顶。
pub(crate) fn rebate_wait(waited: Duration, wait_budget: &mut Duration) -> Duration {
    let extension = waited.min(*wait_budget);
    *wait_budget -= extension;
    extension
}

/// 按 id + method + 处置结局构造回执信封（stdio / HTTP / mock 三传输
/// 单一真相源）。`id` 原样回填（数字 / 字符串两态）。
pub(crate) fn inbound_reply_envelope(
    id: &serde_json::Value,
    method: &str,
    reply: InboundReply,
) -> serde_json::Value {
    match reply {
        InboundReply::Result(result) => serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": result,
        }),
        InboundReply::Error(err) => serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": err,
        }),
        InboundReply::Default => server_request_reply(id, method),
    }
}

// ---------------------------------------------------------------------------
// Transport trait
// ---------------------------------------------------------------------------

/// Transport trait for MCP communication.
///
/// Implementations handle the low-level details of communicating with an MCP
/// server (e.g., via subprocess stdin/stdout, HTTP, etc.).
#[async_trait]
pub trait Transport: Send + Sync {
    /// Connect to the MCP server.
    ///
    /// For stdio transports, this starts the subprocess.
    /// For HTTP transports, this establishes the connection.
    async fn connect(&mut self) -> Result<(), TransportError>;

    /// Close the connection to the MCP server.
    ///
    /// For stdio transports, this terminates the subprocess.
    async fn close(&mut self) -> Result<(), TransportError>;

    /// Send a JSON-RPC request and wait for the response.
    ///
    /// Blocks until a response matching the request id is received or the
    /// timeout elapses. The `timeout` parameter is in milliseconds; 0 means
    /// use an implementation-defined default.
    async fn send(
        &mut self,
        request: &TransportRequest,
        timeout_ms: u64,
    ) -> Result<TransportResponse, TransportError>;

    /// Returns `true` if the transport is currently connected.
    fn is_connected(&self) -> bool;

    /// 取走「服务器工具目录已变更」旗标（B70，惰性消费——不建泵任务）。
    ///
    /// 服务器在两次请求之间发的 `notifications/tools/list_changed` 通知行
    /// 会在**下一次请求的读循环**里被扫到（stdio 行在管道里等读；HTTP 通知
    /// 事件混在响应 SSE 流里）。实现侧把通知行记成旗标，本方法取出并清零
    /// （swap false）；client 在每次请求往返后轮询一次，置位即向
    /// manager 共享的目录陈旧旗标传播。
    /// 默认 false：测试替身 / 不支持服务器主动通知的传输实现零改动。
    fn take_tools_changed(&self) -> bool {
        false
    }

    /// 装入 server→client 请求的入站处理器（`None` = 卸下，回落默认处置）。
    ///
    /// 返回 `false` = 该传输实现不支持入站钩子（处理器不会被调用）——
    /// client 据此**不声明**依赖它的能力（不谎报支持）。默认 false：
    /// 测试替身等既有实现零改动。
    fn set_inbound_handler(&mut self, handler: Option<Arc<dyn InboundRequestHandler>>) -> bool {
        let _ = handler;
        false
    }

    /// 记录握手协商出的协议版本。Streamable HTTP 消费（MCP 规范：后续
    /// 请求须带 `MCP-Protocol-Version` 头）；其余传输无语义，默认 no-op。
    fn set_protocol_version(&mut self, version: Option<String>) {
        let _ = version;
    }

    /// Returns the transport type name (e.g., "stdio", "mock").
    fn name(&self) -> &str;
}

// ---------------------------------------------------------------------------
// Error helpers
// ---------------------------------------------------------------------------

impl TransportError {
    /// Create a new transport error.
    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Not-connected error.
    pub fn not_connected() -> Self {
        Self::new(-1, "transport is not connected")
    }

    /// Send-failed error.
    pub fn send_failed(msg: impl Into<String>) -> Self {
        Self::new(-2, msg)
    }

    /// Timeout error.
    pub fn timeout() -> Self {
        Self::new(-3, "request timed out")
    }

    /// 会话过期（Streamable HTTP 专用）：server 侧会话已终止（重启/过期），
    /// 对携带 Mcp-Session-Id 的请求按 MCP 规范回 404。transport 层只负责
    /// 清掉本地残留会话 id 并诚实报「会话身份已失效」；重建会话（重新
    /// initialize 握手）由 client 层据此错误码触发。
    pub fn session_expired() -> Self {
        Self::new(
            -4,
            "MCP session expired or invalid (server returned 404 for a session-carrying request)",
        )
    }

    /// Whether this error signals an expired/invalid server-side session
    /// （client 层据此触发重握手恢复；其他 transport 错误不触发）。
    pub fn is_session_expired(&self) -> bool {
        self.code == -4
    }
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "transport error {}: {}", self.code, self.message)
    }
}

impl std::error::Error for TransportError {}

// ---------------------------------------------------------------------------
// Mock transport (for testing)
// ---------------------------------------------------------------------------

/// A pre-scripted response entry for the mock transport.
#[derive(Debug, Clone)]
pub struct MockResponse {
    /// The method this response is associated with.
    pub method: String,
    /// The response to return.
    pub response: TransportResponse,
}

/// A recorded request captured by the mock transport.
#[derive(Debug, Clone)]
pub struct RecordedRequest {
    pub method: String,
    pub params: Option<serde_json::Value>,
    /// 请求 id（notification = None）。MRTR（B68 另半件）验收面：重试必须
    /// 携带**新** JSON-RPC id——不记录 id 该验收点不可断言。
    pub id: Option<serde_json::Value>,
}

/// Mock transport for unit testing.
///
/// Pre-load responses via `add_response()`. Each call to `send()` pops the
/// next matching response. All sent requests are recorded and can be
/// inspected via `requests()`.
pub struct MockTransport {
    connected: bool,
    was_connected: bool,
    closed: bool,
    responses: Vec<MockResponse>,
    requests: Vec<RecordedRequest>,
    /// 每次 send() 收到的 timeout_ms（config `timeout`
    /// 内层接线咬合断言面，与 requests 同序）。
    timeouts_ms: Vec<u64>,
    /// 排队的 send 级失败（method 匹配即让 send 返回该 Err，优先于
    /// responses 查找——session 恢复回归测试支撑；response 级 JSON-RPC
    /// 错误走 add_error，两者语义分层：传输层 Err 才触发 client 恢复臂，
    /// 响应内 error 只是协议级错误）。
    send_failures: Vec<(String, TransportError)>,
    /// B70 测试面：模拟「服务器目录变更通知已被读循环扫到」——置位后
    /// client 下一次请求往返的 take_tools_changed 轮询即取走（真 stdio/
    /// http 传输由通知行驱动，mock 由测试显式置位）。
    tools_changed: std::sync::atomic::AtomicBool,
    /// 入站处理器（[`Transport::set_inbound_handler`] 装入）。
    inbound: Option<Arc<dyn InboundRequestHandler>>,
    /// 入站脚本：`(触发方法, server→client 请求 JSON)`——下一次 method 等于
    /// 触发方法的 `send` 在返回响应**之前**「送达」该请求（模拟 server 在
    /// 处理本次请求期间发起 `elicitation/create` 等）。
    inbound_script: Vec<(String, serde_json::Value)>,
    /// 实际写回的入站回执信封（按时间序；断言面）。
    inbound_replies: Vec<serde_json::Value>,
}

impl MockTransport {
    /// Create a new mock transport (disconnected by default).
    pub fn new() -> Self {
        Self {
            connected: false,
            was_connected: false,
            closed: false,
            responses: Vec::new(),
            requests: Vec::new(),
            timeouts_ms: Vec::new(),
            send_failures: Vec::new(),
            tools_changed: std::sync::atomic::AtomicBool::new(false),
            inbound: None,
            inbound_script: Vec::new(),
            inbound_replies: Vec::new(),
        }
    }

    /// Create a mock transport that is already connected.
    pub fn new_connected() -> Self {
        Self {
            connected: true,
            was_connected: true,
            closed: false,
            responses: Vec::new(),
            requests: Vec::new(),
            timeouts_ms: Vec::new(),
            send_failures: Vec::new(),
            tools_changed: std::sync::atomic::AtomicBool::new(false),
            inbound: None,
            inbound_script: Vec::new(),
            inbound_replies: Vec::new(),
        }
    }

    /// 入站脚本：`trigger` = 下一次 method 等于它的 `send` 触发；
    /// `request` = server→client 请求的完整 JSON（须带 `method` 与 `id`）。
    pub fn queue_inbound(&mut self, trigger: impl Into<String>, request: serde_json::Value) {
        self.inbound_script.push((trigger.into(), request));
    }

    /// 取走已写回的入站回执信封（按时间序）。
    pub fn take_inbound_replies(&mut self) -> Vec<serde_json::Value> {
        std::mem::take(&mut self.inbound_replies)
    }

    /// [`Transport::send`] 的本体；`inbound` = 入站处理器（由调用方按自身
    /// 存放位置传入——`MockTransport` 存在本体字段，[`SharedMockTransport`]
    /// 存在跨克隆共享的槽）。
    async fn send_with_inbound(
        &mut self,
        request: &TransportRequest,
        timeout_ms: u64,
        inbound: Option<&Arc<dyn InboundRequestHandler>>,
    ) -> Result<TransportResponse, TransportError> {
        if !self.connected {
            return Err(TransportError::not_connected());
        }

        // Record the request.
        self.requests.push(RecordedRequest {
            method: request.method.clone(),
            params: request.params.clone(),
            id: request.id.clone(),
        });
        self.timeouts_ms.push(timeout_ms);

        // Send-level failures first（一次消耗，优先于 responses）。
        if let Some(pos) = self
            .send_failures
            .iter()
            .position(|(m, _)| *m == request.method)
        {
            let (_, err) = self.send_failures.remove(pos);
            return Err(err);
        }

        // 入站脚本：本次请求「处理期间」送达一条 server→client 请求，按
        // 处理器结局回执（未装处理器 = 默认处置，与真传输缺席行为同源）。
        if let Some(pos) = self
            .inbound_script
            .iter()
            .position(|(m, _)| *m == request.method)
        {
            let (_, inbound_req) = self.inbound_script.remove(pos);
            let method = inbound_req
                .get("method")
                .and_then(|m| m.as_str())
                .unwrap_or_default()
                .to_string();
            let params = inbound_req.get("params").cloned().filter(|p| !p.is_null());
            let id = inbound_req
                .get("id")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            let reply = match inbound {
                Some(h) => h.handle_inbound(&method, params).await,
                None => InboundReply::Default,
            };
            self.inbound_replies
                .push(inbound_reply_envelope(&id, &method, reply));
        }

        // Find the next matching response.
        let idx = self
            .responses
            .iter()
            .position(|r| r.method == request.method);

        match idx {
            Some(i) => {
                let mock = self.responses.remove(i);
                // Patch the response id to match the request id.
                let mut resp = mock.response;
                resp.id = request.id.clone().unwrap_or(serde_json::Value::Null);
                Ok(resp)
            }
            None => Err(TransportError::send_failed(format!(
                "no mock response for method: {}",
                request.method
            ))),
        }
    }

    /// B70 测试面：置「服务器目录变更通知已被扫到」旗标（模拟读循环行为）。
    pub fn set_tools_changed(&mut self) {
        self.tools_changed
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Queue a response for the given method.
    pub fn add_response(&mut self, method: impl Into<String>, response: TransportResponse) {
        self.responses.push(MockResponse {
            method: method.into(),
            response,
        });
    }

    /// Queue a success response for the given method with arbitrary result JSON.
    pub fn add_success(&mut self, method: impl Into<String>, result: serde_json::Value) {
        let id = serde_json::Value::Number(1.into());
        self.add_response(
            method,
            TransportResponse {
                jsonrpc: JSONRPC_VERSION.to_string(),
                id,
                result: Some(result),
                error: None,
            },
        );
    }

    /// Queue an error response for the given method.
    pub fn add_error(&mut self, method: impl Into<String>, code: i32, message: impl Into<String>) {
        let id = serde_json::Value::Number(1.into());
        self.add_response(
            method,
            TransportResponse {
                jsonrpc: JSONRPC_VERSION.to_string(),
                id,
                result: None,
                error: Some(TransportError::new(code, message)),
            },
        );
    }

    /// Queue a transport-level send failure for the given method（send 直接
    /// 返回该 Err，优先于 responses 查找；一次消耗）。与 add_error 的分层：
    /// 传输层 Err 才触发 client 的 session 恢复臂，响应内 error 是协议级
    /// 错误。
    pub fn add_send_failure(&mut self, method: impl Into<String>, error: TransportError) {
        self.send_failures.push((method.into(), error));
    }

    /// Return all recorded requests and clear the log.
    pub fn take_requests(&mut self) -> Vec<RecordedRequest> {
        std::mem::take(&mut self.requests)
    }

    /// Return the number of recorded requests.
    pub fn request_count(&self) -> usize {
        self.requests.len()
    }

    /// Return whether `connect()` was ever called (even if later closed).
    /// Mirrors Go's `WasConnected()`.
    pub fn was_connected(&self) -> bool {
        self.was_connected
    }

    /// Return whether `close()` was called.
    /// Mirrors Go's `IsClosed()`.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Clear all recorded requests without consuming them.
    /// Mirrors Go's `ClearRequests()`.
    pub fn clear_requests(&mut self) {
        self.requests.clear();
    }

    /// Return the recorded per-send timeout_ms values（与 take_requests 同序；
    /// config `timeout` 内层接线咬合断言面）。
    pub fn take_timeouts_ms(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.timeouts_ms)
    }
}

impl Default for MockTransport {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Transport for MockTransport {
    async fn connect(&mut self) -> Result<(), TransportError> {
        self.connected = true;
        self.was_connected = true;
        self.closed = false;
        Ok(())
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        self.connected = false;
        self.closed = true;
        Ok(())
    }

    async fn send(
        &mut self,
        request: &TransportRequest,
        timeout_ms: u64,
    ) -> Result<TransportResponse, TransportError> {
        let inbound = self.inbound.clone();
        self.send_with_inbound(request, timeout_ms, inbound.as_ref())
            .await
    }

    fn is_connected(&self) -> bool {
        self.connected
    }

    fn take_tools_changed(&self) -> bool {
        self.tools_changed
            .swap(false, std::sync::atomic::Ordering::Relaxed)
    }

    fn set_inbound_handler(&mut self, handler: Option<Arc<dyn InboundRequestHandler>>) -> bool {
        self.inbound = handler;
        true
    }

    fn name(&self) -> &str {
        "mock"
    }
}

/// Thread-safe wrapper around a mock transport for use in async tests.
#[derive(Clone)]
pub struct SharedMockTransport {
    inner: Arc<Mutex<MockTransport>>,
    /// 入站处理器槽：跨克隆共享、**独立于** `inner` 锁——
    /// [`Transport::set_inbound_handler`] 是同步方法（不能等 async 锁），
    /// 装处理器时别的克隆可能正持锁跑 `send`；`send` 持锁期间要调处理器，
    /// 处理器也就不能反向拿 `inner` 锁（测试里的处理器闭包别碰同一个
    /// mock 的把手，否则自锁）。
    inbound: Arc<std::sync::RwLock<Option<Arc<dyn InboundRequestHandler>>>>,
}

impl SharedMockTransport {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(MockTransport::new_connected())),
            inbound: Arc::new(std::sync::RwLock::new(None)),
        }
    }

    fn shared_inbound(&self) -> Option<Arc<dyn InboundRequestHandler>> {
        self.inbound
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub async fn add_success(&self, method: impl Into<String>, result: serde_json::Value) {
        self.inner.lock().await.add_success(method, result);
    }

    pub async fn add_error(
        &self,
        method: impl Into<String>,
        code: i32,
        message: impl Into<String>,
    ) {
        self.inner.lock().await.add_error(method, code, message);
    }

    /// 一次消耗的发送失败脚本（委托内层 [`MockTransport::add_send_failure`]）。
    pub async fn add_send_failure(&self, method: impl Into<String>, error: TransportError) {
        self.inner.lock().await.add_send_failure(method, error);
    }

    pub async fn take_requests(&self) -> Vec<RecordedRequest> {
        self.inner.lock().await.take_requests()
    }

    pub async fn request_count(&self) -> usize {
        self.inner.lock().await.request_count()
    }

    /// Return the recorded per-send timeout_ms values（与 take_requests 同序）。
    pub async fn take_timeouts_ms(&self) -> Vec<u64> {
        self.inner.lock().await.take_timeouts_ms()
    }

    /// B70 测试面：置内层「目录变更」旗标（异步把手段，委托
    /// [`MockTransport::set_tools_changed`]）。
    pub async fn set_tools_changed(&self) {
        self.inner.lock().await.set_tools_changed();
    }

    /// 入站脚本（委托 [`MockTransport::queue_inbound`]）：`trigger` = 下一次
    /// method 等于它的 `send` 触发；`request` = server→client 请求 JSON。
    pub async fn queue_inbound(&self, trigger: impl Into<String>, request: serde_json::Value) {
        self.inner.lock().await.queue_inbound(trigger, request);
    }

    /// 取走已写回的入站回执信封（委托
    /// [`MockTransport::take_inbound_replies`]）。
    pub async fn take_inbound_replies(&self) -> Vec<serde_json::Value> {
        self.inner.lock().await.take_inbound_replies()
    }
}

impl Default for SharedMockTransport {
    fn default() -> Self {
        Self::new()
    }
}

/// `Transport` 实现（补装）：让共享 mock 能直接作为
/// `Box<dyn Transport>` 塞进 [`crate::client::McpClient`]，同时保留 Clone
/// 侧把手在客户端外断言 recorded 状态（connect/close/send 委托内层锁）。
#[async_trait]
impl Transport for SharedMockTransport {
    async fn connect(&mut self) -> Result<(), TransportError> {
        self.inner.lock().await.connect().await
    }

    async fn close(&mut self) -> Result<(), TransportError> {
        self.inner.lock().await.close().await
    }

    async fn send(
        &mut self,
        request: &TransportRequest,
        timeout_ms: u64,
    ) -> Result<TransportResponse, TransportError> {
        let inbound = self.shared_inbound();
        self.inner
            .lock()
            .await
            .send_with_inbound(request, timeout_ms, inbound.as_ref())
            .await
    }

    fn is_connected(&self) -> bool {
        // 同步 trait 方法 + 异步锁：try_lock 失败（正被某次 send 持锁）视为
        // 已连接——测试支撑语义，不阻塞调用线程。
        match self.inner.try_lock() {
            Ok(inner) => inner.is_connected(),
            Err(_) => true,
        }
    }

    fn take_tools_changed(&self) -> bool {
        // 委托内层旗标（B70 测试面与 MockTransport 同源；try_lock 失败 =
        // send 进行中，测试时序下视为无旗标）。
        match self.inner.try_lock() {
            Ok(inner) => inner.take_tools_changed(),
            Err(_) => false,
        }
    }

    fn set_inbound_handler(&mut self, handler: Option<Arc<dyn InboundRequestHandler>>) -> bool {
        *self.inbound.write().unwrap_or_else(|e| e.into_inner()) = handler;
        true
    }

    fn name(&self) -> &str {
        "mock"
    }
}

// ---------------------------------------------------------------------------
// Mock response factory helpers (matching Go's CreateMock*Response functions)
// ---------------------------------------------------------------------------

/// Create a mock initialize response.
pub fn create_mock_initialize_response(
    server_name: &str,
    server_version: &str,
) -> TransportResponse {
    TransportResponse {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: serde_json::Value::Number(1.into()),
        result: Some(serde_json::json!({
            "protocolVersion": "2024-11-05",
            "serverInfo": {
                "name": server_name,
                "version": server_version,
            },
            "capabilities": {
                "tools": { "listChanged": true },
            },
        })),
        error: None,
    }
}

/// Create a mock tools/list response.
pub fn create_mock_tools_list_response(tools: Vec<(&str, &str)>) -> TransportResponse {
    let tool_list: Vec<serde_json::Value> = tools
        .into_iter()
        .map(|(name, desc)| {
            serde_json::json!({
                "name": name,
                "description": desc,
                "inputSchema": { "type": "object", "properties": {} },
            })
        })
        .collect();

    TransportResponse {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: serde_json::Value::Number(2.into()),
        result: Some(serde_json::json!({ "tools": tool_list })),
        error: None,
    }
}

/// Create a mock tool call response.
pub fn create_mock_tool_call_response(content: &str) -> TransportResponse {
    TransportResponse {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: serde_json::Value::Number(3.into()),
        result: Some(serde_json::json!({
            "content": [{ "type": "text", "text": content }],
            "isError": false,
        })),
        error: None,
    }
}

/// Create a mock resources/list response.
pub fn create_mock_resources_list_response(resources: Vec<(&str, &str)>) -> TransportResponse {
    let resource_list: Vec<serde_json::Value> = resources
        .into_iter()
        .map(|(uri, name)| {
            serde_json::json!({
                "uri": uri,
                "name": name,
            })
        })
        .collect();

    TransportResponse {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: serde_json::Value::Number(4.into()),
        result: Some(serde_json::json!({ "resources": resource_list })),
        error: None,
    }
}

/// Create a mock error response.
pub fn create_mock_error_response(id: i64, message: &str) -> TransportResponse {
    TransportResponse {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: serde_json::Value::Number(id.into()),
        result: None,
        error: Some(TransportError::new(-32603, message)),
    }
}

/// Create a mock prompts/list response.
/// Mirrors Go's `CreateMockPromptsListResponse(prompts)`.
pub fn create_mock_prompts_list_response(prompts: Vec<(&str, &str)>) -> TransportResponse {
    let prompt_list: Vec<serde_json::Value> = prompts
        .into_iter()
        .map(|(name, description)| {
            serde_json::json!({
                "name": name,
                "description": description,
            })
        })
        .collect();

    TransportResponse {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: serde_json::Value::Number(5.into()),
        result: Some(serde_json::json!({ "prompts": prompt_list })),
        error: None,
    }
}

/// Create a mock resources/read response.
/// Mirrors Go's `CreateMockReadResourceResponse(contents)`.
pub fn create_mock_read_resource_response(uri: &str, contents: &str) -> TransportResponse {
    TransportResponse {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: serde_json::Value::Number(6.into()),
        result: Some(serde_json::json!({
            "contents": [{
                "uri": uri,
                "mimeType": "text/plain",
                "text": contents,
            }],
        })),
        error: None,
    }
}

/// Create a mock prompts/get response.
/// Mirrors Go's `CreateMockGetPromptResponse(messages)`.
pub fn create_mock_get_prompt_response(messages: Vec<(&str, &str)>) -> TransportResponse {
    let msg_list: Vec<serde_json::Value> = messages
        .into_iter()
        .map(|(role, content)| {
            serde_json::json!({
                "role": role,
                "content": { "type": "text", "text": content },
            })
        })
        .collect();

    TransportResponse {
        jsonrpc: JSONRPC_VERSION.to_string(),
        id: serde_json::Value::Number(7.into()),
        result: Some(serde_json::json!({
            "description": "mock prompt",
            "messages": msg_list,
        })),
        error: None,
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests;
