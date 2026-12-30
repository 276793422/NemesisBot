// ---------------------------------------------------------------------------
// PB-5 Agent→Web 注入族（计划）：Swarm 主持人桥填装 + 集群能力
// 注入 + ClusterServiceAdapter 构建（refs 四元组 take）+ AgentLoopService
// Adapter + 项目常驻 loop + WebServer set_* 注入链（bus/过滤链/模型信息/
// streaming/agent 服务/estop/LSP/事件接收器/cron/看板/数据存储/内存/forge/
// cluster/workflow/密钥）整体迁入 `init_post_agent`。原文自 run() 逐字迁入，
// 仅三处机械改写：fn 体包裹、ctx/agent/cluster 依赖项影子重绑、末尾
// PostAgentWiring 构造。
//
// 签名取 `(ctx, &mut web_server, web_bind_host, web_port, AgentWiring,
// ClusterWiring)`：web_server 以 &mut 入参（run() 侧 &mut 绑定传递，起
// 继续持有）；web_bind_host/web_port 按值（Step 9 注入日志单点消费，run()
// 侧保 clone）；agent/cluster 按值——agent_event_rx move 进 set_agent_
// event_rx、cluster 的 refs 四元组 take + worker inbox take 均原地耗尽，
// 两 struct 消费后消亡（run() 侧影子已先行 delete）。
//
// 相应 run() 侧演进（头注记）：cluster_should_start/
// board_worker_inbox/board_estop_parked/board_selfcheck_registry/
// cluster_adapter_refs 影子与 cluster_adapter None 前向声明删除（消费
// 全在本函数内）；agent_event_rx 影子删除（唯一消费
// set_agent_event_rx 在本函数内）；shared_resources/agent_loop/
// initial_tool_count/security_plugin/bridge_cluster_slot 影子留守（下游
// Step 15–23 消费）。
//
// PostAgentWiring 字段 = 实测逃逸本函数的完整集合（四项）：agent_adapter
// （tray 启停/心跳 handler/Step 14 start，无门）、projects_manager（Step
// 23 stop_all，无门）、cluster_adapter（PB-7 局域 IP/heal/tray/停机 take，
// @cluster）、cluster_arc_ref（PB-7 board_role/资产签发 node_id，
// @cluster）。
// ---------------------------------------------------------------------------

use nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX;
use std::sync::Arc;

use anyhow::Result;
use tracing::{error, info, warn};

use super::shutdown::{terminal_cancel_token, terminal_loop_tick};

use super::{AgentWiring, ClusterWiring, GatewayCtx};
use crate::adapters;

/// roster 条目 `state` 判定（纯函数，单测钉死）。常驻执行体存活
/// → `running`；否则回记录生命周期态（active/provisioning/failed）。
/// 词汇表契约见 `nemesis_cluster::types::AgentAnnouncement::state`。
/// 唯一生产消费者在 cluster 装配块内；tests 直引，故 allow 不迁 cfg。
#[cfg_attr(not(feature = "cluster"), allow(dead_code))]
pub(crate) fn roster_state(
    alive_ids: &std::collections::HashSet<String>,
    agent_id: &str,
    record_status: &str,
) -> String {
    if alive_ids.contains(agent_id) {
        "running".to_string()
    } else {
        record_status.to_string()
    }
}

/// board 编排权威判定（三分支纯函数，单测直测）：board 钩子家族
///（合并/评审触发/审计/父单+项目收口/总结/dossier/双重触发）装配与触发的
/// 统一权威闸。`fleet_context` 按调用相位取**不同信号**（BUG-20261207-027
/// 双信号合同）：
/// - 钩子**注册闸**（boot 一次性，含启动重放 sweep）→ 启动意图快照
///   （config.json cluster.enabled——cluster 服务 bind 是启动期事实）；
/// - **钩子闭包 per-call**（[`board_hook_is_authority`]）→ `Cluster::
///   is_running()` **运行态活值**——运行期托盘/仪表盘 start/stop 改变
///   fleet 成员资格，启动快照会漂移（快照 standalone + 运行期入队 =
///   worker 双写权威 board.db）。
///
/// 三分支语义（对任一信号一致）：
/// - 非 fleet 语境（false）→ 本机即权威 → true；
/// - fleet 语境 + 权威角色（coordinator/master/manager）→ true；
/// - fleet 语境 + role=worker → **false**（fleet worker 本地 board.db 仅
///   dashboard 视图；误放行 = 真集群 worker 双写权威 board.db——本分支是
///   安全闸，改动必须过单测）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) fn board_orchestration_authority(fleet_context: bool, role: &str) -> bool {
    !fleet_context || matches!(role, "coordinator" | "master" | "manager")
}

/// board 钩子闭包 per-call 权威判定（BUG-20261207-027）：fleet 语境读
/// `Cluster::is_running()` **活值**（运行期托盘/仪表盘 start/stop 即时
/// 改变成员资格），角色现读。五个钩子闭包（父单收口/项目收口/总结/双重
/// 触发）统一走本单一入口——禁止闭包捕获启动期 `cluster_enabled` 快照
/// 做运行期裁决（快照 standalone + 运行期入队 = fleet worker 双写）。
#[cfg(all(feature = "board", feature = "cluster"))]
pub(crate) fn board_hook_is_authority(cluster: &nemesis_cluster::cluster::Cluster) -> bool {
    board_orchestration_authority(cluster.is_running(), cluster.role().as_str())
}

/// 会话键 → web 通道出站路由键映射（事件/循环/审批续执行注入器共用，
/// 纯函数，单测钉死）。
///
/// 入站 `chat_id` 必须是通道原生形态 `web:<session-id>`：AgentLoop 的
/// 最终回复**原样回显**入站 (channel, chat_id)（`loop/bus.rs` send_reply），
/// WebChannel 只认 `web:<session-id>`（`nemesis-channels/src/web.rs`）。
/// 回灌 session_key 本身（`agent:main:session:<uuid>`）会让每条注入回合
/// 的回复在通道派发面被拒（invalid chat ID format）——回复只落 chat log、
/// Dashboard 在线客户端收不到实时推送（真实系统 UAT 实录：69 条派发
/// 失败与 delivered_messages 一一对应）。
///
/// 非 `agent:main:session:` 形态 = 目标通道不明（IM 通道会话等），
/// 诚实原样保留：行为与修复前一致，不在注入面猜测通道。
#[cfg_attr(
    not(any(feature = "events", feature = "loop", feature = "security")),
    allow(dead_code)
)]
pub(crate) fn web_chat_id_from_session_key(session_key: &str) -> String {
    match session_key.strip_prefix(WEB_SESSION_KEY_PREFIX) {
        Some(sid) => format!("web:{sid}"),
        None => session_key.to_string(),
    }
}

/// 注入面出站 `chat_id` 解析（单一真相源，三注入器共用）：**ConvRouter
/// 活页绑定优先**——web 入站在册 `session_key → web:<ws_conn_id>` 映射
/// （`process_messages_with_router` 每条 chat.send 都 `bind`），据此解析
/// 才能把回复实时推到「正开着该会话」的标签页（SessionManager 按 WS
/// 连接 id 键控，会话 uuid 不是连接 id，直接喂 `web:<uuid>` 只会命中
/// 死会话软失败）；与 cron Opt2 实时推送消费**同一张绑定表**。
///
/// 无绑定（标签页没开过/已重连）回落 [`web_chat_id_from_session_key`]：
/// `web:<会话id>` 形态合法，派发面死会话软失败（一次性 WARN + Ok），
/// 正文照落 chat log、历史加载即恢复——与 cron 无绑定臂同一降级语义。
#[cfg_attr(
    not(any(feature = "events", feature = "loop", feature = "security")),
    allow(dead_code)
)]
pub(crate) fn resolve_inject_chat_id(
    session_key: &str,
    conv_router: &nemesis_web::SharedConvRouter,
) -> String {
    conv_router
        .target(session_key)
        .unwrap_or_else(|| web_chat_id_from_session_key(session_key))
}

/// 系统通告入站消息构造器（2026-11-21 幻影通告根治——单一真相源）：
/// 所有**信息类**系统注入（events 事件唤醒 / durable loop 唤醒 / 审批续行
/// 回灌）必须经本函数发布——metadata 盖
/// `system_notice` 章，AgentLoop busy 闸据此 stash 原文（轮边界合并注入）
/// 而非排队→回执→软拒→物化 user 行+幻影 LLM 轮（未盖章 = 按用户消息
/// 语义准入 = 幻影通告复发；闸门侧不变量注释见
/// nemesis-agent loop/admission.rs busy 通告分支）。
///
/// **指令类系统注入刻意不盖章**（turn WAL 续轮 / hook prompt / goals 轮
/// 注入 / cron tick——它们必须开真轮跑 LLM，busy 时照旧排队）。新注入点
/// 归类判据：只带来「已发生的事实」→ 本函数盖章；要求模型「接下来做事」
/// → 裸构造不盖章。
#[allow(dead_code)] // 裁剪组合下部分调用点缺席（events/loop/security 各自 cfg 门）
pub(crate) fn system_notice_inbound(
    kind: nemesis_types::channel::NoticeKind,
    channel: &str,
    chat_id: &str,
    session_key: &str,
    content: String,
) -> nemesis_types::channel::InboundMessage {
    nemesis_types::channel::InboundMessage::notice(kind, channel, chat_id, session_key, content)
}

/// PB-5 产物 struct。
pub(crate) struct PostAgentWiring {
    /// Tray 启停 + 心跳 handler + Step 14 start（无门）。
    pub agent_adapter: Arc<adapters::AgentLoopServiceAdapter>,
    /// Step 23 停机 stop_all（无门）。
    pub projects_manager: Arc<crate::projects::manager::ProjectLoopManager>,
    /// PB-7 real_port 局域 IP / heal spawn / tray 菜单 / 停机 take（@cluster）。
    #[cfg(feature = "cluster")]
    pub cluster_adapter: Option<Arc<crate::cluster::cluster_service::ClusterServiceAdapter>>,
    /// PB-7 board_role 解析 / 资产签发 node_id（@cluster）。
    #[cfg(feature = "cluster")]
    pub cluster_arc_ref: Option<std::sync::Arc<nemesis_cluster::cluster::Cluster>>,
}

