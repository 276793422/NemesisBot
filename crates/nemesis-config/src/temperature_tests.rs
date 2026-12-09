//! BUG-20261204-023：`agents.defaults.temperature` 死键接活测试面。
//!
//! - 三条写路径（env / config.set_field / OpenClaw 迁移）此前全部落在
//!   无消费者的死键上，主循环硬编码 0.7——接活后 raw-JSON 解析
//!   （`resolve_temperature`）是 AgentLoop 世代快照读的单一真相源；
//! - 键路径（agents.defaults.temperature）/ 缺省 0.7 / 值域 0..=2 必须与
//!   typed 字段（`AgentDefaults.temperature`，serde 缺省
//!   `default_temperature` = [`DEFAULT_TEMPERATURE`]）单源。

use super::*;

#[test]
fn temperature_serde_default_is_070_when_key_absent() {
    // 顶层 `{}`：agents/defaults 键整体缺席 → 字段级 #[serde(default)]
    // → default_temperature() = DEFAULT_TEMPERATURE（0.7）。
    let cfg: Config = serde_json::from_str("{}").expect("empty config parses");
    assert_eq!(
        cfg.agents.defaults.temperature, DEFAULT_TEMPERATURE,
        "缺键 = 缺省 0.7（接活前主循环硬编码同值，配置零漂移）"
    );
    let cfg2: Config = serde_json::from_str(r#"{"agents": {"defaults": {}}}"#).expect("parses");
    assert_eq!(cfg2.agents.defaults.temperature, DEFAULT_TEMPERATURE);
}

#[test]
fn temperature_typed_roundtrip_preserves_explicit_values() {
    for v in [0.0f64, 0.3, 0.7, 1.0, 2.0] {
        let cfg: Config = serde_json::from_str(&format!(
            r#"{{"agents": {{"defaults": {{"temperature": {v}}}}}}}"#
        ))
        .expect("parses");
        assert_eq!(
            cfg.agents.defaults.temperature, v,
            "显式值 {v} roundtrip 不丢"
        );
    }
}

#[test]
fn temperature_resolve_valid_values() {
    // BUG-20261206-088：resolve_temperature 读 env（023 接活的 env 臂），
    // 无 env 断言必须持进程级锁 + 清场（并行 env 测试互踩实录见
    // security_scan_tests::off_restrict_resolver_three_states）。
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    // SAFETY: env 写窗口由 GLOBAL_STATE_LOCK 串行化。
    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_TEMPERATURE");
    }
    for v in [0.0f64, 0.3, 1.0, 2.0] {
        let raw: serde_json::Value = serde_json::from_str(&format!(
            r#"{{"agents": {{"defaults": {{"temperature": {v}}}}}}}"#
        ))
        .expect("parses");
        assert_eq!(resolve_temperature(Some(&raw)), v, "合法域值 {v} 原样解析");
    }
}

#[test]
fn temperature_resolve_defaults_on_missing_or_garbage() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    // SAFETY: env 写窗口由 GLOBAL_STATE_LOCK 串行化。
    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_TEMPERATURE");
    }
    // 缺顶层 / 缺 agents / 缺 defaults / 缺 temperature 键 → 缺省。
    let empty: serde_json::Value = serde_json::from_str("{}").expect("parses");
    assert_eq!(resolve_temperature(Some(&empty)), DEFAULT_TEMPERATURE);
    assert_eq!(resolve_temperature(None), DEFAULT_TEMPERATURE);
    let no_key: serde_json::Value =
        serde_json::from_str(r#"{"agents": {"defaults": {"max_tokens": 4096}}}"#).expect("parses");
    assert_eq!(resolve_temperature(Some(&no_key)), DEFAULT_TEMPERATURE);
    // 非数（字符串）/ NaN 形态 → 缺省。
    let garbage: serde_json::Value =
        serde_json::from_str(r#"{"agents": {"defaults": {"temperature": "hot"}}}"#)
            .expect("parses");
    assert_eq!(resolve_temperature(Some(&garbage)), DEFAULT_TEMPERATURE);
}

#[test]
fn temperature_resolve_out_of_range_falls_to_default() {
    let _guard = GLOBAL_STATE_LOCK.lock().unwrap();
    // SAFETY: env 写窗口由 GLOBAL_STATE_LOCK 串行化。
    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_TEMPERATURE");
    }
    // 越域（<0 或 >2，与 UI 表单 0-2 校验同界）→ 缺省 0.7，不透传坏值。
    for v in [-0.5f64, 2.5, 100.0] {
        let raw: serde_json::Value = serde_json::from_str(&format!(
            r#"{{"agents": {{"defaults": {{"temperature": {v}}}}}}}"#
        ))
        .expect("parses");
        assert_eq!(
            resolve_temperature(Some(&raw)),
            DEFAULT_TEMPERATURE,
            "越域值 {v} 按未设处理（缺省 0.7）"
        );
    }
}
