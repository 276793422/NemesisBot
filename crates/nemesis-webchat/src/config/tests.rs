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

/// BUG-20261211-031 回归锁：save 必须走原子写家族规范——save→load
/// roundtrip 成立 + 父目录缺席自动创建 + 落盘后无 tmp 残留（rename 消费
/// 、失败臂清理）。旧实现裸 fs::write：撕写窗口崩溃损 config.toml →
/// 下次启动 loud 拒装配，全部 webchat 模型死到用户手删文件。
#[test]
fn save_roundtrip_atomic_no_tmp_residue() {
    let dir = tempfile::tempdir().unwrap();
    // 父目录缺席形态（首启无 webchat/ 目录的工作区）——原子 helper 自建。
    let p = dir.path().join("webchat").join("config.toml");
    let mut cfg = WebChatConfig::default();
    cfg.sites.insert(
        "kimi".to_string(),
        crate::config::SiteConfig {
            enabled: true,
            default_variant: String::new(),
        },
    );
    cfg.save(&p).expect("save 成功（含父目录自建）");
    let back = WebChatConfig::load_or_default(&p).expect("roundtrip 解析");
    assert!(back.site_enabled("kimi"), "新插站点持久化");
    assert!(back.site_enabled("deepseek"), "默认站点持久化");
    // 无 tmp 残留；read_dir 消费显式排序（顺序是平台实现细节）。
    let mut residue: Vec<String> = std::fs::read_dir(dir.path().join("webchat"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    residue.sort();
    assert_eq!(
        residue,
        vec!["config.toml".to_string()],
        "落盘后目录应只剩 config.toml（无 tmp 残留）: {residue:?}"
    );
}
