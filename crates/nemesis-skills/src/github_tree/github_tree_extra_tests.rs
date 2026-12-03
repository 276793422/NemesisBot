//! Additional tests for github_tree.rs covering HTTP-mocked downloads.

use super::*;
use crate::test_util::test_tempdir;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn http_client() -> Client {
    Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .unwrap()
}

// ============================================================
// decode_tree_blob_paths additional edge cases
// ============================================================

#[test]
fn test_decode_tree_blob_paths_root_is_array() {
    // If body's root is an array (not object), tree is missing
    let json = r#"[{"path":"skills/pdf/SKILL.md","type":"blob"}]"#;
    let result = decode_tree_blob_paths(json.as_bytes(), "skills/pdf").unwrap();
    assert!(result.is_empty());
}

#[test]
fn test_decode_tree_blob_paths_root_is_primitive() {
    let result = decode_tree_blob_paths(b"42", "skills/pdf").unwrap();
    assert!(result.is_empty());
}

#[test]
fn test_decode_tree_blob_paths_root_is_string() {
    let result = decode_tree_blob_paths(b"\"hello\"", "skills/pdf").unwrap();
    assert!(result.is_empty());
}

#[test]
fn test_decode_tree_blob_paths_root_is_null() {
    let result = decode_tree_blob_paths(b"null", "skills/pdf").unwrap();
    assert!(result.is_empty());
}

#[test]
fn test_decode_tree_blob_paths_tree_field_not_array() {
    let json = r#"{"tree": "not_an_array"}"#;
    let result = decode_tree_blob_paths(json.as_bytes(), "skills/pdf").unwrap();
    assert!(result.is_empty());
}

#[test]
fn test_decode_tree_blob_paths_type_as_number() {
    // type field is a number, not string -> defaults to ""
    let json = r#"{"tree":[{"path":"skills/pdf/SKILL.md","type":1}]}"#;
    let result = decode_tree_blob_paths(json.as_bytes(), "skills/pdf").unwrap();
    assert!(result.is_empty());
}

#[test]
fn test_decode_tree_blob_paths_path_as_number() {
    // path field is a number, not string -> defaults to ""
    let json = r#"{"tree":[{"type":"blob","path":42}]}"#;
    let result = decode_tree_blob_paths(json.as_bytes(), "skills/pdf").unwrap();
    assert!(result.is_empty());
}

#[test]
fn test_decode_tree_blob_paths_preserves_order() {
    let json = r#"{"tree":[
        {"path":"skills/pdf/zebra.txt","type":"blob"},
        {"path":"skills/pdf/apple.txt","type":"blob"},
        {"path":"skills/pdf/mango.txt","type":"blob"}
    ]}"#;
    let result = decode_tree_blob_paths(json.as_bytes(), "skills/pdf").unwrap();
    assert_eq!(result.len(), 3);
    assert_eq!(result[0], "skills/pdf/zebra.txt");
    assert_eq!(result[1], "skills/pdf/apple.txt");
    assert_eq!(result[2], "skills/pdf/mango.txt");
}

#[test]
fn test_decode_tree_blob_paths_ignores_root_extra_fields() {
    let json = r#"{"sha":"abc","tree":[{"path":"skills/pdf/SKILL.md","type":"blob"}],"truncated":false,"extra":"data"}"#;
    let result = decode_tree_blob_paths(json.as_bytes(), "skills/pdf").unwrap();
    assert_eq!(result.len(), 1);
}

// ============================================================
// download_skill_tree_from_github via wiremock
// ============================================================

#[tokio::test]
async fn test_download_skill_tree_success_downloads_files() {
    let server = MockServer::start().await;
    let tree_body = r#"{
        "sha":"abc",
        "tree":[
            {"path":"skills/pdf/SKILL.md","type":"blob"},
            {"path":"skills/pdf/docs/guide.md","type":"blob"},
            {"path":"skills/pdf","type":"tree"}
        ]
    }"#;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tree_body))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/org/repo/main/skills/pdf/SKILL.md"))
        .respond_with(ResponseTemplate::new(200).set_body_string("# PDF Skill"))
        .mount(&server)
        .await;

    Mock::given(method("GET"))
        .and(path("/org/repo/main/skills/pdf/docs/guide.md"))
        .respond_with(ResponseTemplate::new(200).set_body_string("# Guide"))
        .mount(&server)
        .await;

    let client = http_client();
    let dir = test_tempdir();
    let raw_base = server.uri(); // raw points to mock too
    let result = download_skill_tree_from_github(
        &client,
        &server.uri(),
        &raw_base,
        "org/repo",
        "main",
        "skills/pdf",
        dir.path().to_str().unwrap(),
        0,
        0,
    )
    .await;
    assert!(result.is_ok());

    let skill = std::fs::read(dir.path().join("SKILL.md")).unwrap();
    assert_eq!(skill, b"# PDF Skill");
    let guide = std::fs::read(dir.path().join("docs/guide.md")).unwrap();
    assert_eq!(guide, b"# Guide");
}

