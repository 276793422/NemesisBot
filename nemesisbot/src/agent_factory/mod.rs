//! Agent factory — builds AgentLoop instances from shared configuration.
//!
//! Two factory functions:
//! - `build_agent_loop()` — main agent (bus mode, session store, continuation manager, etc.)
//! - `build_cluster_agent_loop()` — cluster agent (standalone mode, tier-resolved tool set, no bus)
//!
//! Both share the same tool registration and MCP logic via `register_tools_and_mcp()`.
//! The difference is in mode (bus vs standalone) and which optional subsystems are attached.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;
use tracing::{info, warn};

#[cfg(feature = "forge")]
use nemesis_web::ForgeProviderBridge;
use nemesis_web::ProviderAdapter;

use crate::common;

/// BUG-20261227-067：`agents.defaults.max_tool_iterations`（typed i64）→
/// `AgentConfig.max_turns`（u32）的装配收敛单一真相源。`<= 0` = 不限（0
/// 哨兵，2026-11-23 拍板缺省不限惯例）；正值超 u32::MAX 钳到 MAX——裸
/// `as u32` 会静默回绕成小值（轮次预算语义反转）。与 config_watch
/// `current_max_tool_iterations` 的 env 路径 `<= u32::MAX as i64` filter
/// 同纪律；三装配点（main/spec/cluster）共用本 fn，禁止回退内联 cast。
pub(crate) fn max_turns_from_config(max_tool_iterations: i64) -> u32 {
    if max_tool_iterations <= 0 {
        0
    } else {
        max_tool_iterations.min(u32::MAX as i64) as u32
    }
}

#[cfg(test)]
mod tests;

// （知识库围栏根）knowledge_fence_roots 单一真相源 + executor 通道透传
// 契约测试（无 cluster 门——纯装配逻辑）。
#[cfg(test)]
mod knowledge_fence_tests;

// （扩展计划）fallback 链装配测试（无 cluster 门——纯装配逻辑）。
#[cfg(test)]
mod fallback_chain_tests;

// bot 资产锚定根（BUG-20261226-027）访问器语义测试（无 feature 门——纯
// 路径解析）。
#[cfg(test)]
mod asset_root_tests;

// （凭据 vault）ModelProviderReloader 测试（无 feature
// 门——字段决策与 patch 写盘都是纯逻辑；provider 重建用离线安全条目）。
#[cfg(test)]
mod reloader_tests;

// 项目 loop 工厂测试（非 cluster 门控——与 tests.rs 的
// #![cfg(feature = "cluster")] 顶部门不同，本模块默认构建必跑；模块名含
// "projects" 对齐 goal 门命令 `cargo test -p nemesisbot projects` 的过滤词）。
#[cfg(test)]
mod projects_factory_tests;

// 午夜清扫调度纯函数时区韧性测试（非 feature 门——时间逻辑与 cluster 无关）。
#[cfg(test)]
mod midnight_tests;

// BUG-20261215-001 记忆面接线决策测试（纯函数零 IO；决策 fn 在 memory
// cfg 门下——非 memory 编译态装配恒 None 无决策面，声明同门防编译失败）。
#[cfg(all(test, feature = "memory"))]
mod memory_wiring_tests;

// BUG-20261216-022 skills 面接线测试（无 feature 门——skills loader/registry
// 字段与 gateway 装配均无 cfg 门，helper 亦无门）。
#[cfg(test)]
mod skills_wiring_tests;

// 路由 config 接线测试（无 feature 门——纯映射逻辑默认
// 构建必跑；模块名含 route_resolver 对齐过滤词）。
#[cfg(test)]
mod route_resolver_tests;

// BUG-20261119-179：集群 B 端 system prompt 人格文件 BOM 剥离测试
// （访问 cluster 模块 pub(super) 装配函数——同挂 cluster 门随模块走）。
#[cfg(test)]
#[cfg(feature = "cluster")]
mod cluster_bom_tests;

// vault 域绑定路径公式对齐锁（无 feature 门——闸读/CLI 写两侧
// 同 home 必须落到同一文件；模块名含 vault_domain 对齐过滤词）。
#[cfg(test)]
mod vault_domain_formula_tests;

// 三档基线档位 → 默认对话模式效果面测试（无 feature 门——装配链路
// build_agent_loop 默认构建必跑；模块名含 security_level 对齐过滤词）。
#[cfg(test)]
mod security_level_tests;

// 桌宠专属 loop 装配（批 3 角色层 L1；`channels.desktoppet.persona_dir`
// 非空时启用）。装配体不依赖 channels feature（typed config 恒可解析）。
// pub(crate)：gateway 装配点（post_agent.rs）按配置裁决调用。
pub(crate) mod desktoppet;

