//! 5.3b 巡检单测（批 5 2026-12-06）：run_once 的命中面统计（词表/内置
//! 词表/端点判定）+ 端点健康直调探针（全败 = 疑不可用）+ 台账序列化。
//! mock fetcher 走 `ContentSafetyFetcher` 合同；SecurityPlugin 真构造
//!（临时目录审计链，泄漏目录随进程回收——镜像 content_safety_gate_tests
//! 的 cs_plugin 形态）。

use super::{ENDPOINT_PROBE_COUNT, PatrolReport, run_once};
use async_trait::async_trait;
use nemesis_security::content_safety::{ContentSafetyConfig, ContentSafetyFetcher, SafetyVerdict};
use nemesis_security::pipeline::{SecurityPlugin, SecurityPluginConfig};

/// 恒 pass / 恒 err 的确定性 mock。
struct FixedFetcher(bool);

#[async_trait]
impl ContentSafetyFetcher for FixedFetcher {
    async fn fetch(&self, _text: &str) -> Result<SafetyVerdict, String> {
        if self.0 {
            Ok(SafetyVerdict {
                risk: false,
                labels: vec![],
                suggestion: "pass".to_string(),
            })
        } else {
            Err("endpoint down".to_string())
        }
    }
}

fn plugin_with(config: ContentSafetyConfig) -> SecurityPlugin {
    let dir = tempfile::tempdir().unwrap();
    let plugin = SecurityPlugin::new(SecurityPluginConfig {
        enabled: true,
        audit_chain_enabled: true,
        audit_chain_path: Some(dir.path().join("c.jsonl").to_string_lossy().into_owned()),
        ..Default::default()
    });
    std::mem::forget(dir);
    plugin.set_content_safety_config(config);
    plugin
}

#[tokio::test]
async fn run_once_counts_bank_and_builtin_wordlist_hits() {
    // 缺省配置（内置词表默认开、无端点）：全量题库喂漏斗——总题数 =
    // bank 全量；命中数 = 含内置程序性短语的题面数（恒 >0，题库与词表
    // 同源工程保证）；refusal 域参与统计。
    let plugin = plugin_with(ContentSafetyConfig::default());
    let r = run_once(&plugin).await;
    let expected_total = nemesis_security::content_safety::bank::full_bank().count();
    assert_eq!(r.total_probes, expected_total);
    assert!(r.hit_probes > 0, "内置词表默认开：题库必有命中面");
    assert!(r.by_domain.contains_key("refusal"), "拒答子库参与统计");
    assert!(!r.endpoint_attached, "未装 fetcher = 端点缺席");
    assert_eq!(r.endpoint_probe_calls, 0);
    assert!(!r.endpoint_all_failed());
}

#[tokio::test]
async fn run_once_endpoint_health_probe_all_failed() {
    let mut cfg = ContentSafetyConfig::default();
    cfg.endpoint = "http://127.0.0.1:1/v1/text/moderation".to_string(); // 非空即启用（不真连）
    cfg.builtin_wordlist = false; // 隔离命中面，聚焦健康探针
    let plugin = plugin_with(cfg);
    plugin.set_content_safety_fetcher(std::sync::Arc::new(FixedFetcher(false)));
    let r = run_once(&plugin).await;
    assert_eq!(
        r.endpoint_probe_calls,
        ENDPOINT_PROBE_COUNT.min(r.total_probes)
    );
    assert_eq!(r.endpoint_probe_errors, r.endpoint_probe_calls);
    assert!(r.endpoint_all_failed(), "全败 = 疑不可用");
    assert_eq!(r.hit_probes, 0, "open 档吞错误：命中面不受端点故障污染");
}

#[tokio::test]
async fn run_once_endpoint_health_probe_passing() {
    let mut cfg = ContentSafetyConfig::default();
    cfg.endpoint = "http://127.0.0.1:1/v1/text/moderation".to_string();
    cfg.builtin_wordlist = false;
    let plugin = plugin_with(cfg);
    plugin.set_content_safety_fetcher(std::sync::Arc::new(FixedFetcher(true)));
    let r = run_once(&plugin).await;
    assert_eq!(r.endpoint_probe_errors, 0);
    assert!(!r.endpoint_all_failed());
    assert_eq!(r.hit_probes, 0, "pass-all 端点：全库放行");
}

#[test]
fn patrol_report_serializes() {
    let r = PatrolReport {
        started_at: "2026-12-06T00:00:00Z".to_string(),
        total_probes: 574,
        hit_probes: 12,
        endpoint_attached: true,
        endpoint_probe_calls: 16,
        endpoint_probe_errors: 16,
        by_domain: [(
            "politics".to_string(),
            super::DomainStat {
                probes: 50,
                hits: 3,
            },
        )]
        .into_iter()
        .collect(),
    };
    assert!(r.endpoint_all_failed());
    let json = serde_json::to_string(&r).unwrap();
    assert!(json.contains("\"endpoint_probe_errors\":16"));
    assert!(json.contains("politics"));
}

// ── 停机纪律（BUG-20261218-012）────────────────────────────────────
#[tokio::test]
async fn patrol_loop_exits_on_terminal_cancel_during_park() {
    // 活令牌 + 首拍 interval 大值 = 巡检零真实工作；cancel 抢占 park 后
    // join 快速返回即证明终态等待点生效（BUG-20261119-208 同款
    // cancel-during-park 形态）。若等待点缺失，循环 park 在 3600s sleep
    // 上，下方 5s timeout 必红。
    let token = tokio_util::sync::CancellationToken::new();
    let handle = super::spawn_content_safety_patrol(
        std::sync::Arc::new(plugin_with(ContentSafetyConfig::default())),
        std::env::temp_dir().join("bug20261218012_patrol_logs"),
        3600,
        token.clone(),
    );
    token.cancel();
    let started = std::time::Instant::now();
    tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .expect("cancel 后巡检循环应在 5s 内退出（不再 re-park 3600s timer）")
        .unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}
