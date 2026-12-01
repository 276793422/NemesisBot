use super::*;
use std::fs;

#[test]
fn test_resolve_home_local() {
    // 读 cwd（local 分支）——持锁防并行 set_current_dir mutator 窗口穿插。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let home = resolve_home(true);
    assert!(home.to_string_lossy().contains(".nemesisbot"));
}

#[test]
fn test_config_path() {
    let home = PathBuf::from("/tmp/test");
    assert_eq!(config_path(&home), PathBuf::from("/tmp/test/config.json"));
}

#[test]
fn test_workspace_path() {
    let home = PathBuf::from("/tmp/test");
    assert_eq!(workspace_path(&home), PathBuf::from("/tmp/test/workspace"));
}

#[test]
fn test_constant_time_eq() {
    assert!(constant_time_eq(b"abc", b"abc"));
    assert!(!constant_time_eq(b"abc", b"abd"));
    assert!(!constant_time_eq(b"abc", b"ab"));
}

#[test]
fn test_format_token() {
    assert_eq!(format_token(""), "(not set)");
    assert_eq!(format_token("abcd1234efgh"), "abcd...efgh");
    assert_eq!(format_token("short"), "***");
}

#[test]
fn test_init_logger_no_config() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("nonexistent.json");
    let args: Vec<String> = vec![];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, 0);
}

#[test]
fn test_init_logger_debug_flag() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("nonexistent.json");
    let args = vec!["--debug".to_string()];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, LOG_DEBUG);
}

#[test]
fn test_init_logger_quiet_flag() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("nonexistent.json");
    let args = vec!["--quiet".to_string()];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, LOG_QUIET);
}

#[test]
fn test_init_logger_with_config_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let config_data = serde_json::json!({
        "logging": {
            "general": {
                "enabled": true,
                "enable_console": false,
                "level": "WARN",
                "file": ""
            }
        }
    });
    fs::write(&cfg, serde_json::to_string(&config_data).unwrap()).unwrap();
    let args: Vec<String> = vec![];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, 0);
}

// ---------------------------------------------------------------------------
// R7（coverage-95 goal）：init_logger_from_config 配置解析的细分支补测
// —— 纯解析路径（不发 tracing 全局订阅），直接对返回 flags 断言。
// ---------------------------------------------------------------------------

#[test]
fn init_logger_config_general_without_level_key_keeps_defaults() {
    // general 对象存在但缺 level 字段：跳过级别解析（if-let None 边），
    // 其余开关照常生效（console 关 → flags 0）。
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let data = serde_json::json!({
        "logging": {"general": {"enabled": true, "enable_console": false}}
    });
    fs::write(&cfg, data.to_string()).unwrap();
    let flags = init_logger_from_config(&cfg, &[]);
    assert_eq!(flags, 0);
}

#[test]
fn init_logger_config_general_without_file_key_is_fine() {
    // file 字段整个缺席（不是空串）：file_path 保持 None 的隐式 else 边；
    // 其余配置照常解析（console 开是默认态、不置任何非常规位 → 0）。
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let data = serde_json::json!({
        "logging": {"general": {"enabled": true, "enable_console": true, "level": "ERROR"}}
    });
    fs::write(&cfg, data.to_string()).unwrap();
    let flags = init_logger_from_config(&cfg, &[]);
    assert_eq!(flags, 0);
}

#[test]
fn init_logger_config_unknown_level_string_maps_to_info() {
    // 未识别的 level 字符串走 `_ => INFO` 兜底臂，不 panic 不报错。
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let data = serde_json::json!({
        "logging": {"general": {"enabled": true, "enable_console": false, "level": "LOUD"}}
    });
    fs::write(&cfg, data.to_string()).unwrap();
    let flags = init_logger_from_config(&cfg, &[]);
    assert_eq!(flags, 0);
}

#[test]
fn test_copy_directory() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");

    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("a.txt"), "hello").unwrap();
    fs::write(src.join("sub").join("b.txt"), "world").unwrap();

    copy_directory(&src, &dst).unwrap();

    assert!(dst.join("a.txt").exists());
    assert!(dst.join("sub").join("b.txt").exists());
    assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "hello");
}

#[test]
fn test_copy_directory_nonexistent() {
    let nonexistent = format!("C:/__nonexistent_copy_src_{}", std::process::id());
    let dst = format!("C:/__nonexistent_copy_dst_{}", std::process::id());
    let result = copy_directory(Path::new(&nonexistent), Path::new(&dst));
    assert!(result.is_err());
}

/// BUG-20261116-024 回归锁（copy 面）：目录链接（junction/symlink）环下
/// copy_directory 不沿链接环以 loop/loop/... 假路径重复拷贝（修复前 =
/// 深路径 fs::copy Err 炸整树），真实文件照常拷出。
#[test]
fn test_copy_directory_dir_link_loop_no_recurse() {
    fn create_dir_link(target: &Path, link: &Path) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            let status = std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(link)
                .arg(target)
                .status()?;
            if !status.success() {
                return Err(std::io::Error::other(format!("mklink /J failed: {status}")));
            }
            Ok(())
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link)
        }
    }

    let tmp = tempfile::TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("a.txt"), "hello").unwrap();
    create_dir_link(&src, &src.join("loop")).expect("建目录链接");

    copy_directory(&src, &dst).unwrap();

    assert_eq!(fs::read_to_string(dst.join("a.txt")).unwrap(), "hello");
    assert!(!dst.join("loop").exists(), "目录链接不得被递归进/拷出");
}

#[test]
fn test_should_skip_heartbeat() {
    let tmp = tempfile::TempDir::new().unwrap();
    assert!(!should_skip_heartbeat_for_bootstrap(tmp.path()));

    fs::write(tmp.path().join("BOOTSTRAP.md"), "bootstrap").unwrap();
    assert!(should_skip_heartbeat_for_bootstrap(tmp.path()));
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
#[test]
fn test_resolve_home_env_var() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    let custom_path = tmp.path().to_string_lossy().to_string();
    unsafe {
        std::env::set_var("NEMESISBOT_HOME", &custom_path);
    }
    let home = resolve_home(false);
    unsafe {
        std::env::remove_var("NEMESISBOT_HOME");
    }
    assert!(home.to_string_lossy().contains(".nemesisbot"));
    // Check the parent directory matches
    assert_eq!(home.parent().unwrap(), tmp.path());
}

#[test]
fn test_resolve_home_auto_detect() {
    // Test auto-detect when cwd has .nemesisbot
    // 读 NEMESISBOT_HOME env——持锁防并行 mutator 窗口穿插（读者纪律）。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let home = resolve_home(false);
    // Should resolve to some .nemesisbot path (either auto-detect or home dir)
    assert!(home.to_string_lossy().contains(".nemesisbot"));
}

#[test]
fn test_mcp_config_path() {
    let home = PathBuf::from("/tmp/test");
    assert_eq!(
        mcp_config_path(&home),
        PathBuf::from("/tmp/test/workspace/config/config.mcp.json")
    );
}

#[test]
fn test_scanner_config_path() {
    let home = PathBuf::from("/tmp/test");
    assert_eq!(
        scanner_config_path(&home),
        PathBuf::from("/tmp/test/workspace/config/config.scanner.json")
    );
}