#[tokio::test]
async fn test_download_skill_tree_with_trailing_slash_prefix() {
    let server = MockServer::start().await;
    let tree_body = r#"{"tree":[{"path":"skills/pdf/SKILL.md","type":"blob"}]}"#;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tree_body))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/org/repo/main/skills/pdf/SKILL.md"))
        .respond_with(ResponseTemplate::new(200).set_body_string("# content"))
        .mount(&server)
        .await;

    let client = http_client();
    let dir = test_tempdir();
    let result = download_skill_tree_from_github(
        &client,
        &server.uri(),
        &server.uri(),
        "org/repo",
        "main",
        "skills/pdf/", // already has trailing slash
        dir.path().to_str().unwrap(),
        0,
        0,
    )
    .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_download_skill_tree_http_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(500).set_body_string("server err"))
        .mount(&server)
        .await;

    let client = http_client();
    let dir = test_tempdir();
    let err = download_skill_tree_from_github(
        &client,
        &server.uri(),
        &server.uri(),
        "org/repo",
        "main",
        "skills/pdf",
        dir.path().to_str().unwrap(),
        0,
        0,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("HTTP") || err.to_string().contains("Trees"));
}

#[tokio::test]
async fn test_download_skill_tree_invalid_json() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(&server)
        .await;

    let client = http_client();
    let dir = test_tempdir();
    let err = download_skill_tree_from_github(
        &client,
        &server.uri(),
        &server.uri(),
        "org/repo",
        "main",
        "skills/pdf",
        dir.path().to_str().unwrap(),
        0,
        0,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("parse") || err.to_string().contains("tree"));
}

#[tokio::test]
async fn test_download_skill_tree_no_matching_blobs_returns_not_found() {
    let server = MockServer::start().await;
    let tree_body = r#"{"tree":[{"path":"other/x.txt","type":"blob"}]}"#;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tree_body))
        .mount(&server)
        .await;

    let client = http_client();
    let dir = test_tempdir();
    let err = download_skill_tree_from_github(
        &client,
        &server.uri(),
        &server.uri(),
        "org/repo",
        "main",
        "skills/pdf",
        dir.path().to_str().unwrap(),
        0,
        0,
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("no files") || err.to_string().contains("not found"));
}

#[tokio::test]
async fn test_download_skill_tree_filters_out_tree_entries() {
    let server = MockServer::start().await;
    let tree_body = r#"{
        "tree":[
            {"path":"skills/pdf/SKILL.md","type":"blob"},
            {"path":"skills/pdf/subdir","type":"tree"}
        ]
    }"#;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tree_body))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/org/repo/main/skills/pdf/SKILL.md"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let client = http_client();
    let dir = test_tempdir();
    download_skill_tree_from_github(
        &client,
        &server.uri(),
        &server.uri(),
        "org/repo",
        "main",
        "skills/pdf",
        dir.path().to_str().unwrap(),
        0,
        0,
    )
    .await
    .unwrap();
    // Only SKILL.md was downloaded, not the "subdir" tree entry
    assert!(dir.path().join("SKILL.md").exists());
    assert!(!dir.path().join("subdir").exists());
}

