//! 配置备份传输面（2026-12-03 off 档批后补）：HTTP zip 上传（config.import
//! 浏览器通道）+ 导出包下载。覆盖：鉴权 / .zip 扩展名门 / 大小 cap /
//! ZIP magic / 落盘位置与返回形状 / 上传→WSAPI 导入闭环 / 下载 name 白名单
//! （穿越与形态拒绝）/ 响应头形态 / 404。夹具镜像 upload/tests.rs +
//! export_import_tests.rs；AppState 注入 workspace 隔离目录（生产恒 Some，
//! 无需重定向全局单例）。

use super::{CONFIG_ZIP_BODY_LIMIT_BYTES, CONFIG_ZIP_MAX_BYTES};
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::handlers::config::{
    ConfigHandler, handle_config_export_download, handle_config_zip_upload,
};
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderMap, HeaderValue};
use axum::routing::{get, post};
use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;
use tower::ServiceExt;

fn make_state(ws: &Path, auth_token: &str) -> Arc<AppState> {
    let dir = ws.to_string_lossy().to_string();
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: auth_token.to_string(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(dir.clone()),
        home: Some(dir),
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
        chat_secret_store: Arc::new(nemesis_workflow::chat_secrets::ChatSecretStore::in_memory()),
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

fn make_ctx(state: Arc<AppState>, ws: &Path) -> RequestContext {
    let dir = ws.to_string_lossy().to_string();
    RequestContext {
        session_id: "s-cfgio".to_string(),
        chat_id: "chat".to_string(),
        workspace: Some(dir.clone()),
        home: Some(dir),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

/// 最小 Router 与生产同形（两条路由 + body 上限 layer）。
fn test_router(state: Arc<AppState>) -> axum::Router {
    axum::Router::new()
        .route(
            "/api/upload/config-zip",
            post(handle_config_zip_upload)
                .layer(DefaultBodyLimit::max(CONFIG_ZIP_BODY_LIMIT_BYTES)),
        )
        .route(
            "/api/config/export/download",
            get(handle_config_export_download),
        )
        .with_state(state)
}

fn auth_header(token: Option<&str>) -> HeaderMap {
    let mut h = HeaderMap::new();
    if let Some(t) = token {
        h.insert("X-Auth-Token", HeaderValue::from_str(t).unwrap());
    }
    h
}

/// 真实 zip：一个合法 config.json 白名单条目（上传→导入闭环用）。
fn zip_bytes() -> Vec<u8> {
    let buf = std::io::Cursor::new(Vec::new());
    let mut zw = zip::ZipWriter::new(buf);
    zw.start_file("config.json", zip::write::SimpleFileOptions::default())
        .unwrap();
    zw.write_all(br#"{"default_model":"test/testai-1.1"}"#)
        .unwrap();
    zw.finish().unwrap().into_inner()
}

async fn post_zip(
    app: axum::Router,
    token: Option<&str>,
    name: Option<&str>,
    body: Vec<u8>,
) -> axum::response::Response {
    let mut url = "/api/upload/config-zip".to_string();
    if let Some(n) = name {
        url.push_str(&format!("?name={}", urlencoding_lite(n)));
    }
    let mut req = axum::http::Request::builder()
        .method("POST")
        .uri(url)
        .body(axum::body::Body::from(body))
        .unwrap();
    for (k, v) in auth_header(token).iter() {
        req.headers_mut().insert(k, v.clone());
    }
    app.oneshot(req).await.unwrap()
}

/// 查询串转义（测试夹具自有，避免引额外依赖）。
fn urlencoding_lite(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"?-._~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{:02X}", b)
            }
        })
        .collect()
}

async fn get_download(
    app: axum::Router,
    token: Option<&str>,
    name: &str,
) -> axum::response::Response {
    let url = format!(
        "/api/config/export/download?name={}",
        urlencoding_lite(name)
    );
    let mut req = axum::http::Request::builder()
        .method("GET")
        .uri(url)
        .body(axum::body::Body::empty())
        .unwrap();
    for (k, v) in auth_header(token).iter() {
        req.headers_mut().insert(k, v.clone());
    }
    app.oneshot(req).await.unwrap()
}

async fn body_json(resp: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), 65536).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(serde_json::json!({}))
}

// ---- upload：鉴权 ----

#[tokio::test]
async fn upload_requires_auth() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_router(make_state(dir.path(), "tok-1"));
    let r = post_zip(app.clone(), None, Some("a.zip"), zip_bytes()).await;
    assert_eq!(r.status(), axum::http::StatusCode::UNAUTHORIZED);
    let r = post_zip(app, Some("wrong"), Some("a.zip"), zip_bytes()).await;
    assert_eq!(r.status(), axum::http::StatusCode::UNAUTHORIZED);
}

// ---- upload：.zip 扩展名门 ----

#[tokio::test]
async fn upload_rejects_non_zip_extension_and_missing_name() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_router(make_state(dir.path(), ""));
    for name in [Some("a.txt"), Some("noext"), Some("zip"), None] {
        let r = post_zip(app.clone(), Some(""), name, zip_bytes()).await;
        assert_eq!(
            r.status(),
            axum::http::StatusCode::BAD_REQUEST,
            "name={name:?}"
        );
        let j = body_json(r).await;
        assert_eq!(j["error"], "unsupported_extension");
    }
}

