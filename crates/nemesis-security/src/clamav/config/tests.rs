use super::*;

#[test]
fn test_generate_clamd_config() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = DaemonConfig {
        config_file: dir.path().join("clamd.conf").to_string_lossy().to_string(),
        database_dir: dir.path().join("db").to_string_lossy().to_string(),
        listen_addr: "127.0.0.1:3310".to_string(),
        temp_dir: dir.path().join("tmp").to_string_lossy().to_string(),
        ..Default::default()
    };
    generate_clamd_config(&cfg).unwrap();
    let content = fs::read_to_string(&cfg.config_file).unwrap();
    assert!(content.contains("TCPSocket 3310"));
    assert!(content.contains("ScanPE yes"));
}

#[test]
fn test_generate_freshclam_config() {
    let dir = tempfile::tempdir().unwrap();
    let config_file = dir
        .path()
        .join("freshclam.conf")
        .to_string_lossy()
        .to_string();
    let db_dir = dir.path().join("db").to_string_lossy().to_string();
    generate_freshclam_config(&db_dir, &config_file, "").unwrap();
    let content = fs::read_to_string(&config_file).unwrap();
    assert!(content.contains("DatabaseMirror database.clamav.net"));
}

#[test]
fn test_empty_config_path_fails() {
    let cfg = DaemonConfig::default();
    assert!(generate_clamd_config(&cfg).is_err());
}

#[test]
fn test_daemon_config_defaults() {
    let cfg = DaemonConfig::default();
    assert!(cfg.clamav_path.is_empty());
    assert!(cfg.config_file.is_empty());
    assert!(cfg.database_dir.is_empty());
    assert_eq!(cfg.listen_addr, "127.0.0.1:3310");
    assert!(cfg.temp_dir.is_empty());
    assert_eq!(cfg.startup_timeout_secs, 120);
}

#[test]
fn test_generate_clamd_config_custom_port() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = DaemonConfig {
        config_file: dir.path().join("clamd.conf").to_string_lossy().to_string(),
        listen_addr: "0.0.0.0:9999".to_string(),
        ..Default::default()
    };
    generate_clamd_config(&cfg).unwrap();
    let content = fs::read_to_string(&cfg.config_file).unwrap();
    assert!(content.contains("TCPSocket 9999"));
    assert!(content.contains("TCPAddr 0.0.0.0"));
}

#[test]
fn test_generate_clamd_config_includes_scan_options() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = DaemonConfig {
        config_file: dir.path().join("clamd.conf").to_string_lossy().to_string(),
        listen_addr: "127.0.0.1:3310".to_string(),
        ..Default::default()
    };
    generate_clamd_config(&cfg).unwrap();
    let content = fs::read_to_string(&cfg.config_file).unwrap();
    assert!(content.contains("ScanPE yes"));
    assert!(content.contains("ScanELF yes"));
    assert!(content.contains("ScanArchive yes"));
    assert!(content.contains("MaxScanSize 100M"));
    assert!(content.contains("MaxFileSize 50M"));
}

#[test]
fn test_generate_freshclam_config_creates_db_dir() {
    let dir = tempfile::tempdir().unwrap();
    let db_dir = dir.path().join("database");
    let config_file = dir
        .path()
        .join("freshclam.conf")
        .to_string_lossy()
        .to_string();
    generate_freshclam_config(&db_dir.to_string_lossy(), &config_file, "").unwrap();
    assert!(db_dir.exists());
    let content = fs::read_to_string(&config_file).unwrap();
    assert!(content.contains("DatabaseMirror database.clamav.net"));
    assert!(content.contains("Checks 24"));
}

#[test]
fn test_generate_freshclam_config_empty_path_fails() {
    let result = generate_freshclam_config("/tmp", "", "");
    assert!(result.is_err());
}

#[test]
fn test_detect_clamav_path_returns_none_or_some() {
    // Just verify it doesn't panic; actual result depends on environment
    let _ = detect_clamav_path();
}

#[test]
fn test_generate_clamd_config_with_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = DaemonConfig {
        config_file: dir.path().join("clamd.conf").to_string_lossy().to_string(),
        database_dir: dir.path().join("db").to_string_lossy().to_string(),
        temp_dir: dir.path().join("tmp").to_string_lossy().to_string(),
        listen_addr: "127.0.0.1:3310".to_string(),
        ..Default::default()
    };
    generate_clamd_config(&cfg).unwrap();
    let content = fs::read_to_string(&cfg.config_file).unwrap();
    assert!(content.contains("DatabaseDirectory"));
    assert!(content.contains("TemporaryDirectory"));
}

