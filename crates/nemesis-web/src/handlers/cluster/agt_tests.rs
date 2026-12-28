//! cluster.rs AGT 覆盖率批次（2026-09-24）。
//!
//! 与 cluster_deep_tests（handlers 级、只能走公开面）互补：本文件声明在
//! cluster.rs 内部，可触达私有项（persist_peers_identity / truncate_str /
//! peers_path）。聚焦仍缺的确定性臂：
//! - 模块接口面（Default / module_name / commands 表无重复）
//! - truncate_str 截断点落在字符串中段（非末字符）的分支
//! - persist_peers_identity 无 peers.toml 时的全新 StaticConfig 臂 + 落盘
//! - tasks.submit 急停冻结门（EST-04）
//! - firewall.add_rules 非法端口拒绝（不触 netsh add）
//! - firewall.check 结构投影（netsh 只读查询，不断言 pass 值——宿主相关）
//! - config.save 在 config 目录被文件占位时的 create_dir 失败臂
//! - tasks.list 空任务 + 有 log_dir 的空聚合臂；duration 解析失败 Null 臂；
//!   tasks.detail 的 Completed / Failed / Cancelled 标签映射
//! - pair 对拒连地址快速失败（refused 即返，无 8s 探测窗口）
//!
//! 结构性豁免（见报告）：spawn_elevated / add_platform_firewall_rules（UAC +
//! 系统防火墙写操作）、nodes_ping 5s 超时臂（黑洞地址时序依赖）、
//! check_platform_firewall 的外部命令执行路径（netsh/ufw 宿主相关）——
//! 判定逻辑本身已抽纯函数（BUG-20261201-127），由 tests.rs
//! b127_fw_state_parser_language_fail_safe /
//! b127_ufw_ports_allowed_precise_match_no_anywhere_fallback 覆盖；
//! broadcast/loopback 错误臂（环境故障注入）、nodes.refresh tags 臂（真实
//! RPC 回包）。

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::ModuleHandler;
use nemesis_cluster::cluster::Cluster;
use nemesis_cluster::types::{ClusterConfig, ExtendedNodeInfo};
use nemesis_types::cluster::{NodeInfo, NodeRole, Task, TaskStatus};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn agt_make_ctx(
    dir: &tempfile::TempDir,
    cluster: Option<Arc<Cluster>>,
    log_dir: Option<String>,
    estop: Option<Arc<nemesis_agent::estop::EstopState>>,
) -> RequestContext {
    let ws = dir.path().to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.clone()),
        home: Some(ws.clone()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: None,
        memory_manager: None,
        forge: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: log_dir,
        workflow_engine: None,
        #[cfg(feature = "workflow")]
        chat_secret_store: Arc::new(nemesis_workflow::chat_secrets::ChatSecretStore::in_memory()),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: Arc::new(()),
        internal_cmd_tx: None,
        estop,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    });
    RequestContext {
        session_id: "agt".to_string(),
        chat_id: "agt".to_string(),
        workspace: Some(ws),
        home: None,
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

fn agt_cluster(dir: &tempfile::TempDir) -> Arc<Cluster> {
    Arc::new(Cluster::with_workspace(
        ClusterConfig::default(),
        dir.path().to_path_buf(),
    ))
}

/// 内存态 TaskManager 姊妹 fixture（任务面测试专用）——tasks.db 换装是
/// with_workspace（生产路径）专属；stub 编译态（nemesis-taskstore sqlite
/// feature 关，`-p nemesis-web` 单包测试即此形态）下 tasks.db 写入 no-op、
/// 查询恒空，任务面测试必须与持久化后端解耦（2026-11-18 裁剪门控暴露）。
fn agt_cluster_mem(dir: &tempfile::TempDir) -> Arc<Cluster> {
    let _ = dir;
    Arc::new(Cluster::new(ClusterConfig::default()))
}

fn agt_task(id: &str, status: TaskStatus, created: &str, completed: Option<&str>) -> Task {
    Task {
        id: id.to_string(),
        status,
        action: "peer_chat".to_string(),
        peer_id: "n1".to_string(),
        payload: serde_json::json!({}),
        result: None,
        original_channel: "dashboard".to_string(),
        original_chat_id: "c1".to_string(),
        created_at: created.to_string(),
        completed_at: completed.map(String::from),
    }
}

// 模块接口面 + 纯 helper

#[test]
fn agt_cluster_module_surface_and_command_table() {
    let h = ClusterHandler::default();
    assert_eq!(h.module_name(), "cluster");
    let cmds = h.commands();
    assert!(cmds.contains(&"runtime.status"));
    assert!(cmds.contains(&"firewall.check"));
    assert!(cmds.contains(&"persona_apply"));
    let mut sorted = cmds.to_vec();
    sorted.sort_unstable();
    let before = sorted.len();
    sorted.dedup();
    assert_eq!(sorted.len(), before, "duplicate command in table");
}

#[test]
fn agt_truncate_str_boundary_mid_string() {
    // 4 字节处有字符边界且 < len → 走"截断点在中段"分支（非末字符特例）
    let out = truncate_str("αααα", 5);
    assert_eq!(out, "αα...");
    // ASCII 长串：取前 max_len 个字符再加省略号
    assert_eq!(truncate_str("abcdefghij", 6), "abcdef...");
}

#[test]
fn agt_persist_peers_identity_fresh_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_string_lossy().to_string();
    let pkg = cluster_persona_gen::PersonaPackage {
        node_name: "pkg-node".to_string(),
        display_name: "包装节点".to_string(),
        emoji: "🤖".to_string(),
        role: "worker".to_string(),
        category: "development".to_string(),
        tags: vec!["rust".to_string(), "edge".to_string()],
        identity_md: "# ID".to_string(),
        soul_md: "# SOUL".to_string(),
        expertise_md: String::new(),
        coverage: None,
    };
    // 无 peers.toml → 全新 StaticConfig 臂
    ClusterHandler::persist_peers_identity(&ws, &pkg).expect("fresh persist must succeed");
    let cfg = nemesis_cluster::cluster_config::load_static_config(&peers_path(&ws))
        .expect("peers.toml must exist after persist");
    assert_eq!(cfg.node.name, "包装节点");
    assert_eq!(cfg.node.role, "worker");
    assert_eq!(cfg.node.category, "development");
    assert_eq!(cfg.node.tags, vec!["rust".to_string(), "edge".to_string()]);
}

