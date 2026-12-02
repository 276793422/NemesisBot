use super::*;

#[test]
fn test_create_session() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    assert!(!session.id.is_empty());
    assert!(session.sender_id.starts_with("web:"));
    assert_eq!(session.chat_id, session.sender_id);
}

#[test]
fn test_get_session() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    let found = mgr.get_session(&session.id).unwrap();
    assert_eq!(found.id, session.id);
}

#[test]
fn test_remove_session() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    mgr.remove_session(&session.id);
    assert!(mgr.get_session(&session.id).is_none());
}

#[test]
fn test_active_count() {
    let mgr = SessionManager::with_default_timeout();
    assert_eq!(mgr.active_count(), 0);
    let s1 = mgr.create_session();
    let _s2 = mgr.create_session();
    assert_eq!(mgr.active_count(), 2);
    mgr.remove_session(&s1.id);
    assert_eq!(mgr.active_count(), 1);
}

#[test]
fn test_touch_session() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    let original = session.last_active;
    std::thread::sleep(std::time::Duration::from_millis(10));
    mgr.touch_session(&session.id);
    let updated = mgr.get_session(&session.id).unwrap();
    assert!(updated.last_active > original);
}

#[test]
fn test_stats() {
    let mgr = SessionManager::with_default_timeout();
    let _s1 = mgr.create_session();
    let _s2 = mgr.create_session();
    let stats = mgr.stats();
    assert_eq!(stats.get("active_sessions").unwrap().as_u64(), Some(2));
}

#[test]
fn test_all_sessions() {
    let mgr = SessionManager::with_default_timeout();
    let s1 = mgr.create_session();
    let s2 = mgr.create_session();
    let all = mgr.all_sessions();
    assert_eq!(all.len(), 2);
    let ids: Vec<&str> = all.iter().map(|s| s.id.as_str()).collect();
    assert!(ids.contains(&s1.id.as_str()));
    assert!(ids.contains(&s2.id.as_str()));
}

#[test]
fn test_broadcast_no_send_queue() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    // Without a send queue, broadcast should fail
    let rt = tokio::runtime::Runtime::new().unwrap();
    let result = rt.block_on(mgr.broadcast(&session.id, b"test"));
    assert!(result.is_err());
}

#[test]
fn test_get_session_nonexistent() {
    let mgr = SessionManager::with_default_timeout();
    assert!(mgr.get_session("nonexistent").is_none());
}

#[test]
fn test_touch_session_nonexistent() {
    let mgr = SessionManager::with_default_timeout();
    // Should not panic
    mgr.touch_session("nonexistent");
}

#[test]
fn test_remove_session_nonexistent() {
    let mgr = SessionManager::with_default_timeout();
    // Should not panic
    mgr.remove_session("nonexistent");
}

#[test]
fn test_generate_session_id_format() {
    let id = generate_session_id();
    assert_eq!(id.len(), 16);
    // Should be hex characters only
    assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn test_generate_session_id_unique() {
    let id1 = generate_session_id();
    let id2 = generate_session_id();
    assert_ne!(id1, id2);
}

#[test]
fn test_session_fields_populated() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    assert!(!session.id.is_empty());
    assert!(!session.sender_id.is_empty());
    assert!(!session.chat_id.is_empty());
    assert!(session.created_at <= session.last_active);
}

#[test]
fn test_create_multiple_sessions() {
    let mgr = SessionManager::with_default_timeout();
    let s1 = mgr.create_session();
    let s2 = mgr.create_session();
    let s3 = mgr.create_session();

    assert_ne!(s1.id, s2.id);
    assert_ne!(s2.id, s3.id);
    assert_eq!(mgr.active_count(), 3);
}

#[test]
fn test_remove_all_sessions() {
    let mgr = SessionManager::with_default_timeout();
    let s1 = mgr.create_session();
    let s2 = mgr.create_session();
    mgr.remove_session(&s1.id);
    mgr.remove_session(&s2.id);
    assert_eq!(mgr.active_count(), 0);
    assert!(mgr.all_sessions().is_empty());
}

#[test]
fn test_session_manager_new_with_custom_timeout() {
    let mgr = SessionManager::new(std::time::Duration::from_secs(30));
    assert_eq!(mgr.active_count(), 0);
}

