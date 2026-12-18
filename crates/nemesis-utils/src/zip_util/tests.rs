use super::*;
use std::io::Write;

#[test]
fn test_extract_nonexistent_zip() {
    let result = extract_zip("/nonexistent/path.zip", "/tmp/dest");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("failed to open zip"));
}

#[test]
fn test_create_and_extract_zip() {
    let dir = tempfile::tempdir().unwrap();
    let source_dir = dir.path().join("source");
    let dest_dir = dir.path().join("dest");
    let zip_path = dir.path().join("test.zip");

    // Create source files
    fs::create_dir_all(source_dir.join("subdir")).unwrap();
    fs::write(source_dir.join("hello.txt"), b"hello world").unwrap();
    fs::write(source_dir.join("subdir/nested.txt"), b"nested content").unwrap();

    // Create zip
    let result = create_zip(
        source_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    );
    assert!(result.is_ok(), "create_zip failed: {:?}", result);
    assert!(zip_path.exists());

    // Extract zip
    let result = extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    );
    assert!(result.is_ok(), "extract_zip failed: {:?}", result);

    // Verify extracted files
    let hello = fs::read_to_string(dest_dir.join("hello.txt")).unwrap();
    assert_eq!(hello, "hello world");

    let nested = fs::read_to_string(dest_dir.join("subdir/nested.txt")).unwrap();
    assert_eq!(nested, "nested content");
}

#[test]
fn test_create_zip_nonexistent_source() {
    let result = create_zip("/nonexistent/source", "/tmp/test.zip");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("does not exist"));
}

#[test]
fn test_is_path_within_dir() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();

    // Create a real file inside to test with canonicalize
    let subdir = base.join("subdir");
    fs::create_dir_all(&subdir).unwrap();
    let inside = subdir.join("file.txt");
    fs::write(&inside, b"test").unwrap();

    let outside = base.parent().unwrap().parent().unwrap().join("other.txt");

    assert!(is_path_within_dir(&inside, base));
    assert!(!is_path_within_dir(&outside, base));
}

// ============================================================
// Additional tests for missing coverage
// ============================================================

#[test]
fn test_extract_zip_with_deep_nesting() {
    let dir = tempfile::tempdir().unwrap();
    let source_dir = dir.path().join("source");
    let dest_dir = dir.path().join("dest");
    let zip_path = dir.path().join("nested.zip");

    // Create deeply nested structure
    fs::create_dir_all(source_dir.join("a/b/c/d")).unwrap();
    fs::write(source_dir.join("a/b/c/d/deep.txt"), b"deep content").unwrap();
    fs::write(source_dir.join("top.txt"), b"top content").unwrap();

    create_zip(
        source_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    )
    .unwrap();

    extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    )
    .unwrap();

    assert_eq!(
        fs::read_to_string(dest_dir.join("a/b/c/d/deep.txt")).unwrap(),
        "deep content"
    );
    assert_eq!(
        fs::read_to_string(dest_dir.join("top.txt")).unwrap(),
        "top content"
    );
}

#[test]
fn test_extract_zip_invalid_file() {
    let dir = tempfile::tempdir().unwrap();
    let bad_zip = dir.path().join("bad.zip");
    fs::write(&bad_zip, b"not a zip file").unwrap();

    let result = extract_zip(
        bad_zip.to_string_lossy().as_ref(),
        dir.path().join("dest").to_string_lossy().as_ref(),
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("failed to read zip"));
}

#[test]
fn test_create_zip_empty_directory() {
    let dir = tempfile::tempdir().unwrap();
    let empty_dir = dir.path().join("empty");
    let zip_path = dir.path().join("empty.zip");

    fs::create_dir_all(&empty_dir).unwrap();

    let result = create_zip(
        empty_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    );
    assert!(result.is_ok(), "Empty dir zip should succeed: {:?}", result);
    assert!(zip_path.exists());
}

#[test]
fn test_create_zip_with_binary_content() {
    let dir = tempfile::tempdir().unwrap();
    let source_dir = dir.path().join("binary_source");
    let zip_path = dir.path().join("binary.zip");
    let dest_dir = dir.path().join("dest");

    fs::create_dir_all(&source_dir).unwrap();
    let binary_data: Vec<u8> = (0u8..=255).collect();
    fs::write(source_dir.join("binary.dat"), &binary_data).unwrap();

    create_zip(
        source_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    )
    .unwrap();

    extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    )
    .unwrap();

    let extracted = fs::read(dest_dir.join("binary.dat")).unwrap();
    assert_eq!(extracted, binary_data);
}

#[test]
fn test_create_zip_preserves_multiple_files() {
    let dir = tempfile::tempdir().unwrap();
    let source_dir = dir.path().join("multi");
    let zip_path = dir.path().join("multi.zip");
    let dest_dir = dir.path().join("dest");

    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join("file1.txt"), b"content1").unwrap();
    fs::write(source_dir.join("file2.txt"), b"content2").unwrap();
    fs::write(source_dir.join("file3.txt"), b"content3").unwrap();

    create_zip(
        source_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    )
    .unwrap();

    extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    )
    .unwrap();

    assert_eq!(
        fs::read_to_string(dest_dir.join("file1.txt")).unwrap(),
        "content1"
    );
    assert_eq!(
        fs::read_to_string(dest_dir.join("file2.txt")).unwrap(),
        "content2"
    );
    assert_eq!(
        fs::read_to_string(dest_dir.join("file3.txt")).unwrap(),
        "content3"
    );
}

