//! B3.5 生命周期矩阵（fake 驱动确定性测试）：五触发源汇入单一重估波
//! （sweep_parked_dispatches_core）+ 恢复钩子槽（touchpoints）。
//!
//! 进程级纪律（B2.4 / B3.2 / B3.4 同款 writer 侧隔离）：
//! - 本模块是 core 测试二进制内 TOUCHPOINT_RESUME_HOOK 的**唯一装配者**
//!   （OnceLock 首装即永久——gates/funnel 套件不装配，首装语义在本模块
//!   内自洽验证）；未装配臂（fire → warn 降级）在装配后不可达，其诚实
//!   降级语义由 touchpoints.rs 模块文档钉住。
//! - BOARD_ESTOP 已由 gates/tests 首装 **disengaged** 探针 → sweep 的
//!   estop 短路臂全程 pass-through（本套件全部 sweep 用例即其覆盖）。
//!   **engaged 臂禁装配**：装配 engaged 探针会冻结整个测试进程的派发面
//!   （OnceLock 无卸载），短路语义与派发闸五闸同源（gates 套件已测闸面）。
//! - 本模块只写独立临时库（每测一份），不写 plan 全局（RUNNING_PLANS/
//!   PLAN_CACHE 归 gates/tests）、不写 funnel 三静态表（归 funnel/tests）。

use std::sync::{Arc, Mutex};

use nemesis_board::IssueStatus;
use nemesis_board::models::NewIssue;
use nemesis_board::store::BoardStore;

use crate::backend::{BackendAdmission, BackendCandidate, DispatchRequest, ExecutionBackend};
use crate::dispatch::sweep_parked_dispatches_core;
use crate::touchpoints::{
    TouchpointResume, fire_touchpoint_resume, install_touchpoint_resume_hook,
    touchpoint_resume_hook_installed,
};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-lifetest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

fn actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("b35-test")
}

/// 父单 + planner 起源子单（停车场候选的完整形态）。
fn parent_with_planner_child(
    store: &BoardStore,
    tag: &str,
) -> (nemesis_board::Issue, nemesis_board::Issue) {
    let parent = store
        .create_issue(NewIssue {
            title: format!("{tag}父单"),
            ..Default::default()
        })
        .expect("create parent");
    let parent = store
        .set_issue_execution(
            parent.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（父单）");
    let child = store
        .create_issue(NewIssue {
            title: format!("{tag}子单"),
            parent_issue_id: Some(parent.id),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: "planner".into(),
                origin_id: "b35".into(),
                origin_meta: Default::default(),
            }),
            ..Default::default()
        })
        .expect("create child");
    let child = store
        .set_issue_execution(
            child.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（子单）");
    (parent, child)
}

/// 派发链驱动用的假执行体（宣告 node-b35 一个 worker）。
struct LifecycleFakeBackend;

impl ExecutionBackend for LifecycleFakeBackend {
    fn id(&self) -> &str {
        "fake-lifecycle"
    }

