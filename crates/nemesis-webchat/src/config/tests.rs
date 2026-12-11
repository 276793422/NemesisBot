//! 配置加载测试（独立文件；生产文件只留 `#[cfg(test)] mod tests;`）。

use std::path::PathBuf;

use crate::config::{DEFAULT_BIND, QueueConfig, WebChatConfig};

/// 落盘测试配置（系统临时目录 + 进程 id + 名字 = 唯一；测试收尾自删）。
fn write_cfg(name: &str, body: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("webchat-cfg-test-{}-{name}", std::process::id()));
    std::fs::write(&p, body).expect("write");
    p
}

#[test]
fn missing_file_falls_back_to_defaults() {
    let cfg = WebChatConfig::load_or_default(&PathBuf::from("Z:/definitely/not/here/config.toml"))
        .expect("缺失文件 = 全默认");
    assert_eq!(cfg.server.bind, DEFAULT_BIND);
    assert_eq!(cfg.server.bind, "127.0.0.1:15750");
    assert!(cfg.server.token.is_empty());
    assert!(cfg.site_enabled("deepseek"));
    assert!(!cfg.site_enabled("unknown-site"));
}

#[test]
fn parse_failure_is_loud_error() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("bad.toml");
    std::fs::write(&p, "[server]\nbind = 12345\nthis_key_does_not_exist = 1\n").unwrap();
    let err = WebChatConfig::load_or_default(&p).unwrap_err();
    assert!(err.contains("解析配置"));
}

#[test]
fn deny_unknown_fields_rejects_typo_keys() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("typo.toml");
    std::fs::write(&p, "[turn]\nquiet_ms = 3000\nquiettime = 5\n").unwrap();
    assert!(WebChatConfig::load_or_default(&p).is_err());
}

#[test]
fn partial_config_merges_with_defaults() {
    let p = write_cfg(
        "partial.toml",
        "[server]\nbind = \"127.0.0.1:15999\"\n\n[turn]\nquiet_ms = 5000\n",
    );
    let cfg = WebChatConfig::load_or_default(&p).expect("解析");
    assert_eq!(cfg.server.bind, "127.0.0.1:15999");
    assert_eq!(cfg.turn.quiet_ms, 5000);
    // 未写的键保持默认。
    assert_eq!(cfg.turn.max_turn_ms, 300_000);
    assert_eq!(cfg.turn.poll_interval_ms, 400);
    assert_eq!(cfg.turn.stable_ms, 1000);
    assert_eq!(cfg.turn.ready_timeout_ms, 30_000);
    let _ = std::fs::remove_file(&p);
}

#[test]
fn new_turn_keys_overridable() {
    let p = write_cfg(
        "turn-keys.toml",
        "[turn]\nstable_ms = 0\nready_timeout_ms = 15000\n",
    );
    let cfg = WebChatConfig::load_or_default(&p).expect("解析");
    assert_eq!(cfg.turn.stable_ms, 0);
    assert_eq!(cfg.turn.ready_timeout_ms, 15_000);
    let _ = std::fs::remove_file(&p);
}

#[test]
fn sites_map_overrides_default_variant() {
    let p = write_cfg(
        "sites.toml",
        "[sites.deepseek]\nenabled = true\ndefault_variant = \"reasoner\"\n",
    );
    let cfg = WebChatConfig::load_or_default(&p).unwrap();
    assert_eq!(cfg.default_variant("deepseek", "chat"), "reasoner");
    let _ = std::fs::remove_file(&p);
}

#[test]
fn default_variant_falls_back_to_adapter_first() {
    let cfg = WebChatConfig::default();
    // config 里 default_variant = "chat" 生效。
    assert_eq!(cfg.default_variant("deepseek", "chat"), "chat");
    // 未登记站点 → fallback。
    assert_eq!(cfg.default_variant("other", "vv"), "vv");
    // 空串 = 视为未配置。
    let cfg2 = WebChatConfig {
        sites: std::collections::BTreeMap::from([(
            "x".to_string(),
            crate::config::SiteConfig {
                enabled: true,
                default_variant: "  ".to_string(),
            },
        )]),
        ..WebChatConfig::default()
    };
    assert_eq!(cfg2.default_variant("x", "fb"), "fb");
}

#[test]
fn queue_cap_zero_maps_to_four() {
    assert_eq!(QueueConfig { cap: 0 }.effective_cap(), 4);
    assert_eq!(QueueConfig { cap: 1 }.effective_cap(), 1);
    assert_eq!(QueueConfig { cap: 9 }.effective_cap(), 9);
}