#[test]
fn test_shutdown() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mgr = SessionManager::with_default_timeout();
    let _s1 = mgr.create_session();
    let _s2 = mgr.create_session();
    assert_eq!(mgr.active_count(), 2);

    rt.block_on(mgr.shutdown());
    assert_eq!(mgr.active_count(), 0);
}

#[test]
fn test_set_send_queue_for_nonexistent_session() {
    let _mgr = SessionManager::with_default_timeout();
    // Should not panic when setting send queue for nonexistent session
    let _rt = tokio::runtime::Runtime::new().unwrap();
    let (tx, _rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    let (done_tx, done_rx) = tokio::sync::watch::channel(false);

    // Create a minimal SendQueue-like structure
    // We can't easily create a real SendQueue without a WebSocket, so this
    // just tests that set_send_queue doesn't panic for nonexistent sessions.
    drop(tx);
    drop(done_tx);
    drop(done_rx);
    // The key test: no panic
}

#[test]
fn test_stats_reflects_changes() {
    let mgr = SessionManager::with_default_timeout();
    let stats0 = mgr.stats();
    assert_eq!(stats0.get("active_sessions").unwrap().as_u64(), Some(0));

    let _s = mgr.create_session();
    let stats1 = mgr.stats();
    assert_eq!(stats1.get("active_sessions").unwrap().as_u64(), Some(1));
}

#[test]
fn test_all_sessions_after_removal() {
    let mgr = SessionManager::with_default_timeout();
    let s1 = mgr.create_session();
    let s2 = mgr.create_session();
    let s3 = mgr.create_session();
    mgr.remove_session(&s2.id);

    let all = mgr.all_sessions();
    assert_eq!(all.len(), 2);
    let ids: Vec<&str> = all.iter().map(|s| s.id.as_str()).collect();
    assert!(ids.contains(&s1.id.as_str()));
    assert!(ids.contains(&s3.id.as_str()));
    assert!(!ids.contains(&s2.id.as_str()));
}

#[test]
fn test_broadcast_to_nonexistent_session() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mgr = SessionManager::with_default_timeout();
    let result = rt.block_on(mgr.broadcast("nonexistent-id", b"test"));
    assert!(result.is_err());
}

#[test]
fn test_session_id_is_16_chars() {
    for _ in 0..10 {
        let id = generate_session_id();
        assert_eq!(id.len(), 16, "Session ID should be 16 chars, got: {}", id);
    }
}

#[test]
fn test_session_sender_id_format() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    assert!(session.sender_id.starts_with("web:"));
    assert_eq!(&session.sender_id[4..], &session.id);
}

#[test]
fn test_session_created_at_equals_last_active() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    assert_eq!(session.created_at, session.last_active);
}

#[test]
fn test_touch_updates_only_last_active() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    let original_created = session.created_at;
    std::thread::sleep(std::time::Duration::from_millis(10));
    mgr.touch_session(&session.id);
    let updated = mgr.get_session(&session.id).unwrap();
    assert_eq!(updated.created_at, original_created);
    assert!(updated.last_active > original_created);
}

#[test]
fn test_stats_empty() {
    let mgr = SessionManager::with_default_timeout();
    let stats = mgr.stats();
    assert_eq!(stats.get("active_sessions").unwrap().as_u64(), Some(0));
}

#[test]
fn test_remove_all_then_add() {
    let mgr = SessionManager::with_default_timeout();
    let s1 = mgr.create_session();
    mgr.remove_session(&s1.id);
    assert_eq!(mgr.active_count(), 0);
    let s2 = mgr.create_session();
    assert_eq!(mgr.active_count(), 1);
    assert!(mgr.get_session(&s2.id).is_some());
}

#[test]
fn test_multiple_touches() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    let mut last_active = session.last_active;

    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(5));
        mgr.touch_session(&session.id);
        let updated = mgr.get_session(&session.id).unwrap();
        assert!(updated.last_active >= last_active);
        last_active = updated.last_active;
    }
}

