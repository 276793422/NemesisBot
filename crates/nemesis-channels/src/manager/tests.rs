use super::*;
use async_trait::async_trait;

/// A minimal stub channel for testing.
struct StubChannel {
    name: String,
    sent: Arc<parking_lot::RwLock<Vec<String>>>,
    /// 全消息记录（content + meta），sync 镜像断言用（BUG-20261112-118）。
    sent_full: Arc<parking_lot::RwLock<Vec<OutboundMessage>>>,
    started: Arc<parking_lot::RwLock<bool>>,
    start_count: Arc<parking_lot::RwLock<u32>>,
}

impl StubChannel {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            sent: Arc::new(parking_lot::RwLock::new(Vec::new())),
            sent_full: Arc::new(parking_lot::RwLock::new(Vec::new())),
            started: Arc::new(parking_lot::RwLock::new(false)),
            start_count: Arc::new(parking_lot::RwLock::new(0)),
        }
    }

    fn sent_messages(&self) -> Vec<String> {
        self.sent.read().clone()
    }

    fn sent_full_messages(&self) -> Vec<OutboundMessage> {
        self.sent_full.read().clone()
    }

    fn is_started(&self) -> bool {
        *self.started.read()
    }

    fn start_count(&self) -> u32 {
        *self.start_count.read()
    }
}

#[async_trait]
impl Channel for StubChannel {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_running(&self) -> bool {
        *self.started.read()
    }

    async fn start(&self) -> Result<()> {
        *self.started.write() = true;
        *self.start_count.write() += 1;
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        *self.started.write() = false;
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        self.sent.write().push(msg.content.clone());
        self.sent_full.write().push(msg);
        Ok(())
    }
}

#[tokio::test]
async fn test_register_and_get() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("test-ch"));
    mgr.register(ch.clone()).await.unwrap();

    assert!(mgr.get("test-ch").await.is_some());
    assert!(mgr.get("nonexistent").await.is_none());
    assert_eq!(mgr.channel_count().await, 1);
}

#[tokio::test]
async fn test_register_duplicate_fails() {
    let mgr = ChannelManager::new();
    let ch1 = Arc::new(StubChannel::new("dup"));
    let ch2 = Arc::new(StubChannel::new("dup"));

    mgr.register(ch1).await.unwrap();
    let result = mgr.register(ch2).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_register_or_replace() {
    let mgr = ChannelManager::new();
    let ch1 = Arc::new(StubChannel::new("dup"));
    let ch2 = Arc::new(StubChannel::new("dup"));

    mgr.register(ch1).await.unwrap();
    mgr.register_or_replace(ch2).await;
    assert_eq!(mgr.channel_count().await, 1);
}

#[tokio::test]
async fn test_unregister() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("removable"));
    mgr.register(ch).await.unwrap();
    assert!(mgr.unregister("removable").await);
    assert!(!mgr.unregister("removable").await);
    assert_eq!(mgr.channel_count().await, 0);
}

#[tokio::test]
async fn test_start_stop_all() {
    let mgr = Arc::new(ChannelManager::new());
    let ch1 = Arc::new(StubChannel::new("a"));
    let ch2 = Arc::new(StubChannel::new("b"));

    mgr.register(ch1.clone()).await.unwrap();
    mgr.register(ch2.clone()).await.unwrap();

    mgr.start_all().await.unwrap();
    assert!(ch1.is_started());
    assert!(ch2.is_started());

    mgr.stop_all().await.unwrap();
    assert!(!ch1.is_started());
    assert!(!ch2.is_started());
}

// BUG-20261110-037：start_all 重复调用必须跳过已运行通道。无守卫时二次
// start_all 会让无守卫的通道实现跑两次 start()——双 poll 循环并存、各自
// 拉同一批上游事件（消息重复处理）。start 计数器是跳过的可观察面（started
// 旗标翻不出差别）。stop → start 的正常重启路径不受守卫影响。
#[tokio::test]
async fn test_start_all_skips_already_running_channels() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(StubChannel::new("a"));
    mgr.register(ch.clone()).await.unwrap();

    mgr.start_all().await.unwrap();
    assert_eq!(ch.start_count(), 1);

    // 二次 start_all：is_running=true → 必须跳过。
    mgr.start_all().await.unwrap();
    assert_eq!(ch.start_count(), 1, "已运行通道不得被二次 start");
    assert!(ch.is_started());

    // stop 后允许再次 start（正常重启语义不变）。
    mgr.stop_all().await.unwrap();
    assert!(!ch.is_started());
    mgr.start_all().await.unwrap();
    assert_eq!(ch.start_count(), 2, "stop 后重启必须照常 start");
}

/// send 首次调用阻塞在闸上的 stub：确定性制造「loop 占用在慢通道 send、
/// 队列有积压」的停机丢失形态（回归钉）。后续 send
/// 直接通过（一次性闸），冲刷路径不被二次阻塞。
struct GatedChannel {
    name: String,
    gate: Arc<tokio::sync::Notify>,
    entered: Arc<std::sync::atomic::AtomicBool>,
    sent: Arc<parking_lot::RwLock<Vec<String>>>,
    started: Arc<parking_lot::RwLock<bool>>,
}

impl GatedChannel {
    fn sent_messages(&self) -> Vec<String> {
        self.sent.read().clone()
    }
}

#[async_trait]
impl Channel for GatedChannel {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_running(&self) -> bool {
        *self.started.read()
    }

    async fn start(&self) -> Result<()> {
        *self.started.write() = true;
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        *self.started.write() = false;
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        if !self.entered.swap(true, std::sync::atomic::Ordering::AcqRel) {
            self.gate.notified().await;
        }
        self.sent.write().push(msg.content.clone());
        Ok(())
    }
}

/// 回归钉：stop_all 置旗标时队列积压必须 bounded 冲刷，
/// 不得随 rx drop 静默蒸发。旧形态此测试 sent == ["m1"]（m2/m3 随队列丢弃）。
#[tokio::test]
async fn test_stop_all_flushes_queued_backlog() {
    let mgr = Arc::new(ChannelManager::new());
    let gate = Arc::new(tokio::sync::Notify::new());
    let entered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ch = Arc::new(GatedChannel {
        name: "slow".to_string(),
        gate: gate.clone(),
        entered: entered.clone(),
        sent: Arc::new(parking_lot::RwLock::new(Vec::new())),
        started: Arc::new(parking_lot::RwLock::new(false)),
    });
    mgr.register(ch.clone()).await.unwrap();
    mgr.start_dispatch_loop().unwrap();

    let tx = mgr.outbound_sender();
    let mk = |c: &str| OutboundMessage {
        channel: "slow".to_string(),
        chat_id: "chat-1".to_string(),
        content: c.to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };

    // m1 被取走并阻塞在闸内（确定性：此后 m2/m3 必排队而非被取走）。
    tx.send(mk("m1")).await.unwrap();
    let wait_entered = async {
        while !entered.load(std::sync::atomic::Ordering::Acquire) {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), wait_entered)
        .await
        .expect("send(m1) 应进入闸");

    tx.send(mk("m2")).await.unwrap();
    tx.send(mk("m3")).await.unwrap();

    // 置旗标 + 停通道（loop 仍阻塞在 m1 的 send 内，尚未见旗标）。
    mgr.stop_all().await.unwrap();

    // 放行 m1 → loop 见旗标 → bounded 冲刷队列中的 m2/m3 → 退出。
    gate.notify_one();
    let wait_flush = async {
        while ch.sent_messages().len() < 3 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), wait_flush)
        .await
        .expect("停机冲刷必须补发队列积压（m2/m3 不得随 rx 丢弃）");
    assert_eq!(ch.sent_messages(), vec!["m1", "m2", "m3"]);
}

#[tokio::test]
async fn test_dispatch_outbound_success() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("web"));
    mgr.register(ch.clone()).await.unwrap();

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "chat-1".to_string(),
        content: "Hello world".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    mgr.dispatch_outbound(msg).await.unwrap();

    let sent = ch.sent_messages();
    assert_eq!(sent, vec!["Hello world"]);
}

#[tokio::test]
async fn test_dispatch_outbound_channel_not_found() {
    let mgr = ChannelManager::new();
    let msg = OutboundMessage {
        channel: "missing".to_string(),
        chat_id: "chat-1".to_string(),
        content: "Hello".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = mgr.dispatch_outbound(msg).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_dispatch_loop() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(StubChannel::new("loop-test"));
    mgr.register(ch.clone()).await.unwrap();

    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    let msg = OutboundMessage {
        channel: "loop-test".to_string(),
        chat_id: "c1".to_string(),
        content: "via loop".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    tx.send(msg).await.unwrap();

    // Give the loop time to process
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    let sent = ch.sent_messages();
    assert!(sent.contains(&"via loop".to_string()));
    drop(tx); // Close sender to stop loop
}

#[tokio::test]
async fn test_dispatch_loop_skips_internal_channels() {
    let mgr = Arc::new(ChannelManager::new());
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    let msg = OutboundMessage {
        channel: "system".to_string(),
        chat_id: "c1".to_string(),
        content: "internal msg".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    tx.send(msg).await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    assert_eq!(
        mgr.metrics()
            .dropped_internal
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    drop(tx);
}

#[tokio::test]
async fn test_allowed_channels_filter() {
    let mgr = ChannelManager::with_allowed_channels(vec!["allowed".to_string()]);
    let ch = Arc::new(StubChannel::new("allowed"));
    mgr.register(ch.clone()).await.unwrap();

    // Message to allowed channel should dispatch
    let msg = OutboundMessage {
        channel: "allowed".to_string(),
        chat_id: "c1".to_string(),
        content: "ok".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    mgr.dispatch_outbound(msg).await.unwrap();
    assert_eq!(ch.sent_messages().len(), 1);

    // Message to filtered channel should be silently dropped
    let msg2 = OutboundMessage {
        channel: "blocked".to_string(),
        chat_id: "c1".to_string(),
        content: "dropped".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    mgr.dispatch_outbound(msg2).await.unwrap(); // no error
    assert_eq!(
        mgr.metrics()
            .dropped_filtered
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

#[tokio::test]
async fn test_metrics() {
    let mgr = ChannelManager::new();
    assert_eq!(
        mgr.metrics()
            .dispatched
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(
        mgr.metrics()
            .dropped_not_found
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );

    // Dispatch to missing channel increments dropped_not_found
    let msg = OutboundMessage {
        channel: "missing".to_string(),
        chat_id: "c1".to_string(),
        content: "x".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let _ = mgr.dispatch_outbound(msg).await;
    assert_eq!(
        mgr.metrics()
            .dropped_not_found
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

#[tokio::test]
async fn test_channel_names() {
    let mgr = ChannelManager::new();
    mgr.register(Arc::new(StubChannel::new("a"))).await.unwrap();
    mgr.register(Arc::new(StubChannel::new("b"))).await.unwrap();

    let mut names = mgr.channel_names().await;
    names.sort();
    assert_eq!(names, vec!["a", "b"]);
}

#[tokio::test]
async fn test_get_status() {
    let mgr = ChannelManager::new();
    mgr.register(Arc::new(StubChannel::new("web")))
        .await
        .unwrap();

    let status = mgr.get_status().await;
    assert!(status.contains_key("web"));
    assert!(status["web"].enabled);
}

#[tokio::test]
async fn test_send_to_channel() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("web"));
    mgr.register(ch.clone()).await.unwrap();

    mgr.send_to_channel("web", "chat-1", "direct message")
        .await
        .unwrap();

    let sent = ch.sent_messages();
    assert_eq!(sent, vec!["direct message"]);
}

#[tokio::test]
async fn test_send_to_missing_channel() {
    let mgr = ChannelManager::new();
    let result = mgr.send_to_channel("missing", "chat-1", "msg").await;
    assert!(result.is_err());
}

#[test]
fn test_is_internal_channel() {
    assert!(is_internal_channel("system"));
    assert!(!is_internal_channel("web"));
    assert!(!is_internal_channel("rpc"));
}

#[tokio::test]
async fn test_start_stop_idempotent() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(StubChannel::new("a"));
    mgr.register(ch.clone()).await.unwrap();

    // Start all twice should succeed
    mgr.start_all().await.unwrap();
    assert!(ch.is_started());
    // Second call should be a no-op (dispatch already started)
    mgr.start_all().await.unwrap();

    // Stop all twice should succeed
    mgr.stop_all().await.unwrap();
    assert!(!ch.is_started());
    mgr.stop_all().await.unwrap();
}

#[tokio::test]
async fn test_start_all_empty_manager() {
    let mgr = Arc::new(ChannelManager::new());
    // No channels registered
    mgr.start_all().await.unwrap();
    mgr.stop_all().await.unwrap();
}

#[tokio::test]
async fn test_unregister_nonexistent() {
    let mgr = ChannelManager::new();
    assert!(!mgr.unregister("nonexistent").await);
    assert_eq!(mgr.channel_count().await, 0);
}

#[tokio::test]
async fn test_get_status_empty() {
    let mgr = ChannelManager::new();
    let status = mgr.get_status().await;
    assert!(status.is_empty());
}

#[tokio::test]
async fn test_get_status_multiple_channels() {
    let mgr = ChannelManager::new();
    mgr.register(Arc::new(StubChannel::new("ch1")))
        .await
        .unwrap();
    mgr.register(Arc::new(StubChannel::new("ch2")))
        .await
        .unwrap();
    mgr.register(Arc::new(StubChannel::new("ch3")))
        .await
        .unwrap();

    let status = mgr.get_status().await;
    assert_eq!(status.len(), 3);
    assert!(status.contains_key("ch1"));
    assert!(status.contains_key("ch2"));
    assert!(status.contains_key("ch3"));
}

#[tokio::test]
async fn test_dispatch_outbound_empty_content() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("web"));
    mgr.register(ch.clone()).await.unwrap();

    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "chat-1".to_string(),
        content: String::new(),
        message_type: String::new(),
        meta: Default::default(),
    };
    mgr.dispatch_outbound(msg).await.unwrap();

    let sent = ch.sent_messages();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0], "");
}

#[tokio::test]
async fn test_dispatch_outbound_long_content() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("web"));
    mgr.register(ch.clone()).await.unwrap();

    let long_content = "x".repeat(100_000);
    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "chat-1".to_string(),
        content: long_content.clone(),
        message_type: String::new(),
        meta: Default::default(),
    };
    mgr.dispatch_outbound(msg).await.unwrap();

    let sent = ch.sent_messages();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].len(), 100_000);
}

#[tokio::test]
async fn test_send_to_channel_empty_chat_id() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("web"));
    mgr.register(ch.clone()).await.unwrap();

    mgr.send_to_channel("web", "", "test content")
        .await
        .unwrap();

    let sent = ch.sent_messages();
    assert_eq!(sent, vec!["test content"]);
}

#[tokio::test]
async fn test_send_to_channel_empty_content() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("web"));
    mgr.register(ch.clone()).await.unwrap();

    mgr.send_to_channel("web", "chat-1", "").await.unwrap();

    let sent = ch.sent_messages();
    assert_eq!(sent, vec![""]);
}

#[tokio::test]
async fn test_dispatch_loop_double_start_fails() {
    let mgr = Arc::new(ChannelManager::new());
    mgr.start_dispatch_loop().unwrap();
    // Second call should fail
    let result = mgr.start_dispatch_loop();
    assert!(result.is_err());
}

