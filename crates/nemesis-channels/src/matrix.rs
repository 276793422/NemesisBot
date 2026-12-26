//! Matrix channel (/sync long polling, incremental sync, room events).
//!
//! Uses the Matrix Client-Server API with long-poll /sync for receiving
//! messages and /rooms/{roomId}/send/m.room.message for sending.

use async_trait::async_trait;
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use nemesis_types::channel::{InboundMessage, OutboundMessage};
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel};

/// Matrix channel configuration.
/// SEC-002（BUG-20261111-068）：access_token 脱敏（room_id 是 plain Option）。
#[derive(Clone)]
pub struct MatrixConfig {
    /// Homeserver URL (e.g. "https://matrix.org").
    pub homeserver: String,
    /// User ID (e.g. "@bot:matrix.org").
    pub user_id: String,
    /// Access token.
    pub access_token: String,
    /// Default room ID.
    pub room_id: Option<String>,
    /// Allowed sender IDs.
    pub allow_from: Vec<String>,
}

crate::debug_redact::impl_redacted_debug!(MatrixConfig {
    plain { homeserver, user_id, room_id, allow_from }
    secret { access_token }
});

/// Matrix sync response.
#[derive(Debug, Deserialize)]
pub struct MatrixSyncResponse {
    pub next_batch: String,
    pub rooms: Option<MatrixRooms>,
}

/// Matrix rooms section.
#[derive(Debug, Deserialize)]
pub struct MatrixRooms {
    pub join: Option<std::collections::HashMap<String, MatrixJoinedRoom>>,
}

/// A joined room in sync response.
#[derive(Debug, Deserialize)]
pub struct MatrixJoinedRoom {
    pub timeline: Option<MatrixTimeline>,
}

/// Room timeline.
#[derive(Debug, Deserialize)]
pub struct MatrixTimeline {
    pub events: Vec<MatrixEvent>,
}

/// A Matrix event.
#[derive(Debug, Deserialize)]
pub struct MatrixEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub content: Option<MatrixContent>,
    pub sender: Option<String>,
    pub event_id: Option<String>,
    pub origin_server_ts: Option<i64>,
}

/// Matrix event content.
#[derive(Debug, Deserialize)]
pub struct MatrixContent {
    pub msgtype: Option<String>,
    pub body: Option<String>,
}

/// Matrix send response.
#[derive(Debug, Deserialize)]
struct MatrixSendResponse {
    event_id: String,
}

/// Matrix whoami response.
#[derive(Debug, Deserialize)]
struct MatrixWhoamiResponse {
    user_id: String,
}

/// Matrix channel using Client-Server API.
pub struct MatrixChannel {
    base: BaseChannel,
    config: MatrixConfig,
    http: reqwest::Client,
    running: Arc<parking_lot::RwLock<bool>>,
    /// 循环代际（BUG-20261226-005）：start() bump，防退避窗内 stop→start 旧循环复活
    epoch: crate::base::LoopEpoch,
    since_token: Arc<parking_lot::RwLock<Option<String>>>,
    /// BUG-20261201-123：event_id 有界去重（base::EventDedup 家族件——
    /// feishu/dingtalk/slack 三通道已接，本通道漏接）。/sync 语义下重复
    /// 投递真实可达：next_batch 缺失轮（since 不推进）下轮重拉同窗口、
    /// homeserver at-least-once 重推。键缺失保守放行宁重复不丢。
    event_dedup: Arc<crate::base::EventDedup>,
    bus_sender: broadcast::Sender<InboundMessage>,
}

