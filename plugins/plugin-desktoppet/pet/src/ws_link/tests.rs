//! ws_link 测试：纯函数组 + 契约锁 + 活体回环组（std TcpListener 假 gateway，
//! `tungstenite::accept` 扮演服务端——wire 形态与 gateway 认证臂逐字对齐）。
//!
//! 纪律：
//! - 每个活体测试自持临时目录 + 随机端口 listener，互不串扰；
//! - 所有测试以 EngineGone 收工（丢引擎接收端 + 发一请求），不留活线程
//!   重连打到别的测试端口上；
//! - 断言帧一律谓词匹配（跳过不匹配的外来帧——并行测试的迟到帧/杂帧
//!   不构成假红）。

use super::*;
use crate::server::LineReq;
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc::{self, Receiver};
use tungstenite::protocol::WebSocket as GwSocket;

// ---------------------------------------------------------------------------
// 假 gateway 夹具
// ---------------------------------------------------------------------------

const FAKE_AUTH_OK: &str = r#"{"type":"auth_ok"}"#;
const FAKE_AUTH_ERR: &str = r#"{"type":"auth_err","message":"authentication failed"}"#;

fn fake_token(seed: &str) -> String {
    let mut s = String::from(seed);
    while s.len() < 64 {
        s.push('0');
    }
    s
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pet_ws_link_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("建临时目录");
    dir
}

fn write_link_config(path: &Path, port: u16, token: &str) {
    std::fs::write(
        path,
        serde_json::json!({
            "ws": format!("ws://127.0.0.1:{port}/ws"),
            "token": token,
        })
        .to_string(),
    )
    .expect("写反连配置");
}

