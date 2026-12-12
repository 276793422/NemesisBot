use super::*;

use crate::registry::HealthConfig;

fn make_announce(node_id: &str, addresses: &[&str], rpc_port: u16) -> DiscoveryMessage {
    DiscoveryMessage::new_announce(
        node_id,
        "TestNode",
        addresses.iter().map(|s| (*s).to_string()).collect(),
        rpc_port,
        "worker",
        "development",
        vec![],
        vec!["llm".into()],
        "agent",
    )
}

// -----------------------------------------------------------------------
// handle_discovery_message tests
// -----------------------------------------------------------------------

#[test]
fn test_handle_announce_registers_peer() {
    let registry = PeerRegistry::new(HealthConfig::default());
    let msg = make_announce("remote-node-1", &["10.0.0.5"], 9000);

    let action = handle_discovery_message(&msg, "local-node", &registry);
    assert_eq!(action, DiscoveryAction::None);
    assert!(registry.get("remote-node-1").is_some());
}

#[test]
fn test_handle_bye_removes_peer() {
    let registry = PeerRegistry::new(HealthConfig::default());
    registry.upsert(message_to_node_info(&make_announce(
        "remote-3",
        &["10.0.0.7"],
        9000,
    )));
    assert!(registry.get("remote-3").is_some());

    let bye = DiscoveryMessage::new_bye("remote-3");

    let action = handle_discovery_message(&bye, "local", &registry);
    assert_eq!(action, DiscoveryAction::None);
    assert!(registry.get("remote-3").is_none());
}

#[test]
fn test_ignore_own_messages() {
    let registry = PeerRegistry::new(HealthConfig::default());
    let msg = make_announce("local-node", &["10.0.0.1"], 9000);

    let action = handle_discovery_message(&msg, "local-node", &registry);
    assert_eq!(action, DiscoveryAction::Ignore);
    assert!(registry.is_empty());
}

#[test]
fn test_message_to_node_info_uses_first_address() {
    let msg = make_announce("node-abc", &["10.0.0.1", "192.168.1.1"], 8080);
    let info = message_to_node_info(&msg);
    assert_eq!(info.base.address, "10.0.0.1:8080");
    assert_eq!(info.base.name, "TestNode");
    assert_eq!(info.base.role, NodeRole::Worker);
    assert_eq!(info.base.category, "development");
}

#[test]
fn test_message_to_node_info_manager_role() {
    let msg = DiscoveryMessage::new_announce(
        "mgr-1",
        "ManagerNode",
        vec!["10.0.0.1".into()],
        9000,
        "manager",
        "production",
        vec![],
        vec![],
        "agent",
    );
    let info = message_to_node_info(&msg);
    assert_eq!(info.base.role, NodeRole::Coordinator);
}

// -----------------------------------------------------------------------
// UdpListener tests
// -----------------------------------------------------------------------

#[test]
fn test_udp_listener_bind_port_zero() {
    // Port 0 = OS assigns a free port
    let listener = UdpListener::new(0, None).unwrap();
    assert_ne!(listener.port(), 0);
    assert!(!listener.is_running());
}

#[test]
fn test_udp_listener_bind_specific_port() {
    // Bind to a random available port first to get a port number,
    // then try to bind UdpListener to that same port.
    let temp = UdpSocket::bind("0.0.0.0:0").unwrap();
    let port = temp.local_addr().unwrap().port();
    drop(temp); // Free the port

    let listener = UdpListener::new(port, None).unwrap();
    assert_eq!(listener.port(), port);
}

#[test]
fn test_udp_listener_start_stop_lifecycle() {
    let listener = UdpListener::new(0, None).unwrap();

    listener.start().unwrap();
    assert!(listener.is_running());

    // Small delay to let the receive thread start
    std::thread::sleep(Duration::from_millis(50));

    listener.stop().unwrap();
    assert!(!listener.is_running());
}

#[test]
fn test_udp_listener_double_start_fails() {
    let listener = UdpListener::new(0, None).unwrap();
    listener.start().unwrap();
    let result = listener.start();
    assert!(result.is_err());
    listener.stop().unwrap();
}

