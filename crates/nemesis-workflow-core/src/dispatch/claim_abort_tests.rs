//! 派发受理链故障注入回归锁（BUG-20261202-008/009）。
//!
//! 故障面 = 对 board.db 开第二连接（与 BoardStore 连接并存），用 SQLite
//! 触发器 `RAISE(ABORT)` / `DROP TABLE` 制造精确故障位：
//! - 触发器打 `issue_dispatch` 的 INSERT → `try_claim_dispatch` Err 而
//!   SELECT 闸（has_active_dispatch / current_generation）全过——复刻
//!   「begin 铸 task + 账本开账之后 claim 登记炸」的窗口；
//! - DROP `issue_dependency` 表 → `issue_to_view` 的 dependencies_of 炸
//!   而派发本体（claim INSERT / 状态转移 / 指派回填只写 issue / comment /
//!   activity / issue_subscriber / issue_dispatch，零接触依赖表——实测
//!   DROP comment 会打穿 transition 的系统状态评论，注释表不可作注入位）
//!   不受影响——复刻「派发已落定后视图组装炸」的窗口。
//!
//! 进程级纪律（tier_tests 同款）：注册表操作全程持
//! [`BACKEND_REGISTRY_TEST_LOCK`]、测试尾清空；不装配 estop 槽；每测
//! 独立临时库。

use std::sync::Arc;

use nemesis_board::models::{ExecutionTier, NewIssue};
use nemesis_board::store::BoardStore;

use super::dispatch_issue_core;
use crate::backend::{
    BACKEND_REGISTRY_TEST_LOCK, BackendAdmission, BackendCandidate, DispatchRequest,
    ExecutionBackend, clear_execution_backends, register_execution_backend,
};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-claimtest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// 开 store 并返回 db 路径（二连接故障注入需要）。
fn open_store(name: &str) -> (Arc<BoardStore>, std::path::PathBuf) {
    let db = unique_dir(name).join("board.db");
    let store = Arc::new(BoardStore::open(&db, "NB").expect("open store"));
    (store, db)
}

fn actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("claim-abort-test")
}

fn new_issue(store: &Arc<BoardStore>, title: &str) -> nemesis_board::models::Issue {
    store
        .create_issue(NewIssue {
            title: title.into(),
            ..Default::default()
        })
        .expect("create issue")
}

/// 在 issue_dispatch 的 INSERT 上装 ABORT 触发器（claim 故障注入）。
fn arm_claim_fault(db_path: &std::path::Path) {
    let conn = rusqlite::Connection::open(db_path).expect("二连接打开 board.db");
    conn.execute_batch(
        "CREATE TRIGGER claim_fault BEFORE INSERT ON issue_dispatch
         BEGIN SELECT RAISE(ABORT, 'fault-injection'); END;",
    )
    .expect("建 claim 故障触发器");
}

/// 记录型假执行体：begin 计数铸唯一 task_id，cancel 全量记录（收口断言
/// 载体），submit 恒 Ok。
struct RecordingBackend {
    id: &'static str,
    counter: std::sync::atomic::AtomicUsize,
    cancels: Arc<std::sync::Mutex<Vec<(String, String)>>>,
}

impl RecordingBackend {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            counter: std::sync::atomic::AtomicUsize::new(0),
            cancels: Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }
}

/// 手写 Clone（AtomicUsize 非 Clone）：cancels 共享同一 Arc（记录互通），
/// counter 在克隆体内从 0 起（测试单 begin 场景无影响）。
impl Clone for RecordingBackend {
    fn clone(&self) -> Self {
        Self {
            id: self.id,
            counter: std::sync::atomic::AtomicUsize::new(0),
            cancels: Arc::clone(&self.cancels),
        }
    }
}

impl ExecutionBackend for RecordingBackend {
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
        let n = self
            .counter
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        Ok(format!("{}-t{}", self.id, n))
    }

    fn submit(&self, _task_id: &str, req: DispatchRequest) -> Result<BackendAdmission, String> {
        Ok(BackendAdmission {
            canonical_worker: req.target,
            baseline_commit: None,
        })
    }

    fn cancel(&self, task_id: &str, reason: &str) -> Result<bool, String> {
        self.cancels
            .lock()
            .expect("cancel 记录锁")
            .push((task_id.to_string(), reason.to_string()));
        Ok(true)
    }

    fn status(&self) -> Result<(), String> {
        Ok(())
    }
}

/// 本地假执行体（id = "local"，begin 计数铸造；tier_tests LocalFakeBackend
/// 同款独立副本——测试模块夹具不跨文件共享）。
struct LocalMintBackend {
    counter: std::sync::atomic::AtomicUsize,
}

