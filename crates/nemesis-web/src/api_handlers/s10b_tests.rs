//! (quality-hardening goal 冲刺, web): api_handlers helpers +
//! narrow handler arms not reached by the existing test modules, all offline:
//!
//! - `handle_api_models` api_key masking arms (short key → "****", long key
//!   → prefix+"****", multibyte key → char-boundary floor, no-key untouched)
//! - `find_latest_request_summary` newest-dir/newest-md walk + empty-dir None
//! - `is_daily_nemesisbot_log` strict `nemesisbot.YYYY-MM-DD` matcher
//! - `read_log_entries` tail window (small file full-read, >64KB seek path
//!   with first-partial-line drop, garbage-line filtering, missing file)
//! - `sanitize_map` sensitive-key masking + nested recursion + non-string
//! - `first_line_trunc` first-non-empty-line + ellipsis + multibyte
//! - `resolve_fork_store` home-missing 503 arm + fallback Ok arm
//! - turns endpoint: leading pre-user rows (`leading` counter) arm
//! - fork endpoint: `title` → `write_session_meta` arm
//!
//! chat_log-touching tests follow the fork_route_tests house pattern:
//! nanos-unique session keys + `delete_chat_log` cleanup (the chat log root
//! is the process-global path manager and must not be redirected here).

use super::*;
use crate::events::EventHub;
use crate::session::SessionManager;
use axum::Router;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::{Duration, Instant};
use tower::ServiceExt;

fn make_state(home: Option<&std::path::Path>) -> Arc<AppState> {
    let ws = home
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    Arc::new(AppState {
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
        #[cfg(feature = "workflow")]
        chat_secret_store: std::sync::Arc(()),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(()),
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

// handle_api_models api_key masking

#[tokio::test]
async fn models_config_masks_api_keys_in_all_arms() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = serde_json::json!({
        "model_list": [
            { "model_name": "long",  "model": "x/y", "api_key": "abcd1234efgh" },
            { "model_name": "short", "model": "x/y", "api_key": "ab" },
            { "model_name": "cjk",   "model": "x/y", "api_key": "密钥很长很长" },
            { "model_name": "bare",  "model": "x/y" }
        ],
        "agents": { "defaults": { "llm": "long" } }
    });
    std::fs::write(dir.path().join("config.json"), cfg.to_string()).unwrap();

    let state = make_state(Some(dir.path()));
    let Json(v) = handle_api_models(State(state)).await.expect("ok");
    let models = v["models"].as_array().unwrap();
    let by_name = |n: &str| {
        models
            .iter()
            .find(|m| m["model_name"] == n)
            .unwrap_or_else(|| panic!("missing model {}", n))
            .clone()
    };
    assert_eq!(by_name("long")["api_key"], "abcd****");
    assert_eq!(by_name("short")["api_key"], "****");
    // Multibyte: the 4-byte cut floors to the 3-byte char boundary → "密****".
    let cjk = by_name("cjk")["api_key"].as_str().unwrap().to_string();
    assert!(
        cjk.starts_with("密") && cjk.ends_with("****"),
        "got {}",
        cjk
    );
    // No api_key field → entry untouched.
    assert!(by_name("bare").get("api_key").is_none());
}

// pure helpers

#[test]
fn find_latest_request_summary_walks_newest_dir_then_newest_md() {
    let dir = tempfile::tempdir().unwrap();
    // Older dir A, then (after an mtime gap) newer dir B.
    std::fs::create_dir_all(dir.path().join("A")).unwrap();
    std::fs::write(dir.path().join("A/a-old.md"), "a").unwrap();
    std::thread::sleep(Duration::from_millis(60));
    std::fs::create_dir_all(dir.path().join("B")).unwrap();
    std::fs::write(dir.path().join("B/b1.md"), "b1").unwrap();
    std::thread::sleep(Duration::from_millis(60));
    std::fs::write(dir.path().join("B/b2-newest.md"), "b2").unwrap();
    std::fs::write(dir.path().join("B/ignored.txt"), "x").unwrap();
    std::fs::create_dir_all(dir.path().join("B/nested-dir")).unwrap();

    let got = find_latest_request_summary(dir.path()).expect("some md");
    assert!(
        got.ends_with("b2-newest.md"),
        "newest md in newest dir, got {}",
        got
    );

    // Empty base dir → the `latest_dir?` None arm.
    let empty = tempfile::tempdir().unwrap();
    assert!(find_latest_request_summary(empty.path()).is_none());
}

#[test]
fn is_daily_nemesisbot_log_strict_match() {
    assert!(is_daily_nemesisbot_log("nemesisbot.2026-08-25"));
    assert!(!is_daily_nemesisbot_log("nemesisbot.log"));
    assert!(!is_daily_nemesisbot_log("nemesisbot.2026-8-25")); // not 10 chars
    assert!(!is_daily_nemesisbot_log("nemesisbot.2026-08-2")); // not 10 chars
    assert!(!is_daily_nemesisbot_log("nemesisbot.2026-AB-25")); // non-digits
    assert!(!is_daily_nemesisbot_log("app.2026-08-25")); // wrong prefix
}

// ---- BUG-20261129-038 回归锁：general 日志文件名写读口径分裂 ----
// 写侧（nemesisbot/src/common.rs parse_general_logging + init_logger_from_config）
// 尊崇 config /logging/general/file：目录 = 解析路径 parent、文件名前缀 =
// file_stem（相对路径锚 {home}/workspace/），任意 stem 都写成
// {stem}.{YYYY-MM-DD}——common.rs 注释明确记录「Dashboard matches via
// regex ^{stem}\.\d{4}-\d{2}-\d{2}$」契约。读侧此前硬编码
// {workspace}/logs/gateway/ + nemesisbot. 前缀：`nemesisbot log general file
// mybot.log` + 重启后 Dashboard 历史加载静默空（文件照常在写，仅观测缺口）。

#[test]
fn resolve_general_log_with_home_uses_config_stem_and_dir() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let ws = home.join("workspace");
    std::fs::create_dir_all(ws.join("logs/custom")).unwrap();
    std::fs::create_dir_all(ws.join("logs/gateway")).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"logging":{"general":{"enabled":true,"file":"logs/custom/mybot.log"}}}"#,
    )
    .unwrap();
    std::fs::write(ws.join("logs/custom/mybot.2026-11-29"), "{\"m\":1}\n").unwrap();
    std::fs::write(ws.join("logs/gateway/nemesisbot.2026-11-29"), "{\"m\":0}\n").unwrap();

    // home 上下文在 → 读侧必须镜像写侧：选 mybot.*，不落 legacy gateway
    let got = resolve_log_file_path_with_home(
        Some(home.to_str().unwrap()),
        ws.to_str().unwrap(),
        "general",
    )
    .expect("custom file selected");
    assert!(got.contains("mybot.2026-11-29"), "got {got}");
    assert!(
        !got.contains("gateway"),
        "must not fall back to legacy dir, got {got}"
    );

    // 2 参 legacy 入口（home=None 语义）不受 config 影响
    let legacy = resolve_log_file_path(ws.to_str().unwrap(), "general").expect("legacy entry");
    assert!(legacy.contains("gateway"), "got {legacy}");
}

