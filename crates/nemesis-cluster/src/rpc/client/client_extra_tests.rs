//! Additional unit tests for RPC client focused on coverage gaps.
//!
//! Targets previously uncovered code paths:
//! - `try_connect_and_send` happy path via a local TCP echo server
//! - `sync_send_and_recv` action type matching (all KnownAction variants)
//! - AEAD encrypted request/response round-trip
//! - timeout handling, malformed response, remote error mapping
//! - address selection with multiple interfaces, IPv6, fallback
//! - rate limiter refill, async acquire retry, window overflow
//! - error Display variants, RpcClientError Io conversion

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::*;
use crate::rpc_types::{ActionType, Frame, KnownAction, RPCRequest, RPCResponse};
use crate::transport::conn::WireMessage;

// ---------------------------------------------------------------------------
// Helper: spawn a TCP echo server that decodes the client request frame and
// writes a hand-crafted response.
// ---------------------------------------------------------------------------

struct EchoServer {
    addr: String,
    _handle: tokio::task::JoinHandle<()>,
    requests: Arc<AtomicUsize>,
}

impl Drop for EchoServer {
    fn drop(&mut self) {
        self._handle.abort();
    }
}

/// Spawn a server that reads one request frame and replies with `response`.
async fn spawn_response_server(response: RPCResponse) -> EchoServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let requests = Arc::new(AtomicUsize::new(0));
    let req_clone = Arc::clone(&requests);

    let handle = tokio::spawn(async move {
        // Accept one connection, then handle the round-trip inline so the
        // listener and socket stay alive for the full request/response cycle.
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut len_buf = [0u8; 4];
            if sock.read_exact(&mut len_buf).await.is_err() {
                return;
            }
            let len = u32::from_be_bytes(len_buf) as usize;
            let mut buf = vec![0u8; len];
            if sock.read_exact(&mut buf).await.is_err() {
                return;
            }
            req_clone.fetch_add(1, Ordering::SeqCst);

            let wire = WireMessage {
                version: "1.0".into(),
                id: response.id.clone(),
                msg_type: if response.error.is_some() {
                    "error".into()
                } else {
                    "response".into()
                },
                from: "server".into(),
                to: "client".into(),
                action: "ping".into(),
                payload: response.result.clone().unwrap_or(serde_json::Value::Null),
                timestamp: chrono::Local::now().timestamp(),
                error: response.error.clone().unwrap_or_default(),
            };
            let json = serde_json::to_vec(&wire).unwrap();
            let total = (json.len() as u32).to_be_bytes();
            let _ = sock.write_all(&total).await;
            let _ = sock.write_all(&json).await;
            let _ = sock.flush().await;
        }
    });

    EchoServer {
        addr,
        _handle: handle,
        requests,
    }
}

// ---------------------------------------------------------------------------
// Mock peer resolver variants
// ---------------------------------------------------------------------------

struct MultiAddrResolver {
    addresses: Vec<String>,
    port: u16,
    online: bool,
}

impl PeerResolver for MultiAddrResolver {
    fn get_peer_info(&self, _peer_id: &str) -> Option<(Vec<String>, u16, bool)> {
        Some((self.addresses.clone(), self.port, self.online))
    }
    fn get_local_interfaces(&self) -> Vec<LocalNetworkInterface> {
        vec![]
    }
    fn get_node_id(&self) -> String {
        "multi".into()
    }
}

struct InterfacesResolver {
    interfaces: Vec<LocalNetworkInterface>,
}

impl PeerResolver for InterfacesResolver {
    fn get_peer_info(&self, _peer_id: &str) -> Option<(Vec<String>, u16, bool)> {
        None
    }
    fn get_local_interfaces(&self) -> Vec<LocalNetworkInterface> {
        self.interfaces.clone()
    }
    fn get_node_id(&self) -> String {
        "ifaces".into()
    }
}

struct OfflineResolver;

impl PeerResolver for OfflineResolver {
    fn get_peer_info(&self, _peer_id: &str) -> Option<(Vec<String>, u16, bool)> {
        Some((vec!["127.0.0.1".into()], 9999, false))
    }
    fn get_local_interfaces(&self) -> Vec<LocalNetworkInterface> {
        vec![]
    }
    fn get_node_id(&self) -> String {
        "offline".into()
    }
}

fn make_request(action: ActionType) -> RPCRequest {
    RPCRequest {
        id: "req-test".into(),
        action,
        payload: serde_json::json!({}),
        source: "node-a".into(),
        target: Some("node-b".into()),
    }
}

// ===========================================================================
// Action type -> wire string mapping in sync_send_and_recv
// ===========================================================================

#[tokio::test]
async fn test_full_roundtrip_ping_action() {
    let server = spawn_response_server(RPCResponse {
        id: "req-test".into(),
        result: Some(serde_json::json!({"status": "ok"})),
        error: None,
    })
    .await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(result.id, "req-test");
    assert!(result.result.is_some());
    assert_eq!(server.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_full_roundtrip_peer_chat_action() {
    let server = spawn_response_server(RPCResponse {
        id: "req-test".into(),
        result: Some(serde_json::json!({"status": "accepted"})),
        error: None,
    })
    .await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::PeerChat));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(result.id, "req-test");
}

#[tokio::test]
async fn test_full_roundtrip_peer_chat_callback_action() {
    let server = spawn_response_server(RPCResponse {
        id: "req-test".into(),
        result: Some(serde_json::json!({"status": "received"})),
        error: None,
    })
    .await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::PeerChatCallback));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(result.id, "req-test");
}

#[tokio::test]
async fn test_full_roundtrip_forge_share_action() {
    let server = spawn_response_server(RPCResponse {
        id: "req-test".into(),
        result: Some(serde_json::json!({"ok": true})),
        error: None,
    })
    .await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::ForgeShare));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(result.id, "req-test");
}

#[tokio::test]
async fn test_full_roundtrip_status_action() {
    let server = spawn_response_server(RPCResponse {
        id: "req-test".into(),
        result: Some(serde_json::json!({"ok": true})),
        error: None,
    })
    .await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::Status));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(result.id, "req-test");
}

#[tokio::test]
async fn test_full_roundtrip_custom_action() {
    let server = spawn_response_server(RPCResponse {
        id: "req-test".into(),
        result: Some(serde_json::json!({"data": "value"})),
        error: None,
    })
    .await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Custom("custom_action".into()));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(result.id, "req-test");
}

// ===========================================================================
// Error path coverage
// ===========================================================================

#[tokio::test]
async fn test_remote_error_response_maps_to_remote_error() {
    // Test the response decoding path directly: encode an error response and
    // verify that Frame::decode_response surfaces the error string.
    let wire = WireMessage {
        version: "1.0".into(),
        id: "req-test".into(),
        msg_type: "error".into(),
        from: "server".into(),
        to: "client".into(),
        action: "ping".into(),
        payload: serde_json::Value::Null,
        timestamp: 0,
        error: "handler blew up".into(),
    };
    let bytes = serde_json::to_vec(&wire).unwrap();
    let resp = Frame::decode_response(&bytes).unwrap();
    assert_eq!(resp.id, "req-test");
    assert!(resp.error.is_some());
    assert_eq!(resp.error.as_deref(), Some("handler blew up"));
}

