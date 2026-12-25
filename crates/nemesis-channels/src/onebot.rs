//! OneBot v11 channel (reverse WebSocket, group/private messages).
//!
//! Implements the OneBot v11 protocol via reverse WebSocket for receiving
//! and sending messages. Supports CQ code parsing, deduplication, and
//! group trigger detection.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use nemesis_types::channel::{InboundMessage, OutboundMessage};
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel};

/// 单帧写超时上限（秒）。
/// BUG-20261115-016：半死 WS 连接（对端零窗口/进程挂起）上无界
/// `sink.send().await` 会永久卡死持锁者——出站派发循环单任务内联
/// `ch.send()` 被拖死 = 全系统出站停摆，且清理臂/重连臂抢同一把
/// `ws_sink` 写锁同样挂起（三重级联）。有界超时 + 超时臂清槽，
/// 最坏延迟收敛到本值（家族值：IRC WRITE_TIMEOUT_SECS=30 量级的收窄）。
const WS_SEND_TIMEOUT_SECS: u64 = 10;

/// 有界单帧写的结果（BUG-20261115-016）。超时与发送失败分道：超时臂
/// 须清空 ws_sink 槽位（重连臂可装新 sink、后续 send 快速失败），
/// 发送失败臂保持既有语义（槽位不动，连接任务自会重建）。
#[derive(Debug)]
enum BoundedSend {
    Sent,
    TimedOut,
}

/// OneBot channel configuration.
/// SEC-002（BUG-20261111-068）：access_token 脱敏（Option 形态）。
#[derive(Clone)]
pub struct OneBotConfig {
    /// WebSocket URL.
    pub ws_url: String,
    /// Access token.
    pub access_token: Option<String>,
    /// Reconnect interval in seconds (0 = no reconnect).
    pub reconnect_interval: u64,
    /// Group trigger prefixes.
    pub group_trigger_prefix: Vec<String>,
    /// Allowed sender IDs.
    pub allow_from: Vec<String>,
}

crate::debug_redact::impl_redacted_debug!(OneBotConfig {
    plain { ws_url, reconnect_interval, group_trigger_prefix, allow_from }
    secret {}
    opt_secret { access_token }
});

/// Raw OneBot event from WebSocket.
#[derive(Debug, Deserialize)]
pub struct OneBotRawEvent {
    pub post_type: Option<String>,
    pub message_type: Option<String>,
    pub sub_type: Option<String>,
    pub message_id: Option<serde_json::Value>,
    pub user_id: Option<serde_json::Value>,
    pub group_id: Option<serde_json::Value>,
    pub raw_message: Option<String>,
    pub message: Option<serde_json::Value>,
    pub sender: Option<serde_json::Value>,
    pub self_id: Option<serde_json::Value>,
    pub meta_event_type: Option<String>,
    pub notice_type: Option<String>,
    pub echo: Option<String>,
    pub retcode: Option<serde_json::Value>,
    pub status: Option<serde_json::Value>,
}

/// OneBot API request.
#[derive(Serialize)]
pub struct OneBotApiRequest {
    pub action: String,
    pub params: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub echo: Option<String>,
}

/// OneBot message segment.
#[derive(Debug, Deserialize)]
pub struct OneBotMessageSegment {
    #[serde(rename = "type")]
    pub seg_type: String,
    pub data: Option<HashMap<String, serde_json::Value>>,
}

/// OneBot sender info.
#[derive(Debug, Deserialize)]
pub struct OneBotSender {
    pub user_id: Option<serde_json::Value>,
    pub nickname: Option<String>,
    pub card: Option<String>,
}

/// Result of parsing a message.
#[derive(Debug, Default)]
pub struct ParsedMessage {
    pub text: String,
    pub is_bot_mentioned: bool,
    pub media: Vec<String>,
    pub reply_to: Option<String>,
}

const DEDUP_SIZE: usize = 1024;

