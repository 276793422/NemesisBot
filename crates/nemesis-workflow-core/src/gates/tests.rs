//! B3.2 五闸逐闸负例（fake 驱动确定性测试）：estop / 冲突冻结 / 状态 /
//! 在途占用 / 未确认计划，逐闸独立到达 + 全闸放行正例。
//!
//! 进程级纪律（B2.4 撞库教训同款 writer 侧隔离）：本模块是 core 测试
//! 二进制内 RUNNING_PLANS/PLAN_CACHE 的**唯一写入者**——独占键前缀
//! `b32-`、结尾清理；写入侧 issue id 一律播种 ≥300 高位带（fresh store
//! 读者天然 1~20 低带，数学不相交）。estop 闸按模块设计注记**不在测试
//! 内装配 engaged 探针**（进程级 OnceLock 会冻结全 binary 派发路径）——
//! 判定内核 [`estop_dispatch_frozen`] 纯函数面 + disengaged 探针验证
//! OnceLock 接线与先装优先语义。

use std::sync::Arc;
use std::sync::Mutex;

use nemesis_board::IssueStatus;
use nemesis_board::models::NewIssue;
use nemesis_board::store::BoardStore;

use super::{
    EstopProbe, dispatch_gates, estop_dispatch_frozen, estop_frozen_error, install_board_estop,
};
use crate::backend::{BackendAdmission, BackendCandidate, DispatchRequest, ExecutionBackend};
use crate::plan_chain::{PLAN_CACHE, PlanPreview, RUNNING_PLANS};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-gatetest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

/// 播种 issue id 到 ≥[`ID_FLOOR`] 高位带（写入侧隔离带契约，见模块头）。
fn seeded_store(name: &str) -> (Arc<BoardStore>, nemesis_board::Issue) {
    const ID_FLOOR: i64 = 300;
    let store = open_store(name);
    let mut last = store
        .create_issue(NewIssue {
            title: "id-band seed".into(),
            ..Default::default()
        })
        .expect("seed issue");
    while last.id < ID_FLOOR {
        last = store
            .create_issue(NewIssue {
                title: format!("id-band filler #{}", last.id),
                ..Default::default()
            })
            .expect("seed filler issue");
    }
    (store.clone(), last)
}

fn actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("b32-test")
}

/// 闸四/正例驱动用的假执行体（state_machine::tests 同形子集）。
struct GatesFakeBackend;

