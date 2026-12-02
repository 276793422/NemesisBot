//! 看板执行团队双档（B4 ① 分发语义矩阵）：档位前置闸 + 本地臂单元测试。
//!
//! 覆盖面（对应双档计划 B4 ①「两档×手动/自动×重派不越界」的核心可测层）：
//! - [`parse_local_receiver`] 词表（self/SELF/expert:slug/空 slug/集群节点名）；
//! - 档位冲突**双向** loud 拒绝（默认本地档收到集群节点名 / 集群档收到
//!   本地词 self），且冲突单零副作用（无派发行、状态不动、无评论）——
//!   分闸在入口最前（先于五闸与 backend 解析），一处语义覆盖全部调用方
//!   （手动/flow/autopilot/sweep 重试）；
//! - 本地臂 happy path（self / expert:slug 接收者 → 注册表 "local" backend
//!   发车 → in_progress + 指派回填 + local- 前缀 task）；
//! - 本地执行器缺席（注册表无 "local"）= 诚实拒绝；
//! - 显式指派档位交叉闸（自动波：本地档指派集群节点 / 集群档指派 self
//!   均 loud 拒绝，不悄悄换道）。
//!
//! 进程级纪律（variants_tests 同款）：注册表操作全程持
//! [`BACKEND_REGISTRY_TEST_LOCK`]、测试尾清空；不装配 estop 槽（未装配 =
//! 闸放行，gates/tests 已验内核）；不写 plan 全局 / funnel 三静态表；
//! 每测独立临时库。

use std::sync::Arc;

use nemesis_board::assignment::AssignmentType;
use nemesis_board::models::dispatch_state::DISPATCHED;
use nemesis_board::models::{ExecutionTier, NewIssue};
use nemesis_board::store::BoardStore;

use super::{dispatch_issue_core, dispatch_subissue_auto_core, parse_local_receiver};
use crate::backend::{
    BACKEND_REGISTRY_TEST_LOCK, BackendAdmission, BackendCandidate, DispatchRequest,
    ExecutionBackend, clear_execution_backends, register_execution_backend,
};

// ---------------------------------------------------------------------------
// 夹具（variants_tests 同款独立临时库）
// ---------------------------------------------------------------------------

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-tierest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

fn actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("tier-test")
}

fn new_issue(store: &Arc<BoardStore>, title: &str) -> nemesis_board::models::Issue {
    store
        .create_issue(NewIssue {
            title: title.into(),
            ..Default::default()
        })
        .expect("create issue")
}

/// 本地假执行体：注册表 id = "local"，计数器铸唯一 `local-t{n}`，submit
/// 成功回 admission（canonical_worker = 接收者词，无基线）。预检/受理均
/// 不可失败——本文件只验证档位路由语义，故障位变体归 variants_tests。
struct LocalFakeBackend {
    counter: std::sync::atomic::AtomicUsize,
}

impl LocalFakeBackend {
    fn new() -> Self {
        Self {
            counter: std::sync::atomic::AtomicUsize::new(0),
        }
    }
}

