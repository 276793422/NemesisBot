//! 决策词表回归锁：出口可用性真值表穷举 + 走通集成员契约 + 词表无撞名。

use super::*;

#[test]
fn exit_never_usable_truth_table_is_exhaustive() {
    // (attempted, format_trapped, exercised) → 出口从未诚实可用
    let table = [
        // 从未提交过挑战块：出口未用过 = 不可用（与格式史无关）。
        ((false, false, false), true),
        ((false, true, false), true),
        // 提交过且无格式弹回史 = 出口对它是通的 → 声明是知情坚持。
        ((true, false, false), false),
        // 提交过但只被格式门弹回 = 照模板提交必被拒 → 出口不可用。
        ((true, true, false), true),
        // 通牒已发 / 出口已走通：最高优先，一律可用（声明照处置轨道）。
        ((false, false, true), false),
        ((false, true, true), false),
        ((true, false, true), false),
        ((true, true, true), false),
    ];
    for ((attempted, trapped, exercised), want) in table {
        assert_eq!(
            challenge_exit_never_usable(attempted, trapped, exercised),
            want,
            "attempted={attempted} format_trapped={trapped} exercised={exercised}"
        );
    }
}

#[test]
fn exercised_set_lists_every_exercised_decision_and_only_those() {
    let mut seen = std::collections::HashSet::new();
    for word in CHALLENGE_EXIT_EXERCISED {
        assert!(seen.insert(*word), "走通集撞名：{word}");
        assert!(!word.trim().is_empty());
    }
    // 五条走通路径逐一点名（成员增删必须回到这里改——枚举式断言，
    // 防止新增受理路径时漏入集）。
    assert_eq!(
        CHALLENGE_EXIT_EXERCISED,
        &[
            CHALLENGE_ACCEPTED,
            CHALLENGE_AMENDMENT_CREATED,
            CHALLENGE_SPECIES_TWO_GATE,
            CHALLENGE_PROJECT_CHAIN_GATE,
            CHALLENGE_CONFIRM_LOGGED,
        ]
    );
    // 被拒与通牒不是「走通」：前者是出口对该 worker 不通的实证，后者是
    // 系统改派的最后一轮——两者都不证明 worker 用过出口。
    assert!(!CHALLENGE_EXIT_EXERCISED.contains(&CHALLENGE_REJECTED));
    assert!(!CHALLENGE_EXIT_EXERCISED.contains(&CHALLENGE_LASTCALL));
}

#[test]
fn decision_words_are_pairwise_distinct() {
    let words = [
        CHALLENGE_CONFIRM_LOGGED,
        CHALLENGE_SPECIES_TWO_GATE,
        CHALLENGE_PROJECT_CHAIN_GATE,
        CHALLENGE_AMENDMENT_CREATED,
        CHALLENGE_ACCEPTED,
        CHALLENGE_REJECTED,
        CHALLENGE_LASTCALL,
    ];
    for (i, a) in words.iter().enumerate() {
        for b in &words[i + 1..] {
            assert_ne!(a, b, "决策词撞名：{a}");
        }
        assert!(
            a.starts_with("challenge_"),
            "挑战回路决策词统一前缀（纪律测试按前缀扫全仓字面量）：{a}"
        );
    }
}

#[test]
fn wire_values_are_stable() {
    // 线值是落库契约（存量 activity_log 行 + 集群对端混版本）：逐字钉死。
    assert_eq!(CHALLENGE_CONFIRM_LOGGED, "challenge_confirm_logged");
    assert_eq!(CHALLENGE_SPECIES_TWO_GATE, "challenge_species_two_gate");
    assert_eq!(CHALLENGE_PROJECT_CHAIN_GATE, "challenge_project_chain_gate");
    assert_eq!(CHALLENGE_AMENDMENT_CREATED, "challenge_amendment_created");
    assert_eq!(CHALLENGE_ACCEPTED, "challenge_accepted");
    assert_eq!(CHALLENGE_REJECTED, "challenge_rejected");
    assert_eq!(CHALLENGE_REJECT_REASON_MALFORMED, "malformed");
    assert_eq!(CHALLENGE_LASTCALL, "challenge_lastcall");
}
