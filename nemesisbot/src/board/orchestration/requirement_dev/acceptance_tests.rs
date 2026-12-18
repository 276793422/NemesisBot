//! `requirement_dev::acceptance` 独立单元测试（批 3 步骤 8 双层验收）。
//!
//! 覆盖：
//! - `enter_delivery_accept`：挂卡步骤 8 载体单（deadline=0 强人工闸）+
//!   载体单停 in_review + payload 五键 + 幂等不重挂；
//! - `handle_delivery_accept_resolved` 四臂：
//!   - `confirm`（关步骤 8 单 + 项目两跳 completed + 挂点⑦ phase=completed +
//!     伞单自动完成——引擎直收后件由本臂兑现）；
//!   - `rework_dev`（建 `req_fix` 修复单 + phase 退 Implementing + 载体单回
//!     in_progress + **绕过 `MAX_FIX_ROUNDS`**——人工打回不限次）；
//!   - `rework_process`（phase 退 Packaging 重跑出包——后台线程走完进
//!     集成验证，验证单派生 = 修复回流闭环成立）；
//!   - `cancel`（项目归档）；
//! - `recover_delivery_accept`：Delivering 项目缺卡补挂（重启丢卡对账）+
//!   已有卡幂等 + 非交付窗不补挂。

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nemesis_board::models::{ProjectPhase, ProjectStatus};
use nemesis_board::{BoardStore, PROJECT_TYPE_REQUIREMENT_DEV};
use nemesis_cluster::cluster::Cluster;

use super::*;
use crate::board::orchestration::requirement_dev::step_issues::ensure_step_issues;
use crate::board::review::{
    BoardReviewDeps, ClusterNodeIdentity, PlaytestRegistry, SelfcheckRegistry,
};

fn make_test_deps() -> (tempfile::TempDir, BoardReviewDeps) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = Arc::new(BoardStore::open(&dir.path().join("board.db"), "NB").expect("open board"));
    let cluster = Arc::new(Cluster::new(nemesis_cluster::types::ClusterConfig {
        node_id: "acc-master".to_string(),
        bind_address: "127.0.0.1:0".to_string(),
        peers: vec![],
        node_name: "AccMaster".to_string(),
    }));
    let deps = BoardReviewDeps {
        store,
        identity: Arc::new(ClusterNodeIdentity(cluster.clone())),
        workspace: dir.path().to_path_buf(),
        home: dir.path().to_path_buf(),
        moderator_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster,
        estop: Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: Arc::new(Mutex::new(Vec::new())),
        selfcheck: SelfcheckRegistry::new(),
        playtest: PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    };
    (dir, deps)
}

/// 交付窗夹具：项目确认（pending_confirm → active）+ phase=Delivering +
/// 八步骤单建齐 + 步骤 8 单 Enter（in_progress，真实流程步骤 8 开始时的
/// 载体状态）。返回（项目 id, 步骤 8 单 id）。
fn delivering_project(deps: &BoardReviewDeps, name: &str) -> (i64, i64) {
    let project = deps
        .store
        .create_project(
            name,
            "双层验收测试",
            None,
            "",
            "验收标准正文",
            None,
            None,
            PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .expect("create project");
    // 立项确认（批 1 形态：status="active"，pending_confirm → active 合法边）。
    deps.store
        .update_project(
            project.id,
            &ProjectPatch {
                status: Some(ProjectStatus::Active.as_str().into()),
                ..Default::default()
            },
        )
        .expect("activate project");
    deps.store
        .set_project_phase(project.id, ProjectPhase::Delivering)
        .expect("phase delivering");
    ensure_step_issues(&deps.store, project.id);
    let step8 = find_step_issue(&deps.store, project.id, 8)
        .expect("find step8")
        .expect("步骤 8 单在场");
    // Enter 语义：步骤 8 载体进入 in_progress（与 sync_step_issue Enter 同款）。
    deps.store
        .transition_issue(step8.id, IssueStatus::InProgress, &Actor::system("board"))
        .expect("step8 enter in_progress");
    (project.id, step8.id)
}

fn pending_accept_card(store: &BoardStore, issue_id: i64) -> Option<nemesis_board::Touchpoint> {
    store
        .list_touchpoints_by_issue(issue_id)
        .expect("list touchpoints")
        .into_iter()
        .find(|t| t.kind == TouchpointKind::DeliveryAccept && t.status == TouchpointStatus::Pending)
}

fn fix_issue_count(store: &BoardStore, project_id: i64) -> usize {
    store
        .list_issues(&IssueFilter {
            project_id: Some(project_id),
            ..Default::default()
        })
        .expect("list issues")
        .into_iter()
        .filter(|i| {
            i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == REQ_FIX_ORIGIN_TYPE)
        })
        .count()
}

