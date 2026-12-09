//! wake 纯逻辑单测：唤醒计算（delay/cron/互斥）、预算三维、sweep 裁决
//! （到期唤醒 / cron 重算 / estop 冻结 / 预算停车 / cron 失效停车）。

use crate::state::{LoopCreator, LoopState, LoopStatus, ProgressEntry};
use crate::wake::{budget_exhausted, compute_next_wake, sweep_loop, SweepOutcome, WAKE_MARKER};
use chrono::Timelike;

fn active(goal: &str) -> LoopState {
    LoopState::new(
        "L1".to_string(),
        goal.to_string(),
        "agent:main:session:a".to_string(),
        0,
    )
}

// ── compute_next_wake ──────────────────────────────────────────────

#[test]
fn compute_delay_one_shot() {
    let (w, cron) = compute_next_wake(10_000, Some(30), None).unwrap();
    assert_eq!(w, Some(40_000));
    assert_eq!(cron, None);
}

#[test]
fn compute_delay_zero_rejected() {
    assert!(compute_next_wake(0, Some(0), None).is_err());
}

#[test]
fn compute_delay_huge_rejected_not_wrapped() {
    // BUG-20261117-053：超大 delay_secs 旧形态 `(d as i64) * 1000` 双重
    // 失守——as-cast 符号翻转（d > i64::MAX → 负）+ 乘法 debug panic /
    // release 回绕；回绕负值把唤醒排进过去 = busy wake 僵尸循环。修复后
    // 必须诚实 Err，绝不 panic、绝不回绕（CLI `loops create --delay` 的
    // u64 参数域任何值都打不穿）。
    // d = u64::MAX：as-cast 即负值路径。
    assert!(compute_next_wake(10_000, Some(u64::MAX), None)
        .err()
        .is_some_and(|e| e.contains("超出可表示范围")));
    // d = i64::MAX as u64：as-cast 恰好非负但乘法必溢出。
    assert!(compute_next_wake(10_000, Some(i64::MAX as u64), None).is_err());
    // d 可转 i64 但 ×1000 溢出（> i64::MAX/1000 秒）。
    assert!(compute_next_wake(10_000, Some((i64::MAX / 1000 + 1) as u64), None).is_err());
}

#[test]
fn compute_delay_boundary_ok_and_now_overflow_rejected() {
    // 上界内最大合法值：i64::MAX/1000 秒 × 1000 = i64::MAX 截到千位，
    // now 较小时必须成功。
    let (w, _) = compute_next_wake(0, Some((i64::MAX / 1000) as u64), None).unwrap();
    assert!(w.is_some_and(|ms| ms > 0));
    // now 本身接近 i64::MAX：即使 delay 合法，加法溢出也必须诚实 Err。
    assert!(compute_next_wake(i64::MAX - 500, Some(1), None)
        .err()
        .is_some_and(|e| e.contains("超出可表示范围")));
}

#[test]
fn compute_cron_local_semantics() {
    // 本地时区 "0 9 * * *"：从 2026-11-16 08:00 本地起算 → 下次 09:00 本地。
    let local = chrono::Local::now();
    let base = local
        .date_naive()
        .and_hms_opt(8, 0, 0)
        .unwrap()
        .and_local_timezone(chrono::Local)
        .unwrap()
        .timestamp_millis();
    let (w, cron) = compute_next_wake(base, None, Some("0 9 * * *")).unwrap();
    assert_eq!(cron, Some("0 9 * * *".to_string()));
    let next = w.unwrap();
    assert!(next > base, "下次唤醒必须晚于基准");
    // 与基准同日 09:00（08:00 起算的下一次发生在当天）。
    let dt = chrono::DateTime::from_timestamp_millis(next)
        .unwrap()
        .with_timezone(&chrono::Local);
    assert_eq!(dt.hour(), 9);
    assert_eq!(dt.minute(), 0);
}

#[test]
fn compute_invalid_cron_rejected() {
    assert!(compute_next_wake(0, None, Some("not a cron")).is_err());
}

#[test]
fn compute_mutual_exclusion_and_requirement() {
    assert!(compute_next_wake(0, Some(1), Some("0 9 * * *")).is_err());
    assert!(compute_next_wake(0, None, None).is_err());
}

// ── budget_exhausted ───────────────────────────────────────────────

#[test]
fn budget_zero_means_unlimited() {
    let mut s = active("g");
    s.spent.turns = 10_000;
    s.spent.tokens = 10_000;
    assert_eq!(budget_exhausted(&s, 10_000_000), None);
}

