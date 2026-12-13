//! ③ 迁入体三态直测（零漂移锁，计划 §3.8）：旗标开 → 发起评审（spawn
//! fire-and-forget；夹具子单未 done，评审入口竞态防御复核自动跳过——无
//! LLM 无阻塞）；旗标关（缺省 opt-in）→ 提示评论落伞单 + marker 幂等；
//! config 损坏 → fail-closed warn 不炸不落评。另盖 ①/④ 无动作、② 恒
//! 放行、project_type 钉死。

use super::{FLOW, ProjectDevFlow};
use crate::board::orchestration::{PlanGate, ProjectOrchestration};

/// 夹具：tempdir + config.json（可 None）+ store + project + 伞单
///（origin_type="project" 容器单，评论载体首选形态）+ BoardReviewDeps
///（archive_ingest/tests.rs 同款最小构造；moderator None）。
fn make_deps(
    config_json: Option<&str>,
) -> (
    tempfile::TempDir,
    std::sync::Arc<nemesis_board::BoardStore>,
    i64,
    i64,
    crate::board::review::BoardReviewDeps,
) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().to_path_buf();
    if let Some(json) = config_json {
        std::fs::write(home.join("config.json"), json).unwrap();
    }
    let store =
        std::sync::Arc::new(nemesis_board::BoardStore::open(&home.join("board.db"), "NB").unwrap());
    let project = store
        .create_project(
            "p",
            "d",
            None,
            "",
            "",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .unwrap();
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
    let cluster = std::sync::Arc::new(nemesis_cluster::cluster::Cluster::new(
        nemesis_cluster::types::ClusterConfig {
            node_id: "pdv-test".to_string(),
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
    (dir, store, project.id, umbrella.id, deps)
}

/// 旗标开：发起项目收口评审（spawn）且**不**落提示评论（区别于旗标关臂）。
/// spawn 的评审任务因子单未 done（夹具态）走竞态防御复核自动跳过——
/// Ok(false) 分支，无 LLM 无阻塞；让出几轮让它跑完即可。
#[tokio::test]
async fn flag_on_spawns_review_no_hint_comment() {
    let (_dir, store, project_id, umbrella_id, deps) = make_deps(Some(
        r#"{"board":{"auto_review":true,"review":{"auto_close_project":true}}}"#,
    ));
    FLOW.on_subtasks_complete(&deps, project_id);
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    let comments = store.list_comments(umbrella_id).unwrap();
    assert!(
        comments
            .iter()
            .all(|c| !c.content.contains("auto_close_project 未开启")),
        "旗标开臂不发提示评论——实际: {:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
}

/// 旗标关（缺省 opt-in）：提示评论落伞单（origin_type=project 优先载体）；
/// 重入（规则 3）再触发不重复落评——marker 幂等。
#[test]
fn flag_off_hint_comment_and_idempotent() {
    let (_dir, store, project_id, umbrella_id, deps) = make_deps(Some("{}"));
    FLOW.on_subtasks_complete(&deps, project_id);
    let comments = store.list_comments(umbrella_id).unwrap();
    assert_eq!(
        comments.len(),
        1,
        "旗标关应落恰好一条提示评论——实际: {}",
        comments.len()
    );
    assert!(comments[0].content.contains("auto_close_project 未开启"));
    assert!(
        comments[0].content.contains("review.retrigger"),
        "评论指路补救入口"
    );
    // 重入：第二次触发 marker 幂等，不重复落评。
    FLOW.on_subtasks_complete(&deps, project_id);
    let comments = store.list_comments(umbrella_id).unwrap();
    assert_eq!(comments.len(), 1, "marker 幂等：第二次触发不得重复落评");
}

/// config 损坏：fail-closed warn 臂——不炸、不落评、不 spawn。
#[test]
fn broken_config_fail_closed_no_comment_no_panic() {
    let (_dir, store, project_id, umbrella_id, deps) = make_deps(Some("{{{ not json"));
    FLOW.on_subtasks_complete(&deps, project_id);
    assert!(
        store.list_comments(umbrella_id).unwrap().is_empty(),
        "config 读取失败臂不落任何评论"
    );
}

/// ② 恒放行 + ①/④ 无动作 + project_type 钉死（值域漂移锁在框架层 tests.rs，
/// 这里钉 project-dev 自报家门一致）。
#[test]
fn before_plan_proceeds_and_noop_hooks_stay_noop() {
    let (_dir, store, project_id, _umbrella_id, deps) = make_deps(None);
    let issue = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "t".into(),
            project_id: Some(project_id),
            ..Default::default()
        })
        .unwrap();
    assert!(matches!(
        FLOW.before_plan(&store, &issue),
        Ok(PlanGate::Proceed)
    ));
    assert_eq!(
        ProjectDevFlow.project_type(),
        nemesis_board::PROJECT_TYPE_PROJECT_DEV
    );
    // 无动作挂点：调用即表态（不炸即可——语义 = 不做任何事）。
    FLOW.on_created(&deps, project_id);
    FLOW.recover(&deps);
}