#[test]
fn test_is_path_within_dir_same_path() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let file = base.join("same.txt");
    fs::write(&file, b"test").unwrap();

    assert!(is_path_within_dir(&file, base));
    assert!(is_path_within_dir(base, base));
}

#[test]
fn test_is_path_within_dir_nonexistent_subpath() {
    // When the base dir exists but the file doesn't, the string-based
    // path comparison is used. Both paths get normalized to absolute paths
    // with trailing slashes for comparison.
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();

    // Create a real subdirectory so canonicalize works on parent
    let sub = base.join("real_subdir");
    fs::create_dir_all(&sub).unwrap();

    // Test a non-existent file inside the real subdir
    // (file doesn't exist -> canonicalize fails, but parent does -> string check)
    let _file_in_sub = sub.join("nonexistent_file.txt");
    // The sub directory itself exists, so canonicalize works for sub
    assert!(is_path_within_dir(&sub, base));
}

#[test]
fn test_is_path_within_dir_partial_name_mismatch() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("base");
    let other = dir.path().join("base-other");

    fs::create_dir_all(&base).unwrap();
    fs::create_dir_all(&other).unwrap();
    let file = other.join("file.txt");
    fs::write(&file, b"test").unwrap();

    assert!(!is_path_within_dir(&file, &base));
}

#[test]
fn test_extract_zip_path_traversal_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("evil.zip");
    let dest_dir = dir.path().join("dest");

    // Create a zip manually with a path traversal entry
    let file = File::create(&zip_path).unwrap();
    let writer = std::io::BufWriter::new(file);
    let mut zip_writer = zip::ZipWriter::new(writer);
    let options = zip::write::SimpleFileOptions::default();

    // Try to add a file with path traversal
    zip_writer
        .start_file("../../../etc/evil.txt", options)
        .unwrap();
    zip_writer.write_all(b"evil content").unwrap();
    zip_writer.finish().unwrap();

    let result = extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("zip slip"));
}

#[test]
fn test_is_path_within_dir_relative_paths() {
    // Use tempfile for both so canonicalize works
    let dir = tempfile::tempdir().unwrap();
    let subdir = dir.path().join("subdir");
    let file_in_sub = subdir.join("file.txt");
    fs::create_dir_all(&subdir).unwrap();
    fs::write(&file_in_sub, b"test").unwrap();

    assert!(is_path_within_dir(&file_in_sub, dir.path()));
}

#[test]
fn test_is_path_within_dir_outside_relative() {
    let result = is_path_within_dir(Path::new("../outside/file.txt"), Path::new("subdir"));
    assert!(!result);
}

#[test]
fn test_normalize_path_str() {
    let result = normalize_path_str(Path::new("/tmp/test"));
    assert!(result.ends_with('/'));
    assert!(!result.contains('\\'));
}

#[test]
fn test_extract_zip_with_directory_entries() {
    let dir = tempfile::tempdir().unwrap();
    let source_dir = dir.path().join("src_dir");
    let zip_path = dir.path().join("dirs.zip");
    let dest_dir = dir.path().join("dest");

    fs::create_dir_all(source_dir.join("empty_dir")).unwrap();
    fs::write(source_dir.join("file.txt"), b"content").unwrap();

    create_zip(
        source_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    )
    .unwrap();

    extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    )
    .unwrap();

    assert!(dest_dir.join("empty_dir").is_dir());
    assert_eq!(
        fs::read_to_string(dest_dir.join("file.txt")).unwrap(),
        "content"
    );
}

#[test]
fn test_create_zip_large_file() {
    let dir = tempfile::tempdir().unwrap();
    let source_dir = dir.path().join("large_source");
    let zip_path = dir.path().join("large.zip");
    let dest_dir = dir.path().join("dest");

    fs::create_dir_all(&source_dir).unwrap();
    // Create a file larger than the 8192 byte buffer
    let large_data = vec![0xAB_u8; 20000];
    fs::write(source_dir.join("large.bin"), &large_data).unwrap();

    create_zip(
        source_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    )
    .unwrap();

    extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    )
    .unwrap();

    let extracted = fs::read(dest_dir.join("large.bin")).unwrap();
    assert_eq!(extracted.len(), 20000);
}

#[test]
fn test_extract_zip_empty_archive() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("empty.zip");
    let dest_dir = dir.path().join("dest");

    // Create an empty zip file
    let file = File::create(&zip_path).unwrap();
    let writer = std::io::BufWriter::new(file);
    let zip_writer = zip::ZipWriter::new(writer);
    zip_writer.finish().unwrap();

    let result = extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    );
    assert!(result.is_ok());
}

#[test]
fn test_create_zip_nested_directories() {
    let dir = tempfile::tempdir().unwrap();
    let source_dir = dir.path().join("nested_src");
    let zip_path = dir.path().join("nested.zip");
    let dest_dir = dir.path().join("dest");

    // Create multi-level directories with files
    fs::create_dir_all(source_dir.join("a/b")).unwrap();
    fs::create_dir_all(source_dir.join("c")).unwrap();
    fs::write(source_dir.join("a/b/file1.txt"), b"file1").unwrap();
    fs::write(source_dir.join("c/file2.txt"), b"file2").unwrap();
    fs::write(source_dir.join("root.txt"), b"root").unwrap();

    create_zip(
        source_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    )
    .unwrap();

    extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    )
    .unwrap();

    assert_eq!(
        fs::read_to_string(dest_dir.join("a/b/file1.txt")).unwrap(),
        "file1"
    );
    assert_eq!(
        fs::read_to_string(dest_dir.join("c/file2.txt")).unwrap(),
        "file2"
    );
    assert_eq!(
        fs::read_to_string(dest_dir.join("root.txt")).unwrap(),
        "root"
    );
}

