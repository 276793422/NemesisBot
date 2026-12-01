//! 接力确认（`board.relay` 段）配置面测试：serde 缺省铁律（缺键=关）/
//! 显式开启 roundtrip / self_relay_max 缺省 2。

use crate::BoardFlagConfig;

#[test]
fn relay_defaults_to_disabled() {
    let cfg: BoardFlagConfig = serde_json::from_str("{}").unwrap();
    assert!(!cfg.relay.enabled, "缺键 = 关（升级零行为变化）");
    assert_eq!(cfg.relay.self_relay_max, 2, "缺键自继续上限 = 2");
}

#[test]
fn relay_explicit_enabled_roundtrips() {
    let cfg: BoardFlagConfig =
        serde_json::from_str(r#"{"relay": {"enabled": true, "self_relay_max": 3}}"#).unwrap();
    assert!(cfg.relay.enabled);
    assert_eq!(cfg.relay.self_relay_max, 3);
    let json = serde_json::to_string(&cfg).unwrap();
    let re: BoardFlagConfig = serde_json::from_str(&json).unwrap();
    assert_eq!(re.relay, cfg.relay, "typed roundtrip 保留 relay 段");
}

#[test]
fn relay_partial_keys_fall_back_per_field() {
    let cfg: BoardFlagConfig = serde_json::from_str(r#"{"relay": {"enabled": true}}"#).unwrap();
    assert!(cfg.relay.enabled);
    assert_eq!(
        cfg.relay.self_relay_max, 2,
        "段内缺键按字段默认（#[serde(default)] 每字段全可省）"
    );
}

#[test]
fn relay_disabled_in_default_impl() {
    let cfg = BoardFlagConfig::default();
    assert!(!cfg.relay.enabled);
    assert_eq!(cfg.relay.self_relay_max, 2);
}
