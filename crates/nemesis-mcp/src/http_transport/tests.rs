use super::*;
use zeroize::Zeroizing;

#[tokio::test]
async fn test_http_transport_name() {
    let transport = HttpTransport::new("http://localhost:8080/mcp").expect("client build");
    assert_eq!(transport.name(), "http");
}

#[tokio::test]
async fn test_http_transport_lifecycle() {
    let mut transport = HttpTransport::new("http://localhost:8080/mcp").expect("client build");
    assert!(!transport.is_connected());

    transport.connect().await.unwrap();
    assert!(transport.is_connected());

    transport.close().await.unwrap();
    assert!(!transport.is_connected());
}

#[tokio::test]
async fn test_http_transport_send_not_connected() {
    let mut transport = HttpTransport::new("http://localhost:8080/mcp").expect("client build");
    let req = TransportRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "initialize".to_string(),
        params: None,
    };

    let result = transport.send(&req, 1000).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().message.contains("not connected"));
}

// ---------------------------------------------------------------------------
// SSE parsing unit tests
// ---------------------------------------------------------------------------

/// 旧 `extract_sse_data` 的测试替身（生产解析拆成
/// `sse_data_payload` + `response_payload`，后者过滤无 `id` 的 JSON-RPC
/// 通知）。本替身保持旧测试的提取语义钉死不变：无 data 报错、响应照常
/// 提取、通知/垃圾载荷同样报错（旧测试面没有通知形态输入）。
fn sse_response_for_test(event_text: &str) -> Result<TransportResponse, TransportError> {
    let json_str = sse_data_payload(event_text)
        .ok_or_else(|| TransportError::send_failed("SSE event contains no data field"))?;
    match response_payload(&json_str)? {
        SsePayload::Response(r) => Ok(r),
        // B68 起 server→client 请求抽出为独立变体——替身保持旧提取语义
        // （替身只服务通知/响应形态旧测试面）。
        SsePayload::ServerRequest { .. } => Err(TransportError::send_failed(
            "SSE event contains no data field",
        )),
        // B70 目录变更通知同样不在替身提取语义内（替身只回响应）。
        SsePayload::ListChanged => Err(TransportError::send_failed(
            "SSE event contains no data field",
        )),
        SsePayload::Skipped => Err(TransportError::send_failed(
            "SSE event contains no data field",
        )),
    }
}

#[test]
fn test_extract_sse_data_single_line() {
    let event = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}";
    let result = sse_response_for_test(event).unwrap();
    assert_eq!(result.jsonrpc, "2.0");
    assert_eq!(result.id, serde_json::Value::Number(1.into()));
    assert!(result.result.is_some());
}

#[test]
fn test_extract_sse_data_no_event_type() {
    let event = "data: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}";
    let result = sse_response_for_test(event).unwrap();
    assert_eq!(result.jsonrpc, "2.0");
    assert_eq!(result.id, serde_json::Value::Number(2.into()));
}

#[test]
fn test_extract_sse_data_no_space_after_colon() {
    let event = "data:{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":null}";
    let result = sse_response_for_test(event).unwrap();
    assert_eq!(result.id, serde_json::Value::Number(3.into()));
}

#[test]
fn test_extract_sse_data_multi_line() {
    let event = "data: {\"jsonrpc\":\"2.0\",\ndata: \"id\":4,\"result\":{}}";
    let result = sse_response_for_test(event).unwrap();
    assert_eq!(result.jsonrpc, "2.0");
    // Multi-line data is joined with \n → valid JSON
    assert!(result.result.is_some());
}

#[test]
fn test_extract_sse_data_error_response() {
    let event =
        "data: {\"jsonrpc\":\"2.0\",\"id\":5,\"error\":{\"code\":-32600,\"message\":\"bad\"}}";
    let result = sse_response_for_test(event).unwrap();
    assert!(result.error.is_some());
    assert_eq!(result.error.unwrap().code, -32600);
}

#[test]
fn test_extract_sse_data_no_data_field() {
    let event = "event: message\nid: 123";
    let result = sse_response_for_test(event);
    assert!(result.is_err());
    assert!(result.unwrap_err().message.contains("no data field"));
}

#[test]
fn test_extract_sse_data_ignores_comments() {
    let event = ": this is a comment\ndata: {\"jsonrpc\":\"2.0\",\"id\":6,\"result\":true}";
    let result = sse_response_for_test(event).unwrap();
    assert_eq!(result.id, serde_json::Value::Number(6.into()));
}

// id + method 并存 = server→client 请求（JSON-RPC 响应
// 永不携带 method）。旧形态：serde 忽略未知 method 字段 → 被解析成
// result=None 的「响应」返回——id 撞车即被吞成本请求的空成功。
// B68：抽出 id/method 交调用方回 -32601（此前静默跳过）。
#[test]
fn bug56_sse_server_to_client_request_is_extracted() {
    let req = r#"{"jsonrpc":"2.0","id":9,"method":"sampling/createMessage","params":{"n":1}}"#;
    match response_payload(req).unwrap() {
        SsePayload::ServerRequest { id, method, params } => {
            assert_eq!(id, serde_json::json!(9), "id 原样抽出（数字态）");
            assert_eq!(method, "sampling/createMessage");
            // B63：params 一并带出（入站处理器消费 message/requestedSchema）。
            assert_eq!(params, Some(serde_json::json!({"n": 1})));
        }
        other => panic!("server-to-client request must extract id+method, got {other:?}"),
    }
    // 字符串 id 形态同样透传；params 缺失 = None。
    let req_str = r#"{"jsonrpc":"2.0","id":"srv-1","method":"roots/list"}"#;
    match response_payload(req_str).unwrap() {
        SsePayload::ServerRequest { id, method, params } => {
            assert_eq!(id, serde_json::json!("srv-1"));
            assert_eq!(method, "roots/list");
            assert_eq!(params, None);
        }
        other => panic!("string-id server request must extract, got {other:?}"),
    }
    // 对照：无 id 通知照旧 Skipped；带 result 的响应照旧 Response。
    let notif = r#"{"jsonrpc":"2.0","method":"notifications/message","params":{}}"#;
    assert!(matches!(
        response_payload(notif).unwrap(),
        SsePayload::Skipped
    ));
    let resp = r#"{"jsonrpc":"2.0","id":1,"result":{"ok":true}}"#;
    assert!(matches!(
        response_payload(resp).unwrap(),
        SsePayload::Response(_)
    ));
}

// B70：tools/list_changed 通知 = ListChanged（调用方置旗重拉工具目录），
// 其余通知照旧 Skipped——分类粒度只此一档，不泛化。
#[test]
fn b70_response_payload_classifies_list_changed_notification() {
    let changed = r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#;
    assert!(matches!(
        response_payload(changed).unwrap(),
        SsePayload::ListChanged
    ));
    // 对照：notifications/ 前缀的其余通知仍 Skipped。
    let progress = r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}"#;
    assert!(matches!(
        response_payload(progress).unwrap(),
        SsePayload::Skipped
    ));
    let msg = r#"{"jsonrpc":"2.0","method":"notifications/message","params":{}}"#;
    assert!(matches!(
        response_payload(msg).unwrap(),
        SsePayload::Skipped
    ));
}

// B70：SSE 流里 list_changed 通知先于真响应到达 → 响应正常返回 +
// transport 旗标置位（client 在请求出口轮询消费）；旗标一次性。
#[tokio::test]
async fn b70_sse_list_changed_notification_sets_transport_flag() {
    use wiremock::matchers::{method, path};

    let server = MockServer::start().await;
    let body = "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":11,\"result\":{\"tools\":[]}}\n\n";
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(body, "text/event-stream")
                .append_header("Mcp-Session-Id", "sess-b70"),
        )
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    assert!(!t.take_tools_changed(), "初始无变更");
    let resp = t.send(&w4c_request("tools/list", 11), 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(11.into()));
    assert!(resp.result.is_some());
    assert!(t.take_tools_changed(), "流内通知必须置旗");
    assert!(!t.take_tools_changed(), "旗标一次性消费");
    t.close().await.unwrap();
}

// ---------------------------------------------------------------------------
// Session ID handling
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_session_id_cleared_on_close() {
    let mut transport = HttpTransport::new("http://localhost:8080/mcp").expect("client build");
    transport.connect().await.unwrap();
    transport.session_id = Some("test-session-123".to_string());

    transport.close().await.unwrap();
    assert!(transport.session_id.is_none());
}

