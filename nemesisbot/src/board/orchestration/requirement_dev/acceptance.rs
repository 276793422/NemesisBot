//! 步骤 8 双层验收（requirement-dev 批 3）：本地 LLM 自动验收 PASS 后，
//! 流程经挂点⑧（`on_project_auto_pass` 返回 true）接管——引擎不直接收口，
//! 项目停在当前状态，在步骤 8 载体单挂 `DeliveryAccept` 强人工验收卡，
//! 由人做完整验收（拍板：自动验收 PASS 之后才由人做完整人工验收）：
//!
//! - ✅ `accept`：人工验收通过 → 关闭步骤 8 单 + 项目 completed + 挂点⑦
//!   完结留痕 + 伞单自动完成 + summary/dossier/report 三件套（引擎默认
//!   收口后件由本臂兑现，单一出口）；
//! - 🔁 `rework_dev`（重新开发）：人工打回意见下发 → 建 `req_fix` 修复单
//!   并自动派发（**绕过 `MAX_FIX_ROUNDS`**——人工打回不限次，拍板「直到
//!   通过」），phase 退 Implementing；修完经 ③ 收口触发器自然回流
//!   6→7→8 再自动验收，通过后再挂新卡等人工复验；
//! - 🔧 `rework_process`（重新处理）：phase 退 Packaging 重跑出包+集成
//!   验证（后台线程，同步即返），走完再入收口评审；
//! - ✖ `cancel`：放弃项目（→ archived）。
//!
//! 强人工闸（与 PlanConfirm 同款）：`deadline_ms = 0` 永不超时自动默认、
//! 拒绝静音、sweep 纵深防御双保险。recover：Delivering 项目验收窗内缺
//! Pending 卡（重启丢卡/挂卡失败）补挂——规则 2「派生必登记」的兑现。

use std::collections::BTreeMap;

use nemesis_board::challenge::REQ_STEP_ORIGIN_TYPE;
use nemesis_board::models::{
    CommentType, IssueFilter, IssueStatus, NewComment, NewIssue, ProjectPatch, TouchpointKind,
    TouchpointStatus,
};
use nemesis_board::{Actor, Issue, Project, REQ_FIX_ORIGIN_TYPE};
use nemesis_workflow_core::dispatch::dispatch_subissue_auto_core;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

use crate::board::review::BoardReviewDeps;

use super::step_issues::find_step_issue;
use super::steps;
use super::{draft, run_package_then_verify};

/// 人工验收卡 payload 结构（写入 `touchpoint.payload` JSON，前端
/// `DeliveryAcceptWorkbench.vue` 与回流处理共用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DeliveryAcceptPayload {
    pub project_id: i64,
    pub project_name: String,
    /// 自动验收 PASS 原因（评审 reasons 渲染文本，透出给人工复查）。
    pub auto_review_note: String,
    /// 冻结验收标准（步骤 2 确认时冻结；人工完整验收的权威基准）。
    pub acceptance_criteria: String,
    /// 方案文件相对路径（人工复查入口）。
    pub plan_doc_path: String,
    /// 恢复补挂注记（重启丢卡补挂时非空）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// 步骤 8 载体单：优先步骤 8 步骤单，缺席回落保障伞单（卡不能丢——
/// 强人工闸宁挂伞单也不静默丢失；伞单挂卡时 accept/rework 臂对伞单
/// 的状态操作按 origin 判定守卫跳过）。
fn delivery_carrier_issue(store: &nemesis_board::BoardStore, project_id: i64) -> Option<Issue> {
    match find_step_issue(store, project_id, 8) {
        Ok(Some(issue)) => Some(issue),
        Ok(None) => {
            let project = store.get_project(project_id).ok()?;
            let system = Actor::system("board");
            draft::ensure_umbrella_issue(store, &project, &system).ok()
        }
        Err(e) => {
            warn!("[ReqDev] 项目 {project_id} 查步骤 8 单失败：{e}");
            None
        }
    }
}

// ---------------------------------------------------------------------------
// 挂点⑧：自动验收 PASS 接管（挂卡 + 幂等 + recover 补挂）
// ---------------------------------------------------------------------------