/// Step 9c–10 注入族（计划）。
#[cfg_attr(not(feature = "cluster"), allow(unused_mut, unused_variables))]
pub(crate) async fn init_post_agent(
    ctx: &GatewayCtx,
    web_server: &mut nemesis_web::server::WebServer,
    web_bind_host: String,
    web_port: i64,
    agent: AgentWiring,
    mut cluster: ClusterWiring,
) -> Result<PostAgentWiring> {
    // ctx 影子重绑（同款）：门控取各名字在本函数内的实际消费门。
    let home = ctx.home.clone();
    let cfg = ctx.cfg.clone();
    let bus = ctx.bus.clone();
    let model_name = ctx.model_name.clone();
    let resolution = ctx.resolution.clone();
    let cron_service = ctx.cron_service.clone();
    let conv_router = ctx.conv_router.clone();
    let data_store = ctx.data_store.clone();
    #[cfg(feature = "board")]
    let board_store = ctx.board_store.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_moderator_loop = ctx.board_moderator_loop.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_asset_url_slot = ctx.board_asset_url_slot.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_quota = ctx.board_quota.clone();
    #[cfg(feature = "memory")]
    let memory_manager_for_web = ctx.memory_manager_for_web.clone();
    #[cfg(feature = "forge")]
    let forge_for_web = ctx.forge_for_web.clone();
    #[cfg(feature = "workflow")]
    let workflow_engine = ctx.workflow_engine.clone();
    #[cfg(feature = "workflow")]
    let chat_secret_store = ctx.chat_secret_store.clone();
    // agent wiring 影子：五项按值拆包（参数按值消费）；initial_tool_count
    // 唯一消费在 @cluster 能力注入块，影子随门收放。
    let shared_resources = agent.shared_resources;
    let agent_loop = agent.agent_loop;
    let agent_event_rx = agent.agent_event_rx;
    #[cfg(feature = "cluster")]
    let initial_tool_count = agent.initial_tool_count;
    // cluster wiring 影子：refs 克隆为本地 mut（take 耗尽的是克隆——四元组
    // 皆 Arc 家族，克隆廉价且与原体共享对象，语义等价于原文耗尽原体；owned
    // 本地令原文 `ref` 模式逐字可用——借用形态会撞隐式借用模式中的显式
    // ref 错误）；worker inbox 以 &mut 借改（take 耗尽），should_start 复制，
    // board 评审两件克隆（hook_deps 构造消费）。
    #[cfg(feature = "cluster")]
    let mut cluster_adapter_refs = cluster.cluster_adapter_refs.clone();
    #[cfg(feature = "cluster")]
    let board_worker_inbox = &mut cluster.board_worker_inbox;
    #[cfg(feature = "cluster")]
    let cluster_should_start = cluster.cluster_should_start;
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_estop_parked = cluster.board_estop_parked.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_selfcheck_registry = cluster.board_selfcheck_registry.clone();
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_playtest_registry = cluster.board_playtest_registry.clone();
    // BUG-20261114-019：发件箱 Arc 进 adapter（terminal 停机链收口推送
    // 循环的唯一样携带面；spawn 点句柄已丢弃，此前全进程无终止通路）。
    // 三分臂声明：wiring 字段随 board+cluster 门。
    // cluster-on（board 有无皆可）：类型 nemesis_cluster::outbox 恒可用
    // （依赖随 cluster feature 门）；board-off 时槽恒 None——wiring 在
    // 下方消费块随 board+cluster 门。
    // cluster-off：消费块（cfg cluster）整体缺席，槽位仅保位；此处命名
    // nemesis_cluster 会在裁剪矩阵 cluster-off 组合下 E0433，故占位类型
    // 退 Option<()>（2026-11-15 云端 ET minimal-iot 实录）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    let transfer_outbox = cluster.transfer_outbox.clone();
    #[cfg(all(feature = "cluster", not(feature = "board")))]
    let transfer_outbox: Option<std::sync::Arc<nemesis_cluster::outbox::TransferOutbox>> = None;
    #[cfg(not(feature = "cluster"))]
    #[allow(unused_variables)] // cluster-off：消费块缺席，槽位无读者
    let transfer_outbox: Option<()> = None;
    // Cluster adapter — manages dynamic start/stop of all cluster components.
    // 注记：None 前向声明随迁入本函数——赋值在下方 ClusterService
    // Adapter 构建（四元组消费点）。
    #[cfg(feature = "cluster")]
    let mut cluster_adapter: Option<
        Arc<crate::cluster::cluster_service::ClusterServiceAdapter>,
    > = None;

    // --- Swarm: 主持人裁决桥（nb_bus 注册早于 agent_loop 构建）---
    // 槽填装由 AgentLoopServiceAdapter 唯一承担（start 写 Some / stop 写
    // None）——装配期槽 None = 停机窗口的诚实态；评审链/工具运行期读槽
    // 解析当前 loop（BUG-20261108-012：此前此处 OnceLock set 一次静态
    // 绑定初始 loop，agent stop→start 后打死旧实例）。

    // --- 全自动流转：父单收口验收钩子注册 ---
    // sync_parent_status 子单全 done 路径 → 本钩子（读 auto_close_parent
    // 旗标 + 权威角色闸）→ spawn_parent_review。旗标每次现读：config
    // 热改即时生效，与 load_board_flags 同语义。worker 节点本地 board.db
    // 是 dashboard 视图，非权威——角色闸保持与 write_back 触发链同级；
    // standalone（cluster.enabled=false，无 fleet）board 权威必然是本机，
    // 不受角色闸约束（修复1）。
    //
    // doom 总监裁决装配 stash（2026-12-10 批2）：BoardReviewDeps 只在
    // 下方权威闸块内构造（block-local），而 agent_adapter 在块外构造——
    // 桥构造需要这份数据穿出闸块。Option stash + 闸内赋值 = 与评审链
    // 精确同权威（standalone 放行 / enabled+角色闸 / worker 不装）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    let mut doom_director_assembly: Option<
        std::sync::Arc<crate::board::review::BoardReviewDeps>,
    > = None;
    #[cfg(all(feature = "board", feature = "cluster"))]
    {
        // 修复1（四场景真机发现#3）：standalone 判定进权威闸。此前
        // cluster_ok 只看角色——enabled=false 的单机网关 Cluster 对象仍在
        // 场（adapter refs=Some）、身份缺省 role=worker → 全钩子家族
        // （合并/评审触发/审计/父单+项目收口/总结/dossier/重触发）不装配，
        // 升级停车无重入、项目自动收口与 dossier 不可用。三分支：
        // enabled=false → standalone 权威（本机即权威，ok）；enabled=true
        // + 角色合格 → ok；enabled=true + role=worker → false + warn
        //（fleet worker 视图保护保留）。enabled 与 agent_factory 集群 gc
        // 闸（BUG-95）同款判定（config.json cluster.enabled）；按启动装配
        // 读一次——boot 一次性 sweep（estop resume watcher/启动重放/重试
        // 合并）与钩子**装配资格**是启动期事实，快照正确（BUG-20261207-027
        // 双信号合同：注册闸=启动意图快照；运行期裁决走钩子闭包内
        // board_hook_is_authority 读 is_running 活值，闭包不再捕获本快照）。
        let cluster_enabled = nemesis_config::load_config(&home.join("config.json"))
            .map(|c| c.cluster.as_ref().is_some_and(|cc| cc.enabled))
            .unwrap_or(false);
        // 三分支纯函数（board_orchestration_authority，单测直测）：
        // standalone 放行 / enabled + 角色闸。
        let cluster_ok = cluster_adapter_refs
            .as_ref()
            .map(|(c, _, _, _)| board_orchestration_authority(cluster_enabled, c.role().as_str()))
            .unwrap_or(false);
        // 装配缺失可观测（真机实证：coordinator 误配 role=worker
        // 时本链静默不装配，档案管线派发完成后合并/评审/父单+项目收口全死、
        // 单据卡 in_progress 无任何决策动作。worker 角色闸是有意设计，但装配
        // 缺失必须响亮——修复1后 !cluster_ok 只剩 enabled=true 且角色不符
        // 一种形态（standalone 已放行不进此臂），warn 文案语义随之精确）。
        if !cluster_ok && let Some((c, _, _, _)) = cluster_adapter_refs.as_ref() {
            warn!(
                "[Gateway] Board 合并/评审/收口钩子不装配：节点角色非 coordinator（role={}；worker 本地 board.db 仅 dashboard 视图）——档案管线合并+验收链不会运行",
                c.role().as_str()
            );
        }
        // 无人值守配置自检（BUG 2026-12-03）：考勤开着无人值守但自动放行闸
        // 关 = worker/评审会话遇 High/Critical 操作逐张弹审批卡、300s 超时
        // 自动拒绝 × N——无人值守窗内任务全军覆没的实锤配置态。启动一次性
        // warn 指路（读失败 = 诚实缺省态不炸）。
        if let Ok(cfg) = crate::board::review::load_board_flags(&home)
            && !cfg.attendance.unattended_auto_approve
            && cfg.attendance.normalized_mode() == Ok(nemesis_config::AttendanceMode::Unattended)
        {
            warn!(
                "[Gateway] board.attendance.mode=unattended 但 unattended_auto_approve=false：无人值守派发的 worker/评审会话不会自动挂会话级放行，High/Critical 操作将逐张弹审批卡并因无人应答超时拒绝——如需全自动请置 board.attendance.unattended_auto_approve=true"
            );
        }
        if cluster_ok
            && let (Some(store), Some((cluster, _, _, _))) =
                (board_store.clone(), cluster_adapter_refs.as_ref())
        {
            let deps = crate::board::review::BoardReviewDeps {
                store,
                // （机制加固）：锚点根单一权威定义——经
                // workspace_dir() 解析（显式覆盖跟随，canonical 回退），
                // 禁止从 home 手拼（部署形态漂移 → 九锚点全 os error 2 假红）。
                workspace: shared_resources.workspace_dir(),
                home: home.clone(),
                moderator_loop: board_moderator_loop.clone(),
                cluster: cluster.clone(),
                identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(
                    cluster.clone(),
                )),
                estop: shared_resources.estop.clone(),
                estop_parked: board_estop_parked.clone(),
                selfcheck: board_selfcheck_registry.clone(),
                playtest: board_playtest_registry.clone(),
                // d：评审结论→交付账本闭环的审计插件槽。
                #[cfg(feature = "security")]
                security_slot: Some(ctx.outbound_dlp_slot.clone()),
            };
            let hook_deps = std::sync::Arc::new(deps);
            // doom 总监裁决桥（2026-12-10 批2）同权威复用：桥是依赖的
            // 只读消费者（store/home/moderator_loop/estop），不 move 本体
            // ——hook_deps 本体照旧 move 进父单收口钩子闭包。
            doom_director_assembly = Some(hook_deps.clone());
            // 启动重放（BUG-2 根修）用快照——hook_deps 本体随后 move 进
            // 父单收口钩子闭包。
            let replay_sweep_deps = hook_deps.clone();
            // /：estop 释放 watcher——把冻结停车的评审逐条复评恢复。
            crate::board::review::spawn_estop_resume_watcher((*hook_deps).clone());
            // B1.5 钩子槽收编：合并依赖注入（原 install_merge_deps/MERGE_DEPS
            // OnceLock）换形为四钩子挂载——合并触发/评审触发/审计漏斗/落定
            // 下行，全部经 writeback.rs 静态槽回调装配（依赖倒置不变：
            // nemesis-web 不反向依赖 nemesisbot）。
            // ① 合并触发（落地腿 ingest_landed / 写回腿 write_back 共用外入口）：
            let archive_deps = hook_deps.clone();
            nemesis_web::handlers::board::set_archive_merge_hook(std::sync::Arc::new(
                move |task_id: &str| {
                    crate::board::archive_ingest::merge_and_maybe_review_with(
                        archive_deps.as_ref(),
                        task_id,
                    )
                },
            ));
            // ② 合并收口评审触发（finish_merged_review 转成功后 spawn 评审）：
            let review_deps = hook_deps.clone();
            nemesis_web::handlers::board::set_board_review_trigger_hook(std::sync::Arc::new(
                move |issue_id: i64| {
                    crate::board::review::spawn_board_review((*review_deps).clone(), issue_id);
                },
            ));
            // ③ 评审结论审计漏斗（apply_review_decision 三态 → 单一审计）：
            let audit_deps = hook_deps.clone();
            nemesis_web::handlers::board::set_review_decision_audit_hook(std::sync::Arc::new(
                move |issue_id: i64, decision: &str, verdict: &str, details: serde_json::Value| {
                    crate::board::review::record_auto_decide(
                        audit_deps.as_ref(),
                        issue_id,
                        decision,
                        verdict,
                        details,
                    );
                },
            ));
            // ④ 落定下行（依赖子单补派/取消级联——原 on_issue_settled 尾段
            // 实现面；cluster 签名件在此装配）：
            let downlink_deps = hook_deps.clone();
            nemesis_web::handlers::board::set_issue_settled_dispatch_hook(std::sync::Arc::new(
                move |store: &std::sync::Arc<nemesis_board::BoardStore>,
                      issue_id: i64,
                      actor: &nemesis_board::assignment::Actor| {
                    nemesis_web::handlers::board::settle_dispatch_downlink(
                        store,
                        Some(&downlink_deps.cluster),
                        issue_id,
                        actor,
                    );
                },
            ));
            info!("[Gateway] Board archive merge/review hooks armed (B1.5)");
            // /：resume 补合并回放钩子——project.resume 冻结先行段经
            // 此回调进 board_archive_ingest::replay_pending_merges（依赖
            // 倒置：nemesis-web 不反向依赖 nemesisbot）。
            let replay_deps = hook_deps.clone();
            nemesis_web::handlers::board::set_resume_replay_hook(std::sync::Arc::new(
                move |project_id: i64| {
                    crate::board::archive_ingest::replay_pending_merges(
                        replay_deps.as_ref(),
                        project_id,
                    )
                },
            ));
            // S-：合并停车人工重试钩子——WSAPI audit.retry_merge 经此回调
            // 进 board_archive_ingest::retry_merge_for_issue（依赖倒置同上）。
            let retry_deps = hook_deps.clone();
            nemesis_web::handlers::board::set_retry_merge_hook(std::sync::Arc::new(
                move |issue: &nemesis_board::models::Issue| {
                    crate::board::archive_ingest::retry_merge_for_issue(retry_deps.as_ref(), issue)
                },
            ));
            let hook_home = home.clone();
            let hook_cluster = cluster.clone();
            if let Err(e) = nemesis_web::handlers::board::set_parent_review_hook(
                std::sync::Arc::new(move |parent_id: i64| {
                    // 旗标现读（fail-closed：读失败不收口）。权威判定
                    // 与 nb_bus handler 注册同款（board_store 全员 open
                    // ≠ 权威身份）——board_hook_is_authority 单一入口
                    //（BUG-20261207-027：fleet 语境读 is_running 活值，
                    // 不捕获启动期快照——运行期托盘/仪表盘启停即时生效）。
                    let is_authority = board_hook_is_authority(&hook_cluster);
                    if !is_authority {
                        return;
                    }
                    let flags = nemesis_config::load_config(&hook_home.join("config.json"))
                        .map(|c| c.board.unwrap_or_default());
                    match flags {
                        Ok(f) if f.auto_close_parent => {
                            crate::board::review::spawn_parent_review(
                                (*hook_deps).clone(),
                                parent_id,
                            );
                        }
                        Ok(_) => {}
                        Err(e) => {
                            tracing::warn!(
                                "[Gateway] 父单 {parent_id} 收口旗标读取失败（fail-closed 转人工）：{e}"
                            );
                        }
                    }
                }),
            ) {
                warn!("[Gateway] Board parent review hook register failed: {e}");
            } else {
                info!("[Gateway] Board parent review hook armed (auto_close_parent)");
            }

            // --- 全自动流转：项目收口验收钩子注册 ---
            // 全部顶层父单 done → notify 聚合预检过了才 fire；旗标
            // `board.review.auto_close_project` 每次现读（同父单钩子语义）。
            let proj_deps = std::sync::Arc::new(crate::board::review::BoardReviewDeps {
                store: board_store
                    .clone()
                    .expect("cluster_ok arm guarantees board store present"),
                // 同上——锚点根统一定义，禁止 home 手拼。
                workspace: shared_resources.workspace_dir(),
                home: home.clone(),
                moderator_loop: board_moderator_loop.clone(),
                cluster: cluster.clone(),
                identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(
                    cluster.clone(),
                )),
                estop: shared_resources.estop.clone(),
                estop_parked: board_estop_parked.clone(),
                selfcheck: board_selfcheck_registry.clone(),
                playtest: board_playtest_registry.clone(),
                // d：同上——项目收口钩子的审计插件槽。
                #[cfg(feature = "security")]
                security_slot: Some(ctx.outbound_dlp_slot.clone()),
            });
            let proj_cluster = cluster.clone();
            // 快照先行——下方 review hook 闭包会 move 同一对 Arc，
            // 总结钩子（更下方）需要自己的副本。
            let sum_deps = proj_deps.clone();
            let sum_cluster = proj_cluster.clone();
            if let Err(e) = nemesis_web::handlers::board::set_project_review_hook(
                std::sync::Arc::new(move |project_id: i64| {
                    // 权威判定：board_hook_is_authority 单一入口
                    //（同父单钩子，BUG-20261207-027 活值闸）。权威闸留在
                    // 接线层——流程不知道集群的存在。
                    if !board_hook_is_authority(&proj_cluster) {
                        return;
                    }
                    // 编排框架批1（2026-12-11）③：收口反应已迁入
                    // board/orchestration/project_dev/（旗标三态 + 提示评论
                    // 逐字搬迁，零行为变更——注册表单流程恒回落到它）。此处
                    // 只剩「权威闸 + 查项目类型 + 一行分派」；panic 隔离在
                    // dispatch_hook（工具 dispatch 同款 catch_unwind）。
                    let _ = crate::board::orchestration::dispatch_hook(
                        "on_subtasks_complete",
                        project_id,
                        || {
                            crate::board::orchestration::flow_for_project(
                                &proj_deps.store,
                                project_id,
                            )
                            .on_subtasks_complete(&proj_deps, project_id)
                        },
                    );
                }),
            ) {
                warn!("[Gateway] Board project review hook register failed: {e}");
            } else {
                info!("[Gateway] Board project review hook armed (review.auto_close_project)");
            }

            // （看板项目档案）：人工收口（project.update → completed）
            // 触发收口总结；spawn_project_summary 内部自守门（estop/tier/
            // 目录缺失诚实跳过），生成失败不阻塞收口。权威判定同上
            //（非权威节点的 board store 是只读镜像，不跑 LLM 收尾）。
            if let Err(e) = nemesis_web::handlers::board::set_project_summary_hook(
                std::sync::Arc::new(move |project_id: i64| {
                    if !board_hook_is_authority(&sum_cluster) {
                        return;
                    }
                    crate::board::review::spawn_project_summary((*sum_deps).clone(), project_id);
                    // 任务档案自动导出（goal）：人工收口路径同源
                    // 触发（自动 PASS 路径在 apply_project_review_outcome）。
                    crate::board::review::spawn_project_dossier((*sum_deps).clone(), project_id);
                    // 项目汇报包（计划 §8）：人工收口路径同源触发
                    //（自动 PASS 路径在 apply_project_review_outcome）。
                    crate::board::review::spawn_project_report((*sum_deps).clone(), project_id);
                }),
            ) {
                warn!("[Gateway] Board project summary hook register failed: {e}");
            } else {
                info!("[Gateway] Board project summary hook armed (archive summary.md)");
            }

            // （机制加固）：评审重触发钩子——WSAPI
            // `review.retrigger` 经此回调 spawn 评审（卡 in_review 单子的
            // 人工一键重入）。权威判定同父单钩子（非权威的 board
            // store 是只读镜像，不跑评审；standalone 放行——修复1）。
            let retrig_deps = replay_sweep_deps.clone();
            let retrig_cluster = cluster.clone();
            if let Err(e) = nemesis_web::handlers::board::set_review_retrigger_hook(
                std::sync::Arc::new(move |issue_id: i64| {
                    if !board_hook_is_authority(&retrig_cluster) {
                        return;
                    }
                    // 恢复统一入口（批 3）：estop 停车（检查点①语义含
                    // 清账）/状态让位在入口收敛，漏斗内守卫保留作纵深防御。
                    crate::board::review::request_resume(
                        &retrig_deps,
                        crate::board::review::ResumeRequest::Issue { issue_id },
                    );
                }),
            ) {
                warn!("[Gateway] Board review retrigger hook register failed: {e}");
            } else {
                info!("[Gateway] Board review retrigger hook armed (review.retrigger)");
            }

            // 项目收口复评钩子（project_escalate_human 死路
            // 根修）：WSAPI `review.retrigger {project_id}` 的人工一键重入——
            // 项目升级记入 auto_decide 后重放扫描视为已结论，父单又已 done，
            // 没有此钩子升级就是死局。
            let proj_retrig_deps = replay_sweep_deps.clone();
            let proj_retrig_cluster = cluster.clone();
            if let Err(e) = nemesis_web::handlers::board::set_project_review_retrigger_hook(
                std::sync::Arc::new(move |project_id: i64| {
                    if !board_hook_is_authority(&proj_retrig_cluster) {
                        return;
                    }
                    // 恢复统一入口（批 3）：同上，单一守卫链。
                    crate::board::review::request_resume(
                        &proj_retrig_deps,
                        crate::board::review::ResumeRequest::Project { project_id },
                    );
                }),
            ) {
                warn!("[Gateway] Board project review retrigger hook register failed: {e}");
            } else {
                info!(
                    "[Gateway] Board project review retrigger hook armed (review.retrigger project_id)"
                );
            }

            // 启动重放（BUG-2 根修）：评审 spawn 纯内存、master 重启即
            // 丢——in_review 单据/父单/项目在重启后由这里扫描重触发。必须
            // 在三类钩子注册完成后调用（重放验收 PASS 会级联点火上层钩子）。
            //
            // （BUG-20261108-012 追修）moderator 槽自槽位重设计起由
            // AgentLoopServiceAdapter::start()（init_services Step 14b，
            // 晚于本块）填 Some——此处同步调用时槽恒空，重放评审全部
            // 「主 agent 未就绪，跳过自动验收」（cluster-uat T45 实证：
            // 两轮重放各在 skip 后 5-6ms 才见 provider/AgentLoop 就绪）、
            // plan recovery 每次启动 skip。改为有界等槽后触发：Step 14b
            // 在毫秒级后到达，正常路径一轮 100ms 轮询即过；adapter 未
            // 启动则 30s 到期按原语义跳过（不阻塞启动）。
            // ④-d：web→bot 效果面三槽装配（nemesis_web::handlers::board::
            // effect_seams）。闭包全部无状态——环境全在请求体，agent_loop
            // 每调用由 web 臂现场解析（防重启陈旧）；槽闭包内即时构
            // PlanChainEnv 发链，与原 web plan.rs 内联形态逐行为等价。
            // estop：拆解失败重试退避可被急停中断（BUG 修复面）。
            let plan_chain_estop = shared_resources.estop.clone();
            nemesis_web::handlers::board::effect_seams::install_plan_chain_spawn(
                std::sync::Arc::new(move |req| {
                    let cfg =
                        nemesis_workflow_core::plan_chain::plan_chain_cfg(req.home.as_deref());
                    let env = std::sync::Arc::new(crate::board::plan_effect::PlanChainEnv {
                        store: req.store,
                        cluster: req.cluster,
                        agent_loop: req.agent_loop,
                        issue: req.issue,
                        actor: req.actor,
                        home: req.home,
                        hub: req.hub,
                        estop: Some(plan_chain_estop.clone()),
                    });
                    crate::board::plan_effect::spawn_plan_chain(env, req.plan_id, 1, cfg);
                    Ok(())
                }),
            );
            nemesis_web::handlers::board::effect_seams::install_ac_draft_run(std::sync::Arc::new(
                |agent_loop, user_prompt| {
                    Box::pin(async move {
                        // 交互入口（WSAPI 预览臂）无看板项目归属上下文——
                        // 归因键 None → `_no_session` 安全网（计划钦定例外）。
                        crate::board::plan_effect::run_ac_draft(
                            &agent_loop,
                            &user_prompt,
                            None,
                            None,
                        )
                        .await
                    })
                },
            ));
            // ④-g：AutoPlanContext 不再携带 cluster——发链时从 autopilot_
            // cluster_slot 现场取值（late-fill：cluster_init 晚于本装配也生效）。
            let ap_cluster_slot = ctx.autopilot_cluster_slot.clone();
            let ap_estop = shared_resources.estop.clone();
            nemesis_web::handlers::board::effect_seams::install_autoplan_fire(std::sync::Arc::new(
                move |req| {
                    Ok(crate::board::plan_effect::fire_autopilot_plan_chain(
                        &req.store,
                        req.issue_id,
                        &req.actor,
                        req.auto_plan.as_ref(),
                        ap_cluster_slot.get().cloned(),
                        Some(ap_estop.clone()),
                    ))
                },
            ));
            // S4：标准确认续跑槽（标准有效性闸批 3）。与 S1-S3 同款无状态
            // 闭包——环境全在请求体（agent_loop/cluster/hub/home 每调用
            // 由 web 臂新鲜传），闭包只补 BoardReviewDeps（进程级单件）。
            // prd 两臂走 board_review::criteria_gate（复用 AutoAccept 收货
            // 链）；plan 三臂走 board_plan_effect 持有计划。全链同步（
            // fire_resume 是 sync 闭包契约，宿主在 tokio worker 线程——
            // 禁 block_on）。无条件安装（S1-S3 先例：槽空 = headless/CLI
            // 形态诚实降级）。
            let criteria_deps = replay_sweep_deps.clone();
            nemesis_web::handlers::board::effect_seams::install_criteria_resume(
                std::sync::Arc::new(move |req| {
                    crate::board::review::run_criteria_resume(
                        &criteria_deps,
                        req.agent_loop,
                        req.cluster,
                        req.hub,
                        req.home,
                        req.issue_id,
                        req.touchpoint_id,
                        &req.action,
                        &req.human_input,
                    )
                }),
            );

            // S5（编排框架批1 ①）：项目创建编排挂点（web→bot，S1-S4 同款
            // 接缝形态）。语义差异在接缝侧：槽空 = no-op（项目创建不能依赖
            // bot 装配）；bot 侧闭包捕获 BoardReviewDeps，做流程分派
            //（project-dev on_created = 无动作表态，见 project_dev/mod.rs）。
            let created_deps = replay_sweep_deps.clone();
            nemesis_web::handlers::board::effect_seams::install_project_created(
                std::sync::Arc::new(move |req| {
                    let _ = crate::board::orchestration::dispatch_hook(
                        "on_created",
                        req.project_id,
                        || {
                            crate::board::orchestration::flow_for_project(
                                &created_deps.store,
                                req.project_id,
                            )
                            .on_created(&created_deps, req.project_id)
                        },
                    );
                    Ok(())
                }),
            );

            // S6（requirement-dev 批 2 ⑤）：流程级触点收口挂点（web→bot，
            // 与 S5 同款无状态闭包 + dispatch_hook panic 隔离）：PlanConfirm
            // 等流程私有触点收口后经本槽驱动 `on_touchpoint_resolved`。
            let tp_flow_deps = replay_sweep_deps.clone();
            nemesis_web::handlers::board::effect_seams::install_touchpoint_flow_resume(
                std::sync::Arc::new(move |req| {
                    let _ = crate::board::orchestration::dispatch_hook(
                        "on_touchpoint_resolved",
                        req.project_id,
                        || {
                            crate::board::orchestration::flow_for_project(
                                &tp_flow_deps.store,
                                req.project_id,
                            )
                            .on_touchpoint_resolved(
                                &tp_flow_deps,
                                req.project_id,
                                req.issue_id,
                                req.touchpoint_id,
                                req.kind,
                                &req.action,
                                &req.human_input,
                            )
                        },
                    );
                    Ok(())
                }),
            );

            let sweep_task_deps = replay_sweep_deps.clone();
            let sweep_cluster = cluster.clone();
            let sweep_home = home.clone();
            let sweep_hub = web_server.event_hub().clone();
            tokio::spawn(async move {
                let mut slot_wait_ms: u64 = 0;
                let agent_loop = loop {
                    if let Some(agent_loop) = sweep_task_deps.moderator_loop.read().clone() {
                        break agent_loop;
                    }
                    if slot_wait_ms >= 30_000 {
                        warn!(
                            "[Gateway] Board stuck-review replay skipped: moderator loop 30s 未就绪（agent adapter 未启动）"
                        );
                        return;
                    }
                    if !crate::commands::gateway::shutdown::terminal_loop_tick(
                        crate::commands::gateway::shutdown::terminal_cancel_token(),
                        tokio::time::sleep(std::time::Duration::from_millis(100)),
                    )
                    .await
                    {
                        return;
                    }
                    slot_wait_ms += 100;
                };
                crate::board::review::replay_stuck_reviews(&sweep_task_deps, &[]);
                info!("[Gateway] Board stuck-review replay sweep done");

                // （无人值守闭环）：拆解中断恢复扫描——RUNNING_PLANS 内存
                // 态、重启杀拆解任务，backlog/todo +「已开始自动拆解」评论态的
                // 单子自动重新发起拆解（开关 board.plan.restart_recover 默认开；
                // estop 挂起跳过；worker 镜像不跑）。与评审重放同阶段，槽
                // 就绪后执行（原「槽已装配（119 set）」注释随装配期 set 移除
                // 一并失效，此处读到的槽必然已由 adapter start 填充）。
                // 编排框架批1（2026-12-11）④：流程重启续走钩子放在三段引擎
                // sweep（评审重放/拆解恢复/父单对账）之后。sweep_cluster 在
                // 下方 recover_interrupted_plans 按值消费——装配处多克隆一份。
                let flow_cluster = sweep_cluster.clone();
                let recovered = crate::board::plan_effect::recover_interrupted_plans(
                    &sweep_task_deps.store,
                    Some(sweep_cluster),
                    agent_loop,
                    Some(sweep_home),
                    Some(sweep_hub),
                    Some(&sweep_task_deps.estop),
                );
                if recovered > 0 {
                    info!(
                        "[Gateway] Board plan recovery: {recovered} interrupted plan(s) re-armed"
                    );
                }

                // NB-55 修复①（对账 sweep）：启动期父单联动对账——治愈「子树
                // 全终态、父单非终态」的 CLI 收场绕过形态（静默卡死顶住项目
                // 收口）。必须在 replay_stuck_reviews 之后（调用序铁律：
                // reconcile 补出的 in_review 父单经 PARENT_REVIEW_HOOK 发评审，
                // 先于 replay 跑会被 replay 二次发车）。
                let healed = nemesis_web::handlers::board::reconcile_parent_status_all(
                    &sweep_task_deps.store,
                    &nemesis_board::assignment::Actor::system("board"),
                );
                if !healed.is_empty() {
                    info!(
                        "[Gateway] Board parent-status reconcile: {} parent(s) healed ({:?})",
                        healed.len(),
                        healed
                    );
                }

                // 编排框架批1（2026-12-11）④：启动 sweep 尾部流程钩子——各
                // 流程私有在途态在这里兑现「重启后有人接」（挂点契约规则 2；
                // project-dev 无动作=引擎 sweep 已全覆盖）。权威闸同接线层
                // 惯例；dispatch panic 隔离单流程失败不炸 sweep 任务。
                if board_hook_is_authority(&flow_cluster) {
                    for (_, flow) in crate::board::orchestration::FLOWS {
                        let _ = crate::board::orchestration::dispatch_hook("recover", 0, || {
                            flow.recover(&sweep_task_deps)
                        });
                    }
                }

                // NB-55 修复①（周期对账）：sleep-first 每 5 分钟扫一遍同款
                // 卡死签名（幂等无害：无卡死 = 零动作）。estop 挂起时跳过
                // 本轮（冻结期不做任何看板自动动作，release 后下轮恢复）。
                // worker 不装配（本块在 master 闸内，同上）。
                let reconcile_store = sweep_task_deps.store.clone();
                let reconcile_estop = sweep_task_deps.estop.clone();
                tokio::spawn(async move {
                    loop {
                        // BUG-20261218-012：终态令牌等待点（家族纪律
                        // BUG-20261115-023）——cancel 后 break 不再 re-park
                        // timer，停机排空窗内不做看板对账写动作。
                        if !terminal_loop_tick(
                            terminal_cancel_token(),
                            tokio::time::sleep(std::time::Duration::from_secs(300)),
                        )
                        .await
                        {
                            break;
                        }
                        if reconcile_estop.is_engaged() {
                            continue;
                        }
                        let healed = nemesis_web::handlers::board::reconcile_parent_status_all(
                            &reconcile_store,
                            &nemesis_board::assignment::Actor::system("board"),
                        );
                        if !healed.is_empty() {
                            info!(
                                "[Gateway] Board parent-status reconcile (periodic): {} healed ({:?})",
                                healed.len(),
                                healed
                            );
                        }
                    }
                });
            });

            // U-B（无人值守）：LLM 端点不可用恢复探针——封存期周期
            // 最小 completion 探测（TCP 通 ≠ LLM 活），解封边沿读中断档案
            // 逐单续做（复评/续拆/项目收口）。estop 挂起时不探测（优先级
            // 更高）；probe_interval_secs=0 只封存不探测。装配点在 master
            // 闸内（本 cluster_ok 块即角色闸），worker 不装配（BUG-20261120-041
            // 注释失真修正：worker 进程内封存态无触发路径——封存三闸与
            // record_llm_failure 调用方全在 master 路径，装配只会空转）；
            // 模块内 is_master 闸仍是续做分派的独立守卫（resume_dispatchable）。
            crate::board::unavailable::spawn_unavailable_probe(
                crate::board::unavailable::UnavailableProbeDeps {
                    review: (*replay_sweep_deps).clone(),
                    home: home.clone(),
                    hub: Some(web_server.event_hub().clone()),
                },
            );
        }
    }

    // --- Inject tool capabilities into cluster for discovery broadcast ---
    #[cfg(feature = "cluster")]
    {
        if let Some((ref cluster, _, _, _)) = cluster_adapter_refs {
            let tool_names = agent_loop.tool_names();
            cluster.set_capabilities(tool_names);
            info!(
                "[Gateway] Cluster capabilities injected ({} tools)",
                initial_tool_count
            );
        }
    }

    // --- Create ClusterServiceAdapter (always, for dynamic start/stop from Dashboard) ---
    // The adapter manages: cluster.start(), RPC server start, discovery start,
    // task recovery from disk, cluster agent loop spawn, ClusterRpcTool enable.
    // 批次 E：dashboard 发言桥要用的 cluster 引用（下方 take() 会把 Arc 消耗
    // 进 adapter，先抢一份）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    let board_discussion_cluster: Option<std::sync::Arc<nemesis_cluster::cluster::Cluster>> =
        cluster_adapter_refs.as_ref().map(|(c, _, _, _)| c.clone());
    // 同理抢一份通用 cluster 引用：下方 take() 把 refs 消耗进 adapter 后
    // refs 恒为 None——board_role 解析 / 资产签发 node_id / node_id 落盘
    // 等任何「拿本节点 cluster 直读」的装配点都从这里取（真机
    // 验证发现：refs 在 take 之后读取恒 None，worker 的 bundle node_id
    // 全空、RPC 兜底寻址失效）。
    #[cfg(feature = "cluster")]
    let cluster_arc_ref: Option<std::sync::Arc<nemesis_cluster::cluster::Cluster>> =
        cluster_adapter_refs.as_ref().map(|(c, _, _, _)| c.clone());
    // 回帖投递失败 → 本地注记回调（BUG-20261118 B.3 失败可见）：捕获本
    // 节点 board_store，失败臂经 board_bus::note_discussion_reply_failure
    // 落系统注记。board 裁剪形态 = None（cluster-only 编译不引 nemesis_board）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    let reply_failure_note: Option<crate::cluster::cluster_agent::ReplyFailureNote> = {
        let store = board_store.clone();
        Some(Arc::new(
            move |event: &nemesis_types::cluster::DiscussionEvent, detail: &str, reply: &str| {
                match store.as_ref() {
                    Some(store) => crate::board::bus::note_discussion_reply_failure(
                        store, event, detail, reply,
                    ),
                    None => tracing::warn!(
                        target: "board_bus",
                        "[nb_bus] reply failure note skipped: no local board store"
                    ),
                }
            },
        ))
    };
    // None 臂不得带类型注解：`crate::cluster::cluster_agent` 整模块门在 cluster
    // feature 后（main.rs），no-cluster 裁剪组合下注解 = E0433（trim
    // 矩阵实证）；裸 None 在 no-cluster 下又无消费点推型 = E0282。
    // 唯一消费点（下方 adapter 装配）本身 cfg(cluster)——绑定的存在域
    // 收窄为 cluster 且非 board+cluster（= cluster-without-board 形态），
    // no-cluster 裁剪下绑定与消费点一并缺席，两型错误同消。
    #[cfg(not(all(feature = "board", feature = "cluster")))]
    #[cfg(feature = "cluster")]
    let reply_failure_note = None;
    #[cfg(feature = "cluster")]
    {
        if let Some((cluster, task_list, work_queue, result_persister)) =
            cluster_adapter_refs.take()
        {
            let adapter = Arc::new(crate::cluster::cluster_service::ClusterServiceAdapter::new(
                cluster,
                shared_resources.clone(),
                tokio::runtime::Handle::current(),
                home.clone(),
                task_list,
                work_queue,
                result_persister,
                board_worker_inbox.take(),
                reply_failure_note,
                transfer_outbox,
            ));
            // Only perform first start when both config flags are enabled.
            // Otherwise the adapter is created but idle — can be started from Dashboard.
            // ASM-08 复核：装配自检失败（关键件未接线=代码回归）
            // 启动即炸（裁决）；运行时故障维持 warn 降级。
            // first_start 内含 rpc_cache 磁盘扫描 + 韧性
            // 删除退避重试（最坏 4.4s），spawn_blocking 包裹防阻塞 gateway
            // 装配期的 tokio worker（LOW-5 同款纪律）。
            if cluster_should_start {
                let adapter_for_start = Arc::clone(&adapter);
                let started = tokio::task::spawn_blocking(move || adapter_for_start.first_start())
                    .await
                    .map_err(|e| {
                        anyhow::anyhow!("[Gateway] Cluster first_start task join failed: {e}")
                    })?;
                if let Err(e) = started {
                    if e.contains("ASM-08") {
                        return Err(anyhow::anyhow!("[Gateway] Cluster loop {}", e));
                    }
                    warn!("[Gateway] Cluster adapter first start failed: {}", e);
                }
            }
            cluster_adapter = Some(adapter);
            // master 重启后从看板在途派发行重建
            // TaskManager Pending——board 派发无续行快照，只救 chat 任务；
            // worker 已落盘的结果此前永远无人查询（7 天 TTL 蒸发）。重建后
            // 恢复轮询自然接管，查回结果经恢复交付回调写回看板。
            #[cfg(all(feature = "board", feature = "cluster"))]
            if cluster_should_start {
                crate::cluster::cluster_service::rebuild_pending_from_board_dispatches(
                    cluster_adapter
                        .as_ref()
                        .expect("just assigned above")
                        .cluster(),
                    &board_store,
                );
            }
        }
    }

    // gateway 级动态解析槽（ctx 装配期创建的同一 Arc——workflow agent
    // 节点/workflow 工具执行体/board 评审链/board_issue 工具/SharedResources
    // 共享；写者唯一 = 本 adapter，start 写 Some / stop 写 None。
    // BUG-20261108-012：此前此处另建私有槽，moderator 链的 OnceLock 静态
    // 绑定初始 loop，agent stop→start 后打死旧实例）。
    let agent_loop_ref = ctx.board_moderator_loop.clone();

    // Create AgentLoopServiceAdapter for tray start/stop control.
    // Passes the initial AgentLoop directly — no double construction.
    // The adapter manages the inbound bridge + agent spawn internally.
    let agent_adapter = Arc::new(adapters::AgentLoopServiceAdapter::new(
        agent_loop.clone(),
        shared_resources.clone(),
        bus.clone(),
        agent_loop_ref.clone(),
    ));

    // 主循环 panic 监督的重启回调（BUG-20261123-003）：监督任务检测到
    // 非停机的任务死亡 → supervisor_restart（退避 + 熔断 + stop/start
    // 重建 fresh loop）。未装配 = 监督只留痕不自动重启。
    {
        let adapter_for_restart = Arc::clone(&agent_adapter);
        agent_adapter.set_restart_hook(Arc::new(move || {
            adapter_for_restart.supervisor_restart();
        }));
    }

    // doom 终级卡前置总监裁决桥装配（2026-12-10 批2）：与评审链精确同
    // 权威闸（上方 board 块 stash 的 BoardReviewDeps）——standalone /
    // enabled+角色闸放行，worker / feature 裁剪形态不装（doom 卡直达，
    // 与现状一致）。wire_* 自带 stash + start() 重放（agent 重启跟随）。
    // 项目 loop / 集群 worker loop 不装（射程边界：卡只在 A端主 loop 存在）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    if let Some(deps) = doom_director_assembly {
        agent_adapter.wire_doom_director_hook(std::sync::Arc::new(
            crate::board::review::DoomDirectorBridge::new(deps),
        ));
    }

    // ---：项目常驻 loop 启动（对话/项目双分组）---
    // 共享主 loop 内建的同一 SessionStore Arc（存储全局集中、会话隔离靠
    // session_key）；注册表缺失/损坏走 lenient 空表，目录消失的项目
    // warn + skip 不炸 gateway。起项目调度器经 manager 把项目会话消息
    // 转发进对应项目 loop（主桥 skip 谓词同步接线）。
    let projects_manager = {
        let main_store = agent_loop
            .session_store()
            .cloned()
            .expect("main agent loop must carry a session store");
        let mgr = Arc::new(crate::projects::manager::ProjectLoopManager::new(
            shared_resources.clone(),
            main_store,
            bus.clone(),
        ));
        // 项目 loop 监督重启钩子（BUG-20261123-003；必须在 start_all /
        // projects.create 之前注入——spawn 时快照）。闭包捕获 manager Arc
        // 调 supervisor_restart_project（stop 摘条目 → spawn 重建）。
        {
            let mgr_for_restart = mgr.clone();
            mgr.set_restart_hook(Arc::new(move |pid: &str| {
                mgr_for_restart.supervisor_restart_project(pid);
            }));
        }
        // 时序返工（项目 home 收编真机 E2E）：start_all 移到
        // agents seed 块之后——loop 构建期 from_project 现查全局 manager
        // 槽拿 home_path，槽未装/记录缺位 = home 面整体降级（围栏单根/
        // 记忆剥离/plan 落项目目录）。
        mgr
    };
    // 主桥 skip 谓词（项目会话消息不进主 loop，由项目
    // 调度器转发）+ 全进程唯一 1 个项目调度订阅。时序在 web bind 之前，
    // 满足「loop 订阅 bus → web bind」不变量。
    // 桌宠 L1（批 3 角色层）：persona_dir 非空且通道开 = 装配桌宠专属
    // loop，skip 谓词追加桌宠前缀臂（`desktoppet_loop` 内部路由任务
    // 消费；谓词与路由同一纯函数裁决——L0/降级臂不含桌宠臂，消息照常
    // 进主 loop，两层口径天然一致）。
    let desktoppet_loop = crate::agent_factory::desktoppet::maybe_build_desktoppet_loop(
        &shared_resources,
        &cfg.channels.desktoppet.persona_dir,
        agent_loop
            .session_store()
            .cloned()
            .expect("main agent loop must carry a session store"),
        &bus,
        cfg.channels.desktoppet.enabled,
    );
    {
        let mgr_for_pred = projects_manager.clone();
        let desktoppet_routed = desktoppet_loop.is_some();
        agent_adapter.set_skip_predicate(Arc::new(move |msg| {
            mgr_for_pred.bridge_should_skip(msg)
                || (desktoppet_routed
                    && crate::agent_factory::desktoppet::is_desktoppet_session(&msg.session_key))
        }));
        projects_manager.start_routing();
        // 评审同根（2026-12-01 NB-21 三连假 FAIL 根修）：项目归属单的评审
        // 跑项目 loop（评审员工具根 = 项目目录）——装配器在此注入静态槽
        //（一次性；plugins_wasm/mail_tool set_tool_sync_hook 同款先例）。
        // 门随 crate::board::review 模块门（BUG-20261202-019 矩阵
        // minimal-iot 实录：裸引 E0433）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        crate::board::review::set_project_loop_source(projects_manager.clone());
        // 意图锚过粗问询 broker 槽（挑战回路批 6 AC-5）：修订评审申报锚
        // 过粗时经 Dashboard question 通道征询在场用户（超时/无人 = 保守
        // 拒 + 停车诊断包）。装 SharedResources.question_slot 同一 Arc——
        // broker 迟填充自然生效（B39 启动缺 key 卡同款通路）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        crate::board::review::set_anchor_question_slot(shared_resources.question_slot.clone());
        // ProjectsBridge 接线——projects.* WSAPI 与
        // resolve_session_loop（chat/tools/approval/question/agent/fs 各
        // handler 的归属解析）经此 trait 触达 manager（trait 在
        // ProjectLoopManager 上直接实现，Arc 协同转换装槽）。
        let projects_bridge: std::sync::Arc<dyn nemesis_web::handlers::projects::ProjectsBridge> =
            projects_manager.clone();
        nemesis_web::handlers::projects::install_projects_bridge(projects_bridge);
    }

    // --- target="self" 单机本地执行器装配（外循环本地执行面）---
    // 派发 target="self" = 本机 AgentLoop 直驱（dispatch_issue_local →
    // executor.submit 上总线）；submit 同步面只发车，等待/写回/评审在执行
    // 器内部异步完成（镜像 RPC ACK 后异步回报语义）。Cluster Arc 供 R-9
    // 重估波 sweep 与评审链传输面；署名/记账身份走 NodeIdentity 接缝
    // （B1.4），编排层不直读 cluster——但装配缺失时 dispatch_issue_local
    // 诚实报「本地执行器未装配」。
    // None 臂静默（对齐钩子「无集群不噪音」纪律；角色不符场景上方
    // 已有独立 warn）。
    // cluster_adapter_refs 在上方 take() 进 ClusterServiceAdapter 后恒为
    // None（真机验证教训）——cluster 引用统一取 cluster_arc_ref。
    #[cfg(all(feature = "board", feature = "cluster"))]
    match cluster_arc_ref.clone() {
        Some(cluster_arc) => {
            // 集群执行面 backend 注册（混源 B1.4 接真：候选池投影 =
            // 集群在线节点；begin/submit = 任务注册 + 基线前置推送 + wire
            // 发车，store 随装配注入（submit Err 臂漏斗②收账 / 档案管线
            // 归属查询）。注册表多槽 upsert，与 local backend 并存）。
            // BUG-20261202-001：cfg 闸只保证编译期 feature，board_store 是
            // 运行期 Option——board.db 打开失败（损坏/锁死/权限）时 ctx 降级
            // 为 None（"board.* disabled"）继续 boot，此处 expect 会把降级态
            // 打成 panic 拒启。缺席 = 跳过注册 + warn（集群执行面缺席可
            // 观测），本臂其余装配（交付账本/本地派发执行器）照常。
            if let Some(cluster_backend_board_store) = ctx.board_store.clone() {
                nemesis_workflow_core::backend::register_execution_backend(std::sync::Arc::new(
                    nemesis_web::handlers::board::ClusterExecutionBackend::new_with_store(
                        cluster_arc.clone(),
                        cluster_backend_board_store,
                    ),
                ));
                info!("[Gateway] 集群执行面 backend 已装配（候选池=集群在线节点投影）");
            } else {
                tracing::warn!(
                    "[Gateway] board_store 缺席（board.db 损坏降级运行），集群执行面 backend 未装配"
                );
            }
            // 交付账本连接（根修：本地执行器 completed 收口
            // 捕获落账 `{task_id}:branch`——publish 查账键）。独立连接（多
            // 连接 WAL 既定形态）；打不开 = 捕获缺席可观测，不炸装配。
            let local_dispatch_task_db = match nemesis_taskstore::TaskDb::open(
                &nemesis_path::resolve_tasks_db_path_in_workspace(
                    &shared_resources.workspace_dir(),
                ),
            ) {
                Ok(db) => Some(db),
                Err(e) => {
                    tracing::warn!(
                        "[Gateway] 本地派发执行器交付账本连接打开失败（交付捕获将缺席）: {e}"
                    );
                    None
                }
            };
            let executor = crate::board::local_dispatch::GatewayLocalExecutor::new(
                projects_manager.clone(),
                board_store.clone(),
                shared_resources.workspace_dir(),
                home.clone(),
                board_moderator_loop.clone(),
                cluster_arc.clone(),
                std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(cluster_arc)),
                shared_resources.estop.clone(),
                board_estop_parked.clone(),
                board_selfcheck_registry.clone(),
                board_playtest_registry.clone(),
                local_dispatch_task_db,
                // 专家资源层（双档 B2）：expert:<slug> 接收者雇用三查 +
                // 提示词/model 配型——与 SpawnTool 同一 store 句柄同源。
                shared_resources.experts.as_ref().map(|s| s.handle()),
                // 专家 model 覆盖 provider 重建器（factory 同源构造入口）。
                std::sync::Arc::new(
                    crate::agent_factory::shared::ModelProviderReloader::for_home(
                        home.clone(),
                        shared_resources.workspace_dir(),
                    ),
                ),
                #[cfg(feature = "security")]
                Some(ctx.outbound_dlp_slot.clone()),
            );
            crate::board::local_dispatch::register_gateway_local_executor(std::sync::Arc::new(
                executor,
            ));
            info!("[Gateway] 本地派发执行器已装配（board target=\"self\" 单机执行面可用）");
        }
        None => tracing::debug!(
            "[Gateway] 本地派发执行器未装配：集群适配器缺席（board target=\"self\" 派发将诚实报「本地执行器未装配」）"
        ),
    }

    // ---：Agent 持久实体引导（tasks.db agents 表）---
    // 实体 home 收口迁移（幂等——旧扁平位整树搬 agents/agent/ 新位）
    // + main 实体退役迁移（幂等——main 不是 agent，boot 清理存量 seed
    // 记录与空目录）+ 项目 agent 镜像（惰性物化，不再预建 home）+ 半创建
    // sweep 收敛。四类失败都 warn 降级不炸 gateway（agents 记录是增强面，
    // 不是启动硬依赖；tasks.db 打不开 = agents.* WSAPI 诚实报错）。装进
    // 进程槽供 WSAPI 与集群节点宣告读取。与审批台账各持独立连接（多连接
    // WAL 是既定形态，TaskDb::open 自带并发首开纪律）。
    {
        match nemesis_taskstore::TaskDb::open(&nemesis_path::resolve_tasks_db_path_in_workspace(
            &shared_resources.workspace_dir(),
        )) {
            Ok(db) => {
                // 交付账本 bridge 用独立连接（db 本体随 mgr move；
                // 多连接 WAL 是既定形态）。：agent loop 管理器同款第三
                // 连接（store 为权威依据句柄，不持 manager Arc——无引用环）。
                let deliveries_db = std::sync::Arc::clone(&db);
                let loops_db = std::sync::Arc::clone(&db);
                let mgr = std::sync::Arc::new(crate::agents::AgentManager::from_db(
                    shared_resources.workspace_dir(),
                    db,
                ));
                if let Err(e) = mgr.migrate_entity_homes() {
                    warn!(
                        "[Gateway] 实体 home 收口迁移失败（存量记录保留原位，下次 boot 重试）: {e}"
                    );
                }
                if let Err(e) = mgr.retire_main_entities() {
                    warn!("[Gateway] main 实体退役迁移失败（存量记录保留，下次 boot 重试）: {e}");
                }
                let entries: Vec<(String, String, std::path::PathBuf)> =
                    crate::projects::registry::list_projects(projects_manager.registry_path())
                        .into_iter()
                        .map(|p| (p.id, p.name, p.path))
                        .collect();
                match mgr.sync_project_agents(&entries) {
                    Ok(created) if !created.is_empty() => {
                        info!("[Gateway] 项目 agent 镜像同步: +{} 条", created.len());
                    }
                    Ok(_) => {}
                    Err(e) => warn!("[Gateway] 项目 agent 镜像同步失败: {e}"),
                }
                match mgr.sweep() {
                    Ok(report) if !report.activated.is_empty() || !report.failed.is_empty() => {
                        info!(
                            "[Gateway] agents sweep: 续建 {} 条, 失败 {} 条",
                            report.activated.len(),
                            report.failed.len()
                        );
                    }
                    Ok(_) => {}
                    Err(e) => warn!("[Gateway] agents sweep 失败: {e}"),
                }
                crate::agents::install_manager(std::sync::Arc::clone(&mgr));
                // 迁移传输层注入（cluster Arc 已由 init_cluster 回填
                // bridge_cluster_slot——A 端编排 + B 端 commit 的传输面）。
                #[cfg(feature = "cluster")]
                if let Some(cluster) = cluster.bridge_cluster_slot.get() {
                    mgr.set_migrate_transport(std::sync::Arc::new(
                        crate::agents::migrate::ClusterMigrateTransport {
                            cluster: std::sync::Arc::clone(cluster),
                        },
                    ));
                }
                // 常驻监督器注入 manager（agents.sleep/wake/slots 生命
                // 周期面经 bridge 走到 supervisor；supervisor 构造在
                // agent_build（早于本块），此刻恒在场）。
                // 注册表存在性检查闭包同点注入——看护循环对已删 agent
                // 诚实停手（崩溃槽不重拉），删除联动常驻进程生命周期。
                // 本体伪 id "main" 特判恒在册：main 无实体记录（退役
                // 迁移），但主对话常驻槽身份静态合法——不特判会被判死
                // 不重拉。
                if let Some(rt) = shared_resources.agent_runtime.as_ref() {
                    let reg_mgr = std::sync::Arc::clone(&mgr);
                    rt.set_registration_check(std::sync::Arc::new(move |agent_id| {
                        if agent_id == "main" {
                            return true;
                        }
                        reg_mgr.get(agent_id).map(|r| r.is_some()).unwrap_or(false)
                    }));
                    mgr.set_runtime(std::sync::Arc::clone(rt));
                }
                // 第 3 步：VM 监督器装配（vm feature 闸；`executor.vm`
                // 总闸在 supervisor 内 config 现读——关 = 全操作诚实不可用，
                // 这里装配的只是纪律面本身，不激活任何 VM 路径）。装配 =
                // 注入 manager + 启动孤儿 sweep（清理不收编）+ watchdog
                // （死槽收敛/周期 sweep/预算告警/idle 自动睡眠）。
                #[cfg(feature = "vm")]
                {
                    let vm_config_path = crate::common::config_path(&shared_resources.home);
                    // 载体缺席 loud warn：VM 工具路径骑 RemoteExecutorTool 桥
                    // （executor.enabled=true 才装配）。vm 总闸开而载体缺席 =
                    // VM 档不可达（管理面/切档可用，工具执行诚实 Unavailable
                    // 回落 per-call）——装配期提醒，不静默。
                    let full_cfg = nemesis_utils::fsutil::read_config_string(&vm_config_path)
                        .ok()
                        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
                    let exec_cfg = full_cfg.as_ref().and_then(|v| v.get("executor").cloned());
                    let vm_on = exec_cfg
                        .as_ref()
                        .and_then(|e| e.get("vm"))
                        .and_then(|v| v.get("enabled"))
                        .and_then(|b| b.as_bool())
                        .unwrap_or(false);
                    // 安全分级：载体开关走 raw resolver（键缺席 →
                    // 档位缺省）——strict 档缺省开执行体隔离时，本 WARN 不应
                    // 因「模板键缺席」误报。
                    let carrier_on = nemesis_config::resolve_executor_enabled(full_cfg.as_ref());
                    if vm_on && !carrier_on {
                        warn!(
                            "[Gateway] executor.vm.enabled=true 但 executor.enabled=false：RemoteExecutorTool 桥未装配，VM 档工具执行不可达（调用将诚实 Unavailable 回落 per-call）；如需 VM 执行请同时开启 executor.enabled"
                        );
                    }
                    let vm_sup = std::sync::Arc::new(crate::agents::vm_runtime::VmSupervisor::new(
                        shared_resources.workspace_dir(),
                        // 主配置现行布局在 home 根（`<home>/config.json`，
                        // common::config_path 同源）——不走
                        // resolve_config_path_in_workspace（该函数锚
                        // workspace 根，与现行布局不符且无其他生产调用方）。
                        vm_config_path,
                    ));
                    // 试玩 try.start 后台启动任务的 owned 句柄（发起即返回
                    // 语义依赖此注入；缺席 = 同步回落长请求）。
                    vm_sup.set_self_arc();
                    // 第 4 步：VM 后端注入 manager（档位路由执行器每调用
                    // 经 manager 现取——晚注入纪律：loop 构建晚于本块，路由
                    // 侧无需感知装配时序）。
                    mgr.set_vm_backend(vm_sup.clone());
                    // （VM 项目工作副本）：concrete supervisor 槽并行注入
                    // ——vm_sync 需要 internal_call（guest 内部方法通道，
                    // trait 对象 VmBackend 上没有），manager 里与 trait 槽
                    // 各持一份 Arc，同一实例。
                    mgr.set_vm_supervisor(vm_sup.clone());
                    // 第 4 步：vm.* WSAPI 接线（web 侧 trait + 槽，
                    // 实现落本 crate——依赖方向 nemesisbot→nemesis-web，
                    // agents bridge 同款）。manager 不持 VM 引用——真注入
                    // 面就是这里的桥槽，直接从本地 Arc 装。
                    let vm_bridge: std::sync::Arc<dyn nemesis_web::handlers::vm::VmBridge> =
                        vm_sup.clone();
                    nemesis_web::handlers::vm::install_vm_bridge(vm_bridge);
                    let sup_for_sweep = std::sync::Arc::clone(&vm_sup);
                    tokio::spawn(async move {
                        let swept = sup_for_sweep.sweep_orphans().await;
                        if swept > 0 {
                            warn!("[Gateway] VM 孤儿 sweep: 清理 {swept} 个孤儿 QEMU 进程");
                        }
                    });
                    vm_sup.start_watchdog();
                    // ④：plugin-vm 宿主装载（vm-display feature 门控，
                    // implies vm）。缺席 = 常态静默（display=vnc 时 shim
                    // 端诚实 501）；在场但被拒（签名/ABI）= loud warn 留痕。
                    // 花名册补正：装载前过统一开关闸
                    // （config.plugin.native.json，plugin_vm 条目）——开关
                    // 缺省 = 启用（与四插件同款「有签名自动装载」），关掉
                    // = 用户主动禁用；enforce 签名策略与四插件同谱。
                    #[cfg(feature = "vm-display")]
                    {
                        let vm_switch_dir = nemesis_path::workspace_config_dir(
                            &crate::common::workspace_path(&shared_resources.home),
                        );
                        match crate::plugins::native_plugins::gate_load(
                            &vm_switch_dir,
                            nemesis_config::plugins_native::NativePluginId::PluginVm,
                        ) {
                            crate::plugins::native_plugins::GateOutcome::DisabledBySwitch => {
                                info!(
                                    "[Gateway] plugin-vm 显示插件开关关闭（config.plugin.native.json），跳过装载"
                                );
                            }
                            // 穷尽性臂：DefaultOff 仅纯轨 gate_load_pure 可产
                            // （键缺席=无用户意志→签名锚定缺省不装）；typed 轨
                            // gate_load→signature_matrix 只产 Allow/Blocked。
                            // CI 默认面不编 vm-display 块 → 本臂此前漏写直到
                            // release 构建才炸（BUG-20261213-012，E0004）。
                            crate::plugins::native_plugins::GateOutcome::DefaultOff => {}
                            crate::plugins::native_plugins::GateOutcome::BlockedBySignature(
                                reason,
                            ) => {
                                warn!("[Gateway] plugin-vm 显示插件签名策略拦截：{reason}");
                            }
                            crate::plugins::native_plugins::GateOutcome::Allow { .. } => {
                                match crate::plugins::vm_display_loader::load_plugin_vm(
                                    std::sync::Arc::clone(&vm_sup),
                                    &shared_resources.workspace_dir(),
                                ) {
                                    crate::plugins::vm_display_loader::LoadOutcome::Absent => {}
                                    crate::plugins::vm_display_loader::LoadOutcome::Loaded {
                                        listen_port,
                                    } => {
                                        info!(
                                            "[Gateway] plugin-vm 显示插件装载成功：127.0.0.1:{listen_port}"
                                        );
                                    }
                                    crate::plugins::vm_display_loader::LoadOutcome::Rejected(
                                        reason,
                                    ) => {
                                        warn!("[Gateway] plugin-vm 装载被拒：{reason}");
                                    }
                                }
                            }
                        }
                    }
                    // estop 断连挂点：急停触发 → 全部显示会话立即断连
                    // （与 PTY estop kill 同款纪律；watcher 断 = gateway
                    // 停机 → 插件 display_free 收尾——幂等，缺席 no-op）。
                    #[cfg(feature = "vm-display")]
                    {
                        let estop = shared_resources.estop.clone();
                        tokio::spawn(async move {
                            let mut rx = estop.subscribe();
                            while rx.changed().await.is_ok() {
                                if *rx.borrow() {
                                    nemesis_web::vm_display::disconnect_all_for_estop();
                                }
                            }
                            // estop watch sender 全 drop = gateway 停机路径。
                            crate::plugins::vm_display_loader::shutdown_plugin_vm();
                        });
                    }
                }
                // PTY estop kill 挂点：会话任务的自醒
                // （select 循环内 watch 订阅）在 socket.send().await（客户端
                // TCP 背压——网络挂起/浏览器休眠是常态）期间不被轮询，
                // stalled client 会话的自醒杀不掉，必须宿主侧直杀（与上方
                // vm-display 同款纪律；terminal 与 vm 独立 feature，同级放置）。
                #[cfg(feature = "terminal")]
                {
                    let estop = shared_resources.estop.clone();
                    // BUG-20261220-005：订阅先于 spawn 同步完成（watch send
                    // 零订阅者时值不落——家族纪律 background_registry.rs
                    // BUG-20261205-004 同款）+ AtomicBool 兜底（接线时已
                    // engaged 也杀既有会话；kill_all_sessions 幂等，新连接
                    // 另有 /ws/pty 入口闸拒绝）。
                    let mut estop_rx = estop.subscribe();
                    tokio::spawn(async move {
                        if estop.is_engaged() {
                            let _ = nemesis_web::pty::kill_all_sessions();
                        }
                        while estop_rx.changed().await.is_ok() {
                            if *estop_rx.borrow() {
                                let _ = nemesis_web::pty::kill_all_sessions();
                            }
                        }
                    });
                }
                // workflow 引擎 estop 联动挂点（A 批批 4）：急停触发 → 引擎
                // 全部 Running/Waiting 执行取消（落 Cancelled 终态）；释放不
                // 动作——被取消的执行不自动复活，显式 resume 才续（诚实终态）。
                #[cfg(feature = "workflow")]
                crate::flow::workflow_secure_executor::spawn_estop_watcher(
                    &workflow_engine,
                    &shared_resources.estop,
                );
                // WSAPI agents.* 同点接线（同一 Manager 实例；web 侧 trait
                // + 槽，实现落本 crate——依赖方向 nemesisbot→nemesis-web）。
                // 先注入 loop manager 再装 bridge（bridge 的
                // loop_for_agent/send_to_agent 委托它；与项目 manager 同款
                // 共享主 loop 的 SessionStore Arc，会话隔离靠 session_key）。
                let loops_mgr =
                    std::sync::Arc::new(crate::agents::loop_manager::AgentLoopManager::new(
                        std::sync::Arc::clone(&shared_resources),
                        loops_db,
                        agent_loop
                            .session_store()
                            .cloned()
                            .expect("main agent loop must carry a session store"),
                    ));
                mgr.set_loop_manager(loops_mgr);
                let bridge: std::sync::Arc<dyn nemesis_web::handlers::agents::AgentsBridge> =
                    mgr.clone();
                nemesis_web::handlers::agents::install_agents_bridge(bridge);
                // 交付账本 WSAPI 同点接线（deliveries.*
                // 查询/裁决面；审计插件槽惰性取法同 cluster_init 回闭——
                // 此刻槽还空着，回调执行时 get() 解析）。
                #[cfg(feature = "security")]
                crate::delivery::delivery_ledger::DeliveryLedgerBridge::install(
                    std::sync::Arc::clone(&deliveries_db),
                    Some(ctx.outbound_dlp_slot.clone()),
                );
                #[cfg(not(feature = "security"))]
                crate::delivery::delivery_ledger::DeliveryLedgerBridge::install(
                    std::sync::Arc::clone(&deliveries_db),
                );
                // 项 C：通知账本 db 同点注入（sweeper 每 tick
                // 惰性读槽；钩子记账复用同一 Arc<TaskDb>）。
                crate::notify::install_notify_db(std::sync::Arc::clone(&deliveries_db));
                // 交付发布：发布桥同点接线（交付
                // 账本查询面同款依赖反转；缺 board/security/connectors 任一
                // feature = 发布面不装配，WSAPI delivery.publish 诚实报
                // 「桥未装配」）。三 feature 同闸（board+security+connectors）。
                // BUG-20261202-001：cfg 闸只保证编译期 feature，board_store 是
                // 运行期 Option——board.db 打开失败（损坏/锁死/权限）时 ctx 降级
                // 为 None（"board.* disabled"）继续 boot，此处 expect 会把降级态
                // 打成 panic 拒启。缺席 = 跳过装配 + warn，同「桥未装配」语义。
                #[cfg(all(feature = "board", feature = "security", feature = "connectors"))]
                if let Some(publish_board_store) = board_store.clone() {
                    crate::board::publish::install(
                        std::sync::Arc::clone(&deliveries_db),
                        publish_board_store,
                        std::sync::Arc::clone(&agent_loop),
                        home.join("workspace"),
                    );
                } else {
                    warn!(
                        "[Gateway] 交付发布桥不装配：board_store 不可用（board.db 打开失败已降级）——delivery.publish 将诚实报「桥未装配」"
                    );
                }
                // 节点宣告带 agent 清单：provider 闭包每次现读实体
                // 注册表（UDP announce / TCP 探针回退 / get_info 三路同源），
                // 运行期建删 agent 无需回写或重启。cluster 关 = 不装（roster
                // 缺位与 professions 同语义：对端看到空清单=未宣告）。
                // state 现读常驻监督器槽位——存活 → `running`，否则
                // 回记录生命周期态（active/provisioning/failed）。闭包捕获
                // supervisor Arc（manager 级单例，与 SharedResources 同寿）。
                #[cfg(feature = "cluster")]
                if let Some(cluster) = cluster_arc_ref.as_ref() {
                    let mgr_for_roster = mgr.clone();
                    let runtime_for_roster = shared_resources.agent_runtime.clone();
                    cluster.set_agent_roster_provider(Some(std::sync::Arc::new(move || {
                        let running: std::collections::HashSet<String> = runtime_for_roster
                            .as_ref()
                            .map(|rt| {
                                rt.slot_states()
                                    .into_iter()
                                    .filter(|s| s.alive)
                                    .map(|s| s.agent_id)
                                    .collect()
                            })
                            .unwrap_or_default();
                        mgr_for_roster
                            .list()
                            .unwrap_or_default()
                            .into_iter()
                            .map(|r| nemesis_cluster::types::AgentAnnouncement {
                                state: roster_state(&running, &r.agent_id, &r.status),
                                agent_id: r.agent_id,
                                name: r.name,
                                kind: r.kind,
                                tier: r.tier,
                            })
                            .collect()
                    })));
                }
                info!("[Gateway] agent 实体注册表 armed (tasks.db agents 表)");
            }
            Err(e) => {
                error!(
                    "[Gateway] tasks.db unavailable, agent 实体注册表关闭（agents.* WSAPI 将诚实报错）: {e}"
                );
            }
        }
    }

    // 时序返工（项目 home 收编真机 E2E）：项目 loop 启动
    // 落在 agents seed（ensure_main + 项目镜像批量 sync + install_manager）
    // 之后——此前 start_all 在 seed 之前跑，boot 期所有项目 loop 恒
    // agent_home=None（from_project 查全局槽必然落空），home 五面整体
    // 静默降级。tasks.db 打不开时也照常 start_all（诚实降级：loop 照建，
    // home 面缺席不拒建，与 from_project 语义一致）。
    projects_manager.start_all();

    // ---：运行账本漏斗安装（runs/attempts 进生产调度）---
    // 第五条独立连接（多连接 WAL 是既定形态）。装上后 board 派发 / cron
    // 触发 / workflow 执行经 nemesis-taskstore::ledger 记账（集群任务的
    // runs 行由 SqliteTaskStore 适配器既有落盘，账本只补 attempts 归因）。
    // 装失败 = 账本关闭（生产调度照常，仅丢记账），warn 留痕不炸启动。
    // 顺带启动 sweep：上一进程遗留的未收口 cron 触发诚实标
    // failed("gateway restart")（board/cluster/workflow 在途 run 由各自
    // 生产收口路径负责，重启不等于死亡——见 ledger 模块头「诚实边界」）。
    {
        match nemesis_taskstore::TaskDb::open(&nemesis_path::resolve_tasks_db_path_in_workspace(
            &shared_resources.workspace_dir(),
        )) {
            Ok(db) => {
                if let Err(e) = nemesis_taskstore::ledger::install(db) {
                    warn!("[Gateway] run ledger 重复安装（保持既有实例）: {e}");
                } else {
                    let swept = nemesis_taskstore::ledger::sweep_restart_orphans_installed();
                    if swept > 0 {
                        info!("[Gateway] run ledger 启动 sweep: 归位 {swept} 条重启孤儿");
                    }
                    info!("[Gateway] run ledger armed (tasks.db; board/cron/workflow 记账)");
                }
            }
            Err(e) => {
                warn!("[Gateway] tasks.db unavailable, run ledger 关闭（调度照常，仅丢记账）: {e}");
            }
        }
    }

    // Step 10: Wire up WebServer (created early for WebChannel injection)
    web_server.set_message_bus(bus.clone());
    // 入站过滤链（项目会话历史修复）：web 咽喉点在
    // bus.publish_inbound 前过链，链上过滤器可就地拦截应答。首个过滤器
    // = HistoryFilter（history 只读查询不再依赖任何 agent loop 的存亡/
    // 忙闲）。未来谁想拦什么，谁构造 FilterChain 往里注册即可（框架见
    // nemesis-bus filter 模块）。
    {
        let inbound_chain: std::sync::Arc<
            nemesis_bus::FilterChain<nemesis_types::channel::InboundMessage>,
        > = std::sync::Arc::new(nemesis_bus::FilterChain::new());
        inbound_chain.attach(std::sync::Arc::new(
            nemesis_web::history_filter::HistoryFilter::new(bus.clone()),
        ));
        tracing::info!(
            filters = ?inbound_chain
                .list()
                .iter()
                .map(|(n, p)| format!("{n}@{p}"))
                .collect::<Vec<_>>(),
            "[Gateway] 入站过滤链已装配（{} 个过滤器）",
            inbound_chain.list().len()
        );
        web_server.set_inbound_filter_chain(inbound_chain);
    }
    web_server.set_model_info(
        &model_name,
        &resolution.api_base,
        !resolution.api_key.is_empty(),
    );

    // Wire streaming provider for SSE chat endpoint + persona generation.
    //
    // 协议感知装配（B 根修）：此前这里固定构造裸 HttpProvider（只讲
    // OpenAI wire /chat/completions）——主模型切 anthropic 协议（如 CC Switch +
    // glm-5.3-flash）后，persona 生成与 /api/chat/stream 把请求打到错误端点全灭，
    // 且 CC Switch 对 OpenAI 路径回 200 包装错误 → 空响应静默成功（人格生成
    // 0.4s 假失败根因）。改走与主 loop 同源的 factory（同一 resolution +
    // protocol）：anthropic → AnthropicProvider（含流式）、openai → HttpCompat；
    // CLI 型 provider 流式未实现会诚实报「不支持」。超时不再写死 120s，与 P3A
    // 全 lane 统一口径（per-model timeout_secs，缺省 600s）。
    {
        let streaming_factory_cfg = nemesis_providers::factory::FactoryConfig {
            proxy: resolution.proxy.clone(),
            stream_mode: resolution.stream_mode.clone(),
            cache_breakpoints: resolution.cache_breakpoints,
            extra_body: resolution.extra_body.clone(),
            llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
            api_key: resolution.api_key.clone(),
            api_base: resolution.api_base.clone(),
            workspace: home.join("workspace").to_string_lossy().to_string(),
            connect_mode: resolution.connect_mode.clone(),
            protocol: resolution.protocol.clone(),
            timeout_secs: resolution.timeout_secs,
            account_id: String::new(),
            headers: std::collections::HashMap::new(),
        };
        // 双击直启 goal：装配失败装 NullProvider（SSE 流诚实报「未配置模型」），
        // 不再留空槽——空槽的报错形态对双击新用户是二级谜语。
        let (raw_streaming_provider, streaming_warn) =
            nemesis_providers::factory::create_provider_or_null(&streaming_factory_cfg);
        // 默认跟随 wrapper（方案A）：SSE/persona 传的是
        // AppState.model_name（活槽文本，热切会更新）——wrapper 判据同时
        // 比对捕获名与当前名（见 default_slot::route），否则换型后的新名
        // 会被误判成钉扎、继续打旧 provider（「旧 provider + 新模型名」
        // 跨厂商错配）。
        let streaming_provider = nemesis_providers::default_slot::default_following(
            raw_streaming_provider,
            &resolution.model_name,
            &streaming_factory_cfg.llm_ref,
        );
        web_server.set_streaming_provider(streaming_provider);
        if let Some(e) = streaming_warn {
            warn!(
                "[Gateway] Streaming provider assembly failed — SSE/persona lane degraded (NullProvider): {}",
                e
            );
        } else {
            info!(
                "[Gateway] Streaming provider configured (protocol-aware) for /api/chat/stream + persona"
            );
        }
    }

    info!(
        "[Gateway] Web server created for {}:{}",
        web_bind_host, web_port
    );

    // Inject agent service into web server for start/stop control
    web_server.set_agent_service(agent_adapter.clone());
    info!("[Gateway] Agent service injected into web server");

    // Inject global e-stop state so /api/internal can trigger/release/query it
    // (EstopState is a thread-safe Arc<AtomicBool+watch>; the web handler
    // mutates it directly — no mpsc round-trip needed, and status returns live).
    web_server.set_estop(shared_resources.estop.clone());
    info!("[Gateway] E-stop state injected into web server");

    // 急停审计钩子（BUG-20261118-096）：触发/释放落 Merkle 审计链——急停
    // 是最高级安全动作，此前只有 tracing::info（日志可改不算留痕）。闭包
    // 持 SecurityPlugin 真身走 append_direct_audit_event（非工具管线直接
    // 记账先例：cluster_support/delivery_ledger/selfupdate）；审计链未启用
    // 时 append 静默返回 None，闭包自身 WARN 诚实降级（rewind force 同族
    // 先例为逐事件 WARN；BUG-20261222-010 纠正原「内部已 warn」虚报 +
    // debug 级降级不可见）。托盘入口不走此钩子（回调闭包在 run_runtime 直记）。
    #[cfg(feature = "security")]
    if let Some(plugin) = agent.security_plugin.clone() {
        let hook: nemesis_web::handlers::estop::EstopAuditHook = std::sync::Arc::new(
            move |operation: &str, source: &str| {
                let reason = if operation == "engage" {
                    "e-stop engaged (kill switch: freeze all agent activity)"
                } else {
                    "e-stop released (agent activity resumes)"
                };
                if plugin
                    .append_direct_audit_event(
                        "estop",
                        "kill_switch",
                        "system",
                        source,
                        "gateway",
                        "allow",
                        reason,
                    )
                    .is_none()
                {
                    tracing::warn!(
                        "[Gateway] estop audit chain disabled or append failed; engage/release leave only rotating text logs (no tamper-evident trail) — enable audit_chain_enabled in config.security.json"
                    );
                }
            },
        );
        web_server.set_estop_audit(hook);
        info!("[Gateway] E-stop audit hook injected into web server");
    }

    // 投诉举报通道审计钩子（国标 6.4 批 3，`compliance` 门控）：submit/
    // resolve/config_set 落 Merkle 审计链——投诉受理与处置是服务义务动作，
    // 台账之外须有防篡改留痕。estop hook 同款形态（闭包持 SecurityPlugin
    // 真身走 append_direct_audit_event）；未注入/审计链未启用 = tracing
    // 兜底诚实降级（投诉受理本身不受影响）。
    #[cfg(all(feature = "compliance", feature = "security"))]
    if let Some(plugin) = agent.security_plugin.clone() {
        let hook: nemesis_web::handlers::feedback::FeedbackAuditHook = std::sync::Arc::new(
            move |action: &str, detail: &str| {
                let reason = format!("feedback channel {action}: {detail}");
                if plugin
                    .append_direct_audit_event(
                        "feedback",
                        "feedback_channel",
                        "user",
                        "dashboard",
                        "gateway",
                        "allow",
                        &reason,
                    )
                    .is_none()
                {
                    tracing::debug!(
                        "[Gateway] feedback audit event not recorded (chain disabled or append failed); tracing fallback only"
                    );
                }
            },
        );
        nemesis_web::handlers::feedback::set_audit_hook(hook);
        info!("[Gateway] feedback audit hook injected into web server");
    }

    // 项1（质变级能力开发计划 2026-11-16）：事件驱动唤醒——EventWatchManager
    // 构造 + 观测快照注入 + 泵启动（EventsView 同点接线）。规则文件
    // <workspace>/config/events.json（mtime 热重载，解析失败保留旧规则）；
    // 注入复用 web_approval 续行注入器的 bus 先例（channel "web" sender
    // "system"，会话在位检查 chat_log_exists 在注入器内做——会话已删=
    // 诚实失败留痕不造假投递）；estop 冻结在 manager 侧判定（冻结期
    // pending 诚实丢弃，release 恢复积累）。放 security 块之外：事件源与
    // 安全中间件无依赖（裁剪组合下独立工作）。时序：agent loop 此刻已
    // 订阅 bus（「loop 订阅 bus → web bind」不变量），泵注入不会掉进
    // 无人订阅窗口。JoinHandle detach（gateway 生命周期任务，停机随
    // runtime 收敛——bus sender drop → pump channel 关闭即退）。
    #[cfg(feature = "events")]
    {
        let bus_for_events = bus.clone();
        let conv_router_for_events = conv_router.clone();
        let estop_for_events = std::sync::Arc::clone(&shared_resources.estop);
        let events_rules_path = shared_resources
            .workspace_dir()
            .join("config")
            .join("events.json");
        let injector = events_injector(bus_for_events, conv_router_for_events);
        let events_mgr = nemesis_events::EventWatchManager::new(
            events_rules_path.clone(),
            injector,
            std::sync::Arc::new(move || estop_for_events.is_engaged()),
        )
        // 家族纪律（BUG-20261115-023；DI 形态同 BUG-20261119-208 nemesis-web
        // sweeper）：泵是常驻 timer-park 循环，等待点必须消费进程终态令牌
        // ——Step 24 cancel 后排空窗内不再采样不注入。
        .with_terminal_token(terminal_cancel_token().clone())
        // command 探测 cwd 锚 workspace 根（BUG-20261123-037）：探测命令
        // 相对路径按 workspace 解析，不随 gateway 部署形态（终端/托盘自启/
        // 任务计划的进程 cwd）漂移成 false-alert。
        .with_working_dir(Some(shared_resources.workspace_dir()))
        // proc 事件源（2026-11-16 事件源扩展 P1）：增量读闭包持
        // background_registry Arc——`output(id, offset)` 公开 API，零 registry
        // 侵入（泵每 ~1s 逐 proc 规则读新增字节 → 正则行匹配）。
        .with_proc_reader({
            let registry = std::sync::Arc::clone(&shared_resources.background_registry);
            std::sync::Arc::new(move |job_id: u64, offset: u64| {
                let registry = std::sync::Arc::clone(&registry);
                Box::pin(async move { registry.output(job_id, offset).await })
                    as std::pin::Pin<
                        Box<
                            dyn std::future::Future<Output = Result<serde_json::Value, String>>
                                + Send,
                        >,
                    >
            }) as nemesis_events::ProcReaderFn
        })
        // 事件载荷记录账本（2026-12-09 事件落盘批）：flush 逐条落
        // `<ws>/logs/events/{rule_id}/`，gate_result 标注闸裁决 + 「完整载荷」
        // 行指路（logs 树宿主写既有语义；TTL 清扫进 logs_sweeper Events 族）。
        .with_records_dir(
            nemesis_path::logs_dir_in_workspace(&shared_resources.workspace_dir()).join("events"),
        );
        // 泵观测快照句柄注入 web 面（P2：events.status 读泵统计/规则/在攒）。
        web_server.set_events_snapshot(events_mgr.snapshot_handle());
        // webhook 事件源提交句柄注入 web 面静态槽（HTTP POST
        // /api/events/webhook/{token} → 泵；start 前注入——路由已挂，
        // 注入前调用诚实 503）。
        nemesis_web::handlers::events_webhook::set_events_webhook(events_mgr.webhook_handle());
        let _events_pump = events_mgr.start();
        info!(
            "[Gateway] event wakeup manager armed (rules: {})",
            events_rules_path.display()
        );
    }

    // 项5（质变级能力开发计划 2026-11-16）：自配速 durable loop 驱动器。
    // 每 10s sweep 一轮 `<workspace>/loops/*.json`：sweep_loop 纯函数裁决
    // （非 active/未排程/未到期 → None；预算耗尽 → Park；到期 → Wake）→
    // 宿主执行注入与落盘。注入复用项1 同款 bus 形态（channel "web" sender
    // "system"；在场判定 session_occupied——jsonl ∥ meta 双形态，新建未
    // 发言的会话也算在场，区别于 events 的 chat_log_exists 语义）。estop
    // 冻结期 sweep 恒零动作（唤醒留到期，release 后下一轮补投——不过期
    // 不丢失）；loops 工具 wakeup 面同步拒绝（双保险）。
    // token 维：budget.max_tokens 显式配置的 loop 才查 usage 台账
    // （aggregate_session_usage 现值 − tokens_base 基线 = loop 期间消耗；
    // 基线在 loop create 时由创建方写入）。save 失败只 warn（下轮重试，
    // 最坏重复唤醒一次——唤醒消息幂等语义，计划容忍极小重复）。
    #[cfg(feature = "loop")]
    {
        let bus_for_loops = bus.clone();
        let conv_router_for_loops = conv_router.clone();
        let estop_for_loops = std::sync::Arc::clone(&shared_resources.estop);
        let loops_dir = shared_resources.workspace_dir().join("loops");
        let ds_for_loops = data_store.clone();
        let loops_dir_for_task = loops_dir.clone();
        // 家族纪律（BUG-20261115-023）：驱动器循环本体抽 run_loop_driver
        // （令牌参数化，与 run_board_change_watcher 同款测试注入口形态；
        // 注入闭包随之内迁），等待点消费进程终态令牌——cancel 后排空窗内
        // 不再扫盘/注入。
        tokio::spawn(run_loop_driver(
            loops_dir_for_task,
            bus_for_loops,
            conv_router_for_loops,
            estop_for_loops,
            ds_for_loops,
            terminal_cancel_token().clone(),
        ));
        info!(
            "[Gateway] durable loop driver armed (loops dir: {})",
            loops_dir.display()
        );
    }

    // 目标系统评估闸驱动器（feature=`goals`）：订阅 bus outbound（带会话
    // 键的终局回复 = turn 结束）+ AgentEvent（ToolStarted 工具名累积）；
    // 评估闸 LLM 独立评审 goal.md → DONE 落状态（唯一 done 出口）/
    // CONTINUE 注入 goal 轮（bus 入站，durable loop 注入同款形态）。裁决
    // 逻辑单一真相源在 nemesis-goals crate；estop 冻结期评估跳过（goal
    // 状态不动）。agent_event_tx 缺席（装配形态变体）= 空 channel 的
    // sender 刻意 forget 保活（rx 永远收不到事件但不 Closed——工具名
    // 材料缺失是诚实降级，watcher 不退）。
    #[cfg(feature = "goals")]
    {
        let bus_for_goals = bus.clone();
        let estop_for_goals = std::sync::Arc::clone(&shared_resources.estop);
        let ws_for_goals = shared_resources.workspace_dir();
        let loop_ref_for_goals = ctx.board_moderator_loop.clone();
        let event_rx_for_goals = shared_resources
            .agent_event_tx
            .as_ref()
            .map(|tx| tx.subscribe())
            .unwrap_or_else(|| {
                let (tx, rx) =
                    tokio::sync::broadcast::channel::<nemesis_types::agent::AgentEvent>(1);
                std::mem::forget(tx); // 保活防 Closed → watcher 提前退出
                rx
            });
        crate::goals::goals_engine::spawn_goals_engine(
            bus_for_goals,
            loop_ref_for_goals,
            estop_for_goals,
            ws_for_goals,
            event_rx_for_goals,
            conv_router.clone(),
        );
        info!("[Gateway] goals evaluation engine armed");
    }

    // 天工知识库引擎装配（2026-12-03 计划 B2）：引擎进程级单例 + 动态
    // loop 槽调用器（agent 重启跟随最新 loop）+ SSE 泵（tiangong_event，
    // Dashboard 天工页实时进度）+ WSAPI 面注入（模块级 OnceLock 槽）。
    // 引擎 drop（gateway 停机）→ 泵自然退出，无常驻孤儿。
    #[cfg(feature = "tiangong")]
    {
        crate::tiangong::tiangong_gateway::spawn_tiangong_surface(
            ctx.board_moderator_loop.clone(),
            std::sync::Arc::clone(&shared_resources.estop),
            shared_resources.workspace_dir(),
            web_server.event_hub().clone(),
        );
        info!("[Gateway] tiangong engine armed");
    }

    // webchat 进程内通道：arm 点已上移 gateway.rs 主流程（GatewayCtx::
    // assemble 之前，2026-12-11 顺序根修）——本函数运行时 agent provider
    // 早已创建，arm 落在这里必然晚到（默认 webchat 模型启动即绑
    // NullProvider）。此处不再重复 arm；hook 与 WSAPI 槽在更早点已就位。

    // 后台进程实时输出：同一 B4 注册表 Arc 注入 web 侧
    // ——background.* WSAPI 与 agent 工具通道（background_start 等）同源，
    // 操作员在 Dashboard 看到的就是 agent 起的那些进程。
    web_server
        .set_background_registry(std::sync::Arc::clone(&shared_resources.background_registry));
    info!("[Gateway] Background process registry injected into web server");

    // EST-01/02（横扫加固）：同一 estop 实例注入看板派发族闸
    // （dispatch_issue_core 单一入口）——急停冻结全部自动/手动派发，而非
    // 只有 agent loop。board 关 = handlers::board 随 nemesis-board 退出编译
    // （desktop 形态 board 关 cluster 开：闸必须含 board）；
    // web 侧 BOARD_ESTOP 族整体 cluster 门控（消费点 dispatch 族同门），
    // 调用点闸必须含 cluster（cluster 关裁剪形态）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    {
        if nemesis_web::handlers::board::install_board_estop(shared_resources.estop.clone()) {
            info!("[Gateway] E-stop gate installed for board dispatch family");
        }
    }

    // U-A（停车现场工程）：派发/拆解侧停车档案的工作区根注入
    // （<workspace>/board/handoffs/；模块级 OnceLock，单测不装配零波及）。
    // board 关 = handlers::board 随 nemesis-board 退出编译，注入跳过。
    #[cfg(feature = "board")]
    if nemesis_workflow_core::funnel::install_handoff_workspace(home.join("workspace")) {
        info!("[Gateway] Board handoff workspace root installed");
    }

    // 插件流程扩展：宿主 flow 引擎——面板插件
    // `[[flow.template]]` 剧本推进者 + `flow://` 代答桥。board 任务库
    // （tasks.db）独立连接开（多连接 WAL 既有纪律；开失败 = 引擎不装，
    // warn 降级——面板 flow:// 绑定诚实报「流程引擎未装配」，其余零波及）。
    // 三 feature 同闸：plugins-wasm（manifest [[flow]] 段 + 代答桥，蕴含
    // security）+ board（store 面）+ connectors（connector 执行通路）。
    #[cfg(all(feature = "plugins-wasm", feature = "board", feature = "connectors"))]
    match nemesis_taskstore::TaskDb::open(&nemesis_path::resolve_tasks_db_path_in_workspace(
        &shared_resources.workspace_dir(),
    )) {
        Ok(db) => {
            // BUG-20261202-001：board_store 运行期可能 None（board.db 打开失败
            // 降级），expect 会把降级态打成 panic 拒启——缺席 = 引擎不装 + warn，
            // 与下方 tasks.db Err 臂同款「面板 flow:// 绑定诚实报未装配」语义。
            if let Some(flow_board_store) = board_store.clone() {
                let flow_engine = std::sync::Arc::new(crate::flow::flow_engine::FlowEngine::new(
                    // BUG-20261108-012 横向收尾：传动态槽（agent 重启后 flow
                    // 节点 dispatch 跟随最新 loop）。
                    ctx.board_moderator_loop.clone(),
                    flow_board_store,
                    db,
                    home.join("workspace"),
                    home.clone(),
                    shared_resources.estop.clone(),
                    shared_resources.plugin_manager.clone(),
                    #[cfg(feature = "cluster")]
                    cluster_arc_ref.clone(),
                    #[cfg(not(feature = "cluster"))]
                    (),
                ));
                flow_engine.spawn_tick_loop();
                nemesis_web::handlers::plugins_wasm::install_flow_engine_bridge(
                    std::sync::Arc::new(crate::flow::flow_engine::FlowBridge::new(flow_engine)),
                );
                info!("[Gateway] Flow engine spawned + flow:// bridge installed");
            } else {
                warn!(
                    "[Gateway] flow 引擎未装配：board_store 不可用（board.db 打开失败已降级）——面板 flow:// 绑定将诚实报「流程引擎未装配」"
                );
            }
        }
        Err(e) => {
            warn!("[Gateway] flow 引擎未装配（tasks.db 打开失败）: {e}");
        }
    }

    // inject the shared LSP manager (same Arc the LspTool registered
    // with) — Phase-2 diagnostics loop and future dashboard LSP ops read it.
    #[cfg(feature = "lsp")]
    {
        web_server.set_lsp_manager(shared_resources.lsp_manager.clone());
        info!("[Gateway] LSP manager injected into web server");
    }

    // 浏览器接管管理面注入（2026-11-15）：BrowserManager 单例移交 web 面
    //（browser.* WSAPI 投影 + Dashboard 执行单元浏览器面板；host_browser
    // 工具经 SharedResources 同源）。模块级 OnceLock 槽（同 BOARD_ESTOP
    // 裁决——AppState 字面量测试遍布全库，加字段是断点级改动）。
    #[cfg(feature = "browser")]
    if let Some(mgr) = shared_resources.browser_manager.clone() {
        nemesis_web::handlers::browser::set_browser_manager(mgr);
        info!("[Gateway] browser manager injected into web server");
    }

    // hand the tool-event receiver to the web server — its pump (spawned
    // in WebServer::start) routes events to Dashboard WS push + EventHub.
    web_server.set_agent_event_rx(agent_event_rx);
    info!("[Gateway] Agent tool-event receiver injected into web server");

    // 会话执行统计：读侧移交——sessions.stats 命令经此把 pending 增量
    // flush 落盘后读盘返回（读盘不读内存：重启后聚合器清零而持久层保留）。
    // None（headless 等无聚合器形态）= 命令诚实报错。
    if let Some(agg) = shared_resources.session_stats.clone() {
        web_server.set_session_stats(agg);
        info!("[Gateway] Session stats reader injected into web server");
    }

    // Inject the runtime CronService (so tasks.cron.* calls the live scheduler)
    // and the ConvRouter (shared with the cron fire handler for Opt 2 live
    // delivery). CronService is cloned because gateway still owns a handle to
    // start() it later; conv_router is moved (its only other reference is the
    // clone already captured in the cron fire closure).
    web_server.set_cron(cron_service.clone());
    web_server.set_conv_router(conv_router);
    info!("[Gateway] CronService + ConvRouter injected into web server");

    // Inject the managed-agent board store (board feature only; None →
    // board.* WSAPI commands report "board service not available").
    #[cfg(feature = "board")]
    if let Some(ref store) = board_store {
        // 批4-4 评论去 IPC 化：挑战入口关闭记录（gate）的机器事实迁
        // board.db `challenge_gate` 表。旧 JSON 账本
        // `<workspace>/board/challenge_chains.json` 的 `gates` 段在网关启动
        // 装配期一次性迁入——必须先于一切 gate 消费点（廉价确认段 / 受理
        // 闸 / 人工重派意图检查），本块是 board 服务的唯一装配点，早于
        // sweep / 评审 / 派发全部运行期任务。无遗留 = 零日志；单据已不
        // 存在的旧记录跳过（计数留痕）；表写入失败 = 文件段原样保留 +
        // warn（下次启动重试，gate 记录不丢；期间入口按开放处理——挑战
        // 书照常受理，只是失去重复挑战的预算护栏，不阻断评审主线）。
        match nemesis_board::migrate_legacy_gates(store.as_ref(), &shared_resources.workspace_dir())
        {
            Ok((0, _)) => {}
            Ok((migrated, skipped)) => info!(
                "[Gateway] Board challenge gates migrated into board.db (migrated={migrated}, skipped={skipped})"
            ),
            Err(e) => warn!(
                "[Gateway] Board challenge gates migration failed (legacy gates kept in challenge_chains.json, retried next start): {e}"
            ),
        }
        // 批4-5 同族：relay 轮次/挑战诱导载荷迁 board.db 表（`relay_round` /
        // `challenge_nudge`）。旧 marker 评论的机器事实（轮次锚点/载荷）在
        // 装配期一次性迁入，评论原样保留成纯历史文本。失败 = 旗标不落、
        // 下次启动重试（期间 relay 生命周期/诱导段按无账本处理——评审主线
        // 不阻断，relay 弹回走纯函数评论扫描的降级语义在迁移完成前为空表
        // 行为，即首次 UNSURE 派发照常开新轮）。
        match nemesis_board::migrate_legacy_relay_anchors(store.as_ref()) {
            Ok((0, _)) => {}
            Ok((migrated, skipped)) => info!(
                "[Gateway] Board legacy relay rounds migrated into board.db (migrated={migrated}, skipped={skipped})"
            ),
            Err(e) => warn!(
                "[Gateway] Board legacy relay rounds migration failed (retried next start): {e}"
            ),
        }
        match nemesis_board::migrate_legacy_nudges(store.as_ref()) {
            Ok((0, _)) => {}
            Ok((migrated, skipped)) => info!(
                "[Gateway] Board legacy challenge nudges migrated into board.db (migrated={migrated}, skipped={skipped})"
            ),
            Err(e) => warn!(
                "[Gateway] Board legacy challenge nudges migration failed (retried next start): {e}"
            ),
        }
        // 角色解析（goal 硬约束①：复用 NodeRole，无平行 role 字段）：
        // - cluster 启用 → 取 cluster.role()（peers.toml [node].role；
        //   from_role_str 兼容旧值 master/manager）；
        // - cluster 关闭 / cluster feature 未编译 → Coordinator。
        // role 起仅为元数据（日志/诊断展示），不门控 board 写——
        // board.db 是节点本地数据，写权限与 role 无关（见 BoardService 文档）。
        #[cfg(feature = "cluster")]
        let board_role = if cluster_should_start {
            cluster_arc_ref
                .as_ref()
                .map(|c| nemesis_types::cluster::NodeRole::from_role_str(&c.role()))
                .unwrap_or(nemesis_types::cluster::NodeRole::Coordinator)
        } else {
            nemesis_types::cluster::NodeRole::Coordinator
        };
        #[cfg(not(feature = "cluster"))]
        let board_role = nemesis_types::cluster::NodeRole::Coordinator;
        // Swarm：资产服务装配——密钥 load-or-create
        // （<workspace>/config/asset_secret.key；损坏 loud 报错不重置，
        // 重置=作废全部已签发 token）+ 资产目录 <workspace>/board/assets。
        // 齐备后本节点就是资产提供方（公开端点 /api/board/asset/{ref} 验
        // 自己的 secret），worker 产物反走同一条路。签发上下文挂 store
        // （dispatch 链全部函数持有 store，零参数蔓延）；对外基址槽 bind
        // 后 set（见下方 real_port 解析处）。
        let mut board_service = nemesis_board::BoardService::new(store.clone(), board_role);
        #[cfg(feature = "cluster")]
        match nemesis_board::asset_token::load_or_create_secret(
            &nemesis_path::resolve_asset_secret_path_in_workspace(&home.join("workspace")),
        ) {
            Ok(secret) => {
                store.set_asset_signing(nemesis_board::AssetSignContext {
                    secret: secret.clone(),
                    node_url: board_asset_url_slot.clone(),
                    // 进 bundle 的 node_id 字段（RPC 兜底寻址）。取 take()
                    // 前抢好的 cluster 副本（refs 槽已被消耗恒 None）；
                    // 缺失即非集群形态 → 空串。
                    node_id: cluster_arc_ref
                        .as_ref()
                        .map(|c| c.node_id().to_string())
                        .unwrap_or_default(),
                });
                board_service = board_service.with_asset_secret(secret).with_assets_dir(
                    nemesis_path::resolve_board_assets_dir_in_workspace(&home.join("workspace")),
                );
                info!("[Gateway] Board asset serving armed (HMAC token endpoint)");
            }
            Err(e) => warn!("[Gateway] Board asset serving disabled: {}", e),
        }
        #[cfg(not(feature = "cluster"))]
        let _ = &mut board_service;
        // Swarm 批次 E：dashboard 人工发言桥（board.channel.post → 讨论管
        // 线）。board+cluster 齐备且本节点持有 board_store（master 形态）时
        // 注入——幂等/额度/裁决与 worker 上行同一条管线（单一真相）。
        #[cfg(all(feature = "board", feature = "cluster"))]
        if let (Some(store), Some(discussion_cluster)) =
            (board_store.as_ref(), board_discussion_cluster.clone())
        {
            board_service = board_service.with_discussion(Arc::new(
                crate::board::bus::LocalDiscussionIngress {
                    deps: crate::board::bus::MasterBusDeps {
                        store: store.clone(),
                        quota: board_quota.clone(),
                        cluster: discussion_cluster,
                        moderator_loop: board_moderator_loop.clone(),
                        workspace: home.join("workspace"),
                        now_ms: Arc::new(|| chrono::Utc::now().timestamp_millis()),
                    },
                },
            ));
            info!(
                "[Gateway] Board discussion ingress armed (dashboard channel.post → nb_bus pipeline)"
            );
        }
        web_server.set_board(board_service);
        info!(
            "[Gateway] Board service injected into web server (role={})",
            board_role.as_role_str()
        );

        // ---.5: board 数据变化 watcher → SSE 广播 ---
        // 独立零写入连接轮询 `PRAGMA data_version`（只对其他连接的写敏感）：
        // WSAPI / 集群写回 / autopilot / sweep（BoardStore 自己的连接）与
        // CLI 子命令（跨进程）的每次落库都会被看见——写路径零埋点覆盖全部
        // 写入方。变化 → SSE `board-changed` → 前端各面板 200ms 防抖刷新。
        // 无 SSE 订阅者（dashboard 未开）时跳过轮询读数，空闲零成本。
        // 循环体抽 `run_board_change_watcher`（令牌参数化）：生产挂进程终态
        // 令牌（语义不变）；测试挂私有令牌——run_runtime 全链测试的 Step 24
        // 会 cancel 进程令牌（OnceLock 无复位），同进程并行的其他测试 watcher
        // 会被跨测试毒杀（pa2 干涉面根修，2026-11-16 配对复现实锤）。
        let board_db_for_watch = home.join("workspace").join("board").join("board.db");
        // 终态令牌：测试注入口优先（BUG-20261115-046 根修）——ctx 带局部
        // 令牌时 watcher 挂局部（对进程全局令牌被 run_runtime 全链测试经
        // 生产停机路径 cancel 的毒化免疫）；生产 None = 全局令牌。循环体
        // 抽 `run_board_change_watcher`（令牌参数化）：测试 pa2 回落臂可
        // 重挂同一生产循环体（跨测试毒杀干涉面根修，2026-11-16 配对复现
        // 实锤）。
        let watcher_terminal = ctx
            .terminal_cancel_override
            .clone()
            .unwrap_or_else(|| terminal_cancel_token().clone());
        tokio::spawn(run_board_change_watcher(
            board_db_for_watch,
            web_server.event_hub().clone(),
            watcher_terminal,
        ));
    }

    // Inject DataStore into web server for usage statistics API
    if let Some(ref ds) = data_store {
        web_server.set_data_store(ds.clone());
        info!("[Gateway] DataStore injected into web server");

        // ---: usage 明细变化 watcher → SSE `usage-changed` ---
        // 独立零写入连接轮询 `PRAGMA data_version`（board 同款原语）：
        // AgentLoop / workflow LLM 节点经 DataStore 自己连接的每次落库都
        // 会被看见，写路径零埋点。变化 → SSE `usage-changed` → 前端请求
        // 明细 tab 200ms 防抖静默刷新。无 SSE 订阅者（dashboard 未开）
        // 时跳过轮询读数，空闲零成本。
        // usage-store 关：watcher 模块随 SQLite 整体退出编译（无账可侦）。
        #[cfg(feature = "usage-store")]
        {
            const USAGE_CHANGE_POLL_SECS: u64 = 2;
            let usage_db_for_watch =
                nemesis_path::workspace_data_dir(&home).join("nemesisbot_data.db");
            let event_hub_for_usage = web_server.event_hub().clone();
            match nemesis_data::watcher::open_conn(&usage_db_for_watch) {
                Ok(watch_conn) => {
                    tokio::spawn(async move {
                        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(
                            USAGE_CHANGE_POLL_SECS,
                        ));
                        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        let mut last = nemesis_data::watcher::data_version(&watch_conn).ok();
                        loop {
                            // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                            // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                            if !terminal_loop_tick(terminal_cancel_token(), ticker.tick()).await {
                                break;
                            }
                            if event_hub_for_usage.subscriber_count() == 0 {
                                continue;
                            }
                            let Ok(v) = nemesis_data::watcher::data_version(&watch_conn) else {
                                continue;
                            };
                            if last != Some(v) {
                                last = Some(v);
                                event_hub_for_usage.publish(
                                    "usage-changed",
                                    serde_json::json!({ "ts": chrono::Utc::now().to_rfc3339() }),
                                );
                                tracing::debug!(
                                    "[Gateway] usage change detected (data_version={v}) → usage-changed"
                                );
                            }
                        }
                    });
                    info!("[Gateway] usage change watcher armed (poll={USAGE_CHANGE_POLL_SECS}s)");
                }
                Err(e) => {
                    warn!("[Gateway] usage change watcher disabled: {e}");
                }
            }
        }

        // ---: 保留策略 sweep（启动时 + 每 6h）---
        // config `usage` 段：retention_days=0 关闭按天清理（明细只增到
        // max_rows 上限为止）；max_rows=0 无上限。此前 rollup 逻辑从未
        // 被生产调用（只有测试），本次一并接上。
        let usage_cfg = cfg.usage.clone().unwrap_or_default();
        let ds_for_sweep = ds.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(6 * 3600));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            // interval 首个 tick 立即返回 = 启动时先跑一次。
            loop {
                // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再
                // re-park timer（家族纪律见 shutdown.rs 模块文档）。
                if !terminal_loop_tick(terminal_cancel_token(), ticker.tick()).await {
                    break;
                }
                let max_rows = (usage_cfg.max_rows > 0).then_some(usage_cfg.max_rows);
                // BUG-20261125-002：月预算窗口保护——月保险丝只查明细表，
                // sweep 删窗内明细 = 漏计 fail-open。每次 tick 重算月窗起点
                // （长驻进程跨月正确）；DST 间隙 = None = 不豁免（与预算闸
                // 窗口不可判定放行两侧一致地诚实降级）。
                let min_keep = nemesis_data::month_start_unix_secs(chrono::Local::now());
                if let Err(e) = ds_for_sweep.retention_sweep(
                    (usage_cfg.retention_days > 0).then_some(usage_cfg.retention_days),
                    max_rows,
                    min_keep,
                ) {
                    warn!("[Gateway] usage retention sweep failed: {e}");
                }
            }
        });
        info!(
            "[Gateway] usage retention sweep armed (retention_days={}, max_rows={})",
            usage_cfg.retention_days, usage_cfg.max_rows
        );
    }

    // Inject MemoryManager into web server for runtime vector store control
    #[cfg(feature = "memory")]
    {
        if let Some(mgr) = memory_manager_for_web {
            web_server.set_memory_manager(mgr);
            info!("[Gateway] MemoryManager injected into web server");
        }
    }

    // Inject Forge into web server for runtime start/stop control
    #[cfg(feature = "forge")]
    {
        if let Some(forge) = forge_for_web.as_ref() {
            web_server.set_forge(forge.clone());
            info!("[Gateway] Forge instance injected into web server");
        }
    }

    // Inject Cluster into web server for dashboard data queries
    #[cfg(feature = "cluster")]
    {
        if let Some(ref adapter) = cluster_adapter {
            web_server.set_cluster(adapter.cluster().clone());
            info!("[Gateway] Cluster instance injected into web server");

            // Initialize cluster log writer for structured JSONL logging.
            // try_ 幂等变体：同一进程内第二次 run()（in-process 测试复跑网关）
            // 不再 panic "called more than once"；生产单 gateway 每进程只走一次，
            // 行为不变。
            let cluster_log_dir = home.join("workspace/logs/cluster_logs");
            if nemesis_cluster::cluster_log::try_init_cluster_log(&cluster_log_dir) {
                info!(
                    dir = %cluster_log_dir.display(),
                    "[ClusterLog] Initialized"
                );
            } else {
                info!("[ClusterLog] Already initialized in this process — reusing existing writer");
            }

            // Inject cluster lifecycle service for start/stop control
            web_server.set_cluster_service(
                adapter.clone() as Arc<dyn nemesis_services::bot_service::LifecycleService>
            );
            // Inject cluster log directory for JSONL log reader
            web_server.set_cluster_log_dir(cluster_log_dir.to_string_lossy().to_string());
            info!("[Gateway] Cluster service and log dir injected into web server");

            // Bridge cluster log events → SSE EventHub for real-time Dashboard updates.
            // Every cluster log entry (task_submitted, rpc_call, node_online, etc.) is forwarded
            // to connected SSE clients via the EVENT_CLUSTER_EVENT channel.
            let event_hub = web_server.event_hub().clone();
            nemesis_cluster::cluster_log::set_cluster_log_hook(Arc::new(move |event, data| {
                event_hub.publish(
                    nemesis_web::events::EVENT_CLUSTER_EVENT,
                    serde_json::json!({
                        "event": event,
                        "data": data,
                    }),
                );
            }));
            info!("[Gateway] Cluster log → SSE EventHub bridge connected");
        }
    }

    // QUIC 中继插件句柄注入 web 面（QUIC 插件化）：WSAPI quic.relay.*/
    // registry.members 经同一句柄代理插件调用（解耦——与集群
    // 注入互不依赖，集群未装配中继面照常可用）。句柄是 fn 指针 Copy——
    // 直接解引用值拷贝。插件未装载（文件缺席/拒载）= web 面保持 None
    // （handler 诚实降级 not loaded，不注入假句柄）。
    if let Some(handle) = crate::plugins::roaming_plugin_loader::plugin_handle() {
        web_server.set_roaming_plugin(*handle);
        info!("[Gateway] plugin_roaming handle injected into web server");
    }

    // 中继配置刷新钩子（快照缺口 BUG 修复，2026-11-15 档案）：quic.relay.enable
    // 开关拉起前把盘上最新 relay 段重灌插件快照（init 幂等重入）——否则页面
    // 保存的 token/端口/TLS 对 roaming_start 永远不可见（快照定格于网关启动）。
    // 钩子闭包内诚实 no-op：插件未装载时 refresh_roaming_config 回 Ok（开关
    // 保持落盘-only 行为）；OnceLock 首写为准，网关进程内只注入一次。
    let relay_refresh_cfg = crate::common::quic_config_path(&home);
    nemesis_web::handlers::quic::set_relay_config_refresh(std::sync::Arc::new(move || {
        crate::plugins::roaming_plugin_loader::refresh_roaming_config(&relay_refresh_cfg)
    }));

    // ---- 邮件基础设施：WSAPI 句柄 + notify/audit 消费面 + 通知钩子 ----
    // 句柄注入（roaming 同款——句柄 fn 指针 Copy，直接解引用值拷贝；未装载
    // = web 面保持 None，mail.* 命令诚实报「插件未装载」）。
    if let Some(handle) = crate::plugins::mail_plugin_loader::plugin_handle() {
        web_server.set_mail_plugin(*handle);
        info!("[Gateway] plugin_mail handle injected into web server");
    }
    // 热装载闭包 + 未装载探针（2026-11-20 热装载通路；quic relay
    // `set_relay_config_refresh` 同款注入反转先例——loader 在宿主 crate，
    // nemesis-web 依赖方向够不到）。config_set 保存 enabled=true 且未装载时
    // handler 经 spawn_blocking 调闭包完成 load → server_start → web 热槽
    // 写入全链（勾选即用，不等重启）。闭包同步形态：spawn_blocking 线程内
    // 不能进 tokio async——server_start 直调同步 FFI（插件内 block_on 自有
    // runtime，与装配点 async 版 `mail_server_start` 同一插件导出）。
    // cfg 门控：注入目标 nemesis_web::handlers::mail 是 feature 门控模块
    // （裁 mail feature 的定制构建本段整体消失，loader 恒编译不受影响）。
    #[cfg(feature = "mail")]
    {
        let mail_home = home.clone();
        let mail_cfg_dir =
            nemesis_path::workspace_config_dir(&crate::common::workspace_path(&home));
        nemesis_web::handlers::mail::set_mail_hot_loader(std::sync::Arc::new(move || {
            match crate::plugins::mail_plugin_loader::load_mail_plugin(&mail_home, &mail_cfg_dir) {
                crate::plugins::mail_plugin_loader::MailLoadOutcome::Loaded => {
                    let Some(h) = crate::plugins::mail_plugin_loader::plugin_handle() else {
                        return Err("装载后句柄缺席（内部竞态）".to_string());
                    };
                    let raw = h
                        .server_start("{}")
                        .map_err(|e| format!("mail 服务端启动失败（SMTP/POP3 面）: {e}"))?;
                    let v: serde_json::Value = serde_json::from_str(&raw)
                        .map_err(|e| format!("server_start 返回非 JSON: {e}（raw={raw}）"))?;
                    if v.get("ok").and_then(|b| b.as_bool()) == Some(false) {
                        let code = v
                            .get("err_code")
                            .and_then(|c| c.as_str())
                            .unwrap_or("unknown");
                        let msg = v.get("err_msg").and_then(|m| m.as_str()).unwrap_or("");
                        return Err(format!("mail 服务端启动失败：[{code}] {msg}"));
                    }
                    // 落 web 热槽（handlers::mail 读两槽合流）——mail.* 即刻可用。
                    nemesis_web::handlers::mail::set_mail_plugin_slot(*h);
                    // agent 工具面热同步（2026-11-20 第二批）：loop 构造期
                    // handle 缺席未注册 mail 工具时补注册（hook 未注入 =
                    // 非 gateway 形态，静默略过）。句柄已落 loader 槽是本臂
                    // 前置事实（上面 Some 检查过），注册判定无需重查。
                    crate::mail::mail_tool::notify_tool_sync();
                    info!(
                        "[Gateway] plugin_mail 热装载完成（server_start + 热槽写入 + 工具面同步）"
                    );
                    Ok(())
                }
                crate::plugins::mail_plugin_loader::MailLoadOutcome::Absent => {
                    Err("plugin_mail DLL 缺席（exe 旁 plugins/ 目录无 plugin_mail 库）".to_string())
                }
                crate::plugins::mail_plugin_loader::MailLoadOutcome::DisabledBySwitch => Err(
                    "本地插件库开关停用（config.plugin.native.json 的 plugin_mail 键已关闭）"
                        .to_string(),
                ),
                crate::plugins::mail_plugin_loader::MailLoadOutcome::Rejected(reason) => {
                    Err(format!("装载被拒：{reason}"))
                }
            }
        }));
        // 已装载态配置刷新闭包（保存即生效通路；roaming `set_relay_config_refresh`
        // 同款注入反转——init 幂等重入只刷内存快照）。config_set 已装载分支经
        // 此把盘上新配置灌进运行中插件，再 server_start 重启面生效；闭包未注入
        // （非 gateway 形态/feature 裁剪）= 诚实回落重启语义 note。
        let mail_refresh_home = home.clone();
        nemesis_web::handlers::mail::set_mail_config_refresh(std::sync::Arc::new(move || {
            crate::plugins::mail_plugin_loader::refresh_mail_config(&mail_refresh_home)
        }));
        // 未装载精确原因探针（status hint 数据源；四态与装配点 log 同口径，
        // 恒含「mail 插件未装载」前缀——IT mail_ws 契约断言该子串）。已装载
        // = None（status 走句柄面，不产生 hint）。
        let probe_home = home.clone();
        let probe_cfg_dir =
            nemesis_path::workspace_config_dir(&crate::common::workspace_path(&home));
        nemesis_web::handlers::mail::set_mail_unloaded_probe(std::sync::Arc::new(move || {
            if crate::plugins::mail_plugin_loader::plugin_handle().is_some() {
                return None;
            }
            if !crate::plugins::mail_plugin_loader::mail_enabled(&probe_home) {
                return Some(
                    "mail 插件未装载：总闸未开（邮箱页 ⚙ 配置勾选启用，或 config.mail.json 设 enabled=true；若已设仍提示，查文件 JSON 语法——解析失败按未配置处理，日志有 WARN 留痕）"
                        .to_string(),
                );
            }
            if !nemesis_config::plugins_native::load_enabled(
                &probe_cfg_dir,
                nemesis_config::plugins_native::NativePluginId::PluginMail,
            ) {
                return Some(
                    "mail 插件未装载：本地插件库开关停用（config.plugin.native.json 的 plugin_mail 键已关闭）"
                        .to_string(),
                );
            }
            if !crate::plugins::mail_plugin_loader::mail_plugin_present() {
                return Some(
                    "mail 插件未装载：plugin_mail DLL 缺席（exe 旁 plugins/ 目录）".to_string(),
                );
            }
            Some("mail 插件未装载：装载失败（启动或热装载时被拒，详见网关日志）".to_string())
        }));
        // agent 工具面热同步 hook（2026-11-20 第二批；wasm ToolSync hook
        // 同款形态）：热装载闭包 Loaded 臂经 `notify_tool_sync` 触发——把
        // mail 工具补注册进当前 AgentLoop 注册表（loop 构造期 handle 缺席
        // 未注册的补偿）。捕获 adapter（与 AppState 同一 Arc），`current()`
        // 每次解析最新 loop——agent 重启自动跟进；None = 停机窗口，重启
        // 路径 agent_factory 注册段按装载态拉起，通知丢弃是诚实降级。
        let adapter_for_mail = agent_adapter.clone();
        crate::mail::mail_tool::set_tool_sync_hook(std::sync::Arc::new(move || {
            let Some(loop_arc) = adapter_for_mail.current() else {
                tracing::warn!("[Mail] tool sync skipped (loop stopped)");
                return;
            };
            crate::mail::mail_tool::sync_mail_tool_into_loop(&loop_arc);
        }));
        info!("[Gateway] mail hot-loader + unloaded-probe closures injected");
    }
    // notify 槽：SMTP 落信 → SSE `mailbox.updated`（邮件页实时刷新）；发信
    // 回执 → `mail.sent`。publish_global_event 跨 crate 全局口——EventHub
    // 未装配（relay 纯中继形态）时静默跳过，闸内消费面零感知。
    crate::plugins::mail_plugin_loader::set_notify_in_sink(std::sync::Arc::new(
        |meta_json: &str| {
            let data: serde_json::Value = serde_json::from_str(meta_json)
                .unwrap_or_else(|_| serde_json::json!({ "raw": meta_json }));
            nemesis_web::chat_event_log::publish_global_event("mailbox.updated", data);
        },
    ));
    crate::plugins::mail_plugin_loader::set_notify_sent_sink(std::sync::Arc::new(
        |result_json: &str| {
            let data: serde_json::Value = serde_json::from_str(result_json)
                .unwrap_or_else(|_| serde_json::json!({ "raw": result_json }));
            nemesis_web::chat_event_log::publish_global_event("mail.sent", data);
        },
    ));
    // audit 槽：插件审计事件 → 安全审计链（estop audit hook 同款 append 直记
    // ——非工具管线记账先例；链未启用 = append 返回 None，debug 留痕）。
    // 槽未注入 = loader 侧 tracing 兜底（事件不丢形态）。
    #[cfg(feature = "security")]
    if let Some(plugin) = agent.security_plugin.clone() {
        crate::plugins::mail_plugin_loader::set_audit_sink(std::sync::Arc::new(
            move |event: &str, detail: &str| {
                if plugin
                    .append_direct_audit_event(
                        event,
                        "plugin_mail",
                        "system",
                        "plugin",
                        detail,
                        "allow",
                        "mail infrastructure plugin event",
                    )
                    .is_none()
                {
                    tracing::debug!(
                        "[Gateway] mail audit event not recorded (chain disabled); tracing fallback only"
                    );
                }
            },
        ));
        info!("[Gateway] plugin_mail audit sink connected to security chain");
    }
    // 通知钩子安装（estop 急停通知 + board 预算熔断通知；config.mail.json
    // notify 段白名单驱动，缺省静默）+ estop watch 订阅任务（CLI/托盘/
    // Dashboard/WSAPI 四入口全走同一 EstopState——watch 即全覆盖；estop 中
    // 照发——邮件基础设施不是 agent 活动面，契约注释同文；release 只改
    // watch 值不重发，闸在 *borrow() 判 true）。
    crate::mail::mail_notify::install(&home);
    let mut estop_mail_rx = shared_resources.estop.subscribe();
    tokio::spawn(async move {
        while estop_mail_rx.changed().await.is_ok() {
            if *estop_mail_rx.borrow() {
                let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
                crate::mail::mail_notify::try_notify(
                    "estop",
                    "⛔ NemesisBot 急停触发",
                    &format!("急停已于 {ts} 触发，全部 agent 活动已冻结。释放后本通知不重发。"),
                );
            }
        }
    });

    // Inject AgentLoop ref into web server for runtime model switching
    web_server.set_agent_loop(agent_loop_ref.clone());
    info!("[Gateway] AgentLoop ref injected into web server for model switching");

    // 会话资源盘点注册表装配（2026-11-17 会话资源盘点看板 B2，计划 §3.5）：
    // 一行一 provider——构造收 `Option<件>` 无条件注册，运行态缺席由
    // provider collect 内部诚实判三态；feature 裁剪的类目（loop=自配速
    // 目标 / goals=目标 / security=全部放行）在此缺席，响应无该键。静态
    // 槽注入（handler 侧 install_session_allow_all 同款双注入形态）；relay
    // 纯中继路径不经过本函数 → 槽空 = `session.resources` 诚实报「未装配」。
    {
        use nemesis_types::resources::{ResourceProvider, SessionResourceRegistry};
        fn put<R: nemesis_types::resources::GlobalResourceProvider + 'static>(
            reg: &mut SessionResourceRegistry,
            p: R,
        ) {
            reg.register(ResourceProvider::Global(Box::new(p)));
        }
        fn put_loop<R: nemesis_types::resources::PerLoopResourceProvider + 'static>(
            reg: &mut SessionResourceRegistry,
            p: R,
        ) {
            reg.register(ResourceProvider::PerLoop(Box::new(p)));
        }
        let mut registry = SessionResourceRegistry::new();
        use nemesis_agent::resource_providers as rp;
        put(&mut registry, rp::SubagentsProvider);
        put(&mut registry, rp::TodosProvider);
        put(&mut registry, rp::FileChangesProvider);
        put(&mut registry, rp::IdentityProvider);
        put(
            &mut registry,
            rp::BackgroundProvider::new(Some(std::sync::Arc::clone(
                &shared_resources.background_registry,
            ))),
        );
        put(&mut registry, rp::HooksSessionProvider);
        put(
            &mut registry,
            rp::HooksGlobalProvider::new(Some(agent_loop_ref.clone())),
        );
        put(
            &mut registry,
            rp::ApprovalsPendingProvider::new(Some(agent_loop_ref.clone())),
        );
        put(
            &mut registry,
            rp::QuestionsPendingProvider::new(Some(agent_loop_ref.clone())),
        );
        put_loop(&mut registry, rp::CheckpointProvider);
        put_loop(&mut registry, rp::ContextProvider);
        put_loop(&mut registry, rp::ExecutionProvider);
        put_loop(&mut registry, rp::WaitingQueueProvider);
        put(
            &mut registry,
            nemesis_cron::resources::CronResourceProvider::new(Some(cron_service.clone())),
        );
        #[cfg(feature = "loop")]
        put(
            &mut registry,
            nemesis_loop::DurableLoopsResourceProvider::new(),
        );
        #[cfg(feature = "goals")]
        put(&mut registry, nemesis_goals::GoalsResourceProvider::new());
        put(
            &mut registry,
            nemesis_web::resource_providers::UsageProvider::new(data_store.clone()),
        );
        #[cfg(feature = "security")]
        put(
            &mut registry,
            nemesis_web::resource_providers::SessionAllowProvider::new(
                nemesis_web::handlers::security::session_allow_all_state(),
            ),
        );
        let provider_count = registry.providers().len();
        nemesis_web::handlers::resources::install_session_resources(std::sync::Arc::new(registry));
        info!("[Gateway] Session resource registry assembled ({provider_count} providers)");
    }

    // Inject WorkflowEngine into web server for /api/workflow/* endpoints
    #[cfg(feature = "workflow")]
    {
        web_server.set_workflow_engine(workflow_engine.clone());
        web_server.set_chat_secret_store(chat_secret_store.clone());
        info!("[Gateway] Workflow engine injected into web server");
    }

    #[cfg(feature = "workflow")]
    {
        // --- Workflow trigger drivers (event + message) ---
        // Two subscription tasks wire trigger configs to their data sources:
        //
        // 1. Inbound bus → message triggers:
        //    Every InboundMessage published by any channel (web, telegram, discord,
        //    etc.) is matched against each workflow's `message` trigger configs
        //    (channel/content/sender_id/chat_id glob match). Matches start a
        //    background execution.
        //
        // 2. EventDispatcher → event triggers:
        //    TriggerEvents (workflow.completed/failed, forge.pattern_created, or
        //    manual fire_event via WSAPI) match each workflow's `event` trigger
        //    configs (event_type glob + data field matchers). Matches start a
        //    background execution.
        //
        // Without these, `message` and `event` triggers never fire — the warning
        // "trigger type X has no runtime driver" no longer applies as of.
        let msg_engine = workflow_engine.clone();
        let mut inbound_rx_for_wf = bus.subscribe_inbound();
        let bus_for_wf_lag = std::sync::Arc::clone(&bus);
        let _inbound_wf_handle = tokio::spawn(async move {
            loop {
                match inbound_rx_for_wf.recv().await {
                    Ok(msg) => {
                        let channel = msg.channel.clone();
                        let sender = msg.sender_id.clone();
                        let chat = msg.chat_id.clone();
                        let content = msg.content.clone();
                        let session_key = msg.session_key.clone();
                        let matched = msg_engine
                            .workflows_matching_message(&channel, &sender, &chat, &content);
                        if matched.is_empty() {
                            continue;
                        }
                        for wf_name in matched {
                            let engine = msg_engine.clone();
                            let ch = channel.clone();
                            let sd = sender.clone();
                            let ct = chat.clone();
                            let cn = content.clone();
                            let sk = session_key.clone();
                            tokio::spawn(async move {
                                let trigger = nemesis_workflow::types::TriggerSource::Message {
                                    channel: ch.clone(),
                                    chat_id: ct.clone(),
                                    sender_id: sd.clone(),
                                    content: cn.clone(),
                                };
                                let mut input = std::collections::HashMap::new();
                                input.insert("channel".to_string(), serde_json::json!(ch));
                                input.insert("sender_id".to_string(), serde_json::json!(sd));
                                input.insert("chat_id".to_string(), serde_json::json!(ct));
                                input.insert("content".to_string(), serde_json::json!(cn));
                                // Unified `input` field: the message content is
                                // the natural main input for `message` triggers.
                                input.insert("input".to_string(), serde_json::json!(cn));
                                input.insert("session_key".to_string(), serde_json::json!(sk));
                                match engine.start_async(&wf_name, input, Some(trigger)).await {
                                    Ok(id) => {
                                        info!(
                                            workflow = %wf_name,
                                            execution_id = %id,
                                            channel = %ch,
                                            "[Workflow] message-triggered execution started"
                                        );
                                    }
                                    Err(e) => {
                                        warn!(
                                            workflow = %wf_name,
                                            error = %e,
                                            "[Workflow] message-triggered execution failed to start"
                                        );
                                    }
                                }
                            });
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        // 接收侧真实丢失计入 bus 指标。
                        bus_for_wf_lag.record_inbound_lagged(n);
                        warn!(
                            n,
                            "[Workflow] message-trigger subscriber lagged (some triggerable messages dropped)"
                        );
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        info!("[Workflow] inbound bus closed, message-trigger task exiting");
                        break;
                    }
                }
            }
        });

        let evt_engine = workflow_engine.clone();
        let mut event_rx = evt_engine.event_dispatcher().subscribe();
        let _event_wf_handle = tokio::spawn(async move {
            loop {
                match event_rx.recv().await {
                    Ok(event) => {
                        let matched = evt_engine.workflows_matching_event(&event);
                        if matched.is_empty() {
                            continue;
                        }
                        for wf_name in matched {
                            let engine = evt_engine.clone();
                            let ev = event.clone();
                            tokio::spawn(async move {
                                let trigger = nemesis_workflow::types::TriggerSource::Event {
                                    event_type: ev.event_type.clone(),
                                    data: serde_json::Value::Object(
                                        ev.data.clone().into_iter().collect(),
                                    ),
                                };
                                let mut input = std::collections::HashMap::new();
                                input.insert(
                                    "event_type".to_string(),
                                    serde_json::json!(ev.event_type),
                                );
                                // TRIGGER_CHAIN_KEY 是引擎
                                // 内部环闸载体（随 TriggerSource::Event.data
                                // 透传回发布点追加），不属于 workflow 的业务
                                // input——装进 input 前剥掉；下面的 trigger
                                // data 保持原样（链靠它逐代传递）。
                                let mut carrier = ev.data.clone();
                                carrier
                                    .remove(nemesis_workflow::event_dispatcher::TRIGGER_CHAIN_KEY);
                                for (k, v) in &carrier {
                                    input.insert(k.clone(), v.clone());
                                }
                                // Unified `input` field: prefer `ev.data.input`
                                // if present (caller can set it explicitly);
                                // otherwise JSON-serialise the whole data object.
                                if !input.contains_key("input") {
                                    let serialized = serde_json::Value::Object(
                                        carrier.clone().into_iter().collect(),
                                    )
                                    .to_string();
                                    input
                                        .insert("input".to_string(), serde_json::json!(serialized));
                                }
                                if let Some(src) = &ev.source_execution_id {
                                    input.insert(
                                        "source_execution_id".to_string(),
                                        serde_json::json!(src),
                                    );
                                }
                                match engine.start_async(&wf_name, input, Some(trigger)).await {
                                    Ok(id) => {
                                        info!(
                                            workflow = %wf_name,
                                            execution_id = %id,
                                            event_type = %ev.event_type,
                                            "[Workflow] event-triggered execution started"
                                        );
                                    }
                                    Err(e) => {
                                        warn!(
                                            workflow = %wf_name,
                                            event_type = %ev.event_type,
                                            error = %e,
                                            "[Workflow] event-triggered execution failed to start"
                                        );
                                    }
                                }
                            });
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        warn!(
                            n,
                            "[Workflow] event-trigger subscriber lagged (some triggerable events dropped)"
                        );
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        info!("[Workflow] event dispatcher closed, event-trigger task exiting");
                        break;
                    }
                }
            }
        });

        info!("[Gateway] Workflow trigger drivers spawned (event + message)");

        // Register the WorkflowChatReplyObserver so `/workflow/chat/<index>`
        // pages get a reply broadcast when their execution finishes. The observer
        // filters by `TriggerSource::WorkflowChat` so non-chat executions are
        // ignored. Per-workflow serialization guards are released here too.
        {
            let observer = Arc::new(
                nemesis_web::workflow_chat_reply_observer::WorkflowChatReplyObserver::new(
                    web_server.session_manager().clone(),
                    workflow_engine.clone(),
                ),
            );
            workflow_engine
                .event_manager()
                .register(observer as Arc<dyn nemesis_workflow::events::WorkflowObserver>)
                .await;
            info!("[Gateway] WorkflowChatReplyObserver registered");
        }
    }

    info!("[Gateway] Web server components injected");

    Ok(PostAgentWiring {
        agent_adapter,
        projects_manager,
        #[cfg(feature = "cluster")]
        cluster_adapter,
        #[cfg(feature = "cluster")]
        cluster_arc_ref,
    })
}

/// board.db 变化侦测循环本体（init_post_agent 的「---.5」装配点；令牌参数化）。
///
/// 生产挂进程终态令牌克隆（BUG-20261115-023 家族纪律：cancel 后 break，不在
/// runtime 排空窗 re-park timer）。抽函数的动机是测试干涉面：run_runtime 全链
/// 七测试跑到 Step 24 会 `cancel_terminal_tasks()` 毒化进程级 OnceLock 令牌
/// （无复位），同进程并行的其他测试里 spawn 的 watcher 首 tick 即死——pa2
/// 「board watcher must broadcast」假红（2026-11-16 配对复现实锤：毒源测试 +
/// pa2 同进程两线程必红，单跑恒绿）。测试侧用局部令牌挂同一循环体（pa2 干涉
/// 回落臂），循环逻辑断言不受令牌毒化影响；生产行为不变（同一循环、同一令牌
/// 语义；open_conn 失败 WARN 后不进循环，与旧装配 Ok/Err 分臂等价）。
/// 连接在函数内经 `nemesis_board::watcher::open_conn` 自开——rusqlite 仅是
/// 本 crate dev-dependency，生产签名不得命名其类型。
#[cfg(feature = "board")]
pub(crate) async fn run_board_change_watcher(
    board_db: std::path::PathBuf,
    event_hub: Arc<nemesis_web::EventHub>,
    cancel: tokio_util::sync::CancellationToken,
) {
    let watch_conn = match nemesis_board::watcher::open_conn(&board_db) {
        Ok(conn) => {
            info!("[Gateway] board change watcher armed (poll=2s)");
            conn
        }
        Err(e) => {
            tracing::warn!("[Gateway] board change watcher disabled: {e}");
            return;
        }
    };
    const BOARD_CHANGE_POLL_SECS: u64 = 2;
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(BOARD_CHANGE_POLL_SECS));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last = nemesis_board::watcher::data_version(&watch_conn).ok();
    // 首拍基线观测（BUG-20261115-046 诊断存留）：基线在任务首 poll 才拍
    // ——满载下首 poll 可晚于启动期早段写入，基线吃掉首个变化 → 该变化
    // 漏报（低频、后续写入照常广播）。日志给排障一个「watcher 活没活/
    // 基线多少」的直接观测面。
    tracing::info!("[Gateway] board change watcher started (baseline data_version={last:?})");
    loop {
        // BUG-20261115-023：终态令牌等待点——cancel 后 break 不再 re-park
        // timer（家族纪律见 shutdown.rs 模块文档）。
        if !terminal_loop_tick(&cancel, ticker.tick()).await {
            break;
        }
        if event_hub.subscriber_count() == 0 {
            continue;
        }
        let Ok(v) = nemesis_board::watcher::data_version(&watch_conn) else {
            continue;
        };
        if last != Some(v) {
            last = Some(v);
            event_hub.publish(
                "board-changed",
                serde_json::json!({ "ts": chrono::Utc::now().to_rfc3339() }),
            );
            tracing::debug!("[Board] change detected (data_version={v}) → board-changed");
        }
    }
}

