use super::*;

#[test]
fn test_write_file_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("test.txt").to_string_lossy().to_string();
    write_file_atomic(&path, b"hello world", 0o644).unwrap();
    let content = fs::read_to_string(&path).unwrap();
    assert_eq!(content, "hello world");
}

#[test]
fn test_ensure_dir() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a/b/c").to_string_lossy().to_string();
    ensure_dir(&path).unwrap();
    assert!(Path::new(&path).is_dir());
}

// ============================================================
// Additional tests for missing coverage
// ============================================================

#[test]
fn test_write_file_atomic_overwrites_existing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("overwrite.txt")
        .to_string_lossy()
        .to_string();

    write_file_atomic(&path, b"first", 0o644).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "first");

    write_file_atomic(&path, b"second", 0o644).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "second");
}

#[test]
fn test_write_file_atomic_empty_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("empty.txt").to_string_lossy().to_string();

    write_file_atomic(&path, b"", 0o644).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "");
}

#[test]
fn test_write_file_atomic_large_data() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("large.bin").to_string_lossy().to_string();
    let large_data: Vec<u8> = (0..10000).map(|i| (i % 256) as u8).collect();

    write_file_atomic(&path, &large_data, 0o644).unwrap();
    let read_back = fs::read(&path).unwrap();
    assert_eq!(read_back, large_data);
}

#[test]
fn test_write_file_atomic_creates_parent_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("deep/nested/dir/file.txt")
        .to_string_lossy()
        .to_string();

    write_file_atomic(&path, b"nested content", 0o644).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "nested content");
}

#[test]
fn test_write_file_atomic_no_temp_file_left() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.txt").to_string_lossy().to_string();

    write_file_atomic(&path, b"content", 0o644).unwrap();

    // No.tmp files should remain
    let entries: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].file_name().to_string_lossy(), "file.txt");
}

#[test]
fn test_read_file_string_success() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("read.txt").to_string_lossy().to_string();
    fs::write(&path, "readable content").unwrap();

    let content = read_file_string(&path).unwrap();
    assert_eq!(content, "readable content");
}

#[test]
fn test_read_file_string_not_found() {
    let result = read_file_string("/nonexistent/file.txt");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("read:"));
}

#[test]
fn test_ensure_dir_already_exists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().to_string_lossy().to_string();

    // Should succeed even if dir already exists
    ensure_dir(&path).unwrap();
    assert!(Path::new(&path).is_dir());
}

#[test]
fn test_ensure_dir_nested() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("level1/level2/level3")
        .to_string_lossy()
        .to_string();

    ensure_dir(&path).unwrap();
    assert!(Path::new(&path).is_dir());
}

#[test]
fn test_write_file_atomic_utf8() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("utf8.txt").to_string_lossy().to_string();
    let utf8_content = "Hello, World!";

    write_file_atomic(&path, utf8_content.as_bytes(), 0o644).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), utf8_content);
}

#[test]
fn test_write_file_atomic_invalid_path() {
    // Writing to a path with a null byte should fail
    let result = write_file_atomic("/\0invalid/path.txt", b"data", 0o644);
    assert!(result.is_err());
}

#[test]
fn test_write_file_atomic_root_file() {
    // Writing a file in current directory (no parent subpath needed)
    let dir = tempfile::tempdir().unwrap();
    // Use the tempdir itself as the parent; file directly inside
    let path = dir
        .path()
        .join("root_file.txt")
        .to_string_lossy()
        .to_string();
    write_file_atomic(&path, b"root content", 0o644).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "root content");
}

#[test]
fn test_write_file_atomic_binary_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("binary.dat").to_string_lossy().to_string();
    // All byte values
    let data: Vec<u8> = (0..=255).collect();
    write_file_atomic(&path, &data, 0o644).unwrap();
    let read_back = fs::read(&path).unwrap();
    assert_eq!(read_back.len(), 256);
    assert_eq!(read_back, data);
}

#[test]
fn test_ensure_dir_invalid_path() {
    let result = ensure_dir("/\0bad/path");
    assert!(result.is_err());
}

#[test]
fn test_read_file_string_binary_fails() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("binary.dat").to_string_lossy().to_string();
    // Write invalid UTF-8
    fs::write(&path, [0xFF, 0xFE, 0xFD]).unwrap();
    let result = read_file_string(&path);
    assert!(result.is_err());
}

