//! FFI 边界 panic 屏障（BUG-20261211-005）——插件侧 `extern "C"` 导出的本地
//! 副本（standalone workspace，不能依赖宿主 `nemesis_plugin::ffi_barrier`；
//! 与 `HostServices` 结构体同为「C header 模式」同步：核心两函数逐字节对齐
//! 宿主真相源，drift 测试钉死；留痕通道按插件各自主日志面）。
//!
//! panic unwind 穿 `extern "C"` 边界 = 宿主进程 abort（Rust 1.81+ 确定性
//! abort）。屏障把 unwind 就地转成「`None` + 留痕」，导出壳按本 ABI 契约
//! 返回兜底码。诚实边界：接不住 `panic = "abort"` profile、栈溢出与访问违例。

use std::any::Any;
use std::io::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// panic payload → 可读摘要（`&str` / `String` 两型之外记 opaque）。
///
/// 形参按值收 `Box`：若写成 `&(dyn Any + Send)`，调用点 `&payload` 会被
/// unsize 强转优先于 deref 强转——**Box 本身成了 Any**，downcast 恒 None、
/// 日志恒 opaque。
fn panic_detail(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "<opaque panic payload>".to_string()
    }
}

/// 留痕：宿主日志回调尽力而为——日志侧自身 panic 不能把兜底路径变成二次
/// panic（那会重新穿 FFI 边界），此时退回 stderr 直写（写失败亦忽略）。
///
/// HOST 未挂载时 vtable 日志静默丢弃（`init` 前窗口）——分路直写 stderr，
/// 保证兜底路径任何窗口都可观测。
fn report(site: &str, payload: Box<dyn Any + Send>) {
    if crate::HOST.get().is_some() {
        report_via(site, payload, |line| {
            crate::plugin_log(crate::ROAMING_LOG_ERROR, "ffi_barrier", line);
        });
    } else {
        report_via(site, payload, |line| {
            eprintln!("[plugin-roaming ffi_barrier] {line}")
        });
    }
}

/// [`report`] 的可注入形态（`sink` = 留痕通道）。
fn report_via(site: &str, payload: Box<dyn Any + Send>, sink: impl Fn(&str)) {
    let detail = panic_detail(payload);
    let logged = catch_unwind(AssertUnwindSafe(|| {
        sink(&format!("C ABI 屏障拦下 panic[{site}]: {detail}"));
    }))
    .is_ok();
    if !logged {
        let _ = writeln!(
            std::io::stderr(),
            "[plugin-roaming ffi_barrier] panic 被拦下（日志侧亦 panic）[{site}]: {detail}"
        );
    }
}

/// 拦下 `f` 内的 panic：正常返回的值原样放行（`Some`）；panic → `None` 并
/// 留痕（payload 不丢——吞的是 unwind 不是可观测性）。
///
/// 调用方形态：`barrier("<位点>", || { 导出体 }).unwrap_or(<该 ABI 的兜底码>)`；
/// void 导出忽略返回值。指针参数的 null 检查留在屏障外（纯参数校验不是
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
