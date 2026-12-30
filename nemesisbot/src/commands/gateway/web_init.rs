// ---------------------------------------------------------------------------
// PB-3 Web/Channel 装配（计划）：段（计划口径原 3969–4417）整体
// 迁入 `init_web`——WebServer 构建、CORS、relay 服务端装配（桥 hub 侧身份
// sink / 帧枢纽 / 成员快照）、桥客户端身份注入、ChannelManager 全 Channel
// 初始化与 dispatch loop。原文自 run() 逐字迁入，仅四处机械改写：fn 体包
// 裹、ctx 三件影子重绑（home/cfg/bus）、cluster wiring 二件影子重绑、末尾
// WebWiring 构造。
//
// WebWiring 字段 = 实测逃逸本块的完整集合（六项全无门）：web_server
// （PB-4 event_hub + PB-6 set_* 链 + real_port）、enabled_channels（PB-4
// SharedResources；PB-7 另建同名计数局部属独立语义非本值）、web_bind_host
// / web_display_host / web_port（PB-5 广播 + PB-6 listen/URL + PB-7 展示）、
// bridge_client_launch（PB-7 Step 17 出站连接 spawn）。
//
// 跨 cfg 参数：body 内 cluster 二件消费均在 cfg(cluster) 门内
// （web_cluster_starts 双臂对 + bridge hub 装配），not(cluster) 组合下参数
// 无消费者——fn 级 cfg_attr allow(unused_variables)（Phase A
// advertise_host_for 同款形态），参数本体保持无门使调用点单行。
//
// 块内不变量随块内聚：channel_manager 以 Arc 存入 WebWiring.channel_manager
// 交 init_services 延迟启动（BUG-20261119-194：start_all 必须晚于 agent 的
// bus inbound 订阅——Step 14b 之后；init_web 内启动会打开「通道 polling
// 先拉积压 → publish 时零订阅者 = 永久丢失」窗口，telegram offset 先推进
// 使丢失不可重拉）。dispatch loop / sweeper / 通道任务各自持 Arc，wiring
// 生命周期结束后 manager 仍存活；relay 模式不经此路径（run_relay 独立轻量
// 启动）的语义注释随块保留。
// ---------------------------------------------------------------------------

use std::sync::Arc;

use anyhow::Result;
use tracing::{info, warn};

use super::web_bind_and_display_hosts;
use super::{ClusterWiring, GatewayCtx};
use crate::common;

/// PB-3 产物 struct。全字段无门：web/channel 装配在所有 feature
/// 组合下恒走（仅内部 cluster 挂件随门摘除）。
pub(crate) struct WebWiring {
    pub web_server: nemesis_web::server::WebServer,
    pub enabled_channels: Vec<String>,
    pub web_bind_host: String,
    pub web_display_host: String,
    pub web_port: i64,
    pub bridge_client_launch: Option<nemesis_config::BridgeClientConfig>,
    /// BUG-20261119-194：manager 句柄交 init_services——`start_all` 推迟
    /// 到 Step 14b（agent 订阅 bus inbound）之后调用。此前 init_web 内
    /// 即时 start_all + `mem::forget`，通道 polling（telegram 等）在 agent
    /// 订阅存在前就开始拉停机积压，publish 进零订阅者的 broadcast = 静默
    /// 永久丢失。此后存活链：run() 内 wiring 存活至 init_services；其后
    /// dispatch loop / sweeper / 各通道任务持有 Arc 克隆保活。
    pub channel_manager: Arc<nemesis_channels::manager::ChannelManager>,
}

