//! BUG-20261220-019 回归：relay/registry/endpoint 的 start、stop/shutdown
//! 全部槽变动入口必须串行于 [`TRANSPORT_OP_LOCK`]——BUG-20261212-102 只
//! 覆盖 registry/endpoint start/stop 与 identity_set，shutdown/stop/
//! relay-start 不持锁：shutdown 并发 start 时 cover 段（`if let Some(s)`）
//! 落空，新 handle 静默丢弃且无 Drop 守卫 = 孤儿循环永不停机；stop 并发
//! start 时观察到未落槽的 None 误报 running:false。锁是唯一护栏——持锁
//! 期间三臂不得推进。

use crate::TRANSPORT_OP_LOCK;

fn lock_guard() -> parking_lot::MutexGuard<'static, ()> {
    TRANSPORT_OP_LOCK.lock()
}

/// 单测试串行执行（共享静态锁，不做跨测试并发）：持锁期间三臂全部被
/// 阻塞；放锁后三臂全部在预算内完成（STATE=None 诚实早退路径）。
#[test]
fn start_stop_shutdown_serialize_on_transport_op_lock() {
    let guard = lock_guard();

    let (tx_stop, rx_stop) = std::sync::mpsc::channel::<&'static str>();
    let (tx_down, rx_down) = std::sync::mpsc::channel::<&'static str>();
    let (tx_start, rx_start) = std::sync::mpsc::channel::<&'static str>();
    let h_stop = std::thread::spawn(move || {
        unsafe { crate::roaming_stop_impl() };
        tx_stop.send("stop").unwrap();
    });
    let h_shutdown = std::thread::spawn(move || {
        crate::roaming_shutdown_impl();
        tx_down.send("shutdown").unwrap();
    });
    let h_start = std::thread::spawn(move || {
        unsafe { crate::roaming_start_impl() };
        tx_start.send("start").unwrap();
    });

    // 持锁 300ms：三臂完成消息一个都不许来（来了 = 绕过了锁）。
    for (name, rx) in [
        ("stop", &rx_stop),
        ("shutdown", &rx_down),
        ("start", &rx_start),
    ] {
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(300))
                .is_err(),
            "{name} 臂在 TRANSPORT_OP_LOCK 被持有时完成——串行锁未覆盖该入口",
        );
    }

    drop(guard);
    // 放锁后三臂都必须在预算内完成（未完成 = 死锁回归）。
    for (name, rx) in [
        ("stop", &rx_stop),
        ("shutdown", &rx_down),
        ("start", &rx_start),
    ] {
        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok(),
            "{name} 臂放锁后未在预算内完成（死锁回归）",
        );
    }
    h_stop.join().expect("stop thread panic");
    h_shutdown.join().expect("shutdown thread panic");
    h_start.join().expect("start thread panic");
}
