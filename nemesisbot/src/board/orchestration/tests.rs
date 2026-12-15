//! 框架层回归锁：注册表双向钉死（PROJECT_TYPES ↔ FLOWS，加类型忘加流程 /
//! 加流程忘加类型当场红）、未知/空类型回落、分派 panic 隔离、录像假流程
//! 重入（挂点契约规则 3/5）、散单零编排。

use super::*;

/// 值域清单来源（registry 双向锁）。
use nemesis_board::PROJECT_TYPES;

/// 录像假流程：记录挂点触发次序（测试用，不进 FLOWS——录像体经
/// `dispatch_hook` 的 trait object 分派走全链路）。
struct RecordingFlow {
    calls: std::sync::Mutex<Vec<&'static str>>,
}

impl ProjectOrchestration for RecordingFlow {
    fn project_type(&self) -> &'static str {
        "recording-test"
    }
    fn on_created(&self, _deps: &BoardReviewDeps, _project_id: i64) {
        self.calls.lock().unwrap().push("on_created");
    }
    fn before_plan(
        &self,
        _store: &Arc<nemesis_board::BoardStore>,
        _issue: &nemesis_board::Issue,
    ) -> Result<PlanGate, String> {
        self.calls.lock().unwrap().push("before_plan");
        Ok(PlanGate::Proceed)
    }
    fn on_subtasks_complete(&self, _deps: &BoardReviewDeps, _project_id: i64) {
        self.calls.lock().unwrap().push("on_subtasks_complete");
    }
    fn recover(&self, _deps: &BoardReviewDeps) {
        self.calls.lock().unwrap().push("recover");
    }
    fn on_touchpoint_resolved(
        &self,
        _deps: &BoardReviewDeps,
        _project_id: i64,
        _issue_id: i64,
        _touchpoint_id: i64,
        _kind: nemesis_board::models::TouchpointKind,
        _action: &str,
        _human_input: &str,
    ) {
        self.calls.lock().unwrap().push("on_touchpoint_resolved");
    }
    fn on_plan_dispatched(
        &self,
        _store: &Arc<nemesis_board::BoardStore>,
        _project_id: i64,
        _sub_count: usize,
    ) {
        self.calls.lock().unwrap().push("on_plan_dispatched");
    }
    fn on_project_pass(&self, _store: &Arc<nemesis_board::BoardStore>, _project_id: i64) {
        self.calls.lock().unwrap().push("on_project_pass");
    }
    fn on_project_auto_pass(
        &self,
        _deps: &BoardReviewDeps,
        _project_id: i64,
        _pass_note: &str,
    ) -> bool {
        self.calls.lock().unwrap().push("on_project_auto_pass");
        false
    }
}

/// BoardReviewDeps 测试桩（archive_ingest/tests.rs 同款构造，最小形态）。
fn make_stub_deps() -> BoardReviewDeps {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(
        nemesis_board::BoardStore::open(&dir.path().join("board.db"), "NB").unwrap(),
    );
    let cluster = std::sync::Arc::new(nemesis_cluster::cluster::Cluster::new(
        nemesis_cluster::types::ClusterConfig {
            node_id: "orch-test".to_string(),
            bind_address: "127.0.0.1:0".to_string(),
            peers: vec![],
            node_name: String::new(),
        },
    ));
    crate::board::review::BoardReviewDeps {
        store,
        workspace: dir.path().to_path_buf(),
        home: dir.path().to_path_buf(),
        moderator_loop: std::sync::Arc::new(parking_lot::RwLock::new(None)),
        identity: std::sync::Arc::new(crate::board::review::ClusterNodeIdentity(cluster.clone())),
        cluster,
        estop: std::sync::Arc::new(nemesis_agent::estop::EstopState::new()),
        estop_parked: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        selfcheck: crate::board::review::SelfcheckRegistry::new(),
        playtest: crate::board::review::PlaytestRegistry::new(),
        #[cfg(feature = "security")]
        security_slot: None,
    }
}

/// 注册表双向钉死：PROJECT_TYPES 每个值都能查到流程且
/// `flow.project_type() == 值`；流程表每个条目的类型值都在 PROJECT_TYPES 里。
/// **加类型忘加流程、加流程忘加类型，本测试当场红。**
#[test]
fn registry_bidirectional_lock() {
    for t in PROJECT_TYPES {
        let f = orchestration_for(t);
        assert_eq!(f.project_type(), *t, "PROJECT_TYPES 值 {t} 查不到对应流程");
    }
    for (t, f) in FLOWS {
        assert!(
            PROJECT_TYPES.contains(t),
            "FLOWS 条目 {t} 不在 PROJECT_TYPES 值域内"
        );
        assert_eq!(f.project_type(), *t);
    }
}

/// 未知/空类型宽容落项目开发（与 store 读路径同口径——纵深防御语义钉死）。
#[test]
fn unknown_and_empty_type_fall_back_to_project_dev() {
    assert_eq!(
        orchestration_for("nonexistent-flow").project_type(),
        nemesis_board::PROJECT_TYPE_PROJECT_DEV
    );
    assert_eq!(
        orchestration_for("").project_type(),
        nemesis_board::PROJECT_TYPE_PROJECT_DEV
    );
}

