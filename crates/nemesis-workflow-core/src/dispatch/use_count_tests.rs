//! 团队经验 use_count 计数时机回归锁（BUG-20261221-037）。
//!
//! 契约（dispatch.rs 注释单一真相源）：「注入计数只认实际发车的派发
//! （提交失败不计 use_count）」。原实现把 `mark_team_memory_used` 放在
//! claim 之前——竞态 `Ok(None)` / claim Err / transition 失败 / submit Err
//! 的**未发车**派发也加了 use_count，违反契约（团队记忆排序/淘汰输入向
//! 从未运行的派发倾斜）。修复后计数移到 submit Ok 之后；本文件钉住：
//! - 发车成功 = use_count +1（接线在位）；
//! - claim 故障注入 Err = use_count 不动；
//! - submit Err（发车失败）= use_count 不动。
//!
//! 进程级纪律（claim_abort_tests 同款）：注册表操作全程持
//! [`BACKEND_REGISTRY_TEST_LOCK`]、测试尾清空；每测独立临时库；夹具不跨
//! 文件共享（独立副本）。

use std::sync::Arc;

use nemesis_board::models::{NewIssue, NewTeamMemory};
use nemesis_board::store::BoardStore;

use super::dispatch_issue_core;
use crate::backend::{
    BACKEND_REGISTRY_TEST_LOCK, BackendAdmission, BackendCandidate, DispatchRequest,
    ExecutionBackend, clear_execution_backends, register_execution_backend,
};

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-usecount-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> (Arc<BoardStore>, std::path::PathBuf) {
    let db = unique_dir(name).join("board.db");
    let store = Arc::new(BoardStore::open(&db, "NB").expect("open store"));
    (store, db)
}

fn actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("use-count-test")
}

fn seed_experience(store: &Arc<BoardStore>) -> i64 {
    let (id, _) = store
        .add_team_memory(NewTeamMemory {
            category: "pitfall".to_string(),
            scope: "flakytest".to_string(),
            content: "flakytest 类任务先跑隔离复现再改断言".to_string(),
            source: "use-count-test".to_string(),
            author: "test".to_string(),
        })
        .expect("seed team memory");
    id
}

fn new_issue_matched(store: &Arc<BoardStore>, title: &str) -> nemesis_board::models::Issue {
    store
        .create_issue(NewIssue {
            title: title.into(),
            ..Default::default()
        })
        .expect("create issue")
}

/// 断言 store 里唯一经验条目的 use_count。
fn assert_use_count(store: &Arc<BoardStore>, expected: i64, ctx: &str) {
    let entries = store
        .list_team_memory(None, false)
        .expect("list team memory");
    assert_eq!(entries.len(), 1, "恰一条种子经验");
    assert_eq!(
        entries[0].use_count, expected,
        "use_count 不符（{ctx}）: use_count={}",
        entries[0].use_count
    );
}

/// 在 issue_dispatch 的 INSERT 上装 ABORT 触发器（claim 故障注入，
/// claim_abort_tests 同款）。
fn arm_claim_fault(db_path: &std::path::Path) {
    let conn = rusqlite::Connection::open(db_path).expect("二连接打开 board.db");
    conn.execute_batch(
        "CREATE TRIGGER claim_fault BEFORE INSERT ON issue_dispatch
         BEGIN SELECT RAISE(ABORT, 'fault-injection'); END;",
    )
    .expect("建 claim 故障触发器");
}

/// submit 恒 Ok 的本地假执行体（tier_tests LocalFakeBackend 同款独立副本，
/// 夹具不跨文件共享）。
struct LocalOkBackend {
    counter: std::sync::atomic::AtomicUsize,
}

impl LocalOkBackend {
    fn new() -> Self {
        Self {
            counter: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl ExecutionBackend for LocalOkBackend {
    fn id(&self) -> &str {
        "local"
    }

    fn declares(&self) -> Vec<BackendCandidate> {
        vec![]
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
        Ok(format!("local-t{n}"))
    }

    fn submit(&self, _task_id: &str, req: DispatchRequest) -> Result<BackendAdmission, String> {
        Ok(BackendAdmission {
            canonical_worker: req.target,
            baseline_commit: None,
        })
    }

    fn cancel(&self, _task_id: &str, _reason: &str) -> Result<bool, String> {
        Ok(false)
    }

    fn status(&self) -> Result<(), String> {
        Ok(())
    }
}

/// submit 恒 Err 的假执行体（发车失败路径注入）。
struct SubmitFailBackend {
    id: &'static str,
}

impl ExecutionBackend for SubmitFailBackend {
    fn id(&self) -> &str {
        self.id
    }

    fn declares(&self) -> Vec<BackendCandidate> {
        vec![]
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
        Ok("submitfail-t1".to_string())
    }

    fn submit(&self, _task_id: &str, _req: DispatchRequest) -> Result<BackendAdmission, String> {
        Err("wire 发车失败（注入）".to_string())
    }

    fn cancel(&self, _task_id: &str, _reason: &str) -> Result<bool, String> {
        Ok(false)
    }

    fn status(&self) -> Result<(), String> {
        Ok(())
    }
}

/// 发车成功 = use_count +1（修复后接线在位：submit Ok 后计数）。
#[test]
fn 发车成功_use_count递增() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(LocalOkBackend::new()));

    let (store, _db) = open_store("use-count-happy");
    seed_experience(&store);
    // issue 标题含种子 scope 词 → render_issue_experience_section 命中。
    let issue = new_issue_matched(&store, "修复 flakytest 假绿问题");

    let out =
        dispatch_issue_core(&store, None, issue.id, "self", &actor(), None).expect("派发应成功");
    assert_eq!(out["dispatched"], true);
    assert_use_count(&store, 1, "发车成功应 +1");

    clear_execution_backends();
}

/// claim 故障注入 Err（派发未发车）= use_count 不动。
#[test]
fn claim_err_use_count不动() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(LocalOkBackend::new()));

    let (store, db) = open_store("use-count-claim-err");
    seed_experience(&store);
    let issue = new_issue_matched(&store, "修复 flakytest 假绿问题二");
    arm_claim_fault(&db);

    let err = dispatch_issue_core(&store, None, issue.id, "self", &actor(), None)
        .expect_err("claim 注入故障应 Err");
    assert!(err.contains("fault-injection"), "错误透传 DB 根因: {err}");
    assert_use_count(&store, 0, "claim Err 未发车不得计数");

    clear_execution_backends();
}

/// submit Err（发车失败，任务从未开始）= use_count 不动。
#[test]
fn submit_err_use_count不动() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(SubmitFailBackend { id: "local" }));

    let (store, _db) = open_store("use-count-submit-err");
    seed_experience(&store);
    let issue = new_issue_matched(&store, "修复 flakytest 假绿问题三");

    let err = dispatch_issue_core(&store, None, issue.id, "self", &actor(), None)
        .expect_err("submit 注入故障应 Err");
    assert!(err.contains("发车失败"), "submit 根因透传: {err}");
    assert_use_count(&store, 0, "submit Err 未发车不得计数");

    clear_execution_backends();
}
