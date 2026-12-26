//! 看板拆解链效果面（混源计划 B2.3 ④-d 自 web `plan.rs` 迁入：真实
//! LLM/集群编排层）。确定性伴生件已在 nemesis-workflow-core `plan_chain`
//! （④-a 配置现读/预览消费、④-b 恐慌壳/超时双闸、④-c 恢复/续拆内核）：
//! 本模块 = 效果层（planner / AC 起草 / 规格蒸馏 LLM 调用 + 覆盖模型解析）
//! + 编排主体（[`execute_plan_chain`]）+ spawn/恢复/续拆包装（web 依赖经
//! 闭包构造接 core 内核）+ autopilot auto_plan 发车。
//!
//! web→bot 接缝三槽在 `nemesis_web::handlers::board::effect_seams`
//! （S1 PLAN_CHAIN_SPAWN / S2 AC_DRAFT_RUN / S3 AUTOPLAN_FIRE）——gateway
//! 装配期（post_agent board 段）安装本模块实现；web WSAPI 臂经槽回调
//! 本模块。槽空 = 诚实 Err（防御面；生产 gateway 必装）。
//!
//! web 依赖面（全部跨 crate 直达公开 API，方向 bot→web 合法）：
//! unavailable 闸族 / touchpoints 规格闸族 / confirm_plan（④-e 前暂驻
//! web）/ project_dispatch_candidates / AgentEstopProbeRef / EventHub /
//! ProviderAdapter。

use std::sync::Arc;

use nemesis_agent::r#loop::{AgentLoop, DetachedOpts, LlmProvider};
use nemesis_board::models::{CommentType, NewComment};
use nemesis_board::store::BoardStore;
use nemesis_board::{Actor, IssueStatus};
use nemesis_config::BoardPlanConfig;
use nemesis_prompts::board::{DRAFT_AC_SYSTEM_PROMPT, SPEC_DISTILL_SYSTEM_PROMPT};
use nemesis_providers::factory::{FactoryConfig, create_provider};
use nemesis_web::events::EventHub;
use nemesis_web::handlers::board::touchpoints::{
    DistilledSpec, SpecGateAction, apply_spec_to_issue, create_and_default_touchpoint,
    create_touchpoint_card, deadline_from_cfg, fallback_spec, live_attendance_config, now_ms,
    parse_distill_output, spec_from_payload, spec_gate_decision, spec_payload,
};
use nemesis_web::handlers::board::unavailable::{
    frozen_now, record_llm_failure, record_llm_success, unavailable_cfg, write_interruption,
    write_trip_interruptions,
};
use nemesis_web::handlers::board::{AgentEstopProbeRef, confirm_plan, project_dispatch_candidates};
use nemesis_web::llm_bridge::ProviderAdapter;
use nemesis_workflow_core::funnel::{handoff_workspace_root, write_side_handoff};
use nemesis_workflow_core::plan_chain::{
    PLAN_CACHE, PLAN_TTL, PlanPreview, PublishFn, RUNNING_PLANS, RunningPlan, RunningPlanGuard,
    board_discussion_wait_secs, plan_chain_cfg, recover_interrupted_plans_core,
    respawn_plan_chain_core, spawn_plan_chain_watched_core, spawn_plan_timeout_watch_core,
};

// ---------------------------------------------------------------------------
// 效果层 LLM 调用族（planner / AC 起草 / 规格蒸馏）
// ---------------------------------------------------------------------------

/// planner LLM 编排（一段）：裸提示词 detached 调用（max_turns=1 单轮出
/// JSON）→ `parse_plan` 失败带 [`nemesis_board::build_retry_prompt`] 回灌
/// 重试 ≤2 次（首跑 + 2 次自纠）。三臂：前两轮严格解析（职能格式非法
/// → 回灌自纠）；**末轮换 [`nemesis_board::parse_plan_lenient`] 宽和臂**
/// 职能格式非法的子单置空收进计划，降级明细随 Ok 返回（调用方落
/// 系统评论 + WARN），不废整个计划。纯编排：提示词/解析/校验以
/// nemesis-board::planner 为准。`team_experience`是 meta 级经验注入
/// （调用方检索渲染后传入，空 = 不注入）。
///
/// pub（全自动流转）：WSAPI `issue.plan` 与 agent 工具 `board_issue
/// plan` 共用同一实现。
///
/// `discussion_wait_secs`：master config 的
/// `board.discussion.review_wait_secs` 现读值；Some 时向 planner user
/// prompt 注入「讨论评审等待预算」段——planner 把该值写进定稿单
/// description，随派发描述传给 worker（worker 本地 config 不作数，唯一
/// 传导面就是这条链）。None = 不渲染该段（prompt 字节与历史一致）。
///
/// `model_swap`（BUG `board.plan.model` dead-key 修复）：调用方
/// 经 [`board_plan_model_swap`] 解析好的 (provider, 模型名) 对；Some 时本
/// 次拆解全部 LLM 轮走该模型（per-model effort/max_tokens 同步按覆盖名
/// 查 config），None = 主模型（字节不变）。
///
/// `project_directory`（BUG 2026-12-07 判据错位根修批次一）：项目单的
/// 绑定目录（调用方查 store 传入）；Some 时渲染执行根事实段进拆解材料
/// （判据出生即按 code/ 布局写，激活 PLANNER_SYSTEM_PROMPT code/ 段适用
/// 前提）。None = 零注入（非项目单 prompt 字节与历史一致）。
///
/// `host_env`（标准有效性闸批 1）：宿主执行环境事实（探测 + config 现读
/// 开关，调用方经 `board_host_env::host_env_facts` 组装）。Some 时：
/// ①渲染 `# 宿主执行环境事实` 段进拆解材料；②严格轮（round 0/1）解析
/// 成功后跑 `host_env_feasibility_scan`——AI 臆造违规（用户未提的超宿主
/// 硬实测）直接回灌 planner 自纠，不落库；宽和轮（round 2）只告警留痕。
/// 用户原话明确提出的缺口（`user_explicit_gaps`）不拦（批 3 确认闸
/// 数据源）。None = 零注入 + 跳过扫描（存量测试字节与历史一致）。
///
/// 返回值第三元 `scope_expansions`（标准有效性闸批 2）：planner 输出的
/// 越权扩展申报（超出用户原话的重型功能扩展）——严格轮取自对象形态
/// `scope_expansions` 字段，宽和轮取自宽和解析；批 3 确认闸情况 2 判定
/// 数据源（经 PlanPreview 缓存与 `board.plan_ready` 事件透传）。
#[allow(clippy::too_many_arguments)]
pub async fn run_planner(
    agent_loop: &Arc<AgentLoop>,
    parent: &nemesis_board::Issue,
    team_experience: Vec<String>,
    cluster_profile: Option<String>,
    discussion_wait_secs: Option<u32>,
    model_swap: Option<&(std::sync::Arc<dyn LlmProvider>, String)>,
    project_directory: Option<&str>,
    host_env: Option<&nemesis_board::HostEnvFacts>,
) -> Result<
    (
        Vec<nemesis_board::PlannedSubIssue>,
        Vec<(usize, String)>,
        Vec<nemesis_board::ScopeExpansion>,
    ),
    String,
> {
    let host_env_context = host_env.map(nemesis_board::render_host_env_facts);
    let mut prompt = nemesis_board::build_planner_user_prompt(
        &parent.title,
        &parent.description,
        parent.acceptance_criteria.as_deref(),
        &team_experience,
        cluster_profile.as_deref(),
        project_directory
            .filter(|d| !d.trim().is_empty())
            .map(nemesis_prompts::board::project_exec_root_note)
            .as_deref(),
        host_env_context.as_deref(),
    );
    if let Some(secs) = discussion_wait_secs {
        // 等待事件化 2026-12-02 批 4：节奏模板条件注入——本地档（无集群
        // 画像 = 派发必落本机，worker 真实工具面含 board_wait）点名
        // board_wait post/wait 事件化节奏（「sleep → 轮询」盲睡退役）；
        // 集群档维持现节奏（board_discuss 是集群 worker 专属工具，跨节点
        // 事件传导首批不做——同一 planner 输出面二选一，判定锚 = 集群
        // 画像在缺，严禁两套实现）。
        let cadence = if cluster_profile.is_some() {
            "「board_discuss 发帖 @all 邀请 → sleep → 无 content 读取臂轮询本单线程」节奏"
        } else {
            "「board_wait action=post 发帖 @all 邀请评审 → board_wait action=wait \
             （timeout_secs=该等待预算）阻塞等回复，回复到达即唤醒裁决」节奏"
        };
        prompt.push_str(&format!(
            "\n# 讨论评审等待预算\n\
             board.discussion.review_wait_secs = {secs}s（0=不等直接裁决）。\
             需求模糊拆多变体时：定稿单 description 写明该等待预算与 {cadence}；\
             预算耗尽按已有信息定稿，交付注记「评审不足」。\n"
        ));
    }
    let mut last_err = String::new();
    for round in 0..=2 {
        let raw = match agent_loop
            .run_detached(
                &prompt,
                DetachedOpts {
                    system_prompt: Some(nemesis_board::planner_system_prompt()),
                    no_tools: true,
                    max_turns: 1,
                    label: Some("board-planner"),
                    model_swap,
                    // 看板项目会话化（2026-12-01 批次 2）：拆解轮报文随
                    // 项目会话 home（物化兜底后落 home/llm/；无归属维持现状）。
                    log_session_key: crate::board::review::board_project_log_key(parent.project_id),
                    ..Default::default()
                },
            )
            .await
        {
            Ok(raw) => raw,
            // 发现 D（措辞精度）：LLM 调用失败不消耗解析重试轮，
            // 与「解析失败 3 轮」分开归类，下游评论不再误报轮数。
            Err(e) => return Err(format!("planner LLM 调用失败：{e}")),
        };
        // 末轮宽和臂：宽和解析是严格解析的放宽超集（唯一差别 = 职能
        // 格式非法降级置空），末轮直接用宽和版——严格可过的计划在宽和版
        // 下零降级原样通过，行为对成功路径无差。
        if round == 2 {
            return match nemesis_board::parse_plan_lenient(&raw) {
                Ok(lp) => {
                    if !lp.downgraded.is_empty() {
                        tracing::warn!(
                            "[Board] planner 末轮宽和降级（职能格式非法→置空）issue={} downgrades={:?}",
                            parent.id,
                            lp.downgraded
                        );
                    }
                    Ok((lp.plan, lp.downgraded, lp.scope_expansions))
                }
                Err(e) => {
                    let msg = e.message;
                    Err(format!("planner 输出连续 3 轮无法解析：{msg}"))
                }
            };
        }
        match nemesis_board::parse_plan_with_scope(&raw) {
            Ok(plan) => {
                let subs = plan.subs;
                // 标准有效性闸（批 1）：严格轮解析成功后跑宿主环境可行性
                // 扫描——AI 臆造违规回灌自纠（不消耗解析轮预算语义：本轮
                // 已解析成功，回灌走剩余轮）；干净/仅用户原话缺口 → 放行
                // （缺口是批 3 确认闸数据源，不是拦截面）。
                if let Some(env) = host_env {
                    let texts: Vec<String> = subs
                        .iter()
                        .map(|s| {
                            format!("{}\n{}\n{}", s.title, s.description, s.acceptance_criteria)
                        })
                        .collect();
                    let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
                    let scan = nemesis_board::host_env_feasibility_scan(
                        &refs,
                        env,
                        Some(&parent.description),
                    );
                    if !scan.violations.is_empty() {
                        prompt.push_str(&format!(
                            "\n\n---\n\n{}\n\n请修正后重新输出：只输出符合格式的 \
                             JSON（{{\"subs\": [...], \"scope_expansions\": [...]}} \
                             对象或子任务 JSON 数组），不要任何其他文字或解释。",
                            scan.render()
                        ));
                        tracing::warn!(
                            "[Board] planner 严格轮环境可行性扫描命中 {} 条 AI 臆造违规，回灌自纠 issue={}",
                            scan.violations.len(),
                            parent.id
                        );
                        last_err = "宿主环境可行性扫描命中违规".to_string();
                        continue;
                    }
                }
                return Ok((subs, Vec::new(), plan.scope_expansions));
            }
            Err(e) => {
                // 重试轮在基提示词**之后追加**回灌段（任务卡/等待预算/R-9
                // 约束/集群画像全部保留）——此前整段替换成 build_retry_prompt
                // 输出，重试轮模型看不到原始任务（只剩错误 + 上次输出），
                // 拆解质量骤降且丢 cluster_profile 之外的全部注入段。
                prompt.push_str(&format!(
                    "\n\n---\n\n{}",
                    nemesis_board::build_retry_prompt(&raw, &e)
                ));
                last_err = e.message;
            }
        }
    }
    Err(format!("planner 输出连续 3 轮无法解析：{last_err}"))
}