#[test]
fn test_udp_listener_stop_when_not_started_fails() {
    let listener = UdpListener::new(0, None).unwrap();
    let result = listener.stop();
    assert!(result.is_err());
}

#[test]
fn test_udp_listener_send_receive_roundtrip() {
    // Create a listener on an OS-assigned port
    let listener = UdpListener::new(0, None).unwrap();
    let port = listener.port();

    // Received messages stored here
    let received = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let received_clone = Arc::clone(&received);

    listener.set_message_handler(Box::new(move |msg, _addr| {
        received_clone.lock().push(msg.node_id.clone());
    }));

    listener.start().unwrap();
    std::thread::sleep(Duration::from_millis(50));

    // Send a message to the listener
    let sender = UdpSocket::bind("0.0.0.0:0").unwrap();
    sender.set_broadcast(true).unwrap();
    let msg = DiscoveryMessage::new_announce(
        "test-sender",
        "SenderNode",
        vec!["10.0.0.1".into()],
        9000,
        "worker",
        "dev",
        vec![],
        vec![],
        "agent",
    );
    let data = msg.to_bytes().unwrap();
    sender
        .send_to(&data, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
        .unwrap();

    // Wait for receive
    std::thread::sleep(Duration::from_millis(200));

    listener.stop().unwrap();

    let msgs = received.lock();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0], "test-sender");
}

#[test]
fn test_udp_listener_encrypted_roundtrip() {
    let key = crate::discovery::crypto::derive_key("test-cluster-secret");

    let listener = UdpListener::new(0, Some(key)).unwrap();
    let port = listener.port();

    let received = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let received_clone = Arc::clone(&received);

    listener.set_message_handler(Box::new(move |msg, _addr| {
        received_clone.lock().push(msg.node_id.clone());
    }));

    listener.start().unwrap();
    std::thread::sleep(Duration::from_millis(50));

    // Send encrypted message directly to localhost (not via broadcast)
    // to avoid receiving multiple copies from different broadcast addresses.
    let sender = UdpSocket::bind("0.0.0.0:0").unwrap();
    sender.set_broadcast(true).unwrap();
    let msg = DiscoveryMessage::new_announce(
        "encrypted-node",
        "EncNode",
        vec!["10.0.0.1".into()],
        9000,
        "worker",
        "dev",
        vec![],
        vec![],
        "agent",
    );
    let plain = msg.to_bytes().unwrap();
    let encrypted = crate::discovery::crypto::encrypt_data(&key, &plain).unwrap();
    sender
        .send_to(&encrypted, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
        .unwrap();

    std::thread::sleep(Duration::from_millis(200));
    listener.stop().unwrap();

    let msgs = received.lock();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0], "encrypted-node");
}

#[test]
fn test_udp_listener_ignores_invalid_json() {
    let listener = UdpListener::new(0, None).unwrap();
    let port = listener.port();

    let received = Arc::new(parking_lot::Mutex::new(0u32));
    let received_clone = Arc::clone(&received);

    listener.set_message_handler(Box::new(move |_msg, _addr| {
        *received_clone.lock() += 1;
    }));

    listener.start().unwrap();
    std::thread::sleep(Duration::from_millis(50));

    // Send invalid data
    let sender = UdpSocket::bind("0.0.0.0:0").unwrap();
    sender
        .send_to(
            b"not json at all",
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
        )
        .unwrap();

    std::thread::sleep(Duration::from_millis(200));
    listener.stop().unwrap();

    assert_eq!(*received.lock(), 0);
}

