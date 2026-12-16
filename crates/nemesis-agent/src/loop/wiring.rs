//! 其余装配 setter 与访问器：observer/cluster/security/session_store/data_store/forge/route_resolver/channel_manager/state_manager/continuation/estop/approval/question/memory 族/workflow_engine/agent_event_tx、wiring_status、get_registry/get_cluster/provider_arc/config_mut。
//!
//! 自 `loop.rs` 物理搬迁；语义零变化。
#[cfg(not(target_os = "linux"))]
use super::prelude::*;
use super::*;

impl AgentLoop {
    /// 对话生成：装配工作流引擎引用。工厂在 loop 构造后从
    /// SharedResources.workflow_engine 调用（feature-gated：no-workflow
    /// 编译不存在此方法）。
    #[cfg(feature = "workflow")]
    pub fn set_workflow_engine(
        &self,
        engine: std::sync::Arc<nemesis_workflow::engine::WorkflowEngine>,
    ) {
        *self.workflow_engine.write() = Some(engine);
    }

    /// 绑定全局急停状态。工厂每次重建 loop 都调一次，所以急停状态在 agent
    /// 重启后自动保持（状态本体在 `SharedResources` 上，不在 loop 上）。
    pub fn set_estop(&self, estop: Arc<crate::estop::EstopState>) {
        *self.security.estop.write() = Some(estop);
    }

    /// 装配审批响应端（gateway 把 WebApprovalManager 挂上来；重复调用
    /// 覆盖前值）。WSAPI approval handler 经 `approval_responder()` 触达。
    pub fn set_approval_responder(
        &self,
        responder: Arc<dyn nemesis_types::agent::ApprovalResponder>,
    ) {
        *self.security.approval_responder.write() = Some(responder);
    }

    /// 取审批响应端（未装配 = `None`——handler 诚实报「未装配」）。
    pub fn approval_responder(&self) -> Option<Arc<dyn nemesis_types::agent::ApprovalResponder>> {
        self.security.approval_responder.read().clone()
    }

    /// 挂结构化提问响应端（gateway 装配 WebQuestionBroker 后调用）。
    pub fn set_question_responder(
        &self,
        responder: Arc<dyn nemesis_types::agent::QuestionResponder>,
    ) {
        *self.security.question_responder.write() = Some(responder);
    }

    /// 取提问响应端（未装配 = `None`——handler 诚实报「未装配」）。
    pub fn question_responder(&self) -> Option<Arc<dyn nemesis_types::agent::QuestionResponder>> {
        self.security.question_responder.read().clone()
    }

    /// 装配 doom-loop 审批提问端（gateway 与 responder 注入同一
    /// WebQuestionBroker Arc——同一 broker 的两个 trait 各挂一槽）。
    /// 未装配 = escalation 审批化不可用（诚实回退现行为）。
    ///
    /// 件3 层1：loop 挂了 hooks 桥时在 asker 外套
    /// [`crate::cc_hooks::ObservingQuestionAsker`]——提问发起前发
    /// `Notification`（kind=question, layer=loop），委托原样透传。网关在
    /// loop 构建后才调 setter（runtime 装配期），此处包装即最终生效；无桥
    /// （集群/裸构建）原样直挂零开销。
    pub fn set_question_asker(&self, asker: Arc<dyn nemesis_types::agent::QuestionAsker>) {
        let asker: Arc<dyn nemesis_types::agent::QuestionAsker> = match self.cc_hooks_bridge() {
            Some(bridge) => Arc::new(crate::cc_hooks::ObservingQuestionAsker::new(asker, bridge)),
            None => asker,
        };
        *self.security.question_asker.write() = Some(asker);
    }

    /// 取审批提问端（未装配 = `None`）。
    pub(crate) fn question_asker(&self) -> Option<Arc<dyn nemesis_types::agent::QuestionAsker>> {
        self.security.question_asker.read().clone()
    }

    /// （2026-12-10 doom 卡接入技术总监前置裁决计划 批1）：装配 doom
    /// 终级卡前置总监裁决 hook——A端主 gateway loop 专用（项目/集群/
    /// headless 不装配，它们没有卡）。escalation 硬停时 `check_escalation`
    /// 先问 hook（两轮预算内 Remedy = 指令注入续跑 + 签名重臂 L3 窗口），
    /// Exhausted/Unavailable/hook 缺席 = 落终级卡（现状零回归）。
    pub fn set_doom_director_hook(&self, hook: Arc<dyn crate::turn_guard::DoomDirectorHook>) {
        *self.security.doom_director_hook.write() = Some(hook);
    }

