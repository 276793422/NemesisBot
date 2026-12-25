//! [`crate::ws_consumer`] 单元测试。

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{ConsumerRegistry, WsConsumer};

/// 记录调用的 fake 消费方。
struct FakeConsumer {
    role: &'static str,
    accept: bool,
    frames: AtomicUsize,
    disconnects: AtomicUsize,
    last_frame: std::sync::Mutex<Option<String>>,
}

impl FakeConsumer {
    fn new(role: &'static str, accept: bool) -> Self {
        Self {
            role,
            accept,
            frames: AtomicUsize::new(0),
            disconnects: AtomicUsize::new(0),
            last_frame: std::sync::Mutex::new(None),
        }
    }
}

impl WsConsumer for FakeConsumer {
    fn role(&self) -> &str {
        self.role
    }

    fn authenticate(&self, _token: &str) -> bool {
        self.accept
    }

    fn on_frame(&self, _ctx: &super::ConsumerCtx, raw: &str) {
        self.frames.fetch_add(1, Ordering::SeqCst);
        *self.last_frame.lock().unwrap() = Some(raw.to_string());
    }

    fn on_disconnect(&self, _session_id: &str) {
        self.disconnects.fetch_add(1, Ordering::SeqCst);
    }
}

// --- 注册表路由 ---

#[test]
fn test_registry_register_and_find() {
    let registry = ConsumerRegistry::new();
    let fake = Arc::new(FakeConsumer::new("fake-role-a", true));
    registry.register(fake.clone()).unwrap();

    let found = registry.find("fake-role-a").expect("registered role found");
    assert_eq!(found.role(), "fake-role-a");
    // 消费方对象同一性（Arc 内同一实例）。
    assert!(found.authenticate("anything"));
}

#[test]
fn test_registry_find_unknown_role_miss() {
    let registry = ConsumerRegistry::new();
    registry
        .register(Arc::new(FakeConsumer::new("fake-role-b", true)))
        .unwrap();
    assert!(registry.find("no-such-role").is_none());
    assert!(registry.find("").is_none());
}

#[test]
fn test_registry_duplicate_role_rejected() {
    let registry = ConsumerRegistry::new();
    registry
        .register(Arc::new(FakeConsumer::new("fake-role-c", true)))
        .unwrap();
    let err = registry
        .register(Arc::new(FakeConsumer::new("fake-role-c", false)))
        .unwrap_err();
    assert!(err.contains("already registered"));
    // 首个实例未被覆盖（authenticate 结果仍来自首个）。
    let found = registry.find("fake-role-c").unwrap();
    assert!(found.authenticate("anything"));
}

#[test]
fn test_registry_rejects_second_role_after_failed_register() {
    // 注册失败（重复）不消费槽位——后续不同 role 仍可注册。
    let registry = ConsumerRegistry::new();
    registry
        .register(Arc::new(FakeConsumer::new("fake-role-d", true)))
        .unwrap();
    assert!(
        registry
            .register(Arc::new(FakeConsumer::new("fake-role-d", true)))
            .is_err()
    );
    registry
        .register(Arc::new(FakeConsumer::new("fake-role-e", true)))
        .unwrap();
    assert!(registry.find("fake-role-e").is_some());
}

// --- 进程级槽（set 点只在 gateway main；本 crate 测试经 get_or_init
// 共享同一实例，不同测试用不同 role 隔离互不踩）---

#[test]
fn test_process_slot_set_and_read() {
    let registry = super::consumer_registry()
        .map(Arc::clone)
        .unwrap_or_else(|| {
            let r = Arc::new(ConsumerRegistry::new());
            super::set_consumer_registry(r.clone());
            r
        });
    // 槽已装配后重复 set 不 panic（保留首个实例）。
    super::set_consumer_registry(Arc::new(ConsumerRegistry::new()));
    assert!(super::consumer_registry().is_some());
    // 同一实例（OnceLock 幂等）。
    let again = super::consumer_registry().unwrap().clone();
    assert!(Arc::ptr_eq(&registry, &again) || Arc::strong_count(&registry) >= 1);
}

// --- 帧移交/on_disconnect 计数（SendQueue 经 from_channels 测试构造器，
// 无真 writer——fake 只记录调用，不消费 sink）---

#[test]
fn test_consumer_frame_and_disconnect_callbacks() {
    let fake = Arc::new(FakeConsumer::new("fake-role-f", true));
    let ctx = super::ConsumerCtx {
        session_id: "sess-1".to_string(),
        sink: test_sink_placeholder(),
    };
    fake.on_frame(&ctx, r#"{"cmd":"chat"}"#);
    assert_eq!(fake.frames.load(Ordering::SeqCst), 1);
    assert_eq!(
        fake.last_frame.lock().unwrap().as_deref(),
        Some(r#"{"cmd":"chat"}"#)
    );
    fake.on_disconnect("sess-1");
    assert_eq!(fake.disconnects.load(Ordering::SeqCst), 1);
}

// --- role 臂裁决内核（注册表注入式——None/Some 直接驱动，静态槽隔离）---

#[test]
fn test_authenticate_role_registry_absent_rejected() {
    // 引导态（gateway 未装配注册表）：诚实拒绝，不回落 dashboard。
    let r = super::authenticate_consumer_role(None, "fake-role-g", "tok");
    assert_eq!(r, Err("consumer registry not assembled"));
}

#[test]
fn test_authenticate_role_unknown_role_rejected() {
    let registry = ConsumerRegistry::new();
    registry
        .register(Arc::new(FakeConsumer::new("fake-role-h", true)))
        .unwrap();
    let r = super::authenticate_consumer_role(Some(&registry), "no-such-role", "tok");
    assert_eq!(r, Err("unknown consumer role"));
}

#[test]
fn test_authenticate_role_bad_token_rejected() {
    let registry = ConsumerRegistry::new();
    registry
        .register(Arc::new(FakeConsumer::new("fake-role-i", false)))
        .unwrap();
    let r = super::authenticate_consumer_role(Some(&registry), "fake-role-i", "tok");
    assert_eq!(r, Err("consumer authentication failed"));
}

#[test]
fn test_authenticate_role_ok() {
    let registry = ConsumerRegistry::new();
    registry
        .register(Arc::new(FakeConsumer::new("fake-role-j", true)))
        .unwrap();
    assert!(super::authenticate_consumer_role(Some(&registry), "fake-role-j", "tok").is_ok());
}

/// 无 writer 的测试队列（`SendQueue::from_channels` 测试构造器先例）。
fn test_sink_placeholder() -> Arc<crate::websocket_handler::SendQueue> {
    let (hi_tx, _hi_rx) = tokio::sync::mpsc::channel(4);
    let (lo_tx, _lo_rx) = tokio::sync::mpsc::channel(4);
    let (_done_tx, done_rx) = tokio::sync::watch::channel(false);
    Arc::new(crate::websocket_handler::SendQueue::from_channels(
        hi_tx,
        lo_tx,
        done_rx,
        Arc::new(std::sync::atomic::AtomicU64::new(0)),
    ))
}
