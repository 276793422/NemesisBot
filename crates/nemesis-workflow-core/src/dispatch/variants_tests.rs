//! B3.6 执行体变体韧性矩阵（计划「FakeBackend 变体：正常/超时/失败/崩溃/
//! 乱序回报——核心对异常执行体的韧性」的落地面）。
//!
//! 变体 → 核心反应的映射（诚实图谱）：
//! - **正常**：funnel/tests（② 臂首派半段）+ gates 套件全链已覆盖，不重复。
//! - **超时/不可用**：`backend.status()` Err → dispatch_issue_core 预检
//!   fail-fast（gates 后、begin/claim 前）——零副作用干净拒。
//! - **失败**：begin Err = 未受理（账本未开账）零副作用；submit Err =
//!   漏斗②臂全链收账（真 prev 快照回退 + ⛔ 评论 + 指派回滚 + 行终结）。
//! - **崩溃**：trait 面无进程模型——panic 不在核心截获（agent loop 工具
//!   边界 catch_unwind 兜底；幽灵行回收由超时清扫 + 代际闸承接，B3.4 ⑥
//!   已测）。核心可测韧性落点 = **原子占用闸**（BUG-2 根修）：并发次派
//!   撞活跃 claim → 败者 backend.cancel 叫停 + Err + 不写行不留幽灵。
//! - **乱序回报**：终态报告乱序到达——按 task_id 寻址 + 代际闸判新旧，
//!   顺序无关；真流（超时清扫 → 重派 → 迟到报告被拒 → 再派）走通一遍。
//!
//! 进程级纪律（B2.4/B3.2/B3.4/B3.5 同款 writer 侧隔离）：本模块不装配
//! 任何进程级槽（touchpoint 钩子归 lifecycle/tests 首装；BOARD_ESTOP
//! disengaged 已由 gates/tests 首装——派发闸全程放行）；不写 plan 全局、
//! 不写 funnel 三静态表；每测独立临时库；cancel_log 为 backend 实例本地。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use nemesis_board::IssueStatus;
use nemesis_board::models::dispatch_state::FAILED;
use nemesis_board::models::{ExecutionTier, NewIssue};
use nemesis_board::store::BoardStore;

use super::dispatch_issue_core;
use crate::backend::{BackendAdmission, BackendCandidate, DispatchRequest, ExecutionBackend};

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-variantest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

fn actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("b36-test")
}

/// 行为可脚本化的变体执行体：计数铸 task_id（b36-t{n}），四故障位
/// 独立拨杆（status/begin/submit Err + cancel 捕获）。
struct VariantBackend {
    fail_status: bool,
    fail_begin: bool,
    fail_submit: bool,
    counter: AtomicUsize,
    cancel_log: Arc<std::sync::Mutex<Vec<String>>>,
}

impl VariantBackend {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            fail_status: false,
            fail_begin: false,
            fail_submit: false,
            counter: AtomicUsize::new(0),
            cancel_log: Arc::new(std::sync::Mutex::new(Vec::new())),
        })
    }

    /// 三故障位脚本化构造（status/begin/submit Err 各自独立拨杆）。
    fn scripted(fail_status: bool, fail_begin: bool, fail_submit: bool) -> Arc<Self> {
        Arc::new(Self {
            fail_status,
            fail_begin,
            fail_submit,
            counter: AtomicUsize::new(0),
            cancel_log: Arc::new(std::sync::Mutex::new(Vec::new())),
        })
    }
}

impl ExecutionBackend for VariantBackend {
    fn id(&self) -> &str {
        "fake-variant-b36"
    }