// ---------------------------------------------------------------------------
// SharedResources — infrastructure that survives Agent restart
// ---------------------------------------------------------------------------

/// Resources shared across AgentLoop stop/start cycles.
///
/// Created once in `gateway::run()`, passed to `build_agent_loop()` on each
/// start. All fields are either `Arc` references to long-lived infrastructure
/// or values that don't change between restarts.
pub struct SharedResources {
    pub home: PathBuf,
    /// （devtool-upgrade）：agent 工作区根（skills / uploads /
    /// logs / plans 等的挂载点）。空 = 未覆盖，[`SharedResources::workspace_dir`]
    /// 回退 `<home>/workspace` canonical 布局；headless `run --workspace DIR`
    /// 显式设置（config.json 仍从 home 解析，工作区可独立指定）。
    pub workspace: PathBuf,
    /// bot 资产锚定工作区根（BUG-20261226-027）：tasks.db 审批台账 /
    /// turn WAL / state/ / config 副本族（voice chat/dev_env/enhanced_memory/
    /// hooks/forge/discipline）等 bot 自有持久资产的落位根。空 = 未覆盖，
    /// [`SharedResources::asset_workspace_dir`] 回退 [`SharedResources::workspace_dir`]
    /// ——gateway / headless run / 集群各形态 workspace 本就是 bot home，
    /// 逐字节不变；ACP 显式锚 bot home workspace（编辑器 cwd 只是执行
    /// 围栏/用户工作树，不是 bot 资产落位——2026-11-16 裁决，
    /// BUG-20261218-001 五族修复的同教义 workspace 根级补齐）。
    pub asset_workspace: PathBuf,
    #[allow(dead_code)] // Reserved for future use (e.g., bus subscription in factory)
    pub bus: Arc<nemesis_bus::MessageBus>,

    // Outbound channel — SharedResources holds the original Sender.
    // Factory clones it for each new AgentLoop.
    // When old AgentLoop is dropped, only the clone is dropped;
    // the original Sender stays alive → outbound bridge keeps running.
    pub agent_outbound_tx: tokio::sync::mpsc::Sender<nemesis_types::channel::OutboundMessage>,

    // Shared infrastructure Arc references (lifecycle independent of AgentLoop)
    #[cfg(feature = "forge")]
    pub forge: Option<Arc<nemesis_forge::forge::Forge>>,
    #[cfg(not(feature = "forge"))]
    pub forge: Option<()>,
    #[cfg(feature = "forge")]
    pub forge_executor: Option<Arc<nemesis_forge::forge_tools::ForgeToolExecutor>>,
    #[cfg(not(feature = "forge"))]
    pub forge_executor: Option<()>,
    pub cron_service: Arc<std::sync::Mutex<nemesis_cron::service::CronService>>,
    #[cfg(feature = "security")]
    pub security_plugin: Option<Arc<nemesis_security::pipeline::SecurityPlugin>>,
    #[cfg(not(feature = "security"))]
    #[allow(dead_code)]
    pub security_plugin: Option<()>,
    pub observer_manager: Option<Arc<nemesis_observer::Manager>>,
    pub data_store: Option<Arc<nemesis_data::DataStore>>,
    pub skills_loader: Option<Arc<nemesis_skills::loader::SkillsLoader>>,
    pub skills_registry: Option<Arc<nemesis_skills::registry::RegistryManager>>,
    #[cfg(feature = "memory")]
    pub memory_manager: Option<Arc<nemesis_memory::manager::MemoryManager>>,
    #[cfg(not(feature = "memory"))]
    #[allow(dead_code)]
    pub memory_manager: Option<()>,
    pub enabled_channels: Vec<String>,
    /// Workflow engine reference — when set, registers the `workflow`
    /// agent tool. None keeps the tool absent (e.g., during tests).
    #[cfg(feature = "workflow")]
    pub workflow_engine: Option<Arc<nemesis_workflow::engine::WorkflowEngine>>,
    #[cfg(not(feature = "workflow"))]
    #[allow(dead_code)]
    pub workflow_engine: Option<()>,
    /// Approval manager slot, filled by the gateway after the agent loop is
    /// built. Lets `skill_manage` request interactive approval when enabled.
    pub approval_slot: nemesis_agent::loop_tools::ApprovalManagerSlot,
    /// question 工具的 broker 槽，gateway 在 agent loop 建
    /// 好后填 `WebQuestionBroker`（与 approval_slot 同一个「先建槽后填」的
    /// 模式——重启重建的 AgentLoop 拿到的都是同一槽 Arc，晚填也可）。
    /// 不依赖 security feature（提问是交互动作，不是安全动作）。
    pub question_slot: nemesis_agent::loop_tools::QuestionBrokerSlot,
    /// `install_skill` 工具的装前审批门槽，
    /// gateway 建 `LateWebSkillsGate` 后填（先建槽后填，同 approval_slot）。
    /// 槽内 None = 无审批面直装（headless / `install_approval=false`）；
    /// 漏斗其余闸（staging/验签/扫描/lockfile）与门无关恒生效。
    pub skills_install_gate_slot: nemesis_agent::loop_tools::SkillsInstallGateSlot,

