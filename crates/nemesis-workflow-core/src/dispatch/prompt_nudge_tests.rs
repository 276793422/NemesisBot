//! build_dispatch_prompt 挑战诱导段注入回归锁（挑战回路计划批 2）：
//! `challenge_nudge=Some` → 「系统提示（挑战诱导）」段带原文渲染；
//! `None` → 段标题字节不进 prompt（首派/无诱导段 prompt 字节与历史一致，
//! 不破 prompt cache——与 attempt/review_feedback 等可选段同一契约）。
//! 批 5 追加：入口关闭期廉价确认段组装（gate marker 解析 + intent 比对）。

use nemesis_board::models::NewIssue;
use nemesis_board::store::BoardStore;

use super::{build_dispatch_prompt, cheap_confirm_section};

fn issue_via_store(title: &str) -> nemesis_board::models::Issue {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-nudgetest-{}-{title}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    store
        .create_issue(NewIssue {
            title: title.into(),
            ..Default::default()
        })
        .expect("create issue")
}

#[test]
fn challenge_nudge_rendered_when_present() {
    let issue = issue_via_store("nudge-present");
    let p = build_dispatch_prompt(
        &issue,
        None,
        None,
        None,
        None,
        Some("⚡ 挑战诱导（同签名失败连续 2 轮）：……\n```\n<CHALLENGE>\n```\n"),
    );
    assert!(p.contains("## 系统提示（挑战诱导）"), "{p}");
    assert!(p.contains("<CHALLENGE>"), "诱导段原文须逐字随包");
    // 段落在重派轮次段之后追加（组装顺序契约：系统提示收尾）。
    let pos_nudge = p.find("## 系统提示（挑战诱导）").unwrap();
    let pos_card = p.find(nemesis_board::TASK_CARD_HEADER).unwrap();
    assert!(pos_card < pos_nudge, "诱导段在任务卡之后");
}

#[test]
fn challenge_nudge_absent_keeps_prompt_untouched() {
    let issue = issue_via_store("nudge-absent");
    let p = build_dispatch_prompt(&issue, None, None, None, None, None);
    assert!(!p.contains("挑战诱导"), "None 时不得渲染该段");
    assert!(!p.contains("## 系统提示"), "{p}");
}

// ---------------------------------------------------------------------------
// 廉价确认段（挑战回路计划批 5）
// ---------------------------------------------------------------------------

/// gate marker + dispatch 行夹具：独立目录（不与 issue_via_store 共享，
/// marker 评论/派发行是持久态）。
fn confirm_fixture(title: &str) -> (BoardStore, nemesis_board::models::Issue, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-confirm-{}-{title}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = BoardStore::open(&dir.join("board.db"), "NB").expect("open store");
    let issue = store
        .create_issue(NewIssue {
            title: title.into(),
            ..Default::default()
        })
        .expect("create issue");
    (store, issue, dir)
}

fn seed_dispatch_and_gate(
    store: &BoardStore,
    issue: &nemesis_board::models::Issue,
    chains: u32,
    intent_anchor: &str,
) {
    store
        .insert_dispatch(
            "task-cf-1",
            issue.id,
            "node-w",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    store
        .finish_dispatch("task-cf-1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::system("board-review"),
            content: nemesis_board::render_gate_marker(chains, intent_anchor),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
        .unwrap();
}

#[test]
fn cheap_confirm_renders_when_gate_intent_matches() {
    let (store, issue, dir) = confirm_fixture("confirm-match");
    let anchor = nemesis_board::intent_fingerprint_of_issue(&issue, Some("node-w"));
    seed_dispatch_and_gate(&store, &issue, 2, &anchor);

    let section = cheap_confirm_section(&store, &issue).expect("intent 匹配必须渲染确认段");
    assert!(section.contains("挑战入口关闭·廉价确认"), "{section}");
    assert!(section.contains("已终结挑战链 2 条"), "{section}");
    assert!(section.contains("<CHALLENGE>"), "确认段须教确认块出口");
    assert!(
        section.contains("勿重复已知不可行路径"),
        "计划钦定句式：{section}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cheap_confirm_none_when_intent_changed_or_absent() {
    let (store, issue, dir) = confirm_fixture("confirm-changed");
    // 锚定指纹与现算不一致（单据被修订过）→ None（入口自动重开语义）。
    seed_dispatch_and_gate(&store, &issue, 2, "stale-hash");
    assert!(
        cheap_confirm_section(&store, &issue).is_none(),
        "intent 不匹配不得注入确认段"
    );

    // 无 marker 评论 → None（诚实降级）。
    let (store2, issue2, dir2) = confirm_fixture("confirm-absent");
    assert!(cheap_confirm_section(&store2, &issue2).is_none());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}