fn accept_with_timeout(listener: &TcpListener, wait: Duration) -> Option<TcpStream> {
    listener.set_nonblocking(true).expect("set_nonblocking");
    let deadline = Instant::now() + wait;
    loop {
        match listener.accept() {
            Ok((s, _)) => {
                s.set_nonblocking(false).expect("set_nonblocking off");
                return Some(s);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => return None,
        }
    }
}

/// 接受一条 pet 连接并完成 WS 服务端握手。
fn accept_ws(listener: &TcpListener, wait: Duration) -> GwSocket<TcpStream> {
    let stream =
        accept_with_timeout(listener, wait).unwrap_or_else(|| panic!("pet 未在时限内发起连接"));
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set_read_timeout");
    tungstenite::accept(stream).unwrap_or_else(|e| panic!("WS 服务端握手失败: {e}"))
}

/// 读到第一条满足谓词的文本帧（其余帧跳过；`is_poll_tick` 噪声继续等）。
fn read_text_matching(
    gw: &mut GwSocket<TcpStream>,
    wait: Duration,
    pred: impl Fn(&str) -> bool,
) -> Result<String, String> {
    gw.get_mut()
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("set_read_timeout");
    let deadline = Instant::now() + wait;
    loop {
        if Instant::now() >= deadline {
            return Err("等待匹配文本帧超时".into());
        }
        match gw.read() {
            Ok(Message::Text(t)) => {
                if pred(t.as_str()) {
                    return Ok(t.as_str().to_string());
                }
                // 不匹配的文本帧（外来事件/迟到帧）跳过
            }
            Ok(_) => continue,
            Err(e) if is_poll_tick(&e) => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn read_auth_token(gw: &mut GwSocket<TcpStream>) -> String {
    let auth = read_text_matching(gw, Duration::from_secs(10), |t| {
        t.contains("\"type\":\"auth\"")
    })
    .expect("未收到认证帧");
    let v: serde_json::Value = serde_json::from_str(&auth).expect("认证帧非法 JSON");
    assert_eq!(v["role"], "desktoppet", "认证帧 role 必须是 desktoppet");
    v["token"].as_str().expect("认证帧缺 token").to_string()
}

/// pet 收到 auth_err 后必须**自行断开**（连接消失/Close/Reset 都算）。
fn saw_disconnect(gw: &mut GwSocket<TcpStream>, wait: Duration) -> bool {
    gw.get_mut()
        .set_read_timeout(Some(Duration::from_millis(200)))
        .expect("set_read_timeout");
    let deadline = Instant::now() + wait;
    loop {
        if Instant::now() >= deadline {
            return false;
        }
        match gw.read() {
            Ok(Message::Close(_)) => return true,
            Ok(_) => continue,
            Err(WsError::ConnectionClosed) => return true,
            Err(e) if is_poll_tick(&e) => continue,
            Err(_) => return true, // TCP 层断开（Reset/EOF）
        }
    }
}

type LinesRx = Option<Receiver<LineReq>>;

fn recv_line(lines_rx: &Receiver<LineReq>, wait: Duration) -> (String, Sender<String>) {
    let req = lines_rx.recv_timeout(wait).expect("引擎未在时限内收到请求");
    (req.0, req.1)
}

/// 收工收尾：丢引擎接收端 + 发一请求 → 反连线程 EngineGone 退出。
fn finish_engine_gone(handle: &JoinHandle<()>, lines_rx: LinesRx, gw: &mut GwSocket<TcpStream>) {
    drop(lines_rx);
    gw.send(Message::text(r#"{"reqId":900,"line":"bye"}"#))
        .expect("发收工请求失败");
    let deadline = Instant::now() + Duration::from_secs(3);
    while !handle.is_finished() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(handle.is_finished(), "EngineGone 后反连线程应收工");
}

/// 等条件成立（租约授予/归还发生在反连线程，与测试线程异步）。
fn wait_until(mut cond: impl FnMut() -> bool) -> bool {
    let t0 = Instant::now();
    while !cond() {
        // (BUG-20270101-014) 3s 预算在满载 CI VM 上被吹（auth_ok 已送达、
        // 授权路径线程调度慢一步即红，两日三面复红），放宽到 10s；
        // 成功路径仍是条件成立即返回，不加常量延迟。
        if t0.elapsed() > Duration::from_secs(10) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

// ---------------------------------------------------------------------------
// 纯函数组
// ---------------------------------------------------------------------------

#[test]
fn env_path_blank_is_none() {
    assert_eq!(env_path(None), None);
    assert_eq!(env_path(Some(String::new())), None);
    assert_eq!(env_path(Some("   ".into())), None);
    assert_eq!(
        env_path(Some("C:/tmp/desktop-pet.ws.json".into())),
        Some(PathBuf::from("C:/tmp/desktop-pet.ws.json"))
    );
}

#[test]
fn parse_link_config_shapes() {
    let cfg = parse_link_config(r#"{"ws":"ws://127.0.0.1:49000/ws","token":"abc"}"#)
        .expect("合法配置应解析");
    assert_eq!(cfg.ws, "ws://127.0.0.1:49000/ws");
    assert_eq!(cfg.token, "abc");
    // 多余键忽略 + 首尾空白容忍
    let cfg2 = parse_link_config(r#"{"ws":" ws://127.0.0.1:1/ws ","token":" t ","extra":1}"#)
        .expect("多余键应忽略");
    assert_eq!(cfg2.ws, "ws://127.0.0.1:1/ws");
    assert_eq!(cfg2.token, "t");
    for bad in [
        r#"{"token":"abc"}"#,            // 缺 ws
        r#"{"ws":"ws://x/ws"}"#,         // 缺 token
        r#"{"ws":"","token":"a"}"#,      // ws 空
        r#"{"ws":"ws://x","token":""}"#, // token 空
        "not json",                      // 非 JSON
    ] {
        assert!(parse_link_config(bad).is_err(), "应拒绝: {bad}");
    }
}

#[test]
fn link_config_debug_redacts_token() {
    // SEC-002：凭据字段不得进 Debug。
    let cfg = parse_link_config(r#"{"ws":"ws://127.0.0.1:1/ws","token":"SECRET"}"#).expect("解析");
    let rendered = format!("{cfg:?}");
    assert!(
        !rendered.contains("SECRET"),
        "Debug 不得泄露 token: {rendered}"
    );
    assert!(rendered.contains("len=6"), "应暴露长度: {rendered}");
}

#[test]
fn ws_addr_and_path_shapes() {
    let (addr, path) = ws_addr_and_path("ws://127.0.0.1:49000/ws").expect("v4+路径");
    assert_eq!(addr.to_string(), "127.0.0.1:49000");
    assert_eq!(path, "/ws");
    let (_addr, path) = ws_addr_and_path("ws://127.0.0.1:49000").expect("v4 缺路径");
    assert_eq!(path, "/");
    let (addr, path) = ws_addr_and_path("ws://[::1]:49000/ws").expect("v6 方括号");
    assert_eq!(addr.to_string(), "[::1]:49000");
    assert_eq!(path, "/ws");
    assert_eq!(ws_url_host(addr.ip()), "[::1]");
    for bad in [
        "wss://127.0.0.1:49000/ws",
        "ws://example.com:80/ws", // 主机名不解析
        "ws://127.0.0.1/ws",      // 缺端口
        "ws://127.0.0.1:0/ws",    // 端口 0
        "ws://127.0.0.1:49000/ws?x=1",
        "ws://[::1]/ws", // v6 缺端口
        "http://127.0.0.1:49000",
        "ws://:49000/ws",
    ] {
        assert!(ws_addr_and_path(bad).is_err(), "应拒绝: {bad}");
    }
}

#[test]
fn auth_frame_carries_role_and_token() {
    let frame = auth_frame("tok");
    let v: serde_json::Value = serde_json::from_str(&frame).expect("JSON");
    assert_eq!(v["type"], "auth");
    assert_eq!(v["role"], "desktoppet");
    assert_eq!(v["token"], "tok");
}

#[test]
fn classify_auth_reply_matches_wire_types() {
    assert_eq!(classify_auth_reply(FAKE_AUTH_OK), AuthReply::Ok);
    assert_eq!(classify_auth_reply(FAKE_AUTH_ERR), AuthReply::Rejected);
    assert_eq!(
        classify_auth_reply(r#"{"type":"system"}"#),
        AuthReply::Other
    );
    assert_eq!(classify_auth_reply("garbage"), AuthReply::Other);
    assert_eq!(classify_auth_reply(""), AuthReply::Other);
}

#[test]
fn parse_request_trims_and_validates() {
    assert_eq!(
        parse_request(r#"{"reqId":7,"line":"  X  "}"#),
        Some((7, "X".into()))
    );
    assert_eq!(
        parse_request(r#"{"reqId":1,"line":"{\"action\":\"state\"}\n"}"#),
        Some((1, r#"{"action":"state"}"#.into()))
    );
    assert_eq!(parse_request(r#"{"reqId":7}"#,), None); // 缺 line
    assert_eq!(parse_request(r#"{"line":"X"}"#), None); // 缺 reqId
    assert_eq!(parse_request(r#"{"reqId":"7","line":"X"}"#), None); // 非数字
    assert_eq!(parse_request(r#"{"reqId":8,"line":"   "}"#), None); // 空
    assert_eq!(parse_request("garbage"), None);
}

#[test]
fn reply_and_error_frames_shape() {
    // serde_json 默认 BTreeMap 键序（字母序）——按字段断言，不赌键序
    // （gateway 侧 serde 按字段解析，键序无关）。
    let v: serde_json::Value =
        serde_json::from_str(&reply_frame(7, r#"{"ok":true}"#)).expect("JSON");
    assert_eq!(v["reqId"], 7);
    assert_eq!(v["reply"], r#"{"ok":true}"#);
    let e: serde_json::Value = serde_json::from_str(&error_frame(8, "timeout")).expect("JSON");
    assert_eq!(e["reqId"], 8);
    assert_eq!(e["error"], "timeout");
    let e9: serde_json::Value =
        serde_json::from_str(&error_frame(9, "engine_closed")).expect("JSON");
    assert_eq!(e9["reqId"], 9);
    assert_eq!(e9["error"], "engine_closed");
}

#[test]
fn strip_event_newline_strips_trailing_only() {
    assert_eq!(strip_event_newline("abc\n"), "abc");
    assert_eq!(strip_event_newline("abc\r\n"), "abc");
    assert_eq!(strip_event_newline("abc"), "abc");
    assert_eq!(strip_event_newline(""), "");
    assert_eq!(strip_event_newline("a\nb"), "a\nb"); // 中间换行保留
}

#[test]
fn backoff_for_doubles_and_caps() {
    assert_eq!(backoff_for(1, CAP_LINK), Duration::from_millis(500));
    assert_eq!(backoff_for(2, CAP_LINK), Duration::from_millis(1000));
    assert_eq!(backoff_for(3, CAP_LINK), CAP_LINK); // 2s 封顶
    assert_eq!(backoff_for(10, CAP_LINK), CAP_LINK);
    assert_eq!(backoff_for(1, CAP_REJECT), Duration::from_millis(500));
    assert_eq!(backoff_for(10, CAP_REJECT), CAP_REJECT); // 30s 封顶
    assert_eq!(backoff_for(0, CAP_LINK), Duration::from_millis(500)); // 防御
}

#[test]
fn is_poll_tick_covers_timeout_and_wouldblock() {
    let tick = |kind: std::io::ErrorKind| WsError::Io(std::io::Error::new(kind, "x"));
    assert!(is_poll_tick(&tick(std::io::ErrorKind::WouldBlock)));
    assert!(is_poll_tick(&tick(std::io::ErrorKind::TimedOut)));
    assert!(!is_poll_tick(&WsError::ConnectionClosed));
    assert!(!is_poll_tick(&tick(std::io::ErrorKind::ConnectionRefused)));
}

#[test]
fn log_gate_admits_once_per_window() {
    let mut gate = LogGate::default();
    assert!(gate.admit(Duration::from_secs(60)));
    assert!(!gate.admit(Duration::from_secs(60)));
    // 手推时间窗：把 last 倒回 61s 前
    gate.last = Some(Instant::now() - Duration::from_secs(61));
    assert!(gate.admit(Duration::from_secs(60)));
}

// ---------------------------------------------------------------------------
// 契约锁（跨 crate 字面量互指——任一侧漂移立即红）
// ---------------------------------------------------------------------------

#[test]
fn contract_literals_match_truth_sources() {
    // nemesisbot/src/pet_hub.rs：配置文件名 / env 键 / consumer role
    let hub = include_str!("../../../../../nemesisbot/src/pet_hub.rs");
    assert!(
        hub.contains("NEMESIS_PET_WS_CONNECT"),
        "pet_hub.rs 必须继续声明 env 键 NEMESIS_PET_WS_CONNECT（壳 executor 注入依据）"
    );
    assert!(
        hub.contains("desktop-pet.ws.json"),
        "pet_hub.rs 必须继续写 desktop-pet.ws.json（pet 每次重连重读）"
    );
    assert!(
        hub.contains("\"desktoppet\""),
        "pet_hub.rs consumer role 必须是 desktoppet"
    );
    // crates/nemesis-utils/src/ws_first_auth.rs：认证 wire 字面量
    let auth = include_str!("../../../../../crates/nemesis-utils/src/ws_first_auth.rs");
    assert!(
        auth.contains(r#"{"type":"auth_ok"}"#),
        "ws_first_auth.rs AUTH_OK_TEXT 契约漂移"
    );
    assert!(
        auth.contains(r#"{"type":"auth_err","message":"authentication failed"}"#),
        "ws_first_auth.rs AUTH_ERR_TEXT 契约漂移"
    );
    // shell/src/executor.rs：壳经 NEMESIS_PET_WS_CONNECT 注入配置路径
    let executor = include_str!("../../../shell/src/executor.rs");
    assert!(
        executor.contains("NEMESIS_PET_WS_CONNECT"),
        "壳 executor 必须经 NEMESIS_PET_WS_CONNECT 注入反连配置路径"
    );
}

// ---------------------------------------------------------------------------
// 活体回环组（假 gateway）
// ---------------------------------------------------------------------------

/// 首连前提的持有物：一次完整搭建（全新端口/目录/租约/线程）+ 连接 1
/// 认证成功 + 租约授予 + 在线置位。
struct RoundtripPremise {
    dir: PathBuf,
    listener: TcpListener,
    token: String,
    lease: Arc<Lease>,
    lines_rx: LinesRx,
    handle: JoinHandle<()>,
    gw: GwSocket<TcpStream>,
}

/// 一次前提搭建。Err 或 panic 都算本次尝试失败（由重试外壳兜住推倒）。
/// (BUG-20270102-003) 满载 CI VM 上 TCP backlog 复位可打断首连——pet 侧
/// 「认证中断 Connection reset」连发、退避重连窗跨过授予预算（两日五面
/// 复红；BUG-20270101-014 只放宽了等待预算没治住复位族）。前提独立成
/// 可重试单元，整体推倒重来。
fn establish_roundtrip_premise(tag: &str) -> Result<RoundtripPremise, String> {
    let dir = temp_dir(tag);
    let cfg_path = dir.join("desktop-pet.ws.json");
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| format!("bind: {e}"))?;
    let port = listener.local_addr().unwrap().port();
    let token = fake_token(tag);
    write_link_config(&cfg_path, port, &token);

    let lease = Lease::managed(
        Duration::from_secs(60),
        Duration::from_secs(60),
        Box::new(|| {}),
    );
    let (lines_tx, lines_rx) = mpsc::channel::<LineReq>();
    let mut lines_rx: LinesRx = Some(lines_rx);
    let handle = spawn_with(cfg_path.clone(), Arc::clone(&lease), lines_tx);

    // 连接 1：认证（前提重试面——backlog 复位/调度饥饿都落在这里）
    let mut gw = accept_ws(&listener, Duration::from_secs(10));
    if read_auth_token(&mut gw) != token {
        return Err("认证帧 token 不符".into());
    }
    gw.send(Message::text(FAKE_AUTH_OK))
        .map_err(|e| format!("发 auth_ok: {e}"))?;
    let granted = wait_until(|| lease.supervisors() == 1 && link_online());
    if !granted {
        return Err(format!(
            "auth 成功后 10s 租约未授予/在线未置位（B2 接线）：supervisors={} online={}",
            lease.supervisors(),
            link_online()
        ));
    }
    assert!(lease.ever_had_supervisor(), "首连看门狗应被取消");
    Ok(RoundtripPremise {
        dir,
        listener,
        token,
        lease,
        lines_rx,
        handle,
        gw,
    })
}

/// 正文（前提成立后零重试）：请求往返 → 超时 → engine_closed → 事件
/// → Close 重连 → EngineGone 收工。历史红全部落在首连前提，正文零红。
fn roundtrip_body(p: RoundtripPremise) {
    let RoundtripPremise {
        dir,
        listener,
        token,
        lease,
        mut lines_rx,
        handle,
        mut gw,
    } = p;

    // 请求往返（带首尾空白 + 尾换行——pet 应 trim）
    gw.send(Message::text(
        r#"{"reqId":7,"line":"  {\"action\":\"state\"}  \n"}"#,
    ))
    .expect("发请求 7");
    let (line, resp_tx) = recv_line(lines_rx.as_ref().unwrap(), Duration::from_secs(5));
    assert_eq!(line, r#"{"action":"state"}"#, "line 应 trim");
    resp_tx.send(r#"{"ok":true}"#.into()).expect("回填");
    let reply = read_text_matching(&mut gw, Duration::from_secs(5), |t| {
        t.contains("\"reqId\":7")
    })
    .expect("未收到回执帧");
    assert!(
        reply.contains(r#""reply":"{\"ok\":true}""#),
        "回执应携带引擎响应原文: {reply}"
    );

    // 超时：持 sender 不回 → ≈2s 后 error timeout
    gw.send(Message::text(r#"{"reqId":8,"line":"slow"}"#))
        .expect("发请求 8");
    let (_, resp_tx8) = recv_line(lines_rx.as_ref().unwrap(), Duration::from_secs(5));
    let err8 = read_text_matching(&mut gw, Duration::from_secs(5), |t| {
        t.contains("\"reqId\":8") && t.contains("\"error\"")
    })
    .expect("未收到超时错误帧");
    assert!(
        err8.contains(r#""error":"timeout""#),
        "应报 timeout: {err8}"
    );
    drop(resp_tx8); // 超时裁决之后才丢，避免 engine_closed 抢先

    // engine_closed：立即丢 sender → 下一 tick 报 engine_closed
    gw.send(Message::text(r#"{"reqId":9,"line":"drop"}"#))
        .expect("发请求 9");
    let (_, resp_tx9) = recv_line(lines_rx.as_ref().unwrap(), Duration::from_secs(5));
    drop(resp_tx9);
    let err9 = read_text_matching(&mut gw, Duration::from_secs(5), |t| {
        t.contains("\"reqId\":9") && t.contains(r#""error":"engine_closed""#)
    })
    .expect("未收到 engine_closed 错误帧");

    // 事件：无 reqId 帧文本 = 广播原文去尾换行
    let guard = crate::server::EVENT_BROADCAST_LOCK.lock().expect("锁");
    crate::server::notify_chat_message("hi");
    drop(guard);
    let event = read_text_matching(&mut gw, Duration::from_secs(5), |t| {
        t.contains("\"event\":\"chat\"") && !t.contains("reqId")
    })
    .expect("未收到 chat 事件帧");
    assert!(event.contains(r#""text":"hi""#), "事件应携带文本: {event}");
    assert!(!event.ends_with('\n'), "事件帧不得带尾换行");

    // 网关 Close 握手 → pet 退出 serve 并重连
    gw.close(None).expect("close");
    assert!(
        wait_until(|| lease.supervisors() == 0 && !link_online()),
        "serve 终态应归还租约并复位在线态"
    );
    let mut gw2 = accept_ws(&listener, Duration::from_secs(10));
    assert_eq!(read_auth_token(&mut gw2), token, "重连应带同一 token");
    gw2.send(Message::text(FAKE_AUTH_OK)).expect("发 auth_ok 2");
    assert!(
        wait_until(|| lease.supervisors() == 1),
        "重连 auth 成功应重新授予租约"
    );

    // 收工
    finish_engine_gone(&handle, lines_rx.take(), &mut gw2);
    assert!(
        wait_until(|| lease.supervisors() == 0 && !link_online()),
        "EngineGone 收工应归还租约并复位在线态"
    );
    assert!(!err9.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn live_roundtrip_against_fake_gateway() {
    // (BUG-20270102-003) 前提重试 ×3：panic 与 Err 双路都算尝试失败。
    // 目录名带 attempt 后缀——temp_dir 按进程号命名，同 tag 会互删，
    // 跨尝试不得共用；失败尝试的旧线程只打旧端口（已关），互不串扰。
    let mut last_err = String::from("premise 未执行");
    for attempt in 1..=3 {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            establish_roundtrip_premise(&format!("t1_a{attempt}"))
        }));
        match r {
            Ok(Ok(p)) => {
                roundtrip_body(p);
                return;
            }
            Ok(Err(e)) => last_err = format!("attempt {attempt}: {e}"),
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .map(|s| (*s).to_string())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "非字符串 panic".to_string());
                last_err = format!("attempt {attempt} panic: {msg}");
            }
        }
        eprintln!("[premise-retry] {last_err}——推倒重来（全新端口/租约/线程）");
    }
    panic!("首连前提三次未立（负载复位族，BUG-20270102-003）：{last_err}");
}

/// 网关硬断（认证等待中直断 TCP）→ pet 报 Unreachable → 退避重连成功。
#[test]
fn live_reconnects_after_gateway_drop() {
    let dir = temp_dir("t2");
    let cfg_path = dir.join("desktop-pet.ws.json");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let token = fake_token("t2");
    write_link_config(&cfg_path, port, &token);

    let (lines_tx, lines_rx) = mpsc::channel::<LineReq>();
    let mut lines_rx: LinesRx = Some(lines_rx);
    let handle = spawn_with(cfg_path.clone(), Lease::standalone(), lines_tx);

    // 连接 1：认证帧到达后立即硬断（不回 auth_ok）
    let mut gw1 = accept_ws(&listener, Duration::from_secs(10));
    assert_eq!(read_auth_token(&mut gw1), token);
    drop(gw1);

    // 连接 2：退避后重试，认证成功
    let mut gw2 = accept_ws(&listener, Duration::from_secs(10));
    assert_eq!(read_auth_token(&mut gw2), token);
    gw2.send(Message::text(FAKE_AUTH_OK)).expect("发 auth_ok");

    finish_engine_gone(&handle, lines_rx.take(), &mut gw2);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 拒认：pet 必须自行断开；文件换 token = 轮换竞态立即重试并用新 token
/// 建链。
#[test]
fn live_auth_rejected_self_disconnects() {
    let dir = temp_dir("t3");
    let cfg_path = dir.join("desktop-pet.ws.json");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let token_a = fake_token("t3a");
    write_link_config(&cfg_path, port, &token_a);

    let (lines_tx, lines_rx) = mpsc::channel::<LineReq>();
    let mut lines_rx: LinesRx = Some(lines_rx);
    let handle = spawn_with(cfg_path.clone(), Lease::standalone(), lines_tx);

    // 连接 1：auth → auth_err → pet 自行断开
    let mut gw1 = accept_ws(&listener, Duration::from_secs(10));
    assert_eq!(read_auth_token(&mut gw1), token_a);
    gw1.send(Message::text(FAKE_AUTH_ERR)).expect("发 auth_err");
    assert!(
        saw_disconnect(&mut gw1, Duration::from_secs(5)),
        "pet 收到 auth_err 后未自行断开"
    );

    // 连接 2（退避重试，仍旧 token）→ 换发凭据 → 再拒 → 轮换竞态立即重试
    let mut gw2 = accept_ws(&listener, Duration::from_secs(10));
    assert_eq!(read_auth_token(&mut gw2), token_a);
    let token_b = fake_token("t3b");
    write_link_config(&cfg_path, port, &token_b);
    gw2.send(Message::text(FAKE_AUTH_ERR))
        .expect("发 auth_err 2");
    assert!(
        saw_disconnect(&mut gw2, Duration::from_secs(5)),
        "第二次拒认后 pet 未自行断开"
    );

    // 连接 3：新 token（无退避等待——轮换竞态立即重试）
    let mut gw3 = accept_ws(&listener, Duration::from_secs(10));
    assert_eq!(
        read_auth_token(&mut gw3),
        token_b,
        "轮换竞态重试应带新 token"
    );
    gw3.send(Message::text(FAKE_AUTH_OK)).expect("发 auth_ok");

    // 链路可用验证
    gw3.send(Message::text(r#"{"reqId":1,"line":"ping"}"#))
        .expect("发请求");
    let (line, resp_tx) = recv_line(lines_rx.as_ref().unwrap(), Duration::from_secs(5));
    assert_eq!(line, "ping");
    resp_tx.send("pong".into()).expect("回填");
    let reply = read_text_matching(&mut gw3, Duration::from_secs(5), |t| {
        t.contains("\"reqId\":1")
    })
    .expect("未收到回执");
    assert!(reply.contains(r#""reply":"pong""#), "回执形状: {reply}");

    finish_engine_gone(&handle, lines_rx.take(), &mut gw3);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 配置文件缺席 → 安静退避；文件出现后 ≤3s 建链。
#[test]
fn live_config_missing_then_appears() {
    let dir = temp_dir("t4");
    let cfg_path = dir.join("desktop-pet.ws.json");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let token = fake_token("t4");

    let (lines_tx, lines_rx) = mpsc::channel::<LineReq>();
    let mut lines_rx: LinesRx = Some(lines_rx);
    let handle = spawn_with(cfg_path.clone(), Lease::standalone(), lines_tx);

    // 缺席窗口：pet 首次读取失败 → 500ms 退避——此间不应有连接
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        accept_with_timeout(&listener, Duration::from_millis(100)).is_none(),
        "配置缺席期不应有连接"
    );

    write_link_config(&cfg_path, port, &token);
    let mut gw = accept_ws(&listener, Duration::from_secs(10));
    assert_eq!(read_auth_token(&mut gw), token);
    gw.send(Message::text(FAKE_AUTH_OK)).expect("发 auth_ok");

    gw.send(Message::text(r#"{"reqId":1,"line":"hi"}"#))
        .expect("发请求");
    let (line, resp_tx) = recv_line(lines_rx.as_ref().unwrap(), Duration::from_secs(5));
    assert_eq!(line, "hi");
    resp_tx.send("ok".into()).expect("回填");

    finish_engine_gone(&handle, lines_rx.take(), &mut gw);
    let _ = std::fs::remove_dir_all(&dir);
}

/// 引擎退出（接收端丢弃）→ 转发失败 → 反连线程 EngineGone 收工。
#[test]
fn live_engine_gone_exits_thread() {
    let dir = temp_dir("t5");
    let cfg_path = dir.join("desktop-pet.ws.json");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().unwrap().port();
    let token = fake_token("t5");
    write_link_config(&cfg_path, port, &token);

    let (lines_tx, lines_rx) = mpsc::channel::<LineReq>();
    let mut lines_rx: LinesRx = Some(lines_rx);
    let handle = spawn_with(cfg_path.clone(), Lease::standalone(), lines_tx);

    let mut gw = accept_ws(&listener, Duration::from_secs(10));
    assert_eq!(read_auth_token(&mut gw), token);
    gw.send(Message::text(FAKE_AUTH_OK)).expect("发 auth_ok");

    finish_engine_gone(&handle, lines_rx.take(), &mut gw);
    let _ = std::fs::remove_dir_all(&dir);
}