impl LocalMintBackend {
    fn new() -> Self {
        Self {
            counter: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl ExecutionBackend for LocalMintBackend {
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

// ---------------------------------------------------------------------------
// BUG-20261202-008：claim Err 臂收口（此前 `?` 上抛 = 幽灵 task + 永久
// open run）
// ---------------------------------------------------------------------------

#[test]
fn claim_err_远端臂_cancel收口不留幽灵() {
    let (store, db) = open_store("claim-err-remote");
    let issue = new_issue(&store, "claim 故障单");
    // 远端词目标要求集群档（档位闸：默认本地档收远端词 = 档位冲突）。
    store
        .set_issue_execution(issue.id, Some(ExecutionTier::Cluster), &actor())
        .expect("钉集群档");
    arm_claim_fault(&db);

    let backend = RecordingBackend::new("cluster");
    let err = dispatch_issue_core(
        &store,
        Some(Arc::new(backend.clone()) as Arc<dyn ExecutionBackend>),
        issue.id,
        "node-x",
        &actor(),
        None,
    )
    .expect_err("claim 注入故障应 Err 上抛");
    assert!(err.contains("fault-injection"), "错误应透传 DB 根因：{err}");

    // 收口断言：铸出的 task 必须 cancel（幽灵 task 回归锁）。
    let cancels = backend.cancels.lock().expect("cancel 记录锁").clone();
    assert_eq!(
        cancels.len(),
        1,
        "claim Err 臂应 cancel 铸出的 task（此前泄漏）：{cancels:?}"
    );
    assert!(
        cancels[0].1.contains("claim 登记失败"),
        "取消原因应注明 claim 失败：{:?}",
        cancels[0]
    );

    // 无幽灵行 + 状态未推进（Err 先于 in_progress 转移）。
    assert!(
        store.list_dispatches(issue.id).expect("rows").is_empty(),
        "claim Err 不得留下半截派发行"
    );
    assert_eq!(
        store.get_issue(issue.id).expect("get").status,
        nemesis_board::IssueStatus::Backlog,
        "claim Err 不得推进状态"
    );
}

#[test]
fn claim_err_本地臂_诚实上抛零副作用() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(LocalMintBackend::new()));

    let (store, db) = open_store("claim-err-local");
    let issue = new_issue(&store, "本地 claim 故障单");
    arm_claim_fault(&db);

    let err = dispatch_issue_core(&store, None, issue.id, "self", &actor(), None)
        .expect_err("claim 注入故障应 Err 上抛");
    assert!(err.contains("fault-injection"), "错误应透传 DB 根因：{err}");
    assert!(
        store.list_dispatches(issue.id).expect("rows").is_empty(),
        "claim Err 不得留下半截派发行"
    );
    assert_eq!(
        store.get_issue(issue.id).expect("get").status,
        nemesis_board::IssueStatus::Backlog,
        "claim Err 不得推进状态"
    );

    clear_execution_backends();
}

// ---------------------------------------------------------------------------
// BUG-20261202-009：派发已落定后视图组装失败降级最小视图（此前 `?` 上抛
// = 调用方误判派发失败）
// ---------------------------------------------------------------------------

#[test]
fn 派发成功_视图组装失败_降级最小视图不回滚结果() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(LocalMintBackend::new()));

    let (store, db) = open_store("view-degrade");
    let issue = new_issue(&store, "视图降级单");
    // DROP issue_dependency 表：issue_to_view 的 dependencies_of 炸（`?`
    // 传播），派发本体（claim/transition/assign 不触依赖表；transition 的
    // 系统评论写 comment 表——DROP comment 打面过宽会炸本体，实测）照常
    // 落定。dispatch_subissue_auto_core 也读此表（L1072 依赖闸）但本测
    // 驱动手动臂不经过。
    let conn = rusqlite::Connection::open(&db).expect("二连接打开 board.db");
    conn.execute_batch("DROP TABLE issue_dependency;")
        .expect("drop issue_dependency 表");

    let out = dispatch_issue_core(&store, None, issue.id, "self", &actor(), None)
        .expect("派发应成功（视图组装失败只降级不回滚）");
    assert_eq!(out["dispatched"], true, "派发结果必须如实报成功");
    assert_eq!(
        out["issue"]["view_degraded"], true,
        "降级视图必须带 view_degraded 标记：{}",
        out["issue"]
    );
    assert_eq!(out["issue"]["id"], issue.id);
    assert_eq!(out["issue"]["number"], issue.number.as_str());
    assert_eq!(out["task_id"].as_str().expect("task_id"), "local-t1");

    // 派发本体副作用全部在位（状态/指派/账行）。
    let after = store.get_issue(issue.id).expect("get");
    assert_eq!(after.status, nemesis_board::IssueStatus::InProgress);
    assert_eq!(after.assignee_id.as_deref(), Some("self"));
    assert_eq!(store.list_dispatches(issue.id).expect("rows").len(), 1);

    clear_execution_backends();
}