#[tokio::test]
async fn test_concurrent_access() {
    let mgr = Arc::new(ChannelManager::new());

    // Register channels
    for i in 0..5 {
        let name = format!("ch{}", i);
        mgr.register(Arc::new(StubChannel::new(&name)))
            .await
            .unwrap();
    }

    let mgr1 = Arc::clone(&mgr);
    let mgr2 = Arc::clone(&mgr);
    let mgr3 = Arc::clone(&mgr);
    let mgr4 = Arc::clone(&mgr);

    // Concurrent reads
    let h1 = tokio::spawn(async move {
        for _ in 0..100 {
            mgr1.get("ch1").await;
        }
    });
    let h2 = tokio::spawn(async move {
        for _ in 0..100 {
            mgr2.channel_names().await;
        }
    });
    let h3 = tokio::spawn(async move {
        for _ in 0..100 {
            mgr3.get_status().await;
        }
    });
    let h4 = tokio::spawn(async move {
        for _ in 0..100 {
            mgr4.channel_count().await;
        }
    });

    h1.await.unwrap();
    h2.await.unwrap();
    h3.await.unwrap();
    h4.await.unwrap();

    // Manager should still be functional
    assert_eq!(mgr.channel_count().await, 5);
}

#[tokio::test]
async fn test_metrics_dispatched_increment() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("web"));
    mgr.register(ch.clone()).await.unwrap();

    // Dispatch multiple messages
    for i in 0..5 {
        let msg = OutboundMessage {
            channel: "web".to_string(),
            chat_id: format!("chat-{}", i),
            content: format!("msg {}", i),
            message_type: String::new(),
            meta: Default::default(),
        };
        mgr.dispatch_outbound(msg).await.unwrap();
    }

    assert_eq!(
        mgr.metrics()
            .dispatched
            .load(std::sync::atomic::Ordering::Relaxed),
        5
    );
    assert_eq!(ch.sent_messages().len(), 5);
}

#[tokio::test]
async fn test_allowed_channels_empty_means_all() {
    let mgr = ChannelManager::with_allowed_channels(vec![]);
    // Empty allowed list means no filter - all channels allowed
    let ch = Arc::new(StubChannel::new("any"));
    mgr.register(ch.clone()).await.unwrap();

    let msg = OutboundMessage {
        channel: "any".to_string(),
        chat_id: "c1".to_string(),
        content: "ok".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    mgr.dispatch_outbound(msg).await.unwrap();
    assert_eq!(ch.sent_messages().len(), 1);
}

#[tokio::test]
async fn test_unregister_after_start() {
    let mgr = Arc::new(ChannelManager::new());
    let ch1 = Arc::new(StubChannel::new("a"));
    let ch2 = Arc::new(StubChannel::new("b"));
    mgr.register(ch1.clone()).await.unwrap();
    mgr.register(ch2.clone()).await.unwrap();

    mgr.start_all().await.unwrap();
    assert!(ch1.is_started());
    assert!(ch2.is_started());

    mgr.unregister("a").await;
    assert_eq!(mgr.channel_count().await, 1);

    // Channel b should still be accessible
    assert!(mgr.get("b").await.is_some());
    assert!(mgr.get("a").await.is_none());
}

// --- Benchmark-style throughput tests ---

#[tokio::test]
async fn test_dispatch_throughput() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("bench"));
    mgr.register(ch.clone()).await.unwrap();

    let count = 1_000;
    let start = std::time::Instant::now();
    for i in 0..count {
        let msg = OutboundMessage {
            channel: "bench".to_string(),
            chat_id: format!("c{}", i),
            content: format!("msg{}", i),
            message_type: String::new(),
            meta: Default::default(),
        };
        mgr.dispatch_outbound(msg).await.unwrap();
    }
    let elapsed = start.elapsed();
    assert_eq!(ch.sent_messages().len(), count);
    assert!(
        elapsed < std::time::Duration::from_secs(5),
        "Dispatch throughput too slow: {:?}",
        elapsed
    );
}

#[tokio::test]
async fn test_register_unregister_throughput() {
    let mgr = ChannelManager::new();
    let count = 100;

    let start = std::time::Instant::now();
    for i in 0..count {
        let ch = Arc::new(StubChannel::new(&format!("ch-{}", i)));
        mgr.register(ch).await.unwrap();
    }
    let elapsed = start.elapsed();
    assert_eq!(mgr.channel_count().await, count);
    assert!(
        elapsed < std::time::Duration::from_secs(2),
        "Register throughput too slow: {:?}",
        elapsed
    );
}

// ---- Additional comprehensive manager tests ----

// === Sync target configuration ===

#[tokio::test]
async fn test_setup_sync_targets_valid() {
    let mgr = ChannelManager::new();
    let ch_a = Arc::new(StubChannel::new("a"));
    let ch_b = Arc::new(StubChannel::new("b"));
    mgr.register(ch_a).await.unwrap();
    mgr.register(ch_b).await.unwrap();

    let mut config = ChannelSyncConfig::default();
    config
        .targets
        .insert("a".to_string(), vec!["b".to_string()]);

    mgr.setup_sync_targets(&config).await;

    let targets = mgr.get_sync_targets("a").await;
    assert_eq!(targets, vec!["b"]);
}

#[tokio::test]
async fn test_setup_sync_targets_self_sync_prevented() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("self"));
    mgr.register(ch).await.unwrap();

    let mut config = ChannelSyncConfig::default();
    config
        .targets
        .insert("self".to_string(), vec!["self".to_string()]);

    mgr.setup_sync_targets(&config).await;

    let targets = mgr.get_sync_targets("self").await;
    assert!(targets.is_empty()); // self-sync should be skipped
}

#[tokio::test]
async fn test_setup_sync_targets_nonexistent_source() {
    let mgr = ChannelManager::new();

    let mut config = ChannelSyncConfig::default();
    config
        .targets
        .insert("missing".to_string(), vec!["target".to_string()]);

    mgr.setup_sync_targets(&config).await;
    // Should not panic, just skip
}

#[tokio::test]
async fn test_setup_sync_targets_nonexistent_target() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("source"));
    mgr.register(ch).await.unwrap();

    let mut config = ChannelSyncConfig::default();
    config
        .targets
        .insert("source".to_string(), vec!["nonexistent".to_string()]);

    mgr.setup_sync_targets(&config).await;

    let targets = mgr.get_sync_targets("source").await;
    assert!(targets.is_empty()); // nonexistent target skipped
}

#[tokio::test]
async fn test_setup_sync_targets_multiple() {
    let mgr = ChannelManager::new();
    mgr.register(Arc::new(StubChannel::new("a"))).await.unwrap();
    mgr.register(Arc::new(StubChannel::new("b"))).await.unwrap();
    mgr.register(Arc::new(StubChannel::new("c"))).await.unwrap();

    let mut config = ChannelSyncConfig::default();
    config
        .targets
        .insert("a".to_string(), vec!["b".to_string(), "c".to_string()]);

    mgr.setup_sync_targets(&config).await;

    let targets = mgr.get_sync_targets("a").await;
    assert_eq!(targets.len(), 2);
    assert!(targets.contains(&"b".to_string()));
    assert!(targets.contains(&"c".to_string()));
}

#[tokio::test]
async fn test_setup_sync_targets_circular() {
    let mgr = ChannelManager::new();
    mgr.register(Arc::new(StubChannel::new("a"))).await.unwrap();
    mgr.register(Arc::new(StubChannel::new("b"))).await.unwrap();

    let mut config = ChannelSyncConfig::default();
    config
        .targets
        .insert("a".to_string(), vec!["b".to_string()]);
    config
        .targets
        .insert("b".to_string(), vec!["a".to_string()]);

    mgr.setup_sync_targets(&config).await;

    let a_targets = mgr.get_sync_targets("a").await;
    let b_targets = mgr.get_sync_targets("b").await;
    assert_eq!(a_targets, vec!["b"]);
    assert_eq!(b_targets, vec!["a"]);
}

#[tokio::test]
async fn test_get_sync_targets_no_config() {
    let mgr = ChannelManager::new();
    let targets = mgr.get_sync_targets("anything").await;
    assert!(targets.is_empty());
}

#[tokio::test]
async fn test_setup_sync_targets_empty_config() {
    let mgr = ChannelManager::new();
    mgr.register(Arc::new(StubChannel::new("a"))).await.unwrap();

    let config = ChannelSyncConfig::default();
    mgr.setup_sync_targets(&config).await;

    let targets = mgr.get_sync_targets("a").await;
    assert!(targets.is_empty());
}

// === Dispatch loop edge cases ===

#[tokio::test]
async fn test_dispatch_loop_shutdown_flag() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(StubChannel::new("test"));
    mgr.register(ch.clone()).await.unwrap();

    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    // Send a message
    let msg = OutboundMessage {
        channel: "test".to_string(),
        chat_id: "c1".to_string(),
        content: "before shutdown".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    tx.send(msg).await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert!(ch.sent_messages().contains(&"before shutdown".to_string()));

    // Stop sets shutdown flag
    mgr.stop_all().await.unwrap();
}

#[tokio::test]
async fn test_dispatch_loop_skips_cli_channel() {
    let mgr = Arc::new(ChannelManager::new());
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    let msg = OutboundMessage {
        channel: "cli".to_string(),
        chat_id: "c1".to_string(),
        content: "cli msg".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    tx.send(msg).await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    assert_eq!(
        mgr.metrics()
            .dropped_internal
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    drop(tx);
}

#[tokio::test]
async fn test_dispatch_loop_skips_subagent_channel() {
    let mgr = Arc::new(ChannelManager::new());
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    let msg = OutboundMessage {
        channel: "subagent".to_string(),
        chat_id: "c1".to_string(),
        content: "subagent msg".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    tx.send(msg).await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    assert_eq!(
        mgr.metrics()
            .dropped_internal
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    drop(tx);
}

#[tokio::test]
async fn test_dispatch_loop_multiple_messages() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(StubChannel::new("multi"));
    mgr.register(ch.clone()).await.unwrap();

    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    for i in 0..20 {
        let msg = OutboundMessage {
            channel: "multi".to_string(),
            chat_id: format!("c{}", i),
            content: format!("msg {}", i),
            message_type: String::new(),
            meta: Default::default(),
        };
        tx.send(msg).await.unwrap();
    }

    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    assert_eq!(ch.sent_messages().len(), 20);
    drop(tx);
}

// === Allowed channels filter edge cases ===

#[tokio::test]
async fn test_allowed_channels_multiple_allowed() {
    let mgr = ChannelManager::with_allowed_channels(vec!["web".to_string(), "rpc".to_string()]);

    let ch_web = Arc::new(StubChannel::new("web"));
    let ch_rpc = Arc::new(StubChannel::new("rpc"));
    let ch_other = Arc::new(StubChannel::new("other"));

    mgr.register(ch_web.clone()).await.unwrap();
    mgr.register(ch_rpc.clone()).await.unwrap();
    mgr.register(ch_other.clone()).await.unwrap();

    // Allowed channels should receive
    let msg = OutboundMessage {
        channel: "web".to_string(),
        chat_id: "c1".to_string(),
        content: "ok".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    mgr.dispatch_outbound(msg).await.unwrap();
    assert_eq!(ch_web.sent_messages().len(), 1);

    // RPC should also be allowed
    let msg2 = OutboundMessage {
        channel: "rpc".to_string(),
        chat_id: "c1".to_string(),
        content: "ok".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    mgr.dispatch_outbound(msg2).await.unwrap();
    assert_eq!(ch_rpc.sent_messages().len(), 1);

    // Other should be filtered
    let msg3 = OutboundMessage {
        channel: "other".to_string(),
        chat_id: "c1".to_string(),
        content: "filtered".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    mgr.dispatch_outbound(msg3).await.unwrap(); // no error, just dropped
    assert_eq!(ch_other.sent_messages().len(), 0);
    assert_eq!(
        mgr.metrics()
            .dropped_filtered
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

// === Metrics accuracy ===

#[tokio::test]
async fn test_metrics_send_errors() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(FailingStubChannel::new("fail-ch"));
    mgr.register(ch).await.unwrap();

    let msg = OutboundMessage {
        channel: "fail-ch".to_string(),
        chat_id: "c1".to_string(),
        content: "will fail".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    let result = mgr.dispatch_outbound(msg).await;
    assert!(result.is_err());
    assert_eq!(
        mgr.metrics()
            .send_errors
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

#[tokio::test]
async fn test_metrics_multiple_not_found() {
    let mgr = ChannelManager::new();

    for i in 0..5 {
        let msg = OutboundMessage {
            channel: format!("missing-{}", i),
            chat_id: "c1".to_string(),
            content: "test".to_string(),
            message_type: String::new(),
            meta: Default::default(),
        };
        let _ = mgr.dispatch_outbound(msg).await;
    }

    assert_eq!(
        mgr.metrics()
            .dropped_not_found
            .load(std::sync::atomic::Ordering::Relaxed),
        5
    );
}

// === Registration edge cases ===

#[tokio::test]
async fn test_register_many_channels() {
    let mgr = ChannelManager::new();
    for i in 0..200 {
        let ch = Arc::new(StubChannel::new(&format!("ch-{}", i)));
        mgr.register(ch).await.unwrap();
    }
    assert_eq!(mgr.channel_count().await, 200);
}

#[tokio::test]
async fn test_register_or_replace_multiple_times() {
    let mgr = ChannelManager::new();
    for _ in 0..5 {
        let ch = Arc::new(StubChannel::new("same-name"));
        mgr.register_or_replace(ch).await;
    }
    assert_eq!(mgr.channel_count().await, 1);
}

#[tokio::test]
async fn test_unregister_all_channels() {
    let mgr = ChannelManager::new();
    for i in 0..10 {
        mgr.register(Arc::new(StubChannel::new(&format!("ch-{}", i))))
            .await
            .unwrap();
    }
    assert_eq!(mgr.channel_count().await, 10);

    for i in 0..10 {
        assert!(mgr.unregister(&format!("ch-{}", i)).await);
    }
    assert_eq!(mgr.channel_count().await, 0);
}

// === Send to channel edge cases ===

#[tokio::test]
async fn test_send_to_channel_unicode_content() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("web"));
    mgr.register(ch.clone()).await.unwrap();

    mgr.send_to_channel("web", "chat-1", "你好世界 🌍")
        .await
        .unwrap();
    assert_eq!(ch.sent_messages()[0], "你好世界 🌍");
}

#[tokio::test]
async fn test_send_to_channel_large_content() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("web"));
    mgr.register(ch.clone()).await.unwrap();

    let large = "x".repeat(1_000_000);
    mgr.send_to_channel("web", "chat-1", &large).await.unwrap();
    assert_eq!(ch.sent_messages()[0].len(), 1_000_000);
}

// === Channel status ===

#[tokio::test]
async fn test_channel_status_after_start() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("running-ch"));
    mgr.register(ch.clone()).await.unwrap();

    let mgr_arc = Arc::new(mgr);
    mgr_arc.start_all().await.unwrap();

    let status = mgr_arc.get_status().await;
    assert!(status.contains_key("running-ch"));
    assert!(status["running-ch"].running);
}

// === Channel names ===

#[tokio::test]
async fn test_channel_names_ordering() {
    let mgr = ChannelManager::new();
    mgr.register(Arc::new(StubChannel::new("z-channel")))
        .await
        .unwrap();
    mgr.register(Arc::new(StubChannel::new("a-channel")))
        .await
        .unwrap();
    mgr.register(Arc::new(StubChannel::new("m-channel")))
        .await
        .unwrap();

    let mut names = mgr.channel_names().await;
    names.sort();
    assert_eq!(names, vec!["a-channel", "m-channel", "z-channel"]);
}

// === Default impl ===

#[tokio::test]
async fn test_manager_default() {
    let mgr = ChannelManager::default();
    assert_eq!(mgr.channel_count().await, 0);
}

// === Internal channel check ===

#[test]
fn test_is_internal_channel_all_types() {
    assert!(is_internal_channel("cli"));
    assert!(is_internal_channel("system"));
    assert!(is_internal_channel("subagent"));
    assert!(!is_internal_channel("web"));
    assert!(!is_internal_channel("rpc"));
    assert!(!is_internal_channel("websocket"));
    assert!(!is_internal_channel("telegram"));
    assert!(!is_internal_channel(""));
}

// === Concurrent dispatch ===

#[tokio::test]
async fn test_concurrent_dispatch_outbound() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(StubChannel::new("concurrent"));
    mgr.register(ch.clone()).await.unwrap();

    let mut handles = vec![];
    for i in 0..10 {
        let mgr_clone = Arc::clone(&mgr);
        handles.push(tokio::spawn(async move {
            let msg = OutboundMessage {
                channel: "concurrent".to_string(),
                chat_id: format!("c{}", i),
                content: format!("msg {}", i),
                message_type: String::new(),
                meta: Default::default(),
            };
            mgr_clone.dispatch_outbound(msg).await.unwrap();
        }));
    }

    for h in handles {
        h.await.unwrap();
    }

    assert_eq!(ch.sent_messages().len(), 10);
}

// === FailingStubChannel for testing send errors ===

struct FailingStubChannel {
    name: String,
}

impl FailingStubChannel {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
        }
    }
}

#[async_trait]
impl Channel for FailingStubChannel {
    fn name(&self) -> &str {
        &self.name
    }
    async fn start(&self) -> Result<()> {
        Ok(())
    }
    async fn stop(&self) -> Result<()> {
        Ok(())
    }
    async fn send(&self, _msg: OutboundMessage) -> Result<()> {
        Err(NemesisError::Channel("send always fails".to_string()))
    }
}

/// 派发阻塞至放行、放行后失败的桩（BUG-20261228-094：确定性复现「派发
/// 在飞行中 + stop_all 落在其间」的入箱 TOCTOU 窗口——显式通知门控，
/// 无时序依赖）。
struct BlockingFailChannel {
    name: String,
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl BlockingFailChannel {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            entered: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        }
    }
}