/// BUG-20261221-051：单次 OneBot API 调用的应答等待上限。OneBot v11 的
/// retcode 判定需要 echo 配对的应答帧；超时按既有语义放行（warn + Ok，
/// 不因实现实现端不回 echo 而把可发消息堵死）。
const API_RESPONSE_TIMEOUT_SECS: u64 = 10;

/// BUG-20261221-054：连续读超时（120s 间隔）无任何帧（含 Pong）即主动
/// 重连。5 次 ≈ 10 分钟无帧——半开连接的诚实探测上限；对端有任意帧
/// （消息/心跳/Pong）即归零计数，避免误杀安静但存活的连接。
const IDLE_RECONNECT_TIMEOUTS: u32 = 5;

/// OneBot v11 channel using reverse WebSocket.
pub struct OneBotChannel {
    base: BaseChannel,
    config: OneBotConfig,
    running: Arc<parking_lot::RwLock<bool>>,
    /// 循环代际（BUG-20261226-005）：start() bump，防退避窗内 stop→start 旧循环复活
    epoch: crate::base::LoopEpoch,
    dedup: std::sync::Arc<parking_lot::RwLock<DedupRing>>,
    echo_counter: AtomicI64,
    self_id: AtomicI64,
    last_message_ids: dashmap::DashMap<String, String>,
    transcriber: parking_lot::RwLock<Option<Arc<dyn crate::base::VoiceTranscriber>>>,
    bus_sender: broadcast::Sender<InboundMessage>,
    /// BUG-20261221-051：echo → 应答等待者配对表。读循环按回显号唤醒，
    /// send 侧据此判定 retcode（此前应答帧被整帧丢弃，send 写完即 Ok）。
    pending_api: std::sync::Arc<
        parking_lot::Mutex<HashMap<String, tokio::sync::oneshot::Sender<serde_json::Value>>>,
    >,
    ws_sink: Arc<
        tokio::sync::RwLock<
            Option<
                futures::stream::SplitSink<
                    tokio_tungstenite::WebSocketStream<
                        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
                    >,
                    tokio_tungstenite::tungstenite::Message,
                >,
            >,
        >,
    >,
}

struct DedupRing {
    ids: HashMap<String, bool>,
    ring: Vec<Option<String>>,
    index: usize,
}

impl DedupRing {
    fn new(capacity: usize) -> Self {
        Self {
            ids: HashMap::with_capacity(capacity),
            ring: (0..capacity).map(|_| None).collect(),
            index: 0,
        }
    }

    fn check_and_add(&mut self, id: &str) -> bool {
        if self.ids.contains_key(id) {
            return true; // duplicate
        }

        // Evict oldest
        if let Some(ref old) = self.ring[self.index] {
            self.ids.remove(old.as_str());
        }

        self.ring[self.index] = Some(id.to_string());
        self.ids.insert(id.to_string(), true);
        self.index = (self.index + 1) % self.ring.len();

        false
    }
}

impl OneBotChannel {
    /// Creates a new `OneBotChannel`.
    pub fn new(
        config: OneBotConfig,
        bus_sender: broadcast::Sender<InboundMessage>,
    ) -> Result<Self> {
        if config.ws_url.is_empty() {
            return Err(NemesisError::Channel(
                "OneBot ws_url not configured".to_string(),
            ));
        }

        Ok(Self {
            base: BaseChannel::new("onebot"),
            config,
            running: Arc::new(parking_lot::RwLock::new(false)),
            epoch: crate::base::LoopEpoch::new(),
            dedup: std::sync::Arc::new(parking_lot::RwLock::new(DedupRing::new(DEDUP_SIZE))),
            echo_counter: AtomicI64::new(0),
            self_id: AtomicI64::new(0),
            last_message_ids: dashmap::DashMap::new(),
            transcriber: parking_lot::RwLock::new(None),
            bus_sender,
            pending_api: std::sync::Arc::new(parking_lot::Mutex::new(HashMap::new())),
            ws_sink: Arc::new(tokio::sync::RwLock::new(None)),
        })
    }