#[test]
fn test_generate_clamd_config_empty_listen_addr() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = DaemonConfig {
        config_file: dir.path().join("clamd.conf").to_string_lossy().to_string(),
        listen_addr: String::new(),
        ..Default::default()
    };
    generate_clamd_config(&cfg).unwrap();
    let content = fs::read_to_string(&cfg.config_file).unwrap();
    // Should use default 127.0.0.1:3310
    assert!(content.contains("TCPSocket 3310"));
    assert!(content.contains("TCPAddr 127.0.0.1"));
}

#[test]
fn test_generate_clamd_config_no_colon_in_addr() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = DaemonConfig {
        config_file: dir.path().join("clamd.conf").to_string_lossy().to_string(),
        listen_addr: "onlyhost".to_string(),
        ..Default::default()
    };
    generate_clamd_config(&cfg).unwrap();
    let content = fs::read_to_string(&cfg.config_file).unwrap();
    assert!(content.contains("TCPAddr onlyhost"));
    assert!(content.contains("TCPSocket 3310")); // default port
}

#[test]
fn test_generate_clamd_config_empty_db_and_temp() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = DaemonConfig {
        config_file: dir.path().join("clamd.conf").to_string_lossy().to_string(),
        database_dir: String::new(),
        temp_dir: String::new(),
        listen_addr: "127.0.0.1:3310".to_string(),
        ..Default::default()
    };
    generate_clamd_config(&cfg).unwrap();
    let content = fs::read_to_string(&cfg.config_file).unwrap();
    assert!(!content.contains("DatabaseDirectory"));
    assert!(!content.contains("TemporaryDirectory"));
}

#[test]
fn test_generate_freshclam_config_empty_db_dir() {
    let dir = tempfile::tempdir().unwrap();
    let config_file = dir
        .path()
        .join("freshclam.conf")
        .to_string_lossy()
        .to_string();
    generate_freshclam_config("", &config_file, "").unwrap();
    let content = fs::read_to_string(&config_file).unwrap();
    assert!(content.contains("DatabaseMirror"));
    // No DatabaseDirectory line
    assert!(!content.contains("DatabaseDirectory"));
}

#[test]
fn test_generate_clamd_config_invalid_path() {
    // BUG-20261209-023：原字面 /nonexistent/deep/path/config.conf 是真实写入
    // 目标——generate_clamd_config 会 create_dir_all 父目录并落盘（本机驱动
    // 器根 C:\nonexistent 污染源之一，并翻转其他测试的「路径不存在」前提）。
    // 改 tempdir 嵌套子路径，同样覆盖 create_dir_all 父目录链，随 Drop 清理。
    let dir = tempfile::tempdir().unwrap();
    let cfg = DaemonConfig {
        config_file: dir
            .path()
            .join("deep/path/config.conf")
            .to_string_lossy()
            .to_string(),
        listen_addr: "127.0.0.1:3310".to_string(),
        ..Default::default()
    };
    // 父目录按需创建——嵌套链一次建齐，确定性成功。
    generate_clamd_config(&cfg).unwrap();
    assert!(std::path::Path::new(&cfg.config_file).exists());
}

#[test]
fn test_generate_clamd_config_includes_log_file() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("logs").join("clamd.log");
    let cfg = DaemonConfig {
        config_file: dir.path().join("clamd.conf").to_string_lossy().to_string(),
        log_file: log_path.to_string_lossy().to_string(),
        ..Default::default()
    };
    generate_clamd_config(&cfg).unwrap();
    let content = fs::read_to_string(&cfg.config_file).unwrap();
    // Path is forward-slashed — backslashes break clamd's conf parser on Windows.
    let expected = log_path.to_string_lossy().replace('\\', "/");
    assert!(content.contains(&format!("LogFile {}", expected)));
}

#[test]
fn test_generate_clamd_config_omits_log_file_when_empty() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = DaemonConfig {
        config_file: dir.path().join("clamd.conf").to_string_lossy().to_string(),
        ..Default::default()
    };
    generate_clamd_config(&cfg).unwrap();
    let content = fs::read_to_string(&cfg.config_file).unwrap();
    // No bare "LogFile " directive line. ("\nLogFile " avoids matching the
    // unrelated "LogFileMaxSize" key, which contains "LogFile" as a substring.)
    assert!(!content.contains("\nLogFile "));
}

