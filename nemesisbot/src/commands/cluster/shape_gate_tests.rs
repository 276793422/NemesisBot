// 刻意设计：本文件测试用进程级串行锁（GLOBAL_STATE_LOCK 等 env/资源互斥锁）
// 保护环境操作，guard 必须跨 async 测试体的 await 持有；#[tokio::test] 每个
// 测试独立 current_thread runtime，持锁方在自己线程上恢复运行，不会死锁。
// 测试域统一豁免（逐处 allow 不现实）。
#![allow(clippy::await_holding_lock)]

// BUG-20261228-095：config.cluster.json / config.json `cluster` 段 CLI 写点
// 形状闸。三态夹具：顶层 null=升格落键（044 口径）、标量/数组=loud 拒
// （文案声明「写拒绝，文件未动」且字节原样）、对象=写。

use super::*;
use tempfile::TempDir;

/// 非对象顶层四形态：数组 / 字符串 / 数字 / 布尔。
const NON_OBJECT: [&str; 4] = ["[]", "\"str\"", "5", "true"];

/// 旧形态漫游配置（QUIC 解耦前：relay 段 + 客户端三键都住 config.cluster.json
/// 的 roaming 段——config.quic.json 的「旧位置首读迁移」唯一来源）。
const LEGACY_ROAMING: &str = r#"{
  "enabled": true,
  "port": 11949,
  "roaming": {
    "relay": { "url": "wss://relay.example/x", "bootstrap": true },
    "relay_url": "wss://client.example",
    "relay_token": "legacy-token",
    "rendezvous_url": "https://rdv.example"
  }
}"#;

struct ShapeHomeEnv {
    _tmp: TempDir,
    home: std::path::PathBuf,
}

impl Drop for ShapeHomeEnv {
    fn drop(&mut self) {
        unsafe { std::env::remove_var("NEMESISBOT_HOME") };
    }
}

/// NEMESISBOT_HOME 重定向到 tempdir（调用方须先持 GLOBAL_STATE_LOCK）。
fn env_home() -> ShapeHomeEnv {
    let tmp = TempDir::new().unwrap();
    let home = tmp.path().join(".nemesisbot");
    std::fs::create_dir_all(home.join("workspace").join("config")).unwrap();
    unsafe { std::env::set_var("NEMESISBOT_HOME", tmp.path()) };
    ShapeHomeEnv { _tmp: tmp, home }
}

/// 不动 env 的 home（直测写点函数用）。
fn plain_home(tmp: &TempDir) -> std::path::PathBuf {
    let home = tmp.path().join(".nemesisbot");
    std::fs::create_dir_all(home.join("workspace").join("config")).unwrap();
    home
}

fn read(path: &std::path::Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn parse(path: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&read(path)).unwrap()
}

/// loud 拒断言：文案声明「写拒绝，文件未动」，且文件字节原样；返回错误
/// 文本供调用方追加子串断言。
fn assert_rejected(
    result: Result<()>,
    path: &std::path::Path,
    original: &str,
    ctx: &str,
) -> String {
    let err = result.expect_err(ctx);
    let msg = err.to_string();
    assert!(
        msg.contains("写拒绝，文件未动"),
        "{ctx}: 须声明写拒绝且文件未动，实得: {msg}"
    );
    assert_eq!(read(path), original, "{ctx}: 拒绝后文件必须字节原样");
    msg
}

// ---------------------------------------------------------------------------
// update_cluster_config / update_main_config_cluster 直测
// ---------------------------------------------------------------------------

#[test]
fn r6823_update_cluster_config_null_top_level_upgrades_and_writes() {
    let tmp = TempDir::new().unwrap();
    let home = plain_home(&tmp);
    let cfg_path = crate::common::cluster_config_path(&home);
    std::fs::write(&cfg_path, "null").unwrap();
    update_cluster_config(&home, "enabled", true).unwrap();
    assert_eq!(
        parse(&cfg_path),
        serde_json::json!({ "enabled": true }),
        "顶层 null 必须升格后落键"
    );
}

#[test]
fn r6823_update_cluster_config_non_object_top_level_rejected_untouched() {
    for raw in NON_OBJECT {
        let tmp = TempDir::new().unwrap();
        let home = plain_home(&tmp);
        let cfg_path = crate::common::cluster_config_path(&home);
        std::fs::write(&cfg_path, raw).unwrap();
        let res = update_cluster_config(&home, "enabled", true);
        assert_rejected(
            res,
            &cfg_path,
            raw,
            &format!("config.cluster.json 顶层 {raw}"),
        );
    }
}