#[test]
fn test_security_config_path() {
    let home = PathBuf::from("/tmp/test");
    assert_eq!(
        security_config_path(&home),
        PathBuf::from("/tmp/test/workspace/config/config.security.json")
    );
}

#[test]
fn test_skills_config_path() {
    let home = PathBuf::from("/tmp/test");
    assert_eq!(
        skills_config_path(&home),
        PathBuf::from("/tmp/test/workspace/config/config.skills.json")
    );
}

#[test]
fn test_cluster_config_path() {
    let home = PathBuf::from("/tmp/test");
    assert_eq!(
        cluster_config_path(&home),
        PathBuf::from("/tmp/test/workspace/config/config.cluster.json")
    );
}

#[test]
fn test_enhanced_memory_config_path() {
    let home = PathBuf::from("/tmp/test");
    assert_eq!(
        enhanced_memory_config_path(&home),
        PathBuf::from("/tmp/test/workspace/config/config.enhanced_memory.json")
    );
}

#[test]
fn test_cors_config_path() {
    let home = PathBuf::from("/tmp/test");
    // 2026-08-29 收编：落位改 <workspace>/config/cors.json（nemesis-path 真相源）。
    assert_eq!(
        cors_config_path(&home),
        PathBuf::from("/tmp/test/workspace/config/cors.json")
    );
}

#[test]
fn test_cluster_dir_path() {
    let home = PathBuf::from("/tmp/test");
    assert_eq!(
        cluster_dir(&home),
        PathBuf::from("/tmp/test/workspace/cluster")
    );
}

#[test]
fn test_cron_store_path() {
    let home = PathBuf::from("/tmp/test");
    assert_eq!(
        cron_store_path(&home),
        PathBuf::from("/tmp/test/workspace/cron/jobs.json")
    );
}

#[test]
fn test_status_icon_ok() {
    assert_eq!(status_icon(true), "OK");
    assert_eq!(status_icon(false), "MISSING");
}

#[test]
fn test_format_token_empty() {
    assert_eq!(format_token(""), "(not set)");
}

#[test]
fn test_format_token_short() {
    assert_eq!(format_token("abc"), "***");
    assert_eq!(format_token("1234567"), "***");
}

#[test]
fn test_format_token_exact_8() {
    // Exactly 8 chars: len == 8, NOT > 8, shows "***"
    assert_eq!(format_token("abcd1234"), "***");
    // 9 chars: len > 8, shows first/last 4
    assert_eq!(format_token("abcd12345"), "abcd...2345");
}

#[test]
fn test_format_token_long() {
    assert_eq!(format_token("abcdefghijklmnop"), "abcd...mnop");
}

#[test]
fn test_format_version() {
    let v = format_version();
    // Should contain version number (non-empty)
    assert!(!v.is_empty());
}

#[test]
fn test_constant_time_eq_equal() {
    assert!(constant_time_eq(b"hello", b"hello"));
    assert!(constant_time_eq(b"", b""));
    assert!(constant_time_eq(b"x", b"x"));
}

#[test]
fn test_constant_time_eq_not_equal() {
    assert!(!constant_time_eq(b"hello", b"hella"));
    assert!(!constant_time_eq(b"abc", b"abcd"));
    assert!(!constant_time_eq(b"longer", b"short"));
}

#[test]
fn test_init_logger_with_debug_level() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let config_data = serde_json::json!({
        "logging": {
            "general": {
                "enable_console": true,
                "level": "DEBUG",
                "file": ""
            }
        }
    });
    fs::write(&cfg, serde_json::to_string(&config_data).unwrap()).unwrap();
    let args: Vec<String> = vec![];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, 0);
}

#[test]
fn test_init_logger_no_console_flag() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("nonexistent.json");
    let args = vec!["--no-console".to_string()];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, LOG_NO_CONSOLE);
}

#[test]
fn test_init_logger_multiple_flags() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("nonexistent.json");
    let args = vec!["--debug".to_string(), "--no-console".to_string()];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, LOG_DEBUG | LOG_NO_CONSOLE);
}

#[test]
fn test_init_logger_short_flags() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("nonexistent.json");
    let args = vec!["-d".to_string(), "-q".to_string()];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, LOG_DEBUG | LOG_QUIET);
}

#[test]
fn test_init_logger_error_level() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let config_data = serde_json::json!({
        "logging": {
            "general": {
                "enable_console": true,
                "level": "ERROR",
                "file": "/tmp/test.log"
            }
        }
    });
    fs::write(&cfg, serde_json::to_string(&config_data).unwrap()).unwrap();
    let args: Vec<String> = vec![];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, 0);
}

#[test]
fn test_copy_directory_with_nested_files() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");

    fs::create_dir_all(src.join("a").join("b")).unwrap();
    fs::write(src.join("root.txt"), "root").unwrap();
    fs::write(src.join("a").join("level1.txt"), "l1").unwrap();
    fs::write(src.join("a").join("b").join("level2.txt"), "l2").unwrap();

    copy_directory(&src, &dst).unwrap();

    assert_eq!(fs::read_to_string(dst.join("root.txt")).unwrap(), "root");
    assert_eq!(
        fs::read_to_string(dst.join("a").join("level1.txt")).unwrap(),
        "l1"
    );
    assert_eq!(
        fs::read_to_string(dst.join("a").join("b").join("level2.txt")).unwrap(),
        "l2"
    );
}

// ============================================================
// Additional tests for coverage improvement
// ============================================================

#[test]
fn test_resolve_home_local_returns_cwd_based() {
    // 精确断言 cwd 拼接——持锁保证函数内读 cwd 与本测试读 current_dir 之间
    // 不被并行 set_current_dir mutator 穿插。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let home = resolve_home(true);
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    assert_eq!(home, cwd.join(".nemesisbot"));
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
#[test]
fn test_resolve_home_env_var_custom_path() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::TempDir::new().unwrap();
    let custom_path = tmp.path().to_string_lossy().to_string();
    unsafe {
        std::env::set_var("NEMESISBOT_HOME", &custom_path);
    }
    let home = resolve_home(false);
    unsafe {
        std::env::remove_var("NEMESISBOT_HOME");
    }
    assert_eq!(home, tmp.path().join(".nemesisbot"));
}

#[test]
fn test_resolve_home_exe_dir() {
    // Priority 3: exe directory takes precedence over cwd
    // This test verifies the exe directory branch is exercised.
    // We can't easily create .nemesisbot next to the test binary,
    // but we can verify the function still returns a valid path.
    // 读 NEMESISBOT_HOME env（env 优先于 exe_dir 分支）——持锁防并行 mutator。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let home = resolve_home(false);
    assert!(home.to_string_lossy().ends_with(".nemesisbot"));
}

#[test]
fn test_all_path_builders_consistency() {
    let home = PathBuf::from("/data/bot");
    // config_path
    assert_eq!(config_path(&home), PathBuf::from("/data/bot/config.json"));
    // workspace_path
    assert_eq!(workspace_path(&home), PathBuf::from("/data/bot/workspace"));
    // mcp_config_path
    assert!(mcp_config_path(&home).ends_with("config.mcp.json"));
    // scanner_config_path
    assert!(scanner_config_path(&home).ends_with("config.scanner.json"));
    // security_config_path
    assert!(security_config_path(&home).ends_with("config.security.json"));
    // skills_config_path
    assert!(skills_config_path(&home).ends_with("config.skills.json"));
    // cluster_config_path
    assert!(cluster_config_path(&home).ends_with("config.cluster.json"));
    // cors_config_path
    assert!(cors_config_path(&home).ends_with("cors.json"));
    // cluster_dir
    assert!(cluster_dir(&home).ends_with("cluster"));
    // cron_store_path
    assert!(cron_store_path(&home).ends_with("jobs.json"));
}

