//! Discord bot channel (WebSocket gateway, @mention handling, guild/DM).
//!
//! Uses the Discord Gateway API over WebSocket for receiving events and
//! the REST API for sending messages, with message splitting for Discord's
//! 2000 character limit. A typing-indicator REST wrapper exists
//! (`trigger_typing`，allow(dead_code) 镜像面) 但**未接线**到消息流——
//! BUG-20261115-018：此前 stop() 有一张永不填充的 typing_stops 表 +
//! 「Cancel all typing tasks」误导注释，已删；未来接线 typing 任务生命
//! 周期时需连同发送侧 abort 一起设计。

#![allow(dead_code)] // channel API client — full schema mirrored from Go, parts unused
use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{RwLock as TokioRwLock, broadcast};
use tracing::{debug, error, info, warn};

use nemesis_types::channel::{InboundMessage, OutboundMessage};
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel};

// ---------------------------------------------------------------------------
// Discord Gateway opcodes
// ---------------------------------------------------------------------------

mod opcode {
    pub const DISPATCH: u64 = 0;
    pub const HEARTBEAT: u64 = 1;
    pub const IDENTIFY: u64 = 2;
    pub const RESUME: u64 = 6;
    pub const RECONNECT: u64 = 7;
    pub const INVALID_SESSION: u64 = 9;
    pub const HELLO: u64 = 10;
    pub const HEARTBEAT_ACK: u64 = 11;
}

/// Build a Discord gateway heartbeat (opcode 1) payload.
fn build_heartbeat_payload(last_sequence: Option<u64>) -> serde_json::Value {
    serde_json::json!({
        "op": opcode::HEARTBEAT,
        "d": last_sequence,
    })
}

/// BUG-20261117-079：断线重连 RESUME 资格判定（纯函数，单测钉死）。
/// session_id 与 seq 双全才可 RESUME——seq 缺失时服务器无法对齐重放窗口
/// （协议要求 seq 对齐补投），回 INVALID_SESSION 只是多绕一轮，不如直接
/// IDENTIFY 一步到位。空串 session_id 视为无凭据。
fn can_resume_session(session_id: Option<&str>, seq: Option<u64>) -> bool {
    session_id.is_some_and(|s| !s.is_empty()) && seq.is_some()
}

/// 进站事件白名单（BUG-20261121-042 单一裁决点，dispatch 与测试共用）：
/// 只认 MESSAGE_CREATE。MESSAGE_UPDATE 会在编辑**和 embed unfurl**（贴
/// 链接后 Discord 自动补嵌入）时携带同一 content 重发——全量放行 = 同
/// 内容重复喂 agent（每次贴链接必双回复）；模块文档契约只承诺
/// MESSAGE_CREATE。
fn is_inbound_event(event_name: &str) -> bool {
    event_name == "MESSAGE_CREATE"
}

/// GET {api_base}/gateway/bot → WebSocket URL（status 闸单一真相源，
/// BUG-20261121-041）。Discord 401/403（token 失效/无 intent 授权）的
/// 响应体是 `{"message": "401: Unauthorized", "code": 0}` 合法 JSON——
/// 不查 status 会把真因吞成 "missing 'url' in gateway response"，token
/// 失效事故被引向「API 变更了？」的排查方向（R736 审计判定）。gateway
/// 循环（活路径）与 `get_gateway_url`（诊断路径）共用本函数。
async fn fetch_gateway_bot_url(
    http: &reqwest::Client,
    api_base: &str,
    token: &str,
) -> Result<String> {
    let url = format!("{api_base}/gateway/bot");
    let resp = http
        .get(&url)
        .header("Authorization", format!("Bot {token}"))
        .send()
        .await
        .map_err(|e| NemesisError::Channel(format!("discord gateway request failed: {e}")))?;
    let status = resp.status();
    let resp: serde_json::Value =
        nemesis_utils::http_cap::read_json_capped(resp, crate::base::API_JSON_BODY_CAP)
            .await
            .map_err(|e| NemesisError::Channel(format!("discord gateway parse failed: {e}")))?;
    if !status.is_success() {
        let msg = resp["message"].as_str().unwrap_or("unknown error");
        return Err(NemesisError::Channel(format!(
            "discord gateway failed: HTTP {status}: {msg}"
        )));
    }

    let ws_url = resp["url"]
        .as_str()
        .ok_or_else(|| NemesisError::Channel("missing 'url' in gateway response".to_string()))?;

    Ok(format!("{ws_url}/?v=10&encoding=json"))
}

/// Build a Discord gateway RESUME (opcode 6) payload——断线重连时携带
/// 旧 session_id + 最后收到的 seq，服务器补投断线窗口内的 replayed
/// DISPATCH 事件后回 RESUMED（协议语义：消息不丢）。
fn build_resume_payload(token: &str, session_id: &str, seq: u64) -> serde_json::Value {
    serde_json::json!({
        "op": opcode::RESUME,
        "d": {
            "token": token,
            "session_id": session_id,
            "seq": seq,
        }
    })
}

