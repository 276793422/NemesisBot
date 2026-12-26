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
