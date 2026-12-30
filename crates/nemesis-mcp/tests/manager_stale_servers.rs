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

// BUG-20261228-083：总开关并入对账——`enabled=false` 与 servers 清空同语义
// （开关关 = 无 server 可挂载），条目原样在册也全部 acked 成 ghost、无新可挂。

fn write_cfg_enabled(path: &Path, enabled: bool, servers: serde_json::Value) {
    std::fs::write(
        path,
        serde_json::json!({ "enabled": enabled, "servers": servers }).to_string(),
    )
    .unwrap();
}

#[test]
fn disabled_switch_classifies_all_acked_as_ghosts_with_entries_intact() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    let servers = serde_json::json!([
        { "name": "alpha", "command": "cmd-a", "args": [] },
        { "name": "beta", "command": "cmd-b", "args": ["x"] }
    ]);
    write_cfg(&cfg, servers.clone());
    let mut mgr = McpManager::new(cfg.clone());
    mgr.ack_server("alpha");
    mgr.ack_server("beta");

    // 只翻开关：条目逐字节不变（指纹不漂移），旧对账对此结构性失明。
    write_cfg_enabled(&cfg, false, servers);
    mgr.load_config().unwrap();

    let (ghosts, changed) = mgr.stale_servers();
    assert_eq!(
        ghosts,
        vec!["alpha".to_string(), "beta".to_string()],
        "开关关 = 全部已挂载 server 成 ghost"
    );
    assert!(changed.is_empty(), "changed: {changed:?}");

    // 关闭态无新可挂：注册前缀为空（全部已摘）也不得判新。
    assert!(
        mgr.find_new_servers(&[]).is_empty(),
        "关闭态不得产出待挂载 server"
    );
}

#[test]
fn disabled_switch_fingerprints_ignored_until_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_cfg(
        &cfg,
        serde_json::json!([{ "name": "alpha", "command": "cmd-old", "args": [] }]),
    );
    let mut mgr = McpManager::new(cfg.clone());
    mgr.ack_server("alpha");

    // 关闭态下条目定义同时漂移 → 仍只报 ghost（摘除即清 ack，重开后整条重挂）。
    write_cfg_enabled(
        &cfg,
        false,
        serde_json::json!([{ "name": "alpha", "command": "cmd-new", "args": [] }]),
    );
    mgr.load_config().unwrap();
    let (ghosts, changed) = mgr.stale_servers();
    assert_eq!(ghosts, vec!["alpha".to_string()]);
    assert!(changed.is_empty());

    // 摘除后清 ack → 对账干净；重开（enabled=true）→ 判新重挂。
    assert!(mgr.unack_server("alpha"));
    let (ghosts, changed) = mgr.stale_servers();
    assert!(ghosts.is_empty() && changed.is_empty());
    write_cfg_enabled(
        &cfg,
        true,
        serde_json::json!([{ "name": "alpha", "command": "cmd-new", "args": [] }]),
    );
    mgr.load_config().unwrap();
    let new_srvs = mgr.find_new_servers(&[]);
    assert_eq!(new_srvs.len(), 1);
    assert_eq!(new_srvs[0].command, "cmd-new");
}

#[test]
fn disabled_switch_without_acked_servers_stays_clean() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_cfg_enabled(
        &cfg,
        false,
        serde_json::json!([{ "name": "alpha", "command": "cmd-a", "args": [] }]),
    );
    let mgr = McpManager::new(cfg.clone());
    let (ghosts, changed) = mgr.stale_servers();
    assert!(ghosts.is_empty() && changed.is_empty());
    assert!(mgr.find_new_servers(&[]).is_empty());
}

// B70：运行期目录变更旗标记账面——take = swap(false) 一次性消费 +
// 排序去重；新旗标覆盖旧旗标条目（重挂载替换）。
#[test]
fn runtime_stale_flags_take_once_sorted() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.mcp.json");
    write_cfg(
        &cfg,
        serde_json::json!([{ "name": "alpha", "command": "cmd-a", "args": [] }]),
    );
    let mgr = McpManager::new(cfg);

    // 初始无记账：take 空。
    assert!(mgr.take_runtime_stale_servers().is_empty());

    // 记 a/b 两个旗标（b 先置 true）→ take 得排序双名 → 再 take 空。
    let fa = Arc::new(AtomicBool::new(false));
    let fb = Arc::new(AtomicBool::new(true));
    mgr.note_runtime_stale_flag("alpha", fa.clone());
    mgr.note_runtime_stale_flag("beta", fb.clone());
    fa.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        mgr.take_runtime_stale_servers(),
        vec!["alpha".to_string(), "beta".to_string()],
        "按名字排序，与记账顺序无关"
    );
    assert!(
        mgr.take_runtime_stale_servers().is_empty(),
        "swap(false) 一次性消费"
    );

    // 只重置 alpha → take 单名。
    fa.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(mgr.take_runtime_stale_servers(), vec!["alpha".to_string()]);

    // 同名覆盖记账：新旗标替换旧条目，旧旗标翻转不再影响 take。
    let fa2 = Arc::new(AtomicBool::new(false));
    mgr.note_runtime_stale_flag("alpha", fa2.clone());
    fa.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(
        mgr.take_runtime_stale_servers().is_empty(),
        "旧旗标残留信号随条目替换丢弃"
    );
    fa2.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(mgr.take_runtime_stale_servers(), vec!["alpha".to_string()]);
}
