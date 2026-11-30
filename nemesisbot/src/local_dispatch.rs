//! 本地档接收者单机执行器（网关装配面；看板执行团队双档 B2）。
//!
//! 本地档接收者（`self` 通用子代理 / `expert:<slug>` 雇用专家）= 本机
//! AgentLoop **任务级独立 loop 直驱**（`run_detached`：临时 instance 跑完
//! 即弃，不走总线、不写 session store / chat_log，但复用 `run_with_trace`
//! 全链路——安全 8 层 / guardian / tier / spill / turn_guard 全部同源生效）。
//! 执行结果直接从 `Done`/`Error` 提取写回看板——镜像集群回调 Route 0 全链
//! （write_back → spawn_board_review → R-9 重估波）。estop 触发/超时 = 诚实
//! FAILED 写回，不静默吞。
//!
//! 执行根裁决（submit 同步面）：issue.project_id → board 项目 directory →
//! registry canonical 匹配 → **项目 loop**（执行根 = 项目目录）+ 钉交付
//! 基线；无匹配 = 主持人 loop 回落 + WARN（执行根 = 主 workspace）——回落
//! 是诚实降级，不猜不静默换臂；有项目归属但项目 loop 不可用 = **诚实 Err**
//! （执行根错位会在错误的工作区跑项目任务，拒绝发车让漏斗②收账）。
//!
//! 会话键（usage 记账锚）：`board_dispatch/{task_id}` **斜杠形态**——后缀
//! 匹配 `aggregate_session_usage_by_task` 的 `LIKE '%/{task_id}'` 锚（集群
//! 先例 `cluster_rpc:{worker}/{task_id}` 同形），token 回传预算维对本地档
//! 同样生效。
//!
//! 交付捕获（根修）：绑定成功臂发车前钉项目目录 HEAD 为交付基线，
//! completed 收口时从项目目录就地 diff（复用 exec 捕获内核）+ 落账
//! deliveries 表 `{task_id}:branch`（集群回调链同款 record + 审计 shim）。
//! 任何捕获失败 = WARN 不阻断写回主链路（交付证据缺席可观测）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

// B2.4 编排穿透收敛：执行面 trait/注册表契约住 core backend 模块——
// 直连 import（不再经 handlers::board:: 再导出路径）。
use nemesis_workflow_core::backend::{
    BackendAdmission, BackendCandidate, DispatchRequest, ExecutionBackend,
    register_execution_backend,
};
use nemesis_workflow_core::dispatch::{LocalReceiver, parse_local_receiver};

use crate::agent_factory::shared::ModelProviderReloader;

/// 本地派发超时缺省（与 board.dispatch_timeout_secs 配置缺省一致）。
const DEFAULT_TIMEOUT_SECS: u64 = 3600;
/// 0=关表时的硬顶（执行器兜底不能跟「不限」走——与集群 stale 安全网
/// max(24h, …) 有界化同纪律；本地单任务 2h 足够宽）。
const HARD_CAP_SECS: u64 = 2 * 60 * 60;

/// 本地档派发会话键（单一构造点）：斜杠形态锚定 usage 记账
/// `LIKE '%/{task_id}'`（见模块头）。pub(crate) 供回归锁钉形态。
pub(crate) fn local_session_key(task_id: &str) -> String {
    format!("board_dispatch/{task_id}")
}

