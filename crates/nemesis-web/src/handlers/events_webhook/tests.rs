use super::*;
use std::sync::{Arc, Mutex};

/// 组装一个带 webhook 规则的真泵（rules 文件 + EventWatchManager + 收集
/// 注入器），返回 (TempDir, submitter, 收集到的注入内容, JoinHandle)。
/// TempDir 返还给调用方持有——提前 drop 会在泵装载规则前删掉 rules 文件。
async fn pump_with_rule(
    token: &str,
    merge_window_secs: u64,
    cooldown_secs: u64,
) -> (
    tempfile::TempDir,
    nemesis_events::WebhookSubmitter,
    Arc<Mutex<Vec<String>>>,
    tokio::task::JoinHandle<()>,
) {
    let dir = tempfile::tempdir().unwrap();
    let rules_path = dir.path().join("events.json");
    let rule = nemesis_events::EventRule {
        id: "wh1".to_string(),
        watch: nemesis_events::WatchSpec {
            kind: "webhook".to_string(),
            token: Some(token.to_string()),
            ..Default::default()
        },
        deliver: nemesis_events::DeliverSpec {
            session_key: "agent:main:session:t".to_string(),
            prompt: "外部推送：{payload}".to_string(),
            cooldown_secs: Some(cooldown_secs),
            merge_window_secs: Some(merge_window_secs),
            max_per_hour: None,
            enabled: None,
        },
    };
    nemesis_events::save_rules(&rules_path, &[rule]).unwrap();
    let contents = Arc::new(Mutex::new(Vec::new()));
    let sink = contents.clone();
    let injector: nemesis_events::InjectorFn = Arc::new(move |_s: &str, c: &str| -> bool {
        sink.lock().unwrap().push(c.to_string());
        true
    });
    let mgr = nemesis_events::EventWatchManager::new(rules_path, injector, Arc::new(|| false));
    let submitter = mgr.webhook_handle();
    let handle = mgr.start();
    (dir, submitter, contents, handle)
}

