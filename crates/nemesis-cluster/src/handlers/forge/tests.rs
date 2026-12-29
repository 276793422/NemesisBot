use super::*;

#[test]
fn test_forge_share_success() {
    let handler = ForgeHandler::new("node-a".into());
    let payload = serde_json::json!({
        "report": {"insights": ["test"]},
        "source_node": "node-b"
    });

    let result = handler.handle("forge_share", payload);
    assert!(result.success);
    assert_eq!(result.response["status"], "received");
}

#[test]
fn test_forge_share_missing_report() {
    let handler = ForgeHandler::new("node-a".into());
    let payload = serde_json::json!({"source_node": "node-b"});

    let result = handler.handle("forge_share", payload);
    assert!(!result.success);
    assert!(result.error.is_some());
}

#[test]
fn test_forge_get_reflections() {
    let handler = ForgeHandler::new("node-a".into());
    let result = handler.handle("forge_get_reflections", serde_json::json!({}));
    assert!(result.success);
    assert!(result.response.get("reflections").is_some());
    assert_eq!(result.response["node_id"], "node-a");
}

#[test]
fn test_unknown_forge_action() {
    let handler = ForgeHandler::new("node-a".into());
    let result = handler.handle("forge_unknown", serde_json::json!({}));
    assert!(!result.success);
}

// -- File-based provider tests --

#[test]
fn test_file_provider_receive_and_list() {
    let dir = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(dir.path());

    let payload = serde_json::json!({
        "source_node": "node-b",
        "report": {"insights": ["test insight"], "score": 0.85},
    });

    provider.receive_reflection(&payload).unwrap();

    let list = provider.get_reflections_list_payload();
    let reflections = list["reflections"].as_array().unwrap();
    assert!(!reflections.is_empty());

    // The stored file should be in remote/
    let remote_files: Vec<_> = reflections
        .iter()
        .filter(|r| r["remote"].as_bool().unwrap_or(false))
        .collect();
    assert!(!remote_files.is_empty());
}

#[test]
fn test_file_provider_read_content() {
    let dir = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(dir.path());

    let payload = serde_json::json!({
        "source_node": "node-c",
        "report": {"data": "hello world"},
    });

    provider.receive_reflection(&payload).unwrap();

    let list = provider.get_reflections_list_payload();
    let filename = list["reflections"].as_array().unwrap()[0]["filename"]
        .as_str()
        .unwrap();

    let content = provider.read_reflection_content(filename).unwrap();
    assert!(content.contains("hello world"));
}

#[test]
fn test_file_provider_read_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(dir.path());

    let result = provider.read_reflection_content("nonexistent.json");
    assert!(result.is_err());
}

#[test]
fn test_file_provider_path_traversal_prevention() {
    let dir = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(dir.path());

    let result = provider.read_reflection_content("../../../etc/passwd");
    assert!(result.is_err());
}

#[test]
fn test_sanitize_redacts_aws_keys() {
    let content = r#"{"key": "AKIANCDC6VFQTFGRMBKW", "data": "normal"}"#;
    let sanitized = FileForgeProvider::do_sanitize(content);
    assert!(!sanitized.contains("AKIANCDC6VFQTFGRMBKW"));
    assert!(sanitized.contains("[REDACTED_AWS_KEY]"));
}

#[test]
fn test_sanitize_redacts_private_ips() {
    let content = r#"{"server": "192.168.1.100", "port": 8080}"#;
    let sanitized = FileForgeProvider::do_sanitize(content);
    assert!(!sanitized.contains("192.168.1.100"));
    assert!(sanitized.contains("[IP]"));
}

#[test]
fn test_sanitize_preserves_public_ips() {
    let content = r#"{"server": "8.8.8.8", "port": 53}"#;
    let sanitized = FileForgeProvider::do_sanitize(content);
    assert!(sanitized.contains("8.8.8.8"));
}

