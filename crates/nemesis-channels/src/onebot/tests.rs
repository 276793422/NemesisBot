use super::*;

fn test_bus() -> broadcast::Sender<InboundMessage> {
    let (tx, _) = broadcast::channel(256);
    tx
}

#[tokio::test]
async fn test_onebot_channel_new_validates() {
    let config = OneBotConfig {
        ws_url: String::new(),
        access_token: None,
        reconnect_interval: 0,
        group_trigger_prefix: Vec::new(),
        allow_from: Vec::new(),
    };
    assert!(OneBotChannel::new(config, test_bus()).is_err());
}

#[tokio::test]
async fn test_onebot_channel_lifecycle() {
    let config = OneBotConfig {
        ws_url: "ws://localhost:6700".to_string(),
        access_token: None,
        reconnect_interval: 30,
        group_trigger_prefix: Vec::new(),
        allow_from: Vec::new(),
    };
    let ch = OneBotChannel::new(config, test_bus()).unwrap();
    assert_eq!(ch.name(), "onebot");

    ch.start().await.unwrap();
    assert!(*ch.running.read());

    ch.stop().await.unwrap();
    assert!(!*ch.running.read());
}

#[test]
fn test_dedup_ring() {
    let mut ring = DedupRing::new(4);
    assert!(!ring.check_and_add("a"));
    assert!(ring.check_and_add("a"));
    assert!(!ring.check_and_add("b"));
    assert!(!ring.check_and_add("c"));
    assert!(!ring.check_and_add("d"));
    // "a" should be evicted now
    assert!(!ring.check_and_add("e"));
    assert!(ring.check_and_add("b")); // still in ring
}

#[test]
fn test_parse_json_int64() {
    assert_eq!(
        OneBotChannel::parse_json_int64(&serde_json::json!(12345)),
        Some(12345)
    );
    assert_eq!(
        OneBotChannel::parse_json_int64(&serde_json::json!("12345")),
        Some(12345)
    );
    assert_eq!(
        OneBotChannel::parse_json_int64(&serde_json::json!(null)),
        None
    );
}

#[test]
fn test_parse_message_segments_string() {
    let config = OneBotConfig {
        ws_url: "ws://localhost:6700".to_string(),
        access_token: None,
        reconnect_interval: 0,
        group_trigger_prefix: Vec::new(),
        allow_from: Vec::new(),
    };
    let ch = OneBotChannel::new(config, test_bus()).unwrap();
    ch.set_self_id(12345);

    let result = ch.parse_message_segments(&serde_json::json!("hello world"));
    assert_eq!(result.text, "hello world");
    assert!(!result.is_bot_mentioned);
}

#[test]
fn test_parse_message_segments_with_at() {
    let config = OneBotConfig {
        ws_url: "ws://localhost:6700".to_string(),
        access_token: None,
        reconnect_interval: 0,
        group_trigger_prefix: Vec::new(),
        allow_from: Vec::new(),
    };
    let ch = OneBotChannel::new(config, test_bus()).unwrap();
    ch.set_self_id(12345);

    let result = ch.parse_message_segments(&serde_json::json!("[CQ:at,qq=12345] hello"));
    assert!(result.is_bot_mentioned);
    assert_eq!(result.text, "hello");
}

#[test]
fn test_check_group_trigger_mentioned() {
    let config = OneBotConfig {
        ws_url: "ws://localhost:6700".to_string(),
        access_token: None,
        reconnect_interval: 0,
        group_trigger_prefix: vec!["/bot".to_string()],
        allow_from: Vec::new(),
    };
    let ch = OneBotChannel::new(config, test_bus()).unwrap();

    let (triggered, content) = ch.check_group_trigger("hello", true);
    assert!(triggered);
    assert_eq!(content, "hello");
}

#[test]
fn test_check_group_trigger_prefix() {
    let config = OneBotConfig {
        ws_url: "ws://localhost:6700".to_string(),
        access_token: None,
        reconnect_interval: 0,
        group_trigger_prefix: vec!["/bot".to_string()],
        allow_from: Vec::new(),
    };
    let ch = OneBotChannel::new(config, test_bus()).unwrap();

    let (triggered, content) = ch.check_group_trigger("/bot hello", false);
    assert!(triggered);
    assert_eq!(content, "hello");
}

#[test]
fn test_build_send_request() {
    let config = OneBotConfig {
        ws_url: "ws://localhost:6700".to_string(),
        access_token: None,
        reconnect_interval: 0,
        group_trigger_prefix: Vec::new(),
        allow_from: Vec::new(),
    };
    let ch = OneBotChannel::new(config, test_bus()).unwrap();

    let (action, _) = ch.build_send_request("group:12345", "hello").unwrap();
    assert_eq!(action, "send_group_msg");

    let (action, _) = ch.build_send_request("private:67890", "hello").unwrap();
    assert_eq!(action, "send_private_msg");
}