    /// 取 doom 总监前置 hook（未装配 = `None`；跨 crate 测试断言用 pub）。
    pub fn doom_director_hook(&self) -> Option<Arc<dyn crate::turn_guard::DoomDirectorHook>> {
        self.security.doom_director_hook.read().clone()
    }

    /// 装配免打扰运行时态（Part 2，gateway 与 auditor /
    /// web security handler 同一 Arc）。消费方变迁（循环干预
    /// 阶梯）：`check_escalation` 的免打扰直批分支已删（终级卡 bypass，
    /// 任何自动化开关压不掉）；auditor 侧的审批直批块走
    /// nemesis-security 内部同 Arc，不经本槽。本槽保留=注入面不破坏
    /// （wiring 回环测试消费），当前无生产读取点。
    #[cfg(feature = "security")]
    pub fn set_approval_auto_approve(
        &self,
        state: Arc<nemesis_security::approval_auto::ApprovalAutoApproveState>,
    ) {
        *self.security.approval_auto.write() = Some(state);
    }

    /// 免打扰是否生效（未装配/开关关 = false）。（起
    /// `check_escalation` 不再读它——终级卡不可自动批；仅测试消费。）
    #[cfg(feature = "security")]
    #[allow(dead_code)]
    pub(crate) fn approval_auto_enabled(&self) -> bool {
        self.security
            .approval_auto
            .read()
            .as_ref()
            .is_some_and(|s| s.enabled())
    }

    /// 装配凭据免打扰运行时态（2026-11-23 ABCD 批 A，gateway 与
    /// web vault handler 同一 Arc；approval_auto 同款双注入）。dispatch
    /// 凭据闸 v1 卡臂消费：`enabled() ∨ auditor.approval_auto_enabled()`
    /// 任一开即免卡直放（无人值守语义，不依赖审批通道）；同时是统计面
    /// counters/records 的载体。未装配 = None = 卡路径照旧。
    #[cfg(feature = "security")]
    pub fn set_credential_auto_approve(
        &self,
        state: Arc<nemesis_security::credential_auto::CredentialAutoApproveState>,
    ) {
        *self.security.credential_auto.write() = Some(state);
    }

    /// （凭据 vault）：装配凭据索要卡 broker（gateway init_agent 一次性；
    /// 重复调用覆盖——agent 重启重建 broker 后以最新为准）。
    pub fn set_credential_broker(&self, broker: Arc<dyn nemesis_types::agent::CredentialBroker>) {
        *self.security.credential_broker.write() = Some(broker);
    }

    /// 取凭据 broker（未装配 = `None`——Auth 臂走原终局零回归）。
    /// 起对外可见：TakeoverToolBridge 构造期快照捕获（回退态发卡面）。
    pub fn credential_broker(&self) -> Option<Arc<dyn nemesis_types::agent::CredentialBroker>> {
        self.security.credential_broker.read().clone()
    }

    /// 注册一个用户工具钩子。pre 在固定 security 闸之后、工具
    /// 执行之前运行；post 在执行之后、Forge 记录之前运行（详见
    /// `crate::hooks` 模块文档）。RwLock 注册——运行中随时可挂。
    pub fn add_tool_hook(&self, hook: Arc<dyn crate::hooks::ToolHook>) {
        self.hooks.tool_hooks.write().add(hook);
    }

    /// 注册一个 LLM 调用级钩子。pre 在 messages 组装后、
    /// LlmRequest observer 事件前运行（可 Append 提醒消息 / 拦下本轮）；
    /// post 在响应错误恢复后、LlmResponse observer 事件前运行（可
    /// Allow/Replace/有限 Retry/Block）。详见 `crate::hooks` 模块文档。
    pub fn add_llm_hook(&self, hook: Arc<dyn crate::hooks::LlmHook>) {
        self.hooks.llm_hooks.write().add(hook);
    }

    /// 注册一个 prompt/turn 生命周期钩子。on_user_prompt 在
    /// `run_with_trace` 顶部、消息进 history **之前**运行（拦截则模型
    /// 永远看不到该消息）；on_turn_end 在最终答案被接受后、Done 事件前
    /// 运行（可注入 feedback 要求再答一轮，预算封顶 fail-open）。
    pub fn add_lifecycle_hook(&self, hook: Arc<dyn crate::hooks::LifecycleHook>) {
        self.hooks.lifecycle_hooks.write().add(hook);
    }