    // Cluster RPC closure (Cluster itself is mem::forget'd, but rpc_call_fn must survive)
    pub cluster_rpc_call_fn: Option<
        Arc<
            dyn Fn(
                    &str,
                    &str,
                    serde_json::Value,
                ) -> std::pin::Pin<
                    Box<
                        dyn std::future::Future<
                                Output = std::result::Result<serde_json::Value, String>,
                            > + Send,
                    >,
                > + Send
                + Sync,
        >,
    >,
    pub cluster_rpc_config: Option<nemesis_agent::loop_tools::ClusterRpcConfig>,
    /// Returns online peers for dynamic cluster_rpc tool description.
    /// Each tuple: (node_id, node_name, capabilities).
    pub cluster_peers_fn: Option<Arc<dyn Fn() -> Vec<(String, String, Vec<String>)> + Send + Sync>>,
    /// 负载感知路由（最小版）：cluster_rpc `target="auto"` 的在线节点选择器
    /// （成功率先行 → 待办压力 → 平均响应）。None = auto 未装配（工具侧诚实报错）。
    pub cluster_auto_target_fn: Option<Arc<dyn Fn() -> Option<String> + Send + Sync>>,
    /// Shared enabled flag for ClusterRpcTool.
    /// Set by factory when tool is registered, toggled by ClusterServiceAdapter
    /// to enable/disable the tool without removing it from the prompt.
    pub cluster_rpc_enabled: parking_lot::RwLock<Option<Arc<std::sync::atomic::AtomicBool>>>,

    // MCP config
    pub mcp_config_path: PathBuf,
    pub mcp_enabled: bool,

    /// 全局急停状态（kill switch）。gateway::run 里建一次，跨 agent 重启存活。
    /// 两个工厂都把每个 AgentLoop 绑到这同一个 Arc，所以急停状态在 stop/start
    /// 后自动保持——这才是真急停（不会一重启自己解除）。
    pub estop: Arc<nemesis_agent::estop::EstopState>,

    /// 常驻执行体监督器槽。gateway（agent_build）恒 Some；headless
    /// run / acp / 测试等无常驻形态 None（工厂跳过常驻路由挂接，per-call
    /// 行为零变化——RemoteExecutorTool 不挂 persistent 即旧形态）。
    pub agent_runtime: Option<Arc<crate::agents::runtime::AgentRuntimeSupervisor>>,

    /// Runtime config cache (single source of truth). Consumers read the live
    /// config via `config_store.handle()`; dashboard handlers mutate via
    /// `config_store.update(...)` (in-memory + persist). Lets executor.sandbox
    /// / tier / DLP toggles flip live without a gateway restart.
    pub config_store: Arc<nemesis_config::ConfigStore>,

    /// LSP manager 单例。LspTool 注册用同一个 Arc；
    /// gateway 优雅停机 `shutdown_all()` 收尸语言服务器子进程；web server
    /// `set_lsp_manager` 持同一引用（诊断闭环 - 消费）。
    /// LspManager 构造零进程（会话按查询惰性起），未启用 LSP 时持有无代价。
    #[cfg(feature = "lsp")]
    pub lsp_manager: Arc<nemesis_lsp::LspManager>,

    /// （devtool-upgrade）：工具事件广播通道。gateway::run 建一次
    /// broadcast channel，Some 时每个 AgentLoop 挂 ToolEventHook（纯观察者）；
    /// 接收端交给 nemesis-web pump（Dashboard WS push + EventHub）。
    /// None = 不挂 hook（CLI/exec_worker 等无 web 的形态零开销）。
    pub agent_event_tx: Option<tokio::sync::broadcast::Sender<nemesis_types::agent::AgentEvent>>,