#[test]
fn resolve_general_log_home_missing_or_bad_config_falls_back() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let ws = home.join("workspace");
    std::fs::create_dir_all(ws.join("logs/gateway")).unwrap();
    std::fs::write(ws.join("logs/gateway/nemesisbot.2026-11-29"), "{\"m\":1}\n").unwrap();

    // home=None → legacy
    let got = resolve_log_file_path_with_home(None, ws.to_str().unwrap(), "general");
    assert!(got.unwrap().contains("gateway"), "home=None must be legacy");

    // config.json 缺失 → legacy 回落
    let got = resolve_log_file_path_with_home(
        Some(home.to_str().unwrap()),
        ws.to_str().unwrap(),
        "general",
    );
    assert!(
        got.unwrap().contains("gateway"),
        "missing config must be legacy"
    );

    // config.json 损坏 → legacy 回落
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.json"), "{not json").unwrap();
    let got = resolve_log_file_path_with_home(
        Some(home.to_str().unwrap()),
        ws.to_str().unwrap(),
        "general",
    );
    assert!(
        got.unwrap().contains("gateway"),
        "corrupt config must be legacy"
    );

    // file 键空串 → legacy 回落（与写侧 parse_general_logging 的 !fp.is_empty() 同臂）
    std::fs::write(
        home.join("config.json"),
        r#"{"logging":{"general":{"file":""}}}"#,
    )
    .unwrap();
    let got = resolve_log_file_path_with_home(
        Some(home.to_str().unwrap()),
        ws.to_str().unwrap(),
        "general",
    );
    assert!(
        got.unwrap().contains("gateway"),
        "empty file key must be legacy"
    );
}