impl ExecutionBackend for LocalFakeBackend {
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
// ① 词表：parse_local_receiver
// ---------------------------------------------------------------------------

#[test]
fn 本地接收者词表解析() {
    // self（大小写不敏感）= 通用子agent
    assert!(matches!(
        parse_local_receiver("self"),
        Some(super::LocalReceiver::General)
    ));
    assert!(matches!(
        parse_local_receiver("SELF"),
        Some(super::LocalReceiver::General)
    ));
    assert!(matches!(
        parse_local_receiver(" Self "),
        Some(super::LocalReceiver::General)
    ));
    // expert:<slug> = 专家子agent
    assert!(
        matches!(
            parse_local_receiver("expert:cpp"),
            Some(super::LocalReceiver::Expert(ref s)) if s == "cpp"
        ),
        "expert:cpp 应解析为专家接收者"
    );
    // 非本地词 = None（集群节点名/空 slug/空串）
    assert!(parse_local_receiver("node-b36").is_none());
    assert!(parse_local_receiver("expert:").is_none());
    assert!(parse_local_receiver("").is_none());
}

// ---------------------------------------------------------------------------
// ② 档位冲突双向预检（零副作用）
// ---------------------------------------------------------------------------

#[test]
fn 默认本地档_集群节点名_档位冲突拒绝零副作用() {
    let store = open_store("tier-local-conflict");
    // 存量不迁移（决议 #5）：新建单无 execution → 默认本地档，无需钉。
    let issue = new_issue(&store, "本地档冲突单");
    assert_eq!(issue.execution, None, "新建单不表态");
    let (tier, source) = store.effective_execution(&issue).expect("resolve");
    assert_eq!(tier, ExecutionTier::Local);
    assert!(
        source.contains("默认档"),
        "无项目归属来源注记 = 默认档：{source}"
    );

    let err = dispatch_issue_core(&store, None, issue.id, "node-b36", &actor(), None)
        .expect_err("本地档收集群节点名应档位冲突拒绝");
    assert!(
        err.contains("档位冲突") && err.contains("本地档") && err.contains("node-b36"),
        "错误应指明档位冲突与接收者：{err}"
    );

    // 零副作用：状态不动 / 无派发行 / 无评论（分闸在五闸前）。
    assert_eq!(
        store.get_issue(issue.id).expect("get").status,
        nemesis_board::IssueStatus::Backlog,
        "档位冲突拒派不得改状态"
    );
    assert!(
        store.list_dispatches(issue.id).expect("rows").is_empty(),
        "档位冲突拒派不得写派发行"
    );
    assert!(
        store.list_comments(issue.id).expect("comments").is_empty(),
        "档位冲突拒派不得落评论"
    );
}

#[test]
fn 集群档_本地词_档位冲突拒绝零副作用() {
    let store = open_store("tier-cluster-conflict");
    let issue = new_issue(&store, "集群档冲突单");
    let issue = store
        .set_issue_execution(issue.id, Some(ExecutionTier::Cluster), &actor())
        .expect("钉集群档");
    // backend=None：分闸先于「集群未运行」臂——错误必须是档位冲突而非缺集群。
    let err = dispatch_issue_core(&store, None, issue.id, "self", &actor(), None)
        .expect_err("集群档收本地词应档位冲突拒绝");
    assert!(
        err.contains("档位冲突") && err.contains("集群档") && err.contains("self"),
        "错误应指明档位冲突与接收者：{err}"
    );
    assert!(
        !err.contains("集群未运行"),
        "分闸先于 backend 解析，不得误报集群未运行：{err}"
    );
    assert!(
        store.list_dispatches(issue.id).expect("rows").is_empty(),
        "档位冲突拒派不得写派发行"
    );
}

// ---------------------------------------------------------------------------
// ③ 本地臂 happy path（self / expert:slug）
// ---------------------------------------------------------------------------

#[test]
fn 本地臂_happy_path_self与expert接收者() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(LocalFakeBackend::new()));

    let store = open_store("tier-local-happy");
    let issue = new_issue(&store, "本地派发单");

    // self 接收者（默认本地档；backend=None = 集群面缺席也无关——本地臂走注册表）
    let out = dispatch_issue_core(&store, None, issue.id, "self", &actor(), None)
        .expect("self 本地派发应成功");
    assert_eq!(out["dispatched"], true);
    let task_id = out["task_id"].as_str().expect("task_id");
    assert!(
        task_id.starts_with("local-"),
        "本地臂 task_id 应带 local- 前缀：{task_id}"
    );

    // 状态推进 + 指派回填（接收者词）
    let after = store.get_issue(issue.id).expect("get");
    assert_eq!(after.status, nemesis_board::IssueStatus::InProgress);
    assert_eq!(after.assignee, Some(AssignmentType::Worker));
    assert_eq!(after.assignee_id.as_deref(), Some("self"));

    // 账本行：worker_id = 接收者词，活跃态
    let rows = store.list_dispatches(issue.id).expect("rows");
    assert_eq!(rows.len(), 1, "一次派发一行账");
    assert_eq!(rows[0].worker_id, "self");
    assert_eq!(rows[0].state, DISPATCHED);

    // expert 接收者：路由本地臂（同一注册表 backend），词原样下行为 target
    let issue2 = new_issue(&store, "专家派发单");
    let out2 = dispatch_issue_core(&store, None, issue2.id, "expert:cpp", &actor(), None)
        .expect("expert:cpp 本地派发应成功");
    assert_eq!(out2["dispatched"], true);
    let rows2 = store.list_dispatches(issue2.id).expect("rows");
    assert_eq!(rows2.len(), 1);
    assert_eq!(rows2[0].worker_id, "expert:cpp");
    let after2 = store.get_issue(issue2.id).expect("get");
    assert_eq!(after2.assignee_id.as_deref(), Some("expert:cpp"));

    clear_execution_backends();
}

#[test]
fn 本地执行器缺席_诚实拒绝() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();

    let store = open_store("tier-local-absent");
    let issue = new_issue(&store, "无本地执行器单");
    let err = dispatch_issue_core(&store, None, issue.id, "self", &actor(), None)
        .expect_err("本地执行器缺席应诚实拒绝");
    assert!(
        err.contains("本地执行器未装配"),
        "错误应指明本地执行器缺席：{err}"
    );
    assert!(
        store.list_dispatches(issue.id).expect("rows").is_empty(),
        "缺席拒绝不得写派发行"
    );
    assert_eq!(
        store.get_issue(issue.id).expect("get").status,
        nemesis_board::IssueStatus::Backlog,
        "缺席拒绝不得改状态"
    );
}

// ---------------------------------------------------------------------------
// ④ 显式指派档位交叉闸（自动波）
// ---------------------------------------------------------------------------

