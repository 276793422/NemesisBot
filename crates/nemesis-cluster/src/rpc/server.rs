//! RPC server - listens for incoming RPC requests from peers.
//!
//! Accepts TCP connections, optionally authenticates them, reads framed
//! RPC requests, routes them to registered handlers, and sends responses.
//! Mirrors Go's `rpc.Server` with auth token validation, connection
//! management, and handler registration per action.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use parking_lot::RwLock;
use tokio::net::TcpListener;
use tokio::sync::broadcast;

use crate::transport::conn::{TcpConn, TcpConnConfig, WireMessage};

// ---------------------------------------------------------------------------
// Handler trait
// ---------------------------------------------------------------------------

/// Handler function type for RPC actions.
/// Takes a JSON payload and returns a JSON result or error string.
pub type RpcHandlerFn =
    Box<dyn Fn(serde_json::Value) -> Result<serde_json::Value, String> + Send + Sync>;

// ---------------------------------------------------------------------------
// RpcServerConfig
// ---------------------------------------------------------------------------

/// Configuration for the RPC server.
#[derive(Debug, Clone)]
pub struct RpcServerConfig {
    /// Address to bind to (e.g. "0.0.0.0:21949").
    pub bind_address: String,
    /// Maximum number of concurrent connections.
    pub max_connections: usize,
    /// Timeout for sending responses.
    pub send_timeout: std::time::Duration,
    /// Idle connection timeout.
    pub idle_timeout: std::time::Duration,
}

impl Default for RpcServerConfig {
    fn default() -> Self {
        Self {
            bind_address: "0.0.0.0:21949".into(),
            max_connections: 100,
            send_timeout: std::time::Duration::from_secs(10),
            idle_timeout: std::time::Duration::from_secs(65 * 60),
        }
    }
}

// ---------------------------------------------------------------------------
// RpcServer
// ---------------------------------------------------------------------------

/// RPC server that processes incoming cluster requests over TCP.
///
/// Features:
/// - Binds a TCP listener on the configured address
/// - Authenticates connections with an optional auth token
/// - Routes requests to registered action handlers
/// - Manages connection lifecycle
pub struct RpcServer {
    config: RpcServerConfig,
    /// Handler map wrapped in Arc<RwLock> so that the accept loop and
    /// per-connection tasks share the **same** live map. Dynamic registration
    /// via `register_handler` is immediately visible to in-flight requests
    /// (matching Go's per-request handler map lookup).
    handlers: Arc<RwLock<HashMap<String, Arc<RpcHandlerFn>>>>,
    running: RwLock<bool>,
    auth_token: RwLock<String>,
    listener_port: RwLock<u16>,
    shutdown_tx: broadcast::Sender<()>,
    conn_count: Arc<AtomicUsize>,
    /// Handle to the accept loop task — aborted on stop() to release the TCP port immediately.
    accept_handle: RwLock<Option<tokio::task::JoinHandle<()>>>,
    /// 节点签名验签策略槽。Arc 槽穿透 accept_loop / roaming 受理臂
    /// （每请求现读 live 槽——装配晚于 start 也能生效，与 handler 表同一
    /// live 纪律；auth_token 的值快照语义不同，勿类比）。`None` = 子系统
    /// 未启用（dispatch 不验签，载荷照旧）。
    node_sig_policy: Arc<RwLock<Option<Arc<crate::roaming::node_sig::NodeSigPolicy>>>>,
}

impl RpcServer {
    /// Create a new RPC server with the given configuration.
    pub fn new(config: RpcServerConfig) -> Self {
        let (shutdown_tx, _) = broadcast::channel(1);
        let server = Self {
            config,
            handlers: Arc::new(RwLock::new(HashMap::new())),
            running: RwLock::new(false),
            auth_token: RwLock::new(String::new()),
            listener_port: RwLock::new(0),
            shutdown_tx,
            conn_count: Arc::new(AtomicUsize::new(0)),
            accept_handle: RwLock::new(None),
            node_sig_policy: Arc::new(RwLock::new(None)),
        };
        // Register defaults in constructor, not in start().
        // On first start: basic_handlers overwrite defaults → custom handlers overwrite defaults.
        // On restart: start() doesn't touch handlers → all custom handlers survive.
        server.register_default_handlers();
        server
    }

    /// Set the authentication token for RPC connections.
    /// When set, all connections must send the token as the first line.
    pub fn set_auth_token(&self, token: &str) {
        *self.auth_token.write() = token.to_string();
    }