#[test]
fn test_write_file_atomic_concurrent() {
    // Verify that two sequential atomic writes to same file work correctly
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("concurrent.txt")
        .to_string_lossy()
        .to_string();

    let threads: Vec<_> = (0..5)
        .map(|i| {
            let path = path.clone();
            std::thread::spawn(move || {
                let data = format!("thread-{}", i);
                write_file_atomic(&path, data.as_bytes(), 0o644)
            })
        })
        .collect();

    for t in threads {
        t.join().unwrap().unwrap();
    }

    // File should exist and contain one of the thread values
    let content = fs::read_to_string(&path).unwrap();
    assert!(content.starts_with("thread-"));
}

/// 空路径的 `Path::parent()` 返回 None → 落到 "." 分支。tmp 文件落在当前
/// 目录（"."），最终 rename 到 "" 确定性失败；helper 自身清理临时文件
/// （失败清理保证），测试仍兜底清扫 CWD 残留。
#[test]
fn test_write_file_atomic_empty_path_skips_parent_creation() {
    let result = write_file_atomic("", b"data", 0o644);
    let err = result.unwrap_err();
    assert!(err.starts_with("atomic write"), "unexpected error: {err}");
    assert!(err.contains("rename"), "error should carry the step: {err}");

    // 清理本用例落在当前目录的临时文件（正常由 helper 清理，兜底防御）
    for entry in fs::read_dir(".").unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(".tmp-") {
            let _ = fs::remove_file(entry.path());
        }
    }
}

// ============================================================
// 失败注入 / 并发 / 权限验收
// ============================================================

/// 替换失败臂：目标是已存在的目录 → rename 失败；原目录原样、无 tmp 残留。
#[test]
fn test_write_file_atomic_target_is_directory_fails_clean() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    fs::create_dir(&target).unwrap();

    let result = write_file_atomic(target.to_str().unwrap(), b"data", 0o644);
    assert!(result.is_err());

    // 原目标（目录）未被动过
    assert!(target.is_dir(), "original directory must be untouched");
    // 无临时文件残留
    let leftovers: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files must be cleaned up: {:?}",
        leftovers.iter().map(|e| e.file_name()).collect::<Vec<_>>()
    );
}

/// 创建失败臂（unix）：父目录只读 → 临时文件建不出来 → 原文件完好。
#[cfg(unix)]
#[test]
fn test_write_file_atomic_readonly_dir_original_intact() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keep.txt");
    fs::write(&path, b"original").unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();

    let result = write_file_atomic(path.to_str().unwrap(), b"new", 0o644);
    // 恢复权限让 tempdir 能自清理
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();

    assert!(result.is_err(), "write into read-only dir must fail");
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "original",
        "old config must survive a failed write"
    );
}

/// unix 权限在临时文件创建时即挂：0600 生效（验收「权限保持预期值」）。
#[cfg(unix)]
#[test]
fn test_write_file_atomic_unix_perm_applied() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secret.cfg").to_string_lossy().to_string();
    write_file_atomic(&path, b"k=v", 0o600).unwrap();
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "perm must be applied at tmp creation");
}

