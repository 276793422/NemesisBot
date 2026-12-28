//! fsutil 韧性删除行为用例（真文件系统，不 mock）。

use std::fs;

use super::{
    read_config_string, read_config_string_retry, read_text_capped, remove_dir_all_resilient,
    remove_dir_all_retry, remove_dir_all_retry_async, remove_dir_resilient,
    remove_dir_resilient_async, remove_dir_retry, remove_file_resilient,
    remove_file_resilient_async, remove_file_retry, remove_file_retry_async,
};

#[test]
fn retry_removes_nested_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let tree = tmp.path().join("tree").join("inner");
    fs::create_dir_all(&tree).unwrap();
    fs::write(tree.join("leaf.txt"), b"x").unwrap();
    remove_dir_all_retry(&tree).unwrap();
    assert!(!tree.exists());
}

#[test]
fn retry_treats_not_found_as_success() {
    let tmp = tempfile::tempdir().unwrap();
    let absent = tmp.path().join("never-existed");
    remove_dir_all_retry(&absent).unwrap();
    remove_dir_all_resilient(&absent);
    let absent_file = tmp.path().join("never-existed.txt");
    remove_file_retry(&absent_file).unwrap();
}

#[test]
fn file_retry_removes_single_file() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("stale.tmp");
    fs::write(&f, b"x").unwrap();
    remove_file_retry(&f).unwrap();
    assert!(!f.exists());
}

#[test]
fn resilient_removes_tree_and_reports_true() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("staging");
    fs::create_dir_all(dir.join("a").join("b")).unwrap();
    fs::write(dir.join("a").join("b").join("f"), b"x").unwrap();
    assert!(remove_dir_all_resilient(&dir));
}

// async 包装面（spawn_blocking 转发同步实现）——guest
// delete_dir 等异步调用点的接线用例。
#[tokio::test]
async fn async_retry_removes_nested_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let tree = tmp.path().join("tree").join("inner");
    fs::create_dir_all(&tree).unwrap();
    fs::write(tree.join("leaf.txt"), b"x").unwrap();
    remove_dir_all_retry_async(&tree).await.unwrap();
    assert!(!tree.exists());
}

#[tokio::test]
async fn async_retry_treats_not_found_as_success() {
    let tmp = tempfile::tempdir().unwrap();
    let absent = tmp.path().join("never-existed");
    remove_dir_all_retry_async(&absent).await.unwrap();
}

#[test]
fn file_resilient_removes_and_reports_true() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("stale.tmp");
    fs::write(&f, b"x").unwrap();
    assert!(remove_file_resilient(&f));
    assert!(!f.exists());
    // 缺失文件同语义：清理类调用点 NotFound 不算失败。
    assert!(remove_file_resilient(&f));
}

// async 单文件包装面（BUG-20261116-036：异步 tmp 清理臂接线用例，
// 形态对称 async 目录版）。
#[tokio::test]
async fn async_file_retry_removes_single_file() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("stale.tmp");
    fs::write(&f, b"x").unwrap();
    remove_file_retry_async(&f).await.unwrap();
    assert!(!f.exists());
    // 缺席幂等：NotFound 视为成功。
    remove_file_retry_async(&f).await.unwrap();
}

#[tokio::test]
async fn async_file_resilient_removes_and_reports_true() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("stale.tmp");
    fs::write(&f, b"x").unwrap();
    assert!(remove_file_resilient_async(&f).await);
    assert!(!f.exists());
    assert!(remove_file_resilient_async(&f).await);
}

// remove_dir_retry 的 rmdir 语义（2026-11-06 cluster_logs 空壳摘除护栏）：
// 非空即败是「判空到删除」窗口竞态的安全护栏——新条目落进来时诚实失败，
// 不能把新条目一起带走（remove_dir_all 没有这层保护）。
#[test]
fn dir_retry_removes_empty_dir_only() {
    let tmp = tempfile::tempdir().unwrap();
    // 空目录：删成功。
    let empty = tmp.path().join("empty-shell");
    fs::create_dir(&empty).unwrap();
    remove_dir_retry(&empty).unwrap();
    assert!(!empty.exists());
    // 非空目录：失败且内容原样（这是与 remove_dir_all 的本质差异）。
    let non_empty = tmp.path().join("non-empty");
    fs::create_dir_all(&non_empty).unwrap();
    fs::write(non_empty.join("live.txt"), b"x").unwrap();
    assert!(remove_dir_retry(&non_empty).is_err());
    assert!(non_empty.join("live.txt").exists(), "内容不得被带走");
    // 目录缺席：NotFound 视为成功（幂等）。
    remove_dir_retry(&empty).unwrap();
}

