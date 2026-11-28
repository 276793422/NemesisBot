//! B1.6 全流程自证（计划 §二 B1.6 验收件）：~50 行内存假执行体驱动核心
//! 编排层全链路——拆解（confirm_plan）→ 派发（dispatch_issue_core）→
//! 执行（假体受理即视为执行完成）→ 回灌记账（write_back_board_dispatch）
//! → 评审三态（apply_review_decision：PASS / FAIL→重派 / UNSURE→转人工）
//! → 收口（sync_parent_status 全子落定父单垫升 in_review）。
//!
//! 验收标准（计划原文）：**FakeBackend 不改核心一行跑通全流程 = 抽象无漏**。
//! 核心对执行面的全部接触点只经 `ExecutionBackend` trait（begin/submit/
//! cancel/canonical_target/can_run/status/能力问询）——本测试以 cluster=None
//! 全程驱动，证明编排核心不再硬持集群。
//!
//! 纪律（与 tests.rs 派发夹具同源）：
//! - 全程持 `BACKEND_REGISTRY_TEST_LOCK` + `PLAN_TEST_LOCK`（注册表与
//!   PLAN_CACHE/RUNNING_PLANS 是进程全局，清场注册必须互斥）；
//! - `FlowFakeBackend::can_run` 只认自己声明的节点（并行安全：本测试在
//!   场窗口内，其他测试的 target 探测绝不命中假体）；
//! - 不安装 ledger、不触碰评审/收口 hook（OnceLock first-wins 进程全局，
//!   本测试只断言 store 级效果——hook 捕获面归 B3.4）。

use std::sync::{Arc, Mutex};

use nemesis_board::{Actor, IssueStatus, NewIssue, PlannedSubIssue};

use super::tests::{PLAN_TEST_LOCK, clear_plan_globals};
use super::{
    BACKEND_REGISTRY_TEST_LOCK, BackendAdmission, BackendCandidate, DispatchRequest,
    ExecutionBackend, ReviewDecision, apply_review_decision, clear_execution_backends,
    confirm_plan, dispatch_issue_core, register_execution_backend, write_back_board_dispatch,
};

/// 内存假执行体：声明固定节点池 + 调用面录像（begun/submitted/cancelled）。
/// begin 按序铸造 `{id}-t{N}`；受理即视为执行完成（回灌由测试驱动
/// [`write_back_board_dispatch`]，等价 worker 写回路径）。
struct FlowFakeBackend {
    id: &'static str,
    nodes: Vec<&'static str>,
    fail_begin: bool,
    fail_submit: bool,
    state: Mutex<FakeState>,
}

#[derive(Default)]
struct FakeState {
    begin_seq: usize,
    begun: Vec<String>,
    submitted: Vec<(String, String)>, // (task_id, target)
    cancelled: Vec<(String, String)>, // (task_id, reason)
}

impl FlowFakeBackend {
    fn new(
        id: &'static str,
        nodes: Vec<&'static str>,
        fail_begin: bool,
        fail_submit: bool,
    ) -> Self {
        Self {
            id,
            nodes,
            fail_begin,
            fail_submit,
            state: Mutex::new(FakeState::default()),
        }
    }
}

impl ExecutionBackend for FlowFakeBackend {
    fn id(&self) -> &str {
        self.id
    }

    fn declares(&self) -> Vec<BackendCandidate> {
        self.nodes
            .iter()
            .map(|n| BackendCandidate {
                id: (*n).to_string(),
                name: format!("假节点-{n}"),
                role: "worker".into(),
                tags: vec![],
                capabilities: vec![],
                professions: vec![],
                tier: Some("big".into()),
                runtime_backend: None,
            })
            .collect()
    }

    fn can_run(&self, req: &DispatchRequest) -> Result<bool, String> {
        // 只认自家声明节点：注册表并行安全（探测面零外溢）。
        Ok(self
            .nodes
            .iter()
            .any(|n| req.target.eq_ignore_ascii_case(n)))
    }

    fn max_inflight(&self, _node_id: &str) -> Option<u32> {
        None
    }