    fn declares(&self) -> Vec<BackendCandidate> {
        vec![BackendCandidate {
            id: "node-b36".into(),
            name: "Node-B36".into(),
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
        if self.fail_begin {
            return Err("begin 失败（b36 脚本）".into());
        }
        Ok(format!(
            "b36-t{}",
            self.counter.fetch_add(1, Ordering::SeqCst) + 1
        ))
    }

    fn submit(&self, _task_id: &str, req: DispatchRequest) -> Result<BackendAdmission, String> {
        if self.fail_submit {
            return Err("submit 失败（b36 脚本）".into());
        }
        Ok(BackendAdmission {
            canonical_worker: req.target,
            baseline_commit: None,
        })
    }

    fn cancel(&self, task_id: &str, _reason: &str) -> Result<bool, String> {
        self.cancel_log.lock().unwrap().push(task_id.to_string());
        Ok(true)
    }

    fn status(&self) -> Result<(), String> {
        if self.fail_status {
            Err("执行器不可用（假超时）".into())
        } else {
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// 超时/不可用变体：预检 fail-fast，零副作用干净拒
// ---------------------------------------------------------------------------

#[test]
fn 预检失败_执行器不可用零副作用干净拒() {
    let store = open_store("variant-status");
    let issue = store
        .create_issue(NewIssue {
            title: "预检拒单".into(),
            ..Default::default()
        })
        .expect("create issue");
    let issue = store
        .set_issue_execution(
            issue.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（预检拒单 集群路径夹具）");
    let b = VariantBackend::scripted(true, false, false);

    let err = dispatch_issue_core(&store, Some(b), issue.id, "node-b36", &actor(), None)
        .expect_err("预检失败应拒派");
    assert!(
        err.contains("执行器不可用"),
        "错误应透传 backend.status 原文：{err}"
    );

    // 零副作用：状态不动 / 无派发行 / 无评论（⛔ 尚未到发车阶段）。
    assert_eq!(
        store.get_issue(issue.id).expect("get").status,
        IssueStatus::Backlog,
        "预检拒派不得改状态"
    );
    assert!(
        store.list_dispatches(issue.id).expect("rows").is_empty(),
        "预检拒派不得写派发行（begin/claim 未发生）"
    );
    assert!(
        store.list_comments(issue.id).expect("comments").is_empty(),
        "预检拒派不得落评论"
    );
}

// ---------------------------------------------------------------------------
// 失败变体之一：begin Err = 未受理，账本未开账，零副作用
// ---------------------------------------------------------------------------

#[test]
fn 受理一段失败_begin错误零副作用干净拒() {
    let store = open_store("variant-begin");
    let issue = store
        .create_issue(NewIssue {
            title: "begin 拒单".into(),
            ..Default::default()
        })
        .expect("create issue");
    let issue = store
        .set_issue_execution(
            issue.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（begin 拒单 集群路径夹具）");
    let b = VariantBackend::scripted(false, true, false);

    let err = dispatch_issue_core(&store, Some(b), issue.id, "node-b36", &actor(), None)
        .expect_err("begin 失败应拒派");
    assert!(err.contains("begin 失败"), "错误应透传 begin 原文：{err}");

    assert_eq!(
        store.get_issue(issue.id).expect("get").status,
        IssueStatus::Backlog,
        "begin Err=未受理，状态不得动"
    );
    assert!(
        store.list_dispatches(issue.id).expect("rows").is_empty(),
        "begin Err=账本未开账，不得有派发行"
    );
    assert!(
        store.list_comments(issue.id).expect("comments").is_empty(),
        "begin Err 不得落评论"
    );
}

// ---------------------------------------------------------------------------
// 失败变体之二：submit Err = 漏斗②臂全链收账（真 prev 快照回退）
// ---------------------------------------------------------------------------

#[test]
fn 发车失败_漏斗二臂全链收账() {
    let store = open_store("variant-submit");
    let issue = store
        .create_issue(NewIssue {
            title: "发车失败单".into(),
            ..Default::default()
        })
        .expect("create issue");
    let issue = store
        .set_issue_execution(
            issue.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（发车失败单 集群路径夹具）");
    let b = VariantBackend::scripted(false, false, true);

    let err = dispatch_issue_core(&store, Some(b), issue.id, "node-b36", &actor(), None)
        .expect_err("submit 失败应报发车失败");
    assert!(
        err.starts_with("发车失败：[fake-variant-b36]"),
        "错误文案应为漏斗②臂统一形态：{err}"
    );

    // ② 臂效果面（经真链的 prev 快照 = 派发前 Backlog/无指派）：
    // 行终结 FAILED / 状态回退 / 指派回滚 / ⛔ 评论 / 无活跃行。
    let task_id = "b36-t1";
    let rec = store
        .get_dispatch(task_id)
        .expect("get")
        .expect("行应已写后终结");
    assert_eq!(rec.state, FAILED);
    assert!(!store.has_active_dispatch(issue.id).expect("active"));
    let fresh = store.get_issue(issue.id).expect("get");
    assert_eq!(
        fresh.status,
        IssueStatus::Backlog,
        "发车失败=任务从未开始，状态回退"
    );
    assert!(fresh.assignee.is_none(), "指派应回滚：{:?}", fresh.assignee);
    assert!(
        fresh.assignee_id.is_none(),
        "指派 id 应回滚：{:?}",
        fresh.assignee_id
    );
    let comments = store.list_comments(issue.id).expect("comments");
    assert!(
        comments
            .iter()
            .any(|c| c.content.starts_with(nemesis_board::SEND_FAILURE_MARK)),
        "应有 ⛔ 派发失败系统评论：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
}

// ---------------------------------------------------------------------------
// 崩溃变体（核心可测落点 = 占用闸双层防线）：次派撞活跃 claim →
// ① 查重闸先于铸 task 的 fail-fast（零远端副作用）；② store 级原子
// 占用（try_claim None）；真并发窗口的 claim-None 臂（backend.cancel
// 叫停败者）由竞态时序决定，确定性测试到 store 原语层
// ---------------------------------------------------------------------------

#[test]
fn 占用闸双层防线_次派零远端副作用() {
    let store = open_store("variant-race");
    let issue = store
        .create_issue(NewIssue {
            title: "竞态单".into(),
            ..Default::default()
        })
        .expect("create issue");
    let issue = store
        .set_issue_execution(
            issue.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（竞态单 集群路径夹具）");

    // 活跃 claim 在场（胜者已占用，尚未转状态的并发时间窗形态）。
    let generation = store
        .try_claim_dispatch("b36-winner", issue.id, "node-b36", &actor())
        .expect("claim")
        .expect("首占应成功");
    assert_eq!(generation, 0);

    let b = VariantBackend::new();
    let cancel_log = b.cancel_log.clone();
    let err = dispatch_issue_core(
        &store,
        Some(b.clone()),
        issue.id,
        "node-b36",
        &actor(),
        None,
    )
    .expect_err("撞活跃 claim 应拒派");
    assert!(
        err.contains("已有进行中的派发"),
        "错误应为占用闸文案：{err}"
    );

    // 第一层（查重闸 fail-fast）：闸先于铸 task——败者连 begin 都未发生
    // （counter 仍 0、cancel_log 空）= 零远端副作用，无任务需要叫停。
    assert_eq!(b.counter.load(Ordering::SeqCst), 0, "查重闸必须先于 begin");
    assert!(
        cancel_log.lock().unwrap().is_empty(),
        "无铸出任务即无 cancel 面次派零远端副作用"
    );

    // 第二层（store 原子占用原语）：同 issue 再 claim = None（BUG-2
    // 占用闸的最后防线；真并发窗口里 dispatch_issue_core 的 claim-None
    // 臂据此叫停败者 backend.cancel——时序由并发调度决定，原语层确定性
    // 断言）。
    let loser = store
        .try_claim_dispatch("b36-loser", issue.id, "node-b36", &actor())
        .expect("claim");
    assert!(
        loser.is_none(),
        "原子占用：同 issue 二次 claim 必须 None：{loser:?}"
    );
    assert!(
        store.get_dispatch("b36-loser").expect("get").is_none(),
        "败者不得写派发行（幽灵防线）"
    );

    // 胜者行原样在场（未被次派触碰）。
    let winner = store.get_dispatch("b36-winner").expect("get").expect("row");
    assert_eq!(winner.generation, 0);
    assert!(store.has_active_dispatch(issue.id).expect("active"));
}

// ---------------------------------------------------------------------------
// 乱序回报变体：终态报告乱序到达——task_id 寻址 + 代际闸判新旧，
// 顺序无关；真流（超时清扫 → 重派 → 迟到报告被拒 → 再派可恢复）
// ---------------------------------------------------------------------------

#[test]
fn 乱序回报_代际闸真流可恢复() {
    let store = open_store("variant-reorder");
    let issue = store
        .create_issue(NewIssue {
            title: "乱序单".into(),
            ..Default::default()
        })
        .expect("create issue");
    let issue = store
        .set_issue_execution(
            issue.id,
            Some(nemesis_board::models::ExecutionTier::Cluster),
            &actor(),
        )
        .expect("钉集群档（乱序单 集群路径夹具）");
    let b = VariantBackend::new();

    // 第一派：task b36-t1，代际 0，状态 in_progress。
    dispatch_issue_core(
        &store,
        Some(b.clone()),
        issue.id,
        "node-b36",
        &actor(),
        None,
    )
    .expect("第一派应发车");
    // 超时清扫收账（代际匹配）。
    let rec = store
        .fail_dispatch_checked("b36-t1", "超时清扫", 0)
        .expect("checked fail")
        .expect("代际 0 应赢");
    assert_eq!(rec.state, FAILED);

    // 重派：状态回 Backlog（rollback 原语——in_progress→backlog 非法
    // 转移，回退走漏斗②臂同款回滚原语）→ 第二派 task b36-t2，代际 1。
    store
        .rollback_dispatch_failure(issue.id, IssueStatus::Backlog, None, None, &actor())
        .expect("回滚 Backlog");
    dispatch_issue_core(
        &store,
        Some(b.clone()),
        issue.id,
        "node-b36",
        &actor(),
        None,
    )
    .expect("第二派应发车");

    // 乱序回报两形态（都晚到）：
    // ① 第一派的重复终态报告 → 终态行不得二次终结 = Ok(None)；
    // ② 第二派的陈代际报告（gen 0 ≠ 当前 1）→ 代际闸拒。
    let late_dup = store
        .fail_dispatch_checked("b36-t1", "迟到的重复报告", 0)
        .expect("checked fail");
    assert!(late_dup.is_none(), "终态行重复报告必须被闸拒：{late_dup:?}");
    let stale = store
        .fail_dispatch_checked("b36-t2", "陈代际报告", 0)
        .expect("checked fail");
    assert!(stale.is_none(), "陈代际报告必须被闸拒：{stale:?}");

    // 新代际正常终态 + 状态回退 → 第三派可恢复（代际 2，task b36-t3）。
    let rec = store
        .cancel_dispatch("b36-t2", &actor())
        .expect("cancel")
        .expect("新代际应可终结");
    assert_eq!(rec.generation, 1);
    store
        .rollback_dispatch_failure(issue.id, IssueStatus::Backlog, None, None, &actor())
        .expect("回滚 Backlog");
    dispatch_issue_core(&store, Some(b), issue.id, "node-b36", &actor(), None)
        .expect("第三派应发车（乱序回报后可恢复）");
    let rec = store
        .get_dispatch("b36-t3")
        .expect("get")
        .expect("第三派行应在");
    assert_eq!(rec.generation, 2);
    assert!(store.has_active_dispatch(issue.id).expect("active"));
}

// ---------------------------------------------------------------------------
// 执行型单据项目归属闸（NB-52 错根链修复②）：集群档 + exec 锚点 + 无项目
// 归属 = fail-closed 拒派（exec 锚点评审重放根 = 单据项目目录，无项目回
// 落权威端主 workspace 根 → 与 worker 交付目录错位假 FAIL）；补挂项目 /
// 非 exec 锚点放行（拓扑零回归）。闸在预检/发车之前 = 零副作用。
// ---------------------------------------------------------------------------

#[test]
fn 集群档exec锚点无项目归属fail_closed拒派() {
    let store = open_store("exec-anchor-project-gate");
    let ac_exec = "[CHECK] exec:cargo test\n[CHECK] re:交付完成";
    let b = VariantBackend::new();

    // 臂1：集群档 + exec 锚点 + 无项目 → 拒派，错误带补挂引导，零副作用。
    let issue = store
        .create_issue(NewIssue {
            title: "exec锚点无项目".into(),
            acceptance_criteria: Some(ac_exec.into()),
            ..Default::default()
        })
        .expect("create issue");
    let issue = store
        .set_issue_execution(issue.id, Some(ExecutionTier::Cluster), &actor())
        .expect("钉集群档（exec 归属闸 集群路径夹具）");
    let err = dispatch_issue_core(
        &store,
        Some(b.clone()),
        issue.id,
        "node-b36",
        &actor(),
        None,
    )
    .expect_err("无项目 exec 单应拒派");
    assert!(
        err.contains("执行型单据缺项目归属"),
        "错误应点名缺项目归属：{err}"
    );
    assert!(err.contains("issue.update"), "错误应带补挂引导：{err}");
    assert_eq!(
        store.get_issue(issue.id).expect("get").status,
        IssueStatus::Backlog,
        "归属闸拒派不得改状态"
    );
    assert!(
        store.list_dispatches(issue.id).expect("rows").is_empty(),
        "归属闸拒派不得写派发行"
    );
    assert!(
        store.list_comments(issue.id).expect("comments").is_empty(),
        "归属闸拒派不得写评论"
    );

    // 臂2：同单补挂项目（issue.update project_id 同语义）→ 放行。
    let project = store
        .create_project(
            "exec-gate-p",
            "归属闸放行夹具",
            None,
            "📦",
            "",
            None,
            None,
            "project-dev",
        )
        .expect("create project");
    let patched = store
        .update_issue(
            issue.id,
            &nemesis_board::models::IssuePatch {
                project_id: Some(project.id),
                ..Default::default()
            },
            &actor(),
        )
        .expect("挂项目");
    assert_eq!(patched.project_id, Some(project.id));
    let out = dispatch_issue_core(
        &store,
        Some(b.clone()),
        issue.id,
        "node-b36",
        &actor(),
        None,
    )
    .expect("挂项目后应放行");
    assert_eq!(out["dispatched"], serde_json::json!(true));

    // 臂3：非 exec 锚点（re:）+ 无项目 → 放行（拓扑零回归）。
    let issue3 = store
        .create_issue(NewIssue {
            title: "非exec无项目".into(),
            acceptance_criteria: Some("[CHECK] re:交付完成".into()),
            ..Default::default()
        })
        .expect("create issue");
    let issue3 = store
        .set_issue_execution(issue3.id, Some(ExecutionTier::Cluster), &actor())
        .expect("钉集群档（exec 归属闸 对照臂夹具）");
    let out3 = dispatch_issue_core(&store, Some(b), issue3.id, "node-b36", &actor(), None)
        .expect("非 exec 无项目单应放行");
    assert_eq!(out3["dispatched"], serde_json::json!(true));
}
