// 刻意设计：本文件测试用进程级串行锁（GLOBAL_STATE_LOCK 等 env/资源互斥锁）
// 保护环境操作，guard 必须跨 async 测试体的 await 持有；#[tokio::test] 每个
// 测试独立 current_thread runtime，持锁方在自己线程上恢复运行，不会死锁。
// 测试域统一豁免（逐处 allow ~200 个不现实）。
#![allow(clippy::await_holding_lock)]

use super::*;
use std::sync::Mutex;

/// Mock web server for testing.
struct MockWebServer {
    sent: Mutex<Vec<(String, String, String)>>,
    /// Model arg passed to each send_to_session call (badge pipeline).
    sent_models: Mutex<Vec<Option<String>>>,
    /// 集群续行归属：source_node 转发链断言用。
    sent_nodes: Mutex<Vec<Option<String>>>,
    history: Mutex<Vec<(String, String)>>,
    broadcasts: Mutex<Vec<String>>,
}

impl MockWebServer {
    fn new() -> Self {
        Self {
            sent: Mutex::new(Vec::new()),
            sent_models: Mutex::new(Vec::new()),
            sent_nodes: Mutex::new(Vec::new()),
            history: Mutex::new(Vec::new()),
            broadcasts: Mutex::new(Vec::new()),
        }
    }

    fn broadcast_count(&self) -> usize {
        self.broadcasts.lock().unwrap().len()
    }
}

impl WebServerOps for MockWebServer {
    fn send_to_session(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        model: Option<&str>,
        _session_key: Option<&str>,
        source_node: Option<&str>,
        _: Option<&str>,
        _: Option<bool>,
    ) -> std::result::Result<(), String> {
        self.sent.lock().unwrap().push((
            session_id.to_string(),
            role.to_string(),
            content.to_string(),
        ));
        self.sent_models
            .lock()
            .unwrap()
            .push(model.map(|s| s.to_string()));
        self.sent_nodes
            .lock()
            .unwrap()
            .push(source_node.map(|s| s.to_string()));
        Ok(())
    }

    fn send_history_to_session(
        &self,
        session_id: &str,
        content: &str,
    ) -> std::result::Result<(), String> {
        self.history
            .lock()
            .unwrap()
            .push((session_id.to_string(), content.to_string()));
        Ok(())
    }

    fn broadcast(&self, content: &str) -> std::result::Result<(), String> {
        self.broadcasts.lock().unwrap().push(content.to_string());
        Ok(())
    }

    fn active_session_ids(&self) -> Vec<String> {
        vec!["s1".to_string(), "s2".to_string()]
    }

    fn start_server(&self) -> std::result::Result<(), String> {
        Ok(())
    }
    fn stop_server(&self) {}
}

#[test]
fn test_config_default() {
    let cfg = WebChannelConfig::default();
    assert_eq!(cfg.host, "127.0.0.1");
    assert_eq!(cfg.port, 8080);
    assert_eq!(cfg.ws_path, "/ws");
}

#[test]
fn test_is_running_default() {
    let ch = WebChannel::with_defaults();
    assert!(!ch.is_running());
}

#[tokio::test]
async fn test_send_not_running() {
    let ch = WebChannel::with_defaults();
    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:test-session".to_string(),
        content: "Hello".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_send_invalid_chat_id() {
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(Arc::new(MockWebServer::new()));

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "invalid-format".to_string(),
        content: "Hello".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_send_to_session() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:session-123".to_string(),
        content: "Hello world".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_ok());

    let sent = mock.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "session-123");
    assert_eq!(sent[0].1, "assistant");
    assert_eq!(sent[0].2, "Hello world");
}

