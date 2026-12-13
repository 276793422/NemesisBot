//! `coding.dev_env.*` WSAPI 六条命令单元与端到端读写测试。

use super::CodingHandler;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::{AuthMethod, SessionManager};
use crate::ws_router::{ModuleHandler, RequestContext};
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

/// 最小 AppState（coding.dev_env.* 只消费 workspace/home 槽——其余槽 bare None）。
fn make_ctx(ws: &std::path::Path) -> RequestContext {
    let ws_str = ws.to_string_lossy().into_owned();
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws_str),
        home: None,
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new(String::new())),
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
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: Arc::new(()),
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
        session_id: "dev-env-test".to_string(),
        chat_id: "dev-env-test".to_string(),
        workspace: Some(ws.to_string_lossy().into_owned()),
        home: Some(ws.to_string_lossy().into_owned()),
        state,
        auth_method: AuthMethod::default(),
    }
}

#[tokio::test]
async fn dev_env_wsapi_crud_and_inject_toggle() {
    let dir = tempfile::tempdir().unwrap();
    let fake_bin = dir.path().join("my_compiler.exe");
    std::fs::write(&fake_bin, b"stub").unwrap();
    let fake_path = fake_bin.to_string_lossy().into_owned();

    let h = CodingHandler;
    let ctx = make_ctx(dir.path());

    // 1. 初始 get（未扫描，默认 inject_enabled=true，rendered_preview=None）
    let v0 = h
        .handle_cmd("dev_env.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v0["inject_enabled"], true);
    assert!(v0["rendered_preview"].is_null());
    assert!(v0["total_count"].as_u64().unwrap() > 0);

    // 2. save_override 覆盖内置项 rust + 备注
    let v1 = h
        .handle_cmd(
            "dev_env.save_override",
            Some(json!({
                "id": "rust",
                "path": fake_path,
                "note": "指定自定义 rustc",
                "enabled": true
            })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v1["ready_count"], 1);
    let preview1 = v1["rendered_preview"].as_str().unwrap();
    assert!(preview1.contains("指定自定义 rustc"));

    // 未知内置 ID 拒绝
    assert!(
        h.handle_cmd(
            "dev_env.save_override",
            Some(json!({"id": "nonexistent_tool"})),
            &ctx,
        )
        .await
        .is_err()
    );

    // 3. upsert_custom 新增自定义工具
    let v2 = h
        .handle_cmd(
            "dev_env.upsert_custom",
            Some(json!({
                "id": "keil-mdk",
                "name": "Keil MDK",
                "category": "compilers",
                "path": fake_path,
                "version": "5.39",
                "note": "ARM 固件"
            })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v2["ready_count"], 2);
    assert!(
        v2["rendered_preview"]
            .as_str()
            .unwrap()
            .contains("Keil MDK")
    );

    // 冲突内置 ID 拒绝
    assert!(
        h.handle_cmd(
            "dev_env.upsert_custom",
            Some(json!({
                "id": "rust",
                "name": "Bad",
                "path": fake_path
            })),
            &ctx,
        )
        .await
        .is_err()
    );

    // 4. set_inject 关闭总开关 → rendered_preview 变 None
    let v3 = h
        .handle_cmd("dev_env.set_inject", Some(json!({"enabled": false})), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v3["inject_enabled"], false);
    assert!(v3["rendered_preview"].is_null());

    // 重新开启
    let v4 = h
        .handle_cmd("dev_env.set_inject", Some(json!({"enabled": true})), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v4["inject_enabled"], true);
    assert!(v4["rendered_preview"].is_string());

    // 5. delete_custom 删除自定义工具
    let v5 = h
        .handle_cmd(
            "dev_env.delete_custom",
            Some(json!({"id": "keil-mdk"})),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v5["ready_count"], 1);
    assert!(
        !v5["rendered_preview"]
            .as_str()
            .unwrap()
            .contains("Keil MDK")
    );

    // 6. clear_override 清除覆盖
    let v6 = h
        .handle_cmd(
            "dev_env.save_override",
            Some(json!({"id": "rust", "clear_override": true})),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(v6["ready_count"], 0);
}

#[tokio::test]
async fn dev_env_scan_preserves_valid_user_override() {
    let dir = tempfile::tempdir().unwrap();
    let custom_bin = dir.path().join("pinned_cmake.exe");
    std::fs::write(&custom_bin, b"stub").unwrap();
    let custom_path = custom_bin.to_string_lossy().into_owned();

    let h = CodingHandler;
    let ctx = make_ctx(dir.path());

    // 先写一个有效的用户覆盖路径
    h.handle_cmd(
        "dev_env.save_override",
        Some(json!({
            "id": "cmake",
            "path": custom_path,
            "note": "手动锁定的 CMake"
        })),
        &ctx,
    )
    .await
    .unwrap();

    // 全量扫描：应保留有效的用户覆盖，同时落盘 scanned_at
    let scanned = h
        .handle_cmd("dev_env.scan", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(
        scanned["scanned_at"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    let cmake = scanned["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == "cmake")
        .unwrap();
    assert_eq!(cmake["source"], "user");
    assert_eq!(cmake["path"], custom_path);
    assert_eq!(cmake["note"], "手动锁定的 CMake");
}
