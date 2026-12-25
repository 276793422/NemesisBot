//! 桌宠对话通道测试：假桌宠 TCP 服务（握手应答 + 行协议交互）覆盖
//! 全链路（连接/上行转发/回环防线/下行应答/超时不重发/端口变更重连），
//! 纯函数面（端口文件解析/上行分类）单测钉死。

use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

use nemesis_types::channel::InboundMessage;
use nemesis_utils::line_cap::read_line_capped;

use crate::base::Channel;

use super::{
    DesktoppetChannel, DesktoppetConfig, LoopCtx, SESSION_KEY, classify_upstream,
    parse_port_file_text, port_file_candidates,
};

/// 测试统一节奏：连接收敛 / 行读等待上限
const WAIT: Duration = Duration::from_secs(5);
/// LoopCtx 注入的短轮询周期（生产 5s，测试 50ms）
const TEST_POLL: Duration = Duration::from_millis(50);
/// 负向断言的静默窗（「不该发生的事」观察窗口）
const QUIET: Duration = Duration::from_millis(300);

// ---------------------------------------------------------------------------
// 纯函数面
// ---------------------------------------------------------------------------

#[test]
fn port_file_candidates_explicit_pins_single_file_default_falls_back() {
    let global = || std::env::temp_dir().join("desktop-pet.port");
    // config 显式 = 单候选（含 trim），env 在场也不看
    assert_eq!(
        port_file_candidates(
            " C:\\pets\\p.port ",
            Some("C:\\env\\p.port".into()),
            "/priv"
        ),
        vec![std::path::PathBuf::from("C:\\pets\\p.port")]
    );
    // config 空 → env 显式 = 单候选不兜底（测试隔离缝：指向不存在的
    // 路径就必须哑等，不许摸全局落点撞真桌宠）
    assert_eq!(
        port_file_candidates("", Some("C:\\env\\p.port".into()), "/priv/def.port"),
        vec![std::path::PathBuf::from("C:\\env\\p.port")]
    );
    // env 空白 = 没设
    assert_eq!(
        port_file_candidates("  ", Some("   ".into()), "/priv/def.port"),
        vec![std::path::PathBuf::from("/priv/def.port"), global(),]
    );
    // 双空 + 私有缺省 = 私有优先 + 全局兜底（独立形态桌宠发现）
    assert_eq!(
        port_file_candidates("", None, "/priv/def.port"),
        vec![std::path::PathBuf::from("/priv/def.port"), global(),]
    );
    // 缺省私有路径也空（旧形态构造）= 只有全局（等价旧行为）
    assert_eq!(port_file_candidates("", None, ""), vec![global()]);
}

#[test]
fn parse_port_file_text_trims_and_rejects_garbage() {
    assert_eq!(parse_port_file_text("49390"), Some(49390));
    assert_eq!(parse_port_file_text("  49390\n"), Some(49390));
    assert_eq!(parse_port_file_text(""), None);
    assert_eq!(parse_port_file_text("abc"), None);
    assert_eq!(parse_port_file_text("99999"), None);
}

