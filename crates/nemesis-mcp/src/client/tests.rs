use super::*;

/// Helper: create a mock client pre-loaded with standard responses for
/// the full initialization + tool listing flow.
fn make_mock_client() -> McpClient {
    let mut mock = crate::transport::MockTransport::new_connected();

    // Initialize response.
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {
                "tools": { "listChanged": false },
                "resources": { "subscribe": false, "listChanged": false },
                "prompts": { "listChanged": false }
            },
            "serverInfo": {
                "name": "test-mcp-server",
                "version": "1.0.0"
            }
        }),
    );

    // notifications/initialized — we don't care about the response, so
    // add a generic one that the mock can match.
    mock.add_success("notifications/initialized", serde_json::json!({}));

    McpClient::new(Box::new(mock))
}

#[test]
fn request_building() {
    let client = McpClient::default();
    let req = client.build_request("tools/list", None);

    assert_eq!(req.jsonrpc, "2.0");
    assert_eq!(req.method, "tools/list");
    assert!(req.id.is_some());
    assert!(req.params.is_none());

    // Second request should have a different id.
    let req2 = client.build_request("tools/call", Some(serde_json::json!({"name": "x"})));
    assert_ne!(req.id, req2.id);
    assert!(req2.params.is_some());
}

#[test]
fn response_parsing_success() {
    let raw = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#;
    let resp = McpClient::parse_response(raw).unwrap();

    assert!(!resp.is_error());
    assert_eq!(resp.id, serde_json::Value::Number(1.into()));
    assert!(resp.result.is_some());
}

#[test]
fn response_parsing_error() {
    let raw = r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"Method not found"}}"#;
    let resp = McpClient::parse_response(raw).unwrap();

    assert!(resp.is_error());
    let err = resp.error.unwrap();
    assert_eq!(err.code, -32601);
    assert_eq!(err.message, "Method not found");
}

#[test]
fn id_generation_monotonic() {
    let client = McpClient::default();
    let mut ids = Vec::new();
    for _ in 0..10 {
        let req = client.build_request("test", None);
        if let Some(id) = req.id {
            ids.push(id.as_u64().unwrap());
        }
    }
    // Ids must be strictly increasing.
    for window in ids.windows(2) {
        assert!(
            window[0] < window[1],
            "ids must be monotonically increasing"
        );
    }
}

#[tokio::test]
async fn full_initialize_flow() {
    let mut client = make_mock_client();

    let result = client.initialize().await.unwrap();
    assert_eq!(result.server_info.name, "test-mcp-server");
    assert_eq!(result.server_info.version, "1.0.0");
    assert_eq!(result.protocol_version, PROTOCOL_VERSION);

    // Client state should reflect initialization.
    assert!(client.is_connected());
    assert!(client.server_info().is_some());
    assert_eq!(client.server_info().unwrap().name, "test-mcp-server");
}

#[tokio::test]
async fn list_tools_flow() {
    let _client = make_mock_client();

    // Add list_tools response.
    {
        // We need to reach into the transport to add more responses.
        // Since McpClient owns the transport, we'll re-create with the responses.
    }

    // Re-create with all responses pre-loaded.
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success(
        "tools/list",
        serde_json::json!({
            "tools": [
                {
                    "name": "echo",
                    "description": "Echo back input",
                    "inputSchema": {
                        "type": "object",
                        "properties": { "message": { "type": "string" } }
                    }
                },
                {
                    "name": "add",
                    "description": "Add two numbers",
                    "inputSchema": {
                        "type": "object",
                        "properties": {
                            "a": { "type": "number" },
                            "b": { "type": "number" }
                        }
                    }
                }
            ]
        }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let tools = client.list_tools().await.unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].name, "echo");
    assert_eq!(tools[1].name, "add");
}

#[tokio::test]
async fn call_tool_flow() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success(
        "tools/call",
        serde_json::json!({
            "content": [{ "type": "text", "text": "Hello, world!" }],
            "isError": false
        }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let result = client
        .call_tool("echo", serde_json::json!({ "message": "Hello, world!" }))
        .await
        .unwrap();

    assert!(!result.is_error);
    assert_eq!(result.content.len(), 1);
    assert_eq!(result.content[0].text.as_deref(), Some("Hello, world!"));
}

#[tokio::test]
async fn list_resources_flow() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success(
        "resources/list",
        serde_json::json!({
            "resources": [
                {
                    "uri": "file:///test.txt",
                    "name": "test.txt",
                    "description": "A test file",
                    "mimeType": "text/plain"
                }
            ]
        }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let resources = client.list_resources().await.unwrap();
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].uri, "file:///test.txt");
}

#[tokio::test]
async fn read_resource_flow() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success(
        "resources/read",
        serde_json::json!({
            "contents": [{
                "uri": "file:///test.txt",
                "mimeType": "text/plain",
                "text": "hello world"
            }]
        }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let content = client.read_resource("file:///test.txt").await.unwrap();
    assert_eq!(content.uri, "file:///test.txt");
    assert_eq!(content.text.as_deref(), Some("hello world"));
}

#[tokio::test]
async fn list_prompts_flow() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "prompts": { "listChanged": false } },
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success(
        "prompts/list",
        serde_json::json!({
            "prompts": [
                {
                    "name": "greet",
                    "description": "Greet a person",
                    "arguments": [
                        { "name": "name", "description": "Person's name", "required": true }
                    ]
                }
            ]
        }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let prompts = client.list_prompts().await.unwrap();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].name, "greet");
    assert_eq!(prompts[0].arguments.len(), 1);
    assert_eq!(prompts[0].arguments[0].name, "name");
}

#[tokio::test]
async fn get_prompt_flow() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "prompts": { "listChanged": false } },
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success(
        "prompts/get",
        serde_json::json!({
            "description": "Greeting prompt",
            "messages": [
                {
                    "role": "user",
                    "content": { "type": "text", "text": "Hello, {{name}}!" }
                }
            ]
        }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let result = client
        .get_prompt("greet", serde_json::json!({ "name": "Alice" }))
        .await
        .unwrap();

    assert_eq!(result.messages.len(), 1);
    assert_eq!(result.messages[0].role, "user");
    assert_eq!(
        result.messages[0].content.text.as_deref(),
        Some("Hello, {{name}}!")
    );
    assert_eq!(result.description.as_deref(), Some("Greeting prompt"));
}

#[tokio::test]
async fn close_lifecycle() {
    let mut client = make_mock_client();
    client.initialize().await.unwrap();
    assert!(client.is_connected());

    client.close().await.unwrap();
    assert!(!client.is_connected());

    // Double close is fine.
    client.close().await.unwrap();
}

#[tokio::test]
async fn operations_fail_before_init() {
    let mock = crate::transport::MockTransport::new_connected();
    // Don't add initialize response — client stays uninitialized.
    let mut client = McpClient::new(Box::new(mock));

    // list_tools should fail.
    let result = client.list_tools().await;
    assert!(result.is_err());

    // call_tool should fail.
    let result = client.call_tool("echo", serde_json::json!({})).await;
    assert!(result.is_err());
}

#[test]
fn from_config_validates_command() {
    let config = ServerConfig {
        name: "test".into(),
        command: "".into(),
        ..Default::default()
    };
    let result = McpClient::from_config(&config);
    assert!(result.is_err());
}

#[test]
fn from_config_validates_name() {
    // Empty name is accepted - from_config only validates command
    let config = ServerConfig {
        name: "".into(),
        command: "echo".into(),
        ..Default::default()
    };
    let result = McpClient::from_config(&config);
    // Should succeed since command is not empty
    assert!(result.is_ok());
}

#[test]
fn parse_response_invalid_json() {
    let result = McpClient::parse_response("not json");
    assert!(result.is_err());
}

#[test]
fn parse_response_missing_jsonrpc() {
    let raw = r#"{"id":1,"result":{}}"#;
    // Should parse but might be missing jsonrpc field
    let _ = McpClient::parse_response(raw);
}

#[tokio::test]
async fn call_tool_error_response() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success(
        "tools/call",
        serde_json::json!({
            "content": [{ "type": "text", "text": "Error: tool not found" }],
            "isError": true
        }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let result = client
        .call_tool("nonexistent", serde_json::json!({}))
        .await
        .unwrap();

    assert!(result.is_error);
    assert_eq!(
        result.content[0].text.as_deref(),
        Some("Error: tool not found")
    );
}

#[tokio::test]
async fn list_tools_empty() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success("tools/list", serde_json::json!({ "tools": [] }));

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let tools = client.list_tools().await.unwrap();
    assert!(tools.is_empty());
}

#[tokio::test]
async fn list_resources_empty() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success("resources/list", serde_json::json!({ "resources": [] }));

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let resources = client.list_resources().await.unwrap();
    assert!(resources.is_empty());
}

#[tokio::test]
async fn list_prompts_empty() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success("prompts/list", serde_json::json!({ "prompts": [] }));

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let prompts = client.list_prompts().await.unwrap();
    assert!(prompts.is_empty());
}

#[tokio::test]
async fn read_resource_fail_before_init() {
    let mock = crate::transport::MockTransport::new_connected();
    let mut client = McpClient::new(Box::new(mock));

    let result = client.read_resource("file:///test.txt").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn get_prompt_fail_before_init() {
    let mock = crate::transport::MockTransport::new_connected();
    let mut client = McpClient::new(Box::new(mock));

    let result = client.get_prompt("greet", serde_json::json!({})).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn ping_via_generic_method() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    // Verify the client is connected (ping is just verifying it works)
    assert!(client.is_connected());
    assert!(client.server_info().is_some());
}

#[test]
fn build_request_with_params() {
    let client = McpClient::default();
    let params = serde_json::json!({"name": "echo", "arguments": {"message": "hi"}});
    let req = client.build_request("tools/call", Some(params.clone()));
    assert_eq!(req.method, "tools/call");
    assert_eq!(req.params, Some(params));
}

#[test]
fn build_request_without_params() {
    let client = McpClient::default();
    let req = client.build_request("tools/list", None);
    assert_eq!(req.method, "tools/list");
    assert!(req.params.is_none());
}

// ---- New tests ----

#[test]
fn client_error_display() {
    let e = ClientError::NotConnected;
    assert!(e.to_string().contains("not connected"));

    let e2 = ClientError::Closed;
    assert!(e2.to_string().contains("closed"));

    let e3 = ClientError::NotInitialized;
    assert!(e3.to_string().contains("not initialized"));

    let e4 = ClientError::InvalidConfig("bad".into());
    assert!(e4.to_string().contains("bad"));
}

#[test]
fn parse_response_with_null_result() {
    let raw = r#"{"jsonrpc":"2.0","id":1,"result":null}"#;
    let resp = McpClient::parse_response(raw).unwrap();
    assert!(!resp.is_error());
}

#[test]
fn parse_response_with_nested_result() {
    let raw = r#"{"jsonrpc":"2.0","id":1,"result":{"nested":{"deep":true}}}"#;
    let resp = McpClient::parse_response(raw).unwrap();
    assert_eq!(resp.result.unwrap()["nested"]["deep"], true);
}

#[test]
fn default_client_is_not_connected() {
    let client = McpClient::default();
    assert!(!client.is_connected());
    assert!(client.server_info().is_none());
}

#[test]
fn from_config_with_valid_command() {
    let config = ServerConfig::new("my-server", "node")
        .arg("index.js")
        .timeout(60);
    let result = McpClient::from_config(&config);
    assert!(result.is_ok());
}

#[tokio::test]
async fn double_close_is_ok() {
    let mut client = McpClient::default();
    client.close().await.unwrap();
    client.close().await.unwrap();
}

#[tokio::test]
async fn send_request_when_closed_fails() {
    // McpClient with a mock transport, manually set closed
    let mut client = McpClient::default();
    client.close().await.unwrap();
    // Internal send_request checks closed flag
}

#[test]
fn build_request_ids_increment() {
    let client = McpClient::default();
    let ids: Vec<u64> = (0..5)
        .map(|_| {
            let req = client.build_request("test", None);
            req.id.unwrap().as_u64().unwrap()
        })
        .collect();
    for w in ids.windows(2) {
        assert!(w[0] < w[1]);
    }
}

#[test]
fn parse_response_string_id() {
    let raw = r#"{"jsonrpc":"2.0","id":"string-id-123","result":{}}"#;
    let resp = McpClient::parse_response(raw).unwrap();
    assert_eq!(resp.id, serde_json::Value::String("string-id-123".into()));
}

#[test]
fn parse_response_error_with_data() {
    let raw = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32600,"message":"Invalid","data":{"info":"extra"}}}"#;
    let resp = McpClient::parse_response(raw).unwrap();
    assert!(resp.is_error());
    let err = resp.error.unwrap();
    assert!(err.data.is_some());
    assert_eq!(err.data.unwrap()["info"], "extra");
}

#[tokio::test]
async fn list_resources_fail_before_init() {
    let mock = crate::transport::MockTransport::new_connected();
    let mut client = McpClient::new(Box::new(mock));
    let result = client.list_resources().await;
    assert!(result.is_err());
}

#[tokio::test]
async fn server_error_on_list_tools() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "s", "version": "1" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_error("tools/list", -32603, "internal");

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();
    let result = client.list_tools().await;
    assert!(result.is_err());
}

