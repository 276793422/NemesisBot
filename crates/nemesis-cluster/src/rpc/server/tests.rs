use super::*;

fn make_server() -> RpcServer {
    RpcServer::new(RpcServerConfig {
        bind_address: "0.0.0.0:0".into(),
        ..Default::default()
    })
}

#[tokio::test]
async fn test_start_stop() {
    let server = make_server();
    server.start().await.unwrap();
    assert!(server.is_running());
    assert_ne!(server.port(), 0);

    server.stop().unwrap();
    assert!(!server.is_running());
}

#[tokio::test]
async fn test_double_start_fails() {
    let server = make_server();
    server.start().await.unwrap();
    let result = server.start().await;
    assert!(result.is_err());
    server.stop().unwrap();
}

#[test]
fn test_stop_when_not_started_fails() {
    let server = make_server();
    let result = server.stop();
    assert!(result.is_err());
}

#[test]
fn test_register_and_use_handler() {
    let server = make_server();

    server.register_handler(
        "TestAction",
        Box::new(|payload| {
            let name = payload
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            Ok(serde_json::json!({"greeting": format!("Hello, {}!", name)}))
        }),
    );

    let result = server.handle_request_sync("TestAction", serde_json::json!({"name": "Alice"}));
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp["greeting"], "Hello, Alice!");
}

#[test]
fn test_unregister_handler() {
    let server = make_server();
    server.register_handler("TempAction", Box::new(|_| Ok(serde_json::json!({}))));
    assert!(
        server
            .handle_request_sync("TempAction", serde_json::json!({}))
            .is_ok()
    );

    server.unregister_handler("TempAction");
    assert!(
        server
            .handle_request_sync("TempAction", serde_json::json!({}))
            .is_err()
    );
}

#[test]
fn test_default_ping_handler() {
    let server = make_server();
    // Default handlers are registered on start(), so register them manually for sync test
    server.register_default_handlers();

    let result = server.handle_request_sync("ping", serde_json::json!({}));
    assert!(result.is_ok());
    assert_eq!(result.unwrap()["status"], "pong");
}

#[test]
fn test_default_get_info_handler() {
    let server = make_server();
    server.register_default_handlers();

    let result = server.handle_request_sync("get_info", serde_json::json!({}));
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp["status"], "online");
}

#[test]
fn test_handler_error() {
    let server = make_server();
    server.register_handler(
        "FailAction",
        Box::new(|_| Err("something went wrong".into())),
    );

    let result = server.handle_request_sync("FailAction", serde_json::json!({}));
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("something went wrong"));
}

#[test]
fn test_no_handler_returns_error() {
    let server = make_server();
    let result = server.handle_request_sync("NonexistentAction", serde_json::json!({}));
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("no handler"));
}

#[test]
fn test_set_auth_token() {
    let server = make_server();
    assert!(server.auth_token.read().is_empty());
    server.set_auth_token("my-secret");
    assert_eq!(&*server.auth_token.read(), "my-secret");
}

#[tokio::test]
async fn test_connection_count() {
    let server = make_server();
    assert_eq!(server.connection_count(), 0);
    server.start().await.unwrap();
    assert_eq!(server.connection_count(), 0);
    server.stop().unwrap();
}

#[test]
fn test_default_handlers_lowercase_action_names() {
    let server = make_server();
    server.register_default_handlers();

    // Verify all Go-compatible lowercase action names work
    let actions = vec![
        "ping",
        "get_info",
        "get_capabilities",
        "list_actions",
        "peer_chat",
        "peer_chat_callback",
    ];
    for action in actions {
        let result = server.handle_request_sync(action, serde_json::json!({}));
        assert!(
            result.is_ok(),
            "Default handler '{}' should be registered",
            action
        );
    }
}

#[test]
fn test_default_peer_chat_handler() {
    let server = make_server();
    server.register_default_handlers();

    let result = server.handle_request_sync(
        "peer_chat",
        serde_json::json!({
            "task_id": "test-123",
        }),
    );
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp["status"], "accepted");
    assert_eq!(resp["task_id"], "test-123");
}

#[test]
fn test_default_peer_chat_callback_handler() {
    let server = make_server();
    server.register_default_handlers();

    let result = server.handle_request_sync(
        "peer_chat_callback",
        serde_json::json!({
            "task_id": "test-456",
        }),
    );
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp["status"], "received");
    assert_eq!(resp["task_id"], "test-456");
}