    /// Parses a JSON value as i64 (supports both number and string).
    pub fn parse_json_int64(value: &serde_json::Value) -> Option<i64> {
        match value {
            serde_json::Value::Number(n) => n.as_i64(),
            serde_json::Value::String(s) => s.parse().ok(),
            _ => None,
        }
    }

    /// Parses a JSON value as string.
    pub fn parse_json_string(value: &serde_json::Value) -> String {
        match value {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            _ => String::new(),
        }
    }

    /// allow_from 白名单判定（家族惯例：空 = 全放行；精确匹配 QQ user_id）。
    /// 单独成 fn 供单元测试（qq handle_c2c_message 先例）。
    fn sender_allowed(allow_from: &[String], user_id: &str) -> bool {
        allow_from.is_empty() || crate::base::allow_list_contains(allow_from, user_id)
    }

    /// Checks if a message ID is a duplicate.
    pub fn is_duplicate(&self, message_id: &str) -> bool {
        if message_id.is_empty() || message_id == "0" {
            return false;
        }
        self.dedup.write().check_and_add(message_id)
    }

    /// Sets the self ID.
    pub fn set_self_id(&self, id: i64) {
        self.self_id.store(id, Ordering::SeqCst);
    }

    /// Returns the self ID.
    pub fn self_id(&self) -> i64 {
        self.self_id.load(Ordering::SeqCst)
    }

    /// Set the voice transcriber for audio message transcription.
    ///
    /// Mirrors Go's `OneBotChannel.SetTranscriber()`. When a voice/audio
    /// message is received, the transcriber will be used to convert speech
    /// to text if it is available.
    pub fn set_transcriber(&self, transcriber: Arc<dyn crate::base::VoiceTranscriber>) {
        *self.transcriber.write() = Some(transcriber);
    }

    /// Parses message segments.
    pub fn parse_message_segments(&self, raw: &serde_json::Value) -> ParsedMessage {
        let self_id = self.self_id();

        // Try as plain string
        if let Some(s) = raw.as_str() {
            let mut mentioned = false;
            let text = if self_id > 0 {
                let cq_at = format!("[CQ:at,qq={}]", self_id);
                if s.contains(&cq_at) {
                    mentioned = true;
                    s.replace(&cq_at, "").trim().to_string()
                } else {
                    s.to_string()
                }
            } else {
                s.to_string()
            };
            return ParsedMessage {
                text,
                is_bot_mentioned: mentioned,
                ..Default::default()
            };
        }

        // Try as array of segments
        let segments: Vec<OneBotMessageSegment> = match serde_json::from_value(raw.clone()) {
            Ok(s) => s,
            Err(_) => return ParsedMessage::default(),
        };

        let mut text_parts = Vec::new();
        let mut mentioned = false;
        let self_id_str = self_id.to_string();

        for seg in &segments {
            match seg.seg_type.as_str() {
                "text" => {
                    if let Some(ref data) = seg.data
                        && let Some(serde_json::Value::String(t)) = data.get("text")
                    {
                        text_parts.push(t.clone());
                    }
                }
                "at" => {
                    if let Some(ref data) = seg.data
                        && let Some(val) = data.get("qq")
                    {
                        let qq_val = match val {
                            serde_json::Value::String(s) => s.clone(),
                            serde_json::Value::Number(n) => n.to_string(),
                            _ => String::new(),
                        };
                        if qq_val == self_id_str || qq_val == "all" {
                            mentioned = true;
                        }
                    }
                }
                "reply" => {
                    // handled separately
                }
                _ => {}
            }
        }

        ParsedMessage {
            text: text_parts.join("").trim().to_string(),
            is_bot_mentioned: mentioned,
            ..Default::default()
        }
    }

    /// Checks group trigger conditions.
    pub fn check_group_trigger(&self, content: &str, is_bot_mentioned: bool) -> (bool, String) {
        if is_bot_mentioned {
            return (true, content.trim().to_string());
        }

        for prefix in &self.config.group_trigger_prefix {
            if prefix.is_empty() {
                continue;
            }
            if content.starts_with(prefix) {
                return (true, content[prefix.len()..].trim().to_string());
            }
        }

        (false, content.to_string())
    }