// remove_dir_resilient 清理类变体（BUG-20261210-028）：与目录树版对称——
// 存在的空壳删掉报 true，缺席幂等（NotFound 不算失败）；非空即败护栏
// 由 remove_dir_retry 用例钉住，此处不重复。
#[test]
fn dir_resilient_removes_empty_dir_and_reports_true() {
    let tmp = tempfile::tempdir().unwrap();
    let empty = tmp.path().join("stale-shell");
    fs::create_dir(&empty).unwrap();
    assert!(remove_dir_resilient(&empty));
    assert!(!empty.exists());
    // 缺席幂等：清理类调用点 NotFound 不算失败。
    assert!(remove_dir_resilient(&empty));
}

// async 单层目录包装面（BUG-20261210-028）：spawn_blocking 转发同步实现，
// 形态对称 async 目录树版。
#[tokio::test]
async fn async_dir_resilient_removes_empty_dir_and_reports_true() {
    let tmp = tempfile::tempdir().unwrap();
    let empty = tmp.path().join("stale-shell");
    fs::create_dir(&empty).unwrap();
    assert!(remove_dir_resilient_async(&empty).await);
    assert!(!empty.exists());
    assert!(remove_dir_resilient_async(&empty).await);
}

// 重试恢复面（BUG-20261123-018）：AV/索引器瞬时句柄的零依赖模拟——std
// OpenOptionsExt::share_mode(0) 独占打开即可让单发 remove 报 sharing
// violation（旧注「制造删失败需要 windows-sys 控 share_mode」已过时：std
// 自带 share_mode 方法，不需要外部依赖）。此前的「耗尽面不可模拟」判断
// 只覆盖了 std 默认 share_mode（含 DELETE）的常规打开形态。
#[cfg(windows)]
#[test]
fn file_retry_recovers_after_transient_share_violation() {
    use std::os::windows::fs::OpenOptionsExt;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("held.bin");
    fs::write(&f, b"x").unwrap();

    // 子线程独占持有句柄 800ms 后释放（模拟 AV 扫描窗口）；原子标记让主
    // 线程确定性地等到「句柄已生效」再动手，避免调度抖动让对照假失败。
    let opened = Arc::new(AtomicBool::new(false));
    let opened2 = opened.clone();
    let f2 = f.clone();
    let releaser = std::thread::spawn(move || {
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0) // 不共享任何访问：DeleteFileW 的 DELETE access 被拒
            .open(&f2)
            .unwrap();
        opened2.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(800));
        drop(held);
    });
    while !opened.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(5));
    }
    // 机制正向对照：句柄持有时单发删除必失败（复现 AV 瞬时句柄形态；
    // 本断言失败 = 模拟机制失效，后续重试断言不成立）。
    assert!(
        fs::remove_file(&f).is_err(),
        "share_mode(0) 独占句柄应阻断单发删除"
    );
    // 韧性版：句柄 800ms 后释放，退避重试应在该窗口内恢复删除成功。
    let t0 = Instant::now();
    remove_file_retry(&f).unwrap();
    assert!(
        t0.elapsed() >= Duration::from_millis(100),
        "应至少重试过一轮退避（80ms）而非首试成功"
    );
    assert!(!f.exists());
    releaser.join().unwrap();
} // Windows 记事本「带 BOM 的 UTF-8」保存的配置文件——
// serde_json/toml 都拒 BOM（expected value at line 1 column 1），peers.toml
// 更会走「解析失败→全新序列化覆盖写」冲掉用户手工 peers 表。read_config_string
// 剥前导 BOM；非 BOM 文件字节不变。
#[test]
fn read_config_string_strips_leading_bom() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("bom.json");
    fs::write(&f, "\u{feff}{\"a\":1}").unwrap();
    let s = read_config_string(&f).unwrap();
    assert_eq!(s, "{\"a\":1}");
    // 剥完必须可解析（serde_json 对未剥版本报错，此处顺带钉住根因）。
    let raw = fs::read_to_string(&f).unwrap();
    assert!(serde_json::from_str::<serde_json::Value>(&raw).is_err());
    assert!(serde_json::from_str::<serde_json::Value>(&s).is_ok());
}

