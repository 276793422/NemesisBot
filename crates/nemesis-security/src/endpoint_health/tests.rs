//! #13 端点健康测试：突增判定纯函数 + record 效果面（真 alert jsonl
//! 路由 HUB_TEST_LOCK 串行）+ 限频重臂 + snapshot 投影。

use super::*;
use crate::alert;
use nemesis_config::eval_rules::Condition;
use nemesis_config::{AlertRuleConfig, SecurityAlertsConfig};
use std::collections::VecDeque;

// ---------------------------------------------------------------------------
// 纯函数面
// ---------------------------------------------------------------------------

#[test]
fn degrade_detected_matrix() {
    // 窗口不足 20：不判定。
    let short: VecDeque<bool> = (0..19).map(|i| i >= 10).collect();
    assert!(!degrade_detected(&short));

    // 健康基线 + 最近全败 = 突增。
    let degrade: VecDeque<bool> = (0..20).map(|i| i < 10).collect();
    assert!(degrade_detected(&degrade));

    // 基线本身有失败（≥10%）：无突增可言（从头不稳是配置问题）。
    let shaky_base: VecDeque<bool> = (0..20)
        .map(|i| if i < 10 { i % 10 != 0 } else { false })
        .collect();
    assert!(!degrade_detected(&shaky_base));

    // 基线健康 + 最近 3/10 败（触发线含等号）：触发。（败位在窗口后段
    // i∈[17,20) —— i<10 是基线段，别放错半段。）
    let three_of_ten: VecDeque<bool> = (0..20).map(|i| !(17..20).contains(&i)).collect();
    assert!(degrade_detected(&three_of_ten));

    // 基线健康 + 最近 2/10 败（20%）：不触发。
    let two_of_ten: VecDeque<bool> = (0..20).map(|i| !(18..20).contains(&i)).collect();
    assert!(!degrade_detected(&two_of_ten));

    // 全成功：不触发。
    let all_ok: VecDeque<bool> = (0..40).map(|_| true).collect();
    assert!(!degrade_detected(&all_ok));
}

#[test]
fn classify_scheme_matrix() {
    // https = pass。
    let (s, d) = classify_scheme("https://api.example.com/v1");
    assert_eq!(s, "pass");
    assert!(d.contains("TLS"));
    // http + 回环 = info（本地推理网关合法形态）。
    for base in [
        "http://127.0.0.1:15721/v1",
        "http://localhost:8080",
        "http://192.168.1.100:8080/v1",
        "http://10.0.0.5/v1",
    ] {
        let (s, d) = classify_scheme(base);
        assert_eq!(s, "info", "{base} 应为本地/私网 info（{d}）");
    }
    // http + 公网 = warn。
    let (s, _) = classify_scheme("http://api.example.com/v1");
    assert_eq!(s, "warn");
    // 无 scheme = fail。
    let (s, _) = classify_scheme("api.example.com/v1");
    assert_eq!(s, "fail");
}

// ---------------------------------------------------------------------------
// 效果面
// ---------------------------------------------------------------------------

#[test]
fn record_degradation_routes_to_jsonl() {
    // alert::tests 同款纪律：与 alert/baseline 测试共用同一静态 HUB——
    // 持进程级锁（reset/configure 并行线程互相冲装配）。
    let _serial = alert::HUB_TEST_LOCK.lock();
    alert::reset_for_tests();
    reset_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let jsonl_dir = dir.path().join("alerts");
    let cfg = SecurityAlertsConfig {
        enabled: true,
        webhooks: Vec::new(),
        cooldown_secs: 0,
        budget_per_min: 0,
        rules: vec![AlertRuleConfig {
            id: "t-endpoint".to_string(),
            when: vec![Condition {
                field: "kind".to_string(),
                op: "equals".to_string(),
                value: serde_json::Value::from("model_endpoint_degradation"),
            }],
            actions: vec!["alert".to_string()],
        }],
    };
    alert::configure(&cfg, jsonl_dir.clone());

    // 效果链：种健康基线 17 成（直接操控窗口绕过逐条 record 的慢铺；
    // 判定窗下限 = RECENT+BASELINE_MIN = 20 样本；total/fail 与 samples
    // 同步——真实运行中三者同源）+ record 三败 → recent 3/10 = 30% 触发线
    // → emit。
    if let Ok(mut map) = ENDPOINTS.write() {
        let win = map.entry("glm-test".to_string()).or_default();
        for _ in 0..17 {
            win.samples.push_back(true);
            win.total += 1;
        }
    }
    record("glm-test", false);
    record("glm-test", false);
    let snap_mid = snapshot();
    let mid = &snap_mid["models"][0];
    assert_eq!(
        mid["degraded_watch"], false,
        "窗口 19 样本（不足 20 下限）不判定"
    );
    record("glm-test", false);

    // 触发后：清窗重臂（窗口清空重积累）+ 冷却窗内 degraded_watch=true。
    let snap = snapshot();
    let m = &snap["models"][0];
    assert_eq!(m["degraded_watch"], true, "触发后冷却窗口内");
    assert_eq!(
        m["window"], 0,
        "清窗重臂：触发后窗口从零积累（total/fail 计数保留）"
    );
    assert_eq!(m["total"], 20, "total 不受清窗影响");
    assert_eq!(m["fail"], 3);

    // jsonl 落盘（规则命中 → kind 匹配行在）。
    let mut hit = false;
    for entry in std::fs::read_dir(&jsonl_dir).unwrap().flatten() {
        let text = std::fs::read_to_string(entry.path()).unwrap_or_default();
        if text.contains("model_endpoint_degradation") {
            hit = true;
        }
    }
    assert!(hit, "劣化事件应经规则路由落 jsonl");

    alert::reset_for_tests();
    reset_for_tests();
}

#[test]
fn record_shaky_baseline_no_alert_and_snapshot_projection() {
    // 从头不稳（无健康基线）不触发——静态探针的可达性面管它。
    let _serial = alert::HUB_TEST_LOCK.lock();
    alert::reset_for_tests();
    reset_for_tests();
    let dir = tempfile::tempdir().unwrap();
    let cfg = SecurityAlertsConfig {
        enabled: true,
        webhooks: Vec::new(),
        cooldown_secs: 0,
        budget_per_min: 0,
        rules: vec![AlertRuleConfig {
            id: "t-endpoint2".to_string(),
            when: vec![Condition {
                field: "kind".to_string(),
                op: "equals".to_string(),
                value: serde_json::Value::from("model_endpoint_degradation"),
            }],
            actions: vec!["alert".to_string()],
        }],
    };
    alert::configure(&cfg, dir.path().to_path_buf());

    for i in 0..30 {
        record("flake-model", i % 3 != 0); // ~33% 持续失败
    }
    let snap = snapshot();
    let m = &snap["models"][0];
    assert_eq!(m["model"], "flake-model");
    assert_eq!(m["degraded_watch"], false, "无健康基线 = 永不触发突增");
    assert_eq!(m["total"], 30);
    assert!(
        m["recent_fail_rate"].as_f64().unwrap() >= 0.3,
        "观察面照实投影失败率（最近 10 样本恰 3/10）"
    );

    alert::reset_for_tests();
    reset_for_tests();
}