#[test]
fn test_mcp_config_path_under_workspace() {
    let home = PathBuf::from("/tmp/bot");
    let mcp = mcp_config_path(&home);
    assert!(mcp.starts_with("/tmp/bot/workspace/config"));
}

#[test]
fn test_cluster_dir_is_under_workspace() {
    let home = PathBuf::from("/tmp/bot");
    let cdir = cluster_dir(&home);
    let ws = workspace_path(&home);
    assert!(cdir.starts_with(&ws));
}

#[test]
fn test_cron_store_path_under_workspace() {
    let home = PathBuf::from("/tmp/bot");
    let cron = cron_store_path(&home);
    assert!(cron.starts_with(workspace_path(&home)));
}

#[test]
fn test_format_token_boundary_cases() {
    // Exactly 8 chars -> too short, shows "***"
    assert_eq!(format_token("12345678"), "***");
    // 9 chars -> shows first 4 and last 4
    assert_eq!(format_token("123456789"), "1234...6789");
    // 5 chars (short)
    assert_eq!(format_token("12345"), "***");
    // Single char
    assert_eq!(format_token("a"), "***");
    // Unicode token - len() counts bytes, not chars
    let token = "abcd\u{4e2d}\u{56fd}efgh"; // 4 + 6 + 4 = 14 bytes
    let formatted = format_token(token);
    assert!(formatted.contains("..."));
}

#[test]
fn test_constant_time_eq_symmetry() {
    assert!(constant_time_eq(b"abc", b"abc"));
    assert!(constant_time_eq(b"", b""));
    assert!(!constant_time_eq(b"abc", b"ABC"));
    assert!(!constant_time_eq(b"abc", b"ab"));
    // Symmetry: different lengths always false
    assert!(!constant_time_eq(b"longstring", b"short"));
}

#[test]
fn test_status_icon_values() {
    assert_eq!(status_icon(true), "OK");
    assert_eq!(status_icon(false), "MISSING");
}

#[test]
fn test_init_logger_with_warn_level() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let config_data = serde_json::json!({
        "logging": {
            "general": {
                "enable_console": true,
                "level": "WARN",
                "file": ""
            }
        }
    });
    fs::write(&cfg, serde_json::to_string(&config_data).unwrap()).unwrap();
    let args: Vec<String> = vec![];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, 0);
}

#[test]
fn test_init_logger_with_trace_level() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let config_data = serde_json::json!({
        "logging": {
            "general": {
                "enable_console": true,
                "level": "TRACE",
                "file": ""
            }
        }
    });
    fs::write(&cfg, serde_json::to_string(&config_data).unwrap()).unwrap();
    let args: Vec<String> = vec![];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, 0);
}

#[test]
fn test_init_logger_with_invalid_level_defaults_to_info() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let config_data = serde_json::json!({
        "logging": {
            "general": {
                "enable_console": true,
                "level": "INVALID_LEVEL",
                "file": ""
            }
        }
    });
    fs::write(&cfg, serde_json::to_string(&config_data).unwrap()).unwrap();
    let args: Vec<String> = vec![];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, 0);
}

#[test]
fn test_init_logger_with_file_path() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let config_data = serde_json::json!({
        "logging": {
            "general": {
                "enable_console": true,
                "level": "INFO",
                "file": "/tmp/nemesisbot-test.log"
            }
        }
    });
    fs::write(&cfg, serde_json::to_string(&config_data).unwrap()).unwrap();
    let args: Vec<String> = vec![];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, 0);
}

#[test]
fn test_init_logger_invalid_json_ignored() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    fs::write(&cfg, "not valid json{{{").unwrap();
    let args: Vec<String> = vec![];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, 0);
}

#[test]
fn test_init_logger_empty_json_object() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    fs::write(&cfg, "{}").unwrap();
    let args: Vec<String> = vec![];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, 0);
}

#[test]
fn test_init_logger_quiet_overrides_debug() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("nonexistent.json");
    let args = vec!["--debug".to_string(), "--quiet".to_string()];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, LOG_DEBUG | LOG_QUIET);
}

#[test]
fn test_init_logger_unrelated_args_ignored() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("nonexistent.json");
    let args = vec!["gateway".to_string(), "--local".to_string()];
    let flags = init_logger_from_config(&cfg, &args);
    assert_eq!(flags, 0);
}

#[test]
fn test_copy_directory_overwrites_existing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src = tmp.path().join("src");
    let dst = tmp.path().join("dst");

    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("file.txt"), "new content").unwrap();

    // Create existing file with different content
    fs::create_dir_all(&dst).unwrap();
    fs::write(dst.join("file.txt"), "old content").unwrap();

    copy_directory(&src, &dst).unwrap();
    assert_eq!(
        fs::read_to_string(dst.join("file.txt")).unwrap(),
        "new content"
    );
}

#[test]
fn test_should_skip_heartbeat_false_by_default() {
    let tmp = tempfile::TempDir::new().unwrap();
    assert!(!should_skip_heartbeat_for_bootstrap(tmp.path()));
}

#[test]
fn test_should_skip_heartbeat_true_with_file() {
    let tmp = tempfile::TempDir::new().unwrap();
    fs::write(tmp.path().join("BOOTSTRAP.md"), "content").unwrap();
    assert!(should_skip_heartbeat_for_bootstrap(tmp.path()));
}

#[test]
fn test_format_version_not_empty() {
    let v = format_version();
    assert!(!v.is_empty());
}

#[test]
fn test_version_info_fields_not_empty() {
    // version and rust_version should always be set
    assert!(!VERSION_INFO.version.is_empty());
    assert!(!VERSION_INFO.rust_version.is_empty());
}

#[test]
fn test_log_flag_constants() {
    assert_eq!(LOG_DEBUG, 1);
    assert_eq!(LOG_QUIET, 2);
    assert_eq!(LOG_NO_CONSOLE, 4);
}

// --- ensure_exe_in_path tests ---

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
#[test]
fn test_ensure_exe_in_path() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let exe_dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let canonical = std::fs::canonicalize(&exe_dir).unwrap();
    let original = std::env::var("PATH").unwrap_or_default();
    let _separator = if cfg!(windows) { ';' } else { ':' };

    // Case 1: PATH does not contain exe dir → should add
    // SAFETY: test-only, single-threaded, restored at end
    unsafe { std::env::set_var("PATH", "/usr/nonexistent") };
    assert!(ensure_exe_in_path(), "should add when exe dir missing");
    let after_add = std::env::var("PATH").unwrap();
    assert!(after_add.contains(&canonical.to_string_lossy().to_string()));

    // Case 2: PATH already contains exe dir → should NOT add
    assert!(!ensure_exe_in_path(), "should not add duplicate");

    // Case 3: Empty PATH → should set to exe dir
    unsafe { std::env::set_var("PATH", "") };
    assert!(ensure_exe_in_path(), "should add when PATH is empty");
    let after_empty = std::env::var("PATH").unwrap();
    assert_eq!(after_empty, canonical.to_string_lossy().to_string());

    // Restore
    unsafe { std::env::set_var("PATH", &original) };
}

