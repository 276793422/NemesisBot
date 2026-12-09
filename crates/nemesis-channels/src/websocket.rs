//! WebSocket channel implementation.
//!
//! Standalone WebSocket server for external program integration.
//! Runs on a separate port (default 49001), supports single client connection,
//! simple JSON protocol for message exchange.
//!
//! S26 首帧认证：升级后客户端必须先发 `{"type":"auth","token":"..."}` 文本
//! 帧（协议核心单一真相源 `nemesis_utils::ws_first_auth`，与 nemesis-web
//! 三条 axum 升级面同一 wire 协议），通过回 `{"type":"auth_ok"}` 后才进入
//! 业务会话；引导态（空 token）任意/缺失 token 放行但仍须发 auth 帧。
//! 凭据不进 URL query（不落代理/访问日志）。
//!
//! Mirrors Go's `module/channels/websocket_channel.go`.

use async_trait::async_trait;
use chrono::Local;
use futures::{SinkExt, StreamExt};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::{
    Message,
    handshake::server::{Request, Response},
};
use tracing::{debug, info, warn};

use nemesis_types::channel::{InboundMessage, OutboundMessage};
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel, EventDedup};

/// WS 升级单连接墙钟上限：TCP 连上不发 HTTP 升级请求
/// 的静默连接（本地扫描/挂死客户端）按超时淘汰，不得永久冻结 accept 循环。
const WS_UPGRADE_TIMEOUT: tokio::time::Duration = tokio::time::Duration::from_secs(10);
/// 单帧写超时上限（秒）。BUG-20261115-016：半死客户端上无界写 await 会把
/// per-client writer 任务永久冻结（任务泄漏 + unbounded 队列积压），有界
/// 超时让 break/close 语义可达。家族值对齐 IRC WRITE_TIMEOUT_SECS。
const WS_WRITE_TIMEOUT_SECS: u64 = 30;

/// drive-by Origin 闸判定（BUG-20261130-093；策略单一真相源
/// `nemesis_utils::ws_origin::bootstrap_driveby_allowed`，与 nemesis-web
/// 三条升级面同源）：浏览器对 WS 握手不执行 CORS，引导凭据态（空/已知
/// 常量 token——本通道 onboard 默认形态即空 token）下校验 Origin×Host
/// 同源，恶意网页无法凭空值握手进本通道。非浏览器客户端（SDK/CLI 工具）
/// 不带 Origin 头 → 恒放行；正式凭据态闸关（token 即访问控制）。
fn driveby_origin_allowed(auth_token: &str, req: &Request) -> bool {
    let origin = req.headers().get("origin").and_then(|v| v.to_str().ok());
    let host = req.headers().get("host").and_then(|v| v.to_str().ok());
    nemesis_utils::ws_origin::bootstrap_driveby_allowed(auth_token, origin, host)
}

// ---------------------------------------------------------------------------
// Protocol types
// ---------------------------------------------------------------------------

/// Message sent from the client to the server.
#[derive(serde::Deserialize, Debug)]
struct ClientMessage {
    #[serde(rename = "type")]
    msg_type: String,
    #[serde(default)]
    content: String,
}

/// Message sent from the server to the client.
#[derive(serde::Serialize)]
struct ServerMessage {
    #[serde(rename = "type")]
    msg_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    timestamp: String,
}

impl ServerMessage {
    /// Returns current UTC time as ISO 8601 / RFC 3339 string (matches Go's `time.Time` JSON format).
    fn now_timestamp() -> String {
        Local::now().to_rfc3339()
    }

    fn message(role: &'static str, content: String) -> Self {
        Self {
            msg_type: "message",
            role: Some(role),
            content: Some(content),
            error: None,
            timestamp: Self::now_timestamp(),
        }
    }

    fn pong() -> Self {
        Self {
            msg_type: "pong",
            role: None,
            content: None,
            error: None,
            timestamp: Self::now_timestamp(),
        }
    }

    fn error_msg(err: impl ToString) -> Self {
        Self {
            msg_type: "error",
            role: None,
            content: None,
            error: Some(err.to_string()),
            timestamp: Self::now_timestamp(),
        }
    }
}

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// Configuration for the WebSocket channel.
///
/// Passed from `gateway.rs` → `ChannelInitConfig` → `WebSocketChannel::new()`.
/// SEC-002（BUG-20261111-068）：auth_token 脱敏（与 WebChannelConfig 同字段名
/// 隔壁结构，config 侧首审查轮只救了 web 通道）。
#[derive(Clone, Default)]
pub struct WebSocketChannelConfig {
    pub host: String,
    pub port: u16,
    pub path: String,
    pub auth_token: String,
    pub allow_from: Vec<String>,
    pub sync_to: Vec<String>,
}