#[test]
fn test_udp_listener_ignores_wrong_encryption_key() {
    let key1 = crate::discovery::crypto::derive_key("correct-key");
    let key2 = crate::discovery::crypto::derive_key("wrong-key");

    let listener = UdpListener::new(0, Some(key1)).unwrap();
    let port = listener.port();

    let received = Arc::new(parking_lot::Mutex::new(0u32));
    let received_clone = Arc::clone(&received);

    listener.set_message_handler(Box::new(move |_msg, _addr| {
        *received_clone.lock() += 1;
    }));

    listener.start().unwrap();
    std::thread::sleep(Duration::from_millis(50));

    // Send data encrypted with the WRONG key
    let sender = UdpSocket::bind("0.0.0.0:0").unwrap();
    let msg = DiscoveryMessage::new_announce(
        "attacker",
        "BadNode",
        vec!["10.0.0.1".into()],
        9000,
        "worker",
        "dev",
        vec![],
        vec![],
        "agent",
    );
    let plaintext = msg.to_bytes().unwrap();
    let encrypted = crate::discovery::crypto::encrypt_data(&key2, &plaintext).unwrap();
    sender
        .send_to(&encrypted, SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))
        .unwrap();

    std::thread::sleep(Duration::from_millis(200));
    listener.stop().unwrap();

    // Should have been silently discarded
    assert_eq!(*received.lock(), 0);
}

// -----------------------------------------------------------------------
// Broadcast address tests
// -----------------------------------------------------------------------

#[test]
fn test_get_broadcast_addresses_includes_global() {
    let addrs = get_broadcast_addresses();
    assert!(addrs.contains(&Ipv4Addr::BROADCAST));
}

#[test]
fn test_compute_broadcast() {
    let ip = Ipv4Addr::new(192, 168, 1, 100);
    let mask = [255, 255, 255, 0];
    let broadcast = compute_broadcast(ip, mask);
    assert_eq!(broadcast, Ipv4Addr::new(192, 168, 1, 255));
}

#[test]
fn test_compute_broadcast_class_b() {
    let ip = Ipv4Addr::new(172, 16, 5, 100);
    let mask = [255, 255, 0, 0];
    let broadcast = compute_broadcast(ip, mask);
    assert_eq!(broadcast, Ipv4Addr::new(172, 16, 255, 255));
}

#[test]
fn test_compute_broadcast_class_a() {
    let ip = Ipv4Addr::new(10, 0, 0, 1);
    let mask = [255, 0, 0, 0];
    let broadcast = compute_broadcast(ip, mask);
    assert_eq!(broadcast, Ipv4Addr::new(10, 255, 255, 255));
}

// -----------------------------------------------------------------------
// get_all_local_ips
// -----------------------------------------------------------------------

#[test]
fn test_get_all_local_ips_returns_something() {
    let _ips = get_all_local_ips();
    // On a machine with network connectivity, we should find at least one IP
    // (but in CI this may be empty, so we just test it doesn't panic)
}

// ============================================================
// Coverage improvement: more listener edge cases
// ============================================================

#[test]
fn test_format_timestamp_returns_string() {
    let ts = format_timestamp(1700000000);
    // Should be a valid date string
    assert!(!ts.is_empty());
}

#[test]
fn test_local_ip_addresses_returns_result() {
    let result = local_ip_addresses();
    // Just verify it doesn't panic
    let _ = result;
}

#[test]
fn test_get_broadcast_addresses_returns_vec() {
    let addrs = get_broadcast_addresses();
    // Just verify it doesn't panic
    let _ = addrs;
}

#[test]
fn test_message_to_node_info_from_message() {
    use crate::discovery::message::{DiscoveryMessage, DiscoveryMessageType};
    let msg = DiscoveryMessage {
        version: "1.0".into(),
        msg_type: DiscoveryMessageType::Announce,
        node_id: "node-1".into(),
        name: "Test Node".into(),
        addresses: vec!["192.168.1.10".into()],
        rpc_port: 21949,
        role: "worker".into(),
        category: "development".into(),
        tags: vec!["test".into()],
        capabilities: vec!["cluster".into()],
        node_type: "agent".into(),
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        iroh_id: None,
        runtime_backend: None,
        mandate_pubkey: None,
        timestamp: 1700000000,
        build: String::new(),
        security_level: None,
    };
    let info = message_to_node_info(&msg);
    assert_eq!(info.base.id, "node-1");
    assert_eq!(info.base.name, "Test Node");
}

