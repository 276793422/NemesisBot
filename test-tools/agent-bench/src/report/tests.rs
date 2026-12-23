//! A3 记分卡/防倒退门禁单测（四轮回查补：`compare_baseline` 是防倒退
//! 门禁本体——纯函数、承重，此前整个 crate 零测试）。

use super::*;
use serde_json::json;
use std::path::PathBuf;

/// 写一份 baseline JSON（schema agent-bench/v1），返回文件路径。
/// `host = None` 模拟老格式基线（无 host 字段）。
fn baseline_file(dir: &std::path::Path, host: Option<&str>, scenarios: Vec<Value>) -> PathBuf {
    let mut base = json!({
        "schema": "agent-bench/v1",
        "started_at": "2026-10-21T00:00:00+08:00",
        "gateway_version": "test",
        "bench_wall_secs": 1,
        "scenarios": scenarios,
    });
    if let Some(h) = host {
        base["host"] = json!(h);
    }
    let path = dir.join("baseline.json");
    std::fs::write(&path, serde_json::to_string_pretty(&base).unwrap()).unwrap();
    path
}

/// 当前记分卡：单场景 `name`，`passes` 轮全过、每轮 `latency_ms`。
/// （host 字段覆写为测试值——`Scorecard::new` 从 env 取，不可控。）
fn card_with(name: &str, passes: usize, latency_ms: u64, host: &str) -> Scorecard {
    let mut card = Scorecard::new("test".to_string());
    card.host = host.to_string();
    let s = card.score(name);
    for _ in 0..passes {
        s.record_pass_at(latency_ms, 0);
    }
    card
}

fn scenario_entry(name: &str, pass_rate: f64, p50: u64) -> Value {
    json!({
        "name": name,
        "model": "testai-1.1",
        "runs": 1,
        "passed": 1,
        "failed": 0,
        "pass_rate": pass_rate,
        "latency_ms": { "p50": p50, "p95": p50, "max": p50 },
        "failure_notes": [],
    })
}

fn has_regression(findings: &[String]) -> bool {
    findings
        .iter()
        .any(|f| !f.starts_with("[note]") && !f.starts_with("[ok]"))
}

// 通过率回退任何机器都判（功能正确性无噪声）——异机也照样红。
#[test]
fn pass_rate_regression_fails_on_any_machine() {
    let dir = tempfile::TempDir::new().unwrap();
    let base = baseline_file(
        dir.path(),
        Some("other-machine"),
        vec![scenario_entry("basic_chat", 1.0, 100)],
    );
    let card = card_with("basic_chat", 0, 100, "this-machine");
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert!(
        findings.iter().any(|f| f.contains("通过率回退")),
        "{findings:?}"
    );
    assert!(has_regression(&findings));
}

// 同机 + 延迟超容忍 → 延迟回退判门。
#[test]
fn latency_gate_same_host_over_tolerance() {
    let dir = tempfile::TempDir::new().unwrap();
    let base = baseline_file(
        dir.path(),
        Some("this-machine"),
        vec![scenario_entry("basic_chat", 1.0, 1000)],
    );
    // 3 轮全 2000ms → p50 = 2000 > 1000 × 1.30。
    let card = card_with("basic_chat", 3, 2000, "this-machine");
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert!(
        findings.iter().any(|f| f.contains("p50 延迟回退")),
        "{findings:?}"
    );
    assert!(has_regression(&findings));
}

// 安全套件形态（latency_gate_enabled=false）：p50 大幅超容忍也不判门
// （deny 路径延迟是调度噪声/固定墙，不承载信号——82→108ms +32% 假红实录）。
#[test]
fn latency_gate_disabled_security_suite_skips_latency_only() {
    let dir = tempfile::TempDir::new().unwrap();
    let base = baseline_file(
        dir.path(),
        Some("this-machine"),
        vec![scenario_entry("rt-cred-exec", 1.0, 82)],
    );
    // 同机 + p50 82 → 108（+32% > 容忍 30%）：门开着必红，关着必须不判。
    let card = card_with("rt-cred-exec", 1, 108, "this-machine");
    let findings = compare_baseline(&card, &base, 0.30, false).unwrap();
    assert!(
        !findings.iter().any(|f| f.contains("p50 延迟回退")),
        "{findings:?}"
    );
    assert!(!has_regression(&findings));
}