/// The badge pipeline: WebChannel::send must forward `OutboundMessage.meta.model`
/// to WebServerOps::send_to_session, so the WS `receive` frame carries the model.
#[tokio::test]
async fn test_send_to_session_forwards_model_badge() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:session-badge".to_string(),
        content: "badged reply".to_string(),
        message_type: String::new(),
        meta: nemesis_types::channel::OutboundMeta {
            model: Some("deepseek/deepseek-v4-flash".to_string()),
            session_key: None,
            source_node: Some("node-b".to_string()),
            task_id: None,
            sync_via: None,
            note_kind: None,
            receipt: false,
            occupies: None,
        },
    };
    let result = ch.send(msg).await;
    assert!(result.is_ok());

    let models = mock.sent_models.lock().unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(
        models[0].as_deref(),
        Some("deepseek/deepseek-v4-flash"),
        "WebChannel::send must forward meta.model to send_to_session"
    );
    // 集群续行归属：source_node 同链路转发。
    let nodes = mock.sent_nodes.lock().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(
        nodes[0].as_deref(),
        Some("node-b"),
        "WebChannel::send must forward meta.source_node to send_to_session"
    );

    // And a badge-less message forwards None (no panic, no badge).
    drop(nodes);
    drop(models);
    let msg2 = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:session-badge".to_string(),
        content: "no badge".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    ch.send(msg2).await.unwrap();
    let models = mock.sent_models.lock().unwrap();
    assert_eq!(models.len(), 2);
    assert!(models[1].is_none(), "missing meta.model forwards None");
}

#[tokio::test]
async fn test_broadcast() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:broadcast".to_string(),
        content: "Broadcast message".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_ok());

    let broadcasts = mock.broadcasts.lock().unwrap();
    assert_eq!(broadcasts.len(), 1);
    assert_eq!(broadcasts[0], "Broadcast message");
}

#[tokio::test]
async fn test_send_history() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:session-456".to_string(),
        content: "[{\"role\":\"user\",\"content\":\"hi\"}]".to_string(),
        message_type: "history".to_string(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_ok());

    let history = mock.history.lock().unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].0, "session-456");
}

#[tokio::test]
async fn test_start_stop_lifecycle() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.set_server(mock);

    assert!(!ch.is_running());
    ch.start().await.unwrap();
    assert!(ch.is_running());
    ch.stop().await.unwrap();
    assert!(!ch.is_running());
}

#[test]
fn test_config_custom() {
    let cfg = WebChannelConfig {
        host: "0.0.0.0".to_string(),
        port: 9090,
        ws_path: "/custom-ws".to_string(),
        auth_token: "secret-token".to_string(),
    };
    assert_eq!(cfg.host, "0.0.0.0");
    assert_eq!(cfg.port, 9090);
    assert_eq!(cfg.ws_path, "/custom-ws");
    assert_eq!(cfg.auth_token, "secret-token");
}

#[test]
fn test_listen_addr() {
    let cfg = WebChannelConfig {
        host: "192.168.1.1".to_string(),
        port: 3000,
        ..Default::default()
    };
    let ch = WebChannel::new(cfg);
    assert_eq!(ch.listen_addr(), "192.168.1.1:3000");
}

#[tokio::test]
async fn test_send_no_server_configured() {
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    // No server set - should drop message silently
    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:session-123".to_string(),
        content: "Hello".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_ok()); // drops silently
}

#[tokio::test]
async fn test_send_after_stop() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.set_server(mock);
    ch.start().await.unwrap();
    ch.stop().await.unwrap();

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:session-123".to_string(),
        content: "Hello".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_broadcast_to_all() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.set_server(mock.clone());
    ch.broadcast_to_all("test broadcast").unwrap();
    let broadcasts = mock.broadcasts.lock().unwrap();
    assert_eq!(broadcasts.len(), 1);
    assert_eq!(broadcasts[0], "test broadcast");
}

#[tokio::test]
async fn test_send_multiple_messages() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    for i in 0..5 {
        let msg = OutboundMessage {
            channel: "web".to_string(),
            chat_id: format!("web:session-{}", i),
            content: format!("Message {}", i),
            message_type: String::new(),
            meta: Default::default(),
        };
        ch.send(msg).await.unwrap();
    }

    let sent = mock.sent.lock().unwrap();
    assert_eq!(sent.len(), 5);
}

#[test]
fn test_default_impl() {
    let ch = WebChannel::default();
    assert_eq!(ch.name(), "web");
    assert!(!ch.is_running());
}

