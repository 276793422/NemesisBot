//! [`driveby_gate`] 直驱单测（HeaderMap 构造，无服务器）：闸开/闸关/
//! 拒绝响应形态三臂。

use super::driveby_gate;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use axum::http::{HeaderMap, HeaderValue};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_state(auth_token: &str) -> AppState {
    AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: auth_token.to_string(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: None,
        home: None,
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
        cluster: None,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    }
}

fn headers_with(origin: Option<&str>, host: Option<&str>) -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Some(o) = origin {
        h.insert("origin", HeaderValue::from_str(o).unwrap());
    }
    if let Some(hh) = host {
        h.insert("host", HeaderValue::from_str(hh).unwrap());
    }
    h
}

#[test]
fn bootstrap_cross_origin_rejects_with_403() {
    let state = make_state("");
    let r = driveby_gate(
        &state,
        &headers_with(Some("http://evil.example"), Some("127.0.0.1:49000")),
    );
    let resp = r.expect_err("must reject");
    assert_eq!(resp.status(), axum::http::StatusCode::FORBIDDEN);
}

#[test]
fn bootstrap_same_origin_and_absent_pass() {
    let state = make_state("");
    assert!(
        driveby_gate(
            &state,
            &headers_with(Some("http://127.0.0.1:49000"), Some("127.0.0.1:49000"))
        )
        .is_ok()
    );
    assert!(driveby_gate(&state, &headers_with(None, Some("127.0.0.1:49000"))).is_ok());
    assert!(
        driveby_gate(
            &state,
            &headers_with(Some("http://localhost:49000"), Some("127.0.0.1:49000"))
        )
        .is_ok()
    );
}

#[test]
fn real_token_state_gate_off() {
    let state = make_state("real-secret");
    assert!(
        driveby_gate(
            &state,
            &headers_with(Some("http://evil.example"), Some("127.0.0.1:49000"))
        )
        .is_ok()
    );
}
