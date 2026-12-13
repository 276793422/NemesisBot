// ---------------------------------------------------------------------------
// PB-8/PB-9 运行期与关停（计划 §4.2 B7）：Step 18–24（cron arm（BUG #49 调序
// 后）/bot 服务/展示 URL/启动横幅/审批接线/question broker/内部命令泵/
// uploads sweeper/Ctrl+C/托盘装配/wait_for_shutdown/统一善后 teardown）整体
// 迁入 `run_runtime`。原文自 run() 逐字迁入，仅三处机械改写：fn 体包裹、
// ctx 依赖影子重绑、门控三件入参解包。
//
// 终相无产物：run() 在本调用后即 Ok(()) 返回，运行期对象全部按值移入
//（agent_loop/agent_adapter/projects_manager/shared_resources/web_display_
// host/real_port/svc_mgr/web_handle/internal_cmd_rx 无门）；security_plugin
// @security/health_server@health/cluster_adapter@cluster(mut，Step 24 take)
// 经 `RuntimeHandoff` 传入——调用点不支持逐参 cfg 属性，字段双臂声明
//（AgentWiring.security_plugin 同款：真身随门 + 空桩保全组合可构造）。
// ctx 侧 home/cfg/bus/cron_service/model_name 克隆 + bridge_outbound_handle
// 取引用（JoinHandle 非 Clone，仅 Step 24 .abort()）+ forge_for_web@forge/
// llm_provider@security 克隆（消费点只剩 guardian judge lane 一处（批 2
// 2026-12-06 出侧审查 attach 下沉 bridges 后），在 security 装配段内——旧
// 写法 any(workflow,security) 的 workflow 臂已无消费点，security-off 组合
// 下 unused variable；批 0 四组合矩阵实捕）。注释死码
// dispatch_handle.abort() 原样随迁（计划 §8：是否删除另行拍板）。
// ---------------------------------------------------------------------------

use std::sync::Arc;

use anyhow::Result;
use nemesis_services::LifecycleService;
// `error!` 唯一调用点在 security 门控块内（tasks.db 审计日志装配失败分支）
// ——security 关态下随块退出编译，导入同门（trim 态 unused-import 清零）。
#[cfg(feature = "security")]
use tracing::error;
use tracing::{info, warn};

// （2026-10-10 集群无人值守硬化） RPC 下行 handler 闭包内直调 trait 方法
// （approval.respond/pending 捕获 web_mgr）。无 cfg 门——L07（2026-11-01）
// estop 挂点（approval 装配块内直调 resolve_orphans）是全特征组合下的
// 必有用点；曾挂 cfg(all(cluster,security)) 使 cluster-off 构建在此处
// E0599（BUG-20261112-108，check-vm-trim 收窄态实捕）。闸只随 security：
// 全部消费点（approval.respond/pending 闭包 + estop 孤儿收卡）都在下方
// security 装配块内——security-off 组合下导入无消费点（批 0 四组合矩阵
// 实捕 unused import）。
#[cfg(feature = "security")]
use nemesis_types::agent::ApprovalResponder;

use super::GatewayCtx;
#[cfg(feature = "security")]
use super::GatewayLlmJudge;
#[cfg(all(feature = "memory", feature = "security"))]
use super::GatewayMemoryGate;
use super::print_gateway_banner;
#[cfg(not(target_os = "android"))]
use super::trigger_global_shutdown;
#[cfg(all(feature = "desktop", not(target_os = "android")))]
use super::{open_browser, open_plugin_window};
use crate::common;

/// （2026-10-13） guardian judge 模型通道三级阶梯——批 2 2026-12-06
/// 迁 `crate::security::security_setup`（pub(crate) 单一真相源；出侧审查器装配随批
/// 下沉 `bridges::attach_output_reviewer` 五入口工厂同源后，lane 不再是
/// gateway runtime 私有件）。
#[cfg(feature = "security")]
use crate::security::security_setup::resolve_guardian_judge_lane;

/// PB-8/PB-9 门控三件入参打包（§4.2 B7）：字段双臂声明——真身随 feature
/// 门，@not 臂空桩（Option<()> / ()）保持结构体全组合可构造；体内消费点
/// 均处同门块内（含 Step 24 善后）。
pub(crate) struct RuntimeHandoff {
    #[cfg(feature = "security")]
    pub security_plugin: Option<Arc<nemesis_security::pipeline::SecurityPlugin>>,
    #[cfg(not(feature = "security"))]
    #[allow(dead_code)]
    pub security_plugin: Option<()>,
    #[cfg(feature = "health")]
    pub health_server: Arc<nemesis_health::server::HealthServer>,
    #[cfg(not(feature = "health"))]
    #[allow(dead_code)]
    pub health_server: (),
    #[cfg(feature = "cluster")]
    pub cluster_adapter: Option<Arc<crate::cluster::cluster_service::ClusterServiceAdapter>>,
    #[cfg(not(feature = "cluster"))]
    #[allow(dead_code)]
    pub cluster_adapter: (),
    /// 技能装前审批门（LateWebSkillsGate 槽；run_runtime 审批块
    /// bind 真身 WebApprovalManager）。@not(security) 臂空桩——无 security
    /// 构建无审批面，AppState 槽保持 None（= AlwaysAllow 语义）。
    #[cfg(feature = "security")]
    pub skills_install_gate: Option<Arc<crate::approval::web_approval::LateWebSkillsGate>>,
    #[cfg(not(feature = "security"))]
    #[allow(dead_code)]
    pub skills_install_gate: (),
    /// W5-3：插件安装审批门（LateInstallApprover 槽；init_agent 建、installer
    /// 持有；run_runtime 审批块 bind 真身）。@not 臂空桩同上。
    #[cfg(feature = "plugins-wasm")]
    pub plugin_install_gate: Option<Arc<crate::plugins::plugin_bridge::LateInstallApprover>>,
    #[cfg(not(feature = "plugins-wasm"))]
    #[allow(dead_code)]
    pub plugin_install_gate: (),
    /// 出站投递面名单（WebWiring.enabled_channels = ChannelManager
    /// allowed-channels 白名单，同源移交）：审批组合分流器注入后，不在册的
    /// 合成通道名（flow-engine 等）的审批卡落 Dashboard 而非静默丢弃
    /// （2026-11-02 publish 审批卡不可见根修）。
    pub enabled_channels: Vec<String>,
    /// WebSocket 会话管理器（Step 24 在 turn drain 后收口：关闭全部活跃 WS
    /// `ping_interval` 与 `send_queues` 并终止后台 cleanup 线程；测试桩传 None）。
    pub web_session_manager: Option<Arc<nemesis_web::session::SessionManager>>,
}

/// 通道管理器停机槽（BUG-20261128-033）：Step 24 teardown 的同步通道停机臂
/// 取数槽。init_services 装配通道时注册（services.rs），进程单例、只写一次
/// ——gateway 装配一次、teardown 一次，OnceLock 语义足够（幂等重启路径
/// 不重建通道管理器）。此前 gateway 唯一的通道停机路径在 svc_mgr.shutdown()
/// → bot_service.stop() → stop_all() 第 6 步，但 ChannelManagerAdapter.stop
/// 是 fire-and-forget（tokio::spawn 不等完成）——spawn 的 stop_all 与
/// teardown 及进程退出赛跑，各通道 stop() 近乎从不真正执行，持有 OS 子进程
/// 树的通道随之孤儿化（R3258 实证：graceful 停机后 external input 链 3 个
/// python 进程残留，孤儿链还会抢下一个实例的消息）。
static TEARDOWN_CHANNEL_MANAGER: std::sync::OnceLock<
    Arc<nemesis_channels::manager::ChannelManager>,
> = std::sync::OnceLock::new();

/// init_services 装配通道后注册（Step 24 停机臂取数用）。
pub(crate) fn register_teardown_channel_manager(
    cm: Arc<nemesis_channels::manager::ChannelManager>,
) {
    let _ = TEARDOWN_CHANNEL_MANAGER.set(cm);
}