#[test]
fn test_get_server_none_when_not_set() {
    let ch = WebChannel::with_defaults();
    assert!(ch.get_server().is_none());
}

#[test]
fn test_get_server_returns_set_server() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.set_server(mock.clone());
    let server = ch.get_server();
    assert!(server.is_some());
}

#[test]
fn test_set_workspace_delegates_to_server() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.set_server(mock.clone());
    ch.set_workspace("/test/workspace");
    // MockWebServer has default no-op implementations, just verify no panic
}

#[test]
fn test_set_model_name_delegates_to_server() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.set_server(mock.clone());
    ch.set_model_name("gpt-4");
    // MockWebServer has default no-op implementations, just verify no panic
}

#[test]
fn test_set_workspace_no_panic_without_server() {
    let ch = WebChannel::with_defaults();
    // Should not panic when no server is set
    ch.set_workspace("/test/workspace");
}

#[test]
fn test_set_model_name_no_panic_without_server() {
    let ch = WebChannel::with_defaults();
    ch.set_model_name("test-model");
}

#[tokio::test]
async fn test_send_with_empty_content() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:session-123".to_string(),
        content: String::new(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = ch.send(msg).await;
    assert!(result.is_ok());
    let sent = mock.sent.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].2, "");
}

// ---- Additional comprehensive web channel tests ----

// === Failing mock server ===

struct FailingMockServer;

impl WebServerOps for FailingMockServer {
    fn send_to_session(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<bool>,
    ) -> std::result::Result<(), String> {
        Err("send failed".to_string())
    }
    fn send_history_to_session(&self, _: &str, _: &str) -> std::result::Result<(), String> {
        Err("history failed".to_string())
    }
    fn broadcast(&self, _: &str) -> std::result::Result<(), String> {
        Err("broadcast failed".to_string())
    }
    fn active_session_ids(&self) -> Vec<String> {
        vec![]
    }
    fn start_server(&self) -> std::result::Result<(), String> {
        Ok(())
    }
    fn stop_server(&self) {}
}

// === Configuration edge cases ===

#[test]
fn test_config_zero_port() {
    let cfg = WebChannelConfig {
        port: 0,
        ..Default::default()
    };
    let ch = WebChannel::new(cfg);
    assert_eq!(ch.listen_addr(), "127.0.0.1:0");
}

#[test]
fn test_config_custom_host() {
    let cfg = WebChannelConfig {
        host: "0.0.0.0".to_string(),
        ..Default::default()
    };
    let ch = WebChannel::new(cfg);
    assert_eq!(ch.listen_addr(), "0.0.0.0:8080");
}

#[test]
fn test_config_long_auth_token() {
    let token = "x".repeat(1000);
    let cfg = WebChannelConfig {
        auth_token: token.clone(),
        ..Default::default()
    };
    assert_eq!(cfg.auth_token, token);
}

// （test_config_session_timeout 已删——BUG-20261116-035：session_timeout
// 不再经 WebChannelConfig 携带，语义测试在 nemesis-web session/tests.rs
// （timeout_from_config_secs 三态 + 不逐出端到端）。）

// === Session ID extraction ===

#[tokio::test]
async fn test_send_extracts_short_session_id() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:s".to_string(),
        content: "test".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    ch.send(msg).await.unwrap();
    let sent = mock.sent.lock().unwrap();
    assert_eq!(sent[0].0, "s");
}

#[tokio::test]
async fn test_send_extracts_uuid_session_id() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:550e8400-e29b-41d4-a716-446655440000".to_string(),
        content: "test".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    ch.send(msg).await.unwrap();
    let sent = mock.sent.lock().unwrap();
    assert_eq!(sent[0].0, "550e8400-e29b-41d4-a716-446655440000");
}

// === Error handling ===

#[tokio::test]
async fn test_send_to_failing_server() {
    let mock = Arc::new(FailingMockServer);
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock);

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:session-1".to_string(),
        content: "test".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    assert!(ch.send(msg).await.is_err());
}

#[tokio::test]
async fn test_broadcast_failing_server() {
    let mock = Arc::new(FailingMockServer);
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock);

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:broadcast".to_string(),
        content: "test".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    assert!(ch.send(msg).await.is_err());
}