    fn declares(&self) -> Vec<BackendCandidate> {
        vec![BackendCandidate {
            id: "node-b35".into(),
            name: "Node-B35".into(),
            role: "worker".into(),
            tags: vec![],
            capabilities: vec![],
            professions: vec![],
            tier: None,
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
        Ok("b35-lifecycle-t1".into())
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

fn one_worker_candidates() -> Vec<nemesis_board::PeerCandidate> {
    vec![nemesis_board::PeerCandidate {
        id: "node-b35".into(),
        name: "Node-B35".into(),
        role: "worker".into(),
        tags: vec![],
        capabilities: vec![],
        professions: vec![],
        tier: None,
        runtime_backend: None,
    }]
}

/// backend 解析闭包：node-b35 → 假执行体，其余 None。
fn backend_of_b35(node: &str) -> Option<Arc<dyn ExecutionBackend>> {
    if node == "node-b35" {
        Some(Arc::new(LifecycleFakeBackend))
    } else {
        None
    }
}

fn noop_backend_of(_node: &str) -> Option<Arc<dyn ExecutionBackend>> {
    None
}

// ---------------------------------------------------------------------------
// 恢复钩子槽：首装唯一 / 载荷透传 / Err 不炸 / 重复装配不覆盖
// ---------------------------------------------------------------------------

#[test]
fn 恢复钩子_首装唯一_载荷透传_错误不炸() {
    let captured: Arc<Mutex<Vec<(i64, i64, String, String, String)>>> =
        Arc::new(Mutex::new(Vec::new()));
    let sink = captured.clone();
    let hook: Arc<crate::touchpoints::TouchpointResumeFn> =
        Arc::new(move |r: &TouchpointResume| {
            sink.lock().unwrap().push((
                r.issue_id,
                r.touchpoint_id,
                r.kind.as_str().to_string(),
                r.action.to_string(),
                r.human_input.clone(),
            ));
            // 哨兵输入触发 Err 臂（钩子同步失败路径）。
            if r.human_input == "b35-err" {
                Err("钩子内部失败（测试哨兵）".to_string())
            } else {
                Ok(())
            }
        });

    // 首装成功；重复装配 = false 且不覆盖（首装者赢）。
    assert!(install_touchpoint_resume_hook(hook), "首装应成功");
    assert!(touchpoint_resume_hook_installed(), "装配探针应亮");
    let replacement: Arc<crate::touchpoints::TouchpointResumeFn> = Arc::new(|_| Ok(()));
    assert!(
        !install_touchpoint_resume_hook(replacement),
        "重复装配必须被拒（首装者赢，防双写）"
    );

    // 载荷透传：逐字段对号入座。
    fire_touchpoint_resume(&TouchpointResume {
        issue_id: 42,
        touchpoint_id: 7,
        kind: nemesis_board::models::TouchpointKind::Spec,
        action: "confirm",
        human_input: "{\"choice\":\"a\"}".to_string(),
    });
    // Err 臂：fire 同步失败不 panic（钩子失败自兜底，warn 降级）。
    fire_touchpoint_resume(&TouchpointResume {
        issue_id: 43,
        touchpoint_id: 8,
        kind: nemesis_board::models::TouchpointKind::Prototype,
        action: "timeout_default",
        human_input: "b35-err".to_string(),
    });
    // 二次正常 fire：仍是首装钩子在工作（未被 replacement 覆盖的证据——
    // replacement 恒 Ok 不入表，入表的是 capture 闭包）。
    fire_touchpoint_resume(&TouchpointResume {
        issue_id: 44,
        touchpoint_id: 9,
        kind: nemesis_board::models::TouchpointKind::Spec,
        action: "confirm",
        human_input: "{}".to_string(),
    });

    let rows = captured.lock().unwrap();
    assert_eq!(rows.len(), 3, "三次 fire 都应到达首装钩子：{rows:?}");
    assert_eq!(
        rows[0],
        (
            42,
            7,
            "spec".into(),
            "confirm".into(),
            "{\"choice\":\"a\"}".into()
        )
    );
    assert_eq!(
        rows[1],
        (
            43,
            8,
            "prototype".into(),
            "timeout_default".into(),
            "b35-err".into()
        )
    );
    assert_eq!(rows[2].0, 44, "第三次仍应到达首装钩子（未覆盖）");
}

// ---------------------------------------------------------------------------
// 触发源矩阵：无候选停车（⏸ + 父单受阻）→ 重复波去重 → 候选到波派发 +
// 父单 Blocked→InProgress 联动
// ---------------------------------------------------------------------------

#[test]
fn 触发源矩阵_停车去重候选到波派发父单联动() {
    let store = open_store("lifecycle-sweep");
    let (_parent, child) = parent_with_planner_child(&store, "矩阵");

    // 波1：零候选 + notify_park=true → 停车（候选 1、派 0、败 0）。
    let r = sweep_parked_dispatches_core(
        None,
        &store,
        &[],
        &noop_backend_of,
        &[],
        false,
        &actor(),
        true,
    );
    assert_eq!(r, (1, 0, 0), "波1 应停车：{r:?}");
    let comments = store.list_comments(child.id).expect("comments");
    assert_eq!(comments.len(), 1, "波1 应落一条 ⏸ 停车评论");
    assert!(
        comments[0]
            .content
            .contains(nemesis_board::PARK_NOTICE_MARK),
        "停车评论应含统一标记：{}",
        comments[0].content
    );
    // 父单全子单未启动 → 联动受阻。
    let parent = store.get_issue(_parent.id).expect("get parent");
    assert_eq!(parent.status, IssueStatus::Blocked, "停车应联动父单受阻");

    // 波2：重复 sweep → ⏸ 去重（评论数不变，不每 tick 刷屏）。
    let r = sweep_parked_dispatches_core(
        None,
        &store,
        &[],
        &noop_backend_of,
        &[],
        false,
        &actor(),
        true,
    );
    assert_eq!(r, (1, 0, 0), "波2 仍是停车候选：{r:?}");
    assert_eq!(
        store.list_comments(child.id).expect("comments").len(),
        1,
        "波2 必须命中 ⏸ 去重，评论数不变"
    );

    // 波3：候选（worker）到波 → 派发（1 候选 1 派出 0 败），子单
    // InProgress，父单 Blocked→InProgress 联动恢复。
    let r = sweep_parked_dispatches_core(
        None,
        &store,
        &one_worker_candidates(),
        &backend_of_b35,
        &[],
        false,
        &actor(),
        true,
    );
    assert_eq!(r, (1, 1, 0), "波3 应派发：{r:?}");
    assert_eq!(
        store.get_issue(child.id).expect("get child").status,
        IssueStatus::InProgress,
        "派发应转 in_progress"
    );
    assert!(
        store.has_active_dispatch(child.id).expect("active"),
        "派发后应有活跃在途行"
    );
    assert_eq!(
        store.get_issue(_parent.id).expect("get parent").status,
        IssueStatus::InProgress,
        "父单应从 Blocked 联动恢复 in_progress"
    );
}

#[test]
fn 停车评论_后端闸补救指引() {
    // 修复6：required_backend 非空（= vm 类闸值；process 已在 parse/confirm
    // 归一为空串）时 ⏸ 停车评论附补救指引（node.update_identity 热宣告 +
    // announce 周期自动重试）；无闸单不带指引段。
    let store = open_store("lifecycle-backend-hint");
    let parent = store
        .create_issue(NewIssue {
            title: "指引父单".to_string(),
            ..Default::default()
        })
        .expect("create parent");
    let parent = store
        .set_issue_execution(
            parent.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（父单）");
    let child = store
        .create_issue(NewIssue {
            title: "指引子单".to_string(),
            parent_issue_id: Some(parent.id),
            origin: Some(nemesis_board::TaskOrigin {
                origin_type: "planner".into(),
                origin_id: "b35".into(),
                origin_meta: Default::default(),
            }),
            required_backend: Some("vm".into()),
            ..Default::default()
        })
        .expect("create child");
    let child = store
        .set_issue_execution(
            child.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（子单）");

    // 零候选停车 → ⏸ 评论附后端闸补救指引。
    let r = sweep_parked_dispatches_core(
        None,
        &store,
        &[],
        &noop_backend_of,
        &[],
        false,
        &actor(),
        true,
    );
    assert_eq!(r, (1, 0, 0), "零候选应停车：{r:?}");
    let comments = store.list_comments(child.id).expect("comments");
    assert_eq!(comments.len(), 1, "应落一条 ⏸ 停车评论");
    let c = &comments[0].content;
    assert!(c.contains("若为后端闸"), "应附补救指引段：{c}");
    assert!(c.contains("node.update_identity"), "应点名热宣告入口：{c}");
    assert!(
        c.contains("\"runtime_backend\":\"vm\""),
        "指引宣告值=需求值：{c}"
    );
    assert!(c.contains("自动重试"), "应写明自动重试：{c}");

    // 对照：无闸单（required_backend 空）的停车评论不含指引段。
    let store2 = open_store("lifecycle-no-hint");
    let (_p, child2) = parent_with_planner_child(&store2, "无指引");
    let r = sweep_parked_dispatches_core(
        None,
        &store2,
        &[],
        &noop_backend_of,
        &[],
        false,
        &actor(),
        true,
    );
    assert_eq!(r, (1, 0, 0), "零候选应停车：{r:?}");
    let c2 = &store2.list_comments(child2.id).expect("comments")[0].content;
    assert!(!c2.contains("若为后端闸"), "无闸单不得带后端闸指引：{c2}");
}

// ---------------------------------------------------------------------------
// 封存闸：llm_frozen=true → sweep 整体短路（零副作用，候选语义不变）
// ---------------------------------------------------------------------------

#[test]
fn 封存闸_llm_frozen短路零副作用() {
    let store = open_store("lifecycle-frozen");
    let (_parent, child) = parent_with_planner_child(&store, "封存");

    let r = sweep_parked_dispatches_core(
        None,
        &store,
        &one_worker_candidates(),
        &backend_of_b35,
        &[],
        true,
        &actor(),
        true,
    );
    assert_eq!(r, (0, 0, 0), "封存中应短路收敛：{r:?}");
    assert!(
        store.list_comments(child.id).expect("comments").is_empty(),
        "短路不得落任何评论"
    );
    assert_eq!(
        store.get_issue(_parent.id).expect("get parent").status,
        IssueStatus::Backlog,
        "短路不得联动父单"
    );
    assert_eq!(
        store.get_issue(child.id).expect("get child").status,
        IssueStatus::Backlog,
        "短路不得改子单状态（停车候选语义不变）"
    );

    // 同参解封 → 正常派发（恢复语义）。
    let r = sweep_parked_dispatches_core(
        None,
        &store,
        &one_worker_candidates(),
        &backend_of_b35,
        &[],
        false,
        &actor(),
        true,
    );
    assert_eq!(
        r,
        (1, 1, 0),
        "解封后应直接派发（候选无 ⏸ 前置评论也不影响）：{r:?}"
    );
    assert_eq!(
        store.get_issue(child.id).expect("get child").status,
        IssueStatus::InProgress
    );
}

// ---------------------------------------------------------------------------
// 并发双波：AUTO_DISPATCH_LOCK（BUG-20261226-050 前身 PARK_SWEEP_LOCK）
// 行为串行 → 恰好一次派发（不双派）
// ---------------------------------------------------------------------------

#[test]
fn 并发双波_串行闸恰好一次派发() {
    let store = open_store("lifecycle-concurrent");
    let (_parent, child) = parent_with_planner_child(&store, "并发");
    let candidates = one_worker_candidates();

    // 双线程同波并发 sweep：串行闸保证第二波看到的是第一波的结果
    // （子单已 in_progress → 出候选池），总派出必须恰好 1。
    let results: Vec<(usize, usize, usize)> = std::thread::scope(|s| {
        let h1 = s.spawn(|| {
            sweep_parked_dispatches_core(
                None,
                &store,
                &candidates,
                &backend_of_b35,
                &[],
                false,
                &actor(),
                true,
            )
        });
        let h2 = s.spawn(|| {
            sweep_parked_dispatches_core(
                None,
                &store,
                &candidates,
                &backend_of_b35,
                &[],
                false,
                &actor(),
                true,
            )
        });
        vec![h1.join().expect("wave1"), h2.join().expect("wave2")]
    });

    let total_dispatched: usize = results.iter().map(|r| r.1).sum();
    assert_eq!(
        total_dispatched, 1,
        "双波并发必须恰好派发一次（不双派）：{results:?}"
    );
    assert_eq!(
        store.get_issue(child.id).expect("get child").status,
        IssueStatus::InProgress
    );
    assert!(store.has_active_dispatch(child.id).expect("active"));
    // 双波不得各落一份 ⏸ 停车评论（派发成功路径无停车评论）。
    assert!(
        !store
            .list_comments(child.id)
            .expect("comments")
            .iter()
            .any(|c| c.content.contains(nemesis_board::PARK_NOTICE_MARK)),
        "派发成功路径不得有 ⏸ 停车评论"
    );
}