#[async_trait]
impl Channel for BlockingFailChannel {
    fn name(&self) -> &str {
        &self.name
    }
    async fn start(&self) -> Result<()> {
        Ok(())
    }
    async fn stop(&self) -> Result<()> {
        Ok(())
    }
    async fn send(&self, _msg: OutboundMessage) -> Result<()> {
        self.entered.notify_one();
        self.release.notified().await;
        Err(NemesisError::Channel(
            "send fails after in-flight block".to_string(),
        ))
    }
}

// === Channel that fails to start ===

struct FailStartChannel {
    name: String,
}

impl FailStartChannel {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
        }
    }
}

#[async_trait]
impl Channel for FailStartChannel {
    fn name(&self) -> &str {
        &self.name
    }
    fn is_running(&self) -> bool {
        false
    }
    async fn start(&self) -> Result<()> {
        Err(NemesisError::Channel("start failed".to_string()))
    }
    async fn stop(&self) -> Result<()> {
        Ok(())
    }
    async fn send(&self, _msg: OutboundMessage) -> Result<()> {
        Ok(())
    }
}

// === Slow channel for timeout tests ===

#[allow(dead_code)]
struct SlowChannel {
    name: String,
    /// 每条 send 的固定耗时（timeout/deadline 类测试的时钟预算锚；
    /// `new()` 保持历史 100ms 语义，更长预算走 `with_per_send`）。
    per_send: std::time::Duration,
    sent: Arc<parking_lot::RwLock<Vec<String>>>,
}

#[allow(dead_code)]
impl SlowChannel {
    fn new(name: &str) -> Self {
        Self::with_per_send(name, std::time::Duration::from_millis(100))
    }

    fn with_per_send(name: &str, per_send: std::time::Duration) -> Self {
        Self {
            name: name.to_string(),
            per_send,
            sent: Arc::new(parking_lot::RwLock::new(Vec::new())),
        }
    }

    fn sent_messages(&self) -> Vec<String> {
        self.sent.read().clone()
    }
}

#[async_trait]
impl Channel for SlowChannel {
    fn name(&self) -> &str {
        &self.name
    }
    async fn start(&self) -> Result<()> {
        Ok(())
    }
    async fn stop(&self) -> Result<()> {
        Ok(())
    }
    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        tokio::time::sleep(self.per_send).await;
        self.sent.write().push(msg.content);
        Ok(())
    }
}

// === Tests for start_all with failing channel ===

#[tokio::test]
async fn test_start_all_with_failing_channel_continues() {
    let mgr = Arc::new(ChannelManager::new());
    let good_ch = Arc::new(StubChannel::new("good"));
    let _fail_ch = Arc::new(FailStartChannel::new("fail"));

    mgr.register(good_ch.clone()).await.unwrap();
    mgr.register(Arc::new(FailStartChannel::new("fail")))
        .await
        .unwrap();

    // start_all should continue even if one channel fails
    mgr.start_all().await.unwrap();

    // Good channel should still be started
    assert!(good_ch.is_started());
}

#[tokio::test]
async fn test_stop_all_with_failing_channel_continues() {
    let mgr = Arc::new(ChannelManager::new());
    let good_ch = Arc::new(StubChannel::new("good"));

    mgr.register(good_ch.clone()).await.unwrap();

    mgr.start_all().await.unwrap();
    assert!(good_ch.is_started());

    mgr.stop_all().await.unwrap();
    assert!(!good_ch.is_started());
}

// === Tests for init_channels with web config ===

#[tokio::test]
async fn test_init_channels_with_web() {
    let mgr = ChannelManager::new();
    let (tx, _) = broadcast::channel::<InboundMessage>(256);

    let mut config = ChannelInitConfig::default();
    config.web = Some(crate::web::WebChannelConfig::default());

    mgr.init_channels(&config, tx).await.unwrap();
    assert!(mgr.get("web").await.is_some());
    assert_eq!(mgr.channel_count().await, 1);
}

#[cfg(feature = "websocket")]
#[tokio::test]
async fn test_init_channels_with_websocket() {
    let mgr = ChannelManager::new();
    let (tx, _) = broadcast::channel::<InboundMessage>(256);

    let mut config = ChannelInitConfig::default();
    config.websocket = Some(crate::websocket::WebSocketChannelConfig {
        host: "127.0.0.1".to_string(),
        port: 0,
        ..Default::default()
    });

    mgr.init_channels(&config, tx).await.unwrap();
    assert!(mgr.get("websocket").await.is_some());
    assert_eq!(mgr.channel_count().await, 1);
}

#[tokio::test]
async fn test_init_channels_empty_config() {
    let mgr = ChannelManager::new();
    let (tx, _) = broadcast::channel::<InboundMessage>(256);

    let config = ChannelInitConfig::default();
    mgr.init_channels(&config, tx).await.unwrap();
    assert_eq!(mgr.channel_count().await, 0);
}

#[tokio::test]
async fn test_init_channels_web_and_websocket() {
    let mgr = ChannelManager::new();
    let (tx, _) = broadcast::channel::<InboundMessage>(256);

    let mut config = ChannelInitConfig::default();
    config.web = Some(crate::web::WebChannelConfig::default());
    #[cfg(feature = "websocket")]
    {
        config.websocket = Some(crate::websocket::WebSocketChannelConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            ..Default::default()
        });
    }

    mgr.init_channels(&config, tx).await.unwrap();
    assert!(mgr.get("web").await.is_some());
    #[cfg(feature = "websocket")]
    {
        assert!(mgr.get("websocket").await.is_some());
        assert_eq!(mgr.channel_count().await, 2);
    }
    #[cfg(not(feature = "websocket"))]
    assert_eq!(mgr.channel_count().await, 1);
}

// === ChannelSyncConfig edge cases ===

#[test]
fn test_channel_sync_config_default() {
    let config = ChannelSyncConfig::default();
    assert!(config.targets.is_empty());
}

#[test]
fn test_channel_sync_config_with_targets() {
    let mut config = ChannelSyncConfig::default();
    config
        .targets
        .insert("a".to_string(), vec!["b".to_string(), "c".to_string()]);
    assert_eq!(config.targets.len(), 1);
    assert_eq!(config.targets["a"].len(), 2);
}

// === ChannelStatus serialization ===

#[test]
fn test_channel_status_serialize() {
    let status = ChannelStatus {
        enabled: true,
        running: false,
    };
    let json = serde_json::to_string(&status).unwrap();
    assert!(json.contains("\"enabled\":true"));
    assert!(json.contains("\"running\":false"));
}

#[test]
fn test_channel_status_deserialize() {
    let json = r#"{"enabled":true,"running":false}"#;
    let status: ChannelStatus = serde_json::from_str(json).unwrap();
    assert!(status.enabled);
    assert!(!status.running);
}

#[test]
fn test_channel_status_roundtrip() {
    let status = ChannelStatus {
        enabled: false,
        running: true,
    };
    let json = serde_json::to_string(&status).unwrap();
    let deserialized: ChannelStatus = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.enabled, status.enabled);
    assert_eq!(deserialized.running, status.running);
}

// === ManagerMetrics default ===