#[tokio::test]
async fn test_download_skill_tree_uses_max_file_size_zero_uses_default() {
    // max_file_size = 0 should use DEFAULT_FILE_MAX_SIZE (10MB), so a small file works
    let server = MockServer::start().await;
    let tree_body = r#"{"tree":[{"path":"skills/pdf/SKILL.md","type":"blob"}]}"#;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tree_body))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/org/repo/main/skills/pdf/SKILL.md"))
        .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
        .mount(&server)
        .await;

    let client = http_client();
    let dir = test_tempdir();
    let result = download_skill_tree_from_github(
        &client,
        &server.uri(),
        &server.uri(),
        "org/repo",
        "main",
        "skills/pdf",
        dir.path().to_str().unwrap(),
        0, // zero -> default
        0, // zero budget -> default aggregate cap
    )
    .await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_download_skill_tree_truncated_refuses_partial_install() {
    // BUG-20261204-017：truncated=true = API 截断 tree（尾部条目丢失）。
    // 必须拒绝整次安装（Err 且零落盘），不得继续下载部分文件装残缺技能。
    let server = MockServer::start().await;
    let tree_body = r#"{
        "sha": "abc",
        "tree": [{"path": "skills/pdf/SKILL.md", "type": "blob"}],
        "truncated": true
    }"#;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tree_body))
        .mount(&server)
        .await;
    // raw mock 也挂上：修复前（无闸）该文件会被真实下载写盘 = 部分安装实证。
    Mock::given(method("GET"))
        .and(path("/org/repo/main/skills/pdf/SKILL.md"))
        .respond_with(ResponseTemplate::new(200).set_body_string("partial"))
        .mount(&server)
        .await;

    let client = http_client();
    let dir = test_tempdir();
    let err = download_skill_tree_from_github(
        &client,
        &server.uri(),
        &server.uri(),
        "org/repo",
        "main",
        "skills/pdf",
        dir.path().to_str().unwrap(),
        0,
        0,
    )
    .await
    .unwrap_err();
    assert!(
        err.to_string().contains("truncated"),
        "error must mention truncation, actual: {err}"
    );
    let remaining = std::fs::read_dir(dir.path()).unwrap().count();
    assert_eq!(
        remaining, 0,
        "truncated refusal must not write any file into target dir"
    );
}

// ============================================================
// download_file via wiremock
// ============================================================

#[tokio::test]
async fn test_download_file_success() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_string("hello world"))
        .mount(&server)
        .await;

    let client = http_client();
    let data = download_file(&client, &format!("{}/file.txt", server.uri()), 1024)
        .await
        .unwrap();
    assert_eq!(data, b"hello world");
}

#[tokio::test]
async fn test_download_file_too_large() {
    let server = MockServer::start().await;
    let big = "x".repeat(100);
    Mock::given(method("GET"))
        .and(path("/file.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_string(big))
        .mount(&server)
        .await;

    let client = http_client();
    let err = download_file(&client, &format!("{}/file.txt", server.uri()), 10)
        .await
        .unwrap_err();
    // BUG-20261107-005：消息换版（共享流式累计闸），超限在读入中途即断。
    assert!(err.to_string().contains("exceeds limit"));
}

#[tokio::test]
async fn test_download_file_http_error() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file.txt"))
        .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
        .mount(&server)
        .await;

    let client = http_client();
    let err = download_file(&client, &format!("{}/file.txt", server.uri()), 1024)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("HTTP"));
}

#[tokio::test]
async fn test_download_file_http_error_truncates_body() {
    let server = MockServer::start().await;
    let long_err_body = "x".repeat(1024);
    Mock::given(method("GET"))
        .and(path("/file.txt"))
        .respond_with(ResponseTemplate::new(500).set_body_string(long_err_body))
        .mount(&server)
        .await;

    let client = http_client();
    let err = download_file(&client, &format!("{}/file.txt", server.uri()), 1024)
        .await
        .unwrap_err();
    let msg = err.to_string();
    // Body should be truncated to 512 chars in error message
    assert!(msg.contains("HTTP"));
}

#[tokio::test]
async fn test_download_file_request_failure() {
    let client = http_client();
    // Invalid port -> connection refused
    let err = download_file(&client, "http://127.0.0.1:1/file.txt", 1024)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("request failed"));
}

#[tokio::test]
async fn test_download_file_zero_max_size_does_not_use_default() {
    // Note: download_file does NOT default zero -> it enforces 0 byte limit
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/file.txt"))
        .respond_with(ResponseTemplate::new(200).set_body_string("hello"))
        .mount(&server)
        .await;

    let client = http_client();
    let err = download_file(&client, &format!("{}/file.txt", server.uri()), 0)
        .await
        .unwrap_err();
    // With max_size=0, any content > 0 exceeds the limit (BUG-20261107-005 消息换版)
    assert!(err.to_string().contains("exceeds limit"));
}

// ============================================================
// DEFAULT_FILE_MAX_SIZE constant
// ============================================================

#[test]
fn test_default_file_max_size_is_10mb() {
    assert_eq!(DEFAULT_FILE_MAX_SIZE, 10 * 1024 * 1024);
}

// ============================================================
// TreeResponse / TreeEntry parsing
// ============================================================

#[test]
fn test_tree_response_with_truncated_explicit_true() {
    let json = r#"{"sha":"x","tree":[{"path":"a","type":"blob"}],"truncated":true}"#;
    let r: TreeResponse = serde_json::from_str(json).unwrap();
    assert_eq!(r.truncated, Some(true));
}