#[test]
fn budget_turns_dimension() {
    let mut s = active("g");
    s.budget.max_turns_total = 3;
    s.spent.turns = 2;
    assert_eq!(budget_exhausted(&s, 1000), None);
    s.spent.turns = 3;
    assert_eq!(budget_exhausted(&s, 1000), Some("max_turns_total"));
}

#[test]
fn budget_wall_clock_from_started_at() {
    let mut s = active("g");
    s.budget.wall_clock_budget_secs = 100;
    // started_at=0；99999ms 未满 100s。
    assert_eq!(budget_exhausted(&s, 99_999), None);
    assert_eq!(
        budget_exhausted(&s, 100_000),
        Some("wall_clock_budget_secs")
    );
}

#[test]
fn budget_tokens_dimension() {
    let mut s = active("g");
    s.budget.max_tokens = 500;
    s.spent.tokens = 499;
    assert_eq!(budget_exhausted(&s, 0), None);
    s.spent.tokens = 500;
    assert_eq!(budget_exhausted(&s, 0), Some("max_tokens"));
}

// ── sweep_loop ─────────────────────────────────────────────────────

#[test]
fn sweep_wakes_when_due_one_shot_clears_schedule() {
    let mut s = active("LOOPBENCH:GOAL");
    s.next_wake_ms = Some(5000);
    let out = sweep_loop(&mut s, 5001, false).unwrap();
    let SweepOutcome::Wake { message } = out else {
        panic!("expected Wake");
    };
    assert!(message.contains(WAKE_MARKER));
    assert!(message.contains("L1"));
    assert!(message.contains("LOOPBENCH:GOAL"));
    assert!(message.contains("继续你的目标"));
    assert_eq!(s.spent.turns, 1);
    assert_eq!(s.next_wake_ms, None, "一次性排程唤醒后清空");
    // 未到期不醒。
    let mut s2 = active("g");
    s2.next_wake_ms = Some(5000);
    assert!(sweep_loop(&mut s2, 4999, false).is_none());
    // 无排程不醒。
    let mut s3 = active("g");
    assert!(sweep_loop(&mut s3, 999_999, false).is_none());
}

#[test]
fn sweep_wake_message_carries_progress_tail() {
    let mut s = active("g");
    s.push_progress(1, "完成步骤A");
    s.push_progress(2, "完成步骤B");
    s.next_wake_ms = Some(10);
    let SweepOutcome::Wake { message } = sweep_loop(&mut s, 11, false).unwrap() else {
        panic!();
    };
    assert!(message.contains("完成步骤A"));
    assert!(message.contains("完成步骤B"));
    assert!(message.contains("loops(action=wakeup)"));
    assert!(message.contains("loops(action=finish)"));
}

#[test]
fn sweep_cron_recomputes_next_wake() {
    let mut s = active("g");
    s.cron = Some("* * * * *".to_string()); // 每分钟
    s.next_wake_ms = Some(30_000);
    let out = sweep_loop(&mut s, 30_001, false).unwrap();
    assert!(matches!(out, SweepOutcome::Wake { .. }));
    assert_eq!(s.spent.turns, 1);
    assert!(s.next_wake_ms.is_some(), "cron 形态唤醒后必须重排下次");
    assert!(s.next_wake_ms.unwrap() > 30_001);
    assert_eq!(s.status, LoopStatus::Active);
}

#[test]
fn sweep_estop_freezes_everything() {
    let mut s = active("g");
    s.next_wake_ms = Some(1000);
    s.budget.max_turns_total = 1;
    s.spent.turns = 1; // 预算同样已耗尽
                       // 冻结期：到期唤醒与预算停车都零动作。
    assert!(sweep_loop(&mut s, 2000, true).is_none());
    assert_eq!(s.status, LoopStatus::Active);
    assert_eq!(s.spent.turns, 1, "冻结不偷改状态");
    // release 后：预算闸先于唤醒 → 停车。
    let out = sweep_loop(&mut s, 2001, false).unwrap();
    assert!(matches!(out, SweepOutcome::Park { .. }));
    assert_eq!(s.status, LoopStatus::Parked);
}

#[test]
fn sweep_parks_on_budget_before_wake() {
    let mut s = active("g");
    s.budget.max_turns_total = 1;
    s.spent.turns = 1;
    s.next_wake_ms = Some(1000);
    s.cron = Some("0 9 * * *".to_string());
    let out = sweep_loop(&mut s, 1001, false).unwrap();
    let SweepOutcome::Park { dim } = out else {
        panic!("expected Park");
    };
    assert_eq!(dim, "max_turns_total");
    assert_eq!(s.status, LoopStatus::Parked);
    assert_eq!(s.next_wake_ms, None);
    // BUG-20261206-084（D1.a 用户拍板）：预算停车保留 cron 排程。
    assert!(s.cron.is_some());
    let last = s.progress_log.last().unwrap();
    assert!(last.text.contains("[parked]"));
    assert!(last.text.contains("max_turns_total"));
}