#[test]
fn test_manager_metrics_default() {
    let metrics = ManagerMetrics::default();
    assert_eq!(
        metrics
            .dispatched
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(
        metrics
            .dropped_not_found
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(
        metrics
            .dropped_filtered
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(
        metrics
            .dropped_internal
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(
        metrics
            .send_errors
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

// === Dispatch loop with allowed channels ===

#[tokio::test]
async fn test_dispatch_loop_with_allowed_filter() {
    let mgr = Arc::new(ChannelManager::with_allowed_channels(vec![
        "ok".to_string(),
    ]));
    let ch = Arc::new(StubChannel::new("ok"));
    mgr.register(ch.clone()).await.unwrap();

    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    // Allowed channel should be dispatched
    let msg1 = OutboundMessage {
        channel: "ok".to_string(),
        chat_id: "c1".to_string(),
        content: "allowed".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    tx.send(msg1).await.unwrap();

    // Filtered channel should be dropped
    let msg2 = OutboundMessage {
        channel: "blocked".to_string(),
        chat_id: "c1".to_string(),
        content: "filtered".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    tx.send(msg2).await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(ch.sent_messages().len(), 1);
    assert_eq!(ch.sent_messages()[0], "allowed");
    assert_eq!(
        mgr.metrics()
            .dropped_filtered
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    drop(tx);
}

// === Dispatch loop with send error ===

#[tokio::test]
async fn test_dispatch_loop_with_send_error() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FailingStubChannel::new("fail"));
    mgr.register(ch).await.unwrap();

    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    let msg = OutboundMessage {
        channel: "fail".to_string(),
        chat_id: "c1".to_string(),
        content: "will fail".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    tx.send(msg).await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(
        mgr.metrics()
            .send_errors
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    drop(tx);
}

// === Dispatch loop with missing channel ===

#[tokio::test]
async fn test_dispatch_loop_missing_channel() {
    let mgr = Arc::new(ChannelManager::new());
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    let msg = OutboundMessage {
        channel: "nonexistent".to_string(),
        chat_id: "c1".to_string(),
        content: "lost".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    tx.send(msg).await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(
        mgr.metrics()
            .dropped_not_found
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    drop(tx);
}

// === Setup sync targets mixed valid and invalid ===

#[tokio::test]
async fn test_setup_sync_targets_mixed_valid_invalid() {
    let mgr = ChannelManager::new();
    mgr.register(Arc::new(StubChannel::new("a"))).await.unwrap();
    mgr.register(Arc::new(StubChannel::new("b"))).await.unwrap();
    // "c" NOT registered

    let mut config = ChannelSyncConfig::default();
    config
        .targets
        .insert("a".to_string(), vec!["b".to_string(), "c".to_string()]);

    mgr.setup_sync_targets(&config).await;

    let targets = mgr.get_sync_targets("a").await;
    assert_eq!(targets.len(), 1);
    assert!(targets.contains(&"b".to_string()));
    assert!(!targets.contains(&"c".to_string())); // nonexistent target skipped
}

// === Register, unregister, re-register ===

#[tokio::test]
async fn test_unregister_and_reregister() {
    let mgr = ChannelManager::new();
    let ch1 = Arc::new(StubChannel::new("ch"));
    mgr.register(ch1).await.unwrap();
    assert_eq!(mgr.channel_count().await, 1);

    mgr.unregister("ch").await;
    assert_eq!(mgr.channel_count().await, 0);

    let ch2 = Arc::new(StubChannel::new("ch"));
    mgr.register(ch2).await.unwrap();
    assert_eq!(mgr.channel_count().await, 1);
    assert!(mgr.get("ch").await.is_some());
}

// === Dispatch loop processes multiple channels ===

#[tokio::test]
async fn test_dispatch_loop_routes_to_correct_channel() {
    let mgr = Arc::new(ChannelManager::new());
    let ch_a = Arc::new(StubChannel::new("a"));
    let ch_b = Arc::new(StubChannel::new("b"));
    mgr.register(ch_a.clone()).await.unwrap();
    mgr.register(ch_b.clone()).await.unwrap();

    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    tx.send(OutboundMessage {
        channel: "a".to_string(),
        chat_id: "c1".to_string(),
        content: "for A".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    })
    .await
    .unwrap();

    tx.send(OutboundMessage {
        channel: "b".to_string(),
        chat_id: "c2".to_string(),
        content: "for B".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    })
    .await
    .unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(ch_a.sent_messages(), vec!["for A"]);
    assert_eq!(ch_b.sent_messages(), vec!["for B"]);
    drop(tx);
}

// === ChannelInitConfig debug ===

#[test]
fn test_channel_init_config_debug() {
    let config = ChannelInitConfig::default();
    let debug_str = format!("{:?}", config);
    assert!(debug_str.contains("ChannelInitConfig") || debug_str.contains("web"));
}

// === get_status returns running state ===

#[tokio::test]
async fn test_get_status_running_state() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(StubChannel::new("test"));
    mgr.register(ch.clone()).await.unwrap();

    // Before start: not running
    let status = mgr.get_status().await;
    assert!(!status["test"].running);

    // After start: running
    mgr.start_all().await.unwrap();
    let status = mgr.get_status().await;
    assert!(status["test"].running);

    // After stop: not running
    mgr.stop_all().await.unwrap();
    let status = mgr.get_status().await;
    assert!(!status["test"].running);
}

// === Outbound sender cloning ===

#[tokio::test]
async fn test_outbound_sender_clones() {
    let mgr = Arc::new(ChannelManager::new());
    let tx1 = mgr.outbound_sender();
    let tx2 = mgr.outbound_sender();

    // Both should be usable
    assert!(!tx1.is_closed());
    assert!(!tx2.is_closed());
}

// === Metrics after multiple operations ===

#[tokio::test]
async fn test_metrics_comprehensive() {
    let mgr = ChannelManager::new();
    let ch = Arc::new(StubChannel::new("ok"));
    mgr.register(ch).await.unwrap();

    // Dispatch successful
    mgr.dispatch_outbound(OutboundMessage {
        channel: "ok".to_string(),
        chat_id: "c1".to_string(),
        content: "ok".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    })
    .await
    .unwrap();

    // Dispatch to missing channel
    let _ = mgr
        .dispatch_outbound(OutboundMessage {
            channel: "missing".to_string(),
            chat_id: "c1".to_string(),
            content: "lost".to_string(),
            message_type: String::new(),
            meta: Default::default(),
        })
        .await;

    assert_eq!(
        mgr.metrics()
            .dispatched
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        mgr.metrics()
            .dropped_not_found
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

// === Setup sync targets replaces existing config ===

#[tokio::test]
async fn test_setup_sync_targets_replaces() {
    let mgr = ChannelManager::new();
    mgr.register(Arc::new(StubChannel::new("a"))).await.unwrap();
    mgr.register(Arc::new(StubChannel::new("b"))).await.unwrap();
    mgr.register(Arc::new(StubChannel::new("c"))).await.unwrap();

    // First config: a -> b
    let mut config1 = ChannelSyncConfig::default();
    config1
        .targets
        .insert("a".to_string(), vec!["b".to_string()]);
    mgr.setup_sync_targets(&config1).await;
    assert_eq!(mgr.get_sync_targets("a").await, vec!["b"]);

    // Replace with: a -> c
    let mut config2 = ChannelSyncConfig::default();
    config2
        .targets
        .insert("a".to_string(), vec!["c".to_string()]);
    mgr.setup_sync_targets(&config2).await;
    assert_eq!(mgr.get_sync_targets("a").await, vec!["c"]);
}

// ===========================================================================
// 补测：init_channels 全通道块（default + feature-gated，两臂：
// 有效配置注册成功 / 无效配置 Err 跳过）、dispatch loop shutdown-flag break、
// stop_all 错误续行、setup_sync_targets add 错误跳过
// ===========================================================================

/// 填充所有已启用 feature 的通道配置（有效值）。
/// 未启用的 feature 块被 cfg 掉，测试在 default / all-features 两种闸门下都成立。
fn w4c_valid_init_config() -> ChannelInitConfig {
    let mut cfg = ChannelInitConfig::default();

    #[cfg(feature = "telegram")]
    {
        cfg.telegram = Some(crate::telegram::TelegramConfig {
            token: "tg-token".to_string(),
            ..Default::default()
        });
    }
    #[cfg(feature = "discord")]
    {
        cfg.discord = Some(crate::discord::DiscordConfig {
            token: "dc-token".to_string(),
            ..Default::default()
        });
    }
    #[cfg(feature = "slack")]
    {
        cfg.slack = Some(crate::slack::SlackConfig {
            bot_token: "xoxb-t".to_string(),
            app_token: "xapp-t".to_string(),
            allow_from: vec![],
        });
    }
    #[cfg(feature = "whatsapp")]
    {
        cfg.whatsapp = Some(crate::whatsapp::WhatsAppConfig {
            bridge_url: "http://127.0.0.1:1/bridge".to_string(),
            api_key: None,
            proxy: None,
            allow_from: vec![],
        });
    }
    #[cfg(feature = "feishu")]
    {
        cfg.feishu = Some(crate::feishu::FeishuConfig {
            app_id: "app".to_string(),
            app_secret: "sec".to_string(),
            verification_token: "vt".to_string(),
            encrypt_key: "ek".to_string(),
            allow_from: vec![],
            api_base: String::new(),
        });
    }
    #[cfg(feature = "dingtalk")]
    {
        cfg.dingtalk = Some(crate::dingtalk::DingTalkConfig {
            client_id: "cid".to_string(),
            client_secret: "csec".to_string(),
            allow_from: vec![],
        });
    }
    #[cfg(feature = "wechat")]
    {
        cfg.wechat = Some(crate::wechat::WeChatConfig {
            token: "wx-token".to_string(),
            ..Default::default()
        });
    }
    #[cfg(feature = "tencent")]
    {
        cfg.qq = Some(crate::qq::QQConfig {
            app_id: "qqid".to_string(),
            app_secret: "qqsec".to_string(),
            ..Default::default()
        });
    }
    #[cfg(feature = "email")]
    {
        cfg.email = Some(crate::email::EmailConfig {
            imap_host: "imap.example.com".to_string(),
            smtp_host: "smtp.example.com".to_string(),
            imap_username: "u".to_string(),
            imap_password: "p".to_string(),
            ..Default::default()
        });
    }
    #[cfg(feature = "matrix")]
    {
        cfg.matrix = Some(crate::matrix::MatrixConfig {
            homeserver: "https://matrix.example.com".to_string(),
            user_id: "@bot:example.com".to_string(),
            access_token: "mt".to_string(),
            room_id: None,
            allow_from: vec![],
        });
    }
    #[cfg(feature = "irc")]
    {
        cfg.irc = Some(crate::irc::IRCConfig {
            server: "irc.example.com".to_string(),
            nick: "nem".to_string(),
            channel: "#test".to_string(),
            // BUG-20261221-047：构造期拒绝幻影 TLS，明文显式 false。
            use_tls: false,
            ..Default::default()
        });
    }
    #[cfg(feature = "signal")]
    {
        cfg.signal = Some(crate::signal::SignalConfig {
            api_url: "http://127.0.0.1:1".to_string(),
            phone_number: "+10000000000".to_string(),
            allow_from: vec![],
        });
    }
    #[cfg(feature = "mastodon")]
    {
        cfg.mastodon = Some(crate::mastodon::MastodonConfig {
            server: "https://mastodon.example.com".to_string(),
            access_token: "mdt".to_string(),
            allow_from: vec![],
        });
    }
    #[cfg(feature = "bluesky")]
    {
        cfg.bluesky = Some(crate::bluesky::BlueskyConfig {
            server: "https://bsky.example.com".to_string(),
            handle: "nem.example.com".to_string(),
            password: "bp".to_string(),
            did: None,
            poll_interval: 10,
            allow_from: vec![],
        });
    }
    #[cfg(feature = "onebot")]
    {
        cfg.onebot = Some(crate::onebot::OneBotConfig {
            ws_url: "ws://127.0.0.1:1/ws".to_string(),
            access_token: None,
            reconnect_interval: 5,
            group_trigger_prefix: vec![],
            allow_from: vec![],
        });
    }

    // 平台通道（feature 门控）
    #[cfg(feature = "line")]
    {
        cfg.line = Some(crate::line::LineConfig {
            channel_access_token: "lt".to_string(),
            channel_secret: "ls".to_string(),
            webhook_port: 0,
            webhook_host: "0.0.0.0".to_string(),
            webhook_path: "/webhook/line".to_string(),
            allow_from: vec![],
        });
    }
    #[cfg(feature = "external")]
    {
        cfg.external = Some(crate::external::ExternalConfig {
            input_exe: "nonexistent-input.exe".to_string(),
            output_exe: "nonexistent-output.exe".to_string(),
            chat_id: "external".to_string(),
            sync_to: vec![],
            allow_from: vec![],
            working_dir: None,
        });
    }
    #[cfg(feature = "maixcam")]
    {
        cfg.maixcam = Some(crate::maixcam::MaixCamConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            allow_from: vec![],
        });
    }
    cfg.web = Some(crate::web::WebChannelConfig::default());
    #[cfg(feature = "websocket")]
    {
        cfg.websocket = Some(crate::websocket::WebSocketChannelConfig::default());
    }

    cfg
}

#[tokio::test]
async fn test_w4c_init_channels_valid_configs_register_all() {
    let mgr = ChannelManager::new();
    let (bus, _rx) = tokio::sync::broadcast::channel(16);
    let cfg = w4c_valid_init_config();

    // init_channels 只构造+注册，不 start —— 不监听端口、不连远端
    mgr.init_channels(&cfg, bus).await.unwrap();

    let expected: Vec<&str> = vec![
        #[cfg(feature = "telegram")]
        "telegram",
        #[cfg(feature = "discord")]
        "discord",
        #[cfg(feature = "slack")]
        "slack",
        #[cfg(feature = "whatsapp")]
        "whatsapp",
        #[cfg(feature = "feishu")]
        "feishu",
        #[cfg(feature = "dingtalk")]
        "dingtalk",
        #[cfg(feature = "wechat")]
        "wechat",
        #[cfg(feature = "tencent")]
        "qq",
        #[cfg(feature = "email")]
        "email",
        #[cfg(feature = "matrix")]
        "matrix",
        #[cfg(feature = "irc")]
        "irc",
        #[cfg(feature = "signal")]
        "signal",
        #[cfg(feature = "mastodon")]
        "mastodon",
        #[cfg(feature = "bluesky")]
        "bluesky",
        #[cfg(feature = "onebot")]
        "onebot",
        #[cfg(feature = "line")]
        "line",
        #[cfg(feature = "external")]
        "external",
        #[cfg(feature = "maixcam")]
        "maixcam",
        "web",
        #[cfg(feature = "websocket")]
        "websocket",
    ];

    assert_eq!(mgr.channel_count().await, expected.len());
    for name in &expected {
        assert!(
            mgr.get(name).await.is_some(),
            "channel '{}' should be registered after init_channels",
            name
        );
    }
}

/// 无效配置（必填字段为空）→ 各通道 Err 臂：记日志、不注册、init_channels 整体仍 Ok。
#[tokio::test]
async fn test_w4c_init_channels_invalid_configs_skip_registration() {
    let mgr = ChannelManager::new();
    let (bus, _rx) = tokio::sync::broadcast::channel(16);
    let cfg = ChannelInitConfig {
        #[cfg(feature = "telegram")]
        telegram: Some(crate::telegram::TelegramConfig::default()),
        #[cfg(feature = "discord")]
        discord: Some(crate::discord::DiscordConfig::default()),
        #[cfg(feature = "slack")]
        slack: Some(crate::slack::SlackConfig {
            bot_token: String::new(),
            app_token: String::new(),
            allow_from: vec![],
        }),
        #[cfg(feature = "mattermost")]
        mattermost: Some(crate::mattermost::MattermostConfig {
            base_url: String::new(),
            bot_token: String::new(),
            allow_from: vec![],
            channels: vec![],
        }),
        #[cfg(feature = "whatsapp")]
        whatsapp: Some(crate::whatsapp::WhatsAppConfig {
            bridge_url: String::new(),
            api_key: None,
            proxy: None,
            allow_from: vec![],
        }),
        #[cfg(feature = "feishu")]
        feishu: Some(crate::feishu::FeishuConfig {
            app_id: String::new(),
            app_secret: String::new(),
            verification_token: String::new(),
            encrypt_key: String::new(),
            allow_from: vec![],
            api_base: String::new(),
        }),
        #[cfg(feature = "dingtalk")]
        dingtalk: Some(crate::dingtalk::DingTalkConfig {
            client_id: String::new(),
            client_secret: String::new(),
            allow_from: vec![],
        }),
        // wecom：全空配置 → new() Err 臂（webhook_url 与 encoding_aes_key 均缺）
        #[cfg(feature = "wecom")]
        wecom: Some(crate::wecom::WeComConfig::default()),
        #[cfg(feature = "wechat")]
        wechat: Some(crate::wechat::WeChatConfig {
            token: String::new(),
            ..Default::default()
        }),
        #[cfg(feature = "tencent")]
        qq: Some(crate::qq::QQConfig::default()),
        #[cfg(feature = "email")]
        email: Some(crate::email::EmailConfig::default()),
        #[cfg(feature = "matrix")]
        matrix: Some(crate::matrix::MatrixConfig {
            homeserver: String::new(),
            user_id: String::new(),
            access_token: String::new(),
            room_id: None,
            allow_from: vec![],
        }),
        #[cfg(feature = "irc")]
        irc: Some(crate::irc::IRCConfig::default()),
        #[cfg(feature = "signal")]
        signal: Some(crate::signal::SignalConfig {
            api_url: String::new(),
            phone_number: String::new(),
            allow_from: vec![],
        }),
        #[cfg(feature = "mastodon")]
        mastodon: Some(crate::mastodon::MastodonConfig {
            server: String::new(),
            access_token: String::new(),
            allow_from: vec![],
        }),
        #[cfg(feature = "bluesky")]
        bluesky: Some(crate::bluesky::BlueskyConfig {
            server: String::new(),
            handle: String::new(),
            password: String::new(),
            did: None,
            poll_interval: 0,
            allow_from: vec![],
        }),
        // nostr：空 relays + 空私钥 → Err 臂（记日志、不注册）。
        #[cfg(feature = "nostr")]
        nostr: Some(crate::nostr::NostrConfig {
            relays: vec![],
            private_key: String::new(),
            allow_from: vec![],
            reconnect_secs: 0,
        }),
        #[cfg(feature = "onebot")]
        onebot: Some(crate::onebot::OneBotConfig {
            ws_url: String::new(),
            access_token: None,
            reconnect_interval: 0,
            group_trigger_prefix: vec![],
            allow_from: vec![],
        }),
        // line 空 token → Err；external 空 exe → Err；maixcam/web/websocket 无 Err 臂
        #[cfg(feature = "line")]
        line: Some(crate::line::LineConfig {
            channel_access_token: String::new(),
            channel_secret: String::new(),
            webhook_port: 0,
            webhook_host: "0.0.0.0".to_string(),
            webhook_path: "/webhook/line".to_string(),
            allow_from: vec![],
        }),
        #[cfg(feature = "external")]
        external: Some(crate::external::ExternalConfig {
            input_exe: String::new(),
            output_exe: String::new(),
            chat_id: String::new(),
            sync_to: vec![],
            allow_from: vec![],
            working_dir: None,
        }),
        // maixcam/web/websocket 构造无校验 → 必注册（各 1 个）
        #[cfg(feature = "maixcam")]
        maixcam: Some(crate::maixcam::MaixCamConfig {
            host: "127.0.0.1".to_string(),
            port: 0,
            allow_from: vec![],
        }),
        web: Some(crate::web::WebChannelConfig::default()),
        #[cfg(feature = "websocket")]
        websocket: Some(crate::websocket::WebSocketChannelConfig::default()),
        web_server_ops: None,
        // desktoppet：false=不装配（构造无校验臂不在本测试面，同 web_server_ops 形态）
        #[cfg(feature = "desktoppet")]
        desktoppet: false,
        // mqtt：default() 的 broker_host 为空 → Err 臂（记日志不注册，计数不变）
        #[cfg(feature = "mqtt")]
        mqtt: Some(crate::mqtt::MqttChannelConfig::default()),
    };

    let result = mgr.init_channels(&cfg, bus).await;
    assert!(result.is_ok(), "init_channels must not fail on bad configs");

    // 无校验构造的通道（maixcam/web/websocket）必注册；line/external 因校验失败被跳过
    let expected_count =
        1 + cfg!(feature = "maixcam") as usize + cfg!(feature = "websocket") as usize;
    assert_eq!(mgr.channel_count().await, expected_count);
    #[cfg(feature = "maixcam")]
    assert!(mgr.get("maixcam").await.is_some());
    assert!(mgr.get("web").await.is_some());
    #[cfg(feature = "websocket")]
    assert!(mgr.get("websocket").await.is_some());
    #[cfg(feature = "desktoppet")]
    assert!(mgr.get("desktoppet").await.is_none());
    // 其余全部因校验失败被跳过
    #[cfg(feature = "telegram")]
    assert!(mgr.get("telegram").await.is_none());
    #[cfg(feature = "discord")]
    assert!(mgr.get("discord").await.is_none());
    #[cfg(feature = "tencent")]
    assert!(mgr.get("qq").await.is_none());
    #[cfg(feature = "line")]
    assert!(mgr.get("line").await.is_none());
    #[cfg(feature = "external")]
    assert!(mgr.get("external").await.is_none());
    #[cfg(feature = "mqtt")]
    assert!(mgr.get("mqtt").await.is_none());
}

#[tokio::test]
async fn test_w4c_dispatch_loop_breaks_after_shutdown_flag() {
    // stop_all() 置 shutdown 标志后：队列积压先 bounded 冲刷补发
    // 冲刷毕循环退出——其后到达的消息不再派发
    // （sender 克隆存活也不处理，原 W4C 不变量保留）。
    let mgr = std::sync::Arc::new(ChannelManager::new());
    let stub = std::sync::Arc::new(StubChannel::new("stub"));
    mgr.register(stub.clone()).await.unwrap();
    mgr.start_dispatch_loop().unwrap();

    let tx = mgr.outbound_sender();
    let m1 = OutboundMessage::new("stub", "c1", "one");
    tx.send(m1).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(stub.sent_messages().len(), 1);

    // 置 shutdown 标志（同时停止通道）
    mgr.stop_all().await.unwrap();

    // 旗标置位前后立即入队的消息属冲刷面：必须补发。
    tx.send(OutboundMessage::new("stub", "c2", "two"))
        .await
        .unwrap();
    tx.send(OutboundMessage::new("stub", "c3", "three"))
        .await
        .unwrap();
    let wait_flush = async {
        while stub.sent_messages().len() < 3 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), wait_flush)
        .await
        .expect("冲刷必须补发旗标置位时的队列积压");

    // 冲刷毕循环退出（Empty 即 break，亚毫秒级；rx 随任务 drop）：
    // 其后发送直接被拒——比睡等更强的退出证明。
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let m4 = OutboundMessage::new("stub", "c4", "four");
    assert!(
        tx.send(m4).await.is_err(),
        "冲刷毕循环必须退出（rx drop 后 send 必须失败）"
    );
    assert_eq!(
        stub.sent_messages(),
        vec!["one", "two", "three"],
        "循环冲刷毕退出后不得再派发新消息"
    );
}

/// BUG-20261119-209 契约钉：SHUTDOWN_FLUSH_SECS 必须 < gateway 残余任务
/// shielding（main.rs `shutdown_timeout(5s)`，真相源
/// nemesisbot/src/main.rs——nemesis-channels 不反向依赖 nemesisbot，
/// 5s 以字面量 + 注释锚定）。旧值 10s 的实际可用窗口由 teardown 尾巴
/// （快机 ≈0s）+ 5s shielding 隐式拼出 ≈5-6s：deadline 分支不可达 →
/// runtime 硬砍时任务被 drop（不是再 poll）→ 队列余额无声蒸发零痕迹，
/// 恰好复现 flush 注释宣称消灭的「无声蒸发」。改回 ≥5s 必须同时改
/// gateway shielding，两处一起动并重审本契约。
/// 断言放编译期（`const _: () = assert!`）：契约违反 = 编译失败，
/// 先于任何测试执行；保留测试壳让契约在测试清单可见。
#[test]
fn test_shutdown_flush_secs_below_gateway_shielding() {
    const _: () = assert!(
        SHUTDOWN_FLUSH_SECS < 5,
        "SHUTDOWN_FLUSH_SECS 必须 < gateway shielding 5s（main.rs \
         shutdown_timeout）——否则 deadline 分支在 runtime 硬砍前不可达，\
         停机 flush 余额蒸发零痕迹（BUG-20261119-209 契约）"
    );
}

/// send 每条睡固定时长的 stub（复用 SlowChannel + per_send）：确定性制造
/// 「冲刷需求总时长 > deadline」的截断形态（BUG-20261119-209 回归钉）。
/// BUG-20261119-209 回归钉：冲刷撞 deadline 必须有界退出 + 余额诚实计数。
/// 6 条消息 × 1.2s/条 = 7.2s 冲刷需求 > 4s deadline：flush 截断后循环
/// 退出（rx drop → send 拒绝），已投数 < 6，余额精确进
/// dropped_flush_deadline（metrics 可编程面，不再 trace-only）。
/// 时钟预算：截断路径退出上界 ≈ 4×per_send（主循环 1 条 + 冲刷 ≤3 条），
/// 裸「冲完再退」形态 = 6×per_send——等待窗口 8s ∈ (4.8s, 7.2s)×膨胀余量，
/// 对 CI 时钟抖动（<33%）鲁棒：截断形态必已退出，裸冲形态必仍在冲（红）。
#[tokio::test]
async fn test_shutdown_flush_deadline_truncates_and_counts() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(SlowChannel::with_per_send(
        "slow",
        std::time::Duration::from_millis(1200),
    ));
    mgr.register(ch.clone()).await.unwrap();
    mgr.start_dispatch_loop().unwrap();

    let tx = mgr.outbound_sender();
    for i in 0..6 {
        tx.send(OutboundMessage::new("slow", "c1", &format!("m{i}")))
            .await
            .unwrap();
    }

    // 置旗标：loop 在当前（或下一）send 完成后见旗标 → 冲刷撞 deadline。
    mgr.stop_all().await.unwrap();

    // 有界等待退出（窗口推导见测试头注释）。
    tokio::time::sleep(std::time::Duration::from_secs(SHUTDOWN_FLUSH_SECS + 4)).await;

    // deadline 截断形态：loop 必已退出（rx drop → send 拒）；
    // 裸「冲完队列再退」形态此刻仍在冲（7.2s > 8s 窗口边缘为膨胀域）→ 红。
    let probe = OutboundMessage::new("slow", "probe", "probe");
    assert!(
        tx.send(probe).await.is_err(),
        "冲刷必须在 deadline 处截断退出（裸冲完形态 = 常量未生效/契约破）"
    );

    // 截断事实 + 精确恒等式：已投数 < 6；余额清点全部进
    // dropped_flush_deadline 且 == 6 - 已投（probe 在退出后才发，不入计数）。
    let sent = ch.sent_messages().len();
    assert!(
        (1..6).contains(&sent),
        "deadline 截断形态：已投数必须有界（实测 {sent}）"
    );
    let dropped = mgr
        .metrics()
        .dropped_flush_deadline
        .load(std::sync::atomic::Ordering::Relaxed);
    assert_eq!(
        dropped as usize,
        6 - sent,
        "deadline 余额必须精确进 dropped_flush_deadline 计数器（dropped={dropped}, sent={sent}）"
    );
}

/// stop() 返回 Err 的通道：stop_all 记 error 日志后继续停其余通道。
struct W4cErrorStopChannel {
    base: crate::base::BaseChannel,
    stopped: std::sync::Arc<parking_lot::RwLock<bool>>,
}

#[async_trait]
impl Channel for W4cErrorStopChannel {
    fn name(&self) -> &str {
        self.base.name()
    }
    fn is_running(&self) -> bool {
        self.base.is_running()
    }
    async fn start(&self) -> Result<()> {
        self.base.set_running(true);
        Ok(())
    }
    async fn stop(&self) -> Result<()> {
        // 记录“被调过”然后返回 Err
        *self.stopped.write() = true;
        Err(NemesisError::Channel("stop always fails".to_string()))
    }
    async fn send(&self, _msg: OutboundMessage) -> Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn test_w4c_stop_all_continues_after_channel_stop_error() {
    let mgr = ChannelManager::new();
    let stopped_flag = std::sync::Arc::new(parking_lot::RwLock::new(false));
    let err_ch = std::sync::Arc::new(W4cErrorStopChannel {
        base: crate::base::BaseChannel::new("err-stop"),
        stopped: stopped_flag.clone(),
    });
    let ok_ch = std::sync::Arc::new(StubChannel::new("after-err"));
    ok_ch.start().await.unwrap();

    mgr.register(err_ch).await.unwrap();
    mgr.register(ok_ch.clone()).await.unwrap();

    // stop_all 对 Err 只记日志，整体 Ok，且后续通道也被停掉
    mgr.stop_all().await.unwrap();
    assert!(
        *stopped_flag.read(),
        "error-stop channel's stop() must be called"
    );
    assert!(
        !ok_ch.is_started(),
        "channel after the error must still be stopped"
    );
}

/// add_sync_target 返回 Err 的源通道：setup_sync_targets 跳过该对并继续。
struct W4cRejectSyncChannel {
    base: crate::base::BaseChannel,
}

#[async_trait]
impl Channel for W4cRejectSyncChannel {
    fn name(&self) -> &str {
        self.base.name()
    }
    fn is_running(&self) -> bool {
        self.base.is_running()
    }
    async fn start(&self) -> Result<()> {
        self.base.set_running(true);
        Ok(())
    }
    async fn stop(&self) -> Result<()> {
        self.base.set_running(false);
        Ok(())
    }
    async fn send(&self, _msg: OutboundMessage) -> Result<()> {
        Ok(())
    }
    fn add_sync_target(&self, _name: &str, _channel: std::sync::Arc<dyn Channel>) -> Result<()> {
        Err(NemesisError::Channel("sync rejected".to_string()))
    }
}

#[tokio::test]
async fn test_w4c_setup_sync_targets_add_error_is_skipped() {
    let mgr = ChannelManager::new();
    let src = std::sync::Arc::new(W4cRejectSyncChannel {
        base: crate::base::BaseChannel::new("reject-src"),
    });
    let target = std::sync::Arc::new(StubChannel::new("tgt"));
    let good_src = std::sync::Arc::new(StubChannel::new("good-src"));
    let good_tgt = std::sync::Arc::new(StubChannel::new("good-tgt"));

    mgr.register(src).await.unwrap();
    mgr.register(target).await.unwrap();
    mgr.register(good_src).await.unwrap();
    mgr.register(good_tgt).await.unwrap();

    let mut targets = std::collections::HashMap::new();
    targets.insert("reject-src".to_string(), vec!["tgt".to_string()]);
    targets.insert("good-src".to_string(), vec!["good-tgt".to_string()]);
    let sync_cfg = ChannelSyncConfig { targets };

    mgr.setup_sync_targets(&sync_cfg).await;

    // 失败对不进 sync_targets 表；成功对进
    assert!(mgr.get_sync_targets("reject-src").await.is_empty());
    assert_eq!(
        mgr.get_sync_targets("good-src").await,
        vec!["good-tgt".to_string()]
    );
}

// ===========================================================================
// coverage: dispatch loop content_len tracing field +
// init_channels web_server_ops set_server arm
// ===========================================================================

fn s2_enable_tracing() {
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(std::io::sink)
        .try_init();
}

/// The non-internal outbound message debug! has `content_len` as a field
/// expression: it only evaluates with a subscriber active.
#[tokio::test]
async fn s2_dispatch_loop_non_internal_message_logs_content_len_field() {
    s2_enable_tracing();
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(StubChannel::new("s2-loop"));
    mgr.register(ch.clone()).await.unwrap();

    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    let msg = OutboundMessage {
        channel: "s2-loop".to_string(),
        chat_id: "c1".to_string(),
        content: "field coverage".to_string(),
        message_type: String::new(),
        meta: Default::default(),
    };
    tx.send(msg).await.unwrap();

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let sent = ch.sent_messages();
    assert!(sent.contains(&"field coverage".to_string()));

    drop(tx);
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
}

/// init_channels with `web_server_ops` set must call `ch.set_server(ops)`
/// (the Some arm of the web block).
#[tokio::test]
async fn s2_init_channels_web_with_server_ops_sets_server() {
    struct S2WebOps;
    impl crate::web::WebServerOps for S2WebOps {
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
            Vec::new()
        }
        fn start_server(&self) -> std::result::Result<(), String> {
            Ok(())
        }
        fn stop_server(&self) {}
    }

    let (bus, _rx) = tokio::sync::broadcast::channel::<InboundMessage>(16);
    let mgr = ChannelManager::new();
    let mut config = ChannelInitConfig::default();
    config.web = Some(crate::web::WebChannelConfig::default());
    config.web_server_ops = Some(Arc::new(S2WebOps));

    mgr.init_channels(&config, bus).await.unwrap();

    assert_eq!(mgr.channel_count().await, 1);
    assert!(
        mgr.get("web").await.is_some(),
        "web channel must be registered"
    );
}

// ===========================================================================
// sync_to 出站镜像集中触发（BUG-20261112-118）
//
// 此前出站镜像依赖各通道 send() 末尾自行调 sync_outbound——但 Channel
// trait 的 add_sync_target 默认是 Ok(()) 静默存根（24 通道仅 6 个
// override），setup_sync_targets 经 trait 调用在惰性通道上无效：
// manager 层 sync_targets 表即使登记成功，通道级 map 恒空 → send 侧
// 无扩散 → sync_to 配置（含模板默认 external.sync_to=["web"]）静默
// 断线。修复后出站镜像由 manager 在 dispatch_outbound 投递成功后按
// manager 层表集中扇出，不依赖通道 override。
// ===========================================================================

/// 惰性通道（不 override add_sync_target，trait 默认 Ok(()) 存根——
/// telegram/external 等真实形态）上，配置的 sync_to 必须经 manager
/// 集中触发完成出站镜像；镜像带发起方盖章 + web:broadcast 特例。
#[tokio::test]
async fn sync_to_config_fires_mirror_from_manager_despite_channel_stub() {
    let mgr = ChannelManager::new();
    let source = Arc::new(StubChannel::new("telegram"));
    let web = Arc::new(StubChannel::new("web"));
    mgr.register(Arc::clone(&source) as Arc<dyn Channel>)
        .await
        .unwrap();
    mgr.register(Arc::clone(&web) as Arc<dyn Channel>)
        .await
        .unwrap();

    // StubChannel 不 override add_sync_target → 通道级 wiring 落在默认
    // 存根上（无效）；manager 层表照常登记。
    let mut targets = HashMap::new();
    targets.insert("telegram".to_string(), vec!["web".to_string()]);
    mgr.setup_sync_targets(&ChannelSyncConfig { targets }).await;
    assert_eq!(
        mgr.get_sync_targets("telegram").await,
        vec!["web".to_string()],
        "manager-level sync table must register despite channel-level stub"
    );

    // 原始消息（无盖章）投递成功 → manager 集中扇出镜像。
    mgr.dispatch_outbound(OutboundMessage::new("telegram", "chat-1", "hello mirror"))
        .await
        .unwrap();

    let msgs = web.sent_full_messages();
    assert_eq!(
        msgs.len(),
        1,
        "mirror must fire from manager despite channel-level add_sync_target stub"
    );
    assert_eq!(msgs[0].content, "hello mirror");
    assert_eq!(msgs[0].chat_id, "web:broadcast");
    assert_eq!(msgs[0].meta.sync_via.as_deref(), Some("telegram"));
    // source 自身只收到原消息（不收自己发出的镜像）。
    assert_eq!(source.sent_messages().len(), 1);
    assert_eq!(source.sent_messages()[0], "hello mirror");
}

/// 镜像消息（sync_via 已盖章）经 manager 投递不再二次扩散——BUG-57
/// 回环防护语义随触发点迁移保持；无盖章消息照常镜像（守卫不误伤）。
#[tokio::test]
async fn sync_mirror_stamped_message_does_not_repropagate_via_manager() {
    let mgr = ChannelManager::new();
    let a = Arc::new(StubChannel::new("chan-a"));
    let b = Arc::new(StubChannel::new("chan-b"));
    mgr.register(Arc::clone(&a) as Arc<dyn Channel>)
        .await
        .unwrap();
    mgr.register(Arc::clone(&b) as Arc<dyn Channel>)
        .await
        .unwrap();

    let mut targets = HashMap::new();
    targets.insert("chan-a".to_string(), vec!["chan-b".to_string()]);
    mgr.setup_sync_targets(&ChannelSyncConfig { targets }).await;

    // 带 sync_via 标记的消息（来自别处的镜像）→ 守卫拦截二次扩散。
    let mut marked = OutboundMessage::new("chan-a", "c1", "from mirror");
    marked.meta.sync_via = Some("chan-z".to_string());
    mgr.dispatch_outbound(marked).await.unwrap();
    assert!(
        b.sent_messages().is_empty(),
        "marked message must not re-propagate through sync targets"
    );

    // 无标记消息照常镜像。
    mgr.dispatch_outbound(OutboundMessage::new("chan-a", "c1", "fresh outbound"))
        .await
        .unwrap();
    let msgs = b.sent_full_messages();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].content, "fresh outbound");
    assert_eq!(msgs[0].meta.sync_via.as_deref(), Some("chan-a"));
}

/// 互配 sync_to（A→B 且 B→A）经 manager 集中触发：镜像直投
/// target_ch.send 不回 manager，结构上无乒乓（每通道恰收一次）。
/// 原 BUG-57 回归锁复刻的通道内 in-send 形态已随修复删除，此处迁移到
/// 生产真实链路；驱动带 2s 超时——乒乓回归时此处超时红（不挂死进程）。
#[tokio::test]
async fn bug57_mutual_sync_via_manager_does_not_ping_pong() {
    let mgr = ChannelManager::new();
    let a = Arc::new(StubChannel::new("chan-a"));
    let b = Arc::new(StubChannel::new("chan-b"));
    mgr.register(Arc::clone(&a) as Arc<dyn Channel>)
        .await
        .unwrap();
    mgr.register(Arc::clone(&b) as Arc<dyn Channel>)
        .await
        .unwrap();

    let mut targets = HashMap::new();
    targets.insert("chan-a".to_string(), vec!["chan-b".to_string()]);
    targets.insert("chan-b".to_string(), vec!["chan-a".to_string()]);
    mgr.setup_sync_targets(&ChannelSyncConfig { targets }).await;

    let drive = mgr.dispatch_outbound(OutboundMessage::new("chan-a", "c1", "loop probe"));
    tokio::time::timeout(std::time::Duration::from_secs(2), drive)
        .await
        .expect("mutual sync must terminate (loop guard missing?)")
        .unwrap();

    // 各收一次即止：A 收原消息，B 收 A 盖章的镜像；B 的再镜像被守卫拦截
    //（镜像直投 send 不回 manager，结构上终止）。
    assert_eq!(a.sent_messages().len(), 1);
    assert_eq!(b.sent_messages().len(), 1);
    assert_eq!(
        b.sent_full_messages()[0].meta.sync_via.as_deref(),
        Some("chan-a")
    );
}

// —— 通道 send panic 隔离（BUG-20261116-039 回归钉）——

/// send 即 panic 的通道桩：模拟三方通道实现内的任意 panic
/// （毒化锁 unwrap / 越界 / 三方库解析炸），dispatch 环不得被炸掉。
struct PanickingChannel {
    name: String,
    started: Arc<parking_lot::RwLock<bool>>,
}

impl PanickingChannel {
    fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            started: Arc::new(parking_lot::RwLock::new(false)),
        }
    }
}

#[async_trait]
impl Channel for PanickingChannel {
    fn name(&self) -> &str {
        &self.name
    }

    fn is_running(&self) -> bool {
        *self.started.read()
    }

    async fn start(&self) -> Result<()> {
        *self.started.write() = true;
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        *self.started.write() = false;
        Ok(())
    }

    async fn send(&self, _msg: OutboundMessage) -> Result<()> {
        panic!("boom: simulated third-party channel panic");
    }
}

/// 单元钉：dispatch_outbound 对 panic 通道返回 Err（含 panicked 字样）
/// 而非 panic 穿透——错误进既有 send_errors 记账臂。
#[tokio::test]
async fn test_dispatch_outbound_survives_channel_panic() {
    let mgr = ChannelManager::new();
    mgr.register(Arc::new(PanickingChannel::new("boom")))
        .await
        .unwrap();

    let result = mgr
        .dispatch_outbound(OutboundMessage::new("boom", "chat-1", "trigger"))
        .await;
    let err = result.expect_err("panic 隔离必须映射为 Err");
    assert!(
        err.to_string().contains("panicked"),
        "错误串必须带 panicked 标记: {err}"
    );
    assert_eq!(
        mgr.metrics()
            .send_errors
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

/// 环存活钉：panic 通道之后同环继续投递——后续消息必须送达
/// 健康通道。旧形态（无隔离）dispatch loop task 随首个 panic 死亡，
/// mpsc 无接收者堆积，本测试在 good 通道断言处超时红。
#[tokio::test]
async fn test_dispatch_loop_survives_panic_and_delivers_next() {
    let mgr = Arc::new(ChannelManager::new());
    let boom = Arc::new(PanickingChannel::new("boom"));
    let good = Arc::new(StubChannel::new("good"));
    mgr.register(boom).await.unwrap();
    mgr.register(good.clone()).await.unwrap();
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    tx.send(OutboundMessage::new("boom", "chat-1", "first (panics)"))
        .await
        .unwrap();
    tx.send(OutboundMessage::new("good", "chat-1", "second (must land)"))
        .await
        .unwrap();

    let wait_delivered = async {
        while good.sent_messages().is_empty() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), wait_delivered)
        .await
        .expect("panic 后环必须存活并继续派发（good 通道未收到 = 环已死）");
    assert_eq!(good.sent_messages(), vec!["second (must land)"]);
}

// === B60 出站续投（档 1）===

/// 前 `fail_times` 次 send 失败、之后成功；记录全部成功送达的消息。
/// 续投重投链的确定性 mock（首拍失败 → 回插 → 次拍成功）。
struct FlakyThenOkChannel {
    name: String,
    fail_times: u32,
    calls: std::sync::atomic::AtomicU32,
    sent: Arc<parking_lot::RwLock<Vec<String>>>,
}

impl FlakyThenOkChannel {
    fn new(name: &str, fail_times: u32) -> Self {
        Self {
            name: name.to_string(),
            fail_times,
            calls: std::sync::atomic::AtomicU32::new(0),
            sent: Arc::new(parking_lot::RwLock::new(Vec::new())),
        }
    }

    fn sent_messages(&self) -> Vec<String> {
        self.sent.read().clone()
    }
}

#[async_trait]
impl Channel for FlakyThenOkChannel {
    fn name(&self) -> &str {
        &self.name
    }
    async fn start(&self) -> Result<()> {
        Ok(())
    }
    async fn stop(&self) -> Result<()> {
        Ok(())
    }
    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        let n = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if n < self.fail_times {
            Err(NemesisError::Channel(format!("flaky failure #{n}")))
        } else {
            self.sent.write().push(msg.content);
            Ok(())
        }
    }
}

/// 入箱 → 首档退避未到无事 → 越档首拍重投仍失败（回插键队首）→
/// 越档次拍成功出箱。直接驱动 outbox_tick（不经后台环，虚拟时钟
/// 逐步喂，断言全确定性）。
#[tokio::test(start_paused = true)]
async fn b60_outbox_flaky_retry_delivered() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FlakyThenOkChannel::new("flaky", 1));
    mgr.register(ch.clone()).await.unwrap();
    mgr.set_outbox_policy(OutboxPolicy {
        ttl_secs: 0,
        backoff_ladder_secs: vec![1],
        ..Default::default()
    });

    mgr.outbox_enqueue(OutboundMessage::new("flaky", "c1", "retry me"));
    assert_eq!(mgr.outbox_len(), 1);
    assert_eq!(
        mgr.metrics()
            .outbox_enqueued
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );

    // 首档（梯子 [1] → 入箱 + 1s）未到：tick 无事发生。
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 1);
    assert!(ch.sent_messages().is_empty());

    // 越过首档：首拍重投仍失败 → 回插键队首 + 退避 1s。
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 1);
    assert!(ch.sent_messages().is_empty());
    assert_eq!(
        mgr.metrics()
            .outbox_retry_delivered
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );

    // 次拍：成功出箱。
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 0);
    assert_eq!(ch.sent_messages(), vec!["retry me".to_string()]);
    assert_eq!(
        mgr.metrics()
            .outbox_retry_delivered
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

/// 续投次数耗尽诚实弃投：max_attempts=2 → 两拍重投全败 →
/// dropped_exhausted=1、箱清空、不再回插。
#[tokio::test(start_paused = true)]
async fn b60_outbox_exhausted_drops_after_budget() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FailingStubChannel::new("dead"));
    mgr.register(ch).await.unwrap();
    mgr.set_outbox_policy(OutboxPolicy {
        max_attempts: 2,
        ttl_secs: 0,
        backoff_ladder_secs: vec![1],
        ..Default::default()
    });

    mgr.outbox_enqueue(OutboundMessage::new("dead", "c1", "goner"));

    // 拍 1：失败 → attempts=1 < 2 → 回插。
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 1);
    assert_eq!(
        mgr.metrics()
            .outbox_dropped_exhausted
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );

    // 拍 2：失败 → attempts=2 >= 2 → 诚实弃投。
    tokio::time::advance(std::time::Duration::from_secs(1)).await;
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 0);
    assert_eq!(
        mgr.metrics()
            .outbox_dropped_exhausted
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

/// BUG-20261228-098 回归锁：荒谬梯子值（u64::MAX）不 panic——
/// effective_ladder 上界钳制（24h）兜底，两处裸 `Instant + Duration`
/// 消费点（enqueue 首次等待 / tick 失败回插末档）均安全。
/// max_attempts=2 → 首拍失败回插（消费梯子末档）→ 次拍耗尽弃投。
#[tokio::test(start_paused = true)]
async fn b60_outbox_absurd_ladder_value_no_panic() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FailingStubChannel::new("dead"));
    mgr.register(ch).await.unwrap();
    mgr.set_outbox_policy(OutboxPolicy {
        max_attempts: 2,
        ttl_secs: 0,
        backoff_ladder_secs: vec![u64::MAX],
        ..Default::default()
    });

    // 消费点 1（enqueue 首次等待 = 梯子首档钳 24h）：修复前此处即
    // `Instant + u64::MAX 秒` 表示域溢出 panic。
    mgr.outbox_enqueue(OutboundMessage::new("dead", "c1", "absurd"));
    assert_eq!(mgr.outbox_len(), 1);

    // 越过 24h：拍 1 重投失败 → 回插（消费点 2 = 梯子末档钳 24h，
    // 修复前同族 panic）。
    tokio::time::advance(std::time::Duration::from_secs(86_401)).await;
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 1);
    assert_eq!(
        mgr.metrics()
            .outbox_dropped_exhausted
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );

    // 再越过 24h：拍 2 失败 → attempts=2 >= 2 → 诚实弃投收口。
    tokio::time::advance(std::time::Duration::from_secs(86_401)).await;
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 0);
    assert_eq!(
        mgr.metrics()
            .outbox_dropped_exhausted
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

/// TTL 诚实弃投：退避梯子（60s）未到但 TTL（5s）先行过期 →
/// dropped_expired=1。ttl 优先于退避——不投递过期消息。
#[tokio::test(start_paused = true)]
async fn b60_outbox_ttl_expiry_drops_honestly() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FailingStubChannel::new("dead"));
    mgr.register(ch).await.unwrap();
    mgr.set_outbox_policy(OutboxPolicy {
        max_attempts: 99,
        ttl_secs: 5,
        backoff_ladder_secs: vec![60],
        ..Default::default()
    });

    mgr.outbox_enqueue(OutboundMessage::new("dead", "c1", "stale"));

    // 未到期：tick 无事。
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 1);

    // 越过 TTL：诚实弃投。
    tokio::time::advance(std::time::Duration::from_secs(6)).await;
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 0);
    assert_eq!(
        mgr.metrics()
            .outbox_dropped_expired
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

/// 入箱资格闸直测：默认策略放行；镜像（sync_via 盖章）/ 停机旗标 /
/// 策略关闸 / max_attempts=0 全部拒绝。
#[tokio::test]
async fn b60_outbox_wants_gates() {
    let mgr = Arc::new(ChannelManager::new());
    let plain = OutboundMessage::new("ch", "c", "x");
    assert!(mgr.outbox_wants(&plain));

    let mut mirror = plain.clone();
    mirror.meta.sync_via = Some("web".to_string());
    assert!(!mgr.outbox_wants(&mirror));

    mgr.stop_all().await.unwrap();
    assert!(!mgr.outbox_wants(&plain));

    let mgr2 = Arc::new(ChannelManager::new());
    mgr2.set_outbox_policy(OutboxPolicy {
        enabled: false,
        ..Default::default()
    });
    assert!(!mgr2.outbox_wants(&plain));

    let mgr3 = Arc::new(ChannelManager::new());
    mgr3.set_outbox_policy(OutboxPolicy {
        max_attempts: 0,
        ..Default::default()
    });
    assert!(!mgr3.outbox_wants(&plain));
}

/// 停机后失败臂入箱必须被入箱漏斗诚实拒绝（BUG-20261228-094）：
/// outbox_wants 在派发前判别，失败臂入箱发生在派发之后——stop_all
/// 落在两者之间时重投环已退出（终局 leftover warn 已发），此时入箱 =
/// 死信蒸发（无环消费、无计数、无 warn）。回归锁直接驱动漏斗本体，
/// 与前置判别无关（调用方绕过 outbox_wants 也拦得住）；停机前已入箱
/// 的条目不受闸影响（留给重投环终局清点）。
#[tokio::test]
async fn b60_outbox_enqueue_after_shutdown_drops_honestly() {
    let mgr = Arc::new(ChannelManager::new());
    mgr.start_dispatch_loop().unwrap();

    mgr.outbox_enqueue(OutboundMessage::new("fail", "c0", "before stop"));
    assert_eq!(mgr.outbox_len(), 1);
    assert_eq!(
        mgr.metrics()
            .outbox_enqueued
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        mgr.metrics()
            .outbox_dropped_shutdown
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );

    mgr.stop_all().await.unwrap();
    mgr.outbox_enqueue(OutboundMessage::new("fail", "c1", "late failure"));

    assert_eq!(mgr.outbox_len(), 1);
    assert_eq!(
        mgr.metrics()
            .outbox_enqueued
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        mgr.metrics()
            .outbox_dropped_shutdown
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

/// 真实竞态形态（BUG-20261228-094）：派发在飞行中（前置判别
/// outbox_wants 已过、重投环存活）→ stop_all 置位（重投环退出、终局
/// 清点此刻箱空）→ 失败落地。旧形态此刻无条件入箱 = 死信蒸发（无环
/// 消费、逃过终局清点、零计数）。桩通道用显式通知门控派发时序。
#[tokio::test]
async fn b60_outbox_in_flight_failure_after_stop_not_enqueued() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(BlockingFailChannel::new("blockfail"));
    mgr.register(ch.clone()).await.unwrap();
    mgr.start_dispatch_loop().unwrap();

    mgr.outbound_sender()
        .send(OutboundMessage::new("blockfail", "c1", "in-flight"))
        .await
        .unwrap();
    // 派发已进入通道 send（入箱资格的前置判别已在此前通过）。
    ch.entered.notified().await;

    mgr.stop_all().await.unwrap();
    ch.release.notify_one();

    // 主环失败臂在通道 send 返回后的同一段同步码内跑完（期间无 await
    // 点）：send_errors 落计数即失败臂已决。current_thread 运行时下
    // 本任务恢复时主环已让出到下一个 recv。
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while mgr
        .metrics()
        .send_errors
        .load(std::sync::atomic::Ordering::Relaxed)
        == 0
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "dispatch loop never observed the in-flight failure"
        );
        tokio::task::yield_now().await;
    }

    assert_eq!(mgr.outbox_len(), 0);
    assert_eq!(
        mgr.metrics()
            .outbox_enqueued
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(
        mgr.metrics()
            .outbox_dropped_shutdown
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

/// 通道缺席（永久配置错误）不入箱：主环 dropped_not_found 照旧、
/// outbox_enqueued 恒 0——续投救不了不存在的通道。
#[tokio::test(start_paused = true)]
async fn b60_outbox_channel_missing_not_enqueued() {
    let mgr = Arc::new(ChannelManager::new());
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    tx.send(OutboundMessage::new("nonexistent", "c1", "lost"))
        .await
        .unwrap();
    // 主环拾取 + 续投环数拍：虚拟时钟一次给足窗口。
    tokio::time::sleep(std::time::Duration::from_secs(30)).await;

    assert_eq!(mgr.outbox_len(), 0);
    assert_eq!(
        mgr.metrics()
            .outbox_enqueued
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(
        mgr.metrics()
            .dropped_not_found
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    drop(tx);
}

/// 镜像消息（sync_via 盖章）不入箱：send 失败照旧记账（send_errors），
/// 但重投只承接用户出站，不二次扩散 sync 副本。
#[tokio::test]
async fn b60_outbox_mirror_not_enqueued() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FailingStubChannel::new("fail"));
    mgr.register(ch).await.unwrap();
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    let mut msg = OutboundMessage::new("fail", "c1", "mirror copy");
    msg.meta.sync_via = Some("web".to_string());
    tx.send(msg).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(mgr.outbox_len(), 0);
    assert_eq!(
        mgr.metrics()
            .outbox_enqueued
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(
        mgr.metrics()
            .send_errors
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    drop(tx);
}

/// 全链路：主环首发失败入箱 → 续投环退避重投 → 成功送达。后台环
/// 驱动形态（start_paused auto-advance 喂 timer），验证 spawn 的
/// outbox_retry_loop 真的在跑。
#[tokio::test(start_paused = true)]
async fn b60_outbox_end_to_end_retry_delivered() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FlakyThenOkChannel::new("flaky", 1));
    mgr.register(ch.clone()).await.unwrap();
    mgr.set_outbox_policy(OutboxPolicy {
        ttl_secs: 0,
        backoff_ladder_secs: vec![1],
        ..Default::default()
    });
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    tx.send(OutboundMessage::new("flaky", "c1", "e2e retry"))
        .await
        .unwrap();
    // 首发失败入箱 → 退避 1s 重投成功：虚拟时钟一次给足窗口。
    tokio::time::sleep(std::time::Duration::from_secs(30)).await;

    assert_eq!(ch.sent_messages(), vec!["e2e retry".to_string()]);
    assert_eq!(mgr.outbox_len(), 0);
    assert_eq!(
        mgr.metrics()
            .outbox_enqueued
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        mgr.metrics()
            .outbox_retry_delivered
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    drop(tx);
}

/// 容量保险丝：箱满（OUTBOX_QUEUE_CAP）后丢**新到**消息（dropped_full
/// 计数），存量保序不破坏（队首仍是首条入箱消息）。
#[tokio::test]
async fn b60_outbox_capacity_fuse_drops_newest() {
    let mgr = Arc::new(ChannelManager::new());
    mgr.set_outbox_policy(OutboxPolicy {
        ttl_secs: 0,
        backoff_ladder_secs: vec![3600],
        ..Default::default()
    });
    for i in 0..OUTBOX_QUEUE_CAP {
        mgr.outbox_enqueue(OutboundMessage::new("ch", "c", &format!("m{i}")));
    }
    assert_eq!(mgr.outbox_len(), OUTBOX_QUEUE_CAP);

    mgr.outbox_enqueue(OutboundMessage::new("ch", "c", "overflow"));
    assert_eq!(mgr.outbox_len(), OUTBOX_QUEUE_CAP);
    assert_eq!(
        mgr.metrics()
            .outbox_dropped_full
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    assert_eq!(
        mgr.metrics()
            .outbox_enqueued
            .load(std::sync::atomic::Ordering::Relaxed),
        OUTBOX_QUEUE_CAP as u64
    );
    // 存量保序：队首 = 首条入箱消息。
    assert_eq!(mgr.outbox.lock().front().unwrap().msg.content, "m0");
}

/// 建议等待只算各键队首（2026-12-27 二审边界回归）：队首退避期间，同键
/// 非队首条目可以先到期（先入箱先到期）。修复前建议等待对全队列取 min
/// ——非队首过期条目把返回值压成 0 → outbox_retry_loop sleep(0) 热旋转
/// 到队首退避到期（最长一个梯子档，纯烧 CPU 无事可做）。修复后返回值 =
/// 队首剩余退避。
#[tokio::test(start_paused = true)]
async fn b60_outbox_wait_hint_counts_key_heads_only() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FailingStubChannel::new("dead"));
    mgr.register(ch).await.unwrap();
    mgr.set_outbox_policy(OutboxPolicy {
        ttl_secs: 0,
        backoff_ladder_secs: vec![10, 300],
        ..Default::default()
    });

    // msg1 入箱（T+10 到期）→ T+10 重投#1 失败 → attempts=1 → 回插拿
    // ladder[1]=300s 退避（T+310 到期）；T+20 再拍队首未到期无事。
    mgr.outbox_enqueue(OutboundMessage::new("dead", "c1", "m1"));
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    mgr.outbox_tick().await;
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 1);

    // msg2 同键入箱（T+30 到期，早于队首的 T+310）。
    mgr.outbox_enqueue(OutboundMessage::new("dead", "c1", "m2"));
    assert_eq!(mgr.outbox_len(), 2);

    // 越过 msg2 的 first_wait（此刻 T+30，msg2 已到期但被键头阻塞）：
    // 修复语义 = 建议等待取队首剩余退避 280s；bug 形态 = min 含过期
    // 非队首 → 0 → 热旋转。
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    let wait = mgr.outbox_tick().await;
    assert_eq!(wait, std::time::Duration::from_secs(280));

    // 收敛正确性：睡满建议时长后下一拍队首照常派发失败回插（attempts=2
    // → ladder[2] 越界钳末档 300s），msg2 继续被键头阻塞、保序不破坏
    // （队首仍 m1）。
    tokio::time::advance(std::time::Duration::from_secs(280)).await;
    let wait2 = mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 2);
    assert_eq!(mgr.outbox.lock().front().unwrap().msg.content, "m1");
    assert_eq!(wait2, std::time::Duration::from_secs(300));
}

/// 默认梯子的重投节奏回归锁（2026-12-28）：梯子 [10,30,60,120,300] ×
/// max_attempts=5 的重投时刻 = T+10 / +40 / +100 / +220 / +520。旧实现
/// 第 k 次重投失败后取 ladder[k-1]——首档用两次（10/10/30/60/120），末档
/// 300s 在默认预算内永远用不到，与 config 文档「超出梯子长度取末档」
/// 对不上。
#[tokio::test(start_paused = true)]
async fn b60_outbox_default_ladder_cadence() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FailingStubChannel::new("dead"));
    mgr.register(ch.clone()).await.unwrap();

    mgr.outbox_enqueue(OutboundMessage::new("dead", "c1", "m1"));
    let exhausted = || {
        mgr.metrics()
            .outbox_dropped_exhausted
            .load(std::sync::atomic::Ordering::Relaxed)
    };

    // (距上一拍的推进秒数, 本次重投失败后的建议等待秒数)：入箱首等
    // ladder[0]=10 → 重投#1；此后每次失败后的等待 = 梯子下一档。
    for (advance_secs, expect_wait) in [(10, 30), (30, 60), (60, 120), (120, 300)] {
        tokio::time::advance(std::time::Duration::from_secs(advance_secs)).await;
        let wait = mgr.outbox_tick().await;
        assert_eq!(
            wait,
            std::time::Duration::from_secs(expect_wait),
            "advance {advance_secs}s: backoff after this retry must be {expect_wait}s"
        );
        assert_eq!(mgr.outbox_len(), 1);
        assert_eq!(exhausted(), 0);
    }

    // 第 5 次重投（T+520）失败 → 预算耗尽诚实弃投。
    tokio::time::advance(std::time::Duration::from_secs(300)).await;
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 0);
    assert_eq!(exhausted(), 1);
}

