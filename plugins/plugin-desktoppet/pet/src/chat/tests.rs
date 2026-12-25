//! 对话框模块的测试。
//!
//! 服务一律走 `server::spawn_with` + 临时目录端口文件（不碰全局落点）；
//! 事件广播是进程级的（推给所有在线连接）：广播类用例与 managed/tests.rs
//! 共享同一把串行锁（`EVENT_BROADCAST_LOCK`）——managed 的 event() 无过滤，
//! 跨文件不互斥=并行交错互相吃帧假红。共享态 `CORE` 也是进程级的，动它的
//! 用例自带归零（`reset_core`）。

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::*;
use crate::server;

/// 等待条件成立的墙钟上限
const DEADLINE: Duration = Duration::from_secs(5);

/// 广播类/进程级计数用例的串行锁（与 managed/tests.rs 共享，见文件头注释）
use crate::server::EVENT_BROADCAST_LOCK as CHAT_LOCK;
static DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

/// 测试用临时目录（进程号 + 序号命名，Drop 时清理）
struct TmpDir(std::path::PathBuf);

impl TmpDir {
    fn new() -> Self {
        let n = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("desktop-pet-chat-{}-{n}", std::process::id()));
        let _ = std::fs::create_dir_all(&p);
        Self(p)
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 测试服务：临时端口文件 + 独立形态租约，不带控制台。引擎侧无人排水
/// （收端留在结构体里保活），握手之外的命令一律 2 秒后 timeout——本文件
/// 用例只走握手、事件推送、共享态与纯函数断言（chat_status 应答链路是
/// App::drain_lines 的职责，测试进程没有 App，留给活体验收）。
struct TestServer {
    port: u16,
    _dir: TmpDir,
    _shared: std::sync::Arc<Mutex<server::Shared>>,
    _engine_rx: mpsc::Receiver<server::LineReq>,
}

fn start() -> TestServer {
    let dir = TmpDir::new();
    let shared = std::sync::Arc::new(Mutex::new(server::Shared::default()));
    let (tx, rx) = mpsc::channel();
    let port = server::spawn_with(
        std::sync::Arc::clone(&shared),
        tx,
        server::ServerOpts {
            port_file: dir.0.join("pet.port"),
            auto_console: false,
            lease: crate::managed::Lease::standalone(),
        },
    );
    TestServer {
        port,
        _dir: dir,
        _shared: shared,
        _engine_rx: rx,
    }
}

/// 测试客户端：连接 + 持久行读缓冲（一个 TCP 段里到达多帧时不丢行）
struct Client {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
}

impl Client {
    /// 连接 + 首行同步。`first_line`：Some(hello 行) = 以该握手行同步；
    /// None = 用 `{"action":"hello"}` 探测同步（探测不置任何 hello 旗标）。
    /// 必须同步：服务端事件订阅挂在首行读取之后、应答写出之前
    /// （BUG-20261224-007），应答到达即证明注册完成——不同步则首条
    /// notify 广播存在竞窗，会静默丢失（实测：read 挂 5s 超时假红）。
    fn connect_sync(port: u16, first_line: Option<&str>) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        let _ = stream.set_nodelay(true);
        let reader = BufReader::new(stream.try_clone().expect("clone stream"));
        let mut me = Self { stream, reader };
        me.send(first_line.unwrap_or(r#"{"action":"hello"}"#));
        let ack = me.response();
        assert_eq!(
            ack.get("ok"),
            Some(&serde_json::json!(true)),
            "首行同步应答"
        );
        me
    }

    fn connect(port: u16) -> Self {
        Self::connect_sync(port, None)
    }

    fn send(&mut self, line: &str) {
        self.stream.write_all(line.as_bytes()).unwrap();
        self.stream.write_all(b"\n").unwrap();
    }

    fn next_json(&mut self) -> serde_json::Value {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).expect("read line");
        assert!(n > 0, "连接被对端关闭");
        serde_json::from_str(line.trim()).expect("json frame")
    }