    /// Wire the re-injection sender for the queue-drain path (round-5 review
    /// fix). The adapter passes a clone of the SAME mpsc sender that feeds
    /// `run_bus_arc`'s receiver, so a drained queued head re-enters the normal
    /// consumer loop and its reply gets full post-processing (rpc prefix,
    /// sent_in_round, error conversion). Call after the channel pair is
    /// created, before `run_bus_*` starts consuming.
    pub fn set_reinject_tx(
        &self,
        tx: tokio::sync::mpsc::Sender<nemesis_types::channel::InboundMessage>,
    ) {
        *self.reinject_tx.write() = Some(tx);
    }

    /// （snooze 排队）：暂停期消息恢复后的重注入入口——
    /// gateway 的 snooze replay hook 把 `take_session_pending` 取出的消息
    /// 逐条塞回本 loop 的入站通道，与 drain 重注入同纪律：走私有通道而
    /// 非 bus.publish_inbound（bus 广播会 re-match workflow message-triggers，
    /// 二次触发）。重放消息与新消息同权过完整 gate（暂停标记已摘，不再
    /// 享受排队豁免；busy 闸照常）。未接线（standalone）或通道已满/关闭
    /// = `false`（调用方把余量写回 pending，sweeper 下轮重试——自愈不丢失）。
    pub fn inject_inbound(&self, msg: nemesis_types::channel::InboundMessage) -> bool {
        let tx = self.reinject_tx.read().clone();
        match tx {
            Some(tx) => tx.try_send(msg).is_ok(),
            None => false,
        }
    }

    /// A3 活阴影探针（BUG-20261202-032）：gateway 装配 hold-probe hook
    /// 用——sweeper 对「持有区握有镜像对应活条目」的会话跳过 take（侧车
    /// 是活镜像非孤儿）。透传 [`crate::inbox::Inbox::holds_persisted`]。
    pub fn inbox_holds_persisted(&self, session_key: &str) -> bool {
        self.inbox.holds_persisted(session_key)
    }

    /// Stash the memory tool executor so the gateway can later attach an approval
    /// gate via `set_memory_approval_gate`. Called by the factory after building
    /// the shared tool config.
    #[cfg(feature = "memory")]
    pub fn set_memory_executor(&self, exec: Arc<nemesis_memory::memory_tools::MemoryToolExecutor>) {
        *self.memory.memory_executor.write() = Some(exec);
    }

    /// 装配自检读取器（BUG-20261130-104）：stash 的 memory executor。
    /// 装配测试断言「审批闸在场」的取数路径（闸存于 executor 内部）。
    #[cfg(feature = "memory")]
    pub fn memory_executor(&self) -> Option<Arc<nemesis_memory::memory_tools::MemoryToolExecutor>> {
        self.memory.memory_executor.read().clone()
    }

    /// .1 (sixth batch): wire the auto-inject channel — the memory manager
    /// (read-only retrieval) plus the `auto_inject`/`top_k` flags read from
    /// `config.enhanced_memory.json`. Passing `auto_inject=false` (the
    /// default everywhere) keeps the loop byte-identical to pre-.1.
    /// The `manager` param is cfg-gated: absent (and so not suppressable)
    /// under `--no-default-features` — memory injection is a no-op there.
    #[cfg(feature = "memory")]
    pub fn set_memory_inject(
        &self,
        manager: Option<Arc<nemesis_memory::manager::MemoryManager>>,
        auto_inject: bool,
        top_k: usize,
    ) {
        *self.memory.memory_inject_manager.write() = manager;
        *self.memory.memory_inject_cfg.write() = (auto_inject, top_k);
    }

    /// .1 stub (memory feature off): accepts only the flags (the manager
    /// param doesn't exist without the memory crate). Injection stays off —
    /// `memory_inject_cfg` records `(false, _)` from the real builder, but
    /// `prefetch_memory_context` returns None regardless (no manager).
    #[cfg(not(feature = "memory"))]
    pub fn set_memory_inject(&self, auto_inject: bool, top_k: usize) {
        *self.memory.memory_inject_cfg.write() = (auto_inject, top_k);
    }