    /// 注入节点签名验签策略（重复调用 = 覆盖，热生效——每请求现读
    /// live 槽，装配晚于 start 也可）。
    pub fn set_node_sig_policy(&self, policy: crate::roaming::node_sig::NodeSigPolicy) {
        *self.node_sig_policy.write() = Some(Arc::new(policy));
    }

    /// Register a handler for a specific RPC action.
    pub fn register_handler(&self, action: &str, handler: RpcHandlerFn) {
        tracing::info!(
            action = action,
            "[RpcServer] Handler registered for action: {}",
            action,
        );
        self.handlers
            .write()
            .insert(action.to_string(), Arc::from(handler));
    }

    /// Unregister a handler for a specific action.
    pub fn unregister_handler(&self, action: &str) {
        tracing::info!(
            action = action,
            "[RpcServer] Handler unregistered for action: {}",
            action,
        );
        self.handlers.write().remove(action);
    }

    /// Start the RPC server. Binds a TCP listener and starts the accept loop.
    pub async fn start(&self) -> Result<(), String> {
        {
            let running = self.running.read();
            if *running {
                return Err("server already running".into());
            }
        }

        // Bind TCP listener with SO_REUSEADDR to allow quick restarts.
        let socket = tokio::net::TcpSocket::new_v4()
            .map_err(|e| format!("failed to create socket: {}", e))?;
        socket
            .set_reuseaddr(true)
            .map_err(|e| format!("failed to set SO_REUSEADDR: {}", e))?;
        let addr: std::net::SocketAddr =
            self.config.bind_address.parse().map_err(|e| {
                format!("invalid bind address '{}': {}", self.config.bind_address, e)
            })?;
        socket
            .bind(addr)
            .map_err(|e| format!("failed to bind {}: {}", self.config.bind_address, e))?;
        let listener = socket
            .listen(128)
            .map_err(|e| format!("failed to listen on {}: {}", self.config.bind_address, e))?;

        let actual_port = listener
            .local_addr()
            .map_err(|e| format!("failed to get local addr: {}", e))?
            .port();

        *self.listener_port.write() = actual_port;
        *self.running.write() = true;

        tracing::info!(
            bind_address = %self.config.bind_address,
            port = actual_port,
            "[RpcServer] RPC server started"
        );

        // Start accept loop
        let shutdown_rx = self.shutdown_tx.subscribe();
        // Clone the Arc to share the live handler map with the accept loop.
        // Dynamic registration via `register_handler` is immediately visible.
        let handlers = Arc::clone(&self.handlers);
        let auth_token = self.auth_token.read().clone();
        let node_sig_slot = Arc::clone(&self.node_sig_policy);
        let max_conns = self.config.max_connections;
        let conn_count = Arc::clone(&self.conn_count);
        let idle_timeout = self.config.idle_timeout;
        let send_timeout = self.config.send_timeout;

        let handle = tokio::spawn(Self::accept_loop(
            listener,
            shutdown_rx,
            handlers,
            auth_token,
            node_sig_slot,
            max_conns,
            conn_count,
            idle_timeout,
            send_timeout,
        ));
        *self.accept_handle.write() = Some(handle);

        Ok(())
    }

    /// Stop the RPC server.
    ///
    /// Sends a shutdown signal and aborts the accept loop task to release
    /// the TCP port immediately (critical for clean restart).
    pub fn stop(&self) -> Result<(), String> {
        {
            let running = self.running.read();
            if !*running {
                return Err("server not running".into());
            }
        }
        *self.running.write() = false;
        let _ = self.shutdown_tx.send(());
        // Abort the accept loop task — this immediately drops the TcpListener,
        // releasing the port. Without this, the async task may not have processed
        // the shutdown signal yet when start() tries to rebind.
        if let Some(handle) = self.accept_handle.write().take() {
            handle.abort();
        }
        tracing::info!("[RpcServer] RPC server stopped");
        Ok(())
    }

    /// Check if the server is running.
    pub fn is_running(&self) -> bool {
        *self.running.read()
    }

    /// Get the actual port the server is listening on.
    pub fn port(&self) -> u16 {
        *self.listener_port.read()
    }

    /// Get the number of active connections.
    pub fn connection_count(&self) -> usize {
        self.conn_count.load(Ordering::Relaxed)
    }