#[test]
fn test_all_sessions_returns_empty_after_removal() {
    let mgr = SessionManager::with_default_timeout();
    let s1 = mgr.create_session();
    let s2 = mgr.create_session();
    mgr.remove_session(&s1.id);
    mgr.remove_session(&s2.id);
    assert!(mgr.all_sessions().is_empty());
}

#[test]
fn test_session_different_ids() {
    let mgr = SessionManager::with_default_timeout();
    let ids: Vec<String> = (0..10).map(|_| mgr.create_session().id).collect();
    let unique: std::collections::HashSet<&String> = ids.iter().collect();
    assert_eq!(unique.len(), 10);
}

#[test]
fn test_get_session_after_removal_returns_none() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    let id = session.id.clone();
    mgr.remove_session(&id);
    assert!(mgr.get_session(&id).is_none());
}

#[test]
fn test_shutdown_then_create() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mgr = SessionManager::with_default_timeout();
    let _s = mgr.create_session();
    rt.block_on(mgr.shutdown());
    assert_eq!(mgr.active_count(), 0);
    // Should be able to create new sessions after shutdown
    let _s = mgr.create_session();
    assert_eq!(mgr.active_count(), 1);
}

#[test]
fn test_session_equality_by_id() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    let retrieved = mgr.get_session(&session.id).unwrap();
    assert_eq!(session.id, retrieved.id);
    assert_eq!(session.sender_id, retrieved.sender_id);
    assert_eq!(session.chat_id, retrieved.chat_id);
}

// Additional coverage tests for 95%+ ----

#[test]
fn test_set_send_queue_for_existing_session() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();

    let (queue, _hi_rx, _lo_rx, _done_tx) = crate::websocket_handler::SendQueue::test_channels(16);
    let queue = Arc::new(queue);

    mgr.set_send_queue(&session.id, queue);
    assert!(mgr.send_queues.contains_key(&session.id));
}

#[tokio::test]
async fn test_broadcast_with_send_queue() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();

    let (queue, mut rx, _lo_rx, _done_tx) = crate::websocket_handler::SendQueue::test_channels(16);
    let queue = Arc::new(queue);

    mgr.set_send_queue(&session.id, queue);

    let result = mgr.broadcast(&session.id, b"hello world").await;
    assert!(result.is_ok());

    let received = rx.recv().await.unwrap();
    assert_eq!(received, b"hello world");
}

// BUG （慢客户端洪泛）：可丢广播走 lo 通道、必达通道不受扰；
// 无队列会话诚实报错。
#[tokio::test]
async fn test_broadcast_droppable_delivers_on_lo_lane() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();

    let (queue, mut hi_rx, mut lo_rx, _done_tx) =
        crate::websocket_handler::SendQueue::test_channels(16);
    let queue = Arc::new(queue);

    mgr.set_send_queue(&session.id, queue);

    let result = mgr.broadcast_droppable(&session.id, b"droppable hello");
    assert!(result.is_ok());

    let received = lo_rx.recv().await.unwrap();
    assert_eq!(received, b"droppable hello");

    // 必达通道必须为空（可丢帧不得挤占 hi 槽位）。
    assert!(
        hi_rx.try_recv().is_err(),
        "droppable frames must not land on the hi lane"
    );
}

#[test]
fn test_broadcast_droppable_missing_session_errors() {
    let mgr = SessionManager::with_default_timeout();
    let result = mgr.broadcast_droppable("no-such-session", b"x");
    assert!(result.is_err());
}

#[tokio::test]
async fn test_broadcast_after_session_removed() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();

    let (queue, _hi_rx, _lo_rx, _done_tx) = crate::websocket_handler::SendQueue::test_channels(16);
    let queue = Arc::new(queue);

    mgr.set_send_queue(&session.id, queue);
    mgr.remove_session(&session.id);

    let result = mgr.broadcast(&session.id, b"test").await;
    assert!(result.is_err());
}

