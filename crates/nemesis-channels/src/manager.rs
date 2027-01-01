//! Channel manager: lifecycle management and outbound message routing.
//!
//! `ChannelManager` owns all channel instances, provides registration,
//! start/stop lifecycle, and dispatches outbound messages to the correct
//! channel by name. Supports an optional allowed-channels filter and
//! runs a background dispatch loop consuming from an outbound receiver.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use tokio::sync::{RwLock, broadcast, mpsc};
use tracing::{debug, error, info, warn};

use nemesis_types::channel::OutboundMessage;
use nemesis_types::error::{NemesisError, Result};

use crate::base::Channel;
use crate::splitter::{self, SplitLimit};
use nemesis_types::channel::InboundMessage;

// 内部通道清单（原 const 已删，收编）：cli/system/subagent
// 这类内部通道的消息由 agent loop 等子系统静默消费，绝不转发给外部通道
// 适配器。单一真相源在 `nemesis_types::INTERNAL_CHANNELS`，本模块的
// `is_internal_channel` 直接委托它。

/// Manager-level metrics.
#[derive(Debug, Default)]
pub struct ManagerMetrics {
    /// Total outbound messages dispatched.
    pub dispatched: std::sync::atomic::AtomicU64,
    /// Messages dropped because the channel was not found.
    pub dropped_not_found: std::sync::atomic::AtomicU64,
    /// Messages dropped because the channel was filtered out.
    pub dropped_filtered: std::sync::atomic::AtomicU64,
    /// Messages dropped because they targeted an internal channel.
    pub dropped_internal: std::sync::atomic::AtomicU64,
    /// Messages that failed to send.
    pub send_errors: std::sync::atomic::AtomicU64,
    /// Messages left in the queue when the shutdown flush hit its deadline
    /// (BUG-20261119-209：诚实下界从 trace-only 日志升级为可编程面——
    /// 余额在 runtime 硬砍前真实计数，消费方可查询/测试可断言)。
    pub dropped_flush_deadline: std::sync::atomic::AtomicU64,
    /// B60 档 1：入箱数（首发失败且非永久错误）。
    pub outbox_enqueued: std::sync::atomic::AtomicU64,
    /// B60 档 1：续投成功数（首发之后的投递成功）。
    pub outbox_retry_delivered: std::sync::atomic::AtomicU64,
    /// B60 档 1：续投次数耗尽弃投数（诚实下界）。
    pub outbox_dropped_exhausted: std::sync::atomic::AtomicU64,
    /// B60 档 1：箱内 TTL 过期弃投数（诚实下界）。
    pub outbox_dropped_expired: std::sync::atomic::AtomicU64,
    /// B60 档 1：箱满丢新数（队列容量保险丝触发；诚实下界）。
    pub outbox_dropped_full: std::sync::atomic::AtomicU64,
    /// B60 档 1：停机后才到达的入箱被拒数（重投环已退出；诚实留痕）。
    pub outbox_dropped_shutdown: std::sync::atomic::AtomicU64,
}

/// Shutdown flush 冲刷窗口（秒）。**契约：必须 < main.rs 的
/// `shutdown_timeout(5s)`**（gateway 残余任务 shielding，真相源
/// nemesisbot/src/main.rs）。BUG-20261119-209：旧值 10s 的实际可用窗口
/// 由「teardown 尾巴（快机 ≈0s）+ 5s shielding」隐式拼出 ≈5-6s——
/// deadline 分支不可达，runtime 硬砍时任务被 drop（不是再 poll），队列
/// 余额无声蒸发且零痕迹，恰好复现本 flush 注释宣称消灭的「无声蒸发」。
/// 4s 保证 deadline 分支在任何机器上都跑在硬砍之前，余额走
/// `dropped_flush_deadline` 诚实计数（契约由测试钉死）。
pub const SHUTDOWN_FLUSH_SECS: u64 = 4;

// ---------------------------------------------------------------------------
// B60 出站续投（档 1，2026-12-27）：内存重投队列
// ---------------------------------------------------------------------------
//
// 旧行为：主派发环 send 失败 = warn 即丢（276 臂）——网络/API 瞬时抖动
// 期间投递义务直接蒸发。档 1 = 失败入内存续投箱，后台任务按
// per-(channel, chat_id) 退避重投：**箱内**同键 FIFO 头阻塞（失败头
// 重投期间同键晚入箱的消息不越位），跨键互不拖累。**保序范围仅限箱内**
// ——同会话在失败消息退避期间到达的新消息走主环直发、不排队，可能先于
// 箱内失败消息送达（已知边界：严格保序要拿健康回复去等失败头的退避，
// 最长拖住约一个梯子末档）。
// **与项 C 持久化重试箱的分工**（2026-12-28）：集群续行最终回复带
// `meta.task_id`、交付义务 pending 时，通知钩子把它收进 tasks.db 的
// `notify_outbox` 并声明接管（[`NotifyHookFn`] 返回 true）——本箱不入、
// 不回插。同一义务双箱并存时，单次投递慢失败（连接超时类）形态下两箱
// 会并发重投同一条消息（用户收到两条相同的最终回复）；本箱只兜钩子
// 不接的消息（无 task_id 的普通回复、义务非 pending、tasks.db 未接线）。
// **at-least-once 语义诚实声明**：重投发生在进程存活期内；gateway 重启
// 箱内存即丢（跨停机持久化是档 2，未做）。镜像消息不重投（sync_via 已
// 盖章不二次扩散）；通道缺席是永久配置错误不入箱（重投无意义）。

/// 续投箱队列容量保险丝（不占 config 面——防失控增长的内部安全阀；
/// 溢出丢**新到**消息并计数，箱内存量保序不破坏）。
pub(crate) const OUTBOX_QUEUE_CAP: usize = 1000;

/// 续投环单次睡眠上限（秒）。箱空 = 空闲轮询节拍（TTL 扫描的兜底节拍）；
/// 箱非空 = 环在「各键队首最近到期时刻」之上再封顶的睡眠上界——睡满队首
/// 退避的整个窗口里新入箱条目没有唤醒源（别的键新失败消息的首次重投会被
/// 拖到队首退避到期，毒消息场景最长约一个梯子末档），封顶后新条目最迟
/// 一个节拍内被看到；条目自身的到期时刻不受影响（最后一睡 = 精确剩余）。
pub(crate) const OUTBOX_IDLE_POLL_SECS: u64 = 5;

/// 退避档位上界（秒）。config 的 backoff_ladder_secs 是无界 u64，两个
/// 消费点（outbox_enqueue 首次等待 / outbox_tick 失败回插）都是裸
/// `Instant + Duration`，超出 std Instant 表示域按契约 panic
/// （BUG-20261228-098）——钳 24h 只防荒谬值，正常配置逐字节不变。
pub(crate) const OUTBOX_BACKOFF_MAX_SECS: u64 = 86_400;

/// 续投策略（B60 档 1）。config 面 `channels.outbox`（nemesis-config
/// OutboxRetryConfig）在 gateway 装配时经 `set_outbox_policy` 接线；
/// 缺省 = 全部字段 Default。
#[derive(Debug, Clone, PartialEq)]
pub struct OutboxPolicy {
    /// 总闸（false = 之后新失败的出站消息不入箱直接丢，即 2026-12-27
    /// 前行为；已在箱中的存量不受影响，照常投到耗尽/过期——重投环不
    /// 检查本闸。config 改动需重启 gateway 生效，无热重载）。
    pub enabled: bool,
    /// 单条消息最大续投次数（不含首发；0 = 不续投，等效关闸）。
    pub max_attempts: u32,
    /// 单条消息在箱内最长存活秒数（0 = 不限时——次数上限仍兜底）。
    pub ttl_secs: u64,
    /// 续投退避梯子（秒）：逐档消费、末档封顶；空表回退默认梯子。
    /// 每档实际等待钳 [1, 24h]（effective_ladder 单点裁决；0 档会烧成
    /// 忙轮询、荒谬大档撞裸 `Instant + Duration` 溢出 panic）。
    pub backoff_ladder_secs: Vec<u64>,
}

impl Default for OutboxPolicy {
    fn default() -> Self {
        Self {
            enabled: true,
            max_attempts: 5,
            ttl_secs: 600,
            backoff_ladder_secs: vec![10, 30, 60, 120, 300],
        }
    }
}

impl OutboxPolicy {
    /// 生效退避梯子（空表回退默认梯子 + 每档钳 [1, 24h] 的单一裁决点）。
    /// 上界见 OUTBOX_BACKOFF_MAX_SECS（BUG-20261228-098）；下界防 0 档
    /// 忙轮询，钳制后消费点 `.max(1)` 为冗余防线（保留不删）。
    fn effective_ladder(&self) -> Vec<u64> {
        let base = if self.backoff_ladder_secs.is_empty() {
            OutboxPolicy::default().backoff_ladder_secs
        } else {
            self.backoff_ladder_secs.clone()
        };
        base.into_iter()
            .map(|v| v.clamp(1, OUTBOX_BACKOFF_MAX_SECS))
            .collect()
    }
}

