//! Extra tests for `sse_chat::handle_chat_stream`.
//!
//! Type-layer coverage already lives in `sse_chat/tests.rs`. This module
//! focuses on request-type behavior — the handler itself uses an opaque
//! `async_stream::stream!` whose `Send` bound is enforced only at the axum
//! router boundary, not when invoked directly, so we verify the request
//! shapes and the handler entrypoint compile and run without panicking.

use crate::sse_chat::{ChatStreamRequest, MessageEntry};

// ChatStreamRequest construction / behavior

#[test]
fn request_with_temperature_zero() {
    let req = ChatStreamRequest {
        messages: vec![MessageEntry {
            role: "user".to_string(),
            content: "x".to_string(),
        }],
        model: String::new(),
        temperature: Some(0.0),
        max_tokens: None,
    };
    assert_eq!(req.temperature, Some(0.0));
}

#[test]
fn request_with_negative_max_tokens_passes_through() {
    // No validation in the request type itself — value is forwarded.
    let req = ChatStreamRequest {
        messages: vec![MessageEntry {
            role: "user".to_string(),
            content: "x".to_string(),
        }],
        model: "m".to_string(),
        temperature: None,
        max_tokens: Some(-1),
    };
    assert_eq!(req.max_tokens, Some(-1));
}

#[test]
fn request_empty_messages_allowed() {
    let req = ChatStreamRequest {
        messages: vec![],
        model: String::new(),
        temperature: None,
        max_tokens: None,
    };
    assert!(req.messages.is_empty());
}

#[test]
fn request_default_model_is_empty_string() {
    let req = ChatStreamRequest {
        messages: vec![MessageEntry {
            role: "user".to_string(),
            content: "x".to_string(),
        }],
        model: String::new(),
        temperature: None,
        max_tokens: None,
    };
    assert!(req.model.is_empty());
}

#[test]
fn request_with_explicit_model() {
    let req = ChatStreamRequest {
        messages: vec![MessageEntry {
            role: "user".to_string(),
            content: "x".to_string(),
        }],
        model: "custom-model".to_string(),
        temperature: None,
        max_tokens: None,
    };
    assert_eq!(req.model, "custom-model");
}

#[test]
fn request_multi_message_preserves_order() {
    let req = ChatStreamRequest {
        messages: vec![
            MessageEntry {
                role: "system".to_string(),
                content: "sys".to_string(),
            },
            MessageEntry {
                role: "user".to_string(),
                content: "u1".to_string(),
            },
            MessageEntry {
                role: "assistant".to_string(),
                content: "a1".to_string(),
            },
            MessageEntry {
                role: "user".to_string(),
                content: "u2".to_string(),
            },
        ],
        model: String::new(),
        temperature: None,
        max_tokens: None,
    };
    assert_eq!(req.messages.len(), 4);
    assert_eq!(req.messages[0].role, "system");
    assert_eq!(req.messages[3].content, "u2");
}

#[test]
fn request_full_options() {
    let req = ChatStreamRequest {
        messages: vec![MessageEntry {
            role: "user".to_string(),
            content: "hi".to_string(),
        }],
        model: "gpt-4o".to_string(),
        temperature: Some(0.7),
        max_tokens: Some(2048),
    };
    assert_eq!(req.model, "gpt-4o");
    assert_eq!(req.temperature, Some(0.7));
    assert_eq!(req.max_tokens, Some(2048));
}

// MessageEntry behavior

#[test]
fn message_entry_unicode_content() {
    let m = MessageEntry {
        role: "user".to_string(),
        content: "Hello 世界".to_string(),
    };
    assert!(m.content.contains("世"));
}

#[test]
fn message_entry_empty_content() {
    let m = MessageEntry {
        role: "user".to_string(),
        content: String::new(),
    };
    assert!(m.content.is_empty());
}

#[test]
fn message_entry_role_variants() {
    for role in &["user", "assistant", "system", "tool"] {
        let m = MessageEntry {
            role: role.to_string(),
            content: "x".to_string(),
        };
        assert_eq!(m.role, *role);
    }
}

#[test]
fn message_entry_debug_format() {
    let m = MessageEntry {
        role: "user".to_string(),
        content: "hi".to_string(),
    };
    let s = format!("{:?}", m);
    assert!(s.contains("user"));
    assert!(s.contains("hi"));
}

// JSON (de)serialization edge cases

#[test]
fn request_with_extra_unknown_field_ignored() {
    // serde_default behavior: extra fields are ignored by default.
    let json = r#"{
            "messages": [{"role": "user", "content": "x"}],
            "unknown_field": "ignored"
        }"#;
    let req: ChatStreamRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.messages.len(), 1);
}

