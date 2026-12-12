use super::*;
use std::panic::AssertUnwindSafe;

/// 兜底码（与 HostServices 回调的 HOST_E_PANIC 同值——测试壳只验证
/// 「屏障 → 兜底码」的映射形态，不是任何生产 ABI 的契约值）。
const E_PANIC: i32 = -9;

/// 真 FFI 壳：与生产回调同形（`extern "C"` + 屏障 + 兜底码）。
/// 屏障缺失时 panic 穿 `extern "C"` 边界 = 测试进程 abort——本测试的红态
/// 不是断言失败而是进程级终止，这就是回归锁要钉的行为。
extern "C" fn int_shell(boom: bool) -> i32 {
    barrier("test int shell", || {
        if boom {
            panic!("forced boom");
        }
        7
    })
    .unwrap_or(E_PANIC)
}

/// void 回调壳：panic 吞掉后正常返回，不穿 FFI 边界。
extern "C" fn void_shell(boom: bool) {
    barrier("test void shell", || {
        if boom {
            panic!("forced void boom");
        }
    });
}

/// 指针返回壳：panic → NULL（宿主侧按「返回空指针」诚实处置）。
extern "C" fn ptr_shell(boom: bool) -> *const u8 {
    barrier("test ptr shell", || {
        if boom {
            panic!("forced ptr boom");
        }
        b"ok".as_ptr()
    })
    .unwrap_or(std::ptr::null())
}

#[test]
fn ok_value_passes_through() {
    assert_eq!(barrier("passthrough", || 7i32), Some(7));
    let owned = barrier("owned", || String::from("payload")).expect("Ok 值放行");
    assert_eq!(owned, "payload");
}

#[test]
fn panic_maps_to_none() {
    // 外层再包一层 catch_unwind：屏障若把 unwind 漏出去，本断言处会以
    // 「boom 向上冒」失败而非返回 None——两种红态都能定性到屏障本身。
    let got = std::panic::catch_unwind(|| barrier("boom", || -> i32 { panic!("leak probe") }))
        .expect("barrier must not leak the unwind");
    assert_eq!(got, None);
}

#[test]
fn opaque_panic_payload_is_reported_without_unwrap() {
    // 非 &str/String payload（此处 i32）：摘要走 opaque 臂，不 downcast unwrap。
    let got = std::panic::catch_unwind(|| {
        barrier("opaque", || -> () {
            std::panic::panic_any(42_i32);
        })
    })
    .expect("opaque payload panic must be caught");
    assert_eq!(got, None);
}

#[test]
fn extern_c_int_shell_returns_fallback_code_on_panic() {
    let f: extern "C" fn(bool) -> i32 = int_shell;
    assert_eq!(f(false), 7);
    assert_eq!(f(true), E_PANIC);
}

#[test]
fn extern_c_void_shell_swallows_panic() {
    let f: extern "C" fn(bool) = void_shell;
    f(false);
    f(true);
}

#[test]
fn extern_c_ptr_shell_returns_null_on_panic() {
    let f: extern "C" fn(bool) -> *const u8 = ptr_shell;
    assert!(!f(false).is_null());
    assert!(f(true).is_null());
}

/// event 落盘即 panic 的 subscriber（模拟内部状态坏死的日志层）。
struct PanickingSubscriber;

impl tracing::Subscriber for PanickingSubscriber {
    fn enabled(&self, _meta: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, _event: &tracing::Event<'_>) {
        panic!("subscriber exploded");
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

/// 屏障契约是「绝不外泄 unwind」：日志侧自身 panic 时兜底路径不得变成
/// 二次 panic（那会重新穿 FFI 边界 → 进程 abort，屏障等于没装）。
#[test]
fn barrier_holds_even_when_logging_panics() {
    // with_default 是线程级作用域 subscriber，不碰全局状态，测试并行安全。
    let got = tracing::subscriber::with_default(PanickingSubscriber, || {
        barrier("logging-panics", || -> i32 { panic!("original boom") })
    });
    assert_eq!(got, None);
}

// ---- payload 摘要：原文必须进日志 ----
// 形参若写成 `&(dyn Any + Send)`，调用点 `&payload` 会把 Box 本身强转成 Any
// （unsize 优先于 deref），downcast 恒 None → 日志恒 opaque、panic 原文丢失。
// 下方两锁分别钉「摘要函数」与「端到端日志行」。

#[test]
fn panic_detail_extracts_str_and_string_payloads() {
    let p = std::panic::catch_unwind(|| panic!("str boom {}", 7)).unwrap_err();
    assert_eq!(panic_detail(p), "str boom 7");

    let owned = String::from("owned boom");
    let p = std::panic::catch_unwind(AssertUnwindSafe(move || panic!("{}", owned))).unwrap_err();
    assert_eq!(panic_detail(p), "owned boom");

    let p = std::panic::catch_unwind(|| std::panic::panic_any(7_i32)).unwrap_err();
    assert_eq!(panic_detail(p), "<opaque panic payload>");
}

/// 把事件的全部字段收成 `field=Debug 值` 文本（最小 recording subscriber）。
#[derive(Clone, Default)]
struct RecordingSubscriber(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

struct Gather(Vec<String>);

impl tracing::field::Visit for Gather {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push(format!("{field}={value:?}"));
    }
}

impl tracing::Subscriber for RecordingSubscriber {
    fn enabled(&self, _meta: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut gather = Gather(Vec::new());
        event.record(&mut gather);
        if let Ok(mut lines) = self.0.lock() {
            lines.push(gather.0.join(" "));
        }
    }
    fn enter(&self, _span: &tracing::span::Id) {}
    fn exit(&self, _span: &tracing::span::Id) {}
}

impl RecordingSubscriber {
    fn take(self) -> String {
        self.0
            .lock()
            .map(|lines| lines.join("\n"))
            .unwrap_or_default()
    }
}

#[test]
fn barrier_logs_site_and_panic_detail() {
    let rec = RecordingSubscriber::default();
    let got = tracing::subscriber::with_default(rec.clone(), || {
        barrier("detail-probe", || -> () { panic!("detail boom {}", 42) })
    });
    assert_eq!(got, None);

    let logged = rec.take();
    assert!(logged.contains("site=\"detail-probe\""), "{logged}");
    assert!(
        logged.contains("detail=\"detail boom 42\""),
        "panic 原文必须进日志行: {logged}"
    );
}
