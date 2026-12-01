//! regex_cache 机制行为钉。
//!
//! 全局缓存是进程级共享状态（cargo test 并行线程都会触它），涉及
//! 「缓存里有什么 / 多少条」的断言用 TEST_LOCK 串行，防并发测试互相
//! 污染计数（如另一线程的 cap 清空把 ptr_eq 的第二次命中变成重编译）。

use super::{CACHE_CAP, cache_len, compiled};
use parking_lot::Mutex;
use std::sync::{Arc, LazyLock};

static TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[test]
fn compiled_returns_same_instance_for_same_pattern() {
    let _serial = TEST_LOCK.lock();
    let a = compiled("^abc_cache_probe$").expect("合法 pattern 必须编译成功");
    let b = compiled("^abc_cache_probe$").expect("合法 pattern 必须编译成功");
    assert!(
        Arc::ptr_eq(&a, &b),
        "同 pattern 两次取回必须是同一编译实例（缓存真实生效）"
    );
    let c = compiled("^def_cache_probe$").expect("合法 pattern 必须编译成功");
    assert!(!Arc::ptr_eq(&a, &c), "不同 pattern 各自独立条目");
}

#[test]
fn invalid_pattern_not_cached() {
    let _serial = TEST_LOCK.lock();
    // 非法正则：返回 None 且不进缓存（两次调用后条目数不因它增长）。
    let before = cache_len();
    assert!(compiled("^([").is_none());
    assert!(compiled("^([").is_none());
    assert_eq!(cache_len(), before, "非法 pattern 不得进缓存");
}

#[test]
fn cache_cap_clears_instead_of_growing_unbounded() {
    let _serial = TEST_LOCK.lock();
    for i in 0..(CACHE_CAP + 16) {
        let p = format!("^cap_probe_{i}$");
        let re = compiled(&p).expect("探针 pattern 必须编译成功");
        assert!(re.is_match(&format!("cap_probe_{i}")));
    }
    assert!(
        cache_len() <= CACHE_CAP,
        "cap 清空兜底必须生效，实际规模 {}",
        cache_len()
    );
}