impl MatrixChannel {
    /// Creates a new `MatrixChannel`.
    pub fn new(
        config: MatrixConfig,
        bus_sender: broadcast::Sender<InboundMessage>,
    ) -> Result<Self> {
        if config.homeserver.is_empty() || config.access_token.is_empty() {
            return Err(NemesisError::Channel(
                "matrix homeserver and access_token are required".to_string(),
            ));
        }

        // BUG-20261221-046：user_id（bot 自身 MX ID）是自回声闸的唯一防线——
        // /sync 会送回 bot 自己发出的 m.room.message，`sender == bot_user_id`
        // 不成立时每条 bot 回复都被当新消息再答 = 无限自对话循环（event_id
        // 去重拦不住：每轮新事件）。配置层 serde 缺省空串、装配层直传，构造
        // 期 loud 拒绝（不安全形态宁拒不起）。
        if config.user_id.trim().is_empty() {
            return Err(NemesisError::Channel(
                "matrix user_id is required (bot 自身 MX ID，如 @bot:matrix.org；\
                 缺失时自回声闸失效会无限自对话)"
                    .to_string(),
            ));
        }

        let homeserver = config.homeserver.trim_end_matches('/').to_string();

        Ok(Self {
            base: BaseChannel::new("matrix"),
            config: MatrixConfig {
                homeserver,
                ..config
            },
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(120))
                // 凭据随重定向跨主机泄漏防线（nemesis-utils::http_redirect
                // 同源跟随/跨源终停；matrix 独立 builder 不走 base 共享面）。
                .redirect(nemesis_utils::http_redirect::no_cross_host_redirect_policy())
                .build()
                .map_err(|e| NemesisError::Channel(format!("HTTP client creation failed: {e}")))?,
            running: Arc::new(parking_lot::RwLock::new(false)),
            epoch: crate::base::LoopEpoch::new(),
            since_token: Arc::new(parking_lot::RwLock::new(None)),
            event_dedup: Arc::new(crate::base::EventDedup::new()),
            bus_sender,
        })
    }

    /// Returns the homeserver URL.
    pub fn homeserver(&self) -> &str {
        &self.config.homeserver
    }

    /// Verifies credentials via /account/whoami.
    pub async fn verify_credentials(&self) -> Result<String> {
        let url = format!(
            "{}/_matrix/client/v3/account/whoami",
            self.config.homeserver
        );

        let resp = self
            .http
            .get(&url)
            .header(
                "Authorization",
                format!("Bearer {}", self.config.access_token),
            )
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("matrix whoami failed: {e}")))?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!(
                "matrix whoami error: {body}"
            )));
        }

        let result: MatrixWhoamiResponse =
            nemesis_utils::http_cap::read_json_capped(resp, crate::base::API_JSON_BODY_CAP)
                .await
                .map_err(|e| NemesisError::Channel(format!("matrix whoami parse failed: {e}")))?;

        Ok(result.user_id)
    }

    /// Performs initial sync to get the next_batch token.
    pub async fn initial_sync(&self) -> Result<String> {
        let url = format!(
            "{}/_matrix/client/v3/sync?timeout=0&filter={{\"room\":{{\"timeline\":{{\"limit\":0}}}}}}",
            self.config.homeserver
        );

        let resp = self
            .http
            .get(&url)
            .header(
                "Authorization",
                format!("Bearer {}", self.config.access_token),
            )
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("matrix initial sync failed: {e}")))?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!(
                "matrix initial sync error: {body}"
            )));
        }

        let sync_resp: MatrixSyncResponse =
            nemesis_utils::http_cap::read_json_capped(resp, crate::base::MATRIX_SYNC_BODY_CAP)
                .await
                .map_err(|e| NemesisError::Channel(format!("matrix sync parse failed: {e}")))?;

        *self.since_token.write() = Some(sync_resp.next_batch.clone());
        Ok(sync_resp.next_batch)
    }

    /// Performs a long-poll sync.
    pub async fn do_sync(&self, timeout_ms: u32) -> Result<MatrixSyncResponse> {
        let since = self.since_token.read().clone();
        let mut url = format!(
            "{}/_matrix/client/v3/sync?timeout={}",
            self.config.homeserver, timeout_ms
        );
        if let Some(s) = since {
            url.push_str("&since=");
            url.push_str(&s);
        }

        let resp = self
            .http
            .get(&url)
            .header(
                "Authorization",
                format!("Bearer {}", self.config.access_token),
            )
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("matrix sync failed: {e}")))?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!("matrix sync error: {body}")));
        }

        let sync_resp: MatrixSyncResponse =
            nemesis_utils::http_cap::read_json_capped(resp, crate::base::MATRIX_SYNC_BODY_CAP)
                .await
                .map_err(|e| NemesisError::Channel(format!("matrix sync parse failed: {e}")))?;

        *self.since_token.write() = Some(sync_resp.next_batch.clone());
        Ok(sync_resp)
    }

    /// Sends a text message to a room.
    pub async fn send_room_message(&self, room_id: &str, content: &str) -> Result<String> {
        let txn_id = format!(
            "nb_{}",
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        );
        let url = format!(
            "{}/_matrix/client/v3/rooms/{}/send/m.room.message/{}",
            self.config.homeserver, room_id, txn_id
        );

        let payload = serde_json::json!({
            "msgtype": "m.text",
            "body": content,
        });

        let resp = self
            .http
            .put(&url)
            .header(
                "Authorization",
                format!("Bearer {}", self.config.access_token),
            )
            .header("Content-Type", "application/json")
            .json(&payload)
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("matrix send failed: {e}")))?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!("matrix send error: {body}")));
        }

        let result: MatrixSendResponse =
            nemesis_utils::http_cap::read_json_capped(resp, crate::base::API_JSON_BODY_CAP)
                .await
                .map_err(|e| NemesisError::Channel(format!("matrix send parse failed: {e}")))?;

        Ok(result.event_id)
    }

    /// allow_from access control — the **single source of truth** for "is this
    /// sender allowed to command the bot". Returns true if the message should
    /// be processed. Semantics: empty `allow_from` = open (allow everyone);
    /// non-empty = only listed senders. Shared by `process_sync_events` and the
    /// `start()` runtime sync loop so the rule can't drift between them.
    fn sender_allowed(allow_from: &[String], sender: &str) -> bool {
        allow_from.is_empty() || crate::base::allow_list_contains(allow_from, sender)
    }

    /// 快路径单事件解析 + 发布（BUG-20261201-123 抽取以便单测）。start()
    /// spawn 的 sync loop 此前内联整套过滤（与 process_sync_events 慢路径
    /// 是两套平行解析——BUG-20261121-055 msgtype 漂移即出自这个结构），
    /// 行为面无法无服务器单测；现抽成关联函数锁行为。闸序与慢路径同口径：
    /// event_type → sender 缺失/空 → bot 自身 → sender_allowed → msgtype →
    /// 空 body → event_id 去重（发布前最后闸，被前置闸拦截的事件不占
    /// 去重 FIFO 容量）。
    fn publish_sync_event_json(
        event: &serde_json::Value,
        room_id: &str,
        bot_user_id: &str,
        allow_from: &[String],
        dedup: &crate::base::EventDedup,
        bus: &broadcast::Sender<InboundMessage>,
    ) {
        let event_type = event["type"].as_str().unwrap_or("");
        if event_type != "m.room.message" {
            return;
        }

        // BUG-20261201-123：sender 缺失/空闸——慢路径（typed 结构）此前
        // 一直 continue，快路径 `unwrap_or("")` 后仅靠 sender_allowed 兜
        // （allow_from 开放配置下空 sender 放行进 InboundMessage）——两路
        // 径解析漂移，对齐慢路径。
        let sender = event["sender"].as_str().unwrap_or("");
        if sender.is_empty() {
            debug!("[MatrixChannel] sync event missing sender, skipped");
            return;
        }

        if sender == bot_user_id {
            return;
        }

        if !Self::sender_allowed(allow_from, sender) {
            return;
        }

        let msg_type = event["content"]["msgtype"].as_str().unwrap_or("");
        if msg_type != "m.text" {
            return;
        }

        let content = event["content"]["body"].as_str().unwrap_or("");
        if content.is_empty() {
            return;
        }

        // BUG-20261201-123：event_id 去重（base::EventDedup 家族件收编）。
        // 键缺失保守放行宁重复不丢（feishu 同语义）。
        if let Some(event_id) = event["event_id"].as_str()
            && !event_id.is_empty()
            && !dedup.check_and_record(event_id)
        {
            debug!("[MatrixChannel] duplicate event dropped: {event_id}");
            return;
        }

        let inbound = InboundMessage::user_ingress(
            "matrix".to_string(),
            sender.to_string(),
            room_id.to_string(),
            content.to_string(),
        )
        .with_session_key(room_id.to_string());

        if let Err(e) = bus.send(inbound) {
            warn!("[MatrixChannel] failed to publish inbound message to bus: {e}");
        }
    }

    /// Processes events from a sync response.
    pub fn process_sync_events(
        &self,
        sync: &MatrixSyncResponse,
        bot_user_id: &str,
    ) -> Vec<(String, String, String)> {
        let mut messages = Vec::new();

        if let Some(ref rooms) = sync.rooms
            && let Some(ref join) = rooms.join
        {
            for (room_id, room_data) in join {
                if let Some(ref timeline) = room_data.timeline {
                    for event in &timeline.events {
                        if event.event_type != "m.room.message" {
                            continue;
                        }

                        let sender = match event.sender {
                            Some(ref s) => s,
                            None => continue,
                        };

                        // Ignore our own messages
                        if sender == bot_user_id {
                            continue;
                        }

                        // allow_from access control — single source of truth
                        // is `MatrixChannel::sender_allowed` (shared with start()).
                        if !Self::sender_allowed(&self.config.allow_from, sender) {
                            continue;
                        }

                        let content = match event.content {
                            Some(ref c) => {
                                if c.msgtype.as_deref() != Some("m.text") {
                                    continue;
                                }
                                c.body.as_deref().unwrap_or("")
                            }
                            None => continue,
                        };

                        if content.is_empty() {
                            continue;
                        }

                        // BUG-20261201-123：event_id 去重收编（base::EventDedup
                        // 家族件——feishu/dingtalk/slack 同源，快路径同步收编）。
                        // 发布前最后闸（前置闸拦截的事件不占 FIFO 容量）；键
                        // 缺失保守放行宁重复不丢。
                        if let Some(ref event_id) = event.event_id
                            && !event_id.is_empty()
                            && !self.event_dedup.check_and_record(event_id)
                        {
                            debug!("[MatrixChannel] duplicate event dropped: {event_id}");
                            continue;
                        }

                        messages.push((sender.clone(), room_id.clone(), content.to_string()));
                    }
                }
            }
        }

        messages
    }
}