/// 并发写同一目标：终态必为某一次写入的完整内容（无交错半截），无 tmp 残留。
#[test]
fn test_write_file_atomic_concurrent_no_interleave() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.cfg").to_string_lossy().to_string();

    let threads: Vec<_> = (0..8)
        .map(|i| {
            let path = path.clone();
            std::thread::spawn(move || {
                let payload = format!("payload-{i}-{}", "x".repeat(2048));
                write_file_atomic(&path, payload.as_bytes(), 0o644)
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap().unwrap();
    }

    let content = fs::read(&path).unwrap();
    let text = String::from_utf8(content).unwrap();
    assert!(
        text.starts_with("payload-") && text.ends_with(&"x".repeat(2048)),
        "final content must be ONE complete write, not interleaved"
    );

    let leftovers = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .count();
    assert_eq!(leftovers, 0, "no temp files may survive concurrent writes");
}

// ============================================================
// 临时名形态单一真相钉死
// ============================================================

/// 临时名形态契约（消费方依赖面）：[`atomic_tmp_path`] 产出的名字以
/// [`ATOMIC_TMP_PREFIX`] 开头（孤儿清扫按前缀扫描）且**无扩展名**
/// （`Path::extension` 为 None——`.json` 过滤的清单/恢复/清扫路径不会把
/// 临时文件误当内容文件）。独立函数直调断言，无需写窗口内竞速观测。
#[test]
fn test_atomic_tmp_path_shape() {
    let dir = tempfile::tempdir().unwrap();
    let a = atomic_tmp_path(dir.path());
    let name = a.file_name().unwrap().to_string_lossy().to_string();
    assert!(
        name.starts_with(ATOMIC_TMP_PREFIX),
        "tmp name must carry the published prefix: {name}"
    );
    assert_eq!(
        Path::new(&name).extension(),
        None,
        "tmp name must not carry an extension (json-filtered scans rely on this)"
    );
    // 同进程连续调用绝对唯一（单调序数承担；时间戳兜底）。
    let b = atomic_tmp_path(dir.path());
    assert_ne!(a, b, "sequential tmp paths must be unique");
}

/// 宽限常量语义自检：必须远大于一次小文件的 write+fsync+rename（毫秒~秒），
/// 又必须不大于清扫节奏（每日）量级，1h 落在中间。若调整该值，先想清楚两端。
#[test]
fn test_atomic_tmp_orphan_grace_bounds() {
    assert!(
        ATOMIC_TMP_ORPHAN_GRACE >= std::time::Duration::from_secs(600),
        "grace below 10min risks deleting an in-flight tmp on a pathologically slow disk"
    );
    assert!(
        ATOMIC_TMP_ORPHAN_GRACE <= std::time::Duration::from_secs(6 * 3600),
        "grace beyond one sweep cadence leaves orphans visible indefinitely"
    );
}

// ============================================================
// write_file_atomic_async（BUG-20261116-010）
// ============================================================

/// 基础写 + 覆盖写：内容正确、无 `.tmp-` 残留、父目录自动建。
#[tokio::test]
async fn test_write_file_atomic_async_basic_and_no_residue() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep/sub/async.txt");

    write_file_atomic_async(&path, b"v1", 0o644).await.unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "v1");

    write_file_atomic_async(&path, b"v2-longer-content", 0o644)
        .await
        .unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "v2-longer-content");

    let leftovers: Vec<_> = fs::read_dir(dir.path().join("deep/sub"))
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(ATOMIC_TMP_PREFIX)
        })
        .collect();
    assert!(
        leftovers.is_empty(),
        "no tmp residue: {:?}",
        leftovers.iter().map(|e| e.file_name()).collect::<Vec<_>>()
    );
}

/// 空内容与二进制载荷 round-trip。
#[tokio::test]
async fn test_write_file_atomic_async_empty_and_binary() {
    let dir = tempfile::tempdir().unwrap();
    let empty = dir.path().join("empty.bin");
    write_file_atomic_async(&empty, b"", 0o644).await.unwrap();
    assert_eq!(fs::read(&empty).unwrap(), Vec::<u8>::new());

    let bin = dir.path().join("bin.dat");
    let data: Vec<u8> = (0..=255).collect();
    write_file_atomic_async(&bin, &data, 0o644).await.unwrap();
    assert_eq!(fs::read(&bin).unwrap(), data);
}

/// 目标是已存在目录：rename 确定性失败 + 无 tmp 残留（失败清理同源 sync 版）。
#[tokio::test]
async fn test_write_file_atomic_async_target_is_directory_fails_clean() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("adir");
    fs::create_dir(&target).unwrap();

    let result = write_file_atomic_async(&target, b"data", 0o644).await;
    assert!(result.is_err());

    assert!(target.is_dir(), "original directory must be untouched");
    let leftovers = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(ATOMIC_TMP_PREFIX)
        })
        .count();
    assert_eq!(leftovers, 0, "failed write must clean its tmp file");
}

/// unix：已存在文件权限位保留（0600 编辑后仍 0600，不被调用方 perm 覆盖）。
#[cfg(unix)]
#[tokio::test]
async fn test_write_file_atomic_async_preserves_existing_mode() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("secret.cfg");
    fs::write(&path, b"k=v").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

    write_file_atomic_async(&path, b"k=v2", 0o644)
        .await
        .unwrap();
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(
        mode & 0o777,
        0o600,
        "existing file mode must survive an atomic edit"
    );
}