/// 网关侧本地执行器：项目 loop 管理器 / 看板 store / 评审依赖集 /
/// 专家资源层 / provider 重建器。全字段 Arc 化可 Clone——submit 同步面
/// 快照一份带进 spawn。
#[derive(Clone)]
pub(crate) struct GatewayLocalExecutor {
    projects_manager: Arc<crate::projects::manager::ProjectLoopManager>,
    board_store: Option<Arc<nemesis_board::BoardStore>>,
    workspace: PathBuf,
    home: PathBuf,
    moderator_loop: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    cluster: Arc<nemesis_cluster::cluster::Cluster>,
    /// 节点身份源（B1.4 拆出）：交付账本记账身份走它，编排层不直读
    /// cluster。装配层注入（生产 = ClusterNodeIdentity(cluster)）。
    identity: Arc<dyn nemesis_workflow_core::identity::NodeIdentity>,
    estop: Arc<nemesis_agent::estop::EstopState>,
    /// estop 冻结停车的 (种类, issue_id) 队列（与评审闭包共享同一份）。
    estop_parked: Arc<std::sync::Mutex<Vec<(crate::board_review::ParkedKind, i64)>>>,
    selfcheck: crate::board_review::SelfcheckRegistry,
    playtest: crate::board_review::PlaytestRegistry,
    /// 交付账本连接（根修）：completed 收口捕获落账
    /// `{task_id}:branch`（publish 查账键）。打不开 = 捕获缺席可观测，
    /// 不炸装配。
    task_db: Option<Arc<nemesis_taskstore::TaskDb>>,
    #[cfg(feature = "security")]
    security_slot:
        Option<Arc<std::sync::OnceLock<Option<Arc<nemesis_security::pipeline::SecurityPlugin>>>>>,
    /// 专家资源层（双档 B2）：`expert:<slug>` 接收者的名册/预检/策略面
    ///（与 SpawnTool 同一 store 句柄，fresh-read 策略）。None = 专家臂
    /// begin/submit 诚实报「专家子系统未装配」。
    experts: Option<nemesis_agent::loop_tools::ExpertsHandle>,
    /// 专家 model 覆盖的 provider 重建器（factory 同源；装配层注入）。
    reloader: Arc<ModelProviderReloader>,
    /// 在途任务取消令牌（B2：本地执行体按任务叫停面——cancel(task_id)
    /// 令牌直达 `run_detached` 执行链；任务收口自清，重派/rebalance
    /// 遍历注册表时本 backend 按令牌在场诚实回 true/false）。
    cancel_tokens:
        Arc<parking_lot::Mutex<HashMap<String, Arc<tokio_util::sync::CancellationToken>>>>,
}

/// 交付基线（submit 发车前钉住，带进等待任务）：基线 commit 是 diff
/// 基准（agent 合法 commit 移动 HEAD，HEAD 当基线 = diff 恒空失真，
/// delivery_gate 同族）；repo_dir 是捕获对象（执行根 = 项目目录）。
#[derive(Clone)]
struct DeliveryBaseline {
    repo_dir: PathBuf,
    baseline_commit: String,
}