// ---------------------------------------------------------------------------
// Additional SSE parsing edge cases
// ---------------------------------------------------------------------------

#[test]
fn test_extract_sse_data_skips_empty_data_line() {
    // A "data:" line with only whitespace must be ignored, leaving no usable
    // data field → error rather than an empty-string parse.
    let event = "data:   \ndata: {\"jsonrpc\":\"2.0\",\"id\":7,\"result\":true}";
    let result = sse_response_for_test(event).unwrap();
    assert_eq!(result.id, serde_json::Value::Number(7.into()));
}

#[test]
fn test_extract_sse_data_only_empty_data_is_error() {
    // Every data line is empty/whitespace → treated as no data field.
    let event = "data:\ndata:   ";
    let result = sse_response_for_test(event);
    assert!(result.is_err());
    assert!(result.unwrap_err().message.contains("no data field"));
}

#[test]
fn test_extract_sse_data_ignores_retry_and_id_lines() {
    // SSE control fields retry: and id: must be silently ignored.
    let event = "retry: 5000\nid: abc-123\ndata: {\"jsonrpc\":\"2.0\",\"id\":8,\"result\":{}}";
    let result = sse_response_for_test(event).unwrap();
    assert_eq!(result.id, serde_json::Value::Number(8.into()));
    assert!(result.result.is_some());
}

#[test]
fn test_extract_sse_data_multi_field_concatenation() {
    // Multiple data lines are joined with '\n' to form one JSON document.
    let event = "data: {\"jsonrpc\":\"2.0\",\ndata: \"id\":9,\ndata: \"result\":{\"v\":1}}";
    let result = sse_response_for_test(event).unwrap();
    assert_eq!(result.jsonrpc, "2.0");
    assert_eq!(result.id, serde_json::Value::Number(9.into()));
}

#[test]
fn test_extract_sse_data_trims_whitespace_around_data() {
    // Leading/trailing whitespace on each data line is trimmed.
    let event = "data:   {\"jsonrpc\":\"2.0\",\"id\":10,\"result\":{}}   ";
    let result = sse_response_for_test(event).unwrap();
    assert_eq!(result.id, serde_json::Value::Number(10.into()));
}

#[test]
fn test_extract_sse_data_string_id() {
    // JSON-RPC id can be a string (MCP allows string|number|null).
    let event = "data: {\"jsonrpc\":\"2.0\",\"id\":\"req-xyz\",\"result\":{\"ok\":true}}";
    let result = sse_response_for_test(event).unwrap();
    assert_eq!(result.id, serde_json::Value::String("req-xyz".to_string()));
}

#[test]
fn test_extract_sse_data_empty_event_text_is_error() {
    assert!(sse_response_for_test("").is_err());
    assert!(sse_response_for_test("   ").is_err());
}

#[test]
fn test_extract_sse_data_blank_lines_between_fields() {
    // Real SSE can have blank separators; lines() drops empty lines, and the
    // data: field is still extracted.
    let event = "\nevent: message\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":11,\"result\":{}}\n";
    let result = sse_response_for_test(event).unwrap();
    assert_eq!(result.id, serde_json::Value::Number(11.into()));
}

#[test]
fn test_extract_sse_data_comment_only_is_error() {
    // A comment line (starting with ':') and nothing else → no data field.
    let event = ": keep-alive comment";
    let result = sse_response_for_test(event);
    assert!(result.is_err());
}

#[test]
fn test_extract_sse_data_case_sensitive_prefix() {
    // The "data:" prefix is case-sensitive — "Data:" must not be treated as a
    // data field, so this event has no usable data.
    let event = "Data: {\"jsonrpc\":\"2.0\",\"id\":12,\"result\":{}}";
    let result = sse_response_for_test(event);
    assert!(result.is_err());
}

#[test]
fn test_extract_sse_data_error_with_data_field() {
    // A data field carrying a JSON-RPC error should parse successfully and
    // expose the error object.
    let event = "data: {\"jsonrpc\":\"2.0\",\"id\":13,\"error\":{\"code\":-32700,\"message\":\"parse error\"}}";
    let result = sse_response_for_test(event).unwrap();
    let err = result.error.expect("error should be present");
    assert_eq!(err.code, -32700);
    assert_eq!(err.message, "parse error");
}

// ---------------------------------------------------------------------------
// Transport lifecycle / not-connected paths
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_close_before_connect_is_ok() {
    let mut transport = HttpTransport::new("http://localhost:8080/mcp").expect("client build");
    // close() without connect() must succeed and leave disconnected.
    transport.close().await.unwrap();
    assert!(!transport.is_connected());
}

#[tokio::test]
async fn test_send_after_close_fails() {
    let mut transport = HttpTransport::new("http://localhost:8080/mcp").expect("client build");
    transport.connect().await.unwrap();
    transport.close().await.unwrap();

    let req = TransportRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "ping".to_string(),
        params: None,
    };
    let result = transport.send(&req, 1000).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().message.contains("not connected"));
}

#[tokio::test]
async fn test_connect_sets_connected_flag() {
    let mut transport = HttpTransport::new("http://localhost:8080/mcp").expect("client build");
    assert!(!transport.is_connected());
    transport.connect().await.unwrap();
    assert!(transport.is_connected());
}

// ===========================================================================
// 补测：send() 真实 HTTP 往返（wiremock）——JSON 分支 /
// 空体 / 解析失败 / SSE 流 / 会话 ID 回传 / 202 / 5xx / 连接失败 / 缺 content-type
// ===========================================================================

use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn w4c_request(method: &str, id: i64) -> TransportRequest {
    TransportRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(serde_json::Value::Number(id.into())),
        method: method.to_string(),
        params: None,
    }
}

fn w4c_notification(method: &str) -> TransportRequest {
    TransportRequest {
        jsonrpc: "2.0".to_string(),
        id: None, // notifications carry no id
        method: method.to_string(),
        params: None,
    }
}

#[tokio::test]
async fn test_w4c_http_send_json_response_round_trip() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "jsonrpc": "2.0", "id": 7, "result": {"tools": [{"name": "t1"}]}
        })))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let resp = t.send(&w4c_request("tools/list", 7), 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(7.into()));
    assert!(resp.result.is_some());
    assert_eq!(resp.result.unwrap()["tools"][0]["name"], "t1");
    t.close().await.unwrap();
}

// 空体成功同 202 臂纪律：通知（无 id）可容忍（部分 server 对通知回 200
// 空体而非 202）；带 id 请求 200 却不带 JSON-RPC 响应 = 规范违例，响亮
// 报错不静默合成。
#[tokio::test]
async fn test_http_empty_body_notification_synthesizes_success() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_string(""))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let resp = t
        .send(&w4c_notification("notifications/initialized"), 5000)
        .await
        .unwrap();
    assert!(resp.result.is_some());
    assert!(resp.error.is_none());
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_http_empty_body_id_bearing_request_is_protocol_violation() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_string(""))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let err = t
        .send(&w4c_request("tools/call", 3), 5000)
        .await
        .unwrap_err();
    assert!(
        err.message.contains("protocol violation"),
        "带 id 请求空体 200 必须报规范违例: {err}"
    );
    assert!(
        err.message.contains("empty response body"),
        "错误须带空体定性: {err}"
    );
    assert!(err.message.contains("tools/call"), "错误须带方法名: {err}");
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_w4c_http_send_invalid_json_maps_send_failed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<<<not-json"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let err = t.send(&w4c_request("x", 1), 5000).await.unwrap_err();
    assert!(err.message.contains("Failed to parse JSON response"));
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_w4c_http_send_sse_stream_parsed() {
    let server = MockServer::start().await;
    let body =
        "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{\"ok\":true}}\r\n\r\n";
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let resp = t.send(&w4c_request("initialize", 9), 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(9.into()));
    assert_eq!(resp.result.unwrap()["ok"], true);
    t.close().await.unwrap();
}