/// unix：新建文件用调用方 perm 精确生效（不过 umask——sync 版 mode() 语义）。
#[cfg(unix)]
#[tokio::test]
async fn test_write_file_atomic_async_new_file_perm_applied() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fresh.txt");
    write_file_atomic_async(&path, b"x", 0o644).await.unwrap();
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o644);
}

/// unix：经 symlink 写入 = 写真实目标（follow 语义保链），symlink 本身
/// 不被 rename 换成普通文件。
#[cfg(unix)]
#[tokio::test]
async fn test_write_file_atomic_async_write_through_symlink_keeps_link() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real.txt");
    fs::write(&real, b"before").unwrap();
    let link = dir.path().join("link.txt");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    write_file_atomic_async(&link, b"after", 0o644)
        .await
        .unwrap();

    let meta = fs::symlink_metadata(&link).unwrap();
    assert!(
        meta.file_type().is_symlink(),
        "symlink must not be replaced by a regular file"
    );
    assert_eq!(fs::read_to_string(&real).unwrap(), "after");
}

/// 并发 async 写同一目标：终态必为某一次写入的完整内容，无 tmp 残留。
#[tokio::test]
async fn test_write_file_atomic_async_concurrent_no_interleave() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.txt");

    let mut handles = Vec::new();
    for i in 0..8 {
        let path = path.clone();
        handles.push(tokio::task::spawn(async move {
            let payload = format!("payload-{i}-{}", "y".repeat(2048));
            write_file_atomic_async(&path, payload.as_bytes(), 0o644).await
        }));
    }
    for h in handles {
        h.await.unwrap().unwrap();
    }

    let text = String::from_utf8(fs::read(&path).unwrap()).unwrap();
    assert!(
        text.starts_with("payload-") && text.ends_with(&"y".repeat(2048)),
        "final content must be ONE complete write"
    );
    let leftovers = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with(ATOMIC_TMP_PREFIX)
        })
        .count();
    assert_eq!(leftovers, 0);
}

/// unix：sync 版经 symlink 写入同样保链（BUG-20261117-074——保链语义下沉
/// 到 sync 单一真相源后，config.json / MEMORY.md 等直调面不再把 symlink
/// 换成普通文件）。
#[cfg(unix)]
#[test]
fn test_write_file_atomic_sync_write_through_symlink_keeps_link() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real.txt");
    fs::write(&real, b"before").unwrap();
    let link = dir.path().join("link.txt");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    write_file_atomic(&link.to_string_lossy(), b"after", 0o644).unwrap();

    let meta = fs::symlink_metadata(&link).unwrap();
    assert!(
        meta.file_type().is_symlink(),
        "symlink must not be replaced by a regular file"
    );
    assert_eq!(fs::read_to_string(&real).unwrap(), "after");
}

// ===== BUG-20261122-040：canonicalize_write_target 并发替换安全契约 =====

/// 普通文件：父目录规范化 + 原文件名（绝不产出 $Extend\$Deleted 伪路径
/// 形态的整路径句柄解析结果）。
#[test]
fn test_canonicalize_target_regular_file_parent_form() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("race.txt");
    fs::write(&file, b"x").unwrap();

    let got = canonicalize_write_target(&file);

    assert_eq!(
        got.file_name(),
        Some(std::ffi::OsStr::new("race.txt")),
        "文件名必须原样保留: {}",
        got.display()
    );
    let canon_parent = dir.path().canonicalize().unwrap();
    assert_eq!(
        got.parent(),
        Some(canon_parent.as_path()),
        "父目录必须为规范化形态: {}",
        got.display()
    );
}

/// 不存在的目标：原路径直用（create 语义，含父目录未建场景）。
#[test]
fn test_canonicalize_target_missing_path_passthrough() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("not-yet.txt");
    assert_eq!(canonicalize_write_target(&file), file);
}

