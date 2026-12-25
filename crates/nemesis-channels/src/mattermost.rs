//! Mattermost 通道（Wave 3）：REST + WebSocket 双通路直连。
//!
//! - **入站**：WebSocket 网关 `{base}/api/v4/websocket`（连接后首帧发
//!   `authentication_challenge` 鉴权，bot token 模式，无需 OAuth/app token），
//!   消费 `posted` 事件 → `InboundMessage`。
//! - **出站**：REST `POST {base}/api/v4/posts`（`channel_id` + markdown 正文，
//!   可选 `root_id` 线程回复）。
//! - 与 slack 通道同构（`slack.rs` 为参照物）：指数退避重连 / `allow_from`
//!   用户过滤 / chat_id 复合形态 `CHANNEL_ID/ROOT_ID`（对应 slack 的
//!   `CHANNEL/THREAD_TS`）/ 提及剥离。
//! - 消息格式：Mattermost markdown 与 bot 内部格式同为标准 markdown 方言，
//!   正文字段恒等透传（代码块/粗斜体/列表双端原生支持）；格式映射只做
//!   方言差异的必要部分——入站剥离 `@botname` 提及（见 `strip_bot_mention`）。
//! - config：`base_url` + `bot_token` + `allow_from`（用户白名单，空=全放行）
//!   与 `channels`（监听频道 ID/名称映射过滤，空=全部），token 只进 config
//!   结构，绝不硬编码。

#![allow(dead_code)] // channel API client — 完整 schema 镜像自 Mattermost API，部分字段暂未消费

use async_trait::async_trait;
use futures::{SinkExt, StreamExt};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{debug, error, info, warn};

use nemesis_types::channel::{InboundMessage, OutboundMessage};
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel};

const MAX_BACKOFF: std::time::Duration = std::time::Duration::from_secs(60);
const INITIAL_BACKOFF: std::time::Duration = std::time::Duration::from_secs(1);
/// 单帧写超时上限（秒）。BUG-20261115-016：半死连接上无界鉴权帧写 await
/// 会把 ws_session（进而整个重连循环）冻结在第一帧，有界超时让既有
/// 「return true 重连」语义可达。家族值对齐 IRC WRITE_TIMEOUT_SECS。
const WS_WRITE_TIMEOUT_SECS: u64 = 30;
/// WS 鉴权 challenge 的序号（Mattermost 协议要求请求带递增 seq）。
const AUTH_SEQ: u64 = 1;
/// WS 鉴权应答等待上限（秒）。服务端收 challenge 后不回帧也不关连接
/// （挂起的网关/半开代理）会让鉴权等待无限挂起——重连循环卡死、入站
/// 静默死亡而 running 旗标照常（状态面失真）。超时走重连臂（
/// BUG-20261115-016 写超时同族语义的读侧对齐，BUG-20261125-036）；只
/// 约束鉴权阶段——事件流阶段空闲长连接合法，不做读超时。
const AUTH_WAIT_TIMEOUT_SECS: u64 = 30;

// ---------------------------------------------------------------------------
// Mattermost API 类型
// ---------------------------------------------------------------------------

/// Mattermost 通道配置。
/// SEC-002（BUG-20261111-068）：bot token 脱敏。
#[derive(Clone)]
pub struct MattermostConfig {
    /// 服务器基地址（如 `https://mattermost.example.com`，无尾斜杠；http/https）。
    pub base_url: String,
    /// Bot token（Mattermost Bot 账号的 access token，或个人访问令牌）。
    pub bot_token: String,
    /// 允许的用户 ID / 用户名白名单（空 = 全放行）。
    pub allow_from: Vec<String>,
    /// 监听的频道 ID / 名称映射（空 = bot 所在全部频道）。
    pub channels: Vec<String>,
}

crate::debug_redact::impl_redacted_debug!(MattermostConfig {
    plain { base_url, allow_from, channels }
    secret { bot_token }
});

/// Mattermost `POST /api/v4/posts` 请求体。
#[derive(Debug, Serialize)]
struct CreatePostParams {
    channel_id: String,
    message: String,
    /// 线程回复的父帖 ID（空 = 新话题顶层帖）。
    #[serde(skip_serializing_if = "Option::is_none")]
    root_id: Option<String>,
}

