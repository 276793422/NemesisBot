//! #54 行为统计基线测试：聚合/基线/四规则偏离/链家族读取/主入口效果面
//! （报告落盘 + latest_report 回读）/配置 read_from。

use std::collections::BTreeMap;

use super::{
    BaselineStats, ChainEvent, DayStats, MAX_USER_ENTRIES, REPORT_DIR, Thresholds, USER_REPORT_DIR,
    aggregate_by_day, detect_deviations, latest_report, latest_user_report, read_chain_events,
    run_behavior_baseline, run_user_behavior_baseline,
};
use nemesis_config::BehaviorBaselineConfig;

// ---------------------------------------------------------------------------
// 夹具
// ---------------------------------------------------------------------------

fn ev(date: &str, op: &str, denied: bool, user: &str) -> ChainEvent {
    ChainEvent {
        date: date.to_string(),
        operation: op.to_string(),
        denied,
        user: user.to_string(),
    }
}

fn day(date: &str, total: u64, denied: u64, ops: &[(&str, u64)]) -> DayStats {
    DayStats {
        date: date.to_string(),
        total,
        denied,
        by_operation: ops
            .iter()
            .map(|(o, n)| (o.to_string(), *n))
            .collect::<BTreeMap<_, _>>(),
    }
}

fn th() -> Thresholds {
    Thresholds::default()
}

fn chain_line(ts: &str, op: &str, decision: &str, user: &str) -> String {
    format!(
        r#"{{"timestamp":"{ts}","operation":"{op}","decision":"{decision}","user":"{user}","hash":"ab12","prev_hash":"cd34","hash_version":1,"instance_id":"i1","security_level":"basic"}}"#
    )
}

/// 相对今天的日期串（offset 天前，0=今天）。
fn rel_date(offset: i64) -> String {
    (chrono::Local::now().date_naive() - chrono::Duration::days(offset)).to_string()
}

/// 相对今天的 RFC3339 本地时间戳（offset 天前的固定时刻）。
fn rel_ts(offset: i64) -> String {
    format!("{}T10:00:00+08:00", rel_date(offset))
}

// ---------------------------------------------------------------------------
// aggregate_by_day
// ---------------------------------------------------------------------------

#[test]
fn aggregate_by_day_groups_by_date_ascending() {
    let events = vec![
        ev("2026-12-02", "file_read", false, "u1"),
        ev("2026-12-01", "file_read", true, "u1"),
        ev("2026-12-02", "exec", false, "u1"),
        ev("2026-12-02", "exec", true, "u2"),
    ];
    let days = aggregate_by_day(&events, None);
    assert_eq!(days.len(), 2, "两天聚合");
    assert_eq!(days[0].date, "2026-12-01", "BTreeMap 升序");
    assert_eq!(days[1].date, "2026-12-02");
    // 12-01：1 总 1 拒。
    assert_eq!((days[0].total, days[0].denied), (1, 1));
    // 12-02：3 总 1 拒；op 分布 file_read=1 exec=2。
    assert_eq!((days[1].total, days[1].denied), (3, 1));
    assert_eq!(days[1].by_operation.get("exec"), Some(&2));
    assert_eq!(days[1].by_operation.get("file_read"), Some(&1));
}

#[test]
fn aggregate_by_day_user_filter_isolates_user() {
    let events = vec![
        ev("2026-12-02", "file_read", false, "u1"),
        ev("2026-12-02", "exec", false, "u2"),
        ev("2026-12-02", "exec", true, "u1"),
    ];
    let days = aggregate_by_day(&events, Some("u1"));
    assert_eq!(days.len(), 1);
    assert_eq!((days[0].total, days[0].denied), (2, 1), "只含 u1 事件");
    assert_eq!(days[0].by_operation.get("exec"), Some(&1));
}

// ---------------------------------------------------------------------------
// BaselineStats::build（活跃日均口径）
// ---------------------------------------------------------------------------