    /// v3 批次 4（①）：装配注入通道的会话域解析器（与 memory 工具的
    /// `with_session_domain_resolver` 同源同语义——单一真相源
    /// `session_home::resolve_session_memory_domain`，装配侧闭包注入）。
    /// `Some(dir)` = 会话私有域 manager；`None` = 回落固定臂
    /// （`set_memory_inject` 的 manager——主 loop=主域、项目 loop=项目
    /// 域/自建域）。不装（缺省）= 全部会话走固定臂（行为零变化）。
    /// 解析器在装配闭包侧自缓存（loop 槽纯路由，per-round 调用零重建）。
    #[cfg(feature = "memory")]
    pub fn set_memory_inject_domain_resolver(
        &self,
        resolver: Option<
            Arc<dyn Fn(&str) -> Option<Arc<nemesis_memory::manager::MemoryManager>> + Send + Sync>,
        >,
    ) {
        *self.memory.memory_inject_domain_resolver.write() = resolver;
    }

    /// Attach an approval gate to the memory executor (if one was stashed). After
    /// this, agent `memory_store`/`memory_forget` calls require approval.
    ///
    /// executor 未 stash 时原为静默 no-op——BUG-20261130-104 的隐身根因
    /// （集群 loop 装配把本调用放在 `set_memory_executor` 之前 350 行，闸
    /// 恒缺席两周无人察觉）。现 WARN 揪出：调用本函数前必须先 stash
    /// executor，缺席 = 装配顺序错误。
    ///
    /// 调用方契约（BUG-20261204-046）：调用前必须以「memory 功能装配信号」
    /// 守卫（`memory_manager.is_some()`——与 executor 构造同源），不得以
    /// executor 在场与否守卫（那会把真装配错误静默化）。功能关闭的合法
    /// 缺席由调用方守卫拦下，本函数 WARN 只留给真装配错误。
    #[cfg(feature = "memory")]
    pub fn set_memory_approval_gate(
        &self,
        gate: Arc<dyn nemesis_memory::memory_tools::MemoryApprovalGate>,
    ) {
        let exec = self.memory.memory_executor.read().clone();
        match exec {
            Some(ref e) => e.set_approval_gate(gate),
            None => tracing::warn!(
                "[AgentLoop] set_memory_approval_gate ignored: memory executor not stashed \
                 (call set_memory_executor first — assembly-order bug, gate silently absent)"
            ),
        }
    }

    /// Set the channel manager reference for listing enabled channels.
    /// Mirrors Go's `SetChannelManager()`.
    pub fn set_channel_manager(&self, enabled_channels: Vec<String>) {
        *self.channel_manager_channels.lock() = enabled_channels;
    }

    /// Set the state manager for recording last channel/chat ID.
    /// Mirrors Go's `state.NewManager(workspace)`.
    pub fn set_state_manager(
        &mut self,
        mgr: Arc<nemesis_state::workspace_state::WorkspaceStateManager>,
    ) {
        self.state_manager = Some(mgr);
        debug!("[AgentLoop] State manager configured");
    }

    /// Get the state manager (if configured).
    ///
    /// Layer B：设备服务通知路由需要实时 last channel——
    /// WorkspaceStateManager 是独立实例内存态（仅 new 时读盘一次），必须
    /// 共享 agent loop 持有的同一实例才能读到每轮 turn 的最新值。
    pub fn state_manager(
        &self,
    ) -> Option<Arc<nemesis_state::workspace_state::WorkspaceStateManager>> {
        self.state_manager.clone()
    }

    /// Set the observer callback for event emission.
    /// Mirrors Go's `SetObserverManager()`.
    pub fn set_observer_callback(
        &mut self,
        cb: Arc<dyn Fn(&str, &serde_json::Value) + Send + Sync>,
    ) {
        self.observer_callback = Some(cb);
        debug!("[AgentLoop] Observer callback configured");
    }

    /// Set the route resolver for multi-agent message routing.
    /// Mirrors Go's `AgentLoop.registry` (RouteResolver).
    /// When set, `process_inbound_message` uses the full 7-level priority
    /// cascade to determine agent and session key.
    pub fn set_route_resolver(&mut self, resolver: RouteResolver) {
        self.route_resolver = Some(resolver);
        info!("[AgentLoop] Route resolver configured");
    }