#[tokio::test]
async fn bug56_http_sse_server_request_before_response_is_skipped() {
    // SSE 流里 server→client 请求（id+method 并存，id=9
    // 与我方请求撞车）先于真响应。旧形态：被解析成 result=None 的「响应」
    // 返回 → 断言 unwrap panic；修复后：跳过，第二个事件正常返回。
    let server = MockServer::start().await;
    let body = "event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"sampling/createMessage\",\"params\":{}}\r\n\r\n\
                event: message\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{\"ok\":true}}\r\n\r\n";
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let resp = t.send(&w4c_request("initialize", 9), 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(9.into()));
    assert_eq!(resp.result.unwrap()["ok"], true);
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_w4c_http_send_sse_stream_without_data_is_error() {
    let server = MockServer::start().await;
    let body = "event: message\r\n: only a comment\r\n\r\n";
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let err = t.send(&w4c_request("x", 4), 5000).await.unwrap_err();
    // 流结束（EOF）→ buffer 里只剩注释行 → no data field
    assert!(err.message.contains("no data field") || err.message.contains("ended without data"));
    t.close().await.unwrap();
}

// 202 只对通知（无 id）合成成功；带 id 请求收到 202 = 规范违例（202
// 保留给通知，永不会有响应）——合成空成功会静默吞调用（tools/call →
// 空 CallToolResult 且 is_error=false 直喂模型），必须响亮报错。
#[tokio::test]
async fn test_http_202_notification_synthesizes_success() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(202))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let resp = t
        .send(&w4c_notification("notifications/initialized"), 5000)
        .await
        .unwrap();
    assert!(resp.result.is_some());
    assert!(resp.error.is_none());
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_http_202_id_bearing_request_is_protocol_violation() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(202))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let err = t
        .send(&w4c_request("tools/call", 5), 5000)
        .await
        .unwrap_err();
    assert!(
        err.message.contains("protocol violation"),
        "带 id 请求收到 202 必须报规范违例: {err}"
    );
    assert!(err.message.contains("202"), "错误须带状态定性: {err}");
    assert!(err.message.contains("tools/call"), "错误须带方法名: {err}");
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_w4c_http_send_error_status_maps_send_failed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(500).set_body_string("server exploded"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let err = t.send(&w4c_request("x", 1), 5000).await.unwrap_err();
    assert!(err.message.contains("HTTP 500"));
    assert!(err.message.contains("server exploded"));
    t.close().await.unwrap();
}

/// R845 回归锁：错误体**有界摄取**。超大错误体（>读帽 256KB / >消息帽
/// 8KB）不得整包进错误串——头部定性信息保留（prefix 截断）、尾部丢弃、
/// 带诚实截断注记。旧形态 `response.text()` 无上界：坏服务器/反代的巨型
/// 错误体整包进内存并全量进错误串（错误串直达日志与模型上下文）。
#[tokio::test]
async fn test_r845_error_body_bounded_ingestion() {
    let server = MockServer::start().await;
    // 512KB 体：头部定性标记 + 尾部标记——断言头部保留、尾部（连同尾部
    // 标记）被截掉。
    let body = format!(
        "upstream failure HEAD-MARKER {} TAIL-MARKER",
        "x".repeat(512 * 1024)
    );
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(500).set_body_string(body))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let err = t.send(&w4c_request("x", 1), 10000).await.unwrap_err();
    assert!(err.message.contains("HTTP 500"), "{err}");
    assert!(
        err.message.contains("HEAD-MARKER"),
        "头部定性信息须保留: {}",
        &err.message[..err.message.len().min(200)]
    );
    assert!(
        !err.message.contains("TAIL-MARKER"),
        "超大错误体尾部不得进错误串: len={}",
        err.message.len()
    );
    assert!(
        err.message.contains("[error body truncated]"),
        "截断须诚实注记: len={}",
        err.message.len()
    );
    // 错误串整体有界（消息帽 8KB + 注记 + 状态行）。
    assert!(
        err.message.len() < 16 * 1024,
        "错误串不得接近读取帽量级: len={}",
        err.message.len()
    );
    t.close().await.unwrap();
}

/// BUG-20261114-046 回归锁：成功路径响应体有帽摄取（JSON 臂）。此前
/// `response.text()` 字节无界——reqwest 请求总超时只约束时间不约束体积，
/// 崩溃/被替换的 MCP 服务器在快管道超时窗口内可把 GB 级 body 灌进网关
/// 内存。修复 = `capped_response_body` 16MB 帽（与 stdio 侧
/// MAX_RESPONSE_LINE_BYTES 对称——单条 JSON-RPC 响应同语义载荷），超帽
/// 读入中途断开 + 诚实 hard error（成功路径不得截断）。
#[tokio::test]
async fn bug_20261114_046_json_body_over_cap_is_honest_error() {
    let server = MockServer::start().await;
    // 合法 TransportResponse 形态但载荷超 16MB 帽——修复前整包读入且解析
    // 成功（Ok），修复后读入中途断开（Err 带 cap 定性）。
    let body = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"pad\":\"{}\"}}}}",
        "A".repeat(17 * 1024 * 1024)
    );
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_string(body))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let err = t
        .send(&w4c_request("tools/list", 1), 15000)
        .await
        .unwrap_err();
    assert!(
        err.message.contains("response body exceeds"),
        "超帽须诚实 hard error: {err}"
    );
    assert!(
        !err.message.contains("AAAA"),
        "截断载荷不得整包进错误串: len={}",
        err.message.len()
    );
    t.close().await.unwrap();
}

/// BUG-20261114-046 回归锁（SSE 臂）：未终结事件缓冲同受 16MB 帽。正常
/// 流逐事件消费排干、buffer 只持有未消费尾（既有
/// `test_w4c_http_send_sse_stream_parsed` 锁小事件路径）；涨破帽 = 单事件
/// 迟迟不带终结符（服务器输出不可信），诚实报错不静默整包进内存。
#[tokio::test]
async fn bug_20261114_046_sse_event_over_cap_is_honest_error() {
    let server = MockServer::start().await;
    // 第一事件 data 17MB（非 JSON 垃圾载荷）；其后合法响应事件。修复前：
    // 第一事件 Skipped、第二事件返回 Ok——巨事件静默整包过内存；修复后：
    // buffer 涨破帽即 Err。
    let body = format!(
        "data: {}\r\n\r\ndata: {{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{{\"ok\":true}}}}\r\n\r\n",
        "x".repeat(17 * 1024 * 1024)
    );
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let err = t
        .send(&w4c_request("initialize", 7), 15000)
        .await
        .unwrap_err();
    assert!(
        err.message.contains("SSE event exceeds"),
        "SSE 未终结事件超帽须诚实报错: {err}"
    );
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_w4c_http_send_connection_failure_maps_send_failed() {
    // 指向必然拒绝连接的端口
    let mut t = HttpTransport::new("http://127.0.0.1:1/mcp").expect("client build");
    t.connect().await.unwrap();
    let err = t.send(&w4c_request("x", 1), 2000).await.unwrap_err();
    assert!(err.message.contains("HTTP request failed"));
}

#[tokio::test]
async fn test_w4c_http_session_id_echoed_on_subsequent_requests() {
    let server = MockServer::start().await;
    // wiremock 按挂载顺序取第一个匹配的 mock：带 header 的请求必须先挂
    // 第二个请求：必须带上 Mcp-Session-Id: sid-abc
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(header("Mcp-Session-Id", "sid-abc"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"jsonrpc":"2.0","id":2,"result":{"echo":true}})),
        )
        .mount(&server)
        .await;
    // 第一个请求（无 session header 落到这里）：响应头里发 Mcp-Session-Id
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("mcp-session-id", "sid-abc")
                .set_body_json(serde_json::json!({"jsonrpc":"2.0","id":1,"result":{}})),
        )
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let r1 = t.send(&w4c_request("initialize", 1), 5000).await.unwrap();
    assert!(r1.result.is_some());
    assert_eq!(t.session_id.as_deref(), Some("sid-abc"));

    let r2 = t.send(&w4c_request("tools/list", 2), 5000).await.unwrap();
    assert_eq!(r2.result.unwrap()["echo"], true);
    t.close().await.unwrap();
    // close 清掉 session id
    assert!(t.session_id.is_none());
}

