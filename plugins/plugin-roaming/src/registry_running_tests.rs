//! BUG-20261212-103 回归：[`RegistryLoopHandle::running()`] 语义——停止旗标
//! 与 join 存活双查。此前只看旗标：build 失败诚实早退（fail-closed）或循环
//! panic 的死循环恒报 running；registry_start 回执与 roaming_status 状态面
//! 均按 running() 渲染，假阳性误导宿主与前端。

use crate::registry_client::RegistryLoopHandle;

/// 模拟 build 失败诚实早退：任务结束而停止旗标未置——running 必须报 false。
#[tokio::test]
async fn running_false_when_task_exited_without_stop_flag() {
    let (stop_tx, _rx) = tokio::sync::watch::channel(false);
    let join = tokio::spawn(async {});
    let handle = RegistryLoopHandle::from_parts(stop_tx, join, Default::default());
    let mut spins = 0;
    while handle.running() {
        tokio::task::yield_now().await;
        spins += 1;
        assert!(spins < 500, "任务结束后 running() 仍恒真（旗标单查回归）");
    }
    assert!(!handle.running());
}

/// 健康循环：任务存活旗标未置 = running 真；shutdown 后 = false。
#[tokio::test]
async fn running_true_while_alive_then_false_after_shutdown() {
    let (stop_tx, rx) = tokio::sync::watch::channel(false);
    let join = tokio::spawn(async move {
        let mut rx = rx;
        while !*rx.borrow_and_update() {
            if rx.changed().await.is_err() {
                break;
            }
        }
    });
    let mut handle = RegistryLoopHandle::from_parts(stop_tx, join, Default::default());
    assert!(handle.running(), "健康循环 running() 假阴性");
    handle.shutdown().await;
    assert!(!handle.running());
}