/// 续投箱条目。
#[derive(Debug, Clone)]
struct OutboxEntry {
    msg: OutboundMessage,
    /// 保序键 = (channel, chat_id)：**箱内**同键 FIFO 头阻塞（范围边界
    /// 见模块头注释块）。
    key: (String, String),
    /// 已续投次数（0 = 尚未重投过）。
    attempts: u32,
    enqueued_at: tokio::time::Instant,
    /// 最早可重投时刻（退避梯子推进；tokio 时钟——start_paused 测试同源）。
    next_eligible_at: tokio::time::Instant,
}

/// 通道缺席判别（永久错误不入箱的单一裁决点）。文案锚定
/// `dispatch_outbound` 的 None 臂构造点——两处必须同步。
fn is_channel_missing_error(e: &NemesisError) -> bool {
    matches!(
        e,
        NemesisError::Channel(s) if s.contains("not found for outbound message")
    )
}

/// Channel status information for reporting.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ChannelStatus {
    /// Whether the channel is enabled.
    pub enabled: bool,
    /// Whether the channel is currently running.
    pub running: bool,
}

/// Configuration for channel sync relationships.
///
/// Maps a source channel name to a list of target channel names that should
/// receive synced copies of messages. Mirrors Go's per-channel `SyncTo` config.
#[derive(Debug, Clone, Default)]
pub struct ChannelSyncConfig {
    /// Source channel name -> list of target channel names.
    pub targets: HashMap<String, Vec<String>>,
}

/// 通知记账钩子签名（项 C）：消息 + 本次投递结果
/// （`Result<>` = 本 crate 别名，std Result<, NemesisError>）。
///
/// 返回值 = **重投接管声明**（B60 分工闸，2026-12-28）：`true` 表示钩子
/// 已把本次失败收进自己的（持久化）重试箱、后续重投由钩子一侧负责，
/// `ChannelManager` 的内存续投箱不得再收同一条消息——同一义务双箱并存
/// 时，单次投递慢失败形态下两箱会并发重投（用户收到两条相同的最终
/// 回复）。`false` = 未接管（投递成功 / 无持久化义务 / 入箱失败 / 钩子
/// 未接线），内存箱按自身策略续投。
pub type NotifyHookFn = dyn Fn(&OutboundMessage, &Result<()>) -> bool + Send + Sync;

/// 一次出站投递尝试的结果（[`ChannelManager::dispatch_outbound_with_takeover`]）。
#[derive(Debug)]
pub struct DispatchOutcome {
    /// 投递结果（与 `dispatch_outbound` 的返回值同义）。
    pub result: Result<()>,
    /// 通知钩子声明「本次失败的重投已由钩子一侧接管」（语义见
    /// [`NotifyHookFn`]）。投递成功或钩子未接线恒为 false。
    pub retry_taken_over: bool,
}

/// Manages the lifecycle of all channel instances.
pub struct ChannelManager {
    channels: RwLock<HashMap<String, Arc<dyn Channel>>>,
    /// If set, only messages targeting these channel names are dispatched.
    allowed_channels: Option<Vec<String>>,
    /// Outbound message sender for the dispatch loop.
    outbound_tx: mpsc::Sender<OutboundMessage>,
    /// Outbound message receiver (taken by the dispatch loop).
    outbound_rx: parking_lot::Mutex<Option<mpsc::Receiver<OutboundMessage>>>,
    /// Aggregate metrics.
    metrics: Arc<ManagerMetrics>,
    /// Sync targets: source channel name -> list of target channel names.
    /// Populated by `setup_sync_targets()`. Mirrors Go's sync target logic.
    sync_targets: RwLock<HashMap<String, Vec<String>>>,
    /// Whether the dispatch loop has been started.
    /// Used by `start_all()` to auto-start the dispatch loop if not yet started.
    dispatch_started: std::sync::atomic::AtomicBool,
    /// Shutdown flag for the dispatch loop.
    /// When set, the dispatch loop exits even if cloned senders are still alive.
    shutdown: std::sync::atomic::AtomicBool,
    /// 通知记账钩子（项 C）：每次**真实投递尝试**后回调（send 返回，或
    /// 通道未找到的失败）。allowed-channels 过滤的 drop 不是投递，不回调
    /// ——过滤是配置语义，不能替任务造「通道收下了」的 claim。None =
    /// 未接线（测试/非 gateway 形态），行为与历史一致。返回值 = 重投
    /// 接管声明（见 [`NotifyHookFn`]）。
    notify_hook: parking_lot::Mutex<Option<std::sync::Arc<NotifyHookFn>>>,
    /// B60 档 1：出站续投箱（内存 FIFO；见模块 OutboxEntry 注释块）。
    outbox: parking_lot::Mutex<VecDeque<OutboxEntry>>,
    /// B60 档 1：续投策略（gateway 装配经 set_outbox_policy 接线）。
    outbox_policy: parking_lot::Mutex<OutboxPolicy>,
    /// B73 通用分段：每通道限长覆盖表（gateway 装配经 set_split_limits
    /// 接线；缺省空表 = 只用 splitter 默认表）。豁免通道（自带分段 6 +
    /// rpc）在 effective_split_limit 结构性短路，覆盖配置对它们无效。
    split_limits: parking_lot::RwLock<HashMap<String, SplitLimit>>,
}

impl ChannelManager {
    /// Creates a new, empty `ChannelManager` with an internal outbound queue.
    pub fn new() -> Self {
        let (tx, rx) = mpsc::channel::<OutboundMessage>(256);
        Self {
            channels: RwLock::new(HashMap::new()),
            allowed_channels: None,
            outbound_tx: tx,
            outbound_rx: parking_lot::Mutex::new(Some(rx)),
            metrics: Arc::new(ManagerMetrics::default()),
            sync_targets: RwLock::new(HashMap::new()),
            dispatch_started: std::sync::atomic::AtomicBool::new(false),
            shutdown: std::sync::atomic::AtomicBool::new(false),
            notify_hook: parking_lot::Mutex::new(None),
            outbox: parking_lot::Mutex::new(VecDeque::new()),
            outbox_policy: parking_lot::Mutex::new(OutboxPolicy::default()),
            split_limits: parking_lot::RwLock::new(HashMap::new()),
        }
    }

    /// Creates a manager with an allowed-channels filter.
    pub fn with_allowed_channels(allowed: Vec<String>) -> Self {
        let mut mgr = Self::new();
        mgr.allowed_channels = if allowed.is_empty() {
            None
        } else {
            Some(allowed)
        };
        mgr
    }

    /// Returns a clone of the outbound sender for publishing messages.
    pub fn outbound_sender(&self) -> mpsc::Sender<OutboundMessage> {
        self.outbound_tx.clone()
    }

    /// 接线通知记账钩子（项 C；gateway 装配时调用一次）。
    pub fn set_notify_hook(&self, hook: std::sync::Arc<NotifyHookFn>) {
        *self.notify_hook.lock() = Some(hook);
    }

    /// 触发通知钩子（投递结果记账）。返回钩子的重投接管声明；未接线
    /// 恒 false。先取 Arc 副本再调——钩子体内有阻塞 IO（tasks.db 写），
    /// 不在持锁状态下执行。
    fn fire_notify_hook(&self, msg: &OutboundMessage, result: &Result<()>) -> bool {
        let hook = self.notify_hook.lock().clone();
        match hook {
            Some(hook) => hook(msg, result),
            None => false,
        }
    }