    /// 会话执行统计聚合器单例（gateway 建一次，跨 loop
    /// 重建存活——主/集群/项目 loop 共享同一账本）。Some 时 build 出的每个
    /// loop 挂 SessionStatsSink（loop 内部计数上抛）；None = 不统计零开销。
    pub session_stats: Option<Arc<crate::session::session_stats::SessionStatsAggregator>>,

    /// （devtool-upgrade）：后台进程注册表单例。gateway::run 建一次，
    /// 跨 agent 重启存活；gateway 进程退出（Drop）时给残余任务发 kill 旗标。
    /// 经 SharedToolConfig 注入三件套工具（background_start/output/kill）。
    pub background_registry: Arc<nemesis_agent::BackgroundProcessRegistry>,

    /// events 工具 webhook 回执 URL 基座（2026-12-09 会话自管工具族批 B）：
    /// gateway 装配期从 web wiring 拼注 `http://<display_host>:<port>`
    /// （display host 已解析 0.0.0.0 → 可达地址形态）；端口被占走查时以
    /// 启动横幅/Dashboard 实际监听为准（回执注记兜底）。headless（run/acp
    /// 等，无 web 面）= None——events 工具 webhook 回执只带路径，工具其余
    /// action 不受影响。
    pub web_base_url: Option<String>,

    /// 专家子代理资源层单例（2026-11-13，workspace/experts/ 目录即注册表）。
    /// gateway 建一次跨 loop 重启存活；经 SharedToolConfig（SpawnTool
    /// list/预检）与 inject_spawn_fn（执行面解析+模型覆盖）两条路注入。
    /// None（headless/测试缺省）= 无专家面，spawn 行为字节不变。
    pub experts: Option<Arc<crate::board::experts_store::ExpertsStore>>,

    /// （WASM 插件框架）：插件注册表单例。gateway init_agent 建一次
    /// （config `plugins.wasm.enabled=false` = None 整面子系统缺席）；跨
    /// agent 重启存活——每次 build_agent_loop 重建时桥工具重新注册 + invoker
    /// 重新挂接（Weak 指旧 loop，重启后 upgrade 失败）。estop watcher 是
    /// manager 级任务，init_agent spawn 一次不随重启泄。
    #[cfg(feature = "plugins-wasm")]
    pub plugin_manager: Option<Arc<nemesis_plugins_wasm::PluginManager>>,
    #[cfg(not(feature = "plugins-wasm"))]
    #[allow(dead_code)]
    pub plugin_manager: Option<()>,

    /// agent 自举插件（项6）：installer Arc（漏斗 + 热装唯一执行体）与
    /// 既有审批门（LateInstallApprover）。plugin_bootstrap 两工具的装配
    /// 依赖；任一缺席 = 工具不注册，零影响。Dashboard 手动安装走 web
    /// 全局槽的同一 installer（agent_build 同批 Arc），审批面不经过本槽。
    #[cfg(feature = "plugins-wasm")]
    pub plugin_installer: Option<Arc<nemesis_plugins_wasm::install::PluginInstaller>>,
    #[cfg(not(feature = "plugins-wasm"))]
    #[allow(dead_code)]
    pub plugin_installer: Option<()>,
    #[cfg(feature = "plugins-wasm")]
    pub plugin_install_gate: Option<Arc<crate::plugins::plugin_bridge::LateInstallApprover>>,
    #[cfg(not(feature = "plugins-wasm"))]
    #[allow(dead_code)]
    pub plugin_install_gate: Option<()>,
    /// 浏览器接管框架（2026-11-15）：会话注册表单例。gateway 装配期建
    /// 一次（跨 agent 重启存活）；host_browser 工具注册闸（Some 才注册）
    /// 与 Dashboard 执行单元浏览器面板同源。None（headless/测试/browser
    /// feature 关）= 无浏览器面，诚实缺省。
    #[cfg(feature = "browser")]
    pub browser_manager: Option<Arc<nemesis_browser::BrowserManager>>,
    #[cfg(not(feature = "browser"))]
    #[allow(dead_code)]
    pub browser_manager: Option<()>,

    /// 入口形态变体（gap ⑤）：gateway/eval 等既有装配点用缺省 Interactive
    /// （pro system prompt 渲染字节不变）；headless `run` 显式 Headless、
    /// ACP 显式 Acp——各自入口的语境说明段随身份基座注入。
    pub entrance: nemesis_agent::prompt::Entrance,

