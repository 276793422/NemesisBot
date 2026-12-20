//! 批1 流程接入直测（夹具仿 project_dev/tests.rs）：初始环节分派
//!（requirement-dev 建项目即入 pending_confirm——store 层单一分派点）+
//! 拆解闸四态（pending_confirm→AwaitHuman 强闸 / 确认→active→放行 /
//! 子单再拆解→Err 两级任务树 / 散单防御→Proceed）+ plan_admission 直调
//! 真实注册表（不走 TEST_FLOW_OVERRIDE 注入通道——本流程就是要测真件）
//! + 无动作挂点表态 + project_type 钉死（值域双向漂移锁在框架层 tests.rs）。

use super::draft::{PLAN_DOC_REL_PATH, handle_plan_confirm_resolved, on_draft_delivered};
use super::package::{PACKAGE_MANIFEST_REL_PATH, PackageManifest};
use super::{FLOW, RequirementDevFlow};
use crate::board::orchestration::{PlanGate, ProjectOrchestration, plan_admission};

/// 夹具：tempdir + store + requirement-dev 项目（创建即入
/// pending_confirm——本流程初始态，顺带钉 store 初始分派）+ 伞单
///（origin_type="project" 容器单，拆解链的常规发起载体）+ 子单 +
/// BoardReviewDeps（archive_ingest/tests.rs 同款最小构造；moderator None）。
fn make_deps() -> (
    tempfile::TempDir,
    std::sync::Arc<nemesis_board::BoardStore>,
    i64,
    nemesis_board::Issue,
    nemesis_board::Issue,
    crate::board::review::BoardReviewDeps,
) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    let store =
        std::sync::Arc::new(nemesis_board::BoardStore::open(&home.join("board.db"), "NB").unwrap());
    let project = store
        .create_project(
            "需求开发项目",
            "d",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap();
    assert_eq!(
        project.status,
        nemesis_board::models::ProjectStatus::PendingConfirm.as_str(),
        "requirement-dev 建项目即入方案确认环节（store 初始分派）"
    );
    let umbrella = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "伞单".into(),
            project_id: Some(project.id),
            origin: Some(nemesis_board::models::TaskOrigin {
                origin_type: "project".into(),
                origin_id: format!("project-{}", project.id),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();
    let child = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "子任务".into(),
            project_id: Some(project.id),
            parent_issue_id: Some(umbrella.id),
            ..Default::default()
        })
        .unwrap();
    let cluster = std::sync::Arc::new(nemesis_cluster::cluster::Cluster::new(
        nemesis_cluster::types::ClusterConfig {
            node_id: "rqd-test".to_string(),
            bind_address: "127.0.0.1:0".to_string(),
            peers: vec![],
            node_name: String::new(),
        },
    ));
    let deps = crate::board::review::BoardReviewDeps {
        store: store.clone(),
        workspace: home.clone(),
        home,
        moderator_loop: std::sync::Arc::new(parking_lot::RwLock::new(None)),
        identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(cluster.clone())),
        cluster,
        estop: std::sync::Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        selfcheck: crate::board::review::SelfcheckRegistry::new(),
        playtest: crate::board::review::PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    };
    (dir, store, project.id, umbrella, child, deps)
}

/// 初始环节强闸 + 确认放行：pending_confirm → AwaitHuman（等待原因透出
/// 「方案确认」语义）；人工确认（project.update 置 active——批1 形态的
/// 放行通道，拍板 §5.3「驳回耗尽后人工可直接确认」同一条路）→ Proceed。
#[test]
fn pending_confirm_awaits_human_then_confirm_releases() {
    let (_dir, store, project_id, umbrella, _child, _deps) = make_deps();
    let gate = FLOW
        .before_plan(&store, &umbrella)
        .expect("拆解闸不应对伞单报错");
    let PlanGate::AwaitHuman { reason } = gate else {
        panic!("pending_confirm 项目拆解必须等人——实际: {gate:?}");
    };
    assert!(
        reason.contains("方案确认"),
        "等待原因透出环节语义: {reason}"
    );
    assert!(
        reason.contains("pending_confirm"),
        "等待原因点名当前状态（现场自省）: {reason}"
    );
    // 零副作用：闸等人不落任何评论/记录（拆解评论不发、运行态不登记）。
    assert!(
        store.list_comments(umbrella.id).unwrap().is_empty(),
        "等人臂零副作用"
    );

    // 确认 → active（合法转移）→ 闸放行。
    store
        .update_project(
            project_id,
            &nemesis_board::models::ProjectPatch {
                status: Some(nemesis_board::models::ProjectStatus::Active.as_str().into()),
                ..Default::default()
            },
        )
        .unwrap();
    let project = store.get_project(project_id).unwrap();
    let gate = FLOW
        .before_plan(&store, &umbrella)
        .expect("active 项目拆解闸不应报错");
    assert!(
        matches!(gate, PlanGate::Proceed),
        "确认后拆解放行——实际: {gate:?}（status={}）",
        project.status
    );
}