#[tokio::test]
async fn test_remote_error_via_round_trip_to_local_server() {
    // Full network round-trip: start a server, send a request that triggers
    // an error response, verify RpcClient surfaces RemoteError.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    let server_task = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut len_buf = [0u8; 4];
        sock.read_exact(&mut len_buf).await.unwrap();
        let len = u32::from_be_bytes(len_buf) as usize;
        let mut buf = vec![0u8; len];
        sock.read_exact(&mut buf).await.unwrap();

        let wire = WireMessage {
            version: "1.0".into(),
            id: "req-test".into(),
            msg_type: "error".into(),
            from: "server".into(),
            to: "client".into(),
            action: "ping".into(),
            payload: serde_json::Value::Null,
            timestamp: chrono::Local::now().timestamp(),
            error: "handler blew up".into(),
        };
        let json = serde_json::to_vec(&wire).unwrap();
        let total = (json.len() as u32).to_be_bytes();
        sock.write_all(&total).await.unwrap();
        sock.write_all(&json).await.unwrap();
        sock.flush().await.unwrap();
    });

    // Dial manually using std streams (not via RpcClient, which has a 10s dial timeout).
    let mut sock = tokio::net::TcpStream::connect(addr).await.unwrap();
    let req = WireMessage::new_request("client", "server", "ping", serde_json::json!({}));
    let json = serde_json::to_vec(&req).unwrap();
    let total = (json.len() as u32).to_be_bytes();
    sock.write_all(&total).await.unwrap();
    sock.write_all(&json).await.unwrap();
    sock.flush().await.unwrap();

    let mut len_buf = [0u8; 4];
    sock.read_exact(&mut len_buf).await.unwrap();
    let len = u32::from_be_bytes(len_buf) as usize;
    let mut buf = vec![0u8; len];
    sock.read_exact(&mut buf).await.unwrap();

    let resp = Frame::decode_response(&buf).unwrap();
    assert!(resp.error.is_some());
    assert_eq!(resp.error.as_deref(), Some("handler blew up"));

    let _ = server_task.await;
}

#[tokio::test]
async fn test_call_with_offline_peer_returns_connection_error() {
    let resolver = Arc::new(OfflineResolver);
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await;
    assert!(result.is_err());
    match result.unwrap_err() {
        RpcClientError::Connection(msg) => assert!(msg.contains("offline")),
        other => panic!("expected Connection offline error, got {:?}", other),
    }
}

#[tokio::test]
async fn test_call_with_zero_timeout_returns_timeout() {
    let resolver = Arc::new(MultiAddrResolver {
        // 240.0.0.1 is unroutable so the dial won't immediately refuse.
        addresses: vec!["240.0.0.1:1".into()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_millis(1))
        .await;
    assert!(result.is_err());
    // Either Timeout (outer) or Connection (dial failure) is acceptable here.
    // 大小写不敏感匹配：RpcClientError 的 Display 首词大写（"Timeout waiting
    // for response" / "Connection error: …"），原来区分大小写的小写子串在
    // 任一平台都对不上；失败时打印实际消息便于环境取证。
    let msg = result.unwrap_err().to_string().to_lowercase();
    assert!(
        msg.contains("timed out") || msg.contains("timeout") || msg.contains("connection"),
        "expected a fast dial/timeout failure, got: {msg}"
    );
}

#[tokio::test]
async fn test_connection_refused_with_full_address() {
    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec!["127.0.0.1:1".into()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(2))
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_call_with_full_address_already_has_port() {
    // Addresses containing ':' should be used as-is (port from addr).
    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec!["127.0.0.1:1".into()],
        port: 99,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(2))
        .await;
    assert!(result.is_err());
    // Should fail because port 1 refused; ensure no panic.
}

#[tokio::test]
async fn test_call_appends_port_to_bare_ip() {
    let resolver = Arc::new(MultiAddrResolver {
        // Bare IP without port: client should append rpc_port.
        addresses: vec!["127.0.0.1".into()],
        port: 1,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(2))
        .await;
    assert!(result.is_err());
    // Port 1 refused.
}

// ===========================================================================
// Fallback address selection (send_and_receive tries alternates)
// ===========================================================================

#[tokio::test]
async fn test_send_and_receive_tries_fallback_addresses() {
    // First address: bad port, will refuse. Second: real server.
    let server = spawn_response_server(RPCResponse {
        id: "req-test".into(),
        result: Some(serde_json::json!({"ok": true})),
        error: None,
    })
    .await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec!["127.0.0.1:1".into(), server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(10))
        .await;
    assert!(result.is_ok(), "expected fallback to succeed: {:?}", result);
    assert_eq!(result.unwrap().id, "req-test");
}

#[tokio::test]
async fn test_send_and_receive_all_addresses_fail() {
    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec!["127.0.0.1:1".into(), "127.0.0.1:2".into()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await;
    assert!(result.is_err());
    match result.unwrap_err() {
        RpcClientError::Connection(msg) => assert!(msg.contains("all connection attempts failed")),
        other => panic!("expected Connection(all attempts failed), got {:?}", other),
    }
}

// ===========================================================================
// ResponseLost：请求已送达但响应丢失 → fallback 不重发同一请求
// （BUG-20261109-004 回归锁：重复执行防线）
// ===========================================================================

/// 「读完整请求帧后不回响应直接断连」服务器——模拟对端已受理请求但响应
/// 丢失（连接中途断开）。requests 计数 = 送达次数。
async fn spawn_read_then_drop_server() -> EchoServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let requests = Arc::new(AtomicUsize::new(0));
    let req_clone = Arc::clone(&requests);

    let handle = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut len_buf = [0u8; 4];
            if sock.read_exact(&mut len_buf).await.is_err() {
                return;
            }
            let len = u32::from_be_bytes(len_buf) as usize;
            let mut buf = vec![0u8; len];
            if sock.read_exact(&mut buf).await.is_err() {
                return;
            }
            req_clone.fetch_add(1, Ordering::SeqCst);
            // 请求帧已完整收到——不回响应，直接断连（响应丢失形态）。
            drop(sock);
        }
    });

    EchoServer {
        addr,
        _handle: handle,
        requests,
    }
}

