//! WhatsApp bridge channel (HTTP/WebSocket connection).
//!
//! Connects to a WhatsApp bridge (e.g. whatsapp-web.js or baileys bridge)
//! via HTTP for sending and WebSocket for receiving. Falls back to
//! a simple HTTP POST/GET pattern when WebSocket is unavailable.

#![allow(dead_code)] // channel API client — full schema mirrored from Go, parts unused
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use nemesis_types::channel::{InboundMessage, OutboundMessage};
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel};

/// Initial backoff duration for reconnect.
const INITIAL_BACKOFF: std::time::Duration = std::time::Duration::from_secs(1);
/// Maximum backoff duration.
const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(60);
/// Base receive poll interval（退避降级后成功路径恢复到此档，BUG-20261114-054）。
const RECEIVE_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// WhatsApp channel configuration.
/// SEC-002（BUG-20261111-068）：api_key / proxy（可带 userinfo 凭据）脱敏
/// （均为 Option 形态）。
#[derive(Clone, Default)]
pub struct WhatsAppConfig {
    /// Bridge URL (HTTP or WebSocket).
    pub bridge_url: String,
    /// API key for bridge authentication.
    pub api_key: Option<String>,
    /// Optional proxy URL for bridge connections (bridge may be remote).
    pub proxy: Option<String>,
    /// Allowed sender IDs (empty = allow all).
    pub allow_from: Vec<String>,
}

crate::debug_redact::impl_redacted_debug!(WhatsAppConfig {
    plain { bridge_url, allow_from }
    secret {}
    opt_secret { api_key, proxy }
});

/// WhatsApp inbound message format.
#[derive(Debug, Deserialize)]
pub struct WhatsAppInboundMessage {
    #[serde(rename = "type")]
    pub msg_type: Option<String>,
    pub from: Option<String>,
    pub chat: Option<String>,
    pub content: Option<String>,
    pub id: Option<String>,
    pub from_name: Option<String>,
    pub media: Option<Vec<String>>,
}

/// WhatsApp outbound message format.
#[derive(Serialize)]
struct WhatsAppOutboundMessage {
    #[serde(rename = "type")]
    msg_type: String,
    to: String,
    content: String,
}

/// Bridge API response.
#[derive(Debug, Deserialize)]
struct BridgeResponse {
    success: Option<bool>,
    error: Option<String>,
}