/// 梯子比预算短时取末档：梯子 [5,7] × max_attempts=4 → 重投时刻
/// T+5 / +12 / +19 / +26（第 3 次失败后 ladder[2] 越界钳末档 7s）。
#[tokio::test(start_paused = true)]
async fn b60_outbox_ladder_clamps_to_last_step() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FailingStubChannel::new("dead"));
    mgr.register(ch.clone()).await.unwrap();
    mgr.set_outbox_policy(OutboxPolicy {
        max_attempts: 4,
        ttl_secs: 0,
        backoff_ladder_secs: vec![5, 7],
        ..Default::default()
    });

    mgr.outbox_enqueue(OutboundMessage::new("dead", "c1", "m1"));
    // 入箱首等 ladder[0]=5 → T+5 重投#1 失败 → 等 ladder[1]=7。
    tokio::time::advance(std::time::Duration::from_secs(5)).await;
    let wait = mgr.outbox_tick().await;
    assert_eq!(wait, std::time::Duration::from_secs(7));
    assert_eq!(mgr.outbox_len(), 1);
    // T+12 / T+19 重投#2、#3 失败 → ladder[2]、ladder[3] 越界钳末档 7s。
    for at_secs in [12, 19] {
        tokio::time::advance(std::time::Duration::from_secs(7)).await;
        let wait = mgr.outbox_tick().await;
        assert_eq!(
            wait,
            std::time::Duration::from_secs(7),
            "retry at T+{at_secs}: beyond-ladder step must clamp to last step"
        );
        assert_eq!(mgr.outbox_len(), 1);
    }
    // T+26 重投#4 失败 → 预算（4 次）耗尽诚实弃投。
    tokio::time::advance(std::time::Duration::from_secs(7)).await;
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 0);
    assert_eq!(
        mgr.metrics()
            .outbox_dropped_exhausted
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
}