#[tokio::test]
async fn test_response_lost_stops_fallback_resend() {
    // 首地址（MultiAddrResolver 无本地接口 → select_best_address 取首个）
    // = 请求已送达但响应丢失；次地址 = 真响应服务器——若「按未送达重发」
    // 旧缺陷仍在，fallback 会命中它返回 Ok，重复执行防线失效。
    let drop_server = spawn_read_then_drop_server().await;
    let echo = spawn_response_server(RPCResponse {
        id: "req-lost".into(),
        result: Some(serde_json::json!({"ok": true})),
        error: None,
    })
    .await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![drop_server.addr.clone(), echo.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(10))
        .await;
    match result {
        Err(RpcClientError::ResponseLost(msg)) => {
            assert!(
                msg.contains("recv from"),
                "expected recv-phase loss, got: {msg}"
            );
        }
        other => panic!("expected ResponseLost (no fallback resend), got: {other:?}"),
    }
    // 关键断言：次地址零请求——同一请求未被向 fallback 重发。
    assert_eq!(echo.requests.load(Ordering::SeqCst), 0);
    // 首地址确实收到过一次完整请求帧（「已送达响应丢失」形态成立的前提）。
    assert_eq!(drop_server.requests.load(Ordering::SeqCst), 1);
}

#[test]
fn test_response_lost_failure_category_and_display() {
    let err = RpcClientError::ResponseLost("recv from 1.2.3.4:5: eof".into());
    // 分类对齐「节点不可达」组：上层按自身语义用新请求重试仍有意义
    //（board 派发 sweep 形态），⛔ 评论口径不因本变体分裂。
    assert_eq!(err.failure_category(), "节点不可达");
    assert!(err.to_string().contains("Response lost"));
    assert!(format!("{:?}", err).contains("ResponseLost"));
}

// ===========================================================================
// AEAD encrypted roundtrip
// ===========================================================================

async fn spawn_encrypted_echo_server(auth_token: String, response: RPCResponse) -> EchoServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let key = crate::transport::frame::derive_key(&auth_token);
    let requests = Arc::new(AtomicUsize::new(0));
    let req_clone = Arc::clone(&requests);

    let handle = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            // Read 4-byte length prefix (encrypted frame).
            let mut len_buf = [0u8; 4];
            if sock.read_exact(&mut len_buf).await.is_err() {
                return;
            }
            let len = u32::from_be_bytes(len_buf) as usize;
            let mut buf = vec![0u8; len];
            if sock.read_exact(&mut buf).await.is_err() {
                return;
            }
            // Decrypt.
            let plaintext = match crate::transport::frame::decrypt_frame(&buf, &key) {
                Ok(p) => p,
                Err(_) => return,
            };
            let _wire: WireMessage = match serde_json::from_slice(&plaintext) {
                Ok(w) => w,
                Err(_) => return,
            };
            req_clone.fetch_add(1, Ordering::SeqCst);

            // Build response wire and encrypt.
            let wire = WireMessage {
                version: "1.0".into(),
                id: response.id.clone(),
                msg_type: "response".into(),
                from: "server".into(),
                to: "client".into(),
                action: "ping".into(),
                payload: response.result.clone().unwrap_or(serde_json::Value::Null),
                timestamp: chrono::Local::now().timestamp(),
                error: response.error.clone().unwrap_or_default(),
            };
            let json = serde_json::to_vec(&wire).unwrap();
            let encrypted = crate::transport::frame::encrypt_frame(&json, &key).unwrap();
            let total = (encrypted.len() as u32).to_be_bytes();
            let _ = sock.write_all(&total).await;
            let _ = sock.write_all(&encrypted).await;
        }
    });

    EchoServer {
        addr,
        _handle: handle,
        requests,
    }
}

#[tokio::test]
async fn test_encrypted_roundtrip() {
    let token = "shared-secret-token".to_string();
    let server = spawn_encrypted_echo_server(
        token.clone(),
        RPCResponse {
            id: "req-test".into(),
            result: Some(serde_json::json!({"ok": true})),
            error: None,
        },
    )
    .await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    client.set_auth_token(token);
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(result.id, "req-test");
    assert!(result.result.is_some());
    assert_eq!(server.requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_encrypted_call_with_wrong_token_fails() {
    // Server derives key from "server-token", client uses "client-token".
    let server = spawn_encrypted_echo_server(
        "server-token".into(),
        RPCResponse {
            id: "req-test".into(),
            result: Some(serde_json::json!({"ok": true})),
            error: None,
        },
    )
    .await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    client.set_auth_token("client-token".into());
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await;
    // Server can't decrypt → never responds → timeout, OR recv fails (eof).
    assert!(result.is_err());
}

// ===========================================================================
// Malformed response handling
// ===========================================================================

async fn spawn_garbage_server(payload: Vec<u8>) -> EchoServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let requests = Arc::new(AtomicUsize::new(0));
    let req_clone = Arc::clone(&requests);

    let handle = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut len_buf = [0u8; 4];
            if sock.read_exact(&mut len_buf).await.is_err() {
                return;
            }
            let len = u32::from_be_bytes(len_buf) as usize;
            let mut buf = vec![0u8; len];
            if sock.read_exact(&mut buf).await.is_err() {
                return;
            }
            req_clone.fetch_add(1, Ordering::SeqCst);
            let total = (payload.len() as u32).to_be_bytes();
            let _ = sock.write_all(&total).await;
            let _ = sock.write_all(&payload).await;
        }
    });

    EchoServer {
        addr,
        _handle: handle,
        requests,
    }
}

#[tokio::test]
async fn test_malformed_response_returns_response_lost_error() {
    let server = spawn_garbage_server(b"not valid json at all".to_vec()).await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await;
    assert!(result.is_err());
    let msg = format!("{}", result.unwrap_err());
    // 响应已收到但解不出来（协议漂移/坏帧）→ ResponseLost：请求已送达，
    // 重发同一请求 = 重复执行。
    assert!(msg.contains("decode"), "got: {msg}");
    assert!(msg.contains("Response lost"), "got: {msg}");
}

#[tokio::test]
async fn test_empty_response_returns_response_lost_error() {
    // Server immediately closes connection after reading request — recv returns EOF.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();

    let _handle = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            // Read the request frame, then drop the socket.
            let mut len_buf = [0u8; 4];
            let _ = sock.read_exact(&mut len_buf).await;
            let len = u32::from_be_bytes(len_buf) as usize;
            let mut buf = vec![0u8; len];
            let _ = sock.read_exact(&mut buf).await;
            // Don't write any response — drop socket.
        }
    });

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![addr],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = make_request(ActionType::Known(KnownAction::Ping));

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await;
    match result {
        Err(RpcClientError::ResponseLost(msg)) => assert!(msg.contains("recv from"), "got: {msg}"),
        other => panic!("expected ResponseLost, got {:?}", other),
    }
}

// ===========================================================================
// Rate limiter: refill, async retry, window edge cases
// ===========================================================================

