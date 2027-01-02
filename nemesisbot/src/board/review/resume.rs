// ---------------------------------------------------------------------------
// 恢复统一入口（统一异常处置工作流批 3）：七条恢复路径收敛到
// [`request_resume`] 单一守卫链（estop 停车 → 目标态闸 → 发车），消灭各
// 路径各自 spawn 前的复制粘贴守卫。真相源：
// docs/REPORT/2026-12-05_看板统一异常处置工作流重构计划.md 批 3。
//
// **接线表（七调用方 × 现状）**：
// | 恢复路径               | 接线点                                       | 走本入口 |
// |------------------------|----------------------------------------------|----------|
// | ① review.retrigger     | post_agent.rs 两个 retrigger hook            | ✅       |
// | ② board.resume         | web plan.rs（人工直接入口）                  | estop Loud 闸 |
// | ③ estop-release watcher| parent_project.rs spawn_estop_resume_watcher | ✅       |
// | ④ 端点恢复探针（U-B）  | board_unavailable.rs resume_interruptions    | ✅（review/project 臂） |
// | ⑤ sweep 回流           | cluster_init.rs sweep_dispatch_timeouts 消费点| ✅      |
// | ⑥ 评审重放（启动/补扫）| parent_project.rs replay_stuck_reviews       | ✅       |
// | ⑦ 补救唤醒 / 挑战闸重开| remediation.rs / mod.rs 评审漏斗内           | 漏斗内天然覆盖（见下注） |
//
// **漏斗内两协议不走本入口的理由**（避免为形式统一改出行为回归）：
// - ⑥ 补救唤醒（resume_source_after_remediation）：源单「Blocked→Todo」
//   后走 dispatch_issue_core/dispatch_subissue_auto_core 发派发——estop
//   存活链已闭环（dispatch 五闸 estop 臂 + 停车场 sweep EST-02 短路 +
//   Todo 留池 release 后自然接力），强接本入口反而丢恢复（estop 中
//   Blocked 闸串行是正确时序，不是缺口）。
// - ⑦ 挑战闸重开（gate_ledger.clear_gate）：发生在评审漏斗内部、estop
//   检查点① 之后——estop 冻结时根本走不到该行，天然被守卫链覆盖。
// ---------------------------------------------------------------------------

use super::*;

/// 恢复请求：哪个维度的评审要恢复（子单式/修订单/父单分流由
/// review_issue 漏斗内既有分流逻辑承担，入口不重复判）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResumeRequest {
    /// 单据评审（含修订单/父单自动分流）。
    Issue { issue_id: i64 },
    /// 父单收口评审。
    Parent { parent_id: i64 },
    /// 项目收口评审。
    Project { project_id: i64 },
}

/// 恢复结果（调用方按需消费；重放只在 `Launched` 计数，其余路径忽略）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResumeOutcome {
    /// 守卫链全过，已发车。
    Launched,
    /// estop 冻结中 → 已入停车场（release watcher 接力；Issue 臂同款
    /// 停车清账——急停是世界被外力改变，release 复评时旧失败计数作废）。
    EstopParked,
    /// 目标态已变（非 in_review / 项目已收口）→ 让位：当前态已定案或
    /// 人工接管，恢复意图作废（探针侧据此归档中断档案）。
    StatusYielded,
    /// 目标查无（已删除/坏 id）。
    Missing,
}

/// 恢复统一入口：守卫链单实现（estop 停车 → 目标态闸 → 发车）。
/// 七条恢复路径的 spawn 前守卫全部走这里，漏斗内守卫保留作纵深防御。
pub(crate) fn request_resume(deps: &BoardReviewDeps, req: ResumeRequest) -> ResumeOutcome {
    match req {
        ResumeRequest::Issue { issue_id } => resume_issue_review(deps, issue_id),
        ResumeRequest::Parent { parent_id } => resume_parent_review(deps, parent_id),
        ResumeRequest::Project { project_id } => resume_project_review(deps, project_id),
    }
}

/// 恢复受理清档（BUG 2026-12-06「停车档案评审恢复成功后不归档」根修，
/// 回归锁 `resume_launch_archives_parked_handoff` 族）：恢复类动作发车
/// 即归档停车档案（handoff.rs「恢复类动作成功后调用」约定）。不等重放
/// 成功——中途再失败会重新停车落新档案，语义自洽；档案缺席 = 静默
/// no-op（多数恢复本就无停车档案）；失败只 WARN 不阻断发车（
/// funnel::archive_handoff_best_effort_in 单一真相源）。七路恢复统一
/// 入口单点接线：① retrigger / ③ estop-release / ④ 探针 / ⑤ sweep
/// 回流 / ⑥ 重放 sweep 全部经此覆盖；② board.resume 在 plan.rs 侧
/// 已归档，此处幂等重复无害。**发车前清档**（非发车后）：spawn 是
/// fire-and-forget，重放评审若瞬时失败会重新落档——先清后发消灭
/// 「新档案被误归档」的时序窗口。
fn archive_resume_handoffs(workspace: &std::path::Path, numbers: &[&str]) {
    for n in numbers {
        nemesis_workflow_core::funnel::archive_handoff_best_effort_in(workspace, n);
    }
}

