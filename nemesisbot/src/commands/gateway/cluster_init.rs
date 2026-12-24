// ---------------------------------------------------------------------------
// PB-2 集群初始化（计划）：Step 9a（计划口径原 2461–3968，~1,500 行
// 最大自包含块）整体迁入 `init_cluster`——参数表自 12 个上游变量缩到 ctx
// 单参（重排的动机）。原文自 run() 逐字迁入，仅三处机械改写：fn 体包裹、
// ctx 依赖项影子重绑、末尾 ClusterWiring 构造。
//
// ClusterWiring 字段 = 实测逃逸本块、被下游相位消费的完整集合。计划表
// 列十项的差异如实说明：cluster/task_list/work_queue/persister 随
// cluster_adapter_refs 四元组整体传递（下游仅以元组消费，独立字段会成为
// dead_code 违 clippy -D）；node_id/node_name 消费不出块（末注，
// ClusterRpcConfig.local_node_id 已携带）。表外机械项按实测下游消费补入：
// bridge_cluster_slot（PB-3 桥身份装配 + PB-7 桥客户端 spawn）、
// cluster_should_start（PB-5 first_start/rebuild_pending/board_role）、
// board_worker_inbox（PB-2 赋值 → PB-5 take）、board_estop_parked +
// board_selfcheck_registry（PB-5 评审依赖集）。
//
// cfg 门纪律（5）：`#[cfg]` 整段摘除形态逐字保留；未启用 cluster 时
// 无门 trio 三 None 语义与原 run() pre-block 前向声明逐字节一致。块内不变
// 量随块内聚： discovery 回调组装期捕获 Handle::current、 sweep
// 顺序（exec 残留清扫先于 outbox sweep_startup）、 占位→真身两段
// peer_chat_callback 注册、 传输栈顺序。
// ---------------------------------------------------------------------------

use std::sync::Arc;

use anyhow::Result;

// 消费方对称门控（裁剪验证补）：消费点全在 cluster 门内（漫游终态令牌
// 注入 / 各装配停机等待循环）——cluster-off 裁剪态此导入失活告警。
#[cfg(feature = "cluster")]
use super::shutdown::{terminal_cancel_token, terminal_loop_tick};
#[cfg(feature = "cluster")]
use tracing::{error, info, warn};

#[cfg(all(feature = "cluster", feature = "forge"))]
use super::ClusterForgeBridgeAdapter;
use super::GatewayCtx;
#[cfg(feature = "cluster")]
use super::parse_host_port;
#[cfg(feature = "cluster")]
use super::record_cluster_usage;
#[cfg(feature = "cluster")]
use super::{BusToClusterAdapter, ClusterResultPersisterAdapter};
#[cfg(all(feature = "board", feature = "cluster"))]
use super::{sweep_dispatch_timeouts, write_back_board_dispatch};
#[cfg(feature = "cluster")]
use crate::common;

// ---------------------------------------------------------------------------
// peer_chat 就绪闸（BUG-20261224-015）
// ---------------------------------------------------------------------------

/// peer_chat 真 handler 槽内容：(PeerChatHandler, Arc<Cluster>)——与原
/// 「装配尾段直接注册」闭包捕获的二元组同构，只是捕获点前移。
#[cfg(feature = "cluster")]
type PeerChatReady = (
    Arc<nemesis_cluster::rpc::peer_chat_handler::PeerChatHandler>,
    Arc<nemesis_cluster::cluster::Cluster>,
);

/// 就绪闸等待上限。必须小于派发侧 RPC 超时（board 派发
/// `call_with_timeout` 30s）：装配真的没走完时，本侧 error 帧先于对端
/// 超时到达，派发侧按「handler 失败」补偿（D0b 转派失败注释）而不是
/// 悬到超时。实测装配间隙 ~1.6s，上限只作 fail-closed 兜底。
#[cfg(feature = "cluster")]
const PEER_CHAT_READY_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// 就绪闸轮询步长（就绪延迟上界 = 一个步长）。
#[cfg(feature = "cluster")]
const PEER_CHAT_READY_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// 等待 peer_chat 真 handler 就绪：槽已填即返回真身；未填则有界轮询，
/// 超过 `budget` 仍未填 → `Err`（fail-closed：调用方回 error 帧，绝不回
/// 假 ACK）。`budget` 为零 = 只探一次（单测用；生产恒传
/// [`PEER_CHAT_READY_WAIT`]）。对槽内容泛型只为单测免建真 Cluster。
#[cfg(feature = "cluster")]
fn peer_chat_wait_ready<T: Clone>(
    slot: &std::sync::OnceLock<T>,
    budget: std::time::Duration,
) -> Result<T, String> {
    let start = std::time::Instant::now();
    loop {
        if let Some(ready) = slot.get() {
            return Ok(ready.clone());
        }
        let waited = start.elapsed();
        if waited >= budget {
            return Err(format!(
                "peer_chat handler not ready after {}ms (gateway cluster assembly incomplete)",
                waited.as_millis()
            ));
        }
        std::thread::sleep(PEER_CHAT_READY_POLL);
    }
}

/// 把 gated peer_chat handler 交给 `register`（生产 = `cluster.
/// register_rpc_handler`；单测 = `RpcServer::register_handler`，经真
/// handler 表回归）。handler 语义：先过就绪闸（窗口期保持、超时
/// fail-closed 回 error），就绪后 `serve(真身, payload)`。槽内容与真身
/// 处理泛型化只为单测免建真 Cluster——生产恒为 [`PeerChatReady`] +
/// [`peer_chat_serve`]。
#[cfg(feature = "cluster")]
fn register_peer_chat_gated<T, F>(
    register: F,
    slot: &Arc<std::sync::OnceLock<T>>,
    budget: std::time::Duration,
    serve: fn(T, serde_json::Value) -> Result<serde_json::Value, String>,
) -> Result<(), String>
where
    T: Clone + Send + Sync + 'static,
    F: FnOnce(&str, nemesis_cluster::rpc::server::RpcHandlerFn) -> Result<(), String>,
{
    let slot = Arc::clone(slot);
    register(
        "peer_chat",
        Box::new(move |payload| {
            // 真 handler 就绪闸：窗口期到达的请求保持到就绪。
            let wait_start = std::time::Instant::now();
            let ready = match peer_chat_wait_ready(&slot, budget) {
                Ok(ready) => ready,
                Err(e) => {
                    let task_id = payload
                        .get("task_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    error!(
                        task_id = %task_id,
                        "[Gateway] peer_chat 就绪闸等待超时（拒绝，不回假 ACK）: {}",
                        e
                    );
                    return Err(e);
                }
            };
            let waited = wait_start.elapsed();
            if waited >= PEER_CHAT_READY_POLL {
                info!(
                    waited_ms = waited.as_millis() as u64,
                    "[Gateway] peer_chat 就绪闸放行（请求在真 handler 装配期间到达，已保持）"
                );
            }
            serve(ready, payload)
        }),
    )
}