// 验收标准起草（AC 缺失根修）：planner 只给子单产出
// acceptance_criteria，schema 没有父单基线——父单 AC 为空时收口评审读
// 父单自身 AC = 「未提供」→ 评审诚实 UNSURE 转人工，复评永远弹回（
// 三连 UNSURE 实证）。两个消费面共一套起草护栏：
// - 拆解链预防层（[`execute_plan_chain`]）：父单基线为空时自动起草落库；
// - WSAPI `issue.draft_ac`：提示词构建（build_issue_ac_draft_prompt）留
//   web（纯 store+prompt 组装），LLM 调用经 S2 AC_DRAFT_RUN 接缝回调本
//   模块 [`run_ac_draft`]。

/// 起草产物护栏：剥 markdown 代码围栏、拒绝 JSON 形态输出（模型误入
/// 拆解/评审角色）、拒空、按字符截断上限。返回值直接可落库/回前端。
fn sanitize_ac_draft(raw: &str) -> Result<String, String> {
    // 剥包裹型 ``` 围栏（单一真相源 nemesis_utils::sanitize::
    // strip_outer_code_fence；BUG-20261128-022：旧 trim_start_matches 只
    // 剥反引号不剥语言行——```markdown 的语言标签泄漏进正文首行）。
    let t = nemesis_utils::sanitize::strip_outer_code_fence(raw);
    if t.is_empty() {
        return Err("AI 返回了空内容，无法起草".to_string());
    }
    if t.starts_with('[') || t.starts_with('{') {
        return Err("AI 输出疑似 JSON（误入拆解/评审形态），不是验收标准正文".to_string());
    }
    Ok(nemesis_utils::truncate(&t, 4000))
}

/// 预防层 user prompt：从子单计划合成父单整体验收标准的材料。
fn build_parent_ac_from_plan_prompt(
    issue: &nemesis_board::Issue,
    subs: &[nemesis_board::PlannedSubIssue],
) -> String {
    let mut p = String::new();
    p.push_str("# 任务（父任务）\n");
    p.push_str(&format!("标题：{}\n", issue.title));
    p.push_str(&format!(
        "描述：\n{}\n",
        if issue.description.trim().is_empty() {
            "（未提供）"
        } else {
            issue.description.trim()
        }
    ));
    p.push_str("\n# 已拆解的子任务及其验收标准\n");
    for (i, s) in subs.iter().enumerate() {
        p.push_str(&format!("\n## 子任务 {i}「{}」\n", s.title));
        let desc = s.description.trim();
        if !desc.is_empty() {
            p.push_str(&format!("描述：{}\n", nemesis_utils::truncate(desc, 600)));
        }
        let ac = s.acceptance_criteria.trim();
        let ac_display: std::borrow::Cow<'_, str> = if ac.is_empty() {
            std::borrow::Cow::Borrowed("（未提供）")
        } else {
            std::borrow::Cow::Owned(nemesis_utils::truncate(ac, 800))
        };
        p.push_str(&format!("验收标准：{}\n", ac_display));
    }
    p.push_str("\n请为父任务起草整体验收标准，只输出标准正文。");
    p
}

/// 起草的 detached LLM 调用（与 planner 同形态：无人格/零工具/单轮）。
/// `model_swap` = 拆解链覆盖模型（board.plan.model）；None = 主模型。
/// `log_session_key` = 报文归因键（看板项目会话化批次 2：拆解链内传项目
/// 会话键；交互入口 None → `_no_session` 安全网）。
pub async fn run_ac_draft(
    agent_loop: &Arc<AgentLoop>,
    user_prompt: &str,
    model_swap: Option<&(std::sync::Arc<dyn LlmProvider>, String)>,
    log_session_key: Option<&str>,
) -> Result<String, String> {
    let raw = agent_loop
        .run_detached(
            user_prompt,
            DetachedOpts {
                system_prompt: Some(DRAFT_AC_SYSTEM_PROMPT),
                no_tools: true,
                max_turns: 1,
                label: Some("board-draft-ac"),
                model_swap,
                log_session_key: log_session_key.map(str::to_string),
                ..Default::default()
            },
        )
        .await?;
    sanitize_ac_draft(&raw)
}

// ---------------------------------------------------------------------------
// 规格蒸馏（触点一）：体验型任务的规划入口在拆解前先蒸馏规格草案
// 挂卡等人确认。闸判定与规格烧录在 web touchpoints（纯函数/store 操作），
// 本模块只做 LLM 调用与分支落账。
// ---------------------------------------------------------------------------

/// 蒸馏 user prompt：原始愿望 + 已有验收参考（纯函数，单测钉契约）。
fn build_spec_distill_prompt(issue: &nemesis_board::Issue) -> String {
    format!(
        "原始愿望（看板单据 {}「{}」）：\n{}\n\n已有验收参考（可并入，不必照抄）：{}\n\n请蒸馏这份体验型产品的规格草案。",
        issue.number,
        issue.title,
        issue.description.trim(),
        issue.acceptance_criteria.as_deref().unwrap_or("（未填写）")
    )
}

/// 规格蒸馏单次调用（与 run_ac_draft 同形态：no_tools 单轮、planner
/// 模型换槽）。**从不 Err**——LLM 失败/输出不可解析都回落「原文即草案」
/// （无人值守是默认态，蒸馏是增强不是闸门；distilled=false 审计可辨）。
async fn run_spec_distill(
    agent_loop: &Arc<AgentLoop>,
    issue: &nemesis_board::Issue,
    model_swap: Option<(std::sync::Arc<dyn LlmProvider>, String)>,
) -> DistilledSpec {
    let prompt = build_spec_distill_prompt(issue);
    match agent_loop
        .run_detached(
            &prompt,
            DetachedOpts {
                system_prompt: Some(SPEC_DISTILL_SYSTEM_PROMPT),
                no_tools: true,
                max_turns: 1,
                label: Some("board-spec-distill"),
                model_swap: model_swap.as_ref(),
                // 看板项目会话化（2026-12-01 批次 2）：蒸馏轮报文随项目
                // 会话 home（物化兜底后落 home/llm/；无归属维持现状）。
                log_session_key: crate::board::review::board_project_log_key(issue.project_id),
                ..Default::default()
            },
        )
        .await
    {
        Ok(raw) => parse_distill_output(&raw).unwrap_or_else(|| {
            tracing::warn!(
                "[Board] 规格蒸馏输出不可解析 issue={}（回退：原文即草案）",
                issue.id
            );
            fallback_spec(issue)
        }),
        Err(e) => {
            tracing::warn!(
                "[Board] 规格蒸馏失败 issue={}：{e}（回退：原文即草案）",
                issue.id
            );
            fallback_spec(issue)
        }
    }
}

// ---------------------------------------------------------------------------
// spawn / 恢复 / 续拆包装（core 内核 + web 依赖闭包构造）
// ---------------------------------------------------------------------------

/// EventHub → core publish 接缝闭包（④-b 参数化接缝的装配侧构造点）：
/// hub=None → None 诚实降级逐位保留（cron 路径无实时推送，评论/落库/
/// 发车链路完整——**禁全局化 hub**，事件面语义跟装配走）。
fn hub_publish_closure(hub: Option<Arc<EventHub>>) -> Option<std::sync::Arc<PublishFn>> {
    hub.map(|h| {
        std::sync::Arc::new(move |topic: &str, payload: serde_json::Value| {
            h.publish(topic, payload)
        }) as std::sync::Arc<PublishFn>
    })
}

/// plan 链后台任务的统一观察壳（panic 留痕闭环）：`execute_plan_chain`
/// 的三个 fire-and-forget 入口共用。任务 panic（JoinError）不再无声——
/// ERROR 日志 + issue 系统评论 + `board.plan_failed` 事件（载荷与链内
/// 失败发布同形）；任务被取消（关机/estop）= 正常流不留痕。
/// 事故固化：planner 截断 panic 杀死规划任务、看板零留痕，用户体感
/// 「建了不动」——无人值守链路的后台任务死亡必须看板可见（日志只有
/// 翻日志的人看得到）。
fn spawn_plan_chain_watched(
    store: Arc<BoardStore>,
    hub: Option<Arc<EventHub>>,
    issue_id: i64,
    plan_id: String,
    fut: impl std::future::Future<Output = ()> + Send + 'static,
) {
    // ④-b 本体下沉 nemesis-workflow-core plan_chain（panic 留痕壳纯移动
    // 零语义）——hub 经 publish 接缝闭包注入。
    spawn_plan_chain_watched_core(store, hub_publish_closure(hub), issue_id, plan_id, fut);
}

/// plan 链环境快照（fire-and-forget 三入口 + 重启恢复共用）：一次克隆
/// 进 `Arc`，超时重拆监视直接用同一份环境发起新链（递归走
/// [`spawn_plan_chain`]，panic 留痕与超时监视对新链自动续上）。
pub struct PlanChainEnv {
    pub store: Arc<BoardStore>,
    pub cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
    pub agent_loop: Arc<AgentLoop>,
    pub issue: nemesis_board::Issue,
    pub actor: Actor,
    /// config.json 读取根（超时阈值/attempt 上限/重启恢复开关现读；None =
    /// 全部走缺省值）。与 auto_confirm 同链路：改配置对下一链即时生效。
    pub home: Option<std::path::PathBuf>,
    pub hub: Option<Arc<EventHub>>,
    /// estop 句柄（失败重试退避可中断用；None = 退避不可中断，重试链在
    /// estop 挂起期间仍会走完退避再发车——发车后的 LLM 调用本身受 estop
    /// 打断，行为有界不失控）。cron autopilot / agent 工具同步路径 None。
    pub estop: Option<Arc<nemesis_agent::estop::EstopState>>,
}

/// 重拆/重试回调类型（超时监视与失败重试臂共用；新链走装配侧同一
/// spawn 入口，panic 壳/超时监视对新链自动续上）。
pub type PlanRespawnFn = std::sync::Arc<dyn Fn(String, u32, BoardPlanConfig) + Send + Sync>;