// tasks.submit 急停冻结门

#[tokio::test]
async fn agt_tasks_submit_frozen_under_estop() {
    let dir = tempfile::tempdir().unwrap();
    let cluster = agt_cluster(&dir);
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    estop.trigger();
    let ctx = agt_make_ctx(&dir, Some(cluster), None, Some(estop));

    let err = ClusterHandler::new()
        .handle_cmd(
            "tasks.submit",
            Some(serde_json::json!({ "content": "hi" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("急停"), "err: {err}");
}

// firewall.add_rules 非法端口 / firewall.check 结构投影

#[tokio::test]
async fn agt_firewall_add_rules_rejects_invalid_ports_before_netsh() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_make_ctx(&dir, None, None, None);
    let h = ClusterHandler::new();

    for ports in [
        serde_json::json!({ "udp_port": 0 }),
        serde_json::json!({ "udp_port": 11949, "tcp_port": 0 }),
        // wrap 值：旧实现先 `as u16` 后 `== 0`——65537 回绕成 1、70000 回绕成
        // 4464，恰好绕闸直通 netsh 加错端口规则（回归锁）。
        serde_json::json!({ "udp_port": 65537 }),
        serde_json::json!({ "udp_port": 11949, "tcp_port": 70000 }),
        serde_json::json!({ "udp_port": 65536 }),
        // 在场但非 u64（负数/字符串）：拒绝而非静默回落默认端口。
        serde_json::json!({ "udp_port": -1 }),
        serde_json::json!({ "udp_port": "abc" }),
        serde_json::json!({ "udp_port": 11949, "tcp_port": 1.5 }),
    ] {
        let err = h
            .handle_cmd("firewall.add_rules", Some(ports), &ctx)
            .await
            .unwrap_err();
        assert!(err.contains("端口范围无效"), "err: {err}");
    }
}

#[tokio::test]
async fn agt_firewall_check_reports_structure_from_config_ports() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_dir = dir.path().join("config");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    std::fs::write(
        cfg_dir.join("config.cluster.json"),
        serde_json::json!({ "port": 12000, "rpc_port": 22000 }).to_string(),
    )
    .unwrap();
    let ctx = agt_make_ctx(&dir, None, None, None);
    let out = ClusterHandler::new()
        .handle_cmd("firewall.check", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["udp_port"], 12000);
    assert_eq!(out["tcp_port"], 22000);
    // platform 字段按编译目标如实报告（值平台相关；钉死 "windows" 在
    // Linux CI 实证假红），断言跟随 cfg! 而非硬编码。
    let expected_platform = if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "other"
    };
    assert_eq!(out["platform"], expected_platform);
    let tests = out["tests"].as_array().unwrap();
    let names: Vec<&str> = tests.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        vec![
            "udp_bind",
            "broadcast_flag",
            "broadcast_loopback",
            "tcp_bind",
            "firewall_status"
        ]
    );
    assert_eq!(out["all_pass"], tests.iter().all(|t| t["pass"] == true));

    // 无配置文件 → 默认端口回退
    let dir2 = tempfile::tempdir().unwrap();
    let ctx2 = agt_make_ctx(&dir2, None, None, None);
    let out2 = ClusterHandler::new()
        .handle_cmd("firewall.check", None, &ctx2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out2["udp_port"], 11949);
    assert_eq!(out2["tcp_port"], 21949);
}

