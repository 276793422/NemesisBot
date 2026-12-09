//! `blocking::run_off_worker` 行为回归（BUG-20261207-001）。

use super::run_off_worker;

#[test]
fn no_runtime_runs_inline_and_returns_value() {
    // 无 runtime 上下文：内联直跑，不 panic，值透传。
    let v = run_off_worker(|| 41 + 1);
    assert_eq!(v, 42);
}

#[test]
fn current_thread_runtime_runs_inline_without_panic() {
    // current_thread runtime 下 block_in_place 会 panic——守卫必须走内联。
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("build current_thread runtime");
    let v = rt.block_on(async { run_off_worker(|| "inline") });
    assert_eq!(v, "inline");
}

#[test]
fn multi_thread_runtime_offloads_and_returns_value() {
    // 多线程 runtime：走 block_in_place 分支，执行且值透传。
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .build()
        .expect("build multi_thread runtime");
    let v = rt.block_on(async { run_off_worker(|| "offloaded") });
    assert_eq!(v, "offloaded");
}
