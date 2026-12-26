//! WebSocket handler with thread-safe send queue, protocol dispatch,
//! session management, reconnect support, and message serialization.
//!
//! Mirrors the Go `module/web/websocket.go`:
//! - `SendQueue` — thread-safe send queue with single-writer goroutine/task
//! - `handle_websocket` — full WebSocket connection lifecycle
//! - `handle_text_message` — three-level protocol dispatch
//! - `broadcast_to_session` — send to specific session via session manager
//! - `handle_message_module` — message-type dispatch (chat.send, history_request)
//! - `handle_system_module` — system-type dispatch (heartbeat.ping, error.notify)
//! - Reconnect logic via session tracking

use crate::protocol::ProtocolMessage;
use crate::server::WS_BROADCAST_TIMEOUT;
use crate::session::SessionManager;
use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{State, WebSocketUpgrade};
use futures::stream::SplitSink;
use futures::{SinkExt, StreamExt};
use nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;

/// WS 保活 ping 间隔缺省值（秒）——与旧硬编码同值（行为不变缺省）。
pub const DEFAULT_WS_PING_INTERVAL_SECS: u64 = 30;

/// WS 保活 ping 间隔（秒）——config `channels.web.heartbeat_interval`。
/// 模块级静态而非 AppState/WebServerConfig 字段：两者分别有 172/49 处
/// 测试字面量装配，加字段即大面积爆改（79b49a25 教训同族）。进程级
/// 部署旋钮（单进程单 gateway），static 形态与 RUNNING_APP_STATE /
/// pty::ensure_manager 同款先例。
static WS_PING_INTERVAL_SECS: AtomicU64 = AtomicU64::new(DEFAULT_WS_PING_INTERVAL_SECS);

/// 配置 WS 保活 ping 间隔（gateway 装配期调用，早于任意连接建立）。
/// `0` 视作缺省回落——tokio `interval(0)` 会 panic，这里统一收敛。
pub fn configure_ws_ping_interval(secs: u64) {
    let v = if secs == 0 {
        DEFAULT_WS_PING_INTERVAL_SECS
    } else {
        secs
    };
    WS_PING_INTERVAL_SECS.store(v, Ordering::Relaxed);
}

/// 当前生效的 ping 间隔（秒；观测/测试用）。
pub fn ws_ping_interval_secs() -> u64 {
    WS_PING_INTERVAL_SECS.load(Ordering::Relaxed)
}

// Incoming message type

/// Incoming message from a WebSocket client.
#[derive(Debug, Clone)]
pub struct IncomingMessage {
    pub session_id: String,
    pub sender_id: String,
    pub chat_id: String,
    pub content: String,
    pub metadata: HashMap<String, String>,
    pub voice_playback: Option<bool>,
    /// （多模态）：随消息的图片引用（`chat.send` data.media 解析产物）。
    /// 空 = 纯文本（老前端零影响）；进统一附加（安全闸 → 历史引用）。
    pub media: Vec<nemesis_types::channel::MediaAttachment>,
}

// Send queue (thread-safe, single-writer, dual-lane)

/// A thread-safe send queue that serializes all writes through a single task.
///
/// Mirrors the Go `sendQueue` struct, extended with **dual lanes**（BUG
/// 慢客户端洪泛）: 必达帧走 hi 通道（WSAPI 响应/pong/error/chat
/// 行/历史响应——满则背压等待，绝不丢）；可丢帧走 lo 通道（已落
/// `chat_event_log` 环、可经 `chat.sync` 补拉自愈的 tool_event/echo 推送
/// 满即丢，调用方永不阻塞）。此前两类帧挤同一条 256 槽 FIFO，长流程
/// 事件洪泛把 `chat.history` 响应压在队尾 >10s，前端误报「历史加载失败」；
/// 单任务事件泵也被慢客户端的满队列卡死连坐全部会话。写者批量取帧合并
/// flush（旧逐帧 feed+flush = 每帧一次系统调用，是消费速度瓶颈放大器）。
pub struct SendQueue {
    hi_tx: mpsc::Sender<Vec<u8>>,
    lo_tx: mpsc::Sender<Vec<u8>>,
    /// 协议级保活 ping 信号线（容量 1，槽满即弃——ping 幂等，积压无意义）。
    /// writer 消费后发 `Message::Ping`（BUG-20261120-021：此前 tick 臂
    /// 空操作，`channels.web.heartbeat_interval` 配置零语义）。
    ping_tx: mpsc::Sender<()>,
    done: tokio::sync::watch::Receiver<bool>,
    /// 外部关闭请求（SessionManager 逐出非活跃会话时对仍存活的连接发起
    /// 礼貌断连）。writer 收到后发 Close 帧收尾；此后 `send`/`send_droppable`
    /// 随 writer 退出（rx 被 drop）诚实报错，不再静默入死队列。
    close_tx: tokio::sync::watch::Sender<bool>,
    /// close 通道保活 receiver：通道内无存活 receiver 时 `send()` 会因
    /// 关闭而丢值（borrow 读不到置位）。生产路径 writer 持另一份 receiver，
    /// 本字段持克隆；测试构造器（from_channels，无 writer）由本字段独持
    /// 与 `done` receiver 存struct 同一对称。
    _close_rx_keepalive: tokio::sync::watch::Receiver<bool>,
    dropped: Arc<AtomicU64>,
}

/// hi 通道容量（必达帧；低频，满 = 客户端极慢，背压保送达）。
const SEND_QUEUE_HI_CAP: usize = 64;
/// lo 通道容量（可丢帧；洪泛缓冲，满即丢靠补拉自愈）。
const SEND_QUEUE_LO_CAP: usize = 256;
/// 写者单轮从各通道最多取的帧数（batch flush 的批量上限）。
const SEND_QUEUE_HI_BATCH: usize = 64;
const SEND_QUEUE_LO_BATCH: usize = 128;
/// 写者对 sink 的单次写操作（feed/send/flush）超时。零窗口/挂起但 TCP 栈
/// 存活的客户端会让底层写永远 pending——无界 await = writer 任务冻结、
/// done 永不置位、close 臂不可达（BUG-20261115-016 家族：channels/
/// websocket.rs 同值 30s，本位点是其遗漏面）。超时 = 连接死语义收尾。
const WS_WRITE_TIMEOUT_SECS: u64 = 30;

impl SendQueue {
    /// Create a new send queue wrapping a WebSocket sink.
    /// `session_id` is captured only for diagnostic logging when a write
    /// fails — it is not stored, so the struct/test constructor is unchanged.
    pub fn new(sink: SplitSink<WebSocket, Message>, session_id: String) -> Self {
        let (hi_tx, hi_rx) = mpsc::channel(SEND_QUEUE_HI_CAP);
        let (lo_tx, lo_rx) = mpsc::channel(SEND_QUEUE_LO_CAP);
        let (ping_tx, ping_rx) = mpsc::channel(1);
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        let (close_tx, close_rx) = tokio::sync::watch::channel(false);
        let _close_rx_keepalive = close_rx.clone();
        let dropped = Arc::new(AtomicU64::new(0));

        tokio::spawn(run_send_writer(
            sink, hi_rx, lo_rx, ping_rx, close_rx, done_tx, session_id,
        ));

        Self {
            hi_tx,
            lo_tx,
            ping_tx,
            done: done_rx,
            close_tx,
            _close_rx_keepalive,
            dropped,
        }
    }

    /// Send data through the queue. Blocks until the data is queued.
    /// Returns an error if the queue is stopped (背压 = 送达保证，hi 通道).
    pub async fn send(&self, data: Vec<u8>) -> Result<(), String> {
        self.hi_tx
            .send(data)
            .await
            .map_err(|_| "send queue stopped".to_string())
    }