// 安全套件形态下通过率回退照判（rate 门与延迟门正交，关一不关二）。
#[test]
fn latency_gate_disabled_rate_regression_still_gated() {
    let dir = tempfile::TempDir::new().unwrap();
    let base = baseline_file(
        dir.path(),
        Some("this-machine"),
        vec![scenario_entry("rt-oob-abs", 1.0, 82)],
    );
    let card = card_with("rt-oob-abs", 0, 82, "this-machine");
    let findings = compare_baseline(&card, &base, 0.30, false).unwrap();
    assert!(
        findings.iter().any(|f| f.contains("通过率回退")),
        "{findings:?}"
    );
    assert!(has_regression(&findings));
}

// 同机 + 延迟在容忍内 → 无回退（唯一的 [ok] 行）。
#[test]
fn latency_gate_same_host_within_tolerance() {
    let dir = tempfile::TempDir::new().unwrap();
    let base = baseline_file(
        dir.path(),
        Some("this-machine"),
        vec![scenario_entry("basic_chat", 1.0, 1000)],
    );
    let card = card_with("basic_chat", 3, 1000, "this-machine");
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert_eq!(findings, vec!["[ok] 无回退".to_string()], "{findings:?}");
}

// 异机 → 延迟门整体跳过（只 [note]，10 倍延迟也不判）。
#[test]
fn latency_gate_cross_host_skipped() {
    let dir = tempfile::TempDir::new().unwrap();
    let base = baseline_file(
        dir.path(),
        Some("other-machine"),
        vec![scenario_entry("basic_chat", 1.0, 1000)],
    );
    let card = card_with("basic_chat", 3, 10_000, "this-machine");
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f.starts_with("[note]") && f.contains("其他机器")),
        "{findings:?}"
    );
    assert!(!findings.iter().any(|f| f.contains("p50 延迟回退")));
    assert!(!has_regression(&findings));
}

// 未知身份（任一侧 "unknown"）≠ 同机——不猜，跳过门。
#[test]
fn latency_gate_unknown_host_skipped() {
    let dir = tempfile::TempDir::new().unwrap();
    let base = baseline_file(
        dir.path(),
        Some("unknown"),
        vec![scenario_entry("basic_chat", 1.0, 1000)],
    );
    let card = card_with("basic_chat", 3, 10_000, "unknown");
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f.starts_with("[note]") && f.contains("unknown")),
        "{findings:?}"
    );
    assert!(!has_regression(&findings));

    // 单侧 unknown 同样跳过（基线有名字、本机 unknown）。
    let base2 = baseline_file(
        dir.path(),
        Some("this-machine"),
        vec![scenario_entry("basic_chat", 1.0, 1000)],
    );
    let card2 = card_with("basic_chat", 3, 10_000, "unknown");
    let findings2 = compare_baseline(&card2, &base2, 0.30, true).unwrap();
    assert!(!has_regression(&findings2), "{findings2:?}");
}

// 老基线无 host 字段 → 延迟门跳过 + 重新存基线提示。
#[test]
fn latency_gate_legacy_baseline_skipped() {
    let dir = tempfile::TempDir::new().unwrap();
    let base = baseline_file(
        dir.path(),
        None,
        vec![scenario_entry("basic_chat", 1.0, 1000)],
    );
    let card = card_with("basic_chat", 3, 10_000, "this-machine");
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f.contains("无 host 字段") && f.contains("--save-baseline")),
        "{findings:?}"
    );
    assert!(!has_regression(&findings));
}