/// peer_chat 处理本体（真 handler 就绪后；原「装配尾段直接注册」闭包体
/// 逐字迁出）。
#[cfg(feature = "cluster")]
fn peer_chat_serve(
    (handler_ref, cluster_ref): PeerChatReady,
    payload: serde_json::Value,
) -> Result<serde_json::Value, String> {
    // Extract source node ID from RPC metadata injected by the server.
    let source_node_id = payload
        .get("_rpc")
        .and_then(|r| r.get("from"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    if !source_node_id.is_empty() {
        // Register the remote node in our registry so we can callback later.
        // The remote node may not be known via UDP discovery yet (static peers
        // use peer names, not node_ids). We use the RPC port from the payload
        // (sent by the remote node's ClusterRpcTool).
        if cluster_ref.get_peer(&source_node_id).is_none() {
            // 根修：不再以硬编码缺省值（name=id、
            // 127.0.0.1、"worker"、"general"、21949 fallback）直接
            // 登记——RPC 先于 announce 到达时会触发地址匹配占位
            // 升级，把 operator 配置的 role=coordinator/category/
            // udp 地址整体覆盖成缺省值并落盘 peers.toml（重启复
            // 活，worker_sync_once 找不到 coordinator）。改为
            // cluster 侧继承占位身份（payload 缺端口提示时传 0，
            // 由占位端口派生）。
            // 远端自报端口先在 u64 域验域再 cast（web handlers/
            // cluster 同款习语）——裸 `as u16` 会把 70000 回绕成
            // 4464 穿过 0 哨兵闸，register_rpc_peer 落错端口。
            // 越域归 0 = 缺端口提示哨兵（由占位端口派生）。
            let remote_rpc_port = payload
                .get("_source_rpc_port")
                .and_then(|v| v.as_u64())
                .filter(|p| *p > 0 && *p <= u16::MAX as u64)
                .unwrap_or(0) as u16;
            cluster_ref.register_rpc_peer(&source_node_id, remote_rpc_port);
        }
    }

    // Pass RpcMeta to PeerChatHandler so it can read source_node_id from
    // `rpc_meta.from` (authoritative wire-level sender ID) and chat_id from
    // `payload._source.chat_id` (filled by the originating node's tasks_submit).
    // Together these form the composite session_key `cluster_rpc:{node_id}/{chat_id}`
    // for LLM conversation isolation.
    let rpc_meta = nemesis_cluster::rpc::peer_chat_handler::RpcMeta {
        from: if source_node_id.is_empty() {
            None
        } else {
            Some(source_node_id.clone())
        },
    };
    let ack = handler_ref.handle(payload, Some(rpc_meta));
    Ok(serde_json::to_value(&ack).unwrap_or_else(|_| serde_json::json!({"status": "error"})))
}

/// PB-2 产物 struct。无门 trio 由 SharedResources（PB-4）无门
/// 消费；cluster 门字段由 PB-3/PB-5/PB-7 消费。未启用 cluster 时整体为
/// None/缺省——与原 pre-block 前向声明语义一致。
pub(crate) struct ClusterWiring {
    pub cluster_rpc_call_fn: Option<
        Arc<
            dyn Fn(
                    &str,
                    &str,
                    serde_json::Value,
                ) -> std::pin::Pin<
                    Box<dyn std::future::Future<Output = Result<serde_json::Value, String>> + Send>,
                > + Send
                + Sync,
        >,
    >,
    pub cluster_rpc_config: Option<nemesis_agent::ClusterRpcConfig>,
    pub cluster_peers_fn: Option<Arc<dyn Fn() -> Vec<(String, String, Vec<String>)> + Send + Sync>>,
    /// 负载感知路由（最小版）：cluster_rpc `target="auto"` 的在线节点选择器
    /// （成功率先行 → 待办压力 → 平均响应）。cluster 初始化块内填充，
    /// cluster 停机后 upgrade 失败 → None（工具侧诚实报「无可用节点」）。
    pub cluster_auto_target_fn: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>,
    /// （cluster, task_list, work_queue, persister）四元组——PB-5
    /// ClusterServiceAdapter 构建原料（原 run() 同名前向声明）。
    #[cfg(feature = "cluster")]
    pub cluster_adapter_refs: Option<(
        Arc<nemesis_cluster::cluster::Cluster>,
        Arc<nemesis_cluster::ClusterTaskList>,
        Arc<nemesis_cluster::ClusterWorkQueue>,
        Arc<dyn nemesis_cluster::rpc::peer_chat_handler::TaskResultPersister>,
    )>,
    /// PB-5 first_start / rebuild_pending / board_role 消费。
    #[cfg(feature = "cluster")]
    pub cluster_should_start: bool,
    /// 二期：桥身份 sink 注入（PB-3）+ 桥客户端 hello 身份快照（PB-7）。
    #[cfg(feature = "cluster")]
    pub bridge_cluster_slot: Arc<std::sync::OnceLock<Arc<nemesis_cluster::cluster::Cluster>>>,
    /// Swarm：讨论事件入站箱（BUG-20261118 统一 handler 后**全员装配**
    /// ——worker 收唤醒、coordinator 同样可被 wake.post 点名参与；board
    /// feature 裁剪下恒 None——adapter 不接讨论通道）。
    #[cfg(feature = "cluster")]
    pub board_worker_inbox: Option<std::sync::Arc<crate::cluster::cluster_agent::DiscussionInbox>>,
    /// 停车场 estop 挂起队列（PB-5 评审依赖集消费）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    pub board_estop_parked:
        std::sync::Arc<std::sync::Mutex<Vec<(crate::board::review::ParkedKind, i64)>>>,
    /// 自检取证路由表（selfcheck 派发不写 issue_dispatch，callback
    /// 凭本表识别取证任务并路由到二段验收；评审任务与回调闭包共享）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    pub board_selfcheck_registry: crate::board::review::SelfcheckRegistry,
    /// 试玩取证路由表（原型机器行为闸，触点体系 P3b；与 selfcheck
    /// 同源同形态：内存表 + playtest_pending 持久兜底，回调/sweep 共享）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    pub board_playtest_registry: crate::board::review::PlaytestRegistry,
    /// 发件箱（BUG-20261114-019）：terminal 停机链经它收口推送循环——
    /// push loop 的 JoinHandle 在 spawn 点丢弃，此前全进程无终止通路。
    /// ClusterServiceAdapter 持同份 Arc；runtime.rs 终相块消费。
    #[cfg(all(feature = "board", feature = "cluster"))]
    pub transfer_outbox: Option<std::sync::Arc<nemesis_cluster::outbox::TransferOutbox>>,
}

/// Step 9a：集群基础设施装配（计划）。Cluster 对象与 adapter refs
/// 恒建（动态 start/stop 支持）；网络组件（RPC server/discovery）仅在
/// master + app config 双开时启动。
#[cfg_attr(not(feature = "cluster"), allow(unused_variables))]
pub(crate) async fn init_cluster(ctx: &GatewayCtx) -> Result<ClusterWiring> {
    // ctx 影子重绑（同款）：块内原文引用局部名不变，所有权拓扑不变。
    // 门控取各名字在本函数内的实际消费门（全部落在 cfg(cluster) 块内），
    // 避免 cluster 裁剪组合的 unused 警告。
    #[cfg(feature = "cluster")]
    let home = ctx.home.clone();
    #[cfg(feature = "cluster")]
    let cfg = ctx.cfg.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let estop = ctx.estop.clone();
    #[cfg(feature = "cluster")]
    let bus = ctx.bus.clone();
    #[cfg(feature = "cluster")]
    let data_store = ctx.data_store.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_store = ctx.board_store.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_quota = ctx.board_quota.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_moderator_loop = ctx.board_moderator_loop.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let autopilot_cluster_slot = ctx.autopilot_cluster_slot.clone();
    #[cfg(all(feature = "forge", feature = "cluster"))]
    let forge_for_web = ctx.forge_for_web.clone();

    // Swarm：讨论事件入站箱前向声明（原 run() 项随
    // 整体迁入——赋值在本块 nb_bus 统一装配段（全员 Some，BUG-20261118）、
    // 消费在 PB-5；board feature 裁剪下恒 None——adapter 不接讨论通道。）
    #[cfg(feature = "cluster")]
    #[allow(unused_mut, unused_assignments)]
    let mut board_worker_inbox: Option<
        std::sync::Arc<crate::cluster::cluster_agent::DiscussionInbox>,
    > = None;

    // Step 9a: Set up cluster.
    // Mirrors Go's bot_service.go initComponents → startCluster.
    // The Cluster object and adapter are always created for dynamic start/stop support.
    // Network components (RPC server, discovery) only start when both config flags are enabled.
    #[cfg(feature = "cluster")]
    let cluster_master_enabled = cfg.cluster.as_ref().map(|c| c.enabled).unwrap_or(false);
    #[cfg(feature = "cluster")]
    let cluster_app_cfg = nemesis_cluster::config_loader::load_app_config(&home.join("workspace"));
    #[cfg(feature = "cluster")]
    let cluster_should_start = cluster_master_enabled && cluster_app_cfg.enabled;

    // 二期（goal：桥集群）：cluster 句柄槽——Arc<Cluster> 构建在下方
    // cfg(feature = "cluster") 块内、块后不可见；桥两处装配（hub 侧身份
    // sink 注入 / 设备侧 hello 集群身份快照）都在块外的 relay/web 装配段，
    // 经 OnceLock 槽位回填写取用（同 sweep_cluster_slot 模式）。
    #[cfg(feature = "cluster")]
    let bridge_cluster_slot: Arc<std::sync::OnceLock<Arc<nemesis_cluster::cluster::Cluster>>> =
        Arc::new(std::sync::OnceLock::new());

    // Cluster RPC resources — filled inside the cluster block below, consumed by SharedResources.
    #[allow(unused_mut)] // mut only needed when feature="cluster" assigns these in the init block
    let mut cluster_rpc_call_fn: Option<
        Arc<
            dyn Fn(
                    &str,
                    &str,
                    serde_json::Value,
                ) -> std::pin::Pin<
                    Box<dyn std::future::Future<Output = Result<serde_json::Value, String>> + Send>,
                > + Send
                + Sync,
        >,
    > = None;
    #[allow(unused_mut)]
    let mut cluster_rpc_config: Option<nemesis_agent::ClusterRpcConfig> = None;
    #[allow(unused_mut)]
    let mut cluster_peers_fn: Option<
        Arc<dyn Fn() -> Vec<(String, String, Vec<String>)> + Send + Sync>,
    > = None;
    #[allow(unused_mut)]
    let mut cluster_auto_target_fn: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>> = None;
    // Cluster refs saved during init, used to create adapter after SharedResources is built.
    #[cfg(feature = "cluster")]
    #[allow(unused_assignments)] // always overwritten by the cluster init block below
    let mut cluster_adapter_refs: Option<(
        Arc<nemesis_cluster::cluster::Cluster>,
        Arc<nemesis_cluster::ClusterTaskList>,
        Arc<nemesis_cluster::ClusterWorkQueue>,
        Arc<dyn nemesis_cluster::rpc::peer_chat_handler::TaskResultPersister>,
    )> = None;
    // Always create cluster infrastructure (Cluster object, handlers, adapter refs).
    // Network components are started below only when cluster_should_start is true.
    // （estop 句柄创建已上移到 cron 装配前——F-：cron 闭包与评审依赖集
    // / SharedResources 共享同一 Arc。）
    // `#[cfg]` 整段摘除（非 cfg_attr+dead_code）：类型位引用
    // `crate::board::review::`，feature 关闭时必须整体出编译（
    // CI feature-matrix 根修；消费点均挂同闸）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_estop_parked = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(
        crate::board::review::ParkedKind,
        i64,
    )>::new()));
    // / 自检取证路由表：selfcheck 派发不写 issue_dispatch，callback
    // 凭本表识别取证任务并路由到二段验收（评审任务与回调闭包共享）。
    // 路由键同步落 board store selfcheck_pending 持久
    // 表——gateway 重启清零内存表后，worker 取证回调由持久层兜底路由 +
    // sweep 恢复臂/轮询臂收口（此前证据被静默销毁、单据永久卡 in_review）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_selfcheck_registry =
        crate::board::review::SelfcheckRegistry::with_store(board_store.clone());
    // /：试玩取证路由表（原型机器行为闸，触点体系 P3b）——内存表
    // + board store playtest_pending 持久兜底，与 selfcheck 同形态。
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_playtest_registry =
        crate::board::review::PlaytestRegistry::with_store(board_store.clone());
    // BUG-20261114-019：发件箱 Arc 越块导出槽。transfer_outbox 绑定活在下方
    // #[cfg(feature = "cluster")] 裸块内（块在函数尾前收口），而 ClusterWiring
    // 字面量在块外——Rust 块作用域无导出，经此外层槽把 Arc 带到返回点。
    // 延迟初始化（无 None 初值）：三处同 gate（声明/赋值/字段读），
    // all(board,cluster) 构建下赋值无条件先于读取，其余构建整体消失。
    #[cfg(all(feature = "board", feature = "cluster"))]
    let transfer_outbox_for_wiring: Option<
        std::sync::Arc<nemesis_cluster::outbox::TransferOutbox>,
    >;
    #[cfg(feature = "cluster")]
    {
        // Build ClusterConfig — node_id 留空，with_workspace() 会从 peers.toml [node] 段加载真实身份；
        // node_name 传 config.cluster.json 显式显示名（空 = cluster.rs 自动解析链：hostname → Bot {id8}）。
        let cluster_config = nemesis_cluster::types::ClusterConfig {
            node_id: String::new(),
            bind_address: format!("0.0.0.0:{}", cluster_app_cfg.rpc_port),
            peers: vec![],
            node_name: cluster_app_cfg.node_name.clone(),
        };

        let mut cluster = nemesis_cluster::cluster::Cluster::with_workspace(
            cluster_config,
            home.join("workspace"),
        );

        // Set ports and node info from app config
        cluster.set_ports(cluster_app_cfg.port, cluster_app_cfg.rpc_port);
        cluster.set_broadcast_interval(std::time::Duration::from_secs(
            // 上界钳制（BUG-20261116-001）：sync loop interval() 巨值防护。
            crate::common::bounded_tick_interval_secs(cluster_app_cfg.broadcast_interval, 1),
        ));
        cluster.set_node_type("agent");
        // 运行时硬化批：announce 携带本节点构建号（编译期 git 短 hash），
        // 对端注册表透传 → Dashboard 节点面展示，三机换装偏斜一眼可见。
        cluster.set_build_hash(crate::common::VERSION_INFO.git_commit);
        // 家族纪律 DI（BUG-20261120-009，208/R1988 同形态）：进程终态令牌
        // 注入集群 → 漫游会话池心跳循环（nemesis-cluster 内常驻 timer-park
        // 循环，023 横扫只覆盖 nemesisbot crate）。roaming 未启用时静默待用。
        cluster.set_roaming_terminal_token(terminal_cancel_token().clone());

        // Swarm: 节点发现 → 自动收编进看板频道（first-join 语义：
        // 成员在 channel_member 全表零行 = 全新节点才自动入；管理员手动
        // 调整过的不被 announce 拉回）。role=worker 且 category 含 qa →
        // #qa，其余 worker → #dev；coordinator / 本节点不入。注册在静态
        // peers 装载之前 —— 启动时静态对端同样收编。
        // 停车场 sweep：cluster 句柄经 OnceLock 回填（回调注册早于
        // Arc::new(cluster)，同 autopilot 槽位模式）；10s 节流抗 announce
        // 风暴；estop 挂起时不派发（急停冻结一切自动 agent 活动）。
        // None = 从未跑过（Option 防开机窗口 Instant 下溢）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        let (sweep_cluster_slot, sweep_last, estop_for_sweep) = {
            let slot: Arc<std::sync::OnceLock<Arc<nemesis_cluster::cluster::Cluster>>> =
                Arc::new(std::sync::OnceLock::new());
            let last: Arc<std::sync::Mutex<Option<std::time::Instant>>> =
                Arc::new(std::sync::Mutex::new(None));
            (slot, last, estop.clone())
        };

        #[cfg(all(feature = "board", feature = "cluster"))]
        {
            let store_for_hook = board_store.clone();
            let self_node_id = cluster.node_id().to_string();
            let sweep_cluster_slot = sweep_cluster_slot.clone();
            let sweep_last = sweep_last.clone();
            // 真机缺陷（双端双平台复现）：本闭包在 std 线程
            // discovery-udp-listen 上触发——该线程无 tokio reactor，闭包内
            // 直接 tokio::spawn 会 panic 并炸死监听线程 → announce 接收全哑
            // （节点上线/刷新静默失联，停车场 sweep/看板收编永不触发，且
            // health 探针走 tokio 任务所以状态看起来仍正常——高度迷惑）。
            // 根修：组装期（tokio 上下文内）捕获 Handle，回调里用 Handle::spawn。
            let discovery_rt = tokio::runtime::Handle::current();
            cluster.set_on_node_discovered(Arc::new(move |node_id, role, category| {
                // sweep 先于 auto-join 的 self/非 worker 早退：任何非本节点
                // announce（含身份/tags 变更刷新）都是重试信号；本节点自身
                // 的 announce 不是（派发匹配器本就排除本机）。
                // 触发闸（estop 短路 + 10s 节流）抽为 board_review:
                // park_sweep_gate（可测）：estop 挂起 → 拒且不消耗节流窗口。
                if node_id != self_node_id && sweep_cluster_slot.get().is_some() {
                    let throttle_ok = {
                        let mut last = sweep_last
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        crate::board::review::park_sweep_gate(
                            estop_for_sweep.is_engaged(),
                            &mut last,
                            std::time::Instant::now(),
                            std::time::Duration::from_secs(10),
                        )
                    };
                    if throttle_ok {
                        let store = store_for_hook.clone();
                        let cluster = sweep_cluster_slot.get().unwrap().clone();
                        let node_id = node_id.to_string();
                        discovery_rt.spawn(async move {
                            if let Some(store) = store.as_ref() {
                                let actor = nemesis_board::Actor::system("board");
                                let (cands, dispatched, failed) =
                                    nemesis_web::handlers::board::sweep_parked_dispatches(store, &cluster, &actor);
                                if dispatched > 0 || failed > 0 {
                                    info!(
                                        "[Gateway] 停车场 sweep：候选 {cands} 派出 {dispatched} 失败 {failed}（节点 {} 上线/刷新触发）",
                                        node_id
                                    );
                                }
                                // （goal）重平衡：announce 节点有空闲 slot
                                // 时，从超载 worker（活跃 = 在途+排队 > cap）偷
                                // 排队单转派过来——新设备上线即有活接（准入控制
                                // 留量的承接半环）。B1.4 ④：cap 改走 backend
                                // 容量问询（backend 内部接 config 读数，热改
                                // 即时生效语义保持）。
                                let moved = nemesis_web::handlers::board::rebalance_queued_to_worker(
                                    store,
                                    &cluster,
                                    &node_id,
                                    &actor,
                                )
                                .await;
                                if moved > 0 {
                                    info!(
                                        "[Gateway] D0b 重平衡：{moved} 单转派至 {node_id}"
                                    );
                                }
                            }
                        });
                    }
                }
                let Some(store) = store_for_hook.as_ref() else {
                    return;
                };
                if node_id == self_node_id || !role.eq_ignore_ascii_case("worker") {
                    return;
                }
                let channel_name = if category.to_lowercase().contains("qa") {
                    "#qa"
                } else {
                    "#dev"
                };
                let member = nemesis_board::Actor::agent(node_id);
                match store.has_any_channel_membership(&member) {
                    Ok(true) => {} // 已见过的成员：手动调整不被撤销
                    Ok(false) => match store.get_channel_by_name(channel_name) {
                        Ok(Some(ch)) => {
                            if let Err(e) = store.join_channel(ch.id, member) {
                                warn!("[Gateway] Board auto-join failed: {}", e);
                            } else {
                                info!(
                                    "[Gateway] Board: node {} auto-joined {}",
                                    node_id, channel_name
                                );
                            }
                        }
                        Ok(None) => {}
                        Err(e) => warn!("[Gateway] Board auto-join lookup failed: {}", e),
                    },
                    Err(e) => warn!("[Gateway] Board auto-join probe failed: {}", e),
                }
            }));
        }

        // Load static peers from peers.toml into the registry
        // The peers.toml uses [peers.Key] table format (not [[peers]] array),
        // so we parse it manually.
        let peers_toml_path = common::cluster_dir(&home).join("peers.toml");
        if peers_toml_path.exists()
            && let Ok(content) = std::fs::read_to_string(&peers_toml_path)
            && let Ok(doc) = content.parse::<toml::Value>()
            && let Some(peers_table) = doc.get("peers").and_then(|v| v.as_table())
        {
            for (key, val) in peers_table {
                // 表键即 peer_id（发现②/ 起写盘为字面 id，TOML 引号键保
                // 真；旧版 sanitize 有损键的存量条目靠运行期占位升级归一）。
                let peer_id = key.clone();
                let addr = val.get("address").and_then(|v| v.as_str()).unwrap_or("");
                let name = val.get("name").and_then(|v| v.as_str()).unwrap_or(&peer_id);
                let role = val.get("role").and_then(|v| v.as_str()).unwrap_or("worker");
                let cat = val
                    .get("category")
                    .and_then(|v| v.as_str())
                    .unwrap_or("general");
                let tags: Vec<String> = val
                    .get("tags")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                // 静态声明职能/档位（BUG-20261207-032：PeerConfig schema
                // 明言 [peers.X] 手工声明远端职能/档位走这两个键；此前装载
                // 器不读 = 声明面存在消费面缺失）。形态同 tags：trim + 滤空；
                // 非法 slug 由 matcher 精确匹配天然不命中（不另设校验闸）。
                let professions: Vec<String> = val
                    .get("professions")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                let tier = val
                    .get("tier")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                if addr.is_empty() {
                    continue;
                }
                // The address field contains UDP host:port (e.g., "127.0.0.1:11950").
                // RPC port resolution: explicit `rpc_port` field (written by pair /
                // placeholder upgrade with the *probed* value) wins; fall back to
                // the udp+10000 convention for legacy/hand-written entries.
                // iroh 形态地址（`iroh:<hex>[@<ip:port>]`）自带完整寻址，
                // 不过 parse_host_port（拆 host:port 会拆坏 node_id）——原样
                // 透传；rpc_port 仅作记录占位（闸要求非 0，照常 resolve）。
                let (host, udp_port) = if addr.starts_with("iroh:") {
                    (addr.to_string(), 0)
                } else {
                    parse_host_port(addr)
                };
                let rpc_port =
                    nemesis_cluster::cluster_config::resolve_peer_rpc_port(val, udp_port);
                // iroh-only 条目不依赖 rpc_port 寻址（node_id 即地址，
                // primary 不拼 port）——缺省给非 0 占位过闸（rpc_port
                // ==0 视为 unusable 记录会被拒绝入册）。
                let rpc_port = if addr.starts_with("iroh:") && rpc_port == 0 {
                    1
                } else {
                    rpc_port
                };
                let addresses = if host.is_empty() { vec![] } else { vec![host] };
                info!(
                    "[Gateway] Loading static peer: {} ({}) addr={} rpc_port={}",
                    name, peer_id, addr, rpc_port
                );
                cluster.handle_discovered_node_ex(
                    &peer_id,
                    name,
                    addresses,
                    rpc_port,
                    role,
                    cat,
                    tags,
                    vec![],
                    "unknown",
                    professions,
                    tier,
                    Vec::new(),
                    None,
                    None,
                    None,
                    None,
                    None,
                    "",
                );
                // Mark as static/configured so flaky UDP discovery
                // (e.g. multi-node on one device) can't take it
                // offline via check_health staleness — the address
                // is known, only explicit removal/RPC-failure takes
                // it down.
                cluster.mark_peer_static(&peer_id);
            }
        }

        // --- Create and set RPC Server (before start, needs &mut self) ---
        let rpc_server_config = nemesis_cluster::rpc::server::RpcServerConfig {
            bind_address: format!("0.0.0.0:{}", cluster_app_cfg.rpc_port),
            ..Default::default()
        };
        cluster.set_rpc_server(Arc::new(nemesis_cluster::rpc::server::RpcServer::new(
            rpc_server_config,
        )));

        // Start cluster (registers local node, creates RPC client, starts sync/recovery loops)
        cluster.start();

        // 节点身份（node_id / node_name）由 with_workspace() 从 peers.toml [node] 段加载，
        // 这里直接从 cluster 拿真值供下游消费（ClusterRpcConfig.local_node_id、Forge 桥、日志）。
        let node_id = cluster.node_id().to_string();
        let node_name = cluster.node_name();
        info!(
            "[Gateway] Cluster started (node_id: {}, name: {}, udp: {}, rpc: {})",
            node_id, node_name, cluster_app_cfg.port, cluster_app_cfg.rpc_port
        );

        // Diagnostic: list registry contents after start
        {
            let all_nodes = cluster.list_nodes();
            for n in &all_nodes {
                info!(
                    "[Gateway] Registry node: {} (id={}) status={:?} addr={}",
                    n.base.name, n.base.id, n.status, n.base.address
                );
            }
        }

        // Register RPC handlers on the server
        if let Err(e) = cluster.register_basic_handlers() {
            warn!("[Gateway] Failed to register basic RPC handlers: {}", e);
        }

        // --- peer_chat 就绪闸（BUG-20261224-015）：抢占在 RPC 端口开放之前 ---
        // 真 PeerChatHandler 要到本块后段（~800 行装配之后）才就绪，而 RPC
        // 端口在下面的 `rpc_server_ref.start()` 就已开放——窗口期内到达的
        // peer_chat 落进 RpcServer 的默认桩：只回 `accepted` 不入队（假 ACK）。
        // 实证（cluster UAT T47，12-24 ET39/ET40 连发）：节点 B 重启，RPC
        // 端口开放比真 handler 注册早 ~1.6s；A 的健康探针在窗口内成功 →
        // Offline→Online 翻转 → D0b 重平衡把排队单转派给 B → 被默认桩吞掉
        // → 发放账本停在 [cancelled, dispatched]。
        // 修法：这里先把 gated handler 装进 live handler 表（覆盖默认桩），
        // 真 handler 未就绪时请求**有界等待**（不回假 ACK），就绪即交真身；
        // 超时回 error 帧（派发侧按失败补偿——fail-closed）。等待上限远小于
        // 派发侧 RPC 超时（board 派发 30s）。handler 跑在
        // `run_off_worker`（block_in_place）内，有界睡眠不卡 runtime。
        let peer_chat_ready: Arc<std::sync::OnceLock<PeerChatReady>> =
            Arc::new(std::sync::OnceLock::new());
        if let Err(e) = register_peer_chat_gated(
            |action, handler| cluster.register_rpc_handler(action, handler),
            &peer_chat_ready,
            PEER_CHAT_READY_WAIT,
            peer_chat_serve,
        ) {
            // 抢占失败 = 默认桩仍在位（窗口期可吞单）。cluster.start() 已
            // 先行，正常不可达；留 error 取证。
            error!(
                "[Gateway] peer_chat 就绪闸注册失败——RPC 端口开放后将回落默认桩（假 ACK 风险）: {}",
                e
            );
        }

        // Start RPC server (network operation — only when cluster is fully enabled).
        if cluster_should_start {
            // vault fail-closed（扩展）：token 引用解析
            // 失败**或**为空 → 拒绝 bind（宁可没有 RPC，不可无认证 RPC）。
            // 节点其余功能照常，日志已带补救指引。
            if cluster.rpc_auth_unavailable() {
                if cluster.rpc_reference_broken() {
                    error!(
                        "[Gateway] Cluster RPC auth token 引用解析失败 —— fail-closed：RPC 服务不启动（请修复引用或运行 `nemesisbot vault set <alias>`）"
                    );
                } else {
                    error!(
                        "[Gateway] Cluster RPC auth token 为空 —— fail-closed：RPC 服务不启动（无认证 RPC = 局域网任意主机可驱动本节点 agent）。请运行 `nemesisbot cluster token generate --save`（或重跑 `nemesisbot cluster enable`）后重启网关"
                    );
                }
            } else {
                let rpc_server_ref = cluster.rpc_server().expect("rpc_server just set").clone();
                info!(
                    "[Gateway] Starting RPC server on 0.0.0.0:{}",
                    cluster_app_cfg.rpc_port
                );
                // Await start() synchronously — it binds the TCP listener and spawns the
                // accept loop, then returns. This ensures default handlers are registered
                // before we overwrite them below.
                if let Err(e) = rpc_server_ref.start().await {
                    error!(
                        "[Gateway] RPC server error on port {}: {}",
                        cluster_app_cfg.rpc_port, e
                    );
                }
                info!(
                    "[Gateway] RPC server started on port {}",
                    cluster_app_cfg.rpc_port
                );

                // iroh 漫游叠加层。仅在
                // config.cluster.json `roaming.enabled=true`（Dashboard「跨网」
                // TAB / `cluster roaming enable` CLI 显式 opt-in）时启用；缺
                // key 自动备料。失败 warn 不炸集群——漫游是叠加层，TCP 主通
                // 路不受影响。放 token fail-closed 分支内 = 拒绝无认证 iroh 面。
                match cluster.setup_roaming().await {
                    Ok(true) => info!("[Gateway] Roaming overlay (iroh) active"),
                    Ok(false) => {
                        tracing::debug!(
                            "[Gateway] Roaming overlay not enabled (config roaming.enabled is not true)"
                        )
                    }
                    Err(e) => warn!(
                        "[Gateway] Roaming overlay setup failed (TCP paths unaffected): {}",
                        e
                    ),
                }
            }
        }

        // QUIC 中继服务器随 gateway 进程内启动（QUIC 插件化：运行面在
        // plugin_roaming 插件，宿主只剩闸判定 + 调插件 start——iroh-relay
        // 栈不在本进程）。**独立闸**：唯一依据 = config.quic.json
        // relay.enabled（与集群解耦——「中继是 QUIC 的行为」，
        // 集群关了中继照起）。插件已在 assemble 期按「文件在场即加载」装载；
        // relay.enabled=true 而插件缺席/拒载 = 诚实降级 warn，中继不起。
        // token 空 = 插件内 fail-closed 拒启（token_missing 回执）。失败
        // warn 不炸网关（端口占用/证书非法/token 空在此显形）。
        {
            let relay_cfg = nemesis_cluster::roaming::quic_config::resolved_quic(
                &crate::common::quic_config_path(&home),
            );
            if !relay_cfg.relay.enabled {
                tracing::debug!(
                    "[Gateway] Self-hosted relay not enabled (config.quic.json relay.enabled is not true)"
                );
            } else {
                match crate::plugins::roaming_plugin_loader::roaming_start().await {
                    Ok(status) => info!(
                        "[Gateway] Self-hosted relay server active (plugin_roaming): http={:?} quic={:?}",
                        status.get("http_addr"),
                        status.get("quic_addr")
                    ),
                    Err(e) => warn!("[Gateway] Self-hosted relay setup failed: {}", e),
                }
            }
        }

        // Now register custom peer_chat handler using PeerChatHandler.
        // NOTE: We create the handler here but register it AFTER Arc::new(cluster)
        // so the closure can capture the Arc and register the remote node in the registry.
        let result_store = cluster.result_store().clone();
        let node_id_for_handler = node_id.clone();
        let _node_name_for_handler = node_name.clone();

        let mut handler = nemesis_cluster::rpc::peer_chat_handler::PeerChatHandler::new(
            node_id_for_handler.clone(),
        );
        let llm_timeout = nemesis_cluster::rpc::peer_chat_handler::llm_timeout_from_config_secs(
            cluster_app_cfg.llm_timeout_secs,
        );
        handler.set_timeout(llm_timeout);
        // /（看板项目档案 goal）：任务接收钩子——档案管线派发
        // （payload `_baseline_commit`）解包基线工作副本到
        // `<workspace>/cluster/exec/<task_id>/` 并注入 prompt 工作目录段。
        // 非档案 payload 零改动；不依赖 transfer 栈装配（独立成立）。
        #[cfg(feature = "cluster")]
        handler.set_task_receive_hook(std::sync::Arc::new(
            nemesis_cluster::exec_workspace::ExecReceiveHook::new(&home.join("workspace")),
        ));

        // Create cluster agent work queue and task list.
        let cluster_data_dir = nemesis_path::workspace_data_dir(&home);
        let cluster_task_list = Arc::new(nemesis_cluster::ClusterTaskList::new(&cluster_data_dir));
        let cluster_work_queue = Arc::new(nemesis_cluster::ClusterWorkQueue::new(64));
        handler.set_cluster_queue(cluster_task_list.clone(), cluster_work_queue.clone());

        // BUG-3：终态任务防御清扫（60s 周期）。正常路径
        // complete_task 在所有执行出口移除条目；本清扫兜退化残留（拒绝
        // 回滚遗漏 / 未来路径忘记清理），终态条目见即清、常态零开销。
        {
            let task_list_for_sweep = cluster_task_list.clone();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                    // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                    if !terminal_loop_tick(terminal_cancel_token(), ticker.tick()).await {
                        break;
                    }
                    task_list_for_sweep.remove_terminal_tasks();
                }
            });
        }

        // Set RPC client for callbacks (after cluster.start() creates the client).
        let rpc_client = cluster.rpc_client_arc();
        if let Some(client) = rpc_client.clone() {
            handler.set_rpc_client(client);
        }

        // --- -b（三期）：mandate 签名授权装配 ---
        // 密钥 load-or-generate（损坏 = Err 拒绝，禁用签名不静默换钥）→
        // A 端签名器注入 RpcClient（dispatch 咽喉逐单签）+ 运行时公钥覆盖
        // announce 槽位；B 端前置闸 MandatePolicy 注入 PeerChatHandler
        //（mode=off 时也显式装配——None 语义是 verify，必须显式 Off 才能关）。
        // 任何失败只降级 + warn，不阻断 cluster 启动。
        let mandate_ws = home.join("workspace");
        let mandate_cfg = &cluster_app_cfg.mandate;
        let mandate_key =
            nemesis_cluster::roaming::mandate::load_or_generate_mandate_key(&mandate_ws);
        // kf 留给 #34 节点签名段复用（同钥一次 IO——二次 load-or-generate
        // 语义幂等但多一次读，没必要）。
        let mandate_kf: Option<nemesis_cluster::roaming::mandate::MandateKeyFile> =
            match mandate_key {
                Ok(kf) => {
                    // peers.toml [node].pubkey 与运行时密钥的 mismatch warn 在
                    // set_mandate_pubkey 内部（槽位现值 = Cluster::new 种入的
                    // 静态声明）。
                    cluster.set_mandate_pubkey(kf.public_key.clone());
                    if mandate_cfg.sign_enabled {
                        match nemesis_cluster::roaming::mandate::MandateSigner::from_key_file(
                            &kf,
                            mandate_cfg.allowlist_or_unlimited(),
                            mandate_cfg.window_secs,
                            mandate_cfg.max_tokens,
                            mandate_cfg.max_tool_calls,
                        ) {
                            Ok(signer) => {
                                let signer = std::sync::Arc::new(signer);
                                if let Some(client) = rpc_client.as_ref() {
                                    client.set_mandate_signer(signer.clone());
                                    info!(
                                        "[Gateway] mandate 签名器就绪（key_fp={}，window={}s，allowlist={}）",
                                        signer.key_fp,
                                        mandate_cfg.window_secs,
                                        match mandate_cfg.allowlist_or_unlimited() {
                                            Some(list) => list.join(","),
                                            None => "不限".to_string(),
                                        }
                                    );
                                }
                            }
                            Err(e) => warn!(
                                "[Gateway] mandate 签名器构造失败（出站不签名，B 端 verify 对缺失放行）: {e}"
                            ),
                        }
                    }
                    Some(kf)
                }
                Err(e) => {
                    warn!(
                        "[Gateway] mandate 密钥不可用（本节点不签名不宣告公钥；对端 verify 模式对缺失放行）: {e}"
                    );
                    None
                }
            };
        // mode 词表声明为「未知值按 verify 处理 + WARN（装配期）」——
        // verify 是保守缺省，但用户想配 require（严格档）写错字时静默落
        // verify 是 fail-open 方向的静默降级，必须 loud 可见（对齐
        // InstructionTrust::from_policy 先例形态）。
        {
            let normalized = mandate_cfg.mode.trim().to_lowercase();
            if !normalized.is_empty()
                && !matches!(normalized.as_str(), "off" | "verify" | "require")
            {
                warn!(
                    "[Gateway] mandate mode 未知值 '{}'，按 verify 处理（词表：off | verify | require）",
                    mandate_cfg.mode
                );
            }
        }
        handler.set_mandate_policy(nemesis_cluster::roaming::mandate::MandatePolicy {
            workspace: mandate_ws,
            mode: mandate_cfg.resolve_mode(),
        });
        if mandate_cfg.resolve_mode() == nemesis_cluster::config_loader::MandateMode::Require {
            info!("[Gateway] mandate B 端 posture=require（缺失 mandate 的旧节点任务将被拒绝）");
        }

        // --- #34：节点签名（传输层短效令牌——每请求 P2P 自签）装配 ---
        // A 端签名器注入 RpcClient（dispatch 咽喉每请求签，密钥复用
        // mandate_key.json）；B 端 NodeSigPolicy 注入 RpcServer（dispatch
        // 单一漏斗验签，TOFU 钉存复用 trust.toml mandate 面）。mode=off 时
        // 也显式装配——None 语义是 verify，必须显式 Off 才能关。任何失败
        // 只降级 + warn，不阻断 cluster 启动。
        {
            let node_sig_cfg = &cluster_app_cfg.node_sig;
            let node_sig_ws = home.join("workspace");
            // mode 词表未知值 loud WARN（mandate 同款——写错字静默落 verify
            // 是 fail-open 方向的静默降级）。
            {
                let normalized = node_sig_cfg.mode.trim().to_lowercase();
                if !normalized.is_empty()
                    && !matches!(normalized.as_str(), "off" | "verify" | "require")
                {
                    warn!(
                        "[Gateway] node_sig mode 未知值 '{}'，按 verify 处理（词表：off | verify | require）",
                        node_sig_cfg.mode
                    );
                }
            }
            // A 端：签名器（sign_enabled 闸；密钥复用 mandate_kf——同钥一次
            // IO；密钥不可用 = 不签名 + warn，mandate 失败臂已统一告警）。
            if node_sig_cfg.sign_enabled {
                match mandate_kf
                    .as_ref()
                    .map(nemesis_cluster::roaming::node_sig::NodeSigSigner::from_key_file)
                {
                    Some(Ok(signer)) => {
                        if let Some(client) = rpc_client.as_ref() {
                            info!(
                                "[Gateway] 节点签名器就绪（key_fp={}，window={}s）",
                                signer.key_fp, node_sig_cfg.window_secs
                            );
                            client.set_node_sig_signer(std::sync::Arc::new(signer));
                        }
                    }
                    Some(Err(e)) => warn!(
                        "[Gateway] 节点签名器构造失败（出站不签名，对端 verify 对缺失放行）: {e}"
                    ),
                    None => warn!(
                        "[Gateway] 节点签名密钥不可用（复用 mandate_key.json，见上方 mandate 密钥告警；出站不签名）"
                    ),
                }
            }
            // B 端：验签策略注入 RpcServer（live 槽——装配晚于 start 也生效；
            // cluster.rpc_server() 缺席 = server 未启动，诚实跳过）。
            if let Some(server) = cluster.rpc_server() {
                server.set_node_sig_policy(nemesis_cluster::roaming::node_sig::NodeSigPolicy::new(
                    node_sig_ws,
                    node_sig_cfg.resolve_mode(),
                    node_sig_cfg.window_secs,
                ));
                if node_sig_cfg.resolve_mode()
                    == nemesis_cluster::config_loader::NodeSigMode::Require
                {
                    info!(
                        "[Gateway] 节点签名 B 端 posture=require（缺失签名的旧节点请求将被拒绝）"
                    );
                }
            }
        }

        // --- /-（看板项目档案 goal）：分块档案传输栈 ---
        // 收件 sink（inbox 落地 + manifest 核验 + master 护栏）与发件
        // outbox（worker 推送循环）。护栏初值读 board.archive.max_transfer_bytes，
        // 热刷新循环在 handler 注册段启动。on_landed/on_overlimit 回调 =
        // board_archive_ingest（无处安置诚实留收件箱，不删不弃）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        let (transfer_sink, transfer_outbox): (
            Option<std::sync::Arc<nemesis_cluster::transfer::TransferSink>>,
            Option<std::sync::Arc<nemesis_cluster::outbox::TransferOutbox>>,
        ) = match rpc_client.clone() {
            Some(rc) => {
                // （机制加固）注记：本根与锚点主根同源
                //（workspace canonical 布局）。init_cluster 先于
                // shared_resources 构造（gateway.rs Phase），拿不到
                // workspace_dir()——gateway 恒 canonical（agent_build 显式
                // 写出），本表达式与 SharedResources::workspace_dir() 字节
                // 等价；改 workspace 解析语义时必须同改（契约测试
                // anchor_root_contract_single_source 钉死三者一致）。
                let ws_dir = home.join("workspace");
                let limit0 = cfg
                    .board
                    .as_ref()
                    .map(|b| b.archive.max_transfer_bytes)
                    .unwrap_or_else(|| {
                        nemesis_config::BoardArchiveConfig::default().max_transfer_bytes
                    });
                let sink = std::sync::Arc::new(nemesis_cluster::transfer::TransferSink::new(
                    &ws_dir, limit0,
                ));
                if let Some(store) = board_store.clone() {
                    let store_landed = store.clone();
                    sink.set_on_landed(std::sync::Arc::new(move |task_id, dir| {
                        crate::board::archive_ingest::ingest_landed(&store_landed, task_id, dir);
                    }));
                    let store_ol = store;
                    sink.set_on_overlimit(std::sync::Arc::new(move |req| {
                        crate::board::archive_ingest::note_overlimit(&store_ol, req);
                    }));
                }
                let transport = std::sync::Arc::new(
                    nemesis_cluster::outbox::RpcTransferTransport::new(rc.clone(), node_id.clone()),
                );
                let limit_cell = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(limit0));
                let provider: Box<dyn Fn() -> u64 + Send + Sync> = {
                    let c = limit_cell.clone();
                    Box::new(move || c.load(std::sync::atomic::Ordering::Relaxed))
                };
                let outbox = std::sync::Arc::new(nemesis_cluster::outbox::TransferOutbox::new(
                    &ws_dir,
                    node_id.clone(),
                    transport,
                    provider,
                ));
                // 健康联动注入——RpcClient 判 Offline 的
                // 对端暂停回传（跳过本轮，不计数不打日志），回 Online 后下
                // 一 tick 自然恢复。节点未知按可推处理（fast-fail 诚实暴露）。
                outbox.set_online_check(Box::new({
                    let rc = rc.clone();
                    move |peer| rc.is_peer_online(peer).unwrap_or(true)
                }));
                // 推送并发上限注入（config.cluster.json 两键，缺省 8/2；
                // 2026-11-14 审查发现 #4 队头阻塞根修——旧实现单循环串行，
                // 一个离线目标的退避窗口把其他在线目标的条目全堵住）。
                outbox.set_push_caps(
                    cluster_app_cfg.outbox_push_concurrency,
                    cluster_app_cfg.outbox_per_target_concurrency,
                );
                // /（看板项目档案 goal 合并批）：基线推送器装配——board.rs
                // 派发链（dispatch_issue_core）消费；复用既有分块传输通路
                //（begin/chunk/end，AEAD 鉴权）+ 同一 limit 热刷新 cell（
                // 护栏基线下发同源）。board store 未装配 = 不装（派发走既有
                // 无基线路径，push_dispatch_baseline Ok(None)）。
                if board_store.is_some()
                    && let Some(rc) = rpc_client.clone()
                {
                    let push_transport = std::sync::Arc::new(
                        nemesis_cluster::outbox::RpcTransferTransport::new(rc, node_id.clone()),
                    );
                    let cell = limit_cell.clone();
                    let pusher =
                        std::sync::Arc::new(nemesis_web::handlers::board::BaselinePusher {
                            transport: push_transport,
                            source_node_id: node_id.clone(),
                            max_bytes: Box::new(move || {
                                cell.load(std::sync::atomic::Ordering::Relaxed)
                            }),
                        });
                    if nemesis_web::handlers::board::install_baseline_pusher(pusher) {
                        info!("[Gateway] Board baseline pusher armed (E2)");
                    }
                }
                // 热生效：30s 周期现读 config.json board.archive 段。
                {
                    let sink_ref = sink.clone();
                    let cell = limit_cell.clone();
                    let cfg_path = std::path::Path::new(&home).join("config.json");
                    tokio::spawn(async move {
                        // BUG-2：孤儿分块暂存按龄清扫 TTL
                        // （对齐 task_result / outbox 死信 / 续行快照 7 天
                        // 口径）；进行中传输的分块写入持续刷新目录 mtime，
                        // TTL 内不受影响。横扫四轮（2026-11-06）起同一
                        // 闸也管已落地未消费任务目录（sweep_stale_landed
                        // ——正常消费分钟级，7 天远大于一切合法驻留）。
                        const TRANSFER_STALE_TTL: std::time::Duration =
                            std::time::Duration::from_secs(7 * 24 * 3600);
                        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
                        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        loop {
                            // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                            // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                            if !terminal_loop_tick(terminal_cancel_token(), ticker.tick()).await {
                                break;
                            }
                            if let Ok(raw) = nemesis_utils::fsutil::read_config_string(&cfg_path)
                                && let Ok(live) =
                                    serde_json::from_str::<nemesis_config::Config>(&raw)
                                && let Some(b) = live.board
                            {
                                let v = b.archive.max_transfer_bytes;
                                cell.store(v, std::sync::atomic::Ordering::Relaxed);
                                sink_ref.set_max_bytes(v);
                            }
                            // 只动 mtime 早于 TTL 的目录；常态空目录一次
                            // read_dir，开销可忽略。
                            // BUG-20261207-001：三清扫段 spawn_blocking
                            // offload——韧性删除睡眠退避不堵 worker。
                            let sink_for_sweep = std::sync::Arc::clone(&sink_ref);
                            let _ = tokio::task::spawn_blocking(move || {
                                sink_for_sweep.sweep_stale_staging(TRANSFER_STALE_TTL);
                                sink_for_sweep.sweep_stale_landed(TRANSFER_STALE_TTL);
                                sink_for_sweep.sweep_stale_done_receipts(TRANSFER_STALE_TTL);
                            })
                            .await;
                        }
                    });
                }
                (Some(sink), Some(outbox))
            }
            None => (None, None),
        };
        // BUG-20261114-019：越块导出（块外 ClusterWiring 字面量经外层槽消费）。
        // 裸块包裹：cfg 直挂赋值表达式语句是 E0658 实验特性。
        #[cfg(all(feature = "board", feature = "cluster"))]
        {
            transfer_outbox_for_wiring = transfer_outbox.clone();
        }
        #[cfg(not(all(feature = "board", feature = "cluster")))]
        let (_transfer_sink, transfer_outbox): (
            Option<std::sync::Arc<nemesis_cluster::transfer::TransferSink>>,
            Option<std::sync::Arc<nemesis_cluster::outbox::TransferOutbox>>,
        ) = (None, None); // sink 只在 @all(board,cluster) 消费；@not 臂占位

        // Set result persister for fallback when callback fails.
        // 收口：同一份 persister 同时交给 peer_chat_handler
        // （legacy 路径）与 cluster agent work-queue 路径（经
        // cluster_adapter_refs → ClusterServiceAdapter）。此前 work-queue
        // 路径（生产唯一路径）不接 persister：回调失败真结果不落盘 →
        // 恢复轮询只能拿到 running 占位；回调成功占位也不清理。
        let persister: Arc<dyn nemesis_cluster::rpc::peer_chat_handler::TaskResultPersister> =
            Arc::new(ClusterResultPersisterAdapter {
                result_store: result_store.clone(),
                node_id: node_id_for_handler.clone(),
                outbox: transfer_outbox.clone(),
                workspace: Some(home.join("workspace")),
                #[cfg(test)]
                test_join: std::sync::Mutex::new(Vec::new()),
            });
        handler.set_result_persister(persister.clone());

        // We'll register the handler after Arc::new(cluster) below.
        let handler_arc = Arc::new(handler);
        // Register callback handler (placeholder — will be replaced after Arc::new below).
        // This placeholder just acknowledges receipt.
        {
            let _ = cluster.register_rpc_handler(
                "peer_chat_callback",
                Box::new(move |payload| {
                    let task_id = payload
                        .get("task_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    Ok(serde_json::json!({"status": "placeholder", "task_id": task_id}))
                }),
            );
        }

        let cluster = Arc::new(cluster);
        // 自根弱引用安装（ping 探针响应回传自报身份 / 探针成功应用对端身份，
        // UDP 隔离拓扑的身份传播 fallback——见 Cluster::install_self_weak）
        cluster.install_self_weak();

        // 二期：cluster 句柄回填槽（桥身份 sink 注入 / hello 身份快照
        // 构造，均在块外 relay/web 装配段消费）。
        let _ = bridge_cluster_slot.set(cluster.clone());

        // --- （看板项目档案 goal）：档案传输 handler 注册 + 循环启动 ---
        // 5 个 handler（begin/chunk/end/overlimit/pull；master 收前四，worker
        // 收 pull——全员同注册按角色自然分流）。启动清扫补崩溃残留（pushing
        // 重置 + cluster_logs 残留补入队）+ 推送循环（15s tick + kick）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        if let (Some(sink), Some(outbox)) = (transfer_sink.clone(), transfer_outbox.clone()) {
            match nemesis_cluster::outbox::register_transfer_handlers(
                &cluster,
                sink,
                Some(outbox.clone()),
            ) {
                Ok(()) => {
                    // 顺序强制：exec 残留清扫必须先于 outbox sweep_startup
                    // ——后者会对 cluster_logs 残留补纯记录入队，条目一旦先建，
                    // 带变更集的入队就被幂等挡死（模块头注释钦定）。
                    // 启动清扫无活跃任务（进程刚起）→ 恒不跳过。
                    // BUG-20261123-022：sweep_exec_residual 是同步阻塞面
                    // （finish_task_exec 内含 thread::sleep 重试退避 +
                    // remove_file_resilient 瞬时句柄重试 + 子进程树杀等待），
                    // 不得在 tokio worker 上裸跑。同功能三形态对齐：周期清扫
                    // （spawn_periodic_residual_sweep 专用线程）与任务终态
                    // 钩子（bridges on_task_terminal 专用线程）均已线程化，
                    // 唯启动清扫漏网——spawn_blocking 对齐。Join 失败按 0
                    // 继续（清扫是 best-effort 卫生活，启动主流程不被卡）。
                    let home_ws = home.join("workspace");
                    let outbox_for_sweep = std::sync::Arc::clone(&outbox);
                    let swept = tokio::task::spawn_blocking(move || {
                        nemesis_cluster::exec_workspace::sweep_exec_residual(
                            &home_ws,
                            &outbox_for_sweep,
                            &|_| false,
                        )
                    })
                    .await
                    .unwrap_or_else(|e| {
                        tracing::warn!(
                            "[Gateway] Exec workspace residual sweep join failed (continue as 0): {e}"
                        );
                        0usize
                    });
                    if swept > 0 {
                        info!(
                            "[Gateway] Exec workspace residual swept: {swept} task(s) re-enqueued"
                        );
                    }
                    outbox.sweep_startup();
                    outbox.spawn_push_loop();
                    // BUG- D：周期残留清扫（30min）。任务进行中的
                    // 工作副本不可触碰——按 result_store 的在跑标记跳过，
                    // 只收拾真崩溃残留（重启前已由上方 startup sweep 兜底）。
                    let result_store = cluster.result_store().clone();
                    nemesis_cluster::exec_workspace::spawn_periodic_residual_sweep(
                        home.join("workspace"),
                        outbox.clone(),
                        std::sync::Arc::new(move |id: &str| result_store.is_running(id)),
                    );
                    info!("[Gateway] Transfer stack armed (archive inbox+outbox+5 handlers)");
                }
                Err(e) => warn!("[Gateway] Transfer handler registration skipped: {}", e),
            }
            // 兜底拉取 sweep（master 侧；60s 周期）。
            if let (Some(store), Some(rc)) = (board_store.clone(), rpc_client.clone()) {
                let transport = std::sync::Arc::new(
                    nemesis_cluster::outbox::RpcTransferTransport::new(rc, node_id.clone()),
                );
                let seen = Arc::new(tokio::sync::Mutex::new(
                    std::collections::HashSet::<String>::new(),
                ));
                // （机制加固）注记：本根与锚点主根同源
                //（workspace canonical 布局）。init_cluster 先于
                // shared_resources 构造（gateway.rs Phase），拿不到
                // workspace_dir()——gateway 恒 canonical（agent_build 显式
                // 写出），本表达式与 SharedResources::workspace_dir() 字节
                // 等价；改 workspace 解析语义时必须同改（契约测试
                // anchor_root_contract_single_source 钉死三者一致）。
                let ws_dir = home.join("workspace");
                tokio::spawn(async move {
                    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
                    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                        // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                        if !terminal_loop_tick(terminal_cancel_token(), ticker.tick()).await {
                            break;
                        }
                        crate::board::archive_ingest::sweep_missing_archives(
                            &store,
                            &ws_dir,
                            transport.as_ref(),
                            &seen,
                        )
                        .await;
                    }
                });
                info!("[Gateway] Board archive D5 sweep armed (interval=60s)");
            }
        }

        // 回填 autopilot 集群槽位（on_job 闭包经 OnceLock 取用）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        {
            let _ = autopilot_cluster_slot.set(cluster.clone());
            // 停车场 sweep 槽位回填（节点发现闭包经 OnceLock 取用）。
            // 启动期 announce 早于回填也不丢：下一个 announce 周期兜底。
            let _ = sweep_cluster_slot.set(cluster.clone());
        }

        // --- Inject cluster task queue into cluster for callback routing ---
        cluster.set_cluster_task_queue(cluster_task_list.clone(), cluster_work_queue.clone());

        // --- Swarm: nb_bus handler（board 信封协议）—— 统一 handler 全员装配 ---
        // （BUG-20261118 看板讨论半残根治）：nb_bus 是同名单注册槽，此前
        // 按角色二选一（worker 上只装 wake.post），副作用 = worker 发帖后
        // 远端回帖 comment.post 被自己的 worker handler 打回 UNKNOWN_OP
        // ——发得出去收不回来。现改统一 handler + 路由表并集（见
        // board_bus::build_nb_bus_handler）：ns=board 同时认 wake.post
        // （worker 能力）与 comment.post / comment.list / sync /
        // claimable.list / claim（master 能力），ns=task / ns=approval 照
        // 留。全员装配不再按角色二选一；落库按 from_node 寻址发帖节点本
        // 地库——谁发帖谁收帖，无中心依赖。board_store 是全员 open 的（每
        // 个节点都有本地 board.db 作 dashboard 视图），缺席（库打不开等装
        // 配失败）时降级 worker-only 保唤醒通道 + loud warn。moderator 主
        // 持、档案停摆哨兵等主动任务维持角色判据（is_moderator_host），
        // 与讨论闭环无关。cluster 未启动时注册失败静默（register_rpc_handler
        // 要求 running——与 peer_chat 同款忽略策略），board.sync 兜底语义
        // 不受影响。board feature 裁剪形态不参与讨论。（dashboard 人工发
        // 言桥在下文 board_service 装配处接线。）
        #[cfg(all(feature = "board", feature = "cluster"))]
        {
            let is_moderator_host = matches!(
                cluster.role().as_str(),
                "coordinator" | "master" | "manager"
            );
            let inbox = Arc::new(crate::cluster::cluster_agent::DiscussionInbox::new());
            let worker_deps = crate::board::bus::WorkerBusDeps {
                self_node_id: cluster.node_id().to_string(),
                node_name: cluster.node_name(),
                node_role: cluster.role(),
                node_category: cluster.category(),
                inbox: inbox.clone(),
                wake_state: Arc::new(crate::board::bus::WorkerWakeState::load_or_create(
                    nemesis_path::board_wake_state_path(&home),
                )),
            };
            match board_store.as_ref() {
                Some(store) => {
                    // 统一 handler（master ∪ worker 路由表）。moderator 槽：
                    // 主持人只在 coordinator 节点装配——非 host 节点传一次
                    // 性空槽（共享槽会被 AgentLoopServiceAdapter 在所有节点
                    // 写 Some，传它会令 worker 也起主持人裁决，违反主动任
                    // 务角色判据）；run_moderator 对空槽诚实跳过。
                    let moderator_slot = if is_moderator_host {
                        board_moderator_loop.clone()
                    } else {
                        Arc::new(parking_lot::RwLock::new(None))
                    };
                    let deps = crate::board::bus::UnifiedBusDeps {
                        master: crate::board::bus::MasterBusDeps {
                            store: store.clone(),
                            quota: board_quota.clone(),
                            cluster: cluster.clone(),
                            moderator_loop: moderator_slot,
                            workspace: home.join("workspace"),
                            now_ms: Arc::new(|| chrono::Utc::now().timestamp_millis()),
                        },
                        worker: worker_deps.clone(),
                    };
                    match cluster.register_rpc_handler(
                        nemesis_cluster::envelope::NB_BUS_ACTION,
                        crate::board::bus::build_nb_bus_handler(deps),
                    ) {
                        Ok(()) => {
                            info!(
                                "[Gateway] Registered unified nb_bus handler (board union routing)"
                            )
                        }
                        Err(e) => warn!("[Gateway] nb_bus handler registration skipped: {}", e),
                    }
                    // 周期 board.sync 补拉全员装配：worker 补离线错过的讨论；
                    // coordinator 上无其他 coordinator 时单拍诚实跳过
                    // （worker_sync_once 防御性排除自己），无害。
                    crate::board::bus::spawn_worker_sync_loop(worker_deps, cluster.clone());
                }
                None => {
                    // board 库缺席：worker 能力兜底（唤醒通道仍可用），
                    // master 能力缺失 loud 可见。
                    warn!(
                        "[Gateway] board_store unavailable — nb_bus armed worker-only (master ops disabled)"
                    );
                    match cluster.register_rpc_handler(
                        nemesis_cluster::envelope::NB_BUS_ACTION,
                        crate::board::bus::build_worker_nb_bus_handler(worker_deps.clone()),
                    ) {
                        Ok(()) => {
                            info!("[Gateway] Registered worker nb_bus handler (board wake channel)")
                        }
                        Err(e) => {
                            warn!("[Gateway] worker nb_bus registration skipped: {}", e)
                        }
                    }
                    crate::board::bus::spawn_worker_sync_loop(worker_deps, cluster.clone());
                }
            }
            board_worker_inbox = Some(inbox);

            // BUG- C：档案停摆哨兵（60s 周期，主动任务维持角色判据）。
            // 交付评论后 15min 变更集仍未合并 → WARN + 单据警示评论
            // （实证双端「正常」死等 1.5h——停摆必须自己冒头）。
            if is_moderator_host && let Some(store) = board_store.as_ref() {
                let stall_store = store.clone();
                tokio::spawn(async move {
                    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(60));
                    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    loop {
                        // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                        // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                        if !terminal_loop_tick(terminal_cancel_token(), ticker.tick()).await {
                            break;
                        }
                        crate::board::dispatch::sweep_archive_stalls(
                            &stall_store,
                            crate::board::dispatch::ARCHIVE_STALL_WARN_SECS,
                            chrono::Utc::now().timestamp(),
                        );
                    }
                });
                info!("[Gateway] Board archive stall sentinel armed (interval=60s)");
            }
        }

        // --- Swarm 资产 RPC 兜底通路（提供方侧）---
        // asset.meta / asset.chunk：跨网段 HTTP 直连不可达时，消费方经集群
        // RPC 分块拉取（验证链与 web 下载端点同构——表白名单 + HMAC 验签）。
        // 每节点都注册（任何节点都是潜在提供方，worker 产物反走同一条路）；
        // 集群未启动时注册失败静默（与 peer_chat 同款忽略策略——RPC 通路
        // 是 HTTP 下载的兜底，缺它只降级不致残）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        {
            let deps = crate::board::asset_rpc::AssetRpcDeps {
                workspace: home.join("workspace"),
                board_store: board_store.clone(),
            };
            match cluster.register_rpc_handler(
                crate::board::asset_rpc::ACTION_ASSET_META,
                crate::board::asset_rpc::build_meta_handler(deps.clone()),
            ) {
                Ok(()) => info!("[Gateway] Registered asset.meta handler (RPC asset fallback)"),
                Err(e) => warn!("[Gateway] asset.meta handler registration skipped: {}", e),
            }
            match cluster.register_rpc_handler(
                crate::board::asset_rpc::ACTION_ASSET_CHUNK,
                crate::board::asset_rpc::build_chunk_handler(deps),
            ) {
                Ok(()) => info!("[Gateway] Registered asset.chunk handler (RPC asset fallback)"),
                Err(e) => warn!("[Gateway] asset.chunk handler registration skipped: {}", e),
            }
        }

        // --- -：agent 迁移 commit handler（B 端落地面，全员注册）---
        // 任何节点都是潜在迁移目标（与 asset RPC 同款「每节点都注册」纪律）。
        // 同步闭包（RpcHandlerFn）——B 端主体是文件 rename + vault import +
        // SQLite upsert，全 sync 友好；独立 TaskDb 连接（多连接 WAL 既定
        // 形态）。载荷缺 landing（transfer 未达）= 诚实 Err，A 端回滚。
        {
            let deps = crate::agents::migrate::MigrateCommitDeps {
                workspace: home.join("workspace"),
                self_node_id: cluster.node_id().to_string(),
            };
            match cluster.register_rpc_handler(
                crate::agents::migrate::ACTION_AGENT_MIGRATE_COMMIT,
                Box::new(move |payload| {
                    // BUG-20261118-172：sync RPC handler 跑在 server 的 tokio
                    // worker 上（rpc/server.rs dispatch_wire_request async 链
                    // 内直调，无 spawn_blocking 包裹），commit 主体是重阻塞
                    // sync IO（幂等清理 remove_dir_all_retry 的 thread::sleep
                    // 退避最坏 ~4.4s×3 + 文件 rename + SQLite upsert）。
                    // BUG-20261119-174：首版 thread::scope+spawn+join 形态
                    // 无效——worker 随即阻塞在 join() 上等待专用线程，阻塞
                    // 时长与直跑完全相同（join 是同步阻塞等待，不让出
                    // worker）。改 turn_wal.rs 同款守卫 block_in_place：多线
                    // 程 runtime 下让出 worker 调度权（任务转入阻塞集，其余
                    // 任务照常推进，阻塞只占本任务墙钟）；panic 直接传播
                    // （payload 不丢失）；无 runtime / 单线程 runtime（测试
                    // handle_request_sync 直调）= 直接执行（block_in_place
                    // 在 current-thread runtime 会 panic，必须守卫）。
                    match tokio::runtime::Handle::try_current() {
                        Ok(h)
                            if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread =>
                        {
                            tokio::task::block_in_place(|| {
                                crate::agents::migrate::handle_migrate_commit(&deps, payload)
                            })
                        }
                        _ => crate::agents::migrate::handle_migrate_commit(&deps, payload),
                    }
                }),
            ) {
                Ok(()) => {
                    info!(
                        "[Gateway] Registered agent_migrate_commit handler (agent migration landing)"
                    )
                }
                Err(e) => warn!(
                    "[Gateway] agent_migrate_commit handler registration skipped: {}",
                    e
                ),
            }
        }

        // --- 处置联动 pause/resume 通知 handler（批一，全员注册）---
        // 任何节点都是通知接收方（与 asset/migrate 同款「每节点都注册」纪
        // 律）：worker 收到 = 自己的暂停注册表进人；master 收到 = 派发闸/
        // claim 闸数据源更新 +（board_comment 旗标开）代挂看板评论。
        // security_response × compliance 双闸（批 0 编译裁剪）：cluster 闸
        // 由本文件装配上下文继承，此处补 security × compliance。
        #[cfg(all(feature = "security", feature = "compliance"))]
        {
            let pause_handler = crate::security::security_response::build_pause_handler(
                cluster.clone(),
                #[cfg(feature = "board")]
                board_store.clone(),
                common::config_path(&home),
            );
            let resume_handler =
                crate::security::security_response::build_resume_handler(cluster.clone());
            match cluster.register_rpc_handler(
                nemesis_cluster::cluster::ACTION_SECURITY_WORKER_PAUSE,
                pause_handler,
            ) {
                Ok(()) => {
                    info!("[Gateway] Registered security_worker_pause handler (#56 处置联动通知)")
                }
                Err(e) => warn!(
                    "[Gateway] security_worker_pause handler registration skipped: {}",
                    e
                ),
            }
            match cluster.register_rpc_handler(
                nemesis_cluster::cluster::ACTION_SECURITY_WORKER_RESUME,
                resume_handler,
            ) {
                Ok(()) => {
                    info!("[Gateway] Registered security_worker_resume handler (#56 处置联动通知)")
                }
                Err(e) => warn!(
                    "[Gateway] security_worker_resume handler registration skipped: {}",
                    e
                ),
            }
        }

        // --- peer_chat 真 handler 就绪（BUG-20261224-015 就绪闸回填）---
        // gated handler 已在 RPC 端口开放前抢占注册（见上文「peer_chat
        // 就绪闸」）；这里回填真身——窗口期保持的请求与本行之后到达的请求
        // 同由 PeerChatHandler 处理（提 `_rpc.from`、自动登记未知节点、入队
        // ClusterTaskList 异步处理）。OnceLock 单写：实例内只到本行一次。
        let _ = peer_chat_ready.set((handler_arc.clone(), cluster.clone()));
        info!("[Gateway] Registered PeerChatHandler (async LLM + callback) for peer_chat");

        // ---: 任务恢复 handler（query_task_result / confirm_task_delivery）---
        // gateway 装配不走 set_rpc_channel（该入口无人触发 →
        // register_peer_chat_handlers 不会执行），这里显式补注册，与
        // peer_chat/callback/task_cancel 并列。缺失时 A 侧
        // poll_stale_pending_tasks（120s 周期）永远收到 "no handler"，
        // B 重启丢结果后的 stale 恢复链路断裂（跨机 E2E 实测）。
        cluster.register_task_recovery_handlers();
        info!(
            "[Gateway] Registered task recovery handlers (query_task_result/confirm_task_delivery)"
        );

        // ---: task_cancel handler — per-task cancel ---
        // 取消指定 peer_chat 任务的执行：排队中的直接出队丢弃，运行中的经
        // running_tokens 广播取消（LLM 迭代间隙/工具派发前检查）。这是与
        // estop 正交的细粒度取消（estop 冻结全部 agent 活动，此处只停一个
        // 任务）；board issue.cancel 经此送达 worker。
        {
            let task_list_for_cancel = cluster_task_list.clone();
            let _ = cluster.register_rpc_handler(
                "task_cancel",
                Box::new(move |payload| {
                    let task_id = payload
                        .get("task_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if task_id.is_empty() {
                        return Err("missing field: task_id".to_string());
                    }
                    let outcome = task_list_for_cancel.cancel_task(task_id);
                    info!(
                        "[Gateway] task_cancel: task={} outcome={:?}",
                        task_id, outcome
                    );
                    Ok(serde_json::to_value(&outcome)
                        .unwrap_or_else(|_| serde_json::json!({"outcome": "error"})))
                }),
            );
            info!("[Gateway] Registered task_cancel handler (per-task cancel)");
        }

        // ---: 派发超时 sweep（board 派发无人回报的兜底）---
        // 派发超时部分受 per-tick 的 board.dispatch_timeout_secs 闸（=0 关闭）；
        // 扫描间隔 dispatch_sweep_interval_secs（下限 1s）。失败处置
        // （⛔ 评论 + 通知）在 sweep_dispatch_timeouts 内完成，赢
        // fail_dispatch_checked 竞态才动账。
        // ticker 无条件装配——自检/试玩取证恢复臂 + 重规划触发点④
        // 周期体检随本 ticker 常开，不随 dispatch_timeout_secs=0 短路
        // （恢复是正确性机制；触发点④ 移出该闸见 BUG-20261218-025
        // ——终态后无事件可挂，周期体检是其唯一触发面）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        {
            let sweep_cfg = cfg.board.clone().unwrap_or_default();
            // 批三（无人值守加固）：停车推送 hook 注册（发射面在
            // park_with_handoff 单一收口，config 门控在 notify.rs——本闭包
            // 只管投递：文本拼装 + bus 出站发布，走现成 ChannelManager
            // 派发面，不新建通道）。推送是增值通知：bus 无订阅者 /
            // publish 失败自带日志，不炸停车收口。
            let bus_for_notify = bus.clone();
            crate::board::review::set_park_notify_hook(Some(std::sync::Arc::new(
                move |notice: &crate::board::review::ParkNotice, channel: &str, chat_id: &str| {
                    let text = format!(
                        "🅿️ 看板任务 {} 已停车转人工（{}，建议：{}）\n原因：{}\n恢复：{}\n\n详情：Dashboard 看板该单评论与停车档案（board/handoffs/{}.json）",
                        notice.issue_number,
                        notice.stop_kind,
                        notice.suggested_action,
                        notice.hint,
                        notice.resume_entry,
                        notice.issue_number
                    );
                    bus_for_notify.publish_outbound(nemesis_types::channel::OutboundMessage::new(
                        channel, chat_id, &text,
                    ));
                    info!(
                        "[BoardReview] issue {}（{}）停车摘要已推送 {}({})",
                        notice.issue_id, notice.issue_number, channel, chat_id
                    );
                },
            )));
            let store_for_sweep = board_store.clone();
            let cluster_for_sweep = cluster.clone();
            let home_for_sweep = home.clone();
            // （机制加固）：清扫失败的 issue 回流验收
            // 决策链——评审依赖集在此快照（与派发写回回调同一构造）。
            // sweep 策略化后自治链共用同一依赖集
            // （estop/换节点加权/审计漏斗全走 BoardReviewDeps）。
            let sweep_moderator = board_moderator_loop.clone();
            let sweep_estop = estop.clone();
            let sweep_estop_parked = board_estop_parked.clone();
            let sweep_selfcheck = board_selfcheck_registry.clone();
            let sweep_playtest = board_playtest_registry.clone();
            // d：评审结论→交付账本闭环的审计插件槽（同回调侧
            // security_slot_for_cb 的惰性 get() 语义）。
            #[cfg(feature = "security")]
            let security_slot_for_sweep = ctx.outbound_dlp_slot.clone();
            let sweep_workspace = home.join("workspace");
            tokio::spawn(async move {
                // 上界钳制（BUG-20261116-001）：巨值配置穿透 Instant 算术界
                // panic / far_future 静默停摆防护——本 ticker 同时承载派发
                // 超时 sweep + selfcheck/playtest 恢复兜底，死了三条全停。
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(
                    crate::common::bounded_tick_interval_secs(
                        sweep_cfg.dispatch_sweep_interval_secs,
                        1,
                    ),
                ));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                // （裁决⑫）：mtime 缓存——config 文件未
                // 变化不重读，消除派发 sweep 每 20s tick 触发 load_config
                // 两条 INFO 刷屏；热生效语义保留（改文件 → mtime 变化
                // → 下个 tick 重新现读）。：缓存携带
                // autonomy + max_redispatch（同一次 load_config 取齐，
                // 三键同步热生效）。：再带 replan 开关 +
                // unknown 阻塞超时（触发点④ 周期体检的两个闸参数）。
                let mut sweep_cfg_cache: Option<(
                    std::time::SystemTime,
                    u64,
                    bool,
                    u32,
                    bool,
                    u64,
                )> = None;
                loop {
                    // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                    // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                    if !terminal_loop_tick(terminal_cancel_token(), ticker.tick()).await {
                        break;
                    }
                    let Some(store) = store_for_sweep.as_ref() else {
                        continue;
                    };
                    // 超时阈值/自治开关/重派预算每 tick 现读（
                    // 真机实证：config.set 改值后 sweep 仍用启动烘焙值
                    // 跑到底——与旗标类键「每次现读」语义对齐；timeout
                    // 0=关（运行期可关）；读取失败沿用启动值兜底不停摆，
                    // autonomy 回落 false（从严）。
                    let (
                        timeout_secs,
                        autonomous,
                        max_redispatch,
                        replan_enabled,
                        replan_unknown_timeout,
                    ) = {
                        let path = home_for_sweep.join("config.json");
                        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                        let cached = match (mtime.as_ref(), sweep_cfg_cache.as_ref()) {
                            (Some(t), Some((cached_t, v, a, m, re, ru))) if t == cached_t => {
                                Some((*v, *a, *m, *re, *ru))
                            }
                            _ => {
                                let parsed = nemesis_config::load_config(&path)
                                    .ok()
                                    .and_then(|c| c.board);
                                let v = parsed
                                    .as_ref()
                                    .map(|b| b.dispatch_timeout_secs)
                                    .unwrap_or(sweep_cfg.dispatch_timeout_secs);
                                let a = parsed.as_ref().map(|b| {
                                    b.autonomy == nemesis_config::BoardAutonomy::Autonomous
                                });
                                let m = parsed
                                    .as_ref()
                                    .map(|b| b.max_redispatch)
                                    .unwrap_or(sweep_cfg.max_redispatch);
                                let re = parsed.as_ref().map(|b| b.replan.enabled).unwrap_or(true);
                                let ru = parsed
                                    .as_ref()
                                    .map(|b| b.replan.unknown_block_timeout_secs)
                                    .unwrap_or(0);
                                let tuple = (v, a.unwrap_or(false), m, re, ru);
                                if let Some(t) = mtime {
                                    sweep_cfg_cache =
                                        Some((t, tuple.0, tuple.1, tuple.2, tuple.3, tuple.4));
                                }
                                Some(tuple)
                            }
                        };
                        cached.unwrap_or((
                            sweep_cfg.dispatch_timeout_secs,
                            false,
                            sweep_cfg.max_redispatch,
                            true,
                            0,
                        ))
                    };
                    // sweep 策略化——自治链（预算/冻结/换节点
                    // 重派）在 sweep 内闭环，返回列表只剩回落评审链的
                    // issue（assisted 全量 + 自治的无候选/重派失败臂）。
                    // 自检取证路由持久层兜底（臂 A
                    // 二段残留重放 + 臂 B 恢复轮询/超龄收口）——**在
                    // 超时闸之前**：恢复是正确性机制，不随 dispatch
                    // timeout=0（用户关超时 sweep）一起短路。
                    let sweep_deps = crate::board::review::BoardReviewDeps {
                        store: store.clone(),
                        workspace: sweep_workspace.clone(),
                        home: home_for_sweep.clone(),
                        moderator_loop: sweep_moderator.clone(),
                        cluster: cluster_for_sweep.clone(),
                        identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(
                            cluster_for_sweep.clone(),
                        )),
                        estop: sweep_estop.clone(),
                        estop_parked: sweep_estop_parked.clone(),
                        selfcheck: sweep_selfcheck.clone(),
                        playtest: sweep_playtest.clone(),
                        #[cfg(feature = "security")]
                        security_slot: Some(security_slot_for_sweep.clone()),
                    };
                    // 自检取证路由持久层兜底（臂 A
                    // 二段残留重放 + 臂 B 恢复轮询/超龄收口）。
                    crate::board::review::sweep_selfcheck_pending(&sweep_deps).await;
                    // /：试玩取证路由兜底（臂 A 定案残留重放 + 臂 B
                    // 恢复轮询/超龄收口；estop 冻结在函数内自闸）。
                    crate::board::review::sweep_playtest_pending(&sweep_deps).await;
                    // 触发点④：子树全终态但 FINISH 谓词被未
                    // 裁决 unknown 阻塞超时 → 起草重规划建议（周期体检
                    // 兜底——终态后无事件可挂，唯一触发面；0=关）。
                    // BUG-20261218-025：不随 dispatch_timeout_secs=0 短路
                    // ——自有双闸（replan.enabled + unknown_block_timeout_secs
                    // >0），与 selfcheck/playtest 兜底臂同理（恢复是正确性
                    // 机制，丢失草稿靠本 sweep 周期重扫回收）。
                    if replan_enabled && replan_unknown_timeout > 0 {
                        for replan_issue_id in crate::board::replan::sweep_unknown_block_candidates(
                            &sweep_deps,
                            replan_unknown_timeout,
                        ) {
                            crate::board::replan::spawn_replan_draft(
                                sweep_deps.clone(),
                                replan_issue_id,
                                "unknown_block_timeout",
                            );
                        }
                    }
                    // 派发超时 sweep：0=用户显式关（selfcheck/playtest/
                    // 重规划触发点④ 兜底臂不受此闸——见上注）。
                    if timeout_secs == 0 {
                        continue;
                    }
                    for review_issue_id in sweep_dispatch_timeouts(
                        &sweep_deps,
                        timeout_secs,
                        autonomous,
                        max_redispatch,
                    ) {
                        // 恢复统一入口（批 3）：回落评审链经单一守卫链
                        // （estop 停车/状态让位在入口收敛，漏斗内守卫保留
                        // 作纵深防御）。
                        crate::board::review::request_resume(
                            &sweep_deps,
                            crate::board::review::ResumeRequest::Issue {
                                issue_id: review_issue_id,
                            },
                        );
                    }
                }
            });
            info!(
                "[Gateway] Board dispatch sweep armed (timeout={}s, interval={}s)",
                sweep_cfg.dispatch_timeout_secs,
                crate::common::bounded_tick_interval_secs(
                    sweep_cfg.dispatch_sweep_interval_secs,
                    1
                )
            );
        }

        // --- F-（真机）：停车场周期兜底 sweep ticker ---
        // 停车场 sweep 此前只有边沿触发（announce 回调 / 派发落定重估波）。
        // 真机实证：announce 单向不可达（跨子网 UDP/防火墙不对称；探针
        // 走 RPC 让节点照常 Online——高度迷惑）+ 稳态在线（无 Offline→Online
        // 翻转）+ 无派发落定时，停车场**永不重估**——停车单/reopen 单无限期
        // 滞留且零反馈（实证：reopen 后 10+ 分钟零动静）。补 30s 周期
        // ticker：候选空时近零成本（一条 SQL）；estop 挂起不派发；
        // notify_park=true 让首次停车落 ⏸ 评论 + 父单 blocked 显形（去重
        // 防刷屏）；三路触发源由 PARK_SWEEP_LOCK 串行防双派。ticker 首拍
        // 立即执行——gateway 重启后存量停车单即时获得一次重估。
        #[cfg(all(feature = "board", feature = "cluster"))]
        {
            let park_sweep_store = board_store.clone();
            let park_sweep_cluster = cluster.clone();
            let park_sweep_estop = estop.clone();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                    // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                    if !terminal_loop_tick(terminal_cancel_token(), ticker.tick()).await {
                        break;
                    }
                    if park_sweep_estop.is_engaged() {
                        continue;
                    }
                    let Some(store) = park_sweep_store.as_ref() else {
                        continue;
                    };
                    let actor = nemesis_board::Actor::system("board");
                    let (cands, dispatched, failed) =
                        nemesis_web::handlers::board::sweep_parked_dispatches_notify(
                            store,
                            &park_sweep_cluster,
                            &actor,
                            true,
                        );
                    if cands > 0 {
                        info!(
                            "[Gateway] 停车场周期重估：候选 {cands} 派出 {dispatched} 失败 {failed}"
                        );
                    }
                }
            });
            info!("[Gateway] Board park sweep ticker armed (interval=30s)");
        }

        // --- 人工触点超时 sweep ticker（看板人工触点体系 P1）---
        // 触点挂卡后的三拍兜底（提醒/默认收口/checkpoint 硬顶）全在
        // sweep_touchpoint_timeouts_with_config 内闭环（estop 短路也在内
        // ——release 后按绝对 deadline 判定，停机不白等）。ticker 只管
        // 节拍与 config 热读：30s 固定间隔 + mtime 缓存（同派发 sweep
        // 模式——config 未变不重读，改文件下个 tick 热生效）；候选空时
        // 近零成本（一条 pending 列表 SQL）。无人值守默认态下这是流程
        // 不卡死的唯一保险丝——无条件装配（挂卡面不受
        // dispatch_timeout_secs=0 影响，那是派发族的闸）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        {
            let tp_store = board_store.clone();
            let tp_home = home.clone();
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(30));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                // mtime 缓存（BoardAttendanceConfig Clone；startup 兜底 =
                // 全默认，与 touchpoints::live_attendance_config 同语义）。
                let mut att_cache: Option<(
                    std::time::SystemTime,
                    nemesis_config::BoardAttendanceConfig,
                )> = None;
                loop {
                    // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                    // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                    if !terminal_loop_tick(terminal_cancel_token(), ticker.tick()).await {
                        break;
                    }
                    let Some(store) = tp_store.as_ref() else {
                        continue;
                    };
                    let att = {
                        let path = tp_home.join("config.json");
                        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
                        match (mtime, att_cache.take()) {
                            (Some(t), Some((cached_t, cfg))) if t == cached_t => {
                                att_cache = Some((t, cfg.clone()));
                                cfg
                            }
                            _ => {
                                let parsed = nemesis_config::load_config(&path)
                                    .ok()
                                    .and_then(|c| c.board)
                                    .map(|b| b.attendance)
                                    .unwrap_or_default();
                                if let Some(t) = mtime {
                                    att_cache = Some((t, parsed.clone()));
                                }
                                parsed
                            }
                        }
                    };
                    use nemesis_web::handlers::board::touchpoints as tp_mod;
                    let stats = tp_mod::sweep_touchpoint_timeouts_with_config(
                        &att,
                        store,
                        tp_mod::now_ms(),
                    );
                    if stats != tp_mod::TouchpointSweepStats::default() {
                        info!(
                            "[Gateway] 触点 sweep：检查 {} 提醒 {} 默认收口 {} checkpoint 等待 {} 熔断通报 {}",
                            stats.checked,
                            stats.reminded,
                            stats.defaulted,
                            stats.parked,
                            stats.cap_noticed
                        );
                    }
                }
            });
            info!("[Gateway] Touchpoint sweep ticker armed (interval=30s)");
        }

        // --- Now that Cluster is Arc-wrapped, wire up the real callback handler ---
        // Routes callbacks to the correct destination:
        // 1. If the callback matches a ClusterAgent child task (nested cluster_rpc),
        //    inject it back into the ClusterAgent's work queue.
        // 2. Otherwise, publish to bus as cluster_continuation for the main AgentLoop.
        // 3. Update TaskManager task status (for dashboard-initiated peer_chat).
        {
            let bus_for_cb = bus.clone();
            let task_list_for_cb = cluster_task_list.clone();
            let work_queue_for_cb = cluster_work_queue.clone();
            let cluster_for_cb = cluster.clone();
            // 二期 token 回传：worker 回传的 usage 记入 master 用量账本
            //（session_key=cluster_rpc:{worker}/{task_id}， token 预算闸
            // 按派发行精确聚合）。未装配 DataStore = 记账静默跳过。
            let ds_for_usage_cb = data_store.clone();
            // A 端 deliveries 台账（生产 `Cluster::with_workspace`
            // 路径 Some；`Cluster::new` 测试路径 None = 记账静默跳过）。
            let task_db_for_cb = cluster.task_db();
            // 审计（security 形态）：安全插件槽此刻还空着（
            // init_agent 之后才 set）——只 clone Arc 槽位，回调执行时惰性
            // get()，插件装配前到达的交付只记账不审计（诚实降级）。
            #[cfg(feature = "security")]
            let security_slot_for_cb = ctx.outbound_dlp_slot.clone();
            // 派发写回：board 派发的 task_id 命中 issue_dispatch →
            // 写回看板。board feature 未编译时占位（拦截整体被 cfg 掉）。
            #[cfg(feature = "board")]
            let board_store_for_cb = board_store.clone();
            // 交付线程超限汇报落资产需要 workspace 根（层 2 HTTP 资产目录）。
            #[cfg(all(feature = "board", feature = "cluster"))]
            let workspace_for_cb = home.join("workspace");
            // Swarm 验收 agent 读 config.json 旗标需要 home 根。
            #[cfg(all(feature = "board", feature = "cluster"))]
            let home_for_cb = home.clone();
            // 评审用主 loop 桥槽——闭包外再 clone 一份（原 Arc 稍后
            // set(agent_loop) 还要用）。
            #[cfg(all(feature = "board", feature = "cluster"))]
            let moderator_loop_for_cb = board_moderator_loop.clone();
            // /：estop 保险丝随评审依赖集进回调闭包（冻结停车用）。
            #[cfg(all(feature = "board", feature = "cluster"))]
            let estop_for_cb = estop.clone();
            #[cfg(all(feature = "board", feature = "cluster"))]
            let estop_parked_for_cb = board_estop_parked.clone();
            // /：取证路由表随回调闭包（selfcheck 命中判定）。
            #[cfg(all(feature = "board", feature = "cluster"))]
            let selfcheck_for_cb = board_selfcheck_registry.clone();
            // /：试玩取证路由表随回调闭包（playtest 命中判定）。
            #[cfg(all(feature = "board", feature = "cluster"))]
            let playtest_for_cb = board_playtest_registry.clone();
            #[cfg(not(feature = "board"))]
            #[allow(unused_variables)]
            let board_store_for_cb: Option<()> = None;
            // 恢复交付回调的依赖集——在回调闭包 move 走原值之前克隆
            // （同一批依赖，两份闭包各自持有 Arc）。
            #[cfg(all(feature = "board", feature = "cluster"))]
            let delivery_store = board_store_for_cb.clone();
            #[cfg(all(feature = "board", feature = "cluster"))]
            let delivery_workspace = workspace_for_cb.clone();
            #[cfg(all(feature = "board", feature = "cluster"))]
            let delivery_home = home_for_cb.clone();
            #[cfg(all(feature = "board", feature = "cluster"))]
            let delivery_moderator = moderator_loop_for_cb.clone();
            #[cfg(all(feature = "board", feature = "cluster"))]
            let delivery_cluster = cluster_for_cb.clone();
            #[cfg(all(feature = "board", feature = "cluster"))]
            let delivery_estop = estop_for_cb.clone();
            #[cfg(all(feature = "board", feature = "cluster"))]
            let delivery_estop_parked = estop_parked_for_cb.clone();
            #[cfg(all(feature = "board", feature = "cluster"))]
            let delivery_selfcheck = selfcheck_for_cb.clone();
            #[cfg(all(feature = "board", feature = "cluster"))]
            let delivery_playtest = playtest_for_cb.clone();
            // d：交付账本闭环的审计插件槽（同族惰性 get() 语义）。
            #[cfg(all(feature = "board", feature = "cluster", feature = "security"))]
            let delivery_security_slot = security_slot_for_cb.clone();
            let _ = cluster.register_rpc_handler("peer_chat_callback", Box::new(move |payload| {
                let task_id = payload
                    .get("task_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let status = payload
                    .get("status")
                    .and_then(|v| v.as_str())
                    .unwrap_or("success");
                let response = payload
                    .get("response")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                // （真机日志分析）：worker 的 error 回调把错误
                // 文本放在 `error` 字段、`response` 为空（send_callback 的
                // 契约），此前本 handler 从不提取 error 字段——所有路由拿到
                // 空串，错误详情全丢。合并文本：error 非空用 error，否则
                // response（success 回调二者等价）。
                let error_field = payload
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let fail_text: &str = if response.is_empty() {
                    error_field
                } else {
                    response
                };
                // worker 身份走传输层：RPC server 派发前注入 `_rpc.from`
                //（server.rs enhancePayload 同款），payload 本体没有
                // source_node 字段—— 真机实证空段。优先 _rpc.from，
                // 显式字段保留为前向兼容 fallback。
                let source_node = payload
                    .get("_rpc")
                    .and_then(|m| m.get("from"))
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        payload
                            .get("source_node")
                            .and_then(|v| v.as_str())
                    })
                    .unwrap_or("");
                // 二期：usage 可选字段（serde 兼容——旧 worker 无此字段
                // 不炸；只认 object 形态）。
                let usage = payload.get("usage").filter(|v| v.is_object());
                record_cluster_usage(
                    ds_for_usage_cb.as_ref(),
                    source_node,
                    task_id,
                    usage,
                );
                // worker 交付分支证据（可选字段，serde 兼容——
                // 旧 worker 无此字段不炸；只认 object 形态）→ deliveries
                // 台账入账（幂等键 `{task_id}:branch`，恢复轮询重复回调
                // = 幂等静默）。Ok(false) 不重复记账，Err warn 不阻断路由。
                let delivery = payload.get("delivery").filter(|v| v.is_object());
                #[cfg(feature = "security")]
                super::record_branch_delivery_audited(
                    task_db_for_cb.as_ref(),
                    security_slot_for_cb.get().and_then(|p| p.as_ref()),
                    source_node,
                    task_id,
                    delivery,
                );
                #[cfg(not(feature = "security"))]
                super::record_branch_delivery(
                    task_db_for_cb.as_ref(),
                    source_node,
                    task_id,
                    delivery,
                );
                // P2A：结构化失败分类（可选字段，旧
                // worker 无此字段不炸；只认字符串形态）。随写回落到 ⛔
                // 失败评论，验收重派决策据此避免同 worker 同模型盲重派。
                #[cfg_attr(not(all(feature = "board", feature = "cluster")), allow(unused_variables))]
                let fail_class = payload
                    .get("fail_class")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");

                info!("[Gateway] peer_chat_callback received: task_id={}, status={}, from={}", task_id, status, source_node);

                // / 自检取证拦截（先于一切路由）：命中 SelfcheckRegistry
                // 的 task_id 是取证任务（不写 issue_dispatch——Route 0 的
                // 写回不适用；不进 Route 2 续行 bus——无续行快照只会告警），
                // 路由到二段验收。TaskManager 收口（Route 3）照常——取证
                // 任务也是 submit_peer_chat 登记的，不收口留 ghost pending。
                #[cfg(all(feature = "board", feature = "cluster"))]
                let selfcheck_issue_id = if task_id.is_empty() {
                    None
                } else {
                    selfcheck_for_cb.take(task_id)
                };
                #[cfg(any(not(feature = "board"), not(feature = "cluster")))]
                let _selfcheck_issue_id: Option<i64> = None;
                #[cfg(all(feature = "board", feature = "cluster"))]
                if let Some(sc_issue_id) = selfcheck_issue_id {
                    info!(
                        "[Gateway] peer_chat_callback selfcheck branch: task_id={}, issue={}",
                        task_id, sc_issue_id
                    );
                    // 路由落地持久行——status/取证内容
                    // 烧入 selfcheck_pending（二段完成前 gateway 崩溃由
                    // sweep 臂 A 重放；重复回调不覆盖已烧入证据）。
                    if let Some(sc_store) = board_store_for_cb.as_ref()
                        && let Err(e) = sc_store.mark_selfcheck_routed(task_id, status, fail_text)
                    {
                        warn!("[Gateway] selfcheck 路由落地失败（task {task_id}）：{e}");
                    }
                    crate::board::review::spawn_selfcheck_second_stage(
                        crate::board::review::BoardReviewDeps {
                            store: board_store_for_cb.clone().expect(
                                "selfcheck armed implies store present",
                            ),
                            workspace: workspace_for_cb.clone(),
                            home: home_for_cb.clone(),
                            moderator_loop: moderator_loop_for_cb.clone(),
                            cluster: cluster_for_cb.clone(),
                            identity: std::sync::Arc::new(
                                crate::board::review::ClusterNodeIdentity(cluster_for_cb.clone()),
                            ),
                            estop: estop_for_cb.clone(),
                            estop_parked: estop_parked_for_cb.clone(),
                            selfcheck: selfcheck_for_cb.clone(),
                            playtest: playtest_for_cb.clone(),
                            #[cfg(feature = "security")]
                            security_slot: Some(security_slot_for_cb.clone()),
                        },
                        sc_issue_id,
                        status.to_string(),
                        fail_text.to_string(),
                        Some(task_id.to_string()),
                    );
                    // TaskManager 状态收口（同 Route 3 语义）。
                    let result_value = serde_json::json!({
                        "status": status,
                        "response": response,
                        "source_node": source_node,
                    });
                    if status == "error" {
                        cluster_for_cb.fail_task(task_id, fail_text);
                    } else {
                        cluster_for_cb.complete_task(task_id, result_value);
                    }
                    return Ok(serde_json::json!({"status": "received", "task_id": task_id}));
                }

                // /: 试玩取证拦截（先于一切路由，镜像 selfcheck）：命中
                // PlaytestRegistry 的 task_id 是试玩取证任务，路由落地
                // playtest_pending 后 spawn 机器闸定案（挂卡/重派/熔断
                // 全在定案链内）。TaskManager 收口照常——试玩任务也是
                // submit_peer_chat 登记的，不收口留 ghost pending。
                #[cfg(all(feature = "board", feature = "cluster"))]
                let playtest_issue_id = if task_id.is_empty() {
                    None
                } else {
                    playtest_for_cb.take(task_id)
                };
                #[cfg(any(not(feature = "board"), not(feature = "cluster")))]
                let _playtest_issue_id: Option<i64> = None;
                #[cfg(all(feature = "board", feature = "cluster"))]
                if let Some(pt_issue_id) = playtest_issue_id {
                    info!(
                        "[Gateway] peer_chat_callback playtest branch: task_id={}, issue={}",
                        task_id, pt_issue_id
                    );
                    // 路由落地持久行——status/取证内容烧入 playtest_pending
                    //（定案完成前 gateway 崩溃由 sweep 臂 A 重放；重复回调
                    // 不覆盖已烧入证据）。
                    if let Some(pt_store) = board_store_for_cb.as_ref()
                        && let Err(e) = pt_store.mark_playtest_routed(task_id, status, fail_text)
                    {
                        warn!("[Gateway] 试玩路由落地失败（task {task_id}）：{e}");
                    }
                    crate::board::review::spawn_prototype_verdict(
                        crate::board::review::BoardReviewDeps {
                            store: board_store_for_cb.clone().expect(
                                "playtest armed implies store present",
                            ),
                            workspace: workspace_for_cb.clone(),
                            home: home_for_cb.clone(),
                            moderator_loop: moderator_loop_for_cb.clone(),
                            cluster: cluster_for_cb.clone(),
                            identity: std::sync::Arc::new(
                                crate::board::review::ClusterNodeIdentity(cluster_for_cb.clone()),
                            ),
                            estop: estop_for_cb.clone(),
                            estop_parked: estop_parked_for_cb.clone(),
                            selfcheck: selfcheck_for_cb.clone(),
                            playtest: playtest_for_cb.clone(),
                            #[cfg(feature = "security")]
                            security_slot: Some(security_slot_for_cb.clone()),
                        },
                        pt_issue_id,
                        status.to_string(),
                        fail_text.to_string(),
                        Some(task_id.to_string()),
                    );
                    // TaskManager 状态收口（同 Route 3 语义）。
                    let result_value = serde_json::json!({
                        "status": status,
                        "response": response,
                        "source_node": source_node,
                    });
                    if status == "error" {
                        cluster_for_cb.fail_task(task_id, fail_text);
                    } else {
                        cluster_for_cb.complete_task(task_id, result_value);
                    }
                    return Ok(serde_json::json!({"status": "received", "task_id": task_id}));
                }

                // Route 0: Board 派发写回——命中 issue_dispatch 的
                // task_id 直接写回看板（结果评论 + 状态推进），且跳过 Route 2
                // 的 agent 续行（board 派发无续行快照）；TaskManager 状态更新
                // （Route 3）照常，board 派发也登记了本地 task。
                // Swarm：推进到 in_review 的写回携带评审触发目标，下方
                // spawn 验收 agent。
                // a ④：worker 回声的派发代际号（可选字段，旧 B 端
                // 无此键 = None = 写回闸放行，向后兼容）。
                #[cfg(all(feature = "board", feature = "cluster"))]
                let board_writeback = write_back_board_dispatch(
                    &board_store_for_cb,
                    &workspace_for_cb,
                    task_id,
                    status,
                    fail_text,
                    fail_class,
                    payload
                        .get("dispatch_generation")
                        .and_then(|v| v.as_i64()),
                );
                #[cfg(all(feature = "board", feature = "cluster"))]
                let is_board_task = board_writeback.is_board_task;
                #[cfg(any(not(feature = "board"), not(feature = "cluster")))]
                let is_board_task = false;

                // Swarm 批作业：in_review 自动验收（三态处置 + FAIL 重派
                // 保险丝）。依赖集在此快照——moderator 桥槽/board store/
                // cluster 均为 Arc，评审任务运行时再解引用。
                #[cfg(all(feature = "board", feature = "cluster"))]
                if let Some(review_issue_id) = board_writeback.issue_for_review {
                    crate::board::review::spawn_board_review(
                        crate::board::review::BoardReviewDeps {
                            store: board_store_for_cb.clone().expect(
                                "board writeback armed implies store present",
                            ),
                            workspace: workspace_for_cb.clone(),
                            home: home_for_cb.clone(),
                            moderator_loop: moderator_loop_for_cb.clone(),
                            cluster: cluster_for_cb.clone(),
                            identity: std::sync::Arc::new(
                                crate::board::review::ClusterNodeIdentity(cluster_for_cb.clone()),
                            ),
                            estop: estop_for_cb.clone(),
                            estop_parked: estop_parked_for_cb.clone(),
                            selfcheck: selfcheck_for_cb.clone(),
                            playtest: playtest_for_cb.clone(),
                            #[cfg(feature = "security")]
                            security_slot: Some(security_slot_for_cb.clone()),
                        },
                        review_issue_id,
                    );
                }

                // R-9 互斥释放波（T-sched-1 实机缺口）：board 派发
                // 落定（done/failed 写回）后重估停车场——touch 互斥延后单的
                // 「下一触发波」此前只有节点事件（上线/刷新），稳态集群中冲突
                // 派发落定后延后单会永久滞留 backlog（实证）。复用
                // sweep_parked_dispatches 单一重估波：候选=planner 来源或暂缓
                // 标记。EST-05（横扫修正）：此前注释谎称「estop/
                // 预算闸都在 dispatch_subissue_auto 内重跑」——实际 estop 闸
                // 现已下沉到 dispatch_issue_core（EST-01/02），准入/touch 互斥
                // 闸也在其内；**预算闸只在评审侧判定点**（board_review
                // budget_breach），不经本链路。新增触发源按此真实边界补闸。
                #[cfg(all(feature = "board", feature = "cluster"))]
                if board_writeback.settled && !estop_for_cb.is_engaged() {
                    let sweep_store = board_store_for_cb.clone();
                    let sweep_cluster = cluster_for_cb.clone();
                    let sweep_task = task_id.to_string();
                    tokio::spawn(async move {
                        if let Some(store) = sweep_store.as_ref() {
                            let actor = nemesis_board::Actor::system("board");
                            let (cands, dispatched, failed) =
                                nemesis_web::handlers::board::sweep_parked_dispatches(
                                    store,
                                    &sweep_cluster,
                                    &actor,
                                );
                            if dispatched > 0 || failed > 0 {
                                info!(
                                    "[Gateway] 派发落定重估波：候选 {cands} 派出 {dispatched} 失败 {failed}（task {sweep_task} 落定触发）"
                                );
                            }
                        }
                    });
                }

                // Route 1: Check if this callback belongs to a ClusterAgent child task.
                // When the ClusterAgent's LLM generates a nested cluster_rpc, the child
                // task's callback must be routed back to the ClusterAgent work queue,
                // not to the main AgentLoop's continuation system.
                if !task_id.is_empty()
                    && let Some(parent_task_id) = task_list_for_cb.find_by_child_task_id(task_id) {
                        info!(
                            "[Gateway] Callback for child task {} matched ClusterAgent parent task {}, injecting result",
                            task_id, parent_task_id
                        );
                        // error 回调的文本在 error 字段——注入合并文本，
                        // 父任务 LLM 才能看到真实失败原因。
                        if let Err(e) = task_list_for_cb.inject_callback(&parent_task_id, fail_text)
                        {
                            error!(
                                "[Gateway] inject_callback disk persist failed for parent task {}: {}",
                                parent_task_id, e
                            );
                        }
                        if let Err(e) = work_queue_for_cb.submit(parent_task_id) {
                            warn!("[Gateway] Failed to submit resumed task to work queue: {}", e);
                        }
                        return Ok(serde_json::json!({"status": "received", "task_id": task_id}));
                    }

                // Route 2: Main AgentLoop continuation — publish to bus.
                // （board 派发任务跳过：无续行快照，进 bus 只会告警。）
                if !task_id.is_empty() && !is_board_task {
                    // 集群续行归属：回调 source 是节点 ID——
                    // 徽章要人读名字，注册表在线时换名；查不到（对端已逐出/
                    // 老恢复快照）回退原 ID（诚实显示）。恢复发布点在
                    // nemesis-cluster 内无注册表句柄，保持 ID 直传。
                    let source_display = cluster_for_cb
                        .get_peer(source_node)
                        .map(|p| p.base.name)
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| source_node.to_string());

                    // 续行回灌（Continuation class，msg_class 单轨
                    // 2026-11-21）：构造器烤死 channel="system" + class；
                    // sender 保持 `cluster_continuation:{task_id}` 前缀形态
                    // （闸顶续行臂按前缀提取 task_id 路由——契约见构造器
                    // doc）。status/source_node/error 章随行（续行 tool
                    // 结果组装消费）。
                    let inbound =
                        nemesis_types::channel::InboundMessage::continuation(
                            format!(
                                "{}{}",
                                nemesis_types::constants::CLUSTER_CONTINUATION_PREFIX,
                                task_id
                            ),
                            String::new(),
                            fail_text.to_string(),
                        )
                        .with_metadata("status", status)
                        .with_metadata("source_node", source_display)
                        // content 与 metadata.error 都用合并文本——B 端 error
                        // 回调的 response 为空，续行 tool 结果须携带真实错误。
                        .with_metadata("error", fail_text);
                    bus_for_cb.publish_inbound(inbound);
                    info!("[Gateway] Published cluster_continuation for task_id={}", task_id);
                }

                // Route 3: Update TaskManager task status (for dashboard-initiated peer_chat).
                if !task_id.is_empty() {
                    let result_value = serde_json::json!({
                        "status": status,
                        "response": response,
                        "source_node": source_node,
                    });
                    if status == "error" {
                        cluster_for_cb.fail_task(task_id, fail_text);
                    } else {
                        cluster_for_cb.complete_task(task_id, result_value);
                    }
                }

                Ok(serde_json::json!({"status": "received", "task_id": task_id}))
            }));

            // 恢复交付回调——恢复轮询（poll_stale_pending_tasks）
            // 查回 worker 结果后、confirm 删 worker 副本前触发。路由判断留在
            // 本闭包（cluster 不依赖 board）：
            // - issue_dispatch 反查命中 → write_back_board_dispatch 看板写回
            //   （终结派发 + 结果评论 + 状态推进），并补 spawn 评审（对齐
            //   peer_chat_callback Route 0 的完整链路，否则恢复回来的单会
            //   卡 in_review 无人验收）；settled（真实终结）才算交付成功。
            // - 未命中（chat 任务）→ 交付 = 恢复腿已 publish bus 续行帧，恒
            //   true。返回 false 时 cluster 跳过 confirm，worker 副本留 TTL
            //   兜底（宁留勿丢）。
            // fail_class 对齐 peer_chat_callback 语义：恢复腿查询结果不携带
            // 该字段，传空串（⛔ 评论降级为无分类文案）。代际回声同理缺席
            //（查询结果 payload 不透传）→ None = 写回闸放行（a ④
            // 向后兼容臂；存量行恢复写回不受影响）。
            #[cfg(all(feature = "board", feature = "cluster"))]
            {
                cluster.set_on_recovered_delivery(Arc::new(
                    move |task_id: &str, status: &str, response: &str, error: Option<&str>| {
                        // error 非空 = result_status=error——合并文本语义对齐
                        // peer_chat_callback 的 fail_text（error 优先，否则
                        // 用 response）。
                        let text = match error {
                            Some(e) if !e.is_empty() => e,
                            _ => response,
                        };
                        let outcome = write_back_board_dispatch(
                            &delivery_store,
                            &delivery_workspace,
                            task_id,
                            status,
                            text,
                            "",
                            None,
                        );
                        if !outcome.is_board_task {
                            return true; // chat 任务：交付 = 已发 bus 续行
                        }
                        // 对齐 Route 0：推进到 in_review 的写回补 spawn 验收
                        // agent（spawn_board_review 自带 tokio::spawn；恢复
                        // 腿运行在 tokio 上下文——恢复循环 spawn，可直接调）。
                        if let Some(review_issue_id) = outcome.issue_for_review {
                            crate::board::review::spawn_board_review(
                                crate::board::review::BoardReviewDeps {
                                    store: delivery_store
                                        .clone()
                                        .expect("board writeback armed implies store present"),
                                    workspace: delivery_workspace.clone(),
                                    home: delivery_home.clone(),
                                    moderator_loop: delivery_moderator.clone(),
                                    cluster: delivery_cluster.clone(),
                                    identity: std::sync::Arc::new(
                                        crate::board::review::ClusterNodeIdentity(
                                            delivery_cluster.clone(),
                                        ),
                                    ),
                                    estop: delivery_estop.clone(),
                                    estop_parked: delivery_estop_parked.clone(),
                                    selfcheck: delivery_selfcheck.clone(),
                                    playtest: delivery_playtest.clone(),
                                    #[cfg(feature = "security")]
                                    security_slot: Some(delivery_security_slot.clone()),
                                },
                                review_issue_id,
                            );
                        }
                        outcome.settled
                    },
                ));
            }
        }

        // --- Inject MessageBus into Cluster for continuation flow ---
        // Cluster.handle_task_complete() publishes cluster_continuation messages
        // on the bus, which AgentLoop intercepts to resume from snapshots.
        {
            let bus_adapter = Arc::new(BusToClusterAdapter { bus: bus.clone() });
            cluster.set_message_bus(bus_adapter);
            info!("[Gateway] Cluster: message bus injected for continuation flow");
        }

        // --- Network components: only start when cluster is fully enabled ---
        if cluster_should_start {
            // Wire Forge-Cluster bridge
            #[cfg(feature = "forge")]
            {
                if let Some(ref forge_arc) = forge_for_web {
                    let cluster_bridge = ClusterForgeBridgeAdapter::new(node_id.clone());
                    forge_arc.set_bridge(Arc::new(cluster_bridge));
                    info!("[Gateway] Forge-Cluster bridge wired (node_id={})", node_id);
                }
            }

            // Start UDP Discovery Service (managed by Cluster)
            cluster.start_discovery(cluster.clone());
            info!(
                "[Gateway] UDP discovery started on port {}",
                cluster_app_cfg.port
            );

            // RPC server was already created and set above before start().
            // RPC client was already created by Cluster::start().

            // Create cluster_rpc config + RPC call function for SharedResources.
            // The factory function will create the ClusterRpcTool and register it.
            let rpc_cfg = nemesis_agent::ClusterRpcConfig {
                local_node_id: node_id.clone(),
                timeout_secs: 3600,
                local_rpc_port: cluster_app_cfg.rpc_port,
            };

            // Wire the RPC call function to use cluster.call_with_context_async
            let cluster_weak_for_rpc = Arc::downgrade(&cluster);
            // 占位续行快照需要 workspace 根（ContinuationStore 单一
            // 真相源路径解析在其内部）。
            let home_for_rpc = home.clone();
            let call_fn = std::sync::Arc::new(
                move |target: &str, action: &str, payload: serde_json::Value| {
                    // 每次调用克隆——async move 块按值捕获，避免把环境里的
                    // 变量移出导致闭包退化为 FnOnce（call_fn 是共享 Arc）。
                    let home_for_rpc = home_for_rpc.clone();
                    let c = match cluster_weak_for_rpc.upgrade() {
                        Some(arc) => arc,
                        None => {
                            return Box::pin(async move {
                                Err("Cluster已关闭，RPC调用不可用".to_string())
                            })
                                as std::pin::Pin<
                                    Box<
                                        dyn std::future::Future<
                                                Output = Result<serde_json::Value, String>,
                                            > + Send,
                                    >,
                                >;
                        }
                    };
                    let t = target.to_string();
                    let a = action.to_string();
                    Box::pin(async move {
                        // a：A 端预生成 task_id——chat 派发
                        // 此前 task_id 由 B 端 ACK 生成，「ACK 已收、正式续行
                        // 快照未落盘」窗口崩溃即无声丢失。预生成后随 payload
                        // 下发（B 端 peer_chat_handler 原样采用外来 id），A 端
                        // 从发起时刻起持有同一凭据。board 路径不走本闭包
                        // （自带登记），按 action 过滤。
                        let mut payload = payload;
                        let pre_task_id = if a == "peer_chat" {
                            match payload.get("task_id").and_then(|v| v.as_str()) {
                                Some(s) if !s.is_empty() => None, // 调用方自带
                                _ => {
                                    let id = format!("chat-{}", uuid::Uuid::new_v4());
                                    if let Some(obj) = payload.as_object_mut() {
                                        obj.insert(
                                            "task_id".to_string(),
                                            serde_json::Value::String(id.clone()),
                                        );
                                    }
                                    Some(id)
                                }
                            }
                        } else {
                            None
                        };

                        // b：派发前落占位续行快照——崩溃后重建（扫
                        // rpc_cache 登记 Pending）+ 恢复轮询至少能诚实收口；
                        // peer_id 随行（恢复时才知道 poll 该问谁）。正式快照
                        // （AgentLoop 存续行快照，同 task_id）会覆盖它。
                        if let Some(ref task_id) = pre_task_id {
                            let ws = home_for_rpc.join("workspace");
                            let store = nemesis_agent::ContinuationStore::new(&ws);
                            let placeholder = nemesis_agent::ContinuationSnapshot {
                                task_id: task_id.clone(),
                                messages: "[]".to_string(),
                                tool_call_id: String::new(),
                                channel: String::new(),
                                chat_id: String::new(),
                                session_key: String::new(),
                                peer_id: t.clone(),
                                image_refs: Vec::new(),
                                image_refs_by_user_turn: Vec::new(),
                                created_at: chrono::Local::now().to_rfc3339(),
                                final_persisted: false,
                            };
                            if let Err(e) = store.save(&placeholder) {
                                tracing::warn!(
                                    task_id = %task_id,
                                    error = %e,
                                    "[Gateway] CD5 占位续行快照写入失败（恢复凭据缺失，不影响派发）"
                                );
                            }
                        }

                        let rpc_result = c
                            .call_with_context_async(
                                &t,
                                &a,
                                payload,
                                std::time::Duration::from_secs(3600),
                            )
                            .await
                            .map_err(|e| e.to_string());

                        let bytes = match rpc_result {
                            Ok(b) => b,
                            Err(e) => {
                                // 确定未送达（对端离线 fast-fail）→ 清理
                                // 占位快照（任务在 B 端不存在，凭据无意义）。
                                // 其余失败（超时等）保留——B 端可能已接单执行，
                                // 凭据留给重启后的恢复轮询查询（宁留勿丢）。
                                if let Some(ref task_id) = pre_task_id {
                                    if e.contains("peer is offline") {
                                        let ws = home_for_rpc.join("workspace");
                                        nemesis_agent::ContinuationStore::new(&ws).delete(task_id);
                                    } else {
                                        tracing::warn!(
                                            task_id = %task_id,
                                            error = %e,
                                            "[Gateway] CD5 chat 派发失败（非离线形态），占位快照保留供恢复轮询查询"
                                        );
                                    }
                                }
                                return Err(e);
                            }
                        };

                        let ack: serde_json::Value = serde_json::from_slice(&bytes)
                            .map_err(|e| format!("Failed to parse RPC response: {}", e))?;

                        // ACK accepted → 登记 TaskManager
                        // Pending——恢复轮询从此接管查询（worker 死亡/分区后
                        // 安全网诚实收尾，对话不再永久悬挂）。重复登记由
                        // submit 同 id Err 幂等闸吸收。B 端明确拒绝（非
                        // accepted）→ 清理占位快照（任务不存在）。
                        if a == "peer_chat" {
                            let accepted =
                                ack.get("status").and_then(|v| v.as_str()) == Some("accepted");
                            let ack_task_id =
                                ack.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
                            if accepted && !ack_task_id.is_empty() {
                                let task = nemesis_types::cluster::Task {
                                    id: ack_task_id.to_string(),
                                    status: nemesis_types::cluster::TaskStatus::Pending,
                                    action: "peer_chat".to_string(),
                                    peer_id: t.clone(),
                                    payload: serde_json::json!({}),
                                    result: None,
                                    original_channel: String::new(),
                                    original_chat_id: String::new(),
                                    created_at: chrono::Local::now().to_rfc3339(),
                                    completed_at: None,
                                };
                                if let Err(e) = c.task_manager().submit(task) {
                                    tracing::debug!(
                                        task_id = %ack_task_id,
                                        error = %e,
                                        "[Gateway] chat 派发登记 TaskManager 跳过（同 id 已登记）"
                                    );
                                } else {
                                    tracing::info!(
                                        task_id = %ack_task_id,
                                        peer = %t,
                                        "[Gateway] chat 派发已登记 TaskManager Pending（CD1 恢复接管）"
                                    );
                                }
                            } else if !accepted && let Some(ref task_id) = pre_task_id {
                                let ws = home_for_rpc.join("workspace");
                                nemesis_agent::ContinuationStore::new(&ws).delete(task_id);
                            }
                        }

                        Ok(ack)
                    })
                        as std::pin::Pin<
                            Box<
                                dyn std::future::Future<Output = Result<serde_json::Value, String>>
                                    + Send,
                            >,
                        >
                },
            );

            // Store for SharedResources (factory function will register the tool).
            cluster_rpc_call_fn = Some(call_fn);
            cluster_rpc_config = Some(rpc_cfg);

            // cluster_rpc tool registration is now handled by the factory function.
            // The rpc_call_fn is stored here for SharedResources consumption.
            info!(
                "[Gateway] cluster_rpc tool created (node: {}, peers loaded from peers.toml)",
                node_name
            );

            // Build peers_fn: closure that returns online peers with capabilities
            // from the Cluster registry, EXCLUDING the local node. Used by
            // ClusterRpcTool's dynamic tool description so the LLM never sees
            // itself as a valid cluster_rpc target (prevents self-invocation loops).
            {
                let cluster_weak_for_peers = Arc::downgrade(&cluster);
                cluster_peers_fn = Some(Arc::new(move || match cluster_weak_for_peers.upgrade() {
                    Some(c) => c
                        .get_online_peers_excluding_self()
                        .into_iter()
                        .map(|p| (p.base.id, p.base.name, p.capabilities))
                        .collect(),
                    None => Vec::new(),
                }));
            }

            // 负载感知路由（最小版）：target="auto" 的选择器闭包。cluster 停机
            // 后 upgrade 失败 → None，工具侧诚实报「无可用节点」，不猜不降级。
            {
                let cluster_weak_for_auto = Arc::downgrade(&cluster);
                cluster_auto_target_fn = Some(Arc::new(move || {
                    cluster_weak_for_auto
                        .upgrade()
                        .and_then(|c| c.pick_auto_route_target())
                }));
            }
        } else {
            info!(
                "[Gateway] Cluster initialized (inactive) — start via Dashboard or enable in config"
            );
        }

        // ContinuationManager injection into agent_loop is now handled by the factory function.

        // Save references for ClusterServiceAdapter creation (after SharedResources is built).
        // The adapter will be created later in the code where SharedResources is available.
        // For now, save the cluster-related Arc refs needed.
        cluster_adapter_refs = Some((
            cluster.clone(),
            cluster_task_list.clone(),
            cluster_work_queue.clone(),
            persister.clone(),
        ));
    }

    Ok(ClusterWiring {
        cluster_rpc_call_fn,
        cluster_rpc_config,
        cluster_peers_fn,
        cluster_auto_target_fn,
        #[cfg(feature = "cluster")]
        cluster_adapter_refs,
        #[cfg(feature = "cluster")]
        cluster_should_start,
        #[cfg(feature = "cluster")]
        bridge_cluster_slot,
        #[cfg(feature = "cluster")]
        board_worker_inbox,
        #[cfg(all(feature = "board", feature = "cluster"))]
        board_estop_parked,
        #[cfg(all(feature = "board", feature = "cluster"))]
        board_selfcheck_registry,
        #[cfg(all(feature = "board", feature = "cluster"))]
        board_playtest_registry,
        #[cfg(all(feature = "board", feature = "cluster"))]
        transfer_outbox: transfer_outbox_for_wiring,
    })
}