    /// Get the bind address.
    pub fn bind_address(&self) -> &str {
        &self.config.bind_address
    }

    // -----------------------------------------------------------------------
    // Accept loop
    // -----------------------------------------------------------------------

    async fn accept_loop(
        listener: TcpListener,
        mut shutdown_rx: broadcast::Receiver<()>,
        handlers: Arc<RwLock<HashMap<String, Arc<RpcHandlerFn>>>>,
        auth_token: String,
        node_sig_slot: Arc<RwLock<Option<Arc<crate::roaming::node_sig::NodeSigPolicy>>>>,
        max_conns: usize,
        conn_count: Arc<AtomicUsize>,
        idle_timeout: std::time::Duration,
        send_timeout: std::time::Duration,
    ) {
        loop {
            tokio::select! {
                accept_result = listener.accept() => {
                    match accept_result {
                        Ok((stream, remote_addr)) => {
                            // 原子预留槽位（fetch_add 后判满，超限即回吐）：
                            // 旧的 load→check→fetch_add 是 check-then-act，
                            // 并发连接窗口内可超卖 max_connections。
                            if conn_count.fetch_add(1, Ordering::Relaxed) >= max_conns {
                                conn_count.fetch_sub(1, Ordering::Relaxed);
                                tracing::warn!(
                                    remote = %remote_addr,
                                    "[RpcServer] Rejecting connection: max_conns reached"
                                );
                                drop(stream);
                                continue;
                            }

                            tracing::info!(remote = %remote_addr, "[RpcServer] Accepted RPC connection");

                            let handlers = Arc::clone(&handlers);
                            let auth_token = auth_token.clone();
                            let node_sig_slot = Arc::clone(&node_sig_slot);
                            let conn_count = Arc::clone(&conn_count);

                            tokio::spawn(async move {
                                // BUG-20261125-013：槽位释放必须 panic-safe——
                                // 旧形态 `handle_connection(...).await; fetch_sub`
                                // 顺序结构里，handler（`dispatch_wire_request`
                                // 直接调 `RpcHandlerFn`，无 catch_unwind）panic
                                // 会撕掉本任务、跳过 fetch_sub：conn_count 泄漏
                                // +1，同 peer 重放同型 panic 爬到 max_conns 后
                                // accept 闸拒绝一切新连接（RPC 服务静默锁死到
                                // 重启）。Drop guard 在正常退出与 unwind 双路径
                                // 释放槽位。
                                struct ConnSlotGuard(Arc<std::sync::atomic::AtomicUsize>);
                                impl Drop for ConnSlotGuard {
                                    fn drop(&mut self) {
                                        self.0.fetch_sub(1, Ordering::Relaxed);
                                    }
                                }
                                let _slot = ConnSlotGuard(Arc::clone(&conn_count));
                                Self::handle_connection(
                                    stream,
                                    remote_addr.to_string(),
                                    handlers,
                                    auth_token,
                                    node_sig_slot,
                                    idle_timeout,
                                    send_timeout,
                                )
                                .await;
                            });
                        }
                        Err(e) => {
                            tracing::error!(error = %e, "[RpcServer] Accept error");
                            // accept 错误退避（BUG-20261122-019）：无退避的
                            // select 臂在重置风暴下热自旋。
                            tokio::time::sleep(
                                nemesis_utils::accept_retry::accept_error_backoff(&e),
                            )
                            .await;
                        }
                    }
                }
                _ = shutdown_rx.recv() => {
                    tracing::info!("[RpcServer] RPC server accept loop shutting down");
                    break;
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Connection handling
    // -----------------------------------------------------------------------

    /// 入站连接的 [`TcpConnConfig`] 装配（TCP accept 与 roaming loopback
    /// 两路共用单点）：`idle_timeout` / `send_timeout` / `auth_token` 三参数
    /// 从 [`RpcServerConfig`] 同源透传。空 token = None（明文帧，无鉴权）。
    fn inbound_conn_config(
        address: String,
        auth_token: String,
        idle_timeout: std::time::Duration,
        send_timeout: std::time::Duration,
    ) -> TcpConnConfig {
        TcpConnConfig {
            address,
            idle_timeout,
            send_timeout,
            auth_token: if auth_token.is_empty() {
                None
            } else {
                Some(auth_token)
            },
            ..Default::default()
        }
    }

    async fn handle_connection(
        stream: tokio::net::TcpStream,
        remote_addr: String,
        handlers: Arc<RwLock<HashMap<String, Arc<RpcHandlerFn>>>>,
        auth_token: String,
        node_sig_slot: Arc<RwLock<Option<Arc<crate::roaming::node_sig::NodeSigPolicy>>>>,
        idle_timeout: std::time::Duration,
        send_timeout: std::time::Duration,
    ) {
        // Auth is enforced via AEAD frame encryption: when `auth_token` is
        // non-empty, TcpConn derives an AES-256-GCM key from it and decrypts
        // every inbound frame. A peer that does not share the token cannot
        // produce frames with a valid GCM tag, so its first byte stream is
        // rejected as a decrypt error in the read loop. No text-line auth
        // handshake is performed, eliminating the BufReader desync bug where
        // `read_line('\n')` could consume frame bytes past the newline.
        //
        // idle_timeout 接线：读循环空闲超时强制断链——
        // 半开连接（对端死亡无 FIN/RST）不再永久占用 conn_count 槽位，
        // 泄漏满 max_connections 拒绝一切新连接的瘫痪链从「无限窗口」
        // 收敛到「idle_timeout 窗口」。
        //
        // send_timeout 同样透传（BUG-20261124-026）：响应写回超时此前恒为
        // TcpConnConfig 默认 10s，本层配置字段声明了却从未生效。
        let config =
            Self::inbound_conn_config(remote_addr.clone(), auth_token, idle_timeout, send_timeout);

        let mut conn = TcpConn::new(stream, config);

        if let Err(e) = conn.start().await {
            tracing::error!(remote = %remote_addr, error = %e, "[RpcServer] Failed to start TcpConn");
            return;
        }

        // Process incoming messages — frames are already decrypted by TcpConn's
        // read loop, so `wire_msg` is the plaintext WireMessage.
        loop {
            match conn.receive().await {
                Some(wire_msg) => {
                    if wire_msg.msg_type == "request" {
                        // policy 每请求现读 live 槽（装配/热改即见）。
                        let node_sig = node_sig_slot.read().clone();
                        Self::handle_request(&conn, &wire_msg, &handlers, node_sig.as_deref())
                            .await;
                    }
                }
                None => {
                    tracing::debug!(remote = %remote_addr, "[RpcServer] Connection closed");
                    break;
                }
            }
        }

        conn.close();
    }

    // -----------------------------------------------------------------------
    // iroh 入站连接桥（QUIC 插件化）
    // -----------------------------------------------------------------------

    /// 装配漫游入站受理臂（QUIC 插件化）：挂桥漏斗（插件 accept iroh
    /// 连接 → notify_incoming → mpsc）+ spawn 消费循环（逐条
    /// [`Self::serve_roaming_loopback`]）。trust 闸在插件 accept 侧先行
    /// （trust.toml 语义镜像宿主旧 TrustBook——revoked 一票否决 → trusted
    /// 放行 → 默认拒，fail-closed）；抵达本臂的交接都已被插件放行。
    ///
    /// 幂等（重复装配 = 漏斗热替换，旧消费任务因旧 sender 全 drop 自然
    /// 退出）；需要 tokio runtime 上下文（setup_roaming 在 gateway runtime
    /// 内跑——缺席诚实 Err，不静默空转）。
    pub fn spawn_roaming_acceptor(&self) -> Result<(), String> {
        use crate::roaming::plugin_bridge::IncomingConn;
        use tokio::sync::mpsc;

        let (tx, mut rx) = mpsc::unbounded_channel::<IncomingConn>();
        crate::roaming::plugin_bridge::set_incoming_sink(Arc::new(
            move |incoming: &IncomingConn| {
                let _ = tx.send(incoming.clone());
            },
        ));

        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            crate::roaming::plugin_bridge::clear_incoming_sink();
            return Err("roaming 入站受理臂需要 tokio runtime 上下文".to_string());
        };

        // 快照受理参数（与旧 roaming_conn_handler 同口径：同一 handler 表
        // ——动态注册即见、同一 AEAD token、同一空闲超时、同一写回超时；
        // 节点签名策略槽为 Arc 快照——策略本体每请求现读）。
        let handlers = Arc::clone(&self.handlers);
        let auth_token = self.auth_token.read().clone();
        let node_sig_slot = Arc::clone(&self.node_sig_policy);
        let idle_timeout = self.config.idle_timeout;
        let send_timeout = self.config.send_timeout;
        handle.spawn(async move {
            while let Some(incoming) = rx.recv().await {
                let handlers = Arc::clone(&handlers);
                let auth_token = auth_token.clone();
                let node_sig_slot = Arc::clone(&node_sig_slot);
                tokio::spawn(Self::serve_roaming_loopback(
                    incoming,
                    handlers,
                    auth_token,
                    node_sig_slot,
                    idle_timeout,
                    send_timeout,
                ));
            }
            tracing::debug!("[RpcServer] roaming 入站受理循环退出（漏斗已摘除）");
        });
        Ok(())
    }

    /// 受理一条入站交接（QUIC 插件化）：插件已为该 iroh bi-stream 开了
    /// 一次性 loopback TCP 监听——本端 `TcpStream::connect(127.0.0.1:port)`
    /// 后既有帧管线照跑（`TcpConn` + `handle_request`，与 TCP accept 路径
    /// 零行为分叉）。连接中途失败 best-effort `close_conn` 收插件侧半开
    /// QUIC 连接。
    async fn serve_roaming_loopback(
        incoming: crate::roaming::plugin_bridge::IncomingConn,
        handlers: Arc<RwLock<HashMap<String, Arc<RpcHandlerFn>>>>,
        auth_token: String,
        node_sig_slot: Arc<RwLock<Option<Arc<crate::roaming::node_sig::NodeSigPolicy>>>>,
        idle_timeout: std::time::Duration,
        send_timeout: std::time::Duration,
    ) {
        let remote = format!("iroh:{}", incoming.remote_hex);
        let stream = match tokio::time::timeout(
            std::time::Duration::from_secs(5),
            tokio::net::TcpStream::connect(("127.0.0.1", incoming.port)),
        )
        .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                tracing::warn!(
                    remote = %remote,
                    port = incoming.port,
                    error = %e,
                    "[RpcServer] roaming loopback 交接连接失败（插件侧半开兜底关闭）"
                );
                crate::roaming::plugin_bridge::close_conn(incoming.conn_id).await;
                return;
            }
            Err(_) => {
                tracing::warn!(
                    remote = %remote,
                    port = incoming.port,
                    "[RpcServer] roaming loopback 交接连接超时（插件侧半开兜底关闭）"
                );
                crate::roaming::plugin_bridge::close_conn(incoming.conn_id).await;
                return;
            }
        };

        let config =
            Self::inbound_conn_config(remote.clone(), auth_token, idle_timeout, send_timeout);
        let mut tc = TcpConn::from_stream(stream, config, String::new(), remote.clone());
        if let Err(e) = tc.start().await {
            tracing::error!(
                remote = %remote,
                error = %e,
                "[RpcServer] Failed to start roaming TcpConn"
            );
            return;
        }
        while let Some(wire_msg) = tc.receive().await {
            if wire_msg.msg_type == "request" {
                let node_sig = node_sig_slot.read().clone();
                Self::handle_request(&tc, &wire_msg, &handlers, node_sig.as_deref()).await;
            }
        }
        tc.close();
    }

    // -----------------------------------------------------------------------
    // Request handling
    // -----------------------------------------------------------------------

    async fn handle_request<S>(
        conn: &TcpConn<S>,
        wire_msg: &WireMessage,
        handlers: &RwLock<HashMap<String, Arc<RpcHandlerFn>>>,
        node_sig: Option<&crate::roaming::node_sig::NodeSigPolicy>,
    ) where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        // 入站 INFO 在 dispatch_wire_request 内打（is_ping 门控降噪）——
        // 此处不再重复记录（曾导致每个非 ping 请求两条相同 INFO）。
        let resp = Self::dispatch_wire_request(wire_msg, handlers, node_sig).await;
        if let Err(e) = conn.send(&resp).await {
            tracing::error!(error = %e, "[RpcServer] Failed to send response");
        }
    }

