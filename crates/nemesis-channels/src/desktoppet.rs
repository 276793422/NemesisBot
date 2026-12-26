//! 桌宠对话通道（feature=`desktoppet`；`enabled` 缺省 **true**——2026-12-25
//! 起，桌宠装了就能聊，关闭走通道页开关）。
//!
//! **B2 起（2026-12-26）桥接形态**：桌宠进程经 WS 反连（pet 侧 `ws_link`）
//! 接入 gateway 统一基础通道（ConsumerHub，dashboard 同款鉴权），本通道
//! 不再主动连桌宠行协议端口（旧 TCP 客户端随本改造退役），只做两端桥：
//!
//! - **上行**：hub 把桌宠 WS 连接上的无 reqId 帧（对话窗用户输入
//!   `{"event":"chat",...}` 等）交给事件闭包 → `event_emitter()` 槽 →
//!   本通道登记的入队闭包（同步无阻塞，tokio 无界缓冲）→ 消费任务 →
//!   只转发 `event=="chat"`，映射 `InboundMessage`
//!   （channel/sender=desktoppet，chat_id=main，
//!   session_key=`desktoppet:main`）进总线。
//!   `event=="chat_reply"`（桌宠广播的下行呈现事件）**不转发**——
//!   否则 bot 回复被再次当作用户输入 = 自回复回环。
//! - **下行**：bot 回复 → `{"action":"chat_show","text":..}` 经
//!   `downlink` 槽（gateway 侧适配器 = ConsumerHub.request，reqId 配对）
//!   下发到桌宠 WS 连接；应答 `{"ok":true}` 兑现；错误文本含 timeout 按
//!   **已投递**处理不重发（重复 chat_show 会让对话框出现双份回复，宁可
//!   诚实丢失）；链路未建立/中断 = 诚实 Err（对话窗显示离线态）。
//! - **依赖倒置**：nemesis-channels 分层不得依赖 nemesis-web——
//!   `PetBridgeDownlink` trait + RwLock 静态槽，gateway 装配点
//!   （pet_hub::connect_pet_channel_bridge）注入 HubPetDownlink 适配器；
//!   上行同构（`event_emitter()` 槽供 hub 桥接闭包惰性解引用，解装配
//!   时序：反连装配先于通道构建）。槽用 RwLock 非 OnceLock：测试注入
//!   自备实现防跨用例污染（生产 set 一次）。
//! - **隔离**：测试拉起的 gateway 未装配反连桥（`downlink()` None）时
//!   通道启动正常但上行无源、下行诚实 Err——与本机真实桌宠天然隔离；
//!   新增不经这些入口的测试 gateway 必须照做。

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tracing::{debug, info, warn};

use nemesis_types::channel::{InboundMessage, OutboundMessage};
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel};

/// chat_show 下行等待应答超时：超时按已投递处理（**不重发**——重复
/// chat_show 会让对话框出现双份回复），warn 留痕。链路内层还有
/// pet 引擎 ENGINE_TIMEOUT（2s）与 gateway PET_REQUEST_TIMEOUT（3s），
/// 三层都收敛为错误文本含 timeout，本层统一按已投递兑现。
const ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// 入站会话键（单一会话：一个桌宠一个对话流）
pub const SESSION_KEY: &str = "desktoppet:main";

/// 下行桥接抽象（依赖倒置：nemesis-channels 分层不得依赖 nemesis-web，
/// gateway 装配点以 `HubPetDownlink`（包 ConsumerHub）实现本 trait 注入
/// 静态槽）。
pub trait PetBridgeDownlink: Send + Sync {
    /// 向当前桌宠 WS 连接下发一行请求并等待 reqId 配对应答原文。
    /// 错误文本语义（消费方按内容判定，与 ConsumerHub 口径一致）：
    /// 含 `timeout` = 帧已发出但等待应答超时（按已投递处理）；
    /// `no active consumer connection` = 桌宠反连未建立（帧未发出）；
    /// 其他 = 链路中断类失败。
    fn request<'a>(
        &'a self,
        payload: &'a str,
        timeout: Duration,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = std::result::Result<String, String>> + Send + 'a>,
    >;

    /// 桌宠反连是否在场（未在场时 send 诚实报错，不等超时）
    fn has_connection(&self) -> bool;
}

