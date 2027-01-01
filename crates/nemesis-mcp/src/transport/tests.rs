use super::*;

#[tokio::test]
async fn mock_transport_connect_close() {
    let mut t = MockTransport::new();
    assert!(!t.is_connected());

    t.connect().await.unwrap();
    assert!(t.is_connected());

    t.close().await.unwrap();
    assert!(!t.is_connected());
}

#[tokio::test]
async fn mock_transport_send_receive() {
    let mut t = MockTransport::new_connected();

    t.add_success(
        "tools/list",
        serde_json::json!({ "tools": [{ "name": "echo" }] }),
    );

    let req = TransportRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "tools/list".into(),
        params: None,
    };

    let resp = t.send(&req, 0).await.unwrap();
    assert!(resp.error.is_none());
    assert!(resp.result.is_some());

    // Request should have been recorded.
    assert_eq!(t.request_count(), 1);
    let reqs = t.take_requests();
    assert_eq!(reqs[0].method, "tools/list");
}

#[tokio::test]
async fn mock_transport_not_connected_error() {
    let mut t = MockTransport::new();
    let req = TransportRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "ping".into(),
        params: None,
    };
    let result = t.send(&req, 0).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn mock_transport_missing_response_error() {
    let mut t = MockTransport::new_connected();
    let req = TransportRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "tools/list".into(),
        params: None,
    };
    let result = t.send(&req, 0).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn conversion_helpers() {
    let mcp_req = JSONRPCRequest::new("tools/list", None);
    let t_req = to_transport_request(&mcp_req);
    assert_eq!(t_req.method, "tools/list");
    assert_eq!(t_req.jsonrpc, "2.0");

    let t_resp = TransportResponse {
        jsonrpc: "2.0".into(),
        id: serde_json::Value::Number(42.into()),
        result: Some(serde_json::json!({"ok": true})),
        error: None,
    };
    let mcp_resp = from_transport_response(&t_resp);
    assert!(!mcp_resp.is_error());
    assert_eq!(mcp_resp.id, serde_json::Value::Number(42.into()));
}

#[tokio::test]
async fn mock_transport_add_error_response() {
    let mut t = MockTransport::new_connected();
    t.add_error("tools/call", -32602, "Invalid params");

    let req = TransportRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "tools/call".into(),
        params: None,
    };

    let resp = t.send(&req, 0).await.unwrap();
    assert!(resp.error.is_some());
    assert_eq!(resp.error.unwrap().code, -32602);
}

#[tokio::test]
async fn mock_transport_multiple_responses() {
    let mut t = MockTransport::new_connected();
    t.add_success("method1", serde_json::json!({"result": "first"}));
    t.add_success("method2", serde_json::json!({"result": "second"}));

    let req1 = TransportRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "method1".into(),
        params: None,
    };
    let resp1 = t.send(&req1, 0).await.unwrap();
    assert!(resp1.result.is_some());

    let req2 = TransportRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::Number(2.into())),
        method: "method2".into(),
        params: None,
    };
    let resp2 = t.send(&req2, 0).await.unwrap();
    assert!(resp2.result.is_some());

    assert_eq!(t.request_count(), 2);
}

#[tokio::test]
async fn mock_transport_double_close() {
    let mut t = MockTransport::new_connected();
    t.close().await.unwrap();
    assert!(!t.is_connected());
    t.close().await.unwrap();
    assert!(!t.is_connected());
}

#[tokio::test]
async fn mock_transport_double_connect() {
    let mut t = MockTransport::new_connected();
    t.connect().await.unwrap();
    assert!(t.is_connected());
    t.connect().await.unwrap();
    assert!(t.is_connected());
}

#[tokio::test]
async fn mock_transport_close_and_reconnect() {
    let mut t = MockTransport::new_connected();
    t.add_success("test", serde_json::json!({"ok": true}));
    t.close().await.unwrap();
    assert!(!t.is_connected());

    // Reconnect - responses are still queued (close doesn't clear them)
    t.connect().await.unwrap();
    let req = TransportRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "test".into(),
        params: None,
    };
    let result = t.send(&req, 0).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn mock_transport_take_requests_clears() {
    let mut t = MockTransport::new_connected();
    t.add_success("test", serde_json::json!({}));

    let req = TransportRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "test".into(),
        params: None,
    };
    t.send(&req, 0).await.unwrap();

    let reqs = t.take_requests();
    assert_eq!(reqs.len(), 1);

    let reqs2 = t.take_requests();
    assert!(reqs2.is_empty());
}