#[cfg(all(test, feature = "cluster"))]
mod peer_chat_ready_tests {
    use super::{
        PEER_CHAT_READY_POLL, PEER_CHAT_READY_WAIT, peer_chat_wait_ready, register_peer_chat_gated,
    };
    use nemesis_cluster::rpc::server::{RpcServer, RpcServerConfig};
    use serde_json::json;
    use std::sync::{Arc, OnceLock};
    use std::time::{Duration, Instant};

    /// 就绪后到达：零等待直取真身（budget=0 也成立）。
    #[test]
    fn ready_slot_returns_immediately() {
        let slot: OnceLock<u32> = OnceLock::new();
        let _ = slot.set(42);
        let got = peer_chat_wait_ready(&slot, Duration::ZERO).expect("ready slot must resolve");
        assert_eq!(got, 42);
    }

    /// 未就绪 + 零预算：拒绝（Err）而不是放行——fail-closed 契约本体。
    #[test]
    fn empty_slot_is_rejected_not_acked() {
        let slot: OnceLock<u32> = OnceLock::new();
        let start = Instant::now();
        let err = peer_chat_wait_ready(&slot, Duration::ZERO)
            .expect_err("empty slot with zero budget must be Err");
        assert!(err.contains("not ready"), "unexpected error text: {err}");
        // 只探一次：不得落入轮询睡眠。
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    /// T47 竞态本体：请求在装配间隙到达 → 保持到真 handler 就绪 → 交真身。
    #[test]
    fn request_during_gap_is_held_until_ready() {
        let slot: Arc<OnceLock<u32>> = Arc::new(OnceLock::new());
        let filler = Arc::clone(&slot);
        let fill_after = Duration::from_millis(40);
        std::thread::spawn(move || {
            std::thread::sleep(fill_after);
            let _ = filler.set(7);
        });
        let start = Instant::now();
        let got = peer_chat_wait_ready(&slot, Duration::from_secs(10))
            .expect("slot must be filled by the filler thread");
        let waited = start.elapsed();
        assert_eq!(got, 7);
        // 保持时长 ≥ 填充延迟 − 一个轮询步长的调度松弛（Windows 计时器
        // 粒度 ~15ms）：证明请求确实被保持，而不是提前放行/拒绝。
        let slack = PEER_CHAT_READY_POLL + Duration::from_millis(15);
        assert!(
            waited + slack >= fill_after,
            "request was not held until ready: waited {waited:?}"
        );
    }

    /// 永不就绪：预算耗尽 → Err（不无限等，不假放行）。
    #[test]
    fn budget_expiry_rejects_when_never_ready() {
        let slot: OnceLock<u32> = OnceLock::new();
        let budget = Duration::from_millis(60);
        let start = Instant::now();
        let err = peer_chat_wait_ready(&slot, budget)
            .expect_err("never-ready slot must exhaust budget with Err");
        assert!(err.contains("not ready"), "unexpected error text: {err}");
        let waited = start.elapsed();
        assert!(waited >= budget, "gave up before budget: {waited:?}");
        assert!(
            waited < Duration::from_secs(5),
            "overslept budget: {waited:?}"
        );
    }

    /// T47 竞态回归锁（经真 RpcServer handler 表，与生产同一注册形态）：
    /// gated handler 覆盖默认桩后，装配间隙到达的 peer_chat 被保持，真身
    /// 就绪后拿到**真身应答**——而不是默认桩的假 ACK `accepted`。
    #[test]
    fn request_in_gap_is_held_then_served_by_real_handler() {
        let server = Arc::new(RpcServer::new(RpcServerConfig::default()));
        let slot: Arc<OnceLock<&'static str>> = Arc::new(OnceLock::new());
        register_peer_chat_gated(
            |action, handler| {
                server.register_handler(action, handler);
                Ok(())
            },
            &slot,
            Duration::from_secs(30),
            |real, _payload| Ok(json!({ "status": real })),
        )
        .expect("gated handler registration must succeed");

        let srv = Arc::clone(&server);
        let request = std::thread::spawn(move || {
            srv.handle_request_sync("peer_chat", json!({ "task_id": "gap-1" }))
        });
        // 间隙内：请求必须仍被保持（未被默认桩假 ACK、未被拒绝）。
        std::thread::sleep(Duration::from_millis(60));
        assert!(
            !request.is_finished(),
            "peer_chat in assembly gap must be held, not answered"
        );

        // 真身就绪 = 装配尾段回填槽。
        let _ = slot.set("real");
        let resp = request
            .join()
            .expect("request thread")
            .expect("real handler must answer once ready");
        assert_eq!(resp["status"], "real");
    }

    /// 装配始终没走完：超时回 Err（error 帧），不是默认桩的 `accepted`。
    #[test]
    fn request_when_never_ready_is_rejected_not_fake_acked() {
        let server = RpcServer::new(RpcServerConfig::default());
        let slot: Arc<OnceLock<&'static str>> = Arc::new(OnceLock::new());
        register_peer_chat_gated(
            |action, handler| {
                server.register_handler(action, handler);
                Ok(())
            },
            &slot,
            Duration::from_millis(50),
            |real, _payload| Ok(json!({ "status": real })),
        )
        .expect("gated handler registration must succeed");
        let err = server
            .handle_request_sync("peer_chat", json!({ "task_id": "never" }))
            .expect_err("never-ready gate must reject with Err (no fake ACK)");
        assert!(err.contains("not ready"), "unexpected error text: {err}");
    }

    /// 生产预算漂移锁：必须显著小于 board 派发侧 RPC 超时 30s
    /// （`nemesis-web` handlers/board/cluster_backend.rs `dispatch` 内联
    /// `Duration::from_secs(30)`）——否则超时兜底晚于对端超时，
    /// fail-closed 退化为悬等。
    #[test]
    fn production_wait_stays_under_dispatch_rpc_timeout() {
        assert!(PEER_CHAT_READY_WAIT < Duration::from_secs(30));
        assert!(PEER_CHAT_READY_WAIT > Duration::from_secs(5));
    }
}