/// WhatsApp channel using a bridge connection.
pub struct WhatsAppChannel {
    base: BaseChannel,
    config: WhatsAppConfig,
    http: reqwest::Client,
    running: Arc<parking_lot::RwLock<bool>>,
    /// Bus sender for publishing inbound messages to the agent engine.
    bus_sender: broadcast::Sender<InboundMessage>,
    /// Cancellation sender for the receive loop.
    cancel_tx: parking_lot::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl WhatsAppChannel {
    /// Creates a new `WhatsAppChannel`.
    pub fn new(
        config: WhatsAppConfig,
        bus_sender: broadcast::Sender<InboundMessage>,
    ) -> Result<Self> {
        if config.bridge_url.is_empty() {
            return Err(NemesisError::Channel(
                "whatsapp bridge_url is required".to_string(),
            ));
        }

        let mut client_builder = crate::base::outbound_http_builder();

        // Apply proxy if configured (bridge may be remote)
        if let Some(ref proxy_url) = config.proxy
            && !proxy_url.is_empty()
        {
            match reqwest::Proxy::all(proxy_url.as_str()) {
                Ok(proxy) => {
                    client_builder = client_builder.proxy(proxy);
                }
                Err(e) => {
                    // proxy 是 opt_secret（userinfo 凭据面，SEC-002 口径，
                    // 与 Debug 脱敏同判）——日志只落 scheme 不落完整 URL，
                    // 不落原值（BUG-20261120-018：telegram 同形位点 005 已
                    // 修，本位点同族漏网；单一真相源 nemesis_utils::proxy_redact）。
                    warn!(
                        "[WhatsAppChannel] invalid proxy URL ({}): {e}",
                        nemesis_utils::proxy_redact::redact_proxy_for_log(proxy_url)
                    );
                }
            }
        }

        let http = client_builder
            .build()
            .map_err(|e| NemesisError::Channel(format!("failed to create HTTP client: {e}")))?;

        Ok(Self {
            base: BaseChannel::new("whatsapp"),
            config,
            http,
            running: Arc::new(parking_lot::RwLock::new(false)),
            bus_sender,
            cancel_tx: parking_lot::Mutex::new(None),
        })
    }

    /// Returns the bridge URL.
    pub fn bridge_url(&self) -> &str {
        &self.config.bridge_url
    }

    /// Processes an inbound message from the bridge.
    pub fn process_inbound(
        &self,
        msg: &WhatsAppInboundMessage,
    ) -> Option<(String, String, String)> {
        let msg_type = msg.msg_type.as_deref().unwrap_or("");
        if msg_type != "message" {
            return None;
        }

        let sender_id = msg.from.as_deref().unwrap_or("unknown");
        let chat_id = msg.chat.as_deref().unwrap_or(sender_id);
        let content = msg.content.as_deref().unwrap_or("");

        Some((
            sender_id.to_string(),
            chat_id.to_string(),
            content.to_string(),
        ))
    }

    /// Sends a message via the bridge HTTP API.
    pub async fn send_via_bridge(&self, to: &str, content: &str) -> Result<()> {
        let msg = WhatsAppOutboundMessage {
            msg_type: "text".to_string(),
            to: to.to_string(),
            content: content.to_string(),
        };

        let url = format!("{}/send", self.config.bridge_url.trim_end_matches('/'));
        let mut req = self.http.post(&url).json(&msg);

        if let Some(ref key) = self.config.api_key {
            req = req.header("Authorization", format!("Bearer {key}"));
        }

        let resp = req
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("whatsapp bridge send failed: {e}")))?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!(
                "whatsapp bridge error: {body}"
            )));
        }

        Ok(())
    }

    /// BUG-20261114-054 轮询节奏决策（纯函数可单测）：连错 >3 晋升退避档
    /// （Some = 用该周期重建 interval），否则维持现档。
    fn poll_period_on_error(
        consecutive_errors: u32,
        backoff: std::time::Duration,
    ) -> Option<std::time::Duration> {
        (consecutive_errors > 3).then_some(backoff)
    }

    /// 成功路径：处于退避档则回基础档（Some），未降级不动（None）。
    /// 旧代码只复位 backoff 变量、从不重建 interval——一次 ≥4 连错的瞬态
    /// 断连后轮询永久停留在 MAX 档（收件延迟恒 60s）。
    fn poll_period_on_success(
        degraded: bool,
        base: std::time::Duration,
    ) -> Option<std::time::Duration> {
        degraded.then_some(base)
    }

    /// Starts a polling loop to receive messages from the bridge.
    fn spawn_receive_loop(&self) {
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        *self.cancel_tx.lock() = Some(cancel_tx);

        let base_url = self.config.bridge_url.trim_end_matches('/').to_string();
        let api_key = self.config.api_key.clone();
        let http = self.http.clone();
        let running = self.running.clone();
        let bus_sender = self.bus_sender.clone();
        let allow_from = self.config.allow_from.clone();

        tokio::spawn(async move {
            let mut cancel_rx = cancel_rx;
            let url = format!("{base_url}/receive");
            let mut interval = tokio::time::interval(RECEIVE_POLL_INTERVAL);
            // 默认 Burst 在挂起恢复后把错过的 tick 逐个补发
            // ——bridge 被密集轮询（重建的 backoff interval 同）。Delay 从当前
            // 时刻重排。
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut backoff = INITIAL_BACKOFF;
            let mut consecutive_errors = 0u32;
            // BUG-20261114-054：interval 是否处于退避档（>3 连错时重建为
            // backoff 档）。成功路径据此重建回基础档——backoff 变量复位
            // 不触碰 interval 周期，必须有显式恢复臂。
            let mut degraded = false;

            loop {
                tokio::select! {
                    _ = &mut cancel_rx => {
                        info!("[WhatsAppChannel] receive loop shutting down");
                        break;
                    }
                    _ = interval.tick() => {
                        if !*running.read() {
                            break;
                        }

                        let mut req = http.get(&url);
                        if let Some(ref key) = api_key {
                            req = req.header("Authorization", format!("Bearer {key}"));
                        }

                        match req.send().await {
                            Ok(resp) if resp.status().is_success() => {
                                consecutive_errors = 0;
                                backoff = INITIAL_BACKOFF;
                                if let Some(period) =
                                    Self::poll_period_on_success(degraded, RECEIVE_POLL_INTERVAL)
                                {
                                    interval = tokio::time::interval(period);
                                    interval.set_missed_tick_behavior(
                                        tokio::time::MissedTickBehavior::Delay,
                                    );
                                    degraded = false;
                                }

                                // BUG-20261208-066：泛型 T 用法不可推断，恢复迁移丢失的 turbofish。
                                match nemesis_utils::http_cap::read_json_capped::<
                                    Vec<WhatsAppInboundMessage>,
                                >(
                                    resp,
                                    // BUG-20261207-042：批量拉取端点走 16MB 帽
                                    // （轮询间隙积压消息一次交付，4MB 通用帽会
                                    // 把极端积压永久卡死在超帽循环里）。
                                    crate::base::BATCH_RECEIVE_BODY_CAP,
                                )
                                .await
                                {
                                    Ok(messages) => {
                                        for msg in &messages {
                                        // Only process message type
                                        let msg_type = msg.msg_type.as_deref().unwrap_or("");
                                        if msg_type != "message" {
                                            continue;
                                        }

                                        let sender_id = msg.from.as_deref().unwrap_or("unknown").to_string();

                                        // Check allow list
                                        if !allow_from.is_empty()
                                            && !crate::base::allow_list_contains(&allow_from, &sender_id)
                                        {
                                            debug!(sender_id = %sender_id, "[WhatsAppChannel] message filtered by allow_list");
                                            continue;
                                        }

                                        let chat_id = msg.chat.as_deref().unwrap_or(&sender_id).to_string();
                                        let content = msg.content.as_deref().unwrap_or("").to_string();

                                        if content.is_empty() {
                                            continue;
                                        }

                                        let mut metadata = std::collections::HashMap::new();
                                        if let Some(ref id) = msg.id {
                                            metadata.insert("message_id".to_string(), id.clone());
                                        }
                                        if let Some(ref name) = msg.from_name {
                                            metadata.insert("from_name".to_string(), name.clone());
                                        }

                                        let inbound = InboundMessage::user_ingress("whatsapp".to_string(), sender_id.clone(), chat_id.clone(), content)
                                        .with_session_key(format!("whatsapp:{}", chat_id))
                                        .with_metadata_map(metadata);

                                        info!(
                                            sender_id = %inbound.sender_id,
                                            chat_id = %inbound.chat_id,
                                            "[WhatsAppChannel] received message from bridge"
                                        );

                                        if let Err(e) = bus_sender.send(inbound) {
                                            warn!("[WhatsAppChannel] failed to publish inbound message: {e}");
                                        }
                                    }
                                    }
                                    Err(e) => {
                                        // 解析失败诚实告警（BUG-20261125-033）：200+垃圾体
                                        // 此前被 `if let Ok` 静默吞——该轮全部消息零信号丢失
                                        // （静默吞家族，BUG-20261125-031 同族口径）。HTTP 已
                                        // 成功，不计入 consecutive_errors（不触发退避降级）。
                                        warn!(error = %e, "[WhatsAppChannel] bridge poll response parse failed, messages in this poll lost");
                                    }
                                }
                            }
                            Ok(resp) => {
                                consecutive_errors += 1;
                                warn!(status = %resp.status(), "[WhatsAppChannel] bridge poll returned error");
                                if let Some(period) =
                                    Self::poll_period_on_error(consecutive_errors, backoff)
                                {
                                    interval = tokio::time::interval(period);
                                    interval.set_missed_tick_behavior(
                                        tokio::time::MissedTickBehavior::Delay,
                                    );
                                    degraded = true;
                                    backoff = (backoff * 2).min(MAX_BACKOFF);
                                    interval.tick().await; // skip first tick
                                }
                            }
                            Err(e) => {
                                consecutive_errors += 1;
                                warn!(error = %e, "[WhatsAppChannel] bridge poll failed");
                                if let Some(period) =
                                    Self::poll_period_on_error(consecutive_errors, backoff)
                                {
                                    interval = tokio::time::interval(period);
                                    interval.set_missed_tick_behavior(
                                        tokio::time::MissedTickBehavior::Delay,
                                    );
                                    degraded = true;
                                    backoff = (backoff * 2).min(MAX_BACKOFF);
                                    interval.tick().await; // skip first tick
                                }
                            }
                        }
                    }
                }
            }

            info!("[WhatsAppChannel] receive loop stopped");
        });
    }
}