/// WebSocket 单连接会话的共享上下文（由重连循环逐连接传入）。
#[derive(Clone)]
struct WsCtx {
    bot_token: String,
    bot_user_id: Arc<parking_lot::RwLock<String>>,
    bot_username: Arc<parking_lot::RwLock<String>>,
    allow_from: Vec<String>,
    listen_channels: Vec<String>,
    bus_sender: broadcast::Sender<InboundMessage>,
    /// 通道 running 标志（与 start_ws_loop 共享）：事件循环按粒度轮询，
    /// stop() 能即时打断存活中的 WS 会话——否则旧会话继续收发直到连接
    /// 自然断开，随后的 start() 再起第二条会话 → 双会话重复入站。
    running: Arc<parking_lot::RwLock<bool>>,
    /// 循环代际（BUG-20261226-005）：与重连循环共享，判代失配即退
    epoch: crate::base::LoopEpoch,
    /// 本代循环在 start() 时捕获的代号
    loop_epoch: u64,
    /// users/me 身份补试用（BUG-20261221-049）：重连循环每轮对空身份补试
    /// （失败按退避重试且不建会话，BUG-20261226-003）——start() 的一次瞬时
    /// 失败（网络抖动/5xx）曾让身份永久为空，posted 事件全量 fail-closed
    /// 丢弃（通道假活）。
    http: reqwest::Client,
    base_url: String,
}

// ---------------------------------------------------------------------------
// MattermostChannel
// ---------------------------------------------------------------------------

/// Mattermost 通道：WebSocket 网关收 + REST API 发。
pub struct MattermostChannel {
    base: BaseChannel,
    config: MattermostConfig,
    http: reqwest::Client,
    running: Arc<parking_lot::RwLock<bool>>,
    /// 循环代际（BUG-20261226-005）：start() bump，防退避窗内 stop→start 旧循环复活
    epoch: crate::base::LoopEpoch,
    /// Bot 账号 user_id（`users/me` 校验后填充；用于过滤自己的消息回声）。
    bot_user_id: Arc<parking_lot::RwLock<String>>,
    /// Bot 账号 username（提及检测 `@username` 与入站提及剥离用）。
    bot_username: Arc<parking_lot::RwLock<String>>,
    /// Bus sender，用于发布入站消息。
    bus_sender: broadcast::Sender<InboundMessage>,
}

impl MattermostChannel {
    /// 创建 `MattermostChannel`。
    pub fn new(
        config: MattermostConfig,
        bus_sender: broadcast::Sender<InboundMessage>,
    ) -> Result<Self> {
        if config.base_url.trim().is_empty() {
            return Err(NemesisError::Channel(
                "mattermost base_url is required".to_string(),
            ));
        }
        let trimmed = config.base_url.trim();
        if !trimmed.starts_with("http://") && !trimmed.starts_with("https://") {
            return Err(NemesisError::Channel(format!(
                "mattermost base_url must start with http:// or https://, got: {trimmed}"
            )));
        }
        if config.bot_token.trim().is_empty() {
            return Err(NemesisError::Channel(
                "mattermost bot_token is required".to_string(),
            ));
        }

        Ok(Self {
            base: BaseChannel::new("mattermost"),
            config,
            http: crate::base::outbound_http_client()?,
            running: Arc::new(parking_lot::RwLock::new(false)),
            epoch: crate::base::LoopEpoch::new(),
            bot_user_id: Arc::new(parking_lot::RwLock::new(String::new())),
            bot_username: Arc::new(parking_lot::RwLock::new(String::new())),
            bus_sender,
        })
    }

    /// 设置 bot user_id（`users/me` 校验后 / 测试注入）。
    pub fn set_bot_user_id(&self, id: String) {
        *self.bot_user_id.write() = id;
    }

    /// 设置 bot username（提及检测用）。
    pub fn set_bot_username(&self, name: String) {
        *self.bot_username.write() = name;
    }

    /// 返回 bot user_id。
    pub fn bot_user_id(&self) -> String {
        self.bot_user_id.read().clone()
    }

    /// 拼接 REST API 绝对地址（基地址去尾斜杠 + `/api/v4` 前缀）。
    fn api_url(&self, path: &str) -> String {
        format!(
            "{}/api/v4{}",
            self.config.base_url.trim().trim_end_matches('/'),
            path
        )
    }