#[test]
fn baseline_build_uses_active_days_denominator() {
    // 3 天窗口里只有 2 天有事件：mean 按 valid_days=2 除，不按 3 摊薄。
    let days = vec![
        day("2026-12-01", 20, 2, &[("file_read", 12), ("exec", 8)]),
        day("2026-12-02", 0, 0, &[]),
        day("2026-12-03", 30, 3, &[("file_read", 18), ("exec", 12)]),
    ];
    let b = BaselineStats::build(7, days);
    assert_eq!(b.total, 50);
    assert_eq!(b.denied, 5);
    assert_eq!(b.valid_days, 2);
    assert!((b.mean_total - 25.0).abs() < 1e-9, "50/2=25（非 50/3）");
    assert!((b.deny_rate - 0.1).abs() < 1e-9);
    assert!((b.op_means["file_read"] - 15.0).abs() < 1e-9, "30/2=15");
    assert!((b.op_means["exec"] - 10.0).abs() < 1e-9, "20/2=10");
    assert_eq!(
        b.seen_operations,
        vec!["exec", "file_read"],
        "BTreeMap 键序"
    );
}

#[test]
fn baseline_build_empty_window_is_zeroed() {
    let b = BaselineStats::build(7, vec![]);
    assert_eq!(b.total, 0);
    assert_eq!(b.valid_days, 0);
    assert_eq!(b.mean_total, 0.0);
    assert_eq!(b.deny_rate, 0.0);
    assert!(b.seen_operations.is_empty());
}

// ---------------------------------------------------------------------------
// detect_deviations：样本闸 + 四规则
// ---------------------------------------------------------------------------

#[test]
fn deviations_silent_while_baseline_immature() {
    // 基线总量 9 < min_baseline_events=10 → 全规则静默。
    let b = BaselineStats::build(7, vec![day("2026-12-01", 9, 0, &[("exec", 9)])]);
    let today = day("2026-12-08", 500, 5, &[("exec", 495), ("net", 5)]);
    assert!(
        detect_deviations(&b, &today, &th()).is_empty(),
        "建立期不告警（防首周轰炸）"
    );
}

#[test]
fn deviations_quiet_day_is_silent() {
    let b = BaselineStats::build(
        7,
        vec![day("2026-12-01", 100, 5, &[("exec", 60), ("read", 40)])],
    );
    let today = day("2026-12-08", 50, 1, &[("exec", 30), ("read", 20)]);
    assert!(detect_deviations(&b, &today, &th()).is_empty());
}

#[test]
fn deviation_frequency_spike_fires_and_floor_bounds_noise() {
    let b = BaselineStats::build(7, vec![day("2026-12-01", 40, 0, &[("exec", 40)])]);
    // 超过 3×20=120 且超过下限 20 → 触发。
    let today = day("2026-12-08", 150, 0, &[("exec", 150)]);
    let out = detect_deviations(&b, &today, &th());
    assert!(out.iter().any(|d| d.kind == "frequency"), "{out:?}");
    // 绝对下限兜底：基线 2/天，今日 15 —— 3×2=6 < 15 但 < 下限 20 → 不触发。
    let tiny = BaselineStats::build(7, vec![day("2026-12-01", 2, 0, &[("exec", 2)])]);
    // 注意：tiny 基线 total=2 < 10 会被样本闸拦——提高 min_baseline_events 闸时
    // 单独用小阈值验证下限语义。
    let th_low_sample = Thresholds {
        min_baseline_events: 2,
        ..th()
    };
    let today_small = day("2026-12-08", 15, 0, &[("exec", 15)]);
    let out2 = detect_deviations(&tiny, &today_small, &th_low_sample);
    assert!(
        !out2.iter().any(|d| d.kind == "frequency"),
        "绝对下限防小基线噪声：{out2:?}"
    );
}

#[test]
fn deviation_new_operation_fires_only_for_unknown_ops() {
    let b = BaselineStats::build(
        7,
        vec![day(
            "2026-12-01",
            100,
            0,
            &[("exec", 50), ("file_read", 50)],
        )],
    );
    // 今日 exec（已知，正常量）+ registry_write（新类型）。
    let today = day("2026-12-08", 60, 0, &[("exec", 55), ("registry_write", 5)]);
    let out = detect_deviations(&b, &today, &th());
    let kinds: Vec<&str> = out.iter().map(|d| d.kind.as_str()).collect();
    assert!(kinds.contains(&"new_operation"), "{out:?}");
    // exec=55 < 3×25=75 → 不该有 operation_spike。
    assert!(!kinds.contains(&"operation_spike"), "{out:?}");
    assert!(
        out.iter()
            .find(|d| d.kind == "new_operation")
            .unwrap()
            .detail
            .contains("registry_write"),
        "detail 带新类型名"
    );
}

