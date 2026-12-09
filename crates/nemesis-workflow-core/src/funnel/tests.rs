//! B3.4 回灌漏斗矩阵（fake 驱动确定性测试）：② 臂收账回滚（claim 后中止 /
//! 发车失败收账+回退+⛔ 评论）/ 合并四件套注册表语义 / 身份口径唯一 /
//! tag 授予台账 / 代际闸（fail_dispatch_checked + cancel 竞态语义）/
//! 停车档案扫描内核。
//!
//! 进程级纪律（B2.4 / B3.2 同款 writer 侧隔离）：本模块是 core 测试二进制
//! 内 funnel 三静态表（PLACED/MERGED/ORPHAN_NOTED）的**唯一写入者**——独占
//! 键前缀 `b34-`、结尾清理（MERGE_SERIAL 只做锁语义验证不占表）。进程级
//! OnceLock 槽不装配：HANDOFF_WORKSPACE 判定走 [`scan_live_handoffs_in`]
//! 可测内核、BOARD_ESTOP 已由 gates/tests disengaged 首装（同「单测不装配
//! 零波及」先例）。本模块不写 plan 全局（RUNNING_PLANS/PLAN_CACHE 归
//! gates/tests）。

use std::sync::Arc;

use nemesis_board::IssueStatus;
use nemesis_board::models::NewIssue;
use nemesis_board::models::dispatch_state::{CANCELLED, DISPATCHED, FAILED};
use nemesis_board::store::BoardStore;

use super::{
    MERGE_SERIAL, MERGED, ORPHAN_NOTED, PLACED, funnel_abort_after_claim, handle_send_failure,
    scan_live_handoffs_in,
};
use crate::backend::{BackendAdmission, BackendCandidate, DispatchRequest, ExecutionBackend};
use crate::identity::NodeIdentity;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn unique_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-funneltest-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

fn open_store(name: &str) -> Arc<BoardStore> {
    Arc::new(BoardStore::open(&unique_dir(name).join("board.db"), "NB").expect("open store"))
}

fn actor() -> nemesis_board::Actor {
    nemesis_board::Actor::system("b34-test")
}

/// 发车链驱动用的假执行体（gates/tests 同形子集）。
struct FunnelFakeBackend;