#[test]
fn enter_delivery_accept_hangs_card_on_step8_issue() {
    let (_dir, deps) = make_test_deps();
    let (project_id, step8_id) = delivering_project(&deps, "挂卡项目");

    let took = enter_delivery_accept(&deps, project_id, "自动验收 PASS：构建与测试全绿");
    assert!(took, "正常交付窗必须接管（返回 true）");

    let card = pending_accept_card(&deps.store, step8_id).expect("人工验收卡已挂");
    assert_eq!(card.deadline_ms, 0, "强人工闸永不超时（deadline=0）");
    let payload: DeliveryAcceptPayload = serde_json::from_str(&card.payload).expect("payload 合法");
    assert_eq!(payload.project_id, project_id);
    assert_eq!(payload.project_name, "挂卡项目");
    assert!(payload.auto_review_note.contains("自动验收 PASS"));
    assert_eq!(payload.acceptance_criteria, "验收标准正文");
    assert_eq!(payload.plan_doc_path, "docs/plan.md");
    assert!(payload.warning.is_none(), "正常挂卡无恢复注记");
    // 载体单停 in_review 承载验收卡。
    assert_eq!(
        deps.store.get_issue(step8_id).unwrap().status,
        IssueStatus::InReview,
        "步骤 8 单停 in_review 待人工"
    );
}

#[test]
fn enter_delivery_accept_is_idempotent() {
    let (_dir, deps) = make_test_deps();
    let (project_id, step8_id) = delivering_project(&deps, "幂等项目");

    assert!(enter_delivery_accept(&deps, project_id, "第一轮 PASS"));
    assert!(enter_delivery_accept(
        &deps,
        project_id,
        "第二轮重触发 PASS"
    ));

    let cards: Vec<_> = deps
        .store
        .list_touchpoints_by_issue(step8_id)
        .expect("list")
        .into_iter()
        .filter(|t| t.kind == TouchpointKind::DeliveryAccept)
        .collect();
    assert_eq!(cards.len(), 1, "幂等：同一载体单只挂一张验收卡");
}

