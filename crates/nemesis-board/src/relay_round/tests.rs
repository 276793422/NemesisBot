//! relay_round 回归锁（统一异常处置工作流批 4 评论去 IPC 化）：旧评论
//! marker 行 → 轮次生命周期重建 / 旧诱导评论 → 载荷行重建；迁移一次性、
//! 幂等、set-or-keep、失败不落旗标。

use super::*;
use crate::assignment::Actor;
use crate::models::{Comment, CommentType, NewComment};
use std::path::PathBuf;

fn store_in_dir(name: &str) -> (BoardStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("nb-relay-round-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let store = BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    (store, dir)
}

/// 直接构造一条评论行（纯函数夹具：时序 = 调用方给的 id / created_at）。
fn comment(id: i64, issue_id: i64, author: &Actor, content: &str, created_at: i64) -> Comment {
    Comment {
        id,
        issue_id,
        author: author.clone(),
        content: content.to_string(),
        parent_id: None,
        ctype: CommentType::System,
        created_at,
    }
}

fn system_comment(issue_id: i64, content: &str) -> NewComment {
    NewComment {
        issue_id,
        author: Actor::system("board-review"),
        content: content.to_string(),
        parent_id: None,
        ctype: CommentType::System,
    }
}

/// 升级前的三种系统评论原文（人读行 + marker 行，与旧写者逐字一致）。
const LEGACY_DISPATCH_HANDOFF: &str = "🔀 同因 UNSURE 连续 2 轮无法定案 → 接力确认派发 → node-c\nrelay: dispatch → node-c（handoff，上游 node-b）";
const LEGACY_DISPATCH_SELF: &str = "🔀 同因 UNSURE 连续 2 轮无法定案 → 无可换后继，原 worker 带前轮基础自继续（#1/2）\nrelay: dispatch → self（self-relay #1，上游 node-b）";
const LEGACY_REJECT: &str = "↩️ 接力 worker node-c 判定上游交付方向性错误（reject），已按移交差距清单退回原 worker node-b 定向整改（上游新交付后走常规评审）。\nrelay: reject → redispatch node-b（退回上游，接力 node-c）";
const LEGACY_CONFIRMED: &str =
    "relay: confirmed（接力确认闭合：上游 node-b 的交付经后继核验验收通过，本单收货）";

#[test]
fn legacy_dispatch_marker_line_parses_both_forms() {
    let handoff = parse_legacy_dispatch(LEGACY_DISPATCH_HANDOFF).expect("handoff 解析");
    assert_eq!(
        handoff,
        LegacyDispatch {
            form: RelayForm::Handoff,
            upstream: "node-b".into(),
            target: "node-c".into(),
            self_round: 0,
        }
    );

    let this = parse_legacy_dispatch(LEGACY_DISPATCH_SELF).expect("自继续解析");
    assert_eq!(
        this,
        LegacyDispatch {
            form: RelayForm::SelfRelay,
            upstream: "node-b".into(),
            target: "node-b".into(),
            self_round: 1,
        },
        "自继续目标 = 上游 worker 本人"
    );

    assert_eq!(
        parse_legacy_dispatch("relay: dispatch → self（self-relay #3，上游 w）")
            .map(|d| d.self_round),
        Some(3),
        "轮序取 marker 行 #N"
    );
    assert!(
        parse_legacy_dispatch("普通系统评论，无 marker").is_none(),
        "无 marker 行 = None"
    );
    assert!(
        parse_legacy_dispatch("relay: dispatch → x（handoff）").is_none(),
        "无「上游」段 = None（旧上游回查同款诚实降级）"
    );
}

#[test]
fn rebuild_rounds_replays_lifecycle_events_in_comment_order() {
    let sys = Actor::system("board-review");
    let worker = Actor::agent("node-c");
    let comments = vec![
        comment(1, 7, &sys, LEGACY_DISPATCH_SELF, 100),
        comment(2, 7, &worker, "已续完\nRELAY_DISPOSAL: confirm", 101),
        // 上一轮未闭合时再次接力（后继交付又被评审 UNSURE）——照开新轮。
        comment(3, 7, &sys, LEGACY_DISPATCH_HANDOFF, 102),
        comment(4, 7, &worker, "RELAY_DISPOSAL: reject\n- 方向性差距 A", 103),
        comment(5, 7, &sys, LEGACY_REJECT, 104),
        comment(
            6,
            7,
            &sys,
            "🔀 同因 UNSURE 连续 2 轮无法定案 → 接力确认派发 → node-d\nrelay: dispatch → node-d（handoff，上游 node-b）",
            105,
        ),
        comment(7, 7, &sys, LEGACY_CONFIRMED, 106),
    ];
    let rounds = rebuild_rounds_from_legacy_comments(7, &comments);
    assert_eq!(rounds.len(), 3, "三条派发 marker = 三轮");
    assert_eq!(
        (
            rounds[0].form,
            rounds[0].state,
            rounds[0].anchor_comment_id,
            rounds[0].created_at,
            rounds[0].closed_at,
        ),
        (RelayForm::SelfRelay, RelayRoundState::Open, 1, 100, None),
        "自继续轮无人闭合 = 保持 open"
    );
    assert_eq!(
        (
            rounds[1].form,
            rounds[1].state,
            rounds[1].upstream.clone(),
            rounds[1].target.clone(),
            rounds[1].closed_at,
        ),
        (
            RelayForm::Handoff,
            RelayRoundState::Rejected,
            "node-b".to_string(),
            "node-c".to_string(),
            Some(104),
        ),
        "reject marker 闭合最新未闭合轮"
    );
    assert_eq!(
        (
            rounds[2].state,
            rounds[2].target.clone(),
            rounds[2].closed_at
        ),
        (RelayRoundState::Confirmed, "node-d".to_string(), Some(106)),
        "confirmed marker 闭合最新未闭合轮"
    );
    assert!(
        rounds.iter().all(|r| r.id == 0 && r.issue_id == 7),
        "id 恒 0（迁入时由库分配）、issue_id 取入参"
    );
}

#[test]
fn rebuild_rounds_ignores_orphan_closes_and_other_issues() {
    let sys = Actor::system("board-review");
    // 只有闭合 marker、无派发 marker = 无轮可闭。
    let orphan = vec![
        comment(1, 7, &sys, LEGACY_REJECT, 10),
        comment(2, 7, &sys, LEGACY_CONFIRMED, 11),
    ];
    assert!(rebuild_rounds_from_legacy_comments(7, &orphan).is_empty());

    // 别的单的评论线程混入 = 不计入本单。
    let mixed = vec![
        comment(1, 8, &sys, LEGACY_DISPATCH_HANDOFF, 10),
        comment(2, 7, &sys, LEGACY_DISPATCH_SELF, 11),
    ];
    let rounds = rebuild_rounds_from_legacy_comments(7, &mixed);
    assert_eq!(rounds.len(), 1);
    assert_eq!(rounds[0].form, RelayForm::SelfRelay);
}

#[test]
fn rebuild_keeps_dispatch_without_upstream_as_empty_upstream_round() {
    // 旧闭合判定只认「最新锚点是派发」，与上游无关——上游缺失只让 reject
    // 退回目标不可用。迁移照常开轮、上游留空。
    let sys = Actor::system("board-review");
    let comments = vec![comment(
        1,
        7,
        &sys,
        "🔀 接力确认派发 → node-c\nrelay: dispatch → node-c（handoff）",
        10,
    )];
    let rounds = rebuild_rounds_from_legacy_comments(7, &comments);
    assert_eq!(rounds.len(), 1, "上游解析不出也要开轮（闭合判定依赖它）");
    assert_eq!(rounds[0].state, RelayRoundState::Open);
    assert!(rounds[0].upstream.is_empty());
    assert_eq!(rounds[0].form, RelayForm::Handoff);
}

#[test]
fn legacy_relay_anchors_migrate_once_and_keep_existing_rounds() {
    let (store, dir) = store_in_dir("anchors-migrate");
    let a = store
        .create_issue(crate::NewIssue {
            title: "存量接力单".into(),
            ..Default::default()
        })
        .unwrap();
    let b = store
        .create_issue(crate::NewIssue {
            title: "存量自继续单".into(),
            ..Default::default()
        })
        .unwrap();
    let c = store
        .create_issue(crate::NewIssue {
            title: "新形态已开轮单".into(),
            ..Default::default()
        })
        .unwrap();
    let d = store
        .create_issue(crate::NewIssue {
            title: "无接力历史".into(),
            ..Default::default()
        })
        .unwrap();

    // 升级前存量：A = handoff 派发后被 reject；B = 自继续第 1 轮未闭合。
    store
        .add_comment(system_comment(a.id, LEGACY_DISPATCH_HANDOFF))
        .unwrap();
    store
        .add_comment(system_comment(a.id, LEGACY_REJECT))
        .unwrap();
    store
        .add_comment(system_comment(b.id, LEGACY_DISPATCH_SELF))
        .unwrap();
    // C = 新形态已开轮（表内已有行）+ 残留旧派发评论（任何重入路径）。
    let (kept, _) = store
        .open_relay_round(
            &crate::models::NewRelayRound {
                issue_id: c.id,
                form: RelayForm::Handoff,
                upstream: "node-x".into(),
                target: "node-y".into(),
                self_round: 0,
            },
            system_comment(c.id, "🔀 接力确认派发 → node-y"),
        )
        .unwrap();
    store
        .add_comment(system_comment(c.id, LEGACY_DISPATCH_SELF))
        .unwrap();

    let (imported, skipped) = migrate_legacy_relay_anchors(&store).unwrap();
    assert_eq!(imported, 2, "A、B 各一轮");
    assert_eq!(skipped, 0);

    let a_rounds = store.list_relay_rounds(a.id).unwrap();
    assert_eq!(a_rounds.len(), 1);
    assert_eq!(a_rounds[0].state, RelayRoundState::Rejected);
    assert_eq!(a_rounds[0].form, RelayForm::Handoff);
    assert_eq!(a_rounds[0].upstream, "node-b");
    assert_eq!(a_rounds[0].target, "node-c");
    assert!(a_rounds[0].closed_at.is_some(), "reject 评论时点");
    assert_eq!(
        a_rounds[0].anchor_comment_id,
        store.list_comments(a.id).unwrap()[0].id,
        "锚 = 旧派发评论 id"
    );

    let b_rounds = store.list_relay_rounds(b.id).unwrap();
    assert_eq!(b_rounds.len(), 1);
    assert_eq!(b_rounds[0].state, RelayRoundState::Open);
    assert_eq!(b_rounds[0].form, RelayForm::SelfRelay);
    assert_eq!(b_rounds[0].self_round, 1);

    // set-or-keep：C 表内已有行，旧评论不翻倍。
    let c_rounds = store.list_relay_rounds(c.id).unwrap();
    assert_eq!(c_rounds.len(), 1, "已有轮次行的单据整单跳过");
    assert_eq!(c_rounds[0].id, kept.id);
    assert_eq!(c_rounds[0].upstream, "node-x");

    // 无接力历史的单据零行。
    assert!(store.list_relay_rounds(d.id).unwrap().is_empty());

    // 旗标落库 + 幂等二跑零工作。
    assert_eq!(
        store
            .get_meta(RELAY_ROUND_LEGACY_MIGRATED)
            .unwrap()
            .as_deref(),
        Some("1")
    );
    assert_eq!(migrate_legacy_relay_anchors(&store).unwrap(), (0, 0));
    assert_eq!(store.list_relay_rounds(a.id).unwrap().len(), 1);

    // 持久化：重开库后轮次仍在。
    let db = dir.join("board.db");
    drop(store);
    let store2 = BoardStore::open(&db, "NB").unwrap();
    let reopened = store2.list_relay_rounds(a.id).unwrap();
    assert_eq!(reopened[0].state, RelayRoundState::Rejected);
    assert_eq!(reopened[0].closed_at, a_rounds[0].closed_at);

    drop(store2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_relay_anchors_migration_failure_leaves_no_flag() {
    let (store, dir) = store_in_dir("anchors-fail");
    let issue = store
        .create_issue(crate::NewIssue {
            title: "迁移失败载体".into(),
            ..Default::default()
        })
        .unwrap();
    store
        .add_comment(system_comment(issue.id, LEGACY_DISPATCH_HANDOFF))
        .unwrap();

    // 外部连接拆表 = 轮次写入必败（模拟迁移期库异常）。
    let ext = rusqlite::Connection::open(dir.join("board.db")).unwrap();
    ext.execute_batch("DROP TABLE relay_round").unwrap();

    let err = migrate_legacy_relay_anchors(&store).expect_err("表写入失败必须上抛");
    assert!(err.contains("import_relay_rounds"), "{err}");
    assert!(
        store
            .get_meta(RELAY_ROUND_LEGACY_MIGRATED)
            .unwrap()
            .is_none(),
        "失败不落旗标（下次启动重试）"
    );

    drop(ext);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn legacy_nudge_picks_latest_marker_comment_and_falls_back_to_empty_payload() {
    let sys = Actor::system("board-review");
    let worker = Actor::agent("node-b");
    let marker = CHALLENGE_NUDGE_MARKER;
    let older = format!("{marker}2 拍）\n旧诱导段正文");
    let newer = format!("{marker}3 拍）\n新诱导段正文");
    // 引用了诱导文案的评论（包含标记但非开头）。
    let quote = format!("worker 回复：见系统提示「{marker}2 拍）」已读\nRELAY_DISPOSAL: confirm");

    assert!(legacy_nudge_of(&[]).is_none(), "无评论 = None");
    assert!(
        legacy_nudge_of(&[comment(1, 7, &sys, "普通评审意见", 10)]).is_none(),
        "无含标记评论 = None"
    );

    // 常规臂：最新一条开头匹配的评论（引用评论更晚也不抢位）。
    let (payload, at) = legacy_nudge_of(&[
        comment(1, 7, &sys, &format!("  {older}  "), 10),
        comment(2, 7, &worker, &quote, 12),
        comment(3, 7, &sys, &newer, 11),
    ])
    .expect("有诱导评论");
    assert_eq!(payload, newer);
    assert_eq!(at, 11, "时点 = 该诱导评论的时点");
    // 开头匹配容忍前导空白、载荷 trim。
    let (first, _) = legacy_nudge_of(&[comment(1, 7, &sys, &format!("  {older}  "), 10)]).unwrap();
    assert_eq!(first, older, "载荷 = 正文 trim");

    // 回落臂：只有引用评论——闩事实保住（Some），载荷为空。
    let (fallback, fallback_at) =
        legacy_nudge_of(&[comment(1, 7, &worker, &quote, 12)]).expect("包含标记 = 已诱导过");
    assert!(fallback.is_empty(), "引用评论不当载荷注入");
    assert_eq!(fallback_at, 12);
}

#[test]
fn legacy_nudges_migrate_once_and_keep_existing_row() {
    let (store, dir) = store_in_dir("nudges-migrate");
    let a = store
        .create_issue(crate::NewIssue {
            title: "存量诱导单".into(),
            ..Default::default()
        })
        .unwrap();
    let b = store
        .create_issue(crate::NewIssue {
            title: "新形态已诱导单".into(),
            ..Default::default()
        })
        .unwrap();
    let older = crate::challenge::render_nudge_comment(2, None);
    let newer = crate::challenge::render_nudge_comment(3, None);
    store.add_comment(system_comment(a.id, &older)).unwrap();
    store.add_comment(system_comment(a.id, &newer)).unwrap();
    // B = 新形态已落载荷行 + 残留旧诱导评论。
    store
        .add_challenge_nudge(system_comment(b.id, &older))
        .unwrap();

    let (imported, skipped) = migrate_legacy_nudges(&store).unwrap();
    assert_eq!(imported, 1, "只迁入表内没有的那条");
    assert_eq!(skipped, 0);

    let row = store
        .challenge_nudge_of(a.id)
        .unwrap()
        .expect("旧诱导评论迁入");
    assert_eq!(row.content, newer.trim(), "取最新一条诱导评论");
    assert_eq!(
        row.created_at,
        store.list_comments(a.id).unwrap()[1].created_at
    );

    // set-or-keep：B 已有载荷行不被旧评论覆盖。
    let kept = store.challenge_nudge_of(b.id).unwrap().unwrap();
    assert_eq!(kept.content, older.trim());

    assert_eq!(
        store
            .get_meta(CHALLENGE_NUDGE_LEGACY_MIGRATED)
            .unwrap()
            .as_deref(),
        Some("1")
    );
    assert_eq!(migrate_legacy_nudges(&store).unwrap(), (0, 0));

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