    /// 基地址 → WebSocket 网关地址（https→wss、http→ws）。
    pub fn ws_url_from_base(base_url: &str) -> String {
        let trimmed = base_url.trim().trim_end_matches('/');
        if let Some(rest) = trimmed.strip_prefix("https://") {
            format!("wss://{rest}/api/v4/websocket")
        } else if let Some(rest) = trimmed.strip_prefix("http://") {
            format!("ws://{rest}/api/v4/websocket")
        } else {
            format!("{trimmed}/api/v4/websocket")
        }
    }

    /// 构造 WS 鉴权 challenge 帧（连接后首帧必须发送）。
    pub fn build_auth_message(token: &str) -> String {
        serde_json::json!({
            "seq": AUTH_SEQ,
            "action": "authentication_challenge",
            "data": { "token": token },
        })
        .to_string()
    }

    /// 解析复合 chat_id：`CHANNEL_ID` 或 `CHANNEL_ID/ROOT_ID`（线程回复）。
    pub fn parse_chat_id(chat_id: &str) -> (&str, Option<&str>) {
        if let Some(idx) = chat_id.find('/') {
            (&chat_id[..idx], Some(&chat_id[idx + 1..]))
        } else {
            (chat_id, None)
        }
    }

    /// 剥离文本中对 bot 的 `@username` 提及。
    ///
    /// **边界感知**（BUG-20261125-034）：Mattermost 提及形态是裸 `@username`
    /// （无 slack `<@UID>` 括号定界），朴素 `replace` 会发生前缀吞并——
    /// bot 名 `nem` 时 `@nemesis check`（提及别的用户）被剥成 `esis check`、
    /// `email@nem to you` 被剥成 `email to you`（词中吞并），静默腐蚀喂给
    /// 模型的正文。现只在提及两侧都不是 username 字符时剥离；命中时连带
    /// 吃掉一个尾随空格（防双空格残留）。`.` 计入 username 字符：宁可有
    /// 少见残留（`@bot.` 句尾提及不剥，透明可见），不腐蚀同前缀用户名
    /// （`@bot.doe` 是另一个用户）。
    pub fn strip_bot_mention(text: &str, bot_username: &str) -> String {
        if bot_username.is_empty() {
            return text.to_string();
        }
        let mention = format!("@{bot_username}");
        let is_username_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_');
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(pos) = rest.find(&mention) {
            // 前沿：mention 前一字符仍是 username 字符（如 x@nem）= 非独立提及
            let prev_ok = rest[..pos]
                .chars()
                .next_back()
                .map(|c| !is_username_char(c))
                .unwrap_or(true);
            // 后沿：mention 后一字符仍是 username 字符（如 @nemesis）= 非本 bot 提及
            let after = pos + mention.len();
            let next_ok = rest[after..]
                .chars()
                .next()
                .map(|c| !is_username_char(c))
                .unwrap_or(true);
            if prev_ok && next_ok {
                out.push_str(&rest[..pos]);
                // 吃掉一个尾随空格（mention+space 整段剥离，防双空格）
                let after = if rest[after..].starts_with(' ') {
                    after + 1
                } else {
                    after
                };
                rest = &rest[after..];
            } else {
                // 保留 '@'，从下一字节继续找（pos 处是 ASCII '@'，字节边界安全）
                out.push_str(&rest[..=pos]);
                rest = &rest[pos + 1..];
            }
        }
        out.push_str(rest);
        out.trim().to_string()
    }

    /// 入站格式映射：Mattermost markdown → bot 内部 markdown。
    ///
    /// 两端同为标准 markdown 方言，正文恒等透传；只剥离 bot 自身提及
    /// （否则「@bot 帮我看下」的提及残留会污染模型输入）。
    pub fn to_internal_text(&self, raw: &str) -> String {
        let bot_username = self.bot_username.read().clone();
        Self::strip_bot_mention(raw, &bot_username)
    }

    /// 出站格式映射：bot 内部 markdown → Mattermost markdown（恒等透传）。
    ///
    /// 代码块、粗斜体、列表、引用、`:emoji:` 短代码双端语义一致；
    /// 如后续发现方言差异（如 Mattermost 特有 `!` 折叠语法），在此单点扩展。
    pub fn to_mattermost_markdown(content: &str) -> String {
        content.trim().to_string()
    }

    /// 校验 bot token（GET `users/me`），返回 (user_id, username)。
    async fn validate_bot_token(&self) -> Result<(String, String)> {
        Self::fetch_bot_identity(&self.http, &self.config.base_url, &self.config.bot_token).await
    }