/// events 注入器构造（BUG-20261214-024：接受度消费 + 测试注入口；装配点
/// init_post_agent 事件源块）。返回值语义：
/// - false = 会话不在盘（占用闸，先于发布）**或**总线拒绝（零订阅者/
///   关闭）——消费方 run_cycle 归一 `dropped_delivery`：批 C 账本
///   gate_result 诚实落账、不消耗配额、不启动冷却（旧形态 fire-and-forget
///   恒 true = Delivered 谎报 + 配额烧 + 冷却假启动，agent 重启窗口即触发）；
/// - true = 消息已交 ≥1 个入站订阅者（Delivered 账实相符）。
#[cfg(feature = "events")]
pub(crate) fn events_injector(
    bus: Arc<nemesis_bus::MessageBus>,
    conv_router: nemesis_web::SharedConvRouter,
) -> nemesis_events::InjectorFn {
    std::sync::Arc::new(move |session_key: &str, content: &str| -> bool {
        // 占用闸（BUG-20261214-023）：session_occupied jsonl ∥ meta 双形态
        // ——与 loops 驱动器/goals 引擎同钦定语义（「新建未发言的会话也算
        // 在场」，项5 注释锚定；BUG-20261212-046 同款占用闸家族）。旧
        // chat_log_exists 单形态是 v3 meta sidecar（sessions.create 即产
        // meta，jsonl 到首条发言才落）之前的旧谓词——046 横扫漏网点：
        // WSAPI rules.save 绑定新建会话的事件规则每笔 flush 恒
        // dropped_delivery，事件驱动唤醒对「建会话→绑规则→等人回来」的
        // 主场景静默失效（R6142 实机驱动实证：三笔账全 dropped_delivery）。
        if !nemesis_agent::chat_log::session_occupied(session_key) {
            return false;
        }
        // 出站回显键（单一解析 resolve_inject_chat_id）：ConvRouter
        // 活页绑定优先（回复实时推到正开着该会话的标签页），
        // 无绑定回落 web:<会话id>（死会话软失败 + 历史照落）——
        // 通道原生形态硬前提不变（docs/BUG 同名文档）。
        // 信息类注入走 notice 构造器（NoticeKind::Events 烤死
        // class——busy stash 合并注入，不排队回执）。
        bus.publish_inbound(system_notice_inbound(
            nemesis_types::channel::NoticeKind::Events,
            "web",
            &resolve_inject_chat_id(session_key, &conv_router),
            session_key,
            content.to_string(),
        ))
    })
}

