//! BUG-20261226-050 回归锁：R-9 touch 互斥的跨触发源并发面。
//!
//! 两个线程同时经 [`dispatch_subissue_auto_core`] 派「同父 + `[TOUCH]`
//! 相交」的两个子单（构造跨触发源并发：confirm 发车波 × sweep 落定释放
//! 波同刻触发的同构形态）。[`super::AUTO_DISPATCH_LOCK`] 串行闸下决策
//! 段全程持锁 → 后到者的 R-9 预检读必见先到者的在途派发行 → 恰好一派
//! 一延（确定性）。锁缺席变异下两线程 µs 级先后双双通过 R-9 预检读、
//! 各自 claim（跨单互不互斥，try_claim_dispatch 占用闸按 issue_id 过滤）
//! → 双派（本测试对该变异必须 RED 才算锁住——变异拆守卫纪律；变异
//! 实跑已验证 RED）。
//!
//! **backend 实例必须两线程共享一份**（生产 = 单例集群后端，begin 逐次
//! 铸唯一 task id）：若每线程各自构造实例，两个实例各铸 `t1` 同名 id，
//! 第二笔 insert 撞 `UNIQUE(task_id)` 变 Err——双派被假后端自身吞掉，
//! 回归锁假 GREEN（本套件首轮实证，诊断两线程入闸 283µs/295µs 交错）。
//!
//! 无进程级全局依赖：backend 解析用纯闭包（lifecycle 套件同款），每测
//! 独立临时库，与其他套件零共享状态（AUTO_DISPATCH_LOCK 进程级串行
//! 仅影响并发度，不影响他测语义）。

use std::sync::Arc;

use nemesis_board::models::{IssueStatus, NewIssue};
use nemesis_board::store::BoardStore;
use nemesis_config::BoardFlagConfig;