#[async_trait]
impl Channel for MatrixChannel {
    fn name(&self) -> &str {
        self.base.name()
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    async fn start(&self) -> Result<()> {
        // BUG-20261121-050：幂等双启守卫 + base 旗标接线（telegram
        // BUG-20261110-037 / discord BUG-20261121-043 / feishu
        // BUG-20261121-046 同构家族第四批）——无守卫的重复 start 会
        // spawn 多个并行 sync loop 每条消息 N 倍喂 agent；trait
        // is_running()（读 base 旗标）恒 false 使 manager 运行中守卫失效。
        if self.base.is_running() {
            info!("[MatrixChannel] already running, skipping duplicate start");
            return Ok(());
        }

        info!("[MatrixChannel] starting Matrix channel");
        *self.running.write() = true;
        self.base.set_running(true);
        self.base.set_enabled(true);

        let bus = self.bus_sender.clone();
        let http = self.http.clone();
        let homeserver = self.config.homeserver.clone();
        let access_token = self.config.access_token.clone();
        let bot_user_id = self.config.user_id.clone();
        let allow_from = self.config.allow_from.clone();
        let running = self.running.clone();
        // BUG-20261226-005：代际 +1 并捕获进本代循环——退避睡眠窗内
        // stop→start 后旧代循环在任一检查点失配即退，不复活成第二条会话
        let loop_epoch = self.epoch.bump();
        let epoch = self.epoch.clone();
        let since_token = self.since_token.clone();
        let event_dedup = self.event_dedup.clone();

        // BUG-20261125-021：冷启动拿 since token 的职责移入 spawn 的 sync
        // loop（loop 内带 backoff 重试直到拿到 token 或通道停止）。此处不再
        // 做一次性 initial_sync——`if let Ok` 静默吞失败后 token 缺失，loop
        // 无 since 的首次 /sync 是全量初始同步语义（每房间最近 timeline 全部
        // 当新消息投递）＝homeserver 启动瞬间一次抖动就把历史消息洪水喂给
        // agent。loop 内实现见下方预取段。

        tokio::spawn(async move {
            let mut backoff = std::time::Duration::from_secs(1);
            let max_backoff = std::time::Duration::from_secs(60);

            loop {
                // BUG-20261226-005：代际失配（退避窗内 stop→start）同停机退出
                if !*running.read() || !epoch.is_current(loop_epoch) {
                    break;
                }

                // BUG-20261125-021：冷启动预取段——since token 缺失时不准进
                // 主循环。带 backoff 重试拿 token（timeout=0 + limit:0 的
                // initial sync 形态，不拉事件），拿到才继续；通道停止即退；
                // 失败 loud warn 留痕（不再静默）。无 since 的 /sync 是全量
                // 初始同步语义，历史事件没有新旧之分会被当新消息逐条投递。
                if since_token.read().is_none() {
                    loop {
                        // BUG-20261226-005：代际失配同停机退出
                        if !*running.read() || !epoch.is_current(loop_epoch) {
                            break;
                        }
                        let url = format!(
                            "{}/_matrix/client/v3/sync?timeout=0&filter={{\"room\":{{\"timeline\":{{\"limit\":0}}}}}}",
                            homeserver
                        );
                        let got = match http
                            .get(&url)
                            .header("Authorization", format!("Bearer {}", access_token))
                            .send()
                            .await
                        {
                            Ok(r) if r.status().is_success() => {
                                // BUG-20261208-066：泛型 T 用法不可推断，恢复迁移丢失的 turbofish。
                                match nemesis_utils::http_cap::read_json_capped::<
                                    serde_json::Value,
                                >(
                                    r,
                                    crate::base::MATRIX_SYNC_BODY_CAP,
                                )
                                .await
                                {
                                    Ok(body) => match body["next_batch"].as_str() {
                                        Some(next) => {
                                            *since_token.write() = Some(next.to_string());
                                            info!(
                                                "[MatrixChannel] initial sync ok, token acquired"
                                            );
                                            true
                                        }
                                        None => {
                                            warn!(
                                                "[MatrixChannel] initial sync response missing next_batch"
                                            );
                                            false
                                        }
                                    },
                                    Err(e) => {
                                        warn!("[MatrixChannel] initial sync parse error: {e}");
                                        false
                                    }
                                }
                            }
                            Ok(r) => {
                                warn!("[MatrixChannel] initial sync returned {}", r.status());
                                false
                            }
                            Err(e) => {
                                warn!("[MatrixChannel] initial sync error: {e}");
                                false
                            }
                        };
                        if got {
                            break;
                        }
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(max_backoff);
                    }
                    // 预取因停止退出时连主循环一起退出（不进无 token 的全量拉取）。
                    // BUG-20261226-005：代际失配同停机一并退出主循环
                    if !*running.read() || !epoch.is_current(loop_epoch) {
                        break;
                    }
                    backoff = std::time::Duration::from_secs(1);
                }

                // Build /sync URL
                let since = since_token.read().clone();
                let mut url = format!(
                    "{}/_matrix/client/v3/sync?timeout=30000&filter={{\"room\":{{\"timeline\":{{\"limit\":10}}}}}}",
                    homeserver
                );
                if let Some(ref token) = since {
                    url.push_str(&format!("&since={token}"));
                }

                let resp = match http
                    .get(&url)
                    .header("Authorization", format!("Bearer {}", access_token))
                    .send()
                    .await
                {
                    Ok(r) => r,
                    Err(e) => {
                        warn!("[MatrixChannel] sync error: {e}");
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(max_backoff);
                        continue;
                    }
                };

                if !resp.status().is_success() {
                    warn!("[MatrixChannel] sync returned {}", resp.status());
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(max_backoff);
                    continue;
                }

                backoff = std::time::Duration::from_secs(1);

                let body: serde_json::Value = match nemesis_utils::http_cap::read_json_capped(
                    resp,
                    crate::base::MATRIX_SYNC_BODY_CAP,
                )
                .await
                {
                    Ok(b) => b,
                    Err(e) => {
                        // BUG-20261125-020：parse 失败路径对称退避——请求错误
                        // （422）与 HTTP 非 success（430）都有 backoff，唯独
                        // 200-非JSON（代理故障页 / 响应截断 / 中间盒注入）裸
                        // continue 立即重发＝紧密循环洪水打 homeserver（每次
                        // 请求毫秒级往返，long-poll 的 30s 等待被故障端点绕
                        // 过）。此处 backoff 已在 437 行重置为 1s，先 sleep 再
                        // 翻倍，与两条错误路径同构。
                        warn!("[MatrixChannel] sync parse error: {e}");
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(max_backoff);
                        continue;
                    }
                };

                // Update since token
                if let Some(next) = body["next_batch"].as_str() {
                    *since_token.write() = Some(next.to_string());
                }

                // Process room events
                // BUG-20261201-123：内联五闸收编为关联函数（可无服务器单测）。
                // 快路径行为面见 publish_sync_event_json 顶部注释。
                if let Some(rooms) = body["rooms"]["join"].as_object() {
                    for (room_id, room_data) in rooms {
                        if let Some(events) = room_data["timeline"]["events"].as_array() {
                            for event in events {
                                Self::publish_sync_event_json(
                                    event,
                                    room_id,
                                    &bot_user_id,
                                    &allow_from,
                                    &event_dedup,
                                    &bus,
                                );
                            }
                        }
                    }
                }
            }

            info!("[MatrixChannel] sync loop stopped");
        });

        info!("[MatrixChannel] channel started");
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[MatrixChannel] stopping Matrix channel");
        *self.running.write() = false;
        // BUG-20261121-050：对称清 base 旗标（契约面见 start 内注释）。
        self.base.set_running(false);
        self.base.set_enabled(false);
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !*self.running.read() {
            return Err(NemesisError::Channel(
                "matrix channel not running".to_string(),
            ));
        }

        self.base.record_sent();

        let room_id = if msg.chat_id.is_empty() {
            self.config
                .room_id
                .as_deref()
                .ok_or_else(|| NemesisError::Channel("no room ID specified".to_string()))?
        } else {
            &msg.chat_id
        };

        debug!(room_id = %room_id, "[MatrixChannel] sending message");
        self.send_room_message(room_id, &msg.content).await?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