#[test]
fn resolve_general_log_absolute_config_path() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let ws = home.join("workspace");
    // 绝对路径落在 home 外（写侧同臂：绝对路径原样采用）
    let custom = dir.path().join("elsewhere");
    std::fs::create_dir_all(&custom).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let abs = custom.join("abscfg.log");
    let abs_json = abs.to_string_lossy().replace('\\', "/");
    std::fs::write(
        home.join("config.json"),
        format!(r#"{{"logging":{{"general":{{"file":"{abs_json}"}}}}}}"#),
    )
    .unwrap();
    std::fs::write(custom.join("abscfg.2026-11-29"), "{\"m\":1}\n").unwrap();

    let got = resolve_log_file_path_with_home(
        Some(home.to_str().unwrap()),
        ws.to_str().unwrap(),
        "general",
    )
    .expect("abs config file selected");
    assert!(got.contains("abscfg.2026-11-29"), "got {got}");
}

#[test]
fn is_daily_log_with_prefix_cross_prefix() {
    assert!(is_daily_log_with_prefix("mybot.2026-11-29", "mybot"));
    assert!(!is_daily_log_with_prefix("nemesisbot.2026-11-29", "mybot")); // wrong prefix
    assert!(!is_daily_log_with_prefix("mybot.log", "mybot")); // legacy unrotated
    assert!(!is_daily_log_with_prefix("mybot.2026-11-2", "mybot")); // not 10 chars
    assert!(is_daily_log_with_prefix(
        "nemesisbot.2026-11-29",
        "nemesisbot"
    ));
}

#[tokio::test]
async fn api_logs_general_history_honors_configured_file() {
    // 端到端（handle_api_logs）：state.home 上下文 + config 指向自定义 stem 时，
    // 历史加载必须选中配置文件而非 legacy gateway 目录。
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path(); // make_state: workspace == home == dir
    std::fs::create_dir_all(home.join("workspace/logs/custom")).unwrap();
    std::fs::create_dir_all(home.join("logs/gateway")).unwrap();
    std::fs::write(
        home.join("config.json"),
        r#"{"logging":{"general":{"enabled":true,"file":"logs/custom/mybot.log"}}}"#,
    )
    .unwrap();
    std::fs::write(
        home.join("workspace/logs/custom/mybot.2026-11-29"),
        "{\"message\":\"MYBOT_LINE\"}\n",
    )
    .unwrap();
    std::fs::write(
        home.join("logs/gateway/nemesisbot.2026-11-29"),
        "{\"message\":\"GATEWAY_LINE\"}\n",
    )
    .unwrap();

    let state = make_state(Some(home));
    let Json(v) = handle_api_logs(
        State(state),
        Query(LogsQuery {
            source: Some("general".to_string()),
            n: Some(200),
        }),
    )
    .await
    .expect("ok");
    let entries = v["entries"].as_array().expect("entries array");
    assert!(
        entries.iter().any(|e| e["message"] == "MYBOT_LINE"),
        "custom-config file must feed history, got {v}"
    );
    assert!(
        entries.iter().all(|e| e["message"] != "GATEWAY_LINE"),
        "legacy gateway file must not be selected under custom config, got {v}"
    );
}

#[test]
fn read_log_entries_tail_big_file_and_missing() {
    let dir = tempfile::tempdir().unwrap();

    // Small file (< 64KB): full read, no first-line drop, garbage filtered.
    let small = dir.path().join("small.jsonl");
    let mut body = String::new();
    for i in 0..3 {
        body.push_str(&format!("{{\"id\":{}}}\n", i));
    }
    body.push_str("not json at all\n");
    std::fs::write(&small, body).unwrap();
    // Tail window is over RAW lines, then parse-filtered — the garbage tail
    // line consumes one window slot, so n=2 yields only 1 parsed entry.
    let entries = read_log_entries(small.to_str().unwrap(), 2);
    assert_eq!(entries.len(), 1, "garbage line eats a window slot");
    assert_eq!(entries[0]["id"], 2);
    // n covering the whole file → all 3 valid lines, garbage dropped.
    let entries = read_log_entries(small.to_str().unwrap(), 10);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["id"], 0);
    assert_eq!(entries[2]["id"], 2);

    // Big file (> 64KB): seek-to-tail path drops the first (partial) line.
    let big = dir.path().join("big.jsonl");
    let mut body = String::new();
    for i in 0..800 {
        // ~150 bytes/line × 800 ≈ 120KB > 64KB window.
        body.push_str(&format!(
            "{{\"id\":{},\"pad\":\"{}\"}}\n",
            i,
            "p".repeat(130)
        ));
    }
    std::fs::write(&big, body).unwrap();
    let entries = read_log_entries(big.to_str().unwrap(), 5);
    assert_eq!(entries.len(), 5);
    assert_eq!(entries[4]["id"], 799, "last line kept");
    assert_eq!(entries[0]["id"], 795, "exactly the 5-entry tail window");

    // Missing file → empty vec (open-error arm).
    let missing = dir.path().join("missing.jsonl");
    assert!(read_log_entries(missing.to_str().unwrap(), 5).is_empty());
}

