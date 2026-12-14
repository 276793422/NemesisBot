//! D3-b（R6048 升级兼容对账，2026-12-14 用户裁决 b）：陈旧模板默认值
//! WARN 提示不搬家——回归网钉「不搬家」语义（历史模板值过 post_process
//! 后原样保留，绝不被迁移改写）。

use crate::load_config;

fn temp_config_path(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("nemesis-cfg-stale-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir.join("config.json")
}

#[test]
fn stale_template_max_tool_iterations_not_migrated() {
    let path = temp_config_path("iters");
    std::fs::write(
        &path,
        r#"{"agents": {"defaults": {"max_tool_iterations": 100}}}"#,
    )
    .unwrap();
    let cfg = load_config(&path).expect("旧模板配置可加载");
    // 核心保证：值原样保留（WARN 提示但不搬家）。
    assert_eq!(cfg.agents.defaults.max_tool_iterations, 100);
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn stale_template_mode_not_migrated() {
    let path = temp_config_path("mode");
    std::fs::write(
        &path,
        r#"{"agents": {"defaults": {"concurrent_request_mode": "reject"}}}"#,
    )
    .unwrap();
    let cfg = load_config(&path).expect("旧模板配置可加载");
    assert_eq!(cfg.agents.defaults.concurrent_request_mode, "reject");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn current_defaults_untouched_by_post_process() {
    // 现行默认形态（0/steer，键显式写出）零改动零 WARN 触发面。
    let path = temp_config_path("fresh");
    std::fs::write(
        &path,
        r#"{"agents": {"defaults": {"max_tool_iterations": 0, "concurrent_request_mode": "steer"}}}"#,
    )
    .unwrap();
    let cfg = load_config(&path).expect("现行默认配置可加载");
    assert_eq!(cfg.agents.defaults.max_tool_iterations, 0);
    assert_eq!(cfg.agents.defaults.concurrent_request_mode, "steer");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}

#[test]
fn explicit_non_template_values_untouched() {
    // 用户显式自定义值（非模板值域）原样保留。
    let path = temp_config_path("custom");
    std::fs::write(
        &path,
        r#"{"agents": {"defaults": {"max_tool_iterations": 42, "concurrent_request_mode": "queue"}}}"#,
    )
    .unwrap();
    let cfg = load_config(&path).expect("自定义配置可加载");
    assert_eq!(cfg.agents.defaults.max_tool_iterations, 42);
    assert_eq!(cfg.agents.defaults.concurrent_request_mode, "queue");
    let _ = std::fs::remove_dir_all(path.parent().unwrap());
}