#[test]
fn 自动波_显式指派档位交叉冲突双向拒绝() {
    let store = open_store("tier-assign-conflict");
    let backend_of = |_node: &str| -> Option<Arc<dyn ExecutionBackend>> { None };

    // 本地档（默认）+ 显式指派集群节点名 → 拒
    let i1 = new_issue(&store, "本地档指派集群节点");
    store
        .assign_issue(
            i1.id,
            Some(AssignmentType::Worker),
            Some("node-b36".into()),
            &actor(),
        )
        .expect("assign");
    let err1 =
        dispatch_subissue_auto_core(None, &store, &[], &backend_of, &[], i1.id, &actor(), false)
            .expect_err("本地档指派集群节点应档位冲突拒绝");
    assert!(
        err1.contains("档位冲突") && err1.contains("本地档") && err1.contains("node-b36"),
        "错误应指明指派档位冲突：{err1}"
    );

    // 集群档 + 显式指派 self → 拒
    let i2 = new_issue(&store, "集群档指派self");
    store
        .set_issue_execution(i2.id, Some(ExecutionTier::Cluster), &actor())
        .expect("钉集群档");
    store
        .assign_issue(
            i2.id,
            Some(AssignmentType::Worker),
            Some("self".into()),
            &actor(),
        )
        .expect("assign");
    let err2 =
        dispatch_subissue_auto_core(None, &store, &[], &backend_of, &[], i2.id, &actor(), false)
            .expect_err("集群档指派 self 应档位冲突拒绝");
    assert!(
        err2.contains("档位冲突") && err2.contains("集群档") && err2.contains("self"),
        "错误应指明指派档位冲突：{err2}"
    );

    // 双拒均零副作用（自动波 Err 由触发器纪律处置，不写派发行）
    assert!(store.list_dispatches(i1.id).expect("rows").is_empty());
    assert!(store.list_dispatches(i2.id).expect("rows").is_empty());
}

#[test]
fn 自动波_本地档无指派_默认self发车() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(LocalFakeBackend::new()));

    let store = open_store("tier-auto-self");
    let issue = new_issue(&store, "自动波本地默认单");
    let backend_of = |node: &str| -> Option<Arc<dyn ExecutionBackend>> {
        crate::backend::execution_backend_by_id(node)
    };

    let out = dispatch_subissue_auto_core(
        None,
        &store,
        &[],
        &backend_of,
        &[],
        issue.id,
        &actor(),
        false,
    )
    .expect("自动波本地档默认 self 应成功");
    let out = out.expect("应有派发结果");
    assert_eq!(out["dispatched"], true);
    let after = store.get_issue(issue.id).expect("get");
    assert_eq!(
        after.assignee_id.as_deref(),
        Some("self"),
        "本地档无指派默认 self"
    );
    assert_eq!(after.status, nemesis_board::IssueStatus::InProgress);

    clear_execution_backends();
}

// ---------------------------------------------------------------------------
// ⑤ 送达失败重派不越界（sweep 档位臂）
// ---------------------------------------------------------------------------

#[test]
fn 送达失败重派_本地档恒本档内_不落集群阶梯() {
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    register_execution_backend(Arc::new(LocalFakeBackend::new()));

    let store = open_store("tier-redispatch-local");
    use super::pick_send_failure_redispatch_target;

    // 末次派发 = 专家词 → 原样延续（重试同一专家，不越界）
    let i1 = new_issue(&store, "专家重试单");
    dispatch_issue_core(&store, None, i1.id, "expert:cpp", &actor(), None).expect("派发");
    assert_eq!(
        pick_send_failure_redispatch_target(&store, &[], i1.id),
        Some("expert:cpp".to_string()),
        "本地档末次专家词应原样延续"
    );

    // 末次派发 = self → 延续 self
    let i2 = new_issue(&store, "self重试单");
    dispatch_issue_core(&store, None, i2.id, "self", &actor(), None).expect("派发");
    assert_eq!(
        pick_send_failure_redispatch_target(&store, &[], i2.id),
        Some("self".to_string())
    );

    // 历史残留（改档前集群词/混档旧行）：词表外回落 "self"，绝不落集群节点
    let i3 = new_issue(&store, "残留回落单");
    store
        .try_claim_dispatch("legacy-cluster-row", i3.id, "node-b36", &actor())
        .expect("直写历史残留行");
    assert_eq!(
        pick_send_failure_redispatch_target(&store, &[], i3.id),
        Some("self".to_string()),
        "词表外历史残留应回落 self 不越界"
    );

    // 无任何派发行 → 默认 "self"（本地档自动池常量）
    let i4 = new_issue(&store, "无行回落单");
    assert_eq!(
        pick_send_failure_redispatch_target(&store, &[], i4.id),
        Some("self".to_string())
    );

    clear_execution_backends();
}
