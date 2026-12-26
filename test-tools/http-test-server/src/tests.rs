//! 请求记录面契约回归（BUG-20261226-014）：请求经任意端点后，`GET /requests`
//! 必须反映真实流量——此前 `state.requests` 零写点（死记录面），`/requests`
//! 恒回空数组而启动横幅照常宣传 Log 端点。裸 HTTP/1.1 驱动（crate 无
//! HTTP client 依赖），临时端口隔离。

use super::AppState;
use std::sync::Arc;

/// 起服务器于 127.0.0.1:0 临时端口，返回 (端口, 服务任务句柄)。
async fn spawn_test_server() -> (u16, tokio::task::JoinHandle<()>) {
    let state = Arc::new(AppState::new());
    let app = super::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (port, handle)
}

/// 裸 HTTP/1.1 请求（Connection: close，读到对端关闭为止）。
async fn raw_request(port: u16, request: &str) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    String::from_utf8_lossy(&buf).into_owned()
}

/// 从响应文本提取 JSON 体起点（跳过头部空行）。
fn json_body(resp: &str) -> serde_json::Value {
    let start = resp
        .find('{')
        .unwrap_or_else(|| panic!("no json body in response: {:.200}", resp));
    serde_json::from_str(&resp[start..])
        .unwrap_or_else(|e| panic!("invalid json in response ({e}): {:.200}", &resp[start..]))
}

#[tokio::test]
async fn echo_request_is_recorded_and_exposed_via_requests_endpoint() {
    let (port, server) = spawn_test_server().await;

    let body = "hello-recording";
    let resp = raw_request(
        port,
        &format!(
            "POST /echo HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        ),
    )
    .await;
    assert!(resp.contains("200"), "echo should return 200: {resp:.200}");

    let resp = raw_request(
        port,
        &format!("GET /requests HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"),
    )
    .await;
    let v = json_body(&resp);
    let requests = v
        .get("requests")
        .and_then(|r| r.as_array())
        .expect("requests array in /requests response");
    assert!(
        !requests.is_empty(),
        "requests log must record traffic (BUG-20261226-014): got {} entries",
        requests.len()
    );
    let entry = requests
        .iter()
        .find(|r| r.get("path").and_then(|p| p.as_str()) == Some("/echo"))
        .expect("POST /echo entry present in request log");
    assert_eq!(entry.get("method").and_then(|m| m.as_str()), Some("POST"));
    assert_eq!(
        entry.get("body").and_then(|b| b.as_str()),
        Some(body),
        "recorded body must match the echoed payload"
    );
    assert!(
        entry
            .get("timestamp")
            .and_then(|t| t.as_str())
            .map(|s| !s.is_empty())
            .unwrap_or(false),
        "recorded timestamp must be populated"
    );

    server.abort();
}

#[tokio::test]
async fn query_params_are_captured_in_request_log() {
    let (port, server) = spawn_test_server().await;

    let resp = raw_request(
        port,
        &format!(
            "GET /files/download?file=test.txt HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert!(
        resp.contains("200"),
        "download should return 200: {resp:.200}"
    );

    let resp = raw_request(
        port,
        &format!("GET /requests HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"),
    )
    .await;
    let v = json_body(&resp);
    let requests = v
        .get("requests")
        .and_then(|r| r.as_array())
        .expect("requests array in /requests response");
    let entry = requests
        .iter()
        .find(|r| r.get("path").and_then(|p| p.as_str()) == Some("/files/download"))
        .expect("download entry present in request log");
    assert_eq!(
        entry
            .get("query_params")
            .and_then(|q| q.get("file"))
            .and_then(|f| f.as_str()),
        Some("test.txt"),
        "query params must be captured in the request log"
    );

    server.abort();
}
