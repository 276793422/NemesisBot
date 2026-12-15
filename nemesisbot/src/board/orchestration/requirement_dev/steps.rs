//! 需求开发（`requirement-dev`）八步进度单一写入点。
//!
//! 职责与不变量：
//! 1. 本流程内全部 `project.phase` 写入收口于此——`draft` / `package` /
//!    `integration_verify` / `mod` 不再散落直调 `store.set_project_phase`。
//! 2. 写库态（`phase`）在先，步骤留痕在后；留痕 best-effort，失败只打
//!    `warn!` 不阻塞主链。
//! 3. 步骤留痕载体 = **步骤单**（拍板：每一步都是一个 issue）：每条
//!    时间线事件经 [`crate::board::orchestration::requirement_dev::
//!    step_issues::sync_step_issue`] 同步到对应步骤单（转移 + 步骤行
//!    评论）；伞单不再收八步堆评论。读侧
//!    `collect_step_records` 聚合伞单 ∪ 步骤单
//!    双源，兼容历史项目。
//! 4. 档案时间线事件一律挂伞单编号（`Some(&umbrella.number)`），保证
//!    任务档案 `dossier::render_timeline` 原样收录（不挂单号的事件会被跳过）。
//! 5. 幂等重入：目标 phase 与当前 phase 一致时直接跳过留痕，避免重启
//!    `recover` 重跑同一节点时刷出重复步骤评论/事件（步骤单同步自身
//!    亦幂等：目标状态已满足时跳过转移与评论）。

use std::path::Path;
use std::sync::Arc;

use nemesis_board::models::{IssueStatus, Project, ProjectPhase, ProjectStatus};
use nemesis_board::project_steps::{StepAction, format_step_timeline_summary};
use nemesis_board::{Actor, BoardStore};
use tracing::warn;

use super::draft::ensure_umbrella_issue;
use super::step_issues;

/// 终态项目守卫：人工收口（`completed`）或归档（`archived`）后，`recover`
/// 各臂一律不再接手续跑（堵住「人工中途收口后重启被当在途重新出包/补建验证单」）。
pub(crate) fn is_terminal_project_status(status: &str) -> bool {
    status == ProjectStatus::Completed.as_str() || status == ProjectStatus::Archived.as_str()
}

/// 步骤留痕：同步步骤单（转移 + 步骤行评论）+ 项目档案 `timeline.jsonl`
/// 步骤事件（均 best-effort）。伞单只作时间线锚（不再收步骤评论）。
fn emit_trace(
    store: &Arc<BoardStore>,
    project: &Project,
    timeline_entries: &[(u8, StepAction, &str)],
) {
    for (step_no, action, detail) in timeline_entries {
        step_issues::sync_step_issue(store, project.id, *step_no, *action, detail);
    }

    let system = Actor::system("board");
    let umbrella = match ensure_umbrella_issue(store, project, &system) {
        Ok(u) => Some(u),
        Err(e) => {
            warn!(
                "[ReqDev] 步骤留痕保障项目 {} 伞单失败（时间线退化为匿名）：{e}",
                project.id
            );
            None
        }
    };

    let umbrella_num = umbrella.as_ref().map(|u| u.number.as_str());
    if let Some(dir) = project
        .directory
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let root = Path::new(dir);
        if root.exists() {
            for (step_no, action, detail) in timeline_entries {
                let summary = format_step_timeline_summary(*step_no, *action, detail);
                if let Err(e) = nemesis_board::archive::append_timeline(
                    root,
                    "step",
                    umbrella_num,
                    "system:board",
                    &summary,
                ) {
                    warn!(
                        "[ReqDev] 项目 {} 写档案步骤时间线失败（step={step_no}）：{e}",
                        project.id
                    );
                }
            }
        }
    }
}

fn write_phase(store: &Arc<BoardStore>, project_id: i64, phase: ProjectPhase) {
    if let Err(e) = store.set_project_phase(project_id, phase) {
        warn!(
            "[ReqDev] 项目 {project_id} 推进 phase={} 失败（不阻塞）：{e}",
            phase.as_str()
        );
    }
}

