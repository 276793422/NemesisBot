//! 同步阻塞段的守卫 offload 单一真相源（BUG-20261207-001）。
//!
//! sync RPC / WSAPI handler 不能 `await`，但内部可能走到含 `thread::sleep`
//! 指数退避的同步重试助手（fsutil 韧性删除族）或 git2 等同步阻塞库——
//! 直跑会阻塞 tokio executor worker（BUG-20261118-172 家族）。
//! 修法 = 守卫 `block_in_place` 桥：多线程 runtime 内把当前 worker 让渡
//! 给 runtime 补偿调度；BUG-20261119-174 已证 `thread::scope+spawn+join`
//! 无效（worker 卡 join），`block_in_place` 是唯一正确形态。
//!
//! 无 runtime（专用锁线程 / 启动 block_on 线程）或 current_thread runtime
//! （`block_in_place` 会 panic）时内联直跑，语义不变。
//!
//! 先例（本 helper 收编前的手抄副本，保持不动）：
//! nemesis-agent turn_wal.rs / nemesis-plugins-wasm install.rs /
//! nemesisbot board_archive_ingest.rs / nemesisbot gateway cluster_init.rs。

/// 在多线程 tokio runtime 内经 `block_in_place` 执行 `f`（让渡当前 worker），
/// 其余上下文（无 runtime / current_thread / 专用线程）内联直跑。
pub fn run_off_worker<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(f)
        }
        _ => f(),
    }
}

#[cfg(test)]
mod tests;
