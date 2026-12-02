//! Additional server tests focused on uncovered branches:
//! - `content_type_for` MIME detection for all extensions
//! - `cors_origin_value` with/without Origin header
//! - `serve_embedded_static`: exact match, SPA fallback, 404
//! - Build router with embedded `static_files` and OPTIONS preflight
//! - Build router with `static_dir` directory serving + charset header
//! - SSE stream returns text/event-stream
//! - `dispatch_outbound` filtering and routing
//! - `start` / `start_with_shutdown` lifecycle (invalid addr, immediate shutdown)
//! - WebServer setters: `set_internal_cmd_tx`, `set_cluster_log_dir`, model state
//! - StaticFiles trait default impls

use super::*;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::{Duration, Instant};

// ============================================================
// content_type_for — full extension coverage
// ============================================================

#[test]
fn test_content_type_for_html_and_htm() {
    assert_eq!(content_type_for("index.html"), "text/html; charset=utf-8");
    assert_eq!(content_type_for("page.htm"), "text/html; charset=utf-8");
}

#[test]
fn test_content_type_for_css() {
    assert_eq!(content_type_for("style.css"), "text/css; charset=utf-8");
}

#[test]
fn test_content_type_for_javascript_variants() {
    assert_eq!(
        content_type_for("app.js"),
        "application/javascript; charset=utf-8"
    );
    assert_eq!(
        content_type_for("app.mjs"),
        "application/javascript; charset=utf-8"
    );
}

#[test]
fn test_content_type_for_json_and_xml() {
    assert_eq!(
        content_type_for("data.json"),
        "application/json; charset=utf-8"
    );
    assert_eq!(
        content_type_for("data.xml"),
        "application/xml; charset=utf-8"
    );
}

#[test]
fn test_content_type_for_svg_and_txt() {
    assert_eq!(content_type_for("logo.svg"), "image/svg+xml; charset=utf-8");
    assert_eq!(content_type_for("readme.txt"), "text/plain; charset=utf-8");
}

#[test]
fn test_content_type_for_icon() {
    assert_eq!(content_type_for("favicon.ico"), "image/x-icon");
}

#[test]
fn test_content_type_for_raster_images() {
    assert_eq!(content_type_for("img.png"), "image/png");
    assert_eq!(content_type_for("photo.jpg"), "image/jpeg");
    assert_eq!(content_type_for("photo.jpeg"), "image/jpeg");
    assert_eq!(content_type_for("anim.gif"), "image/gif");
    assert_eq!(content_type_for("modern.webp"), "image/webp");
}

#[test]
fn test_content_type_for_fonts() {
    assert_eq!(content_type_for("f.woff"), "font/woff");
    assert_eq!(content_type_for("f.woff2"), "font/woff2");
    assert_eq!(content_type_for("f.ttf"), "font/ttf");
    assert_eq!(content_type_for("f.otf"), "font/otf");
    assert_eq!(content_type_for("f.eot"), "application/vnd.ms-fontobject");
}

#[test]
fn test_content_type_for_wasm_and_map() {
    assert_eq!(content_type_for("app.wasm"), "application/wasm");
    assert_eq!(
        content_type_for("app.js.map"),
        "application/json; charset=utf-8"
    );
}

#[test]
fn test_content_type_for_unknown_returns_octet_stream() {
    assert_eq!(
        content_type_for("file.unknownext"),
        "application/octet-stream"
    );
    assert_eq!(content_type_for("noext"), "application/octet-stream");
    assert_eq!(content_type_for(""), "application/octet-stream");
}

#[test]
fn test_content_type_for_normalizes_uppercase_extension() {
    assert_eq!(content_type_for("INDEX.HTML"), "text/html; charset=utf-8");
    assert_eq!(
        content_type_for("App.JS"),
        "application/javascript; charset=utf-8"
    );
    assert_eq!(content_type_for("PHOTO.PNG"), "image/png");
}

// ============================================================
// cors_origin_value
// ============================================================

fn build_request_with_origin(origin: Option<&str>) -> axum::extract::Request {
    let mut req = axum::http::Request::builder()
        .uri("/")
        .body(axum::body::Body::empty())
        .unwrap();
    if let Some(o) = origin {
        req.headers_mut().insert(
            http::header::ORIGIN,
            http::HeaderValue::from_str(o).unwrap(),
        );
    }
    req
}

#[test]
fn test_cors_origin_value_with_header() {
    let req = build_request_with_origin(Some("https://example.com"));
    assert_eq!(cors_origin_value(&req), "https://example.com");
}

#[test]
fn test_cors_origin_value_missing_header_defaults_to_star() {
    let req = build_request_with_origin(None);
    assert_eq!(cors_origin_value(&req), "*");
}

#[test]
fn test_cors_origin_value_empty_string_header() {
    let req = build_request_with_origin(Some(""));
    assert_eq!(cors_origin_value(&req), "");
}

// ============================================================
// Mock StaticFiles for serve_embedded_static tests
// ============================================================

struct MockStaticFiles {
    files: HashMap<String, Vec<u8>>,
}

impl StaticFiles for MockStaticFiles {
    fn get_file(&self, path: &str) -> Option<Vec<u8>> {
        self.files.get(path).cloned()
    }
    fn list_files(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }
}

fn make_mock_static(files: &[(&str, &str)]) -> Arc<dyn StaticFiles> {
    let mut map = HashMap::new();
    for (k, v) in files {
        map.insert(k.to_string(), v.as_bytes().to_vec());
    }
    Arc::new(MockStaticFiles { files: map })
}

#[test]
fn test_static_files_trait_default_has_file_with_mock() {
    let files = make_mock_static(&[("a.txt", "a"), ("b.txt", "b")]);
    assert!(files.has_file("a.txt"));
    assert!(files.has_file("b.txt"));
    assert!(!files.has_file("missing.txt"));
}

#[test]
fn test_static_files_trait_list_files_with_mock() {
    let files = make_mock_static(&[("a.txt", "a"), ("b.txt", "b")]);
    let listed = files.list_files();
    assert_eq!(listed.len(), 2);
}

// ============================================================
// serve_embedded_static
// ============================================================