#[test]
fn test_handle_discovery_message_own_node_ignored() {
    use crate::discovery::message::{DiscoveryMessage, DiscoveryMessageType};
    use crate::registry::{HealthConfig, PeerRegistry};
    let registry = PeerRegistry::new(HealthConfig::default());
    let msg = DiscoveryMessage {
        version: "1.0".into(),
        msg_type: DiscoveryMessageType::Announce,
        node_id: "local-node".into(),
        name: "Local".into(),
        addresses: vec![],
        rpc_port: 9000,
        role: "worker".into(),
        category: "general".into(),
        tags: vec![],
        capabilities: vec![],
        node_type: "agent".into(),
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        iroh_id: None,
        runtime_backend: None,
        mandate_pubkey: None,
        timestamp: 1700000000,
        build: String::new(),
        security_level: None,
    };
    let action = handle_discovery_message(&msg, "local-node", &registry);
    assert!(matches!(action, DiscoveryAction::Ignore));
}

#[test]
fn test_handle_discovery_message_remote_announce() {
    use crate::discovery::message::{DiscoveryMessage, DiscoveryMessageType};
    use crate::registry::{HealthConfig, PeerRegistry};
    let registry = PeerRegistry::new(HealthConfig::default());
    let msg = DiscoveryMessage {
        version: "1.0".into(),
        msg_type: DiscoveryMessageType::Announce,
        node_id: "remote-node".into(),
        name: "Remote".into(),
        addresses: vec!["10.0.0.1".into()],
        rpc_port: 9000,
        role: "worker".into(),
        category: "general".into(),
        tags: vec![],
        capabilities: vec![],
        node_type: "agent".into(),
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        iroh_id: None,
        runtime_backend: None,
        mandate_pubkey: None,
        timestamp: 1700000000,
        build: String::new(),
        security_level: None,
    };
    let action = handle_discovery_message(&msg, "local-node", &registry);
    assert!(matches!(action, DiscoveryAction::None));
}

#[test]
fn test_handle_discovery_message_bye() {
    use crate::discovery::message::{DiscoveryMessage, DiscoveryMessageType};
    use crate::registry::{HealthConfig, PeerRegistry};
    let registry = PeerRegistry::new(HealthConfig::default());
    // First add the node
    let announce = DiscoveryMessage {
        version: "1.0".into(),
        msg_type: DiscoveryMessageType::Announce,
        node_id: "bye-node".into(),
        name: "Bye".into(),
        addresses: vec!["10.0.0.2".into()],
        rpc_port: 9000,
        role: "worker".into(),
        category: "general".into(),
        tags: vec![],
        capabilities: vec![],
        node_type: "agent".into(),
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        iroh_id: None,
        runtime_backend: None,
        mandate_pubkey: None,
        timestamp: 1700000000,
        build: String::new(),
        security_level: None,
    };
    handle_discovery_message(&announce, "local-node", &registry);

    // Now send bye
    let bye = DiscoveryMessage {
        version: "1.0".into(),
        msg_type: DiscoveryMessageType::Bye,
        node_id: "bye-node".into(),
        name: "Bye".into(),
        addresses: vec![],
        rpc_port: 9000,
        role: "worker".into(),
        category: "general".into(),
        tags: vec![],
        capabilities: vec![],
        node_type: "agent".into(),
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        iroh_id: None,
        runtime_backend: None,
        mandate_pubkey: None,
        timestamp: 1700000001,
        build: String::new(),
        security_level: None,
    };
    let action = handle_discovery_message(&bye, "local-node", &registry);
    assert!(matches!(action, DiscoveryAction::None));
}

#[test]
fn test_compute_broadcast_class_c() {
    let ip = Ipv4Addr::new(192, 168, 1, 100);
    let mask = [255, 255, 255, 0];
    let broadcast = compute_broadcast(ip, mask);
    assert_eq!(broadcast, Ipv4Addr::new(192, 168, 1, 255));
}

// ============================================================
// coverage: handler-absent receive path, empty name/category
// node-info fallbacks
// ============================================================

