//! Signal channel (signal-cli-rest-api REST, envelope processing).
//!
//! Uses the signal-cli-rest-api for sending and receiving Signal messages
//! via long polling on the /v1/receive endpoint.

use async_trait::async_trait;
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use nemesis_types::channel::{InboundMessage, OutboundMessage};
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel};

/// Signal channel configuration.
#[derive(Debug, Clone)]
pub struct SignalConfig {
    /// signal-cli-rest-api base URL.
    pub api_url: String,
    /// Signal phone number (with country code).
    pub phone_number: String,
    /// Allowed sender IDs.
    pub allow_from: Vec<String>,
}

/// Signal envelope (incoming message).
#[derive(Debug, Deserialize)]
pub struct SignalEnvelope {
    pub envelope: Option<SignalEnvelopeInner>,
}

/// Inner envelope data.
///
/// BUG-20261125-025：wire 字段名权威真相源 = signal-cli-rest-api swagger
/// `receive.MessageEnvelope`（camelCase：`sourceNumber`/`sourceUuid`/
/// `dataMessage`/`syncMessage`...）。本结构体曾用 snake_case 且无
/// `rename_all`——serde 精确匹配字段名，线上全部 camelCase 键静默忽略：
/// `data_message` 恒 None → receive loop 每条消息 `continue` → 通道 100%
/// 静默丢消息；`source_number` 恒 None → sender 恒 "unknown"（allow_from
/// 配置时所有真实消息被过滤 / 未配置时跨发送者会话键塌缩）。
/// 测试 fixture 自建 snake_case JSON 与线上格式脱锚 = 假绿实证。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalEnvelopeInner {
    pub source: Option<String>,
    pub source_number: Option<String>,
    pub source_uuid: Option<String>,
    pub timestamp: Option<i64>,
    pub data_message: Option<SignalDataMessage>,
    pub sync_message: Option<serde_json::Value>,
}

/// Signal data message.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalDataMessage {
    pub timestamp: Option<i64>,
    pub message: Option<String>,
    pub group_info: Option<SignalGroupInfo>,
}

/// Signal group info.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalGroupInfo {
    pub group_id: Option<String>,
    pub group_name: Option<String>,
}

/// Sender 身份提取单一真相源：优先手机号（sourceNumber），回落 source，
/// 再回落 sourceUuid（隐藏号码账户只有 UUID 形态身份），全缺 = "unknown"。
fn envelope_sender(inner: &SignalEnvelopeInner) -> String {
    inner
        .source_number
        .as_deref()
        .or(inner.source.as_deref())
        .or(inner.source_uuid.as_deref())
        .unwrap_or("unknown")
        .to_string()
}

/// Processes a received envelope → (sender, chat_id, content, timestamp)。
///
/// 模块级自由函数：receive loop 与测试共用同一提取逻辑（此前 loop 内联
/// 副本与 pub 方法双路径，测试锚不到生产路径——025 假绿的结构性成因之一）。
pub fn process_envelope(envelope: &SignalEnvelopeInner) -> Option<(String, String, String, i64)> {
    let data_msg = envelope.data_message.as_ref()?;
    let content = data_msg.message.as_deref().unwrap_or("");
    if content.is_empty() {
        return None;
    }

    let sender = envelope_sender(envelope);

    let chat_id = if let Some(ref group_info) = data_msg.group_info {
        group_info
            .group_id
            .clone()
            .unwrap_or_else(|| sender.clone())
    } else {
        sender.clone()
    };

    Some((
        sender,
        chat_id,
        content.to_string(),
        data_msg.timestamp.unwrap_or(0),
    ))
}

/// Signal channel using signal-cli-rest-api.
pub struct SignalChannel {
    base: BaseChannel,
    config: SignalConfig,
    http: reqwest::Client,
    running: Arc<parking_lot::RwLock<bool>>,
    /// 循环代际（BUG-20261226-005）：start() bump，防退避窗内 stop→start 旧循环复活
    epoch: crate::base::LoopEpoch,
    /// 已处理时间戳去重表（Arc 槽位：spawn 闭包与实例方法共享同一张表）。
    /// BUG-20261125-038：signal-cli REST 长轮询 at-least-once（消费超时/
    /// 服务重启等场景重复投递同一 envelope），此前表存在但 receive loop
    /// 零调用（死代码，与 qq BUG-20261125-032 同构），重复消息原样喂 agent。
    processed_timestamps: Arc<parking_lot::RwLock<HashMap<i64, bool>>>,
    bus_sender: broadcast::Sender<InboundMessage>,
}

