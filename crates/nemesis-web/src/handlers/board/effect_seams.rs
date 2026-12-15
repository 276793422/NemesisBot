//! web→bot 效果面接缝槽族（混源计划 B2.3 ④-d + 标准有效性闸批 3 S4）：
//! 效果面（planner/AC 起草/规格蒸馏 LLM 调用 + 编排主体 + spawn/恢复/续拆
//! 包装 + 标准确认续跑）已迁 `nemesisbot::board_plan_effect` /
//! `nemesisbot::board_review`，WSAPI 薄壳臂经本模块槽回调——gateway
//! 装配期（post_agent board 段）安装实现，web 只声明请求体与返回契约。
//!
//! `RwLock<Option<Arc<dyn Fn…>>>` 形态（非 OnceLock）：生产 install-once、
//! 测试须可替换；每调用 clone-Arc 热读（无 guard 跨 await），成本可忽略。
//! 槽空 = 诚实 Err（防御面；生产 gateway 必装——WSAPI 只在 gateway 进程
//! 可达）。S2 不带 cluster 闸（draft_ac 在 board-only 形态也可达），但
//! 装配点在 gateway board 段——board-only 壳形态下 draft_ac 诚实降级
//! （台账 ④ 设计已裁定接受）。

// ---------------------------------------------------------------------------
// S1：拆解链发车（issue.plan plan 臂 / touchpoints resume 重发臂 /
// spawn_project_auto_start web 臂共用）。agent_loop 每调用由 web 臂现场
// 取自 ctx（防重启陈旧——槽闭包无状态，环境全在请求体里）。
// ---------------------------------------------------------------------------

/// S1 请求体（装配闭包内据此构 PlanChainEnv 发链）。
#[cfg(feature = "cluster")]
pub struct PlanChainSpawnRequest {
    pub store: std::sync::Arc<nemesis_board::store::BoardStore>,
    pub issue: nemesis_board::Issue,
    pub actor: nemesis_board::Actor,
    pub home: Option<std::path::PathBuf>,
    pub agent_loop: std::sync::Arc<nemesis_agent::r#loop::AgentLoop>,
    pub cluster: Option<std::sync::Arc<nemesis_cluster::cluster::Cluster>>,
    pub hub: Option<std::sync::Arc<crate::events::EventHub>>,
    pub plan_id: String,
}

#[cfg(feature = "cluster")]
pub type PlanChainSpawnFn = dyn Fn(PlanChainSpawnRequest) -> Result<(), String> + Send + Sync;

#[cfg(feature = "cluster")]
static PLAN_CHAIN_SPAWN: std::sync::LazyLock<
    parking_lot::RwLock<Option<std::sync::Arc<PlanChainSpawnFn>>>,
> = std::sync::LazyLock::new(|| parking_lot::RwLock::new(None));

/// 安装 S1 实现（gateway 装配期调用；无条件覆盖——测试可替换）。
#[cfg(feature = "cluster")]
pub fn install_plan_chain_spawn(f: std::sync::Arc<PlanChainSpawnFn>) {
    *PLAN_CHAIN_SPAWN.write() = Some(f);
}

/// S1：拆解链发车。槽空 = 诚实 Err。
#[cfg(feature = "cluster")]
pub fn plan_chain_spawn(req: PlanChainSpawnRequest) -> Result<(), String> {
    let f = PLAN_CHAIN_SPAWN
        .read()
        .clone()
        .ok_or_else(|| "拆解链效果面未装配（gateway 未安装 board 效果层）".to_string())?;
    f(req)
}

// ---------------------------------------------------------------------------
// S2：验收标准起草 LLM 调用（WSAPI `issue.draft_ac`，mod.rs draft_ac 臂）。
// ---------------------------------------------------------------------------