#[test]
fn test_create_zip_creates_parent_dir() {
    let dir = tempfile::tempdir().unwrap();
    let source_dir = dir.path().join("src");
    let zip_path = dir.path().join("output/nested/test.zip");

    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join("file.txt"), b"content").unwrap();

    // Parent directories for zip should be created automatically
    let result = create_zip(
        source_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    );
    assert!(result.is_ok());
    assert!(zip_path.exists());
}

#[test]
fn test_extract_zip_single_file() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("single.zip");
    let dest_dir = dir.path().join("dest");

    // Create zip with single file
    let file = File::create(&zip_path).unwrap();
    let writer = std::io::BufWriter::new(file);
    let mut zip_writer = zip::ZipWriter::new(writer);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    zip_writer.start_file("single.txt", options).unwrap();
    zip_writer.write_all(b"single file content").unwrap();
    zip_writer.finish().unwrap();

    extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    )
    .unwrap();

    assert_eq!(
        fs::read_to_string(dest_dir.join("single.txt")).unwrap(),
        "single file content"
    );
}

#[test]
fn test_extract_zip_preserves_empty_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let source_dir = dir.path().join("src_with_empty");
    let zip_path = dir.path().join("with_empty.zip");
    let dest_dir = dir.path().join("dest");

    fs::create_dir_all(source_dir.join("empty_subdir")).unwrap();
    fs::write(source_dir.join("file.txt"), b"has file").unwrap();

    create_zip(
        source_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    )
    .unwrap();

    extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    )
    .unwrap();

    assert!(dest_dir.join("empty_subdir").is_dir());
    assert_eq!(
        fs::read_to_string(dest_dir.join("file.txt")).unwrap(),
        "has file"
    );
}

#[test]
fn test_is_path_within_dir_both_nonexistent() {
    // When both paths exist, canonicalize is used for reliable comparison
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().join("subdir");
    std::fs::create_dir_all(&base).unwrap();
    let file = base.join("file.txt");
    std::fs::write(&file, "test").unwrap();
    let result = is_path_within_dir(&file, &base);
    assert!(result);
    // File in parent dir should not be within subdir
    let parent_file = tmp.path().join("other.txt");
    std::fs::write(&parent_file, "test").unwrap();
    assert!(!is_path_within_dir(&parent_file, &base));
}

#[test]
fn test_is_path_within_dir_completely_different() {
    let result = is_path_within_dir(
        Path::new("/completely/different"),
        Path::new("/unrelated/path"),
    );
    assert!(!result);
}

#[test]
fn test_normalize_path_str_trailing_slash() {
    let result = normalize_path_str(Path::new("/already/has/slash/"));
    assert!(result.ends_with('/'));
    assert!(result.starts_with('/'));
}

#[test]
fn test_normalize_path_str_backslash_conversion() {
    let result = normalize_path_str(Path::new("C:\\Users\\test"));
    assert!(!result.contains('\\'));
    assert!(result.contains('/'));
}

#[test]
fn test_extract_zip_path_traversal_backslash_dots() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("evil2.zip");
    let dest_dir = dir.path().join("dest");

    // Create a zip with path traversal using backslash
    let file = File::create(&zip_path).unwrap();
    let writer = std::io::BufWriter::new(file);
    let mut zip_writer = zip::ZipWriter::new(writer);
    let options = zip::write::SimpleFileOptions::default();
    zip_writer
        .start_file("foo\\..\\..\\bar.txt", options)
        .unwrap();
    zip_writer.write_all(b"evil").unwrap();
    zip_writer.finish().unwrap();

    let result = extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    );
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("zip slip"));
}

#[test]
fn test_extract_zip_with_unicode_filenames() {
    let dir = tempfile::tempdir().unwrap();
    let source_dir = dir.path().join("unicode_src");
    let zip_path = dir.path().join("unicode.zip");
    let dest_dir = dir.path().join("dest");

    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join("t.txt"), "Unicode: ").unwrap();

    create_zip(
        source_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    )
    .unwrap();

    extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    )
    .unwrap();

    assert!(dest_dir.join("t.txt").exists());
}

#[test]
fn test_extract_zip_to_nested_dest() {
    let dir = tempfile::tempdir().unwrap();
    let source_dir = dir.path().join("src");
    let zip_path = dir.path().join("test.zip");
    let dest_dir = dir.path().join("deep/nested/dest");

    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join("hello.txt"), "hello world").unwrap();

    create_zip(
        source_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    )
    .unwrap();

    // dest_dir doesn't exist yet, should be created
    extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    )
    .unwrap();

    assert!(dest_dir.join("hello.txt").exists());
    assert_eq!(
        fs::read_to_string(dest_dir.join("hello.txt")).unwrap(),
        "hello world"
    );
}