use super::dispatch_subissue_auto_core;
use crate::backend::{BackendAdmission, BackendCandidate, DispatchRequest, ExecutionBackend};

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir =
        std::env::temp_dir().join(format!("nemesis-core-r9race-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

fn actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("r9-race-test")
}

/// 集群档假执行体（lifecycle 套件同款：宣告 node-race 一个 worker）。
/// begin 铸**唯一** task id（AtomicUsize 计数）——常量 id 会让双派形态
/// 下第二笔 insert 撞主键变 Err，双派被假后端自身吞掉（回归锁假 GREEN）。
struct RaceFakeBackend {
    counter: std::sync::atomic::AtomicUsize,
}

impl RaceFakeBackend {
    fn new() -> Self {
        Self {
            counter: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl ExecutionBackend for RaceFakeBackend {
    fn id(&self) -> &str {
        "fake-r9race"
    }

    fn declares(&self) -> Vec<BackendCandidate> {
        vec![BackendCandidate {
            id: "node-race".into(),
            name: "Node-Race".into(),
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
        let n = self
            .counter
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        Ok(format!("r9race-t{n}"))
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
        id: "node-race".into(),
        name: "Node-Race".into(),
        role: "worker".into(),
        tags: vec![],
        capabilities: vec![],
        professions: vec![],
        tier: None,
        runtime_backend: None,
    }]
}

/// 同父 + 集群档 + 声明同一 `[TOUCH]` 路径的子单（R-9 冲突对的成员）。
fn touch_child(store: &BoardStore, parent_id: i64, tag: &str) -> nemesis_board::models::Issue {
    let child = store
        .create_issue(NewIssue {
            title: format!("R9竞态子单{tag}"),
            parent_issue_id: Some(parent_id),
            acceptance_criteria: Some("[TOUCH] shared/conflict.txt".into()),
            ..Default::default()
        })
        .expect("create child");
    store
        .set_issue_execution(
            child.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（子单）")
}

/// 结果简报（断言消息用；完整 Ok(Some) 载荷含整棵 issue 视图，不进消息）。
fn brief(r: &Result<Option<serde_json::Value>, String>) -> String {
    match r {
        Ok(Some(v)) => format!("dispatched={}", v["dispatched"]),
        Ok(None) => "deferred(None)".to_string(),
        Err(e) => format!("Err({e})"),
    }
}

#[test]
fn r9_touch互斥_跨触发源并发_同父冲突单恰好一派() {
    let store = open_store("r9-race");
    let parent = store
        .create_issue(NewIssue {
            title: "R9竞态父单".into(),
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
    let c1 = touch_child(&store, parent.id, "A");
    let c2 = touch_child(&store, parent.id, "B");

    // 单一 backend 实例两线程共享（生产单例同构——见模块文档头）。
    let backend = Arc::new(RaceFakeBackend::new());
    let backend_of = |node: &str| -> Option<Arc<dyn ExecutionBackend>> {
        if node == "node-race" {
            Some(Arc::clone(&backend) as Arc<dyn ExecutionBackend>)
        } else {
            None
        }
    };

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let s1 = store.clone();
    let s2 = store.clone();
    let b1 = barrier.clone();
    let b2 = barrier;
    let (r1, r2) = std::thread::scope(|scope| {
        let t1 = scope.spawn(|| {
            b1.wait();
            let cfg = BoardFlagConfig::default();
            dispatch_subissue_auto_core(
                Some(&cfg),
                &s1,
                &one_worker_candidates(),
                &backend_of,
                &[],
                c1.id,
                &actor(),
                false,
            )
        });
        let t2 = scope.spawn(|| {
            b2.wait();
            let cfg = BoardFlagConfig::default();
            dispatch_subissue_auto_core(
                Some(&cfg),
                &s2,
                &one_worker_candidates(),
                &backend_of,
                &[],
                c2.id,
                &actor(),
                false,
            )
        });
        (
            t1.join().expect("thread1 join"),
            t2.join().expect("thread2 join"),
        )
    });

    let dispatched = |r: &Result<Option<serde_json::Value>, String>| -> bool {
        matches!(
            r.as_ref()
                .map(|o| o.as_ref().map(|v| v["dispatched"].as_bool() == Some(true))),
            Ok(Some(true))
        )
    };
    assert_eq!(
        dispatched(&r1) as usize + dispatched(&r2) as usize,
        1,
        "恰好一派一延（双派 = R-9 跨触发源竞态复活）：{} / {}",
        brief(&r1),
        brief(&r2)
    );
    // 全局在途派发行恰好一条（跨两单视角；双派 = 两行）。
    let active = store.list_active_dispatches().expect("list active");
    assert_eq!(active.len(), 1, "在途派发行恰好一条：{active:?}");
    // 两单一 in_progress 一留待派态（被延后单保持 Backlog 等下一波重估）。
    let i1 = store.get_issue(c1.id).expect("get c1");
    let i2 = store.get_issue(c2.id).expect("get c2");
    let statuses = [i1.status, i2.status];
    let in_progress = statuses
        .iter()
        .filter(|s| **s == IssueStatus::InProgress)
        .count();
    let backlogged = statuses
        .iter()
        .filter(|s| **s == IssueStatus::Backlog)
        .count();
    assert_eq!(
        in_progress,
        1,
        "恰好一单 in_progress：{} / {}",
        i1.status.as_str(),
        i2.status.as_str()
    );
    assert_eq!(
        backlogged,
        1,
        "被延后单留待派态：{} / {}",
        i1.status.as_str(),
        i2.status.as_str()
    );
}

// ---------------------------------------------------------------------------
// BUG-20261227-054：claim 内核硬闸（直派臂 R-9 强制）+ 延后池 sweep 闭环
// ---------------------------------------------------------------------------

use super::{dispatch_issue_core, sweep_parked_dispatches_core};
use nemesis_board::PARK_NOTICE_MARK;
use nemesis_board::models::dispatch_state;

fn r9_touch_parent(store: &BoardStore) -> nemesis_board::models::Issue {
    let parent = store
        .create_issue(NewIssue {
            title: "R9硬闸父单".into(),
            ..Default::default()
        })
        .expect("create parent");
    store
        .set_issue_execution(
            parent.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（父单）")
}

fn r9_comment_texts(store: &BoardStore, issue_id: i64) -> Vec<String> {
    store
        .list_comments(issue_id)
        .expect("list comments")
        .into_iter()
        .map(|c| c.content)
        .collect()
}

/// 直派臂（绕过 auto_core 预检的 24 个直派形态代表）撞 R-9：claim 内核
/// 硬闸拒绝——带前缀 Err、零派发行、按状态落延后账（Backlog + 非 admin
/// = PARK_NOTICE_MARK 停车评论，进 park 池被 sweep 承接）。
#[test]
fn r9_claim硬闸_直派拒绝_零派发行_延后账落盘() {
    let store = open_store("r9-gate");
    let parent = r9_touch_parent(&store);
    let c1 = touch_child(&store, parent.id, "A");
    let c2 = touch_child(&store, parent.id, "B");

    let backend = Arc::new(RaceFakeBackend::new());
    let backend_of = |node: &str| -> Option<Arc<dyn ExecutionBackend>> {
        if node == "node-race" {
            Some(Arc::clone(&backend) as Arc<dyn ExecutionBackend>)
        } else {
            None
        }
    };

    // c1 直派成功（在途）。
    dispatch_issue_core(
        &store,
        backend_of("node-race"),
        c1.id,
        "node-race",
        &actor(),
        None,
    )
    .expect("c1 直派成功");
    // c2 直派 → 硬闸拒绝。
    let err = dispatch_issue_core(
        &store,
        backend_of("node-race"),
        c2.id,
        "node-race",
        &actor(),
        None,
    )
    .expect_err("R-9 互斥必须拒绝");
    assert!(
        err.starts_with(nemesis_board::TOUCH_MUTEX_REFUSAL_PREFIX),
        "拒绝带前缀：{err}"
    );
    assert!(
        store.list_dispatches(c2.id).expect("list").is_empty(),
        "拒绝路径零派发行"
    );
    let comments = r9_comment_texts(&store, c2.id);
    assert!(
        comments
            .iter()
            .any(|c| c.contains(PARK_NOTICE_MARK) && c.contains("R-9")),
        "Backlog + 非 admin → PARK 停车账（park 池承接）：{comments:?}"
    );
    assert_eq!(
        store.get_issue(c2.id).expect("get").status,
        IssueStatus::Backlog,
        "拒绝不推进状态"
    );
}

/// 延后池闭环全链：in_review 单 R-9 拒绝 → TOUCH_DEFER 标记账（编码
/// 目标）→ 冲突在途时 sweep 早预检不派 → 兄弟落定后 sweep 按编码目标
/// 重派成功出池。
#[test]
fn r9延后池_冲突在sweep不派_落定后按编码目标重派() {
    let store = open_store("r9-defer-sweep");
    let parent = r9_touch_parent(&store);
    let c1 = touch_child(&store, parent.id, "A");
    let c2 = touch_child(&store, parent.id, "B");

    let backend = Arc::new(RaceFakeBackend::new());
    let backend_of = |node: &str| -> Option<Arc<dyn ExecutionBackend>> {
        if node == "node-race" {
            Some(Arc::clone(&backend) as Arc<dyn ExecutionBackend>)
        } else {
            None
        }
    };

    // c2 先派成功 → 终结（FAILED）→ 送审 in_review（构造延后池合法态）。
    dispatch_issue_core(
        &store,
        backend_of("node-race"),
        c2.id,
        "node-race",
        &actor(),
        None,
    )
    .expect("c2 首派成功");
    let first_task = {
        let rows = store.list_dispatches(c2.id).expect("list");
        assert_eq!(rows.len(), 1);
        rows[0].task_id.clone()
    };
    store
        .finish_dispatch(&first_task, dispatch_state::FAILED)
        .expect("finish c2 failed");
    store
        .transition_issue(c2.id, IssueStatus::InReview, &actor())
        .expect("c2 → in_review");

    // c1 派出（在途，与 c2 同父同 [TOUCH] → 冲突态）。
    dispatch_issue_core(
        &store,
        backend_of("node-race"),
        c1.id,
        "node-race",
        &actor(),
        None,
    )
    .expect("c1 直派成功");

    // c2 重派（in_review 直派臂）→ R-9 拒绝 → TOUCH_DEFER 标记账。
    let err = dispatch_issue_core(
        &store,
        backend_of("node-race"),
        c2.id,
        "node-race",
        &actor(),
        None,
    )
    .expect_err("冲突在途必须拒绝");
    assert!(
        err.starts_with(nemesis_board::TOUCH_MUTEX_REFUSAL_PREFIX),
        "拒绝带前缀：{err}"
    );
    let deferred = store
        .list_touch_deferred_candidates(nemesis_board::TOUCH_DEFER_MARK, "送达失败自动重试暂停")
        .expect("query deferred");
    assert_eq!(deferred.len(), 1, "c2 入延后池：{deferred:?}");
    assert_eq!(deferred[0].0, c2.id);
    assert!(
        deferred[0].1.ends_with("→ node-race"),
        "编码目标随标记落账：{}",
        deferred[0].1
    );
    assert_eq!(
        store.list_dispatches(c2.id).expect("list").len(),
        1,
        "拒绝零新增派发行"
    );

    // sweep 第 1 轮：冲突在途 → 早预检 debug 延后，不派不落评论。
    let cfg = BoardFlagConfig::default();
    let (considered, dispatched, failed) = sweep_parked_dispatches_core(
        Some(&cfg),
        &store,
        &one_worker_candidates(),
        &backend_of,
        &[],
        false,
        &actor(),
        false,
    );
    assert_eq!(
        (dispatched, failed),
        (0, 0),
        "冲突在途不派：{considered} considered"
    );
    assert_eq!(
        store.list_dispatches(c2.id).expect("list").len(),
        1,
        "sweep 冲突窗零新增派发行"
    );
    assert_eq!(
        store.get_issue(c2.id).expect("get").status,
        IssueStatus::InReview,
        "冲突窗保持 in_review（池身份不变）"
    );

    // c1 落定（派发行终结）→ 冲突解除。
    let c1_task = {
        let rows = store.list_dispatches(c1.id).expect("list");
        assert_eq!(rows.len(), 1);
        rows[0].task_id.clone()
    };
    store
        .finish_dispatch(&c1_task, dispatch_state::DONE)
        .expect("finish c1 done");

    // sweep 第 2 轮：延后池按编码目标重派成功。
    let (considered, dispatched, failed) = sweep_parked_dispatches_core(
        Some(&cfg),
        &store,
        &one_worker_candidates(),
        &backend_of,
        &[],
        false,
        &actor(),
        false,
    );
    assert_eq!(
        (dispatched, failed),
        (1, 0),
        "落定后延后池发车：{considered} considered"
    );
    let rows = store.list_dispatches(c2.id).expect("list");
    assert_eq!(rows.len(), 2, "c2 重派落新行");
    assert_eq!(rows[1].worker_id, "node-race", "重派走编码目标");
    assert_eq!(
        store.get_issue(c2.id).expect("get").status,
        IssueStatus::InProgress,
        "重派推进 in_progress"
    );
    let deferred = store
        .list_touch_deferred_candidates(nemesis_board::TOUCH_DEFER_MARK, "送达失败自动重试暂停")
        .expect("query deferred");
    assert!(
        deferred.iter().all(|(id, _)| *id != c2.id),
        "出池：{deferred:?}"
    );
}