/// 挂点⑧ 实现：挂 `DeliveryAccept` 强人工验收卡到步骤 8 载体单。
/// 返回 true = 接管（引擎不收口）；false = 不接管（载体单缺席且伞单也
/// 建不出来等装配级失败——引擎默认直收兜底，WARN 已留痕）。
pub(crate) fn enter_delivery_accept(
    deps: &BoardReviewDeps,
    project_id: i64,
    pass_note: &str,
) -> bool {
    enter_delivery_accept_inner(deps, project_id, pass_note, None)
}

/// 内核（warning 非空 = 恢复补挂注记，透出到验收卡顶部供人工知悉原文结论
/// 需回查审计/评论历史）。
fn enter_delivery_accept_inner(
    deps: &BoardReviewDeps,
    project_id: i64,
    pass_note: &str,
    warning: Option<&str>,
) -> bool {
    let store = &deps.store;
    let Ok(project) = store.get_project(project_id) else {
        warn!("[ReqDev] 挂点⑧ 查项目 {project_id} 失败，不接管（引擎默认直收）");
        return false;
    };
    if project.status == "completed" || project.status == "archived" {
        // 评审窗口内人工已收口/归档：无需人工验收环节，不接管。
        return false;
    }
    let Some(carrier) = delivery_carrier_issue(store, project_id) else {
        warn!("[ReqDev] 项目 {project_id} 步骤 8 载体单缺席且伞单失败，不接管（引擎默认直收）");
        return false;
    };

    // 幂等：载体单已有 Pending DeliveryAccept 不重挂（评审重触发 / recover
    // 重入同卡复用），但照常返回 true 维持接管态。
    let existing = store
        .list_touchpoints_by_issue(carrier.id)
        .unwrap_or_default();
    let has_pending = existing.iter().any(|tp| {
        tp.kind == TouchpointKind::DeliveryAccept && tp.status == TouchpointStatus::Pending
    });
    if has_pending {
        return true;
    }

    // 载体单停 in_review 承载验收卡（步骤单 Enter 语义在 in_progress；
    // 与起草单同款「评审中列内置顶徽标的载体」）。
    if carrier.status == IssueStatus::InProgress
        && let Err(e) =
            store.transition_issue(carrier.id, IssueStatus::InReview, &Actor::system("board"))
    {
        warn!(
            "[ReqDev] 步骤 8 单 {} 转 in_review 失败（{e}），验收卡照常挂载",
            carrier.number
        );
    }

    let payload = DeliveryAcceptPayload {
        project_id: project.id,
        project_name: project.name.clone(),
        auto_review_note: pass_note.trim().to_string(),
        acceptance_criteria: project.acceptance_criteria.trim().to_string(),
        plan_doc_path: draft::PLAN_DOC_REL_PATH.to_string(),
        warning: warning.map(str::to_string),
    };
    let payload_json = match serde_json::to_string(&payload) {
        Ok(v) => v,
        Err(e) => {
            warn!("[ReqDev] 项目 {project_id} 序列化 DeliveryAccept payload 失败：{e}");
            return false;
        }
    };
    match nemesis_web::handlers::board::touchpoints::create_touchpoint_card(
        store,
        &Actor::system("board"),
        carrier.id,
        Some(project.id),
        TouchpointKind::DeliveryAccept,
        &payload_json,
        0,
    ) {
        Ok(_) => {
            info!(
                "[ReqDev] 项目 {}「{}」自动验收 PASS，已挂人工完整验收卡（双层验收，carrier={}）",
                project.id, project.name, carrier.number
            );
            true
        }
        Err(e) => {
            // 挂卡失败 = 人工验收环节缺席，诚实降级为引擎默认直收（WARN
            // 留痕 + recover 周期对账可补挂）。
            warn!("[ReqDev] 项目 {project_id} 挂人工验收卡失败，不接管（引擎默认直收）：{e}");
            false
        }
    }
}