    /// 下一条命令应答（跳过并发广播的事件帧）
    fn response(&mut self) -> serde_json::Value {
        loop {
            let v = self.next_json();
            if v.get("ok").is_some() {
                return v;
            }
        }
    }

    /// 下一条对话事件帧（只认 chat / chat_reply——managed 广播的
    /// show/action 帧即使漏进来也不吃）
    fn chat_event(&mut self) -> serde_json::Value {
        loop {
            let v = self.next_json();
            if matches!(
                v.get("event").and_then(|e| e.as_str()),
                Some("chat") | Some("chat_reply")
            ) {
                return v;
            }
        }
    }
}

fn wait_until(mut cond: impl FnMut() -> bool) -> bool {
    let t0 = Instant::now();
    while !cond() {
        if t0.elapsed() > DEADLINE {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

// ---------------- 纯函数 ----------------

#[test]
fn bubble_first_line_truncates_at_char_boundary() {
    // 40 个中文字符：不截断
    let s = "中".repeat(BUBBLE_MAX_CHARS);
    assert_eq!(bubble_preview(&s, BUBBLE_MAX_CHARS), s);
    // 41 个：截到 40 + 省略号（字符级，不是字节级——中文安全）
    let long = "中".repeat(BUBBLE_MAX_CHARS + 1);
    assert_eq!(bubble_preview(&long, BUBBLE_MAX_CHARS), format!("{s}…"));
    assert_eq!(
        bubble_preview(&long, BUBBLE_MAX_CHARS).chars().count(),
        BUBBLE_MAX_CHARS + 1
    );
}

#[test]
fn bubble_multi_line_takes_first_line_only() {
    let multi = "第一行回复\n第二行不应出现\n第三行";
    assert_eq!(
        bubble_preview(multi, BUBBLE_MAX_CHARS),
        "第一行回复…",
        "多行回复丢弃后续行应补省略号"
    );
    assert!(!bubble_preview(multi, BUBBLE_MAX_CHARS).contains('\n'));
}

#[test]
fn bubble_short_line_untouched() {
    assert_eq!(bubble_preview("你好", BUBBLE_MAX_CHARS), "你好");
    assert_eq!(bubble_preview("", BUBBLE_MAX_CHARS), "");
}

#[test]
fn trim_history_keeps_newest_within_cap() {
    let mut hist: Vec<Entry> = (0..(HISTORY_CAP + 30))
        .map(|i| Entry {
            role: Role::User,
            text: format!("m{i}"),
        })
        .collect();
    trim_history(&mut hist, HISTORY_CAP);
    assert_eq!(hist.len(), HISTORY_CAP);
    // 头部（最旧）被裁掉，尾部（最新）保留
    assert_eq!(hist[0].text, "m30");
    assert_eq!(hist.last().unwrap().text, format!("m{}", HISTORY_CAP + 29));
}

#[test]
fn classify_routes_chat_show_reply() {
    assert_eq!(
        classify(r#"{"action":"chat_show","text":"你好呀"}"#),
        Some(ChatLine::ShowReply("你好呀".into()))
    );
    // 其他动作不拦（say 归引擎）
    assert_eq!(classify(r#"{"action":"say","text":"嘿"}"#), None);
    // 非 JSON 不拦
    assert_eq!(classify("hello"), None);
    // 缺 text 不拦
    assert_eq!(classify(r#"{"action":"chat_show"}"#), None);
}

#[test]
fn classify_routes_chat_upstream() {
    assert_eq!(
        classify(r#"{"event":"chat","text":"在吗","seq":3}"#),
        Some(ChatLine::UpstreamChat("在吗".into()))
    );
    // chat_show 是下行回复形态，归 ShowReply（不归 UpstreamChat）
    assert_eq!(
        classify(r#"{"action":"chat_show","text":"x"}"#),
        Some(ChatLine::ShowReply("x".into()))
    );
    // 其他事件不拦（quit/show/action 归各自处理）
    assert_eq!(classify(r#"{"event":"quit"}"#), None);
    assert_eq!(classify("junk"), None);
}

#[test]
fn classify_routes_status_query() {
    assert_eq!(
        classify(r#"{"action":"chat_status"}"#),
        Some(ChatLine::StatusQuery)
    );
    assert_eq!(classify(r#"{"action":"state"}"#), None);
    assert_eq!(classify("junk"), None);
}

#[test]
fn classify_ignores_retired_subprocess_era_lines() {
    // 子进程形态时代的两类行已随进程内窗口退役：显隐不再是跨进程回报
    // （期望位直写 CORE），chat_toggle 广播不存在——都归引擎/忽略
    assert_eq!(classify(r#"{"action":"chat_vis","value":true}"#), None);
    assert_eq!(classify(r#"{"event":"chat_toggle"}"#), None);
}

// ---------------- 共享态（进程级 CORE；广播类用例串行） ----------------

/// 共享态归零（CORE 是进程级的，用例开头结尾都归，不把状态漏给别的用例）
fn reset_core() {
    let mut c = lock_core();
    c.history.clear();
    c.awaiting = false;
    c.want_open = false;
}

fn history_texts() -> Vec<(Role, String)> {
    lock_core()
        .history
        .iter()
        .map(|e| (e.role, e.text.clone()))
        .collect()
}

#[test]
fn user_line_trims_and_rejects_blank() {
    assert_eq!(user_line("  你好  "), Some("你好"));
    assert_eq!(user_line(""), None);
    assert_eq!(user_line(" \n\t"), None);
}

#[test]
fn push_entry_trims_to_cap_keeping_newest() {
    let mut hist: Vec<Entry> = Vec::new();
    for i in 0..(HISTORY_CAP + 5) {
        push_entry(&mut hist, Role::Bot, &format!("r{i}"), HISTORY_CAP);
    }
    assert_eq!(hist.len(), HISTORY_CAP);
    assert_eq!(hist[0].text, "r5");
    assert_eq!(hist.last().unwrap().text, format!("r{}", HISTORY_CAP + 4));
}

#[test]
fn send_msg_appends_user_entry_sets_awaiting_and_broadcasts() {
    let _g = CHAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_core();
    let srv = start();
    let mut c = Client::connect(srv.port);

    // 空白输入：不发、不入史、不置待回复
    assert!(!send_msg("   "));
    assert!(history_texts().is_empty());
    assert!(!lock_core().awaiting);

    assert!(send_msg("  在吗 "));
    assert_eq!(
        history_texts(),
        vec![(Role::User, "在吗".to_string())],
        "入史的是归一后的文本"
    );
    assert!(lock_core().awaiting);
    // 广播到达在线客户端（desktoppet 通道靠这条转发进总线）
    let m = c.chat_event();
    assert_eq!(m.get("event"), Some(&serde_json::json!("chat")));
    assert_eq!(m.get("text"), Some(&serde_json::json!("在吗")));
    assert!(m.get("seq").is_some());
    reset_core();
}

#[test]
fn push_reply_appends_bot_entry_and_clears_awaiting() {
    let _g = CHAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_core();
    assert!(send_msg("在吗"));
    push_reply("在的");
    assert_eq!(
        history_texts(),
        vec![
            (Role::User, "在吗".to_string()),
            (Role::Bot, "在的".to_string())
        ]
    );
    assert!(!lock_core().awaiting);
    // 无待回复位时的主动下行（桌宠自己冒话）照常入史
    push_reply("再补一句");
    assert_eq!(lock_core().history.len(), 3);
    assert!(!lock_core().awaiting);
    reset_core();
}

#[test]
fn toggle_and_close_drive_want_open() {
    reset_core();
    assert!(!want_open());
    assert!(!is_visible(), "诊断读数与期望位同源");
    toggle();
    assert!(want_open());
    assert!(is_visible());
    toggle();
    assert!(!want_open());
    // 关闭钮：期望位落 false，重复关闭幂等
    toggle();
    close();
    assert!(!want_open());
    close();
    assert!(!want_open());
}

// ---------------- 广播帧 / 通道计数（串行） ----------------

#[test]
fn chat_broadcast_frames_shape_and_seq_monotonic() {
    let _g = CHAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let srv = start();
    let mut c = Client::connect(srv.port);

    server::notify_chat_message("你好");
    let m = c.chat_event();
    assert_eq!(m.get("event"), Some(&serde_json::json!("chat")));
    assert_eq!(m.get("text"), Some(&serde_json::json!("你好")));
    let seq1 = m.get("seq").and_then(|v| v.as_u64()).expect("seq");

    server::notify_chat_reply("这是回复");
    let r = c.chat_event();
    assert_eq!(r.get("event"), Some(&serde_json::json!("chat_reply")));
    assert_eq!(r.get("text"), Some(&serde_json::json!("这是回复")));
    let seq2 = r.get("seq").and_then(|v| v.as_u64()).expect("seq");
    assert!(seq2 > seq1, "seq 必须单调递增：{seq1} -> {seq2}");

    // 再发一条：seq 继续递增（连接内/进程级皆可观测）
    server::notify_chat_message("第二条");
    let m2 = c.chat_event();
    let seq3 = m2.get("seq").and_then(|v| v.as_u64()).expect("seq");
    assert!(seq3 > seq2);
}

#[test]
fn hello_channel_counts_online() {
    let _g = CHAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(server::channels_online(), 0);
    let srv = start();
    let c = Client::connect_sync(srv.port, Some(r#"{"hello":"channel"}"#));
    assert!(
        wait_until(|| server::channels_online() == 1),
        "通道握手未计数"
    );

    // 断开 → 计数归零
    drop(c);
    assert!(
        wait_until(|| server::channels_online() == 0),
        "通道断开未归还计数"
    );
}

#[test]
fn chat_status_response_reflects_channel_presence() {
    // chat_status_response 现读进程级通道计数：0 通道=false。
    // 计数是进程全局的，与其他通道握手用例共享串行锁。
    let _g = CHAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(server::channels_online(), 0);
    let before = serde_json::from_str::<serde_json::Value>(&chat_status_response()).expect("json");
    assert_eq!(
        before.get("channel_online"),
        Some(&serde_json::json!(false))
    );
    assert_eq!(before.get("ok"), Some(&serde_json::json!(true)));

    // 真实 channel 握手连接入册 → true；断开归还 → false
    let srv = start();
    let c = Client::connect_sync(srv.port, Some(r#"{"hello":"channel"}"#));
    assert!(
        wait_until(|| server::channels_online() == 1),
        "通道握手未计数"
    );
    let during = serde_json::from_str::<serde_json::Value>(&chat_status_response()).expect("json");
    assert_eq!(during.get("channel_online"), Some(&serde_json::json!(true)));

    drop(c);
    assert!(
        wait_until(|| server::channels_online() == 0),
        "断开未归还计数"
    );
    let after = serde_json::from_str::<serde_json::Value>(&chat_status_response()).expect("json");
    assert_eq!(after.get("channel_online"), Some(&serde_json::json!(false)));
}

// ---------------- 握手窗口（BUG-20261224-007） ----------------

#[test]
fn broadcast_during_handshake_window_does_not_precede_the_ack() {
    // 旧实现连接一被 accept 就进广播表，握手窗口内（对端还没发首行）的
    // 广播会抢在 {"ok":true} 前成为首行——探测判不在场触发重拉、监督者/
    // 通道握手判失败丢连接。事件订阅必须挂在首行读取之后。
    let _serial = CHAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let srv = start();

    // 连上但先不发首行；给服务线程一点时间完成 accept（旧实现此刻即入册）
    let mut stream = TcpStream::connect(("127.0.0.1", srv.port)).expect("connect");
    stream.set_read_timeout(Some(DEADLINE)).unwrap();
    std::thread::sleep(Duration::from_millis(200));

    // 握手窗口内的广播（旧实现会投给这条还没握手的连接）
    server::notify_chat_message("窗口内");

    // 现在才发首行（探测形态，不置任何旗标）：应答必须是首行
    stream
        .write_all(b"{\"action\":\"hello\"}\n")
        .expect("send hello");
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut first = String::new();
    reader.read_line(&mut first).expect("read first line");
    let v: serde_json::Value = serde_json::from_str(first.trim()).expect("json");
    assert_eq!(
        v.get("ok"),
        Some(&serde_json::json!(true)),
        "握手应答必须是首行，实际: {first}"
    );

    // 握手完成后广播照常送达（订阅挂上了，不是事件全被吞）
    server::notify_chat_message("握手后");
    let mut line = String::new();
    reader.read_line(&mut line).expect("read event after ack");
    let v: serde_json::Value = serde_json::from_str(line.trim()).expect("json");
    assert_eq!(v.get("event").and_then(|e| e.as_str()), Some("chat"));
    assert_eq!(v.get("text").and_then(|t| t.as_str()), Some("握手后"));
}

// ---------------- 对话链路单属主（2026-12-25 属主绑定） ----------------

#[test]
fn chat_owner_claim_release_and_eviction_unit_flow() {
    let _g = CHAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    server::chat_owner_reset_for_tests();

    // 空闲 → 认领成功
    assert!(server::chat_owner_claim(101), "空闲认领必须成功");
    assert_eq!(server::chat_owner_get_for_tests(), Some(101));

    // 第二连接：属主 101 不在 EVENT_CLIENTS 注册表 = 死属主 → 逐出接管
    assert!(server::chat_owner_claim(202), "死属主必须被逐出让位");
    assert_eq!(server::chat_owner_get_for_tests(), Some(202));

    // 守卫式释放：旧属主 101 断开不清新属主 202
    server::chat_owner_release(101);
    assert_eq!(
        server::chat_owner_get_for_tests(),
        Some(202),
        "守卫式释放不得清掉接管者的认领"
    );

    // 属主自己断开 → 归零
    server::chat_owner_release(202);
    assert_eq!(server::chat_owner_get_for_tests(), None);
}

#[test]
fn chat_link_single_owner_second_gateway_rejected() {
    let _g = CHAT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    server::chat_owner_reset_for_tests();
    let srv = start();

    // 属主连接：正常握手 ok:true
    let owner = Client::connect_sync(srv.port, Some(r#"{"hello":"channel"}"#));
    assert!(
        wait_until(|| server::channels_online() == 1),
        "属主握手未计数"
    );

    // 后来者：raw 连接发 hello:channel → 诚实拒绝（ok:false + err=chat_owned），
    // 不入计数、连接即断
    let mut second = TcpStream::connect(("127.0.0.1", srv.port)).expect("connect");
    second
        .write_all(b"{\"hello\":\"channel\"}\n")
        .expect("write hello");
    let mut line = String::new();
    second.set_read_timeout(Some(DEADLINE)).unwrap();
    BufReader::new(second.try_clone().expect("clone"))
        .read_line(&mut line)
        .expect("read reject");
    let v: serde_json::Value = serde_json::from_str(line.trim()).expect("reject json");
    assert_eq!(v.get("ok"), Some(&serde_json::json!(false)));
    assert_eq!(v.get("err"), Some(&serde_json::json!("chat_owned")));
    // 连接已被服务端关闭（EOF）
    let mut eof_line = String::new();
    let n = BufReader::new(second)
        .read_line(&mut eof_line)
        .expect("eof read");
    assert_eq!(n, 0, "拒绝后服务端必须关闭连接");
    assert_eq!(server::channels_online(), 1, "被拒连接不得计入在线数");

    // 属主退场 → 自动让位 → 第三个连接正常握手
    drop(owner);
    assert!(
        wait_until(|| server::channels_online() == 0),
        "属主断开未归还计数"
    );
    let third = Client::connect_sync(srv.port, Some(r#"{"hello":"channel"}"#));
    assert!(
        wait_until(|| server::channels_online() == 1),
        "让位后新属主握手未计数"
    );
    drop(third);
    assert!(
        wait_until(|| server::channels_online() == 0),
        "收尾未归还计数"
    );
    server::chat_owner_reset_for_tests();
}
