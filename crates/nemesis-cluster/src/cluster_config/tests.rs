use super::*;

/// 失败注入助手：唯一临时名升级后，旧「预建固定名 `.tmp` 目录
/// 阻塞临时文件」的注入面不复存在（正是升级目标之一），改用平台确定的
/// 「替换失败」注入——
/// - unix：父目录置只读 → 临时文件创建失败（EACCES）
/// - Windows：目标文件置只读属性 → rename(REPLACE_EXISTING) 被拒
///
/// 前提：`dest` 已存在且可读。返回 Drop guard 自动恢复权限。
#[cfg(any(unix, windows))]
struct RestorePermsGuard {
    #[cfg(unix)]
    parent: std::path::PathBuf,
    #[cfg(windows)]
    dest: std::path::PathBuf,
}

#[cfg(any(unix, windows))]
impl Drop for RestorePermsGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.parent, std::fs::Permissions::from_mode(0o755));
        }
        #[cfg(windows)]
        {
            if let Ok(meta) = std::fs::metadata(&self.dest) {
                let mut perm = meta.permissions();
                perm.set_readonly(false);
                let _ = std::fs::set_permissions(&self.dest, perm);
            }
        }
    }
}

#[cfg(any(unix, windows))]
fn block_atomic_replace(dest: &std::path::Path) -> Option<RestorePermsGuard> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let parent = dest.parent().unwrap().to_path_buf();
        let mut perm = std::fs::metadata(&parent).unwrap().permissions();
        perm.set_mode(0o555);
        std::fs::set_permissions(&parent, perm).unwrap();
        // 环境探针（trivial probe）：root 语境（CAP_DAC_OVERRIDE）不受 0o555
        // 限制，写失败注入无法生效——诚实跳过而非假红；权限就地恢复。
        let probe = parent.join(".tmp-perm-probe");
        if std::fs::write(&probe, b"").is_ok() {
            let _ = std::fs::remove_file(&probe);
            let _ = std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755));
            return None;
        }
        Some(RestorePermsGuard { parent })
    }
    #[cfg(windows)]
    {
        let mut perm = std::fs::metadata(dest).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(dest, perm).unwrap();
        Some(RestorePermsGuard {
            dest: dest.to_path_buf(),
        })
    }
}

/// 目录内不应残留任何 `.tmp-` 前缀的临时文件（helper 唯一临时名前缀）。
#[cfg(any(unix, windows))]
fn assert_no_tmp_leftovers(dir: &std::path::Path, what: &str) {
    let leftovers: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().starts_with(".tmp-"))
        .collect();
    assert!(leftovers.is_empty(), "{what}: {leftovers:?}");
}

#[test]
fn test_static_config_roundtrip() {
    // StaticConfig only carries [node]; peers are written via append_peer_to_file.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    let config = StaticConfig {
        node: NodeInfo {
            id: "node-001".into(),
            name: "Test Bot".into(),
            address: "0.0.0.0:21949".into(),
            role: "worker".into(),
            category: "development".into(),
            tags: vec!["test".into()],
            professions: Vec::new(),
            tier: None,
            runtime_backend: None,
            capabilities: Vec::new(),
            iroh_id: None,
            pubkey: None,
            security_level: None,
        },
    };

    save_static_config(&path, &config).unwrap();
    assert!(path.exists());

    let loaded = load_static_config(&path).unwrap();
    assert_eq!(loaded.node.id, "node-001");
    assert_eq!(loaded.node.name, "Test Bot");
}

#[test]
fn test_dynamic_state_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.toml");

    let state = DynamicState {
        discovered: vec![PeerConfig {
            id: "discovered-001".into(),
            name: "Found Bot".into(),
            address: "10.0.0.2:21949".into(),
            ..PeerConfig::default()
        }],
        last_sync: "2026-04-29T00:00:00Z".into(),
    };

    save_dynamic_state(&path, &state).unwrap();
    let loaded = load_dynamic_state(&path).unwrap();
    assert_eq!(loaded.discovered.len(), 1);
    assert_eq!(loaded.discovered[0].id, "discovered-001");
}

#[test]
fn test_load_static_config_not_found() {
    let result = load_static_config(Path::new("/nonexistent/peers.toml"));
    assert!(result.is_err());
}

#[test]
fn test_load_dynamic_state_not_found_returns_default() {
    let result = load_dynamic_state(Path::new("/nonexistent/state.toml"));
    assert!(result.is_ok());
    let state = result.unwrap();
    assert!(state.discovered.is_empty());
}

#[test]
fn test_create_static_config() {
    let config = create_static_config("node-123", "Test Bot", "0.0.0.0:9000");
    assert_eq!(config.node.id, "node-123");
    assert_eq!(config.node.name, "Test Bot");
}

#[test]
fn test_load_or_create_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    // First call: file doesn't exist -> creates default (but doesn't save)
    let config = load_or_create_config(&path, "node-xyz");
    assert_eq!(config.node.id, "node-xyz");

    // Manually save it
    save_static_config(&path, &config).unwrap();

    // Second call: file exists -> loads it
    let loaded = load_or_create_config(&path, "different-id");
    assert_eq!(loaded.node.id, "node-xyz");
}

#[test]
fn test_peer_status_default() {
    let status = PeerStatus::default();
    assert_eq!(status.state, "unknown");
    assert_eq!(status.tasks_completed, 0);
}

#[test]
fn test_toml_serialization_format() {
    let config = create_static_config("node-1", "Bot 1", "0.0.0.0:21949");
    let toml_str = toml::to_string_pretty(&config).unwrap();
    // peers.toml should only contain [node] section (no [cluster], no peers field)
    assert!(!toml_str.contains("[cluster]"));
    assert!(toml_str.contains("[node]"));
    assert!(!toml_str.contains("peers")); // peers field removed from StaticConfig
}