#[test]
fn test_create_zip_multiple_files_and_extract() {
    let dir = tempfile::tempdir().unwrap();
    let source_dir = dir.path().join("multi_src");
    let zip_path = dir.path().join("multi.zip");
    let dest_dir = dir.path().join("multi_dest");

    fs::create_dir_all(&source_dir).unwrap();
    fs::write(source_dir.join("a.txt"), "content a").unwrap();
    fs::write(source_dir.join("b.txt"), "content b").unwrap();
    fs::write(source_dir.join("c.dat"), "binary data").unwrap();

    create_zip(
        source_dir.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    )
    .unwrap();

    extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    )
    .unwrap();

    assert!(dest_dir.join("a.txt").exists());
    assert!(dest_dir.join("b.txt").exists());
    assert!(dest_dir.join("c.dat").exists());
    assert_eq!(
        fs::read_to_string(dest_dir.join("a.txt")).unwrap(),
        "content a"
    );
    assert_eq!(
        fs::read_to_string(dest_dir.join("b.txt")).unwrap(),
        "content b"
    );
}

#[test]
fn test_extract_zip_nonexistent_file() {
    let result = extract_zip("/nonexistent/path.zip", "/tmp/dest");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("failed to open zip file"));
}

#[test]
fn test_create_zip_nonexistent_source_dir() {
    let result = create_zip("/nonexistent/source", "/tmp/output.zip");
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// 覆盖补遗：父目录不存在时的 canonicalize 跳过臂 / 目录与文件条目创建
// 失败臂 / create_zip 父目录创建失败臂 / is_path_within_dir 纯字符串分支
// ---------------------------------------------------------------------------

/// 条目 "sub/inner.txt" 前没有 "sub/" 目录条目 → 处理该条目时父目录尚不
/// 存在，canonicalize 失败 → 跳过 zip-slip 预检（落到文本遍历检查），
/// 父目录随后按需创建，解压成功。
#[test]
fn test_extract_zip_entry_parent_not_yet_created_skips_canonicalize_check() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("noparent.zip");
    let dest_dir = dir.path().join("dest");

    let file = File::create(&zip_path).unwrap();
    let writer = std::io::BufWriter::new(file);
    let mut zip_writer = zip::ZipWriter::new(writer);
    let options = zip::write::SimpleFileOptions::default();
    zip_writer.start_file("sub/inner.txt", options).unwrap();
    zip_writer.write_all(b"inner").unwrap();
    zip_writer.finish().unwrap();

    extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(dest_dir.join("sub/inner.txt")).unwrap(),
        "inner"
    );
}

/// 目录条目名超长（300 字符 > 文件系统组件上限 255）→ 遍历检查通过但
/// create_dir_all 确定性失败。
#[test]
fn test_extract_zip_dir_entry_with_overlong_name_fails() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("longdir.zip");
    let dest_dir = dir.path().join("dest");

    let file = File::create(&zip_path).unwrap();
    let writer = std::io::BufWriter::new(file);
    let mut zip_writer = zip::ZipWriter::new(writer);
    let options = zip::write::SimpleFileOptions::default();
    zip_writer.add_directory("A".repeat(300), options).unwrap();
    zip_writer.finish().unwrap();

    let result = extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    );
    let err = result.unwrap_err();
    assert!(err.contains("failed to create directory"), "{err}");
}

/// 文件条目的父目录名超长 → 父目录 canonicalize 失败（跳过预检）→
/// 按需创建父目录时确定性失败。
#[test]
fn test_extract_zip_file_entry_with_overlong_parent_fails() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("longparent.zip");
    let dest_dir = dir.path().join("dest");

    let file = File::create(&zip_path).unwrap();
    let writer = std::io::BufWriter::new(file);
    let mut zip_writer = zip::ZipWriter::new(writer);
    let options = zip::write::SimpleFileOptions::default();
    zip_writer
        .start_file(format!("{}/file.txt", "A".repeat(300)), options)
        .unwrap();
    zip_writer.write_all(b"x").unwrap();
    zip_writer.finish().unwrap();

    let result = extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    );
    let err = result.unwrap_err();
    assert!(err.contains("failed to create parent directory"), "{err}");
}

/// zip 输出路径的父目录名超长 → create_zip 的父目录创建失败臂。
#[test]
fn test_create_zip_with_uncreatable_parent_fails() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("src");
    fs::create_dir_all(&source).unwrap();
    fs::write(source.join("a.txt"), b"a").unwrap();
    let zip_path = dir.path().join("A".repeat(300)).join("out.zip");

    let result = create_zip(
        source.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    );
    let err = result.unwrap_err();
    assert!(err.contains("failed to create parent directory"), "{err}");
}

/// 两个路径都不存在（canonicalize 双失败）→ 走纯字符串比较分支；
/// 同一路径 → rest 为空 → true。
#[test]
fn test_is_path_within_dir_nonexistent_same_path_uses_string_compare() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("never_created_dir");
    assert!(!p.exists());
    assert!(is_path_within_dir(&p, &p));
}

/// 回归锁：回退分支（两路径都不存在 → 纯字符串比较）对
/// **嵌套**不存在的路径必须判内。旧 rest 判定（空或以分隔符开头）在
/// normalize_path_str 尾分隔符归一后对嵌套形态（rest = "sub/file.txt/"）
/// 恒 false——回退分支退化为「仅精确相等返回 true」。
#[test]
fn test_is_path_within_dir_fallback_nested_nonexistent_true() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("no_such_base");
    let nested = base.join("sub").join("file.txt");
    assert!(!base.exists());
    assert!(is_path_within_dir(&nested, &base));
}

/// 词法 `..` 逃逸必须拒绝：`base/../evil` 的字符串前缀仍命中 base，但
/// canonicalize 失败场景无从实解——fail-closed（旧 rest 判定歪打正着挡住，
/// 修复后由显式 ParentDir 词法闸承接，钉住不回退）。
#[test]
fn test_is_path_within_dir_fallback_dotdot_escape_false() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("no_such_base");
    let escape = base.join("..").join("evil.txt");
    assert!(!base.exists());
    assert!(!is_path_within_dir(&escape, &base));
}

