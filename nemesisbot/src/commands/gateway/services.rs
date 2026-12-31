// ---------------------------------------------------------------------------
// PB-6 服务族（计划）：Step 11–17（HealthServer 构建 + Heartbeat
// Service 装配 + 设备监控 + ServiceManager/基础服务 + board autopilot 启动
// 同步 + cron 装配/调度器 + Agent 启动信息 + WebServer 启动/real_port 等待/
// 资产基址落槽与 30s 自愈 + 网关状态落盘 + 反向桥客户端 spawn）整体迁入
// `init_services`。原文自 run() 逐字迁入，仅五处机械改写：fn 体包裹、
// ctx 依赖影子重绑、cluster 三件入参解包、末尾 ServicesWiring 构造。
//
// 签名取 web_server 按可变值（Step 16 set_internal_cmd_tx 需 &mut，Step 17
// `tokio::spawn(async move {... })` 将其移入 web 任务，调用方此后仅持
// web_handle 句柄）；web_bind_host/web_port/bridge_client_launch/
// initial_tool_count 按值（调用方下游零消费，实测）；agent_adapter/
// web_display_host 取克隆（调用方 Step 18/19/24 仍消费原对象；agent_loop
// 实测非本块消费——Step 18/19 装配走调用方原绑定，不入参）；cluster 三件
//（bridge_cluster_slot/cluster_adapter/cluster_arc_ref）经 `ClusterHandoff`
// 传入——调用点不支持逐参 cfg 属性，
// 以无门结构体 + @cluster 门控字段承载（ClusterWiring 同款先例），体内
// 消费点均在 cluster 门内（含 @not 回退臂），@not(cluster) 传空结构体。
//
// ServicesWiring 字段 = 实测逃逸本块的完整集合（五项）：health_server
//（下游唯一消费 set_ready，@health 门内）+ svc_mgr（Step 19 bot 服务/
// Step 23 停机编排重度消费）+ web_handle（Step 24 abort）+ real_port
//（展示 URL/tray/横幅）+ internal_cmd_rx（web 内部命令接收端，Step 19
// 泵 move 消费——Receiver 非 Clone，体內创建、体外消费，随产物携出）。
// dispatch_handle 为注释死码（创建与 abort 均被注释），不进产物。
// ---------------------------------------------------------------------------

use std::sync::Arc;

use anyhow::Result;
use nemesis_services::LifecycleService;
use tracing::{error, info, warn};

// 消费方对称门控（裁剪验证补）：全部消费点（磁盘水位 / 合规联动循环 /
// 基线循环 / 降级泵 / 看板资产扫描）都在 Step 15 的 health 门内（含标
// 注「恒开」的降级泵亦在 health 块内）——health-off 裁剪态此导入失活。
// BUG-20261219-024：资产基址自愈循环（board+cluster 块）另有消费点——导入门并上该组合。
#[cfg(any(feature = "health", all(feature = "board", feature = "cluster")))]
use super::shutdown::{terminal_cancel_token, terminal_loop_tick};

use super::GatewayCtx;
use super::print_agent_startup_info;
#[cfg(all(feature = "board", feature = "cluster"))]
use super::{advertise_host_for, select_lan_ip_for_advertisement};
// 消费方对称门控（BUG-20261121-027 横向排查补）：本文件 adapters:: 的
// 消费点在 health（HealthServerAdapter 注入）/ heartbeat（心跳 bus/handler
// /state_manager 装配）/ devices（DeviceService 注入 + Layer B 接线）三个
// 门内——devices-only 裁剪组合此前无导入可解析，:328/:373 E0433 编译红
//（既有断裂，BUG-20261121-027 裁剪验证时实测暴露）。
#[cfg(any(feature = "health", feature = "heartbeat", feature = "devices"))]
use crate::adapters;
use crate::common;

/// PB-6 cluster 三件入参打包：无门结构体 + @cluster 门控字段，
/// @not(cluster) 下为空结构体（三件消费在 init_services 体内均处 cluster
/// 门内，含 @not 回退臂）。
pub(crate) struct ClusterHandoff {
    #[cfg(feature = "cluster")]
    pub bridge_cluster_slot: Arc<std::sync::OnceLock<Arc<nemesis_cluster::cluster::Cluster>>>,
    #[cfg(feature = "cluster")]
    #[cfg_attr(not(all(feature = "board", feature = "cluster")), allow(dead_code))]
    pub cluster_adapter: Option<Arc<crate::cluster::cluster_service::ClusterServiceAdapter>>,
    #[cfg(feature = "cluster")]
    #[cfg_attr(not(all(feature = "board", feature = "cluster")), allow(dead_code))]
    pub cluster_arc_ref: Option<Arc<nemesis_cluster::cluster::Cluster>>,
}

/// PB-6 产物 struct。
pub(crate) struct ServicesWiring {
    #[cfg(feature = "health")]
    pub health_server: Arc<nemesis_health::server::HealthServer>,
    /// 健康面展示地址（翻译后可进地址，BUG-20261229-018）：banner
    /// 「Gateway started on」行取数源，不再直印 cfg.gateway.host 原文。
    pub health_display_host: String,
    pub svc_mgr: Arc<nemesis_services::ServiceManager>,
    pub web_handle: tokio::task::JoinHandle<()>,
    /// WS 会话管理器句柄：Step 24 在 turn drain 结束后显式调用 `shutdown().await`，
    /// 取消全部活跃 WS `ping_interval`、关闭 `send_queues` 并终止后台 cleanup 线程。
    pub web_session_manager: Arc<nemesis_web::session::SessionManager>,
    pub real_port: i64,
    pub internal_cmd_rx: tokio::sync::mpsc::Receiver<nemesis_web::internal::InternalCommand>,
}

