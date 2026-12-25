//! mattermost 通道测试：纯函数单测 + mock REST 出站形态断言 +
//! mock WS 网关入站全链路。真实 Mattermost 平台端到端挂账（无凭证）。

use super::*;

// ---------------------------------------------------------------------------
// 配置校验
// ---------------------------------------------------------------------------

#[test]
fn test_new_rejects_empty_base_url() {
    let (tx, _rx) = broadcast::channel(16);
    let config = MattermostConfig {
        base_url: "  ".to_string(),
        bot_token: "tok".to_string(),
        allow_from: vec![],
        channels: vec![],
    };
    let result = MattermostChannel::new(config, tx);
    assert!(result.is_err());
}

#[test]
fn test_new_rejects_bad_scheme() {
    let (tx, _rx) = broadcast::channel(16);
    let config = MattermostConfig {
        base_url: "mattermost.example.com".to_string(),
        bot_token: "tok".to_string(),
        allow_from: vec![],
        channels: vec![],
    };
    let result = MattermostChannel::new(config, tx);
    assert!(result.is_err(), "缺 http(s):// 前缀必须拒绝");
}

#[test]
fn test_new_rejects_empty_token() {
    let (tx, _rx) = broadcast::channel(16);
    let config = MattermostConfig {
        base_url: "https://mm.example.com".to_string(),
        bot_token: String::new(),
        allow_from: vec![],
        channels: vec![],
    };
    let result = MattermostChannel::new(config, tx);
    assert!(result.is_err());
}

#[test]
fn test_new_valid_config_and_name() {
    let (tx, _rx) = broadcast::channel(16);
    let config = MattermostConfig {
        base_url: "https://mm.example.com/".to_string(),
        bot_token: "tok".to_string(),
        allow_from: vec![],
        channels: vec![],
    };
    let ch = MattermostChannel::new(config, tx).unwrap();
    assert_eq!(ch.name(), "mattermost");
    assert!(!ch.is_running());
    assert!(!*ch.running.read(), "start 前不得标记 running");
}

// ---------------------------------------------------------------------------
// URL / chat_id / 鉴权帧
// ---------------------------------------------------------------------------

#[test]
fn test_ws_url_from_base() {
    assert_eq!(
        MattermostChannel::ws_url_from_base("https://mm.example.com"),
        "wss://mm.example.com/api/v4/websocket"
    );
    assert_eq!(
        MattermostChannel::ws_url_from_base("http://127.0.0.1:8065"),
        "ws://127.0.0.1:8065/api/v4/websocket"
    );
    // 尾斜杠去重，不产生双斜杠
    assert_eq!(
        MattermostChannel::ws_url_from_base("https://mm.example.com/"),
        "wss://mm.example.com/api/v4/websocket"
    );
}

#[test]
fn test_parse_chat_id() {
    let (channel, root) = MattermostChannel::parse_chat_id("chan42");
    assert_eq!(channel, "chan42");
    assert!(root.is_none());

    let (channel, root) = MattermostChannel::parse_chat_id("chan42/roo1");
    assert_eq!(channel, "chan42");
    assert_eq!(root.unwrap(), "roo1");
}

#[test]
fn test_build_auth_message() {
    let msg = MattermostChannel::build_auth_message("secret-tok");
    let v: serde_json::Value = serde_json::from_str(&msg).unwrap();
    assert_eq!(v["seq"], 1);
    assert_eq!(v["action"], "authentication_challenge");
    assert_eq!(v["data"]["token"], "secret-tok");
}

// ---------------------------------------------------------------------------
// 消息格式映射
// ---------------------------------------------------------------------------

#[test]
fn test_strip_bot_mention() {
    assert_eq!(
        MattermostChannel::strip_bot_mention("@testbot 帮我看下日志", "testbot"),
        "帮我看下日志"
    );
    // 未配置 username = 原样返回
    assert_eq!(
        MattermostChannel::strip_bot_mention("@other 你好", ""),
        "@other 你好"
    );
    // 只剥自身提及，其他用户提及保留
    assert_eq!(
        MattermostChannel::strip_bot_mention("@alice @testbot hi", "testbot"),
        "@alice hi"
    );
}

// ---------------------------------------------------------------------------
// 回归锁（BUG-20261125-034）：裸 @username 提及的边界感知剥离——朴素
// replace 会前缀吞并（@nemesis 被 @nem 吃掉）与词中吞并（email@nem）。

#[test]
fn b034_strip_mention_no_prefix_swallow() {
    // bot 名是另一用户名的前缀：提及 @nemesis（别的用户）不得被 @nem 剥掉
    assert_eq!(
        MattermostChannel::strip_bot_mention("@nemesis check this", "nem"),
        "@nemesis check this",
        "前缀吞并腐蚀正文"
    );
    // 词中（前一字符是 username 字符）：email@nem 不是提及
    assert_eq!(
        MattermostChannel::strip_bot_mention("email@nem to you", "nem"),
        "email@nem to you",
        "词中吞并腐蚀正文"
    );
    // 破折/下划线同族
    assert_eq!(
        MattermostChannel::strip_bot_mention("@nem-bot speaking", "nem"),
        "@nem-bot speaking"
    );
}

