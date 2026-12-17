//! flow 导入派发臂四面回归（BUG-20261206-082）：flow 臂未对齐双档执行/
//! 停车池/兜底三件套的统一语义——
//! - 面 2：pinned 节点名是模板一等声明，却既不落档（issue 行无痕迹，
//!   停车进池后 sweep 重派丢钉住、matcher 任意选节点）也不携带档位意志
//!   （默认本地档下派发核心档位闸恒「档位冲突」，钉住的单永远派不出去）；
//! - 面 3：无 pinned + 本地档（默认）照走匹配器/兜底阶梯选集群节点 →
//!   档位冲突恒 Err（auto_core 同形态走本地 self 执行，语义劈叉）；
//! - 面 1：停车评论不带 PARK_NOTICE_MARK + flow 单 origin 非 planner →
//!   park 池永不收录（准入 SQL 只认 origin=planner 或评论含标记），
//!   「等待节点上线由 sweep 承接」是假承诺；
//! - 面 4：兜底命中缺三件套（标签授予 / ⚠ 评论 / 容量问询闸），与
//!   auto_core 兜底臂语义劈叉。
//!
//! 进程级纪律（variants_tests 同款）：不装配注册表——本地执行器缺席时
//! self 臂诚实 Err，⛔ 评论文案即路由证据（「本地执行器未装配」= 走了
//! 本地臂）；每测独立临时库。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nemesis_board::models::ExecutionTier;
use nemesis_board::models::NewIssue;
use nemesis_board::store::BoardStore;
use nemesis_board::{AssignmentType, IssueStatus, PARK_NOTICE_MARK, PeerCandidate};

use super::{dispatch_issue_for_flow_core, dispatch_subissue_auto_core};
use crate::backend::{
    BACKEND_REGISTRY_TEST_LOCK, BackendAdmission, BackendCandidate, DispatchRequest,
    ExecutionBackend, clear_execution_backends,
};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-flowtest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

fn actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("b37-test")
}

fn candidate() -> PeerCandidate {
    PeerCandidate {
        id: "node-b37".into(),
        name: "Node-B37".into(),
        role: "worker".into(),
        tags: vec![],
        capabilities: vec![],
        professions: vec![],
        tier: None,
        runtime_backend: None,
    }
}

/// 容量可配的假集群执行体：单候选 node-b37，begin 计数铸 task。
struct FlowBackend {
    inflight_cap: Option<u32>,
    counter: AtomicUsize,
}

impl FlowBackend {
    fn new(inflight_cap: Option<u32>) -> Arc<Self> {
        Arc::new(Self {
            inflight_cap,
            counter: AtomicUsize::new(0),
        })
    }
}

impl ExecutionBackend for FlowBackend {
    fn id(&self) -> &str {
        "fake-flow-b37"
    }

    fn declares(&self) -> Vec<BackendCandidate> {
        vec![candidate()]
    }

    fn can_run(&self, _req: &DispatchRequest) -> Result<bool, String> {
        Ok(true)
    }

    fn max_inflight(&self, _node_id: &str) -> Option<u32> {
        self.inflight_cap
    }

    fn supports_file_anchor(&self, _node_id: &str) -> bool {
        true
    }

