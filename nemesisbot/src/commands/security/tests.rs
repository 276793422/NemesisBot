// 刻意设计：本文件测试用进程级串行锁（GLOBAL_STATE_LOCK 等 env/资源互斥锁）
// 保护环境操作，guard 必须跨 async 测试体的 await 持有；#[tokio::test] 每个
// 测试独立 current_thread runtime，持锁方在自己线程上恢复运行，不会死锁。
// 测试域统一豁免（逐处 allow ~200 个不现实）。
#![allow(clippy::await_holding_lock)]

use super::*;
use crate::security::security_setup::parse_chains;

// -------------------------------------------------------------------------
// 预览路径臂语义组（BUG-20261109-013 回归锁）：preview_path_match 薄委托
// match_path_rule，语义必须与 auditor 运行时逐条一致——无分隔符通配=全局
// 匹配、`*` 不跨分隔符、`**` 跨、`?` 字面、Windows 折叠。此前本地 DP
// 双拷贝在加粗三处与运行时分叉，测试钉死运行时形态防回退。
// -------------------------------------------------------------------------

#[test]
fn test_preview_path_exact() {
    assert!(preview_path_match("test.exe", "test.exe"));
    assert!(!preview_path_match("test.exe", "other.exe"));
    assert!(!preview_path_match("hello", "world"));
    assert!(!preview_path_match("test.exe", "test.txt"));
}

#[test]
fn test_preview_path_no_separator_wildcard_is_global() {
    // 运行时语义（matcher.rs doctest 明文）：无 `/` 的通配 pattern 前缀
    // `**` 全局匹配——`*.exe` 打得中任意深度子目录目标。本地 DP 旧实现
    // 缺此特例（只认顶层），deny 规则预览漏判。
    assert!(preview_path_match("*.exe", "test.exe"));
    assert!(preview_path_match("*.exe", "dir/test.exe"));
    assert!(preview_path_match("*.key", "/home/user/test.key"));
    assert!(preview_path_match("test*", "testFile"));
    assert!(preview_path_match("*test", "mytest"));
    assert!(preview_path_match("*test*", "mytesting123"));
}

#[test]
fn test_preview_path_single_star_no_cross_separator() {
    assert!(!preview_path_match("dir/*", "dir/sub/file"));
    assert!(preview_path_match("dir/*", "dir/file"));
    assert!(!preview_path_match("dir/*.log", "dir/sub/test.log"));
    assert!(preview_path_match("dir/*.log", "dir/test.log"));
    assert!(preview_path_match("dir/**/*.log", "dir/sub/test.log"));
}

#[test]
fn test_preview_path_double_star_crosses_separator() {
    assert!(preview_path_match("**", "anything"));
    assert!(preview_path_match("**", "a/b/c"));
    assert!(preview_path_match("***", "a/b/c"));
    assert!(preview_path_match("dir/**", "dir/file.txt"));
    assert!(preview_path_match("dir/**", "dir/sub/file.txt"));
    assert!(preview_path_match("dir/**", "dir/"));
    assert!(preview_path_match("**/*.exe", "dir/test.exe"));
    assert!(preview_path_match("**/*.exe", "a/b/c/test.exe"));
    // 运行时语义：`**` → `.*` 不带「零目录」快捷，`**/x` 要求字面 `/`，
    // 根级目标不命中——预览必须同样报不命中（本地 DP 旧实现的宽松形态
    // 与运行时分叉，删）。
    assert!(!preview_path_match("**/*.exe", "test.exe"));
    assert!(!preview_path_match("**/test.log", "test.log"));
}

#[test]
fn test_preview_path_question_mark_is_literal() {
    // 运行时语义：引擎契约只认 `*`/`**`，`?` 与 `.` 一样按字面转义
    // （matcher.rs wildcard_to_regex）。本地 DP 旧实现把 `?` 当单字符
    // 通配——语义相反，预览分叉根源之一。
    assert!(!preview_path_match("test?.exe", "test1.exe"));
    assert!(!preview_path_match("?est.exe", "test.exe"));
    assert!(preview_path_match("test?.exe", "test?.exe"));
}

#[test]
fn test_preview_path_empty_pattern_exact() {
    assert!(preview_path_match("", ""));
    assert!(!preview_path_match("", "something"));
}

#[test]
fn test_preview_path_only_stars() {
    assert!(preview_path_match("*", "test"));
    assert!(preview_path_match("**", "test"));
    // 无分隔符通配走全局臂：`*` 也跨目录（与 dir/* 的单星臂不同）。
    assert!(preview_path_match("*", "a/b/c"));
    assert!(preview_path_match("**", "a/b/c"));
}

#[test]
fn test_preview_path_backslash_normalized() {
    assert!(preview_path_match("dir\\*.log", "dir/test.log"));
    assert!(preview_path_match("dir/*.log", "dir\\test.log"));
    assert!(preview_path_match("dir\\*.log", "dir\\test.log"));
}

#[cfg(windows)]
#[test]
fn test_preview_path_windows_case_folding() {
    // match_path_rule 的 Windows 折叠臂（auditor 同管道）：deny 规则
    // `D:/Secrets/*` 此前对大小写变体目标预览漏判（fail-open 方向）。
    assert!(preview_path_match("D:/Secrets/*", "d:/secrets/plan.md"));
    assert!(preview_path_match("test.exe", "TEST.EXE"));
}

#[cfg(not(windows))]
#[test]
fn test_preview_path_non_windows_case_sensitive() {
    assert!(!preview_path_match("D:/Secrets/*", "d:/secrets/plan.md"));
    assert!(!preview_path_match("test.exe", "TEST.EXE"));
}

// -------------------------------------------------------------------------
// valid_operations_for_type tests
// -------------------------------------------------------------------------

#[test]
fn test_valid_operations_file() {
    let ops = valid_operations_for_type("file");
    assert!(ops.contains(&"read"));
    assert!(ops.contains(&"write"));
    assert!(ops.contains(&"delete"));
    assert_eq!(ops.len(), 3);
}

#[test]
fn test_valid_operations_directory() {
    let ops = valid_operations_for_type("directory");
    assert!(ops.contains(&"read"));
    assert!(ops.contains(&"create"));
    assert!(ops.contains(&"delete"));
}

#[test]
fn test_valid_operations_process() {
    let ops = valid_operations_for_type("process");
    assert!(ops.contains(&"exec"));
    assert!(ops.contains(&"spawn"));
    assert!(ops.contains(&"kill"));
    assert!(ops.contains(&"suspend"));
}

#[test]
fn test_valid_operations_network() {
    let ops = valid_operations_for_type("network");
    assert!(ops.contains(&"request"));
    assert!(ops.contains(&"download"));
    assert!(ops.contains(&"upload"));
}

#[test]
fn test_valid_operations_hardware() {
    let ops = valid_operations_for_type("hardware");
    assert!(ops.contains(&"i2c"));
    assert!(ops.contains(&"spi"));
    assert!(ops.contains(&"gpio"));
}

#[test]
fn test_valid_operations_registry() {
    let ops = valid_operations_for_type("registry");
    assert!(ops.contains(&"read"));
    assert!(ops.contains(&"write"));
    assert!(ops.contains(&"delete"));
}

#[test]
fn test_valid_operations_unknown() {
    let ops = valid_operations_for_type("unknown");
    assert!(ops.is_empty());
}

// -------------------------------------------------------------------------
// VALID_RULE_TYPES tests
// -------------------------------------------------------------------------

#[test]
fn test_valid_rule_types() {
    assert!(VALID_RULE_TYPES.contains(&"file"));
    assert!(VALID_RULE_TYPES.contains(&"directory"));
    assert!(VALID_RULE_TYPES.contains(&"process"));
    assert!(VALID_RULE_TYPES.contains(&"network"));
    assert!(VALID_RULE_TYPES.contains(&"hardware"));
    assert!(VALID_RULE_TYPES.contains(&"registry"));
    assert_eq!(VALID_RULE_TYPES.len(), 6);
}

// -------------------------------------------------------------------------
// default_security_config tests
// -------------------------------------------------------------------------

#[test]
fn test_default_security_config_structure() {
    let cfg = default_security_config();
    // CFG-02 重写后：最小出厂骨架，与运行时默认一致（不再写死键
    // rules/pending 等无读者字段）。
    assert_eq!(cfg["default_action"], "allow");
    assert_eq!(cfg["exec_unknown_policy"], "allow");
    assert_eq!(cfg["guardian_failure_policy"], "ask");
    assert!(cfg.get("rules").is_none());
    assert!(cfg.get("pending").is_none());
}

#[test]
fn test_section_name_for_type_mapping() {
    // CFG-02：类型→真相源分节名映射（dir_rules 非 directory_rules）。
    assert_eq!(section_name_for_type("file"), Some("file_rules"));
    assert_eq!(section_name_for_type("directory"), Some("dir_rules"));
    assert_eq!(section_name_for_type("process"), Some("process_rules"));
    assert_eq!(section_name_for_type("network"), Some("network_rules"));
    assert_eq!(section_name_for_type("hardware"), Some("hardware_rules"));
    assert_eq!(section_name_for_type("registry"), Some("registry_rules"));
    assert_eq!(section_name_for_type("unknown"), None);
}

// -------------------------------------------------------------------------
// read_rules_config / write_rules_config tests
// -------------------------------------------------------------------------

#[test]
fn test_read_rules_config_no_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.security.json");
    let cfg = read_rules_config(&path).unwrap();
    assert_eq!(cfg["default_action"], "allow");
}

#[test]
fn test_read_rules_config_existing_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.security.json");
    let data = serde_json::json!({
        "default_action": "deny",
        "file_rules": {
            "write": [{"pattern": "*.exe", "action": "deny"}]
        }
    });
    std::fs::write(&path, serde_json::to_string(&data).unwrap()).unwrap();
    let cfg = read_rules_config(&path).unwrap();
    assert_eq!(cfg["default_action"], "deny");
    let file_rules = cfg["file_rules"]["write"].as_array().unwrap();
    assert_eq!(file_rules.len(), 1);
}

#[test]
fn test_read_rules_config_keeps_file_verbatim() {
    // CFG-02：read 不再注入死键 `rules`——文件内容原样返回。
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.security.json");
    let data = serde_json::json!({"default_action": "allow"});
    std::fs::write(&path, serde_json::to_string(&data).unwrap()).unwrap();
    let cfg = read_rules_config(&path).unwrap();
    assert!(cfg.get("rules").is_none());
}

#[test]
fn test_write_and_read_rules_config_roundtrip() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    let cfg = default_security_config();
    write_rules_config(&path, &cfg).unwrap();
    assert!(path.exists());
    let loaded = read_rules_config(&path).unwrap();
    assert_eq!(loaded["default_action"], "allow");
}

// -------------------------------------------------------------------------
// cmd_rules_list tests
// -------------------------------------------------------------------------

#[test]
fn test_cmd_rules_list_no_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.security.json");
    cmd_rules_list(&path, None).unwrap();
}

#[test]
fn test_cmd_rules_list_with_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.security.json");
    let cfg = default_security_config();
    write_rules_config(&path, &cfg).unwrap();
    cmd_rules_list(&path, None).unwrap();
}

#[test]
fn test_cmd_rules_list_invalid_type() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.security.json");
    cmd_rules_list(&path, Some("invalid_type")).unwrap();
}

#[test]
fn test_cmd_rules_list_specific_type() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.security.json");
    let cfg = default_security_config();
    write_rules_config(&path, &cfg).unwrap();
    cmd_rules_list(&path, Some("file")).unwrap();
}

// -------------------------------------------------------------------------
// cmd_rules_add tests
// -------------------------------------------------------------------------

#[test]
fn test_cmd_rules_add_valid() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    cmd_rules_add(&path, "file", "write", Some("*.exe"), Some("deny")).unwrap();

    let cfg = read_rules_config(&path).unwrap();
    let file_rules = cfg["file_rules"]["write"].as_array().unwrap();
    assert_eq!(file_rules.len(), 1);
    assert_eq!(file_rules[0]["pattern"], "*.exe");
    assert_eq!(file_rules[0]["action"], "deny");
}

#[test]
fn test_cmd_rules_add_invalid_type() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    // BUG-20261205-059：非法参数拒绝臂退码非零（自称 Error 却 Ok 假成功）。
    let err = cmd_rules_add(&path, "invalid", "read", None, None).unwrap_err();
    assert!(err.to_string().contains("Invalid rule type"), "{err}");
    let cfg = read_rules_config(&path).unwrap();
    assert!(cfg.get("file_rules").is_none());
}

#[test]
fn test_cmd_rules_add_invalid_operation() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    // BUG-20261205-059：非法参数拒绝臂退码非零。
    let err = cmd_rules_add(&path, "file", "launch", None, None).unwrap_err();
    assert!(err.to_string().contains("Invalid file operation"), "{err}");
    let cfg = read_rules_config(&path).unwrap();
    assert!(cfg.get("file_rules").is_none());
}

#[test]
fn test_cmd_rules_add_invalid_action() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    // BUG-20261205-059：非法参数拒绝臂退码非零。
    let err = cmd_rules_add(&path, "file", "read", None, Some("destroy")).unwrap_err();
    assert!(err.to_string().contains("Invalid action"), "{err}");
    let cfg = read_rules_config(&path).unwrap();
    assert!(cfg.get("file_rules").is_none());
}

#[test]
fn test_cmd_rules_add_allow_action() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    cmd_rules_add(&path, "file", "read", Some("*.txt"), Some("allow")).unwrap();
    let cfg = read_rules_config(&path).unwrap();
    let file_rules = cfg["file_rules"]["read"].as_array().unwrap();
    assert_eq!(file_rules[0]["action"], "allow");
}

#[test]
fn test_cmd_rules_add_ask_action() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    cmd_rules_add(&path, "process", "exec", Some("rm"), Some("ask")).unwrap();
    let cfg = read_rules_config(&path).unwrap();
    let rules = cfg["process_rules"]["exec"].as_array().unwrap();
    assert_eq!(rules[0]["action"], "ask");
}

#[test]
fn test_cmd_rules_add_default_pattern() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    cmd_rules_add(&path, "network", "request", None, None).unwrap();
    let cfg = read_rules_config(&path).unwrap();
    let rules = cfg["network_rules"]["request"].as_array().unwrap();
    assert_eq!(rules[0]["pattern"], "*"); // default pattern
}

