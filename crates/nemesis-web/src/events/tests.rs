use super::*;

#[test]
fn test_publish_subscribe() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    assert_eq!(hub.subscriber_count(), 1);

    hub.publish("test", serde_json::json!({"key": "value"}));
    let event = rx.try_recv().unwrap();
    assert_eq!(event.event_type, "test");
}

#[test]
fn test_subscriber_count() {
    let hub = EventHub::new();
    assert_eq!(hub.subscriber_count(), 0);
    let _rx1 = hub.subscribe();
    assert_eq!(hub.subscriber_count(), 1);
    let _rx2 = hub.subscribe();
    assert_eq!(hub.subscriber_count(), 2);
    hub.unsubscribe();
    assert_eq!(hub.subscriber_count(), 1);
}

#[test]
fn test_default_creates_hub() {
    let hub = EventHub::default();
    assert_eq!(hub.subscriber_count(), 0);
}

#[test]
fn test_multiple_events_in_order() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();

    hub.publish("log", serde_json::json!({"msg": "first"}));
    hub.publish("log", serde_json::json!({"msg": "second"}));
    hub.publish("status", serde_json::json!({"state": "running"}));

    let e1 = rx.try_recv().unwrap();
    assert_eq!(e1.event_type, "log");
    assert_eq!(e1.data["msg"], "first");

    let e2 = rx.try_recv().unwrap();
    assert_eq!(e2.event_type, "log");
    assert_eq!(e2.data["msg"], "second");

    let e3 = rx.try_recv().unwrap();
    assert_eq!(e3.event_type, "status");
    assert_eq!(e3.data["state"], "running");
}

#[test]
fn test_no_subscriber_publish_no_panic() {
    let hub = EventHub::new();
    // Should not panic when publishing with no subscribers
    hub.publish("test", serde_json::json!({"key": "value"}));
}

#[test]
fn test_event_serialization() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();

    hub.publish("test", serde_json::json!({"nested": {"key": 42}}));

    let event = rx.try_recv().unwrap();
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["event_type"], "test");
    assert_eq!(json["data"]["nested"]["key"], 42);
}

#[test]
fn test_unsubscribe_without_subscribe_no_panic() {
    let hub = EventHub::new();
    // Calling unsubscribe without subscribe - should not panic
    // (AtomicUsize wraps on underflow, which is expected behavior)
    hub.unsubscribe();
    hub.unsubscribe();
    // Don't assert count == 0 since AtomicUsize wraps on underflow
}

#[test]
fn test_event_type_constants() {
    assert_eq!(EVENT_LOG, "log");
    assert_eq!(EVENT_STATUS, "status");
    assert_eq!(EVENT_SECURITY_ALERT, "security-alert");
    assert_eq!(EVENT_SCANNER_PROGRESS, "scanner-progress");
    assert_eq!(EVENT_CLUSTER_EVENT, "cluster-event");
    assert_eq!(EVENT_HEARTBEAT, "heartbeat");
    assert_eq!(EVENT_CHAT_STREAM, "chat-stream");
}

#[test]
fn test_subscribe_and_unsubscribe_flow() {
    let hub = EventHub::new();
    let rx1 = hub.subscribe();
    let mut rx1 = rx1;
    let _rx2 = hub.subscribe();

    hub.publish("test", serde_json::json!({"val": 1}));
    let e = rx1.try_recv().unwrap();
    assert_eq!(e.data["val"], 1);

    hub.unsubscribe();
    assert_eq!(hub.subscriber_count(), 1);
}

#[test]
fn test_large_event_data() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();

    let large_data: Vec<i32> = (0..1000).collect();
    hub.publish("bulk", serde_json::json!({"data": large_data}));

    let event = rx.try_recv().unwrap();
    assert_eq!(event.data["data"].as_array().unwrap().len(), 1000);
}

#[test]
fn test_event_debug_format() {
    let event = Event {
        seq: 1,
        event_type: "test".to_string(),
        data: serde_json::json!({"key": "value"}),
    };
    let debug_str = format!("{:?}", event);
    assert!(debug_str.contains("test"));
}