    /// 必达帧入队（hi 通道）带上限等待（慢客户端隔离墙，BUG-20261120-022）。
    /// [`Self::send`] 的无限背压等待只保留给外部已包超时的调用方
    /// （send_to_session / send_history_to_session，BUG-20261113-139 修复）；
    /// 其余 hi 通道消费点一律走本方法——慢/死客户端塞满 hi（64 槽）后，
    /// 无界等待会冻结读循环（pong/错误帧内联发送）、永久挂起 WSAPI dispatch
    /// 任务（响应堆积且会话被 touch 永不逐出）、卡死全局 agent 事件泵
    /// （139 修复面外的残留分支）。超时放弃安全：带 seq 帧已入环
    /// `chat.sync` 补拉；无 seq 帧（pong/错误/deny）本就是尽力而为诊断面。
    pub async fn send_bounded(&self, data: Vec<u8>, timeout: Duration) -> Result<(), String> {
        match tokio::time::timeout(timeout, self.hi_tx.send(data)).await {
            Ok(r) => r.map_err(|_| "send queue stopped".to_string()),
            Err(_) => Err(format!(
                "send queue backlog timeout after {timeout:?} (slow/dead client isolation)"
            )),
        }
    }

    /// 可丢帧入队（lo 通道，非阻塞）：**满即丢**（返回 Err），绝不等待
    /// 慢客户端隔离墙。调用前提：帧已落 `chat_event_log` 环（带 seq，
    /// 丢失可经 `chat.sync` 补拉自愈）；未落环的帧必须走 [`Self::send`]。
    pub fn send_droppable(&self, data: Vec<u8>) -> Result<(), String> {
        match self.lo_tx.try_send(data) {
            Ok(()) => Ok(()),
            Err(e) => {
                let total = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                tracing::debug!(
                    dropped_total = total,
                    error = %e,
                    "[WebSocket] droppable frame dropped (slow client; chat.sync heals)"
                );
                Err(format!("send queue dropped: {e}"))
            }
        }
    }

    /// 可丢帧累计丢弃数（测试与可观测）。
    pub fn dropped_count(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// 请求礼貌关闭：writer 排空就绪帧后发送 Close 帧并退出。此后
    /// `send`/`send_droppable` 诚实报错（通道已停），对端收到 Close 走
    /// 正常关闭握手（前端 onclose 非 1008/4001 → 自动重连拿新会话）。
    ///
    /// 消费方：SessionManager 逐出非活跃会话——此前逐出只删映射不关连接，
    /// 存活的 socket 落成僵尸（入站照收、WSAPI 响应仍走捕获队列，但
    /// 会话路由的回复/推送全部静默丢失，且客户端永远无从得知）。
    /// 幂等：writer 已退出或已关闭时无害。
    pub fn close(&self) {
        let _ = self.close_tx.send(true);
    }

    /// 协议级保活 ping 信号（非阻塞，槽满即弃——ping 幂等，积压无意义）。
    /// 消费点 = writer 的 ping 臂（发 `Message::Ping`，对端协议栈自动回
    /// pong）。读循环 tick 臂调用；写侧失败即连接死暴露（writer 退出 →
    /// 后续 send 诚实报错），不再依赖 1h 会话逐出兜底死连接。
    pub fn ping(&self) {
        let _ = self.ping_tx.try_send(());
    }

    /// Check if the send queue is still active.
    pub fn is_done(&self) -> bool {
        *self.done.borrow()
    }

    /// 测试可观测：close 是否已被请求（管理侧逐出断言用——无 writer 的
    /// test_channels 队列上 done 永不翻转，只能读发送端值）。
    #[cfg(test)]
    pub fn close_requested(&self) -> bool {
        *self.close_tx.borrow()
    }

    /// Create a SendQueue from raw channels (for testing).
    #[cfg(test)]
    pub fn from_channels(
        hi_tx: mpsc::Sender<Vec<u8>>,
        lo_tx: mpsc::Sender<Vec<u8>>,
        done_rx: tokio::sync::watch::Receiver<bool>,
        dropped: Arc<AtomicU64>,
    ) -> Self {
        let (close_tx, close_rx) = tokio::sync::watch::channel(false);
        // 无 writer 的测试队列：ping_rx 直接 drop——ping() 静默丢（Err 忽略），
        // 与 send 的 rx-已丢语义同形。
        let (ping_tx, _ping_rx) = mpsc::channel(1);
        Self {
            hi_tx,
            lo_tx,
            ping_tx,
            done: done_rx,
            close_tx,
            // 无 writer 的测试队列：保活 receiver 由本字段独持，否则
            // close() 的 send 撞「无 receiver=通道关闭」丢值。
            _close_rx_keepalive: close_rx,
            dropped,
        }
    }

    /// 测试构造器：建好双通道全套并返回（queue, hi_rx, lo_rx, done 发送端
    /// is_done 语义用例需要手动置位）。
    #[cfg(test)]
    pub fn test_channels(
        cap: usize,
    ) -> (
        Self,
        mpsc::Receiver<Vec<u8>>,
        mpsc::Receiver<Vec<u8>>,
        tokio::sync::watch::Sender<bool>,
    ) {
        let (hi_tx, hi_rx) = mpsc::channel(cap);
        let (lo_tx, lo_rx) = mpsc::channel(cap);
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        (
            Self::from_channels(hi_tx, lo_tx, done_rx, Arc::new(AtomicU64::new(0))),
            hi_rx,
            lo_rx,
            done_tx,
        )
    }
}

/// 单写者循环：每轮 hi 优先取一批（biased select），非阻塞捎带两通道的
/// 现成帧，合并 feed 后**单次 flush**。泛型 over sink——生产用
/// `SplitSink<WebSocket, Message>`，测试用假 sink 验证优先级/合批语义。
/// `close_rx` 置位（SessionManager 逐出非活跃会话）= 礼貌收尾：等 hi/lo
/// 就绪帧排空（biased 序 close 臂最后，不抢在途必达帧），发 Close 帧
/// 让对端走正常关闭握手后退出。ping 信号线（BUG-20261120-021）优先级
/// 最低（biased 序 ping 臂最后）——数据帧与收尾优先于保活；Ping 帧经
/// 同一 sink 单写者纪律出站，写失败 = 连接死 → 收尾。两条数据通道的
/// 发送端同生命周期（都持在 `SendQueue` 手里），任一 `recv_many` 返回
/// 0（全部发送端已弃）即队列结构已弃用，直接收尾（对端 socket 已死，
/// 余帧无意义）。
async fn run_send_writer<S>(
    mut sink: S,
    mut hi_rx: mpsc::Receiver<Vec<u8>>,
    mut lo_rx: mpsc::Receiver<Vec<u8>>,
    mut ping_rx: mpsc::Receiver<()>,
    mut close_rx: tokio::sync::watch::Receiver<bool>,
    done_tx: tokio::sync::watch::Sender<bool>,
    session_id: String,
) where
    S: futures::Sink<Message> + Unpin,
{
    let mut hi_batch: Vec<Vec<u8>> = Vec::with_capacity(SEND_QUEUE_HI_BATCH);
    let mut lo_batch: Vec<Vec<u8>> = Vec::with_capacity(SEND_QUEUE_LO_BATCH);
    'writer: loop {
        tokio::select! {
            biased;
            n = hi_rx.recv_many(&mut hi_batch, SEND_QUEUE_HI_BATCH) => {
                if n == 0 {
                    break 'writer;
                }
            }
            n = lo_rx.recv_many(&mut lo_batch, SEND_QUEUE_LO_BATCH) => {
                if n == 0 {
                    break 'writer;
                }
            }
            _ = close_rx.changed() => {
                // BUG-20261128-015：礼貌收尾必须走 SinkExt::close（poll_close
                // → tungstenite close()）而非 send(Message::Close)。send 走
                // write 入口的 is_active 状态闸：客户端主动 Close 场景读侧
                // 已把共享态置 ClosedByPeer，用户写一律 SendAfterClosing 拒
                // 绝——Close 帧发不出去（自方回帧由 tungstenite 收到 Close
                // 时 auto-queue 进 additional，只能经 flush 冲出）。close()
                // 对 Active 态 = queue close frame + flush（与 send(Close)
                // 等价）；对 ClosedByPeer 态 = 幂等跳过、flush 把 auto-queue
                // 回帧冲出；ConnectionClosed（回帧已写出的完成语义）由
                // tokio-tungstenite poll_close 归一为 Ok。
                // BUG-20261127-045：Close 帧写同族无界 await——挂死客户端上
                // 收尾路径本身被挂死。超时放弃（warn 留痕），语义等同写死。
                let close_write = tokio::time::timeout(
                    Duration::from_secs(WS_WRITE_TIMEOUT_SECS),
                    sink.close(),
                )
                .await;
                match close_write {
                    Err(_) => {
                        tracing::warn!(
                            session_id = %session_id,
                            "[WebSocket] close frame write timed out (wedged client)"
                        );
                    }
                    // BUG-20261128-015：立即失败也要留痕——静默 break 会让
                    // 「Close 帧没发出去」不可观测（诊断盲区）。（泛型 sink
                    // 的 Error 无 Display/Debug 约束，只记失败事实。）
                    Ok(Err(_)) => {
                        tracing::warn!(
                            session_id = %session_id,
                            "[WebSocket] close frame write failed"
                        );
                    }
                    Ok(Ok(())) => {}
                }
                break 'writer;
            }
            Some(_) = ping_rx.recv() => {
                // BUG-20261127-045：ping 写同族无界 await——超时 = 连接死
                // 语义收尾（与写失败同路径）。
                match tokio::time::timeout(
                    Duration::from_secs(WS_WRITE_TIMEOUT_SECS),
                    sink.send(Message::Ping(Bytes::new())),
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => break 'writer,
                    Err(_) => {
                        tracing::warn!(
                            session_id = %session_id,
                            "[WebSocket] ping write timed out (wedged client)"
                        );
                        break 'writer;
                    }
                }
            }
        }
        // 非阻塞捎带：hi 排前、lo 跟后（各自有界，单轮有限）。
        while let Ok(frame) = hi_rx.try_recv() {
            hi_batch.push(frame);
        }
        while lo_batch.len() < SEND_QUEUE_LO_BATCH {
            match lo_rx.try_recv() {
                Ok(frame) => lo_batch.push(frame),
                Err(_) => break,
            }
        }
        for frame in hi_batch.drain(..).chain(lo_batch.drain(..)) {
            let text = String::from_utf8_lossy(&frame).into_owned();
            // BUG-20261127-045：feed（poll_ready 背压）与 flush（poll_flush）
            // 是零窗口客户端的两个挂死点——超时 = 连接死语义收尾（与写
            // 失败同路径，warn 区分留痕）。
            match tokio::time::timeout(
                Duration::from_secs(WS_WRITE_TIMEOUT_SECS),
                sink.feed(Message::Text(text.into())),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(_)) => break 'writer,
                Err(_) => {
                    tracing::warn!(
                        session_id = %session_id,
                        "[WebSocket] frame feed timed out (wedged client)"
                    );
                    break 'writer;
                }
            }
        }
        match tokio::time::timeout(Duration::from_secs(WS_WRITE_TIMEOUT_SECS), sink.flush()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => break 'writer,
            Err(_) => {
                tracing::warn!(
                    session_id = %session_id,
                    "[WebSocket] sink flush timed out (wedged client)"
                );
                break 'writer;
            }
        }
    }
    let _ = done_tx.send(true);
    tracing::info!(
        session_id = %session_id,
        "[WebSocket] send queue task exited"
    );
}