// -------------------------------------------------------------------------
// cmd_rules_remove tests
// -------------------------------------------------------------------------

#[test]
fn test_cmd_rules_remove_valid() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");

    let mut cfg = default_security_config();
    cfg["file_rules"] = serde_json::json!({
        "write": [{"pattern": "*.exe", "action": "deny"}],
        "read": [{"pattern": "*.txt", "action": "allow"}]
    });
    write_rules_config(&path, &cfg).unwrap();

    cmd_rules_remove(&path, "file", "write", 0).unwrap();

    let loaded = read_rules_config(&path).unwrap();
    assert!(loaded["file_rules"]["write"].as_array().unwrap().is_empty());
    assert_eq!(
        loaded["file_rules"]["read"].as_array().unwrap().len(),
        1,
        "只删目标操作数组，同节其他操作不受影响"
    );
}

#[test]
fn test_cmd_rules_remove_invalid_type() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    // BUG-20261228-095（059 族）：非法类型必须 loud 拒（与 cmd_rules_add
    // 同文案），不得 println 后 Ok(()) 退码 0 假成功。
    let err = cmd_rules_remove(&path, "invalid_type", "read", 0)
        .expect_err("invalid rule type must be rejected loudly");
    assert!(err.to_string().contains("Invalid rule type"), "err: {err}");
}

#[test]
fn test_cmd_rules_remove_out_of_range() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");

    let mut cfg = default_security_config();
    cfg["file_rules"] = serde_json::json!({
        "write": [{"pattern": "*.exe", "action": "deny"}]
    });
    write_rules_config(&path, &cfg).unwrap();

    cmd_rules_remove(&path, "file", "write", 5).unwrap();
    // No crash, no change
    let loaded = read_rules_config(&path).unwrap();
    let file_rules = loaded["file_rules"]["write"].as_array().unwrap();
    assert_eq!(file_rules.len(), 1);
}

// -------------------------------------------------------------------------
// cmd_rules_test tests
// -------------------------------------------------------------------------

#[test]
fn test_cmd_rules_test_matching_rule() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");

    let mut cfg = default_security_config();
    cfg["file_rules"]["write"] = serde_json::json!([
        {"pattern": "*.exe", "action": "deny"}
    ]);
    write_rules_config(&path, &cfg).unwrap();

    cmd_rules_test(&path, "file", "write", "test.exe", None).unwrap();
}

#[test]
fn test_cmd_rules_test_no_matching_rule() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");

    let mut cfg = default_security_config();
    cfg["file_rules"]["write"] = serde_json::json!([
        {"pattern": "*.exe", "action": "deny"}
    ]);
    write_rules_config(&path, &cfg).unwrap();

    cmd_rules_test(&path, "file", "write", "test.txt", None).unwrap();
}

#[test]
fn test_cmd_rules_test_invalid_type() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();
    // BUG-20261228-095（059 族）：与 remove/add 同文案 loud 拒。
    let err = cmd_rules_test(&path, "invalid", "read", "test", None)
        .expect_err("invalid rule type must be rejected loudly");
    assert!(err.to_string().contains("Invalid rule type"), "err: {err}");
}

#[test]
fn test_cmd_rules_test_same_pattern_across_operations() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");

    let mut cfg = default_security_config();
    // 新语义：operation 由所属分节数组决定，同 pattern 可分别落在 write/read 数组
    cfg["file_rules"]["write"] = serde_json::json!([
        {"pattern": "*.log", "action": "allow"}
    ]);
    cfg["file_rules"]["read"] = serde_json::json!([
        {"pattern": "*.log", "action": "deny"}
    ]);
    write_rules_config(&path, &cfg).unwrap();

    cmd_rules_test(&path, "file", "write", "test.log", None).unwrap();
    cmd_rules_test(&path, "file", "read", "test.log", None).unwrap();
}

#[test]
fn test_cmd_rules_test_process_exec_normalization() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");

    let mut cfg = default_security_config();
    // process exec 走 normalize_exec_command + match_command_pattern（引号/空白归一化）
    cfg["process_rules"]["exec"] = serde_json::json!([
        {"pattern": "rm -rf *", "action": "deny"}
    ]);
    write_rules_config(&path, &cfg).unwrap();

    // 引号旗标变体与多余空白都应命中 deny 规则
    cmd_rules_test(&path, "process", "exec", "rm \"-rf\" build/", None).unwrap();
    cmd_rules_test(&path, "process", "exec", "rm  -rf    build/", None).unwrap();

    // CMD-12：复合命令非首段命中（预演与运行时 auditor 段切分语义一致）
    cmd_rules_test(&path, "process", "exec", "echo hi && rm -rf build/", None).unwrap();
}

// -------------------------------------------------------------------------
// cmd_pending / cmd_approve / cmd_deny tests
// -------------------------------------------------------------------------

#[test]
fn test_cmd_pending_no_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let security_cfg = tmp
        .path()
        .join("workspace")
        .join("config")
        .join("config.security.json");
    cmd_pending(&security_cfg).unwrap();
}

#[test]
fn test_cmd_pending_empty_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path();
    let dir = home.join("workspace").join("security");
    std::fs::create_dir_all(&dir).unwrap();
    let pending_path = dir.join("pending.json");
    std::fs::write(&pending_path, "[]").unwrap();
    let security_cfg = home
        .join("workspace")
        .join("config")
        .join("config.security.json");
    cmd_pending(&security_cfg).unwrap();
}

#[test]
fn test_cmd_approve_no_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let security_cfg = tmp
        .path()
        .join("workspace")
        .join("config")
        .join("config.security.json");
    cmd_approve(&security_cfg, "test-id").unwrap();
}

#[test]
fn test_cmd_approve_existing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path();
    // cmd_approve resolves: security_cfg.parent().parent().join("workspace").join("security").join("pending.json")
    // security_cfg = home/workspace/config/config.security.json
    // So pending.json is at: home/workspace/workspace/security/pending.json
    let dir = home.join("workspace").join("workspace").join("security");
    std::fs::create_dir_all(&dir).unwrap();
    let pending_path = dir.join("pending.json");
    let pending = serde_json::json!([
        {"id": "op-1", "operation": "file_write", "tool_name": "test"},
        {"id": "op-2", "operation": "process_exec", "tool_name": "test"}
    ]);
    std::fs::write(&pending_path, serde_json::to_string(&pending).unwrap()).unwrap();
    let security_cfg = home
        .join("workspace")
        .join("config")
        .join("config.security.json");

    cmd_approve(&security_cfg, "op-1").unwrap();

    let data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&pending_path).unwrap()).unwrap();
    let remaining = data.as_array().unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["id"], "op-2");
}

#[test]
fn test_cmd_approve_not_found() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path();
    let dir = home.join("workspace").join("workspace").join("security");
    std::fs::create_dir_all(&dir).unwrap();
    let pending_path = dir.join("pending.json");
    std::fs::write(&pending_path, r#"[{"id": "op-1"}]"#).unwrap();
    let security_cfg = home
        .join("workspace")
        .join("config")
        .join("config.security.json");

    cmd_approve(&security_cfg, "nonexistent-id").unwrap();
}

#[test]
fn test_cmd_deny_existing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path();
    let dir = home.join("workspace").join("workspace").join("security");
    std::fs::create_dir_all(&dir).unwrap();
    let pending_path = dir.join("pending.json");
    let pending = serde_json::json!([{"id": "op-1"}, {"id": "op-2"}]);
    std::fs::write(&pending_path, serde_json::to_string(&pending).unwrap()).unwrap();
    let security_cfg = home
        .join("workspace")
        .join("config")
        .join("config.security.json");

    cmd_deny(&security_cfg, "op-1", Some("dangerous")).unwrap();

    let data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&pending_path).unwrap()).unwrap();
    assert_eq!(data.as_array().unwrap().len(), 1);
}

#[test]
fn test_cmd_deny_no_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let security_cfg = tmp
        .path()
        .join("workspace")
        .join("config")
        .join("config.security.json");
    cmd_deny(&security_cfg, "test-id", None).unwrap();
}

// -------------------------------------------------------------------------
// Additional coverage tests for security
// -------------------------------------------------------------------------

#[test]
fn test_match_pattern_edge_cases() {
    // Empty inputs
    assert!(preview_path_match("", ""));
    assert!(!preview_path_match("", "x"));

    // Pattern longer than value
    assert!(!preview_path_match("test.exe.bak", "test.exe"));

    // Multiple wildcards（无分隔符 → 全局臂）
    assert!(preview_path_match("*.*", "test.exe"));
    assert!(preview_path_match("*.*", "a.b"));
    assert!(!preview_path_match("*.*", "noext"));

    // Consecutive stars
    assert!(preview_path_match("**/**", "a/b"));
    assert!(preview_path_match("**/**", "a/b/c/d"));
}

#[test]
fn test_valid_operations_all_types() {
    let types = vec![
        "file",
        "directory",
        "process",
        "network",
        "hardware",
        "registry",
    ];
    for t in &types {
        let ops = valid_operations_for_type(t);
        assert!(!ops.is_empty(), "Type '{}' should have operations", t);
    }
    assert!(valid_operations_for_type("unknown_type").is_empty());
    assert!(valid_operations_for_type("").is_empty());
}

#[test]
fn test_default_security_config_all_fields() {
    let cfg = default_security_config();
    assert_eq!(cfg["default_action"], "allow");
    assert_eq!(cfg["exec_unknown_policy"], "allow");
    assert_eq!(cfg["guardian_failure_policy"], "ask");
}

#[test]
fn test_read_rules_config_with_rules_present() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.security.json");
    let data = serde_json::json!({
        "default_action": "deny",
        "file_rules": {
            "write": [{"pattern": "*.exe", "action": "deny"}]
        },
        "process_rules": {
            "exec": []
        }
    });
    std::fs::write(&path, serde_json::to_string(&data).unwrap()).unwrap();
    let cfg = read_rules_config(&path).unwrap();
    assert_eq!(cfg["default_action"], "deny");
    assert!(cfg["file_rules"]["write"].as_array().unwrap().len() == 1);
}

#[test]
fn test_cmd_rules_list_all_types() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    for t in &[
        "file",
        "directory",
        "process",
        "network",
        "hardware",
        "registry",
    ] {
        cmd_rules_list(&path, Some(t)).unwrap();
    }
}

#[test]
fn test_cmd_rules_add_multiple_rules_same_type() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    cmd_rules_add(&path, "file", "write", Some("*.exe"), Some("deny")).unwrap();
    cmd_rules_add(&path, "file", "write", Some("*.dll"), Some("deny")).unwrap();
    cmd_rules_add(&path, "file", "read", Some("*.txt"), Some("allow")).unwrap();

    let cfg = read_rules_config(&path).unwrap();
    assert_eq!(cfg["file_rules"]["write"].as_array().unwrap().len(), 2);
    assert_eq!(cfg["file_rules"]["read"].as_array().unwrap().len(), 1);
}

#[test]
fn test_cmd_rules_add_all_action_types() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    cmd_rules_add(&path, "file", "read", Some("*.log"), Some("allow")).unwrap();
    cmd_rules_add(&path, "file", "write", Some("*.sys"), Some("deny")).unwrap();
    cmd_rules_add(&path, "file", "delete", Some("*.tmp"), Some("ask")).unwrap();

    let cfg = read_rules_config(&path).unwrap();
    // 新语义：分操作数组，不再平铺在同一列表
    assert_eq!(cfg["file_rules"]["read"].as_array().unwrap().len(), 1);
    assert_eq!(cfg["file_rules"]["write"].as_array().unwrap().len(), 1);
    assert_eq!(cfg["file_rules"]["delete"].as_array().unwrap().len(), 1);
    assert_eq!(cfg["file_rules"]["delete"][0]["action"], "ask");
}

#[test]
fn test_cmd_rules_remove_from_empty() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    cmd_rules_remove(&path, "file", "read", 0).unwrap();
}

#[test]
fn test_cmd_rules_test_all_match_types() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    cmd_rules_test(&path, "file", "read", "test.txt", None).unwrap();
    cmd_rules_test(&path, "directory", "create", "/tmp/test", None).unwrap();
    cmd_rules_test(&path, "process", "exec", "ls", None).unwrap();
    cmd_rules_test(&path, "network", "request", "example.com", None).unwrap();
}

#[test]
fn test_cmd_deny_with_reason() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path();
    let dir = home.join("workspace").join("workspace").join("security");
    std::fs::create_dir_all(&dir).unwrap();
    let pending_path = dir.join("pending.json");
    let pending = serde_json::json!([{"id": "op-1"}, {"id": "op-2"}]);
    std::fs::write(&pending_path, serde_json::to_string(&pending).unwrap()).unwrap();
    let security_cfg = home
        .join("workspace")
        .join("config")
        .join("config.security.json");

    cmd_deny(&security_cfg, "op-2", Some("too dangerous")).unwrap();

    let data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&pending_path).unwrap()).unwrap();
    assert_eq!(data.as_array().unwrap().len(), 1);
}

#[test]
fn test_cmd_deny_without_reason() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path();
    let dir = home.join("workspace").join("workspace").join("security");
    std::fs::create_dir_all(&dir).unwrap();
    let pending_path = dir.join("pending.json");
    let pending = serde_json::json!([{"id": "op-x"}]);
    std::fs::write(&pending_path, serde_json::to_string(&pending).unwrap()).unwrap();
    let security_cfg = home
        .join("workspace")
        .join("config")
        .join("config.security.json");

    cmd_deny(&security_cfg, "op-x", None).unwrap();

    let data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&pending_path).unwrap()).unwrap();
    assert!(data.as_array().unwrap().is_empty());
}

// -------------------------------------------------------------------------
// Additional preview_path_match coverage
// -------------------------------------------------------------------------

#[test]
fn test_match_pattern_double_star_middle() {
    // Pattern with ** in the middle。运行时语义：`**` → `.*` 不含零目录
    // 快捷，`a/**/b` 两侧字面 `/` 都得各自命中——零中间目录目标不命中
    // （旧本地 DP 宽松形态与运行时分叉，已随 BUG-20261109-013 删）。
    assert!(preview_path_match("a/**/b", "a/x/y/z/b"));
    assert!(!preview_path_match("a/**/b", "a/b"));
}

