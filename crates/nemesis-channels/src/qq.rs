//! QQ bot channel (REST API + WebSocket, C2C/group messages).
//!
//! Uses the QQ Bot REST API for sending messages and WebSocket for receiving.
//! Supports C2C and group @-mention messages with deduplication.

#![allow(dead_code)] // channel API client — full schema mirrored from Go, parts unused
use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::protocol::Message;
use tracing::{debug, info, warn};

use nemesis_types::channel::{InboundMessage, OutboundMessage};
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel};

/// Initial backoff duration for reconnect.
const INITIAL_BACKOFF: std::time::Duration = std::time::Duration::from_secs(1);
/// Maximum backoff duration.
const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(60);
/// 单帧写超时上限（秒）。BUG-20261115-016：半死连接上无界写 await 会冻结
/// 整个读循环（select 单臂卡住 = Pong/心跳/关停全停），有界超时让既有
/// break/return 语义可达，重连臂接管。家族值对齐 IRC WRITE_TIMEOUT_SECS。
const WS_WRITE_TIMEOUT_SECS: u64 = 30;

/// BUG-20261221-052：被动回复窗口（秒）。QQ 平台契约：出站携带入站
/// msg_id 即被动回复，仅收后 ~5 分钟内有效，超窗 msg_id 被平台拒收。
const PASSIVE_REPLY_WINDOW_SECS: u64 = 300;
/// BUG-20261221-052：同一 msg_id 被动回复次数上限（平台契约 5 条，
/// 第 2 条起需递增 msg_seq）。
const PASSIVE_REPLY_MAX_USES: u32 = 5;

/// QQ 网关 op 码（wire 值按官方 botgo SDK dto/websocket_opcode.go iota 表）。
/// BUG-20261201-157：op 层帧（HELLO/HEARTBEAT_ACK/RECONNECT/INVALID_SESSION）
/// 无 `t` 字段，必须按 op 路由——此前解析结构没有 op，全部落 debug 臂。
const OP_DISPATCH: i64 = 0;
const OP_HEARTBEAT: i64 = 1;
const OP_IDENTIFY: i64 = 2;
const OP_RESUME: i64 = 6;
const OP_RECONNECT: i64 = 7;
const OP_INVALID_SESSION: i64 = 9;
const OP_HELLO: i64 = 10;
const OP_HEARTBEAT_ACK: i64 = 11;

/// 订阅 intents：C2C_MESSAGE_CREATE 与 GROUP_AT_MESSAGE_CREATE 同属
/// GROUP_MESSAGES intent（官方 botgo dto/websocket_intent.go：
/// `IntentGroupMessages Intent = 1 << 25`）。本通道只消费这两类事件，
/// 恒定订阅此值（其余事件即使送达也只落 unhandled debug 臂）。
const INTENT_GROUP_MESSAGES: i64 = 1 << 25;

/// HELLO 等待超时（秒）：协议要求连接后服务端立即下发 HELLO，等不到 =
/// 握手异常，按断连走重连。对齐 ws_connect_bounded 的 15s 握手帽。
const HELLO_TIMEOUT_SECS: u64 = 15;

/// 心跳间隔回退值（秒）：HELLO 未携带合法 heartbeat_interval 时兜底
/// （保底维持既有行为，不因服务端缺字段而停跳）。
const HEARTBEAT_FALLBACK_SECS: u64 = 45;

/// QQ channel configuration.
/// SEC-002（BUG-20261111-068）：app_secret 脱敏。
#[derive(Clone)]
pub struct QQConfig {
    /// App ID from QQ Open Platform.
    pub app_id: String,
    /// App Secret.
    pub app_secret: String,
    /// QQ Bot API base URL.
    pub api_base: String,
    /// Allowed sender IDs.
    pub allow_from: Vec<String>,
}

crate::debug_redact::impl_redacted_debug!(QQConfig {
    plain { app_id, api_base, allow_from }
    secret { app_secret }
});

impl Default for QQConfig {
    fn default() -> Self {
        Self {
            app_id: String::new(),
            app_secret: String::new(),
            api_base: "https://api.sgroup.qq.com".to_string(),
            allow_from: Vec::new(),
        }
    }
}

/// QQ access token response.
// BUG-20261207-002:access_token 是凭据,Debug 走脱敏宏(SEC-002 纪律)。
#[derive(Deserialize)]
pub(crate) struct AccessTokenResponse {
    pub(crate) access_token: Option<String>,
    pub(crate) expires_in: Option<u64>,
}

crate::debug_redact::impl_redacted_debug!(AccessTokenResponse {
    plain { expires_in }
    secret {}
    opt_secret { access_token }
});

/// QQ WebSocket gateway response.
#[derive(Debug, Deserialize)]
struct WsGatewayResponse {
    url: Option<String>,
}

/// QQ WebSocket dispatch event.
/// `op` = op 层帧类型（BUG-20261201-157：HELLO/HEARTBEAT_ACK 等无 `t`
/// 的控制帧此前结构上无法路由）；`s` = dispatch 序号（心跳/RESUME 续传凭据）。
#[derive(Debug, Deserialize)]
struct QqDispatchEvent {
    op: Option<i64>,
    t: Option<String>,
    s: Option<i64>,
    d: Option<serde_json::Value>,
}

/// IDENTIFY 鉴权帧（op 2）。token 带 `QQBot ` 类型前缀（官方 botgo
/// `fmt.Sprintf("%s %s", tk.TokenType, tk.AccessToken)`，与本文件 REST
/// Authorization 头同型）；shard 恒 [0, 1]（单 shard 接入）。
fn build_identify_payload(token: &str, intents: i64) -> serde_json::Value {
    serde_json::json!({
        "op": OP_IDENTIFY,
        "d": { "token": token, "intents": intents, "shard": [0, 1] }
    })
}