#[tokio::test]
async fn test_history_to_failing_server() {
    let mock = Arc::new(FailingMockServer);
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock);

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:session-1".to_string(),
        content: "history data".to_string(),
        message_type: "history".to_string(),
        meta: Default::default(),
    };
    assert!(ch.send(msg).await.is_err());
}

// === Broadcast edge cases ===

#[tokio::test]
async fn test_broadcast_no_server() {
    let ch = WebChannel::with_defaults();
    // No server set
    let result = ch.broadcast_to_all("test");
    assert!(result.is_ok()); // silently drops
}

// === Lifecycle edge cases ===

#[tokio::test]
async fn test_start_no_server() {
    let ch = WebChannel::with_defaults();
    // No server - start should still succeed
    ch.start().await.unwrap();
    assert!(ch.is_running());
    ch.stop().await.unwrap();
}

// === Stats ===

#[tokio::test]
async fn test_send_increments_sent_counter() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    for i in 0..5 {
        let msg = OutboundMessage {
            channel: "web".to_string(),
            chat_id: format!("web:s{}", i),
            content: format!("msg {}", i),
            message_type: String::new(),
            meta: Default::default(),
        };
        ch.send(msg).await.unwrap();
    }

    assert_eq!(ch.base.messages_sent(), 5);
}

#[tokio::test]
async fn test_send_not_running_no_counter() {
    let ch = WebChannel::with_defaults();
    // Not running - send fails
    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:s1".to_string(),
        content: "test".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    assert!(ch.send(msg).await.is_err());
    assert_eq!(ch.base.messages_sent(), 0);
}

// --- Additional web channel tests ---

#[test]
fn test_web_channel_config_default() {
    let config = WebChannelConfig::default();
    assert_eq!(config.host, "127.0.0.1");
    assert_eq!(config.port, 8080);
    assert_eq!(config.ws_path, "/ws");
    assert!(config.auth_token.is_empty());
}

#[test]
fn test_web_channel_name() {
    let ch = WebChannel::with_defaults();
    assert_eq!(ch.name(), "web");
}

#[test]
fn test_web_channel_default_not_running() {
    let ch = WebChannel::with_defaults();
    assert!(!ch.is_running());
}

#[tokio::test]
async fn test_set_workspace() {
    let ch = WebChannel::with_defaults();
    ch.set_workspace("/some/path");
    // Should not panic
}

#[tokio::test]
async fn test_set_model_name() {
    let ch = WebChannel::with_defaults();
    ch.set_model_name("gpt-4");
    // Should not panic
}

#[test]
fn test_web_channel_config_custom() {
    let config = WebChannelConfig {
        host: "0.0.0.0".into(),
        port: 9090,
        ws_path: "/custom".into(),
        auth_token: "secret".into(),
    };
    assert_eq!(config.host, "0.0.0.0");
    assert_eq!(config.port, 9090);
    assert_eq!(config.ws_path, "/custom");
    assert_eq!(config.auth_token, "secret");
}

#[tokio::test]
async fn test_broadcast_with_mock_server() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.set_server(mock.clone());
    ch.running.store(true, Ordering::SeqCst);

    let result = ch.broadcast_to_all("test broadcast");
    assert!(result.is_ok());
    assert_eq!(mock.broadcast_count(), 1);
}

#[tokio::test]
async fn test_send_to_unknown_session_type() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.set_server(mock.clone());
    // 确定性重钉（BUG-20270102-008）：send 闸经固有 is_running
    // （web.rs:232，固有方法优先于 trait 方法）读 WebChannel 自身
    // running 字段——此旗标即正确闸旗标；无 web: 前缀的 chat_id 在
    // 格式臂（web.rs send）确定性 Err(invalid chat ID format)，
    // 旧 `is_ok() || is_err()` 恒真断言罩着该确定性 Err 零验证。
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "unknown-format".to_string(),
        content: "test".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    // 无 web: 前缀 → 确定性 Err(invalid chat ID format)（web.rs send
    // 格式臂，server 分发之前），消息绝不可达 mock。
    let result = ch.send(msg).await;
    assert!(
        result.is_err(),
        "无 web: 前缀 chat_id 必须确定性拒绝: {result:?}"
    );
    assert!(
        result
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("invalid chat ID format"),
        "{}",
        result.as_ref().unwrap_err()
    );
    assert_eq!(mock.broadcast_count(), 0, "拒绝必须发生在 server 分发之前");
}