    // ---------------- 全自动流转 /：board_issue 工具依赖 ----------------
    // gateway 装配期注入；store=None（run/acp/测试等 headless 路径）= 工具
    // 不注册，零影响。注册在主 agent——「对 master 说一句话建单」的入口；
    // cluster agent（worker）不装：worker 的 board.db 是本地 dashboard 视图，
    // 建单落不到 master 权威库（与 board_discuss 相反——发言经 RPC 上行，
    // 建单必须直写权威 store）。
    /// 看板权威 store（master 本地）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    pub board_store: Option<Arc<nemesis_board::BoardStore>>,
    /// 集群引用（单节点 cluster.enabled=false 时 None——工具仍注册，拆解
    /// 可用，派发诚实失败落系统评论，与 WSAPI issue.plan 同语义）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    pub board_cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
    /// planner moderator 槽——gateway 级动态解析槽的共享克隆（写者唯一 =
    /// AgentLoopServiceAdapter，start 写 Some / stop 写 None；与
    /// approval_slot/question_slot 同款共享槽 Arc，重启重建的 loop 经槽
    /// 自然跟随——BUG-20261108-012）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    pub board_moderator_slot:
        Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    /// home 目录（auto_confirm 旗标现读）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    pub board_home: std::path::PathBuf,
    /// SSE 事件 hub（plan_ready/plan_failed 推送；None = 不推）。
    #[cfg(all(feature = "board", feature = "cluster"))]
    pub board_event_hub: Option<Arc<nemesis_web::events::EventHub>>,
    /// 目标证据捕获注册表单例（提案式评估闸 P2）：gateway 建一次，主 loop
    /// 与项目 loop 的 ToolEventHook、评估引擎共用同一 Arc（会话键天然
    /// 隔离）；集群 loop 传 None（worker 永无 goal 绑定，捕获只进不出）。
    /// None（headless / 非 goals 构建）= 零捕获。
    /// （BUG-20270102-014）字段恒在场：goal_material 模块恒开（捕获恒开），
    /// 类型两臂同型；此前字段 `#[cfg(feature = "goals")]` 与构造点
    /// `#[cfg(not(feature = "goals"))] goal_material: None` 方向相反，
    /// 非 goals 裁剪组合 E0560（trim-matrix 两腿连红实证）。
    pub goal_material: Option<Arc<nemesis_agent::goal_material::GoalMaterialRegistry>>,
}

/// Default `SharedResources` for tests: empty/dummy infrastructure. Real
/// instances are always built fully by `build_agent_loop`; this exists so test
/// literals can use `..Default::default()` and stay immune to new fields.
impl Default for SharedResources {
    fn default() -> Self {
        // Sender has no Default — create a throwaway channel.
        let (agent_outbound_tx, _dropped_rx) = tokio::sync::mpsc::channel(16);
        Self {
            home: PathBuf::default(),
            workspace: PathBuf::default(),
            asset_workspace: PathBuf::default(),
            bus: Arc::new(nemesis_bus::MessageBus::default()),
            agent_outbound_tx,
            forge: None,
            forge_executor: None,
            cron_service: Arc::new(std::sync::Mutex::new(
                nemesis_cron::service::CronService::new(""),
            )),
            security_plugin: None,
            observer_manager: None,
            data_store: None,
            skills_loader: None,
            skills_registry: None,
            memory_manager: None,
            enabled_channels: Vec::new(),
            workflow_engine: None,
            approval_slot: Default::default(),
            question_slot: Default::default(),
            skills_install_gate_slot: Default::default(),
            cluster_rpc_call_fn: None,
            cluster_rpc_config: None,
            cluster_peers_fn: None,
            cluster_auto_target_fn: None,
            cluster_rpc_enabled: parking_lot::RwLock::new(None),
            browser_manager: None,
            mcp_config_path: PathBuf::default(),
            mcp_enabled: false,
            estop: Arc::new(nemesis_agent::estop::EstopState::new()),
            agent_runtime: None,
            config_store: Arc::new(nemesis_config::ConfigStore::from_config(
                nemesis_config::Config::default(),
                PathBuf::default(),
            )),
            #[cfg(feature = "lsp")]
            lsp_manager: Arc::new(nemesis_lsp::LspManager::new(None, None)),
            agent_event_tx: None,
            session_stats: None,
            background_registry: Arc::new(nemesis_agent::BackgroundProcessRegistry::new()),
            web_base_url: None,
            experts: None,
            plugin_manager: None,
            plugin_installer: None,
            plugin_install_gate: None,
            entrance: nemesis_agent::prompt::Entrance::Interactive,
            #[cfg(all(feature = "board", feature = "cluster"))]
            board_store: None,
            #[cfg(all(feature = "board", feature = "cluster"))]
            board_cluster: None,
            #[cfg(all(feature = "board", feature = "cluster"))]
            board_moderator_slot: Arc::new(parking_lot::RwLock::new(None)),
            #[cfg(all(feature = "board", feature = "cluster"))]
            board_home: PathBuf::default(),
            #[cfg(all(feature = "board", feature = "cluster"))]
            board_event_hub: None,
            goal_material: None,
        }
    }
}