    /// users/me 单一真相源（BUG-20261221-049）：start() 首次校验与重连循环
    /// 身份补试共用同一实现。
    async fn fetch_bot_identity(
        http: &reqwest::Client,
        base_url: &str,
        bot_token: &str,
    ) -> Result<(String, String)> {
        let url = format!("{}/api/v4/users/me", base_url.trim().trim_end_matches('/'));

        let resp = http
            .get(&url)
            .header("Authorization", format!("Bearer {bot_token}"))
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("mattermost users/me failed: {e}")))?;

        let status = resp.status();
        let body: serde_json::Value =
            nemesis_utils::http_cap::read_json_capped(resp, crate::base::API_JSON_BODY_CAP)
                .await
                .map_err(|e| {
                    NemesisError::Channel(format!("mattermost users/me parse failed: {e}"))
                })?;

        if !status.is_success() {
            let msg = body["message"].as_str().unwrap_or("unknown error");
            return Err(NemesisError::Channel(format!(
                "mattermost users/me failed: HTTP {status}: {msg}"
            )));
        }

        let user_id = body["id"].as_str().unwrap_or("").to_string();
        if user_id.is_empty() {
            return Err(NemesisError::Channel(
                "mattermost users/me response missing user id".to_string(),
            ));
        }
        let username = body["username"].as_str().unwrap_or("").to_string();
        Ok((user_id, username))
    }

    /// 出站：POST `/api/v4/posts`（channel_id + markdown 正文 + 可选 root_id）。
    async fn post_message(
        &self,
        channel_id: &str,
        message: &str,
        root_id: Option<&str>,
    ) -> Result<()> {
        let params = CreatePostParams {
            channel_id: channel_id.to_string(),
            message: message.to_string(),
            root_id: root_id.filter(|s| !s.is_empty()).map(String::from),
        };

        let resp = self
            .http
            .post(self.api_url("/posts"))
            .header("Authorization", format!("Bearer {}", self.config.bot_token))
            .json(&params)
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("mattermost post failed: {e}")))?;

        let status = resp.status();
        if !status.is_success() {
            let text = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!(
                "mattermost posts API error: HTTP {status}: {text}"
            )));
        }

        Ok(())
    }

    /// 启动 WebSocket 接收循环（断线指数退避重连，slack 同款骨架）。
    fn start_ws_loop(&self, loop_epoch: u64) {
        let base_url = self.config.base_url.clone();
        let ctx = WsCtx {
            bot_token: self.config.bot_token.clone(),
            bot_user_id: self.bot_user_id.clone(),
            bot_username: self.bot_username.clone(),
            allow_from: self.config.allow_from.clone(),
            listen_channels: self.config.channels.clone(),
            bus_sender: self.bus_sender.clone(),
            running: self.running.clone(),
            epoch: self.epoch.clone(),
            loop_epoch,
            http: self.http.clone(),
            base_url: base_url.clone(),
        };
        let running = self.running.clone();

        tokio::spawn(async move {
            let mut backoff = INITIAL_BACKOFF;

            loop {
                // BUG-20261226-005：代际失配（退避窗内 stop→start）同停机退出，
                // 防旧循环看到新 start() 置回的 running=true 而复活
                if !*running.read() || !ctx.epoch.is_current(ctx.loop_epoch) {
                    break;
                }

                // BUG-20261221-049：users/me 启动期一次瞬时失败会让 bot 身份
                // 永久为空（生产写入点只有 start() 成功臂），posted 事件全量
                // fail-closed 丢弃——通道 running 但入站永久聋。重连循环每轮
                // 对空身份补试，成功即解除聋态，失败按退避重试且不建会话
                // （BUG-20261226-003）；已有身份零开销跳过。
                if ctx.bot_user_id.read().is_empty() {
                    match MattermostChannel::fetch_bot_identity(
                        &ctx.http,
                        &ctx.base_url,
                        &ctx.bot_token,
                    )
                    .await
                    {
                        Ok((user_id, username)) => {
                            *ctx.bot_user_id.write() = user_id.clone();
                            *ctx.bot_username.write() = username.clone();
                            info!(
                                "[MattermostChannel] bot 身份补试成功（user_id: {user_id}, username: @{username}）"
                            );
                        }
                        Err(e) => {
                            // BUG-20261226-003：补试失败按退避重试，身份未知不建会话
                            warn!(
                                "[MattermostChannel] bot 身份补试失败（身份未知不建会话），{backoff:?} 后重试: {e}"
                            );
                            tokio::time::sleep(backoff).await;
                            backoff = (backoff * 2).min(MAX_BACKOFF);
                            continue;
                        }
                    }
                }

                let ws_url = MattermostChannel::ws_url_from_base(&base_url);
                info!("[MattermostChannel] 连接 WebSocket 网关: {ws_url}");

                let ws_stream = match crate::base::ws_connect_bounded(&ws_url).await {
                    Ok((stream, _)) => stream,
                    Err(e) => {
                        warn!("[MattermostChannel] WebSocket 连接失败: {e}，{backoff:?} 后重试");
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                        continue;
                    }
                };

                let session_started = std::time::Instant::now();
                let need_reconnect = MattermostChannel::ws_session(ws_stream, ctx.clone()).await;

                if !need_reconnect || !*running.read() || !ctx.epoch.is_current(ctx.loop_epoch) {
                    break;
                }

                // 会话持续超过阈值 = 鉴权通过且健康运行后正常断开 → 重置退避
                // 快速重连；短命会话（连接成功但鉴权 FAIL 即返）保持指数退避——
                // 否则 token 失效时「连接成功即复位」会形成 1 次/秒的永久重试
                // 循环，MAX_BACKOFF 永远不生效（复查修复）。
                if session_started.elapsed() > std::time::Duration::from_secs(60) {
                    backoff = INITIAL_BACKOFF;
                }

                warn!("[MattermostChannel] 连接断开，{backoff:?} 后重连");
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
            }

            info!("[MattermostChannel] WebSocket 循环退出");
        });
    }

    /// WS 单连接会话：鉴权 challenge → 事件消费直到断开。
    ///
    /// 泛型 S 同时覆盖客户端（`MaybeTlsStream<TcpStream>`）与测试侧服务端
    /// （裸 `TcpStream`）两条路径。
    ///
    /// 返回 `true` 表示需要重连（对端关闭 / 错误 / 鉴权失败）。
    async fn ws_session<S>(ws: tokio_tungstenite::WebSocketStream<S>, ctx: WsCtx) -> bool
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
    {
        use tokio_tungstenite::tungstenite::Message;

        let (mut ws_tx, mut ws_rx) = ws.split();

        // —— 鉴权 challenge：连接后首帧必须认证（bot token 模式）
        // BUG-20261115-016：有界写，超时与发送失败同走重连臂
        let auth = MattermostChannel::build_auth_message(&ctx.bot_token);
        match tokio::time::timeout(
            std::time::Duration::from_secs(WS_WRITE_TIMEOUT_SECS),
            ws_tx.send(Message::Text(auth.into())),
        )
        .await
        {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                warn!("[MattermostChannel] 鉴权帧发送失败: {e}");
                return true;
            }
            Err(_) => {
                warn!("[MattermostChannel] 鉴权帧发送超时（连接疑似挂起）");
                return true;
            }
        }

        // —— 等鉴权应答：status=OK 才进入事件流；FAIL 通常是 token 失效。
        // 整个鉴权阶段有总 deadline（BUG-20261125-036）：服务端不回帧的
        // 挂起连接此前会无限挂起（重连循环卡死）。
        let auth_deadline =
            tokio::time::Instant::now() + std::time::Duration::from_secs(AUTH_WAIT_TIMEOUT_SECS);
        loop {
            let text = match tokio::time::timeout_at(auth_deadline, ws_rx.next()).await {
                Err(_) => {
                    warn!(
                        "[MattermostChannel] 鉴权应答等待超时（{AUTH_WAIT_TIMEOUT_SECS}s 无帧），重连"
                    );
                    return true;
                }
                Ok(Some(Ok(Message::Text(t)))) => t.to_string(),
                Ok(Some(Ok(Message::Close(_)))) => {
                    info!("[MattermostChannel] 鉴权期间被服务端关闭");
                    return true;
                }
                Ok(Some(Ok(_))) => continue,
                Ok(Some(Err(e))) => {
                    warn!("[MattermostChannel] WebSocket 鉴权阶段错误: {e}");
                    return true;
                }
                Ok(None) => {
                    info!("[MattermostChannel] 鉴权期间连接关闭");
                    return true;
                }
            };

            let payload: serde_json::Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(e) => {
                    debug!("[MattermostChannel] 鉴权阶段非 JSON 帧: {e}");
                    continue;
                }
            };

            match payload["status"].as_str() {
                Some("OK") => break,
                Some("FAIL") => {
                    let err = payload["error"]["message"].as_str().unwrap_or("unknown");
                    error!("[MattermostChannel] WebSocket 鉴权失败: {err}");
                    return true;
                }
                _ => continue,
            }
        }

        debug!("[MattermostChannel] WebSocket 鉴权通过，开始消费事件流");

        // —— 事件消费主循环
        loop {
            let text = tokio::select! {
                // running 粒度轮询（200ms tick）：空闲长连接（无消息时
                // ws_rx.next() 可挂很久）下 stop() 也能即时打断会话——否则
                // 旧会话继续收发直到连接自然断开，随后的 start() 再起第二条
                // 会话 → 双会话重复入站、旧会话重连循环永久化（nostr 同款）。
                _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {
                    // BUG-20261226-005：代际失配（stop→start 后旧会话失去存活
                    // 信号）同 stop 退出——快速重启窗内 running 被置回 true，
                    // 只有代际能识别本会话已属死代
                    if !*ctx.running.read() || !ctx.epoch.is_current(ctx.loop_epoch) {
                        info!("[MattermostChannel] stop() 置位或代际失配，事件循环退出");
                        return false;
                    }
                    continue;
                }
                msg = ws_rx.next() => match msg {
                    Some(Ok(Message::Text(t))) => t.to_string(),
                    Some(Ok(Message::Close(_))) => {
                        info!("[MattermostChannel] WebSocket 被服务端关闭");
                        return true;
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => {
                        warn!("[MattermostChannel] WebSocket 错误: {e}");
                        return true;
                    }
                    None => {
                        info!("[MattermostChannel] WebSocket 连接关闭");
                        return true;
                    }
                }
            };

            let payload: serde_json::Value = match serde_json::from_str(&text) {
                Ok(v) => v,
                Err(e) => {
                    warn!("[MattermostChannel] 非 JSON 帧丢弃: {e}");
                    continue;
                }
            };

            match payload["event"].as_str().unwrap_or("") {
                "hello" => {
                    debug!("[MattermostChannel] hello 事件");
                }

                "posted" => {
                    // users/me 校验失败时 bot 身份未知：WS 回声无法过滤，
                    // 放行会形成自问自答放大回路（allow_from 为空全放行时
                    // 尤甚）——fail-closed 丢弃，身份已知后自动恢复。
                    if ctx.bot_user_id.read().is_empty() {
                        warn!(
                            "[MattermostChannel] bot 身份未知（users/me 未通过），\
                             posted 事件丢弃以防自回声回路"
                        );
                        continue;
                    }
                    let inbound = MattermostChannel::parse_posted_event(
                        &payload,
                        &ctx.bot_user_id.read().clone(),
                        &ctx.bot_username.read().clone(),
                        &ctx.allow_from,
                        &ctx.listen_channels,
                    );
                    if let Some(inbound) = inbound {
                        debug!(
                            sender = %inbound.sender_id,
                            chat = %inbound.chat_id,
                            "[MattermostChannel] 入站消息"
                        );
                        if ctx.bus_sender.send(inbound).is_err() {
                            warn!("[MattermostChannel] 入站消息发布失败（bus 无接收者）");
                        }
                    }
                }

                other => {
                    debug!(event = other, "[MattermostChannel] 忽略事件");
                }
            }
        }
    }

    /// 解析 `posted` 事件为 `InboundMessage`（不满足过滤条件返回 None）。
    ///
    /// `data.post` 官方形态是**序列化后的 JSON 字符串**；兼容直接给对象的
    /// 非标准形态（部分版本/网关实现差异）。
    fn parse_posted_event(
        payload: &serde_json::Value,
        bot_user_id: &str,
        bot_username: &str,
        allow_from: &[String],
        listen_channels: &[String],
    ) -> Option<InboundMessage> {
        let event_type = payload["event"].as_str()?;
        if event_type != "posted" {
            return None;
        }

        let data = &payload["data"];
        let post: serde_json::Value = match data.get("post") {
            Some(serde_json::Value::String(s)) => match serde_json::from_str(s) {
                Ok(v) => v,
                Err(e) => {
                    // data.post 应为序列化 JSON 字符串；解析失败 = 协议违规帧，
                    // 诚实告警不留静默丢失（BUG-20261125-031 静默吞同族口径，
                    // BUG-20261125-035）。
                    warn!(error = %e, "[MattermostChannel] posted data.post parse failed, message dropped");
                    return None;
                }
            },
            Some(v @ serde_json::Value::Object(_)) => v.clone(),
            _ => return None,
        };

        // 系统消息（system_join_channel 等）不是用户对话，跳过
        let post_type = post["type"].as_str().unwrap_or("");
        if post_type.starts_with("system") {
            return None;
        }

        // 自己发出的消息会经 WS 回声，必须过滤（防自问自答死循环）
        let user_id = post["user_id"].as_str().unwrap_or("");
        if user_id.is_empty() {
            return None;
        }
        if !bot_user_id.is_empty() && user_id == bot_user_id {
            return None;
        }

        // 其他 bot / webhook 集成的消息跳过（props 里是字符串 "true"）
        let props = &post["props"];
        if prop_flag(props, "from_bot") || prop_flag(props, "from_webhook") {
            return None;
        }

        let channel_id = post["channel_id"]
            .as_str()
            .or_else(|| data["channel_id"].as_str())
            .unwrap_or("");
        if channel_id.is_empty() {
            return None;
        }
        let channel_name = data["channel_name"].as_str().unwrap_or("");

        // 频道映射过滤（channels 配置；空 = 全部）
        if !listen_channels.is_empty()
            && !listen_channels
                .iter()
                .any(|c| c == channel_id || (!channel_name.is_empty() && c == channel_name))
        {
            debug!(channel_id, "[MattermostChannel] 忽略未监听频道的消息");
            return None;
        }

        // 用户白名单过滤（allow_from；匹配 user_id 或用户名，空 = 全部）。
        // BUG-20261121-057：条目侧卫生 trim——手滑空白不得静默击穿白名单
        //（与 base::allow_list_contains / peer_allowed 同口径；此处是
        // user_id/用户名/`@用户名` 三臂复合匹配，保留臂结构只 trim 条目）。
        let sender_name = data["sender_name"]
            .as_str()
            .unwrap_or("")
            .trim_start_matches('@')
            .to_string();
        if !allow_from.is_empty()
            && !allow_from.iter().any(|u| {
                let u = u.trim();
                u == user_id
                    || (!sender_name.is_empty()
                        && (u == sender_name || u == format!("@{sender_name}")))
            })
        {
            debug!("[MattermostChannel] 忽略白名单外用户 {user_id}");
            return None;
        }

        let text = post["message"].as_str().unwrap_or("");
        if text.is_empty() {
            return None;
        }

        let post_id = post["id"].as_str().unwrap_or("");
        let root_id = post["root_id"].as_str().unwrap_or("");

        let mut metadata = HashMap::new();
        metadata.insert("post_id".to_string(), post_id.to_string());
        metadata.insert("user_id".to_string(), user_id.to_string());
        if !channel_name.is_empty() {
            metadata.insert("channel_name".to_string(), channel_name.to_string());
        }
        if !sender_name.is_empty() {
            metadata.insert("sender_name".to_string(), sender_name.clone());
        }
        if !root_id.is_empty() {
            metadata.insert("root_id".to_string(), root_id.to_string());
        }

        // @提及检测（Mattermost 提及形态是 @username）
        if !bot_username.is_empty() && text.contains(&format!("@{bot_username}")) {
            metadata.insert("was_mentioned".to_string(), "true".to_string());
        }

        // BUG-20261221-048：路由元数据契约履约（qq/onebot D4-A 批次一同款，
        // telegram 参照契约）——此前无 peer_kind/peer_id，路由闸缺席回退
        // （peer 默认 direct + DMScope::Main）把所有频道/线程塌缩进
        // agent:main:main 跨频道互串。channel_type "D"（bot 与用户的私聊）
        // 按 direct（dm_scope Main 不动）；其余（O/P/G 及字段缺失）按
        // group per-peer（agent:mattermost:group:<channel_id>），peer 取
        // channel_id（线程 root_id 只进 chat_id 不进 peer 身份）。
        let channel_type = data["channel_type"].as_str().unwrap_or("");
        let is_direct = channel_type == "D";
        metadata.insert(
            "peer_kind".to_string(),
            if is_direct { "direct" } else { "group" }.to_string(),
        );
        metadata.insert(
            "peer_id".to_string(),
            if is_direct {
                user_id.to_string()
            } else {
                channel_id.to_string()
            },
        );

        // 入站格式映射：剥离 bot 自身提及
        let content = MattermostChannel::strip_bot_mention(text, bot_username);

        // 复合 chat_id：线程回复带 root_id（对齐 slack 的 CHANNEL/THREAD_TS）
        let chat_id = if root_id.is_empty() {
            channel_id.to_string()
        } else {
            format!("{channel_id}/{root_id}")
        };

        Some(
            InboundMessage::user_ingress(
                "mattermost".to_string(),
                user_id.to_string(),
                chat_id,
                content,
            )
            .with_metadata_map(metadata),
        )
    }
}

