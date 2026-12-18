//! Tests for tool-result spill.

use super::*;
use crate::prune::SUBAGENT_HINT_SUFFIX;

fn temp_root(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "nemesis_spill_test_{}_{}_{}",
        tag,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

/// Path traversal: a hostile session_key / call_id containing `../` must not
/// escape the spill root — it sanitizes to inert segments.
#[test]
fn test_spill_rejects_path_traversal() {
    let root = temp_root("traversal");
    let out = spill_tool_result(
        &"x".repeat(SPILL_THRESHOLD_CHARS),
        "exec",
        &root,
        "../../../etc",
        "20260821_000000",
        "call_..\\..\\evil",
        false,
    );
    match out {
        SpillOutcome::Spilled(text) => {
            assert!(text.contains(&root.display().to_string()));
            // The written file must live UNDER the root (no `..` anywhere in
            // the resolved path relative to root).
            assert!(!text.contains(".."));
            // Verify on disk: find any file under root — it must resolve
            // inside root.
            let mut found = false;
            for entry in walk(&root) {
                assert!(entry.starts_with(&root), "escaped root: {entry:?}");
                found = true;
            }
            assert!(found, "spill file exists under root");
        }
        _ => panic!("expected spill"),
    }
    let _ = std::fs::remove_dir_all(&root);
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

/// Round-trip: the spilled file contains the FULL original text; the model
/// can read it back (offset/limit is read_file's concern — here we verify
/// the file is complete and the locator path is accurate).
#[test]
fn test_spill_roundtrip_readback() {
    let root = temp_root("roundtrip");
    // Distinctive head and tail so truncation would be detectable.
    let mut body = String::from("HEAD_MARKER_START\n");
    for i in 0..70_000 {
        body.push_str(&format!("line {:06}\n", i));
    }
    body.push_str("TAIL_MARKER_END\n");
    let out = spill_tool_result(
        &body,
        "exec",
        &root,
        "sess",
        "20260821_010101",
        "call_1",
        false,
    );
    let text = match out {
        SpillOutcome::Spilled(t) => t,
        _ => panic!("expected spill"),
    };
    // Locator present with retrieval guidance.
    assert!(text.contains("read_file"));
    assert!(text.contains("grep"));
    // Extract the path from the locator line and read the file back.
    let path_line = text
        .lines()
        .find(|l| l.contains("已完整保存到"))
        .expect("locator line");
    let start = path_line.find("：").map(|i| i + "：".len()).unwrap_or(0);
    let end = path_line[start..]
        .find("。")
        .map(|i| start + i)
        .unwrap_or(path_line.len());
    let path_str = &path_line[start..end];
    let spilled = std::fs::read_to_string(path_str).expect("spill file readable");
    assert!(spilled.starts_with("HEAD_MARKER_START"));
    assert!(spilled.ends_with("TAIL_MARKER_END\n"));
    assert_eq!(spilled.len(), body.len(), "full text preserved");
    let _ = std::fs::remove_dir_all(&root);
}

/// Below-threshold results do not spill.
#[test]
fn test_spill_below_threshold_passthrough() {
    let root = temp_root("below");
    let out = spill_tool_result(
        &"x".repeat(SPILL_THRESHOLD_CHARS - 1),
        "exec",
        &root,
        "s",
        "t",
        "c",
        false,
    );
    assert!(matches!(out, SpillOutcome::BelowThreshold));
    let _ = std::fs::remove_dir_all(&root);
}

/// Spill failure is non-destructive: an unwritable root returns SpillFailed
/// (caller keeps the original result).
#[test]
fn test_spill_failure_is_best_effort() {
    // A FILE where a directory is needed → create_dir_all fails.
    let root = temp_root("blocked");
    std::fs::create_dir_all(&root).unwrap();
    let file_blocker = root.join("sess");
    std::fs::write(&file_blocker, b"blocker").unwrap();
    let out = spill_tool_result(
        &"x".repeat(SPILL_THRESHOLD_CHARS + 10),
        "exec",
        &root,
        "sess",
        "t",
        "c",
        false,
    );
    assert!(matches!(out, SpillOutcome::SpillFailed));
    let _ = std::fs::remove_dir_all(&root);
}

/// Segment sanitization unit checks.
#[test]
fn test_sanitize_segment() {
    assert_eq!(sanitize_segment("normal-key_1.2"), "normal-key_1.2");
    assert_eq!(sanitize_segment("../etc"), "___etc");
    // `..` collapses to `__` — inert as a path segment (no traversal).
    assert_eq!(sanitize_segment(".."), "__");
    assert_eq!(sanitize_segment("."), "_");
    assert_eq!(sanitize_segment(""), "_");
    assert_eq!(sanitize_segment("a/b\\c:d"), "a_b_c_d");
    // 超限段契约（与 sanitize_path_segment 单一真相源同步）：头 60 + `__` +
    // FNV-1a64 hex16 = 78 字符；两个不同超限输入不得截断碰撞。
    let long = "a".repeat(500);
    let capped = sanitize_segment(&long);
    assert_eq!(capped.chars().count(), 78, "60 头 + 2 分隔 + 16 hex");
    assert!(capped.starts_with(&"a".repeat(60)));
    assert!(capped.contains("__"));
    let other = sanitize_segment(&format!("{}b", "a".repeat(500)));
    assert_ne!(capped, other);
}

// ---------------------------------------------------------------------------
// retention cleanup (startup scan + daily task call this)
// ---------------------------------------------------------------------------

/// Create a spill file and set its mtime to `age_secs` ago (std-only:
/// `File::set_modified`, no new dev-dependency).
fn make_spill_file(root: &Path, session: &str, name: &str, age_secs: u64, content: &str) {
    use std::io::Write;
    let dir = root.join(session);
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(name);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    f.write_all(content.as_bytes()).unwrap();
    drop(f);
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(age_secs);
    let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    f.set_modified(past).unwrap();
}

#[test]
fn test_cleanup_expired_deletes_old_and_keeps_fresh() {
    let root = temp_root("retention");
    make_spill_file(&root, "s1", "old.txt", 10 * 24 * 3600, "old"); // 10 days
    make_spill_file(&root, "s1", "fresh.txt", 24 * 3600, "fresh"); // 1 day
    make_spill_file(&root, "s2", "also_old.txt", 30 * 24 * 3600, "old2"); // 30 days

    let deleted = cleanup_expired(&root, 7);
    assert_eq!(deleted, 2, "two expired files deleted");
    assert!(!root.join("s1").join("old.txt").exists());
    assert!(
        root.join("s1").join("fresh.txt").exists(),
        "fresh file kept"
    );
    assert!(!root.join("s2").exists(), "s2 became empty -> dir removed");
    assert!(root.join("s1").exists(), "s1 still has a file -> dir kept");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_cleanup_zero_days_disables() {
    let root = temp_root("retention0");
    make_spill_file(&root, "s1", "old.txt", 365 * 24 * 3600, "ancient");
    assert_eq!(
        cleanup_expired(&root, 0),
        0,
        "0 = disabled, nothing touched"
    );
    assert!(root.join("s1").join("old.txt").exists());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_cleanup_missing_root_is_noop() {
    let root = temp_root("retention_absent");
    assert_eq!(cleanup_expired(&root, 7), 0);
}

#[test]
fn test_cleanup_removes_root_when_fully_empty() {
    let root = temp_root("retention_all_old");
    make_spill_file(&root, "s1", "a.txt", 10 * 24 * 3600, "x");
    make_spill_file(&root, "s2", "b.txt", 10 * 24 * 3600, "y");
    assert_eq!(cleanup_expired(&root, 7), 2);
    assert!(
        !root.join("s1").exists() && !root.join("s2").exists(),
        "empty session dirs removed"
    );
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// Additional branch coverage
// ---------------------------------------------------------------------------

/// `File::create` failure: a DIRECTORY pre-created exactly where the spill
/// FILE would land makes create_dir_all succeed but File::create fail →
/// SpillFailed (best-effort: caller keeps the original result).
#[test]
fn test_spill_file_create_blocked_by_directory_at_path() {
    let root = temp_root("blocked_create");
    // Spill file would be root/sess/<stamp>_<call>.txt — make that path a dir.
    std::fs::create_dir_all(root.join("sess").join("20260821_000000_call.txt")).unwrap();
    let out = spill_tool_result(
        &"x".repeat(SPILL_THRESHOLD_CHARS + 10),
        "exec",
        &root,
        "sess",
        "20260821_000000",
        "call",
        false,
    );
    assert!(matches!(out, SpillOutcome::SpillFailed));
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// (devtool-upgrade): sub-agent hint in the spill locator.
// 验收：有/无 spawn 两种文案断言。
// ---------------------------------------------------------------------------

/// Hinted locator (spawn registered): guidance sentence appended inside the
/// locator brackets; the file itself and preview are unaffected.
#[test]
fn test_spill_locator_with_subagent_hint() {
    let root = temp_root("hint_on");
    let out = spill_tool_result(
        &"x".repeat(SPILL_THRESHOLD_CHARS),
        "exec",
        &root,
        "sess",
        "20260821_000000",
        "call",
        true,
    );
    match out {
        SpillOutcome::Spilled(text) => {
            assert!(text.contains(SUBAGENT_HINT_SUFFIX), "locator 缺 spawn 提示");
            assert!(text.contains("spawn 工具"));
            // Hint sits inside the locator brackets (before its closing `]。`).
            let loc_start = text.find("[输出过大").expect("locator opening");
            let loc_end = text[loc_start..].find("。]").expect("locator closing") + loc_start;
            assert!(
                text[loc_start..loc_end].contains("子代理"),
                "hint 必须在 locator 括号内"
            );
            // Tool attribution line still intact after the brackets.
            assert!(text.contains("（工具：exec）"));
        }
        _ => panic!("expected spill"),
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Unhinted locator (no spawn tool): byte-stable with the pre form — no
/// sub-agent wording.
#[test]
fn test_spill_locator_without_hint_no_subagent_wording() {
    let root = temp_root("hint_off");
    let out = spill_tool_result(
        &"x".repeat(SPILL_THRESHOLD_CHARS),
        "exec",
        &root,
        "sess",
        "20260821_000000",
        "call",
        false,
    );
    match out {
        SpillOutcome::Spilled(text) => {
            assert!(
                !text.contains("子代理"),
                "无 spawn 时 locator 不得出现子代理提示"
            );
            assert!(text.contains("read_file") && text.contains("grep"));
        }
        _ => panic!("expected spill"),
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// Unexpected NESTED dir inside a session dir: `dir_empty = false` (line 141)
/// and the nested dir is left alone; flat expired files still swept.
#[test]
fn test_cleanup_nested_dir_left_alone() {
    let root = temp_root("retention_nested");
    std::fs::create_dir_all(root.join("s1").join("nested")).unwrap();
    make_spill_file(&root, "s1", "old.txt", 10 * 24 * 3600, "x");
    let deleted = cleanup_expired(&root, 7);
    assert_eq!(deleted, 1, "only the flat expired file deleted");
    assert!(
        root.join("s1").join("nested").exists(),
        "nested dir left alone"
    );
    assert!(root.join("s1").exists(), "dir not empty -> kept");
    let _ = std::fs::remove_dir_all(&root);
}

/// Expired file that CANNOT be deleted (read-only on Windows): the sweep warns
/// (line 152-153), keeps `dir_empty = false` (line 158), so the session dir
/// survives with the locked file inside. Cleanup never aborts.
#[cfg(windows)]
#[test]
fn test_cleanup_readonly_file_survives_and_keeps_dir() {
    let root = temp_root("retention_ro");
    make_spill_file(&root, "s_ro", "locked.txt", 10 * 24 * 3600, "locked");
    let p = root.join("s_ro").join("locked.txt");

    // 探针判定只读删除语义：部分文件系统（ReFS/Dev Drive）不强制，实测可删
    // ——未强制时跳过（该 warn/保留分支只在不强制只读的机器上可达）。
    let probe = root.join("ro_probe.txt");
    std::fs::write(&probe, b"p").unwrap();
    let mut perm = std::fs::metadata(&probe).unwrap().permissions();
    perm.set_readonly(true);
    std::fs::set_permissions(&probe, perm).unwrap();
    let enforced = std::fs::remove_file(&probe).is_err();
    if !enforced {
        eprintln!("skipping readonly-survives arm: filesystem does not enforce readonly deletes");
        let _ = std::fs::remove_dir_all(&root);
        return;
    }

    let mut perm = std::fs::metadata(&p).unwrap().permissions();
    perm.set_readonly(true);
    std::fs::set_permissions(&p, perm).unwrap();

    let deleted = cleanup_expired(&root, 7);
    assert_eq!(deleted, 0, "read-only file could not be deleted");
    assert!(p.exists(), "locked file survived the sweep");
    assert!(root.join("s_ro").exists(), "dir kept (still not empty)");

    // Cleanup: clear readonly so remove_dir_all can remove the tree.
    let mut perm = std::fs::metadata(&p).unwrap().permissions();
    perm.set_readonly(false);
    std::fs::set_permissions(&p, perm).unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

/// Stray files DIRECTLY under the spill root (lines 175-193): expired ones are
/// swept by the same retention rule (and counted); fresh ones kept.
#[test]
fn test_cleanup_stray_files_under_root_swept_by_same_rule() {
    let root = temp_root("retention_stray");
    std::fs::create_dir_all(&root).unwrap();

    let old = root.join("stray_old.txt");
    std::fs::write(&old, "x").unwrap();
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 24 * 3600);
    let f = std::fs::OpenOptions::new().write(true).open(&old).unwrap();
    f.set_modified(past).unwrap();
    drop(f);

    let fresh = root.join("stray_fresh.txt");
    std::fs::write(&fresh, "y").unwrap();

    let deleted = cleanup_expired(&root, 7);
    assert_eq!(deleted, 1, "expired stray deleted, fresh kept");
    assert!(!old.exists(), "expired stray removed");
    assert!(fresh.exists(), "fresh stray kept");
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// status() — Dashboard spill 卡的只读聚合
// ---------------------------------------------------------------------------

#[test]
fn test_status_missing_root_is_all_zero() {
    let root = temp_root("status_absent");
    let st = status(&root);
    assert_eq!(st.files, 0);
    assert_eq!(st.bytes, 0);
    assert!(st.oldest.is_none());
}

#[test]
fn test_status_counts_files_bytes_and_oldest() {
    let root = temp_root("status_tree");
    make_spill_file(&root, "s1", "newer.txt", 24 * 3600, "0123456789"); // 10 bytes
    make_spill_file(&root, "s2", "older.txt", 5 * 24 * 3600, "abc"); // 3 bytes

    let st = status(&root);
    assert_eq!(st.files, 2);
    assert_eq!(st.bytes, 13);
    // oldest 是 RFC3339 且早于 now - 2 天（5 天前那个）。
    let oldest = chrono::DateTime::parse_from_rfc3339(st.oldest.as_ref().unwrap()).unwrap();
    let cutoff = chrono::Local::now() - chrono::Duration::days(2);
    assert!(oldest < cutoff, "oldest should be the 5-day-old file");
    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// wave5 补充：retention 清扫（cleanup_expired）——过期文件/目录摘除/散文件
// 三臂 + Windows 独占锁下的 warn 容错臂。
// ---------------------------------------------------------------------------

/// 把文件 mtime 拨回 days_ago 天前（std FileTimes，1.75+）。
fn set_mtime_old(p: &Path, days_ago: u64) {
    use std::fs::OpenOptions;
    let f = OpenOptions::new().write(true).open(p).unwrap();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(days_ago * 86400);
    f.set_times(std::fs::FileTimes::new().set_modified(old))
        .unwrap();
}

#[test]
fn retention_sweeps_expired_files_dirs_and_strays() {
    let root = temp_root("sweep");
    std::fs::create_dir_all(&root).unwrap();
    let sess = root.join("sessA");
    std::fs::create_dir_all(&sess).unwrap();
    let old_file = sess.join("call1.txt");
    std::fs::write(&old_file, b"old").unwrap();
    set_mtime_old(&old_file, 8);
    let fresh = sess.join("fresh.txt");
    std::fs::write(&fresh, b"new").unwrap();
    // 散文件：直接躺在根下（非常规产物，同一规则清扫）。
    let stray = root.join("stray.txt");
    std::fs::write(&stray, b"old").unwrap();
    set_mtime_old(&stray, 8);

    let deleted = cleanup_expired(&root, 7);
    assert_eq!(deleted, 2, "过期会话文件 + 散文件各一: {deleted}");
    assert!(!old_file.exists());
    assert!(!stray.exists());
    assert!(fresh.exists(), "新鲜文件保留");
    assert!(sess.exists(), "目录里还有新鲜文件，不能摘除");
}

#[cfg(windows)]
#[test]
fn retention_sweep_warns_and_continues_on_locked_files() {
    let root = temp_root("sweep-locked");
    std::fs::create_dir_all(&root).unwrap();
    let sess = root.join("sessB");
    std::fs::create_dir_all(&sess).unwrap();
    let locked = sess.join("locked.txt");
    std::fs::write(&locked, b"old").unwrap();
    set_mtime_old(&locked, 8);
    // share_mode(0) 独占打开 → remove 失败 → warn 臂，清扫不得中止。
    let hold = std::os::windows::fs::OpenOptionsExt::share_mode(
        std::fs::OpenOptions::new().write(true),
        0,
    )
    .open(&locked)
    .unwrap();
    let stray = root.join("stray-locked.txt");
    std::fs::write(&stray, b"old").unwrap();
    set_mtime_old(&stray, 8);
    let hold2 = std::os::windows::fs::OpenOptionsExt::share_mode(
        std::fs::OpenOptions::new().write(true),
        0,
    )
    .open(&stray)
    .unwrap();

    let deleted = cleanup_expired(&root, 7);
    assert_eq!(deleted, 0, "锁住的文件一个也删不掉");
    assert!(locked.exists() && stray.exists(), "独占锁住的文件必须存活");
    drop(hold);
    drop(hold2);
}

// ──：retention_days 巨值乘算溢出 ──
// typed config 字段 spill_retention_days 是无上限 i64，as u64 后 `days *
// 86400` 溢出（debug panic / release 回绕小值 → cutoff 变「现在」 → 新鲜
// spill 文件被误判过期全删）。修复 = saturating_mul 封顶 = 巨值语义正确落
// 「什么都不删」。
#[test]
fn cleanup_expired_huge_retention_days_keeps_fresh_files() {
    let root = temp_root("huge_retention");
    let sess = root.join("s1");
    std::fs::create_dir_all(&sess).unwrap();
    std::fs::write(sess.join("turn.md"), "x").unwrap();

    // 远超可乘域的巨值：不 panic、零删除、文件保留。
    let deleted = cleanup_expired(&root, u64::MAX / 2);
    assert_eq!(deleted, 0);
    assert!(sess.join("turn.md").exists());

    // typed i64::MAX as u64（config 手写极限实际可到值）同样不 panic。
    let deleted2 = cleanup_expired(&root, i64::MAX as u64);
    assert_eq!(deleted2, 0);
    assert!(sess.join("turn.md").exists());

    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// BUG-20261124-002：save_tool_output 并行批同名覆盖防回——web.rs 的
// call_id=`web_fetch_{host}` 不含调用唯一成分，并行批同 host 同毫秒完成
// 时 File::create 截断覆盖先写者 → 读回串台零报错。修=create_new 原子
// 防覆盖 + AlreadyExists 递增 _N 后缀 + 返回实际路径。
// ---------------------------------------------------------------------------

#[test]
fn test_save_tool_output_same_name_second_gets_unique_suffix_no_clobber() {
    let root = temp_root("collide");
    // 同参数（同会话/同戳/同 call_id——并行批同 host 同毫秒形态）连存两次。
    let first = save_tool_output(
        "first-payload",
        &root,
        "sess",
        "20260821_000000_001",
        "web_fetch_example.com",
    )
    .unwrap();
    let second = save_tool_output(
        "second-payload",
        &root,
        "sess",
        "20260821_000000_001",
        "web_fetch_example.com",
    )
    .unwrap();

    // 首存无后缀（路径形态不变，阳性对照）；再存递增 _1。
    assert!(
        first.ends_with("20260821_000000_001_web_fetch_example.com.txt"),
        "{first:?}"
    );
    assert!(
        second.ends_with("20260821_000000_001_web_fetch_example.com_1.txt"),
        "{second:?}"
    );
    // 互不覆盖：两份内容各自完整（旧实现 second 会截断覆盖 first）。
    assert_eq!(std::fs::read_to_string(&first).unwrap(), "first-payload");
    assert_eq!(std::fs::read_to_string(&second).unwrap(), "second-payload");

    // 三连存落 _2（递增链）。注意 ends_with 是组件级匹配：短后缀 "_2.txt"
    // 会被当成独立路径组件（恒 false），必须用完整文件名组件。
    let third = save_tool_output(
        "third-payload",
        &root,
        "sess",
        "20260821_000000_001",
        "web_fetch_example.com",
    )
    .unwrap();
    assert!(
        third.ends_with("20260821_000000_001_web_fetch_example.com_2.txt"),
        "{third:?}"
    );
    assert_eq!(std::fs::read_to_string(&third).unwrap(), "third-payload");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn test_save_tool_output_distinct_call_ids_unchanged_paths() {
    // 不同 call_id（正常路径）不吃后缀——防覆盖逻辑不改变既有命名形态。
    let root = temp_root("distinct");
    let a = save_tool_output("a", &root, "sess", "20260821_000000_001", "run_checks_all").unwrap();
    let b = save_tool_output("b", &root, "sess", "20260821_000000_001", "run_checks_rust").unwrap();
    assert!(
        a.ends_with("20260821_000000_001_run_checks_all.txt"),
        "{a:?}"
    );
    assert!(
        b.ends_with("20260821_000000_001_run_checks_rust.txt"),
        "{b:?}"
    );
    let _ = std::fs::remove_dir_all(&root);
}

// BUG-20261204-035 回归锁：清扫面链接条目不透删（028 口径在 spill
// cleanup_expired 的收编）——session 级 junction 过 `path.is_dir()`（跟随）
// 后内层 mtime 判过期曾把界外文件删掉，还会 remove_dir 链接本体。

#[cfg(windows)]
fn make_dir_link_r3970(target: &Path, link: &Path) {
    use std::os::windows::fs::symlink_dir;
    if symlink_dir(target, link).is_ok() {
        return;
    }
    let out = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .expect("spawn cmd mklink");
    assert!(
        out.status.success(),
        "创建 junction 失败: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[cfg(unix)]
fn make_dir_link_r3970(target: &Path, link: &Path) {
    std::os::unix::fs::symlink(target, link).unwrap();
}

#[test]
fn cleanup_expired_skips_link_entries() {
    let root = temp_root("retention_link");
    let outside = temp_root("retention_link_outside");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside).unwrap();

    // 界外受害者：mtime 老化到必过期。
    let victim = outside.join("victim.txt");
    std::fs::write(&victim, "KEEPME").unwrap();
    let past = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 24 * 3600);
    let f = std::fs::OpenOptions::new()
        .write(true)
        .open(&victim)
        .unwrap();
    f.set_modified(past).unwrap();
    drop(f);

    make_dir_link_r3970(&outside, &root.join("evilj"));
    // 对照组：真实过期文件（证明清扫本身在跑）+ 新鲜文件。
    make_spill_file(&root, "s1", "old.txt", 30 * 24 * 3600, "old");
    make_spill_file(&root, "s1", "fresh.txt", 0, "fresh");

    let deleted = cleanup_expired(&root, 7);
    assert!(victim.exists(), "界外文件不得经链接条目被清扫删除");
    assert_eq!(deleted, 1, "只删真实过期文件 old.txt；界外 victim 不计");
    assert!(!root.join("s1").join("old.txt").exists());
    assert!(root.join("s1").join("fresh.txt").exists());
    assert!(root.join("evilj").exists(), "链接条目本体不得被清扫移除");

    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&outside);
}

/// BUG-20261213-041 回归锁：全面清扫必须覆盖会话 home 树（typed
/// `agents/chat/<id>/home/spill` + 存量扁平 `agents/<id>/home/spill`）——
/// 写入位 2026-12-01 批次 2 迁会话 home 后，旧 `cleanup_expired` 只扫
/// loop 级平面位 `logs/spill`，会话 home spill 零清理路径（无界增长家族
/// 154/005/001 同族新位点）。V1 e2e 实录：spill 落 `agents/chat/<hash>/
/// home/spill/`，retention/daily/Dashboard 三消费面全盲。
#[test]
fn test_cleanup_expired_all_covers_session_home_spills() {
    let ws = temp_root("homes_ws");
    // typed 形态：agents/chat/<32hex>/home/spill/<session>/
    let typed_id = "0123456789abcdef0123456789abcdef";
    let typed_spill = ws
        .join("agents")
        .join("chat")
        .join(typed_id)
        .join("home")
        .join("spill");
    make_spill_file(&typed_spill, "s1", "old_typed.txt", 10 * 24 * 3600, "old");
    make_spill_file(&typed_spill, "s1", "fresh_typed.txt", 24 * 3600, "fresh");
    // 存量扁平形态：agents/<id>/home/spill/<session>/
    let flat_home_spill = ws
        .join("agents")
        .join("legacy-agent-1")
        .join("home")
        .join("spill");
    make_spill_file(
        &flat_home_spill,
        "s2",
        "old_flat.txt",
        30 * 24 * 3600,
        "old",
    );
    // loop 级平面位：logs/spill/<session>/
    let flat_root = ws.join("logs").join("spill");
    make_spill_file(&flat_root, "s3", "old_loop.txt", 10 * 24 * 3600, "old");

    let deleted = cleanup_expired_all(&ws, &flat_root, 7);
    assert_eq!(deleted, 3, "三个根各删一枚过期文件");
    assert!(!typed_spill.join("s1").join("old_typed.txt").exists());
    assert!(
        typed_spill.join("s1").join("fresh_typed.txt").exists(),
        "新鲜文件保留"
    );
    assert!(!flat_home_spill.join("s2").exists(), "空目录收走");
    assert!(!flat_root.join("s3").join("old_loop.txt").exists());
    // 枚举面：两形态 home spill 目录都被发现（logs/spill 不在其中）
    let dirs = session_home_spill_dirs(&ws);
    assert_eq!(dirs.len(), 2, "typed + 扁平两处 home/spill");
    let _ = std::fs::remove_dir_all(&ws);
}

// ---------------------------------------------------------------------------
// S29（2026-12-18）：包裹结果的预览补闭合
// ---------------------------------------------------------------------------

/// 带 #46 untrusted 包裹的结果（web_fetch/web_search/cluster_rpc/mcp_*，
/// dispatch 尾包裹先于本闸）spill 时，预览是前缀截断——开标签在预览内、
/// 闭合标签在被截掉的尾部。不补闭合则定位符（及其后整段对话）在标记
/// 语义上都落进未闭合的外部数据区。
#[test]
fn s29_spill_preview_closes_untrusted_wrap_before_locator() {
    use crate::r#loop::chat_guard::{UNTRUSTED_CLOSE, strip_untrusted_wrap, wrap_untrusted};

    let root = temp_root("s29_wrap");
    let payload = "x".repeat(SPILL_THRESHOLD_CHARS);
    let wrapped = wrap_untrusted(&payload);
    let text = match spill_tool_result(
        &wrapped,
        "web_fetch",
        &root,
        "s",
        "20260821_000000",
        "call1",
        false,
    ) {
        SpillOutcome::Spilled(text) => text,
        _ => panic!("expected spill"),
    };

    // 预览本体逐字节不变（前 2000 字符），其后紧跟闭合标签，定位符在
    // 闭合标签之后。
    let preview: String = wrapped.chars().take(SPILL_PREVIEW_CHARS).collect();
    let (body, locator) = text.split_once("\n[输出过大").expect("locator present");
    assert_eq!(body, format!("{preview}{UNTRUSTED_CLOSE}"));
    assert!(
        locator.contains("已完整保存到"),
        "locator must sit outside the wrap, got: {locator}"
    );
    assert_eq!(body.matches("</untrusted_content>").count(), 1);

    // 落盘文件写全量（成对），不经闭合补齐。
    let files = walk(&root);
    assert_eq!(files.len(), 1, "one spill file");
    let on_disk = std::fs::read_to_string(&files[0]).unwrap();
    assert_eq!(on_disk, wrapped, "spill file keeps the full paired text");
    assert_eq!(strip_untrusted_wrap(&on_disk), payload);
    let _ = std::fs::remove_dir_all(&root);
}

/// 非包裹结果（本闸绝大多数输入）：预览零字节变化，不凭空造标签。
#[test]
fn s29_spill_preview_unchanged_for_unwrapped_result() {
    let root = temp_root("s29_plain");
    let result = "y".repeat(SPILL_THRESHOLD_CHARS);
    let text = match spill_tool_result(
        &result,
        "exec",
        &root,
        "s",
        "20260821_000000",
        "call2",
        false,
    ) {
        SpillOutcome::Spilled(text) => text,
        _ => panic!("expected spill"),
    };
    let preview: String = result.chars().take(SPILL_PREVIEW_CHARS).collect();
    assert!(text.starts_with(&preview), "preview bytes unchanged");
    assert!(!text.contains("untrusted_content"));
    let _ = std::fs::remove_dir_all(&root);
}