// -- Additional tests: cluster config validation, role defaults --

#[test]
fn test_static_config_default_values() {
    let node = NodeInfo::default();
    let config = StaticConfig { node: node.clone() };
    assert!(config.node.id.is_empty());
    assert_eq!(config.node.role, "worker");
    assert_eq!(config.node.category, "general");
}

#[test]
fn test_peer_config_default() {
    let peer = PeerConfig::default();
    assert_eq!(peer.priority, 1);
    assert!(peer.enabled);
    assert_eq!(peer.rpc_port, 0);
    assert_eq!(peer.status.state, "unknown");
    assert_eq!(peer.status.success_rate, 0.0);
}

#[test]
fn test_dynamic_state_default() {
    let state = DynamicState::default();
    assert!(state.discovered.is_empty());
    assert!(!state.last_sync.is_empty());
}

#[test]
fn test_node_info_default_role_is_worker() {
    let node = NodeInfo::default();
    assert_eq!(node.role, "worker");
}

#[test]
fn test_peer_config_basic() {
    // PeerConfig no longer has tags/capabilities (dead fields removed).
    // Capabilities for remote nodes come from UDP discovery broadcasts.
    let peer = PeerConfig {
        id: "p1".into(),
        name: "TaggedPeer".into(),
        address: "10.0.0.1:21949".into(),
        role: "worker".into(),
        category: "development".into(),
        ..PeerConfig::default()
    };
    assert_eq!(peer.id, "p1");
    assert_eq!(peer.name, "TaggedPeer");
    assert_eq!(peer.role, "worker");
    assert_eq!(peer.category, "development");
}

// -- Additional tests: invalid TOML, directory creation, atomic write edge cases --

#[test]
fn test_load_static_config_invalid_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bad_peers.toml");
    std::fs::write(&path, "this is [not valid {{{{toml").unwrap();

    let result = load_static_config(&path);
    assert!(
        result.is_err(),
        "expected error for invalid TOML, got {:?}",
        result
    );
}

#[test]
fn test_load_dynamic_state_invalid_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.toml");
    std::fs::write(&path, "broken [toml {{ }} ][").unwrap();

    let result = load_dynamic_state(&path);
    assert!(
        result.is_err(),
        "expected error for invalid TOML, got {:?}",
        result
    );
}

#[test]
fn test_save_static_config_creates_directory() {
    let dir = tempfile::tempdir().unwrap();
    // Use a path where the parent directory doesn't exist yet
    let path = dir.path().join("subdir/nested/peers.toml");

    let config = create_static_config("node-mkdir", "DirTest", "0.0.0.0:9000");
    save_static_config(&path, &config).unwrap();

    assert!(path.exists());
    let loaded = load_static_config(&path).unwrap();
    assert_eq!(loaded.node.id, "node-mkdir");
    assert_eq!(loaded.node.name, "DirTest");
}

#[test]
fn test_save_dynamic_state_creates_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep/nested/dir/state.toml");

    let state = DynamicState::default();
    save_dynamic_state(&path, &state).unwrap();

    assert!(path.exists());
    let loaded = load_dynamic_state(&path).unwrap();
    assert!(loaded.discovered.is_empty());
}

#[test]
fn test_atomic_write_rename_failure() {
    // Write to a path with a null byte which is invalid on both Windows and Unix.
    let dir = tempfile::tempdir().unwrap();
    let invalid_path = dir.path().join("bad\0file.toml");
    let config = create_static_config("node-fail", "FailTest", "0.0.0.0:9000");
    let result = save_static_config(&invalid_path, &config);
    assert!(
        result.is_err(),
        "expected error for invalid path, got {:?}",
        result
    );
}

#[test]
fn test_atomic_write_cleanup_on_failure() {
    // Verify that the.tmp file is cleaned up when rename fails.
    // We test this indirectly: save to a valid path first, then verify no leftover.tmp
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cleanup.toml");

    let config = create_static_config("node-clean", "CleanupTest", "0.0.0.0:9000");
    save_static_config(&path, &config).unwrap();

    // After successful save, no tmp file should remain（helper 唯一临时名
    // 前缀 `.tmp-`——固定名 `.toml.tmp` 已随退役）
    assert_no_tmp_leftovers(dir.path(), "no tmp file should have been left after save");
    assert!(path.exists());
}

// -- New tests for append_peer_to_file (canonical peers write path) --

#[test]
fn test_append_peer_to_file_creates_new() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    // File does not exist; append_peer_to_file should create it.
    append_peer_to_file(&path, "Node-B", "127.0.0.1:11950", "worker", "general", 0).unwrap();

    assert!(path.exists());
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(
        content.contains("[peers.Node-B]"),
        "content was: {}",
        content
    );
    assert!(content.contains("address = \"127.0.0.1:11950\""));
}

#[test]
fn test_append_peer_to_file_preserves_node_section() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    // Start with a StaticConfig containing [node]
    let initial = StaticConfig {
        node: NodeInfo {
            id: "node-A".into(),
            name: "Node A".into(),
            ..NodeInfo::default()
        },
    };
    save_static_config(&path, &initial).unwrap();

    // Now append a peer
    append_peer_to_file(&path, "Node-B", "127.0.0.1:11950", "worker", "general", 0).unwrap();

    // Verify [node] is preserved and [peers.Node-B] was added
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("[node]"));
    assert!(content.contains("id = \"node-A\""));
    assert!(content.contains("[peers.Node-B]"));

    // Verify StaticConfig can still be loaded (peers section ignored)
    let reloaded = load_static_config(&path).unwrap();
    assert_eq!(reloaded.node.id, "node-A");
}