#[test]
fn transport_request_with_params() {
    let mcp_req = JSONRPCRequest::new("tools/call", Some(serde_json::json!({"name": "echo"})));
    let t_req = to_transport_request(&mcp_req);
    assert!(t_req.params.is_some());
    let params = t_req.params.unwrap();
    assert_eq!(params["name"], "echo");
}

#[test]
fn transport_response_error_conversion() {
    let t_resp = TransportResponse {
        jsonrpc: "2.0".into(),
        id: serde_json::Value::Number(1.into()),
        result: None,
        error: Some(TransportError {
            code: -32600,
            message: "Invalid Request".to_string(),
            data: None,
        }),
    };
    let mcp_resp = from_transport_response(&t_resp);
    assert!(mcp_resp.is_error());
    assert_eq!(mcp_resp.error.unwrap().code, -32600);
}

// ---- New tests ----

#[test]
fn transport_error_display() {
    let e = TransportError::new(-42, "something broke");
    assert_eq!(format!("{e}"), "transport error -42: something broke");
}

#[test]
fn transport_error_std_error() {
    let e = TransportError::not_connected();
    let _: &dyn std::error::Error = &e;
}

#[test]
fn transport_error_not_connected() {
    let e = TransportError::not_connected();
    assert_eq!(e.code, -1);
    assert!(e.message.contains("not connected"));
}

#[test]
fn transport_error_send_failed() {
    let e = TransportError::send_failed("write failed");
    assert_eq!(e.code, -2);
    assert!(e.message.contains("write failed"));
}

#[test]
fn transport_error_timeout() {
    let e = TransportError::timeout();
    assert_eq!(e.code, -3);
    assert!(e.message.contains("timed out"));
}

#[test]
fn transport_error_with_data() {
    let e = TransportError {
        code: -100,
        message: "custom".into(),
        data: Some(serde_json::json!({"retry": true})),
    };
    let json = serde_json::to_string(&e).unwrap();
    let rt: TransportError = serde_json::from_str(&json).unwrap();
    assert!(rt.data.is_some());
}

#[test]
fn transport_request_serialization() {
    let tr = TransportRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::Number(99.into())),
        method: "ping".into(),
        params: None,
    };
    let json = serde_json::to_string(&tr).unwrap();
    assert!(json.contains("\"id\":99"));
}

#[test]
fn transport_response_serialization() {
    let tr = TransportResponse {
        jsonrpc: "2.0".into(),
        id: serde_json::Value::Number(1.into()),
        result: Some(serde_json::json!({"ok": true})),
        error: None,
    };
    let json = serde_json::to_string(&tr).unwrap();
    assert!(json.contains("\"ok\":true"));
}

#[test]
fn transport_error_serialization() {
    let te = TransportError::new(-100, "test");
    let json = serde_json::to_string(&te).unwrap();
    assert!(json.contains("\"code\":-100"));
}

#[test]
fn to_transport_request_preserves_fields() {
    let req = JSONRPCRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::String("abc".into())),
        method: "test".into(),
        params: Some(serde_json::json!({"x": 1})),
    };
    let tr = to_transport_request(&req);
    assert_eq!(tr.jsonrpc, "2.0");
    assert_eq!(tr.id, Some(serde_json::Value::String("abc".into())));
    assert_eq!(tr.method, "test");
    assert!(tr.params.is_some());
}

#[test]
fn from_transport_response_with_error_data() {
    let tr = TransportResponse {
        jsonrpc: "2.0".into(),
        id: serde_json::Value::Null,
        result: None,
        error: Some(TransportError {
            code: -32603,
            message: "err".into(),
            data: Some(serde_json::json!({"info": "extra"})),
        }),
    };
    let mr = from_transport_response(&tr);
    let err = mr.error.unwrap();
    assert!(err.data.is_some());
}

#[tokio::test]
async fn mock_transport_default_is_disconnected() {
    let t = MockTransport::default();
    assert!(!t.is_connected());
}

#[tokio::test]
async fn mock_transport_was_connected_flag() {
    let mut t = MockTransport::new();
    assert!(!t.was_connected());
    t.connect().await.unwrap();
    assert!(t.was_connected());
    t.close().await.unwrap();
    assert!(t.was_connected());
}

#[tokio::test]
async fn mock_transport_is_closed_flag() {
    let mut t = MockTransport::new_connected();
    assert!(!t.is_closed());
    t.close().await.unwrap();
    assert!(t.is_closed());
}