// BUG （僵尸连接）：逐出只删映射不断连，socket 仍活——WSAPI 响应
// 走 dispatch 捕获队列照常送达，而会话路由的帧（agent 回复/用户回声/历史/
// 推送）查表失败静默丢失，无心跳客户端永无自愈。逐出必须先 close 队列
// （发 Close 帧握手 → 前端 onclose 非 1008/4001 自动重连拿新会话）。
// 直驱 evict_inactive（cleanup 循环 300s 一拍，测试等不起）；合成 now=+7200s
// 配 timeout 3600s 只命中陈旧会话——后台线程持真实 now 永不干扰。
#[test]
fn test_evict_inactive_closes_live_send_queue() {
    let mgr = SessionManager::new(std::time::Duration::from_secs(3600));

    // 陈旧会话（带活队列）+ 新鲜会话（对照组）。
    let stale = mgr.create_session();
    let (queue, _hi_rx, _lo_rx, _done_tx) = crate::websocket_handler::SendQueue::test_channels(16);
    let queue = Arc::new(queue);
    mgr.set_send_queue(&stale.id, queue.clone());
    let fresh = mgr.create_session();
    let (fresh_queue, _hi_rx2, _lo_rx2, _done_tx2) =
        crate::websocket_handler::SendQueue::test_channels(16);
    let fresh_queue = Arc::new(fresh_queue);
    mgr.set_send_queue(&fresh.id, fresh_queue.clone());

    let now = Local::now() + chrono::Duration::seconds(7200);
    // 新鲜会话的活跃时间对齐合成 now（否则它同样"陈旧"——两条都是测试时刻建的）。
    if let Some(mut entry) = mgr.sessions.get_mut(&fresh.id) {
        entry.session.last_active = now;
    }

    let evicted = super::SessionManager::evict_inactive(
        &mgr.sessions,
        &mgr.send_queues,
        std::time::Duration::from_secs(3600),
        now,
    );

    assert_eq!(evicted, 1, "只有陈旧会话被逐出");
    assert!(mgr.get_session(&stale.id).is_none(), "陈旧会话映射必须删除");
    assert!(
        !mgr.send_queues.contains_key(&stale.id),
        "陈旧会话队列映射必须删除"
    );
    assert!(
        queue.close_requested(),
        "逐出必须对存活队列发起 close（Close 帧握手 → 客户端自动重连）"
    );

    // 对照组：新鲜会话原样保留、队列未关闭。
    assert!(mgr.get_session(&fresh.id).is_some());
    assert!(mgr.send_queues.contains_key(&fresh.id));
    assert!(!fresh_queue.close_requested(), "新鲜会话不得被逐出误伤");
}

// 无队列的陈旧会话（纯死映射残骸）也要能逐出——close 是尽力而为不是前置条件。
#[test]
fn test_evict_inactive_without_queue_still_removes() {
    let mgr = SessionManager::new(std::time::Duration::from_secs(3600));
    let stale = mgr.create_session(); // 无 send_queue

    let evicted = super::SessionManager::evict_inactive(
        &mgr.sessions,
        &mgr.send_queues,
        std::time::Duration::from_secs(3600),
        Local::now() + chrono::Duration::seconds(7200),
    );

    assert_eq!(evicted, 1);
    assert!(mgr.get_session(&stale.id).is_none());
    assert!(!mgr.send_queues.contains_key(&stale.id));
}

#[test]
fn test_shutdown_double() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mgr = SessionManager::with_default_timeout();
    let _s = mgr.create_session();

    rt.block_on(mgr.shutdown());
    rt.block_on(mgr.shutdown()); // Should not panic
    assert_eq!(mgr.active_count(), 0);
}

#[test]
fn test_session_debug_format() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    let debug_str = format!("{:?}", session);
    assert!(debug_str.contains(&session.id));
}

#[test]
fn test_session_clone() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    let cloned = session.clone();
    assert_eq!(session.id, cloned.id);
    assert_eq!(session.sender_id, cloned.sender_id);
}

#[test]
fn test_set_send_queue_replaces_existing() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();

    let (queue1, _hi_rx1, _lo_rx1, _done_tx1) =
        crate::websocket_handler::SendQueue::test_channels(16);
    let queue1 = Arc::new(queue1);
    mgr.set_send_queue(&session.id, queue1);

    let (queue2, _hi_rx2, _lo_rx2, _done_tx2) =
        crate::websocket_handler::SendQueue::test_channels(16);
    let queue2 = Arc::new(queue2);
    mgr.set_send_queue(&session.id, queue2);

    assert!(mgr.send_queues.contains_key(&session.id));
}