#[test]
fn request_messages_with_whitespace_content() {
    let json = r#"{
            "messages": [{"role": "user", "content": "   "}]
        }"#;
    let req: ChatStreamRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.messages[0].content, "   ");
}

#[test]
fn request_temperature_very_high() {
    let json = r#"{
            "messages": [{"role": "user", "content": "x"}],
            "temperature": 2.0
        }"#;
    let req: ChatStreamRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.temperature, Some(2.0));
}

#[test]
fn request_max_tokens_one() {
    let json = r#"{
            "messages": [{"role": "user", "content": "x"}],
            "max_tokens": 1
        }"#;
    let req: ChatStreamRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.max_tokens, Some(1));
}

#[test]
fn request_null_temperature_treated_as_absent_fails() {
    // serde skips Option<T> when value is null only if explicitly opted in.
    // Here, null for temperature should yield None (serde default).
    let json = r#"{
            "messages": [{"role": "user", "content": "x"}],
            "temperature": null
        }"#;
    let req: ChatStreamRequest = serde_json::from_str(json).unwrap();
    assert_eq!(req.temperature, None);
}

#[test]
fn message_entry_with_empty_role() {
    let json = r#"{"role": "", "content": "x"}"#;
    let m: MessageEntry = serde_json::from_str(json).unwrap();
    assert_eq!(m.role, "");
}

// Handler 本体（覆盖率冲刺）：此前只有请求类型 serde
// 测试，`handle_chat_stream` 的流转换逻辑（chunk/done/error 三态 + 无
// provider 分支 + 无 [DONE] 兜底）零覆盖。router.oneshot 全进程内测，
// wiremock 扮演 OpenAI 风格 SSE 后端（nemesis-providers 同款模式）。

use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use axum::Router;
use nemesis_providers::http_provider::{HttpProvider, HttpProviderConfig};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;
use tower::ServiceExt;

/// 复刻 fork_route_tests 的最小 AppState（全 None，除 streaming_provider
/// 由各测试自行覆盖）。槽类型 = 协议感知 dyn（B 根修）。
fn make_state(
    streaming_provider: Option<Arc<dyn nemesis_providers::router::LLMProvider>>,
) -> Arc<AppState> {
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: "test-token".to_string(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(".".to_string()),
        home: Some(".".to_string()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider,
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
    })
}

fn provider_for(base_url: String) -> Arc<HttpProvider> {
    Arc::new(HttpProvider::new(HttpProviderConfig {
        stream_mode: String::new(),
        name: "test".to_string(),
        base_url,
        api_key: "test-key".to_string(),
        default_model: "gpt-4".to_string(),
        timeout_secs: 10,
        headers: HashMap::new(),
        proxy: None,
        preserve_prefix: false,
        extra_body: serde_json::Value::Null,
    }))
}