#[test]
fn test_append_peer_to_file_appends_multiple() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    append_peer_to_file(&path, "Node-B", "127.0.0.1:11950", "worker", "general", 0).unwrap();
    append_peer_to_file(&path, "Node-C", "127.0.0.1:11951", "worker", "general", 0).unwrap();
    append_peer_to_file(&path, "Node-D", "127.0.0.1:11952", "worker", "general", 0).unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("[peers.Node-B]"));
    assert!(content.contains("[peers.Node-C]"));
    assert!(content.contains("[peers.Node-D]"));
}

#[test]
fn test_append_peer_overwrite_preserves_extras() {
    // 四审 #6：覆盖路径保留扩展字段——operator 手写的
    // professions/tier/tags 不得被五字段 persist 冲掉（静态条目职能/档位
    // 声明被一次 nodes.ping 抹掉的根修；缺失补齐式保留=PeerConfig 加新字
    // 段时写入面自动跟上）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    std::fs::write(
        &path,
        "[peers.real-x]\n\
         address = \"192.168.1.10:9149\"\n\
         name = \"X\"\n\
         role = \"worker\"\n\
         category = \"development\"\n\
         professions = [\"dev:cpp\", \"test-whitebox\"]\n\
         tier = \"big\"\n\
         tags = [\"gpu\"]\n",
    )
    .unwrap();

    append_peer_to_file_with_name(
        &path,
        "real-x",
        "10.103.1.5:19149",
        "coordinator",
        "general",
        Some("X2"),
        19149,
    )
    .unwrap();

    let doc = std::fs::read_to_string(&path)
        .unwrap()
        .parse::<toml::Value>()
        .unwrap();
    let entry = &doc["peers"]["real-x"];
    // 五字段刷新为本次调用的权威值
    assert_eq!(entry["address"].as_str().unwrap(), "10.103.1.5:19149");
    assert_eq!(entry["role"].as_str().unwrap(), "coordinator");
    assert_eq!(entry["category"].as_str().unwrap(), "general");
    assert_eq!(entry["name"].as_str().unwrap(), "X2");
    assert_eq!(entry["rpc_port"].as_integer().unwrap(), 19149);
    // 扩展字段原样保留
    assert_eq!(entry["professions"].as_array().unwrap().len(), 2);
    assert_eq!(entry["tier"].as_str().unwrap(), "big");
    assert_eq!(entry["tags"].as_array().unwrap().len(), 1);
}

#[test]
fn test_append_peer_zero_rpc_port_preserves_explicit_port() {
    // 六审 #6 子物种：build_peer_entry_table 对 rpc_port=0
    // **不写键**（`if rpc_port > 0`），缺失补齐式必须把旧显式端口补回来
    // ——非标准 udp/rpc 配对（9149/29149）手写条目经一次 rpc_port=0 的
    // persist 就不能丢端口（丢了重启后 loader 回落 udp+10000 派生=猜错）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    std::fs::write(
        &path,
        "[peers.hand-x]\n\
         address = \"192.168.1.10:9149\"\n\
         name = \"X\"\n\
         role = \"worker\"\n\
         category = \"development\"\n\
         rpc_port = 29149\n",
    )
    .unwrap();

    // 消费方不知 rpc_port 时传 0（如某些 persist 路径只知 UDP 地址）
    append_peer_to_file_with_name(
        &path,
        "hand-x",
        "192.168.1.10:9149",
        "worker",
        "development",
        Some("X"),
        0,
    )
    .unwrap();

    let doc = std::fs::read_to_string(&path)
        .unwrap()
        .parse::<toml::Value>()
        .unwrap();
    let entry = &doc["peers"]["hand-x"];
    assert_eq!(entry["rpc_port"].as_integer().unwrap(), 29149);
    assert_eq!(entry["address"].as_str().unwrap(), "192.168.1.10:9149");
}

#[test]
fn test_append_peer_to_file_corrupt_preserves_file() {
    // BUG-20261204-051：corrupt（TOML 语法错）时诚实报错且原文件字节不动
    // ——旧实现回落空表写回，把 [node] 段与手编 peers 整体抹掉。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    let original = "[node]\n\
                    id = \"local-node-001\"\n\n\
                    this is [not valid {{{{toml\n";
    std::fs::write(&path, original).unwrap();

    let result = append_peer_to_file(&path, "Node-X", "10.0.0.5:11950", "worker", "general", 0);
    assert!(result.is_err(), "corrupt peers.toml must fail honestly");

    let content = std::fs::read_to_string(&path).unwrap();
    assert_eq!(content, original, "corrupt peers.toml must not be touched");
}

#[test]
fn test_append_peer_to_file_with_bom_preserves_node_section() {
    // BUG-20261204-051 同族：带 BOM 的 peers.toml（记事本保存形态）追加时
    // [node] 段与既有 peers 必须保留（读取走 BOM 剥除门面）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    let mut original = String::new();
    original.push('\u{FEFF}');
    original.push_str(
        "[node]\n\
         id = \"local-node-001\"\n\n\
         [peers.Node-A]\n\
         address = \"10.0.0.1:11950\"\n\
         role = \"worker\"\n",
    );
    std::fs::write(&path, &original).unwrap();

    append_peer_to_file(&path, "Node-B", "10.0.0.2:11951", "worker", "general", 0).unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("[node]"), "content was: {}", content);
    assert!(
        content.contains("local-node-001"),
        "content was: {}",
        content
    );
    assert!(
        content.contains("[peers.Node-A]"),
        "content was: {}",
        content
    );
    assert!(
        content.contains("[peers.Node-B]"),
        "content was: {}",
        content
    );
}