#[test]
fn test_next_echo() {
    let config = OneBotConfig {
        ws_url: "ws://localhost:6700".to_string(),
        access_token: None,
        reconnect_interval: 0,
        group_trigger_prefix: Vec::new(),
        allow_from: Vec::new(),
    };
    let ch = OneBotChannel::new(config, test_bus()).unwrap();

    let echo1 = ch.next_echo();
    let echo2 = ch.next_echo();
    assert_ne!(echo1, echo2);
    assert!(echo1.starts_with("api_"));
}

/// BUG-20261113-149：allow_from 白名单判定（家族惯例：空 = 全放行；
/// 精确匹配 QQ user_id；群/私聊一致按发送者判）。
#[test]
fn test_bug149_sender_allowed() {
    let allowlist = vec!["10001".to_string(), "10002".to_string()];

    // 空 = 全放行
    assert!(OneBotChannel::sender_allowed(&[], "99999"));
    // 白名单内
    assert!(OneBotChannel::sender_allowed(&allowlist, "10001"));
    assert!(OneBotChannel::sender_allowed(&allowlist, "10002"));
    // 白名单外（含前缀不匹配形态——判据是精确相等，不是 starts_with）
    assert!(!OneBotChannel::sender_allowed(&allowlist, "99999"));
    assert!(!OneBotChannel::sender_allowed(&allowlist, "1000"));
}

// ===========================================================================
// BUG-20261115-016 回归锁：半死 WS 连接（对端零窗口/进程挂起）上的单帧写必须
// 有界超时（历史：写锁跨无界 sink.send → 出站派发循环停摆 + 清理臂/重连臂
// 抢锁同样挂起 = 三重级联死锁）。
// 形态：ws_send_bounded 泛型 S 用 duplex(64) 传输——对端永不 poll，客户端帧
// 写满 64 字节缓冲后在 tokio 层永远 pending；start_paused 虚拟时钟在运行时
// 空闲时自动推进到超时 deadline——确定性、真实耗时毫秒级。不走真实 TCP：
// Windows loopback RLS 快路径内核缓冲可达 MB 级（SO_SNDBUF 也不被尊重），
// 真实挂起形态跨平台不可复现。
// ===========================================================================

#[tokio::test(start_paused = true)]
async fn test_bug016_bounded_send_times_out_on_wedged_transport() {
    use futures::StreamExt;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::protocol::Role;

    let (client_io, server_io) = tokio::io::duplex(64);
    let server =
        tokio_tungstenite::WebSocketStream::from_raw_socket(server_io, Role::Server, None).await;
    let (_never_read, _never_write) = server.split();
    let ws =
        tokio_tungstenite::WebSocketStream::from_raw_socket(client_io, Role::Client, None).await;
    let (mut sink, _stream) = ws.split();

    let started = std::time::Instant::now();
    let outcome = OneBotChannel::ws_send_bounded(&mut sink, Message::Text("x".repeat(4096).into()))
        .await
        .expect("挂死传输上的写必须返回 TimedOut 而非 Err/永久挂起");
    assert!(
        matches!(outcome, super::BoundedSend::TimedOut),
        "必须命中超时臂而非 Sent: {outcome:?}"
    );
    // 虚拟时钟推进：真实耗时必须远小于超时上限（无真实等待）
    assert!(
        started.elapsed() < std::time::Duration::from_secs(super::WS_SEND_TIMEOUT_SECS),
        "超时应由虚拟时钟触发，真实耗时 {:?} 异常",
        started.elapsed()
    );
}

/// 清槽后的快速失败语义：send 对空槽必须立刻报 not connected
/// （无界时代挂死连接的第二发 send 是第二次永久挂起）。
#[tokio::test]
async fn test_bug016_send_with_cleared_slot_fails_fast_not_connected() {
    let config = OneBotConfig {
        ws_url: "ws://127.0.0.1:1".to_string(),
        access_token: None,
        reconnect_interval: 0,
        group_trigger_prefix: Vec::new(),
        allow_from: Vec::new(),
    };
    let ch = OneBotChannel::new(config, test_bus()).unwrap();
    *ch.running.write() = true;
    // 槽位为 None（超时臂清槽后的形态）
    assert!(ch.ws_sink.read().await.is_none());

    let err = ch
        .send(OutboundMessage {
            channel: "onebot".to_string(),
            chat_id: "private:1".to_string(),
            content: "hi".to_string(),
            message_type: String::new(),
            meta: Default::default(),
        })
        .await
        .expect_err("空槽 send 必须快速失败");
    assert!(
        format!("{err}").contains("not connected"),
        "空槽应报 not connected: {err}"
    );
}