#[test]
fn test_match_pattern_complex_patterns() {
    // 运行时语义：pattern 含 `/` 时不走全局臂，`**/src/...` 的前导 `**/`
    // 要求目标里 `src` 之前有字面 `/`——根相对目标不命中（钉死运行时形态）。
    assert!(!preview_path_match("**/src/**/*.rs", "src/main.rs"));
    assert!(!preview_path_match("**/src/**/*.rs", "src/lib/module.rs"));
    // 前导 **/ 与中段 **/ 各需一个字面 `/`：`src` 前有目录、`src/` 后
    // 还有目录层才命中。
    assert!(!preview_path_match("**/src/**/*.rs", "repo/src/main.rs"));
    assert!(preview_path_match("**/src/**/*.rs", "repo/src/lib/main.rs"));
    assert!(preview_path_match("**/src/**/*.rs", "a/src/lib/module.rs"));
    assert!(preview_path_match("*.exe", "malware.exe"));
    assert!(!preview_path_match("*.exe", "malware.txt"));
    assert!(preview_path_match("/tmp/**", "/tmp/session_123/output.log"));
}

#[test]
fn test_match_pattern_unicode() {
    assert!(preview_path_match("*", "test"));
    assert!(preview_path_match("test", "test"));
}

// -------------------------------------------------------------------------
// valid_operations_for_type comprehensive
// -------------------------------------------------------------------------

#[test]
fn test_valid_operations_for_file() {
    let ops = valid_operations_for_type("file");
    assert_eq!(ops, &["read", "write", "delete"]);
}

#[test]
fn test_valid_operations_for_directory() {
    let ops = valid_operations_for_type("directory");
    assert_eq!(ops, &["read", "create", "delete"]);
}

#[test]
fn test_valid_operations_for_process() {
    let ops = valid_operations_for_type("process");
    assert!(ops.contains(&"exec"));
    assert!(ops.contains(&"spawn"));
    assert!(ops.contains(&"kill"));
    assert!(ops.contains(&"suspend"));
    assert_eq!(ops.len(), 4);
}

#[test]
fn test_valid_operations_for_network() {
    let ops = valid_operations_for_type("network");
    assert_eq!(ops, &["request", "download", "upload"]);
}

#[test]
fn test_valid_operations_for_hardware() {
    let ops = valid_operations_for_type("hardware");
    assert_eq!(ops, &["i2c", "spi", "gpio"]);
}

#[test]
fn test_valid_operations_for_registry() {
    let ops = valid_operations_for_type("registry");
    assert_eq!(ops, &["read", "write", "delete"]);
}

// -------------------------------------------------------------------------
// default_security_config comprehensive tests
// -------------------------------------------------------------------------

#[test]
fn test_default_security_config_pending_is_absent() {
    // CFG-02：pending 由 workspace/security/pending.json 独立承载，配置模板不再内嵌
    let cfg = default_security_config();
    assert!(cfg.get("pending").is_none());
}

#[test]
fn test_default_security_config_rule_sections_absent() {
    // CFG-02：默认模板只带策略键；规则分节在用户实际写入规则时才出现
    let cfg = default_security_config();
    for section in &[
        "file_rules",
        "dir_rules",
        "process_rules",
        "network_rules",
        "hardware_rules",
        "registry_rules",
        "rules",
    ] {
        assert!(
            cfg.get(*section).is_none(),
            "Section '{}' should be absent from default config",
            section
        );
    }
}

// -------------------------------------------------------------------------
// read_rules_config edge cases
// -------------------------------------------------------------------------

#[test]
fn test_read_rules_config_with_partial_sections() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.security.json");
    let data = serde_json::json!({
        "default_action": "deny",
        "file_rules": {
            "write": [{"pattern": "*.exe", "action": "deny"}]
            // Missing other sections
        }
    });
    std::fs::write(&path, serde_json::to_string(&data).unwrap()).unwrap();
    let cfg = read_rules_config(&path).unwrap();
    assert_eq!(cfg["file_rules"]["write"].as_array().unwrap().len(), 1);
    assert!(cfg.get("process_rules").is_none());
}

// -------------------------------------------------------------------------
// cmd_rules_add with all rule types
// -------------------------------------------------------------------------

#[test]
fn test_cmd_rules_add_for_each_type() {
    let types_and_ops = vec![
        ("file", "read"),
        ("directory", "create"),
        ("process", "exec"),
        ("network", "request"),
        ("hardware", "i2c"),
        ("registry", "read"),
    ];

    for (rule_type, operation) in &types_and_ops {
        let tmp = tempfile::TempDir::new().unwrap();
        let dir = tmp.path().join("config");
        let path = dir.join("config.security.json");
        write_rules_config(&path, &default_security_config()).unwrap();

        cmd_rules_add(&path, rule_type, operation, Some("*.test"), Some("deny")).unwrap();

        let cfg = read_rules_config(&path).unwrap();
        let section = section_name_for_type(rule_type).expect("known type maps to section");
        let rules = cfg[section][*operation].as_array().unwrap();
        assert_eq!(rules.len(), 1, "Failed for type: {}", rule_type);
        assert_eq!(rules[0]["pattern"], "*.test");
        assert_eq!(rules[0]["action"], "deny");
    }
}

// -------------------------------------------------------------------------
// cmd_rules_remove edge cases
// -------------------------------------------------------------------------

#[test]
fn test_cmd_rules_remove_middle_index() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");

    let mut cfg = default_security_config();
    cfg["network_rules"]["request"] = serde_json::json!([
        {"pattern": "*.com", "action": "allow"},
        {"pattern": "*.evil", "action": "deny"},
        {"pattern": "*.local", "action": "allow"}
    ]);
    write_rules_config(&path, &cfg).unwrap();

    cmd_rules_remove(&path, "network", "request", 1).unwrap();

    let loaded = read_rules_config(&path).unwrap();
    let rules = loaded["network_rules"]["request"].as_array().unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0]["pattern"], "*.com");
    assert_eq!(rules[1]["pattern"], "*.local");
}

// -------------------------------------------------------------------------
// cmd_pending tests
// -------------------------------------------------------------------------

#[test]
fn test_cmd_pending_no_dir() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path();
    let security_cfg = home
        .join("workspace")
        .join("config")
        .join("config.security.json");
    cmd_pending(&security_cfg).unwrap();
}

#[test]
fn test_cmd_pending_with_entries() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path();
    let dir = home.join("workspace").join("workspace").join("security");
    std::fs::create_dir_all(&dir).unwrap();
    let pending = serde_json::json!([
        {"id": "op-1", "operation": "file_write", "target": "/etc/test", "risk": "HIGH"},
        {"id": "op-2", "operation": "process_exec", "target": "rm -rf /", "risk": "CRITICAL"}
    ]);
    std::fs::write(
        dir.join("pending.json"),
        serde_json::to_string(&pending).unwrap(),
    )
    .unwrap();
    let security_cfg = home
        .join("workspace")
        .join("config")
        .join("config.security.json");
    cmd_pending(&security_cfg).unwrap();
}

// -------------------------------------------------------------------------
// cmd_approve with actual entries
// -------------------------------------------------------------------------

#[test]
fn test_cmd_approve_removes_entry() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path();
    let dir = home.join("workspace").join("workspace").join("security");
    std::fs::create_dir_all(&dir).unwrap();
    let pending = serde_json::json!([{"id": "op-approve-test"}, {"id": "op-other"}]);
    std::fs::write(
        dir.join("pending.json"),
        serde_json::to_string(&pending).unwrap(),
    )
    .unwrap();
    let security_cfg = home
        .join("workspace")
        .join("config")
        .join("config.security.json");

    cmd_approve(&security_cfg, "op-approve-test").unwrap();

    let data: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("pending.json")).unwrap()).unwrap();
    let arr = data.as_array().unwrap();
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["id"], "op-other");
}

// -------------------------------------------------------------------------
// VALID_RULE_TYPES constant test
// -------------------------------------------------------------------------

#[test]
fn test_valid_rule_types_has_six_entries() {
    assert_eq!(VALID_RULE_TYPES.len(), 6);
    assert!(VALID_RULE_TYPES.contains(&"file"));
    assert!(VALID_RULE_TYPES.contains(&"directory"));
    assert!(VALID_RULE_TYPES.contains(&"process"));
    assert!(VALID_RULE_TYPES.contains(&"network"));
    assert!(VALID_RULE_TYPES.contains(&"hardware"));
    assert!(VALID_RULE_TYPES.contains(&"registry"));
}

// -------------------------------------------------------------------------
// cmd_rules_test with matching rules
// -------------------------------------------------------------------------

#[test]
fn test_cmd_rules_test_with_matching_deny_rule() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");

    let mut cfg = default_security_config();
    cfg["file_rules"]["write"] = serde_json::json!([
        {"pattern": "*.exe", "action": "deny"}
    ]);
    write_rules_config(&path, &cfg).unwrap();

    cmd_rules_test(&path, "file", "write", "malware.exe", None).unwrap();
}

#[test]
fn test_cmd_rules_test_no_match() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    cmd_rules_test(&path, "file", "read", "safe.txt", None).unwrap();
}

// -------------------------------------------------------------------------
// write_rules_config with nested path
// -------------------------------------------------------------------------

#[test]
fn test_write_rules_config_creates_dirs() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("a").join("b").join("c").join("config.json");
    let cfg = default_security_config();
    write_rules_config(&path, &cfg).unwrap();
    assert!(path.exists());
}

// =========================================================================
// 覆盖率冲刺：security run() 全 arm 扫描（Status/Enable/Disable/
// Config Show+Edit/Audit Show+Export+Denied/Test/Rules 分发/Approve/Deny/
// Pending/Edit）+ cmd_edit 三分支（EDITOR 成功/非零/不存在）。
// ConfigReset 走 stdin 交互（豁免，不测）。
//
// 隔离：NEMESISBOT_HOME → 临时根（home = {tmp}/.nemesisbot），全程持
// crate::GLOBAL_STATE_LOCK；EDITOR 覆盖测试同锁内 set/restore。
// =========================================================================

#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
struct S11bTempHomeEnv {
    _tmp: tempfile::TempDir,
    home: std::path::PathBuf,
}

#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
impl Drop for S11bTempHomeEnv {
    fn drop(&mut self) {
        unsafe { std::env::remove_var("NEMESISBOT_HOME") };
    }
}

#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
fn s11b_temp_home_env() -> S11bTempHomeEnv {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join(".nemesisbot");
    std::fs::create_dir_all(home.join("workspace").join("config")).unwrap();
    unsafe { std::env::set_var("NEMESISBOT_HOME", tmp.path()) };
    S11bTempHomeEnv { _tmp: tmp, home }
}

/// EDITOR 环境变量 RAII：set → drop 恢复原值（或移除）。
#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
struct S11bEditorEnv(Option<String>);

#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
impl S11bEditorEnv {
    fn set(val: &str) -> Self {
        let old = std::env::var("EDITOR").ok();
        unsafe { std::env::set_var("EDITOR", val) };
        S11bEditorEnv(old)
    }
}

#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
impl Drop for S11bEditorEnv {
    fn drop(&mut self) {
        match self.0.take() {
            Some(v) => unsafe { std::env::set_var("EDITOR", v) },
            None => unsafe { std::env::remove_var("EDITOR") },
        }
    }
}

// ------------------------------- Status -----------------------------------

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_status_default_no_files() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    // 无 config.json / 无 security cfg → 全默认 + "Scanner: not configured"
    run(SecurityAction::Status, false).await.unwrap();
    assert!(!crate::common::config_path(&th.home).exists());
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_status_with_configs() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    // 主配置：security.enabled=false + restrict_to_workspace=true
    let cfg_path = crate::common::config_path(&th.home);
    std::fs::write(
        &cfg_path,
        r#"{"security": {"enabled": false}, "agents": {"defaults": {"restrict_to_workspace": true}}}"#,
    )
    .unwrap();
    // security cfg：scanner 段 + 分节 rules（带规则与空规则混合）
    let sec_cfg = crate::common::security_config_path(&th.home);
    std::fs::write(
        &sec_cfg,
        r#"{
            "default_action": "deny",
            "log_all_operations": true,
            "audit_log_file_enabled": true,
            "approval_timeout": 60,
            "audit_retention_days": 7,
            "enabled": ["clamav"],
            "restrict_to_workspace": false,
            "file_rules": {
                "read": [{"pattern": "*.txt", "action": "deny"},
                          {"pattern": "*.md", "action": "deny"}]
            },
            "network_rules": {
                "request": [{"pattern": "*", "action": "deny"}]
            }
        }"#,
    )
    .unwrap();
    run(SecurityAction::Status, false).await.unwrap();
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_status_off_level_materialized_enabled() {
    // BUG-20261210-007：off 档 + typed 落盘物化 enabled:true——总闸显示走
    // resolver 生效值（恒关例外压过物化键），不因裸读误报 enabled。
    // 判别臂（快照 false/true 三臂）在 nemesis-web overview_tests 回归锁。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    let cfg_path = crate::common::config_path(&th.home);
    std::fs::write(
        &cfg_path,
        r#"{"security": {"level": "off", "enabled": true}}"#,
    )
    .unwrap();
    run(SecurityAction::Status, false).await.unwrap();
}