/// 按项目取流程：真实 store 上 project-dev 项目查到项目开发；项目行读不到
/// 回落项目开发（现行为）。
#[test]
fn flow_for_project_reads_store_and_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(
        nemesis_board::BoardStore::open(&dir.path().join("board.db"), "NB").unwrap(),
    );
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
    assert_eq!(
        flow_for_project(&store, project.id).project_type(),
        nemesis_board::PROJECT_TYPE_PROJECT_DEV
    );
    // 项目行不存在 → 回落（不炸）。
    assert_eq!(
        flow_for_project(&store, i64::MAX).project_type(),
        nemesis_board::PROJECT_TYPE_PROJECT_DEV
    );
}

/// 按单据取流程：项目单查到；散单（project_id=None）→ None（零编排）。
#[test]
fn flow_for_issue_scattered_issue_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(
        nemesis_board::BoardStore::open(&dir.path().join("board.db"), "NB").unwrap(),
    );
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
    let in_project = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "in project".into(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .unwrap();
    let scattered = store
        .create_issue(nemesis_board::models::NewIssue {
            title: "scattered".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(flow_for_issue(&store, &in_project).is_some());
    assert!(flow_for_issue(&store, &scattered).is_none());
}

/// 分派 panic 隔离：挂点 panic 不外溢（调用方拿到 Err + error 日志，进程/
/// 任务存活）；正常挂点 Ok。
#[test]
fn dispatch_hook_isolates_panic() {
    let r = dispatch_hook("test_panic", 1, || panic!("boom-string"));
    assert!(r.is_err(), "panic 必须转 Err 不外溢");
    let r = dispatch_hook("test_panic_owned", 1, || panic!("{}", "boom-formatted"));
    assert!(r.is_err(), "String 载荷 panic 同样接住");
    let r = dispatch_hook("test_opaque", 1, || std::panic::panic_any(42_i32));
    assert!(r.is_err(), "非字符串载荷落 opaque panic 诚实兜底");
    let r = dispatch_hook("test_ok", 2, || {});
    assert!(r.is_ok());
}

/// 录像假流程重入（规则 3 幂等可重入 + 规则 5 panic 隔离联动）：同一挂点
/// 重复触发两次（重放/周期 sweep 形态）都送达实现；中间夹一次 panic 分派
/// 不影响下一次送达。trait 端到端走 trait object 分派。
#[test]
fn recording_flow_reentry_through_dispatch() {
    let flow = RecordingFlow {
        calls: std::sync::Mutex::new(Vec::new()),
    };
    let dyn_ref: &dyn ProjectOrchestration = &flow;
    let deps = make_stub_deps();

    // 第一次触发：正常送达（录像体记录）。
    let r1 = dispatch_hook("on_subtasks_complete", 7, || {
        dyn_ref.on_subtasks_complete(&deps, 7)
    });
    assert!(r1.is_ok());
    // 中间夹一次 panic 分派：被隔离（Err），不污染流程体。
    let r2 = dispatch_hook("on_subtasks_complete", 7, || panic!("mid panic"));
    assert!(r2.is_err());
    // 第二次触发（重入）：照常送达（重放/周期 sweep 形态）。
    let r3 = dispatch_hook("on_subtasks_complete", 7, || {
        dyn_ref.on_subtasks_complete(&deps, 7)
    });
    assert!(r3.is_ok());

    let got = flow.calls.lock().unwrap();
    assert_eq!(
        got.len(),
        2,
        "两次触发都应送达录像体，panic 那次不记——实际: {got:?}"
    );
    assert_eq!(got[0], "on_subtasks_complete");
    assert_eq!(got[1], "on_subtasks_complete");
}

/// 带布尔返回值的挂点分派语义（挂点⑧ 双层验收接管点）：true 直通（接管 =
/// 引擎跳过直收）/ false 直通（不接管 = 引擎默认直收）/ **panic → false**
///（收口不被流程 panic 卡死，失败面回引擎既有直收语义——与 dispatch_hook
/// 「panic 后该次动作不发生」同口径）。
#[test]
fn dispatch_hook_taking_over_semantics() {
    let r = dispatch_hook_taking_over("on_project_auto_pass", 1, || true);
    assert!(r, "true 必须直通（流程接管，引擎跳过直收）");
    let r = dispatch_hook_taking_over("on_project_auto_pass", 1, || false);
    assert!(!r, "false 必须直通（不接管，引擎默认直收）");
    let r = dispatch_hook_taking_over("on_project_auto_pass", 1, || panic!("flow panic"));
    assert!(
        !r,
        "panic 必须落 false（不接管 = 引擎默认直收，收口不被卡死）"
    );
    let r = dispatch_hook_taking_over("on_project_auto_pass", 1, || std::panic::panic_any(7_i32));
    assert!(!r, "非字符串载荷 panic 同样落 false");
}