#[test]
fn test_multiple_subscribers_receive_same_event() {
    let hub = EventHub::new();
    let mut rx1 = hub.subscribe();
    let mut rx2 = hub.subscribe();

    hub.publish("broadcast", serde_json::json!({"msg": "hello"}));

    let e1 = rx1.try_recv().unwrap();
    let e2 = rx2.try_recv().unwrap();
    assert_eq!(e1.event_type, e2.event_type);
    assert_eq!(e1.data, e2.data);
}

#[test]
fn test_subscriber_count_after_multiple_unsubscribes() {
    let hub = EventHub::new();
    hub.subscribe();
    hub.subscribe();
    hub.subscribe();
    assert_eq!(hub.subscriber_count(), 3);
    hub.unsubscribe();
    hub.unsubscribe();
    assert_eq!(hub.subscriber_count(), 1);
    hub.unsubscribe();
    assert_eq!(hub.subscriber_count(), 0);
}

#[test]
fn test_event_with_null_data() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    hub.publish("test", serde_json::Value::Null);
    let event = rx.try_recv().unwrap();
    assert_eq!(event.data, serde_json::Value::Null);
}

#[test]
fn test_event_with_string_data() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    hub.publish("test", serde_json::json!("plain string"));
    let event = rx.try_recv().unwrap();
    assert_eq!(event.data, "plain string");
}

#[test]
fn test_event_with_number_data() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    hub.publish("test", serde_json::json!(42));
    let event = rx.try_recv().unwrap();
    assert_eq!(event.data, 42);
}

#[test]
fn test_event_with_boolean_data() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    hub.publish("test", serde_json::json!(true));
    let event = rx.try_recv().unwrap();
    assert_eq!(event.data, true);
}

#[test]
fn test_publish_many_events() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();

    for i in 0..50 {
        hub.publish("seq", serde_json::json!({"i": i}));
    }

    for i in 0..50 {
        let event = rx.try_recv().unwrap();
        assert_eq!(event.data["i"], i);
    }
}

#[test]
fn test_event_serialization_contains_event_type() {
    let event = Event {
        seq: 1,
        event_type: "custom-type".to_string(),
        data: serde_json::json!({"payload": 123}),
    };
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(json["event_type"], "custom-type");
    assert_eq!(json["data"]["payload"], 123);
}

#[test]
fn test_broadcast_channel_capacity() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();

    for i in 0..10 {
        hub.publish("flood", serde_json::json!(i));
    }

    // Should be able to get events
    let mut count = 0;
    while rx.try_recv().is_ok() {
        count += 1;
    }
    assert!(count > 0);
}

#[test]
fn test_subscribe_and_drop_receiver() {
    let hub = EventHub::new();
    {
        let _rx = hub.subscribe();
        assert_eq!(hub.subscriber_count(), 1);
    }
    // Receiver dropped but subscriber count not decremented
    // (unsubscribe must be called explicitly)
    assert_eq!(hub.subscriber_count(), 1);
    hub.unsubscribe();
    assert_eq!(hub.subscriber_count(), 0);
}

#[test]
fn test_event_with_nested_object() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    hub.publish(
        "nested",
        serde_json::json!({
            "level1": {
                "level2": {
                    "value": 42
                }
            }
        }),
    );
    let event = rx.try_recv().unwrap();
    assert_eq!(event.data["level1"]["level2"]["value"], 42);
}

// Additional events tests ---

#[test]
fn test_event_clone() {
    let event = Event {
        seq: 1,
        event_type: "test".into(),
        data: serde_json::json!({"key": "value"}),
    };
    let cloned = event.clone();
    assert_eq!(cloned.event_type, "test");
    assert_eq!(cloned.data["key"], "value");
}

#[test]
fn test_event_default_hub() {
    let hub = EventHub::default();
    assert_eq!(hub.subscriber_count(), 0);
}