/// 带会话 id 的 404 = 会话过期（BUG-20261108-016）：清残留 sid + 报
/// session_expired，client 层据此重握手。无此识别时 sid 永久残留，
/// server 重启后已挂载工具对每个调用永久 404。
#[tokio::test]
async fn test_http_404_with_session_clears_sid_and_reports_session_expired() {
    let server = MockServer::start().await;
    // 带 session 头的请求 → 404（server 终止会话的规范形态）
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(header("Mcp-Session-Id", "sid-dead"))
        .respond_with(ResponseTemplate::new(404).set_body_string("session not found"))
        .mount(&server)
        .await;
    // 无 session 头的请求 → 200 + 指派会话
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("mcp-session-id", "sid-dead")
                .set_body_json(serde_json::json!({"jsonrpc":"2.0","id":1,"result":{}})),
        )
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let r1 = t.send(&w4c_request("initialize", 1), 5000).await.unwrap();
    assert!(r1.result.is_some());
    assert_eq!(t.session_id.as_deref(), Some("sid-dead"));

    let err = t
        .send(&w4c_request("tools/list", 2), 5000)
        .await
        .unwrap_err();
    assert!(
        err.is_session_expired(),
        "带会话 id 的 404 必须报 session_expired，实际: {err}"
    );
    // 残留会话 id 必须已清（下次请求从无会话态开始，重握手建新会话）。
    assert!(t.session_id.is_none());
    t.close().await.unwrap();
}