#[test]
fn b034_strip_mention_boundary_hits_still_stripped() {
    // 合法提及各形态照常剥离（边界感知不吞掉真提及）
    assert_eq!(MattermostChannel::strip_bot_mention("@nem hi", "nem"), "hi");
    // 尾随标点（非 username 字符）= 独立提及
    assert_eq!(
        MattermostChannel::strip_bot_mention("(@nem), help", "nem"),
        "(), help"
    );
    // 句尾无尾随字符
    assert_eq!(MattermostChannel::strip_bot_mention("hi @nem", "nem"), "hi");
    // 句中双提及
    assert_eq!(
        MattermostChannel::strip_bot_mention("@nem @nem ping", "nem"),
        "ping"
    );
    // 精确长名不受短名配置影响：bot=nemesis 配置下 @nemesis 正常剥
    assert_eq!(
        MattermostChannel::strip_bot_mention("@nemesis go", "nemesis"),
        "go"
    );
}

#[test]
fn b035_posted_garbage_post_string_drops_with_none() {
    // data.post 字符串非法 JSON → None 丢弃（修复前经 .ok()? 静默；
    // 修复后 warn 告警同路径，None 契约不变）
    let event = serde_json::json!({
        "event": "posted",
        "data": { "post": "not-valid-json{{" },
    });
    assert!(
        MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[]).is_none(),
        "垃圾 post 字符串必须丢弃（不得产出半残消息）"
    );
}

#[test]
fn test_format_mapping_markdown_passthrough() {
    let (tx, _rx) = broadcast::channel(16);
    let config = MattermostConfig {
        base_url: "https://mm.example.com".to_string(),
        bot_token: "tok".to_string(),
        allow_from: vec![],
        channels: vec![],
    };
    let ch = MattermostChannel::new(config, tx).unwrap();
    ch.set_bot_username("testbot".to_string());

    // 入站：markdown 恒等透传（代码块/粗体双端原生），仅剥提及
    let raw = "@testbot **bold** and `code`\n```rust\nfn main() {}\n```";
    let internal = ch.to_internal_text(raw);
    assert!(internal.starts_with("**bold**"), "提及已剥离: {internal}");
    assert!(internal.contains("```rust"), "代码块保留");

    // 出站：内部 markdown → Mattermost markdown 恒等透传
    let out = MattermostChannel::to_mattermost_markdown("  # 标题\n- 列表项  ");
    assert_eq!(out, "# 标题\n- 列表项");
}

// ---------------------------------------------------------------------------
// posted 事件解析
// ---------------------------------------------------------------------------

/// 构造标准 `posted` 事件（data.post 为官方序列化字符串形态）。
fn posted_event(post: serde_json::Value, sender_name: &str) -> serde_json::Value {
    serde_json::json!({
        "event": "posted",
        "data": {
            "channel_display_name": "Town Square",
            "channel_name": "town-square",
            "channel_id": post["channel_id"].as_str().unwrap_or("chan1"),
            "sender_name": sender_name,
            "post": post.to_string(),
        },
        "seq": 6,
    })
}

fn sample_post() -> serde_json::Value {
    serde_json::json!({
        "id": "post1",
        "create_at": 1700000000000i64,
        "user_id": "user1",
        "channel_id": "chan1",
        "root_id": "",
        "message": "hello from mattermost",
        "type": "",
        "props": {},
    })
}

/// 心跳 post（BUG-20261226-005 夹具）：id 与 message 带「会话-心跳」序号，
/// 内容唯一标记会话归属（`beat-<会话>-<序号>`）。
fn beat_post(session_idx: usize, n: usize) -> serde_json::Value {
    serde_json::json!({
        "id": format!("post-{session_idx}-{n}"),
        "create_at": 1700000000000i64,
        "user_id": "user1",
        "channel_id": "chan1",
        "root_id": "",
        "message": format!("beat-{session_idx}-{n}"),
        "type": "",
        "props": {},
    })
}

#[test]
fn test_parse_posted_event_basic() {
    let event = posted_event(sample_post(), "@alice");
    let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[])
        .expect("正常事件必须解析成功");
    assert_eq!(msg.channel, "mattermost");
    assert_eq!(msg.sender_id, "user1");
    assert_eq!(msg.chat_id, "chan1");
    assert_eq!(msg.content, "hello from mattermost");
    assert_eq!(msg.metadata.get("post_id").unwrap(), "post1");
    assert_eq!(msg.metadata.get("channel_name").unwrap(), "town-square");
    assert_eq!(msg.metadata.get("sender_name").unwrap(), "alice");
    assert!(!msg.metadata.contains_key("was_mentioned"));
}

#[test]
fn test_parse_posted_event_thread() {
    let mut post = sample_post();
    post["root_id"] = serde_json::json!("rootpost9");
    let event = posted_event(post, "@alice");
    let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[]).unwrap();
    assert_eq!(msg.chat_id, "chan1/rootpost9", "线程回复复合 chat_id");
    assert_eq!(msg.metadata.get("root_id").unwrap(), "rootpost9");
}

#[test]
fn test_parse_posted_event_post_as_object() {
    // 兼容非标准的对象形态（post 直接是对象而非字符串）
    let mut event = posted_event(sample_post(), "@alice");
    event["data"]["post"] = sample_post();
    let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[]).unwrap();
    assert_eq!(msg.content, "hello from mattermost");
}

#[test]
fn test_parse_posted_event_filters_own_echo() {
    let event = posted_event(sample_post(), "@testbot");
    // user_id == bot_user_id → 自己消息回声，必须过滤（死循环防线）
    let msg = MattermostChannel::parse_posted_event(&event, "user1", "testbot", &[], &[]);
    assert!(msg.is_none(), "自己的消息必须被过滤");
}