/// RESUME 重连帧（op 6）：断线后携 session_id + 最后 seq 请求续传会话。
fn build_resume_payload(token: &str, session_id: &str, seq: i64) -> serde_json::Value {
    serde_json::json!({
        "op": OP_RESUME,
        "d": { "token": token, "session_id": session_id, "seq": seq }
    })
}

/// 心跳帧（op 1）：d = 最后收到的 seq（官方 botgo：`Data = session.LastSeq`，
/// 首个 dispatch 前为 0——不是 null）。
fn build_heartbeat_payload(last_seq: Option<i64>) -> serde_json::Value {
    serde_json::json!({ "op": OP_HEARTBEAT, "d": last_seq.unwrap_or(0) })
}

/// seq 单调推进：仅接受 s > 0 且大于当前值（序号是会话内严格递增计数器，
/// 迟到/乱序帧不回退）。返回 true 表示有更新。
fn track_seq(last_seq: &mut Option<i64>, s: Option<i64>) -> bool {
    match s {
        Some(s) if s > 0 && last_seq.map(|v| s > v).unwrap_or(true) => {
            *last_seq = Some(s);
            true
        }
        _ => false,
    }
}

/// HELLO 帧（op 10）d 段解析：heartbeat_interval 毫秒（官方 botgo
/// WSHelloData）。缺失/非法/零值 → None（调用方回退 HEARTBEAT_FALLBACK_SECS）。
fn parse_hello_interval(d: Option<&serde_json::Value>) -> Option<u64> {
    d?.get("heartbeat_interval")?.as_u64().filter(|v| *v > 0)
}

/// op 9 INVALID_SESSION 的 d 解析：true = 会话仍有效可 RESUME；
/// false = 会话作废必须重新 IDENTIFY。wire 主形态是 bool，宽容接受
/// 字符串 "true"/"false"；缺失从严视为不可恢复。
fn parse_invalid_session_resumable(d: Option<&serde_json::Value>) -> bool {
    match d {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::String(s)) => s == "true",
        _ => false,
    }
}

/// QQ message data (C2C).
#[derive(Debug, Deserialize)]
struct QqC2CMessage {
    content: Option<String>,
    author: Option<QqAuthor>,
    id: Option<String>,
}

/// QQ message data (group).
#[derive(Debug, Deserialize)]
struct QqGroupMessage {
    content: Option<String>,
    author: Option<QqAuthor>,
    group_openid: Option<String>,
    id: Option<String>,
}

/// QQ author info.
#[derive(Debug, Deserialize)]
struct QqAuthor {
    member_openid: Option<String>,
    user_openid: Option<String>,
}

/// QQ message send request (C2C).
#[derive(Serialize)]
struct QQSendC2CRequest {
    content: String,
    msg_type: i32,
    msg_id: Option<String>,
    /// BUG-20261221-052：被动回复序号（第 2 条起平台要求递增；主动消息不带）。
    #[serde(skip_serializing_if = "Option::is_none")]
    msg_seq: Option<i32>,
}

/// QQ message send request (group).
#[derive(Serialize)]
struct QQSendGroupRequest {
    content: String,
    msg_type: i32,
    msg_id: Option<String>,
    /// BUG-20261221-052：被动回复序号（第 2 条起平台要求递增；主动消息不带）。
    #[serde(skip_serializing_if = "Option::is_none")]
    msg_seq: Option<i32>,
}

/// QQ API response.
#[derive(Debug, Deserialize)]
struct QQApiResponse {
    code: Option<i32>,
    message: Option<String>,
}

