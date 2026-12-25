//! 桌宠对话通道（feature=`desktoppet`，**默认开**（2026-12-21 拍板修正，
//! 桌宠聊天唯一链路；注释曾失实默认关——BUG-20261226-013）；计划真相源
//! `docs/PLAN/2026-12-20_桌宠对话通道计划.md` §4）。
//!
//! gateway 进程内直连桌宠进程（nemesisbot pet 形态，进程内 dll 桌宠 UI 的
//! 行协议端口——2026-12-21 形态重构前执行体是 desktop-pet.exe 子进程）
//! （桌宠是本机 127.0.0.1 的 TCP 服务，端口写在其端口文件）：
//!
//! - **上行**：对话窗用户输入以 `{"event":"chat","text":..,"seq":N}`
//!   广播 → 本通道只转发 `event=="chat"`，映射 `InboundMessage`
//!   （channel/sender=desktoppet，chat_id=main，
//!   session_key=`desktoppet:main`）进总线。
//!   `event=="chat_reply"`（桌宠广播的下行呈现事件）**不转发**——
//!   否则 bot 回复被再次当作用户输入 = 自回复回环。
//! - **下行**：bot 回复 → `{"action":"chat_show","text":..}`（桌宠
//!   应答 `{"ok":true}`；等待应答但**超时不重发**——重复 chat_show
//!   会让对话框出现双份回复，宁可诚实丢失）。
//! - **连接管理**：启动即尝试连接；端口文件每拍重读（桌宠可能重启
//!   换端口，连接期内也持续监视）；断线后下个周期自动重连；连接即
//!   `{"hello":"channel"}` 握手（桌宠侧通道计数供对话窗「网关通道
//!   未连接」诚实提示供数，不计租约）。
//!
//! 多实例（拍板 5）：端口文件落点 config `channels.desktoppet.port_file`
//! 覆盖，其次环境变量 `DESKTOP_PET_PORT_FILE`（与桌宠执行体同一解析链），
//! 最后系统临时目录 `desktop-pet.port`。多个 gateway 指向同一个桌宠时
//! 上行会各收一份（对话窗广播给所有客户端）、下行各写一份（回复重复
//! 显示）——文档约定一机一 gateway 接桌宠，不在代码层去重。

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedWriteHalf;
use tracing::{debug, info, warn};

use nemesis_types::channel::{InboundMessage, OutboundMessage};
use nemesis_types::error::{NemesisError, Result};

use crate::base::{BaseChannel, Channel};
use nemesis_utils::line_cap::read_line_capped;

/// 单行字节帽：与桌宠执行体同口径（1MB），故障对端的超长行丢弃跳过。
const MAX_LINE_BYTES: usize = 1024 * 1024;

/// 端口文件重读周期 / 断线重连节奏（桌宠重启换端口的收敛上限）
const POLL_INTERVAL: Duration = Duration::from_secs(5);

/// 连接握手超时（loopback 本机连接，5s 已远超任何合法路径）
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

/// 握手窗口事件帧缓冲帽（BUG-20261226-004）：窗口内 chat 上行缓冲待握手
/// 成功后回放；超帽丢弃防握手异常时无界缓冲。帽远低于生产入站总线容量
/// （1024）——回放突发自身不致消费者 Lagged。
const HANDSHAKE_EVENT_BUFFER_CAP: usize = 32;

/// chat_show 应答等待超时：超时按已投递处理（**不重发**——重复
/// chat_show 会让对话框出现双份回复），warn 留痕
const ACK_TIMEOUT: Duration = Duration::from_secs(5);

/// 入站会话键（单一会话：一个桌宠一个对话流）
pub const SESSION_KEY: &str = "desktoppet:main";

/// 共享写半部：槽内放 `Arc<Mutex<..>>` 而非裸半部——send 路径可廉价
/// 快照（Arc clone）再锁，写失败时按 `Arc::ptr_eq` 只摘除仍属本连接的
/// 槽位（无条件清槽可能在重连窗口内误杀新连接的写半部，且写半部无人
/// 补注册=发送面永久失能；maixcam evict_writer_if_current 同款纪律）。
type SharedWriter = Arc<tokio::sync::Mutex<OwnedWriteHalf>>;