/// 新入箱条目不被别键长退避拖住（2026-12-28 收尾全检补发现的缺陷，六轮
/// 审查均未覆盖）：重投环睡满「队首最近到期时刻」的窗口里（最长一个
/// 梯子末档），新失败消息没有唤醒源——c1 毒消息在 300s 末档退避里，
/// c2 新失败消息的首次重投本该 T+21 到点，修复前被拖到环下次醒（最长
/// 晚约 290s，毒消息窗口里全箱新条目都跟着等）。修复 = 环单次睡眠封顶
/// OUTBOX_IDLE_POLL_SECS（后台环驱动，start_paused 虚拟时钟逐步喂）。
#[tokio::test(start_paused = true)]
async fn b60_outbox_new_entry_not_delayed_by_other_key_backoff() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FlakyThenOkChannel::new("dead", u32::MAX));
    mgr.register(ch.clone()).await.unwrap();
    mgr.set_outbox_policy(OutboxPolicy {
        ttl_secs: 0,
        backoff_ladder_secs: vec![10, 300],
        ..Default::default()
    });
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    // c1 毒消息：T+0 首发失败入箱 → T+10 重投#1 失败 → ladder[1]=300s
    // 末档退避（T+310 才再投）。
    tx.send(OutboundMessage::new("dead", "c1", "poison"))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(11)).await;
    assert_eq!(
        ch.calls.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "poison: 首发 + T+10 重投#1 = 2 次 send"
    );

    // c2 新失败消息 T+11 入箱：首次重投必须 T+21 到点发生（封顶修复前
    // 环睡到 T+310 才看到它，此处 calls 停在 3）。
    tx.send(OutboundMessage::new("dead", "c2", "fresh"))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(11)).await;
    assert_eq!(
        ch.calls.load(std::sync::atomic::Ordering::SeqCst),
        4,
        "fresh 的首次重投必须不被 c1 的 300s 退避拖住（两条各首发+重投共 4 次）"
    );
    drop(tx);
}

