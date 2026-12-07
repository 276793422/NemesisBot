//! 覆盖率（2026-08-27）：server.rs 可达臂——
//! - `serve_embedded_static` 的 workflow/chat/ 路径前缀规则（standalone 页壳）
//! - bind 端口走查（2026-08-30 重写：49000~50000 带内循环往复 + 49001 让位
//!   WebSocket 通道（BUG-20261205-008 起：预留开关化——通道禁用时 49001 是
//!   普通候选）+ 带外线性小步，`bind_with_port_walk` / `port_walk_sequence`。
//!   旧「占一端口期望 bind 失败」断言在走查引入后前提失效——walk 落到邻端口
//!   成功 serve 导致测试永久挂死，已按新语义重写）。

use super::*;
use axum::body::Body;
use http::Request;
use tower::ServiceExt;

fn base_config(listen_addr: &str) -> WebServerConfig {
    WebServerConfig {
        listen_addr: listen_addr.to_string(),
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
    }
}

#[tokio::test]
async fn workflow_chat_path_prefix_serves_standalone_html() {
    // Production passes the embedded provider; the prefix rule under test is
    // provider-independent, so a directory provider with the same layout is
    // equivalent (workflow-chat/index.html shell).
    let dir = tempfile::tempdir().unwrap();
    let wc = dir.path().join("workflow-chat");
    std::fs::create_dir_all(&wc).unwrap();
    std::fs::write(wc.join("index.html"), "<!doctype html><html>shell</html>").unwrap();

    let mut config = base_config("127.0.0.1:0");
    config.static_files = Some(std::sync::Arc::new(DirectoryStaticFiles::new(dir.path())));
    let server = WebServer::new(config);
    let app = server.build_router();

    // 8-hex id lives in the path; any workflow/chat/<id> must serve the
    // same standalone HTML shell (client resolves the id from the URL).
    let req = Request::builder()
        .uri("/workflow/chat/abcd1234")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    let ct = resp
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(ct.starts_with("text/html"), "unexpected content type: {ct}");
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = String::from_utf8_lossy(&bytes);
    assert!(
        body.contains("<"),
        "expected HTML shell, got: {}",
        &body[..body.len().min(80)]
    );
}

// ============================================================
// /share 与 /share/ 直达分享壳（规则 2c）。
// 不加规则时两者落到 SPA fallback 的 Dashboard index.html——
// 分享链接打开的是错页面。
// ============================================================

#[tokio::test]
async fn share_path_serves_standalone_share_shell() {
    let dir = tempfile::tempdir().unwrap();
    let share = dir.path().join("share");
    std::fs::create_dir_all(&share).unwrap();
    std::fs::write(
        share.join("index.html"),
        "<!doctype html><html>share shell</html>",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("index.html"),
        "<!doctype html><html>dashboard</html>",
    )
    .unwrap();

    let mut config = base_config("127.0.0.1:0");
    config.static_files = Some(std::sync::Arc::new(DirectoryStaticFiles::new(dir.path())));
    let server = WebServer::new(config);

    for uri in ["/share?t=abc", "/share/?t=abc"] {
        let app = server.build_router();
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK, "uri: {uri}");
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&bytes);
        assert!(
            body.contains("share shell"),
            "uri {uri} must serve the share shell, got: {}",
            &body[..body.len().min(80)]
        );
        assert!(
            !body.contains("dashboard"),
            "uri {uri} must NOT fall through to the dashboard SPA shell"
        );
    }
}

// ============================================================
// /workflow-chat 与 /prompt-viewer 裸目录形态直达独立壳
// （BUG-20261208-049，同 2b/2c 族：不加规则落 SPA fallback 出错页面）。
// ============================================================

#[tokio::test]
async fn workflow_chat_bare_dir_serves_standalone_shell() {
    let dir = tempfile::tempdir().unwrap();
    let wc = dir.path().join("workflow-chat");
    std::fs::create_dir_all(&wc).unwrap();
    std::fs::write(
        wc.join("index.html"),
        "<!doctype html><html>wc shell</html>",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("index.html"),
        "<!doctype html><html>dashboard</html>",
    )
    .unwrap();

    let mut config = base_config("127.0.0.1:0");
    config.static_files = Some(std::sync::Arc::new(DirectoryStaticFiles::new(dir.path())));
    let server = WebServer::new(config);

    for uri in ["/workflow-chat", "/workflow-chat/"] {
        let app = server.build_router();
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK, "uri: {uri}");
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&bytes);
        assert!(
            body.contains("wc shell"),
            "uri {uri} must serve the workflow-chat shell, got: {}",
            &body[..body.len().min(80)]
        );
        assert!(
            !body.contains("dashboard"),
            "uri {uri} must NOT fall through to the dashboard SPA shell"
        );
    }
}