#[test]
fn deviation_operation_spike_fires_on_known_op() {
    let b = BaselineStats::build(
        7,
        vec![day("2026-12-01", 100, 0, &[("exec", 10), ("read", 90)])],
    );
    // exec 活跃日均 10 → 阈值 max(5×10, 5)=50；今日 exec 55 → 触发。
    let today = day("2026-12-08", 60, 0, &[("exec", 55), ("read", 5)]);
    let out = detect_deviations(&b, &today, &th());
    let spike = out.iter().find(|d| d.kind == "operation_spike");
    assert!(spike.is_some(), "{out:?}");
    assert!(spike.unwrap().detail.contains("exec"), "{out:?}");
    // 今日总量 60 < 3×33.3=100 → 无 frequency。
    assert!(!out.iter().any(|d| d.kind == "frequency"), "{out:?}");
}

#[test]
fn deviation_deny_rate_needs_volume_and_delta() {
    // 基线失败率 5%（100 里 5 拒）。
    let b = BaselineStats::build(7, vec![day("2026-12-01", 100, 5, &[("exec", 100)])]);
    // 臂 1：今日 3 拒/12 = 25% ≥ 5%+25%=30%？25% < 30% → 不触发。
    let today = day("2026-12-08", 12, 3, &[("exec", 12)]);
    let out = detect_deviations(&b, &today, &th());
    assert!(!out.iter().any(|d| d.kind == "deny_rate"), "{out:?}");
    // 臂 2：今日 10 拒/30 ≈ 33% ≥ 30% 且 denied=10 ≥ 3 → 触发。
    let today2 = day("2026-12-08", 30, 10, &[("exec", 30)]);
    let out2 = detect_deviations(&b, &today2, &th());
    assert!(out2.iter().any(|d| d.kind == "deny_rate"), "{out2:?}");
    // 臂 3：denied 数不足（1/1=100% 但 < min_today_denies=3）→ 不触发。
    let today3 = day("2026-12-08", 1, 1, &[("exec", 1)]);
    let out3 = detect_deviations(&b, &today3, &th());
    assert!(!out3.iter().any(|d| d.kind == "deny_rate"), "{out3:?}");
}

// ---------------------------------------------------------------------------
// read_chain_events：家族文件 + 跳行计数 + 投影
// ---------------------------------------------------------------------------

#[test]
fn read_chain_events_parses_and_counts_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let chain = tmp.path().join("audit_chain.jsonl");
    let mut body = String::new();
    body.push_str(&chain_line(
        "2026-12-04T10:00:00+08:00",
        "file_read",
        "allow",
        "u1",
    ));
    body.push('\n');
    body.push_str(&chain_line(
        "2026-12-04T11:00:00+08:00",
        "exec",
        "denied",
        "u2",
    ));
    body.push('\n');
    body.push_str(&chain_line("2026-12-05T09:00:00+08:00", "", "allow", "u1"));
    body.push('\n');
    body.push_str("这行不是 JSON\n");
    body.push_str(r#"{"timestamp":"bad-date","operation":"x"}"#);
    body.push('\n');
    std::fs::write(&chain, body).unwrap();

    let (events, skipped) = read_chain_events(&chain);
    assert_eq!(skipped, 2, "垃圾行 + 坏日期行计入跳过");
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].date, "2026-12-04");
    assert!(!events[0].denied);
    assert_eq!(events[1].operation, "exec");
    assert!(events[1].denied, "decision=denied → 失败率分子");
    assert_eq!(events[1].user, "u2");
    assert_eq!(events[2].operation, "unknown", "空 operation → unknown");
}

/// BUG-20261210-031 回归锁：审计行 timestamp 为多字节串（字节 10 落续字节）
/// 时旧裸 `&ts[..10]` 直接 panic——修复后按跳行契约计入 skipped，合法行照常解析。
#[test]
fn read_chain_events_skips_multibyte_timestamp_without_panic() {
    let tmp = tempfile::tempdir().unwrap();
    let chain = tmp.path().join("audit_chain.jsonl");
    let mut body = String::new();
    // 10 个汉字 = 30 字节，字节 10 落第 4 字（志，字节 9-11）内部——旧代码必 panic。
    body.push_str(&chain_line(
        "审计日志行时间戳测试",
        "file_read",
        "allow",
        "u1",
    ));
    body.push('\n');
    body.push_str(&chain_line(
        "2026-12-04T10:00:00+08:00",
        "file_read",
        "allow",
        "u2",
    ));
    body.push('\n');
    std::fs::write(&chain, body).unwrap();

    let (events, skipped) = read_chain_events(&chain);
    assert_eq!(events.len(), 1, "合法 ASCII 行应照常解析");
    assert_eq!(events[0].user, "u2");
    assert_eq!(skipped, 1, "多字节 timestamp 行应诚实跳行");
}