// WebSocket upgrade handler

/// S26（凭据迁出 URL）：URL query 不再携带任何凭据——token/pwd 进代理
/// 与访问日志是真实泄露面（S26，autogpt #17288 同域）。升级期只保留
/// drive-by 闸（Origin×Host），凭据裁决全部下沉到连接层首帧认证态机
/// （[`verify_first_frame_auth`] + `ws_auth::authenticate_socket`）。
///
/// 一次性一步到位（无兼容期）：query 带 token/pwd 的旧客户端将被首帧
/// 态机拒绝（auth 超时断开）——测试工具与前端同批迁移。
///
/// Protocol-level cap on a single WebSocket message (hardening).
/// 4 MB comfortably covers any legitimate chat frame (text + base64 images
/// go through the HTTP upload endpoint, not raw WS), against axum's 64 MB
/// default. 定义迁单一真相源 [`nemesis_utils::ws_first_auth`]（四升级面共用，
/// BUG-20261203-039）——本模块保留同名 re-export 供既有引用与测试零改动。
pub(crate) use nemesis_utils::ws_first_auth::{WS_MAX_FRAME_SIZE, WS_MAX_MESSAGE_SIZE};

/// Handle WebSocket upgrade requests.
///
/// This is the entry point for the WebSocket route. It performs:
/// 1. Drive-by gate (bootstrap-credential Origin×Host check)
/// 2. WebSocket upgrade (with protocol-level message/frame caps)
/// 3. Handoff to the connection handler — first-frame authentication
///    happens there, and the session is created only after auth succeeds.
pub async fn handle_websocket_upgrade(
    ws: WebSocketUpgrade,
    headers: axum::http::HeaderMap,
    State(state): State<Arc<crate::api_handlers::AppState>>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
) -> axum::response::Response {
    // drive-by 闸（BUG-20261130-093）：浏览器对 WS 握手不执行 CORS，
    // 引导凭据态（空/已知常量 token）下校验 Origin×Host 同源——
    // 恶意网页无法再凭已知常量/空值握手进控制面。正式凭据态闸关
    // （token 即访问控制，代理/桥拓扑零影响）。
    if let Err(resp) = crate::ws_gate::driveby_gate(&state, &headers) {
        return resp;
    }
    // Protocol-level caps (hardening): axum's defaults are 64 MB
    // per message / 16 MB per frame — far beyond any legitimate chat frame
    // and a cheap DoS amplifier (full-buffer read + JSON parse per frame).
    // Oversized frames fail at the transport layer and never reach handlers.
    let ws = ws
        .max_message_size(WS_MAX_MESSAGE_SIZE)
        .max_frame_size(WS_MAX_FRAME_SIZE);
    ws.on_upgrade(move |socket| handle_websocket(socket, state, peer.ip()))
}