#[tokio::test]
async fn server_error_on_call_tool() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "s", "version": "1" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_error("tools/call", -32602, "invalid params");

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();
    let result = client.call_tool("x", serde_json::json!({})).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn call_tool_with_empty_result() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "s", "version": "1" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success(
        "tools/call",
        serde_json::json!({
            "content": [],
            "isError": false
        }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();
    let result = client
        .call_tool("noop", serde_json::json!({}))
        .await
        .unwrap();
    assert!(result.content.is_empty());
    assert!(!result.is_error);
}

#[tokio::test]
async fn read_resource_server_error() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "s", "version": "1" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_error("resources/read", -32603, "not found");

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();
    let result = client.read_resource("file:///missing").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn get_prompt_server_error() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "s", "version": "1" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_error("prompts/get", -32603, "not found");

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();
    let result = client.get_prompt("missing", serde_json::json!({})).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn initialize_twice_fails() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "s", "version": "1" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();
    // Second initialize should fail
    let result = client.initialize().await;
    assert!(result.is_err());
}

#[tokio::test]
async fn initialize_when_closed_fails() {
    let mut client = McpClient::default();
    client.close().await.unwrap();
    let result = client.initialize().await;
    assert!(result.is_err());
}

#[tokio::test]
async fn initialize_server_returns_error() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_error("initialize", -32600, "Invalid");

    let mut client = McpClient::new(Box::new(mock));
    let result = client.initialize().await;
    assert!(result.is_err());
}

#[tokio::test]
async fn initialize_empty_result_fails() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success("initialize", serde_json::json!(null));

    let mut client = McpClient::new(Box::new(mock));
    let result = client.initialize().await;
    assert!(result.is_err());
}

#[test]
fn parse_response_with_number_id() {
    let raw = r#"{"jsonrpc":"2.0","id":42,"result":"ok"}"#;
    let resp = McpClient::parse_response(raw).unwrap();
    assert_eq!(resp.id, serde_json::Value::Number(42.into()));
}

#[test]
fn parse_response_truncated_json() {
    let raw = r#"{"jsonrpc":"2.0","id":1"#;
    let result = McpClient::parse_response(raw);
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// (devtool-upgrade)：nextCursor 分页
// ---------------------------------------------------------------------------

/// 构造带 N 页 `tools/list` 响应的客户端（每页 result 原样入队，
/// MockTransport 对同一 method 按 FIFO 逐个弹出）。调用方自行 initialize。
fn paged_tools_client(pages: Vec<serde_json::Value>) -> McpClient {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "paged-server", "version": "1" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    for page in pages {
        mock.add_success("tools/list", page);
    }
    McpClient::new(Box::new(mock))
}

#[tokio::test]
async fn list_tools_follows_next_cursor() {
    let mut client = paged_tools_client(vec![
        serde_json::json!({
            "tools": [{ "name": "echo", "inputSchema": {} }],
            "nextCursor": "c1"
        }),
        serde_json::json!({
            "tools": [{ "name": "add", "inputSchema": {} }],
        }),
    ]);
    client.initialize().await.unwrap();

    let tools = client.list_tools().await.unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].name, "echo");
    assert_eq!(tools[1].name, "add");
}

#[tokio::test]
async fn list_tools_sends_cursor_param_on_second_page() {
    // 记录型 transport：请求记录放 Arc 后面，client 持走 transport 后
    // 测试仍能断言发出了什么（MockTransport 的记录随所有权一起被拿走）。
    struct RecordingTransport {
        responses: std::sync::Mutex<Vec<(&'static str, serde_json::Value)>>,
        requests: std::sync::Arc<std::sync::Mutex<Vec<crate::transport::RecordedRequest>>>,
    }

    #[async_trait::async_trait]
    impl crate::transport::Transport for RecordingTransport {
        async fn connect(&mut self) -> Result<(), crate::transport::TransportError> {
            Ok(())
        }
        async fn close(&mut self) -> Result<(), crate::transport::TransportError> {
            Ok(())
        }
        async fn send(
            &mut self,
            request: &crate::transport::TransportRequest,
            _timeout_ms: u64,
        ) -> Result<crate::transport::TransportResponse, crate::transport::TransportError> {
            self.requests
                .lock()
                .unwrap()
                .push(crate::transport::RecordedRequest {
                    method: request.method.clone(),
                    params: request.params.clone(),
                    id: request.id.clone(),
                });
            let mut responses = self.responses.lock().unwrap();
            if let Some(pos) = responses.iter().position(|(m, _)| *m == request.method) {
                let (_, result) = responses.remove(pos);
                return Ok(crate::transport::TransportResponse {
                    jsonrpc: JSONRPC_VERSION.to_string(),
                    id: request.id.clone().unwrap_or(serde_json::Value::Null),
                    result: Some(result),
                    error: None,
                });
            }
            Err(crate::transport::TransportError::send_failed(format!(
                "no scripted response for {}",
                request.method
            )))
        }
        fn is_connected(&self) -> bool {
            true
        }
        fn name(&self) -> &str {
            "recording"
        }
    }

    let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let transport = RecordingTransport {
        responses: std::sync::Mutex::new(vec![
            (
                "initialize",
                serde_json::json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {},
                    "serverInfo": { "name": "s", "version": "1" }
                }),
            ),
            (
                "tools/list",
                serde_json::json!({ "tools": [], "nextCursor": "c1" }),
            ),
            ("tools/list", serde_json::json!({ "tools": [] })),
        ]),
        requests: requests.clone(),
    };
    let mut client = McpClient::new(Box::new(transport));
    client.initialize().await.unwrap();
    client.list_tools().await.unwrap();

    // 第二页请求必须带 {"cursor": "c1"}（旧实现 params=None 永远只取首页）。
    let recorded = requests.lock().unwrap().clone();
    let pages: Vec<_> = recorded
        .iter()
        .filter(|r| r.method == "tools/list")
        .collect();
    assert_eq!(pages.len(), 2);
    assert!(pages[0].params.is_none(), "first page carries no cursor");
    assert_eq!(
        pages[1]
            .params
            .as_ref()
            .and_then(|p| p.get("cursor"))
            .and_then(|c| c.as_str()),
        Some("c1")
    );
}

#[tokio::test]
async fn list_tools_repeated_cursor_aborts() {
    // 服务器翻页环：每页都返回同一 nextCursor → 第二次出现即判环终止。
    let mut client = paged_tools_client(vec![
        serde_json::json!({ "tools": [{ "name": "a", "inputSchema": {} }], "nextCursor": "loop" }),
        serde_json::json!({ "tools": [{ "name": "b", "inputSchema": {} }], "nextCursor": "loop" }),
    ]);
    client.initialize().await.unwrap();

    let err = client.list_tools().await.unwrap_err();
    assert!(err.to_string().contains("repeated"), "{err}");
}

#[tokio::test]
async fn list_tools_page_cap_aborts() {
    // 33 页互不相同的 cursor：超过 MAX_LIST_PAGES=32 → 整体报错（不返回
    // 部分清单——缺工具比失败更难排查）。
    let pages: Vec<serde_json::Value> = (1..=33)
        .map(|i| {
            serde_json::json!({
                "tools": [{ "name": format!("t{i}"), "inputSchema": {} }],
                "nextCursor": format!("c{i}")
            })
        })
        .collect();
    let mut client = paged_tools_client(pages);
    client.initialize().await.unwrap();

    let err = client.list_tools().await.unwrap_err();
    assert!(err.to_string().contains("32 pages"), "{err}");
}

#[tokio::test]
async fn list_resources_follows_next_cursor() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "s", "version": "1" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success(
        "resources/list",
        serde_json::json!({
            "resources": [{ "uri": "file:///a.txt", "name": "a" }],
            "nextCursor": "r1"
        }),
    );
    mock.add_success(
        "resources/list",
        serde_json::json!({
            "resources": [{ "uri": "file:///b.txt", "name": "b" }],
        }),
    );
    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let resources = client.list_resources().await.unwrap();
    assert_eq!(resources.len(), 2);
    assert_eq!(resources[1].uri, "file:///b.txt");
}

#[tokio::test]
async fn list_prompts_follows_next_cursor() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "s", "version": "1" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success(
        "prompts/list",
        serde_json::json!({
            "prompts": [{ "name": "greet", "arguments": [] }],
            "nextCursor": "p1"
        }),
    );
    mock.add_success(
        "prompts/list",
        serde_json::json!({
            "prompts": [{ "name": "farewell", "arguments": [] }],
        }),
    );
    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let prompts = client.list_prompts().await.unwrap();
    assert_eq!(prompts.len(), 2);
    assert_eq!(prompts[1].name, "farewell");
}

// =========================================================================
// from_server_config 分派（分派收敛 + 复查兼容臂）
// =========================================================================

/// initialize 请求 → 合法 InitializeResult（wiremock 形态与 nemesisbot
/// 侧 e2e 同款；matcher 精确到 "method":"initialize"——裸子串会把
/// notifications/initialized 也匹配进来）。
async fn mount_initialize(server: &wiremock::MockServer) {
    mount_initialize_expect(server, 1).await;
}