/// QQ channel using the official Bot SDK REST API.
pub struct QQChannel {
    base: BaseChannel,
    config: QQConfig,
    http: reqwest::Client,
    running: Arc<parking_lot::RwLock<bool>>,
    /// 已处理消息 ID 去重表（Arc 槽位：spawn 闭包与实例方法共享同一张表）。
    /// QQ 网关 at-least-once：RESUMED 重放未 ack 事件会重复投递同一 msg_id。
    /// value 存插入序号：超限按序号升序淘汰最旧（BUG-20261211-016，
    /// HashMap 迭代序随机）。
    processed_ids: Arc<parking_lot::RwLock<HashMap<String, u64>>>,
    processed_seq: Arc<AtomicU64>,
    access_token: Arc<parking_lot::RwLock<String>>,
    /// BUG-20261221-052：被动回复登记表（chat_id → (msg_id, 入站时刻,
    /// 已用次数)）。入站 handler 登记、出站 send 消费——此前 msg_id
    /// 硬编码 None，全部出站按主动消息发，群聊回复窗口外直接被平台拒收。
    passive_replies: Arc<parking_lot::Mutex<HashMap<String, (String, std::time::Instant, u32)>>>,
    /// Bus sender for publishing inbound messages to the agent engine.
    bus_sender: broadcast::Sender<InboundMessage>,
    /// Cancellation sender for the receive loop.
    cancel_tx: parking_lot::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl QQChannel {
    /// Creates a new `QQChannel`.
    pub fn new(config: QQConfig, bus_sender: broadcast::Sender<InboundMessage>) -> Result<Self> {
        if config.app_id.is_empty() || config.app_secret.is_empty() {
            return Err(NemesisError::Channel(
                "QQ app_id and app_secret are required".to_string(),
            ));
        }

        // api_base 尾斜杠归一：config 反序列化直通，用户从文档复制带尾
        // 斜杠的 base 会拼出 `//app` 双斜杠路径（上游归一行为不可赌，404
        // 即通道整体断链）。同族先例 = bluesky/mastodon 构造期归一
        // （BUG-20261109-012）。构造期写回 = 5 个 api_base 消费点（含
        // spawn 闭包捕获）单一归一漏斗。
        let config = QQConfig {
            api_base: config.api_base.trim_end_matches('/').to_string(),
            ..config
        };

        Ok(Self {
            base: BaseChannel::new("qq"),
            config,
            http: crate::base::outbound_http_client()?,
            running: Arc::new(parking_lot::RwLock::new(false)),
            processed_ids: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            processed_seq: Arc::new(AtomicU64::new(0)),
            access_token: Arc::new(parking_lot::RwLock::new(String::new())),
            passive_replies: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            bus_sender,
            cancel_tx: parking_lot::Mutex::new(None),
        })
    }

    /// Checks if a message ID is a duplicate.
    pub fn is_duplicate(&self, message_id: &str) -> bool {
        Self::dedup_check(&self.processed_ids, &self.processed_seq, message_id)
    }

    /// 去重查表核心（静态形态：spawn 闭包持有的 Arc 槽位与实例方法同源）。
    /// 重复返回 `true`（is_duplicate 语义），首见登记后返回 `false`。
    /// 超限按插入序号升序淘汰最旧一半（BUG-20261211-016：HashMap 迭代序
    /// 随机，裸 keys().take(n) 淘汰哪一半不确定）。查重与登记同一写锁。
    fn dedup_check(
        map: &parking_lot::RwLock<HashMap<String, u64>>,
        seq: &AtomicU64,
        message_id: &str,
    ) -> bool {
        let seq = seq.fetch_add(1, Ordering::Relaxed);
        let mut m = map.write();
        if m.contains_key(message_id) {
            return true;
        }
        m.insert(message_id.to_string(), seq);

        // BUG-20261211-016：HashMap 迭代序随机，超限按插入序号淘汰最旧一半。
        crate::dedup_cache::evict_oldest_by_seq(&mut m, 10000, 5000);

        false
    }

    /// 分派前去重判定（BUG-20261125-032 接线点）：msg_id 非空查表——首见
    /// 放行并登记、重复丢弃；msg_id 为空恒放行——无键可查，若把空 ID 也
    /// 登记，所有无 ID 消息会被折叠成一条（每批只活一条）。
    fn should_dispatch(
        map: &parking_lot::RwLock<HashMap<String, u64>>,
        seq: &AtomicU64,
        msg_id: &str,
    ) -> bool {
        msg_id.is_empty() || !Self::dedup_check(map, seq, msg_id)
    }

    /// BUG-20261221-052：入站登记被动回复窗口（静态形态：spawn 闭包持有
    /// 的 Arc 槽位与实例方法同源）。登记前顺手清理过期项防长期泄漏。
    fn record_passive_reply(
        map: &parking_lot::Mutex<HashMap<String, (String, std::time::Instant, u32)>>,
        chat_id: &str,
        msg_id: &str,
    ) {
        if msg_id.is_empty() || chat_id.is_empty() {
            return;
        }
        let mut m = map.lock();
        m.retain(|_, (_, at, _)| at.elapsed().as_secs() < PASSIVE_REPLY_WINDOW_SECS);
        m.insert(
            chat_id.to_string(),
            (msg_id.to_string(), std::time::Instant::now(), 0),
        );
    }

    /// BUG-20261221-052：出站解析被动回复参数（纯逻辑，单测直测）。
    /// 窗口内且未耗尽 → Some((msg_id, msg_seq)) 并计数递增（第 2 条起
    /// 平台要求递增 msg_seq，上限 5）；过期/耗尽 → None 并清项
    /// （= 旧行为：不带 msg_id 的主动消息）。
    fn resolve_passive_reply(
        map: &parking_lot::Mutex<HashMap<String, (String, std::time::Instant, u32)>>,
        chat_id: &str,
    ) -> Option<(String, i32)> {
        let mut m = map.lock();
        let (msg_id, at, uses) = m.get_mut(chat_id)?;
        if at.elapsed().as_secs() >= PASSIVE_REPLY_WINDOW_SECS || *uses >= PASSIVE_REPLY_MAX_USES {
            m.remove(chat_id);
            return None;
        }
        *uses += 1;
        Some((msg_id.clone(), *uses as i32))
    }

    /// 循环尾退避等待：睡满 `backoff` 返回 true；等待期间取消被触发
    /// （oneshot 完成，含 sender 侧 drop）返回 false。
    /// 循环尾旧形态 `select! { sleep => {}, async {} => {} }`
    /// 空 async 臂首个 poll 即 Ready，select 恒立即返回，退避 sleep 被完全
    /// 短路（断连后零间隔重连锤击 QQ 网关）。抽成独立函数以便单测锁语义。
    async fn backoff_wait(
        backoff: std::time::Duration,
        cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
    ) -> bool {
        tokio::select! {
            _ = tokio::time::sleep(backoff) => true,
            _ = cancel_rx => false,
        }
    }

    /// Obtains an access token from the QQ API.
    pub async fn refresh_token(&self) -> Result<String> {
        let params = serde_json::json!({
            "appId": self.config.app_id,
            "clientSecret": self.config.app_secret,
        });

        let resp = self
            .http
            .post(format!("{}/app/getAppAccessToken", self.config.api_base))
            .json(&params)
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("QQ auth failed: {e}")))?;

        // status 闸（R736）：非 2xx 的失败响应体是合法 JSON（无 access_token
        // 字段），typed 反序列化成功 + `unwrap_or_default()` 会把 auth 失败
        // 吞成 Ok(空串)——HTTP 真因（401/403）消失，下游只剩误导性的
        // "QQ access token not available"。显式回报 HTTP 状态。
        let status = resp.status();
        let body: AccessTokenResponse =
            nemesis_utils::http_cap::read_json_capped(resp, crate::base::API_JSON_BODY_CAP)
                .await
                .map_err(|e| NemesisError::Channel(format!("QQ auth parse failed: {e}")))?;
        if !status.is_success() {
            return Err(NemesisError::Channel(format!(
                "QQ auth failed: HTTP {status}"
            )));
        }