// ---- upload：ZIP magic ----

#[tokio::test]
async fn upload_rejects_non_zip_magic() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_router(make_state(dir.path(), ""));
    let r = post_zip(app, Some(""), Some("x.zip"), b"not a zip at all".to_vec()).await;
    assert_eq!(r.status(), axum::http::StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(body_json(r).await["error"], "not_a_zip");
}

// ---- upload：大小 cap（= 导入整包 cap 同源）----

#[tokio::test]
async fn upload_rejects_oversized() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_router(make_state(dir.path(), ""));
    let oversized = vec![0u8; CONFIG_ZIP_MAX_BYTES + 1];
    let r = post_zip(app, Some(""), Some("big.zip"), oversized).await;
    assert_eq!(r.status(), axum::http::StatusCode::PAYLOAD_TOO_LARGE);
    let j = body_json(r).await;
    assert_eq!(j["error"], "too_large");
    assert_eq!(j["size"].as_u64(), Some((CONFIG_ZIP_MAX_BYTES + 1) as u64));
}

// ---- upload→import 闭环（本批补通道的核心契约）----

#[tokio::test]
async fn upload_stores_zip_then_import_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let state = make_state(dir.path(), "");
    let payload = zip_bytes();

    let app = test_router(state.clone());
    let r = post_zip(app, Some(""), Some("config_export_x.zip"), payload.clone()).await;
    assert_eq!(r.status(), axum::http::StatusCode::OK);
    let j = body_json(r).await;
    let id = j["id"].as_str().unwrap();
    let path = j["path"].as_str().unwrap();
    assert_eq!(j["size"].as_u64(), Some(payload.len() as u64));
    assert!(id.starts_with("cfg_") && id.ends_with(".zip"), "id={id}");
    let path = Path::new(path);
    assert!(
        path.starts_with(dir.path().join("uploads")),
        "落 uploads 目录: {}",
        path.display()
    );
    assert_eq!(std::fs::read(path).unwrap(), payload, "字节保真落盘");

    // 闭环：返回的绝对路径直接喂 WSAPI config.import
    let ctx = make_ctx(state.clone(), dir.path());
    let out = ConfigHandler::new()
        .handle_cmd("import", Some(serde_json::json!({ "path": path })), &ctx)
        .await
        .unwrap()
        .unwrap();
    let imported = out["imported"].as_array().unwrap();
    assert_eq!(imported, &["config.json".to_string()]);
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.path().join("config.json")).unwrap())
            .unwrap();
    assert_eq!(cfg["default_model"], "test/testai-1.1");
}

// ---- download：鉴权 ----

#[tokio::test]
async fn download_requires_auth() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_router(make_state(dir.path(), "tok-1"));
    let r = get_download(app, None, "config_export_1.zip").await;
    assert_eq!(r.status(), axum::http::StatusCode::UNAUTHORIZED);
}

// ---- download：name 白名单（穿越与形态拒绝）----

#[tokio::test]
async fn download_rejects_bad_names() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_router(make_state(dir.path(), ""));
    for name in [
        "",
        "../evil.zip",
        "a/b.zip",
        "a\\b.zip",
        "..",
        "C:x.zip",
        "other.zip",
        "config_export_.txt",
        "config_export_..zip",
    ] {
        let r = get_download(app.clone(), Some(""), name).await;
        assert_eq!(
            r.status(),
            axum::http::StatusCode::BAD_REQUEST,
            "name={name:?}"
        );
        let j = body_json(r).await;
        assert_eq!(j["error"], "bad_name", "name={name:?}");
    }
    // 无 name 参数同样拒绝
    let req = axum::http::Request::builder()
        .method("GET")
        .uri("/api/config/export/download")
        .body(axum::body::Body::empty())
        .unwrap();
    let r = app.oneshot(req).await.unwrap();
    assert_eq!(r.status(), axum::http::StatusCode::BAD_REQUEST);
}

// ---- download：命中 + 响应头形态 ----

#[tokio::test]
async fn download_serves_export_zip_with_headers() {
    let dir = tempfile::tempdir().unwrap();
    let exports = dir.path().join("logs").join("config_exports");
    std::fs::create_dir_all(&exports).unwrap();
    let name = "config_export_20261203_000000_000.zip";
    let payload = zip_bytes();
    std::fs::write(exports.join(name), &payload).unwrap();

    let app = test_router(make_state(dir.path(), ""));
    let r = get_download(app, Some(""), name).await;
    assert_eq!(r.status(), axum::http::StatusCode::OK);
    let headers = r.headers();
    assert_eq!(headers["Content-Type"], "application/zip");
    assert_eq!(
        headers["Content-Disposition"],
        format!("attachment; filename=\"{name}\"")
    );
    assert_eq!(headers["Cache-Control"], "no-store");
    let bytes = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
    assert_eq!(&bytes[..], &payload[..], "字节保真回传");
}

#[tokio::test]
async fn download_missing_file_is_404() {
    let dir = tempfile::tempdir().unwrap();
    let app = test_router(make_state(dir.path(), ""));
    let r = get_download(app, Some(""), "config_export_20261203_999999_999.zip").await;
    assert_eq!(r.status(), axum::http::StatusCode::NOT_FOUND);
    assert_eq!(body_json(r).await["error"], "not_found");
}