/// 无会话 id 的 404 = 端点/路径错——保持旧 send_failed 形态，不误报
/// 会话过期（识别闸只在 session_id 在场时生效）。
#[tokio::test]
async fn test_http_404_without_session_keeps_plain_send_failed() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/gone"))
        .respond_with(ResponseTemplate::new(404).set_body_string("no such endpoint"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/gone", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let err = t
        .send(&w4c_request("tools/list", 1), 5000)
        .await
        .unwrap_err();
    assert!(!err.is_session_expired());
    assert!(err.message.contains("HTTP 404"));
    assert!(err.message.contains("no such endpoint"));
    t.close().await.unwrap();
}

/// BUG-20261123-028 附带面回归锁：错误响应头里的 Mcp-Session-Id 不得
/// 捕获。此前捕获在状态判定前无条件执行——500 响应若混入会话头（反代
/// 噪声 / server 回退头）会顶掉当前活会话 id，后续请求全部 404 触发
/// 无谓重握手。会话指派按规范只发生在成功响应。
#[tokio::test]
async fn test_http_error_response_session_header_not_captured() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(
            ResponseTemplate::new(500)
                .set_body_string("boom")
                .insert_header("mcp-session-id", "sid-evil"),
        )
        .mount(&server)
        .await;

    // 无既有会话：错误响应不得凭空建立会话。
    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let err = t
        .send(&w4c_request("tools/list", 1), 5000)
        .await
        .unwrap_err();
    assert!(err.message.contains("HTTP 500"));
    assert!(
        t.session_id.is_none(),
        "错误响应头里的会话 id 不得捕获，实际: {:?}",
        t.session_id
    );

    // 有既有活会话：错误响应头不得顶掉它。
    t.session_id = Some("sid-live".to_string());
    let _ = t.send(&w4c_request("tools/list", 2), 5000).await;
    assert_eq!(
        t.session_id.as_deref(),
        Some("sid-live"),
        "错误响应不得覆盖活会话 id"
    );
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_w4c_http_send_without_content_type_still_parses_json() {
    // 无 content-type 头 → 按空串处理 → 走 JSON 解析分支
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string(r#"{"jsonrpc":"2.0","id":11,"result":{"plain":1}}"#),
        )
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let resp = t.send(&w4c_request("x", 11), 5000).await.unwrap();
    assert_eq!(resp.result.unwrap()["plain"], 1);
    t.close().await.unwrap();
}

// ===========================================================================
// 补测：SSE LF 分隔（"\n\n"）/ 空流 EOF / 响应体截断读取失败
// ===========================================================================

#[tokio::test]
async fn test_s1_http_send_sse_lf_only_delimiter() {
    // Existing SSE tests use CRLF bodies, so the `buffer.find("\n\n")` fast
    // path never fires. LF-only framing must hit it.
    let server = MockServer::start().await;
    let body = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":31,\"result\":{\"lf\":true}}\n\n";
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let resp = t.send(&w4c_request("initialize", 31), 5000).await.unwrap();
    assert_eq!(resp.result.unwrap()["lf"], true);
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_s1_http_send_sse_empty_stream_maps_ended_without_data() {
    // Truly empty SSE body → EOF with an empty buffer → the dedicated
    // "stream ended without data" error (not the no-data-field parse error).
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("", "text/event-stream"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let err = t.send(&w4c_request("x", 32), 5000).await.unwrap_err();
    assert!(
        err.message.contains("ended without data"),
        "got: {}",
        err.message
    );
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_s1_http_send_truncated_body_maps_read_failure() {
    // Raw socket server that advertises Content-Length: 100 but sends 5 bytes
    // and closes → reqwest text() fails mid-body → "Failed to read response".
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server_thread = std::thread::spawn(move || {
        if let Ok((mut sock, _)) = listener.accept() {
            let mut buf = [0u8; 8192];
            let _ = sock.read(&mut buf); // drain the request (best effort)
            let resp = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\nConnection: close\r\n\r\nshort";
            let _ = sock.write_all(resp);
            let _ = sock.flush();
            let _ = sock.shutdown(std::net::Shutdown::Both);
        }
    });

    let mut t = HttpTransport::new(format!("http://{}/mcp", addr)).expect("client build");
    t.connect().await.unwrap();
    let err = t.send(&w4c_request("x", 33), 5000).await.unwrap_err();
    assert!(
        err.message.contains("Failed to read response"),
        "got: {}",
        err.message
    );
    server_thread.join().unwrap();
}

// ===========================================================================
// 收官批 B 段：McpServerConfig.headers 消费化——解析规则 /
// vault:/env: 引用现查 / 保留头过滤 / Debug 掩码 / wiremock 头实发。
// 全局 vault 解析器槽位是进程单例：与 stdio 测试共用 VAULT_SLOT_LOCK。
// ===========================================================================

use crate::stdio_transport::tests::VAULT_SLOT_LOCK;

#[test]
fn test_b_header_pairs_parse_rules() {
    let _guard = VAULT_SLOT_LOCK.lock().unwrap();
    // 字面量原样 + 值两侧 trim + 头名 trim。
    let out = resolved_header_pairs(&["Authorization: Bearer abc".into(), "X-A:  v1  ".into()]);
    assert_eq!(
        out,
        vec![
            ("Authorization".into(), "Bearer abc".into()),
            ("X-A".into(), "v1".into())
        ]
    );

    // 非法行跳过：缺冒号 / 头名空 / 头名含空白。
    let out = resolved_header_pairs(&[
        "no-colon-line".into(),
        ": value-only".into(),
        "Bad Name: v".into(),
        "Good: v".into(),
    ]);
    assert_eq!(out, vec![("Good".into(), "v".into())]);
}

#[test]
fn test_b_header_pairs_same_name_later_wins() {
    let _guard = VAULT_SLOT_LOCK.lock().unwrap();
    // 同名头（大小写不敏感）后行胜——reqwest 追加语义下鉴权头两行必坏，
    // 必须在列表里归一为单条。
    let out = resolved_header_pairs(&[
        "authorization: old".into(),
        "Authorization: new".into(),
        "X-Other: keep".into(),
    ]);
    assert_eq!(
        out,
        vec![
            ("authorization".into(), "new".into()),
            ("X-Other".into(), "keep".into())
        ],
        "鉴权头必须只剩一条且取后值"
    );
}

#[test]
fn test_b_header_pairs_reserved_session_id_skipped() {
    let _guard = VAULT_SLOT_LOCK.lock().unwrap();
    // Mcp-Session-Id 是协议保留头（server 指派）——配置行 WARN 跳过。
    let out = resolved_header_pairs(&[
        "Mcp-Session-Id: forged".into(),
        "mcp-session-id: forged2".into(),
        "X-Keep: v".into(),
    ]);
    assert_eq!(out, vec![("X-Keep".into(), "v".into())]);
}

#[test]
fn test_b_header_pairs_failed_reference_skips_row_only() {
    let _guard = VAULT_SLOT_LOCK.lock().unwrap();
    // 引用解析失败只跳过该行，不毒化其余行（语义同 stdio env）。
    let out = resolved_header_pairs(&[
        "X-Bad: vault:definitely-missing-alias-b1".into(),
        "X-Good: plain".into(),
    ]);
    assert_eq!(out, vec![("X-Good".into(), "plain".into())]);
}

#[test]
fn test_b_header_pairs_vault_reference_resolved() {
    let _guard = VAULT_SLOT_LOCK.lock().unwrap();
    // vault: 引用：装测试解析器后现查（镜像 stdio resolved_env 先例）。
    nemesis_config::set_global_vault_resolver(std::sync::Arc::new(|alias| {
        if alias == "mcp-hdr-token" {
            Ok(Zeroizing::new("vaulted-hdr-value".to_string()))
        } else {
            Err(format!("别名不存在: {alias}"))
        }
    }));
    let out = resolved_header_pairs(&["X-Auth: vault:mcp-hdr-token".into()]);
    nemesis_config::clear_global_vault_resolver();
    assert_eq!(out, vec![("X-Auth".into(), "vaulted-hdr-value".into())]);
}

#[test]
fn test_b_header_pairs_resolved_value_control_chars_skipped() {
    let _guard = VAULT_SLOT_LOCK.lock().unwrap();
    // BUG-20261123-013：解析后真值补校验——validate_mcp_header_line 只验
    // 行语法（头名/引用名形态），env:/vault:/yaml: 解析出的真值可携带
    // 换行/控制字符：原样注入会在每请求报不点名的 builder error（reqwest
    // builder poison），server 表现为「整 server 挂但看不出为什么」。非法对
    // WARN 跳过；tab 放行（HeaderValue 允许）。
    nemesis_config::set_global_vault_resolver(std::sync::Arc::new(|alias| match alias {
        "mcp-hdr-multiline" => Ok(Zeroizing::new("tok\nen".to_string())),
        "mcp-hdr-ctl" => Ok(Zeroizing::new("a\u{1}b".to_string())),
        "mcp-hdr-good" => Ok(Zeroizing::new("tok\ttab-ok".to_string())),
        _ => Err(format!("别名不存在: {alias}")),
    }));
    let out = resolved_header_pairs(&[
        "X-Multi: vault:mcp-hdr-multiline".into(),
        "X-Ctl: vault:mcp-hdr-ctl".into(),
        "X-Tab: vault:mcp-hdr-good".into(),
        "X-Plain: keep".into(),
    ]);
    nemesis_config::clear_global_vault_resolver();
    assert_eq!(
        out,
        vec![
            ("X-Tab".into(), "tok\ttab-ok".into()),
            ("X-Plain".into(), "keep".into()),
        ],
        "解析后含换行/控制字符的值必须跳过；tab 放行（HeaderValue 允许）"
    );

    // 字面量转义换行同闸：TOML/JSON 基本串 "\n" 落成真换行，行语法校验
    // 不拦值段内容——同一补校验兜住。
    let out = resolved_header_pairs(&["X-Lit: line1\nline2".into(), "X-Keep: v".into()]);
    assert_eq!(out, vec![("X-Keep".into(), "v".into())]);
}

#[tokio::test]
// 锁必须横跨 await（serialize 的正是 connect/send 期间的进程 env 态）；
// 锁内只 await 自方 wiremock/transport，无其他测试会反向等这把锁——无死锁面。
#[allow(clippy::await_holding_lock)]
async fn test_b_headers_env_reference_e2e_wiremock() {
    // env: 引用全链路：解析 → connect 现查 → send 实发 → wiremock 断言头到达。
    // 进程 env 是全局态：唯一变量名 + VAULT_SLOT_LOCK 串行（set_var 在
    // edition 2024 是 unsafe——先例 s9_tests.rs 同款）。
    let _guard = VAULT_SLOT_LOCK.lock().unwrap();
    const VAR: &str = "NB_MCP_HDR_E2E_KEY";
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(header("X-Api-Key", "e2e-hdr-secret"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"jsonrpc":"2.0","id":41,"result":{"ok":true}})),
        )
        .mount(&server)
        .await;

    // SAFETY: 锁内唯一变量名设/还原；并行测试不读该变量。
    unsafe {
        std::env::set_var(VAR, "e2e-hdr-secret");
    }
    let mut t = HttpTransport::with_headers(
        format!("{}/mcp", server.uri()),
        vec![format!("X-Api-Key: env:{VAR}")],
    )
    .expect("client build");
    // connect 现查发生在 env 变量仍在场时——时序即语义。
    t.connect().await.unwrap();
    let result = t.send(&w4c_request("ping", 41), 5000).await;
    unsafe {
        std::env::remove_var(VAR);
    }

    let resp = result.expect("env: 引用的头应实发并拿到 200");
    assert_eq!(resp.result.unwrap()["ok"], true);
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_b_headers_literal_e2e_and_session_id_not_forged() {
    // 字面量头实发 + 保留头不伪造会话身份：配置里写 Mcp-Session-Id 必须被
    // 过滤，第二跳只带 server 指派的真 session id（received_requests 全量
    // 校验，防 reqwest 追加语义产出重复头）。
    let server = MockServer::start().await;
    // 挂载顺序即优先级（wiremock 取第一个匹配）：带会话头的第二跳 mock 先挂，
    // 通用 mock（指派 session id）后挂——否则第二跳也落进通用 mock。
    // 第一跳：回 set-cookie 式指派 session id。
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(header("X-Tenant", "acme"))
        .and(header("Mcp-Session-Id", "sid-real"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"jsonrpc":"2.0","id":2,"result":{"echo":true}})),
        )
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .and(header("X-Tenant", "acme"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("mcp-session-id", "sid-real")
                .set_body_json(serde_json::json!({"jsonrpc":"2.0","id":1,"result":{}})),
        )
        .mount(&server)
        .await;

    let mut t = HttpTransport::with_headers(
        format!("{}/mcp", server.uri()),
        vec![
            "X-Tenant: acme".into(),
            "Mcp-Session-Id: forged-by-config".into(),
        ],
    )
    .expect("client build");
    t.connect().await.unwrap();
    let r1 = t.send(&w4c_request("initialize", 1), 5000).await.unwrap();
    assert!(r1.result.is_some());
    let r2 = t.send(&w4c_request("tools/list", 2), 5000).await.unwrap();
    assert_eq!(r2.result.unwrap()["echo"], true);
    t.close().await.unwrap();

    // 全量校验：每个请求的 Mcp-Session-Id 头值都只能是 server 指派的真值。
    let received = server.received_requests().await.expect("received requests");
    assert_eq!(received.len(), 2, "两跳都应到达");
    for (i, req) in received.iter().enumerate() {
        let values: Vec<String> = req
            .headers
            .get_all("mcp-session-id")
            .iter()
            .filter_map(|v| std::str::from_utf8(v.as_bytes()).ok())
            .map(|s| s.to_ascii_lowercase())
            .collect();
        if i == 0 {
            assert!(values.is_empty(), "第一跳不该带会话头: {values:?}");
        } else {
            assert_eq!(values, vec!["sid-real"], "第二跳只带真会话 id");
        }
    }
}

#[tokio::test]
async fn test_b_debug_masks_resolved_header_values() {
    // 掩码锁：解析后的头值（凭据真值）永不进 Debug 输出——日志/错误路径
    // 即使 {:?} 整个 transport 也不泄露字节。
    let mut t = HttpTransport::with_headers(
        "http://127.0.0.1:9/mcp",
        vec!["Authorization: Bearer super-secret-value".into()],
    )
    .expect("client build");
    t.connect().await.unwrap();
    let dbg = format!("{:?}", t);
    assert!(
        !dbg.contains("super-secret-value"),
        "Debug 不得含头值: {dbg}"
    );
    assert!(dbg.contains("<redacted:"), "Debug 应显式掩码: {dbg}");
    assert!(dbg.contains("Authorization"), "头名可以出现（值掩码）");
    t.close().await.unwrap();
    // close 后 resolved_headers 清空——Debug 亦无残留。
    let dbg2 = format!("{:?}", t);
    assert!(!dbg2.contains("<redacted:"), "close 应清空解析头");
}

#[tokio::test]
// 锁必须横跨 await（serialize 的正是 connect 期间的进程级全局解析器槽位）；
// 锁内只 await 自方 transport，无其他测试会反向等这把锁——无死锁面。
#[allow(clippy::await_holding_lock)]
async fn test_b_close_clears_resolved_headers_and_reconnect_refreshes() {
    // close 清空解析值；重连现查——引用轮换后重连拿到新值（现查语义）。
    let _guard = VAULT_SLOT_LOCK.lock().unwrap();
    let mut t = HttpTransport::with_headers(
        "http://127.0.0.1:9/mcp",
        vec!["X-Token: vault:b-refresh-alias".into()],
    )
    .expect("client build");
    nemesis_config::set_global_vault_resolver(std::sync::Arc::new(|alias| {
        if alias == "b-refresh-alias" {
            Ok(Zeroizing::new("v1".to_string()))
        } else {
            Err(format!("别名不存在: {alias}"))
        }
    }));
    t.connect().await.unwrap();
    assert_eq!(t.resolved_headers, vec![("X-Token".into(), "v1".into())]);

    // 轮换 vault 值 → close → 重连 → 新值。
    nemesis_config::set_global_vault_resolver(std::sync::Arc::new(|alias| {
        if alias == "b-refresh-alias" {
            Ok(Zeroizing::new("v2-rotated".to_string()))
        } else {
            Err(format!("别名不存在: {alias}"))
        }
    }));
    t.close().await.unwrap();
    assert!(t.resolved_headers.is_empty(), "close 应清空解析头");
    t.connect().await.unwrap();
    assert_eq!(
        t.resolved_headers,
        vec![("X-Token".into(), "v2-rotated".into())],
        "重连必须现查到轮换后的新值"
    );
    nemesis_config::clear_global_vault_resolver();
    t.close().await.unwrap();
}

// ===========================================================================
// 复查：SSE 事件边界 CRLF + 无 data 事件跳过
// ===========================================================================

// -- take_complete_event 单元（边界逻辑直接钉死）--

#[test]
fn test_take_complete_event_lf_boundary() {
    let (event, rest) = take_complete_event("data: 1\n\nrest").unwrap();
    assert_eq!(event, "data: 1");
    assert_eq!(rest, "rest");
}

#[test]
fn test_take_complete_event_crlf_boundary() {
    let (event, rest) = take_complete_event("data: 1\r\n\r\nrest").unwrap();
    assert_eq!(event, "data: 1");
    assert_eq!(rest, "rest");
}

#[test]
fn test_take_complete_event_none_when_incomplete() {
    assert!(take_complete_event("data: 1\n").is_none());
    assert!(take_complete_event("data: 1\r\n\r").is_none());
    assert!(take_complete_event("").is_none());
}

#[test]
fn test_take_complete_event_earliest_boundary_wins() {
    // CRLF 边界在前 → CRLF 胜（否则 LF 匹配会切在 CRLF 边界之后）
    let (event, rest) = take_complete_event("a\r\n\r\nb\n\nc").unwrap();
    assert_eq!(event, "a");
    assert_eq!(rest, "b\n\nc");
    // LF 边界在前 → LF 胜
    let (event, rest) = take_complete_event("a\n\nb\r\n\r\nc").unwrap();
    assert_eq!(event, "a");
    assert_eq!(rest, "b\r\n\r\nc");
}

// -- sse_data_payload 单元 --

#[test]
fn test_sse_data_payload_comment_only_is_none() {
    assert!(sse_data_payload(": keepalive").is_none());
    assert!(sse_data_payload("event: ping\r\n: x").is_none());
}

#[test]
fn test_sse_data_payload_data_lines_joined() {
    assert_eq!(sse_data_payload("data: a").unwrap(), "a");
    assert_eq!(sse_data_payload("data: a\ndata: b").unwrap(), "a\nb");
}

// -- wiremock 端到端（差异咬合：旧实现首个事件是注释时硬报 "no data field"）--

#[tokio::test]
async fn test_w4c_http_sse_keepalive_comment_then_data_lf() {
    let server = MockServer::start().await;
    let body = ": keepalive\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":5,\"result\":{\"ok\":1}}\n\n";
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    // 旧实现：find("\n\n") 命中注释事件 → extract_sse_data 硬报错整体失败；
    // 新实现：跳过无 data 事件继续读 → 取到 data 事件。
    let resp = t.send(&w4c_request("x", 5), 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(5.into()));
    assert_eq!(resp.result.unwrap()["ok"], 1);
    t.close().await.unwrap();
}

#[tokio::test]
async fn test_w4c_http_sse_crlf_comment_then_data() {
    let server = MockServer::start().await;
    let body = ": ping\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":6,\"result\":{\"ok\":2}}\r\n\r\n";
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    // 回归锁：CRLF 行尾的事件边界照常切分 + 注释事件照常跳过。
    let resp = t.send(&w4c_request("x", 6), 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(6.into()));
    assert_eq!(resp.result.unwrap()["ok"], 2);
    t.close().await.unwrap();
}

// -------------------------：JSON-RPC 通知过滤 ---------

#[test]
fn r14_response_payload_classification() {
    // 无 id 的通知 → Skipped（MCP 标准行为：响应前先推 progress/log）
    let notification = "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{}}";
    assert!(matches!(
        response_payload(notification).unwrap(),
        SsePayload::Skipped
    ));
    let progress = "{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{}}";
    assert!(matches!(
        response_payload(progress).unwrap(),
        SsePayload::Skipped
    ));
    // 非 JSON 垃圾 → Skipped
    assert!(matches!(
        response_payload("not json").unwrap(),
        SsePayload::Skipped
    ));
    // 带 id 的响应 → Response（错误响应也算）
    let ok = "{\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{}}";
    assert!(matches!(
        response_payload(ok).unwrap(),
        SsePayload::Response(_)
    ));
    // id 在但形状非法（缺 jsonrpc）→ 硬报错（协议违例保留旧失败面）
    let malformed = "{\"id\":9,\"result\":{}}";
    let err = response_payload(malformed).unwrap_err();
    assert!(
        err.message.contains("Failed to parse SSE data"),
        "实际: {}",
        err.message
    );
}

#[tokio::test]
async fn r14_test_w4c_http_sse_notification_then_data() {
    let server = MockServer::start().await;
    // 服务器响应前先推一条 notifications/message（MCP 标准 progress/log 行为）。
    let body = "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{\"level\":\"info\",\"data\":\"starting\"}}\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":11,\"result\":{\"ok\":11}}\n\n";
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    // 旧实现：首个 data 载荷直接 from_str:<TransportResponse>，通知无 id
    // → "missing field `id`" 整个请求硬失败；新实现：通知跳过 → 取到响应。
    let resp = t.send(&w4c_request("x", 11), 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(11.into()));
    assert_eq!(resp.result.unwrap()["ok"], 11);
    t.close().await.unwrap();
}

#[tokio::test]
async fn r14_test_w4c_http_sse_notification_only_ended_without_data() {
    let server = MockServer::start().await;
    // 流里只有通知（响应永不到来，如服务器崩在处理中）：EOF 后诚实报
    // "ended without data"，不再是通知反序列化的 "missing field id" 伪失败。
    let body = "data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\",\"params\":{}}\n\n";
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let err = t.send(&w4c_request("x", 12), 5000).await.unwrap_err();
    assert!(
        err.message.contains("SSE stream ended without data"),
        "实际: {}",
        err.message
    );
    t.close().await.unwrap();
}

// ---------------------------------------------------------------------------
// sanitize_url_for_log（自查 #1：query 凭据不得进错误串）
// ---------------------------------------------------------------------------

#[test]
fn sanitize_url_strips_query_key() {
    // Smithery 风格 `?key=` 端点——reqwest Display 原样带全 URL 的时代，
    // 连接失败会把 key 泄进错误串（日志 + mcp_discover 回灌模型双通路）。
    assert_eq!(
        super::sanitize_url_for_log("https://gateway.smithery.ai/mcp?key=secret-key-123"),
        "https://gateway.smithery.ai/mcp?<redacted>"
    );
}

#[test]
fn sanitize_url_plain_url_untouched() {
    assert_eq!(
        super::sanitize_url_for_log("http://127.0.0.1:8080/mcp"),
        "http://127.0.0.1:8080/mcp"
    );
    assert_eq!(
        super::sanitize_url_for_log("https://example.com/a/b/c"),
        "https://example.com/a/b/c"
    );
}

#[test]
fn sanitize_url_masks_userinfo() {
    assert_eq!(
        super::sanitize_url_for_log("https://user:hunter2@example.com/mcp"),
        "https://***@example.com/mcp"
    );
    assert_eq!(
        super::sanitize_url_for_log("https://user:hunter2@example.com/mcp?key=k"),
        "https://***@example.com/mcp?<redacted>"
    );
}

#[test]
fn sanitize_url_path_at_sign_is_not_userinfo() {
    // '@' 出现在路径段（authority 之后含 '/'）不是 userinfo，不掩码。
    assert_eq!(
        super::sanitize_url_for_log("https://example.com/u@a/resource"),
        "https://example.com/u@a/resource"
    );
}

// ---------------------------------------------------------------------------
// B68：server→client 请求 best-effort POST 回 -32601
// ---------------------------------------------------------------------------

/// SSE 流内 server→client 请求 → 我方向 endpoint 再 POST 一条 -32601
/// 错误响应（wiremock 收双 POST：原请求 + 回执），随后真响应照常提取。
/// 回执断言三件事：错误码 -32601 / id 回填 server 请求 id（7）/ 带
/// Mcp-Session-Id 会话头。
#[tokio::test]
async fn b68_http_server_request_reply_post_minus_32601() {
    use wiremock::matchers::{method, path};

    let server = MockServer::start().await;
    // SSE 流：server→client 请求（id=7）在前，真响应（id=5）在后。
    let body = "data: {\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"sampling/createMessage\",\"params\":{}}\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":5,\"result\":{\"ok\":1}}\n\n";
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(body, "text/event-stream")
                .append_header("Mcp-Session-Id", "sess-9"),
        )
        .mount(&server)
        .await;
    // 回执 POST 单独挂一个宽松 mock（wiremock 按挂载顺序取第一个匹配，
    // 两个 mock 都收得到请求——received_requests 全量记录）。

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let resp = t.send(&w4c_request("tools/list", 5), 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(5.into()));
    assert_eq!(resp.result.unwrap()["ok"], 1);
    t.close().await.unwrap();

    let received = server.received_requests().await.unwrap();
    let replies: Vec<_> = received
        .iter()
        .filter(|r| {
            serde_json::from_slice::<serde_json::Value>(&r.body)
                .ok()
                .and_then(|v| v.get("error").cloned())
                .is_some()
        })
        .collect();
    assert_eq!(
        replies.len(),
        1,
        "恰好一条回执 POST，实际 {}",
        replies.len()
    );
    let reply = serde_json::from_slice::<serde_json::Value>(&replies[0].body).unwrap();
    assert_eq!(reply["jsonrpc"], "2.0");
    assert_eq!(reply["id"], 7, "id 必须回填 server 请求 id");
    assert_eq!(reply["error"]["code"], -32601);
    assert!(
        reply["error"]["data"]
            .as_str()
            .is_some_and(|d| d.contains("sampling/createMessage")),
        "data 必须带方法名"
    );
    assert!(
        replies[0]
            .headers
            .iter()
            .any(|(k, v)| k.as_str() == "mcp-session-id" && v == "sess-9"),
        "回执必须带 Mcp-Session-Id 会话头"
    );
}

/// B68 复查修复：`ping` 回执 = 空 result（MCP 规范：接收方 MUST respond
/// promptly with an empty response；此前对一切 server 请求一律 -32601——
/// 心跳保活型 server 把错误判成保活失败）。同一流里的能力类请求
/// （roots/list）仍回 -32601，两种回执各一条、id 各自回填。
#[tokio::test]
async fn b68_http_server_ping_reply_post_empty_result() {
    use wiremock::matchers::{method, path};

    let server = MockServer::start().await;
    // SSE 流：ping（id=3）→ roots/list（id=7）→ 真响应（id=5）。
    let body = "data: {\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"roots/list\"}\n\ndata: {\"jsonrpc\":\"2.0\",\"id\":5,\"result\":{\"ok\":1}}\n\n";
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;

    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    let resp = t.send(&w4c_request("tools/list", 5), 5000).await.unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(5.into()));
    assert_eq!(resp.result.unwrap()["ok"], 1);
    t.close().await.unwrap();

    let received = server.received_requests().await.unwrap();
    let replies: Vec<serde_json::Value> = received
        .iter()
        .filter_map(|r| serde_json::from_slice::<serde_json::Value>(&r.body).ok())
        .filter(|v| v.get("result").is_some() || v.get("error").is_some())
        .collect();
    assert_eq!(replies.len(), 2, "恰两条回执 POST（ping + roots/list）");
    let ping = replies
        .iter()
        .find(|v| v["id"] == 3)
        .expect("ping 回执在场");
    assert!(
        ping.get("error").is_none(),
        "ping 回执不得带 error，实际 {ping}"
    );
    assert_eq!(
        ping["result"],
        serde_json::json!({}),
        "ping 必须回空 result"
    );
    assert_eq!(ping["jsonrpc"], "2.0");
    let roots = replies
        .iter()
        .find(|v| v["id"] == 7)
        .expect("roots/list 回执在场");
    assert!(roots.get("result").is_none());
    assert_eq!(roots["error"]["code"], -32601);
    assert!(
        roots["error"]["data"]
            .as_str()
            .is_some_and(|d| d.contains("roots/list")),
        "能力类请求回执 data 必须带方法名"
    );
}