/// 审批续行注入器构造（BUG-20261230-016：接受度消费 + 测试注入口；装配点
/// gateway/runtime.rs stale 审批续行块）。返回值语义与 [`events_injector`]
/// 同族：
/// - false = 会话不在盘（chat_log 已删，先于发布）**或**总线拒绝（零订阅
///   者/关闭——agent 重启窗口/停机）——消费方 WebApprovalManager stale
///   裁决回灌按 false 落 warn「audit-only」（旧形态语句位发布 + 无条件
///   `true` = 注入被总线静默丢弃仍记 info「delivered」——024 同款谎报，
///   「批准后会话为何没续」排障被日志指向假线索）；
/// - true = 消息已交 ≥1 个入站订阅者（delivered 账实相符）。
///
/// 占用谓词保留 `chat_log_exists` 单形态（与 [`events_injector`] 的
/// session_occupied 双形态**有意分叉**）：审批续行的目标会话必曾发言
/// （卡在轮次中签发），meta-only 会话不是可达形态——023 的「新建未发言
/// 也要可达」诉求在此不存在，收窄谓词防向空壳会话造假投递。
#[cfg(feature = "security")]
pub(crate) fn approval_continuation_injector(
    bus: std::sync::Arc<nemesis_bus::MessageBus>,
    conv_router: nemesis_web::SharedConvRouter,
) -> std::sync::Arc<dyn Fn(&str, &str) -> bool + Send + Sync> {
    std::sync::Arc::new(move |session_key: &str, content: &str| -> bool {
        if !nemesis_agent::chat_log::chat_log_exists(session_key) {
            return false;
        }
        // 出站回显键（单一解析 resolve_inject_chat_id）：ConvRouter
        // 活页绑定优先（回复实时推到正开着该会话的标签页），
        // 无绑定回落 web:<会话id>（死会话软失败 + 历史照落）——
        // 通道原生形态硬前提不变（docs/BUG 同名文档）。信息类注入走
        // notice 构造器（NoticeKind::ApprovalContinuation 烤死 class——
        // busy stash 合并注入，不排队回执物化幻影 user 行）。
        bus.publish_inbound(system_notice_inbound(
            nemesis_types::channel::NoticeKind::ApprovalContinuation,
            "web",
            &resolve_inject_chat_id(session_key, &conv_router),
            session_key,
            content.to_string(),
        ))
    })
}