impl GatewayLocalExecutor {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        projects_manager: Arc<crate::projects::manager::ProjectLoopManager>,
        board_store: Option<Arc<nemesis_board::BoardStore>>,
        workspace: PathBuf,
        home: PathBuf,
        moderator_loop: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
        cluster: Arc<nemesis_cluster::cluster::Cluster>,
        identity: Arc<dyn nemesis_workflow_core::identity::NodeIdentity>,
        estop: Arc<nemesis_agent::estop::EstopState>,
        estop_parked: Arc<std::sync::Mutex<Vec<(crate::board_review::ParkedKind, i64)>>>,
        selfcheck: crate::board_review::SelfcheckRegistry,
        playtest: crate::board_review::PlaytestRegistry,
        task_db: Option<Arc<nemesis_taskstore::TaskDb>>,
        experts: Option<nemesis_agent::loop_tools::ExpertsHandle>,
        reloader: Arc<ModelProviderReloader>,
        #[cfg(feature = "security")] security_slot: Option<
            Arc<std::sync::OnceLock<Option<Arc<nemesis_security::pipeline::SecurityPlugin>>>>,
        >,
    ) -> Self {
        Self {
            projects_manager,
            board_store,
            workspace,
            home,
            moderator_loop,
            cluster,
            identity,
            estop,
            estop_parked,
            selfcheck,
            playtest,
            task_db,
            experts,
            reloader,
            cancel_tokens: Arc::new(parking_lot::Mutex::new(HashMap::new())),
            #[cfg(feature = "security")]
            security_slot,
        }
    }

    /// issue.project_id → board 项目 directory → registry canonical
    /// 匹配。Ok(Some((id, name, dir))) = 可绑定（dir = 项目目录，交付
    /// 捕获对象）；Ok(None) = 无对应项目（回落主 loop）；Err = 解析 IO
    /// 失败（同样回落，但留 WARN 细节）。
    fn resolve_project_session(
        &self,
        issue_id: i64,
    ) -> Result<Option<(String, String, PathBuf)>, String> {
        let Some(store) = self.board_store.as_ref() else {
            return Ok(None);
        };
        let issue = store.get_issue(issue_id)?;
        let Some(pid) = issue.project_id else {
            return Ok(None);
        };
        let project = store.get_project(pid)?;
        let Some(directory) = project
            .directory
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        else {
            return Ok(None);
        };
        // 与注册链同一 canonical 表示（剥 verbatim），逐字节比较。
        let target = nemesis_path::paths::canonicalize_for_compare(std::path::Path::new(directory));
        let entry = crate::projects::registry::list_projects(self.projects_manager.registry_path())
            .into_iter()
            .find(|p| p.path == target);
        Ok(entry.map(|e| (e.id, e.name, target)))
    }

    /// 交付捕获 + 落账（根修：镜像集群回调记账语义——本地的
    /// 「回调」对应物就是 completed 写回）。基线透传 → exec 捕获内核就地
    /// diff（patch 留底 + wire 组装与集群同一函数）→ deliveries 表
    /// `{task_id}:branch`（publish 查账键）。无基线（绑定回落主 loop /
    /// 非 git 目录）= 无捕获：执行根不在项目目录时从项目目录 diff 是
    /// 错位证据，publish 诚实报无可发布物。
    fn capture_delivery(&self, task_id: &str, baseline: Option<&DeliveryBaseline>) {
        let Some(b) = baseline else {
            tracing::warn!(
                "[LocalDispatch] task {task_id} 无交付基线（项目解析失败/非 git 目录/绑定回落主 loop）——交付捕获缺席，publish 将诚实报无可发布物"
            );
            return;
        };
        let node_id = self.identity.node_id().to_string();
        #[cfg(feature = "security")]
        let security_plugin = self
            .security_slot
            .as_ref()
            .and_then(|slot| slot.get())
            .and_then(|opt| opt.as_ref());
        let recorded = capture_and_record_local_delivery(
            self.task_db.as_ref(),
            &b.repo_dir,
            &self.workspace,
            task_id,
            &node_id,
            &b.baseline_commit,
            #[cfg(feature = "security")]
            security_plugin,
        );
        if recorded {
            tracing::info!("[LocalDispatch] task {task_id} 交付已捕获入账（{task_id}:branch）");
        }
    }

    /// 写回 + 评审触发 + R-9 重估波（镜像 cluster_init.rs 回调 Route 0）。
    /// `generation` = 派发代际号回声（a ④ 写回闸拒绝旧代迟到回调）。
    fn finish(
        &self,
        task_id: &str,
        status: &str,
        response: &str,
        fail_class: &str,
        generation: Option<i64>,
    ) {
        let outcome = crate::commands::gateway::write_back_board_dispatch(
            &self.board_store,
            &self.workspace,
            task_id,
            status,
            response,
            fail_class,
            generation,
        );
        tracing::info!(
            "[LocalDispatch] task {task_id} 写回：is_board_task={} settled={} status={status}",
            outcome.is_board_task,
            outcome.settled
        );
        if let Some(review_issue_id) = outcome.issue_for_review
            && let Some(store) = self.board_store.as_ref()
        {
            crate::board_review::spawn_board_review(
                crate::board_review::BoardReviewDeps {
                    store: store.clone(),
                    workspace: self.workspace.clone(),
                    home: self.home.clone(),
                    moderator_loop: self.moderator_loop.clone(),
                    cluster: self.cluster.clone(),
                    identity: self.identity.clone(),
                    estop: self.estop.clone(),
                    estop_parked: self.estop_parked.clone(),
                    selfcheck: self.selfcheck.clone(),
                    playtest: self.playtest.clone(),
                    #[cfg(feature = "security")]
                    security_slot: self.security_slot.clone(),
                },
                review_issue_id,
            );
        }
        if outcome.settled
            && !self.estop.is_engaged()
            && let Some(store) = self.board_store.as_ref()
        {
            let store = store.clone();
            let actor = nemesis_board::Actor::system("board");
            let cluster = self.cluster.clone();
            tokio::spawn(async move {
                // B2.4 编排穿透收敛：候选投影（matcher 单一入口）+ 执行面
                // 解析 + 封存态现场求值（web 装配投影库现求值）后直调核心
                // sweep pub API（web sweep 薄壳只余装配消费面豁免）。
                let candidates = nemesis_web::handlers::board::matcher_candidates(&store, &cluster);
                let backend_of = |t: &str| {
                    nemesis_web::handlers::board::resolve_remote_backend(t, Some(&cluster), &store)
                };
                let (_cands, dispatched, failed) =
                    nemesis_workflow_core::dispatch::sweep_parked_dispatches_core(
                        nemesis_web::handlers::board::live_board_config().as_ref(),
                        &store,
                        &candidates,
                        &backend_of,
                        nemesis_web::handlers::board::unavailable::frozen_now(),
                        &actor,
                        false,
                    );
                if dispatched > 0 || failed > 0 {
                    tracing::info!("[LocalDispatch] R-9 重估波：重派 {dispatched} / 失败 {failed}");
                }
            });
        }
    }
}