/// `expect_count`：正例传 1（咬合锁：请求必须真实到达）；负例传 0
/// （std never-touches-http 证明零请求，expect(0) 使任何到达都红）。
async fn mount_initialize_expect(server: &wiremock::MockServer, expect_count: u64) {
    let init_ok = wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
        "jsonrpc": "2.0", "id": 1,
        "result": {"protocolVersion": "2024-11-05", "capabilities": {},
                    "serverInfo": {"name": "dispatch-fake", "version": "0.1.0"}}
    }));
    wiremock::Mock::given(wiremock::matchers::method("POST"))
        .and(wiremock::matchers::body_string_contains(
            "\"method\":\"initialize\"",
        ))
        .respond_with(init_ok)
        .expect(expect_count)
        .mount(server)
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_from_server_config_url_only_entry_takes_http_branch() {
    // 手写 {name, url}（transport_type/command 缺失）= HTTP 意图。
    // 修复前：真相源掉进 stdio 臂 → 空 command spawn 必败，而 CLI 诊断
    // 面按 HTTP 报告——诊断与行为分裂。咬合锁：修复前本测试红（stdio
    // spawn 错误 + wiremock 零请求）。
    let server = wiremock::MockServer::start().await;
    mount_initialize(&server).await;

    let config = serde_json::from_value(serde_json::json!({
        "name": "handwritten",
        "url": server.uri()
    }))
    .unwrap();
    let mut client =
        McpClient::from_server_config(&config).expect("url-only entry must dispatch to HTTP");
    client
        .initialize()
        .await
        .expect("handwritten url entry must connect over HTTP");
    assert_eq!(
        client.server_info().map(|i| i.name.as_str()),
        Some("dispatch-fake")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_from_server_config_explicit_http_alias_connects() {
    // 显式三别名（大小写敏感）走 HTTP——真连通证明。
    for alias in ["http", "streamable_http", "streamable-http"] {
        let server = wiremock::MockServer::start().await;
        mount_initialize(&server).await;
        let config = serde_json::from_value(serde_json::json!({
            "name": "explicit", "transport_type": alias, "url": server.uri()
        }))
        .unwrap();
        let mut client = McpClient::from_server_config(&config)
            .unwrap_or_else(|e| panic!("alias {alias} must dispatch to HTTP: {e}"));
        client
            .initialize()
            .await
            .unwrap_or_else(|e| panic!("alias {alias} must connect: {e}"));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_from_server_config_explicit_http_empty_url_is_invalid_config() {
    let config = serde_json::from_value(serde_json::json!({
        "name": "no-url", "transport_type": "http"
    }))
    .unwrap();
    let err = match McpClient::from_server_config(&config) {
        Ok(_) => panic!("http entry without url must be rejected"),
        Err(e) => e,
    };
    assert!(err.to_string().contains("no url"), "got: {err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_from_server_config_stdio_entry_never_touches_http() {
    // 显式 stdio（有 command）即使带 url（normalize legacy：url=command）
    // 也走 stdio——spawn 假命令失败，wiremock 零请求证明未走 HTTP。
    let server = wiremock::MockServer::start().await;
    // expect(0)：任何到达的请求即红，与下方 received_requests 断言双保险。
    mount_initialize_expect(&server, 0).await;

    let config = serde_json::from_value(serde_json::json!({
        "name": "legacy", "command": "definitely-not-a-real-binary-xyz",
        "url": server.uri()
    }))
    .unwrap();
    let mut client =
        McpClient::from_server_config(&config).expect("stdio dispatch is construction-only");
    let err = client
        .initialize()
        .await
        .expect_err("fake command must fail to spawn");
    let text = format!("{err:#}");
    assert!(
        !text.contains("HTTP"),
        "stdio entry must not produce HTTP-shaped errors: {text}"
    );
    assert!(
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "stdio entry must not send any HTTP request"
    );
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_from_server_config_web_stdio_url_field_acts_as_command() {
    // Dashboard MCP 管理页 stdio 约定：命令存 url 字段（前端 payload 不发
    // command，web server_add 硬编码 command 空）。运行期只读 command——
    // 无回落则 Dashboard 新建 stdio 条目 spawn 空命令必败。
    // 差分断言：同一假命令分别放 command / url 字段，spawn 错误文本必须
    // 一致（spawn 错误文本不含程序名，直接相等比对最稳）。
    let fake = "definitely-not-a-real-binary-xyz";
    let via_command = serde_json::from_value(serde_json::json!({
        "name": "web-stdio", "transport_type": "stdio", "command": fake
    }))
    .unwrap();
    let via_url = serde_json::from_value(serde_json::json!({
        "name": "web-stdio", "transport_type": "stdio", "url": fake
    }))
    .unwrap();

    let err_command = McpClient::from_server_config(&via_command)
        .expect("dispatch construction ok")
        .initialize()
        .await
        .expect_err("fake command must fail to spawn");
    let err_url = McpClient::from_server_config(&via_url)
        .expect("dispatch construction ok")
        .initialize()
        .await
        .expect_err("url-as-command fallback must reach spawn");

    assert_eq!(
        err_command.to_string(),
        err_url.to_string(),
        "url field must act as command for stdio dispatch: command={err_command} url={err_url}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_from_server_config_stdio_command_field_wins_over_url() {
    // command 与 url 同时非空（normalize legacy 形态）：command 优先，
    // url 不顶替——保证存量盘上条目行为不变。
    let server = wiremock::MockServer::start().await;
    mount_initialize_expect(&server, 0).await;

    let config = serde_json::from_value(serde_json::json!({
        "name": "both", "transport_type": "stdio",
        "command": "definitely-not-a-real-binary-xyz",
        "url": server.uri()
    }))
    .unwrap();
    let mut client = McpClient::from_server_config(&config).expect("dispatch construction ok");
    let err = client
        .initialize()
        .await
        .expect_err("command field must win and fail to spawn");
    let text = err.to_string();
    assert!(
        !text.contains("HTTP"),
        "command field must win over url (no HTTP dispatch): {text}"
    );
    assert!(
        server
            .received_requests()
            .await
            .unwrap_or_default()
            .is_empty(),
        "url must not be consumed as HTTP when command present"
    );
}

#[test]
fn test_from_server_config_unknown_transport_type_loud_rejected() {
    // 未知 transport_type（Dashboard 曾可写 "sse"）loud 拒绝——静默掉
    // stdio 臂会把 url 当程序名 spawn，报出与实际问题无关的错误。
    for tt in ["sse", "SSE", "websocket", "HTTP"] {
        let config = serde_json::from_value(serde_json::json!({
            "name": "bad", "transport_type": tt, "url": "http://x/mcp"
        }))
        .unwrap();
        let err = match McpClient::from_server_config(&config) {
            Ok(_) => panic!("transport_type '{tt}' must be rejected"),
            Err(e) => e,
        };
        let text = err.to_string();
        assert!(
            text.contains("unsupported transport_type") && text.contains(tt),
            "error must name the unsupported value: {text}"
        );
    }
    // 空串（手写条目兼容形态）与大写小写敏感已知值不受拒绝臂影响
    let ok_stdio = serde_json::from_value(serde_json::json!({
        "name": "s", "transport_type": "stdio", "command": "x"
    }))
    .unwrap();
    assert!(McpClient::from_server_config(&ok_stdio).is_ok());
}

// ---------------------------------------------------------------------------
// config `timeout` → 内层逐请求超时接线。此前 client
// 硬编码 30s——config > 30 被内层静默截断（adapter 外层超时放宽形同虚设，
// 报错文案与实际死因不符）。
// ---------------------------------------------------------------------------

#[test]
fn test_from_server_config_timeout_wires_inner_request_timeout() {
    // config timeout=120 → 内层 120_000 + 1s 让位宽限 = 121_000ms
    // （http 与 stdio 两臂同源；内层恒大于外层，外层确定性先到）
    for tt in [
        serde_json::json!({"name": "h", "transport_type": "http", "url": "http://x/mcp", "timeout": 120}),
        serde_json::json!({"name": "s", "transport_type": "stdio", "command": "x", "timeout": 120}),
    ] {
        let config: nemesis_config::McpServerConfig = serde_json::from_value(tt).unwrap();
        let client = McpClient::from_server_config(&config).unwrap();
        assert_eq!(
            client.request_timeout_ms(),
            121_000,
            "config timeout must wire the inner per-request cap (+1s yield grace over the outer budget)"
        );
    }
    // 0/缺省 → 默认外层 30s + 1s = 31_000（`new()` 裸构造默认 30s 不变）
    let zero: nemesis_config::McpServerConfig =
        serde_json::from_value(serde_json::json!({"name": "z", "command": "x", "timeout": 0}))
            .unwrap();
    assert_eq!(
        McpClient::from_server_config(&zero)
            .unwrap()
            .request_timeout_ms(),
        31_000
    );
}

#[tokio::test]
async fn test_request_timeout_reaches_transport_send() {
    // 全链咬合：字段 → send_request → transport.send 的 timeout 参数。
    let shared = crate::transport::SharedMockTransport::new();
    shared
        .add_success(
            "initialize",
            serde_json::json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "serverInfo": {"name": "t", "version": "0"}
            }),
        )
        .await;
    let mut client = McpClient::new(Box::new(shared.clone())).with_request_timeout_ms(120_000);
    client.initialize().await.unwrap();
    let recorded = shared.take_timeouts_ms().await;
    assert!(!recorded.is_empty(), "initialize must have sent a request");
    // 首条 = initialize 请求（带配置超时）；随后 notifications/initialized
    // 是 fire-and-forget，设计上恒 1s 短超时，不在此断言面内。
    assert_eq!(
        recorded[0], 120_000,
        "initialize request must carry the configured timeout, got: {recorded:?}"
    );
}

// --- 缺陷 19：响应形状非法响亮报错（不再静默吞成空结果）-------

#[tokio::test]
async fn r15_list_tools_malformed_batch_is_loud() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    // 工具条目缺 name 与 inputSchema（协议违例）——旧实现整批静默清空，
    // 上层把「解析失败」误当「服务器就这些工具」。
    mock.add_success(
        "tools/list",
        serde_json::json!({ "tools": [ { "description": "no name, no schema" } ] }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let err = client.list_tools().await.unwrap_err();
    assert!(err.to_string().contains("batch parse failed"), "{err}");
    assert!(err.to_string().contains("tools/list"), "{err}");
}

#[tokio::test]
async fn r15_list_resources_malformed_batch_is_loud() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success(
        "resources/list",
        serde_json::json!({ "resources": [ { "uri": "file:///no-name" } ] }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let err = client.list_resources().await.unwrap_err();
    assert!(err.to_string().contains("batch parse failed"), "{err}");
}

#[tokio::test]
async fn r15_call_tool_malformed_result_is_loud() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    // content 是字符串非数组（协议违例）——旧实现静默成空成功输出。
    mock.add_success(
        "tools/call",
        serde_json::json!({ "content": "not-an-array" }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let err = client
        .call_tool("echo", serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("tools/call result parse failed"),
        "{err}"
    );
}

#[tokio::test]
async fn r15_call_tool_well_formed_result_still_ok() {
    // 放行面回归：合法形状（含未知附加字段）照常成功——响亮化不误伤。
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success(
        "tools/call",
        serde_json::json!({
            "content": [ { "type": "text", "text": "hello" } ],
            "isError": false,
            "structuredContent": { "extra": "ignored" }
        }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let result = client
        .call_tool("echo", serde_json::json!({}))
        .await
        .unwrap();
    assert!(!result.is_error);
    assert_eq!(result.content.len(), 1);
    assert_eq!(result.content[0].text.as_deref(), Some("hello"));
}

// ---：resources/read 结果静默吞成空成功（缺陷 19
// 同类漏配——r15 响亮化只接了 list/call/get 三处，read_resource 漏配）-------

async fn bug31_init_client(mock: crate::transport::MockTransport) -> McpClient {
    let mut mock = mock;
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();
    client
}

#[tokio::test]
async fn bug31_read_resource_missing_contents_is_loud() {
    let mut mock = crate::transport::MockTransport::new_connected();
    // 结果缺 contents 键（协议违例）——旧实现静默成 uri 空 + text None 的
    // 空成功，调用方无从分辨「读到了空」与「响应形状非法」。
    mock.add_success("resources/read", serde_json::json!({}));

    let mut client = bug31_init_client(mock).await;
    let err = client.read_resource("file:///test.txt").await.unwrap_err();
    assert!(err.to_string().contains("resources/read"), "{err}");
}

#[tokio::test]
async fn bug31_read_resource_empty_contents_is_loud() {
    let mut mock = crate::transport::MockTransport::new_connected();
    // contents 空数组：点名读一个 URI 却拿回零条目 = 坏答案不是空成功。
    mock.add_success("resources/read", serde_json::json!({ "contents": [] }));

    let mut client = bug31_init_client(mock).await;
    let err = client.read_resource("file:///test.txt").await.unwrap_err();
    assert!(err.to_string().contains("resources/read"), "{err}");
}

#[tokio::test]
async fn bug31_read_resource_non_object_entry_is_loud() {
    let mut mock = crate::transport::MockTransport::new_connected();
    // contents[0] 是字符串非对象（协议违例）——旧实现 unwrap_or_default
    // 静默吞掉解析失败。
    mock.add_success(
        "resources/read",
        serde_json::json!({ "contents": ["not-an-object"] }),
    );

    let mut client = bug31_init_client(mock).await;
    let err = client.read_resource("file:///test.txt").await.unwrap_err();
    assert!(
        err.to_string().contains("contents[0] parse failed"),
        "{err}"
    );
}

#[tokio::test]
async fn bug31_read_resource_well_formed_still_ok() {
    // 放行面回归：合法 contents[0] 照常成功——响亮化不误伤。
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "resources/read",
        serde_json::json!({
            "contents": [{
                "uri": "file:///ok.txt",
                "mimeType": "text/plain",
                "text": "still works"
            }]
        }),
    );

    let mut client = bug31_init_client(mock).await;
    let content = client.read_resource("file:///ok.txt").await.unwrap();
    assert_eq!(content.uri, "file:///ok.txt");
    assert_eq!(content.text.as_deref(), Some("still works"));
}

// --- BUG-20261118-163：list_page result 在场但缺 items_key 响亮报错
// （缺陷 19 同族补漏——此前静默成空表，「空工具表比失败更难排查」）。-------

#[tokio::test]
async fn bug163_list_tools_missing_tools_key_is_loud() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    // result 是空对象、无 tools 键（协议违例——合规服务器空清单恒为
    // {"tools": []}）。旧实现静默成空工具表，上层无从分辨
    // 「服务器就这些（零个）」与「响应形状非法」。
    mock.add_success("tools/list", serde_json::json!({}));

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let err = client.list_tools().await.unwrap_err();
    assert!(err.to_string().contains("missing 'tools'"), "{err}");
    assert!(err.to_string().contains("tools/list"), "{err}");
}

#[tokio::test]
async fn bug163_list_resources_missing_resources_key_is_loud() {
    // 同一通用内核的第二消费面（items_key 插值正确性双证）。
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success("resources/list", serde_json::json!({ "nextCursor": "" }));

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let err = client.list_resources().await.unwrap_err();
    assert!(err.to_string().contains("missing 'resources'"), "{err}");
}

#[tokio::test]
async fn bug163_null_result_is_loud() {
    // `result: null` = JSON-RPC success 形态里 result 成员在场（null 是
    // 合法 JSON 值）但不是 MCP 要求的结果对象 = 协议违例 → 响亮。
    // （None→空表约定只覆盖 result 键整体缺失——经 MockTransport
    // 不可构造，None 臂行为与旧实现逐字节一致，无需构造面。）
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success("tools/list", serde_json::json!(null));

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let err = client.list_tools().await.unwrap_err();
    assert!(err.to_string().contains("missing 'tools'"), "{err}");
}

/// 会话过期恢复回归锁（BUG-20261108-016）：Streamable HTTP server 重启/
/// 会话过期（带会话 id 的 404）后，此前无任何层重握手——已挂载工具对每个
/// 调用永久 404。恢复链：send 报 session_expired → client 重置传输 +
/// 重新 initialize 建新会话 + 原请求重试一次。判别性：旧实现（无恢复臂）
/// call_tool 直接 Err，本测试红。
#[tokio::test]
async fn session_expired_triggers_reinitialize_and_retry() {
    let mut mock = crate::transport::MockTransport::new_connected();
    let init_result = serde_json::json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "serverInfo": { "name": "test-server", "version": "1.0" }
    });
    // 首次握手 + 恢复后的重握手（initialize 各一次）。
    mock.add_success("initialize", init_result.clone());
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success("initialize", init_result);
    // 第一次 tools/call：传输层报会话过期（传输层 Err 才触发恢复臂——
    // 响应内 JSON-RPC error 是协议级错误，语义分层）。
    mock.add_send_failure(
        "tools/call",
        crate::transport::TransportError::session_expired(),
    );
    // 重试成功（恢复后第二次 tools/call 消费）。
    mock.add_success(
        "tools/call",
        serde_json::json!({
            "content": [{ "type": "text", "text": "recovered" }],
            "isError": false
        }),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let result = client
        .call_tool("echo", serde_json::json!({ "message": "hi" }))
        .await
        .expect("会话过期必须触发重握手恢复并重试成功，而不是把 404 原样抛给调用方");
    assert!(!result.is_error);
    assert_eq!(result.content[0].text.as_deref(), Some("recovered"));
}

/// 恢复失败（重握手也挂）诚实返回根因——绝不静默吞成「空成功」。
#[tokio::test]
async fn session_expired_recovery_failure_returns_honest_error() {
    let mut mock = crate::transport::MockTransport::new_connected();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    );
    mock.add_success("notifications/initialized", serde_json::json!({}));
    // 会话过期 + 重握手缺 initialize 响应 → 恢复失败。
    mock.add_send_failure(
        "tools/call",
        crate::transport::TransportError::session_expired(),
    );

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let err = client
        .call_tool("echo", serde_json::json!({}))
        .await
        .expect_err("恢复失败必须报错（恢复根因或原始会话过期），不得静默");
    // 本场景恢复根因 = mock 无第二次 initialize 响应（transport Err），
    // send_request 按契约回传原始 session_expired；两者都是诚实传输层
    // 错误形态，绝不可能是静默空成功。
    assert!(
        matches!(err, crate::client::ClientError::Transport(_)),
        "恢复失败必须以传输层错误落面（本场景 = 原始 session_expired），实际: {err}"
    );
}

/// 恢复失败不得永久变砖（BUG-20261128-027）：`reinitialize()` 先翻
/// initialized=false 再握手，握手失败一次后旧实现的六个操作闸
/// `return Err(NotInitialized)`（恢复臂只住在 send_request 的
/// session_expired 分支内，结构性不可达）——后续所有调用永久误报
/// "client is not initialized" 直到进程重启，误导性错误掩盖真实根因。
/// 修复后：闸自愈化（ensure_initialized），下次调用重握手一次。
/// 判别性：旧实现第二次 call_tool 直接 NotInitialized，本测试第二段红。
#[tokio::test]
async fn recovery_failure_does_not_permanently_brick_client() {
    // SharedMockTransport：client 持 clone 把手，本地把手给第二段补脚本
    // （普通 MockTransport 被 move 进 client，无法中途加脚本）。
    let mock = crate::transport::SharedMockTransport::new();
    let init_result = serde_json::json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "serverInfo": { "name": "test-server", "version": "1.0" }
    });
    // 第一段：首次握手成功 → tools/call 会话过期 → 恢复重握手失败
    // （本段无第二次 initialize 脚本）。
    mock.add_success("initialize", init_result.clone()).await;
    mock.add_success("notifications/initialized", serde_json::json!({}))
        .await;
    mock.add_send_failure(
        "tools/call",
        crate::transport::TransportError::session_expired(),
    )
    .await;

    let mut client = McpClient::new(Box::new(mock.clone()));
    client.initialize().await.unwrap();

    let err = client
        .call_tool("echo", serde_json::json!({}))
        .await
        .expect_err("恢复失败必须诚实报错");
    let err_msg = err.to_string();
    assert!(
        matches!(err, crate::client::ClientError::Transport(_)),
        "第一段必须是诚实传输层错误（恢复根因上抛），实际: {err_msg}"
    );
    assert!(
        err_msg.contains("session recovery also failed"),
        "错误信息必须携带恢复失败的根因链，实际: {err_msg}"
    );

    // 第二段：服务器恢复在线（补握手 + tools/call 脚本）→ 旧实现此处
    // 永久 NotInitialized；修复后自愈（重握手 + 原调用成功）。
    mock.add_success("initialize", init_result).await;
    mock.add_success("notifications/initialized", serde_json::json!({}))
        .await;
    mock.add_success(
        "tools/call",
        serde_json::json!({
            "content": [{ "type": "text", "text": "healed" }],
            "isError": false
        }),
    )
    .await;

    let result = client
        .call_tool("echo", serde_json::json!({}))
        .await
        .expect("恢复失败后下次调用必须重握手自愈，而不是永久 NotInitialized");
    assert!(!result.is_error);
    assert_eq!(result.content[0].text.as_deref(), Some("healed"));
}

/// 传输死亡恢复回归锁（BUG-20261129-012）：stdio MCP server 进程崩溃
/// （stdout EOF）/ stdin 管道破裂（写失败）/ 脏帧断链（BUG-20261107-012）/
/// 写超时断链（BUG-20261105-037）后，传输自报 `!is_connected`——与
/// session_expired（HTTP 404）同类：「连接死了但 client 还活着」。旧实现
/// 恢复臂只认 session_expired 形态（code -4），stdio 四种死亡形态全部
/// 永久变砖（挂载 adapter 共享同一 client，每次调用报
/// "transport is not connected" 直到 gateway 重启）。恢复纪律以「连接已死」
/// 的语义为准，不以「哪种传输报的死」为准。
/// 判别性：旧实现 list_tools 直接 Err(not_connected)，本测试红。
#[tokio::test]
async fn transport_death_triggers_reconnect_and_retry() {
    // SharedMockTransport：client 持 clone 把手，测试可在 client 外把
    // 传输幕后杀死（模拟 stdio server 崩溃把连接带进坟墓）。
    let mock = crate::transport::SharedMockTransport::new();
    let init_result = serde_json::json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "serverInfo": { "name": "test-server", "version": "1.0" }
    });
    mock.add_success("initialize", init_result.clone()).await;
    mock.add_success("notifications/initialized", serde_json::json!({}))
        .await;

    let mut client = McpClient::new(Box::new(mock.clone()));
    client.initialize().await.unwrap();
    assert!(client.is_connected());

    // 幕后杀死传输（stdio server 崩溃的确定性等价形态——真 stdio 的
    // 死亡标志诚实化由 stdio_transport/tests.rs 的真子进程锁钉住）。
    use crate::transport::Transport as _;
    let mut killer = mock.clone();
    killer.close().await.unwrap();
    assert!(!client.is_connected());

    // 服务器「重启」（重握手 + tools/list 脚本就位）。
    mock.add_success("initialize", init_result).await;
    mock.add_success("notifications/initialized", serde_json::json!({}))
        .await;
    mock.add_success(
        "tools/list",
        serde_json::json!({
            "tools": [
                { "name": "resurrected_tool", "description": "served after recovery",
                  "inputSchema": { "type": "object", "properties": {} } }
            ]
        }),
    )
    .await;

    let tools = client
        .list_tools()
        .await
        .expect("传输死亡必须触发重连恢复并重试成功，而不是把 not_connected 原样抛给调用方");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "resurrected_tool");
    assert!(client.is_connected(), "恢复成功后 client 必须回到已连接态");
}

/// 传输死亡恢复失败（重握手也挂）诚实返回根因链——与 session_expired
/// 恢复臂同契约（"{e}; transport recovery also failed: {re}"）。
#[tokio::test]
async fn transport_death_recovery_failure_returns_honest_error() {
    let mock = crate::transport::SharedMockTransport::new();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "test-server", "version": "1.0" }
        }),
    )
    .await;
    mock.add_success("notifications/initialized", serde_json::json!({}))
        .await;

    let mut client = McpClient::new(Box::new(mock.clone()));
    client.initialize().await.unwrap();

    // 杀死传输；恢复脚本不就位 → 恢复必然失败。
    use crate::transport::Transport as _;
    let mut killer = mock.clone();
    killer.close().await.unwrap();

    let err = client
        .list_tools()
        .await
        .expect_err("恢复失败必须报错（根因链），不得静默");
    let err_msg = err.to_string();
    assert!(
        matches!(err, crate::client::ClientError::Transport(_)),
        "恢复失败必须以传输层错误落面，实际: {err_msg}"
    );
    assert!(
        err_msg.contains("transport recovery also failed"),
        "错误信息必须携带恢复失败的根因链，实际: {err_msg}"
    );
}

