//! MCP client.
//!
//! Connects to an external MCP server process via a transport layer, using
//! newline-delimited JSON-RPC framing as defined by the MCP specification.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;

use crate::tasks::{
    METHOD_TASKS_CANCEL, METHOD_TASKS_GET, METHOD_TASKS_RESULT, PENDING_MAX_AGE_MS,
    TASKS_PROTOCOL_VERSION, TaskJournal, TaskJournalEntry, TaskStatus, TaskSupport,
    TaskSupportConfig, TaskView, effective_poll_budget_ms, resolve_poll_interval,
    server_tasks_capability,
};
use crate::transport::{
    self, InboundReply, InboundRequestHandler, Transport, TransportError, TransportRequest,
};
use crate::types::*;
use crate::wait_clock::WaitClock;

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

/// Error type for MCP client operations.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Server returned error: {0}")]
    Server(#[from] JSONRPCError),

    #[error("Transport error: {0}")]
    Transport(#[from] TransportError),

    #[error("Client is not connected")]
    NotConnected,

    #[error("Client has been closed")]
    Closed,

    #[error("Client is not initialized")]
    NotInitialized,

    #[error("Invalid configuration: {0}")]
    InvalidConfig(String),

    #[error("MCP list pagination aborted: {0}")]
    PaginationAborted(String),

    /// 服务器响应形状非法（缺陷 19）：此前 list/call/get 的结果
    /// 反序列化失败一律 `unwrap_or_default()` 静默吞——空工具表/空输出
    /// 比失败更难排查（分页注释同款纪律），现响亮报错。
    #[error("MCP server response parse error: {0}")]
    ResponseParse(String),

    /// MRTR（2026-07-28）`inputRequests` 内嵌了客户端无法应答的服务器请求
    /// 类型（如 `sampling/createMessage` / `roots/list`——本仓客户端未
    /// 声明这两能力，规范上 server MUST NOT 发；违规到达时客户端无法
    /// 构造合法应答，响亮失败优于伪造应答或静默丢弃）。
    #[error("MCP server sent unsupported input request: {0}")]
    UnsupportedInputRequest(String),

    /// MCP Tasks（2025-11-25，B63）：任务在完成前被取消（server 侧转
    /// `cancelled`，或客户端预算触顶后的协作取消）——没有工具结果可回。
    #[error("MCP task '{0}' was cancelled before completing")]
    TaskCancelled(String),

    /// MCP Tasks（B63）：单任务轮询防失控保险丝触顶（墙钟预算 / 轮数上限
    /// 任一）；已尽力发协作取消并把任务记 `cancelled`。
    #[error("MCP task '{task_id}' polling gave up: {reason}")]
    TaskPollExhausted { task_id: String, reason: String },
}

/// Result alias for client operations.
pub type ClientResult<T> = Result<T, ClientError>;

/// (devtool-upgrade)：单次 list 允许的最大翻页数——防御失控
/// 服务器（cursor 永不终止）。正常分页远用不满 32 页。
const MAX_LIST_PAGES: usize = 32;

/// MRTR（2026-07-28）input_required 循环的最大轮数——每轮都向宿主
/// 问题卡要用户输入（真实交互成本），防恶意/失控 server 无限榨取。
/// 正常 elicitation 一至两轮收敛，5 轮裕量充足；超限响亮失败。
const MAX_INPUT_REQUIRED_ROUNDS: u32 = 5;

/// MCP Tasks：`tasks/result` 阻塞取数的最低等待窗（ms）——剩余轮询预算
/// 低于它时视为预算耗尽（不再发起注定立刻超时的取数请求）。
const MIN_RESULT_WAIT_MS: u64 = 1_000;

// ---------------------------------------------------------------------------
// Elicitation handler（MRTR inputRequests 的宿主回调面）
// ---------------------------------------------------------------------------

/// form mode elicitation 请求的客户端视图（从 `elicitation/create` params
/// 提取；url mode 本仓不支持，不进此视图）。两条到达路径共用：
/// MRTR `inputRequests` 内嵌形态与经典实时形态（server 处理期间在响应
/// 流上直接发请求）。
#[derive(Debug, Clone)]
pub struct ElicitRequestView {
    /// 服务器给的人类可读说明（为什么需要这次交互）。
    pub message: String,
    /// 期望应答结构的受限 JSON Schema（平面对象 + 原始类型/枚举）。
    pub requested_schema: serde_json::Value,
    /// 发问的 MCP server（config 条目名；问题卡 `[MCP:<server>]` 前缀）。
    pub server: String,
    /// 触发本次调用的会话键（task-local 调用上下文；CLI 直连/测试 = None，
    /// 卡不带会话路由）。
    pub session_key: Option<String>,
    /// 触发本次调用的对话 id（同上）。
    pub chat_id: Option<String>,
}

/// 用户对一次 elicitation 的应答（规范三动作模型）。
#[derive(Debug, Clone)]
pub enum ElicitOutcome {
    /// 用户显式提交（form mode 携带按 requestedSchema 组织的内容）。
    Accept(serde_json::Value),
    /// 用户显式拒绝。
    Decline,
    /// 用户关闭/超时等未做选择。
    Cancel,
}

impl ElicitOutcome {
    /// 序列化为规范 `ElicitResult` 形态。
    pub fn to_result_value(&self) -> serde_json::Value {
        match self {
            ElicitOutcome::Accept(content) => serde_json::json!({
                "action": "accept",
                "content": content,
            }),
            ElicitOutcome::Decline => serde_json::json!({ "action": "decline" }),
            ElicitOutcome::Cancel => serde_json::json!({ "action": "cancel" }),
        }
    }
}

/// elicitation 的宿主回调（两条到达路径共用）：把 `elicitation/create`
/// 请求桥到用户的问题卡 UI（bot 侧接 WebQuestionManager）。crate 层不依
/// 赖任何宿主，缺席（None）时收到 elicitation 一律回 `decline`（MRTR
/// 路径）/ 传输默认处置 `-32601`（经典实时路径）——诚实不卡，规范上
/// server 只该向声明了 elicitation 能力的客户端发问，本仓只在 handler
/// 在场时声明该能力。
#[async_trait]
pub trait ElicitationHandler: Send + Sync {
    /// 收集用户应答。实现方自行决定等待时长（建议对齐审批卡超时语义：
    /// 超时回 [`ElicitOutcome::Cancel`] 而非无限挂起）。
    async fn elicit(&self, request: ElicitRequestView) -> ElicitOutcome;
}

// ---------------------------------------------------------------------------
// 入站分发器（经典实时 elicitation 的传输钩子消费面）
// ---------------------------------------------------------------------------

/// MCP Tasks 的客户端状态（显式 opt-in 才存在）。
#[derive(Clone)]
struct TaskSupportState {
    /// 轮询行为参数（`TaskSupportConfig::DEFAULT`；测试可注小预算）。
    cfg: TaskSupportConfig,
    /// 持久任务日志（崩溃重启续轮询的句柄载体；None = 不持久化——CLI
    /// 直连/测试形态）。
    journal: Option<Arc<dyn TaskJournal>>,
    /// 握手协商结果（版本足够新 + server 握手宣告 tasks 才有值；默认
    /// 全关 = 任务面不可用）。
    negotiated: crate::tasks::ServerTaskSupport,
}

/// server→client 请求（经典实时 `elicitation/create`）的入站分发器：
/// 传输读循环扫到带 id 的请求时同步 await 本对象。elicitation 宿主回调、
/// server 标签、等待时钟都住在里面——`with_elicitation_handler` /
/// `with_server_label` 换的都是这个槽（传输侧持有同一 Arc，重装钩子
/// 不需要传输可变）。
struct InboundDispatcher {
    handler: std::sync::RwLock<Option<Arc<dyn ElicitationHandler>>>,
    server: std::sync::RwLock<String>,
    clock: Arc<WaitClock>,
}

impl InboundDispatcher {
    fn new(clock: Arc<WaitClock>) -> Self {
        Self {
            handler: std::sync::RwLock::new(None),
            server: std::sync::RwLock::new(String::new()),
            clock,
        }
    }

    fn elicitation_handler(&self) -> Option<Arc<dyn ElicitationHandler>> {
        self.handler
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn server_label(&self) -> String {
        self.server
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

/// 经典实时 elicitation 的 form mode 参数提取（message + requestedSchema）。
/// 注意：MRTR 路径的提取语义不同（mode != form → 逐条 decline 而非报错；
/// 缺字段按带 key 的 `ResponseParse` 响亮）——两路刻意不共用本函数。
fn elicitation_message_and_schema(
    params: &serde_json::Value,
) -> Result<(String, serde_json::Value), String> {
    let message = params
        .get("message")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "elicitation request missing message".to_string())?
        .to_string();
    let schema = params
        .get("requestedSchema")
        .ok_or_else(|| "elicitation request missing requestedSchema".to_string())?;
    Ok((message, schema.clone()))
}

#[async_trait]
impl InboundRequestHandler for InboundDispatcher {
    async fn handle_inbound(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> InboundReply {
        if method != "elicitation/create" {
            return InboundReply::Default;
        }
        let Some(handler) = self.elicitation_handler() else {
            // 回调缺席（未装配/已卸下）：交传输默认处置（-32601 能力未
            // 声明），server 立即降级，不干等到自己超时。
            tracing::debug!(
                server = %self.server_label(),
                "[McpClient] in-stream elicitation arrived without a handler; \
                 deferring to transport default reply"
            );
            return InboundReply::Default;
        };
        let params = params.unwrap_or_else(|| serde_json::json!({}));
        // mode 缺省 = form（规范原文：MUST treat requests without a mode
        // field as form mode）；非 form 回 -32602（规范：server 向未声明
        // 该 mode 的客户端发问 → Invalid params）。
        let mode = params
            .get("mode")
            .and_then(|v| v.as_str())
            .unwrap_or("form");
        if mode != "form" {
            tracing::warn!(
                server = %self.server_label(),
                mode = %mode,
                "[McpClient] rejecting in-stream elicitation with unsupported mode (form only)"
            );
            return InboundReply::Error(TransportError::new(
                -32602,
                format!(
                    "elicitation mode '{mode}' is not supported by this client (form mode only)"
                ),
            ));
        }
        let (message, requested_schema) = match elicitation_message_and_schema(&params) {
            Ok(v) => v,
            Err(e) => {
                return InboundReply::Error(TransportError::new(-32602, e));
            }
        };
        let ctx = crate::call_context::current_call_context();
        tracing::debug!(
            server = %self.server_label(),
            "[McpClient] classic in-stream elicitation; asking host question card"
        );
        // 等用户作答的时间不计入本次请求的传输超时（读循环 deadline 回补）
        // ，也不计入任务轮询墙钟预算（adapter 侧按 paused_total 外推）。
        let outcome = {
            let _pause = self.clock.pause();
            handler
                .elicit(ElicitRequestView {
                    message,
                    requested_schema,
                    server: self.server_label(),
                    session_key: ctx.session_key,
                    chat_id: ctx.chat_id,
                })
                .await
        };
        InboundReply::Result(outcome.to_result_value())
    }
}

// ---------------------------------------------------------------------------
// Client trait
// ---------------------------------------------------------------------------

/// Trait defining the MCP client interface.
///
/// This mirrors the Go `Client` interface, allowing different implementations
/// for production (real transport) and testing (mock transport).
#[async_trait]
pub trait Client: Send + Sync {
    /// Perform the MCP initialization handshake.
    async fn initialize(&mut self) -> ClientResult<InitializeResult>;

    /// List available tools on the server.
    async fn list_tools(&mut self) -> ClientResult<Vec<McpTool>>;

    /// Invoke a tool on the server.
    async fn call_tool(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
    ) -> ClientResult<ToolCallResult>;

    /// B63：带工具级 task 协商信息的调用（adapter 消费）。默认实现忽略
    /// `task_support` 直落 [`Self::call_tool`]——不支持任务增强的实现
    /// 零改动（协商信息只在显式 opt-in 的 server 上有意义）。
    async fn call_tool_with_task_support(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
        task_support: crate::tasks::TaskSupport,
    ) -> ClientResult<ToolCallResult> {
        let _ = task_support;
        self.call_tool(name, arguments).await
    }

    /// 单次工具调用的客户端侧时间预算（adapter 外层超时取用；`None` =
    /// 调用方用自己的常规超时）。默认 `None`（无任务预算语义的实现
    /// 零改动）。
    fn call_budget(&self, tool: &McpTool) -> Option<std::time::Duration> {
        let _ = tool;
        None
    }

    /// 调用级等待时钟（用户应答时间不计入超时的协调件；adapter 据此切换
    /// 超时判定形态）。默认 `None`。
    fn wait_clock(&self) -> Option<std::sync::Arc<WaitClock>> {
        None
    }

    /// B63 重启续轮询：恢复任务日志里的 pending 任务（终态取数、过期
    /// 取消、无能力全取消），返回处理条数。manager 挂载成功后经共享
    /// 句柄分离调用（默认 no-op——无任务面的实现零改动）。
    async fn resume_pending_tasks(&mut self) -> ClientResult<usize> {
        Ok(0)
    }

    /// List available resources on the server.
    async fn list_resources(&mut self) -> ClientResult<Vec<Resource>>;

    /// Read a resource from the server.
    async fn read_resource(&mut self, uri: &str) -> ClientResult<ResourceContent>;

    /// List available prompts on the server.
    async fn list_prompts(&mut self) -> ClientResult<Vec<Prompt>>;

    /// Get a populated prompt from the server.
    async fn get_prompt(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
    ) -> ClientResult<PromptResult>;

    /// Close the connection.
    async fn close(&mut self) -> ClientResult<()>;

    /// Return the server info obtained during initialization.
    fn server_info(&self) -> Option<&ServerInfo>;

    /// Return `true` if the client is connected and initialized.
    fn is_connected(&self) -> bool;

    /// 目录陈旧旗标共享槽（B70）：manager 在 `discover_tools` 装配期记录
    /// 该 Arc；agent loop 的 `check_mcp_reload` 每轮对账消费（swap false
    /// → 该 server 同连接刷新目录，成功才换装）。置位来源三触发——
    /// ①重握手成功（reinitialize 恢复臂 / 未初始化闸自愈；重启后目录
    /// 可能变）；②传输层收到 `notifications/tools/list_changed`（请求
    /// 往返后传播）；③call_tool 收「工具不存在」类错误。
    /// 默认实现返回独立新旗标（无人记账 = 信号无处落地，无害）。
    fn tools_stale_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false))
    }
}

// ---------------------------------------------------------------------------
// McpClient
// ---------------------------------------------------------------------------

/// MCP client that communicates with a server via a pluggable transport.
///
/// The protocol uses newline-delimited JSON-RPC (each message is a single
/// line terminated by `\n`). Request/response correlation is done via
/// monotonically increasing integer IDs.
pub struct McpClient {
    /// The underlying transport (stdio, mock, etc.).
    transport: Box<dyn Transport>,
    /// Monotonic request id counter.
    next_id: AtomicU64,
    /// Whether the client has been closed.
    closed: bool,
    /// Whether initialization handshake has completed.
    initialized: bool,
    /// Server info obtained from the initialize handshake.
    server_info: Option<ServerInfo>,
    /// Capabilities obtained from the initialize handshake.
    capabilities: Option<ServerCapabilities>,
    /// Protocol version negotiated during initialization.
    protocol_version: Option<String>,
    /// Per-request inner transport timeout (ms)（复查）：
    /// 此前硬编码 30s，config `timeout` > 30 会被内层静默截断——adapter 的
    /// 外层超时放宽形同虚设，且外层报错文案（timed out after 120s）与实际
    /// 死因（内层 30s）不符。构造时从 `from_server_config` 的 config 取值
    /// 并**加 1s 让位宽限**（内层恒大于外层——超时阶梯纪律：外层必须大于
    /// 内层，否则外层先死、内层超时形同虚设；这里外层= adapter/manager 的
    /// config 预算、内层=逐请求传输超时，同源自 config，不平齐就让位 1s，
    /// 外层确定性先到，`timed out after Ns` 语义保持）。manager 注册 /
    /// CLI test·tools 直连 / agent loop 发现三条路径同源生效。
    request_timeout_ms: u64,
    /// B70：工具目录陈旧旗标（与 manager 经 [`Client::tools_stale_flag`]
    /// 共享；置位来源三触发见 trait 方法注释）。构造期自建——manager 在
    /// discover_tools 记录同一 Arc；不经 manager 的构造（CLI 直连等）
    /// 旗标无人记账，置位无害。
    tools_stale: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// MRTR（B68 另半件）+ 经典实时 elicitation（B63/B68）共用的入站
    /// 分发器：elicitation 宿主回调 + server 标签 + 等待时钟都住在里面
    /// （传输入站钩子持有同一个 Arc）。
    inbound: Arc<InboundDispatcher>,
    /// 传输层入站钩子是否已装（经典实时 elicitation 的可用性）。装不上
    /// （不支持钩子的传输实现）= MRTR 路径仍可用，经典路径回落传输默认
    /// 处置（-32601）。
    inbound_installed: bool,
    /// MCP Tasks（2025-11-25，B63）：显式 opt-in（[`Self::with_task_support`]
    /// ）才存在；协商结果在握手后填充。
    task_support: Option<TaskSupportState>,
    /// 调用级等待时钟（用户应答时间不计入超时；adapter 经
    /// [`Client::wait_clock`] 取用做超时外推）。
    wait_clock: Arc<WaitClock>,
}

impl McpClient {
    /// Create a new client with the given transport.
    ///
    /// The client is not connected until `initialize()` is called.
    pub fn new(transport: Box<dyn Transport>) -> Self {
        let wait_clock = Arc::new(WaitClock::new());
        Self {
            transport,
            next_id: AtomicU64::new(1),
            closed: false,
            initialized: false,
            server_info: None,
            capabilities: None,
            protocol_version: None,
            request_timeout_ms: 30_000,
            tools_stale: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            wait_clock: wait_clock.clone(),
            inbound: Arc::new(InboundDispatcher::new(wait_clock)),
            inbound_installed: false,
            task_support: None,
        }
    }

    /// Effective per-request inner transport timeout (ms)。测试与诊断用
    /// （config `timeout` 接线咬合断言面）。
    pub fn request_timeout_ms(&self) -> u64 {
        self.request_timeout_ms
    }

    /// Override the per-request inner transport timeout (ms)。测试注入用
    /// （生产路径由 [`Self::from_server_config`] 从 config `timeout` 接线）。
    pub fn with_request_timeout_ms(mut self, ms: u64) -> Self {
        self.request_timeout_ms = ms;
        self
    }

    /// 注入 MRTR / 经典实时 elicitation 共用的宿主回调（B68 另半件 +
    /// B63 任务面）。必须在 `initialize` 之前调用——`do_initialize` 按
    /// handler 在场与否决定是否向 server 声明 `elicitation` 能力（规范：
    /// server MUST NOT 向未声明的客户端发 elicitation 请求）。
    pub fn with_elicitation_handler(mut self, handler: Arc<dyn ElicitationHandler>) -> Self {
        self.set_elicitation_handler(Some(handler));
        self
    }

    /// 运行期替换 / 卸下 elicitation 宿主回调（重装传输入站钩子）。
    /// `elicitation` 能力声明只在握手时决定——已初始化的 client 卸掉
    /// handler 后 server 仍可能发问，届时回落传输默认处置（-32601），
    /// server 自行降级。
    pub fn set_elicitation_handler(&mut self, handler: Option<Arc<dyn ElicitationHandler>>) {
        *self
            .inbound
            .handler
            .write()
            .unwrap_or_else(|e| e.into_inner()) = handler;
        // 重装传输入站钩子（handler 在场才有经典实时面；装不上 = 传输
        // 不支持钩子，MRTR 路径不受影响）。
        let want_hook = self.inbound.elicitation_handler().is_some();
        self.inbound_installed = if want_hook {
            self.transport
                .set_inbound_handler(Some(self.inbound.clone()))
        } else {
            self.transport.set_inbound_handler(None);
            false
        };
    }

    /// 记 config 条目名（问题卡 `[MCP:<server>]` 前缀 / 任务日志条目
    /// 归属 / 日志检索键）。与 handler 装配顺序无关（分发器自己的槽）。
    pub fn with_server_label(self, name: &str) -> Self {
        *self
            .inbound
            .server
            .write()
            .unwrap_or_else(|e| e.into_inner()) = name.to_string();
        self
    }

    fn server_label(&self) -> String {
        self.inbound.server_label()
    }

    /// 打开 MCP Tasks（B63，2025-11-25）：握手提议 2025-11-25、协商后按
    /// 能力给 `tools/call` 加 task 增强、轮询/取数/协作取消与重启续轮询。
    /// `journal` 缺席 = 任务句柄不持久化（崩溃后无从续轮询——CLI 直连/
    /// 测试形态）；生产路径经 manager 注入 `FileTaskJournal`。
    pub fn with_task_support(mut self, journal: Option<Arc<dyn TaskJournal>>) -> Self {
        self.task_support = Some(TaskSupportState {
            cfg: TaskSupportConfig::DEFAULT,
            journal,
            negotiated: Default::default(),
        });
        self
    }

    /// 同 [`Self::with_task_support`] 但自定义轮询参数（测试注小预算用）。
    pub fn with_task_support_config(
        mut self,
        cfg: TaskSupportConfig,
        journal: Option<Arc<dyn TaskJournal>>,
    ) -> Self {
        self.task_support = Some(TaskSupportState {
            cfg,
            journal,
            negotiated: Default::default(),
        });
        self
    }

    /// Create a new client from a server configuration using stdio transport.
    ///
    /// Convenience factory that builds a `StdioTransport` from the config and
    /// wraps it in a client.
    pub fn from_config(config: &ServerConfig) -> ClientResult<Self> {
        if config.command.is_empty() {
            return Err(ClientError::InvalidConfig(
                "server command cannot be empty".into(),
            ));
        }
        let stdio = crate::stdio_transport::StdioTransport::from_config(config);
        Ok(Self::new(Box::new(stdio)))
    }

    /// Create a client from a server config, dispatching on `transport_type`.
    ///
    /// config→transport 分派的统一定义（McpManager::discover_tools 与 CLI
    /// `mcp test/tools/resources/prompts` 共用）：
    /// - `"http"` / `"streamable_http"` / `"streamable-http"`（大小写敏感）→
    ///   [`HttpTransport`](crate::http_transport:HttpTransport)（headers
    ///   "KEY: VALUE" 行消费化，值支持 vault:/env:/yaml: 引用现查）；
    /// - 手写条目兼容（复查修复）：`transport_type` 缺省
    ///   且无 `command` 且有 `url` → 按 HTTP 意图处理——stdio 无 url 语义，
    ///   此前这类条目掉进 stdio 臂空 command 必败，而 CLI 诊断面
    ///   （`server_entry_is_http`）按 HTTP 报告，诊断与行为分裂；
    /// - 其他 → `StdioTransport`，且 `command` 空而 `url` 非空时以 `url`
    ///   充当命令（复查修复）：Dashboard MCP 管理页的
    ///   stdio 约定是命令存 `url` 字段（前端 payload 不发 `command`，
    ///   web `server_add` 也硬编码 `command` 为空）——运行期只读
    ///   `command`，无此回落则 Dashboard 新建的 stdio 条目 spawn 空
    ///   命令必败。存量盘上条目一并痊愈。
    ///
    /// 未知 `transport_type`（非空且不在 stdio/http 已知集，如 Dashboard
    /// 曾可写的 `"sse"`）loud 拒绝（复查修复）：静默掉
    /// stdio 臂会把 url 当程序名 spawn，报出与实际问题无关的错误；与
    /// protocol/stream 归一「未知值 loud 拒绝」的项目惯例对齐。空串不拒
    /// （手写条目兼容形态）。
    pub fn from_server_config(config: &ServerConfig) -> ClientResult<Self> {
        Self::from_server_config_with_profile(config, None)
    }

    /// 带显式 per-agent 浏览器 profile 的构造
    /// （gateway agent loop 装配注入；None = env 回落语义不变）。分派规则
    /// 与 [`Self::from_server_config`] 完全同源（本函数是本体，后者是
    /// None 委托）。
    pub fn from_server_config_with_profile(
        config: &ServerConfig,
        browser_profile: Option<&str>,
    ) -> ClientResult<Self> {
        Self::from_server_config_with_profile_cwd(config, browser_profile, None)
    }

    /// 再带子进程 cwd 锚点（BUG-20261123-037：McpManager 装配注入
    /// workspace 根；None = 继承进程 cwd 旧行为）。HTTP 臂忽略 cwd
    /// （无子进程），仅 stdio 臂经 `StdioTransport::with_cwd` 生效。
    pub fn from_server_config_with_profile_cwd(
        config: &ServerConfig,
        browser_profile: Option<&str>,
        cwd: Option<std::path::PathBuf>,
    ) -> ClientResult<Self> {
        let is_http = matches!(
            config.transport_type.as_str(),
            "http" | "streamable_http" | "streamable-http"
        ) || (config.transport_type.is_empty()
            && config.command.is_empty()
            && !config.url.is_empty());
        if !is_http && !config.transport_type.is_empty() && config.transport_type != "stdio" {
            return Err(ClientError::InvalidConfig(format!(
                "MCP server '{}' has unsupported transport_type '{}' \
                 (supported: stdio, http, streamable_http, streamable-http)",
                config.name, config.transport_type
            )));
        }
        let transport: Box<dyn Transport> = if is_http {
            if config.url.is_empty() {
                return Err(ClientError::InvalidConfig(format!(
                    "MCP server '{}' uses http transport but has no url",
                    config.name
                )));
            }
            Box::new(
                crate::http_transport::HttpTransport::with_headers(
                    config.url.clone(),
                    config.headers.clone(),
                )
                .map_err(|e| {
                    ClientError::InvalidConfig(format!(
                        "MCP server '{}' http transport client build failed: {}",
                        config.name, e
                    ))
                })?,
            )
        } else {
            let mut cfg = config.clone();
            // url→command 回落单一真相源（BUG-20261221-032）：自引用闸与
            // 本分派必须读到同一生效命令，闸不再各自手抄这条规则。
            cfg.command = Self::effective_stdio_command(&cfg);
            Box::new(
                crate::stdio_transport::StdioTransport::from_config_with_profile(
                    &cfg,
                    browser_profile.map(str::to_string),
                )
                .with_cwd(cwd),
            )
        };
        let mut client = Self::new(transport);
        // config `timeout`（秒）→ 内层逐请求超时 = 外层预算 + 1s 让位宽限
        // （超时阶梯：内层必须大于外层，外层——manager init / adapter
        // per-call——确定性先到并报 `timed out after Ns`；内层只兜住
        // 「config > 30 旧硬编码截断」的洞）。0/缺省 = 默认外层 30s →
        // 内层 31s（`new()` 裸构造默认 30s 不变：测试/直连无外层配对）。
        // BUG-20261117-070：`as u64 + 1_000` 裸加法在 timeout_secs 巨值时
        // debug panic / release 静默回绕到 ~999ms（错误方向）——saturating_add。
        client.request_timeout_ms = (std::time::Duration::from_secs(if config.timeout_secs > 0 {
            config.timeout_secs
        } else {
            30
        })
        .as_millis() as u64)
            .saturating_add(1_000);
        Ok(client)
    }

    /// stdio 臂生效命令（BUG-20261221-032 单一真相源）：config `command`
    /// 空、`url` 非空时以 `url` 充当命令（Dashboard MCP 管理页 stdio 约定：
    /// 命令存 `url` 字段、payload 不发 `command`，条目落盘 `command` 为空；
    /// `canonical_transport_type` 拒空值 → Dashboard stdio 条目
    /// `transport_type` 必显式 "stdio"，恒走本函数所在的 stdio 臂）。
    /// 此前该回落只存在于 [`Self::from_server_config_with_profile_cwd`]
    /// 的 stdio 臂内，自引用闸（`McpManager::discover_tools`）读原始
    /// `command` 字段——Dashboard 形态 `command=""` 恒空过闸，回落臂照常
    /// spawn，045 fork-bomb 防护对唯一生产入口形态无牙。分派与闸统一
    /// 消费本函数；http 条目 command 恒空 → 返回 url（URL 不会解析到
    /// 本程序 exe，闸语义不受影响）。
    pub fn effective_stdio_command(config: &ServerConfig) -> String {
        if config.command.is_empty() {
            config.url.clone()
        } else {
            config.command.clone()
        }
    }

    // -- Connection lifecycle ------------------------------------------------

    /// Connect the transport and perform the MCP initialization handshake.
    async fn do_initialize(&mut self) -> ClientResult<InitializeResult> {
        if self.closed {
            return Err(ClientError::Closed);
        }
        if self.initialized {
            return Err(ClientError::InvalidConfig(
                "client already initialized".into(),
            ));
        }

        // Connect the transport (starts subprocess for stdio).
        self.transport.connect().await?;

        let mut capabilities = serde_json::json!({
            "tools": {},
            "resources": {},
            "prompts": {}
        });
        if self.inbound.elicitation_handler().is_some() {
            // 钩子未装上（传输实现不支持入站钩子）：声明保留——MRTR 内嵌
            // 形态不依赖钩子仍可用；经典实时面将回落传输默认处置（-32601
            // 能力未声明），server 侧自行降级。留痕不静默。
            if !self.inbound_installed {
                tracing::debug!(
                    server = %self.inbound.server_label(),
                    "[McpClient] elicitation handler present but transport lacks \
                     the inbound hook; classic in-stream requests will get the \
                     transport default reply (-32601)"
                );
            }
            capabilities["elicitation"] = serde_json::json!({});
        }
        // B63：显式 opt-in 的 server 提议 2025-11-25（server 回同版本或其
        // 最新；协商到更旧版本 = 任务面不可用，按旧行为调用）。默认关时
        // 零变化——存量 server 照旧收到 [`PROTOCOL_VERSION`]。
        let proposed_version = if self.task_support.is_some() {
            TASKS_PROTOCOL_VERSION
        } else {
            PROTOCOL_VERSION
        };
        let init_params = serde_json::json!({
            "protocolVersion": proposed_version,
            "capabilities": capabilities,
            "clientInfo": {
                "name": "nemesis-mcp-client",
                "version": env!("CARGO_PKG_VERSION")
            }
        });

        // initialize 握手走裸发送（无会话可过期，恢复臂不适用——递归
        // 结构性排除，恢复逻辑只住在 send_request 外层）。
        let request = {
            let id = self.alloc_id();
            TransportRequest {
                jsonrpc: JSONRPC_VERSION.to_string(),
                id: Some(serde_json::Value::Number(id.into())),
                method: "initialize".to_string(),
                params: Some(init_params),
            }
        };
        let resp = self.send_request_raw(request).await?;

        if let Some(err) = &resp.error {
            return Err(ClientError::Server(err.clone()));
        }

        // Parse initialize result.
        let result: InitializeResult = resp
            .result
            .map(serde_json::from_value)
            .transpose()?
            .ok_or_else(|| ClientError::InvalidConfig("empty initialize result".into()))?;

        // Update client state.
        self.protocol_version = Some(result.protocol_version.clone());
        // B68：HTTP 传输消费（后续请求带 MCP-Protocol-Version 头）；其余
        // 传输 no-op。
        self.transport
            .set_protocol_version(Some(result.protocol_version.clone()));
        self.server_info = Some(result.server_info.clone());
        self.capabilities = Some(result.capabilities.clone());
        self.initialized = true;

        // B63：协商任务能力——版本足够新 + server 握手宣告
        // `capabilities.tasks.requests.tools.call` 才可用；`tasks.cancel`
        // 单独记（预算触顶的协作取消要用）。协商失败 = 任务面不可用，
        // 按旧行为调用（info 留痕，不 warn——opt-in 但 server 不支持是
        // 合法部署形态）。
        let server_label = self.server_label();
        if let Some(state) = self.task_support.as_mut() {
            state.negotiated = if result.protocol_version.as_str() >= TASKS_PROTOCOL_VERSION {
                let caps = server_tasks_capability(&result.capabilities);
                if !caps.supports_tool_call {
                    tracing::info!(
                        server = %server_label,
                        version = %result.protocol_version,
                        "[McpClient] server did not declare the tasks capability; \
                         task-augmented calls disabled for this server"
                    );
                }
                caps
            } else {
                tracing::info!(
                    server = %server_label,
                    version = %result.protocol_version,
                    "[McpClient] server negotiated an older protocol version; \
                     MCP Tasks not available"
                );
                Default::default()
            };
        }

        // Send initialized notification (no response expected).
        self.send_notification("notifications/initialized", None)
            .await?;

        Ok(result)
    }

    // -- Low-level transport -------------------------------------------------

    /// Allocate the next request id.
    fn alloc_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// `tools/call` 响应 result 的统一解析入口（缺陷 19 + MRTR 两态）：
    /// 正常臂与 B70 重试臂共用，不得漂移。result 缺席保持原语义
    /// （空对象 → `ToolCallResult::default()`）。
    fn resolve_call_response(resp: JSONRPCResponse) -> ClientResult<ToolCallOutcome> {
        let raw = resp.result.unwrap_or_else(|| serde_json::json!({}));
        crate::types::parse_tool_call_outcome(raw).map_err(ClientError::ResponseParse)
    }

    /// MRTR 重试前组装新 params：原 params（name/arguments 原样保留）+
    /// `inputResponses`（逐条收集应答）+ `requestState`（本轮响应携带才写，
    /// 且先清上轮残留——规范 client requirement #2：本轮无 requestState 则
    /// 重试 MUST NOT 携带）。
    async fn build_input_retry_params(
        &self,
        mut params: serde_json::Value,
        info: InputRequiredInfo,
    ) -> ClientResult<serde_json::Value> {
        let obj = params.as_object_mut().ok_or_else(|| {
            ClientError::ResponseParse("tools/call params is not an object".into())
        })?;
        obj.remove("requestState");

        let mut responses = serde_json::Map::new();
        if let Some(reqs) = &info.input_requests {
            for (key, req) in reqs {
                let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
                if method != "elicitation/create" {
                    // sampling/roots 等本仓未声明的能力：规范上 server MUST
                    // NOT 向未声明客户端发问；违规到达时客户端无法构造合法
                    // 应答（这些 result 类型没有 decline 形态），响亮失败
                    // 优于伪造或静默丢弃。
                    return Err(ClientError::UnsupportedInputRequest(method.to_string()));
                }
                let req_params = req.get("params");
                let mode = req_params
                    .and_then(|p| p.get("mode"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("form");
                if mode != "form" {
                    // url mode 本仓不支持（桌面无安全外跳集成协议）——诚实
                    // decline（规范三动作之一，server 自行处理），warn 留痕。
                    tracing::warn!(
                        key = %key,
                        mode = %mode,
                        "[McpClient] declining elicitation with unsupported mode"
                    );
                    responses.insert(key.clone(), serde_json::json!({ "action": "decline" }));
                    continue;
                }
                let message = req_params
                    .and_then(|p| p.get("message"))
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| {
                        ClientError::ResponseParse(format!(
                            "elicitation request '{key}' missing message"
                        ))
                    })?
                    .to_string();
                let requested_schema = req_params
                    .and_then(|p| p.get("requestedSchema"))
                    .cloned()
                    .ok_or_else(|| {
                    ClientError::ResponseParse(format!(
                        "elicitation request '{key}' missing requestedSchema"
                    ))
                })?;
                let outcome = match self.inbound.elicitation_handler() {
                    Some(h) => {
                        let ctx = crate::call_context::current_call_context();
                        // 等用户作答的时间不计入 adapter 外层超时（等待时钟
                        // 暂停；adapter 侧按 paused_total 外推截止）。
                        let _pause = self.wait_clock.pause();
                        h.elicit(ElicitRequestView {
                            message,
                            requested_schema,
                            server: self.server_label(),
                            session_key: ctx.session_key,
                            chat_id: ctx.chat_id,
                        })
                        .await
                    }
                    None => {
                        // server 违规向未声明客户端发问（或宿主未装配回调）
                        // ——decline 兜底不卡死。
                        tracing::debug!(
                            key = %key,
                            "[McpClient] no elicitation handler; declining"
                        );
                        ElicitOutcome::Decline
                    }
                };
                responses.insert(key.clone(), outcome.to_result_value());
            }
        }
        obj.insert(
            "inputResponses".into(),
            serde_json::Value::Object(responses),
        );
        if let Some(state) = &info.request_state {
            obj.insert(
                "requestState".into(),
                serde_json::Value::String(state.clone()),
            );
        }
        Ok(params)
    }

    /// Build a `TransportRequest` without sending it (for testing).
    pub fn build_request(
        &self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> TransportRequest {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        TransportRequest {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(serde_json::Value::Number(id.into())),
            method: method.to_string(),
            params,
        }
    }

    /// Send a JSON-RPC request via the transport and return the response.
    ///
    /// 传输级恢复（两臂，同构语义）：
    /// - 会话过期恢复（Streamable HTTP）：server 侧会话已终止（重启/TTL
    ///   过期，transport 报 session_expired）→ 重置传输 + 重新 initialize
    ///   建新会话 + 原请求重试一次。
    /// - 传输死亡恢复（stdio 族，BUG-20261129-012）：连接已死但 client
    ///   还活着（transport 自报 `!is_connected`——EOF/写失败/脏帧/写超时
    ///   四种断链形态）→ 同款恢复链。
    ///
    /// 恢复逻辑只在本层——握手内部走 [`Self::send_request_raw`]（无恢复
    /// 臂），结构上不可能递归；恢复失败 → 诚实返回根因链错误（warn 留痕），
    /// 绝不静默吞。
    async fn send_request(
        &mut self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> ClientResult<JSONRPCResponse> {
        let timeout_ms = self.request_timeout_ms;
        self.send_request_timed(method, params, timeout_ms).await
    }

    /// [`Self::send_request`] 的显式超时变体：MCP Tasks 的 `tasks/result`
    /// 要阻塞到任务终态——超时须吃剩余轮询预算（而非逐请求默认）；恢复臂
    /// 的重试同样沿用该超时。
    async fn send_request_timed(
        &mut self,
        method: &str,
        params: Option<serde_json::Value>,
        timeout_ms: u64,
    ) -> ClientResult<JSONRPCResponse> {
        if self.closed {
            return Err(ClientError::Closed);
        }

        let id = self.alloc_id();
        let request = TransportRequest {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: Some(serde_json::Value::Number(id.into())),
            method: method.to_string(),
            // clone 供会话过期恢复臂的重试复用（恢复路径罕见，成本可忽略；
            // params 载荷相对一次 JSON-RPC 往返本身可忽略）。
            params: params.clone(),
        };

        match self.send_request_raw_with(request, timeout_ms).await {
            Ok(resp) => Ok(resp),
            Err(ClientError::Transport(e)) if e.is_session_expired() => {
                tracing::warn!(
                    method = %method,
                    "[McpClient] server session expired; reconnecting and re-initializing"
                );
                if let Err(re) = self.reinitialize().await {
                    tracing::warn!("[McpClient] session recovery failed: {re}");
                    return Err(ClientError::Transport(TransportError::new(
                        e.code,
                        format!("{e}; session recovery also failed: {re}"),
                    )));
                }
                // 重试一次（恢复成功后原请求照常重发）。
                let id2 = self.alloc_id();
                let retry = TransportRequest {
                    jsonrpc: JSONRPC_VERSION.to_string(),
                    id: Some(serde_json::Value::Number(id2.into())),
                    method: method.to_string(),
                    params,
                };
                self.send_request_raw_with(retry, timeout_ms).await
            }
            // BUG-20261129-012：传输死亡恢复（stdio 族）。子进程崩溃
            // （stdout EOF）、stdin 写失败（管道破裂）、脏帧断链
            // （BUG-20261107-012）、写超时断链（BUG-20261105-037）都会让
            // transport 自报 `!is_connected`——与 session_expired（HTTP 404）
            // 同类：「连接死了但 client 还活着」。旧实现恢复臂只认
            // session_expired 形态（恢复纪律挂在单一到达路径上，其余死亡
            // 形态漏网）：挂载 adapter 共享同一 client，stdio server 崩溃后
            // 全部工具永久报 "transport is not connected" 直到 gateway 重启。
            // 恢复纪律以「连接已死」的语义为准，不以「哪种传输报的死」为准。
            // 恢复 = 重连（stdio：重 spawn 子进程）+ 重握手 + 原请求换新 id
            // 重试一次；握手走 send_request_raw（无恢复臂），结构上不可能
            // 递归。失败 → 诚实上抛根因链（warn 留痕），绝不静默吞。
            Err(ClientError::Transport(e)) if !self.transport.is_connected() => {
                tracing::warn!(
                    method = %method,
                    error = %e,
                    "[McpClient] transport dead; reconnecting and re-initializing"
                );
                if let Err(re) = self.reinitialize().await {
                    tracing::warn!("[McpClient] transport recovery failed: {re}");
                    return Err(ClientError::Transport(TransportError::new(
                        e.code,
                        format!("{e}; transport recovery also failed: {re}"),
                    )));
                }
                // 重试一次（恢复成功后原请求照常重发）。
                let id2 = self.alloc_id();
                let retry = TransportRequest {
                    jsonrpc: JSONRPC_VERSION.to_string(),
                    id: Some(serde_json::Value::Number(id2.into())),
                    method: method.to_string(),
                    params,
                };
                self.send_request_raw_with(retry, timeout_ms).await
            }
            Err(e) => Err(e),
        }
    }

    /// 无恢复臂的裸发送（传输 send + 响应转换）。initialize 握手与会话
    /// 恢复臂的重试都走这里——恢复逻辑只住在 [`Self::send_request`]。
    async fn send_request_raw(
        &mut self,
        request: TransportRequest,
    ) -> ClientResult<JSONRPCResponse> {
        let timeout_ms = self.request_timeout_ms;
        self.send_request_raw_with(request, timeout_ms).await
    }

    /// [`Self::send_request_raw`] 的显式超时变体（MCP Tasks 消费：
    /// `tasks/result` 的阻塞取数吃剩余轮询预算）。
    async fn send_request_raw_with(
        &mut self,
        request: TransportRequest,
        timeout_ms: u64,
    ) -> ClientResult<JSONRPCResponse> {
        let transport_resp = self.transport.send(&request, timeout_ms).await?;
        // B70 触发②传播点：本次请求的读循环若扫到
        // `notifications/tools/list_changed`（stdio 通知行在管道里等读 /
        // HTTP 通知事件混在响应 SSE 流里），transport 旗标已置位——这里
        // 取走并向 manager 共享旗标传播。挂在裸发送出口 = 任何请求往返
        // （含 tools/call 本身、握手、恢复重试）都即时传播，无需额外轮询点。
        if self.transport.take_tools_changed() {
            tracing::debug!(
                "[McpClient] server reported tool catalog change (list_changed); \
                 marking tools stale for reconcile"
            );
            self.tools_stale
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(transport::from_transport_response(&transport_resp))
    }

    /// 会话恢复：重置传输（HttpTransport close 清会话 id + 解析头现查重取；
    /// StdioTransport close 杀子进程 + 清管道字段，已自报断链时幂等），
    /// 重新 initialize 握手（含 initialized 通知）。由 send_request 的
    /// session_expired / 传输死亡两恢复臂调用（BUG-20261129-012）。
    async fn reinitialize(&mut self) -> ClientResult<()> {
        self.transport.close().await?;
        self.initialized = false;
        self.do_initialize().await?;
        // B70 触发①：重连成功 = 对端很可能是重启后的新进程，工具目录可能
        // 已变（同配置重spawn 的 stdio server 换了二进制/读的文件变了都算）。
        // 置旗交 reconcile 对账（同连接重拉目录，变了才换装），本层不猜
        // 目录是否真变——保守上报，误差一次 tools/list 往返。
        tracing::debug!(
            "[McpClient] reinitialized after reconnect; marking tools stale for reconcile"
        );
        self.tools_stale
            .store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    /// 确保客户端处于已初始化状态；未初始化时重握手一次（BUG-20261128-027）。
    ///
    /// 此前各操作方法直接 `return Err(NotInitialized)`，而唯一的恢复臂住在
    /// send_request 的 session_expired 分支内——`reinitialize()` 先翻 false
    /// 再握手，一旦握手失败（服务器持续不可达 / 外层 adapter 超时把
    /// do_initialize future 中途 drop），后续所有调用永久误报
    /// "client is not initialized" 直到进程重启：误导性错误掩盖真实根因
    /// （恢复臂的失败原因已被下一次调用丢弃），HTTP 传输可达（挂载 adapter
    /// 全生命周期持同一 client，不会重发现重装）。
    ///
    /// 闸自愈化：任何 leaving `initialized=false` 的路径收敛为「下次调用
    /// 重握手一次，失败诚实上抛根因」。与 `do_initialize` 的
    /// already-initialized 拒绝臂兼容——本助手只在 false 时调用。
    async fn ensure_initialized(&mut self) -> ClientResult<()> {
        if !self.initialized {
            tracing::debug!("[McpClient] not initialized; re-running handshake before operation");
            self.do_initialize().await?;
            // B70 触发①同族：恢复臂上次握手失败会把 initialized 留在
            // false，本次经本闸重握手成功与「重连成功」是同一事件（对端
            // 很可能是重启后的新进程，目录可能已变）——同样置旗交
            // reconcile。不置 = 这条自愈路径换上的新目录永不进对账，工具
            // 表滞留旧目录直到下一个无关信号。
            self.tools_stale
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    }

    /// Send a JSON-RPC notification (no id, no response expected).
    async fn send_notification(
        &mut self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> ClientResult<()> {
        if self.closed {
            return Err(ClientError::Closed);
        }

        let notification = TransportRequest {
            jsonrpc: JSONRPC_VERSION.to_string(),
            id: None, // notifications have no id
            method: method.to_string(),
            params,
        };

        // Send with a short timeout; we don't expect a response.
        // Some transports may return EOF or a timeout, which is fine for notifications.
        let result = self.transport.send(&notification, 1_000).await;
        // Ignore errors for notifications — they are fire-and-forget.
        let _ = result;

        Ok(())
    }

    /// Parse a JSON-RPC response from a raw string (for testing).
    pub fn parse_response(raw: &str) -> ClientResult<JSONRPCResponse> {
        Ok(serde_json::from_str(raw)?)
    }

    /// (devtool-upgrade)：分页列表通用内核。
    ///
    /// 逐页发送 `{method, {"cursor": cur}}`，拼贴 `items_key` 字段直到响应
    /// 缺 `nextCursor`。旧实现只发一页（params=None）且只读首页——实现
    /// Cursor 分页的服务器（MCP 标准形态）工具表会静默缺页。
    ///
    /// 防失控双保险：已见 cursor 集合去重（同一 cursor 第二次出现=环）+
    /// 页数上限 [`MAX_LIST_PAGES`]。触发即整体报错（`PaginationAborted`）：
    /// 返回部分清单会让上层把「缺工具」误当「服务器就这些工具」，比失败
    /// 更难排查。
    async fn list_page<T: serde::de::DeserializeOwned>(
        &mut self,
        method: &str,
        items_key: &str,
    ) -> ClientResult<Vec<T>> {
        let mut items: Vec<T> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
        loop {
            let params = cursor.as_ref().map(|c| serde_json::json!({ "cursor": c }));
            let resp = self.send_request(method, params).await?;
            if let Some(err) = &resp.error {
                return Err(ClientError::Server(err.clone()));
            }
            // result 键整体缺失（None / null）保留同族 None→Default 约定
            // （call_tool / read_resource 各自注释声明）→ 空列表。
            let result = match resp.result {
                Some(v) => v,
                None => return Ok(items),
            };
            // 缺陷 19 同族补漏（BUG-20261118-163）：result 在场但缺
            // items_key（如 tools/list 返回 {} 无 tools 数组）此前静默成
            // 空表——「空工具表比失败更难排查」正是本函数分页注释声明的
            // 纪律；对齐 read_resource 缺 contents 响亮报错（bug31 同族）。
            // 合规服务器空清单恒为 `{"tools": []}`（键在场），不受影响。
            let batch = result.get(items_key).ok_or_else(|| {
                ClientError::ResponseParse(format!(
                    "{method}: result missing '{items_key}' array (protocol violation)"
                ))
            })?;
            {
                // 缺陷 19：批量形状非法（如工具条目缺 name /
                // inputSchema）此前整批静默清空 → 上层把「解析失败」误当
                // 「服务器就这些工具」。响亮报错，与分页防失控同纪律。
                let parsed: Vec<T> = serde_json::from_value(batch.clone()).map_err(|e| {
                    ClientError::ResponseParse(format!(
                        "{method}: '{items_key}' batch parse failed: {e}"
                    ))
                })?;
                items.extend(parsed);
            }
            let next = result
                .get("nextCursor")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            match next {
                Some(c) => {
                    if !visited.insert(c.clone()) {
                        return Err(ClientError::PaginationAborted(format!(
                            "cursor '{c}' repeated while paging {method} (server pagination loop)"
                        )));
                    }
                    if visited.len() > MAX_LIST_PAGES {
                        return Err(ClientError::PaginationAborted(format!(
                            "{method} did not terminate within {MAX_LIST_PAGES} pages"
                        )));
                    }
                    cursor = Some(c);
                }
                None => return Ok(items),
            }
        }
    }
}

/// 「工具不存在」类服务端错误判定（B70 触发③的措辞闸，纯函数）。
///
/// 措辞匹配大小写不敏感、从宽（各 server 措辞/取码不一：MCP 规范示例
/// `Unknown tool: x`、Go 测试服务器 `Tool not found: x`，均常见 -32602
/// 但非硬约定——**不设 code 卡**）。纯参数校验错误（如 `Invalid params`
/// 缺必填字段）不含这些措辞 = 不触发，避免把模型传错参数归咎于目录脱节。
///
/// 已知边界（复查记录）：只判 JSON-RPC error 形态（规范对 unknown tool
/// 的主形态是协议错误）；把 unknown tool 当 `CallToolResult{isError:true}`
/// 正常结果返回的 server 不触发③——调用仍诚实失败（错误文本回灌模型），
/// 只是没有目录自愈。刻意不扩到结果载荷：isError:true 按 spec 语义 =
/// 工具已执行过的执行错误，对其重试有副作用翻倍风险；本仓 Go 测试服务
/// 器活路径走 -32602（executeTool 的 isError 臂是防御死代码）。
fn is_unknown_tool_error(err: &JSONRPCError) -> bool {
    let m = err.message.to_lowercase();
    m.contains("unknown tool") || m.contains("tool not found") || m.contains("no such tool")
}

// ---------------------------------------------------------------------------
// MCP Tasks（2025-11-25，B63）：轮询驱动 + 任务日志
// ---------------------------------------------------------------------------

fn unix_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

impl McpClient {
    /// 任务面是否可用（opt-in + 版本/能力协商成功）。
    fn tasks_available(&self) -> bool {
        self.task_support
            .as_ref()
            .is_some_and(|s| s.negotiated.supports_tool_call)
    }

    fn task_support_config(&self) -> TaskSupportConfig {
        self.task_support
            .as_ref()
            .map(|s| s.cfg)
            .unwrap_or_default()
    }

    fn journal(&self) -> Option<Arc<dyn TaskJournal>> {
        self.task_support.as_ref().and_then(|s| s.journal.clone())
    }

    /// 任务轮询剩余预算（ms；0 预算 = 不限）。active = 墙钟 − 等待时钟
    /// 累计暂停（等用户作答的时间不计入）。
    fn task_budget_left_ms(&self, budget_ms: u64, started: Instant) -> u64 {
        if budget_ms == 0 {
            return u64::MAX;
        }
        let active = started
            .elapsed()
            .saturating_sub(self.wait_clock.paused_total());
        budget_ms.saturating_sub(active.as_millis() as u64)
    }

    /// 句柄先持久化再使用（崩溃在任意两次轮询之间都不丢句柄）。失败只
    /// warn——日志面故障不吞任务结果。
    async fn journal_created(&self, tool: &str, task: &TaskView) {
        let Some(journal) = self.journal() else {
            return;
        };
        let entry = TaskJournalEntry {
            task_id: task.task_id.clone(),
            server: self.server_label(),
            tool: tool.to_string(),
            created_at_ms: unix_now_ms(),
        };
        let task_id = task.task_id.clone();
        let outcome = tokio::task::spawn_blocking(move || journal.record_created(&entry)).await;
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::warn!(
                    task_id = %task_id,
                    error = %e,
                    "[McpClient] task journal write (created) failed"
                );
            }
            Err(e) => {
                tracing::warn!(
                    task_id = %task_id,
                    error = %e,
                    "[McpClient] task journal join (created) failed"
                );
            }
        }
    }

    async fn journal_terminal(&self, task_id: &str, status: TaskStatus) {
        let Some(journal) = self.journal() else {
            return;
        };
        let task_id = task_id.to_string();
        let log_id = task_id.clone();
        let outcome =
            tokio::task::spawn_blocking(move || journal.record_terminal(&task_id, status)).await;
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::warn!(
                    task_id = %log_id,
                    error = %e,
                    "[McpClient] task journal write (terminal) failed"
                );
            }
            Err(e) => {
                tracing::warn!(
                    task_id = %log_id,
                    error = %e,
                    "[McpClient] task journal join (terminal) failed"
                );
            }
        }
    }

    /// `tools/call` 的任务感知内核：`task_support` 为 `None` = 既有路径
    /// 字节不变；`Some(ts)` 且任务面协商成功且工具允许 = 请求加 `task.ttl`
    /// 增强，响应回 `CreateTaskResult` 时进轮询驱动 [`Self::drive_task`]。
    /// 未 opt-in 却收到任务形态 = server 违规，响亮报错（不静默把任务
    /// 句柄当空结果吞掉）。
    async fn call_tool_inner(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
        task_support: Option<TaskSupport>,
    ) -> ClientResult<ToolCallResult> {
        self.ensure_initialized().await?;

        let use_task = task_support.is_some_and(|ts| ts.allows_task()) && self.tasks_available();

        let mut params = serde_json::json!({
            "name": name,
            "arguments": arguments,
        });
        if use_task {
            // 规范（2025-11-25）：请求 params 加 task 增强；ttl 给「崩溃
            // 重启续轮询」留窗口（server 可覆盖/可不理）。
            params["task"] = serde_json::json!({ "ttl": crate::tasks::TASK_TTL_MS });
        }
        let started = Instant::now();

        // MRTR（B68 另半件 / 2026-07-28）：server 可在 tools/call 处理期间
        // 回 `resultType: "input_required"` 的正常 result（含 inputRequests
        // + 不透明 requestState），客户端收集应答后以**新 JSON-RPC id**
        // 重试原请求（params 追加 inputResponses + requestState 原样回显）。
        // 循环上限 [`MAX_INPUT_REQUIRED_ROUNDS`]（每轮弹宿主问题卡 = 真实
        // 交互成本，防失控 server 无限榨取）；超限响亮失败。
        for _round in 0..=MAX_INPUT_REQUIRED_ROUNDS {
            let resp = self
                .send_request("tools/call", Some(params.clone()))
                .await?;

            if let Some(err) = &resp.error {
                // B70 触发③：「工具不存在」类错误 = 客户端注册目录与服务端
                // 实际目录脱节（server 重启后目录变了 / 工具被移除改名 / 目录
                // 更新中瞬态）。处置：置目录陈旧旗标（下一轮 reconcile 同连接
                // 刷新目录对账）+ 立即重拉目录 + 原调用重试一次（重拉间隙目录
                // 落定的瞬态自愈；重试是最终态——成功回成功，仍失败回重试的
                // 错误，不循环不无限重试）。措辞匹配从宽（unknown tool / tool not
                // found / no such tool，大小写不敏感；code 不设卡——各 server
                // 取码不一，Go 测试服务器 -32602、规范示例同码但非硬约定），
                // 纯参数校验错误（"Invalid params"）不含措辞 = 不触发。
                if is_unknown_tool_error(err) {
                    tracing::debug!(
                        tool = %name,
                        "[McpClient] server reports unknown tool; marking stale, \
                         re-listing and retrying once"
                    );
                    self.tools_stale
                        .store(true, std::sync::atomic::Ordering::Relaxed);
                    // 重拉目录（best-effort：失败只 debug 留痕，不掩盖原错误，
                    // 重试照做——server 侧目录状态不依赖我方 list 结果）。
                    if let Err(e) = self.list_tools().await {
                        tracing::debug!("[McpClient] re-list after unknown-tool error failed: {e}");
                    }
                    let id2 = self.alloc_id();
                    let retry = TransportRequest {
                        jsonrpc: JSONRPC_VERSION.to_string(),
                        id: Some(serde_json::Value::Number(id2.into())),
                        method: "tools/call".to_string(),
                        // clone 而非 move：params 保留给外层 MRTR 循环（B70
                        // 重试与 MRTR 重试是正交机制，重试响应若回
                        // input_required / task 受理仍由外层承接）。
                        params: Some(params.clone()),
                    };
                    let retry_resp = self.send_request_raw(retry).await?;
                    if let Some(retry_err) = &retry_resp.error {
                        return Err(ClientError::Server(retry_err.clone()));
                    }
                    match Self::resolve_call_response(retry_resp)? {
                        ToolCallOutcome::Completed(result) => return Ok(result),
                        ToolCallOutcome::InputRequired(info) => {
                            params = self.build_input_retry_params(params, info).await?;
                            continue;
                        }
                        ToolCallOutcome::TaskCreated(view) => {
                            return self.drive_task(name, view, started).await;
                        }
                    }
                }
                // B63：required 工具在未协商任务面的 server 上被拒（-32601
                // method-not-found / -32600）——错误文案补启用指引，模型与
                // 用户一眼看到根因。
                if !use_task
                    && task_support == Some(TaskSupport::Required)
                    && matches!(err.code, -32600 | -32601)
                {
                    let mut enriched = err.clone();
                    enriched.message = format!(
                        "{} (tool declares execution.taskSupport=required; enable \
                         `tasks` on the MCP server config to allow task-augmented calls)",
                        err.message
                    );
                    return Err(ClientError::Server(enriched));
                }
                return Err(ClientError::Server(err.clone()));
            }

            // 缺陷 19：结果形状非法此前静默成空成功（content 空 +
            // is_error=false），LLM 拿到空工具输出无从排查。响亮报错
            // （resolve_call_response 单一解析入口：正常臂与 B70 重试臂同源，
            // 不得漂移）。
            match Self::resolve_call_response(resp)? {
                ToolCallOutcome::Completed(result) => return Ok(result),
                ToolCallOutcome::InputRequired(info) => {
                    params = self.build_input_retry_params(params, info).await?;
                }
                ToolCallOutcome::TaskCreated(view) => {
                    if !use_task {
                        // 规范：接收方不声明 task 能力时正常处理并忽略 task
                        // 元数据——本仓对 opt-in 外的任务形态响亮报错而非
                        // 静默忽略（静默忽略会把「工具没跑」伪装成「跑了」，
                        // 比失败更难排查；响亮报错同时把启用路径指给用户）。
                        return Err(ClientError::ResponseParse(format!(
                            "plain tools/call returned a task result without the \
                             client requesting task augmentation (taskId '{}'); \
                             enable `tasks` on this MCP server config to opt in",
                            view.task_id
                        )));
                    }
                    return self.drive_task(name, view, started).await;
                }
            }
        }

        Err(ClientError::ResponseParse(format!(
            "tools/call kept answering input_required for \
             {MAX_INPUT_REQUIRED_ROUNDS} rounds; giving up"
        )))
    }

    /// `tasks/get`（默认超时）。
    async fn fetch_task(&mut self, task_id: &str) -> ClientResult<TaskView> {
        let timeout_ms = self.request_timeout_ms;
        self.fetch_task_timed(task_id, timeout_ms).await
    }

    async fn fetch_task_timed(&mut self, task_id: &str, timeout_ms: u64) -> ClientResult<TaskView> {
        let resp = self
            .send_request_timed(
                METHOD_TASKS_GET,
                Some(serde_json::json!({ "taskId": task_id })),
                timeout_ms,
            )
            .await?;
        if let Some(err) = resp.error {
            return Err(ClientError::Server(err));
        }
        let raw = resp.result.unwrap_or_else(|| serde_json::json!({}));
        crate::tasks::parse_task(&raw).map_err(ClientError::ResponseParse)
    }

    /// 任务轮询驱动：句柄 → 五态循环 → 工具结果（或响亮错误）。
    ///
    /// - 先记日志（句柄先持久化再使用）。
    /// - `working` → 按轮询间隔睡 → `tasks/get`。
    /// - `input_required` → `tasks/result` 阻塞到终态（server 的
    ///   elicitation 在同一响应流上实时应答，等用户的时间经等待时钟从
    ///   预算扣除）；取数报错限速回落轮询。
    /// - 终态 → [`Self::finish_terminal_task`]。
    /// - 预算 / 轮数触顶 → [`Self::abandon_task`]（尽力协作取消 + 响亮）。
    async fn drive_task(
        &mut self,
        tool_name: &str,
        mut task: TaskView,
        started: Instant,
    ) -> ClientResult<ToolCallResult> {
        let cfg = self.task_support_config();
        let budget_ms = effective_poll_budget_ms(&cfg, task.ttl);
        self.journal_created(tool_name, &task).await;

        let mut round: u64 = 0;
        loop {
            if task.status.is_terminal() {
                let remaining_ms = self.task_budget_left_ms(budget_ms, started);
                return self.finish_terminal_task(task, remaining_ms).await;
            }

            let remaining_ms = self.task_budget_left_ms(budget_ms, started);
            if remaining_ms < MIN_RESULT_WAIT_MS {
                return self
                    .abandon_task(&task, "task polling wall-clock budget exhausted")
                    .await;
            }
            round += 1;
            if cfg.max_poll_rounds > 0 && round > cfg.max_poll_rounds as u64 {
                return self
                    .abandon_task(
                        &task,
                        &format!("poll round limit {} exceeded", cfg.max_poll_rounds),
                    )
                    .await;
            }

            if task.status == TaskStatus::InputRequired {
                // 阻塞取数（规范：非终态时 tasks/result 阻塞到终态；
                // input_required 期间 server 的输入请求在同一响应流上送达）。
                let remaining_ms = self.task_budget_left_ms(budget_ms, started);
                match self
                    .send_request_timed(
                        METHOD_TASKS_RESULT,
                        Some(serde_json::json!({ "taskId": task.task_id })),
                        remaining_ms.max(MIN_RESULT_WAIT_MS),
                    )
                    .await
                {
                    Ok(resp) if resp.error.is_none() => {
                        return match Self::resolve_call_response(resp) {
                            Ok(ToolCallOutcome::Completed(result)) => {
                                // 规范（工具调用）：isError:true 的结果 = 任务
                                // `failed`；正常结果 = `completed`。
                                let status = if result.is_error {
                                    TaskStatus::Failed
                                } else {
                                    TaskStatus::Completed
                                };
                                self.journal_terminal(&task.task_id, status).await;
                                Ok(result)
                            }
                            Ok(_) => {
                                // input_required/任务句柄形态从取数口再回来 =
                                // server 违规（终态才给结果）。
                                self.journal_terminal(&task.task_id, TaskStatus::Cancelled)
                                    .await;
                                Err(ClientError::ResponseParse(format!(
                                    "tasks/result for task '{}' returned a non-final \
                                     result shape (input_required/task)",
                                    task.task_id
                                )))
                            }
                            Err(e) => {
                                self.journal_terminal(&task.task_id, TaskStatus::Cancelled)
                                    .await;
                                Err(e)
                            }
                        };
                    }
                    Ok(resp) => {
                        // tasks/result 回 JSON-RPC 错误：限速后查一次状态重新
                        // 定夺（任务可能已终态/已回收），不循环硬冲。
                        let err = resp.error.unwrap();
                        tracing::warn!(
                            task_id = %task.task_id,
                            code = err.code,
                            message = %err.message,
                            "[McpClient] tasks/result errored; re-syncing task state"
                        );
                        tokio::time::sleep(Duration::from_millis(resolve_poll_interval(
                            &cfg,
                            task.poll_interval_ms,
                        )))
                        .await;
                        match self.fetch_task(&task.task_id).await {
                            Ok(updated) => task = updated,
                            Err(e) => {
                                self.journal_terminal(&task.task_id, TaskStatus::Cancelled)
                                    .await;
                                return Err(e);
                            }
                        }
                    }
                    Err(e) => {
                        // 传输层错误（超时/断链）：限速回落轮询——下一轮
                        // tasks/get 重新定状态；预算继续走，不会无限兜。
                        tracing::warn!(
                            task_id = %task.task_id,
                            error = %e,
                            "[McpClient] tasks/result transport error; falling back to polling"
                        );
                        tokio::time::sleep(Duration::from_millis(resolve_poll_interval(
                            &cfg,
                            task.poll_interval_ms,
                        )))
                        .await;
                        match self.fetch_task(&task.task_id).await {
                            Ok(updated) => task = updated,
                            Err(e2) => {
                                self.journal_terminal(&task.task_id, TaskStatus::Cancelled)
                                    .await;
                                return Err(e2);
                            }
                        }
                    }
                }
                continue;
            }

            // working：按轮询间隔睡后取状态。
            let interval = resolve_poll_interval(&cfg, task.poll_interval_ms);
            tokio::time::sleep(Duration::from_millis(interval)).await;
            match self.fetch_task(&task.task_id).await {
                Ok(updated) => task = updated,
                Err(e) => {
                    self.journal_terminal(&task.task_id, TaskStatus::Cancelled)
                        .await;
                    return Err(e);
                }
            }
        }
    }

    /// 终态取数：completed/failed → `tasks/result` 拿底层结局（isError:true
    /// 按工具结果语义回上层，模型看到失败文本）；cancelled → 取消错误；
    /// 任务在取数前被 server 回收（-32602）时 failed 臂回落 statusMessage
    /// 合成错误结果（规范：statusMessage SHOULD 带诊断）。
    ///
    /// `result_timeout_ms` 由调用方给定（BUG-20270101-022）：drive 路径传
    /// 任务预算剩余（budget=0 的「不限」语义保留——用户显式意志）；resume
    /// 路径传 sweep 有界超时（与状态探测同界——sweep 持共享 client 锁
    /// 全程，取数永挂 = 该 server 工具面砖化）。
    async fn finish_terminal_task(
        &mut self,
        task: TaskView,
        result_timeout_ms: u64,
    ) -> ClientResult<ToolCallResult> {
        match task.status {
            TaskStatus::Cancelled => {
                self.journal_terminal(&task.task_id, TaskStatus::Cancelled)
                    .await;
                Err(ClientError::TaskCancelled(task.task_id))
            }
            TaskStatus::Working | TaskStatus::InputRequired => {
                Err(ClientError::ResponseParse(format!(
                    "task '{}' reported non-terminal status in the terminal fetch path",
                    task.task_id
                )))
            }
            TaskStatus::Completed | TaskStatus::Failed => {
                let remaining_ms = result_timeout_ms.max(MIN_RESULT_WAIT_MS);
                match self
                    .send_request_timed(
                        METHOD_TASKS_RESULT,
                        Some(serde_json::json!({ "taskId": task.task_id })),
                        remaining_ms,
                    )
                    .await
                {
                    Ok(resp) if resp.error.is_none() => match Self::resolve_call_response(resp) {
                        Ok(ToolCallOutcome::Completed(result)) => {
                            self.journal_terminal(&task.task_id, task.status).await;
                            Ok(result)
                        }
                        Ok(_) => {
                            self.journal_terminal(&task.task_id, task.status).await;
                            Err(ClientError::ResponseParse(format!(
                                "tasks/result for terminal task '{}' returned a \
                                     non-final result shape",
                                task.task_id
                            )))
                        }
                        Err(e) => {
                            self.journal_terminal(&task.task_id, task.status).await;
                            Err(e)
                        }
                    },
                    Ok(resp) => {
                        let err = resp.error.unwrap();
                        if err.code == -32602 && task.status == TaskStatus::Failed {
                            // 任务已回收：statusMessage 是仅存的诊断来源。
                            let msg = task
                                .status_message
                                .clone()
                                .unwrap_or_else(|| err.message.clone());
                            self.journal_terminal(&task.task_id, TaskStatus::Failed)
                                .await;
                            return Ok(ToolCallResult::err(format!(
                                "MCP task '{}' failed: {msg}",
                                task.task_id
                            )));
                        }
                        self.journal_terminal(&task.task_id, task.status).await;
                        Err(ClientError::Server(err))
                    }
                    Err(e) => {
                        self.journal_terminal(&task.task_id, task.status).await;
                        Err(e)
                    }
                }
            }
        }
    }

    /// 预算/轮数触顶的放弃路径：尽力协作取消（能力在场才发），记终态，
    /// 响亮报错——绝不把「没跑完的任务」静默包装成空成功。
    async fn abandon_task(
        &mut self,
        task: &TaskView,
        reason: &str,
    ) -> ClientResult<ToolCallResult> {
        let supports_cancel = self
            .task_support
            .as_ref()
            .is_some_and(|s| s.negotiated.supports_cancel);
        if supports_cancel {
            match self
                .send_request(
                    METHOD_TASKS_CANCEL,
                    Some(serde_json::json!({ "taskId": task.task_id })),
                )
                .await
            {
                Ok(resp) if resp.error.is_none() => {}
                Ok(resp) => {
                    let err = resp.error.unwrap();
                    tracing::warn!(
                        task_id = %task.task_id,
                        code = err.code,
                        "[McpClient] task cancellation rejected by server during abandon"
                    );
                }
                Err(e) => {
                    tracing::warn!(
                        task_id = %task.task_id,
                        error = %e,
                        "[McpClient] task cancellation failed during abandon"
                    );
                }
            }
        }
        self.journal_terminal(&task.task_id, TaskStatus::Cancelled)
            .await;
        Err(ClientError::TaskPollExhausted {
            task_id: task.task_id.clone(),
            reason: reason.to_string(),
        })
    }

    /// 重启续轮询（B63）：崩溃/重启前未终态的任务逐条 `tasks/get`；终态
    /// → 取数（结果只进日志——没有会话可回灌）；仍 working → 留在日志等
    /// 下一次重启 / 7 天年龄线兜底；server 已无此任务（-32602）→ 记
    /// cancelled。时间盒 [`TaskSupportConfig::resume_sweep_budget_ms`]
    /// （0 = 每任务只查一次状态）。
    ///
    /// tasks 未协商（重启后 opt-in 关了 / server 换成无能力形态）= 句柄
    /// 永远续不下去，pending 全部记 cancelled + warn（早清早干净）。
    pub async fn resume_pending_tasks(&mut self) -> ClientResult<usize> {
        let Some(state) = self.task_support.as_ref() else {
            return Ok(0);
        };
        let cfg = state.cfg;
        let Some(journal) = state.journal.clone() else {
            return Ok(0);
        };
        self.ensure_initialized().await?;
        let pending = tokio::task::spawn_blocking(move || journal.pending_tasks())
            .await
            .map_err(|e| {
                ClientError::Io(std::io::Error::other(format!(
                    "task journal join failed: {e}"
                )))
            })?
            .map_err(ClientError::Io)?;
        if pending.is_empty() {
            return Ok(0);
        }
        if !self.tasks_available() {
            tracing::warn!(
                count = pending.len(),
                server = %self.server_label(),
                "[McpClient] tasks capability not negotiated; marking pending \
                 task journal entries cancelled"
            );
            for entry in &pending {
                self.journal_terminal(&entry.task_id, TaskStatus::Cancelled)
                    .await;
            }
            return Ok(pending.len());
        }
        let sweep_deadline = (cfg.resume_sweep_budget_ms > 0).then(|| {
            tokio::time::Instant::now() + Duration::from_millis(cfg.resume_sweep_budget_ms)
        });
        let now_ms = unix_now_ms();
        let mut resolved = 0usize;
        for entry in pending {
            if now_ms.saturating_sub(entry.created_at_ms) > PENDING_MAX_AGE_MS {
                tracing::warn!(
                    task_id = %entry.task_id,
                    "[McpClient] pending task journal entry is past the 7-day \
                     age line; marking cancelled"
                );
                self.journal_terminal(&entry.task_id, TaskStatus::Cancelled)
                    .await;
                resolved += 1;
                continue;
            }
            if sweep_deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                break;
            }
            let timeout_ms = match sweep_deadline {
                Some(d) => {
                    let now = tokio::time::Instant::now();
                    let left = if now >= d { Duration::ZERO } else { d - now };
                    self.request_timeout_ms
                        .min(left.as_millis() as u64)
                        .max(250)
                }
                None => self.request_timeout_ms,
            };
            match self.fetch_task_timed(&entry.task_id, timeout_ms).await {
                Ok(task) if task.status.is_terminal() => {
                    // BUG-20270101-022：终态取数与状态探测共用同一有界超时
                    // ——此前 budget=0 哨兵经 task_budget_left_ms 推导出
                    // u64::MAX，逃逸 sweep 预算（取数永挂 = sweep 持共享
                    // client 锁不释放，该 server 工具面排队砖化到重启）。
                    match self.finish_terminal_task(task, timeout_ms).await {
                        Ok(result) => {
                            tracing::info!(
                                task_id = %entry.task_id,
                                tool = %entry.tool,
                                content_items = result.content.len(),
                                is_error = result.is_error,
                                "[McpClient] pending task resolved on resume \
                                 (result logged only; no session to return to)"
                            );
                        }
                        Err(ClientError::TaskCancelled(_)) => {
                            tracing::info!(
                                task_id = %entry.task_id,
                                "[McpClient] pending task was cancelled on the \
                                 server; resolved on resume"
                            );
                        }
                        Err(e) => {
                            tracing::warn!(
                                task_id = %entry.task_id,
                                error = %e,
                                "[McpClient] pending task terminal fetch failed on resume"
                            );
                        }
                    }
                    resolved += 1;
                }
                Ok(_) => {
                    tracing::debug!(
                        task_id = %entry.task_id,
                        "[McpClient] pending task still running on server; left in journal"
                    );
                }
                Err(ClientError::Server(err)) if err.code == -32602 => {
                    tracing::warn!(
                        task_id = %entry.task_id,
                        "[McpClient] pending task no longer exists on server; \
                         marking cancelled"
                    );
                    self.journal_terminal(&entry.task_id, TaskStatus::Cancelled)
                        .await;
                    resolved += 1;
                }
                Err(e) => {
                    tracing::warn!(
                        task_id = %entry.task_id,
                        error = %e,
                        "[McpClient] pending task status fetch failed; left in journal"
                    );
                }
            }
        }
        Ok(resolved)
    }
}

#[async_trait]
impl Client for McpClient {
    async fn initialize(&mut self) -> ClientResult<InitializeResult> {
        self.do_initialize().await
    }

    async fn list_tools(&mut self) -> ClientResult<Vec<McpTool>> {
        self.ensure_initialized().await?;
        self.list_page("tools/list", "tools").await
    }

    async fn call_tool(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
    ) -> ClientResult<ToolCallResult> {
        // 既有路径（无任务意图）：任务面协商成功但工具未声明 taskSupport
        // = 不带 task 增强，行为与升级前字节一致（默认关零变化）。
        self.call_tool_inner(name, arguments, None).await
    }

    async fn list_resources(&mut self) -> ClientResult<Vec<Resource>> {
        self.ensure_initialized().await?;
        self.list_page("resources/list", "resources").await
    }

    async fn read_resource(&mut self, uri: &str) -> ClientResult<ResourceContent> {
        self.ensure_initialized().await?;

        let params = serde_json::json!({ "uri": uri });

        let resp = self.send_request("resources/read", Some(params)).await?;

        if let Some(err) = &resp.error {
            return Err(ClientError::Server(err.clone()));
        }

        // （缺陷 19 同类漏配）：结果此前静默
        // unwrap_or_default()——contents 缺失/空数组/条目非对象一律变成
        // uri 空 + text None 的空成功，调用方无从分辨「读到了空」与「响应
        // 形状非法」。对齐 tools/call / prompts/get：形状非法响亮报错
        // （result 键整体缺失保留同族 None→Default 约定）。
        let result = match resp.result {
            Some(v) => v,
            None => return Ok(ResourceContent::default()),
        };
        // BUG-20261128-029：多 content 时让丢弃可观测——ResourceContent 是
        // 单条目形态，异构 contents 无法合并进单条目；此前恒取 contents[0]
        // 静默丢余下条目，调用方会把「部分内容」当「全部内容」。
        if result
            .get("contents")
            .and_then(|c| c.as_array())
            .is_some_and(|a| a.len() > 1)
        {
            tracing::warn!(
                uri = %uri,
                "[McpClient] resources/read returned multiple content entries; \
                 only the first is returned (ResourceContent holds a single entry)"
            );
        }
        let entry = result
            .get("contents")
            .and_then(|c| c.get(0))
            .ok_or_else(|| {
                ClientError::ResponseParse(
                    "resources/read result: contents missing or empty".to_string(),
                )
            })?;
        let content: ResourceContent = serde_json::from_value(entry.clone()).map_err(|e| {
            ClientError::ResponseParse(format!("resources/read contents[0] parse failed: {e}"))
        })?;

        Ok(content)
    }

    async fn list_prompts(&mut self) -> ClientResult<Vec<Prompt>> {
        self.ensure_initialized().await?;
        self.list_page("prompts/list", "prompts").await
    }

    async fn get_prompt(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
    ) -> ClientResult<PromptResult> {
        self.ensure_initialized().await?;

        let params = serde_json::json!({
            "name": name,
            "arguments": arguments,
        });

        let resp = self.send_request("prompts/get", Some(params)).await?;

        if let Some(err) = &resp.error {
            return Err(ClientError::Server(err.clone()));
        }

        // 缺陷 19：同 tools/call——形状非法响亮报错不静默。
        let result: PromptResult = match resp.result {
            Some(v) => serde_json::from_value(v).map_err(|e| {
                ClientError::ResponseParse(format!("prompts/get result parse failed: {e}"))
            })?,
            None => PromptResult::default(),
        };

        Ok(result)
    }

    async fn close(&mut self) -> ClientResult<()> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.initialized = false;

        self.transport.close().await?;

        Ok(())
    }

    fn server_info(&self) -> Option<&ServerInfo> {
        self.server_info.as_ref()
    }

    fn is_connected(&self) -> bool {
        !self.closed && self.initialized && self.transport.is_connected()
    }

    fn tools_stale_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        self.tools_stale.clone()
    }

    async fn call_tool_with_task_support(
        &mut self,
        name: &str,
        arguments: serde_json::Value,
        task_support: TaskSupport,
    ) -> ClientResult<ToolCallResult> {
        self.call_tool_inner(name, arguments, Some(task_support))
            .await
    }

    /// 外层调用预算（adapter 超时闸的上界推导输入）：
    /// - 任务面未协商 → None（adapter 走自身 timeout，既有路径不变）；
    /// - 工具 forbidden → None（不会走任务，普通超时足够）；
    /// - 预算 0（不限）→ 30 天大常数（不能用 Duration::MAX——Instant 加法
    ///   溢出 panic）；
    /// - 否则 任务轮询预算 + 2×单请求超时 + 1s 余量（外层必须确定性后于
    ///   内层全链到点，否则外层先死、内层超时形同虚设）。
    fn call_budget(&self, tool: &McpTool) -> Option<std::time::Duration> {
        let negotiated = self
            .task_support
            .as_ref()
            .is_some_and(|s| s.negotiated.supports_tool_call);
        if !negotiated {
            return None;
        }
        if !TaskSupport::from_tool(tool).allows_task() {
            return None;
        }
        let budget_ms = effective_poll_budget_ms(&self.task_support_config(), None);
        let base = if budget_ms == 0 {
            30 * 24 * 3_600 * 1_000u64
        } else {
            budget_ms
        };
        let total = base + 2 * self.request_timeout_ms + 1_000;
        Some(Duration::from_millis(total))
    }

    fn wait_clock(&self) -> Option<std::sync::Arc<WaitClock>> {
        Some(self.wait_clock.clone())
    }

    async fn resume_pending_tasks(&mut self) -> ClientResult<usize> {
        // 同名 inherent 方法（本类型独有任务面）——显式路径消歧防递归。
        McpClient::resume_pending_tasks(self).await
    }
}

impl Default for McpClient {
    fn default() -> Self {
        Self::new(Box::new(crate::transport::MockTransport::new()))
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests;