/// recover 补挂：Delivering 项目（验收窗内）缺 Pending 卡时补挂——重启
/// 丢卡 / 挂卡瞬时失败的周期对账出口。幂等：有 Pending 卡跳过。
pub(crate) fn recover_delivery_accept(deps: &BoardReviewDeps) {
    let projects = match deps.store.list_projects() {
        Ok(v) => v,
        Err(e) => {
            warn!("[ReqDev] recover 查项目列表失败，验收卡补挂跳过：{e}");
            return;
        }
    };
    for p in projects {
        if p.phase != nemesis_board::models::ProjectPhase::Delivering.as_str() {
            continue;
        }
        if p.status != "active" && p.status != "in_progress" {
            continue;
        }
        let carrier = match delivery_carrier_issue(&deps.store, p.id) {
            Some(c) => c,
            None => {
                warn!("[ReqDev] 项目 {} recover 验收载体单缺席，跳过补挂", p.id);
                continue;
            }
        };
        let has_pending = deps
            .store
            .list_touchpoints_by_issue(carrier.id)
            .unwrap_or_default()
            .iter()
            .any(|tp| {
                tp.kind == TouchpointKind::DeliveryAccept && tp.status == TouchpointStatus::Pending
            });
        if has_pending {
            continue;
        }
        warn!(
            "[ReqDev] 项目 {} Delivering 缺人工验收卡（重启丢卡/挂卡失败），补挂",
            p.id
        );
        enter_delivery_accept_inner(
            deps,
            p.id,
            "（恢复补挂）自动验收已 PASS；原始结论见项目审计与评论历史。",
            Some(
                "（恢复补挂）本次验收卡由恢复对账补挂，原始自动验收结论请回查项目审计与评论历史。",
            ),
        );
    }
}

// ---------------------------------------------------------------------------
// 收口漏斗（接缝 S6 → on_touchpoint_resolved DeliveryAccept 臂）
// ---------------------------------------------------------------------------

/// 人工验收卡收口处理（S6 → `on_touchpoint_resolved`）。
pub(crate) fn handle_delivery_accept_resolved(
    deps: &BoardReviewDeps,
    project_id: i64,
    issue_id: i64,
    _touchpoint_id: i64,
    action: &str,
    human_input: &str,
) {
    let store = &deps.store;
    let system = Actor::system("board");
    let Ok(project) = store.get_project(project_id) else {
        warn!("[ReqDev] on_touchpoint_resolved(DeliveryAccept) 查项目 {project_id} 失败，忽略");
        return;
    };

    let input_val: serde_json::Value =
        serde_json::from_str(human_input).unwrap_or_else(|_| serde_json::json!({}));
    let reason = input_val
        .get("reason")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string();

    match action {
        "confirm" => accept_and_close(deps, &project, issue_id),
        "rework_dev" => rework_dev(deps, &project, issue_id, &reason),
        "rework_process" => rework_process(deps, &project, issue_id, &reason),
        "cancel" => {
            // 放弃项目（与方案确认放弃同款归档语义；承载单已由通用
            // respond_cancel 落 Cancelled + on_issue_settled 联动）。
            if let Err(e) = store.update_project(
                project.id,
                &ProjectPatch {
                    status: Some("archived".to_string()),
                    ..Default::default()
                },
            ) {
                warn!("[ReqDev] 人工验收放弃归档项目 {project_id} 失败：{e}");
            }
            let _ = store.add_comment(NewComment {
                issue_id,
                author: system,
                content: "🚫 人工验收放弃，项目已归档（→ archived）".to_string(),
                parent_id: None,
                ctype: CommentType::System,
            });
            info!("[ReqDev] 项目 {project_id} 人工验收放弃，项目归档");
        }
        other => {
            warn!("[ReqDev] 忽略未识别的 DeliveryAccept 收口动作 `{other}` (project={project_id})");
        }
    }
}

