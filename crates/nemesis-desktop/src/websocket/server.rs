//! WebSocket server - Accepts connections from child processes.
//!
//! Provides authentication, message routing, and request-response
//! correlation. Runs on localhost with dynamically assigned port.
//!
//! Uses tokio-tungstenite for raw WebSocket connections with a simple
//! HTTP upgrade mechanism for accepting child connections.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{broadcast, oneshot};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tracing::{debug, info, warn};

use crate::websocket::dispatcher::Dispatcher;
use crate::websocket::protocol::Message;

/// Bounded wait for the WebSocket upgrade handshake and the authentication
/// message (BUG-20261128-036：升级段同样是对端可控 IO——静默 TCP 对端
/// （连上不发 HTTP upgrade 的本地探测/挂死子窗口）此前会永久钉住其
/// per-connection 任务)。A connection that never completes auth is dropped
/// instead of pinning its spawned per-connection task forever.
const AUTH_TIMEOUT: Duration = Duration::from_secs(10);

/// Bounded wait for each write-frame and the close-handshake sink (BUG-20261128-015
/// 同族收尾；对齐 nemesis-channels/nemesis-web 家族值 30s——挂死连接上
/// 收尾路径本身不能挂死）。BUG-20261128-036：单帧写本体此前无界——挂死
/// 子窗口（TCP 零窗口）上 tungstenite flush 永远 pending → 写循环楔死 →
/// mpsc(64) 满 → 读循环回发/call_child 级联永挂；现单帧写同盖本值。
const WS_WRITE_TIMEOUT_SECS: u64 = 30;

/// Error type for WebSocket server operations.
#[derive(Debug, thiserror::Error)]
pub enum WsServerError {
    #[error("connection not found")]
    ConnectionNotFound,
    #[error("call timeout")]
    CallTimeout,
    #[error("send timeout")]
    SendTimeout,
    #[error("{0}")]
    Other(String),
}

/// Represents a child process connection.
pub struct ChildConnection {
    /// Connection ID (matches the authentication key).
    pub id: String,
    /// Authentication key.
    pub key: String,
    /// Child process PID.
    pub child_pid: u32,
    /// Child ID from handshake.
    pub child_id: Option<String>,
    /// Connection-level dispatcher.
    pub dispatcher: Dispatcher,
    /// Send channel for outgoing messages.
    send_tx: tokio::sync::mpsc::Sender<String>,
    /// Whether the connection is closed.
    closed: Arc<std::sync::atomic::AtomicBool>,
}

impl ChildConnection {
    fn new(
        id: String,
        key: String,
        child_pid: u32,
        send_tx: tokio::sync::mpsc::Sender<String>,
    ) -> Self {
        Self {
            id,
            key,
            child_pid,
            child_id: None,
            dispatcher: Dispatcher::new(),
            send_tx,
            closed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        }
    }