impl SignalChannel {
    /// Creates a new `SignalChannel`.
    pub fn new(
        config: SignalConfig,
        bus_sender: broadcast::Sender<InboundMessage>,
    ) -> Result<Self> {
        if config.api_url.is_empty() || config.phone_number.is_empty() {
            return Err(NemesisError::Channel(
                "signal api_url and phone_number are required".to_string(),
            ));
        }

        Ok(Self {
            base: BaseChannel::new("signal"),
            config: SignalConfig {
                // api_url 尾斜杠归一：config 反序列化直通，用户从 signal-cli
                // REST 文档/示例复制带尾斜杠 base（如 `http://127.0.0.1:8080/`）
                // 时 receive_url/send 的 `format!("{}/v1/...")` 产生
                // `//v1/receive/` 双斜杠——signal-cli-rest-api 服务路由精确
                // 匹配 404，收发全挂（BUG-20261109-034，与 discord/telegram/
                // qq 的 BUG-20261109-012 同族）。构造期写回 = 拼接消费点
                // （receive_url + send）的单一归一漏斗。
                api_url: config.api_url.trim_end_matches('/').to_string(),
                ..config
            },
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(120))
                // 凭据随重定向跨主机泄漏防线（nemesis-utils::http_redirect
                // 同源跟随/跨源终停；signal 独立 builder 不走 base 共享面）。
                .redirect(nemesis_utils::http_redirect::no_cross_host_redirect_policy())
                .build()
                .map_err(|e| NemesisError::Channel(format!("HTTP client creation failed: {e}")))?,
            running: Arc::new(parking_lot::RwLock::new(false)),
            epoch: crate::base::LoopEpoch::new(),
            processed_timestamps: Arc::new(parking_lot::RwLock::new(HashMap::new())),
            bus_sender,
        })
    }

    /// Returns the receive URL for long polling.
    pub fn receive_url(&self) -> String {
        format!(
            "{}/v1/receive/{}",
            self.config.api_url, self.config.phone_number
        )
    }

    /// Checks if a timestamp has already been processed.
    pub fn is_duplicate(&self, timestamp: i64) -> bool {
        Self::dedup_check(&self.processed_timestamps, timestamp)
    }

    /// 去重查表核心（静态形态：spawn 闭包持有的 Arc 槽位与实例方法同源）。
    /// 重复返回 `true`（is_duplicate 语义），首见登记后返回 `false`。
    fn dedup_check(map: &parking_lot::RwLock<HashMap<i64, bool>>, timestamp: i64) -> bool {
        let mut m = map.write();
        if m.contains_key(&timestamp) {
            return true;
        }
        m.insert(timestamp, true);

        // Simple cleanup: limit map size
        if m.len() > 10000 {
            // BUG-20261211-016：HashMap 迭代序随机，裸 keys().take(n) 淘汰哪
            // 一半不确定（新近记录可能被错杀）。key 即毫秒时间戳——按升序
            // 淘汰最旧一半。
            let mut keys: Vec<i64> = m.keys().copied().collect();
            keys.sort_unstable();
            for key in keys.into_iter().take(5000) {
                m.remove(&key);
            }
        }

        false
    }

    /// 分派前去重判定（BUG-20261125-038 接线点）：timestamp 非零查表——首见
    /// 放行并登记、重复丢弃；timestamp 为 0 恒放行——process_envelope 对缺失
    /// timestamp 落 0（unwrap_or(0)），无键可查；若把 0 也登记，所有缺时间戳
    /// 消息会被折叠成一条（每批只活一条），与 qq 空 msg_id 恒放行同语义。
    fn should_publish(map: &parking_lot::RwLock<HashMap<i64, bool>>, timestamp: i64) -> bool {
        timestamp == 0 || !Self::dedup_check(map, timestamp)
    }

    /// Sends a message to a number or group.
    ///
    /// BUG-20261130-083：wire 对齐 signal-cli-rest-api swagger `/v2/send`
    /// （与 BUG-20261125-025 的 receive 侧同一真相源
    /// `src/docs/swagger.json`）。修复前三重失配 = 发送 100% 失败：
    /// ① URL 带尾段 `{api}/v2/send/{phone}`——swagger 路由是 body-only 的
    ///   `/v2/send`（无路径参数），该服务路由精确匹配（BUG-20261109-034
    ///   已实证双斜杠都 404）→ 404；
    /// ② payload 必填 `{number*(发送账号), recipients*(目标数组),
    ///   message*}`——旧 payload 缺 recipients 必填字段，且把接收方填进
    ///   `number`（语义 = 发送账号标识，swagger: "Account identifier"）；
    /// ③ `group` 字段在 schema 中不存在——群目标与号码目标统一放
    ///   `recipients` 数组表达，不存在独立字段开关。
    /// 修复后：群/一对一/UUID 形态身份（隐藏号码账户，36 字符）统一走
    /// recipients，旧 `chat_id.len() > 20` 群判定启发式整体删除（服务端
    /// wire 层面不再需要区分）。
    pub async fn send_signal_message(&self, to: &str, content: &str) -> Result<()> {
        let url = format!("{}/v2/send", self.config.api_url);

        let resp = self
            .http
            .post(&url)
            .json(&serde_json::json!({
                "number": self.config.phone_number,
                "recipients": [to],
                "message": content,
            }))
            .send()
            .await
            .map_err(|e| NemesisError::Channel(format!("signal send failed: {e}")))?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(NemesisError::Channel(format!("signal send error: {body}")));
        }

        Ok(())
    }
}