    /// 二期（桥集群）：桥帧入口——外部收到集群 RPC 请求帧（经桥转来的
    /// `WireMessage`）喂进来，走与 TCP **完全相同**的 handler 链，返回响应
    /// 帧由调用方投递（TCP 路径写回同一 conn；桥路径封 `cluster_rpc` 帧
    /// 回上行）。零行为分叉——同一 action 在两条路径下结果逐字节一致。
    pub async fn handle_wire_message(&self, msg: WireMessage) -> WireMessage {
        let node_sig = self.node_sig_policy.read().clone();
        Self::dispatch_wire_request(&msg, &self.handlers, node_sig.as_deref()).await
    }

    /// 纯分发：请求帧 → 响应帧（不投递）。注入 `_rpc` 元数据 → 查 live
    /// handler 表 → 执行 → 写 cluster 审计日志 → 构造 response/error 帧。
    /// TCP 路径（[`Self::handle_request`]）与桥路径（
    /// [`Self::handle_wire_message`]）共用。
    async fn dispatch_wire_request(
        wire_msg: &WireMessage,
        handlers: &RwLock<HashMap<String, Arc<RpcHandlerFn>>>,
        node_sig: Option<&crate::roaming::node_sig::NodeSigPolicy>,
    ) -> WireMessage {
        // 入站请求结构校验（BUG-20261212-076）：`WireMessage::validate`
        // （version/id/from/to/action 非空）此前在 RPC 入站路径全仓零生产
        // 调用方——空 `from` 的请求会走完 mandate 闸（空 source 策略跳过）
        // → set_running → 真实执行（LLM 成本面）→ 回调与落盘因
        // source_node_id 空双双跳过 → 任务执行了、结果无人收（仅一条
        // ERROR 日志）。合法客户端全部经 `new_request` 构造（字段恒全，
        // 含 roaming 心跳 ping 裸帧路径），校验只拦 rogue/失配形态。
        // TCP 与桥两条入站路径同过本咽喉（单一收口）。
        if let Err(v) = wire_msg.validate() {
            tracing::warn!(
                action = %wire_msg.action,
                from = %wire_msg.from,
                id = %wire_msg.id,
                violation = %v,
                "[RpcServer] 入站请求结构校验拒绝"
            );
            return WireMessage::new_error(wire_msg, &v);
        }
        let action = &wire_msg.action;
        // ping 降噪（2026-11-14 审查发现 B）：健康探针（Online 节点每 tick
        // 一发）与 iroh 心跳保活（每会话每 interval 一发）都以 "ping" action
        // 高频过 dispatch——inbound/success 两条 INFO + 审计
        // write_cluster_log 全记会把 cluster_{date}.log 与 general 日志刷成
        // 心跳噪声（多节点长跑数千条/天），真实 RPC 审计信号被稀释。
        // 降噪只静音成功路径的周期性记录；错误路径（handler Err / 响应
        // 写回失败）照常 WARN/ERROR——诊断信号不丢。节点上线/下线的
        // 观测信号由 log_discovery（探针翻转/Marked Offline）承载。
        let is_ping = action.eq_ignore_ascii_case("ping");
        if !is_ping {
            tracing::info!(
                action = %action,
                from = %wire_msg.from,
                id = %wire_msg.id,
                "[RpcServer] Received RPC request"
            );
        }

        // Parse payload as JSON value
        let mut payload = wire_msg.payload.clone();

        // 节点签名验签（在 _rpc 注入前——签的是剥签名后的业务载荷）。
        // 签名键无条件摘除（handler 永不见 `_node_sig`）；policy 缺席 =
        // 子系统未启用（载荷照旧）。ping 免验：roaming 心跳保活是裸帧路径
        // （不过 client dispatch 咽喉），且 ping 无业务载荷、不触碰服务端
        // 拓扑状态（拓扑学习在 announce 面）——伪造 ping 效应上限 = 换
        // 一个 pong；require 验 ping 会打断心跳/探针活性链路（自伤）。
        // 健康探针走 client dispatch（带真 from），正常被签不被豁免。
        let sig_value = crate::roaming::node_sig::extract_sig(&mut payload);
        if let Some(policy) = node_sig
            && !is_ping
        {
            match policy.check(
                &wire_msg.from,
                &wire_msg.to,
                &wire_msg.id,
                &wire_msg.action,
                &payload,
                sig_value.as_ref(),
                crate::roaming::mandate::now_unix(),
            ) {
                Ok(()) => {}
                Err(v) => {
                    // 安全拒绝不降噪（限频只作用于 verify 模式钉存缺席的
                    // 放行面——拒绝本身逐条留痕）。
                    tracing::warn!(
                        action = %wire_msg.action,
                        from = %wire_msg.from,
                        id = %wire_msg.id,
                        violation = %v,
                        "[RpcServer] 节点签名校验拒绝"
                    );
                    return WireMessage::new_error(wire_msg, &v.to_string());
                }
            }
        }

        // Inject _rpc metadata before passing to handlers (matching Go's enhancePayload)
        if let Some(obj) = payload.as_object_mut() {
            let rpc_meta = serde_json::json!({
                "from": wire_msg.from,
                "to": wire_msg.to,
                "id": wire_msg.id,
            });
            obj.insert("_rpc".to_string(), rpc_meta);
        } else {
            // If payload is not an object, wrap it
            let mut map = serde_json::Map::new();
            map.insert(
                "_rpc".to_string(),
                serde_json::json!({
                    "from": wire_msg.from,
                    "to": wire_msg.to,
                    "id": wire_msg.id,
                }),
            );
            payload = serde_json::Value::Object(map);
        }

        // Look up handler — read-lock the live map so dynamically registered
        // handlers are immediately visible (matches Go's per-request lookup).
        // The read guard is explicitly dropped before any `.await` so the
        // future remains Send-safe.
        let no_handler;
        let handler = {
            let guard = handlers.read();
            match guard.get(action).cloned() {
                Some(h) => {
                    no_handler = false;
                    h
                }
                None => {
                    no_handler = true;
                    Arc::new(Box::new(|_payload| Ok(serde_json::Value::Null)) as RpcHandlerFn)
                }
            }
        }; // guard dropped here

        if no_handler {
            tracing::warn!(
                action = %action,
                from = %wire_msg.from,
                id = %wire_msg.id,
                "[RpcServer] No handler for action: {}",
                action,
            );
            return WireMessage::new_error(wire_msg, &format!("no handler for action: {}", action));
        }

        // Execute handler
        let handler_start = std::time::Instant::now();
        // BUG-20261207-001：sync handler 守卫 offload 单点——dispatch 内直调
        // 的全部 sync handler 跑在 server tokio worker 上，handler 可能内含
        // 睡眠退避重试/同步 IO/子进程等待（BUG-20261118-172 家族收口）；
        // ping（高频探针，handler 恒轻量）保持直跑免 block_in_place 开销。
        let result = if is_ping {
            handler(payload)
        } else {
            nemesis_utils::blocking::run_off_worker(|| handler(payload))
        };
        let handler_duration_ms = handler_start.elapsed().as_millis() as u64;

        // Log inbound RPC call to cluster_{date}.log for Dashboard audit trail.
        // Records every request handled by this node (diagnostics.*, peer_chat, etc.)
        // regardless of whether it goes through the cluster agent.
        // ping 不入审计（见上方 is_ping 注记——探针/心跳高频噪声）。
        if !is_ping {
            let success = result.is_ok();
            let mut fields = serde_json::json!({
                "direction": "inbound",
                "action": crate::cluster_log::audit_action_name(action),
                "source": wire_msg.from,
                "target": wire_msg.to,
                "request_id": wire_msg.id,
                "duration_ms": handler_duration_ms,
                "success": success,
            });
            if let Err(ref e) = result {
                fields["error"] = serde_json::Value::String(e.clone());
            }
            crate::cluster_log::write_cluster_log("rpc_call", fields);
        }

        // 构造响应帧（发送由调用方负责）。
        match result {
            Ok(value) => {
                if !is_ping {
                    tracing::info!(
                        action = %action,
                        from = %wire_msg.from,
                        id = %wire_msg.id,
                        "[RpcServer] Request handled successfully: action={}, from={}",
                        action,
                        wire_msg.from,
                    );
                }
                WireMessage::new_response(wire_msg, value)
            }
            Err(err) => {
                tracing::warn!(
                    action = %action,
                    from = %wire_msg.from,
                    id = %wire_msg.id,
                    error = %err,
                    "[RpcServer] Request handler returned error: action={}, from={}",
                    action,
                    wire_msg.from,
                );
                WireMessage::new_error(wire_msg, &err)
            }
        }
    }

