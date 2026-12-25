//! 托管租约与托管形态适配的测试。
//!
//! 服务一律走 `server::spawn_with` + 临时目录端口文件（不碰全局落点
//! `%TEMP%\desktop-pet.port`）；退出动作与控制台呼出器全部注入观察器——测试
//! 进程里绝不出现真实的 `process::exit` 与控制台子进程，也不置进程级托管
//! 标记（`mark_managed`/`mark_lost` 并行测试会互相污染，相关判断一律走纯
//! 函数形态）。
//!
//! 事件广播是进程级的（推给所有在线连接）：并行用例的广播会串进彼此的
//! 连接，所以读应答一律跳过事件帧；会广播的用例彼此串行。

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use super::*;
use crate::server;

/// 等待条件成立的墙钟上限
const DEADLINE: Duration = Duration::from_secs(5);
const SUPERVISOR_HELLO: &str = "{\"hello\":\"supervisor\"}";
const CONSOLE_HELLO: &str = "{\"hello\":\"console\"}";

/// 会广播事件的用例的串行锁（进程级注册表 + 控制台计数 + 呼出器槽；
/// 与 chat/tests.rs 的广播用例共享同一把锁——无过滤 event() 会吃到任何
/// 广播帧，跨文件不互斥=并行交错假红）
use crate::server::EVENT_BROADCAST_LOCK as CONSOLE_LOCK;
static DIR_SEQ: AtomicUsize = AtomicUsize::new(0);

/// 测试用临时目录（进程号 + 序号命名，Drop 时清理）
struct TmpDir(std::path::PathBuf);

