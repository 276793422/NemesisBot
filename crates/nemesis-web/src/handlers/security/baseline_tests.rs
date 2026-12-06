//! #12 环境基线核查 WSAPI 面（W3 批二 2026-12-05）：baseline.run 手动
//! 触发真跑（spawn_blocking 链路 + 报告落盘 + 端口面效果断言）+
//! baseline.get 读回 / 缺席诚实 present:false + commands() 清单 drift 锁。
//! 夹具镜像 level_tests（AppState 无 Default，字段逐个显式；home ==
//! workspace 同一 tempdir——read_raw_config 读 home/config.json，报告落
//! workspace/logs/security_baseline/）。

use crate::events::EventHub;
use crate::handlers::security::SecurityHandler;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_ctx(dir: &tempfile::TempDir, config_body: serde_json::Value) -> RequestContext {
    // 预写 config.json（make_ctx 不覆盖已有文件）——端口声明来自测试体。
    let cfg_path = dir.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&config_body).unwrap(),
    )
    .unwrap();
    let ws = dir.path().to_string_lossy().to_string();
    let state = std::sync::Arc::new(crate::api_handlers::AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: std::sync::Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.clone()),
        home: Some(ws.clone()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: std::sync::Arc::new(parking_lot::Mutex::new(String::new())),
        model_base: std::sync::Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: std::sync::Arc::new(AtomicBool::new(false)),
        event_hub: std::sync::Arc::new(EventHub::new()),
        running: std::sync::Arc::new(AtomicBool::new(true)),
        session_manager: std::sync::Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: None,
        memory_manager: None,
        forge: None,
        agent_loop: std::sync::Arc::new(parking_lot::RwLock::new(None)),
        cluster: None,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        #[cfg(feature = "workflow")]
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: std::sync::Arc::new(
            crate::handlers::workflow::WebhookRateLimiter::new(),
        ),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: std::sync::Arc::new(()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    });
    RequestContext {
        session_id: "s-baseline".to_string(),
        chat_id: "chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

#[tokio::test]
async fn baseline_run_effect_and_get_readback() {
    let dir = tempfile::tempdir().unwrap();
    // 真监听端口（web → Pass）+ 恒关闭声明端口（cluster :1 → Warn）。
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let open_port = listener.local_addr().unwrap().port();
    let ctx = make_ctx(
        &dir,
        serde_json::json!({
            "channels": {"web": {"enabled": true, "port": open_port}},
            "cluster": {"enabled": true, "port": 1}
        }),
    );
    let handler = SecurityHandler::new();

    let resp = handler
        .handle_cmd("baseline.run", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    // 手动轮：trigger=manual + 五族全在 + 端口效果面。
    assert_eq!(resp["report"]["trigger"], "manual");
    let ids: Vec<&str> = resp["report"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    for expect in [
        "os.version",
        "acl.config_json",
        "port.web",
        "port.cluster",
        "deps.git",
        "sandbox.engine",
    ] {
        assert!(ids.contains(&expect), "缺检查项 {expect}（items={ids:?}）");
    }
    let items = resp["report"]["items"].as_array().unwrap();
    let web = items.iter().find(|i| i["id"] == "port.web").unwrap();
    assert_eq!(web["status"], "pass", "真监听端口 = pass");
    let cluster = items.iter().find(|i| i["id"] == "port.cluster").unwrap();
    assert_eq!(cluster["status"], "warn", "声明端口未监听 = warn");

    // 报告落盘 + get 读回（文件名倒序最新）。
    let report_dir = dir.path().join("logs").join("security_baseline");
    assert!(report_dir.is_dir(), "报告目录已建");
    let resp2 = handler
        .handle_cmd("baseline.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resp2["present"], true);
    assert_eq!(resp2["report"]["trigger"], "manual");
    assert!(resp2["path"].as_str().is_some_and(|s| !s.is_empty()));
    // run 响应的 report_path 与 get 一致（同一最新报告）。
    assert_eq!(resp["report_path"], resp2["path"]);
}

#[tokio::test]
async fn baseline_get_absent_is_honest_false() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir, serde_json::json!({}));
    let handler = SecurityHandler::new();
    let resp = handler
        .handle_cmd("baseline.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resp["present"], false,
        "从未跑过 = present:false 不猜默认值"
    );
}

#[test]
fn commands_list_includes_baseline_drift_lock() {
    let handler = SecurityHandler::new();
    let cmds = handler.commands();
    assert!(cmds.contains(&"baseline.run"), "baseline.run 进清单");
    assert!(cmds.contains(&"baseline.get"), "baseline.get 进清单");
}