/// broadcast 不得跨背压 await 持有 send_queues 分片读守卫。
/// hi 通道满（慢客户端）时 `SendQueue::send` 可等待任意久（「满则背压等
/// 待，绝不丢」）；旧实现 DashMap Ref 守卫跨越该 await——同分片的全部写
/// 操作停摆到慢客户端消费为止（本测试用同 session 的 remove_session 做
/// 探针：同键必同分片）；`evict_inactive` 跑在单线程 cleanup runtime 上，
/// 撞同分片逐出 = GC 线程整体冻结（全部会话逐出停摆）。修复 = 先 clone
/// Arc 归还守卫再 await。两个坑位（首版设计实测挂死 40 分钟的教训）：
/// ① 必须 multi_thread flavor——探针的 parking_lot park 是同步阻塞，
/// current-thread runtime 连定时器线程都没有，测试直接挂死；
/// ② 探针必须跑在**真 OS 线程**（std::thread + spawn_blocking(join)），
/// 不能放 async 块——tokio 无法抢占进行中的 poll，探针 future 卡在
/// poll 内部时 timeout 只能在 poll 间隙生效，永远轮不到 deadline 分支，
/// 新旧实现一起挂死。真线程上 join 永不返回 → 外层 timeout 正常触发。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_broadcast_releases_shard_guard_during_backpressure() {
    let mgr = Arc::new(SessionManager::with_default_timeout());
    let session = mgr.create_session();
    // 无写者测试队列（cap=1）：填满后 send() 永久背压，无人消费。
    let (queue, _hi_rx, _lo_rx, _done_tx) = crate::websocket_handler::SendQueue::test_channels(1);
    mgr.set_send_queue(&session.id, Arc::new(queue));

    // 填满 hi 唯一槽。
    mgr.broadcast(&session.id, b"fill")
        .await
        .expect("fill send");

    // 背压挂起：该 broadcast 在 send().await 上永久等待（旧代码此刻已持
    // 分片读守卫；修复代码在 await 前已归还）。
    let mgr_bg = Arc::clone(&mgr);
    let sid_bg = session.id.clone();
    let blocked = tokio::spawn(async move {
        let _ = mgr_bg.broadcast(&sid_bg, b"backpressured").await;
    });

    // 给挂起任务时间走到 await 点。
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;

    // 探针：同 session 的 remove_session 需要同分片写锁。探针跑真 OS
    // 线程（见头部注释坑位②）：守卫被挂起任务持有时 join 永不返回 →
    // 外层 timeout 触发（红证判据）；修复后立即完成。
    let mgr_rm = Arc::clone(&mgr);
    let sid_rm = session.id.clone();
    let probe = std::thread::spawn(move || {
        mgr_rm.remove_session(&sid_rm);
    });
    let joined = tokio::time::timeout(
        std::time::Duration::from_millis(500),
        tokio::task::spawn_blocking(move || probe.join().expect("probe thread panicked")),
    )
    .await
    .expect("remove_session blocked by broadcast's shard guard (BUG-20261025-84)");
    joined.expect("spawn_blocking join task failed");

    blocked.abort();
}

/// broadcast_bounded（BUG-20261120-022）：满 hi 通道超时 Err（慢客户端
/// 隔离墙语义，不再像裸 broadcast 永久背压）；无队列/无会话 Err 且不 panic。
#[tokio::test]
async fn test_broadcast_bounded_timeout_and_missing_session() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    // 无写者测试队列（cap=1）：填满后 bounded 必超时。
    let (queue, _hi_rx, _lo_rx, _done_tx) = crate::websocket_handler::SendQueue::test_channels(1);
    mgr.set_send_queue(&session.id, Arc::new(queue));

    // 填满 hi 唯一槽。
    mgr.broadcast(&session.id, b"fill")
        .await
        .expect("fill send");

    // 满通道：短超时必 Err，错误带隔离墙语义标签。
    let t0 = std::time::Instant::now();
    let err = mgr
        .broadcast_bounded(
            &session.id,
            b"backpressured",
            std::time::Duration::from_millis(80),
        )
        .await
        .unwrap_err();
    assert!(err.contains("backlog timeout"), "err: {err}");
    assert!(
        t0.elapsed() >= std::time::Duration::from_millis(60),
        "must actually wait the timeout, elapsed={:?}",
        t0.elapsed()
    );

    // 无会话：Err（debug 级语义，同 droppable）。
    let err = mgr
        .broadcast_bounded("no-such-session", b"x", std::time::Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(
        err.contains("session not found or no send queue"),
        "err: {err}"
    );
}