/// 把 body 收成完整字符串（SSE 流在 done/error 后终止；keep-alive 只在
/// 流空闲时打点，正常路径立即结束不会卡 to_bytes）。
async fn sse_body(resp: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

async fn post_stream(state: Arc<AppState>, body: serde_json::Value) -> String {
    let app = Router::new()
        .route(
            "/api/chat/stream",
            axum::routing::post(crate::sse_chat::handle_chat_stream),
        )
        .with_state(state);
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/chat/stream")
        .header("content-type", "application/json")
        .body(serde_json::to_string(&body).unwrap())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    sse_body(resp).await
}

#[tokio::test]
async fn handler_no_provider_emits_error_event() {
    let body = post_stream(
        make_state(None),
        serde_json::json!({
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;
    assert!(body.contains("event: error"), "{body}");
    assert!(body.contains("No streaming provider configured"), "{body}");
    // BUG-20261201-133：provider 缺失臂同样 done 收口（estop 臂同款流终态
    // 契约——此前裸 return 无 done，EOF-无-[DONE] 会被 OpenAI 惯例客户端
    // 当断流重试）。
    assert!(
        body.contains("event: done"),
        "error 后必须 done 收口: {body}"
    );
}

#[tokio::test]
async fn handler_streams_chunks_then_done_marker() {
    use wiremock::matchers::{body_partial_json, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    // 两块 delta，第二块带 finish_reason + usage，最后 [DONE] 终止符。
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n\
               data: {\"choices\":[{\"delta\":{\"content\":\"lo\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n\
               data: [DONE]\n\n";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_partial_json(serde_json::json!({
            "stream": true,
            // 空 model → provider 用 default_model 填充（handler 传 "" 的
            // 分支 + provider 侧回退一次钉死）。
            "model": "gpt-4"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_string(sse))
        .expect(1)
        .mount(&server)
        .await;

    let body = post_stream(
        make_state(Some(provider_for(server.uri()))),
        serde_json::json!({
            "messages": [{"role": "user", "content": "hi"}],
            "temperature": 0.1,
            "max_tokens": 32
        }),
    )
    .await;

    // chunk 事件带增量文本（两条）。
    assert!(body.contains("event: chunk"), "{body}");
    assert!(body.contains("\"delta\":\"Hel\""), "{body}");
    assert!(body.contains("\"delta\":\"lo\""), "{body}");
    // 终块带 finish_reason + usage 映射。
    assert!(body.contains("\"finish_reason\":\"stop\""), "{body}");
    assert!(body.contains("\"total_tokens\":5"), "{body}");
    // 收尾 done 事件 + [DONE] 标记（handler 侧，非后端透传）。
    assert!(body.contains("event: done"), "{body}");
    assert!(body.contains("data: [DONE]"), "{body}");
    // 中途不应出现 error 事件。
    assert!(!body.contains("event: error"), "{body}");
}

#[tokio::test]
async fn handler_provider_http_error_emits_error_event() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(500).set_body_string("{\"error\":\"boom\"}"))
        .expect(1)
        .mount(&server)
        .await;

    let body = post_stream(
        make_state(Some(provider_for(server.uri()))),
        serde_json::json!({
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;

    assert!(body.contains("event: error"), "{body}");
    assert!(body.contains("\"error\""), "{body}");
    // 错误后必须终止，不能再吐 chunk（done 收口保留——BUG-20261201-133
    // 流终态契约：error + done 双事件收尾，与 estop 臂同款）。
    assert!(!body.contains("event: chunk"), "{body}");
    assert!(
        body.contains("event: done"),
        "error 后必须 done 收口: {body}"
    );
}

#[tokio::test]
async fn handler_stream_end_without_done_still_emits_done() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    // 后端只给一块 delta（无 finish_reason、无 [DONE]）就关流——handler 的
    // 兜底分支必须补发 done，否则前端流悬挂。
    let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n";
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_string(sse))
        .expect(1)
        .mount(&server)
        .await;

    let body = post_stream(
        make_state(Some(provider_for(server.uri()))),
        serde_json::json!({
            "messages": [{"role": "user", "content": "hi"}]
        }),
    )
    .await;

    assert!(body.contains("\"delta\":\"partial\""), "{body}");
    assert!(body.contains("event: done"), "{body}");
    assert!(body.contains("data: [DONE]"), "{body}");
}

// ---------------------------------------------------------------------------
// BUG-20261208-051：OpenAI include_usage 形态（usage 在终态 finish 之后的
// choices 空专用 chunk，finish 帧自身 usage 为 null）下终帧事件必须携带
// 尾帧 usage 并落账；上游终帧后挂死时有界收口
// ---------------------------------------------------------------------------

/// 带账本的 state（落账断言用；make_state 的 data_store=None 就地重建）。
fn ledger_state(
    streaming_provider: Option<Arc<dyn nemesis_providers::router::LLMProvider>>,
    ds: Arc<nemesis_data::DataStore>,
) -> Arc<AppState> {
    let mut inner = match Arc::try_unwrap(make_state(streaming_provider)) {
        Ok(v) => v,
        Err(_) => panic!("test state must have no other owners"),
    };
    inner.data_store = Some(ds);
    Arc::new(inner)
}

fn open_store() -> (tempfile::TempDir, Arc<nemesis_data::DataStore>) {
    let dir = tempfile::tempdir().unwrap();
    let ds = nemesis_data::DataStore::open(&dir.path().join("usage.db")).expect("open store");
    (dir, Arc::new(ds))
}

fn proxy_logs(ds: &nemesis_data::DataStore, session_substr: &str) -> Vec<nemesis_data::RequestLog> {
    let filter = nemesis_data::LogFilter {
        session_key: Some(session_substr.to_string()),
        ..Default::default()
    };
    let (rows, _) = ds
        .query_logs(0, chrono::Local::now().timestamp() + 60, 1, 100, &filter)
        .expect("query logs");
    rows
}

/// OpenAI include_usage 形态上游（nemesis-providers 既有夹具同款形态：
/// finish 帧 usage 为 null，usage 在其后 choices 空的专用 chunk，[DONE] 收尾）。
const OPENAI_INCLUDE_USAGE_SSE: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"},\"finish_reason\":null}],\"usage\":null}\n\n\
     data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":null}\n\n\
     data: {\"choices\":[],\"usage\":{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18}}\n\n\
     data: [DONE]\n\n";

#[tokio::test]
async fn usage_tail_frame_merges_into_terminal_event_and_ledger() {
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    // body 闸：provider 必须请求 include_usage（否则上游不会出尾帧形态）。
    Mock::given(method("POST"))
        .and(path("/chat/completions"))
        .and(body_string_contains("include_usage"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Content-Type", "text/event-stream")
                .set_body_string(OPENAI_INCLUDE_USAGE_SSE),
        )
        .expect(1)
        .mount(&server)
        .await;
    let (_dir, ds) = open_store();
    let state = ledger_state(Some(provider_for(server.uri())), ds.clone());

    let body = post_stream(
        state,
        serde_json::json!({ "messages": [{"role": "user", "content": "hi"}] }),
    )
    .await;

    let chunks: Vec<serde_json::Value> = body
        .lines()
        .filter_map(|l| l.strip_prefix("data: "))
        .filter(|d| *d != "[DONE]")
        .map(|d| serde_json::from_str(d).unwrap())
        .collect();
    assert_eq!(
        chunks.len(),
        2,
        "恰两条 chunk 事件（尾帧并入终帧不另发）: {body}"
    );
    assert_eq!(chunks[0]["delta"], "Hi");
    assert_eq!(chunks[1]["finish_reason"], "stop");
    assert_eq!(
        chunks[1]["usage"]["prompt_tokens"], 11,
        "终帧必须携带尾帧 usage: {body}"
    );
    assert_eq!(chunks[1]["usage"]["completion_tokens"], 7);
    assert_eq!(chunks[1]["usage"]["total_tokens"], 18);
    assert!(body.contains("event: done"), "{body}");
    assert!(body.contains("data: [DONE]"), "{body}");
    assert!(!body.contains("event: error"), "{body}");

    let rows = proxy_logs(&ds, "proxy:chat-stream:");
    assert_eq!(rows.len(), 1, "恰一笔账");
    assert_eq!(rows[0].status_code, 200);
    assert_eq!(rows[0].input_tokens, 11, "尾帧 usage 必须落账");
    assert_eq!(rows[0].output_tokens, 7);
}

use nemesis_providers::failover::FailoverError as SlotError;
use nemesis_providers::http_provider::StreamChunk;
use nemesis_providers::router::LLMProvider as SlotProvider;
use nemesis_providers::types::{
    ChatOptions as SlotChatOptions, LLMResponse as SlotLlmResponse, Message as SlotMessage,
    ToolDefinition as SlotToolDefinition,
};

/// 脚本回放 provider（BUG-20261208-051 宽限窗/停机路径夹具）：脚本发完后
/// `hold` = 保持流不关（复刻终帧后挂死的上游）。
struct ScriptedStreamProvider {
    script: Vec<(std::time::Duration, Result<StreamChunk, SlotError>)>,
    hold: bool,
}

#[async_trait::async_trait]
impl SlotProvider for ScriptedStreamProvider {
    async fn chat(
        &self,
        _messages: &[SlotMessage],
        _tools: &[SlotToolDefinition],
        _model: &str,
        _options: &SlotChatOptions,
    ) -> Result<SlotLlmResponse, SlotError> {
        Err(SlotError::Format {
            provider: "scripted-stream".to_string(),
            message: "chat not scripted".to_string(),
        })
    }

    fn chat_stream(
        &self,
        _messages: &[SlotMessage],
        _tools: &[SlotToolDefinition],
        _model: &str,
        _options: &SlotChatOptions,
    ) -> tokio::sync::mpsc::Receiver<Result<StreamChunk, SlotError>> {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let script = self.script.clone();
        let hold = self.hold;
        tokio::spawn(async move {
            for (delay, item) in script {
                tokio::time::sleep(delay).await;
                if tx.send(item).await.is_err() {
                    return;
                }
            }
            if hold {
                std::future::pending::<()>().await;
            }
        });
        rx
    }

    fn name(&self) -> &str {
        "scripted-stream"
    }

    fn default_model(&self) -> &str {
        "test-model"
    }
}

fn bare_finish_chunk() -> Result<StreamChunk, SlotError> {
    // usage 为空的 finish 帧（OpenAI include_usage 形态）。
    Ok(StreamChunk {
        finish_reason: Some("stop".to_string()),
        ..Default::default()
    })
}

#[tokio::test]
async fn post_terminal_upstream_error_stays_noise() {
    // 终帧后的上游传输错误 = 噪音（BUG-20261120-003 终态唯一性）：宽限
    // 等待期间收到错误不得改写为 error 事件，照常 done 收口。
    let (_dir, ds) = open_store();
    let provider = Arc::new(ScriptedStreamProvider {
        script: vec![
            (std::time::Duration::ZERO, bare_finish_chunk()),
            (
                std::time::Duration::from_millis(50),
                Err(SlotError::Unknown {
                    provider: "p".to_string(),
                    message: "connect error: connection reset".to_string(),
                }),
            ),
        ],
        hold: false,
    });
    let state = ledger_state(Some(provider), ds.clone());

    let body = post_stream(
        state,
        serde_json::json!({ "messages": [{"role": "user", "content": "hi"}] }),
    )
    .await;

    assert!(body.contains("\"finish_reason\":\"stop\""), "{body}");
    assert!(!body.contains("event: error"), "终态后错误是噪音: {body}");
    assert!(
        body.contains("event: done") && body.contains("data: [DONE]"),
        "{body}"
    );
    let rows = proxy_logs(&ds, "proxy:chat-stream:");
    assert_eq!(rows.len(), 1, "恰一笔账");
    assert_eq!(rows[0].status_code, 200);
}

#[tokio::test(start_paused = true)]
async fn hanging_upstream_after_finish_is_bounded_by_grace() {
    // 终帧后上游挂死（不发尾帧也不关流）：流必须在一个宽限窗内收口；
    // 上游没给 usage → 记 0 不造数。
    let (_dir, ds) = open_store();
    let provider = Arc::new(ScriptedStreamProvider {
        script: vec![(std::time::Duration::ZERO, bare_finish_chunk())],
        hold: true,
    });
    let state = ledger_state(Some(provider), ds.clone());

    let started = tokio::time::Instant::now();
    let body = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        post_stream(
            state,
            serde_json::json!({ "messages": [{"role": "user", "content": "hi"}] }),
        ),
    )
    .await
    .expect("挂死上游必须在宽限窗内收口");
    assert!(body.contains("\"finish_reason\":\"stop\""), "{body}");
    assert!(
        body.contains("event: done") && body.contains("data: [DONE]"),
        "{body}"
    );
    assert!(!body.contains("event: error"), "{body}");
    let elapsed = started.elapsed();
    let grace = crate::proxy_usage::USAGE_TAIL_GRACE;
    assert!(elapsed >= grace, "宽限窗内照等尾帧：{elapsed:?}");
    assert!(
        elapsed < grace + std::time::Duration::from_secs(1),
        "不得超宽限窗：{elapsed:?}"
    );

    let rows = proxy_logs(&ds, "proxy:chat-stream:");
    assert_eq!(rows.len(), 1, "恰一笔账");
    assert_eq!(rows[0].status_code, 200);
    assert_eq!(
        (rows[0].input_tokens, rows[0].output_tokens),
        (0, 0),
        "上游没给 usage 不造数"
    );
}

#[tokio::test(start_paused = true)]
async fn shutdown_during_usage_tail_wait_takes_shutdown_arm() {
    // 宽限窗内停机：走既有停机臂（error + done）——上游终帧不再投递，不落账。
    let (_dir, ds) = open_store();
    let provider = Arc::new(ScriptedStreamProvider {
        script: vec![(std::time::Duration::ZERO, bare_finish_chunk())],
        hold: true,
    });
    let state = ledger_state(Some(provider), ds.clone());
    let token = state.event_hub.shutdown_token();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        token.cancel();
    });

    let started = tokio::time::Instant::now();
    let body = tokio::time::timeout(
        std::time::Duration::from_secs(120),
        post_stream(
            state,
            serde_json::json!({ "messages": [{"role": "user", "content": "hi"}] }),
        ),
    )
    .await
    .expect("停机必须即时收口");
    assert!(body.contains("server shutting down"), "{body}");
    assert!(
        !body.contains("\"finish_reason\""),
        "停机臂不投递上游终帧: {body}"
    );
    assert!(
        body.contains("event: done") && body.contains("data: [DONE]"),
        "{body}"
    );
    assert!(
        started.elapsed() < crate::proxy_usage::USAGE_TAIL_GRACE,
        "停机即收口，不等宽限窗：{:?}",
        started.elapsed()
    );
    assert!(
        proxy_logs(&ds, "proxy:chat-stream:").is_empty(),
        "停机不落账"
    );
}
