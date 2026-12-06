//! #13 模型端点核查 WSAPI 面（W3 批二 2026-12-05）：endpoint.probe 静态
//! 探测效果面（真 loopback listener → 明文 info + 可达 pass；未配置
//! api_base 跳过诚实注记）+ endpoint.status 动态快照投影 + commands()
//! 清单 drift 锁。夹具镜像 baseline_tests（AppState 无 Default，字段逐
//! 个显式；home == workspace 同一 tempdir，config.json 预写）。

use crate::events::EventHub;
use crate::handlers::security::SecurityHandler;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_ctx(dir: &tempfile::TempDir, config_body: serde_json::Value) -> RequestContext {
    // 预写 config.json（make_ctx 不覆盖已有文件）——model_list 来自测试体。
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
        session_id: "s-endpoint".to_string(),
        chat_id: "chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

#[tokio::test]
async fn endpoint_probe_loopback_effect_surface() {
    // 真 loopback listener：GET 根 → HTTP 应答 = 可达（404 也不判语义）。
    // 应答线程与 probe 1.5s 超时赛跑：accept 即答即关。join 只在断言通过
    // 后执行——若 probe 侧异常（连接都没发起），断言先失败，detach 线程
    // 随进程退出回收，测试不挂死。
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        if let Ok((mut sock, _)) = listener.accept() {
            use std::io::{Read, Write};
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
            let _ = sock.flush();
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(
        &dir,
        serde_json::json!({
            "model_list": [
                {"model_name": "glm-test", "model": "glm-5", "api_base": format!("http://127.0.0.1:{port}/v1")},
                {"model_name": "unnamed-entry", "model": "m2", "api_base": ""}
            ]
        }),
    );

    let handler = SecurityHandler::new();
    let resp = handler
        .handle_cmd("endpoint.probe", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let eps = resp["endpoints"].as_array().unwrap();
    assert_eq!(
        eps.len(),
        2,
        "两 model_list 条目各成端点（不同 base 不合并）"
    );
    // 端点 1：明文回环 = info + 可达 = pass（HTTP 应答不看状态码语义）。
    assert_eq!(
        eps[0]["api_base"].as_str().unwrap(),
        format!("http://127.0.0.1:{port}/v1")
    );
    assert_eq!(eps[0]["aliases"][0], "glm-test");
    assert_eq!(eps[0]["tls"]["status"], "info", "http + 回环 = info");
    assert_eq!(eps[0]["reachability"]["status"], "pass", "HTTP 应答 = 可达");
    // 端点 2：空 base = 跳过探测诚实注记。
    assert_eq!(eps[1]["api_base"], "");
    assert_eq!(eps[1]["tls"]["status"], "info");
    assert!(
        eps[1]["tls"]["detail"]
            .as_str()
            .unwrap()
            .contains("跳过探测")
    );
    drop(ctx);
    server.join().ok();
}

#[tokio::test]
async fn endpoint_status_snapshot_projection() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir, serde_json::json!({}));
    let handler = SecurityHandler::new();
    let resp = handler
        .handle_cmd("endpoint.status", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    // 进程级静态：watching 恒真；models 数组形态在（测试进程无主通道
    // 调用，通常为空——只断言投影形态不锁内容）。
    assert_eq!(resp["watching"], true);
    assert!(resp["models"].is_array());
}

#[test]
fn commands_list_includes_endpoint_drift_lock() {
    let handler = SecurityHandler::new();
    let cmds = handler.commands();
    assert!(cmds.contains(&"endpoint.probe"), "endpoint.probe 进清单");
    assert!(cmds.contains(&"endpoint.status"), "endpoint.status 进清单");
}
