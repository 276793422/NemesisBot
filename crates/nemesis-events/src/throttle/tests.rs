use super::*;

const H: u64 = 3_600_000;
/// 时间轴基点（取大值避免与真实 epoch 相差过远，语义一致）。
const B: u64 = 1_000_000_000;

#[test]
fn cooldown_zero_is_open_gate() {
    let mut g = CooldownGate::new();
    g.record(1000);
    assert!(g.allow(1001, 0)); // 0 = 关闭（无视 last）
    let fresh = CooldownGate::new();
    assert!(fresh.allow(1001, 10)); // 首次无冷却
    let mut g2 = CooldownGate::new();
    g2.record(1000);
    assert!(!g2.allow(1001, 10)); // 10s 冷却未到 → 拒
}

#[test]
fn cooldown_blocks_within_window_and_opens_after() {
    let mut g = CooldownGate::new();
    g.record(1000);
    assert!(!g.allow(1000 + 60_000 - 1, 60)); // 差 1ms 满 60s
    assert!(g.allow(1000 + 60_000, 60)); // 恰满 = 开
}

#[test]
fn hour_window_respects_cap_and_slides() {
    let mut w = HourWindow::new();
    assert!(w.allow(B, 2));
    w.record(B);
    assert!(w.allow(B + 1, 2));
    w.record(B + 1);
    assert!(!w.allow(B + 2, 2)); // 满员
    assert!(!w.allow(B + H - 1, 2)); // 两条都还在窗内（<1h）
    // 窗口滑动：恰满 1h 后两条出窗（B+1 差值恰 = H），名额腾空
    assert!(w.allow(B + H + 1, 2));
    w.record(B + H + 1);
    assert_eq!(w.len(), 1);
    w.record(B + H + 2);
    assert_eq!(w.len(), 2);
    assert!(!w.allow(B + H + 3, 2)); // 又满员（窗内两条 diff=2/1ms）
}

#[test]
fn hour_window_boundary_exactly_one_hour_old_expires() {
    let mut w = HourWindow::new();
    w.record(B);
    assert!(!w.allow(B + H - 1, 1)); // 差 1ms 满 1h → 仍在窗
    assert!(w.allow(B + H, 1)); // 恰满 1h = 出窗
}

#[test]
fn hour_window_zero_is_unlimited() {
    let mut w = HourWindow::new();
    for i in 0..100u64 {
        assert!(w.allow(B + i, 0));
        w.record(B + i);
    }
    assert_eq!(w.len(), 100);
    assert!(!w.is_empty());
}

#[test]
fn merge_buffer_flushes_after_quiet_window_and_zero_is_immediate() {
    let mut b = MergeBuffer::new(1000);
    b.push("a.txt", "a.txt", 1100);
    assert!(!b.should_flush(1100 + 5_000 - 1, 5));
    assert!(b.should_flush(1100 + 5_000, 5));
    assert!(b.should_flush(9999, 0)); // 0 = 立即投
}

#[test]
fn sustained_stream_flushes_at_max_wait_not_starved() {
    // BUG-20261218-009：持续流每 4s 一推（< 5s 静默窗），last_ms 一直前进
    // → 静默判定永假；first_ms 起算 30s 护栏（窗 5s ×4=20s，下限 30s 兜底）
    // 到点即投，不再无限延期。
    let mut b = MergeBuffer::new(1000);
    let mut t = 1000u64;
    for _ in 0..8 {
        b.push("a.txt", "a.txt", t);
        t += 4_000;
    } // 最后一次 push 在 29_000
    assert!(!b.should_flush(30_999, 5)); // 静默 1_999ms 未满；护栏 29_999 < 30_000
    assert!(b.should_flush(31_000, 5)); // 护栏恰满：last push 才 2s 前（静默仍假）也投
}

#[test]
fn burst_within_max_wait_still_flushes_on_silence() {
    // 有限突发（护栏内的既有形态）不被护栏提前打断，仍按静默窗放行。
    let mut b = MergeBuffer::new(1000);
    b.push("a.txt", "a.txt", 1000);
    b.push("b.txt", "b.txt", 4000);
    assert!(!b.should_flush(8_999, 5)); // 静默未满；护栏 7_999ms 远未到
    assert!(b.should_flush(9_000, 5)); // 静默满 → 投（护栏无关）
}