/// 驱动器注入裁决三态（BUG-20261214-021）：注入是否真正到达消费面。
/// 旧形态注入闭包返回 bool 且 publish fire-and-forget——总线拒绝（零订阅
/// 者）被当成投递成功，wake 落账后丢失。
#[cfg(feature = "loop")]
pub(crate) enum LoopInjectOutcome {
    /// 消息已交由 ≥1 个入站订阅者——wake 落账。
    Accepted,
    /// 目标会话不在盘上（已删除）——诚实停车路径。
    SessionMissing,
    /// 总线拒绝（零订阅者/总线关闭——agent 重启窗口/停机）——不落账，
    /// 下一拍 sweep 重试补投（盘上 next_wake/turns 原样保留）。
    Rejected,
}

/// 驱动器单拍 sweep（`run_loop_driver` 循环本体抽取，测试注入口）：
/// 逐 loop 锁内 RMW「token 喂入 → sweep → 注入 → 落盘」。`loop_inject`
/// 参数化——生产闭包（bus + conv_router）见 [`run_loop_driver`]；回归锁
/// 以自定义闭包钉三态裁决，不依赖进程全局态。
#[cfg(feature = "loop")]
pub(crate) async fn loop_driver_sweep_once(
    loops_dir: &std::path::Path,
    loop_inject: &(dyn Fn(&str, &str) -> LoopInjectOutcome + Send + Sync),
    estop: bool,
    data_store: Option<&Arc<nemesis_data::DataStore>>,
    now: i64,
) {
    // 逐 loop 锁内 RMW（BUG-20261125-003）：list 只当 id 清单（读侧
    // 无竞态），每条的「token 喂入 → sweep → 落盘」收进 update_loop
    // 临界区——否则人 pause/agent finish 与驱动器旧快照交错 = 状态
    // 静默回退（paused/done 被复活）。sweep 未命中（None）不落盘，
    // 省写语义与旧形态一致。
    let states = nemesis_loop::list_loops(loops_dir);
    for snap in states {
        let lid = snap.id.clone();
        let res = nemesis_loop::update_loop(loops_dir, &lid, |st| {
            // token 维喂入：仅显式配了 max_tokens 的 loop 查台账
            // （其他 loop 零查询成本）。
            if st.budget.max_tokens > 0
                && let Some(ds) = data_store
                && let Ok(agg) = ds.aggregate_session_usage(&st.session_key)
            {
                let total = (agg.input_tokens.max(0) + agg.output_tokens.max(0)) as u64;
                st.spent.tokens = total.saturating_sub(st.tokens_base);
            }
            // BUG-20261215-006（自愈持久化缺口）：sweep_loop 的 resume 自愈
            // 块在「未到期」时走 None 出口——旧形态 None = 不落盘，重算出的
            // next_wake 每拍被丢弃，下一拍再按「严格晚于 now」重算恒跳步，
            // due 永假 = cron loop resume 后生产路径永不唤醒（单测复用内存
            // st 故绿——盘上往返后重算值即失）。None 出口改为 next_wake 有
            // 变即落盘（无变维持省写）。
            let pre_next_wake = st.next_wake_ms;
            match nemesis_loop::sweep_loop(st, now, estop) {
                Some(nemesis_loop::SweepOutcome::Wake { message }) => {
                    match loop_inject(&st.session_key, &message) {
                        LoopInjectOutcome::Accepted => {
                            st.push_progress(now, format!("[wake] 第 {} 次唤醒", st.spent.turns));
                            info!(
                                "[LoopDriver] loop {} woke session {} (turn {})",
                                st.id, st.session_key, st.spent.turns
                            );
                            Ok(true)
                        }
                        LoopInjectOutcome::SessionMissing => {
                            // 目标会话缺席（已删除）→ 诚实停车，不静默。
                            // BUG-20261215-006：cron 保留（镜像预算停车
                            // BUG-20261206-084 D1.a「排程保留 ≠ 排程作废」）
                            // ——resume 后 sweep 自愈块按表达式重算重试，
                            // 注入仍失败再诚实 re-park；旧形态清 cron =
                            // resume 后永久僵尸 active（自愈块无表达式可
                            // 重算，无任何面可重排）。next_wake 无需在此
                            // 处置——sweep Wake 臂已消费（一次性已清、
                            // cron 已重算的将来值由下方显式清掉，交自愈
                            // 块按表达式重排）。
                            st.status = nemesis_loop::LoopStatus::Parked;
                            st.next_wake_ms = None;
                            st.push_progress(
                                now,
                                if st.cron.is_some() {
                                    "[parked] 目标会话不存在（可能已删除）——cron 排程已保留，resume 后按周期自动重试投递".to_string()
                                } else {
                                    "[parked] 目标会话不存在（可能已删除）——一次性排程已随本次投递消费；绑定会话不可复原，建议 loop remove 后在新会话重建".to_string()
                                },
                            );
                            warn!("[LoopDriver] loop {} target session missing, parked", st.id);
                            Ok(true)
                        }
                        LoopInjectOutcome::Rejected => {
                            // BUG-20261214-021：注入被总线拒绝（零订阅者——
                            // agent 重启窗口/停机）→ Err 不落盘（update_loop
                            // 契约：Err = 整体放弃写盘），spent/next_wake 留
                            // 盘上原值 → 下一拍 sweep 重试补投（estop 冻结臂
                            // 同款「wake 留到期，恢复后补投」语义；旧形态
                            // fire-and-forget 把丢注入记成成功 = turn 烧掉 +
                            // 一次性 loop 永久停摆）。
                            warn!(
                                "[LoopDriver] loop {} wake injection rejected by bus (no inbound receivers), retry next tick",
                                st.id
                            );
                            Err(
                                "wake injection rejected by bus (no inbound receivers), will retry next tick"
                                    .to_string(),
                            )
                        }
                    }
                }
                Some(nemesis_loop::SweepOutcome::Park { dim }) => {
                    warn!("[LoopDriver] loop {} parked (budget: {dim})", st.id);
                    Ok(true)
                }
                None => Ok(st.next_wake_ms != pre_next_wake),
            }
        });
        if let Err(e) = res {
            warn!("[LoopDriver] loop {lid} tick failed: {e}");
        }
    }
}

