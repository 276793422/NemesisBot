// ---------------------------------------------------------------------------
// 机械拆分：本文件内容由 loop_tools.rs 原样搬入（纯代码搬家，行为零变更）。
// ---------------------------------------------------------------------------

use super::*;

// 跨子文件引用（机械拆分）：ForgeBridgeTool 定义在 misc.rs
#[cfg(feature = "forge")]
use super::misc::ForgeBridgeTool;

/// Register all default tools and return them as a HashMap.
///
/// The default tools are:
/// - `read_file` - Read a file from disk
/// - `write_file` - Write content to a file on disk
/// - `list_dir` - List the contents of a directory
/// - `edit_file` - Edit a file (action=edit 精确替换 / action=append 追加)
/// - `delete_file` - Delete a file from disk
/// - `create_dir` - Create a directory (and parents)
/// - `delete_dir` - Remove a directory
/// - `sleep` - Sleep for a specified duration
///
/// （2026-12-07 中途回复接线批）`message` 工具移出本基线集——改为
/// [`register_shared_tools`] 内按 `SharedToolConfig::message_tools_enabled`
/// 总闸注册（照 i2c/spi 同款纪律，默认 false 不注册）。生产路径全部走
/// register_shared_tools；本函数直接调用方只剩测试。
pub fn register_default_tools() -> HashMap<String, Box<dyn Tool>> {
    let mut tools: HashMap<String, Box<dyn Tool>> = HashMap::new();
    tools.insert("read_file".to_string(), Box::new(ReadFileTool::default()));
    tools.insert("write_file".to_string(), Box::new(WriteFileTool::default()));
    tools.insert(
        "list_dir".to_string(),
        Box::new(ListDirectoryTool::default()),
    );
    tools.insert("edit_file".to_string(), Box::new(EditFileTool::default()));
    tools.insert("multiedit".to_string(), Box::new(MultiEditTool::default()));
    tools.insert(
        "delete_file".to_string(),
        Box::new(DeleteFileTool::default()),
    );
    tools.insert("create_dir".to_string(), Box::new(CreateDirTool::default()));
    tools.insert("delete_dir".to_string(), Box::new(DeleteDirTool::default()));
    // (Phase 5 图像工具层) read_image：LLM 主动读图（基线工具——纯读侧，
    // 图片路径进 tool_images 槽随 tool 轮落史；vision=no 由 dispatch 层
    // vision 前置闸零 IO 拒绝）。
    tools.insert("read_image".to_string(), Box::new(ReadImageTool::default()));
    tools.insert("sleep".to_string(), Box::new(SleepTool::default()));
    tools
}

// ===========================================================================
// setup_cluster_rpc_channel -- RPC channel setup (mirrors Go's setupClusterRPCChannel)
// ===========================================================================
/// install_skill 工具的主配置 skills 安全策略快照
/// （BUG-20261204-044）。语义对齐 `nemesis-config::SkillsConfig` 同名键；
/// **不 derive Default**——`allow_unsigned` 的「默认 true 兼容存量」语义
/// 与 derive(false) 相反（SkillsConfig Default 手工实现同款陷阱注记），
/// 工具侧未接线（None）时用自己的显式默认。
#[derive(Clone, Debug)]
pub struct SkillsInstallPolicy {
    /// 无签名技能是否放行（false = strict 拒绝）。
    pub allow_unsigned: bool,
    /// 版本龄下限（天；0 = 关）。
    pub min_age_days: i64,
    /// 版本龄策略："warn" | "block"。
    pub min_age_policy: String,
}