    fn supports_file_anchor(&self, _node_id: &str) -> bool {
        true
    }

    fn begin(&self, _req: &DispatchRequest) -> Result<String, String> {
        let mut st = self.state.lock().unwrap();
        if self.fail_begin {
            return Err("begin 失败（假执行体脚本）".into());
        }
        st.begin_seq += 1;
        let id = format!("{}-t{}", self.id, st.begin_seq);
        st.begun.push(id.clone());
        Ok(id)
    }

    fn submit(&self, task_id: &str, req: DispatchRequest) -> Result<BackendAdmission, String> {
        if self.fail_submit {
            return Err("submit 失败（假执行体脚本）".into());
        }
        self.state
            .lock()
            .unwrap()
            .submitted
            .push((task_id.to_string(), req.target.clone()));
        Ok(BackendAdmission {
            canonical_worker: req.target,
            baseline_commit: None,
        })
    }

    fn cancel(&self, task_id: &str, reason: &str) -> Result<bool, String> {
        let mut st = self.state.lock().unwrap();
        let hit = st.begun.iter().any(|t| t == task_id);
        st.cancelled.push((task_id.to_string(), reason.to_string()));
        Ok(hit)
    }

    fn status(&self) -> Result<(), String> {
        Ok(())
    }
}

fn make_store(tag: &str) -> (Arc<nemesis_board::BoardStore>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("nmb-fake-flow-{}-{tag}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let store =
        Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    (store, dir)
}

/// 全流程自证（正向三态评审 + 负例受理两段失败语义）。
#[tokio::test]
async fn fake_backend_drives_full_flow_dispatch_writeback_review_settle() {
    let _registry_serial = BACKEND_REGISTRY_TEST_LOCK.lock().await;
    let _serial = PLAN_TEST_LOCK.lock().await;
    clear_plan_globals();
    clear_execution_backends();

    let ok = Arc::new(FlowFakeBackend::new(
        "fake",
        vec!["fake-node"],
        false,
        false,
    ));
    let bad_begin = Arc::new(FlowFakeBackend::new(
        "fake-begin-fail",
        vec!["fake-begin-fail-node"],
        true,
        false,
    ));
    let bad_submit = Arc::new(FlowFakeBackend::new(
        "fake-submit-fail",
        vec!["fake-submit-fail-node"],
        false,
        true,
    ));
    register_execution_backend(ok.clone() as Arc<dyn ExecutionBackend>);
    register_execution_backend(bad_begin.clone() as Arc<dyn ExecutionBackend>);
    register_execution_backend(bad_submit.clone() as Arc<dyn ExecutionBackend>);

    let (store, dir) = make_store("flow");
    let actor = Actor::agent("fake-reviewer");

    // ── 拆解：confirm_plan（cluster=None：自动派发波诚实失败 → ⛔ 评论
    //    留痕、子单留 Backlog——无集群也能拆解是混源形态的合法面）。
    let parent = store
        .create_issue(NewIssue {
            title: "混源全流程自证父单".into(),
            description: "FakeBackend 全流程自证载体（B1.6）".into(),
            creator: actor.clone(),
            ..Default::default()
        })
        .expect("父单落库");
    let subs: Vec<PlannedSubIssue> = (0..3)
        .map(|i| PlannedSubIssue {
            title: format!("子单{i}：交付一段固定文本"),
            description: format!("子单{i}描述（依赖前一子单）"),
            acceptance_criteria: "交付文本包含 DONE-MARKER".to_string(),
            depends_on: if i > 0 { vec![i - 1] } else { vec![] },
            ..Default::default()
        })
        .collect();
    let out = confirm_plan(
        &store,
        &[],
        &|_: &str| None::<std::sync::Arc<dyn nemesis_workflow_core::backend::ExecutionBackend>>,
        &parent,
        subs,
        &actor,
        &[],
    )
    .expect("拆解落库");
    assert_eq!(out["created"].as_array().map(|a| a.len()), Some(3));
    assert_eq!(
        out["dispatched"].as_u64(),
        Some(0),
        "候选池空 拆解波不派发（诚实失败留痕）"
    );
    let ids: Vec<i64> = out["created"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_i64().expect("子单 id"))
        .collect();
    assert_eq!(ids.len(), 3);
    for &sid in &ids {
        assert_eq!(store.get_issue(sid).unwrap().status, IssueStatus::Backlog);
    }

    // 派发单步：显式 target 走注册表假执行体（cluster=None 全程）。
    // 断言：受理两段成功 → 行 dispatched + 代际号 + InProgress + 指派回填。
    let dispatch_one = |sid: i64| -> (String, i64) {
        let out = dispatch_issue_core(&store, None, sid, "fake-node", &actor, None)
            .expect("假执行体派发成功");
        let task_id = out["task_id"].as_str().unwrap().to_string();
        let issue = store.get_issue(sid).unwrap();
        assert_eq!(issue.status, IssueStatus::InProgress);
        assert_eq!(issue.assignee_id.as_deref(), Some("fake-node"));
        let row = store.get_dispatch(&task_id).unwrap().expect("派发行");
        assert_eq!(row.state, nemesis_board::models::dispatch_state::DISPATCHED);
        (task_id, row.generation)
    };

    // ── 子单0：派发 → 回灌（漏斗①臂）→ 评审 PASS → done。
    let (t0, g0) = dispatch_one(ids[0]);
    let outcome = write_back_board_dispatch(
        &Some(store.clone()),
        &dir,
        &t0,
        "done",
        "子单0交付：DONE-MARKER",
        "",
        Some(g0),
    );
    assert!(outcome.is_board_task, "看板任务写回路由成立");
    assert_eq!(outcome.issue_for_review, Some(ids[0]));
    assert!(outcome.settled);
    assert_eq!(
        store.get_issue(ids[0]).unwrap().status,
        IssueStatus::InReview
    );
    assert!(
        store
            .list_comments(ids[0])
            .unwrap()
            .iter()
            .any(|cm| cm.content.contains("✅ worker 汇报完成")),
        "回灌落 worker 交付评论"
    );
    apply_review_decision(
        &store,
        ids[0],
        &actor,
        "pass",
        ReviewDecision::Accept {
            reasons: vec!["交付文本命中 DONE-MARKER 锚点".into()],
        },
    )
    .expect("PASS 落定");
    assert_eq!(store.get_issue(ids[0]).unwrap().status, IssueStatus::Done);

    // ── 子单1：派发 → 回灌 → 评审 FAIL（打回 in_progress）→ 重派
    //    （第二轮：代际号 1）→ 回灌 → PASS → done。
    let (t1, g1) = dispatch_one(ids[1]);
    assert_eq!(g1, 0, "首派代际号 0");
    let outcome = write_back_board_dispatch(
        &Some(store.clone()),
        &dir,
        &t1,
        "done",
        "子单1交付（缺锚点）",
        "",
        Some(g1),
    );
    assert_eq!(outcome.issue_for_review, Some(ids[1]));
    apply_review_decision(
        &store,
        ids[1],
        &actor,
        "fail",
        ReviewDecision::Fail {
            reason: "交付缺 DONE-MARKER 锚点命中".into(),
        },
    )
    .expect("FAIL 打回");
    assert_eq!(
        store.get_issue(ids[1]).unwrap().status,
        IssueStatus::InProgress
    );
    assert!(
        store
            .list_comments(ids[1])
            .unwrap()
            .iter()
            .any(|cm| cm.content.contains("⛔ 验收未通过")),
        "FAIL 落 ⛔ 评审评论"
    );
    let (t1b, g1b) = dispatch_one(ids[1]);
    assert_ne!(t1b, t1, "重派铸新 task_id");
    assert_eq!(g1b, 1, "重派代际号递增");
    let outcome = write_back_board_dispatch(
        &Some(store.clone()),
        &dir,
        &t1b,
        "done",
        "子单1重交付：DONE-MARKER",
        "",
        Some(g1b),
    );
    assert_eq!(outcome.issue_for_review, Some(ids[1]));
    apply_review_decision(
        &store,
        ids[1],
        &actor,
        "pass",
        ReviewDecision::Accept {
            reasons: vec!["重交付命中 DONE-MARKER".into()],
        },
    )
    .expect("重派 PASS 落定");
    assert_eq!(store.get_issue(ids[1]).unwrap().status, IssueStatus::Done);

    // ── 子单2：派发 → 回灌 → 评审 UNSURE（转人工，保持 in_review）→
    //    人工兜底 PASS → done。
    let (t2, g2) = dispatch_one(ids[2]);
    let outcome = write_back_board_dispatch(
        &Some(store.clone()),
        &dir,
        &t2,
        "done",
        "子单2交付：DONE-MARKER",
        "",
        Some(g2),
    );
    assert_eq!(outcome.issue_for_review, Some(ids[2]));
    apply_review_decision(
        &store,
        ids[2],
        &actor,
        "unsure",
        ReviewDecision::Escalate {
            reason: "证据不足需人工裁决".into(),
        },
    )
    .expect("UNSURE 转人工");
    assert_eq!(
        store.get_issue(ids[2]).unwrap().status,
        IssueStatus::InReview
    );
    assert!(
        store
            .list_comments(ids[2])
            .unwrap()
            .iter()
            .any(|cm| cm.content.contains("⚠ 验收无法自动裁决")),
        "UNSURE 落 ⚠ 转人工评论"
    );
    apply_review_decision(
        &store,
        ids[2],
        &actor,
        "pass",
        ReviewDecision::Accept { reasons: vec![] },
    )
    .expect("人工兜底 PASS");
    assert_eq!(store.get_issue(ids[2]).unwrap().status, IssueStatus::Done);

    // ── 收口：全子单落定 → FINISH 谓词零缺口 → 父单垫升 in_review
    //    （backlog → in_progress → in_review 两段垫升，cascade 同源）。
    assert_eq!(
        store.get_issue(parent.id).unwrap().status,
        IssueStatus::InReview,
        "父单收口联动（Accept 臂 sync_parent_status）"
    );

    // ── 负例①：begin Err = 未受理（无派发行、状态不动、无簿记可收）。
    let bad1 = store
        .create_issue(NewIssue {
            title: "begin 失败负例单".into(),
            creator: actor.clone(),
            ..Default::default()
        })
        .unwrap();
    let e = dispatch_issue_core(&store, None, bad1.id, "fake-begin-fail-node", &actor, None)
        .expect_err("begin Err 诚实上抛");
    assert!(e.contains("begin 失败"), "{e}");
    assert!(store.list_dispatches(bad1.id).unwrap().is_empty());
    assert_eq!(
        store.get_issue(bad1.id).unwrap().status,
        IssueStatus::Backlog
    );

    // ── 负例②：submit Err = 漏斗②收账（行 failed + 回退 Backlog +
    //    ⛔ SEND_FAILURE_MARK 评论；submit 臂不取消远端——任务从未开始）。
    let bad2 = store
        .create_issue(NewIssue {
            title: "submit 失败负例单".into(),
            creator: actor.clone(),
            ..Default::default()
        })
        .unwrap();
    let e2 = dispatch_issue_core(&store, None, bad2.id, "fake-submit-fail-node", &actor, None)
        .expect_err("submit Err → 发车失败文案");
    assert!(e2.contains("发车失败"), "{e2}");
    let rows = store.list_dispatches(bad2.id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].state, nemesis_board::models::dispatch_state::FAILED);
    assert_eq!(
        store.get_issue(bad2.id).unwrap().status,
        IssueStatus::Backlog
    );
    assert!(
        store
            .list_comments(bad2.id)
            .unwrap()
            .iter()
            .any(|cm| cm.content.contains(nemesis_board::SEND_FAILURE_MARK)),
        "⛔ 送达失败标记评论在场（sweep 重试候选）"
    );
    assert!(
        bad_submit.state.lock().unwrap().cancelled.is_empty(),
        "submit Err 臂不取消远端任务（从未开始，无 task 可叫停）"
    );

    // 清场：注册表恢复空态（锁仍在持，并行测试解锁后见干净注册表）。
    clear_execution_backends();
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