#[test]
fn test_publish_after_unsubscribe() {
    let hub = EventHub::new();
    let rx = hub.subscribe();
    hub.unsubscribe();
    // Publishing after unsubscribe should not panic
    hub.publish("test", serde_json::json!({}));
    // The receiver should still be usable but may not get the event
    drop(rx);
}

#[test]
fn test_multiple_publishes_ordering() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    for i in 0..5 {
        hub.publish("ordered", serde_json::json!({"index": i}));
    }
    for i in 0..5 {
        let event = rx.try_recv().unwrap();
        assert_eq!(event.data["index"], i);
    }
}

#[test]
fn test_event_with_empty_object() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    hub.publish("empty", serde_json::json!({}));
    let event = rx.try_recv().unwrap();
    assert!(event.data.as_object().unwrap().is_empty());
}

#[test]
fn test_event_with_array_data() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    hub.publish("array", serde_json::json!([1, 2, 3]));
    let event = rx.try_recv().unwrap();
    assert_eq!(event.data.as_array().unwrap().len(), 3);
}

#[test]
fn test_subscriber_count_multiple() {
    let hub = EventHub::new();
    let _rx1 = hub.subscribe();
    let _rx2 = hub.subscribe();
    let _rx3 = hub.subscribe();
    assert_eq!(hub.subscriber_count(), 3);
}

#[test]
fn test_event_serialization_roundtrip() {
    let event = Event {
        seq: 1,
        event_type: "test".into(),
        data: serde_json::json!({"msg": "hello"}),
    };
    let json = serde_json::to_string(&event).unwrap();
    assert!(json.contains("test"));
    assert!(json.contains("hello"));
}

#[test]
fn test_event_without_data() {
    let event = Event {
        seq: 1,
        event_type: "nots".into(),
        data: serde_json::json!(null),
    };
    let json = serde_json::to_string(&event).unwrap();
    assert!(json.contains("nots"));
}

#[test]
fn test_hub_publish_no_subscriber_no_panic() {
    let hub = EventHub::new();
    // Should not panic
    hub.publish("lonely", serde_json::json!({"alone": true}));
    assert_eq!(hub.subscriber_count(), 0);
}

#[test]
fn test_event_debug_output() {
    let event = Event {
        seq: 1,
        event_type: "debug-test".into(),
        data: serde_json::json!({"key": "val"}),
    };
    let debug_str = format!("{:?}", event);
    assert!(debug_str.contains("debug-test"));
}

// （devtool-upgrade）：seq 盖章 + 环形重放缓冲 ---

#[test]
fn l2_publish_stamps_monotonic_seq_per_hub() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    for i in 0..5 {
        hub.publish("seq-test", serde_json::json!({"i": i}));
    }
    for expect in 1u64..=5 {
        let event = rx.try_recv().unwrap();
        assert_eq!(event.seq, expect, "seq must be 1-起 monotonic within a hub");
    }
    assert_eq!(hub.latest_seq(), 5);
}

#[test]
fn l2_seq_counters_are_independent_across_hubs() {
    let hub_a = EventHub::new();
    let hub_b = EventHub::new();
    hub_a.publish("x", serde_json::json!({}));
    hub_a.publish("x", serde_json::json!({}));
    hub_b.publish("x", serde_json::json!({}));
    assert_eq!(hub_a.latest_seq(), 2);
    assert_eq!(hub_b.latest_seq(), 1);
}

#[test]
fn l2_replay_after_full_coverage() {
    let hub = EventHub::new();
    for i in 0..10 {
        hub.publish("r", serde_json::json!({"i": i}));
    }
    // 追平客户端：空、无缺口
    let (events, gap) = hub.replay_after(10);
    assert!(events.is_empty() && !gap);
    // 中途掉线：拿 seq 8..=10
    let (events, gap) = hub.replay_after(7);
    assert!(!gap);
    assert_eq!(events.len(), 3);
    assert_eq!(events[0].seq, 8);
    // from-scratch：窗口内全量
    let (events, gap) = hub.replay_after(0);
    assert_eq!(events.len(), 10);
    assert!(!gap);
    // 超前（网关重启 seq 重置后的旧客户端）：诚实 gap 提示
    let (events, gap) = hub.replay_after(999);
    assert!(events.is_empty() && gap);
}