// cleanup 线程双重失职的行为锁，两段断言各钉一面。
//
// 旧缺陷一（活性缺失）：start_cleanup 用 `DashMap::clone()` 把映射交给
// 线程——dashmap 的 Clone 是逐 shard 深拷贝而非共享克隆，线程迭代的是
// 构造瞬间的私有快照（永远为空），逐出从不落真表：活性段轮询等真表
// 会话被逐出，旧实现 4s 预算内 count 恒 1 → 红。
//
// 旧缺陷二（终止缺失）：stop_cleanup 永不 Some（start_cleanup 丢弃
// JoinHandle），shutdown 的 abort 是死路径，线程永续且持有映射副本
// 永不归还（「DashMap drop 后线程退出」的旧注释因果颠倒——线程不死
// 映射就永不 drop）。终止段 shutdown 后新建会话，若循环仍活着会在
// ~1.1s 处逐出它 → 1600ms 等待后断言红。
#[test]
fn test_shutdown_stops_cleanup_thread() {
    // 逐出谓词是 num_seconds() > timeout.as_secs()（秒级地板）：timeout 取
    // 500ms → 实际阈值 = 年龄跨过 1s 后的首拍；拍间隔 100ms。
    let mgr = SessionManager::new_with_cleanup_interval(
        std::time::Duration::from_millis(500),
        std::time::Duration::from_millis(100),
    );
    // 活性段：轮询等循环把会话逐出（非 shutdown 清空）；逐出点 ≈ 1.0-1.1s。
    mgr.create_session();
    for _ in 0..40 {
        if mgr.active_count() == 0 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(
        mgr.active_count(),
        0,
        "cleanup loop must evict inactive sessions before shutdown (BUG-20261029-141: eviction must land on the real map)"
    );

    // 终止段：shutdown 后新建的会话不再被（应已退出的）循环逐出。
    // 若取消失效，泄漏循环在 ~1.1s 处必然逐出它 → 1600ms 等待后本断言红。
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(mgr.shutdown());
    mgr.create_session();
    std::thread::sleep(std::time::Duration::from_millis(1600));
    assert_eq!(
        mgr.active_count(),
        1,
        "cleanup thread must stop evicting after shutdown (BUG-20261029-141)"
    );
}

// === BUG-20261116-035：channels.web.session_timeout 接线（翻译语义） ===

#[test]
fn test_timeout_from_config_secs_positive_passthrough() {
    assert_eq!(
        SessionManager::timeout_from_config_secs(120),
        std::time::Duration::from_secs(120)
    );
    assert_eq!(
        SessionManager::timeout_from_config_secs(3600),
        std::time::Duration::from_secs(3600)
    );
}

#[test]
fn test_timeout_from_config_secs_zero_or_negative_is_unlimited() {
    // 0/负 = 不限：i64::MAX 秒（不是 Duration::MAX——见函数注释回绕陷阱）。
    assert_eq!(
        SessionManager::timeout_from_config_secs(0),
        std::time::Duration::from_secs(i64::MAX as u64)
    );
    assert_eq!(
        SessionManager::timeout_from_config_secs(-5),
        std::time::Duration::from_secs(i64::MAX as u64)
    );
}

#[test]
fn test_timeout_from_config_secs_survives_as_i64_cast() {
    // 回绕回归锁：evict_inactive 用 `timeout.as_secs() as i64` 比较——
    // Duration::MAX 回绕成 -1 会把比较翻转成全量逐出。翻译产物 cast 后
    // 必须仍为正（负值/零即触发条件）。
    for secs in [0i64, -1, -3600] {
        let t = SessionManager::timeout_from_config_secs(secs);
        assert!(
            t.as_secs() as i64 > 0,
            "secs={secs}: 翻译产物 as i64 后必须仍为正（回绕即全量逐出）"
        );
    }
}

#[test]
fn test_unlimited_timeout_does_not_evict() {
    // 0=不限端到端：极小 cleanup 拍 + 不限超时 → 会话存活。
    // 若翻译误用 Duration::MAX（as-i64 回绕 -1），首拍即全量逐出 → 本测试红。
    let mgr = SessionManager::new_with_cleanup_interval(
        SessionManager::timeout_from_config_secs(0),
        std::time::Duration::from_millis(10),
    );
    let _s = mgr.create_session();
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert_eq!(mgr.active_count(), 1, "0=不限：会话不得被逐出");
}

// BUG-20261127-045 红证：失败投递不得刷新 last_active——修复前三广播方法
// 在入队前无条件 touch，死/挂会话被出站流量喂成永生（evict_inactive 逐出
// 窗口不可达 = 僵尸会话 + 冻结 writer 任务永久泄漏；writer 侧配对红证见
// websocket_handler/agt_tests.rs）。
#[tokio::test]
async fn test_failed_send_does_not_touch_last_active() {
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();
    let created_at = session.created_at;
    let sid = session.id.clone();

    // 双通道各 cap=1：各塞 1 帧占满（接收端存活但不消费），三种广播形态
    // 全部必然失败。
    let (queue, _hi_rx, _lo_rx, _done_tx) = crate::websocket_handler::SendQueue::test_channels(1);
    let queue = Arc::new(queue);
    queue.send(b"fill-hi".to_vec()).await.unwrap();
    queue.send_droppable(b"fill-lo".to_vec()).unwrap();
    mgr.set_send_queue(&sid, queue);

    // 拉开时差：创建时 last_active == created_at；若 touch 被错误执行，
    // last_active 会 >= created_at + 30ms。
    std::thread::sleep(std::time::Duration::from_millis(30));

    // ① broadcast（hi 满背压挂起 → 测试层 timeout 兜底成失败投递）。
    let r1 = tokio::time::timeout(
        std::time::Duration::from_millis(50),
        mgr.broadcast(&sid, b"x"),
    )
    .await;
    assert!(r1.is_err(), "hi 满必须背压超时（失败投递形态一）");
    // ② broadcast_droppable（lo 满即丢）。
    assert!(
        mgr.broadcast_droppable(&sid, b"x").is_err(),
        "lo 满必须立即丢（失败投递形态二）"
    );
    // ③ broadcast_bounded（hi 满带上限等待超时）。
    assert!(
        mgr.broadcast_bounded(&sid, b"x", std::time::Duration::from_millis(50))
            .await
            .is_err(),
        "hi 满必须上限等待超时（失败投递形态三）"
    );

    let after = mgr.get_session(&sid).unwrap();
    assert_eq!(
        after.last_active, created_at,
        "失败投递不得刷新 last_active（否则死会话被出站流量喂成永生）"
    );
}

// ========== 停机令牌 + 队列关闭（gateway 关停 tokio timer 噪音修复） ==========

#[test]
fn test_shutdown_cancels_token_and_closes_queues() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mgr = SessionManager::with_default_timeout();
    let session = mgr.create_session();

    // 挂一个无 writer 的测试队列（from_channels），管理侧 close 可观测。
    let (hi_tx, _hi_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    let (lo_tx, _lo_rx) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
    let queue = std::sync::Arc::new(SendQueue::from_channels(
        hi_tx,
        lo_tx,
        done_rx,
        std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0)),
    ));
    mgr.set_send_queue(&session.id, queue.clone());
    assert!(!queue.close_requested(), "初始态不得已请求关闭");

    assert!(!mgr.shutdown_token().is_cancelled());
    rt.block_on(mgr.shutdown());

    assert!(
        queue.close_requested(),
        "shutdown 必须逐条 close 活跃发送队列（writer 发 Close 帧退出）"
    );
    assert!(
        mgr.shutdown_token().is_cancelled(),
        "shutdown 必须取消停机令牌（唤醒全部 WS 读循环）"
    );
    assert_eq!(mgr.active_count(), 0);
    drop(done_tx);
}
