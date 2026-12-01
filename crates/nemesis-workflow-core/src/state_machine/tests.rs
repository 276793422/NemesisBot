//! B3.1 状态机转移矩阵（fake 驱动确定性测试，秒级零网关零 LLM 零集群）。
//!
//! 三层：
//! ① 纯谓词面 7×7=49 对穷举（含 self 对）——对照显式期望表逐对断言
//!    `can_transition` + `validate_transition` 双面，并钉合法对总数（表
//!    变更必须过这里）；
//! ② store 实路面——真实临时 BoardStore 上转移被谓词闸住/放行、终态
//!    吸收性、cancelled 唯一 reopen 出口；
//! ③ 编排侧派发里程碑联动（core 消费视角）——FakeBackend 驱动
//!    `dispatch_issue_core` 全链（Backlog→InProgress + dispatched 里程碑
//!    在途占用 + 项目首派联动）+ 停车场父单受阻联动三态。

use std::sync::Arc;

use nemesis_board::IssueStatus;
use nemesis_board::models::NewIssue;
use nemesis_board::models::dispatch_state;
use nemesis_board::store::BoardStore;

use crate::backend::{BackendAdmission, BackendCandidate, DispatchRequest, ExecutionBackend};
use crate::cascade::link_project_on_dispatch;
use crate::dispatch::{dispatch_issue_core, mark_parent_blocked_if_stalled};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir =
        std::env::temp_dir().join(format!("nemesis-core-smtest-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn test_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

fn new_issue(store: &BoardStore, title: &str) -> nemesis_board::Issue {
    let i = store
        .create_issue(NewIssue {
            title: title.into(),
            ..Default::default()
        })
        .expect("create issue");
    store
        .set_issue_execution(
            i.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（集群路径夹具；默认档=本地）")
}

/// 远端臂假执行体（backend/tests.rs 同形子集）：声明 node-a，受理两段
/// 恒成功，file 锚点支持恒真。
struct MilestoneFakeBackend;

impl ExecutionBackend for MilestoneFakeBackend {
    fn id(&self) -> &str {
        "fake-milestone"
    }

    fn declares(&self) -> Vec<BackendCandidate> {
        vec![BackendCandidate {
            id: "node-a".into(),
            name: "Node-A".into(),
            role: "worker".into(),
            tags: vec![],
            capabilities: vec![],
            professions: vec![],
            tier: Some("big".into()),
            runtime_backend: None,
        }]
    }

    fn can_run(&self, _req: &DispatchRequest) -> Result<bool, String> {
        Ok(true)
    }

    fn max_inflight(&self, _node_id: &str) -> Option<u32> {
        None
    }

    fn supports_file_anchor(&self, _node_id: &str) -> bool {
        true
    }

    fn begin(&self, _req: &DispatchRequest) -> Result<String, String> {
        Ok("fake-milestone-t1".into())
    }

    fn submit(&self, _task_id: &str, req: DispatchRequest) -> Result<BackendAdmission, String> {
        Ok(BackendAdmission {
            canonical_worker: req.target,
            baseline_commit: None,
        })
    }

    fn cancel(&self, _task_id: &str, _reason: &str) -> Result<bool, String> {
        Ok(true)
    }

    fn status(&self) -> Result<(), String> {
        Ok(())
    }
}

fn actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("b31-test")
}

// ---------------------------------------------------------------------------
// ① 纯谓词面：49 对穷举
// ---------------------------------------------------------------------------

/// 显式合法转移表（对照 nemesis-board state_machine 注释逐行誊抄——
/// 这里是消费视角的第二份记录，board 表变更时本表必须同步、穷举数
/// 断言会强制对账）。
fn legal_targets(from: IssueStatus) -> &'static [IssueStatus] {
    use IssueStatus::*;
    match from {
        Backlog => &[Todo, InProgress, Done, Blocked, Cancelled],
        Todo => &[InProgress, Done, Blocked, Cancelled],
        InProgress => &[InReview, Done, Blocked, Cancelled],
        InReview => &[InProgress, Done, Blocked, Cancelled],
        Blocked => &[Todo, InProgress, Cancelled],
        // cancelled 唯一终态出口 = backlog（reopen）。
        Cancelled => &[Backlog],
        // done 吸收态：无出口。
        Done => &[],
    }
}

fn all_states() -> [IssueStatus; 7] {
    use IssueStatus::*;
    [
        Backlog, Todo, InProgress, InReview, Done, Blocked, Cancelled,
    ]
}

#[test]
fn 转移矩阵_49对穷举_合法非法双面() {
    let mut legal_total = 0usize;
    for from in all_states() {
        let targets = legal_targets(from);
        for to in all_states() {
            let expected_legal = targets.contains(&to);
            assert_eq!(
                nemesis_board::state_machine::can_transition(from, to),
                expected_legal,
                "can_transition {from} → {to} 与期望表不符"
            );
            let validated = nemesis_board::state_machine::validate_transition(from, to);
            assert_eq!(
                validated.is_ok(),
                expected_legal,
                "validate_transition {from} → {to} 与期望表不符（{validated:?}）"
            );
            if expected_legal {
                legal_total += 1;
            }
        }
    }
    // 合法对总数钉死：5+4+4+4+3+1+0 = 21（self 对恒非法，7×7=49 对
    // 其余 28 对全非法）。表变更必须显式过本断言。
    assert_eq!(legal_total, 21, "合法转移对总数变化 = 状态机表变更");
}

#[test]
fn 非法转移报错文案面() {
    for from in all_states() {
        for to in all_states() {
            if legal_targets(from).contains(&to) {
                continue;
            }
            let err = nemesis_board::state_machine::validate_transition(from, to)
                .expect_err("非法对必须 Err");
            if from == to {
                assert!(err.contains("已处于"), "self 转移文案应含「已处于」：{err}");
            } else {
                assert!(
                    err.contains("非法状态转移") && err.contains("可转移到"),
                    "跨态拒绝文案应含「非法状态转移」+「可转移到」提示：{err}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// ② store 实路面
// ---------------------------------------------------------------------------

#[test]
fn store_实路_非法拒合法通_终态吸收_reopen出口() {
    let store = test_store("store-path");
    let actor = actor();

    // 非法跨级跳转被 store 转移面拒（谓词闸在 store 层生效）。
    let issue = new_issue(&store, "非法转移拒");
    assert!(
        store
            .transition_issue(issue.id, IssueStatus::InReview, &actor)
            .is_err()
    );
    assert_eq!(
        store.get_issue(issue.id).unwrap().status,
        IssueStatus::Backlog,
        "被拒转移不得落库"
    );

    // 合法链：Backlog→Todo→InProgress→InReview（写回里程碑）→Done（验收
    // 里程碑）逐步放行，读回一致。
    store
        .transition_issue(issue.id, IssueStatus::Todo, &actor)
        .expect("Backlog→Todo");
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &actor)
        .expect("Todo→InProgress");
    store
        .transition_issue(issue.id, IssueStatus::InReview, &actor)
        .expect("InProgress→InReview（写回里程碑）");
    store
        .transition_issue(issue.id, IssueStatus::Done, &actor)
        .expect("InReview→Done（验收里程碑）");
    assert_eq!(store.get_issue(issue.id).unwrap().status, IssueStatus::Done);

    // done 吸收性在 store 层同样成立：任何出口都被拒。
    for to in all_states() {
        if to == IssueStatus::Done {
            continue;
        }
        assert!(
            store.transition_issue(issue.id, to, &actor).is_err(),
            "done → {to} 必须被 store 拒（吸收态）"
        );
    }

    // cancelled 唯一终态出口 = backlog（reopen）；其余出口 store 拒。
    let cancelled = new_issue(&store, "reopen出口");
    store
        .transition_issue(cancelled.id, IssueStatus::Cancelled, &actor)
        .expect("Backlog→Cancelled");
    assert!(
        store
            .transition_issue(cancelled.id, IssueStatus::Todo, &actor)
            .is_err(),
        "cancelled → todo 必须被拒"
    );
    store
        .transition_issue(cancelled.id, IssueStatus::Backlog, &actor)
        .expect("cancelled → backlog（reopen 唯一出口）");
    assert_eq!(
        store.get_issue(cancelled.id).unwrap().status,
        IssueStatus::Backlog
    );
}

// ---------------------------------------------------------------------------
// ③ 编排侧派发里程碑联动
// ---------------------------------------------------------------------------

#[test]
fn 派发里程碑_backlog推进_in_progress_在途占用_重复派发拒绝() {
    let store = test_store("dispatch-milestone");
    let issue = new_issue(&store, "里程碑单");

    assert_eq!(issue.status, IssueStatus::Backlog);
    dispatch_issue_core(
        &store,
        Some(Arc::new(MilestoneFakeBackend)),
        issue.id,
        "node-a",
        &actor(),
        None,
    )
    .expect("FakeBackend 派发应成功");

    // 状态推进：Backlog → in_progress（派发第 3 步状态转移）。
    assert_eq!(
        store.get_issue(issue.id).unwrap().status,
        IssueStatus::InProgress
    );
    // dispatched 里程碑：在途派发占用生效。
    assert!(
        store.has_active_dispatch(issue.id).unwrap(),
        "派发后应有在途记录"
    );
    let records = store.list_dispatches(issue.id).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].state, dispatch_state::DISPATCHED);
    assert_eq!(records[0].worker_id, "node-a");
    assert_eq!(records[0].generation, 0, "首派代际 0");

    // 重复在途：dispatched 里程碑占用 → 二次派发被拒（该单一个在途）。
    let second = dispatch_issue_core(
        &store,
        Some(Arc::new(MilestoneFakeBackend)),
        issue.id,
        "node-a",
        &actor(),
        None,
    );
    assert!(second.is_err(), "重复在途派发必须被拒");
    let records_after = store.list_dispatches(issue.id).unwrap();
    assert_eq!(records_after.len(), 1, "被拒的二次派发不得留幽灵派发行");
}

#[test]
fn 项目首派联动_active推进_in_progress_重复联动no_op() {
    let store = test_store("project-linkage");
    let lead = actor();
    let project = store
        .create_project(
            "联动项目",
            "d",
            Some(&lead),
            "📦",
            "完成即收",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("create project");
    assert_eq!(
        nemesis_board::models::ProjectStatus::from_str(&project.status),
        Some(nemesis_board::models::ProjectStatus::Active)
    );

    let issue = store
        .create_issue(NewIssue {
            title: "项目绑定单".into(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .expect("create issue");
    let issue = store
        .set_issue_execution(
            issue.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（显式覆盖项目档=本地默认）");

    dispatch_issue_core(
        &store,
        Some(Arc::new(MilestoneFakeBackend)),
        issue.id,
        "node-a",
        &actor(),
        None,
    )
    .expect("派发应成功");

    // 首派联动：项目 active → in_progress（dispatch_issue_core 内部级联）。
    let after = store.get_project(project.id).unwrap();
    assert_eq!(
        nemesis_board::models::ProjectStatus::from_str(&after.status),
        Some(nemesis_board::models::ProjectStatus::InProgress),
        "首派应把 active 项目推进 in_progress"
    );

    // 再联动 no-op：已 in_progress 不回跳不重复推进。
    link_project_on_dispatch(&store, Some(project.id));
    let again = store.get_project(project.id).unwrap();
    assert_eq!(
        nemesis_board::models::ProjectStatus::from_str(&again.status),
        Some(nemesis_board::models::ProjectStatus::InProgress)
    );

    // 绑定缺失/None：no-op 不炸。
    link_project_on_dispatch(&store, None);
    link_project_on_dispatch(&store, Some(i64::MAX));
}

#[test]
fn 父单受阻联动_全未启动转blocked_有在途或已动让位() {
    let store = test_store("parent-blocked");
    let actor = actor();

    // 场景一：父单 Backlog + 子单全未启动（无在途）→ 停车场子单触发
    // 父单转 Blocked + ⏸ 系统评论。
    let parent = new_issue(&store, "受阻父单");
    let c1 = store
        .create_issue(NewIssue {
            title: "子一".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    let _c2 = store
        .create_issue(NewIssue {
            title: "子二".into(),
            parent_issue_id: Some(parent.id),
            ..Default::default()
        })
        .unwrap();
    mark_parent_blocked_if_stalled(&store, &c1, &actor);
    let parent_after = store.get_issue(parent.id).unwrap();
    assert_eq!(parent_after.status, IssueStatus::Blocked);
    assert!(
        store
            .list_comments(parent.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains("⏸")),
        "父单应留 ⏸ 受阻系统评论"
    );

    // 场景二：有子单已在途派发 → 让位不动（all_unstarted 判定含
    // has_active_dispatch）。
    let parent2 = new_issue(&store, "在途父单");
    let c3 = store
        .create_issue(NewIssue {
            title: "在途子".into(),
            parent_issue_id: Some(parent2.id),
            ..Default::default()
        })
        .unwrap();
    store
        .set_issue_execution(
            c3.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor,
        )
        .unwrap();
    let _c4 = store
        .create_issue(NewIssue {
            title: "未启子".into(),
            parent_issue_id: Some(parent2.id),
            ..Default::default()
        })
        .unwrap();
    dispatch_issue_core(
        &store,
        Some(Arc::new(MilestoneFakeBackend)),
        c3.id,
        "node-a",
        &actor,
        None,
    )
    .expect("在途子派发应成功");
    mark_parent_blocked_if_stalled(&store, &_c4, &actor);
    assert_eq!(
        store.get_issue(parent2.id).unwrap().status,
        IssueStatus::Backlog,
        "存在在途子单时父单不得转 Blocked"
    );

    // 场景三：子单已被人工推进（in_progress 非未启动态）→ 让位不动。
    let parent3 = new_issue(&store, "已动父单");
    let c5 = store
        .create_issue(NewIssue {
            title: "人工推进子".into(),
            parent_issue_id: Some(parent3.id),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(c5.id, IssueStatus::InProgress, &actor)
        .unwrap();
    mark_parent_blocked_if_stalled(&store, &c5, &actor);
    assert_eq!(
        store.get_issue(parent3.id).unwrap().status,
        IssueStatus::Backlog,
        "子单已开工时父单不得转 Blocked"
    );

    // 场景四：无父单（顶层单）→ 直接返回 no-op。
    let top = new_issue(&store, "顶层单");
    mark_parent_blocked_if_stalled(&store, &top, &actor);
    assert_eq!(
        store.get_issue(top.id).unwrap().status,
        IssueStatus::Backlog
    );
}