/// chat_show 应答路由槽（manager 出站单任务串行派发——单飞行）
type AckSlot = Arc<parking_lot::Mutex<Option<tokio::sync::oneshot::Sender<serde_json::Value>>>>;

/// 桌宠通道配置（gateway `channels.desktoppet` 段转换而来；
/// `enabled`/`persona_dir` 在 gateway 侧消费，不进本结构）
#[derive(Debug, Clone, Default)]
pub struct DesktoppetConfig {
    /// 桌宠行协议端口文件路径（空 = `DESKTOP_PET_PORT_FILE` env >
    /// 临时目录 `desktop-pet.port`，与桌宠执行体解析链同源）
    pub port_file: String,
}

/// 端口文件落点解析（config 覆盖 > env > 临时目录默认；纯函数形态
/// 便于测试注入）
fn port_file_path(config_value: &str, env_value: Option<String>) -> std::path::PathBuf {
    if !config_value.trim().is_empty() {
        return std::path::PathBuf::from(config_value.trim());
    }
    if let Some(p) = env_value.filter(|p| !p.trim().is_empty()) {
        return std::path::PathBuf::from(p);
    }
    std::env::temp_dir().join("desktop-pet.port")
}

/// 端口文件文本 → 端口（trim + u16 解析；坏文件 = None，下个周期重读）
fn parse_port_file_text(text: &str) -> Option<u16> {
    text.trim().parse::<u16>().ok()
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

/// 连接循环的 owned 上下文（tokio spawn 要求 'static——通道本体在
/// manager 的 Arc<dyn Channel> 里，spawn 侧全部拿 clone）。
/// `poll` 供测试注入短周期（生产 = [`POLL_INTERVAL`]）。
#[derive(Clone)]
struct LoopCtx {
    running: Arc<parking_lot::RwLock<bool>>,
    /// 当前连接写半部（None = 未连接）；连接任务注册，断开/换端口时摘除
    writer: Arc<parking_lot::Mutex<Option<SharedWriter>>>,
    pending_ack: AckSlot,
    bus_sender: tokio::sync::broadcast::Sender<InboundMessage>,
    port_file_cfg: String,
    poll: Duration,
}

impl LoopCtx {
    fn from_channel(ch: &DesktoppetChannel) -> Self {
        Self {
            running: ch.running.clone(),
            writer: ch.writer.clone(),
            pending_ack: ch.pending_ack.clone(),
            bus_sender: ch.bus_sender.clone(),
            port_file_cfg: ch.config.port_file.clone(),
            poll: POLL_INTERVAL,
        }
    }

    fn port_file(&self) -> std::path::PathBuf {
        port_file_path(
            &self.port_file_cfg,
            std::env::var("DESKTOP_PET_PORT_FILE").ok(),
        )
    }
}

/// 桌宠对话通道（TCP 客户端形态：gateway 连出桌宠行协议端口）
pub struct DesktoppetChannel {
    base: BaseChannel,
    config: DesktoppetConfig,
    bus_sender: tokio::sync::broadcast::Sender<InboundMessage>,
    running: Arc<parking_lot::RwLock<bool>>,
    writer: Arc<parking_lot::Mutex<Option<SharedWriter>>>,
    pending_ack: AckSlot,
    cancel_tx: parking_lot::Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

impl DesktoppetChannel {
    pub fn new(
        config: DesktoppetConfig,
        bus_sender: tokio::sync::broadcast::Sender<InboundMessage>,
    ) -> Result<Self> {
        Ok(Self {
            base: BaseChannel::new("desktoppet"),
            config,
            bus_sender,
            running: Arc::new(parking_lot::RwLock::new(false)),
            writer: Arc::new(parking_lot::Mutex::new(None)),
            pending_ack: Arc::new(parking_lot::Mutex::new(None)),
            cancel_tx: parking_lot::Mutex::new(None),
        })
    }

    /// 当前是否已连接桌宠
    pub fn is_connected(&self) -> bool {
        self.writer.lock().is_some()
    }

    /// 连接主循环：立即尝试 → 失败/断开后隔一个周期重试。
    /// 端口文件缺失/坏值按「桌宠还没起」诚实等待，不刷错误日志。
    async fn connection_loop(ctx: LoopCtx, mut cancel_rx: tokio::sync::oneshot::Receiver<()>) {
        loop {
            if !*ctx.running.read() {
                info!("[DesktoppetChannel] not running, connection loop exiting");
                break;
            }
            Self::try_connect_and_run(&ctx, &mut cancel_rx).await;
            // 重试节奏（取消优先于睡眠）
            tokio::select! {
                _ = &mut cancel_rx => {
                    info!("[DesktoppetChannel] cancelled, connection loop exiting");
                    break;
                }
                _ = tokio::time::sleep(ctx.poll) => {}
            }
        }
    }

    /// 单次尝试：读端口文件 → 连接 → 握手 → 读循环直至断开/取消/换端口。
    /// 返回即本次尝试已结束（成功连过或失败），写半部已不在槽内。
    async fn try_connect_and_run(
        ctx: &LoopCtx,
        cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
    ) {
        if !*ctx.running.read() {
            return;
        }
        let port_file = ctx.port_file();
        let Ok(text) = tokio::fs::read_to_string(&port_file).await else {
            debug!(
                file = %port_file.display(),
                "[DesktoppetChannel] port file not readable yet (desktop pet not started?)"
            );
            return;
        };
        let Some(port) = parse_port_file_text(&text) else {
            warn!(
                file = %port_file.display(),
                "[DesktoppetChannel] port file malformed, waiting next tick"
            );
            return;
        };
        let connect = tokio::net::TcpStream::connect(("127.0.0.1", port));
        let stream = match tokio::time::timeout(HANDSHAKE_TIMEOUT, connect).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                debug!(port, error = %e, "[DesktoppetChannel] connect failed, waiting next tick");
                return;
            }
            Err(_) => {
                debug!(
                    port,
                    "[DesktoppetChannel] connect timed out, waiting next tick"
                );
                return;
            }
        };
        info!(port, "[DesktoppetChannel] connected to desktop pet");
        Self::run_connection(ctx, stream, port, cancel_rx).await;
        info!("[DesktoppetChannel] connection ended, will retry next tick");
    }

    /// 单连接生命周期：握手 → 注册写半部 → 读循环（上行转发 / 应答
    /// 兑现 / 端口变更自愈）。返回即连接已死（写半部已摘除）。
    async fn run_connection(
        ctx: &LoopCtx,
        stream: tokio::net::TcpStream,
        connected_port: u16,
        cancel_rx: &mut tokio::sync::oneshot::Receiver<()>,
    ) {
        let mut stream = stream;
        let _ = stream.set_nodelay(true);

        // 握手：hello:"channel"（桌宠侧通道计数；不计租约、断开不触发
        // 控制台重拉）。应答形态 {"ok":true}，非 ok 视为握手失败。
        // 握手读写都在 split 之前完成（借 &mut stream 读，读完再拆两半）。
        // 事件帧先到不丢连接（BUG-20261224-007：旧版桌宠把连接挂广播表
        // 早于写握手应答，握手窗口内的广播可能抢在 {"ok":true} 前成为首行，
        // 不许把它当握手失败丢连接）；事件帧缓冲待握手成功后回放
        // （BUG-20261226-004：007 只保连接、帧本身仍被丢弃=丢对话上行）。
        if let Err(e) = stream.write_all(b"{\"hello\":\"channel\"}\n").await {
            debug!(error = %e, "[DesktoppetChannel] handshake write failed");
            return;
        }
        let mut buffered_events: Vec<String> = Vec::new();
        let ack = {
            let mut hs_reader = BufReader::new(&mut stream);
            let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
            let mut acked: Option<String> = None;
            while acked.is_none() {
                let read = tokio::time::timeout_at(deadline, async {
                    read_line_capped(&mut hs_reader, MAX_LINE_BYTES).await
                })
                .await;
                match read {
                    Err(_) => break,                     // 握手窗口耗尽
                    Ok(Err(_)) => break,                 // 读失败 = 连接已死
                    Ok(Ok(None)) => break,               // EOF
                    Ok(Ok(Some((_raw, true)))) => break, // 超长残行 = 行协议对不上
                    Ok(Ok(Some((raw, false)))) => {
                        let line = String::from_utf8_lossy(&raw).into_owned();
                        let is_event = serde_json::from_str::<serde_json::Value>(&line)
                            .map(|v| v.get("event").is_some())
                            .unwrap_or(false);
                        if is_event {
                            // BUG-20261226-004：缓冲回放；超帽丢弃
                            if buffered_events.len() < HANDSHAKE_EVENT_BUFFER_CAP {
                                buffered_events.push(line);
                            } else {
                                debug!("[DesktoppetChannel] handshake event buffer full, dropping");
                            }
                        } else {
                            acked = Some(line);
                        }
                    }
                }
            }
            acked
        };
        let ack_ok = ack
            .as_deref()
            .and_then(|a| serde_json::from_str::<serde_json::Value>(a.trim()).ok())
            .and_then(|v| v.get("ok").and_then(|o| o.as_bool()))
            .unwrap_or(false);
        if !ack_ok {
            debug!(
                ack = ?ack,
                "[DesktoppetChannel] handshake rejected or malformed, dropping connection"
            );
            return;
        }

        let (reader, writer_half) = stream.into_split();
        let writer: SharedWriter = Arc::new(tokio::sync::Mutex::new(writer_half));
        *ctx.writer.lock() = Some(writer);
        // BUG-20261226-004：握手窗口缓冲的事件帧按主循环同路径回放
        // （先于主循环首读 = 顺序保证；握手失败臂不回放，缓冲随连接丢弃）
        for line in &buffered_events {
            Self::handle_line(ctx, line.trim());
        }
        let mut reader = BufReader::new(reader);

        // 端口变更检测：连接期内每拍重读端口文件，值变了（≠ 本连接建立
        // 时的端口）= 桌宠重启换了端口，当前连接作废重连。
        let mut port_tick = tokio::time::interval(ctx.poll);
        port_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let port_file = ctx.port_file();

        loop {
            tokio::select! {
                _ = &mut *cancel_rx => {
                    info!("[DesktoppetChannel] cancelled during connection");
                    break;
                }
                _ = port_tick.tick() => {
                    let cur = tokio::fs::read_to_string(&port_file)
                        .await
                        .ok()
                        .and_then(|t| parse_port_file_text(&t));
                    if cur.is_some() && cur != Some(connected_port) {
                        info!(
                            from = connected_port,
                            to = ?cur,
                            "[DesktoppetChannel] port file changed, dropping stale connection"
                        );
                        break;
                    }
                }
                read = read_line_capped(&mut reader, MAX_LINE_BYTES) => {
                    match read {
                        Ok(Some((raw, trunc))) => {
                            if trunc {
                                warn!(cap = MAX_LINE_BYTES, "[DesktoppetChannel] oversized line dropped");
                                continue;
                            }
                            let line = String::from_utf8_lossy(&raw).into_owned();
                            Self::handle_line(ctx, line.trim());
                        }
                        Ok(None) => {
                            info!("[DesktoppetChannel] desktop pet disconnected");
                            break;
                        }
                        Err(e) => {
                            warn!(error = %e, "[DesktoppetChannel] read error");
                            break;
                        }
                    }
                }
            }
        }

        // 摘除写半部（断开/取消/端口变更统一出口）
        *ctx.writer.lock() = None;
    }

    /// 单行分派：应答帧兑现 pending_ack；对话输入进总线；其余忽略。
    fn handle_line(ctx: &LoopCtx, trimmed: &str) {
        if trimmed.is_empty() {
            return;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            debug!(data = %trimmed, "[DesktoppetChannel] non-JSON line ignored");
            return;
        };
        // 应答帧（无 event 键）→ 兑现 chat_show 的等待方
        if v.get("event").is_none() {
            if let Some(tx) = ctx.pending_ack.lock().take() {
                let _ = tx.send(v);
            }
            return;
        }
        // 上行：只转发对话窗用户输入（chat_reply 回声不转发 = 回环防线）
        match classify_upstream(trimmed) {
            Some(user_text) => {
                let inbound =
                    InboundMessage::user_ingress("desktoppet", "desktoppet", "main", user_text)
                        .with_session_key(SESSION_KEY.to_string());
                if let Err(e) = ctx.bus_sender.send(inbound) {
                    // 无订阅者（agent loop 未运行）时 broadcast 报错——
                    // 消息无处可去，debug 留痕（对话窗等待回复可见）
                    debug!(error = %e, "[DesktoppetChannel] no bus subscriber, chat dropped");
                }
            }
            None => {
                debug!(data = %trimmed, "[DesktoppetChannel] non-chat event ignored");
            }
        }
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
        let payload = format!("{payload}\n");

        // 写半部快照（Arc 克隆，锁即刻释放；锁不跨 await）
        let writer = self.writer.lock().clone();
        let Some(writer) = writer else {
            return Err(NemesisError::Channel(
                "desktop pet not connected (chat_show lost; the dialog shows offline state)"
                    .to_string(),
            ));
        };

        // 应答槽先占：读线程看到 ok 帧即兑现（单飞行——manager 串行派发）
        let (tx, rx) = tokio::sync::oneshot::channel();
        *self.pending_ack.lock() = Some(tx);

        let write_result = {
            let mut w = writer.lock().await;
            match tokio::time::timeout(timeout, w.write_all(payload.as_bytes())).await {
                Ok(r) => {
                    r.map_err(|e| NemesisError::Channel(format!("desktoppet write error: {e}")))
                }
                Err(_) => Err(NemesisError::Channel(format!(
                    "desktoppet write timed out after {}s",
                    timeout.as_secs()
                ))),
            }
        };

        if let Err(e) = write_result {
            // 写失败 = 连接判死：应答槽回收（防旧槽泄漏）；写半部按
            // ptr_eq 只摘仍属本连接的槽位（防误杀重连窗口内的新连接）
            *self.pending_ack.lock() = None;
            let mut slot = self.writer.lock();
            if slot
                .as_ref()
                .map(|w| Arc::ptr_eq(w, &writer))
                .unwrap_or(false)
            {
                *slot = None;
            }
            return Err(e);
        }

        // 等应答：超时按已投递处理（不重发——重复 chat_show = 对话框
        // 双份回复），warn 留痕。
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(v)) => {
                let ok = v.get("ok").and_then(|o| o.as_bool()).unwrap_or(false);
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
            _ => {
                warn!(
                    timeout_secs = timeout.as_secs(),
                    "[DesktoppetChannel] chat_show ack timeout — treated as delivered (no resend)"
                );
                Ok(())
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
        // 幂等双启守卫（BUG-20261125-019 家族纪律）：重复 start 会 spawn
        // 多个并行连接循环；base running 旗标接线保 manager 状态面真实。
        if self.base.is_running() {
            info!("[DesktoppetChannel] already running, skipping duplicate start");
            return Ok(());
        }
        info!(
            port_file = %self.config.port_file,
            "[DesktoppetChannel] starting desktop pet channel"
        );
        *self.running.write() = true;
        self.base.set_enabled(true);

        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
        *self.cancel_tx.lock() = Some(cancel_tx);
        let ctx = LoopCtx::from_channel(self);
        tokio::spawn(Self::connection_loop(ctx, cancel_rx));

        self.base.set_running(true);
        info!("[DesktoppetChannel] channel started");
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        info!("[DesktoppetChannel] stopping desktop pet channel");
        *self.running.write() = false;
        self.base.set_running(false);
        self.base.set_enabled(false);

        if let Some(tx) = self.cancel_tx.lock().take() {
            let _ = tx.send(());
        }
        *self.writer.lock() = None;
        *self.pending_ack.lock() = None;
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