#[test]
fn classify_upstream_forwards_only_chat_events() {
    // 对话窗用户输入 → 转发
    assert_eq!(
        classify_upstream(r#"{"event":"chat","text":"你好","seq":1}"#),
        Some("你好".to_string())
    );
    // chat_reply 是下行回声 —— 回环防线，绝不转发
    assert_eq!(
        classify_upstream(r#"{"event":"chat_reply","text":"回复","seq":2}"#),
        None
    );
    // 应答帧（无 event）
    assert_eq!(classify_upstream(r#"{"ok":true}"#), None);
    // 其他事件
    assert_eq!(
        classify_upstream(r#"{"event":"lease","state":"active"}"#),
        None
    );
    // 空文本
    assert_eq!(
        classify_upstream(r#"{"event":"chat","text":"","seq":3}"#),
        None
    );
    // 非 JSON
    assert_eq!(classify_upstream("garbage line"), None);
}

// ---------------------------------------------------------------------------
// 假桌宠服务
// ---------------------------------------------------------------------------

/// 假桌宠侧接受一个连接：读首行（hello）→ 回 `{"ok":true}` → 返回
/// 拆分后的读写半部与首行内容供用例驱动。
async fn serve_one(listener: &TcpListener) -> (BufReader<OwnedReadHalf>, OwnedWriteHalf, String) {
    let (stream, _) = tokio::time::timeout(WAIT, listener.accept())
        .await
        .expect("accept timeout")
        .expect("accept failed");
    let mut stream = stream;
    let hello = {
        let mut hs_reader = BufReader::new(&mut stream);
        let (raw, trunc) = tokio::time::timeout(WAIT, read_line_capped(&mut hs_reader, 64 * 1024))
            .await
            .expect("hello read timeout")
            .expect("hello read eof")
            .expect("hello read error");
        assert!(!trunc, "hello line truncated");
        String::from_utf8_lossy(&raw).into_owned()
    };
    stream
        .write_all(b"{\"ok\":true}\n")
        .await
        .expect("handshake ack write failed");
    let (r, w) = stream.into_split();
    (BufReader::new(r), w, hello)
}

/// 假桌宠侧读一行（带超时；测试以此断言下行帧形态）
async fn pet_read_line<R: AsyncRead + Unpin>(reader: &mut BufReader<R>) -> Option<String> {
    let (raw, trunc) = tokio::time::timeout(WAIT, read_line_capped(reader, 64 * 1024))
        .await
        .expect("line read timeout")
        .expect("line read eof")
        .expect("line read error");
    assert!(!trunc, "line truncated");
    Some(String::from_utf8_lossy(&raw).into_owned())
}

/// 用例环境：临时端口文件 + 通道 + 总线接收端 + 短周期连接循环
/// （绕过 `start()`——生产 LoopCtx 的 5s 轮询对单测太慢；running 旗标
/// 手动置位，连接循环由用例自行 spawn）。cancel_tx 保活到用例结束
/// （sender 被 drop 会让连接循环误判取消退出）。
struct TestSetup {
    channel: std::sync::Arc<DesktoppetChannel>,
    bus_rx: tokio::sync::broadcast::Receiver<InboundMessage>,
    /// 保活用（drop 即取消连接循环）
    _cancel_tx: tokio::sync::oneshot::Sender<()>,
    _dir: tempfile::TempDir,
}

impl TestSetup {
    async fn new(port: u16) -> Self {
        Self::new_with_capacity(port, 16).await
    }

    /// 指定总线容量（回放突发类用例需要容量 ≥ 回放帧数——广播满即 Lagged；
    /// 生产入站容量 1024）
    async fn new_with_capacity(port: u16, bus_capacity: usize) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let port_file = dir.path().join("desktop-pet.port");
        std::fs::write(&port_file, port.to_string()).expect("write port file");

        let (bus_tx, bus_rx) = tokio::sync::broadcast::channel(bus_capacity);
        let channel = std::sync::Arc::new(
            DesktoppetChannel::new(
                DesktoppetConfig {
                    port_file: port_file.display().to_string(),
                    default_port_file: String::new(),
                },
                bus_tx,
            )
            .expect("channel construct"),
        );
        // 模拟已启动状态（start() 会用生产 5s 轮询 spawn 循环，单测绕过）
        *channel.running.write() = true;

        let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
        let ctx = LoopCtx {
            poll: TEST_POLL,
            ..LoopCtx::from_channel(&channel)
        };
        tokio::spawn(DesktoppetChannel::connection_loop(ctx, cancel_rx));

        Self {
            channel,
            bus_rx,
            _cancel_tx: cancel_tx,
            _dir: dir,
        }
    }

    /// 等到通道握手完成（写半部注册 = is_connected）
    async fn wait_connected(&self) {
        for _ in 0..150 {
            if self.channel.is_connected() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("channel did not connect to fake pet in time");
    }

    /// 端口文件改写（端口变更重连用例用）
    fn rewrite_port(&self, port: u16) {
        let port_file = self._dir.path().join("desktop-pet.port");
        std::fs::write(port_file, port.to_string()).expect("rewrite port file");
    }
}

// ---------------------------------------------------------------------------
// 集成面（假桌宠全链路）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn handshake_upstream_forward_and_downstream_chat_show() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let mut setup = TestSetup::new(port).await;

    let (mut pet_r, mut pet_w, hello) = serve_one(&listener).await;
    assert!(
        hello.contains("\"hello\":\"channel\""),
        "handshake must be hello:channel, got: {hello}"
    );
    setup.wait_connected().await;

    // 上行：桌宠广播对话窗输入 → 通道转发进总线（字段逐项断言）
    pet_w
        .write_all("{\"event\":\"chat\",\"text\":\"你好\",\"seq\":1}\n".as_bytes())
        .await
        .expect("upstream write");
    let inbound = tokio::time::timeout(WAIT, setup.bus_rx.recv())
        .await
        .expect("no inbound within timeout")
        .expect("bus closed");
    assert_eq!(inbound.channel, "desktoppet");
    assert_eq!(inbound.sender_id, "desktoppet");
    assert_eq!(inbound.chat_id, "main");
    assert_eq!(inbound.content, "你好");
    assert_eq!(inbound.session_key, SESSION_KEY);

    // 下行：bot 回复 → chat_show（带原文）→ 假桌宠应答 ok → send Ok
    let msg = nemesis_types::channel::OutboundMessage {
        channel: "desktoppet".into(),
        chat_id: "main".into(),
        content: "机器人回复".into(),
        ..Default::default()
    };
    let send_task = {
        let channel = setup.channel.clone();
        tokio::spawn(async move { channel.send(msg).await })
    };
    let line = pet_read_line(&mut pet_r).await.expect("chat_show line");
    let v: serde_json::Value = serde_json::from_str(line.trim()).expect("chat_show JSON");
    assert_eq!(v.get("action").and_then(|a| a.as_str()), Some("chat_show"));
    assert_eq!(v.get("text").and_then(|t| t.as_str()), Some("机器人回复"));
    // 假桌宠应答 ok → send 正常返回
    pet_w
        .write_all(b"{\"ok\":true}\n")
        .await
        .expect("ack write");
    let send_result = tokio::time::timeout(WAIT, send_task)
        .await
        .expect("send did not finish")
        .expect("send task panicked");
    assert!(send_result.is_ok(), "send should succeed after ok ack");
}

#[tokio::test]
async fn chat_reply_echo_not_forwarded() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let mut setup = TestSetup::new(port).await;

    let (_pet_r, mut pet_w, _hello) = serve_one(&listener).await;
    setup.wait_connected().await;

    // 桌宠广播 chat_reply（对本通道下行 chat_show 的回声）→ 不进总线
    pet_w
        .write_all("{\"event\":\"chat_reply\",\"text\":\"回声\",\"seq\":2}\n".as_bytes())
        .await
        .expect("echo write");
    tokio::time::sleep(QUIET).await;
    assert!(
        setup.bus_rx.try_recv().is_err(),
        "chat_reply echo must NOT be forwarded to bus (loop defense)"
    );
}

#[tokio::test]
async fn ack_timeout_treated_as_delivered_without_resend() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let setup = TestSetup::new(port).await;

    let (mut pet_r, _pet_w, _hello) = serve_one(&listener).await;
    setup.wait_connected().await;

    // 假桌宠收到 chat_show 后**不回** ok —— send 按超窗=已投递返回 Ok
    let msg = nemesis_types::channel::OutboundMessage {
        channel: "desktoppet".into(),
        chat_id: "main".into(),
        content: "超窗".into(),
        ..Default::default()
    };
    let started = std::time::Instant::now();
    let result = setup
        .channel
        .send_with_timeout(msg, Duration::from_millis(200))
        .await;
    assert!(result.is_ok(), "ack timeout must be treated as delivered");
    assert!(
        started.elapsed() >= Duration::from_millis(150),
        "should have waited for the ack window"
    );

    // 不重发：先消费掉已写入 socket 的第一条 chat_show，再断言静默窗
    // 内不再出现第二条（读到任何新行 = 发生了重发）
    let first = tokio::time::timeout(WAIT, read_line_capped(&mut pet_r, 64 * 1024))
        .await
        .expect("first chat_show read timeout")
        .expect("first chat_show eof")
        .expect("first chat_show error");
    assert!(
        String::from_utf8_lossy(&first.0).contains("chat_show"),
        "first line should be the chat_show payload"
    );
    let second = tokio::time::timeout(QUIET, read_line_capped(&mut pet_r, 64 * 1024)).await;
    assert!(
        second.is_err(),
        "chat_show must not be resent after ack timeout (would duplicate reply in dialog)"
    );
}

#[tokio::test]
async fn send_fails_when_not_connected() {
    // 端口文件指向无人监听的端口 → 连不上 → send 诚实报错
    let dead = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let dead_port = dead.local_addr().expect("addr").port();
    drop(dead); // 端口已释放，连接必被拒

    let setup = TestSetup::new(dead_port).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!setup.channel.is_connected());

    let msg = nemesis_types::channel::OutboundMessage {
        channel: "desktoppet".into(),
        chat_id: "main".into(),
        content: "x".into(),
        ..Default::default()
    };
    let result = setup
        .channel
        .send_with_timeout(msg, Duration::from_millis(200))
        .await;
    assert!(result.is_err(), "send must fail when not connected");
}

#[tokio::test]
async fn port_file_change_reconnects_to_new_port() {
    let listener_a = TcpListener::bind("127.0.0.1:0").await.expect("bind A");
    let port_a = listener_a.local_addr().expect("addr").port();
    let listener_b = TcpListener::bind("127.0.0.1:0").await.expect("bind B");
    let port_b = listener_b.local_addr().expect("addr").port();

    let setup = TestSetup::new(port_a).await;
    let (_pet_r, _pet_w, _hello) = serve_one(&listener_a).await;
    setup.wait_connected().await;

    // 桌宠重启换端口：写新端口文件 → 通道自愈重连到 B
    setup.rewrite_port(port_b);
    // ⚠ 半部必须保活到用例结束：裸 `_` 绑定会在语句末立即 drop 新连接
    // （对端秒断 → 通道再断再连 → 无人 accept 的死循环）
    let (b_r, b_w, hello) = tokio::time::timeout(WAIT, serve_one(&listener_b))
        .await
        .expect("reconnect to new port timed out");
    assert!(
        hello.contains("\"hello\":\"channel\""),
        "reconnected handshake must be hello:channel, got: {hello}"
    );
    setup.wait_connected().await;
    drop(b_r);
    drop(b_w);
}

#[tokio::test]
async fn pet_restart_same_port_reconnects() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let setup = TestSetup::new(port).await;

    // 第一次连接后桌宠断开（模拟进程退出）
    {
        let (pet_r, _pet_w, _hello) = serve_one(&listener).await;
        setup.wait_connected().await;
        // 显式断开：读端半部落盘（drop 即对端 FIN）
        let _ = pet_r.into_inner();
    }
    // 断开 → 写半部摘除
    for _ in 0..150 {
        if !setup.channel.is_connected() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !setup.channel.is_connected(),
        "writer slot must be cleared on disconnect"
    );

    // 同端口再次可用（桌宠重启回来）→ 自动重连握手
    //（半部保活到用例结束，同上：裸 `_` 立即 drop 会把新连接秒断）
    let (r2, w2, hello) = serve_one(&listener).await;
    assert!(hello.contains("\"hello\":\"channel\""), "got: {hello}");
    setup.wait_connected().await;
    drop(r2);
    drop(w2);
}

#[tokio::test]
async fn start_is_idempotent_and_stop_cleans_state() {
    let dir = tempfile::tempdir().expect("tempdir");
    let port_file = dir.path().join("desktop-pet.port");
    std::fs::write(&port_file, "1").expect("write port file"); // 无人监听，循环只空转
    let (bus_tx, _bus_rx) = tokio::sync::broadcast::channel(4);
    let channel = DesktoppetChannel::new(
        DesktoppetConfig {
            port_file: port_file.display().to_string(),
            default_port_file: String::new(),
        },
        bus_tx,
    )
    .expect("construct");

    assert!(!channel.is_running());
    channel.start().await.expect("start");
    assert!(channel.is_running());
    // 幂等双启守卫：第二次 start 不 spawn 第二个连接循环、不报错
    channel.start().await.expect("second start");
    assert!(channel.is_running());

    channel.stop().await.expect("stop");
    assert!(!channel.is_running());
    assert!(!channel.is_connected());
}

#[tokio::test]
async fn handshake_tolerates_leading_event_frame_before_ack() {
    // BUG-20261224-007：桌宠侧把连接挂进广播表与写握手应答不在同一原子段，
    // 握手窗口内的广播会抢在 {"ok":true} 前成为首行。通道握手不许把事件
    // 帧当成握手失败丢连接（丢了就丢掉桌面宠对话上行，直到下轮重连）。
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let mut setup = TestSetup::new(port).await;

    let (stream, _) = tokio::time::timeout(WAIT, listener.accept())
        .await
        .expect("accept timeout")
        .expect("accept failed");
    let mut stream = stream;
    {
        let mut hs_reader = BufReader::new(&mut stream);
        let (raw, trunc) = tokio::time::timeout(WAIT, read_line_capped(&mut hs_reader, 64 * 1024))
            .await
            .expect("hello read timeout")
            .expect("hello read eof")
            .expect("hello read error");
        assert!(!trunc, "hello line truncated");
        let hello = String::from_utf8_lossy(&raw).into_owned();
        assert!(
            hello.contains("\"hello\":\"channel\""),
            "handshake must be hello:channel, got: {hello}"
        );
    }
    // 先广播一帧事件、再回握手应答（服务端握手窗口的真实形态）
    stream
        .write_all(b"{\"event\":\"action\",\"name\":\"wave\"}\n")
        .await
        .expect("event write failed");
    stream
        .write_all(b"{\"ok\":true}\n")
        .await
        .expect("ack write failed");
    let (_pet_r, mut pet_w) = stream.into_split();

    setup.wait_connected().await;

    // 连接活着：对话上行照常进总线
    pet_w
        .write_all(b"{\"event\":\"chat\",\"text\":\"\xE6\x97\xA9\",\"seq\":2}\n")
        .await
        .expect("upstream write");
    let inbound = tokio::time::timeout(WAIT, setup.bus_rx.recv())
        .await
        .expect("no inbound within timeout")
        .expect("bus closed");
    assert_eq!(inbound.content, "早");
}

#[tokio::test]
async fn handshake_window_chat_event_is_replayed_not_dropped() {
    // BUG-20261226-004：握手窗口内的对话事件在 007 修复后仍被整行丢弃
    // （007 只保连接、帧本身照旧扔掉=丢对话上行）。窗口内 chat 上行必须
    // 缓冲并在握手成功后回放。
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let mut setup = TestSetup::new(port).await;

    let (stream, _) = tokio::time::timeout(WAIT, listener.accept())
        .await
        .expect("accept timeout")
        .expect("accept failed");
    let mut stream = stream;
    {
        let mut hs_reader = BufReader::new(&mut stream);
        let (raw, trunc) = tokio::time::timeout(WAIT, read_line_capped(&mut hs_reader, 64 * 1024))
            .await
            .expect("hello read timeout")
            .expect("hello read eof")
            .expect("hello read error");
        assert!(!trunc, "hello line truncated");
        let hello = String::from_utf8_lossy(&raw).into_owned();
        assert!(
            hello.contains("\"hello\":\"channel\""),
            "handshake must be hello:channel, got: {hello}"
        );
    }
    // 握手窗口内：对话事件先到、ack 后到（用户抢在握手应答前发消息）
    stream
        .write_all(b"{\"event\":\"chat\",\"text\":\"\xE6\x97\xA9\",\"seq\":1}\n")
        .await
        .expect("window chat write failed");
    stream
        .write_all(b"{\"ok\":true}\n")
        .await
        .expect("ack write failed");
    let (_pet_r, mut pet_w) = stream.into_split();

    setup.wait_connected().await;

    // 窗口内的消息必须出现在总线（回放），且是总线首条
    let inbound = tokio::time::timeout(WAIT, setup.bus_rx.recv())
        .await
        .expect("no inbound within timeout")
        .expect("bus closed");
    assert_eq!(inbound.content, "早");

    // 回放后连接照常：新消息不重不漏
    pet_w
        .write_all(b"{\"event\":\"chat\",\"text\":\"\xE6\x96\xB0\",\"seq\":2}\n")
        .await
        .expect("post-handshake write");
    let inbound = tokio::time::timeout(WAIT, setup.bus_rx.recv())
        .await
        .expect("no inbound within timeout")
        .expect("bus closed");
    assert_eq!(inbound.content, "新");
}

#[tokio::test]
async fn handshake_window_event_buffer_cap_drops_beyond_32() {
    // BUG-20261226-004 缓冲帽：窗口内超过 32 帧丢弃超帽帧（握手异常时
    // 无界缓冲防线），帽内帧保序回放、帽后新帧照常。夹具默认容量 16 < 回放
    // 帽，本用例显式配 64（生产入站容量 1024）。
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let mut setup = TestSetup::new_with_capacity(port, 64).await;

    let (stream, _) = tokio::time::timeout(WAIT, listener.accept())
        .await
        .expect("accept timeout")
        .expect("accept failed");
    let mut stream = stream;
    {
        let mut hs_reader = BufReader::new(&mut stream);
        let (_raw, trunc) = tokio::time::timeout(WAIT, read_line_capped(&mut hs_reader, 64 * 1024))
            .await
            .expect("hello read timeout")
            .expect("hello read eof")
            .expect("hello read error");
        assert!(!trunc, "hello line truncated");
    }
    // 40 帧对话事件 + ack（前 32 帧应回放，第 33-40 帧落帽丢弃）
    for i in 1..=40 {
        stream
            .write_all(format!("{{\"event\":\"chat\",\"text\":\"t{i}\",\"seq\":{i}}}\n").as_bytes())
            .await
            .expect("window chat write failed");
    }
    stream
        .write_all(b"{\"ok\":true}\n")
        .await
        .expect("ack write failed");
    let (_pet_r, mut pet_w) = stream.into_split();

    setup.wait_connected().await;

    // 帽内 32 帧按序回放
    for i in 1..=32 {
        let inbound = tokio::time::timeout(WAIT, setup.bus_rx.recv())
            .await
            .expect("no inbound within timeout")
            .expect("bus closed");
        assert_eq!(
            inbound.content,
            format!("t{i}"),
            "replay order broken at {i}"
        );
    }
    // 帽后新帧照常进来
    pet_w
        .write_all(b"{\"event\":\"chat\",\"text\":\"t41\",\"seq\":41}\n")
        .await
        .expect("post-handshake write");
    let inbound = tokio::time::timeout(WAIT, setup.bus_rx.recv())
        .await
        .expect("no inbound within timeout")
        .expect("bus closed");
    assert_eq!(inbound.content, "t41");
    // 超帽帧（t33-t40）不得出现：静默窗内总线无更多消息
    let extra = tokio::time::timeout(QUIET, setup.bus_rx.recv()).await;
    assert!(extra.is_err(), "dropped frames must not surface: {extra:?}");
}

#[tokio::test]
async fn chat_owned_rejection_warns_once_and_keeps_retrying() {
    // 2026-12-25 属主绑定：对话链路被其他 gateway 认领时握手被拒
    // （{"ok":false,"err":"chat_owned"}）——通道侧不入连接态、诚实
    // warn 限频（episode 一次），退避后继续重试；属主退场（改应答 ok）
    // 自动接手。
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let setup = TestSetup::new(port).await;

    // 第一幕：握手被拒（chat_owned）
    let (stream, _) = tokio::time::timeout(WAIT, listener.accept())
        .await
        .expect("accept timeout")
        .expect("accept failed");
    let mut stream = stream;
    {
        let mut hs_reader = BufReader::new(&mut stream);
        let (raw, _) = tokio::time::timeout(WAIT, read_line_capped(&mut hs_reader, 64 * 1024))
            .await
            .expect("hello read timeout")
            .expect("hello read eof")
            .expect("hello read error");
        let hello = String::from_utf8_lossy(&raw).into_owned();
        assert!(hello.contains("\"hello\":\"channel\""), "got: {hello}");
    }
    stream
        .write_all(b"{\"ok\":false,\"err\":\"chat_owned\"}\n")
        .await
        .expect("reject write failed");
    drop(stream);

    // 被拒 = 不入连接态
    tokio::time::sleep(QUIET * 3).await;
    assert!(
        !setup.channel.is_connected(),
        "rejected handshake must not register writer"
    );

    // 第二幕：属主退场（假桌宠改应答 ok）→ 通道自动接手
    let (r, _w, hello) = serve_one(&listener).await;
    assert!(hello.contains("\"hello\":\"channel\""), "got: {hello}");
    drop(r);
    setup.wait_connected().await;
}