// ---------------------------------------------------------------------------
// B63/B68：入站处理器在场（elicitation/create 交 client 处置器）+ 手动
// deadline 等待期回补 + MCP-Protocol-Version 头
// ---------------------------------------------------------------------------

use crate::call_context::CallContext;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ZERO_DELAY: std::time::Duration = std::time::Duration::ZERO;

/// 真响应在 server 请求之后多久才发出（流式形态：处理器返回后还要再读
/// 一个 chunk 才拿得到真响应）。
const SECOND_EVENT_AT: std::time::Duration = std::time::Duration::from_millis(1700);

/// 可编排的入站处理器：延迟后以固定结局应答，并记录调用上下文。
struct HttpRecordingHandler {
    delay: std::time::Duration,
    reply: InboundReply,
    seen: Arc<std::sync::Mutex<Vec<CallContext>>>,
}

#[async_trait]
impl InboundRequestHandler for HttpRecordingHandler {
    async fn handle_inbound(
        &self,
        _method: &str,
        _params: Option<serde_json::Value>,
    ) -> InboundReply {
        tokio::time::sleep(self.delay).await;
        self.seen
            .lock()
            .unwrap()
            .push(crate::call_context::current_call_context());
        self.reply.clone()
    }
}

/// 极简 HTTP/1.1 测试服务器（wiremock 的静态响应体一次到齐，验证不了
/// 「处理器等待期间响应流还挂着」的真流式形态）：请求体含 `trigger` 的
/// 请求按 `script`（延迟, SSE data 事件 JSON）流式回 SSE；其余请求（回执
/// POST）回 202。每个请求的头（小写）与体原样记进 `received`。
/// 每连接处理完即关（Connection: close，无 Content-Length = 读到 EOF）。
async fn spawn_scripted_sse_server(
    trigger: &'static str,
    script: Vec<(std::time::Duration, serde_json::Value)>,
) -> (
    String,
    Arc<std::sync::Mutex<Vec<(String, String)>>>,
    tokio::task::JoinHandle<()>,
) {
    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> Option<(String, String)> {
        let mut buf: Vec<u8> = Vec::new();
        let mut tmp = [0u8; 4096];
        let head_end = loop {
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
            let n = stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.len() > 1 << 20 {
                return None;
            }
        };
        let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
        let len: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .map(|v| v.trim().parse().unwrap_or(0))
            .unwrap_or(0);
        while buf.len() < head_end + len {
            let n = stream.read(&mut tmp).await.ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        Some((head, String::from_utf8_lossy(&buf[head_end..]).into_owned()))
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let uri = format!("http://{}/mcp", listener.local_addr().unwrap());
    let received = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&received);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let sink = Arc::clone(&sink);
            let script = script.clone();
            tokio::spawn(async move {
                let Some((head, body)) = read_http_request(&mut stream).await else {
                    return;
                };
                sink.lock().unwrap().push((head, body.clone()));
                if body.contains(trigger) {
                    let headers = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
                    if stream.write_all(headers).await.is_err() {
                        return;
                    }
                    for (delay, event) in script {
                        tokio::time::sleep(delay).await;
                        let frame = format!("data: {event}\n\n");
                        if stream.write_all(frame.as_bytes()).await.is_err() {
                            break;
                        }
                        let _ = stream.flush().await;
                    }
                } else {
                    let ack =
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(ack).await;
                }
                let _ = stream.flush().await;
            });
        }
    });
    (uri, received, handle)
}

