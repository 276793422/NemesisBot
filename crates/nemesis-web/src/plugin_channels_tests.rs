//! per-plugin 独立事件通道注册表 + SSE 路由单测。

use super::*;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

#[test]
fn validate_channel_name_enforces_url_safe_charset() {
    assert!(validate_channel_name("plugin_alpha").is_ok());
    assert!(validate_channel_name("my-plugin-1").is_ok());
    assert!(validate_channel_name("").is_err());
    assert!(validate_channel_name("Upper").is_err());
    assert!(validate_channel_name("../escape").is_err());
    assert!(validate_channel_name("a/b").is_err());
    assert!(validate_channel_name("has space").is_err());
    assert!(validate_channel_name(&"a".repeat(65)).is_err());
}

#[test]
fn per_plugin_hubs_are_physically_isolated_with_independent_seq() {
    let name_a = "test_iso_alpha";
    let name_b = "test_iso_beta";
    let _ = unregister_plugin_event_hub(name_a);
    let _ = unregister_plugin_event_hub(name_b);

    let hub_a = register_plugin_event_hub(name_a).expect("注册 alpha 应成功");
    let hub_b = register_plugin_event_hub(name_b).expect("注册 beta 应成功");
    // 幂等注册返回同一 Arc 实例
    let hub_a2 = register_plugin_event_hub(name_a).unwrap();
    assert!(Arc::ptr_eq(&hub_a, &hub_a2));
    assert!(!Arc::ptr_eq(&hub_a, &hub_b));

    let mut rx_a = hub_a.subscribe();
    let mut rx_b = hub_b.subscribe();

    // alpha 连发两条，beta 发一条——seq 各自从 1 起、互相收不到对方事件
    hub_a.publish("alpha.one", serde_json::json!({"v": 1}));
    hub_a.publish("alpha.two", serde_json::json!({"v": 2}));
    hub_b.publish("beta.one", serde_json::json!({"v": 99}));

    let ev_a1 = rx_a.try_recv().expect("alpha 应收到第 1 条");
    let ev_a2 = rx_a.try_recv().expect("alpha 应收到第 2 条");
    assert!(rx_a.try_recv().is_err(), "alpha 不得收到 beta 事件");
    assert_eq!(ev_a1.seq, 1);
    assert_eq!(ev_a1.event_type, "alpha.one");
    assert_eq!(ev_a2.seq, 2);

    let ev_b1 = rx_b.try_recv().expect("beta 应收到自己事件");
    assert!(rx_b.try_recv().is_err(), "beta 不得收到 alpha 事件");
    assert_eq!(ev_b1.seq, 1, "beta 的 seq 域独立从 1 起，不受 alpha 影响");
    assert_eq!(ev_b1.event_type, "beta.one");

    assert!(list_plugin_event_hubs().contains(&name_a.to_string()));
    assert!(list_plugin_event_hubs().contains(&name_b.to_string()));

    // 清理：注销同时触发 shutdown_token
    assert!(unregister_plugin_event_hub(name_a));
    assert!(hub_a.is_shutting_down());
    assert!(!hub_b.is_shutting_down(), "注销 alpha 不得波及 beta");
    assert!(unregister_plugin_event_hub(name_b));
    assert!(get_plugin_event_hub(name_a).is_none());
}

#[tokio::test]
async fn plugin_events_stream_route_returns_404_unregistered_and_200_sse_registered() {
    let name = "test_sse_route_plugin";
    let _ = unregister_plugin_event_hub(name);

    let server = crate::server::WebServer::new(crate::server::WebServerConfig {
        auth_token: String::new(),
        ..Default::default()
    });
    let app = server.build_router();

    // 1. 未注册插件 → 404 Not Found（绝不静默回落主 EventHub）
    let resp_missing = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("/api/plugins/{name}/events/stream"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        resp_missing.status(),
        StatusCode::NOT_FOUND,
        "未注册插件的 SSE 通道必须诚实 404"
    );

    // 2. 注册后 → 200 text/event-stream，且主 EventHub 发事件不会混入本插件流
    let hub = register_plugin_event_hub(name).unwrap();
    server
        .event_hub()
        .publish("host.noise", serde_json::json!({"from": "main"}));
    hub.publish("plugin.ready", serde_json::json!({"ok": true}));

    let resp_ok = app
        .oneshot(
            Request::builder()
                .uri(format!("/api/plugins/{name}/events/stream"))
                .header("last-event-id", "0")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_ok.status(), StatusCode::OK);
    let ct = resp_ok
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        ct.contains("text/event-stream"),
        "应为 SSE content-type，实际: {ct}"
    );

    // 逐帧读取前两块（heartbeat + 重放的 plugin.ready），随后触发停机让流收尾
    use futures::StreamExt;
    let mut data_stream = resp_ok.into_body().into_data_stream();
    let mut collected = String::new();
    for _ in 0..2 {
        let chunk = tokio::time::timeout(std::time::Duration::from_secs(2), data_stream.next())
            .await
            .expect("读取 SSE 帧不应超时")
            .expect("流不应提前结束")
            .expect("帧解码应成功");
        collected.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(
        collected.contains("event: heartbeat"),
        "首帧应含 heartbeat，实际: {collected:?}"
    );
    assert!(
        collected.contains("event: plugin.ready"),
        "应重放本插件事件 plugin.ready，实际: {collected:?}"
    );
    assert!(
        !collected.contains("host.noise"),
        "主 EventHub 事件不得串入插件独立 SSE 流，实际: {collected:?}"
    );
    drop(data_stream);
    assert_eq!(
        hub.subscriber_count(),
        0,
        "流 drop 后 RAII subscription_guard 应归还订阅计数"
    );

    unregister_plugin_event_hub(name);
}