// ---------------------------------------------------------------------------
// 纪律证伪 hook 装配单一真相源
// ---------------------------------------------------------------------------

/// 纪律证伪（falsification）lifecycle hook 装配——**主 loop / 集群 loop /
/// 项目 loop 三处共用的单一真相源**。
///
/// BUG-20261107-001：模型 authored 的 `falsification_cmd` 是任意命令文本，
/// 执行前必须过规则层安全管线（命令守卫/注入/凭据/DLP/ABAC/SSRF；审批/
/// guardian 弹窗类刻意不含——无人值守 hook 场景既定设计）。security
/// feature 关闭 = 无检查可装，诚实降级为旧行为。
///
/// 曾因三处各写一份 `#[cfg]` 双臂导致项目 loop 漏网（横扫补齐后收口为
/// 单点）：新 loop 装配纪律证伪臂一律走本函数，禁止再散写内联双臂。
pub(crate) fn attach_discipline_falsification_hook(
    agent_loop: &nemesis_agent::r#loop::AgentLoop,
    state: &std::sync::Arc<nemesis_agent::discipline::DisciplineState>,
    shared: &SharedResources,
) {
    #[cfg(feature = "security")]
    agent_loop.add_lifecycle_hook(std::sync::Arc::new(
        nemesis_agent::discipline::DisciplineFalsificationHook::new_with_security(
            state.clone(),
            shared.security_plugin.clone(),
        ),
    ));
    #[cfg(not(feature = "security"))]
    {
        let _ = shared;
        agent_loop.add_lifecycle_hook(std::sync::Arc::new(
            nemesis_agent::discipline::DisciplineFalsificationHook::new(state.clone()),
        ));
    }
}

// ---------------------------------------------------------------------------
// build_agent_loop — factory function
// ---------------------------------------------------------------------------

impl SharedResources {
    /// agent 工作区根。显式 `workspace` 覆盖优先；空（未设置）回退
    /// `<home>/workspace` canonical 布局——所有既有构造点（gateway /
    /// eval_worker / 测试 Default 字面量）行为逐字节不变。
    pub fn workspace_dir(&self) -> PathBuf {
        if self.workspace.as_os_str().is_empty() {
            self.home.join("workspace")
        } else {
            self.workspace.clone()
        }
    }

    /// bot 资产锚定根（BUG-20261226-027）。空 = 未覆盖，回退
    /// [`SharedResources::workspace_dir`]（其自身空回退 `<home>/workspace`）
    /// ——既有构造点（gateway / run / skills / agent / 集群 / 测试字面量）
    /// 行为逐字节不变；ACP 装配显式锚 bot home workspace，build_agent_loop
    /// 内的 workspace 根级 bot 资产族（审批台账 tasks.db / turn WAL /
    /// state/ / voice·dev_env·enhanced_memory·hooks·forge·discipline 等
    /// config 副本 / checkpoint / todo 会话态 / bot_artifacts_root /
    /// MCP 回图根 / dev_env 句柄）一律经本访问器取根。执行语义位点
    /// （围栏根 / fs watcher / AGENTS.md 水合 / hooks 脚本 project_dir）
    /// 仍走 [`SharedResources::workspace_dir`]，两根分离是本修复的结构。
    pub fn asset_workspace_dir(&self) -> PathBuf {
        if self.asset_workspace.as_os_str().is_empty() {
            self.workspace_dir()
        } else {
            self.asset_workspace.clone()
        }
    }

    /// vault 域绑定 sidecar 权威路径（`<workspace>/config/config.vault.json`，
    /// 路径分裂修复 2026-11-11 的单一推导点：CLI `vault bind` 写入侧
    /// 同款公式，dispatch 闸经三装配点 `set_vault_domain_config_path` 消费
    /// 同一值——写读两侧不再各拼各的路径）。项目 loop 的 workspace_root
    /// 是项目目录，**不可**从它推导——恒走本 helper（主 workspace 锚）。
    pub fn vault_domain_config_path(&self) -> PathBuf {
        nemesis_path::workspace_config_dir(&self.workspace_dir())
            .join(nemesis_config::VAULT_DOMAIN_CONFIG_FILE)
    }

