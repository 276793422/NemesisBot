//! MCP client.
//!
//! Connects to an external MCP server process via a transport layer, using
//! newline-delimited JSON-RPC framing as defined by the MCP specification.

use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;

use crate::transport::{self, Transport, TransportError, TransportRequest};
use crate::types::*;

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
}

/// Result alias for client operations.
pub type ClientResult<T> = Result<T, ClientError>;

/// (devtool-upgrade)：单次 list 允许的最大翻页数——防御失控
/// 服务器（cursor 永不终止）。正常分页远用不满 32 页。
const MAX_LIST_PAGES: usize = 32;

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
}

impl McpClient {
    /// Create a new client with the given transport.
    ///
    /// The client is not connected until `initialize()` is called.
    pub fn new(transport: Box<dyn Transport>) -> Self {
        Self {
            transport,
            next_id: AtomicU64::new(1),
            closed: false,
            initialized: false,
            server_info: None,
            capabilities: None,
            protocol_version: None,
            request_timeout_ms: 30_000,
            tools_stale: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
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

        // Build initialize request.
        let init_params = serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {
                "tools": {},
                "resources": {},
                "prompts": {}
            },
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
        self.server_info = Some(result.server_info.clone());
        self.capabilities = Some(result.capabilities.clone());
        self.initialized = true;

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

        match self.send_request_raw(request).await {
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
                self.send_request_raw(retry).await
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
                self.send_request_raw(retry).await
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
        let transport_resp = self
            .transport
            .send(&request, self.request_timeout_ms)
            .await?;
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
        self.ensure_initialized().await?;

        let params = serde_json::json!({
            "name": name,
            "arguments": arguments,
        });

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
                    params: Some(params),
                };
                let retry_resp = self.send_request_raw(retry).await?;
                return if let Some(retry_err) = &retry_resp.error {
                    Err(ClientError::Server(retry_err.clone()))
                } else {
                    let result: ToolCallResult = match retry_resp.result {
                        Some(v) => serde_json::from_value(v).map_err(|e| {
                            ClientError::ResponseParse(format!(
                                "tools/call result parse failed: {e}"
                            ))
                        })?,
                        None => ToolCallResult::default(),
                    };
                    Ok(result)
                };
            }
            return Err(ClientError::Server(err.clone()));
        }

        // 缺陷 19：结果形状非法此前静默成空成功（content 空 +
        // is_error=false），LLM 拿到空工具输出无从排查。响亮报错。
        let result: ToolCallResult = match resp.result {
            Some(v) => serde_json::from_value(v).map_err(|e| {
                ClientError::ResponseParse(format!("tools/call result parse failed: {e}"))
            })?,
            None => ToolCallResult::default(),
        };

        Ok(result)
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