// === B60 × 项 C 分工：通知钩子的重投接管声明 ===

/// 接管声明透传直测：未接线恒 false；接线后成功回调的声明不生效（成功
/// 没有重投可接管），失败回调（send 失败 / 通道缺席）的声明原样透传。
#[tokio::test]
async fn notify_hook_takeover_flag_follows_hook_verdict() {
    let mgr = Arc::new(ChannelManager::new());
    mgr.register(Arc::new(StubChannel::new("ok")))
        .await
        .unwrap();
    mgr.register(Arc::new(FailingStubChannel::new("dead")))
        .await
        .unwrap();

    let ok = mgr
        .dispatch_outbound_with_takeover(OutboundMessage::new("ok", "c", "hi"))
        .await;
    assert!(ok.result.is_ok());
    assert!(!ok.retry_taken_over);
    let failing = mgr
        .dispatch_outbound_with_takeover(OutboundMessage::new("dead", "c", "hi"))
        .await;
    assert!(failing.result.is_err());
    assert!(!failing.retry_taken_over);
    let missing = mgr
        .dispatch_outbound_with_takeover(OutboundMessage::new("nope", "c", "hi"))
        .await;
    assert!(missing.result.is_err());
    assert!(!missing.retry_taken_over);

    mgr.set_notify_hook(std::sync::Arc::new(|_msg, _result| true));
    let ok = mgr
        .dispatch_outbound_with_takeover(OutboundMessage::new("ok", "c", "hi"))
        .await;
    assert!(ok.result.is_ok());
    assert!(!ok.retry_taken_over);
    let failing = mgr
        .dispatch_outbound_with_takeover(OutboundMessage::new("dead", "c", "hi"))
        .await;
    assert!(failing.result.is_err());
    assert!(failing.retry_taken_over);
    let missing = mgr
        .dispatch_outbound_with_takeover(OutboundMessage::new("nope", "c", "hi"))
        .await;
    assert!(missing.result.is_err());
    assert!(missing.retry_taken_over);
}

/// 钩子声明接管 → 主环失败臂不入内存箱：项 C 持久化箱已收下同一条
/// 消息的重投，双箱并存时慢失败形态下会并发重投。钩子只被调用一次
/// （首发失败），续投环不接手。
#[tokio::test(start_paused = true)]
async fn b60_hook_takeover_skips_inbox_on_first_failure() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FailingStubChannel::new("dead"));
    mgr.register(ch.clone()).await.unwrap();
    let failures_seen = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let seen = Arc::clone(&failures_seen);
    mgr.set_notify_hook(std::sync::Arc::new(move |_msg, result| {
        if result.is_err() {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        true
    }));
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    tx.send(OutboundMessage::new("dead", "c1", "durable obligation"))
        .await
        .unwrap();
    // 虚拟时钟越过默认首档（10s）：若误入箱，续投环此刻会重投并再次
    // 触发钩子。
    tokio::time::sleep(std::time::Duration::from_secs(30)).await;

    assert_eq!(
        failures_seen.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "只有首发一次真实投递尝试"
    );
    assert_eq!(mgr.outbox_len(), 0);
    let m = mgr.metrics();
    assert_eq!(
        m.outbox_enqueued.load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(m.send_errors.load(std::sync::atomic::Ordering::Relaxed), 1);
    drop(tx);
}

/// 钩子在场但未接管 → 主环失败臂照常入箱：接管声明是唯一分流依据
/// （无 task_id 的普通回复 / 义务非 pending / 入箱失败都走这条）。
#[tokio::test(start_paused = true)]
async fn b60_hook_not_taking_over_enqueues_as_usual() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FailingStubChannel::new("dead"));
    mgr.register(ch.clone()).await.unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let seen = Arc::clone(&calls);
    mgr.set_notify_hook(std::sync::Arc::new(move |_msg, _result| {
        seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        false
    }));
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    tx.send(OutboundMessage::new("dead", "c1", "plain reply"))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    assert_eq!(mgr.outbox_len(), 1);
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "首发一次回调，尚未到重投时刻"
    );
    assert_eq!(
        mgr.metrics()
            .outbox_enqueued
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    drop(tx);
}