#[test]
fn test_handler_with_file_provider() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Box::new(FileForgeProvider::new(dir.path()));
    let handler = ForgeHandler::with_provider("node-a".into(), provider);

    // Share
    let share_payload = serde_json::json!({
        "source_node": "node-b",
        "report": {"test": "data"},
    });
    let result = handler.handle("forge_share", share_payload);
    assert!(result.success);

    // List
    let result = handler.handle("forge_get_reflections", serde_json::json!({}));
    assert!(result.success);
    let reflections = result.response["reflections"].as_array().unwrap();
    assert!(!reflections.is_empty());
}

#[test]
fn test_handler_get_specific_reflection() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Box::new(FileForgeProvider::new(dir.path()));
    let handler = ForgeHandler::with_provider("node-a".into(), provider);

    // Share a report
    let share_payload = serde_json::json!({
        "source_node": "node-b",
        "report": {"secret": "value123"},
    });
    let result = handler.handle("forge_share", share_payload);
    assert!(result.success);

    // List to get the filename
    let list_result = handler.handle("forge_get_reflections", serde_json::json!({}));
    let filename = list_result.response["reflections"].as_array().unwrap()[0]["filename"]
        .as_str()
        .unwrap();

    // Get specific
    let get_payload = serde_json::json!({
        "filename": filename,
    });
    let result = handler.handle("forge_get_reflections", get_payload);
    assert!(result.success);
    assert!(result.response.get("content").is_some());
}

#[test]
fn test_set_provider() {
    let mut handler = ForgeHandler::new("node-a".into());
    let dir = tempfile::tempdir().unwrap();
    handler.set_provider(Box::new(FileForgeProvider::new(dir.path())));

    let result = handler.handle("forge_get_reflections", serde_json::json!({}));
    assert!(result.success);
}

// ============================================================
// Coverage improvement: sanitization, provider edge cases
// ============================================================

#[test]
fn test_sanitize_redacts_file_paths() {
    let content = r#"path: /home/user/secret.txt"#;
    let sanitized = FileForgeProvider::do_sanitize(content);
    assert!(sanitized.contains("[REDACTED_PATH]"));
    assert!(!sanitized.contains("/home/user/"));
}

#[test]
fn test_sanitize_no_redaction_needed() {
    let content = r#"{"data": "public info", "score": 0.95}"#;
    let sanitized = FileForgeProvider::do_sanitize(content);
    assert_eq!(sanitized, content);
}

#[test]
fn test_file_provider_receive_missing_report() {
    let dir = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(dir.path());
    let payload = serde_json::json!({"source_node": "node-b"});
    let result = provider.receive_reflection(&payload);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("report field is required"));
}

#[test]
fn test_file_provider_clone_boxed() {
    let dir = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(dir.path());
    let cloned = provider.clone_boxed();
    // Verify the cloned provider works
    let payload = serde_json::json!({
        "source_node": "node-b",
        "report": {"test": "data"},
    });
    cloned.receive_reflection(&payload).unwrap();
}

#[test]
fn test_file_provider_sanitize_content() {
    let dir = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(dir.path());
    let content = "AKIANCDC6VFQTFGRMBKW key found at 192.168.1.100";
    let sanitized = provider.sanitize_content(content);
    assert!(sanitized.contains("[REDACTED_AWS_KEY]"));
    assert!(sanitized.contains("[IP]"));
}

#[test]
fn test_forge_share_with_provider_bad_dir() {
    // Use a temp dir where we can write successfully
    let dir = tempfile::tempdir().unwrap();
    let forge_dir = dir.path().join("forge");
    std::fs::create_dir_all(forge_dir.join("reflections").join("remote")).unwrap();
    let provider = Box::new(FileForgeProvider::new(&forge_dir));
    let handler = ForgeHandler::with_provider("node-a".into(), provider);

    let payload = serde_json::json!({
        "source_node": "node-b",
        "report": {"insights": ["test"]},
    });
    let result = handler.handle("forge_share", payload);
    // Should succeed since the directory exists
    assert!(result.success);
}

#[test]
fn test_forge_get_reflections_with_specific_filename_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Box::new(FileForgeProvider::new(dir.path()));
    let handler = ForgeHandler::with_provider("node-a".into(), provider);

    let result = handler.handle(
        "forge_get_reflections",
        serde_json::json!({"filename": "nonexistent.json"}),
    );
    assert!(!result.success);
}