/// BUG `board.plan.model` dead-key 修复：planner 模型覆盖解析。
/// `board.plan.model`（BoardPlanConfig.model，「planner 拆解用模型别名
/// （None = 主模型）」）此前 typed+writable 但零消费——字段一直是死键，
/// planner 恒用主模型。本函数把它解析成 ready-made (provider, 模型名) 对
/// （DetachedOpts.model_swap 契约），注入 [`run_planner`] 的 detached 调用。
///
/// 解析链与热切/启动同源：`load_config` → `board.plan.model` → trim 非空 →
/// `resolve_model_config`（别名直查）→ `create_provider` → `ProviderAdapter`
/// 桥（实现 loop 的 LlmProvider）。任何一步失败 = warn + None（回落主模型
/// 拆解是看板主流程，覆盖模型配置坏了不应瘫痪拆解；与
/// `board_discussion_wait_secs` 的不 fail-closed 同方向）。
pub fn board_plan_model_swap(
    home: Option<&std::path::Path>,
) -> Option<(std::sync::Arc<dyn LlmProvider>, String)> {
    let alias = home
        .and_then(|h| {
            nemesis_config::load_config(&std::path::Path::new(h).join("config.json")).ok()
        })
        .and_then(|c| c.board)
        .and_then(|b| b.plan.model)?;
    let alias = alias.trim();
    if alias.is_empty() {
        return None;
    }
    let cfg = match home.and_then(|h| {
        nemesis_config::load_config(&std::path::Path::new(h).join("config.json")).ok()
    }) {
        Some(c) => c,
        None => {
            tracing::warn!(
                "[Board] board.plan.model='{alias}' 解析失败：config.json 不可读，回落主模型"
            );
            return None;
        }
    };
    let resolution = match nemesis_config::resolve_model_config(&cfg, alias) {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("[Board] board.plan.model='{alias}' 解析失败：{e}，回落主模型");
            return None;
        }
    };
    let factory_cfg = FactoryConfig {
        proxy: resolution.proxy.clone(),
        llm_ref: format!("{}/{}", resolution.provider_name, resolution.model_name),
        api_key: resolution.api_key.clone(),
        api_base: resolution.api_base.clone(),
        workspace: resolution.workspace.clone(),
        connect_mode: resolution.connect_mode.clone(),
        protocol: resolution.protocol.clone(),
        timeout_secs: resolution.timeout_secs,
        stream_mode: resolution.stream_mode.clone(),
        cache_breakpoints: resolution.cache_breakpoints,
        extra_body: resolution.extra_body.clone(),
        account_id: String::new(),
        headers: std::collections::HashMap::new(),
    };
    let provider = match create_provider(&factory_cfg) {
        Ok(p) => p,
        Err(e) => {
            tracing::warn!("[Board] board.plan.model='{alias}' provider 构造失败：{e}，回落主模型");
            return None;
        }
    };
    let adapter: std::sync::Arc<dyn LlmProvider> = std::sync::Arc::new(ProviderAdapter::new(
        provider,
        resolution.model_name.clone(),
    ));
    Some((adapter, resolution.model_name))
}

/// 拆解链 spawn 单点（超时重拆 #1 配置化）：= panic 留痕监视壳
///（[`spawn_plan_chain_watched`]）+ 超时重拆监视。attempt 从 1 起；重拆
/// attempt+1 新 plan_id；attempt 耗尽停车（评论 + `board.plan_failed` +
/// RUNNING_PLANS 摘除）——停车而非无限烧 LLM。
///
/// 设计注记（四入口覆盖面）：fire-and-forget 三入口（WSAPI `issue.plan` /
/// autopilot `auto_plan` / 项目 `auto_start`）+ 重启恢复 + 触点恢复钩子
/// （规格确认续跑）走本函数；agent 工具 `board_issue plan` 是同步
/// await 形态（agent 自盯结果，LLM 调用受 provider 600s 超时 + parse 3 轮
/// 上限约束），不挂后台监视。
pub fn spawn_plan_chain(
    env: Arc<PlanChainEnv>,
    plan_id: String,
    attempt: u32,
    cfg: BoardPlanConfig,
) {
    let chain_plan_id = plan_id.clone();
    let fut_env = env.clone();
    // 失败重试回调：捕获本 env，重试链走同一 spawn_plan_chain——panic 壳/
    // 超时监视对新链自动续上（与超时重拆回调同形；attempt/config 由链内
    // 失败臂现读传入）。
    let retry_env = env.clone();
    let retry_respawn: PlanRespawnFn = std::sync::Arc::new(move |new_plan_id, next, new_cfg| {
        spawn_plan_chain(retry_env.clone(), new_plan_id, next, new_cfg);
    });
    let fut = async move {
        if let Err(e) = execute_plan_chain(
            &fut_env.store,
            fut_env.cluster.clone(),
            fut_env.agent_loop.clone(),
            fut_env.issue.clone(),
            fut_env.actor.clone(),
            &chain_plan_id,
            fut_env.home.as_deref(),
            fut_env.hub.as_deref(),
            attempt,
            Some(&retry_respawn),
            fut_env.estop.as_ref(),
        )
        .await
        {
            tracing::warn!(
                "[Board] plan chain failed issue={} plan={chain_plan_id}: {e}",
                fut_env.issue.id
            );
        }
    };
    spawn_plan_chain_watched(
        env.store.clone(),
        env.hub.clone(),
        env.issue.id,
        plan_id.clone(),
        fut,
    );
    spawn_plan_timeout_watch(env, plan_id, attempt, cfg);
}

/// 超时重拆监视（D）：`timeout_secs`（0=不限，不监视）后醒来检查
/// RUNNING_PLANS——条目仍在 = 超时（正常完成 / panic / 错误路径的 guard
/// 都已摘条目）。处置：摘除本 plan_id（旧链 LLM 返回后 superseded 自检
/// 静默放弃——tokio 任务不可取消，双闸防双发车）→ 评论 → 重拆或停车。
/// `cfg` 由调用方注入（生产读 config，测试传秒级短值——#1 裁决）。
fn spawn_plan_timeout_watch(
    env: Arc<PlanChainEnv>,
    plan_id: String,
    attempt: u32,
    cfg: BoardPlanConfig,
) {
    // 重拆回调：捕获本 env，新链走同一 spawn_plan_chain——panic 壳/
    // 超时监视对新链自动续上（递归语义逐位保真）。
    let respawn_env = env.clone();
    let respawn_chain: std::sync::Arc<dyn Fn(String, u32, BoardPlanConfig) + Send + Sync> =
        std::sync::Arc::new(move |new_plan_id: String, next: u32, new_cfg| {
            spawn_plan_chain(respawn_env.clone(), new_plan_id, next, new_cfg);
        });
    // ④-b 本体下沉 nemesis-workflow-core plan_chain（被顶替双闸纯移动
    // 零语义）——hub 经 publish 接缝闭包注入，None 诚实降级逐位保留。
    spawn_plan_timeout_watch_core(
        env.store.clone(),
        env.issue.clone(),
        env.home.clone(),
        hub_publish_closure(env.hub.clone()),
        plan_id,
        attempt,
        cfg,
        respawn_chain,
    );
}

/// gateway 重启拆解恢复（无人值守闭环）：RUNNING_PLANS
/// 是内存态、重启杀拆解任务——旧行为 = 父单停留「已开始自动拆解」评论态
/// 等手动重拆（无人值守语义下 = 流程中断）。启动恢复扫描：状态仍
/// backlog/todo + 最新系统评论为拆解中形态 + 无子单 + 不在 RUNNING_PLANS
/// 的单子 = 中断残留 → 自动重新发起拆解（走 [`spawn_plan_chain`] 同一
/// 超时重拆链，attempt 重计）。手动 cancel 的单子状态非 backlog/todo 天然
/// 排除；恢复拆解同受 `board.plan.max_attempts` 闸。
///
/// 调用点 = gateway 装配期（评审重放扫描同阶段，moderator 槽已装配）。
/// 守卫链：`board.plan.restart_recover`（默认开，关=关回旧行为）→ estop
/// 挂起跳过（急停意志优先，恢复不抢跑；estop release 不自动补拆——用户
/// 释放后可手动重拆或重启）→ 非 master 节点跳过（worker 本地 board.db 是
/// 只读镜像，拆解/派发链跑在 master）。返回恢复发起数。
pub fn recover_interrupted_plans(
    store: &Arc<BoardStore>,
    cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
    agent_loop: Arc<AgentLoop>,
    home: Option<std::path::PathBuf>,
    hub: Option<Arc<EventHub>>,
    estop: Option<&std::sync::Arc<nemesis_agent::estop::EstopState>>,
) -> usize {
    // role 闸现场求值（None 集群 = 允许；worker 镜像跳过）。
    let role_allows = cluster
        .as_ref()
        .map(|c| matches!(c.role().as_str(), "coordinator" | "master" | "manager"))
        .unwrap_or(true);
    let probe = estop.map(|e| AgentEstopProbeRef(e.as_ref()));
    // 新链效果面回调。
    let spawn_chain =
        |issue: nemesis_board::Issue, plan_id: String, attempt: u32, cfg: BoardPlanConfig| {
            let env = Arc::new(PlanChainEnv {
                store: store.clone(),
                cluster: cluster.clone(),
                agent_loop: agent_loop.clone(),
                issue,
                actor: Actor::system("board"),
                home: home.clone(),
                hub: hub.clone(),
                estop: estop.cloned(),
            });
            spawn_plan_chain(env, plan_id, attempt, cfg);
        };
    // ④-c 判定本体下沉 nemesis-workflow-core plan_chain（守卫链/扫描/
    // 双保险/评论纯移动零语义）——role 布尔 + estop 探针 + spawn 闭包
    // 三接缝注入。
    recover_interrupted_plans_core(
        store,
        role_allows,
        probe
            .as_ref()
            .map(|p| p as &dyn nemesis_workflow_core::gates::EstopProbe),
        home.as_deref(),
        &spawn_chain,
    )
}

/// U-B中断续拆：探针解封后对 `pending=plan` 中断档案重建拆解链
/// （与恢复同链——走 [`spawn_plan_chain`] 超时重拆链，attempt 重计 1）。
/// 在途双保险：该单已有在途链 = 让位（扫描/探针/手动三方竞态防双发车）。
/// 返回是否实际发车。
pub fn respawn_plan_chain(
    store: &Arc<BoardStore>,
    cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
    agent_loop: Arc<AgentLoop>,
    issue: nemesis_board::Issue,
    home: Option<std::path::PathBuf>,
    hub: Option<Arc<EventHub>>,
    estop: Option<std::sync::Arc<nemesis_agent::estop::EstopState>>,
) -> bool {
    // 新链效果面回调。
    let spawn_chain =
        |issue: nemesis_board::Issue, plan_id: String, attempt: u32, cfg: BoardPlanConfig| {
            let env = Arc::new(PlanChainEnv {
                store: store.clone(),
                cluster: cluster.clone(),
                agent_loop: agent_loop.clone(),
                issue,
                actor: Actor::system("board"),
                home: home.clone(),
                hub: hub.clone(),
                estop: estop.clone(),
            });
            spawn_plan_chain(env, plan_id, attempt, cfg);
        };
    // ④-c 判定本体下沉 nemesis-workflow-core plan_chain（在途让位/续拆
    // 评论/发车回调纯移动零语义）。
    respawn_plan_chain_core(store, issue, home.as_deref(), &spawn_chain)
}

// ---------------------------------------------------------------------------
// 编排主体
// ---------------------------------------------------------------------------

/// 全自动流转 /：plan 链共享编排（WSAPI `issue.plan` 一段、agent 工具
/// `board_issue plan`、autopilot `auto_plan`、项目 `auto_start` 四入口的
/// 统一定义）。编排 = 团队经验检索（发起点定格）→ [`run_planner`] →
/// 预览入 [`PLAN_CACHE`] + `board.plan_ready` 事件 → 旗标现读（true 则
/// [`confirm_plan`] 发车 + 系统评论；失败预览不保留转人工补建/重拆 +
/// `board.plan_failed`）。
///
/// 失败重试退避秒数（纯函数便于单测）：base × 2^(attempt-1)，封顶
/// [`RETRY_BACKOFF_CAP_SECS`]。base=0 → 恒 0（立即重试）。
pub fn retry_backoff_secs(base: u64, attempt: u32) -> u64 {
    const RETRY_BACKOFF_CAP_SECS: u64 = 300;
    if base == 0 {
        return 0;
    }
    // 2^(attempt-1)；attempt 上界钳 20（1<<20 已远超 cap，饱和即封顶）。
    let exp = attempt.saturating_sub(1).min(20);
    base.saturating_mul(1u64 << exp).min(RETRY_BACKOFF_CAP_SECS)
}

/// estop 可中断退避等待：返回 false = estop 在退避期间触发（调用方写
/// 中断档案后停车，重启恢复链接手）。estop=None / secs=0 = 不可中断立即过。
async fn backoff_wait_interruptible(
    secs: u64,
    estop: Option<&nemesis_agent::estop::EstopState>,
) -> bool {
    if secs == 0 {
        return estop.map(|e| !e.is_engaged()).unwrap_or(true);
    }
    match estop {
        Some(e) => {
            let mut rx = e.subscribe();
            tokio::select! {
                () = tokio::time::sleep(std::time::Duration::from_secs(secs)) => true,
                // estop 触发（engaged 翻 true）即中断退避。
                _ = rx.wait_for(|v| *v) => false,
            }
        }
        None => {
            tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
            true
        }
    }
}