#[test]
fn test_generate_freshclam_config_includes_update_log_file() {
    let dir = tempfile::tempdir().unwrap();
    let config_file = dir
        .path()
        .join("freshclam.conf")
        .to_string_lossy()
        .to_string();
    let log_path = dir.path().join("logs").join("freshclam.log");
    generate_freshclam_config("", &config_file, &log_path.to_string_lossy()).unwrap();
    let content = fs::read_to_string(&config_file).unwrap();
    // freshclam uses UpdateLogFile, not LogFile.
    let expected = log_path.to_string_lossy().replace('\\', "/");
    assert!(content.contains(&format!("UpdateLogFile {}", expected)));
}

// ============================================================
// Parent-dir / write-error branches (coverage push)
// ============================================================

#[test]
fn test_generate_clamd_config_creates_nested_parent() {
    // 嵌套父目录不存在 → create_dir_all 真创建。
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("conf").join("deep").join("clamd.conf");
    let cfg = DaemonConfig {
        config_file: nested.to_string_lossy().to_string(),
        listen_addr: "127.0.0.1:3310".to_string(),
        ..Default::default()
    };
    generate_clamd_config(&cfg).unwrap();
    assert!(nested.exists());
}

#[test]
fn test_generate_clamd_config_parent_is_file_errors() {
    // 父路径是个文件 → create_dir_all Err → "create config dir"。
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker.txt");
    std::fs::write(&blocker, "i am a file").unwrap();
    let cfg = DaemonConfig {
        config_file: blocker.join("clamd.conf").to_string_lossy().to_string(),
        ..Default::default()
    };
    let err = generate_clamd_config(&cfg).unwrap_err();
    assert!(err.contains("create config dir"), "{err}");
}

#[test]
fn test_generate_clamd_config_write_target_is_dir_errors() {
    // config_file 指向已存在的目录 → fs::write Err → "write clamd.conf"。
    let dir = tempfile::tempdir().unwrap();
    let cfg = DaemonConfig {
        config_file: dir.path().to_string_lossy().to_string(),
        ..Default::default()
    };
    let err = generate_clamd_config(&cfg).unwrap_err();
    assert!(err.contains("write clamd.conf"), "{err}");
}

#[test]
fn test_generate_freshclam_config_creates_nested_parent() {
    let dir = tempfile::tempdir().unwrap();
    let nested = dir.path().join("conf").join("deep").join("freshclam.conf");
    let db_dir = dir.path().join("database");
    generate_freshclam_config(&db_dir.to_string_lossy(), &nested.to_string_lossy(), "").unwrap();
    assert!(nested.exists());
    assert!(db_dir.is_dir(), "db dir must be created");
    let content = fs::read_to_string(&nested).unwrap();
    assert!(content.contains("DatabaseDirectory"));
}

#[test]
fn test_generate_freshclam_config_parent_is_file_errors() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker.txt");
    std::fs::write(&blocker, "i am a file").unwrap();
    let err = generate_freshclam_config("", &blocker.join("freshclam.conf").to_string_lossy(), "")
        .unwrap_err();
    assert!(err.contains("create config dir"), "{err}");
}

#[test]
fn test_generate_freshclam_config_write_target_is_dir_errors() {
    let dir = tempfile::tempdir().unwrap();
    let err = generate_freshclam_config("", &dir.path().to_string_lossy(), "").unwrap_err();
    assert!(err.contains("write freshclam.conf"), "{err}");
}

#[test]
fn generate_clamd_config_empty_path_errors() {
    let cfg = DaemonConfig {
        config_file: String::new(),
        ..Default::default()
    };
    let e = generate_clamd_config(&cfg).unwrap_err();
    assert!(e.contains("config file path is required"), "{e}");
}

#[test]
fn generate_freshclam_config_empty_path_errors() {
    let e = generate_freshclam_config("db", "", "log").unwrap_err();
    assert!(e.contains("config file path is required"), "{e}");
}

#[test]
fn detect_clamav_path_only_returns_dir_with_clamd_exe() {
    if let Some(dir) = detect_clamav_path() {
        let exe = if cfg!(target_os = "windows") {
            "clamd.exe"
        } else {
            "clamd"
        };
        assert!(
            std::path::Path::new(&dir).join(exe).exists(),
            "detect_clamav_path returned {dir} without {exe}"
        );
    }
}