/// 两级任务树机器闸：对子单（已有父单）再发起拆解 → Err（嵌套计划拒绝），
/// 不是等人也不是放行——结构性违规 loud 拒绝。
#[test]
fn nested_plan_on_subissue_is_loud_rejected() {
    let (_dir, store, _project_id, _umbrella, child, _deps) = make_deps();
    let err = FLOW
        .before_plan(&store, &child)
        .expect_err("子单再拆解必须被两级任务树闸拒绝");
    assert!(err.contains("两级任务树"), "报错点名纪律: {err}");
    assert!(err.contains(&child.id.to_string()), "报错带现场单号: {err}");
}

/// 散单（无项目归属）防御臂：flow_for_issue None，到不了流程——trait
/// 直调时的 None 分支只是契约防御，放行（真实入口层根本不进流程）。
#[test]
fn detached_issue_defensive_proceed() {
    let (_dir, store, _project_id, _umbrella, _child, _deps) = make_deps();
    let lone = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "散单".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(matches!(
        FLOW.before_plan(&store, &lone),
        Ok(PlanGate::Proceed)
    ));
}

/// plan_admission 直调真实注册表（生产分派路径）：pending_confirm →
/// waiting_human 载荷（phase=flow-gate）；确认后 → None；散单 → None；
/// 子单 → Err 透传（两级任务树闸经统一出口）。不走 TEST_FLOW_OVERRIDE
/// ——注册表分派本身就是被测对象。
#[test]
fn plan_admission_routes_real_registry() {
    let (_dir, store, project_id, umbrella, child, _deps) = make_deps();

    // pending_confirm → Some(waiting_human)。
    let payload = plan_admission(&store, &umbrella).expect("闸直调不报错");
    let payload = payload.expect("pending_confirm 项目必须有等待载荷");
    assert_eq!(payload["status"], "waiting_human");
    assert_eq!(payload["phase"], "flow-gate");
    assert!(
        payload["message"].as_str().unwrap().contains("方案确认"),
        "message 透出环节语义: {}",
        payload["message"]
    );

    // 确认 → active → None（照常拆解）。
    store
        .update_project(
            project_id,
            &nemesis_board::models::ProjectPatch {
                status: Some(nemesis_board::models::ProjectStatus::Active.as_str().into()),
                ..Default::default()
            },
        )
        .unwrap();
    let payload = plan_admission(&store, &umbrella).expect("闸直调不报错");
    assert!(payload.is_none(), "active 项目放行拆解——实际: {payload:?}");

    // 散单 → None（不调流程）。
    let lone = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "散单".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(
        plan_admission(&store, &lone).unwrap().is_none(),
        "散单零编排"
    );

    // 子单 → Err 透传（两级任务树机器闸经统一出口仍拒绝）。
    let err = plan_admission(&store, &child).expect_err("子单再拆解必须拒绝");
    assert!(err.contains("两级任务树"));
}

/// 挂点全量可调用（批 2/3 后挂点已有真身：起草/出包/验证/恢复）——
/// 测试环境（无目录、无脚本、无集群节点）全链路不炸即可；project_type
/// 钉死（自报家门 = 注册表值）。
#[test]
fn hooks_run_in_test_env_and_project_type_pinned() {
    let (_dir, store, project_id, _umbrella, _child, deps) = make_deps();
    assert_eq!(
        RequirementDevFlow.project_type(),
        nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV
    );
    FLOW.on_created(&deps, project_id);
    FLOW.on_subtasks_complete(&deps, project_id);
    FLOW.recover(&deps);
    // ⑥⑦ 挂点可调用（真身已接线；测试环境状态不满足推进条件时幂等/无动作）。
    FLOW.on_plan_dispatched(&store, project_id, 1);
    FLOW.on_project_pass(&store, project_id);
}