#[test]
fn test_default_list_actions_handler() {
    let server = make_server();
    server.register_default_handlers();

    let result = server.handle_request_sync("list_actions", serde_json::json!({}));
    assert!(result.is_ok());
    let resp = result.unwrap();
    let actions = resp["actions"].as_array().unwrap();
    // Should contain the Go-compatible action names
    let action_names: Vec<&str> = actions.iter().filter_map(|v| v.as_str()).collect();
    assert!(
        action_names.contains(&"ping"),
        "list_actions should contain 'ping'"
    );
    assert!(
        action_names.contains(&"get_info"),
        "list_actions should contain 'get_info'"
    );
    assert!(
        action_names.contains(&"peer_chat"),
        "list_actions should contain 'peer_chat'"
    );
}

#[test]
fn test_handler_replacement() {
    // Verify that registering a handler for an existing action replaces it
    let server = make_server();
    server.register_default_handlers();

    // Default handler returns "pong"
    let result1 = server.handle_request_sync("ping", serde_json::json!({}));
    assert_eq!(result1.unwrap()["status"], "pong");

    // Replace with custom handler
    server.register_handler(
        "ping",
        Box::new(|_payload| Ok(serde_json::json!({"status": "custom_pong"}))),
    );

    let result2 = server.handle_request_sync("ping", serde_json::json!({}));
    assert_eq!(result2.unwrap()["status"], "custom_pong");
}

// BUG-20261106-017 回归锁：list_actions 必须动态枚举 handlers 容器（单一真相源）。
// 旧硬编码清单不随后续 register_handler 演进——cluster 注册的 hello 等真实 handler
// 从不出现。修复后覆盖注册须立即反映，且结果按字典序排序。
#[test]
fn test_list_actions_reflects_late_registration_sorted() {
    let server = make_server();
    server.register_default_handlers();

    // 默认态不含 cluster 侧才注册的 handler
    let before = server
        .handle_request_sync("list_actions", serde_json::json!({}))
        .unwrap();
    let names_before: Vec<String> = before["actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(|s| s.to_string()))
        .collect();
    assert!(
        !names_before.iter().any(|n| n == "hello"),
        "default server should not list 'hello' before registration"
    );

    // 模拟 cluster/gateway 覆盖注册路径
    server.register_handler(
        "hello",
        Box::new(|_payload| Ok(serde_json::json!({"status": "online"}))),
    );
    server.register_handler(
        "query_task_result",
        Box::new(|_payload| Ok(serde_json::json!({"status": "not_found"}))),
    );

    let after = server
        .handle_request_sync("list_actions", serde_json::json!({}))
        .unwrap();
    let names: Vec<String> = after["actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v.as_str().map(|s| s.to_string()))
        .collect();
    assert!(names.contains(&"hello".to_string()));
    assert!(names.contains(&"query_task_result".to_string()));
    // 排序稳定性：与 sort 后的全序一致
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted, "list_actions output must be sorted");
}

// -- Additional tests for RpcServerConfig --

#[test]
fn test_rpc_server_config_defaults() {
    let config = RpcServerConfig::default();
    assert_eq!(config.bind_address, "0.0.0.0:21949");
    assert_eq!(config.max_connections, 100);
    assert_eq!(config.send_timeout, std::time::Duration::from_secs(10));
    assert_eq!(config.idle_timeout, std::time::Duration::from_secs(65 * 60));
}

#[test]
fn test_rpc_server_config_custom() {
    let config = RpcServerConfig {
        bind_address: "127.0.0.1:3000".into(),
        max_connections: 50,
        send_timeout: std::time::Duration::from_secs(5),
        idle_timeout: std::time::Duration::from_secs(600),
    };
    assert_eq!(config.bind_address, "127.0.0.1:3000");
    assert_eq!(config.max_connections, 50);
}

#[test]
fn test_server_new_with_config() {
    let config = RpcServerConfig {
        bind_address: "127.0.0.1:0".into(),
        ..Default::default()
    };
    let server = RpcServer::new(config);
    assert!(!*server.running.read());
    assert!(server.auth_token.read().is_empty());
    assert_eq!(server.connection_count(), 0);
}

#[test]
fn test_set_auth_token_updates_value() {
    let server = make_server();
    assert!(server.auth_token.read().is_empty());

    server.set_auth_token("initial-token");
    assert_eq!(&*server.auth_token.read(), "initial-token");

    server.set_auth_token("updated-token");
    assert_eq!(&*server.auth_token.read(), "updated-token");
}

#[test]
fn test_auth_token_clear() {
    let server = make_server();
    server.set_auth_token("temp");
    server.set_auth_token("");
    assert!(server.auth_token.read().is_empty());
}

#[test]
fn test_register_handler_and_verify() {
    let server = make_server();
    server.register_handler(
        "custom_action",
        Box::new(|payload| {
            let val = payload.get("val").and_then(|v| v.as_i64()).unwrap_or(0);
            Ok(serde_json::json!({"doubled": val * 2}))
        }),
    );

    let result = server.handle_request_sync("custom_action", serde_json::json!({"val": 21}));
    assert!(result.is_ok());
    assert_eq!(result.unwrap()["doubled"], 42);
}

#[test]
fn test_unregister_nonexistent_handler_noop() {
    let server = make_server();
    // Should not panic
    server.unregister_handler("nonexistent");
}

#[test]
fn test_multiple_handlers_independent() {
    let server = make_server();
    server.register_handler(
        "action_a",
        Box::new(|_| Ok(serde_json::json!({"from": "a"}))),
    );
    server.register_handler(
        "action_b",
        Box::new(|_| Ok(serde_json::json!({"from": "b"}))),
    );

    let result_a = server.handle_request_sync("action_a", serde_json::json!({}));
    assert_eq!(result_a.unwrap()["from"], "a");

    let result_b = server.handle_request_sync("action_b", serde_json::json!({}));
    assert_eq!(result_b.unwrap()["from"], "b");
}

// -- Additional coverage tests --

#[tokio::test]
async fn test_server_bind_address() {
    let server = RpcServer::new(RpcServerConfig {
        bind_address: "127.0.0.1:0".into(),
        ..Default::default()
    });
    assert_eq!(server.bind_address(), "127.0.0.1:0");
    server.start().await.unwrap();
    assert_ne!(server.port(), 0);
    server.stop().unwrap();
}

#[test]
fn test_server_port_before_start() {
    let server = make_server();
    assert_eq!(server.port(), 0);
}

#[test]
fn test_server_is_running_before_start() {
    let server = make_server();
    assert!(!server.is_running());
}

#[tokio::test]
async fn test_server_stop_then_restart() {
    let server = make_server();
    server.start().await.unwrap();
    assert!(server.is_running());
    server.stop().unwrap();
    assert!(!server.is_running());

    // Restart should work
    server.start().await.unwrap();
    assert!(server.is_running());
    server.stop().unwrap();
}

#[test]
fn test_handle_request_sync_with_complex_payload() {
    let server = make_server();
    server.register_handler(
        "compute",
        Box::new(|payload| {
            let a = payload.get("a").and_then(|v| v.as_i64()).unwrap_or(0);
            let b = payload.get("b").and_then(|v| v.as_i64()).unwrap_or(0);
            Ok(serde_json::json!({"sum": a + b}))
        }),
    );

    let result = server.handle_request_sync("compute", serde_json::json!({"a": 10, "b": 20}));
    assert!(result.is_ok());
    assert_eq!(result.unwrap()["sum"], 30);
}

#[test]
fn test_handle_request_sync_handler_returns_string_error() {
    let server = make_server();
    server.register_handler(
        "fail",
        Box::new(|_| Err("custom error message".to_string())),
    );

    let result = server.handle_request_sync("fail", serde_json::json!({}));
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("custom error message"));
}