#[tokio::test]
async fn prompt_viewer_bare_dir_serves_standalone_shell() {
    let dir = tempfile::tempdir().unwrap();
    let pv = dir.path().join("prompt-viewer");
    std::fs::create_dir_all(&pv).unwrap();
    std::fs::write(
        pv.join("index.html"),
        "<!doctype html><html>pv shell</html>",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("index.html"),
        "<!doctype html><html>dashboard</html>",
    )
    .unwrap();

    let mut config = base_config("127.0.0.1:0");
    config.static_files = Some(std::sync::Arc::new(DirectoryStaticFiles::new(dir.path())));
    let server = WebServer::new(config);

    for uri in ["/prompt-viewer", "/prompt-viewer/"] {
        let app = server.build_router();
        let req = Request::builder().uri(uri).body(Body::empty()).unwrap();
        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK, "uri: {uri}");
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&bytes);
        assert!(
            body.contains("pv shell"),
            "uri {uri} must serve the prompt-viewer shell, got: {}",
            &body[..body.len().min(80)]
        );
        assert!(
            !body.contains("dashboard"),
            "uri {uri} must NOT fall through to the dashboard SPA shell"
        );
    }
}

#[tokio::test]
async fn workflow_chat_deeper_path_still_falls_to_spa() {
    // /workflow-chat/foo 无应用内生产者：保持 SPA fallback 语义（同 /chat/foo）。
    let dir = tempfile::tempdir().unwrap();
    let wc = dir.path().join("workflow-chat");
    std::fs::create_dir_all(&wc).unwrap();
    std::fs::write(wc.join("index.html"), "<html>wc shell</html>").unwrap();
    std::fs::write(dir.path().join("index.html"), "<html>dashboard</html>").unwrap();

    let mut config = base_config("127.0.0.1:0");
    config.static_files = Some(std::sync::Arc::new(DirectoryStaticFiles::new(dir.path())));
    let server = WebServer::new(config);

    let app = server.build_router();
    let req = Request::builder()
        .uri("/workflow-chat/foo")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), axum::http::StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = String::from_utf8_lossy(&bytes);
    assert!(
        body.contains("dashboard"),
        "deeper path must keep SPA fallback semantics"
    );
}

// ============================================================
// port_walk_sequence（纯函数：走查序列生成）
// ============================================================

#[test]
fn port_walk_sequence_in_range_starts_at_base_and_skips_49001() {
    let seq = port_walk_sequence(49000, true);
    // 1001 个带内端口去掉 49001 → 1000 个尝试
    assert_eq!(seq.len(), 1000);
    assert_eq!(seq[0], 49000);
    assert_eq!(
        seq[1], 49002,
        "49001 must be skipped (WebSocket channel port)"
    );
    assert_eq!(*seq.last().unwrap(), 50000);
    assert!(!seq.contains(&49001));
}

#[test]
fn port_walk_sequence_wraps_from_top_back_to_bottom() {
    let seq = port_walk_sequence(49999, true);
    assert_eq!(seq[0], 49999);
    assert_eq!(seq[1], 50000);
    assert_eq!(seq[2], 49000, "must wrap back to range start (循环往复)");
    assert_eq!(seq[3], 49002, "wrap also skips 49001");
    assert_eq!(
        *seq.last().unwrap(),
        49998,
        "full circle ends just before base"
    );
    assert_eq!(seq.len(), 1000);
    assert!(!seq.contains(&49001));
}

#[test]
fn port_walk_sequence_zero_is_single_os_random_bind() {
    // 端口 0 = OS 随机分配：单次 bind，不进走查（预留开关无关）。
    assert_eq!(port_walk_sequence(0, true), vec![0]);
    assert_eq!(port_walk_sequence(0, false), vec![0]);
}

#[test]
fn port_walk_sequence_out_of_range_walks_linear_no_wrap() {
    // 带外低段：线性 +1，20 次封顶，不回绕。
    let seq = port_walk_sequence(21000, true);
    let expected: Vec<u16> = (21000..21020).collect();
    assert_eq!(seq, expected);

    // 带外高段：同样线性，不落入 49000 带。
    let seq = port_walk_sequence(60000, true);
    let expected: Vec<u16> = (60000..60020).collect();
    assert_eq!(seq, expected);

    // 线性段若扫过 49001 仍须让位（48990+11 = 49001 被剔除 → 19 个）。
    let seq = port_walk_sequence(48990, true);
    assert_eq!(seq.len(), 19, "linear walk passing 49001 must skip it");
    assert!(!seq.contains(&49001));
}