#[test]
fn read_config_string_passthrough_without_bom() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("plain.json");
    fs::write(&f, "{\"a\":1}").unwrap();
    assert_eq!(read_config_string(&f).unwrap(), "{\"a\":1}");
}

#[test]
fn read_config_string_errors_on_missing_file() {
    let tmp = tempfile::tempdir().unwrap();
    let err = read_config_string(tmp.path().join("nope.json")).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
}

// ---- BUG-20261229-002：read_config_string_retry（热更探测读的退避重试变体） ----

#[test]
fn read_config_string_retry_matches_read_config_string_semantics() {
    let tmp = tempfile::tempdir().unwrap();
    // BOM 剥除 + 非 BOM 透传 + NotFound 即时返回（真缺席是语义结果，不重试）。
    let bom = tmp.path().join("bom.json");
    fs::write(&bom, "\u{feff}{\"a\":1}").unwrap();
    assert_eq!(read_config_string_retry(&bom).unwrap(), "{\"a\":1}");

    let plain = tmp.path().join("plain.json");
    fs::write(&plain, "{\"a\":2}").unwrap();
    assert_eq!(read_config_string_retry(&plain).unwrap(), "{\"a\":2}");

    let t0 = std::time::Instant::now();
    let err = read_config_string_retry(tmp.path().join("nope.json")).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::NotFound);
    assert!(
        t0.elapsed() < std::time::Duration::from_millis(500),
        "NotFound 必须即时返回，不得进入退避重试（否则真删除探测白等 ~4.4s）"
    );
}

// ---- BUG-20261109-036：strip_bom 字符串级原语（BOM 非 whitespace，trim 不剥） ----

#[test]
fn strip_bom_strips_leading_bom() {
    assert_eq!(super::strip_bom("\u{feff}{\"a\":1}"), "{\"a\":1}");
    assert_eq!(super::strip_bom("\u{feff}---\n"), "---\n");
}

#[test]
fn strip_bom_passthrough_without_bom() {
    assert_eq!(super::strip_bom("{\"a\":1}"), "{\"a\":1}");
    assert_eq!(super::strip_bom(""), "");
    // BOM 只在前缀剥离——中间的 U+FEFF 不是本函数关注面。
    assert_eq!(super::strip_bom("a\u{feff}b"), "a\u{feff}b");
}

// ---- BUG-20261229-007：read_text_capped（整读族上限读，截尾保头） ----

#[test]
fn read_text_capped_passthrough_under_cap() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("small.md");
    fs::write(&f, "hello 世界").unwrap();
    assert_eq!(read_text_capped(&f, 1024).unwrap(), "hello 世界");
}

#[test]
fn read_text_capped_truncates_over_cap_with_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("big.md");
    fs::write(&f, "x".repeat(5000)).unwrap();
    let s = read_text_capped(&f, 1000).unwrap();
    assert!(s.starts_with(&"x".repeat(1000)), "head must be preserved");
    assert!(
        s.contains("[content truncated: exceeded 1000 byte reader cap]"),
        "honest marker must be present"
    );
    assert!(s.len() < 5000, "result must be bounded");
}

#[test]
fn read_text_capped_char_boundary_safe() {
    // CJK 每字 3 字节：帽落进多字节字符中间时回退到字符边界，不 panic
    // 不切出半个字符。
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("cjk.md");
    fs::write(&f, "中文内容测试字符串样例数据").unwrap();
    let s = read_text_capped(&f, 7).unwrap(); // 7B = 2 字(6B) + 半字 → 回退 6
    assert!(s.starts_with("中文"));
    assert!(s.contains("[content truncated"));
}

#[test]
fn read_text_capped_strips_bom_like_read_config_string() {
    // 与 read_config_string 同源（内部复用）：BOM 剥离纪律保留——
    // frontmatter ^--- 锚定不被前导 BOM 破坏。
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("bom.md");
    let mut bytes = b"\xEF\xBB\xBF".to_vec();
    bytes.extend_from_slice(b"frontmatter anchor");
    fs::write(&f, &bytes).unwrap();
    let s = read_text_capped(&f, 1024).unwrap();
    assert!(!s.starts_with('\u{feff}'));
    assert!(s.starts_with("frontmatter"));
}

#[test]
fn read_text_capped_errors_on_missing_file() {
    let tmp = tempfile::tempdir().unwrap();
    assert!(read_text_capped(tmp.path().join("nope.md"), 1024).is_err());
}