#[test]
fn r6823_update_main_config_cluster_null_top_level_upgrades_and_writes() {
    let tmp = TempDir::new().unwrap();
    let home = plain_home(&tmp);
    let cfg_path = crate::common::config_path(&home);
    std::fs::write(&cfg_path, "null").unwrap();
    update_main_config_cluster(&home, true).unwrap();
    assert_eq!(
        parse(&cfg_path),
        serde_json::json!({ "cluster": { "enabled": true } }),
        "顶层 null 必须升格后落 cluster 段"
    );
}

#[test]
fn r6823_update_main_config_cluster_non_object_top_level_rejected_untouched() {
    for raw in NON_OBJECT {
        let tmp = TempDir::new().unwrap();
        let home = plain_home(&tmp);
        let cfg_path = crate::common::config_path(&home);
        std::fs::write(&cfg_path, raw).unwrap();
        let res = update_main_config_cluster(&home, true);
        assert_rejected(res, &cfg_path, raw, &format!("config.json 顶层 {raw}"));
    }
}

#[test]
fn r6823_update_main_config_cluster_non_object_section_rejected_untouched() {
    let cases: [(&str, &str); 4] = [
        (r#"{"cluster": [], "other": 1}"#, "数组"),
        (r#"{"cluster": "str", "other": 1}"#, "字符串"),
        (r#"{"cluster": 5, "other": 1}"#, "数字"),
        (r#"{"cluster": true, "other": 1}"#, "布尔"),
    ];
    for (raw, label) in cases {
        let tmp = TempDir::new().unwrap();
        let home = plain_home(&tmp);
        let cfg_path = crate::common::config_path(&home);
        std::fs::write(&cfg_path, raw).unwrap();
        let res = update_main_config_cluster(&home, true);
        let ctx = format!("cluster 段为{label}");
        let msg = assert_rejected(res, &cfg_path, raw, &ctx);
        assert!(
            msg.contains("cluster 段不是 JSON 对象"),
            "{ctx}: 须点名 cluster 段"
        );
    }
}

#[test]
fn r6823_update_main_config_cluster_null_section_upgraded_sibling_preserved() {
    let tmp = TempDir::new().unwrap();
    let home = plain_home(&tmp);
    let cfg_path = crate::common::config_path(&home);
    std::fs::write(&cfg_path, r#"{"cluster": null, "other": 1}"#).unwrap();
    update_main_config_cluster(&home, true).unwrap();
    assert_eq!(
        parse(&cfg_path),
        serde_json::json!({ "cluster": { "enabled": true }, "other": 1 })
    );
}

#[test]
fn r6823_update_main_config_cluster_rmw_preserves_section_siblings() {
    let tmp = TempDir::new().unwrap();
    let home = plain_home(&tmp);
    let cfg_path = crate::common::config_path(&home);
    std::fs::write(
        &cfg_path,
        r#"{"cluster": {"enabled": false, "extra": "keep", "nested": {"a": 1}}}"#,
    )
    .unwrap();
    update_main_config_cluster(&home, true).unwrap();
    assert_eq!(
        parse(&cfg_path)["cluster"],
        serde_json::json!({ "enabled": true, "extra": "keep", "nested": {"a": 1 } }),
        "段内读改写：只动 enabled，同伴键原样保留"
    );
}

// ---------------------------------------------------------------------------
// run()：Enable / Start / Disable 写点
// ---------------------------------------------------------------------------

#[tokio::test]
async fn r6823_run_enable_non_object_cluster_config_is_loud() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = env_home();
    let cfg_path = crate::common::cluster_config_path(&th.home);
    let main_path = crate::common::config_path(&th.home);
    let main_raw = r#"{"cluster": {"enabled": false}}"#;
    for raw in NON_OBJECT {
        std::fs::write(&cfg_path, raw).unwrap();
        std::fs::write(&main_path, main_raw).unwrap();
        let res = run(ClusterAction::Enable, false).await;
        let err = res.expect_err("非对象 config.cluster.json 上 enable 必须 loud 拒");
        let msg = err.to_string();
        assert!(
            msg.contains("config.cluster.json") && msg.contains("顶层不是 JSON 对象"),
            "实得: {msg}"
        );
        assert_eq!(read(&cfg_path), raw, "拒绝后 cluster 配置字节原样");
        assert_eq!(read(&main_path), main_raw, "子系统侧拒写后主开关不得被改动");
    }
}

#[tokio::test]
async fn r6823_run_enable_non_object_main_config_is_loud() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = env_home();
    std::fs::write(
        crate::common::cluster_config_path(&th.home),
        r#"{"enabled": false, "token": "0123456789abcdef0123456789abcdef"}"#,
    )
    .unwrap();
    let main_path = crate::common::config_path(&th.home);
    for raw in NON_OBJECT {
        std::fs::write(&main_path, raw).unwrap();
        let res = run(ClusterAction::Enable, false).await;
        let err = res.expect_err("非对象 config.json 上 enable 必须 loud 拒");
        let msg = err.to_string();
        assert!(
            msg.contains("config.json") && msg.contains("顶层不是 JSON 对象"),
            "实得: {msg}"
        );
        assert_eq!(read(&main_path), raw, "拒绝后主配置字节原样");
    }
}

#[tokio::test]
async fn r6823_run_start_disable_non_object_cluster_config_is_loud() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = env_home();
    let cfg_path = crate::common::cluster_config_path(&th.home);
    for raw in NON_OBJECT {
        std::fs::write(&cfg_path, raw).unwrap();
        for (label, action) in [
            ("start", ClusterAction::Start),
            ("disable", ClusterAction::Disable),
        ] {
            let res = run(action, false).await;
            let err = res.expect_err(&format!("非对象配置上 {label} 必须 loud 拒"));
            let msg = err.to_string();
            assert!(
                msg.contains("config.cluster.json") && msg.contains("顶层不是 JSON 对象"),
                "{label} 实得: {msg}"
            );
        }
        assert_eq!(read(&cfg_path), raw, "拒绝后 cluster 配置字节原样");
    }
}

// ---------------------------------------------------------------------------
// run()：token generate --save / token set / token revoke 写点
// ---------------------------------------------------------------------------

fn token_actions() -> [(&'static str, ClusterAction); 3] {
    [
        (
            "token generate --save",
            ClusterAction::Token {
                action: TokenAction::Generate {
                    length: 32,
                    save: true,
                },
            },
        ),
        (
            "token set",
            ClusterAction::Token {
                action: TokenAction::Set {
                    token: Some("r6823-sixteen-chars-tok".to_string()),
                    generate: false,
                    length: 32,
                },
            },
        ),
        (
            "token revoke",
            ClusterAction::Token {
                action: TokenAction::Revoke,
            },
        ),
    ]
}

#[tokio::test]
async fn r6823_run_token_writers_null_config_upgrades_and_writes() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = env_home();
    let cfg_path = crate::common::cluster_config_path(&th.home);

    std::fs::write(&cfg_path, "null").unwrap();
    run(
        ClusterAction::Token {
            action: TokenAction::Generate {
                length: 32,
                save: true,
            },
        },
        false,
    )
    .await
    .unwrap();
    let token = parse(&cfg_path)["token"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert_eq!(token.len(), 44, "generate --save 必须把 token 落盘");

    run(
        ClusterAction::Token {
            action: TokenAction::Set {
                token: Some("r6823-sixteen-chars-tok".to_string()),
                generate: false,
                length: 32,
            },
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        parse(&cfg_path)["token"],
        serde_json::json!("r6823-sixteen-chars-tok"),
        "token set 必须落盘"
    );

    run(
        ClusterAction::Token {
            action: TokenAction::Revoke,
        },
        false,
    )
    .await
    .unwrap();
    assert!(
        parse(&cfg_path).get("token").is_none(),
        "token revoke 必须移除 token 键"
    );
}

#[tokio::test]
async fn r6823_run_token_writers_non_object_config_are_loud() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = env_home();
    let cfg_path = crate::common::cluster_config_path(&th.home);
    for raw in NON_OBJECT {
        std::fs::write(&cfg_path, raw).unwrap();
        for (label, action) in token_actions() {
            let res = run(action, false).await;
            let err = res.expect_err(&format!("非对象配置上 {label} 必须 loud 拒"));
            let msg = err.to_string();
            assert!(
                msg.contains("顶层不是 JSON 对象") && msg.contains("写拒绝，文件未动"),
                "{label} 实得: {msg}"
            );
        }
        assert_eq!(read(&cfg_path), raw, "拒绝后 cluster 配置字节原样");
    }
}

// ---------------------------------------------------------------------------
// run()：cluster config（端口/间隔）写点
// ---------------------------------------------------------------------------

#[tokio::test]
async fn r6823_run_config_non_object_is_loud_untouched() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = env_home();
    let cfg_path = crate::common::cluster_config_path(&th.home);
    for raw in NON_OBJECT {
        std::fs::write(&cfg_path, raw).unwrap();
        let res = run(
            ClusterAction::Config {
                udp_port: 11111,
                rpc_port: 22222,
                broadcast_interval: 66,
            },
            false,
        )
        .await;
        let err = res.expect_err("非对象配置上 cluster config 必须 loud 拒");
        let msg = err.to_string();
        assert!(
            msg.contains("config.cluster.json")
                && msg.contains("顶层不是 JSON 对象")
                && msg.contains("写拒绝，文件未动"),
            "实得: {msg}"
        );
        assert_eq!(read(&cfg_path), raw, "拒绝后 cluster 配置字节原样");
    }
}

#[tokio::test]
async fn r6823_run_config_null_with_differing_values_writes_ports() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = env_home();
    let cfg_path = crate::common::cluster_config_path(&th.home);
    std::fs::write(&cfg_path, "null").unwrap();
    run(
        ClusterAction::Config {
            udp_port: 11111,
            rpc_port: 22222,
            broadcast_interval: 66,
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        parse(&cfg_path),
        serde_json::json!({
            "port": 11111,
            "rpc_port": 22222,
            "broadcast_interval": 66
        }),
        "顶层 null 升格后端口必须落盘"
    );
}

#[tokio::test]
async fn r6823_run_config_null_with_default_values_leaves_file_untouched() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = env_home();
    let cfg_path = crate::common::cluster_config_path(&th.home);
    std::fs::write(&cfg_path, "null").unwrap();
    run(
        ClusterAction::Config {
            udp_port: 11949,
            rpc_port: 21949,
            broadcast_interval: 30,
        },
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        read(&cfg_path),
        "null",
        "值未变化不写回（与同值不重写契约一致）"
    );
}

// ---------------------------------------------------------------------------
// roaming 开关写点：段内读改写 + 形状闸 + QUIC 首读迁移源保全
// ---------------------------------------------------------------------------

fn roaming_cases() -> [(&'static str, &'static str); 4] {
    [
        (r#"{"roaming": [], "port": 1}"#, "数组"),
        (r#"{"roaming": "str", "port": 1}"#, "字符串"),
        (r#"{"roaming": 5, "port": 1}"#, "数字"),
        (r#"{"roaming": true, "port": 1}"#, "布尔"),
    ]
}

#[test]
fn r6823_set_roaming_preserves_legacy_relay_siblings_and_migration_source() {
    let tmp = TempDir::new().unwrap();
    let home = plain_home(&tmp);
    let workspace = crate::common::workspace_path(&home);
    let cfg_path = nemesis_path::resolve_cluster_config_path_in_workspace(&workspace);
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    std::fs::write(&cfg_path, LEGACY_ROAMING).unwrap();

    set_roaming_config_enabled(&workspace, false).unwrap();

    let v = parse(&cfg_path);
    assert_eq!(v["roaming"]["enabled"], serde_json::json!(false));
    assert_eq!(v["enabled"], serde_json::json!(true), "顶层同伴键不动");
    assert_eq!(v["port"], serde_json::json!(11949), "顶层同伴键不动");
    assert_eq!(
        v["roaming"]["relay"],
        serde_json::json!({ "url": "wss://relay.example/x", "bootstrap": true }),
        "旧形态 relay 段必须保留"
    );
    assert_eq!(
        v["roaming"]["relay_url"],
        serde_json::json!("wss://client.example")
    );
    assert_eq!(
        v["roaming"]["relay_token"],
        serde_json::json!("legacy-token")
    );
    assert_eq!(
        v["roaming"]["rendezvous_url"],
        serde_json::json!("https://rdv.example")
    );

    // 旧位置首读迁移源保住：config.quic.json 缺席时迁移必须仍能发生。
    let quic_path = crate::common::quic_config_path(&home);
    assert!(!quic_path.exists());
    assert!(
        nemesis_cluster::roaming::quic_config::ensure_quic_config(&cfg_path, &quic_path),
        "漫游开关写点不得破坏 QUIC 旧位置首读迁移源"
    );
    let q = parse(&quic_path);
    assert_eq!(
        q["relay"]["url"],
        serde_json::json!("wss://relay.example/x")
    );
    assert_eq!(
        q["client"]["relay_token"],
        serde_json::json!("legacy-token")
    );
    assert_eq!(
        q["client"]["rendezvous_url"],
        serde_json::json!("https://rdv.example")
    );
}

#[tokio::test]
async fn r6823_run_roaming_disable_keeps_quic_first_read_migration_source() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = env_home();
    let workspace = crate::common::workspace_path(&th.home);
    let cfg_path = nemesis_path::resolve_cluster_config_path_in_workspace(&workspace);
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    std::fs::write(&cfg_path, LEGACY_ROAMING).unwrap();

    run(
        ClusterAction::Roaming {
            action: RoamingAction::Disable,
        },
        false,
    )
    .await
    .unwrap();

    let quic_path = crate::common::quic_config_path(&th.home);
    assert!(
        nemesis_cluster::roaming::quic_config::ensure_quic_config(&cfg_path, &quic_path),
        "gateway 首启 / quic 子命令之前的 roaming 开关操作不得蒸发中继配置"
    );
}

#[test]
fn r6823_set_roaming_null_top_level_upgrades_and_writes() {
    let tmp = TempDir::new().unwrap();
    let home = plain_home(&tmp);
    let workspace = crate::common::workspace_path(&home);
    let cfg_path = nemesis_path::resolve_cluster_config_path_in_workspace(&workspace);
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    std::fs::write(&cfg_path, "null").unwrap();
    set_roaming_config_enabled(&workspace, true).unwrap();
    assert_eq!(
        parse(&cfg_path),
        serde_json::json!({ "roaming": { "enabled": true } })
    );
}

#[test]
fn r6823_set_roaming_null_section_upgraded_sibling_preserved() {
    let tmp = TempDir::new().unwrap();
    let home = plain_home(&tmp);
    let workspace = crate::common::workspace_path(&home);
    let cfg_path = nemesis_path::resolve_cluster_config_path_in_workspace(&workspace);
    std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
    std::fs::write(&cfg_path, r#"{"roaming": null, "port": 1}"#).unwrap();
    set_roaming_config_enabled(&workspace, true).unwrap();
    assert_eq!(
        parse(&cfg_path),
        serde_json::json!({ "roaming": { "enabled": true }, "port": 1 })
    );
}

#[test]
fn r6823_set_roaming_non_object_top_level_rejected_untouched() {
    for raw in NON_OBJECT {
        let tmp = TempDir::new().unwrap();
        let home = plain_home(&tmp);
        let workspace = crate::common::workspace_path(&home);
        let cfg_path = nemesis_path::resolve_cluster_config_path_in_workspace(&workspace);
        std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        std::fs::write(&cfg_path, raw).unwrap();
        let res = set_roaming_config_enabled(&workspace, true);
        assert_rejected(res, &cfg_path, raw, &format!("roaming 开关 顶层 {raw}"));
    }
}

#[test]
fn r6823_set_roaming_non_object_section_rejected_untouched() {
    for (raw, label) in roaming_cases() {
        let tmp = TempDir::new().unwrap();
        let home = plain_home(&tmp);
        let workspace = crate::common::workspace_path(&home);
        let cfg_path = nemesis_path::resolve_cluster_config_path_in_workspace(&workspace);
        std::fs::create_dir_all(cfg_path.parent().unwrap()).unwrap();
        std::fs::write(&cfg_path, raw).unwrap();
        let res = set_roaming_config_enabled(&workspace, true);
        let ctx = format!("roaming 段为{label}");
        let msg = assert_rejected(res, &cfg_path, raw, &ctx);
        assert!(
            msg.contains("roaming 段不是 JSON 对象"),
            "{ctx}: 须点名 roaming 段"
        );
    }
}

#[test]
fn r6823_set_roaming_missing_file_creates_enabled_switch() {
    let tmp = TempDir::new().unwrap();
    let home = plain_home(&tmp);
    let workspace = crate::common::workspace_path(&home);
    let cfg_path = nemesis_path::resolve_cluster_config_path_in_workspace(&workspace);
    set_roaming_config_enabled(&workspace, false).unwrap();
    assert_eq!(
        parse(&cfg_path),
        serde_json::json!({ "roaming": { "enabled": false } }),
        "文件缺席照旧建文件（不要求先 init）"
    );
}