impl ExecutionBackend for GatewayLocalExecutor {
    fn id(&self) -> &str {
        "local"
    }

    /// 候选池投影："self" 伪节点（本机直驱；本地档自动派发池 = `["self"]`
    /// 常量，core 选择器按此候选承接 auto 派发）。`expert:<slug>` 是**显式
    /// 定向**接收者，不进自动池——专家是稀缺定向资源，不自动选。
    fn declares(&self) -> Vec<BackendCandidate> {
        vec![BackendCandidate {
            id: "self".into(),
            name: "本机".into(),
            role: "worker".into(),
            tags: vec![],
            capabilities: vec![],
            professions: vec![],
            tier: None,
            runtime_backend: None,
        }]
    }

    /// 受理面：本地接收者词（`self` / `expert:<slug>`，core
    /// `parse_local_receiver` 单一解析源）。集群节点名 = false（注册表
    /// 探针序 cluster 在前自然命中集群 backend）。
    fn can_run(&self, req: &DispatchRequest) -> Result<bool, String> {
        Ok(parse_local_receiver(&req.target).is_some())
    }

    fn max_inflight(&self, _node_id: &str) -> Option<u32> {
        None
    }

    fn supports_file_anchor(&self, _node_id: &str) -> bool {
        true
    }

    /// 受理预检（admission seam：begin Err = 未受理，零记账——派发单不建、
    /// 漏斗②收账/停车，不静默换人）。专家接收者在此做**雇用三查**：
    /// 子系统在场 / 专家模式开（agents.experts.enabled fresh-read）/ 专家
    /// 可解析且 enabled（`resolve` 内含 disabled/空提示词拒绝）。通用
    /// 接收者（self）无前置条件。
    fn begin(&self, req: &DispatchRequest) -> Result<String, String> {
        if let Some(LocalReceiver::Expert(slug)) = parse_local_receiver(&req.target) {
            let Some(h) = self.experts.as_ref() else {
                return Err(format!(
                    "专家「{slug}」不可用：专家子系统未装配（接收者「{}」派发拒绝）",
                    req.target
                ));
            };
            if !(h.policy)().enabled {
                return Err(format!(
                    "专家「{slug}」不可用：专家模式未开启（agents.experts.enabled）"
                ));
            }
            // 可解析性 + enabled + 非空提示词（resolve 内含三拒）。
            (h.resolve)(&slug)?;
        }
        Ok(format!("local-{}", uuid::Uuid::new_v4()))
    }