/// 首帧 auth 凭据裁决（S26：原 upgrade 期校验逻辑整体下沉）。
///
/// - `workflow_chat` 字段在 → workflow-chat 形态：index 解析到 workflow
///   （空/未知 index 拒绝——session 绑定 workflow 的语义原样保留，只是
///   时点从 upgrade 推迟到 auth 帧到达时）+ password 校验（per-IP 限流
///   先于 argon2 + spawn_blocking 移出 tokio worker，BUG-20261205-064；
///   013 同纪律同公开面预算）。
/// - 否则 dashboard 形态：dashboard token 校验（引导态空 token 放行；
///   恒时比较内存操作，无需限流/blocking）。
///
/// 返回 `Err(())` = 拒绝（细节 warn 留痕；错误面对客户端统一 auth_err
/// 帧——原 upgrade 期的 401/403/503 状态码在首帧形态下无 HTTP 可回，
/// 语义等价迁移为「认证失败 + 断开」）。
#[cfg_attr(not(feature = "workflow"), allow(unused_variables))]
pub(crate) async fn verify_first_frame_auth(
    state: &Arc<crate::api_handlers::AppState>,
    frame: &crate::ws_auth::AuthFrame,
    peer_ip: std::net::IpAddr,
) -> Result<crate::session::AuthMethod, ()> {
    // 消费方 role 臂（统一通道反连 2026-12-25）：注册表**最先查**——
    // 引导态纪律同插件 UI 臂（auth_token 空 = allow-all 时任何 token 都
    // 会落 dashboard 臂，scoped 凭据若晚查会被吞成 Dashboard 全权会话，
    // 提权缺口）。role 缺席/空 = dashboard 既有语义零变化；role 声明但
    // 注册表缺席/无此 role = 诚实拒绝（不回落 dashboard 臂——防引导态
    // 任意 token 借 role 形态钻全权会话）。
    if let Some(role) = frame.role.as_deref().filter(|r| !r.is_empty()) {
        match crate::ws_consumer::authenticate_consumer_role(
            crate::ws_consumer::consumer_registry().map(|r| r.as_ref()),
            role,
            frame.token.as_deref().unwrap_or_default(),
        ) {
            Ok(()) => {
                tracing::info!(
                    role = %role,
                    "[WebSocket] consumer authentication accepted (role-scoped session)"
                );
            }
            Err(reason) => {
                tracing::warn!(role = %role, "[WebSocket] consumer role auth rejected: {reason}");
                return Err(());
            }
        }
        return Ok(crate::session::AuthMethod::Consumer {
            role: role.to_string(),
        });
    }
    if let Some(ref index) = frame.workflow_chat {
        // Standalone workflow-chat path. Password verification rules:
        //   - If a password is configured for this workflow → pwd must match.
        //   - If no password is configured → accept any pwd (including empty).
        // The frontend hits /api/workflow/chat/info first to learn whether
        // a password is needed and only prompts the user when it is.
        #[cfg(feature = "workflow")]
        {
            // Resolve the index to its workflow FIRST — the session is bound
            // to that workflow for its whole lifetime. Empty and unknown
            // indexes are rejected here so they can never become (weakly
            // authenticated) dashboard-like sessions.
            if index.trim().is_empty() {
                tracing::warn!("[WebSocket] workflow_chat auth with empty index rejected");
                return Err(());
            }
            let engine = match state.workflow_engine.as_ref() {
                Some(e) => e,
                None => {
                    tracing::warn!("[WebSocket] workflow_chat auth but engine missing");
                    return Err(());
                }
            };
            let workflow_name = match engine.workflow_by_chat_index(index) {
                Some(n) => n,
                None => {
                    tracing::warn!(
                        index = %index,
                        "[WebSocket] workflow_chat auth with unknown index rejected"
                    );
                    return Err(());
                }
            };
            // Password gates are keyed by the canonical index (the store
            // falls back to the legacy 8-hex key on its own).
            let canonical = nemesis_workflow::engine::WorkflowEngine::chat_index(&workflow_name);
            let pwd = frame.pwd.clone().unwrap_or_default();
            let store = state.chat_secret_store.clone();
            if store.is_poisoned() {
                // Fail-closed: the secrets file failed to load, so no
                // password can be verified right now.
                tracing::error!(
                    "[WebSocket] workflow_chat auth refused: chat secret store poisoned"
                );
                return Err(());
            }
            let needs_pwd = store.has_password(&canonical);
            if needs_pwd {
                // BUG-20261205-064：per-IP 限流先于 argon2（webhook 同款
                // 「rate limit first」哲学，与 HTTP verify 面共享公开面预算
                // ——AUTH_MAX_FAILURES 只约束单连接，重连可无限烧 argon2）。
                if state.webhook_rate_limiter.check(peer_ip).await.is_err() {
                    tracing::warn!(
                        index = %index,
                        "[WebSocket] workflow_chat auth rate limited"
                    );
                    return Err(());
                }
                // argon2 同步重 CPU（~19MB 内存参数 + 50-100ms）——
                // spawn_blocking 移出 tokio worker（013 同纪律）。
                let verify_store = store.clone();
                let verify_canonical = canonical.clone();
                let password_ok = tokio::task::spawn_blocking(move || {
                    verify_store.verify_password(&verify_canonical, &pwd)
                })
                .await
                .unwrap_or_else(|_| {
                    tracing::error!("[WebSocket] workflow_chat pwd verify join failed");
                    false
                });
                if !password_ok {
                    tracing::warn!(
                        index = %index,
                        "[WebSocket] workflow_chat authentication failed (password required)"
                    );
                    return Err(());
                }
            }
            Ok(crate::session::AuthMethod::WorkflowChat {
                workflow: workflow_name,
            })
        }
        #[cfg(not(feature = "workflow"))]
        {
            // Workflow feature trimmed — standalone workflow-chat page is gone.
            let _ = index;
            tracing::warn!("[WebSocket] workflow_chat auth disabled (workflow feature off)");
            Err(())
        }
    } else {
        // 插件 UI 作用域凭据（P0.6）：registry **先查**——引导态（auth_token
        // 空 = allow-all）下任何 token 都会落 dashboard 臂，scoped 凭据若
        // 晚于 dashboard 校验查就会被吞成 Dashboard 全权会话（提权缺口）。
        // 精确匹配 uuid v4 注册表，空/坏值恒 miss，不影响 dashboard 臂。
        if let Some(token) = frame.token.as_deref()
            && let Some(plugin) = crate::plugins_ui::credential_plugin(token)
        {
            tracing::info!(
                plugin = %plugin,
                "[WebSocket] plugin-ui scoped credential accepted (scoped session)"
            );
            return Ok(crate::session::AuthMethod::PluginUi { plugin });
        }
        // Dashboard path: verify the dashboard token (if configured).
        if !state.auth_token.is_empty() {
            let token = frame.token.as_deref().unwrap_or_default();
            // 恒时比较（verify_token 语义与 `==` 逐字节等价）。
            if !crate::api_handlers::verify_token(token, &state.auth_token) {
                tracing::warn!("[WebSocket] first-frame authentication failed");
                return Err(());
            }
        }
        Ok(crate::session::AuthMethod::Dashboard)
    }
}

// WebSocket connection handler