        let token = body.access_token.filter(|t| !t.is_empty()).ok_or_else(|| {
            NemesisError::Channel("QQ auth: no access_token in response".to_string())
        })?;
        *self.access_token.write() = token.clone();
        Ok(token)
    }

    /// Sends a C2C message via QQ REST API.
    ///
    /// token 失效自愈骨架包装：见 [`Self::send_with_fresh_token`]。
    /// `passive`（BUG-20261221-052）：入站窗口内的被动回复参数
    /// (msg_id, msg_seq)；None = 主动消息（旧行为）。
    pub async fn send_c2c_message(
        &self,
        openid: &str,
        content: &str,
        passive: Option<(String, i32)>,
    ) -> Result<()> {
        self.send_with_fresh_token(move || self.send_c2c_once(openid, content, passive.clone()))
            .await
    }

    /// 单次 C2C 发送尝试（token 自愈重试的原始请求）。
    async fn send_c2c_once(
        &self,
        openid: &str,
        content: &str,
        passive: Option<(String, i32)>,
    ) -> Result<()> {
        let token = self.access_token.read().clone();
        if token.is_empty() {
            return Err(NemesisError::Channel(
                "QQ access token not available".to_string(),
            ));
        }

        let request = QQSendC2CRequest {
            content: content.to_string(),
            msg_type: 0, // text
            msg_id: passive.as_ref().map(|(id, _)| id.clone()),
            msg_seq: passive.as_ref().map(|(_, seq)| *seq),
        };

        let url = format!("{}/v2/users/{}/messages", self.config.api_base, openid);

        let resp = self
            .http
            .post(&url)
            .header("Authorization", format!("QQBot {token}"))
            .json(&request)
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("QQ C2C send failed: {e}")))?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!("QQ C2C send error: {body}")));
        }

        Ok(())
    }

    /// Sends a group message via QQ REST API.
    ///
    /// token 失效自愈骨架包装：见 [`Self::send_with_fresh_token`]。
    /// `passive`（BUG-20261221-052）：入站窗口内的被动回复参数
    /// (msg_id, msg_seq)；None = 主动消息（旧行为）。
    pub async fn send_group_message(
        &self,
        group_openid: &str,
        content: &str,
        passive: Option<(String, i32)>,
    ) -> Result<()> {
        self.send_with_fresh_token(move || {
            self.send_group_once(group_openid, content, passive.clone())
        })
        .await
    }

    /// 单次群发送尝试（token 自愈重试的原始请求）。
    async fn send_group_once(
        &self,
        group_openid: &str,
        content: &str,
        passive: Option<(String, i32)>,
    ) -> Result<()> {
        let token = self.access_token.read().clone();
        if token.is_empty() {
            return Err(NemesisError::Channel(
                "QQ access token not available".to_string(),
            ));
        }

        let request = QQSendGroupRequest {
            content: content.to_string(),
            msg_type: 0,
            msg_id: passive.as_ref().map(|(id, _)| id.clone()),
            msg_seq: passive.as_ref().map(|(_, seq)| *seq),
        };

        let url = format!(
            "{}/v2/groups/{}/messages",
            self.config.api_base, group_openid
        );

        let resp = self
            .http
            .post(&url)
            .header("Authorization", format!("QQBot {token}"))
            .json(&request)
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("QQ group send failed: {e}")))?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!(
                "QQ group send error: {body}"
            )));
        }

        Ok(())
    }

    /// 出站 token 自愈骨架：QQ access_token 有效期约 2h，共享槽唯一写入
    /// 点 = start() 的一次 refresh（receive loop 内获取的 token 是局部
    /// 变量，不写回槽）——过期后出站恒被拒且无任何刷新机制。现发送前
    /// 空槽惰性补种；发送被拒（HTTP 非 2xx）刷新一次 token 重试一次；
    /// 重试仍失败保留原始错误（非 token 类失败如 openid 不存在多打一次
    /// 请求，无害）。
    async fn send_with_fresh_token<F, Fut>(&self, send_once: F) -> Result<()>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = Result<()>>,
    {
        if self.access_token.read().is_empty() {
            self.refresh_token().await?;
        }
        match send_once().await {
            Err(e) if Self::is_send_rejected(&e) => {
                debug!(error = %e, "[QQChannel] send rejected, refreshing token and retrying once");
                self.refresh_token().await?;
                send_once().await
            }
            r => r,
        }
    }

    /// 发送被拒判定：HTTP 非 2xx（token 过期的 wire 形态）——传输层错误
    /// 前缀不同（"QQ ... send failed"）与空槽错误（"QQ access token not
    /// available"）不触发重试。
    fn is_send_rejected(e: &NemesisError) -> bool {
        matches!(
            e,
            NemesisError::Channel(m)
                if m.starts_with("QQ C2C send error") || m.starts_with("QQ group send error")
        )
    }

    /// Spawns the WebSocket receive loop for QQ Bot gateway.
    fn spawn_receive_loop(&self) {
        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        *self.cancel_tx.lock() = Some(cancel_tx);

        let http = self.http.clone();
        let config = self.config.clone();
        let running = self.running.clone();
        let bus_sender = self.bus_sender.clone();
        let allow_from = self.config.allow_from.clone();
        let processed_ids = self.processed_ids.clone();
        let processed_seq = self.processed_seq.clone();
        let passive_replies = self.passive_replies.clone();

        tokio::spawn(async move {
            let mut cancel_rx = cancel_rx;
            let mut backoff = INITIAL_BACKOFF;
            // 网关会话凭据（跨重连持久；BUG-20261201-157）：session_id 由
            // READY 捕获、last_seq 随每个 dispatch 推进——重连后二者双全
            // 才走 RESUME 重放窗口，否则 IDENTIFY 新会话（discord.rs
            // can_resume_session 同构判据）。仅 INVALID_SESSION(d=false)
            // 清空。
            let mut session_id: Option<String> = None;
            let mut last_seq: Option<i64> = None;

            loop {
                if !*running.read() {
                    break;
                }

                // Step 1: Get access token
                let token = {
                    let params = serde_json::json!({
                        "appId": config.app_id,
                        "clientSecret": config.app_secret,
                    });

                    let resp = match http
                        .post(format!("{}/app/getAppAccessToken", config.api_base))
                        .json(&params)
                        .send()
                        .await
                    {
                        Ok(r) => r,
                        Err(e) => {
                            warn!(error = %e, "[QQChannel] auth request failed, backing off");
                            tokio::select! {
                                _ = tokio::time::sleep(backoff) => {}
                                _ = &mut cancel_rx => break,
                            }
                            backoff = (backoff * 2).min(MAX_BACKOFF);
                            continue;
                        }
                    };

                    let body: AccessTokenResponse = match nemesis_utils::http_cap::read_json_capped(
                        resp,
                        crate::base::API_JSON_BODY_CAP,
                    )
                    .await
                    {
                        Ok(b) => b,
                        Err(e) => {
                            warn!(error = %e, "[QQChannel] auth parse failed, backing off");
                            tokio::select! {
                                _ = tokio::time::sleep(backoff) => {}
                                _ = &mut cancel_rx => break,
                            }
                            backoff = (backoff * 2).min(MAX_BACKOFF);
                            continue;
                        }
                    };

                    match body.access_token {
                        Some(t) if !t.is_empty() => t,
                        _ => {
                            warn!("[QQChannel] auth returned empty token, backing off");
                            tokio::select! {
                                _ = tokio::time::sleep(backoff) => {}
                                _ = &mut cancel_rx => break,
                            }
                            backoff = (backoff * 2).min(MAX_BACKOFF);
                            continue;
                        }
                    }
                };

                // Step 2: Get WebSocket gateway URL
                let ws_url = {
                    let resp = match http
                        .get(format!("{}/gateway", config.api_base))
                        .header("Authorization", format!("QQBot {token}"))
                        .send()
                        .await
                    {
                        Ok(r) => r,
                        Err(e) => {
                            warn!(error = %e, "[QQChannel] gateway request failed, backing off");
                            tokio::select! {
                                _ = tokio::time::sleep(backoff) => {}
                                _ = &mut cancel_rx => break,
                            }
                            backoff = (backoff * 2).min(MAX_BACKOFF);
                            continue;
                        }
                    };

                    if !resp.status().is_success() {
                        let status = resp.status();
                        warn!(status = %status, "[QQChannel] gateway request failed, backing off");
                        tokio::select! {
                            _ = tokio::time::sleep(backoff) => {}
                            _ = &mut cancel_rx => break,
                        }
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                        continue;
                    }

                    let body: WsGatewayResponse = match nemesis_utils::http_cap::read_json_capped(
                        resp,
                        crate::base::API_JSON_BODY_CAP,
                    )
                    .await
                    {
                        Ok(b) => b,
                        Err(e) => {
                            warn!(error = %e, "[QQChannel] gateway parse failed, backing off");
                            tokio::select! {
                                _ = tokio::time::sleep(backoff) => {}
                                _ = &mut cancel_rx => break,
                            }
                            backoff = (backoff * 2).min(MAX_BACKOFF);
                            continue;
                        }
                    };

                    match body.url {
                        Some(u) if !u.is_empty() => u,
                        _ => {
                            warn!("[QQChannel] gateway returned empty URL, backing off");
                            tokio::select! {
                                _ = tokio::time::sleep(backoff) => {}
                                _ = &mut cancel_rx => break,
                            }
                            backoff = (backoff * 2).min(MAX_BACKOFF);
                            continue;
                        }
                    }
                };

                info!(url = %ws_url, "[QQChannel] bot connecting to WebSocket gateway");

                // Step 3: Connect to WebSocket
                match crate::base::ws_connect_bounded(&ws_url).await {
                    Ok((ws_stream, _)) => {
                        info!("[QQChannel] bot WebSocket connected successfully");
                        backoff = INITIAL_BACKOFF;

                        let (mut write, mut read) = ws_stream.split();

                        // ---- 网关握手（BUG-20261201-157）----
                        // 协议顺序：连接 → 服务端下发 HELLO(op 10，带
                        // heartbeat_interval) → 客户端 IDENTIFY(op 2) /
                        // RESUME(op 6) → READY/RESUMED → 事件投递开始。
                        // 此前缺整条握手链：连接后直接裸心跳，服务端从未
                        // 收到鉴权帧，事件零投递（通道永久聋，无限
                        // connect→服务端超时关闭→退避→重连死循环）。
                        // 任一步失败 → break 'session 落到循环尾退避重连。
                        // labeled block（非 loop）：一次迭代 = 一条连接的完整
                        // 生命周期（Phase A/B/C + 消息循环），任何路径都
                        // break/return，loop 形态会触发 clippy never_loop。
                        'session: {
                            // Phase A：等 HELLO（op 层帧，无 t）
                            let first = tokio::select! {
                                msg = read.next() => msg,
                                _ = tokio::time::sleep(std::time::Duration::from_secs(
                                    HELLO_TIMEOUT_SECS,
                                )) => {
                                    warn!("[QQChannel] gateway HELLO not received in time, reconnecting");
                                    break 'session;
                                }
                                _ = &mut cancel_rx => {
                                    info!("[QQChannel] bot receive loop shutting down");
                                    let _ = tokio::time::timeout(
                                        std::time::Duration::from_secs(WS_WRITE_TIMEOUT_SECS),
                                        write.close(),
                                    )
                                    .await;
                                    return;
                                }
                            };
                            let hello_frame = match first {
                                Some(Ok(Message::Text(text))) => {
                                    serde_json::from_str::<QqDispatchEvent>(&text).ok()
                                }
                                _ => None,
                            };
                            if hello_frame.as_ref().and_then(|f| f.op) != Some(OP_HELLO) {
                                warn!(
                                    "[QQChannel] first gateway frame is not HELLO(op 10), reconnecting"
                                );
                                break 'session;
                            }
                            // 心跳节奏听 HELLO 的（毫秒），缺字段回退固定值
                            let heartbeat_period =
                                parse_hello_interval(hello_frame.as_ref().unwrap().d.as_ref())
                                    .map(std::time::Duration::from_millis)
                                    .unwrap_or(std::time::Duration::from_secs(
                                        HEARTBEAT_FALLBACK_SECS,
                                    ));

                            // Phase B：鉴权——有存量会话（session_id+seq 双全）
                            // 走 RESUME 重放窗口，否则 IDENTIFY 新会话
                            let auth_payload = match (&session_id, last_seq) {
                                (Some(sid), Some(seq)) => {
                                    info!(session_id = %sid, "[QQChannel] resuming gateway session");
                                    build_resume_payload(&format!("QQBot {token}"), sid, seq)
                                }
                                _ => build_identify_payload(
                                    &format!("QQBot {token}"),
                                    INTENT_GROUP_MESSAGES,
                                ),
                            };
                            let auth_sent = tokio::time::timeout(
                                std::time::Duration::from_secs(WS_WRITE_TIMEOUT_SECS),
                                write.send(Message::Text(auth_payload.to_string().into())),
                            )
                            .await;
                            if auth_sent.is_err() {
                                warn!("[QQChannel] auth frame send failed, reconnecting");
                                break 'session;
                            }

                            // Phase C：主循环。心跳从 IDENTIFY/RESUME 发出后按
                            // HELLO 给出的节奏起跳（此前是连接即裸跳 45s）
                            let mut heartbeat_interval = tokio::time::interval(heartbeat_period);
                            // 默认 Burst 在挂起恢复后把错过的心跳
                            // 逐个补发——对端被心跳洪泛。Delay 从当前时刻重排。
                            heartbeat_interval
                                .set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                            heartbeat_interval.tick().await; // skip first tick

                            loop {
                                tokio::select! {
                                    msg = read.next() => {
                                        match msg {
                                            Some(Ok(Message::Text(text))) => {
                                                // Parse QQ dispatch event
                                                match serde_json::from_str::<QqDispatchEvent>(&text)
                                                {
                                                    Ok(event) => {
                                                        // seq 推进（botgo saveSeq 对全部
                                                        // 帧生效）：心跳 d 与 RESUME 续传
                                                        // 都依赖它
                                                        track_seq(&mut last_seq, event.s);

                                                        match event.op {
                                                            // op 层控制帧（无 t，必须按
                                                            // op 路由——此前落 _ debug 臂）
                                                            Some(OP_HEARTBEAT_ACK) => {
                                                                debug!("[QQChannel] bot heartbeat ACK");
                                                            }
                                                            Some(OP_RECONNECT) => {
                                                                // 服务端要求重连：会话凭据保持，
                                                                // 重连握手走 RESUME 重放窗口
                                                                info!("[QQChannel] server requested reconnect");
                                                                break;
                                                            }
                                                            Some(OP_INVALID_SESSION) => {
                                                                if parse_invalid_session_resumable(
                                                                    event.d.as_ref(),
                                                                ) {
                                                                    // 会话仍有效：当前连接上立即 RESUME
                                                                    if let (Some(sid), Some(seq)) =
                                                                        (&session_id, last_seq)
                                                                    {
                                                                        let resume = build_resume_payload(
                                                                            &format!("QQBot {token}"),
                                                                            sid,
                                                                            seq,
                                                                        );
                                                                        let sent = tokio::time::timeout(
                                                                            std::time::Duration::from_secs(
                                                                                WS_WRITE_TIMEOUT_SECS,
                                                                            ),
                                                                            write.send(Message::Text(
                                                                                resume.to_string().into(),
                                                                            )),
                                                                        )
                                                                        .await;
                                                                        if sent.is_err() {
                                                                            warn!("[QQChannel] resume frame send failed");
                                                                            break;
                                                                        }
                                                                    } else {
                                                                        // 无凭据可续：断开重连走 IDENTIFY
                                                                        break;
                                                                    }
                                                                } else {
                                                                    // 会话作废：清凭据，重连后重新 IDENTIFY
                                                                    info!("[QQChannel] gateway session invalidated, will re-identify");
                                                                    session_id = None;
                                                                    last_seq = None;
                                                                    break;
                                                                }
                                                            }
                                                            _ => {
                                                                // dispatch / 事件帧路由
                                                                let event_type =
                                                                    event.t.as_deref().unwrap_or("");

                                                                match event_type {
                                                                    "READY" => {
                                                                        // 捕获 session_id（RESUME 重连凭据，
                                                                        // 官方 botgo WSReadyData.session_id）
                                                                        match event
                                                                            .d
                                                                            .as_ref()
                                                                            .and_then(|d| {
                                                                                d.get("session_id")
                                                                            })
                                                                            .and_then(|v| v.as_str())
                                                                        {
                                                                            Some(sid) => {
                                                                                info!(session_id = %sid, "[QQChannel] bot READY, session captured");
                                                                                session_id =
                                                                                    Some(sid.to_string());
                                                                            }
                                                                            None => {
                                                                                info!("[QQChannel] bot READY event received (no session_id in payload)");
                                                                            }
                                                                        }
                                                                    }
                                                                    "RESUMED" => {
                                                                        info!("[QQChannel] bot RESUMED event received");
                                                                    }
                                                                    "C2C_MESSAGE_CREATE" => {
                                                                if let Some(data) = &event.d {
                                                                    // 去重接线（BUG-20261125-032）：
                                                                    // RESUMED 重放同一 msg_id 在此拦截
                                                                    let msg_id = data
                                                                        .get("id")
                                                                        .and_then(|v| v.as_str())
                                                                        .unwrap_or("");
                                                                    if Self::should_dispatch(
                                                                        &processed_ids,
                                                                        &processed_seq,
                                                                        msg_id,
                                                                    ) {
                                                                        Self::handle_c2c_message(
                                                                            data,
                                                                            &bus_sender,
                                                                            &allow_from,
                                                                            &passive_replies,
                                                                        );
                                                                    } else {
                                                                        debug!(msg_id = %msg_id, "[QQChannel] duplicate C2C message dropped");
                                                                    }
                                                                }
                                                            }
                                                            "GROUP_AT_MESSAGE_CREATE" => {
                                                                if let Some(data) = &event.d {
                                                                    let msg_id = data
                                                                        .get("id")
                                                                        .and_then(|v| v.as_str())
                                                                        .unwrap_or("");
                                                                    if Self::should_dispatch(
                                                                        &processed_ids,
                                                                        &processed_seq,
                                                                        msg_id,
                                                                    ) {
                                                                        Self::handle_group_message(
                                                                            data,
                                                                            &bus_sender,
                                                                            &allow_from,
                                                                            &passive_replies,
                                                                        );
                                                                    } else {
                                                                        debug!(msg_id = %msg_id, "[QQChannel] duplicate group message dropped");
                                                                    }
                                                                }
                                                            }
                                                            _ => {
                                                                debug!(event_type = %event_type, "[QQChannel] bot unhandled event");
                                                            }
                                                        }
                                                    }
                                                        }
                                                    }
                                                    Err(e) => {
                                                        // 解析失败诚实告警（BUG-20261130-085）：ws 帧已
                                                        // 送达、JSON 解析失败零信号静默丢事件——
                                                        // BUG-20261125-033 静默吞家族残留位点（该轮
                                                        // 横向排查 grep 只扫 .json() 形态，未覆盖 ws
                                                        // 帧 from_str 位点）。传输层正常，不计入
                                                        // 重连/退避逻辑。
                                                        warn!(
                                                            error = %e,
                                                            "[QQChannel] dispatch frame parse failed, event lost"
                                                        );
                                                    }
                                                }
                                            }
                                            Some(Ok(Message::Ping(payload))) => {
                                                // BUG-20261115-016：有界写，超时静默放弃本帧
                                                let _ = tokio::time::timeout(
                                                    std::time::Duration::from_secs(WS_WRITE_TIMEOUT_SECS),
                                                    write.send(Message::Pong(payload)),
                                                )
                                                .await;
                                            }
                                            Some(Ok(Message::Close(frame))) => {
                                                info!(frame = ?frame, "[QQChannel] bot WebSocket closed by server");
                                                break;
                                            }
                                            Some(Ok(_)) => {}
                                            Some(Err(e)) => {
                                                warn!(error = %e, "[QQChannel] bot WebSocket stream error");
                                                break;
                                            }
                                            None => {
                                                info!("[QQChannel] bot WebSocket stream ended");
                                                break;
                                            }
                                        }
                                    }
                                    _ = heartbeat_interval.tick() => {
                                        // 心跳：d = 最后收到的 seq（官方 botgo：
                                        // Data = session.LastSeq，非 null）
                                        let heartbeat = build_heartbeat_payload(last_seq);
                                        // BUG-20261115-016：有界写，超时与发送失败同走 break 重连
                                        if tokio::time::timeout(
                                            std::time::Duration::from_secs(WS_WRITE_TIMEOUT_SECS),
                                            write.send(Message::Text(heartbeat.to_string().into())),
                                        )
                                        .await
                                        .is_err()
                                        {
                                            warn!("[QQChannel] bot heartbeat send failed");
                                            break;
                                        }
                                    }
                                    _ = &mut cancel_rx => {
                                        info!("[QQChannel] bot receive loop shutting down");
                                        // BUG-20261115-016：关停路径 close 也有界（挂死连接上 close 同样可永远 pending）
                                        let _ = tokio::time::timeout(
                                            std::time::Duration::from_secs(WS_WRITE_TIMEOUT_SECS),
                                            write.close(),
                                        )
                                        .await;
                                        return;
                                    }
                                }
                            }
                            // 内层循环退出（断流/Close/服务端要求重连）→ 本连接
                            // 结束，落到循环尾退避重连。break 必须在 loop 体后的
                            // 退出路径上：体内置放（曾错置于此）会把「处理完一帧/
                            // 一次心跳」误判成「连接结束」——receive loop 永远只
                            // 跑一轮就重连（clippy never_loop 抓出的锤击网关回归）
                            break 'session;
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "[QQChannel] bot WebSocket connect failed, backing off");
                    }
                }

                if !*running.read() {
                    break;
                }

                // 循环尾退避：旧形态 `select! { sleep => {}, async {} => {} }` 空
                // async 臂首个 poll 即 Ready，select 恒立即返回，退避 sleep 被完全
                // 短路（断连后零间隔重连）。外层所有失败路径（connect 失败/WS 流
                // 结束/服务端 Close）此前都经此位点零间隔重连。
                if !Self::backoff_wait(backoff, &mut cancel_rx).await {
                    break;
                }

                backoff = (backoff * 2).min(MAX_BACKOFF);
            }

            info!("[QQChannel] bot receive loop stopped");
        });
    }

    /// Handles a C2C message event from QQ.
    fn handle_c2c_message(
        data: &serde_json::Value,
        bus_sender: &broadcast::Sender<InboundMessage>,
        allow_from: &[String],
        passive_replies: &Arc<
            parking_lot::Mutex<HashMap<String, (String, std::time::Instant, u32)>>,
        >,
    ) {
        let content = data
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if content.is_empty() {
            return;
        }

        let sender_id = data
            .get("author")
            .and_then(|a| a.get("user_openid"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();

        // Check allow list（BUG-20261121-057：条目侧 trim，收编单点匹配）
        if !allow_from.is_empty() && !crate::base::allow_list_contains(allow_from, &sender_id) {
            debug!(sender_id = %sender_id, "[QQChannel] C2C message filtered by allow_list");
            return;
        }

        let msg_id = data
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let chat_id = format!("c2c:{}", &sender_id);

        // BUG-20261221-052：登记被动回复窗口（出站 send 据此带 msg_id）。
        Self::record_passive_reply(passive_replies, &chat_id, &msg_id);

        let mut metadata = std::collections::HashMap::new();
        if !msg_id.is_empty() {
            metadata.insert("message_id".to_string(), msg_id);
        }
        metadata.insert("chat_type".to_string(), "c2c".to_string());
        // D4-A 批次一（R6110 立案，2026-12-14 用户裁决 A）：路由元数据契约履约：peer_kind/peer_id 路由元数据（telegram 参照契约）——C2C
        // 私聊 direct（dm_scope Main 不动）。
        metadata.insert("peer_kind".to_string(), "direct".to_string());
        metadata.insert("peer_id".to_string(), sender_id.clone());

        let inbound = InboundMessage::user_ingress(
            "qq".to_string(),
            sender_id.clone(),
            chat_id.clone(),
            content,
        )
        .with_session_key(format!("qq:{}", chat_id))
        .with_metadata_map(metadata);

        info!(
            sender_id = %inbound.sender_id,
            chat_id = %inbound.chat_id,
            "[QQChannel] received C2C message"
        );

        if let Err(e) = bus_sender.send(inbound) {
            warn!("[QQChannel] failed to publish inbound message: {e}");
        }
    }

    /// Handles a group @-mention message event from QQ.
    fn handle_group_message(
        data: &serde_json::Value,
        bus_sender: &broadcast::Sender<InboundMessage>,
        allow_from: &[String],
        passive_replies: &Arc<
            parking_lot::Mutex<HashMap<String, (String, std::time::Instant, u32)>>,
        >,
    ) {
        let content = data
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        if content.is_empty() {
            return;
        }

        let sender_id = data
            .get("author")
            .and_then(|a| a.get("member_openid"))
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();

        // Check allow list（BUG-20261121-057：条目侧 trim，收编单点匹配）
        if !allow_from.is_empty() && !crate::base::allow_list_contains(allow_from, &sender_id) {
            debug!(sender_id = %sender_id, "[QQChannel] group message filtered by allow_list");
            return;
        }

        let group_id = data
            .get("group_openid")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let msg_id = data
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let chat_id = format!("group:{}", &group_id);

        // BUG-20261221-052：登记被动回复窗口（出站 send 据此带 msg_id）。
        Self::record_passive_reply(passive_replies, &chat_id, &msg_id);

        let mut metadata = std::collections::HashMap::new();
        if !msg_id.is_empty() {
            metadata.insert("message_id".to_string(), msg_id);
        }
        if !group_id.is_empty() {
            metadata.insert("group_openid".to_string(), group_id.clone());
        }
        metadata.insert("chat_type".to_string(), "group".to_string());
        // D4-A 批次一（R6110 立案，2026-12-14 用户裁决 A）：路由元数据契约履约：peer_kind/peer_id 路由元数据（telegram 参照契约）——群聊
        // 恒 per-peer（agent:qq:group:<group_openid>）不再塌缩互串。
        metadata.insert("peer_kind".to_string(), "group".to_string());
        metadata.insert(
            "peer_id".to_string(),
            if group_id.is_empty() {
                chat_id.clone()
            } else {
                group_id.clone()
            },
        );

        let inbound = InboundMessage::user_ingress(
            "qq".to_string(),
            sender_id.clone(),
            chat_id.clone(),
            content,
        )
        .with_session_key(format!("qq:{}", chat_id))
        .with_metadata_map(metadata);

        info!(
            sender_id = %inbound.sender_id,
            chat_id = %inbound.chat_id,
            "[QQChannel] received group message"
        );

        if let Err(e) = bus_sender.send(inbound) {
            warn!("[QQChannel] failed to publish inbound message: {e}");
        }
    }
}

#[async_trait]
impl Channel for QQChannel {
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
        // spawn 多个并行 receive loop 每条消息 N 倍喂 agent；trait
        // is_running()（读 base 旗标）恒 false 使 manager 运行中守卫失效。
        if self.base.is_running() {
            info!("[QQChannel] already running, skipping duplicate start");
            return Ok(());
        }

        info!("[QQChannel] starting QQ bot");
        *self.running.write() = true;
        self.base.set_running(true);
        self.base.set_enabled(true);

        // Try to obtain access token
        match self.refresh_token().await {
            Ok(token) => info!(token_len = token.len(), "[QQChannel] bot authenticated"),
            Err(e) => warn!(error = %e, "[QQChannel] bot auth failed (will retry in receive loop)"),
        }

        // Start the WebSocket receive loop
        self.spawn_receive_loop();

        info!("[QQChannel] bot started successfully");
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[QQChannel] stopping QQ bot");
        *self.running.write() = false;
        // BUG-20261121-050：对称清 base 旗标（契约面见 start 内注释）。
        self.base.set_running(false);
        self.base.set_enabled(false);

        if let Some(tx) = self.cancel_tx.lock().take() {
            let _ = tx.send(());
        }

        *self.access_token.write() = String::new();
        info!("[QQChannel] bot stopped");
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !*self.running.read() {
            return Err(NemesisError::Channel("QQ bot not running".to_string()));
        }

        self.base.record_sent();

        // BUG-20261221-052：按入站登记解析被动回复参数（窗口内带
        // msg_id+msg_seq；过期/耗尽/无登记 = None 主动消息旧行为）。
        let passive = Self::resolve_passive_reply(&self.passive_replies, &msg.chat_id);

        // Determine message type from chat_id prefix
        if let Some(openid) = msg.chat_id.strip_prefix("c2c:") {
            debug!(openid = %openid, "[QQChannel] sending C2C message");
            self.send_c2c_message(openid, &msg.content, passive).await
        } else if let Some(group_id) = msg.chat_id.strip_prefix("group:") {
            debug!(group_id = %group_id, "[QQChannel] sending group message");
            self.send_group_message(group_id, &msg.content, passive)
                .await
        } else {
            // Default to C2C
            debug!(chat_id = %msg.chat_id, "[QQChannel] sending C2C message (default)");
            self.send_c2c_message(&msg.chat_id, &msg.content, passive)
                .await
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