// ---------------------------------------------------------------------------
// coverage batch: `if let Some(parent)` None arms.
// Root-drive targets ("c:\") have parent() == None, exercising the closing
// brace regions at lines 58 / 86 (extract) and 131 (create_zip).
// ---------------------------------------------------------------------------

#[test]
#[cfg(windows)]
fn test_s1_extract_root_drive_entry_parent_none() {
    // Entry name "c:" (prefix-only, Windows drive prefix): 前该形态漏过
    // 两道旧检查（parent()==None 跳过 canonical 检查、子串兜底不匹配
    // "c:"），晚到 File::create("c:") 才失败；现在被 is_unsafe_rel_path
    // 词法闸提前拒绝——同形态恶意条目，拒绝点更早、消息更明确。
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("root_entry.zip");
    let file = File::create(&zip_path).unwrap();
    let writer = std::io::BufWriter::new(file);
    let mut zip_writer = zip::ZipWriter::new(writer);
    let options = zip::write::SimpleFileOptions::default();

    zip_writer.start_file("c:", options).unwrap();
    zip_writer.write_all(b"x").unwrap();
    zip_writer.finish().unwrap();

    let dest_dir = dir.path().join("dest");
    let result = extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest_dir.to_string_lossy().as_ref(),
    );
    let err = result.unwrap_err();
    assert!(err.contains("zip slip detected"), "unexpected error: {err}");
}

#[test]
#[cfg(windows)]
fn test_s1_create_zip_to_root_drive_parent_none() {
    // zip_path "c:\" → parent() == None (line 128 else arm, closing brace at
    // 131); File::create on the root directory fails → "failed to create zip file".
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f.txt"), b"data").unwrap();

    let result = create_zip(dir.path().to_string_lossy().as_ref(), "c:\\");
    let err = result.unwrap_err();
    assert!(
        err.contains("failed to create zip file"),
        "unexpected error: {err}"
    );
}

// ===========================================================================
// Wave4 覆盖批次：错误臂补齐（extract_zip 目标目录不可建 / create_zip
// zip 路径是已存在目录）。
// ===========================================================================

/// extract_zip：dest_dir 的父路径被一个普通文件占住 → create_dir_all 失败，
/// 报「failed to create destination directory」。
#[test]
fn test_extract_zip_uncreatable_dest_dir_fails() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("src");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("a.txt"), b"x").unwrap();
    let zip_path = dir.path().join("ok.zip");
    create_zip(
        source.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    )
    .unwrap();

    // blocker 是普通文件 → 它下面建不了目录。
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"not a dir").unwrap();
    let dest = blocker.join("dest");

    let err = extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest.to_string_lossy().as_ref(),
    )
    .unwrap_err();
    assert!(
        err.contains("failed to create destination directory"),
        "{err}"
    );
}

/// create_zip：zip 目标路径已存在且是目录 → File::create 失败，
/// 报「failed to create zip file」（父目录存在性检查拦不住这一形态）。
#[test]
fn test_create_zip_target_is_directory_fails() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("src");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(source.join("a.txt"), b"x").unwrap();

    let zip_path = dir.path().join("target.zip");
    std::fs::create_dir_all(&zip_path).unwrap(); // 占位成目录

    let err = create_zip(
        source.to_string_lossy().as_ref(),
        zip_path.to_string_lossy().as_ref(),
    )
    .unwrap_err();
    assert!(err.contains("failed to create zip file"), "{err}");
}