#[test]
fn sanitize_map_masks_sensitive_keys_and_recurses() {
    let mut v = serde_json::json!({
        "model": "gpt-x",
        "api_key": "abcd1234",
        "auth_token": "ab",
        "password": "猎人密码很长",
        "my_secret": 12345,
        "credentials": { "client_token": "xyz987", "note": "keep" }
    });
    let map = v.as_object_mut().unwrap();
    sanitize_map(map);

    assert_eq!(v["model"], "gpt-x", "non-sensitive untouched");
    assert_eq!(v["api_key"], "abcd****");
    assert_eq!(v["auth_token"], "****", "short value fully masked");
    let pwd = v["password"].as_str().unwrap();
    assert!(
        pwd.starts_with("猎") && pwd.ends_with("****"),
        "multibyte floor, got {}",
        pwd
    );
    assert_eq!(v["my_secret"], 12345, "non-string value left as-is");
    // Nested object under a sensitive key recurses.
    assert_eq!(v["credentials"]["client_token"], "xyz9****");
    assert_eq!(v["credentials"]["note"], "keep");
}

#[test]
fn first_line_trunc_first_non_empty_line_and_ellipsis() {
    assert_eq!(
        first_line_trunc("\n\n  hello world  \nsecond", 20),
        "  hello world  "
    );
    assert_eq!(first_line_trunc("short", 10), "short");
    assert_eq!(first_line_trunc("0123456789A", 5), "01234…");
    assert_eq!(first_line_trunc("", 5), "");
    assert_eq!(first_line_trunc("   \n  \n", 5), "");
    // Multibyte: truncation never splits a character.
    let cjk = first_line_trunc(&"忆".repeat(80), 60);
    assert_eq!(cjk.chars().count(), 61, "60 chars + ellipsis");
    assert!(cjk.ends_with('…'));
}

// resolve_fork_store

#[test]
fn resolve_fork_store_without_home_is_503_and_with_home_is_ok() {
    // home = None → the SERVICE_UNAVAILABLE arm.
    let state_none = crate::api_handlers::AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: None,
        home: None,
        version: "t".into(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("m".into())),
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
        #[cfg(feature = "workflow")]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(()),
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
    };
    match resolve_fork_store(&state_none) {
        Err((StatusCode::SERVICE_UNAVAILABLE, body)) => {
            assert_eq!(body.0["error"], "home not configured");
        }
        other => panic!("expected 503, got Ok: {}", other.is_ok()),
    }

    let dir = tempfile::tempdir().unwrap();
    let state_ok = make_state(Some(dir.path()));
    let store = resolve_fork_store(&state_ok).expect("fallback store");
    drop(store);
}

// turns / fork HTTP arms (house pattern: unique keys + cleanup)

fn make_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/api/chat/sessions/{id}/turns",
            axum::routing::get(handle_api_chat_session_turns),
        )
        .route(
            "/api/chat/sessions/{id}/fork",
            axum::routing::post(handle_api_chat_session_fork),
        )
        .with_state(state)
}