impl TmpDir {
    fn new() -> Self {
        let n = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("desktop-pet-test-{}-{n}", std::process::id()));
        let _ = std::fs::create_dir_all(&p);
        Self(p)
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// 测试服务：临时端口文件 + 租约 + 自退计数，不带控制台。引擎侧无人排水
/// （收端留在结构体里保活），握手之外的命令一律 2 秒后 timeout——本文件的
/// 用例只走握手与事件推送。
struct TestServer {
    port: u16,
    lease: Arc<Lease>,
    /// 自退动作执行次数
    fired: Arc<AtomicUsize>,
    _dir: TmpDir,
    _shared: Arc<Mutex<server::Shared>>,
    _engine_rx: mpsc::Receiver<server::LineReq>,
}

/// 起一个托管形态的测试服务（租约已 arm）
fn managed(zero_after: Duration, first_after: Duration) -> TestServer {
    let fired = Arc::new(AtomicUsize::new(0));
    let lease = Lease::managed(zero_after, first_after, {
        let fired = Arc::clone(&fired);
        Box::new(move || {
            fired.fetch_add(1, Ordering::SeqCst);
        })
    });
    start(lease, fired)
}

/// 起一个独立形态（no-op 租约）的测试服务
fn standalone() -> TestServer {
    start(Lease::standalone(), Arc::new(AtomicUsize::new(0)))
}

fn start(lease: Arc<Lease>, fired: Arc<AtomicUsize>) -> TestServer {
    let dir = TmpDir::new();
    let shared = Arc::new(Mutex::new(server::Shared::default()));
    let (tx, rx) = mpsc::channel();
    let port = server::spawn_with(
        shared.clone(),
        tx,
        server::ServerOpts {
            port_file: dir.0.join("pet.port"),
            auto_console: false,
            lease: Arc::clone(&lease),
        },
    );
    TestServer {
        port,
        lease,
        fired,
        _dir: dir,
        _shared: shared,
        _engine_rx: rx,
    }
}

impl TestServer {
    fn fired(&self) -> usize {
        self.fired.load(Ordering::SeqCst)
    }
}

/// 测试客户端：连接 + 持久行读缓冲（一个 TCP 段里到达多帧时不丢行）
struct Client {
    stream: TcpStream,
    reader: BufReader<TcpStream>,
}

impl Client {
    fn connect(port: u16) -> Self {
        let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream.set_read_timeout(Some(DEADLINE)).unwrap();
        let _ = stream.set_nodelay(true);
        let reader = BufReader::new(stream.try_clone().expect("clone stream"));
        Self { stream, reader }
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

    /// 下一条事件帧
    fn event(&mut self) -> serde_json::Value {
        loop {
            let v = self.next_json();
            if v.get("event").is_some() {
                return v;
            }
        }
    }
}

/// 连接 + 发首行 + 读应答（连接保持打开，由调用方决定何时断开）
fn handshake(port: u16, first_line: &str) -> (Client, serde_json::Value) {
    let mut c = Client::connect(port);
    c.send(first_line);
    let ack = c.response();
    (c, ack)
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

/// 呼出器槽的复位守卫：用例结束（含 panic 展开）时注销呼出器
struct SpawnerGuard;

impl Drop for SpawnerGuard {
    fn drop(&mut self) {
        server::set_console_spawner(None);
    }
}

/// 登记一个计数呼出器，返回（守卫，计数）
fn counting_spawner() -> (SpawnerGuard, Arc<AtomicUsize>) {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = Arc::clone(&n);
    server::set_console_spawner(Some(Arc::new(move || {
        n2.fetch_add(1, Ordering::SeqCst);
    })));
    (SpawnerGuard, n)
}

fn ok() -> serde_json::Value {
    serde_json::json!({"ok": true})
}

// ---------- 租约计时 ----------

#[test]
fn standalone_lease_is_all_noop() {
    let lease = Lease::standalone();
    assert!(!lease.is_managed());
    lease.arm();
    lease.supervisor_connected();
    lease.supervisor_disconnected();
    assert_eq!(lease.supervisors(), 0);
    assert!(!lease.ever_had_supervisor());
    assert!(!lease.fired());
}

#[test]
fn managed_lease_fires_after_zero_window() {
    let srv = managed(Duration::from_millis(200), Duration::from_secs(60));
    let (sup, ack) = handshake(srv.port, SUPERVISOR_HELLO);
    assert_eq!(ack, ok());
    assert!(wait_until(|| srv.lease.supervisors() == 1));
    assert!(srv.lease.ever_had_supervisor());
    assert!(!srv.lease.fired());
    drop(sup);
    assert!(wait_until(|| srv.lease.fired()), "归零窗口到点应触发自退");
    assert_eq!(srv.fired(), 1);
}

#[test]
fn reconnect_within_zero_window_cancels_exit() {
    let srv = managed(Duration::from_millis(500), Duration::from_secs(60));
    let (sup, _) = handshake(srv.port, SUPERVISOR_HELLO);
    assert!(wait_until(|| srv.lease.supervisors() == 1));
    drop(sup);
    // 窗口过半前重连：旧监督者的归零监视应作废
    std::thread::sleep(Duration::from_millis(150));
    let (sup2, _) = handshake(srv.port, SUPERVISOR_HELLO);
    assert!(wait_until(|| srv.lease.supervisors() == 1));
    std::thread::sleep(Duration::from_millis(700));
    assert!(!srv.lease.fired(), "窗口内重连不应自退");
    assert_eq!(srv.fired(), 0);
    // 重连者常驻在线：再等一个窗口也不自退
    std::thread::sleep(Duration::from_millis(600));
    assert!(!srv.lease.fired());
    drop(sup2);
    assert!(
        wait_until(|| srv.lease.fired()),
        "重连者断开后应重新计时并自退"
    );
    assert_eq!(srv.fired(), 1);
}

#[test]
fn two_supervisors_must_both_disconnect() {
    let srv = managed(Duration::from_millis(200), Duration::from_secs(60));
    let (a, _) = handshake(srv.port, SUPERVISOR_HELLO);
    let (b, _) = handshake(srv.port, SUPERVISOR_HELLO);
    assert!(wait_until(|| srv.lease.supervisors() == 2));
    drop(a);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(srv.lease.supervisors(), 1);
    assert!(!srv.lease.fired(), "仍有一个监督者在线时不应自退");
    drop(b);
    assert!(wait_until(|| srv.lease.fired()));
    assert_eq!(srv.fired(), 1);
}

#[test]
fn first_connection_watchdog_fires_without_supervisor() {
    let srv = managed(Duration::from_secs(60), Duration::from_millis(200));
    assert!(!srv.lease.fired());
    assert!(wait_until(|| srv.lease.fired()), "首连看门狗到点应自退");
    assert!(!srv.lease.ever_had_supervisor());
    assert_eq!(srv.fired(), 1);
}

#[test]
fn supervisor_connection_cancels_first_watchdog() {
    let srv = managed(Duration::from_secs(60), Duration::from_millis(300));
    let (sup, _) = handshake(srv.port, SUPERVISOR_HELLO);
    assert!(wait_until(|| srv.lease.ever_had_supervisor()));
    std::thread::sleep(Duration::from_millis(600));
    assert!(!srv.lease.fired(), "已有监督者连上时首连看门狗不应自退");
    assert_eq!(srv.fired(), 0);
    drop(sup);
    // 首连窗口已过：之后的自退只看归零窗口（60 秒），这里保持不触发
    assert!(!srv.lease.fired());
}

#[test]
fn exit_action_runs_exactly_once() {
    let srv = managed(Duration::from_millis(100), Duration::from_millis(100));
    let (sup, _) = handshake(srv.port, SUPERVISOR_HELLO);
    assert!(wait_until(|| srv.lease.supervisors() == 1));
    drop(sup);
    assert!(wait_until(|| srv.lease.fired()));
    // 看门狗线程 100ms 后醒来复核：已触发过则不重复执行
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(srv.fired(), 1);
    // 触发后再有监督者连上/断开也不重复
    let (late, _) = handshake(srv.port, SUPERVISOR_HELLO);
    drop(late);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(srv.fired(), 1);
}

// ---------- 纯函数 ----------

#[test]
fn auto_run_verdict_table() {
    use AutoRunVerdict::*;
    // 关闭方向：各形态都放行（清掉独立形态留下的自启项）
    assert_eq!(auto_run_verdict(false, true, true), Proceed);
    assert_eq!(auto_run_verdict(false, true, false), Proceed);
    assert_eq!(auto_run_verdict(false, false, false), Proceed);
    // 开启方向：托管拒绝 > exe 放行 > 其余（DLL）拒绝
    assert_eq!(auto_run_verdict(true, true, true), RejectManaged);
    assert_eq!(auto_run_verdict(true, true, false), RejectManaged);
    assert_eq!(auto_run_verdict(true, false, true), Proceed);
    assert_eq!(auto_run_verdict(true, false, false), RejectDll);
}

#[test]
fn quit_event_message_shapes() {
    let plain = server::quit_event_message(false);
    assert_eq!(plain, "{\"event\":\"quit\"}\n");
    let lost = server::quit_event_message(true);
    assert_eq!(
        lost,
        "{\"event\":\"quit\",\"reason\":\"supervisor_lost\"}\n"
    );
    for frame in [&plain, &lost] {
        let v: serde_json::Value = serde_json::from_str(frame.trim()).unwrap();
        assert_eq!(v["event"], "quit");
    }
    // 其余退出路径的帧与旧版逐字节一致（不带 reason 键）
    let v: serde_json::Value = serde_json::from_str(plain.trim()).unwrap();
    assert!(v.get("reason").is_none());
}

#[test]
fn capability_line_shape() {
    let line = crate::capability_line();
    assert!(line.starts_with("desktop-pet caps "), "{line}");
    assert!(line.contains("managed=1"), "{line}");
    assert!(line.contains("supervisor=1"), "{line}");
    assert!(
        line.ends_with(&format!("version={}", env!("CARGO_PKG_VERSION"))),
        "{line}"
    );
    // 单行、无换行（监督者按整行解析）
    assert!(!line.contains('\n'));
    assert!(!line.contains('\r'));
}

#[test]
fn port_file_path_from_env_override() {
    let base = crate::port_file_path_from(None);
    assert_eq!(base, std::env::temp_dir().join("desktop-pet.port"));
    assert_eq!(crate::port_file_path_from(Some(String::new())), base);
    assert_eq!(crate::port_file_path_from(Some("   ".into())), base);
    let over = crate::port_file_path_from(Some("D:\\pet-data\\pet.port".into()));
    assert_eq!(over, std::path::PathBuf::from("D:\\pet-data\\pet.port"));
}

// ---------- 服务握手 ----------

#[test]
fn supervisor_handshake_counts_on_managed_lease() {
    let srv = managed(Duration::from_secs(60), Duration::from_secs(60));
    let (sup, ack) = handshake(srv.port, SUPERVISOR_HELLO);
    assert_eq!(ack, ok());
    assert!(wait_until(|| srv.lease.supervisors() == 1));
    drop(sup);
    assert!(wait_until(|| srv.lease.supervisors() == 0));
    assert!(!srv.lease.fired());
}

#[test]
fn supervisor_handshake_ignored_on_standalone_lease() {
    let srv = standalone();
    let (sup, ack) = handshake(srv.port, SUPERVISOR_HELLO);
    assert_eq!(ack, ok());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(srv.lease.supervisors(), 0, "独立形态不计监督者");
    assert!(!srv.lease.ever_had_supervisor());
    drop(sup);
    std::thread::sleep(Duration::from_millis(100));
    assert!(!srv.lease.fired());
}

#[test]
fn only_supervisor_hello_is_counted() {
    let srv = managed(Duration::from_millis(200), Duration::from_secs(60));
    // Agent 探测（{"action":"hello"}）与未知 hello 标记：应答 ok，但不计监督者
    let (probe, ack) = handshake(srv.port, "{\"action\":\"hello\"}");
    assert_eq!(ack, ok());
    let (other, ack2) = handshake(srv.port, "{\"hello\":\"nobody\"}");
    assert_eq!(ack2, ok());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(srv.lease.supervisors(), 0);
    assert!(!srv.lease.ever_had_supervisor());
    drop((probe, other));
    std::thread::sleep(Duration::from_millis(400));
    assert!(!srv.lease.fired(), "从未有监督者连上：断开不触发归零计时");
}

#[test]
fn handshake_must_be_the_first_line() {
    let srv = managed(Duration::from_millis(200), Duration::from_secs(60));
    // 第二行才报 supervisor：不是握手，不计数（否则任何客户端都能冒充）
    let mut c = Client::connect(srv.port);
    c.send("{\"hello\":\"nobody\"}");
    assert_eq!(c.response(), ok());
    c.send(SUPERVISOR_HELLO);
    // 非握手行进引擎：无人排水 → 2 秒后 timeout 应答
    let t0 = Instant::now();
    let resp = c.response();
    assert_eq!(resp, serde_json::json!({"ok": false, "err": "timeout"}));
    assert!(t0.elapsed() >= Duration::from_millis(1500));
    assert_eq!(srv.lease.supervisors(), 0);
    drop(c);
    assert!(!srv.lease.fired());
}

// ---------- 控制台在线计数与呼出 ----------

#[test]
fn console_hello_counts_console_online() {
    let _serial = CONSOLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let srv = managed(Duration::from_secs(60), Duration::from_secs(60));
    let (con, ack) = handshake(srv.port, CONSOLE_HELLO);
    assert_eq!(ack, ok());
    assert_eq!(server::console_online(), 1);
    // 控制台连接不计监督者
    assert_eq!(srv.lease.supervisors(), 0);
    drop(con);
    assert!(wait_until(|| server::console_online() == 0));
}

#[test]
fn notify_show_spawns_console_when_none_online() {
    let _serial = CONSOLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (guard, spawns) = counting_spawner();
    let srv = managed(Duration::from_secs(60), Duration::from_secs(60));
    // 只有非控制台客户端（Agent/监督者）在线：等于没有控制台
    let (agent, _) = handshake(srv.port, "{\"action\":\"hello\"}");
    server::notify_show();
    assert_eq!(spawns.load(Ordering::SeqCst), 1);
    // 2 秒冷却：连点两次不拉出两个控制台
    server::notify_show();
    assert_eq!(spawns.load(Ordering::SeqCst), 1);
    drop((agent, guard));
    assert_eq!(spawns.load(Ordering::SeqCst), 1);
}

#[test]
fn notify_show_does_not_spawn_when_console_online() {
    let _serial = CONSOLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (guard, spawns) = counting_spawner();
    let srv = managed(Duration::from_secs(60), Duration::from_secs(60));
    let (mut con, _) = handshake(srv.port, CONSOLE_HELLO);
    server::notify_show();
    // 已在线的控制台收到 show 事件（自己把窗口显示出来），不再多拉一个
    assert_eq!(con.event()["event"], "show");
    assert_eq!(spawns.load(Ordering::SeqCst), 0);
    drop((con, guard));
}

#[test]
fn notify_show_without_spawner_is_noop() {
    let _serial = CONSOLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // 独立形态不登记呼出器（它的控制台由连接线程的断开重拉负责）：
    // 没有客户端也没有呼出器时广播是 no-op
    server::notify_show();
    assert_eq!(server::console_online(), 0);
}

#[test]
fn event_frame_reaches_connected_client() {
    let _serial = CONSOLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let guard = SpawnerGuard;
    let srv = standalone();
    let (mut c1, _) = handshake(srv.port, "{\"action\":\"hello\"}");
    let (mut c2, _) = handshake(srv.port, "{\"action\":\"hello\"}");
    server::notify_action("dance", "start");
    let want = serde_json::json!({"event":"action","name":"dance","phase":"start"});
    assert_eq!(c1.event(), want);
    assert_eq!(c2.event(), want);
    // 断开的客户端在下一次广播时被清出注册表，不阻塞其余客户端
    drop(c1);
    server::notify_action("dance", "done");
    let done = c2.event();
    assert_eq!(done["phase"], "done");
    drop((c2, guard));
}