/// Extended tool registration configuration.
///
/// Mirrors Go's `registerSharedTools` parameters, bundling all the
/// configuration needed for shared tool registration.
#[derive(Clone, Default)]
pub struct SharedToolConfig {
    /// Web search configuration.
    pub web_search: Option<WebSearchConfig>,
    /// Cluster RPC configuration.
    pub cluster_rpc: Option<ClusterRpcConfig>,
    /// Spawn/subagent configuration.
    pub spawn: Option<SpawnConfig>,
    /// (devtool-upgrade)：spawn 闭包共享槽——agent_factory 构造
    /// slot 并在 AgentLoop 组装完成后注入闭包（持 `Weak<AgentLoop>`），
    /// SpawnTool 与其共享同一 Arc。`None` = SpawnTool 自建空槽（行为与
    /// 旧「无 spawn_fn」完全一致：execute 诚实报 not available）。
    pub spawn_slot: Option<Arc<std::sync::OnceLock<SpawnFn>>>,
    /// （项3 子代理飞行中驾驶）：`subagent_steer` 工具闭包共享槽——
    /// agent_factory 组装后注入（持 `Weak<AgentLoop>` 调 `steer_subagent`），
    /// 与 SpawnTool 槽同款形态。`None` = 工具自建空槽（execute 诚实报
    /// not available——与 spawn 无闭包形态一致）。
    pub steer_slot: Option<Arc<std::sync::OnceLock<SubagentSteerFn>>>,
    /// （B77）：`session_context_status` 工具读数闭包共享槽——
    /// agent_factory 组装后注入（持 `Weak<AgentLoop>` 调
    /// `session_context_status`），与 spawn/steer 槽同款形态。注册条件
    /// 与 question 同族：`None` = 工具不注册（基线/扩展注册形态模型根本
    /// 看不到；cluster worker 显式置 None——能力缺席=工具缺席）。
    pub context_status_slot: Option<Arc<std::sync::OnceLock<ContextStatusFn>>>,
    /// （专家子代理）：spawn 工具的专家解析面——`action=list` 名册与
    /// `expert` 点名预检的消费面。`None`（Default）= 无专家子系统（list
    /// 诚实空名册 / 点名诚实报错）；生产装配点把与 spawn 闭包同一
    /// [`ExpertsHandle`] 注入，两条路径同源。
    pub experts: Option<ExpertsHandle>,
    /// Skills registry manager for find/install tools.
    pub skills_registry: Option<Arc<nemesis_skills::registry::RegistryManager>>,
    /// Skills loader for listing local skills.
    pub skills_loader: Option<Arc<nemesis_skills::loader::SkillsLoader>>,
    /// Workspace path for skill installation.
    pub workspace: Option<String>,
    /// bot 域产物根（2026-11-17 数据归属视角统一）：screen_capture /
    /// desktop_automation 截图落盘（`{root}/temp/`）与 web_fetch 超限
    /// spill 存档（`{root}/logs/spill/`）的落盘根。这些是 bot 诊断/临时
    /// 产物，不属于用户仓库——项目 loop（workspace=用户项目工作树）必须
    /// 显式注入主 workspace，避免落用户目录。`None`（Default）= 回落
    /// `workspace`（主 loop / 对话组 / 集群 worker 的 workspace 本就是
    /// 主 ws，行为零变化）。
    pub bot_artifacts_root: Option<std::path::PathBuf>,
    /// Cron service for scheduling jobs.
    pub cron_service: Option<Arc<std::sync::Mutex<nemesis_cron::service::CronService>>>,
    /// (half): enable the claude_code delegation tool. Default false
    /// (opt-in) — a user with the CLI installed is never surprised by it.
    pub claude_code_tool_enabled: bool,
    /// wall-clock timeout per delegation (None = 300s default).
    pub claude_code_tool_timeout_secs: Option<u64>,
    /// fixed claude permission tier (empty = default accept_edits;
    /// enum default/accept_edits/plan/bypass_permissions). NOT in the tool
    /// schema — deployment config governs, the model cannot choose it.
    pub claude_code_tool_permission_mode: String,
    /// (half): enable the codex_delegate tool. Default false.
    pub codex_tool_enabled: bool,
    /// wall-clock timeout per codex delegation (None = 300s default).
    pub codex_tool_timeout_secs: Option<u64>,
    /// fixed codex sandbox tier (empty = default read_only; enum
    /// read_only/workspace_write/danger_full_access, snake_case config →
    /// kebab-case CLI value). NOT in the tool schema.
    pub codex_tool_sandbox: String,
    /// enable the read-only `lsp` semantic-code tool. Default
    /// false — and even when true, registration additionally requires at
    /// least one language server on PATH (probe at registration).
    pub lsp_tool_enabled: bool,
    /// per-request LSP timeout (None = 120s default).
    pub lsp_tool_timeout_secs: Option<u64>,
    /// idle session reap threshold (None = 600s default).
    pub lsp_tool_idle_secs: Option<u64>,
    /// 外部 LSP manager 单例（agent_factory 在
    /// SharedResources 建一次；gateway shutdown_all 可达）。None = 注册路径
    /// 自建 manager（`LspTool::new` 兜底，旧行为——测试/独立 runner 用）。
    #[cfg(feature = "lsp")]
    pub lsp_manager: Option<Arc<nemesis_lsp::LspManager>>,
    /// Forge tool executor for the merged `forge` self-learning tool
    /// (8 旧 `forge_*` 名收编为单工具多 action，2026-11-06)。
    #[cfg(feature = "forge")]
    pub forge_executor: Option<Arc<nemesis_forge::forge_tools::ForgeToolExecutor>>,
    #[cfg(not(feature = "forge"))]
    pub forge_executor: Option<()>,
    /// Forge instance for experience collection in AgentLoop.
    #[cfg(feature = "forge")]
    pub forge: Option<Arc<nemesis_forge::forge::Forge>>,
    #[cfg(not(feature = "forge"))]
    pub forge: Option<()>,
    /// Memory tool executor for memory_search, memory_store, etc.
    #[cfg(feature = "memory")]
    pub memory_executor: Option<Arc<nemesis_memory::memory_tools::MemoryToolExecutor>>,
    #[cfg(not(feature = "memory"))]
    #[allow(dead_code)]
    pub memory_executor: Option<()>,
    // （BUG-20261118-095）原 `mcp_tool_snapshot` 槽已删：mcp_list 改走
    // dispatch 拦截 + registry 真值过滤渲染，不再读快照（生产装配从未
    // 接通本槽 → 恒空 Arc 死工具；接通形态下快照无可见性过滤会泄漏
    // 隐藏工具面）。loop 侧快照保留（connectors Dashboard 运营面消费）。
    /// Workflow engine reference for the `workflow` agent tool（run/create/
    /// capabilities 三合一单工具，2026-11-06）。
    /// `None` means workflows aren't wired in (tool stays unregistered).
    #[cfg(feature = "workflow")]
    pub workflow_engine: Option<Arc<nemesis_workflow::engine::WorkflowEngine>>,
    #[cfg(not(feature = "workflow"))]
    #[allow(dead_code)]
    pub workflow_engine: Option<()>,
    /// Optional approval manager slot for skill_manage write approval.
    pub approval_manager: Option<ApprovalManagerSlot>,
    /// Whether skill_manage writes require interactive approval.
    pub skills_manage_approval: bool,
    /// `install_skill` 工具的装前审批门槽（gateway 晚填
    /// `LateWebSkillsGate`；None = 无审批面直装——headless/测试装配）。
    pub skills_install_gate_slot: Option<SkillsInstallGateSlot>,
    /// install_skill 工具的主配置 skills 安全策略快照
    /// （BUG-20261204-044：`skills.allow_unsigned`/`min_age_days`/
    /// `min_age_policy` 此前仅 CLI/WSAPI 安装入口消费，agent 工具面恒
    /// 默认放行——严格档被旁路）。None = 不接线（测试装配）= 工具默认
    /// （allow_unsigned=true、龄闸关，与接线前行为一致）。
    pub skills_install_policy: Option<SkillsInstallPolicy>,
    /// SSRF 闸宿主（SecurityPlugin），web_fetch 重定向
    /// 循环逐跳复查用。None = 闸不生效（跳数上限仍生效）。执行体子进程按
    /// 设计不注入（哑执行——判断在 gateway，且 web_fetch 不在 MOVE_TOOLS，
    /// 子进程里的 web_fetch 本就不会被调用）。
    #[cfg(feature = "security")]
    pub security: Option<Arc<nemesis_security::pipeline::SecurityPlugin>>,
    #[cfg(not(feature = "security"))]
    #[allow(dead_code)]
    pub security: Option<()>,
    /// A5（2026-09-04）：文件工具工作区边界（write_file / edit_file 纵深
    /// 防御，不单靠安全 8 层管线）。None = 不设界（基线
    /// 注册 / 测试形态）。executor 子进程按同根注入（NEMESISBOT_EXECUTOR_
    /// WORKSPACE），保证 Layer-1 分离后写路径仍受同一边界约束。
    pub workspace_boundary: Option<Arc<WorkspaceBoundary>>,
    /// F2 睡眠累计预算（等待事件化计划 2026-12-02）：worker 形态（项目
    /// loop / 集群 worker loop）装配的 sleep 总秒数上限。Some 时
    /// register_shared_tools 把基线 `sleep` 工具替换为带预算实例
    /// （workspace_boundary 替换块同款先例）——超限诚实截断 + 回灌定稿
    /// 指引，治理 mini 模型自创长眠循环。None（Default）= 不装配（无界，
    /// 主对话 / run / acp headless / exec_worker 哑执行——用户交互场景
    /// sleep 合法，闸只进纯 worker 形态）。
    pub sleep_budget: Option<super::misc::SleepBudget>,
    /// 知识库重定向（天工系统 v1，2026-11-26）：read_file / write_file /
    /// edit_file（含 append）/ multiedit 四工具入口的三件套路径重定向
    /// 句柄（KnowledgeHandle mtime 缓存，knowledge.set 写盘后下一次工具
    /// 调用即生效）。`None` = 不接线（基线注册 / exec_worker 哑执行 /
    /// 项目 loop / 集群 worker——v1 覆盖面 main + selfbuilt），行为与
    /// 旧「无重定向」逐字节一致。开关关（fail-closed）时句柄在场但
    /// redirect 恒等——同一诚实降级。
    pub knowledge: Option<Arc<crate::knowledge::KnowledgeHandle>>,
    /// todowrite 工具配置（workspace 存储 + TodoUpdated
    /// 广播通道）。None = 不注册该工具（register_default_tools 基线形态 /
    /// 无 workspace 的测试）。事件通道与 ToolEventHook 共用同一
    /// broadcast（gateway 建、web pump 消费）；None tx = 仍落盘、不广播。
    pub todo: Option<TodoToolConfig>,
    /// 后台进程注册表（gateway 级单例，跨 agent 重启
    /// 存活；Drop 时给残余任务发 kill 旗标）。Some 时注册
    /// background_start / background_output / background_kill /
    /// background_steer 四动词（steer 为扩展）。
    /// None = 不注册（exec_worker 子进程——per-call 生命周期里起后台任务
    /// 必然孤儿，见 remote_executor_tool.rs 的 exec_async 注记；以及
    /// register_default_tools 基线/测试形态）。
    pub background_registry: Option<Arc<BackgroundProcessRegistry>>,
    /// exec 执行中输出流事件通道（2026-11-08 子进程实时输出与完成唤醒）：
    /// Some 时 exec 工具走 `new_with_output_hook` 装配——执行中 stdout/
    /// stderr 以 `AgentEvent::ToolOutput` 经此 broadcast 流出（与
    /// ToolEventHook / TodoUpdated 同一通道家族，web pump 默认路径消费）。
    /// None = exec 旧行为（`ExecTool::new`，执行中输出不可见——基线注册/
    /// 测试/executor 分离路径）。broadcast::Sender 是 Clone，hook 闭包
    /// 直接持值。
    pub exec_output_tx: Option<tokio::sync::broadcast::Sender<nemesis_types::agent::AgentEvent>>,
    /// exec 同步阻塞超时上限（`tools.exec.max_timeout_secs`，2026-11-08
    /// config 化）。None = 600 默认（旧行为字节不变）；Some(n) = exec 的
    /// timeout clamp 上限改为 n（部署主权参数——上限高度 = estop 残留
    /// 窗口）。LLM 侧 `timeout` 参数语义不变（缺省 30，超上限 clamp）。
    pub exec_max_timeout_secs: Option<u64>,
    /// question 工具的 broker 槽（gateway 装配后填
    /// `WebQuestionBroker`）。None = 不注册该工具（headless / exec_worker /
    /// register_default_tools 基线形态——模型看不到一个只会失败的调用）。
    pub question_broker: Option<QuestionBrokerSlot>,
    /// 2026-11-06：硬件总线工具（i2c/spi）注册总闸（config
    /// `tools.hardware.enabled`，默认 false——桌面/服务器部署不注册，
    /// IoT/嵌入式场景显式开）。
    pub hardware_tools_enabled: bool,
    /// （2026-12-07 中途回复接线批）message 工具注册总闸（config
    /// `tools.message.enabled`，默认 false——默认部署工具不注册、模型
    /// 不可见；需要中途回复能力的部署显式开。与 hardware_tools_enabled
    /// 完全同款纪律）。
    pub message_tools_enabled: bool,
    /// （2026-09-25 三批合并） GPIO/I2C 地址访问策略（`tools.hardware`
    /// 段，agent_factory 从 config 构造）。None = 内置默认白名单
    /// （可自由寻址空间 0x08-0x77）。loop_tools 桩与 nemesis-tools 真实
    /// 实现共用同一 `HardwarePolicy` 统一定义。
    pub hardware_policy: Option<Arc<nemesis_tools::hardware::HardwarePolicy>>,
    /// exec deny 自定义词表开关（config `tools.exec.enable_deny_patterns`，
    /// 装配期一次读，重启才变；2026-11-08 接线激活——此前是死键）。
    /// **接线语义刻意收窄（与 Go 版 `NewExecToolWithConfig` 的差异）**：
    /// Go 版 `enable=false` 会清空全部 deny patterns 全放行；这里
    /// `false`（含缺席默认）= **内置默认危险命令词表生效**（与接线前
    /// 行为逐字节一致），`true` = 启用下方自定义词表（空表仍回落默认）。
    /// **「全放行」不在本字段暴露**——生产热读路径（`exec_config_path`）
    /// 消费完整危险闸语义（`deny_disabled` 按 name 关单条 + `deny_extra`
    /// 追加，2026-11-20 危险闸页面——Owner 的合法出口是页面关单条；
    /// 整表关闭出口 = `tools.exec.deny_enabled` 总开关，2026-12-09，
    /// 同经热读路径生效 + WARN 留痕），本字段语义退化为热读失败时的
    /// 兜底快照。
    pub exec_deny_custom_enabled: bool,
    /// exec deny 自定义词表（config `tools.exec.custom_deny_patterns`，
    /// regex；仅 `exec_deny_custom_enabled = true` 时消费，非空 = 替换
    /// 内置默认词表，空 = 回落内置默认）。
    pub exec_deny_custom_patterns: Vec<String>,
    /// deny 拦截审计钩子（2026-11-20 危险闸页面）：命中即调（命令前
    /// 200 字符 + 规则 name），bot 侧从 SecurityPipeline 构造（落审计
    /// 链）。None = 旧行为（只 WARN 日志——基线/测试/exec_worker）。
    pub deny_audit_hook: Option<exec::DenyAuditHook>,
    /// exec 热读源（2026-11-20 C4 热生效语义）：Some(config.json 路径)
    /// = ExecTool 消费点现读 `tools.exec` 段（deny 词表 + max_timeout，
    /// 改键下次执行即生效，无需重启——上方两字段的装配期值退化为首次
    /// 快照前的兜底）；None = 构造期值旧行为（基线/测试/executor 分离
    /// ——per-call 子进程每次装配本就读新 config，无热读必要）。
    pub exec_config_path: Option<std::path::PathBuf>,
    /// ：workspace 级写租约（`agents.lease_enabled` 默认开，
    /// agent_factory 构造）。Some 时 register_shared_tools 尾部把
    /// LEASE_WRITE_TOOLS 换成 LeaseGuardTool 委派包装（acquire → 执行 →
    /// release；宽限 30s 超时诚实拒绝）。None = 基线/测试形态不包装。
    pub workspace_lease: Option<Arc<crate::workspace_lease::WorkspaceLease>>,
    /// present_plan 工具的共享接线（broker/mode/tx/
    /// verdict 四件）。Some 时注册 `present_plan`（与 question 同条件——
    /// gateway 交互形态）；None = 不注册（headless / 基线注册）。
    pub plan_present: Option<Arc<PlanPresentHandle>>,
    /// present_files 工具的交付物流水桶（与 AgentLoop
    /// `turn_deliverables` 共享同一 Arc——工具登记、loop drain）。Some 时
    /// 注册 `present_files`；None = 不注册（cluster worker / 基线注册——
    /// worker 文件路径对 A 端用户无意义）。
    pub turn_deliverables: Option<TurnDeliverablesBucket>,
}
impl std::fmt::Debug for SharedToolConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedToolConfig")
            .field("web_search", &self.web_search)
            .field("cluster_rpc", &self.cluster_rpc)
            .field("spawn", &self.spawn)
            .field(
                "skills_registry",
                &self.skills_registry.as_ref().map(|_| "RegistryManager"),
            )
            .field(
                "skills_loader",
                &self.skills_loader.as_ref().map(|_| "SkillsLoader"),
            )
            .field("workspace", &self.workspace)
            .field(
                "memory_executor",
                &self.memory_executor.as_ref().map(|_| "MemoryToolExecutor"),
            )
            .field(
                "workflow_engine",
                &self.workflow_engine.as_ref().map(|_| "WorkflowEngine"),
            )
            .field(
                "approval_manager",
                &self
                    .approval_manager
                    .as_ref()
                    .map(|_| "ApprovalManagerSlot"),
            )
            .field("skills_manage_approval", &self.skills_manage_approval)
            .field(
                "skills_install_gate_slot",
                &self
                    .skills_install_gate_slot
                    .as_ref()
                    .map(|_| "SkillsInstallGateSlot"),
            )
            .field(
                "skills_install_policy",
                &self
                    .skills_install_policy
                    .as_ref()
                    .map(|_| "SkillsInstallPolicy"),
            )
            .field("todo", &self.todo)
            .field(
                "question_broker",
                &self.question_broker.as_ref().map(|_| "QuestionBrokerSlot"),
            )
            .field("hardware_tools_enabled", &self.hardware_tools_enabled)
            .field("message_tools_enabled", &self.message_tools_enabled)
            .field(
                "hardware_policy",
                &self.hardware_policy.as_ref().map(|_| "HardwarePolicy"),
            )
            .field("exec_deny_custom_enabled", &self.exec_deny_custom_enabled)
            .field(
                "exec_deny_custom_patterns",
                &self.exec_deny_custom_patterns.len(),
            )
            .field(
                "deny_audit_hook",
                &self.deny_audit_hook.as_ref().map(|_| "DenyAuditHook"),
            )
            .field(
                "exec_config_path",
                &self
                    .exec_config_path
                    .as_ref()
                    .map(|p| p.display().to_string()),
            )
            .field(
                "workspace_lease",
                &self.workspace_lease.as_ref().map(|_| "WorkspaceLease"),
            )
            .field(
                "plan_present",
                &self.plan_present.as_ref().map(|_| "PlanPresentHandle"),
            )
            .field(
                "turn_deliverables",
                &self
                    .turn_deliverables
                    .as_ref()
                    .map(|_| "TurnDeliverablesBucket"),
            )
            .field(
                "security",
                &self.security.as_ref().map(|_| "SecurityPlugin"),
            )
            .finish()
    }
}