    // -----------------------------------------------------------------------
    // Default handlers
    // -----------------------------------------------------------------------

    fn register_default_handlers(&self) {
        // Ping handler (lowercase to match Go's action names)
        self.register_handler(
            "ping",
            Box::new(|_payload| Ok(serde_json::json!({"status": "pong"}))),
        );

        // GetInfo handler
        self.register_handler(
            "get_info",
            Box::new(|_payload| {
                Ok(serde_json::json!({
                    "version": env!("CARGO_PKG_VERSION"),
                    "status": "online",
                }))
            }),
        );

        // GetCapabilities handler
        self.register_handler(
            "get_capabilities",
            Box::new(|_payload| {
                Ok(serde_json::json!({
                    "capabilities": ["cluster", "rpc"],
                }))
            }),
        );

        // ListActions handler — 动态枚举 handlers 容器（单一真相源）。
        // 旧实现硬编码 6 个名字，与后续覆盖注册（cluster tasks.rs / gateway）漂移：
        // hello、query_task_result、confirm_task_delivery 等真实 handler 从不出现。
        // 闭包持有同一 Arc 的克隆，任何 register_handler 立即反映到下一次查询。
        let handlers_snapshot = Arc::clone(&self.handlers);
        self.register_handler(
            "list_actions",
            Box::new(move |_payload| {
                let map = handlers_snapshot.read();
                let mut names: Vec<String> = map.keys().cloned().collect();
                names.sort();
                Ok(serde_json::json!({ "actions": names }))
            }),
        );

        // peer_chat default handler — placeholder that returns an ACK.
        //
        // **这不是遗漏。** 此默认桩会被两层覆盖：
        //   1. Cluster 启动时 `register_peer_chat_handlers()`（cluster.rs:1630）调用
        //      `build_peer_chat_handler()` 注册 ACK 桩，覆盖此默认桩。
        //   2. **gateway.rs:1189 用真正的 PeerChatHandler 再次覆盖**，做完整工作：
        //      提取 `payload._rpc.from`、自动注册未知节点、入队 ClusterTaskList 异步处理。
        //
        // gateway 通过 `cluster.register_rpc_handler("peer_chat",...)` 注册（不是直接
        // 调 `rpc_server.register_handler`），cluster 内部转发到 server。此默认桩仅在
        // 非 gateway 场景（轻量 cluster node）下生效。
        // **修改 peer_chat 行为的正确位置是 gateway.rs:1189，不是这里。**
        // 对应 Go 版本的 `registerPeerChatHandlers`，由 `SetRPCChannel` 在就绪后注册。
        self.register_handler("peer_chat", Box::new(|payload| {
            let task_id = payload
                .get("task_id")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            tracing::info!(task_id = %task_id, "[RpcServer] peer_chat request received (default handler)");
            Ok(serde_json::json!({
                "status": "accepted",
                "task_id": task_id,
            }))
        }));

        // peer_chat_callback default handler — placeholder that acknowledges receipt.
        //
        // **这不是遗漏。** 此默认桩会被两层覆盖：
        //   1. Cluster 启动时 `register_peer_chat_handlers()`（cluster.rs:1635）调用
        //      `build_callback_handler()` 注册桩，覆盖此默认桩。
        //   2. **gateway.rs:1250 用真正的 callback 路由 handler 再次覆盖**：路由到
        //      ClusterAgent（嵌套 cluster_rpc）、续行快照（cluster_continuation bus
        //      消息触发 AgentLoop 续行）、TaskManager（dashboard 发起的 peer_chat）。
        //
        // 此默认桩仅在非 gateway 场景（轻量 cluster node）下生效。
        // **修改 peer_chat_callback 行为的正确位置是 gateway.rs:1250，不是这里。**
        // 对应 Go 版本中 `SetRPCChannel` 注册的 callback handler。
        self.register_handler("peer_chat_callback", Box::new(|payload| {
            let task_id = payload
                .get("task_id")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            tracing::info!(task_id = %task_id, "[RpcServer] peer_chat_callback received (default handler)");
            Ok(serde_json::json!({
                "status": "received",
                "task_id": task_id,
            }))
        }));
    }

    // -----------------------------------------------------------------------
    // Synchronous frame-based handler (for backward compat and testing)
    // -----------------------------------------------------------------------

    /// Process a raw request synchronously. Used for testing without TCP.
    pub fn handle_request_sync(
        &self,
        action: &str,
        payload: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let handlers = self.handlers.read();
        let handler = match handlers.get(action) {
            Some(h) => Arc::clone(h),
            None => {
                tracing::warn!(
                    action = action,
                    "[RpcServer] No handler for sync request: action={}",
                    action,
                );
                return Err(format!("no handler for action: {}", action));
            }
        };
        drop(handlers);
        handler(payload)
    }
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod tests;

#[cfg(test)]
mod server_extra_tests;

#[cfg(test)]
mod cov_tests;
// trailing newline prevents the auto-formatter from collapsing the two mods