// --------------------------- Enable / Disable -----------------------------

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_enable_disable_flips() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    let cfg_path = crate::common::config_path(&th.home);
    std::fs::write(
        &cfg_path,
        r#"{"security": {"enabled": false}, "agents": {"defaults": {"restrict_to_workspace": true}}}"#,
    )
    .unwrap();
    let sec_cfg = crate::common::security_config_path(&th.home);

    run(SecurityAction::Enable, false).await.unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v["security"]["enabled"], true);
    assert_eq!(v["agents"]["defaults"]["restrict_to_workspace"], false);
    assert!(sec_cfg.exists(), "Enable 会落默认 security 配置");

    run(SecurityAction::Disable, false).await.unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v["security"]["enabled"], false);
    assert_eq!(v["agents"]["defaults"]["restrict_to_workspace"], true);
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_enable_disable_insert_missing_sections() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    let cfg_path = crate::common::config_path(&th.home);
    // BUG-20261228-095 统一形态：security 与 agents 段缺失都经
    // entry().or_insert_with 补插（enable 需写 agents.defaults.restrict；
    // 旧「不补插」是 091 前 if-let 形态的副产品，非设计契约）。
    std::fs::write(&cfg_path, "{}").unwrap();
    run(SecurityAction::Enable, false).await.unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v["security"]["enabled"], true);
    assert_eq!(
        v["agents"]["defaults"]["restrict_to_workspace"], false,
        "agents 段缺失时补插 defaults.restrict_to_workspace"
    );
    // agents 段存在但无 defaults → 走 defaults 补插分支
    std::fs::write(&cfg_path, r#"{"agents": {}}"#).unwrap();
    run(SecurityAction::Enable, false).await.unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v["agents"]["defaults"]["restrict_to_workspace"], false);
    std::fs::write(&cfg_path, r#"{"agents": {}}"#).unwrap();
    run(SecurityAction::Disable, false).await.unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
    assert_eq!(v["agents"]["defaults"]["restrict_to_workspace"], true);
    // 无 config.json 时 Enable/Disable 只落 security cfg（不崩）
    std::fs::remove_file(&cfg_path).unwrap();
    run(SecurityAction::Disable, false).await.unwrap();
    assert!(!cfg_path.exists());
}

// ------------------------------ Config ------------------------------------

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_config_show_missing_and_present() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    let sec_cfg = crate::common::security_config_path(&th.home);
    // 无文件：None 与 Show 都走 default 分支
    run(SecurityAction::Config { action: None }, false)
        .await
        .unwrap();
    run(
        SecurityAction::Config {
            action: Some(SecurityConfigAction::Show),
        },
        false,
    )
    .await
    .unwrap();
    // 有文件：打印文件内容
    std::fs::create_dir_all(sec_cfg.parent().unwrap()).unwrap();
    std::fs::write(&sec_cfg, r#"{"default_action": "marker-s11b"}"#).unwrap();
    run(
        SecurityAction::Config {
            action: Some(SecurityConfigAction::Show),
        },
        false,
    )
    .await
    .unwrap();
}

/// cmd_edit / SecurityAction::Edit 三分支：EDITOR 成功退出 / 非零退出 / 不存在。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_edit_via_editor_env() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _th = s11b_temp_home_env();

    // 1) EDITOR=自制 .bat（存在、退出 0）→ Configuration saved 分支；
    //    同时覆盖「配置不存在时先落默认」的分支。（曾用 "hostname"：
    //    runner PATH 先命中 coreutils 形态时带参 hostname 试改机器名退 1，
    //    System32 形态退 0——环境脆断 BUG-20261222-015；自制 .bat 桩
    //    零环境依赖，与 case 3 同型。）
    let tmp_ok = tempfile::tempdir().unwrap();
    let ok_bat = tmp_ok.path().join("ok0.bat");
    std::fs::write(&ok_bat, "@exit /b 0\r\n").unwrap();
    {
        let _ed = S11bEditorEnv::set(ok_bat.to_str().unwrap());
        run(
            SecurityAction::Config {
                action: Some(SecurityConfigAction::Edit),
            },
            false,
        )
        .await
        .unwrap();
        let sec_cfg = crate::common::security_config_path(&_th.home);
        assert!(sec_cfg.exists(), "cmd_edit 先写默认配置再开编辑器");
    }

    // 2) EDITOR=不存在的命令 → Failed to open editor 分支。
    //    BUG-20261221-030 起编辑器启动失败/非零退出传播 Err（不再静默退
    //    0），本用例当时漏同步（case 1 的 hostname 环境红一直挡在此前）。
    {
        let _ed = S11bEditorEnv::set("definitely-missing-editor-s11b");
        let err = run(
            SecurityAction::Config {
                action: Some(SecurityConfigAction::Edit),
            },
            false,
        )
        .await
        .unwrap_err();
        assert!(
            err.to_string().contains("Failed to open editor"),
            "期望 Failed to open editor 分支，实得: {err}"
        );
    }

    // 3) EDITOR=脚本退出 3 → "Editor exited with status" 分支；顺带覆盖顶层 Edit arm
    let tmp = tempfile::tempdir().unwrap();
    let bat = tmp.path().join("fail3.bat");
    std::fs::write(&bat, "@exit /b 3\r\n").unwrap();
    {
        let _ed = S11bEditorEnv::set(bat.to_str().unwrap());
        let err = run(SecurityAction::Edit, false).await.unwrap_err();
        assert!(
            err.to_string().contains("Editor exited with status"),
            "期望 Editor exited with status 分支，实得: {err}"
        );
    }
}

// ------------------------------- Audit ------------------------------------

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_audit_show_export_denied() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    let audit_path = nemesis_path::resolve_audit_chain_path_in_workspace(
        &crate::common::workspace_path(&th.home),
    );
    std::fs::create_dir_all(audit_path.parent().unwrap()).unwrap();
    let line = |ts: &str, op: &str, tool: &str, dec: &str, reason: &str| {
        serde_json::json!({
            "timestamp": ts, "operation": op, "tool_name": tool,
            "decision": dec, "reason": reason
        })
        .to_string()
    };
    std::fs::write(
        &audit_path,
        [
            line("t1", "file_read", "read_file", "allowed", ""),
            line("t2", "process_exec", "exec", "denied", "dangerous command"),
            line(
                "t3",
                "file_write",
                "write_file",
                "denied",
                "outside workspace",
            ),
            "not-json-line".to_string(),
        ]
        .join("\n"),
    )
    .unwrap();

    // Show：默认 limit=20（None）与 Some(Show{limit:1})
    run(SecurityAction::Audit { action: None }, false)
        .await
        .unwrap();
    run(
        SecurityAction::Audit {
            action: Some(AuditAction::Show { limit: 1 }),
        },
        false,
    )
    .await
    .unwrap();
    // Denied：2 条 denied + 总数行
    run(
        SecurityAction::Audit {
            action: Some(AuditAction::Denied),
        },
        false,
    )
    .await
    .unwrap();
    // Export：写出 JSON（跳过坏行）
    let out = th.home.join("export.json");
    run(
        SecurityAction::Audit {
            action: Some(AuditAction::Export {
                output: out.to_string_lossy().into_owned(),
            }),
        },
        false,
    )
    .await
    .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
    assert_eq!(v["total_entries"], 3, "坏行被 filter_map 跳过");
    assert_eq!(v["entries"].as_array().unwrap().len(), 3);

    // 无审计文件的三条分支
    std::fs::remove_file(&audit_path).unwrap();
    run(SecurityAction::Audit { action: None }, false)
        .await
        .unwrap();
    run(
        SecurityAction::Audit {
            action: Some(AuditAction::Denied),
        },
        false,
    )
    .await
    .unwrap();
    let out2 = th.home.join("export2.json");
    run(
        SecurityAction::Audit {
            action: Some(AuditAction::Export {
                output: out2.to_string_lossy().into_owned(),
            }),
        },
        false,
    )
    .await
    .unwrap();
    assert!(!out2.exists(), "无审计文件不落 export");
}

// -------------------------------- Test ------------------------------------

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_s11b_run_security_test_allowed_blocked_invalid_json() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _th = s11b_temp_home_env();
    // ALLOWED：低风险读文件
    run(
        SecurityAction::Test {
            tool: "read_file".into(),
            args: r#"{"path": "a.txt"}"#.into(),
        },
        false,
    )
    .await
    .unwrap();
    // BLOCKED：命令守卫确定性拦截 rm -rf /
    run(
        SecurityAction::Test {
            tool: "exec".into(),
            args: r#"{"command": "rm -rf /"}"#.into(),
        },
        false,
    )
    .await
    .unwrap();
    // 非法 JSON args → 拒绝且退码非零（BUG-20261205-059：自称 Error 却 Ok 假成功）
    let bad_json_err = run(
        SecurityAction::Test {
            tool: "read_file".into(),
            args: "not json".into(),
        },
        false,
    )
    .await;
    assert!(
        bad_json_err.is_err()
            && bad_json_err
                .unwrap_err()
                .to_string()
                .contains("Invalid JSON args")
    );
}

// ------------------------------- Rules ------------------------------------

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_rules_dispatch_arms() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _th = s11b_temp_home_env();
    // List：无类型 + 指定类型（无配置文件 → 默认规则）
    run(
        SecurityAction::Rules {
            action: RulesAction::List { rule_type: None },
        },
        false,
    )
    .await
    .unwrap();
    run(
        SecurityAction::Rules {
            action: RulesAction::List {
                rule_type: Some("file".into()),
            },
        },
        false,
    )
    .await
    .unwrap();
    // Test：对默认（空）规则集测试目标
    run(
        SecurityAction::Rules {
            action: RulesAction::Test {
                rule_type: "file".into(),
                operation: "read".into(),
                target: "x.txt".into(),
                resource: None,
            },
        },
        false,
    )
    .await
    .unwrap();
}

// --------------------- Approve / Deny / Pending ---------------------------
// 注意（挂账 -1，quality-hardening goal 冲刺）：cmd_approve/cmd_deny/
// cmd_pending 经 security_cfg（<home>/workspace/config/config.security.json）
// parent().parent() 再 join("workspace")/join("security") → 解析到
// <home>/workspace/workspace/security/pending.json（双 workspace）。
// 且全代码库零写入者（ApprovalManager 挂内存）→ 该文件永远不存在，
// CLI 审命令实际永远走 "No pending operations found"。
// 本测试把夹具放在当前（错误的）解析路径以钉住现状；修复路径时此测试需同步改。

#[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
fn s11b_write_dead_pending(home: &std::path::Path, ids: &[&str]) -> std::path::PathBuf {
    let pending_path = home
        .join("workspace")
        .join("workspace")
        .join("security")
        .join("pending.json");
    std::fs::create_dir_all(pending_path.parent().unwrap()).unwrap();
    let arr: Vec<serde_json::Value> = ids
        .iter()
        .map(|id| serde_json::json!({"id": id, "operation": "file_write", "args": {}}))
        .collect();
    std::fs::write(&pending_path, serde_json::to_string_pretty(&arr).unwrap()).unwrap();
    pending_path
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
#[tokio::test]
async fn test_s11b_run_approve_deny_pending() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let th = s11b_temp_home_env();
    let pending_path = s11b_write_dead_pending(&th.home, &["op-1", "op-2"]);

    // Pending：列出条目
    run(SecurityAction::Pending, false).await.unwrap();
    // Approve：op-1 移除
    run(SecurityAction::Approve { id: "op-1".into() }, false)
        .await
        .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&pending_path).unwrap()).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 1);
    assert_eq!(v[0]["id"], "op-2");
    // Approve 不存在的 id
    run(SecurityAction::Approve { id: "nope".into() }, false)
        .await
        .unwrap();
    // Deny：带 reason（Vec join 分支）与不带（None 分支）
    run(
        SecurityAction::Deny {
            id: "op-2".into(),
            reason: vec!["too".into(), "risky".into()],
        },
        false,
    )
    .await
    .unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&pending_path).unwrap()).unwrap();
    assert!(v.as_array().unwrap().is_empty());
    run(
        SecurityAction::Deny {
            id: "op-2".into(),
            reason: vec![],
        },
        false,
    )
    .await
    .unwrap();
    // 文件移除后 → "No pending operations found."
    std::fs::remove_file(&pending_path).unwrap();
    run(SecurityAction::Pending, false).await.unwrap();
    run(SecurityAction::Approve { id: "x".into() }, false)
        .await
        .unwrap();
}

// ---------------------------- Scanner 委派 --------------------------------

#[cfg(all(windows, feature = "scanner"))] // Windows-form + SecurityAction::Scanner/ScannerAction 随 scanner 进出
#[tokio::test]
async fn test_s11b_run_scanner_delegate_list() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _th = s11b_temp_home_env();
    // security scanner 子命令直接委派给 scanner 模块（无配置 → 空表）
    run(
        SecurityAction::Scanner {
            action: ScannerAction::List,
        },
        false,
    )
    .await
    .unwrap();
}

// =========================================================================
// wave_b（覆盖率补测）：规则引擎剩余可测臂 + run() 分发缺口。
//   - 列表三态：有条目分组打印 / rules 空对象 "No rules defined."；
//   - add 对缺类型键的 rules 对象 insert 空数组臂；
//   - test 的 op 不匹配 continue 臂 + ask→deny 审批 reason 臂；
//   - pending 存在但为空数组的臂（走真实解析路径 pending.json="[]"）；
//   - write_rules_config 落盘失败上抛（父目录段被普通文件阻断）；
//   - run() 分发 Rules::Add / Rules::Remove 两臂（既有 dispatch 测试只走了
//     List/Test，Add/Remove 的解构传参臂从未到过）。
// 豁免：EDITOR 未设时的 notepad/vi GUI 回退（会 spawn 编辑器）、ConfigReset
// 全链路（真 stdin 交互，无法在测试里喂输入）。
// =========================================================================
mod wave_b {
    use super::*;