#[tokio::test]
async fn mock_transport_clear_requests() {
    let mut t = MockTransport::new_connected();
    t.add_success("test", serde_json::json!({}));
    let req = TransportRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "test".into(),
        params: None,
    };
    t.send(&req, 0).await.unwrap();
    assert_eq!(t.request_count(), 1);
    t.clear_requests();
    assert_eq!(t.request_count(), 0);
}

#[tokio::test]
async fn mock_transport_records_params() {
    let mut t = MockTransport::new_connected();
    t.add_success("method", serde_json::json!({}));
    let req = TransportRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::Number(1.into())),
        method: "method".into(),
        params: Some(serde_json::json!({"key": "val"})),
    };
    t.send(&req, 0).await.unwrap();
    let reqs = t.take_requests();
    assert_eq!(reqs[0].params.as_ref().unwrap()["key"], "val");
}

#[test]
fn create_mock_initialize_response_fields() {
    let resp = create_mock_initialize_response("test-srv", "1.0");
    assert!(resp.result.is_some());
    let result = resp.result.unwrap();
    assert_eq!(result["serverInfo"]["name"], "test-srv");
    assert_eq!(result["serverInfo"]["version"], "1.0");
}

#[test]
fn create_mock_tools_list_response_fields() {
    let resp = create_mock_tools_list_response(vec![("echo", "Echo tool"), ("add", "Add tool")]);
    let binding = resp.result.unwrap();
    let tools = binding["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["name"], "echo");
}

#[test]
fn create_mock_tool_call_response_fields() {
    let resp = create_mock_tool_call_response("result text");
    let result = resp.result.unwrap();
    assert_eq!(result["content"][0]["text"], "result text");
    assert_eq!(result["isError"], false);
}

#[test]
fn create_mock_resources_list_response_fields() {
    let resp = create_mock_resources_list_response(vec![("file:///a.txt", "a.txt")]);
    let binding = resp.result.unwrap();
    let resources = binding["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0]["uri"], "file:///a.txt");
}

#[test]
fn create_mock_error_response_fields() {
    let resp = create_mock_error_response(42, "bad");
    assert!(resp.error.is_some());
    assert_eq!(resp.error.unwrap().message, "bad");
    assert_eq!(resp.id, serde_json::Value::Number(42.into()));
}

#[test]
fn test_create_mock_prompts_list_response() {
    let resp = create_mock_prompts_list_response(vec![("greet", "Greet someone")]);
    let binding = resp.result.unwrap();
    let prompts = binding["prompts"].as_array().unwrap();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["name"], "greet");
    assert_eq!(prompts[0]["description"], "Greet someone");
}

#[test]
fn test_create_mock_read_resource_response() {
    let resp = create_mock_read_resource_response("file:///x.txt", "hello");
    let binding = resp.result.unwrap();
    let contents = binding["contents"].as_array().unwrap();
    assert_eq!(contents[0]["uri"], "file:///x.txt");
    assert_eq!(contents[0]["text"], "hello");
}

#[test]
fn test_create_mock_get_prompt_response() {
    let resp = create_mock_get_prompt_response(vec![("user", "Hello"), ("assistant", "Hi there")]);
    let result = resp.result.unwrap();
    let msgs = result["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[1]["role"], "assistant");
}

#[tokio::test]
async fn shared_mock_transport_add_success() {
    let t = SharedMockTransport::new();
    t.add_success("test", serde_json::json!({"ok": true})).await;
    assert_eq!(t.request_count().await, 0);
}

#[tokio::test]
async fn shared_mock_transport_add_error() {
    let t = SharedMockTransport::new();
    t.add_error("test", -1, "fail").await;
    assert_eq!(t.request_count().await, 0);
}

#[tokio::test]
async fn shared_mock_transport_default() {
    let t = SharedMockTransport::default();
    assert_eq!(t.request_count().await, 0);
}

#[test]
fn mock_response_debug() {
    let mr = MockResponse {
        method: "test".into(),
        response: TransportResponse {
            jsonrpc: "2.0".into(),
            id: serde_json::Value::Null,
            result: None,
            error: None,
        },
    };
    let debug = format!("{:?}", mr);
    assert!(debug.contains("test"));
}

#[test]
fn recorded_request_debug() {
    let rr = RecordedRequest {
        method: "m".into(),
        params: None,
        id: None,
    };
    let debug = format!("{:?}", rr);
    assert!(debug.contains("\"m\""));
}

// ===========================================================================
// 补测：MockTransport::name() trait 方法 + SharedMockTransport
// :take_requests 排空路径
// ===========================================================================

#[test]
fn s1_mock_transport_name_returns_mock() {
    let t = MockTransport::new_connected();
    assert_eq!(t.name(), "mock");
}

#[tokio::test]
async fn s1_shared_mock_transport_take_requests_drains_empty() {
    // 未发送任何请求时 take_requests() 必须返回（并排空）空 vec。
    // （起 SharedMockTransport 有了 Transport 实现，
    // 请求既可经内层 MockTransport 也可经 trait 入口记录——本测试两头都不
    // 发送，断言面不变。）
    let t = SharedMockTransport::new();
    assert!(t.take_requests().await.is_empty());
    assert_eq!(t.request_count().await, 0);
}

// ===========================================================================
// B68 复查修复：server→client 请求回执（stdio / HTTP 单一真相源
// `server_request_reply`）——`ping` 回空 result（规范 MUST），其余能力类
// 请求回 -32601。
// ===========================================================================

#[test]
fn b68_server_request_reply_ping_empty_result() {
    for id in [serde_json::json!(3), serde_json::json!("srv-ping")] {
        let reply = server_request_reply(&id, "ping");
        assert_eq!(reply["jsonrpc"], "2.0");
        assert_eq!(reply["id"], id, "id 原样回填（数字/字符串两态）");
        assert_eq!(reply["result"], serde_json::json!({}));
        assert!(
            reply.get("error").is_none(),
            "ping 回执不得带 error，实际 {reply}"
        );
    }
}

#[test]
fn b68_server_request_reply_capability_request_minus_32601() {
    let reply = server_request_reply(&serde_json::json!(7), "sampling/createMessage");
    assert_eq!(reply["jsonrpc"], "2.0");
    assert_eq!(reply["id"], 7);
    assert!(reply.get("result").is_none());
    assert_eq!(reply["error"]["code"], -32601);
    assert_eq!(reply["error"]["message"], "Method not found");
    let data = reply["error"]["data"].as_str().unwrap_or("");
    assert!(
        data.contains("sampling/createMessage") && data.contains("capability not declared"),
        "data 必须带方法名与能力未宣告语义，实际 {data}"
    );
}

// ===========================================================================
// 入站钩子（B63/B68）：回执信封三结局 / 等待回补算法 / mock 入站脚本分发
// ===========================================================================

struct FixedHandler(InboundReply);

#[async_trait]
impl InboundRequestHandler for FixedHandler {
    async fn handle_inbound(
        &self,
        _method: &str,
        _params: Option<serde_json::Value>,
    ) -> InboundReply {
        self.0.clone()
    }
}

fn tools_call_request(id: i64) -> TransportRequest {
    TransportRequest {
        jsonrpc: "2.0".into(),
        id: Some(serde_json::Value::Number(id.into())),
        method: "tools/call".into(),
        params: Some(serde_json::json!({"name": "x"})),
    }
}

#[test]
fn b68_inbound_reply_envelope_three_outcomes() {
    // Result：以给定 result 应答，id 原样回填
    let ok = inbound_reply_envelope(
        &serde_json::json!("srv-9"),
        "elicitation/create",
        InboundReply::Result(serde_json::json!({"action": "accept", "content": {"a": 1}})),
    );
    assert_eq!(
        ok,
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": "srv-9",
            "result": {"action": "accept", "content": {"a": 1}}
        })
    );

    // Error：客户端明确拒绝（如规范要求回 -32602 的场景）
    let rejected = inbound_reply_envelope(
        &serde_json::json!(4),
        "elicitation/create",
        InboundReply::Error(TransportError::new(-32602, "url mode not supported")),
    );
    assert_eq!(rejected["id"], 4);
    assert!(rejected.get("result").is_none());
    assert_eq!(rejected["error"]["code"], -32602);

    // Default：回落传输默认处置（ping 空 result / 其余 -32601）
    let ping = inbound_reply_envelope(&serde_json::json!(1), "ping", InboundReply::Default);
    assert_eq!(ping["result"], serde_json::json!({}));
    let other = inbound_reply_envelope(
        &serde_json::json!(1),
        "elicitation/create",
        InboundReply::Default,
    );
    assert_eq!(other["error"]["code"], -32601);
}