// BUG-20261206-084（D1.a 用户拍板）：预算停车保留 cron——resume（调大预算
// 回 active）后首个 sweep 自愈重算排程，纯人配置的周期 loop 不再永久静默。
#[test]
fn budget_park_keeps_cron_and_resume_rearms() {
    let mut s = active("g");
    s.cron = Some("0 9 * * *".to_string());
    s.next_wake_ms = Some(1000);
    s.budget.max_turns_total = 1;
    s.spent.turns = 1;
    let out = sweep_loop(&mut s, 1001, false).unwrap();
    assert!(matches!(out, SweepOutcome::Park { .. }));
    assert!(s.cron.is_some(), "预算停车不得清排程");
    assert_eq!(s.next_wake_ms, None);
    // resume：人工调大预算回 active，next_wake 已清。
    s.status = LoopStatus::Active;
    s.budget.max_turns_total = 100;
    let out2 = sweep_loop(&mut s, 2000, false);
    assert!(out2.is_none(), "重算出的排程未到期，本 sweep 零动作");
    assert!(
        s.next_wake_ms.is_some(),
        "resume 后首个 sweep 必须按 cron 重算排程"
    );
    // 快进到重算出的排程到期 → 正常唤醒。
    let wake_at = s.next_wake_ms.unwrap();
    let SweepOutcome::Wake { .. } = sweep_loop(&mut s, wake_at + 1, false).unwrap() else {
        panic!("expected Wake after rearmed cron schedule");
    };
}

// BUG-20261206-084 自愈块的坏表达式臂：resume 后重算失败同样走
// cron_invalid 停车（清 cron），不与唤醒后重算臂行为劈叉。
#[test]
fn budget_park_resume_rearm_invalid_cron_parks() {
    let mut s = active("g");
    s.cron = Some("garbage".to_string());
    s.next_wake_ms = Some(1000);
    s.budget.max_turns_total = 1;
    s.spent.turns = 1;
    let out = sweep_loop(&mut s, 1001, false).unwrap();
    assert!(matches!(
        out,
        SweepOutcome::Park {
            dim: "max_turns_total"
        }
    ));
    assert!(s.cron.is_some(), "预算停车保留 cron");
    s.status = LoopStatus::Active;
    s.budget.max_turns_total = 100;
    let out2 = sweep_loop(&mut s, 2000, false).unwrap();
    assert!(matches!(
        out2,
        SweepOutcome::Park {
            dim: "cron_invalid"
        }
    ));
    assert!(s.cron.is_none(), "重算失败清 cron");
    assert_eq!(s.status, LoopStatus::Parked);
}

// BUG-20261206-100：一次性（delay）形态预算停车必须保留 next_wake——它就
// 是整份排程（无 cron 表达式可供自愈块重算），清掉即「排程作废」，resume
// 后永久静默；park 文案对两种形态统一如实（不再谎称「cron 排程保留」）。
#[test]
fn budget_park_one_shot_retains_wake_and_resume_delivers() {
    let mut s = active("g");
    s.next_wake_ms = Some(1000);
    s.budget.max_turns_total = 1;
    s.spent.turns = 1;
    let out = sweep_loop(&mut s, 1001, false).unwrap();
    let SweepOutcome::Park { dim } = out else {
        panic!("expected Park");
    };
    assert_eq!(dim, "max_turns_total");
    assert_eq!(s.status, LoopStatus::Parked);
    assert_eq!(
        s.next_wake_ms,
        Some(1000),
        "一次性排程必须保留（清 = 排程作废，resume 后永久静默）"
    );
    assert!(s.cron.is_none());
    let last = s.progress_log.last().unwrap();
    assert!(last.text.contains("[parked]"), "{}", last.text);
    assert!(
        last.text.contains("唤醒排程保留"),
        "park 文案须对一次性形态如实: {}",
        last.text
    );

    // resume：人工调大预算回 active——保留的 next_wake 已过期，首个 sweep
    // 预算过闸按 durable 语义补投（与重启续跑同链），不再永久静默。
    s.status = LoopStatus::Active;
    s.budget.max_turns_total = 100;
    let SweepOutcome::Wake { message } = sweep_loop(&mut s, 2000, false).unwrap() else {
        panic!("expected Wake after resume (retained past-due schedule)");
    };
    assert!(message.contains(WAKE_MARKER));
    assert_eq!(s.spent.turns, 2);
    assert_eq!(s.next_wake_ms, None, "一次性补投后清排程");
}