    /// MCP elicitation 问题面判定（B68/B63）：交互常驻入口 **且** 事件
    /// 广播面在场才给 manager 装 elicitation 宿主回调（MCP server→client
    /// 的 `elicitation/create` 与任务 `input_required` 落 Dashboard 问题
    /// 卡）。headless（`run`）/ ACP（编辑器协议）/ 测试 Default =
    /// `false`——不装回调：经典实时面回落传输默认处置（-32601），任务
    /// input_required 无人应答按预算/轮次诚实收口（ACP 卡面是远期项，
    /// 不是安全旁路——审批/提问基建本就未装配）。
    pub fn has_question_surface(&self) -> bool {
        self.entrance == nemesis_agent::prompt::Entrance::Interactive
            && self.agent_event_tx.is_some()
    }
}

/// loop 级安全主闸裁决（off 档批 2026-12-02）：读 `<home>/config.json`
/// raw → [`nemesis_config::resolve_security_enabled_raw`]。**loop 构造期**
/// 消费——off 期间（重）建的任何 loop（主/集群 worker/项目）都不挂安全
/// 管线（Agent 重启生效语义）。`set_security_plugin` 三个装配点共用本
/// helper，禁再散写解析表达式；进程级装配（`build_security_plugin`）
/// 另有内聚解析，同一 resolver 同一结论。
#[cfg(feature = "security")]
pub(crate) fn loop_security_enabled(shared: &SharedResources) -> bool {
    nemesis_config::resolve_security_enabled_raw(
        crate::security::security_setup::read_home_config_raw(&shared.home).as_ref(),
    )
}

/// ASM-08（横扫存量加固，用户裁决 =fail）：gateway 级装配完成点
/// 的机械自检——关键件未接线即装配失败。
///
/// 治 ①（用量账本）/F-（workspace_root）/ASM-01（security_plugin）
/// 一族「漏接静默」：功能在组件层正确且有单测，但生产装配点漏接不报错，
/// 直到真机才炸。单测自己动手装配所以永远绿——接线缺口只能在装配点掀。
/// 主/集群/项目三个 builder 的收尾各调一次（headless run/acp 走主 builder，
/// 同罩）。
///
/// 语义细节（有意为之，勿「修直」）：
/// - `security_plugin` 不做恒 Some 要求——`security.enabled=false`（用户
///   显式关安全）或 feature 裁剪时 shared 为 None 是文档化合法态；断言的
///   是一致性：**shared 有而 loop 没接 = 装配漏项 → fail**。
/// - `pricing_store` 只 WARN 不 fail：open 失败是磁盘环境问题（的设计
///   选择=优雅降级不阻断启动），不是接线遗漏；「是否调用过 set」由装配
///   矩阵测试兜住（tests.rs wiring 系）。
// 非 security 组合下 `shared` 的唯一消费点（security_plugin 一致性检查）
// 整体被 cfg 掉，参数有意闲置——函数签名在两种 feature 组合下保持同一
// 形状（装配自检的调用方无需按 feature 分叉）。
#[cfg_attr(not(feature = "security"), allow(unused_variables))]
fn assert_gateway_critical_wiring(
    agent_loop: &nemesis_agent::r#loop::AgentLoop,
    shared: &SharedResources,
    context: &str,
) -> Result<()> {
    let status: std::collections::HashMap<&str, bool> =
        agent_loop.wiring_status().into_iter().collect();
    let mut missing: Vec<&str> = Vec::new();
    for key in ["estop", "workspace_root", "config_path"] {
        if !status.get(key).copied().unwrap_or(false) {
            missing.push(key);
        }
    }
    #[cfg(feature = "security")]
    if shared.security_plugin.is_some()
        // off 档（2026-12-02 安全档位批）：loop 构造期裁决 off = 合法不挂
        // （Agent 重启生效语义）——豁免本断言；非 off 档 shared 有而 loop
        // 没接仍是装配漏项。
        && loop_security_enabled(shared)
        && !status.get("security_plugin").copied().unwrap_or(false)
    {
        missing.push("security_plugin");
    }
    if !missing.is_empty() {
        anyhow::bail!(
            "[AgentFactory] {} 装配自检失败（ASM-08）：关键件未接线 {:?}——\
             漏接从静默失效升级为启动即炸；若为有意排除，请改走显式注释豁免，\
             不要绕过本断言",
            context,
            missing
        );
    }
    if !status.get("pricing_store").copied().unwrap_or(false) {
        tracing::warn!(
            "[AgentFactory] {} pricing_store 未接线——context_window L2 失效\
             （磁盘 open 失败属预期降级；否则为装配漏项）",
            context
        );
    }
    Ok(())
}