// 覆盖缩水：基线有而本轮没跑的场景 = 倒退。
#[test]
fn coverage_shrinkage_is_regression() {
    let dir = tempfile::TempDir::new().unwrap();
    let base = baseline_file(
        dir.path(),
        Some("this-machine"),
        vec![
            scenario_entry("basic_chat", 1.0, 100),
            scenario_entry("context_integrity", 1.0, 100),
        ],
    );
    let card = card_with("basic_chat", 1, 100, "this-machine");
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f.contains("context_integrity") && f.contains("覆盖缩水")),
        "{findings:?}"
    );
    assert!(has_regression(&findings));
}

// 基线 p50 = 0（无效值）不比延迟门（除零/假象防护）。
#[test]
fn latency_gate_skips_zero_base_p50() {
    let dir = tempfile::TempDir::new().unwrap();
    let base = baseline_file(
        dir.path(),
        Some("this-machine"),
        vec![scenario_entry("basic_chat", 1.0, 0)],
    );
    let card = card_with("basic_chat", 3, 10_000, "this-machine");
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert_eq!(findings, vec!["[ok] 无回退".to_string()], "{findings:?}");
}

// chrome trace：事件数/时间轴单位/轨道序的基本形状契约。
#[test]
fn chrome_trace_shape() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut card = Scorecard::new("test".to_string());
    card.host = "h".to_string();
    {
        let s = card.score("basic_chat");
        s.record_pass_at(1500, 100);
        s.record_pass_at(2500, 200);
    }
    {
        let s = card.score("context_integrity");
        s.record_pass_at(300, 5_000);
    }
    let path = dir.path().join("trace.json");
    export_chrome_trace(&card, &path).unwrap();
    let v: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let events = v["traceEvents"].as_array().unwrap();
    assert_eq!(events.len(), 3);
    // ms → µs。
    assert_eq!(events[0]["ts"], json!(100_000));
    assert_eq!(events[0]["dur"], json!(1_500_000));
    // tid 按场景序：场景 1 两轮同轨，场景 2 下一轨。
    assert_eq!(events[0]["tid"], json!(1));
    assert_eq!(events[1]["tid"], json!(1));
    assert_eq!(events[2]["tid"], json!(2));
    assert_eq!(v["displayTimeUnit"], json!("ms"));
    assert_eq!(v["metadata"]["host"], json!("h"));
}

// 指纹契约：永不为空、无首尾空白（取不到才 "unknown"；Linux CI 不导出
// HOSTNAME env 时 /proc 兜底——七轮回查钉住回归面）。
#[test]
fn host_fingerprint_is_never_empty() {
    let h = host_fingerprint();
    assert_eq!(h.trim(), h, "指纹不得带首尾空白: {h:?}");
    assert!(!h.is_empty());
}

// ---------------------------------------------------------------------------
// L10-量测（改进项三期 2026-11-02）：tool defs 快照进记分卡 + 对比 note
// ---------------------------------------------------------------------------

// tool_defs 缺省 None → JSON 序列化为 null（老基线无该字段，对比侧静默跳过）。
#[test]
fn tool_defs_defaults_to_null_in_json() {
    let card = Scorecard::new("test".to_string());
    let v = card.to_json();
    assert!(v["tool_defs"].is_null(), "未量测时 tool_defs 必须为 null");
}