#[test]
fn test_forge_get_reflections_with_empty_filename() {
    let dir = tempfile::tempdir().unwrap();
    let provider = Box::new(FileForgeProvider::new(dir.path()));
    let handler = ForgeHandler::with_provider("node-a".into(), provider);

    let result = handler.handle("forge_get_reflections", serde_json::json!({"filename": ""}));
    assert!(result.success);
}

#[test]
fn test_redact_api_keys_short_content() {
    // Content too short for full AWS key
    let content = "AKIA";
    let result = redact_api_keys(content);
    assert_eq!(result, "AKIA"); // Not long enough to redact
}

#[test]
fn test_redact_private_ips_partial_ip() {
    // IP with fewer than 3 dots should not be redacted
    let content = "server at 192.168.1";
    let result = redact_private_ips(content);
    assert!(result.contains("192.168.1")); // Not fully qualified IP
}

#[test]
fn test_redact_file_paths_windows_style() {
    let content = r#"path: C:\Users\admin\documents\secret.txt"#;
    let result = redact_file_paths(content);
    assert!(result.contains("[REDACTED_PATH]"));
}

#[test]
fn test_file_provider_read_reflection_content_path_traversal_complex() {
    let dir = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(dir.path());
    let result = provider.read_reflection_content("../../etc/shadow");
    assert!(result.is_err());
}

#[test]
fn test_file_provider_list_empty_dir() {
    let dir = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(dir.path());
    let list = provider.get_reflections_list_payload();
    assert_eq!(list["count"], 0);
    assert!(list["reflections"].as_array().unwrap().is_empty());
}

// ============================================================
// coverage: redact edge case, provider field lines, provider
// error arm, reflection read success path.
// ============================================================

struct S4AllEventsSubscriber;
impl tracing::Subscriber for S4AllEventsSubscriber {
    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        true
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

fn s4_tracing_subscriber() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = tracing::subscriber::set_global_default(S4AllEventsSubscriber);
    });
}

/// A prefix match without a full IP at the very end of the string hits the
/// else-arm break (forge.rs 127-131).
#[test]
fn test_s4_redact_private_ips_prefix_only_at_end() {
    let out = redact_private_ips("ip: 10.");
    assert_eq!(out, "ip: 10.", "incomplete IP is left untouched");
}

/// receive_reflection success evaluates the path field line under the
/// subscriber (forge.rs 180-184).
#[test]
fn test_s4_receive_reflection_success_fields() {
    s4_tracing_subscriber();
    let dir = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(dir.path());
    let payload = serde_json::json!({"source_node": "s4-node", "report": {"x": 1}});
    provider.receive_reflection(&payload).unwrap();
    assert!(dir.path().join("reflections").join("remote").exists());
}

/// Remote reflections appear in the list payload (forge.rs 208-219).
#[test]
fn test_s4_list_payload_includes_remote_reflections() {
    let dir = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(dir.path());
    let remote = dir.path().join("reflections").join("remote");
    std::fs::create_dir_all(&remote).unwrap();
    std::fs::write(remote.join("remote-one.json"), "{}").unwrap();

    let list = provider.get_reflections_list_payload();
    let names: Vec<&str> = list["reflections"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["filename"].as_str())
        .collect();
    assert!(names.contains(&"remote-one.json"));
}

/// A provider failure surfaces through handle_share (forge.rs 325-333): the
/// reflections root is blocked by a regular file so ensure_dirs fails.
#[test]
fn test_s4_handle_share_provider_error() {
    s4_tracing_subscriber();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("reflections"), "not a dir").unwrap();
    let provider = FileForgeProvider::new(dir.path());
    let handler = ForgeHandler::with_provider("node-a".into(), Box::new(provider));

    let result = handler.handle(
        "forge_share",
        serde_json::json!({"report": {"a": 1}, "source_node": "node-b"}),
    );
    assert!(!result.success);
    assert!(result.error.unwrap().contains("Failed to store reflection"));
}