    fn begin(&self, _req: &DispatchRequest) -> Result<String, String> {
        Ok(format!(
            "b37-t{}",
            self.counter.fetch_add(1, Ordering::SeqCst) + 1
        ))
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

fn issue_of(
    store: &Arc<BoardStore>,
    title: &str,
    required_role: Option<&str>,
    required_tags: Vec<String>,
) -> nemesis_board::Issue {
    store
        .create_issue(NewIssue {
            title: title.into(),
            required_role: required_role.map(str::to_string),
            required_tags,
            ..Default::default()
        })
        .expect("create issue")
}

fn backend_closure(
    b: &Arc<FlowBackend>,
) -> impl Fn(&str) -> Option<Arc<dyn ExecutionBackend>> + '_ {
    move |t: &str| {
        if t == "node-b37" {
            Some(b.clone() as Arc<dyn ExecutionBackend>)
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// 面 2：pinned 节点名 = 一等声明——显式集群档 + 指派落行，过档位闸派发
// ---------------------------------------------------------------------------

#[test]
fn flow钉住节点名_显式集群档落行_过档位闸派发() {
    let store = open_store("flow-pin-node");
    let issue = issue_of(&store, "flow 钉住节点单", None, vec![]);
    let b = FlowBackend::new(None);
    let bof = backend_closure(&b);

    // 缺陷形态（修复前）：模板钉节点名 + 默认本地档 → 派发核心档位闸
    // 「档位冲突」恒 Err（⛔ 评论、钉住的单永远派不出去）。
    let ok = dispatch_issue_for_flow_core(
        &store,
        &[candidate()],
        &bof,
        None,
        &issue,
        Some("node-b37"),
        &actor(),
    );
    assert!(ok, "钉住节点名应作为一等声明落档后派发成功");

    let fresh = store.get_issue(issue.id).expect("get");
    assert_eq!(
        fresh.execution,
        Some(ExecutionTier::Cluster),
        "钉住节点名 = 集群概念，应落显式集群档（面 2）"
    );
    assert_eq!(
        fresh.assignee,
        Some(AssignmentType::Worker),
        "钉住应落指派行（跨停车/sweep 保留）"
    );
    assert_eq!(fresh.assignee_id.as_deref(), Some("node-b37"));
    assert_eq!(
        fresh.status,
        IssueStatus::InProgress,
        "派发成功转 in_progress"
    );
}

// ---------------------------------------------------------------------------
// 面 2+1+4c：pinned 满载停车进池（评论带标记）→ sweep 承接钉住同一节点
// ---------------------------------------------------------------------------

#[test]
fn flow钉住满载停车进池_sweep重派钉住同一节点() {
    let store = open_store("flow-pin-cap");
    let issue = issue_of(&store, "flow 钉住满载单", None, vec![]);
    let full = FlowBackend::new(Some(1));
    let bof = backend_closure(&full);

    // 满载制造：另一单在 node-b37 有活跃派发行（在途计数源 = 活跃行）。
    let other = issue_of(&store, "占载单", None, vec![]);
    store
        .try_claim_dispatch("b37-load", other.id, "node-b37", &actor())
        .expect("claim")
        .expect("首占成功");

    let ok = dispatch_issue_for_flow_core(
        &store,
        &[candidate()],
        &bof,
        None,
        &issue,
        Some("node-b37"),
        &actor(),
    );
    assert!(!ok, "目标满载应停车不派（容量问询闸，面 4c）");

    // 停车进池：flow 单 origin 非 planner，池准入只认评论标记——
    // 评论必须带 PARK_NOTICE_MARK（面 1）。
    let pool = store.list_dispatch_park_candidates().expect("pool");
    assert!(
        pool.contains(&issue.id),
        "flow 停车单必须进 park 池（评论标记准入）：{pool:?}"
    );
    let comments = store.list_comments(issue.id).expect("comments");
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains(PARK_NOTICE_MARK)),
        "停车评论必须带 PARK_NOTICE_MARK：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );

    // sweep 承接（容量恢复）：auto_core 显式指派臂钉住同一节点——
    // pinned 落档的语义跨停车保留（面 2 的承接面）。
    let free = FlowBackend::new(None);
    let bof2 = backend_closure(&free);
    let out = dispatch_subissue_auto_core(
        None,
        &store,
        &[candidate()],
        &bof2,
        &[], // 专家名册：本测不涉专家阶梯（空名册直跳 self 语义）
        issue.id,
        &actor(),
        true,
    )
    .expect("auto dispatch");
    assert!(out.is_some(), "容量恢复后 sweep（auto_core）应承接钉住单");
    let fresh = store.get_issue(issue.id).expect("get");
    assert_eq!(
        fresh.assignee_id.as_deref(),
        Some("node-b37"),
        "sweep 重派必须钉住同一节点（pinned 跨池保留）"
    );
}

// ---------------------------------------------------------------------------
// 面 3：无 pinned + 本地档（默认）= 本地 self 执行，不走匹配器
// ---------------------------------------------------------------------------

#[test]
fn flow无钉住_本地档_走self本地臂() {
    // 注册表是进程级全局（backend/tests 同款纪律）：首行取串行锁 + 清场，
    // 保证「本地执行器缺席」前提不被并行测试的注册残留翻转。
    let _serial = BACKEND_REGISTRY_TEST_LOCK.blocking_lock();
    clear_execution_backends();
    let store = open_store("flow-local-self");
    // required_role=worker：若走匹配器必命中 node-b37——缺陷形态（修复前）
    // 匹配器命中集群节点 → 档位冲突恒 Err。
    let issue = issue_of(&store, "flow 本地档单", Some("worker"), vec![]);
    let b = FlowBackend::new(None);
    let bof = backend_closure(&b);

    // 本地执行器缺席（注册表已清场）→ self 臂诚实 Err 不派。
    let ok =
        dispatch_issue_for_flow_core(&store, &[candidate()], &bof, None, &issue, None, &actor());
    assert!(!ok, "本地执行器缺席时 self 臂诚实不派");

    let comments = store.list_comments(issue.id).expect("comments");
    let joined = comments
        .iter()
        .map(|c| c.content.as_str())
        .collect::<Vec<_>>()
        .join(";");
    assert!(
        joined.contains("本地执行器未装配"),
        "无钉住 + 本地档必须走本地 self 臂（⛔ 文案=路由证据）：{joined}"
    );
    assert!(
        !joined.contains("档位冲突"),
        "本地档自动选型不得产出注定被档位闸拒绝的集群目标：{joined}"
    );
    let fresh = store.get_issue(issue.id).expect("get");
    assert_eq!(fresh.execution, None, "本地档不应落显式档");
}

// ---------------------------------------------------------------------------
// 面 1：无匹配停车——评论带 PARK_NOTICE_MARK，进 park 池
// ---------------------------------------------------------------------------

#[test]
fn flow无匹配停车_评论带park标记_进池() {
    let store = open_store("flow-park-pool");
    // required_role=qa（词表外转标签，候选无标签 → 匹配全灭）；
    // board_cfg None = 兜底关，诚实停车。
    let issue = issue_of(&store, "flow 停车单", Some("qa"), vec![]);
    let issue = store
        .set_issue_execution(issue.id, Some(ExecutionTier::Cluster), &actor())
        .expect("钉集群档");
    let b = FlowBackend::new(None);
    let bof = backend_closure(&b);

    let ok =
        dispatch_issue_for_flow_core(&store, &[candidate()], &bof, None, &issue, None, &actor());
    assert!(!ok, "无匹配且兜底关应停车");

    let comments = store.list_comments(issue.id).expect("comments");
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains(PARK_NOTICE_MARK)),
        "停车评论必须带 PARK_NOTICE_MARK（池准入标记）：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    let pool = store.list_dispatch_park_candidates().expect("pool");
    assert!(
        pool.contains(&issue.id),
        "flow 停车单必须进 park 池（origin 非 planner 只认标记）：{pool:?}"
    );
}

// ---------------------------------------------------------------------------
// 面 4：兜底命中三件套——⚠ 评论 + 标签授予（容量闸归 4c 由钉住满载测钉）
// ---------------------------------------------------------------------------

#[test]
fn flow兜底命中_警告评论_标签授予() {
    let store = open_store("flow-fallback");
    // required_tags=rust（候选无标签 → 匹配全灭）；兜底 Role 档松弛
    // 丢标签命中 node-b37。
    let issue = issue_of(&store, "flow 兜底单", None, vec!["rust".into()]);
    let issue = store
        .set_issue_execution(issue.id, Some(ExecutionTier::Cluster), &actor())
        .expect("钉集群档");
    let b = FlowBackend::new(None);
    let bof = backend_closure(&b);
    let cfg = nemesis_config::BoardFlagConfig::default(); // dispatch_fallback 默认 Role

    let ok = dispatch_issue_for_flow_core(
        &store,
        &[candidate()],
        &bof,
        Some(&cfg),
        &issue,
        None,
        &actor(),
    );
    assert!(ok, "兜底开应松弛命中派发");

    let comments = store.list_comments(issue.id).expect("comments");
    assert!(
        comments
            .iter()
            .any(|c| c.content.contains('⚠') && c.content.contains("已授予标签 [rust]")),
        "兜底命中应落 ⚠ 评论 + 标签授予注记（对齐 auto_core 兜底臂）：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
    let granted = store.granted_tags_map().expect("granted");
    assert!(
        granted
            .get("node-b37")
            .map(|t| t.iter().any(|x| x == "rust"))
            .unwrap_or(false),
        "缺失标签应授予目标节点（board_meta 台账）：{granted:?}"
    );
    let fresh = store.get_issue(issue.id).expect("get");
    assert_eq!(
        fresh.status,
        IssueStatus::InProgress,
        "兜底派发成功转 in_progress"
    );
}

/// BUG-20261217-031 横向扫回归锁：auto_core 兜底 ⚠ 评论在 sweep 重试
/// 循环同 target 不重打——fallback 派出 begin 失败 → 停车 → sweep 每
/// tick 重走兜底臂，无去重 = 每 20s 重打一条刷屏。target 变化（候选池
/// 变化）照打新评论。
#[test]
fn auto_core兜底警告_sweep重试同target不重打() {
    struct FailingBeginCluster;
    impl ExecutionBackend for FailingBeginCluster {
        fn id(&self) -> &str {
            "fake-b37-fail"
        }
        fn declares(&self) -> Vec<BackendCandidate> {
            vec![candidate()]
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
            Err("集群执行器受理失败（停车重试形态）".to_string())
        }
        fn submit(
            &self,
            _task_id: &str,
            _req: DispatchRequest,
        ) -> Result<BackendAdmission, String> {
            unreachable!("begin 已 Err，submit 不达")
        }
        fn cancel(&self, _task_id: &str, _reason: &str) -> Result<bool, String> {
            Ok(true)
        }
        fn status(&self) -> Result<(), String> {
            Ok(())
        }
    }
    let b: Arc<dyn ExecutionBackend> = Arc::new(FailingBeginCluster);
    let bof = move |t: &str| (t == "node-b37").then(|| b.clone());

    let store = open_store("auto-warn-dedup");
    // required_tags=rust（候选无标签 → 匹配全灭）；兜底 Role 档松弛命中。
    let issue = issue_of(&store, "兜底警告去重单", None, vec!["rust".into()]);
    let issue = store
        .set_issue_execution(issue.id, Some(ExecutionTier::Cluster), &actor())
        .expect("钉集群档");
    let cfg = nemesis_config::BoardFlagConfig::default(); // fallback 默认 Role

    let warn_count = |store: &Arc<BoardStore>, id: i64| -> usize {
        store
            .list_comments(id)
            .expect("comments")
            .iter()
            .filter(|c| c.content.contains("⚠ 无人匹配"))
            .count()
    };

    // 首派：⚠ 打出 → begin Err = 停车（装配侧进 park 池）。
    assert!(
        dispatch_subissue_auto_core(
            Some(&cfg),
            &store,
            &[candidate()],
            &bof,
            &[],
            issue.id,
            &actor(),
            true,
        )
        .is_err(),
        "begin 失败 = 派发 Err（停车）"
    );
    assert_eq!(warn_count(&store, issue.id), 1, "首派一条 ⚠");

    // sweep 重试 ×2（每 tick 重走兜底臂）：同 target ⚠ 不重打。
    for _ in 0..2 {
        assert!(
            dispatch_subissue_auto_core(
                Some(&cfg),
                &store,
                &[candidate()],
                &bof,
                &[],
                issue.id,
                &actor(),
                true,
            )
            .is_err()
        );
    }
    assert_eq!(
        warn_count(&store, issue.id),
        1,
        "sweep 重试同 target ⚠ 不重打（缺陷本体 = 旧代码这里变 3）"
    );
}