#[async_trait]
impl Channel for WhatsAppChannel {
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
            info!("[WhatsAppChannel] already running, skipping duplicate start");
            return Ok(());
        }
        info!(url = %self.config.bridge_url, "[WhatsAppChannel] starting WhatsApp channel");
        *self.running.write() = true;
        self.base.set_running(true);
        self.base.set_enabled(true);

        // Start the receive loop
        self.spawn_receive_loop();

        // BUG-20261204-021：receive loop 是 fire-and-forget spawn，此刻
        // 零连接尝试（长轮询在 spawned task 内异步进行）——原文
        // 「channel connected」在打出的瞬间即为失实。
        info!("[WhatsAppChannel] receive loop spawned");
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[WhatsAppChannel] stopping WhatsApp channel");
        *self.running.write() = false;
        // BUG-20261125-019：对称清 base 旗标（契约面见 start 内注释）。
        self.base.set_running(false);
        self.base.set_enabled(false);

        // Cancel the receive loop
        if let Some(tx) = self.cancel_tx.lock().take() {
            let _ = tx.send(());
        }

        info!("[WhatsAppChannel] channel stopped");
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !*self.running.read() {
            return Err(NemesisError::Channel(
                "whatsapp connection not established".to_string(),
            ));
        }

        self.base.record_sent();

        debug!(chat_id = %msg.chat_id, "[WhatsAppChannel] channel sending message");

        // BUG-20261114-053：桥不可达不再入队假成功——outbound_queue 生产零
        // 消费者（drain_outbound 只有测试调用），入队=静默丢消息且对调用方
        // 谎报 Ok。诚实报错交 manager 记 warn（maixcam BUG-20261114-053
        // 同族同口径）。
        self.send_via_bridge(&msg.chat_id, &msg.content).await
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