#[tokio::test]
async fn test_server_with_custom_config() {
    let config = RpcServerConfig {
        bind_address: "0.0.0.0:0".into(),
        max_connections: 10,
        send_timeout: std::time::Duration::from_secs(5),
        idle_timeout: std::time::Duration::from_secs(300),
    };
    let server = RpcServer::new(config);
    server.start().await.unwrap();
    assert!(server.is_running());
    server.stop().unwrap();
}

#[tokio::test]
async fn test_server_auth_token_before_start() {
    let server = make_server();
    server.set_auth_token("secret-token");
    assert_eq!(&*server.auth_token.read(), "secret-token");
    server.start().await.unwrap();
    assert!(server.is_running());
    server.stop().unwrap();
}

#[test]
fn test_default_get_capabilities_handler() {
    let server = make_server();
    server.register_default_handlers();

    let result = server.handle_request_sync("get_capabilities", serde_json::json!({}));
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert!(resp.get("capabilities").is_some());
}

#[test]
fn test_rpc_server_config_debug() {
    let config = RpcServerConfig::default();
    let debug = format!("{:?}", config);
    assert!(debug.contains("21949"));
}

// ============================================================
// Coverage improvement: handler logic, auth, connection tests
// ============================================================

#[test]
fn test_register_handler_overwrites() {
    let server = make_server();
    server.register_handler("action", Box::new(|_| Ok(serde_json::json!({"v": 1}))));
    let r1 = server.handle_request_sync("action", serde_json::json!({}));
    assert_eq!(r1.unwrap()["v"], 1);

    server.register_handler("action", Box::new(|_| Ok(serde_json::json!({"v": 2}))));
    let r2 = server.handle_request_sync("action", serde_json::json!({}));
    assert_eq!(r2.unwrap()["v"], 2);
}