/// durable loop 驱动器循环本体（init_post_agent 的「项5」装配点；令牌参数化）。
///
/// 每 10s sweep 一轮 `<workspace>/loops/*.json`：sweep_loop 纯函数裁决 →
/// 注入与落盘。抽函数动机与 run_board_change_watcher 同款（测试注入口：
/// 参数化路径、无进程全局态，家族回归锁用局部令牌——全局令牌测试绝不可
/// cancel，shutdown_tests 纪律）。
#[cfg(feature = "loop")]
pub(crate) async fn run_loop_driver(
    loops_dir: std::path::PathBuf,
    bus: Arc<nemesis_bus::MessageBus>,
    conv_router: nemesis_web::SharedConvRouter,
    estop: Arc<nemesis_agent::estop::EstopState>,
    data_store: Option<Arc<nemesis_data::DataStore>>,
    cancel: tokio_util::sync::CancellationToken,
) {
    let loop_inject: std::sync::Arc<dyn Fn(&str, &str) -> LoopInjectOutcome + Send + Sync> =
        std::sync::Arc::new(
            move |session_key: &str, content: &str| -> LoopInjectOutcome {
                if !nemesis_agent::chat_log::session_occupied(session_key) {
                    return LoopInjectOutcome::SessionMissing;
                }
                // 出站回显键（单一解析 resolve_inject_chat_id）：ConvRouter
                // 活页绑定优先（回复实时推到正开着该会话的标签页），
                // 无绑定回落 web:<会话id>（死会话软失败 + 历史照落）——
                // 通道原生形态硬前提不变（docs/BUG 同名文档）。
                // 信息类注入走 notice 构造器（NoticeKind::Loop 烤死 class——
                // busy stash 合并注入，不排队回执；旧章值 `durable_loop` 退役）。
                if bus.publish_inbound(system_notice_inbound(
                    nemesis_types::channel::NoticeKind::Loop,
                    "web",
                    &resolve_inject_chat_id(session_key, &conv_router),
                    session_key,
                    content.to_string(),
                )) {
                    LoopInjectOutcome::Accepted
                } else {
                    LoopInjectOutcome::Rejected
                }
            },
        );
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(10));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        // 家族纪律等待点（BUG-20261115-023）：cancel 后排空窗内不再扫盘/
        // 注入（前置短路 + 令牌臂优先于 tick，取消语义不吞整拍工作量）。
        if !terminal_loop_tick(&cancel, tick.tick()).await {
            break;
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0);
        let estop = estop.is_engaged();
        loop_driver_sweep_once(
            &loops_dir,
            loop_inject.as_ref(),
            estop,
            data_store.as_ref(),
            now,
        )
        .await;
    }
}