/// 步骤 1（需求识别，瞬时）完成 → 进入步骤 2（方案设计+方案确认，起草中）。
///
/// 区分两种入口：
/// - 初创（当前 phase 为 `Identifying` 或空）：落步骤 1 完成 + 步骤 2 进入；
/// - 驳回重起草（当前 phase 为 `PendingConfirm`）：仍在步骤 2 内，只把
///   `phase` 置回 `Drafting` 并在档案时间线记录步骤 2 重起草，不重复记步骤 1；
/// - 重入（当前已是 `Drafting`）：幂等跳过。
pub(crate) fn complete_step1_and_enter_step2(
    store: &Arc<BoardStore>,
    project_id: i64,
    enter_note: &str,
) {
    let Ok(project) = store.get_project(project_id) else {
        return;
    };
    let cur = ProjectPhase::parse(&project.phase);
    match cur {
        Some(ProjectPhase::Drafting) => {}
        Some(ProjectPhase::PendingConfirm) => {
            write_phase(store, project_id, ProjectPhase::Drafting);
            emit_trace(store, &project, &[(2, StepAction::Enter, enter_note)]);
        }
        _ => {
            write_phase(store, project_id, ProjectPhase::Drafting);
            let step1_note =
                "创建项目时指定类型 requirement-dev，识别为需求开发（瞬时环节：进入即完成）";
            emit_trace(
                store,
                &project,
                &[
                    (1, StepAction::Enter, "创建项目时指定类型 requirement-dev"),
                    (1, StepAction::Complete, step1_note),
                    (2, StepAction::Enter, enter_note),
                ],
            );
        }
    }
}

/// 步骤 2 内部子态切换：`Drafting` → `PendingConfirm`（方案起草完成，挂起人工确认卡）。
/// 不改变步骤号（仍在步骤 2/8），只写 `phase` 与档案时间线事件（步骤行
/// 评论落到步骤 2 载体单 = 方案起草单）。
pub(crate) fn mark_step2_pending_confirm(store: &Arc<BoardStore>, project_id: i64, note: &str) {
    let Ok(project) = store.get_project(project_id) else {
        return;
    };
    // 步骤单状态收敛在前（幂等）：恢复补挂路径可能错过交付时的
    // [`mark_step2_reviewing`]，此处兜底把步骤 2 单推到 in_review
    // （待人工裁决态）。phase 幂等早退不跳过状态收敛。
    mark_step2_reviewing(store, project_id);
    if ProjectPhase::parse(&project.phase) == Some(ProjectPhase::PendingConfirm) {
        return;
    }
    write_phase(store, project_id, ProjectPhase::PendingConfirm);
    emit_trace(store, &project, &[(2, StepAction::Enter, note)]);
}

/// 步骤 2 单 → `in_review`（评审中：起草子单已交付，机器初评进行中 /
/// 通过后 = 待人工裁决）。子 agent 交付即完成的拍板下，评审语义由委托方
/// 步骤单承载——列表页「评审中 + 等你评审」高亮的数据源。幂等：已是
/// `in_review` 不重复转移；步骤单缺席（建单时序缺口）静默跳过。
pub(crate) fn mark_step2_reviewing(store: &Arc<BoardStore>, project_id: i64) {
    let Ok(Some(s2)) = step_issues::find_step_issue(store, project_id, 2) else {
        return;
    };
    if s2.status == IssueStatus::InReview {
        return;
    }
    let system = Actor::system("board");
    // 状态机没有 Backlog/Todo → InReview 直达转移：恢复补挂路径的步骤单
    // 可能还在 backlog（交付时序缺口），先按 Enter 语义推到 in_progress。
    if matches!(
        s2.status,
        IssueStatus::Backlog | IssueStatus::Todo | IssueStatus::Blocked
    ) && let Err(e) = store.transition_issue(s2.id, IssueStatus::InProgress, &system)
    {
        warn!(
            "[ReqDev] 步骤单 {}（{}）转 in_progress 失败：{e}",
            s2.number, s2.status
        );
        return;
    }
    if let Err(e) = store.transition_issue(s2.id, IssueStatus::InReview, &system) {
        warn!(
            "[ReqDev] 步骤单 {}（{}）转 in_review 失败：{e}",
            s2.number, s2.status
        );
    }
}