#[test]
fn test_parse_posted_event_filters_bot_and_webhook_props() {
    let mut post = sample_post();
    post["props"]["from_bot"] = serde_json::json!("true");
    let event = posted_event(post, "@somebot");
    let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[]);
    assert!(msg.is_none(), "from_bot 消息必须过滤");

    let mut post = sample_post();
    post["props"]["from_webhook"] = serde_json::json!("true");
    let event = posted_event(post, "@hook");
    let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[]);
    assert!(msg.is_none(), "from_webhook 消息必须过滤");
}

#[test]
fn test_parse_posted_event_filters_system_post() {
    let mut post = sample_post();
    post["type"] = serde_json::json!("system_join_channel");
    let event = posted_event(post, "@alice");
    let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[]);
    assert!(msg.is_none(), "系统消息必须过滤");
}

#[test]
fn test_parse_posted_event_empty_text() {
    let mut post = sample_post();
    post["message"] = serde_json::json!("");
    let event = posted_event(post, "@alice");
    let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[]);
    assert!(msg.is_none());
}

#[test]
fn test_parse_posted_event_mention_detection() {
    let mut post = sample_post();
    post["message"] = serde_json::json!("@testbot 帮我查下状态");
    let event = posted_event(post, "@alice");
    let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[]).unwrap();
    assert_eq!(msg.metadata.get("was_mentioned").unwrap(), "true");
    assert_eq!(msg.content, "帮我查下状态", "入站提及剥离");
}

#[test]
fn test_parse_posted_event_allow_from() {
    let event = posted_event(sample_post(), "@alice");

    // 不在白名单（按 user_id）→ 拒
    let msg = MattermostChannel::parse_posted_event(
        &event,
        "botid",
        "testbot",
        &["user9".to_string()],
        &[],
    );
    assert!(msg.is_none());

    // 白名单按用户名（含 @ 前缀形态）→ 放行
    let msg = MattermostChannel::parse_posted_event(
        &event,
        "botid",
        "testbot",
        &["@alice".to_string()],
        &[],
    );
    assert!(msg.is_some());

    // 空 = 全放行
    let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[]);
    assert!(msg.is_some());
}

#[test]
fn test_parse_posted_event_channel_filter() {
    // 按频道 ID 过滤
    let event = posted_event(sample_post(), "@alice");
    let msg = MattermostChannel::parse_posted_event(
        &event,
        "botid",
        "testbot",
        &[],
        &["chan9".to_string()],
    );
    assert!(msg.is_none(), "未监听频道必须过滤");

    // 按频道名称过滤（channel_name 映射）
    let msg = MattermostChannel::parse_posted_event(
        &event,
        "botid",
        "testbot",
        &[],
        &["town-square".to_string()],
    );
    assert!(msg.is_some());

    // 空 = 全部频道
    let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[]);
    assert!(msg.is_some());
}

// ---------------------------------------------------------------------------
// mock REST API：出站请求形态断言
// ---------------------------------------------------------------------------

/// 极简 mock Mattermost REST API：阻塞线程逐连接应答，完整读一个请求
/// （按 Content-Length 补齐 body）后原样捕获，返回 (基地址, 捕获句柄)。
fn spawn_mock_api(response_body: &'static str) -> (String, Arc<std::sync::Mutex<Option<String>>>) {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let addr = listener.local_addr().expect("addr");
    let captured: Arc<std::sync::Mutex<Option<String>>> = Arc::new(std::sync::Mutex::new(None));
    let cap = captured.clone();
    std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        // 读到 header 结束（\r\n\r\n）
        loop {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        // 按 Content-Length 补齐 body
        let head_end = buf
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| p + 4)
            .unwrap_or(buf.len());
        let content_length = String::from_utf8_lossy(&buf[..head_end])
            .to_lowercase()
            .lines()
            .find_map(|l| {
                l.strip_prefix("content-length:")
                    .and_then(|v| v.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        while buf.len() < head_end + content_length {
            let n = stream.read(&mut chunk).unwrap_or(0);
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..n]);
        }
        *cap.lock().unwrap() = Some(String::from_utf8_lossy(&buf).to_string());

        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            response_body.len(),
            response_body
        );
        let _ = stream.write_all(resp.as_bytes());
    });
    (format!("http://{addr}"), captured)
}