crate::debug_redact::impl_redacted_debug!(WebSocketChannelConfig {
    plain { host, port, path, allow_from, sync_to }
    secret { auth_token }
});

// ---------------------------------------------------------------------------
// Active connection (send-queue pattern)
// ---------------------------------------------------------------------------

/// Holds the send-end of an mpsc channel connected to a spawned writer task.
/// The writer task owns the actual `SplitSink` and writes to the WebSocket.
struct ActiveConnection {
    send_tx: tokio::sync::mpsc::UnboundedSender<String>,
    client_id: String,
    /// 连接两个任务的 AbortHandle（[reader, writer]）。latest-wins 驱逐时
    /// abort 旧连接任务（对已结束任务 abort 是无害 no-op）；reader 正常退
    /// 出不 abort writer——走通道关闭的自然收尾，保住 close 帧握手。
    tasks: [tokio::task::AbortHandle; 2],
}

/// 连接 ID 序号：进程内单调，同纳秒两次生成也唯一。
static CLIENT_ID_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 生成连接 ID：`client_<纳秒>_<序号>`。
///
/// 此前为秒级时间戳（`as_secs`），同一秒内的断开重连（网络抖动/代理
/// 瞬断的自动重连是常态）生成相同 ID——而出站归属校验、
/// reader 断开清理都以 client_id 为连接身份依据，碰撞 = 身份混淆：
/// 旧连接的迟到回复被当作新连接的合法回复投递（串台防线失效）。
/// 纳秒 + 单调序号双保险，格式前缀 `client_` 保持不变（消费方全为
/// opaque 字符串比对，无解析方）。
fn generate_client_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = CLIENT_ID_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("client_{nanos}_{seq:04}")
}

// ---------------------------------------------------------------------------
// WebSocketChannel
// ---------------------------------------------------------------------------

/// Standalone WebSocket server channel.
///
/// Accepts one client at a time on `{host}:{port}{path}`. Inbound messages
/// are published to the message bus; outbound messages are written to the
/// connected WebSocket client via a send-queue.
///
/// 换槽语义（BUG-20261120-036）：新连接通过升级+鉴权+准入闸后 latest-wins
/// 驱逐旧连接（旧连接可能已死或完全静默——半开 TCP 无流量时旧形态的
/// 「占用即拒绝」会永久卡死通道槽，恢复只能重启 gateway）。
pub struct WebSocketChannel {
    base: Arc<BaseChannel>,
    config: WebSocketChannelConfig,
    bus_sender: tokio::sync::broadcast::Sender<InboundMessage>,
    /// Current active connection. `None` when no client is connected.
    /// Wrapped in `Arc` so the reader task can clear it on disconnect.
    active_conn: Arc<parking_lot::Mutex<Option<ActiveConnection>>>,
    /// Handle to the accept-loop task.
    accept_task: parking_lot::Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Handles to all reader tasks. Aborted on stop().
    reader_tasks: Arc<parking_lot::Mutex<Vec<tokio::task::JoinHandle<()>>>>,
    /// （web 通道同款）：已做过「目标会话不属于当前
    /// 连接」一次性 WARN 的 client_id 集合。断线重连后旧 chat_id 失效是
    /// 常态，逐条 WARN 刷屏无信息量——每目标只 WARN 一次，后续降 debug。
    /// BUG-20261209-010：改用 base::EventDedup（cap 1024 有界 FIFO）——
    /// 旧 HashSet insert-only 形态在长跑网关上逐重连无界积累（client_id
    /// 每连接新生成；BUG-20261205-007 reader_tasks 泄漏同族教训）。
    dead_targets: EventDedup,
}

impl WebSocketChannel {
    /// Creates a new `WebSocketChannel`.
    pub fn new(
        config: WebSocketChannelConfig,
        bus_sender: tokio::sync::broadcast::Sender<InboundMessage>,
    ) -> Self {
        let allow_from = config.allow_from.clone();
        Self {
            base: Arc::new(BaseChannel::with_allow_list("websocket", allow_from)),
            config,
            bus_sender,
            active_conn: Arc::new(parking_lot::Mutex::new(None)),
            accept_task: parking_lot::Mutex::new(None),
            reader_tasks: Arc::new(parking_lot::Mutex::new(Vec::new())),
            dead_targets: EventDedup::new(),
        }
    }

