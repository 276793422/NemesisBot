//! 桌宠对话通道测试（B2 桥接形态）：上行 = `event_emitter()` 直调 →
//! 总线（转发/回环防线/无关事件丢弃）；下行 = downlink mock → 四态
//! 映射（ok 兑现 / 拒绝 / timeout 已投递 / 未装配未连接诚实 Err）。
//! 旧 TCP 全链路测试（假桌宠服务/握手窗口回放/属主绑定）随桥接改造
//! 退役——握手窗口、端口候选、chat_owned 等 TCP 专属缺陷面在桥接形态
//! 不复存在（hub 事件直推、reqId 配对应答、单 WS 连接）。

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use nemesis_types::channel::{InboundMessage, OutboundMessage};

use crate::base::Channel;

use super::{
    DOWNLINK, DesktoppetChannel, EMITTER, PetBridgeDownlink, SESSION_KEY, classify_upstream,
    event_emitter, set_downlink,
};

/// 静态槽（DOWNLINK/EMITTER）进程级单例：用例串行防互扰
// 静态槽用例串行：tokio 异步感知锁（跨 await 合法让位，parking_lot 同步锁
// 跨 await 会堵死并行 worker 线程——12 处 clippy await_holding_lock 的根修）。
static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 负向断言的静默窗（「不该发生的事」观察窗口）
const QUIET: Duration = Duration::from_millis(300);

// ---------------------------------------------------------------------------
// 下行桥接假实现
// ---------------------------------------------------------------------------

/// 预置应答队列（缺省 `{"ok":true}`），记录请求（payload, timeout_ms），
/// 连接在场可翻转。
struct MockDownlink {
    replies: parking_lot::Mutex<VecDeque<std::result::Result<String, String>>>,
    requests: parking_lot::Mutex<Vec<(String, u64)>>,
    connected: std::sync::atomic::AtomicBool,
}

impl MockDownlink {
    fn new() -> Self {
        Self {
            replies: parking_lot::Mutex::new(VecDeque::new()),
            requests: parking_lot::Mutex::new(Vec::new()),
            connected: std::sync::atomic::AtomicBool::new(true),
        }
    }

    fn with_reply(self, reply: std::result::Result<String, String>) -> Self {
        self.replies.lock().push_back(reply);
        self
    }

    fn set_connected(&self, on: bool) {
        self.connected
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    fn request_count(&self) -> usize {
        self.requests.lock().len()
    }

    fn last_payload(&self) -> String {
        self.requests
            .lock()
            .last()
            .map(|(p, _)| p.clone())
            .unwrap_or_default()
    }
}

impl PetBridgeDownlink for MockDownlink {
    fn request<'a>(
        &'a self,
        payload: &'a str,
        timeout: Duration,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = std::result::Result<String, String>> + Send + 'a>,
    > {
        self.requests
            .lock()
            .push((payload.to_string(), timeout.as_millis() as u64));
        let reply = self
            .replies
            .lock()
            .pop_front()
            .unwrap_or_else(|| Ok("{\"ok\":true}".to_string()));
        Box::pin(async move { reply })
    }