// ---- New tests for coverage improvement ----

// === Failing server that fails to start ===

struct FailStartServer;

impl WebServerOps for FailStartServer {
    fn send_to_session(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<bool>,
    ) -> std::result::Result<(), String> {
        Ok(())
    }
    fn send_history_to_session(&self, _: &str, _: &str) -> std::result::Result<(), String> {
        Ok(())
    }
    fn broadcast(&self, _: &str) -> std::result::Result<(), String> {
        Ok(())
    }
    fn active_session_ids(&self) -> Vec<String> {
        vec![]
    }
    fn start_server(&self) -> std::result::Result<(), String> {
        Err("server start failed".to_string())
    }
    fn stop_server(&self) {}
}

#[tokio::test]
async fn test_start_with_failing_server() {
    let mock = Arc::new(FailStartServer);
    let ch = WebChannel::with_defaults();
    ch.set_server(mock);

    let result = ch.start().await;
    assert!(result.is_err());
    assert!(!ch.is_running());
}

// === Stop without server ===

#[tokio::test]
async fn test_stop_without_server() {
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);

    ch.stop().await.unwrap();
    assert!(!ch.is_running());
}

// === Start then restart lifecycle ===

#[tokio::test]
async fn test_start_restart_lifecycle() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.set_server(mock);

    // First start
    ch.start().await.unwrap();
    assert!(ch.is_running());

    // Stop
    ch.stop().await.unwrap();
    assert!(!ch.is_running());

    // Restart
    ch.start().await.unwrap();
    assert!(ch.is_running());

    ch.stop().await.unwrap();
}

// === Send tracks sent counter ===

#[tokio::test]
async fn test_send_tracks_sent_counter_via_broadcast() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    // Broadcast message
    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:broadcast".to_string(),
        content: "broadcast".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    ch.send(msg).await.unwrap();
    assert_eq!(ch.base.messages_sent(), 1);
}

// === Multiple broadcasts ===

#[tokio::test]
async fn test_multiple_broadcasts() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    for i in 0..5 {
        let msg = OutboundMessage {
            channel: "web".to_string(),
            chat_id: "web:broadcast".to_string(),
            content: format!("broadcast {}", i),
            message_type: String::new(),
            meta: Default::default(),
        };
        ch.send(msg).await.unwrap();
    }

    let broadcasts = mock.broadcasts.lock().unwrap();
    assert_eq!(broadcasts.len(), 5);
    assert_eq!(ch.base.messages_sent(), 5);
}

// === Send to session with special content ===

#[tokio::test]
async fn test_send_to_session_unicode_content() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:session-unicode".to_string(),
        content: "你好世界 🌍 مرحبا".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    ch.send(msg).await.unwrap();

    let sent = mock.sent.lock().unwrap();
    assert_eq!(sent[0].2, "你好世界 🌍 مرحبا");
}

// === Send history to session ===

#[tokio::test]
async fn test_send_history_with_long_content() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    let long_history = "x".repeat(10_000);
    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:session-history".to_string(),
        content: long_history.clone(),
        message_type: "history".to_string(),
        meta: Default::default(),
    };
    ch.send(msg).await.unwrap();

    let history = mock.history.lock().unwrap();
    assert_eq!(history[0].0, "session-history");
    assert_eq!(history[0].1.len(), 10_000);
}

// === WebChannelConfig clone ===

#[test]
fn test_web_channel_config_clone_equality() {
    let cfg = WebChannelConfig {
        host: "0.0.0.0".to_string(),
        port: 9090,
        ws_path: "/ws".to_string(),
        auth_token: "secret".to_string(),
    };
    let cloned = cfg.clone();
    assert_eq!(cloned.host, cfg.host);
    assert_eq!(cloned.port, cfg.port);
    assert_eq!(cloned.ws_path, cfg.ws_path);
    assert_eq!(cloned.auth_token, cfg.auth_token);
}