#[test]
fn test_append_peer_to_file_duplicate_warns_and_overwrites() {
    // Adding the same peer_id twice should not panic; it should overwrite
    // the existing entry. (A tracing::warn! is emitted but we don't assert
    // log output here — we just verify no panic and content is updated.)
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    append_peer_to_file(&path, "Node-Dup", "10.0.0.1:11950", "worker", "general", 0).unwrap();
    // Overwrite with different address
    append_peer_to_file(&path, "Node-Dup", "10.0.0.2:11951", "manager", "ml", 0).unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    // Should have only ONE [peers.Node-Dup] section
    assert_eq!(
        content.matches("[peers.Node-Dup]").count(),
        1,
        "expected single peer entry, content was: {}",
        content
    );
    // Should reflect the updated values
    assert!(content.contains("10.0.0.2:11951"));
    assert!(content.contains("manager"));
    assert!(content.contains("ml"));
    // Old values should NOT be present
    assert!(!content.contains("10.0.0.1:11950"));
}

#[test]
fn test_sanitize_peer_key() {
    // Only `.` and `:` are replaced. `-` and `_` are preserved (TOML v1.0.0
    // allows A-Za-z0-9_- in bare keys).
    assert_eq!(sanitize_peer_key("Node-A"), "Node-A"); // dash preserved
    assert_eq!(sanitize_peer_key("Node_A"), "Node_A"); // underscore preserved
    assert_eq!(sanitize_peer_key("node.example.com"), "node_example_com"); // dots replaced
    assert_eq!(sanitize_peer_key("host:1234"), "host_1234"); // colon replaced
    assert_eq!(sanitize_peer_key("Mixed-Case.Host:9"), "Mixed-Case_Host_9"); // mixed: dash preserved, dot/colon replaced
}

#[test]
fn test_sanitize_peer_key_dash_preserved() {
    // Regression test: previously sanitize replaced `-` with `_`, which made
    // the mapping non-reversible (gateway.rs reversed `_` to `-`, breaking
    // peer IDs that originally contained `_`). Now both are preserved.
    assert_eq!(sanitize_peer_key("a-b-c"), "a-b-c");
}

#[test]
fn test_sanitize_peer_key_underscore_preserved() {
    assert_eq!(sanitize_peer_key("a_b_c"), "a_b_c");
}

// -- ensure_node_id tests (phase 1: local ID persistence) --

#[test]
fn test_ensure_node_id_creates_file_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    // File doesn't exist → should create with [node].id
    let modified = ensure_node_id(&path, "node-host-abc123").unwrap();
    assert!(modified, "should report file was modified");

    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("[node]"));
    assert!(content.contains("id = \"node-host-abc123\""));
}

#[test]
fn test_ensure_node_id_writes_when_id_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    // Pre-create a file with empty id
    std::fs::write(&path, "[node]\nid = \"\"\nname = \"Bot\"\n").unwrap();

    let modified = ensure_node_id(&path, "node-host-def456").unwrap();
    assert!(modified);

    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("id = \"node-host-def456\""));
    // Other fields preserved
    assert!(content.contains("name = \"Bot\""));
}

#[test]
fn test_ensure_node_id_noop_when_id_already_set() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    // Pre-create with user-set ID
    let original = "[node]\nid = \"user-custom-id\"\nname = \"MyBot\"\n";
    std::fs::write(&path, original).unwrap();

    let modified = ensure_node_id(&path, "node-auto-generated").unwrap();
    assert!(!modified, "should NOT modify when user already set an id");

    let content = std::fs::read_to_string(&path).unwrap();
    // User's id should be preserved (not overwritten by auto-generated)
    assert!(content.contains("id = \"user-custom-id\""));
    assert!(!content.contains("node-auto-generated"));
}

#[test]
fn test_ensure_node_id_preserves_peers_subtables() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    // Pre-create with empty [node].id AND a [peers.X] subtable
    let original = r#"[node]
id = ""
name = "Bot"

[peers.friend]
address = "10.0.0.5:11950"
role = "worker"
"#;
    std::fs::write(&path, original).unwrap();

    let modified = ensure_node_id(&path, "node-auto-xyz").unwrap();
    assert!(modified);

    let content = std::fs::read_to_string(&path).unwrap();
    // [node].id written
    assert!(content.contains("id = \"node-auto-xyz\""));
    // [peers.friend] preserved (NOT lost)
    assert!(content.contains("[peers.friend]"));
    assert!(content.contains("10.0.0.5:11950"));
}

#[test]
fn test_ensure_node_id_creates_parent_dir() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("deep/nested/peers.toml");

    let modified = ensure_node_id(&path, "node-host-789").unwrap();
    assert!(modified);
    assert!(path.exists());
}

#[test]
fn test_ensure_node_id_handles_corrupt_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    // Corrupt TOML → ensure_node_id should fall back to fresh table
    std::fs::write(&path, "this is [not valid {{{{toml").unwrap();

    let modified = ensure_node_id(&path, "node-host-recovery").unwrap();
    assert!(modified, "should recover from corrupt file");

    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("id = \"node-host-recovery\""));
}

#[test]
fn test_remove_peer_from_file_removes_target_preserves_others() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    append_peer_to_file(&path, "node-a", "10.0.0.1:9000", "worker", "dev", 0).unwrap();
    append_peer_to_file(&path, "node-b", "10.0.0.2:9000", "worker", "dev", 0).unwrap();
    append_peer_to_file(&path, "node-c", "10.0.0.3:9000", "worker", "dev", 0).unwrap();

    remove_peer_from_file(&path, "node-b").unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("node-a"));
    assert!(!content.contains("node-b"), "removed peer must be gone");
    assert!(content.contains("node-c"));
}