#[test]
fn l2_replay_ring_cap_slides_window_with_gap() {
    let hub = EventHub::new();
    let total = REPLAY_BUFFER_CAP as u64 + 25;
    for i in 0..total {
        hub.publish("flood", serde_json::json!({"i": i}));
    }
    // after=0：最早 25 条已滑出窗口 → gap=true，缓冲里是后 1000 条
    let (events, gap) = hub.replay_after(0);
    assert!(gap);
    assert_eq!(events.len(), REPLAY_BUFFER_CAP);
    assert_eq!(events[0].seq, 26);
    // 窗口内起点 → 无缺口
    let (events, gap) = hub.replay_after(25);
    assert!(!gap);
    assert_eq!(events.len(), total as usize - 25);
    assert_eq!(events[0].seq, 26);
    assert_eq!(hub.latest_seq(), total);
}

#[test]
fn l2_replay_events_are_ordered_and_match_live() {
    let hub = EventHub::new();
    let mut rx = hub.subscribe();
    for i in 0..6 {
        hub.publish("ord", serde_json::json!({"i": i}));
    }
    let live: Vec<u64> = (0..6).map(|_| rx.try_recv().unwrap().seq).collect();
    let (replayed, gap) = hub.replay_after(0);
    assert!(!gap);
    let replay_seqs: Vec<u64> = replayed.iter().map(|e| e.seq).collect();
    assert_eq!(
        live, replay_seqs,
        "replay window must match live order/seqs"
    );
}

/// 重连决议的重启签名——Last-Event-ID 超前于服务端 latest
/// （网关重启 seq 域重置）→ 游标必须归零重放。修复前 SSE 端点无条件
/// last_sent = after，live 去重分支 `seq <= last_sent` 把新域 seq 1.. 全部
/// 吞到追上旧游标为止（实时流假死数小时：审批卡/工具事件/看板推送全灭）。
#[test]
fn l2_resolve_reconnect_restart_signature_resets_cursor() {
    // 旧域游标 100 >> 新域 latest=3 → 归零重放 + 强制 resync。
    let hub = EventHub::new();
    for i in 0..3 {
        hub.publish("r", serde_json::json!({"i": i}));
    }
    let (last_sent, replay, gap) = hub.resolve_reconnect(Some(100));
    assert_eq!(last_sent, 0, "旧域游标必须作废归零");
    assert_eq!(replay.len(), 3, "按 0 重放环内最近窗口");
    assert_eq!(replay[0].seq, 1);
    assert!(gap, "重启签名保留 resync 提示（环外旧事件不可补）");

    // 重启且新域尚无事件：归零、空重放、resync 照发。
    let hub = EventHub::new();
    let (last_sent, replay, gap) = hub.resolve_reconnect(Some(5000));
    assert_eq!(last_sent, 0);
    assert!(replay.is_empty());
    assert!(gap);
}

/// 常规重连决议不变量：追平（游标保持、无重放无 gap）、窗口内中途掉线
/// （游标=after、重放 (after, latest]、无 gap）、无游标（零游标冷启动）。
#[test]
fn l2_resolve_reconnect_invariants_unchanged() {
    let hub = EventHub::new();
    for i in 0..10 {
        hub.publish("r", serde_json::json!({"i": i}));
    }
    let (last_sent, replay, gap) = hub.resolve_reconnect(Some(10));
    assert_eq!(last_sent, 10);
    assert!(replay.is_empty() && !gap);

    let (last_sent, replay, gap) = hub.resolve_reconnect(Some(7));
    assert_eq!(last_sent, 7);
    assert_eq!(replay.len(), 3);
    assert_eq!(replay[0].seq, 8);
    assert!(!gap);

    let (last_sent, replay, gap) = hub.resolve_reconnect(None);
    assert_eq!(last_sent, 0);
    assert!(replay.is_empty() && !gap);
}