/// Handle a WebSocket connection through its full lifecycle.
///
/// This mirrors the Go `HandleWebSocket` function. It:
/// 1. Waits for the first-frame authentication (S26：凭据在首帧 auth 帧，
///    不在 URL；session 在认证通过后才创建)
/// 2. Creates a session
/// 3. Sets up a send queue for thread-safe writes
/// 4. Reads messages in a loop
/// 5. Dispatches by protocol type (message/system)
/// 6. Sends pong responses for heartbeat pings
/// 7. Cleans up session on disconnect
pub async fn handle_websocket(
    socket: WebSocket,
    state: Arc<crate::api_handlers::AppState>,
    peer_ip: std::net::IpAddr,
) {
    // —— S26 首帧认证态机（凭据裁决下沉；10s 超时 + 3 次失败断开）——
    // Arc clone 供闭包内再 clone（move 捕获不偷 state 本体；HRTB 下
    // boxed future 不得借用闭包捕获，clone 移入 async block）。
    let auth_state = state.clone();
    let (socket, auth_method) =
        match crate::ws_auth::authenticate_socket(socket, "WebSocket", move |frame| {
            let state = auth_state.clone();
            Box::pin(async move { verify_first_frame_auth(&state, frame, peer_ip).await })
        })
        .await
        {
            Some(pair) => pair,
            // 认证失败/超时/对端断开：err 帧已回写、日志已留痕，直接收场。
            None => return,
        };

    let session = state
        .session_manager_ref()
        .create_session_with_method(auth_method.clone());
    let session_id = session.id.clone();
    let sender_id = session.sender_id.clone();
    let chat_id = session.chat_id.clone();

    // 消费方连接准备（统一通道反连 2026-12-25）：role 会话在会话表登记
    // 前先解析消费方对象——注册表是 OnceLock 单例（认证与 setup 之间同
    // 实例、无 unregister API），认证时在册 → 此处 miss 只可能是装配
    // 逻辑 bug：诚实断开（fail-closed，不给无主连接留活口）。非 role
    // 会话恒 None，零额外开销。
    let consumer = if let crate::session::AuthMethod::Consumer { role } = &auth_method {
        match crate::ws_consumer::consumer_registry().and_then(|r| r.find(role)) {
            Some(c) => Some(c),
            None => {
                tracing::error!(
                    role = %role,
                    "[WebSocket] consumer missing after auth (registry mutated?) — closing"
                );
                return;
            }
        }
    } else {
        None
    };

    tracing::info!(
        session_id = %session_id,
        "[WebSocket] Connection established"
    );

    // Split socket into sink and stream
    let (sink, mut stream) = socket.split();

    // Create send queue for thread-safe writes
    let send_queue = Arc::new(SendQueue::new(sink, session_id.clone()));

    // Store send queue in session for outbound messages
    state
        .session_manager_ref()
        .set_send_queue(&session_id, send_queue.clone());

    // 消费方移交上下文（role 会话）：sink 接到本连接的下行写口——消费
    // 方经它向对端进程回写帧（与 dashboard 会话同一 SendQueue 单写者纪律）。
    let consumer_ctx = consumer.map(|c| {
        (
            c.clone(),
            Arc::new(crate::ws_consumer::ConsumerCtx {
                session_id: session_id.clone(),
                sink: send_queue.clone(),
            }),
        )
    });
    // 连接建立通知（auth 成功即入账——不依赖对端先上行首帧；被动消费方
    // 形态见 [`crate::ws_consumer::WsConsumer::on_connect`] doc）。
    if let Some((consumer, ctx)) = &consumer_ctx {
        consumer.on_connect(ctx);
    }

    // Increment session count
    state
        .session_count
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);

    // Message read loop
    let mut ping_interval = tokio::time::interval(Duration::from_secs(ws_ping_interval_secs()));
    let ws_shutdown = state.session_manager_ref().shutdown_token();

    // BUG-20261128-015：客户端主动 Close 路径需要等 writer 完成 Close 帧写
    // 出后 handle_websocket 才能返回——回调提前返回会让 axum/hyper 丢
    // upgraded IO（TCP 先断，writer 的 Close 帧永远到不了对端）。
    let mut handshake_reply_pending = false;

    loop {
        if ws_shutdown.is_cancelled() {
            tracing::debug!(
                session_id = %session_id,
                "[WebSocket] Closing connection on server shutdown"
            );
            send_queue.close();
            break;
        }
        tokio::select! {
            _ = ws_shutdown.cancelled() => {
                tracing::debug!(
                    session_id = %session_id,
                    "[WebSocket] Closing connection on server shutdown"
                );
                send_queue.close();
                break;
            }
            msg = stream.next() => {
                match msg {
                    Some(Ok(Message::Text(text))) => {
                        // Update last active
                        state.session_manager_ref().touch_session(&session_id);

                        // 消费方帧分发移交（统一通道反连 2026-12-25）：role
                        // 会话的文本帧不进 dashboard 协议面（ProtocolMessage
                        // 解析 / ws_router / legacy bus 全部跳过）——原样移交
                        // 消费方回调（行协议 payload 语义归消费方）。连接循环
                        // 本体（shutdown/ping/touch/断开清理）不移交。
                        if let Some((consumer, ctx)) = &consumer_ctx {
                            consumer.on_frame(ctx, &text);
                            continue;
                        }

                        let raw = text.as_bytes();

                        // Try to detect request-type messages for WS API Router dispatch.
                        // Parse first, check type, then decide: request -> router, else -> legacy path.
                        let parsed = ProtocolMessage::parse(raw);
                        // minimal（无 workflow）形态下下面的 cfg 块被剥掉，外层
                        // if let 块只剩内层 if——clippy::collapsible_if 会建议
                        // 合并；但 full 形态外层块还挂着 workflow_chat 分支
                        // （非 request 的解析成功消息也要走到），合并是行为改
                        // 变。allow 而非合并（远端 minimal clippy
                        // workspace 全量 feature unification 不触发）。
                        #[allow(clippy::collapsible_if)]
                        if let Ok(ref pm) = parsed {
                            if pm.is_request() {
                                // Dispatch to WS API Router
                                let req_id = pm.req_id.as_deref().unwrap_or("");
                                tracing::debug!(
                                    session_id = %session_id,
                                    module = %pm.module,
                                    cmd = %pm.cmd,
                                    req_id = %req_id,
                                    "[WebSocket] API request received"
                                );
                                if let Some(ref router) = state.ws_router {
                                    let ctx = crate::ws_router::RequestContext {
                                        session_id: session_id.clone(),
                                        chat_id: chat_id.clone(),
                                        workspace: state.workspace.clone(),
                                        home: state.home.clone(),
                                        state: state.clone(),
                                        auth_method: auth_method.clone(),
                                    };
                                    let router = router.clone();
                                    let sq = send_queue.clone();
                                    let msg = pm.clone();
                                    tokio::spawn(async move {
                                        router.dispatch(&msg, &ctx, &sq).await;
                                    });
                                } else {
                                    // No router configured — send error response
                                    let err = ProtocolMessage::response_err(
                                        &pm.module, &pm.cmd, req_id, "ws router not configured",
                                    );
                                    if let Ok(bytes) = err.to_json() {
                                        let _ = send_queue
                                            .send_bounded(bytes, WS_BROADCAST_TIMEOUT)
                                            .await;
                                    }
                                }
                                // Request handled, skip legacy dispatch
                                continue;
                            }

                            // workflow_chat module: dedicated chat page for testing
                            // workflows. Handled entirely async, never forwarded
                            // to the bus. Spawned so the WS loop stays responsive.
                            // Workflow-chat sessions pass their bound workflow so
                            // the client-supplied index is ignored.
                            #[cfg(feature = "workflow")]
                            {
                                if pm.msg_type == "message" && pm.module == "workflow_chat" {
                                    let bound_workflow = match &auth_method {
                                        crate::session::AuthMethod::WorkflowChat { workflow } => {
                                            Some(workflow.clone())
                                        }
                                        _ => None,
                                    };
                                    let state2 = state.clone();
                                    let sid = session_id.clone();
                                    let cid = chat_id.clone();
                                    let pm2 = pm.clone();
                                    tokio::spawn(async move {
                                        if let Err(e) = crate::workflow_chat::handle_workflow_chat_message(
                                            state2, sid, cid, pm2, bound_workflow,
                                        )
                                        .await
                                        {
                                            tracing::warn!(
                                                error = %e,
                                                "[WebSocket] workflow_chat handler error"
                                            );
                                        }
                                    });
                                    continue;
                                }
                            }

                            // Workflow-chat sessions are capability-bound to their
                            // workflow's chat — any other module (main-agent chat,
                            // system frames) is out of scope and never reaches the
                            // legacy bus path. (Router `request` frames are denied
                            // in WsRouter::dispatch.)
                            #[cfg(feature = "workflow")]
                            {
                                if matches!(
                                    auth_method,
                                    crate::session::AuthMethod::WorkflowChat { .. }
                                ) {
                                    let err = ProtocolMessage::response_err(
                                        &pm.module,
                                        &pm.cmd,
                                        pm.req_id.as_deref().unwrap_or(""),
                                        "permission_denied: workflow-chat sessions are limited to the workflow_chat module",
                                    );
                                    if let Ok(bytes) = err.to_json() {
                                        let _ = send_queue
                                            .send_bounded(bytes, WS_BROADCAST_TIMEOUT)
                                            .await;
                                    }
                                    tracing::warn!(
                                        session_id = %session_id,
                                        module = %pm.module,
                                        "[WebSocket] workflow_chat session denied non-workflow_chat frame"
                                    );
                                    continue;
                                }
                            }
                        }

                        // Legacy path: message / system types. Workflow-chat
                        // sessions never reach it — unparseable or not, their
                        // frames must not land in the main-agent chat.
                        #[cfg(feature = "workflow")]
                        {
                            if matches!(
                                auth_method,
                                crate::session::AuthMethod::WorkflowChat { .. }
                            ) {
                                let err =
                                    ProtocolMessage::response_err("chat", "send", "", "permission_denied: workflow-chat sessions are limited to the workflow_chat module");
                                if let Ok(bytes) = err.to_json() {
                                    let _ = send_queue
                                        .send_bounded(bytes, WS_BROADCAST_TIMEOUT)
                                        .await;
                                }
                                continue;
                            }
                        }
                        // Plugin-ui scoped sessions are capability-bound to
                        // their own plugin module + plugins.ui (router request
                        // frames filtered in ws_router's PluginUi arm). Legacy
                        // message frames (chat.send / chat.history_request)
                        // would drive the main agent bus — same out-of-scope
                        // hole workflow-chat had; deny before the legacy path
                        // (fail-closed, mirrors the WorkflowChat gate above).
                        if let crate::session::AuthMethod::PluginUi { plugin } = &auth_method {
                            let err = ProtocolMessage::response_err(
                                "chat",
                                "send",
                                "",
                                "permission_denied: plugin-ui scoped sessions cannot send chat messages",
                            );
                            if let Ok(bytes) = err.to_json() {
                                let _ = send_queue
                                    .send_bounded(bytes, WS_BROADCAST_TIMEOUT)
                                    .await;
                            }
                            tracing::warn!(
                                session_id = %session_id,
                                plugin = %plugin,
                                "[WebSocket] plugin-ui scoped session denied legacy message frame"
                            );
                            continue;
                        }
                        match handle_text_message(&session_id, &sender_id, &chat_id, raw) {
                            Ok(Some(incoming)) => {
                                // 无锚 chat.send 守卫（2026-12-04 legacy 大桶根修）：
                                // web 聊天面「身份是持久化对话的代价」——不带
                                // session_id 的发送是协议错误（缺必填字段，同
                                // client_msg_id 先例），回错误帧直发发起连接，
                                // 不进 bus、不物化进全局共享 legacy 大桶。
                                if is_unanchored_chat_send(&incoming) {
                                    tracing::warn!(
                                        session_id = %session_id,
                                        "[WebSocket] chat.send rejected: missing session_id"
                                    );
                                    let error_msg = build_error_message(
                                        "chat.send requires session_id: web conversations are identity-scoped. Create one via sessions.create (or pass session_id) instead of relying on the shared unanchored bucket",
                                    );
                                    let _ = send_queue
                                        .send_bounded(error_msg, WS_BROADCAST_TIMEOUT)
                                        .await;
                                    continue;
                                }
                                // Forward to the bus bridge via the inbound channel
                                if let Some(ref tx) = state.inbound_tx {
                                    if let Err(e) = tx.send(incoming.clone()) {
                                        tracing::warn!(
                                            error = %e,
                                            session_id = %session_id,
                                            "[WebSocket] Failed to forward message to bus (channel closed)"
                                        );
                                    } else {
                                        tracing::debug!(
                                            session_id = %session_id,
                                            content = %incoming.content,
                                            "[WebSocket] Message forwarded to bus"
                                        );
                                    }
                                } else {
                                    tracing::warn!(
                                        session_id = %session_id,
                                        "[WebSocket] No inbound channel configured, dropping message"
                                    );
                                }
                            }
                            Ok(None) => {
                                // System message handled (e.g., ping -> pong)
                                let pong = build_pong().unwrap();
                                let _ = send_queue
                                    .send_bounded(pong, WS_BROADCAST_TIMEOUT)
                                    .await;
                            }
                            Err(e) => {
                                tracing::error!(
                                    error = %e,
                                    session_id = %session_id,
                                    "[WebSocket] Protocol message error"
                                );
                                let error_msg = build_error_message(&e);
                                let _ = send_queue
                                    .send_bounded(error_msg, WS_BROADCAST_TIMEOUT)
                                    .await;
                            }
                        }
                    }
                    Some(Ok(Message::Ping(_data))) => {
                        // Respond with pong (axum handles this automatically, but just in case)
                        state.session_manager_ref().touch_session(&session_id);
                        let _ = send_queue
                            .send_bounded(build_pong().unwrap(), WS_BROADCAST_TIMEOUT)
                            .await;
                    }
                    Some(Ok(Message::Close(_))) => {
                        tracing::info!(
                            session_id = %session_id,
                            "[WebSocket] Close frame received"
                        );
                        // BUG-20261128-015：RFC 6455 §5.5.1——收到 Close 帧
                        // 后必须回发 Close 帧完成双向握手。此前直接 break 落
                        // 读侧 drop，writer 未被置位 close，对端只收到 TCP
                        // 断开（close code 失真 1006、三方客户端关闭握手
                        // 超时误报）。复用既有礼貌断连管线（close_tx →
                        // writer 排空在途帧后发 Close 收尾），与服务端主动
                        // 逐出路径同一出口；并置位握手等待——cleanup 后等
                        // writer 的 Close 帧写出再返回，防止 hyper 提前丢
                        // upgraded IO 截断握手（读错误/stream 结束分支连接
                        // 已死，无需也不应等待）。
                        send_queue.close();
                        handshake_reply_pending = true;
                        break;
                    }
                    Some(Ok(Message::Binary(_))) => {
                        tracing::warn!(
                            session_id = %session_id,
                            "[WebSocket] Received binary message (not supported)"
                        );
                    }
                    Some(Err(e)) => {
                        tracing::error!(
                            error = %e,
                            session_id = %session_id,
                            "[WebSocket] Read error"
                        );
                        break;
                    }
                    None => {
                        tracing::info!(
                            session_id = %session_id,
                            "[WebSocket] Stream ended"
                        );
                        break;
                    }
                    _ => {}
                }
            }
            _ = ping_interval.tick() => {
                // 协议级保活 ping（BUG-20261120-021）：此前本臂为空操作
                // （旧注释声称「axum/autobahn handles ping/pong at protocol
                // level」——axum 只自动**应答**客户端 ping、从不主动发起），
                // config `channels.web.heartbeat_interval` 实际零语义。
                // ping 经 writer 单写者信号线出站；死连接在写侧失败暴露
                // （writer 退出 → 后续 send 诚实报错），不再只依赖 1h 逐出
                // 兜底。
                send_queue.ping();
            }
        }
    }

    // Cleanup
    // 消费方断开通知先行（统一通道反连）：消费方在此收拾每连接状态
    // （hub 摘连接/回执等待失败化）——早于会话表摘除，防消费方在
    // on_disconnect 里回写时撞已摘的 sink。
    if let Some((consumer, _)) = &consumer_ctx {
        consumer.on_disconnect(&session_id);
    }
    state.session_manager_ref().remove_session(&session_id);
    state
        .session_count
        .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);

    tracing::info!(
        session_id = %session_id,
        "[WebSocket] Connection closed"
    );

    // BUG-20261128-015：客户端 Close 路径等 writer 完成 Close 帧写出再返
    // 回——回调提前返回会让 axum/hyper 丢 upgraded IO，TCP 先断，writer
    // 的 Close 帧永远到不了对端（实测 "Connection reset without closing
    // handshake"）。逐出路径不受此害（主任务仍在 read loop，回调未返回，
    // hyper 不丢 IO）。上限 WS_WRITE_TIMEOUT_SECS 与 writer 发 Close 的
    // 超时一致：writer 侧超时放弃后同样置位 done，不会双倍挂起。
    if handshake_reply_pending {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(WS_WRITE_TIMEOUT_SECS);
        while !send_queue.is_done() && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

// Protocol message dispatch

/// Handle a WebSocket text message using the three-level protocol.
///
/// Returns:
/// - `Ok(Some(IncomingMessage))` for chat messages that should be forwarded
/// - `Ok(None)` for system messages that are handled internally
/// - `Err(String)` for protocol errors
pub fn handle_text_message(
    session_id: &str,
    sender_id: &str,
    chat_id: &str,
    raw: &[u8],
) -> Result<Option<IncomingMessage>, String> {
    let msg =
        ProtocolMessage::parse(raw).map_err(|e| format!("invalid protocol message: {}", e))?;

    match msg.msg_type.as_str() {
        "message" => handle_message_module(session_id, sender_id, chat_id, &msg),
        "system" => handle_system_module(&msg),
        "request" => Ok(None), // Handled by WsRouter in the main loop; should not reach here
        _ => Err(format!("unknown protocol type: {}", msg.msg_type)),
    }
}

// Message module dispatch

/// 无锚 chat.send 判定（纯函数，读循环守卫与测试共用单一真相源）。
///
/// chat.send（无 `request_type` metadata——history_request 恒带）且
/// metadata 无 session_id / session_id 为空 = 无锚。判定口径与 server.rs
/// 咽喉点及 agent.rs inbox_status 同款：只判 is_empty、不 trim。
pub(crate) fn is_unanchored_chat_send(incoming: &IncomingMessage) -> bool {
    !incoming.metadata.contains_key("request_type")
        && incoming
            .metadata
            .get("session_id")
            .map(|s| s.is_empty())
            .unwrap_or(true)
}

/// Dispatch messages with type=="message".
fn handle_message_module(
    session_id: &str,
    sender_id: &str,
    chat_id: &str,
    msg: &ProtocolMessage,
) -> Result<Option<IncomingMessage>, String> {
    match msg.module.as_str() {
        "chat" => match msg.cmd.as_str() {
            "send" => handle_chat_send(session_id, sender_id, chat_id, msg),
            "history_request" => handle_history_request(session_id, sender_id, chat_id, msg),
            _ => Err(format!("unknown chat cmd: {}", msg.cmd)),
        },
        _ => Err(format!("unknown message module: {}", msg.module)),
    }
}

/// Handle a chat.send message.
fn handle_chat_send(
    session_id: &str,
    sender_id: &str,
    chat_id: &str,
    msg: &ProtocolMessage,
) -> Result<Option<IncomingMessage>, String> {
    #[derive(serde::Deserialize)]
    struct ChatData {
        content: String,
        #[serde(default)]
        voice_playback: Option<bool>,
        /// Optional conversation id for multi-session support. When present,
        /// the backend derives session_key = `agent:main:session:{sid}` so
        /// each conversation gets its own history/context (server.rs:895).
        #[serde(default)]
        session_id: Option<String>,
        /// （多模态）：图片引用列表，`[{id: "<上传 id>"}]` 或
        /// `[{path: "<本地绝对路径>"}]`。缺省 = 纯文本（老前端零影响）。
        #[serde(default)]
        media: Option<Vec<serde_json::Value>>,
        /// （devtool-upgrade）：客户端（IDE）上报的当前打开文件
        /// 路径。缺省 = 无（老客户端零影响）。协议约定顺序 = 上报顺序，
        /// 首条最近活跃。清洗与封顶走 nemesis-types::channel:sanitize_open_files
        /// 单点，JSON 序列化进 metadata["open_files"] 全链路透传到 agent loop。
        #[serde(default)]
        open_files: Option<Vec<String>>,
        /// 对话生成：工作流编辑注入目标。`{workflow_name: "x"}`
        /// = 编辑已注册工作流；`{}` 或 `{"workflow_name": null}` = 新建
        /// （_new 引导会话）。缺省 = 普通对话。序列化进
        /// metadata["workflow_edit"]，AgentLoop 每轮经
        /// workflow_edit_from_metadata 单点解析后渲染上下文 section。
        #[serde(default)]
        workflow_edit: Option<nemesis_types::channel::WorkflowEditTarget>,
        /// （引入）：队列优先级提示。`"high"`
        /// （大小写不敏感）= 会话忙时排队插队且不受软水位约束；其余值/
        /// 缺省 = 普通。经 metadata["priority"] 全链路透传
        /// （open_files 同款单点模式，AgentLoop 侧 `inbox::priority_of` 解析）。
        #[serde(default)]
        priority: Option<String>,
        /// 客户端幂等键。同一
        /// (session_id, client_msg_id) 重复提交 = 服务端去重（回原 seq +
        /// `deduped:true`，不二次触发 agent）；不带 = 旧行为零变化。
        /// 经 metadata["client_msg_id"] 透传到 server.rs 入站咽喉点
        /// （去重裁决点，chat_dedup 模块）；上限 256 字符（超限诚实拒绝
        /// 截断会让两个不同 id 假相等误吞消息）。
        #[serde(default)]
        client_msg_id: Option<String>,
    }
    let data: ChatData = msg.decode_data()?;
    // BUG-1（二次回归）：纯图片消息合法——前端支持只传 media 不带
    // 文本；content 为空但带 media 引用时放行（后续 media 解析失败的项会诚实
    // 注记进文本，不会变空消息）。无文本无 media 的真空消息仍拒绝。
    let has_media_refs = data.media.as_ref().is_some_and(|m| !m.is_empty());
    if data.content.is_empty() && !has_media_refs {
        return Err("message content cannot be empty".to_string());
    }

    tracing::debug!(
        session_id = %session_id,
        content = %data.content,
        "[WebSocket] Message forwarded to channel (new protocol)"
    );

    // media 引用解析——{id} → uploads 落盘文件（裸文件名校验，防穿越）；
    // {path} → 原样引用（用户点名路径语义）。解析失败的项诚实注记进文本。
    // 会话资产区（2026-11-12）：带会话键解析——home/uploads 优先，全局
    // 兜底（存量上传/未绑定会话）。
    let media_session_key = data
        .session_id
        .as_ref()
        .filter(|s| !s.is_empty())
        .map(|sid| {
            format!(
                "{}{}",
                WEB_SESSION_KEY_PREFIX,
                nemesis_agent::session::SessionStore::sanitize_session_id(sid)
            )
        });
    let mut content = data.content;
    let mut media = Vec::new();
    for item in data.media.unwrap_or_default() {
        match crate::handlers::upload::resolve_media_ref(&item, media_session_key.as_deref()) {
            Some(path) => media.push(nemesis_types::channel::MediaAttachment {
                media_type: "image".to_string(),
                url: path,
                data: None,
            }),
            None => {
                let raw = item
                    .get("id")
                    .or_else(|| item.get("path"))
                    .or_else(|| item.get("url"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("<无效项>");
                if !content.is_empty() {
                    content.push('\n');
                }
                content.push_str(&format!("[图片未附加: 附件无效或已过期 ({})]", raw));
            }
        }
    }

    let mut metadata = HashMap::new();
    if let Some(sid) = data.session_id.as_ref().filter(|s| !s.is_empty()) {
        metadata.insert("session_id".to_string(), sid.clone());
    }
    // 打开文件列表清洗后进 metadata（缺失/空/全垃圾 → 不写键，老链路零影响）。
    if let Some(of) = data.open_files {
        let cleaned = nemesis_types::channel::sanitize_open_files(of);
        if !cleaned.is_empty() {
            metadata.insert(
                "open_files".to_string(),
                serde_json::to_string(&cleaned).unwrap_or_default(),
            );
        }
    }
    // 对话生成：workflow_edit 目标进 metadata（缺省 = 不写键，普通对话零影响）。
    if let Some(target) = data.workflow_edit {
        metadata.insert(
            "workflow_edit".to_string(),
            nemesis_types::channel::workflow_edit_to_metadata(&target),
        );
    }
    // 队列优先级提示进 metadata（缺省/空白 = 不写键，普通对话零影响）。
    if let Some(p) = data
        .priority
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        metadata.insert("priority".to_string(), p.to_ascii_lowercase());
    }
    // 幂等键进 metadata（缺省/空白 = 不写键，老客户端零影响；超限
    // 诚实拒绝——截断会造成不同 id 假相等误吞消息）。
    if let Some(cmid) = data
        .client_msg_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if cmid.chars().count() > 256 {
            return Err("client_msg_id too long (max 256 chars)".to_string());
        }
        metadata.insert("client_msg_id".to_string(), cmid.to_string());
    }

    Ok(Some(IncomingMessage {
        session_id: session_id.to_string(),
        sender_id: sender_id.to_string(),
        chat_id: chat_id.to_string(),
        content,
        metadata,
        voice_playback: data.voice_playback,
        media,
    }))
}

/// Handle a chat.history_request message.
fn handle_history_request(
    session_id: &str,
    sender_id: &str,
    chat_id: &str,
    msg: &ProtocolMessage,
) -> Result<Option<IncomingMessage>, String> {
    #[derive(serde::Deserialize)]
    struct HistoryReqData {
        request_id: String,
        #[serde(default)]
        limit: Option<i64>,
        #[serde(default)]
        before_index: Option<i64>,
        #[serde(default)]
        session_id: Option<String>,
    }

    let req_data: HistoryReqData = msg.decode_data()?;
    let payload = serde_json::json!({
        "request_id": req_data.request_id,
        "limit": req_data.limit,
        "before_index": req_data.before_index,
    });

    let mut metadata = HashMap::new();
    metadata.insert("request_type".to_string(), "history".to_string());
    if let Some(sid) = req_data.session_id.as_ref().filter(|s| !s.is_empty()) {
        metadata.insert("session_id".to_string(), sid.clone());
    }

    tracing::debug!(
        session_id = %session_id,
        request_id = %req_data.request_id,
        "[WebSocket] History request forwarded to channel"
    );

    Ok(Some(IncomingMessage {
        session_id: session_id.to_string(),
        sender_id: sender_id.to_string(),
        chat_id: chat_id.to_string(),
        content: payload.to_string(),
        metadata,
        voice_playback: None,
        media: Vec::new(),
    }))
}

// System module dispatch

/// Dispatch messages with type=="system".
fn handle_system_module(msg: &ProtocolMessage) -> Result<Option<IncomingMessage>, String> {
    match msg.module.as_str() {
        "heartbeat" => match msg.cmd.as_str() {
            "ping" => Ok(None), // Caller should send pong
            _ => Err(format!("unknown heartbeat cmd: {}", msg.cmd)),
        },
        "error" => match msg.cmd.as_str() {
            "notify" => {
                tracing::warn!("[WebSocket] Client error notification: {:?}", msg.data);
                Ok(None)
            }
            _ => Err(format!("unknown error cmd: {}", msg.cmd)),
        },
        _ => Err(format!("unknown system module: {}", msg.module)),
    }
}

// Broadcast / message building helpers

/// Build a broadcast message for a session (type=message, module=chat, cmd=receive).
///
/// ⚠️ 后生产推送路径（`send_to_session` / `broadcast_to_session`）已改
/// 自建帧盖 seq（chat.sync 补拉数据源）；本 helper 无 seq，仅测试/legacy
/// 合成帧用。
pub fn build_broadcast_message(role: &str, content: &str) -> Result<Vec<u8>, String> {
    let msg = ProtocolMessage::new(
        "message",
        "chat",
        "receive",
        Some(serde_json::json!({
            "role": role,
            "content": content,
        })),
    );
    msg.to_json().map_err(|e| e.to_string())
}

/// Build a pong response (type=system, module=heartbeat, cmd=pong).
pub fn build_pong() -> Result<Vec<u8>, String> {
    let msg = ProtocolMessage::new("system", "heartbeat", "pong", Some(serde_json::json!({})));
    msg.to_json().map_err(|e| e.to_string())
}

/// Build an error message (type=system, module=error, cmd=notify).
pub fn build_error_message(error_text: &str) -> Vec<u8> {
    let msg = ProtocolMessage::new(
        "system",
        "error",
        "notify",
        Some(serde_json::json!({
            "content": error_text,
        })),
    );
    msg.to_json().unwrap_or_else(|_| br#"{"type":"system","module":"error","cmd":"notify","data":{"content":"internal error"}}"#.to_vec())
}

/// Broadcast a message to a specific session using the protocol format.
///
/// This mirrors the Go `BroadcastToSession` function.
pub async fn broadcast_to_session(
    session_manager: &SessionManager,
    session_id: &str,
    role: &str,
    content: &str,
) -> Result<(), String> {
    tracing::debug!(
        session_id = %session_id,
        role = %role,
        content_len = content.len(),
        // 字节切片在多字节字符中间 panic（中文 3 字节/字符，
        // 100%3=1 极易跨界）——floor_char_boundary 收到字符边界（api_handlers
        // 脱敏同款 helper）。
        content_preview = &content[..nemesis_types::utils::floor_char_boundary(content, 100)],
        "[WebSocket] broadcast_to_session called"
    );

    // 同 send_to_session——帧盖会话内单调 seq 进 per-session 环形缓冲
    //（chat.sync 补拉数据源）。不走 build_broadcast_message（它无 seq，
    // 测试/legacy 专用）。legacy 广播无占行元数据 → occupies=None 旧规则。
    let seq = crate::chat_event_log::record(session_id, role, content, None, None, None, None);
    let msg = ProtocolMessage::new(
        "message",
        "chat",
        "receive",
        Some(serde_json::json!({
            "role": role,
            "content": content,
            "seq": seq,
        })),
    );
    let data = msg.to_json().map_err(|e| e.to_string())?;
    // 必达帧带上限等待（BUG-20261120-022 横向扫收口）：生产零调用点
    // （仅测试/legacy 合成路径），迁移只为「hi 通道无界等待」全族清零
    // 的语义一致性。
    session_manager
        .broadcast_bounded(session_id, &data, WS_BROADCAST_TIMEOUT)
        .await
        .map_err(|e| format!("failed to broadcast: {}", e))?;

    tracing::info!(
        session_id = %session_id,
        role = %role,
        "[WebSocket] broadcast_to_session completed"
    );
    Ok(())
}

// Tests

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "workflow"))]
mod extra_tests;

// (, quality-hardening goal 冲刺 web): workflow-chat
// auth arm, no-router request error, workflow_chat spawn block, inbound
// channel arms, protocol ping frame, abrupt-drop cleanup — live-socket tests
// on ephemeral ports.
#[cfg(all(test, feature = "workflow"))]
mod s10b_tests;

// BUG-20261130-093 drive-by 闸回归：引导凭据态 Origin 校验语义
// （跨源拒/同源与回环别名放/无 Origin 放/正式凭据态闸关）——
// 真实 axum 服务器 + tokio-tungstenite 客户端，Origin 走自定义握手头。
#[cfg(all(test, feature = "workflow"))]
mod driveby_tests;

// AGT 覆盖率批次：run_send_writer 的 lo 关闭收尾臂 + hi 批量
// 捎带臂（假 sink 直驱私有 fn）、chat.send 无效 media 注记（content 非空
// 补换行）+ workflow_edit metadata 写键、broadcast_to_session debug 字段
// 求值（with_default 确定性装载）。豁免（收括号伪零 + 读流 None 臂可达性
// 论证）见 agt_tests 头注。No feature gate（不触 workflow 型 AppState 字段）。
#[cfg(test)]
mod agt_tests;