/// 读取 props 布尔旗标（Mattermost 官方序列化为字符串 `"true"`，兼容布尔）。
fn prop_flag(props: &serde_json::Value, key: &str) -> bool {
    match props.get(key) {
        Some(serde_json::Value::String(s)) => s == "true",
        Some(serde_json::Value::Bool(b)) => *b,
        _ => false,
    }
}

#[async_trait]
impl Channel for MattermostChannel {
    fn name(&self) -> &str {
        self.base.name()
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    async fn start(&self) -> Result<()> {
        // 幂等双启守卫（BUG-20261126-108，BUG-20261121-050/BUG-20261125-019
        // 同构家族漏网）：spawn 型 WS gateway loop 无守卫的重复 start 会双
        // 连接双事件流，每条消息 N 倍喂 agent。三轮家族修复（050 只核对接
        // 线 / 019 十通道 / 107 十九通道横扫）清单均未含本通道——set_running
        // 早已接线（050「全接线 ✓」组）恰恰说明它被当接线通道对待，守卫
        // 却从未轮到。与 019 十通道修复完全同构，本批补齐。
        if self.base.is_running() {
            info!("[MattermostChannel] already running, skipping duplicate start");
            return Ok(());
        }
        info!("[MattermostChannel] starting (WebSocket gateway)");

        // 校验 bot token（users/me → bot 身份 + 提及检测用 username）
        match self.validate_bot_token().await {
            Ok((user_id, username)) => {
                *self.bot_user_id.write() = user_id.clone();
                *self.bot_username.write() = username.clone();
                info!(
                    "[MattermostChannel] bot 认证通过（user_id: {user_id}, username: @{username}）"
                );
            }
            Err(e) => {
                warn!("[MattermostChannel] users/me 校验失败（继续启动）: {e}");
            }
        }

        // 先置位再 spawn：tokio 多线程 runtime 下 spawn 的任务可能先于父任务
        // 之后的写执行——循环首行 `if !*running.read() { break; }` 会看到 false
        // 直接永久退出（复查修复的启动竞态，slack 存量同款未动）。
        *self.running.write() = true;
        self.base.set_running(true);

        // BUG-20261226-005：代际 +1 并捕获进本代循环——旧代循环在任一检查点
        // 失配即退，防退避睡眠窗内 stop→start 的旧循环复活成第二条会话
        let loop_epoch = self.epoch.bump();

        // 启动 WebSocket 接收循环
        self.start_ws_loop(loop_epoch);

        self.base.set_enabled(true);
        info!("[MattermostChannel] started");
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[MattermostChannel] stopping");
        *self.running.write() = false;
        self.base.set_running(false);
        self.base.set_enabled(false);
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !*self.running.read() {
            return Err(NemesisError::Channel(
                "mattermost channel not running".to_string(),
            ));
        }

        self.base.record_sent();

        let (channel_id, root_id) = Self::parse_chat_id(&msg.chat_id);
        if channel_id.is_empty() {
            return Err(NemesisError::Channel(format!(
                "invalid mattermost chat ID: {}",
                msg.chat_id
            )));
        }

        // 出站格式映射：bot 内部 markdown → Mattermost markdown
        let content = Self::to_mattermost_markdown(&msg.content);
        self.post_message(channel_id, &content, root_id).await?;
        Ok(())
    }

    fn add_sync_target(&self, name: &str, channel: Arc<dyn Channel>) -> Result<()> {
        self.base.add_sync_target(name, channel)
    }

    fn remove_sync_target(&self, name: &str) {
        self.base.remove_sync_target(name);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