// === Multiple set_server calls ===

#[test]
fn test_set_server_replaces() {
    let mock1 = Arc::new(MockWebServer::new());
    let mock2 = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();

    ch.set_server(mock1);
    ch.set_server(mock2);

    // Should have the second server
    assert!(ch.get_server().is_some());
}

// === Send to session with web: prefix but empty session ===

#[tokio::test]
async fn test_send_to_empty_session_id() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:".to_string(),
        content: "test".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    ch.send(msg).await.unwrap();

    let sent = mock.sent.lock().unwrap();
    assert_eq!(sent[0].0, ""); // empty session ID
}

// === Channel name via trait ===

#[tokio::test]
async fn test_channel_name_via_trait() {
    use crate::base::Channel;
    let ch = WebChannel::with_defaults();
    assert_eq!(ch.name(), "web");
}

// === Broadcast to all with failing server ===

#[tokio::test]
async fn test_broadcast_to_all_failing_server() {
    let mock = Arc::new(FailingMockServer);
    let ch = WebChannel::with_defaults();
    ch.set_server(mock);

    let result = ch.broadcast_to_all("test");
    assert!(result.is_err());
}

// === Send to multiple different sessions ===

#[tokio::test]
async fn test_send_to_multiple_sessions() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    for i in 0..3 {
        let msg = OutboundMessage {
            channel: "web".to_string(),
            chat_id: format!("web:session-{}", i),
            content: format!("msg {}", i),
            message_type: String::new(),
            meta: Default::default(),
        };
        ch.send(msg).await.unwrap();
    }

    let sent = mock.sent.lock().unwrap();
    assert_eq!(sent.len(), 3);
    assert_eq!(sent[0].0, "session-0");
    assert_eq!(sent[1].0, "session-1");
    assert_eq!(sent[2].0, "session-2");
}

// === Send mixed broadcast and session messages ===

#[tokio::test]
async fn test_send_mixed_types() {
    let mock = Arc::new(MockWebServer::new());
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(mock.clone());

    // Session message
    ch.send(OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:s1".to_string(),
        content: "session msg".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    })
    .await
    .unwrap();

    // Broadcast
    ch.send(OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:broadcast".to_string(),
        content: "broadcast msg".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    })
    .await
    .unwrap();

    // History
    ch.send(OutboundMessage {
        channel: "web".to_string(),
        chat_id: "web:s2".to_string(),
        content: "history data".to_string(),
        message_type: "history".to_string(),
        meta: Default::default(),
    })
    .await
    .unwrap();

    assert_eq!(mock.sent.lock().unwrap().len(), 1);
    assert_eq!(mock.broadcasts.lock().unwrap().len(), 1);
    assert_eq!(mock.history.lock().unwrap().len(), 1);
    assert_eq!(ch.base.messages_sent(), 3);
}

#[test]
fn test_extract_session_id_from_chat_id() {
    // Chat ID format is "web:{session_id}"
    let chat_id = "web:session-abc-123";
    let parts: Vec<&str> = chat_id.splitn(2, ':').collect();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0], "web");
    assert_eq!(parts[1], "session-abc-123");
}

#[test]
fn test_extract_session_id_no_prefix() {
    let chat_id = "session-without-prefix";
    let parts: Vec<&str> = chat_id.splitn(2, ':').collect();
    assert_eq!(parts.len(), 1);
}

#[test]
fn test_web_channel_config_clone() {
    let config = WebChannelConfig::default();
    let cloned = config.clone();
    assert_eq!(cloned.host, config.host);
    assert_eq!(cloned.port, config.port);
    assert_eq!(cloned.ws_path, config.ws_path);
}

#[test]
fn test_web_channel_config_debug() {
    let config = WebChannelConfig::default();
    let debug_str = format!("{:?}", config);
    assert!(debug_str.contains("127.0.0.1"));
    assert!(debug_str.contains("8080"));
}