/// ASM-05（横扫存量加固）：`logging.llm.enabled` →
/// RequestLoggerObserver 注册的统一定义。gateway Step 9d 与 CLI
/// `nemesisbot agent` 共用（此前 agent.rs 手写装配里还有一份逐字拷贝，
/// 随 ASM-05 迁移收敛到这里）。
///
/// 返回是否注册（false = 未开启或配置缺失，调用方不必装配 observer
/// manager）。`register` 是 async 而本函数 sync——block_in_place 桥接
/// （gateway 同款；**须在 multi_thread runtime 上调用**，current-thread
/// 会 panic——与既有两处调用点一致的行为契约）。
pub(crate) fn register_request_logger_observer(
    mgr: &Arc<nemesis_observer::Manager>,
    cfg: &nemesis_config::Config,
    home: &std::path::Path,
) -> bool {
    let Some(ref logging_cfg) = cfg.logging else {
        return false;
    };
    let Some(llm_cfg) = &logging_cfg.llm else {
        return false;
    };
    if !llm_cfg.enabled {
        return false;
    }
    let rl_logging_config = nemesis_agent::request_logger::LoggingConfig {
        enabled: true,
        // typed 值域（2026-11-22 detail_level 根治）：config 枚举 → 执行侧
        // 表示一次 arm 对 arm 映射；stringly match 已随裸 String 字段退役。
        detail_level: match llm_cfg.detail_level {
            nemesis_config::LlmDetailLevel::Full => {
                nemesis_agent::request_logger::DetailLevel::Full
            }
            nemesis_config::LlmDetailLevel::Truncated => {
                nemesis_agent::request_logger::DetailLevel::Truncated
            }
        },
        log_dir: if llm_cfg.log_dir.is_empty() {
            "logs/request_logs".to_string()
        } else {
            llm_cfg.log_dir.clone()
        },
        save_raw: llm_cfg.save_raw,
    };
    let workspace_path = home.join("workspace");
    let rl_observer = Arc::new(
        nemesis_agent::request_logger_observer::RequestLoggerObserver::new(
            rl_logging_config,
            &workspace_path,
        ),
    );
    let mgr = mgr.clone();
    tokio::task::block_in_place(|| {
        tokio::runtime::Handle::current().block_on(async {
            mgr.register(rl_observer).await;
        })
    });
    true
}

/// 安全分级（2026-11-20）：默认对话模式按档位起步——strict 档
/// plan 模式（写类工具闸先收紧，用户 `/build` 或 `chat.set_mode` 放开），
/// 其余档位 build（= 旧缺省，零行为变化）。
///
/// 直接写 mode Arc（不走 `set_mode_with_event`）——装配期无人订阅事件，
/// 静默起步是正确形态；档位表（`SecurityLevel::default_chat_mode`）是
/// 唯一真相源，此处只做字符串 → AgentMode 投影。主 loop 与项目 loop
/// 共用（项目会话也是对话，同一档位语义）。
pub(crate) fn apply_default_chat_mode(
    agent_loop: &nemesis_agent::r#loop::AgentLoop,
    cfg: &nemesis_config::Config,
) {
    let level = nemesis_config::security_level_from_flag(cfg.security.as_ref());
    let Some(mode) = nemesis_agent::AgentMode::parse(level.default_chat_mode()) else {
        return; // 档位表不可能给出非法值——防御臂，保持构建缺省
    };
    if mode != agent_loop.mode() {
        *agent_loop.mode_arc().write() = mode;
        tracing::info!(
            "[AgentFactory] security level {:?} → 默认对话模式 {}（/build 或 chat.set_mode 可切回）",
            level,
            mode.as_str()
        );
    }
}

// ---------------------------------------------------------------------------
// 机械拆分：按装配入口分文件。纯代码搬家，行为零变更；
// 各子模块 pub 项经 pub use 保持原 agent_factory:路径不变。
// ---------------------------------------------------------------------------
#[cfg(feature = "cluster")]
mod cluster;
mod main;
mod project;
// pub(crate)：crate 根 local_dispatch（看板本地档执行器）取
// ModelProviderReloader 构造入口——不是只在本模块内用的私有件。
pub(crate) mod shared;
mod spec;

#[cfg(feature = "cluster")]
pub use cluster::*;
pub use main::*;
pub use project::*;
// shared 全是内部 helper（拆前即 crate 内私有），pub(crate) 覆盖 crate 内
// 直引（如 image_gen_tool/tests.rs）与子模块 use super:* 两种解析
pub(crate) use shared::*;
pub use spec::*;