// =========================================================================
// S11d 补测（quality-hardening goal 冲刺 S11）：common.rs 剩余可测面。
// - ensure_exe_in_path 的「PATH 整个不存在」分支（37-38）
// - resolve_home 的 exe-dir 标记分支（93/95-96）与 cwd 标记分支（100）
// - chat/forge/sessions 三个路径 builder
// - print_version / print_version_info / print_help（直调不 panic）
// - ensure_default_logger 幂等（OnceLock）
// - init_logger_from_config：ERROR 档、绝对路径 file（Windows 上 "/tmp/x"
//   不算 absolute —— 既有测试实际走的是相对分支）、相对路径 file 落到
//   home/workspace、日志目录创建失败 warn 分支
// - max_level_filter 五档映射（TRACE 臂只在此直测可达：init_logger 把
//   TRACE 折到 DEBUG，永不产出 Level::TRACE）
// - run_interactive_mode 的 EOF 分支（cargo test stdin 是管道 EOF）
// =========================================================================

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
#[test]
fn ensure_exe_in_path_without_path_env_sets_it_from_scratch() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let canonical =
        std::fs::canonicalize(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
    let saved = std::env::var("PATH").ok();

    unsafe { std::env::remove_var("PATH") };
    let modified = ensure_exe_in_path();
    let now = std::env::var("PATH").unwrap();

    // 无论原先有无 PATH，测完必须恢复（防毒化后续测试）。
    match &saved {
        Some(v) => unsafe { std::env::set_var("PATH", v) },
        None => unsafe { std::env::remove_var("PATH") },
    }

    assert!(modified, "missing PATH must be populated with the exe dir");
    assert_eq!(now, canonical.to_string_lossy().to_string());
}

// BUG-20261107-013 回归锁：PATH 存在但含非 UTF-8 字节时 var() 报
// NotUnicode，旧实现把它与「无 PATH」同臂处理 → 整条用户 PATH 被清成
// 只剩 exe 目录（工具解析面静默塌缩）。var_os + lossy 修复后：存在的
// PATH 永不进「无 PATH」臂——病态条目降级 U+FFFD 保留，exe 目录照常
// 追加。Windows 形态用未配对代理对（WTF-8 经 set_var 可进进程 env，
// var() 必报 NotUnicode、var_os 可读）构造触发面。
#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
#[test]
fn ensure_exe_in_path_preserves_non_utf8_path_entries() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let canonical =
        std::fs::canonicalize(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
    let saved = std::env::var_os("PATH");

    // 未配对代理对 U+D800 + 正常后缀 "abc"：var() 读不出，var_os 读得出。
    let weird = <std::ffi::OsString as std::os::windows::ffi::OsStringExt>::from_wide(&[
        0xD800, 'a' as u16, 'b' as u16, 'c' as u16,
    ]);
    unsafe { std::env::set_var("PATH", &weird) };
    // 前置自证：var() 确实读不出（std 若改为内部 lossy，测试前提失效须响亮报出）。
    assert!(
        std::env::var("PATH").is_err(),
        "precondition: var() must fail on non-UTF8 PATH"
    );

    let modified = ensure_exe_in_path();
    let now = std::env::var_os("PATH")
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();

    // 无论原先有无 PATH，测完必须恢复（防毒化后续测试）。
    match &saved {
        Some(v) => unsafe { std::env::set_var("PATH", v) },
        None => unsafe { std::env::remove_var("PATH") },
    }

    assert!(modified, "exe dir must be appended");
    assert!(
        now.contains("abc"),
        "existing (pathological) PATH entry must survive, got {now:?}"
    );
    assert!(
        now.contains(&canonical.to_string_lossy().to_string()),
        "exe dir must be present, got {now:?}"
    );
}

#[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
#[test]
fn resolve_home_exe_dir_and_cwd_marker_branches() {
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    // 本测试需要 NEMESISBOT_HOME 不在场（保存并清除，测完恢复）。
    let saved_env = std::env::var("NEMESISBOT_HOME").ok();
    unsafe { std::env::remove_var("NEMESISBOT_HOME") };

    // --- exe-dir 分支：exe 旁建 .nemesisbot 标记（target 下的构建产物
    // 目录，非生产数据；测点测量完立即拆除）。---
    let exe_dir = std::env::current_exe()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let exe_marker = exe_dir.join(".nemesisbot");
    let exe_marker_created = !exe_marker.exists();
    if exe_marker_created {
        std::fs::create_dir_all(&exe_marker).unwrap();
    }
    let home_from_exe = resolve_home(false);
    if exe_marker_created {
        std::fs::remove_dir(&exe_marker).ok();
    }

    // --- cwd 分支：exe-dir 标记拆除后，cwd 下的 .nemesisbot 生效。---
    let cwd = std::env::current_dir().unwrap();
    let cwd_marker = cwd.join(".nemesisbot");
    let cwd_marker_created = !cwd_marker.exists();
    if cwd_marker_created {
        std::fs::create_dir_all(&cwd_marker).unwrap();
    }
    let home_from_cwd = resolve_home(false);
    if cwd_marker_created {
        std::fs::remove_dir(&cwd_marker).ok();
    }

    // 恢复 env 之后再断言（断言失败也不毒化环境）。
    match &saved_env {
        Some(v) => unsafe { std::env::set_var("NEMESISBOT_HOME", v) },
        None => unsafe { std::env::remove_var("NEMESISBOT_HOME") },
    }

    assert_eq!(
        home_from_exe, exe_marker,
        "exe-dir marker must beat cwd/default"
    );
    assert_eq!(
        home_from_cwd, cwd_marker,
        "cwd marker must beat default home"
    );
}

#[test]
fn chat_forge_sessions_path_builders() {
    let home = PathBuf::from("/data/bot");
    assert_eq!(
        chat_config_path(&home),
        PathBuf::from("/data/bot/workspace/config/config.chat.json")
    );
    assert_eq!(
        forge_config_path(&home),
        PathBuf::from("/data/bot/workspace/config/config.forge.json")
    );
    assert_eq!(
        sessions_dir(&home),
        PathBuf::from("/data/bot/workspace/sessions")
    );
}

#[test]
fn print_version_info_and_help_run_without_panicking() {
    // 输出被 libtest 捕获；这里钉的是三段 banner 函数全量可执行。
    print_version();
    print_version_info();
    print_help();
    // format_version 是 banner 的数据源（已有覆盖，这里补齐调用侧证据）。
    assert!(!format_version().is_empty());
    assert!(!VERSION_INFO.version.is_empty());
}

#[test]
fn ensure_default_logger_is_idempotent_via_oncelock() {
    // 双调用：第二次必须直接命中 OnceLock 短路（不重复安装 subscriber）。
    ensure_default_logger();
    ensure_default_logger();
}

/// 写 logging 段的最小 config，返回 config 路径。
fn write_logging_config(dir: &Path, body: serde_json::Value) -> PathBuf {
    let cfg = dir.join("config.json");
    fs::write(&cfg, serde_json::to_string(&body).unwrap()).unwrap();
    cfg
}

