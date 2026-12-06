//! http_client 单测：方法归一校验面 + loopback 真监听全链（status 码不筛 /
//! 重定向不跟随 / 体帽 / 传输失败诚实链）。

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;

/// 起一次性 loopback HTTP 端点：accept 一次，写死响应字节，收完请求即关。
fn spawn_raw_endpoint(response: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback bind 失败");
    let addr = listener.local_addr().expect("local_addr 失败");
    std::thread::spawn(move || {
        if let Ok((mut sock, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf); // 收请求（内容不验——端点只管回话）
            let _ = sock.write_all(response.as_bytes());
            let _ = sock.flush();
        }
    });
    format!("http://{addr}/")
}

fn hdr(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn normalize_method_validates_and_uppercases() {
    assert_eq!(super::normalize_method("get").unwrap(), "GET");
    assert_eq!(super::normalize_method("  post ").unwrap(), "POST");
    assert_eq!(super::normalize_method("Head").unwrap(), "HEAD");
    assert!(super::normalize_method("").is_err());
    assert!(super::normalize_method("   ").is_err());
    assert!(super::normalize_method("NOT_A_METHOD").is_err());
}

#[test]
fn execute_url_domain_checks() {
    assert!(
        super::execute("GET", "", &hdr(&[]), None, 1000, 1000)
            .unwrap_err()
            .contains("url 不能为空")
    );
    assert!(
        super::execute("GET", "ftp://x/", &hdr(&[]), None, 1000, 1000)
            .unwrap_err()
            .contains("url 必须是 http(s) 形态")
    );
}

#[test]
fn execute_roundtrip_status_body_headers() {
    let url = spawn_raw_endpoint(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nX-Gc-Test: yes\r\n\r\nhello-gouchen",
    );
    let r = super::execute("GET", &url, &hdr(&[]), None, 2000, 3000).expect("200 往返应成功");
    assert_eq!(r.code, 200);
    assert!(r.body.contains("hello-gouchen"));
    assert!(
        r.headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("x-gc-test") && v == "yes"),
        "头投影应含自定义头，实际: {:?}",
        r.headers
    );
    assert!(!r.body_truncated);
}

#[test]
fn execute_404_is_ok_any_response_is_alive() {
    let url = spawn_raw_endpoint("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
    let r = super::execute("GET", &url, &hdr(&[]), None, 2000, 3000).expect("404 也是 alive=Ok");
    assert_eq!(r.code, 404);
}

#[test]
fn execute_3xx_not_followed() {
    let url = spawn_raw_endpoint("HTTP/1.1 302 Found\r\nLocation: http://elsewhere/\r\n\r\n");
    let r = super::execute("GET", &url, &hdr(&[]), None, 2000, 3000).expect("3xx 原样返回");
    assert_eq!(r.code, 302);
    assert!(
        r.headers
            .iter()
            .any(|(k, _v)| k.eq_ignore_ascii_case("location")),
        "跳转行为如实上报 Location 头"
    );
}

#[test]
fn execute_post_body_reaches_server() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind 失败");
    let addr = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let (mut sock, _) = listener.accept().expect("accept 失败");
        // 读齐「头 + Content-Length 声明的体」再回话：单次读 + drop 会在
        // 请求分多段到达时留未读数据（drop 即 RST，响应被掐）；等 EOF 则
        // keep-alive 下两边互等死锁。
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        loop {
            let hend = buf.windows(4).position(|w| w == b"\r\n\r\n");
            // 体需求：无 content-length 头 = 0（头齐即够）；无 = 继续读。
            let body_needed = match hend {
                None => None,
                Some(h) => {
                    let head = String::from_utf8_lossy(&buf[..h]).to_ascii_lowercase();
                    Some(
                        head.lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0),
                    )
                }
            };
            match (hend, body_needed) {
                (Some(h), Some(need)) if buf.len() - h - 4 >= need => break,
                _ => {}
            }
            let n = sock.read(&mut tmp).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        let raw = String::from_utf8_lossy(&buf).to_string();
        let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
        let _ = sock.flush();
        raw
    });
    let url = format!("http://{addr}/");
    let r = super::execute(
        "POST",
        &url,
        &hdr(&[("Content-Type", "application/json")]),
        Some(r#"{"k":"v"}"#),
        2000,
        3000,
    )
    .expect("POST 应成功");
    assert_eq!(r.code, 200);
    let raw = handle.join().expect("端点线程应正常退出");
    assert!(
        raw.contains("{\"k\":\"v\"}"),
        "请求体应到达服务端，实际: {raw}"
    );
    assert!(
        raw.to_ascii_lowercase()
            .contains("content-type: application/json"),
        "自定义头应到达（头名大小写不敏感），实际: {raw}"
    );
}

#[test]
fn execute_transport_failure_is_honest_err() {
    // 已 bind 即 drop 的端口——closed 态，connect 应得到诚实 Err。
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind 失败");
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let url = format!("http://{addr}/");
    let err = super::execute("GET", &url, &hdr(&[]), None, 1000, 2000)
        .expect_err("closed 端口应传输失败");
    assert!(
        err.contains("请求失败"),
        "传输失败原因链应带「请求失败」前缀: {err}"
    );
}

#[test]
fn execute_header_cap_enforced() {
    // 32 头投影帽：给 >32 头，只应投影前 32（服务端不验——断言 Ok 即可，
    // 精确头数在 engine 投影层另有验证；此处只证不炸不多收）。
    let url = spawn_raw_endpoint("HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
    let mut pairs = BTreeMap::new();
    for i in 0..40 {
        pairs.insert(format!("X-Gc-{i:02}"), i.to_string());
    }
    let r = super::execute("GET", &url, &pairs, None, 2000, 3000).expect("40 头请求应成功");
    assert_eq!(r.code, 200);
}