/// ✅ accept 臂：人工验收通过 → 引擎默认收口后件的流程侧兑现（单一出口）：
/// 关步骤 8 单 → 项目 completed（两跳）→ 挂点⑦完结留痕 → 伞单自动完成 →
/// summary/dossier/report 三件套。与 parent_project.rs PASS 直收臂同序，
/// 保证两条收口路后件一致。
fn accept_and_close(deps: &BoardReviewDeps, project: &Project, carrier_issue_id: i64) {
    let store = &deps.store;
    let system = Actor::system("board");
    if project.phase == nemesis_board::models::ProjectPhase::Completed.as_str() {
        info!(
            "[ReqDev] 项目 {} 已 completed，忽略重复验收通过",
            project.id
        );
        return;
    }

    // 1. 关闭步骤 8 载体单（伞单挂卡时 origin 守卫跳过，伞单由下方收口臂处理）。
    if let Ok(carrier) = store.get_issue(carrier_issue_id)
        && carrier
            .origin
            .as_ref()
            .is_some_and(|o| o.origin_type == REQ_STEP_ORIGIN_TYPE)
        && carrier.status == IssueStatus::InReview
        && let Err(e) = store.transition_issue(carrier_issue_id, IssueStatus::Done, &system)
    {
        warn!(
            "[ReqDev] 验收通过后关闭步骤 8 单 {} 失败：{e}",
            carrier.number
        );
    }

    // 2. 项目 completed（与引擎直收臂同款两跳：active → in_progress → completed；
    //    中转失败不阻塞下一跳，人工同刻挪过状态时由下一跳按真实状态裁决）。
    let fresh_status = store
        .get_project(project.id)
        .map(|p| p.status)
        .unwrap_or_else(|_| project.status.clone());
    if fresh_status == "completed" || fresh_status == "archived" {
        info!(
            "[ReqDev] 项目 {} 验收窗口内已是 `{fresh_status}`，跳过状态转移",
            project.id
        );
    } else {
        if fresh_status == "active"
            && let Err(e) = store.update_project(
                project.id,
                &ProjectPatch {
                    status: Some("in_progress".to_string()),
                    ..Default::default()
                },
            )
        {
            warn!(
                "[ReqDev] 项目 {} 人工验收 in_progress 中转失败（不阻塞）：{e}",
                project.id
            );
        }
        if let Err(e) = store.update_project(
            project.id,
            &ProjectPatch {
                status: Some("completed".to_string()),
                ..Default::default()
            },
        ) {
            warn!(
                "[ReqDev] 项目 {} 人工验收 completed 落定失败（项目保持 {fresh_status}，请人工核查）：{e}",
                project.id
            );
        }
    }

    // 3. 挂点⑦：完结留痕（phase=completed + 步骤 8 完成时间线）。
    let _ = crate::board::orchestration::dispatch_hook("on_project_pass", project.id, || {
        crate::board::orchestration::flow_for_project(store, project.id)
            .on_project_pass(store, project.id);
    });

    // 4. 伞单自动完成（引擎直收臂同款：非 Done → Done + 容器单语义评论）。
    if let Ok(umbrella) = draft::ensure_umbrella_issue(store, project, &system)
        && umbrella.status != IssueStatus::Done
        && let Err(e) = store.transition_issue(umbrella.id, IssueStatus::Done, &system)
    {
        warn!(
            "[ReqDev] 项目 {} 伞单自动完成失败（请人工收口）：{e}",
            project.id
        );
    }

    // 5. 收口三件套（引擎直收臂同源）：总结 / 任务档案 / 汇报包。
    crate::board::review::spawn_project_summary(deps.clone(), project.id);
    crate::board::review::spawn_project_dossier(deps.clone(), project.id);
    crate::board::review::spawn_project_report(deps.clone(), project.id);

    let _ = store.add_comment(NewComment {
        issue_id: carrier_issue_id,
        author: system,
        content: "✅ 人工完整验收通过：项目收口完成（步骤 8 交付 + 报告回写已触发）".to_string(),
        parent_id: None,
        ctype: CommentType::System,
    });
    info!(
        "[ReqDev] 项目 {} 人工验收通过，收口完成（双层验收闭环）",
        project.id
    );
}