/// A datagram arriving while no handler is installed is parsed but then
/// dropped on the `if let Some(handler_fn)` else path (must not panic).
#[test]
fn test_udp_listener_receive_without_handler_ignores_message() {
    let listener = UdpListener::new(0, None).unwrap();
    let port = listener.port();

    // Intentionally no set_message_handler call.
    listener.start().unwrap();
    std::thread::sleep(Duration::from_millis(50));

    let sender = UdpSocket::bind("0.0.0.0:0").unwrap();
    let msg = make_announce("no-handler-node", &["10.0.0.1"], 9000);
    sender
        .send_to(
            &msg.to_bytes().unwrap(),
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
        )
        .unwrap();

    std::thread::sleep(Duration::from_millis(200));
    listener.stop().unwrap(); // reaching here without panic is the assertion
}

/// Empty announce name falls back to "node-<first 8 id chars>", empty
/// category falls back to "development".
#[test]
fn test_message_to_node_info_empty_name_and_category_fallbacks() {
    use crate::discovery::message::{DiscoveryMessage, DiscoveryMessageType};
    let msg = DiscoveryMessage {
        version: "1.0".into(),
        msg_type: DiscoveryMessageType::Announce,
        node_id: "abcdefgh1234".into(),
        name: String::new(),
        addresses: vec!["10.0.0.3".into()],
        rpc_port: 9000,
        role: "worker".into(),
        category: String::new(),
        tags: vec![],
        capabilities: vec![],
        node_type: "agent".into(),
        professions: Vec::new(),
        tier: None,
        agents: Vec::new(),
        iroh_id: None,
        runtime_backend: None,
        mandate_pubkey: None,
        timestamp: 1700000000,
        build: String::new(),
        security_level: None,
    };
    let info = message_to_node_info(&msg);
    assert_eq!(info.base.name, "node-abcdefgh");
    assert_eq!(info.base.category, "development");
    assert_eq!(info.base.address, "10.0.0.3:9000");
}

// -- send_unicast（根修：异端口拓扑定向单播载体）--

#[test]
fn test_send_unicast_delivers_plaintext_message() {
    let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let rx_port = rx.local_addr().unwrap().port();
    rx.set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();

    let listener = UdpListener::new(0, None).unwrap();
    let msg = make_announce("unicast-node", &["127.0.0.1"], 21000);
    listener.send_unicast(&format!("127.0.0.1:{}", rx_port), &msg);

    let mut buf = [0u8; 4096];
    let (n, _) = rx.recv_from(&mut buf).unwrap();
    let parsed = DiscoveryMessage::from_bytes(&buf[..n]).unwrap();
    assert_eq!(parsed.node_id, "unicast-node");
}

#[test]
fn test_send_unicast_encrypted_roundtrip() {
    // 加密模式单播：接收端持有同源 key 才能解开（与广播同一条加密路径）
    let rx = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let rx_port = rx.local_addr().unwrap().port();
    rx.set_read_timeout(Some(std::time::Duration::from_secs(3)))
        .unwrap();

    let key = crate::discovery::crypto::derive_key("shared-token");
    let listener = UdpListener::new(0, Some(key)).unwrap();
    let msg = make_announce("enc-node", &["127.0.0.1"], 21000);
    listener.send_unicast(&format!("127.0.0.1:{}", rx_port), &msg);

    let mut buf = [0u8; 4096];
    let (n, _) = rx.recv_from(&mut buf).unwrap();
    let decrypted = crate::discovery::crypto::decrypt_data(&key, &buf[..n]).unwrap();
    let parsed = DiscoveryMessage::from_bytes(&decrypted).unwrap();
    assert_eq!(parsed.node_id, "enc-node");
}

// -- Windows WSAECONNRESET 韧性（UAT 实证回归锁）--