/// 同步调用（不 spawn）——调用方决定阻塞（agent 工具拿完整结果汇报）还是
/// 丢后台（WSAPI / autopilot / 项目启动）。`plan_id` 由调用方生成传入（用户
/// / agent 手里确认发车的凭据）。错误契约：**所有**失败路径的 SSE
/// `board.plan_failed` 发布在链内完成，调用方只记日志 / 透传错误。
///
/// `home` 供旗标现读（config.json 热改即时生效；None = 视为关闭，
/// fail-closed 回人工确认）。`hub` 供 SSE 事件（cron 路径 None——诚实降级：
/// 无实时推送，评论/落库/发车链路完整）。`attempt` = 第几次尝试（1 起；
/// 超时重拆链每次 +1，随 [`RunningPlan`] 注册与 `board.plan_started`
/// 载荷透出——前端横幅「第 N 次尝试」数据源）。
///
/// `respawn` = 失败重试回调（[`spawn_plan_chain`] 装配；None = agent 工具
/// 同步路径等无后台语义入口，失败直接停车不重试）。`estop` = 失败退避
/// 可中断句柄（None = 退避不可中断，退避完照常走 superseded 复查闸）。
pub async fn execute_plan_chain(
    store: &Arc<BoardStore>,
    cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
    agent_loop: Arc<AgentLoop>,
    issue: nemesis_board::Issue,
    actor: Actor,
    plan_id: &str,
    home: Option<&std::path::Path>,
    hub: Option<&EventHub>,
    attempt: u32,
    respawn: Option<&PlanRespawnFn>,
    estop: Option<&std::sync::Arc<nemesis_agent::estop::EstopState>>,
) -> Result<serde_json::Value, String> {
    // 停车面总监前置（批 4）需要共享 Arc 句柄——本链内退避等待仍用裸引用。
    let estop_state: Option<&nemesis_agent::estop::EstopState> = estop.map(|e| e.as_ref());
    let started = std::time::Instant::now();
    // BUG-20261225-024：发起闸——父单已终态（人工取消/验收）不发起拆解；
    // 重拆/恢复重拉同样命中，先行回读才不会对着终态父单发「已开始拆解」。
    if let Ok(live) = store.get_issue(issue.id)
        && live.status.is_terminal()
    {
        return Err(format!("父单已终态（{}），不发起拆解", live.status));
    }
    // 项目编排流程闸（2026-12-11 编排框架批1 ②）：在封存闸之前——流程闸
    // （项目环节没到）先于一切副作用，封存闸写中断档案、规格闸挂卡/蒸馏，
    // 环节没到就都不该发生。等人时提前返回 waiting_human 载荷（拆解评论
    // 不发、运行态不登记——超时监视与拆解恢复都因此不会误接手）。散单
    //（无项目归属）不调流程；Err 透传（诚实失败不静默放行）。
    if let Some(payload) = crate::board::orchestration::plan_admission(store, &issue)? {
        return Ok(payload);
    }
    // U-B：LLM 端点不可用封存闸——拆解发起短路。自动/手动同闸：
    // 手动得到诚实挂起说明 + 中断档案（意图不丢，恢复后探针自动续做），
    // 不是静默吞掉。
    if frozen_now() {
        if let Some(ws) = handoff_workspace_root().map(|p| p.as_path()) {
            write_interruption(
                ws,
                store,
                &issue,
                "plan",
                format!("拆解发起时 LLM 端点不可用封存中（attempt {attempt}）：恢复后探针自动续拆"),
                serde_json::json!({ "plan_id": plan_id, "attempt": attempt }),
            );
        }
        tracing::warn!(
            "[Board] plan chain 挂起 issue={}：LLM 端点不可用封存中（恢复后自动续做）",
            issue.id
        );
        return Err(
            "⏸ LLM 端点不可用（封存中）：拆解已挂起，端点恢复后自动续做；也可稍后手动重拆（issue.plan）"
                .to_string(),
        );
    }
    let ub_cfg = unavailable_cfg(home);
    // 人工触点 P2 规格闸（体验型 quality=experience 才非 Skip）：有人值守
    // + 无终态规格 → 蒸馏挂卡提前返回（不拆解）；无人值守/已有终态规格
    // → 规格烧进单据后照常进 planner。判定 Err 透传（诚实失败不静默放行）。
    let spec_gate = {
        match spec_gate_decision(store, &issue)? {
            SpecGateAction::Skip => ("planning", None),
            SpecGateAction::WaitPending(tp) => {
                ("awaiting-human", Some(SpecGateAction::WaitPending(tp)))
            }
            SpecGateAction::DistillWait => ("spec-distill", Some(SpecGateAction::DistillWait)),
            SpecGateAction::DistillProceed => {
                ("spec-distill", Some(SpecGateAction::DistillProceed))
            }
            SpecGateAction::ProceedWithSpec(tp) => {
                ("planning", Some(SpecGateAction::ProceedWithSpec(tp)))
            }
        }
    };
    // 拆解运行期可观测（「停着」事故）：running 条目（guard 摘除）
    // + `board.plan_started` SSE + 父单「已开始拆解」评论。planner 单次
    // 4~7 分钟且此前全程零反馈，用户体感=「停着」。phase 随规格闸分支
    // （spec-distill / awaiting-human 透出到运行横幅）。
    RUNNING_PLANS.lock().insert(
        plan_id.to_string(),
        RunningPlan {
            issue_id: issue.id,
            started_at: started,
            attempt,
            phase: spec_gate.0,
        },
    );
    let _running_guard = RunningPlanGuard {
        plan_id: plan_id.to_string(),
    };
    if let Some(hub) = hub {
        hub.publish(
            "board.plan_started",
            serde_json::json!({
                "plan_id": plan_id,
                "issue_id": issue.id,
                "issue_number": issue.number,
                "attempt": attempt,
            }),
        );
    }
    // 规格触点分支：等人臂提前返回（拆解评论不发——发「已开始自动
    // 拆解」就是说谎）；进拆解臂把规格烧进单据后照常走 planner。
    {
        match spec_gate.1 {
            None | Some(SpecGateAction::Skip) => {}
            Some(SpecGateAction::WaitPending(tp)) => {
                return Ok(serde_json::json!({
                    "status": "waiting_human",
                    "touchpoint_id": tp.id,
                    "kind": "spec",
                    "phase": "awaiting-human",
                    "message": "规格草案已在等待人工确认（重复触发幂等早退，不重复挂卡）",
                }));
            }
            Some(SpecGateAction::DistillWait) => {
                if let Err(ce) = store.add_comment(NewComment {
                    issue_id: issue.id,
                    author: Actor::system("board"),
                    content: "📐 体验型任务：先蒸馏规格草案供你确认（工作台 /workbench 处理；确认后自动继续拆解，超时按草案发车）".to_string(),
                    parent_id: None,
                    ctype: CommentType::System,
                }) {
                    tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", issue.id);
                }
                let swap = board_plan_model_swap(home);
                let spec = run_spec_distill(&agent_loop, &issue, swap).await;
                // superseded 自检（双闸家族·规格蒸馏臂）：蒸馏 LLM future
                // 不可取消，超时重拆监视可能在飞行中摘条目发起新链——旧链
                // 返回后先验证自己仍在册，被取代 = 静默放弃：不挂卡、不转
                // 承载单状态、不发事件。缺此哨 = 双规格卡（两链并发蒸馏各
                // 挂一张）→ 双 settle → resume 钩子双发车 → 双拆解。
                if !RUNNING_PLANS.lock().contains_key(plan_id) {
                    tracing::info!(
                        "[Board] plan chain superseded（已被超时重拆取代，规格蒸馏臂）issue={} plan={plan_id}，旧链静默放弃",
                        issue.id
                    );
                    return Ok(serde_json::json!({
                        "status": "superseded",
                        "plan_id": plan_id,
                        "issue_id": issue.id,
                    }));
                }
                let tp_cfg = live_attendance_config();
                let deadline = deadline_from_cfg(
                    now_ms(),
                    &tp_cfg,
                    nemesis_board::models::TouchpointKind::Spec,
                );
                let tp = create_touchpoint_card(
                    store,
                    &actor,
                    issue.id,
                    issue.project_id,
                    nemesis_board::models::TouchpointKind::Spec,
                    &spec_payload(&spec),
                    deadline,
                )?;
                if let Err(e) = store.transition_issue(issue.id, IssueStatus::InReview, &actor) {
                    tracing::warn!(
                        "[Board] 规格挂卡后承载单转 in_review 失败 issue={}: {e}",
                        issue.id
                    );
                }
                return Ok(serde_json::json!({
                    "status": "waiting_human",
                    "touchpoint_id": tp.id,
                    "kind": "spec",
                    "distilled": spec.distilled,
                    "phase": "spec-distill",
                    "message": "规格草案已挂卡，等待人工确认；确认/超时默认后自动续跑拆解",
                }));
            }
            Some(SpecGateAction::DistillProceed) => {
                let swap = board_plan_model_swap(home);
                let spec = run_spec_distill(&agent_loop, &issue, swap).await;
                // superseded 自检（同规格蒸馏臂，无人值守直通版）：被取代 =
                // 不评论、不挂卡、不烧录、不进 planner——新链重走 DistillProceed
                // 全程，旧链在这里之后做的一切都是与新链重复的副作用。
                if !RUNNING_PLANS.lock().contains_key(plan_id) {
                    tracing::info!(
                        "[Board] plan chain superseded（已被超时重拆取代，无人值守规格直通臂）issue={} plan={plan_id}，旧链静默放弃",
                        issue.id
                    );
                    return Ok(serde_json::json!({
                        "status": "superseded",
                        "plan_id": plan_id,
                        "issue_id": issue.id,
                    }));
                }
                // 假设清单落账（计划 §2 超时默认发车同款纪律：直通即默认
                // 动作，假设清单必须可回查）。
                let assumptions = if spec.assumptions.is_empty() {
                    "—".to_string()
                } else {
                    spec.assumptions
                        .iter()
                        .enumerate()
                        .map(|(i, a)| format!("{}. {}", i + 1, a))
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                if let Err(ce) = store.add_comment(NewComment {
                    issue_id: issue.id,
                    author: Actor::system("board"),
                    content: format!(
                        "📐 无人值守：规格已蒸馏（不等待确认，直通拆解）\n\n**假设清单**\n{assumptions}"
                    ),
                    parent_id: None,
                    ctype: CommentType::System,
                }) {
                    tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", issue.id);
                }
                // 触点照常记档并按默认收口（无人值守是默认态，全程留痕；
                // 汇报包的替决假设清单读它）。失败只 warn——蒸馏链照常。
                if let Err(e) = create_and_default_touchpoint(
                    store,
                    &actor,
                    issue.id,
                    issue.project_id,
                    nemesis_board::models::TouchpointKind::Spec,
                    &spec_payload(&spec),
                ) {
                    tracing::warn!("[Board] 无人值守规格触点记档失败 issue={}: {e}", issue.id);
                }
                if let Err(e) = apply_spec_to_issue(store, &issue, &spec.version, &spec) {
                    tracing::warn!("[Board] 无人值守规格烧录失败 issue={}: {e}", issue.id);
                }
            }
            Some(SpecGateAction::ProceedWithSpec(tp)) => match spec_from_payload(&tp.payload) {
                Some(spec) => {
                    if let Err(e) = apply_spec_to_issue(store, &issue, &spec.version, &spec) {
                        tracing::warn!("[Board] 已确认规格烧录失败 issue={}: {e}", issue.id);
                    }
                }
                None => {
                    tracing::warn!(
                        "[Board] 终态规格触点 payload 缺 spec tp={}：跳过烧录照常拆解",
                        tp.id
                    );
                }
            },
        }
    }
    if let Err(ce) = store.add_comment(NewComment {
        issue_id: issue.id,
        author: Actor::system("board"),
        content: "🧩 已开始自动拆解（planner 运行中，通常 3~8 分钟；完成后按 auto_confirm 自动发车或转人工确认）"
            .to_string(),
        parent_id: None,
        ctype: CommentType::System,
    }) {
        tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", issue.id);
    }
    // .5：planner 的 meta 级经验注入——同步检索渲染（发起点定格，避免长
    // LLM 调用期间的经验变更串进本次拆解）。meta 注入不计 use_count（计数
    // 只认面向 worker 的派发注入）。
    let team_experience: Vec<String> = {
        let entries = store.list_team_memory(None, false).unwrap_or_default();
        let issue_text = format!(
            "{}\n{}\n{}",
            issue.title,
            issue.description,
            issue.acceptance_criteria.as_deref().unwrap_or("")
        );
        let hits = nemesis_board::match_experiences(
            &entries,
            &issue_text,
            &issue.required_tags,
            nemesis_board::MAX_MATCHED_EXPERIENCES,
        );
        nemesis_board::render_planner_experience_strings(&hits)
    };
    // R-10（goal）：集群画像注入——planner 拆解即按可执行者对齐
    // （名字/角色/tags/能力；投影与派发匹配器同源）。无在线节点 → None。
    let cluster_profile: Option<String> = cluster.as_ref().and_then(|c| {
        let lines: Vec<String> = project_dispatch_candidates(c)
            .iter()
            .map(|p| {
                let tags = if p.tags.is_empty() {
                    "—".to_string()
                } else {
                    p.tags.join("/")
                };
                let caps = if p.capabilities.is_empty() {
                    String::new()
                } else {
                    format!(" caps={}", p.capabilities.join("/"))
                };
                // backend 宣告进画像——planner 才知道给哪类子单标
                // required_backend（值域 process/vm；未宣告节点显示 —）。
                let backend = match p.runtime_backend.as_deref() {
                    Some(b) if !b.is_empty() => format!(" backend={b}"),
                    _ => String::new(),
                };
                format!("- {} [role={} tags={tags}]{caps}{backend}", p.name, p.role)
            })
            .collect();
        (!lines.is_empty()).then(|| lines.join("\n"))
    });
    // BUG `board.plan.model` dead-key 修复：覆盖模型解析（None =
    // 未配置/解析失败回落主模型——warn 已在 helper 内留痕）。
    let plan_model_swap = board_plan_model_swap(home);
    // 判据编写链执行根适配（BUG 2026-12-07 根修批次一）：项目单查绑定
    // 目录渲染执行根事实段进拆解材料——planner 判据出生即按 code/ 布局
    // 写（此前判据写「项目根目录」与 worker 执行根错位，锚点必 MISS）。
    // 非项目单 / 查询失败 / 目录空 = None 零注入。
    let project_directory: Option<String> = issue
        .project_id
        .and_then(|pid| store.get_project(pid).ok())
        .and_then(|p| p.directory)
        .filter(|d| !d.trim().is_empty());
    let (subs, downgrades, scope_expansions) = match run_planner(
        &agent_loop,
        &issue,
        team_experience,
        cluster_profile,
        Some(board_discussion_wait_secs(home)),
        plan_model_swap.as_ref(),
        project_directory.as_deref(),
        Some(&crate::board::host_env::host_env_facts(home)),
    )
    .await
    {
        Ok((subs, downgrades, scope_expansions)) => {
            // U-B：planner 成功 = 端点活证据（连击清零/封存解除——生产里
            // 封存期到不了这里：入口闸已拦）。
            record_llm_success(&ub_cfg);
            (subs, downgrades, scope_expansions)
        }
        Err(e) => {
            // U-B：planner 失败喂封存判定；恰好触发封存 = 全部在途工作写
            // 中断档案（本单 + 其它在途拆解链）。
            let tripped = record_llm_failure(&ub_cfg, &e);
            if tripped {
                write_trip_interruptions(
                    handoff_workspace_root().map(|p| p.as_path()),
                    store,
                    Some((
                        &issue,
                        "plan",
                        format!(
                            "拆解在途（attempt {attempt}）时 LLM 端点不可用封存：恢复后自动续拆"
                        ),
                        serde_json::json!({ "plan_id": plan_id, "attempt": attempt }),
                    )),
                    &e,
                );
            }
            // superseded 优先于失败面（双闸）：被超时重拆取代的旧链
            // 静默放弃——不发失败评论、不发 plan_failed（旧链迟到的失败
            // 事件会撤掉新链横幅），不消费解析结果。
            if !RUNNING_PLANS.lock().contains_key(plan_id) {
                tracing::info!(
                    "[Board] plan chain superseded（已被超时重拆取代）issue={} plan={plan_id}，旧链静默放弃",
                    issue.id
                );
                return Ok(serde_json::json!({
                    "status": "superseded",
                    "plan_id": plan_id,
                    "issue_id": issue.id,
                }));
            }
            tracing::warn!("[Board] planner failed issue={}: {e}", issue.id);
            let err_short: String = e.chars().take(200).collect();

            // ---- 失败自动重试臂（BUG：planner 终态失败无自动续拆）----
            // 旧形态失败即停车转人工——无人值守语义下一次瞬时失败即断流，
            // 瞬时故障（端点重启/网络抖动/限流尖峰）恢复后流程停在
            // 「待你决策」。现失败臂先评论留痕 + 指数退避后同链重试
            //（attempt+1，新 plan_id，panic 壳/超时监视随 spawn_plan_chain
            // 自动续上），达 max_attempts 上限才落下方停车面。
            // 排除面：
            // - tripped（U-B 封存恰触发）= 不在此臂重试——封存闸会在新链
            //   入口短路，恢复权威路径是探针中断档案续拆（上方已写）；
            // - respawn=None（agent 工具同步路径）= 无后台语义，直接停车；
            // - retry_on_error=false / attempt 耗尽 = 落停车面。
            let retry_cfg = nemesis_workflow_core::plan_chain::plan_chain_cfg(home);
            let retryable = !tripped
                && retry_cfg.retry_on_error
                && (retry_cfg.max_attempts == 0 || attempt < retry_cfg.max_attempts);
            if retryable && let Some(retry_respawn) = respawn {
                let next = attempt + 1;
                let wait = retry_backoff_secs(retry_cfg.retry_backoff_secs, attempt);
                let wait_note = if wait > 0 {
                    format!("{wait}s 后")
                } else {
                    "立即".to_string()
                };
                if let Err(ce) = store.add_comment(NewComment {
                    issue_id: issue.id,
                    author: Actor::system("board"),
                    content: format!(
                        "🔄 planner 拆解失败（attempt {attempt}），{wait_note}自动重试（第 {next} 次）：{err_short}"
                    ),
                    parent_id: None,
                    ctype: CommentType::System,
                }) {
                    tracing::warn!(
                        "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                        issue.id
                    );
                }
                tracing::info!(
                    "[Board] plan chain retry armed issue={} attempt={attempt} next={next} backoff={wait}s",
                    issue.id
                );
                // 重试面事件（板面横幅/日志流可见；非终态不发布
                // board.plan_failed——前端 plan_failed=撤 planning 态，重试
                // 链 plan_started 会自然续上横幅）。
                if let Some(hub) = hub {
                    hub.publish(
                        "board.plan_retrying",
                        serde_json::json!({
                            "plan_id": plan_id,
                            "issue_id": issue.id,
                            "attempt": next,
                            "backoff_secs": wait,
                        }),
                    );
                }
                if !backoff_wait_interruptible(wait, estop_state).await {
                    // estop 退避中断：写中断档案（重启恢复链扫 🔄 拆解中
                    // 前缀续拆；estop release 不自动补跑——急停意志优先）。
                    if let Some(ws) = handoff_workspace_root().map(|p| p.as_path()) {
                        write_interruption(
                            ws,
                            store,
                            &issue,
                            "plan",
                            format!(
                                "拆解重试退避中 estop 触发（attempt {attempt}）：恢复后探针自动续拆"
                            ),
                            serde_json::json!({ "plan_id": plan_id, "attempt": attempt }),
                        );
                    }
                    tracing::warn!(
                        "[Board] plan chain 重试退避被 estop 中断 issue={}",
                        issue.id
                    );
                    return Err("拆解重试退避被急停中断（急停释放/恢复后自动续做）".to_string());
                }
                // 退避期间超时监视可能已摘条目发起重拆链——双闸复查
                //（被取代 = 静默放弃，不与新链双发车）。
                if !RUNNING_PLANS.lock().contains_key(plan_id) {
                    tracing::info!(
                        "[Board] plan chain superseded（退避期间已被超时重拆取代）issue={} plan={plan_id}，旧链静默放弃",
                        issue.id
                    );
                    return Ok(serde_json::json!({
                        "status": "superseded",
                        "plan_id": plan_id,
                        "issue_id": issue.id,
                    }));
                }
                RUNNING_PLANS.lock().remove(plan_id);
                let new_plan_id = format!("plan-{}", uuid::Uuid::new_v4());
                tracing::info!(
                    "[Board] plan chain 失败重试发车 issue={} new_plan={new_plan_id} attempt={next}",
                    issue.id
                );
                retry_respawn(new_plan_id, next, retry_cfg);
                return Ok(serde_json::json!({
                    "status": "retrying",
                    "plan_id": plan_id,
                    "issue_id": issue.id,
                    "attempt": next,
                    "note": "拆解失败已按退避计划自动重试（新链接管，达上限仍会停车转人工）",
                }));
            }

            // 停车面（重试关闭 / attempt 耗尽 / U-B 封存 / 无后台语义）：
            // 观测面：失败评论留痕（SSE 只在线可见，评论持久可回查；
            // 截断 200 字符防异常长报错刷屏单据）。U-A：最终失败 = 停车，
            // 落现场档案。
            // 停车原因注记（四条到达路径各自诚实：封存 / 同步入口 /
            // 开关关 / attempt 耗尽）。
            let park_ctx = if tripped {
                "LLM 端点不可用封存中（恢复后探针自动续拆）".to_string()
            } else if respawn.is_none() {
                "同步入口无自动重试".to_string()
            } else if !retry_cfg.retry_on_error {
                "自动重试未开启（board.plan.retry_on_error=false）".to_string()
            } else if retry_cfg.max_attempts > 0 {
                format!(
                    "已自动重试至 attempt {attempt}/{} 仍失败",
                    retry_cfg.max_attempts
                )
            } else {
                format!("已自动重试至 attempt {attempt} 仍失败")
            };
            // —— 裁决类出口先总监后人工（停车出口接总监修复计划批 4）——
            // 拆解 N 轮全败 = 判断题（端点故障 / 配置错误 / 任务本身拆不动
            // 的归因），先总监读链上档案裁决；穷尽才落人工停车档案。拆解链
            // 无单据外语境（无评审/锚点档案），trigger 直陈失败现场。
            // home 缺席（无后台语义的同步入口形态）= 总监机制不装配——轮次
            // 账本与配置读取无真相源，落既有停车面诚实保底。
            let mut director_parked = false;
            // RemedyDispatched 臂旗标（2026-12-10 复审补漏）：总监方案已
            // 续转主流程（修订单已建/复评已触发）= 单据**不落停车档案**
            // （AdjudicatedExit 契约「RemedyDispatched = 流程续转不落停车
            // 档案」，评审链调用点与回归钉同款执行）——总监已路由续转时
            // 再落「手动重拆」档案，操作者按档案手动重拆与总监方案双头并行。
            let mut director_remedy_dispatched = false;
            if let Some(home_path) = home {
                // deps ad hoc（最小装配 = 评审链 BoardReviewDeps 的拆解链化
                // 身）：cluster 缺席 = 离线 Cluster 台柱（内存态无 socket，
                // 仅 identity 署名占位，不派发；Cluster::new 离线先例）。
                let cluster_arc = cluster.clone().unwrap_or_else(|| {
                    std::sync::Arc::new(nemesis_cluster::cluster::Cluster::new(
                        nemesis_cluster::types::ClusterConfig {
                            node_id: "node-headless".to_string(),
                            bind_address: "127.0.0.1:0".to_string(),
                            peers: vec![],
                            node_name: String::new(),
                        },
                    ))
                });
                let deps = crate::board::review::BoardReviewDeps {
                    store: store.clone(),
                    workspace: handoff_workspace_root()
                        .map(|p| p.to_path_buf())
                        .unwrap_or_else(|| std::env::current_dir().unwrap_or_default()),
                    home: home_path.to_path_buf(),
                    moderator_loop: Arc::new(parking_lot::RwLock::new(Some(agent_loop.clone()))),
                    identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(
                        cluster_arc.clone(),
                    )),
                    cluster: cluster_arc.clone(),
                    estop: estop.cloned().unwrap_or_else(|| {
                        std::sync::Arc::new(nemesis_agent::estop::EstopState::new())
                    }),
                    estop_parked: Arc::new(std::sync::Mutex::new(Vec::new())),
                    selfcheck: crate::board::review::SelfcheckRegistry::with_store(Some(
                        store.clone(),
                    )),
                    playtest: crate::board::review::PlaytestRegistry::with_store(Some(
                        store.clone(),
                    )),
                    #[cfg(feature = "security")]
                    security_slot: None,
                };
                let reviewer = Actor::agent(cluster_arc.node_id());
                let human_mention = if issue.creator.kind == "admin" {
                    format!("@{} ", issue.creator.id)
                } else {
                    String::new()
                };
                match crate::board::review::adjudicate_or_park(
                    &deps,
                    &issue,
                    Some(&agent_loop),
                    &format!(
                        "planner 拆解失败（{park_ctx}，attempt {attempt}）：{err_short}——拆解链全败后的归因（端点/配置/任务可行性）是判断题，请读档案裁决并给三要素指令（诊断证据/解决方案/验收判据）。"
                    ),
                    &reviewer,
                    &human_mention,
                    Some(nemesis_board::handoff::HandoffSpec {
                        stop_kind: "plan_exhausted",
                        suggested_action: "retry",
                        hint: format!(
                            "planner 拆解失败（{park_ctx}）：核查模型端点后手动重拆（issue.plan），或人工直接创建子单。原因：{err_short}"
                        ),
                        resume_entry: "issue.plan（number=NB-x）手动重拆；或人工拆解".into(),
                        environment: serde_json::json!({ "plan_id": plan_id }),
                        attempted: vec![serde_json::json!({
                            "action": "run_planner",
                            "result": err_short,
                        })],
                    }),
                )
                .await
                {
                    crate::board::review::AdjudicatedExit::RemedyDispatched {
                        attribution,
                        note,
                    } => {
                        // director_dispatch 审计（单一漏斗；本链失败事实由
                        // 下方 ❌ 评论与 board.plan_failed 照常承载）。
                        crate::board::review::record_auto_decide(
                            &deps,
                            issue.id,
                            "director_dispatch",
                            "fail",
                            serde_json::json!({
                                "trigger_arm": "plan_exhausted",
                                "plan_id": plan_id,
                                "attempt": attempt,
                                "attribution": attribution,
                                "note": note,
                            }),
                        );
                        // 契约对齐：续转不落停车档案（下方 handoff 门跳过；
                        // ❌ 评论与 board.plan_failed 失败事实照常承载）。
                        director_remedy_dispatched = true;
                    }
                    crate::board::review::AdjudicatedExit::Parked => {
                        // 停车档案已由 terminal_close 按本臂 arm 落盘（原臂
                        // 语义），本面跳过 write_side_handoff 防双档案。
                        director_parked = true;
                    }
                    crate::board::review::AdjudicatedExit::PendingSelfheal => {
                        // 总监前置未就绪/环节故障：⏸ 三通道通知已发。与评审
                        // 链不同（sweep 自动重放续跑），拆解链无自动重放——
                        // 落既有停车档案保底（人工续做的唯一现场载体）。
                    }
                }
            }
            if !director_parked && !director_remedy_dispatched {
                write_side_handoff(
                    store,
                    &issue,
                    "plan_exhausted",
                    "retry",
                    format!(
                        "planner 拆解失败（{park_ctx}）：核查模型端点后手动重拆（issue.plan），或人工直接创建子单。原因：{err_short}"
                    ),
                    "issue.plan（number=NB-x）手动重拆；或人工拆解",
                    serde_json::json!({ "plan_id": plan_id }),
                    vec![serde_json::json!({
                        "action": "run_planner",
                        "result": err_short,
                    })],
                );
            }
            if let Err(ce) = store.add_comment(NewComment {
                issue_id: issue.id,
                author: Actor::system("board"),
                content: format!("❌ planner 拆解失败（attempt {attempt}）：{err_short}"),
                parent_id: None,
                ctype: CommentType::System,
            }) {
                tracing::warn!(
                    "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                    issue.id
                );
            }
            if let Some(hub) = hub {
                hub.publish(
                        "board.plan_failed",
                        serde_json::json!({ "plan_id": plan_id, "issue_id": issue.id, "error": e.clone() }),
                    );
            }
            return Err(e);
        }
    };
    // superseded 自检（双闸之一，成功路径）：超时重拆监视在超时点摘除
    // 本 plan_id 并发起新链——本链的 LLM future 不可取消仍在飞，返回后第一
    // 检查点验证自己仍在 RUNNING_PLANS；不在 = 已被取代 → 静默放弃：不发
    // plan_ready、不落缓存、不评论、不 confirm（防「双计划双发车」）。
    if !RUNNING_PLANS.lock().contains_key(plan_id) {
        tracing::info!(
            "[Board] plan chain superseded（已被超时重拆取代）issue={} plan={plan_id}，旧链静默放弃",
            issue.id
        );
        return Ok(serde_json::json!({
            "status": "superseded",
            "plan_id": plan_id,
            "issue_id": issue.id,
        }));
    }
    // BUG-20261225-024：执行闸——LLM 窗口内父单可能已终态（人工取消/验收
    // 落定），回读现态整链放弃：不写 AC、不发「拆解完成」、不落预览、不
    // confirm；读失败按快照继续（确认端 confirm_plan_core 还有终态闸）。
    if let Ok(live) = store.get_issue(issue.id)
        && live.status.is_terminal()
    {
        if let Err(ce) = store.add_comment(NewComment {
            issue_id: issue.id,
            author: Actor::system("board"),
            content: format!(
                "🧩 拆解作废：父单在本单拆解期间已终态（{}），计划未落库、未发车",
                live.status
            ),
            parent_id: None,
            ctype: CommentType::System,
        }) {
            tracing::warn!(
                "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                issue.id
            );
        }
        tracing::info!(
            "[Board] plan chain 拆解作废（父单已终态 {}）issue={} plan={plan_id}",
            live.status,
            issue.id
        );
        return Ok(serde_json::json!({
            "status": "parent_settled",
            "plan_id": plan_id,
            "issue_id": issue.id,
        }));
    }
    // 父单验收标准起草（预防层， AC 缺失根修）----
    // planner 输出 schema 只有子单级 AC，父单基线不在其中；父单 AC 为空时
    // 收口评审读父单自身 AC = 「未提供」→ 评审诚实 UNSURE 转人工，复评永远
    // 弹回。此处 best-effort 依据子单计划为空基线父单起草整体 AC：成功 =
    // 落库 + 系统评论留痕（用户可在详情页编辑）；失败 = WARN + 评论指路
    // （不阻塞发车——附属步骤失败不拦拆解主流程）。非空基线不动（用户
    // 显式给的 AC 最大）。
    let mut issue = issue;
    if issue
        .acceptance_criteria
        .as_deref()
        .unwrap_or("")
        .trim()
        .is_empty()
    {
        let prompt = build_parent_ac_from_plan_prompt(&issue, &subs);
        match run_ac_draft(
            &agent_loop,
            &prompt,
            plan_model_swap.as_ref(),
            // 看板项目会话化（批次 2）：AC 起草报文随项目会话 home。
            crate::board::review::board_project_log_key(issue.project_id).as_deref(),
        )
        .await
        {
            Ok(draft) => {
                let patch = nemesis_board::IssuePatch {
                    acceptance_criteria: Some(draft.clone()),
                    ..Default::default()
                };
                match store.update_issue(issue.id, &patch, &Actor::system("board")) {
                    Ok(_) => {
                        issue.acceptance_criteria = Some(draft);
                        if let Err(ce) = store.add_comment(NewComment {
                            issue_id: issue.id,
                            author: Actor::system("board"),
                            content: "🧩 父单此前无验收标准，已依据子单计划自动起草（详情页可编辑）；父单收口评审将以此为准，不再因「未提供」转人工".to_string(),
                            parent_id: None,
                            ctype: CommentType::System,
                        }) {
                            tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", issue.id);
                        }
                    }
                    Err(e) => {
                        tracing::warn!("[Board] 父单 AC 起草落库失败 issue={}：{e}", issue.id);
                    }
                }
            }
            Err(e) => {
                tracing::warn!(
                    "[Board] 父单 AC 起草失败 issue={}：{e}（不阻塞发车）",
                    issue.id
                );
                if let Err(ce) = store.add_comment(NewComment {
                    issue_id: issue.id,
                    author: Actor::system("board"),
                    content: format!(
                        "⚠ 父单此前无验收标准，自动起草失败：{e}。父单收口评审将因无基线转人工；可在决策面板「补验收标准 → ✨ AI 起草」手动起草"
                    ),
                    parent_id: None,
                    ctype: CommentType::System,
                }) {
                    tracing::warn!("[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）", issue.id);
                }
            }
        }
    }
    // 标准确认闸（标准有效性闸批 3，无 PRD 流程挂点）：拆解产出命中
    // 「用户原话显式缺口（情况 1）」或「超范围扩展申报（情况 2）」→ 挂
    // 标准确认卡，完整计划持有（无 TTL，卡即窗口），plan_ready 不发、
    // 预览缓存不落、auto_confirm 不走——人裁决后才继续（确认/超时默认 =
    // 按持有计划发车；砍扩展/否决 = 按用户原话范围重拆）。AI 臆造违规
    // 在 PRD 流程已由批 2 prd_gate 当场打回；此处 violations 臂是无 PRD
    // 流程的机器对账兜底（同样进卡，人看得见）。卡挂失败 = fail-closed
    // 整链报错（闸失效不该静默放行脏标准进派发）。
    {
        let env = crate::board::host_env::host_env_facts(home);
        let mut texts: Vec<String> = Vec::new();
        for s in &subs {
            texts.push(s.description.clone());
            texts.push(s.acceptance_criteria.clone());
        }
        let text_refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        // 无 PRD 流程：父单自身 description 就是用户原始需求原文（planner
        // 的直接输入；与 prd_gate 的 parent-desc 推导链不同源——这里没有
        // 上游单据）。
        let scan = nemesis_board::host_env_feasibility_scan(
            &text_refs,
            &env,
            Some(issue.description.trim()),
        );
        let mut gaps: Vec<String> = scan.user_explicit_gaps.clone();
        for v in &scan.violations {
            gaps.push(format!("（机器对账）[{}] {}", v.pattern_id, v.evidence));
        }
        let expansions_json: Vec<serde_json::Value> = scope_expansions
            .iter()
            .map(|e| serde_json::json!({ "feature": e.feature, "reason": e.reason }))
            .collect();
        if !gaps.is_empty() || !expansions_json.is_empty() {
            let payload = serde_json::json!({
                "origin": "plan_confirm",
                "gaps": gaps,
                "expansions": expansions_json,
                "plan_id": plan_id,
            })
            .to_string();
            let cfg = live_attendance_config();
            let card = {
                // 卡挂失败前先别动持有表（失败臂里回滚）。
                nemesis_web::handlers::board::touchpoints::create_criteria_card(
                    store,
                    &cfg,
                    &actor,
                    issue.id,
                    issue.project_id,
                    &payload,
                )
            };
            match card {
                Ok(tp) => {
                    CRITERIA_HELD_PLANS.lock().insert(
                        issue.id,
                        HeldPlan {
                            plan_id: plan_id.to_string(),
                            subs: subs.clone(),
                            downgrades: downgrades.clone(),
                        },
                    );
                    let gap_render = if gaps.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "\n**宿主环境缺口（用户原话显式，bot 无权代删）**：\n{}",
                            gaps.iter()
                                .map(|g| format!("- {g}"))
                                .collect::<Vec<_>>()
                                .join("\n")
                        )
                    };
                    let exp_render = if scope_expansions.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "\n**超出你原话范围的扩展（planner 申报）**：\n{}",
                            scope_expansions
                                .iter()
                                .map(|e| format!("- {}（{}）", e.feature, e.reason))
                                .collect::<Vec<_>>()
                                .join("\n")
                        )
                    };
                    if let Err(ce) = store.add_comment(NewComment {
                        issue_id: issue.id,
                        author: Actor::system("board"),
                        content: format!(
                            "📐 拆解出的验收标准需要你确认（{plan_id}）：{gap_render}{exp_render}\n\n请到工作台处理「标准确认」卡：确认=按计划发车（缺口照干）；砍扩展/否决=按你的原话范围重新拆解。超时默认：{}",
                            if scope_expansions.is_empty() {
                                "接受缺口继续"
                            } else {
                                "砍掉扩展只按原话干"
                            },
                        ),
                        parent_id: None,
                        ctype: CommentType::System,
                    }) {
                        tracing::warn!(
                            "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                            issue.id
                        );
                    }
                    if let Some(hub) = hub {
                        hub.publish(
                            "board.criteria_confirm",
                            serde_json::json!({
                                "plan_id": plan_id,
                                "issue_id": issue.id,
                                "touchpoint_id": tp.id,
                            }),
                        );
                    }
                    return Ok(serde_json::json!({
                        "status": "criteria_confirm",
                        "touchpoint_id": tp.id,
                        "kind": "criteria",
                        "phase": "criteria-confirm",
                        "message": "标准确认卡已挂起（工作台处理；确认后按持有计划发车，砍扩展/否决后按用户原话范围重拆）",
                    }));
                }
                Err(e) => {
                    // fail-closed：卡挂不起来 = 确认窗口不存在，脏标准不能
                    // 静默放行进派发。整链诚实报错（拆解评论已在上游发过
                    // 「已开始拆解」，这里补一条失败评论给入口）。
                    tracing::warn!(
                        "[Board] 标准确认卡挂起失败 issue={}：{e}（整链 fail-closed 报错）",
                        issue.id
                    );
                    return Err(format!(
                        "标准确认卡挂起失败：{e}（确认窗口不存在，不静默放行；请稍后重拆）"
                    ));
                }
            }
        }
    }
    let count = subs.len();
    // 旗标前置：plan_ready 载荷要带 auto_confirm（前端据此直接进
    // 「发车中」态而不是渲染确认按钮），故先读后发。
    // requirement-dev 模板强制自动发车：该模板的确认卡（PlanConfirm）是
    // 唯一人工点——PlanConfirm 已冻结验收标准并放行，拆解产出不得再卡
    // 第二个人工确认闸（config `board.plan.auto_confirm` 缺省 false = 拆完
    // 等人确认；真机 live E2E 实证：requirement-dev 伞单拆解完成后预览
    // 悬挂 600s 等第二次确认、链路停摆）。判定锚 = 伞单所属项目类型
    // （requirement-dev → true），与 env/签名零耦合；项目读取失败 = 不
    // 强制（保守回落配置旗标，不误伤 project-dev 语义）。
    let reqdev_forced = issue
        .project_id
        .and_then(|pid| store.get_project(pid).ok())
        .is_some_and(|p| p.project_type == nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV);
    let auto_confirm = reqdev_forced
        || home
            .and_then(|h| {
                nemesis_config::load_config(&std::path::Path::new(h).join("config.json")).ok()
            })
            .map(|c| c.board.unwrap_or_default().plan.auto_confirm)
            .unwrap_or(false);
    // 人工确认模式才落缓存（auto_confirm 链随后直接消费，落了立刻摘 =
    // 白写；且不落才能保证派发窗口内 plan.list 永远无 ready 预览）。
    if !auto_confirm {
        let mut cache = PLAN_CACHE.lock();
        // BUG-20261209-039：同 issue 旧预览先摘——issue_plan 契约「新
        // plan_id 覆盖旧预览」此前未实现（只按 TTL 清扫），重复拆解后
        // plan.list find 恢复到最旧预览。
        cache.retain(|_, p| p.created_at.elapsed() <= PLAN_TTL && p.issue_id != issue.id);
        cache.insert(
            plan_id.to_string(),
            PlanPreview {
                issue_id: issue.id,
                subs: subs.clone(),
                downgrades: downgrades.clone(),
                scope_expansions: scope_expansions.clone(),
                created_at: std::time::Instant::now(),
            },
        );
    }
    tracing::info!(
        "[Board] planner done issue={} subs={count} ({}ms)",
        issue.id,
        started.elapsed().as_millis()
    );
    if let Some(hub) = hub {
        hub.publish(
            "board.plan_ready",
            serde_json::json!({
                "plan_id": plan_id,
                "issue_id": issue.id,
                "subs": subs.clone(),
                "scope_expansions": scope_expansions.clone(),
                "auto_confirm": auto_confirm,
            }),
        );
    }
    // board.plan.auto_confirm=true → 跳过人工确认闸直接发车。
    // 旗标每次拆解现读（config.json 热改即时生效）；读取失败 fail-closed
    // 回人工确认。
    // 观察窗口双修：
    // ① 预览不落缓存（上方 if）——派发窗口（逐子单 RPC 送达，实测可达
    //   分钟级）内 plan.list 无 ready 预览，前端确认面板无从渲染；此间
    //   人工走 WSAPI 点确认得到「plan_id 不存在或已被消费」诚实报错，而
    //   不是把同一套子单再物化一遍（重复建单）。旧形态「发车成功后移除」
    //   只保护窗口之后，保护不了窗口之中。
    // ② 阶段翻转为 dispatching——issue.list/plan.list 投影让前端横幅
    //   显示「发车中」而非「拆解中」（子单已可见、首个已在 worker 上跑，
    //   顶部还挂「拆解中」是误报）。
    // 观测面：拆解成功评论留痕（含 plan_id；措辞按发车模式分支——
    // 人工模式附 TTL 提示，自动发车臂随后另有发车评论，不重复诱导确认）。
    if let Err(ce) = store.add_comment(NewComment {
        issue_id: issue.id,
        author: Actor::system("board"),
        content: if auto_confirm {
            format!("🧩 planner 拆解完成：{plan_id}，{count} 个子单（自动发车模式）")
        } else {
            format!(
                "🧩 planner 拆解完成：{plan_id}，{count} 个子单，请在 {}s 内确认派发",
                PLAN_TTL.as_secs()
            )
        },
        parent_id: None,
        ctype: CommentType::System,
    }) {
        tracing::warn!(
            "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
            issue.id
        );
    }
    if !auto_confirm {
        // 拆解成功 = 此前失败停车残留的待决交接档案已过时（伞单不再
        // 等决策）——归档移除（archive/，WARN-only），防「待你决策」幽灵。
        nemesis_workflow_core::funnel::archive_handoff_best_effort(&issue.number);
        return Ok(serde_json::json!({
            "status": "planned",
            "plan_id": plan_id,
            "issue_id": issue.id,
            "subs": count,
            "note": "已生成拆解预览，等待人工确认发车（board.plan.auto_confirm 未开启）",
        }));
    }
    // 阶段翻转 planning→dispatching：confirm_plan 内部逐子单 RPC 送达可
    // 阻断数分钟，投影面（issue.list/plan.list）须立刻改挂「发车中」。
    if let Some(rp) = RUNNING_PLANS.lock().get_mut(plan_id) {
        rp.phase = "dispatching";
    }
    // ④-f 候选池与执行面按 core 接缝构造：候选 = 注册表并集 + 授予标签
    // 合并；backend = 注册表归属 → 探针兜底（生产注册表恒有集群 backend
    // 时与旧 resolve_remote_backend 逐字节等价）。cluster=None → 空池诚实
    // 停车（旧行为「集群未运行，无法派发」语义在 core 派发波内）。
    let candidates = cluster
        .as_ref()
        .map(|c| {
            nemesis_workflow_core::selector::merge_granted_tags(
                store,
                project_dispatch_candidates(c),
            )
        })
        .unwrap_or_default();
    let backend_of = |t: &str| nemesis_workflow_core::backend::owning_backend_for_remote(t);
    match confirm_plan(
        store,
        &candidates,
        &backend_of,
        &issue,
        subs,
        &actor,
        &downgrades,
    ) {
        Ok(mut out) => {
            if let Err(ce) = store.add_comment(NewComment {
                issue_id: issue.id,
                author: Actor::system("board"),
                content: format!(
                    "🤖 board.plan.auto_confirm 已开启，拆解自动发车：{} 子单已建，{} 已派",
                    out.get("created")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len())
                        .unwrap_or(0),
                    out.get("dispatched").and_then(|v| v.as_u64()).unwrap_or(0),
                ),
                parent_id: None,
                ctype: CommentType::System,
            }) {
                tracing::warn!(
                    "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                    issue.id
                );
            }
            // 决策审计：自动发车入决策流（失败只 warn，不炸发车结果）。
            if let Err(ae) = store.add_activity(
                issue.id,
                &Actor::system("board"),
                "auto_decide",
                Some(
                    &serde_json::json!({
                        "decision": "auto_confirm_dispatch",
                        "verdict": "plan",
                        "subs": count,
                    })
                    .to_string(),
                ),
            ) {
                tracing::warn!("[Board] auto_decide 活动落库失败 issue={}：{ae}", issue.id);
            }
            tracing::info!("[Board] auto_confirm 发车 issue={} subs={count}", issue.id);
            // 编排钩子⑥：拆解发车落库 → 流程推进（requirement-dev：完成步骤 4
            // 规格冻结、进入步骤 5 迭代实现）。panic 隔离，不影响发车结果。
            if let Some(pid) = issue.project_id {
                let _ = crate::board::orchestration::dispatch_hook(
                    "on_plan_dispatched",
                    issue.id,
                    || {
                        crate::board::orchestration::flow_for_project(store, pid)
                            .on_plan_dispatched(store, pid, count);
                    },
                );
            }
            // 拆解成功发车 = 此前失败停车残留的待决交接档案已过时——
            // 归档移除（与 planned 臂同款；防「待你决策」幽灵伞单）。
            nemesis_workflow_core::funnel::archive_handoff_best_effort(&issue.number);
            out["status"] = serde_json::json!("dispatched");
            out["plan_id"] = serde_json::json!(plan_id);
            out["subs"] = serde_json::json!(count);
            Ok(out)
        }
        Err(e) => {
            tracing::warn!(
                "[Board] auto_confirm 发车失败 issue={}：{e}（预览未保留，转人工补建/重拆）",
                issue.id
            );
            // 观测面：发车失败评论留痕（BUG-20261212-062：auto_confirm 臂
            // 预览不落 PLAN_CACHE，失败后缓存无预览可确认——兜底=人工核对
            // 已建子单后补建/重拆，不得指引不存在的确认入口）。
            let err_short: String = e.chars().take(200).collect();
            if let Err(ce) = store.add_comment(NewComment {
                issue_id: issue.id,
                author: Actor::system("board"),
                content: format!(
                    "⚠️ 拆解完成但自动发车失败：{err_short}（预览未保留：请人工核对已建子单后补建或重拆）"
                ),
                parent_id: None,
                ctype: CommentType::System,
            }) {
                tracing::warn!(
                    "[Board] 系统评论落库失败 issue={}：{ce}（流程照常，人工可见性受损）",
                    issue.id
                );
            }
            if let Some(hub) = hub {
                hub.publish(
                    "board.plan_failed",
                    serde_json::json!({
                        "plan_id": plan_id,
                        "issue_id": issue.id,
                        "error": format!("auto_confirm 发车失败：{e}"),
                    }),
                );
            }
            Err(format!(
                "拆解完成但自动发车失败：{e}（预览未保留，请人工核对已建子单后补建或重拆）"
            ))
        }
    }
}