#[test]
fn test_remove_peer_from_file_idempotent_when_missing() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    // File does not exist — should be a no-op Ok.
    remove_peer_from_file(&path, "ghost").unwrap();

    append_peer_to_file(&path, "node-a", "10.0.0.1:9000", "worker", "dev", 0).unwrap();
    // Removing a peer that was never added — Ok, file unchanged for that key.
    remove_peer_from_file(&path, "ghost").unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    assert!(content.contains("node-a"), "unrelated peer must remain");
}

#[test]
fn test_remove_peer_from_file_preserves_node_section() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    // Seed [node] via ensure_node_id, then add a peer.
    ensure_node_id(&path, "this-node").unwrap();
    append_peer_to_file(&path, "node-a", "10.0.0.1:9000", "worker", "dev", 0).unwrap();

    remove_peer_from_file(&path, "node-a").unwrap();

    let content = std::fs::read_to_string(&path).unwrap();
    assert!(
        content.contains("id = \"this-node\""),
        "[node] section must survive peer removal"
    );
    assert!(!content.contains("node-a"));
}

#[test]
fn test_remove_peer_from_file_handles_corrupt_toml() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    std::fs::write(&path, "this is [not valid {{{{toml").unwrap();

    // Corrupt TOML → must not propagate the parse error; warn-and-return-Ok
    // matches append_peer_to_file's behavior.
    let result = remove_peer_from_file(&path, "node-a");
    assert!(result.is_ok(), "corrupt peers.toml must not error");
}

// ============================================================
// coverage batch: I/O error arms (path-as-directory read
// failures, parent-as-file create_dir_all failures, atomic
// write tmp-block / rename-failure cleanup), legacy [[peers]]
// array replacement, no-[peers]-table early Ok.
// ============================================================

#[test]
fn test_w3b_load_read_errors_when_path_is_directory() {
    let dir = tempfile::tempdir().unwrap();
    let as_dir = dir.path().join("peers.toml");
    std::fs::create_dir_all(&as_dir).unwrap();

    // exists() is true but read_to_string fails → Io error
    assert!(load_static_config(&as_dir).is_err());

    let state_dir = dir.path().join("state.toml");
    std::fs::create_dir_all(&state_dir).unwrap();
    assert!(load_dynamic_state(&state_dir).is_err());
}

#[test]
fn test_w3b_save_create_parent_fails_when_parent_is_file() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"i am a file").unwrap();

    // Parent path is occupied by a regular file → create_dir_all fails
    let config = create_static_config("node-x", "X", "0.0.0.0:9000");
    let r1 = save_static_config(&blocker.join("peers.toml"), &config);
    assert!(
        r1.is_err(),
        "save_static_config must fail when parent is a file"
    );

    let r2 = save_dynamic_state(&blocker.join("state.toml"), &DynamicState::default());
    assert!(
        r2.is_err(),
        "save_dynamic_state must fail when parent is a file"
    );
}

#[test]
fn test_w3b_ensure_node_id_error_paths() {
    // 1. Parent occupied by a file → create_dir_all fails
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"file").unwrap();
    assert!(ensure_node_id(&blocker.join("peers.toml"), "id-1").is_err());

    // 2. peers.toml is a DIRECTORY → read_to_string fails → Err
    let dir2 = tempfile::tempdir().unwrap();
    let as_dir = dir2.path().join("peers.toml");
    std::fs::create_dir_all(&as_dir).unwrap();
    assert!(ensure_node_id(&as_dir, "id-2").is_err());

    // 3.：写失败注入（旧：预建 peers.toml.tmp 目录阻塞固定临时名；
    //    唯一临时名后改平台注入）。文件带 [node] 但无 id → ensure 走到写路径。
    let dir3 = tempfile::tempdir().unwrap();
    let path = dir3.path().join("peers.toml");
    std::fs::write(&path, "[node]\nname = \"x\"\n").unwrap();
    // root 语境注入失效（探针 None）→ 诚实跳过。
    let Some(_guard) = block_atomic_replace(&path) else {
        return;
    };
    assert!(ensure_node_id(&path, "id-3").is_err());
}

#[test]
fn test_w3b_append_peer_error_paths_and_legacy_peers_array() {
    // 1. Parent occupied by a file → create_dir_all fails
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"file").unwrap();
    assert!(
        append_peer_to_file(
            &blocker.join("peers.toml"),
            "Node-B",
            "10.0.0.1:9000",
            "worker",
            "dev",
            0
        )
        .is_err()
    );

    // 2. peers.toml is a DIRECTORY → read_to_string fails → Err
    let dir2 = tempfile::tempdir().unwrap();
    let as_dir = dir2.path().join("peers.toml");
    std::fs::create_dir_all(&as_dir).unwrap();
    assert!(append_peer_to_file(&as_dir, "Node-B", "10.0.0.1:9000", "worker", "dev", 0).is_err());

    // 3.：写失败注入（平台注入，见 block_atomic_replace）→ Err，
    //    existing file untouched
    let dir3 = tempfile::tempdir().unwrap();
    let path = dir3.path().join("peers.toml");
    std::fs::write(&path, "[node]\nid = \"keep\"\n").unwrap();
    // root 语境注入失效（探针 None）→ 诚实跳过。
    let Some(_guard) = block_atomic_replace(&path) else {
        return;
    };
    assert!(append_peer_to_file(&path, "Node-B", "10.0.0.1:9000", "worker", "dev", 0).is_err());
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "[node]\nid = \"keep\"\n",
        "failed append must not touch the original file"
    );

    // 4. Legacy `[[peers]]` array-of-tables gets replaced with a fresh table
    let dir4 = tempfile::tempdir().unwrap();
    let legacy = dir4.path().join("peers.toml");
    std::fs::write(&legacy, "[[peers]]\nid = \"legacy-peer\"\n").unwrap();
    append_peer_to_file(&legacy, "Node-B", "10.0.0.2:9000", "worker", "dev", 0).unwrap();
    let content = std::fs::read_to_string(&legacy).unwrap();
    assert!(
        content.contains("[peers.Node-B]"),
        "new peer must land in the replaced table: {}",
        content
    );
    assert!(
        !content.contains("legacy-peer"),
        "legacy array contents must be dropped: {}",
        content
    );
}