const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(60);
const INITIAL_BACKOFF: std::time::Duration = std::time::Duration::from_secs(1);

/// 网关写超时界（BUG-20261231-015；onebot WS_SEND_TIMEOUT_SECS=10 家族值）。
const GATEWAY_SEND_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// 停机轮询粒度（base::ws_message_or_stop 同款 200ms 家族值——discord
/// 自管 select 后就地取同值）。
const STOP_POLL_TICK: std::time::Duration = std::time::Duration::from_millis(200);

/// Default gateway intents:
/// GUILDS (1) | GUILD_MESSAGES (512) | DIRECT_MESSAGES (4096) = 4613
const DEFAULT_INTENTS: u64 = 4613;

// ---------------------------------------------------------------------------
// Discord API types
// ---------------------------------------------------------------------------

/// Discord channel configuration.
/// SEC-002（BUG-20261111-068）：bot token 脱敏。
#[derive(Clone)]
pub struct DiscordConfig {
    /// Bot token.
    pub token: String,
    /// Allowed user IDs (empty = allow all).
    pub allow_from: Vec<String>,
    /// Discord API base URL.
    pub api_base: String,
    /// Gateway intents bitmask.
    pub intents: u64,
}

crate::debug_redact::impl_redacted_debug!(DiscordConfig {
    plain { allow_from, api_base, intents }
    secret { token }
});

impl Default for DiscordConfig {
    fn default() -> Self {
        Self {
            token: String::new(),
            allow_from: Vec::new(),
            api_base: "https://discord.com/api/v10".to_string(),
            intents: DEFAULT_INTENTS,
        }
    }
}

/// Discord message object (simplified).
#[derive(Debug, Deserialize)]
pub struct DiscordMessage {
    pub id: String,
    pub channel_id: String,
    pub content: String,
    pub author: DiscordUser,
    pub guild_id: Option<String>,
    pub attachments: Vec<DiscordAttachment>,
}

/// Discord user object.
#[derive(Debug, Deserialize)]
pub struct DiscordUser {
    pub id: String,
    pub username: String,
    pub discriminator: Option<String>,
}

/// Discord attachment.
#[derive(Debug, Deserialize)]
pub struct DiscordAttachment {
    pub id: String,
    pub url: String,
    pub filename: String,
    pub content_type: Option<String>,
}

/// Parameters for creating a message.
#[derive(Serialize)]
struct CreateMessageParams {
    content: String,
}

/// Discord API response for creating a message.
#[derive(Debug, Deserialize)]
struct CreateMessageResponse {
    id: String,
}

// ---------------------------------------------------------------------------
// DiscordChannel
// ---------------------------------------------------------------------------

/// Discord channel using WebSocket Gateway for receiving and REST API for sending.
///
/// Connects to Discord Gateway over WebSocket to receive MESSAGE_CREATE events,
/// converts them to `InboundMessage`, and publishes to the bus. Uses REST API
/// for sending outbound messages.
pub struct DiscordChannel {
    base: BaseChannel,
    config: DiscordConfig,
    http: reqwest::Client,
    running: Arc<parking_lot::RwLock<bool>>,
    /// 循环代际（BUG-20261226-005）：start() bump，防退避窗内 stop→start 旧循环复活
    epoch: crate::base::LoopEpoch,
    transcriber: parking_lot::RwLock<Option<Arc<dyn crate::base::VoiceTranscriber>>>,
    /// Bus sender for publishing inbound messages.
    bus_sender: broadcast::Sender<InboundMessage>,
    /// Bot's own user ID (populated after READY event).
    bot_user_id: Arc<TokioRwLock<Option<String>>>,
    /// Session ID for resume.
    session_id: Arc<TokioRwLock<Option<String>>>,
    /// Resume gateway URL.
    resume_gateway_url: Arc<TokioRwLock<Option<String>>>,
}

impl DiscordChannel {
    /// Creates a new `DiscordChannel`.
    pub fn new(
        config: DiscordConfig,
        bus_sender: broadcast::Sender<InboundMessage>,
    ) -> Result<Self> {
        if config.token.is_empty() {
            return Err(NemesisError::Channel(
                "discord bot token is required".to_string(),
            ));
        }

        // api_base 尾斜杠归一：config 反序列化直通，用户从文档复制带尾
        // 斜杠的 base 会拼出 `//gateway` 双斜杠路径（上游归一行为不可赌，
        // 404 即通道整体断链）。同族先例 = bluesky/mastodon 构造期归一
        // （BUG-20261109-012）。所有 api_base 消费点的单一归一漏斗。
        let config = DiscordConfig {
            api_base: config.api_base.trim_end_matches('/').to_string(),
            ..config
        };

        let http = crate::base::outbound_http_client()?;

        Ok(Self {
            base: BaseChannel::new("discord"),
            config,
            http,
            running: Arc::new(parking_lot::RwLock::new(false)),
            epoch: crate::base::LoopEpoch::new(),
            transcriber: parking_lot::RwLock::new(None),
            bus_sender,
            bot_user_id: Arc::new(TokioRwLock::new(None)),
            session_id: Arc::new(TokioRwLock::new(None)),
            resume_gateway_url: Arc::new(TokioRwLock::new(None)),
        })
    }

