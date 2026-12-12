//! FFI 边界 panic 屏障（BUG-20261211-005）——宿主侧 `extern "C"` 回调与导出的
//! 单一真相源。
//!
//! Rust panic unwinding 穿 `extern "C"` / `extern "system"` 边界 = 宿主进程
//! abort（Rust 1.81+ 确定性 abort，更早是 UB）。插件经 vtable 反调宿主回调时，
//! 回调体内的 panic 沿栈 unwind 穿过插件帧、再穿插件导出边界 → 整个进程被
//! abort——一次回调 panic 的代价是 gateway 全亡。屏障把 unwind 就地转成
//! 「`None` + tracing error」，调用方按各 ABI 既有错误码契约诚实处置。
//!
//! 对齐 workspace 既有 FFI 纪律（nemesis-plugins-wasm callbacks.rs「每个 shim
//! catch_unwind」）。插件侧导出（standalone workspace，不能依赖本 crate）各持
//! 同形本地副本——与 `HostServices` 结构体「C header 模式」同步方式一致。
//!
//! 诚实边界：接不住 `panic = "abort"` profile、栈溢出与访问违例（这三者不走
//! unwind，直接终止进程）。

use std::any::Any;
use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// panic payload → 可读摘要（`&str` / `String` 两型之外记 opaque）。
///
/// 形参按值收 `Box`：若写成 `&(dyn Any + Send)`，调用点 `&payload` 会被
/// unsize 强转优先于 deref 强转——**Box 本身成了 Any**，downcast 恒 None、
/// 日志恒 opaque（rustc 1.95 实证，回归锁见 tests）。
fn panic_detail(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<opaque panic payload>".to_string()
    }
}

/// 落日志。日志侧同样按尽力而为处理：屏障的契约是「绝不外泄 unwind」，
/// subscriber 自身 panic（如内部锁毒化后的 unwrap）不能把兜底路径变成
/// 二次 panic——此时退回 stderr 直写（写失败亦忽略）。
fn report(site: &str, payload: Box<dyn Any + Send>) {
    let detail = panic_detail(payload);
    let logged = catch_unwind(AssertUnwindSafe(|| {
        tracing::error!(
            target: "nemesis_plugin::ffi_barrier",
            site,
            detail,
            "C ABI 屏障拦下 panic"
        );
    }))
    .is_ok();
    if !logged {
        let _ = writeln!(
            std::io::stderr(),
            "[ffi_barrier] panic 被拦下（日志侧亦 panic）[{site}]: {detail}"
        );
    }
}

/// 拦下 `f` 内的 panic：正常返回的值原样放行（`Some`）；panic → `None` 并落
/// tracing error（payload 不丢——吞的是 unwind 不是可观测性）。
///
/// 调用方形态：`barrier("<位点>", || { 回调体 }).unwrap_or(<该 ABI 的兜底码>)`；
/// void 回调忽略返回值。指针参数的 null 检查留在屏障外（纯参数校验不是
/// panic 面，放外面让「参数错误码」与「panic 码」两种失败语义各自诚实）。
pub fn barrier<T>(site: &str, f: impl FnOnce() -> T) -> Option<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => Some(v),
        Err(payload) => {
            report(site, payload);
            None
        }
    }
}

#[cfg(test)]
mod tests;