// ---------------------------------------------------------------------------
// 标准确认触点（标准有效性闸批 3，无 PRD 流程）：持有计划 + 确认后续跑
// ---------------------------------------------------------------------------

/// 标准确认闸持有的完整计划（无 PRD 流程确认卡期间挂起）。卡片本身是
/// 窗口（与规格窗同档语义）；刻意不进 [`PLAN_CACHE`]——PLAN_TTL 600s
/// 远小于 criteria 触点超时窗（默认 12h），复用缓存会让超时前预览静默
/// 失效。entries 按 issue_id 键（同单重拆 replace-on-insert）；收口
/// （确认/砍扩展/否决）臂 pop。
#[derive(Debug, Clone)]
pub(crate) struct HeldPlan {
    pub plan_id: String,
    pub subs: Vec<nemesis_board::PlannedSubIssue>,
    pub downgrades: Vec<(usize, String)>,
}

pub(crate) static CRITERIA_HELD_PLANS: std::sync::LazyLock<
    parking_lot::Mutex<std::collections::HashMap<i64, HeldPlan>>,
> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::collections::HashMap::new()));

/// 标准确认续跑（无 PRD 流程三臂；由 board_review::criteria_gate 路由，
/// web touchpoints 收口漏斗经 S4 槽回调）。`action` = confirm /
/// timeout_default（payload 派生后仍落此词表）→ 按持有计划发车；
/// cut_expansions / veto_local → 注入方向修订 + 按用户原话范围重拆。
pub(crate) fn criteria_plan_resume(
    store: &Arc<BoardStore>,
    agent_loop: Option<Arc<AgentLoop>>,
    cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
    hub: Option<Arc<EventHub>>,
    home: Option<&std::path::Path>,
    issue_id: i64,
    action: &str,
    reason: &str,
) -> Result<(), String> {
    match action {
        "confirm" | "proceed_with_gaps" => {
            // 确认/超时默认（proceed_with_gaps）：摘持有计划按原样发车
            // （镜像 execute_plan_chain auto_confirm 臂——候选池/执行面
            // 现构，父单状态机由 confirm_plan 权威推进）。
            let held = CRITERIA_HELD_PLANS.lock().remove(&issue_id);
            let Some(held) = held else {
                // 进程重启 = 内存持有表丢失（诚实路径：人工重拆，不猜）。
                let msg = "📐 标准确认收到，但持有计划已丢失（进程重启）：请重新拆解（issue.plan）后确认发车";
                let _ = store.add_comment(NewComment {
                    issue_id,
                    author: Actor::system("board"),
                    content: msg.to_string(),
                    parent_id: None,
                    ctype: CommentType::System,
                });
                return Err("持有计划已丢失（标准确认卡跨进程重启无效），请重新拆解".to_string());
            };
            let issue = store.get_issue(issue_id)?;
            let candidates = cluster
                .as_ref()
                .map(|c| {
                    nemesis_workflow_core::selector::merge_granted_tags(
                        store,
                        project_dispatch_candidates(c),
                    )
                })
                .unwrap_or_default();
            let backend_of = |t: &str| nemesis_workflow_core::backend::owning_backend_for_remote(t);
            let subs = held.subs;
            let downgrades = held.downgrades;
            let count = subs.len();
            match confirm_plan(
                store,
                &candidates,
                &backend_of,
                &issue,
                subs,
                &Actor::system("board"),
                &downgrades,
            ) {
                Ok(mut out) => {
                    if let Err(ce) = store.add_comment(NewComment {
                        issue_id,
                        author: Actor::system("board"),
                        content: format!(
                            "📐 标准确认通过（缺口已留档照干）：{} 子单已建，{} 已派",
                            out.get("created")
                                .and_then(|v| v.as_array())
                                .map(|a| a.len())
                                .unwrap_or(0),
                            out.get("dispatched").and_then(|v| v.as_u64()).unwrap_or(0),
                        ),
                        parent_id: None,
                        ctype: CommentType::System,
                    }) {
                        tracing::warn!("[Board] 系统评论落库失败 issue={issue_id}：{ce}");
                    }
                    if let Err(ae) = store.add_activity(
                        issue_id,
                        &Actor::system("board"),
                        "auto_decide",
                        Some(
                            &serde_json::json!({
                                "decision": "criteria_confirm_dispatch",
                                "verdict": "plan",
                                "subs": count,
                            })
                            .to_string(),
                        ),
                    ) {
                        tracing::warn!("[Board] auto_decide 活动落库失败 issue={issue_id}：{ae}");
                    }
                    nemesis_workflow_core::funnel::archive_handoff_best_effort(&issue.number);
                    out["status"] = serde_json::json!("dispatched");
                    out["plan_id"] = serde_json::json!(held.plan_id);
                    out["subs"] = serde_json::json!(count);
                    tracing::info!("[Board] 标准确认发车 issue={issue_id} subs={count}");
                    // 编排钩子⑥：同 auto_confirm 臂（requirement-dev：完成
                    // 步骤 4 → 进入步骤 5）。panic 隔离，不影响发车结果。
                    if let Some(pid) = issue.project_id {
                        let _ = crate::board::orchestration::dispatch_hook(
                            "on_plan_dispatched",
                            issue_id,
                            || {
                                crate::board::orchestration::flow_for_project(store, pid)
                                    .on_plan_dispatched(store, pid, count);
                            },
                        );
                    }
                    Ok(())
                }
                Err(e) => {
                    let err_short: String = e.chars().take(200).collect();
                    let _ = store.add_comment(NewComment {
                        issue_id,
                        author: Actor::system("board"),
                        content: format!("⚠️ 标准确认通过但发车失败：{err_short}（子单若部分已建请人工核对后重试/重拆）"),
                        parent_id: None,
                        ctype: CommentType::System,
                    });
                    if let Some(hub) = hub {
                        hub.publish(
                            "board.plan_failed",
                            serde_json::json!({
                                "plan_id": held.plan_id,
                                "issue_id": issue_id,
                                "error": format!("标准确认发车失败：{e}"),
                            }),
                        );
                    }
                    Err(format!("标准确认发车失败：{e}"))
                }
            }
        }
        "cut_expansions" | "veto_local" => {
            // 砍扩展 / 否决：摘持有计划（废）→ 注入方向修订段 → 按用户
            // 原话范围重拆（S1 spawn 全新链；planner 的 scope_expansions
            // 申报面对注入后的原话纪律段如实收敛或再次申报——再申报再挂
            // 卡，人循环裁决，无自动放行）。
            let _dropped = CRITERIA_HELD_PLANS.lock().remove(&issue_id);
            let mut issue = store.get_issue(issue_id)?;
            let directive = match action {
                "cut_expansions" => format!(
                    "\n\n## 📐 标准确认修订（人工裁决）\n\n以下扩展**超出我的原话范围**，已裁决砍掉，实现时不得包含（再次申报将被再次确认）：\n\n{reason}\n\n请严格按上方原话范围拆解，不做任何未声明的扩展。"
                ),
                _ => format!(
                    "\n\n## 📐 标准确认修订（人工裁决）\n\n本人否决了当前拆解结果，原因：{reason}\n\n请严格按上方原话范围重新拆解，砍掉一切未声明的扩展与不可行判据。"
                ),
            };
            issue.description.push_str(&directive);
            if let Err(pe) = store.update_issue(
                issue.id,
                &nemesis_board::IssuePatch {
                    description: Some(issue.description.clone()),
                    ..Default::default()
                },
                &Actor::system("board"),
            ) {
                tracing::warn!("[Board] 标准确认修订段写回失败 issue={issue_id}：{pe}");
            }
            // 裁决评论已由 web 收口漏斗落（↩️/✂️ 形态），续跑侧不重复——
            // 这里只做方向注入 + 重拆。
            let agent_loop = agent_loop.ok_or_else(|| {
                "主 agent 未就绪，无法重新拆解（稍后在工作台重试或手动 issue.plan）".to_string()
            })?;
            let plan_id = format!("plan-{}-{}", issue.id, now_ms());
            let cfg = nemesis_workflow_core::plan_chain::plan_chain_cfg(home);
            let env = Arc::new(PlanChainEnv {
                store: store.clone(),
                cluster,
                agent_loop,
                issue,
                actor: Actor::system("board"),
                home: home.map(std::path::Path::to_path_buf),
                hub,
                estop: None,
            });
            spawn_plan_chain(env, plan_id, 1, cfg);
            Ok(())
        }
        other => Err(format!(
            "未知标准确认续跑动作 \"{other}\"（可选：confirm / proceed_with_gaps / cut_expansions / veto_local）"
        )),
    }
}