/// 轮询等待 mock 服务端捕获到请求（reqwest 异步发送，需短暂等待）。
fn wait_captured(captured: &std::sync::Mutex<Option<String>>) -> String {
    for _ in 0..200 {
        if let Some(req) = captured.lock().unwrap().clone() {
            return req;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("mock server 未捕获到请求");
}

fn test_config(base_url: String) -> MattermostConfig {
    MattermostConfig {
        base_url,
        bot_token: "secret-token".to_string(),
        allow_from: vec![],
        channels: vec![],
    }
}

#[tokio::test]
async fn test_post_message_request_shape() {
    let (base, captured) = spawn_mock_api(r#"{"status":"ok"}"#);
    let (tx, _rx) = broadcast::channel(16);
    let ch = MattermostChannel::new(test_config(base), tx).unwrap();
    *ch.running.write() = true;

    // 复合 chat_id 拆解：chan42 顶层 + root_id 线程形态
    let msg = OutboundMessage::new("mattermost", "chan42/roo1", "**bold** hello");
    ch.send(msg).await.expect("出站发送必须成功");
    assert_eq!(ch.base.messages_sent(), 1);

    let req = wait_captured(&captured);
    let lower = req.to_lowercase();
    assert!(
        lower.starts_with("post /api/v4/posts "),
        "必须 POST /api/v4/posts: {}",
        &req[..req.find("\r\n").unwrap_or(req.len())]
    );
    assert!(
        lower.contains("authorization: bearer secret-token"),
        "必须带 Bearer 鉴权头"
    );

    let body_start = req.find("\r\n\r\n").expect("header/body 分隔") + 4;
    let body: serde_json::Value =
        serde_json::from_str(req[body_start..].trim()).expect("JSON body");
    assert_eq!(body["channel_id"], "chan42");
    assert_eq!(body["root_id"], "roo1");
    assert_eq!(body["message"], "**bold** hello");
}

#[tokio::test]
async fn test_send_requires_running() {
    let (tx, _rx) = broadcast::channel(16);
    let ch = MattermostChannel::new(test_config("https://mm.example.com".to_string()), tx).unwrap();
    let msg = OutboundMessage::new("mattermost", "chan1", "hi");
    let result = ch.send(msg).await;
    assert!(result.is_err(), "未 start 时 send 必须诚实拒绝");
}

#[tokio::test]
async fn test_validate_bot_token_success() {
    let (base, captured) = spawn_mock_api(r#"{"id":"botid9","username":"mybot"}"#);
    let (tx, _rx) = broadcast::channel(16);
    let ch = MattermostChannel::new(test_config(base), tx).unwrap();

    let (user_id, username) = ch.validate_bot_token().await.expect("校验必须成功");
    assert_eq!(user_id, "botid9");
    assert_eq!(username, "mybot");

    let req = wait_captured(&captured);
    let lower = req.to_lowercase();
    assert!(
        lower.starts_with("get /api/v4/users/me "),
        "必须 GET /api/v4/users/me: {}",
        &req[..req.find("\r\n").unwrap_or(req.len())]
    );
    assert!(lower.contains("authorization: bearer secret-token"));
}

// ---------------------------------------------------------------------------
// mock WS 网关：入站全链路 + 鉴权失败路径
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_ws_inbound_flow_publishes_inbound_message() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let (tx, mut rx) = broadcast::channel(16);
    let config = MattermostConfig {
        base_url: base.clone(),
        bot_token: "tok123".to_string(),
        allow_from: vec![],
        channels: vec![],
    };
    let ch = MattermostChannel::new(config, tx).unwrap();
    ch.set_bot_user_id("botuserid1".to_string());
    ch.set_bot_username("testbot".to_string());

    let ctx = WsCtx {
        bot_token: "tok123".to_string(),
        bot_user_id: ch.bot_user_id.clone(),
        bot_username: ch.bot_username.clone(),
        allow_from: vec![],
        listen_channels: vec![],
        bus_sender: ch.bus_sender.clone(),
        running: ch.running.clone(),
        epoch: ch.epoch.clone(),
        loop_epoch: 0,
        http: ch.http.clone(),
        base_url: base.clone(),
    };

    // 服务端：收鉴权帧 → 回 OK → 推 posted 事件 → 关连接
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream)
            .await
            .expect("ws 升级");
        // 1. 收鉴权帧并校验形态
        let auth = ws.next().await.unwrap().expect("鉴权帧");
        let auth_json: serde_json::Value =
            serde_json::from_str(auth.into_text().unwrap().as_str()).unwrap();
        assert_eq!(auth_json["action"], "authentication_challenge");
        assert_eq!(auth_json["seq"], 1);
        assert_eq!(auth_json["data"]["token"], "tok123");
        // 2. 回鉴权 OK
        ws.send(Message::text(r#"{"status":"OK","seq_reply":1}"#))
            .await
            .unwrap();
        // 3. 推 posted 事件（官方 data.post 字符串形态，含 @提及）
        let post = serde_json::json!({
            "id": "postA",
            "user_id": "user1",
            "channel_id": "chanA",
            "root_id": "",
            "message": "@testbot hello over ws",
            "type": "",
            "props": {},
        });
        let event = serde_json::json!({
            "event": "posted",
            "data": {
                "channel_name": "town-square",
                "channel_id": "chanA",
                "sender_name": "@alice",
                "post": post.to_string(),
            },
            "seq": 2,
        });
        ws.send(Message::text(event.to_string())).await.unwrap();
        // 4. 略等客户端消费完再关（关连接 → ws_session 返回 true）
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let _ = ws.close(None).await;
    });

    // 客户端：直连 mock 网关并跑单连接会话
    let url = MattermostChannel::ws_url_from_base(&base);
    let (stream, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let need_reconnect = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        MattermostChannel::ws_session(stream, ctx),
    )
    .await
    .expect("ws_session 必须在超时前结束");
    assert!(need_reconnect, "服务端主动关闭 = 需要重连");
    server.await.unwrap();

    // 入站消息经 bus 到达，字段全对
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
        .await
        .expect("必须在超时前收到入站消息")
        .expect("bus 未关闭");
    assert_eq!(inbound.channel, "mattermost");
    assert_eq!(inbound.sender_id, "user1");
    assert_eq!(inbound.chat_id, "chanA");
    assert_eq!(inbound.content, "hello over ws", "提及已剥离");
    assert_eq!(inbound.metadata.get("was_mentioned").unwrap(), "true");
    assert_eq!(inbound.metadata.get("sender_name").unwrap(), "alice");
    // BUG-20261221-048：data 无 channel_type → group per-peer 兜底
    assert_eq!(inbound.metadata.get("peer_kind").unwrap(), "group");
    assert_eq!(inbound.metadata.get("peer_id").unwrap(), "chanA");
}

#[tokio::test]
async fn test_ws_session_auth_fail_requests_reconnect() {
    use futures::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let (tx, _rx) = broadcast::channel(16);
    let ctx = WsCtx {
        bot_token: "bad-token".to_string(),
        bot_user_id: Arc::new(parking_lot::RwLock::new(String::new())),
        bot_username: Arc::new(parking_lot::RwLock::new(String::new())),
        allow_from: vec![],
        listen_channels: vec![],
        bus_sender: tx,
        running: Arc::new(parking_lot::RwLock::new(true)),
        epoch: crate::base::LoopEpoch::new(),
        loop_epoch: 0,
        http: reqwest::Client::new(),
        base_url: base.clone(),
    };

    // 服务端：收鉴权帧 → 回 FAIL → 关闭
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let auth = ws.next().await.unwrap().unwrap();
        let auth_json: serde_json::Value =
            serde_json::from_str(auth.into_text().unwrap().as_str()).unwrap();
        assert_eq!(auth_json["data"]["token"], "bad-token");
        ws.send(Message::text(
            r#"{"status":"FAIL","seq_reply":1,"error":{"message":"Invalid or expired session"}}"#,
        ))
        .await
        .unwrap();
        let _ = ws.close(None).await;
    });

    let url = MattermostChannel::ws_url_from_base(&base);
    let (stream, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    let need_reconnect = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        MattermostChannel::ws_session(stream, ctx),
    )
    .await
    .expect("ws_session 必须在超时前结束");
    assert!(
        need_reconnect,
        "鉴权 FAIL = 需要重连（交还重连循环退避处理）"
    );
    server.await.unwrap();
}