/// symlink 目标：整路径解析落真实目标（BUG-20261117-074 保链语义保持）。
#[cfg(unix)]
#[test]
fn test_canonicalize_target_symlink_follows() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real.txt");
    fs::write(&real, b"x").unwrap();
    let link = dir.path().join("link.txt");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let got = canonicalize_write_target(&link);
    assert_eq!(
        got,
        real.canonicalize().unwrap(),
        "symlink 须解析到真实目标"
    );
}

/// dangling symlink（BUG-20261205-019）：canonicalize 必败，解析须落链接
/// 目标（保链——旧回落原路径会让 rename 把链接条目替换成普通文件）；
/// 经 write_file_atomic 全链路验证链接本体存活、目标复活。
#[cfg(unix)]
#[test]
fn test_canonicalize_target_dangling_symlink_resolves_to_target() {
    let dir = tempfile::tempdir().unwrap();
    let real = dir.path().join("real.txt"); // 目标不存在（dangling 前提）
    let link = dir.path().join("link.txt");
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let got = canonicalize_write_target(&link);
    assert_eq!(
        got,
        real,
        "dangling symlink 须解析到链接目标: {}",
        got.display()
    );

    // 全链路：写经 dangling 链接 → 链接本体不被替换、目标复活（旧 follow
    // 直写语义）。
    write_file_atomic(&link.to_string_lossy(), b"after", 0o644).unwrap();
    let meta = fs::symlink_metadata(&link).unwrap();
    assert!(
        meta.file_type().is_symlink(),
        "dangling symlink must not be replaced by a regular file"
    );
    assert_eq!(fs::read_to_string(&real).unwrap(), "after");
}

// ===== BUG-20261123-015：read_lossy_to_string 撕裂尾安全读契约 =====

/// 合法 UTF-8 round-trip：与 read_to_string 等价（好文件零行为变化）。
#[test]
fn test_read_lossy_valid_utf8_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("good.jsonl");
    fs::write(&path, "第一行\nsecond line\n").unwrap();
    assert_eq!(
        read_lossy_to_string(&path).unwrap(),
        "第一行\nsecond line\n"
    );
}

/// 撕裂尾（多字节字符截半）：Ok 而非 Err(InvalidData)，前缀行完好，
/// 坏字节位置降级 U+FFFD。
#[test]
fn test_read_lossy_torn_multibyte_tail() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("torn.jsonl");
    // 完好前缀两行 + 「好」(E5 A5 BD) 截半只留首字节（断电撕裂真实形态）。
    let mut bytes = b"{\"a\":1}\n{\"b\":2}\n".to_vec();
    bytes.push(0xE5);
    fs::write(&path, &bytes).unwrap();

    // 修复前 read_to_string 在此返回 Err(InvalidData)——坏一行毒化整文件。
    let text = read_lossy_to_string(&path).unwrap();
    assert!(
        text.starts_with("{\"a\":1}\n{\"b\":2}\n"),
        "前缀行必须逐字节保全: {text:?}"
    );
    assert!(
        text.contains('\u{FFFD}'),
        "坏字节位置应降级为 U+FFFD: {text:?}"
    );
}

/// 文件不存在：错误照常上抛（不吞 IO 错误，只降级编码损坏）。
#[test]
fn test_read_lossy_missing_file_is_err() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nope.jsonl");
    assert!(read_lossy_to_string(&path).is_err());
}