// Windows 形态测试标记约定：ICMP 回压→recv_from 报 ConnectionReset
// 是 Windows UDP 特有行为（Unix 非连接 socket 不上报 ICMP 错误，该测试在 Linux
// 上编译期消失）。
//
// 复现链：listener 自身 socket 单播到一个已关闭的 loopback 端口 → 对端 ICMP
// Port Unreachable → 下一次 recv_from 返回 WSAECONNRESET。修复前 receive 线程
// 在 `Err(_) => break` 处静默死亡，随后到达的合法 announce 永远不被处理；
// 修复后 reset 被消费、继续接收。
#[cfg(windows)]
#[test]
fn test_udp_listener_survives_connreset_after_send_to_closed_port() {
    // 造一个确定已关闭的 UDP 端口：bind 拿端口后立即 drop
    let closed = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let closed_port = closed.local_addr().unwrap().port();
    drop(closed);

    let listener = UdpListener::new(0, None).unwrap();
    let port = listener.port();

    let received = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let received_clone = Arc::clone(&received);
    listener.set_message_handler(Box::new(move |msg, _addr| {
        received_clone.lock().push(msg.node_id.clone());
    }));

    listener.start().unwrap();
    std::thread::sleep(Duration::from_millis(50));

    // 用 listener 自身 socket 单播到已关闭端口（reset 落在接收 socket 上）
    let msg = make_announce("reset-trigger", &["127.0.0.1"], 21000);
    listener.send_unicast(&format!("127.0.0.1:{closed_port}"), &msg);

    // 等 ICMP 回压排队（loopback 上即时，留裕量）
    std::thread::sleep(Duration::from_millis(300));

    // 随后到达的合法 announce 必须被处理——修复前 receive 线程已死、收不到
    let sender = UdpSocket::bind("0.0.0.0:0").unwrap();
    let after = make_announce("after-reset-node", &["10.0.0.9"], 9000);
    sender
        .send_to(
            &after.to_bytes().unwrap(),
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, port),
        )
        .unwrap();

    std::thread::sleep(Duration::from_millis(500));
    listener.stop().unwrap();

    let msgs = received.lock();
    assert!(
        msgs.iter().any(|id| id == "after-reset-node"),
        "listener must survive WSAECONNRESET and still receive the next announce; got {msgs:?}"
    );
}

/// 空 name 走 `node-<id 前 8 字节>` 显示名路径；中文 node_id 裸字节截断
/// 曾 panic（横扫修复）——wire 数据可能是多字节文本。
#[test]
fn message_to_node_info_cjk_node_id_display_does_not_panic() {
    let mut msg = make_announce("中中中中中中中中", &["10.0.0.9"], 9001);
    msg.name = String::new();
    let info = message_to_node_info(&msg);
    assert!(
        info.base.name.starts_with("node-中中"),
        "got {}",
        info.base.name
    );
}

// -----------------------------------------------------------------------
// BUG-20261212-074 回归：超长数据报不得杀死接收线程
// -----------------------------------------------------------------------

#[test]
fn test_oversized_datagram_does_not_kill_receiver() {
    use std::net::UdpSocket;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    // 旧缺陷：16KB 缓冲 + Windows WSAEMSGSIZE(10040) 落 Uncategorized
    // → 致命 break = 发现层单耳失聪直到重启（尺寸检查在解密前，无需
    // token 的单个超长包即可触发）。现 64KB 满规格缓冲 + WSAEMSGSIZE
    // 消费臂双保险：超长包之后的合法 announce 必须照常入射 handler。
    let listener = UdpListener::new(0, None).expect("bind");
    let port = listener.port();
    let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let seen_c = Arc::clone(&seen);
    listener.set_message_handler(Box::new(move |msg, _addr| {
        seen_c.lock().unwrap().push(msg.node_id.clone());
    }));
    listener.start().expect("start");

    let sender = UdpSocket::bind("127.0.0.1:0").expect("sender bind");
    let target = format!("127.0.0.1:{port}");

    // ① 超长垃圾包（65507 = IPv4 UDP 载荷上限）
    let oversized = vec![0x41u8; 65507];
    let _ = sender.send_to(&oversized, &target);
    // ② 紧随其后的合法 announce——存活断言的探针
    let probe = make_announce("after-oversize", &["10.0.0.9"], 9000);
    let bytes = probe.to_bytes().expect("serialize");
    sender.send_to(&bytes, &target).expect("send probe");

    let deadline = Instant::now() + Duration::from_secs(5);
    let arrived = loop {
        std::thread::sleep(Duration::from_millis(100));
        if seen.lock().unwrap().iter().any(|id| id == "after-oversize") {
            break true;
        }
        if Instant::now() > deadline {
            break false;
        }
    };
    assert!(
        arrived,
        "接收线程在超长数据报后死亡（after-oversize 未入射 handler）"
    );
    let _ = listener.stop();
}