/// 下行桥接静态槽（gateway 装配点注入；RwLock 非 OnceLock——测试注入
/// 自备实现防跨用例污染，生产 set 一次）
static DOWNLINK: parking_lot::RwLock<Option<Arc<dyn PetBridgeDownlink>>> =
    parking_lot::RwLock::new(None);

/// 注册下行桥接（gateway 装配点调用；重复注入以最后一次为准）
pub fn set_downlink(downlink: Arc<dyn PetBridgeDownlink>) {
    *DOWNLINK.write() = Some(downlink);
}

/// 当前下行桥接（None = 未装配——测试 gateway 未接反连桥）
pub(crate) fn downlink() -> Option<Arc<dyn PetBridgeDownlink>> {
    DOWNLINK.read().clone()
}

/// 上行事件注入器静态槽（hub 事件闭包 → 本槽 → 通道登记的入队闭包）。
/// gateway 桥接闭包（pet_hub::connect_pet_channel_bridge）**惰性解引用**
/// 本槽：反连装配（web_init install_pet_link）先于通道构建
/// （init_channels），闭包 set 一次、每次 hub 事件现读——通道未启动时
/// None = 帧诚实丢弃（无对话窗订阅者，与旧 TCP 未连接语义一致）。
static EMITTER: parking_lot::RwLock<Option<Arc<dyn Fn(&str) + Send + Sync>>> =
    parking_lot::RwLock::new(None);

/// hub 桥接闭包的惰性解引用点（nemesisbot pet_hub 消费）
pub fn event_emitter() -> Option<Arc<dyn Fn(&str) + Send + Sync>> {
    EMITTER.read().clone()
}

/// 桌宠通道配置（gateway `channels.desktoppet` 段转换而来；
/// `enabled`/`persona_dir` 在 gateway 侧消费，不进本结构）。
/// 端口文件字段 B2 起无消费方（桥接形态不再读端口文件），随 B3 统一
/// 通道改造与行协议服务器一并退役（含 gateway 转换面）。
#[derive(Debug, Clone, Default)]
pub struct DesktoppetConfig {
    /// （B3 退役）显式钉死的端口文件路径
    pub port_file: String,
    /// （B3 退役）缺省私有会合文件
    pub default_port_file: String,
}

/// 上行行分类：只认对话窗用户输入事件；其余（chat_reply 呈现回声 /
/// ok 应答 / 其他事件）None。
/// 回环防线单一裁决点：`chat_reply` 是桌宠对本通道下行 chat_show 的
/// 广播回声，绝不能当用户输入进总线。
fn classify_upstream(line: &str) -> Option<String> {
    let v = serde_json::from_str::<serde_json::Value>(line).ok()?;
    if v.get("event").and_then(|e| e.as_str()) != Some("chat") {
        return None;
    }
    let text = v.get("text").and_then(|t| t.as_str())?;
    if text.is_empty() {
        return None;
    }
    Some(text.to_string())
}

/// 桌宠对话通道（B2 桥接形态：统一基础通道两端桥，不再连 TCP）
pub struct DesktoppetChannel {
    base: BaseChannel,
    bus_sender: tokio::sync::broadcast::Sender<InboundMessage>,
    running: Arc<parking_lot::RwLock<bool>>,
}

impl DesktoppetChannel {
    pub fn new(
        _config: DesktoppetConfig,
        bus_sender: tokio::sync::broadcast::Sender<InboundMessage>,
    ) -> Result<Self> {
        Ok(Self {
            base: BaseChannel::new("desktoppet"),
            bus_sender,
            running: Arc::new(parking_lot::RwLock::new(false)),
        })
    }

    /// 当前桌宠反连是否在场（桥未装配 / 连接不在场 = false）
    pub fn is_connected(&self) -> bool {
        downlink().map(|d| d.has_connection()).unwrap_or(false)
    }