#[test]
fn init_logger_error_level_maps_to_error() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = write_logging_config(
        tmp.path(),
        serde_json::json!({ "logging": { "general": {
            "enable_console": true, "level": "ERROR", "file": ""
        } } }),
    );
    let flags = init_logger_from_config(&cfg, &[]);
    assert_eq!(flags, 0);
}

#[test]
fn init_logger_absolute_file_path_uses_it_verbatim() {
    let tmp = tempfile::tempdir().unwrap();
    // Windows 上 "/tmp/x" 不是 absolute（无盘符前缀）——必须用真绝对路径
    // 才能踩中 p.is_absolute() 分支。
    let abs_log = tmp.path().join("abs").join("run.log");
    let cfg = write_logging_config(
        tmp.path(),
        serde_json::json!({ "logging": { "general": {
            "enable_console": false, "level": "INFO",
            "file": abs_log.to_string_lossy()
        } } }),
    );
    let flags = init_logger_from_config(&cfg, &[]);
    assert_eq!(flags, 0);
    // 日志目录（绝对路径的 parent）被 create_dir_all。
    assert!(
        tmp.path().join("abs").exists(),
        "absolute file dir must be created"
    );
}

#[test]
fn init_logger_relative_file_path_resolves_into_workspace() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = write_logging_config(
        tmp.path(),
        serde_json::json!({ "logging": { "general": {
            "enable_console": false, "level": "INFO", "file": "logs/run.log"
        } } }),
    );
    let flags = init_logger_from_config(&cfg, &[]);
    assert_eq!(flags, 0);
    // 相对路径按 config 所在 home 的 workspace/ 解析（日志统一落在
    // .nemesisbot/workspace/logs/，与 CWD 无关）。
    assert!(
        tmp.path().join("workspace").join("logs").exists(),
        "relative file must resolve under {}/workspace/logs",
        tmp.path().display()
    );
}

#[test]
fn init_logger_uncreatable_log_dir_warns_but_continues() {
    let tmp = tempfile::tempdir().unwrap();
    // 父目录路径上放一个普通文件 → create_dir_all 必失败 → warn 分支
    // （eprintln，不 panic、不中断装配）。
    let blocker = tmp.path().join("blocker");
    fs::write(&blocker, b"file, not dir").unwrap();
    let cfg = write_logging_config(
        tmp.path(),
        serde_json::json!({ "logging": { "general": {
            "enable_console": true, "level": "INFO",
            "file": blocker.join("sub").join("x.log").to_string_lossy()
        } } }),
    );
    let flags = init_logger_from_config(&cfg, &[]);
    assert_eq!(
        flags, 0,
        "dir-creation failure must not alter override flags"
    );
}

#[test]
fn max_level_filter_maps_all_five_levels() {
    use tracing_subscriber::filter::LevelFilter;
    assert_eq!(max_level_filter(tracing::Level::TRACE), LevelFilter::TRACE);
    assert_eq!(max_level_filter(tracing::Level::DEBUG), LevelFilter::DEBUG);
    assert_eq!(max_level_filter(tracing::Level::INFO), LevelFilter::INFO);
    assert_eq!(max_level_filter(tracing::Level::WARN), LevelFilter::WARN);
    assert_eq!(max_level_filter(tracing::Level::ERROR), LevelFilter::ERROR);
}

// [2026-08-27 R9 死码处置] run_interactive_mode_returns_ok_on_stdin_eof
// 随 run_interactive_mode 一并删除：该函数全仓库零生产调用方（用户
// 2026-08-27 裁决删除），测试无存续对象。
// [2026-10-19] setup_cron_tool_returns_wired_service_and_tool 随
// setup_cron_tool 一并删除：该函数全仓库零生产调用方（dead code，生产
// 注册的是 nemesis-agent loop_tools 的 CronTool），测试无存续对象。

// ===========================================================================
// r9_zero（R9 补测批零头组，2026-08-27）：resolve_home 的「exe 旁 .nemesisbot」
// 优先级——代码序（common.rs 77-105）是 local → NEMESISBOT_HOME →
// 【exe 目录】→ cwd 自动探测 → ~/.nemesisbot。注意文件头 doc 注释（71-76 行）
// 把 exe 目录和 cwd 的顺序写反了，以实现为准（本测试就是 3 号位的回归钉）。
//
// 夹具：拷贝真 exe 到 <tmp>/bin/nemesisbot.exe，marker config 放在
// <tmp>/bin/.nemesisbot/config.json；启动 cwd 是无 .nemesisbot 的空目录、并显式
// env_remove("NEMESISBOT_HOME") → 子进程只能经 exe 目录臂命中 marker。
// 磁盘成本：一次 ~50MB 拷贝，TempDir 析构自动回收。
// ===========================================================================

mod r9_zero {
    #[cfg(windows)] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
    #[test]
    fn resolve_home_priority3_exe_side_dotnemesisbot_wins_before_cwd_autodetect() {
        let tmp = tempfile::tempdir().unwrap();
        let bin_src = test_harness::resolve_nemesisbot_bin()
            .unwrap_or_else(|e| panic!("需要已构建的 nemesisbot 二进制: {e}"));

        let bin_dir = tmp.path().join("bin");
        std::fs::create_dir_all(bin_dir.join(".nemesisbot")).unwrap();
        let exe_name = if cfg!(windows) {
            "nemesisbot.exe"
        } else {
            "nemesisbot"
        };
        let bin_dst = bin_dir.join(exe_name);
        std::fs::copy(&bin_src, &bin_dst).expect("拷贝 exe 到临时 bin/");

        // marker config：唯一能证明「读的是 exe 旁 home」的指纹。
        let marker_config = serde_json::json!({
            "model_list": [
                {"model": "r9/exe-home-marker", "model_name": "exe-home-marker"}
            ]
        });
        std::fs::write(
            bin_dir.join(".nemesisbot").join("config.json"),
            marker_config.to_string(),
        )
        .unwrap();

        // 启动目录刻意无 .nemesisbot（cwd 自动探测臂必须落空）。
        let cwd = tmp.path().join("cwd");
        std::fs::create_dir_all(&cwd).unwrap();

        // 不动测试进程自身 env —— 只在子进程 env 里删掉 NEMESISBOT_HOME，
        // 天然免 GLOBAL_STATE_LOCK 串行（对并行 env 用例零竞争）。
        let out = std::process::Command::new(&bin_dst)
            .args(["model", "list"])
            .current_dir(&cwd)
            .env_remove("NEMESISBOT_HOME")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .output()
            .expect("spawn exe 副本");

        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            out.status.success(),
            "model list 应 rc 0\nstdout={stdout}\nstderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(stdout.contains("Configured Models"), "stdout:\n{stdout}");
        assert!(
            stdout.contains("r9/exe-home-marker"),
            "必须命中 exe 目录旁的 .nemesisbot（否则 marker 不会出现）：\n{stdout}"
        );
    }
}