fn unique_sid(prefix: &str) -> String {
    format!(
        "{}s10b{}",
        prefix,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn turns_counts_leading_pre_user_rows_into_kept_messages() {
    let _home = crate::test_home::lock_home();
    let sid = unique_sid("lead");
    let key = chat_session_key(&sid);
    // A pre-user assistant row → the `leading` counter arm (1099-1101).
    nemesis_agent::chat_log::append_chat_log(&key, "assistant", "开场白（首条非 user 行）");
    nemesis_agent::chat_log::append_chat_log(&key, "user", "第一问");
    nemesis_agent::chat_log::append_chat_log(&key, "assistant", "收尾回答");

    let state = make_state(None); // home unused by the turns read path
    let app = make_router(state);
    let req = axum::http::Request::builder()
        .uri(format!("/api/chat/sessions/{}/turns", sid))
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;

    assert_eq!(v["total_turns"], 1);
    assert_eq!(v["total_messages"], 3);
    let turns = v["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 1);
    // The projected (non-empty assistant) row wins end_preview over the user row.
    assert_eq!(turns[0]["preview"], "第一问");
    assert_eq!(turns[0]["end_preview"], "收尾回答");
    assert_eq!(turns[0]["turn_messages"], 2);
    // leading=1 is folded into the cumulative kept count.
    assert_eq!(turns[0]["kept_messages"], 3);

    nemesis_agent::chat_log::delete_chat_log(&key);
}

#[tokio::test]
async fn fork_with_title_writes_session_meta_sidecar() {
    let _home = crate::test_home::lock_home();
    let sid = unique_sid("titled");
    let key = chat_session_key(&sid);
    nemesis_agent::chat_log::append_chat_log(&key, "user", "第一问");
    nemesis_agent::chat_log::append_chat_log(&key, "assistant", "回答一");
    nemesis_agent::chat_log::append_chat_log(&key, "user", "第二问");
    nemesis_agent::chat_log::append_chat_log(&key, "assistant", "回答二");

    let dir = tempfile::tempdir().unwrap();
    let state = make_state(Some(dir.path()));
    let app = make_router(state);
    let req = axum::http::Request::builder()
        .method("POST")
        .uri(format!("/api/chat/sessions/{}/fork", sid))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            serde_json::json!({ "at_turn": 1, "title": "新分支标题" }).to_string(),
        ))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let v = body_json(resp).await;
    assert_eq!(v["forked"], true);
    assert_eq!(v["chat_log_lines"], 2, "at_turn=1 keeps only turn 1");

    // The title arm wrote the sidecar meta for the NEW session.
    let new_key = v["new_key"].as_str().unwrap();
    assert_eq!(
        nemesis_agent::chat_log::read_session_meta(new_key).as_deref(),
        Some("新分支标题")
    );

    nemesis_agent::chat_log::delete_chat_log(&key);
    nemesis_agent::chat_log::delete_chat_log(new_key);
}

#[tokio::test]
async fn api_logs_seq_emitted_as_string_preserving_u64_precision() {
    // BUG-20261129-039 红证：log-event seq = (boot_unix_ms << 20) + counter
    // ≈ 1.9e18（19 位），远超 JS Number.MAX_SAFE_INTEGER（2^53 ≈ 9.0e15）——
    // double 在该量级 ulp=256，相邻 seq（逐 1 递增）经浏览器 JSON.parse
    // 碰撞为同一个 number，前端 seq 去重（seq <= maxSeqSeen → drop）把
    // ~255/256 的 live 日志当「重复」静默丢弃。/api/logs 的 seq 必须
    // 以字符串形态过线（精确十进制数字串），跨语言边界零精度丢失。
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path(); // make_state: workspace == home == dir
    std::fs::create_dir_all(home.join("logs/gateway")).unwrap();
    const BIG_SEQ: u64 = 1_883_500_000_000_000_037; // boot_ms<<20 量级（19 位，> 2^53）
    let body = format!(
        "{{\"seq\":{BIG_SEQ},\"level\":\"INFO\",\"source\":\"general\",\"component\":\"c\",\"message\":\"BIG_SEQ_LINE\"}}\n{{\"seq\":42,\"level\":\"INFO\",\"source\":\"general\",\"component\":\"c\",\"message\":\"SMALL_SEQ_LINE\"}}\n",
    );
    std::fs::write(home.join("logs/gateway/nemesisbot.2026-11-29"), body).unwrap();

    let state = make_state(Some(home));
    let Json(v) = handle_api_logs(
        State(state),
        Query(LogsQuery {
            source: Some("general".to_string()),
            n: Some(200),
        }),
    )
    .await
    .expect("ok");
    let entries = v["entries"].as_array().expect("entries array");
    assert_eq!(entries.len(), 2, "got {v}");
    let big = &entries[0]["seq"];
    assert!(
        big.is_string(),
        "seq > 2^53 must be wired as string (number form collapses adjacent seqs in JS), got {big}"
    );
    assert_eq!(big.as_str().unwrap(), "1883500000000000037");
    // 统一契约：小 seq 同样字符串化（消费方单一比较域，不做双形态）
    assert_eq!(entries[1]["seq"].as_str().unwrap(), "42");
}