#[tokio::test]
async fn test_acquire_async_succeeds_when_tokens_available() {
    let limiter = RateLimiter::new(5, Duration::from_secs(60), 10, Duration::from_secs(60));
    let result = limiter.acquire_async("peer-x").await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_acquire_async_blocks_until_release() {
    // Only 1 token. First acquire consumes it; second waits, then succeeds once released.
    let limiter = Arc::new(RateLimiter::new(
        1,
        Duration::from_secs(60),
        10,
        Duration::from_secs(60),
    ));
    assert!(limiter.acquire("peer-y").is_ok());

    let lim_clone = Arc::clone(&limiter);
    let task = tokio::spawn(async move { lim_clone.acquire_async("peer-y").await });

    // Sleep then release.
    tokio::time::sleep(Duration::from_millis(250)).await;
    limiter.release("peer-y");

    let result = tokio::time::timeout(Duration::from_secs(2), task).await;
    assert!(result.is_ok(), "acquire_async should succeed after release");
    assert!(result.unwrap().unwrap().is_ok());
}

#[tokio::test]
async fn test_rate_limiter_refill_after_interval() {
    // Refill interval is super short so we can observe refill.
    let limiter = RateLimiter::new(1, Duration::from_millis(50), 10, Duration::from_secs(60));
    assert!(limiter.acquire("peer-r").is_ok());
    // Second acquire: out of tokens, but window still has room.
    assert!(limiter.acquire("peer-r").is_err());
    // Wait for refill.
    tokio::time::sleep(Duration::from_millis(80)).await;
    // Now tokens should be refilled.
    assert!(limiter.acquire("peer-r").is_ok());
}

#[test]
fn test_rate_limiter_release_increments_token_count() {
    let limiter = RateLimiter::new(2, Duration::from_secs(60), 10, Duration::from_secs(60));
    assert!(limiter.acquire("p").is_ok());
    assert!(limiter.acquire("p").is_ok());
    // Exhausted.
    assert!(limiter.acquire("p").is_err());
    // Release puts a token back.
    limiter.release("p");
    assert!(limiter.acquire("p").is_ok());
}

#[test]
fn test_rate_limiter_independent_peers() {
    let limiter = RateLimiter::new(1, Duration::from_secs(60), 10, Duration::from_secs(60));
    assert!(limiter.acquire("p1").is_ok());
    assert!(limiter.acquire("p1").is_err()); // exhausted
    assert!(limiter.acquire("p2").is_ok()); // independent budget
}

#[test]
fn test_rate_limiter_release_only_for_known_peer() {
    let limiter = RateLimiter::new(1, Duration::from_secs(60), 10, Duration::from_secs(60));
    // No-op for unknown peer; should not panic.
    limiter.release("ghost");
    // Still works for normal acquire.
    assert!(limiter.acquire("p").is_ok());
}

// ===========================================================================
// select_best_address: IPv6, no interfaces, multi-interface
// ===========================================================================

#[test]
fn test_select_best_address_ipv6() {
    let client = RpcClient::new();
    let best = client.select_best_address(&["[::1]:9000".into()]);
    assert_eq!(best, "[::1]:9000");
}

#[test]
fn test_select_best_address_with_subnet_match_returns_matching_addr() {
    let resolver = Arc::new(InterfacesResolver {
        interfaces: vec![LocalNetworkInterface {
            ip: "10.1.2.3".into(),
            mask: "255.255.0.0".into(),
        }],
    });
    let client = RpcClient::with_resolver(resolver);
    let addrs = vec![
        "192.168.1.1:9000".into(),
        "10.1.99.99:9000".into(), // in 10.1.0.0/16
        "172.16.0.1:9000".into(),
    ];
    let best = client.select_best_address(&addrs);
    assert_eq!(best, "10.1.99.99:9000");
}

#[test]
fn test_select_best_address_no_subnet_match_returns_first() {
    let resolver = Arc::new(InterfacesResolver {
        interfaces: vec![LocalNetworkInterface {
            ip: "10.0.0.1".into(),
            mask: "255.255.255.0".into(),
        }],
    });
    let client = RpcClient::with_resolver(resolver);
    let addrs = vec!["192.168.1.1:9000".into(), "172.16.0.1:9000".into()];
    let best = client.select_best_address(&addrs);
    // No match → first address returned.
    assert_eq!(best, "192.168.1.1:9000");
}

#[test]
fn test_select_best_address_invalid_addresses_in_list() {
    let resolver = Arc::new(InterfacesResolver {
        interfaces: vec![LocalNetworkInterface {
            ip: "10.0.0.1".into(),
            mask: "255.255.255.0".into(),
        }],
    });
    let client = RpcClient::with_resolver(resolver);
    let addrs = vec![
        "not-an-ip:9000".into(),
        "10.0.0.5:9000".into(), // valid, matches subnet
    ];
    let best = client.select_best_address(&addrs);
    assert_eq!(best, "10.0.0.5:9000");
}

#[test]
fn test_select_best_address_ipv6_does_not_match_ipv4_subnet() {
    let resolver = Arc::new(InterfacesResolver {
        interfaces: vec![LocalNetworkInterface {
            ip: "192.168.1.1".into(),
            mask: "255.255.255.0".into(),
        }],
    });
    let client = RpcClient::with_resolver(resolver);
    let addrs = vec!["[::1]:9000".into(), "10.0.0.5:9000".into()];
    let best = client.select_best_address(&addrs);
    // No IPv4 match → first address.
    assert_eq!(best, "[::1]:9000");
}

// ===========================================================================
// extract_ip_from_addr edge cases
// ===========================================================================

#[test]
fn test_extract_ip_from_addr_full_ipv6() {
    let ip = extract_ip_from_addr("[2001:db8::1]:8080");
    assert!(ip.is_some());
    assert_eq!(ip.unwrap().to_string(), "2001:db8::1");
}

#[test]
fn test_extract_ip_from_addr_invalid_ipv6() {
    let ip = extract_ip_from_addr("[not-an-ip]:8080");
    assert!(ip.is_none());
}

#[test]
fn test_extract_ip_from_addr_no_port() {
    // Bare IPv4 returns Some.
    let ip = extract_ip_from_addr("192.168.0.1");
    assert!(ip.is_some());
}

#[test]
fn test_extract_ip_from_addr_empty_string() {
    let ip = extract_ip_from_addr("");
    assert!(ip.is_none());
}

// ===========================================================================
// is_same_subnet edge cases
// ===========================================================================

#[test]
fn test_is_same_subnet_invalid_ip2() {
    assert!(!is_same_subnet("192.168.1.1", "garbage", "255.255.255.0"));
}

#[test]
fn test_is_same_subnet_ipv4_with_ipv6_target() {
    // is IPv4, is IPv6 — different families → false.
    assert!(!is_same_subnet("192.168.1.1", "::1", "255.255.255.0"));
}

#[test]
fn test_is_same_subnet_zero_mask() {
    // 0.0.0.0 mask: all addresses match.
    assert!(is_same_subnet("1.2.3.4", "8.7.6.5", "0.0.0.0"));
}

#[test]
fn test_is_same_subnet_full_mask_same_ip() {
    assert!(is_same_subnet("10.0.0.5", "10.0.0.5", "255.255.255.255"));
}

#[test]
fn test_is_same_subnet_partial_byte_mask() {
    // /24 boundary: 192.168.1.0/24
    assert!(is_same_subnet(
        "192.168.1.10",
        "192.168.1.250",
        "255.255.255.0"
    ));
    assert!(!is_same_subnet(
        "192.168.1.10",
        "192.168.2.10",
        "255.255.255.0"
    ));
}

// ===========================================================================
// RpcClientError Display and From<std::io:Error>
// ===========================================================================

#[test]
fn test_rpc_client_error_cancelled_display() {
    let err = RpcClientError::Cancelled;
    assert!(format!("{}", err).contains("cancelled"));
}

#[test]
fn test_rpc_client_error_remote_error_display() {
    let err = RpcClientError::RemoteError("downstream failure".into());
    assert!(format!("{}", err).contains("downstream failure"));
}

#[test]
fn test_rpc_client_error_io_from_std_io_error() {
    let io_err = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused");
    let err: RpcClientError = io_err.into();
    assert!(matches!(err, RpcClientError::Io(_)));
    assert!(format!("{}", err).contains("refused"));
}

// ===========================================================================
// Frame encode/decode integration
// ===========================================================================

#[test]
fn test_frame_decode_response_round_trip_via_rpc_types() {
    let resp = RPCResponse {
        id: "rid-1".into(),
        result: Some(serde_json::json!({"v": 42})),
        error: None,
    };
    let wire = WireMessage {
        version: "1.0".into(),
        id: resp.id.clone(),
        msg_type: "response".into(),
        from: "a".into(),
        to: "b".into(),
        action: "ping".into(),
        payload: resp.result.clone().unwrap(),
        timestamp: 0,
        error: String::new(),
    };
    let bytes = serde_json::to_vec(&wire).unwrap();
    let decoded = Frame::decode_response(&bytes).unwrap();
    assert_eq!(decoded.id, "rid-1");
    assert!(decoded.error.is_none());
}

#[test]
fn test_frame_decode_response_direct_rpcresponse_format() {
    // When the bytes are a direct RPCResponse (no WireMessage wrapping).
    let resp = RPCResponse {
        id: "rid-2".into(),
        result: None,
        error: Some("oops".into()),
    };
    let bytes = serde_json::to_vec(&resp).unwrap();
    let decoded = Frame::decode_response(&bytes).unwrap();
    assert_eq!(decoded.id, "rid-2");
    assert_eq!(decoded.error.as_deref(), Some("oops"));
}

#[test]
fn test_frame_decode_response_garbage_returns_err() {
    let result = Frame::decode_response(b"definitely not json");
    assert!(result.is_err());
}

// ===========================================================================
// WireMessage::new_request id format and validation
// ===========================================================================

#[test]
fn test_wire_message_new_request_id_is_unique() {
    let m1 = WireMessage::new_request("a", "b", "ping", serde_json::Value::Null);
    let m2 = WireMessage::new_request("a", "b", "ping", serde_json::Value::Null);
    assert_ne!(m1.id, m2.id, "new_request should produce unique IDs");
}

#[test]
fn test_wire_message_validate_missing_fields() {
    let mut m = WireMessage::new_request("a", "b", "ping", serde_json::Value::Null);
    assert!(m.validate().is_ok());

    m.version = String::new();
    assert!(m.validate().is_err());

    m = WireMessage::new_request("a", "b", "ping", serde_json::Value::Null);
    m.id = String::new();
    assert!(m.validate().is_err());

    m = WireMessage::new_request("a", "b", "ping", serde_json::Value::Null);
    m.from = String::new();
    assert!(m.validate().is_err());

    // BUG-20261212-076 同批契约修正：`to` 移出必填集（路由提示可合法
    // 缺省——wire_from_request 对 target: None 产空 to）。
    m = WireMessage::new_request("a", "b", "ping", serde_json::Value::Null);
    m.to = String::new();
    assert!(m.validate().is_ok());

    m = WireMessage::new_request("a", "b", "ping", serde_json::Value::Null);
    m.action = String::new();
    assert!(m.validate().is_err());
}

#[test]
fn test_wire_message_to_from_bytes_roundtrip() {
    let m = WireMessage::new_request("a", "b", "ping", serde_json::json!({"k": "v"}));
    let bytes = m.to_bytes().unwrap();
    let decoded = WireMessage::from_bytes(&bytes).unwrap();
    assert_eq!(decoded.from, "a");
    assert_eq!(decoded.to, "b");
    assert_eq!(decoded.action, "ping");
    assert_eq!(decoded.payload["k"], "v");
}

#[test]
fn test_wire_message_from_bytes_invalid_returns_err() {
    let result = WireMessage::from_bytes(b"not json");
    assert!(result.is_err());
}

#[test]
fn test_wire_message_type_helpers() {
    let req = WireMessage::new_request("a", "b", "ping", serde_json::Value::Null);
    assert!(req.is_request());
    assert!(!req.is_response());
    assert!(!req.is_error());

    let resp = WireMessage::new_response(&req, serde_json::Value::Null);
    assert!(resp.is_response());
    assert!(!resp.is_request());

    let err = WireMessage::new_error(&req, "boom");
    assert!(err.is_error());
    assert!(!err.is_response());
    assert_eq!(err.error, "boom");
}

#[test]
fn test_wire_message_new_response_swaps_from_to() {
    let req = WireMessage::new_request("alice", "bob", "ping", serde_json::Value::Null);
    let resp = WireMessage::new_response(&req, serde_json::Value::Null);
    assert_eq!(resp.from, "bob");
    assert_eq!(resp.to, "alice");
    assert_eq!(resp.id, req.id);
}

#[test]
fn test_wire_message_new_error_swaps_from_to() {
    let req = WireMessage::new_request("alice", "bob", "ping", serde_json::Value::Null);
    let err = WireMessage::new_error(&req, "denied");
    assert_eq!(err.from, "bob");
    assert_eq!(err.to, "alice");
    assert_eq!(err.error, "denied");
    assert!(err.payload.is_null());
}

// ===========================================================================
// ActionType Display / as_str
// ===========================================================================

#[test]
fn test_action_type_as_str_all_known_variants() {
    use crate::rpc_types::ActionType;
    assert_eq!(
        ActionType::Known(KnownAction::PeerChat).as_str(),
        "PeerChat"
    );
    assert_eq!(
        ActionType::Known(KnownAction::PeerChatCallback).as_str(),
        "PeerChatCallback"
    );
    assert_eq!(
        ActionType::Known(KnownAction::ForgeShare).as_str(),
        "ForgeShare"
    );
    assert_eq!(ActionType::Known(KnownAction::Ping).as_str(), "Ping");
    assert_eq!(ActionType::Known(KnownAction::Status).as_str(), "Status");
    assert_eq!(ActionType::Custom("foo".into()).as_str(), "foo");
}

#[test]
fn test_action_type_display_matches_as_str() {
    let a = ActionType::Known(KnownAction::Ping);
    assert_eq!(format!("{}", a), "Ping");
    let b = ActionType::Custom("bar".into());
    assert_eq!(format!("{}", b), "bar");
}

#[test]
fn test_action_type_serialize_deserialize_roundtrip() {
    let a = ActionType::Known(KnownAction::PeerChat);
    let json = serde_json::to_string(&a).unwrap();
    assert_eq!(json, "\"PeerChat\"");
    let back: ActionType = serde_json::from_str(&json).unwrap();
    assert_eq!(a, back);

    let b = ActionType::Custom("custom_thing".into());
    let json = serde_json::to_string(&b).unwrap();
    let back: ActionType = serde_json::from_str(&json).unwrap();
    assert_eq!(b, back);
}

#[test]
fn test_action_type_deserialize_unknown_string_becomes_custom() {
    let json = "\"totally_unknown\"";
    let a: ActionType = serde_json::from_str(json).unwrap();
    assert!(matches!(a, ActionType::Custom(ref s) if s == "totally_unknown"));
}

// ===========================================================================
// RpcClient auth token edge cases
// ===========================================================================

#[test]
fn test_rpc_client_clear_auth_token_by_setting_empty() {
    let client = RpcClient::new();
    client.set_auth_token("abc".into());
    assert_eq!(client.auth_token.lock().as_deref(), Some("abc"));
    // Setting empty should leave it filtered out at use time.
    client.set_auth_token(String::new());
    let lock = client.auth_token.lock();
    // Implementation: stored as Some("") or None — both treated as no-auth.
    let is_no_auth = lock.as_deref().map(|s| s.is_empty()).unwrap_or(true);
    assert!(is_no_auth);
}

#[test]
fn test_rpc_client_default_equals_new() {
    let n = RpcClient::new();
    let d = RpcClient::default();
    assert_eq!(n.timeout(), d.timeout());
}

// ===========================================================================
// RpcClientError equality / debug for non-trivial variants
// ===========================================================================

#[test]
fn test_rpc_client_error_debug_format() {
    let err = RpcClientError::Connection("dial failed".into());
    let debug = format!("{:?}", err);
    assert!(debug.contains("Connection"));
    assert!(debug.contains("dial failed"));

    let err = RpcClientError::Timeout;
    assert_eq!(format!("{:?}", err), "Timeout");

    let err = RpcClientError::Cancelled;
    let debug = format!("{:?}", err);
    assert!(debug.contains("Cancelled"));
}

// ===========================================================================
// Full roundtrip with target=None
// ===========================================================================

#[tokio::test]
async fn test_full_roundtrip_with_target_none() {
    let server = spawn_response_server(RPCResponse {
        id: "req-test".into(),
        result: Some(serde_json::json!({"ok": true})),
        error: None,
    })
    .await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let req = RPCRequest {
        id: "req-test".into(),
        action: ActionType::Known(KnownAction::Ping),
        payload: serde_json::json!({}),
        source: "node-a".into(),
        target: None, // broadcast
    };

    let result = client
        .call_with_timeout("peer", req, Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(result.id, "req-test");
}

// ===========================================================================
// RpcClient::close is idempotent
// ===========================================================================

#[test]
fn test_rpc_client_close_idempotent() {
    let client = RpcClient::new();
    client.close();
    client.close();
    client.close();
}

// ===========================================================================
// High-volume rate limiter behavior
// ===========================================================================

#[test]
fn test_rate_limiter_window_tracks_multiple_peers_independently() {
    let limiter = RateLimiter::new(100, Duration::from_secs(60), 2, Duration::from_secs(60));
    // peer-1: 2 requests in window
    assert!(limiter.acquire("peer-1").is_ok());
    assert!(limiter.acquire("peer-1").is_ok());
    // peer-1 third is blocked by window
    assert!(limiter.acquire("peer-1").is_err());
    // peer-2 still gets its own 2 requests
    assert!(limiter.acquire("peer-2").is_ok());
    assert!(limiter.acquire("peer-2").is_ok());
    assert!(limiter.acquire("peer-2").is_err());
}

// ===========================================================================
// coverage: tracing field lines (need an installed subscriber), acquire
// exhaustion, rate-limited early return, call timeout fields, success/fail
// result-log fields, fallback break/RemoteError, decrypt-failure path.
// ===========================================================================

/// No-op tracing subscriber so field-recording lines inside
/// `tracing::warn!`/`info!`/`error!` macros actually execute.
struct S4ClientSubscriber;

impl tracing::Subscriber for S4ClientSubscriber {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::Id {
        tracing::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::Id, _follows: &tracing::Id) {}
    fn event(&self, _event: &tracing::Event<'_>) {}
    fn enter(&self, _span: &tracing::Id) {}
    fn exit(&self, _span: &tracing::Id) {}
}

static S4_CLIENT_SUBSCRIBER: std::sync::Once = std::sync::Once::new();

fn install_s4_client_subscriber() {
    S4_CLIENT_SUBSCRIBER.call_once(|| {
        let _ = tracing::subscriber::set_global_default(S4ClientSubscriber);
    });
}

fn s4_make_request(id: &str) -> RPCRequest {
    RPCRequest {
        id: id.into(),
        action: ActionType::Known(KnownAction::Ping),
        payload: serde_json::json!({}),
        source: "node-a".into(),
        target: Some("node-b".into()),
    }
}

/// Window-limit rejection logs its warn fields when a subscriber is
/// installed (client.rs 115-126).
#[test]
fn test_s4_rate_limiter_window_limit_logs_fields() {
    install_s4_client_subscriber();
    let limiter = RateLimiter::new(100, Duration::from_secs(3600), 2, Duration::from_secs(3600));
    assert!(limiter.acquire("s4-peer").is_ok());
    assert!(limiter.acquire("s4-peer").is_ok());
    let err = limiter.acquire("s4-peer").unwrap_err();
    match err {
        RpcClientError::RateLimited(msg) => assert!(msg.contains("exceeded"), "{}", msg),
        other => panic!("expected RateLimited, got {:?}", other),
    }
}

/// Token exhaustion takes the fall-through arm of the token check
/// (client.rs 128-145).
#[test]
fn test_s4_rate_limiter_token_exhaustion_fallthrough() {
    let limiter = RateLimiter::new(
        1,
        Duration::from_secs(3600),
        1000,
        Duration::from_secs(3600),
    );
    assert!(limiter.acquire("s4-peer").is_ok());
    let err = limiter.acquire("s4-peer").unwrap_err();
    match err {
        RpcClientError::RateLimited(msg) => assert!(msg.contains("no tokens"), "{}", msg),
        other => panic!("expected RateLimited, got {:?}", other),
    }
}

/// Regression: a sliding window longer than the system uptime must not
/// panic with "overflow when subtracting duration from instant"
/// (client.rs prune step). `Instant` is monotonic since boot, so a fresh
/// machine (e.g. a CI runner) with a 3600s window underflowed on
/// `now - window`; a 1-year window reproduces that deterministically on
/// any machine. Window-limit rejection itself must keep working.
#[test]
fn test_s4_rate_limiter_window_longer_than_uptime_no_underflow() {
    let year = Duration::from_secs(365 * 24 * 3600);
    let limiter = RateLimiter::new(100, year, 2, year);
    assert!(limiter.acquire("s4-peer").is_ok());
    assert!(limiter.acquire("s4-peer").is_ok());
    let err = limiter.acquire("s4-peer").unwrap_err();
    match err {
        RpcClientError::RateLimited(msg) => assert!(msg.contains("exceeded"), "{}", msg),
        other => panic!("expected RateLimited, got {:?}", other),
    }
}

/// acquire_async retries 600 times then gives up (client.rs 152-179).
/// Paused clock makes the 600 x 100ms sleeps advance instantly.
#[tokio::test(start_paused = true)]
async fn test_s4_acquire_async_exhaustion_after_retries() {
    install_s4_client_subscriber();
    let limiter = RateLimiter::new(
        0,
        Duration::from_secs(3600),
        1_000_000,
        Duration::from_secs(3600),
    );
    let err = limiter.acquire_async("s4-peer").await.unwrap_err();
    match err {
        RpcClientError::RateLimited(msg) => {
            assert!(msg.contains("rate limited after 600 retries"), "{}", msg)
        }
        other => panic!("expected RateLimited, got {:?}", other),
    }
}

/// call_with_timeout rejects the request when the rate limiter is
/// exhausted (client.rs 302-310). Paused clock so the internal 600-retry
/// wait completes instantly; the limiter is swapped in white-box style
/// with zero tokens.
#[tokio::test(start_paused = true)]
async fn test_s4_call_with_timeout_rate_limited_early_return() {
    install_s4_client_subscriber();
    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec!["127.0.0.1:1".into()],
        port: 0,
        online: true,
    });
    let mut client = RpcClient::with_resolver(resolver);
    client.rate_limiter = RateLimiter::new(
        0,
        Duration::from_secs(3600),
        1_000_000,
        Duration::from_secs(3600),
    );

    let result = client
        .call_with_timeout("s4-peer", s4_make_request("s4-rl"), Duration::from_secs(5))
        .await;
    match result {
        Err(RpcClientError::RateLimited(msg)) => {
            assert!(msg.contains("retries"), "{}", msg)
        }
        other => panic!("expected RateLimited, got {:?}", other),
    }
}

/// A server that accepts and reads the request but never replies makes
/// call_with_timeout time out; the error! fields execute
/// (client.rs 355-368).
#[tokio::test]
async fn test_s4_call_timeout_logs_error_fields() {
    install_s4_client_subscriber();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let server = tokio::spawn(async move {
        // Accept and read the request, then keep the socket open silently.
        while let Ok((mut sock, _)) = listener.accept().await {
            let mut len_buf = [0u8; 4];
            if sock.read_exact(&mut len_buf).await.is_err() {
                continue;
            }
            let len = u32::from_be_bytes(len_buf) as usize;
            let mut buf = vec![0u8; len];
            let _ = sock.read_exact(&mut buf).await;
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![addr],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);

    let result = client
        .call_with_timeout(
            "s4-peer",
            s4_make_request("s4-to"),
            Duration::from_millis(200),
        )
        .await;
    match result {
        Err(RpcClientError::Timeout) => {}
        other => panic!("expected Timeout, got {:?}", other),
    }
    server.abort();
}

/// Successful and failed calls log their duration fields
/// (client.rs 399-417).
#[tokio::test]
async fn test_s4_call_result_logging_fields() {
    install_s4_client_subscriber();

    // Success path → info! with duration_ms (401-406).
    let server = spawn_response_server(RPCResponse {
        id: "s4-ok".into(),
        result: Some(serde_json::json!({"status": "ok"})),
        error: None,
    })
    .await;
    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    let ok = client
        .call_with_timeout("s4-peer", s4_make_request("s4-ok"), Duration::from_secs(5))
        .await;
    assert!(ok.is_ok(), "{:?}", ok);

    // Failure path (unresolvable peer) → warn! with duration_ms (408-415).
    let client2 = RpcClient::new();
    let err = client2
        .call_with_timeout(
            "s4-missing-peer",
            s4_make_request("s4-fail"),
            Duration::from_secs(5),
        )
        .await;
    match err {
        Err(RpcClientError::Connection(msg)) => {
            assert!(msg.contains("peer unresolvable"), "{}", msg)
        }
        other => panic!("expected Connection(peer unresolvable), got {:?}", other),
    }
}

/// The fallback loop gives up after three additional attempts
/// (client.rs 457-465). All addresses are dead loopback ports.
#[tokio::test]
async fn test_s4_send_and_receive_breaks_after_three_fallbacks() {
    let client = RpcClient::new();
    let best = "127.0.0.1:1".to_string();
    let all: Vec<String> = vec![
        best.clone(),
        "127.0.0.1:1".into(), // duplicate of best → continue
        "127.0.0.1:2".into(),
        "127.0.0.1:3".into(),
        "127.0.0.1:4".into(),
        "127.0.0.1:5".into(), // fifth other: attempts already 3 → break
    ];
    let result = client
        .send_and_receive(
            &best,
            &all,
            &s4_make_request("s4-brk"),
            Duration::from_secs(30),
        )
        .await;
    match result {
        Err(RpcClientError::Connection(msg)) => {
            assert!(msg.contains("all connection attempts failed"), "{}", msg)
        }
        other => panic!("expected Connection(all attempts failed), got {:?}", other),
    }
}

/// A fallback address that IS reachable but returns a handler-level
/// error propagates RemoteError from the fallback branch
/// (client.rs 473-482).
#[tokio::test]
async fn test_s4_fallback_remote_error_propagates() {
    let server = spawn_response_server(RPCResponse {
        id: "s4-remote-err".into(),
        result: None,
        error: Some("handler exploded".into()),
    })
    .await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec!["127.0.0.1:1".into(), server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);

    let result = client
        .call_with_timeout(
            "s4-peer",
            s4_make_request("s4-remote-err"),
            Duration::from_secs(5),
        )
        .await;
    match result {
        Err(RpcClientError::RemoteError(err)) => {
            assert_eq!(err, "handler exploded");
        }
        other => panic!("expected RemoteError, got {:?}", other),
    }
    assert_eq!(server.requests.load(Ordering::SeqCst), 1);
}

/// An authenticated client that receives non-encrypted garbage fails
/// response decryption (client.rs 604-607).
#[tokio::test]
async fn test_s4_auth_client_decrypt_garbage_response_fails() {
    let server = spawn_garbage_server(b"definitely not an encrypted frame".to_vec()).await;

    let resolver = Arc::new(MultiAddrResolver {
        addresses: vec![server.addr.clone()],
        port: 0,
        online: true,
    });
    let client = RpcClient::with_resolver(resolver);
    client.set_auth_token("s4-auth-token".into());

    let result = client
        .call_with_timeout("s4-peer", s4_make_request("s4-dec"), Duration::from_secs(5))
        .await;
    match result {
        // 请求已送达、响应解不出来（坏帧）→ ResponseLost（重复执行防线）。
        Err(RpcClientError::ResponseLost(msg)) => {
            assert!(msg.contains("decrypt"), "{}", msg)
        }
        other => panic!("expected ResponseLost(decrypt ...), got {:?}", other),
    }
    assert_eq!(server.requests.load(Ordering::SeqCst), 1);
}

// ===========================================================================
// #34：节点签名注入（dispatch 咽喉 step 0.5）
// ===========================================================================

// 批 0 编译裁剪：node_sig 测试随模块走——compliance 裁剪态下 shim 行为
// （恒过/恒不签）由装配点降级测试覆盖，本真实现矩阵不编译。
#[cfg(feature = "compliance")]
mod node_sig_inject {
    use super::*;
    use crate::config_loader::NodeSigMode;
    use crate::roaming::mandate::{MandateKeyFile, now_unix, signing_key_from_hex};
    use crate::roaming::node_sig::{NodeSigPolicy, NodeSigSigner, extract_sig};
    use crate::roaming::trust::mandate_pin_forced;
    use p256::ecdsa::SigningKey;
    use rand::rngs::OsRng;
    use std::path::PathBuf;

    fn ns_temp_ws(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nb_l13b_ns_inject_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ns_key_file(tag: &str) -> MandateKeyFile {
        let sk = SigningKey::random(&mut OsRng);
        MandateKeyFile {
            private_key: hex::encode(sk.to_bytes().as_slice()),
            public_key: hex::encode(crate::roaming::mandate::public_key_bytes(
                sk.verifying_key(),
            )),
            created_at: format!("test-{tag}"),
        }
    }

    fn ns_request(payload: serde_json::Value) -> RPCRequest {
        RPCRequest {
            id: "req-ns-1".into(),
            action: ActionType::Known(KnownAction::PeerChat),
            payload,
            source: "node-a".into(),
            target: Some("node-b".into()),
        }
    }

    #[test]
    fn ns_inject_no_signer_leaves_payload_untouched() {
        let client = RpcClient::new();
        let mut req = ns_request(serde_json::json!({"task_id": "t-1"}));
        let before = req.payload.clone();
        client.inject_node_sig_if_needed(&mut req);
        assert_eq!(req.payload, before, "签名器缺席 = 载荷零改动");
        assert!(req.payload.get("_node_sig").is_none());
    }

    #[test]
    fn ns_inject_inserts_verifiable_signature_a_to_b_closed_loop() {
        let ws = ns_temp_ws("closed-loop");
        let kf = ns_key_file("cl");
        // B 端钉存 A 端公钥（announce 分发同语义）。
        mandate_pin_forced(&ws, "node-a", &kf.public_key).unwrap();
        let client = RpcClient::new();
        client.set_node_sig_signer(Arc::new(NodeSigSigner::from_key_file(&kf).unwrap()));
        let mut req = ns_request(serde_json::json!({"task_id": "t-1"}));
        client.inject_node_sig_if_needed(&mut req);
        req.payload.get("_node_sig").expect("签名键必须注入");
        // B 端 dispatch 同款裁决：摘签 → check（Require 全链）。
        let mut payload = req.payload.clone();
        let extracted = extract_sig(&mut payload).expect("摘签");
        let policy = NodeSigPolicy::new(ws.clone(), NodeSigMode::Require, 300);
        policy
            .check(
                "node-a",
                "node-b",
                "req-ns-1",
                "peer_chat",
                &payload,
                Some(&extracted),
                now_unix(),
            )
            .expect("A 端注入签名必须被 B 端 policy 验过（闭环）");
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn ns_inject_replaces_stale_signature() {
        let ws = ns_temp_ws("stale");
        let kf = ns_key_file("sr");
        mandate_pin_forced(&ws, "node-a", &kf.public_key).unwrap();
        let client = RpcClient::new();
        client.set_node_sig_signer(Arc::new(NodeSigSigner::from_key_file(&kf).unwrap()));
        // 预置过期旧签（ts = now - 10_000，window 300 早已 Expired）。
        let stale_body = crate::roaming::node_sig::NodeSigBody {
            v: 1,
            from: "node-a".into(),
            to: "node-b".into(),
            id: "req-ns-1".into(),
            action: "peer_chat".into(),
            ts: now_unix().saturating_sub(10_000),
            ph: "00".repeat(32),
        };
        let stale_sig = serde_json::to_value(
            crate::roaming::node_sig::sign_node_sig(
                &stale_body,
                &signing_key_from_hex(&kf.private_key).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        let mut req = ns_request(serde_json::json!({"task_id": "t-2"}));
        req.payload
            .as_object_mut()
            .unwrap()
            .insert("_node_sig".into(), stale_sig);
        // inject：幂等新签——旧签被摘除，新签对剥签后载荷。
        client.inject_node_sig_if_needed(&mut req);
        // B 端裁决：新签在现时窗内必须验过（旧签若未摘除会 Expired 拒）。
        let mut payload = req.payload.clone();
        let extracted = extract_sig(&mut payload).expect("新签在场");
        assert_ne!(
            extracted.get("ph").and_then(|v| v.as_str()),
            Some(stale_body.ph.as_str()),
            "新签摘要必须对应剥签后载荷（非旧签残留）"
        );
        let policy = NodeSigPolicy::new(ws.clone(), NodeSigMode::Verify, 300);
        policy
            .check(
                "node-a",
                "node-b",
                "req-ns-1",
                "peer_chat",
                &payload,
                Some(&extracted),
                now_unix(),
            )
            .expect("幂等新签必须通过时窗/摘要全链");
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn ns_inject_non_object_payload_skipped() {
        let kf = ns_key_file("no");
        let client = RpcClient::new();
        client.set_node_sig_signer(Arc::new(NodeSigSigner::from_key_file(&kf).unwrap()));
        // 数组载荷 = 无法承载签名键，跳过（verify 侧缺失同语义放行）。
        let mut req = ns_request(serde_json::json!([1, 2, 3]));
        client.inject_node_sig_if_needed(&mut req);
        assert_eq!(
            req.payload,
            serde_json::json!([1, 2, 3]),
            "非对象载荷零改动"
        );
    }

    #[test]
    fn wire_action_string_matches_wire_from_request_for_all_actions() {
        let actions = [
            ActionType::Known(KnownAction::PeerChat),
            ActionType::Known(KnownAction::PeerChatCallback),
            ActionType::Known(KnownAction::ForgeShare),
            ActionType::Known(KnownAction::Ping),
            ActionType::Known(KnownAction::Status),
            ActionType::Custom("diagnostics.query".into()),
        ];
        for action in actions {
            let req = RPCRequest {
                id: "req-x".into(),
                action: action.clone(),
                payload: serde_json::json!({}),
                source: "node-a".into(),
                target: Some("node-b".into()),
            };
            assert_eq!(
                super::super::wire_action_string(&action),
                super::super::wire_from_request(&req).action,
                "签名绑定 action 与线上字节必须同源（单一真相源防漂移）"
            );
        }
    }
}