/// 🔁 rework_dev 臂：人工打回重新开发（回步骤 5）——建 `req_fix` 修复单
/// 自动派发，**绕过 `MAX_FIX_ROUNDS`**（人工打回不限次，拍板「直到通过」；
/// 机器回流预算只约束机器自发回流，不约束人的意志）。修完经 ③ 收口触发
/// 器自然回流 6→7→8 再自动验收，通过后重挂人工验收卡。
fn rework_dev(deps: &BoardReviewDeps, project: &Project, carrier_issue_id: i64, reason: &str) {
    let store = &deps.store;
    let system = Actor::system("board");
    if reason.is_empty() {
        warn!(
            "[ReqDev] 项目 {} rework_dev 缺打回意见（touchpoint 层已拦，防御臂忽略）",
            project.id
        );
        return;
    }

    let feedback = format!(
        "请逐条修正以下人工验收打回意见，完成修复后交付（修改文件清单 + 验证命令 + 退出码）：\n{reason}"
    );

    // phase 退步骤 5 + 步骤 8 回流留痕（phase 写入单一入口 steps）。
    steps::retreat_to_step5(
        store,
        project.id,
        8,
        "人工验收打回：重新开发（人工主导，不限次数）",
    );

    // 步骤 8 单从 in_review 拉回 in_progress（评审载体语义解除，等下一轮
    // Enter 重新置为活跃——in_review→in_progress 状态机合法边）。
    if let Ok(carrier) = store.get_issue(carrier_issue_id)
        && carrier.status == IssueStatus::InReview
        && let Err(e) = store.transition_issue(carrier_issue_id, IssueStatus::InProgress, &system)
    {
        warn!(
            "[ReqDev] 步骤 8 单 {} 退回 in_progress 失败：{e}",
            carrier.number
        );
    }

    // 建修复单（镜像 package::spawn_dev_fix_issue 形态，绕预算封顶）。
    // 修复单是步骤 5（迭代实现）的工单：parent 挂步骤 5 固定步骤单（拍板：
    // 步骤单创建子 issue 干活），缺席回落伞单。
    let Ok(umbrella) = draft::ensure_umbrella_issue(store, project, &system) else {
        warn!(
            "[ReqDev] 项目 {} 保障伞单失败，人工打回修复单未建（意见已留痕步骤单）",
            project.id
        );
        return;
    };
    let fix_parent = super::step_issues::find_step_issue(store, project.id, 5)
        .ok()
        .flatten()
        .map(|s5| s5.id)
        .unwrap_or(umbrella.id);
    let round = store
        .list_issues(&IssueFilter {
            project_id: Some(project.id),
            ..Default::default()
        })
        .map(|issues| {
            issues
                .iter()
                .filter(|i| {
                    i.origin
                        .as_ref()
                        .is_some_and(|o| o.origin_type == REQ_FIX_ORIGIN_TYPE)
                })
                .count()
        })
        .unwrap_or(0)
        + 1;

    let mut meta = BTreeMap::new();
    meta.insert("source_stage".to_string(), "人工验收打回".to_string());
    meta.insert("round".to_string(), round.to_string());

    let fix_issue = match store.create_issue(NewIssue {
        title: format!("人工验收打回·重新开发（第 {round} 轮）：{}", project.name),
        description: format!(
            "## 来源\n\n来自需求开发流程步骤 8/8 人工完整验收打回（第 {round} 轮，人工主导不限次数）。\n\n\
             ## 人工打回意见（必须逐条处理）\n\n{reason}\n\n\
             ## 修复与交付要求\n\n\
             1. 在项目目录定位根因并完成修复；\n\
             2. 本地复现并验证打回意见涉及的场景全部通过；\n\
             3. 交付时给出修改文件清单、执行的验证命令及完整退出码与关键输出。"
        ),
        priority: nemesis_board::models::priority::HIGH,
        creator: system.clone(),
        project_id: Some(project.id),
        parent_issue_id: Some(fix_parent),
        required_profession: Some("dev".to_string()),
        acceptance_criteria: Some(feedback.clone()),
        origin: Some(nemesis_board::models::TaskOrigin {
            origin_type: REQ_FIX_ORIGIN_TYPE.to_string(),
            origin_id: format!("project:{}:fix:human:{round}", project.id),
            origin_meta: meta,
        }),
        ..Default::default()
    }) {
        Ok(v) => v,
        Err(e) => {
            warn!("[ReqDev] 项目 {} 建人工打回修复单失败：{e}", project.id);
            return;
        }
    };

    let _ = store.add_comment(NewComment {
        issue_id: fix_parent,
        author: system.clone(),
        content: format!(
            "🔁 人工验收打回——重新开发（不限次数）：已退回步骤 5/8（迭代实现）并创建修复单 {}（第 {round} 轮，职能 dev，挂本单）。\n> {reason}",
            fix_issue.number
        ),
        parent_id: None,
        ctype: CommentType::System,
    });

    // 自动派发（与 spawn_dev_fix_issue 同一通道；无节点 = 等补派，诚实 WARN）。
    match dispatch_subissue_auto_core(
        nemesis_web::handlers::board::live_board_config().as_ref(),
        store,
        &nemesis_web::handlers::board::matcher_candidates(store, &deps.cluster),
        &|t: &str| {
            nemesis_web::handlers::board::resolve_remote_backend(t, Some(&deps.cluster), store)
        },
        &nemesis_web::handlers::experts::live_experts_roster(),
        fix_issue.id,
        &system,
        true,
    ) {
        Ok(Some(res)) => info!(
            "[ReqDev] 项目 {} 人工打回修复单 {} 已自动派发 → {}",
            project.id,
            fix_issue.number,
            res.get("target").and_then(|v| v.as_str()).unwrap_or("?")
        ),
        Ok(None) => warn!(
            "[ReqDev] 项目 {} 人工打回修复单 {} 暂未匹配到 dev 节点，等待后续补派",
            project.id, fix_issue.number
        ),
        Err(e) => warn!(
            "[ReqDev] 项目 {} 人工打回修复单 {} 自动派发返回错误：{e}",
            project.id, fix_issue.number
        ),
    }
}