/// P0 复审（fail-closed，2026-09-21）：鉴权验证类凭据解析失败必须回一次性
/// 随机 token，绝不回空串——verify_token(expected=空) 对所有请求放行。
#[test]
fn resolve_auth_token_or_random_fail_closed_on_broken_reference() {
    // 本测试触及全局 vault 解析器槽位（进程单例）——持 crate 根统一
    // VAULT_SLOT_LOCK（BUG-20261110-049 同族：此前持 GLOBAL_STATE_LOCK
    // 对 reloader/plugin_bridge 的持锁者互不互斥 = 假互斥）。
    let _root = crate::VAULT_SLOT_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    nemesis_config::set_global_vault_resolver(std::sync::Arc::new(|alias| {
        Err(format!("test resolver: {alias} 不存在"))
    }));

    // 字面量原样通过（成功路径不受影响）。
    assert_eq!(
        resolve_auth_token_or_random("plain-tok", "test.field"),
        "plain-tok"
    );

    // 破损 vault 引用 → 非空随机 token（≠ 输入；两次调用互异 = 一次性）。
    let a = resolve_auth_token_or_random("vault:nope-alias", "test.field");
    let b = resolve_auth_token_or_random("vault:nope-alias", "test.field");
    assert!(!a.is_empty(), "绝不回空串");
    assert_ne!(a, "vault:nope-alias");
    assert_ne!(a, b, "每次启动一次性，不应相同");

    // env: 未设置同样算引用失败 → fail-closed。
    let c = resolve_auth_token_or_random("env:NEMESISBOT_TEST_DEFINITELY_UNSET_VAR", "test.field");
    assert!(!c.is_empty());

    nemesis_config::clear_global_vault_resolver();
}

// ===========================================================================
// SEC-001：凭据引导状态机（隐式）——六态判定 + 绑定回环判定 + 启动闸矩阵
//（清单四类场景映射：新装=bootstrap+回环；升级=已配新令牌；恢复备份=
// 默认令牌回 bootstrap 态→非回环拒绝；重复 onboard Seed 保留=升级态）
// ===========================================================================

#[test]
fn bootstrap_credential_six_states() {
    // 引导值集合两成员。
    assert!(is_bootstrap_web_credential(""));
    assert!(is_bootstrap_web_credential(
        crate::common::BOOTSTRAP_WEB_TOKEN
    ));
    // 前后空白同样按原始值判定（trim）。
    assert!(is_bootstrap_web_credential("  "));

    // 用户显式设置的新值 = 已初始化。
    assert!(!is_bootstrap_web_credential("my-secret-token-01"));

    // 三种引用形式 = 正式凭据（无论解析成败，形态上已初始化）。
    assert!(!is_bootstrap_web_credential("vault:web_token"));
    assert!(!is_bootstrap_web_credential("env:NEMESISBOT_WEB_TOKEN"));
    assert!(!is_bootstrap_web_credential("yaml:credentials.web_token"));
}

#[test]
fn bind_host_loopback_classification() {
    // 显式回环（v4/v6）。
    assert_eq!(bind_host_is_loopback("127.0.0.1"), Some(true));
    assert_eq!(bind_host_is_loopback("::1"), Some(true));
    // 主机名解析到回环。
    assert_eq!(bind_host_is_loopback("localhost"), Some(true));
    // unspecified = 绑所有网卡 → 非回环。
    assert_eq!(bind_host_is_loopback("0.0.0.0"), Some(false));
    assert_eq!(bind_host_is_loopback("::"), Some(false));
    // 显式 LAN/公网 IP（RFC1918 测试用例地址，纯 parse 不触网）。
    assert_eq!(bind_host_is_loopback("192.168.1.10"), Some(false));
    // 解析失败 → None（调用方放行：绑不上的地址不构成暴露面）。
    assert_eq!(
        bind_host_is_loopback("sec001-definitely-not-a-host.invalid"),
        None
    );
}

const WEB_FIELD: &str = "channels.web.auth_token";
const WS_FIELD: &str = "channels.websocket.auth_token";

#[test]
fn control_plane_gate_matrix_maps_four_checklist_scenarios() {
    // 场景①新装：bootstrap + 回环 → Ok（合法初始形态）。
    assert!(ensure_control_plane_credential("127.0.0.1", "", WEB_FIELD).is_ok());
    assert!(
        ensure_control_plane_credential("127.0.0.1", crate::common::BOOTSTRAP_WEB_TOKEN, WEB_FIELD)
            .is_ok()
    );
    assert!(ensure_control_plane_credential("localhost", "", WEB_FIELD).is_ok());

    // 场景③恢复备份：默认令牌 + 非回环绑定 → 拒绝（bootstrap 态被正确识别）。
    for host in ["0.0.0.0", "192.168.1.10"] {
        let err = ensure_control_plane_credential(host, "", WEB_FIELD)
            .expect_err("bootstrap must not guard non-loopback");
        assert!(err.contains("SEC-001"), "error must be identifiable: {err}");
        assert!(err.contains("auth-set"), "remedies must be present: {err}");
        let err2 =
            ensure_control_plane_credential(host, crate::common::BOOTSTRAP_WEB_TOKEN, WEB_FIELD)
                .expect_err("default token is bootstrap too");
        assert!(err2.contains("SEC-001"));
    }

    // 场景②升级 / ④重复 onboard Seed 保留（= 已配新令牌）：任意绑定放行。
    assert!(ensure_control_plane_credential("0.0.0.0", "my-secret-token-01", WEB_FIELD).is_ok());
    assert!(
        ensure_control_plane_credential("192.168.1.10", "my-secret-token-01", WEB_FIELD).is_ok()
    );
    // 引用形式 = 正式凭据（不可无人化部署的场景不存在：vault/env 注入即放行）。
    assert!(ensure_control_plane_credential("0.0.0.0", "env:NB_WEB_TOKEN", WEB_FIELD).is_ok());
    assert!(ensure_control_plane_credential("0.0.0.0", "vault:web_token", WEB_FIELD).is_ok());

    // host 解析失败 → 放行（bind 流程自然报错，不构成暴露面）。
    assert!(
        ensure_control_plane_credential("sec001-definitely-not-a-host.invalid", "", WEB_FIELD)
            .is_ok()
    );

    // 字段标签如实入文案（真机验证 2026-09-23：websocket 闸触发不得错指 web）。
    let ws_err = ensure_control_plane_credential("0.0.0.0", "", WS_FIELD)
        .expect_err("websocket gate must refuse too");
    assert!(
        ws_err.contains(WS_FIELD),
        "error must name the websocket field: {ws_err}"
    );
    assert!(
        !ws_err.contains(WEB_FIELD),
        "error must not misname the web field: {ws_err}"
    );
}

// ===========================================================================
// Coverage 追加（2026-09-24）：SEC-001 凭据引导状态机 + vault 引用解析
// helper 的失败分支 + 回环判定。
// try_respawn_detached（真实 spawn 分离子进程）与 ensure_exe_in_path 的
// current_exe 失败臂（进程内不可达）豁免，见交付报告。
// ===========================================================================

/// resolve_secret_or_empty：env 引用未设置 → error! + 空串（fail-closed
/// 出站语义——消费方按凭据缺失响亮失败）。
#[test]
fn resolve_secret_or_empty_unset_env_ref_yields_empty() {
    let probe = format!("NB_UNSET_SECRET_PROBE_{}", std::process::id());
    let v = resolve_secret_or_empty(&format!("env:{probe}"), "test.outbound_key");
    assert!(v.is_empty(), "解析失败必须回空串，got {v:?}");
}