/// 并发 publish 的 seq 分配必须在缓冲锁内——锁外分配可致
/// 环形缓冲乱序（得 5、 得 6、 先入队 → [.., 6, 5]），违反字段
/// 注释声明的「seq 升序」不变量。8 线程 barrier 对齐后并发发布，回放必须
/// 严格升序且恰好 1..=N 完整覆盖（总条数 < REPLAY_BUFFER_CAP 免滑窗）。
#[test]
fn l2_concurrent_publish_keeps_replay_buffer_in_seq_order() {
    use std::sync::Barrier;
    let hub = std::sync::Arc::new(EventHub::new());
    let threads = 8;
    let per_thread = 100; // 8×100=800 < REPLAY_BUFFER_CAP，全窗口无滑出
    let barrier = std::sync::Arc::new(Barrier::new(threads));
    let mut handles = Vec::new();
    for t in 0..threads {
        let hub = hub.clone();
        let barrier = barrier.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            for i in 0..per_thread {
                hub.publish("conc", serde_json::json!({ "t": t, "i": i }));
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(hub.latest_seq(), (threads * per_thread) as u64);
    let (events, gap) = hub.replay_after(0);
    assert!(!gap);
    assert_eq!(events.len(), threads * per_thread, "全部事件必须在窗口内");
    // 严格升序 + 完整覆盖 = seq 序与缓冲序一致（锁外分配的经典违例形态
    // 是相邻交换对 [.., k+1, k,..]）。
    for (idx, e) in events.iter().enumerate() {
        assert_eq!(e.seq, idx as u64 + 1, "replay 必须严格升序且无洞");
    }
}

#[test]
fn test_subscription_guard_returns_count_on_drop() {
    // SSE 端点断连时 axum 直接 drop 流体，手工尾部
    // unsubscribe 永不执行 → 计数单调泄漏。守卫的 Drop 必须归还计数。
    let hub = EventHub::new();
    {
        let _rx = hub.subscribe();
        let guard = hub.subscription_guard();
        assert_eq!(hub.subscriber_count(), 1);
        drop(guard); // 模拟客户端断连：流体 drop，守卫析构
        assert_eq!(hub.subscriber_count(), 0, "守卫 drop 必须归还计数");
    }
    // 老路径不受影响：手工 unsubscribe 仍可用（无守卫配对时计数守恒由调用方负责）。
    let _rx = hub.subscribe();
    hub.unsubscribe();
    assert_eq!(hub.subscriber_count(), 0);
}

#[test]
fn test_subscription_guard_multiple_live_subscribers() {
    let hub = EventHub::new();
    let mut guards = Vec::new();
    for _ in 0..3 {
        let _rx = hub.subscribe();
        guards.push(hub.subscription_guard());
    }
    assert_eq!(hub.subscriber_count(), 3);
    guards.pop(); // 一个客户端离开
    assert_eq!(hub.subscriber_count(), 2, "单守卫 drop 只归还一份");
    drop(guards); // 其余全部离开
    assert_eq!(hub.subscriber_count(), 0);
}

// ========== 停机令牌（gateway 关停 tokio timer 噪音修复） ==========

#[test]
fn test_signal_shutdown_flips_state_and_cancels_token() {
    let hub = EventHub::new();
    assert!(!hub.is_shutting_down(), "初始态必须在运行");
    assert!(!hub.shutdown_token().is_cancelled());

    hub.signal_shutdown();

    assert!(hub.is_shutting_down(), "signal_shutdown 后必须进入停机态");
    assert!(hub.shutdown_token().is_cancelled(), "令牌必须已取消");
    // 幂等：重复触发不得 panic。
    hub.signal_shutdown();
    assert!(hub.is_shutting_down());
}