#[test]
fn test_w3b_remove_peer_no_peers_table_and_error_paths() {
    // 1. File with [node] only (no [peers] table) → early Ok, file untouched
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    std::fs::write(&path, "[node]\nid = \"n1\"\n").unwrap();
    remove_peer_from_file(&path, "anyone").unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "[node]\nid = \"n1\"\n"
    );

    // 2. peers.toml is a DIRECTORY → read_to_string fails → Err
    let dir2 = tempfile::tempdir().unwrap();
    let as_dir = dir2.path().join("peers.toml");
    std::fs::create_dir_all(&as_dir).unwrap();
    assert!(remove_peer_from_file(&as_dir, "x").is_err());

    // 3.：写失败注入（平台注入）→ Err after successful removal
    let dir3 = tempfile::tempdir().unwrap();
    let path3 = dir3.path().join("peers.toml");
    append_peer_to_file(&path3, "victim", "10.0.0.1:9000", "worker", "dev", 0).unwrap();
    // root 语境注入失效（探针 None）→ 诚实跳过。
    let Some(_guard) = block_atomic_replace(&path3) else {
        return;
    };
    assert!(remove_peer_from_file(&path3, "victim").is_err());
}

#[test]
fn test_w3b_atomic_write_rename_failure_cleans_tmp() {
    // Destination is a directory → fs::write(tmp) succeeds, rename fails,
    // and the tmp file must be cleaned up on the way out.
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("peers.toml");
    std::fs::create_dir_all(&dest).unwrap();

    let config = create_static_config("node-rn", "RenameFail", "0.0.0.0:9000");
    let result = save_static_config(&dest, &config);
    assert!(result.is_err(), "rename onto a directory must fail");

    assert_no_tmp_leftovers(
        dir.path(),
        "tmp file must be cleaned up after rename failure",
    );
}

// ---------------------------------------------------------------------------
// 显式 rpc_port 往返（根修）
// ---------------------------------------------------------------------------

#[test]
fn test_append_peer_with_explicit_rpc_port_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    // pair 实测路径：rpc_port > 0 → 显式落盘
    append_peer_to_file(
        &path,
        "Node-B",
        "127.0.0.1:19411",
        "worker",
        "general",
        29412,
    )
    .unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(
        content.contains("rpc_port = 29412"),
        "explicit rpc_port must be written, content was: {}",
        content
    );

    // 装载端（resolve_peer_rpc_port 统一定义）：显式值优先于 udp+10000 推导
    let doc: toml::Value = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    let entry = &doc["peers"]["Node-B"];
    assert_eq!(
        resolve_peer_rpc_port(entry, 19411),
        29412,
        "explicit rpc_port must win over the udp+10000 convention"
    );
}

#[test]
fn test_append_peer_without_rpc_port_falls_back_to_convention() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    // Dashboard 手工路径：rpc_port = 0 → 不写字段，装载端回落约定推导
    append_peer_to_file(&path, "Node-C", "127.0.0.1:19411", "worker", "general", 0).unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    assert!(
        !content.contains("rpc_port"),
        "rpc_port=0 must not write the field, content was: {}",
        content
    );

    let doc: toml::Value = std::fs::read_to_string(&path).unwrap().parse().unwrap();
    let entry = &doc["peers"]["Node-C"];
    assert_eq!(
        resolve_peer_rpc_port(entry, 19411),
        29411,
        "missing field falls back to udp+10000"
    );
}

#[test]
fn test_resolve_peer_rpc_port_edge_cases() {
    // 非 table 条目 → 纯推导
    let scalar = toml::Value::Integer(42);
    assert_eq!(resolve_peer_rpc_port(&scalar, 19411), 29411);

    // udp_port = 0（地址无端口）→ 0（调用方按无 RPC 处理）
    let empty = toml::Value::Table(toml::value::Table::new());
    assert_eq!(resolve_peer_rpc_port(&empty, 0), 0);

    // 非法字段值：负数 / 0 / 超出 u16 → 忽略字段，走约定推导
    for bad in [-1i64, 0, (u16::MAX as i64) + 1] {
        let mut t = toml::value::Table::new();
        t.insert("rpc_port".into(), toml::Value::Integer(bad));
        let v = toml::Value::Table(t);
        assert_eq!(
            resolve_peer_rpc_port(&v, 19411),
            29411,
            "invalid rpc_port value {bad} must be ignored"
        );
    }

    // BUG-20261108-023 回归锁：udp+10000 约定域上界守卫。
    // 此前裸加法在 udp_port > 55535 时 release 静默回绕（60000→4464
    // 错连他方服务）/ debug panic——合法 u16 端口走约定推导必须诚实
    // 回落 0（未定，announce 推导臂接管），约定域内行为不变。
    let no_field = toml::Value::Table(toml::value::Table::new());
    // 边界内最大值：55535 + 10000 = 65535 恰好不溢出
    assert_eq!(resolve_peer_rpc_port(&no_field, 55535), 65535);
    // 越域：60000 裸加法会回绕成 4464，修复后诚实回落 0
    assert_eq!(resolve_peer_rpc_port(&no_field, 60000), 0);
    // u16 上界本身
    assert_eq!(resolve_peer_rpc_port(&no_field, u16::MAX), 0);
}

// -- load_peer_udp_endpoints（根修：异端口拓扑定向单播）--

