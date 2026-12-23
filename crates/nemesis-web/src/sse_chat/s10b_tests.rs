//! (quality-hardening goal 冲刺, web): handle_chat_stream arms the
//! existing extra tests skip — explicit `model` passthrough to the provider
//! (vs. the empty-model default arm), and a backend stream that ends WITHOUT
//! finish_reason / [DONE] (handler still emits its own done event).

use crate::sse_chat::handle_chat_stream;
use nemesis_providers::failover::FailoverError;
use nemesis_providers::http_provider::{HttpProvider, HttpProviderConfig};
use std::collections::HashMap;
use std::sync::Arc;

fn make_state(
    provider: Option<Arc<dyn nemesis_providers::router::LLMProvider>>,
    estop: Option<Arc<nemesis_agent::estop::EstopState>>,
) -> Arc<crate::api_handlers::AppState> {
    use crate::api_handlers::AppState;
    use crate::events::EventHub;
    use crate::session::SessionManager;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Instant;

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
        streaming_provider: provider,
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
        chat_secret_store: Arc::new(nemesis_workflow::chat_secrets::ChatSecretStore::in_memory()),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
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
    })
}

fn provider_for(base_url: String) -> Arc<HttpProvider> {
    Arc::new(HttpProvider::new(HttpProviderConfig {
        stream_mode: String::new(),
        name: "s10b".to_string(),
        base_url,
        api_key: "k".to_string(),
        default_model: "default-m".to_string(),
        timeout_secs: 10,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    }))
}

async fn post_stream(state: Arc<crate::api_handlers::AppState>, body: serde_json::Value) -> String {
    let app = axum::Router::new()
        .route("/api/chat/stream", axum::routing::post(handle_chat_stream))
        .with_state(state);
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/chat/stream")
        .header("content-type", "application/json")
        .body(serde_json::to_string(&body).unwrap())
        .unwrap();
    let resp = tower::ServiceExt::oneshot(app, req).await.unwrap();
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

#[tokio::test]
async fn explicit_model_passes_through_to_provider() {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"A\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(serde_json::json!({
            "stream": true,
            "model": "explicit-model-x"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_string(sse))
        .expect(1)
        .mount(&server)
        .await;

    let body = post_stream(
        make_state(Some(provider_for(server.uri())), None),
        serde_json::json!({
            "messages": [{"role": "user", "content": "hi"}],
            "model": "explicit-model-x"
        }),
    )
    .await;
    assert!(body.contains("\"delta\":\"A\""), "{body}");
    assert!(body.contains("event: done"), "{body}");
}

#[tokio::test]
async fn unterminated_backend_stream_still_gets_done_event() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    // One delta chunk, NO finish_reason and NO [DONE] terminator — the HTTP
    // body just ends, so the provider channel closes without a stop chunk.
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"tail\"}}]}\n\n";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_string(sse))
        .expect(1)
        .mount(&server)
        .await;

    let body = post_stream(
        make_state(Some(provider_for(server.uri())), None),
        serde_json::json!({ "messages": [{"role": "user", "content": "hi"}] }),
    )
    .await;
    assert!(body.contains("\"delta\":\"tail\""), "{body}");
    assert!(
        body.contains("event: done") && body.contains("data: [DONE]"),
        "handler appends its own done marker: {body}"
    );
    assert!(!body.contains("event: error"), "{body}");
}

// error 帧 retained_partial -------------------------------

/// 受控流 mock：chat_stream 按脚本回放 chunk/Err 序列（直触发 SSE 代理的
/// Err 臂——wiremock 无法做「先发 delta 再断流」）。
struct ScriptedStream {
    script: Vec<Result<nemesis_providers::http_provider::StreamChunk, FailoverError>>,
}

#[async_trait::async_trait]
impl nemesis_providers::router::LLMProvider for ScriptedStream {
    async fn chat(
        &self,
        _messages: &[nemesis_providers::types::Message],
        _tools: &[nemesis_providers::types::ToolDefinition],
        _model: &str,
        _options: &nemesis_providers::types::ChatOptions,
    ) -> Result<nemesis_providers::types::LLMResponse, FailoverError> {
        Err(FailoverError::Unknown {
            provider: "scripted".to_string(),
            message: "chat not used in these tests".to_string(),
        })
    }