/// 步骤 2 单回炉 → `in_progress`（工作中）：机器初评 FAIL 预算内自动重做 /
/// 人工驳回返工时，评审态解除、回到起草中。幂等：非 `in_review` 跳过。
pub(crate) fn reopen_step2_to_drafting(store: &Arc<BoardStore>, project_id: i64) {
    let Ok(Some(s2)) = step_issues::find_step_issue(store, project_id, 2) else {
        return;
    };
    if s2.status != IssueStatus::InReview {
        return;
    }
    let system = Actor::system("board");
    if let Err(e) = store.transition_issue(s2.id, IssueStatus::InProgress, &system) {
        warn!(
            "[ReqDev] 步骤单 {}（{}）回炉转 in_progress 失败：{e}",
            s2.number, s2.status
        );
    }
}

/// 方案人工确认：步骤 2 完成 → 步骤 3（验收设计，瞬时，落 `AcceptanceDesigning`）
/// 完成 → 进入步骤 4（规格冻结，`Planning`）。
pub(crate) fn confirm_step2_pass_step3_enter_step4(
    store: &Arc<BoardStore>,
    project_id: i64,
    ac_note: &str,
    step4_note: &str,
) {
    let Ok(project) = store.get_project(project_id) else {
        return;
    };
    // 真实走过步骤 3 载体，再推进到步骤 4。
    write_phase(store, project_id, ProjectPhase::AcceptanceDesigning);
    write_phase(store, project_id, ProjectPhase::Planning);

    let step2_done = "方案已人工确认";
    let step3_done = format!("{ac_note}（瞬时环节：进入即完成）");
    emit_trace(
        store,
        &project,
        &[
            (2, StepAction::Complete, step2_done),
            (3, StepAction::Enter, "随方案确认冻结验收标准"),
            (3, StepAction::Complete, &step3_done),
            (4, StepAction::Enter, step4_note),
        ],
    );
}

/// 重启恢复臂：项目在步骤 3（`AcceptanceDesigning`）被重启打断时补完成步骤 3
/// 并推进到步骤 4（`Planning`）。
pub(crate) fn recover_step3_to_step4(
    store: &Arc<BoardStore>,
    project_id: i64,
    ac_note: &str,
    step4_note: &str,
) {
    let Ok(project) = store.get_project(project_id) else {
        return;
    };
    if ProjectPhase::parse(&project.phase) != Some(ProjectPhase::AcceptanceDesigning) {
        return;
    }
    write_phase(store, project_id, ProjectPhase::Planning);
    let step3_done = format!("{ac_note}（瞬时环节：重启恢复完成）");
    emit_trace(
        store,
        &project,
        &[
            (3, StepAction::Complete, &step3_done),
            (4, StepAction::Enter, step4_note),
        ],
    );
}

/// 步骤 4（规格冻结）完成 → 进入步骤 5（迭代实现，`Implementing`）。
///
/// 仅在当前 `phase == Planning` 时生效：既避免后续阶段重拆/加单覆盖 phase，
/// 也确保 `on_plan_dispatched` 与 `recover` 幂等重入。
pub(crate) fn complete_step4_enter_step5(
    store: &Arc<BoardStore>,
    project_id: i64,
    step4_note: &str,
) {
    let Ok(project) = store.get_project(project_id) else {
        return;
    };
    if ProjectPhase::parse(&project.phase) != Some(ProjectPhase::Planning) {
        return;
    }
    write_phase(store, project_id, ProjectPhase::Implementing);
    let step5_enter = "开发子单派发执行";
    emit_trace(
        store,
        &project,
        &[
            (4, StepAction::Complete, step4_note),
            (5, StepAction::Enter, step5_enter),
        ],
    );
    // 步骤 4 单索引：拆解子单清单（点开步骤单即可看到拆了哪些活）。
    step_issues::write_subissue_index(store, project_id, 4, "拆解子单清单");
}