    /// Creates a new `DiscordChannel` with a pre-configured HTTP client.
    ///
    /// Mirrors Go's `NewDiscordChannelWithClient()`. Useful for dependency injection
    /// in testing scenarios where you want to control the HTTP transport layer.
    pub fn new_with_client(
        config: DiscordConfig,
        bus_sender: broadcast::Sender<InboundMessage>,
        http: reqwest::Client,
    ) -> Result<Self> {
        if config.token.is_empty() {
            return Err(NemesisError::Channel(
                "discord bot token is required".to_string(),
            ));
        }

        // api_base 尾斜杠归一（同 new；BUG-20261109-012）。
        let config = DiscordConfig {
            api_base: config.api_base.trim_end_matches('/').to_string(),
            ..config
        };

        Ok(Self {
            base: BaseChannel::new("discord"),
            config,
            http,
            running: Arc::new(parking_lot::RwLock::new(false)),
            epoch: crate::base::LoopEpoch::new(),
            transcriber: parking_lot::RwLock::new(None),
            bus_sender,
            bot_user_id: Arc::new(TokioRwLock::new(None)),
            session_id: Arc::new(TokioRwLock::new(None)),
            resume_gateway_url: Arc::new(TokioRwLock::new(None)),
        })
    }

    /// Set the voice transcriber for audio message transcription.
    pub fn set_transcriber(&self, transcriber: Arc<dyn crate::base::VoiceTranscriber>) {
        *self.transcriber.write() = Some(transcriber);
    }