    fn chat_stream(
        &self,
        _messages: &[nemesis_providers::types::Message],
        _tools: &[nemesis_providers::types::ToolDefinition],
        _model: &str,
        _options: &nemesis_providers::types::ChatOptions,
    ) -> tokio::sync::mpsc::Receiver<
        Result<nemesis_providers::http_provider::StreamChunk, FailoverError>,
    > {
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        for item in &self.script {
            let _ = tx.try_send(item.clone());
        }
        rx
    }

    fn name(&self) -> &str {
        "scripted"
    }

    fn default_model(&self) -> &str {
        "scripted-m"
    }
}

fn delta_chunk(
    delta: &str,
) -> Result<nemesis_providers::http_provider::StreamChunk, FailoverError> {
    Ok(nemesis_providers::http_provider::StreamChunk {
        delta: delta.to_string(),
        ..Default::default()
    })
}

#[tokio::test]
async fn error_frame_carries_retained_partial_after_forwarded_deltas() {
    let state = make_state(
        Some(Arc::new(ScriptedStream {
            script: vec![
                delta_chunk("第一段"),
                delta_chunk("第二段"),
                Err(FailoverError::Unknown {
                    provider: "scripted".to_string(),
                    message: "mid-stream failure".to_string(),
                }),
            ],
        })),
        None,
    );
    let body = post_stream(
        state,
        serde_json::json!({"messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;

    assert!(body.contains("event: error"), "错误帧必须发出: {body}");
    assert!(
        body.contains("\"retained_partial\":\"第一段第二段\""),
        "error 帧携带已转发增量的累积: {body}"
    );
    assert!(body.contains("mid-stream failure"), "根因文案保留: {body}");
    // chunk 事件先于 error 事件（SSE 追加语义——已收 chunk 不被撤回）。
    let chunk_pos = body.find("event: chunk").expect("chunk event must exist");
    let err_pos = body.find("event: error").unwrap();
    assert!(chunk_pos < err_pos, "error 帧追加在 chunk 之后: {body}");
    // BUG-20261201-133：错误后仍发 done 终态（estop 臂同款契约——流必须
    // 以 [DONE] 收口，不挂客户端等终态/触发 OpenAI 惯例断流重试）。
    let done_pos = body
        .find("event: done")
        .unwrap_or_else(|| panic!("error 后必须有 done 终态事件: {body}"));
    assert!(err_pos < done_pos, "done 收口在 error 之后: {body}");
}

#[tokio::test]
async fn error_frame_without_accumulated_deltas_keeps_legacy_shape() {
    // 无累积（首消息即 Err）维持纯 {"error": …} 旧形态（兼容）。
    let state = make_state(
        Some(Arc::new(ScriptedStream {
            script: vec![Err(FailoverError::Unknown {
                provider: "scripted".to_string(),
                message: "immediate failure".to_string(),
            })],
        })),
        None,
    );
    let body = post_stream(
        state,
        serde_json::json!({"messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;

    assert!(body.contains("event: error"), "{body}");
    assert!(
        !body.contains("retained_partial"),
        "无累积不得出现 retained_partial 字段: {body}"
    );
    // BUG-20261201-133：首消息即 Err 也必须 done 收口（流终态契约）。
    assert!(
        body.contains("event: done"),
        "error 后必须 done 收口: {body}"
    );
}

#[tokio::test]
async fn error_frame_whitespace_only_deltas_treated_as_no_accumulation() {
    // 空白增量视同无累积（与 stream_util trim 判空口径一致）。
    let state = make_state(
        Some(Arc::new(ScriptedStream {
            script: vec![
                delta_chunk("  \n"),
                Err(FailoverError::Unknown {
                    provider: "scripted".to_string(),
                    message: "after whitespace".to_string(),
                }),
            ],
        })),
        None,
    );
    let body = post_stream(
        state,
        serde_json::json!({"messages": [{"role": "user", "content": "hi"}]}),
    )
    .await;

    assert!(body.contains("event: error"), "{body}");
    assert!(
        !body.contains("retained_partial"),
        "空白增量不触发 retained_partial: {body}"
    );
}

// BUG-20261128-016 红证：急停（estop）期间裸 LLM 代理 lane（/api/chat/stream）
// 必须冻结——openai_compat 同款纪律：急停时不让请求进 provider 烧 token。
#[tokio::test]
async fn estop_engaged_freezes_bare_stream_lane() {
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    estop.trigger();
    let state = make_state(None, Some(estop));
    let body = post_stream(
        state,
        serde_json::json!({ "messages": [{ "role": "user", "content": "hi" }] }),
    )
    .await;
    assert!(body.contains("急停"), "estop gate missing, body: {body}");
    assert!(
        body.contains("event: done"),
        "terminal done event missing, body: {body}"
    );
    assert!(
        !body.contains("No streaming provider"),
        "fell through to provider arm, body: {body}"
    );
}

// BUG-20261221-039：流式不被该 provider 支持 → 回落非流式合成 SSE -------

/// 无 `chat_stream` 覆写的 provider（codex/CLI 型 lane 同形态——走 trait
/// 缺省实现，首帧恒 Err "not implemented"）。`chat()` 回固定完整回复。
struct NoStreamOverride {
    chat_calls: std::sync::atomic::AtomicUsize,
}

#[async_trait::async_trait]
impl nemesis_providers::router::LLMProvider for NoStreamOverride {
    async fn chat(
        &self,
        _messages: &[nemesis_providers::types::Message],
        _tools: &[nemesis_providers::types::ToolDefinition],
        _model: &str,
        _options: &nemesis_providers::types::ChatOptions,
    ) -> Result<nemesis_providers::types::LLMResponse, FailoverError> {
        self.chat_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(nemesis_providers::types::LLMResponse {
            content: "完整回复".to_string(),
            tool_calls: vec![],
            finish_reason: "stop".to_string(),
            usage: Some(nemesis_providers::types::UsageInfo {
                prompt_tokens: 3,
                completion_tokens: 7,
                total_tokens: 10,
                ..Default::default()
            }),
            reasoning_content: None,
            extra: HashMap::new(),
            raw_request_body: None,
            raw_response_body: None,
        })
    }

    fn name(&self) -> &str {
        "no-stream-override"
    }

    fn default_model(&self) -> &str {
        "nso-m"
    }

    // 刻意不覆写 chat_stream —— trait 缺省首帧报 "not implemented"。
}

#[tokio::test]
async fn stream_unsupported_provider_falls_back_to_non_stream_sse() {
    let provider = Arc::new(NoStreamOverride {
        chat_calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let body = post_stream(
        make_state(Some(provider.clone()), None),
        serde_json::json!({ "messages": [{ "role": "user", "content": "hi" }] }),
    )
    .await;

    assert!(
        !body.contains("event: error"),
        "本地能力缺口不得伪装成上游错误: {body}"
    );
    assert!(
        !body.contains("not implemented"),
        "trait 缺省错误文案不得透传给客户端: {body}"
    );
    assert!(
        body.contains("\"delta\":\"完整回复\""),
        "非流式回复必须合成 chunk 帧: {body}"
    );
    assert!(
        body.contains("\"finish_reason\":\"stop\""),
        "finish_reason 必须随终帧透传: {body}"
    );
    assert!(
        body.contains("\"total_tokens\":10"),
        "usage 必须随终帧透传: {body}"
    );
    assert!(
        body.contains("event: done") && body.contains("data: [DONE]"),
        "流必须以 done/[DONE] 收口: {body}"
    );
    assert_eq!(
        provider
            .chat_calls
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "回落必须恰好走一次非流式 chat()"
    );
}

#[tokio::test]
async fn unsupported_error_after_forwarded_deltas_does_not_fallback() {
    // 极性红证：已转发任何字节后，即使错误文本含 "not implemented"
    // （子串判定可命中上游真实错误），也绝不回落——合成全量会与已收
    // chunk 重复。走普通 error 臂（retained_partial 形态）。
    let state = make_state(
        Some(Arc::new(ScriptedStream {
            script: vec![
                delta_chunk("前缀"),
                Err(FailoverError::Unknown {
                    provider: "scripted".to_string(),
                    message: "upstream said: not implemented today".to_string(),
                }),
            ],
        })),
        None,
    );
    let body = post_stream(
        state,
        serde_json::json!({ "messages": [{ "role": "user", "content": "hi" }] }),
    )
    .await;

    assert!(
        body.contains("event: error"),
        "已转发后必须走 error 臂: {body}"
    );
    assert!(
        body.contains("\"retained_partial\":\"前缀\""),
        "已转发增量进 retained_partial（不重复投递）: {body}"
    );
    assert!(
        body.matches("\"delta\":\"完整回复\"").count() == 0 && !body.contains("完整回复"),
        "已转发后绝不合成全量回复: {body}"
    );
}