/// S2 请求体：(agent_loop, user_prompt)；返回 = 已过护栏的草稿正文。
pub type AcDraftRunFn = dyn Fn(
        std::sync::Arc<nemesis_agent::r#loop::AgentLoop>,
        String,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send>>
    + Send
    + Sync;

static AC_DRAFT_RUN: std::sync::LazyLock<
    parking_lot::RwLock<Option<std::sync::Arc<AcDraftRunFn>>>,
> = std::sync::LazyLock::new(|| parking_lot::RwLock::new(None));

/// 安装 S2 实现（gateway 装配期调用；无条件覆盖——测试可替换）。
pub fn install_ac_draft_run(f: std::sync::Arc<AcDraftRunFn>) {
    *AC_DRAFT_RUN.write() = Some(f);
}

/// S2：验收标准起草。槽空 = 诚实 Err。
pub async fn ac_draft_run(
    agent_loop: &std::sync::Arc<nemesis_agent::r#loop::AgentLoop>,
    user_prompt: &str,
) -> Result<String, String> {
    let f = AC_DRAFT_RUN
        .read()
        .clone()
        .ok_or_else(|| "验收标准起草效果面未装配（gateway 未安装 board 效果层）".to_string())?;
    f(agent_loop.clone(), user_prompt.to_string()).await
}

// ---------------------------------------------------------------------------
// S3：autopilot auto_plan 发车（fire_autopilot plan-chain 臂）。
// ---------------------------------------------------------------------------

/// S3 请求体（装配闭包内读 moderator_slot 构 PlanChainEnv 发链）。
/// ④-g：去 cfg（AutoPlanContext 已无 cluster 字段，board-only 形态同可
/// 编译——槽空 Err 走调用方 unwrap_or_else failed JSON，语义同形）。
pub struct AutoplanFireRequest {
    pub store: std::sync::Arc<nemesis_board::store::BoardStore>,
    pub issue_id: i64,
    pub actor: nemesis_board::Actor,
    /// `Some` 且槽内 moderator 就绪 → 发链；`None` = skipped（CLI 手跑等
    /// 无运行时上下文入口，语义与 bot 端一致）。
    pub auto_plan: Option<crate::handlers::board::AutoPlanContext>,
}

pub type AutoplanFireFn =
    dyn Fn(AutoplanFireRequest) -> Result<serde_json::Value, String> + Send + Sync;

static AUTOPLAN_FIRE: std::sync::LazyLock<
    parking_lot::RwLock<Option<std::sync::Arc<AutoplanFireFn>>>,
> = std::sync::LazyLock::new(|| parking_lot::RwLock::new(None));

/// 安装 S3 实现（gateway 装配期调用；无条件覆盖——测试可替换）。
pub fn install_autoplan_fire(f: std::sync::Arc<AutoplanFireFn>) {
    *AUTOPLAN_FIRE.write() = Some(f);
}

/// S3：autopilot auto_plan 发车。槽空 = 诚实 Err（调用方 unwrap_or_else
/// 落 failed JSON——与 bot 端 failed 形态同形）。
pub fn autoplan_fire(req: AutoplanFireRequest) -> Result<serde_json::Value, String> {
    let f = AUTOPLAN_FIRE
        .read()
        .clone()
        .ok_or_else(|| "autopilot 发车效果面未装配（gateway 未安装 board 效果层）".to_string())?;
    f(req)
}

// ---------------------------------------------------------------------------
// S4：标准确认续跑（标准有效性闸批 3）：criteria 触点收口动作 → bot 侧
// criteria_resume（prd 复评闸两臂 / plan 持有计划三臂）。环境在请求体
// （S1 同款：闭包无状态、web 臂新鲜读 AppState），槽空 = 诚实 Err。
// ---------------------------------------------------------------------------

/// S4 请求体。`action` 词表 = criteria 触点收口动作：
/// `confirm` / `timeout_default` / `cut_expansions` / `veto_local`。
/// `human_input` = 触点落账 JSON（含 default_action/origin/reason）。
#[cfg(feature = "cluster")]
pub struct CriteriaResumeRequest {
    pub issue_id: i64,
    pub touchpoint_id: i64,
    pub action: String,
    pub human_input: String,
    pub agent_loop: Option<std::sync::Arc<nemesis_agent::r#loop::AgentLoop>>,
    pub cluster: Option<std::sync::Arc<nemesis_cluster::cluster::Cluster>>,
    pub hub: Option<std::sync::Arc<crate::events::EventHub>>,
    pub home: Option<std::path::PathBuf>,
}

#[cfg(feature = "cluster")]
pub type CriteriaResumeFn = dyn Fn(CriteriaResumeRequest) -> Result<(), String> + Send + Sync;

#[cfg(feature = "cluster")]
static CRITERIA_RESUME: std::sync::LazyLock<
    parking_lot::RwLock<Option<std::sync::Arc<CriteriaResumeFn>>>,
> = std::sync::LazyLock::new(|| parking_lot::RwLock::new(None));

/// 安装 S4 实现（gateway 装配期调用；无条件覆盖——测试可替换）。
#[cfg(feature = "cluster")]
pub fn install_criteria_resume(f: std::sync::Arc<CriteriaResumeFn>) {
    *CRITERIA_RESUME.write() = Some(f);
}

/// S4：标准确认续跑。槽空 = 诚实 Err（headless/CLI 形态无 gateway 效果层）。
#[cfg(feature = "cluster")]
pub fn criteria_resume(req: CriteriaResumeRequest) -> Result<(), String> {
    let f = CRITERIA_RESUME
        .read()
        .clone()
        .ok_or_else(|| "标准确认续跑效果面未装配（gateway 未安装 board 效果层）".to_string())?;
    f(req)
}

// ---------------------------------------------------------------------------
// S5（编排框架批1 ①，2026-12-11）：项目创建编排挂点（web→bot）。
// 触发点 = project.create 响应体 out 组装完、auto_start 分支之前——流程
// 先把项目置入自己的初始环节，自动开工发起的拆解链才会在流程闸（挂点②）
// 看到正确的环节态。槽空 = **no-op Ok(())**（与 S1-S4 的诚实 Err 刻意不同）：
// 项目创建不能依赖 bot 装配——无流程层的形态（board-only / 测试）今天就能
// 建项目，必须继续能。
// ---------------------------------------------------------------------------

/// S5 请求体：落库 + 脚手架完成后的项目 id。
pub struct ProjectCreatedRequest {
    pub project_id: i64,
}

pub type ProjectCreatedFn = dyn Fn(ProjectCreatedRequest) -> Result<(), String> + Send + Sync;

static PROJECT_CREATED: std::sync::LazyLock<
    parking_lot::RwLock<Option<std::sync::Arc<ProjectCreatedFn>>>,
> = std::sync::LazyLock::new(|| parking_lot::RwLock::new(None));

/// 安装 S5 实现（gateway 装配期调用；无条件覆盖——测试可替换）。
pub fn install_project_created(f: std::sync::Arc<ProjectCreatedFn>) {
    *PROJECT_CREATED.write() = Some(f);
}

/// S5：项目创建编排挂点。槽空 = no-op `Ok(())`（见分节文档头）。
pub fn project_created(req: ProjectCreatedRequest) -> Result<(), String> {
    let Some(f) = PROJECT_CREATED.read().clone() else {
        return Ok(());
    };
    f(req)
}

// ---------------------------------------------------------------------------
// S6（requirement-dev 批 2）：流程级触点收口挂点（web→bot）。
// 触点 responder 落账（confirm / reject / cancel）后，经本槽通知
// `ProjectOrchestration::on_touchpoint_resolved` 继续驱动流程状态机
// （例如 `PlanConfirm` 确认→冻结 AC→pending_confirm→active→触发拆解；
// 驳回→按预算 2 轮重起草或超限留痕；取消→pending_confirm→archived）。
// 槽空 = no-op + WARN（与 S5 同哲学：board-only/单测形态触点落账仍成立，
// 不因未装 bot 效果层报错回滚人工操作）。
// ---------------------------------------------------------------------------

/// S6 请求体：流程级触点收口事件。
pub struct TouchpointFlowResumeRequest {
    pub project_id: i64,
    pub issue_id: i64,
    pub touchpoint_id: i64,
    pub kind: nemesis_board::models::TouchpointKind,
    pub action: String,
    pub human_input: String,
}

pub type TouchpointFlowResumeFn =
    dyn Fn(TouchpointFlowResumeRequest) -> Result<(), String> + Send + Sync;

static TOUCHPOINT_FLOW_RESUME: std::sync::LazyLock<
    parking_lot::RwLock<Option<std::sync::Arc<TouchpointFlowResumeFn>>>,
> = std::sync::LazyLock::new(|| parking_lot::RwLock::new(None));

/// 安装 S6 实现（gateway 装配期调用；无条件覆盖——测试可替换）。
pub fn install_touchpoint_flow_resume(f: std::sync::Arc<TouchpointFlowResumeFn>) {
    *TOUCHPOINT_FLOW_RESUME.write() = Some(f);
}

/// S6：流程级触点收口挂点。槽空 = no-op `Ok(())` + WARN。
pub fn touchpoint_flow_resume(req: TouchpointFlowResumeRequest) -> Result<(), String> {
    let Some(f) = TOUCHPOINT_FLOW_RESUME.read().clone() else {
        tracing::warn!(
            "[Board] S6 touchpoint_flow_resume 槽未装配，跳过流程续跑 project={} tp={} action={}",
            req.project_id,
            req.touchpoint_id,
            req.action
        );
        return Ok(());
    };
    f(req)
}