/// Register all shared tools across agents.
///
/// Mirrors Go's `registerSharedTools` function. Creates the complete set of
/// tools (basic file ops + web + cluster + spawn + memory + skills + hardware)
/// and returns them as a HashMap ready for registration with an AgentLoopExecutor.
///
/// # Arguments
/// * `config` - Configuration for optional tools (web, cluster, spawn, MCP)
///
/// # Returns
/// A HashMap of tool name -> tool implementation.
pub fn register_shared_tools(config: &SharedToolConfig) -> HashMap<String, Box<dyn Tool>> {
    let mut tools = register_default_tools();

    // A5（2026-09-04）：配置了工作区边界时，write/edit 换成带界的
    // 生产形态（纵深防御，不单靠安全 8 层管线）。无界（测试 / 基线注册）
    // 保持 register_default_tools 的默认形态。
    // FT：读族 5 工具（read_file/list_dir/delete_file/
    // create_dir/delete_dir）同批换带界形态——相对路径锚定工作区根 +
    // restrict 时第二道闸（delete 族是破坏性操作，此前完全无闸）。
    // 2026-11-06：append_file 并入 edit_file（action=append），原 append
    // 的带界形态由 edit_file::with_boundary 一并承载（append 分支同走
    // FenceOpFamily::WriteDelete）。
    if let Some(ref boundary) = config.workspace_boundary {
        tools.insert(
            "write_file".to_string(),
            Box::new(
                WriteFileTool::with_boundary(boundary.clone())
                    .with_knowledge(config.knowledge.clone()),
            ),
        );
        tools.insert(
            "edit_file".to_string(),
            Box::new(
                EditFileTool::with_boundary(boundary.clone())
                    .with_knowledge(config.knowledge.clone()),
            ),
        );
        tools.insert(
            "multiedit".to_string(),
            Box::new(
                MultiEditTool::with_boundary(boundary.clone())
                    .with_knowledge(config.knowledge.clone()),
            ),
        );
        tools.insert(
            "read_file".to_string(),
            Box::new(
                ReadFileTool::with_boundary(boundary.clone())
                    .with_knowledge(config.knowledge.clone()),
            ),
        );
        tools.insert(
            "list_dir".to_string(),
            Box::new(
                ListDirectoryTool::with_boundary(boundary.clone())
                    // 知识库合并视图（2026-12-04 A）：镜像条目并入 list
                    // 输出，写恒镜像后的 list 验证链自洽。
                    .with_knowledge(config.knowledge.clone()),
            ),
        );
        tools.insert(
            "delete_file".to_string(),
            Box::new(DeleteFileTool::with_boundary(boundary.clone())),
        );
        tools.insert(
            "create_dir".to_string(),
            Box::new(CreateDirTool::with_boundary(boundary.clone())),
        );
        tools.insert(
            "delete_dir".to_string(),
            Box::new(DeleteDirTool::with_boundary(boundary.clone())),
        );
        // (Phase 5 图像工具层) read_image 同批换带界生产形态——相对路径
        // 锚定工作区根 + restrict 读界；uploads 降采样产物目录从边界根派生。
        tools.insert(
            "read_image".to_string(),
            Box::new(ReadImageTool::with_boundary(boundary.clone())),
        );
    } else if config.knowledge.is_some() {
        // 无边界但注入了 knowledge 的形态（当前装配点不产生，防御完整）：
        // 文件工具仍以无界 default() 形态接线重定向（绝对路径改写不依赖
        // 边界）；list_dir 同批（2026-12-04 合并视图同源）。
        let k = config.knowledge.clone();
        tools.insert(
            "write_file".to_string(),
            Box::new(WriteFileTool::default().with_knowledge(k.clone())),
        );
        tools.insert(
            "edit_file".to_string(),
            Box::new(EditFileTool::default().with_knowledge(k.clone())),
        );
        tools.insert(
            "multiedit".to_string(),
            Box::new(MultiEditTool::default().with_knowledge(k.clone())),
        );
        tools.insert(
            "read_file".to_string(),
            Box::new(ReadFileTool::default().with_knowledge(k.clone())),
        );
        tools.insert(
            "list_dir".to_string(),
            Box::new(ListDirectoryTool::default().with_knowledge(k)),
        );
    }

    // F2 睡眠累计预算（等待事件化计划 2026-12-02）：worker 形态装配了
    // 预算时，基线 sleep 换成带预算实例（workspace_boundary 替换块同款
    // 先例）。无预算 = 基线无界形态零行为变化。
    if let Some(ref budget) = config.sleep_budget {
        tools.insert(
            "sleep".to_string(),
            Box::new(super::misc::SleepTool::with_budget(budget.clone())),
        );
    }

    // (Phase 5 图像工具层) screen_capture / desktop_automation：截屏 +
    // 桌面自动化接线（用户拍板「必须一起做」）。生产注册（workspace 在场
    // ——截图落 `{workspace}/temp/`），基线/测试注册不含。tier 供给面：
    // big 全量天然含，normal/mini 白名单不给（高敏感操作面最小暴露）。
    // 安全分级静态表：screen_capture=FileWrite(HIGH 隐私敏感) /
    // desktop_automation=ProcessSpawn(HIGH 键鼠注入)，审批卡照常走 8 层。
    // 非 Windows 平台运行期诚实报错（PowerShell 后端缺席），不做编译期裁剪。
    if let Some(ref ws) = config.workspace {
        // 截图落盘根 = bot 域产物根（temp/ 是 bot 临时产物，不属于用户
        // 仓库——项目 loop 经 bot_artifacts_root 锚主 workspace）。
        let ws_root = config
            .bot_artifacts_root
            .clone()
            .unwrap_or_else(|| std::path::PathBuf::from(ws));
        tools.insert(
            "screen_capture".to_string(),
            Box::new(ScreenCaptureToolAdapter::new(ws_root.clone())),
        );
        tools.insert(
            "desktop_automation".to_string(),
            Box::new(DesktopAutomationToolAdapter::new(ws_root)),
        );
    }

    // todowrite —— 全量提交式 todo 清单，写
    // sessions/todo_{safe_key}.json + 广播 TodoUpdated（web pump → WS push
    // + SSE）。None = 不注册（register_default_tools 基线形态零开销）。
    if let Some(ref todo) = config.todo {
        tools.insert(
            "todowrite".to_string(),
            Box::new(TodoWriteTool::new(
                todo.workspace.clone(),
                todo.event_tx.clone(),
            )),
        );
    }

    // Web search tool.
    if let Some(ref web_config) = config.web_search {
        tools.insert(
            "web_search".to_string(),
            Box::new(WebSearchTool::new(web_config.clone())),
        );
    }

    // Web fetch tool (always available).：注入 SSRF 闸
    // 宿主——重定向手动循环逐跳复查（无闸时仍限跳数 ≤5）。mut 只在
    // security 形态用到（ssrf 注入），minimal 形态 cfg_attr 压 unused_mut
    // （远端 minimal clippy；不能删 mut——security 形态需要）。
    // 注入 workspace 根（超限全文存档 spill 用）。spill 是 bot 域诊断
    // 产物——根优先取 bot_artifacts_root（项目 loop 锚主 workspace，
    // 不落用户项目树）。web_fetch 无条件注册（与 workspace 有无无关）
    // ——两者皆缺席时 with_workspace 收空串，超限退回旧「截断+注记」
    // 行为（诚实不静默）。
    let spill_root = config
        .bot_artifacts_root
        .clone()
        .or_else(|| config.workspace.as_deref().map(std::path::PathBuf::from));
    #[cfg_attr(not(feature = "security"), allow(unused_mut))]
    let mut web_fetch = WebFetchTool::new(50000)
        .with_workspace(spill_root.as_deref().and_then(|p| p.to_str()).unwrap_or(""));
    #[cfg(feature = "security")]
    {
        web_fetch.ssrf = config.security.clone();
    }
    tools.insert("web_fetch".to_string(), Box::new(web_fetch));

    // Cluster RPC tool (bot-to-bot communication).
    if let Some(ref cluster_config) = config.cluster_rpc {
        tools.insert(
            "cluster_rpc".to_string(),
            Box::new(ClusterRpcTool::new(cluster_config.clone())),
        );
    }

    // Spawn/subagent tool.
    // spawn_slot Some 时共享槽（factory 延迟注入闭包）；None 自建空槽
    // （not available 行为与旧装配路径完全一致）。
    if let Some(ref spawn_config) = config.spawn {
        let tool = match config.spawn_slot.clone() {
            Some(slot) => SpawnTool::with_spawn_slot(
                spawn_config.clone(),
                slot,
                Arc::new(tokio::sync::Semaphore::new(
                    spawn_config.max_concurrent.max(1),
                )),
            ),
            None => SpawnTool::new(spawn_config.clone()),
        };
        let tool = match config.experts.clone() {
            Some(h) => tool.with_experts(h),
            None => tool,
        };
        // 降级通知事件槽（2026-11-13）：exec_output_tx 同源（web pump 消费
        // 同一 broadcast）；None = 无通知面（headless/测试缺省）。
        let tool = match config.exec_output_tx.clone() {
            Some(tx) => tool.with_event_tx(tx),
            None => tool,
        };
        tools.insert("spawn".to_string(), Box::new(tool));
    }

    // 子代理飞行中驾驶工具（项3）：随 spawn 面注册——无 spawn 面 = 无
    // 子代理可驾驶，工具缺席。steer_slot Some = 共享槽（factory 延迟注入
    // 闭包）；None 自建空槽（execute 诚实报 not available）。
    if config.spawn.is_some() {
        let slot = config
            .steer_slot
            .clone()
            .unwrap_or_else(|| Arc::new(std::sync::OnceLock::new()));
        tools.insert(
            "subagent_steer".to_string(),
            Box::new(SubagentSteerTool::new(slot)),
        );
    }

    // Memory tools（BUG-20261201-158）：条件注册（能力缺席=工具缺席）。
    // 此前无条件注册：enhanced memory 关（默认配置）时 memory_executor=None，
    // LLM 工具面恒见 4 个死工具（调用恒 Err "Memory store is not
    // available"，白耗一轮 LLM 调用）。本注册表的家族纪律是条件注册
    // （spawn「无面=缺席」/question「headless 永不见」/todowrite「None=不
    // 注册」/hardware「注册了也只会调用失败」——见上方各注释）；spec.rs
    // 装配注释明写「总开关关=全域一致关闭」；mcp_serve 侧 memory_search
    // 同款 if-let 条件暴露；workspace/cluster/SOUL.md 模板明写「memory_store
    // 不可用时跳过此步骤」= 模板预期缺席形态。prompts 侧 tool 文档表是
    // 按名查表（description_for），不注册即查不到，零漂移。
    #[cfg(feature = "memory")]
    if let Some(ref mem_exec) = config.memory_executor {
        let mem_exec = Arc::clone(mem_exec);
        tools.insert(
            "memory_search".to_string(),
            Box::new(MemorySearchTool::new(Some(Arc::clone(&mem_exec)))),
        );
        tools.insert(
            "memory_store".to_string(),
            Box::new(MemoryStoreTool::new(Some(Arc::clone(&mem_exec)))),
        );
        tools.insert(
            "memory_forget".to_string(),
            Box::new(MemoryForgetTool::new(Some(Arc::clone(&mem_exec)))),
        );
        tools.insert(
            "memory_list".to_string(),
            Box::new(MemoryListTool::new(Some(mem_exec))),
        );
    }

    // Skills tools（BUG-20261201-158 横向同族修）：条件注册（能力缺席=
    // 工具缺席）。此前无条件注册 + None stub（"skills loader not
    // configured"）——headless run（run.rs 不装配 skills_loader）与项目
    // loop（spec.rs:678 明写「剥离：skills/forge 不挂项目 loop」，但死桩
    // 仍在场=剥离意图未兑现）的 LLM 工具面恒见 2 个调用恒错的死工具。
    // gateway/集群 worker 恒有 loader（agent_build.rs 装配）= 行为不变。
    // 同族 find_skills/install_skill（skills_registry 闸）与 skill_manage
    // （workspace 闸）本就条件注册。
    if let Some(ref loader) = config.skills_loader {
        let loader = Arc::clone(loader);
        tools.insert(
            "skills_list".to_string(),
            Box::new(SkillsListTool::new(Some(Arc::clone(&loader)))),
        );
        tools.insert(
            "skills_info".to_string(),
            Box::new(SkillsInfoTool::new(Some(loader))),
        );
    }

    // Find and install skills from remote registries.
    if let Some(ref registry) = config.skills_registry {
        tools.insert(
            "find_skills".to_string(),
            Box::new(FindSkillsTool::new(registry.clone())),
        );
        if let Some(ref workspace) = config.workspace {
            let mut install = InstallSkillTool::new(
                registry.clone(),
                workspace.clone(),
                config.skills_install_gate_slot.clone(),
            );
            // BUG-20261204-044：主配置 skills 安全策略接入工具面（严格档
            // allow_unsigned=false / 版本龄闸此前被 LLM 工具面旁路）。
            if let Some(ref policy) = config.skills_install_policy {
                install = install.with_policy(policy.clone());
            }
            tools.insert("install_skill".to_string(), Box::new(install));
        }
    }

    // Skill manage tool — agent-authored skills (procedural memory).
    if let Some(ref workspace) = config.workspace {
        // approval_manager 按 cfg 取值：security 形态是 Arc 槽需 clone，
        // minimal 形态别名退化为 （Copy）——clone 会被判 clone_on_copy
        // （远端 minimal clippy）。
        #[cfg(feature = "security")]
        let approval_manager = config.approval_manager.clone();
        #[cfg(not(feature = "security"))]
        let approval_manager = config.approval_manager;
        tools.insert(
            "skill_manage".to_string(),
            Box::new(SkillManageTool::new(
                workspace.clone(),
                approval_manager,
                config.skills_manage_approval,
            )),
        );
    }

    // question tool — structured ask-the-user card on the
    // Dashboard, blocking on the answer. Only registered when a broker is
    // wired (gateway); headless / baseline forms never see it.
    if let Some(ref slot) = config.question_broker {
        tools.insert(
            "question".to_string(),
            Box::new(QuestionTool::new(slot.clone())),
        );
    }

    // session_context_status（B77）——模型侧剩余上下文只读观测面。
    // 注册条件与 question 同族：槽 Some 才注册（register_extended_tools
    // 基线形态 None=缺席；cluster worker 显式置 None）。槽接线但闭包未填
    // （loop 重建窗口）= execute 诚实报错，不是注册期拦截能覆盖的形态。
    if let Some(ref slot) = config.context_status_slot {
        tools.insert(
            "session_context_status".to_string(),
            Box::new(ContextStatusTool::new(slot.clone())),
        );
    }

    // present_plan — plan 模式审批卡（批准翻 build /
    // 驳回结构化止步）。注册条件与 question 同源（broker 已接线 = 交互
    // 形态）；handle 由 agent_factory 构造并双侧注入（工具 + loop）。
    if let Some(ref handle) = config.plan_present {
        tools.insert(
            "present_plan".to_string(),
            Box::new(PlanPresentTool::new(handle.clone())),
        );
    }

    // present_files — turn 交付物登记（「该看什么」产物
    // 指引，随 assistant 回复落盘为 deliverables 字段）。注册条件 = 桶与
    // workspace 双接线（agent_factory 注入 loop 同一 Arc）；cluster worker /
    // 基线形态不注册（worker 的文件路径对 A 端用户无意义）。
    if let (Some(workspace), Some(bucket)) = (&config.workspace, &config.turn_deliverables) {
        tools.insert(
            "present_files".to_string(),
            Box::new(PresentFilesTool::new(workspace.clone(), bucket.clone())),
        );
    }

    // editor 开关（Full Access）围栏闸提取（editor 开关 × exec 围栏两层
    // 不认账修复）：文件围栏与 exec 族围栏（exec/run_script/run_checks/
    // background_start/git，外加 delegate_start 装配点自取）同吃 boundary
    // 槽里的同一把闸——boundary 在场才可能有 gate（项目/集群 loop 已各自
    // 接线该槽；主 loop 随 shared.rs 接线后同源覆盖，run/acp 经共享装配
    // 自动继承）。exec 族消费口径 = 整体放行族（loop_tools::cwd_gate_allows
    // 注）。（2026-12-23 上移到 git 接线之前：git 的 `repo_root` 界外拒绝
    // 分支同问这把闸。）
    let editor_gate = config
        .workspace_boundary
        .as_ref()
        .and_then(|b| b.editor_gate.clone());

    // Coding tools (grep / git) — read-only code search & git queries.
    // （BUG-20261117-067）grep 显式 path 与文件工具同源过 resolve_tool_path
    // （Read 族）——旧行为：绝对路径不校验、相对 join 无包含检查，restrict
    // =true 下 read_file 拒绝的界外路径可被 grep 搜出内容（同族缺口第二例，
    // 第一例 lsp_tool）。git 的读面（paths 在仓库内解析）不属 Read 族；其
    // **落点**（2026-12-23 统一围栏）属 exec 族——可选 `repo_root` 过
    // resolve_cwd（主根 ∪ boundary.extra_roots + editor 闸，同 exec cwd），
    // 缺省仍 = workspace（旧行为）。
    if let Some(ref workspace) = config.workspace {
        let mut grep = GrepTool::new(workspace.clone());
        if let Some(ref boundary) = config.workspace_boundary {
            grep = grep.with_boundary(boundary.clone());
        }
        tools.insert("grep".to_string(), Box::new(grep));
        // git：统一围栏 + editor 闸链式注入（exec 族同款；boundary 缺席 =
        // 单根基线）。
        let mut git = GitTool::new(workspace.clone()).with_editor_gate(editor_gate.clone());
        if let Some(ref boundary) = config.workspace_boundary {
            git = git.with_boundary(boundary.clone());
        }
        tools.insert("git".to_string(), Box::new(git));
    }

    // Hardware tools (I2C / SPI - Linux only, no-op on other platforms).
    // I2C 带地址策略（config `tools.hardware` 段；None = 内置默认
    // 白名单 0x08-0x77——Default 形态同样拒绝保留段，不因未配置而裸奔）。
    //
    // ⚠️ 刻意默认关，不是遗漏（2026-11-06 用户拍板，勿当 bug 修回）：
    // i2c/spi 只在 Linux + 真实硬件总线存在的 IoT/嵌入式场景有意义；
    // 桌面/服务器部署注册它们 = 工具表白白多两行 schema + 小模型选型
    // 噪声，且绝大多数宿主根本没有 /dev/i2c-*，注册了也只会调用失败。
    // 不要因为「这里 if 看起来漏了什么」而把它改回默认注册。
    //
    // 开启方式：workspace/config/config.json 显式加
    //   "tools": { "hardware": { "enabled": true } }
    // 注册后仍受 hardware_policy 地址白名单约束（默认可自由寻址空间
    // 0x08-0x77，保留段恒拒）。
    if config.hardware_tools_enabled {
        let hw_policy = config
            .hardware_policy
            .clone()
            .map(|p| (*p).clone())
            .unwrap_or_else(nemesis_tools::hardware::HardwarePolicy::builtin);
        tools.insert("i2c".to_string(), Box::new(I2CTool::with_policy(hw_policy)));
        tools.insert("spi".to_string(), Box::new(SPITool));
    }

    // message 工具（中途回复投递——2026-12-07 中途回复接线批）。
    //
    // ⚠️ 刻意默认关，不是遗漏（2026-12-07 用户拍板，勿当 bug 修回）：
    // 中途回复是可选能力——默认部署把用户面内容留在终局回复（既有完成
    // 语义/时间线折叠观感不变），message 注册后模型可能中途投递改变交互
    // 形态，属部署主权决策。默认不注册 = 模型不可见，loop 侧投递接线点
    // （execute_tool_batch 内按工具名识别）也永不命中，自然死。
    //
    // 开启方式：workspace/config/config.json 显式加
    //   "tools": { "message": { "enabled": true } }
    // 注册后中途回复三连（Work 时间线段 + jsonl 注记行 + 实时帧）只在
    // 面向人的会话（web + IM 通道）执行；机器会话（内部通道 + rpc）整个
    // 接线点跳过（工具结果照常回喂模型，零外部副作用）。
    if config.message_tools_enabled {
        tools.insert("message".to_string(), Box::new(MessageTool::new()));
    }

    // Exec tool + Async exec tool (mirrors Go's ExecTool + AsyncExecTool).
    // exec 家族 deny 门（BUG-20261212-086）：与 ExecTool 同一 config path
    // + 同一审计钩子的共享门——run_script/run_checks/background_start 三
    // 生产兄弟对齐词表执法 + timeout 部署帽（087）。函数级构造：两个注册
    // 块（exec 族块 + background 块）共享同一实例。
    let family_deny_gate = std::sync::Arc::new(ExecFamilyDenyGate::new(
        config.exec_config_path.clone(),
        config.deny_audit_hook.clone(),
    ));
    if let Some(ref workspace) = config.workspace {
        // exec 族围栏**恒上膛**：restrict 硬编码 true，不受 config
        // agents.defaults.restrict_to_workspace 控制——部署改 config 关
        // 不掉 exec 围栏，运行时唯一解锁 = editor 开关闸（上方 editor_gate
        // 提取，消费口径见 loop_tools::cwd_gate_allows）。2026-11-10 事故
        // 根因链一环（exec/run_script 共用本行；background_start 另有一行）。
        let restrict = true;
        // exec deny 自定义词表接线（2026-11-08 激活死键）。语义见
        // `exec_deny_custom_enabled` 字段注：仅「开关开 + 词表非空」走
        // `new_with_config` 自定义臂；其余形态一律 `new`（内置默认词表，
        // 与接线前行为逐字节一致）。Go 版 `enable=false` 的全放行臂
        // 不暴露在本装配字段（默认缺席=false→默认词表）；config 层的
        // 唯一全放行出口 = `tools.exec.deny_enabled` 总开关（2026-12-09
        // 用户拍板，**生产热读路径生效**——本构造字段不感知、热读失败
        // 兜底快照恒有防线），Dashboard 危险闸页面顶部开关。
        let deny_custom_active =
            config.exec_deny_custom_enabled && !config.exec_deny_custom_patterns.is_empty();
        let exec_base = if deny_custom_active {
            let patterns: Vec<&str> = config
                .exec_deny_custom_patterns
                .iter()
                .map(|s| s.as_str())
                .collect();
            tracing::info!(
                "[Tools] exec custom deny patterns active ({} entries)",
                patterns.len()
            );
            ExecTool::new_with_config(workspace, restrict, Some(&patterns))
        } else {
            if config.exec_deny_custom_enabled {
                // 开关开了但词表空：回落内置默认词表（与 new_with_config
                // 空表臂同语义），warn 留痕——用户显式开过开关，值得一句。
                tracing::warn!(
                    "[Tools] tools.exec.enable_deny_patterns=true but custom_deny_patterns \
                     is empty — falling back to builtin default deny patterns"
                );
            }
            ExecTool::new(workspace, restrict)
        };
        // [SEALED 2026-11-08] 旧模式（执行中输出不可见）：裸 `ExecTool::new`
        // 注册——exec 运行期间 Chat 页无中间输出。保留备查；恢复 = 把下面
        // new_with_output_hook 分支换回这三行。
        // tools.insert(
        //     "exec".to_string(),
        //     Box::new(ExecTool::new(workspace, restrict)),
        // );
        // ── 新模式（执行中输出流）：exec_output_tx 在场 → hook 闭包把
        // 排水 tee 的尾窗以 ToolOutput 事件发进同一 broadcast（web pump
        // 默认 tool_event 路径消费）；tx 缺席（基线/测试/exec_worker）→
        // 旧行为构造，逐字节一致。
        let exec_tool = if let Some(tx) = config.exec_output_tx.clone() {
            exec_base.with_output_hook({
                let tx = tx.clone();
                Arc::new(move |ctx: &RequestContext, tail: &str, total_bytes: u64| {
                    // vault 计划 P2（2026-11-11）：实时尾窗过本调用掩码池
                    // （ctx.secrets，dispatch 在 execute 前注入）——明文回显
                    // 在进事件广播前遮蔽。尽力而为边界：凭据恰被滑窗轮转切
                    // 半的极端时序仍可能漏帧（权威面=结果掩码臂恒全量）。
                    let masked = if ctx.secrets.is_empty() {
                        tail.to_string()
                    } else {
                        crate::r#loop::session_secrets::mask_secrets_in_result(
                            tail,
                            ctx.secrets.as_ref(),
                        )
                    };
                    let _ = tx.send(nemesis_types::agent::AgentEvent::ToolOutput {
                        session_key: ctx.session_key.clone(),
                        chat_id: ctx.chat_id.clone(),
                        // call_id 置空：dispatch call_id 工具层不可见
                        // （ToolEventHook 层私有）——前端按「会话内最后
                        // 一个 running exec 行」归属。
                        call_id: String::new(),
                        tool: "exec".to_string(),
                        tail: masked,
                        total_bytes,
                    });
                })
            })
        } else {
            exec_base
        };
        // 统一围栏（2026-12-23）：cwd 放行域 = 主根 ∪ boundary.extra_roots
        // （`WorkspaceBoundary::allows_cwd`）；boundary 缺席 = 单根基线
        // （resolve_cwd 旧行为字节不变）。
        let exec_tool = match config.workspace_boundary.as_ref() {
            Some(boundary) => exec_tool.with_boundary(boundary.clone()),
            None => exec_tool,
        };
        let exec_tool = exec_tool
            // timeout clamp 上限（2026-11-08 config 化）：None = 600 旧行为。
            // editor 开关围栏闸：链尾统一注入（None = 旧行为字节不变）。
            // exec 超时收编（2026-11-16 B43）：gateway 注册表单例注入——超时
            // 不杀，收编后台继续跑 + 完成唤醒回灌；executor 分离/测试构造
            // （注册表缺席）= 树杀旧行为字节不变。
            // 热读源（2026-11-20 C4）：Some = 消费点现读 `tools.exec` 段
            // （改键下次执行即生效）；None = 上方构造期值旧行为。
            // deny 审计钩子（2026-11-20 危险闸）：Some = 命中落审计链。
            .with_max_timeout_secs(config.exec_max_timeout_secs.unwrap_or(600))
            .with_editor_gate(editor_gate.clone())
            .with_background_registry(config.background_registry.clone())
            .with_exec_config_path(config.exec_config_path.clone())
            .with_deny_audit_hook(config.deny_audit_hook.clone());
        tools.insert("exec".to_string(), Box::new(exec_tool));
        // [SEALED 2026-11-08] exec_async 封存（用户拍板，实现保留不删除）。
        // 根因：fire-and-forget（管道只接不排，64KB 写满即死锁）+ 无
        // job_id/kill/完成唤醒；描述文本「启动一个应用并立即返回」主动诱导
        // 模型在 GUI 场景绕开 background_start 的完成唤醒路径（2026-11-08
        // 用户亲测实录）。用例由 background_start/output/kill/steer +
        // 完成唤醒全覆盖。恢复 = 取消下面注释（同步恢复 capability.rs
        // mini/normal 白名单条目 + nemesis-prompts tools.rs 表条目——三面
        // 一致才完整供给）。
        // tools.insert(
        //     "exec_async".to_string(),
        //     Box::new(AsyncExecTool::new(workspace, restrict)),
        // );

        // run_script: interpreter-driven script execution for the workflow
        // `script` node. Listed in MOVE_TOOLS so executor separation / sandbox
        // contains workflow scripts identically to `exec`. Returns structured
        // {stdout,stderr,exit_code} (not flattened), preserving the script
        // node's output contract.
        // 统一围栏（2026-12-23）：cwd 放行域同 exec（allows_cwd 多根）。
        let run_script = match config.workspace_boundary.as_ref() {
            Some(boundary) => {
                RunScriptTool::new(workspace, restrict).with_boundary(boundary.clone())
            }
            None => RunScriptTool::new(workspace, restrict),
        };
        tools.insert(
            "run_script".to_string(),
            Box::new(
                run_script
                    .with_editor_gate(editor_gate.clone())
                    // BUG-20261212-086/087：家族 deny 门（词表执法 + timeout 帽）。
                    .with_deny_gate(std::sync::Arc::clone(&family_deny_gate)),
            ),
        );

        // Bootstrap completion tool — deletes BOOTSTRAP.md after initialization.
        tools.insert(
            "complete_bootstrap".to_string(),
            Box::new(BootstrapTool::new(workspace)),
        );

        // build/test runner with focused output. In
        // MOVE_TOOLS (builds write target/; executor separation & sandbox
        // should contain it; plan mode blocks it via the same derivation).
        // 统一围栏 + editor 闸（2026-12-23）：新增 `cwd` 参数，放行域 =
        // 主根 ∪ boundary.extra_roots（exec 族同源 resolve_cwd）；缺省仍 =
        // workspace 根。deny 门（阶段命令词表执法）照旧。
        let mut run_checks = RunChecksTool::new(workspace)
            // BUG-20261212-086：家族 deny 门（阶段命令词表执法）。
            .with_deny_gate(std::sync::Arc::clone(&family_deny_gate))
            .with_editor_gate(editor_gate.clone());
        if let Some(ref boundary) = config.workspace_boundary {
            run_checks = run_checks.with_boundary(boundary.clone());
        }
        tools.insert("run_checks".to_string(), Box::new(run_checks));
    }

    // background process trio — needs BOTH a workspace (cwd
    // resolution / boundary) and a gateway-level registry. NOT in MOVE_TOOLS:
    // job handles live in this registry (gateway process lifetime), so a
    // per-call executor child could not own them — see background_registry.rs
    // top docs. exec_worker passes background_registry: None ⇒ not registered
    // there.
    if let (Some(workspace), Some(registry)) = (
        config.workspace.as_deref(),
        config.background_registry.as_ref(),
    ) {
        // background_start 围栏恒上膛（同 exec/run_script 的 restrict=true
        // 硬编码；config 关不掉，运行时唯一解锁 = editor 开关闸）。
        let restrict = true; // cwd confined to workspace, same as exec
        // 统一围栏（2026-12-23）：cwd 放行域同 exec（allows_cwd 多根）。
        let background_start = match config.workspace_boundary.as_ref() {
            Some(boundary) => BackgroundStartTool::new(workspace, restrict, Arc::clone(registry))
                .with_boundary(boundary.clone()),
            None => BackgroundStartTool::new(workspace, restrict, Arc::clone(registry)),
        };
        tools.insert(
            "background_start".to_string(),
            Box::new(
                background_start
                    .with_editor_gate(editor_gate.clone())
                    // BUG-20261212-086：家族 deny 门（command 词表执法）。
                    .with_deny_gate(std::sync::Arc::clone(&family_deny_gate)),
            ),
        );
        tools.insert(
            "background_output".to_string(),
            Box::new(BackgroundOutputTool::new(Arc::clone(registry))),
        );
        tools.insert(
            "background_kill".to_string(),
            Box::new(BackgroundKillTool::new(Arc::clone(registry))),
        );
        tools.insert(
            "background_steer".to_string(),
            Box::new(BackgroundSteerTool::new(Arc::clone(registry))),
        );
    }

    // Cron tool (mirrors Go's CronTool).
    if let Some(ref cron_svc) = config.cron_service {
        tools.insert(
            "cron".to_string(),
            Box::new(CronTool::new(Arc::clone(cron_svc))),
        );
    }

    // (half): claude CLI delegation — opt-in (config flag, default
    // false) AND the CLI must be locatable. Absent CLI ⇒ not registered
    // (graceful degradation, one info line). The probe is cached for the
    // process lifetime (static OnceLock).
    if config.claude_code_tool_enabled {
        static CLI_PROBE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        let cli = CLI_PROBE.get_or_init(claude_code_tool::find_claude_cli);
        match cli {
            Some(path) => {
                info!(
                    "[Tools] claude_code delegation tool registered (cli: {})",
                    path
                );
                tools.insert(
                    "claude_code".to_string(),
                    Box::new(claude_code_tool::ClaudeCodeTool::new(
                        path.clone(),
                        config.claude_code_tool_timeout_secs,
                        Some(&config.claude_code_tool_permission_mode),
                    )),
                );
            }
            None => {
                info!(
                    "[Tools] claude_code_tool enabled in config but claude CLI not found on PATH; tool not registered"
                );
            }
        }
    }

    // (other half): Codex CLI delegation — same opt-in + probe shape.
    if config.codex_tool_enabled {
        static CODEX_PROBE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        let cli = CODEX_PROBE.get_or_init(codex_tool::find_codex_cli);
        match cli {
            Some(path) => {
                info!("[Tools] codex_delegate tool registered (cli: {})", path);
                tools.insert(
                    "codex_delegate".to_string(),
                    Box::new(codex_tool::CodexTool::new(
                        path.clone(),
                        config.codex_tool_timeout_secs,
                        Some(&config.codex_tool_sandbox),
                    )),
                );
            }
            None => {
                info!(
                    "[Tools] codex_tool enabled in config but codex CLI not found on PATH; tool not registered"
                );
            }
        }
    }

    // read-only LSP semantic-code tool — same opt-in + probe
    // shape: config opts in AND at least one language server on PATH.
    // Absent/failed probe ⇒ tool not registered at all (no dead schema).
    #[cfg(feature = "lsp")]
    if config.lsp_tool_enabled {
        static LSP_PROBE: std::sync::OnceLock<Vec<&'static str>> = std::sync::OnceLock::new();
        let available = LSP_PROBE.get_or_init(|| {
            nemesis_lsp::registry::probe_available()
                .iter()
                .map(|l| l.label())
                .collect()
        });
        if available.is_empty() {
            info!(
                "[Tools] lsp_tool enabled in config but no language server \
                 (rust-analyzer/gopls/typescript-language-server/pyright/clangd) \
                 found on PATH; tool not registered"
            );
        } else {
            info!(
                "[Tools] lsp tool registered (language servers on PATH: {})",
                available.join(", ")
            );
            // external singleton manager when provided (gateway-owned,
            // shutdown_all-reachable); self-built fallback otherwise.
            let mut lsp_impl = match config.lsp_manager.clone() {
                Some(mgr) => lsp_tool::LspTool::with_manager(mgr),
                None => {
                    lsp_tool::LspTool::new(config.lsp_tool_timeout_secs, config.lsp_tool_idle_secs)
                }
            };
            // rename 落盘闸宿主——与 web_fetch 的 ssrf 注入同构
            // （SharedToolConfig.security 是起的统一注入点）。
            // cfg 双形态：security feature 下字段是 Option<Arc<SecurityPlugin>>
            // （clone 增引用计数）；no-security 编译降级 Option<>（Copy 直接
            // 移动，clone 会吃 clone_on_copy）。此前注释「workspace 门禁不触发」
            // 的单一.clone() 写法在 workspace clippy 实证会红
            // （agent lib 以 security 关形态进图），双形态写法两头都合法。
            #[cfg(feature = "security")]
            {
                lsp_impl.security = config.security.clone();
            }
            #[cfg(not(feature = "security"))]
            {
                lsp_impl.security = config.security;
            }
            // rename 落盘挂工作区边界（与 write_file
            // 等文件工具同一实例——纵深防御第二道闸覆盖 rename 这条写路径）。
            if let Some(ref boundary) = config.workspace_boundary {
                lsp_impl = lsp_impl.with_boundary(boundary.clone());
            }
            tools.insert("lsp".to_string(), Box::new(lsp_impl));
        }
    }

    // Forge tools (mirrors Go's forgeTools registration in bot_service.go).
    // Registered when forge executor is provided (i.e. forge.enabled = true).
    #[cfg(feature = "forge")]
    {
        if let Some(ref forge_executor) = config.forge_executor {
            let forge_defs = nemesis_forge::forge_tools::forge_tool_definitions();
            let forge_count = forge_defs.len();
            for def in &forge_defs {
                let bridge = ForgeBridgeTool::new(
                    def.name.clone(),
                    def.description.clone(),
                    def.parameters.clone(),
                    Arc::clone(forge_executor),
                );
                tools.insert(def.name.clone(), Box::new(bridge));
            }
            info!("[AgentTools] Registered {} forge tools", forge_count);
        }
    }

    // MCP discovery and listing tools.
    // BUG-20261123-037：mcp_discover stdio 臂 cwd 锚 workspace 根（注册点
    // 有边界上下文；None = 旧行为）。
    let mcp_discover_cwd = config.workspace_boundary.as_ref().map(|b| b.root.clone());
    tools.insert(
        "mcp_discover".to_string(),
        Box::new(McpDiscoverTool::new().with_cwd(mcp_discover_cwd)),
    );
    tools.insert(
        "cli_reference".to_string(),
        Box::new(CliReferenceTool::new()),
    );
    // (sixth batch): cross-session history full-text search.
    #[cfg(feature = "history-search")]
    tools.insert(
        "history_search".to_string(),
        Box::new(HistorySearchTool::new()),
    );
    // （BUG-20261118-095）mcp_list 注册恒在（生产恒注册工具面）；执行
    // 走 dispatch 拦截（可见性过滤 + registry 真值渲染），execute 是
    // 诚实报错安全网。
    tools.insert("mcp_list".to_string(), Box::new(McpListTool));
    // 惰性供给 meta 工具（供给闸在 build_tool_defs，dispatch 拦截解包；
    // lazy off 时供给面不出现——注册恒在，行为零变化由双闸保证）。
    tools.insert("mcp_call".to_string(), Box::new(McpCallTool));
    // 建设：惰性 schema 供给取回工具（同上形态——注册恒在，供给闸钉死
    // 在 schema_lazy 旗标，dispatch 拦截渲染 registry 真实 schema 并记账）。
    tools.insert("tools_schema_get".to_string(), Box::new(ToolsSchemaGetTool));

    // Workflow tool — 单工具多 action（2026-11-06 三合一收编，对齐 forge
    // 形态；2026-11-07 增 apply 成四动作）：action=run 触发已注册工作流 /
    // action=create（对话生成）把 AI 生成的定义存草稿 / action=apply 把草稿
    // 登记进引擎（与工作流页应用按钮同一 DraftStore::apply 路径）/ action=
    // capabilities 查节点类型与 config 字段清单。
    #[cfg(feature = "workflow")]
    {
        if let Some(ref engine) = config.workflow_engine {
            tools.insert(
                "workflow".to_string(),
                Box::new(WorkflowTool::new(engine.clone())),
            );
            info!("[AgentTools] Registered workflow tool (action=run/create/apply/capabilities)");
        }
    }

    // /：workspace 写租约——`workspace_lease` 配置时把写类工具换成
    // LeaseGuardTool 委派包装（协议面/预览面全量透传 inner，模型 schema
    // 与 checkpoint 安全网不变；执行面 acquire → inner.execute → drop 释
    // 放，宽限 30s 超时诚实拒绝）。**包装层接线**：不动 dispatch 流；插
    // 在边界块之后——inner 是带界的生产形态（租约是协调机制不是安全闸，
    // 边界/安全 8 层照常在 inner 生效）。exec 不包（v1 诚实边界：命令面
    // 包装拦不到 exec 的效果面写）。
    if let Some(ref lease) = config.workspace_lease {
        let mut wrapped = 0usize;
        for name in crate::workspace_lease::LEASE_WRITE_TOOLS {
            if let Some(inner) = tools.remove(name) {
                tools.insert(
                    (*name).to_string(),
                    Box::new(crate::workspace_lease::LeaseGuardTool::new(
                        Arc::from(inner),
                        lease.clone(),
                    )),
                );
                wrapped += 1;
            }
        }
        info!("[AgentTools] lease guard wrapped {wrapped} write-class tools");
    }

    info!(
        "[AgentTools] Registered {} shared tools (web={}, cluster={}, spawn={}, workflow={})",
        tools.len(),
        config.web_search.is_some(),
        config.cluster_rpc.is_some(),
        config.spawn.is_some(),
        config.workflow_engine.is_some(),
    );

    tools
}