// ---------------------------------------------------------------------------
// autopilot auto_plan 发车
// ---------------------------------------------------------------------------

/// 内核：给刚建的 autopilot 单触发 plan 链（后台 spawn，不阻塞触发方）。
/// `auto_plan=None`（入口无运行时上下文）→ 返回 skipped 说明；槽空 →
/// WARN + 系统评论（moderator 未装配是可恢复状态——agent 重启间隙 cron
/// 恰好到点不该炸，下一轮规则触发自然恢复）。
/// `cluster`（④-g）：AutoPlanContext 已无 cluster 字段（web 侧统一编排
/// 不携带运行时对象），gateway S3 装配闭包从 autopilot_cluster_slot
/// 现场取值传入（late-fill：cluster_init 晚于装配也生效）。
pub fn fire_autopilot_plan_chain(
    store: &Arc<BoardStore>,
    issue_id: i64,
    actor: &Actor,
    auto_plan: Option<&nemesis_web::handlers::board::AutoPlanContext>,
    cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
    estop: Option<std::sync::Arc<nemesis_agent::estop::EstopState>>,
) -> serde_json::Value {
    let Some(ap_ctx) = auto_plan else {
        return serde_json::json!({
            "status": "skipped",
            "reason": "auto_plan=true 但本入口无 moderator/事件上下文（CLI 手跑），未触发拆解",
        });
    };
    let Some(agent_loop) = ap_ctx.moderator_slot.read().clone() else {
        tracing::warn!(
            "[Board] autopilot auto_plan issue={issue_id}：moderator loop 未就绪（agent 未装配完成），本轮跳过拆解",
        );
        if let Err(ce) = store.add_comment(NewComment {
            issue_id,
            author: Actor::system("board"),
            content: "🤖 autopilot auto_plan 已开启，但 moderator agent 未就绪，本轮未自动拆解（下轮触发自动恢复）".to_string(),
            parent_id: None,
            ctype: CommentType::System,
        }) {
            tracing::warn!("[Board] 系统评论落库失败：{ce}（流程照常，人工可见性受损）");
        }
        return serde_json::json!({
            "status": "skipped",
            "reason": "moderator loop 未就绪",
        });
    };
    let plan_id = format!("plan-{}", uuid::Uuid::new_v4());
    let issue_for_chain = match store.get_issue(issue_id) {
        Ok(i) => i,
        Err(e) => {
            tracing::warn!("[Board] autopilot auto_plan issue={issue_id}：读取失败 {e}");
            return serde_json::json!({ "status": "failed", "reason": e });
        }
    };
    let env = Arc::new(PlanChainEnv {
        store: store.clone(),
        cluster, // 匹配器选节点靠它；None=派发诚实降级
        agent_loop,
        issue: issue_for_chain,
        actor: actor.clone(),
        home: Some(ap_ctx.home.clone()),
        hub: ap_ctx.hub.clone(),
        estop,
    });
    let cfg = plan_chain_cfg(env.home.as_deref());
    spawn_plan_chain(env, plan_id.clone(), 1, cfg);
    serde_json::json!({ "status": "planning", "plan_id": plan_id })
}

#[cfg(test)]
mod tests;