    /// chat_show 下行的可注入超时形态（测试用短窗验证；生产走
    /// [`ACK_TIMEOUT`]）。
    async fn send_with_timeout(&self, msg: OutboundMessage, timeout: Duration) -> Result<()> {
        if !*self.running.read() {
            return Err(NemesisError::Channel(
                "desktoppet channel not running".to_string(),
            ));
        }
        self.base.record_sent();

        let payload = serde_json::json!({
            "action": "chat_show",
            "text": msg.content,
        })
        .to_string();

        let Some(down) = downlink() else {
            return Err(NemesisError::Channel(
                "desktop pet bridge not installed (chat_show lost)".to_string(),
            ));
        };
        if !down.has_connection() {
            return Err(NemesisError::Channel(
                "desktop pet not connected (chat_show lost; the dialog shows offline state)"
                    .to_string(),
            ));
        }

        match down.request(&payload, timeout).await {
            Ok(reply) => {
                let ok = serde_json::from_str::<serde_json::Value>(reply.trim())
                    .ok()
                    .and_then(|v| v.get("ok").and_then(|o| o.as_bool()))
                    .unwrap_or(false);
                if ok {
                    debug!("[DesktoppetChannel] chat_show acknowledged");
                    Ok(())
                } else {
                    warn!("[DesktoppetChannel] chat_show rejected by desktop pet");
                    Err(NemesisError::Channel(
                        "desktop pet rejected chat_show".to_string(),
                    ))
                }
            }
            Err(e) => {
                if e.contains("timeout") {
                    // 已投递假设：帧均已发出（pet 引擎 2s / gateway 请求
                    // 超时都收敛为含 timeout 的错误文本），不重发——重复
                    // chat_show = 对话框双份回复，宁可诚实丢失。
                    warn!(
                        error = %e,
                        "[DesktoppetChannel] chat_show ack timeout — treated as delivered (no resend)"
                    );
                    Ok(())
                } else {
                    Err(NemesisError::Channel(format!(
                        "desktop pet downlink error: {e}"
                    )))
                }
            }
        }
    }
}

#[async_trait]
impl Channel for DesktoppetChannel {
    fn name(&self) -> &str {
        self.base.name()
    }

    fn is_running(&self) -> bool {
        self.base.is_running()
    }

    async fn start(&self) -> Result<()> {
        // 幂等双启守卫（BUG-20261125-019 家族纪律）：重复 start 会重复
        // 登记注入器 + spawn 消费任务；base running 旗标接线保 manager
        // 状态面真实。
        if self.base.is_running() {
            info!("[DesktoppetChannel] already running, skipping duplicate start");
            return Ok(());
        }
        info!("[DesktoppetChannel] starting desktop pet channel (unified-channel bridge)");
        *self.running.write() = true;
        self.base.set_enabled(true);

        // 上行：hub 事件闭包运行在 tokio 上下文（同步代码禁阻塞）→
        // tokio 无界缓冲通道 → 消费任务转总线。stop() 摘 EMITTER 槽 =
        // sender drop = 消费任务自退（hub 桥接闭包只做瞬时 Arc 借用，
        // 不长期持有——槽摘除即断流）。
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        let emitter = Arc::new(move |line: &str| {
            let _ = tx.send(line.to_string());
        }) as Arc<dyn Fn(&str) + Send + Sync>;
        *EMITTER.write() = Some(emitter);

        let bus = self.bus_sender.clone();
        tokio::spawn(async move {
            while let Some(line) = rx.recv().await {
                match classify_upstream(line.trim()) {
                    Some(user_text) => {
                        let inbound = InboundMessage::user_ingress(
                            "desktoppet",
                            "desktoppet",
                            "main",
                            user_text,
                        )
                        .with_session_key(SESSION_KEY.to_string());
                        if let Err(e) = bus.send(inbound) {
                            // 无订阅者（agent loop 未运行）时 broadcast 报
                            // 错——消息无处可去，debug 留痕（对话窗等待
                            // 回复可见）
                            debug!(
                                error = %e,
                                "[DesktoppetChannel] no bus subscriber, chat dropped"
                            );
                        }
                    }
                    None => {
                        debug!(data = %line, "[DesktoppetChannel] non-chat event ignored");
                    }
                }
            }
            debug!("[DesktoppetChannel] upstream consumer exiting (emitter dropped)");
        });

        self.base.set_running(true);
        info!("[DesktoppetChannel] channel started");
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[DesktoppetChannel] stopping desktop pet channel");
        *self.running.write() = false;
        self.base.set_running(false);
        self.base.set_enabled(false);

        // 摘注入器 = sender drop = 上行消费任务自退；下行槽是 gateway
        // 装配面不在此摘（通道可 stop/start 反复，桥接常驻）。
        *EMITTER.write() = None;
        info!("[DesktoppetChannel] channel stopped");
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        Self::send_with_timeout(self, msg, ACK_TIMEOUT).await
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