fn elicit_event() -> serde_json::Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": "el-1",
        "method": "elicitation/create",
        "params": {"message": "city?", "requestedSchema": {"type": "object"}}
    })
}

fn call_response_event() -> serde_json::Value {
    serde_json::json!({"jsonrpc": "2.0", "id": 5, "result": {"ok": 1}})
}

fn scripted_events() -> Vec<(std::time::Duration, serde_json::Value)> {
    vec![
        (ZERO_DELAY, elicit_event()),
        (SECOND_EVENT_AT, call_response_event()),
    ]
}

/// 真流式形态：server 先发 `elicitation/create`，等一会儿才发真响应。
/// 处理器等 1500ms > 本次 send 的 timeout（1000ms）——处理器返回后还要
/// **再读一个 chunk** 才能拿到真响应：没有等待期回补的话此时 deadline
/// 已过（timeout 红证）；回补后真响应照常拿到，回执 POST 带处理器结局。
#[tokio::test]
async fn b68_http_inbound_handler_wait_extends_deadline() {
    let (uri, received, _server) = spawn_scripted_sse_server("tools/call", scripted_events()).await;
    let mut t = HttpTransport::new(uri).expect("client build");
    t.connect().await.unwrap();
    t.set_protocol_version(Some("2025-11-25".to_string()));
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    assert!(t.set_inbound_handler(Some(Arc::new(HttpRecordingHandler {
        delay: std::time::Duration::from_millis(1500),
        reply: InboundReply::Result(serde_json::json!({
            "action": "accept",
            "content": {"city": "Berlin"}
        })),
        seen: Arc::clone(&seen),
    }))));

    let ctx = CallContext {
        session_key: Some("agent:main:session:s-1".into()),
        chat_id: None,
    };
    let started = std::time::Instant::now();
    let resp = crate::call_context::with_call_context(
        ctx.clone(),
        t.send(&w4c_request("tools/call", 5), 1000),
    )
    .await
    .unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(5.into()));
    assert_eq!(resp.result.unwrap()["ok"], 1);
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(1500),
        "处理器必须被真正等到"
    );
    assert_eq!(*seen.lock().unwrap(), vec![ctx], "处理器读到调用上下文");
    t.close().await.unwrap();

    // 回执 POST：id 回填 + 处理器结局 + 协商出的协议版本头
    let received = received.lock().unwrap();
    assert_eq!(received.len(), 2, "原请求 + 恰好一条回执 POST");
    let reply: serde_json::Value = serde_json::from_str(&received[1].1).unwrap();
    assert_eq!(reply["id"], "el-1");
    assert_eq!(reply["result"]["action"], "accept");
    assert_eq!(reply["result"]["content"]["city"], "Berlin");
    assert!(reply.get("error").is_none());
    assert!(
        received[1].0.contains("mcp-protocol-version: 2025-11-25"),
        "回执 POST 必须带协商出的协议版本头，实际头: {}",
        received[1].0
    );
    assert!(
        received[0].0.contains("mcp-protocol-version: 2025-11-25"),
        "主请求必须带协商出的协议版本头，实际头: {}",
        received[0].0
    );
}