/// 直锁 local_date_from_timestamp：多字节/短串统一 None 不 panic，合法日期照常。
#[test]
fn local_date_from_timestamp_multibyte_and_short_return_none() {
    assert!(super::local_date_from_timestamp("审计日志行时间戳测试").is_none());
    assert!(super::local_date_from_timestamp("短").is_none());
    assert_eq!(
        super::local_date_from_timestamp("2026-12-04T10:00:00+08:00").as_deref(),
        Some("2026-12-04")
    );
}

#[test]
fn read_chain_events_reads_segments_sorted() {
    let tmp = tempfile::tempdir().unwrap();
    let chain = tmp.path().join("audit_chain.jsonl");
    // 段文件名乱序创建——读取必须按字典序归位。
    std::fs::write(
        chain.with_file_name("audit_chain_seg0002.jsonl"),
        chain_line("2026-12-03T10:00:00+08:00", "seg2", "allow", "u1"),
    )
    .unwrap();
    std::fs::write(
        &chain,
        chain_line("2026-12-04T10:00:00+08:00", "main", "allow", "u1"),
    )
    .unwrap();
    std::fs::write(
        chain.with_file_name("audit_chain_seg0001.jsonl"),
        chain_line("2026-12-02T10:00:00+08:00", "seg1", "allow", "u1"),
    )
    .unwrap();

    let (events, skipped) = read_chain_events(&chain);
    assert_eq!(skipped, 0);
    // 枚举序镜像 integrity 家族纪律：主文件首位，段文件字典序随后
    //（聚合只按日期分组，枚举序不影响统计结果——断言钉住的是稳定性）。
    let ops: Vec<&str> = events.iter().map(|e| e.operation.as_str()).collect();
    assert_eq!(ops, vec!["main", "seg1", "seg2"]);
}

#[test]
fn read_chain_events_missing_file_is_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let (events, skipped) = read_chain_events(&tmp.path().join("nope.jsonl"));
    assert!(events.is_empty());
    assert_eq!(skipped, 0);
}

// ---------------------------------------------------------------------------
// run_behavior_baseline：主入口效果面（报告落盘 + 窗口切片 + 样本闸）
// ---------------------------------------------------------------------------

fn seed_chain(ws: &std::path::Path, lines: &[String]) {
    let chain = nemesis_path::resolve_audit_chain_path_in_workspace(ws);
    std::fs::create_dir_all(chain.parent().unwrap()).unwrap();
    std::fs::write(chain, lines.join("\n")).unwrap();
}

#[test]
fn run_baseline_end_to_end_reports_and_fires() {
    // alert::tests 同款纪律：run_*baseline 可能向进程级 alert HUB 实发
    // BehaviorAnomaly——与持锁断言 HUB 的测试互斥。
    let _serial = crate::alert::HUB_TEST_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    // 基线：3 天前/2 天前各 20 次 exec（活跃日均 20 → 阈值 max(60,20)=60）。
    let mut lines = Vec::new();
    for _ in 0..20 {
        lines.push(chain_line(&rel_ts(3), "exec", "allow", "u1"));
    }
    for _ in 0..20 {
        lines.push(chain_line(&rel_ts(2), "exec", "allow", "u1"));
    }
    // 今天：120 次 exec（>60 → frequency）+ 5 次 registry_write（新类型）。
    for _ in 0..120 {
        lines.push(chain_line(&rel_ts(0), "exec", "allow", "u1"));
    }
    for _ in 0..5 {
        lines.push(chain_line(&rel_ts(0), "registry_write", "allow", "u1"));
    }
    seed_chain(&ws, &lines);

    let cfg = BehaviorBaselineConfig::default();
    let report = run_behavior_baseline(&ws, "manual", &cfg);
    assert!(!report.baseline_immature, "基线 40 事件 ≥ 10");
    assert_eq!(report.trigger, "manual");
    assert_eq!(report.baseline.total, 40, "今天的事件不进基线");
    assert!((report.baseline.mean_total - 20.0).abs() < 1e-9);
    let kinds: Vec<&str> = report.deviations.iter().map(|d| d.kind.as_str()).collect();
    assert!(kinds.contains(&"frequency"), "{kinds:?}");
    assert!(kinds.contains(&"new_operation"), "{kinds:?}");
    // exec 今日 120 > max(5×20,5)=100 → operation_spike。
    assert!(kinds.contains(&"operation_spike"), "{kinds:?}");
    // 报告已落盘且 latest_report 读回。
    let (path, v) = latest_report(&ws).expect("报告应已落盘");
    assert!(path.to_string_lossy().contains(REPORT_DIR));
    assert_eq!(v["trigger"], "manual");
    assert_eq!(v["baseline"]["total"], 40);
}