    /// Sends a message to a Discord channel via REST API.
    async fn send_discord_message(&self, channel_id: &str, content: &str) -> Result<()> {
        let url = format!("{}/channels/{}/messages", self.config.api_base, channel_id);

        let params = CreateMessageParams {
            content: content.to_string(),
        };

        let resp = self
            .http
            .post(&url)
            .header("Authorization", format!("Bot {}", self.config.token))
            .header("Content-Type", "application/json")
            .json(&params)
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("discord send failed: {e}")))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!(
                "discord send returned {status}: {body}"
            )));
        }

        Ok(())
    }

    /// Triggers typing indicator in a channel.
    pub async fn trigger_typing(&self, channel_id: &str) -> Result<()> {
        let url = format!("{}/channels/{}/typing", self.config.api_base, channel_id);

        let resp = self
            .http
            .post(&url)
            .header("Authorization", format!("Bot {}", self.config.token))
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("discord typing failed: {e}")))?;

        if resp.status().as_u16() != 204 && !resp.status().is_success() {
            debug!("[DiscordChannel] typing indicator returned non-success status");
        }

        Ok(())
    }

    /// Splits a message into chunks respecting Discord's 2000 char limit.
    pub fn split_message(content: &str, max_len: usize) -> Vec<String> {
        if content.len() <= max_len {
            return vec![content.to_string()];
        }

        let mut chunks = Vec::new();
        let mut remaining = content;

        while !remaining.is_empty() {
            if remaining.len() <= max_len {
                chunks.push(remaining.to_string());
                break;
            }

            // Floor to a char boundary so multibyte content (emoji/CJK) doesn't
            // slice mid-codepoint and panic. max_len is a byte budget from caller.
            let limit = nemesis_types::utils::floor_char_boundary(remaining, max_len);
            // Try to split at newline
            if let Some(idx) = remaining[..limit].rfind('\n') {
                // BUG-20261121-044：分隔符位于 idx 0（前导换行的超长文）时
                // 左段为空——空 chunk 送 Discord 400「Cannot send an empty
                // message」，且 send() 的 `?` 会让整条消息投递失败。跳过
                // 空段，剩余照常切。
                if idx > 0 {
                    chunks.push(remaining[..idx].to_string());
                }
                remaining = &remaining[idx + 1..];
            } else if let Some(idx) = remaining[..limit].rfind(' ') {
                if idx > 0 {
                    chunks.push(remaining[..idx].to_string());
                }
                remaining = &remaining[idx + 1..];
            } else {
                chunks.push(remaining[..limit].to_string());
                remaining = &remaining[limit..];
            }
        }

        chunks
    }

    /// Parses a Discord chat ID (just the channel ID).
    pub fn parse_chat_id(chat_id: &str) -> Result<&str> {
        if chat_id.is_empty() {
            return Err(NemesisError::Channel("empty chat ID".to_string()));
        }
        Ok(chat_id)
    }

    /// Gets the WebSocket gateway URL from the Discord API.
    ///
    /// 诊断路径薄壳（BUG-20261121-041 起）——实现单一真相源在
    /// `fetch_gateway_bot_url`（含 R736 status 闸），gateway 循环活路径
    /// 与本函数共用。
    async fn get_gateway_url(&self) -> Result<String> {
        fetch_gateway_bot_url(&self.http, &self.config.api_base, &self.config.token).await
    }

    /// Starts the WebSocket gateway receive loop in a background task.
    ///
    /// Connects to Discord Gateway, sends IDENTIFY, handles heartbeat,
    /// and parses MESSAGE_CREATE events into InboundMessages.
    fn start_gateway_loop(&self, loop_epoch: u64) {
        let token = self.config.token.clone();
        let intents = self.config.intents;
        let allow_from = self.config.allow_from.clone();
        let running = self.running.clone();
        let epoch = self.epoch.clone();
        let bus_sender = self.bus_sender.clone();
        let bot_user_id = self.bot_user_id.clone();
        let session_id_store = self.session_id.clone();
        let resume_url_store = self.resume_gateway_url.clone();

        // We need the gateway URL — spawn an async block that first fetches it
        let http = self.http.clone();
        let api_base = self.config.api_base.clone();

        tokio::spawn(async move {
            let mut backoff = INITIAL_BACKOFF;

            // BUG-20261121-041：gateway URL 首取与 WS 连接同一重试纪律——
            // 修复前任何失败（含网络抖动与 401/403 token 失效）都 `return`
            // = 通道永久死亡零重试；且活路径缺 R736 status 闸（闸落在
            // 零调用的 get_gateway_url 死码上），401/403 合法 JSON 体被吞
            // 成 "missing URL"。重试尊重 running（stop 立刻退出）。
            let gateway_url = loop {
                // BUG-20261226-005：代际失配（退避窗内 stop→start）同停机退出
                if !*running.read() || !epoch.is_current(loop_epoch) {
                    return;
                }
                match fetch_gateway_bot_url(&http, &api_base, &token).await {
                    Ok(u) => break u,
                    Err(e) => {
                        warn!(
                            "[DiscordChannel] gateway URL fetch failed: {e}, retrying in {backoff:?}"
                        );
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                    }
                }
            };

            let mut connect_url = gateway_url;
            let sequence: Arc<TokioRwLock<Option<u64>>> = Arc::new(TokioRwLock::new(None));

            loop {
                // BUG-20261226-005：代际失配（退避窗内 stop→start）同停机退出
                if !*running.read() || !epoch.is_current(loop_epoch) {
                    break;
                }

                info!("[DiscordChannel] connecting to gateway...");

                let ws_result = crate::base::ws_connect_bounded(&connect_url).await;
                let ws_stream = match ws_result {
                    Ok((stream, _)) => stream,
                    Err(e) => {
                        warn!(
                            "[DiscordChannel] gateway connection failed: {e}, retrying in {backoff:?}"
                        );
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                        continue;
                    }
                };

                backoff = INITIAL_BACKOFF;
                info!("[DiscordChannel] gateway connected");

                let (ws_tx_raw, mut ws_rx) = ws_stream.split();
                let ws_tx = Arc::new(tokio::sync::Mutex::new(ws_tx_raw));
                let mut heartbeat_handle: Option<tokio::task::JoinHandle<()>> = None;
                let heartbeat_acked = Arc::new(AtomicBool::new(true));

                // BUG-20261231-015：会话级心跳判决通道。watch（保留终值，
                // 主循环迟到读取可见）而非 Notify（notify_waiters 只唤醒
                // 已注册等待者——判决下达时主循环正在处理消息 → 通知丢失
                // → 重连永久丢失）。每个外层会话新建，无跨会话残留。
                let (heartbeat_kill_tx, mut heartbeat_kill_rx) = tokio::sync::watch::channel(false);

                // Inner message loop
                let should_reconnect = 'inner: loop {
                    // BUG-20261231-015：三臂 select（心跳判决带外通道 /
                    // 流 / 停机轮询）。不再走 base::ws_message_or_stop 双
                    // 臂形态：半开死链上 ws_rx 永久 Pending（tungstenite
                    // ClosedByUs 态仍可读、服务器无帧无 FIN → 永挂），看
                    // 门狗判决必须经带外通道唤醒主循环，且判据链绝不依赖
                    // socket 写（半开死链上任何写都挂死——判决写网络 =
                    // 看门狗自毙）。停机臂沿用 200ms 粒度家族语义
                    // （BUG-20261127-018）。
                    let msg = tokio::select! {
                        biased;
                        _ = heartbeat_kill_rx.changed() => {
                            if *heartbeat_kill_rx.borrow_and_update() {
                                warn!(
                                    "[DiscordChannel] heartbeat watchdog verdict: forcing reconnect"
                                );
                                break 'inner true;
                            }
                            continue;
                        }
                        item = ws_rx.next() => item,
                        _ = tokio::time::sleep(STOP_POLL_TICK) => {
                            if !*running.read() || !epoch.is_current(loop_epoch) {
                                break 'inner false;
                            }
                            continue;
                        }
                    };
                    // 解包 Option<Result<..>> → Message（原第一级 match 臂不变）
                    let msg = match msg {
                        Some(Ok(m)) => m,
                        Some(Err(e)) => {
                            warn!("[DiscordChannel] WebSocket error: {e}");
                            break 'inner true;
                        }
                        None => {
                            info!("[DiscordChannel] WebSocket closed");
                            break 'inner true;
                        }
                    };

                    let text = match msg {
                        tokio_tungstenite::tungstenite::Message::Text(t) => t,
                        tokio_tungstenite::tungstenite::Message::Close(_) => {
                            info!("[DiscordChannel] gateway closed by server");
                            break 'inner true;
                        }
                        _ => continue,
                    };

                    let payload: serde_json::Value = match serde_json::from_str(&text) {
                        Ok(v) => v,
                        Err(e) => {
                            warn!("[DiscordChannel] failed to parse gateway message: {e}");
                            continue;
                        }
                    };

                    let op = payload["op"].as_u64().unwrap_or(999);

                    // Update sequence number
                    if let Some(s) = payload["s"].as_u64() {
                        *sequence.write().await = Some(s);
                    }

                    match op {
                        opcode::HELLO => {
                            // 网关下发的 heartbeat_interval（毫秒）钳位：
                            // `as_u64()` 只防缺键不防 0，tokio `interval`
                            // period 为零 panic（文档明确行为）→ 心跳任务
                            // 死 → 网关断连 → 重连 HELLO 再 panic = 永久
                            // 断连循环。1s 下限（oauth <1→5 同口径先例）。
                            let interval = sanitize_heartbeat_interval_ms(
                                payload["d"]["heartbeat_interval"].as_u64(),
                            );
                            debug!("[DiscordChannel] HELLO: heartbeat_interval={interval}ms");

                            // Spawn heartbeat task
                            if let Some(h) = heartbeat_handle.take() {
                                h.abort();
                            }
                            heartbeat_acked.store(true, Ordering::Relaxed);
                            let hb_sink = ws_tx.clone();
                            let hb_seq = sequence.clone();
                            let hb_acked = heartbeat_acked.clone();
                            let hb_running = running.clone();
                            let hb_kill_tx = heartbeat_kill_tx.clone();
                            heartbeat_handle = Some(tokio::spawn(async move {
                                let mut ticker = tokio::time::interval(
                                    std::time::Duration::from_millis(interval),
                                );
                                // 默认 Burst 在挂起恢复后把错过的
                                // 心跳逐个补发——网关被心跳洪泛。Delay 从当前时刻重排。
                                ticker.set_missed_tick_behavior(
                                    tokio::time::MissedTickBehavior::Delay,
                                );
                                ticker.tick().await; // skip first tick
                                loop {
                                    if !*hb_running.read() {
                                        return;
                                    }
                                    ticker.tick().await;

                                    if !hb_acked.swap(false, Ordering::Relaxed) {
                                        warn!(
                                            "[DiscordChannel] heartbeat not ACKed, forcing reconnect"
                                        );
                                        // BUG-20261231-015：判决绝不写网络——
                                        // 半开死链上 close() 写 Close 帧挂死
                                        // （零窗口对端永久 / 丢包路径等重传窗
                                        // 口分钟级）= 看门狗自毙、verdict 永不
                                        // 送达。经 watch 带外通道递交，重连拆
                                        // 解由外层 abort + split 半部 drop 完
                                        // 成（网关按断连处理，RESUME 凭据仍可
                                        // 补投断线窗口内消息）。
                                        let _ = hb_kill_tx.send(true);
                                        return;
                                    }

                                    let seq = *hb_seq.read().await;
                                    let hb_payload = build_heartbeat_payload(seq);
                                    let text = match serde_json::to_string(&hb_payload) {
                                        Ok(s) => s,
                                        Err(e) => {
                                            error!(
                                                "[DiscordChannel] heartbeat serialize failed: {e}"
                                            );
                                            let _ = hb_kill_tx.send(true);
                                            return;
                                        }
                                    };
                                    // BUG-20261231-015：心跳写经超时界——
                                    // 任务退出必须可观测（kill 判决），不许
                                    // 挂死在半开死链上无声消失。
                                    let mut sink = hb_sink.lock().await;
                                    let sent = bounded_gateway_send(
                                        &mut *sink,
                                        tokio_tungstenite::tungstenite::Message::Text(text.into()),
                                        GATEWAY_SEND_TIMEOUT,
                                    )
                                    .await;
                                    drop(sink);
                                    if !sent {
                                        let _ = hb_kill_tx.send(true);
                                        return;
                                    }
                                    debug!("[DiscordChannel] heartbeat sent (seq={:?})", seq);
                                }
                            }));

                            // BUG-20261117-079：有完整会话凭据（session_id+seq）
                            // 先试 RESUME 补投断线窗口内消息；服务器判不可恢复
                            // 回 INVALID_SESSION(false) → 清凭据 → 下轮走
                            // IDENTIFY。旧实现无条件 IDENTIFY：重连永远全新
                            // 会话，断线窗口内消息全丢，且频繁断线反复 IDENTIFY
                            // 撞 identify rate limit。RESUMED 应答分支与
                            // INVALID_SESSION 清理逻辑此前都在场，唯发送分支
                            // 缺失（半成品 RESUME）。
                            let sid = session_id_store.read().await.clone();
                            let seq = *sequence.read().await;
                            let resuming = can_resume_session(sid.as_deref(), seq);
                            let hello_reply = if resuming {
                                build_resume_payload(
                                    &token,
                                    sid.as_deref().unwrap_or_default(),
                                    seq.unwrap_or(0),
                                )
                            } else {
                                serde_json::json!({
                                    "op": opcode::IDENTIFY,
                                    "d": {
                                        "token": &token,
                                        "intents": intents,
                                        "properties": {
                                            "os": "linux",
                                            "browser": "nemesisbot",
                                            "device": "nemesisbot"
                                        }
                                    }
                                })
                            };

                            // BUG-20261231-015：握手写同走超时界（刚拨通的
                            // 连接缓冲为空、写基本即时；界是防御性兜底——
                            // accept 后即零窗口的病态服务器同样存在）。
                            let hello_msg = tokio_tungstenite::tungstenite::Message::Text(
                                serde_json::to_string(&hello_reply).unwrap().into(),
                            );
                            let mut sink = ws_tx.lock().await;
                            let sent =
                                bounded_gateway_send(&mut *sink, hello_msg, GATEWAY_SEND_TIMEOUT)
                                    .await;
                            drop(sink);
                            if !sent {
                                error!(
                                    "[DiscordChannel] failed to send {}",
                                    if resuming { "RESUME" } else { "IDENTIFY" }
                                );
                                break 'inner true;
                            }
                        }

                        opcode::DISPATCH => {
                            let event_name = payload["t"].as_str().unwrap_or("");
                            let d = &payload["d"];

                            match event_name {
                                "READY" => {
                                    let user_id =
                                        d["user"]["id"].as_str().unwrap_or("").to_string();
                                    let username =
                                        d["user"]["username"].as_str().unwrap_or("unknown");
                                    let sid = d["session_id"].as_str().unwrap_or("").to_string();
                                    let resume_url =
                                        d["resume_gateway_url"].as_str().unwrap_or("").to_string();

                                    *bot_user_id.write().await = Some(user_id);
                                    *session_id_store.write().await = Some(sid);
                                    if !resume_url.is_empty() {
                                        *resume_url_store.write().await = Some(resume_url);
                                    }

                                    info!("[DiscordChannel] bot ready: {username}");
                                }

                                // BUG-20261121-042：进站白名单只认
                                // MESSAGE_CREATE——MESSAGE_UPDATE 在编辑与
                                // embed unfurl 时携带同一 content 重发，
                                // 放行即同内容重复 agent 轮次（每次贴链接
                                // 必双回复）。裁决点=is_inbound_event。
                                e if is_inbound_event(e) => {
                                    if let Some(inbound) =
                                        Self::parse_gateway_message(d, &bot_user_id, &allow_from)
                                            .await
                                    {
                                        debug!(
                                            "[DiscordChannel] {} from {} in channel {}",
                                            event_name, inbound.sender_id, inbound.chat_id
                                        );
                                        if bus_sender.send(inbound).is_err() {
                                            warn!(
                                                "[DiscordChannel] failed to publish inbound message (no receivers)"
                                            );
                                        }
                                    }
                                }

                                "RESUMED" => {
                                    info!("[DiscordChannel] session resumed successfully");
                                }

                                _ => {
                                    debug!("[DiscordChannel] event: {event_name}");
                                }
                            }
                        }

                        opcode::HEARTBEAT => {
                            let seq = *sequence.read().await;
                            let hb = build_heartbeat_payload(seq);
                            // BUG-20261231-015：服务器点名心跳的应答写同走
                            // 超时界——半开死链上无界写会挂死主循环（与
                            // 心跳任务同病），失败按断连处理走重连。
                            let hb_msg = tokio_tungstenite::tungstenite::Message::Text(
                                serde_json::to_string(&hb).unwrap().into(),
                            );
                            let mut sink = ws_tx.lock().await;
                            let sent =
                                bounded_gateway_send(&mut *sink, hb_msg, GATEWAY_SEND_TIMEOUT)
                                    .await;
                            drop(sink);
                            if !sent {
                                warn!(
                                    "[DiscordChannel] HEARTBEAT reply send failed, forcing reconnect"
                                );
                                break 'inner true;
                            }
                            heartbeat_acked.store(false, Ordering::Relaxed);
                        }

                        opcode::HEARTBEAT_ACK => {
                            debug!("[DiscordChannel] heartbeat ACK received");
                            heartbeat_acked.store(true, Ordering::Relaxed);
                        }

                        opcode::RECONNECT => {
                            info!("[DiscordChannel] server requested reconnect");
                            break 'inner true;
                        }

                        opcode::INVALID_SESSION => {
                            let resumable = payload["d"].as_bool().unwrap_or(false);
                            if !resumable {
                                *session_id_store.write().await = None;
                                *sequence.write().await = None;
                            }
                            break 'inner true;
                        }

                        _ => {
                            debug!("[DiscordChannel] unknown opcode {op}");
                        }
                    }
                };

                // Tear down heartbeat task
                if let Some(h) = heartbeat_handle.take() {
                    h.abort();
                }

                // BUG-20261226-005：代际失配同停机（重连退避睡眠窗内 stop→start）
                if !should_reconnect || !*running.read() || !epoch.is_current(loop_epoch) {
                    break;
                }

                // Try resume URL if available
                if let Some(ref url) = *resume_url_store.read().await {
                    connect_url = format!("{url}/?v=10&encoding=json");
                }

                warn!("[DiscordChannel] reconnecting in {backoff:?}");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }

            info!("[DiscordChannel] gateway loop stopped");
        });
    }

    /// Parses a Discord MESSAGE_CREATE/UPDATE payload into an InboundMessage.
    async fn parse_gateway_message(
        d: &serde_json::Value,
        bot_user_id: &Arc<TokioRwLock<Option<String>>>,
        allow_from: &[String],
    ) -> Option<InboundMessage> {
        let author = d.get("author")?;
        let author_id = author["id"].as_str()?;

        // Filter out bot's own messages
        if let Some(ref bid) = *bot_user_id.read().await
            && author_id == bid
        {
            return None;
        }

        // Filter out other bots
        if author["bot"].as_bool() == Some(true) {
            return None;
        }

        // Filter by allowed users
        if !allow_from.is_empty() && !crate::base::allow_list_contains(allow_from, author_id) {
            debug!("[DiscordChannel] ignoring message from unlisted user {author_id}");
            return None;
        }

        let content_text = d["content"].as_str().unwrap_or("");
        if content_text.is_empty() {
            return None;
        }

        let channel_id = d["channel_id"].as_str()?;
        let message_id = d["id"].as_str().unwrap_or("0");
        let username = author["username"].as_str().unwrap_or("Unknown");

        let mut metadata = HashMap::new();
        metadata.insert("message_id".to_string(), message_id.to_string());
        metadata.insert("user_id".to_string(), author_id.to_string());
        metadata.insert("username".to_string(), username.to_string());

        // Check if group message (guild_id present)
        // D4-A 批次一（R6110 立案，2026-12-14 用户裁决 A）：路由元数据契约履约：peer_kind/peer_id 路由元数据（telegram 参照契约）——有
        // guild = 群聊恒 per-peer（agent:discord:group:<guild_id>）不再
        // 塌缩 agent:main:main 互串（guild 内会话粒度 = guild 级，与既有
        // guild_id 绑定维度同源）；无 guild = DM direct（dm_scope Main 不动）。
        let is_guild_message = d["guild_id"].as_str().is_some();
        if let Some(guild_id) = d["guild_id"].as_str() {
            metadata.insert("guild_id".to_string(), guild_id.to_string());
            metadata.insert("is_group".to_string(), "true".to_string());
        }
        metadata.insert(
            "peer_kind".to_string(),
            if is_guild_message { "group" } else { "direct" }.to_string(),
        );
        metadata.insert(
            "peer_id".to_string(),
            if is_guild_message {
                d["guild_id"].as_str().unwrap_or_default().to_string()
            } else {
                author_id.to_string()
            },
        );

        // Check if bot was mentioned
        if let Some(ref bid) = *bot_user_id.read().await {
            let mentioned_in_array = d["mentions"]
                .as_array()
                .map(|arr| arr.iter().any(|m| m["id"].as_str() == Some(bid.as_str())))
                .unwrap_or(false);
            let mentioned_in_content = content_text.contains(&format!("<@{bid}>"))
                || content_text.contains(&format!("<@!{bid}>"));
            if mentioned_in_array || mentioned_in_content {
                metadata.insert("was_mentioned".to_string(), "true".to_string());
            }
        }

        // Build sender_id
        let sender_id = author_id.to_string();

        Some(
            InboundMessage::user_ingress(
                "discord".to_string(),
                sender_id,
                channel_id.to_string(),
                content_text.to_string(),
            )
            .with_metadata_map(metadata),
        )
    }
}