/// 🔧 rework_process 臂：人工打回重新处理（重跑出包 + 集成验证）——phase
/// 退 Packaging，`run_package_then_verify` 后台线程重跑 6→7（同步即返，
/// 出包可能分钟级；在途态由 `recover_packaging` 承接重启），走完再入收口
/// 评审，通过后重挂人工验收卡。
fn rework_process(deps: &BoardReviewDeps, project: &Project, carrier_issue_id: i64, reason: &str) {
    let store = &deps.store;
    let system = Actor::system("board");
    if reason.is_empty() {
        warn!(
            "[ReqDev] 项目 {} rework_process 缺打回原因（touchpoint 层已拦，防御臂忽略）",
            project.id
        );
        return;
    }

    steps::retreat_to_step6_repackage(
        store,
        project.id,
        "人工验收打回：重新处理（重跑出包与集成验证）",
    );

    // 步骤 8 单拉回 in_progress（同 rework_dev 臂）。
    if let Ok(carrier) = store.get_issue(carrier_issue_id)
        && carrier.status == IssueStatus::InReview
        && let Err(e) = store.transition_issue(carrier_issue_id, IssueStatus::InProgress, &system)
    {
        warn!(
            "[ReqDev] 步骤 8 单 {} 退回 in_progress 失败：{e}",
            carrier.number
        );
    }

    let _ = store.add_comment(NewComment {
        issue_id: carrier_issue_id,
        author: system,
        content: format!(
            "🔧 人工验收打回——重新处理：退回步骤 6/8 重跑出包与集成验证（后台执行），完成后重新自动验收。\n> {reason}"
        ),
        parent_id: None,
        ctype: CommentType::System,
    });

    // 后台重跑（同步即返纪律；出包命令分钟级，不在触点收口路径上阻塞）。
    let deps2 = deps.clone();
    let pid = project.id;
    // BUG-20261221-023：调用点捕获运行时句柄，线程体先 enter（与
    // mod.rs::run_package_then_verify_detached 同款）。
    let rt = tokio::runtime::Handle::try_current().ok();
    std::thread::spawn(move || {
        super::run_in_captured_runtime(rt.as_ref(), || run_package_then_verify(&deps2, pid));
    });
    info!(
        "[ReqDev] 项目 {} 人工验收打回重新处理，已后台重跑出包+集成验证",
        project.id
    );
}

#[cfg(test)]
#[path = "acceptance_tests.rs"]
mod acceptance_tests;
