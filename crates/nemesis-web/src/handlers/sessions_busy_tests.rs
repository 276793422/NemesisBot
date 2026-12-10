//! （2026-12-10 会话列表实时状态显示）sessions.status 批量忙/闲快照
//! handler 测试：缺参 bail 臂 / loop 缺席 = false 诚实缺省 /
//! loop 在场 busy=true 投影 / 非字符串 id 跳过。
//!
//! 项目会话路由臂不在此测——resolve_session_loop 的 projects 分支已有
//! projects_tests 覆盖，status 复用同一裁决点（单一真相源），不重复架桥。

use super::sessions::SessionsHandler;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use nemesis_agent::r#loop::{AgentLoop, LlmProvider, LlmResponse};
use nemesis_agent::types::AgentConfig;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

struct NoopProvider;

#[async_trait::async_trait]
impl LlmProvider for NoopProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<nemesis_agent::r#loop::LlmMessage>,
        _options: Option<nemesis_agent::ChatOptions>,
        _tools: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Ok(LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: "ok".to_string(),
            tool_calls: vec![],
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

fn make_state(al: Option<Arc<AgentLoop>>) -> Arc<AppState> {
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: None,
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
        agent_loop: Arc::new(parking_lot::RwLock::new(al)),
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
    })
}

fn make_ctx(al: Option<Arc<AgentLoop>>) -> RequestContext {
    RequestContext {
        session_id: "test-session".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: None,
        home: None,
        state: make_state(al),
        auth_method: crate::session::AuthMethod::default(),
    }
}

#[tokio::test]
async fn status_bails_on_missing_fields() {
    let ctx = make_ctx(None);
    let h = SessionsHandler;

    // data 整个缺。
    let err = h.handle_cmd("status", None, &ctx).await.unwrap_err();
    assert_eq!(err, "missing data");

    // 缺 session_ids。
    let err = h
        .handle_cmd("status", Some(serde_json::json!({})), &ctx)
        .await
        .unwrap_err();
    assert_eq!(err, "missing session_ids");

    // session_ids 非数组。
    let err = h
        .handle_cmd(
            "status",
            Some(serde_json::json!({ "session_ids": "s1" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert_eq!(err, "missing session_ids");
}

#[tokio::test]
async fn status_loop_absent_is_false() {
    // loop 缺席 = false 诚实缺省（无 loop 引擎即无在飞回合）。
    let ctx = make_ctx(None);
    let res = SessionsHandler
        .handle_cmd(
            "status",
            Some(serde_json::json!({ "session_ids": ["s1", "s2"] })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res["statuses"]["s1"], serde_json::json!(false));
    assert_eq!(res["statuses"]["s2"], serde_json::json!(false));

    // 非字符串 id 跳过（不进表、不炸）。
    let res = SessionsHandler
        .handle_cmd(
            "status",
            Some(serde_json::json!({ "session_ids": [1, null, "s3"] })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert!(res["statuses"].get("s3").is_some(), "字符串 id 正常入表");
    assert_eq!(
        res["statuses"].as_object().unwrap().len(),
        1,
        "非串 id 跳过"
    );
}

#[tokio::test]
async fn status_reports_busy_true_via_loop() {
    let al = Arc::new(AgentLoop::new(
        Box::new(NoopProvider),
        AgentConfig::default(),
    ));
    let ctx = make_ctx(Some(al.clone()));
    let h = SessionsHandler;

    // sid → session_key 的构造与 handler 内部一致（web 前缀 + sanitize）。
    let key = format!(
        "{}{}",
        nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX,
        nemesis_agent::session::SessionStore::sanitize_session_id("busyone")
    );
    assert!(al.try_acquire_session(&key), "预置 busy=true");

    let res = h
        .handle_cmd(
            "status",
            Some(serde_json::json!({ "session_ids": ["busyone", "idleone"] })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res["statuses"]["busyone"], serde_json::json!(true));
    assert_eq!(res["statuses"]["idleone"], serde_json::json!(false));

    // 释放后回 false（事件管增量、快照管基线的基线侧语义）。
    al.release_session(&key);
    let res = h
        .handle_cmd(
            "status",
            Some(serde_json::json!({ "session_ids": ["busyone"] })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(res["statuses"]["busyone"], serde_json::json!(false));
}