async fn wait_for(contents: &Mutex<Vec<String>>, needle: &str) -> bool {
    for _ in 0..40 {
        if contents.lock().unwrap().iter().any(|c| c.contains(needle)) {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
async fn matched_token_returns_200_and_delivers_payload() {
    let (_dir, submitter, contents, handle) = pump_with_rule("s3cret", 0, 0).await;
    let resp = respond(
        Some(&submitter),
        "s3cret",
        axum::body::Bytes::from("deploy finished"),
    )
    .await;
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    assert!(
        wait_for(&contents, "deploy finished").await,
        "载荷必须经泵投递到注入器"
    );
    let logged = contents.lock().unwrap()[0].clone();
    assert!(logged.starts_with("[事件:wh1] "), "投递带规则徽标");
    handle.abort();
}

#[tokio::test]
async fn wrong_token_is_honest_404() {
    let (_dir, submitter, contents, handle) = pump_with_rule("right", 0, 0).await;
    let resp = respond(
        Some(&submitter),
        "wrong-token",
        axum::body::Bytes::from("x"),
    )
    .await;
    assert_eq!(resp.status(), axum::http::StatusCode::NOT_FOUND);
    // 404 不投递
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(contents.lock().unwrap().is_empty());
    handle.abort();
}

#[tokio::test]
async fn oversize_body_is_413_without_queueing() {
    let (_dir, submitter, contents, handle) = pump_with_rule("tk", 0, 0).await;
    let big = vec![b'x'; 8 * 1024 + 1];
    let resp = respond(Some(&submitter), "tk", axum::body::Bytes::from(big)).await;
    assert_eq!(resp.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    assert!(contents.lock().unwrap().is_empty(), "超限载荷不入队");
    handle.abort();
}

#[tokio::test]
async fn unwired_submitter_is_honest_503() {
    let resp = respond(None, "any", axum::body::Bytes::from("x")).await;
    assert_eq!(resp.status(), axum::http::StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn payload_whitespace_trimmed_and_merge_window_folds_burst() {
    let (_dir, submitter, contents, handle) = pump_with_rule("tk", 1, 0).await;
    // 两次推送（带首尾空白）在同一静默窗内折叠为一次投递。
    let r1 = respond(
        Some(&submitter),
        "tk",
        axum::body::Bytes::from("  event one\n"),
    )
    .await;
    let r2 = respond(
        Some(&submitter),
        "tk",
        axum::body::Bytes::from("event two  "),
    )
    .await;
    assert_eq!(r1.status(), axum::http::StatusCode::OK);
    assert_eq!(r2.status(), axum::http::StatusCode::OK);
    assert!(wait_for(&contents, "event two").await, "合并投递必含载荷");
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    let logged = contents.lock().unwrap();
    assert_eq!(
        logged.len(),
        1,
        "同静默窗两次推送折叠为一次投递（count=2 注记）"
    );
    assert!(logged[0].contains("event one"), "两载荷合并列明");
    handle.abort();
}

// ---------------------------------------------------------------------------
// BUG-20261212-091：公开面加固（路由层 body 帽 + per-IP 限流）回归锁。
// ---------------------------------------------------------------------------

use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use axum::extract::connect_info::ConnectInfo;
use axum::http::StatusCode;
use http_body_util::BodyExt;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tower::ServiceExt;

/// 最小 AppState 字面量（board_asset/tests.rs 同款全字段形态；本模块只用
/// `webhook_rate_limiter`，其余字段占位）。
fn test_state() -> Arc<AppState> {
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: None,
        home: None,
        version: "test".to_string(),
        start_time: std::time::Instant::now(),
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
        chat_secret_store: Arc::new(nemesis_workflow::chat_secrets::ChatSecretStore::in_memory()),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: Arc::new(()),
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

fn loopback(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}

/// 生产路由（`production_route`）带路由层 body 帽：64KB 载荷流式产出，每
/// 4KB 块产出计数 = 被上游真实读取的字节。旧形态（无路由层帽）axum 缺省
/// 2MB 全量缓冲——64KB 全读后才在 handler 体内 413。
#[tokio::test]
async fn route_level_body_cap_stops_reading_at_limit() {
    let router = production_route().with_state(test_state());
    let pulled = Arc::new(AtomicUsize::new(0));
    let p2 = pulled.clone();
    let stream = futures::stream::unfold(0usize, move |emitted| {
        let p = p2.clone();
        async move {
            if emitted >= 64 * 1024 {
                None
            } else {
                let chunk = vec![b'x'; 4096];
                p.fetch_add(chunk.len(), Ordering::SeqCst);
                Some((
                    Ok::<_, std::convert::Infallible>(bytes::Bytes::from(chunk)),
                    emitted + 4096,
                ))
            }
        }
    });
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/events/webhook/any")
        .header("content-type", "application/octet-stream")
        .extension(ConnectInfo(loopback(40001)))
        .body(axum::body::Body::from_stream(stream))
        .unwrap();
    let resp = router.oneshot(req).await.expect("oneshot response");
    assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let pulled = pulled.load(Ordering::SeqCst);
    assert!(
        pulled < 32 * 1024,
        "路由层帽（{WEBHOOK_BODY_LIMIT_BYTES}B）必须在读入少量后即停，实际读取 {pulled}B"
    );
}

/// 路由层帽与协议上限之间的余量：8KB+1B（> 协议上限、< 路由层帽）必须
/// 穿过路由层抵达 handler（不被 axum 层裸拒）。泵未注入 → handler 的
/// 「泵未装配」503 JSON（`respond` 的装配检查先于 body 检查，文档化语义）；
/// 协议上限的结构化 413 本体由 `oversize_body_is_413_without_queueing`
/// 在 `respond` 层钉死——两测合起来 = 「≤9KB 到 handler / >9KB 路由层截」。
#[tokio::test]
async fn body_within_route_cap_reaches_handler() {
    let router = production_route().with_state(test_state());
    let body = vec![b'x'; 8 * 1024 + 1];
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/events/webhook/any")
        .header("content-type", "application/octet-stream")
        .extension(ConnectInfo(loopback(40002)))
        .body(axum::body::Body::from(body))
        .unwrap();
    let resp = router.oneshot(req).await.expect("oneshot response");
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    let json: serde_json::Value = serde_json::from_slice(&bytes).expect("handler JSON 应答体");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "got {json}");
    assert!(
        json["error"]
            .as_str()
            .unwrap_or("")
            .contains("pump not wired"),
        "必须抵达 handler（泵未装配语义）: {json}"
    );
}

/// per-IP 限流：预算内请求照常进入 `respond`（泵未注入 → 诚实 503，旧语义
/// 不变），超预算 → 429；另一 IP 不受牵连（per-IP 隔离）。
#[cfg(feature = "workflow")]
#[tokio::test]
async fn per_ip_rate_limit_guards_public_webhook() {
    let state = test_state();
    // 限流器按 `ip()` 键控——两个**不同地址**（127/8 内皆回环）。
    let ip_a = SocketAddr::from(([127, 0, 0, 2], 40003));
    let ip_b = SocketAddr::from(([127, 0, 0, 3], 40004));
    let call = |ip: SocketAddr| {
        let state = state.clone();
        async move {
            handle_events_webhook(
                State(state),
                ConnectInfo(ip),
                Path("any".to_string()),
                axum::extract::Request::new(axum::body::Body::from("x")),
            )
            .await
        }
    };
    for i in 0..60 {
        let r = call(ip_a).await;
        assert_eq!(
            r.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "预算内第 {i} 次必须进入 respond（泵未注入 = 503）"
        );
    }
    let r = call(ip_a).await;
    assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS, "超预算 429");
    let r = call(ip_b).await;
    assert_eq!(
        r.status(),
        StatusCode::SERVICE_UNAVAILABLE,
        "per-IP 隔离：另一 IP 不受牵连"
    );
}

/// 限流拒绝发生在读 body 之前（「rate limit first」）：超额请求零 body
/// 读入——未认证调用方连载荷上传都不该被消费。
#[cfg(feature = "workflow")]
#[tokio::test]
async fn rate_limit_rejects_before_reading_body() {
    let state = test_state();
    let ip = SocketAddr::from(([127, 0, 0, 4], 40005));
    for _ in 0..60 {
        let r = handle_events_webhook(
            State(state.clone()),
            ConnectInfo(ip),
            Path("any".to_string()),
            axum::extract::Request::new(axum::body::Body::empty()),
        )
        .await;
        assert_eq!(r.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
    let router = production_route().with_state(state);
    let pulled = Arc::new(AtomicUsize::new(0));
    let p2 = pulled.clone();
    let stream = futures::stream::unfold(0usize, move |emitted| {
        let p = p2.clone();
        async move {
            if emitted >= 8 * 1024 {
                None
            } else {
                p.fetch_add(4096, Ordering::SeqCst);
                Some((
                    Ok::<_, std::convert::Infallible>(bytes::Bytes::from(vec![b'x'; 4096])),
                    emitted + 4096,
                ))
            }
        }
    });
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/events/webhook/any")
        .header("content-type", "application/octet-stream")
        .extension(ConnectInfo(ip))
        .body(axum::body::Body::from_stream(stream))
        .unwrap();
    let resp = router.oneshot(req).await.expect("oneshot response");
    assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        pulled.load(Ordering::SeqCst),
        0,
        "限流拒绝后不得读取任何 body 字节"
    );
}