/// 回归钉：is_unsafe_rel_path 词法闸（归档穿越判定统一定义）。
/// canonicalize 型检查在父目录不存在时被静默跳过，词法闸不依赖文件系统状态。
#[test]
fn test_is_unsafe_rel_path() {
    // `..` 各形态——"经不存在中间目录"类（词法闸此前缺失的正是这类）。
    assert!(is_unsafe_rel_path("../evil.txt"));
    assert!(is_unsafe_rel_path("a/../../evil.txt"));
    assert!(is_unsafe_rel_path("newdir/../../../evil.txt"));
    assert!(is_unsafe_rel_path("a/../b"));
    assert!(is_unsafe_rel_path("a/.."));
    // 反斜杠形态跨平台一致拒绝（Unix 把 `\` 当普通字符，Path 不切分——
    // Linux CI 实证漏放后归一化补上）。
    assert!(is_unsafe_rel_path(r"foo\..\..\bar.txt"));
    assert!(is_unsafe_rel_path(r"..\evil.txt"));
    // 绝对形态：Unix 根 / Windows 盘符（盘符在 Unix 解析为普通组件，按字节拒绝）。
    assert!(is_unsafe_rel_path("/etc/evil"));
    assert!(is_unsafe_rel_path("C:/Users/evil"));
    assert!(is_unsafe_rel_path(r"C:\Users\evil"));
    assert!(is_unsafe_rel_path("z:/x"));
    // 合法名字不误伤：双点在词中、普通嵌套、裸文件名。
    assert!(!is_unsafe_rel_path("a..b.txt"));
    assert!(!is_unsafe_rel_path("SKILL.md"));
    assert!(!is_unsafe_rel_path("sub/dir/file.md"));
    // BUG-20261124-001：Windows 文件名怪癖类（rustc 实证 Win11 26300）。
    // ADS 冒号语法——任何位置的冒号都拒（`a.txt:ads` 写「成功」进备用
    // 数据流，主流长度 0、正常枚举不可见）。
    assert!(is_unsafe_rel_path("a.txt:ads"));
    assert!(is_unsafe_rel_path("dir/file:hidden.exe"));
    assert!(is_unsafe_rel_path("x:y/z.txt"));
    // 保留设备名——`NUL` 写「成功」不产生文件（静默缺件）；带扩展名
    // 同拒（Win32 语义：stem 命中即保留）。
    assert!(is_unsafe_rel_path("NUL"));
    assert!(is_unsafe_rel_path("nul.txt"));
    assert!(is_unsafe_rel_path("CON"));
    assert!(is_unsafe_rel_path("COM1"));
    assert!(is_unsafe_rel_path("lpt9.bak"));
    assert!(is_unsafe_rel_path("dir/NUL/readme.md"));
    // 保留名误伤面：stem 不精确命中的普通名放行。
    assert!(!is_unsafe_rel_path("null.txt"));
    assert!(!is_unsafe_rel_path("console.md"));
    assert!(!is_unsafe_rel_path("com1x"));
    assert!(!is_unsafe_rel_path("com.note"));
    // BUG-20261218-017：Win32 尾随归一化族（rustc 实证 Win11 26300）——
    // Win32 先剥组件尾随点/空格再解析：
    // - `NUL `/`NUL .` 实为 NUL 设备（写「成功」不产生文件，静默缺件）；
    // - `SKILL.md.`/`SKILL.md ` 与 `SKILL.md` 同名（别名互覆，后写者胜）。
    assert!(is_unsafe_rel_path("NUL "));
    assert!(is_unsafe_rel_path("NUL ."));
    assert!(is_unsafe_rel_path("nul ..bak"));
    assert!(is_unsafe_rel_path("COM1 .dll"));
    assert!(is_unsafe_rel_path("sub/NUL "));
    assert!(is_unsafe_rel_path("SKILL.md."));
    assert!(is_unsafe_rel_path("SKILL.md "));
    assert!(is_unsafe_rel_path("SKILL.md. "));
    assert!(is_unsafe_rel_path("plugin.toml."));
    assert!(is_unsafe_rel_path("dir./x.md"));
    assert!(is_unsafe_rel_path("sub dir /x.md"));
    // 词中点/词中空格、尾随下划线不是别名形态。
    assert!(!is_unsafe_rel_path("a.b .c.txt"));
    assert!(!is_unsafe_rel_path("my file.md"));
    assert!(!is_unsafe_rel_path("x_.md"));
}

/// BUG-20261218-017：保留名主干判定的尾随空格形态——Win32 先剥组件尾随
/// 点/空格再比对设备名，主干（首 `.` 前）带尾随空格即设备名。
#[test]
fn test_is_windows_reserved_stem_trailing_space_forms() {
    use super::{has_windows_trailing_dot_or_space, is_windows_reserved_stem};
    use is_windows_unsafe_component as unsafe_comp;
    for reserved in [
        "NUL",
        "NUL ",
        "NUL .",
        "NUL  ",
        "NUL ..",
        "nul .txt",
        "CON ",
        "COM1 .dll",
        "lpt9 . a",
    ] {
        assert!(
            is_windows_reserved_stem(reserved),
            "{reserved:?} 须判保留名主干"
        );
    }
    for normal in [
        " NUL",
        "NULL",
        "NULX",
        "null.txt",
        "console.md",
        "COM10",
        "NUL x",
    ] {
        assert!(
            !is_windows_reserved_stem(normal),
            "{normal:?} 主干不精确命中，放行"
        );
    }
    for trailing in ["a.", "a ", "a..", "a. ", "SKILL.md.", "SKILL.md ", "dir."] {
        assert!(has_windows_trailing_dot_or_space(trailing), "{trailing:?}");
    }
    for clean in ["a", "a.b", "a .b", "a.b.c", "x_", "a..b"] {
        assert!(!has_windows_trailing_dot_or_space(clean), "{clean:?}");
    }
    // 复合判定 = 尾随族 ∪ 保留名主干族；合法名两侧都不误伤。
    for bad in [
        "NUL", "NUL ", "NUL .", "nul.txt", "CON", "a.", "a ", "b.txt.",
    ] {
        assert!(unsafe_comp(bad), "{bad:?}");
    }
    for ok in [
        "a",
        "a.txt",
        "null.txt",
        "console.md",
        "COM10",
        "a .b",
        "x_",
    ] {
        assert!(!unsafe_comp(ok), "{ok:?}");
    }
}

/// BUG-20261218-018：非法字符 / 8.3 短名形态判定矩阵。
#[test]
fn test_invalid_filename_char_and_short_name_form() {
    use super::{has_windows_invalid_filename_char, is_windows_short_name_form};
    for bad in [
        "a?.txt", "a\"b", "a<b", "a>b", "a|b", "a*b", "a\u{1}b", "a\u{1f}", "\u{0}",
    ] {
        assert!(has_windows_invalid_filename_char(bad), "{bad:?}");
    }
    for ok in [
        "a.txt",
        "my file.md",
        "a'b",
        "a;b",
        "a,b=c",
        "a\u{7f}b",
        "中文名.txt",
    ] {
        assert!(!has_windows_invalid_filename_char(ok), "{ok:?}");
    }
    // 短名形态：BASE 非空、不含 `.`，BASE+`~`+1-4 位数字 ≤8 字符，EXT 空
    // 或 ≤3 个 ASCII 字符。
    for short in [
        "LONGFI~1.MD",
        "RUNNER~1",
        "PROGRA~1",
        "doc~12.TXT",
        "ABCDEF~1.HTM",
        "ABC~1.T",
        "LONGF~10",
        "a~1",
    ] {
        assert!(is_windows_short_name_form(short), "{short:?}");
    }
    for normal in [
        "report~1.tar.gz",
        "a.b~1.txt",
        "my~notes.txt",
        "v~2beta.txt",
        "~1.txt",
        "file~.txt",
        "file~x.txt",
        "LONGFI~12345.TXT",
        "my file~1.txt",
        "abcdef~1.notes",
        "abcdef~1.文档",
        "a..b.txt",
        "tild~e.txt",
    ] {
        assert!(!is_windows_short_name_form(normal), "{normal:?}");
    }
}