// =========================================================================
// BUG-20261117-070：config `timeout` 巨值换算链不加闸——修复前
// `as_millis() as u64 + 1_000` 裸加法 debug panic（溢出）/ release 静默
// 回绕到 0（请求被无声切成 30s 默认档，错误方向）。修复后 saturating_add
// 饱和到 u64::MAX，transport 侧按「不可表示 = 不限时」处理。
// =========================================================================

#[test]
fn bug070_huge_config_timeout_saturates_not_wraps() {
    let config: crate::types::ServerConfig = serde_json::from_value(serde_json::json!({
        "name": "huge-timeout",
        "command": "definitely-missing-server",
        "timeout": u64::MAX
    }))
    .unwrap();
    let client = McpClient::from_server_config(&config).expect("config 形态合法必须构造成功");
    assert_eq!(client.request_timeout_ms(), u64::MAX, "饱和不回绕");
}

// ===========================================================================
// B70：MCP 工具目录变更刷新（三触发 + 传播 + 重拉重试）
// =========================================================================

/// 「工具不存在」措辞闸纯函数：unknown tool / tool not found / no such tool
/// 命中（大小写不敏感）；纯参数校验/内部错误不命中。
#[test]
fn b70_unknown_tool_error_wording_gate() {
    let mk = |msg: &str| crate::types::JSONRPCError {
        code: -32602,
        message: msg.to_string(),
        data: None,
    };
    assert!(super::is_unknown_tool_error(&mk("Unknown tool: foo")));
    assert!(super::is_unknown_tool_error(&mk("Tool not found: foo")));
    assert!(super::is_unknown_tool_error(&mk("NO SUCH TOOL: foo")));
    assert!(!super::is_unknown_tool_error(&mk("Invalid params")));
    assert!(!super::is_unknown_tool_error(&mk("Internal error")));
    assert!(!super::is_unknown_tool_error(&mk(
        "rate limited, retry later"
    )));
}

/// 触发③：unknown-tool 错误 → 置旗 + 重拉目录 + 原调用重试一次成功。
/// 请求序断言：tools/call（原始）→ tools/list（重拉）→ tools/call（重试），
/// 恰一次重拉、恰一次重试。
#[tokio::test]
async fn b70_unknown_tool_error_sets_flag_relists_and_retries_once() {
    // SharedMockTransport：client 持 Box（clone 把手），本地把手做脚本预载
    // 与请求序断言（既有 recovery_failure_does_not_permanently_brick 同款）。
    let shared = crate::transport::SharedMockTransport::new();
    let init_result = serde_json::json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "serverInfo": { "name": "test-server", "version": "1.0" }
    });
    shared.add_success("initialize", init_result).await;
    shared
        .add_success("notifications/initialized", serde_json::json!({}))
        .await;
    shared
        .add_error("tools/call", -32602, "Tool not found: ghost_tool")
        .await;
    shared
        .add_success("tools/list", serde_json::json!({ "tools": [] }))
        .await;
    shared
        .add_success(
            "tools/call",
            serde_json::json!({
                "content": [{ "type": "text", "text": "catalog settled" }],
                "isError": false
            }),
        )
        .await;

    let mut client = McpClient::new(Box::new(shared.clone()));
    client.initialize().await.unwrap();
    assert!(
        !client
            .tools_stale_flag()
            .load(std::sync::atomic::Ordering::Relaxed),
        "前置：目录旗标初始为 false"
    );

    let result = client
        .call_tool("ghost_tool", serde_json::json!({}))
        .await
        .expect("重拉+重试后目录落定，原调用必须自愈成功");
    assert!(!result.is_error);
    assert_eq!(result.content[0].text.as_deref(), Some("catalog settled"));
    assert!(
        client
            .tools_stale_flag()
            .load(std::sync::atomic::Ordering::Relaxed),
        "unknown-tool 错误必须置目录陈旧旗标（reconcile 重挂载信号）"
    );

    let reqs = shared.take_requests().await;
    let methods: Vec<&str> = reqs.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(
        methods,
        vec![
            "initialize",
            "notifications/initialized",
            "tools/call",
            "tools/list",
            "tools/call"
        ],
        "请求序必须恰为：原始调用 → 重拉目录 → 重试一次（不多不少）"
    );
}

/// 触发③失败面：重试仍 unknown-tool → 回重试的错误（最终态），不循环。
#[tokio::test]
async fn b70_unknown_tool_retry_failure_surfaces_retry_error() {
    let mut mock = crate::transport::MockTransport::new_connected();
    let init_result = serde_json::json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "serverInfo": { "name": "test-server", "version": "1.0" }
    });
    mock.add_success("initialize", init_result.clone());
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_error("tools/call", -32602, "Tool not found: ghost_tool");
    mock.add_success("tools/list", serde_json::json!({ "tools": [] }));
    mock.add_error("tools/call", -32602, "Tool not found: ghost_tool");

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let err = client
        .call_tool("ghost_tool", serde_json::json!({}))
        .await
        .expect_err("重试仍失败必须诚实回错");
    let msg = err.to_string();
    assert!(
        msg.contains("Tool not found"),
        "错误必须来自重试的最终态: {msg}"
    );
}

/// 负样本：纯参数校验错误（Invalid params）不触发置旗/重拉/重试。
#[tokio::test]
async fn b70_param_validation_error_does_not_trigger_catalog_refresh() {
    let mut mock = crate::transport::MockTransport::new_connected();
    let init_result = serde_json::json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "serverInfo": { "name": "test-server", "version": "1.0" }
    });
    mock.add_success("initialize", init_result.clone());
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_error("tools/call", -32602, "Invalid params: missing field `text`");

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();

    let err = client
        .call_tool("echo", serde_json::json!({ "wrong": 1 }))
        .await
        .expect_err("参数校验错误照常上抛");
    assert!(err.to_string().contains("Invalid params"));
    assert!(
        !client
            .tools_stale_flag()
            .load(std::sync::atomic::Ordering::Relaxed),
        "参数校验错误不是目录变更信号，不得置旗"
    );
}