/// 单据评审恢复：estop 停车（+清账，对齐 review_issue 检查点①语义）→
/// in_review 目标态闸 → 发车（漏斗内自动走修订单/父单分流）。
fn resume_issue_review(deps: &BoardReviewDeps, issue_id: i64) -> ResumeOutcome {
    // 检查点顺序对齐 review_issue 入口：estop 先于读库（不读配置不跑
    // LLM），停车 + 清账与漏斗检查点①同款——批4-2 清账漏斗三件套齐清
    // （熔断账 + 瞬态计数 + 告警去重集；此前只清熔断账，release 复评后
    // 残留瞬态计数会顶格下一轮瞬态重试预算——散布手清漏清伴生账本的
    // 真实不一致，漏斗根除）。
    if estop_fuse_engaged(deps, issue_id, ParkedKind::Issue) {
        let mut fail_streaks = nemesis_board::fail_streak::FailStreakLedger::load(&deps.workspace);
        clear_issue_ledgers(&mut fail_streaks, &deps.home, issue_id);
        return ResumeOutcome::EstopParked;
    }
    let Ok(issue) = deps.store.get_issue(issue_id) else {
        return ResumeOutcome::Missing;
    };
    if issue.status != IssueStatus::InReview {
        // BUG-20270101-021：requirement-dev 起草单「交付即完成」——机器初评
        // 中途被 estop 停车时单据已提前转 done，此闸让位 = 停车条目被
        // release watcher 排干后无人接手（replay 只扫 in_review、flow.recover
        // 仅启动期），项目停在 pending_confirm 且无确认卡直至重启。补初评
        // 重入臂：done + req_draft 来源 + 项目仍在 pending_confirm（人工闸
        // 未动）→ 重入交付处理器补跑初评挂卡（解析/落盘/done/挂卡全幂等）。
        #[cfg(feature = "requirement-dev")]
        if issue.status == IssueStatus::Done
            && issue
                .origin
                .as_ref()
                .is_some_and(|o| o.origin_type == nemesis_board::REQ_DRAFT_ORIGIN_TYPE)
            && let Some(project_id) = issue.project_id
            && let Ok(project) = deps.store.get_project(project_id)
            && project.status == nemesis_board::models::ProjectStatus::PendingConfirm.as_str()
        {
            info!(
                "[BoardReview] resume：起草单 {}（done + 项目 pending_confirm）重入交付处理器补跑初评挂卡",
                issue.number
            );
            archive_resume_handoffs(&deps.workspace, &[&issue.number]);
            let deps2 = deps.clone();
            let draft = issue.clone();
            tokio::spawn(async move {
                // BUG-20270102-015：失败必须可见——清档已在 spawn 前完成，吞 Err = 恢复静默降级（重启/人工兜底）无痕，兄弟重启恢复臂同款 warn 纪律。
                if let Err(e) =
                    crate::board::orchestration::requirement_dev::draft::on_draft_delivered(
                        &deps2, &draft,
                    )
                    .await
                {
                    warn!(
                        "[BoardReview] resume：起草单 {} 补跑交付处理失败（恢复降级至重启恢复/人工 retrigger）：{e}",
                        draft.number
                    );
                }
            });
            return ResumeOutcome::Launched;
        }
        info!(
            "[BoardReview] resume：issue {issue_id} 状态已是 {}（非 in_review），让位不重评",
            issue.status
        );
        return ResumeOutcome::StatusYielded;
    }
    archive_resume_handoffs(&deps.workspace, &[&issue.number]);
    spawn_board_review(deps.clone(), issue_id);
    ResumeOutcome::Launched
}

/// 父单收口评审恢复：estop 停车 → in_review 目标态闸 → 发车。
/// （父单无 fail_streaks 账——重派预算记在叶子单名下，停车无需清。）
fn resume_parent_review(deps: &BoardReviewDeps, parent_id: i64) -> ResumeOutcome {
    if estop_fuse_engaged(deps, parent_id, ParkedKind::Parent) {
        return ResumeOutcome::EstopParked;
    }
    let Ok(issue) = deps.store.get_issue(parent_id) else {
        return ResumeOutcome::Missing;
    };
    if issue.status != IssueStatus::InReview {
        info!(
            "[BoardReview] resume：父单 {parent_id} 状态已是 {}（非 in_review），让位不重评",
            issue.status
        );
        return ResumeOutcome::StatusYielded;
    }
    archive_resume_handoffs(&deps.workspace, &[&issue.number]);
    spawn_parent_review(deps.clone(), parent_id);
    ResumeOutcome::Launched
}

/// 项目收口评审恢复：estop 停车 → 非 completed|archived 资格闸 → 发车。
fn resume_project_review(deps: &BoardReviewDeps, project_id: i64) -> ResumeOutcome {
    if estop_fuse_engaged(deps, project_id, ParkedKind::Project) {
        return ResumeOutcome::EstopParked;
    }
    let Ok(project) = deps.store.get_project(project_id) else {
        return ResumeOutcome::Missing;
    };
    if matches!(project.status.as_str(), "completed" | "archived") {
        info!(
            "[BoardReview] resume：项目 {project_id} 已 {}，恢复意图作废",
            project.status
        );
        return ResumeOutcome::StatusYielded;
    }
    // 项目停车档案（project_unresolved）逐顶层父单落档（缺口落在哪个
    // 父单，档案落在哪个父单）——清档 = 全顶层父单档案一并归档。
    let top_numbers: Vec<String> = deps
        .store
        .list_issues(&nemesis_board::models::IssueFilter {
            project_id: Some(project_id),
            ..Default::default()
        })
        .map(|issues| {
            issues
                .iter()
                .filter(|i| i.parent_issue_id.is_none())
                .map(|i| i.number.clone())
                .collect()
        })
        .unwrap_or_default();
    let number_refs: Vec<&str> = top_numbers.iter().map(|s| s.as_str()).collect();
    archive_resume_handoffs(&deps.workspace, &number_refs);
    spawn_project_review(deps.clone(), project_id);
    ResumeOutcome::Launched
}

#[cfg(test)]
mod tests;