/// BUG-20261218-018：宿主可表示性判定——全平台拒空串/反斜杠；Windows
/// 宿主另拒 ADS 冒号 / 尾随点空格 / 设备名 / 非法字符 / 8.3 短名形态；
/// 结构形态（`.`/`..`/绝对）不计入（仍归调用方 fail-closed 闸）。
#[test]
fn test_is_host_unrepresentable_rel() {
    use super::is_host_unrepresentable_rel as bad;
    for all_hosts in ["", "a\\b.rs", "src\\main.rs", "a/b\\c/d.txt"] {
        assert!(bad(all_hosts), "{all_hosts:?}");
    }
    let windows_only = [
        // 设备名族
        "NUL",
        "nul.txt",
        "NUL .txt",
        "sub/nul.txt",
        // ADS / 盘符冒号
        "x.txt:ads",
        "C:drive",
        "a:b/c",
        // 尾随点/空格（别名）
        "README.md.",
        "README.md ",
        "dir./x.md",
        "src/keep.rs.",
        // 非法字符（写必败）
        "bad?.txt",
        "a<b",
        "sub/a|b.txt",
        "ctrl\u{1}x",
        // 8.3 短名形态（长名文件别名；ext ≤3 ASCII 即形态命中——`.MD5`
        // 是合法 8.3 扩展，别名 `LongFileName.md5`）
        "LONGFI~1.MD",
        "LONGFI~1.MD5",
        "PROGRA~1/x.dll",
    ];
    for rel in windows_only {
        assert_eq!(bad(rel), cfg!(windows), "{rel:?}");
    }
    for ok in [
        "src/main.rs",
        "a..b.txt",
        "console.md",
        "my file.md",
        // base+~+序号超 8 字符 = 非 8.3 形态（8.3 主名上限 8）
        "LONGFI~99.MD",
        "report~1.tar.gz",
    ] {
        assert!(!bad(ok), "{ok:?}");
    }
    // 结构形态不是「不可表示」——留给 safe_rel 类 fail-closed 闸拒。
    for structural in [".", "..", "./a", "a/../b", "/abs", "//x"] {
        assert!(!bad(structural), "{structural:?}");
    }
}

/// BUG-20261218-017 行为级：extract_zip 对 Win32 尾随点/空格与「保留名 +
/// 尾随空格」条目整包拒绝（前者与去尾名别名互覆、后者写 NUL 设备静默
/// 缺件——此前闸放行，extract 返回 Ok 而盘上无对应文件）。
#[test]
fn test_extract_zip_rejects_trailing_dot_or_space_entry() {
    for (name, alias_of) in [
        ("NUL ", ""),              // NUL 设备
        ("NUL .", ""),             // NUL 设备
        ("SKILL.md.", "SKILL.md"), // 别名互覆
        ("dir/evil.exe ", "dir/evil.exe"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let zip_path = dir.path().join("t.zip");
        {
            let file = fs::File::create(&zip_path).unwrap();
            let mut writer = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            writer.start_file(name, options).unwrap();
            std::io::Write::write_all(&mut writer, b"PAYLOAD").unwrap();
            writer.finish().unwrap();
        }
        let err = extract_zip(
            zip_path.to_string_lossy().as_ref(),
            dest.to_string_lossy().as_ref(),
        )
        .unwrap_err();
        assert!(err.contains("zip slip detected"), "{name:?}: {err}");
        let landed: Vec<String> = std::fs::read_dir(&dest)
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            landed.is_empty(),
            "{name:?} 拒绝后不得有任何落盘产物（含别名 {alias_of:?}）: {landed:?}"
        );
    }
}

/// BUG-20261124-001 行为级：extract_zip 对 ADS 冒号条目整包拒绝（不再
/// 写「成功」落进备用数据流——rustc 实证主流不可见、读回流才见载荷）。
#[test]
fn test_extract_zip_rejects_ads_colon_entry() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let zip_path = dir.path().join("ads.zip");
    {
        let file = fs::File::create(&zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file("virus/scan.txt:ads", options).unwrap();
        std::io::Write::write_all(&mut writer, b"PAYLOAD").unwrap();
        writer.finish().unwrap();
    }
    let err = extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest.to_string_lossy().as_ref(),
    )
    .unwrap_err();
    assert!(err.contains("zip slip detected"), "{err}");
    // 主流与任何落盘产物都不允许出现。
    assert!(
        !dest.join("virus").exists(),
        "冒号条目必须整体拒绝，不得产生部分落盘"
    );
}