    fn submit(&self, task_id: &str, req: DispatchRequest) -> Result<BackendAdmission, String> {
        // 穿越异步边界前持有（spawn 的等待任务要 'static task_id）。
        let task_id = task_id.to_string();
        let session_key = local_session_key(&task_id);
        let recv = parse_local_receiver(&req.target).ok_or_else(|| {
            format!(
                "本地执行器不识别接收者「{}」（预期 self / expert:<slug>）",
                req.target
            )
        })?;

        // 专家配型（begin 已预检三查——submit 侧重取一次拿提示词与 model
        // 覆盖；两段之间注册表变化 = 诚实 Err 收场）。model 覆盖走
        // factory 同源 reload_provider；解析失败分流与 spawn 同款：
        // degrade 开 = 回落主模型照跑专家提示词 + 尾注记（提示词是价值
        // 本体，引擎坏不停车）；策略关 = 诚实 Err（派发语义不变形）。
        let mut expert_system_prompt: Option<String> = None;
        let mut expert_model_swap: Option<(Arc<dyn nemesis_agent::r#loop::LlmProvider>, String)> =
            None;
        let mut prompt = req.prompt.clone();
        if let LocalReceiver::Expert(slug) = &recv {
            let handle = self
                .experts
                .as_ref()
                .ok_or_else(|| format!("专家「{slug}」不可用：专家子系统未装配"))?;
            let policy = (handle.policy)();
            let d = (handle.resolve)(slug)?;
            // 构造级强制后 prompt 字段模块私有，crate 外读取走 getter。
            expert_system_prompt = Some(d.prompt().to_string());
            let m = d.model.trim().to_string();
            if !m.is_empty() {
                match nemesis_agent::r#loop::ProviderReloader::reload_provider(
                    self.reloader.as_ref(),
                    &m,
                    None,
                ) {
                    // 规范名（strip 前缀后的 wire 名）来自 resolve 同源——
                    // pair 里不能放入参别名（带厂商前缀的别名原样上行会被
                    // 对端拒识，BUG-20261130-003）。
                    Ok((provider, canonical)) => {
                        expert_model_swap = Some((provider, canonical));
                    }
                    Err(e) => {
                        if policy.degrade {
                            tracing::warn!(
                                expert = %slug,
                                model = %m,
                                error = %e,
                                "[LocalDispatch] expert model alias failed to resolve; degrading to the main model (agents.experts.degrade=true)"
                            );
                            prompt.push_str(&format!(
                                "\n\n[Note: the expert's model '{m}' failed to load ({e}); this sub-agent ran with the default model instead.]"
                            ));
                        } else {
                            return Err(e);
                        }
                    }
                }
            }
        }

        // 执行根裁决（B2：任务级独立 loop，不再上总线）。有项目归属 =
        // 项目 loop（执行根 = 项目目录）+ 钉交付基线；项目 loop 不可用 =
        // **诚实 Err**（执行根错位会在主 workspace 跑项目任务，拒绝发车
        // 让漏斗②收账，不静默换臂）。无项目归属 = 主持人 loop 回落 +
        // WARN（执行根 = 主 workspace）；主持人 loop 缺席 = 诚实 Err。
        let (loop_arc, baseline) = match self.resolve_project_session(req.issue_id) {
            Ok(Some((pid, name, dir))) => {
                let l = self.projects_manager.project_loop(&pid).ok_or_else(|| {
                    format!(
                        "项目「{name}」执行引擎不可用（项目 loop 未装配/目录失效），本地派发拒绝"
                    )
                })?;
                let baseline = pin_local_baseline(&dir, &task_id);
                tracing::info!(
                    "[LocalDispatch] task {task_id} → 项目 loop（{pid} / {name}），执行根 = 项目目录"
                );
                (l, baseline)
            }
            Ok(None) => {
                tracing::warn!(
                    "[LocalDispatch] task {task_id} 无对应 L6++ 项目（issue 无项目 / 项目目录未注册）——回落主持人 loop（执行根 = 主 workspace）"
                );
                let l = self.moderator_loop.read().clone().ok_or_else(|| {
                    "本机执行面不可用：主持人 loop 未装配，本地派发拒绝".to_string()
                })?;
                (l, None)
            }
            Err(e) => {
                tracing::warn!(
                    "[LocalDispatch] task {task_id} 项目解析失败：{e}——回落主持人 loop（执行根 = 主 workspace）"
                );
                let l = self.moderator_loop.read().clone().ok_or_else(|| {
                    "本机执行面不可用：主持人 loop 未装配，本地派发拒绝".to_string()
                })?;
                (l, None)
            }
        };

        // 在途取消令牌（cancel(task_id) 直达执行链；任务收口自清）。
        let cancel_token = Arc::new(tokio_util::sync::CancellationToken::new());
        self.cancel_tokens
            .lock()
            .insert(task_id.clone(), cancel_token.clone());

        // 任务级独立 loop（run_detached）：临时 instance 跑完即弃（不走
        // 总线、不写 session store / chat_log），run_with_trace 全链路同源
        //（安全 8 层 / guardian / tier / spill / turn_guard）。超时现读
        //（改配置即时生效，与评审配置同纪律）。submit 立即返回——派发链
        // 语义是「发车成功」，执行结果经写回链落看板（镜像 RPC ACK 后
        // 异步回报）。
        let estop_rx = self.estop.subscribe();
        let me = self.clone();
        let issue_number = req.issue_number;
        let generation = req.generation;
        let timeout_secs = local_dispatch_timeout_secs();
        let deadline = if timeout_secs == 0 {
            Duration::from_secs(HARD_CAP_SECS)
        } else {
            Duration::from_secs(timeout_secs)
        };
        tracing::info!(
            "[LocalDispatch] task {task_id}（issue {issue_number}）已发车（独立 loop 直驱，session {session_key}）"
        );
        tokio::spawn(async move {
            let mut estop_rx = estop_rx;
            // 三臂竞速：执行链 / estop / 超时。run_detached 的 estop 冻结
            // 也会以 Err 收场——分类面 engaged 优先（Failed 臂归 estop 类）。
            enum LocalOutcome {
                Done(String),
                Failed(String),
                Estop,
                Timeout,
            }
            let outcome = tokio::select! {
                r = loop_arc.run_detached(
                    &prompt,
                    nemesis_agent::r#loop::DetachedOpts {
                        label: Some("board_dispatch"),
                        session_key_override: Some(session_key),
                        cancel_token: Some(cancel_token.clone()),
                        system_prompt: expert_system_prompt.as_deref(),
                        model_swap: expert_model_swap.as_ref(),
                        ..Default::default()
                    },
                ) => match r {
                    Ok(content) => LocalOutcome::Done(content),
                    Err(e) => LocalOutcome::Failed(e),
                },
                _ = wait_estop(&mut estop_rx) => LocalOutcome::Estop,
                _ = tokio::time::sleep(deadline) => LocalOutcome::Timeout,
            };
            // 叫停收场（rebalance/管理面 cancel 后本任务诚实退出，不写回
            // ——调用方接管记账，写回会与重派竞态）。
            me.cancel_tokens.lock().remove(&task_id);
            if cancel_token.is_cancelled() {
                tracing::info!("[LocalDispatch] task {task_id} 已被叫停，不写回（调用方接管）");
                return;
            }
            match outcome {
                LocalOutcome::Done(content) => {
                    // 捕获落账先行于写回（写回触发评审，账本先 settled）。
                    // 镜像集群纪律：只在成功收口捕获，任何失败 WARN 不阻断写回。
                    me.capture_delivery(&task_id, baseline.as_ref());
                    me.finish(&task_id, "completed", &content, "", generation);
                }
                LocalOutcome::Failed(_) if me.estop.is_engaged() => {
                    // estop 冻结让执行链以 Err 收场：归 estop 类（estop_parked
                    // 停车机制自然接管后续复评恢复）。
                    me.finish(
                        &task_id,
                        "error",
                        "本地执行中止：estop 急停触发",
                        "estop",
                        generation,
                    );
                }
                LocalOutcome::Failed(e) => {
                    me.finish(
                        &task_id,
                        "error",
                        &format!("本地执行失败：{e}"),
                        "error",
                        generation,
                    );
                }
                LocalOutcome::Estop => {
                    me.finish(
                        &task_id,
                        "error",
                        "本地执行中止：estop 急停触发",
                        "estop",
                        generation,
                    );
                }
                LocalOutcome::Timeout => {
                    let shown = if timeout_secs == 0 {
                        HARD_CAP_SECS
                    } else {
                        timeout_secs
                    };
                    me.finish(
                        &task_id,
                        "error",
                        &format!("本地执行超时（{shown}s）无最终回复"),
                        "timeout",
                        generation,
                    );
                }
            }
        });
        Ok(BackendAdmission {
            canonical_worker: req.target.trim().to_string(),
            baseline_commit: None,
        })
    }

    /// 本地执行体按任务叫停面（B2）：在途令牌直达 `run_detached` 执行链
    ///（estop 臂之外的第二收场路径）。令牌在场 = 已发信号（true）；缺席 =
    /// 任务已收口/未在本机（false，调用方按「未叫停」处理）。reason 参数
    /// 为 trait 统一签名面（本地臂无远端可留痕）。收场后令牌自清（spawn
    /// 任务 end-of-life 移除），重复 cancel 诚实回 false。
    fn cancel(&self, task_id: &str, _reason: &str) -> Result<bool, String> {
        let token = self.cancel_tokens.lock().get(task_id).cloned();
        match token {
            Some(t) => {
                t.cancel();
                tracing::info!("[LocalDispatch] task {task_id} 已发叫停信号（执行链取消）");
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn status(&self) -> Result<(), String> {
        Ok(())
    }
}

/// 装配期注册（B1.2：取代 `install_local_dispatch_executor` OnceLock 单槽
/// ——注册表多槽 upsert，网关重新装配 = 同 id 原位替换）。
pub(crate) fn register_gateway_local_executor(executor: Arc<GatewayLocalExecutor>) {
    register_execution_backend(executor as Arc<dyn ExecutionBackend>);
}

/// estop 触发等待：只在 true 态返回（release 边沿不误报）；发送端丢弃
/// （网关停机）挂起等待——外层执行/超时分支兜底。
async fn wait_estop(estop_rx: &mut tokio::sync::watch::Receiver<bool>) {
    loop {
        if estop_rx.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
        if *estop_rx.borrow() {
            return;
        }
    }
}

/// 本地派发超时（config.json board.dispatch_timeout_secs；0=关表 → 调用
/// 方按硬顶处理）。每次 submit 现读——改配置即时生效（与评审配置同纪律）。
fn local_dispatch_timeout_secs() -> u64 {
    nemesis_config::load_live()
        .and_then(|c| c.board)
        .map(|b| b.dispatch_timeout_secs)
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
}

/// 发车前钉交付基线（项目目录 HEAD commit，纯读——用户项目目录零副作用；
/// exec 的 `.git/nemesis_baseline` 持久锚是 bot 自有副本语义，不搬过来）。
/// 非 git 目录 / 文件形态.git（worktree 链接）/ 空仓（无 HEAD commit）=
/// None + WARN（交付捕获缺席可观测，不阻断发车；镜像 ensure_exec_repo
/// 对文件形态.git 的裁决）。
fn pin_local_baseline(project_dir: &std::path::Path, task_id: &str) -> Option<DeliveryBaseline> {
    let dot_git = project_dir.join(".git");
    if !dot_git.is_dir() {
        tracing::warn!(
            "[LocalDispatch] task {task_id} 项目目录 {} 非 git 仓库（无 .git 目录）——交付捕获缺席",
            project_dir.display()
        );
        return None;
    }
    let repo = match git2::Repository::open_ext(
        project_dir,
        git2::RepositoryOpenFlags::NO_SEARCH,
        std::path::Path::new("/"),
    ) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("[LocalDispatch] task {task_id} 项目仓库打开失败：{e}——交付捕获缺席");
            return None;
        }
    };
    match repo.head().ok().and_then(|head| head.peel_to_commit().ok()) {
        Some(commit) => Some(DeliveryBaseline {
            repo_dir: project_dir.to_path_buf(),
            baseline_commit: commit.id().to_string(),
        }),
        None => {
            tracing::warn!(
                "[LocalDispatch] task {task_id} 项目仓库无 HEAD commit（空仓/未初始）——交付捕获缺席"
            );
            None
        }
    }
}