impl ExecutionBackend for GatesFakeBackend {
    fn id(&self) -> &str {
        "fake-gates"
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
        Ok("fake-gates-t1".into())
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

// ---------------------------------------------------------------------------
// 闸一：estop（纯函数内核 + 接线语义；engaged 探针禁装配，见模块头）
// ---------------------------------------------------------------------------

struct Probe(bool);

impl EstopProbe for Probe {
    fn is_engaged(&self) -> bool {
        self.0
    }
}

#[test]
fn 闸一_estop_判定内核与接线语义() {
    // 判定内核三态：缺席 = 不冻结（等价旧无闸行为）。
    assert!(!estop_dispatch_frozen(None));
    assert!(!estop_dispatch_frozen(Some(
        &Probe(false) as &dyn EstopProbe
    )));
    assert!(estop_dispatch_frozen(Some(&Probe(true) as &dyn EstopProbe)));

    // 文案面（EST 族统一出口）。
    let text = estop_frozen_error();
    assert!(text.contains("急停（estop）生效中"), "{text}");
    assert!(text.contains("estop --release"), "{text}");

    // OnceLock 接线：先装优先（本测试 binary 的 BOARD_ESTOP 尚未装配——
    // 首装成功；重复装配被拒）。disengaged 探针对全 binary 零冻结效应。
    assert!(install_board_estop(Arc::new(Probe(false))), "首装必须成功");
    assert!(!install_board_estop(Arc::new(Probe(true))), "重复装配被拒");
    // 装配的是 disengaged 探针：全局判定必须仍为 false（不冻结任何
    // 并行测试的派发路径）。
    assert!(
        !super::board_estop_engaged(),
        "disengaged 探针装配后不得冻结"
    );
}

// ---------------------------------------------------------------------------
// 闸二：冲突冻结
// ---------------------------------------------------------------------------

#[test]
fn 闸二_冲突冻结_冻结拒_解冻放行() {
    let store = open_store("conflict-gate");
    let project = store
        .create_project(
            "冻结项目",
            "d",
            Some(&actor()),
            "📦",
            "完成即收",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("create project");
    let issue = store
        .create_issue(NewIssue {
            title: "冻结单".into(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .expect("create issue");

    // 冻结中：诚实拒绝，文案点名项目与唯一解冻路径。
    store
        .set_project_conflict_frozen(project.id, true)
        .expect("freeze project");
    let err = dispatch_gates(&store, issue.id).expect_err("冻结中必须拒派");
    assert!(err.contains("冲突冻结中"), "{err}");
    assert!(err.contains("冻结项目"), "{err}");
    assert!(err.contains("project.resume"), "{err}");

    // 解冻后（唯一路径）：全闸放行。
    store
        .set_project_conflict_frozen(project.id, false)
        .expect("unfreeze project");
    dispatch_gates(&store, issue.id).expect("解冻后应放行");
}

/// BUG-20261221-038：项目记录查询失败 = fail-closed 拒派。原形态
/// `let Ok(project) = store.get_project(pid)` 把 Err 静默当「未冻结」
/// 放行（fail-open），与同链 read_input_gate 的 fail-closed 极性相反；
/// 修复后查不出 = 无法证明未冻结 = 拒绝派发。
/// （写入侧高位带纪律同模块头——issue id 播种 ≥300，避免与并行写入者
/// 的进程级计划注册表低带相撞。）
#[test]
fn 闸二_冲突冻结_项目查询失败fail_closed() {
    const ID_FLOOR: i64 = 300;
    let store = open_store("conflict-gate-failclosed");
    let actor = actor();
    let mut last = store
        .create_issue(NewIssue {
            title: "id-band seed".into(),
            ..Default::default()
        })
        .expect("seed issue");
    while last.id < ID_FLOOR {
        last = store
            .create_issue(NewIssue {
                title: format!("id-band filler #{}", last.id),
                ..Default::default()
            })
            .expect("seed filler issue");
    }
    // 真建项目再删行（issue.project_id 无 FK，孤儿引用在真实库同样可能
    // 出现：项目行损坏/迁移截断/手工清理）；create_issue 校验项目存在性，
    // 故先挂引用后删行。
    let project = store
        .create_project(
            "被删项目",
            "d",
            Some(&actor),
            "📦",
            "完成即收",
            None,
            None,
            nemesis_board::PROJECT_TYPE_PROJECT_DEV,
        )
        .expect("create project");
    let issue = store
        .create_issue(NewIssue {
            title: "孤儿项目引用单".into(),
            project_id: Some(project.id),
            ..Default::default()
        })
        .expect("create issue");
    let conn = rusqlite::Connection::open(
        std::env::temp_dir()
            .join(format!(
                "nemesis-core-gatetest-{}-conflict-gate-failclosed",
                std::process::id()
            ))
            .join("board.db"),
    )
    .expect("二连接打开 board.db");
    conn.execute("DELETE FROM project WHERE id = ?1", [project.id])
        .expect("删项目行（孤儿引用注入）");

    let err = dispatch_gates(&store, issue.id).expect_err("查询失败必须 fail-closed 拒派");
    assert!(err.contains("冲突冻结闸"), "{err}");
    assert!(err.contains("fail-closed"), "{err}");
    assert!(err.contains(&project.id.to_string()), "{err}");
}

// ---------------------------------------------------------------------------
// 闸三：状态闸
// ---------------------------------------------------------------------------

#[test]
fn 闸三_状态闸_终态与blocked拒_活态放行() {
    let store = open_store("status-gate");
    let a = actor();

    // 终态 + blocked：一律拒，文案含状态词。
    let done = store
        .create_issue(NewIssue {
            title: "done单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(done.id, IssueStatus::Done, &a)
        .unwrap();
    let err = dispatch_gates(&store, done.id).expect_err("done 必须拒派");
    assert!(err.contains("不可派发") && err.contains("done"), "{err}");

    let blocked = store
        .create_issue(NewIssue {
            title: "blocked单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(blocked.id, IssueStatus::Blocked, &a)
        .unwrap();
    assert!(dispatch_gates(&store, blocked.id).is_err());

    let cancelled = store
        .create_issue(NewIssue {
            title: "cancelled单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(cancelled.id, IssueStatus::Cancelled, &a)
        .unwrap();
    assert!(dispatch_gates(&store, cancelled.id).is_err());

    // 四活态全部放行（backlog 天然；todo/in_progress/in_review 显式推进）。
    let todo = store
        .create_issue(NewIssue {
            title: "todo单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(todo.id, IssueStatus::Todo, &a)
        .unwrap();
    dispatch_gates(&store, todo.id).expect("todo 应放行");

    let in_prog = store
        .create_issue(NewIssue {
            title: "进行中单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(in_prog.id, IssueStatus::InProgress, &a)
        .unwrap();
    dispatch_gates(&store, in_prog.id).expect("in_progress（无在途）应放行");

    let in_rev = store
        .create_issue(NewIssue {
            title: "送审单".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(in_rev.id, IssueStatus::InProgress, &a)
        .unwrap();
    store
        .transition_issue(in_rev.id, IssueStatus::InReview, &a)
        .unwrap();
    dispatch_gates(&store, in_rev.id).expect("in_review 应放行");
}

// ---------------------------------------------------------------------------
// 闸四：在途占用
// ---------------------------------------------------------------------------

#[test]
fn 闸四_在途占用_重复派发拒() {
    let store = open_store("inflight-gate");
    let issue = store
        .create_issue(NewIssue {
            title: "在途单".into(),
            ..Default::default()
        })
        .expect("create issue");
    let issue = store
        .set_issue_execution(
            issue.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（集群路径夹具；默认档=本地）");

    // 首派发车（过全闸 + 发车链），产生 dispatched 在途记录。
    crate::dispatch::dispatch_issue_core(
        &store,
        Some(Arc::new(GatesFakeBackend)),
        issue.id,
        "node-a",
        &actor(),
        None,
    )
    .expect("首派应发车");

    // 闸四直达：在途占用 → 拒。
    let err = dispatch_gates(&store, issue.id).expect_err("在途占用必须拒派");
    assert!(err.contains("已有进行中的派发"), "{err}");
}

// ---------------------------------------------------------------------------
// 闸五：未确认计划（RUNNING_PLANS 拆解进行中臂 / PLAN_CACHE 待确认臂）
// ---------------------------------------------------------------------------

/// 闸五两臂共用进程级串行锁：RUNNING_PLANS/PLAN_CACHE 是进程级全局表、
/// key 为裸 issue_id，而两测试的独立 store 都把 id 播种到同一条 ≥300
/// 高位带（各自 sqlite id 从 1 重来），并行跑时互见对方表项——两臂同红
/// （CI 2026-12-22 实证）。串行后各自独占全局表（尾部摘除清理），旧
/// 断言语义在隔离下依然成立。
static PLAN_GATE_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn 闸五_计划闸_拆解进行中臂() {
    let _serial = PLAN_GATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (store, issue) = seeded_store("plan-gate-running");
    let plan_id = "b32-run-1";

    // RUNNING_PLANS 在途拆解条目 → 拒，文案「拆解进行中」。
    RUNNING_PLANS.lock().insert(
        plan_id.to_string(),
        crate::plan_chain::RunningPlan {
            issue_id: issue.id,
            started_at: std::time::Instant::now(),
            attempt: 1,
            phase: "planning",
        },
    );
    let err = dispatch_gates(&store, issue.id).expect_err("拆解进行中必须拒派");
    assert!(err.contains("未确认的拆解计划"), "{err}");
    assert!(err.contains("拆解进行中"), "{err}");
    assert!(
        !err.contains("plan b32-"),
        "running 臂无 plan id 提示：{err}"
    );

    // 清理：摘除后全闸放行（注册表清洁验证）。
    RUNNING_PLANS.lock().remove(plan_id);
    dispatch_gates(&store, issue.id).expect("清理后应放行");
}

#[test]
fn 闸五_计划闸_待确认臂带plan提示与ttl() {
    let _serial = PLAN_GATE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (store, issue) = seeded_store("plan-gate-ready");
    let plan_id = "b32-ready-1";

    // PLAN_CACHE 就绪预览 → 拒，文案「待确认」+ plan id 提示 + TTL。
    PLAN_CACHE.lock().insert(
        plan_id.to_string(),
        PlanPreview {
            issue_id: issue.id,
            subs: vec![nemesis_board::PlannedSubIssue {
                title: "子单一".into(),
                ..nemesis_board::PlannedSubIssue::default()
            }],
            downgrades: Vec::new(),
            scope_expansions: Vec::new(),
            created_at: std::time::Instant::now(),
        },
    );
    let err = dispatch_gates(&store, issue.id).expect_err("待确认计划必须拒派");
    assert!(err.contains("未确认的拆解计划"), "{err}");
    assert!(err.contains("待确认"), "{err}");
    assert!(err.contains("plan b32-ready-1"), "{err}");
    assert!(err.contains("600s"), "文案应带 TTL 提示：{err}");

    // 清理：摘除后全闸放行。
    PLAN_CACHE.lock().remove(plan_id);
    dispatch_gates(&store, issue.id).expect("清理后应放行");
}

// 挑战挂起专属文案（挑战回路批 3）：Blocked + 活跃修订单在场 → 文案点名
// 「挑战处理中」与自动恢复路径；无修订单 Blocked → 通用文案不变。
#[test]
fn b32_blocked_with_active_amendment_gets_challenge_copy() {
    let (store, src) = seeded_store("b32-chal-blocked");
    let a = actor();
    store
        .transition_issue(src.id, IssueStatus::Blocked, &a)
        .unwrap();

    // 无修订单：通用文案。
    let err = dispatch_gates(&store, src.id).expect_err("blocked 必须拒派");
    assert!(
        err.contains("不可派发") && !err.contains("挑战处理中"),
        "{err}"
    );

    // 活跃修订单（origin=challenge_amendment，in_progress 未终态）：专属文案。
    let order = store
        .create_issue(NewIssue {
            title: "修订：NB-x（R1）".into(),
            parent_issue_id: Some(src.id),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: nemesis_board::AMENDMENT_ORIGIN_TYPE.into(),
                origin_id: src.number.clone(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .unwrap();
    store
        .transition_issue(order.id, IssueStatus::InProgress, &a)
        .unwrap();
    let err = dispatch_gates(&store, src.id).expect_err("blocked 必须拒派");
    assert!(err.contains("挑战处理中"), "{err}");
    assert!(err.contains("自动恢复"), "{err}");

    // 修订单落终态（done）：Blocked 回到通用文案（挂起已无对象）。
    store
        .transition_issue(order.id, IssueStatus::Done, &a)
        .unwrap();
    let err = dispatch_gates(&store, src.id).expect_err("blocked 必须拒派");
    assert!(!err.contains("挑战处理中"), "{err}");
}