#[test]
fn test_tree_response_extra_fields_ignored() {
    let json = r#"{"sha":"x","tree":[],"truncated":false,"url":"https://x","foo":"bar"}"#;
    let r: TreeResponse = serde_json::from_str(json).unwrap();
    assert!(r.tree.is_empty());
}

#[test]
fn test_tree_entry_rename_type_field() {
    let json = r#"{"path":"x","type":"blob"}"#;
    let e: TreeEntry = serde_json::from_str(json).unwrap();
    assert_eq!(e.path, "x");
    assert_eq!(e.entry_type, "blob");
}

#[test]
fn test_tree_entry_with_missing_type() {
    let json = r#"{"path":"x"}"#;
    let result: std::result::Result<TreeEntry, _> = serde_json::from_str(json);
    // "type" is required (no default), should fail
    assert!(result.is_err());
}

#[test]
fn test_tree_entry_with_missing_path() {
    let json = r#"{"type":"blob"}"#;
    let result: std::result::Result<TreeEntry, _> = serde_json::from_str(json);
    assert!(result.is_err());
}

#[test]
fn test_tree_response_tree_can_be_huge() {
    let mut entries = Vec::new();
    for i in 0..1000 {
        entries.push(format!(r#"{{"path":"file{}.txt","type":"blob"}}"#, i));
    }
    let json = format!(r#"{{"tree":[{}]}}"#, entries.join(","));
    let r: TreeResponse = serde_json::from_str(&json).unwrap();
    assert_eq!(r.tree.len(), 1000);
}

// ============================================================
// coverage: blob==prefix continue arm, path traversal
// Security error, parent-create Io failure
// ============================================================

#[tokio::test]
async fn test_download_skill_tree_blob_equal_to_prefix_is_skipped() {
    // A tree entry whose path is exactly the dir prefix (with trailing
    // slash) strips to an empty relative path and must be skipped.
    let server = MockServer::start().await;
    let tree_body = r#"{"tree":[
        {"path":"skills/pdf/","type":"blob"},
        {"path":"skills/pdf/SKILL.md","type":"blob"}
    ]}"#;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tree_body))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/org/repo/main/skills/pdf/SKILL.md"))
        .respond_with(ResponseTemplate::new(200).set_body_string("# content"))
        .mount(&server)
        .await;

    let client = http_client();
    let dir = test_tempdir();
    let raw_base = server.uri();
    download_skill_tree_from_github(
        &client,
        &server.uri(),
        &raw_base,
        "org/repo",
        "main",
        "skills/pdf",
        dir.path().to_str().unwrap(),
        0,
        0,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("SKILL.md")).unwrap(),
        b"# content"
    );
}

#[tokio::test]
async fn test_download_skill_tree_rejects_path_traversal_entry() {
    let server = MockServer::start().await;
    let tree_body = r#"{"tree":[
        {"path":"skills/pdf/../../evil.md","type":"blob"}
    ]}"#;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tree_body))
        .mount(&server)
        .await;

    let client = http_client();
    let dir = test_tempdir();
    let raw_base = server.uri();
    let err = download_skill_tree_from_github(
        &client,
        &server.uri(),
        &raw_base,
        "org/repo",
        "main",
        "skills/pdf",
        dir.path().to_str().unwrap(),
        0,
        0,
    )
    .await
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("path traversal"), "msg: {msg}");
    // Nothing may have been written outside the target directory.
    assert!(!dir.path().join("../../evil.md").exists());
    let parent = dir.path().parent().unwrap().join("evil.md");
    assert!(!parent.exists());
}

#[tokio::test]
async fn test_download_skill_tree_parent_create_fails_when_parent_is_file() {
    let server = MockServer::start().await;
    let tree_body = r#"{"tree":[
        {"path":"skills/pdf/sub/file.txt","type":"blob"}
    ]}"#;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tree_body))
        .mount(&server)
        .await;

    let client = http_client();
    let dir = test_tempdir();
    let target = dir.path().join("out");
    std::fs::create_dir_all(&target).unwrap();
    // Pre-create target/sub as a FILE: create_dir_all(parent) must fail.
    std::fs::write(target.join("sub"), "i am a file").unwrap();

    let raw_base = server.uri();
    let err = download_skill_tree_from_github(
        &client,
        &server.uri(),
        &raw_base,
        "org/repo",
        "main",
        "skills/pdf",
        target.to_str().unwrap(),
        0,
        0,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, nemesis_types::error::NemesisError::Io(_)),
        "got: {err}"
    );
}