    /// Builds a send request.
    pub fn build_send_request(
        &self,
        chat_id: &str,
        content: &str,
    ) -> Option<(String, serde_json::Value)> {
        let (action, id_key, raw_id) = if let Some(rest) = chat_id.strip_prefix("group:") {
            ("send_group_msg", "group_id", rest)
        } else if let Some(rest) = chat_id.strip_prefix("private:") {
            ("send_private_msg", "user_id", rest)
        } else {
            ("send_private_msg", "user_id", chat_id)
        };

        let id: i64 = raw_id.parse().ok()?;

        let segments = vec![serde_json::json!({
            "type": "text",
            "data": { "text": content }
        })];

        let params = serde_json::json!({
            id_key: id,
            "message": segments,
        });

        Some((action.to_string(), params))
    }

    /// Stores last message ID for a chat.
    /// D4-A 批次一（R6110 立案，2026-12-14 用户裁决 A）：peer_kind/
    /// peer_id 路由元数据构建（telegram 参照契约）——群聊恒 per-peer
    /// （agent:onebot:group:<gid>）不再塌缩 agent:main:main 互串；私聊
    /// peer_id=QQ 号（dm_scope Main 不动）。纯函数单测直测；group_id
    /// 缺席（异常形态）回落 chat_id 保守。
    fn peer_routing_metadata(
        is_group: bool,
        group_id: Option<&str>,
        user_id: &str,
        chat_id: &str,
    ) -> std::collections::HashMap<String, String> {
        let mut metadata = std::collections::HashMap::new();
        metadata.insert(
            "peer_kind".to_string(),
            if is_group { "group" } else { "direct" }.to_string(),
        );
        metadata.insert(
            "peer_id".to_string(),
            if is_group {
                group_id
                    .filter(|g| !g.is_empty())
                    .unwrap_or(chat_id)
                    .to_string()
            } else {
                user_id.to_string()
            },
        );
        metadata
    }

    pub fn store_last_message_id(&self, chat_id: &str, message_id: &str) {
        self.last_message_ids
            .insert(chat_id.to_string(), message_id.to_string());
    }

    /// Gets last message ID for a chat.
    pub fn get_last_message_id(&self, chat_id: &str) -> Option<String> {
        self.last_message_ids
            .get(chat_id)
            .map(|v| v.value().clone())
    }

    /// Generates a unique echo string for API requests.
    pub fn next_echo(&self) -> String {
        format!(
            "api_{}_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            self.echo_counter.fetch_add(1, Ordering::SeqCst)
        )
    }
}