    /// Set identity links（canonical_name -> 平台 ID 列表）。
    /// 接线：config `session.identity_links` 的运行时注入口——route_message
    /// 组装 RouteInput 时随身携带，跨平台 DM 身份归并才真正生效。
    pub fn set_identity_links(&mut self, links: HashMap<String, Vec<String>>) {
        self.identity_links = links;
    }

    /// Set the cluster reference.
    ///
    /// Accepts an `Arc<dyn Any + Send + Sync>` to avoid a compile-time dependency
    /// on the `nemesis-cluster` crate. The concrete cluster instance should be
    /// wrapped with `Arc::new(cluster) as Arc<dyn Any + Send + Sync>`.
    /// Mirrors Go's `AgentLoop.cluster` field assignment.
    pub fn set_cluster(&mut self, cluster: Arc<dyn std::any::Any + Send + Sync>) {
        self.cluster = Some(cluster);
    }

    /// Get the cluster reference, if set.
    ///
    /// Returns `Option<&Arc<dyn Any + Send + Sync>>`. The caller is responsible
    /// for downcasting to the concrete cluster type. Mirrors Go's `GetCluster()`.
    pub fn get_cluster(&self) -> Option<&Arc<dyn std::any::Any + Send + Sync>> {
        self.cluster.as_ref()
    }

    /// Set the observer manager for event emission.
    /// Mirrors Go's `SetObserverManager()`.
    pub fn set_observer_manager(&mut self, mgr: Arc<nemesis_observer::Manager>) {
        self.observer_manager = Some(mgr);
    }

    /// Set the security plugin for pre-execution tool safety checks.
    /// Mirrors Go's SecurityPlugin registered via PluginManager.
    #[cfg(feature = "security")]
    pub fn set_security_plugin(&mut self, plugin: Arc<nemesis_security::pipeline::SecurityPlugin>) {
        self.security.security_plugin = Some(plugin);
    }

    /// Set the session store, replacing the default in-memory store.
    /// Call this to enable disk-persisted conversation history.
    pub fn set_session_store(&mut self, store: Arc<crate::session::SessionStore>) {
        self.session_store = Some(store);
    }

    /// Get the session store, if one is configured.
    ///
    /// Used by callers outside the main agent loop (e.g. cluster_agent) that need
    /// to read/write history via the same SessionStore the loop would use.
    pub fn session_store(&self) -> Option<&Arc<crate::session::SessionStore>> {
        self.session_store.as_ref()
    }

    /// typed checks 块捕获：任务 run 前建槽（`checks_capture` 模块文档是
    /// 语义真相源）。同会话键重复 begin = 覆盖（漏摘自愈，占用有界）。
    pub fn begin_checks_capture(&self, session_key: &str) {
        self.checks_capture.write().insert(
            session_key.to_string(),
            Arc::new(parking_lot::Mutex::new(Vec::new())),
        );
    }

    /// typed checks 块捕获：任务 run 后摘槽取记录（槽必移除，无泄漏）。
    /// 没跑检查 / 未 begin = 空列表（诚实缺席，交付 payload 不带 checks）。
    pub fn take_checks_capture(&self, session_key: &str) -> Vec<checks_capture::CheckRecord> {
        self.checks_capture
            .write()
            .remove(session_key)
            .map(|sink| std::mem::take(&mut *sink.lock()))
            .unwrap_or_default()
    }

    /// Set the continuation manager for async cluster RPC callbacks.
    ///
    /// When set, `cluster_continuation` messages intercepted by the bus loop
    /// will trigger snapshot loading and LLM resumption.
    pub fn set_continuation_manager(
        &mut self,
        manager: Arc<crate::loop_continuation::ContinuationManager>,
    ) {
        self.continuation_manager = Some(manager);
    }

    /// (devtool-upgrade)：列出重启时遗留在盘上的后台 subagent
    /// pending 快照（`bg_` 前缀，只读不删）。gateway 适配器启动期以这些 id
    /// 注入诚实丢失回执（后台任务是进程内 tokio 任务，gateway 重启即终止、
    /// 无对端可 poll）——回灌走正常续行路径，快照由 resume 自清。
    pub fn list_stale_bg_spawn_task_ids(&self) -> Vec<String> {
        self.continuation_manager
            .as_ref()
            .map(|m| m.list_bg_spawn_pending_sync())
            .unwrap_or_default()
    }

