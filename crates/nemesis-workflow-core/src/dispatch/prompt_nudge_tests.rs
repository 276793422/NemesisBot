//! build_dispatch_prompt 挑战诱导段注入回归锁（挑战回路计划批 2）：
//! `challenge_nudge=Some` → 「系统提示（挑战诱导）」段带原文渲染；
//! `None` → 段标题字节不进 prompt（首派/无诱导段 prompt 字节与历史一致，
//! 不破 prompt cache——与 attempt/review_feedback 等可选段同一契约）。
//! 批 5 追加：入口关闭期廉价确认段组装（gate 读取 + intent 比对）。
//! 批4-4 评论去 IPC 化：gate 机器事实迁 board.db `challenge_gate` 表，
//! 确认段改读表——「⛔ 挑战入口关闭」评论不再被机器消费（钉：只有
//! marker 评论、无 gate 行 = None）。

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

/// gate 行 + dispatch 行夹具：独立目录（gate 行/派发行是持久态）。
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

/// 派发史（node-w 一轮 DONE）+ 入口关闭记录（intent 锚 = `intent_anchor`）。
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
        .close_challenge_gate(issue.id, intent_anchor, chains)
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

    // 无 gate 行 → None（入口开放）。
    let (store2, issue2, dir2) = confirm_fixture("confirm-absent");
    assert!(cheap_confirm_section(&store2, &issue2).is_none());
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&dir2);
}

/// 批4-4 钉：入口关闭通知评论**不是机器契约**——只有 marker 评论（哪怕
/// 是旧版可解析形态、intent 与现算一致）、没有 gate 行 = 入口开放，确认
/// 段不注入。gate 机器事实只在 board.db `challenge_gate` 表。
#[test]
fn cheap_confirm_ignores_marker_comment_without_gate_row() {
    let (store, issue, dir) = confirm_fixture("confirm-comment-only");
    store
        .insert_dispatch(
            "task-cf-c1",
            issue.id,
            "node-w",
            &nemesis_board::Actor::agent("node-a"),
        )
        .unwrap();
    store
        .finish_dispatch("task-cf-c1", nemesis_board::models::dispatch_state::DONE)
        .unwrap();
    let current = nemesis_board::intent_fingerprint_in_store(&store, &issue, None);
    // 旧版 marker 形态（首行机械字段齐全且与现算 intent 一致）+ 新版
    // 人读通知各落一条——都不得让确认段复活。
    for content in [
        format!(
            "{} | chains=2 | intent={current}
本单终结挑战链 2 条达上限。",
            nemesis_board::CHALLENGE_GATE_MARKER
        ),
        nemesis_board::render_gate_marker(2),
    ] {
        store
            .add_comment(nemesis_board::NewComment {
                issue_id: issue.id,
                author: nemesis_board::Actor::system("board-review"),
                content,
                parent_id: None,
                ctype: nemesis_board::CommentType::System,
            })
            .unwrap();
    }
    assert!(
        store.challenge_gate_of(issue.id).unwrap().is_none(),
        "夹具前提：无 gate 行"
    );
    assert!(
        cheap_confirm_section(&store, &issue).is_none(),
        "marker 评论不得被机器消费"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 诱导段载荷行（批4-5 评论去 IPC 化：`challenge_nudge` 表）
// ---------------------------------------------------------------------------

/// 载荷行夹具：独立目录（载荷行是持久态）。
fn nudge_fixture(title: &str) -> (BoardStore, nemesis_board::models::Issue, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "nemesis-core-nudge-row-{}-{title}",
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

/// 批4-5 钉：诱导段机器事实只在 `challenge_nudge` 载荷行——只有 marker
/// 评论（旧版注入载体形态）、无载荷行 = None（诱导评论不再被机器消费）。
#[test]
fn challenge_nudge_ignores_marker_comment_without_payload_row() {
    let (store, issue, dir) = nudge_fixture("nudge-comment-only");
    store
        .add_comment(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::system("board-review"),
            content: format!(
                "{}失败第 1 拍（旧版注入载体形态）：……\n<CHALLENGE>",
                nemesis_board::CHALLENGE_NUDGE_MARKER
            ),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
        .unwrap();
    assert!(
        super::challenge_nudge_section(&store, issue.id, None).is_none(),
        "marker 评论不得被机器消费（载荷行缺席）"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 载荷行在场 → 渲染 + 轮次绑定（行 `created_at` 不早于最新派发才生效）。
#[test]
fn challenge_nudge_reads_payload_row_with_round_binding() {
    let (store, issue, dir) = nudge_fixture("nudge-row");
    let body = format!(
        "{}失败第 1 拍：schema 全文……\n<CHALLENGE>",
        nemesis_board::CHALLENGE_NUDGE_MARKER
    );
    store
        .add_challenge_nudge(nemesis_board::NewComment {
            issue_id: issue.id,
            author: nemesis_board::Actor::system("board-review"),
            content: body.clone(),
            parent_id: None,
            ctype: nemesis_board::CommentType::System,
        })
        .unwrap();
    let got = super::challenge_nudge_section(&store, issue.id, None)
        .expect("无派发史不过滤 = 载荷行在场必须渲染");
    assert_eq!(got, body, "载荷行原文逐字随包（trim 后）");
    // 轮次绑定：cut 晚于行 created_at（行更旧 = 上轮诱导已消费）→ None。
    let created = store
        .challenge_nudge_of(issue.id)
        .unwrap()
        .expect("夹具前提：载荷行在场")
        .created_at;
    assert!(
        super::challenge_nudge_section(&store, issue.id, Some(created + 1)).is_none(),
        "行早于最新派发 = 上轮诱导已消费，不再注入"
    );
    assert!(
        super::challenge_nudge_section(&store, issue.id, Some(created)).is_some(),
        "行不早于最新派发 = 对本轮生效"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// 空载荷行（防御性：生产写入路径 marker 校验挡空串，只有迁移/手工落库
/// 可能产生）不渲染段标题——诚实 None。
#[test]
fn challenge_nudge_empty_payload_row_renders_none() {
    let (store, issue, dir) = nudge_fixture("nudge-empty-row");
    // 对 board.db 二连接直插空载荷行（绕过 marker 校验；rusqlite
    // dev-dep 故障注入先例同形态）。
    let raw = rusqlite::Connection::open(dir.join("board.db")).unwrap();
    raw.execute(
        "INSERT INTO challenge_nudge (issue_id, content, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![issue.id, "   ", 1],
    )
    .unwrap();
    assert!(
        super::challenge_nudge_section(&store, issue.id, None).is_none(),
        "空载荷行不得渲染诱导段标题"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