/// 对照组（证明上一则靠的是回补、不是超时被关掉）：未装处理器 = 旧行为
/// ——server 请求立即回默认 -32601，真响应 1700ms 才到 > timeout 1000ms
/// → 诚实 timeout。
#[tokio::test]
async fn b68_http_without_handler_request_timeout_unchanged() {
    let (uri, received, _server) = spawn_scripted_sse_server("tools/call", scripted_events()).await;
    let mut t = HttpTransport::new(uri).expect("client build");
    t.connect().await.unwrap();
    let started = std::time::Instant::now();
    let err = t
        .send(&w4c_request("tools/call", 5), 1000)
        .await
        .unwrap_err();
    assert_eq!(err.code, -3, "必须诚实 timeout，实际 {err}");
    assert!(
        started.elapsed() < SECOND_EVENT_AT,
        "必须按 1000ms 到点报超时，不等真响应"
    );
    t.close().await.unwrap();
    let received = received.lock().unwrap();
    assert_eq!(received.len(), 2, "原请求 + 默认处置回执");
    let reply: serde_json::Value = serde_json::from_str(&received[1].1).unwrap();
    assert_eq!(reply["error"]["code"], -32601, "未装处理器 = 默认处置");
    assert!(
        !received[0].0.contains("mcp-protocol-version"),
        "未协商不得发协议版本头，实际头: {}",
        received[0].0
    );
}

/// 装了处理器也不等于取消时间闸：server 整个不回话时手动 deadline 照样
/// 到点报 timeout（reqwest 整请求超时已放宽为硬兜底，真正的时间闸是
/// 手动 deadline）。
#[tokio::test]
async fn b68_http_with_handler_silent_server_still_times_out() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(30)))
        .mount(&server)
        .await;
    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    assert!(t.set_inbound_handler(Some(Arc::new(HttpRecordingHandler {
        delay: ZERO_DELAY,
        reply: InboundReply::Default,
        seen: Arc::new(std::sync::Mutex::new(Vec::new())),
    }))));
    let started = std::time::Instant::now();
    let err = t
        .send(&w4c_request("tools/call", 5), 300)
        .await
        .unwrap_err();
    assert_eq!(err.code, -3, "实际 {err}");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "手动 deadline 必须到点即报，不能等 reqwest 的 30s"
    );
    t.close().await.unwrap();
}

/// 处理器以 JSON-RPC 错误回执（规范要求 -32602 的场景，如不支持的
/// elicitation mode）。
#[tokio::test]
async fn b68_http_inbound_handler_error_reply_post() {
    let server = MockServer::start().await;
    let body = format!(
        "data: {elicit}\n\ndata: {resp}\n\n",
        elicit = elicit_event(),
        resp = call_response_event()
    );
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(body, "text/event-stream"))
        .mount(&server)
        .await;
    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    assert!(t.set_inbound_handler(Some(Arc::new(HttpRecordingHandler {
        delay: ZERO_DELAY,
        reply: InboundReply::Error(TransportError::new(-32602, "unsupported elicitation mode")),
        seen: Arc::new(std::sync::Mutex::new(Vec::new())),
    }))));
    let resp = t.send(&w4c_request("tools/call", 5), 5000).await.unwrap();
    assert_eq!(resp.result.unwrap()["ok"], 1);
    t.close().await.unwrap();

    // 到达序 = 主请求（触发 SSE 响应）在前、回执 POST 在后。
    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 2, "主请求 + 恰好一条回执 POST");
    let main: serde_json::Value = serde_json::from_slice(&received[0].body).unwrap();
    assert_eq!(main["method"], "tools/call");
    let reply: serde_json::Value = serde_json::from_slice(&received[1].body).unwrap();
    assert_eq!(reply["id"], "el-1");
    assert_eq!(reply["error"]["code"], -32602);
    assert_eq!(reply["error"]["message"], "unsupported elicitation mode");
    assert!(reply.get("result").is_none());
}

/// `MCP-Protocol-Version` 头：仅握手协商后被记录才发（未记录 = 旧行为
/// 不发）；记录后发；清除后回到不发。
#[tokio::test]
async fn b68_http_protocol_version_header_only_after_negotiation() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/mcp"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "jsonrpc": "2.0", "id": 5, "result": {"ok": true}
        })))
        .mount(&server)
        .await;

    let has_version_header = |r: &wiremock::Request| {
        r.headers
            .iter()
            .any(|(k, v)| k.as_str() == "mcp-protocol-version" && v == "2025-11-25")
    };

    // 未记录：旧行为，不发头
    let mut t = HttpTransport::new(format!("{}/mcp", server.uri())).expect("client build");
    t.connect().await.unwrap();
    t.send(&w4c_request("tools/call", 5), 5000).await.unwrap();
    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 1);
    assert!(!has_version_header(&received[0]), "未协商不得发协议版本头");

    // 记录后：发头
    t.set_protocol_version(Some("2025-11-25".to_string()));
    t.send(&w4c_request("tools/call", 6), 5000).await.unwrap();
    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 2);
    assert!(
        has_version_header(&received[1]),
        "协商后必须发 MCP-Protocol-Version"
    );

    // 清除：回到不发
    t.set_protocol_version(None);
    t.send(&w4c_request("tools/call", 7), 5000).await.unwrap();
    let received = server.received_requests().await.unwrap();
    assert_eq!(received.len(), 3);
    assert!(!has_version_header(&received[2]));
    t.close().await.unwrap();
}