// ===========================================================================
// WorkflowTool — agent 侧工作流单工具（run/create/apply/capabilities 四动作）。
// ===========================================================================
/// Register extended tools including web search, memory, and skills.
///
/// Returns all tools: default + extended.
pub fn register_extended_tools(
    web_config: Option<WebSearchConfig>,
    cluster_config: Option<ClusterRpcConfig>,
    spawn_config: Option<SpawnConfig>,
) -> HashMap<String, Box<dyn Tool>> {
    let shared_config = SharedToolConfig {
        web_search: web_config,
        cluster_rpc: cluster_config,
        spawn: spawn_config,
        spawn_slot: None,
        steer_slot: None,
        context_status_slot: None,
        experts: None,
        skills_registry: None,
        skills_loader: None,
        bot_artifacts_root: None,
        workspace: None,
        cron_service: None,
        claude_code_tool_enabled: false,
        claude_code_tool_timeout_secs: None,
        claude_code_tool_permission_mode: String::new(),
        codex_tool_enabled: false,
        codex_tool_timeout_secs: None,
        codex_tool_sandbox: String::new(),
        lsp_tool_enabled: false,
        lsp_tool_timeout_secs: None,
        lsp_tool_idle_secs: None,
        #[cfg(feature = "lsp")]
        lsp_manager: None,
        forge_executor: None,
        forge: None,
        memory_executor: None,
        workflow_engine: None,
        approval_manager: None,
        skills_manage_approval: false,
        skills_install_gate_slot: None,
        skills_install_policy: None,
        security: None,
        workspace_boundary: None,
        sleep_budget: None,
        knowledge: None,
        todo: None,
        background_registry: None,
        exec_output_tx: None,
        exec_max_timeout_secs: None,
        question_broker: None,
        hardware_tools_enabled: false,
        message_tools_enabled: false,
        hardware_policy: None,
        exec_deny_custom_enabled: false,
        exec_deny_custom_patterns: Vec::new(),
        deny_audit_hook: None,
        exec_config_path: None,
        workspace_lease: None,
        plan_present: None,
        turn_deliverables: None,
    };
    register_shared_tools(&shared_config)
}
