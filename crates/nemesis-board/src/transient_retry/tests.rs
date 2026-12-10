//! 清账漏斗测试：三件套齐清（熔断账 Tripped 复位 / 瞬态计数摘除 /
//! unlimited 告警去重复位再登记）。键带 home 段，进程内静态表并行测试
//! 天然隔离（教训同款：裸 id 键串台）。

use super::*;
use crate::fail_streak::FailStreakLedger;

fn temp_home(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("nb-transient-retry-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn clear_issue_ledgers_resets_all_three() {
    let home = temp_home("funnel");
    let issue_id = 7_i64;
    let key = transient_key_for(&home, issue_id);

    // 种账：熔断账 3 连同签名 → Tripped；瞬态计数 bump ×2；告警去重登记。
    let mut ledger = FailStreakLedger::load(&home);
    let mut outcome = None;
    for _ in 0..3 {
        outcome = Some(ledger.record_and_check(issue_id, "sig-a"));
    }
    assert!(
        matches!(outcome, Some(crate::fail_streak::StreakOutcome::Tripped(3))),
        "种账必须 Tripped: {outcome:?}"
    );
    assert_eq!(transient_retry_bump(&key), 1);
    assert_eq!(transient_retry_bump(&key), 2);
    assert!(
        unlimited_budget_warn_should_emit(&home, issue_id),
        "首 breach 必须放行（登记）"
    );
    assert!(
        !unlimited_budget_warn_should_emit(&home, issue_id),
        "第二 breach 必须静默（去重生效）"
    );

    // 漏斗清账：三件套一次齐清。
    clear_issue_ledgers(&mut ledger, &home, issue_id);

    // ① 熔断账复位：同签名重新从 1 计（Continue 非遗留 Tripped）。
    let mut ledger2 = FailStreakLedger::load(&home);
    assert!(
        matches!(
            ledger2.record_and_check(issue_id, "sig-a"),
            crate::fail_streak::StreakOutcome::Continue(1)
        ),
        "清账后同签名必须重新从 1 计"
    );
    // ② 瞬态计数摘除。
    assert_eq!(
        transient_retry_count_for_tests(&key),
        None,
        "漏斗必须清瞬态计数"
    );
    // ③ 告警去重复位：下轮 breach 重新放行（再登记成功）。
    assert!(
        unlimited_budget_warn_should_emit(&home, issue_id),
        "漏斗必须重置告警去重集（新回合重新告警）"
    );

    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn clear_issue_ledgers_only_touches_target_issue() {
    let home = temp_home("funnel-scope");
    let a = 11_i64;
    let b = 12_i64;

    let mut ledger = FailStreakLedger::load(&home);
    ledger.record_and_check(a, "sig-x");
    // 邻居单记 2 次（阈值 3 未触）；清账后再记 1 次到 3 = Tripped，证明
    // 邻居账目保留（若被误清则重新从 1 计 = Continue）。
    ledger.record_and_check(b, "sig-x");
    ledger.record_and_check(b, "sig-x");
    transient_retry_bump(&transient_key_for(&home, a));

    clear_issue_ledgers(&mut ledger, &home, a);

    // 同 home 相邻 id：只清目标单，邻居账目不动。
    assert_eq!(
        transient_retry_count_for_tests(&transient_key_for(&home, b)),
        None,
        "邻居单未 bump 过，本就无账"
    );
    let mut ledger2 = FailStreakLedger::load(&home);
    // 邻居单熔断账仍在：再记一次到阈值（2+1=3 → Tripped）而非清零重计。
    assert!(
        matches!(
            ledger2.record_and_check(b, "sig-x"),
            crate::fail_streak::StreakOutcome::Tripped(3)
        ),
        "清账必须只作用于目标单（邻居账目保留）"
    );

    let _ = std::fs::remove_dir_all(&home);
}