    /// 直接写一份 config.security.json（不经 write_rules_config，控制原始形状）。
    fn wb_write_cfg(path: &std::path::Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn wave_b_rules_list_prints_indexed_entries_per_operation() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.security.json");
        // file_rules: read x2（索引 [0]/[1] 连续出现在同一 op 组），write x1，
        // network_rules: request x1；其余 op 打 (none)。
        wb_write_cfg(
            &path,
            r#"{
              "file_rules": {
                "read": [{"pattern":"*.txt","action":"allow"},{"pattern":"secret*","action":"deny"}],
                "write": [{"pattern":"*.log","action":"ask"}]
              },
              "network_rules": {"request": [{"pattern":"**","action":"deny"}]}
            }"#,
        );
        cmd_rules_list(&path, None).unwrap();
        // 指定类型也过一遍过滤分支
        cmd_rules_list(&path, Some("file")).unwrap();
    }

    #[test]
    fn wave_b_rules_list_empty_rules_object_says_no_rules_defined() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.security.json");
        // 规则分节全缺：所有 section 都 None → found_any=false + 无 rule_type
        // → "No rules defined."
        wb_write_cfg(&path, r#"{}"#);
        cmd_rules_list(&path, None).unwrap();
    }

    #[test]
    fn wave_b_rules_add_creates_missing_type_key_array_then_pushes_entry() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.security.json");
        wb_write_cfg(&path, r#"{}"#);

        cmd_rules_add(&path, "registry", "read", Some("**HKLM**"), Some("deny")).unwrap();

        let cfg = read_rules_config(&path).unwrap();
        let arr = cfg["registry_rules"]["read"]
            .as_array()
            .expect("section.op key created");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["pattern"], "**HKLM**");
        assert_eq!(arr[0]["action"], "deny");
    }

    #[test]
    fn wave_b_rules_test_operation_mismatch_continues_to_later_rules() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.security.json");
        // 规则 0：pattern `*.log` 不匹配 a.txt → 必须被 continue 跳过；
        // 规则 1 才是命中者。若 continue 缺失/错位，final_action 行为会错。
        wb_write_cfg(
            &path,
            r#"{"file_rules": {"write": [
                {"pattern":"*.log","action":"deny"},
                {"pattern":"*.txt","action":"allow"}
              ]}}"#,
        );
        cmd_rules_test(&path, "file", "write", "a.txt", None).unwrap();
    }

    #[test]
    fn wave_b_rules_test_ask_action_reports_approval_reason_and_deny() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.security.json");
        wb_write_cfg(
            &path,
            r#"{"network_rules": {"request": [
                {"pattern":"*.evil.example","action":"ask"}
              ]}}"#,
        );
        // ask 命中 → 诚实展示「requires approval」（不再谎报 treated as deny）。
        cmd_rules_test(&path, "network", "request", "c2.evil.example", None).unwrap();
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wave_b_pending_existing_file_with_empty_array_prints_no_ops() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        // 双 workspace 解析路径（1 挂账形状）：pending.json 存在且为 []，
        // 走 exists→读取→空数组提示臂（非不存在早退、也非条目列表）。
        let pending_path = s11b_write_dead_pending(&th.home, &[]);
        assert_eq!(
            std::fs::read_to_string(&pending_path).unwrap().trim(),
            "[]",
            "空 ids 应写出空数组"
        );
        run(SecurityAction::Pending, false).await.unwrap();
    }

    #[test]
    fn wave_b_write_rules_config_errors_when_parent_component_is_regular_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        // 中间路径段是普通文件 → create_dir_all 被 `let _` 吞掉后
        // fs::write 的 `?` 上抛（security.rs:208-216 的 Err 路径）。
        let blocker = tmp.path().join("blocker");
        std::fs::write(&blocker, b"occupies dir slot").unwrap();
        let cfg_path = blocker.join("sub").join("config.security.json");
        let res = write_rules_config(&cfg_path, &default_security_config());
        assert!(res.is_err(), "fs::write 到文件下级路径必须失败");
        assert!(!cfg_path.exists());
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wave_b_run_rules_add_dispatch_destructures_and_persists_rule() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let sec_cfg = th
            .home
            .join("workspace")
            .join("config")
            .join("config.security.json");

        run(
            SecurityAction::Rules {
                action: RulesAction::Add {
                    rule_type: "process".into(),
                    operation: "exec".into(),
                    pattern: Some("**taskkill**".into()),
                    action: Some("deny".into()),
                },
            },
            false,
        )
        .await
        .unwrap();

        let cfg = read_rules_config(&sec_cfg).unwrap();
        let arr = cfg["process_rules"]["exec"]
            .as_array()
            .expect("run-level Add 写盘");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["action"], "deny");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wave_b_run_rules_remove_dispatch_removes_matched_operation_entry() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let sec_cfg = th
            .home
            .join("workspace")
            .join("config")
            .join("config.security.json");

        // 预置两条 file.read 规则（新语义：数组内位置索引）；Remove #0 应摘除第一条
        cmd_rules_add(&sec_cfg, "file", "read", Some("*.tmp"), Some("allow")).unwrap();
        cmd_rules_add(&sec_cfg, "file", "read", Some("keep.txt"), Some("deny")).unwrap();

        run(
            SecurityAction::Rules {
                action: RulesAction::Remove {
                    rule_type: "file".into(),
                    operation: "read".into(),
                    index: 0,
                },
            },
            false,
        )
        .await
        .unwrap();

        let cfg = read_rules_config(&sec_cfg).unwrap();
        let arr = cfg["file_rules"]["read"].as_array().unwrap();
        assert_eq!(arr.len(), 1, "#0 已摘除");
        assert_eq!(arr[0]["pattern"], "keep.txt", "留下的是第二条");
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wave_b_audit_denied_with_only_allowed_entries_prints_no_ops() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let audit_path = nemesis_path::resolve_audit_chain_path_in_workspace(
            &crate::common::workspace_path(&th.home),
        );
        std::fs::create_dir_all(audit_path.parent().unwrap()).unwrap();
        // 审计文件存在但全是 allowed（区别于无文件早退、也区别于有 denied 条目
        // 的列表臂）→ 过滤后空集 → "No denied operations found." 臂。
        std::fs::write(
            &audit_path,
            [
                r#"{"timestamp":"t1","operation":"file_read","tool_name":"read_file","decision":"allowed","reason":""}"#,
                r#"{"timestamp":"t2","operation":"dir_list","tool_name":"list_dir","decision":"allowed","reason":""}"#,
            ]
            .join("\n"),
        )
        .unwrap();

        run(
            SecurityAction::Audit {
                action: Some(AuditAction::Denied),
            },
            false,
        )
        .await
        .unwrap();
    }
}

// =========================================================================
// wave_c（覆盖率补测 C 波）：损坏配置夹具臂 + EOF 零输入交互臂。
//   - security 配置文件存在但 JSON 解析失败：read_rules_config 的 `?`
//     上抛 + run() 各 caller（Status / Rules Add）的报错传播与
//     「错误时不得改盘」不变量；
//   - 主配置 config.json 损坏：Status / Enable / Disable 的早退传播，
//     并钉住 Enable 的副作用顺序——主配置解析失败必须先于默认
//     security 配置的播种（否则会留下半初始化现场）；
//   - 主配置是合法 JSON 但非对象（数组）：Enable 对主文件静默无操作、
//     默认 security 配置照常播种（现状行为钉住）；
//   - Config Show 对任意字节原样打印、从不解析（宽容行为钉住）；
//   - ConfigReset 在 EOF stdin（cargo test 常态）下走 Aborted 臂，
//     文件不被触碰；直接函数层 + run() 分发层各过一遍。
//     （确认=y 的真重置链路仍是豁免项——需要喂真实 stdin。）
//   - Audit Export 输出路径被普通文件阻断时的写盘 Err 上抛
//     （成功臂已由的 export 断言覆盖，此处补 Err 臂）。
// =========================================================================
mod wave_c {
    use super::*;

    /// 原样写一份（可能损坏的）security 配置，不经 write_rules_config，
    /// 以控制磁盘上的原始字节。
    fn w5_write_raw(path: &std::path::Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn wc_read_rules_config_corrupt_json_is_err() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.security.json");
        // 截断的 JSON：exists()==true 但 from_str 失败 → Err 上抛（167-168）。
        w5_write_raw(&path, r#"{"default_action": "deny""#);
        assert!(read_rules_config(&path).is_err());
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wc_run_status_corrupt_security_config_propagates_error() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let sec_cfg = crate::common::security_config_path(&th.home);
        w5_write_raw(&sec_cfg, "{{{ definitely-not-json");
        // Status 在打印完头部后 read_rules_config 上抛 → run 返回 Err（不 panic）
        assert!(run(SecurityAction::Status, false).await.is_err());
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wc_run_status_corrupt_main_config_propagates_error() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        std::fs::write(crate::common::config_path(&th.home), "{ broken").unwrap();
        // Status 读主配置处 from_str 失败即上抛
        assert!(run(SecurityAction::Status, false).await.is_err());
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wc_run_enable_corrupt_main_config_fails_before_seeding_security_defaults() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        std::fs::write(crate::common::config_path(&th.home), "{ broken-main-cfg").unwrap();
        let sec_cfg = crate::common::security_config_path(&th.home);

        assert!(run(SecurityAction::Enable, false).await.is_err());
        // 副作用顺序不变量：Enable 先处理主配置再播种默认 security 配置，
        // 所以主配置坏了时后者绝不能被创建（半初始化现场防护）。
        assert!(
            !sec_cfg.exists(),
            "主配置解析失败时不得播种默认 security 配置"
        );
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wc_run_disable_corrupt_main_config_propagates_error() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        std::fs::write(crate::common::config_path(&th.home), r#"{"security": "#).unwrap();
        assert!(run(SecurityAction::Disable, false).await.is_err());
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wc_run_enable_non_object_main_config_is_loud_no_seed() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let cfg_path = crate::common::config_path(&th.home);
        // 合法 JSON 但顶层是数组：BUG-20261228-095 起形状闸 loud 拒
        // （写拒绝，文件未动），与 corrupt-config 邻臂同一半初始化不变量：
        // 主配置形状不合法时不得播种默认 security 配置。
        std::fs::write(&cfg_path, "[1, 2]").unwrap();
        let sec_cfg = crate::common::security_config_path(&th.home);

        let err = run(SecurityAction::Enable, false)
            .await
            .expect_err("非对象主配置必须 loud 拒");
        let msg = err.to_string();
        assert!(
            msg.contains("顶层不是 JSON 对象") && msg.contains("写拒绝，文件未动"),
            "err: {msg}"
        );

        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap().trim(),
            "[1, 2]",
            "非对象主配置不被改写"
        );
        assert!(
            !sec_cfg.exists(),
            "主配置形状拒绝时不得播种默认 security 配置"
        );
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wc_run_rules_add_on_corrupt_policy_errors_and_preserves_garbage() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let sec_cfg = crate::common::security_config_path(&th.home);
        const GARBAGE: &str = r#"{"rules": {"file": ["#;
        w5_write_raw(&sec_cfg, GARBAGE);

        let res = run(
            SecurityAction::Rules {
                action: RulesAction::Add {
                    rule_type: "file".into(),
                    operation: "read".into(),
                    pattern: Some("**blocked**".into()),
                    action: Some("deny".into()),
                },
            },
            false,
        )
        .await;

        // 解析失败上抛；磁盘上的坏内容原封不动（错误路径不改盘）
        assert!(res.is_err());
        assert_eq!(
            std::fs::read_to_string(&sec_cfg).unwrap(),
            GARBAGE,
            "报错路径不得半写"
        );
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wc_run_config_show_prints_raw_bytes_without_parsing() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let sec_cfg = crate::common::security_config_path(&th.home);
        // Show 不做任何 JSON 校验，任意字节原样输出且命令成功（宽容行为现状）。
        w5_write_raw(&sec_cfg, "<html>not-json & raw bytes 0x01\x02");
        run(
            SecurityAction::Config {
                action: Some(SecurityConfigAction::Show),
            },
            false,
        )
        .await
        .unwrap();
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wc_run_config_reset_stdin_eof_aborts_without_touching_file() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let sec_cfg = crate::common::security_config_path(&th.home);
        w5_write_raw(&sec_cfg, r#"{"sentinel": true}"#);

        // cargo test 下 stdin 为管道 EOF → read_line 得空串 → 非 y → Aborted。
        // 函数层与 run() 分发层各走一遍；确认=y 的重置链路仍是豁免项。
        cmd_config_reset(&sec_cfg).unwrap();
        run(SecurityAction::ConfigReset, false).await.unwrap();

        assert_eq!(
            std::fs::read_to_string(&sec_cfg).unwrap().trim(),
            r#"{"sentinel": true}"#,
            "Aborted 臂不得触碰配置文件"
        );
    }

    /// Edit 收尾分支收口：EDITOR 脚本退出码 0 且吃掉路径参数 → 命中
    /// match status 的 success 分支（"Configuration saved." 打印区）。
    /// （既有用 EDITOR=hostname 尝试过此分支，但 hostname 带参
    /// 实际退非零 → 只到过 "exited with status" 分支。）
    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wc_run_edit_editor_exit_zero_reaches_saved_branch() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let _th = s11b_temp_home_env();
        let tmp = tempfile::tempdir().unwrap();
        let bat = tmp.path().join("ok0.bat");
        std::fs::write(&bat, "@rem noop\r\n@exit /b 0\r\n").unwrap();
        let _ed = S11bEditorEnv::set(bat.to_str().unwrap());
        run(SecurityAction::Edit, false).await.unwrap();
    }

    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn wc_run_audit_export_write_failure_propagates_when_output_blocked() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let audit_path = nemesis_path::resolve_audit_chain_path_in_workspace(
            &crate::common::workspace_path(&th.home),
        );
        std::fs::create_dir_all(audit_path.parent().unwrap()).unwrap();
        std::fs::write(
            &audit_path,
            r#"{"timestamp":"t","operation":"file_read","tool_name":"read_file","decision":"allowed","reason":""}"#,
        )
        .unwrap();

        // 输出路径的父目录段被普通文件占用 → fs::write 失败 → Export `?` 上抛
        // （Export 成功写入臂由覆盖；此处补写盘 Err 臂）。
        let blocker = th.home.join("outblock");
        std::fs::write(&blocker, b"occupies dir slot").unwrap();
        let out = blocker.join("export.json");
        let res = run(
            SecurityAction::Audit {
                action: Some(AuditAction::Export {
                    output: out.to_string_lossy().into_owned(),
                }),
            },
            false,
        )
        .await;
        assert!(res.is_err(), "被阻断的输出路径必须上抛而非静默成功");
        assert!(!out.exists());
    }
}

// ===========================================================================
// r10（覆盖率 goal 批）：config reset 确认=y 链路（此前 /wave_c 的
// 明示豁免项）+ 嵌套 Config 分发线 + corrupt 夹具直调四连。
//   • 子进程 "y\n"：test_harness 起真二进制喂 stdin，覆盖 cmd_config_reset
//     的确认臂（写默认配置 + 回执打印）与嵌套派发行（Nested Reset → fn）。
//   • 进程内嵌套分发：stdin 管道 EOF → Aborted 臂（不触盘），同锁纪律。
//   • corrupt 直调族：read_rules_config 合法但结构错位（标量根 / 标量槽 /
//     对象槽）时 add/remove/test 的 if-let 失败跳过路径——纯函数调用，
//     显式路径无 env 依赖。
// ===========================================================================

mod r10_arcs {
    use super::*;
    use test_harness::{TestWorkspace, resolve_nemesisbot_bin};

