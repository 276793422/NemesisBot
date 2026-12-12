//! F2 睡眠累计预算（`board.worker.max_sleep_total_secs`）配置测试：serde
//! 缺省铁律（缺键不炸全按默认）/ 三态解析（缺省 = review_wait_secs×2
//! 派生；显式 0 = 关；显式 n = 钉死）/ roundtrip 保留（等待事件化计划
//! 2026-12-02）。

use crate::{BoardFlagConfig, BoardWorkerConfig};

/// 解析单点别名（缩短断言行）。
fn resolved(w: &BoardWorkerConfig, review_wait_secs: u32) -> Option<u64> {
    w.resolved_sleep_budget_secs(review_wait_secs)
}

#[test]
fn missing_section_defaults() {
    let cfg: BoardFlagConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(cfg.worker, BoardWorkerConfig::default());
    // 缺省字段 = None（派生臂）。
    assert_eq!(cfg.worker.max_sleep_total_secs, None);
    // 缺省派生：review_wait_secs=1800 → 2×1800 = 3600s 预算。
    assert_eq!(resolved(&cfg.worker, 1800), Some(3600));
}

#[test]
fn explicit_zero_disables_budget() {
    let cfg: BoardFlagConfig =
        serde_json::from_str(r#"{"worker":{"max_sleep_total_secs":0}}"#).unwrap();
    // 显式 0 = 关（无界，旧行为）——与派生值无关。
    assert_eq!(resolved(&cfg.worker, 1800), None);
    assert_eq!(resolved(&cfg.worker, 0), None);
}

#[test]
fn explicit_value_pins_budget() {
    let cfg: BoardFlagConfig =
        serde_json::from_str(r#"{"worker":{"max_sleep_total_secs":600}}"#).unwrap();
    // 显式 n = 钉死（不随 review_wait_secs 派生波动）。
    assert_eq!(resolved(&cfg.worker, 1800), Some(600));
    assert_eq!(resolved(&cfg.worker, 0), Some(600));
    assert_eq!(resolved(&cfg.worker, 100_000), Some(600));
}

#[test]
fn derived_follows_review_wait_secs() {
    let w = BoardWorkerConfig::default();
    // 派生臂随现读 review_wait_secs 走：0（不等直接裁决）= 预算关；
    // 900 → 1800；60 → 120。
    assert_eq!(resolved(&w, 0), None);
    assert_eq!(resolved(&w, 900), Some(1800));
    assert_eq!(resolved(&w, 60), Some(120));
}

#[test]
fn roundtrip_preserves_key() {
    let cfg: BoardFlagConfig =
        serde_json::from_str(r#"{"worker":{"max_sleep_total_secs":1234}}"#).unwrap();
    // typed 保存 roundtrip 不丢键。
    let back: BoardFlagConfig =
        serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert_eq!(back.worker.max_sleep_total_secs, Some(1234));
    assert_eq!(resolved(&back.worker, 1800), Some(1234));
}

// BUG-20261212-107：显式档解析——只认显式键，缺省（含派生）= None。
// 项目 loop 混载交互会话，派生默认只在纯 worker（集群 worker 臂）生效。
#[test]
fn explicit_resolution_arms_only_on_explicit_key() {
    let missing: BoardFlagConfig = serde_json::from_str("{}").unwrap();
    assert!(
        missing
            .worker
            .resolved_sleep_budget_secs_explicit()
            .is_none(),
        "缺省（派生路径不参与）= 不装配"
    );
    let zero: BoardFlagConfig =
        serde_json::from_str(r#"{"worker":{"max_sleep_total_secs":0}}"#).unwrap();
    assert!(
        zero.worker.resolved_sleep_budget_secs_explicit().is_none(),
        "显式 0 = 关"
    );
    let n: BoardFlagConfig =
        serde_json::from_str(r#"{"worker":{"max_sleep_total_secs":600}}"#).unwrap();
    assert_eq!(
        n.worker.resolved_sleep_budget_secs_explicit(),
        Some(600),
        "显式 n = 钉死 n"
    );
}
