//! Bluesky channel (AT Protocol REST, createSession, notifications).
//!
//! Uses the AT Protocol REST API with polling for notifications and
//! createSession for authentication.

#![allow(dead_code)] // channel API client — full schema mirrored from Go, parts unused
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use nemesis_types::channel::{InboundMessage, OutboundMessage};
use nemesis_types::error::{NemesisError, Result};
use nemesis_types::utils::split_message;

use crate::base::{BaseChannel, Channel};

/// BUG-20261221-050：单周期通知翻页硬帽（limit=25/页 → 单周期最多拉
/// 500 条窗口内通知）。防初次接水/异常洪峰把轮询循环拖死；帽外窗口
/// 顺延到下一周期（水位不推进前 seen 去重防重发）。
const MAX_NOTIFICATION_PAGES: usize = 20;

/// Bluesky channel configuration.
/// SEC-002（BUG-20261111-068）：app password 脱敏（did 是 plain Option）。
#[derive(Clone)]
pub struct BlueskyConfig {
    /// Server URL (e.g. "https://bsky.social").
    pub server: String,
    /// Handle (e.g. "nemesisbot.bsky.social").
    pub handle: String,
    /// App password.
    pub password: String,
    /// DID (optional, auto-resolved).
    pub did: Option<String>,
    /// Notification poll interval in seconds (default: 10).
    pub poll_interval: u64,
    /// Allowed sender IDs.
    pub allow_from: Vec<String>,
}

crate::debug_redact::impl_redacted_debug!(BlueskyConfig {
    plain { server, handle, did, poll_interval, allow_from }
    secret { password }
});

/// Session response.
// BUG-20261207-010:access_jwt/refresh_jwt 是会话凭据,Debug 走脱敏宏
// (SEC-002 纪律;BUG-20261207-002 通道横扫漏网位点)。
#[derive(Deserialize)]
pub struct BlueskySessionResponse {
    pub did: String,
    pub handle: String,
    /// fix：AT Protocol createSession 返回 camelCase
    /// （accessJwt/refreshJwt）。原 snake_case-only 导致 serde 报 missing field，
    /// 会话永远建不起来（整个 Bluesky 出站不可用）。alias 保留内部兼容。
    #[serde(rename = "accessJwt", alias = "access_jwt")]
    pub access_jwt: String,
    #[serde(rename = "refreshJwt", alias = "refresh_jwt")]
    pub refresh_jwt: Option<String>,
    pub active: Option<bool>,
}

crate::debug_redact::impl_redacted_debug!(BlueskySessionResponse {
    plain { did, handle, active }
    secret { access_jwt }
    opt_secret { refresh_jwt }
});

/// Notifications response.
#[derive(Debug, Deserialize)]
pub struct BlueskyNotificationsResponse {
    pub notifications: Vec<BlueskyNotification>,
    pub cursor: Option<String>,
}

/// A single notification.
#[derive(Debug, Deserialize)]
pub struct BlueskyNotification {
    pub id: String,
    pub reason: String,
    pub author: BlueskyActor,
    pub record: Option<serde_json::Value>,
    pub is_read: Option<bool>,
    pub indexed_at: Option<String>,
}

/// Bluesky actor.
#[derive(Debug, Deserialize)]
pub struct BlueskyActor {
    pub did: String,
    pub handle: String,
    pub display_name: Option<String>,
}

/// Post record.
#[derive(Debug, Deserialize)]
pub struct BlueskyPostRecord {
    #[serde(rename = "$type")]
    pub record_type: Option<String>,
    pub text: Option<String>,
    pub created_at: Option<String>,
}

/// Create record request.
#[derive(Serialize)]
struct CreateRecordRequest {
    repo: String,
    collection: String,
    record: serde_json::Value,
}

/// Create record response.
#[derive(Debug, Deserialize)]
struct CreateRecordResponse {
    uri: String,
    cid: Option<String>,
}