    fn has_connection(&self) -> bool {
        self.connected.load(std::sync::atomic::Ordering::Relaxed)
    }
}

/// 通道 + 总线订阅句柄（订阅先于 start，保证上行不丢）
struct Rig {
    channel: Arc<DesktoppetChannel>,
    rx: tokio::sync::broadcast::Receiver<InboundMessage>,
}

fn build() -> Rig {
    let (bus, rx) = tokio::sync::broadcast::channel::<InboundMessage>(64);
    let channel = Arc::new(DesktoppetChannel::new(bus).expect("channel construct"));
    Rig { channel, rx }
}

/// 用例收尾：清静态槽（防下一用例被本用例注入的桥/注入器污染）
fn cleanup() {
    *DOWNLINK.write() = None;
    *EMITTER.write() = None;
}

fn outbound(text: &str) -> OutboundMessage {
    OutboundMessage::new("desktoppet", "main", text)
}

// ---------------------------------------------------------------------------
// 纯函数面
// ---------------------------------------------------------------------------

#[test]
fn classify_upstream_forwards_only_chat_events() {
    // 对话窗用户输入 = 唯一转发行
    assert_eq!(
        classify_upstream(r#"{"event":"chat","text":"你好","seq":1}"#),
        Some("你好".to_string())
    );
    // chat_reply 回声不转发 = 回环防线（bot 回复不得二次进总线）
    assert_eq!(
        classify_upstream(r#"{"event":"chat_reply","text":"bot 回复"}"#),
        None
    );
    // 空文本 / 缺 text / 非 chat 事件 / 坏 JSON
    assert_eq!(classify_upstream(r#"{"event":"chat","text":""}"#), None);
    assert_eq!(classify_upstream(r#"{"event":"chat"}"#), None);
    assert_eq!(
        classify_upstream(r#"{"event":"status","text":"busy"}"#),
        None
    );
    assert_eq!(classify_upstream("not json"), None);
}

// ---------------------------------------------------------------------------
// 上行（event_emitter 直调 → 消费任务 → 总线）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn upstream_chat_event_reaches_bus() {
    let _g = TEST_LOCK.lock().await;
    let mut rig = build();
    rig.channel.start().await.expect("start");

    let em = event_emitter().expect("start registers event emitter");
    em(r#"{"event":"chat","text":"你好","seq":1}"#);

    let msg = tokio::time::timeout(QUIET * 4, rig.rx.recv())
        .await
        .expect("inbound within timeout")
        .expect("bus delivery");
    assert_eq!(msg.channel, "desktoppet");
    assert_eq!(msg.sender_id, "desktoppet");
    assert_eq!(msg.chat_id, "main");
    assert_eq!(msg.content, "你好");
    assert_eq!(msg.session_key, SESSION_KEY);

    rig.channel.stop().await.expect("stop");
    assert!(event_emitter().is_none(), "stop clears emitter slot");
    cleanup();
}

#[tokio::test]
async fn upstream_chat_reply_echo_not_forwarded() {
    let _g = TEST_LOCK.lock().await;
    let mut rig = build();
    rig.channel.start().await.expect("start");

    let em = event_emitter().expect("emitter");
    em(r#"{"event":"chat_reply","text":"bot 自己的回复"}"#);

    let none = tokio::time::timeout(QUIET, rig.rx.recv()).await;
    assert!(none.is_err(), "chat_reply echo must not reach the bus");

    rig.channel.stop().await.expect("stop");
    cleanup();
}

#[tokio::test]
async fn upstream_malformed_and_non_chat_frames_ignored() {
    let _g = TEST_LOCK.lock().await;
    let mut rig = build();
    rig.channel.start().await.expect("start");

    let em = event_emitter().expect("emitter");
    em("not json");
    em(r#"{"action":"chat_show","text":"下行形态不回灌"}"#);
    em(r#"{"event":"chat","text":""}"#);

    let none = tokio::time::timeout(QUIET, rig.rx.recv()).await;
    assert!(none.is_err(), "non-chat frames must not reach the bus");

    rig.channel.stop().await.expect("stop");
    cleanup();
}

// ---------------------------------------------------------------------------
// 下行（downlink mock → 四态映射）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn send_ok_reply_delivers_chat_show() {
    let _g = TEST_LOCK.lock().await;
    let rig = build();
    let mock = Arc::new(MockDownlink::new());
    set_downlink(mock.clone());
    rig.channel.start().await.expect("start");

    rig.channel
        .send(outbound("回复文本"))
        .await
        .expect("send ok");

    assert_eq!(mock.request_count(), 1, "one chat_show per send");
    let payload = mock.last_payload();
    assert!(payload.contains("chat_show"), "payload = {payload}");
    assert!(payload.contains("回复文本"), "payload = {payload}");

    rig.channel.stop().await.expect("stop");
    cleanup();
}

#[tokio::test]
async fn send_rejected_when_reply_not_ok() {
    let _g = TEST_LOCK.lock().await;
    let rig = build();
    let mock =
        Arc::new(MockDownlink::new().with_reply(Ok("{\"ok\":false,\"err\":\"busy\"}".to_string())));
    set_downlink(mock.clone());
    rig.channel.start().await.expect("start");

    let result = rig.channel.send(outbound("回复")).await;
    assert!(result.is_err(), "ok:false reply must surface as Err");

    rig.channel.stop().await.expect("stop");
    cleanup();
}

#[tokio::test]
async fn send_timeout_treated_as_delivered_no_resend() {
    let _g = TEST_LOCK.lock().await;
    let rig = build();
    let mock =
        Arc::new(MockDownlink::new().with_reply(Err("request timeout after 2s".to_string())));
    set_downlink(mock.clone());
    rig.channel.start().await.expect("start");

    // 超时按已投递（帧已发出）——send Ok 且不重发（重复 chat_show =
    // 对话框双份回复）
    rig.channel
        .send(outbound("回复"))
        .await
        .expect("timeout treated as delivered");
    assert_eq!(mock.request_count(), 1, "no resend on timeout");

    rig.channel.stop().await.expect("stop");
    cleanup();
}

#[tokio::test]
async fn send_fails_when_bridge_not_installed() {
    let _g = TEST_LOCK.lock().await;
    let rig = build();
    // 不注册 downlink（测试 gateway 未接反连桥的隔离形态）
    rig.channel.start().await.expect("start");

    let err = rig
        .channel
        .send(outbound("回复"))
        .await
        .expect_err("no bridge = honest error");
    assert!(err.to_string().contains("bridge not installed"));

    rig.channel.stop().await.expect("stop");
    cleanup();
}

#[tokio::test]
async fn send_fails_when_not_connected() {
    let _g = TEST_LOCK.lock().await;
    let rig = build();
    let mock = Arc::new(MockDownlink::new());
    mock.set_connected(false);
    set_downlink(mock.clone());
    rig.channel.start().await.expect("start");

    let err = rig
        .channel
        .send(outbound("回复"))
        .await
        .expect_err("not connected = honest error");
    assert!(err.to_string().contains("not connected"));
    assert_eq!(mock.request_count(), 0, "no request on absent link");

    rig.channel.stop().await.expect("stop");
    cleanup();
}

#[tokio::test]
async fn send_fails_when_link_lost_mid_flight() {
    let _g = TEST_LOCK.lock().await;
    let rig = build();
    // 链路中断类错误（非 timeout）：帧未确认到达，诚实 Err
    let mock =
        Arc::new(MockDownlink::new().with_reply(Err("no active consumer connection".to_string())));
    set_downlink(mock.clone());
    rig.channel.start().await.expect("start");

    let err = rig
        .channel
        .send(outbound("回复"))
        .await
        .expect_err("link lost = honest error");
    assert!(err.to_string().contains("downlink error"));

    rig.channel.stop().await.expect("stop");
    cleanup();
}

#[tokio::test]
async fn send_fails_when_not_running() {
    let _g = TEST_LOCK.lock().await;
    let rig = build();
    let mock = Arc::new(MockDownlink::new());
    set_downlink(mock);

    let err = rig
        .channel
        .send(outbound("回复"))
        .await
        .expect_err("channel not started = honest error");
    assert!(err.to_string().contains("not running"));
    cleanup();
}

// ---------------------------------------------------------------------------
// 生命周期
// ---------------------------------------------------------------------------

#[tokio::test]
async fn start_is_idempotent_and_stop_cleans_state() {
    let _g = TEST_LOCK.lock().await;
    let rig = build();

    rig.channel.start().await.expect("first start");
    rig.channel.start().await.expect("duplicate start is no-op");
    assert!(event_emitter().is_some());

    rig.channel.stop().await.expect("stop");
    assert!(!rig.channel.is_running(), "running flag cleared");
    assert!(event_emitter().is_none(), "emitter slot cleared");

    // 未重启时 send 诚实拒绝
    let err = rig
        .channel
        .send(outbound("回复"))
        .await
        .expect_err("stopped = honest error");
    assert!(err.to_string().contains("not running"));

    cleanup();
}

#[tokio::test]
async fn restart_after_stop_reregisters_emitter() {
    let _g = TEST_LOCK.lock().await;
    let mut rig = build();

    rig.channel.start().await.expect("first start");
    rig.channel.stop().await.expect("stop");
    assert!(event_emitter().is_none(), "stop breaks upstream");

    rig.channel.start().await.expect("restart");
    let em = event_emitter().expect("restart re-registers emitter");
    em(r#"{"event":"chat","text":"重启后上行","seq":2}"#);

    let msg = tokio::time::timeout(QUIET * 4, rig.rx.recv())
        .await
        .expect("inbound within timeout")
        .expect("bus delivery");
    assert_eq!(msg.content, "重启后上行");

    rig.channel.stop().await.expect("stop");
    cleanup();
}

#[tokio::test]
async fn is_connected_reflects_bridge_state() {
    let _g = TEST_LOCK.lock().await;
    let rig = build();
    assert!(!rig.channel.is_connected(), "no bridge = not connected");

    let mock = Arc::new(MockDownlink::new());
    set_downlink(mock.clone());
    assert!(rig.channel.is_connected(), "bridge connected");

    mock.set_connected(false);
    assert!(!rig.channel.is_connected(), "bridge link absent");

    cleanup();
}