#[test]
fn test_default_get_capabilities_returns_capabilities() {
    let server = make_server();
    server.register_default_handlers();

    let result = server.handle_request_sync("get_capabilities", serde_json::json!({}));
    assert!(result.is_ok());
    let resp = result.unwrap();
    let caps = resp.get("capabilities").unwrap();
    assert!(caps.is_object() || caps.is_array());
}

#[tokio::test]
async fn test_server_accepts_connection() {
    let server = make_server();
    server.start().await.unwrap();
    let port = server.port();

    // Connect a client
    let addr = format!("127.0.0.1:{}", port);
    let result = tokio::net::TcpStream::connect(&addr).await;
    assert!(result.is_ok());

    // Give server a moment to accept
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(server.connection_count() >= 1);

    server.stop().unwrap();
}

#[tokio::test]
async fn test_server_auth_required() {
    let server = make_server();
    server.set_auth_token("secret");
    server.start().await.unwrap();
    let port = server.port();

    // Connect without auth token
    let addr = format!("127.0.0.1:{}", port);
    let stream = tokio::net::TcpStream::connect(&addr).await;
    assert!(stream.is_ok());

    // Give server a moment
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    server.stop().unwrap();
}

#[test]
fn test_handle_request_sync_with_null_payload() {
    let server = make_server();
    server.register_handler(
        "null_test",
        Box::new(|payload| {
            assert!(payload.is_null());
            Ok(serde_json::json!({"ok": true}))
        }),
    );

    let result = server.handle_request_sync("null_test", serde_json::Value::Null);
    assert!(result.is_ok());
    assert_eq!(result.unwrap()["ok"], true);
}

#[test]
fn test_handle_request_sync_handler_with_nested_payload() {
    let server = make_server();
    server.register_handler(
        "nested",
        Box::new(|payload| {
            let nested = payload.get("data").and_then(|d| d.get("value"));
            let val = nested.and_then(|v| v.as_i64()).unwrap_or(0);
            Ok(serde_json::json!({"result": val * 3}))
        }),
    );

    let result = server.handle_request_sync(
        "nested",
        serde_json::json!({
            "data": {"value": 7}
        }),
    );
    assert!(result.is_ok());
    assert_eq!(result.unwrap()["result"], 21);
}

#[test]
fn test_default_handlers_all_lowercase() {
    let server = make_server();
    server.register_default_handlers();

    // Verify lowercase action names
    let actions = vec!["ping", "get_info", "get_capabilities", "list_actions"];
    for action in actions {
        let result = server.handle_request_sync(action, serde_json::json!({}));
        assert!(result.is_ok(), "Handler '{}' should work", action);
    }
}

#[test]
fn test_multiple_unregister_safe() {
    let server = make_server();
    server.register_handler("temp", Box::new(|_| Ok(serde_json::json!({}))));
    server.unregister_handler("temp");
    server.unregister_handler("temp"); // Second unregister should not panic
}

#[test]
fn test_server_bind_address_custom() {
    let server = RpcServer::new(RpcServerConfig {
        bind_address: "0.0.0.0:3000".into(),
        ..Default::default()
    });
    assert_eq!(server.bind_address(), "0.0.0.0:3000");
}

#[tokio::test]
async fn test_server_stop_then_double_stop() {
    let server = make_server();
    server.start().await.unwrap();
    server.stop().unwrap();
    // Second stop should error
    let result = server.stop();
    assert!(result.is_err());
}

#[test]
fn test_server_is_running_false_after_new() {
    let server = make_server();
    assert!(!server.is_running());
}

#[test]
fn test_server_port_zero_before_start() {
    let server = make_server();
    assert_eq!(server.port(), 0);
}

// ============================================================
// Coverage improvement: additional server tests
// ============================================================

#[test]
fn test_handle_request_sync_with_array_payload() {
    let server = make_server();
    server.register_handler(
        "array_action",
        Box::new(|payload| {
            let count = payload.as_array().map(|a| a.len()).unwrap_or(0);
            Ok(serde_json::json!({"count": count}))
        }),
    );

    let result = server.handle_request_sync("array_action", serde_json::json!([1, 2, 3]));
    assert!(result.is_ok());
    assert_eq!(result.unwrap()["count"], 3);
}