/// Get record response。
///
/// BUG-20261130-084：wire 真相源（AT Protocol 官方
/// `com.atproto.repo.getRecord`）响应含 `uri`/`cid`/`value` 三键——
/// `value` = 帖子完整 record（含 `reply` 引用）。此前结构体只收
/// uri/cid、丢弃 `value`，post_reply 据此恒把「父帖」当「线程根」。
#[derive(Debug, Deserialize)]
struct GetRecordResponse {
    uri: String,
    cid: String,
    /// 帖子完整 record（app.bsky.feed.post）；value.reply 在场 = 父帖
    /// 本身是回复帖（深层线程），其 reply.root 才是权威线程根。
    #[serde(default)]
    value: Option<serde_json::Value>,
}

/// seen 去重表（有界 FIFO）。
///
/// BUG-20261125-026：原 `HashMap<String, bool>` 溢出（>500）时 `clear()`
/// 全遗忘——制造了与「重启丢内存」同态的状态，却不触发重启路径的既有
/// 不变量（first_poll 基线：只建基线不发布）。后果：溢出触发点同批其后
/// 的窗口内旧通知立即重发布，下一轮窗口内其余旧通知（~24 条）再重灌
/// ——bot 对早已回复过的旧帖成批重复回复。家族原则（email.rs
/// prune_seen_uids 注释）：去重语义只需覆盖近期重投递窗口——
/// listNotifications 恒回最近 ≤25 条（倒序），最旧条目离开窗口后永不
/// 重现，FIFO 逐出恰好人只逐出不可复现条目、窗口内条目任何时刻完整
/// 保留（500 容量 = 窗口 20 倍余量）；对比家族另两形态：email/signal
/// 任意序半量修剪（窗口命中概率低、已定性可接受），bluesky 全清是
/// 家族内离群点（email 注释点名「bluesky 500 全清」）。
#[derive(Default)]
struct SeenTable {
    map: HashMap<String, bool>,
    order: VecDeque<String>,
}

impl SeenTable {
    /// 插入（幂等：已存在键不重复入队）并按 FIFO 逐出最旧保持容量帽。
    fn insert(&mut self, notif_id: String) {
        if self.map.insert(notif_id.clone(), true).is_none() {
            self.order.push_back(notif_id);
            if self.order.len() > 500
                && let Some(oldest) = self.order.pop_front()
            {
                self.map.remove(&oldest);
            }
        }
    }
}

/// Bluesky channel using AT Protocol REST API.
pub struct BlueskyChannel {
    base: BaseChannel,
    config: BlueskyConfig,
    http: reqwest::Client,
    running: Arc<parking_lot::RwLock<bool>>,
    /// 循环代际（BUG-20261226-005）：start() bump，防退避窗内 stop→start 旧循环复活
    epoch: crate::base::LoopEpoch,
    access_token: Arc<parking_lot::RwLock<String>>,
    did: Arc<parking_lot::RwLock<String>>,
    seen_notifs: std::sync::Arc<parking_lot::RwLock<SeenTable>>,
    bus_sender: broadcast::Sender<InboundMessage>,
}

impl BlueskyChannel {
    /// Creates a new `BlueskyChannel`.
    pub fn new(
        config: BlueskyConfig,
        bus_sender: broadcast::Sender<InboundMessage>,
    ) -> Result<Self> {
        if config.server.is_empty() || config.handle.is_empty() || config.password.is_empty() {
            return Err(NemesisError::Channel(
                "bluesky server, handle, and password are required".to_string(),
            ));
        }

        let server = config.server.trim_end_matches('/').to_string();
        let poll_interval = if config.poll_interval == 0 {
            10
        } else {
            config.poll_interval
        };

        Ok(Self {
            base: BaseChannel::new("bluesky"),
            config: BlueskyConfig {
                server,
                poll_interval,
                ..config
            },
            http: crate::base::outbound_http_client()?,
            running: Arc::new(parking_lot::RwLock::new(false)),
            epoch: crate::base::LoopEpoch::new(),
            access_token: Arc::new(parking_lot::RwLock::new(String::new())),
            did: Arc::new(parking_lot::RwLock::new(String::new())),
            seen_notifs: std::sync::Arc::new(parking_lot::RwLock::new(SeenTable::default())),
            bus_sender,
        })
    }