/// BUG-20261125-019 回归锁：start/stop 必须维护 base running 旗标 + 幂等双启
/// 守卫（BUG-20261121-050 同构家族横向扫漏网补齐——manager 的 start_all 守卫 /
/// any_channel_running / status 上报三消费点都读 trait is_running）。
/// 服务端点指 loopback 死端口（后台 receive loop 连接失败零外网，start 本体
/// 不阻塞）；二次 start 走幂等守卫诚实跳过（不 spawn 第二个 receive loop）。
#[tokio::test]
async fn b019_start_stop_maintain_base_running_flag_and_guard_duplicate_start() {
    let config = OneBotConfig {
        ws_url: "ws://127.0.0.1:1".to_string(),
        access_token: None,
        reconnect_interval: 1,
        group_trigger_prefix: Vec::new(),
        allow_from: Vec::new(),
    };
    let (tx, _) = tokio::sync::broadcast::channel(16);
    let ch = OneBotChannel::new(config, tx).unwrap();
    assert!(!ch.base.is_running());

    ch.start().await.unwrap();
    assert!(
        ch.base.is_running(),
        "start 后 trait is_running 必须为 true（BUG-20261125-019）"
    );
    ch.start().await.unwrap();
    assert!(ch.base.is_running());

    ch.stop().await.unwrap();
    assert!(
        !ch.base.is_running(),
        "stop 后 trait is_running 必须为 false"
    );
}
// ---------------------------------------------------------------------------
// D4-A 批次一（R6110 立案，2026-12-14 用户裁决 A）：peer_kind/peer_id 路由
// 元数据契约履约回归——群聊恒 per-peer（session_key 含 peerID），私聊
// direct（dm_scope Main 设计不动）。
// ---------------------------------------------------------------------------

#[test]
fn test_peer_routing_metadata() {
    // 群聊：peer=group+gid。
    let m = OneBotChannel::peer_routing_metadata(true, Some("12345"), "u1", "group:12345");
    assert_eq!(m.get("peer_kind").unwrap(), "group");
    assert_eq!(m.get("peer_id").unwrap(), "12345");

    // 群聊 group_id 缺席（异常形态）：回落 chat_id 保守。
    let m2 = OneBotChannel::peer_routing_metadata(true, None, "u1", "group:999");
    assert_eq!(m2.get("peer_kind").unwrap(), "group");
    assert_eq!(m2.get("peer_id").unwrap(), "group:999");

    // 私聊：peer=direct+QQ 号。
    let m3 = OneBotChannel::peer_routing_metadata(false, None, "u7", "private:u7");
    assert_eq!(m3.get("peer_kind").unwrap(), "direct");
    assert_eq!(m3.get("peer_id").unwrap(), "u7");
}

// ---------------------------------------------------------------------------
// BUG-20261221-051：API 应答判定（此前 echo 应答帧整帧丢弃，send 写完
// socket 即 Ok，实现合失败伪装成功）。judge_api_response 纯函数单测。
// ---------------------------------------------------------------------------

#[test]
fn bug051_judge_api_response_retcode_semantics() {
    // retcode 0 = 成功
    assert!(
        OneBotChannel::judge_api_response(serde_json::json!({
            "echo": "e1", "status": "ok", "retcode": 0, "data": {}
        }))
        .is_ok()
    );

    // retcode 1 / status=async = 异步受理（成功语义）
    assert!(
        OneBotChannel::judge_api_response(serde_json::json!({
            "echo": "e2", "status": "async", "retcode": 1
        }))
        .is_ok()
    );

    // retcode 非 0/1 = 失败（OneBot v11 failed 族）
    let err = OneBotChannel::judge_api_response(serde_json::json!({
        "echo": "e3", "status": "failed", "retcode": 1404, "wording": "invalid params"
    }))
    .expect_err("retcode=1404 必须判失败");
    assert!(
        format!("{err}").contains("1404"),
        "错误信息必须带 retcode: {err}"
    );
    assert!(format!("{err}").contains("invalid params"));

    // retcode 缺席：status=ok/async 兜底成功；其余判失败
    assert!(
        OneBotChannel::judge_api_response(serde_json::json!({
            "echo": "e4", "status": "ok"
        }))
        .is_ok()
    );
    assert!(
        OneBotChannel::judge_api_response(serde_json::json!({
            "echo": "e5"
        }))
        .is_err(),
        "retcode 与 status 双缺 = 判失败，不赌"
    );
}
