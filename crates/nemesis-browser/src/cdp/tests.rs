//! cdp 单测：状态行/Content-Length 解析、端口文件解析、target 投影、
//! WS 命令通道 send 背压有界性。

use super::{extract_content_length, page_targets, parse_status_line, read_devtools_active_port};
use std::path::Path;

// --- parse_status_line ---

#[test]
fn status_line_ok() {
    let (code, reason) = parse_status_line("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n").unwrap();
    assert_eq!(code, 200);
    assert_eq!(reason, "OK");
}

#[test]
fn status_line_multi_word_reason() {
    let (code, reason) =
        parse_status_line("HTTP/1.1 505 HTTP Version Not Supported\r\n\r\n").unwrap();
    assert_eq!(code, 505);
    assert_eq!(reason, "HTTP Version Not Supported");
}

#[test]
fn status_line_no_code() {
    assert!(parse_status_line("HTTP/1.1\r\n\r\n").is_err());
    assert!(parse_status_line("").is_err());
}

// --- extract_content_length ---

#[test]
fn content_length_present() {
    assert_eq!(
        extract_content_length("HTTP/1.1 200 OK\r\nContent-Length: 1234\r\n\r\n").unwrap(),
        1234
    );
    // 小写头名兼容（chromium 实发规范大小写，防御形态）。
    assert_eq!(
        extract_content_length("HTTP/1.1 200 OK\r\ncontent-length: 7\r\n\r\n").unwrap(),
        7
    );
}

#[test]
fn content_length_missing_is_err() {
    // 缺席 = 诚实报错（不做 EOF 猜测——chromium DevTools 端点恒带）。
    assert!(extract_content_length("HTTP/1.1 200 OK\r\nServer: x\r\n\r\n").is_err());
    assert!(extract_content_length("Content-Length: notanumber\r\n\r\n").is_err());
}

// --- F43 响应体预分配上限 ---

#[test]
fn http_body_cap_rejects_overshoot_semantics() {
    // F43（2026-11-16 八审）：cdp_http_raw 按 Content-Length 一次性预分配
    // body——谎报的端点可触发巨量分配。上限 16MiB（正常 /json/list 数百
    // KB 的 50 倍余量）；超限语义 = 诚实报错不分配（检查在 cdp_http_raw
    // 内，此处锁常量量级防手滑改成 usize::MAX）。
    assert_eq!(super::HTTP_BODY_CAP, 16 * 1024 * 1024);
}

// --- read_devtools_active_port ---

#[test]
fn port_file_parse_ok() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("DevToolsActivePort");
    std::fs::write(&p, "41017\n/devtools/browser/abc-123\n").unwrap();
    let (port, ws) = read_devtools_active_port(dir.path()).unwrap();
    assert_eq!(port, 41017);
    assert_eq!(ws, "/devtools/browser/abc-123");
}

#[test]
fn port_file_missing_is_none() {
    let dir = tempfile::tempdir().unwrap();
    assert!(read_devtools_active_port(dir.path()).is_none());
    assert!(read_devtools_active_port(Path::new("Z:/definitely/not/here")).is_none());
}

#[test]
fn port_file_zero_is_none() {
    // 端口 0 = 未就绪（--remote-debugging-port=0 写文件前不可采信）。
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("DevToolsActivePort");
    std::fs::write(&p, "0\n/devtools/browser/x\n").unwrap();
    assert!(read_devtools_active_port(dir.path()).is_none());
}

#[test]
fn port_file_garbage_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("DevToolsActivePort");
    std::fs::write(&p, "not-a-port\n").unwrap();
    assert!(read_devtools_active_port(dir.path()).is_none());
}

// --- page_targets ---

#[test]
fn page_targets_filters_to_pages() {
    let list: serde_json::Value = serde_json::from_str(
        r#"[
        {"id": "t1", "type": "page", "title": "首页", "url": "http://a/", "attached": false},
        {"id": "t2", "type": "iframe", "title": "f", "url": "http://b/", "attached": false},
        {"id": "t3", "type": "page", "title": "b", "url": "http://c/", "attached": true}
    ]"#,
    )
    .unwrap();
    let tabs = page_targets(&list);
    assert_eq!(tabs.len(), 2);
    assert_eq!(tabs[0].id, "t1");
    assert_eq!(tabs[0].title, "首页");
    assert!(!tabs[0].attached);
    assert_eq!(tabs[1].id, "t3");
    assert!(tabs[1].attached);
}

#[test]
fn page_targets_non_array_is_empty() {
    assert!(page_targets(&serde_json::json!({"x": 1})).is_empty());
    assert!(page_targets(&serde_json::Value::Null).is_empty());
}

// --- call_in_session send 背压有界性（WS 命令通道） ---

/// BUG-20261204-004 回归锁：`call_in_session` 的 `sink.send` 必须与 rx 同罩
/// 在命令预算内（旧形态超时只包 rx——TCP 背压下 send 是第二个无界 await，
/// 30s 命令超时形同虚设）。假服务器完成 WS 握手后永不读取 → 64MB 帧顶满
/// 内核缓冲 → send 阻塞。修复后 call 在命令预算（2s）内诚实返回 timeout；
/// 旧形态外层 10s 哨兵先火 = 红（哨兵避免挂死整个测试套件）。
#[tokio::test]
async fn call_times_out_when_send_backpressured() {
    use std::time::{Duration, Instant};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        // 握手完成后永不读取——接收窗口永久关闭（背压源头）；持有连接
        // 不让它 RST。
        let _ = ws;
        futures::future::pending::<()>().await;
    });

    let conn = super::CdpConn::connect(addr.port(), "/").await.unwrap();
    let big = "x".repeat(64 * 1024 * 1024);
    let t0 = Instant::now();
    let res = tokio::time::timeout(
        Duration::from_secs(10),
        conn.call(
            "Runtime.evaluate",
            serde_json::json!({ "expression": big }),
            Duration::from_secs(2),
        ),
    )
    .await;
    server.abort();
    let inner = match res {
        Ok(r) => r,
        Err(_) => panic!(
            "BUG-20261204-004：send 背压下 call 10s 仍未返回——send 是无界 await（旧形态），命令超时形同虚设"
        ),
    };
    let elapsed = t0.elapsed();
    assert!(
        elapsed < Duration::from_secs(9),
        "call 应在命令预算 2s 附近返回，实际墙钟 {:?}",
        elapsed
    );
    let msg = inner.expect_err("不读取的假服务器下 call 必须以 Err 收场（timeout）");
    assert!(
        msg.contains("timeout"),
        "错误应指明命令超时（预算罩 send+recv 全程），实际: {msg}"
    );
}