/// 本地交付捕获 + 落账（capture → record 两步合一，`pub(crate)` 供回归锁
/// 直测）。基线透传锚定（submit 发车前钉住的 HEAD——agent 合法 commit
/// 移动 HEAD 后 HEAD 当基线会失真，delivery_gate 同族）→ exec 捕获
/// 内核 [`crate::delivery_gate:capture_task_delivery_exec`]（就地 diff +
/// patch 留底 + wire 组装单一权威定义；本地无 checks 捕获接线，诚实缺席）
/// → 落账走集群回调链同款 record（deliveries 表 `{task_id}:branch` =
/// publish 查账键）+ 审计 shim 同源。true = 已入账（含 capture 后落库；
/// capture 缺席 = false + WARN）。
#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_and_record_local_delivery(
    task_db: Option<&std::sync::Arc<nemesis_taskstore::TaskDb>>,
    repo_dir: &std::path::Path,
    workspace_root: &std::path::Path,
    task_id: &str,
    node_id: &str,
    baseline_commit: &str,
    #[cfg(feature = "security")] security_plugin: Option<
        &std::sync::Arc<nemesis_security::pipeline::SecurityPlugin>,
    >,
) -> bool {
    let Some(delivery) = crate::delivery_gate::capture_task_delivery_exec(
        repo_dir,
        workspace_root,
        task_id,
        node_id,
        Vec::new(),
        Some(baseline_commit),
    ) else {
        tracing::warn!(
            "[LocalDispatch] task {task_id} 交付捕获失败（capture 层缺席）——publish 将诚实报无可发布物"
        );
        return false;
    };
    #[cfg(feature = "security")]
    crate::commands::gateway::record_branch_delivery_audited(
        task_db,
        security_plugin,
        node_id,
        task_id,
        Some(&delivery),
    );
    #[cfg(not(feature = "security"))]
    crate::commands::gateway::record_branch_delivery(task_db, node_id, task_id, Some(&delivery));
    true
}

#[cfg(test)]
mod tests;
