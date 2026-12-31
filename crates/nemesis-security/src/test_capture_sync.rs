//! (BUG-20261115-027) 全库日志捕获测试互斥闸。
//!
//! tracing callsite interest 缓存是进程级单值：任一捕获测试的
//! guard drop 触发全 callsite 重建，此刻该线程栈已无 subscriber，
//! 重建可把二进制内全部 callsite（含他测正在 emit 的那条）打成
//! NEVER，与对方「set_default→emit」窗口重叠即假红（buf 全空，
//! 断言全过——nemesis-state workspace_state CI coverage 实证同族）。
//! signature 与 clamav::updater 的捕获测试同属本测试二进制，必须
//! 共用本闸串行；guard 须锁内 drop。同步测试用 `blocking_lock()`
//! （#[test] 无 runtime 上下文，合法）；异步捕获测试用
//! `lock().await`（tokio Mutex guard 跨 await 不触发
//! await_holding_lock——std/parking_lot 会开火）。

// (BUG-20261126-083) 自 security/lib.rs 内联 mod 迁出（声明式，模块路径
// `crate::test_capture_sync::SERIAL` 不变，消费方零改动）。
pub(crate) static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// (BUG-20270101-006) 常驻保活 dispatcher：把 callsite interest 的评估永久
/// 钉在「多 dispatcher」分支，杜绝 `Interest::never` 黏滞。
///
/// 互斥闸只封住了捕获测试之间经全表重建互相打 NEVER。未持闸的普通测试
/// 线程（无 subscriber）**首次命中**某 callsite 同样会把它定格：tracing-core
/// 0.1.36 `DefaultCallsite::register` 首评走 `DISPATCHERS.rebuilder()`——
/// 存活 dispatcher ≤1 个即 `Rebuilder::JustOne` = `dispatcher::get_default`
/// （**调用线程**自己的 dispatch；别处捕获 guard 在场时，无 subscriber 线程
/// 拿到的是 `NONE` → `Interest::never`），此后 `register()` 只回读缓存。
/// 全局默认 subscriber 帮不上：`JustOne` 分支下线程无 scoped dispatch
/// 即 `NONE`，且全局默认从不进 dispatcher 表。
///
/// 捕获测试开头的 `rebuild_interest_cache()` 只救得回「当时已注册」的
/// callsite；窗口内才被邻居首注册的那条照样被宏层短路。CI 实证
/// （2026-12-31T18:26:26Z，ci #53013373675）：不持闸、不捕获的
/// `clamav::cov_tests::auto_update_starts_and_stops` 的停止臂，落在
/// `updater::tests::auto_update_loop_reports_failure_and_stops` 的失败臂
/// （26.962）与停止臂（26.969）之间，首注册了「Auto-update stopped」
/// callsite → 捕获测试自己的停止臂被吞 →「stop() 后必须记录停止臂」假红
/// （同一测试第三种签名，前两种见 9e24b2b81 时序闪红与
/// BUG-20261115-027 失败臂）。
///
/// 修法：进程内常驻两个（≥2 个才离开 `JustOne`）永不 drop 的保活
/// `Dispatch`，此后首评与全表重建一律对存活 dispatcher 逐个
/// `register_callsite` 再 `Interest::and` 归并（同值取同值、异值
/// `sometimes`）。保活端走 trait 默认 `sometimes`，于是：
/// - 任何 callsite 都不可能再被缓存成 NEVER——无捕获在场即 `sometimes`，
///   事件照常按各线程 dispatch 投递（无 subscriber 线程照旧丢弃）；
/// - 等级封顶的邻居不再毒化他测：`never.and(always) == sometimes`。
///
/// 保活端不做任何线程的默认 dispatch，收不到事件（下列方法 trait 无默认
/// 实现，仅为补齐）；thread-local 捕获语义零变化。
struct KeepAlive;

impl tracing::Subscriber for KeepAlive {
    fn enabled(&self, _meta: &tracing::Metadata<'_>) -> bool {
        false
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::Id {
        tracing::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::Id, _follows: &tracing::Id) {}
    fn event(&self, _event: &tracing::Event<'_>) {}
    fn enter(&self, _span: &tracing::Id) {}
    fn exit(&self, _span: &tracing::Id) {}
}

/// 幂等：进程内只装一次。须在持闸、`set_default` 之前调用——保活先入表，
/// 随后本线程捕获 dispatcher 的登记与全表重建才都走多 dispatcher 分支。
pub(crate) fn ensure_interest_keepalive() {
    static KEEPALIVE: std::sync::OnceLock<(tracing::Dispatch, tracing::Dispatch)> =
        std::sync::OnceLock::new();
    KEEPALIVE.get_or_init(|| {
        (
            tracing::Dispatch::new(KeepAlive),
            tracing::Dispatch::new(KeepAlive),
        )
    });
}