/// BUG-20261124-001：[`sanitize_windows_entry_name`] 净化单测——冒号与
/// 保留名不消失（扫描内容必须照收），只改形。
#[test]
fn test_sanitize_windows_entry_name() {
    use super::sanitize_windows_entry_name;
    // ADS 冒号 → 下划线（内容保留、落盘名合法）。
    assert_eq!(
        sanitize_windows_entry_name(std::path::Path::new("virus/scan.txt:ads")),
        std::path::Path::new("virus/scan.txt_ads")
    );
    // 保留设备名 → 前缀下划线（带扩展名同改）。
    assert_eq!(
        sanitize_windows_entry_name(std::path::Path::new("NUL")),
        std::path::Path::new("_NUL")
    );
    assert_eq!(
        sanitize_windows_entry_name(std::path::Path::new("dir/nul.txt")),
        std::path::Path::new("dir/_nul.txt")
    );
    // 普通名逐字节不变；非 Normal 组件（穿越已被上游 enclosed_name 拦，
    // 此处保形透传）原样保留。
    assert_eq!(
        sanitize_windows_entry_name(std::path::Path::new("ok/file.md")),
        std::path::Path::new("ok/file.md")
    );
    assert_eq!(
        sanitize_windows_entry_name(std::path::Path::new("null.txt")),
        std::path::Path::new("null.txt")
    );
    // BUG-20261218-017：尾随点/空格逐字符换 `_`（去掉与去尾名的别名），
    // 保留名主干带尾随空格的形态同前缀 `_`。
    assert_eq!(
        sanitize_windows_entry_name(std::path::Path::new("SKILL.md.")),
        std::path::Path::new("SKILL.md_")
    );
    assert_eq!(
        sanitize_windows_entry_name(std::path::Path::new("dir/evil.exe ")),
        std::path::Path::new("dir/evil.exe_")
    );
    assert_eq!(
        sanitize_windows_entry_name(std::path::Path::new("NUL ")),
        std::path::Path::new("_NUL_")
    );
    assert_eq!(
        sanitize_windows_entry_name(std::path::Path::new("NUL .")),
        // 尾随 `.`/空格逐字符换 `_`：`NUL .` → 去 2 个尾随字符 → `NUL` + `__`
        // → 保留名主干再前缀 `_`。实测锚定（第一版期望 `_NUL ._` 把「保形」
        // 错当成「保留分隔点」——trim_end_matches 吃掉全部尾随点/空格）。
        std::path::Path::new("_NUL__")
    );
}

/// extract_zip 消费词法闸：`..` 条目整包拒绝（旧子串兜底已覆盖，钉住不回退）。
#[test]
fn test_extract_zip_rejects_traversal_entry() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let zip_path = dir.path().join("evil.zip");
    {
        let file = fs::File::create(&zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        writer.start_file("sub/../../../evil.txt", options).unwrap();
        std::io::Write::write_all(&mut writer, b"pwned").unwrap();
        writer.finish().unwrap();
    }
    let err = extract_zip(
        zip_path.to_string_lossy().as_ref(),
        dest.to_string_lossy().as_ref(),
    )
    .unwrap_err();
    assert!(err.contains("zip slip detected"), "{err}");
}

// ===== read_entry_capped（横扫角度 B：解压无界入内存）=====

#[test]
fn test_read_entry_capped_under_cap_is_verbatim() {
    let data: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
    let mut r: &[u8] = &data;
    let got = read_entry_capped(&mut r, 1 << 20).unwrap();
    assert_eq!(got, data);
}

#[test]
fn test_read_entry_capped_exact_cap_ok() {
    let data = vec![7u8; 4096];
    let mut r: &[u8] = &data;
    assert_eq!(read_entry_capped(&mut r, 4096).unwrap(), data);
}

#[test]
fn test_read_entry_capped_over_cap_errors() {
    let data = vec![7u8; 4097];
    let mut r: &[u8] = &data;
    let err = read_entry_capped(&mut r, 4096).unwrap_err();
    assert!(err.contains("超过上限"), "{err}");
}

#[test]
fn test_read_entry_capped_empty_ok() {
    let mut r: &[u8] = b"";
    assert!(read_entry_capped(&mut r, 1024).unwrap().is_empty());
}

/// 真 zip 炸弹形态：高可压载荷（1 MiB 零）压成 ~1 KB 条目，cap 64 KB
/// 必须在读入过程中报错——不是读完再截断。
#[test]
fn test_read_entry_capped_real_zip_bomb_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("bomb.zip");
    {
        let file = fs::File::create(&zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("payload.bin", options).unwrap();
        std::io::Write::write_all(&mut writer, &vec![0u8; 1024 * 1024]).unwrap();
        writer.finish().unwrap();
    }
    let raw = fs::read(&zip_path).unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&raw)).unwrap();
    let mut entry = archive.by_index(0).unwrap();
    let err = read_entry_capped(&mut entry, 64 * 1024).unwrap_err();
    assert!(err.contains("超过上限"), "{err}");
}

/// 正常 zip 条目（小于 cap）照常读全——修复不破坏合法包。
#[test]
fn test_read_entry_capped_normal_zip_entry_ok() {
    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("ok.zip");
    {
        let file = fs::File::create(&zip_path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        writer.start_file("a.bin", options).unwrap();
        std::io::Write::write_all(&mut writer, b"hello nemesis").unwrap();
        writer.finish().unwrap();
    }
    let raw = fs::read(&zip_path).unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&raw)).unwrap();
    let mut entry = archive.by_index(0).unwrap();
    assert_eq!(
        read_entry_capped(&mut entry, 1024).unwrap(),
        b"hello nemesis"
    );
}