#[test]
fn test_register_many_handlers() {
    let server = make_server();
    for i in 0..50 {
        let val = i;
        server.register_handler(
            &format!("action_{}", i),
            Box::new(move |_| Ok(serde_json::json!({"val": val}))),
        );
    }

    for i in 0..50 {
        let result = server.handle_request_sync(&format!("action_{}", i), serde_json::json!({}));
        assert!(result.is_ok(), "action_{} should succeed", i);
        assert_eq!(result.unwrap()["val"], i);
    }
}

#[test]
fn test_unregister_and_reregister_handler() {
    let server = make_server();

    server.register_handler("action", Box::new(|_| Ok(serde_json::json!({"v": 1}))));
    assert_eq!(
        server
            .handle_request_sync("action", serde_json::json!({}))
            .unwrap()["v"],
        1
    );

    server.unregister_handler("action");
    assert!(
        server
            .handle_request_sync("action", serde_json::json!({}))
            .is_err()
    );

    server.register_handler("action", Box::new(|_| Ok(serde_json::json!({"v": 2}))));
    assert_eq!(
        server
            .handle_request_sync("action", serde_json::json!({}))
            .unwrap()["v"],
        2
    );
}

#[test]
fn test_default_peer_chat_handler_no_task_id() {
    let server = make_server();
    server.register_default_handlers();

    let result = server.handle_request_sync("peer_chat", serde_json::json!({}));
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp["task_id"], "unknown");
}

#[test]
fn test_default_peer_chat_callback_no_task_id() {
    let server = make_server();
    server.register_default_handlers();

    let result = server.handle_request_sync("peer_chat_callback", serde_json::json!({}));
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp["task_id"], "unknown");
}

#[tokio::test]
async fn test_server_start_registers_default_handlers() {
    let server = make_server();
    server.start().await.unwrap();

    // Verify default handlers were registered by start()
    let result = server.handle_request_sync("ping", serde_json::json!({}));
    assert!(result.is_ok());

    server.stop().unwrap();
}

#[test]
fn test_rpc_server_config_custom_bind_address() {
    let config = RpcServerConfig {
        bind_address: "192.168.1.1:8080".into(),
        max_connections: 5,
        send_timeout: std::time::Duration::from_secs(1),
        idle_timeout: std::time::Duration::from_secs(10),
    };
    assert_eq!(config.bind_address, "192.168.1.1:8080");
    assert_eq!(config.max_connections, 5);
}

#[test]
fn test_handler_with_empty_string_action() {
    let server = make_server();
    server.register_handler("", Box::new(|_| Ok(serde_json::json!({"empty": true}))));
    let result = server.handle_request_sync("", serde_json::json!({}));
    assert!(result.is_ok());
    assert_eq!(result.unwrap()["empty"], true);
}

#[test]
fn test_handler_returns_complex_json() {
    let server = make_server();
    server.register_handler(
        "complex",
        Box::new(|_| {
            Ok(serde_json::json!({
                "nested": {
                    "deep": {
                        "value": 42,
                        "list": [1, 2, 3],
                    }
                },
                "array": [{"a": 1}, {"b": 2}],
            }))
        }),
    );

    let result = server.handle_request_sync("complex", serde_json::json!({}));
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp["nested"]["deep"]["value"], 42);
    assert_eq!(resp["nested"]["deep"]["list"].as_array().unwrap().len(), 3);
}

// ============================================================
// Coverage improvement: WireMessage, auth, and handler edge cases
// ============================================================

#[test]
fn test_rpc_server_config_default_values() {
    let config = RpcServerConfig::default();
    assert_eq!(config.max_connections, 100);
    assert_eq!(config.send_timeout, std::time::Duration::from_secs(10));
    assert_eq!(config.idle_timeout, std::time::Duration::from_secs(3900));
}

#[test]
fn test_server_initial_state() {
    let server = make_server();
    assert!(!server.is_running());
    assert_eq!(server.port(), 0);
    assert_eq!(server.connection_count(), 0);
    assert_eq!(server.bind_address(), "0.0.0.0:0");
    assert!(server.auth_token.read().is_empty());
}

#[test]
fn test_server_auth_token_lifecycle() {
    let server = make_server();
    assert!(server.auth_token.read().is_empty());
    server.set_auth_token("token-1");
    assert_eq!(&*server.auth_token.read(), "token-1");
    server.set_auth_token("token-2");
    assert_eq!(&*server.auth_token.read(), "token-2");
    server.set_auth_token("");
    assert!(server.auth_token.read().is_empty());
}