    /// Spawns a background task that reads from the outbound receiver
    /// and dispatches messages to the appropriate channel.
    /// Must be called exactly once after registration and before start.
    pub fn start_dispatch_loop(self: &Arc<Self>) -> Result<()> {
        let rx =
            self.outbound_rx.lock().take().ok_or_else(|| {
                NemesisError::Channel("dispatch loop already started".to_string())
            })?;

        self.dispatch_started
            .store(true, std::sync::atomic::Ordering::Release);

        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            mgr.dispatch_loop(rx).await;
        });

        // B60 档 1：出站续投环（与主派发环同生命周期；stop_all 置位后
        // 出环并对余额做诚实计数）。
        let outbox_mgr = Arc::clone(self);
        tokio::spawn(async move {
            outbox_mgr.outbox_retry_loop().await;
        });

        info!("[ChannelManager] channel manager dispatch loop started");
        Ok(())
    }

    /// Internal dispatch loop running as a background task.
    ///
    /// Continuously reads outbound messages from the receiver and dispatches
    /// each one to the appropriate channel. Skips internal channels and
    /// channels not in the allowed list. The loop exits when the sender
    /// is dropped (all clones go out of scope) **or** when the shutdown
    /// flag is set (explicit `stop_all()` call). On the shutdown-flag
    /// path the loop first performs a bounded flush of the queued backlog
    /// (deadline = `SHUTDOWN_FLUSH_SECS`; BUG-20261119-209 contract: must
    /// stay below main.rs's `shutdown_timeout` (5s) so the deadline branch
    /// runs before the runtime hard-cut) before exiting, so replies of
    /// turns that completed during the shutdown drain are delivered
    /// instead of being dropped with the receiver; anything left after the
    /// deadline is counted into `ManagerMetrics::dropped_flush_deadline`
    /// and logged at warn level (honest lower bound, not silence). Messages
    /// arriving after the flush ends are not chased (W4C invariant, pinned
    /// by test) — the outbound bridge leaves a trace for each of them.
    async fn dispatch_loop(&self, mut rx: mpsc::Receiver<OutboundMessage>) {
        info!("[ChannelManager] outbound dispatcher started");
        loop {
            // Check shutdown flag before each recv, so stop_all() can break
            // the loop even if cloned senders are still alive.
            if self.shutdown.load(std::sync::atomic::Ordering::Acquire) {
                // 停机不再静默丢弃队列积压。旧形态旗标置位即
                // break，rx 随任务退出 drop，mpsc 缓冲内已派发 turn 的最终回复
                // 无声蒸发——停机 drain等的就是这些 turn 完
                // 成，最后一跳丢弃把 drain 的目的打折；且零痕迹违背
                // 确立的「丢失必须留痕」不变量。现 bounded
                // 冲刷：队列清空或截止先到为止，截止后余额 warn 计数（诚实下
                // 界——此后新推入不追；出站桥对收摊后的迟到消息留痕，见
                // web_init spawn_bus_outbound_bridge）。窗口常量 = 模块级
                // SHUTDOWN_FLUSH_SECS（BUG-20261119-209 契约：<
                // main.rs shutdown_timeout(5s)，保证 deadline 分支跑在
                // runtime 硬砍之前）。
                let deadline =
                    std::time::Instant::now() + std::time::Duration::from_secs(SHUTDOWN_FLUSH_SECS);
                let mut flushed = 0usize;
                while std::time::Instant::now() < deadline {
                    match rx.try_recv() {
                        Ok(msg) => {
                            // 镜像主循环：内部通道静默跳过并记账。
                            if is_internal_channel(&msg.channel) {
                                self.metrics
                                    .dropped_internal
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                continue;
                            }
                            if let Err(e) = self.dispatch_outbound(msg).await {
                                warn!(error = %e, "[ChannelManager] shutdown flush failed to send outbound message");
                            }
                            flushed += 1;
                        }
                        Err(mpsc::error::TryRecvError::Empty)
                        | Err(mpsc::error::TryRecvError::Disconnected) => break,
                    }
                }
                // 截止后余额一次性清点（此后 bridge 等存活发送方的新推入不再追）。
                // BUG-20261119-209：余额计数从 trace-only 升级为
                // dropped_flush_deadline 计数器（日志 + metrics 双面）。
                let mut dropped = 0usize;
                while let Ok(_msg) = rx.try_recv() {
                    dropped += 1;
                }
                if dropped > 0 {
                    self.metrics
                        .dropped_flush_deadline
                        .fetch_add(dropped as u64, std::sync::atomic::Ordering::Relaxed);
                    warn!(
                        flushed,
                        dropped,
                        "[ChannelManager] shutdown flush deadline hit: {} queued message(s) flushed, {} dropped (trace-only)",
                        flushed,
                        dropped
                    );
                } else {
                    info!(
                        flushed,
                        "[ChannelManager] dispatch loop shutting down (shutdown flag set; flushed {} queued message(s))",
                        flushed
                    );
                }
                break;
            }

            match rx.recv().await {
                Some(msg) => {
                    // Skip internal channels silently
                    if is_internal_channel(&msg.channel) {
                        debug!(
                            channel = %msg.channel,
                            chat_id = %msg.chat_id,
                            "[ChannelManager] skipping internal channel"
                        );
                        self.metrics
                            .dropped_internal
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        continue;
                    }

                    debug!(
                        channel = %msg.channel,
                        chat_id = %msg.chat_id,
                        content_len = msg.content.len(),
                        "[ChannelManager] received outbound message from bus"
                    );

                    // B73 通用分段：内容超限的通道（splitter 默认表或
                    // split_limits 覆盖表）先切段再逐段顺序投递（首段失败
                    // 即停、失败段+余段按序入箱）；单段（无生效限长/未超
                    // 限/豁免通道）走下方原路径零改动。
                    if let Some(segments) = self.split_for_dispatch(&msg) {
                        self.dispatch_segmented(&msg, &segments).await;
                        continue;
                    }

                    // B60 档 1：瞬时投递失败入续投箱（退避重投）。仅续投
                    // 启用时为失败重投预留副本——代价 = 启用时每条出站一次
                    // OutboundMessage clone（聊天回复体量可接受，成功路径
                    // 副本即弃）；通道缺席是永久配置错误不入箱
                    // （outbox_enqueue 前判别）。停机冲刷窗口的失败不入箱
                    // （outbox_wants 看 shutdown 旗标做前置判别；终局闸在
                    // outbox_enqueue 箱锁内复查——重投环已停，入箱 = 死信
                    // 蒸发违背「丢失必须留痕」，BUG-20261228-094）。
                    // 通知钩子声明接管（项 C 持久化箱已收下这条消息）时
                    // 同样不入箱——同一义务只许在一个箱里。
                    let retry_copy = self.outbox_wants(&msg).then(|| msg.clone());
                    let outcome = self.dispatch_outbound_with_takeover(msg).await;
                    if let Err(e) = outcome.result {
                        warn!(error = %e, "[ChannelManager] dispatch loop failed to send outbound message");
                        if outcome.retry_taken_over {
                            info!(
                                error = %e,
                                "[ChannelManager] outbound failure taken over by durable retry box (not enqueued in-memory)"
                            );
                        } else if let Some(copy) =
                            retry_copy.filter(|_| !is_channel_missing_error(&e))
                        {
                            self.outbox_enqueue(copy);
                        }
                    }
                }
                None => {
                    info!("[ChannelManager] dispatch loop shutting down (channel closed)");
                    break;
                }
            }
        }
    }

    /// Returns a reference to the manager metrics.
    pub fn metrics(&self) -> &ManagerMetrics {
        &self.metrics
    }

    /// Registers a channel. If a channel with the same name already exists,
    /// it is replaced and an error is returned.
    pub async fn register(&self, channel: Arc<dyn Channel>) -> Result<()> {
        let name = channel.name().to_string();
        let mut map = self.channels.write().await;
        if map.contains_key(&name) {
            return Err(NemesisError::Channel(format!(
                "channel '{}' already registered",
                name
            )));
        }
        info!(name = %name, "[ChannelManager] registered channel");
        map.insert(name, channel);
        Ok(())
    }

    /// Registers a channel, replacing any existing one with the same name.
    pub async fn register_or_replace(&self, channel: Arc<dyn Channel>) {
        let name = channel.name().to_string();
        let existed = {
            let mut map = self.channels.write().await;
            let existed = map.contains_key(&name);
            map.insert(name.clone(), channel);
            existed
        };
        if existed {
            warn!(name = %name, "[ChannelManager] replaced existing channel registration");
        } else {
            info!(name = %name, "[ChannelManager] registered channel");
        }
    }

    /// Unregisters a channel by name.
    pub async fn unregister(&self, name: &str) -> bool {
        let mut map = self.channels.write().await;
        map.remove(name).is_some()
    }

    /// Starts all registered channels.
    ///
    /// Iterates through all registered channels and calls `start()` on each.
    /// If any channel fails to start, logs the error but continues starting
    /// the remaining channels. This matches Go's behavior where a single
    /// channel failure does not prevent others from starting.
    ///
    /// Also automatically starts the dispatch loop if it hasn't been started
    /// yet. This mirrors Go's behavior where the dispatch loop is started
    /// inside `StartAll()` rather than requiring a separate call.
    pub async fn start_all(self: &Arc<Self>) -> Result<()> {
        // Auto-start dispatch loop if not yet started.
        // In Go, StartAll() starts the dispatch goroutine internally.
        if !self
            .dispatch_started
            .load(std::sync::atomic::Ordering::Acquire)
        {
            self.start_dispatch_loop()?;
        }

        let map = self.channels.read().await;
        if map.is_empty() {
            warn!("[ChannelManager] no channels to start");
            return Ok(());
        }

        info!("[ChannelManager] starting all channels");

        let mut started_count = 0u32;
        for (name, ch) in map.iter() {
            // BUG-20261110-037：已运行通道跳过——start_all 被重复调用时，
            // 无守卫的 start() 会让新旧 poll 循环并存、各自拉同一批上游
            // 事件（消息重复处理）。旗标只对维护 set_running 的通道为真
            // （telegram 037 已接线；未维护者恒 false → 不跳过，行为同旧），
            // 守卫方向安全：只跳过确证在跑的。
            if ch.is_running() {
                info!(name = %name, "[ChannelManager] channel already running, skipping");
                continue;
            }
            info!(name = %name, "[ChannelManager] starting channel");
            if let Err(e) = ch.start().await {
                error!(name = %name, error = %e, "[ChannelManager] failed to start channel");
                // Continue starting remaining channels
            } else {
                started_count += 1;
                info!(name = %name, "[ChannelManager] started channel");
            }
        }

        info!(
            "[ChannelManager] All channels started, count={}",
            started_count
        );
        Ok(())
    }

    /// Returns whether any registered channel reports itself running.
    ///
    /// 可观测性查询（BUG-20261119-194 回归锁消费面）：gateway 装配纪律是
    /// 「agent 订阅 bus inbound 之后才 start_all」——init_web 返回时刻
    /// 必须没有任何通道在跑。只统计维护 running 旗标的通道（BaseChannel
    /// 系；未维护者恒 false，与 `start_all` 的 037 守卫同口径）。
    pub async fn any_channel_running(&self) -> bool {
        let map = self.channels.read().await;
        map.values().any(|ch| ch.is_running())
    }

    /// Stops all registered channels.
    ///
    /// Iterates through all registered channels and calls `stop()` on each.
    /// Errors are logged but do not prevent stopping remaining channels.
    /// Also sets the shutdown flag so the dispatch loop exits even if
    /// cloned senders are still alive. The dispatch loop responds by
    /// flushing its queued backlog within a bounded deadline before exit
    /// — `stop_all()` itself does not wait for the
    /// flush; it runs concurrently in the dispatch task.
    pub async fn stop_all(&self) -> Result<()> {
        // Set shutdown flag so dispatch loop exits.
        // In Go, cancelling the context stops the dispatch goroutine.
        // In Rust, cloned senders keep the mpsc channel alive, so we
        // need an explicit signal.
        self.shutdown
            .store(true, std::sync::atomic::Ordering::Release);

        let map = self.channels.read().await;

        info!("[ChannelManager] stopping all channels");

        for (name, ch) in map.iter() {
            debug!(name = %name, "[ChannelManager] stopping channel");
            if let Err(e) = ch.stop().await {
                error!(name = %name, error = %e, "[ChannelManager] failed to stop channel");
                // Continue stopping remaining channels even on error.
            }
            info!(name = %name, "[ChannelManager] stopped channel");
        }

        info!("[ChannelManager] All channels stopped");
        Ok(())
    }

    /// Returns a reference to a channel by name, if registered.
    pub async fn get(&self, name: &str) -> Option<Arc<dyn Channel>> {
        let map = self.channels.read().await;
        map.get(name).cloned()
    }

    /// Dispatches an outbound message to the correct channel based on `msg.channel`.
    ///
    /// If `allowed_channels` is set, messages targeting non-allowed channels
    /// are silently dropped. Looks up the channel by name and calls `send`.
    /// Returns an error if the channel is not found or the send fails.
    pub async fn dispatch_outbound(&self, msg: OutboundMessage) -> Result<()> {
        self.dispatch_outbound_with_takeover(msg).await.result
    }

    /// [`Self::dispatch_outbound`] 的完整形态：投递结果之外附带通知钩子的
    /// **重投接管声明**（`retry_taken_over`，语义见 [`NotifyHookFn`]）。
    /// 失败后要决定「这条消息进不进内存续投箱」的调用方（主派发环失败臂、
    /// 续投环重投失败臂）必须走本方法——只看 `Err` 就入箱，会把钩子已收进
    /// 持久化箱的消息再收一份。
    pub async fn dispatch_outbound_with_takeover(&self, msg: OutboundMessage) -> DispatchOutcome {
        let channel_name = msg.channel.clone();

        // Apply allowed-channels filter
        if let Some(ref allowed) = self.allowed_channels
            && !allowed.contains(&channel_name)
        {
            self.metrics
                .dropped_filtered
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            debug!(
                channel = %channel_name,
                "[ChannelManager] dropping outbound message: channel not in allowed list"
            );
            return DispatchOutcome {
                result: Ok(()),
                retry_taken_over: false,
            };
        }

        let map = self.channels.read().await;
        match map.get(&channel_name) {
            Some(ch) => {
                debug!(channel = %channel_name, chat_id = %msg.chat_id, "[ChannelManager] dispatching outbound message");
                self.metrics
                    .dispatched
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                // BUG-20261112-118：出站镜像集中触发（单一扇出点）。此前
                // 依赖各通道 send() 末尾自行调 sync_outbound——但 Channel
                // trait 的 add_sync_target 默认是 Ok(()) 存根（24 通道仅
                // 6 个 override），setup_sync_targets 经 trait 调用在惰性
                // 通道上无效：manager 层 sync_targets 表即使配好，通道级
                // map 恒空 → send 侧无扩散 → sync_to 配置静默断线。现改
                // 为 manager 在投递成功后按本表扇出，不依赖通道 override。
                // 回环防护：镜像消息（sync_via 已盖章）不再二次扩散。
                let mirrors: Vec<(String, Arc<dyn Channel>)> = if msg.meta.sync_via.is_none() {
                    self.sync_targets
                        .read()
                        .await
                        .get(&channel_name)
                        .map(|names| {
                            names
                                .iter()
                                .filter_map(|t| map.get(t).map(|c| (t.clone(), Arc::clone(c))))
                                .collect()
                        })
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                // send 按值收消息：仅在确有镜像义务时预拷贝 content
                //（无 sync 配置的热路径零拷贝）。
                let mirror_content = (!mirrors.is_empty()).then(|| msg.content.clone());
                // 项 C：钩子接线时发消息副本、留原值投递后记账（send 按
                // 值收消息）；未接线形态零拷贝零回调，与历史行为一致。
                // send 走 panic 隔离包裹（见 base::send_panic_isolated）：
                // 单任务串行派发环不容任一通道 future 的 panic 炸环。
                let hook_wired = self.notify_hook.lock().is_some();
                let (result, retry_taken_over) = if hook_wired {
                    let r = crate::base::send_panic_isolated(
                        &channel_name,
                        Arc::clone(ch),
                        msg.clone(),
                    )
                    .await;
                    // 真实投递尝试完成，记账（成功 → 通道接受；失败 → 入
                    // 重试箱，钩子收下时声明接管）。钩子内部 swallow 自身
                    // 错误——记账故障不改变投递语义。
                    let taken_over = self.fire_notify_hook(&msg, &r);
                    (r, taken_over)
                } else {
                    (
                        crate::base::send_panic_isolated(&channel_name, Arc::clone(ch), msg).await,
                        false,
                    )
                };
                match result {
                    Ok(()) => {
                        if let Some(content) = mirror_content.as_deref() {
                            for (target_name, target_ch) in mirrors {
                                crate::base::send_sync_mirror(
                                    &channel_name,
                                    &target_name,
                                    target_ch,
                                    content,
                                )
                                .await;
                            }
                        }
                        DispatchOutcome {
                            result: Ok(()),
                            retry_taken_over: false,
                        }
                    }
                    Err(e) => {
                        error!(
                            "[ChannelManager] Failed to dispatch outbound message to {}: {}",
                            channel_name, e
                        );
                        self.metrics
                            .send_errors
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        DispatchOutcome {
                            result: Err(e),
                            retry_taken_over,
                        }
                    }
                }
            }
            None => {
                self.metrics
                    .dropped_not_found
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                warn!(
                    "[ChannelManager] No channel found for outbound message, target={}",
                    channel_name
                );
                let err = NemesisError::Channel(format!(
                    "channel '{}' not found for outbound message",
                    channel_name
                ));
                // 项 C：通道缺席也是投递失败（义务不该因通道未注册而蒸发）。
                let retry_taken_over = self.fire_notify_hook(&msg, &Err(err));
                DispatchOutcome {
                    result: Err(NemesisError::Channel(format!(
                        "channel '{}' not found for outbound message",
                        channel_name
                    ))),
                    retry_taken_over,
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // B73 通用出站分段：接线 / 生效限长裁决 / 多段顺序投递
    // -----------------------------------------------------------------------

    /// 接线每通道限长覆盖表（gateway 装配时调用一次；缺省空表）。非法
    /// 条目（unit 未识别 / max=0 / 豁免通道）在装配点响亮跳过，本方法
    /// 不重复校验（装配点把关入口语义，派发点把关生效语义）。
    pub fn set_split_limits(&self, limits: HashMap<String, SplitLimit>) {
        *self.split_limits.write() = limits;
    }

    /// 本通道的生效限长：覆盖表优先，缺省查 splitter 内置默认表；豁免
    /// 通道（自带分段 6 + rpc）结构性 None——覆盖配置对它们无效。
    fn effective_split_limit(&self, channel_name: &str) -> Option<SplitLimit> {
        if splitter::split_exempt(channel_name) {
            return None;
        }
        let map = self.split_limits.read();
        if let Some(l) = map.get(channel_name) {
            return Some(*l);
        }
        splitter::default_split_limit(channel_name)
    }

    /// 派发前分段（主派发环专用）。Some(段表) = 内容超限需多段投递；
    /// None = 单段走原路径零改动（无多余内容拷贝）。
    ///
    /// 消息级豁免：携带 `meta.task_id` 的交付义务消息不分段（BUG-20270102-006：
    /// 义务记账按 task_id 单行 UPSERT，分段会让同义务各段互相覆盖重投义务、
    /// 且首段成功即部分验收——结构性单段语义，同 rpc 豁免族；细节见
    /// docs/BUG_FIX）。
    fn split_for_dispatch(&self, msg: &OutboundMessage) -> Option<Vec<String>> {
        if msg.meta.task_id.is_some() {
            return None;
        }
        let limit = self.effective_split_limit(&msg.channel)?;
        let segments = splitter::split_message(&msg.content, &limit);
        if segments.len() <= 1 {
            return None;
        }
        info!(
            channel = %msg.channel,
            chat_id = %msg.chat_id,
            segments = segments.len(),
            max = limit.max,
            unit = limit.unit.as_str(),
            "[ChannelManager] outbound message split into segments"
        );
        Some(segments)
    }

    /// B73：多段顺序投递。失败即停（后续段不往平台送）；失败段+余下
    /// 未投段按序入续投箱（同键 FIFO 保序——恢复后按原顺序补投，
    /// 收件方看到的段序与首发一致）。每段独立走完整派发路径（allowed
    /// 过滤 / mirror 扇出 / 通知钩子记账 / panic 隔离照常）。通道缺席
    /// （永久配置错误）时不入内存箱：余段继续走派发路径、逐段过通知
    /// 钩子——持久化箱收下完整的未投义务（不补投到半截）。派发中途
    /// 停机（stop_all 落在段间）：已受理消息的余段照常尝试投递
    /// （best-effort，与停机冲刷同语义）；失败落地后余段交入箱漏斗，
    /// 由停机终局闸拒收并逐段计数（丢失必须留痕）。
    ///
    /// 已知边界（诚实声明）：①镜像扇出按段进行——源通道启用分段时，
    /// sync 目标收到分段的 N 条消息（此前收整条）；②通知钩子按段记账
    /// N 条；③失败段被钩子接管（持久化箱）时余段仍入内存箱——跨箱
    /// 段序 best-effort（与既有双箱并存语义一致，投递义务优先）；④
    /// 停机冲刷窗口不经本方法（dispatch_outbound 直发不分段，best-effort
    /// 语义不变）。
    async fn dispatch_segmented(&self, msg: &OutboundMessage, segments: &[String]) {
        let total = segments.len();
        for (idx, seg) in segments.iter().enumerate() {
            let seg_msg = OutboundMessage {
                content: seg.clone(),
                ..msg.clone()
            };
            let outcome = self.dispatch_outbound_with_takeover(seg_msg).await;
            if let Err(e) = outcome.result {
                // 通道缺席 = 永久配置错误：内存箱拒收（与单段路径同闸——
                // 全段重投必然再失败，白烧续投阶梯）。余下未投段**不提前
                // 返程**，继续走完整派发路径：同通道必然同败于缺席查找
                // （不触达平台），每段照常过通知钩子——持久化箱若接线，
                // 收下的是**完整的未投义务**而非只有失败段的半截消息
                // （复查修复的复查：首版 `return` 让余段从两个箱里同时
                // 蒸发，通道日后恢复只补投到半截）。
                if is_channel_missing_error(&e) {
                    continue;
                }
                warn!(
                    channel = %msg.channel,
                    chat_id = %msg.chat_id,
                    segment = idx + 1,
                    total,
                    error = %e,
                    "[ChannelManager] segmented dispatch failed, stopping (failed + remaining segments go to outbox in order)"
                );
                if outcome.retry_taken_over {
                    info!(
                        channel = %msg.channel,
                        "[ChannelManager] segmented failure taken over by durable retry box (remaining segments still enqueued in-memory)"
                    );
                }
                // 失败段 + 余下未投段按序交入箱漏斗。逐段只判**策略**资格
                // （outbox_eligible：镜像消息 / 策略关照旧不入箱）；停机
                // 不做前置判别——派发中途停机（stop_all 落在段间）时由
                // outbox_enqueue 箱锁内终局闸拒收并逐段计数留痕，与单段
                // 路径在飞失败同纪律（复查修复：此前走 outbox_wants 的
                // 停机前置判别，余段静默跳过 = 丢失不留痕）。接管时失败
                // 段归持久化箱，内存箱只收未投余段——同一义务只许在一个
                // 箱里（与单段路径注释同纪律）。
                let rest = if outcome.retry_taken_over {
                    &segments[idx + 1..]
                } else {
                    &segments[idx..]
                };
                for rest_seg in rest {
                    let rest_msg = OutboundMessage {
                        content: rest_seg.clone(),
                        ..msg.clone()
                    };
                    if self.outbox_eligible(&rest_msg) {
                        self.outbox_enqueue(rest_msg);
                    }
                }
                return;
            }
        }
    }

    // -----------------------------------------------------------------------
    // B60 出站续投（档 1）：策略接线 / 入箱 / 重投环
    // -----------------------------------------------------------------------

    /// 接线续投策略（gateway 装配时调用一次；缺省 = OutboxPolicy::default()）。
    pub fn set_outbox_policy(&self, policy: OutboxPolicy) {
        *self.outbox_policy.lock() = policy;
    }

    /// 续投箱当前长度（观测面/测试断言）。
    pub fn outbox_len(&self) -> usize {
        self.outbox.lock().len()
    }

    /// 本消息是否具备入箱**策略**资格：非镜像（sync_via 已盖章不二次
    /// 扩散）、续投策略启用且预算 > 0。不含停机判别——停机的终局闸在
    /// [`Self::outbox_enqueue`] 箱锁内（拒收 + 计数 + 告警，丢失必须
    /// 留痕）。
    fn outbox_eligible(&self, msg: &OutboundMessage) -> bool {
        if msg.meta.sync_via.is_some() {
            return false;
        }
        let policy = self.outbox_policy.lock();
        policy.enabled && policy.max_attempts > 0
    }

    /// 主派发环单段路径的**派发前**判别（是否为失败重投预留副本）：
    /// 策略资格 + 未停机（重投环已停的窗口入箱 = 死信蒸发，省一次消息
    /// clone）。派发在飞期间停机翻转由 outbox_enqueue 终局闸兜底。
    fn outbox_wants(&self, msg: &OutboundMessage) -> bool {
        !self.shutdown.load(std::sync::atomic::Ordering::Acquire) && self.outbox_eligible(msg)
    }

    /// 入箱（主派发环失败臂调用；容量保险丝 = 丢**新到**消息并计数，
    /// 箱内存量保序不破坏）。首次可重投时刻 = 首档退避后（刚失败的
    /// 消息立即重试大概率再失败）。停机终局闸在本体箱锁内复查旗标
    /// （BUG-20261228-094：前置判别在派发前、入箱在派发后，stop_all
    /// 落其间即死信蒸发；锁内复查与重投环终局清点互斥，两序皆留痕）。
    fn outbox_enqueue(&self, msg: OutboundMessage) {
        let policy = self.outbox_policy.lock().clone();
        let ladder = policy.effective_ladder();
        let first_wait =
            std::time::Duration::from_secs(ladder.first().copied().unwrap_or(10).max(1));
        let now = tokio::time::Instant::now();
        let channel = msg.channel.clone();
        let chat_id = msg.chat_id.clone();
        let mut q = self.outbox.lock();
        if self.shutdown.load(std::sync::atomic::Ordering::Acquire) {
            drop(q);
            self.metrics
                .outbox_dropped_shutdown
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            warn!(
                channel = %channel,
                chat_id = %chat_id,
                "[ChannelManager] outbound retry enqueue refused after shutdown (retry loop stopped), dropping with honest counter)"
            );
            return;
        }
        if q.len() >= OUTBOX_QUEUE_CAP {
            drop(q);
            self.metrics
                .outbox_dropped_full
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            warn!(
                channel = %channel,
                cap = OUTBOX_QUEUE_CAP,
                "[ChannelManager] outbox full, dropping newest outbound message (honest counter)"
            );
            return;
        }
        q.push_back(OutboxEntry {
            key: (channel.clone(), chat_id.clone()),
            msg,
            attempts: 0,
            enqueued_at: now,
            next_eligible_at: now + first_wait,
        });
        drop(q);
        self.metrics
            .outbox_enqueued
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        info!(
            channel = %channel,
            chat_id = %chat_id,
            "[ChannelManager] outbound message enqueued for retry (outbox)"
        );
    }

    /// 失败条目回插到**同键队首**（保 per-key FIFO：失败头继续阻塞
    /// 重投期间同键新入箱的消息——晚到消息不得越过失败头先投）。
    fn outbox_reinsert(&self, entry: OutboxEntry) {
        let mut q = self.outbox.lock();
        let pos = q.iter().position(|e| e.key == entry.key).unwrap_or(q.len());
        q.insert(pos, entry);
    }

    /// B60 档 1：出站续投环后台任务（start_dispatch_loop spawn）。
    /// stop_all 置位后出环并对余额做诚实计数（内存队列随进程消亡——
    /// 跨停机持久化是档 2，未做）。
    async fn outbox_retry_loop(self: Arc<Self>) {
        info!("[ChannelManager] outbox retry loop started");
        loop {
            if self.shutdown.load(std::sync::atomic::Ordering::Acquire) {
                let leftover = self.outbox.lock().len();
                if leftover > 0 {
                    warn!(
                        leftover,
                        "[ChannelManager] outbox shutdown: {} message(s) left in in-memory queue (gone with process; durable outbox is phase 2)",
                        leftover
                    );
                }
                info!("[ChannelManager] outbox retry loop stopped");
                break;
            }
            let wait = self.outbox_tick().await;
            // 单次睡眠封顶 OUTBOX_IDLE_POLL_SECS：tick 返回的是各键队首的
            // 最近到期时刻，睡满它的窗口里新入箱条目没有唤醒源（毒消息
            // 末档退避期间全箱新条目跟着等，最长约一个梯子末档）。封顶后
            // 新条目最迟一个节拍内被看到；到期时刻不变（最后一睡 = 精确
            // 剩余时长，回归锁 b60_outbox_new_entry_not_delayed_*）。
            let wait = wait.min(std::time::Duration::from_secs(OUTBOX_IDLE_POLL_SECS));
            tokio::time::sleep(wait).await;
        }
    }

    /// 续投单拍：TTL 清扫 → 按 (channel, chat_id) 保序挑出各键队首的
    /// 到期条目重投 → 成功出箱 / 失败回插键队首并推进退避。返回建议
    /// 等待时长（箱内最近到期时刻；箱空 = 空闲轮询节拍）。每次重投走
    /// 完整派发路径（通知钩子逐次记账、成功后镜像扇出照常触发——投递
    /// 义务不因首发失败而缩水）。重投失败时钩子声明接管 = 移交持久化
    /// 重试箱出箱（不回插、不计弃投，见模块头「与项 C 的分工」）。
    async fn outbox_tick(&self) -> std::time::Duration {
        let now = tokio::time::Instant::now();
        let policy = self.outbox_policy.lock().clone();
        let ladder = policy.effective_ladder();

        // ① TTL 清扫（诚实弃投；ttl_secs=0 = 不限时）。
        if policy.ttl_secs > 0 {
            let ttl = std::time::Duration::from_secs(policy.ttl_secs);
            let mut q = self.outbox.lock();
            let mut expired = 0usize;
            q.retain(|e| {
                if now.duration_since(e.enqueued_at) > ttl {
                    expired += 1;
                    return false;
                }
                true
            });
            drop(q);
            if expired > 0 {
                self.metrics
                    .outbox_dropped_expired
                    .fetch_add(expired as u64, std::sync::atomic::Ordering::Relaxed);
                warn!(
                    expired,
                    ttl_secs = policy.ttl_secs,
                    "[ChannelManager] outbox TTL expiry: message(s) abandoned (honest counter)"
                );
            }
        }

        // ② 各键队首且到期的条目出列（同键非队首 / 队首未到期：本拍跳过
        // ——头阻塞即保序语义；跨键互不拖）。
        let candidates: Vec<OutboxEntry> = {
            let mut q = self.outbox.lock();
            let mut seen: std::collections::HashSet<(String, String)> = Default::default();
            let mut cands = Vec::new();
            q.retain(|e| {
                if !seen.insert(e.key.clone()) {
                    return true; // 同键非队首：等队首
                }
                if e.next_eligible_at > now {
                    return true; // 队首但退避未到：键整体本拍阻塞
                }
                cands.push(e.clone());
                false // 出列重投
            });
            cands
        };

        // ③ 逐条重投（串行——与主派发环同构；档 1 不做跨键并发）。
        for cand in &candidates {
            let outcome = self.dispatch_outbound_with_takeover(cand.msg.clone()).await;
            match outcome.result {
                Ok(()) => {
                    self.metrics
                        .outbox_retry_delivered
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    info!(
                        channel = %cand.key.0,
                        chat_id = %cand.key.1,
                        attempts = cand.attempts + 1,
                        "[ChannelManager] outbox retry delivered"
                    );
                }
                Err(e) => {
                    let attempts = cand.attempts + 1;
                    if outcome.retry_taken_over {
                        // 钩子接管：重投义务没终结，只是从内存箱移交持久化
                        // 箱——不回插、不计弃投（不是丢失），也不受本箱
                        // 次数预算约束。
                        info!(
                            channel = %cand.key.0,
                            chat_id = %cand.key.1,
                            attempts,
                            "[ChannelManager] outbox retry failure taken over by durable retry box (entry handed over)"
                        );
                    } else if attempts >= policy.max_attempts {
                        self.metrics
                            .outbox_dropped_exhausted
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        error!(
                            channel = %cand.key.0,
                            chat_id = %cand.key.1,
                            attempts,
                            error = %e,
                            "[ChannelManager] outbox abandoned after retry budget exhausted"
                        );
                        // 不回插 = 出箱（诚实弃投，error! 即终局留痕）。
                    } else {
                        // 梯子按「已续投次数」取档：入箱首次等待已消费
                        // ladder[0]，第 k 次重投失败后等 ladder[k]（超出梯子
                        // 长度取末档）。默认策略的重投时刻 = T+10/+40/
                        // +100/+220/+520。
                        let idx = attempts as usize;
                        let step = ladder[idx.min(ladder.len() - 1)].max(1);
                        let mut updated = cand.clone();
                        updated.attempts = attempts;
                        updated.next_eligible_at =
                            tokio::time::Instant::now() + std::time::Duration::from_secs(step);
                        self.outbox_reinsert(updated);
                        debug!(
                            channel = %cand.key.0,
                            chat_id = %cand.key.1,
                            attempts,
                            backoff_secs = step,
                            "[ChannelManager] outbox retry failed, backoff scheduled"
                        );
                    }
                }
            }
        }

        // ④ 建议等待：各键**队首**的最近到期时刻（零值 = 立即再拍）；
        // 箱空 = 空闲节拍。只算队首：键头阻塞期间，同键非队首条目的
        // next_eligible_at 可以早于队首（先入箱先到期），照进 min 会把
        // 建议等待压成 0 → sleep(0) 热旋转到队首退避到期（最长一个梯子
        // 档，纯烧 CPU 无事可做）。非队首条目永不在本拍投递（② 键头
        // 阻塞），其到期时刻对唤醒时机无意义。
        let now = tokio::time::Instant::now();
        let q = self.outbox.lock();
        let mut seen: std::collections::HashSet<(String, String)> = Default::default();
        let earliest = q
            .iter()
            .filter(|e| seen.insert(e.key.clone()))
            .map(|e| e.next_eligible_at.saturating_duration_since(now))
            .min();
        drop(q);
        earliest.unwrap_or(std::time::Duration::from_secs(OUTBOX_IDLE_POLL_SECS))
    }

    /// Configure sync targets from a `ChannelSyncConfig`.
    ///
    /// Reads the config, validates source/target channels, and calls
    /// `source_channel.add_sync_target(target_name, target_channel)` on each
    /// valid pair to establish the sync relationship at the channel level.
    /// Mirrors Go's `setupSyncTargets()`.
    pub async fn setup_sync_targets(&self, config: &ChannelSyncConfig) {
        info!("[ChannelManager] setting up sync targets");

        let channels = self.channels.read().await;
        let mut targets = HashMap::new();

        for (source_name, target_names) in &config.targets {
            // Skip if the source channel is not registered
            let source_ch = match channels.get(source_name) {
                Some(ch) => Arc::clone(ch),
                None => {
                    warn!(source = %source_name, "[ChannelManager] sync source channel not registered, skipping");
                    continue;
                }
            };

            let mut valid_targets = Vec::new();
            for target_name in target_names {
                // Prevent self-sync
                if target_name == source_name {
                    warn!(channel = %source_name, "[ChannelManager] channel cannot sync to itself, skipping");
                    continue;
                }

                // Check target exists and get reference
                let target_ch = match channels.get(target_name) {
                    Some(ch) => Arc::clone(ch),
                    None => {
                        warn!(source = %source_name, target = %target_name, "[ChannelManager] sync target not found, skipping");
                        continue;
                    }
                };

                // Establish sync relationship on the source channel (matches Go's AddSyncTarget)
                if let Err(e) = source_ch.add_sync_target(target_name, target_ch) {
                    warn!(source = %source_name, target = %target_name, error = %e, "[ChannelManager] failed to add sync target");
                    continue;
                }

                valid_targets.push(target_name.clone());
            }

            if !valid_targets.is_empty() {
                info!(source = %source_name, targets = ?valid_targets, "[ChannelManager] configured sync targets");
                targets.insert(source_name.clone(), valid_targets);
            }
        }

        *self.sync_targets.write().await = targets;
        info!("[ChannelManager] sync targets setup completed");
    }

    /// Get the list of sync target channel names for a given source channel.
    ///
    /// Returns an empty vector if no sync targets are configured for the channel.
    /// Mirrors Go's `getSyncTargets()`.
    pub async fn get_sync_targets(&self, channel_name: &str) -> Vec<String> {
        self.sync_targets
            .read()
            .await
            .get(channel_name)
            .cloned()
            .unwrap_or_default()
    }

    /// Returns the number of registered channels.
    pub async fn channel_count(&self) -> usize {
        self.channels.read().await.len()
    }

    /// Returns the names of all registered channels.
    pub async fn channel_names(&self) -> Vec<String> {
        self.channels.read().await.keys().cloned().collect()
    }

    /// Returns the status of all registered channels (enabled, running).
    pub async fn get_status(&self) -> HashMap<String, ChannelStatus> {
        let map = self.channels.read().await;
        let mut status = HashMap::new();
        for (name, ch) in map.iter() {
            status.insert(
                name.clone(),
                ChannelStatus {
                    enabled: true,
                    running: ch.is_running(),
                },
            );
        }
        status
    }

    /// Sends a message directly to a channel by name, bypassing the dispatch loop.
    ///
    /// This is useful for programmatic message sending where you don't want
    /// to go through the bus. Returns an error if the channel is not found.
    pub async fn send_to_channel(
        &self,
        channel_name: &str,
        chat_id: &str,
        content: &str,
    ) -> Result<()> {
        let map = self.channels.read().await;
        match map.get(channel_name) {
            Some(ch) => {
                let msg = OutboundMessage {
                    channel: channel_name.to_string(),
                    chat_id: chat_id.to_string(),
                    content: content.to_string(),
                    message_type: String::new(),
                    meta: Default::default(),
                };
                ch.send(msg).await
            }
            None => Err(NemesisError::Channel(format!(
                "channel '{}' not found",
                channel_name
            ))),
        }
    }
}

/// Configuration for initializing channels from a config source.
///
/// Mirrors Go's `config.Channels` structure. Each field holds the channel-specific
/// configuration plus an `enabled` flag. The `init_channels` method reads this
/// config and creates/registers the appropriate channel instances.
///
/// Channel-specific configs use `Option` so that only the enabled channels
/// need to have their fields populated.
#[derive(Clone, Default)]
pub struct ChannelInitConfig {
    /// Telegram channel configuration.
    #[cfg(feature = "telegram")]
    pub telegram: Option<crate::telegram::TelegramConfig>,
    /// Discord channel configuration.
    #[cfg(feature = "discord")]
    pub discord: Option<crate::discord::DiscordConfig>,
    /// Slack channel configuration.
    #[cfg(feature = "slack")]
    pub slack: Option<crate::slack::SlackConfig>,
    /// Mattermost channel configuration.
    #[cfg(feature = "mattermost")]
    pub mattermost: Option<crate::mattermost::MattermostConfig>,
    /// WhatsApp channel configuration.
    #[cfg(feature = "whatsapp")]
    pub whatsapp: Option<crate::whatsapp::WhatsAppConfig>,
    /// Feishu channel configuration.
    #[cfg(feature = "feishu")]
    pub feishu: Option<crate::feishu::FeishuConfig>,
    /// DingTalk channel configuration.
    #[cfg(feature = "dingtalk")]
    pub dingtalk: Option<crate::dingtalk::DingTalkConfig>,
    /// WeCom（企业微信）channel configuration.
    #[cfg(feature = "wecom")]
    pub wecom: Option<crate::wecom::WeComConfig>,
    /// 微信个人微信通道配置（iLink Bot API）。
    #[cfg(feature = "wechat")]
    pub wechat: Option<crate::wechat::WeChatConfig>,
    /// QQ channel configuration.
    #[cfg(feature = "tencent")]
    pub qq: Option<crate::qq::QQConfig>,
    /// Email channel configuration.
    #[cfg(feature = "email")]
    pub email: Option<crate::email::EmailConfig>,
    /// Matrix channel configuration.
    #[cfg(feature = "matrix")]
    pub matrix: Option<crate::matrix::MatrixConfig>,
    /// IRC channel configuration.
    #[cfg(feature = "irc")]
    pub irc: Option<crate::irc::IRCConfig>,
    /// Signal channel configuration.
    #[cfg(feature = "signal")]
    pub signal: Option<crate::signal::SignalConfig>,
    /// Mastodon channel configuration.
    #[cfg(feature = "mastodon")]
    pub mastodon: Option<crate::mastodon::MastodonConfig>,
    /// Bluesky channel configuration.
    #[cfg(feature = "bluesky")]
    pub bluesky: Option<crate::bluesky::BlueskyConfig>,
    /// nostr channel configuration (, NIP-04 加密 DM).
    #[cfg(feature = "nostr")]
    pub nostr: Option<crate::nostr::NostrConfig>,
    /// OneBot channel configuration.
    #[cfg(feature = "onebot")]
    pub onebot: Option<crate::onebot::OneBotConfig>,
    /// LINE channel configuration.
    #[cfg(feature = "line")]
    pub line: Option<crate::line::LineConfig>,
    /// External channel configuration.
    #[cfg(feature = "external")]
    pub external: Option<crate::external::ExternalConfig>,
    /// MaixCam channel configuration.
    #[cfg(feature = "maixcam")]
    pub maixcam: Option<crate::maixcam::MaixCamConfig>,
    /// 桌宠对话通道是否启用（gateway 由 `channels.desktoppet.enabled`
    /// 转换；B3 起桥接形态无需通道参数，Enabled 布尔即全部装配输入）。
    #[cfg(feature = "desktoppet")]
    pub desktoppet: bool,
    /// Web channel configuration.
    pub web: Option<crate::web::WebChannelConfig>,
    /// WebServerOps for injecting into the WebChannel (outbound delivery).
    pub web_server_ops: Option<std::sync::Arc<dyn crate::web::WebServerOps>>,
    /// WebSocket channel configuration.
    #[cfg(feature = "websocket")]
    pub websocket: Option<crate::websocket::WebSocketChannelConfig>,
    /// MQTT channel configuration（Wave 3，feature=mqtt；IoT 传感器通道）。
    #[cfg(feature = "mqtt")]
    pub mqtt: Option<crate::mqtt::MqttChannelConfig>,
}

impl std::fmt::Debug for ChannelInitConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelInitConfig")
            .field("web", &self.web)
            .field(
                "web_server_ops",
                &self.web_server_ops.as_ref().map(|_| "Some(...)"),
            )
            .finish()
    }
}

impl ChannelManager {
    /// Initializes channels from a `ChannelInitConfig` and registers them.
    ///
    /// Mirrors Go's `Manager.initChannels()`. For each channel that has
    /// configuration provided (i.e., the `Option` is `Some`), this method
    /// attempts to create a channel instance and register it. Failures are
    /// logged but do not prevent other channels from being initialized.
    ///
    /// The `bus_sender` is passed to channels that need it for publishing
    /// inbound messages (e.g., Telegram, Discord, Slack).
    pub async fn init_channels(
        &self,
        config: &ChannelInitConfig,
        bus_sender: broadcast::Sender<InboundMessage>,
    ) -> Result<()> {
        info!("[ChannelManager] initializing channel manager");

        // bus_sender 的全部消费者都在 feature 门控的装配块里；通道全关时无消费者
        //（default = web/webhook/rpc 三通道均不收 bus_sender），抑制 unused 告警。
        let _ = &bus_sender;

        // Telegram
        #[cfg(feature = "telegram")]
        {
            if let Some(ref cfg) = config.telegram {
                info!("[ChannelManager] attempting to initialize Telegram channel");
                match crate::telegram::TelegramChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] Telegram channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize Telegram channel");
                    }
                }
            }
        }

        // Discord
        #[cfg(feature = "discord")]
        {
            if let Some(ref cfg) = config.discord {
                info!("[ChannelManager] attempting to initialize Discord channel");
                match crate::discord::DiscordChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] Discord channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize Discord channel");
                    }
                }
            }
        }

        // Slack
        #[cfg(feature = "slack")]
        {
            if let Some(ref cfg) = config.slack {
                info!("[ChannelManager] attempting to initialize Slack channel");
                match crate::slack::SlackChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] Slack channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize Slack channel");
                    }
                }
            }
        }

        // Mattermost
        #[cfg(feature = "mattermost")]
        {
            if let Some(ref cfg) = config.mattermost {
                info!("[ChannelManager] attempting to initialize Mattermost channel");
                match crate::mattermost::MattermostChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] Mattermost channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize Mattermost channel");
                    }
                }
            }
        }

        // WhatsApp
        #[cfg(feature = "whatsapp")]
        {
            if let Some(ref cfg) = config.whatsapp {
                info!("[ChannelManager] attempting to initialize WhatsApp channel");
                match crate::whatsapp::WhatsAppChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] WhatsApp channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize WhatsApp channel");
                    }
                }
            }
        }

        // Feishu
        #[cfg(feature = "feishu")]
        {
            if let Some(ref cfg) = config.feishu {
                info!("[ChannelManager] attempting to initialize Feishu channel");
                match crate::feishu::FeishuChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] Feishu channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize Feishu channel");
                    }
                }
            }
        }

        // DingTalk
        #[cfg(feature = "dingtalk")]
        {
            if let Some(ref cfg) = config.dingtalk {
                info!("[ChannelManager] attempting to initialize DingTalk channel");
                match crate::dingtalk::DingTalkChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] DingTalk channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize DingTalk channel");
                    }
                }
            }
        }

        // WeCom（企业微信）
        #[cfg(feature = "wecom")]
        {
            if let Some(ref cfg) = config.wecom {
                info!("[ChannelManager] attempting to initialize WeCom channel");
                match crate::wecom::WeComChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] WeCom channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize WeCom channel");
                    }
                }
            }
        }

        // 微信个人微信（iLink Bot API）
        #[cfg(feature = "wechat")]
        {
            if let Some(ref cfg) = config.wechat {
                info!("[ChannelManager] attempting to initialize WeChat channel");
                match crate::wechat::WeChatChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] WeChat channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize WeChat channel");
                    }
                }
            }
        }

        // QQ
        #[cfg(feature = "tencent")]
        {
            if let Some(ref cfg) = config.qq {
                info!("[ChannelManager] attempting to initialize QQ channel");
                match crate::qq::QQChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] QQ channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize QQ channel");
                    }
                }
            }
        }

        // Email
        #[cfg(feature = "email")]
        {
            if let Some(ref cfg) = config.email {
                info!("[ChannelManager] attempting to initialize Email channel");
                match crate::email::EmailChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] Email channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize Email channel");
                    }
                }
            }
        }

        // Matrix
        #[cfg(feature = "matrix")]
        {
            if let Some(ref cfg) = config.matrix {
                info!("[ChannelManager] attempting to initialize Matrix channel");
                match crate::matrix::MatrixChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] Matrix channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize Matrix channel");
                    }
                }
            }
        }

        // IRC
        #[cfg(feature = "irc")]
        {
            if let Some(ref cfg) = config.irc {
                info!("[ChannelManager] attempting to initialize IRC channel");
                match crate::irc::IRCChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] IRC channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize IRC channel");
                    }
                }
            }
        }

        // Signal
        #[cfg(feature = "signal")]
        {
            if let Some(ref cfg) = config.signal {
                info!("[ChannelManager] attempting to initialize Signal channel");
                match crate::signal::SignalChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] Signal channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize Signal channel");
                    }
                }
            }
        }

        // Mastodon
        #[cfg(feature = "mastodon")]
        {
            if let Some(ref cfg) = config.mastodon {
                info!("[ChannelManager] attempting to initialize Mastodon channel");
                match crate::mastodon::MastodonChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] Mastodon channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize Mastodon channel");
                    }
                }
            }
        }

        // Bluesky
        #[cfg(feature = "bluesky")]
        {
            if let Some(ref cfg) = config.bluesky {
                info!("[ChannelManager] attempting to initialize Bluesky channel");
                match crate::bluesky::BlueskyChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] Bluesky channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize Bluesky channel");
                    }
                }
            }
        }

        // nostr
        #[cfg(feature = "nostr")]
        {
            if let Some(ref cfg) = config.nostr {
                info!("[ChannelManager] attempting to initialize nostr channel");
                match crate::nostr::NostrChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] nostr channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize nostr channel");
                    }
                }
            }
        }

        // OneBot
        #[cfg(feature = "onebot")]
        {
            if let Some(ref cfg) = config.onebot {
                info!("[ChannelManager] attempting to initialize OneBot channel");
                match crate::onebot::OneBotChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] OneBot channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize OneBot channel");
                    }
                }
            }
        }

        // LINE
        #[cfg(feature = "line")]
        {
            if let Some(ref cfg) = config.line {
                info!("[ChannelManager] attempting to initialize LINE channel");
                match crate::line::LineChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] LINE channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize LINE channel");
                    }
                }
            }
        }

        // External
        #[cfg(feature = "external")]
        {
            if let Some(ref cfg) = config.external {
                info!("[ChannelManager] attempting to initialize External channel");
                match crate::external::ExternalChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] External channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize External channel");
                    }
                }
            }
        }

        // MaixCam
        #[cfg(feature = "maixcam")]
        {
            if let Some(ref cfg) = config.maixcam {
                info!("[ChannelManager] attempting to initialize MaixCam channel");
                match crate::maixcam::MaixCamChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] MaixCam channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize MaixCam channel");
                    }
                }
            }
        }

        // Web (always available, enabled by default)
        {
            if let Some(ref cfg) = config.web {
                info!("[ChannelManager] attempting to initialize Web channel");
                let ch = crate::web::WebChannel::new(cfg.clone());
                if let Some(ref ops) = config.web_server_ops {
                    ch.set_server(ops.clone());
                }
                self.register_or_replace(Arc::new(ch)).await;
                info!("[ChannelManager] Web channel enabled successfully");
            }
        }

        // WebSocket
        #[cfg(feature = "websocket")]
        {
            if let Some(ref cfg) = config.websocket {
                info!("[ChannelManager] attempting to initialize WebSocket channel");
                let ch = crate::websocket::WebSocketChannel::new(cfg.clone(), bus_sender.clone());
                self.register_or_replace(Arc::new(ch)).await;
                info!("[ChannelManager] WebSocket channel enabled successfully");
            }
        }

        // MQTT（Wave 3：rumqttc 客户端，topic 订阅→inbound / outbound→publish，
        // QoS 1 默认；IoT 叙事，feature=mqtt 门控）
        #[cfg(feature = "mqtt")]
        {
            if let Some(ref cfg) = config.mqtt {
                info!("[ChannelManager] attempting to initialize MQTT channel");
                match crate::mqtt::MqttChannel::new(cfg.clone(), bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] MQTT channel enabled successfully");
                    }
                    Err(e) => {
                        error!(error = %e, "[ChannelManager] failed to initialize MQTT channel");
                    }
                }
            }
        }

        // 桌宠对话通道（B2 桥接形态：统一基础通道两端桥；enabled 布尔即
        // 全部装配输入，feature=desktoppet 门控）
        #[cfg(feature = "desktoppet")]
        {
            if config.desktoppet {
                info!("[ChannelManager] attempting to initialize desktop pet channel");
                match crate::desktoppet::DesktoppetChannel::new(bus_sender.clone()) {
                    Ok(ch) => {
                        self.register_or_replace(Arc::new(ch)).await;
                        info!("[ChannelManager] desktop pet channel enabled successfully");
                    }
                    Err(e) => {
                        error!(
                            error = %e,
                            "[ChannelManager] failed to initialize desktop pet channel"
                        );
                    }
                }
            }
        }

        let count = self.channel_count().await;
        info!(
            enabled_channels = count,
            "[ChannelManager] channel initialization completed"
        );

        Ok(())
    }
}

impl Default for ChannelManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Checks whether a channel name is an internal channel that should not be
/// dispatched to external channel adapters. 委托仓内单一真相源
/// `nemesis_types::is_internal_channel`（收编，本文件原为
/// 手抄常量副本）。
fn is_internal_channel(channel: &str) -> bool {
    nemesis_types::is_internal_channel(channel)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