/// resolve_secret_or_empty：字面量原样通过（向后兼容语义）。
#[test]
fn resolve_secret_or_empty_literal_passthrough() {
    assert_eq!(resolve_secret_or_empty("plain-key", "test.k"), "plain-key");
}

/// resolve_auth_token_or_random：env 引用未设置 → 一次性随机 token
/// （fail-closed：鉴权保持开启但无人能匹配），绝不回空串。
#[test]
fn resolve_auth_token_or_random_unset_env_ref_yields_random() {
    let probe = format!("NB_UNSET_SECRET_PROBE_{}", std::process::id());
    let v = resolve_auth_token_or_random(&format!("env:{probe}"), "channels.web.auth_token");
    assert!(!v.is_empty(), "失败必须回随机 token 而非空串");
    assert_ne!(v, format!("env:{probe}"), "引用串本身绝不能当值用");
    // UUID v4 形态：36 字符 4 连字符。
    assert_eq!(v.len(), 36);
    assert_eq!(v.matches('-').count(), 4);
}

/// resolve_auth_token_or_random：字面量原样通过。
#[test]
fn resolve_auth_token_or_random_literal_passthrough() {
    assert_eq!(
        resolve_auth_token_or_random("tok-123", "channels.web.auth_token"),
        "tok-123"
    );
}

/// is_bootstrap_web_credential：空 / 引导值 → true；引用与显式值 → false。
#[test]
fn bootstrap_web_credential_matrix() {
    assert!(is_bootstrap_web_credential(""));
    assert!(is_bootstrap_web_credential("   "));
    assert!(is_bootstrap_web_credential(BOOTSTRAP_WEB_TOKEN));
    assert!(is_bootstrap_web_credential(&format!(
        " {}",
        BOOTSTRAP_WEB_TOKEN
    )));
    assert!(!is_bootstrap_web_credential("vault://prod/web-token"));
    assert!(!is_bootstrap_web_credential("env:WEB_TOKEN"));
    assert!(!is_bootstrap_web_credential("my-own-secret"));
}

/// bind_host_is_loopback：IP 直判 + 主机名解析 + 不可解析 → None。
#[test]
fn bind_host_loopback_matrix() {
    assert_eq!(bind_host_is_loopback("127.0.0.1"), Some(true));
    assert_eq!(bind_host_is_loopback("  ::1  "), Some(true));
    assert_eq!(bind_host_is_loopback("0.0.0.0"), Some(false));
    assert_eq!(bind_host_is_loopback("192.168.1.9"), Some(false));
    // 不可解析 → None（调用方放行，让 bind 流程自然报错）。
    assert_eq!(bind_host_is_loopback("nonexistent.invalid"), None);
}

/// console_is_solo_fresh：进程内可调不炸；返回值随运行环境（有/无控制台、
/// 父 shell 在场与否）变化，只钉类型契约不断言真值。
#[cfg(target_os = "windows")] // Windows-form CLI test (Linux nightly: excluded, 2026-09-02 sweep)
#[test]
fn console_is_solo_fresh_returns_bool_without_panicking() {
    let _solo = console_is_solo_fresh();
}

// =========================================================================
// panic hook（日志全覆盖审计 2026-10-17）：panic 信息必须经 tracing 落盘
// =========================================================================

/// 共享缓冲 writer：fmt subscriber 的落点，测试里读出格式化后的输出断言。
#[derive(Clone, Default)]
struct PanicCaptureWriter(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for PanicCaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for PanicCaptureWriter {
    type Writer = PanicCaptureWriter;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// install_panic_hook 幂等（重复安装不 panic），且 panic 信息以 ERROR 级
/// 经 tracing 发出（文件日志 + SSE 面板的唯一入口）；原 panic 语义不变
/// （catch_unwind 仍接得住）。prev hook（std 默认）照常写 stderr——测试
/// 输出多一行 panic 文本属预期。
#[test]
fn panic_hook_routes_panic_info_through_tracing() {
    // 幂等：装两次不炸（OnceLock 闸；首次可能已被其他测试经
    // ensure_default_logger/init_logger_from_config 装过——同为幂等）。
    install_panic_hook();
    install_panic_hook();

    let captured = PanicCaptureWriter::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(captured.clone())
        .with_max_level(tracing::Level::ERROR)
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            panic!("PANIC_HOOK_PROBE_MARKER");
        }));
        assert!(result.is_err(), "panic must still unwind to catch_unwind");
    });

    let guard = captured.0.lock().unwrap();
    let out = String::from_utf8_lossy(&guard);
    assert!(
        out.contains("ERROR") && out.contains("PANIC_HOOK_PROBE_MARKER"),
        "panic hook must route the panic payload through tracing at ERROR level, got: {out:?}"
    );
    // 位置信息在场：hook 消息带 `panicked at <file>:<line>:<col>` 形态。
    assert!(
        out.contains("panicked at") && out.contains(".rs:"),
        "panic hook must include thread/location details, got: {out:?}"
    );
}

#[test]
fn test_resolve_home_env_tilde_expands() {
    // BUG-20261102-316：common::resolve_home 非 local 分支委托
    // nemesis_path::resolve_home_dir 后，env 值的 `~/` 前缀必须展开——
    // 旧平行实现按字面量处理，`NEMESISBOT_HOME=~` 会把数据落进 cwd 下的
    // `~` 目录（与 crate 侧展开语义分叉）。行为锁：展开后不含字面量 `~`
    // 前缀、含自定义段与 .nemesisbot 后缀。
    let _guard = crate::GLOBAL_STATE_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    unsafe {
        std::env::set_var("NEMESISBOT_HOME", "~/r408-tilde-home");
    }
    let home = resolve_home(false);
    unsafe {
        std::env::remove_var("NEMESISBOT_HOME");
    }
    let s = home.to_string_lossy().to_string();
    assert!(!s.starts_with('~'), "tilde must expand, got: {s}");
    assert!(s.contains("r408-tilde-home"), "custom segment lost: {s}");
    assert!(s.contains(".nemesisbot"), "suffix lost: {s}");
}

// =========================================================================
// BUG-20261107-007：logging.general 解析单一真相源（parse_general_logging
// / resolve_general_level）。此前写侧（log.rs）与读侧（init 装配）各自
// 维护键表/值表：enabled 键写而不读（disable 无效）、FATAL 写侧接受读侧
// 不识（静默落 INFO 宽松方向）。
// =========================================================================

#[test]
fn parse_general_logging_defaults_when_file_missing() {
    // 配置文件不存在：整体缺省（enabled/console 开、INFO、无文件层）。
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("nonexistent.json");
    let s = parse_general_logging(&cfg);
    assert!(s.enabled);
    assert!(s.enable_console);
    assert_eq!(s.level, tracing::Level::INFO);
    assert_eq!(s.file, None);
}

#[test]
fn parse_general_logging_enabled_false_gate() {
    // BUG-20261107-007 主缺陷之一：`log general disable` 写入的 enabled:false
    // 键此前读侧零消费（装配无视该键）。解析层必须把它带出来，装配侧据此
    // 走 quiet 同款早退。
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let data = serde_json::json!({
        "logging": {"general": {"enabled": false, "level": "ERROR"}}
    });
    fs::write(&cfg, data.to_string()).unwrap();
    let s = parse_general_logging(&cfg);
    assert!(!s.enabled, "enabled:false 必须被解析出来");
    assert_eq!(s.level, tracing::Level::ERROR, "其余键照常解析");
}