/// Requesting a specific existing reflection flows through the read-success
/// path and out of the match block (forge.rs 368-391).
#[test]
fn test_s4_get_reflections_with_filename_success() {
    s4_tracing_subscriber();
    let dir = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(dir.path());
    let refl = dir.path().join("reflections");
    std::fs::create_dir_all(&refl).unwrap();
    std::fs::write(refl.join("s4-local.json"), "{\"content\":\"s4 body\"}").unwrap();
    let handler = ForgeHandler::with_provider("node-a".into(), Box::new(provider));

    let result = handler.handle(
        "forge_get_reflections",
        serde_json::json!({"filename": "s4-local.json"}),
    );
    assert!(result.success);
    assert_eq!(result.response["filename"], "s4-local.json");
    assert!(result.response["content"].is_string());
}

/// （三轮审计）：source_node 远端可控——落盘文件名消毒，
/// 路径字符映射 `_`，不得在 remote_dir 外留下任何痕迹。
#[test]
fn hostile_source_node_stays_in_remote_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let provider = FileForgeProvider::new(tmp.path().join("forge"));

    provider
        .receive_reflection(&serde_json::json!({
            "source_node": "../../evil",
            "report": {"insights": ["x"]},
        }))
        .expect("receive_reflection should succeed");

    // forge/ 下只有 reflections/（旧形态的逃逸文件会落在 forge/ 一级）。
    let forge = tmp.path().join("forge");
    let mut stray: Vec<String> = std::fs::read_dir(&forge)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter(|n| n != "reflections")
        .collect();
    stray.sort();
    assert!(
        stray.is_empty(),
        "source_node 路径逃逸必须被消毒拦截: {stray:?}"
    );

    // 文件落在 remote_dir 内、消毒名；`../../evil` 前缀 `.. /.. /` 共
    // 6 个非白名单字符，1:1 映射 = 6 个 `_` → `remote-______evil-*.json`。
    let remote = forge.join("reflections").join("remote");
    let names: Vec<String> = std::fs::read_dir(&remote)
        .unwrap()
        .flatten()
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .collect();
    assert_eq!(names.len(), 1, "实际: {names:?}");
    assert!(
        names[0].starts_with("remote-______evil-") && names[0].ends_with(".json"),
        "文件名 = 消毒段: {names:?}"
    );
}

// ============================================================
// BUG-20261229-013：redact 全量扫描（旧写法首现即停漏红第二形态）
// ============================================================

/// 两个不同合法 key 必须都被脱敏（旧写法只查首个 AKIA，第二个明文漏过）。
#[test]
fn redact_api_keys_second_distinct_key_redacted() {
    let content = "a=AKIAIOSFODNN7EXAMPLE b=AKIAI44EGERQCAEXAMP2E";
    let result = redact_api_keys(content);
    assert_eq!(
        result.matches("[REDACTED_AWS_KEY]").count(),
        2,
        "实际: {result}"
    );
}

/// 首个 AKIA 候选形态不完整时，后随合法 key 仍必须被脱敏（旧写法整体放弃）。
#[test]
fn redact_api_keys_invalid_first_still_redacts_later_valid() {
    let result = redact_api_keys("AKIA! AKIAIOSFODNN7EXAMPLE");
    assert_eq!(result, "AKIA! [REDACTED_AWS_KEY]", "实际: {result}");
}

/// 同段两个 Windows 路径全量脱敏（旧写法每前缀只处理首次出现）。
#[test]
fn redact_file_paths_multiple_occurrences_all_redacted() {
    let content = r#"a: C:\Users\alice\x.txt b: C:\Users\bob\y.log"#;
    let result = redact_file_paths(content);
    assert_eq!(
        result.matches("[REDACTED_PATH]").count(),
        2,
        "实际: {result}"
    );
    assert!(
        !result.contains("alice"),
        "第二个路径原文必须消失: {result}"
    );
}

/// 多 IP 全量脱敏 parity 钉（旧实现已全量；重写为单趟增量拼接后保持）。
#[test]
fn redact_private_ips_multiple_all_redacted() {
    let content = "a 192.168.1.100 b 10.0.0.5 c 172.16.9.9";
    let result = redact_private_ips(content);
    assert_eq!(result.matches("[IP]").count(), 3, "实际: {result}");
}
