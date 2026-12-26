// BUG-20261226-018 回归锁：CLI 忙控在无 tokio 上下文的裸线程上必须生效
use crate::{CliState, Config, RequestLock, handle_command_sync};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
use tokio::sync::mpsc;

#[tokio::test]
async fn cli_busy_control_rejects_input_from_context_free_thread() {
    let lock = Arc::new(RequestLock::new());
    let running = Arc::new(AtomicBool::new(false));
    let state = Arc::new(CliState::new_with_lock(running, lock.clone()));
    let config = Config::default();

    // 预置忙态（等价 in-flight：事件循环层已持锁）
    lock.try_acquire("in-flight".to_string()).await.unwrap();

    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let st = state.clone();
    let cfg1 = config.clone();
    // Handle 在测试线程捕获、显式传入裸线程——与生产接线同款
    // （裸线程上 Handle::current() 会 panic，正是修复要绕开的死路）。
    let rt = tokio::runtime::Handle::current();
    // 真·裸 std::thread（CLI 线程同族）：无任何 tokio 归属，
    // Handle::try_current 恒 Err——旧忙控死面的原生复现环境。
    // （spawn_blocking 线程是 runtime 附属线程、上下文可用，不可作替身。）
    let rt1 = rt.clone();
    let jh =
        std::thread::spawn(move || handle_command_sync(&st, &cfg1, "second message", &tx, &rt1));
    // join 阻塞当前 current-thread 执行器：线程体只碰 request_lock 纯
    // Mutex 与 mpsc 发送，无 IO/定时器依赖，安全。
    let _ = jh.join();

    // 忙态下输入不得转发（旧实现直发=事件循环层静默丢弃面）。
    // 未转发 = 窗口内无消息：超时（Err）或发端关闭（Ok(None)）皆可；
    // 收到消息（Ok(Some)）即泄漏。
    let leaked = tokio::time::timeout(Duration::from_millis(200), rx.recv()).await;
    assert!(
        !matches!(leaked, Ok(Some(ref m)) if !m.is_empty()),
        "busy input must not be forwarded (leaked: {leaked:?})"
    );

    // 释放后放行
    lock.release().await;
    let (tx2, mut rx2) = mpsc::unbounded_channel::<String>();
    let st2 = state;
    let cfg2 = config;
    let rt2 = rt;
    let jh2 = std::thread::spawn(move || handle_command_sync(&st2, &cfg2, "hello", &tx2, &rt2));
    let _ = jh2.join();
    let got = tokio::time::timeout(Duration::from_millis(200), rx2.recv())
        .await
        .expect("idle input must be forwarded");
    assert_eq!(got.as_deref(), Some("hello"));
}