#[test]
fn sweep_budget_park_applies_even_without_due_wake() {
    // 状态诚实优先：预算耗尽即使未排程也停车（下一个 sweep 必然收口）。
    let mut s = active("g");
    s.budget.wall_clock_budget_secs = 10;
    assert!(s.next_wake_ms.is_none());
    let out = sweep_loop(&mut s, 20_000, false).unwrap();
    assert!(matches!(out, SweepOutcome::Park { .. }));
}

#[test]
fn sweep_skips_non_active_status() {
    for status in [LoopStatus::Paused, LoopStatus::Parked, LoopStatus::Done] {
        let mut s = active("g");
        s.status = status;
        s.next_wake_ms = Some(1);
        assert!(
            sweep_loop(&mut s, 1000, false).is_none(),
            "{status:?} 不被唤醒"
        );
        assert_eq!(s.status, status);
    }
}

#[test]
fn sweep_parks_when_cron_became_invalid() {
    let mut s = active("g");
    s.cron = Some("garbage".to_string());
    s.next_wake_ms = Some(1000);
    let out = sweep_loop(&mut s, 1001, false).unwrap();
    let SweepOutcome::Park { dim } = out else {
        panic!();
    };
    assert_eq!(dim, "cron_invalid");
    assert_eq!(s.status, LoopStatus::Parked);
}

// BUG-20261205-048：cron 重算失败停车未投递任何唤醒，turn 不计——幻影
// turn 会凭空消耗预算（resume 后立即被预算闸误拦）。
#[test]
fn sweep_cron_invalid_park_does_not_count_turn() {
    let mut s = active("g");
    s.cron = Some("garbage".to_string());
    s.next_wake_ms = Some(1000);
    s.budget.max_turns_total = 10;
    let out = sweep_loop(&mut s, 1001, false).unwrap();
    assert!(matches!(
        out,
        SweepOutcome::Park {
            dim: "cron_invalid"
        }
    ));
    assert_eq!(s.spent.turns, 0, "未投递的唤醒不得计 turn");
}

// BUG-20261205-046：盘上坏值 u64::MAX 裸 +1 debug panic / release 回绕
// 清零——saturating 后投递照常且账面不谎报。
#[test]
fn sweep_wake_saturates_turns_on_bad_disk_value() {
    let mut s = active("g");
    s.spent.turns = u64::MAX;
    s.next_wake_ms = Some(1000);
    let out = sweep_loop(&mut s, 1001, false).unwrap();
    assert!(matches!(out, SweepOutcome::Wake { .. }));
    assert_eq!(s.spent.turns, u64::MAX, "saturating 不回绕");
}

#[test]
fn wake_after_restart_picks_up_past_due() {
    // durable 语义（同款单测面）：重启后 sweep 从盘上状态恢复——
    // next_wake 已过期照样醒（不要求新鲜排程）。
    let dir = tempfile::tempdir().unwrap();
    let mut s = active("重启续跑");
    s.next_wake_ms = Some(1000);
    crate::store::save_loop(dir.path(), &s).unwrap();
    let mut back = crate::store::load_loop(dir.path(), "L1").unwrap().unwrap();
    let SweepOutcome::Wake { message } = sweep_loop(&mut back, 999_999, false).unwrap() else {
        panic!();
    };
    assert!(message.contains("重启续跑"));
}

// ── 消费侧封顶（BUG-20261128-012 存量兜底）────────────────────────

#[test]
fn sweep_wake_message_caps_legacy_oversize_texts() {
    // 入口闸落地前已落盘的超长状态文件（struct 直构绕过 new 的封顶，
    // 模拟旧文件）：唤醒消息对 goal / 进度条目必须消费侧封顶——不得把
    // 超长文本全文注入会话（LLM 上下文燃烧 + 压缩风暴）。
    let mut s = LoopState {
        id: "L9".to_string(),
        goal: "G".repeat(5000),
        session_key: "agent:main:session:a".to_string(),
        status: LoopStatus::Active,
        created_by: LoopCreator::default(),
        plan: String::new(),
        progress_log: vec![ProgressEntry {
            at_ms: 0,
            text: "N".repeat(5000),
        }],
        next_wake_ms: Some(5_000),
        cron: None,
        budget: Default::default(),
        spent: Default::default(),
        started_at_ms: 0,
        updated_at_ms: 0,
        tokens_base: 0,
        finish_summary: None,
    };
    let SweepOutcome::Wake { message } = sweep_loop(&mut s, 10_000, false).unwrap() else {
        panic!("expected Wake");
    };
    assert!(
        !message.contains(&"G".repeat(4500)),
        "唤醒消息注入了未封顶 goal"
    );
    assert!(
        !message.contains(&"N".repeat(4500)),
        "唤醒消息注入了未封顶进度条目"
    );
}