#[async_trait]
impl Channel for OneBotChannel {
    fn name(&self) -> &str {
        self.base.name()
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    async fn start(&self) -> Result<()> {
        // BUG-20261125-019（BUG-20261121-050 同构家族横向扫漏网补齐）：
        // 幂等双启守卫 + base running 旗标接线——无守卫的重复 start 会
        // spawn 多个并行 receive loop 每条消息 N 倍喂 agent；trait
        // is_running()（读 base 旗标）恒 false 使 manager 运行中守卫
        // （start_all / any_channel_running / status 上报三消费点）失真。
        if self.base.is_running() {
            info!("[OneBotChannel] already running, skipping duplicate start");
            return Ok(());
        }
        info!(ws_url = %self.config.ws_url, "[OneBotChannel] starting OneBot channel");
        *self.running.write() = true;
        self.base.set_running(true);
        self.base.set_enabled(true);

        let bus = self.bus_sender.clone();
        let ws_url = self.config.ws_url.clone();
        let access_token = self.config.access_token.clone();
        let running = self.running.clone();
        // BUG-20261226-005：代际 +1 并捕获进本代循环——退避睡眠窗内
        // stop→start 后旧代循环在任一检查点失配即退，不复活成第二条会话
        let loop_epoch = self.epoch.bump();
        let epoch = self.epoch.clone();
        let ws_sink = self.ws_sink.clone();
        let group_trigger_prefix = self.config.group_trigger_prefix.clone();
        let allow_from = self.config.allow_from.clone();
        let dedup = self.dedup.clone();
        let pending_api = self.pending_api.clone();
        let self_id_arc = Arc::new(AtomicI64::new(0));
        let last_message_ids = self.last_message_ids.clone();
        let reconnect_interval = self.config.reconnect_interval;

        tokio::spawn(async move {
            let mut backoff = std::time::Duration::from_secs(1);
            let max_backoff = std::time::Duration::from_secs(60);

            loop {
                // BUG-20261226-005：代际失配（退避窗内 stop→start）同停机退出
                if !*running.read() || !epoch.is_current(loop_epoch) {
                    break;
                }

                // Connect to WebSocket
                let mut request = match tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(&ws_url) {
                    Ok(r) => r,
                    Err(e) => {
                        warn!("[OneBotChannel] failed to build WS request: {e}");
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(max_backoff);
                        continue;
                    }
                };

                if let Some(ref token) = access_token
                    && let Ok(val) = format!("Bearer {}", token).parse()
                {
                    request.headers_mut().insert("Authorization", val);
                }

                let (ws_stream, _) = match crate::base::ws_connect_bounded(request).await {
                    Ok(s) => s,
                    Err(e) => {
                        warn!("[OneBotChannel] WS connect failed: {e}");
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(max_backoff);
                        continue;
                    }
                };

                info!("[OneBotChannel] connected to {}", ws_url);
                backoff = std::time::Duration::from_secs(1);

                let (sink, mut stream) = ws_stream.split();
                *ws_sink.write().await = Some(sink);

                // Read loop
                use futures::StreamExt;
                use tokio_tungstenite::tungstenite::Message;

                // BUG-20261221-054：连续无帧超时计数（任意帧归零）。
                let mut idle_timeouts: u32 = 0;

                loop {
                    // BUG-20261226-005：代际失配（会话窗内 stop→start）同停机退出
                    if !*running.read() || !epoch.is_current(loop_epoch) {
                        break;
                    }

                    let msg = match tokio::time::timeout(
                        std::time::Duration::from_secs(120),
                        stream.next(),
                    )
                    .await
                    {
                        Ok(Some(Ok(m))) => m,
                        Ok(Some(Err(e))) => {
                            warn!("[OneBotChannel] WS read error: {e}");
                            break;
                        }
                        Ok(None) => {
                            info!("[OneBotChannel] WebSocket stream ended");
                            break;
                        }
                        Err(_) => {
                            // BUG-20261221-054：读超时探活——半开连接此前
                            // 无任何探测，通道假活直到下次写失败（分钟级
                            // 盲区）。RFC 6455 层 Ping 激将对端回 Pong；
                            // 连续 IDLE_RECONNECT_TIMEOUTS 次无任何帧 →
                            // 主动 break 重建（对端无心跳部署的诚实处理）。
                            idle_timeouts += 1;
                            if idle_timeouts >= IDLE_RECONNECT_TIMEOUTS {
                                warn!(
                                    "[OneBotChannel] {idle_timeouts} consecutive read timeouts \
                                     without frames, forcing reconnect"
                                );
                                break;
                            }
                            let mut guard = ws_sink.write().await;
                            if let Some(sink) = guard.as_mut() {
                                match Self::ws_send_bounded(sink, Message::Ping(Vec::new().into()))
                                    .await
                                {
                                    Ok(BoundedSend::Sent) => {}
                                    _ => {
                                        warn!(
                                            "[OneBotChannel] idle probe ping failed, forcing reconnect"
                                        );
                                        drop(guard);
                                        break;
                                    }
                                }
                            }
                            continue;
                        }
                    };

                    // 任意帧（消息/Ping/Pong/Binary）都证明连接活着。
                    idle_timeouts = 0;

                    let text = match msg {
                        Message::Text(t) => t,
                        Message::Ping(_) | Message::Pong(_) => continue,
                        Message::Close(_) => {
                            info!("[OneBotChannel] WebSocket closed");
                            break;
                        }
                        _ => continue,
                    };

                    let event: serde_json::Value = match serde_json::from_str(&text) {
                        Ok(e) => e,
                        // BUG-20261129-046（BUG-20261125-031 同族，mattermost WS
                        // 帧同款）：非 JSON 文本帧诚实告警而非静默丢弃；WS 推送
                        // 帧驱动无轮询，无洪水风险。
                        Err(e) => {
                            warn!("[OneBotChannel] frame parse failed: {e}");
                            continue;
                        }
                    };

                    // Handle meta_event (lifecycle)
                    let post_type = event["post_type"].as_str().unwrap_or("");
                    if post_type == "meta_event" {
                        if let Some(sid) = event["self_id"].as_i64() {
                            self_id_arc.store(sid, Ordering::SeqCst);
                        }
                        continue;
                    }

                    // Handle API responses (echo)
                    // BUG-20261221-051：应答帧此前整帧丢弃（echo 臂 continue），
                    // send() 写完 socket 即返回 Ok——实现合失败/参数错误全部
                    // 伪装成功。按回显号配对 pending 等待者，唤醒 send 侧
                    // 判定 retcode；无等待者的应答 debug 记录（迟到/未知）。
                    if let Some(echo) = event.get("echo").and_then(|v| v.as_str()) {
                        let waiter = pending_api.lock().remove(echo);
                        match waiter {
                            Some(tx) => {
                                let _ = tx.send(event.clone());
                            }
                            None => {
                                debug!(echo, "[OneBotChannel] API response without pending waiter");
                            }
                        }
                        continue;
                    }

                    // Handle message events
                    if post_type != "message" {
                        continue;
                    }

                    let raw_message = event["raw_message"].as_str().unwrap_or("");
                    if raw_message.is_empty() {
                        continue;
                    }

                    // Parse message ID for dedup
                    let message_id = event["message_id"]
                        .as_i64()
                        .map(|i| i.to_string())
                        .unwrap_or_default();

                    if !message_id.is_empty()
                        && message_id != "0"
                        && dedup.write().check_and_add(&message_id)
                    {
                        continue;
                    }

                    // Parse sender
                    let user_id = Self::parse_json_string(
                        event.get("user_id").unwrap_or(&serde_json::Value::Null),
                    );
                    let group_id = event.get("group_id").and_then(|v| {
                        if v.is_null() {
                            None
                        } else {
                            Some(Self::parse_json_string(v))
                        }
                    });

                    let is_group = group_id.is_some();

                    // allow_from 白名单闸（家族惯例：空 = 全放行；匹配对象为
                    // QQ user_id，群/私聊一致按发送者判）。gate 在群触发判定
                    // 之前——非白名单用户连 @bot / 前缀触发也不响应。此前
                    // config `channels.onebot.allow_from` 是声名未读取的死键
                    // （BUG-20261113-149）。
                    if !Self::sender_allowed(&allow_from, &user_id) {
                        debug!(
                            sender = %user_id,
                            "[OneBotChannel] sender filtered by allow_from"
                        );
                        continue;
                    }

                    let chat_id = if let Some(ref gid) = group_id {
                        format!("group:{}", gid)
                    } else {
                        format!("private:{}", user_id)
                    };

                    // Check group trigger
                    let content = if is_group {
                        let mut mentioned = false;
                        let sid = self_id_arc.load(Ordering::SeqCst);
                        if sid > 0 {
                            let cq_at = format!("[CQ:at,qq={}]", sid);
                            if raw_message.contains(&cq_at) {
                                mentioned = true;
                            }
                        }

                        if mentioned {
                            let sid = self_id_arc.load(Ordering::SeqCst);
                            let cq_at = format!("[CQ:at,qq={}]", sid);
                            raw_message.replace(&cq_at, "").trim().to_string()
                        } else {
                            let mut triggered = false;
                            let mut text = raw_message.to_string();
                            for prefix in &group_trigger_prefix {
                                if !prefix.is_empty() && raw_message.starts_with(prefix) {
                                    triggered = true;
                                    text = raw_message[prefix.len()..].trim().to_string();
                                    break;
                                }
                            }
                            if !triggered {
                                continue;
                            }
                            text
                        }
                    } else {
                        raw_message.to_string()
                    };

                    if content.is_empty() {
                        continue;
                    }

                    // Store last message ID
                    if !message_id.is_empty() {
                        last_message_ids.insert(chat_id.clone(), message_id);
                    }

                    // D4-A 批次一（R6110 立案，2026-12-14 用户裁决 A）：路由元数据契约履约：peer_kind/peer_id 路由元数据（telegram 参照
                    // 契约）——群聊恒 per-peer（agent:onebot:group:<gid>）
                    // 不再塌缩 agent:main:main 互串；私聊 peer_id=QQ 号
                    // （dm_scope Main 不动）。
                    // peer 元数据构建抽纯函数（peer_routing_metadata，
                    // 单测直测；telegram 参照契约，D4-A 批次一）。
                    let metadata = Self::peer_routing_metadata(
                        is_group,
                        group_id.as_deref(),
                        &user_id,
                        &chat_id,
                    );
                    let inbound = InboundMessage::user_ingress(
                        "onebot".to_string(),
                        user_id,
                        chat_id.clone(),
                        content,
                    )
                    .with_session_key(chat_id)
                    .with_metadata_map(metadata);

                    if let Err(e) = bus.send(inbound) {
                        warn!("[OneBotChannel] failed to publish inbound message to bus: {e}");
                    }
                }

                // Clear the WS reference
                *ws_sink.write().await = None;

                // BUG-20261226-005：代际失配（重连睡眠窗内 stop→start）同停机退出
                if !*running.read() || !epoch.is_current(loop_epoch) {
                    break;
                }

                // Reconnect
                if reconnect_interval > 0 {
                    info!("[OneBotChannel] reconnecting in {}s", reconnect_interval);
                    tokio::time::sleep(std::time::Duration::from_secs(reconnect_interval)).await;
                } else {
                    break;
                }
            }

            info!("[OneBotChannel] receive loop stopped");
        });

        info!("[OneBotChannel] channel started");
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[OneBotChannel] stopping OneBot channel");
        *self.running.write() = false;
        // BUG-20261125-019：对称清 base 旗标（契约面见 start 内注释）。
        self.base.set_running(false);
        self.base.set_enabled(false);
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !*self.running.read() {
            return Err(NemesisError::Channel(
                "OneBot channel not running".to_string(),
            ));
        }

        self.base.record_sent();

        let (action, params) = self
            .build_send_request(&msg.chat_id, &msg.content)
            .ok_or_else(|| {
                NemesisError::Channel(format!("invalid chat ID format: {}", msg.chat_id))
            })?;

        let echo = self.next_echo();
        let request = OneBotApiRequest {
            action,
            params,
            echo: Some(echo.clone()),
        };

        let json = serde_json::to_string(&request)
            .map_err(|e| NemesisError::Channel(format!("OneBot serialize failed: {e}")))?;

        debug!(chat_id = %msg.chat_id, "[OneBotChannel] sending message");

        // BUG-20261221-051：等待者必须在写帧**之前**入册——应答帧可能在
        // 写返回的瞬间就到达读循环，后入册会输掉竞态丢应答。
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.pending_api.lock().insert(echo.clone(), tx);

        // Send via WebSocket
        // BUG-20261115-016：写必须有界——写锁跨无界 await 是三重级联死锁的根因。
        // 超时臂清槽（置 None）：重连臂可装新 sink，后续 send 快速失败
        // "not connected" 而非继续挂起；写结果带出作用域后清等待者。
        let write_result = {
            let mut ws_guard = self.ws_sink.write().await;
            if let Some(sink) = ws_guard.as_mut() {
                use tokio_tungstenite::tungstenite::Message;
                match Self::ws_send_bounded(sink, Message::Text(json.into())).await {
                    Ok(BoundedSend::Sent) => Ok(()),
                    Ok(BoundedSend::TimedOut) => {
                        *ws_guard = None;
                        Err(NemesisError::Channel(format!(
                            "OneBot WS send timed out after {}s (connection suspected hung; slot cleared, awaiting reconnect)",
                            WS_SEND_TIMEOUT_SECS
                        )))
                    }
                    Err(e) => Err(e),
                }
            } else {
                Err(NemesisError::Channel(
                    "OneBot WebSocket not connected".to_string(),
                ))
            }
        };

        if let Err(e) = write_result {
            self.pending_api.lock().remove(&echo);
            return Err(e);
        }

        // BUG-20261221-051：等待 echo 配对的应答帧判定 retcode（实现合
        // 失败此前伪装成功）。超时 = 诚实降级回旧语义（warn + Ok）：
        // OneBot 实现端回不回 echo 不是协议前提，不因实现端不回应答堵死
        // 可发消息。
        match tokio::time::timeout(
            std::time::Duration::from_secs(API_RESPONSE_TIMEOUT_SECS),
            rx,
        )
        .await
        {
            Ok(Ok(resp)) => Self::judge_api_response(resp),
            Ok(Err(_)) => {
                warn!(
                    echo = %echo,
                    "[OneBotChannel] API response waiter dropped (raced), treating as sent"
                );
                Ok(())
            }
            Err(_) => {
                self.pending_api.lock().remove(&echo);
                warn!(
                    echo = %echo,
                    "[OneBotChannel] no API response within {API_RESPONSE_TIMEOUT_SECS}s, treating as sent (legacy semantics)"
                );
                Ok(())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-20261115-016：有界单帧写（固有 impl，测试侧直接调用）
// ---------------------------------------------------------------------------

impl OneBotChannel {
    /// BUG-20261221-051：OneBot v11 API 应答判定（纯函数，单测直测）。
    /// retcode 0 = 成功；1 / status=="async" = 异步受理（成功语义）；
    /// 其余 retcode = 失败；retcode 缺席按 status 判（缺失且 status 也
    /// 非 ok/async = 失败，不赌）。
    fn judge_api_response(resp: serde_json::Value) -> Result<()> {
        let retcode =
            Self::parse_json_int64(resp.get("retcode").unwrap_or(&serde_json::Value::Null));
        let status = resp.get("status").and_then(|v| v.as_str()).unwrap_or("");
        let wording = resp.get("wording").and_then(|v| v.as_str()).unwrap_or("");
        match retcode {
            Some(0) | Some(1) => Ok(()),
            Some(code) => Err(NemesisError::Channel(format!(
                "OneBot API failed: retcode={code} status={status} wording={wording}"
            ))),
            None => {
                if status == "ok" || status == "async" {
                    Ok(())
                } else {
                    Err(NemesisError::Channel(format!(
                        "OneBot API failed: no retcode, status={status}"
                    )))
                }
            }
        }
    }

    /// 有界单帧写。泛型 S 同时覆盖生产（
    /// `MaybeTlsStream<TcpStream>`）与回归锁（duplex 传输——tokio 层确定性
    /// 挂起，不依赖内核缓冲行为；Windows loopback RLS 快路径缓冲可达 MB 级，
    /// 真实 TCP 挂起形态不可靠）两条路径。
    async fn ws_send_bounded<S>(
        sink: &mut futures::stream::SplitSink<
            tokio_tungstenite::WebSocketStream<S>,
            tokio_tungstenite::tungstenite::Message,
        >,
        msg: tokio_tungstenite::tungstenite::Message,
    ) -> Result<BoundedSend>
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send,
    {
        use futures::SinkExt;
        match tokio::time::timeout(
            std::time::Duration::from_secs(WS_SEND_TIMEOUT_SECS),
            sink.send(msg),
        )
        .await
        {
            Ok(Ok(())) => Ok(BoundedSend::Sent),
            Ok(Err(e)) => Err(NemesisError::Channel(format!("OneBot WS send failed: {e}"))),
            Err(_) => Ok(BoundedSend::TimedOut),
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