// 回归锁（BUG-20261125-036）：鉴权应答等待必须有总 deadline——服务端收
// challenge 后不回帧也不关连接（挂起网关/半开代理）时，旧实现的
// ws_rx.next() 无限挂起（重连循环卡死、入站静默死亡、running 旗标失真）。
#[tokio::test(start_paused = true)]
async fn b036_ws_session_auth_silence_times_out_requests_reconnect() {
    use futures::StreamExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");

    let (tx, _rx) = broadcast::channel(16);
    let ctx = WsCtx {
        bot_token: "tok123".to_string(),
        bot_user_id: Arc::new(parking_lot::RwLock::new(String::new())),
        bot_username: Arc::new(parking_lot::RwLock::new(String::new())),
        allow_from: vec![],
        listen_channels: vec![],
        bus_sender: tx,
        running: Arc::new(parking_lot::RwLock::new(true)),
        epoch: crate::base::LoopEpoch::new(),
        loop_epoch: 0,
        http: reqwest::Client::new(),
        base_url: base.clone(),
    };

    // 服务端：收鉴权帧后**不回任何帧**也不关连接（挂起形态）
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
        let auth = ws.next().await.unwrap().expect("鉴权帧");
        let auth_json: serde_json::Value =
            serde_json::from_str(auth.into_text().unwrap().as_str()).unwrap();
        assert_eq!(auth_json["action"], "authentication_challenge");
        // 挂起：既不回 status 也不 close
        std::future::pending::<()>().await;
        drop(ws);
    });

    let url = MattermostChannel::ws_url_from_base(&base);
    let (stream, _) = tokio_tungstenite::connect_async(&url).await.unwrap();
    // start_paused：无就绪任务时虚拟时钟自动推进到 deadline——30s 鉴权
    // 上限即刻到期，真实耗时毫秒级
    let need_reconnect = MattermostChannel::ws_session(stream, ctx).await;
    assert!(need_reconnect, "鉴权静默超时必须走重连臂（而非无限挂起）");
    server.abort();
}

/// BUG-20261126-108：幂等双启守卫——spawn 型 WS gateway loop 无守卫的重复
/// start 会双连接双事件流（每条消息 N 倍喂 agent）。050 只核对本通道旗标
/// 接线、019 十通道 / 107 十九通道横扫清单均未含——家族三轮漏网补齐的
/// 回归锁。锁形态=019 九通道先例（config 全指死端口零外网；两次 start 均
/// Ok + 旗标状态正确；spawn 计数无直接可观察面，红证靠家族模板一致性
/// 背书 + websocket/rpc 两把行为级红绿证同行）。
#[tokio::test]
async fn test_start_idempotent_double_start_skips_duplicate_ws_loop() {
    let (tx, _rx) = broadcast::channel(16);
    let config = MattermostConfig {
        base_url: "http://127.0.0.1:1".to_string(), // 死端口：validate 失败 warn 后继续启动
        bot_token: "tok".to_string(),
        allow_from: vec![],
        channels: vec![],
    };
    let ch = MattermostChannel::new(config, tx).unwrap();
    ch.start().await.expect("first start must succeed");
    assert!(ch.is_running());
    ch.start()
        .await
        .expect("duplicate start must be skipped idempotently (BUG-20261126-108)");
    assert!(ch.is_running());
    ch.stop().await.unwrap();
    assert!(!ch.is_running());
}