#[test]
fn run_baseline_immature_only_writes_report() {
    // 同款纪律：与持锁断言 HUB 的测试互斥（见 run_baseline_end_to_end）。
    let _serial = crate::alert::HUB_TEST_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    // 基线只有 2 事件 < 10 → 建立期：今日再炸也只落报告。
    let mut lines = vec![chain_line(&rel_ts(2), "exec", "allow", "u1")];
    lines.push(chain_line(&rel_ts(1), "exec", "allow", "u1"));
    for _ in 0..50 {
        lines.push(chain_line(&rel_ts(0), "registry_write", "denied", "u1"));
    }
    seed_chain(&ws, &lines);

    let cfg = BehaviorBaselineConfig::default();
    let report = run_behavior_baseline(&ws, "periodic", &cfg);
    assert!(report.baseline_immature);
    assert!(report.deviations.is_empty(), "建立期零偏离（样本闸）");
    assert!(latest_report(&ws).is_some(), "报告照常落盘");
    assert_eq!(report.skipped_lines, 0);
}

#[test]
fn run_baseline_empty_chain_writes_report() {
    // 同款纪律：与持锁断言 HUB 的测试互斥（见 run_baseline_end_to_end）。
    let _serial = crate::alert::HUB_TEST_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    // 无链文件——诚实落一份空报告（基线 0 / 今日 0 / 建立期）。
    let cfg = BehaviorBaselineConfig::default();
    let report = run_behavior_baseline(&ws, "startup", &cfg);
    assert_eq!(report.baseline.total, 0);
    assert_eq!(report.today.total, 0);
    assert!(report.baseline_immature);
    assert_eq!(report.skipped_lines, 0);
}

#[test]
fn run_baseline_window_slices_out_stale_days() {
    // 同款纪律：与持锁断言 HUB 的测试互斥（见 run_baseline_end_to_end）。
    let _serial = crate::alert::HUB_TEST_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    // 30 天前 100 次（窗外，不进基线）+ 昨天 15 次（窗内）。
    let mut lines = Vec::new();
    for _ in 0..100 {
        lines.push(chain_line(&rel_ts(30), "exec", "allow", "u1"));
    }
    for _ in 0..15 {
        lines.push(chain_line(&rel_ts(1), "exec", "allow", "u1"));
    }
    seed_chain(&ws, &lines);

    let cfg = BehaviorBaselineConfig::default();
    let report = run_behavior_baseline(&ws, "manual", &cfg);
    assert_eq!(report.baseline.total, 15, "窗外 30 天前的事件不进基线");
    assert!(
        !report.baseline_immature,
        "15 ≥ 10 → 已成熟（安静今日零偏离）"
    );
    assert!(report.deviations.is_empty(), "今日无事件 → 全规则静默");
}

// ---------------------------------------------------------------------------
// 配置面（nemesis_config::BehaviorBaselineConfig）
// ---------------------------------------------------------------------------

#[test]
fn behavior_config_defaults_and_effective_values() {
    let cfg = BehaviorBaselineConfig::default();
    assert!(cfg.enabled, "纯观测面缺省开（#12 先例）");
    assert_eq!(cfg.interval_secs, 0, "0=缺省");
    assert_eq!(cfg.effective_interval_secs(), 3600);
    assert_eq!(cfg.effective_window_days(), 7);
    let th = Thresholds::from_config(&cfg);
    assert_eq!(th, Thresholds::default(), "from_config 直传缺省值");
}