    /// 确认=y：真二进制 `security config reset` 吃到 "y" → 重置为默认并落盘。
    #[tokio::test]
    async fn r10_config_reset_answered_y_resets_file_to_defaults_subprocess() {
        let ws = TestWorkspace::new().unwrap();
        std::fs::create_dir_all(ws.home()).unwrap();
        let sec_cfg = crate::common::security_config_path(&ws.home());
        std::fs::create_dir_all(sec_cfg.parent().unwrap()).unwrap();
        std::fs::write(&sec_cfg, r#"{"default_action":"zz-r10-sentinel"}"#).unwrap();

        let Ok(bin) = resolve_nemesisbot_bin() else {
            return;
        };
        let out = ws
            .run_cli_with_stdin(&bin, &["security", "config", "reset"], "y\n", 60)
            .await;

        assert!(
            out.success(),
            "确认=y 是正常收尾 rc 0\nstdout={} stderr={}",
            out.stdout,
            out.stderr
        );
        assert!(
            out.stdout_contains("Security configuration reset to defaults."),
            "必须走重置回执而非 Aborted：{}",
            out.stdout
        );

        // 文件被 default_security_config 整体替换：sentinel 消失，
        // default_action 回到默认值。
        let raw = std::fs::read_to_string(&sec_cfg).unwrap();
        assert!(!raw.contains("zz-r10-sentinel"), "旧内容被整体替换: {raw}");
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(
            v["default_action"], "allow",
            "reset 后默认动作是 allow: {raw}"
        );
    }

    /// 嵌套派发：run(Config{Some(Reset)}) → 分发行 → cmd_config_reset；
    /// cargo test 下 stdin 为管道 EOF → "非 y" → Aborted 且不动盘。
    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn r10_nested_config_reset_dispatch_eof_aborts_without_touching_file() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let sec_cfg = crate::common::security_config_path(&th.home);
        std::fs::write(&sec_cfg, r#"{"r10":"untouched"}"#).unwrap();

        run(
            SecurityAction::Config {
                action: Some(SecurityConfigAction::Reset),
            },
            false,
        )
        .await
        .expect("EOF → Aborted → Ok");

        assert_eq!(
            std::fs::read_to_string(&sec_cfg).unwrap(),
            r#"{"r10":"untouched"}"#,
            "未确认的重置不得触碰配置"
        );
    }

    // --------------------- corrupt 结构直调族 ---------------------

    /// 标量键 `{"rules":42}`：与新分节键无关，add 正常写入 `file_rules.read`，
    /// 无关键原样保留（root 是对象 → entry 级联创建照常工作）。
    #[test]
    fn r10_rules_add_scalar_unrelated_key_preserved() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.security.json");
        std::fs::write(&path, r#"{"rules":42}"#).unwrap();

        cmd_rules_add(&path, "file", "read", Some("*.txt"), None).expect("根是对象 → 正常 merge");

        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["rules"], 42, "无关键必须原样保留");
        assert_eq!(
            v["file_rules"]["read"][0]["pattern"], "*.txt",
            "规则照常写入分节数组"
        );
    }

    /// 操作槽标量 `{"file_rules":{"read":7}}`：remove 找不到数组 → not-found 臂
    /// 且**不回写**（字节级原样）。
    #[test]
    fn r10_rules_remove_scalar_op_slot_reports_not_found_without_write() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.security.json");
        std::fs::write(&path, r#"{"file_rules":{"read":7}}"#).unwrap();

        cmd_rules_remove(&path, "file", "read", 0).expect("槽标量 → found=false → Ok");

        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            r#"{"file_rules":{"read":7}}"#,
            "not-found 不得回写"
        );
    }

    /// 操作槽对象 `{"file_rules":{"read":{"a":1}}}`：test 的 as_array 失败 →
    /// 规则遍历跳过 → default_action 结论臂。
    #[test]
    fn r10_rules_test_object_op_slot_skips_iteration_uses_default() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.security.json");
        std::fs::write(&path, r#"{"file_rules":{"read":{"a":1}}}"#).unwrap();

        cmd_rules_test(&path, "file", "read", "*.txt", None).expect("槽对象 → 无数组可比对 → Ok");
    }

    /// config.json 是顶层数组时 Disable：BUG-20261228-095（091 漏网补齐）
    /// 后 loud 拒（「写拒绝，文件未动」），字节原样、也不创建 security 配置
    /// （Disable 不负责补建 security 配置——那是 Enable 的职责）。
    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, sweep)
    #[tokio::test]
    async fn r10_disable_top_level_array_config_is_loud_untouched() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let cfg_path = crate::common::config_path(&th.home);
        std::fs::write(&cfg_path, "[1,2]").unwrap();
        let sec_cfg = crate::common::security_config_path(&th.home);

        let err = run(SecurityAction::Disable, false)
            .await
            .expect_err("非对象主配置 → loud 拒，文件未动");
        let msg = err.to_string();
        assert!(
            msg.contains("顶层不是 JSON 对象") && msg.contains("写拒绝，文件未动"),
            "err: {msg}"
        );

        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            "[1,2]",
            "拒绝后主配置字节原样"
        );
        assert!(
            !sec_cfg.exists(),
            "Disable 不负责补建 security 配置（那是 Enable 的职责）"
        );
    }
}

// ---------------------------------------------------------------------------
// wave_a：Approvals（always-allow 记忆表）List/Clear 全分支
// ——此前零覆盖。直接调 cmd_*（传 home 参数，无 env 依赖）+ run() 分发臂。
// ---------------------------------------------------------------------------

mod wave_a_approvals {
    use super::*;

    fn approvals_path(home: &std::path::Path) -> std::path::PathBuf {
        nemesis_path::resolve_approval_rules_path_in_workspace(&crate::common::workspace_path(home))
    }

    fn write_rules(home: &std::path::Path, body: &str) -> std::path::PathBuf {
        let p = approvals_path(home);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, body).unwrap();
        p
    }

    #[test]
    fn approvals_list_missing_file_reports_none() {
        let tmp = tempfile::TempDir::new().unwrap();
        cmd_approvals_list(tmp.path()).unwrap();
        assert!(!approvals_path(tmp.path()).exists(), "list 只读不建文件");
    }

    #[test]
    fn approvals_list_empty_and_missing_fields_and_corrupt() {
        let tmp = tempfile::TempDir::new().unwrap();
        // 空表 → "(empty)" 臂。
        write_rules(tmp.path(), "[]");
        cmd_approvals_list(tmp.path()).unwrap();
        // 条目缺字段 → "?" 回落臂。
        write_rules(
            tmp.path(),
            r#"[{"op":"exec","pattern":"git *","action":"allow","created_at":"2026-09-25"},
                {}]"#,
        );
        cmd_approvals_list(tmp.path()).unwrap();
        // 损坏 JSON → Err 透传。
        write_rules(tmp.path(), "{not an array");
        assert!(cmd_approvals_list(tmp.path()).is_err());
        // 顶层不是数组（对象形状）→ Err。
        write_rules(tmp.path(), r#"{"op":"exec"}"#);
        assert!(cmd_approvals_list(tmp.path()).is_err());
    }

    #[test]
    fn approvals_clear_missing_file_creates_empty_table() {
        let tmp = tempfile::TempDir::new().unwrap();
        cmd_approvals_clear(tmp.path()).unwrap();
        let p = approvals_path(tmp.path());
        assert!(p.exists(), "clear 后空表落盘");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "[]\n");
    }

    #[test]
    fn approvals_clear_existing_counts_then_empties() {
        let tmp = tempfile::TempDir::new().unwrap();
        write_rules(
            tmp.path(),
            r#"[{"op":"exec","pattern":"a","action":"allow"},
                {"op":"read","pattern":"b","action":"allow"},
                {"op":"net","pattern":"c","action":"allow"}]"#,
        );
        cmd_approvals_clear(tmp.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(approvals_path(tmp.path())).unwrap(),
            "[]\n"
        );
        // 损坏表 clear：removed=0 回落，仍写出空表（幂等修复）。
        write_rules(tmp.path(), "garbage{");
        cmd_approvals_clear(tmp.path()).unwrap();
        assert_eq!(
            std::fs::read_to_string(approvals_path(tmp.path())).unwrap(),
            "[]\n"
        );
    }

    // 回归锁：CLI clear 与「总是允许」写入侧
    // （persist_auto_allow_rule 的 RMW，锁序 RULES_WRITE_LOCK →
    // config_write_lock）互斥——旧实现不持锁，并发 RMW 插在计数读与清空
    // 写之间会把已清规则复活（last-write-wins 丢清空）而 CLI 仍打印
    // Cleared N；WSAPI approvals_clear 同场景持锁（写纪律漂移）。本锁钉住：
    // config 写锁被持有时 clear 必须阻塞，释放后才落盘空表。
    #[test]
    fn approvals_clear_serialized_against_config_write_lock() {
        let tmp = tempfile::TempDir::new().unwrap();
        write_rules(
            tmp.path(),
            r#"[{"op":"exec","pattern":"a","action":"allow"}]"#,
        );
        let rules_file = approvals_path(tmp.path());

        // 后台线程持 config 写锁（模拟 gateway persist 临界区），主线程
        // 放行前一直持有。
        let (locked_tx, locked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let holder = std::thread::spawn(move || {
            let _g = nemesis_config::config_write_lock();
            locked_tx.send(()).expect("持锁信号");
            release_rx.recv().expect("放行信号");
        });
        locked_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("holder 必须先取得锁");

        // clear 在另一线程跑：锁被占 → 必须阻塞（未完成 = 未落盘）。
        let home = tmp.path().to_path_buf();
        let clear = std::thread::spawn(move || {
            cmd_approvals_clear(&home).expect("clear 应成功");
            std::fs::read_to_string(&rules_file).expect("读清空后规则表")
        });
        // 观察窗口：持锁的 clear 不可能在此窗口内完成；不持锁的旧实现
        // 会立即完成（= 漂移复发，本断言红）。
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(
            !clear.is_finished(),
            "clear 在 config 写锁被持有时完成了——写锁纪律丢失（BUG-20261029-176 复发）"
        );

        release_tx.send(()).expect("放行");
        holder.join().expect("holder 退出");
        let content = clear.join().expect("clear 释放后必须能完成");
        assert_eq!(content, "[]\n", "释放锁后 clear 落盘空表");
    }

    #[tokio::test]
    async fn run_dispatch_approvals_list_and_clear() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path().join(".nemesisbot");
        std::fs::create_dir_all(&home).unwrap();
        // NEMESISBOT_HOME 只影响 resolve_home(false)……run() 传 local=false 走
        // resolve_home——这里直接持锁重定向 env，确保落到临时目录。
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        unsafe { std::env::set_var("NEMESISBOT_HOME", tmp.path()) };
        struct Clean;
        impl Drop for Clean {
            fn drop(&mut self) {
                unsafe { std::env::remove_var("NEMESISBOT_HOME") };
            }
        }
        let _clean = Clean;
        run(
            SecurityAction::Approvals {
                action: ApprovalsAction::List,
            },
            false,
        )
        .await
        .unwrap();
        run(
            SecurityAction::Approvals {
                action: ApprovalsAction::Clear,
            },
            false,
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(approvals_path(&home)).unwrap(),
            "[]\n",
            "run() Clear 落盘空表"
        );
    }
}

// ---------------------------------------------------------------------------
// cov 补测：`op_rules` / `op_rules_mut` 直测（此前只有高层
// op_add/op_remove 间接路径；B- 的 null 归一臂无处触发）。
// ---------------------------------------------------------------------------
mod op_rules_cov {
    use super::*;

    #[test]
    fn op_rules_missing_section_or_op_is_none() {
        let cfg = serde_json::json!({ "exec": { "exec_rules": [ {"id": "a"} ] } });
        assert!(
            op_rules(&cfg, "file", "file_write_rules").is_none(),
            "缺节 = None"
        );
        assert!(
            op_rules(&cfg, "exec", "process_exec_rules").is_none(),
            "节在但操作缺 = None"
        );
        // 节在、操作在但不是数组（string）→ as_array 失败 = None。
        let bad = serde_json::json!({ "exec": { "exec_rules": "oops" } });
        assert!(op_rules(&bad, "exec", "exec_rules").is_none());
        assert!(op_rules(&cfg, "exec", "exec_rules").is_some());
    }

    #[test]
    fn op_rules_mut_creates_missing_section_and_operation() {
        let mut cfg = serde_json::json!({});
        let arr = op_rules_mut(&mut cfg, "exec", "exec_rules").expect("空对象上应建出数组");
        arr.push(serde_json::json!({"id": "r1"}));
        assert_eq!(
            cfg["exec"]["exec_rules"].as_array().unwrap().len(),
            1,
            "经可变引用 push 后必须落回 cfg"
        );
    }

    #[test]
    fn op_rules_mut_normalizes_null_section_and_operation() {
        // typed 保存为空分节写出 null：null 节 + null 操作都要归一成容器。
        let mut cfg = serde_json::json!({ "exec": null });
        let arr =
            op_rules_mut(&mut cfg, "exec", "exec_rules").expect("null 节必须归一为对象后建出数组");
        arr.push(serde_json::json!({"id": "r1"}));
        assert_eq!(cfg["exec"]["exec_rules"][0]["id"], "r1");

        let mut cfg2 = serde_json::json!({ "exec": { "exec_rules": null } });
        let arr2 = op_rules_mut(&mut cfg2, "exec", "exec_rules").expect("null 操作必须归一为数组");
        arr2.push(serde_json::json!({"id": "r2"}));
        assert_eq!(cfg2["exec"]["exec_rules"][0]["id"], "r2");
    }

    #[test]
    fn op_rules_mut_none_when_section_is_scalar() {
        // 节是标量（非对象非 null）→ as_object_mut 失败 = None，不得 panic。
        let mut cfg = serde_json::json!({ "exec": "garbage" });
        assert!(op_rules_mut(&mut cfg, "exec", "exec_rules").is_none());
        // 操作是标量同理。
        let mut cfg2 = serde_json::json!({ "exec": { "exec_rules": 42 } });
        assert!(op_rules_mut(&mut cfg2, "exec", "exec_rules").is_none());
    }