#[test]
fn test_load_peer_udp_endpoints_collects_peer_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    std::fs::write(
        &path,
        r#"
[node]
id = "node-self"
name = "self"
address = ""
role = "coordinator"

[peers.node-b]
address = "127.0.0.1:19423"
name = "b"
rpc_port = 29423

[peers.node-a]
address = " 192.168.137.237:19422 "
name = "a"
rpc_port = 29422
"#,
    )
    .unwrap();

    let mut eps = load_peer_udp_endpoints(&path);
    eps.sort();
    assert_eq!(
        eps,
        vec![
            "127.0.0.1:19423".to_string(),
            "192.168.137.237:19422".to_string()
        ]
    );
}

#[test]
fn test_load_peer_udp_endpoints_missing_file_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nonexistent.toml");
    assert!(load_peer_udp_endpoints(&path).is_empty());
}

#[test]
fn test_load_peer_udp_endpoints_skips_empty_addresses() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    std::fs::write(
        &path,
        r#"
[node]
id = "node-self"

[peers.node-a]
address = ""
name = "a"
"#,
    )
    .unwrap();
    // 空 address 的 peer 被过滤，不产生垃圾端点
    assert!(load_peer_udp_endpoints(&path).is_empty());
}

// -- save_static_config peer-preserving（UAT-BUG-3 根修）--

#[test]
fn test_save_static_config_preserves_peers_section() {
    // 真机实证场景：pair 写入 [peers.*] 后，node.update_identity 改 [node]
    // → 旧实现整体序列化把 peers 全部抹掉（数据丢失）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    std::fs::write(
        &path,
        r#"
[node]
id = "node-self"
name = "old-name"
role = "worker"
category = "development"
tags = []

[peers.node-b]
address = "127.0.0.1:19423"
name = "b"
rpc_port = 29423

[peers.node-a]
address = "192.168.137.237:19422"
name = "a"
rpc_port = 29422
"#,
    )
    .unwrap();

    let updated = StaticConfig {
        node: NodeInfo {
            id: "node-self".into(),
            name: "new-name".into(),
            address: String::new(),
            role: "worker".into(),
            category: "qa".into(),
            tags: vec!["u1".into()],
            professions: Vec::new(),
            tier: None,
            runtime_backend: None,
            capabilities: Vec::new(),
            iroh_id: None,
            pubkey: None,
            security_level: None,
        },
    };
    save_static_config(&path, &updated).unwrap();

    // [node] 更新到位
    let loaded = load_static_config(&path).unwrap();
    assert_eq!(loaded.node.name, "new-name");
    assert_eq!(loaded.node.category, "qa");

    // [peers.*] 原样保留（load_peer_udp_endpoints 依旧拿得到端点）
    let eps = load_peer_udp_endpoints(&path);
    assert_eq!(eps.len(), 2, "peers section must survive identity edit");
}

#[test]
fn test_save_static_config_fresh_file_still_serializes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    let config = create_static_config("node-1", "Bot One", "0.0.0.0:21949");
    save_static_config(&path, &config).unwrap();
    let loaded = load_static_config(&path).unwrap();
    assert_eq!(loaded.node.id, "node-1");
    assert_eq!(loaded.node.name, "Bot One");
}

#[test]
fn test_save_static_config_invalid_existing_file_overwrites() {
    // 旧文件不可解析 → 无法保 peers，诚实整体重写（不炸）
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    std::fs::write(&path, "not [valid {{{ toml").unwrap();
    let config = create_static_config("node-1", "Bot", "");
    save_static_config(&path, &config).unwrap();
    let loaded = load_static_config(&path).unwrap();
    assert_eq!(loaded.node.id, "node-1");
}

/// 职能字段随 [[discovered]] / [peers.X] 表往返保留；旧 state.toml
/// 缺字段时 serde default 兜底（空职能 + None 档位）。
#[test]
fn peer_config_professions_roundtrip_and_legacy_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.toml");
    let mut state = DynamicState::default();
    let mut pc = PeerConfig::default();
    pc.id = "peer-prof".into();
    pc.name = "ProfPeer".into();
    pc.address = "10.0.0.5:9000".into();
    pc.professions = vec!["dev:cpp".into(), "test-blackbox".into()];
    pc.tier = Some("big".into());
    state.discovered.push(pc);
    save_dynamic_state(&path, &state).unwrap();

    let loaded = load_dynamic_state(&path).unwrap();
    let peer = loaded
        .discovered
        .iter()
        .find(|p| p.id == "peer-prof")
        .unwrap();
    assert_eq!(peer.professions, vec!["dev:cpp", "test-blackbox"]);
    assert_eq!(peer.tier.as_deref(), Some("big"));

    // 旧 state.toml（手写，无 professions/tier 键）→ default 兜底
    let legacy = "[[discovered]]\nid = \"old\"\nname = \"Old\"\naddress = \"10.0.0.6:9000\"\n";
    let legacy_path = dir.path().join("legacy_state.toml");
    std::fs::write(&legacy_path, legacy).unwrap();
    let loaded = load_dynamic_state(&legacy_path).unwrap();
    let old = loaded.discovered.iter().find(|p| p.id == "old").unwrap();
    assert!(old.professions.is_empty());
    assert_eq!(old.tier, None);
}

// ---------------------------------------------------------------------------
// peers.toml 写串行锁并发回归钉（横扫四期）：peers.toml 的写者
// 家族（append / remove / save_static_config 经 web update_peers_node）此前
// 只有 [node] 段进锁——append/remove 的读→改→写快照不互斥，并发身份写回会
// 冲掉刚落的 [peers.X]。现在 append/remove 在函数内取 config_write_lock。
// ---------------------------------------------------------------------------