    /// Set the data store for recording LLM usage statistics.
    pub fn set_data_store(&mut self, store: Arc<nemesis_data::DataStore>) {
        self.data_store = Some(store);
    }

    /// 用量记账存储只读访问（全自动流转 / 二期 token 回传：cluster
    /// agent 执行完 peer_chat 任务后，以 session 聚合差值提取本轮 token
    /// 用量并随回调回传 master 记账）。未装配 = None。
    pub fn data_store(&self) -> Option<Arc<nemesis_data::DataStore>> {
        self.data_store.clone()
    }

    /// Set the Forge instance for experience collection.
    #[cfg(feature = "forge")]
    pub fn set_forge(&mut self, forge: Arc<nemesis_forge::forge::Forge>) {
        self.forge = Some(forge);
    }

    /// Forge 记录面观察窗（BUG-20261216-002 回归锁用）：工厂装配测试
    /// 断言「项目 loop / 集群 worker loop 已挂 forge」的读取面。与
    /// approval_responder / credential_broker 等同款 getter 先例。
    #[cfg(feature = "forge")]
    pub fn forge_handle(&self) -> Option<Arc<nemesis_forge::forge::Forge>> {
        self.forge.clone()
    }

    /// Get the observer manager, if set.
    /// Mirrors Go's `GetObserverManager()`.
    pub fn get_observer_manager(&self) -> Option<&Arc<nemesis_observer::Manager>> {
        self.observer_manager.as_ref()
    }

    /// Get the agent registry (bus mode).
    pub fn get_registry(&self) -> Option<&Arc<AgentRegistry>> {
        self.registry.as_ref()
    }

    /// Get a clone of the provider Arc.
    pub fn provider_arc(&self) -> Arc<dyn LlmProvider> {
        self.provider.read().clone()
    }

    /// Get a mutable reference to the agent config.
    pub fn config_mut(&mut self) -> &mut AgentConfig {
        &mut self.config
    }

    // -----------------------------------------------------------------------
    // Bus-integrated main loop
    // -----------------------------------------------------------------------

    /// 注入事件广播发送端（`SharedResources.agent_event_tx`）。
    /// 模式切换发布 `ModeChanged` 用；`None` = 发布静默跳过。
    pub fn set_agent_event_tx(
        &self,
        tx: Option<tokio::sync::broadcast::Sender<nemesis_types::agent::AgentEvent>>,
    ) {
        *self.agent_event_tx.write() = tx;
    }

    /// 注入会话执行统计 sink（nemesisbot
    /// `session_stats::SessionStatsAggregator` 装配）。`None` = 不统计。
    pub fn set_session_stats_sink(
        &self,
        sink: Option<std::sync::Arc<dyn crate::session_stats::SessionStatsSink>>,
    ) {
        *self.session_stats.write() = sink;
    }

    /// sink 上抛单点——槽空静默跳过（未装配路径零开销）。
    pub(crate) fn bump_session_stats(
        &self,
        session_key: &str,
        counter: crate::session_stats::StatCounter,
    ) {
        if let Some(sink) = self.session_stats.read().as_ref() {
            sink.bump(session_key, counter);
        }
    }

    /// ASM-08（横扫存量加固）：关键接线面快照。
    ///
    /// gateway 级装配点（主/集群/项目 loop）在装配完成时用它断言「该接的
    /// 都接了」，把 ①/F-/ASM-01 一族的「漏接静默」变成装配即炸
    /// （单测自己动手装配所以永远绿，生产装配的接线缺口只能在装配点掀）。
    /// 只报告状态不含策略——「哪些必须非空」的裁决归调用方
    /// （`agent_factory::assert_gateway_critical_wiring`）。`security_plugin`
    /// 条目仅 `security` feature 编入时出现。
    pub fn wiring_status(&self) -> Vec<(&'static str, bool)> {
        // security feature 关闭时无 push，mut 冗余——精确 cfg 门控。
        #[cfg_attr(not(feature = "security"), allow(unused_mut))]
        let mut status = vec![
            ("estop", self.security.estop.read().is_some()),
            ("workspace_root", self.workspace_root.read().is_some()),
            ("config_path", self.config_path.read().is_some()),
            ("pricing_store", self.pricing_store.read().is_some()),
        ];
        #[cfg(feature = "security")]
        status.push(("security_plugin", self.security.security_plugin.is_some()));
        status
    }
}