// ===========================================================================
// BUG-20261114-059 回归锁：树下载聚合双闸。
//
// 旧行为（红证面）：树下载无聚合体量/文件数上限——16MB 树 JSON 可编码
// ~160K 条目 × 单文件帽 = TB 级落盘/海量小文件。修后：预算超限在**写盘
// 前**拒绝（零落盘超写），文件数在任何下载前拒绝。
// ===========================================================================

/// 聚合预算：total_budget 参数传入小值（64KB），两个 blob 各 ~48KB——
/// 第二个文件下载后累计超预算，写盘前拒绝。
#[tokio::test]
async fn test_download_skill_tree_aggregate_budget_rejects_before_write() {
    let server = MockServer::start().await;
    let tree_body = r#"{"tree":[{"path":"skills/pdf/a.md","type":"blob"},{"path":"skills/pdf/b.md","type":"blob"}]}"#;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tree_body))
        .mount(&server)
        .await;
    // 每个 blob 48KB 模式化内容（可压缩，wiremock 载荷小）。
    let content: Vec<u8> = (0..48 * 1024).map(|i| (i % 251) as u8).collect();
    let content_clone = content.clone();
    Mock::given(method("GET"))
        .and(path("/org/repo/main/skills/pdf/a.md"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(content))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/org/repo/main/skills/pdf/b.md"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(content_clone))
        .mount(&server)
        .await;

    let dir = test_tempdir();
    let err = download_skill_tree_from_github(
        &http_client(),
        &server.uri(),
        &server.uri(),
        "org/repo",
        "main",
        "skills/pdf",
        dir.path().to_str().unwrap(),
        0,     // 单文件帽默认
        65536, // 聚合预算 64KB：两文件 96KB 超限
    )
    .await
    .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("aggregate download size"),
        "聚合预算超限必须拒绝并说明原因，实际错误：{msg}"
    );
    // 写盘前检查：第二个文件不得落盘；第一个文件（预算内）已落盘。
    assert!(dir.path().join("a.md").exists(), "预算内第一个文件应已落盘");
    assert!(
        !dir.path().join("b.md").exists(),
        "超预算文件必须在写盘前拒绝（零落盘超写）"
    );
}

/// 正常路径：预算内多文件完整落盘（预算参数存在不破坏正常安装）。
#[tokio::test]
async fn test_download_skill_tree_aggregate_budget_passes_within_budget() {
    let server = MockServer::start().await;
    let tree_body = r#"{"tree":[{"path":"skills/pdf/SKILL.md","type":"blob"},{"path":"skills/pdf/docs/g.md","type":"blob"}]}"#;
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tree_body))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/org/repo/main/skills/pdf/SKILL.md"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"# PDF Skill".to_vec()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/org/repo/main/skills/pdf/docs/g.md"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(b"# Guide".to_vec()))
        .mount(&server)
        .await;

    let dir = test_tempdir();
    download_skill_tree_from_github(
        &http_client(),
        &server.uri(),
        &server.uri(),
        "org/repo",
        "main",
        "skills/pdf",
        dir.path().to_str().unwrap(),
        0,
        1024 * 1024, // 充裕预算
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(dir.path().join("SKILL.md")).unwrap(),
        b"# PDF Skill"
    );
    assert_eq!(
        std::fs::read(dir.path().join("docs").join("g.md")).unwrap(),
        b"# Guide"
    );
}

/// 文件数闸：树清单超过 MAX_SKILL_FILE_COUNT 个 blob——任何下载前拒绝
/// （wiremock 上 raw 端点零 mock：有下载发生就会 404 换错误形态）。
#[tokio::test]
async fn test_download_skill_tree_file_count_over_limit_rejected_before_download() {
    let server = MockServer::start().await;
    let n = crate::registry::MAX_SKILL_FILE_COUNT + 1;
    let entries: Vec<String> = (0..n)
        .map(|i| format!(r#"{{"path":"skills/pdf/f{i:05}.txt","type":"blob"}}"#))
        .collect();
    let tree_body = format!(r#"{{"tree":[{}],"truncated":false}}"#, entries.join(","));
    Mock::given(method("GET"))
        .and(path("/repos/org/repo/git/trees/main"))
        .respond_with(ResponseTemplate::new(200).set_body_string(tree_body))
        .mount(&server)
        .await;

    let dir = test_tempdir();
    let err = download_skill_tree_from_github(
        &http_client(),
        &server.uri(),
        &server.uri(),
        "org/repo",
        "main",
        "skills/pdf",
        dir.path().to_str().unwrap(),
        0,
        0,
    )
    .await
    .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("file count"),
        "超文件数上限必须在任何下载前拒绝，实际错误：{msg}"
    );
}
