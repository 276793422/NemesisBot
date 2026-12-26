//! [`crate::ws_hub`] 单元测试——信封配对全链经
//! [`crate::websocket_handler::SendQueue::test_channels`] 假队列驱动
//! （无 socket：hi 通道手动收帧 = 下行信封可断言，on_upstream 回注 =
//! 上行响应注入）。

use std::sync::Arc;
use std::time::Duration;

use super::ConsumerHub;
use crate::websocket_handler::SendQueue;

/// 登记一条测试连接并返回（hub, 下行帧接收端）。
fn hub_with_conn(session: &str) -> (Arc<ConsumerHub>, tokio::sync::mpsc::Receiver<Vec<u8>>) {
    let hub = Arc::new(ConsumerHub::new());
    let (queue, hi_rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    let sink = Arc::new(queue);
    hub.on_upstream(session, &sink, "{\"event\":\"hello-probe\"}");
    (hub, hi_rx)
}

/// 从 hi 通道收一帧并解析出 reqId（断言信封形状）。await 收帧 = spawn 的
/// request 任务已把 pending 挂好（帧发送先于响应注入的确定性锚）。
async fn recv_frame(hi_rx: &mut tokio::sync::mpsc::Receiver<Vec<u8>>) -> (u64, serde_json::Value) {
    let bytes = hi_rx.recv().await.expect("request frame should be queued");
    let v: serde_json::Value = serde_json::from_slice(&bytes).expect("frame is JSON");
    let req_id = v
        .get("reqId")
        .and_then(|x| x.as_u64())
        .expect("reqId field");
    (req_id, v.clone())
}

#[tokio::test]
async fn request_response_roundtrip() {
    let (hub, mut hi_rx) = hub_with_conn("sess-a");
    let task = tokio::spawn({
        let hub = hub.clone();
        async move { hub.request("PING", Duration::from_secs(5)).await }
    });
    let (req_id, frame) = recv_frame(&mut hi_rx).await;
    assert_eq!(frame.get("line").and_then(|x| x.as_str()), Some("PING"));
    let sink = {
        // register 用的 sink 已在 hub 里；重建同型引用（session 匹配即可配对）
        let (q, _hi, _lo, _d) = SendQueue::test_channels(16);
        Arc::new(q)
    };
    hub.on_upstream(
        "sess-a",
        &sink,
        &serde_json::json!({"reqId": req_id, "reply": "PONG"}).to_string(),
    );
    assert_eq!(task.await.expect("task joins"), Ok("PONG".to_string()));
}

#[tokio::test]
async fn request_error_frame_maps_to_err() {
    let (hub, mut hi_rx) = hub_with_conn("sess-a");
    let task = tokio::spawn({
        let hub = hub.clone();
        async move { hub.request("ACT", Duration::from_secs(5)).await }
    });
    let (req_id, _) = recv_frame(&mut hi_rx).await;
    let (q, _hi, _lo, _d) = SendQueue::test_channels(16);
    hub.on_upstream(
        "sess-a",
        &Arc::new(q),
        &serde_json::json!({"reqId": req_id, "error": "boom"}).to_string(),
    );
    assert_eq!(task.await.expect("task joins"), Err("boom".to_string()));
}

#[tokio::test(start_paused = true)]
async fn request_timeout_and_late_response_dropped() {
    let (hub, _hi_rx) = hub_with_conn("sess-a");
    let started = tokio::spawn({
        let hub = hub.clone();
        async move { hub.request("SLOW", Duration::from_millis(50)).await }
    });
    let err = started
        .await
        .expect("task joins")
        .expect_err("should time out");
    assert!(err.contains("timeout"), "unexpected error: {err}");
    // 晚到响应（等待方已摘）→ 静默丢弃不 panic。
    let (q, _hi, _lo, _d) = SendQueue::test_channels(16);
    hub.on_upstream(
        "sess-a",
        &Arc::new(q),
        &serde_json::json!({"reqId": 999, "reply": "late"}).to_string(),
    );
}

#[tokio::test]
async fn request_without_connection_rejected() {
    let hub = ConsumerHub::new();
    let err = hub
        .request("X", Duration::from_secs(1))
        .await
        .expect_err("no connection");
    assert_eq!(err, "no active consumer connection");
}

#[tokio::test]
async fn disconnect_fails_pending_request() {
    let (hub, mut hi_rx) = hub_with_conn("sess-a");
    let task = tokio::spawn({
        let hub = hub.clone();
        async move { hub.request("WAIT", Duration::from_secs(5)).await }
    });
    let _frame = recv_frame(&mut hi_rx).await;
    hub.on_disconnect("sess-a");
    let err = task.await.expect("task joins").expect_err("link lost");
    assert!(err.contains("link lost"), "unexpected error: {err}");
}

#[tokio::test]
async fn disconnect_other_session_keeps_connection() {
    let (hub, _hi_rx) = hub_with_conn("sess-a");
    hub.on_disconnect("sess-b");
    assert!(hub.has_connection());
    hub.on_disconnect("sess-a");
    assert!(!hub.has_connection());
}

#[tokio::test]
async fn events_dispatch_to_handler_in_order() {
    let (hub, _hi_rx) = hub_with_conn("sess-a");
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    hub.set_event_handler(Arc::new(move |raw: &str| {
        let _ = tx.send(raw.to_string());
    }));
    let (q, _hi, _lo, _d) = SendQueue::test_channels(16);
    let sink = Arc::new(q);
    hub.on_upstream("sess-a", &sink, "{\"event\":\"chat\",\"text\":\"first\"}");
    hub.on_upstream("sess-a", &sink, "{\"event\":\"chat\",\"text\":\"second\"}");
    assert_eq!(
        rx.recv().expect("first event"),
        "{\"event\":\"chat\",\"text\":\"first\"}"
    );
    assert_eq!(
        rx.recv().expect("second event"),
        "{\"event\":\"chat\",\"text\":\"second\"}"
    );
}

#[tokio::test]
async fn event_without_handler_dropped_silently() {
    let (hub, _hi_rx) = hub_with_conn("sess-a");
    let (q, _hi, _lo, _d) = SendQueue::test_channels(16);
    // 无处理器（B1 暗路径）：事件帧 debug 丢弃，不 panic 不回复。
    hub.on_upstream(
        "sess-a",
        &Arc::new(q),
        "{\"event\":\"chat\",\"text\":\"x\"}",
    );
}

#[tokio::test]
async fn reconnect_replaces_session_and_fails_old_pending() {
    let (hub, mut hi_rx) = hub_with_conn("sess-old");
    let task = tokio::spawn({
        let hub = hub.clone();
        async move { hub.request("OLD", Duration::from_secs(5)).await }
    });
    let _frame = recv_frame(&mut hi_rx).await;
    // 新会话首帧上行 = 重连替换：旧 pending 就地失败化。
    let (q, _hi, _lo, _d) = SendQueue::test_channels(16);
    hub.on_upstream("sess-new", &Arc::new(q), "{\"event\":\"hello-probe\"}");
    let err = task
        .await
        .expect("task joins")
        .expect_err("old pending fails");
    assert!(err.contains("link lost"), "unexpected error: {err}");
    assert!(hub.has_connection());
}

#[tokio::test]
async fn bogus_reqid_does_not_disturb_pairing() {
    let (hub, mut hi_rx) = hub_with_conn("sess-a");
    let task = tokio::spawn({
        let hub = hub.clone();
        async move { hub.request("WAIT", Duration::from_millis(200)).await }
    });
    let (req_id, _) = recv_frame(&mut hi_rx).await;
    // 无等待方的 reqId（晚到/重复响应）静默丢弃，不干扰在途配对。
    let (q, _hi, _lo, _d) = SendQueue::test_channels(16);
    let sink = Arc::new(q);
    hub.on_upstream(
        "sess-a",
        &sink,
        &serde_json::json!({"reqId": 777, "reply": "bogus"}).to_string(),
    );
    // 正确 reqId 的响应仍正常兑现。
    hub.on_upstream(
        "sess-a",
        &sink,
        &serde_json::json!({"reqId": req_id, "reply": "paired"}).to_string(),
    );
    assert_eq!(task.await.expect("task joins"), Ok("paired".to_string()));
}

#[tokio::test]
async fn malformed_frames_dropped_without_panic() {
    let (hub, mut hi_rx) = hub_with_conn("sess-a");
    let (q, _hi, _lo, _d) = SendQueue::test_channels(16);
    let sink = Arc::new(q);
    hub.on_upstream("sess-a", &sink, "not-json-at-all");
    hub.on_upstream("sess-a", &sink, "[1,2,3]");
    hub.on_upstream("sess-a", &sink, "{\"reqId\": 1}"); // 无 reply/error 字段
    // 合法请求仍可正常收发（前面畸形帧未污染状态）。
    let task = tokio::spawn({
        let hub = hub.clone();
        async move { hub.request("PING", Duration::from_secs(5)).await }
    });
    let (req_id, _) = recv_frame(&mut hi_rx).await;
    hub.on_upstream(
        "sess-a",
        &sink,
        &serde_json::json!({"reqId": req_id, "reply": "ok"}).to_string(),
    );
    assert_eq!(task.await.expect("task joins"), Ok("ok".to_string()));
}

// --- 显式登记入口（on_connect 钩子，2026-12-26 B2 活体验收死等缺陷回归锁）---

#[tokio::test]
async fn explicit_register_enables_request_without_upstream_frame() {
    // 被动消费方形态：auth 成功（on_connect）即登记，之后对端不上行任何
    // Text 帧（心跳 Ping 不进 on_frame）——下行 request 必须直达。惰性
    // 登记对此形态永不生效（hub 恒空 → 恒 `no active consumer connection`）。
    let hub = Arc::new(ConsumerHub::new());
    let (queue, mut hi_rx, _lo_rx, _done_tx) = SendQueue::test_channels(16);
    hub.register("sess-passive", Arc::new(queue));
    assert!(hub.has_connection(), "显式登记后 hub 必须有账");

    let task = tokio::spawn({
        let hub = hub.clone();
        async move { hub.request("STATE", Duration::from_secs(5)).await }
    });
    let (req_id, frame) = recv_frame(&mut hi_rx).await;
    assert_eq!(frame.get("line").and_then(|x| x.as_str()), Some("STATE"));
    let (q, _hi, _lo, _d) = SendQueue::test_channels(16);
    hub.on_upstream(
        "sess-passive",
        &Arc::new(q),
        &serde_json::json!({"reqId": req_id, "reply": "state-ok"}).to_string(),
    );
    assert_eq!(
        task.await.expect("task joins"),
        Ok("state-ok".to_string()),
        "无上行帧的登记连接必须可达（死等缺陷回归锁）"
    );
}
