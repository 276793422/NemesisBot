//! challenge_chain 回归锁（挑战回路计划批 3）：链生命周期 / seq 递增 /
//! 轮次预算记账 / 终态幂等。

use super::*;
use std::path::PathBuf;

fn ledger_in_dir(name: &str) -> (ChallengeChainLedger, PathBuf) {
    let dir = std::env::temp_dir().join(format!("nb-chain-ledger-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    (ChallengeChainLedger::load(&dir), dir)
}

#[test]
fn chain_lifecycle_open_settle_and_reopen_as_new_seq() {
    let (mut ledger, dir) = ledger_in_dir("lifecycle");
    // 无活跃链 → None。
    assert!(ledger.active_chain_for(12).is_none());

    let c1 = ledger.open_chain(12, 34);
    assert_eq!(c1.seq, 1);
    assert_eq!(c1.state, "active");
    assert_eq!(c1.rounds, 0);
    assert!(ledger.active_chain_for(12).unwrap().order_issue_id == 34);

    // 修订评审拒绝计轮。
    assert_eq!(ledger.record_round(12), Some(1));
    assert_eq!(ledger.record_round(12), Some(2));

    // 修订生效 → settled；源单再挑战 = 新链 seq=2。
    assert!(ledger.close_chain(12, "settled"));
    assert!(ledger.active_chain_for(12).is_none());
    let c2 = ledger.open_chain(12, 40);
    assert_eq!(c2.seq, 2, "同源单第二条链 seq 递增");
    assert_eq!(ledger.chains_for(12).len(), 2);

    // 无记账对象诚实回 None / false。
    assert_eq!(ledger.record_round(999), None);
    assert!(!ledger.close_chain(999, "failed"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn chain_persists_across_reload_and_failed_terminal() {
    let dir = std::env::temp_dir().join(format!("nb-chain-ledger-{}-persist", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    {
        let mut ledger = ChallengeChainLedger::load(&dir);
        ledger.open_chain(7, 8);
        ledger.record_round(7);
    }
    // 重载（新实例 = 模拟进程重启）：轮次与活跃态都在。
    let ledger = ChallengeChainLedger::load(&dir);
    let active = ledger.active_chain_for(7).expect("重启后链仍在");
    assert_eq!(active.rounds, 1);
    assert_eq!(active.seq, 1);

    // 预算耗尽 → failed 终态持久化。
    let mut ledger = ledger;
    assert!(ledger.close_chain(7, "failed"));
    let ledger = ChallengeChainLedger::load(&dir);
    assert_eq!(ledger.chains_for(7)[0].state, "failed");
    assert!(ledger.active_chain_for(7).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn chain_constraints_and_repro_marks_active_chain_only() {
    let (mut ledger, dir) = ledger_in_dir("marks");
    // 无链 = 写失败（诚实 false）。
    assert!(!ledger.set_chain_constraints(5, vec!["file:prd.md".into()]));
    assert!(!ledger.mark_repro(5, true));

    ledger.open_chain(5, 6);
    assert!(ledger.set_chain_constraints(5, vec!["file:prd.md".into(), "issue:NB-2".into()]));
    // 重复写以后写为准（评审重评覆盖语义）。
    assert!(ledger.mark_repro(5, false));
    assert!(ledger.mark_repro(5, true));
    let chain = ledger.active_chain_for(5).unwrap();
    assert_eq!(chain.constraint_sources, vec!["file:prd.md", "issue:NB-2"]);
    assert_eq!(chain.repro_passed, Some(true));

    // 重载持久化（新字段 serde round-trip）。
    let mut ledger = ChallengeChainLedger::load(&dir);
    let chain = ledger.active_chain_for(5).unwrap();
    assert_eq!(chain.repro_passed, Some(true));
    assert_eq!(chain.constraint_sources.len(), 2);
    // 终结链计数：活跃链不在册。
    assert_eq!(ledger.terminal_chain_count(5), 0);
    assert!(ledger.close_chain(5, "settled"));
    assert_eq!(ledger.terminal_chain_count(5), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 批4-4：入口关闭通知评论是**纯人读**——前缀稳定供人眼识别，正文带
/// 链数；不携带任何机器契约（gate 机器事实在 board.db `challenge_gate`
/// 表，本文件不再有解析函数）。
#[test]
fn gate_notice_is_human_readable_only() {
    let text = render_gate_marker(2);
    assert!(text.starts_with(CHALLENGE_GATE_MARKER), "{text}");
    assert!(text.contains("2 条"), "正文带终结链数：{text}");
    assert!(text.contains("自动重开"), "正文说明重开条件：{text}");
}

/// 批4-4 迁移面：旧 JSON 账本 `gates` 段一次性迁入 board.db（set-or-keep
/// + `closed_at` 原样保留）→ 文件 `gates` 段抹掉（链段不动）→ 幂等二跑
///   零工作。表内已有同单记录不被旧文件覆盖。
#[test]
fn legacy_gates_migrate_into_store_and_strip_from_file() {
    let dir = std::env::temp_dir().join(format!(
        "nb-chain-ledger-{}-gate-migrate",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("board")).unwrap();
    let store = crate::store::BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let issue = store
        .create_issue(crate::NewIssue {
            title: "迁移载体".into(),
            ..Default::default()
        })
        .unwrap();
    let second = store
        .create_issue(crate::NewIssue {
            title: "迁移载体2".into(),
            ..Default::default()
        })
        .unwrap();

    // 表内已有 second 的记录（迁移前的关闭）——旧文件不得覆盖。
    let (_, just_closed) = store
        .close_challenge_gate(second.id, "intent-new", 1)
        .unwrap();
    assert!(just_closed);

    // 旧版账本形态：chains 段 + gates 段。
    let legacy = serde_json::json!({
        "chains": [{
            "source_issue_id": issue.id, "seq": 1, "order_issue_id": 99, "rounds": 0,
            "state": "failed", "created_at": 100, "updated_at": 101
        }],
        "gates": [
            {"issue_id": issue.id, "intent_hash": "intent-old", "chains": 2, "closed_at": 111},
            {"issue_id": second.id, "intent_hash": "intent-stale", "chains": 5, "closed_at": 222}
        ]
    });
    std::fs::write(
        dir.join("board").join("challenge_chains.json"),
        serde_json::to_string_pretty(&legacy).unwrap(),
    )
    .unwrap();

    let (migrated, skipped) = migrate_legacy_gates(&store, &dir).unwrap();
    assert_eq!(migrated, 1, "只迁入表内没有的那条");
    assert_eq!(skipped, 1, "表内已有的那条跳过");

    // 迁入：字段原样（closed_at 不重戳）。
    let gate = store
        .challenge_gate_of(issue.id)
        .unwrap()
        .expect("旧 gate 迁入");
    assert_eq!(gate.intent_hash, "intent-old");
    assert_eq!(gate.chains, 2);
    assert_eq!(gate.closed_at, 111);
    // 已有记录不动。
    let kept = store.challenge_gate_of(second.id).unwrap().unwrap();
    assert_eq!(kept.intent_hash, "intent-new");
    assert_eq!(kept.chains, 1);

    // 文件：gates 段抹掉（下次启动零工作），chains 段不动。
    let on_disk = std::fs::read_to_string(dir.join("board").join("challenge_chains.json")).unwrap();
    assert!(!on_disk.contains("\"gates\""), "gates 段已抹：{on_disk}");
    let ledger = ChallengeChainLedger::load(&dir);
    assert_eq!(ledger.terminal_chain_count(issue.id), 1, "链段保留");

    // 幂等二跑。
    assert_eq!(migrate_legacy_gates(&store, &dir).unwrap(), (0, 0));

    // 文件缺席 / 无 gates 段 = 零工作。
    let empty_dir = dir.join("empty-ws");
    std::fs::create_dir_all(&empty_dir).unwrap();
    assert_eq!(migrate_legacy_gates(&store, &empty_dir).unwrap(), (0, 0));

    // 单据已不存在的旧记录（board.db 重建后的失配形态）跳过不迁——
    // foreign_keys 恒开下硬写必败，迁移会每次启动卡死；跳过后文件
    // 段同样抹掉。
    let ghost = serde_json::json!({
        "chains": [],
        "gates": [{"issue_id": 99999, "intent_hash": "ghost", "chains": 1, "closed_at": 9}]
    });
    std::fs::write(
        dir.join("board").join("challenge_chains.json"),
        serde_json::to_string_pretty(&ghost).unwrap(),
    )
    .unwrap();
    assert_eq!(migrate_legacy_gates(&store, &dir).unwrap(), (0, 1));
    assert!(store.challenge_gate_of(99999).unwrap().is_none());

    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 批4-4 迁移面失败语义：表写入失败 = 文件 `gates` 段**不动**、返回
/// Err（下次启动重试，gate 记录不丢——迁移绝不吞记录）。
#[test]
fn legacy_gates_stay_in_file_when_store_write_fails() {
    let dir = std::env::temp_dir().join(format!(
        "nb-chain-ledger-{}-gate-migrate-fail",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("board")).unwrap();
    let store = crate::store::BoardStore::open(&dir.join("board.db"), "NB").unwrap();
    let issue = store
        .create_issue(crate::NewIssue {
            title: "迁移失败载体".into(),
            ..Default::default()
        })
        .unwrap();
    let legacy = serde_json::json!({
        "chains": [],
        "gates": [
            {"issue_id": issue.id, "intent_hash": "intent-a", "chains": 1, "closed_at": 5}
        ]
    });
    std::fs::write(
        dir.join("board").join("challenge_chains.json"),
        serde_json::to_string_pretty(&legacy).unwrap(),
    )
    .unwrap();

    // 外部连接拆表 = 表写入必败（模拟迁移期库异常）。
    let ext = rusqlite::Connection::open(dir.join("board.db")).unwrap();
    ext.execute_batch("DROP TABLE challenge_gate").unwrap();

    let err = migrate_legacy_gates(&store, &dir).expect_err("表写入失败必须上抛");
    assert!(err.contains("import_challenge_gate"), "{err}");
    let on_disk = std::fs::read_to_string(dir.join("board").join("challenge_chains.json")).unwrap();
    assert!(
        on_disk.contains("\"intent-a\""),
        "失败时文件 gates 段保留（下次启动重试）：{on_disk}"
    );

    drop(ext);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn all_chains_exposes_full_ledger() {
    let (mut ledger, dir) = ledger_in_dir("all");
    ledger.open_chain(1, 11);
    ledger.open_chain(2, 22);
    assert_eq!(ledger.all_chains().len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}