// BUG-20261221-048：路由元数据契约（qq/onebot D4-A 批次一同款）——
// channel_type "D"（私聊）→ direct + peer_id=user_id；其余（O/P/G/缺失）
// → group + peer_id=channel_id。此前无 peer_kind/peer_id，路由闸缺席回退
// 把所有会话塌进 agent:main:main 跨频道互串。
#[test]
fn bug048_posted_event_carries_peer_routing_metadata() {
    // 私聊（D）：direct，peer 取 user_id
    let mut event = posted_event(sample_post(), "@alice");
    event["data"]["channel_type"] = serde_json::json!("D");
    let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[])
        .expect("私聊事件必须解析成功");
    assert_eq!(msg.metadata.get("peer_kind").unwrap(), "direct");
    assert_eq!(msg.metadata.get("peer_id").unwrap(), "user1");

    // 群聊族（O/P/G）：group，peer 取 channel_id
    for ct in ["O", "P", "G"] {
        let mut event = posted_event(sample_post(), "@alice");
        event["data"]["channel_type"] = serde_json::json!(ct);
        let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[])
            .expect("群聊事件必须解析成功");
        assert_eq!(
            msg.metadata.get("peer_kind").unwrap(),
            "group",
            "channel_type={ct}"
        );
        assert_eq!(
            msg.metadata.get("peer_id").unwrap(),
            "chan1",
            "channel_type={ct}"
        );
    }

    // 字段缺失：group 兜底（绝不塌进 main）
    let event = posted_event(sample_post(), "@alice");
    let msg = MattermostChannel::parse_posted_event(&event, "botid", "testbot", &[], &[])
        .expect("事件必须解析成功");
    assert_eq!(msg.metadata.get("peer_kind").unwrap(), "group");
    assert_eq!(msg.metadata.get("peer_id").unwrap(), "chan1");
}

// ---------------------------------------------------------------------------
// BUG-20261226-003：身份补试失败不建会话（真实 start() + 假服务端全链路）
// ---------------------------------------------------------------------------
// 夹具容量说明：入站总线 broadcast 容量 16，本组每条用例只推 1 帧入站，
// 远低于容量——不存在「夹具容量 < 被测突发量」的伪影面。

/// 假 Mattermost 服务端探针：同一 TcpListener 承载 `users/me` REST 与 WS
/// 升级两类连接（首行 peek 判型——peek 不消费字节，升级请求完整留给
/// `accept_async`）。`fail_first` = 前 N 次 `users/me` 回 500。
struct FakeMmProbe {
    /// `users/me` 累计命中数
    users_me_hits: Arc<std::sync::atomic::AtomicUsize>,
    /// 最近一次 `users/me` 失败应答的服务端时刻
    last_fail_at: Arc<std::sync::Mutex<Option<std::time::Instant>>>,
    /// 首次 WS 升级时刻的服务端快照（当时的 `users/me` 命中数, 时刻）
    upgrade: Arc<std::sync::Mutex<Option<(usize, std::time::Instant)>>>,
    /// WS 升级累计次数（每条会话升级一次）
    upgrades: Arc<std::sync::atomic::AtomicUsize>,
    /// 会话读循环结束（对端关闭/出错）的会话条数（BUG-20261226-005 探针）
    session_closes: Arc<std::sync::atomic::AtomicUsize>,
}

async fn spawn_fake_mattermost(fail_first: usize) -> (String, FakeMmProbe) {
    spawn_fake_mattermost_beat(fail_first, None).await
}