#[test]
fn behavior_config_read_from_parses_pointer() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("config.json");
    std::fs::write(
        &path,
        r#"{"security":{"behavior_baseline":{"enabled":false,"interval_secs":600,"window_days":14,"freq_multiplier":5.0,"freq_floor_abs":50,"type_multiplier":8.0,"type_floor_abs":9,"fail_rate_delta":0.5,"min_today_denies":7,"min_baseline_events":30}}}"#,
    )
    .unwrap();
    let cfg = BehaviorBaselineConfig::read_from(&path).unwrap();
    assert!(!cfg.enabled);
    assert_eq!(cfg.interval_secs, 600);
    assert_eq!(cfg.effective_window_days(), 14);
    assert_eq!(cfg.freq_floor_abs, 50);
    assert_eq!(cfg.min_baseline_events, 30);
}

#[test]
fn behavior_config_read_from_missing_is_default() {
    let tmp = tempfile::tempdir().unwrap();
    // 段缺席 = None（消费方 unwrap_or_default 兜底——BaselineConfig 同契约）。
    let path = tmp.path().join("config.json");
    std::fs::write(&path, r#"{"model_list":[]}"#).unwrap();
    let absent = BehaviorBaselineConfig::read_from(&path);
    assert!(absent.is_none(), "缺段 = None，不猜默认值");
    // 段在但全键缺 = Some（serde default 逐键补齐，方向纪律：
    // 手写 {"behavior_baseline": {}} 不得静默关闭统计）。
    let path2 = tmp.path().join("config2.json");
    std::fs::write(&path2, r#"{"security":{"behavior_baseline":{}}}"#).unwrap();
    let cfg = BehaviorBaselineConfig::read_from(&path2).unwrap();
    assert_eq!(cfg, BehaviorBaselineConfig::default());
    // 配置文件不存在 → None。
    let missing = BehaviorBaselineConfig::read_from(&tmp.path().join("none.json"));
    assert!(missing.is_none());
}

// ---------------------------------------------------------------------------
// #55 UEBA：用户维度切片 / 匿名跳过 / 排序截断 / 主入口效果面
// ---------------------------------------------------------------------------

#[test]
fn ueba_user_slice_isolates_and_skips_anonymous() {
    // 全局事件流含 u1 爆量 + u2 安静 + 匿名（空 user）爆量——
    // 匿名不进用户宇宙（聚合无语义，全局维度已覆盖）。
    let mut events = Vec::new();
    for _ in 0..40 {
        events.push(ev(&rel_date(2), "exec", false, "u1"));
    }
    for _ in 0..3 {
        events.push(ev(&rel_date(2), "file_read", false, "u2"));
    }
    for _ in 0..99 {
        events.push(ev(&rel_date(2), "exec", false, ""));
    }
    events.push(ev(&rel_date(0), "exec", false, "u1")); // 今天
    events.push(ev(&rel_date(0), "exec", false, "")); // 今天（匿名）

    // 匿名事件不进 u1 切片（基线窗口切片 = 排除今天，镜像 run 内部切片）。
    let today = rel_date(0);
    let u1_hist: Vec<ChainEvent> = events.iter().filter(|e| e.date != today).cloned().collect();
    let u1_days = aggregate_by_day(&u1_hist, Some("u1"));
    let u1_baseline = BaselineStats::build(7, u1_days.clone());
    assert_eq!(u1_baseline.total, 40);
    let u1_all_days = aggregate_by_day(&events, Some("u1"));
    assert_eq!(
        u1_all_days.last().unwrap().total,
        1,
        "今日仅 u1 自己的 1 条"
    );

    // 用户宇宙：BTreeSet 去重 + 排除空串。
    let users: std::collections::BTreeSet<&str> = events
        .iter()
        .map(|e| e.user.as_str())
        .filter(|u| !u.is_empty())
        .collect();
    assert_eq!(
        users.into_iter().collect::<Vec<_>>(),
        vec!["u1", "u2"],
        "BTreeSet 升序 + 无空串"
    );
}

#[test]
fn ueba_user_baseline_per_user_sample_gate() {
    // u3 只在今天活跃：基线 0 < min_baseline_events → 样本闸静默
    // （今天再炸也不告警——每用户独立建立期）。
    let mut events = Vec::new();
    for _ in 0..50 {
        events.push(ev(&rel_date(0), "registry_write", true, "u3"));
    }
    let u3_days = aggregate_by_day(&events, Some("u3"));
    let baseline = BaselineStats::build(7, u3_days);
    let today = DayStats {
        date: rel_date(0),
        total: 50,
        denied: 50,
        by_operation: BTreeMap::from([("registry_write".into(), 50)]),
    };
    assert!(
        detect_deviations(&baseline, &today, &th()).is_empty(),
        "基线 0 → 建立期静默"
    );
}

#[test]
fn ueba_run_end_to_end_user_report_and_alerts() {
    // 同款纪律：与持锁断言 HUB 的测试互斥（见 run_baseline_end_to_end）。
    let _serial = crate::alert::HUB_TEST_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    // u1：基线 2 天 × 20 exec → 今天 120（frequency+operation_spike）。
    // u2：安静（3 次 read）。匿名：爆量但被跳过。
    let mut lines = Vec::new();
    for _ in 0..20 {
        lines.push(chain_line(&rel_ts(3), "exec", "allow", "u1"));
    }
    for _ in 0..20 {
        lines.push(chain_line(&rel_ts(2), "exec", "allow", "u1"));
    }
    for _ in 0..120 {
        lines.push(chain_line(&rel_ts(0), "exec", "allow", "u1"));
    }
    for _ in 0..3 {
        lines.push(chain_line(&rel_ts(0), "file_read", "allow", "u2"));
    }
    for _ in 0..99 {
        lines.push(chain_line(&rel_ts(0), "exec", "allow", ""));
    }
    seed_chain(&ws, &lines);

    let cfg = BehaviorBaselineConfig::default();
    let report = run_user_behavior_baseline(&ws, "manual", &cfg);
    assert_eq!(report.trigger, "manual");
    assert_eq!(report.users_analyzed, 2, "匿名不计入用户宇宙");
    assert!(!report.truncated);
    // u1 排在首位（今日 120 > u2 今日 3），且带偏离。
    let u1 = &report.users[0];
    assert_eq!(u1.user, "u1");
    assert_eq!(u1.baseline_total, 40);
    assert!(!u1.baseline_immature);
    let kinds: Vec<&str> = u1.deviations.iter().map(|d| d.kind.as_str()).collect();
    assert!(kinds.contains(&"frequency"), "{kinds:?}");
    let u2 = &report.users[1];
    assert_eq!(u2.user, "u2");
    assert!(u2.deviations.is_empty(), "安静用户零偏离");
    // 报告落盘 + latest 回读一致。
    let (path, v) = latest_user_report(&ws).expect("用户报告应已落盘");
    assert!(path.to_string_lossy().contains(USER_REPORT_DIR));
    assert_eq!(v["users_analyzed"], 2);
    assert_eq!(v["users"][0]["user"], "u1");
    // skipped_lines 投影到报告（链无垃圾行 → 0）。
    assert_eq!(report.skipped_lines, 0);
}

#[test]
fn ueba_run_truncates_at_100_users() {
    // 同款纪律：与持锁断言 HUB 的测试互斥（见 run_baseline_end_to_end）。
    let _serial = crate::alert::HUB_TEST_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    // 120 个用户各 1 条今日事件 → 报告截到 100 条，truncated=true。
    let mut lines = Vec::new();
    for i in 0..120 {
        lines.push(chain_line(
            &rel_ts(0),
            "file_read",
            "allow",
            &format!("u{i:03}"),
        ));
    }
    seed_chain(&ws, &lines);

    let cfg = BehaviorBaselineConfig::default();
    let report = run_user_behavior_baseline(&ws, "manual", &cfg);
    assert_eq!(report.users_analyzed, 120);
    assert_eq!(report.users.len(), MAX_USER_ENTRIES, "截断到 100");
    assert!(report.truncated);
    // 排序：全 0 量时退化为 user 字典序——u000 在首位。
    assert_eq!(report.users[0].user, "u000");
}

#[test]
fn ueba_run_empty_chain_writes_report() {
    // 同款纪律：与持锁断言 HUB 的测试互斥（见 run_baseline_end_to_end）。
    let _serial = crate::alert::HUB_TEST_LOCK.lock();
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    let cfg = BehaviorBaselineConfig::default();
    let report = run_user_behavior_baseline(&ws, "startup", &cfg);
    assert_eq!(report.users_analyzed, 0);
    assert!(report.users.is_empty());
    assert!(latest_user_report(&ws).is_some(), "空链也诚实落盘");
}