    /// Creates a session and stores the access token.
    pub async fn create_session(&self) -> Result<(String, String)> {
        let url = format!(
            "{}/xrpc/com.atproto.server.createSession",
            self.config.server
        );

        let payload = serde_json::json!({
            "identifier": self.config.handle,
            "password": self.config.password,
        });

        let resp = self
            .http
            .post(&url)
            .json(&payload)
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("bluesky session failed: {e}")))?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!(
                "bluesky session error: {body}"
            )));
        }

        let session: BlueskySessionResponse =
            nemesis_utils::http_cap::read_json_capped(resp, crate::base::API_JSON_BODY_CAP)
                .await
                .map_err(|e| NemesisError::Channel(format!("bluesky session parse failed: {e}")))?;

        *self.access_token.write() = session.access_jwt.clone();
        let did = self.config.did.clone().unwrap_or(session.did.clone());
        *self.did.write() = did.clone();

        Ok((did, session.handle))
    }

    /// getRecord 单一真相源（BUG-20261130-084）：AT URI → 完整
    /// GetRecordResponse（权威 uri/cid + 帖子 record value）。
    /// resolve_record_cid 与 post_reply 共用此提取路径。
    async fn get_record(&self, at_uri: &str) -> Result<GetRecordResponse> {
        let uri = at_uri.strip_prefix("at://").unwrap_or(at_uri);
        let parts: Vec<&str> = uri.splitn(3, '/').collect();
        if parts.len() < 3 {
            return Err(NemesisError::Channel(format!("invalid AT URI: {at_uri}")));
        }

        let url = format!(
            "{}/xrpc/com.atproto.repo.getRecord?repo={}&collection={}&rkey={}",
            self.config.server, parts[0], parts[1], parts[2]
        );

        let token = self.access_token.read().clone();
        let resp = self
            .http
            .get(&url)
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("getRecord failed: {e}")))?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!("getRecord error: {body}")));
        }

        nemesis_utils::http_cap::read_json_capped(resp, crate::base::API_JSON_BODY_CAP)
            .await
            .map_err(|e| NemesisError::Channel(format!("getRecord parse failed: {e}")))
    }

    /// Resolves a record's CID.
    pub async fn resolve_record_cid(&self, at_uri: &str) -> Result<String> {
        Ok(self.get_record(at_uri).await?.cid)
    }

    /// Posts a reply.
    ///
    /// BUG-20261130-084：reply 引用对齐 AT Protocol 官方 get_reply_refs
    /// 参考实现（docs.bsky.app/docs/advanced-guides/posts）——「Since
    /// threads of replies can get pretty long, reply posts need to
    /// reference both the immediate parent post and the original root
    /// post of the thread」。修复前恒 root = parent：
    /// - 顶层帖回复恰好正确（父帖即根）；
    /// - **深层线程回复 root 必错**——把直接父帖填进 root 槽，线程被
    ///   拦腰截断成碎片树（客户端按 root 分组渲染）。
    ///
    /// 修复后：getRecord 父帖 → value.reply 在场（父帖是回复帖）→
    /// 取 reply.root.uri 再 getRecord 一次拿权威 root uri+cid；缺席
    /// （父帖是顶层帖）→ root = parent。getRecord 失败诚实传播 Err。
    pub async fn post_reply(&self, parent_uri: &str, content: &str) -> Result<String> {
        let parent = self.get_record(parent_uri).await?;
        let parent_ref = serde_json::json!({ "uri": parent.uri, "cid": parent.cid });

        let root_ref = match parent
            .value
            .as_ref()
            .and_then(|v| v["reply"]["root"]["uri"].as_str())
        {
            // 深层线程：父帖自身是回复帖——root_uri 再 getRecord 取权威
            // root uri+cid（官方 get_reply_refs 同款二次解析）
            Some(root_uri) => {
                let root = self.get_record(root_uri).await?;
                serde_json::json!({ "uri": root.uri, "cid": root.cid })
            }
            // 顶层帖：父帖即线程根
            None => parent_ref.clone(),
        };

        let did = self.did.read().clone();
        let token = self.access_token.read().clone();

        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);

        let record = serde_json::json!({
            "$type": "app.bsky.feed.post",
            "text": content,
            "createdAt": now,
            "reply": {
                "root": root_ref,
                "parent": parent_ref,
            }
        });

        let request = CreateRecordRequest {
            repo: did,
            collection: "app.bsky.feed.post".to_string(),
            record,
        };

        let url = format!("{}/xrpc/com.atproto.repo.createRecord", self.config.server);

        let resp = self
            .http
            .post(&url)
            .header("Authorization", format!("Bearer {token}"))
            .json(&request)
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("createRecord failed: {e}")))?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!("createRecord error: {body}")));
        }

        let result: CreateRecordResponse =
            nemesis_utils::http_cap::read_json_capped(resp, crate::base::API_JSON_BODY_CAP)
                .await
                .map_err(|e| NemesisError::Channel(format!("createRecord parse failed: {e}")))?;

        Ok(result.uri)
    }

    /// Builds the AT URI for a notification.
    pub fn build_post_uri(did: &str, rkey: &str) -> String {
        format!("at://{did}/app.bsky.feed.post/{rkey}")
    }

    /// Marks a notification as seen.
    pub fn mark_seen(&self, notif_id: &str) {
        self.seen_notifs.write().insert(notif_id.to_string());
    }

    /// Checks if a notification has been seen.
    pub fn is_seen(&self, notif_id: &str) -> bool {
        self.seen_notifs.read().map.contains_key(notif_id)
    }

    /// 首轮基线：把窗口内全部 mention/reply 通知 uri 标记为已见（不发布）。
    /// 供 start() 轮询循环在首次成功拉取后调用。
    /// BUG-20261221-050：翻页判据（纯函数）。有 cursor 且本页最老一条
    /// （newest-first 数组尾部的 indexedAt）仍新于上一轮水位 → 继续翻页；
    /// 无 cursor / 无水位（首轮基线期）/ indexedAt 缺失或解析失败一律停
    /// （不赌服务端排序，宁少拉不重拉）。
    fn keep_paging(
        cursor: Option<&str>,
        oldest_indexed_at: Option<&str>,
        watermark: Option<chrono::DateTime<chrono::Utc>>,
    ) -> bool {
        match (cursor, watermark) {
            (Some(_), Some(watermark)) => oldest_indexed_at
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|t| t.with_timezone(&chrono::Utc) > watermark)
                .unwrap_or(false),
            _ => false,
        }
    }

    fn mark_notifications_seen(
        notifications: &[serde_json::Value],
        seen: &std::sync::Arc<parking_lot::RwLock<SeenTable>>,
    ) {
        for notif in notifications {
            let reason = notif["reason"].as_str().unwrap_or("");
            if reason != "mention" && reason != "reply" {
                continue;
            }
            if let Some(uri) = notif["uri"].as_str() {
                seen.write().insert(uri.to_string());
            }
        }
    }

    /// 处理单条通知：mention/reply 类型闸 → 自发帖闸 → allow_from 白名单
    /// 闸 → 去重 → bus 发布。返回是否发布了入站消息（测试断言用）。
    ///
    /// - allow_from 判据与 signal/whatsapp/qq 同款家族惯例：空 = 全放行；
    ///   匹配对象为 sender_id（Bluesky handle）。此前 config
    ///   `channels.bluesky.allow_from` 是声名未读取的死键（BUG-20261113-149）。
    fn ingest_notification(
        notif: &serde_json::Value,
        own_did: &str,
        seen: &std::sync::Arc<parking_lot::RwLock<SeenTable>>,
        allow_from: &[String],
        bus: &broadcast::Sender<InboundMessage>,
    ) -> bool {
        let reason = notif["reason"].as_str().unwrap_or("");
        if reason != "mention" && reason != "reply" {
            return false;
        }

        let author = match notif.get("author") {
            Some(a) => a,
            None => return false,
        };

        let author_did = author["did"].as_str().unwrap_or("");
        if author_did == own_did {
            return false;
        }

        let record = match notif.get("record") {
            Some(r) => r,
            None => return false,
        };

        let text = record["text"].as_str().unwrap_or("");
        if text.is_empty() {
            return false;
        }

        let sender_handle = author["handle"].as_str().unwrap_or("unknown");
        if !allow_from.is_empty() && !crate::base::allow_list_contains(allow_from, sender_handle) {
            return false;
        }

        let notif_id = notif["uri"].as_str().unwrap_or("").to_string();

        // Dedup（BUG-20261125-026：FIFO 有界淘汰取代 clear 全遗忘，
        // 见 SeenTable 文档）
        {
            let mut table = seen.write();
            if table.map.contains_key(&notif_id) {
                return false;
            }
            table.insert(notif_id);
        }

        let inbound = InboundMessage::user_ingress(
            "bluesky".to_string(),
            sender_handle.to_string(),
            notif["uri"].as_str().unwrap_or("").to_string(),
            text.to_string(),
        )
        .with_session_key(sender_handle.to_string());

        if let Err(e) = bus.send(inbound) {
            warn!("[BlueskyChannel] failed to publish inbound message to bus: {e}");
        }
        true
    }
}

