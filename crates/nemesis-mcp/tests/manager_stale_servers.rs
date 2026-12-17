//! BUG-20261217-019：热重载对账（ack 指纹 / ghost / changed 分类）单元面。
//!
//! 背景：旧实现 check_mcp_reload 只收编新增（find_new_servers 前缀正推），
//! 被删 server 的工具永久滞留 agent 注册表、孤儿 stdio client 子进程照常
//! 存活，同名替换 server 的新定义永不生效。对账单一真相源 = manager 侧
//! ack 指纹表：ghost = ack 在册但配置已删；changed = 同名但指纹漂移。

use nemesis_mcp::manager::McpManager;
use std::path::Path;

fn write_cfg(path: &Path, servers: serde_json::Value) {
    std::fs::write(
        path,
        serde_json::json!({ "enabled": true, "servers": servers }).to_string(),
    )
    .unwrap();
}

#[test]
fn ack_then_no_change_reports_clean() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_cfg(
        &cfg,
        serde_json::json!([
            { "name": "alpha", "command": "cmd-a", "args": [] },
            { "name": "beta", "command": "cmd-b", "args": ["x"] }
        ]),
    );
    let mut mgr = McpManager::new(cfg.clone());

    mgr.ack_server("alpha");
    mgr.ack_server("beta");
    let (ghosts, changed) = mgr.stale_servers();
    assert!(ghosts.is_empty(), "ghosts: {ghosts:?}");
    assert!(changed.is_empty(), "changed: {changed:?}");
}

#[test]
fn removal_and_replacement_are_classified() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_cfg(
        &cfg,
        serde_json::json!([
            { "name": "kept", "command": "cmd-k", "args": [] },
            { "name": "removed", "command": "cmd-r", "args": [] },
            { "name": "replaced", "command": "cmd-old", "args": [] }
        ]),
    );
    let mut mgr = McpManager::new(cfg.clone());
    mgr.ack_server("kept");
    mgr.ack_server("removed");
    mgr.ack_server("replaced");

    // 配置改写：removed 删除；replaced 同名换命令（指纹漂移）；kept 不动。
    write_cfg(
        &cfg,
        serde_json::json!([
            { "name": "kept", "command": "cmd-k", "args": [] },
            { "name": "replaced", "command": "cmd-new", "args": [] }
        ]),
    );
    mgr.load_config().unwrap();

    let (ghosts, changed) = mgr.stale_servers();
    assert_eq!(ghosts, vec!["removed".to_string()]);
    assert_eq!(changed, vec!["replaced".to_string()]);

    // 摘除后清 ack：ghost 消失；changed 清 ack 后待重挂载重新 ack。
    assert!(mgr.unack_server("removed"));
    assert!(mgr.unack_server("replaced"));
    let (ghosts, changed) = mgr.stale_servers();
    assert!(ghosts.is_empty() && changed.is_empty());
    // 未 ack 的名字 unack = false（幂等诚实面）。
    assert!(!mgr.unack_server("removed"));
}

#[test]
fn ack_unknown_name_is_defensive_noop() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_cfg(
        &cfg,
        serde_json::json!([{ "name": "alpha", "command": "cmd-a", "args": [] }]),
    );
    let mut mgr = McpManager::new(cfg.clone());
    // 配置中无此名（发现与 ack 间配置被并发改写的窗口）→ 不记录。
    mgr.ack_server("phantom");
    let (ghosts, changed) = mgr.stale_servers();
    assert!(ghosts.is_empty() && changed.is_empty());
}

#[test]
fn disabled_config_classifies_all_acked_as_ghosts() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_cfg(
        &cfg,
        serde_json::json!([{ "name": "alpha", "command": "cmd-a", "args": [] }]),
    );
    let mut mgr = McpManager::new(cfg.clone());
    mgr.ack_server("alpha");

    // 全局禁用（servers 清空）→ 全部 acked 成 ghost → 上层摘除全部工具。
    std::fs::write(&cfg, r#"{"enabled": true, "servers": []}"#).unwrap();
    mgr.load_config().unwrap();
    let (ghosts, changed) = mgr.stale_servers();
    assert_eq!(ghosts, vec!["alpha".to_string()]);
    assert!(changed.is_empty());
}
