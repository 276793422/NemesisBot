//! 恢复统一入口（批 3）守卫链行为钉死：estop 停车（含 Issue 臂清账）→
//! 目标态闸（非 in_review / 项目已收口让位）→ 发车 / 查无。

use super::*;
use nemesis_board::{Actor, IssueStatus, NewIssue};

/// 极简夹具：内存外 SQLite（temp 目录）+ 空 Cluster（评审 spawn 内部
/// loop 槽 None = 诚实跳过，不跑 LLM——本组断言只关心守卫链 outcome）。
fn resume_deps(tag: &str) -> BoardReviewDeps {
    use nemesis_cluster::cluster::Cluster;
    use nemesis_cluster::types::ClusterConfig;

    let dir = std::env::temp_dir().join(format!(
        "nemesis-board-review-resume-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store =
        Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    store.ensure_default_channels().unwrap();
    let cluster = Arc::new(Cluster::new(ClusterConfig {
        node_id: "node-a".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: String::new(),
    }));
    BoardReviewDeps {
        store,
        workspace: dir.clone(),
        home: dir,
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
        identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(cluster.clone())),
        cluster,
        estop: Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: Arc::new(std::sync::Mutex::new(Vec::new())),
        selfcheck: SelfcheckRegistry::new(),
        playtest: crate::board::review::PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    }
}

/// 造一张 in_review 单（backlog → in_progress → in_review 状态机两跳）。
fn issue_in_review(deps: &BoardReviewDeps, title: &str) -> nemesis_board::Issue {
    let reviewer = Actor::agent("node-a");
    let issue = deps
        .store
        .create_issue(NewIssue {
            title: title.to_string(),
            description: String::new(),
            priority: 2,
            creator: reviewer.clone(),
            ..Default::default()
        })
        .unwrap();
    deps.store
        .transition_issue(issue.id, IssueStatus::InProgress, &reviewer)
        .unwrap();
    deps.store
        .transition_issue(issue.id, IssueStatus::InReview, &reviewer)
        .unwrap();
    issue
}

#[tokio::test]
async fn resume_issue_launches_when_in_review() {
    let deps = resume_deps("issue-launched");
    let issue = issue_in_review(&deps, "恢复发车");

    let outcome = request_resume(&deps, ResumeRequest::Issue { issue_id: issue.id });
    assert_eq!(outcome, ResumeOutcome::Launched, "in_review 单必须发车");
    assert!(
        deps.estop_parked.lock().unwrap().is_empty(),
        "非 estop 场景不得入停车场"
    );
}

#[tokio::test]
async fn resume_issue_estop_parks_and_clears_fail_streak() {
    let deps = resume_deps("issue-estop");
    let issue = issue_in_review(&deps, "estop 停车清账");

    // 预置账本：两笔同签名失败（未达阈值，仅证明有账可清）+ 瞬态计数
    // 残留（批4-2 漏斗修复的真实不一致面：estop 停车此前只清熔断账，
    // release 复评后残留计数顶格下一轮瞬态重试预算）。
    let mut ledger = nemesis_board::fail_streak::FailStreakLedger::load(&deps.workspace);
    assert_eq!(
        ledger.record_and_check(issue.id, "fail|gap-a"),
        nemesis_board::fail_streak::StreakOutcome::Continue(1)
    );
    assert_eq!(
        ledger.record_and_check(issue.id, "fail|gap-a"),
        nemesis_board::fail_streak::StreakOutcome::Continue(2)
    );
    let tkey = nemesis_board::transient_retry::transient_key_for(&deps.home, issue.id);
    assert_eq!(
        nemesis_board::transient_retry::transient_retry_bump(&tkey),
        1
    );

    deps.estop.trigger();
    let outcome = request_resume(&deps, ResumeRequest::Issue { issue_id: issue.id });
    assert_eq!(outcome, ResumeOutcome::EstopParked);
    assert_eq!(
        deps.estop_parked.lock().unwrap().clone(),
        vec![(ParkedKind::Issue, issue.id)],
        "停车必须带 Issue 维度供 release watcher 路由"
    );
    // 检查点①语义对齐：停车清账——release 复评时旧失败计数作废。
    // 批4-2 清账漏斗三件套齐清：熔断账 + 瞬态计数（告警去重集无断言面，
    // 漏斗单测在 nemesis-board 覆盖）。
    let mut ledger = nemesis_board::fail_streak::FailStreakLedger::load(&deps.workspace);
    assert_eq!(
        ledger.record_and_check(issue.id, "fail|gap-a"),
        nemesis_board::fail_streak::StreakOutcome::Continue(1),
        "estop 停车必须清 fail_streaks 账（重记账从 1 起）"
    );
    assert_eq!(
        nemesis_board::transient_retry::transient_retry_count_for_tests(&tkey),
        None,
        "estop 停车必须清瞬态重试计数（漏斗三件套齐清）"
    );
}

#[tokio::test]
async fn resume_issue_yields_when_not_in_review() {
    let deps = resume_deps("issue-yield");
    // 默认新建单 = backlog（非 in_review）→ 让位（人工接管/状态已变）。
    let issue = deps
        .store
        .create_issue(NewIssue {
            title: "状态让位".to_string(),
            description: String::new(),
            priority: 2,
            creator: Actor::agent("node-a"),
            ..Default::default()
        })
        .unwrap();
    assert_ne!(issue.status, IssueStatus::InReview);

    let outcome = request_resume(&deps, ResumeRequest::Issue { issue_id: issue.id });
    assert_eq!(outcome, ResumeOutcome::StatusYielded);
}

#[tokio::test]
async fn resume_issue_missing_on_unknown_id() {
    let deps = resume_deps("issue-missing");
    let outcome = request_resume(&deps, ResumeRequest::Issue { issue_id: 999_999 });
    assert_eq!(outcome, ResumeOutcome::Missing);
}

// ---------------------------------------------------------------------------
// BUG-20270101-021 回归锁：requirement-dev 起草单「交付即完成」——机器
// 初评中途被 estop 停车时单据已提前转 done，in_review 闸让位 = 停车条目
// 被 release watcher 排干后无人接手（replay 只扫 in_review、flow.recover
// 仅启动期），项目停在 pending_confirm 且无确认卡直至重启。补初评重入臂：
// done + req_draft + 项目仍在 pending_confirm → 重入交付处理器（outcome=
// Launched，异步落 PlanConfirm 卡）；人工闸已动仍让位。
// ---------------------------------------------------------------------------

/// 造一张 done 的 req_draft 起草单（backlog → in_progress → in_review →
/// done，镜像生产交付链的合法转移序列）。
fn draft_done_with_origin(deps: &BoardReviewDeps, pid: i64) -> nemesis_board::Issue {
    use nemesis_board::models::TaskOrigin;
    let system = Actor::system("board");
    let issue = deps
        .store
        .create_issue(NewIssue {
            title: "方案起草子单".to_string(),
            description: String::new(),
            priority: 2,
            creator: system.clone(),
            project_id: Some(pid),
            origin: Some(TaskOrigin {
                origin_type: nemesis_board::REQ_DRAFT_ORIGIN_TYPE.to_string(),
                origin_id: format!("project:{pid}:round:1"),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();
    for st in [
        IssueStatus::InProgress,
        IssueStatus::InReview,
        IssueStatus::Done,
    ] {
        deps.store.transition_issue(issue.id, st, &system).unwrap();
    }
    deps.store.get_issue(issue.id).unwrap()
}

/// 结构化交付正文（parse_draft_plan_doc 可解析的 JSON 围栏形态）。
fn structured_delivery() -> String {
    "方案设计起草完成。\n\n```json\n{\n  \"summary\": \"单模块方案\",\n  \"goals\": [\"目标A\"],\n  \"architecture\": \"纯脚本\",\n  \"modules\": [\"M1\"],\n  \"acceptance_criteria\": [\"AC1\"],\n  \"package_script\": null,\n  \"risks\": []\n}\n```"
        .to_string()
}

#[tokio::test]
async fn resume_done_draft_reenters_delivery_handler_when_pending_confirm() {
    let deps = resume_deps("draft-redraft");
    // requirement-dev 项目创建即 pending_confirm（store 初始状态分派）。
    let pid = deps
        .store
        .create_project(
            "初评停车恢复",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap()
        .id;
    let draft = draft_done_with_origin(&deps, pid);
    assert_eq!(draft.status, IssueStatus::Done);
    deps.store
        .add_comment(nemesis_board::models::NewComment {
            issue_id: draft.id,
            author: Actor::agent("arch-worker"),
            content: structured_delivery(),
            parent_id: None,
            ctype: nemesis_board::models::CommentType::Comment,
        })
        .unwrap();

    let outcome = request_resume(&deps, ResumeRequest::Issue { issue_id: draft.id });
    assert_eq!(
        outcome,
        ResumeOutcome::Launched,
        "done 起草单 + 项目 pending_confirm 必须重入交付处理器，不得让位死锁"
    );

    // 异步重入落卡：评审通道缺席 → 初评诚实降级 → PlanConfirm 卡挂载体
    //（无步骤单夹具 = 落起草单自身）。
    let mut card = false;
    for _ in 0..100 {
        if let Ok(tps) = deps.store.list_touchpoints_by_issue(draft.id)
            && tps.iter().any(|tp| {
                tp.kind == nemesis_board::models::TouchpointKind::PlanConfirm
                    && tp.status == nemesis_board::models::TouchpointStatus::Pending
            })
        {
            card = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        card,
        "重入必须补挂 PlanConfirm 确认卡（初评故障诚实降级臂）"
    );
}

#[tokio::test]
async fn resume_done_draft_still_yields_when_human_gate_moved() {
    let deps = resume_deps("draft-yield");
    let pid = deps
        .store
        .create_project(
            "初评停车让位",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap()
        .id;
    let draft = draft_done_with_origin(&deps, pid);
    // 人工闸已动：pending_confirm → active（合法转移）→ 恢复意图作废。
    deps.store
        .update_project(
            pid,
            &nemesis_board::ProjectPatch {
                status: Some("active".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

    let outcome = request_resume(&deps, ResumeRequest::Issue { issue_id: draft.id });
    assert_eq!(outcome, ResumeOutcome::StatusYielded, "人工闸已动必须让位");
}

#[tokio::test]
async fn resume_parent_parks_with_parent_kind_then_launches_after_release() {
    let deps = resume_deps("parent-estop-release");
    let parent = issue_in_review(&deps, "父单停车恢复");

    deps.estop.trigger();
    let outcome = request_resume(
        &deps,
        ResumeRequest::Parent {
            parent_id: parent.id,
        },
    );
    assert_eq!(outcome, ResumeOutcome::EstopParked);
    assert_eq!(
        deps.estop_parked.lock().unwrap().clone(),
        vec![(ParkedKind::Parent, parent.id)],
        "父单停车必须带 Parent 维度（BUG-6 跨维度去重键）"
    );

    // release 后同一入口直通发车（watcher 语义等价：estop 臂直通）。
    deps.estop.release();
    let outcome = request_resume(
        &deps,
        ResumeRequest::Parent {
            parent_id: parent.id,
        },
    );
    assert_eq!(outcome, ResumeOutcome::Launched);
}

#[tokio::test]
async fn resume_project_parks_then_yields_when_completed() {
    let deps = resume_deps("project-estop-completed");
    let pid = deps
        .store
        .create_project(
            "恢复项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;

    deps.estop.trigger();
    let outcome = request_resume(&deps, ResumeRequest::Project { project_id: pid });
    assert_eq!(outcome, ResumeOutcome::EstopParked);
    assert_eq!(
        deps.estop_parked.lock().unwrap().clone(),
        vec![(ParkedKind::Project, pid)],
        "项目停车必须带 Project 维度"
    );

    // 已收口项目：恢复意图作废（StatusYielded）。项目状态机两跳
    //（active → in_progress → completed，project_state.rs 转移表）。
    deps.estop.release();
    deps.store
        .update_project(
            pid,
            &nemesis_board::ProjectPatch {
                status: Some("in_progress".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    deps.store
        .update_project(
            pid,
            &nemesis_board::ProjectPatch {
                status: Some("completed".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    let outcome = request_resume(&deps, ResumeRequest::Project { project_id: pid });
    assert_eq!(outcome, ResumeOutcome::StatusYielded);
}

// ---------------------------------------------------------------------------
// BUG 2026-12-06 回归锁：恢复受理即归档停车档案（needs_user 徽标随恢复
// 发车熄灭）。重放 sweep（恢复路径⑥）漏接归档 =「✋ 待你决策」假信号
// 残留（真机实证：瞬态评审失败停车 → sweep 重放 PASS → 档案留在根目录，
// 看板徽标照亮）；根修 = 七路恢复统一入口单点接线（resume.rs
// archive_resume_handoffs，发车前清档）。三臂各自钉死：档案离开
// handoffs/ 根 + archive/ 落归档件 + 活跃档案扫描不再投影该单。
// ---------------------------------------------------------------------------

/// 最小停车档案 spec（retry_exhausted 形态，与生产 park_with_handoff
/// 走同一存储入口 write_handoff_with_intent）。
fn park_spec(hint: &str) -> nemesis_board::handoff::HandoffSpec {
    nemesis_board::handoff::HandoffSpec {
        stop_kind: "retry_exhausted",
        suggested_action: "retry",
        hint: hint.to_string(),
        resume_entry: "review.retrigger".to_string(),
        environment: serde_json::json!({}),
        attempted: vec![],
    }
}

#[tokio::test]
async fn resume_launch_archives_parked_handoff() {
    let deps = resume_deps("archive-issue");
    let issue = issue_in_review(&deps, "停车后恢复归档");
    nemesis_board::handoff::write_handoff_with_intent(
        &deps.workspace,
        &issue.number,
        issue.id,
        &park_spec("评审失败停车"),
        vec![],
        None,
    )
    .unwrap();
    let scan = nemesis_workflow_core::funnel::scan_live_handoffs_in(&deps.workspace);
    assert!(
        scan.contains_key(&issue.number),
        "前置：停车档案必须活在根目录"
    );

    let outcome = request_resume(&deps, ResumeRequest::Issue { issue_id: issue.id });
    assert_eq!(outcome, ResumeOutcome::Launched);
    let scan = nemesis_workflow_core::funnel::scan_live_handoffs_in(&deps.workspace);
    assert!(
        !scan.contains_key(&issue.number),
        "恢复发车必须清「在等人」投影（needs_user 徽标熄灭）"
    );
    assert!(
        !deps
            .workspace
            .join("board/handoffs")
            .join(format!("{}.json", issue.number))
            .exists(),
        "handoffs/ 根必须无残留档案"
    );
    let archive = deps.workspace.join("board/handoffs/archive");
    let archived: Vec<String> = std::fs::read_dir(&archive)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    assert!(
        archived.iter().any(|f| f.starts_with(&issue.number)),
        "archive/ 必须落归档件，实际 {archived:?}"
    );
}

#[tokio::test]
async fn resume_parent_launch_archives_parked_handoff() {
    let deps = resume_deps("archive-parent");
    let parent = issue_in_review(&deps, "父单收口停车后恢复归档");
    nemesis_board::handoff::write_handoff_with_intent(
        &deps.workspace,
        &parent.number,
        parent.id,
        &park_spec("父单收口评审失败停车"),
        vec![],
        None,
    )
    .unwrap();

    let outcome = request_resume(
        &deps,
        ResumeRequest::Parent {
            parent_id: parent.id,
        },
    );
    assert_eq!(outcome, ResumeOutcome::Launched);
    let scan = nemesis_workflow_core::funnel::scan_live_handoffs_in(&deps.workspace);
    assert!(
        !scan.contains_key(&parent.number),
        "父单恢复发车必须清「在等人」投影"
    );
    assert!(
        !deps
            .workspace
            .join("board/handoffs")
            .join(format!("{}.json", parent.number))
            .exists(),
        "handoffs/ 根必须无残留档案"
    );
}

#[tokio::test]
async fn resume_project_launch_archives_top_parent_handoffs() {
    let deps = resume_deps("archive-project");
    let pid = deps
        .store
        .create_project(
            "恢复归档项目",
            "",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap()
        .id;
    // 项目停车档案逐顶层父单落档（project_unresolved 生产形态）——
    // 清档必须两张一起收（resume_project_review 的顶层收集逻辑）。
    let reviewer = Actor::agent("node-a");
    let mut numbers = Vec::new();
    for title in ["父单甲", "父单乙"] {
        let issue = deps
            .store
            .create_issue(NewIssue {
                title: title.to_string(),
                description: String::new(),
                priority: 2,
                creator: reviewer.clone(),
                project_id: Some(pid),
                ..Default::default()
            })
            .unwrap();
        nemesis_board::handoff::write_handoff_with_intent(
            &deps.workspace,
            &issue.number,
            issue.id,
            &park_spec("项目收口未定案停车"),
            vec![],
            None,
        )
        .unwrap();
        numbers.push(issue.number.clone());
    }

    let outcome = request_resume(&deps, ResumeRequest::Project { project_id: pid });
    assert_eq!(outcome, ResumeOutcome::Launched);
    let scan = nemesis_workflow_core::funnel::scan_live_handoffs_in(&deps.workspace);
    for n in &numbers {
        assert!(
            !scan.contains_key(n),
            "{n} 的项目停车档案必须随恢复发车归档"
        );
    }
    let archive = deps.workspace.join("board/handoffs/archive");
    assert_eq!(
        std::fs::read_dir(&archive).unwrap().count(),
        2,
        "archive/ 必须收齐两张顶层父单归档件"
    );
}