    /// （web 通道同款）：死目标会话一次性留痕——
    /// 同 client_id 首次 WARN（带恢复路径说明），之后 debug。返回是否
    /// 首次记录（测试探针）。
    fn note_dead_target(&self, target_id: &str, chat_id: &str) -> bool {
        let first = self.dead_targets.check_and_record(target_id);
        if first {
            warn!(
                client_id = %target_id,
                chat_id = %chat_id,
                "[WebSocketChannel] outbound target session is gone (client reconnected?); message kept in chat history only, further reports for this target downgraded to debug"
            );
        } else {
            debug!(
                client_id = %target_id,
                chat_id = %chat_id,
                "[WebSocketChannel] outbound target still gone; message kept in chat history only"
            );
        }
        first
    }
}

#[async_trait]
impl Channel for WebSocketChannel {
    fn name(&self) -> &str {
        self.base.name()
    }

    async fn start(&self) -> Result<()> {
        // 幂等双启守卫（BUG-20261126-108，BUG-20261126-107 家族纪律）：
        // 固定端口双启第二次 bind AddrInUse → start() 误报「启动失败」而
        // 通道实际健康（第一次 listener 在跑），调用方按 Err 处置可能误停
        // 健康通道。BUG-20261125-019 曾以「撞墙报错方向安全」豁免本通道，
        // 107 以 wechat/wecom 同形态（固定端口 AddrInUse 也修）翻案豁免
        // 口径——本通道是 107 横扫清单盲区（表内零命中），本批补齐。
        if self.base.is_running() {
            info!("[WebSocketChannel] already running, skipping duplicate start");
            return Ok(());
        }
        let addr = format!("{}:{}", self.config.host, self.config.port);
        let listener = TcpListener::bind(&addr)
            .await
            .map_err(|e| NemesisError::Channel(format!("WebSocket bind failed: {e}")))?;

        let local_addr = listener.local_addr().unwrap_or_else(|_| {
            addr.parse()
                .unwrap_or_else(|_| "0.0.0.0:0".parse().unwrap())
        });
        info!(
            host = %self.config.host,
            port = %self.config.port,
            path = %self.config.path,
            local_addr = %local_addr,
            "[WebSocketChannel] server listening"
        );

        self.base.set_running(true);

        // Clone fields for the accept loop
        let config = self.config.clone();
        let bus_sender = self.bus_sender.clone();
        let active_conn = Arc::clone(&self.active_conn);
        let reader_tasks = Arc::clone(&self.reader_tasks);
        let base_name = self.base.name().to_string();
        let base_allow_list = self.config.allow_from.clone();
        let base_for_reader = Arc::clone(&self.base);

        let accept_task = tokio::spawn(async move {
            loop {
                let accept_result = listener.accept().await;
                match accept_result {
                    Ok((stream, remote_addr)) => {
                        debug!(addr = %remote_addr, "[WebSocketChannel] new TCP connection");

                        // 对端 IP 准入闸（BUG-20261118-155）：allow_from 旧语义
                        // 在 handle_text_message 按 `websocket:client_<纳秒>_<序号>`
                        // chat_id 精确匹配——client_id 是进程内生成的不可预知值，
                        // 配置永远无法命中，效果=配了 allow_from 就全禁（且出站
                        // 路径零 allow_from 消费，「面向出站过滤」的旧定性无代码
                        // 支撑）。改对端 IP 准入（maixcam BUG-20261110-054 同款
                        // 家族方案，单一真相源 base::peer_allowed）：空 = 放行所有
                        // （旧行为保底）；非空 = 对端 IP 必须命中（精确 IP 或 IPv4
                        // 前缀通配 `192.168.1.*`）。闸放 accept 层（upgrade 成本
                        // 之前淘汰，maixcam 同款）。
                        if !base_allow_list.is_empty()
                            && !crate::base::peer_allowed(
                                &base_allow_list,
                                &remote_addr.ip().to_string(),
                            )
                        {
                            warn!(
                                addr = %remote_addr,
                                "[WebSocketChannel] connection rejected: peer not in allow_from"
                            );
                            continue;
                        }

                        // WebSocket upgrade（路径校验 + drive-by 闸；S26：token
                        // 闸已下沉到升级后的首帧认证——凭据不进 URL query，
                        // 不落代理/访问日志。原「空 token / 有 token」双分支
                        // 在握手层已无差异（driveby_origin_allowed 内部按
                        // 引导态/正式态自行裁决），合一。）
                        // 升级等待必须有界——TCP 连上不发
                        // HTTP 升级请求的静默连接（本地扫描/挂死客户端）旧实现
                        // 会永久冻结 accept 循环，通道对一切后续客户端失联。
                        // 10s 上限按 per-connection 淘汰（与 oauth 回调连接
                        // 同款处理；残余退化窗口≤10s/静默连接）。
                        let ws_path = config.path.clone();
                        let boot_token = config.auth_token.clone();
                        // 协议级消息/帧上限（BUG-20261203-039，nemesis-web 主
                        // /ws 同款硬化同步到本面）：认证态机对入站帧是全量缓冲
                        // 读——tungstenite 默认 64MB 单消息 = 未认证连接的廉价
                        // DoS 放大器。通道入站只有 chat JSON，4MB 远超合法帧。
                        let ws_config =
                            tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
                                .max_message_size(Some(
                                    nemesis_utils::ws_first_auth::WS_MAX_MESSAGE_SIZE,
                                ))
                                .max_frame_size(Some(
                                    nemesis_utils::ws_first_auth::WS_MAX_FRAME_SIZE,
                                ));
                        let ws_stream = tokio::time::timeout(
                            WS_UPGRADE_TIMEOUT,
                            tokio_tungstenite::accept_hdr_async_with_config(stream, move |req: &Request, response: Response| {
                                // Path validation
                                if !ws_path.is_empty() && req.uri().path() != ws_path {
                                    warn!(path = %req.uri().path(), expected = %ws_path, "[WebSocketChannel] rejected: wrong path");
                                    return Err(http::Response::builder()
                                        .status(404)
                                        .body(Some("Not Found".to_string()))
                                        .unwrap());
                                }
                                // drive-by 闸（BUG-20261130-093）：引导凭据态下
                                // Origin×Host 同源校验——引导态本通道无凭据闸，
                                // 本闸是浏览器 drive-by 的唯一防线；正式凭据态
                                // 恒放行（token 即访问控制）。
                                if !driveby_origin_allowed(&boot_token, req) {
                                    warn!("[WebSocketChannel] drive-by handshake rejected: bootstrap credential + cross-origin browser upgrade");
                                    return Err(http::Response::builder()
                                        .status(403)
                                        .body(Some("Forbidden".to_string()))
                                        .unwrap());
                                }
                                Ok(response)
                            }, Some(ws_config)),
                        )
                        .await;

                        let mut ws_stream = match ws_stream {
                            Ok(Ok(s)) => s,
                            Ok(Err(e)) => {
                                warn!(addr = %remote_addr, error = %e, "[WebSocketChannel] upgrade failed");
                                continue;
                            }
                            Err(_) => {
                                warn!(addr = %remote_addr, "[WebSocketChannel] upgrade timed out (silent connection?)");
                                continue;
                            }
                        };

                        // 认证 + 业务装配整体 per-connection spawn（code-review
                        // finding：首帧 auth 曾内联在 accept 循环——慢速客户端
                        // 连上后不发 auth 帧会卡住循环至多 AUTH_TIMEOUT_SECS，
                        // 期间一切新连接串行排队，单连接即可低成本拒绝服务）。
                        // spawn 后 accept 立即回到 accept()；auth 失败/超时的
                        // 连接自生自灭，不碰槽位。
                        let conn_auth_token = config.auth_token.clone();
                        let conn_bus = bus_sender.clone();
                        let conn_active = Arc::clone(&active_conn);
                        let conn_reader_tasks = Arc::clone(&reader_tasks);
                        let conn_base_name = base_name.clone();
                        let conn_base = Arc::clone(&base_for_reader);
                        let conn_addr = remote_addr;
                        tokio::spawn(async move {
                            // S26 首帧认证（协议核心单一真相源
                            // nemesis_utils::ws_first_auth，与 nemesis-web 三条
                            // axum 升级面同一 wire 协议）：`{"type":"auth",...}`
                            // 通过才进入业务会话装配（reader/writer + latest-wins
                            // 接管）——未认证连接到不了槽位，更谈不上驱逐旧连接。
                            if !first_frame_auth(&mut ws_stream, &conn_auth_token).await {
                                return;
                            }

                            let (sink, stream) = ws_stream.split();

                            // Create send-queue
                            let (send_tx, mut send_rx) =
                                tokio::sync::mpsc::unbounded_channel::<String>();
                            let client_id = generate_client_id();

                            // Spawn reader task（先于 writer：其句柄要交给 writer
                            // 的死亡联动与槽位存管）
                            let read_active_conn = Arc::clone(&conn_active);
                            let read_bus = conn_bus.clone();
                            let read_send_tx = send_tx.clone();
                            let read_client_id = client_id.clone();
                            let read_base_name = conn_base_name.clone();
                            let read_base = Arc::clone(&conn_base);

                            let read_task = tokio::spawn(async move {
                                let mut stream = stream;
                                while let Some(msg_result) = stream.next().await {
                                    match msg_result {
                                        Ok(Message::Text(text)) => {
                                            let sync_content = handle_text_message(
                                                &text,
                                                &read_client_id,
                                                &read_bus,
                                                &read_send_tx,
                                                &read_base_name,
                                            );
                                            // Matches Go's HandleMessage() which calls record_received()
                                            if sync_content.is_some() {
                                                read_base.record_received();
                                            }
                                            // Inbound sync: mirror to other channels (matches Go's SyncToTargets in handleConnection)
                                            if let Some(content) = sync_content {
                                                read_base.sync_to_targets(&content).await;
                                            }
                                        }
                                        Ok(Message::Close(_)) => {
                                            info!(client_id = %read_client_id, "[WebSocketChannel] close frame received");
                                            break;
                                        }
                                        Ok(Message::Binary(_)) => {
                                            warn!(client_id = %read_client_id, "[WebSocketChannel] received binary message, ignoring");
                                        }
                                        Ok(_) => {}
                                        Err(e) => {
                                            debug!(client_id = %read_client_id, error = %e, "[WebSocketChannel] read error");
                                            break;
                                        }
                                    }
                                }

                                // Cleanup: clear active connection (matches Go's defer cleanup)
                                {
                                    let mut guard = read_active_conn.lock();
                                    if let Some(ref conn) = *guard
                                        && conn.client_id == read_client_id
                                    {
                                        *guard = None;
                                    }
                                }
                                info!(client_id = %read_client_id, "[WebSocketChannel] client disconnected");
                            });

                            // Spawn writer task
                            // BUG-20261120-036：写死亡联动清理——writer 因写超时/写
                            // 失败退出（对端读停/半开连接，BUG-20261115-016 有界写
                            // 的 break 臂）时，旧形态只结束 writer 自身：reader 仍
                            // 挂在 stream.next() 上继续处理僵尸入站，active_conn 槽
                            // 被死连接占用到对端 TCP 真正断开为止（笔记本休眠等场
                            // 景可达小时级），期间出站全部诚实报错、通道不可用。
                            // 现在 death 臂 abort reader + client_id 守卫清槽（与
                            // reader 正常退出清理同款守卫，连接交错下不误清新槽）。
                            let write_active_conn = Arc::clone(&conn_active);
                            let writer_client_id = client_id.clone();
                            let reader_abort = read_task.abort_handle();
                            let write_task = tokio::spawn(async move {
                                let mut sink = sink;
                                let mut write_died = false;
                                while let Some(data) = send_rx.recv().await {
                                    // BUG-20261115-016：有界写，超时与发送失败同走 break
                                    if tokio::time::timeout(
                                        std::time::Duration::from_secs(WS_WRITE_TIMEOUT_SECS),
                                        sink.send(Message::Text(data.into())),
                                    )
                                    .await
                                    .is_err()
                                    {
                                        write_died = true;
                                        break;
                                    }
                                }
                                if write_died {
                                    reader_abort.abort();
                                    let mut guard = write_active_conn.lock();
                                    if let Some(ref conn) = *guard
                                        && conn.client_id == writer_client_id
                                    {
                                        *guard = None;
                                    }
                                }
                                // close 也有界（同一挂死连接上 close 同样可永远 pending）
                                let _ = tokio::time::timeout(
                                    std::time::Duration::from_secs(WS_WRITE_TIMEOUT_SECS),
                                    sink.close(),
                                )
                                .await;
                            });

                            // Store active connection（同一临界区内 latest-wins 驱逐）
                            // BUG-20261120-036：旧形态「已占用即拒绝新连接」在完全
                            // 静默的半开客户端（休眠/崩溃无 RST，双向零流量）下形成
                            // 僵尸槽——新旧连接都无流量触发清理，槽被永久占住，恢复
                            // 只能重启 gateway。改为 latest-wins 驱逐：新连接换槽时
                            // abort 旧连接 reader/writer（对已结束任务是无害 no-op），
                            // 旧 client_id 的迟到出站走既有死目标软失败。驱逐只发生
                            // 在升级+鉴权+准入闸全过之后，扫描器/未授权连接进不到这
                            // 一步（无 auth 部署的「任意客户端换槽」是该形态下的语义
                            // 选择：可自愈恢复优先于对静默旧连接的保留）。
                            {
                                let mut guard = conn_active.lock();
                                if let Some(old) = guard.as_ref() {
                                    for h in &old.tasks {
                                        h.abort();
                                    }
                                    warn!(
                                        old_client_id = %old.client_id,
                                        new_client_id = %client_id,
                                        "[WebSocketChannel] evicting previous connection (latest-wins: previous client dead or silent)"
                                    );
                                }
                                *guard = Some(ActiveConnection {
                                    send_tx: send_tx.clone(),
                                    client_id: client_id.clone(),
                                    tasks: [read_task.abort_handle(), write_task.abort_handle()],
                                });
                            }

                            info!(client_id = %client_id, addr = %conn_addr, "[WebSocketChannel] client connected");

                            // Send welcome message
                            let welcome = ServerMessage::message(
                                "system",
                                format!(
                                    "Connected to NemesisBot WebSocket channel. Client ID: {client_id}"
                                ),
                            );
                            if let Ok(json) = serde_json::to_string(&welcome) {
                                let _ = send_tx.send(json);
                            }

                            // Track reader task for clean shutdown.
                            // BUG-20261205-007：入队前 retain 扫已完成 handle——
                            // 注册表只在 stop() drain 回收，自动重连常态下每连接
                            // 累积一个死 JoinHandle 无界慢漏（同族：peer_chat
                            // LOW-17、vm_display track）。
                            {
                                let mut tasks = conn_reader_tasks.lock();
                                tasks.retain(|h| !h.is_finished());
                                tasks.push(read_task);
                            }
                        });
                    }
                    Err(e) => {
                        warn!(error = %e, "[WebSocketChannel] accept error");
                        // accept 错误退避（BUG-20261122-019）：无退避的循环
                        // 在重置风暴下热自旋（CPU 烧 + 日志洪泛）。
                        tokio::time::sleep(nemesis_utils::accept_retry::accept_error_backoff(&e))
                            .await;
                    }
                }
            }
        });

        *self.accept_task.lock() = Some(accept_task);
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[WebSocketChannel] stopping");

        // Step 1: Stop accepting new connections
        if let Some(handle) = self.accept_task.lock().take() {
            handle.abort();
        }

        // Step 2: Graceful shutdown — send close frame and wait for reader tasks to exit
        {
            let mut guard = self.active_conn.lock();
            if let Some(conn) = guard.take() {
                // Send WebSocket close frame through the send queue.
                // The writer task will send it to the client, then the reader task
                // will receive the close response and exit naturally.
                let close_msg = ServerMessage {
                    msg_type: "close",
                    role: None,
                    content: None,
                    error: None,
                    timestamp: ServerMessage::now_timestamp(),
                };
                if let Ok(json) = serde_json::to_string(&close_msg) {
                    let _ = conn.send_tx.send(json);
                }
                // Drop send_tx — writer task will flush remaining messages, then close the sink
            }
        }

        // Step 3: Wait for reader tasks to finish (graceful), with timeout fallback (abort)
        let handles: Vec<_> = self.reader_tasks.lock().drain(..).collect();
        if !handles.is_empty() {
            let timeout_dur = tokio::time::Duration::from_secs(3);
            for handle in handles {
                // Abort the handle if timeout fires (abort is harmless if task already finished)
                let abort_handle = handle.abort_handle();
                match tokio::time::timeout(timeout_dur, handle).await {
                    Ok(Ok(())) | Ok(Err(_)) => {} // task exited (normally or with error)
                    Err(_) => {
                        abort_handle.abort();
                    }
                }
            }
        }

        self.base.set_running(false);
        info!("[WebSocketChannel] stopped");
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !self.base.is_running() {
            return Err(NemesisError::Channel(
                "websocket channel not running".to_string(),
            ));
        }

        // 出站归属校验——入站按 websocket:{client_id} 精确
        // 寻址，出站必须对称校验：断线重连后旧 chat_id 的迟到回复若直投单槽
        // （latest-wins 接管），会串到重连的新客户端（跨会话串台/信息泄露）。
        // 分级：
        // - 无 websocket: 前缀（跨通道 sync 镜像 / programmatic 直发）→ 直发；
        // - 有前缀且 id 匹配当前连接 → 直发；
        // - 有前缀且 id 不匹配 → 死目标软失败（同款：一次性 WARN + 后续
        //   debug + Ok，正文已由 agent 落 chat_log）。
        // 校验与投递必须**同一临界区**——此前是两次独立
        // 加锁，多线程 runtime 下 accept 循环的 latest-wins 接管（断线清理
        // 置 None → 新连接换槽）可插在两段之间，旧连接的回复恰好落进新
        // 客户端 socket（192 要防的串台本体在微秒窗口复现）。note_dead_target
        // 只碰独立的 dead_targets 锁，持 active_conn 锁调用无重入。
        let json = {
            let guard = self.active_conn.lock();
            match guard.as_ref() {
                Some(conn) => {
                    if let Some(target_id) = msg.chat_id.strip_prefix("websocket:")
                        && conn.client_id != target_id
                    {
                        self.note_dead_target(target_id, &msg.chat_id);
                        return Ok(());
                    }
                    let server_msg = ServerMessage::message("assistant", msg.content.clone());
                    let json = serde_json::to_string(&server_msg)
                        .map_err(|e| NemesisError::Channel(format!("serialize failed: {e}")))?;
                    conn.send_tx.send(json.clone()).map_err(|_| {
                        NemesisError::Channel(
                            "websocket send failed: client disconnected".to_string(),
                        )
                    })?;
                    self.base.record_sent();
                    json
                }
                None => {
                    return Err(NemesisError::Channel(
                        "no websocket client connected".to_string(),
                    ));
                }
            }
        };
        let _ = json;

        Ok(())
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    fn is_allowed(&self, sender_id: &str) -> bool {
        self.base.is_allowed(sender_id)
    }

    fn add_sync_target(&self, name: &str, channel: Arc<dyn Channel>) -> Result<()> {
        self.base.add_sync_target(name, channel)
    }

    fn remove_sync_target(&self, name: &str) {
        self.base.remove_sync_target(name);
    }
}

// ---------------------------------------------------------------------------
// First-frame authentication (S26)
// ---------------------------------------------------------------------------

/// 首帧认证读循环（tokio-tungstenite 形态；协议核心单一真相源
/// [`nemesis_utils::ws_first_auth`]——wire 格式/时限/失败上限与
/// nemesis-web 三条 axum 升级面同源）。
///
/// 升级完成后、业务会话装配（reader/writer + latest-wins 接管）前运行：
/// [`nemesis_utils::ws_first_auth::AUTH_TIMEOUT_SECS`] 墙钟内读帧，合法
/// auth 帧且 token 校验通过 → 回 auth_ok、`true`；解析失败或凭据不符 →
/// 回 auth_err 并计数，[`nemesis_utils::ws_first_auth::AUTH_MAX_FAILURES`]
/// 次耗尽 → 回 auth_err + Close、`false`；超时/对端断开/读错误 → `false`。
///
/// 引导态（通道 token 为空）任意/缺失 token 放行——客户端仍必须发 auth
/// 帧（五升级面同一 wire 协议，客户端行为跨端点一致）；auth 前收到
/// Binary/非 auth 文本帧按失败计数（不给「先业务帧试探再补 auth」的
/// 探测留面）。恒时比较单一真相源 [`nemesis_utils::verify::verify_token`]。
async fn first_frame_auth(
    socket: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    auth_token: &str,
) -> bool {
    use nemesis_utils::ws_first_auth::{
        AUTH_ERR_TEXT, AUTH_OK_TEXT, AUTH_TIMEOUT_SECS, AuthGate, AuthVerdict, parse_auth_frame,
    };

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(AUTH_TIMEOUT_SECS);
    let mut gate = AuthGate::new();
    loop {
        let msg = match tokio::time::timeout_at(deadline, socket.next()).await {
            Err(_) => {
                warn!(
                    "[WebSocketChannel] first-frame auth timeout ({AUTH_TIMEOUT_SECS}s) — disconnecting"
                );
                return false;
            }
            // 客户端先断 / 读错误：无认证可谈。
            Ok(None) => return false,
            Ok(Some(Err(e))) => {
                debug!(error = %e, "[WebSocketChannel] socket error during auth");
                return false;
            }
            Ok(Some(Ok(Message::Text(text)))) => text,
            // tungstenite 读到 Ping 自动排队 Pong（后续读写冲出）；auth 前
            // Ping/Pong 忽略不计失败。
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => continue,
            // 对端在认证前主动 Close：连接已了，不计失败不回帧。
            Ok(Some(Ok(Message::Close(_)))) => return false,
            // auth 前 Binary / 其他帧：按失败计数。
            Ok(Some(Ok(other))) => {
                warn!(frame = ?other, "[WebSocketChannel] non-text frame before auth");
                let _ = socket.send(Message::Text(AUTH_ERR_TEXT.into())).await;
                if matches!(gate.offer(false), AuthVerdict::Rejected) {
                    let _ = socket.close(None).await;
                    return false;
                }
                continue;
            }
        };

        let accepted = match parse_auth_frame(&msg) {
            Some(frame) => {
                // 引导态（token 空）恒过；正式态恒时比较。
                if auth_token.is_empty() {
                    true
                } else {
                    let supplied = frame.token.as_deref().unwrap_or_default();
                    nemesis_utils::verify::verify_token(supplied, auth_token)
                }
            }
            // 非 auth 帧（业务帧抢先 / 垃圾输入）。
            None => false,
        };
        if accepted {
            let _ = socket.send(Message::Text(AUTH_OK_TEXT.into())).await;
            info!("[WebSocketChannel] first-frame auth accepted");
            return true;
        }
        // 失败计数 +1；耗尽即断开。
        let _ = socket.send(Message::Text(AUTH_ERR_TEXT.into())).await;
        if matches!(gate.offer(false), AuthVerdict::Rejected) {
            warn!("[WebSocketChannel] auth failures exhausted — disconnecting");
            let _ = socket.close(None).await;
            return false;
        }
    }
}

// ---------------------------------------------------------------------------
// Message handling
// ---------------------------------------------------------------------------

/// Handles a single text message from a WebSocket client.
///
/// Returns `Some(content)` if the message was a valid "message" type that was
/// published to the bus (used for inbound sync_to_targets). Returns `None` otherwise.
///
/// allow_from 准入不在本函数（BUG-20261118-155 起迁 accept 层对端 IP 闸）：
/// 旧实现按 `websocket:{client_id}` chat_id 精确匹配——client_id 进程内生成
/// 不可预知，配置永远无法命中。
fn handle_text_message(
    text: &str,
    client_id: &str,
    bus_sender: &tokio::sync::broadcast::Sender<InboundMessage>,
    send_tx: &tokio::sync::mpsc::UnboundedSender<String>,
    base_name: &str,
) -> Option<String> {
    let client_msg: ClientMessage = match serde_json::from_str(text) {
        Ok(m) => m,
        Err(e) => {
            debug!(error = %e, data = %text, "[WebSocketChannel] failed to parse client message");
            send_error(send_tx, "Invalid message format");
            return None;
        }
    };

    match client_msg.msg_type.as_str() {
        "message" => {
            if client_msg.content.is_empty() {
                send_error(send_tx, "Message content cannot be empty");
                return None;
            }

            let chat_id = format!("websocket:{client_id}");
            info!(content = %client_msg.content, chat_id = %chat_id, "[WebSocketChannel] received message");

            let inbound = InboundMessage::user_ingress(
                base_name.to_string(),
                chat_id.clone(),
                chat_id.clone(),
                client_msg.content.clone(),
            )
            .with_session_key(chat_id.clone());

            if let Err(e) = bus_sender.send(inbound) {
                warn!(error = %e, "[WebSocketChannel] failed to publish inbound message");
            }

            Some(client_msg.content)
        }
        "ping" => {
            let pong = ServerMessage::pong();
            if let Ok(json) = serde_json::to_string(&pong) {
                let _ = send_tx.send(json);
            }
            None
        }
        other => {
            send_error(send_tx, format!("Unknown message type: {other}"));
            None
        }
    }
}

/// Sends an error message to the client.
fn send_error(send_tx: &tokio::sync::mpsc::UnboundedSender<String>, msg: impl ToString) {
    let err = ServerMessage::error_msg(msg);
    if let Ok(json) = serde_json::to_string(&err) {
        let _ = send_tx.send(json);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