#[test]
fn concurrent_appends_all_peers_survive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");

    std::thread::scope(|s| {
        for i in 0..6 {
            let path = path.clone();
            s.spawn(move || {
                append_peer_to_file(
                    &path,
                    &format!("node-{i}"),
                    "127.0.0.1:11949",
                    "worker",
                    "dev",
                    0,
                )
                .expect("append ok");
            });
        }
    });

    let loaded = load_static_config(&path).unwrap();
    for i in 0..6 {
        let key = format!("node-{i}");
        assert!(
            peers_from_doc(&path).contains(&key),
            "并发 append 丢失 peer {key}"
        );
    }
    let _ = loaded;
}

/// 便捷读：直接解析文档拿 [peers.X] 键集（测试专用，不依赖装载端过滤）。
fn peers_from_doc(path: &std::path::Path) -> Vec<String> {
    let content = std::fs::read_to_string(path).unwrap_or_default();
    content
        .parse::<toml::Value>()
        .ok()
        .and_then(|doc| doc.get("peers").and_then(|v| v.as_table()).cloned())
        .map(|t| t.keys().cloned().collect())
        .unwrap_or_default()
}

#[test]
fn identity_write_with_lock_does_not_clobber_concurrent_append() {
    // B 线程持 config_write_lock 做 [node] 身份写（web update_peers_node
    // 的锁内形态）；A 线程并发 append（锁内等 B 释放）——两者串行后
    // [node] 新身份与 [peers.X] 都必须存活。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    // 种子文件：先有一个默认 node 段，让两条路径都走「已存在文件」分支。
    save_static_config(
        &path,
        &StaticConfig {
            node: NodeInfo {
                id: "self".into(),
                name: "Self".into(),
                role: "worker".into(),
                category: "dev".into(),
                ..Default::default()
            },
        },
    )
    .unwrap();

    std::thread::scope(|s| {
        let pa = path.clone();
        s.spawn(move || {
            append_peer_to_file(&pa, "node-x", "127.0.0.1:11949", "worker", "dev", 0)
                .expect("append ok");
        });
        let pb = path.clone();
        s.spawn(move || {
            let _g = nemesis_config::config_write_lock();
            save_static_config(
                &pb,
                &StaticConfig {
                    node: NodeInfo {
                        id: "self".into(),
                        name: "Renamed".into(),
                        role: "manager".into(),
                        category: "dev".into(),
                        ..Default::default()
                    },
                },
            )
            .expect("identity write ok");
        });
    });

    // 身份写存活（peer-preserving）。
    let node = load_static_config(&path).unwrap().node;
    assert_eq!(node.name, "Renamed");
    // append 存活（锁缺席时 B 的旧快照写回会把 node-x 冲掉）。
    let peers = peers_from_doc(&path);
    assert!(
        peers.iter().any(|k| k == "node-x"),
        "并发身份写回不得冲掉 append 的 peer，实际 peers: {peers:?}"
    );
}

/// 批 ③ 数据面：peers.toml `[node].capabilities`
/// 环境能力自报段——解析 + save/load round-trip + 缺段 = 空（serde default）。
#[test]
fn test_node_capabilities_roundtrip_and_default() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("peers.toml");
    std::fs::write(
        &path,
        "[node]\nid = \"node-cap\"\nname = \"Cap Node\"\nrole = \"worker\"\n\
         capabilities = [\"browser\", \"chrome\", \"firefox\"]\n",
    )
    .unwrap();
    let loaded = load_static_config(&path).unwrap();
    assert_eq!(
        loaded.node.capabilities,
        vec!["browser", "chrome", "firefox"]
    );

    // round-trip：save → load 保留
    let p2 = dir.path().join("peers2.toml");
    save_static_config(&p2, &loaded).unwrap();
    let reloaded = load_static_config(&p2).unwrap();
    assert_eq!(
        reloaded.node.capabilities,
        vec!["browser", "chrome", "firefox"]
    );

    // 缺段 = 空（旧 peers.toml 兼容）
    let p3 = dir.path().join("peers3.toml");
    std::fs::write(&p3, "[node]\nid = \"x\"\nname = \"y\"\n").unwrap();
    let bare = load_static_config(&p3).unwrap();
    assert!(bare.node.capabilities.is_empty());
}

// --：节点身份字符集闸（wire 复合键协议保真）---------------

#[test]
fn test_is_valid_node_identity_accepts_generated_forms() {
    // 生成形态：node-{hostname}-{uuid}（hostname 转小写，可含下划线）
    assert!(is_valid_node_identity(
        "node-laptop-3f2a9c1e-8b4d-4c2a-9e1f-7a6b5d4c3b2a"
    ));
    assert!(is_valid_node_identity("node-my_host-abc123"));
    assert!(is_valid_node_identity("Node-A.01"));
    assert!(is_valid_node_identity("peer_1"));
    assert!(is_valid_node_identity("a")); // 单字符合法
    // trim 后非空即合法（入参允许首尾空白）
    assert!(is_valid_node_identity("  node-x  "));
}

#[test]
fn test_is_valid_node_identity_rejects_delimiter_and_bad_forms() {
    // `/` 切坏 session_key（cluster_rpc:{node}/{chat}）——跨节点会话串台
    assert!(!is_valid_node_identity("node/a"));
    assert!(!is_valid_node_identity("a/b/c"));
    // `:` 切坏 __ASYNC__ marker 与连接池键——续行恢复问错人
    assert!(!is_valid_node_identity("laptop:1"));
    assert!(!is_valid_node_identity("host:21949"));
    // 空白/控制字符
    assert!(!is_valid_node_identity("node x"));
    assert!(!is_valid_node_identity("node\nx"));
    // 空 / 全空白 / 超长
    assert!(!is_valid_node_identity(""));
    assert!(!is_valid_node_identity("   "));
    assert!(!is_valid_node_identity(&"x".repeat(129)));
    // 边界：恰 128 合法
    assert!(is_valid_node_identity(&"x".repeat(128)));
}