// config.save：config 目录被文件占位 → create_dir 失败

#[tokio::test]
async fn agt_config_save_fails_when_config_dir_is_file() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config"), b"not a dir").unwrap();
    let ctx = agt_make_ctx(&dir, None, None, None);
    let err = ClusterHandler::new()
        .handle_cmd(
            "config.save",
            Some(serde_json::json!({ "enabled": true })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("failed to create config dir"), "err: {err}");
}

// BUG-20261228-095（BUG-20261120-027 族）：config.save 载荷非对象
// （数组/标量/布尔/null）→ loud 拒且存量 config.cluster.json 字节原样
// （原「防御臂保持旧整体替换语义」= 整档覆盖假成功）。

#[tokio::test]
async fn r6823_config_save_non_object_payload_rejected_and_file_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_make_ctx(&dir, None, None, None);
    let path = cluster_config_path(ctx.workspace.as_deref().unwrap());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let existing = r#"{"enabled": true, "port": 11949, "roaming": {"enabled": true}}"#;
    std::fs::write(&path, existing).unwrap();

    for payload in [
        serde_json::json!([]),
        serde_json::json!("str"),
        serde_json::json!(5),
        serde_json::json!(true),
        serde_json::json!(null),
    ] {
        let res = ClusterHandler::new()
            .handle_cmd("config.save", Some(payload.clone()), &ctx)
            .await;
        assert!(
            res.is_err(),
            "payload={payload}: non-object payload must be rejected, got {res:?}"
        );
        let err = res.unwrap_err();
        assert!(
            err.contains("must be a JSON object"),
            "payload={payload} err: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            existing,
            "payload={payload}: 拒绝后存量文件字节原样"
        );
    }
}

// tasks.list / tasks.detail：空聚合 / 终态标签 / duration Null