// BUG-20261205-008 回归锁：预留开关两面的序列语义。
#[test]
fn port_walk_sequence_reservation_disabled_honors_explicit_49001_bug20261205_008() {
    // 预留关（websocket 通道禁用）：49001 是普通候选——显式配置的 base
    // 照常尝试，不预跳（修复前：无条件剔除 → 显式 49001 静默漂到 49002）。
    let seq = port_walk_sequence(49001, false);
    assert_eq!(
        seq[0], 49001,
        "explicit base 49001 must be attempted, not pre-skipped"
    );
    assert_eq!(
        seq.iter().filter(|&&p| p == 49001).count(),
        1,
        "带内回绕语义不变：全带各出现一次"
    );
    assert_eq!(seq.len(), 1001, "no port removed when reservation off");
    assert_eq!(*seq.last().unwrap(), 49000, "回绕收尾不变");

    // 线性带外段穿过 49001 也不再剔除。
    let seq = port_walk_sequence(48990, false);
    let expected: Vec<u16> = (48990..49010).collect();
    assert_eq!(seq, expected);
}

#[test]
fn port_walk_sequence_reservation_enabled_keeps_skip_bug20261205_008() {
    // 预留开（缺省/通道启用）：base=49001 本身被预跳，走查从 49002 起。
    let seq = port_walk_sequence(49001, true);
    assert_eq!(
        seq[0], 49002,
        "reserved base is pre-skipped, walk starts past it"
    );
    assert_eq!(seq.len(), 1000);
    assert!(!seq.contains(&49001));
}

// ============================================================
// bind_with_port_walk / start_with_shutdown（真实 bind 行为）
// ============================================================

#[tokio::test]
async fn start_walks_to_next_free_port_when_first_in_range_occupied() {
    // CI 教训（61aabbe，GitHub Windows runner）：Hyper-V 排除端口段会让
    // 固定端口 bind 报 WSAEACCES 10013——49991 曾恰落排除段，测试自身
    // bind 即 panic（runner 环境差异，与代码无关，同代码前绿后红）。
    // 改为动态探测基点：找连续三口全可绑的 b（b+2 仍带内），占 b、b+1，
    // 断言走查落到 b+2。排除段按开机静态，探测可靠滤除；全带无三连口
    // 才 panic（该环境下产品本就无可用 Web 端口）。生产 bind_with_port_walk
    // 对 10013 本就走查跳过，不受影响。
    let mut found: Option<(u16, Vec<tokio::net::TcpListener>)> = None;
    for b in 49002u16..=49998 {
        let l0 = tokio::net::TcpListener::bind(("127.0.0.1", b)).await;
        let l1 = tokio::net::TcpListener::bind(("127.0.0.1", b + 1)).await;
        let l2 = tokio::net::TcpListener::bind(("127.0.0.1", b + 2)).await;
        if let (Ok(a), Ok(c), Ok(d)) = (l0, l1, l2) {
            found = Some((b, vec![a, c])); // 占 b、b+1；d（b+2）作走查预期落点
            drop(d);
            break;
        }
        // 任一口失败（被占/排除段）→ 已绑上的随块释放，试下一候选
    }
    let (base, blockers) =
        found.expect("no bindable 3-port run in 49002..=50000 (band fully excluded/occupied?)");

    let config = base_config(&format!("127.0.0.1:{base}"));
    let server = WebServer::new(config);
    let (tx, rx) = tokio::sync::broadcast::channel::<()>(1);
    let _ = tx.send(()); // 预发关闭信号：bind 成功后 select 立即返回，serve 不阻塞
    let (bound_tx, bound_rx) = tokio::sync::oneshot::channel();

    let result = tokio::time::timeout(
        Duration::from_secs(5),
        server.start_with_shutdown(rx, Some(bound_tx)),
    )
    .await;
    drop(blockers);

    result.unwrap().unwrap();
    let addr = tokio::time::timeout(Duration::from_secs(2), bound_rx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        addr.port(),
        base + 2,
        "walk should land on the next free port"
    );
}

#[tokio::test]
async fn start_loud_fails_when_all_linear_fallback_ports_busy() {
    // 带外 2100x 段（低于 Windows 49152+ / Linux 32768+ 动态端口区间，
    // 避开系统临时分配）：20 个全部占住 → 线性走查耗尽 → loud 失败。
    // CI 教训（同 start_walks_to…）：测试绑不上的口（Windows 排除段
    // WSAEACCES 等）对 server 同样不可绑——walk 在该口同样失败，耗尽
    // 语义不变，故测试侧 bind 失败容忍跳过而非 panic。
    let mut blockers = Vec::new();
    for port in 21000..21020u16 {
        if let Ok(l) = tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
            blockers.push(l);
        }
    }
    let config = base_config("127.0.0.1:21000");
    let server = WebServer::new(config);
    let (tx, rx) = tokio::sync::broadcast::channel::<()>(1);
    let _ = tx.send(());

    let result = server.start_with_shutdown(rx, None).await;
    drop(blockers);

    let err = result.unwrap_err();
    assert!(
        err.starts_with("bind failed:"),
        "expected loud bind failure, got: {err}"
    );
    assert!(
        err.contains("21000"),
        "error should mention base port: {err}"
    );
}