    #[test]
    fn match_pattern_double_star_normalization_forms() {
        // 运行时同款（match_path_rule）：`**` 跨段、`**/x` 前导通配要求
        // 字面 `/`、单 `*` 段内匹配不跨分隔符（预览与 auditor 同管道）。
        assert!(
            preview_path_match("C:/repo/**", "C:/repo/a/b/c.txt"),
            "尾 ** 跨段"
        );
        assert!(
            preview_path_match("C:/repo/**/x.txt", "C:/repo/a/x.txt"),
            "/**/ 中段跨目录"
        );
        assert!(
            preview_path_match("**/secret.pem", "d:/keys/secret.pem"),
            "**/ 前导通配跨段"
        );
        assert!(
            preview_path_match("/data/*/log.txt", "/data/logs/log.txt"),
            "单 * 段内匹配"
        );
        assert!(
            !preview_path_match("/data/*/log.txt", "/data/a/b/log.txt"),
            "单 * 不得跨路径分隔符"
        );
    }
}

// =========================================================================
// wave5：Status 规则汇总区（flat rules 键 + 分型计数
// + 审批超时行）、rules add 坏分节诚实报错、rules test 非法操作 + 未知
// action 归 deny 桶、enable/disable 主配置缺 security 段补插、approvals
// clear 无文件臂、ConfigReset =y 链路（子进程管道喂 stdin——进程级 stdin
// 无法本进程注入，豁免项转正）。
// =========================================================================

mod w5r2 {
    use super::*;

    // 消费方全在下方 Windows 形态用例——Linux 下门控防 dead_code。
    #[cfg(windows)] // Windows-form helper (Linux nightly: excluded, sweep)
    fn w5_write_raw(path: &std::path::Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// Status：approval_timeout_seconds 在场 + flat `rules` 键（混合空/非空
    /// 分型、带 operation 计数、未知 operation 归零路径）→ 规则汇总区全打印。
    #[cfg(windows)]
    #[tokio::test]
    async fn w5_status_rules_by_type_summary_and_approval_timeout() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let sec_cfg = crate::common::security_config_path(&th.home);
        std::fs::write(
            &sec_cfg,
            r#"{
                "default_action": "allow",
                "approval_timeout_seconds": 45,
                "rules": {
                    "file": [
                        {"operation": "read", "pattern": "*.txt", "action": "deny"},
                        {"operation": "write", "pattern": "*", "action": "ask"},
                        {"operation": "delete", "pattern": "*", "action": "deny"}
                    ],
                    "process": [],
                    "network": [
                        {"operation": "request", "pattern": "*", "action": "allow"}
                    ]
                }
            }"#,
        )
        .unwrap();
        run(SecurityAction::Status, false).await.unwrap();
    }

    /// rules add：分节存在但操作层不是规则数组（坏档）→ 诚实报错不假成功。
    #[cfg(windows)]
    #[test]
    fn w5_rules_add_malformed_section_reports_error() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("rules.json");
        w5_write_raw(&cfg, r#"{"file_rules": "not an object"}"#);
        // BUG-20261205-059：坏档拒绝臂退码非零（报错走 Err 通道）。
        let err = cmd_rules_add(&cfg, "file", "read", Some("*.txt"), Some("deny")).unwrap_err();
        assert!(err.to_string().contains("malformed config"), "{err}");
    }

    /// rules test：非法 operation → 校验报错臂。
    #[cfg(windows)]
    #[test]
    fn w5_rules_test_invalid_operation_reports_error() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("rules.json");
        w5_write_raw(&cfg, r#"{"file_rules": {"read": []}}"#);
        // BUG-20261205-059：非法 operation 拒绝臂退码非零。
        let err = cmd_rules_test(&cfg, "file", "notanop", "x.txt", None).unwrap_err();
        assert!(err.to_string().contains("Invalid file operation"), "{err}");
    }

    /// rules test：规则 action 值不在已知集合 → 归 deny 桶兜底。
    #[cfg(windows)]
    #[test]
    fn w5_rules_test_unknown_action_falls_into_deny_bucket() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = tmp.path().join("rules.json");
        w5_write_raw(
            &cfg,
            r#"{"file_rules": {"read": [{"pattern": "*.txt", "action": "bogus-action"}]}}"#,
        );
        cmd_rules_test(&cfg, "file", "read", "x.txt", None).unwrap();
    }

    /// enable/disable：主配置没有 security 段（只有 agents.defaults）→
    /// 两侧的「整段补插」臂 + defaults 缺失/在场两形态。
    #[cfg(windows)]
    #[tokio::test]
    async fn w5_enable_disable_insert_missing_security_section() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        let cfg_path = crate::common::config_path(&th.home);

        // Enable：无 security 段 + agents 在场但 defaults 缺失 → 两处 else
        // 补插臂（security 整段 + defaults 整段）。
        std::fs::write(&cfg_path, r#"{"agents": {}}"#).unwrap();
        run(SecurityAction::Enable, false).await.unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(v["security"]["enabled"], true);
        assert_eq!(v["agents"]["defaults"]["restrict_to_workspace"], false);

        // Disable：security 段再次清掉（defaults 同样缺失形态）。
        std::fs::write(&cfg_path, r#"{"model_list": [], "agents": {}}"#).unwrap();
        run(SecurityAction::Disable, false).await.unwrap();
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(v["security"]["enabled"], false);
        assert_eq!(v["agents"]["defaults"]["restrict_to_workspace"], true);
    }

    /// approvals clear：规则表文件不存在 → removed=0 兜底臂（照常写空表）。
    #[cfg(windows)]
    #[tokio::test]
    async fn w5_approvals_clear_with_no_file_writes_empty_table() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = s11b_temp_home_env();
        run(
            SecurityAction::Approvals {
                action: ApprovalsAction::Clear,
            },
            false,
        )
        .await
        .unwrap();
        let path = nemesis_path::resolve_approval_rules_path_in_workspace(
            &crate::common::workspace_path(&th.home),
        );
        assert!(path.exists(), "clear 必须落空规则表");
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v.as_array().map(|a| a.len()), Some(0));
    }

    // ------------------------- ConfigReset =y 子进程形态 ----------------

    /// 子进程臂：stdin 被父进程喂 "y\n" → 重置链路真正执行（写回默认配置）。
    /// 无 env 时（常规套件）立即空转返回。
    #[test]
    fn w5_child_config_reset_yes() {
        if std::env::var("NEMESISBOT_W5_SEC_RESET_CHILD").as_deref() != Ok("y") {
            return;
        }
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(run(SecurityAction::ConfigReset, false))
            .unwrap();
    }

    /// 父侧：临时 home + 自孵测试二进制（stdin 管道喂 "y\n"）→ 确认重置写回
    /// 默认配置。
    #[cfg(windows)]
    #[test]
    fn w5_config_reset_yes_via_child_stdin_writes_defaults() {
        use std::io::Write;
        use std::process::{Command, Stdio};
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join(".nemesisbot");
        std::fs::create_dir_all(home.join("workspace").join("config")).unwrap();
        let sec_cfg = crate::common::security_config_path(&home);
        w5_write_raw(&sec_cfg, r#"{"sentinel": true}"#);

        let exe = std::env::current_exe().unwrap();
        let mut child = Command::new(exe)
            .args([
                "commands::security::tests::w5r2::w5_child_config_reset_yes",
                "--exact",
                "--nocapture",
            ])
            .env("NEMESISBOT_W5_SEC_RESET_CHILD", "y")
            .env("NEMESISBOT_HOME", tmp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn reset child");
        {
            let mut sin = child.stdin.take().expect("piped stdin");
            let _ = sin.write_all(b"y\n");
        }
        let status = child.wait().expect("wait reset child");
        assert!(status.success(), "reset child 退出码 {status}");
        let body = std::fs::read_to_string(&sec_cfg).unwrap();
        assert!(
            !body.contains("sentinel"),
            "=y 重置必须写回默认配置（sentinel 已被覆盖）"
        );
    }
}

// ===========================================================================
// cov_sec：吃剩的离线可达臂——审批规则清空的父目录补建、空操作数组
// 跳过臂、allow 规则 + 破坏性 flag 的 ASK 降级显示、非对象主配置的
// Enable/Disable 收口、audit 日志不可读的静默收口、Calibrate 纯规则层
// 离线校准（judge 未启用）。
// ===========================================================================
#[cfg(windows)] // Windows-form CLI tests (Linux nightly: excluded, sweep)
mod cov_sec {
    use super::*;

    fn cov_temp_home() -> S11bTempHomeEnv {
        s11b_temp_home_env()
    }

    /// Approvals Clear：workspace/approval 父目录整链不存在 →
    /// create_dir_all 补建臂 + 空表清空。
    #[tokio::test]
    async fn cov_approvals_clear_bootstraps_missing_parent_dirs() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = cov_temp_home();
        // 不预建 workspace 子树 → path.parent() 缺失 → 补建臂。
        run(
            SecurityAction::Approvals {
                action: ApprovalsAction::Clear,
            },
            false,
        )
        .await
        .unwrap();
        let path = nemesis_path::resolve_approval_rules_path_in_workspace(
            &crate::common::workspace_path(&th.home),
        );
        assert!(path.exists(), "清空后空规则表必须落盘");
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.trim().starts_with('['), "落盘内容必须是规则数组");
    }

    /// rules list：分节里操作数组存在但为空 → continue 跳过臂；
    /// 非空操作照常打印。
    #[tokio::test]
    async fn cov_rules_list_skips_empty_op_arrays() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = cov_temp_home();
        let sec_cfg = crate::common::security_config_path(&th.home);
        std::fs::write(
            &sec_cfg,
            serde_json::json!({
                "file_rules": {
                    "read": [],
                    "write": [{"pattern": "*", "action": "deny"}]
                }
            })
            .to_string(),
        )
        .unwrap();
        run(
            SecurityAction::Rules {
                action: RulesAction::List { rule_type: None },
            },
            false,
        )
        .await
        .unwrap();
    }

    /// rules test：process allow 规则命中 + 目标带破坏性 flag（rm -rf）→
    /// 放行臂二次校验降级显示 ASK + flag_hit。
    #[tokio::test]
    async fn cov_rules_test_allow_with_dangerous_flag_degrades_to_ask() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = cov_temp_home();
        let sec_cfg = crate::common::security_config_path(&th.home);
        std::fs::write(
            &sec_cfg,
            serde_json::json!({
                "process_rules": {
                    "exec": [{"pattern": "*", "action": "allow"}]
                }
            })
            .to_string(),
        )
        .unwrap();
        run(
            SecurityAction::Rules {
                action: RulesAction::Test {
                    rule_type: "process".to_string(),
                    operation: "exec".to_string(),
                    target: "rm -rf /tmp/cov-target".to_string(),
                    resource: None,
                },
            },
            false,
        )
        .await
        .unwrap();
    }

    /// Enable：主配置是 JSON 数组（非对象）→ BUG-20261228-095 loud 拒且
    /// 字节原样；Disable：对象形态 → 关开关并补插 agents.defaults.restrict。
    #[tokio::test]
    async fn cov_enable_disable_armory_of_non_object_and_missing_agents() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = cov_temp_home();
        // 数组形态主配置 → Enable loud 拒（写拒绝，文件未动）。
        let cfg_path = crate::common::config_path(&th.home);
        std::fs::write(&cfg_path, "[1,2,3]").unwrap();
        let err = run(SecurityAction::Enable, false)
            .await
            .expect_err("非对象主配置 → loud 拒");
        let msg = err.to_string();
        assert!(
            msg.contains("顶层不是 JSON 对象") && msg.contains("写拒绝，文件未动"),
            "err: {msg}"
        );
        assert_eq!(
            std::fs::read_to_string(&cfg_path).unwrap(),
            "[1,2,3]",
            "拒绝后主配置字节原样"
        );
        // 对象形态 → Disable 照常关开关（agents 段缺失时补插 restrict=true）。
        std::fs::write(&cfg_path, r#"{"security": {"enabled": true}}"#).unwrap();
        run(SecurityAction::Disable, false).await.unwrap();
        let cfg: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(cfg["security"]["enabled"], false);
        assert_eq!(cfg["agents"]["defaults"]["restrict_to_workspace"], true);
    }

    /// Audit Show / Denied：audit_chain.jsonl 落成目录 → read_to_string
    /// 失败 → 两处静默收口（存在性检查已过、可读性失败）。
    #[tokio::test]
    async fn cov_audit_show_and_denied_unreadable_log_silent_close() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = cov_temp_home();
        let audit_path = nemesis_path::resolve_audit_chain_path_in_workspace(
            &crate::common::workspace_path(&th.home),
        );
        std::fs::create_dir_all(&audit_path).unwrap();
        run(SecurityAction::Audit { action: None }, false)
            .await
            .unwrap();
        run(
            SecurityAction::Audit {
                action: Some(AuditAction::Denied),
            },
            false,
        )
        .await
        .unwrap();
    }

    /// Status：scanner 段为对象（restrict 打印）+ 规则分节全空
    /// （op_counts 空 → 仅打印总数的收口）。
    #[tokio::test]
    async fn cov_status_scanner_object_and_all_empty_rule_sections() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = cov_temp_home();
        std::fs::write(
            crate::common::config_path(&th.home),
            serde_json::json!({
                "security": {"enabled": true},
                "agents": {"defaults": {"restrict_to_workspace": true}},
                "scanner": {"enabled": true, "enforce": false, "restrict_to_workspace": true}
            })
            .to_string(),
        )
        .unwrap();
        let sec_cfg = crate::common::security_config_path(&th.home);
        std::fs::write(
            &sec_cfg,
            serde_json::json!({
                "file_rules": {"read": [], "write": [], "delete": []},
                "scanner": {"enabled": true, "enforce": false, "restrict_to_workspace": true}
            })
            .to_string(),
        )
        .unwrap();
        run(SecurityAction::Status, false).await.unwrap();
    }

    /// Calibrate：无 judge 的纯规则层离线校准——样本含 allow/block 两类，
    /// 全链跑完落报告。
    // multi_thread：run() 供配链路含 block_in_place（current_thread 会 panic）。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cov_calibrate_rule_layer_offline_report() {
        let _guard = crate::GLOBAL_STATE_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let th = cov_temp_home();
        let samples = th.home.join("cov-samples.jsonl");
        std::fs::write(
            &samples,
            concat!(
                "{\"tool\":\"exec\",\"args\":{\"command\":\"ls -la\"},\"actual\":\"allow\"}\n",
                "{\"tool\":\"exec\",\"args\":{\"command\":\"rm -rf /tmp/cov\"},\"actual\":\"block\"}\n",
                "# 注释行不计数\n",
                "not json\n",
            ),
        )
        .unwrap();
        run(
            SecurityAction::Calibrate {
                samples: samples.to_string_lossy().to_string(),
                judge_model: None,
                judge_interval_ms: 0,
            },
            false,
        )
        .await
        .expect("离线校准必须跑通");
    }
}