/// Step 11–17 服务族装配（计划）。
#[cfg_attr(
    any(not(feature = "cluster"), not(feature = "health")),
    allow(unused_variables)
)]
pub(crate) async fn init_services(
    ctx: &GatewayCtx,
    mut web_server: nemesis_web::server::WebServer,
    web_bind_host: String,
    web_display_host: String,
    web_port: i64,
    bridge_client_launch: Option<nemesis_config::BridgeClientConfig>,
    agent_adapter: Arc<crate::adapters::AgentLoopServiceAdapter>,
    // BUG-20261119-194：通道管理器句柄（init_web 装配、注册完成）。
    // `start_all` 在 Step 14b（agent 订阅 bus inbound）之后调用——
    // 通道 polling 是 inbound 生产者，先于订阅上线会让启动期拉到的
    // 消息 publish 进零订阅者 broadcast = 永久丢失（telegram offset
    // 先推进使丢失不可重拉）。
    channel_manager: Arc<nemesis_channels::manager::ChannelManager>,
    initial_tool_count: usize,
    // 集群启动形态信号（= ClusterWiring.cluster_should_start，@not(cluster)
    // 构建恒 false）：健康面绑定翻译的 bind_all 臂（BUG-20261229-018）。
    cluster_starts: bool,
    cluster_handoff: ClusterHandoff,
) -> Result<ServicesWiring> {
    // ctx 影子重绑（同款）：门控取各名字在本函数内的实际消费门。
    let home = ctx.home.clone();
    let config_path = ctx.config_path.clone();
    let cfg = ctx.cfg.clone();
    #[cfg(any(feature = "heartbeat", feature = "devices"))]
    let bus = ctx.bus.clone();
    let cron_service = ctx.cron_service.clone();
    #[cfg(feature = "board")]
    let board_store = ctx.board_store.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_asset_url_slot = ctx.board_asset_url_slot.clone();
    // cluster 三件解包影子：名与原局部一致（体逐字），门随消费点
    //（bridge_cluster_slot @cluster；adapter/arc_ref 均 @all(board,cluster)）。
    #[cfg(feature = "cluster")]
    let bridge_cluster_slot = cluster_handoff.bridge_cluster_slot;
    #[cfg(all(feature = "board", feature = "cluster"))]
    let cluster_adapter = cluster_handoff.cluster_adapter;
    #[cfg(all(feature = "board", feature = "cluster"))]
    let cluster_arc_ref = cluster_handoff.cluster_arc_ref;
    // Step 11: Create HealthServer
    // BUG-20261229-018：健康面绑定走与 web 面同款翻译（单机回环、集群
    // 启动如实绑定），不再裸绑 cfg.gateway.host 缺省 0.0.0.0 零鉴权暴露。
    let (health_bind_host, health_display_host) =
        super::health_bind_and_display_hosts(&cfg.gateway.host, cluster_starts);
    #[cfg(feature = "health")]
    let health_server = {
        let health_port = cfg.gateway.port;
        let health_config = nemesis_health::server::HealthServerConfig {
            listen_addr: format!("{}:{}", health_bind_host, health_port),
            version: Some(crate::common::VERSION_INFO.version.to_string()),
        };
        Arc::new(nemesis_health::server::HealthServer::new(health_config))
    };
    #[cfg(feature = "health")]
    info!(
        "[Gateway] Health server bind {}:{}",
        health_bind_host, cfg.gateway.port
    );

    // Step 12: Create HeartbeatService
    #[cfg(feature = "heartbeat")]
    let heartbeat_service = {
        // 间隔解析此前本地手搓（0→300s、1–4 分钟直通），
        // 绕过 `HeartbeatConfig::new` 的契约口径（0→缺省 30min、<5min 钳
        // 5min 下限）——同一语义三处分裂（本处字面量 / crate 契约 /
        // config serde 缺省 30）。收编构造器单一权威定义；负值按 0 处理
        // （= 缺省 30 分钟，与 serde 缺省一致）。
        let heartbeat_config = nemesis_heartbeat::service::HeartbeatConfig::new(
            cfg.heartbeat.interval.max(0) as u64,
            cfg.heartbeat.enabled,
            common::workspace_path(&home).to_string_lossy().to_string(),
        );
        Arc::new(nemesis_heartbeat::service::HeartbeatService::new(
            heartbeat_config,
        ))
    };
    #[cfg(feature = "heartbeat")]
    info!(
        "[Gateway] Heartbeat service created (enabled: {})",
        cfg.heartbeat.enabled
    );

    // Wire HeartbeatService — bus + handler + skip file.
    // Mirrors Go's bot_service.go:403-406:
    //   heartbeatSvc.SetBus(msgBus)
    //   heartbeatSvc.SetHandler(createHeartbeatHandler(agentLoop))
    #[cfg(feature = "heartbeat")]
    {
        // Adapter: nemesis_bus::MessageBus → heartbeat::MessageBus
        struct HeartbeatBusAdapter {
            bus: Arc<nemesis_bus::MessageBus>,
        }
        impl nemesis_heartbeat::service::MessageBus for HeartbeatBusAdapter {
            fn publish_outbound(&self, channel: String, chat_id: String, content: String) {
                let msg = nemesis_types::channel::OutboundMessage {
                    channel,
                    chat_id,
                    content,
                    message_type: String::new(),
                    meta: Default::default(),
                };
                self.bus.publish_outbound(msg);
            }
        }
        heartbeat_service.set_bus(Arc::new(HeartbeatBusAdapter { bus: bus.clone() }));

        // State manager 接线（BUG-20261121-027）：心跳 tick 需要 last
        // channel 解析回复去向（channel:chat_id），spawn 子代理的 origin
        // channel/chat_id 也从这里继承。零接线时 tick 拿 None → ("","") →
        // 下方 handler fallback cli:direct → 心跳异步子任务结果 outbound
        // 到不存在的 "cli" 通道被 dispatch 丢弃——HEARTBEAT.md 模板钦定
        // spawn 是回传主路径。与 devices 通知的 Layer B 接线（下方
        // device_service.set_state_manager）同构。
        heartbeat_service.set_state_manager(Arc::new(adapters::AgentLastChannelProvider::new(
            agent_adapter.clone(),
        )));

        // Handler: calls agent_loop.process_heartbeat() synchronously via block_in_place.
        // Mirrors Go's `createHeartbeatHandler()` in bot_service.go:
        //   1. Check BOOTSTRAP.md → skip heartbeat
        //   2. Fallback channel = "cli", chat_id = "direct"
        //   3. Call ProcessHeartbeat(prompt, channel, chatID)
        //   4. Always return SilentResult (agent sends messages via tools, not via handler)
        let bootstrap_path = common::workspace_path(&home).join("BOOTSTRAP.md");
        let adapter_for_hb = agent_adapter.clone();
        heartbeat_service.set_handler(Box::new(
            move |prompt: String, mut channel: String, mut chat_id: String| {
                // Check BOOTSTRAP.md — if exists, skip heartbeat entirely.
                if bootstrap_path.exists() {
                    tracing::info!("[Gateway] BOOTSTRAP.md exists, skipping heartbeat LLM call");
                    return Some(nemesis_heartbeat::service::HeartbeatResult {
                        is_error: false,
                        is_async: false,
                        silent: true,
                        for_user: String::new(),
                        for_llm: "HEARTBEAT_OK".to_string(),
                    });
                }

                // Get the current AgentLoop via adapter (may be None if stopped).
                let agent_loop_for_hb = match adapter_for_hb.current() {
                    Some(al) => al,
                    None => {
                        tracing::debug!("[Gateway] Agent not running, skipping heartbeat");
                        return Some(nemesis_heartbeat::service::HeartbeatResult {
                            is_error: false,
                            is_async: false,
                            silent: true,
                            for_user: String::new(),
                            for_llm: "HEARTBEAT_OK".to_string(),
                        });
                    }
                };

                // 无模型降级（NullProvider）：heartbeat 每拍要走 LLM，恒失败只产出
                // 占位文本。安静跳过（与 BOOTSTRAP.md / agent-not-running 两个跳过臂
                // 同语义）；provider_arc() 走 RwLock 读——Dashboard 配好模型 set_default
                // 热切真实 provider 后本分支自然不再命中，心跳无需重启自动恢复。
                if agent_loop_for_hb.provider_arc().name() == "null" {
                    tracing::debug!(
                        "[Gateway] No LLM configured (null provider), skipping heartbeat"
                    );
                    return Some(nemesis_heartbeat::service::HeartbeatResult {
                        is_error: false,
                        is_async: false,
                        silent: true,
                        for_user: String::new(),
                        for_llm: "HEARTBEAT_OK".to_string(),
                    });
                }

                // Use cli:direct as fallback (matching Go).
                if channel.is_empty() || chat_id.is_empty() {
                    channel = "cli".to_string();
                    chat_id = "direct".to_string();
                }

                tokio::task::block_in_place(|| {
                    let rt = tokio::runtime::Handle::current();
                    match rt
                        .block_on(agent_loop_for_hb.process_heartbeat(&prompt, &channel, &chat_id))
                    {
                        Ok(response) if response.is_empty() => None,
                        Ok(response) => {
                            let is_heartbeat_ok = response.trim() == "HEARTBEAT_OK";
                            Some(nemesis_heartbeat::service::HeartbeatResult {
                                is_error: false,
                                is_async: false,
                                silent: true, // Go always returns SilentResult
                                for_user: String::new(),
                                for_llm: if is_heartbeat_ok {
                                    "HEARTBEAT_OK".to_string()
                                } else {
                                    response
                                },
                            })
                        }
                        Err(e) => Some(nemesis_heartbeat::service::HeartbeatResult {
                            is_error: true,
                            is_async: false,
                            silent: false,
                            for_user: String::new(),
                            for_llm: format!("Heartbeat error: {}", e),
                        }),
                    }
                })
            },
        ));

        // Set skip file (BOOTSTRAP.md) — if present, heartbeat is deferred.
        let skip_file = common::workspace_path(&home).join("BOOTSTRAP.md");
        if skip_file.exists() {
            heartbeat_service.set_skip_file(skip_file.to_string_lossy().to_string());
        }

        // HealthServer::record_beat 此前生产零调用（/ready
        // 的 beat_count 恒 0，doc 声称「called by heartbeat service」但两服
        // 务无任何连接）。经 HeartbeatService 的 on_beat 回调在计数自增同点
        // 接线；health feature 关时诚实不装配。
        #[cfg(feature = "health")]
        heartbeat_service.set_on_beat({
            let health_for_beat = health_server.clone();
            Arc::new(move || health_for_beat.record_beat())
        });

        info!("[Gateway] Heartbeat service wired (bus + handler + skip_file)");
    }

    // Create and wire DeviceService.
    // Mirrors Go's bot_service.go:409-413: devices.NewService(Config{Enabled, MonitorUSB}).
    //
    // （Layer B+C）修复：
    // - Layer B：set_state_manager 此前生产零调用——事件通知要查 last
    //   channel，没接 state 就永远短路。现接 AgentLastChannelProvider，
    //   经 agent loop getter 实时取同一 WorkspaceStateManager 实例。
    // - Layer C：device_service 此前是本块局部变量，块尾 drop 连带
    //   UsbEventSource::drop 杀掉 udevadm——监控装配后瞬间静默死亡。
    //   现装箱为 Option 存活到下方 BotService.inject_devices，生命周期
    //   归 BotService（start_services/stop 统一管），此处不再自行 start。
    #[cfg(feature = "devices")]
    let device_service: Option<Arc<nemesis_devices::service::DeviceService>> =
        if cfg.devices.enabled {
            let device_config = nemesis_devices::service::DeviceServiceConfig {
                enabled: true,
                poll_interval_secs: 30,
                monitor_usb: cfg.devices.monitor_usb,
            };
            let device_service = Arc::new(nemesis_devices::service::DeviceService::with_config(
                device_config,
            ));
            // Wire bus sender: device events → outbound messages via bus
            let bus_for_devices = bus.clone();
            device_service.set_bus_sender(Box::new(
                move |channel: &str, chat_id: &str, content: &str| {
                    let msg = nemesis_types::channel::OutboundMessage {
                        channel: channel.to_string(),
                        chat_id: chat_id.to_string(),
                        content: content.to_string(),
                        message_type: String::new(),
                        meta: Default::default(),
                    };
                    bus_for_devices.publish_outbound(msg);
                },
            ));
            // Wire state manager: 通知路由实时查 agent loop 的 last channel
            device_service.set_state_manager(Arc::new(adapters::AgentLastChannelProvider::new(
                agent_adapter.clone(),
            )));
            Some(device_service)
        } else {
            info!("[Gateway] Device service disabled (config.json: devices.enabled = false)");
            None
        }; // #[cfg(feature = "devices")]

    // Step 13: Create ServiceManager with config
    let bot_config = nemesis_services::BotServiceConfig {
        config_path: config_path.clone(),
        workspace: home.join("workspace"),
        // BUG-20261229-020：gateway_host 在 BotService 内唯一消费点是健康面
        // 启动日志回显——喂翻译后展示地址（与横幅/上方 info! 同教义），
        // 不再回显裸配置 host（单机形态实际绑回环却打 0.0.0.0）。
        gateway_host: health_display_host.clone(),
        gateway_port: nemesis_config::config_port_to_u16(cfg.gateway.port, "gateway.port")?,
        llm_logging_enabled: cfg
            .logging
            .as_ref()
            .and_then(|l| l.llm.as_ref())
            .map(|l| l.enabled)
            .unwrap_or(false),
        ..Default::default()
    };
    let svc_mgr = Arc::new(nemesis_services::ServiceManager::with_config(bot_config));

    // Inject adapted services into BotService
    {
        let bot = svc_mgr.get_bot_service();
        #[cfg(feature = "health")]
        {
            bot.inject_health(Arc::new(adapters::HealthServerAdapter::new(
                health_server.clone(),
            )));
        }
        #[cfg(feature = "heartbeat")]
        {
            bot.inject_heartbeat(Arc::new(adapters::HeartbeatServiceAdapter::new(
                heartbeat_service.clone(),
            )));
        }
        // Layer C：devices 归 BotService 长寿命持有，
        // start_services()/stop() 统一管起停（镜像 heartbeat 注入先例）。
        #[cfg(feature = "devices")]
        if let Some(ref ds) = device_service {
            bot.inject_devices(Arc::new(adapters::DeviceServiceAdapter::new(ds.clone())));
            info!("[Gateway] Device service injected into BotService (lifecycle owned)");
        }
        #[cfg(not(any(feature = "health", feature = "heartbeat", feature = "devices")))]
        let _ = bot;
        // Agent is NOT injected into BotService — its lifecycle is managed directly
        // by AgentLoopServiceAdapter (tray start/stop, gateway shutdown).
    }

    // Step 14: Start basic services
    svc_mgr
        .start_basic_services()
        .map_err(|e| anyhow::anyhow!("Error starting basic services: {}", e))?;

    // board autopilot 启动同步——store 为真相源，删孤儿/补登记/跟随
    // （必须在 cron.start 之前完成，防同步窗口内 job 已开始调度）。
    #[cfg(feature = "board")]
    if let Some(store) = board_store.as_ref() {
        match nemesis_web::handlers::board::sync_autopilot_jobs(&cron_service, store) {
            Ok(n) if n > 0 => {
                info!("[Gateway] Board autopilot sync: {n} rule(s) re-armed from store")
            }
            Ok(_) => {}
            Err(e) => warn!("[Gateway] Board autopilot sync failed: {}", e),
        }
    }

    // 记忆 dreaming sweep 的启动同步——config.json `memory.dreaming` 节
    // 为真相源（补登记/patch 跟随/关闭删 job，幂等；同样必须在 cron.start 之前）。
    #[cfg(feature = "memory")]
    {
        super::dreaming_job::sync_dreaming_job(&cron_service, &cfg);
    }

    // Start cron scheduler (after on_job handler is wired).
    // Mirrors Go's bot_service.go:571-579 cronSvc.Start().
    // 提取为嵌套 fn：await_holding_lock 是数据流型 lint，只认函数级 allow，
    // 不认语句级 attribute——函数级 allow 必须挂在这个小 fn 上而非几千行的
    // run() 上。
    #[allow(clippy::await_holding_lock)]
    async fn start_cron_scheduler(
        cron_service: &std::sync::Arc<std::sync::Mutex<nemesis_cron::service::CronService>>,
        misfire_grace_secs: Option<u64>,
    ) {
        // 启动序列唯一持有者：此时 cron handler 未运行、无并发 lock 竞争者，
        // std guard 跨这一次性 start().await 无实际死锁风险（start(&self) 的
        // future 借用锁内数据，结构性无法先放锁；彻底解 = Arc 化 CronService
        // 去掉外层 std::Mutex，见 goal 文档债务记录）。
        let cron = cron_service.lock().unwrap();
        // B75：停机补跑宽限窗（config `cron.misfire_grace_secs`，None =
        // cron crate 内置默认 300s）——必须在 start() 前注入（start 内
        // recompute_next_runs 消费）。
        cron.set_misfire_grace_secs(misfire_grace_secs);
        if let Err(e) = cron.start().await {
            warn!("[Gateway] Cron service start note: {}", e);
        } else {
            info!("[Gateway] Cron scheduler started");
        }
    }
    start_cron_scheduler(
        &cron_service,
        cfg.cron.as_ref().and_then(|c| c.misfire_grace_secs),
    )
    .await;
    // armed gate：这里只 start 不 arm——arm() 被移到 Step 17 之后
    // （agent 已订阅 + web 已 bind）。此前 arm 挂在本处是
    // 的根因：boot 顺序是 arm(Step14) → web bind/state 写盘(Step17) →
    // agent_adapter.start() 才订阅 bus inbound(旧 Step18)，中间没有任何
    // 订阅者。overdue 的持久化 job 在 arm 后第一个 1s tick 即 fire，消息
    // publish 进 tokio broadcast 时零订阅者 = 静默丢弃（cron fire-and-forget
    // 照记 last_status=ok，agent 的 LLM 一次不发）。空载时间隙 <1s 订阅赢，
    // 负载下间隙拉开 >1s 必丢——测试全部通过/失败随负载轮换的根源。
    // tick 调度器在 disarm 状态下空转（见 service.rs gate），晚 arm 无
    // 副作用，只是把 fire 时机推迟到"订阅者就位"之后。

    // Step 14b: Start AgentLoop's bus processing（原 Step 18 上移）
    // 订阅必须在所有 inbound 生产者上线之前完成：
    //   - web server（Step 17 起 accept WS 消息 → bus.publish_inbound）；
    //   - cron.arm()（下移到 Step 17 之后，armed 后第一个 tick 即 fire）；
    //   - channel start_all（BUG-20261119-194 下移到本步之后：通道
    //     polling——telegram getUpdates 等——也是 inbound 生产者，此前在
    //     init_web 内启动，首轮拉停机积压 publish 进零订阅者 broadcast =
    //     永久丢失。与 cron arm 同款「订阅 → 生产者上线」不变量收敛）。
    // tokio broadcast 零订阅者时 publish 即丢，所以顺序不变量是：
    // agent 订阅 → channels start_all → web 上线 → cron arm。
    if let Err(e) = agent_adapter.start() {
        warn!("[Gateway] Agent adapter start note: {}", e);
    }
    info!("[Gateway] Agent loop started via adapter, listening on bus");

    // Step 14c（BUG-20261119-194）：通道启动——必须在 agent 订阅（14b）
    // 之后、web 上线（Step 17）之前。幂等安全：start_all 对已运行通道
    // 跳过（BUG-20261110-037 is_running 守卫），dispatch loop 有独立
    // started 守卫（init_web 已单独启动，此处 auto-start 臂空转）。
    // 防御观测：此刻接收者计数为 0 = 订阅顺序被破坏，loud 留痕。
    if ctx.bus.inbound_receiver_count() == 0 {
        warn!(
            "[Gateway] channels start_all: bus inbound has ZERO receivers — \
             顺序不变量被破坏（agent 未订阅？），本批启动通道拉到的消息会静默丢失"
        );
    }
    if let Err(e) = channel_manager.start_all().await {
        warn!("[Gateway] ChannelManager start_all note: {} (non-fatal)", e);
    }
    // Step 24 停机臂取数槽（BUG-20261128-033）：把通道管理器句柄移交
    // run_runtime 的 teardown——同步有界等待通道收尾（svc_mgr.shutdown()
    // 链路的 adapter stop 是 fire-and-forget，不能作为唯一停机通路）。
    super::runtime::register_teardown_channel_manager(channel_manager.clone());

    // Step 15: Print agent startup info
    print_agent_startup_info(&home, initial_tool_count);

    // Bridge logger → SSE EventHub for real-time log streaming to Dashboard.
    // Mirrors Go's bot_service.go:674-688: logger.SetLogHook() → eventHub.
    //
    // Two paths:
    //   1. GlobalSseLogLayer installed in `init_logger_from_config` intercepts every
    //      `tracing::info!` / `tracing::warn!` / etc. across the codebase (~680 sites).
    //      This is the main path — most production logging goes through tracing macros.
    //   2. Legacy `NemesisLogger::set_hook` captures the rare `logger.log()` call (mostly tests
    //      these days). Kept for backwards compatibility.
    {
        let event_hub = web_server.event_hub().clone();
        nemesis_logger::set_global_log_callback(move |ev: nemesis_logger::SseLogEvent| {
            let data = serde_json::json!({
                // BUG-20261129-039: seq ≈ boot_ms<<20（1.9e18）远超 JS
                // Number.MAX_SAFE_INTEGER（2^53）——数字形态经浏览器
                // JSON.parse 碰撞（该量级 double ulp=256），EventStream 的
                // seq 去重会把 ~255/256 的 live 事件当「重复」静默丢弃。
                // 以精确十进制字符串过线。
                "seq": ev.seq.to_string(),
                "level": ev.level,
                "timestamp": ev.timestamp,
                "component": ev.component,
                "target": ev.target,
                "source": ev.source,
                "message": ev.message,
                "fields": ev.fields,
                "file": ev.file,
                "line": ev.line,
            });
            event_hub.publish(nemesis_web::events::EVENT_LOG, data);
        });
        info!("[Gateway] Tracing → SSE EventHub bridge connected (GlobalSseLogLayer)");
    }
    if let Some(logger) = nemesis_logger::global() {
        let event_hub = web_server.event_hub().clone();
        logger.set_hook(Box::new(move |entry: nemesis_logger::logger::LogEntry| {
            let data = serde_json::json!({
                "level": entry.level,
                "timestamp": entry.timestamp,
                "component": entry.component,
                "message": entry.message,
            });
            event_hub.publish(nemesis_web::events::EVENT_LOG, data);
        }));
        info!("[Gateway] Logger → SSE EventHub bridge connected");
    }

    // 磁盘水位 watchdog + 降级写入面泵。
    // - watchdog：周期查 workspace 所在卷剩余空间，升档（Ok→Warn/Critical）
    //   即 SSE `system-alert` + WARN 日志，降档（腾出空间）发恢复事件；
    //   /ready 挂 disk_watermark 检查项（critical=不就绪）。config
    //   health.disk_watermark 可关（enabled，默认开）。
    // - 降级泵：nemesis_utils::degraded 登记表（chat_log/checkpoint_tree/
    //   turn_wal 写失败聚合，去抖 10min）周期 take_pending → SSE
    //   `system-alert`。写失败不致命但用户必须知道（回退网/历史落盘正在
    //   失效），此前只有日志文件里有痕迹。
    #[cfg(feature = "health")]
    {
        use std::sync::atomic::{AtomicU8, Ordering};
        let dw = cfg
            .health
            .as_ref()
            .map(|h| h.disk_watermark.clone())
            .unwrap_or_default();
        if dw.enabled {
            let warn_gb = dw.warn_gb.max(1);
            let critical_gb = dw.critical_gb;
            let interval_secs = if dw.interval_secs == 0 {
                60
            } else {
                // 上界钳制（BUG-20261116-001）：巨值配置穿透 Instant 算术界
                // panic / far_future 静默停摆防护——本循环死了磁盘水位监控
                // 无感知停摆。
                crate::common::bounded_tick_interval_secs(dw.interval_secs, 1)
            };
            let workspace = common::workspace_path(&home);
            // disk_level：0=ok/未知 1=warn 2=critical（watchdog 写，检查闭包读）。
            let disk_level = Arc::new(AtomicU8::new(0));
            let disk_detail = Arc::new(parking_lot::Mutex::new(String::new()));
            health_server.register_check("disk_watermark", {
                let level = disk_level.clone();
                let detail = disk_detail.clone();
                Box::new(move || match level.load(Ordering::Relaxed) {
                    2 => (
                        false,
                        format!("磁盘剩余空间低于 critical 阈值: {}", detail.lock().clone()),
                    ),
                    1 => (
                        true,
                        format!("磁盘剩余空间低于 warn 阈值: {}", detail.lock().clone()),
                    ),
                    _ => (true, "ok".to_string()),
                })
            });
            let level_for_loop = disk_level.clone();
            let detail_for_loop = disk_detail.clone();
            let hub_for_disk = web_server.event_hub().clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(interval_secs));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                    // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                    if !terminal_loop_tick(terminal_cancel_token(), tick.tick()).await {
                        break;
                    }
                    // 查询失败不打搅（偶发 IO 抖动，下轮再来）；升档错过比误报好。
                    let Ok(free) = nemesis_health::volume_free_bytes(&workspace) else {
                        continue;
                    };
                    let level = match nemesis_health::evaluate(free, warn_gb, critical_gb) {
                        nemesis_health::WatermarkLevel::Ok => 0u8,
                        nemesis_health::WatermarkLevel::Warn => 1,
                        nemesis_health::WatermarkLevel::Critical => 2,
                    };
                    let prev = level_for_loop.swap(level, Ordering::Relaxed);
                    if level == prev {
                        continue;
                    }
                    let free_gb = free / (1024 * 1024 * 1024);
                    let level_str = match level {
                        2 => "critical",
                        1 => "warn",
                        _ => "ok",
                    };
                    let msg = format!(
                        "磁盘剩余空间水位变化: {level_str}（剩 {free_gb} GB，warn<{warn_gb} GB，critical<{critical_gb} GB）"
                    );
                    *detail_for_loop.lock() = format!("剩 {free_gb} GB");
                    hub_for_disk.publish(
                        "system-alert",
                        serde_json::json!({
                            "kind": "disk_watermark",
                            "level": level_str,
                            "free_gb": free_gb,
                            "warn_gb": warn_gb,
                            "critical_gb": critical_gb,
                            "message": msg,
                        }),
                    );
                    if level == 2 {
                        warn!("[disk-watermark] {msg}");
                    } else {
                        info!("[disk-watermark] {msg}");
                    }
                }
            });
            info!(
                "[Gateway] Disk watermark watchdog started (warn<{warn_gb}GB, critical<{critical_gb}GB, every {interval_secs}s)"
            );
        }
        // 降级写入面 /ready 可见（不判不就绪——写失败是降级不是宕机；
        // 恒开，与磁盘水位开关无关）。
        health_server.register_check("degraded_writes", {
            Box::new(|| {
                let snap = nemesis_utils::degraded::snapshot();
                if snap.is_empty() {
                    (true, "ok".to_string())
                } else {
                    let summary: Vec<String> = snap
                        .iter()
                        .map(|d| format!("{} ×{}", d.kind, d.count))
                        .collect();
                    (true, format!("degraded: {}", summary.join(", ")))
                }
            })
        });
        // 装配块（批）：security × compliance 双闸
        //（批 0 编译裁剪 2026-12-06）——事件流/处置联动/基线循环/行为基线
        // 消费 nemesis-security compliance 射程模块（alert/baseline/
        // behavior）与 security_response（同双闸）。security-only 组合下
        // 整块缺席（alert emit 点骑行 shim 恒静默）；降级泵在本块外恒开。
        #[cfg(all(feature = "security", feature = "compliance"))]
        {
            let alerts_cfg = cfg
                .security
                .as_ref()
                .and_then(|s| s.alerts.clone())
                .unwrap_or_default();
            nemesis_security::alert::configure(
                &alerts_cfg,
                common::workspace_path(&home)
                    .join("logs")
                    .join("security_alerts"),
            );
            let hub_for_alert = web_server.event_hub().clone();
            nemesis_security::alert::register_outlet(
                "sse",
                Arc::new(move |event: &nemesis_security::SecurityAlertEvent| {
                    hub_for_alert.publish(
                        "security_alert",
                        serde_json::to_value(event).unwrap_or_default(),
                    );
                }),
            );
            // 拦截处置闭环批2：mail 出口——告警事件直写 mail 插件档案库
            // （security 分库 .eml，与框架无关且框架无法抹除的证据面，
            // 用户裁定）。handle 缺席 = 静默跳过（静态槽派发时读取，热
            // 装载成功后自动开始记录）；record 失败单条 warn 尽力而为。
            nemesis_security::alert::register_outlet(
                "mail",
                Arc::new(|event: &nemesis_security::SecurityAlertEvent| {
                    crate::mail::gateway_alert_mail::deliver(event);
                }),
            );
            let hub_for_digest = web_server.event_hub().clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    if !terminal_loop_tick(terminal_cancel_token(), tick.tick()).await {
                        break;
                    }
                    for d in nemesis_security::alert::take_pending_digests() {
                        hub_for_digest.publish(
                            "security_alert_digest",
                            serde_json::to_value(&d).unwrap_or_default(),
                        );
                        warn!(
                            "[security-alert] digest outlet={} suppressed={} last={}: {}",
                            d.outlet, d.suppressed, d.last_kind, d.last_summary
                        );
                    }
                }
            });
            // 处置联动执行器（批一）：pre-rule tap 消费告警事件
            //（内置规则只放 critical，HIGH 级触发面默认无规则命中——执行器
            // 自带 enabled/阈值/窗口闸）。缺省全关（config
            // security.response.enabled）。槽族：cluster 晚绑槽（身份事件
            // 时刻现解析，cluster 动态 start/stop）+ 出站 DLP 槽同源（审计
            // 链追加面 = security plugin 单例，Step 9b 已回填）。
            // （模块闸 = 本块闸：security × compliance 双闸，批 0 编译裁剪）
            crate::security::security_response::install(
                config_path.clone(),
                common::workspace_path(&home),
                #[cfg(feature = "board")]
                board_store.clone(),
                #[cfg(feature = "cluster")]
                bridge_cluster_slot.clone(),
                ctx.skills_loader_arc.clone(),
                ctx.outbound_dlp_slot.clone(),
            );
            // 环境基线核查循环（批二 2026-12-05）：启动延迟 15s 首跑
            //（等 web/cluster 端口 bind——装配点早于 Step 17 web 启动，不宽限
            // 会假警「声明端口未监听」）+ 周期循环（缺省 24h；0=缺省）。
            // enabled=false 两路都不跑；WSAPI/CLI manual 不受闸（显式意志）。
            // raw config 每轮现读（config.json 编辑热生效，与 tier 每轮重读
            // 同纪律）；WARN 偏离经 run_baseline 内部漏斗接入 #53 事件流。
            {
                let baseline_cfg =
                    nemesis_config::BaselineConfig::read_from(&config_path).unwrap_or_default();
                if baseline_cfg.enabled {
                    let b_home = home.clone();
                    let b_ws = common::workspace_path(&home);
                    let b_cfg_path = config_path.clone();
                    let interval = baseline_cfg.effective_interval_secs();
                    info!(
                        "[Gateway] Security baseline checker started (first run in 15s, interval {interval}s)"
                    );
                    tokio::spawn(async move {
                        let mut first_run = true;
                        loop {
                            if !terminal_loop_tick(
                                terminal_cancel_token(),
                                tokio::time::sleep(std::time::Duration::from_secs(if first_run {
                                    15
                                } else {
                                    interval
                                })),
                            )
                            .await
                            {
                                break;
                            }
                            let trigger = if first_run {
                                first_run = false;
                                "startup"
                            } else {
                                "periodic"
                            };
                            // BUG-20261221-028：read_config_string 剥 BOM
                            //（裸读时记事本 BOM → Null → 基线配置静默丢；
                            // 同函数 :859 read_from 漏斗臂同源纪律）。
                            let raw = read_baseline_raw(&b_cfg_path);
                            #[cfg(feature = "sandbox")]
                            let probe: Option<
                                Box<nemesis_security::baseline::SandboxProbe>,
                            > = {
                                let hp = b_home.clone();
                                Some(Box::new(move || {
                                    let (s, d) = nemesis_sandbox::baseline_probe(&hp);
                                    (
                                        nemesis_security::baseline::CheckStatus::from_str_lossy(s),
                                        d,
                                    )
                                }))
                            };
                            #[cfg(not(feature = "sandbox"))]
                            let probe: Option<
                                Box<nemesis_security::baseline::SandboxProbe>,
                            > = None;
                            let ws = b_ws.clone();
                            let hm = b_home.clone();
                            let run = tokio::task::spawn_blocking(move || {
                                nemesis_security::baseline::run_baseline(
                                    &ws,
                                    &hm,
                                    &raw,
                                    trigger,
                                    probe.as_deref(),
                                )
                            })
                            .await;
                            match run {
                                Ok(r) => info!(
                                    "[security-baseline] {} 轮完成: pass={} warn={} fail={} info={}",
                                    trigger,
                                    r.summary.pass,
                                    r.summary.warn,
                                    r.summary.fail,
                                    r.summary.info
                                ),
                                Err(e) => warn!("[security-baseline] 执行任务中断: {e}"),
                            }
                        }
                    });
                } else {
                    info!(
                        "[Gateway] Security baseline checker disabled (security.baseline.enabled=false)"
                    );
                }
            }
            // 行为统计基线循环（2026-12-05）：审计链 → 7 天滚动基线
            // → 阈值偏离告警。启动延迟 60s 首跑（启动期审计链尚在积累，且
            // 避开装配 IO 风暴——样本闸只防告警不省 IO）+ 周期循环（缺省
            // 1h；0=缺省）。enabled=false 两路都不跑；WSAPI/CLI manual 不受
            // 闸（显式意志）。阈值配置每轮现读（config.json 编辑热生效）；
            // 偏离经 run_behavior_baseline 内部接入 #53 事件流（Medium——
            // 内置规则只放 critical，默认部署只进报告）。
            {
                let bb_cfg = nemesis_config::BehaviorBaselineConfig::read_from(&config_path)
                    .unwrap_or_default();
                if bb_cfg.enabled {
                    let b_ws = common::workspace_path(&home);
                    let b_cfg_path = config_path.clone();
                    let interval = bb_cfg.effective_interval_secs();
                    info!(
                        "[Gateway] Behavior baseline analyzer started (first run in 60s, interval {interval}s)"
                    );
                    tokio::spawn(async move {
                        let mut first_run = true;
                        loop {
                            if !terminal_loop_tick(
                                terminal_cancel_token(),
                                tokio::time::sleep(std::time::Duration::from_secs(if first_run {
                                    60
                                } else {
                                    interval
                                })),
                            )
                            .await
                            {
                                break;
                            }
                            let trigger = if first_run {
                                first_run = false;
                                "startup"
                            } else {
                                "periodic"
                            };
                            let cfg =
                                nemesis_config::BehaviorBaselineConfig::read_from(&b_cfg_path)
                                    .unwrap_or_default();
                            // 用户维度与全局共用同一份配置快照（先克隆——
                            // cfg 随第一个闭包 move）。
                            let cfg_u = cfg.clone();
                            let ws = b_ws.clone();
                            let run = tokio::task::spawn_blocking(move || {
                                nemesis_security::behavior::run_behavior_baseline(
                                    &ws, trigger, &cfg,
                                )
                            })
                            .await;
                            match run {
                                Ok(r) => info!(
                                    "[behavior-baseline] {} 轮完成: baseline_total={} today={} deviations={} immature={}",
                                    trigger,
                                    r.baseline.total,
                                    r.today.total,
                                    r.deviations.len(),
                                    r.baseline_immature
                                ),
                                Err(e) => warn!("[behavior-baseline] 执行任务中断: {e}"),
                            }
                            // UEBA：同一 tick 顺序跑用户维度切片（同一份链
                            // 家族读取的进程外重复成本可忽略——链文件已在 OS 页
                            // 缓存；同 trigger 同报告目录族）。
                            let ws = b_ws.clone();
                            let run_u = tokio::task::spawn_blocking(move || {
                                nemesis_security::behavior::run_user_behavior_baseline(
                                    &ws, trigger, &cfg_u,
                                )
                            })
                            .await;
                            match run_u {
                                Ok(r) => info!(
                                    "[user-behavior-baseline] {} 轮完成: users={} deviations={} truncated={}",
                                    trigger,
                                    r.users_analyzed,
                                    r.users.iter().map(|u| u.deviations.len()).sum::<usize>(),
                                    r.truncated
                                ),
                                Err(e) => warn!("[user-behavior-baseline] 执行任务中断: {e}"),
                            }
                        }
                    });
                } else {
                    info!(
                        "[Gateway] Behavior baseline analyzer disabled (security.behavior_baseline.enabled=false)"
                    );
                }
            }
        }
        // 降级泵：恒开（登记表空转成本 ≈ 一次空锁）。interval 首 tick 立即
        // 到达，登记表为空，零告警。
        {
            let hub_for_degraded = web_server.event_hub().clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                    // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                    if !terminal_loop_tick(terminal_cancel_token(), tick.tick()).await {
                        break;
                    }
                    for d in nemesis_utils::degraded::take_pending() {
                        hub_for_degraded.publish(
                            "system-alert",
                            serde_json::json!({
                                "kind": "degraded_write",
                                "degraded": d,
                            }),
                        );
                        warn!("[degraded-write] {} ×{}: {}", d.kind, d.count, d.detail);
                    }
                }
            });
        }
    }

    // Step 16: Start outbound dispatch (bus outbound → WebSocket sessions)
    //  MSG: 目前这里暂不需要了，因为我们通过主通道直接来收发 web 消息了
    //let dispatch_bus = bus.clone();
    //let dispatch_session_mgr = web_server.session_manager().clone();
    //let dispatch_handle = tokio::spawn(async move {
    //    nemesis_web::server:dispatch_outbound(dispatch_bus, dispatch_session_mgr).await;
    //});
    //info!("[Gateway] Outbound dispatch started");

    // Step 17: Start WebServer in background
    let web_shutdown_rx = svc_mgr.subscribe_shutdown();
    let (bound_tx, bound_rx) = tokio::sync::oneshot::channel::<std::net::SocketAddr>();

    // Create internal command channel (web handler → gateway logic)
    let (internal_cmd_tx, internal_cmd_rx) =
        tokio::sync::mpsc::channel::<nemesis_web::internal::InternalCommand>(16);
    web_server.set_internal_cmd_tx(internal_cmd_tx);

    // 在 web server 接受请求之前，按 config.voice.json 自动初始化已启用的语音引擎
    // （STT/TTS/speaker）。这样 dashboard 查 engine_status 拿到的就是真值，前端 chat
    // 页一次询问即可正确反映按钮可用状态，无需轮询。
    #[cfg(feature = "voice")]
    {
        nemesis_web::handlers::voice::init_engines_from_config(&home.join("workspace")).await;
    }

    let web_session_manager = web_server.session_manager().clone();

    let web_handle = tokio::spawn(async move {
        if let Err(e) = web_server
            .start_with_shutdown(web_shutdown_rx, Some(bound_tx))
            .await
        {
            error!("[Gateway] Web server error: {}", e);
        }
    });
    info!(
        "[Gateway] Web server starting on {}:{}",
        web_bind_host, web_port
    );

    // Wait for the actual bound address (sent immediately after TcpListener::bind)
    let real_port: i64 = match bound_rx.await {
        Ok(addr) => {
            info!("[Gateway] Web server bound to {}", addr);
            // 桌宠统一通道反连（2026-12-25 批 B1）：以**真实监听地址**发布
            // 反连配置 desktop-pet.ws.json——bind 带端口走查且支持端口 0，
            // 配置端口 ≠ addr.port() 是常态路径，配置里的 ws URL 只认 bind
            // 结果。桌面通道禁用 = 未装配 = no-op；写失败只 warn（pet 侧
            // 持续退避重读文件，gateway 不被可选件绑架）。
            #[cfg(feature = "channels-desktoppet")]
            if let Err(e) = crate::pet_hub::publish_pet_link(addr) {
                warn!("[Gateway] 桌宠反连配置发布失败（桌宠反连不可用）: {e}");
            }
            // Swarm：对外资产基址落槽。（结构修复）：
            // ① 只在 socket 真实监听所有网卡（unspecified 绑定）时广告 LAN
            //   IP；回环绑定如实广告 127.0.0.1——回环绑定 + 广告 LAN IP =
            //   承诺不可达 URL（病灶）。
            // ② LAN IP 的选择走集群注册表网段匹配（select_advertised_lan_ip
            //   ，static peers 此时已入表），并挂 30s 自愈任务——UDP 发现的
            //   peer 稍后入表、多重网卡/DHCP 换 IP 都自动跟随，bundle 重签
            //   即走 HTTP 老路。
            #[cfg(all(feature = "board", feature = "cluster"))]
            {
                let lan_ip = cluster_adapter
                    .as_ref()
                    .and_then(|ca| select_lan_ip_for_advertisement(ca.cluster()));
                let host = advertise_host_for(addr.ip(), lan_ip);
                let base_url = format!("http://{host}:{}", addr.port());
                board_asset_url_slot.set(base_url.clone());
                // 落盘一份：board_asset 工具 publish 时读取（跨进程一致）。
                let url_path =
                    nemesis_path::resolve_asset_node_url_path_in_workspace(&home.join("workspace"));
                if let Some(parent) = url_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                // BUG-20261119-180：URL/node id 是 board_asset publish /
                // delivery 签发 bundle 的落盘缓存，裸写撕裂 = 拿错地址直到
                // heal/重启。改走原子写（与 gateway.json 同面同口径）。
                if let Err(e) = nemesis_utils::write_file_atomic(
                    &url_path.to_string_lossy(),
                    base_url.as_bytes(),
                    0o644,
                ) {
                    warn!("[Gateway] asset node url persist failed: {}", e);
                }
                // 本节点集群 node_id 同拍落盘：publish / delivery 内联存档
                // 签发 bundle 时读入 node_id 字段（RPC 兜底寻址）。取
                // take() 前抢好的 cluster 副本（refs 槽已被消耗恒 None）。
                let id_path =
                    nemesis_path::resolve_asset_node_id_path_in_workspace(&home.join("workspace"));
                let self_node_id = cluster_arc_ref
                    .as_ref()
                    .map(|c| c.node_id().to_string())
                    .unwrap_or_default();
                if let Err(e) = nemesis_utils::write_file_atomic(
                    &id_path.to_string_lossy(),
                    self_node_id.as_bytes(),
                    0o644,
                ) {
                    warn!("[Gateway] asset node id persist failed: {}", e);
                }

                // 本地资产缓存体检（后台，不阻塞 bind 报告
                // ——大资产逐个重算 sha256 可能秒级以上）。磁盘漂移的实体
                // 隔离为 `<ref>.corrupt`，防坏实体经 HTTP 分发给拉取方（拉
                // 取侧本有 sha256 闸，这里是源头侧的同源防线）。DB 缺席 =
                // 无看板常态，诚实 (0,0)。
                let verify_home = home.clone();
                tokio::task::spawn_blocking(move || {
                    let tool = crate::board::asset_tool::BoardAssetTool::new(
                        verify_home.join("workspace"),
                    );
                    // 崩溃孤儿 .part 先清（横扫四轮）：进行中的下载 mtime
                    // 新鲜不受影响，残留按 24h 闸摘除后再做实体核验。
                    let stale_parts =
                        tool.sweep_stale_parts(crate::board::asset_tool::PART_STALE_TTL);
                    match tool.verify_cached_assets() {
                        Ok((checked, quarantined)) if quarantined > 0 => {
                            warn!(
                                "[Gateway] Board asset cache verify: {checked} checked, \
                                 {quarantined} quarantined as .corrupt (sha256 drift)"
                            );
                        }
                        Ok((checked, _)) if checked > 0 => {
                            info!(
                                "[Gateway] Board asset cache verify: {checked} checked, all match"
                            );
                        }
                        Ok(_) => {}
                        Err(e) => {
                            warn!("[Gateway] Board asset cache verify skipped: {e}");
                        }
                    }
                    if stale_parts > 0 {
                        info!(
                            "[Gateway] Board asset cache: {stale_parts} stale .part swept \
                             (crash orphans, 24h gate)"
                        );
                    }
                });

                // 资产盘点快照周期刷新（#11+#6–10 AI-BOM）：启动即刷
                // 一次 + 每 `assets.inventory_refresh_secs` 刷一次（0 = 只
                // 启动一次）。跑在 web bind 之后——RUNNING_APP_STATE 在
                // start() 内先于 bind 落槽，此处 running_app_state() 必有
                // 句柄。刷新失败只 WARN（快照是投影非真相源；WSAPI
                // assets.* 调用侧恒即时重建）。停机走 terminal_loop_tick
                // 家族纪律（BUG-20261115-023 同款终态令牌等待点）。
                let assets_interval_secs = cfg
                    .assets
                    .as_ref()
                    .map(|a| a.inventory_refresh_secs)
                    .unwrap_or(300);
                tokio::spawn(async move {
                    loop {
                        match nemesis_web::server::running_app_state() {
                            Some(state) => match state.workspace.clone() {
                                // workspace 缺席 = 诚实跳过本轮（不拿空串出
                                // 假清单），落回循环底部的间隔等待。
                                None => warn!(
                                    "[Gateway] assets inventory: workspace unknown, refresh skipped"
                                ),
                                Some(ws) => {
                                    let h = state.home.clone();
                                    let res = tokio::task::spawn_blocking(move || {
                                        nemesis_web::handlers::assets::build_and_write_snapshot(
                                            &state,
                                            &ws,
                                            h.as_deref(),
                                        )
                                    })
                                    .await;
                                    match res {
                                        Ok(Ok(path)) => info!(
                                            "[Gateway] assets inventory snapshot refreshed: {path}"
                                        ),
                                        Ok(Err(e)) => warn!(
                                            "[Gateway] assets inventory snapshot refresh failed: {e}"
                                        ),
                                        Err(e) => warn!(
                                            "[Gateway] assets inventory snapshot refresh task failed: {e}"
                                        ),
                                    }
                                }
                            },
                            None => {
                                warn!(
                                    "[Gateway] assets inventory: web state unavailable, refresh skipped"
                                );
                            }
                        }
                        if assets_interval_secs == 0 {
                            break;
                        }
                        // BUG-20261227-079（BUG-20261116-001 同族）：巨值配置
                        // 直喂 interval() 会被 tokio safe_delay 静默钳 30 年
                        // （ticker 停摆）——0=关哨兵闸在上方，非 0 值钳 30 天
                        // 上界诚实退化。
                        let mut tick = tokio::time::interval(std::time::Duration::from_secs(
                            crate::common::bounded_tick_interval_secs(assets_interval_secs, 1),
                        ));
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        tick.tick().await; // interval 首 tick 立即返回——消费掉
                        if !terminal_loop_tick(terminal_cancel_token(), tick.tick()).await {
                            break;
                        }
                    }
                });

                // 自愈：每 30s 按最新注册表重算对外基址，变化才更新槽与
                // 落盘（UDP 发现的 peer 入表 / 本机 IP 变化后 bundle 广告
                // 自动修正）。槽是可更新句柄（AdvertisedUrl），刷新无碍
                // dispatch 签发链。
                let heal_slot = board_asset_url_slot.clone();
                let heal_home = home.clone();
                let heal_port = addr.port();
                let heal_adapter = cluster_adapter.clone();
                tokio::spawn(async move {
                    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
                    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    ticker.tick().await; // 首个 tick 立即返回，跳过（bind 刚算过）
                    loop {
                        // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                        // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                        if !terminal_loop_tick(terminal_cancel_token(), ticker.tick()).await {
                            break;
                        }
                        let Some(ref ca) = heal_adapter else {
                            continue;
                        };
                        let cluster = ca.cluster();
                        if !cluster.is_running() {
                            continue;
                        }
                        let host = select_lan_ip_for_advertisement(cluster)
                            .unwrap_or_else(|| "127.0.0.1".to_string());
                        let base_url = format!("http://{host}:{heal_port}");
                        if heal_slot.get().as_deref() == Some(base_url.as_str()) {
                            continue;
                        }
                        heal_slot.set(base_url.clone());
                        let url_path = nemesis_path::resolve_asset_node_url_path_in_workspace(
                            &heal_home.join("workspace"),
                        );
                        if let Some(parent) = url_path.parent() {
                            let _ = std::fs::create_dir_all(parent);
                        }
                        // heal_slot 内存态已生效，盘上缓存写失败 WARN 留痕（横扫
                        // 族 C 四轮，2026-11-06）——重启后回读旧值重 heal。
                        // BUG-20261119-180：与 bind 拍同面，原子写防撕裂。
                        if let Err(e) = nemesis_utils::write_file_atomic(
                            &url_path.to_string_lossy(),
                            base_url.as_bytes(),
                            0o644,
                        ) {
                            tracing::warn!(
                                "[Gateway] Asset base url cache write failed ({}): {e}",
                                url_path.display()
                            );
                        }
                        info!(
                            "[Gateway] Asset base url healed: {base_url} (cluster registry changed)"
                        );
                    }
                });
            }
            addr.port() as i64
        }
        Err(_) => {
            // oneshot 发送端被 drop = web 任务在报告绑定地址前就退出（典型：
            // build_router panic——panic 只落 stderr，error! 臂都到不了）。
            // 此时 web 完全不可用，绝不是"退回 config 端口还能服务"，
            // 必须 error 级别如实告警（路由 panic 事故教训）。
            error!(
                "[Gateway] Web server task exited without reporting a bound address; \
                 web UI/API are NOT serving (check stderr for a task panic)"
            );
            web_port
        }
    };

    // Update gateway state with actual web port
    {
        let state_path =
            nemesis_path::resolve_gateway_state_path_in_workspace(&common::workspace_path(&home));
        let state_json = serde_json::json!({
            "pid": std::process::id(),
            "web_host": web_display_host,
            "web_port": real_port,
        });
        // BUG-20261119-180：与启动拍同面——跨进程发现链真相源走原子写。
        if let Err(e) = nemesis_utils::write_file_atomic(
            &state_path.to_string_lossy(),
            state_json.to_string().as_bytes(),
            0o644,
        ) {
            warn!("[Gateway] Failed to update gateway state: {}", e);
        } else {
            info!("[Gateway] Gateway state updated: port={}", real_port);
        }
    }

    // 反向桥客户端 spawn（goal）：web server real_port 已确定——
    // conn 泵 dial 127.0.0.1:<real_port>。旁路任务（内部自重连、全部失败
    // 路径只打日志），spawn 即不管，不影响主流程。`--relay` 纯中继不经过
    // 此路径（run_relay 独立启动，无客户端语义）。
    if let Some(client) = bridge_client_launch {
        // 二期（设备侧）：hello 携带本机集群身份（hub 据此把本机
        // 注册进 registry 同权组网）。cluster rpc_port==0（RPC server 未
        // 启动）= None——纯隧道设备语义；feature 关同。
        #[cfg(feature = "cluster")]
        let bridge_cluster_identity = bridge_cluster_slot.get().and_then(|c| {
            let rpc_port = c.rpc_port();
            if rpc_port == 0 {
                None
            } else {
                Some(nemesis_web::relay::BridgeClusterIdentity {
                    node_id: c.node_id().to_string(),
                    name: c.node_name(),
                    role: c.role(),
                    category: c.category(),
                    tags: c.tags(),
                    capabilities: c.local_capabilities(),
                    node_type: c.node_type().to_string(),
                    rpc_port,
                    addresses: c.get_all_local_ips(),
                    professions: c.professions(),
                    tier: c.tier(),
                })
            }
        });
        #[cfg(not(feature = "cluster"))]
        let bridge_cluster_identity: Option<nemesis_web::relay::BridgeClusterIdentity> = None;
        // 二期（设备侧）：桥 RPC 枢纽——RpcClient 桥出口（经桥上行发
        // 请求给 hub）+ 下行 cluster_rpc 分流（response 唤醒 pending / request
        // 喂本地 RPC 链）。与身份快照同闸（rpc_port==0 = 无本地 RPC server，
        // 桥 RPC 无意义）；bridge.client 未启用时 uplink 恒空 = bridge_online
        // false = 仲裁纯直连（一期行为零变化，装配无害）。
        #[cfg(feature = "cluster")]
        let device_bridge_rpc = bridge_cluster_slot.get().and_then(|c| {
            if c.rpc_port() == 0 {
                return None;
            }
            let rpc_server = c.rpc_server()?.clone();
            let rpc_client = c.rpc_client_arc()?;
            let dev = std::sync::Arc::new(crate::cluster::bridge_rpc::DeviceBridgeRpc::new(
                rpc_server,
                c.node_id().to_string(),
                // 三期：member_sync 成员合并进本地 registry（桥成员
                // 表的 registry 面）。
                Some(c.clone()),
            ));
            rpc_client.set_bridge_transport(dev.clone());
            Some(dev)
        });
        #[cfg(not(feature = "cluster"))]
        let device_bridge_rpc: Option<crate::cluster::bridge_client::BridgeRpcHandle> = None;
        crate::cluster::bridge_client::spawn(crate::cluster::bridge_client::BridgeClientParams {
            relay_url: client.relay_url,
            token: client.token,
            node_id: crate::cluster::bridge_client::hostname_node_id(),
            name: crate::cluster::bridge_client::hostname(),
            version: crate::common::VERSION_INFO.version.to_string(),
            web_port: real_port as u16,
            access_token: client.access_token,
            cluster_identity: bridge_cluster_identity,
            bridge_rpc: device_bridge_rpc,
        });
    }

    // Step 17: HealthServer is started by BotService (svc_mgr.start_bot() below)
    // via start_services() → services.health.start(). No separate spawn needed here.
    info!(
        "[Gateway] Health server will be started by bot service on {}:{}",
        health_display_host, cfg.gateway.port
    );

    Ok(ServicesWiring {
        #[cfg(feature = "health")]
        health_server,
        health_display_host,
        svc_mgr,
        web_handle,
        web_session_manager,
        real_port,
        internal_cmd_rx,
    })
}

/// 读 config.json 原始 JSON 供 baseline 配置（read_config_string 剥 BOM；
/// 坏文件 = Null 维持原降级语义）。BUG-20261221-028：裸读时记事本 BOM →
/// Null → 基线配置静默丢，同函数 BehaviorBaselineConfig::read_from
/// 漏斗臂同源纪律。cfg 同消费点（:660 all(security, compliance) 块——
/// compliance 默认关，缺闸 = 默认构建 dead_code）。
#[cfg(all(feature = "security", feature = "compliance"))]
fn read_baseline_raw(config_path: &std::path::Path) -> serde_json::Value {
    nemesis_utils::fsutil::read_config_string(config_path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .unwrap_or(serde_json::Value::Null)
}

#[cfg(test)]
mod cov_tests;