#[test]
fn large_merge_window_max_wait_scales_with_window() {
    // 窗 60s → 护栏 = max(240s, 30s) = 240s：30s 下限不会反过来缩短大窗；
    // 每 50s 持续一推（< 60s 静默窗）保持静默判定恒假，隔离护栏分支。
    let mut b = MergeBuffer::new(1000);
    let mut t = 1000u64;
    for _ in 0..5 {
        b.push("a.txt", "a.txt", t);
        t += 50_000;
    } // 最后一次 push 在 201_000
    assert!(!b.should_flush(31_000, 60)); // 静默 30s 未满；30s 下限对大窗不生效
    assert!(!b.should_flush(240_999, 60)); // 静默 39_999ms 未满；护栏差 1ms
    assert!(b.should_flush(241_000, 60)); // 护栏恰满（最后 push 才 40s 前）→ 投
}

#[test]
fn merge_buffer_counts_all_but_lists_capped() {
    let mut b = MergeBuffer::new(0);
    for i in 0..(MAX_PATHS_LISTED as u32 + 5) {
        let p = format!("f{i}.txt");
        b.push(&p, &p, i as u64);
    }
    assert_eq!(b.count(), MAX_PATHS_LISTED as u32 + 5);
    assert_eq!(b.paths().len(), MAX_PATHS_LISTED);
}

#[test]
fn merge_buffer_full_entries_keep_everything_up_to_cap() {
    // 批 C 全量面：内联清单 8 条封顶只管消息体积；full_entries 逐事件追加
    // 不去重，上限 MAX_ENTRIES_PER_RECORD 超出 omitted 诚实计数。
    let mut b = MergeBuffer::new(0);
    for i in 0..(crate::record::MAX_ENTRIES_PER_RECORD as u32 + 3) {
        let p = format!("f{i}.txt");
        b.push(&p, &p, i as u64);
    }
    assert_eq!(
        b.full_entries().len(),
        crate::record::MAX_ENTRIES_PER_RECORD
    );
    assert_eq!(b.full_omitted(), 3);
    assert_eq!(b.count(), crate::record::MAX_ENTRIES_PER_RECORD as u32 + 3);
    // 同 payload 重复事件不去重（webhook/proc 原文语义）
    let mut b2 = MergeBuffer::new(0);
    b2.push("same", "same", 1);
    b2.push("same", "same", 2);
    assert_eq!(b2.full_entries(), &["same".to_string(), "same".to_string()]);
}

#[test]
fn merge_buffer_duplicate_folds_same_path_within_debounce() {
    let mut b = MergeBuffer::new(1000);
    assert!(!b.duplicate("a.txt", 1000, 500)); // 首见不折叠
    b.push("a.txt", "a.txt", 1000);
    // duplicate 命中即滑动刷新 last_seen（持续写盘一直折叠）
    assert!(b.duplicate("a.txt", 1200, 500)); // 200ms 内同路径 → 折叠（刷至 1200）
    b.push("a.txt", "a.txt", 1400);
    assert!(b.duplicate("a.txt", 1500, 500)); // 100ms → 折叠（刷至 1500）
    assert!(!b.duplicate("a.txt", 2001, 500)); // 501ms → 不折叠
    assert!(!b.duplicate("b.txt", 2001, 500)); // 不同路径不折叠
    assert_eq!(b.count(), 2); // 只有两次 push 计数（duplicate true 的调用方跳过 push）
}

#[test]
fn merge_buffer_debounce_zero_disables_folding() {
    let mut b = MergeBuffer::new(0);
    assert!(!b.duplicate("a.txt", 0, 0));
    b.push("a.txt", "a.txt", 0);
    assert!(!b.duplicate("a.txt", 1, 0)); // 0 = 不折叠
    b.push("a.txt", "a.txt", 1);
    assert_eq!(b.count(), 2);
}