/// 续投失败时钩子接管 → 移交出箱：不回插、不计弃投、不计送达。典型
/// 形态 = 首发时义务行还没落库（钩子拒接，消息进内存箱），重投再失败
/// 时义务已 pending，钩子收下——重投义务从内存箱移交持久化箱。
#[tokio::test(start_paused = true)]
async fn b60_hook_takeover_on_retry_hands_over_entry() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FailingStubChannel::new("dead"));
    mgr.register(ch.clone()).await.unwrap();
    mgr.set_outbox_policy(OutboxPolicy {
        ttl_secs: 0,
        backoff_ladder_secs: vec![10],
        ..Default::default()
    });
    // 第 1 次回调（重投#1）不接管，第 2 次（重投#2）起接管。
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let seen = Arc::clone(&calls);
    mgr.set_notify_hook(std::sync::Arc::new(move |_msg, _result| {
        seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= 1
    }));

    mgr.outbox_enqueue(OutboundMessage::new("dead", "c1", "late obligation"));

    // T+10：重投#1 失败，钩子尚未接管 → 回插。
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 1);

    // T+20：重投#2 失败，钩子接管 → 移交出箱。
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    mgr.outbox_tick().await;
    assert_eq!(mgr.outbox_len(), 0);
    let m = mgr.metrics();
    assert_eq!(
        m.outbox_dropped_exhausted
            .load(std::sync::atomic::Ordering::Relaxed),
        0,
        "移交不是弃投"
    );
    assert_eq!(
        m.outbox_retry_delivered
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

/// 接管优先于次数预算：第 max_attempts 次重投失败时钩子声明接管 = 移交
/// 持久化箱，不是弃投。
#[tokio::test(start_paused = true)]
async fn b60_hook_takeover_outranks_retry_budget() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(FailingStubChannel::new("dead"));
    mgr.register(ch.clone()).await.unwrap();
    mgr.set_outbox_policy(OutboxPolicy {
        max_attempts: 1,
        ttl_secs: 0,
        backoff_ladder_secs: vec![10],
        ..Default::default()
    });
    mgr.set_notify_hook(std::sync::Arc::new(|_msg, _result| true));

    mgr.outbox_enqueue(OutboundMessage::new("dead", "c1", "last chance"));
    tokio::time::advance(std::time::Duration::from_secs(10)).await;
    mgr.outbox_tick().await;

    assert_eq!(mgr.outbox_len(), 0);
    assert_eq!(
        mgr.metrics()
            .outbox_dropped_exhausted
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

// ---------------------------------------------------------------------------
// B73 通用出站分段（manager 级）：分段顺序 / 首败即停+入箱保序 / 覆盖键
// 生效 / 豁免通道
// ---------------------------------------------------------------------------

use crate::splitter::SplitUnit;

/// 脚本化 stub：按脚本逐次决定 send 成败（分段首败即停测试用）。
struct ScriptedChannel {
    name: String,
    script: parking_lot::Mutex<VecDeque<bool>>,
    sent: Arc<parking_lot::RwLock<Vec<String>>>,
}

impl ScriptedChannel {
    fn new(name: &str, script: Vec<bool>) -> Self {
        Self {
            name: name.to_string(),
            script: parking_lot::Mutex::new(script.into()),
            sent: Arc::new(parking_lot::RwLock::new(Vec::new())),
        }
    }

    fn sent_messages(&self) -> Vec<String> {
        self.sent.read().clone()
    }
}

#[async_trait]
impl Channel for ScriptedChannel {
    fn name(&self) -> &str {
        &self.name
    }

    async fn start(&self) -> Result<()> {
        Ok(())
    }

    async fn stop(&self) -> Result<()> {
        Ok(())
    }

    async fn send(&self, msg: OutboundMessage) -> Result<()> {
        let ok = self.script.lock().pop_front().unwrap_or(true);
        if ok {
            self.sent.write().push(msg.content.clone());
            Ok(())
        } else {
            Err(NemesisError::Channel("scripted failure".to_string()))
        }
    }
}

/// 覆盖键生效 + 分段顺序：派发环对超限内容按切分点切段、按序逐段投递。
#[tokio::test(start_paused = true)]
async fn b73_dispatch_loop_splits_by_override_limit_in_order() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(StubChannel::new("b73ch"));
    mgr.register(ch.clone()).await.unwrap();
    mgr.set_split_limits(HashMap::from([(
        "b73ch".to_string(),
        SplitLimit {
            max: 11,
            unit: SplitUnit::Chars,
        },
    )]));
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();
    // 3 段 ×10 chars，分隔 \n 落在每个 11-char 预算窗内 → 切 3 段。
    let content = "0123456789\nabcdefghij\nklmnopqrst";
    tx.send(OutboundMessage::new("b73ch", "c1", content))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    assert_eq!(
        ch.sent_messages(),
        vec![
            "0123456789".to_string(),
            "abcdefghij".to_string(),
            "klmnopqrst".to_string()
        ],
        "分段按序逐段投递"
    );
    assert_eq!(mgr.outbox_len(), 0, "全段成功不入箱");
    drop(tx);
}

/// 首段失败即停：失败段+余下未投段按序入箱（同键 FIFO 保序——恢复后
/// 按原段序补投）。
#[tokio::test(start_paused = true)]
async fn b73_segmented_first_failure_stops_and_enqueues_in_order() {
    let mgr = Arc::new(ChannelManager::new());
    // 脚本：段 1 Ok、段 2 Err → 停（段 3 不送平台）。
    let ch = Arc::new(ScriptedChannel::new("b73fail", vec![true, false]));
    mgr.register(ch.clone()).await.unwrap();
    mgr.set_split_limits(HashMap::from([(
        "b73fail".to_string(),
        SplitLimit {
            max: 11,
            unit: SplitUnit::Chars,
        },
    )]));
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();
    tx.send(OutboundMessage::new(
        "b73fail",
        "c1",
        "0123456789\nabcdefghij\nklmnopqrst",
    ))
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    assert_eq!(
        ch.sent_messages(),
        vec!["0123456789".to_string()],
        "首败即停：仅段 1 抵达平台"
    );
    let boxed: Vec<String> = mgr
        .outbox
        .lock()
        .iter()
        .map(|e| e.msg.content.clone())
        .collect();
    assert_eq!(
        boxed,
        vec!["abcdefghij".to_string(), "klmnopqrst".to_string()],
        "失败段+余段按原段序入箱"
    );
    drop(tx);
}

/// 复查修复回归（接管双箱）：分段 + 钩子声明接管 → 失败段归持久化箱，
/// 内存箱只收未投余段。此前 `&segments[idx..]` 把失败段再入内存箱 =
/// 同一义务双箱（慢失败形态并发重投 → 用户收两条相同回复）。
#[tokio::test(start_paused = true)]
async fn b73_segmented_takeover_enqueues_only_remaining_segments() {
    let mgr = Arc::new(ChannelManager::new());
    // 脚本：段 1 Ok、段 2 Err → 停（段 3 未投）。
    let ch = Arc::new(ScriptedChannel::new("b73take", vec![true, false]));
    mgr.register(ch.clone()).await.unwrap();
    mgr.set_notify_hook(std::sync::Arc::new(|_msg, result| result.is_err()));
    mgr.set_split_limits(HashMap::from([(
        "b73take".to_string(),
        SplitLimit {
            max: 11,
            unit: SplitUnit::Chars,
        },
    )]));
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();
    tx.send(OutboundMessage::new(
        "b73take",
        "c1",
        "0123456789\nabcdefghij\nklmnopqrst",
    ))
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    assert_eq!(
        ch.sent_messages(),
        vec!["0123456789".to_string()],
        "首败即停：仅段 1 抵达平台"
    );
    let boxed: Vec<String> = mgr
        .outbox
        .lock()
        .iter()
        .map(|e| e.msg.content.clone())
        .collect();
    assert_eq!(
        boxed,
        vec!["klmnopqrst".to_string()],
        "接管：内存箱只收未投余段，失败段归持久化箱"
    );
    drop(tx);
}

/// 复查修复回归（通道缺席）：分段派发遇通道缺席（永久配置错误）→ 全
/// 不入内存箱（此前分段失败臂漏单段路径的 is_channel_missing_error
/// 判别，未注册通道的超限内容全段入箱烧完重投阶梯）；余下未投段逐段
/// 照常过通知钩子——持久化箱收下**完整的未投义务**（复查修复的复查：
/// 首版提前 return 让余段从两个箱里同时蒸发，通道恢复只补投到半截）。
#[tokio::test(start_paused = true)]
async fn b73_segmented_channel_missing_never_enqueues() {
    let mgr = Arc::new(ChannelManager::new());
    // 钩子记账收集：通道缺席时三段都应交到钩子（不接管，仅记账）。
    let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_hook = Arc::clone(&seen);
    mgr.set_notify_hook(std::sync::Arc::new(move |msg, result| {
        if result.is_err() {
            seen_hook.lock().unwrap().push(msg.content.clone());
        }
        false
    }));
    mgr.set_split_limits(HashMap::from([(
        "ghost".to_string(),
        SplitLimit {
            max: 11,
            unit: SplitUnit::Chars,
        },
    )]));
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();
    // "ghost" 通道未注册 → 每段派发即通道缺席错误（不触达平台）。
    tx.send(OutboundMessage::new(
        "ghost",
        "c1",
        "0123456789\nabcdefghij\nklmnopqrst",
    ))
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    assert_eq!(mgr.outbox_len(), 0, "通道缺席是永久错误，全段不入内存箱");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![
            "0123456789".to_string(),
            "abcdefghij".to_string(),
            "klmnopqrst".to_string()
        ],
        "三段按序完整交到通知钩子（未投义务不蒸发）"
    );
    drop(tx);
}

/// 复查修复回归（派发中途停机的记账对齐）：段 1 在飞时 stop_all → 失败
/// 落地 → 失败段 + 两个未投段全部交入箱漏斗，由停机终局闸拒收并**逐段
/// 计数**。此前余段走 outbox_wants 的停机前置判别 → 静默跳过（零计数
/// 零告警），与单段路径在飞失败「拒收 + outbox_dropped_shutdown 留痕」
/// 的纪律不一致（丢失必须留痕）。桩通道显式通知门控派发时序，无 sleep
/// 依赖。
#[tokio::test]
async fn b73_segmented_in_flight_stop_drops_remaining_honestly() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(BlockingFailChannel::new("b73shut"));
    mgr.register(ch.clone()).await.unwrap();
    mgr.set_split_limits(HashMap::from([(
        "b73shut".to_string(),
        SplitLimit {
            max: 11,
            unit: SplitUnit::Chars,
        },
    )]));
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();
    tx.send(OutboundMessage::new(
        "b73shut",
        "c1",
        "0123456789\nabcdefghij\nklmnopqrst",
    ))
    .await
    .unwrap();
    // 段 1 派发已进入通道 send（停机落在其飞行中）。
    ch.entered.notified().await;
    mgr.stop_all().await.unwrap();
    ch.release.notify_one();

    // 失败臂在 send 返回后的同一段同步码内跑完：终局闸计数到 3
    // （失败段 + 两个未投段）即失败臂已决。
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    while mgr
        .metrics()
        .outbox_dropped_shutdown
        .load(std::sync::atomic::Ordering::Relaxed)
        < 3
    {
        assert!(
            tokio::time::Instant::now() < deadline,
            "segmented failure arm never reached the enqueue funnel"
        );
        tokio::task::yield_now().await;
    }
    assert_eq!(mgr.outbox_len(), 0, "停机后内存箱不收（重投环已退）");
    assert_eq!(
        mgr.metrics()
            .outbox_enqueued
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
    assert_eq!(
        mgr.metrics()
            .send_errors
            .load(std::sync::atomic::Ordering::Relaxed),
        1,
        "首败即停：仅段 1 触达平台"
    );
    drop(tx);
}

/// 豁免通道结构性忽略覆盖键：自带分段通道与 rpc（correlation 前缀单段
/// 语义）即使被点名限长也整条投递（stub 本体不再切——验证 manager 层
/// 不二次分段）。
#[tokio::test(start_paused = true)]
async fn b73_exempt_channels_ignore_override() {
    let mgr = Arc::new(ChannelManager::new());
    let discord_ch = Arc::new(StubChannel::new("discord"));
    let rpc_ch = Arc::new(StubChannel::new("rpc"));
    mgr.register(discord_ch.clone()).await.unwrap();
    mgr.register(rpc_ch.clone()).await.unwrap();
    let tiny = |name: &str| {
        (
            name.to_string(),
            SplitLimit {
                max: 5,
                unit: SplitUnit::Chars,
            },
        )
    };
    mgr.set_split_limits(HashMap::from([tiny("discord"), tiny("rpc")]));
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    let long = "x".repeat(40);
    tx.send(OutboundMessage::new("discord", "c1", &long))
        .await
        .unwrap();
    tx.send(OutboundMessage::new("rpc", "c1", &long))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;

    assert_eq!(
        discord_ch.sent_messages(),
        vec![long.clone()],
        "自带分段通道整条投递（manager 层不二次分段）"
    );
    assert_eq!(
        rpc_ch.sent_messages(),
        vec![long],
        "rpc correlation 前缀单段语义，整条投递"
    );
    drop(tx);
}

/// 默认表无覆盖即生效；覆盖键优先于默认表。
#[tokio::test(start_paused = true)]
async fn b73_default_table_applies_and_override_beats_it() {
    let mgr = Arc::new(ChannelManager::new());
    let slack_ch = Arc::new(StubChannel::new("slack"));
    mgr.register(slack_ch.clone()).await.unwrap();
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();

    // 无覆盖：slack 默认 40000 chars → 40050 chars 硬切 2 段。
    let long = "x".repeat(40_050);
    tx.send(OutboundMessage::new("slack", "c1", &long))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let sent = slack_ch.sent_messages();
    assert_eq!(sent.len(), 2, "默认表生效：切 2 段");
    assert_eq!(sent[0].chars().count(), 40_000);
    assert_eq!(sent[1], "x".repeat(50));

    // 覆盖键优先：同通道覆盖 max=5 → 后续消息按 5 切。
    mgr.set_split_limits(HashMap::from([(
        "slack".to_string(),
        SplitLimit {
            max: 5,
            unit: SplitUnit::Chars,
        },
    )]));
    tx.send(OutboundMessage::new("slack", "c1", "abcdefghij"))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let sent = slack_ch.sent_messages();
    assert_eq!(
        &sent[2..],
        &["abcde".to_string(), "fghij".to_string()],
        "覆盖键压过默认表"
    );
    drop(tx);
}

/// 未超限/无限长的通道零改动：内容原样整条投递（单段路径不切段）。
#[tokio::test(start_paused = true)]
async fn b73_within_limit_content_dispatches_untouched() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(StubChannel::new("b73ok"));
    mgr.register(ch.clone()).await.unwrap();
    mgr.set_split_limits(HashMap::from([(
        "b73ok".to_string(),
        SplitLimit {
            max: 100,
            unit: SplitUnit::Chars,
        },
    )]));
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();
    tx.send(OutboundMessage::new(
        "b73ok",
        "c1",
        "short but\nmulti\nline",
    ))
    .await
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert_eq!(
        ch.sent_messages(),
        vec!["short but\nmulti\nline".to_string()],
        "限长内零改动"
    );
    drop(tx);
}

/// BUG-20270102-006 回归：携带 `meta.task_id` 的交付义务消息豁免 manager
/// 层分段（义务按 task_id 单行 UPSERT 记账——分段会让同义务 N 段在持久
/// 化箱互相覆盖重投义务、首段成功即部分验收）。对照臂：无 task_id 的同
/// 内容消息照常分段——钉死豁免是消息级而非通道级。
#[tokio::test(start_paused = true)]
async fn b73_task_id_message_exempt_from_split() {
    let mgr = Arc::new(ChannelManager::new());
    let ch = Arc::new(StubChannel::new("b73task"));
    mgr.register(ch.clone()).await.unwrap();
    mgr.set_split_limits(HashMap::from([(
        "b73task".to_string(),
        SplitLimit {
            max: 11,
            unit: SplitUnit::Chars,
        },
    )]));
    mgr.start_dispatch_loop().unwrap();
    let tx = mgr.outbound_sender();
    let content = "0123456789\nabcdefghij\nklmnopqrst";

    // 义务臂：同款超限内容携带 task_id → 整条一次投递不分段。
    let mut obligated = OutboundMessage::new("b73task", "c1", content);
    obligated.meta.task_id = Some("task-x".to_string());
    tx.send(obligated).await.unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert_eq!(
        ch.sent_messages(),
        vec![content.to_string()],
        "task_id 义务消息整条投递，不切段"
    );

    // 对照臂：无 task_id 的同内容消息 → 照常 3 段（累计 4 条）。
    tx.send(OutboundMessage::new("b73task", "c1", content))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    let sent = ch.sent_messages();
    assert_eq!(
        sent.len(),
        4,
        "对照臂：无 task_id 同内容照常分段（1 整条 + 3 段）"
    );
    assert_eq!(
        &sent[1..],
        &[
            "0123456789".to_string(),
            "abcdefghij".to_string(),
            "klmnopqrst".to_string()
        ],
        "对照臂分段切点与既有分段行为一致"
    );
    assert_eq!(mgr.outbox_len(), 0, "全段成功两臂均不入箱");
    drop(tx);
}