#[tokio::test]
async fn test_serve_embedded_static_exact_match_html() {
    let files = make_mock_static(&[
        ("index.html", "<html>hi</html>"),
        ("app.js", "console.log()"),
    ]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/index.html")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    assert_eq!(resp.status(), 200);
    let ct = resp.headers().get(http::header::CONTENT_TYPE).unwrap();
    assert_eq!(ct.to_str().unwrap(), "text/html; charset=utf-8");
    let allow = resp
        .headers()
        .get(http::header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .unwrap();
    assert_eq!(allow.to_str().unwrap(), "*");
}

#[tokio::test]
async fn test_serve_embedded_static_with_origin_header() {
    let files = make_mock_static(&[("index.html", "<html>origin</html>")]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/index.html")
        .header(http::header::ORIGIN, "https://myapp.example")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    assert_eq!(resp.status(), 200);
    let origin = resp
        .headers()
        .get(http::header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .unwrap();
    assert_eq!(origin.to_str().unwrap(), "https://myapp.example");
}

#[tokio::test]
async fn test_serve_embedded_static_vary_header_present() {
    let files = make_mock_static(&[("index.html", "<html>vary</html>")]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/index.html")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    let vary = resp.headers().get(http::header::VARY);
    assert!(vary.is_some());
    assert_eq!(vary.unwrap().to_str().unwrap(), "Origin");
}

#[tokio::test]
async fn test_serve_embedded_static_spa_fallback_for_extensionless_path() {
    let files = make_mock_static(&[("index.html", "<html>SPA</html>")]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/some/spa/route")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    assert_eq!(resp.status(), 200);
    let ct = resp.headers().get(http::header::CONTENT_TYPE).unwrap();
    assert_eq!(ct.to_str().unwrap(), "text/html; charset=utf-8");
}

#[tokio::test]
async fn test_serve_embedded_static_root_path_serves_index() {
    let files = make_mock_static(&[("index.html", "<html>root</html>")]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    assert_eq!(resp.status(), 200);
}

// 部署旧壳缓存根修：HTML 壳恒带 Cache-Control: no-cache——前端
// 每次构建资产文件名换哈希，浏览器缓存的旧 index.html 指向已删 chunk =
// 懒加载路由 404（设置页打不开/新页签消失）。覆盖四条 HTML 出口：精确匹配
// / SPA fallback / chat 壳；带 hash 的资产（js/css）不加头维持启发式缓存。
#[tokio::test]
async fn test_serve_embedded_static_html_shell_has_no_cache() {
    let files = make_mock_static(&[
        ("index.html", "<html>hi</html>"),
        ("chat/index.html", "<html>CHAT</html>"),
    ]);
    for uri in ["/", "/index.html", "/some/spa/route", "/chat"] {
        let req: axum::extract::Request = axum::http::Request::builder()
            .uri(uri)
            .body(axum::body::Body::empty())
            .unwrap();
        let resp = serve_embedded_static(files.clone(), req).await;
        assert_eq!(resp.status(), 200, "uri={uri}");
        let cc = resp.headers().get(http::header::CACHE_CONTROL);
        assert_eq!(
            cc.map(|v| v.to_str().unwrap()),
            Some("no-cache"),
            "uri={uri}"
        );
    }
}

#[tokio::test]
async fn test_serve_embedded_static_hashed_asset_has_no_cache_header() {
    let files = make_mock_static(&[("assets/app-ABC123.js", "console.log()")]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/assets/app-ABC123.js")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    assert_eq!(resp.status(), 200);
    // 内容寻址资产不加头：启发式缓存安全且省重验。
    assert!(resp.headers().get(http::header::CACHE_CONTROL).is_none());
}

// （四轮盲审）：`/chat` 与 `/chat/` 直达 standalone chat 壳；
// 旧行为两者都落到 SPA fallback 的 Dashboard index.html。
#[tokio::test]
async fn lo2_chat_without_trailing_slash_serves_chat_shell() {
    let files = make_mock_static(&[
        ("index.html", "<html>DASHBOARD</html>"),
        ("chat/index.html", "<html>CHAT</html>"),
    ]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/chat")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    assert_eq!(resp.status(), 200);
    let ct = resp.headers().get(http::header::CONTENT_TYPE).unwrap();
    assert_eq!(ct.to_str().unwrap(), "text/html; charset=utf-8");
    let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
    assert!(
        std::str::from_utf8(&body).unwrap().contains("CHAT"),
        "/chat 必须服务 chat 壳而不是 Dashboard: {:?}",
        std::str::from_utf8(&body).unwrap()
    );
}

#[tokio::test]
async fn lo2_chat_with_trailing_slash_serves_chat_shell() {
    let files = make_mock_static(&[
        ("index.html", "<html>DASHBOARD</html>"),
        ("chat/index.html", "<html>CHAT</html>"),
    ]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/chat/")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    assert_eq!(resp.status(), 200);
    let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
    assert!(std::str::from_utf8(&body).unwrap().contains("CHAT"));
}

// 更深层 /chat/foo 不劫持（chat 入口无子路径语义）：无扩展名 → SPA fallback
// 到 Dashboard index（与 /models 等仪表盘路由同语义），不服务 chat 壳。
#[tokio::test]
async fn lo2_chat_deeper_path_falls_to_spa_not_chat_shell() {
    let files = make_mock_static(&[
        ("index.html", "<html>DASHBOARD</html>"),
        ("chat/index.html", "<html>CHAT</html>"),
    ]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/chat/foo")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    assert_eq!(resp.status(), 200);
    let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
    assert!(std::str::from_utf8(&body).unwrap().contains("DASHBOARD"));
}

// chat 壳缺失（裁剪构建）时 /chat 不炸：落到 SPA fallback / 404 语义。
#[tokio::test]
async fn lo2_chat_when_shell_missing_falls_through() {
    let files = make_mock_static(&[("index.html", "<html>DASHBOARD</html>")]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/chat")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    assert_eq!(resp.status(), 200);
    let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
    assert!(std::str::from_utf8(&body).unwrap().contains("DASHBOARD"));
}

#[tokio::test]
async fn test_serve_embedded_static_404_for_missing_file_with_extension() {
    let files = make_mock_static(&[]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/missing.png")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn test_serve_embedded_static_404_when_spa_fallback_has_no_index() {
    let files = make_mock_static(&[]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/spa/route")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    assert_eq!(resp.status(), 404);
}

#[tokio::test]
async fn test_serve_embedded_static_exact_match_javascript() {
    let files = make_mock_static(&[("app.js", "console.log()")]);
    let req: axum::extract::Request = axum::http::Request::builder()
        .uri("/app.js")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = serve_embedded_static(files, req).await;
    assert_eq!(resp.status(), 200);
    let ct = resp
        .headers()
        .get(http::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap();
    assert_eq!(ct, "application/javascript; charset=utf-8");
}

// ============================================================
// Router-level embedded static + OPTIONS preflight
// ============================================================

#[tokio::test]
async fn test_build_router_with_embedded_static_files_serves_index() {
    let files = make_mock_static(&[
        ("index.html", "<html>router</html>"),
        ("app.js", "console.log(1)"),
    ]);
    let config = WebServerConfig {
        static_files: Some(files),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let app = server.build_router();

    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .uri("/index.html")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_build_router_embedded_static_spa_fallback() {
    let files = make_mock_static(&[("index.html", "<html>SPA</html>")]);
    let config = WebServerConfig {
        static_files: Some(files),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let app = server.build_router();

    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .uri("/dashboard/users")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    let body = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
    // （反向桥）起，嵌入式 HTML 出站统一注入 `<base href>`（此处
    // 无身份、请求在根路径 → 注入 `href="/"`），SPA fallback 同样走改写。
    assert_eq!(&body[..], b"<html><base href=\"/\">SPA</html>");
}

#[tokio::test]
async fn test_build_router_embedded_static_options_preflight_with_origin() {
    let files = make_mock_static(&[("index.html", "<html>options</html>")]);
    let config = WebServerConfig {
        static_files: Some(files),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let app = server.build_router();

    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .method(http::Method::OPTIONS)
        .uri("/app.js")
        .header(http::header::ORIGIN, "https://example.org")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 204);
    let origin = resp
        .headers()
        .get(http::header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .unwrap();
    assert_eq!(origin.to_str().unwrap(), "https://example.org");
    let methods = resp
        .headers()
        .get(http::header::ACCESS_CONTROL_ALLOW_METHODS)
        .unwrap();
    assert_eq!(methods.to_str().unwrap(), "GET, OPTIONS");
    let vary = resp.headers().get(http::header::VARY).unwrap();
    assert_eq!(vary.to_str().unwrap(), "Origin");
}

#[tokio::test]
async fn test_build_router_embedded_static_options_preflight_without_origin() {
    let files = make_mock_static(&[("index.html", "x")]);
    let config = WebServerConfig {
        static_files: Some(files),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let app = server.build_router();

    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .method(http::Method::OPTIONS)
        .uri("/app.js")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 204);
    let origin = resp
        .headers()
        .get(http::header::ACCESS_CONTROL_ALLOW_ORIGIN)
        .unwrap();
    assert_eq!(origin.to_str().unwrap(), "*");
}

#[tokio::test]
async fn test_build_router_embedded_static_returns_404_for_missing_asset() {
    let files = make_mock_static(&[("index.html", "<html></html>")]);
    let config = WebServerConfig {
        static_files: Some(files),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let app = server.build_router();

    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .uri("/missing.png")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 404);
}

// ============================================================
// Router-level directory static with charset header
// ============================================================

#[tokio::test]
async fn test_build_router_static_dir_html_adds_charset_utf8() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("index.html"),
        "<html><body>héllo wörld</body></html>",
    )
    .unwrap();
    let config = WebServerConfig {
        static_dir: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let app = server.build_router();

    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .uri("/index.html")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    let ct = resp
        .headers()
        .get(http::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(ct.contains("text/html"), "got: {}", ct);
    assert!(ct.contains("charset=utf-8"), "got: {}", ct);
}

#[tokio::test]
async fn test_build_router_static_dir_css_adds_charset_utf8() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("style.css"), "body { color: red; }").unwrap();
    let config = WebServerConfig {
        static_dir: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let app = server.build_router();

    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .uri("/style.css")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    let ct = resp
        .headers()
        .get(http::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(ct.contains("text/css"));
    assert!(ct.contains("charset=utf-8"));
}

#[tokio::test]
async fn test_build_router_static_dir_serves_nested_file() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("assets");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("logo.svg"), "<svg></svg>").unwrap();
    let config = WebServerConfig {
        static_dir: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let app = server.build_router();

    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .uri("/assets/logo.svg")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn test_build_router_static_dir_root_serves_index() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("index.html"), "<html>autoindex</html>").unwrap();
    let config = WebServerConfig {
        static_dir: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let app = server.build_router();

    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .uri("/")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
}

// ============================================================
// SSE stream endpoint
// ============================================================

#[tokio::test]
async fn test_sse_stream_returns_event_stream_content_type() {
    let config = WebServerConfig::default();
    let server = WebServer::new(config);
    let app = server.build_router();

    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .uri("/api/events/stream")
        .body(axum::body::Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    let ct = resp
        .headers()
        .get(http::header::CONTENT_TYPE)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(ct.contains("text/event-stream"), "got: {}", ct);
}

// ============================================================
// WebServer setters and lifecycle
// ============================================================

#[tokio::test]
async fn test_web_server_set_workspace_pathbuf() {
    let dir = tempfile::tempdir().unwrap();
    let config = WebServerConfig::default();
    let mut server = WebServer::new(config);
    server.set_workspace(dir.path().to_path_buf());
    assert_eq!(
        server.config.workspace.as_deref(),
        Some(dir.path().to_str().unwrap())
    );
}

#[test]
fn test_web_server_set_internal_cmd_tx() {
    let config = WebServerConfig::default();
    let mut server = WebServer::new(config);
    let (tx, _rx) = tokio::sync::mpsc::channel::<crate::internal::InternalCommand>(1);
    server.set_internal_cmd_tx(tx);
    assert!(server.internal_cmd_tx.is_some());
}

#[test]
fn test_web_server_set_cluster_log_dir() {
    let config = WebServerConfig::default();
    let mut server = WebServer::new(config);
    server.set_cluster_log_dir("/some/log/dir".to_string());
    assert_eq!(server.cluster_log_dir.as_deref(), Some("/some/log/dir"));
}

#[test]
fn test_web_server_model_base_after_set_with_key() {
    let config = WebServerConfig::default();
    let server = WebServer::new(config);
    server.set_model_info("test-model", "https://api.example.com", true);
    assert_eq!(*server.model_base.lock(), "https://api.example.com");
    assert!(
        server
            .model_has_key
            .load(std::sync::atomic::Ordering::SeqCst)
    );
}

#[test]
fn test_web_server_model_has_key_false_after_set() {
    let config = WebServerConfig::default();
    let server = WebServer::new(config);
    server.set_model_info("test-model", "https://api.example.com", false);
    assert!(
        !server
            .model_has_key
            .load(std::sync::atomic::Ordering::SeqCst)
    );
}

// ============================================================
// start / start_with_shutdown lifecycle
// ============================================================

#[tokio::test]
async fn test_start_invalid_listen_addr_returns_error() {
    let config = WebServerConfig {
        listen_addr: "invalid-address-not-parseable".to_string(),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let result = server.start().await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("invalid listen address"));
}

#[tokio::test]
async fn test_start_with_shutdown_invalid_listen_addr_returns_error() {
    let config = WebServerConfig {
        listen_addr: "not a valid addr".to_string(),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let (_tx, rx) = tokio::sync::broadcast::channel::<()>(1);
    let result = server.start_with_shutdown(rx, None).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("invalid listen address"));
}

#[tokio::test]
async fn test_start_with_shutdown_immediate_signal_succeeds() {
    let config = WebServerConfig {
        listen_addr: "127.0.0.1:0".to_string(),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let (tx, rx) = tokio::sync::broadcast::channel::<()>(1);
    let (bound_tx, bound_rx) = tokio::sync::oneshot::channel();
    let _ = tx.send(());

    let result = server.start_with_shutdown(rx, Some(bound_tx)).await;
    assert!(result.is_ok());
    let actual_addr = tokio::time::timeout(Duration::from_secs(2), bound_rx).await;
    assert!(actual_addr.is_ok());
    let addr = actual_addr.unwrap().unwrap();
    assert!(addr.is_ipv4());
}

#[tokio::test]
async fn test_start_with_shutdown_without_bound_tx_succeeds() {
    let config = WebServerConfig {
        listen_addr: "127.0.0.1:0".to_string(),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let (tx, rx) = tokio::sync::broadcast::channel::<()>(1);
    let _ = tx.send(());

    let result = server.start_with_shutdown(rx, None).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_start_with_shutdown_binds_and_serves_until_signal() {
    let config = WebServerConfig {
        listen_addr: "127.0.0.1:0".to_string(),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let (tx, rx) = tokio::sync::broadcast::channel::<()>(1);

    let handle = tokio::spawn(async move { server.start_with_shutdown(rx, None).await });

    tokio::time::sleep(Duration::from_millis(200)).await;
    let _ = tx.send(());
    let result = tokio::time::timeout(Duration::from_secs(5), handle).await;
    assert!(result.is_ok());
    let inner = result.unwrap();
    assert!(inner.is_ok());
}

#[tokio::test]
async fn test_start_with_shutdown_resets_running_and_releases_listener() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let config = WebServerConfig {
        listen_addr: "127.0.0.1:0".to_string(),
        ..Default::default()
    };
    let server = Arc::new(WebServer::new(config));
    let (tx, rx) = tokio::sync::broadcast::channel::<()>(1);
    let (bound_tx, bound_rx) = tokio::sync::oneshot::channel();

    let srv = Arc::clone(&server);
    let handle = tokio::spawn(async move { srv.start_with_shutdown(rx, Some(bound_tx)).await });

    let addr = tokio::time::timeout(Duration::from_secs(3), bound_rx)
        .await
        .expect("bound_rx timeout")
        .expect("bound_rx dropped");
    assert!(
        server.is_running(),
        "server should report running=true while serving"
    );

    // Send a real HTTP request to confirm axum::serve is active.
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect to running web server");
    stream
        .write_all(b"GET /api/status HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .expect("write HTTP request");
    let mut buf = vec![0u8; 256];
    let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut buf))
        .await
        .expect("read response timeout")
        .expect("read response");
    assert!(n > 0, "expected non-empty HTTP response");
    drop(stream);

    let _ = tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(5), handle)
        .await
        .expect("graceful shutdown timeout")
        .expect("task join")
        .expect("server returned error");

    assert!(
        !server.is_running(),
        "ServerBackgroundGuard must reset running=false on graceful shutdown"
    );
    assert!(
        tokio::net::TcpStream::connect(addr).await.is_err(),
        "listener should be closed after graceful shutdown"
    );
}

#[tokio::test]
async fn test_start_with_shutdown_abort_resets_running_via_drop_guard() {
    let config = WebServerConfig {
        listen_addr: "127.0.0.1:0".to_string(),
        ..Default::default()
    };
    let server = Arc::new(WebServer::new(config));
    let (_tx, rx) = tokio::sync::broadcast::channel::<()>(1);
    let (bound_tx, bound_rx) = tokio::sync::oneshot::channel();

    let srv = Arc::clone(&server);
    let handle = tokio::spawn(async move { srv.start_with_shutdown(rx, Some(bound_tx)).await });

    let _addr = tokio::time::timeout(Duration::from_secs(3), bound_rx)
        .await
        .expect("bound_rx timeout")
        .expect("bound_rx dropped");
    assert!(server.is_running());

    handle.abort();
    let _ = handle.await;

    assert!(
        !server.is_running(),
        "ServerBackgroundGuard::drop must reset running=false even on task abort"
    );
}

#[tokio::test]
async fn test_start_with_shutdown_invalid_addr_keeps_running_false() {
    let config = WebServerConfig {
        listen_addr: "definitely-not-an-addr".to_string(),
        ..Default::default()
    };
    let server = WebServer::new(config);
    let (_tx, rx) = tokio::sync::broadcast::channel::<()>(1);
    assert!(server.start_with_shutdown(rx, None).await.is_err());
    assert!(
        !server.is_running(),
        "invalid listen addr must not leave running=true or leak status loop"
    );
}

// ============================================================
// dispatch_outbound
// ============================================================

fn make_outbound(
    channel: &str,
    chat_id: &str,
    content: &str,
    message_type: &str,
) -> nemesis_types::channel::OutboundMessage {
    nemesis_types::channel::OutboundMessage {
        channel: channel.to_string(),
        chat_id: chat_id.to_string(),
        content: content.to_string(),
        message_type: message_type.to_string(),
        meta: Default::default(),
    }
}

/// dispatch_outbound 循环订阅握手：反复发哨兵到真实会话直到收到帧（=
/// broadcast 订阅确认——tokio broadcast 只投订阅之后的消息，先 publish
/// 再 spawn 必被 publish_outbound 以零接收者丢弃），随后排空多发出去的
/// 残余握手帧，给调用方一个干净帧位。
async fn confirm_dispatch_subscription(
    bus: &Arc<MessageBus>,
    rx: &mut tokio::sync::mpsc::Receiver<Vec<u8>>,
    session_id: &str,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(
            Instant::now() < deadline,
            "dispatch_outbound never subscribed to the outbound bus"
        );
        bus.publish_outbound(make_outbound(
            "web",
            &format!("web:{session_id}"),
            "handshake",
            "",
        ));
        if let Ok(frame) = tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
            let parsed: serde_json::Value =
                serde_json::from_slice(&frame.expect("send queue closed unexpectedly"))
                    .expect("sentinel frame is valid JSON");
            assert_eq!(parsed["data"]["content"], "handshake");
            while rx.try_recv().is_ok() {}
            return;
        }
    }
}

/// 等待并校验尾哨兵帧：dispatch 单消费者按序处理，尾哨兵到达 = 其前的
/// 被测消息已被消费且循环健在（被测分支 panic → 尾哨兵永不到达 → 超时红）。
/// 排空后仍可能迟到握手帧（在途），逐帧消费并跳过，只认 final。
async fn wait_for_final_sentinel(rx: &mut tokio::sync::mpsc::Receiver<Vec<u8>>, context: &str) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let remain = deadline.saturating_duration_since(Instant::now());
        let frame = tokio::time::timeout(remain, rx.recv())
            .await
            .unwrap_or_else(|_| {
                panic!("{context}: final sentinel never arrived (dispatch loop died or stalled)")
            })
            .expect("send queue closed unexpectedly");
        let parsed: serde_json::Value =
            serde_json::from_slice(&frame).expect("sentinel frame is valid JSON");
        match parsed["data"]["content"].as_str() {
            Some("final") => return,
            // 迟到的握手帧（排空后在途），跳过继续等。
            Some("handshake") => continue,
            other => panic!("{context}: unexpected frame content: {other:?}"),
        }
    }
}

#[tokio::test]
async fn test_dispatch_outbound_filters_non_web_channel() {
    use crate::websocket_handler::SendQueue;
    let bus = Arc::new(MessageBus::new());
    let session_manager = Arc::new(SessionManager::with_default_timeout());
    let session = session_manager.create_session();
    let (queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    session_manager.set_send_queue(&session.id, Arc::new(queue));

    // dispatch 先 spawn（subscribe 在任务内发生），再确认订阅，最后才发
    // 被测消息——旧版先 publish 后 spawn，消息必然被丢，测试三重空转。
    let handle = {
        let bus = Arc::clone(&bus);
        let sm = Arc::clone(&session_manager);
        tokio::spawn(async move { dispatch_outbound(bus, sm).await })
    };
    confirm_dispatch_subscription(&bus, &mut rx, &session.id).await;

    // 被测消息：非 web 通道 → continue 跳过。
    bus.publish_outbound(make_outbound("telegram", "telegram:123", "ignored", ""));

    // 尾哨兵到达 = telegram 消息被过滤且循环健在。
    bus.publish_outbound(make_outbound(
        "web",
        &format!("web:{}", session.id),
        "final",
        "",
    ));
    wait_for_final_sentinel(&mut rx, "non-web message filtered").await;

    assert!(
        !handle.is_finished(),
        "dispatch task exited (panic?) while processing the non-web message"
    );
    handle.abort();
}

#[tokio::test]
async fn test_dispatch_outbound_invalid_chat_id_format_skipped_without_breaking_loop() {
    use crate::websocket_handler::SendQueue;
    let bus = Arc::new(MessageBus::new());
    let session_manager = Arc::new(SessionManager::with_default_timeout());
    let session = session_manager.create_session();
    let (queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    session_manager.set_send_queue(&session.id, Arc::new(queue));

    let handle = {
        let bus = Arc::clone(&bus);
        let sm = Arc::clone(&session_manager);
        tokio::spawn(async move { dispatch_outbound(bus, sm).await })
    };
    confirm_dispatch_subscription(&bus, &mut rx, &session.id).await;

    // 被测消息：web 通道但 chat_id 缺 "web:" 前缀 → warn + continue。
    //（warn 本体走 tracing，不在此断言；这里验的是跳过不炸循环。）
    bus.publish_outbound(make_outbound("web", "invalid-format", "test", ""));

    bus.publish_outbound(make_outbound(
        "web",
        &format!("web:{}", session.id),
        "final",
        "",
    ));
    wait_for_final_sentinel(&mut rx, "invalid chat_id skipped").await;

    assert!(
        !handle.is_finished(),
        "dispatch task exited (panic?) while processing the invalid chat_id"
    );
    handle.abort();
}

#[tokio::test]
async fn test_dispatch_outbound_routes_to_nonexistent_session() {
    use crate::websocket_handler::SendQueue;
    let bus = Arc::new(MessageBus::new());
    let session_manager = Arc::new(SessionManager::with_default_timeout());
    let session = session_manager.create_session();
    let (queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    session_manager.set_send_queue(&session.id, Arc::new(queue));

    let handle = {
        let bus = Arc::clone(&bus);
        let sm = Arc::clone(&session_manager);
        tokio::spawn(async move { dispatch_outbound(bus, sm).await })
    };
    confirm_dispatch_subscription(&bus, &mut rx, &session.id).await;

    // 被测消息：路由到不存在的会话 → send_to_session 失败，循环继续。
    bus.publish_outbound(make_outbound("web", "web:nonexistent-session", "hello", ""));

    bus.publish_outbound(make_outbound(
        "web",
        &format!("web:{}", session.id),
        "final",
        "",
    ));
    wait_for_final_sentinel(&mut rx, "nonexistent-session routing").await;

    assert!(
        !handle.is_finished(),
        "dispatch task exited (panic?) while routing to a nonexistent session"
    );
    handle.abort();
}

#[tokio::test]
async fn test_dispatch_outbound_routes_history_message_to_nonexistent_session() {
    use crate::websocket_handler::SendQueue;
    let bus = Arc::new(MessageBus::new());
    let session_manager = Arc::new(SessionManager::with_default_timeout());
    let session = session_manager.create_session();
    let (queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    session_manager.set_send_queue(&session.id, Arc::new(queue));

    let handle = {
        let bus = Arc::clone(&bus);
        let sm = Arc::clone(&session_manager);
        tokio::spawn(async move { dispatch_outbound(bus, sm).await })
    };
    confirm_dispatch_subscription(&bus, &mut rx, &session.id).await;

    // 被测消息：history 路由分支 → send_history_to_session 对不存在会话
    // 失败，循环继续。
    bus.publish_outbound(make_outbound("web", "web:nonexistent", "{}", "history"));

    bus.publish_outbound(make_outbound(
        "web",
        &format!("web:{}", session.id),
        "final",
        "",
    ));
    wait_for_final_sentinel(&mut rx, "history-to-nonexistent routing").await;

    assert!(
        !handle.is_finished(),
        "dispatch task exited (panic?) while routing a history message"
    );
    handle.abort();
}

// ============================================================
// send_to_session / send_history_to_session success path
// ============================================================

#[tokio::test]
async fn test_send_to_session_with_active_queue_succeeds() {
    use crate::websocket_handler::SendQueue;
    let mgr = Arc::new(SessionManager::with_default_timeout());
    let session = mgr.create_session();

    let (queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    let queue = Arc::new(queue);
    mgr.set_send_queue(&session.id, queue);

    let send_result = send_to_session(
        &mgr,
        &session.id,
        "assistant",
        "hello world",
        None,
        None,
        None,
        None,
        None,
    )
    .await;
    assert!(send_result.is_ok());

    let received = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await;
    assert!(received.is_ok());
    let bytes = received.unwrap().unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["module"], "chat");
    assert_eq!(parsed["cmd"], "receive");
    assert_eq!(parsed["data"]["role"], "assistant");
    assert_eq!(parsed["data"]["content"], "hello world");
}

/// Badge pipeline: send_to_session must include `model` in the WS `receive`
/// frame when provided, and omit it when None (so legacy/badge-less messages
/// stay byte-identical).
#[tokio::test]
async fn test_send_to_session_includes_model_badge() {
    use crate::websocket_handler::SendQueue;
    let mgr = Arc::new(SessionManager::with_default_timeout());
    let session = mgr.create_session();

    let (queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    let queue = Arc::new(queue);
    mgr.set_send_queue(&session.id, queue);

    // With a model badge.
    send_to_session(
        &mgr,
        &session.id,
        "assistant",
        "badged reply",
        Some("deepseek/deepseek-v4-flash"),
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let bytes = tokio::time::timeout(Duration::from_millis(500), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["cmd"], "receive");
    assert_eq!(parsed["data"]["model"], "deepseek/deepseek-v4-flash");

    // Without a model badge → field absent (badge-less messages unchanged).
    send_to_session(
        &mgr,
        &session.id,
        "assistant",
        "plain reply",
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let bytes2 = tokio::time::timeout(Duration::from_millis(500), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let parsed2: serde_json::Value = serde_json::from_slice(&bytes2).unwrap();
    assert!(
        parsed2["data"].get("model").is_none(),
        "None model must omit the field, not serialize null"
    );

    // 集群续行归属：带 source_node → 帧带节点键（前端渲染
    // 「节点 X」徽章）；不带 → 字段缺席（非集群回复与历史行为逐字节一致）。
    send_to_session(
        &mgr,
        &session.id,
        "assistant",
        "node reply",
        None,
        None,
        Some("node-b"),
        None,
        None,
    )
    .await
    .unwrap();
    let bytes3 = tokio::time::timeout(Duration::from_millis(500), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let parsed3: serde_json::Value = serde_json::from_slice(&bytes3).unwrap();
    assert_eq!(parsed3["data"]["source_node"], "node-b");

    send_to_session(
        &mgr,
        &session.id,
        "assistant",
        "plain reply",
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let bytes4 = tokio::time::timeout(Duration::from_millis(500), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let parsed4: serde_json::Value = serde_json::from_slice(&bytes4).unwrap();
    assert!(
        parsed4["data"].get("source_node").is_none(),
        "None source_node must omit the field, not serialize null"
    );
}

/// receive 帧必须带 agent 会话 id（session_key 前缀还原），前端据此
/// 过滤异会话晚到帧（跨组切换不串台）；无 session_key → 字段缺席（legacy
/// 兼容，前端保持接受）。
#[tokio::test]
async fn test_send_to_session_stamps_agent_session_id() {
    use crate::websocket_handler::SendQueue;
    let mgr = Arc::new(SessionManager::with_default_timeout());
    let session = mgr.create_session();

    let (queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    let queue = Arc::new(queue);
    mgr.set_send_queue(&session.id, queue);

    // web 形态 session_key → 帧带还原出的会话 id。
    send_to_session(
        &mgr,
        &session.id,
        "assistant",
        "stamped reply",
        None,
        Some("agent:main:session:abc-123"),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let bytes = tokio::time::timeout(Duration::from_millis(500), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["data"]["session_id"], "abc-123");

    // 无 session_key → 字段缺席（不序列化 null）。
    send_to_session(
        &mgr,
        &session.id,
        "assistant",
        "plain reply",
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let bytes2 = tokio::time::timeout(Duration::from_millis(500), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let parsed2: serde_json::Value = serde_json::from_slice(&bytes2).unwrap();
    assert!(
        parsed2["data"].get("session_id").is_none(),
        "None session_key must omit the field, not serialize null"
    );
}

/// 行号锚漂移根修（2026-11-11）：send_to_session 的 occupies 尾参必须
/// 落帧键 `data.occupies`（Some(true)/Some(false) 如实出现），None 缺席
/// ——补拉与实时对同一 jsonl 锚算出同一个数；无键帧走前端旧规则。
#[tokio::test]
async fn test_send_to_session_emits_occupies_frame_key() {
    use crate::websocket_handler::SendQueue;
    let mgr = Arc::new(SessionManager::with_default_timeout());
    let session = mgr.create_session();

    let (queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    let queue = Arc::new(queue);
    mgr.set_send_queue(&session.id, queue);

    // Some(true)（落盘 system 注记）与 Some(false)（瞬态回执）→ 键如实出现。
    send_to_session(
        &mgr,
        &session.id,
        "system",
        "[自动压缩] 已折叠…",
        None,
        None,
        None,
        None,
        Some(true),
    )
    .await
    .unwrap();
    let bytes = tokio::time::timeout(Duration::from_millis(500), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["data"]["occupies"], true);

    send_to_session(
        &mgr,
        &session.id,
        "assistant",
        "⏳ 正在处理上一条…",
        None,
        None,
        None,
        None,
        Some(false),
    )
    .await
    .unwrap();
    let bytes2 = tokio::time::timeout(Duration::from_millis(500), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let parsed2: serde_json::Value = serde_json::from_slice(&bytes2).unwrap();
    assert_eq!(parsed2["data"]["occupies"], false);

    // None → 键缺席（旧行为逐字节一致，不序列化 null）。
    send_to_session(
        &mgr,
        &session.id,
        "assistant",
        "plain reply",
        None,
        None,
        None,
        None,
        None,
    )
    .await
    .unwrap();
    let bytes3 = tokio::time::timeout(Duration::from_millis(500), rx.recv())
        .await
        .unwrap()
        .unwrap();
    let parsed3: serde_json::Value = serde_json::from_slice(&bytes3).unwrap();
    assert!(
        parsed3["data"].get("occupies").is_none(),
        "None occupies must omit the field, not serialize null"
    );
}

/// Bug fix: a web inbound with NO session_id (the default conversation) must
/// map to `agent:main:session:legacy` so it shows up in the session list
/// (sessions.list filters on `agent_main_session_*`). `process_messages` is
/// the single web inbound chokepoint, so this covers every Dashboard WS msg.
/// Formerly fell back to `web:{chat_id}` → route-resolved to `agent:main:main`
/// → invisible in the session list.
#[tokio::test]
async fn test_process_messages_default_web_session_is_legacy() {
    use crate::websocket_handler::IncomingMessage;
    use nemesis_bus::MessageBus;
    use std::collections::HashMap;
    use tokio::sync::mpsc;

    let (tx, rx) = mpsc::unbounded_channel::<IncomingMessage>();
    let bus = Arc::new(MessageBus::new());
    let mut sub = bus.subscribe_inbound();
    let bus_clone = bus.clone();
    tokio::spawn(async move {
        super::process_messages(rx, bus_clone).await;
    });

    // No session_id in metadata → the default conversation.
    let inc = IncomingMessage {
        session_id: "s".to_string(),
        sender_id: "u".to_string(),
        chat_id: "web:abc".to_string(),
        content: "hi".to_string(),
        metadata: HashMap::new(),
        voice_playback: None,
        media: Vec::new(),
    };
    tx.send(inc).unwrap();
    drop(tx); // let process_messages drain and exit

    let inbound = tokio::time::timeout(Duration::from_millis(1000), sub.recv())
        .await
        .expect("timed out waiting for inbound")
        .expect("inbound channel closed");
    assert_eq!(
        inbound.session_key, "agent:main:session:legacy",
        "default web conversation must use the legacy session key (appears in list)"
    );
}

#[tokio::test]
async fn test_send_history_to_session_with_active_queue_succeeds() {
    use crate::websocket_handler::SendQueue;
    let mgr = Arc::new(SessionManager::with_default_timeout());
    let session = mgr.create_session();
    let (queue, mut rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    let queue = Arc::new(queue);
    mgr.set_send_queue(&session.id, queue);

    let history = r#"{"messages":[{"role":"user","content":"hi"}]}"#;
    let result = send_history_to_session(&mgr, &session.id, history).await;
    assert!(result.is_ok());

    let received = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await;
    assert!(received.is_ok());
    let bytes = received.unwrap().unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(parsed["cmd"], "history");
}

// ============================================================
// process_messages with voice_playback
// ============================================================

#[tokio::test]
async fn test_process_messages_preserves_voice_playback_some() {
    let bus = Arc::new(MessageBus::new());
    let mut rx = bus.subscribe_inbound();
    let (tx, proc_rx) = mpsc::unbounded_channel();

    tx.send(crate::websocket_handler::IncomingMessage {
        session_id: "s1".to_string(),
        sender_id: "web:s1".to_string(),
        chat_id: "web:s1".to_string(),
        content: "speak this".to_string(),
        metadata: HashMap::new(),
        voice_playback: Some(true),
        media: Vec::new(),
    })
    .unwrap();
    drop(tx);

    process_messages(proc_rx, bus).await;

    let msg = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await;
    assert!(msg.is_ok());
    let inbound = msg.unwrap().unwrap();
    assert_eq!(inbound.voice_playback, Some(true));
    // No session_id → default "legacy" conversation key (was `web:{chat_id}`
    // before the session-list-visibility fix).
    assert_eq!(inbound.session_key, "agent:main:session:legacy");
}

#[tokio::test]
async fn test_process_messages_no_voice_playback_keeps_none() {
    let bus = Arc::new(MessageBus::new());
    let mut rx = bus.subscribe_inbound();
    let (tx, proc_rx) = mpsc::unbounded_channel();

    tx.send(crate::websocket_handler::IncomingMessage {
        session_id: "s1".to_string(),
        sender_id: "web:s1".to_string(),
        chat_id: "web:s1".to_string(),
        content: "no voice".to_string(),
        metadata: HashMap::new(),
        voice_playback: None,
        media: Vec::new(),
    })
    .unwrap();
    drop(tx);

    process_messages(proc_rx, bus).await;

    let msg = tokio::time::timeout(Duration::from_millis(500), rx.recv()).await;
    let inbound = msg.unwrap().unwrap();
    assert_eq!(inbound.voice_playback, None);
    assert_eq!(inbound.correlation_id, "");
    assert!(inbound.media.is_empty());
}

// ============================================================
// DirectoryStaticFiles with non-canonicalizable base
// ============================================================

#[test]
fn test_directory_static_files_non_canonicalizable_base_get_file() {
    let provider = DirectoryStaticFiles::new("/this/does/not/exist/at/all");
    assert!(provider.get_file("anything.txt").is_none());
}

#[test]
fn test_directory_static_files_non_canonicalizable_base_list_files() {
    let provider = DirectoryStaticFiles::new("/this/does/not/exist/at/all");
    let files = provider.list_files();
    assert!(files.is_empty());
}

// ============================================================
// WebServerConfig Debug formatting
// ============================================================

#[test]
fn test_config_debug_includes_all_fields() {
    let config = WebServerConfig {
        listen_addr: "127.0.0.1:9999".to_string(),
        auth_token: "tok".to_string(),
        cors_origins: vec!["https://test".to_string()],
        cors_allow_all: false,
        ws_path: "/ws".to_string(),
        workspace: Some("/work".to_string()),
        home: Some("/home".to_string()),
        version: "v9".to_string(),
        static_dir: Some("/stat".to_string()),
        static_files: None,
        index_file: "main.html".to_string(),
    };
    let s = format!("{:?}", config);
    assert!(s.contains("listen_addr"));
    assert!(s.contains("127.0.0.1:9999"));
    // SEC-002：auth_token 必须脱敏——字段名在、真实值不在。
    // 注意不能裸断言 !contains("tok")：字段名 auth_token 本身含 "tok" 子串，
    // 断言值形态。
    assert!(s.contains("auth_token"));
    assert!(s.contains("<redacted>"));
    assert!(!s.contains("\"tok\""));
    assert!(s.contains("ws_path"));
    assert!(s.contains("/ws"));
    assert!(s.contains("workspace"));
    assert!(s.contains("/work"));
    assert!(s.contains("home"));
    assert!(s.contains("/home"));
    assert!(s.contains("version"));
    assert!(s.contains("v9"));
    assert!(s.contains("index_file"));
    assert!(s.contains("main.html"));
}

#[test]
fn test_config_debug_with_static_files_some_shows_ellipsis() {
    let files: Arc<dyn StaticFiles> = make_mock_static(&[("x", "y")]);
    let config = WebServerConfig {
        static_files: Some(files),
        ..Default::default()
    };
    let s = format!("{:?}", config);
    assert!(s.contains("static_files"));
}

// ============================================================
// resolve_static_dir edge cases
// ============================================================

#[test]
fn test_resolve_static_dir_explicit_is_file_not_dir_returns_none_or_other() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("not_a_dir.txt");
    std::fs::write(&file_path, "content").unwrap();
    let result = resolve_static_dir(Some(file_path.to_str().unwrap()), None);
    if let Some(p) = result {
        assert!(!p.ends_with("not_a_dir.txt"));
    }
}

#[test]
fn test_resolve_static_dir_workspace_missing_static_subdir() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_string_lossy().to_string();
    let result = resolve_static_dir(None, Some(&ws));
    if let Some(p) = &result {
        assert!(!p.contains(&ws) || p.contains("static"));
    }
}

// ============================================================
// handle_health with workspace
// ============================================================

#[tokio::test]
async fn test_handle_health_includes_running_and_sessions_reflects_state() {
    let state = Arc::new(crate::api_handlers::AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(7)),
        workspace: None,
        home: None,
        version: "1.0.0".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(crate::events::EventHub::new()),
        running: Arc::new(AtomicBool::new(false)),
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
    });
    let resp = handle_health(AxumState(state)).await;
    let json = resp.0;
    assert_eq!(json["status"], "ok");
    assert_eq!(json["running"], false);
    assert_eq!(json["sessions"], 7);
}

// ============================================================
// 覆盖率：WebServer 全部 setter 一次扫过。
// 这些是 gateway 装配线的注入点（每个一行 Arc 赋值），单测钉
// 「可装配 + 字段真的进去」——用 build_router 成功作为装配完整信号。
// ============================================================

#[tokio::test]
async fn webserver_all_setters_assemble() {
    let dir = tempfile::tempdir().unwrap();
    let config = WebServerConfig {
        listen_addr: "127.0.0.1:0".to_string(),
        auth_token: String::new(),
        cors_origins: vec![],
        cors_allow_all: false,
        ws_path: "/ws".to_string(),
        workspace: None,
        home: None,
        version: String::new(),
        static_dir: None,
        static_files: None,
        index_file: "index.html".to_string(),
    };
    let mut server = WebServer::new(config);

    // streaming provider（SSE chat 用）
    server.set_streaming_provider(std::sync::Arc::new(
        nemesis_providers::http_provider::HttpProvider::new(
            nemesis_providers::http_provider::HttpProviderConfig {
                stream_mode: String::new(),
                name: "t".to_string(),
                base_url: "http://127.0.0.1:9".to_string(),
                api_key: "k".to_string(),
                default_model: "m".to_string(),
                timeout_secs: 5,
                headers: std::collections::HashMap::new(),
                proxy: None,
                preserve_prefix: false,
                extra_body: serde_json::Value::Null,
            },
        ),
    ));

    // agent service（start/stop 控制）+ cluster service（生命周期）
    struct NoopSvc;
    #[async_trait::async_trait]
    impl nemesis_services::bot_service::AgentLoopService for NoopSvc {}
    impl nemesis_services::bot_service::LifecycleService for NoopSvc {
        fn start(&self) -> Result<(), String> {
            Ok(())
        }
        fn stop(&self) -> Result<(), String> {
            Ok(())
        }
        fn is_running(&self) -> bool {
            false
        }
    }
    let svc: std::sync::Arc<NoopSvc> = std::sync::Arc::new(NoopSvc);
    server.set_agent_service(svc.clone());
    server.set_cluster_service(svc);

    // data store（usage 统计，真实 SQLite 落 tempdir）
    let store = nemesis_data::DataStore::open(&dir.path().join("usage.db")).unwrap();
    server.set_data_store(std::sync::Arc::new(store));

    #[cfg(feature = "memory")]
    server.set_memory_manager(std::sync::Arc::new(
        nemesis_memory::manager::MemoryManager::new(&nemesis_memory::manager::Config::new(
            dir.path().join("mem"),
        )),
    ));

    #[cfg(feature = "forge")]
    server.set_forge(std::sync::Arc::new(nemesis_forge::forge::Forge::new(
        <nemesis_forge::config::ForgeConfig as Default>::default(),
        dir.path().to_path_buf(),
    )));

    // agent loop（运行时换 provider 用）
    struct NoopProvider;
    #[async_trait::async_trait]
    impl nemesis_agent::r#loop::LlmProvider for NoopProvider {
        async fn chat(
            &self,
            _: &str,
            _: Vec<nemesis_agent::r#loop::LlmMessage>,
            _: Option<nemesis_agent::types::ChatOptions>,
            _: Vec<nemesis_agent::types::ToolDefinition>,
        ) -> Result<nemesis_agent::r#loop::LlmResponse, String> {
            Ok(nemesis_agent::r#loop::LlmResponse {
                finish_reason: None,
                escalated_to: None,
                content: String::new(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                usage: None,
                raw_request_body: None,
                raw_response_body: None,
            })
        }
    }
    let al = nemesis_agent::r#loop::AgentLoop::new(
        Box::new(NoopProvider),
        nemesis_agent::types::AgentConfig::default(),
    );
    server.set_agent_loop(std::sync::Arc::new(parking_lot::RwLock::new(Some(
        std::sync::Arc::new(al),
    ))));

    #[cfg(feature = "cluster")]
    server.set_cluster(std::sync::Arc::new(
        nemesis_cluster::cluster::Cluster::with_workspace(
            nemesis_cluster::types::ClusterConfig::default(),
            dir.path().to_path_buf(),
        ),
    ));

    server.set_cluster_log_dir(
        dir.path()
            .join("cluster_logs")
            .to_string_lossy()
            .to_string(),
    );

    #[cfg(feature = "workflow")]
    {
        struct NullWfProvider;
        #[async_trait::async_trait]
        impl nemesis_providers::router::LLMProvider for NullWfProvider {
            async fn chat(
                &self,
                _: &[nemesis_providers::types::Message],
                _: &[nemesis_providers::types::ToolDefinition],
                _: &str,
                _: &nemesis_providers::types::ChatOptions,
            ) -> Result<
                nemesis_providers::types::LLMResponse,
                nemesis_providers::failover::FailoverError,
            > {
                Ok(nemesis_providers::types::LLMResponse {
                    content: "stub".to_string(),
                    tool_calls: Vec::new(),
                    finish_reason: "stop".to_string(),
                    usage: None,
                    reasoning_content: None,
                    extra: std::collections::HashMap::new(),
                    raw_request_body: None,
                    raw_response_body: None,
                })
            }
            fn default_model(&self) -> &str {
                "stub"
            }
            fn name(&self) -> &str {
                "null"
            }
        }
        let engine = nemesis_workflow::engine::WorkflowEngine::new_integrated(
            std::sync::Arc::new(NullWfProvider),
            std::sync::Arc::new(nemesis_tools::registry::ToolRegistry::new()),
            None,
        );
        server.set_workflow_engine(engine);
        server.set_chat_secret_store(std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ));
    }

    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    server.set_internal_cmd_tx(tx);
    server.set_estop(std::sync::Arc::new(nemesis_agent::estop::EstopState::new()));
    server.set_cron(std::sync::Arc::new(std::sync::Mutex::new(
        nemesis_cron::CronService::new(dir.path().join("cron.json").to_string_lossy().as_ref()),
    )));
    server.set_conv_router(std::sync::Arc::new(crate::conv_router::ConvRouter::new()));

    // 全部 setter 后 router 仍能装配（字段类型一致性信号）。
    let _router = server.build_router();
}

// ============================================================
// 补全：user 行入环 + 发起连接回声帧
//
// 此前 user 行只落 chat_log（loop.rs turn 开始时）与发送方本地视图，环形
// 补拉窗口里没有它——多端（第二标签）落后信号走增量 sync 拉不到，游标
// 短路修掉无谓全量刷新后更无到达路径（真机 F 剧本）。入站咽喉点
// process_messages_with_router 现在 record + 回声（Some(session_manager)
// 时）。
// ============================================================

#[tokio::test]
async fn test_process_messages_records_user_row_and_echoes_to_sender() {
    use crate::websocket_handler::SendQueue;
    use nemesis_bus::MessageBus;
    use tokio::sync::mpsc;

    let mgr = Arc::new(SessionManager::with_default_timeout());
    let session = mgr.create_session();
    // 回声走可丢通道（BUG：qrx 须绑 lo 位；绑 hi 位时回声帧
    // 落 lo，而 hi 随 mgr 析构关闭 → recv 恒 None，正向断言必炸）。
    let (queue, _hi_rx, mut qrx, _done_tx) = SendQueue::test_channels(16);
    mgr.set_send_queue(&session.id, Arc::new(queue));

    let bus = Arc::new(MessageBus::new());
    let mut inbound_sub = bus.subscribe_inbound();
    let (tx, proc_rx) = mpsc::unbounded_channel();

    // unique 会话 id：SESSION_LOGS 是进程级全局表，互不可见防串扰。
    let conv_id = format!("p8-echo-{}", std::process::id());
    let mut metadata = HashMap::new();
    metadata.insert("session_id".to_string(), conv_id.clone());
    tx.send(crate::websocket_handler::IncomingMessage {
        session_id: session.id.clone(),
        sender_id: "web:x".to_string(),
        chat_id: format!("web:{}", session.id),
        content: "echo me".to_string(),
        metadata,
        voice_playback: None,
        media: Vec::new(),
    })
    .unwrap();
    drop(tx);

    process_messages_with_router(proc_rx, bus, None, Some(mgr), None).await;

    // ① user 行入环（与 chat 行/工具事件同键空间同 seq 序列）。
    let key = format!("agent:main:session:{conv_id}");
    let (events, gap) = crate::chat_event_log::replay_after(&key, 0);
    assert!(!gap);
    assert_eq!(events.len(), 1, "user 行必须入环（补拉窗口可见）");
    assert_eq!(events[0].role, "user");
    assert_eq!(events[0].content, "echo me");
    assert_eq!(events[0].seq, 1);

    // ② 回声帧推送到发起连接：receive 形态、带 seq 与裸 sid（前端游标
    // 推进 + 尾行同文去重靠它）。
    let bytes = tokio::time::timeout(Duration::from_millis(1000), qrx.recv())
        .await
        .expect("回声帧超时")
        .expect("回声队列关闭");
    let frame: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(frame["cmd"], "receive");
    assert_eq!(frame["data"]["role"], "user");
    assert_eq!(frame["data"]["content"], "echo me");
    assert_eq!(frame["data"]["seq"], 1);
    assert_eq!(frame["data"]["session_id"], conv_id);

    // 入站消息照常进 bus（record/回声不截断主链路）。
    let inbound = tokio::time::timeout(Duration::from_millis(1000), inbound_sub.recv())
        .await
        .expect("inbound 超时")
        .expect("inbound 关闭");
    assert_eq!(inbound.session_key, key);
}

#[tokio::test]
async fn test_process_messages_empty_content_skips_record_and_echo() {
    use crate::websocket_handler::SendQueue;
    use nemesis_bus::MessageBus;
    use tokio::sync::mpsc;

    let mgr = Arc::new(SessionManager::with_default_timeout());
    let session = mgr.create_session();
    // 负向断言须观测 lo 位（回声真实去向）；绑 hi 位则恒过，测不出回归。
    let (queue, _hi_rx, mut qrx, _done_tx) = SendQueue::test_channels(16);
    mgr.set_send_queue(&session.id, Arc::new(queue));

    let bus = Arc::new(MessageBus::new());
    let mut inbound_sub = bus.subscribe_inbound();
    let (tx, proc_rx) = mpsc::unbounded_channel();

    // 纯图消息（content 空、带 media）→ 不入环不回声（前端本地占位已渲染，
    // 历史恢复走 chat_log 全量）；主链路照常。
    let conv_id = format!("p8-img-{}", std::process::id());
    let mut metadata = HashMap::new();
    metadata.insert("session_id".to_string(), conv_id.clone());
    tx.send(crate::websocket_handler::IncomingMessage {
        session_id: session.id.clone(),
        sender_id: "web:x".to_string(),
        chat_id: format!("web:{}", session.id),
        content: String::new(),
        metadata,
        voice_playback: None,
        media: Vec::new(),
    })
    .unwrap();
    drop(tx);

    process_messages_with_router(proc_rx, bus, None, Some(mgr), None).await;

    let key = format!("agent:main:session:{conv_id}");
    let (events, gap) = crate::chat_event_log::replay_after(&key, 0);
    assert!(!gap);
    assert!(events.is_empty(), "纯图消息不入环");

    // 回声队列必须为空：recv 立即返回 None（tx 已 drop、无消息入队）。
    let echoed = qrx.try_recv().is_ok();
    assert!(!echoed, "纯图消息不回声");

    // 主链路照常：inbound 仍到 bus。
    let inbound = tokio::time::timeout(Duration::from_millis(1000), inbound_sub.recv())
        .await
        .expect("inbound 超时")
        .expect("inbound 关闭");
    assert_eq!(inbound.session_key, key);
}

#[tokio::test]
async fn test_process_messages_history_request_not_recorded_nor_echoed() {
    use crate::websocket_handler::SendQueue;
    use nemesis_bus::MessageBus;
    use tokio::sync::mpsc;

    let mgr = Arc::new(SessionManager::with_default_timeout());
    let session = mgr.create_session();
    // 同上：负向断言观测 lo 位。
    let (queue, _hi_rx, mut qrx, _done_tx) = SendQueue::test_channels(16);
    mgr.set_send_queue(&session.id, Arc::new(queue));

    let bus = Arc::new(MessageBus::new());
    let mut inbound_sub = bus.subscribe_inbound();
    let (tx, proc_rx) = mpsc::unbounded_channel();

    // history_request 形态（websocket_handler::handle_history_request 构造）：
    // content 是请求 JSON、metadata 带 request_type="history"——不得入环/
    // 回声（否则前端每个会话凭空出现请求 JSON「消息」+ 悬空占位）。
    let conv_id = format!("p8-hist-{}", std::process::id());
    let mut metadata = HashMap::new();
    metadata.insert("request_type".to_string(), "history".to_string());
    metadata.insert("session_id".to_string(), conv_id.clone());
    tx.send(crate::websocket_handler::IncomingMessage {
        session_id: session.id.clone(),
        sender_id: "web:x".to_string(),
        chat_id: format!("web:{}", session.id),
        content: serde_json::json!({
            "before_index": null,
            "limit": 20,
            "request_id": format!("hist_{conv_id}"),
        })
        .to_string(),
        metadata,
        voice_playback: None,
        media: Vec::new(),
    })
    .unwrap();
    drop(tx);

    process_messages_with_router(proc_rx, bus, None, Some(mgr), None).await;

    let key = format!("agent:main:session:{conv_id}");
    let (events, gap) = crate::chat_event_log::replay_after(&key, 0);
    assert!(!gap);
    assert!(events.is_empty(), "history_request 不得入环");

    let echoed = qrx.try_recv().is_ok();
    assert!(!echoed, "history_request 不得回声");

    // 主链路照常：history 请求仍到 bus（agent 侧读历史依赖它）。
    let inbound = tokio::time::timeout(Duration::from_millis(1000), inbound_sub.recv())
        .await
        .expect("inbound 超时")
        .expect("inbound 关闭");
    assert_eq!(inbound.session_key, key);
}

// ============================================================
// BUG-20261113-139：慢客户端 hi 满时广播超时隔离（回归锁）
// ============================================================
// 旧实现：SessionManager::broadcast 的 queue.send().await 在 hi 通道满时
// 可等待任意久，而等待宿主经 WebServerOpsAdapter（block_in_place||block_on）
// 回溯到 manager 出站泵（单任务串行派发全部通道）——一个挂起客户端
// （TCP 半开/移动端后台，30s 心跳 pong 恒走 hi 约半小时填满 64 槽）
// 卡死全局出站。修复：send_to_session / send_history_to_session 的
// broadcast 调用点加 WS_BROADCAST_TIMEOUT（3s）超时，超时沿既有失败
// 路径接管（chat_dirty hint + adapter 未读标记；帧已入环可补拉）。

#[tokio::test]
async fn test_send_to_session_times_out_on_saturated_hi_queue() {
    // chat_event_log 是进程级全局表（record 走 session_key 键）——与其他
    // 触环测试互斥串行。
    let _serial = crate::chat_event_log::test_support::GLOBAL_TABLE_LOCK
        .lock()
        .await;
    use crate::websocket_handler::SendQueue;

    let mgr = Arc::new(SessionManager::with_default_timeout());
    let session = mgr.create_session();

    // hi cap=1 且预填满、无 writer（from_channels 测试形态）：后续 send
    // 永久 pending（旧实现从此点卡死调用方）。lo 接收端 drop——测试内
    // chat_dirty hint 的 broadcast_droppable 走丢弃臂，不阻塞。
    let (hi_tx, _hi_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
    let (lo_tx, lo_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(4);
    hi_tx.send(b"prewarm".to_vec()).await.unwrap();
    drop(lo_rx);
    let (_done_tx, done_rx) = tokio::sync::watch::channel(false);
    let queue = Arc::new(SendQueue::from_channels(
        hi_tx,
        lo_tx,
        done_rx,
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
    ));
    mgr.set_send_queue(&session.id, queue);

    let session_key = "agent:main:session:bug139-timeout";
    // 外层兜底闸（15s >> 内部 3s）：旧实现会在外层超时命中（红），
    // 新实现由内部 3s 超时先行返回（外层永不触发）。
    let result = tokio::time::timeout(
        Duration::from_secs(15),
        send_to_session(
            &mgr,
            &session.id,
            "assistant",
            "hello",
            None,
            Some(session_key),
            None,
            None,
            None,
        ),
    )
    .await;
    assert!(
        result.is_ok(),
        "send_to_session 必须在内部超时后返回（BUG-20261113-139：旧实现无限挂起卡死调用方）"
    );
    let inner = result.unwrap();
    assert!(inner.is_err(), "hi 满广播应超时失败");
    let err = inner.unwrap_err();
    assert!(
        err.contains("timed out"),
        "失败文本应带超时标记（供上层定性）: {err}"
    );

    // 帧已入环（record 先于 broadcast 的不变量）——超时丢弃后 chat.sync
    // 补拉自愈的前提。
    let seq = crate::chat_event_log::latest_seq(session_key);
    assert!(
        seq >= 1,
        "超时丢弃的帧必须已入环（补拉自愈前提）；latest_seq={seq}"
    );
}

#[tokio::test]
async fn test_send_history_to_session_times_out_on_saturated_hi_queue() {
    let _serial = crate::chat_event_log::test_support::GLOBAL_TABLE_LOCK
        .lock()
        .await;
    use crate::websocket_handler::SendQueue;

    let mgr = Arc::new(SessionManager::with_default_timeout());
    let session = mgr.create_session();

    let (hi_tx, _hi_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(1);
    let (lo_tx, _lo_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(4);
    hi_tx.send(b"prewarm".to_vec()).await.unwrap();
    let (_done_tx, done_rx) = tokio::sync::watch::channel(false);
    let queue = Arc::new(SendQueue::from_channels(
        hi_tx,
        lo_tx,
        done_rx,
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
    ));
    mgr.set_send_queue(&session.id, queue);

    let result = tokio::time::timeout(
        Duration::from_secs(15),
        send_history_to_session(&mgr, &session.id, r#"{"messages":[]}"#),
    )
    .await;
    assert!(
        result.is_ok(),
        "send_history_to_session 必须在内部超时后返回（BUG-20261113-139）"
    );
    let inner = result.unwrap();
    assert!(inner.is_err(), "hi 满广播应超时失败");
    assert!(inner.unwrap_err().contains("timed out"));
}
