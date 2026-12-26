//! 托管租约与托管形态适配的测试。
//!
//! B3 起行协议 TCP 服务退役：租约计时用例直接构造 `Lease` 并注入计数观察器
//! （测试进程里绝不出现真实的 `process::exit`），事件广播用例经
//! `server::subscribe_events` 拿接收端观测 `{"event":..}` 帧。不置进程级托管
//! 标记（`mark_managed`/`mark_lost` 并行测试会互相污染，相关判断一律走纯
//! 函数形态）。
//!
//! B2（2026-12-25）起监督者租约授予/归还归统一通道反连的 auth 面
//! （`ws_link.rs`）——计时用例直接驱动 `lease.supervisor_connected/
//! disconnected`；接线断言在 ws_link/tests.rs 活体组。
//!
//! 事件广播是进程级的：广播类用例与 chat/tests.rs 共享同一把串行锁
//! （`EVENT_BROADCAST_LOCK`）——跨文件不互斥=并行交错互相吃帧假红。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use super::*;
use crate::server;

/// 等待条件成立的墙钟上限
const DEADLINE: Duration = Duration::from_secs(5);

/// 会广播事件的用例的串行锁（进程级注册表；与 chat/tests.rs 的广播用例
/// 共享同一把锁——跨文件不互斥=并行交错假红）
use crate::server::EVENT_BROADCAST_LOCK as CONSOLE_LOCK;

/// 收一帧广播并解析成 JSON（帧文本带尾 `\n`，serde_json 容忍）
fn recv_json(rx: &mpsc::Receiver<String>) -> serde_json::Value {
    let line = rx.recv_timeout(DEADLINE).expect("广播帧超时");
    serde_json::from_str(line.trim()).expect("json frame")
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

/// 租约计时用例的载体：租约 + 自退计数观察器
struct LeaseTest {
    lease: Arc<Lease>,
    /// 自退动作执行次数
    fired: Arc<AtomicUsize>,
}

impl LeaseTest {
    fn fired(&self) -> usize {
        self.fired.load(Ordering::SeqCst)
    }
}

/// 起一个托管形态租约（自退动作注入计数观察器；已 arm）
fn managed(zero_after: Duration, first_after: Duration) -> LeaseTest {
    let fired = Arc::new(AtomicUsize::new(0));
    let lease = Lease::managed(zero_after, first_after, {
        let fired = Arc::clone(&fired);
        Box::new(move || {
            fired.fetch_add(1, Ordering::SeqCst);
        })
    });
    lease.arm();
    LeaseTest { lease, fired }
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
    // B2：租约授予/归还归 ws_link auth 面——计时语义直接驱动租约
    // （行协议监督者握手已退役，不再授予）。
    srv.lease.supervisor_connected();
    assert_eq!(srv.lease.supervisors(), 1);
    assert!(srv.lease.ever_had_supervisor());
    assert!(!srv.lease.fired());
    srv.lease.supervisor_disconnected();
    assert!(wait_until(|| srv.lease.fired()), "归零窗口到点应触发自退");
    assert_eq!(srv.fired(), 1);
}

#[test]
fn reconnect_within_zero_window_cancels_exit() {
    let srv = managed(Duration::from_millis(500), Duration::from_secs(60));
    srv.lease.supervisor_connected();
    assert_eq!(srv.lease.supervisors(), 1);
    srv.lease.supervisor_disconnected();
    // 窗口过半前重连：旧监督者的归零监视应作废
    std::thread::sleep(Duration::from_millis(150));
    srv.lease.supervisor_connected();
    assert_eq!(srv.lease.supervisors(), 1);
    std::thread::sleep(Duration::from_millis(700));
    assert!(!srv.lease.fired(), "窗口内重连不应自退");
    assert_eq!(srv.fired(), 0);
    // 重连者常驻在线：再等一个窗口也不自退
    std::thread::sleep(Duration::from_millis(600));
    assert!(!srv.lease.fired());
    srv.lease.supervisor_disconnected();
    assert!(
        wait_until(|| srv.lease.fired()),
        "重连者断开后应重新计时并自退"
    );
    assert_eq!(srv.fired(), 1);
}

#[test]
fn two_supervisors_must_both_disconnect() {
    let srv = managed(Duration::from_millis(200), Duration::from_secs(60));
    srv.lease.supervisor_connected();
    srv.lease.supervisor_connected();
    assert_eq!(srv.lease.supervisors(), 2);
    srv.lease.supervisor_disconnected();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(srv.lease.supervisors(), 1);
    assert!(!srv.lease.fired(), "仍有一个监督者在线时不应自退");
    srv.lease.supervisor_disconnected();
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
    srv.lease.supervisor_connected();
    assert!(srv.lease.ever_had_supervisor());
    std::thread::sleep(Duration::from_millis(600));
    assert!(!srv.lease.fired(), "已有监督者连上时首连看门狗不应自退");
    assert_eq!(srv.fired(), 0);
    srv.lease.supervisor_disconnected();
    // 首连窗口已过：之后的自退只看归零窗口（60 秒），这里保持不触发
    assert!(!srv.lease.fired());
}

#[test]
fn exit_action_runs_exactly_once() {
    let srv = managed(Duration::from_millis(100), Duration::from_millis(100));
    srv.lease.supervisor_connected();
    assert_eq!(srv.lease.supervisors(), 1);
    srv.lease.supervisor_disconnected();
    assert!(wait_until(|| srv.lease.fired()));
    // 看门狗线程 100ms 后醒来复核：已触发过则不重复执行
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(srv.fired(), 1);
    // 触发后再有监督者连上/断开也不重复
    srv.lease.supervisor_connected();
    srv.lease.supervisor_disconnected();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(srv.fired(), 1);
}

// ---------- 纯函数 ----------

#[test]
fn auto_run_verdict_table() {
    use AutoRunVerdict::*;
    // 关闭方向：各形态都放行（清掉独立形态留下的自启项）
    assert_eq!(auto_run_verdict(false, true), Proceed);
    assert_eq!(auto_run_verdict(false, false), Proceed);
    // 开启方向：托管拒绝；非托管（B3 起只剩三方 ctypes 宿主）恒拒绝
    assert_eq!(auto_run_verdict(true, true), RejectManaged);
    assert_eq!(auto_run_verdict(true, false), RejectDll);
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
    // 单行、无换行（按整行解析）
    assert!(!line.contains('\n'));
    assert!(!line.contains('\r'));
}

// ---------- 事件广播（串行） ----------

#[test]
fn event_frame_reaches_connected_client() {
    let _serial = CONSOLE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    server::event_clients_reset_for_tests();
    let (_id1, rx1) = server::subscribe_events();
    let (id2, rx2) = server::subscribe_events();
    server::notify_action("dance", "start");
    let want = serde_json::json!({"event":"action","name":"dance","phase":"start"});
    assert_eq!(recv_json(&rx1), want);
    assert_eq!(recv_json(&rx2), want);
    // 断开的订阅方（接收端被丢弃 → 通道关闭 → send 失败）在下一次广播时
    // 被清出注册表，不阻塞其余订阅方
    drop(rx1);
    server::notify_action("dance", "done");
    let done = recv_json(&rx2);
    assert_eq!(done["phase"], "done");
    server::unsubscribe_events(id2);
    server::event_clients_reset_for_tests();
}