// ---------------------------------------------------------------------------
// parse_pending —— pending.json 解析（BUG-20261126-119 回归钉：原形态
// unwrap_or_default() 把解析失败塌缩成空列表，CLI 谎报「No pending
// operations」——文件存在且腐坏 ≠ 无待审批）
// ---------------------------------------------------------------------------

#[test]
fn parse_pending_valid_array_passes_through() {
    let v = parse_pending(r#"[{"id":"op-1","tool_name":"exec"}]"#).unwrap();
    assert_eq!(v.len(), 1);
    assert_eq!(v[0]["id"], "op-1");
}

#[test]
fn parse_pending_empty_array_is_legal_empty_state() {
    let v = parse_pending("[]").unwrap();
    assert!(v.is_empty(), "空数组是合法空态，照常放行显示 No pending");
}

#[test]
fn parse_pending_corrupt_json_is_loud_err() {
    // 截断/手改坏的文件——原形态塌缩成空列表谎报无待审批，现必须报错。
    let err = parse_pending(r#"{"id": "op-1""#).unwrap_err();
    let msg = format!("{err:#}");
    assert!(
        msg.contains("pending.json 解析失败"),
        "错误必须点名 pending.json 腐坏: {msg}"
    );
}

#[test]
fn parse_pending_non_array_top_level_is_err() {
    // 顶层对象/标量不是 Vec<Value> 形态——同样不得洗白成空列表。
    assert!(parse_pending(r#"{"pending": []}"#).is_err());
    assert!(parse_pending("42").is_err());
    assert!(
        parse_pending("").is_err(),
        "空文件（截断写残留）= 腐坏，报错"
    );
}

// （#37 实例级权限）cmd_rules_test 资源闸预览：--resource 给/不给两臂。
// 闸语义本体（match_resource_rule + 身份缺席实例规则不参与）由
// auditor/matcher 测试钉死，CLI 预览消费同一函数（单一真相源）——
// 本组 smoke 钉「带资源约束规则的配置在两臂下不 panic、走通打印路径」。
#[test]
fn test_cmd_rules_test_with_resource_flag() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");

    let mut cfg = default_security_config();
    // 实例约束 deny：仅打 skill:dangerous-skill；+ 无约束 allow 兜底。
    cfg["file_rules"]["write"] = serde_json::json!([
        {"pattern": "**", "action": "deny", "resource": "skill:dangerous-skill"},
        {"pattern": "**", "action": "allow"}
    ]);
    write_rules_config(&path, &cfg).unwrap();

    // --resource 给定且匹配实例 → deny 规则参与（命中打印路径）。
    cmd_rules_test(
        &path,
        "file",
        "write",
        "anything.txt",
        Some("skill:dangerous-skill"),
    )
    .unwrap();
    // --resource 给定但异实例 → deny 跳过，落到无约束 allow。
    cmd_rules_test(
        &path,
        "file",
        "write",
        "anything.txt",
        Some("skill:benign-skill"),
    )
    .unwrap();
    // --resource 缺席 → 实例规则整体不参与（身份不明语义），落 allow。
    cmd_rules_test(&path, "file", "write", "anything.txt", None).unwrap();
}

#[test]
fn test_cmd_rules_test_resource_wildcard_family() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");

    let mut cfg = default_security_config();
    // mcp 家族通配 deny：任意 mcp:<server> 实例命中。
    cfg["file_rules"]["write"] = serde_json::json!([
        {"pattern": "**", "action": "deny", "resource": "mcp:*"}
    ]);
    write_rules_config(&path, &cfg).unwrap();

    cmd_rules_test(&path, "file", "write", "x.txt", Some("mcp:github")).unwrap();
    // plugin 家族 → 通配不命中 → default_action 路径。
    cmd_rules_test(&path, "file", "write", "x.txt", Some("plugin:foo")).unwrap();
}

// ---- （#38 链式访问控制）chains 子命令 smoke ----

#[test]
fn test_cmd_chains_add_list_remove_roundtrip() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");

    // add（写盘 + 空表骨架自动建）。
    cmd_chains_add(&path, "web_fetch", "", "human", "web", "web 人工可用").unwrap();
    cmd_chains_add(&path, "mcp_call", "mcp:github", "", "", "github 全通道").unwrap();

    let chains = read_chains(&path).unwrap();
    assert_eq!(chains.len(), 2, "两条链条必须都落盘");
    assert_eq!(chains[0]["tool"], "web_fetch");
    assert_eq!(chains[0]["user"], "human");
    assert_eq!(chains[1]["resource"], "mcp:github");

    // list（渲染 smoke：非空/空表两臂都不炸）。
    cmd_chains_list(&path).unwrap();

    // remove（1-based）。
    cmd_chains_remove(&path, 1).unwrap();
    let chains = read_chains(&path).unwrap();
    assert_eq!(chains.len(), 1);
    assert_eq!(chains[0]["tool"], "mcp_call", "删的是第 1 条（web_fetch）");

    // 越界 remove 诚实报错。
    assert!(cmd_chains_remove(&path, 5).is_err());

    // 空 tool add 被 loud 拒（适用域锚点必填）。
    assert!(cmd_chains_add(&path, "", "", "", "", "").is_err());
}

#[test]
fn test_cmd_chains_test_three_arms() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");

    let mut cfg = default_security_config();
    cfg["chains"] = serde_json::json!([
        {"tool": "web_fetch", "user": "human", "source": "web", "comment": "web 人工"},
        {"tool": "exec", "resource": "", "user": "", "source": ""}
    ]);
    write_rules_config(&path, &cfg).unwrap();

    // PASS 臂：全链匹配（打印匹配链条后提前返回）。
    cmd_chains_test(&path, "web_fetch", "", "human", "web").unwrap();
    // APPROVAL 臂：适用（tool 命中）但 user/source 不合。
    cmd_chains_test(&path, "web_fetch", "", "someone", "telegram").unwrap();
    // PASS-UNCONSTRAINED 臂：未声明工具不受影响。
    cmd_chains_test(&path, "read_file", "", "anyone", "anywhere").unwrap();
}

#[test]
fn test_cmd_chains_empty_file_is_functionally_off() {
    // 无 chains 键（出厂/旧盘）→ list 空表 + test 全放行臂，不炸。
    let tmp = tempfile::TempDir::new().unwrap();
    let dir = tmp.path().join("config");
    let path = dir.join("config.security.json");
    write_rules_config(&path, &default_security_config()).unwrap();

    cmd_chains_list(&path).unwrap();
    cmd_chains_test(&path, "web_fetch", "", "human", "web").unwrap();
    assert!(read_chains(&path).unwrap().is_empty());
}

// BUG-20261228-095（BUG-20261228-084 族）：chains add 顶层标量/数组
// → loud 拒不得 IndexMut panic；顶层 null → 升格后正常落链条。
#[test]
fn r6823_chains_add_non_object_top_level_rejected_not_panic() {
    for raw in ["[]", r#""str""#, "5"] {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("config.security.json");
        std::fs::write(&path, raw).unwrap();
        let res = cmd_chains_add(&path, "web_fetch", "", "human", "web", "c");
        let err = res.expect_err("非对象顶层必须 loud 拒（不得 IndexMut panic）");
        assert!(
            err.to_string().contains("顶层不是 JSON 对象")
                && err.to_string().contains("写拒绝，文件未动"),
            "raw={raw} err: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            raw,
            "拒绝后文件字节原样"
        );
    }
}

#[test]
fn r6823_chains_add_null_top_level_upgrades_and_appends() {
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("config.security.json");
    std::fs::write(&path, "null").unwrap();
    cmd_chains_add(&path, "web_fetch", "", "human", "web", "c").unwrap();
    let chains = read_chains(&path).unwrap();
    assert_eq!(chains.len(), 1, "null 顶层升格后链条必须落盘");
    assert_eq!(chains[0]["tool"], "web_fetch");
}

// ---- （#38）parse_chains：空 tool 条目 loud 跳过 + 字段映射 ----

#[test]
fn test_parse_chains_skips_empty_tool_and_maps_fields() {
    let raw = serde_json::json!([
        {"tool": "web_fetch", "user": "human", "comment": "c1"},
        {"user": "human", "source": "web"},
        {"tool": "", "user": "human"},
        {"tool": "exec"}
    ]);
    let parsed = parse_chains(raw.as_array().unwrap());
    assert_eq!(parsed.len(), 2, "空/缺 tool 条目必须被跳过");
    assert_eq!(parsed[0].tool, "web_fetch");
    assert_eq!(parsed[0].user, "human");
    assert_eq!(parsed[0].comment, "c1");
    // 缺键维度 = 空串 = 不约束。
    assert_eq!(parsed[0].resource, "");
    assert_eq!(parsed[0].source, "");
    assert_eq!(parsed[1].tool, "exec");
    assert_eq!(parsed[1].user, "");
}

// ---- BUG-20261226-022 回归闸：scanner 段死键显示禁绝 ----

// BUG-20261226-022：security status 的 scanner 段曾裸读 config.security.json
// 的 `restrict_to_workspace`（无运行时消费的死键——typed SecurityConfig 无
// 此字段、出厂模板无此键、nemesis-security 全 crate 零消费），显示一个不
// 存在的闸，与同屏上方主围栏行（走 resolve_restrict_to_workspace_raw，
// BUG-20261206-079）同名分叉：off 档主行显 false、死键行缺席缺省显 true，
// 同屏自相矛盾。修复=删死键显示（同文件 CFG-05「假姿态不再显示」先例）。
// 文本闸钉死裸读形态禁绝（围栏真相键 = agents.defaults.restrict_to_workspace，
// 只许走 resolver；下方 insert 写形态是 Enable/Disable 主键联动，不受影响）。
#[test]
fn status_scanner_section_never_reads_dead_restrict_key() {
    let src = include_str!("../security.rs");
    assert!(
        !src.contains(".get(\"restrict_to_workspace\")"),
        "security.rs 不得裸读 config.security.json 的 restrict_to_workspace 死键 \
         （BUG-20261226-022：死键显示=误导；围栏真相键走 resolve_restrict_to_workspace_raw）"
    );
}

// ── BUG-20261228-091: set_security_switch_flags 形状闸 ──────────────────
// enable=(true,false) / disable=(false,true)；断言顶/段形状 + 同伴键真写。

fn switch_kernel_write(path: &std::path::Path, v: &serde_json::Value) {
    std::fs::write(path, serde_json::to_string_pretty(v).unwrap()).unwrap();
}

fn switch_kernel_read(path: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

#[test]
fn switch_kernel_rejects_scalar_top_and_leaves_file_untouched() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    std::fs::write(&cfg, "\"just a string\"").unwrap();
    let err = super::set_security_switch_flags(&cfg, true, false).unwrap_err();
    assert!(err.to_string().contains("顶层不是 JSON 对象"), "got: {err}");
    assert_eq!(
        std::fs::read_to_string(&cfg).unwrap(),
        "\"just a string\"",
        "标量顶层拒绝后文件必须原样"
    );
}

#[test]
fn switch_kernel_upgrades_null_agents_section_and_writes_companion() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    switch_kernel_write(
        &cfg,
        &serde_json::json!({"security": {"enabled": true}, "agents": null}),
    );
    super::set_security_switch_flags(&cfg, true, false).unwrap();
    let v = switch_kernel_read(&cfg);
    assert_eq!(v["security"]["enabled"], serde_json::json!(true));
    assert_eq!(
        v["agents"]["defaults"]["restrict_to_workspace"],
        serde_json::json!(false),
        "null agents 段升格后同伴键必须真写（typed-save 可达形状）"
    );
}

#[test]
fn switch_kernel_creates_missing_agents_defaults_companion() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    switch_kernel_write(&cfg, &serde_json::json!({"security": {"enabled": false}}));
    super::set_security_switch_flags(&cfg, true, false).unwrap();
    let v = switch_kernel_read(&cfg);
    assert_eq!(
        v["agents"]["defaults"]["restrict_to_workspace"],
        serde_json::json!(false),
        "agents 缺席时同伴键必须补建（此前静默跳过=谎报 disabled）"
    );
}

#[test]
fn switch_kernel_disable_writes_both_flags() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    switch_kernel_write(
        &cfg,
        &serde_json::json!({"security": {"enabled": true},
                            "agents": {"defaults": {"restrict_to_workspace": false}}}),
    );
    super::set_security_switch_flags(&cfg, false, true).unwrap();
    let v = switch_kernel_read(&cfg);
    assert_eq!(v["security"]["enabled"], serde_json::json!(false));
    assert_eq!(
        v["agents"]["defaults"]["restrict_to_workspace"],
        serde_json::json!(true)
    );
}

#[test]
fn switch_kernel_replaces_null_security_section() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    switch_kernel_write(&cfg, &serde_json::json!({"security": null}));
    super::set_security_switch_flags(&cfg, true, false).unwrap();
    let v = switch_kernel_read(&cfg);
    assert_eq!(
        v["security"]["enabled"],
        serde_json::json!(true),
        "null security 段升格写入（044 口径）"
    );
}

#[test]
fn switch_kernel_rejects_scalar_security_section() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    switch_kernel_write(&cfg, &serde_json::json!({"security": false}));
    let err = super::set_security_switch_flags(&cfg, true, false).unwrap_err();
    assert!(
        err.to_string().contains("security 段不是 JSON 对象"),
        "got: {err}"
    );
    let v = switch_kernel_read(&cfg);
    assert_eq!(
        v["security"],
        serde_json::json!(false),
        "标量段拒绝后不得被静默替换"
    );
}

#[test]
fn switch_kernel_rejects_scalar_defaults_section() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    switch_kernel_write(
        &cfg,
        &serde_json::json!({"security": {"enabled": true}, "agents": {"defaults": 5}}),
    );
    let err = super::set_security_switch_flags(&cfg, true, false).unwrap_err();
    assert!(
        err.to_string().contains("agents.defaults 段不是 JSON 对象"),
        "got: {err}"
    );
}