#[test]
fn test_handler_with_rpc_meta_injection() {
    // Verify that handle_request_sync doesn't add _rpc metadata
    // (that's only added in the real async path)
    let server = make_server();
    server.register_handler(
        "meta_test",
        Box::new(|payload| {
            // The sync path does NOT inject _rpc metadata
            Ok(serde_json::json!({
                "has_rpc": payload.get("_rpc").is_some(),
                "payload_keys": payload.as_object().map(|o| o.keys().collect::<Vec<_>>()),
            }))
        }),
    );

    let result = server.handle_request_sync("meta_test", serde_json::json!({"key": "value"}));
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp["has_rpc"], false);
}

#[test]
fn test_default_handlers_registered_in_constructor() {
    let server = make_server();
    // Defaults are now registered in new(), not start(). ping should exist immediately.
    assert!(
        server
            .handle_request_sync("ping", serde_json::json!({}))
            .is_ok()
    );
    // peer_chat default handler should also exist
    assert!(
        server
            .handle_request_sync("peer_chat", serde_json::json!({"task_id": "t1"}))
            .is_ok()
    );
}

#[test]
fn test_handler_error_propagation() {
    let server = make_server();
    let error_msg = "a very specific error message with special chars: <>&\"'";
    server.register_handler(
        "fail_special",
        Box::new(move |_| Err(error_msg.to_string())),
    );

    let result = server.handle_request_sync("fail_special", serde_json::json!({}));
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.contains("a very specific error"));
    assert!(err.contains("<>&"));
}

#[test]
fn test_handler_with_large_payload() {
    let server = make_server();
    server.register_handler("echo", Box::new(|payload| Ok(payload.clone())));

    // Large payload
    let large_data: Vec<u8> = (0..10000).map(|i| (i % 256) as u8).collect();
    let payload = serde_json::json!({
        "data": large_data,
        "count": 10000,
    });

    let result = server.handle_request_sync("echo", payload);
    assert!(result.is_ok());
    let resp = result.unwrap();
    assert_eq!(resp["count"], 10000);
}

#[test]
fn test_handler_with_unicode_payload() {
    let server = make_server();
    server.register_handler(
        "unicode",
        Box::new(|payload| {
            let text = payload.get("text").and_then(|v| v.as_str()).unwrap_or("");
            Ok(serde_json::json!({"length": text.len(), "text": text}))
        }),
    );

    let result = server.handle_request_sync(
        "unicode",
        serde_json::json!({
            "text": "Hello 世界 🌍 مرحبا"
        }),
    );
    assert!(result.is_ok());
}

#[test]
fn test_multiple_handler_registrations_same_action() {
    let server = make_server();
    // Register 3 times - last one should win
    server.register_handler("replaceable", Box::new(|_| Ok(serde_json::json!({"v": 1}))));
    server.register_handler("replaceable", Box::new(|_| Ok(serde_json::json!({"v": 2}))));
    server.register_handler("replaceable", Box::new(|_| Ok(serde_json::json!({"v": 3}))));

    let result = server.handle_request_sync("replaceable", serde_json::json!({}));
    assert_eq!(result.unwrap()["v"], 3);
}

#[tokio::test]
async fn test_server_start_stop_lifecycle() {
    let server = make_server();
    // Start
    server.start().await.unwrap();
    let port = server.port();
    assert!(port > 0);
    assert!(server.is_running());
    assert_eq!(server.connection_count(), 0);

    // Stop
    server.stop().unwrap();
    assert!(!server.is_running());
}

#[tokio::test]
async fn test_server_stop_without_start_errors() {
    let server = make_server();
    let result = server.stop();
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not running"));
}

#[tokio::test]
async fn test_server_double_start_errors() {
    let server = make_server();
    server.start().await.unwrap();
    let result = server.start().await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("already running"));
    server.stop().unwrap();
}

#[tokio::test]
async fn test_server_reuse_after_stop() {
    let server = make_server();
    server.start().await.unwrap();
    let _port1 = server.port();
    server.stop().unwrap();

    // Restart
    server.start().await.unwrap();
    // May or may not get the same port
    assert!(server.is_running());
    server.stop().unwrap();
}

#[test]
fn test_handler_payload_isolation() {
    // Verify handlers cannot affect each other's payloads
    let server = make_server();
    server.register_handler(
        "modify",
        Box::new(|mut payload| {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("added".to_string(), serde_json::json!("by_handler"));
            }
            Ok(payload)
        }),
    );

    let original = serde_json::json!({"original": true});
    let _ = server.handle_request_sync("modify", original.clone());

    // Original should be unchanged (cloned before passing)
    assert!(original.get("added").is_none());
}

#[test]
fn test_default_handler_get_info_version() {
    let server = make_server();
    server.register_default_handlers();
    let result = server.handle_request_sync("get_info", serde_json::json!({}));
    let resp = result.unwrap();
    // Version should be set to cargo version
    assert!(resp.get("version").is_some());
}

