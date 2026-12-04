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

#[test]
fn gate_lifecycle_close_read_and_clear_on_intent_change() {
    let (mut ledger, dir) = ledger_in_dir("gate");
    assert!(ledger.gate_of(9).is_none());
    ledger.close_gate(9, "hash-a", 2);
    // 幂等：重复落账不改锚（首次关闭时点 intent 是唯一重开判据锚）。
    ledger.close_gate(9, "hash-b", 3);
    let g = ledger.gate_of(9).unwrap();
    assert_eq!(g.intent_hash, "hash-a");
    assert_eq!(g.chains, 2);

    // 重载持久化。
    let mut ledger = ChallengeChainLedger::load(&dir);
    assert_eq!(ledger.gate_of(9).unwrap().intent_hash, "hash-a");

    // intent 变化 = 清账重开；再清幂等无害。
    ledger.clear_gate(9);
    assert!(ledger.gate_of(9).is_none());
    ledger.clear_gate(9);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn gate_marker_render_parse_roundtrip_and_garbage() {
    let text = render_gate_marker(2, "abc123");
    assert_eq!(parse_gate_marker(&text), Some((2, "abc123".into())));
    // 投影评论带正文（人读段）仍可解析。
    assert_eq!(
        parse_gate_marker(&format!("{text}\n\n后续说明")),
        Some((2, "abc123".into()))
    );
    // 非 gate 评论 / 缺字段 / 坏数字 = None。
    assert_eq!(parse_gate_marker("普通评论"), None);
    assert_eq!(
        parse_gate_marker("⛔ 挑战入口关闭 | chains=x | intent=a"),
        None
    );
    assert_eq!(parse_gate_marker("⛔ 挑战入口关闭 | chains=2"), None);
}

#[test]
fn all_chains_exposes_full_ledger() {
    let (mut ledger, dir) = ledger_in_dir("all");
    ledger.open_chain(1, 11);
    ledger.open_chain(2, 22);
    assert_eq!(ledger.all_chains().len(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}
