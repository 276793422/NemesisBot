//! `retrigger_issue_review` 单一入口 e2e — ISOLATED test binary（复用
//! `history_search_e2e.rs` 的隔离模式）。
//!
//! WHY not in-lib (`handlers/board/tests.rs`)：`REVIEW_RETRIGGER_HOOK` 是
//! 进程级 OnceLock 钩子槽——lib 测试二进制里既有
//! `agt_review_retrigger_gate_hook_and_trace` 自称「本测试是唯一安装点」，
//! 其步骤③前提是「钩子仍未安装 → 诚实报错」。任何在 lib 内条件装钩子的
//! 兄弟测试与它并行跑都构成安装点竞争，测试序不定 = 前提漂移（2026-12-04
//! 实录：NB-55 修复新增直测在 lib 内先装钩子，既有测试 unwrap_err 撞
//! Ok 假红）。本二进制独占进程 = OnceLock 初态恒 None：先确定性断言
//! 「缺钩子诚实报错」，再安装 recorder 验证正常/escalated 两臂——全程
//! 无条件分支、无测试序依赖。不要移回 lib tests——兄弟测试共享进程级
//! 钩子槽 = 隔离即刻丢失。
//!
//! board feature 关 = 被测函数不进编译，文件级门随 feature 进出。
#![cfg(feature = "board")]

use nemesis_board::assignment::Actor;
use nemesis_board::models::{IssueStatus, NewIssue};
use nemesis_web::handlers::board::{retrigger_issue_review, set_review_retrigger_hook};
use std::sync::{Arc, Mutex};

#[test]
fn retrigger_shared_entry_missing_hook_then_both_arms() {
    let dir = std::env::temp_dir().join(format!(
        "nb_board_retrig_e2e_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis()
    ));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let store =
        Arc::new(nemesis_board::BoardStore::open(&dir.join("board.db"), "NB").expect("open store"));
    let actor = Actor::admin("itest");
    let issue = store
        .create_issue(NewIssue {
            title: "NB-55 复评单一入口".into(),
            creator: actor.clone(),
            ..Default::default()
        })
        .expect("create issue");
    store
        .transition_issue(issue.id, IssueStatus::InProgress, &actor)
        .expect("-> in_progress");
    store
        .transition_issue(issue.id, IssueStatus::InReview, &actor)
        .expect("-> in_review");

    // ① 缺钩子（新进程 OnceLock 恒 None）→ 诚实报错，不静默 no-op。
    let err = retrigger_issue_review(&store, store.get_issue(issue.id).unwrap(), actor.clone())
        .expect_err("missing hook must error honestly");
    assert!(err.contains("钩子未安装"), "{err}");

    // ② 安装 recorder（本进程唯一安装点，确定性）。
    let fired: Arc<Mutex<Vec<i64>>> = Arc::new(Mutex::new(Vec::new()));
    let fired2 = fired.clone();
    set_review_retrigger_hook(Arc::new(move |id: i64| {
        fired2.lock().unwrap().push(id);
    }))
    .expect("first install must succeed");

    // ③ 正常臂：escalated=false + RECOVERY_RETRIGGER_REVIEW 留痕评论 +
    //    钩子收到 issue.id。
    let escalated =
        retrigger_issue_review(&store, store.get_issue(issue.id).unwrap(), actor.clone())
            .expect("normal retrigger ok");
    assert!(!escalated);
    assert!(
        store
            .list_comments(issue.id)
            .unwrap()
            .iter()
            .any(|c| c.content.contains(nemesis_board::RECOVERY_RETRIGGER_REVIEW)),
        "正常臂留痕 = RECOVERY_RETRIGGER_REVIEW 锚"
    );
    assert_eq!(
        fired.lock().unwrap().as_slice(),
        &[issue.id],
        "钩子必须收到 issue.id"
    );

    // ④ escalated 臂：最近 auto_decide=parent_escalate_human → 打回重开
    //    返回 true + remediation_reset 纪元键落盘 + ESCALATED 前缀评论 +
    //    钩子再次发车。
    store
        .add_activity(
            issue.id,
            &actor,
            "auto_decide",
            Some(r#"{"decision":"parent_escalate_human"}"#),
        )
        .expect("record auto_decide");
    let escalated2 =
        retrigger_issue_review(&store, store.get_issue(issue.id).unwrap(), actor.clone())
            .expect("escalated retrigger ok");
    assert!(escalated2);
    assert!(
        store
            .get_meta(&format!("remediation_reset:{}", issue.id))
            .unwrap()
            .is_some(),
        "打回重开必须落 remediation_reset 纪元键"
    );
    assert!(
        store.list_comments(issue.id).unwrap().iter().any(|c| c
            .content
            .contains(nemesis_board::RECOVERY_RETRIGGER_ESCALATED)),
        "escalated 留痕 = RECOVERY_RETRIGGER_ESCALATED 锚"
    );
    assert_eq!(fired.lock().unwrap().len(), 2, "escalated 臂钩子再次发车");

    // ⑤ 非 in_review 诚实拒绝（终态后不可重触发）。
    store
        .transition_issue(issue.id, IssueStatus::Cancelled, &actor)
        .expect("-> cancelled");
    let err = retrigger_issue_review(&store, store.get_issue(issue.id).unwrap(), actor.clone())
        .expect_err("non in_review must be rejected");
    assert!(err.contains("in_review"), "{err}");
    assert_eq!(fired.lock().unwrap().len(), 2, "拒绝臂不发动钩子");

    let _ = std::fs::remove_dir_all(&dir);
}