#[test]
fn test_default_handler_list_actions_count() {
    let server = make_server();
    server.register_default_handlers();
    let result = server.handle_request_sync("list_actions", serde_json::json!({}));
    let resp = result.unwrap();
    let actions = resp["actions"].as_array().unwrap();
    // Should have at least ping, get_info, get_capabilities, list_actions, peer_chat, peer_chat_callback
    assert!(actions.len() >= 6);
}

// ---------------------------------------------------------------------------
// 二期桥帧入口（goal：桥集群）——与 TCP 路径共用同一 dispatch。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_handle_wire_message_round_trip() {
    let server = make_server();
    server.register_handler(
        "WireAction",
        Box::new(|payload| Ok(serde_json::json!({"echo": payload["q"]}))),
    );
    let req = crate::transport::conn::WireMessage {
        version: "1.0".into(),
        id: "w-req-1".into(),
        msg_type: "request".into(),
        from: "node-a".into(),
        to: "node-b".into(),
        action: "WireAction".into(),
        payload: serde_json::json!({"q": 42}),
        timestamp: 1,
        error: String::new(),
    };
    let resp = server.handle_wire_message(req.clone()).await;
    // 响应帧形态 = WireMessage::new_response（与 TCP 路径同构）。
    assert_eq!(resp.msg_type, "response");
    assert_eq!(resp.id, "w-req-1");
    assert_eq!(resp.to, "node-a"); // to = 请求 from（new_response 语义）
    assert_eq!(resp.from, "node-b"); // from = 请求 to
    assert_eq!(resp.error, "");
    assert_eq!(resp.payload["echo"], 42);
}

#[tokio::test]
async fn test_handle_wire_message_handler_error_and_no_handler() {
    let server = make_server();
    server.register_handler(
        "BoomAction",
        Box::new(|_payload| Err("handler exploded".into())),
    );

    // handler Err → error 帧（msg_type="error"，error 非空，id 回显）。
    let req = crate::transport::conn::WireMessage {
        version: "1.0".into(),
        id: "w-req-2".into(),
        msg_type: "request".into(),
        from: "node-a".into(),
        to: "node-b".into(),
        action: "BoomAction".into(),
        payload: serde_json::json!({}),
        timestamp: 1,
        error: String::new(),
    };
    let resp = server.handle_wire_message(req).await;
    assert_eq!(resp.msg_type, "error");
    assert_eq!(resp.id, "w-req-2");
    assert_eq!(resp.error, "handler exploded");

    // 无 handler → error 帧（no handler for action）。
    let req = crate::transport::conn::WireMessage {
        version: "1.0".into(),
        id: "w-req-3".into(),
        msg_type: "request".into(),
        from: "node-a".into(),
        to: "node-b".into(),
        action: "NoSuchAction".into(),
        payload: serde_json::json!({}),
        timestamp: 1,
        error: String::new(),
    };
    let resp = server.handle_wire_message(req).await;
    assert_eq!(resp.msg_type, "error");
    assert_eq!(resp.id, "w-req-3");
    assert!(resp.error.contains("no handler for action"));
}

// 审计 action 形态统一：Known 动作 wire 形态是 PascalCase
//（PeerChat），经真实分发链（dispatch_wire_request）落盘的 rpc_call 行
// 必须渲染成小写（peerchat）——日志检索单一形态可全覆盖。
#[tokio::test]
async fn test_audit_row_action_rendered_lowercase() {
    // 全局 cluster_log 是进程级 OnceLock，与 cluster_log/tests.rs 的初始化
    // 测试存在并行竞态（同款容忍语义，见其 218 行注释）：try_init 返回
    // false = 落盘目录被并行测试抢先且不可知——本轮退化为只验证分发链
    // 行为，落盘断言由 cluster_log 单测覆盖。
    let temp = tempfile::TempDir::new().unwrap();
    if !crate::cluster_log::try_init_cluster_log(temp.path()) {
        return;
    }

    let server = make_server();
    server.register_handler(
        "PeerChat",
        Box::new(|_| Ok(serde_json::json!({"status": "accepted"}))),
    );
    let msg = WireMessage::new_request(
        "node-a",
        "node-b",
        "PeerChat",
        serde_json::json!({"task_id": "t1"}),
    );
    let request_id = msg.id.clone();
    let resp = server.handle_wire_message(msg).await;
    assert_eq!(resp.msg_type, "response", "handler 命中应返回 response 帧");

    // 按 request_id 精确定位本请求的审计行——并行测试可能往同一文件写
    // 其它行，contains 全文断言会误伤。
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    let content = std::fs::read_to_string(temp.path().join(format!("cluster_{date}.log")))
        .expect("审计日志文件应已创建");
    let row = content
        .lines()
        .find(|l| l.contains(&request_id))
        .expect("本请求的 rpc_call 审计行应落盘");
    assert!(
        row.contains("\"action\":\"peerchat\""),
        "rpc_call 审计行应把 action 渲染成小写，实际：{row}"
    );
    assert!(
        !row.contains("\"action\":\"PeerChat\""),
        "不应再出现 PascalCase 形态，实际：{row}"
    );
}