/// 步骤 5（迭代实现）完成 → 进入步骤 6（验证构建，`Packaging`）。
///
/// 若已在 `Packaging`（重启恢复重跑出包）则幂等跳过留痕。
pub(crate) fn complete_step5_enter_step6(
    store: &Arc<BoardStore>,
    project_id: i64,
    step6_note: &str,
) {
    let Ok(project) = store.get_project(project_id) else {
        return;
    };
    if ProjectPhase::parse(&project.phase) == Some(ProjectPhase::Packaging) {
        return;
    }
    write_phase(store, project_id, ProjectPhase::Packaging);
    let step5_done = "开发子单全部收口";
    emit_trace(
        store,
        &project,
        &[
            (5, StepAction::Complete, step5_done),
            (6, StepAction::Enter, step6_note),
        ],
    );
    // 步骤 5 单索引：收口终态清单（容器单语义——子单归属不动，索引在此）。
    step_issues::write_subissue_index(store, project_id, 5, "收口终态索引");
}

/// 步骤 6（验证构建）完成 → 进入步骤 7（集成验证，`Integrating`）。
///
/// 返回 `true` 表示确实发生了步骤迁移（刚进入步骤 7）；返回 `false` 表示
/// 原先已在 `Integrating`（如重启恢复补建验证单），幂等跳过重复步骤留痕。
pub(crate) fn complete_step6_enter_step7(
    store: &Arc<BoardStore>,
    project_id: i64,
    step6_note: &str,
    step7_note: &str,
) -> bool {
    let Ok(project) = store.get_project(project_id) else {
        return false;
    };
    if ProjectPhase::parse(&project.phase) == Some(ProjectPhase::Integrating) {
        return false;
    }
    write_phase(store, project_id, ProjectPhase::Integrating);
    emit_trace(
        store,
        &project,
        &[
            (6, StepAction::Complete, step6_note),
            (7, StepAction::Enter, step7_note),
        ],
    );
    true
}

/// 步骤 6 或 步骤 7 未通过 → 回流至步骤 5（迭代实现，`Implementing`）。
/// 只写 `phase` + 步骤单回流留痕——伞单评论由调用方的 🔧 修复单评论 /
/// 🛑 停车评论承载（内容更丰富），此处不重复发评论。
pub(crate) fn retreat_to_step5(
    store: &Arc<BoardStore>,
    project_id: i64,
    from_step: u8,
    timeline_note: &str,
) {
    let Ok(project) = store.get_project(project_id) else {
        return;
    };
    write_phase(store, project_id, ProjectPhase::Implementing);
    emit_trace(
        store,
        &project,
        &[(from_step, StepAction::Back, timeline_note)],
    );
}

/// 步骤 7（集成验证）完成 → 进入步骤 8（验收交付+报告回写，`Delivering`）。
pub(crate) fn complete_step7_enter_step8(
    store: &Arc<BoardStore>,
    project_id: i64,
    step7_note: &str,
    step8_note: &str,
) {
    let Ok(project) = store.get_project(project_id) else {
        return;
    };
    if ProjectPhase::parse(&project.phase) == Some(ProjectPhase::Delivering) {
        return;
    }
    write_phase(store, project_id, ProjectPhase::Delivering);
    emit_trace(
        store,
        &project,
        &[
            (7, StepAction::Complete, step7_note),
            (8, StepAction::Enter, step8_note),
        ],
    );
}

/// 步骤 8（验收交付+报告回写）完成 → 置 `Completed`（流程完结标记，非第九步）。
pub(crate) fn complete_step8_finish(store: &Arc<BoardStore>, project_id: i64) {
    let Ok(project) = store.get_project(project_id) else {
        return;
    };
    if ProjectPhase::parse(&project.phase) == Some(ProjectPhase::Completed) {
        return;
    }
    write_phase(store, project_id, ProjectPhase::Completed);
    let done_note = "项目收口评审 PASS，状态 completed（八步全部走完）";
    emit_trace(store, &project, &[(8, StepAction::Complete, done_note)]);
}

/// 步骤 8 人工验收打回「重新处理」→ phase 退回步骤 6（验证构建，`Packaging`）。
/// 只写 `phase` + 步骤单回流留痕——伞单/步骤单评论由调用方承载（含人工打回
/// 意见全文）；出包与集成验证的重跑由调用方触发（`run_package_then_verify`）。
pub(crate) fn retreat_to_step6_repackage(store: &Arc<BoardStore>, project_id: i64, note: &str) {
    let Ok(project) = store.get_project(project_id) else {
        return;
    };
    write_phase(store, project_id, ProjectPhase::Packaging);
    emit_trace(store, &project, &[(8, StepAction::Back, note)]);
}