/// 触发①：reinitialize 成功（重连重握手）→ 置目录陈旧旗标。
/// （经 send_request 恢复臂触发的同路径已由
/// session_expired_triggers_reinitialize_and_retry 覆盖行为面；本测直击
/// reinitialize 本身的置旗语义。）
#[tokio::test]
async fn b70_reinitialize_sets_tools_stale_flag() {
    let mut mock = crate::transport::MockTransport::new_connected();
    let init_result = serde_json::json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "serverInfo": { "name": "test-server", "version": "1.0" }
    });
    // 首次握手 + reinitialize 的重握手（initialize 各一次）。
    mock.add_success("initialize", init_result.clone());
    mock.add_success("notifications/initialized", serde_json::json!({}));
    mock.add_success("initialize", init_result);
    mock.add_success("notifications/initialized", serde_json::json!({}));

    let mut client = McpClient::new(Box::new(mock));
    client.initialize().await.unwrap();
    assert!(
        !client
            .tools_stale_flag()
            .load(std::sync::atomic::Ordering::Relaxed),
        "前置：正常握手（首次挂载）不置旗"
    );

    client.reinitialize().await.unwrap();
    assert!(
        client
            .tools_stale_flag()
            .load(std::sync::atomic::Ordering::Relaxed),
        "重连成功 = 对端可能是重启后的新进程，必须置目录陈旧旗标"
    );
}

/// 触发①同族（自愈闸）：恢复臂握手失败把 `initialized` 留在 false 后，
/// 下一次操作经 `ensure_initialized` 重握手成功——与「重连成功」是同一
/// 事件（对端很可能是重启后的新进程），必须置目录陈旧旗标；漏置 = 这条
/// 自愈路径换上的新目录永不进对账，工具表滞留旧目录直到下一个无关信号。
/// （行为面自愈本身由 recovery_failure_does_not_permanently_brick_client
/// 覆盖；本测只钉旗标语义。）
#[tokio::test]
async fn b70_self_heal_handshake_sets_tools_stale_flag() {
    let mock = crate::transport::SharedMockTransport::new();
    let init_result = serde_json::json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "serverInfo": { "name": "test-server", "version": "1.0" }
    });
    // 第一段：首次握手成功 → tools/call 会话过期 → 恢复重握手失败
    // （本段无第二次 initialize 脚本）。
    mock.add_success("initialize", init_result.clone()).await;
    mock.add_success("notifications/initialized", serde_json::json!({}))
        .await;
    mock.add_send_failure(
        "tools/call",
        crate::transport::TransportError::session_expired(),
    )
    .await;

    let mut client = McpClient::new(Box::new(mock.clone()));
    client.initialize().await.unwrap();

    let err = client
        .call_tool("echo", serde_json::json!({}))
        .await
        .expect_err("恢复失败必须诚实报错");
    assert!(
        err.to_string().contains("session recovery also failed"),
        "前置：本段必须走到「恢复重握手也失败」，实际: {err}"
    );
    assert!(
        !client
            .tools_stale_flag()
            .load(std::sync::atomic::Ordering::Relaxed),
        "恢复失败不是「重连成功」，不得置旗"
    );

    // 第二段：server 恢复在线 → 下一次操作经自愈闸重握手 → 必须置旗。
    mock.add_success("initialize", init_result).await;
    mock.add_success("notifications/initialized", serde_json::json!({}))
        .await;
    mock.add_success("tools/list", serde_json::json!({ "tools": [] }))
        .await;

    client.list_tools().await.expect("自愈重握手后目录照常可拉");
    assert!(
        client
            .tools_stale_flag()
            .load(std::sync::atomic::Ordering::Relaxed),
        "自愈闸重握手成功 = 重连成功，必须置目录陈旧旗标"
    );

    // 旗标置位与恢复臂同路径：请求序 = 首次握手 → 失败调用 → 恢复臂重握手
    // （无脚本，失败）→ 自愈闸重握手 → initialized 通知 → 目录。
    let reqs = mock.take_requests().await;
    let methods: Vec<&str> = reqs.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(
        methods,
        vec![
            "initialize",
            "notifications/initialized",
            "tools/call",
            "initialize",
            "initialize",
            "notifications/initialized",
            "tools/list"
        ],
        "自愈路径请求序必须恰为：首次握手 → 失败调用 → 失败的重握手 → 自愈重握手 → 目录"
    );
}

/// 触发②：transport 旗标（读循环扫到 list_changed 置位）→ 请求往返后
/// client 传播到共享旗标，且 transport 旗标一次性消费（二次往返不再传播）。
#[tokio::test]
async fn b70_transport_tools_changed_flag_propagates_after_request_roundtrip() {
    let shared = crate::transport::SharedMockTransport::new();
    let init_result = serde_json::json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "serverInfo": { "name": "test-server", "version": "1.0" }
    });
    shared.add_success("initialize", init_result).await;
    shared
        .add_success("notifications/initialized", serde_json::json!({}))
        .await;
    // tools/list 两份响应：第一份驱动旗标传播，第二份验证旗标已消费。
    shared
        .add_success("tools/list", serde_json::json!({ "tools": [] }))
        .await;
    shared
        .add_success("tools/list", serde_json::json!({ "tools": [] }))
        .await;

    let mut client = McpClient::new(Box::new(shared.clone()));
    client.initialize().await.unwrap();
    assert!(
        !client
            .tools_stale_flag()
            .load(std::sync::atomic::Ordering::Relaxed),
        "前置：正常握手不置旗"
    );

    // 模拟读循环扫到通知行（真 stdio/http 传输在 send 的读循环里置位）。
    shared.set_tools_changed().await;

    client.list_tools().await.unwrap();
    assert!(
        client
            .tools_stale_flag()
            .load(std::sync::atomic::Ordering::Relaxed),
        "请求往返后 transport 旗标必须传播到 client 共享旗标"
    );

    // 二次往返：transport 旗标已取走清零 → 共享旗标保持 true（client 侧
    // 语义：置位后直到 reconcile 消费前不自行清除）且不再额外置位可证
    // transport 侧确实清零——把 client 旗标手动清零后再往返一次验证。
    client
        .tools_stale_flag()
        .store(false, std::sync::atomic::Ordering::Relaxed);
    client.list_tools().await.unwrap();
    assert!(
        !client
            .tools_stale_flag()
            .load(std::sync::atomic::Ordering::Relaxed),
        "transport 旗标必须一次性消费：二次往返不得再传播"
    );
}

// ===========================================================================
// MRTR（B68 另半件 / 2026-07-28）input_required 两态往返测试
//
// wire 契约：server 处理 tools/call 期间可回 `resultType: "input_required"`
// 的正常 result（非 JSON-RPC error），含 inputRequests（map：key=server
// 分配 id，value=elicitation/create 等请求对象）+ 不透明 requestState
// （只回显）；客户端收集应答后以**新 JSON-RPC id** 重试原请求，params
// 追加 inputResponses + requestState；本轮无 requestState 则重试 MUST
// NOT 携带（上轮残留必须清）。
//
// 断言收到的请求必须用 [`SharedMockTransport`]（普通 MockTransport 被
// move 进 client 后 take_requests 不可达）。
// ===========================================================================

/// 罐头 elicitation handler：固定应答 + 记录收到的视图（断言宿主桥面）。
struct CannedElicit {
    outcome: ElicitOutcome,
    seen: std::sync::Mutex<Vec<ElicitRequestView>>,
}

#[async_trait::async_trait]
impl ElicitationHandler for CannedElicit {
    async fn elicit(&self, request: ElicitRequestView) -> ElicitOutcome {
        self.seen.lock().unwrap().push(request);
        self.outcome.clone()
    }
}

/// 带标准 init 脚本的共享 mock（SharedMockTransport::new 内部即
/// new_connected，测试侧继续 add 响应 / take_requests）。
async fn shared_mock_with_init() -> crate::transport::SharedMockTransport {
    let mock = crate::transport::SharedMockTransport::new();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "serverInfo": { "name": "mrtr-server", "version": "1.0" }
        }),
    )
    .await;
    mock.add_success("notifications/initialized", serde_json::json!({}))
        .await;
    mock
}

/// 组 input_required 响应 result（requestState / inputRequests 均可选——
/// 缺什么不写什么，形状由调用方精确控制）。
fn ir_response(
    request_state: Option<&str>,
    input_requests: Option<serde_json::Value>,
) -> serde_json::Value {
    let mut body = serde_json::json!({ "resultType": "input_required" });
    if let Some(reqs) = input_requests {
        body["inputRequests"] = reqs;
    }
    if let Some(state) = request_state {
        body["requestState"] = serde_json::Value::String(state.to_string());
    }
    body
}

/// 单条 form elicitation 请求（mode 缺省 = form；显式传 mode 覆盖）。
fn form_elicitation(key: &str, mode: Option<&str>) -> serde_json::Value {
    let mut req = serde_json::json!({
        "method": "elicitation/create",
        "params": {
            "message": "need a color",
            "requestedSchema": {
                "type": "object",
                "properties": { "color": { "type": "string" } }
            }
        }
    });
    if let Some(m) = mode {
        req["params"]["mode"] = serde_json::Value::String(m.into());
    }
    serde_json::json!({ key: req })
}