#[test]
fn b68_rebate_wait_caps_cumulative_extension() {
    // 额度内的等待全额回补、从额度扣减
    let mut budget = MAX_INBOUND_WAIT_EXTENSION;
    assert_eq!(
        rebate_wait(Duration::from_secs(3), &mut budget),
        Duration::from_secs(3)
    );
    assert_eq!(budget, MAX_INBOUND_WAIT_EXTENSION - Duration::from_secs(3));

    // 超额度的等待只回补到封顶，额度归零
    let mut budget = Duration::from_secs(10);
    assert_eq!(
        rebate_wait(Duration::from_secs(900), &mut budget),
        Duration::from_secs(10)
    );
    assert_eq!(budget, Duration::ZERO);

    // 额度耗尽后同一次 send 里的后续请求不再回补（循环发请求的 server
    // 不能把一次调用拖成永挂）
    assert_eq!(
        rebate_wait(Duration::from_secs(5), &mut budget),
        Duration::ZERO
    );
    assert_eq!(rebate_wait(Duration::ZERO, &mut budget), Duration::ZERO);

    // 封顶值与调用级暂停上限同值（两处上限对齐才不会错位）
    assert_eq!(
        MAX_INBOUND_WAIT_EXTENSION,
        crate::wait_clock::MAX_PAUSE_PER_CALL
    );
}