#[async_trait]
impl Channel for SignalChannel {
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
            info!("[SignalChannel] already running, skipping duplicate start");
            return Ok(());
        }
        info!("[SignalChannel] starting Signal channel");
        *self.running.write() = true;
        self.base.set_running(true);
        self.base.set_enabled(true);

        let bus = self.bus_sender.clone();
        let http = self.http.clone();
        let receive_url = self.receive_url();
        let running = self.running.clone();
        // BUG-20261226-005：代际 +1 并捕获进本代循环——退避睡眠窗内
        // stop→start 后旧代循环在任一检查点失配即退，不复活成第二条会话
        let loop_epoch = self.epoch.bump();
        let epoch = self.epoch.clone();
        let allow_from = self.config.allow_from.clone();
        let processed_timestamps = self.processed_timestamps.clone();

        tokio::spawn(async move {
            let poll_interval = std::time::Duration::from_secs(5);
            let mut backoff = std::time::Duration::from_secs(1);
            let max_backoff = std::time::Duration::from_secs(60);

            loop {
                // BUG-20261226-005：代际失配（退避窗内 stop→start）同停机退出
                if !*running.read() || !epoch.is_current(loop_epoch) {
                    break;
                }

                tokio::time::sleep(poll_interval).await;

                // BUG-20261226-005：代际失配（轮询睡眠窗内 stop→start）同停机退出
                if !*running.read() || !epoch.is_current(loop_epoch) {
                    break;
                }

                let resp = match http.get(&receive_url).send().await {
                    Ok(r) => r,
                    Err(e) => {
                        warn!("[SignalChannel] poll error: {e}");
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(max_backoff);
                        continue;
                    }
                };

                if !resp.status().is_success() {
                    warn!("[SignalChannel] poll returned {}", resp.status());
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(max_backoff);
                    continue;
                }

                backoff = std::time::Duration::from_secs(1);

                let envelopes: Vec<SignalEnvelope> =
                    match nemesis_utils::http_cap::read_json_capped(
                        resp,
                        // BUG-20261207-042：批量接收端点走 16MB 帽（轮询间隙
                        // 积压的未读信封按批量一次交付，4MB 通用帽会把极端积压
                        // 永久卡死在超帽循环里）。
                        crate::base::BATCH_RECEIVE_BODY_CAP,
                    )
                    .await
                    {
                        Ok(e) => e,
                        // BUG-20261129-046（BUG-20261125-031 同族）：解析失败静默
                        // continue 让畸形响应不可观测——诚实告警；固定 poll_interval
                        // 在 loop 头节流，无洪水风险，不加重试。
                        Err(e) => {
                            warn!("[SignalChannel] notification poll parse failed: {e}");
                            continue;
                        }
                    };

                for envelope in envelopes {
                    let inner = match envelope.envelope {
                        Some(e) => e,
                        None => continue,
                    };

                    // BUG-20261125-025：提取逻辑与测试共用模块级自由函数
                    // （单一真相源；此前此处内联副本与 pub 方法双路径漂移，
                    // 测试锚不到生产路径）。
                    let (sender, chat_id, content, timestamp) = match process_envelope(&inner) {
                        Some(t) => t,
                        None => continue,
                    };

                    // 去重接线（BUG-20261125-038）：长轮询重复投递同一
                    // envelope（同 timestamp）在此拦截
                    if !Self::should_publish(&processed_timestamps, timestamp) {
                        debug!(timestamp = %timestamp, "[SignalChannel] duplicate message dropped");
                        continue;
                    }

                    // Filter by allow_from
                    if !allow_from.is_empty()
                        && !crate::base::allow_list_contains(&allow_from, &sender)
                    {
                        continue;
                    }

                    let inbound = InboundMessage::user_ingress(
                        "signal".to_string(),
                        sender,
                        chat_id.clone(),
                        content,
                    )
                    .with_session_key(chat_id)
                    .with_metadata_map({
                        let mut m = std::collections::HashMap::new();
                        m.insert("timestamp".to_string(), timestamp.to_string());
                        m
                    });

                    if let Err(e) = bus.send(inbound) {
                        warn!("[SignalChannel] failed to publish inbound message to bus: {e}");
                    }
                }
            }

            info!("[SignalChannel] receive loop stopped");
        });

        info!("[SignalChannel] channel started");
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[SignalChannel] stopping Signal channel");
        *self.running.write() = false;
        // BUG-20261125-019：对称清 base 旗标（契约面见 start 内注释）。
        self.base.set_running(false);
        self.base.set_enabled(false);
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !*self.running.read() {
            return Err(NemesisError::Channel(
                "signal channel not running".to_string(),
            ));
        }

        self.base.record_sent();

        // BUG-20261130-083：群/一对一目标统一进 recipients（服务端 wire 单一
        // 形态），旧 `chat_id.len() > 20` 群判定启发式删除——UUID 形态身份
        // （隐藏号码账户，36 字符）会被它误判成群组。
        self.send_signal_message(&msg.chat_id, &msg.content).await
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