/// 写侧撕裂尾防线（BUG-20261126-130 原语面）：无换行尾巴 → 补 `\n` 返回
/// true；已完整换行尾 / 空文件 → 原样返回 false。句柄契约 read+append
/// 并申请（Windows append 句柄无读权限）。
#[test]
fn test_repair_torn_tail() {
    let open = |path: &Path| {
        std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(path)
            .unwrap()
    };

    let dir = tempfile::tempdir().unwrap();

    // 撕裂尾巴（完整 JSON 但无换行——上一会话 write 中途断头形态）：
    // 补换行 + 返回 true。
    let torn = dir.path().join("torn.jsonl");
    fs::write(&torn, b"{\"kind\":\"torn\"").unwrap();
    let mut f = open(&torn);
    assert!(repair_torn_tail(&mut f), "无换行尾巴必须补换行");
    // 修复后末字节是换行，再探测返回 false（幂等）。
    assert!(!repair_torn_tail(&mut f), "修复后再探测应原样放行");
    drop(f);
    let bytes = fs::read(&torn).unwrap();
    assert_eq!(
        bytes, b"{\"kind\":\"torn\"\n",
        "补的必须是单个换行: {bytes:?}"
    );

    // 完整换行尾：不动。
    let clean = dir.path().join("clean.jsonl");
    fs::write(&clean, b"{\"a\":1}\n").unwrap();
    let mut f = open(&clean);
    assert!(!repair_torn_tail(&mut f));
    assert_eq!(fs::read(&clean).unwrap(), b"{\"a\":1}\n");

    // 空文件：no-op（end==0 早退，无探测无补写）。
    let empty = dir.path().join("empty.jsonl");
    let mut f = open(&empty);
    assert!(!repair_torn_tail(&mut f));
    assert_eq!(fs::read(&empty).unwrap(), b"");

    // 修复后句柄保持可写：append 模式写落文件末尾，且独立成完整行
    // （撕裂尾巴行解析失败 = 原始半行诚实保留，新记录可解析）。
    let mut f = open(&torn);
    use std::io::Write;
    f.write_all(b"{\"kind\":\"next\"}\n").unwrap();
    drop(f);
    let text = String::from_utf8(fs::read(&torn).unwrap()).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 2, "撕裂尾巴 + 新记录各占一行: {text:?}");
    assert!(serde_json::from_str::<serde_json::Value>(lines[0]).is_err());
    assert!(serde_json::from_str::<serde_json::Value>(lines[1]).is_ok());
}

// ===== BUG-20261222-006：decode_jsonl_lines 读侧逐行隔离契约 =====

/// 合法 UTF-8：与 `read_to_string` + 逐行等价（好文件零行为变化），空行
/// （含 `\r\n` / 纯空白行）不入返回值，非法行数 0。
#[test]
fn test_decode_jsonl_lines_valid_utf8() {
    let (lines, invalid) = decode_jsonl_lines(b"{\"a\":1}\n\r\n{\"b\":2}\n\n   \n");
    assert_eq!(lines, vec!["{\"a\":1}", "{\"b\":2}"]);
    assert_eq!(invalid, 0);
}

/// 撕裂尾劈中多字节字符：完好前缀逐字节保全，坏行降级 U+FFFD 且非法
/// 行数计 1（只损失该行）。
#[test]
fn test_decode_jsonl_lines_torn_multibyte_tail() {
    let mut bytes = b"{\"a\":1}\n{\"b\":2}\n".to_vec();
    bytes.extend_from_slice(b"{\"c\":\"\xE5"); // 「好」(E5 A5 BD) 只落了首字节
    let (lines, invalid) = decode_jsonl_lines(&bytes);
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], "{\"a\":1}");
    assert_eq!(lines[1], "{\"b\":2}");
    assert_eq!(lines[2], "{\"c\":\"\u{FFFD}");
    assert_eq!(invalid, 1);
}

/// 整个文件没有一条合法行：逐行全部计入非法行数（调用方按整体失败
/// 处理），不以「解析出了 N 行」掩盖文件整体损坏。
#[test]
fn test_decode_jsonl_lines_all_invalid_counts_every_line() {
    let (lines, invalid) = decode_jsonl_lines(&[0xFF, 0xFE, 0x00, 0x01, 0xF8]);
    assert_eq!((lines.len(), invalid), (1, 1));

    let (lines, invalid) = decode_jsonl_lines(b"\xFF\xFE\n\xF8\x00\n");
    assert_eq!((lines.len(), invalid), (2, 2));
}

/// 空文件 / 仅空行：零行零非法。
#[test]
fn test_decode_jsonl_lines_empty() {
    assert_eq!(decode_jsonl_lines(b""), (Vec::<String>::new(), 0));
    assert_eq!(decode_jsonl_lines(b"\n\r\n \n"), (Vec::<String>::new(), 0));
}

/// CRLF 行尾：行文本不 trim（`\r` 原样保留，调用方留档写回不换形）。
#[test]
fn test_decode_jsonl_lines_keeps_line_text_untrimmed() {
    let (lines, invalid) = decode_jsonl_lines(b"{\"a\":1}\r\n  spaced  \r\n");
    assert_eq!(lines, vec!["{\"a\":1}\r", "  spaced  \r"]);
    assert_eq!(invalid, 0);
}