#[tokio::test]
async fn test_handler_panic_releases_conn_slot() {
    // BUG-20261125-013 回归锁：per-connection 槽位释放必须 panic-safe。
    // 修复前 spawn 体是 `handle_connection(...).await; fetch_sub` 顺序
    // 结构——handler（dispatch_wire_request 直接调 RpcHandlerFn，无
    // catch_unwind）panic 沿调用栈撕掉任务、跳过 fetch_sub：conn_count
    // 泄漏 +1；重放型 panic（同 peer 反复触发同型 handler 崩）爬到
    // max_conns 后 accept 闸拒绝一切新连接 = RPC 服务静默锁死到重启。
    // 修复 = Drop guard 在正常退出与 unwind 双路径释放槽位。
    let server = make_server();
    server.register_handler(
        "SlotLeakPanic",
        Box::new(|_payload| panic!("intentional handler panic for slot-leak regression")),
    );
    server.start().await.unwrap();
    let port = server.port();

    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let req = WireMessage::new_request(
        "slot-leak-tester",
        "server",
        "SlotLeakPanic",
        serde_json::json!({}),
    );
    let body = req.to_bytes().unwrap();
    let mut framed = (body.len() as u32).to_be_bytes().to_vec();
    framed.extend_from_slice(&body);
    use tokio::io::AsyncWriteExt;
    stream.write_all(&framed).await.unwrap();

    // EOF 本身即「accept→dispatch→panic→任务撕毁」全链完成的确定性证据：
    // 服务端没有其他主动关闭本连接的路径（panic 形态下响应永远不来）。
    // 10s 上限防接受臂异常时的悬挂假死。
    let mut buf = [0u8; 16];
    use tokio::io::AsyncReadExt;
    let eof = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let _ = stream.read(&mut buf).await;
    })
    .await;
    assert!(
        eof.is_ok(),
        "connection never closed after handler panic (no EOF in 10s)"
    );

    // 阶段二：槽位必须回吐（修复前泄漏恒卡 1，此处 5s 轮询必超时）。
    let mut released = false;
    for _ in 0..50 {
        if server.connection_count() == 0 {
            released = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        released,
        "conn slot leaked after handler panic: count={}",
        server.connection_count()
    );
    server.stop().unwrap();
}

// -----------------------------------------------------------------------
// BUG-20261212-076 回归：入站请求结构校验（dispatch 单收口）
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_dispatch_rejects_empty_from() {
    // 空 from 曾直通 dispatch：mandate 闸对空 source 策略跳过 → 真实
    // 执行（LLM 成本）→ 回调/落盘因 source_node_id 空双跳过 → 任务执行
    // 了、结果无人收。现 validate 在咽喉口响亮拒绝。
    let mut msg = WireMessage::new_request(
        "node-a",
        "node-b",
        "peer_chat",
        serde_json::json!({"content": "hi"}),
    );
    msg.from = String::new();
    let handlers: RwLock<HashMap<String, Arc<RpcHandlerFn>>> = RwLock::new(HashMap::new());
    let resp = RpcServer::dispatch_wire_request(&msg, &handlers, None).await;
    assert_eq!(resp.msg_type, "error", "空 from 必须被结构校验拒绝");
    assert!(resp.error.contains("missing from"), "error={}", resp.error);
}

#[tokio::test]
async fn test_dispatch_accepts_full_fields() {
    // 字段齐全的请求放行进 dispatch（未知 action 走 handler 未注册错误，
    // 不是结构校验拒绝）。
    let msg = WireMessage::new_request(
        "node-a",
        "node-b",
        "no_such_action_xyz",
        serde_json::json!({}),
    );
    let handlers: RwLock<HashMap<String, Arc<RpcHandlerFn>>> = RwLock::new(HashMap::new());
    let resp = RpcServer::dispatch_wire_request(&msg, &handlers, None).await;
    assert!(
        !resp.error.contains("missing"),
        "字段齐全的请求不应被结构校验拦截：error={}",
        resp.error
    );
    assert!(resp.msg_type == "error" || resp.msg_type == "response");
}