#[tokio::test]
async fn b68_mock_inbound_script_dispatches_to_handler_and_records_reply() {
    let mut t = MockTransport::new_connected();
    // mock 声明支持入站钩子
    assert!(
        t.set_inbound_handler(Some(Arc::new(FixedHandler(InboundReply::Result(
            serde_json::json!({"action": "accept", "content": {"city": "Berlin"}})
        )))))
    );
    t.add_success("tools/call", serde_json::json!({"content": []}));
    t.queue_inbound(
        "tools/call",
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": "srv-7",
            "method": "elicitation/create",
            "params": {"message": "city?", "requestedSchema": {}}
        }),
    );

    let resp = t.send(&tools_call_request(1), 1000).await.unwrap();
    assert!(resp.result.is_some());

    let replies = t.take_inbound_replies();
    assert_eq!(replies.len(), 1, "入站请求必须恰好回执一次");
    assert_eq!(replies[0]["id"], "srv-7", "回执 id = server 请求 id");
    assert_eq!(replies[0]["result"]["action"], "accept");
    assert_eq!(replies[0]["result"]["content"]["city"], "Berlin");
    // 回执一次消耗：再发同方法请求不会重复触发
    t.add_success("tools/call", serde_json::json!({"content": []}));
    t.send(&tools_call_request(2), 1000).await.unwrap();
    assert!(t.take_inbound_replies().is_empty());
}

#[tokio::test]
async fn b68_mock_inbound_without_handler_uses_default_reply() {
    let mut t = MockTransport::new_connected();
    t.add_success("tools/call", serde_json::json!({"content": []}));
    t.queue_inbound(
        "tools/call",
        serde_json::json!({"jsonrpc": "2.0", "id": 5, "method": "elicitation/create"}),
    );
    t.send(&tools_call_request(1), 1000).await.unwrap();
    let replies = t.take_inbound_replies();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["error"]["code"], -32601, "未装处理器 = 默认处置");

    // 卸下处理器（None）同样回落默认处置
    assert!(t.set_inbound_handler(None));
    t.add_success("tools/call", serde_json::json!({"content": []}));
    t.queue_inbound(
        "tools/call",
        serde_json::json!({"jsonrpc": "2.0", "id": 6, "method": "ping"}),
    );
    t.send(&tools_call_request(2), 1000).await.unwrap();
    let replies = t.take_inbound_replies();
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["result"], serde_json::json!({}));
}

#[tokio::test]
async fn b68_shared_mock_inbound_handler_shared_across_clones() {
    let t = SharedMockTransport::new();
    assert!(Transport::set_inbound_handler(
        &mut t.clone(),
        Some(Arc::new(FixedHandler(InboundReply::Error(
            TransportError::new(-32602, "form mode only")
        ))))
    ));
    t.add_success("tools/call", serde_json::json!({"content": []}))
        .await;
    t.queue_inbound(
        "tools/call",
        serde_json::json!({"jsonrpc": "2.0", "id": 9, "method": "elicitation/create"}),
    )
    .await;

    // 另一个克隆发包——处理器槽跨克隆共享
    let mut writer = t.clone();
    writer.send(&tools_call_request(1), 1000).await.unwrap();
    let replies = t.take_inbound_replies().await;
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["error"]["code"], -32602);
    assert_eq!(replies[0]["error"]["message"], "form mode only");
}