/// 同 `spawn_fake_mattermost`，另带周期心跳：每条会话在首条 posted 之后按
/// `beat` 周期推 `beat-<会话序号>-<心跳序号>`（内容唯一标记会话归属）；
/// `None` = 无心跳（003 系用例原形态）。
async fn spawn_fake_mattermost_beat(
    fail_first: usize,
    beat: Option<std::time::Duration>,
) -> (String, FakeMmProbe) {
    use futures::StreamExt;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_tungstenite::tungstenite::Message;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let probe = FakeMmProbe {
        users_me_hits: Arc::new(AtomicUsize::new(0)),
        last_fail_at: Arc::new(std::sync::Mutex::new(None)),
        upgrade: Arc::new(std::sync::Mutex::new(None)),
        upgrades: Arc::new(AtomicUsize::new(0)),
        session_closes: Arc::new(AtomicUsize::new(0)),
    };
    let hits = probe.users_me_hits.clone();
    let last_fail_at = probe.last_fail_at.clone();
    let upgrade = probe.upgrade.clone();
    let upgrades = probe.upgrades.clone();
    let session_closes = probe.session_closes.clone();

    tokio::spawn(async move {
        let mut chunk = [0u8; 2048];
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(p) => p,
                Err(_) => break,
            };
            // 首行 peek 判型（循环到见到行尾符为止——peek 只保证至少 1 字节）
            let mut head = Vec::new();
            loop {
                let n = stream.peek(&mut chunk).await.unwrap_or(0);
                if n == 0 || head.len() > 4096 {
                    break;
                }
                head.extend_from_slice(&chunk[..n]);
                if head.windows(2).any(|w| w == b"\r\n") {
                    break;
                }
            }
            if !head.starts_with(b"GET /api/v4/users/me") {
                // WS 升级：每条会话独立任务——鉴权 OK → 推一条 posted →
                // 保持会话到对端关闭（多会话并发时各自推一份）
                let session_idx = upgrades.fetch_add(1, Ordering::SeqCst) + 1;
                let session_closes = session_closes.clone();
                let beat_period = beat;
                {
                    let mut first = upgrade.lock().unwrap();
                    if first.is_none() {
                        *first = Some((hits.load(Ordering::SeqCst), std::time::Instant::now()));
                    }
                }
                tokio::spawn(async move {
                    let mut ws = tokio_tungstenite::accept_async(stream)
                        .await
                        .expect("ws 升级");
                    let auth = ws.next().await.unwrap().expect("鉴权帧");
                    let auth_json: serde_json::Value =
                        serde_json::from_str(auth.into_text().unwrap().as_str()).unwrap();
                    assert_eq!(auth_json["action"], "authentication_challenge");
                    ws.send(Message::text(r#"{"status":"OK","seq_reply":1}"#))
                        .await
                        .unwrap();
                    ws.send(Message::text(
                        posted_event(sample_post(), "@alice").to_string(),
                    ))
                    .await
                    .unwrap();
                    // BUG-20261226-005 夹具：按 beat 周期推唯一标记心跳
                    // （beat-<会话>-<序号>）；50ms 粒度读循环检出对端关闭后
                    // 计 session_closes（关闭检出延迟 ≤ 50ms）。
                    let mut n = 0usize;
                    let mut next_beat = beat_period.map(|p| (std::time::Instant::now() + p, p));
                    loop {
                        match tokio::time::timeout(std::time::Duration::from_millis(50), ws.next())
                            .await
                        {
                            Ok(Some(Ok(_))) => {}
                            Ok(_) => break, // Some(Err(_)) / None：会话终止
                            Err(_) => {}    // 50ms 空闲 tick：继续 + 心跳检查
                        }
                        if let Some((due, p)) = next_beat
                            && std::time::Instant::now() >= due
                        {
                            n += 1;
                            let frame =
                                posted_event(beat_post(session_idx, n), "@alice").to_string();
                            if ws.send(Message::text(frame)).await.is_err() {
                                break;
                            }
                            next_beat = Some((std::time::Instant::now() + p, p));
                        }
                    }
                    session_closes.fetch_add(1, Ordering::SeqCst);
                });
                continue;
            }
            // users/me：读完整请求头（GET 无 body）后应答
            let hit = hits.fetch_add(1, Ordering::SeqCst) + 1;
            let mut buf = Vec::new();
            loop {
                let n = stream.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let (status, body) = if hit <= fail_first {
                *last_fail_at.lock().unwrap() = Some(std::time::Instant::now());
                (
                    "HTTP/1.1 500 Internal Server Error",
                    r#"{"id":"","message":"temporary upstream error"}"#,
                )
            } else {
                (
                    "HTTP/1.1 200 OK",
                    r#"{"id":"botuser1","username":"testbot"}"#,
                )
            };
            let resp = format!(
                "{status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    (format!("http://{addr}"), probe)
}

async fn start_and_await_first_inbound(base: String) -> (MattermostChannel, InboundMessage) {
    let (tx, mut rx) = broadcast::channel(16);
    let ch = MattermostChannel::new(test_config(base), tx).unwrap();
    ch.start()
        .await
        .expect("start 必须成功（users/me 失败不阻塞启动）");
    let inbound = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
        .await
        .expect("入站消息超时：posted 被空身份会话丢弃（通道假活）")
        .expect("bus 未关闭");
    assert_eq!(inbound.channel, "mattermost");
    assert_eq!(inbound.sender_id, "user1");
    assert_eq!(inbound.chat_id, "chan1");
    assert_eq!(inbound.content, "hello from mattermost");
    (ch, inbound)
}

/// 回归锁（BUG-20261226-003）：启动期 users/me 瞬时失败延续到补试——补试
/// 必须按退避重试，而不是带着空身份建会话（空身份会话 posted 全量丢弃 =
/// 通道 running 但入站全聋）。049 的锁只钉了重构不漂移，没有行为锁。
#[tokio::test]
async fn bug003_identity_retry_failure_gates_ws_session_until_resolved() {
    let (base, probe) = spawn_fake_mattermost(2).await;
    let (ch, _inbound) = start_and_await_first_inbound(base).await;

    // 顺序：WS 升级前 users/me 已成功（失败 2 次后第 3 次成功）
    let (hits_at_upgrade, upgrade_at) = probe.upgrade.lock().unwrap().expect("必须发生过 WS 升级");
    assert_eq!(hits_at_upgrade, 3, "WS 会话必须在身份校验成功之后才建立");
    assert_eq!(
        probe
            .users_me_hits
            .load(std::sync::atomic::Ordering::SeqCst),
        3,
        "身份解析后不再补试"
    );
    assert_eq!(
        probe.upgrades.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "正常启动只建一条会话"
    );
    assert_eq!(ch.bot_user_id(), "botuser1");
    // 退避下界：最后一次失败应答 → WS 升级的间隔 ≥ 900ms（INITIAL_BACKOFF=1s；
    // 只断下界——上界受调度噪声影响不稳定）
    let last_fail = probe
        .last_fail_at
        .lock()
        .unwrap()
        .expect("前两次 users/me 必须失败");
    assert!(
        upgrade_at.duration_since(last_fail) >= std::time::Duration::from_millis(900),
        "补试失败必须退避后再试，实测间隔 {:?}",
        upgrade_at.duration_since(last_fail)
    );

    ch.stop().await.unwrap();
}

/// 回归锁（BUG-20261226-003）：身份已知时重连循环头部零开销跳过——不产生
/// 多余的 users/me 请求（049 契约「已有身份零开销跳过」）。
#[tokio::test]
async fn bug003_known_identity_skips_users_me_retry() {
    let (base, probe) = spawn_fake_mattermost(0).await;
    let (ch, _inbound) = start_and_await_first_inbound(base).await;

    let (hits_at_upgrade, _) = probe.upgrade.lock().unwrap().expect("必须发生过 WS 升级");
    assert_eq!(
        hits_at_upgrade, 1,
        "启动校验成功后循环头部不得再发 users/me"
    );
    assert_eq!(
        probe
            .users_me_hits
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    assert_eq!(
        probe.upgrades.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "正常启动只建一条会话"
    );

    ch.stop().await.unwrap();
}
// ---------------------------------------------------------------------------
// BUG-20261226-005：退避睡眠窗口内 stop() → start()，旧循环不得复活成第二条会话
// ---------------------------------------------------------------------------

/// 循环级锁：旧循环沉睡在身份补试的退避窗内时完成 stop→start——醒来看到的
/// running 是新 start() 置回的 true，无代际检查时按存活继续 → 第二条会话
/// 重复入站。时序确定性：旧循环的醒点落在观察窗内，不依赖 200ms 轮询相位。
#[tokio::test]
async fn bug005_stop_start_during_backoff_window_no_resurrection() {
    use std::sync::atomic::Ordering;
    let (base, probe) = spawn_fake_mattermost(2).await;
    let (tx, mut rx) = broadcast::channel(16);
    let ch = MattermostChannel::new(test_config(base), tx).unwrap();
    ch.start().await.unwrap();
    for _ in 0..200 {
        if probe.users_me_hits.load(Ordering::SeqCst) >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(probe.users_me_hits.load(Ordering::SeqCst), 2);
    ch.stop().await.unwrap();
    ch.start().await.unwrap();
    let first = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
        .await
        .expect("首条入站超时")
        .expect("bus 未关闭");
    assert_eq!(first.content, "hello from mattermost");
    // 断言一：旧循环的退避醒点落在此 3s 窗内，重复入站 = 复活实证
    let dup = tokio::time::timeout(std::time::Duration::from_secs(3), rx.recv()).await;
    assert!(
        dup.is_err(),
        "stop→start 后出现重复入站：旧循环复活成第二条会话（upgrades={}）",
        probe.upgrades.load(Ordering::SeqCst)
    );
    // 断言二：整段恰一次 WS 升级（新 start() 的那次）
    assert_eq!(
        probe.upgrades.load(Ordering::SeqCst),
        1,
        "WS 升级次数应为 1：旧循环复活会叠加第二次升级"
    );
}

/// 会话级锁：健康会话存续期内 stop→start，旧会话须在 ws_session 的 200ms
/// 轮询点识别代际失配退出（服务端观测到关闭、其心跳不再到达）；新 start()
/// 的会话照常建立并投递心跳。宽限 600ms = 200ms 轮询 + 50ms 服务端检出粒度
/// + 余量；宽限窗内到达的帧（含旧会话尾帧）不参与判定。
#[tokio::test]
async fn bug005_session_level_stop_start_closes_stale_session() {
    use std::sync::atomic::Ordering;
    let (base, probe) =
        spawn_fake_mattermost_beat(0, Some(std::time::Duration::from_millis(300))).await;
    let (tx, mut rx) = broadcast::channel(64);
    let ch = MattermostChannel::new(test_config(base), tx).unwrap();
    ch.start().await.unwrap();
    let first = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
        .await
        .expect("首条入站超时")
        .expect("bus 未关闭");
    assert_eq!(first.content, "hello from mattermost");
    ch.stop().await.unwrap();
    ch.start().await.unwrap();
    // 宽限窗：旧会话退出检出（200ms 轮询 + 50ms 服务端粒度）应在此窗内完成
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    while rx.try_recv().is_ok() {} // 排空宽限窗缓冲帧，不参与判定
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(1500);
    let mut stale_beats = 0usize;
    let mut fresh_beats = 0usize;
    loop {
        match tokio::time::timeout_at(deadline, rx.recv()).await {
            Ok(Ok(m)) => {
                if m.content.starts_with("beat-1-") {
                    stale_beats += 1;
                }
                if m.content.starts_with("beat-2-") {
                    fresh_beats += 1;
                }
            }
            Ok(Err(_)) => continue, // Lagged 兜底（容量 64 不应触发）
            Err(_) => break,        // 观察窗结束
        }
    }
    assert_eq!(
        stale_beats, 0,
        "旧会话心跳在 stop→start 后仍到达：旧会话凭共享 running=true 存活（复活）"
    );
    assert!(
        fresh_beats >= 2,
        "新会话心跳缺失（夹具自证失效）：fresh_beats={fresh_beats}"
    );
    assert!(
        probe.session_closes.load(Ordering::SeqCst) >= 1,
        "服务端未观测到旧会话关闭"
    );
    assert_eq!(
        probe.upgrades.load(Ordering::SeqCst),
        2,
        "升级次数应为 2（旧会话 + 新 start() 的会话）"
    );
}