/// 步骤 6/7 重入裁决（phase 分派）臂 1：Implementing 全收口（首次收口 /
/// 修复单收口回流同形态）→ 出包（无目录诚实跳过）→ 建可见验证单 +
/// `phase = integrating`。
#[test]
fn subtasks_complete_from_implementing_packages_then_creates_verify() {
    let (_dir, store, project_id, _umbrella, child, deps) = make_deps();
    store
        .set_project_phase(
            project_id,
            nemesis_board::models::ProjectPhase::Implementing,
        )
        .unwrap();
    store
        .transition_issue(
            child.id,
            nemesis_board::models::IssueStatus::Done,
            &nemesis_board::Actor::system("board"),
        )
        .unwrap();

    FLOW.on_subtasks_complete(&deps, project_id);

    let project = store.get_project(project_id).unwrap();
    assert_eq!(
        project.phase,
        nemesis_board::models::ProjectPhase::Integrating.as_str(),
        "全子单收口应推进到步骤 7/8 集成验证"
    );
    let verifies: Vec<_> = store
        .list_issues(&nemesis_board::models::IssueFilter {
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
        .collect();
    assert_eq!(verifies.len(), 1, "步骤 7/8 可见验证单恰好一张");
    assert_eq!(
        verifies[0].required_profession.as_deref(),
        Some("test-blackbox"),
        "验证单职能 = test-blackbox"
    );
}

/// 步骤 6/7 重入裁决臂 2（**死循环挡板回归锁**）：Integrating 重入
///（验证 PASS 落定 → 全实单终态 → 收口面再次触发本钩子）→ `phase =
/// delivering` + 共享收口——绝不重跑出包/重建验证单（重跑=每轮 PASS 再
/// 建一张验证单，无限循环）。
#[test]
fn subtasks_complete_from_integrating_routes_delivering_not_repackage() {
    let (_dir, store, project_id, umbrella, child, deps) = make_deps();
    store
        .set_project_phase(project_id, nemesis_board::models::ProjectPhase::Integrating)
        .unwrap();
    // 验证单已 PASS 落定（done）+ 业务子单 done 的全终态形态。
    let verify = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "集成验证（步骤 7/8）：需求开发项目".into(),
            project_id: Some(project_id),
            parent_issue_id: Some(umbrella.id),
            origin: Some(nemesis_board::models::TaskOrigin {
                origin_type: nemesis_board::REQ_VERIFY_ORIGIN_TYPE.into(),
                origin_id: format!("project:{project_id}:verify"),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(
            verify.id,
            nemesis_board::models::IssueStatus::Done,
            &nemesis_board::Actor::system("board"),
        )
        .unwrap();
    store
        .transition_issue(
            child.id,
            nemesis_board::models::IssueStatus::Done,
            &nemesis_board::Actor::system("board"),
        )
        .unwrap();

    FLOW.on_subtasks_complete(&deps, project_id);

    let project = store.get_project(project_id).unwrap();
    assert_eq!(
        project.phase,
        nemesis_board::models::ProjectPhase::Delivering.as_str(),
        "验证 PASS 回流必须推进 delivering（交付收口），不得重跑出包"
    );
    let verify_count = store
        .list_issues(&nemesis_board::models::IssueFilter {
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
        .count();
    assert_eq!(
        verify_count, 1,
        "Integrating 重入绝不重建验证单（死循环挡板）"
    );
}

/// 步骤 6/7 重入裁决臂 3：在途 phase（packaging / delivering）重入 →
/// 幂等 no-op（窗口竞态挡板：不建验证单、phase 不变）。
#[test]
fn subtasks_complete_in_flight_phase_is_noop() {
    let (_dir, store, project_id, _umbrella, _child, deps) = make_deps();
    for in_flight in [
        nemesis_board::models::ProjectPhase::Packaging,
        nemesis_board::models::ProjectPhase::Delivering,
    ] {
        store.set_project_phase(project_id, in_flight).unwrap();
        FLOW.on_subtasks_complete(&deps, project_id);
        let project = store.get_project(project_id).unwrap();
        assert_eq!(
            project.phase,
            in_flight.as_str(),
            "在途 phase 重入应 no-op（{}）",
            in_flight.as_str()
        );
        let verify_count = store
            .list_issues(&nemesis_board::models::IssueFilter {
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
            .count();
        assert_eq!(
            verify_count,
            0,
            "在途重入不得建验证单（{}）",
            in_flight.as_str()
        );
    }
}

/// 跨平台真实打包脚本（全程链用）：建 dist/ + 写产物文件 + 打 ARTIFACT
/// 声明行（声明行由脚本自身 stdout 产出——证据契约的原始形态）。
fn chain_package_script() -> String {
    if cfg!(windows) {
        "if not exist dist mkdir dist & echo chain-payload>dist\\app.txt & echo ARTIFACT: dist/app.txt"
            .to_string()
    } else {
        "mkdir -p dist && echo chain-payload > dist/app.txt && echo ARTIFACT: dist/app.txt"
            .to_string()
    }
}

/// 全程编排链（八步骤端到端，批 3 收官回归锁）：创建 → 自动起草 → 方案
/// 交付 → 确认卡（永不超时）→ 拆解强闸 → 人工确认（冻结验收标准）→ 拆解
/// 产物 → 拆解发车钩子⑥推进 implementing → 全子单收口 → **真实执行打包
/// 脚本**（ARTIFACT 证据核验 + 制品登记 + 清单落盘）→ 集成验证单派生（可见
/// 单 + 职能 + 冻结 AC 内嵌 + TEST_VERDICT 合同）→ 验证 PASS 落定 → 重入
/// 裁决 → delivering 交付收口（死循环挡板：验证单不重建、无 req_fix）→
/// 收口评审 PASS（钩子⑦）→ `phase = completed` 八步全部走完 → 留痕对账
///（伞单「步骤 N/8」1..=8 全齐 + 档案时间线 step 事件 1..=8 +
/// `collect_step_records` 全部进入且完成）。
/// 仅「人」与「集群 worker」的行为用 store 操作模拟（评审单转移/交付
/// 评论），编排逻辑全走真函数——这是编排合同的直接验证形态。
#[tokio::test]
async fn full_chain_creation_to_delivering() {
    let (dir, store, _fixture_proj, _fixture_umbrella, _fixture_child, deps) = make_deps();

    // 独立链项目（带本地目录——出包脚本的工作根）。
    let proj_dir = dir.path().join("chain-proj");
    std::fs::create_dir_all(&proj_dir).unwrap();
    let project = store
        .create_project(
            "全程链项目",
            "d",
            None,
            "",
            "链验收",
            Some(proj_dir.to_string_lossy().as_ref()),
            None,
            nemesis_board::PROJECT_TYPE_REQUIREMENT_DEV,
        )
        .unwrap();
    let proj_id = project.id;
    let system = nemesis_board::Actor::system("board");

    // ① 创建挂点：自动建伞单 + 8 张固定步骤单 + 步骤 2 单的起草子单，phase → drafting。
    FLOW.on_created(&deps, proj_id);
    let p = store.get_project(proj_id).unwrap();
    assert_eq!(
        p.phase,
        nemesis_board::models::ProjectPhase::Drafting.as_str()
    );
    let issues = store
        .list_issues(&nemesis_board::models::IssueFilter {
            project_id: Some(proj_id),
            ..Default::default()
        })
        .unwrap();
    let umbrella = issues
        .iter()
        .find(|i| i.parent_issue_id.is_none())
        .expect("on_created 自动建伞单")
        .clone();
    let draft = issues
        .iter()
        .find(|i| {
            i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == nemesis_board::REQ_DRAFT_ORIGIN_TYPE)
        })
        .expect("步骤 2 单的方案起草子单")
        .clone();
    assert_eq!(draft.required_profession.as_deref(), Some("architecture"));

    // ② 方案交付（worker 模拟）：起草单进入评审 + Delivery 评论携带方案
    //    JSON（package_script = 真实跨平台脚本）→ 计划文档落盘 + 确认卡。
    store
        .transition_issue(
            draft.id,
            nemesis_board::models::IssueStatus::InProgress,
            &system,
        )
        .unwrap();
    store
        .transition_issue(
            draft.id,
            nemesis_board::models::IssueStatus::InReview,
            &system,
        )
        .unwrap();
    let script = chain_package_script();
    let payload = serde_json::json!({
        "summary": "全程链方案",
        "goals": ["链目标"],
        "architecture": "单模块",
        "modules": ["M1"],
        "acceptance_criteria": ["AC-链1"],
        "package_script": script,
        "risks": []
    });
    store
        .add_comment(nemesis_board::models::NewComment {
            issue_id: draft.id,
            author: nemesis_board::Actor::agent("arch-worker"),
            content: format!("```json\n{payload}\n```"),
            parent_id: None,
            ctype: nemesis_board::models::CommentType::Delivery,
        })
        .unwrap();
    let refreshed = store.get_issue(draft.id).unwrap();
    assert!(
        on_draft_delivered(&deps, &refreshed)
            .await
            .expect("on_draft_delivered")
    );

    let p = store.get_project(proj_id).unwrap();
    assert_eq!(
        p.phase,
        nemesis_board::models::ProjectPhase::PendingConfirm.as_str()
    );
    let plan_md = std::fs::read_to_string(proj_dir.join(PLAN_DOC_REL_PATH)).expect("plan.md 落盘");
    assert!(plan_md.contains("全程链方案"));
    assert!(plan_md.contains("## 打包脚本") && plan_md.contains(&script));
    // 确认卡挂步骤 2 固定步骤单（拍板：卡挂步骤单、子单结果返回步骤单），
    // 起草子单与伞单都不挂卡；步骤 2 单有「子单已交付」结果评论。
    let step2 = issues
        .iter()
        .find(|i| {
            i.origin.as_ref().is_some_and(|o| {
                o.origin_type == nemesis_board::REQ_STEP_ORIGIN_TYPE
                    && o.origin_id.ends_with(":step:2")
            })
        })
        .expect("步骤 2 固定步骤单")
        .clone();
    let tps = store.list_touchpoints_by_issue(step2.id).unwrap();
    assert_eq!(tps.len(), 1);
    assert_eq!(
        tps[0].kind,
        nemesis_board::models::TouchpointKind::PlanConfirm
    );
    assert_eq!(
        tps[0].status,
        nemesis_board::models::TouchpointStatus::Pending
    );
    assert_eq!(tps[0].deadline_ms, 0, "确认卡永不超时（人工点）");
    let draft_tps = store.list_touchpoints_by_issue(draft.id).unwrap();
    assert!(
        draft_tps.is_empty(),
        "起草子单不承载确认卡（卡挂步骤 2 单）"
    );
    let umbrella_tps = store.list_touchpoints_by_issue(umbrella.id).unwrap();
    assert!(umbrella_tps.is_empty(), "伞单不应承载确认卡（挂步骤 2 单）");
    let step2_comments = store.list_comments(step2.id).unwrap();
    assert!(
        step2_comments
            .iter()
            .any(|c| c.content.contains("本轮方案起草子单") && c.content.contains("全程链方案")),
        "子单结果应返回步骤 2 单（摘要评论）"
    );
    assert_eq!(
        store.get_issue(draft.id).unwrap().status,
        nemesis_board::models::IssueStatus::Done,
        "子单交付即完成（评审语义由步骤 2 单承载）"
    );
    assert_eq!(
        store.get_issue(step2.id).unwrap().status,
        nemesis_board::models::IssueStatus::InReview,
        "步骤 2 单 in_review = 评审中/待人工裁决"
    );
    // 起草子单 parent = 步骤 2 固定步骤单（拍板：步骤单创建子 issue 干活）。
    assert_eq!(draft.parent_issue_id, Some(step2.id));

    // ③ 拆解强闸：确认前拆解请求 → AwaitHuman。
    let u_before = store.get_issue(umbrella.id).unwrap();
    let gate = FLOW
        .before_plan(&deps.store, &u_before)
        .expect("before_plan");
    assert!(matches!(gate, PlanGate::AwaitHuman { .. }));

    // ④ 人工确认：不改动方案原文（回传盘上 plan.md）+ 冻结验收标准。
    let edited = serde_json::json!({
        "acceptance_criteria": "- AC-链1（人工确认冻结）",
        "plan_markdown": plan_md,
    })
    .to_string();
    handle_plan_confirm_resolved(&deps, proj_id, step2.id, tps[0].id, "confirm", &edited);
    let p = store.get_project(proj_id).unwrap();
    assert_eq!(
        p.status,
        nemesis_board::models::ProjectStatus::Active.as_str()
    );
    assert_eq!(
        p.phase,
        nemesis_board::models::ProjectPhase::Planning.as_str()
    );
    assert_eq!(p.acceptance_criteria, "- AC-链1（人工确认冻结）");
    // 承载起草单确认后关闭。
    let d_after = store.get_issue(draft.id).unwrap();
    assert_eq!(d_after.status, nemesis_board::models::IssueStatus::Done);
    let u = store.get_issue(umbrella.id).unwrap();
    assert!(u.description.contains("已确认技术方案"), "伞单带确认标记");
    assert_eq!(
        u.acceptance_criteria.as_deref(),
        Some("- AC-链1（人工确认冻结）")
    );
    let plan_after = std::fs::read_to_string(proj_dir.join(PLAN_DOC_REL_PATH)).unwrap();
    assert!(
        plan_after.contains("## 打包脚本") && plan_after.contains(&script),
        "确认后 plan.md 保留打包脚本章节（步骤 6 层 2 解析依赖）"
    );
    // 确认放行：同一拆解入口 → Proceed。
    let u2 = store.get_issue(umbrella.id).unwrap();
    assert!(matches!(
        FLOW.before_plan(&deps.store, &u2),
        Ok(PlanGate::Proceed)
    ));

    // ⑤ 拆解产物（planner 模拟）：伞单下建真实业务子单 → 拆解发车钩子⑥
    //    推进 implementing（与生产同一条钩子路径：confirm_plan 成功后派发）。
    let child = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "实现模块 M1".into(),
            project_id: Some(proj_id),
            parent_issue_id: Some(umbrella.id),
            ..Default::default()
        })
        .unwrap();
    FLOW.on_plan_dispatched(&store, proj_id, 1);
    let p = store.get_project(proj_id).unwrap();
    assert_eq!(
        p.phase,
        nemesis_board::models::ProjectPhase::Implementing.as_str()
    );

    // ⑥ 全子单收口 → 出包节点**真实执行脚本** → 集成验证单派生。
    store
        .transition_issue(child.id, nemesis_board::models::IssueStatus::Done, &system)
        .unwrap();
    FLOW.on_subtasks_complete(&deps, proj_id);

    let p = store.get_project(proj_id).unwrap();
    assert_eq!(
        p.phase,
        nemesis_board::models::ProjectPhase::Integrating.as_str()
    );
    // 出包证据面：产物真实落盘 + 内容核验 + 清单 typed 解析。
    let artifact = proj_dir.join("dist").join("app.txt");
    let artifact_bytes = std::fs::read(&artifact).expect("产物文件存在（脚本真实执行）");
    assert!(
        String::from_utf8_lossy(&artifact_bytes).contains("chain-payload"),
        "产物内容来自脚本写入"
    );
    let manifest: PackageManifest = serde_json::from_str(
        &std::fs::read_to_string(proj_dir.join(PACKAGE_MANIFEST_REL_PATH)).unwrap(),
    )
    .expect("清单 typed 解析");
    assert!(!manifest.skipped);
    assert_eq!(manifest.artifacts.len(), 1);
    assert_eq!(manifest.artifacts[0].rel_path, "dist/app.txt");
    assert_eq!(manifest.artifacts[0].sha256.len(), 64);
    assert!(
        manifest.artifacts[0].asset_ref.is_some(),
        "制品登记 board asset"
    );
    assert!(manifest.artifacts[0].size > 0);
    // 集成验证单：可见 req_verify + test-blackbox + 冻结 AC 内嵌 + 判定合同。
    let verify = store
        .list_issues(&nemesis_board::models::IssueFilter {
            project_id: Some(proj_id),
            ..Default::default()
        })
        .unwrap()
        .into_iter()
        .find(|i| {
            i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == nemesis_board::REQ_VERIFY_ORIGIN_TYPE)
        })
        .expect("集成验证单派生");
    assert_eq!(verify.required_profession.as_deref(), Some("test-blackbox"));
    assert!(
        verify.description.contains("AC-链1（人工确认冻结）"),
        "冻结 AC 逐字内嵌"
    );
    assert!(
        verify.description.contains("TEST_VERDICT"),
        "判定合同在描述"
    );

    // ⑦ 验证 PASS（worker 模拟：验证单 done）→ 重入裁决 → delivering。
    store
        .transition_issue(verify.id, nemesis_board::models::IssueStatus::Done, &system)
        .unwrap();
    FLOW.on_subtasks_complete(&deps, proj_id);

    let p = store.get_project(proj_id).unwrap();
    assert_eq!(
        p.phase,
        nemesis_board::models::ProjectPhase::Delivering.as_str()
    );
    // 死循环挡板收尾断言：验证单不重建、无 req_fix（出包未重跑）。
    let tail = store
        .list_issues(&nemesis_board::models::IssueFilter {
            project_id: Some(proj_id),
            ..Default::default()
        })
        .unwrap();
    let verify_count = tail
        .iter()
        .filter(|i| {
            i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == nemesis_board::REQ_VERIFY_ORIGIN_TYPE)
        })
        .count();
    assert_eq!(verify_count, 1, "验证 PASS 重入绝不重建验证单");
    assert!(
        !tail.iter().any(|i| {
            i.origin
                .as_ref()
                .is_some_and(|o| o.origin_type == nemesis_board::REQ_FIX_ORIGIN_TYPE)
        }),
        "全程链（一次过）不应派生修复单"
    );

    // ⑧ 收口评审 PASS（引擎序模拟：status 两跳 active → in_progress →
    //    completed 后派钩子⑦——与 parent_project PASS 臂同序）→ 步骤 8
    //    完成、`phase = completed`——八步全部走完（Completed 是流程完结
    //    标记，不是第九步）。
    for hop in [
        nemesis_board::models::ProjectStatus::InProgress,
        nemesis_board::models::ProjectStatus::Completed,
    ] {
        store
            .update_project(
                proj_id,
                &nemesis_board::models::ProjectPatch {
                    status: Some(hop.as_str().into()),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    FLOW.on_project_pass(&store, proj_id);
    let p = store.get_project(proj_id).unwrap();
    assert_eq!(
        p.phase,
        nemesis_board::models::ProjectPhase::Completed.as_str(),
        "收口 PASS → 步骤 8 完成、八步全部走完"
    );

    // 八步留痕对账（拍板环节逐个枚举）：
    // a) 步骤单（`req_step`，8 张固定单）系统评论「步骤 N/8」1..=8 全齐——
    //    伞单不再收八步堆评论，步骤行落在各步骤单上（点开单子看结果）；
    //    起草单源保留（兼容老项目步骤 2 载体形态的留痕回读）。
    let mut step_issue_lines = String::new();
    for i in tail.iter().filter(|i| {
        i.origin.as_ref().is_some_and(|o| {
            o.origin_type == nemesis_board::REQ_STEP_ORIGIN_TYPE
                || o.origin_type == nemesis_board::REQ_DRAFT_ORIGIN_TYPE
        })
    }) {
        for c in store.list_comments(i.id).unwrap() {
            if c.ctype == nemesis_board::models::CommentType::System {
                step_issue_lines.push_str(&c.content);
                step_issue_lines.push('\n');
            }
        }
    }
    for no in 1u8..=8 {
        assert!(
            step_issue_lines.contains(&format!("步骤 {no}/8")),
            "步骤单留痕缺步骤 {no}/8：\n{step_issue_lines}"
        );
    }
    // b) 档案时间线 `kind="step"` 事件覆盖 1..=8 且挂伞单编号（dossier
    //    收录前提——不挂单号的事件会被 render_timeline 跳过）；
    let timeline_raw =
        std::fs::read_to_string(proj_dir.join("timeline.jsonl")).expect("timeline.jsonl 落盘");
    let mut seen_steps = std::collections::BTreeSet::new();
    for line in timeline_raw.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).expect("timeline 行合法 JSON");
        if v["kind"] != "step" {
            continue;
        }
        assert!(
            v["issue"].as_str().is_some_and(|s| !s.is_empty()),
            "步骤事件必须挂伞单编号: {v}"
        );
        if let Some(no) = v["summary"]
            .as_str()
            .and_then(|s| s.strip_prefix("步骤 "))
            .and_then(|s| s.split('/').next())
            .and_then(|s| s.parse::<u8>().ok())
        {
            seen_steps.insert(no);
        }
    }
    assert_eq!(
        seen_steps,
        (1u8..=8).collect::<std::collections::BTreeSet<u8>>(),
        "档案时间线 step 事件必须覆盖步骤 1..=8：{seen_steps:?}"
    );
    // c) `collect_step_records` 恒 8 行、全部有进入且完成留痕；渲染表含
    //    拍板环节名（「验收设计」「规格冻结」等被拍板折掉的环节必须可见）。
    let rows = nemesis_board::project_steps::collect_step_records(&store, proj_id);
    assert_eq!(rows.len(), 8, "八步记录恒 8 行");
    for r in &rows {
        assert!(r.entered_at.is_some(), "步骤 {} 有进入留痕", r.step_no);
        assert!(r.completed_at.is_some(), "步骤 {} 有完成留痕", r.step_no);
    }
    let table =
        nemesis_board::project_steps::render_step_records_markdown(&rows, &p.phase, &p.status);
    assert!(
        table.contains("验收设计"),
        "拍板环节名必须出现在步骤表: {table}"
    );
    assert!(
        table.contains("规格冻结"),
        "拍板环节名必须出现在步骤表: {table}"
    );
    assert!(table.contains("| 步骤 8/8 |"), "步骤表收尾到 8/8: {table}");
}

/// 重启恢复臂：被拍板折掉的步骤 3（验收设计，瞬时，`AcceptanceDesigning`）
/// 被重启打断 → recover 补完成步骤 3 留痕、推进步骤 4（Planning）→ 建仓
/// 子单已在库（fixture child）→ 继续推进步骤 5（Implementing）。
/// 被折掉的瞬时环节也必须留痕——不许在恢复路径上再度丢失。
#[test]
fn recover_acceptance_designing_completes_step3_and_advances_to_step5() {
    let (_dir, store, project_id, _umbrella, _child, deps) = make_deps();
    store
        .update_project(
            project_id,
            &nemesis_board::models::ProjectPatch {
                status: Some(nemesis_board::models::ProjectStatus::Active.as_str().into()),
                ..Default::default()
            },
        )
        .unwrap();
    store
        .set_project_phase(
            project_id,
            nemesis_board::models::ProjectPhase::AcceptanceDesigning,
        )
        .unwrap();

    FLOW.recover(&deps);

    let p = store.get_project(project_id).unwrap();
    assert_eq!(
        p.phase,
        nemesis_board::models::ProjectPhase::Implementing.as_str(),
        "步骤 3 恢复完成 → 步骤 4（Planning）→ 子单在库 → 步骤 5（Implementing）"
    );
    // 步骤留痕聚合（伞单 ∪ 步骤单双源）按拍板环节逐个枚举：被折掉的
    // 瞬时环节（验收设计）恢复路径也必须留痕——不许在恢复路径上丢失。
    let rows = nemesis_board::project_steps::collect_step_records(&store, project_id);
    assert!(
        rows[2].entered_at.is_some() && rows[2].completed_at.is_some(),
        "被折掉的瞬时环节（验收设计）恢复路径也必须留痕: {rows:?}"
    );
    assert!(
        rows[3].entered_at.is_some(),
        "步骤 4（规格冻结）恢复进入留痕: {rows:?}"
    );
    assert!(
        rows[4].entered_at.is_some(),
        "步骤 5（迭代实现）进入留痕: {rows:?}"
    );
}

/// 终态守卫回归锁：人工中途收口（`status = completed`、phase 停在
/// packaging）后重启 recover → 各臂一律不接手续跑（不复跑出包、不补建
/// 验证单、不推进 phase）——人工裁断如实呈现，不被在途恢复链覆盖。
#[test]
fn recover_skips_terminal_status_projects() {
    let (_dir, store, project_id, _umbrella, child, deps) = make_deps();
    store
        .set_project_phase(project_id, nemesis_board::models::ProjectPhase::Packaging)
        .unwrap();
    // 人工中途收口的状态序（与引擎 PASS 臂同款两跳）：pending_confirm →
    // active → in_progress → completed。
    for hop in [
        nemesis_board::models::ProjectStatus::Active,
        nemesis_board::models::ProjectStatus::InProgress,
        nemesis_board::models::ProjectStatus::Completed,
    ] {
        store
            .update_project(
                project_id,
                &nemesis_board::models::ProjectPatch {
                    status: Some(hop.as_str().into()),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    store
        .transition_issue(
            child.id,
            nemesis_board::models::IssueStatus::Done,
            &nemesis_board::Actor::system("board"),
        )
        .unwrap();

    FLOW.recover(&deps);

    let p = store.get_project(project_id).unwrap();
    assert_eq!(
        p.phase,
        nemesis_board::models::ProjectPhase::Packaging.as_str(),
        "终态项目 recover 不得接手续跑（phase 不动）"
    );
    let verify_count = store
        .list_issues(&nemesis_board::models::IssueFilter {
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
        .count();
    assert_eq!(verify_count, 0, "终态项目不得补建集成验证单");
}

/// BUG-20261221-023 回归锁：裸 std 线程经 [`super::run_in_captured_runtime`]
/// 进入捕获的多线程运行时后，线程体内三生产形态全部可用——
/// `Handle::try_current()`（provider 重载等前件）+ 裸 `tokio::spawn`
/// （local 后端 submit 形态，local_dispatch.rs）+ `block_in_place` +
/// `Handle::block_on`（cluster 基线推送形态，cluster_backend.rs）。
/// 助手若失去 enter()，tokio::spawn 在裸线程上 panic → join Err → 本测试红。
#[test]
fn bug_20261221_023_thread_body_uses_captured_runtime() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<&'static str>();
    // 生产调用点形态：异步上下文内 try_current 捕获（网关 = 多线程运行时）。
    let captured = rt.block_on(async { tokio::runtime::Handle::try_current().ok() });
    assert!(captured.is_some(), "多线程运行时上 try_current 必命中");
    let t = std::thread::Builder::new()
        .name("reqdev-r023-probe".into())
        .spawn(move || {
            super::run_in_captured_runtime(captured.as_ref(), || {
                if tokio::runtime::Handle::try_current().is_ok() {
                    let _ = tx.send("try_current_ok");
                }
                let handle = tokio::runtime::Handle::current();
                // 生产形态③：裸 tokio::spawn（GatewayLocalExecutor::submit）
                let j = tokio::spawn(async { 21 + 21 });
                if handle.block_on(j).ok() == Some(42) {
                    let _ = tx.send("spawn_ok");
                }
                // 生产形态②：block_in_place + block_on（push_dispatch_baseline）
                tokio::task::block_in_place(|| {
                    let v = tokio::runtime::Handle::current().block_on(async { 40 + 2 });
                    if v == 42 {
                        let _ = tx.send("block_in_place_ok");
                    }
                });
            });
        })
        .unwrap();
    t.join().expect("BUG-20261221-023 线程体不得 panic");
    let mut got = Vec::new();
    while let Ok(m) = rx.recv_timeout(std::time::Duration::from_secs(5)) {
        got.push(m);
    }
    assert_eq!(got.len(), 3, "三形态全部上报：{got:?}");
}

/// BUG-20261221-023 None 臂：无捕获运行时（测试构建同步路径等）不 enter，
/// 不碰 tokio 的线程体照常完成。
#[test]
fn bug_20261221_023_none_arm_no_enter() {
    let (tx, rx) = std::sync::mpsc::channel::<&'static str>();
    let t = std::thread::Builder::new()
        .name("reqdev-r023-none".into())
        .spawn(move || {
            super::run_in_captured_runtime(None, || {
                let _ = tx.send("no_rt_done");
            });
        })
        .unwrap();
    t.join().expect("None 臂线程体不得 panic");
    assert_eq!(
        rx.recv_timeout(std::time::Duration::from_secs(5)),
        Ok("no_rt_done")
    );
}