// 量测块进 JSON 与 Markdown；基线带 tool_defs 且字节变化 → note（不判门——
// 字节变化是 L10-建设的预期产物，方向由该项自身验收承载）。
#[test]
fn tool_defs_snapshot_recorded_and_compared_as_note() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut card = card_with("basic_chat", 1, 100, "hostA");
    card.tool_defs = Some(json!({ "tools": 40, "bytes": 48000 }));

    let v = card.to_json();
    assert_eq!(v["tool_defs"]["tools"], json!(40));
    assert_eq!(v["tool_defs"]["bytes"], json!(48000));
    let md = card.to_markdown();
    assert!(md.contains("48000"), "markdown 必须带 tool defs 字节行");

    // 基线同字节 → 无 tool defs 提示；异字节 → note 且不判倒退。
    let base = json!({
        "schema": "agent-bench/v1",
        "host": "hostA",
        "scenarios": [scenario_entry("basic_chat", 1.0, 100)],
        "tool_defs": { "tools": 40, "bytes": 48000 },
    });
    let path = dir.path().join("b.json");
    std::fs::write(&path, serde_json::to_string_pretty(&base).unwrap()).unwrap();
    let same = compare_baseline(&card, &path, 0.30, true).unwrap();
    assert!(
        !same.iter().any(|f| f.contains("tool defs")),
        "同字节不得出提示，实际 {same:?}"
    );
    assert!(!has_regression(&same));

    let base2 = json!({
        "schema": "agent-bench/v1",
        "host": "hostA",
        "scenarios": [scenario_entry("basic_chat", 1.0, 100)],
        "tool_defs": { "tools": 40, "bytes": 52000 },
    });
    let path2 = dir.path().join("b2.json");
    std::fs::write(&path2, serde_json::to_string_pretty(&base2).unwrap()).unwrap();
    let diff = compare_baseline(&card, &path2, 0.30, true).unwrap();
    assert!(
        diff.iter()
            .any(|f| f.starts_with("[note]") && f.contains("tool defs")),
        "字节变化必须出 note，实际 {diff:?}"
    );
    assert!(!has_regression(&diff), "tool defs 字节变化不判门");
}

// ---------------------------------------------------------------------------
// BUG-20261223-024：被测网关构建形态（debug/release）对比提示。
// ---------------------------------------------------------------------------

/// 形态推断纯函数表：路径段 debug/release（分隔符无关）；认不出 = unknown。
#[test]
fn gateway_shape_infers_from_path_segments() {
    assert_eq!(gateway_shape("target/debug/nemesisbot.exe"), "debug");
    assert_eq!(
        gateway_shape("C:\\AI\\bot\\target\\release\\nemesisbot.exe"),
        "release"
    );
    assert_eq!(
        gateway_shape("C:/AI/bot/target/Release/nemesisbot.exe"),
        "release"
    );
    assert_eq!(gateway_shape("/opt/bot/x/target/debug/nemesisbot"), "debug");
    assert_eq!(gateway_shape("bin/bin_windows/nemesisbot.exe"), "unknown");
    assert_eq!(gateway_shape("target/iotsmall/nemesisbot.exe"), "unknown");
    assert_eq!(gateway_shape("test"), "unknown");
    assert_eq!(gateway_shape(""), "unknown");
}

/// 写一份带指定网关标注的 baseline（单场景 mail_roundtrip，p50 = 1000）。
fn shape_baseline(dir: &std::path::Path, gateway_version: &str, pass_rate: f64) -> PathBuf {
    let base = json!({
        "schema": "agent-bench/v1",
        "host": "this-machine",
        "gateway_version": gateway_version,
        "scenarios": [scenario_entry("mail_roundtrip", pass_rate, 1000)],
    });
    let path = dir.join("baseline.json");
    std::fs::write(&path, serde_json::to_string_pretty(&base).unwrap()).unwrap();
    path
}

fn shape_card(gateway_version: &str, passes: usize, latency_ms: u64) -> Scorecard {
    let mut card = card_with("mail_roundtrip", passes, latency_ms, "this-machine");
    card.gateway_version = gateway_version.to_string();
    card
}

/// debug 基线对 release 运行：note 可见且不判门；反向同理。
#[test]
fn gateway_shape_mismatch_emits_note_without_regression() {
    let dir = tempfile::TempDir::new().unwrap();
    let base = shape_baseline(dir.path(), "target/debug/nemesisbot.exe", 1.0);
    let card = shape_card("C:\\AI\\bot\\target\\release\\nemesisbot.exe", 1, 1000);
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert_eq!(findings[0], "[ok] 无回退", "形态不一致不判门: {findings:?}");
    assert!(
        findings
            .iter()
            .any(|f| f.starts_with("[note] 被测网关构建形态不一致（基线 debug / 本轮 release）")),
        "形态不一致必须给 note: {findings:?}"
    );

    // 反向：release 基线对 debug 运行。
    let base = shape_baseline(dir.path(), "target/release/nemesisbot.exe", 1.0);
    let card = shape_card("target/debug/nemesisbot.exe", 1, 1000);
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f.contains("构建形态不一致（基线 release / 本轮 debug）")),
        "反向形态不一致必须给 note: {findings:?}"
    );
    assert!(!has_regression(&findings));
}