/// WebServer + ChannelManager 装配（计划）。WebServer 早建以向
/// WebChannel 注入 SessionManager；ChannelManager init / dispatch loop /
/// 通道**注册**在本函数内完成——通道**启动**（start_all）推迟到
/// init_services Step 14b 之后（见 WebWiring.channel_manager 字段注释）。
#[cfg_attr(not(feature = "cluster"), allow(unused_variables))]
pub(crate) async fn init_web(ctx: &GatewayCtx, cluster: &ClusterWiring) -> Result<WebWiring> {
    // ctx 影子重绑（同款）：块内原文引用局部名不变，所有权拓扑不变。
    let home = ctx.home.clone();
    let cfg = ctx.cfg.clone();
    let bus = ctx.bus.clone();
    // cluster wiring 影子：消费点均在 cfg(cluster) 门内，影子随门。
    #[cfg(feature = "cluster")]
    let cluster_should_start = cluster.cluster_should_start;
    #[cfg(feature = "cluster")]
    let bridge_cluster_slot = cluster.bridge_cluster_slot.clone();

    //
    // 变基注记：origin/main 并入 SEC-001 控制面凭据启动闸
    // （web + websocket 双监听面，common::ensure_control_plane_credential）——
    // 本体随之携带（run() PB-3 区原文含闸逐字迁入）。
    // Create ChannelManager and wire it.
    // Mirrors Go's bot_service.go:333-344: create ChannelManager, register channels,
    // start dispatch loop, call agentLoop.SetChannelManager().

    // Create WebServer early so we can inject SessionManager into WebChannel.
    // 绑定地址与展示地址分离（见 web_bind_and_display_hosts）——集群
    // 场景 0.0.0.0 如实绑定所有网卡，资产 bundle 广告的 LAN IP 才为真。
    #[cfg(feature = "cluster")]
    let web_cluster_starts = cluster_should_start;
    #[cfg(not(feature = "cluster"))]
    let web_cluster_starts = false;
    let (web_bind_host, web_display_host) =
        web_bind_and_display_hosts(&cfg.channels.web.host, web_cluster_starts);
    // SEC-001：引导态凭据（空/默认令牌）只允许守护回环控制面——非回环绑定
    // + 引导值 = 拒绝启动并指引补凭据（见 common::ensure_control_plane_credential）。
    // web 通道（/ws）与 web server（/api）共用本监听与同一原始 token 值，
    // 此处一闸双护。
    common::ensure_control_plane_credential(
        &web_bind_host,
        &cfg.channels.web.auth_token,
        "channels.web.auth_token",
    )
    .map_err(anyhow::Error::msg)?;
    // SEC-001：websocket 通道是独立监听面（host 原样生效，无 0.0.0.0→回环
    // 翻译），同机制同闸。
    if cfg.channels.websocket.enabled {
        common::ensure_control_plane_credential(
            &cfg.channels.websocket.host,
            &cfg.channels.websocket.auth_token,
            "channels.websocket.auth_token",
        )
        .map_err(anyhow::Error::msg)?;
    }
    let web_port = cfg.channels.web.port;
    // CORS 三态（hardening）：development_mode → 显式 allow-all；
    // 显式 origin 列表 → 生产层；配置缺失/加载失败 → restrictive（同源限定，
    // fail-closed——旧「空列表 = allow-all」缺省把配置缺失静默变成 `*`）。
    // dashboard 与 API 同源服务，restrictive 不影响内建流。
    // 2026-11-08：manager 实例不再读完即弃——Arc 保留注入 WebServer，
    // cors.* WSAPI（list/add/remove/toggle）真实现消费同一实例（与 CLI
    // commands/cors.rs 同源；CorsLayer 仍启动时静态构建，改配置需重启生效）。
    let (cors_origins, cors_allow_all, cors_manager) = {
        let cors_path = common::cors_config_path(&home);
        if cors_path.exists() {
            match nemesis_web::cors::CORSManager::new(&cors_path) {
                Ok(mgr) => {
                    let mgr_cfg = mgr.config();
                    if mgr_cfg.development_mode {
                        info!("[Gateway] CORS: development_mode enabled, allowing all origins");
                        (vec![], true, Some(std::sync::Arc::new(mgr)))
                    } else {
                        let origins = mgr.list_origins();
                        info!(
                            "[Gateway] CORS: loaded {} allowed origins from {}",
                            origins.len(),
                            cors_path.display()
                        );
                        (origins, false, Some(std::sync::Arc::new(mgr)))
                    }
                }
                Err(e) => {
                    warn!(
                        "[Gateway] Failed to load CORS config: {} — CORS stays restrictive (same-origin only)",
                        e
                    );
                    (vec![], false, None)
                }
            }
        } else {
            // 配置缺失不惰性创建 manager（CLI `cors add` 才落默认文件）；
            // WSAPI cors.* 走 None 诚实报错，与 restrictive 启动态一致。
            (vec![], false, None)
        }
    };
    let static_files = crate::embedded::resolve_static_files();
    let web_config = nemesis_web::server::WebServerConfig {
        listen_addr: format!("{}:{}", web_bind_host, web_port),
        // vault：auth_token 支持 vault:/env:/yaml: 引用（web server
        // 侧与 web channel 侧同源解析，两处比较值一致）。鉴权验证类字段：
        // 解析失败回一次性随机 token（fail-closed，绝不静默回空串关鉴权）。
        auth_token: crate::common::resolve_auth_token_or_random(
            &cfg.channels.web.auth_token,
            "channels.web.auth_token",
        ),
        cors_origins,
        cors_allow_all,
        ws_path: "/ws".to_string(),
        workspace: Some(home.join("workspace").to_string_lossy().to_string()),
        home: Some(home.to_string_lossy().to_string()),
        version: crate::common::VERSION_INFO.version.to_string(),
        static_dir: None,
        static_files: Some(static_files),
        index_file: "index.html".to_string(),
    };
    let mut web_server = nemesis_web::server::WebServer::new(web_config);
    // BUG-20261205-008：bind 走查 49001 预留随 WebSocket 通道启用态走——
    // 通道禁用时 49001 是普通候选端口，显式配置的 web 端口 49001 照常
    // 尝试（不强行改写用户显式端口段）；启用时保持预留防御纵深。
    web_server.set_reserve_ws_port(cfg.channels.websocket.enabled);
    // channels.web.heartbeat_interval → WS 保活 ping 间隔（秒）。此前 server
    // 侧硬编码 30s、config 键纯装饰（BUG-20261110-055 接线）。负值截 0 后
    // 由 setter 统一回落缺省（tokio interval(0) panic 防护）；上界钳 30 天
    // （BUG-20261116-001）：i64::MAX 秒 ≈ 2920 亿年 ≫ Instant 算术界（≈584
    // 年），不钳则 ping task missed-tick panic / far_future 停摆。
    nemesis_web::websocket_handler::configure_ws_ping_interval(
        cfg.channels
            .web
            .heartbeat_interval
            .clamp(0, crate::common::MAX_TICK_INTERVAL_SECS as i64) as u64,
    );
    // CORS 管理器注入（cors.* WSAPI 真实现）：与 skins 同款 setter 形态
    // （不进 WebServerConfig——测试字面量装配面大）；None（配置缺失/加载
    // 失败）不注入，WSAPI handler 诚实报错 not connected。
    if let Some(mgr) = cors_manager {
        web_server.set_cors_manager(mgr);
    }
    // #25（W1 安全图谱批，2026-11-19）：网关流控注入。配置面
    // `security.rate_limit`（typed `RateLimitConfig`，round-trip 保留；
    // 钳制经 `settings()` 单一真相源）。
    // #2 安全分级（W2，2026-11-20）：enabled 解析走 raw resolver
    // （`resolve_rate_limit`，键缺席 → 档位缺省 standard+ 开）——**不走
    // typed 字段直读**：serde `#[serde(default)]` 把「键缺席」物化成
    // Default（enabled=false），档位联动会静默失效。钳制两面共用
    // `RateLimitConfig::settings()` 投影，行为一致。
    let raw = nemesis_utils::fsutil::read_config_string(crate::common::config_path(&home))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    let settings = nemesis_config::resolve_rate_limit(raw.as_ref());
    if settings.enabled {
        web_server.set_rate_limiter(std::sync::Arc::new(
            nemesis_web::rate_limit::GatewayRateLimiter::new(settings),
        ));
        info!(
            qps = settings.qps,
            burst = settings.burst,
            max_streams = settings.max_concurrent_streams,
            "[Gateway] rate limiting enabled for /api/*"
        );
    }
    // channels.web.session_timeout → WS 会话闲置逐出超时。此前 session 侧
    // 硬编码 3600s、config 键声明后零消费（BUG-20261116-035 接线，同 055
    // heartbeat_interval 先例）；<=0 = 不限（翻译语义在 nemesis-web 侧单一
    // 真相源 SessionManager::timeout_from_config_secs，Duration::MAX 的
    // as-i64 回绕陷阱见该函数注释）。setter 必须在 start 前调用（AppState
    // 构造时 clone 句柄），与 set_cors_manager 同一窗口。
    web_server.set_session_timeout(
        nemesis_web::session::SessionManager::timeout_from_config_secs(
            cfg.channels.web.session_timeout,
        ),
    );
    info!(
        secs = cfg.channels.web.session_timeout,
        "channels.web.session_timeout wired (0/negative = never evict)"
    );
    // 皮肤包（.nbskin）装配：目录 = exe 同级 `skins/`（与 static/ 同策略，
    // 不落 home）；激活 id = config `ui.skin`（"default"/空 = 内置皮肤）。
    // setter 注入而非 WebServerConfig 字段——后者有大量测试字面量装配，
    // 加字段即面扩大（79b49a25 教训）。`skins` feature 关（IoT
    // 裁剪）时整段不编译，config `ui.skin` 残留无害。
    #[cfg(feature = "skins")]
    {
        let skins_dir = std::env::current_exe().ok().and_then(|exe| {
            exe.parent()
                .map(|dir| dir.join("skins").to_string_lossy().to_string())
        });
        let skin_id = cfg
            .ui
            .as_ref()
            .map(|u| u.skin.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "default".to_string());
        web_server.set_skins(skins_dir.clone(), skin_id);
        // WSAPI skins handler 装配：目录 + 激活 id 共享锁句柄同源传入
        //（`set_active` 热翻的就是 router 里 SkinHost 那把锁）。
        nemesis_web::handlers::skins::set_handle(skins_dir, web_server.skin_id_handle());
    }

    // 签名验证启动自验状态注入（接入计划）：verify_policy 快照 → 只读
    // AppState 字段 → security.signature_verify_status / 前端徽标。
    if let Some(status) = signature_status_from_start_check() {
        web_server.set_signature_verify(status);
    }

    // 构建形态清单注入（system.features WSAPI 数据源）：build.rs 从
    // features.toml 解析 + CARGO_FEATURE_* env 判定真实编译态，编译期
    // include_str! 嵌入——'static 字符串直接存静态槽，无需 AppState 字段。
    nemesis_web::handlers::system::set_features_manifest(crate::embedded::FEATURES_MANIFEST_JSON);

    // chat_event_log 装配 EventHub——record/record_tool 落
    // 环时同步广播 SSE `chat.activity {session_id, seq}`，让**其他**浏览器
    // 标签/端感知到本会话有新帧（本端走 WS 实时 push，天然领先；落后端
    // 防抖全量刷新兜底）。`--relay` 纯中继路径（run_relay）无 chat 流量，
    // 不装配（未安装时 record 静默跳过广播，单测零开销）。
    nemesis_web::chat_event_log::install_event_hub(web_server.event_hub().clone());

    // chat.send 写入侧幂等键 sidecar 根装配
    // （`<workspace>/logs/session_logs/*.dedup.json`，惰性加载重启不失）。
    // 未安装 = 纯内存模式（重启后幂等窗口清零，诚实降级不报错）。
    nemesis_web::chat_dedup::install_workspace(&home.join("workspace"));

    // 反向桥中继服务端（goal：反向桥与多设备汇聚，一期）：配置了
    // bridge.server.token 才开放接入门（fail-closed）——未配置则桥路由
    // 不存在。`--relay` 纯中继不走此路径（run_relay 独立轻量启动）。
    if let Some(bridge) = &cfg.bridge {
        if !bridge.server.token.is_empty() {
            let relay_server = std::sync::Arc::new(nemesis_web::relay::RelayServer::new(
                bridge.server.token.clone(),
                true,
            ));
            relay_server.ensure_maintenance();
            // 二期（hub 侧）：正常模式全量启动 = 桥入设备注册进集群
            // registry（同权，与 UDP 发现节点一致，不降级）+ welcome 帧告知
            // hub 集群身份。identity sink 由宿主注入（relay 模块零集群依赖）；
            // cluster feature 关 = 桥退化为纯隧道语义（一期行为）。
            // `--relay` 纯中继走 run_relay 不经此路径——只转发不注册边界不动。
            #[cfg(feature = "cluster")]
            if let Some(hub_cluster) = bridge_cluster_slot.get() {
                // 身份 sink 与桥 RPC 枢纽共用同一映射表（桥链路 id ↔ 集群 id）。
                let bridge_sink = std::sync::Arc::new(
                    crate::cluster::bridge_cluster::BridgeClusterSink::new(hub_cluster.clone()),
                );
                relay_server.set_identity_sink(bridge_sink.clone());
                relay_server.set_hub_node_id(hub_cluster.node_id().to_string());
                // 二期（hub 侧）：桥帧 RPC 枢纽——设备上行 cluster_rpc
                // 喂本地 RPC 链（与 TCP 同一 handler 链），RpcClient 桥出口
                // 经 relay 下行投递（网段仲裁见 rpc/client.rs）。RPC server
                // 未启动（rpc_port==0）→ 不装配，relay 维持一期忽略语义。
                if let (Some(hub_rpc_server), Some(hub_rpc_client)) =
                    (hub_cluster.rpc_server(), hub_cluster.rpc_client_arc())
                {
                    let hub_bridge =
                        std::sync::Arc::new(crate::cluster::bridge_rpc::HubBridgeRpc::new(
                            hub_rpc_server.clone(),
                            hub_cluster.node_id().to_string(),
                            bridge_sink.clone(),
                            relay_server.clone(),
                        ));
                    relay_server.set_cluster_frame_sink(hub_bridge.clone());
                    hub_rpc_client.set_bridge_transport(hub_bridge);
                    info!("[Relay] 桥帧 RPC 枢纽已装配（上行喂本地 RPC 链 + 出口桥仲裁）");
                }
                // 三期（hub 侧）：成员表快照闭包——relay 广播
                // member_sync 时拉取（registry 摘要 + hub 自身条目；桥入
                // 成员经映射反查打 via_bridge 标）。`--relay` 不经此路径，
                // 广播回落为桥设备表摘要（relay 内建）。
                let members_cluster = hub_cluster.clone();
                let members_sink = bridge_sink.clone();
                let self_node_id = hub_cluster.node_id().to_string();
                let self_node_name = hub_cluster.node_name();
                let self_rpc_port = hub_cluster.rpc_port();
                relay_server.set_member_snapshot(std::sync::Arc::new(move || {
                    let mut members = vec![serde_json::json!({
                        "node_id": self_node_id,
                        "name": self_node_name,
                        "online": true,
                        "via_bridge": false,
                        "addresses": [],
                        "rpc_port": self_rpc_port,
                        "role": "coordinator",
                        "category": "general",
                        "capabilities": [],
                        "node_type": "agent",
                        "professions": members_cluster.professions(),
                        "tier": members_cluster.tier(),
                    })];
                    for n in members_cluster.list_nodes() {
                        let port = n
                            .base
                            .address
                            .rsplit(':')
                            .next()
                            .and_then(|p| p.parse::<u16>().ok())
                            .unwrap_or(0);
                        let ips = if n.addresses.is_empty() {
                            // registry 无多地址记录时从 primary "ip:port" 剥出 IP。
                            n.base
                                .address
                                .rsplit_once(':')
                                .map(|(ip, _)| ip.to_string())
                                .into_iter()
                                .collect()
                        } else {
                            n.addresses.clone()
                        };
                        members.push(serde_json::json!({
                            "node_id": n.base.id,
                            "name": n.base.name,
                            "online": n.is_online(),
                            "via_bridge": members_sink.bridge_of(&n.base.id).is_some(),
                            "addresses": ips,
                            "rpc_port": port,
                            "role": n.base.role.as_role_str(),
                            "category": n.base.category,
                            "capabilities": n.capabilities,
                            "node_type": n.node_type,
                            "professions": n.professions,
                            "tier": n.tier,
                        }));
                    }
                    serde_json::json!({ "members": members })
                }));
            }
            web_server.set_relay(relay_server);
            info!(
                "[Relay] 内置中继服务端已开放（/bridge 接入、/d/<node_id>/ 转发、/relay 状态页）"
            );
        } else {
            info!("[Relay] bridge.server.token 未配置，接入门不开放");
        }
    }

    // 反向桥客户端（goal）：client.enabled 时注入本机桥身份
    // （/d/<node_id>/ 子路径命中本机面板——必须在 build_router 前注入），
    // 并在 Step 17 real_port 确定后 spawn 出站连接。桥为旁路：配置不完整
    // 只 ERROR + 不启动，绝不阻断主服务。
    let bridge_client_launch = cfg.bridge.as_ref().and_then(|bridge| {
        if !bridge.client.enabled {
            return None;
        }
        if bridge.client.relay_url.trim().is_empty() || bridge.client.token.is_empty() {
            tracing::error!(
                "[Bridge] bridge.client.enabled=true 但 relay_url/token 为空，桥客户端不启动（旁路不影响主服务）"
            );
            return None;
        }
        Some(bridge.client.clone())
    });
    if let Some(client) = &bridge_client_launch {
        let node_id = crate::cluster::bridge_client::hostname_node_id();
        info!(
            "[Bridge] 桥客户端已配置（中继 {}，身份 {}）",
            client.relay_url, node_id
        );
        web_server.set_bridge_identity(node_id);
    }

    let web_server_ops = std::sync::Arc::new(crate::adapters::WebServerOpsAdapter::new(
        web_server.session_manager().clone(),
    ));

    // Build list of enabled channels from config (needed by SharedResources + ChannelManager).
    let mut enabled_channels = Vec::new();
    if cfg.channels.web.enabled {
        enabled_channels.push("web".to_string());
    }
    if cfg.channels.websocket.enabled {
        enabled_channels.push("websocket".to_string());
    }
    if cfg.channels.telegram.enabled {
        enabled_channels.push("telegram".to_string());
    }
    if cfg.channels.discord.enabled {
        enabled_channels.push("discord".to_string());
    }
    if cfg.channels.feishu.enabled {
        enabled_channels.push("feishu".to_string());
    }
    if cfg.channels.slack.enabled {
        enabled_channels.push("slack".to_string());
    }
    if cfg.channels.whatsapp.enabled {
        enabled_channels.push("whatsapp".to_string());
    }
    if cfg.channels.dingtalk.enabled {
        enabled_channels.push("dingtalk".to_string());
    }
    if cfg.channels.qq.enabled {
        enabled_channels.push("qq".to_string());
    }
    if cfg.channels.line.enabled {
        enabled_channels.push("line".to_string());
    }
    if cfg.channels.onebot.enabled {
        enabled_channels.push("onebot".to_string());
    }
    if cfg.channels.maixcam.enabled {
        enabled_channels.push("maixcam".to_string());
    }
    if cfg.channels.external.enabled {
        enabled_channels.push("external".to_string());
    }
    // Wave 3（集成面）：feature-gated 通道报告臂。cfg 门控用 nemesisbot
    // 侧 feature 名（channels 前缀）；此列表同时是 ChannelManager 的
    // allowed-channels 出站过滤白名单——缺名 = 该通道出站被静默丢弃。
    #[cfg(feature = "channels-matrix")]
    if cfg.channels.matrix.enabled {
        enabled_channels.push("matrix".to_string());
    }
    #[cfg(feature = "channels-irc")]
    if cfg.channels.irc.enabled {
        enabled_channels.push("irc".to_string());
    }
    #[cfg(feature = "channels-signal")]
    if cfg.channels.signal.enabled {
        enabled_channels.push("signal".to_string());
    }
    #[cfg(feature = "channels-mastodon")]
    if cfg.channels.mastodon.enabled {
        enabled_channels.push("mastodon".to_string());
    }
    #[cfg(feature = "channels-bluesky")]
    if cfg.channels.bluesky.enabled {
        enabled_channels.push("bluesky".to_string());
    }
    #[cfg(feature = "channels-wecom")]
    if cfg.channels.wecom.enabled {
        enabled_channels.push("wecom".to_string());
    }
    #[cfg(feature = "channels-mattermost")]
    if cfg.channels.mattermost.enabled {
        enabled_channels.push("mattermost".to_string());
    }
    #[cfg(feature = "channels-nostr")]
    if cfg.channels.nostr.enabled {
        enabled_channels.push("nostr".to_string());
    }
    #[cfg(feature = "channels-mqtt")]
    if cfg.channels.mqtt.enabled {
        enabled_channels.push("mqtt".to_string());
    }
    #[cfg(feature = "channels-wechat")]
    if cfg.channels.wechat.enabled {
        enabled_channels.push("wechat".to_string());
    }
    #[cfg(feature = "channels-email")]
    if cfg.channels.email.enabled {
        enabled_channels.push("email".to_string());
    }
    #[cfg(feature = "channels-desktoppet")]
    if cfg.channels.desktoppet.enabled {
        enabled_channels.push("desktoppet".to_string());
    }

    // BUG-20261119-194：manager Arc 出块载体——块内装配完成后 move 进
    // WebWiring.channel_manager（start_all 推迟到 init_services Step 14b
    // 之后；曾以 mem::forget 挂账，现走显式所有权链）。
    let channel_manager_for_wiring;
    {
        let channel_manager = Arc::new(
            nemesis_channels::manager::ChannelManager::with_allowed_channels(
                enabled_channels.clone(),
            ),
        );

        // B60 出站续投档 1：config `channels.outbox` 段接线（段/字段缺席 =
        // serde 默认 true/5/600/默认梯子；enabled=false 显式关闸）。空梯子
        // 由 manager 侧 effective_ladder 回退默认梯子，装配点不重复裁剪。
        channel_manager.set_outbox_policy(nemesis_channels::manager::OutboxPolicy {
            enabled: cfg.channels.outbox.enabled,
            max_attempts: cfg.channels.outbox.max_attempts,
            ttl_secs: cfg.channels.outbox.ttl_secs,
            backoff_ladder_secs: cfg.channels.outbox.backoff_ladder_secs.clone(),
        });

        // B73 通用出站分段：config `channels.split_limits` 覆盖表接线
        // （缺省空表 = 只用 splitter 内置默认表）。非法条目（unit 未识别
        // / max=0 / 豁免通道）响亮跳过不静默——诚实入口。
        {
            let mut split_limits = std::collections::HashMap::new();
            for (name, raw) in &cfg.channels.split_limits {
                if nemesis_channels::splitter::split_exempt(name) {
                    warn!(
                        channel = %name,
                        "channels.split_limits.{name} has no effect (channel splits its own messages / correlation single-segment semantics); manager-level splitting is exempt"
                    );
                    continue;
                }
                match nemesis_channels::splitter::SplitUnit::parse(&raw.unit) {
                    Some(unit) if raw.max > 0 => {
                        split_limits.insert(
                            name.clone(),
                            nemesis_channels::splitter::SplitLimit { max: raw.max, unit },
                        );
                    }
                    Some(_) => {
                        warn!(
                            channel = %name,
                            "channels.split_limits.{name}.max=0 has no effect (invalid limit, entry ignored)"
                        );
                    }
                    None => {
                        warn!(
                            channel = %name,
                            unit = %raw.unit,
                            "channels.split_limits.{name} has unknown unit (expected chars|utf16|bytes), entry ignored"
                        );
                    }
                }
            }
            channel_manager.set_split_limits(split_limits);
        }

        // channels.web.allow_from 装饰性定性（BUG-20261116-035）：web 入站
        // 身份是每连接临时会话 id（nemesis-web session.rs `web:<uuid>`），
        // 无稳定 sender 可做 allow_list 门控；web 入站准入由 auth_token
        // 把守，出站经本通道按会话 id 路由。其他通道的 allow_from 靠稳定
        // 身份生效，语义迁移不到 web——非空配置响亮告知而非静默忽略。
        if !cfg.channels.web.allow_from.is_empty() {
            warn!(
                count = cfg.channels.web.allow_from.len(),
                "channels.web.allow_from has no effect (web inbound identity is a per-connection ephemeral session id, nothing stable to allow-list; to restrict access set channels.web.auth_token)"
            );
        }
        // Build ChannelInitConfig from gateway config (web channel is always available).
        // Feature-gated channel fields only exist under some cfg combos, so the
        // `..Default::default()` base is required (not dead code); the lint can't see that.
        #[allow(clippy::needless_update)]
        let init_config = nemesis_channels::manager::ChannelInitConfig {
            web: if cfg.channels.web.enabled {
                Some(nemesis_channels::web::WebChannelConfig {
                    host: cfg.channels.web.host.clone(),
                    port: nemesis_config::config_port_to_u16(cfg.channels.web.port, "channels.web.port")?,
                    ws_path: cfg.channels.web.path.clone(),
                    // vault：auth_token 支持 vault:/env:/yaml: 引用。
                    // 鉴权验证类：解析失败回一次性随机 token（fail-closed）。
                    // （session_timeout/allow_from 不经本结构携带——前者由
                    // 上方 set_session_timeout 直接接线，后者装饰性 WARN，
                    // 见 BUG-20261116-035。）
                    auth_token: crate::common::resolve_auth_token_or_random(
                        &cfg.channels.web.auth_token,
                        "channels.web.auth_token",
                    ),
                })
            } else {
                None
            },
            web_server_ops: Some(web_server_ops),
            #[cfg(feature = "channels-external")]
            external: if cfg.channels.external.enabled {
                Some(nemesis_channels::external::ExternalConfig {
                    input_exe: cfg.channels.external.input_exe.clone(),
                    output_exe: cfg.channels.external.output_exe.clone(),
                    chat_id: cfg.channels.external.chat_id.clone(),
                    sync_to: cfg.channels.external.sync_to.clone(),
                    allow_from: cfg.channels.external.allow_from.clone(),
                    // cwd 锚 workspace 根（BUG-20261123-037）：gateway
                    // 部署形态 cwd 不可预测（终端/托盘自启/任务计划），
                    // 相对路径 EXE 与脚本侧相对路径读写随部署形态漂移。
                    working_dir: Some(home.join("workspace")),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-maixcam")]
            maixcam: if cfg.channels.maixcam.enabled {
                Some(nemesis_channels::maixcam::MaixCamConfig {
                    host: if cfg.channels.maixcam.host.is_empty() {
                        // 缺省收敛（BUG-20261108-010）：存量 config 显式
                        // 空串/host 键缺席的旧形态落出厂监听址。
                        nemesis_channels::maixcam::MaixCamConfig::default().host
                    } else {
                        cfg.channels.maixcam.host.clone()
                    },
                    port: if cfg.channels.maixcam.port == 0 {
                        // 显式 0 = 已中毒旧形态（typed save 全字段落盘把
                        // serde 缺省 0 烤进文件）——bind(":0") 成功落 OS
                        // 临时端口，状态运行中而设备永远连不上（静默死
                        // 通道）。归一通道侧类型缺省（单一真相源 8888）。
                        // 生产无合法 0 用途：设备推送型 TCP 服务端口的
                        // 临时端口对设备不可见（line 通道 0→8080 同款先例）。
                        nemesis_channels::maixcam::MaixCamConfig::default().port
                    } else {
                        nemesis_config::config_port_to_u16(
                            cfg.channels.maixcam.port,
                            "channels.maixcam.port",
                        )?
                    },
                    allow_from: cfg.channels.maixcam.allow_from.clone(),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-line")]
            line: if cfg.channels.line.enabled {
                Some(nemesis_channels::line::LineConfig {
                    // vault：两个字段均支持 vault:/env:/yaml: 引用。
                    // access_token 是出站调用凭据（保持空串语义）；
                    // channel_secret 用于签名验证（鉴权验证类 → fail-closed 随机）。
                    channel_access_token: crate::common::resolve_secret_or_empty(
                        &cfg.channels.line.channel_access_token,
                        "channels.line.channel_access_token",
                    ),
                    channel_secret: crate::common::resolve_auth_token_or_random(
                        &cfg.channels.line.channel_secret,
                        "channels.line.channel_secret",
                    ),
                    webhook_host: cfg.channels.line.webhook_host.clone(),
                    webhook_port: nemesis_config::config_port_to_u16(cfg.channels.line.webhook_port, "channels.line.webhook_port")?,
                    webhook_path: cfg.channels.line.webhook_path.clone(),
                    allow_from: cfg.channels.line.allow_from.clone(),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-websocket")]
            websocket: if cfg.channels.websocket.enabled {
                // 缺省收敛（BUG-20261109-017）：存量 config 显式空串/0 的旧
                // 形态（typed save 全字段落盘把 serde derive 缺省烤进文件）
                // 落出厂监听址——bind(":0") 在 Windows 成功落 getaddrinfo("")
                // 首址随机端口，状态运行中而客户端按 49001 连接永远失败
                // （静默死通道；BUG-20261108-010 maixcam 同款归一）。真相源
                // 取 config 侧手写 Default（与出厂模板同源）；通道侧类型
                // Default 保持零值——通道层测试依赖它做 ephemeral 端口隔离，
                // 不能当真值真相源。
                let ws_defaults = nemesis_config::WebSocketChannelConfig::default();
                Some(nemesis_channels::websocket::WebSocketChannelConfig {
                    host: if cfg.channels.websocket.host.is_empty() {
                        ws_defaults.host
                    } else {
                        cfg.channels.websocket.host.clone()
                    },
                    port: if cfg.channels.websocket.port == 0 {
                        nemesis_config::config_port_to_u16(
                            ws_defaults.port,
                            "channels.websocket.port",
                        )?
                    } else {
                        nemesis_config::config_port_to_u16(
                            cfg.channels.websocket.port,
                            "channels.websocket.port",
                        )?
                    },
                    path: cfg.channels.websocket.path.clone(),
                    // vault：auth_token 支持 vault:/env:/yaml: 引用。
                    // 鉴权验证类：解析失败回一次性随机 token（fail-closed）。
                    auth_token: crate::common::resolve_auth_token_or_random(
                        &cfg.channels.websocket.auth_token,
                        "channels.websocket.auth_token",
                    ),
                    allow_from: cfg.channels.websocket.allow_from.clone(),
                    sync_to: cfg.channels.websocket.sync_to.clone(),
                })
            } else {
                None
            },
            // Feature-gated channel init 臂（Wave 3 集成面）：每臂把
            // nemesis-config 的通道配置逐字段转换到 nemesis-channels 侧 Config
            //（权威 = 各通道 mod 顶部 `pub struct XConfig`）。cfg 门控用
            // nemesisbot 侧 feature 名（`channels-` 前缀），经 nemesisbot
            // Cargo.toml 转发到 nemesis-channels 侧同名 feature（无前缀）。
            // 凭据解析纪律（vault 先例）：
            //   鉴权验证类（验证入站请求的 secret）→ resolve_auth_token_or_random
            //   （解析失败回一次性随机 token，fail-closed）；
            //   出站调用凭据（access_token 类）→ resolve_secret_or_empty
            //   （空 = 通道侧响亮失败，天然 fail-closed）。
            #[cfg(feature = "channels-telegram")] // nemesis-channels 侧 feature 名：telegram
            telegram: if cfg.channels.telegram.enabled {
                Some(nemesis_channels::telegram::TelegramConfig {
                    // bot token：出站 API 调用凭据（getUpdates/sendMessage 共用）
                    token: crate::common::resolve_secret_or_empty(
                        &cfg.channels.telegram.token,
                        "channels.telegram.token",
                    ),
                    proxy: if cfg.channels.telegram.proxy.is_empty() {
                        None
                    } else {
                        Some(cfg.channels.telegram.proxy.clone())
                    },
                    allow_from: cfg.channels.telegram.allow_from.clone(),
                    // api_base 不在 config 侧（v1 不暴露）——通道侧 Default（官方 API 地址）
                    ..nemesis_channels::telegram::TelegramConfig::default()
                })
            } else {
                None
            },
            #[cfg(feature = "channels-discord")] // nemesis-channels 侧 feature 名：discord
            discord: if cfg.channels.discord.enabled {
                Some(nemesis_channels::discord::DiscordConfig {
                    // bot token：出站 API/网关连接凭据
                    token: crate::common::resolve_secret_or_empty(
                        &cfg.channels.discord.token,
                        "channels.discord.token",
                    ),
                    allow_from: cfg.channels.discord.allow_from.clone(),
                    // api_base / intents 不在 config 侧——通道侧 Default（官方 API + 默认订阅位）
                    ..nemesis_channels::discord::DiscordConfig::default()
                })
            } else {
                None
            },
            #[cfg(feature = "channels-slack")] // nemesis-channels 侧 feature 名：slack
            slack: if cfg.channels.slack.enabled {
                Some(nemesis_channels::slack::SlackConfig {
                    // bot_token（Web API）与 app_token（Socket Mode 连接）均出站凭据
                    bot_token: crate::common::resolve_secret_or_empty(
                        &cfg.channels.slack.bot_token,
                        "channels.slack.bot_token",
                    ),
                    app_token: crate::common::resolve_secret_or_empty(
                        &cfg.channels.slack.app_token,
                        "channels.slack.app_token",
                    ),
                    allow_from: cfg.channels.slack.allow_from.clone(),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-mattermost")] // nemesis-channels 侧 feature 名：mattermost
            mattermost: if cfg.channels.mattermost.enabled {
                Some(nemesis_channels::mattermost::MattermostConfig {
                    base_url: cfg.channels.mattermost.base_url.clone(),
                    // bot_token 是出站凭据（REST Bearer 头 + WS authentication_challenge
                    // 自鉴权首帧——把 token 发给服务器，从不用于验证入站请求），走
                    // empty 兜底让通道侧的空 token 响亮校验拦截带病启动（复查：
                    // 此前误用 random 兜底，凭据引用失效时随机串击穿校验、通道带病启动）。
                    bot_token: crate::common::resolve_secret_or_empty(
                        &cfg.channels.mattermost.bot_token,
                        "channels.mattermost.bot_token",
                    ),
                    allow_from: cfg.channels.mattermost.allow_from.clone(),
                    channels: cfg.channels.mattermost.channels.clone(),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-whatsapp")] // nemesis-channels 侧 feature 名：whatsapp
            whatsapp: if cfg.channels.whatsapp.enabled {
                Some(nemesis_channels::whatsapp::WhatsAppConfig {
                    bridge_url: cfg.channels.whatsapp.bridge_url.clone(),
                    api_key: if cfg.channels.whatsapp.api_key.is_empty() {
                        None
                    } else {
                        // 桥 API key：出站鉴权凭据（config 侧字段为本次补齐）
                        Some(crate::common::resolve_secret_or_empty(
                            &cfg.channels.whatsapp.api_key,
                            "channels.whatsapp.api_key",
                        ))
                    },
                    proxy: if cfg.channels.whatsapp.proxy.is_empty() {
                        None
                    } else {
                        Some(cfg.channels.whatsapp.proxy.clone())
                    },
                    allow_from: cfg.channels.whatsapp.allow_from.clone(),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-feishu")] // nemesis-channels 侧 feature 名：feishu
            feishu: if cfg.channels.feishu.enabled {
                Some(nemesis_channels::feishu::FeishuConfig {
                    app_id: cfg.channels.feishu.app_id.clone(),
                    // app_secret：出站换 tenant_access_token 凭据
                    app_secret: crate::common::resolve_secret_or_empty(
                        &cfg.channels.feishu.app_secret,
                        "channels.feishu.app_secret",
                    ),
                    // verification_token：验入站事件回调（鉴权验证类）
                    verification_token: crate::common::resolve_auth_token_or_random(
                        &cfg.channels.feishu.verification_token,
                        "channels.feishu.verification_token",
                    ),
                    // encrypt_key：解密入站加密事件（鉴权验证类）
                    encrypt_key: crate::common::resolve_auth_token_or_random(
                        &cfg.channels.feishu.encrypt_key,
                        "channels.feishu.encrypt_key",
                    ),
                    allow_from: cfg.channels.feishu.allow_from.clone(),
                    // api_base（BUG-20261121-045）：空 = 通道侧回落官方默认；
                    // Lark 国际版经 config 配 open.larksuite.com
                    api_base: cfg.channels.feishu.api_base.clone(),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-dingtalk")] // nemesis-channels 侧 feature 名：dingtalk
            dingtalk: if cfg.channels.dingtalk.enabled {
                Some(nemesis_channels::dingtalk::DingTalkConfig {
                    client_id: cfg.channels.dingtalk.client_id.clone(),
                    // client_secret：出站换 access_token 凭据
                    client_secret: crate::common::resolve_secret_or_empty(
                        &cfg.channels.dingtalk.client_secret,
                        "channels.dingtalk.client_secret",
                    ),
                    allow_from: cfg.channels.dingtalk.allow_from.clone(),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-wecom")] // nemesis-channels 侧 feature 名：wecom
            wecom: if cfg.channels.wecom.enabled {
                Some(nemesis_channels::wecom::WeComConfig {
                    // webhook_url：出站目标（URL 内嵌 key，按出站凭据解析）
                    webhook_url: crate::common::resolve_secret_or_empty(
                        &cfg.channels.wecom.webhook_url,
                        "channels.wecom.webhook_url",
                    ),
                    // webhooks map：值同为出站目标 URL（内嵌 key），逐值走
                    // 出站凭据解析（复查补漏：此前整 map 原样
                    // clone，vault:/env: 引用不解析原样上线路径）。
                    webhooks: cfg
                        .channels
                        .wecom
                        .webhooks
                        .iter()
                        .map(|(k, v)| {
                            (
                                k.clone(),
                                crate::common::resolve_secret_or_empty(
                                    v,
                                    "channels.wecom.webhooks",
                                ),
                            )
                        })
                        .collect(),
                    // token：回调验签（鉴权验证类）
                    token: crate::common::resolve_auth_token_or_random(
                        &cfg.channels.wecom.token,
                        "channels.wecom.token",
                    ),
                    // encoding_aes_key：回调消息解密（鉴权验证类）
                    encoding_aes_key: crate::common::resolve_auth_token_or_random(
                        &cfg.channels.wecom.encoding_aes_key,
                        "channels.wecom.encoding_aes_key",
                    ),
                    corp_id: cfg.channels.wecom.corp_id.clone(),
                    // listen_addr / callback_path 空值由通道侧归一为协议默认
                    listen_addr: cfg.channels.wecom.listen_addr.clone(),
                    callback_path: cfg.channels.wecom.callback_path.clone(),
                    allow_from: cfg.channels.wecom.allow_from.clone(),
                    // 回调重放防护窗（BUG-20261230-001；0 = 关闭防护）
                    replay_window_secs: cfg.channels.wecom.replay_window_secs,
                })
            } else {
                None
            },
            #[cfg(feature = "channels-wechat")] // nemesis-channels 侧 feature 名：wechat
            wechat: if cfg.channels.wechat.enabled {
                Some(nemesis_channels::wechat::WeChatConfig {
                    // base_url / send_path 显式空值回落通道侧默认常量（iLink 协议
                    // 形态为实现假设，真机校准只需调 config）
                    base_url: if cfg.channels.wechat.base_url.is_empty() {
                        nemesis_channels::wechat::DEFAULT_BASE_URL.to_string()
                    } else {
                        cfg.channels.wechat.base_url.clone()
                    },
                    // token：回调验签（鉴权验证类）
                    token: crate::common::resolve_auth_token_or_random(
                        &cfg.channels.wechat.token,
                        "channels.wechat.token",
                    ),
                    send_path: if cfg.channels.wechat.send_path.is_empty() {
                        nemesis_channels::wechat::DEFAULT_SEND_PATH.to_string()
                    } else {
                        cfg.channels.wechat.send_path.clone()
                    },
                    // 回调监听/路径空值由通道侧 *_resolved() 归一
                    callback_listen_addr: cfg.channels.wechat.callback_listen_addr.clone(),
                    callback_path: cfg.channels.wechat.callback_path.clone(),
                    // 空值 = 通道侧 SignatureScheme::parse 默认 hmac-sha256
                    signature_scheme: cfg.channels.wechat.signature_scheme.clone(),
                    allow_from: cfg.channels.wechat.allow_from.clone(),
                    contacts: cfg.channels.wechat.contacts.clone(),
                    // 回调重放防护窗（BUG-20261230-001；0 = 关闭防护）
                    replay_window_secs: cfg.channels.wechat.replay_window_secs,
                })
            } else {
                None
            },
            #[cfg(feature = "channels-tencent")] // nemesis-channels 侧 feature 名：tencent（QQ 通道）
            qq: if cfg.channels.qq.enabled {
                Some(nemesis_channels::qq::QQConfig {
                    app_id: cfg.channels.qq.app_id.clone(),
                    // app_secret：出站换 access_token 凭据
                    app_secret: crate::common::resolve_secret_or_empty(
                        &cfg.channels.qq.app_secret,
                        "channels.qq.app_secret",
                    ),
                    allow_from: cfg.channels.qq.allow_from.clone(),
                    // api_base 不在 config 侧——通道侧 Default（官方 API 地址）
                    ..nemesis_channels::qq::QQConfig::default()
                })
            } else {
                None
            },
            #[cfg(feature = "channels-matrix")] // nemesis-channels 侧 feature 名：matrix
            matrix: if cfg.channels.matrix.enabled {
                Some(nemesis_channels::matrix::MatrixConfig {
                    homeserver: cfg.channels.matrix.homeserver.clone(),
                    user_id: cfg.channels.matrix.user_id.clone(),
                    // access_token：出站 API 凭据
                    access_token: crate::common::resolve_secret_or_empty(
                        &cfg.channels.matrix.access_token,
                        "channels.matrix.access_token",
                    ),
                    // config 侧空串 = 未设（通道侧 room_id: Option<String>）
                    room_id: if cfg.channels.matrix.room_id.is_empty() {
                        None
                    } else {
                        Some(cfg.channels.matrix.room_id.clone())
                    },
                    allow_from: cfg.channels.matrix.allow_from.clone(),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-irc")] // nemesis-channels 侧 feature 名：irc
            irc: if cfg.channels.irc.enabled {
                Some(nemesis_channels::irc::IRCConfig {
                    server: cfg.channels.irc.server.clone(),
                    use_tls: cfg.channels.irc.use_tls,
                    nick: cfg.channels.irc.nick.clone(),
                    // password：服务器鉴权凭据（空 = 无，通道侧 Option<String>）
                    password: if cfg.channels.irc.password.is_empty() {
                        None
                    } else {
                        Some(crate::common::resolve_secret_or_empty(
                            &cfg.channels.irc.password,
                            "channels.irc.password",
                        ))
                    },
                    channel: cfg.channels.irc.channel.clone(),
                    allow_from: cfg.channels.irc.allow_from.clone(),
                    // 钳负值为 0（as 转译负数会回绕成巨型 u64 = 永不重连；
                    // mqtt 同款）。0 由通道侧抬到下限 1s。
                    reconnect_backoff_secs: cfg.channels.irc.reconnect_backoff_secs.max(0) as u64,
                    max_reconnect_backoff_secs: cfg
                        .channels
                        .irc
                        .max_reconnect_backoff_secs
                        .max(0) as u64,
                })
            } else {
                None
            },
            #[cfg(feature = "channels-signal")] // nemesis-channels 侧 feature 名：signal
            signal: if cfg.channels.signal.enabled {
                Some(nemesis_channels::signal::SignalConfig {
                    api_url: cfg.channels.signal.api_url.clone(),
                    phone_number: cfg.channels.signal.phone_number.clone(),
                    allow_from: cfg.channels.signal.allow_from.clone(),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-mastodon")] // nemesis-channels 侧 feature 名：mastodon
            mastodon: if cfg.channels.mastodon.enabled {
                Some(nemesis_channels::mastodon::MastodonConfig {
                    server: cfg.channels.mastodon.server.clone(),
                    // access_token：出站 OAuth 凭据
                    access_token: crate::common::resolve_secret_or_empty(
                        &cfg.channels.mastodon.access_token,
                        "channels.mastodon.access_token",
                    ),
                    allow_from: cfg.channels.mastodon.allow_from.clone(),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-bluesky")] // nemesis-channels 侧 feature 名：bluesky
            bluesky: if cfg.channels.bluesky.enabled {
                Some(nemesis_channels::bluesky::BlueskyConfig {
                    server: cfg.channels.bluesky.server.clone(),
                    handle: cfg.channels.bluesky.handle.clone(),
                    // password：App password（出站登录凭据）
                    password: crate::common::resolve_secret_or_empty(
                        &cfg.channels.bluesky.password,
                        "channels.bluesky.password",
                    ),
                    // config 侧空串 = 未设（通道侧自动解析 DID）
                    did: if cfg.channels.bluesky.did.is_empty() {
                        None
                    } else {
                        Some(cfg.channels.bluesky.did.clone())
                    },
                    // 钳负值为 0（as 回绕成巨型 u64 = 永不轮询）；0 由通道
                    // 侧抬到默认 10s。
                    poll_interval: cfg.channels.bluesky.poll_interval.max(0) as u64,
                    allow_from: cfg.channels.bluesky.allow_from.clone(),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-nostr")] // nemesis-channels 侧 feature 名：nostr
            nostr: if cfg.channels.nostr.enabled {
                Some(nemesis_channels::nostr::NostrConfig {
                    relays: cfg.channels.nostr.relays.clone(),
                    // private_key：nostr.rs 模块头"密钥管理"约定——config 只存
                    // 引用，装配点解析成明文再传入（未解析引用通道侧响亮拒绝）
                    private_key: crate::common::resolve_secret_or_empty(
                        &cfg.channels.nostr.private_key,
                        "channels.nostr.private_key",
                    ),
                    allow_from: cfg.channels.nostr.allow_from.clone(),
                    // 通道侧 0 视作缺省（默认 5s）；负值钳 0（as 直接转译
                    // 会回绕成天文数字——名义上永不重连）
                    reconnect_secs: cfg.channels.nostr.reconnect_secs.max(0) as u64,
                })
            } else {
                None
            },
            #[cfg(feature = "channels-onebot")] // nemesis-channels 侧 feature 名：onebot
            onebot: if cfg.channels.onebot.enabled {
                Some(nemesis_channels::onebot::OneBotConfig {
                    ws_url: cfg.channels.onebot.ws_url.clone(),
                    // access_token：WS 鉴权头出站凭据（空 = 不带鉴权）
                    access_token: if cfg.channels.onebot.access_token.is_empty() {
                        None
                    } else {
                        Some(crate::common::resolve_secret_or_empty(
                            &cfg.channels.onebot.access_token,
                            "channels.onebot.access_token",
                        ))
                    },
                    // 钳负值为 0（as 回绕成巨型 u64 = 永不重连的假关）；通道
                    // 侧语义 0 = 关闭自动重连，负值配置视为同义。
                    reconnect_interval: cfg.channels.onebot.reconnect_interval.max(0) as u64,
                    group_trigger_prefix: cfg.channels.onebot.group_trigger_prefix.clone(),
                    allow_from: cfg.channels.onebot.allow_from.clone(),
                })
            } else {
                None
            },
            #[cfg(feature = "channels-mqtt")] // nemesis-channels 侧 feature 名：mqtt
            mqtt: if cfg.channels.mqtt.enabled {
                // broker_port i64 → u16：越界（<1 / >65535）不静默回绕（65536→0、
                // -1→65535 会变成连错误端口的无尽重连循环），越界即拒绝启用该
                // 通道并 loud error。qos 同款：mqtt_qos_checked 宽域验域先行
                // （BUG-20261122-029）。
                let mqtt_port = cfg.channels.mqtt.broker_port;
                if !(1..=65535).contains(&mqtt_port) {
                    tracing::error!(
                        "[Gateway] channels.mqtt.broker_port={mqtt_port} 越界（有效范围 1..=65535），mqtt 通道不启用"
                    );
                    None
                } else if let Some(mqtt_qos) = mqtt_qos_checked(cfg.channels.mqtt.qos) {
                    Some(nemesis_channels::mqtt::MqttChannelConfig {
                        broker_host: cfg.channels.mqtt.broker_host.clone(),
                        broker_port: mqtt_port as u16,
                        client_id: cfg.channels.mqtt.client_id.clone(),
                        // username / password：broker 鉴权出站凭据（空 = 匿名连接，
                        // 通道侧不隐式填充）
                        username: crate::common::resolve_secret_or_empty(
                            &cfg.channels.mqtt.username,
                            "channels.mqtt.username",
                        ),
                        password: crate::common::resolve_secret_or_empty(
                            &cfg.channels.mqtt.password,
                            "channels.mqtt.password",
                        ),
                        // i64 → u64 钳负值为 0（as 转译负数会回绕；keep_alive 0
                        // = 关闭保活、reconnect 0 由通道侧抬到 1s）。qos 验域在
                        // 宽域先行（上方 mqtt_qos_checked，BUG-20261122-029）。
                        keep_alive_secs: cfg.channels.mqtt.keep_alive_secs.max(0) as u64,
                        clean_session: cfg.channels.mqtt.clean_session,
                        reconnect_delay_secs: cfg.channels.mqtt.reconnect_delay_secs.max(0) as u64,
                        qos: mqtt_qos,
                        topics: cfg
                            .channels
                            .mqtt
                            .topics
                            .iter()
                            .map(|t| nemesis_channels::mqtt::MqttTopicMapping {
                                topic: t.topic.clone(),
                                reply_topic: t.reply_topic.clone(),
                            })
                            .collect(),
                        default_reply_topic: cfg.channels.mqtt.default_reply_topic.clone(),
                        allow_from: cfg.channels.mqtt.allow_from.clone(),
                        // TLS 四字段直透（use_tls=false 时其余三项被通道侧忽略；
                        // 校验在 MqttChannel::new 构造期）
                        use_tls: cfg.channels.mqtt.use_tls,
                        ca_cert_path: cfg.channels.mqtt.ca_cert_path.clone(),
                        client_cert_path: cfg.channels.mqtt.client_cert_path.clone(),
                        client_key_path: cfg.channels.mqtt.client_key_path.clone(),
                    })
                } else {
                    tracing::error!(
                        "[Gateway] channels.mqtt.qos={} 越界（有效值 0/1/2），mqtt 通道不启用",
                        cfg.channels.mqtt.qos
                    );
                    None
                }
            } else {
                None
            },
            #[cfg(feature = "channels-email")] // nemesis-channels 侧 feature 名：email
            email: if cfg.channels.email.enabled {
                // 端口 i64 → u16：越界（<1 / >65535）不静默回绕（mqtt 同款
                // 纪律），越界即拒绝启用该通道并 loud error。
                let imap_port = cfg.channels.email.imap_port;
                let smtp_port = cfg.channels.email.smtp_port;
                if !(1..=65535).contains(&imap_port) || !(1..=65535).contains(&smtp_port) {
                    tracing::error!(
                        "[Gateway] channels.email.imap_port={imap_port}/smtp_port={smtp_port} 越界（有效范围 1..=65535），email 通道不启用"
                    );
                    None
                } else {
                    // SMTP 认证材料：config 空串 = None = 通道侧沿用 IMAP 对。
                    let smtp_user = crate::common::resolve_secret_or_empty(
                        &cfg.channels.email.smtp_username,
                        "channels.email.smtp_username",
                    );
                    let smtp_pass = crate::common::resolve_secret_or_empty(
                        &cfg.channels.email.smtp_password,
                        "channels.email.smtp_password",
                    );
                    Some(nemesis_channels::email::EmailConfig {
                        imap_host: cfg.channels.email.imap_host.clone(),
                        imap_port: imap_port as u16,
                        imap_username: crate::common::resolve_secret_or_empty(
                            &cfg.channels.email.imap_username,
                            "channels.email.imap_username",
                        ),
                        imap_password: crate::common::resolve_secret_or_empty(
                            &cfg.channels.email.imap_password,
                            "channels.email.imap_password",
                        ),
                        imap_tls: cfg.channels.email.imap_tls,
                        smtp_host: cfg.channels.email.smtp_host.clone(),
                        smtp_port: smtp_port as u16,
                        smtp_username: (!smtp_user.is_empty()).then_some(smtp_user),
                        smtp_password: (!smtp_pass.is_empty()).then_some(smtp_pass),
                        smtp_tls: cfg.channels.email.smtp_tls,
                        // TLS 显式信任根直透（tls=false 时被通道侧忽略；校验
                        // 在 EmailChannel::new 构造期 fail-closed）
                        ca_cert_path: cfg.channels.email.ca_cert_path.clone(),
                        folder: cfg.channels.email.folder.clone(),
                        // i64 → u64 钳负值为 0（as 转译负数会回绕）；0 由通
                        // 道侧 effective_poll_interval 回落默认 30s（tokio
                        // interval 零周期 panic 防线）。
                        poll_interval: cfg.channels.email.poll_interval.max(0) as u64,
                        allow_from: cfg.channels.email.allow_from.clone(),
                    })
                }
            } else {
                None
            },
            // 桌宠对话通道（2026-12-20；2026-12-25 属主绑定重定缺省）：
            // B3 起桥接形态无需通道参数——enabled 布尔即全部装配输入
            // （反连由 pet_hub 统一装配，本通道只做两端桥）。
            #[cfg(feature = "channels-desktoppet")] // nemesis-channels 侧 feature 名：desktoppet
            desktoppet: cfg.channels.desktoppet.enabled,
            // webhook_inbound 等其余 feature-gated 通道仍无 config 段，维持
            // Default（None）——装配面按需扩展。
            ..Default::default()
        };

        // 桌宠统一通道反连（2026-12-25 统一通道反连改造批 B1）：token 生成
        // + 消费方注册表/枢纽/host vtable 调用器装配。反连配置文件
        // desktop-pet.ws.json **不在此落盘**——此刻监听端口未知（WebServer
        // bind 带端口走查，配置端口 ≠ 真实端口是常态路径），由 services.rs
        // Step 17 bind 结果处以真实地址发布（pet_hub::publish_pet_link）；
        // 壳经 env NEMESIS_PET_WS_CONNECT 指文件路径，pet 每次重连重读——
        // gateway 重启后旧 pet 拿新 token 无缝重连。注册表必须先于 listener
        // 就位（窗口期内连进来的 pet 不得撞空注册表）。gate 镜像桌面通道闸；
        // 装配失败 = 桌宠反连不可用（warn 继续不炸 gateway——Sandboxie 同款
        // 「gateway 不被可选件绑架」纪律），pet 侧 auth 诚实拒绝退避。
        #[cfg(feature = "channels-desktoppet")]
        if cfg.channels.desktoppet.enabled {
            let workspace = crate::common::workspace_path(&home);
            // 路由键 = 注册名（pet_hub::PET_PLUGIN_NAME 单一真相源；壳投递侧
            // 对应常量 PLUGIN_FILE_STEM——两侧测试钉同一字面量）。
            match crate::pet_hub::build_pet_link(&workspace, crate::pet_hub::PET_PLUGIN_NAME) {
                Ok(components) => {
                    crate::pet_hub::install_pet_link(&components, crate::pet_hub::PET_PLUGIN_NAME);
                    // B2 桌宠通道桥：下行适配器 + 上行事件闭包（上行闭包
                    // 惰性解引用 desktoppet::event_emitter() 槽——init_channels
                    // 在后，通道未构建时帧诚实丢弃）。
                    crate::pet_hub::connect_pet_channel_bridge(&components.hub);
                }
                Err(e) => {
                    warn!("[Gateway] 桌宠统一通道反连装配失败（桌宠通道降级为不可用）: {e}")
                }
            }
        }

        // Initialize channels from config (registers them in the manager).
        let bus_inbound_sender = bus.inbound_sender();
        if let Err(e) = channel_manager
            .init_channels(&init_config, bus_inbound_sender)
            .await
        {
            warn!(
                "[Gateway] ChannelManager init_channels note: {} (non-fatal)",
                e
            );
        }

        // Setup sync targets — reads each channel's sync_to config and calls add_sync_target().
        // Mirrors Go's manager.go: m.setupSyncTargets() called after initChannels().
        {
            let mut sync_map = std::collections::HashMap::new();
            // Collect sync_to from all channel configs that are enabled
            macro_rules! add_sync {
                ($cfg:expr, $name:expr) => {
                    if $cfg.enabled && !$cfg.sync_to.is_empty() {
                        sync_map.insert($name.to_string(), $cfg.sync_to.clone());
                    }
                };
            }
            add_sync!(cfg.channels.websocket, "websocket");
            add_sync!(cfg.channels.external, "external");
            add_sync!(cfg.channels.web, "web");
            add_sync!(cfg.channels.telegram, "telegram");
            add_sync!(cfg.channels.discord, "discord");
            add_sync!(cfg.channels.feishu, "feishu");
            add_sync!(cfg.channels.dingtalk, "dingtalk");
            add_sync!(cfg.channels.slack, "slack");
            add_sync!(cfg.channels.whatsapp, "whatsapp");
            add_sync!(cfg.channels.qq, "qq");
            add_sync!(cfg.channels.line, "line");
            add_sync!(cfg.channels.maixcam, "maixcam");
            add_sync!(cfg.channels.onebot, "onebot");
            // Wave 3（集成面）：feature-gated 通道 sync_to 接线（config
            // 段无 cfg 门控，字段恒存在；enabled 关闭时宏内自判跳过）。
            add_sync!(cfg.channels.matrix, "matrix");
            add_sync!(cfg.channels.irc, "irc");
            add_sync!(cfg.channels.signal, "signal");
            add_sync!(cfg.channels.mastodon, "mastodon");
            add_sync!(cfg.channels.bluesky, "bluesky");
            add_sync!(cfg.channels.wecom, "wecom");
            add_sync!(cfg.channels.mattermost, "mattermost");
            add_sync!(cfg.channels.nostr, "nostr");
            add_sync!(cfg.channels.mqtt, "mqtt");
            add_sync!(cfg.channels.wechat, "wechat");
            add_sync!(cfg.channels.email, "email");
            let sync_config = nemesis_channels::manager::ChannelSyncConfig { targets: sync_map };
            channel_manager.setup_sync_targets(&sync_config).await;
        }

        // Bridge: bus outbound broadcast → ChannelManager mpsc.
        // Mirrors Go's manager.go: dispatchOutbound reading from bus.OutboundChannel().
        // Without this, non-web channel outbound is silently dropped.
        // 先订阅再 spawn——旧形态在任务体内订阅，spawn 到
        // 首 poll 之间发布的消息不在桥的 broadcast 缓冲里（发布侧接收者计数
        // >0 时连 warn 都没有），startup 窗口的 IM 回复静默丢失。
        let _cm_bridge_handle =
            spawn_bus_outbound_bridge(bus.clone(), channel_manager.outbound_sender());
        info!("[Gateway] Bus outbound → ChannelManager bridge connected");

        // Start the outbound dispatch loop (reads from internal mpsc, dispatches to channels).
        if let Err(e) = channel_manager.start_dispatch_loop() {
            warn!(
                "[Gateway] ChannelManager start_dispatch_loop note: {} (non-fatal)",
                e
            );
        }

        // 项 C：通知记账钩子 + 失败重试 sweeper。钩子返回值 = 重投接管
        // 声明（B60 分工闸）：带 task_id 且义务 pending 的消息投递失败时
        // 由本钩子收进 tasks.db 持久化重试箱，ChannelManager 的内存续投箱
        // 不再收同一条（同一义务双箱并存 = 慢失败形态下并发重投）。此处
        // 派发环已启动但通道尚未 start、无出站流量；sweeper 每 tick 惰性
        // 读 db 槽（post_agent 注入），槽空 = no-op——本函数早于
        // post_agent 执行，不在此处注入 db（钩子在槽空时同样 no-op）。
        channel_manager.set_notify_hook(std::sync::Arc::new(crate::notify::notify_accounting));
        crate::notify::spawn_sweeper(std::sync::Arc::clone(&channel_manager));

        // Start all registered channels — DEFERRED（BUG-20261119-194）：
        // 此处启动会让通道 polling 在 agent 订阅 bus inbound（Step 14b，
        // init_services）之前就开拉：broadcast publish 对零订阅者静默丢弃，
        // telegram 首轮 getUpdates（offset=0）拉停机积压后 offset 先推进
        // 再 publish（telegram.rs:609 在 handle 之前），publish 失败仅
        // warn——积压消息**永久丢失且重启可复现**。同族隐患 cron arm 已
        // 按「订阅 → 生产者上线」不变量下移（services.rs Step 14b 注释），
        // 通道是这个不变量在启动装配里的最后一个漏网生产者。start_all
        // 调用点移至 services.rs Step 14b 之后（agent_adapter.start() 成功
        // 之后），经 WebWiring.channel_manager 传递。

        // Keep the ChannelManager alive: Arc moves into WebWiring (returns
        // to run(), which hands it to init_services for the deferred
        // start_all). Downstream tasks (dispatch loop / sweeper / channels)
        // hold their own clones, so the manager outlives the wiring.
        info!(
            "[Gateway] ChannelManager created with {} enabled channel(s)",
            enabled_channels.len()
        );
        // Channel manager injection into agent_loop is now handled by the factory function.
        channel_manager_for_wiring = channel_manager;
    }

    Ok(WebWiring {
        web_server,
        enabled_channels,
        web_bind_host,
        web_display_host,
        web_port,
        bridge_client_launch,
        channel_manager: channel_manager_for_wiring,
    })
}

/// mqtt qos i64 → u8 宽域验域（BUG-20261122-029：裸 `as u8` 会把
/// 256/257/258 回绕成 0/1/2，恰好穿过 MqttChannel::new 的 `> 2` 响亮拒绝
/// 闸——构造期「越界不钳」意图被 cast 打穿；BUG-20261117-085
/// aec_filter_length 同形。同文件 broker_port/imap_port 验域先行的同款
/// 习语）。越界返回 None = 通道不启用，loud error 由调用点发。
#[cfg(feature = "channels-mqtt")]
pub(super) fn mqtt_qos_checked(qos: i64) -> Option<u8> {
    if (0..=2).contains(&qos) {
        Some(qos as u8)
    } else {
        None
    }
}

/// bus 出站广播 → ChannelManager mpsc 桥（**先订阅再
/// spawn**——订阅在调用线程同步完成，此刻起发布的消息必进 broadcast 缓冲，
/// 主循环任务稍后从缓冲取，无 spawn→首 poll 窗口丢失。旧形态在任务体内
/// 订阅，与 `channel_approval::spawn_watcher` 已删除的 racy 入口同类漂移）。
fn spawn_bus_outbound_bridge(
    bus: std::sync::Arc<nemesis_bus::MessageBus>,
    cm_outbound_tx: tokio::sync::mpsc::Sender<nemesis_types::channel::OutboundMessage>,
) -> tokio::task::JoinHandle<()> {
    let mut rx = bus.subscribe_outbound();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(msg) => {
                    // BUG-20261113-138：接收侧（ChannelManager dispatch
                    // loop）已退出，这条消息无处投递——留痕再断桥。旧形态
                    // 静默 break，迟到的 turn 回复零痕迹蒸发，违背
                    // 「丢失必须留痕」（Lagged/Closed 两条姊妹路径都有
                    // 记录，唯此路径裸奔）。SendError 公开回收消息本体，
                    // 留痕不引入热路径拷贝。
                    if let Err(tokio::sync::mpsc::error::SendError(dead_msg)) =
                        cm_outbound_tx.send(msg).await
                    {
                        tracing::warn!(
                            channel = %dead_msg.channel,
                            chat_id = %dead_msg.chat_id,
                            content_len = dead_msg.content.len(),
                            "[Gateway] outbound bridge: ChannelManager receiver gone — outbound message dropped, breaking bridge"
                        );
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    // 接收侧真实丢失计入 bus 指标。
                    bus.record_outbound_lagged(n);
                    tracing::warn!(
                        "[Gateway] ChannelManager outbound bridge lagged {} messages",
                        n
                    );
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    break;
                }
            }
        }
    })
}

#[cfg(test)]
mod cov_tests;

/// 签名验证启动自验快照 → nemesis-web 只读状态结构（接入计划）。
/// None = 本进程没跑过自验（理论上不可能——main 阶段必调；测试装配兜底）。
fn signature_status_from_start_check()
-> Option<std::sync::Arc<nemesis_web::handlers::signature_status::SignatureVerifyStatus>> {
    let sc = crate::security::verify_policy::start_check()?;
    let (last_result, key_fp, detail) = match &sc.outcome {
        Some(o) => (Some(o.state.clone()), o.key_fp.clone(), o.detail.clone()),
        None if sc.degraded => (
            None,
            None,
            "无信任锚——签名验证降级 off（锁定版部署需先注入编译期锚）".to_string(),
        ),
        None => (
            None,
            None,
            "security.signature_verify=off——启动自验已跳过".to_string(),
        ),
    };
    Some(std::sync::Arc::new(
        nemesis_web::handlers::signature_status::SignatureVerifyStatus {
            mode: sc.mode.as_str().to_string(),
            locked: sc.locked,
            anchor_fp: sc.anchor_fp.map(|s| s.to_string()),
            last_result,
            key_fp,
            detail,
        },
    ))
}