#[test]
fn enter_delivery_accept_rejects_completed_project() {
    let (_dir, deps) = make_test_deps();
    let (project_id, _step8_id) = delivering_project(&deps, "已收口项目");
    // 两跳到 completed（active → in_progress → completed，状态机合法边）。
    for hop in [ProjectStatus::InProgress, ProjectStatus::Completed] {
        deps.store
            .update_project(
                project_id,
                &ProjectPatch {
                    status: Some(hop.as_str().into()),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    assert!(
        !enter_delivery_accept(&deps, project_id, "迟到的 PASS"),
        "已 completed 项目不接管（评审窗口内人工已收口）"
    );
}

/// accept 臂触发收口三件套（spawn_project_* 内部 tokio::spawn）——需要
/// runtime 上下文，与 draft_tests 同款 #[tokio::test]。
#[tokio::test]
async fn accept_arm_closes_project_and_umbrella() {
    let (_dir, deps) = make_test_deps();
    let (project_id, step8_id) = delivering_project(&deps, "验收通过项目");
    assert!(enter_delivery_accept(&deps, project_id, "自动验收 PASS"));

    handle_delivery_accept_resolved(&deps, project_id, step8_id, 0, "confirm", "{}");

    let project = deps.store.get_project(project_id).unwrap();
    assert_eq!(
        project.status, "completed",
        "人工验收通过 → 项目收口（两跳 completed 由本臂兑现）"
    );
    assert_eq!(
        project.phase,
        ProjectPhase::Completed.as_str(),
        "挂点⑦ 兑现：phase=completed（流程完结标记）"
    );
    assert_eq!(
        deps.store.get_issue(step8_id).unwrap().status,
        IssueStatus::Done,
        "步骤 8 载体单关闭"
    );
    // 伞单自动完成（引擎直收臂同款后件）。
    let umbrella = draft::ensure_umbrella_issue(
        &deps.store,
        &deps.store.get_project(project_id).unwrap(),
        &Actor::system("board"),
    )
    .expect("umbrella");
    assert_eq!(
        deps.store.get_issue(umbrella.id).unwrap().status,
        IssueStatus::Done,
        "伞单自动完成"
    );
}

#[test]
fn rework_dev_creates_fix_issue_bypassing_machine_budget() {
    let (_dir, deps) = make_test_deps();
    let (project_id, step8_id) = delivering_project(&deps, "打回开发项目");
    assert!(enter_delivery_accept(&deps, project_id, "自动验收 PASS"));

    // 预填 MAX_FIX_ROUNDS(3) 张机器修复单：人工打回必须无视该预算
    //（拍板「直到通过」——预算死路只约束机器自发回流，不约束人的意志）。
    let system = Actor::system("board");
    let umbrella = draft::ensure_umbrella_issue(
        &deps.store,
        &deps.store.get_project(project_id).unwrap(),
        &system,
    )
    .unwrap();
    for n in 1..=3 {
        deps.store
            .create_issue(nemesis_board::models::NewIssue {
                title: format!("机器修复第 {n} 轮"),
                project_id: Some(project_id),
                parent_issue_id: Some(umbrella.id),
                origin: Some(nemesis_board::models::TaskOrigin {
                    origin_type: REQ_FIX_ORIGIN_TYPE.to_string(),
                    origin_id: format!("project:{project_id}:fix:{n}"),
                    origin_meta: Default::default(),
                }),
                ..Default::default()
            })
            .expect("create machine fix issue");
    }
    assert_eq!(fix_issue_count(&deps.store, project_id), 3);

    let reason = "除零场景仍崩溃，请修复后给出退出码 0 的回归证据";
    let input = serde_json::json!({ "reason": reason }).to_string();
    handle_delivery_accept_resolved(&deps, project_id, step8_id, 0, "rework_dev", &input);

    let project = deps.store.get_project(project_id).unwrap();
    assert_eq!(
        project.phase,
        ProjectPhase::Implementing.as_str(),
        "人工打回重新开发 → phase 退步骤 5（Implementing）"
    );
    assert_eq!(
        deps.store.get_issue(step8_id).unwrap().status,
        IssueStatus::InProgress,
        "步骤 8 单从 in_review 拉回 in_progress"
    );
    assert_eq!(
        fix_issue_count(&deps.store, project_id),
        4,
        "人工打回绕过 MAX_FIX_ROUNDS（3 轮机器预算已满仍建第 4 张 req_fix）"
    );
    // 打回意见随任务书下发（AC 逐字内嵌）。
    let fixes: Vec<_> = deps
        .store
        .list_issues(&IssueFilter {
            project_id: Some(project_id),
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .filter(|i| {
            i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == REQ_FIX_ORIGIN_TYPE)
        })
        .collect();
    let newest = fixes
        .iter()
        .max_by_key(|i| i.id)
        .expect("第 4 轮修复单在场");
    assert_eq!(newest.required_profession.as_deref(), Some("dev"));
    assert!(
        newest.description.contains(reason),
        "人工打回意见必须逐字进任务书"
    );
}

#[test]
fn rework_dev_without_reason_is_defensively_ignored() {
    let (_dir, deps) = make_test_deps();
    let (project_id, step8_id) = delivering_project(&deps, "缺原因项目");
    assert!(enter_delivery_accept(&deps, project_id, "自动验收 PASS"));

    // touchpoint 层已拦空原因（respond_rework_delivery 防御臂必填校验）；
    // 对空原因忽略动作、不退 phase、不建单。
    handle_delivery_accept_resolved(&deps, project_id, step8_id, 0, "rework_dev", "{}");
    assert_eq!(
        deps.store.get_project(project_id).unwrap().phase,
        ProjectPhase::Delivering.as_str(),
        "空原因打回被防御臂忽略（phase 不动）"
    );
    assert_eq!(fix_issue_count(&deps.store, project_id), 0, "不建修复单");
}

#[test]
fn rework_process_returns_to_packaging_then_reloops_to_verify() {
    let (_dir, deps) = make_test_deps();
    let (project_id, step8_id) = delivering_project(&deps, "打回处理项目");
    assert!(enter_delivery_accept(&deps, project_id, "自动验收 PASS"));

    let input = serde_json::json!({ "reason": "交付物缺运行说明" }).to_string();
    handle_delivery_accept_resolved(&deps, project_id, step8_id, 0, "rework_process", &input);

    let project = deps.store.get_project(project_id).unwrap();
    assert_eq!(
        project.phase,
        ProjectPhase::Packaging.as_str(),
        "人工打回重新处理 → phase 退步骤 6（Packaging，同步落定）"
    );
    assert_eq!(
        deps.store.get_issue(step8_id).unwrap().status,
        IssueStatus::InProgress,
        "步骤 8 单拉回 in_progress"
    );

    // 后台重跑链（同步即返纪律）：无项目目录 = 诚实跳过出包 → 集成验证单
    // 派生 → phase=integrating。轮询等待后台线程走完（修复回流闭环成立）。
    // BUG-20261218-022：生产次序刻意「先落 phase 再建单」（phase 先行 =
    // 崩溃恢复语义：Integrating 无单由 recover_integration_verify 补建；反向
    // 次序会让 Packaging 恢复链撞幂等闸卡死 phase）——观测到 phase ≠ 单已
    // 落库，CI 重载下轮询会踩进两步之间的窗口（实录 left:0 right:1）。轮询
    // 以「单在场」为终点，不能相位一到就断言。
    let deadline = Instant::now() + Duration::from_secs(10);
    let verify_count = || -> usize {
        deps.store
            .list_issues(&IssueFilter {
                project_id: Some(project_id),
                ..Default::default()
            })
            .unwrap()
            .into_iter()
            .filter(|i| {
                i.origin
                    .as_ref()
                    .is_some_and(|o| o.origin_type == nemesis_board::REQ_VERIFY_ORIGIN_TYPE)
            })
            .count()
    };
    loop {
        let phase = deps.store.get_project(project_id).unwrap().phase;
        if phase == ProjectPhase::Integrating.as_str() && verify_count() > 0 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "后台重跑应在 10s 内推进到集成验证且验证单落库（最后 phase={phase}）"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(verify_count(), 1, "重跑后集成验证单恰好一张");
}

#[test]
fn cancel_arm_archives_project() {
    let (_dir, deps) = make_test_deps();
    let (project_id, step8_id) = delivering_project(&deps, "放弃项目");
    assert!(enter_delivery_accept(&deps, project_id, "自动验收 PASS"));

    handle_delivery_accept_resolved(
        &deps,
        project_id,
        step8_id,
        0,
        "cancel",
        &serde_json::json!({ "reason": "需求方向变了" }).to_string(),
    );

    assert_eq!(
        deps.store.get_project(project_id).unwrap().status,
        "archived",
        "人工验收放弃 → 项目归档"
    );
    // 承载单已由通用 respond_cancel 落 Cancelled（此处防御臂不重复转移）。
}

#[test]
fn recover_rehangs_missing_delivery_accept_card() {
    let (_dir, deps) = make_test_deps();
    let (_project_id, step8_id) = delivering_project(&deps, "丢卡项目");

    // 交付窗内无卡（重启丢卡/挂卡瞬时失败）→ recover 补挂。
    recover_delivery_accept(&deps);
    let card = pending_accept_card(&deps.store, step8_id).expect("恢复补挂验收卡");
    let payload: DeliveryAcceptPayload = serde_json::from_str(&card.payload).unwrap();
    assert!(
        payload
            .warning
            .as_deref()
            .is_some_and(|w| w.contains("恢复补挂")),
        "恢复补挂带注记（原文结论可回查审计）: {payload:?}"
    );

    // 幂等：再次 recover 不重挂。
    recover_delivery_accept(&deps);
    let cards: Vec<_> = deps
        .store
        .list_touchpoints_by_issue(step8_id)
        .unwrap()
        .into_iter()
        .filter(|t| t.kind == TouchpointKind::DeliveryAccept)
        .collect();
    assert_eq!(cards.len(), 1, "recover 幂等不重挂");
}

#[test]
fn recover_skips_non_delivering_or_terminal_projects() {
    let (_dir, deps) = make_test_deps();
    // (a) implementing 项目（未到交付窗）：不补挂。
    let (pid_a, step8_a) = delivering_project(&deps, "实现中项目");
    deps.store
        .set_project_phase(pid_a, ProjectPhase::Implementing)
        .unwrap();
    // (b) 交付窗但项目已终态（人工收口）：不补挂（两跳到 completed）。
    let (pid_b, step8_b) = delivering_project(&deps, "终态项目");
    for hop in [ProjectStatus::InProgress, ProjectStatus::Completed] {
        deps.store
            .update_project(
                pid_b,
                &ProjectPatch {
                    status: Some(hop.as_str().into()),
                    ..Default::default()
                },
            )
            .unwrap();
    }

    recover_delivery_accept(&deps);

    for (label, id) in [("implementing", step8_a), ("completed", step8_b)] {
        assert!(
            pending_accept_card(&deps.store, id).is_none(),
            "{label} 项目不得补挂验收卡"
        );
    }
}

#[tokio::test]
async fn step8_comment_after_accept_carries_closure_note() {
    let (_dir, deps) = make_test_deps();
    let (project_id, step8_id) = delivering_project(&deps, "留痕项目");
    assert!(enter_delivery_accept(&deps, project_id, "自动验收 PASS"));
    handle_delivery_accept_resolved(&deps, project_id, step8_id, 0, "confirm", "{}");

    let comments = deps.store.list_comments(step8_id).unwrap();
    assert!(
        comments
            .iter()
            .any(|c| c.ctype == CommentType::System && c.content.contains("人工完整验收通过")),
        "步骤 8 单带收口留痕评论: {comments:?}"
    );
}