impl ExecutionBackend for FunnelFakeBackend {
    fn id(&self) -> &str {
        "fake-funnel"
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
        Ok("fake-funnel-t1".into())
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
// ② 臂之一：claim 后状态转移失败回滚（不留幽灵 dispatched）
// ---------------------------------------------------------------------------

#[test]
fn 漏斗二臂_claim后中止_收账终结不留幽灵() {
    let store = open_store("funnel-abort");
    let issue = store
        .create_issue(NewIssue {
            title: "中止单".into(),
            ..Default::default()
        })
        .expect("create issue");
    let task = "b34-abort-1";

    // claim 成功（代际 0）→ 在途在场。
    let generation = store
        .try_claim_dispatch(task, issue.id, "node-a", &actor())
        .expect("claim");
    assert_eq!(generation, Some(0));
    assert!(store.has_active_dispatch(issue.id).expect("active"));
    assert_eq!(
        store.get_dispatch(task).expect("get").expect("row").state,
        DISPATCHED
    );

    // ② 臂收账：终结 + 账本 settle（内部 best-effort）。
    funnel_abort_after_claim(&store, task, "claim 后转移失败（测试）");

    let rec = store
        .get_dispatch(task)
        .expect("get")
        .expect("终态后行仍在（历史可查）");
    assert_eq!(rec.state, FAILED);
    assert!(rec.completed_at.is_some(), "终结时刻应落库");
    assert!(
        !store.has_active_dispatch(issue.id).expect("active"),
        "不留幽灵 dispatched"
    );
}

// ---------------------------------------------------------------------------
// ② 臂之二：发车失败统一收账（终结 + 状态回退 + ⛔ 评论 + 用户文案）
// ---------------------------------------------------------------------------

#[test]
fn 漏斗二臂_发车失败收账_状态回退与评论() {
    let store = open_store("funnel-sendfail");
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
        .expect("钉集群档（集群路径夹具；默认档=本地）");

    // 真实发车链（过五闸 + 派发行 + 状态转 in_progress）。
    crate::dispatch::dispatch_issue_core(
        &store,
        Some(Arc::new(FunnelFakeBackend)),
        issue.id,
        "node-a",
        &actor(),
        None,
    )
    .expect("首派应发车");
    assert_eq!(
        store.get_issue(issue.id).expect("get").status,
        IssueStatus::InProgress,
        "派发应转 in_progress"
    );
    let task_id = store
        .get_active_dispatch(issue.id)
        .expect("get active")
        .expect("发车后必有在途行")
        .task_id;

    // ② 臂收账（prev = 派发前 Backlog / 无指派）。
    let text = handle_send_failure(
        &store,
        issue.id,
        &task_id,
        IssueStatus::Backlog,
        None,
        None,
        "backend",
        "fake submit 失败",
    );

    // 用户可见文案形态。
    assert_eq!(text, "发车失败：[backend] fake submit 失败");
    // 派发行终态收账。
    let rec = store.get_dispatch(&task_id).expect("get").expect("row");
    assert_eq!(rec.state, FAILED);
    // 状态回退到派发前值。
    assert_eq!(
        store.get_issue(issue.id).expect("get").status,
        IssueStatus::Backlog,
        "送达失败=任务从未开始，状态应回退"
    );
    // ⛔ 系统评论在场（sweep 重试候选按前缀识别）。
    let comments = store.list_comments(issue.id).expect("comments");
    assert!(
        comments
            .iter()
            .any(|c| c.content.starts_with(nemesis_board::SEND_FAILURE_MARK)
                && c.content.contains("backend")),
        "应有 ⛔ 派发失败系统评论：{:?}",
        comments.iter().map(|c| &c.content).collect::<Vec<_>>()
    );
}

// ---------------------------------------------------------------------------
// ④ 合并四件套注册表语义（幂等 / 去重 / 串行闸）
// ---------------------------------------------------------------------------

#[test]
fn 合并四件套_幂等去重与串行闸语义() {
    // MERGED：同任务重复登记只算一次（幂等防线）。
    {
        let mut m = MERGED.lock().unwrap();
        assert!(m.insert("b34-m-1".to_string()), "首登成功");
        assert!(!m.insert("b34-m-1".to_string()), "重登被集合吸收");
        assert_eq!(m.iter().filter(|t| t.starts_with("b34-")).count(), 1);
        m.remove("b34-m-1");
    }

    // ORPHAN_NOTED：同 (task, reason) 只记首次，不同 reason 各记。
    {
        let mut n = ORPHAN_NOTED.lock().unwrap();
        assert!(n.insert(("b34-t1".to_string(), "无安置目录".to_string())));
        assert!(
            !n.insert(("b34-t1".to_string(), "无安置目录".to_string())),
            "同因重记被吸收"
        );
        assert!(n.insert(("b34-t1".to_string(), "另一原因".to_string())));
        assert_eq!(n.iter().filter(|(t, _)| t == "b34-t1").count(), 2);
        n.remove(&("b34-t1".to_string(), "无安置目录".to_string()));
        n.remove(&("b34-t1".to_string(), "另一原因".to_string()));
    }

    // PLACED：登记 → 消费读取 → 摘除。
    {
        let mut p = PLACED.lock().unwrap();
        p.insert(
            "b34-t2".to_string(),
            std::path::PathBuf::from("records/b34/execution/ts"),
        );
        assert_eq!(
            p.get("b34-t2").map(|v| v.display().to_string()).as_deref(),
            Some("records/b34/execution/ts")
        );
        assert!(p.remove("b34-t2").is_some());
        assert!(p.get("b34-t2").is_none());
    }

    // MERGE_SERIAL：持锁期间 try_lock 冲突，放锁后可再取（std Mutex）。
    {
        let g = MERGE_SERIAL.lock().expect("串行闸可取");
        assert!(MERGE_SERIAL.try_lock().is_err(), "持锁期间必须互斥");
        drop(g);
        assert!(MERGE_SERIAL.try_lock().is_ok(), "放锁后可再取");
    }
}

// ---------------------------------------------------------------------------
// 身份口径唯一（评审署名/缺口归属/记账身份统一接缝）
// ---------------------------------------------------------------------------

struct FixedIdentity(&'static str);

impl NodeIdentity for FixedIdentity {
    fn node_id(&self) -> &str {
        self.0
    }
}

#[test]
fn 身份口径唯一_node_identity桩稳定() {
    let id: Arc<dyn NodeIdentity> = Arc::new(FixedIdentity("node-b34"));
    assert_eq!(id.node_id(), "node-b34");
    // 同一实例反复取值稳定（署名/记账不可漂移）。
    assert_eq!(id.node_id(), id.node_id());
    // 第二实例独立取值（trait 对象多实例共存）。
    let other: Arc<dyn NodeIdentity> = Arc::new(FixedIdentity("node-other"));
    assert_eq!(other.node_id(), "node-other");
}

// ---------------------------------------------------------------------------
// tag 授予台账（合并语义：只增去重 + 新授予返回 + 回读）
// ---------------------------------------------------------------------------

#[test]
fn tag授予台账_合并语义_新授予返回_回读() {
    let store = open_store("funnel-grant");
    let s = |t: &str| t.to_string();

    // 首授全新：全部返回。
    let granted = store
        .grant_tags_to_node("b34-node-a", &[s("docker"), s("rust")])
        .expect("first grant");
    assert_eq!(granted, vec!["docker".to_string(), "rust".to_string()]);

    // 重授同集：零新授予（幂等）。
    let granted = store
        .grant_tags_to_node("b34-node-a", &[s("docker"), s("rust")])
        .expect("re-grant");
    assert!(granted.is_empty(), "重授不应有新授予：{granted:?}");

    // 大小写不敏感去重（eq_ignore_ascii_case 口径）。
    let granted = store
        .grant_tags_to_node("b34-node-a", &[s("RUST")])
        .expect("case grant");
    assert!(granted.is_empty(), "大小写变体不应算新授予：{granted:?}");

    // 增量授：只返回新到的。
    let granted = store
        .grant_tags_to_node("b34-node-a", &[s("rust"), s("cpp")])
        .expect("delta grant");
    assert_eq!(granted, vec!["cpp".to_string()]);

    // 第二节点隔离；台账回读全量。
    store
        .grant_tags_to_node("b34-node-b", &[s("cpp")])
        .expect("second node");
    let map = store.granted_tags_map().expect("map");
    assert_eq!(
        map.get("b34-node-a").map(|v| v.as_slice()),
        Some(&["docker".to_string(), "rust".to_string(), "cpp".to_string()][..])
    );
    assert_eq!(
        map.get("b34-node-b").map(|v| v.as_slice()),
        Some(&["cpp".to_string()][..])
    );
}

// ---------------------------------------------------------------------------
// 代际闸：fail_dispatch_checked（超时清扫 vs 写回回调竞态）+ cancel 竞态
// ---------------------------------------------------------------------------

#[test]
fn 代际闸_fail_dispatch_checked与cancel竞争语义() {
    let store = open_store("funnel-generation");
    let issue = store
        .create_issue(NewIssue {
            title: "代际单".into(),
            ..Default::default()
        })
        .expect("create issue");
    let task = "b34-generation-1";

    // 首派代际 0；赢者终结（代际匹配）。
    let generation = store
        .try_claim_dispatch(task, issue.id, "w1", &actor())
        .expect("claim 0");
    assert_eq!(generation, Some(0));
    let rec = store
        .fail_dispatch_checked(task, "sweep 超时", 0)
        .expect("checked fail")
        .expect("代际匹配=赢者应终结");
    assert_eq!(rec.state, FAILED);
    assert_eq!(rec.generation, 0);
    assert!(rec.completed_at.is_some());

    // 已终态再 fail：n==0 → Ok(None)（竞态输了，跳过）。
    let again = store
        .fail_dispatch_checked(task, "重复清扫", 0)
        .expect("checked fail");
    assert!(again.is_none(), "终态行不得二次终结：{again:?}");

    // 重派代际推进到 1（重派 = 新 task_id，生产派发链同形）；陈代际清扫
    // 被闸拒绝，新代际赢。
    let task2 = "b34-generation-2";
    let generation = store
        .try_claim_dispatch(task2, issue.id, "w1", &actor())
        .expect("claim 1");
    assert_eq!(generation, Some(1));
    let stale = store
        .fail_dispatch_checked(task2, "陈代际清扫", 0)
        .expect("checked fail");
    assert!(stale.is_none(), "陈代际必须被代际闸拒绝：{stale:?}");
    let rec = store
        .fail_dispatch_checked(task2, "新代际清扫", 1)
        .expect("checked fail")
        .expect("新代际应赢");
    assert_eq!(rec.generation, 1);

    // cancel 同款竞态语义：活跃行终结一次，再 cancel = Ok(None)。
    let task3 = "b34-generation-3";
    let generation = store
        .try_claim_dispatch(task3, issue.id, "w2", &actor())
        .expect("claim 2");
    assert_eq!(generation, Some(2));
    let rec = store
        .cancel_dispatch(task3, &actor())
        .expect("cancel")
        .expect("活跃行应被取消");
    assert_eq!(rec.state, CANCELLED);
    let again = store.cancel_dispatch(task3, &actor()).expect("cancel");
    assert!(again.is_none(), "已取消行不得二次取消：{again:?}");
}

// ---------------------------------------------------------------------------
// U-A 停车档案：扫描内核（损坏跳过 / 非 json 跳过 / 无 issue 字段跳过 /
// archive 子目录不扫 / 归档后熄灭）
// ---------------------------------------------------------------------------

#[test]
fn 停车档案_扫描内核_损坏跳过_归档清理() {
    let ws = unique_dir("funnel-handoff");
    let handoffs = ws.join("board").join("handoffs");
    std::fs::create_dir_all(&handoffs).expect("mkdir handoffs");
    let store = open_store("funnel-handoff-store");

    // 经 write_handoff 落一份在册档案（chain 走 verdict_chain_from）。
    let spec = nemesis_board::handoff::HandoffSpec {
        stop_kind: "test_stop",
        suggested_action: "manual_check",
        hint: "测试卡点：需要人工确认".to_string(),
        resume_entry: "issue.decision".to_string(),
        environment: serde_json::json!({ "node": "b34" }),
        attempted: Vec::new(),
    };
    let path = nemesis_board::handoff::write_handoff(
        &ws,
        "NB-341",
        341,
        &spec,
        nemesis_board::handoff::verdict_chain_from(&store, 341),
    )
    .expect("write handoff");
    assert!(
        path.starts_with(&handoffs),
        "档案应落 handoffs 目录：{}",
        path.display()
    );

    // 脏文件四形态：损坏 JSON / 无 issue 字段 / 非 json 扩展 / archive 子目录。
    std::fs::write(handoffs.join("NB-342.json"), "not json {{{").expect("corrupt file");
    std::fs::write(handoffs.join("NB-343.json"), r#"{"schema":1}"#).expect("no-issue file");
    std::fs::write(handoffs.join("NB-344.txt"), r#"{"issue":"NB-344"}"#).expect("non-json ext");
    let archive = handoffs.join("archive");
    std::fs::create_dir_all(&archive).expect("mkdir archive");
    std::fs::write(archive.join("NB-345.json"), r#"{"issue":"NB-345"}"#).expect("archived file");

    // 扫描：只剩在册的 NB-341。
    let scan = scan_live_handoffs_in(&ws);
    assert_eq!(
        scan.len(),
        1,
        "只应有 NB-341 在册：{:?}",
        scan.keys().collect::<Vec<_>>()
    );
    assert_eq!(
        scan.get("NB-341")
            .and_then(|v| v.get("issue"))
            .and_then(|v| v.as_str()),
        Some("NB-341")
    );

    // 归档 → 熄灭；再归档 = Ok(None)（缺席幂等）。
    let dest = nemesis_board::handoff::archive_handoff(&ws, "NB-341")
        .expect("archive")
        .expect("在册档案应归档出目标路径");
    assert!(
        dest.starts_with(&archive),
        "归档目标应在 archive/ 下：{}",
        dest.display()
    );
    assert!(
        scan_live_handoffs_in(&ws).is_empty(),
        "归档后「在等人」集合应熄灭"
    );
    let dest2 = nemesis_board::handoff::archive_handoff(&ws, "NB-341").expect("archive again");
    assert!(dest2.is_none(), "缺席档案归档应 Ok(None)：{dest2:?}");
}

// ---------------------------------------------------------------------------
// 恢复类动作清档内核（缺陷⑦回归锁）：archive_handoff_best_effort_in =
// 活跃档案 → archive/ 时间戳副本 + 在册扫描熄灭；缺席幂等不炸。消费方 =
// 恢复动作收口臂（web board plan confirm 发车 / board resume 受理 /
// reopen 族——planner 确认发车即清档，needs_user 徽标让位）。薄壳走
// HANDOFF_WORKSPACE（未装配 no-op），本测试走内核绕开进程级 OnceLock
//（单测不装配零波及纪律，模块头注记同源）。
// ---------------------------------------------------------------------------

#[test]
fn 恢复动作清档内核_归档熄灭_缺席幂等() {
    let ws = unique_dir("funnel-handoff-clear");
    let handoffs = ws.join("board").join("handoffs");
    std::fs::create_dir_all(&handoffs).expect("mkdir handoffs");
    let store = open_store("funnel-handoff-clear-store");

    let spec = nemesis_board::handoff::HandoffSpec {
        stop_kind: "test_stop",
        suggested_action: "manual_check",
        hint: "planner 清档回归锁夹具".to_string(),
        resume_entry: "issue.decision".to_string(),
        environment: serde_json::json!({ "node": "b34" }),
        attempted: Vec::new(),
    };
    nemesis_board::handoff::write_handoff(
        &ws,
        "NB-346",
        346,
        &spec,
        nemesis_board::handoff::verdict_chain_from(&store, 346),
    )
    .expect("write handoff");
    assert_eq!(scan_live_handoffs_in(&ws).len(), 1, "预置在册档案");

    // best_effort_in：归档 = 在册扫描熄灭 + archive/ 时间戳副本在场。
    super::archive_handoff_best_effort_in(&ws, "NB-346");
    assert!(
        scan_live_handoffs_in(&ws).is_empty(),
        "清档后「在等人」集合必须熄灭（needs_user 徽标让位）"
    );
    let archive = handoffs.join("archive");
    let archived_names: Vec<String> = std::fs::read_dir(&archive)
        .expect("archive dir")
        .collect::<Result<Vec<_>, _>>()
        .expect("read archive")
        .into_iter()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        archived_names.iter().any(|n| n.starts_with("NB-346.")),
        "archive/ 必须带时间戳副本（追溯不丢现场）：{archived_names:?}"
    );

    // 缺席幂等：无档案再清（同号/异号）= 静默 no-op 不炸。
    super::archive_handoff_best_effort_in(&ws, "NB-346");
    super::archive_handoff_best_effort_in(&ws, "NB-999");
    let _ = std::fs::remove_dir_all(&ws);
}