// ===========================================================================
// coverage: Channel trait is_running impl (shadowed on
// direct calls by the inherent is_running)
// ===========================================================================

/// Direct calls resolve to the inherent `is_running`; the trait impl is only
/// reachable through `Arc<dyn Channel>` dispatch.
#[test]
fn s2_web_channel_trait_is_running_via_dyn_dispatch() {
    let ch = WebChannel::new(WebChannelConfig::default());
    let dyn_ch: Arc<dyn Channel> = Arc::new(ch);
    assert!(!dyn_ch.is_running());
}

// === （死会话软失败）===

/// 目标会话不存在的 mock——错误串与真实 session map 一致。
struct DeadSessionMockServer;

impl WebServerOps for DeadSessionMockServer {
    fn send_to_session(
        &self,
        session_id: &str,
        _: &str,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<bool>,
    ) -> std::result::Result<(), String> {
        Err(format!(
            "failed to broadcast: session not found or no send queue: {session_id}"
        ))
    }
    fn send_history_to_session(&self, _: &str, _: &str) -> std::result::Result<(), String> {
        Err("history failed".to_string())
    }
    fn broadcast(&self, _: &str) -> std::result::Result<(), String> {
        Err("broadcast failed".to_string())
    }
    fn active_session_ids(&self) -> Vec<String> {
        vec![]
    }
    fn start_server(&self) -> std::result::Result<(), String> {
        Ok(())
    }
    fn stop_server(&self) {}
}

fn outbound_to(session: &str) -> OutboundMessage {
    OutboundMessage {
        channel: "web".to_string(),
        chat_id: format!("web:{session}"),
        content: "test".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    }
}

#[tokio::test]
async fn test_dead_target_session_soft_fails_ok() {
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(Arc::new(DeadSessionMockServer));

    // 死目标：Ok（软失败），不进 manager 错误路径。
    ch.send(outbound_to("dead-tab")).await.unwrap();
    // 同目标重复投递（逐轮场景）：仍 Ok，WARN 已去重为 debug。
    ch.send(outbound_to("dead-tab")).await.unwrap();
    ch.send(outbound_to("dead-tab")).await.unwrap();
    // 去重集合记账（EventDedup 有界 FIFO，BUG-20261209-010）。
    assert!(ch.dead_targets.contains("dead-tab"));
}

#[tokio::test]
async fn test_real_send_error_still_propagates() {
    let ch = WebChannel::with_defaults();
    ch.running.store(true, Ordering::SeqCst);
    ch.base.set_enabled(true);
    ch.set_server(Arc::new(FailingMockServer));

    // 非「会话不存在」类错误照旧 Err（不吞真故障）。
    let err = ch.send(outbound_to("session-1")).await.unwrap_err();
    assert!(err.to_string().contains("send failed"));
    assert!(!ch.dead_targets.contains("session-1"));
}

#[tokio::test]
async fn test_dead_targets_set_is_bounded_fifo() {
    // BUG-20261209-010：dead_targets 换 base::EventDedup（cap 1024 有界
    // FIFO）——旧 HashSet insert-only 形态在长跑网关上逐 reconnect 无界
    // 积累。回归：超 cap 后最老条目被淘汰（unbounded HashSet 形态下
    // contains 恒真、note 恒 false，两断言必红）；窗口内新条目保留。
    let ch = WebChannel::with_defaults();
    let cap = 1024usize;
    assert!(!ch.dead_targets.contains("stale-00000"));
    assert!(ch.note_dead_target("stale-00000", "web:stale-00000"));
    assert!(!ch.note_dead_target("stale-00000", "web:stale-00000"));

    for i in 0..cap + 8 {
        ch.note_dead_target(&format!("stale-{i:05}"), &format!("web:stale-{i:05}"));
    }

    // 最老条目已被 FIFO 淘汰：contains 翻假、再 note 回到 first=true。
    assert!(!ch.dead_targets.contains("stale-00000"));
    assert!(ch.note_dead_target("stale-00000", "web:stale-00000"));
    // 窗口内最新条目仍在。
    let newest = format!("stale-{:05}", cap + 7);
    assert!(ch.dead_targets.contains(&newest));
}
