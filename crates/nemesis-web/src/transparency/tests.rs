//! transparency.rs 测试 —— 配置 roundtrip / 公开端点三态（404 缺席 /
//! 404 关闭 / 200 开启投影）。

use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_state(ws: &str) -> Arc<AppState> {
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.to_string()),
        home: Some(ws.to_string()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(crate::events::EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(crate::session::SessionManager::with_default_timeout()),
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
    })
}

async fn call(
    state: Arc<AppState>,
) -> Result<serde_json::Value, (axum::http::StatusCode, serde_json::Value)> {
    match handle_api_transparency(axum::extract::State(state)).await {
        Ok(axum::Json(v)) => Ok(v),
        Err((status, axum::Json(v))) => Err((status, v)),
    }
}

#[tokio::test]
async fn missing_config_is_404() {
    let ws = tempfile::tempdir().unwrap();
    let state = make_state(ws.path().to_str().unwrap());
    let (status, body) = call(state).await.unwrap_err();
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
    assert_eq!(body["error"], serde_json::json!("not found"));
}

#[tokio::test]
async fn disabled_config_is_404() {
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().to_str().unwrap();
    save_config(
        root,
        &TransparencyConfig {
            enabled: false,
            service_name: "svc".to_string(),
            ..Default::default()
        },
    )
    .unwrap();
    let state = make_state(root);
    let (status, _) = call(state).await.unwrap_err();
    assert_eq!(
        status,
        axum::http::StatusCode::NOT_FOUND,
        "关闭态不暴露存在性"
    );
}

#[tokio::test]
async fn enabled_config_projects_disclosure_fields() {
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().to_str().unwrap();
    save_config(
        root,
        &TransparencyConfig {
            enabled: true,
            service_name: "示例 AI 服务".to_string(),
            operator: "示例主体".to_string(),
            contact: "support@example.invalid".to_string(),
            statement: "适用范围声明文本".to_string(),
            ai_disclosure: "生成式 AI 参与说明".to_string(),
            data_retention: "会话留存 7 天".to_string(),
            updated_at: "2026-12-06".to_string(),
        },
    )
    .unwrap();
    let state = make_state(root);
    let body = call(state).await.expect("开启态 200");
    assert_eq!(body["service_name"], serde_json::json!("示例 AI 服务"));
    assert_eq!(body["operator"], serde_json::json!("示例主体"));
    assert_eq!(
        body["contact"],
        serde_json::json!("support@example.invalid")
    );
    assert_eq!(body["statement"], serde_json::json!("适用范围声明文本"));
    assert_eq!(body["updated_at"], serde_json::json!("2026-12-06"));
}

#[test]
fn corrupt_config_falls_back_to_default() {
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().to_str().unwrap();
    let path = transparency_path(root);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{ not json").unwrap();
    let cfg = load_config(root);
    assert!(
        !cfg.enabled,
        "非法配置 fail-closed 回落缺省（enabled=false）"
    );
}

#[test]
fn save_load_roundtrip_preserves_fields() {
    let ws = tempfile::tempdir().unwrap();
    let root = ws.path().to_str().unwrap();
    let original = TransparencyConfig {
        enabled: true,
        service_name: "s".to_string(),
        operator: "o".to_string(),
        contact: "c".to_string(),
        statement: "st".to_string(),
        ai_disclosure: "a".to_string(),
        data_retention: "d".to_string(),
        updated_at: "u".to_string(),
    };
    save_config(root, &original).unwrap();
    let loaded = load_config(root);
    assert!(loaded.enabled, "roundtrip 后保持开启");
    assert_eq!(loaded.service_name, "s");
    assert_eq!(loaded.statement, "st");
    // 无 .tmp 残留（原子写收尾干净）。
    assert!(!transparency_path(root).with_extension("json.tmp").exists());
}