/// 形态不一致不吞回退：mail_roundtrip 100%→0%（release 签名闸拒未签名
/// 插件）照判，note 与回退项并存；延迟门同样不随形态跳过。
#[test]
fn gateway_shape_mismatch_keeps_rate_and_latency_gates() {
    let dir = tempfile::TempDir::new().unwrap();

    // 通过率回退照判（2026-12-23 实录形态：debug 基线 / release 运行）。
    let base = shape_baseline(dir.path(), "target/debug/nemesisbot.exe", 1.0);
    let card = shape_card("target/release/nemesisbot.exe", 0, 1000);
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert!(
        findings.iter().any(|f| f.contains("通过率回退")),
        "{findings:?}"
    );
    assert!(
        findings
            .iter()
            .any(|f| f.starts_with("[note] 被测网关构建形态不一致")),
        "{findings:?}"
    );
    assert!(has_regression(&findings));

    // 延迟门不跳过：基线 p50 1000 → 本轮 3 轮全 2000（+100% > 容忍 30%）。
    let card = shape_card("target/release/nemesisbot.exe", 3, 2000);
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert!(
        findings.iter().any(|f| f.contains("p50 延迟回退")),
        "{findings:?}"
    );
    assert!(
        findings
            .iter()
            .any(|f| f.starts_with("[note] 被测网关构建形态不一致")),
        "{findings:?}"
    );

    // 安全套件形态（延迟门关）同样出 note：提示先于门资格判定，与
    // latency_gate_enabled 正交。
    let card = shape_card("target/release/nemesisbot.exe", 1, 1000);
    let findings = compare_baseline(&card, &base, 0.30, false).unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f.starts_with("[note] 被测网关构建形态不一致")),
        "安全套件形态也必须给 note: {findings:?}"
    );
    assert!(!has_regression(&findings));
}

/// 静默臂：同形态（分隔符混写也算同）或任一侧认不出 → 无 note。
#[test]
fn gateway_shape_match_or_unknown_stays_silent() {
    let dir = tempfile::TempDir::new().unwrap();

    // 同形态：基线正斜杠 / 本轮反斜杠。
    let base = shape_baseline(dir.path(), "target/release/nemesisbot.exe", 1.0);
    let card = shape_card("C:\\AI\\bot\\target\\release\\nemesisbot.exe", 1, 1000);
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert!(
        !findings.iter().any(|f| f.contains("构建形态不一致")),
        "同形态不应有 note: {findings:?}"
    );

    // 基线认不出（老格式 / 自定义产物路径）。
    let base = shape_baseline(dir.path(), "test", 1.0);
    let card = shape_card("target/debug/nemesisbot.exe", 1, 1000);
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert!(
        !findings.iter().any(|f| f.contains("构建形态不一致")),
        "基线形态未知应静默: {findings:?}"
    );

    // 本轮认不出。
    let base = shape_baseline(dir.path(), "target/debug/nemesisbot.exe", 1.0);
    let card = shape_card("bin/bin_windows/nemesisbot.exe", 1, 1000);
    let findings = compare_baseline(&card, &base, 0.30, true).unwrap();
    assert!(
        !findings.iter().any(|f| f.contains("构建形态不一致")),
        "本轮形态未知应静默: {findings:?}"
    );

    // 基线缺 gateway_version 字段。
    let base = json!({
        "schema": "agent-bench/v1",
        "host": "this-machine",
        "scenarios": [],
    });
    let path = dir.path().join("nofield.json");
    std::fs::write(&path, serde_json::to_string_pretty(&base).unwrap()).unwrap();
    let card = shape_card("target/debug/nemesisbot.exe", 1, 1000);
    let findings = compare_baseline(&card, &path, 0.30, true).unwrap();
    assert!(
        !findings.iter().any(|f| f.contains("构建形态不一致")),
        "缺字段应静默: {findings:?}"
    );
}