    /// Send a raw string message to this connection.
    pub async fn send(&self, data: String) -> Result<(), String> {
        if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("connection closed".to_string());
        }
        self.send_tx
            .send(data)
            .await
            .map_err(|e| format!("send failed: {}", e))
    }

    /// Try to queue a message without awaiting.
    ///
    /// Bounded-queue-full / closed connection = honest immediate failure
    /// (BUG-20261128-036：读循环回发路径专用——await 形态会在写循环楔死后
    /// 把读循环一起挂死）。Mirrors [`Self::send`] with `try_send` semantics.
    pub fn try_send(&self, data: String) -> Result<(), String> {
        if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("connection closed".to_string());
        }
        self.send_tx
            .try_send(data)
            .map_err(|e| format!("send failed: {}", e))
    }

    /// Close the connection.
    pub fn close(&self) {
        self.closed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Check if the connection is closed.
    pub fn is_closed(&self) -> bool {
        self.closed.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// Key validation result.
#[derive(Debug, Clone)]
pub struct ValidatedKey {
    pub key: String,
    pub child_pid: u32,
    pub child_id: Option<String>,
    /// When this key was created.
    pub created_at: chrono::DateTime<chrono::Local>,
    /// When this key was last used (validated).
    pub used_at: Option<chrono::DateTime<chrono::Local>>,
}

/// Key generator for child process authentication.
pub struct KeyGenerator {
    keys: Mutex<HashMap<String, ValidatedKey>>,
}

impl Default for KeyGenerator {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyGenerator {
    pub fn new() -> Self {
        Self {
            keys: Mutex::new(HashMap::new()),
        }
    }

    /// Generate a new key for a child process.
    pub fn generate(&self, child_id: &str, child_pid: u32) -> String {
        let key = format!("{}-{}-{}", child_id, child_pid, uuid::Uuid::new_v4());

        self.keys.lock().insert(
            key.clone(),
            ValidatedKey {
                key: key.clone(),
                child_pid,
                child_id: Some(child_id.to_string()),
                created_at: chrono::Local::now(),
                used_at: None,
            },
        );
        key
    }

    /// Validate an authentication key.
    ///
    /// On success, updates the `used_at` timestamp.
    pub fn validate(&self, key: &str) -> Result<ValidatedKey, String> {
        let mut map = self.keys.lock();
        let entry = map.get_mut(key).ok_or_else(|| "invalid key".to_string())?;
        entry.used_at = Some(chrono::Local::now());
        Ok(entry.clone())
    }

    /// Remove a key.
    pub fn remove(&self, key: &str) {
        self.keys.lock().remove(key);
    }

    /// Revoke a specific key.
    ///
    /// Returns true if the key existed and was revoked, false if the key
    /// was not found.
    pub fn revoke(&self, key: &str) -> bool {
        self.keys.lock().remove(key).is_some()
    }

    /// Remove keys older than `max_age`.
    ///
    /// Returns the number of keys removed. Keys are considered expired
    /// based on their `created_at` timestamp.
    pub fn cleanup(&self, max_age: Duration) -> usize {
        // BUG-20261228-097：from_std 失败回落 chrono::Duration::MAX 会让
        // now-MAX 越出 chrono 表示域 panic（Sub checked expect）——回落改
        // 200 年界内值（语义不变：荒谬大 max_age = 不清任何键）。
        let cutoff = chrono::Local::now()
            - chrono::Duration::from_std(max_age).unwrap_or(chrono::Duration::days(365 * 200));
        let mut map = self.keys.lock();
        let before = map.len();
        map.retain(|_, v| v.created_at > cutoff);
        before - map.len()
    }
}

/// Shared server state behind Arc<Mutex> for Send-safe task sharing.
struct ServerState {
    /// Active connections.
    connections: HashMap<String, Arc<tokio::sync::Mutex<ChildConnection>>>,
    /// Pending request-response channels.
    pending: HashMap<String, oneshot::Sender<Message>>,
}

/// WebSocket server for parent-child process communication.
///
/// Listens on a dynamically assigned port on localhost. Authenticates
/// child connections via key-based handshake, then routes JSON-RPC
/// messages between parent and child processes.
pub struct WebSocketServer {
    /// Listening port.
    port: Arc<std::sync::atomic::AtomicU16>,
    /// Shared mutable state.
    state: Arc<Mutex<ServerState>>,
    /// Key generator.
    key_gen: Arc<KeyGenerator>,
    /// Server-level dispatcher.
    dispatcher: Dispatcher,
    /// Shutdown signal.
    shutdown_tx: broadcast::Sender<()>,
}

impl WebSocketServer {
    /// Create a new WebSocket server.
    pub fn new(key_gen: Arc<KeyGenerator>) -> Self {
        let (shutdown_tx, _) = broadcast::channel(1);
        Self {
            port: Arc::new(std::sync::atomic::AtomicU16::new(0)),
            state: Arc::new(Mutex::new(ServerState {
                connections: HashMap::new(),
                pending: HashMap::new(),
            })),
            key_gen,
            dispatcher: Dispatcher::new(),
            shutdown_tx,
        }
    }

    /// Start the WebSocket server on a dynamically assigned port.
    ///
    /// Binds to 127.0.0.1:0 and starts accepting connections in a background task.
    /// Returns the assigned port number.
    pub async fn start(&self) -> Result<u16, String> {
        info!("[WebSocketServer] Starting...");

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("bind failed: {}", e))?;

        let port = listener
            .local_addr()
            .map(|a| a.port())
            .map_err(|e| format!("get port: {}", e))?;

        self.port.store(port, std::sync::atomic::Ordering::SeqCst);

        info!("[WebSocketServer] Listening on 127.0.0.1:{}", port);

        // Spawn the accept loop
        let mut shutdown_rx = self.shutdown_tx.subscribe();
        let state = self.state.clone();
        let key_gen = self.key_gen.clone();

        tokio::spawn(async move {
            loop {
                let accept_result = tokio::select! {
                    result = listener.accept() => result,
                    _ = shutdown_rx.recv() => {
                        info!("[WebSocketServer] Accept loop shutting down");
                        return;
                    }
                };

                match accept_result {
                    Ok((stream, addr)) => {
                        debug!("[WebSocketServer] New connection from {}", addr);
                        // per-connection 处理必须 spawn——
                        // 旧实现内联 await auth，TCP 连上后不发数据的静默
                        // 客户端（挂死的子进程窗口/本地探测进程）会永久
                        // 冻结 accept 循环，锁死全部后续子窗口连接。
                        let state = state.clone();
                        let key_gen = key_gen.clone();
                        tokio::spawn(Self::handle_new_connection(stream, state, key_gen));
                    }
                    Err(e) => {
                        warn!("[WebSocketServer] Accept error: {}", e);
                        // accept 错误退避（BUG-20261122-019）：无退避的循环
                        // 在重置风暴下热自旋（子窗口 WS 端口同样会被本地
                        // 进程反复敲）。
                        tokio::time::sleep(nemesis_utils::accept_retry::accept_error_backoff(&e))
                            .await;
                    }
                }
            }
        });

        Ok(port)
    }

    /// Handle a new TCP connection: upgrade to WebSocket, authenticate, start read/write loops.
    ///
    /// Runs in its own spawned task: a stalled auth phase
    /// must never block the accept loop. The auth read is bounded by
    /// AUTH_TIMEOUT so connections that never complete authentication are
    /// dropped instead of pinning their task forever.
    async fn handle_new_connection(
        stream: TcpStream,
        state: Arc<Mutex<ServerState>>,
        key_gen: Arc<KeyGenerator>,
    ) {
        // 协议级消息/帧上限（BUG-20261203-039，nemesis-web 主 /ws 同款硬化
        // 同步到本面）：认证态机对入站帧是全量缓冲读——tungstenite 默认
        // 64MB 单消息 = 未认证连接的廉价放大器。本面 loopback-only（子窗口
        // UI 连接），威胁模型较弱，但收紧无害且与四升级面统一基线；UI 控
        // 制消息远低于 4MB。
        let ws_config = tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
            .max_message_size(Some(nemesis_utils::ws_first_auth::WS_MAX_MESSAGE_SIZE))
            .max_frame_size(Some(nemesis_utils::ws_first_auth::WS_MAX_FRAME_SIZE));
        // Upgrade to WebSocket（有界——BUG-20261128-036：升级段是对端可控
        // IO，静默 TCP 对端不能永久钉住本任务；AUTH_TIMEOUT 与鉴权段同盖）
        let ws_stream = match tokio::time::timeout(
            AUTH_TIMEOUT,
            tokio_tungstenite::accept_async_with_config(stream, Some(ws_config)),
        )
        .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                warn!("[WebSocketServer] WebSocket upgrade failed: {}", e);
                return;
            }
            Err(_) => {
                warn!(
                    "[WebSocketServer] WebSocket upgrade timed out ({}s): silent TCP peer",
                    AUTH_TIMEOUT.as_secs()
                );
                return;
            }
        };

        let (ws_write, mut ws_read) = ws_stream.split();

        // Read the first message for authentication (bounded — see fn docs)
        let auth_msg = match tokio::time::timeout(AUTH_TIMEOUT, ws_read.next()).await {
            Ok(Some(Ok(WsMessage::Text(text)))) => text,
            _ => {
                warn!("[WebSocketServer] Auth message missing or timed out");
                return;
            }
        };

        let auth: serde_json::Value = match serde_json::from_str(&auth_msg) {
            Ok(v) => v,
            Err(e) => {
                warn!("[WebSocketServer] Auth JSON parse error: {}", e);
                return;
            }
        };

        let key = match auth.get("key").and_then(|v| v.as_str()) {
            Some(k) => k.to_string(),
            None => {
                warn!("[WebSocketServer] No key in auth message");
                return;
            }
        };

        // Validate the key
        let validated = match key_gen.validate(&key) {
            Ok(v) => v,
            Err(e) => {
                warn!("[WebSocketServer] Auth failed: {}", e);
                return;
            }
        };

        info!(
            "[WebSocketServer] Child authenticated: PID={}, ChildID={:?}",
            validated.child_pid, validated.child_id
        );

        // Create send/receive channels
        let (msg_tx, msg_rx) = tokio::sync::mpsc::channel::<String>(64);

        let mut conn = ChildConnection::new(
            validated.key.clone(),
            validated.key.clone(),
            validated.child_pid,
            msg_tx,
        );

        // Set child_id if available
        if let Some(ref child_id) = validated.child_id {
            conn.child_id = Some(child_id.clone());
        }

        let conn = Arc::new(tokio::sync::Mutex::new(conn));

        // Register connection by key and child_id
        {
            let mut s = state.lock();
            s.connections.insert(validated.key.clone(), conn.clone());
            if let Some(ref child_id) = validated.child_id {
                s.connections.insert(child_id.clone(), conn.clone());
            }
        }

        info!(
            "[WebSocketServer] Connection registered: UUID={}, ChildID={:?}",
            validated.key, validated.child_id
        );

        // Spawn write loop（泛型实现见 run_write_loop——duplex 回归锁用）
        let write_key = validated.key.clone();
        let write_conn = conn.clone();
        tokio::spawn(Self::run_write_loop(
            msg_rx, ws_write, write_conn, write_key,
        ));

        // Spawn read loop
        let read_key = validated.key.clone();
        let read_child_id = validated.child_id.clone();
        let read_state = state.clone();

        tokio::spawn(async move {
            while let Some(msg_result) = ws_read.next().await {
                match msg_result {
                    Ok(WsMessage::Text(text)) => {
                        let msg: Message = match serde_json::from_str(&text) {
                            Ok(m) => m,
                            Err(e) => {
                                debug!("[WebSocketServer] JSON decode error: {}", e);
                                continue;
                            }
                        };

                        if msg.jsonrpc != crate::websocket::protocol::VERSION {
                            debug!("[WebSocketServer] Non-protocol message ignored");
                            continue;
                        }

                        // Route message
                        if msg.is_response() {
                            // Route to pending channel
                            let msg_id = msg.id.clone();
                            if let Some(id) = msg_id {
                                let mut s = read_state.lock();
                                if let Some(tx) = s.pending.remove(&id) {
                                    let _ = tx.send(msg);
                                }
                            }
                        } else if msg.is_request() || msg.is_notification() {
                            // Get connection without holding the state lock across await
                            let conn_arc = {
                                let s = read_state.lock();
                                s.connections.get(&read_key).cloned()
                            };

                            if let Some(conn_arc) = conn_arc {
                                // Clone the dispatcher result before awaiting
                                let dispatch_result = {
                                    let guard = conn_arc.lock().await;
                                    guard.dispatcher.dispatch(&msg)
                                };

                                if msg.is_request()
                                    && let Ok(Some(resp_msg)) = dispatch_result
                                {
                                    let resp_str =
                                        serde_json::to_string(&resp_msg).unwrap_or_default();
                                    // BUG-20261128-036：回发必须 try_send（队
                                    // 列满/已关=诚实弃帧）——旧形态
                                    // guard.send().await 无界：写循环楔死后
                                    // mpsc 满，读循环挂在此处且持 conn 锁 →
                                    // 本连接消息处理与清理全部停摆，
                                    // call_child 级联永挂。对齐 client.rs
                                    // handle_message 同位点形态。
                                    let guard = conn_arc.lock().await;
                                    if let Err(e) = guard.try_send(resp_str) {
                                        warn!(
                                            "[WebSocketServer] Failed to queue dispatch response for {}: {}",
                                            read_key, e
                                        );
                                    }
                                }
                            }
                        }
                    }
                    Ok(WsMessage::Close(_)) => {
                        info!("[WebSocketServer] Close frame from {}", read_key);
                        break;
                    }
                    Err(e) => {
                        warn!("[WebSocketServer] Read error for {}: {}", read_key, e);
                        break;
                    }
                    _ => {}
                }
            }

            // Clean up connection
            {
                let mut s = read_state.lock();
                s.connections.remove(&read_key);
                if let Some(ref child_id) = read_child_id {
                    s.connections.remove(child_id);
                }
            }

            debug!("[WebSocketServer] Connection removed: {}", read_key);
        });
    }

    /// Per-connection write loop.
    ///
    /// 单帧写必须 bounded（BUG-20261128-036）：挂死子窗口（TCP 零窗口）上
    /// tungstenite flush 永远 pending——旧形态无界 `sink.send().await` 会把
    /// 本任务楔死，mpsc(64) 填满后读循环回发与 `call_child` 的 send 全部级联
    /// 永挂 + pending 条目泄漏。超时/失败同走 break：任务退出即 drop msg_rx，
    /// 所有阻塞中的 `send_tx.send().await` 立刻 Err 解楔；随后置位 closed
    /// 旗标让后续 `ChildConnection::send` 快速失败「connection closed」。
    /// 有界写纪律同 BUG-20261115-016 / BUG-20261128-015（本文件 close 臂
    /// 早已引用，单帧写本体此前漏盖）。泛型 S 服务生产 tungstenite sink 与
    /// duplex 回归锁（同 BUG-20261115-016 §四：真实挂起形态 Windows loopback
    /// 内核缓冲不可复现，必须 tokio 层确定性挂起）。
    ///
    /// 收尾 sink.close() 驱动 tungstenite 把 close 回帧冲出（客户端主动
    /// Close 场景回帧 auto-queue 在 additional 里，flush 才能写出），对端才能
    /// 完成 RFC 6455 §5.5.1 双向握手而非收到 TCP reset（BUG-20261128-015）。
    async fn run_write_loop<S>(
        mut msg_rx: tokio::sync::mpsc::Receiver<String>,
        mut sink: S,
        conn: Arc<tokio::sync::Mutex<ChildConnection>>,
        key: String,
    ) where
        S: futures_util::Sink<WsMessage> + Unpin,
        S::Error: std::fmt::Display,
    {
        while let Some(data) = msg_rx.recv().await {
            let sent = tokio::time::timeout(
                Duration::from_secs(WS_WRITE_TIMEOUT_SECS),
                sink.send(WsMessage::Text(data.into())),
            )
            .await;
            match sent {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    warn!("[WebSocketServer] Write error for {}: {}", key, e);
                    break;
                }
                Err(_) => {
                    warn!(
                        "[WebSocketServer] Write timeout ({}s) for {}: connection suspected hung, dropping queued writes",
                        WS_WRITE_TIMEOUT_SECS, key
                    );
                    break;
                }
            }
        }
        // 退出前置位 closed：后续 send/try_send 快速失败，不再入队死连接。
        conn.lock().await.close();
        let _ =
            tokio::time::timeout(Duration::from_secs(WS_WRITE_TIMEOUT_SECS), sink.close()).await;
        debug!("[WebSocketServer] Write loop ended for {}", key);
    }

    /// Stop the WebSocket server.
    pub fn stop(&self) {
        info!("[WebSocketServer] Stopping...");
        let _ = self.shutdown_tx.send(());

        // Clear all connections and pending
        {
            let mut s = self.state.lock();
            s.connections.clear();
            s.pending.clear();
        }
    }

    /// Get the listening port.
    pub fn get_port(&self) -> u16 {
        self.port.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Send a notification to a child process.
    ///
    /// Fire-and-forget: no response is expected.
    pub fn send_notification(
        &self,
        child_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Result<(), String> {
        let conn = {
            let s = self.state.lock();
            s.connections
                .get(child_id)
                .cloned()
                .ok_or("connection not found")?
        };

        let msg = Message::new_notification(method, params);
        let data = serde_json::to_string(&msg).map_err(|e| format!("marshal: {}", e))?;

        // Use try_lock to avoid blocking the calling thread
        match conn.try_lock() {
            Ok(guard) => guard
                .send_tx
                .try_send(data)
                .map_err(|e| format!("send failed: {}", e)),
            Err(_) => Err("connection busy".to_string()),
        }
    }

    /// Send a request to a child process and wait for the response.
    ///
    /// Registers a pending channel, sends the request, and awaits the
    /// response with a 30-second timeout.
    ///
    /// BUG-20261128-036：发送段的排队 `send().await` 由写循环的有界单帧写
    /// 背书——挂死连接上写循环超时退出（≤`WS_WRITE_TIMEOUT_SECS`）会置位
    /// closed 并 drop 队列接收端，阻塞中的排队 send 立刻 Err（pending 随即
    /// 清理）；本函数不再有裸无界 await。
    pub async fn call_child(
        &self,
        child_id: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Result<Message, WsServerError> {
        let conn = {
            let s = self.state.lock();
            s.connections
                .get(child_id)
                .cloned()
                .ok_or(WsServerError::ConnectionNotFound)?
        };

        let msg = Message::new_request(method, params);
        let msg_id = msg.id.clone().unwrap_or_default();

        let (tx, rx) = oneshot::channel();
        {
            let mut s = self.state.lock();
            s.pending.insert(msg_id.clone(), tx);
        }

        let data = serde_json::to_string(&msg).map_err(|e| WsServerError::Other(e.to_string()))?;

        // Send via connection
        {
            let guard = conn.lock().await;
            guard.send(data).await.map_err(|e| {
                let mut s = self.state.lock();
                s.pending.remove(&msg_id);
                WsServerError::Other(e)
            })?;
        }

        // Wait for response with timeout
        match tokio::time::timeout(Duration::from_secs(30), rx).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(_)) => {
                let mut s = self.state.lock();
                s.pending.remove(&msg_id);
                Err(WsServerError::Other("response channel dropped".to_string()))
            }
            Err(_) => {
                let mut s = self.state.lock();
                s.pending.remove(&msg_id);
                Err(WsServerError::CallTimeout)
            }
        }
    }

    /// Register a server-level request handler.
    pub fn register_handler<F>(&self, method: &str, handler: F)
    where
        F: Fn(&Message) -> Result<Message, String> + Send + Sync + 'static,
    {
        self.dispatcher.register(method, handler);
    }

    /// Register a server-level notification handler.
    pub fn register_notification_handler<F>(&self, method: &str, handler: F)
    where
        F: Fn(&Message) + Send + Sync + 'static,
    {
        self.dispatcher.register_notification(method, handler);
    }

    /// Get a reference to the server-level dispatcher (for advanced use).
    pub fn dispatcher(&self) -> &Dispatcher {
        &self.dispatcher
    }

    /// Get a connection by child ID.
    pub fn get_connection(
        &self,
        child_id: &str,
    ) -> Option<Arc<tokio::sync::Mutex<ChildConnection>>> {
        self.state.lock().connections.get(child_id).cloned()
    }

    /// Remove a connection.
    pub fn remove_connection(&self, child_id: &str) {
        let key = {
            let s = self.state.lock();
            s.connections
                .get(child_id)
                .and_then(|c| c.try_lock().map(|g| g.key.clone()).ok())
        };

        let mut s = self.state.lock();
        s.connections.remove(child_id);

        // Also remove by the connection's own key if different
        if let Some(key) = key {
            s.connections.remove(&key);
        }
    }

    /// Return the key generator.
    pub fn key_generator(&self) -> &Arc<KeyGenerator> {
        &self.key_gen
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod extra_tests;
#[cfg(test)]
mod s7_tests;
#[cfg(test)]
mod tests;