#[tokio::test]
async fn agt_tasks_list_empty_with_log_dir_takes_empty_summaries_arm() {
    let dir = tempfile::tempdir().unwrap();
    let log_dir = dir.path().join("cluster_logs");
    let ctx = agt_make_ctx(
        &dir,
        Some(agt_cluster(&dir)),
        Some(log_dir.to_string_lossy().to_string()),
        None,
    );
    let out = ClusterHandler::new()
        .handle_cmd("tasks.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 0);
    assert_eq!(out["tasks"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn agt_tasks_detail_terminal_labels_and_list_duration_null() {
    let dir = tempfile::tempdir().unwrap();
    let cluster = agt_cluster_mem(&dir);
    cluster.register_node(ExtendedNodeInfo {
        base: NodeInfo {
            id: "n1".to_string(),
            name: "alpha".to_string(),
            role: NodeRole::Worker,
            address: "10.0.0.1:12000".to_string(),
            category: "edge".to_string(),
            last_seen: String::new(),
        },
        status: nemesis_cluster::types::NodeStatus::Online,
        capabilities: Vec::new(),
        tags: Vec::new(),
        addresses: vec!["10.0.0.1:12000".to_string()],
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        runtime_backend: None,
        node_type: "agent".to_string(),
        build: String::new(),
        security_level: None,
    });
    let ctx = agt_make_ctx(&dir, Some(cluster.clone()), None, None);
    let h = ClusterHandler::new();

    // 终态三标签：completed / failed / failed(cancelled)
    cluster
        .task_manager()
        .submit(agt_task(
            "t-done",
            TaskStatus::Completed,
            &chrono::Local::now().to_rfc3339(),
            Some(&chrono::Local::now().to_rfc3339()),
        ))
        .unwrap();
    cluster
        .task_manager()
        .submit(agt_task(
            "t-fail",
            TaskStatus::Failed,
            &chrono::Local::now().to_rfc3339(),
            Some(&chrono::Local::now().to_rfc3339()),
        ))
        .unwrap();
    cluster
        .task_manager()
        .submit(agt_task(
            "t-cancel",
            TaskStatus::Cancelled,
            &chrono::Local::now().to_rfc3339(),
            Some(&chrono::Local::now().to_rfc3339()),
        ))
        .unwrap();

    for (id, label) in [
        ("t-done", "completed"),
        ("t-fail", "failed"),
        ("t-cancel", "failed"),
    ] {
        let out = h
            .handle_cmd(
                "tasks.detail",
                Some(serde_json::json!({ "task_id": id })),
                &ctx,
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out["status"], label, "task {id}");
    }

    // duration 解析失败（created_at 非法）→ Null
    cluster
        .task_manager()
        .submit(agt_task(
            "t-badts",
            TaskStatus::Completed,
            "not-a-timestamp",
            Some(&chrono::Local::now().to_rfc3339()),
        ))
        .unwrap();
    let out = h
        .handle_cmd("tasks.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let row = out["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "t-badts")
        .expect("t-badts must be listed");
    assert!(row["duration"].is_null(), "row: {row}");
}

// pair：拒连地址快速失败（probe → ECONNREFUSED 即 Err，不进 8s 超时窗）

#[tokio::test]
async fn agt_pair_rejects_refused_address() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_make_ctx(&dir, None, None, None);
    let started = Instant::now();
    let result = ClusterHandler::new()
        .handle_cmd(
            "pair",
            Some(serde_json::json!({ "address": "127.0.0.1:1" })),
            &ctx,
        )
        .await;
    assert!(result.is_err(), "refused address must fail pairing");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(8),
        "refused must fail fast, took {:?}",
        started.elapsed()
    );
}

// BUG-20261118 批次 C：nodes.cleanup_offline（批量清理 Offline 记录，
// 不拉黑/跳过本节点与静态 peers——语义细节由 nemesis-cluster 单测钉住，
// 这里钉 WSAPI 表面契约：命令在册 + 清理明细 + 无集群诚实报错）

fn agt_ext_node(
    id: &str,
    name: &str,
    status: nemesis_cluster::types::NodeStatus,
) -> ExtendedNodeInfo {
    ExtendedNodeInfo {
        base: NodeInfo {
            id: id.to_string(),
            name: name.to_string(),
            role: NodeRole::Worker,
            address: "10.0.0.1:9000".to_string(),
            category: "dev".to_string(),
            last_seen: chrono::Local::now().to_rfc3339(),
        },
        status,
        capabilities: vec![],
        tags: vec![],
        addresses: vec![],
        professions: vec![],
        tier: None,
        agents: vec![],
        runtime_backend: None,
        node_type: "agent".to_string(),
        build: String::new(),
        security_level: None,
    }
}

#[tokio::test]
async fn agt_cleanup_offline_removes_only_offline_and_reports() {
    let dir = tempfile::tempdir().unwrap();
    let cluster = agt_cluster(&dir);
    cluster.start();
    cluster.register_node(agt_ext_node(
        "dead-a",
        "a",
        nemesis_cluster::types::NodeStatus::Offline,
    ));
    cluster.register_node(agt_ext_node(
        "live-b",
        "b",
        nemesis_cluster::types::NodeStatus::Online,
    ));

    let ctx = agt_make_ctx(&dir, Some(cluster.clone()), None, None);
    let h = ClusterHandler::new();
    // 命令在册（表面契约）。
    assert!(h.commands().contains(&"nodes.cleanup_offline"));

    let out = h
        .handle_cmd("nodes.cleanup_offline", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["count"], serde_json::json!(1));
    assert_eq!(out["removed"], serde_json::json!(["dead-a"]));
    assert!(cluster.get_node_info("dead-a").is_none());
    assert!(cluster.get_node_info("live-b").is_some());
    // state.toml 已落盘（重启回读不复活）。
    assert!(dir.path().join("cluster").join("state.toml").exists());
    cluster.stop();
}

#[tokio::test]
async fn agt_cleanup_offline_without_cluster_is_honest_error() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = agt_make_ctx(&dir, None, None, None);
    let result = ClusterHandler::new()
        .handle_cmd("nodes.cleanup_offline", None, &ctx)
        .await;
    assert!(result.is_err(), "无集群实例必须诚实报错而非假成功");
}

// BUG-20261128-016 红证：persona_generate = 双次 LLM 调用（带工具环），
// 急停（estop）期间必须冻结（EST-04 tasks.submit 同款纪律）。
#[tokio::test]
async fn agt_persona_generate_frozen_under_estop() {
    let dir = tempfile::tempdir().unwrap();
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    estop.trigger();
    let ctx = agt_make_ctx(&dir, None, None, Some(estop));
    let err = ClusterHandler::new()
        .handle_cmd(
            "persona_generate",
            Some(serde_json::json!({ "kind": "jd", "text": "岗位描述" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("急停"), "err: {err}");
}

// BUG-20261201-126：config_set_master_enabled 的 cluster 子段存在但非对象
// （手改坏形状，JSON 解析合法绕过损坏拒绝闸）此前走 if-let 静默跳过 →
// updated:true 假成功、前端开关立即变而 config 未变、重启回跳零线索。
// 修复后 loud 拒绝（闭包 Err = update_raw_config 不落盘）。
// 注意 require_home 读 ctx.home 而 agt_make_ctx 置 None——测试显式覆盖。
#[test]
fn agt_master_enabled_refuses_non_object_cluster_section() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");
    std::fs::write(&cfg_path, r#"{"cluster": "oops"}"#).unwrap();

    let mut ctx = agt_make_ctx(&dir, None, None, None);
    ctx.home = Some(dir.path().to_string_lossy().to_string());
    let h = ClusterHandler::new();

    let err = h
        .config_set_master_enabled(&ctx, &serde_json::json!({ "enabled": true }))
        .expect_err("cluster 段标量必须 loud 拒");
    assert!(err.contains("cluster 段不是对象"), "err: {err}");
    // 写拒绝：文件逐字节不动。
    assert_eq!(
        std::fs::read_to_string(&cfg_path).unwrap(),
        r#"{"cluster": "oops"}"#
    );

    // 对照臂：合法对象形状照常写入生效。
    std::fs::write(&cfg_path, r#"{"cluster": {"enabled": false}}"#).unwrap();
    let out = h
        .config_set_master_enabled(&ctx, &serde_json::json!({ "enabled": true }))
        .unwrap()
        .unwrap();
    assert_eq!(out["updated"], serde_json::json!(true));
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v["cluster"]["enabled"], serde_json::json!(true));
}

// BUG-20261228-089：cluster 段为 null（typed save 对缺段工作区的落盘形态
// `"cluster": null`）被 126 的形状闸与标量一并拒绝——总开关对程序自写
// 配置失效；null 是空占位须升格（044 口径），开/关两向都不得被拒。
#[test]
fn agt_master_enabled_null_cluster_section_upgrades() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");
    std::fs::write(
        &cfg_path,
        r#"{"agents": {"max_turns": 3}, "cluster": null}"#,
    )
    .unwrap();

    let mut ctx = agt_make_ctx(&dir, None, None, None);
    ctx.home = Some(dir.path().to_string_lossy().to_string());
    let h = ClusterHandler::new();

    for enabled in [true, false] {
        let out = h
            .config_set_master_enabled(&ctx, &serde_json::json!({ "enabled": enabled }))
            .unwrap_or_else(|e| panic!("null 段被拒（enabled={enabled}）: {e}"))
            .unwrap();
        assert_eq!(out["updated"], serde_json::json!(true));
        assert_eq!(out["enabled"], serde_json::json!(enabled));
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(v["cluster"]["enabled"], serde_json::json!(enabled));
        assert_eq!(
            v["agents"]["max_turns"],
            serde_json::json!(3),
            "顶层 sibling 保留"
        );
    }
}

// BUG-20261228-089：真实生产者链（typed load+save 对缺段工作区落盘即
// `"cluster": null`）+ 文件体 `null`（同为空占位）——Dashboard 集群总开关
// 对两者都须升格落键，不得被顶层/段形状闸误拒。
#[test]
fn agt_master_enabled_typed_save_null_and_null_top_level_upgrade() {
    // (1) typed save 产物：Dashboard 开关写后 typed 读侧须看到已启用。
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");
    std::fs::write(&cfg_path, r#"{"agents": {"max_turns": 3}}"#).unwrap();
    let mut cfg = nemesis_config::load_config(&cfg_path).unwrap();
    assert!(cfg.cluster.is_none(), "前置：存量工作区无 cluster 段");
    nemesis_config::save_config(&cfg_path, &mut cfg).unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert!(
        raw.get("cluster").is_some_and(|c| c.is_null()),
        "前置：typed save 对缺段配置写出 cluster:null（实际: {}）",
        raw["cluster"]
    );
    let mut ctx = agt_make_ctx(&dir, None, None, None);
    ctx.home = Some(dir.path().to_string_lossy().to_string());
    let out = ClusterHandler::new()
        .config_set_master_enabled(&ctx, &serde_json::json!({ "enabled": true }))
        .unwrap_or_else(|e| panic!("程序自写配置后集群总开关失效: {e}"))
        .unwrap();
    assert_eq!(out["updated"], serde_json::json!(true));
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(raw["cluster"]["enabled"], serde_json::json!(true));
    assert!(
        nemesis_config::load_config(&cfg_path)
            .unwrap()
            .cluster
            .as_ref()
            .is_some_and(|c| c.enabled),
        "typed 读侧须看到 cluster.enabled=true"
    );

    // (2) 文件体 null：升格为只含本次写入的对象。
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("config.json");
    std::fs::write(&cfg_path, "null").unwrap();
    let mut ctx = agt_make_ctx(&dir, None, None, None);
    ctx.home = Some(dir.path().to_string_lossy().to_string());
    ClusterHandler::new()
        .config_set_master_enabled(&ctx, &serde_json::json!({ "enabled": true }))
        .unwrap_or_else(|e| panic!("文件体 null 被顶层形状闸误拒: {e}"))
        .unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(raw, serde_json::json!({ "cluster": { "enabled": true } }));
}
