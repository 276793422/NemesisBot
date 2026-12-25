//! MCP `tools/call` 入口校验面回归锁（BUG-20261224-006 第三入口；R6557 变异
//! 核验发现本入口零测试——`route_checked` 接线无人看守）。
//!
//! 缺陷形态：MCP 入口绕过 [`route_checked`]（退回宽松的 `route_tool`）把坏
//! 参数发给桌宠 = 假成功（bad hex 照常入队 / 缺必填的 define 静默落空 steps）。
//! 锁：坏参数必须 JSON-RPC -32602 且**零行协议下发**（lines 通道必须空）；
//! 合法调用照常下发；引擎侧 `ok:false` 必须投影 `isError:true`。
//!
//! 注意：[`handle`] 转发后在 3s 窗口内**阻塞等引擎回复**——需要回复的用例
//! 必须用回复线程并发给出（同步等 drive 返回再回复必撞 SendError）。

use super::*;
use crate::server::LineReq;
use std::io::Write as _;
use std::net::TcpStream;
use std::sync::mpsc;

/// 起一次性 tiny_http Server（端口 0）+ 真客户端 POST，把请求交 [`handle`]。
/// 返回 (http status, body)。`DESKTOP_PET_TOKEN` 若在环境中则自动带 Bearer 头
///（不依赖测试环境恰好没设这个变量）。
fn drive(body: &str, lines: &Sender<LineReq>) -> (u16, String) {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("bind");
    let addr = server.server_addr().to_ip().expect("tcp addr");
    let mut client = TcpStream::connect(addr).expect("connect");
    let auth = std::env::var("DESKTOP_PET_TOKEN")
        .ok()
        .filter(|t| !t.is_empty())
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    write!(
        client,
        "POST /mcp HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
    .expect("write request");
    let mut request = server.recv().expect("recv request");
    handle(&mut request, lines)
}

fn rpc(method: &str, params: serde_json::Value) -> String {
    serde_json::json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params}).to_string()
}

fn err_code(body: &str) -> i64 {
    let v: serde_json::Value = serde_json::from_str(body).expect("body json");
    v["error"]["code"]
        .as_i64()
        .unwrap_or_else(|| panic!("无 error.code: {body}"))
}

#[test]
fn tools_call_rejects_bad_hex_without_forwarding() {
    let (tx, rx) = mpsc::channel();
    let (st, body) = drive(
        &rpc(
            "tools/call",
            serde_json::json!({"name": "set_color", "arguments": {"part": "hair", "hex": "red"}}),
        ),
        &tx,
    );
    assert_eq!(st, 200, "JSON-RPC 错误在 200 响应体内: {body}");
    assert_eq!(err_code(&body), -32602, "坏 hex 必须 -32602: {body}");
    assert!(
        rx.try_recv().is_err(),
        "坏参数不许下发桌宠（绕过校验 = 006 缺陷形态）"
    );
}

#[test]
fn tools_call_rejects_missing_required_without_forwarding() {
    let (tx, rx) = mpsc::channel();
    // define 缺 steps：宽松路由会静默落空 steps 入队（假成功）
    let (st, body) = drive(
        &rpc(
            "tools/call",
            serde_json::json!({"name": "define", "arguments": {"name": "my_trick"}}),
        ),
        &tx,
    );
    assert_eq!(st, 200);
    assert_eq!(err_code(&body), -32602, "缺必填 steps 必须 -32602: {body}");
    assert!(rx.try_recv().is_err(), "缺必填参数不许下发桌宠");
}

/// 回复线程收 LineReq → 断言下发行 → 回引擎应答（handle 正阻塞等回复）。
fn replier_asserts_line_and_replies(
    rx: mpsc::Receiver<LineReq>,
    expect_line: serde_json::Value,
    reply: &'static str,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let req = rx.recv().expect("调用必须下发桌宠");
        let line: serde_json::Value = serde_json::from_str(&req.0).expect("行协议 JSON");
        assert_eq!(line, expect_line, "下发行与校验通过的参数一致");
        req.1.send(reply.to_string()).expect("reply");
    })
}

fn join_replier(h: std::thread::JoinHandle<()>) {
    if let Err(e) = h.join() {
        panic!("回复线程断言失败: {e:?}");
    }
}

#[test]
fn tools_call_forwards_legal_call_and_reports_engine_ok() {
    let (tx, rx) = mpsc::channel();
    let replier = replier_asserts_line_and_replies(
        rx,
        serde_json::json!({"action": "set_color", "part": "hair", "hex": "#112233"}),
        r#"{"ok":true}"#,
    );
    let (st, body) = drive(
        &rpc(
            "tools/call",
            serde_json::json!({
                "name": "set_color",
                "arguments": {"part": "hair", "hex": "#112233"}
            }),
        ),
        &tx,
    );
    join_replier(replier);
    assert_eq!(st, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("body json");
    assert_eq!(v["result"]["content"][0]["text"], r#"{"ok":true}"#);
    assert_eq!(v["result"]["isError"], serde_json::json!(false));
}

#[test]
fn tools_call_marks_engine_failure_as_is_error() {
    let (tx, rx) = mpsc::channel();
    let replier = replier_asserts_line_and_replies(
        rx,
        serde_json::json!({"action": "config_set", "key": "no_such_key", "value": 1}),
        r#"{"ok":false,"err":"未知配置键: no_such_key"}"#,
    );
    let (st, body) = drive(
        &rpc(
            "tools/call",
            serde_json::json!({
                "name": "config_set",
                "arguments": {"key": "no_such_key", "value": 1}
            }),
        ),
        &tx,
    );
    join_replier(replier);
    assert_eq!(st, 200, "{body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("body json");
    assert_eq!(
        v["result"]["isError"],
        serde_json::json!(true),
        "引擎 ok:false 必须投影 isError:true: {body}"
    );
    assert!(
        v["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("未知配置键"),
        "引擎错误原文必须透传: {body}"
    );
}