#[async_trait]
impl Channel for DiscordChannel {
    fn name(&self) -> &str {
        self.base.name()
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    async fn start(&self) -> Result<()> {
        // BUG-20261121-043：幂等启动守卫（telegram BUG-20261110-037 同款
        // 纪律）——重复 start 会 spawn 第二个 gateway loop，双 IDENTIFY
        // 同 token 互踢 session。已运行时诚实跳过。
        if self.base.is_running() {
            info!("[DiscordChannel] already running; skipping duplicate start");
            return Ok(());
        }
        info!("[DiscordChannel] starting bot");

        // 先置位再 spawn：gateway loop 与 URL fetch 循环都以 running 为
        // 生存旗标，spawn 后再置位存在「task 先跑读到 false → 自杀」窗口
        // （tokio 多线程调度下 spawn 即可能并发执行）。
        *self.running.write() = true;
        self.base.set_enabled(true);
        // BUG-20261121-043：此前从未 set_running——trait is_running()（读
        // base running 旗标）恒 false，违反「start 成功后、stop 前为
        // running」契约，manager 的运行中守卫对本通道失效。
        self.base.set_running(true);

        // Start the WebSocket gateway receive loop
        // BUG-20261226-005：代际 +1 并捕获进本代循环——退避睡眠窗内
        // stop→start 后旧代循环在任一检查点失配即退，不复活成第二条会话
        let loop_epoch = self.epoch.bump();
        self.start_gateway_loop(loop_epoch);

        // BUG-20261204-021：gateway loop 是 fire-and-forget spawn，此刻
        // 尚无任何连接尝试——真连接由 gateway handler 事件的
        // 「gateway connected」上报，此处只声明生命周期事实。
        info!("[DiscordChannel] gateway loop spawned");
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[DiscordChannel] stopping bot");
        *self.running.write() = false;
        self.base.set_enabled(false);
        self.base.set_running(false);

        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !*self.running.read() {
            return Err(NemesisError::Channel("discord bot not running".to_string()));
        }

        if msg.chat_id.is_empty() {
            return Err(NemesisError::Channel("channel ID is empty".to_string()));
        }

        if msg.content.is_empty() {
            return Ok(());
        }

        self.base.record_sent();

        let chunks = Self::split_message(&msg.content, 2000);
        for chunk in chunks {
            self.send_discord_message(&msg.chat_id, &chunk).await?;
        }

        Ok(())
    }
}

/// HELLO `heartbeat_interval`（毫秒）钳位：缺失回落官方常见值 45_000；
/// 0 钳到 1_000 下限——tokio `interval` period 为零时 panic（文档明确
/// 行为，本仓回归锁守卫该行为前提），心跳任务死后网关断连、重连
/// HELLO 再触发同款 panic = 永久断连循环。
fn sanitize_heartbeat_interval_ms(raw: Option<u64>) -> u64 {
    raw.unwrap_or(45_000).max(1_000)
}

/// BUG-20261231-015：网关写路径统一超时界。半开死链（对端消失无 FIN/RST
/// ——NAT 表项过期/服务器掉电/中间设备静默丢包）上的写永不完成：正常
/// 丢包路径要等重传超时（分钟级），零窗口对端写永久挂起。所有网关写
/// （心跳 / HEARTBEAT 应答 / HELLO IDENTIFY/RESUME）一律经本函数上界。
/// 返回 false = 失败或超时，调用方触发重连。锁获取不在界内：心跳侧写
/// 已上界，ws_tx 锁最长被持有 GATEWAY_SEND_TIMEOUT，主循环侧锁获取至多
/// 等同一时长（写竞争面唯一）。
async fn bounded_gateway_send<S>(
    sink: &mut S,
    msg: tokio_tungstenite::tungstenite::Message,
    max_wait: std::time::Duration,
) -> bool
where
    S: futures::Sink<tokio_tungstenite::tungstenite::Message> + Unpin,
    S::Error: std::fmt::Display,
{
    match tokio::time::timeout(max_wait, sink.send(msg)).await {
        Ok(Ok(())) => true,
        Ok(Err(e)) => {
            warn!("[DiscordChannel] gateway send failed: {e}");
            false
        }
        Err(_) => {
            warn!("[DiscordChannel] gateway send timed out ({max_wait:?}), treating as dead link");
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