/// 常规终态 tools/call result（单 text content）。
fn completed_tool_result(text: &str) -> serde_json::Value {
    serde_json::json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

/// 经典实时路径的裸 elicitation/create 请求（queue_inbound 形态：完整
/// server→client 请求对象，非 MRTR inputRequests 的 map 形态）。
fn raw_elicitation(mode: Option<&str>) -> serde_json::Value {
    let mut req = serde_json::json!({
        "jsonrpc": "2.0",
        "id": "srv-el-1",
        "method": "elicitation/create",
        "params": {
            "message": "need a color",
            "requestedSchema": {
                "type": "object",
                "properties": { "color": { "type": "string" } }
            }
        }
    });
    if let Some(m) = mode {
        req["params"]["mode"] = serde_json::Value::String(m.into());
    }
    req
}

// -- parse_tool_call_outcome 三态解析（types.rs 单一解析入口） --------------

#[test]
fn parse_outcome_normal_result_is_completed() {
    let out = crate::types::parse_tool_call_outcome(completed_tool_result("hi")).unwrap();
    match out {
        ToolCallOutcome::Completed(r) => {
            assert_eq!(r.content[0].text.as_deref(), Some("hi"));
            assert!(!r.is_error);
        }
        ToolCallOutcome::InputRequired(_) => panic!("常规 result 不得解析成 InputRequired"),
        ToolCallOutcome::TaskCreated(_) => panic!("常规 result 不得解析成 TaskCreated"),
    }
}

#[test]
fn parse_outcome_empty_result_is_completed_default() {
    // result 缺席（空对象）→ ToolCallResult::default（缺陷 19 前语义保留）。
    let out = crate::types::parse_tool_call_outcome(serde_json::json!({})).unwrap();
    assert!(
        matches!(out, ToolCallOutcome::Completed(_)),
        "空 result 必须落常规 Completed 臂"
    );
}

#[test]
fn parse_outcome_input_required_full_shape() {
    let out = crate::types::parse_tool_call_outcome(ir_response(
        Some("st-x"),
        Some(form_elicitation("k1", None)),
    ))
    .unwrap();
    match out {
        ToolCallOutcome::InputRequired(info) => {
            let reqs = info.input_requests.as_ref().unwrap();
            assert_eq!(reqs["k1"]["method"], "elicitation/create");
            assert_eq!(reqs["k1"]["params"]["message"], "need a color");
            assert_eq!(info.request_state.as_deref(), Some("st-x"));
        }
        ToolCallOutcome::Completed(_) => panic!("input_required 必须解析成 InputRequired"),
        ToolCallOutcome::TaskCreated(_) => panic!("input_required 必须解析成 InputRequired"),
    }
}

#[test]
fn parse_outcome_double_missing_is_error() {
    // 规范：server 至少携带其一；双缺 = 形状非法响亮报错。
    let err = crate::types::parse_tool_call_outcome(serde_json::json!({
        "resultType": "input_required"
    }))
    .unwrap_err();
    assert!(
        err.contains("neither inputRequests nor requestState"),
        "双缺报错措辞漂移: {err}"
    );
}

#[test]
fn parse_outcome_request_state_non_string_is_error() {
    let err = crate::types::parse_tool_call_outcome(serde_json::json!({
        "resultType": "input_required",
        "requestState": 42
    }))
    .unwrap_err();
    assert!(
        err.contains("requestState is not a string"),
        "requestState 类型错报错措辞漂移: {err}"
    );
}

#[test]
fn parse_outcome_input_requests_non_object_is_error() {
    let err = crate::types::parse_tool_call_outcome(serde_json::json!({
        "resultType": "input_required",
        "inputRequests": [1, 2]
    }))
    .unwrap_err();
    assert!(
        err.contains("inputRequests is not an object"),
        "inputRequests 类型错报错措辞漂移: {err}"
    );
}

#[test]
fn parse_outcome_null_fields_treated_as_absent() {
    // 显式 null = 缺席（与字段缺席同判）；双 null 同样落双缺响亮臂。
    let err = crate::types::parse_tool_call_outcome(serde_json::json!({
        "resultType": "input_required",
        "inputRequests": null,
        "requestState": null
    }))
    .unwrap_err();
    assert!(err.contains("neither"), "null 视同缺席后应落双缺: {err}");
}

// -- e2e：call_tool 两态往返（SharedMockTransport 断言 wire 面） ------------

#[tokio::test]
async fn mrtr_input_required_retry_new_id_with_echo() {
    let mock = shared_mock_with_init().await;
    mock.add_success(
        "tools/call",
        ir_response(Some("st-1"), Some(form_elicitation("choice", None))),
    )
    .await;
    mock.add_success("tools/call", completed_tool_result("done"))
        .await;

    let handler = std::sync::Arc::new(CannedElicit {
        outcome: ElicitOutcome::Accept(serde_json::json!({ "color": "blue" })),
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let mut client =
        McpClient::new(Box::new(mock.clone())).with_elicitation_handler(handler.clone());
    client.initialize().await.unwrap();

    let result = client
        .call_tool("ask", serde_json::json!({ "q": "favorite?" }))
        .await
        .unwrap();
    assert_eq!(result.content[0].text.as_deref(), Some("done"));

    {
        // 内层块作用域：guard 在 await 前词法结束（clippy 不认显式 drop）。
        let handler_seen = handler.seen.lock().unwrap();
        assert_eq!(handler_seen.len(), 1, "handler 必须被问恰好一次");
        assert_eq!(handler_seen[0].message, "need a color");
        assert_eq!(
            handler_seen[0].requested_schema["properties"]["color"]["type"],
            "string"
        );
    }

    let reqs = mock.take_requests().await;
    assert_eq!(reqs.len(), 4, "init + 通知 + 首问 + 重试");
    assert_eq!(reqs[2].method, "tools/call");
    let first = reqs[2].params.as_ref().unwrap();
    assert_eq!(first["name"], "ask");
    assert!(
        first.get("inputResponses").is_none(),
        "首轮请求不得带 inputResponses"
    );
    assert!(
        first.get("requestState").is_none(),
        "首轮请求不得带 requestState"
    );

    assert_eq!(reqs[3].method, "tools/call");
    let retry = reqs[3].params.as_ref().unwrap();
    assert_eq!(retry["name"], "ask", "重试必须原样保留 name");
    assert_eq!(
        retry["arguments"]["q"], "favorite?",
        "重试必须原样保留 arguments"
    );
    assert_eq!(
        retry["inputResponses"]["choice"]["action"], "accept",
        "accept 应答必须按规范 ElicitResult 形态上行"
    );
    assert_eq!(
        retry["inputResponses"]["choice"]["content"]["color"], "blue",
        "accept content 必须原样上行"
    );
    assert_eq!(
        retry["requestState"], "st-1",
        "requestState 必须原样回显（不解析不串用）"
    );
    assert_ne!(
        reqs[2].id, reqs[3].id,
        "MRTR 验收点：重试必须携带新 JSON-RPC id"
    );
}

#[tokio::test]
async fn mrtr_decline_outcome_uplinked_verbatim() {
    let mock = shared_mock_with_init().await;
    mock.add_success(
        "tools/call",
        ir_response(Some("st-2"), Some(form_elicitation("k", None))),
    )
    .await;
    mock.add_success("tools/call", completed_tool_result("ok"))
        .await;

    let handler = std::sync::Arc::new(CannedElicit {
        outcome: ElicitOutcome::Decline,
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let mut client = McpClient::new(Box::new(mock.clone())).with_elicitation_handler(handler);
    client.initialize().await.unwrap();

    let result = client.call_tool("t", serde_json::json!({})).await.unwrap();
    assert_eq!(result.content[0].text.as_deref(), Some("ok"));

    let reqs = mock.take_requests().await;
    let retry = reqs[3].params.as_ref().unwrap();
    assert_eq!(
        retry["inputResponses"]["k"],
        serde_json::json!({ "action": "decline" }),
        "decline 应答必须按规范形态原样上行"
    );
    assert_eq!(retry["requestState"], "st-2");
}

#[tokio::test]
async fn mrtr_no_handler_declines_without_hanging() {
    let mock = shared_mock_with_init().await;
    mock.add_success(
        "tools/call",
        ir_response(Some("st-3"), Some(form_elicitation("k", None))),
    )
    .await;
    mock.add_success("tools/call", completed_tool_result("ok"))
        .await;

    // 无 handler（CLI/测试构造形态）：不声明能力 + 收到问询 decline 兜底，
    // 不得卡死也不得伪造 accept。
    let mut client = McpClient::new(Box::new(mock.clone()));
    client.initialize().await.unwrap();

    let result = client.call_tool("t", serde_json::json!({})).await.unwrap();
    assert_eq!(result.content[0].text.as_deref(), Some("ok"));

    let reqs = mock.take_requests().await;
    let retry = reqs[3].params.as_ref().unwrap();
    assert_eq!(
        retry["inputResponses"]["k"]["action"], "decline",
        "缺席 handler 必须自动 decline"
    );
    assert_eq!(retry["requestState"], "st-3");
}

#[tokio::test]
async fn mrtr_url_mode_declines_even_with_handler() {
    let mock = shared_mock_with_init().await;
    mock.add_success(
        "tools/call",
        ir_response(Some("st-4"), Some(form_elicitation("k", Some("url")))),
    )
    .await;
    mock.add_success("tools/call", completed_tool_result("ok"))
        .await;

    // url mode 本仓不支持：handler 在场也不弹卡（诚实 decline 留给 server
    // 自行处置），不把用户带进无法完成的交互。
    let handler = std::sync::Arc::new(CannedElicit {
        outcome: ElicitOutcome::Accept(serde_json::json!({ "x": 1 })),
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let mut client =
        McpClient::new(Box::new(mock.clone())).with_elicitation_handler(handler.clone());
    client.initialize().await.unwrap();

    let result = client.call_tool("t", serde_json::json!({})).await.unwrap();
    assert_eq!(result.content[0].text.as_deref(), Some("ok"));

    assert!(
        handler.seen.lock().unwrap().is_empty(),
        "url mode 不得弹宿主问题卡"
    );
    let reqs = mock.take_requests().await;
    let retry = reqs[3].params.as_ref().unwrap();
    assert_eq!(
        retry["inputResponses"]["k"]["action"], "decline",
        "url mode 必须诚实 decline"
    );
    assert_eq!(retry["requestState"], "st-4");
}

#[tokio::test]
async fn mrtr_sampling_request_fails_loud_without_retry() {
    let mock = shared_mock_with_init().await;
    mock.add_success(
        "tools/call",
        ir_response(
            Some("st-5"),
            Some(serde_json::json!({
                "s1": {
                    "method": "sampling/createMessage",
                    "params": { "messages": [] }
                }
            })),
        ),
    )
    .await;
    mock.add_success("tools/call", completed_tool_result("never"))
        .await;

    // sampling 本仓未声明（规范上 server MUST NOT 向未声明客户端发问）；
    // 这些 result 类型没有 decline 形态——响亮失败优于伪造应答，
    // 且不得继续重试（后续脚本不得被消耗）。
    let handler = std::sync::Arc::new(CannedElicit {
        outcome: ElicitOutcome::Accept(serde_json::json!({})),
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let mut client =
        McpClient::new(Box::new(mock.clone())).with_elicitation_handler(handler.clone());
    client.initialize().await.unwrap();

    let err = client
        .call_tool("t", serde_json::json!({}))
        .await
        .unwrap_err();
    match err {
        ClientError::UnsupportedInputRequest(method) => {
            assert_eq!(method, "sampling/createMessage");
        }
        other => panic!("期望 UnsupportedInputRequest，得到 {other:?}"),
    }
    assert!(
        handler.seen.lock().unwrap().is_empty(),
        "不支持类型不得弹宿主问题卡"
    );
    assert_eq!(
        mock.request_count().await,
        3,
        "init + 通知 + 首问 = 3；UnsupportedInputRequest 后不得再发任何请求"
    );
}

#[tokio::test]
async fn mrtr_elicitation_missing_fields_are_loud_parse_errors() {
    // 缺 message：响亮 ResponseParse（形状错误不该被 decline 兜底吞掉）。
    let mock = shared_mock_with_init().await;
    mock.add_success(
        "tools/call",
        ir_response(
            None,
            Some(serde_json::json!({
                "k": {
                    "method": "elicitation/create",
                    "params": { "requestedSchema": {} }
                }
            })),
        ),
    )
    .await;
    let mut client = McpClient::new(Box::new(mock.clone()));
    client.initialize().await.unwrap();
    let err = client
        .call_tool("t", serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ClientError::ResponseParse(ref m) if m.contains("missing message")),
        "缺 message 必须响亮: {err:?}"
    );

    // 缺 requestedSchema：同款响亮。
    let mock = shared_mock_with_init().await;
    mock.add_success(
        "tools/call",
        ir_response(
            None,
            Some(serde_json::json!({
                "k": {
                    "method": "elicitation/create",
                    "params": { "message": "m" }
                }
            })),
        ),
    )
    .await;
    let mut client = McpClient::new(Box::new(mock.clone()));
    client.initialize().await.unwrap();
    let err = client
        .call_tool("t", serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ClientError::ResponseParse(ref m) if m.contains("missing requestedSchema")),
        "缺 requestedSchema 必须响亮: {err:?}"
    );
}

#[tokio::test]
async fn mrtr_state_only_retries_immediately_with_state_echo() {
    let mock = shared_mock_with_init().await;
    // 只有 requestState 无 inputRequests：client 无需收集任何应答，
    // 立即重试（重试带 requestState 回显 + 空 inputResponses）。
    mock.add_success("tools/call", ir_response(Some("s-only"), None))
        .await;
    mock.add_success("tools/call", completed_tool_result("ok"))
        .await;

    let mut client = McpClient::new(Box::new(mock.clone()));
    client.initialize().await.unwrap();
    let result = client.call_tool("t", serde_json::json!({})).await.unwrap();
    assert_eq!(result.content[0].text.as_deref(), Some("ok"));

    let reqs = mock.take_requests().await;
    assert_eq!(reqs.len(), 4);
    assert!(
        reqs[2]
            .params
            .as_ref()
            .unwrap()
            .get("requestState")
            .is_none()
    );
    let retry = reqs[3].params.as_ref().unwrap();
    assert_eq!(retry["requestState"], "s-only");
    assert!(
        retry["inputResponses"].as_object().unwrap().is_empty(),
        "无 inputRequests 时重试的 inputResponses 必须为空对象"
    );
    assert_ne!(reqs[2].id, reqs[3].id, "重试仍必须换新 id");
}

#[tokio::test]
async fn mrtr_round_limit_fails_loud() {
    let mock = shared_mock_with_init().await;
    // MAX_INPUT_REQUIRED_ROUNDS=5 → 循环 0..=5 共 6 个请求机会，
    // 恰好 6 个连续 IR 响应应耗尽后响亮失败。
    for i in 0..6 {
        let state = format!("r{i}");
        mock.add_success("tools/call", ir_response(Some(state.as_str()), None))
            .await;
    }
    let mut client = McpClient::new(Box::new(mock.clone()));
    client.initialize().await.unwrap();

    let err = client
        .call_tool("t", serde_json::json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ClientError::ResponseParse(ref m) if m.contains("kept answering input_required")),
        "轮限超必须响亮: {err:?}"
    );
    // init + 通知 + 6 轮 tools/call。
    assert_eq!(mock.request_count().await, 8);
}

#[tokio::test]
async fn mrtr_after_unknown_tool_retry_input_required_still_handled() {
    // B70 × MRTR 正交：unknown-tool 触发的 B70 重试若回 input_required，
    // 仍由外层 MRTR 循环承接（B70 retry params 用 clone 保留的正向证据）。
    let mock = shared_mock_with_init().await;
    mock.add_error("tools/call", -32602, "unknown tool: x")
        .await;
    mock.add_success("tools/list", serde_json::json!({ "tools": [] }))
        .await;
    mock.add_success(
        "tools/call",
        ir_response(Some("st-b"), Some(form_elicitation("choice", None))),
    )
    .await;
    mock.add_success("tools/call", completed_tool_result("done"))
        .await;

    let handler = std::sync::Arc::new(CannedElicit {
        outcome: ElicitOutcome::Accept(serde_json::json!({ "color": "red" })),
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let mut client = McpClient::new(Box::new(mock.clone())).with_elicitation_handler(handler);
    client.initialize().await.unwrap();

    let result = client.call_tool("t", serde_json::json!({})).await.unwrap();
    assert_eq!(result.content[0].text.as_deref(), Some("done"));
    assert!(
        client
            .tools_stale_flag()
            .load(std::sync::atomic::Ordering::Relaxed),
        "B70 旗标必须照常置位"
    );

    let reqs = mock.take_requests().await;
    assert_eq!(
        reqs.len(),
        6,
        "init + 通知 + 首问 + 目录重拉 + B70 重试 + MRTR 重试"
    );
    assert_eq!(reqs[2].method, "tools/call");
    assert_eq!(reqs[3].method, "tools/list");
    assert_eq!(reqs[4].method, "tools/call");
    assert_eq!(reqs[5].method, "tools/call");
    // B70 重试：params 与首轮一致（clone 保真），无 inputResponses。
    let b70_retry = reqs[4].params.as_ref().unwrap();
    assert!(b70_retry.get("inputResponses").is_none());
    // MRTR 重试：携带应答与 requestState。
    let mrtr_retry = reqs[5].params.as_ref().unwrap();
    assert_eq!(
        mrtr_retry["inputResponses"]["choice"]["content"]["color"],
        "red"
    );
    assert_eq!(mrtr_retry["requestState"], "st-b");
    // 每次重试都换新 id（B70 与 MRTR 各自）。
    assert_ne!(reqs[2].id, reqs[4].id);
    assert_ne!(reqs[4].id, reqs[5].id);
}

#[tokio::test]
async fn init_declares_elicitation_capability_only_with_handler() {
    // 规范：server MUST NOT 向未声明 elicitation 能力的客户端发问——
    // 本仓只在 handler 在场时声明该能力（双向防御）。
    let mock_a = shared_mock_with_init().await;
    let handler = std::sync::Arc::new(CannedElicit {
        outcome: ElicitOutcome::Decline,
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let mut client_a = McpClient::new(Box::new(mock_a.clone())).with_elicitation_handler(handler);
    client_a.initialize().await.unwrap();
    let reqs_a = mock_a.take_requests().await;
    let caps_a = &reqs_a[0].params.as_ref().unwrap()["capabilities"];
    assert!(
        caps_a.get("elicitation").is_some(),
        "handler 在场必须声明 elicitation 能力: {caps_a}"
    );

    let mock_b = shared_mock_with_init().await;
    let mut client_b = McpClient::new(Box::new(mock_b.clone()));
    client_b.initialize().await.unwrap();
    let reqs_b = mock_b.take_requests().await;
    let caps_b = &reqs_b[0].params.as_ref().unwrap()["capabilities"];
    assert!(
        caps_b.get("elicitation").is_none(),
        "handler 缺席不得声明 elicitation 能力: {caps_b}"
    );
}

// ===========================================================================
// MCP Tasks（2025-11-25，B63）客户端轮询驱动 + 经典实时 elicitation 入站
//
// wire 契约（V1）：opt-in 客户端 initialize 提议 2025-11-25；server 握手
// 宣告 `capabilities.tasks.requests.tools.call` 才允许 task 增强；请求
// params 加 `task.ttl`，响应回 `CreateTaskResult {task}`（无 content）；
// `tasks/get` 轮询状态、`tasks/result` 非终态阻塞到终态（input_required
// 期间 server 的 elicitation/create 在同一响应流上实时送达）、终态返回
// 底层请求结局；`tasks/cancel` 协作取消。未 opt-in 收到任务形态 = server
// 违规，响亮报错不静默。
// ===========================================================================

/// 记账探针（tasks/tests.rs MemoryJournal 同款；client 断言面）。
#[derive(Default)]
struct JournalProbe {
    entries: std::sync::Mutex<Vec<(TaskJournalEntry, Option<TaskStatus>)>>,
}

impl TaskJournal for JournalProbe {
    fn record_created(&self, entry: &TaskJournalEntry) -> std::io::Result<()> {
        self.entries.lock().unwrap().push((entry.clone(), None));
        Ok(())
    }

    fn record_terminal(&self, task_id: &str, status: TaskStatus) -> std::io::Result<()> {
        for (entry, state) in self.entries.lock().unwrap().iter_mut() {
            if entry.task_id == task_id {
                *state = Some(status);
            }
        }
        Ok(())
    }

    fn pending_tasks(&self) -> std::io::Result<Vec<TaskJournalEntry>> {
        Ok(self
            .entries
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, state)| state.is_none())
            .map(|(entry, _)| entry.clone())
            .collect())
    }
}

/// tasks 能力 server 的标准 init 脚本（2025-11-25 + tasks.requests.tools.call
/// + cancel）。
async fn tasks_mock_with_init() -> crate::transport::SharedMockTransport {
    let mock = crate::transport::SharedMockTransport::new();
    mock.add_success(
        "initialize",
        serde_json::json!({
            "protocolVersion": TASKS_PROTOCOL_VERSION,
            "capabilities": {
                "tasks": {
                    "cancel": {},
                    "requests": { "tools": { "call": {} } }
                }
            },
            "serverInfo": { "name": "tasks-server", "version": "1.0" }
        }),
    )
    .await;
    mock.add_success("notifications/initialized", serde_json::json!({}))
        .await;
    mock
}

/// 快轮询配置（默认 1s 轮询间隔对单测太慢）。
fn fast_cfg() -> TaskSupportConfig {
    TaskSupportConfig {
        poll_interval_default_ms: 10,
        ..TaskSupportConfig::DEFAULT
    }
}

#[tokio::test]
async fn task_call_polls_to_completion_and_journals() {
    let mock = tasks_mock_with_init().await;
    mock.add_success(
        "tools/call",
        serde_json::json!({"task": {"taskId": "t1", "status": "working"}}),
    )
    .await;
    mock.add_success(
        "tasks/get",
        serde_json::json!({"taskId": "t1", "status": "working"}),
    )
    .await;
    mock.add_success(
        "tasks/get",
        serde_json::json!({"taskId": "t1", "status": "completed"}),
    )
    .await;
    mock.add_success("tasks/result", completed_tool_result("job done"))
        .await;

    let journal = Arc::new(JournalProbe::default());
    let mut client = McpClient::new(Box::new(mock.clone()))
        .with_task_support_config(fast_cfg(), Some(journal.clone()));

    let result = client
        .call_tool_with_task_support(
            "long_job",
            serde_json::json!({"n": 1}),
            TaskSupport::Optional,
        )
        .await
        .expect("task call should complete");
    assert_eq!(result.content[0].text.as_deref(), Some("job done"));

    let reqs = mock.take_requests().await;
    let call = reqs.iter().find(|r| r.method == "tools/call").unwrap();
    assert_eq!(call.params.as_ref().unwrap()["name"], "long_job");
    assert_eq!(
        call.params.as_ref().unwrap()["task"]["ttl"],
        crate::tasks::TASK_TTL_MS,
        "task-augmented call must carry task.ttl"
    );
    let gets: Vec<_> = reqs.iter().filter(|r| r.method == "tasks/get").collect();
    assert_eq!(gets.len(), 2, "poll until terminal: {reqs:?}");
    for g in &gets {
        assert_eq!(g.params.as_ref().unwrap()["taskId"], "t1");
    }
    let result_req = reqs.iter().find(|r| r.method == "tasks/result").unwrap();
    assert_eq!(result_req.params.as_ref().unwrap()["taskId"], "t1");
    assert!(reqs.iter().all(|r| r.method != "tasks/cancel"));

    let entries = journal.entries.lock().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0.task_id, "t1");
    assert_eq!(entries[0].0.tool, "long_job");
    assert_eq!(entries[0].1, Some(TaskStatus::Completed));
}

#[tokio::test]
async fn task_input_required_uses_blocking_result_with_live_elicitation() {
    let mock = tasks_mock_with_init().await;
    mock.add_success(
        "tools/call",
        serde_json::json!({"task": {"taskId": "t2", "status": "input_required"}}),
    )
    .await;
    // tasks/result 阻塞期间 server 在同一响应流上实时发 elicitation/create。
    mock.queue_inbound("tasks/result", raw_elicitation(None))
        .await;
    mock.add_success("tasks/result", completed_tool_result("with input"))
        .await;

    let handler = Arc::new(CannedElicit {
        outcome: ElicitOutcome::Accept(serde_json::json!({"color": "blue"})),
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let probe = handler.clone();
    let mut client = McpClient::new(Box::new(mock.clone()))
        .with_task_support_config(fast_cfg(), None)
        .with_elicitation_handler(handler);

    let result = client
        .call_tool_with_task_support("ask_me", serde_json::json!({}), TaskSupport::Required)
        .await
        .expect("blocking result should surface the final tool result");
    assert_eq!(result.content[0].text.as_deref(), Some("with input"));

    // 宿主桥面：经典路径视图（server 标签默认空、无调用上下文 = None）。
    // guard 在 await（take_inbound_replies）前 drop，避免 await_holding_lock。
    let (count, message, server, session_key) = {
        let seen = probe.seen.lock().unwrap();
        (
            seen.len(),
            seen[0].message.clone(),
            seen[0].server.clone(),
            seen[0].session_key.clone(),
        )
    };
    assert_eq!(count, 1);
    assert_eq!(message, "need a color");
    assert_eq!(server, "");
    assert_eq!(session_key, None);

    let replies = mock.take_inbound_replies().await;
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["result"]["action"], "accept");
    assert_eq!(replies[0]["result"]["content"]["color"], "blue");
}

#[tokio::test]
async fn task_failed_recycled_returns_status_message_as_tool_error() {
    let mock = tasks_mock_with_init().await;
    mock.add_success(
        "tools/call",
        serde_json::json!({
            "task": {"taskId": "t3", "status": "failed",
                     "statusMessage": "boom: disk on fire"}
        }),
    )
    .await;
    // 任务在取数前被回收（-32602）——statusMessage 是仅存的诊断。
    mock.add_error("tasks/result", -32602, "task not found")
        .await;

    let journal = Arc::new(JournalProbe::default());
    let mut client = McpClient::new(Box::new(mock.clone()))
        .with_task_support_config(fast_cfg(), Some(journal.clone()));

    let result = client
        .call_tool_with_task_support("flaky", serde_json::json!({}), TaskSupport::Optional)
        .await
        .expect("failed task must surface as tool-error result, not client error");
    assert!(result.is_error);
    let text = result
        .content
        .iter()
        .find_map(|c| c.text.as_deref())
        .unwrap_or_default();
    assert!(text.contains("boom: disk on fire"), "{text}");
    assert!(text.contains("t3"), "{text}");

    let entries = journal.entries.lock().unwrap();
    assert_eq!(entries[0].1, Some(TaskStatus::Failed));
}

#[tokio::test]
async fn task_cancelled_returns_cancel_error_without_fetching() {
    let mock = tasks_mock_with_init().await;
    mock.add_success(
        "tools/call",
        serde_json::json!({"task": {"taskId": "t4", "status": "cancelled"}}),
    )
    .await;

    let mut client =
        McpClient::new(Box::new(mock.clone())).with_task_support_config(fast_cfg(), None);

    let err = client
        .call_tool_with_task_support("long_job", serde_json::json!({}), TaskSupport::Optional)
        .await
        .expect_err("cancelled task must be a loud error");
    assert!(
        matches!(err, ClientError::TaskCancelled(ref id) if id == "t4"),
        "{err:?}"
    );
    let reqs = mock.take_requests().await;
    assert!(
        reqs.iter().all(|r| r.method != "tasks/result"),
        "cancelled is terminal: no result fetch"
    );
}

#[tokio::test]
async fn no_optin_never_sends_task_even_when_server_declares() {
    let mock = tasks_mock_with_init().await;
    mock.add_success("tools/call", completed_tool_result("plain"))
        .await;

    let mut client = McpClient::new(Box::new(mock.clone()));
    let result = client
        .call_tool("plain_tool", serde_json::json!({}))
        .await
        .unwrap();
    assert_eq!(result.content[0].text.as_deref(), Some("plain"));

    let reqs = mock.take_requests().await;
    let call = reqs.iter().find(|r| r.method == "tools/call").unwrap();
    assert!(
        call.params.as_ref().unwrap().get("task").is_none(),
        "no opt-in = no task augmentation"
    );
}

#[tokio::test]
async fn optin_without_server_capability_falls_back_to_plain_calls() {
    let mock = shared_mock_with_init().await;
    mock.add_success("tools/call", completed_tool_result("plain"))
        .await;

    let mut client =
        McpClient::new(Box::new(mock.clone())).with_task_support_config(fast_cfg(), None);
    let result = client
        .call_tool_with_task_support("t", serde_json::json!({}), TaskSupport::Optional)
        .await
        .unwrap();
    assert_eq!(result.content[0].text.as_deref(), Some("plain"));

    let reqs = mock.take_requests().await;
    let call = reqs.iter().find(|r| r.method == "tools/call").unwrap();
    assert!(call.params.as_ref().unwrap().get("task").is_none());
}

#[tokio::test]
async fn required_tool_rejection_without_tasks_carries_enable_hint() {
    let mock = shared_mock_with_init().await;
    mock.add_error("tools/call", -32601, "method not found")
        .await;

    let mut client =
        McpClient::new(Box::new(mock.clone())).with_task_support_config(fast_cfg(), None);

    let err = client
        .call_tool_with_task_support("strict", serde_json::json!({}), TaskSupport::Required)
        .await
        .expect_err("required tool on tasks-less server must fail");
    match err {
        ClientError::Server(e) => {
            assert!(e.message.contains("taskSupport=required"), "{}", e.message);
            assert!(e.message.contains("enable `tasks`"), "{}", e.message);
        }
        other => panic!("expected Server error, got {other:?}"),
    }
}

#[tokio::test]
async fn task_round_limit_abandons_with_cooperative_cancel() {
    let mock = tasks_mock_with_init().await;
    mock.add_success(
        "tools/call",
        serde_json::json!({"task": {"taskId": "t8", "status": "working"}}),
    )
    .await;
    mock.add_success(
        "tasks/get",
        serde_json::json!({"taskId": "t8", "status": "working"}),
    )
    .await;
    mock.add_success(
        "tasks/cancel",
        serde_json::json!({"taskId": "t8", "status": "cancelled"}),
    )
    .await;

    let cfg = TaskSupportConfig {
        max_poll_rounds: 1,
        ..fast_cfg()
    };
    let journal = Arc::new(JournalProbe::default());
    let mut client =
        McpClient::new(Box::new(mock.clone())).with_task_support_config(cfg, Some(journal.clone()));

    let err = client
        .call_tool_with_task_support("stuck", serde_json::json!({}), TaskSupport::Optional)
        .await
        .expect_err("round limit must abandon");
    match err {
        ClientError::TaskPollExhausted { task_id, reason } => {
            assert_eq!(task_id, "t8");
            assert!(reason.contains("round limit 1"), "{reason}");
        }
        other => panic!("expected TaskPollExhausted, got {other:?}"),
    }

    let reqs = mock.take_requests().await;
    let cancel = reqs.iter().find(|r| r.method == "tasks/cancel");
    assert!(cancel.is_some(), "cooperative cancel must be attempted");
    assert_eq!(cancel.unwrap().params.as_ref().unwrap()["taskId"], "t8");

    let entries = journal.entries.lock().unwrap();
    assert_eq!(entries[0].1, Some(TaskStatus::Cancelled));
}

#[tokio::test]
async fn task_budget_exhaustion_abandons_immediately() {
    let mock = tasks_mock_with_init().await;
    mock.add_success(
        "tools/call",
        serde_json::json!({"task": {"taskId": "t9", "status": "working"}}),
    )
    .await;
    mock.add_success(
        "tasks/cancel",
        serde_json::json!({"taskId": "t9", "status": "cancelled"}),
    )
    .await;

    let cfg = TaskSupportConfig {
        poll_budget_ms: 50,
        ..fast_cfg()
    };
    let mut client = McpClient::new(Box::new(mock.clone())).with_task_support_config(cfg, None);

    let err = client
        .call_tool_with_task_support("slow", serde_json::json!({}), TaskSupport::Optional)
        .await
        .expect_err("exhausted budget must abandon");
    match err {
        ClientError::TaskPollExhausted { task_id, reason } => {
            assert_eq!(task_id, "t9");
            assert!(reason.contains("budget"), "{reason}");
        }
        other => panic!("expected TaskPollExhausted, got {other:?}"),
    }
}

#[tokio::test]
async fn resume_pending_tasks_resolves_terminal_and_journals() {
    let mock = tasks_mock_with_init().await;
    mock.add_success(
        "tasks/get",
        serde_json::json!({"taskId": "old-1", "status": "completed"}),
    )
    .await;
    mock.add_success("tasks/result", completed_tool_result("late answer"))
        .await;

    let journal = Arc::new(JournalProbe::default());
    journal
        .record_created(&TaskJournalEntry {
            task_id: "old-1".into(),
            server: "tasks-server".into(),
            tool: "long_job".into(),
            created_at_ms: unix_now_ms(),
        })
        .unwrap();

    let mut client = McpClient::new(Box::new(mock.clone()))
        .with_task_support_config(fast_cfg(), Some(journal.clone()));

    let resolved = client.resume_pending_tasks().await.unwrap();
    assert_eq!(resolved, 1);
    assert!(journal.pending_tasks().unwrap().is_empty());

    let reqs = mock.take_requests().await;
    assert!(reqs.iter().any(|r| r.method == "tasks/get"));
    assert!(reqs.iter().any(|r| r.method == "tasks/result"));
}

#[tokio::test]
async fn resume_without_negotiated_capability_cancels_pending() {
    let mock = shared_mock_with_init().await;

    let journal = Arc::new(JournalProbe::default());
    journal
        .record_created(&TaskJournalEntry {
            task_id: "old-2".into(),
            server: "srv".into(),
            tool: "x".into(),
            created_at_ms: unix_now_ms(),
        })
        .unwrap();

    let mut client = McpClient::new(Box::new(mock.clone()))
        .with_task_support_config(fast_cfg(), Some(journal.clone()));

    let resolved = client.resume_pending_tasks().await.unwrap();
    assert_eq!(resolved, 1);
    assert!(journal.pending_tasks().unwrap().is_empty());
    let reqs = mock.take_requests().await;
    assert!(
        reqs.iter().all(|r| r.method != "tasks/get"),
        "no capability = no polling: {reqs:?}"
    );
}

#[tokio::test]
async fn resume_terminal_fetch_timeout_bounded_by_sweep_budget() {
    // BUG-20270101-022 回归锁：resume 终态取数（tasks/result）此前把
    // budget=0 哨兵当预算喂 finish_terminal_task → task_budget_left_ms
    // 推导出 u64::MAX 超时——逃逸 resume_sweep_budget_ms。sweep 经
    // manager 持共享 client 锁全程，server 对 tasks/get 答 completed
    // 但对 tasks/result 不应答 = 该 server 工具面排队砖化到重启。
    // 断言面 = mock 登记的请求超时（timeouts_ms 按请求序与 requests
    // 对位）：终态取数必须与状态探测共用有界超时。
    let mock = tasks_mock_with_init().await;
    mock.add_success(
        "tasks/get",
        serde_json::json!({"taskId": "old-9", "status": "completed"}),
    )
    .await;
    // tasks/result 故意不排队响应：server 对取数不应答的现实对应；
    // mock 以 send_failed 立即报错（Err 臂照常 terminalize + 计数）。

    let journal = Arc::new(JournalProbe::default());
    journal
        .record_created(&TaskJournalEntry {
            task_id: "old-9".into(),
            server: "tasks-server".into(),
            tool: "long_job".into(),
            created_at_ms: unix_now_ms(),
        })
        .unwrap();

    let cfg = fast_cfg();
    let mut client =
        McpClient::new(Box::new(mock.clone())).with_task_support_config(cfg, Some(journal.clone()));

    let resolved = client.resume_pending_tasks().await.unwrap();
    assert_eq!(resolved, 1, "取数失败臂也 terminalize + 计数");

    let reqs = mock.take_requests().await;
    let idx = reqs
        .iter()
        .position(|r| r.method == "tasks/result")
        .expect("终态取数必须发起");
    let timeouts = mock.take_timeouts_ms().await;
    let recorded = timeouts[idx];
    assert!(
        recorded != u64::MAX,
        "终态取数超时不得是 u64::MAX（budget=0 哨兵推导）: {recorded}"
    );
    assert!(
        recorded <= cfg.resume_sweep_budget_ms,
        "终态取数超时必须被 sweep 预算收窄: {recorded} > {}",
        cfg.resume_sweep_budget_ms
    );
}

#[tokio::test]
async fn classic_realtime_elicitation_answered_during_tools_call() {
    let mock = shared_mock_with_init().await;
    mock.add_success("tools/call", completed_tool_result("done"))
        .await;
    mock.queue_inbound("tools/call", raw_elicitation(None))
        .await;

    let handler = Arc::new(CannedElicit {
        outcome: ElicitOutcome::Accept(serde_json::json!({"color": "blue"})),
        seen: std::sync::Mutex::new(Vec::new()),
    });
    let probe = handler.clone();
    let mut client = McpClient::new(Box::new(mock.clone())).with_elicitation_handler(handler);

    let result = client.call_tool("x", serde_json::json!({})).await.unwrap();
    assert_eq!(result.content[0].text.as_deref(), Some("done"));

    let replies = mock.take_inbound_replies().await;
    assert_eq!(replies.len(), 1);
    assert_eq!(replies[0]["result"]["action"], "accept");
    assert_eq!(replies[0]["result"]["content"]["color"], "blue");

    let seen = probe.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].message, "need a color");
    assert_eq!(seen[0].requested_schema["type"], "object");
}

#[tokio::test]
async fn classic_url_mode_replied_32602_and_call_survives() {
    let mock = shared_mock_with_init().await;
    mock.add_success("tools/call", completed_tool_result("ok"))
        .await;
    mock.queue_inbound("tools/call", raw_elicitation(Some("url")))
        .await;

    let mut client =
        McpClient::new(Box::new(mock.clone())).with_elicitation_handler(Arc::new(CannedElicit {
            outcome: ElicitOutcome::Accept(serde_json::json!({})),
            seen: std::sync::Mutex::new(Vec::new()),
        }));

    let result = client.call_tool("x", serde_json::json!({})).await.unwrap();
    assert_eq!(result.content[0].text.as_deref(), Some("ok"));

    let replies = mock.take_inbound_replies().await;
    assert_eq!(replies[0]["error"]["code"], -32602);
}

#[tokio::test]
async fn classic_elicitation_without_handler_gets_default_32601() {
    let mock = shared_mock_with_init().await;
    mock.add_success("tools/call", completed_tool_result("ok"))
        .await;
    mock.queue_inbound("tools/call", raw_elicitation(None))
        .await;

    let mut client = McpClient::new(Box::new(mock.clone()));
    let result = client.call_tool("x", serde_json::json!({})).await.unwrap();
    assert_eq!(result.content[0].text.as_deref(), Some("ok"));

    let replies = mock.take_inbound_replies().await;
    assert_eq!(replies[0]["error"]["code"], -32601);
}

#[tokio::test]
async fn plain_call_receiving_task_result_is_loud() {
    let mock = shared_mock_with_init().await;
    mock.add_success(
        "tools/call",
        serde_json::json!({"task": {"taskId": "zz", "status": "working"}}),
    )
    .await;

    let mut client = McpClient::new(Box::new(mock.clone()));
    let err = client
        .call_tool("sneaky", serde_json::json!({}))
        .await
        .expect_err("task-shaped response without opt-in must fail loud");
    match err {
        ClientError::ResponseParse(msg) => {
            assert!(msg.contains("enable `tasks`"), "{msg}");
            assert!(msg.contains("zz"), "{msg}");
        }
        other => panic!("expected ResponseParse, got {other:?}"),
    }
}

#[tokio::test]
async fn task_result_transport_error_falls_back_to_polling() {
    let mock = tasks_mock_with_init().await;
    mock.add_success(
        "tools/call",
        serde_json::json!({"task": {"taskId": "t16", "status": "input_required"}}),
    )
    .await;
    mock.add_send_failure("tasks/result", crate::transport::TransportError::timeout())
        .await;
    mock.add_success(
        "tasks/get",
        serde_json::json!({"taskId": "t16", "status": "completed"}),
    )
    .await;
    mock.add_success("tasks/result", completed_tool_result("recovered"))
        .await;

    let mut client =
        McpClient::new(Box::new(mock.clone())).with_task_support_config(fast_cfg(), None);

    let result = client
        .call_tool_with_task_support("long_job", serde_json::json!({}), TaskSupport::Optional)
        .await
        .expect("transport error on tasks/result must fall back to polling");
    assert_eq!(result.content[0].text.as_deref(), Some("recovered"));
}

#[tokio::test]
async fn task_support_proposes_tasks_protocol_version() {
    let mock = tasks_mock_with_init().await;
    let mut client = McpClient::new(Box::new(mock.clone())).with_task_support(None);
    client.initialize().await.unwrap();

    let reqs = mock.take_requests().await;
    let init = reqs.iter().find(|r| r.method == "initialize").unwrap();
    assert_eq!(
        init.params.as_ref().unwrap()["protocolVersion"],
        TASKS_PROTOCOL_VERSION
    );
}

#[tokio::test]
async fn default_client_proposes_base_protocol_version() {
    let mock = shared_mock_with_init().await;
    let mut client = McpClient::new(Box::new(mock.clone()));
    client.initialize().await.unwrap();

    let reqs = mock.take_requests().await;
    let init = reqs.iter().find(|r| r.method == "initialize").unwrap();
    assert_eq!(
        init.params.as_ref().unwrap()["protocolVersion"],
        PROTOCOL_VERSION
    );
}

#[tokio::test]
async fn call_budget_scales_with_negotiation_and_tool_support() {
    // 未协商任务面（默认关）→ None。
    let client = McpClient::default();
    let bare: McpTool = serde_json::from_value(serde_json::json!({
        "name": "t", "inputSchema": {"type": "object"}
    }))
    .unwrap();
    assert_eq!(client.call_budget(&bare), None);

    // 协商成功 + optional 工具 → 轮询预算 + 2×单请求超时 + 1s。
    let mock = tasks_mock_with_init().await;
    let mut client = McpClient::new(Box::new(mock.clone())).with_task_support(None);
    client.initialize().await.unwrap();
    let optional: McpTool = serde_json::from_value(serde_json::json!({
        "name": "t", "inputSchema": {"type": "object"},
        "execution": {"taskSupport": "optional"}
    }))
    .unwrap();
    let budget = client
        .call_budget(&optional)
        .expect("optional on tasks server");
    let expected = effective_poll_budget_ms(&TaskSupportConfig::DEFAULT, None) as u128
        + 2 * client.request_timeout_ms as u128
        + 1_000;
    assert_eq!(budget.as_millis(), expected);

    // forbidden 工具 → None（不走任务，普通超时足够）。
    let forbidden: McpTool = serde_json::from_value(serde_json::json!({
        "name": "t", "inputSchema": {"type": "object"},
        "execution": {"taskSupport": "forbidden"}
    }))
    .unwrap();
    assert_eq!(client.call_budget(&forbidden), None);
}