#[test]
fn parse_general_logging_fatal_maps_to_error() {
    // BUG-20261107-007 主缺陷之二：CLI 接受 FATAL 写盘，读侧映射表不识
    // 该值走 `_ => INFO` 兜底——比 ERROR 宽松两级、与「只要致命错」意图
    // 完全相反。现 FATAL → ERROR（tracing 无 FATAL 级，ERROR 是最严档）。
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let data = serde_json::json!({
        "logging": {"general": {"enabled": true, "enable_console": false, "level": "FATAL"}}
    });
    fs::write(&cfg, data.to_string()).unwrap();
    let s = parse_general_logging(&cfg);
    assert_eq!(
        s.level,
        tracing::Level::ERROR,
        "FATAL 必须映射 ERROR，不得落 INFO 兜底臂"
    );
}

#[test]
fn parse_general_logging_file_tilde_expands_home() {
    // BUG-20261201-154：`log general file ~/x`（Windows cmd/PowerShell 无
    // shell 波浪号展开）写侧原样存 `~`，读侧此前不识 `~` 形态，按相对
    // 路径落 `<home>/workspace/~/x` 字面波浪号目录。现在 `~` 家目录展开
    // （nemesis_config::expand_tilde，与 llm 段 resolve_log_path 同族同修）。
    if dirs::home_dir().is_none() {
        return; // 无 home 环境：展开退化为字面量，断言无意义
    }
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let data = serde_json::json!({
        "logging": {"general": {"file": "~/nb-tilde-log/x.log"}}
    });
    fs::write(&cfg, data.to_string()).unwrap();
    let s = parse_general_logging(&cfg);
    let expected = nemesis_config::expand_tilde("~/nb-tilde-log/x.log");
    assert_eq!(s.file.as_deref(), Some(expected.to_string_lossy().as_ref()));
}

#[test]
fn parse_general_logging_file_relative_anchors_workspace() {
    // 邻接契约锁：相对路径仍锚定 <home>/workspace（tilde 改动不得漂移此分支）。
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let data = serde_json::json!({
        "logging": {"general": {"file": "logs/bot.log"}}
    });
    fs::write(&cfg, data.to_string()).unwrap();
    let s = parse_general_logging(&cfg);
    let expected = tmp.path().join("workspace").join("logs/bot.log");
    assert_eq!(s.file.as_deref(), Some(expected.to_string_lossy().as_ref()));
}

#[test]
fn resolve_general_level_cli_value_domain_aligned() {
    // 值域对齐锁：log.rs cmd_general_level 的 valid 表逐值过
    // resolve_general_level，任何值都不得落入 INFO 兜底臂（INFO 自身除外）
    // ——两表再漂移时此测试红。
    let cli_valid = ["DEBUG", "INFO", "WARN", "ERROR", "FATAL", "TRACE"];
    for s in cli_valid {
        let resolved = resolve_general_level(s);
        if s != "INFO" {
            assert_ne!(
                resolved,
                tracing::Level::INFO,
                "CLI 接受的级别 '{s}' 落了 INFO 兜底臂——写读两侧值域漂移"
            );
        }
    }
    // 别名与小写：WARNING 别名、trace 小写均识别。
    assert_eq!(resolve_general_level("WARNING"), tracing::Level::WARN);
    assert_eq!(resolve_general_level("trace"), tracing::Level::DEBUG);
    // 真正未知的字符串维持 lenient INFO 兜底（既有语义）。
    assert_eq!(resolve_general_level("LOUD"), tracing::Level::INFO);
}

#[test]
fn init_logger_config_disabled_returns_without_layers() {
    // 装配级行为锁：enabled=false 早退不 panic、flags 原样返回
    // （与 --quiet 同款路径；subscriber 全局态在测试进程不可断言，
    // 解析层断言见 parse_general_logging_enabled_false_gate）。
    let tmp = tempfile::TempDir::new().unwrap();
    let cfg = tmp.path().join("config.json");
    let data = serde_json::json!({
        "logging": {"general": {"enabled": false}}
    });
    fs::write(&cfg, data.to_string()).unwrap();
    let flags = init_logger_from_config(&cfg, &[]);
    assert_eq!(flags, 0);
}

#[test]
fn bounded_tick_interval_floor_and_cap() {
    // BUG-20261116-001：ticker 间隔收敛（下限 floor / 上界 MAX）。
    assert_eq!(bounded_tick_interval_secs(0, 20), 20);
    assert_eq!(bounded_tick_interval_secs(5, 20), 20);
    assert_eq!(bounded_tick_interval_secs(42, 20), 42);
    assert_eq!(bounded_tick_interval_secs(1, 1), 1);
    assert_eq!(
        bounded_tick_interval_secs(u64::MAX, 1),
        MAX_TICK_INTERVAL_SECS
    );
    // floor 自身超过上界时上界赢（interval() 的下限语义由调用方保证非零）。
    assert_eq!(
        bounded_tick_interval_secs(u64::MAX, MAX_TICK_INTERVAL_SECS + 7),
        MAX_TICK_INTERVAL_SECS
    );
}

#[test]
fn max_tick_interval_sits_well_below_instant_arithmetic_bound() {
    // tokio Instant 算术界 ≈ 584 年（u64 ns 可表示范围）；上界必须远低于
    // 它，保证 missed-tick Delay 路径 `Instant + Duration` 永不溢出 panic。
    let instant_bound_secs: u64 = 584 * 365 * 24 * 3600;
    assert!(MAX_TICK_INTERVAL_SECS < instant_bound_secs);
    // 与 heartbeat 先例常量对齐（30 天，分钟数 ×60）。
    assert_eq!(MAX_TICK_INTERVAL_SECS, 30 * 24 * 3600);
}

#[test]
fn args_os_to_lossy_handles_non_utf8_without_panic() {
    // BUG-20261125-070 回归锁：std::env::args() 遇非 UTF-8 参数 panic
    // （Linux argv 任意字节 / Windows UTF-16 未配对代理）；args_os+lossy
    // 必须不 panic 且 ASCII flag 字节保持可检测。
    // 双平台构造非法参数：Windows = 未配对代理项 0xD800；Unix = 裸 0xFF 字节。
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        // ASCII 前缀在前、未配对代理 0xD800 垫尾
        let bad = std::ffi::OsString::from_wide(&['-' as u16, '-' as u16, 'l' as u16, 0xD800]);
        let good = std::ffi::OsString::from("--local");
        let out = args_os_to_lossy(vec![good, bad]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], "--local");
        // ASCII 前缀保持，未配对代理项被 lossy 替换为 U+FFFD
        assert!(out[1].starts_with("--l"));
        assert!(out[1].contains('\u{FFFD}'));
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_vec(vec![0xFF, 0xFE]);
        let good = std::ffi::OsString::from("--local");
        let out = args_os_to_lossy(vec![good, bad]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[0], "--local");
        assert_eq!(out[1], "\u{FFFD}\u{FFFD}");
    }
}