#[async_trait]
impl Channel for BlueskyChannel {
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
            info!("[BlueskyChannel] already running, skipping duplicate start");
            return Ok(());
        }
        info!("[BlueskyChannel] starting Bluesky channel");
        *self.running.write() = true;
        self.base.set_running(true);
        self.base.set_enabled(true);

        let bus = self.bus_sender.clone();
        let http = self.http.clone();
        let server = self.config.server.clone();
        let handle = self.config.handle.clone();
        let password = self.config.password.clone();
        let poll_interval = self.config.poll_interval;
        let running = self.running.clone();
        // BUG-20261226-005：代际 +1 并捕获进本代循环——退避睡眠窗内
        // stop→start 后旧代循环在任一检查点失配即退，不复活成第二条会话
        let loop_epoch = self.epoch.bump();
        let epoch = self.epoch.clone();
        let access_token = self.access_token.clone();
        let did_arc = self.did.clone();
        let seen = self.seen_notifs.clone();
        let allow_from = self.config.allow_from.clone();

        tokio::spawn(async move {
            let poll_dur = std::time::Duration::from_secs(poll_interval);
            let mut backoff = std::time::Duration::from_secs(1);
            let max_backoff = std::time::Duration::from_secs(60);
            // 首轮成功拉取前为 true：首个窗口只建基线不发布（见下方
            // mark_notifications_seen 注释）。
            let mut first_poll = true;
            // BUG-20261221-050：通知窗口高水位——上一轮成功周期的开始
            // 时刻。翻页判据的水位；任何页面失败不推进（下轮从旧水位
            // 重拉，seen 表去重防重发）。
            let mut last_run_at: Option<chrono::DateTime<chrono::Utc>> = None;

            // Create session first
            let session_url = format!("{}/xrpc/com.atproto.server.createSession", server);
            let session_body = serde_json::json!({
                "identifier": handle,
                "password": password,
            });

            'cycle: loop {
                // BUG-20261226-005：代际失配（退避窗内 stop→start）同停机退出
                if !*running.read() || !epoch.is_current(loop_epoch) {
                    break;
                }

                // Ensure we have a valid access token
                let token = access_token.read().clone();
                let own_did = did_arc.read().clone();
                if token.is_empty() || own_did.is_empty() {
                    match http.post(&session_url).json(&session_body).send().await {
                        Ok(resp) if resp.status().is_success() => {
                            // 失败/超帽落 Value::default()（Null）——空 token 臂
                            // 诚实退避，语义与旧 unwrap_or_default 一致。
                            let body: serde_json::Value =
                                nemesis_utils::http_cap::read_json_capped(
                                    resp,
                                    crate::base::API_JSON_BODY_CAP,
                                )
                                .await
                                .unwrap_or_default();
                            let tok = body["accessJwt"].as_str().unwrap_or("").to_string();
                            let did = body["did"].as_str().unwrap_or("").to_string();
                            if tok.is_empty() {
                                warn!("[BlueskyChannel] empty access token from session");
                                tokio::time::sleep(backoff).await;
                                backoff = (backoff * 2).min(max_backoff);
                                continue;
                            }
                            *access_token.write() = tok.clone();
                            *did_arc.write() = did.clone();
                        }
                        Ok(resp) => {
                            warn!("[BlueskyChannel] session returned {}", resp.status());
                            tokio::time::sleep(backoff).await;
                            backoff = (backoff * 2).min(max_backoff);
                            continue;
                        }
                        Err(e) => {
                            warn!("[BlueskyChannel] session error: {e}");
                            tokio::time::sleep(backoff).await;
                            backoff = (backoff * 2).min(max_backoff);
                            continue;
                        }
                    }
                    backoff = std::time::Duration::from_secs(1);
                    continue; // loop to get fresh token
                }

                tokio::time::sleep(poll_dur).await;

                // BUG-20261226-005：代际失配（轮询睡眠窗内 stop→start）同停机退出
                if !*running.read() || !epoch.is_current(loop_epoch) {
                    break;
                }

                // BUG-20261221-050：本轮窗口起点（周期收尾写入水位）。
                let cycle_started_at = chrono::Utc::now();

                // BUG-20261221-050：固定 limit=25 单页拉取 + 响应里的
                // cursor 声明而从不消费——高频账号一轮 25 条点赞即可把
                // mention/reply 挤出 newest-first 窗口之外，通知永久丢失。
                // 改为 indexedAt 高水位翻页：沿 cursor 翻页直到本页最老
                // 一条落后上一轮水位或无 cursor；MAX_NOTIFICATION_PAGES
                // 硬帽防初次接水/异常洪峰拖死轮询节拍。页面失败走
                // 'cycle 短路（水位不推进，下轮重拉由 seen 去重防重发）。
                let mut cursor: Option<String> = None;
                let mut pages: usize = 0;
                loop {
                    pages += 1;
                    if pages > MAX_NOTIFICATION_PAGES {
                        warn!(
                            "[BlueskyChannel] notification paging hit \
                             {MAX_NOTIFICATION_PAGES}-page cap, deferring remainder"
                        );
                        break;
                    }

                    let mut req = http
                        .get(format!(
                            "{}/xrpc/app.bsky.notification.listNotifications",
                            server
                        ))
                        .header("Authorization", format!("Bearer {}", token))
                        .query(&[("limit", "25")]);
                    if let Some(c) = &cursor {
                        req = req.query(&[("cursor", c)]);
                    }

                    let resp = match req.send().await {
                        Ok(r) => r,
                        Err(e) => {
                            warn!("[BlueskyChannel] notification poll error: {e}");
                            backoff = (backoff * 2).min(max_backoff);
                            continue 'cycle;
                        }
                    };

                    if !resp.status().is_success() {
                        warn!(
                            "[BlueskyChannel] notification poll returned {}",
                            resp.status()
                        );
                        if resp.status().as_u16() == 401 {
                            // Session expired, clear it
                            *access_token.write() = String::new();
                        }
                        continue 'cycle;
                    }

                    backoff = std::time::Duration::from_secs(1);

                    let body: serde_json::Value = match nemesis_utils::http_cap::read_json_capped(
                        resp,
                        crate::base::API_JSON_BODY_CAP,
                    )
                    .await
                    {
                        Ok(b) => b,
                        // BUG-20261129-046（BUG-20261125-031 同族）：解析失败诚实告警
                        // 而非静默 continue；poll_dur 在 loop 头节流，无洪水风险。
                        Err(e) => {
                            warn!("[BlueskyChannel] notification poll parse failed: {e}");
                            continue 'cycle;
                        }
                    };

                    let notifications = match body["notifications"].as_array() {
                        Some(arr) => arr,
                        // 同形态：响应体可解析但缺 notifications 数组，同样不可静默丢弃。
                        None => {
                            warn!("[BlueskyChannel] notification poll missing notifications array");
                            continue 'cycle;
                        }
                    };

                    // 首轮基线（nostr since=now / mastodon 同款家族语义）：进程
                    // 首启/重启后的第一次成功拉取，把窗口内全部 mention/reply
                    // 标记为已见、**不发布**。否则 seen 表只在内存（服务端
                    // updateSeen 不参与 listNotifications 过滤），每次重启都会把
                    // 最近 ≤25 条历史通知当新消息回灌，bot 对早已回复过的旧帖
                    // 逐条重发回复。离线期间的 mention 不补答。基线只看第一页，
                    // 老积压不翻页回灌。
                    if first_poll {
                        Self::mark_notifications_seen(notifications, &seen);
                        first_poll = false;
                        continue 'cycle;
                    }

                    for notif in notifications {
                        Self::ingest_notification(notif, &own_did, &seen, &allow_from, &bus);
                    }

                    // 翻页判据：有 cursor 且本页最老一条（newest-first 数组
                    // 尾部）仍新于上一轮水位 → 窗口内条目可能在下一页；否则
                    // 停。indexedAt 缺失/解析失败诚实停（不赌服务端排序）。
                    cursor = body["cursor"].as_str().map(str::to_string);
                    let oldest_indexed_at =
                        notifications.last().and_then(|n| n["indexedAt"].as_str());
                    if !Self::keep_paging(cursor.as_deref(), oldest_indexed_at, last_run_at) {
                        break;
                    }
                }

                // 水位推进：本轮起点（首轮基线臂不走这里——基线周期不
                // 建窗口，第二周期起才翻页）。
                last_run_at = Some(cycle_started_at);

                // Mark notifications as seen
                let mark_url = format!("{}/xrpc/app.bsky.notification.updateSeen", server);
                let mark_body = serde_json::json!({
                    "seenAt": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                });
                let _ = http
                    .post(&mark_url)
                    .header("Authorization", format!("Bearer {}", token))
                    .json(&mark_body)
                    .send()
                    .await;
            }

            info!("[BlueskyChannel] polling loop stopped");
        });

        info!("[BlueskyChannel] channel started");
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[BlueskyChannel] stopping Bluesky channel");
        *self.running.write() = false;
        // BUG-20261125-019：对称清 base 旗标（契约面见 start 内注释）。
        self.base.set_running(false);
        self.base.set_enabled(false);
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !*self.running.read() {
            return Err(NemesisError::Channel(
                "bluesky channel not running".to_string(),
            ));
        }

        if msg.chat_id.is_empty() {
            return Err(NemesisError::Channel(
                "no post URI specified in chat_id".to_string(),
            ));
        }

        self.base.record_sent();

        // bluesky 硬限 300 graphemes（服务端 400 拒收整条）。
        // graphemes ≤ chars，char 预算 280 恒安全；长文拆成同父 sibling 回复链。
        let chunks = split_message(&msg.content, 280);
        for chunk in &chunks {
            debug!(reply_to = %msg.chat_id, "[BlueskyChannel] posting reply");
            self.post_reply(&msg.chat_id, chunk).await?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