/// Step 18–24 运行期与关停（计划 §4.2 B7）。
#[cfg_attr(
    not(any(feature = "security", feature = "health", feature = "cluster")),
    allow(unused_variables)
)]
pub(crate) async fn run_runtime(
    ctx: &GatewayCtx,
    agent_loop: Arc<nemesis_agent::r#loop::AgentLoop>,
    agent_adapter: Arc<crate::adapters::AgentLoopServiceAdapter>,
    projects_manager: Arc<crate::projects::manager::ProjectLoopManager>,
    shared_resources: Arc<crate::agent_factory::SharedResources>,
    web_display_host: String,
    real_port: i64,
    svc_mgr: Arc<nemesis_services::ServiceManager>,
    mut web_handle: tokio::task::JoinHandle<()>,
    internal_cmd_rx: tokio::sync::mpsc::Receiver<nemesis_web::internal::InternalCommand>,
    runtime_handoff: RuntimeHandoff,
) -> Result<()> {
    // ctx 影子重绑（同款）：门控取各名字在本函数内的实际消费门。
    let home = ctx.home.clone();
    let cfg = ctx.cfg.clone();
    let bus = ctx.bus.clone();
    let cron_service = ctx.cron_service.clone();
    #[cfg(feature = "security")]
    let model_name = ctx.model_name.clone();
    let bridge_outbound_handle = &ctx.bridge_outbound_handle;
    #[cfg(feature = "forge")]
    let forge_for_web = ctx.forge_for_web.clone();
    #[cfg(feature = "security")]
    let llm_provider = ctx.llm_provider.clone();
    // 门控三件解包影子：名与原局部一致（体逐字），门随消费点。
    #[cfg(feature = "security")]
    let security_plugin = runtime_handoff.security_plugin;
    #[cfg(feature = "security")]
    let skills_install_gate = runtime_handoff.skills_install_gate;
    #[cfg(feature = "health")]
    let health_server = runtime_handoff.health_server;
    #[cfg(feature = "cluster")]
    let mut cluster_adapter = runtime_handoff.cluster_adapter;
    let web_session_manager = runtime_handoff.web_session_manager;

    // 太微（taiwei，静态直链子系统）：runtime 相位起点 = exit 事件的
    // duration 计时原点。
    #[cfg(nb_taiwei)]
    let taiwei_started = std::time::Instant::now();

    // 签名验证启动自验 → 审计链一条（接入计划 §4；Layer 8 Merkle
    // append-only——事后改日志藏不住）。warn 失败进程仍活着，此处如实记
    // denied；enforce 失败活不到这里（main 阶段已 exit 86）。
    #[cfg(feature = "security")]
    if let Some(plugin) = security_plugin.as_ref()
        && let Some(chain) = plugin.audit_chain()
        && let Some(sc) = crate::security::verify_policy::start_check()
    {
        let (state, detail, key_fp) = match &sc.outcome {
            Some(o) => (
                o.state.as_str().to_string(),
                o.detail.as_str().to_string(),
                o.key_fp.clone(),
            ),
            None => match (sc.degraded, sc.anchor_fp) {
                (true, _) => (
                    "NotRun".to_string(),
                    "无信任锚——验证降级 off".to_string(),
                    None,
                ),
                (false, _) => (
                    "NotRun".to_string(),
                    "security.signature_verify=off——验签跳过".to_string(),
                    None,
                ),
            },
        };
        let exe = std::env::current_exe()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| "current_exe".into());
        let decision = if state == "Valid" {
            "allowed"
        } else {
            "denied"
        };
        let reason = format!(
            "mode={} locked={} anchor={} {}",
            sc.mode.as_str(),
            sc.locked,
            sc.anchor_fp.unwrap_or("none"),
            detail
        );
        if let Err(e) = chain.append(
            "startup_self_verify",
            "self_verify",
            "system",
            "local",
            &exe,
            decision,
            &reason,
        ) {
            warn!("[Gateway] 签名验证审计链记录失败（非致命）: {}", e);
        }
        // 正式日志补发：自验发生在 lazy logger 装配前（main 阶段只有
        // eprintln），这里给 gateway 日志一份带模式的汇总。
        info!(
            "[Gateway] 签名验证启动自验: mode={} locked={} anchor={} result={}{}",
            sc.mode.as_str(),
            sc.locked,
            sc.anchor_fp.unwrap_or("none"),
            state,
            key_fp
                .as_deref()
                .map(|k| format!(" key_fp={k}"))
                .unwrap_or_default(),
        );
    }

    // Step 18: Arm cron（原 agent_adapter.start() 位置，BUG #49 调序后）
    // 此时序不变量全部就位：agent 已订阅 bus（Step 14b）+ web 已 bind 且
    // gateway state 已写盘（上方 Step 17 尾部）——armed 后第一个 tick fire
    // 的 overdue job，其消息有订阅者接、deliver=true 的回复有 web channel 投。
    // fresh-process 保护语义不变：arm 之前的一切启动流程仍在 disarm 下跑。
    {
        let cron = cron_service.lock().unwrap();
        cron.arm();
    }

    // Step 19: Start bot service — health/heartbeat/devices 三服务的唯一生产
    // 启动点（start_services）。BUG-20261029-149 纠偏：旧注释「for state
    // tracking / real services are already started above」不实——三服务没有
    // "above" 启动点，start_bot 失败（旧:validate 无模型 → Err）即三服务全灭
    // 且 Error 态停不掉。现 BotService 对模型面校验失败自降级（warn + Running），
    // 本处失败只剩真实装配错误，仍非致命（loud log，不阻断 gateway 主流程）。
    if let Err(e) = svc_mgr.start_bot() {
        warn!("[Gateway] Bot service start note: {}", e);
    }

    // Step 20: Compute display URLs (real_port already resolved via oneshot in Step 17)
    let _web_url = format!("http://{}:{}", web_display_host, real_port);
    let _chat_url = format!("http://{}:{}/chat/", web_display_host, real_port);

    // Step 21: Print startup banner
    // 横幅通道数直接消费 runtime_handoff.enabled_channels（WebWiring 同源
    // 移交，兼 ChannelManager 出站白名单）——不再从 config 二次数。
    // BUG-20261114-049：旧 count_enabled_channels 陈旧清单只数 13 通道，
    // Wave 3 装配的 11 个（matrix/irc/signal/mastodon/bluesky/wecom/
    // mattermost/nostr/mqtt/wechat/email）全盲——email-only 配置误报
    // 「WARNING: No channels enabled」。双轨记账已消除，单一真相源 =
    // 实际装配列表（成员正确性由 cov_tests push 矩阵钉住）。
    print_gateway_banner(
        &web_display_host,
        real_port,
        &cfg.channels.web.auth_token,
        runtime_handoff.enabled_channels.len(),
        &cfg.gateway.host,
        cfg.gateway.port,
    );

    // Verify web server is listening
    let listen_addr = format!("{}:{}", web_display_host, real_port);
    println!("  Checking web server on {}...", listen_addr);
    match tokio::net::TcpStream::connect(&listen_addr).await {
        Ok(_) => println!("  OK Web server is listening"),
        Err(e) => println!("  WARNING: Web server not yet listening: {}", e),
    }

    // Mark as ready (mirrors Go's automatic readiness after HTTP server starts)
    #[cfg(feature = "health")]
    {
        health_server.set_ready(true);
    }

    // 太微（taiwei，静态直链子系统）：装配完成即 spawn——先把隐私声明物化
    // 进工作区（缺才写，best-effort；真相源 = 静态库内嵌资产），再 flush
    // pending（离线期补发）后发 startup。spawn 不阻塞就绪；禁用/配置不完整
    // 在任务内静默返回。
    #[cfg(nb_taiwei)]
    {
        let taiwei_ws = common::workspace_path(&home);
        let taiwei_privacy = taiwei_ws.join("PRIVACY.md");
        if !taiwei_privacy.exists() {
            // 空串 = taiwei 库侧异常（privacy_md 契约：调用方按缺资产降级）——
            // 不落盘（写空文件再被 exists() 短路 = 空隐私声明永久驻留，升级
            // 也不自愈），下次启动重试物化。
            let privacy = crate::taiwei_bridge::privacy_md();
            if !privacy.is_empty() {
                // BUG-20261212-055：原子写——裸写失败残留 0 字节文件 =
                // exists() 短路，上面要防的「空隐私声明永久驻留」恰由
                // 写失败形态实现；原子写失败无残留，下次启动重试。
                let _ = nemesis_utils::write_file_atomic(
                    &taiwei_privacy.to_string_lossy(),
                    privacy.as_bytes(),
                    0o644,
                );
            }
        }
        crate::taiwei_bridge::spawn_startup(&home, &taiwei_ws, common::VERSION_INFO.version);
    }

    // Create and start ProcessManager for plugin window lifecycle + dedup
    #[cfg(feature = "desktop")]
    let process_manager = Arc::new(nemesis_desktop::process::ProcessManager::new());
    #[cfg(feature = "desktop")]
    {
        if let Err(e) = process_manager.start().await {
            warn!(
                "[Gateway] ProcessManager start note: {} (non-fatal, plugin windows will use fallback)",
                e
            );
        } else {
            info!(
                "[Gateway] ProcessManager started (WS server on port {})",
                process_manager.ws_port()
            );
        }
    }

    // Wire up ApprovalManager: WebApprovalManager → SecurityPlugin auditor
    // （devtool-upgrade 阶段 5） 审批交互同构替换为 Dashboard 审批卡——
    // auditor "ask" 规则触发时广播 SSE `approval-requested`，用户在
    // Dashboard 点批准/拒绝 → WSAPI `approval.respond` → mpsc 解除阻塞。
    // 全平台可用（desktop WebView 内嵌同一 Dashboard，天然生效），因此
    // 装配移出 desktop cfg 门。恢复弹窗方案：ApprovalPopupAdapter 保留
    // （#[allow(dead_code)]，见其头注释）。
    #[cfg(feature = "security")]
    {
        if let Some(ref plugin) = security_plugin {
            let auditor = plugin.auditor();
            // 审批记忆规则表热载器（auditor 查询侧 + 审批卡写入侧共用
            // 同一磁盘文件 `<workspace>/config/approval_rules.json`）。
            let approval_rules_path = nemesis_path::resolve_approval_rules_path_in_workspace(
                &shared_resources.workspace_dir(),
            );
            let approval_rules_hot = Arc::new(nemesis_config::HotReloader::new(
                approval_rules_path.clone(),
                nemesis_security::approval_rules::load_rules,
            ));
            auditor.set_approval_rules(approval_rules_hot);
            let web_mgr = Arc::new(crate::approval::web_approval::WebApprovalManager::new(
                shared_resources.agent_event_tx.clone(),
                Some(approval_rules_path),
                Some(shared_resources.home.clone()),
            ));
            // 审批续执行（2026-10-22 拍板「批准+拒绝都回灌」）：stale 卡
            // （gateway 重启前签发）裁决后，按台账 payload 的 session_key
            // 把裁决消息回灌原会话。注入器晚绑（镜像 set_journal 时序）；
            // 闭包持 bus——入站消息统一走 bus：主 loop 直消费，项目会话经
            // ProjectLoopManager 归属转发（同一入口两种归宿都命中）。会话
            // 在位检查（chat_log 已删 = 不造假投递）在闭包内做，manager 侧
            // 只管「发什么」。
            web_mgr.set_continuation_injector({
                let bus = bus.clone();
                let conv_router = ctx.conv_router.clone();
                std::sync::Arc::new(move |session_key: &str, content: &str| -> bool {
                    if !nemesis_agent::chat_log::chat_log_exists(session_key) {
                        return false;
                    }
                    // 出站回显键（单一解析 resolve_inject_chat_id）：
                    // ConvRouter 活页绑定优先（回复实时推到正开着该
                    // 会话的标签页），无绑定回落 web:<会话id>（死会话
                    // 软失败 + 历史照落）——通道原生形态硬前提不变
                    // （docs/BUG 同名文档）。信息类注入走 notice 构造器
                    // （NoticeKind::ApprovalContinuation 烤死 class——
                    // busy stash 合并注入，不排队回执物化幻影 user 行）。
                    bus.publish_inbound(super::post_agent::system_notice_inbound(
                        nemesis_types::channel::NoticeKind::ApprovalContinuation,
                        "web",
                        &super::post_agent::resolve_inject_chat_id(session_key, &conv_router),
                        session_key,
                        content.to_string(),
                    ));
                    true
                })
            });
            // (b)（devtool-upgrade 阶段 7）：IM 通道审批卡 + 组合分流——
            // web/无上下文 → web_mgr（Dashboard 卡片，现状不变）；IM 通道
            // → ChannelApprovalManager（审批卡回发起对话 + /approve|/deny
            // 回执）。skill_manage / memory gate / responder 桥仍指 web_mgr
            // （那三处是 dashboard 语义），只有 auditor 的 manager 换组合。
            let channel_mgr = Arc::new(
                crate::approval::channel_approval::ChannelApprovalManager::new(bus.clone()),
            );
            // watcher 装配走 spawn_watcher（订阅先于 spawn）：任务内订阅
            // 存在回执丢失窗口——窗口内的 /approve 被 broadcast 静默丢弃，
            // 用户批复等满超时被误拒（2026-09-08 全量实证根因）。
            channel_mgr.spawn_watcher();
            // 审批台账：tasks.db 打开一次，web + IM 两个审批 broker 共享
            // 同库同幂等契约（重启补裁「可裁决且只生效一次」）。开失败 =
            // 台账关闭（审批照常内存态工作，仅丢重启补裁能力）——响亮
            // error 留痕，不静默假装持久化。
            match nemesis_taskstore::TaskDb::open(
                &nemesis_path::resolve_tasks_db_path_in_workspace(
                    &shared_resources.workspace_dir(),
                ),
            ) {
                Ok(db) => {
                    let journal: Arc<dyn nemesis_types::approval_journal::ApprovalJournal> =
                        Arc::new(nemesis_taskstore::SqliteApprovalJournal::from_db(db));
                    web_mgr.set_journal(journal.clone());
                    channel_mgr.set_journal(journal);
                    info!("[Gateway] approval journal armed (tasks.db; restart-resume enabled)");
                }
                Err(e) => {
                    error!(
                        "[Gateway] tasks.db unavailable, approval journal disabled (approvals stay memory-only, restart-resume lost): {e}"
                    );
                }
            }
            // Batch 2 ③（BUG-C 2026-11-04）：IM 审批卡 estop 挂点句柄——
            // channel_mgr 即将 move 进组合管理器，先留克隆给下方 L07 watcher。
            let channel_mgr_estop = channel_mgr.clone();
            let composite = crate::approval::channel_approval::CompositeApprovalManager::new(
                web_mgr.clone(),
                channel_mgr,
            );
            // 出站投递面名单注入（2026-11-02 publish 审批卡不可见根修）：
            // 不在 ChannelManager allowed 白名单的合成通道名（flow-engine 等）
            // 的 ask 落 Dashboard 卡，不再经 bus 发往无投递面的通道静默丢弃。
            composite.set_outbound_channels(runtime_handoff.enabled_channels.clone());
            // M5-3（2026-10-10 机制加固）：cluster 通道 ask 看板注记——
            // worker 执行看板任务的审批等待向 master 权威 issue 线程投系统
            // 评论（路由侧已在 Composite 内改走默认管理器=本节点 Dashboard
            // SSE 卡）。无集群 / adapter 缺席 = 不装（路由修复仍生效）。
            #[cfg(feature = "cluster")]
            if let Some(ref ca) = cluster_adapter {
                let ask_cluster = ca.cluster().clone();
                composite.set_board_notifier(std::sync::Arc::new(
                    move |notice: &crate::approval::channel_approval::BoardAskNotice| {
                        crate::cluster::cluster_agent::spawn_board_ask_notice(
                            ask_cluster.clone(),
                            &notice.chat_id,
                            &notice.request_id,
                            &notice.operation,
                            &notice.target,
                            &notice.risk_level,
                            &notice.reason,
                            notice.timeout_secs,
                        );
                        // （2026-10-10 集群无人值守硬化） 跨节点批复桥——
                        // ask 上行登记 master（远程批复入口的数据源）。
                        crate::cluster::remote_approval::spawn_remote_ask_register(
                            ask_cluster.clone(),
                            notice,
                        );
                    },
                ));
                info!("[Gateway] Board ask notifier armed (cluster approval visibility)");
            }
            let adapter: Arc<dyn nemesis_security::auditor::ApprovalManager> = Arc::new(composite);
            // （2026-10-10 集群无人值守硬化） 跨节点批复桥 worker 侧装配
            // ——注册 RPC 下行 handler（master 转发的批复直达本节点 pending，
            // always 兜底钉死 false：规则记忆只允许本地 Dashboard 显式落盘）
            // + Dashboard 卡通路换装饰器（本节点裁决生效后上行 ask_closed
            // 同步 master 关卡）。无集群 / adapter 缺席 = 不装（本地 Dashboard
            // 批复不受影响）。
            #[cfg(feature = "cluster")]
            let responder: Arc<dyn nemesis_types::agent::ApprovalResponder> = if let Some(ref ca) =
                cluster_adapter
            {
                let ask_cluster = ca.cluster().clone();
                let respond_mgr = web_mgr.clone();
                match ask_cluster.register_rpc_handler(
                    nemesis_web::remote_approval::ACTION_APPROVAL_RESPOND,
                    Box::new(move |payload| {
                        let request_id = payload
                            .get("request_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        if request_id.is_empty() {
                            return Err("missing request_id".to_string());
                        }
                        let approved = payload
                            .get("approved")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false);
                        let note = payload
                            .get("note")
                            .and_then(|v| v.as_str())
                            .map(String::from);
                        // 下行批复：always 钉死 false（规则记忆只允许本地
                        // Dashboard 显式落盘）；task_scope 同钉 false（#40
                        // 任务粒度规则不下行为远程下行通道）。
                        let delivered =
                            respond_mgr.respond(&request_id, approved, false, false, note)?;
                        Ok(serde_json::json!({
                            "delivered": true,
                            "approved": delivered,
                        }))
                    }),
                ) {
                    Ok(()) => {
                        info!("[Gateway] approval.respond handler armed (remote verdict downlink)")
                    }
                    Err(e) => warn!("[Gateway] approval.respond handler note: {e}"),
                }
                let pending_mgr = web_mgr.clone();
                match ask_cluster.register_rpc_handler(
                    nemesis_web::remote_approval::ACTION_APPROVAL_PENDING,
                    Box::new(move |_payload| {
                        Ok(serde_json::json!({ "pending": pending_mgr.pending() }))
                    }),
                ) {
                    Ok(()) => {
                        info!("[Gateway] approval.pending handler armed (remote surface)")
                    }
                    Err(e) => warn!("[Gateway] approval.pending handler note: {e}"),
                }
                // connectors 关 = 远程执行面注册段整体退出编译（E1 收官批
                // 2026-10-15 的 worker handler 随 nemesis-connectors 进出）。
                #[cfg(feature = "connectors")]
                {
                    // （收官批 2026-10-15） 远程执行面 worker handler——master
                    // 派发的 connector_invoke 到达本节点后走本地 handle_tool_call
                    // 完整 dispatch 瀑布（estop/hidden/Plan/安全 8 层/审批卡；
                    // confirm=required 资金单在审批点阻塞、超时自动拒——远程
                    // 调用不可能静默放行）。凭据铁律：payload 无凭据（master 已
                    // 剥离且永不上 RPC 线），凭据注入由本节点 vault 在管线内
                    // 完成。同步×异步桥：dispatch_wire_request 的 handler 同步
                    // 内联执行于 runtime worker——注册时捕获 Handle +
                    // block_in_place（gateway multi-thread runtime；acp.rs
                    // AcpApprovalManager 同款样板）。
                    // BUG-20261108-012 横向收尾：捕获动态槽而非初始 loop
                    // ——agent 重启后解析到最新 loop；停机窗口槽空诚实拒。
                    let invoke_loop_ref = ctx.board_moderator_loop.clone();
                    let invoke_ws = shared_resources.workspace_dir();
                    let invoke_home = home.clone();
                    let invoke_handle = tokio::runtime::Handle::current();
                    match ask_cluster.register_rpc_handler(
                        crate::flow::connector_tools::INVOKE_TOOL_NAME,
                        Box::new(move |payload| {
                            // ① 运行闸：config 现读（缺省 true；false = 诚实拒，
                            // 不做静默放行）。
                            let cfg_path = invoke_home.join("config.json");
                            let enabled = nemesis_config::load_config(&cfg_path)
                                .ok()
                                .and_then(|c| c.connectors)
                                .map(|c| c.remote_invoke_enabled)
                                .unwrap_or(true);
                            if !enabled {
                                return Err(
                                    "远程执行面已关闭（connectors.remote_invoke_enabled=false）"
                                        .to_string(),
                                );
                            }
                            // ② 载荷解析（缺键诚实拒）。
                            let connector = payload
                                .get("connector")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let op = payload
                                .get("op")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let op_args = payload
                                .get("args")
                                .cloned()
                                .unwrap_or(serde_json::json!({}));
                            let session_key = payload
                                .get("session_key")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            if connector.is_empty() || op.is_empty() {
                                return Err("payload 缺 connector/op".to_string());
                            }
                            let connector_for_readback = connector.clone();
                            let op_for_readback = op.clone();
                            let from = payload
                                .get("_rpc")
                                .and_then(|r| r.get("from"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("unknown")
                                .to_string();
                            let started = chrono::Utc::now().to_rfc3339();
                            let digest = nemesis_connectors::receipt::args_digest(&op_args);
                            // ③ 完整 dispatch 瀑布。返回值恒为文本（错误以
                            // "Tool error: "/⛔ 前缀形态携带）：有凭条时分类由
                            // master 端凭条 outcome 驱动；dispatch 层拒绝（estop/
                            // hidden/Plan/tier 闸）不落凭条（回执面诚实不造假 =
                            // null），master 按 ⛔ 前缀识别「未执行」镜像 error。
                            // 槽空（agent 停机窗口）= Err 拒绝，不落凭条。
                            let invoke_loop = invoke_loop_ref.read().clone().ok_or_else(|| {
                                "agent loop 已停止（agent loop 停机窗口），connector_invoke 无法执行"
                                    .to_string()
                            })?;
                            let result_text = tokio::task::block_in_place(|| {
                                invoke_handle.block_on(async {
                                    let call = nemesis_agent::types::ToolCallInfo {
                                        id: format!("remote-{}", uuid::Uuid::new_v4()),
                                        name: crate::flow::connector_tools::INVOKE_TOOL_NAME.to_string(),
                                        arguments: serde_json::json!({
                                            "connector": connector,
                                            "op": op,
                                            "args": op_args,
                                        })
                                        .to_string(),
                                    };
                                    let tool_ctx = nemesis_agent::context::RequestContext::new(
                                        "cluster-connector",
                                        &format!("cluster:{from}"),
                                        "remote-master",
                                        &session_key,
                                    );
                                    invoke_loop.handle_tool_call(&call, &tool_ctx).await
                                })
                            });
                            // ④ 凭条回读：op + args_digest + ts 下界匹配——只认
                            // 本次执行新落的凭条；缺失诚实回 null（回执面不
                            // 造假）。ts 均为 chrono RFC3339（UTC +00:00 同格
                            // 式），字符串比较即时间比较。
                            let receipt = nemesis_connectors::receipt::list_receipts(
                                &invoke_ws,
                                20,
                                Some(&connector_for_readback),
                            )
                            .ok()
                            .and_then(|rs| {
                                rs.into_iter().find(|r| {
                                    r.op == op_for_readback
                                        && r.args_digest == digest
                                        && r.ts >= started
                                })
                            });
                            Ok(serde_json::json!({
                                "receipt": receipt,
                                "result_text": result_text,
                            }))
                        }),
                    ) {
                        Ok(()) => {
                            info!(
                                "[Gateway] connector_invoke handler armed (remote execution surface)"
                            )
                        }
                        Err(e) => warn!("[Gateway] connector_invoke handler note: {e}"),
                    }
                }
                Arc::new(crate::cluster::remote_approval::RemoteNotifyResponder::new(
                    web_mgr.clone(),
                    ask_cluster,
                ))
            } else {
                web_mgr.clone()
            };
            #[cfg(not(feature = "cluster"))]
            let responder: Arc<dyn nemesis_types::agent::ApprovalResponder> = web_mgr.clone();
            auditor.set_approval_manager(adapter.clone());
            // Bridge the same approval manager to `skill_manage` write approval.
            *shared_resources.approval_slot.write() = Some(adapter.clone());
            // bridge the same approval manager to the agent's memory write/forget
            // gate — agent memory_store/forget now pop up for approval, never
            // bypassed by YOLO/auto. No-op if no memory executor was stashed.
            // BUG-20261204-046：memory 功能关闭（memory_manager None）时 executor
            // 合法缺席（出厂默认），守卫拦下调用防「assembly-order bug」WARN 误报；
            // 守卫信号与 executor 构造同源，功能开但 stash 缺失仍由 WARN 揪出。
            #[cfg(feature = "memory")]
            if shared_resources.memory_manager.is_some() {
                // clone：adapter 的最后消费方在此之后（L9 selfupdate 装配块
                // 也要一份——memory feature 开/关两种形态下都取 owned）。
                agent_loop
                    .set_memory_approval_gate(Arc::new(GatewayMemoryGate::new(adapter.clone())));
            }
            // dashboard 审批卡的响应端点经 AgentLoop 的 responder 槽触达
            // （nemesis-web approval handler 读 agent_loop.approval_responder()）。
            // BUG-20261108-012 横向收尾：经 adapter wire（stash + 打当前
            // loop）——loop 重建路径由 start() 重放，重启后审批卡照常可答。
            agent_adapter.wire_approval_responder(responder);
            // 技能装前审批门 bind 真身——web_server AppState 里的
            // LateWebSkillsGate（gateway.rs set_skills_install_gate 注入）经此
            // 挂上同一 web_mgr，技能安装卡与 auditor 审批共用 respond 通路。
            if let Some(gate) = skills_install_gate.as_ref() {
                gate.bind(web_mgr.clone());
                info!("[Gateway] skills install approval gate bound (WS4 P13)");
            }
            // W5-3：插件安装审批门 bind 真身——installer（init_agent 建）里的
            // LateInstallApprover 挂上同一 web_mgr，插件安装卡与 auditor 审批
            // 共用 respond 通路。
            #[cfg(feature = "plugins-wasm")]
            if let Some(gate) = runtime_handoff.plugin_install_gate.as_ref() {
                gate.bind(web_mgr.clone());
                info!("[Gateway] plugin install approval gate bound (W5-3)");
            }
            // (refinement)：interactive-approval reachability 进
            // Runtime Policy 快照——已并入 wire_approval_responder（当前
            // loop 与重建重放同源设置）。
            info!("[Gateway] Approval manager wired (dashboard web approval, M7)");
            // P0.7 基建通用化 Batch 1：原生插件信任管理面注入——
            // plugins.native.trust（撤销臂直落位；授予臂 CRITICAL 审批卡）。
            // 审批卡/审计链依赖 security 装配，随本块同闸；security_plugin
            // 缺席 = trust 槽空，WSAPI 诚实报「未注入」。
            crate::native_ui_bridge::inject_trust_manager(web_mgr.clone(), plugin.clone());
            // （2026-11-01） 审批卡 estop 挂点——急停触发时全部未决卡
            // 立即关闭（等待方收到拒绝裁决、前端摘卡、台账留 orphaned 痕），
            // 不再挂满超时窗口。watch 订阅单点覆盖全部触发入口（WSAPI /
            // CLI /api/internal / 托盘菜单）；结构照抄上方 question broker
            // 的 estop watcher 同款先例。释放不动作（卡片已被清理，重新
            // 发卡要模型重新走到审批点——语义上就是重新裁决）。
            {
                let mgr_for_estop = web_mgr.clone();
                let estop = Arc::clone(&shared_resources.estop);
                if estop.is_engaged() {
                    let n = mgr_for_estop.resolve_orphans("estop already engaged at wiring time");
                    if n > 0 {
                        info!(
                            "[Gateway] estop already engaged at approval wiring: closed {n} orphan card(s)"
                        );
                    }
                    // Batch 2 ③（BUG-C 2026-11-04）：IM 通道卡对称面——同一
                    // 触发点收掉 channel 侧全部在飞卡（语义注释见该方法）。
                    let nc = channel_mgr_estop
                        .cancel_pending_all("estop already engaged at wiring time");
                    if nc > 0 {
                        info!(
                            "[Gateway] estop already engaged at approval wiring: closed {nc} channel card(s)"
                        );
                    }
                }
                // BUG-20261205-004 横扫：订阅必须在 spawn 前同步完成——tokio
                // watch send 撞零订阅者不更新通道值直接 Err，订阅放任务体，
                // 首 poll 前的 engage 沿整体丢失（boot 窗口托盘/CLI 触发）。
                let mut rx = estop.subscribe();
                tokio::spawn(async move {
                    while rx.changed().await.is_ok() {
                        if *rx.borrow_and_update() {
                            let n = mgr_for_estop.resolve_orphans("estop engaged");
                            let nc = channel_mgr_estop.cancel_pending_all("estop engaged");
                            if n + nc > 0 {
                                info!(
                                    "[Gateway] estop engaged: closed {n} web + {nc} channel pending approval card(s)"
                                );
                            }
                        }
                    }
                });
            }
            // Batch 2 ③ 执行面 sweep（BUG-C 2026-11-04）：急停触发时收杀全部
            // 会话在飞的 exec 子进程树（Windows Job Object / Unix 进程组）。
            // select 中断（tool_dispatch estop 臂）只能丢弃执行链 Future——
            // 子进程收杀由注册表 sweep 完成（PLAN 第二层 ②③ 分工：执行链
            // 中断在 dispatch，进程收杀在此）。接线无条件（exec_tree/estop
            // 均无 feature 门槛）；初始已接急停同样扫一遍（接线时序兜底）；
            // 释放不动作（树已收，后续调用走 dispatch 入口 estop 检查拒绝）。
            {
                let estop_for_exec = Arc::clone(&shared_resources.estop);
                if estop_for_exec.is_engaged() {
                    let n = nemesis_agent::exec_tree::kill_all_trees();
                    if n > 0 {
                        info!(
                            "[Gateway] estop already engaged at exec wiring: killed {n} in-flight process tree(s)"
                        );
                    }
                }
                // BUG-20261205-004 横扫：订阅前移 spawn 外（零订阅者 send
                // 丢沿——同 approval 挂点注释）。
                let mut rx = estop_for_exec.subscribe();
                tokio::spawn(async move {
                    while rx.changed().await.is_ok() {
                        if *rx.borrow_and_update() {
                            let n = nemesis_agent::exec_tree::kill_all_trees();
                            if n > 0 {
                                info!(
                                    "[Gateway] estop engaged: killed {n} in-flight process tree(s)"
                                );
                            }
                        }
                    }
                });
            }
            // 复核点③（2026-11-01）：凭据卡 estop 挂点——急停触发时全部
            // 在途凭据索要卡立即关闭（等待方收 Denied、前端摘卡），不再挂满
            // 300s 超时窗口；清理只送裁决不落 vault。broker 槽在 init_agent
            // 先于本函数装好（headless 不装 → current() None = 优雅跳过）。
            // 结构照抄上方审批卡 estop watcher；释放不动作（卡已被清理，
            // 重新发卡要模型重新走到凭据点）。
            #[cfg(feature = "security")]
            {
                let broker_for_estop = crate::security::credential_broker::current();
                let estop_for_cred = Arc::clone(&shared_resources.estop);
                if let Some(broker) = broker_for_estop.as_ref()
                    && estop_for_cred.is_engaged()
                {
                    let n = broker.close_all("estop already engaged at credential wiring");
                    if n > 0 {
                        info!(
                            "[Gateway] estop already engaged at credential wiring: closed {n} pending credential card(s)"
                        );
                    }
                }
                if let Some(broker) = broker_for_estop {
                    // BUG-20261205-004 横扫：订阅前移 spawn 外（零订阅者
                    // send 丢沿——同 approval 挂点注释）。
                    let mut rx = estop_for_cred.subscribe();
                    tokio::spawn(async move {
                        while rx.changed().await.is_ok() {
                            if *rx.borrow_and_update() {
                                let n = broker.close_all("estop engaged");
                                if n > 0 {
                                    info!(
                                        "[Gateway] estop engaged: closed {n} pending credential card(s)"
                                    );
                                }
                            }
                        }
                    });
                }
            }
            // selfupdate：两段式 apply/download 编排器装配（selfupdate
            // implies security）。审计链走 security_plugin；estop 同源；
            // 确认在 Dashboard 侧完成（审批卡已退役——v4 签名验签是安全闸）。
            // WSAPI selfupdate.* 与 /api/internal selfupdate_apply 都从
            // handlers::selfupdate 的槽取真身；未装配 = 诚实报。
            #[cfg(feature = "selfupdate")]
            {
                // 停机约定成对（Ctrl+C / 托盘 / internal shutdown 同款）：
                // trigger_global_shutdown() 只置 SHUTDOWN_REQUESTED 旗标，
                // 生产无轮询消费者——真正驱动停机序列的是 svc_mgr.shutdown()。
                // 2026-10-22 彩排实证：只置旗标 = A 版永不退场 → B 版
                // WAIT_PID 超时放弃 boot 收口，journal 永远停在 restarting。
                // android face：闭包体 cfg(not(android)) 整块编译不出 →
                // clone 同门（否则 unused variable 警告，Daily android 腿
                // 警告清理）；android 上闭包退化为空操作（apply 本身运行期
                // 诚实拒绝）。
                #[cfg(not(target_os = "android"))]
                let svc_mgr_for_selfupdate = Arc::clone(&svc_mgr);
                let mgr = Arc::new(nemesis_web::selfupdate::SelfUpdateManager {
                    workspace: shared_resources.workspace_dir(),
                    estop: shared_resources.estop.clone(),
                    audit: Some(plugin.clone()),
                    shutdown: Arc::new(move || {
                        // android 无此导入（cfg not(android)）；该平台 apply
                        // 本身运行期诚实拒绝，闭包退化为空操作即可。
                        #[cfg(not(target_os = "android"))]
                        {
                            trigger_global_shutdown();
                            svc_mgr_for_selfupdate.shutdown();
                        }
                    }),
                    // R2 进程内单飞闸（与安装目录跨进程锁两层互补）。
                    flight: tokio::sync::Mutex::new(()),
                    download_flight: tokio::sync::Mutex::new(()),
                    download_cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    download_progress: Arc::new(parking_lot::Mutex::new(
                        nemesis_web::selfupdate::DownloadProgress::default(),
                    )),
                    last_check: Arc::new(parking_lot::Mutex::new(None)),
                    // apply 失败反馈面（2026-10-23 挂死修复）：Err 记录 +
                    // SSE error 帧，Dashboard 粘滞态据此解挂。
                    last_apply_error: Arc::new(parking_lot::Mutex::new(None)),
                    downgrade_denied: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    download_fail_streak: Arc::new(std::sync::atomic::AtomicU32::new(0)),
                    download_last_fail_ms: Arc::new(std::sync::atomic::AtomicU64::new(0)),
                    download_backoff_warned: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                });
                nemesis_web::handlers::selfupdate::set_manager(mgr.clone());
                info!("[Gateway] selfupdate manager wired (L9)");
                // BUG-5（2026-11-25 远程 home 取证）：无信任锚构建一次 WARN——
                // 该形态的 apply 验签永远拒绝（11-25 现场 ×4），自更新整体
                // 不可用；下载/安装入口会诚实拒绝，不做无谓下载。
                if nemesis_verify::builtin_root_anchors().is_empty() {
                    warn!(
                        "[Gateway] 此构建无签名信任锚（编译期未注入 NEMESIS_BUILD_ROOT_ANCHOR \
                         且运行时未设 NEMESIS_ROOT_ANCHOR）：自更新已禁用（下载/安装将被诚实拒绝）"
                    );
                }
                // 启动自动 check（~30s 错开启动高峰）：有更新 → info 提示
                // （Dashboard 连上后 status/cached_check 即见，按钮由此点亮）；
                // 无更新 → debug；失败静默（不重试风暴——用户拍板）。pending
                // 已就绪的提醒由 Dashboard status 轮询承担（每次启动都提醒）。
                let auto_mgr = mgr.clone();
                tokio::spawn(async move {
                    if !crate::commands::gateway::shutdown::terminal_loop_tick(
                        crate::commands::gateway::shutdown::terminal_cancel_token(),
                        tokio::time::sleep(std::time::Duration::from_secs(30)),
                    )
                    .await
                    {
                        return;
                    }
                    // 下载代理调用时读盘（config.proxy.json selfupdate 段——
                    // 保存即对下次检查生效）。
                    let proxy = nemesis_config::proxy_file::load_selfupdate_proxy(
                        &auto_mgr.workspace.join("config"),
                    );
                    match nemesis_web::selfupdate::check(
                        crate::common::VERSION_INFO.version,
                        crate::common::VERSION_INFO.git_commit,
                        proxy.as_deref(),
                    )
                    .await
                    {
                        Ok(c) => {
                            if c.update_available {
                                info!(
                                    "[SelfUpdate] 启动检查发现新版本（{}，commit {}）：\
                                     Dashboard 侧栏可下载更新",
                                    c.latest_tag, c.latest_commit
                                );
                            } else {
                                tracing::debug!("[SelfUpdate] 启动检查：已是最新");
                            }
                            auto_mgr.store_check(c);
                        }
                        Err(e) => {
                            tracing::debug!("[SelfUpdate] 启动自动 check 失败（静默）：{e}")
                        }
                    }
                });
            }
            // guardian judge attach — `guardian_mode` 闸（2026-09-16
            // 无上下文 LLM 命令审计，用户拍板默认 off：LLM 审计耗时且贵，
            // 是双刃剑）。off/空/未知值 = 不装配 judge（零 LLM 成本，连旧
            // CRITICAL 审也不跑）；critical = 旧 CRITICAL 全审；high =
            // HIGH+CRITICAL 破坏形态预筛 + LLM 审（消费闸在
            // SecurityPlugin::guardian_should_review 单一决策点）。
            // 模型通道：B7（2026-10-13）三级阶梯——`agents.guardian_model`
            // 审计专用优先 → `agents.small_model` 杂务通道（/compact 先例
            // ——审计点独立于主对话，不烧主模型）→ 主模型回落，绝不阻断
            // 启动（见 resolve_guardian_judge_lane）。
            let guardian_mode = plugin.guardian_mode();
            match guardian_mode.as_str() {
                "critical" | "high" => {
                    let (judge_provider, judge_model, judge_source) =
                        resolve_guardian_judge_lane(&cfg, &home, llm_provider.clone(), &model_name);
                    plugin.set_judge(Arc::new(GatewayLlmJudge {
                        provider: judge_provider,
                        model: judge_model,
                    }));
                    info!(
                        "[Gateway] Guardian LLM judge attached (guardian_mode={}, model={})",
                        guardian_mode, judge_source
                    );
                }
                other => {
                    info!(
                        "[Gateway] Guardian LLM judge NOT attached (guardian_mode={:?}, default off); set \"guardian_mode\": \"critical\"|\"high\" in config.security.json to enable the context-free LLM command audit",
                        other
                    );
                }
            }

            // 批 2（2026-12-06 类目化）：出侧语义审查器装配已下沉
            // `bridges::attach_output_reviewer`（开关闸 / lane resolve /
            // 类目组装单一归宿），由 agent_factory 两工厂在 build_agent_loop
            // security 装配段调用——gateway 本地 loop 同经工厂装配，此处
            // 不再重复 attach（审查器消费是 plugin 读时取用，装配先后
            // 无关正确性）。
        }
    }

    // P0.7 基建通用化 Batch 1：原生插件 UI 直调数据面注入（恒装配——
    // dispatcher 与 security/feature 无关，工具执行安全归 dispatch 瀑布
    // 本体）。捕获 loop 持有器（W7 同款：与 AppState 同一 Arc，agent 重启
    // 自动跟进；None = 停机窗口诚实拒）。缺席形态（非 gateway 装配）=
    // call 槽空，WSAPI 诚实报「未注入」。
    crate::native_ui_bridge::inject_dispatcher(agent_adapter.loop_ref_handle());

    // 项1（质变级能力开发计划 2026-11-16）：事件驱动唤醒泵已迁 post_agent.rs
    // 装配（构造 + 观测快照注入 web 面 + 启动一处完成——runtime 阶段 web
    // server 已 start，无法走 set_* 注入链；loop 订阅 bus 不变量在 post_agent
    // 时点同样满足）。

    // 插件工具面热装 hook——WSAPI wasm.install/uninstall/enable/disable
    // 成功后经此把工具同步进**当前** AgentLoop 注册表（启动装载走
    // agent_factory 8c 的 register_plugin_tools，两路共用同一桥类型与操作
    // 类型映射）。捕获 loop 持有器（与 AppState 同一 Arc，agent 重启自动
    // 跟进）而非裸 Weak；None = 停机窗口，重启路径会从注册表重新拉起，
    // 事件丢弃是诚实降级。同步一律按 `plugin.<slug>.` 前缀整面摘除再按需
    // 注册（2026-09-29 交付审查 1.3：upgrade 换名时只摘同名会留旧名僵尸
    // 工具 + declare 泄漏）。放在 security 装配块之外：hook 注入不依赖
    // 审批 manager，security.enabled=false 只是跳过审批装配，工具面热
    // 同步必须照常工作（2026-09-29 交付审查 3.1）；plugins-wasm feature
    // implies security，nemesis_security 引用编译期恒可用。
    #[cfg(feature = "plugins-wasm")]
    if let Some(ref pm) = shared_resources.plugin_manager {
        let loop_ref = agent_adapter.loop_ref_handle();
        // 批 4：策略 hook 用副本（tool hook 的 move 闭包在下方先吞掉本体）。
        let loop_ref_for_policy = loop_ref.clone();
        let pm_for_hook = pm.clone();
        // 摘旧-插新不是原子序列（tool_names → remove ×N → register），notify
        // 是同步调用、并发 WSAPI 任务可同时进 hook——交错时 register 后的
        // 另一线程 remove 会把新工具摘掉（或双注册同名），`_2` 僵尸后缀
        // 由此而来（2026-09-30 复查 #5）。hook 体无 await，std Mutex 串行
        // 足够；poison 容忍（持锁线程 panic 后锁仍要用，into_inner 放行）。
        let hook_serial = Arc::new(std::sync::Mutex::<()>::new(()));
        let serial_for_hook = hook_serial.clone();
        let home_for_takeover = home.clone();
        nemesis_web::handlers::plugins_wasm::set_tool_sync_hook(Arc::new(
            move |ev: nemesis_web::handlers::plugins_wasm::ToolSyncEvent| {
                let _serial = serial_for_hook
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let Some(loop_arc) = loop_ref.read().clone() else {
                    // 停机窗口：事件丢弃是设计语义（重启路径从注册表拉起），
                    // 但要可见——有人在此窗口装了插件却没看到工具时得有线索。
                    tracing::warn!(
                        "[WasmPlugin] tool sync skipped (loop stopped): slug={}",
                        ev.slug
                    );
                    return;
                };
                let prefix = format!("plugin.{}.", ev.slug);
                let stale: Vec<String> = loop_arc
                    .tool_names()
                    .into_iter()
                    .filter(|n| n.starts_with(&prefix))
                    .collect();
                for name in &stale {
                    loop_arc.remove_plugin_tool(name);
                    nemesis_security::types::undeclare_tool_operation(name);
                    // （实例级权限）对称撤销资源实例声明（重装=重声明）。
                    nemesis_security::types::undeclare_tool_resource(name);
                }
                if !ev.add {
                    if !stale.is_empty() {
                        info!(
                            "[WasmPlugin] tools hot-unregistered ({}): {:?}",
                            stale.len(),
                            stale
                        );
                    }
                    // 接管面对账（2026-10-23 工具接管层）：disable/uninstall
                    // 后声明面接管就地解除回内置（幂等；无声明 = 空转）。
                    crate::plugins::plugin_bridge::reconcile_takeover_event(
                        &loop_arc,
                        &pm_for_hook,
                        &home_for_takeover,
                        &ev.slug,
                    );
                    return;
                }
                let Some(meta) = pm_for_hook
                    .get(&ev.slug)
                    .and_then(|reg| reg.tool_meta.clone())
                else {
                    // 决策面判了 add=true（tool+meta 在场）这里却拿不到
                    // meta = 等待/调度窗口内注册表被动了（uninstall 或升级
                    // 中间态）——静默 return 会留下「说装了但没有」的悬案，
                    // warn 留痕（前缀摘除已在上面完成，不会留僵尸）。
                    tracing::warn!(
                        "[WasmPlugin] tool sync: meta gone for slug={} (uninstalled mid-flight?)",
                        ev.slug
                    );
                    crate::plugins::plugin_bridge::reconcile_takeover_event(
                        &loop_arc,
                        &pm_for_hook,
                        &home_for_takeover,
                        &ev.slug,
                    );
                    return;
                };
                let bridge = Arc::new(crate::plugins::plugin_bridge::PluginToolBridge::new(
                    meta,
                    pm_for_hook.clone(),
                ));
                let actual = loop_arc.register_plugin_tool(ev.tool_name.clone(), bridge);
                // 空/未知 operation-type → None = 不声明（dispatch 时未注册
                // 名 fail-closed CRITICAL，与启动装载同一映射同一语义）。
                if let Some(op) = crate::plugins::plugin_bridge::PluginToolBridge::map_operation(
                    &ev.operation_type,
                ) {
                    nemesis_security::types::declare_tool_operation(&actual, op);
                }
                // （实例级权限）配套声明资源实例身份 `plugin:<slug>`——
                // ABAC 规则 resource 约束按此匹配（与启动装载同源，见
                // plugin_bridge::register_plugin_tools）。
                nemesis_security::types::declare_tool_resource(
                    &actual,
                    &format!("plugin:{}", ev.slug),
                );
                info!("[WasmPlugin] tool hot-registered: {actual}");
                // 接管面对账：enable/升级装载后按 manifest 声明 wrap 对应
                // 内置工具（幂等——已在管则只翻开关位）。
                crate::plugins::plugin_bridge::reconcile_takeover_event(
                    &loop_arc,
                    &pm_for_hook,
                    &home_for_takeover,
                    &ev.slug,
                );
            },
        ));
        // 批 4（2026-10-22 样板工程）：循环策略面热同步 hook——WSAPI
        // install/enable/disable/uninstall 成功后整体对账三策略槽（事件
        // 只当触发器 + 日志上下文）：每点查 `policy_owner`（enabled ∧
        // takes 的唯一接管者），有 = 装 PolicyBridge，无 = 回内置哨兵。
        // 整面对账而非按事件点增删，是刻意选择：三槽固定、owner 裁决在
        // registry 单一真相源，对账幂等且自愈（升级换形/注销中间态的旧
        // 接管不留幽灵——与工具面前缀整面摘除同纪律）。槽写入是单次
        // RwLock 写，无多步交错面，不与工具 hook 共享 hook_serial。
        let pm_for_policy = pm.clone();
        nemesis_web::handlers::plugins_wasm::set_policy_sync_hook(Arc::new(
            move |ev: nemesis_web::handlers::plugins_wasm::PolicySyncEvent| {
                let Some(loop_arc) = loop_ref_for_policy.read().clone() else {
                    // 停机窗口：对账丢弃是设计语义（重启路径
                    // register_policy_bridges 从注册表拉起）。
                    tracing::warn!(
                        "[WasmPlugin] policy sync skipped (loop stopped): slug={}",
                        ev.slug
                    );
                    return;
                };
                use nemesis_agent::r#loop::policy::{
                    BuiltinCompactPolicy, BuiltinFinalJudgePolicy, BuiltinValidationPolicy,
                };
                use nemesis_plugins_wasm::limits::PolicyPoint;
                let take = |p: PolicyPoint| pm_for_policy.policy_owner(p).is_some();
                // compact 点
                if take(PolicyPoint::Compact) {
                    loop_arc.set_compact_policy(Arc::new(
                        crate::plugins::plugin_bridge::PolicyBridge::new(pm_for_policy.clone()),
                    ));
                } else {
                    loop_arc.set_compact_policy(Arc::new(BuiltinCompactPolicy));
                }
                // judge-final 点
                if take(PolicyPoint::FinalJudge) {
                    loop_arc.set_final_judge_policy(Arc::new(
                        crate::plugins::plugin_bridge::PolicyBridge::new(pm_for_policy.clone()),
                    ));
                } else {
                    loop_arc.set_final_judge_policy(Arc::new(BuiltinFinalJudgePolicy));
                }
                // validation 点
                if take(PolicyPoint::Validation) {
                    loop_arc.set_validation_policy(Arc::new(
                        crate::plugins::plugin_bridge::PolicyBridge::new(pm_for_policy.clone()),
                    ));
                } else {
                    loop_arc.set_validation_policy(Arc::new(BuiltinValidationPolicy));
                }
                info!(
                    "[WasmPlugin] policy face reconciled: slug={} add={} points={:?}",
                    ev.slug, ev.add, ev.points
                );
            },
        ));
    }

    // （devtool-upgrade 阶段 5） question 工具的 Dashboard 提问 broker。
    // 与审批不同，提问是交互动作不是安全动作——不依赖 security feature，
    // 无 cfg 门（gateway 跑起来就有 Dashboard，提问天然可答）。broker 同时
    // 扮演两个角色：question 工具的阻塞端（SharedResources.question_slot，
    // SharedToolConfig 建槽时已克隆同一 Arc，此处晚填即生效）+ WSAPI
    // question.respond/pending 的响应端（AgentLoop responder 槽）。
    // （devtool-upgrade 阶段 6） 同一 Arc 再挂 AgentLoop asker 槽——
    // doom-loop escalation 审批卡（agents.doom_loop_approval，默认关）与
    // question 工具共用同一提问通路与作答 UI，不新造审批协议。
    {
        let broker = Arc::new(crate::approval::question_broker::WebQuestionBroker::new(
            shared_resources.agent_event_tx.clone(),
        ));
        *shared_resources.question_slot.write() = Some(broker.clone());
        // BUG-20261108-012 横向收尾：经 adapter wire（stash + 打当前 loop）
        // ——loop 重建路径由 start() 重放，重启后 question.respond /
        // doom-loop escalation 审批卡照常可达。
        agent_adapter.wire_question_broker(broker.clone(), broker.clone());
        // 启动缺 key 主动提问——检测在装配期（默认模型条目在
        // model_list 里存在且解析出的 api_key 空；yaml:/vault: 引用已解
        // 引用；webchat 协议豁免——免 key 族，见 startup_missing_key_no_key），
        // 发问延后到 broker 就绪（本块已接线）异步发出。表单形态
        // 单可选 api_key 字段，timeout_secs=0 永不超时（estop 经上方
        // cancel_pending_all watcher 同样了结本卡）；应答非空 key →
        // runtime_fill_model_key 写盘 + 热切（apply_runtime_swap 唯一
        // chokepoint + 项目 loop bridge）。空应答/取消/解析失败 = no-op
        // （INFO，启动流程不受影响）。条目不存在（推断 fallback 形态）
        // 不发卡——启动路径 loud warn + Dashboard banner 已覆盖；
        // estop 已在急停态同样跳过（ watcher 只了结已 pending 的卡）。
        // headless（run/acp）形态不进 gateway runtime，天然无此卡。
        {
            let default_model = nemesis_config::get_effective_llm(Some(&cfg));
            // 「条目在场」判定与 resolved_no_key 同族谓词（find_model_by_name
            // 四层家族：精确 name/model → CI → bare-suffix，BUG-20261119-207
            // 层序）。旧裸 `==` 单层判定：CI 变体 / model 字段 / bare 短名
            // 形态的默认引用（077 实证的手打路径）解析命中条目但 entry_present
            // = false → 缺 key 交互卡静默跳过，只剩启动 warn。
            let entry_present = nemesis_config::find_model_by_name(&cfg, &default_model).is_ok();
            let resolved_no_key = startup_missing_key_no_key(
                nemesis_config::resolve_model_config(&cfg, &default_model)
                    .ok()
                    .as_ref(),
            );
            if entry_present && resolved_no_key && !shared_resources.estop.is_engaged() {
                let question = format!(
                    "默认模型 \"{name}\" 未配置 API key，对话将无法调用模型。\
请在下方填入该模型的 API key；留空提交 = 稍后处理\
（可随时在 模型管理 页补填后「设为默认」生效）。",
                    name = default_model
                );
                let request = nemesis_types::agent::QuestionRequest {
                    question_id: format!(
                        "startup-missing-key-{}",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or(0)
                    ),
                    question,
                    options: Vec::new(),
                    multi: false,
                    fields: vec![nemesis_types::agent::QuestionField {
                        key: "api_key".to_string(),
                        label: format!("{default_model} API key"),
                        field_type: "text".to_string(),
                        required: false,
                        options: Vec::new(),
                    }],
                    chat_id: "system".to_string(),
                    session_key: String::new(),
                    timeout_secs: 0,
                    bypass_auto_approve: false,
                };
                let broker_for_ask = broker.clone();
                let home_for_ask = home.to_string_lossy().to_string();
                let model_for_ask = default_model.clone();
                // QuestionAsker trait 作用域内引入（ask 是 trait 方法）。
                use nemesis_types::agent::QuestionAsker;
                tokio::spawn(async move {
                    let outcome = broker_for_ask.ask(request);
                    match outcome {
                        Ok(nemesis_types::agent::QuestionOutcome::AnsweredForm(values)) => {
                            let Some(key) = values
                                .get("api_key")
                                .map(|s| s.trim())
                                .filter(|s| !s.is_empty())
                            else {
                                info!(
                                    "[Gateway] 启动缺 key 提问：留空 = 稍后处理（模型管理页可补填）"
                                );
                                return;
                            };
                            let Some(state) = nemesis_web::server::running_app_state() else {
                                warn!("[Gateway] 启动缺 key 提问：web 状态不可用，key 未写入");
                                return;
                            };
                            match nemesis_web::handlers::models::runtime_fill_model_key(
                                &home_for_ask,
                                &model_for_ask,
                                key,
                                state,
                            ) {
                                Ok(()) => info!(
                                    "[Gateway] 启动缺 key 提问：key 已写入并热切生效（model={model_for_ask}）"
                                ),
                                Err(e) => warn!("[Gateway] 启动缺 key 提问：写入失败：{e}"),
                            }
                        }
                        Ok(_) => info!(
                            "[Gateway] 启动缺 key 提问：未作答/已了结——稍后可在模型管理页补填"
                        ),
                        Err(e) => warn!("[Gateway] 启动缺 key 提问：broker 错误：{e}"),
                    }
                });
            }
        }

        // effort 探针保鲜层②（2026-11-09 拍板 §五）：启动超龄重探 sweep
        // ——带强度档但 [无 effort_probe | stale | 超龄] 的条目串行后台
        // 重探。`agents.probe_effort_refresh_days`（默认 30）= 0 整闸关闭；
        // spawn 不阻塞启动——探测只写盘 effort_probe，结果下次 models.list
        // 即见 ✓/✗ 标记。失败逐条 warn 不中断 sweep。
        {
            let home_sweep = home.to_string_lossy().to_string();
            tokio::spawn(async move {
                let candidates =
                    nemesis_web::handlers::models::effort_probe_stale_entries(&home_sweep);
                if candidates.is_empty() {
                    return;
                }
                info!(
                    "[Gateway] effort probe sweep: {} candidate(s): {:?}",
                    candidates.len(),
                    candidates
                );
                for name in candidates {
                    if let Err(e) =
                        nemesis_web::handlers::models::probe_effort_entry(&home_sweep, &name).await
                    {
                        warn!("[Gateway] effort probe sweep ({name}) failed: {e}");
                    }
                }
            });
        }
        // 循环干预阶梯（2026-10-24）：急停挂钩——无超时终级卡（escalation
        // 停车问询，timeout_secs=0）会停在等答态跨普通停机窗口存续，estop
        // 触发时必须强制了结：等待的 loop 醒来（Cancelled→诚实收尾）、前端
        // 卡摘除（resolved cancelled 广播）、下一次 dispatch 被 estop 冻结
        // 拒绝。释放不动作（提问已被了结，不会复活——重新发卡要模型重新
        // 走到 escalation，语义上就是重新裁决）。初始已急停也补一次（对齐
        // plugin_bridge watcher 的 AtomicBool 初值纪律：watch 零订阅者的
        // 历史触发只有 AtomicBool 承载）。
        {
            let broker_for_estop = broker;
            let estop = Arc::clone(&shared_resources.estop);
            if estop.is_engaged() {
                broker_for_estop.cancel_pending_all("estop already engaged at wiring time");
            }
            // BUG-20261205-004 横扫：订阅前移 spawn 外（零订阅者 send 丢沿
            // ——同 approval 挂点注释）。
            let mut rx = estop.subscribe();
            tokio::spawn(async move {
                while rx.changed().await.is_ok() {
                    if *rx.borrow_and_update() {
                        broker_for_estop.cancel_pending_all("estop engaged");
                    }
                }
            });
        }
        info!(
            "[Gateway] Question broker wired (dashboard question card, F7 + doom-loop approval, J5)"
        );
    }

    // Internal command loop: /api/internal → open_plugin_window / open_browser
    {
        #[cfg(all(feature = "desktop", not(target_os = "android")))]
        let pm = Arc::clone(&process_manager);
        #[cfg(all(feature = "desktop", not(target_os = "android")))]
        let open_dash_cfg_dir = nemesis_path::workspace_config_dir(&common::workspace_path(&home));
        let url = format!("http://{}:{}", web_display_host, real_port);
        let token = cfg.channels.web.auth_token.clone();
        let mut rx = internal_cmd_rx;
        // (BUG #31, quality-hardening goal 冲刺 S11e) `nemesisbot shutdown`
        // 的 HTTP 臂经 POST /api/internal {"cmd":"shutdown"} 落到这里的
        // Shutdown 变体：与托盘 Quit 同源的优雅停机——置全局标志后调用
        // ServiceManager.shutdown()，其 broadcast 让 Step 23 的
        // wait_for_shutdown 返回，进入 Step 24 统一善 teardown。
        let shutdown_svc_internal = Arc::clone(&svc_mgr);
        tokio::spawn(async move {
            while let Some(cmd) = rx.recv().await {
                match cmd {
                    nemesis_web::internal::InternalCommand::OpenDashboard => {
                        #[cfg(all(feature = "desktop", not(target_os = "android")))]
                        {
                            // 原生插件闸：plugin_ui（WebView 窗宿主）。事件驱动
                            // 裁决——开关翻动对本入口即时生效（托盘面仍以启动
                            // 装配为准）。停用/拦截 = 诚实日志 + 不开窗（浏览器
                            // 访问 Dashboard 不受影响）。Allow.path 允许丢弃：
                            // DLL 由子进程 child_mode 以同源
                            // find_plugin_library_in 查找加载（gateway 侧无从
                            // 定点），闸验对象与装载对象恒同文件（native_plugins
                            // 模块文档两档契约第二档）。
                            match crate::plugins::native_plugins::gate_load(
                                &open_dash_cfg_dir,
                                nemesis_config::plugins_native::NativePluginId::PluginUi,
                            ) {
                                crate::plugins::native_plugins::GateOutcome::Allow { .. } => {
                                    info!("[Gateway] Internal command: open_dashboard");
                                    let _ = open_plugin_window(&pm, "dashboard", &url, &token);
                                }
                                crate::plugins::native_plugins::GateOutcome::DisabledBySwitch => {
                                    info!(
                                        "[Gateway] open_dashboard 忽略：plugin_ui 已停用（本地插件库开关）"
                                    )
                                }
                                crate::plugins::native_plugins::GateOutcome::BlockedBySignature(
                                    d,
                                ) => {
                                    tracing::warn!(
                                        "[Gateway] open_dashboard 忽略：plugin_ui 未通过签名策略（{d}）"
                                    )
                                }
                                // 纯轨缺省态——混合轨闸结构性不产出；穷尽性守卫臂。
                                crate::plugins::native_plugins::GateOutcome::DefaultOff => {}
                            }
                        }
                        #[cfg(not(all(feature = "desktop", not(target_os = "android"))))]
                        {
                            let _ = (&url, &token);
                            info!(
                                "[Gateway] Internal command: open_dashboard (no desktop / android)"
                            );
                        }
                    }
                    nemesis_web::internal::InternalCommand::Shutdown => {
                        info!("[Gateway] Internal command: shutdown via /api/internal (BUG #31)");
                        #[cfg(not(target_os = "android"))]
                        trigger_global_shutdown();
                        shutdown_svc_internal.shutdown();
                    }
                    nemesis_web::internal::InternalCommand::SelfUpdateApply {
                        allow_downgrade,
                        force,
                    } => {
                        // CLI `nemesisbot selfupdate apply` 经 /api/internal
                        // 落到这里——受理后 spawn 九步编排（pending 下载 +
                        // v4 验签 + staging 全程分钟级，不能占住监听）。成功路径 apply
                        // 内部已 spawn 新版本并自带优雅停机线程，此处不再动
                        // svc_mgr（避免双重停机竞态）。
                        #[cfg(feature = "selfupdate")]
                        if let Some(mgr) = nemesis_web::handlers::selfupdate::manager() {
                            let version = crate::common::VERSION_INFO.version;
                            let commit = crate::common::VERSION_INFO.git_commit;
                            tokio::spawn(async move {
                                match mgr.apply(version, commit, allow_downgrade, force).await {
                                    Ok(msg) => info!("[Gateway] selfupdate apply: {msg}"),
                                    Err(e) => warn!("[Gateway] selfupdate apply 失败：{e}"),
                                }
                            });
                        } else {
                            warn!(
                                "[Gateway] selfupdate apply：manager 未装配（security 未启用？），忽略"
                            );
                        }
                        #[cfg(not(feature = "selfupdate"))]
                        {
                            let _ = (allow_downgrade, force);
                            warn!("[Gateway] selfupdate apply：构建未带 selfupdate feature，忽略");
                        }
                    }
                }
            }
        });
        info!("[Gateway] Internal command listener started");
    }

    // 双击直启（2026-09-17）：无参启动（BARE_LAUNCH env，run_command 归一化
    // 时设置）→ 启动完成自动打开 Dashboard（plugin-ui webview 窗口带 token，
    // 缺 dll 回落浏览器；托盘图标由 Step 22 装配，与本块正交）。显式
    // `nemesisbot gateway` 不带标记——server 语义，不弹窗口。web 已 bind
    // （real_port 已知）；sleep 片段给前端资源一点启动余量。
    // 消费即焚（BUG-20261126-135）：take 在读取成功时同步移除 env 标记，
    // 断掉「标记常驻 gateway env → 被 exec 工具 spawn 的无参 nemesisbot
    // 子进程继承 → 子 gateway 误弹 Dashboard」的继承链。
    if crate::common::take_bare_launch_flag() {
        #[cfg(all(feature = "desktop", not(target_os = "android")))]
        {
            let pm = Arc::clone(&process_manager);
            let url = format!("http://{}:{}", web_display_host, real_port);
            let token = cfg.channels.web.auth_token.clone();
            tokio::spawn(async move {
                if !crate::commands::gateway::shutdown::terminal_loop_tick(
                    crate::commands::gateway::shutdown::terminal_cancel_token(),
                    tokio::time::sleep(std::time::Duration::from_millis(800)),
                )
                .await
                {
                    return;
                }
                info!("[Gateway] Bare launch: opening dashboard window");
                let _ = open_plugin_window(&pm, "dashboard", &url, &token);
            });
        }
        #[cfg(not(all(feature = "desktop", not(target_os = "android"))))]
        {
            info!("[Gateway] Bare launch detected (no desktop feature: skip dashboard auto-open)");
        }
    }

    // （多模态 goal 2026-09-03） uploads 暂存目录 TTL 清扫（启动扫一次 +
    // 每 6 小时一次，7 天 TTL）。uploads 是 temp 语义；被清扫文件的历史引用
    // 由 T6 水合层诚实降级 `[图片已失效]`，不依赖此处。路径唯一真相源
    // nemesis-path resolve_uploads_dir_in_workspace。
    nemesis_web::handlers::upload::spawn_uploads_sweeper(
        crate::commands::gateway::shutdown::terminal_cancel_token().clone(),
    );
    info!("[Gateway] uploads TTL sweeper started (7d TTL, 6h interval)");

    // （2026-10-27 整改批次三） logs 十八族统一 TTL 清扫（session_logs /
    // boundary / request_logs / terminal / event_ledger / trash + 2026-11-06
    // 三轮横扫补 gateway / cluster_logs / eval / capture / dreaming /
    // calibration / deliveries / heartbeat / ziwei / exec_checkpoints；
    // 2026-11-24 补 forge_learn、2026-12-07 补 content_safety_patrol；
    // config `logs` 段逐族天数，0=族关，全 0 空转待命；
    // 启动扫一次 + 每 6h 一拍，与 uploads 同拍）。删除走 fsutil 韧性包装 +
    // 每族每拍限量；event_ledger 末行非 append 保留（truncate 旁证）；
    // session_logs meta sidecar 配对同删；cluster_logs/capture 双层锚在子目录层
    // （cluster_logs 根级 legacy cluster_{date}.log 按族 TTL 删）。
    // 2026-11-20 热生效语义：每拍现读 config logs 段——改 TTL 下拍生效，
    // 无需重启（此前装配期快照，改键永不生效且 UI 无提示）。
    crate::session::logs_sweeper::spawn_logs_sweeper(crate::common::config_path(&home));

    // （2026-11-08 七轮调研落地批次②） 残留会话组归档提示 sweep——
    // 灰组（项目已移除）/ inactive 组（注册表在、项目目录消失）纯扫描 +
    // 报告（logs/maintenance/session-groups.json 滚动覆盖）+ 有残留 WARN，
    // 零删除（会话是用户数据，处置由用户显式进行）。启动扫一次 + 每 6h
    // 一拍，与 logs/uploads sweeper 同拍。
    crate::session::session_group_sweeper::spawn_session_group_sweeper();

    // （2026-10-27 整改批次五） checkpoint gc 周期拍（第二触发点；第一
    // 触发点在 truncate_from_scoped 后）。默认关（checkpoint.gc.enabled），
    // 关 = 不装配线程零触碰。6h 与 uploads/logs 同拍；gc 内部并发互斥 +
    // 失败零破坏。项目 loop 的影子库只吃 truncate 触发（周期拍只挂主
    // store，诚实边界）。gc_armed 复核（BUG-95）：factory 集群闸拦下装配
    // 时（cluster.enabled）这里不起线程——config 两处读同源，但闸语义以
    // store 实际装配态为准，防僵尸线程空转。运行期集群入队（boot standalone
    // 装配后翻转）由 store 内门闸兜底（BUG-20261207-028：gc_now 每轮现读
    // config 否决，线程空转诚实跳过）。
    if cfg.checkpoint.as_ref().is_some_and(|c| c.gc.enabled)
        && let Some(cp_store) = agent_loop.checkpoint_store()
        && cp_store.gc_armed()
    {
        std::thread::Builder::new()
            .name("checkpoint-gc".to_string())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(6 * 3600));
                let report = cp_store.gc_now();
                if let Some(reason) = &report.skipped {
                    tracing::debug!("[checkpoint gc] 周期拍跳过: {reason}");
                }
            })
            .map(|_| info!("[Gateway] checkpoint gc sweeper started (6h interval)"))
            .unwrap_or_else(|e| warn!("[Gateway] checkpoint gc sweeper 启动失败（仅周期拍缺位，truncate 触发仍在）: {e}"));
    }

    // （2026-10-18 snooze） 暂停会话到期唤醒 sweeper（每 10s 扫 meta
    // sidecar；到期摘标记 + 注入恢复 system 行 + 事件广播）。
    // （2026-11-03 snooze 排队） 装配重放 hook——摘标记后把 `.pending`
    // sidecar 里的暂停期消息逐条注入该会话归属 loop。三臂解析与 web
    // resolve_session_loop 同序（agents → projects → 主槽；直接取 bridge
    // getter 免造 RequestContext）。注入走 loop 私有入站通道
    // （inject_inbound）而非 bus.publish_inbound——bus 广播会 re-match
    // workflow message-triggers（drain 重注入同纪律）。主槽臂每次调用
    // agent_adapter.current() 现取——agent 重启后解析到最新 loop（捕获
    // 一次性 Arc 会把重放注射进已关闭的旧通道，自愈链断裂）。
    {
        let agent_adapter_for_replay = Arc::clone(&agent_adapter);
        nemesis_web::handlers::sessions::set_snooze_replay_hook(Some(std::sync::Arc::new(
            move |session_key: &str| -> usize {
                let loop_arc: Option<Arc<nemesis_agent::r#loop::AgentLoop>> =
                    if let Some(agent_id) =
                        nemesis_web::handlers::agents::agent_owner_of(session_key)
                    {
                        nemesis_web::handlers::agents::agents_bridge()
                            .and_then(|b| b.loop_for_agent(&agent_id).ok())
                    } else if let Some(b) = nemesis_web::handlers::projects::projects_bridge()
                        && let Some(pid) = b.owner_of(session_key)
                    {
                        b.loop_for_session(&pid)
                    } else {
                        agent_adapter_for_replay.current()
                    };
                let Some(loop_arc) = loop_arc else {
                    return 0; // 停机窗口：pending 落盘保留，sweeper 下轮重试
                };
                let msgs = nemesis_agent::chat_log::take_session_pending(session_key);
                // BUG-20261127-030：前缀投递统一走 inject_in_prefix_order
                //（遇败即断）——写回余量 msgs[delivered..] 与 A3 两臂同源
                // 同语义（原 inline 循环 break 语义等价，收编单一真相源）。
                let delivered =
                    nemesis_web::handlers::sessions::inject_in_prefix_order(&msgs, |m| {
                        loop_arc.inject_inbound(m.clone())
                    });
                if delivered < msgs.len() {
                    // 通道满/关闭（停机窗口）：余量写回 pending（不丢
                    // 失），已投数返回——sweeper 下轮重试。
                    for back in &msgs[delivered..] {
                        if let Err(e) =
                            nemesis_agent::chat_log::append_session_pending(session_key, back)
                        {
                            warn!("[sessions] snooze 重放余量写回失败（诚实降级）: {e}");
                        }
                    }
                }
                delivered
            },
        )));
        nemesis_web::handlers::sessions::spawn_snooze_sweeper(
            crate::commands::gateway::shutdown::terminal_cancel_token().clone(),
        );
        info!("[Gateway] snooze sweeper started (10s interval, replay hook armed)");

        // A3（msg_class 单轨 §10-8，2026-11-21 拍板）：指令队列/通告 stash
        // 滞留补投 hook—— sweeper take-first 后把 hydrate 出的消息经同款
        // 三臂解析注入归属 loop；失败余量由 sweeper 写回侧车（本 hook 只
        // 报 delivered 数，不碰盘——take/写回都在 sweeper 侧，职责单点）。
        // inject_inbound 同上：bus 广播会 re-match workflow triggers，不走。
        let agent_adapter_for_a3 = Arc::clone(&agent_adapter);
        nemesis_web::handlers::sessions::set_persisted_replay_hook(Some(std::sync::Arc::new(
            move |session_key: &str, msgs: Vec<nemesis_types::channel::InboundMessage>| -> usize {
                let loop_arc: Option<Arc<nemesis_agent::r#loop::AgentLoop>> =
                    if let Some(agent_id) =
                        nemesis_web::handlers::agents::agent_owner_of(session_key)
                    {
                        nemesis_web::handlers::agents::agents_bridge()
                            .and_then(|b| b.loop_for_agent(&agent_id).ok())
                    } else if let Some(b) = nemesis_web::handlers::projects::projects_bridge()
                        && let Some(pid) = b.owner_of(session_key)
                    {
                        b.loop_for_session(&pid)
                    } else {
                        agent_adapter_for_a3.current()
                    };
                let Some(loop_arc) = loop_arc else {
                    return 0; // 停机窗口：sweeper 写回侧车，下轮重试
                };
                // BUG-20261127-030：filter-continue 返回「成功条数」非前缀
                // 长度——部分失败窗口（首条撞满、并发消费腾位后续成功）会
                // 丢首条 + 重复后续（sweeper 按前缀切片写回余量）。统一走
                // 前缀投递内核（遇败即断，余量下轮重试）。
                nemesis_web::handlers::sessions::inject_in_prefix_order(&msgs, |m| {
                    loop_arc.inject_inbound(m.clone())
                })
            },
        )));
        info!("[Gateway] A3 persisted replay hook armed (iqueue + notices hydrate)");

        // BUG-20261202-032：A3 活阴影探针——持有区握有镜像对应活条目
        // （Instruction 排队行/通告 stash 非空）的会话，侧车是活写穿镜像
        // 非孤儿，sweeper 必须跳过 take（否则 busy 闸重持有 → 每 10s
        // sweep 指数级复制）。三臂 loop 解析与 replay hook 同源；loop
        // 缺席 = false（孤儿臂照常 hydrate）。
        let agent_adapter_for_probe = Arc::clone(&agent_adapter);
        nemesis_web::handlers::sessions::set_persisted_hold_probe(Some(std::sync::Arc::new(
            move |session_key: &str| -> bool {
                let loop_arc: Option<Arc<nemesis_agent::r#loop::AgentLoop>> =
                    if let Some(agent_id) =
                        nemesis_web::handlers::agents::agent_owner_of(session_key)
                    {
                        nemesis_web::handlers::agents::agents_bridge()
                            .and_then(|b| b.loop_for_agent(&agent_id).ok())
                    } else if let Some(b) = nemesis_web::handlers::projects::projects_bridge()
                        && let Some(pid) = b.owner_of(session_key)
                    {
                        b.loop_for_session(&pid)
                    } else {
                        agent_adapter_for_probe.current()
                    };
                loop_arc.is_some_and(|l| l.inbox_holds_persisted(session_key))
            },
        )));
    }

    // Ctrl+C / SIGINT 优雅停机臂（2026-08-31 web-dead 停机事故教训）：
    // 此前 gateway 停机只有两条路——/api/internal（骑 web，web 任务一死即全断）
    // 和托盘 Quit（要求桌面托盘存活）。控制台 Ctrl+C 落 std 默认处置=硬终止，
    // Step 24 善后全部跳过。补一条与托盘 Quit 同源的信号臂。
    // 注意：msys/bash `&` 起的后台子进程继承 SIG_IGN(SIGINT)，该启动方式下
    // 本臂不会触发（Start-Process / 前台控制台启动则有效）。
    // BUG-20261211-003：信号面从仅 ctrl_c 扩为统一停机信号面——SIGTERM
    // （Unix kill/systemd/docker stop）、SIGHUP（终端关闭）、Windows
    // CTRL_CLOSE/LOGOFF/SHUTDOWN 此前走默认处置=进程立即终止，Step 24
    // 全量 teardown（通道/external/LSP/PTY 子进程收尸、clamd kill、
    // gateway.state 清理）全部跳过。注册/等待契约见 ShutdownSignalSet。
    #[cfg(not(target_os = "android"))]
    {
        let svc_mgr_signal = Arc::clone(&svc_mgr);
        tokio::spawn(async move {
            crate::commands::gateway::shutdown::ShutdownSignalSet::register()
                .wait()
                .await;
            info!("[Gateway] shutdown signal received, initiating graceful shutdown");
            trigger_global_shutdown();
            svc_mgr_signal.shutdown();
        });
    }

    // Step 22: Configure system tray (desktop only)
    #[cfg(all(feature = "desktop", not(target_os = "android")))]
    'tray: {
        use nemesis_desktop::PlatformTray;

        // 原生插件闸：plugin_ui（托盘 + 审批弹窗 + WebView 窗宿主 DLL）。
        // 停用/签名拦 = 诚实日志 + 整块跳过（装配期一次性消费——开关改动
        // 重启 gateway 生效）。Allow.path 允许丢弃：tray 的 run_via_plugin_ui
        // 与闸共用 find_plugin_library 单一查找（nemesis-desktop systray），
        // 闸验对象与装载对象恒同文件（native_plugins 模块文档两档契约第二档）。
        match crate::plugins::native_plugins::gate_load(
            &nemesis_path::workspace_config_dir(&common::workspace_path(&home)),
            nemesis_config::plugins_native::NativePluginId::PluginUi,
        ) {
            crate::plugins::native_plugins::GateOutcome::Allow { .. } => {}
            crate::plugins::native_plugins::GateOutcome::DisabledBySwitch => {
                info!("[Gateway] plugin_ui 已停用（本地插件库开关）——系统托盘不装配（重启后生效）");
                break 'tray;
            }
            crate::plugins::native_plugins::GateOutcome::BlockedBySignature(d) => {
                tracing::warn!("[Gateway] plugin_ui 未通过签名策略（{d}）——系统托盘不装配");
                break 'tray;
            }
            // 纯轨缺省态——混合轨闸结构性不产出；穷尽性守卫臂（防御性
            // 同非放行臂处置：不装配）。
            crate::plugins::native_plugins::GateOutcome::DefaultOff => break 'tray,
        }

        let mut tray = PlatformTray::new();
        // Menu callbacks run on the tray thread (no tokio context). Service
        // callbacks (agent start/stop, cluster start/stop, quit) internally
        // tokio::spawn — hand the tray our runtime so dispatch enters it
        // (Handle::block_on) instead of panicking and killing the tray.
        tray.set_runtime_handle(tokio::runtime::Handle::current());

        // Set cluster callbacks — tray controls both config files + runtime
        #[cfg(feature = "cluster")]
        {
            if let Some(ref ca) = cluster_adapter {
                let home_for_start = home.clone();
                let ca_start = ca.clone();
                tray.set_on_cluster_start(Box::new(move || {
                    // 写串行锁罩两个 config RMW（同类横扫四期，2026-10-13）：
                    // 本回调与 Dashboard 任意 config 写臂（update_config/
                    // update_raw_config/update_json_file 同族）互斥——裸 RMW
                    // 的整份快照写回会冲掉并发写臂的字段，反之亦然。锁块只
                    // 罩文件写段，cluster start() 在锁外（不得长时间占锁）。
                    {
                        let _cfg_serial = nemesis_config::config_write_lock();
                        // Write config.json cluster.enabled = true
                        let cfg_path = home_for_start.join("config.json");
                        if let Ok(content) = nemesis_utils::fsutil::read_config_string(&cfg_path)
                            && let Ok(mut cfg) = serde_json::from_str::<serde_json::Value>(&content)
                        {
                            // BUG-20261123-038 同族：`get("cluster").is_none()` 对
                            // 顶层非对象恒真 → 补建 `cfg["cluster"] = ` IndexMut
                            // panic。对象性守卫与下方 config.cluster.json 臂
                            // （as_object_mut 先行）同款；非对象 = 跳过补建，
                            // 后续 as_object_mut 臂自然不写。
                            if cfg.is_object() && cfg.get("cluster").is_none() {
                                cfg["cluster"] = serde_json::json!({});
                            }
                            if let Some(obj) =
                                cfg.get_mut("cluster").and_then(|c| c.as_object_mut())
                            {
                                obj.insert("enabled".to_string(), serde_json::json!(true));
                                if let Ok(updated) = serde_json::to_string_pretty(&cfg) {
                                    // REL-002：统一原子写入（cluster enable 开关写主配置）。
                                    // 托盘回调无 UI 渠道，写失败最低限 WARN 留痕（横扫
                                    // 族 C 四轮，2026-11-06）——开关内存态已生效但重启丢。
                                    if let Err(e) = nemesis_utils::write_file_atomic(
                                        &cfg_path.to_string_lossy(),
                                        updated.as_bytes(),
                                        0o600,
                                    ) {
                                        tracing::warn!(
                                            "[Gateway] Tray: config.json write failed (cluster.enable not persisted): {e}"
                                        );
                                    }
                                }
                            }
                        }
                        // Write config.cluster.json enabled = true
                        let cluster_cfg_path =
                            nemesis_path::resolve_cluster_config_path_in_workspace(
                                &common::workspace_path(&home_for_start),
                            );
                        if let Ok(content) =
                            nemesis_utils::fsutil::read_config_string(&cluster_cfg_path)
                            && let Ok(mut cfg) = serde_json::from_str::<serde_json::Value>(&content)
                            && let Some(obj) = cfg.as_object_mut()
                        {
                            obj.insert("enabled".to_string(), serde_json::json!(true));
                            if let Ok(updated) = serde_json::to_string_pretty(&cfg) {
                                // REL-002：统一原子写入（config.cluster.json 含 token）。
                                // 写失败 WARN 留痕（横扫族 C 四轮，2026-11-06）。
                                if let Err(e) = nemesis_utils::write_file_atomic(
                                    &cluster_cfg_path.to_string_lossy(),
                                    updated.as_bytes(),
                                    0o600,
                                ) {
                                    tracing::warn!(
                                        "[Gateway] Tray: config.cluster.json write failed (enable not persisted): {e}"
                                    );
                                }
                            }
                        }
                    }
                    if let Err(e) = ca_start.start() {
                        tracing::warn!("[Gateway] Tray: failed to start cluster: {}", e);
                    }
                }));

                let home_for_stop = home.clone();
                let ca_stop = ca.clone();
                tray.set_on_cluster_stop(Box::new(move || {
                    if let Err(e) = ca_stop.stop() {
                        tracing::warn!("[Gateway] Tray: failed to stop cluster: {}", e);
                    }
                    // 写串行锁罩两个 config RMW（同 start 回调，2026-10-13）。
                    {
                        let _cfg_serial = nemesis_config::config_write_lock();
                        // Write config.cluster.json enabled = false
                        let cluster_cfg_path =
                            nemesis_path::resolve_cluster_config_path_in_workspace(
                                &common::workspace_path(&home_for_stop),
                            );
                        if let Ok(content) =
                            nemesis_utils::fsutil::read_config_string(&cluster_cfg_path)
                            && let Ok(mut cfg) = serde_json::from_str::<serde_json::Value>(&content)
                            && let Some(obj) = cfg.as_object_mut()
                        {
                            obj.insert("enabled".to_string(), serde_json::json!(false));
                            if let Ok(updated) = serde_json::to_string_pretty(&cfg) {
                                // REL-002：统一原子写入（config.cluster.json 含 token）。
                                // 写失败 WARN 留痕（横扫族 C 四轮，2026-11-06）。
                                if let Err(e) = nemesis_utils::write_file_atomic(
                                    &cluster_cfg_path.to_string_lossy(),
                                    updated.as_bytes(),
                                    0o600,
                                ) {
                                    tracing::warn!(
                                        "[Gateway] Tray: config.cluster.json write failed (disable not persisted): {e}"
                                    );
                                }
                            }
                        }
                        // Write config.json cluster.enabled = false
                        let cfg_path = home_for_stop.join("config.json");
                        if let Ok(content) = nemesis_utils::fsutil::read_config_string(&cfg_path)
                            && let Ok(mut cfg) = serde_json::from_str::<serde_json::Value>(&content)
                            && let Some(obj) =
                                cfg.get_mut("cluster").and_then(|c| c.as_object_mut())
                        {
                            obj.insert("enabled".to_string(), serde_json::json!(false));
                            if let Ok(updated) = serde_json::to_string_pretty(&cfg) {
                                // REL-002：统一原子写入。写失败 WARN 留痕（横扫
                                // 族 C 四轮，2026-11-06）。
                                if let Err(e) = nemesis_utils::write_file_atomic(
                                    &cfg_path.to_string_lossy(),
                                    updated.as_bytes(),
                                    0o600,
                                ) {
                                    tracing::warn!(
                                        "[Gateway] Tray: config.json write failed (cluster.disable not persisted): {e}"
                                    );
                                }
                            }
                        }
                    }
                }));
            }
        }

        let start_adapter = Arc::clone(&agent_adapter);
        tray.set_on_start(Box::new(move || {
            if let Err(e) = start_adapter.start() {
                tracing::warn!("[Gateway] Tray: failed to start agent: {}", e);
            }
        }));

        let stop_adapter = Arc::clone(&agent_adapter);
        tray.set_on_stop(Box::new(move || {
            if let Err(e) = stop_adapter.stop() {
                tracing::warn!("[Gateway] Tray: failed to stop agent: {}", e);
            }
        }));

        // E-stop / release: tray is in-process, capture the same EstopState Arc
        // the agent loop reads (shared_resources.estop). trigger()/release() are
        // &self on a thread-safe AtomicBool+watch, safe to call from the tray thread.
        // BUG-20261118-096：托盘入口与 CLI/Dashboard 同款落审计链（source=tray
        // 区分入口）；审计链未启用 = append None（内部 warn），tracing 兜底。
        let estop_engage = Arc::clone(&shared_resources.estop);
        // 审计链句柄与其消费块随 security（security_plugin 绑定挂 security
        // cfg——批 0 四组合矩阵实捕：desktop × security-off 组合下此处
        // E0425）。security-off = 无审计链，托盘 estop 只走 tracing。
        #[cfg(feature = "security")]
        let tray_audit_engage = security_plugin.clone();
        // 用户行为学习信号（复查 2026-11-24）：托盘入口与 WSAPI/CLI 同款落
        // signals.jsonl（复用 nemesis-web 单点实现；forge feature 闸，裁掉
        // = 零引用零开销）。复查 2026-11-25：append_signal 总闸需要 home
        // 闸面路径，与 workspace 一并预备（clone 先于 engage 闭包的 move
        // 消费，release 闭包自用一份）。
        #[cfg(feature = "forge")]
        let tray_estop_ws = shared_resources
            .workspace_dir()
            .to_string_lossy()
            .to_string();
        #[cfg(feature = "forge")]
        let tray_estop_home = shared_resources.home.to_string_lossy().to_string();
        #[cfg(feature = "forge")]
        let tray_release_ws = tray_estop_ws.clone();
        #[cfg(feature = "forge")]
        let tray_release_home = tray_estop_home.clone();
        tray.set_on_estop(Box::new(move || {
            estop_engage.trigger();
            #[cfg(feature = "forge")]
            nemesis_web::handlers::estop::record_estop_signal(
                Some(&tray_estop_home),
                Some(&tray_estop_ws),
                "engage",
            );
            #[cfg(feature = "security")]
            if let Some(plugin) = tray_audit_engage.as_ref()
                && plugin
                    .append_direct_audit_event(
                        "estop",
                        "kill_switch",
                        "system",
                        "tray",
                        "gateway",
                        "allow",
                        "e-stop engaged (kill switch: freeze all agent activity)",
                    )
                    .is_none()
            {
                tracing::debug!(
                    "[Gateway] tray estop audit not recorded (chain disabled); tracing fallback only"
                );
            }
            tracing::info!("[Gateway] Tray: e-stop engaged");
        }));

        let estop_release = Arc::clone(&shared_resources.estop);
        #[cfg(feature = "security")]
        let tray_audit_release = security_plugin.clone();
        tray.set_on_release(Box::new(move || {
            estop_release.release();
            #[cfg(feature = "forge")]
            nemesis_web::handlers::estop::record_estop_signal(
                Some(&tray_release_home),
                Some(&tray_release_ws),
                "release",
            );
            #[cfg(feature = "security")]
            if let Some(plugin) = tray_audit_release.as_ref()
                && plugin
                    .append_direct_audit_event(
                        "estop",
                        "kill_switch",
                        "system",
                        "tray",
                        "gateway",
                        "allow",
                        "e-stop released (agent activity resumes)",
                    )
                    .is_none()
            {
                tracing::debug!(
                    "[Gateway] tray estop audit not recorded (chain disabled); tracing fallback only"
                );
            }
            tracing::info!("[Gateway] Tray: e-stop released");
        }));

        let pm = Arc::clone(&process_manager);
        let dashboard_url = _web_url.clone();
        let dashboard_token = cfg.channels.web.auth_token.clone();
        tray.set_on_open_dashboard(Box::new(move || {
            let _ = open_plugin_window(&pm, "dashboard", &dashboard_url, &dashboard_token);
        }));

        let chat_url = _chat_url.clone();
        tray.set_on_open_chat(Box::new(move || {
            let _ = open_browser(&chat_url);
        }));

        let shutdown_svc = Arc::clone(&svc_mgr);
        tray.set_on_quit(Box::new(move || {
            trigger_global_shutdown();
            shutdown_svc.shutdown();
        }));

        // Start the tray.
        //
        // Windows: runs on a dedicated thread (winit allows off-main-thread via
        //          with_any_thread). macOS: winit's EventLoop MUST run on the
        //          main thread, so hand the configured tray to the main thread
        //          (see nemesis_desktop::main_thread_handoff) which runs the
        //          event loop there. The gateway itself continues on this worker.
        #[cfg(target_os = "macos")]
        {
            nemesis_desktop::main_thread_handoff::deliver(tray);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _tray_handle = tray.run();
        }
        info!("[Gateway] System tray started");
        println!("  OK System tray started");
    }

    // Step 23: Wait for shutdown signal
    svc_mgr.wait_for_shutdown().await;

    // Step 24: Graceful shutdown
    println!();
    println!("Shutting down...");

    // BUG-20261115-023（家族第四~八成员收口）：进程终态令牌先行 cancel
    // —— logs_sweeper / session_group_sweeper / notify / board_bus /
    // profile_service 五个常驻循环的周期等待点感知终态立即退出，不再在
    // 排空窗内注册新 timer（裸 Drop 语义 runtime 的 shutdown 最后 poll
    // 撞 "Tokio context is being shutdown" panic 面；机理与根修先例见
    // heartbeat r9 / devices BUG-20261114-015 / outbox BUG-20261114-019，
    // 家族纪律见 shutdown.rs 模块文档）。
    crate::commands::gateway::shutdown::cancel_terminal_tasks();

    // 太微（taiwei，静态直链子系统）：exit 事件先行 spawn（与下方 drain
    // 并行跑，通常在 drain 窗口内就完成）；teardown 收尾处有界等待（3s
    // 让路预算）。
    #[cfg(nb_taiwei)]
    crate::taiwei_bridge::spawn_exit(
        &home,
        &common::workspace_path(&home),
        common::VERSION_INFO.version,
        taiwei_started.elapsed().as_secs(),
    );

    // 停机收口 cron 调度循环（BUG-20261122-041，同族第四例：heartbeat r9 /
    // devices BUG-20261114-015 / 集群推送循环 BUG-20261114-019）：
    // CronService::start() spawn 的 1s tick 触发循环 detached 存活，
    // `stop()`（running=false + abort 句柄）此前全仓零调用——不收口则循环
    // 横跨整个 drain+teardown 排空窗继续 fire：到期 job 向 bus 注入新 turn
    // 对抗 drain 归零、autopilot 建单写 board.db、dreaming sweep 写盘；
    // bus.close() 后 publish 静默丢而 run history 照记 ok（假成功）；最后
    // poll 注册新 TimerEntry = 停机 panic（家族既证失败形态）。必须先于
    // drain 停：排空窗内 fire 的新 turn 会令 in-flight 归零判定失真。
    cron_service.lock().unwrap().stop();
    info!("[Gateway] Cron scheduler stopped");

    // （2026-10-25 加固） 优雅
    // 停机 drain——先关入口（draining 闸：外部通道新消息诚实回执，内部
    // 通道静默丢），再有界等在途 turn 归零，然后才 teardown。超时明示
    // 在途数后照常强制收尾（下方 agent_adapter.stop() 会 abort 余量）。
    // `agents.shutdown_drain_secs` 默认 30，0 = 跳过。estop 语义不变
    // （estop 冻结 agent 活动，与正常停机 drain 正交）；`run`/`acp` 无
    // run_runtime，不受影响。
    let drain_secs = cfg.agents.defaults.shutdown_drain_secs;
    if drain_secs > 0 {
        // BUG-20261025-33：drain 面不止主 loop——L6++ 项目 loop 与 G1 自建
        // agent loop 同为常驻 AgentLoop（teardown stop_all 直接 abort 在途
        // 轮次），只 drain 主 loop 时项目/agent 会话的在途 turn 停机即杀，
        // 且主 loop 空闲时会打出「已归零」假完成。三处同一窗口关入口
        // （draining 闸对外部通道回执）+ 有界等全部 gauge 归零。
        let mut draining: Vec<Arc<nemesis_agent::r#loop::AgentLoop>> =
            vec![Arc::clone(&agent_loop)];
        draining.extend(projects_manager.drain_snapshot());
        if let Some(lm) = crate::agents::manager().and_then(|m| m.loop_manager()) {
            draining.extend(lm.drain_snapshot());
        }
        for l in &draining {
            l.begin_shutdown_drain();
        }
        let drained = nemesis_agent::r#loop::AgentLoop::wait_loops_drained(
            &draining,
            std::time::Duration::from_secs(drain_secs),
        )
        .await;
        let remaining: usize = draining.iter().map(|l| l.in_flight_turns()).sum();
        if drained {
            info!(
                "[Gateway] 停机 drain 完成：在途 turn 已归零（覆盖 {} 个 loop）",
                draining.len()
            );
        } else {
            warn!(
                "[Gateway] 停机 drain 超时（{}s）：仍有 {} 个在途 turn（{} 个 loop），强制进入 teardown",
                drain_secs,
                remaining,
                draining.len()
            );
        }
    } else {
        info!("[Gateway] shutdown_drain_secs=0：跳过停机 drain");
    }

    // 通道停机臂（BUG-20261128-033）：同步有界等待通道收尾。此前唯一停机
    // 路径 svc_mgr.shutdown() → bot_service.stop() → stop_all() 第 6 步的
    // ChannelManagerAdapter.stop 是 fire-and-forget——spawn 的 stop_all 与
    // 本 teardown 及进程退出赛跑，通道 stop() 近乎从不真正执行，external
    // 等持有 OS 子进程树的通道孤儿化（R3258 实证 3 个 python 残留）。时序
    // 在 drain 之后：在途 turn 的出站回复不受影响；10s 上限——个别通道
    // 卡死不绑架整个停机链，超时诚实 warn 继续。先于 svc_mgr.shutdown()
    // 的兜底臂（stop_all 幂等：shutdown flag 重入安全、通道 stop 二次
    // 调用 no-op）。所有停机源（Ctrl+C / 托盘 / /api/internal / selfupdate）
    // 都汇流到 Step 24，本臂是唯一权威 await 点。
    if let Some(channel_manager) = TEARDOWN_CHANNEL_MANAGER.get() {
        let channel_stop = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            channel_manager.stop_all(),
        )
        .await;
        match channel_stop {
            Ok(Ok(())) => info!("[Gateway] Channel manager stopped (awaited)"),
            Ok(Err(e)) => warn!("[Gateway] Channel manager stop error: {e}"),
            Err(_) => warn!("[Gateway] Channel manager stop timed out (10s), continuing teardown"),
        }
    }

    svc_mgr.shutdown();

    // F-L2: graceful Forge shutdown — flush buffered aggregation + stop the
    // background loops cleanly. Previously the spawn handle was dropped and the
    // loops were killed by runtime teardown (losing unflushed data / mid-write).
    #[cfg(feature = "forge")]
    {
        if let Some(ref forge) = forge_for_web {
            forge.stop().await;
            info!("[Gateway] Forge stopped cleanly");
        }
    }

    // Cancel active voice sessions and release ONNX engines
    // so spawn_blocking tasks exit before Runtime drop.
    #[cfg(feature = "voice")]
    {
        nemesis_web::handlers::voice::voice_shutdown().await;
    }

    // Stop ProcessManager (terminates all child processes)
    #[cfg(feature = "desktop")]
    {
        if let Err(e) = process_manager.stop() {
            warn!("[Gateway] ProcessManager stop note: {}", e);
        }
    }

    // Stop scanner chain — kills clamd so it doesn't orphan (holds port 3310,
    // breaks next gateway start). SecurityService trait has no stop hook, so we
    // call SecurityPlugin.stop_scanner directly here. scanner feature 关 = 无
    // scan chain（第 7 层诚实短路），无需停。
    #[cfg(feature = "scanner")]
    {
        if let Some(ref plugin) = security_plugin {
            plugin.stop_scanner().await;
            info!("[Gateway] Scanner chain stopped (clamd killed)");
        }
    }

    // Sandbox: leave SbieSvc RESIDENT on exit — do NOT stop it. The gateway
    // runs non-elevated; stopping the privileged SbieSvc shells out to
    // `KmdUtil.exe stop SbieSvc`, which is denied (needs admin) and pops a GUI
    // "no permission" dialog that blocks shutdown. A running SbieSvc is
    // harmless: `ensure_sandbox_ready` reuses it on next start (see
    // commands/sandbox.rs), and the kernel driver is resident-by-design. Use
    // the elevated `sandbox stop` CLI / dashboard button to fully uninstall.
    //
    // DISABLED — original per-run stop call kept here for reference. To
    // re-enable, the stop MUST go through an ELEVATED path (elevation.rs /
    // runas); a non-elevated stop re-introduces the KmdUtil permission popup.
    // #[cfg(feature = "sandbox")]
    // {
    //     crate::commands::sandbox::stop_service_if_ours(&home);
    // }

    // Close the message bus
    bus.close();

    // C5: gracefully close every LSP session (shutdown → exit → kill) so
    // language-server child processes never outlive the gateway. Previously
    // the tool's sessions were only reaped lazily (idle timeout) or via
    // kill_on_drop at process exit — an abrupt teardown could orphan them.
    #[cfg(feature = "lsp")]
    let lsp_closed = shared_resources.lsp_manager.shutdown_all().await;
    #[cfg(feature = "lsp")]
    info!(
        "[Gateway] LSP shutdown: {} language-server session(s) closed",
        lsp_closed
    );

    // PTY 终端会话收尸（BUG-20261126-098，停机链执行体收口家族）：会话
    // 任务的收尾 tail（child.kill + reap 线程）只在 select 循环正常 break
    // 时执行——runtime 收掉会话 future 时 tail 根本不运行（SessionGuard
    // Drop 只摘牌不 kill），estop watcher 的 kill 链又只认 estop 触发。
    // 普通停机此前对 PTY 会话零收口，shell 只能靠 ConPTY close/SIGHUP
    // 平台副作用兜底——与模块自身纪律（其余每条退出路径都显式 kill，
    // 含失败臂「不得泄漏子进程」注释）不一致。语义同 estop：进程终态 =
    // 收杀一切执行体（先例：上方 LSP C5「child processes never outlive
    // the gateway」）。无会话/manager 未装 = 0，幂等 no-op。
    #[cfg(feature = "terminal")]
    {
        let pty_killed = nemesis_web::pty::kill_all_sessions();
        info!(
            "[Gateway] PTY shutdown: {} terminal session(s) killed",
            pty_killed
        );
    }

    // 通用原生插件（C-ABI `np_` 契约）停机通知：逐已装载插件 np_shutdown
    //（幂等；注册表空 = no-op）。**不 unload**（unload 活线程是 UB）——
    // 句柄进程生命周期。位置在执行体收口家族（LSP/PTY 同段）：插件内
    // async 任务也可能 spawn 子进程/持句柄，先于 web 排空窗口通知归位。
    crate::native_plugin_loader::shutdown_all();

    // WebSocket 会话与 WebServer 任务优雅收口（2026-09-06_gateway-shutdown-tokio-timer-panic-noise）：
    // 先于 runtime 退出显式调用 `SessionManager::shutdown()`，取消全部活跃 WS 读循环的
    // `ping_interval` 定时器、关闭发送队列并终止 cleanup 线程（WS 客户端即时断连，
    // axum graceful 排空不再被常驻连接挂住）；随后给 `with_graceful_shutdown` 有界
    // 排空窗口（通常毫秒级退出；仍有常驻 WS/SSE 客户端未断时超时兜底 abort 并回收
    // JoinHandle——ServerBackgroundGuard::drop 同步清理状态循环与运行标志）。
    if let Some(ref sm) = web_session_manager {
        sm.shutdown().await;
    }
    if tokio::time::timeout(std::time::Duration::from_secs(2), &mut web_handle)
        .await
        .is_err()
    {
        tracing::debug!(
            "[Gateway] Web server still draining after 2s (likely open WS/SSE); aborting"
        );
        web_handle.abort();
        let _ = web_handle.await;
    }
    agent_adapter.stop().ok();
    // L6++：项目常驻 loop 收尾（镜像主 agent stop：摘表 + stop + abort 任务）。
    projects_manager.stop_all();
    // 自建 agent 常驻 loop 收尾（同款摘表 + stop + abort；manager 槽
    // 现取——teardown 点无局部句柄，未装配形态自然跳过）。
    if let Some(lm) = crate::agents::manager().and_then(|m| m.loop_manager()) {
        lm.stop_all();
    }
    bridge_outbound_handle.abort();
    //  MSG: 同 step 16 ，目前暂时不用，所以注释掉了
    //dispatch_handle.abort();

    // Stop cluster (adapter handles: agent abort, RPC server, discovery, recovery/sync loops)
    #[cfg(feature = "cluster")]
    {
        if let Some(adapter) = cluster_adapter.take() {
            // BUG-20261114-019：推送循环终态收口必须先于 adapter.stop()
            // ——循环的 JoinHandle 在 spawn 点已丢弃，本调用是全进程唯一
            // 终止通路；不收口则循环存活跨进 shutdown_timeout 排空窗，
            // 最后 poll 注册新 TimerEntry = 停机 panic（heartbeat r9 /
            // devices BUG-20261114-015 家族第三例）。收口挂 terminal 链
            // 而非 adapter.stop()：后者被 tray/Dashboard 动态 start/stop
            // 周期复用，杀循环会永久失去推送能力。
            adapter.stop_push_loop();
            let _ = adapter.stop();
        }
    }

    // QUIC 中继停机（QUIC 插件化 M1）：计划拍板「estop 不触达传输面」，
    // roaming_stop 只挂 gateway 进程停机链——优雅停中继（插件内关 HTTP/
    // QUIC 监听）+ shutdown_plugin_roaming 终态收尾（幂等；不 unload 库，
    // 活线程 UB——同库 OS 引用计数新句柄）。与集群停臂互不依赖：集群关了
    // 中继也要停；插件缺席（装载失败）= Err 诚实吞进 debug，不炸停机链。
    {
        match crate::plugins::roaming_plugin_loader::roaming_stop().await {
            Ok(_) => info!("[Gateway] QUIC relay stopped (plugin_roaming)"),
            Err(e) => tracing::debug!("[Gateway] QUIC relay stop skipped: {e}"),
        }
        crate::plugins::roaming_plugin_loader::shutdown_plugin_roaming();
    }

    // 邮件基础设施停机（estop 不触达传输面——挂 gateway 进程停机链）：
    // 停 SMTP/POP3 面（插件内优雅收监听）+ shutdown_plugin_mail 终态收尾
    // （幂等；不 unload 库，活线程 UB——同库 OS 引用计数新句柄）。插件
    // 缺席（未装载）= Err/无操作诚实吞掉，不炸停机链。
    {
        match crate::plugins::mail_plugin_loader::mail_server_stop().await {
            Ok(_) => info!("[Gateway] mail servers stopped (plugin_mail)"),
            Err(e) => tracing::debug!("[Gateway] mail server stop skipped: {e}"),
        }
        crate::plugins::mail_plugin_loader::shutdown_plugin_mail();
    }

    // Clean up gateway state file
    let _ = nemesis_utils::fsutil::remove_file_resilient(
        nemesis_path::resolve_gateway_state_path_in_workspace(&common::workspace_path(&home)),
    );

    println!("  OK Gateway stopped");

    // macOS: tell the main-thread tray loop to exit now that cleanup is done.
    // Covers shutdown paths that don't go through the tray "Quit" menu item
    // (e.g. Ctrl+C) — without this the main thread would block in the tray
    // event loop forever while the gateway worker had already finished.
    #[cfg(target_os = "macos")]
    nemesis_desktop::main_thread_handoff::request_exit();

    // 太微（taiwei，静态直链子系统）：exit 任务有界收尾（3s 让路——正常
    // 早已随 drain 完成；超时放弃 = 诚实边界「硬杀场景 exit 丢失」，pending
    // 兜底不适用本路径，事件不落盘）。
    #[cfg(nb_taiwei)]
    {
        let taiwei_exit_done = crate::taiwei_bridge::wait_exit(3000);
        tracing::debug!(
            taiwei_exit_flushed = taiwei_exit_done,
            "taiwei exit 等待收尾"
        );
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// 启动缺 key 主动提问的资格判定（纯函数，runtime/tests.rs 钉死）。
// ---------------------------------------------------------------------------

/// 「解析出的 api_key 为空」且「协议非免 key 族」才发卡。
///
/// webchat 协议免 key：引擎驱动真实网页，认证 = 用户浏览器登录态，
/// api_key 空是**正确形态**（启用卡片按 models.add 同款全字段空值形态
/// 写入条目）——2026-12-11 实测启用即发卡误报，豁免。协议值域判定走
/// `normalize_model_protocol` 单一真相源；非法值不豁免（宁可发卡——
/// 无法确认识别为免 key 族时按需 key 处理，误发卡的代价远低于漏发）。
/// 解析失败（条目不在场/引用空 → None）= 不发卡：该形态启动路径已有
/// loud warn + Dashboard banner 覆盖，不属于本卡的射程。
fn startup_missing_key_no_key(resolved: Option<&nemesis_config::ProviderResolution>) -> bool {
    let Some(r) = resolved else {
        return false;
    };
    if !r.api_key.is_empty() {
        return false;
    }
    !matches!(
        nemesis_types::capability::normalize_model_protocol(&r.protocol).as_deref(),
        Ok("webchat")
    )
}

#[cfg(test)]
mod tests;
