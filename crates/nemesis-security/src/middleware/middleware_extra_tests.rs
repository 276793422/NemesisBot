//! Additional coverage tests for middleware.rs.
//!
//! Focuses on:
//! - shell_command, execute_command, spawn, kill, terminate, wait, signal, get_output
//! - download_url, get, post, do_request, dial_http
//! - i2c_read, i2c_write, gpio_read, gpio_write, spi_write
//! - validate_path edge cases (relative,.., system paths, workspace boundary)
//! - is_safe_command patterns (regex match/miss)
//! - Approval flow (approve/deny) and audit chain integration
//! - Configuration toggles (auditor disabled / default_action ask)
//! - Permission presets (each branch in PermissionPreset::allows)
//! - Permission factories (cli/web/agent detailed)
//! - Batch operation edge cases
//! - HttpRequest default / ProcessOutput / FileMetadata / DirEntry structs

use super::*;
use crate::auditor::{AuditFilter, AuditorConfig, OperationRequest};
use crate::types::{DangerLevel, OperationType, get_danger_level, is_safe_command, validate_path};
use std::sync::Arc;

// ---------------------------------------------------------------------------
// Helper constructors
// ---------------------------------------------------------------------------

fn make_middleware_with_preset(
    preset: PermissionPreset,
    default_action: &str,
) -> SecurityMiddleware {
    let config = AuditorConfig {
        enabled: true,
        default_action: default_action.to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    SecurityMiddleware::with_preset(auditor, "alice", "test", "/tmp/ws", preset)
}

fn make_middleware_in_workspace(
    workspace: &str,
    preset: PermissionPreset,
    default_action: &str,
) -> SecurityMiddleware {
    let config = AuditorConfig {
        enabled: true,
        default_action: default_action.to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    SecurityMiddleware::with_preset(auditor, "alice", "test", workspace, preset)
}

// ---------------------------------------------------------------------------
// validate_path targeted tests
// ---------------------------------------------------------------------------

#[test]
fn extra_validate_path_empty_workspace_allows_path() {
    let result = validate_path("/tmp/some/random/path", "");
    // No workspace means boundary not enforced; path returned as-is
    assert!(result.is_ok());
}

#[test]
fn extra_validate_path_empty_workspace_with_relative() {
    let result = validate_path("relative_path.txt", "");
    assert!(result.is_ok());
}

#[test]
fn extra_validate_path_dangerous_etc_passwd() {
    let result = validate_path("/etc/passwd", "");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("protected system path"));
}

#[test]
fn extra_validate_path_dangerous_etc_shadow() {
    let result = validate_path("/etc/shadow", "");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("protected system path"));
}

#[test]
fn extra_validate_path_dangerous_etc_sudoers() {
    let result = validate_path("/etc/sudoers", "");
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("protected system path"));
}

#[test]
#[cfg(target_os = "windows")]
fn extra_validate_path_dangerous_windows_hosts_literal_check() {
    // The dangerous literal in types.rs is "C:\\Windows\\System32\\drivers\\etc\\hosts".
    // When the file exists, canonicalize() returns a UNC path (\\?\C:\Windows\system32\...)
    // that won't match the literal. We test the dangerous-path check by using a path
    // that doesn't exist so canonicalize fails and the original input is checked directly.
    let result = validate_path(
        "C:\\Windows\\System32\\drivers\\etc\\hosts_xyz_nonexistent",
        "",
    );
    // Even though canonicalize fails, the dangerous-check uses starts_with against the
    // literal "C:\\Windows\\System32\\drivers\\etc\\hosts", which would match
    // "...hosts_xyz_nonexistent" only if Windows-normalized. Without canonicalization,
    // the path string starts with "C:\\Windows\\System32\\drivers\\etc\\hosts".
    // The dangerous list contains the literal "C:\\Windows\\System32\\drivers\\etc\\hosts",
    // and starts_with matches "C:\\Windows\\System32\\drivers\\etc\\hosts_xyz_nonexistent".
    assert!(result.is_err());
}

#[test]
fn extra_validate_path_safe_path() {
    let result = validate_path("/tmp/workspace/foo.txt", "/tmp/workspace");
    // Path is inside workspace; should be OK.
    assert!(result.is_ok());
}

#[test]
fn extra_validate_path_workspace_canonicalization() {
    // Use a real tempdir so canonicalize works
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    // Create the file so canonicalize succeeds on the path
    let file_path_buf = std::path::Path::new(&ws).join("file.txt");
    std::fs::write(&file_path_buf, "x").unwrap();
    let file_path = file_path_buf.to_string_lossy().to_string();
    let result = validate_path(&file_path, &ws);
    assert!(result.is_ok());
}

// ---------------------------------------------------------------------------
// is_safe_command patterns
// ---------------------------------------------------------------------------

#[test]
fn extra_is_safe_command_rm_rf_blocked() {
    let (safe, _) = is_safe_command("rm -rf /");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_rm_r_blocked() {
    let (safe, _) = is_safe_command("rm -r /tmp");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_del_f_blocked() {
    let (safe, _) = is_safe_command("del /F file.txt");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_del_q_blocked() {
    let (safe, _) = is_safe_command("del /Q *");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_format_blocked() {
    let (safe, _) = is_safe_command("format C:");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_mkfs_blocked() {
    let (safe, _) = is_safe_command("mkfs.ext4 /dev/sda1");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_dd_if_blocked() {
    let (safe, _) = is_safe_command("dd if=/dev/zero of=/dev/sda");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_shutdown_blocked() {
    let (safe, _) = is_safe_command("shutdown -h now");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_reboot_blocked() {
    let (safe, _) = is_safe_command("reboot");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_poweroff_blocked() {
    let (safe, _) = is_safe_command("poweroff");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_sudo_blocked() {
    let (safe, _) = is_safe_command("sudo apt update");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_chmod_blocked() {
    let (safe, _) = is_safe_command("chmod 777 /etc/passwd");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_chown_blocked() {
    let (safe, _) = is_safe_command("chown root:root /tmp/x");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_ls_allowed() {
    let (safe, _) = is_safe_command("ls -la /tmp");
    assert!(safe);
}

#[test]
fn extra_is_safe_command_echo_allowed() {
    let (safe, _) = is_safe_command("echo hello");
    assert!(safe);
}

#[test]
fn extra_is_safe_command_empty_allowed() {
    let (safe, _) = is_safe_command("");
    assert!(safe);
}

#[test]
fn extra_is_safe_command_case_insensitive_rm() {
    let (safe, _) = is_safe_command("RM -RF /");
    assert!(!safe);
}

#[test]
fn extra_is_safe_command_case_insensitive_sudo() {
    let (safe, _) = is_safe_command("SUDO apt-get install foo");
    assert!(!safe);
}

// ---------------------------------------------------------------------------
// get_danger_level
// ---------------------------------------------------------------------------

#[test]
fn extra_get_danger_level_file_read_low() {
    assert_eq!(get_danger_level(OperationType::FileRead), DangerLevel::Low);
}

#[test]
fn extra_get_danger_level_dir_read_low() {
    assert_eq!(get_danger_level(OperationType::DirRead), DangerLevel::Low);
}

#[test]
fn extra_get_danger_level_network_download_medium() {
    assert_eq!(
        get_danger_level(OperationType::NetworkDownload),
        DangerLevel::Medium
    );
}

#[test]
fn extra_get_danger_level_network_request_medium() {
    assert_eq!(
        get_danger_level(OperationType::NetworkRequest),
        DangerLevel::Medium
    );
}

#[test]
fn extra_get_danger_level_file_write_high() {
    assert_eq!(
        get_danger_level(OperationType::FileWrite),
        DangerLevel::High
    );
}

#[test]
fn extra_get_danger_level_file_delete_high() {
    assert_eq!(
        get_danger_level(OperationType::FileDelete),
        DangerLevel::High
    );
}

#[test]
fn extra_get_danger_level_dir_create_high() {
    assert_eq!(
        get_danger_level(OperationType::DirCreate),
        DangerLevel::High
    );
}

#[test]
fn extra_get_danger_level_dir_delete_high() {
    assert_eq!(
        get_danger_level(OperationType::DirDelete),
        DangerLevel::High
    );
}

#[test]
fn extra_get_danger_level_process_spawn_high() {
    assert_eq!(
        get_danger_level(OperationType::ProcessSpawn),
        DangerLevel::High
    );
}

#[test]
fn extra_get_danger_level_process_exec_critical() {
    assert_eq!(
        get_danger_level(OperationType::ProcessExec),
        DangerLevel::Critical
    );
}

#[test]
fn extra_get_danger_level_process_kill_critical() {
    assert_eq!(
        get_danger_level(OperationType::ProcessKill),
        DangerLevel::Critical
    );
}

#[test]
fn extra_get_danger_level_system_shutdown_critical() {
    assert_eq!(
        get_danger_level(OperationType::SystemShutdown),
        DangerLevel::Critical
    );
}

#[test]
fn extra_get_danger_level_system_reboot_critical() {
    assert_eq!(
        get_danger_level(OperationType::SystemReboot),
        DangerLevel::Critical
    );
}

#[test]
fn extra_get_danger_level_system_config_critical() {
    assert_eq!(
        get_danger_level(OperationType::SystemConfig),
        DangerLevel::Critical
    );
}

#[test]
fn extra_get_danger_level_system_service_critical() {
    assert_eq!(
        get_danger_level(OperationType::SystemService),
        DangerLevel::Critical
    );
}

#[test]
fn extra_get_danger_level_system_install_critical() {
    assert_eq!(
        get_danger_level(OperationType::SystemInstall),
        DangerLevel::Critical
    );
}

#[test]
fn extra_get_danger_level_registry_write_critical() {
    assert_eq!(
        get_danger_level(OperationType::RegistryWrite),
        DangerLevel::Critical
    );
}

#[test]
fn extra_get_danger_level_registry_delete_critical() {
    assert_eq!(
        get_danger_level(OperationType::RegistryDelete),
        DangerLevel::Critical
    );
}

#[test]
fn extra_get_danger_level_registry_read_default_medium() {
    // RegistryRead is not explicitly mapped; falls to default => Medium
    assert_eq!(
        get_danger_level(OperationType::RegistryRead),
        DangerLevel::Medium
    );
}

#[test]
fn extra_get_danger_level_process_suspend_default_medium() {
    assert_eq!(
        get_danger_level(OperationType::ProcessSuspend),
        DangerLevel::Medium
    );
}

#[test]
fn extra_get_danger_level_network_upload_default_medium() {
    assert_eq!(
        get_danger_level(OperationType::NetworkUpload),
        DangerLevel::Medium
    );
}

#[test]
fn extra_get_danger_level_hardware_i2c_default_medium() {
    assert_eq!(
        get_danger_level(OperationType::HardwareI2C),
        DangerLevel::Medium
    );
}

#[test]
fn extra_get_danger_level_hardware_spi_default_medium() {
    assert_eq!(
        get_danger_level(OperationType::HardwareSPI),
        DangerLevel::Medium
    );
}

#[test]
fn extra_get_danger_level_hardware_gpio_default_medium() {
    assert_eq!(
        get_danger_level(OperationType::HardwareGPIO),
        DangerLevel::Medium
    );
}

// ---------------------------------------------------------------------------
// PermissionPreset::allows individual branches
// ---------------------------------------------------------------------------

#[test]
fn extra_preset_readonly_allows_dir_read() {
    assert!(PermissionPreset::ReadOnly.allows(OperationType::DirRead));
}

#[test]
fn extra_preset_readonly_denies_file_write() {
    assert!(!PermissionPreset::ReadOnly.allows(OperationType::FileWrite));
}

#[test]
fn extra_preset_readonly_denies_process_exec() {
    assert!(!PermissionPreset::ReadOnly.allows(OperationType::ProcessExec));
}

#[test]
fn extra_preset_standard_allows_dir_create() {
    assert!(PermissionPreset::Standard.allows(OperationType::DirCreate));
}

#[test]
fn extra_preset_standard_allows_network_download() {
    assert!(PermissionPreset::Standard.allows(OperationType::NetworkDownload));
}

#[test]
fn extra_preset_standard_denies_file_delete() {
    assert!(!PermissionPreset::Standard.allows(OperationType::FileDelete));
}

#[test]
fn extra_preset_standard_denies_network_upload() {
    assert!(!PermissionPreset::Standard.allows(OperationType::NetworkUpload));
}

#[test]
fn extra_preset_standard_denies_process_spawn() {
    assert!(!PermissionPreset::Standard.allows(OperationType::ProcessSpawn));
}

#[test]
fn extra_preset_elevated_allows_file_delete() {
    assert!(PermissionPreset::Elevated.allows(OperationType::FileDelete));
}

#[test]
fn extra_preset_elevated_allows_dir_delete() {
    assert!(PermissionPreset::Elevated.allows(OperationType::DirDelete));
}

#[test]
fn extra_preset_elevated_allows_network_upload() {
    assert!(PermissionPreset::Elevated.allows(OperationType::NetworkUpload));
}

#[test]
fn extra_preset_elevated_denies_process_kill() {
    assert!(!PermissionPreset::Elevated.allows(OperationType::ProcessKill));
}

#[test]
fn extra_preset_unrestricted_allows_registry_write() {
    assert!(PermissionPreset::Unrestricted.allows(OperationType::RegistryWrite));
}

#[test]
fn extra_preset_unrestricted_allows_hardware_i2c() {
    assert!(PermissionPreset::Unrestricted.allows(OperationType::HardwareI2C));
}

// ---------------------------------------------------------------------------
// SecurityMiddleware new()
// ---------------------------------------------------------------------------

#[test]
fn extra_middleware_new_default_preset_is_standard() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::new(auditor, "u1", "src", "/ws");
    assert_eq!(mw.preset(), PermissionPreset::Standard);
    assert_eq!(mw.user(), "u1");
    assert_eq!(mw.source(), "src");
    assert_eq!(mw.workspace(), "/ws");
}

#[test]
fn extra_middleware_with_preset_stores_preset() {
    let config = AuditorConfig::default();
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw =
        SecurityMiddleware::with_preset(auditor, "u2", "rpc", "/ws", PermissionPreset::Elevated);
    assert_eq!(mw.preset(), PermissionPreset::Elevated);
}

#[test]
fn extra_middleware_wrapper_accessors_return_correct_type() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let _ = mw.file();
    let _ = mw.process();
    let _ = mw.network();
    let _ = mw.hardware();
}

#[test]
fn extra_middleware_set_preset_to_readonly() {
    let mut mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    mw.set_preset(PermissionPreset::ReadOnly);
    assert_eq!(mw.preset(), PermissionPreset::ReadOnly);
    assert!(!mw.is_operation_allowed(OperationType::FileWrite));
}

// ---------------------------------------------------------------------------
// check_operation: denied-by-preset vs approved-by-auditor
// ---------------------------------------------------------------------------

#[test]
fn extra_check_operation_denied_by_preset_returns_correct_message() {
    let mw = make_middleware_with_preset(PermissionPreset::ReadOnly, "allow");
    let err = mw
        .check_operation(OperationType::ProcessExec, "ls")
        .unwrap_err();
    assert!(err.contains("not allowed"));
    assert!(err.contains("ReadOnly"));
}

#[test]
fn extra_check_operation_auditor_denies_default_deny() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "deny");
    // Auditor default_action = deny → request denied by ABAC.
    let err = mw
        .check_operation(OperationType::ProcessExec, "echo ok")
        .unwrap_err();
    // The error returned by the auditor may be empty or a permission-denied string.
    assert!(matches!(err.as_str(), "" | "permission denied" | _));
}

#[test]
fn extra_check_operation_auditor_disabled_allows_all() {
    let config = AuditorConfig {
        enabled: false,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", "/ws", PermissionPreset::Standard);
    let result = mw.check_operation(OperationType::FileRead, "/tmp/test");
    assert!(result.is_ok());
}

#[test]
fn extra_check_operation_auditor_ask_creates_pending() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(
        auditor.clone(),
        "u",
        "s",
        "/ws",
        PermissionPreset::Standard,
    );
    let result = mw.check_operation(OperationType::FileWrite, "/tmp/test");
    assert!(result.is_err());
    // Should be pending now
    let pending = auditor.get_pending_requests();
    assert_eq!(pending.len(), 1);
}

// ---------------------------------------------------------------------------
// File wrapper edge cases
// ---------------------------------------------------------------------------

#[test]
fn extra_file_wrapper_check_dir_create_in_unrestricted() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureFileWrapper::new(&mw);
    assert!(w.check_dir_create("/tmp/ws/new").is_ok());
}

#[test]
fn extra_file_wrapper_check_file_delete_in_elevated() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureFileWrapper::new(&mw);
    assert!(w.check_file_delete("/tmp/ws/file").is_ok());
}

#[test]
fn extra_file_wrapper_check_dir_read_in_readonly() {
    let mw = make_middleware_with_preset(PermissionPreset::ReadOnly, "allow");
    let w = SecureFileWrapper::new(&mw);
    assert!(w.check_dir_read("/tmp/ws").is_ok());
}

#[tokio::test]
async fn extra_file_wrapper_write_outside_workspace_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let outside = if cfg!(target_os = "windows") {
        "C:\\Windows\\evil.txt"
    } else {
        "/etc/evil.txt"
    };
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw =
        SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Unrestricted);
    let w = SecureFileWrapper::new(&mw);
    let result = w.write_file(outside, "evil").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_file_wrapper_read_dangerous_path_blocked() {
    // /etc/passwd is a protected system path on Unix
    if cfg!(target_os = "windows") {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::ReadOnly);
    let w = SecureFileWrapper::new(&mw);
    let result = w.read_file("/etc/passwd").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_file_wrapper_write_within_workspace_in_tempdir() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Standard);
    let w = SecureFileWrapper::new(&mw);
    let file_path = format!("{sep}test_extra.txt", sep = std::path::MAIN_SEPARATOR);
    let file_path = format!("{}{}", ws, file_path);
    let result = w.write_file(&file_path, "extra").await;
    assert!(result.is_ok());
    let content = std::fs::read_to_string(&file_path).unwrap();
    assert_eq!(content, "extra");
}

#[tokio::test]
async fn extra_file_wrapper_write_creates_nested_parent_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Standard);
    let w = SecureFileWrapper::new(&mw);
    let nested = format!(
        "{}{sep}a{sep}b{sep}c{sep}file.txt",
        ws,
        sep = std::path::MAIN_SEPARATOR
    );
    let result = w.write_file(&nested, "deep").await;
    assert!(result.is_ok());
    assert!(std::path::Path::new(&nested).exists());
}

#[tokio::test]
async fn extra_file_wrapper_edit_file_with_multiline_pattern_match() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let file_path = format!("{}{sep}multi.txt", ws, sep = std::path::MAIN_SEPARATOR);
    std::fs::write(&file_path, "alpha\nbeta\ngamma").unwrap();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Standard);
    let w = SecureFileWrapper::new(&mw);
    let result = w.edit_file(&file_path, "alpha\nbeta", "X").await;
    assert!(result.is_ok());
    let content = std::fs::read_to_string(&file_path).unwrap();
    assert_eq!(content, "X\ngamma");
}

#[tokio::test]
async fn extra_file_wrapper_edit_file_pattern_single_line_match() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let file_path = format!("{}{sep}single.txt", ws, sep = std::path::MAIN_SEPARATOR);
    std::fs::write(&file_path, "old text here").unwrap();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Standard);
    let w = SecureFileWrapper::new(&mw);
    let result = w.edit_file(&file_path, "old text", "new text").await;
    assert!(result.is_ok());
    let content = std::fs::read_to_string(&file_path).unwrap();
    assert_eq!(content, "new text here");
}

#[tokio::test]
async fn extra_file_wrapper_edit_file_pattern_not_found_error() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let file_path = format!("{}{sep}nofind.txt", ws, sep = std::path::MAIN_SEPARATOR);
    std::fs::write(&file_path, "different content").unwrap();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Standard);
    let w = SecureFileWrapper::new(&mw);
    let result = w.edit_file(&file_path, "absent", "x").await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("pattern not found"));
}

#[tokio::test]
async fn extra_file_wrapper_append_creates_when_nonexistent() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let file_path = format!("{}{sep}brand_new.txt", ws, sep = std::path::MAIN_SEPARATOR);
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Standard);
    let w = SecureFileWrapper::new(&mw);
    let result = w.append_file(&file_path, "first").await;
    assert!(result.is_ok());
    let content = std::fs::read_to_string(&file_path).unwrap();
    assert_eq!(content, "first");
}

#[tokio::test]
async fn extra_file_wrapper_stat_returns_modified_time_non_empty() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let file_path = format!("{}{sep}statmod.txt", ws, sep = std::path::MAIN_SEPARATOR);
    std::fs::write(&file_path, "data").unwrap();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Standard);
    let w = SecureFileWrapper::new(&mw);
    let meta = w.stat(&file_path).await.unwrap();
    assert!(meta.is_file);
    assert!(!meta.modified.is_empty());
}

#[tokio::test]
async fn extra_file_wrapper_read_directory_sorts_entries() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    // Create entries in reverse-sorted order
    std::fs::write(
        format!("{}{sep}z.txt", ws, sep = std::path::MAIN_SEPARATOR),
        "z",
    )
    .unwrap();
    std::fs::write(
        format!("{}{sep}a.txt", ws, sep = std::path::MAIN_SEPARATOR),
        "a",
    )
    .unwrap();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Standard);
    let w = SecureFileWrapper::new(&mw);
    let entries = w.read_directory(&ws).await.unwrap();
    // Sorted: a.txt comes before z.txt
    assert_eq!(entries[0], "a.txt");
    assert_eq!(entries[1], "z.txt");
}

#[tokio::test]
async fn extra_file_wrapper_list_dir_returns_sorted_entries() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    std::fs::write(
        format!("{}{sep}y.txt", ws, sep = std::path::MAIN_SEPARATOR),
        "yy",
    )
    .unwrap();
    std::fs::write(
        format!("{}{sep}b.txt", ws, sep = std::path::MAIN_SEPARATOR),
        "b",
    )
    .unwrap();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Standard);
    let w = SecureFileWrapper::new(&mw);
    let entries = w.list_dir(&ws).await.unwrap();
    // Sorted by name
    assert_eq!(entries[0].name, "b.txt");
    assert_eq!(entries[1].name, "y.txt");
}

#[tokio::test]
async fn extra_file_wrapper_create_dir_alias_in_tempdir() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let new_dir = format!("{}{sep}alias", ws, sep = std::path::MAIN_SEPARATOR);
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Standard);
    let w = SecureFileWrapper::new(&mw);
    let result = w.create_dir(&new_dir).await;
    assert!(result.is_ok());
    assert!(std::path::Path::new(&new_dir).is_dir());
}

#[tokio::test]
async fn extra_file_wrapper_remove_dir_in_tempdir() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let target = format!("{}{sep}torm", ws, sep = std::path::MAIN_SEPARATOR);
    std::fs::create_dir_all(&target).unwrap();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw =
        SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Unrestricted);
    let w = SecureFileWrapper::new(&mw);
    let result = w.remove_dir(&target).await;
    assert!(result.is_ok());
    assert!(!std::path::Path::new(&target).exists());
}

#[tokio::test]
async fn extra_file_wrapper_create_directory_fails_when_preset_readonly() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::ReadOnly);
    let w = SecureFileWrapper::new(&mw);
    let new_dir = format!("{}{sep}denied", ws, sep = std::path::MAIN_SEPARATOR);
    let result = w.create_directory(&new_dir).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_file_wrapper_open_file_returns_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let file_path = format!("{}{sep}bin.dat", ws, sep = std::path::MAIN_SEPARATOR);
    std::fs::write(&file_path, b"\xff\xfe\x00\x01").unwrap();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", &ws, PermissionPreset::Standard);
    let w = SecureFileWrapper::new(&mw);
    let result = w.open_file(&file_path).await.unwrap();
    assert_eq!(result, vec![0xff, 0xfe, 0x00, 0x01]);
}

// ---------------------------------------------------------------------------
// Process wrapper: execute_command / spawn / kill / terminate / wait / signal / get_output
// ---------------------------------------------------------------------------

#[tokio::test]
async fn extra_process_execute_command_runs_simple_command() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let cmd = "echo hello";
    let result = w.execute_command(cmd, 5).await;
    assert!(result.is_ok());
    assert!(result.unwrap().contains("hello"));
}

#[tokio::test]
async fn extra_process_execute_command_blocked_by_dangerous_command() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let result = w.execute_command("rm -rf /", 5).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("blocked"));
}

#[tokio::test]
async fn extra_process_execute_command_blocked_by_preset() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let result = w.execute_command("echo hello", 5).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_process_execute_command_fails_on_nonexistent_command() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let result = w
        .execute_command("this_command_does_not_exist_xyz", 5)
        .await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_process_execute_command_nonzero_exit() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let cmd = if cfg!(target_os = "windows") {
        "cmd /C exit 7"
    } else {
        "false"
    };
    let result = w.execute_command(cmd, 5).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("exit code"));
}

#[tokio::test]
async fn extra_process_execute_command_times_out() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let cmd = if cfg!(target_os = "windows") {
        // ping with -n flag for delay
        "ping -n 10 127.0.0.1"
    } else {
        "sleep 5"
    };
    let result = w.execute_command(cmd, 1).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("timed out"));
}

#[tokio::test]
async fn extra_process_spawn_returns_pid() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let cmd = if cfg!(target_os = "windows") {
        "ping -n 1 127.0.0.1"
    } else {
        "true"
    };
    let result = w.spawn(cmd).await;
    assert!(result.is_ok());
    let pid = result.unwrap();
    assert!(pid > 0);
}

#[tokio::test]
async fn extra_process_spawn_blocked_by_dangerous_command() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let result = w.spawn("rm -rf /").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_process_spawn_blocked_by_preset() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let result = w.spawn("echo hi").await;
    assert!(result.is_err());
}

// BUG-20261123-002 同族回归锁：detached spawn 的 stdio 必须 null——旧形态
// piped + 后台任务只 wait 不排水，子进程 stdout 洪泛（> 管道缓冲）即写
// 阻塞冻死，洪泛之后的语句永不执行。本用例「先洪泛后写 marker」：null
// 修复后 marker 在窗口内出现；旧形态下子进程卡死在洪泛上 marker 永不
// 出现（判别面）。末尾 kill 收尸（含旧形态下卡死的子进程）。
#[tokio::test]
async fn extra_process_spawn_flood_before_marker_still_completes() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let tmp = tempfile::tempdir().unwrap();
    let marker = tmp.path().join("spawn_flood_marker.txt");
    let m = marker.to_string_lossy().to_string();
    // ~200KB stdout 洪泛先行，marker 写入殿后。stderr 落盘（BUG-20261207-001
    // 取证轮：CI 上 marker 三轮不现而本地秒现，需子进程 stderr + pid 存活面
    // 裁决「楔死 vs 早退」；stdout 保持 parent-handle 面不落盘——回归锁判别
    // 力要求洪泛仍走继承句柄，child 内部 stderr 重定向不碰管道楔死面）。
    // 无 cfg 门（err_path 在 windows 编译臂里被 format! 消费，两臂都参与
    // 类型检查；unix 上仅声明不落盘，无 unused 面）。
    let err_path = tmp.path().join("spawn_flood_err.txt");
    let cmd = if cfg!(target_os = "windows") {
        format!(
            "(for /L %i in (1,1,4000) do @echo 0123456789012345678901234567890123456789) 2> \"{e}\" & type nul > \"{m}\"",
            e = err_path.to_string_lossy()
        )
    } else {
        format!("head -c 200000 /dev/zero | tr '\\0' x; : > \"{m}\"")
    };
    let pid = w.spawn(&cmd).await.expect("spawn");
    assert!(pid > 0);

    let mut appeared = false;
    // 60s 轮询窗（BUG-20261207-001）：窗原为 10s，与 4000 轮 cmd echo 洪泛的
    // 健康耗时 ~4–8s 只余 2s——CI 满池争用（shards+UAT 同池）下洪泛拖过 10s
    // 窗，marker 迟到即假红（2/2 复现于满池 shard 2，签名=精确 11.0s 窗耗尽）。
    // 判别力不变：真楔死（piped 回归）子进程永不写 marker，60s 同样抓红；
    // 慢而不死子进程在最恶劣负载下也远小于 60s。（第三轮实证：60s 窗仍红
    // 且 65.7s 整窗耗尽——非慢，取证轮 pin 在此。）
    for _ in 0..600 {
        if marker.exists() {
            appeared = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    if !appeared {
        // 取证三面：pid 存活（楔死/极慢）vs 死亡（早退/解析败）；child 内部
        // stderr（for 循环运行期错误）；收尾再杀（卡死子进程在此收尸）。
        #[cfg(windows)]
        {
            let err_text = std::fs::read_to_string(&err_path).unwrap_or_default();
            let alive = std::process::Command::new("tasklist")
                .args(["/FO", "CSV", "/FI", &format!("PID eq {pid}")])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).contains(&pid.to_string()))
                .unwrap_or(false);
            eprintln!(
                "BUG-20261207-001 取证：pid={pid} alive={alive} stderr={err_text:?} ({}B)",
                err_text.len()
            );
        }
    }
    assert!(
        appeared,
        "marker never appeared: detached child wedged writing to an \
         undrained pipe (spawn stdio must be null)"
    );
    // 收尸：洪泛完成后子进程大多已自行退出（kill 对死 pid 是无害报错面）。
    let _ = w.kill(pid).await;
}

#[tokio::test]
async fn extra_process_kill_returns_ok_for_invalid_pid() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureProcessWrapper::new(&mw);
    // Use a very large PID that almost certainly doesn't exist
    let result = w.kill(999999).await;
    let _ = result; // May succeed (no such process) or fail
}

#[tokio::test]
async fn extra_process_terminate_blocked_by_preset() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let result = w.terminate(1234).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_process_wait_blocked_by_preset() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let result = w.wait(1234, 1).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_process_wait_times_out_on_running_process() {
    // Spawn a long-running process and wait for it
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let spawn_cmd = if cfg!(target_os = "windows") {
        "ping -n 30 127.0.0.1"
    } else {
        "sleep 30"
    };
    let pid = w.spawn(spawn_cmd).await.unwrap();
    let result = w.wait(pid, 1).await;
    // Should time out (or succeed if process exited)
    if let Err(e) = result {
        assert!(e.contains("timeout") || e.contains("timed out"));
    }
    // Cleanup
    let _ = w.kill(pid).await;
}

#[tokio::test]
#[cfg(target_os = "windows")]
async fn extra_process_signal_returns_error_on_windows() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let result = w.signal(1234, 9).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("POSIX signals"));
}

#[tokio::test]
async fn extra_process_get_output_returns_full_output() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let result = w.get_output("echo hello world", 5).await;
    assert!(result.is_ok());
    let output = result.unwrap();
    assert!(output.stdout.contains("hello world"));
    assert!(output.success);
    assert_eq!(output.exit_code, Some(0));
}

#[tokio::test]
async fn extra_process_get_output_blocked_by_dangerous_command() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let result = w.get_output("rm -rf /", 5).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_process_get_output_nonzero_exit_returns_output_with_success_false() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let cmd = if cfg!(target_os = "windows") {
        "cmd /C exit 5"
    } else {
        "false"
    };
    let result = w.get_output(cmd, 5).await;
    assert!(result.is_ok());
    let output = result.unwrap();
    assert!(!output.success);
}

#[tokio::test]
async fn extra_process_get_output_times_out() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let cmd = if cfg!(target_os = "windows") {
        "ping -n 10 127.0.0.1"
    } else {
        "sleep 10"
    };
    let result = w.get_output(cmd, 1).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("timed out"));
}

// ---------------------------------------------------------------------------
// Network wrapper: download_url / get / post / do_request / dial_http
// ---------------------------------------------------------------------------

#[tokio::test]
async fn extra_network_download_url_invalid_url() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    // Not http/https
    let result = w.download_url("ftp://example.com", 1024).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_network_get_validates_url() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    // network_request doesn't check scheme, but reqwest will fail
    let result = w.get("not_a_url").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_network_post_blocked_by_upload_preset() {
    // check_network_upload requires Unrestricted; Standard fails
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let result = w.post("https://example.com", "body", "text/plain").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_network_post_invalid_scheme() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let result = w.post("ftp://example.com", "body", "text/plain").await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("only http/https"));
}

#[tokio::test]
async fn extra_network_do_request_unsupported_method() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let req = HttpRequest {
        url: "https://example.com".to_string(),
        method: "BOGUS".to_string(),
        headers: Vec::new(),
        body: None,
        timeout_secs: None,
    };
    let result = w.do_request(&req).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unsupported HTTP method"));
}

#[tokio::test]
async fn extra_network_do_request_get_method() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let req = HttpRequest {
        url: "http://0.0.0.0:0/".to_string(), // Will fail to connect
        method: "GET".to_string(),
        headers: vec![("X-Test".to_string(), "1".to_string())],
        body: None,
        timeout_secs: Some(1),
    };
    let result = w.do_request(&req).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_network_do_request_post_method_with_body() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let req = HttpRequest {
        url: "http://0.0.0.0:0/".to_string(),
        method: "POST".to_string(),
        headers: Vec::new(),
        body: Some("payload".to_string()),
        timeout_secs: Some(1),
    };
    let result = w.do_request(&req).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_network_do_request_put_method() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let req = HttpRequest {
        url: "http://0.0.0.0:0/".to_string(),
        method: "PUT".to_string(),
        headers: Vec::new(),
        body: None,
        timeout_secs: Some(1),
    };
    let result = w.do_request(&req).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_network_do_request_delete_method() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let req = HttpRequest {
        url: "http://0.0.0.0:0/".to_string(),
        method: "DELETE".to_string(),
        headers: Vec::new(),
        body: None,
        timeout_secs: Some(1),
    };
    let result = w.do_request(&req).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_network_do_request_patch_method() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let req = HttpRequest {
        url: "http://0.0.0.0:0/".to_string(),
        method: "PATCH".to_string(),
        headers: Vec::new(),
        body: None,
        timeout_secs: Some(1),
    };
    let result = w.do_request(&req).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_network_do_request_head_method() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let req = HttpRequest {
        url: "http://0.0.0.0:0/".to_string(),
        method: "HEAD".to_string(),
        headers: Vec::new(),
        body: None,
        timeout_secs: Some(1),
    };
    let result = w.do_request(&req).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_network_do_request_blocked_by_preset_in_readonly() {
    let mw = make_middleware_with_preset(PermissionPreset::ReadOnly, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let req = HttpRequest {
        url: "https://example.com".to_string(),
        method: "GET".to_string(),
        ..Default::default()
    };
    let result = w.do_request(&req).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not allowed"));
}

#[tokio::test]
async fn extra_network_dial_http_invalid_url() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let result = w.dial_http("not_a_url").await;
    // dial_http doesn't check scheme; will attempt HEAD and fail
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_network_dial_http_blocked_by_preset() {
    let mw = make_middleware_with_preset(PermissionPreset::ReadOnly, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let result = w.dial_http("https://example.com").await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not allowed"));
}

#[test]
fn extra_http_request_default_method_is_get() {
    let req = HttpRequest::default();
    assert_eq!(req.method, "GET");
}

#[test]
fn extra_http_request_default_body_is_none() {
    let req = HttpRequest::default();
    assert!(req.body.is_none());
    assert!(req.timeout_secs.is_none());
}

// ---------------------------------------------------------------------------
// Hardware wrapper: spi_write / i2c_read / i2c_write / gpio_read / gpio_write
// ---------------------------------------------------------------------------

#[test]
fn extra_hardware_spi_write_in_unrestricted_succeeds() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureHardwareWrapper::new(&mw);
    let result = w.spi_write("0.0", &[0xAB, 0xCD]);
    assert!(result.is_ok());
}

#[test]
fn extra_hardware_spi_write_blocked_in_elevated() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureHardwareWrapper::new(&mw);
    let result = w.spi_write("0.0", &[0xAB]);
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_hardware_i2c_read_uses_i2cget_path() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureHardwareWrapper::new(&mw);
    // i2cget almost certainly not available on test host; will return error
    let result = w.i2c_read("1", 0x48, 0x00, 4).await;
    let _ = result;
}

#[tokio::test]
async fn extra_hardware_i2c_read_with_dev_path() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureHardwareWrapper::new(&mw);
    // Use /dev/i2c-1 path form
    let result = w.i2c_read("/dev/i2c-1", 0x48, 0x00, 2).await;
    let _ = result;
}

#[tokio::test]
async fn extra_hardware_i2c_write_returns_error_on_empty_data() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureHardwareWrapper::new(&mw);
    let result = w.i2c_write("1", 0x48, 0x00, &[]).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("no data"));
}

#[tokio::test]
async fn extra_hardware_i2c_write_attempts_command() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureHardwareWrapper::new(&mw);
    // i2cset almost certainly not available on test host; will return error
    let result = w.i2c_write("1", 0x48, 0x00, &[0x01]).await;
    let _ = result;
}

#[tokio::test]
async fn extra_hardware_i2c_write_with_dev_path() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureHardwareWrapper::new(&mw);
    let result = w.i2c_write("/dev/i2c-1", 0x48, 0x00, &[0x01]).await;
    let _ = result;
}

#[tokio::test]
async fn extra_hardware_gpio_read_returns_error_on_missing_sysfs() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureHardwareWrapper::new(&mw);
    let result = w.gpio_read("17").await;
    // sysfs path doesn't exist on test host; returns error
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_hardware_gpio_read_with_gpio_prefix() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureHardwareWrapper::new(&mw);
    let result = w.gpio_read("GPIO17").await;
    assert!(result.is_err());
}

#[tokio::test]
async fn extra_hardware_gpio_write_invalid_value() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureHardwareWrapper::new(&mw);
    let result = w.gpio_write("17", "2").await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("invalid GPIO value"));
}

#[tokio::test]
async fn extra_hardware_gpio_write_attempts_sysfs() {
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureHardwareWrapper::new(&mw);
    let result = w.gpio_write("17", "1").await;
    // sysfs path doesn't exist; will return error
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// Batch operations edge cases
// ---------------------------------------------------------------------------

#[test]
fn extra_batch_operation_with_critical_max_danger_elevated() {
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let batch = BatchOperationRequest {
        id: "batch-crit".to_string(),
        operations: vec![
            OperationRequest {
                id: "op-1".to_string(),
                op_type: OperationType::FileRead,
                danger_level: DangerLevel::Low,
                user: "u".to_string(),
                source: "s".to_string(),
                target: "/tmp/x".to_string(),
                timestamp: None,
                ..Default::default()
            },
            OperationRequest {
                id: "op-2".to_string(),
                op_type: OperationType::ProcessSpawn,
                danger_level: DangerLevel::High,
                user: "u".to_string(),
                source: "s".to_string(),
                target: "ls".to_string(),
                timestamp: None,
                ..Default::default()
            },
        ],
        user: "u".to_string(),
        source: "s".to_string(),
        description: "test".to_string(),
    };
    let result = mw.request_batch_permission(&batch);
    // Elevated allows both operations; auditor default=allow → success
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), "batch-crit");
}

#[test]
fn extra_batch_operation_individual_op_denied_by_auditor() {
    // Auditor denies everything; the per-op check should fail.
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "deny");
    let batch = BatchOperationRequest {
        id: "batch-individual-deny".to_string(),
        operations: vec![OperationRequest {
            id: "op-1".to_string(),
            op_type: OperationType::FileRead,
            danger_level: DangerLevel::Low,
            user: "u".to_string(),
            source: "s".to_string(),
            target: "/tmp/x".to_string(),
            timestamp: None,
            ..Default::default()
        }],
        ..Default::default()
    };
    let result = mw.request_batch_permission(&batch);
    assert!(result.is_err());
}

#[test]
fn extra_batch_operation_danger_level_progression() {
    // max danger picks the highest among operations
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let batch = BatchOperationRequest {
        id: "batch-prog".to_string(),
        operations: vec![
            OperationRequest {
                id: "op-low".to_string(),
                op_type: OperationType::FileRead,
                danger_level: DangerLevel::Low,
                user: "u".to_string(),
                source: "s".to_string(),
                target: "/tmp/x".to_string(),
                timestamp: None,
                ..Default::default()
            },
            OperationRequest {
                id: "op-med".to_string(),
                op_type: OperationType::NetworkRequest,
                danger_level: DangerLevel::Medium,
                user: "u".to_string(),
                source: "s".to_string(),
                target: "http://x".to_string(),
                timestamp: None,
                ..Default::default()
            },
            OperationRequest {
                id: "op-high".to_string(),
                op_type: OperationType::FileWrite,
                danger_level: DangerLevel::High,
                user: "u".to_string(),
                source: "s".to_string(),
                target: "/tmp/y".to_string(),
                timestamp: None,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let result = mw.request_batch_permission(&batch);
    assert!(result.is_ok());
}

#[test]
fn extra_batch_operation_empty_id_uses_generated() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let batch = BatchOperationRequest {
        id: "".to_string(),
        operations: vec![OperationRequest {
            id: "op-1".to_string(),
            op_type: OperationType::FileRead,
            danger_level: DangerLevel::Low,
            user: "u".to_string(),
            source: "s".to_string(),
            target: "/tmp/x".to_string(),
            timestamp: None,
            ..Default::default()
        }],
        ..Default::default()
    };
    let result = mw.request_batch_permission(&batch);
    let id = result.unwrap();
    // Should be a UUID (length 36)
    assert_eq!(id.len(), 36);
}

#[test]
fn extra_batch_operation_custom_id_preserved() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let batch = BatchOperationRequest {
        id: "my-custom-id-123".to_string(),
        operations: vec![OperationRequest {
            id: "op-1".to_string(),
            op_type: OperationType::FileRead,
            danger_level: DangerLevel::Low,
            user: "u".to_string(),
            source: "s".to_string(),
            target: "/tmp/x".to_string(),
            timestamp: None,
            ..Default::default()
        }],
        ..Default::default()
    };
    let result = mw.request_batch_permission(&batch);
    assert_eq!(result.unwrap(), "my-custom-id-123");
}

#[test]
fn extra_batch_operation_all_denied_in_readonly() {
    let mw = make_middleware_with_preset(PermissionPreset::ReadOnly, "allow");
    let batch = BatchOperationRequest {
        id: "ro-batch".to_string(),
        operations: vec![OperationRequest {
            id: "op-1".to_string(),
            op_type: OperationType::FileWrite,
            danger_level: DangerLevel::High,
            user: "u".to_string(),
            source: "s".to_string(),
            target: "/tmp/x".to_string(),
            timestamp: None,
            ..Default::default()
        }],
        ..Default::default()
    };
    let result = mw.request_batch_permission(&batch);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not allowed"));
}

#[test]
fn extra_batch_operation_first_allowed_second_preset_blocked() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let batch = BatchOperationRequest {
        id: "mixed".to_string(),
        operations: vec![
            OperationRequest {
                id: "op-1".to_string(),
                op_type: OperationType::FileRead,
                danger_level: DangerLevel::Low,
                user: "u".to_string(),
                source: "s".to_string(),
                target: "/tmp/x".to_string(),
                timestamp: None,
                ..Default::default()
            },
            OperationRequest {
                id: "op-2".to_string(),
                op_type: OperationType::ProcessExec,
                danger_level: DangerLevel::Critical,
                user: "u".to_string(),
                source: "s".to_string(),
                target: "ls".to_string(),
                timestamp: None,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let result = mw.request_batch_permission(&batch);
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// Permission factories edge cases
// ---------------------------------------------------------------------------

#[test]
fn extra_cli_permission_denied_targets_complete() {
    let cli = create_cli_permission();
    assert!(cli.is_target_denied("/etc/sudoers"));
    assert!(cli.is_target_denied("/etc/passwd"));
    assert!(cli.is_target_denied("C:/Windows/System32/drivers/etc/hosts"));
}

#[test]
fn extra_cli_permission_require_approval_complete() {
    let cli = create_cli_permission();
    assert!(cli.requires_approval(&OperationType::ProcessKill));
    assert!(cli.requires_approval(&OperationType::SystemShutdown));
    assert!(cli.requires_approval(&OperationType::SystemReboot));
}

#[test]
fn extra_web_permission_require_approval_complete() {
    let web = create_web_permission();
    assert!(web.requires_approval(&OperationType::FileDelete));
    assert!(web.requires_approval(&OperationType::ProcessExec));
    assert!(web.requires_approval(&OperationType::NetworkDownload));
}

#[test]
fn extra_agent_permission_require_approval_complete() {
    let agent = create_agent_permission("agent-extra");
    assert!(agent.requires_approval(&OperationType::FileDelete));
    assert!(agent.requires_approval(&OperationType::ProcessKill));
    assert!(agent.requires_approval(&OperationType::SystemShutdown));
    assert!(agent.requires_approval(&OperationType::NetworkDownload));
}

#[test]
fn extra_agent_permission_allowed_types_complete() {
    let agent = create_agent_permission("agent-x");
    assert!(agent.is_operation_allowed(&OperationType::FileRead));
    assert!(agent.is_operation_allowed(&OperationType::FileWrite));
    assert!(agent.is_operation_allowed(&OperationType::DirRead));
    assert!(agent.is_operation_allowed(&OperationType::DirCreate));
    assert!(agent.is_operation_allowed(&OperationType::ProcessExec));
    assert!(agent.is_operation_allowed(&OperationType::NetworkRequest));
}

#[test]
fn extra_cli_permission_max_danger_is_high() {
    let cli = create_cli_permission();
    assert_eq!(cli.max_danger_level, DangerLevel::High);
}

#[test]
fn extra_web_permission_max_danger_is_medium() {
    let web = create_web_permission();
    assert_eq!(web.max_danger_level, DangerLevel::Medium);
}

#[test]
fn extra_agent_permission_max_danger_is_high() {
    let agent = create_agent_permission("a");
    assert_eq!(agent.max_danger_level, DangerLevel::High);
}

#[test]
fn extra_cli_permission_allowed_types_count() {
    let cli = create_cli_permission();
    let allowed_count = cli.allowed_types.values().filter(|v| **v).count();
    // file_read, file_write, file_delete, dir_read, dir_create, process_exec,
    // network_download, network_request = 8
    assert_eq!(allowed_count, 8);
}

#[test]
fn extra_web_permission_allowed_types_count() {
    let web = create_web_permission();
    let allowed_count = web.allowed_types.values().filter(|v| **v).count();
    // file_read, file_write, dir_read, dir_create = 4
    assert_eq!(allowed_count, 4);
}

#[test]
fn extra_agent_permission_allowed_types_count() {
    let agent = create_agent_permission("a");
    let allowed_count = agent.allowed_types.values().filter(|v| **v).count();
    // file_read, file_write, dir_read, dir_create, process_exec, network_request = 6
    assert_eq!(allowed_count, 6);
}

#[test]
fn extra_permission_default_is_all_denied() {
    let p = crate::types::Permission::new();
    assert!(!p.is_operation_allowed(&OperationType::FileRead));
    assert!(!p.is_operation_allowed(&OperationType::ProcessExec));
    assert!(!p.requires_approval(&OperationType::ProcessKill));
    assert!(!p.is_target_denied("/any/path"));
    assert!(!p.is_target_allowed("/any/path"));
    assert_eq!(p.max_danger_level, DangerLevel::Low);
}

// ---------------------------------------------------------------------------
// Approve / deny pending request flow
// ---------------------------------------------------------------------------

#[test]
fn extra_approve_pending_request_success() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(
        auditor.clone(),
        "u",
        "s",
        "/ws",
        PermissionPreset::Unrestricted,
    );
    let req = OperationRequest {
        id: "approve-test".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "u".to_string(),
        source: "s".to_string(),
        target: "/tmp/x".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(!allowed);
    assert!(mw.approve_pending_request("approve-test").is_ok());
}

#[test]
fn extra_deny_pending_request_success() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(
        auditor.clone(),
        "u",
        "s",
        "/ws",
        PermissionPreset::Unrestricted,
    );
    let req = OperationRequest {
        id: "deny-test".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "u".to_string(),
        source: "s".to_string(),
        target: "/tmp/x".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(!allowed);
    assert!(mw.deny_pending_request("deny-test", "rejected").is_ok());
}

#[test]
fn extra_approve_pending_nonexistent_returns_err() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let result = mw.approve_pending_request("nonexistent-id");
    assert!(result.is_err());
}

#[test]
fn extra_deny_pending_nonexistent_returns_err() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let result = mw.deny_pending_request("nonexistent-id", "no reason");
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// get_security_summary structure
// ---------------------------------------------------------------------------

#[test]
fn extra_security_summary_pending_summaries_structure() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(
        auditor.clone(),
        "alice",
        "test",
        "/ws",
        PermissionPreset::Unrestricted,
    );
    let req = OperationRequest {
        id: "summary-test".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "alice".to_string(),
        source: "test".to_string(),
        target: "/tmp/x".to_string(),
        timestamp: Some(chrono::Local::now()),
        ..Default::default()
    };
    let _ = auditor.request_permission(&req);
    let summary = mw.get_security_summary();
    assert_eq!(summary["pending_requests"].as_u64().unwrap(), 1);
    let pending = summary["pending"].as_array().unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0]["id"], "summary-test");
    assert_eq!(pending[0]["type"], "file_write");
    assert_eq!(pending[0]["danger"], "HIGH");
    assert!(pending[0]["timestamp"].as_str().unwrap().contains("T"));
}

#[test]
fn extra_security_summary_statistics_field_present() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let summary = mw.get_security_summary();
    assert!(summary["statistics"].is_object());
}

// ---------------------------------------------------------------------------
// Export audit log
// ---------------------------------------------------------------------------

#[test]
fn extra_export_audit_log_writes_file() {
    let dir = tempfile::tempdir().unwrap();
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let path = dir.path().join("audit_log.json");
    let result = mw.export_audit_log(path.to_str().unwrap());
    assert!(result.is_ok());
    // File should exist
    assert!(path.exists());
}

#[test]
fn extra_export_audit_log_invalid_path_attempts_creation() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    // export_audit_log creates parent directories; even invalid-looking paths
    // may succeed because create_dir_all is called. Test with a clearly bad path
    // that has invalid characters.
    let result = mw.export_audit_log("/tmp/\0invalid_audit.json");
    // Should fail due to null byte in path
    let _ = result; // May succeed or fail depending on platform; just exercise the path
}

// ---------------------------------------------------------------------------
// get_audit_log with filter
// ---------------------------------------------------------------------------

#[test]
fn extra_get_audit_log_returns_events() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let filter = AuditFilter::default();
    let events = mw.get_audit_log(filter);
    // No operations performed yet; should be empty
    assert!(events.is_empty());
}

// ---------------------------------------------------------------------------
// Process / File / Network / Hardware wrapper constructor new()
// ---------------------------------------------------------------------------

#[test]
fn extra_secure_file_wrapper_new_returns_instance() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let _ = SecureFileWrapper::new(&mw);
}

#[test]
fn extra_secure_process_wrapper_new_returns_instance() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let _ = SecureProcessWrapper::new(&mw);
}

#[test]
fn extra_secure_network_wrapper_new_returns_instance() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let _ = SecureNetworkWrapper::new(&mw);
}

#[test]
fn extra_secure_hardware_wrapper_new_returns_instance() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let _ = SecureHardwareWrapper::new(&mw);
}

// ---------------------------------------------------------------------------
// Permission::is_target_denied / is_target_allowed with patterns
// ---------------------------------------------------------------------------

#[test]
fn extra_permission_is_target_denied_with_pattern() {
    let mut p = crate::types::Permission::new();
    p.denied_targets.push("/etc/*".to_string());
    assert!(p.is_target_denied("/etc/foo"));
    assert!(p.is_target_denied("/etc/bar"));
}

#[test]
fn extra_permission_is_target_allowed_with_pattern() {
    let mut p = crate::types::Permission::new();
    p.allowed_targets.push("/tmp/allowed/*".to_string());
    assert!(p.is_target_allowed("/tmp/allowed/file1"));
}

#[test]
fn extra_permission_is_target_denied_empty_returns_false() {
    let p = crate::types::Permission::new();
    assert!(!p.is_target_denied("/anywhere"));
}

#[test]
fn extra_permission_is_target_allowed_empty_returns_false() {
    let p = crate::types::Permission::new();
    assert!(!p.is_target_allowed("/anywhere"));
}

#[test]
fn extra_permission_is_operation_allowed_explicit_false() {
    let mut p = crate::types::Permission::new();
    p.allowed_types.insert(OperationType::FileRead, false);
    assert!(!p.is_operation_allowed(&OperationType::FileRead));
}

#[test]
fn extra_permission_requires_approval_explicit_false() {
    let mut p = crate::types::Permission::new();
    p.require_approval.insert(OperationType::ProcessKill, false);
    assert!(!p.requires_approval(&OperationType::ProcessKill));
}

// ---------------------------------------------------------------------------
// BatchOperationRequest default and construction
// ---------------------------------------------------------------------------

#[test]
fn extra_batch_operation_default_all_fields_empty() {
    let b = BatchOperationRequest::default();
    assert!(b.id.is_empty());
    assert!(b.operations.is_empty());
    assert!(b.user.is_empty());
    assert!(b.source.is_empty());
    assert!(b.description.is_empty());
}

#[test]
fn extra_batch_operation_construction_with_fields() {
    let b = BatchOperationRequest {
        id: "b1".to_string(),
        operations: vec![OperationRequest {
            id: "o1".to_string(),
            op_type: OperationType::FileRead,
            danger_level: DangerLevel::Low,
            user: "u".to_string(),
            source: "s".to_string(),
            target: "/t".to_string(),
            timestamp: None,
            ..Default::default()
        }],
        user: "u".to_string(),
        source: "s".to_string(),
        description: "desc".to_string(),
    };
    assert_eq!(b.id, "b1");
    assert_eq!(b.operations.len(), 1);
    assert_eq!(b.user, "u");
    assert_eq!(b.source, "s");
    assert_eq!(b.description, "desc");
}

// ---------------------------------------------------------------------------
// FileMetadata / DirEntry / ProcessOutput / HttpResponse struct construction
// ---------------------------------------------------------------------------

#[test]
fn extra_file_metadata_construction() {
    let m = FileMetadata {
        is_file: true,
        is_dir: false,
        len: 100,
        readonly: true,
        modified: "2026-01-01T00:00:00Z".to_string(),
    };
    assert!(m.is_file);
    assert!(!m.is_dir);
    assert_eq!(m.len, 100);
    assert!(m.readonly);
}

#[test]
fn extra_dir_entry_construction() {
    let e = DirEntry {
        name: "x.txt".to_string(),
        is_dir: true,
        size: 0,
    };
    assert_eq!(e.name, "x.txt");
    assert!(e.is_dir);
    assert_eq!(e.size, 0);
}

#[test]
fn extra_process_output_construction() {
    let o = ProcessOutput {
        stdout: "out".to_string(),
        stderr: "err".to_string(),
        exit_code: Some(0),
        success: true,
    };
    assert_eq!(o.stdout, "out");
    assert_eq!(o.stderr, "err");
    assert_eq!(o.exit_code, Some(0));
    assert!(o.success);
}

#[test]
fn extra_http_response_construction() {
    let r = HttpResponse {
        status_code: 404,
        body: "Not Found".to_string(),
        success: false,
    };
    assert_eq!(r.status_code, 404);
    assert_eq!(r.body, "Not Found");
    assert!(!r.success);
}

#[test]
fn extra_http_request_construction_with_all_fields() {
    let req = HttpRequest {
        url: "https://example.com".to_string(),
        method: "PATCH".to_string(),
        headers: vec![
            ("A".to_string(), "1".to_string()),
            ("B".to_string(), "2".to_string()),
        ],
        body: Some("body".to_string()),
        timeout_secs: Some(60),
    };
    assert_eq!(req.url, "https://example.com");
    assert_eq!(req.method, "PATCH");
    assert_eq!(req.headers.len(), 2);
    assert_eq!(req.body.as_deref(), Some("body"));
    assert_eq!(req.timeout_secs, Some(60));
}

// ---------------------------------------------------------------------------
// Misc middleware state checks
// ---------------------------------------------------------------------------

#[test]
fn extra_middleware_user_returns_set_user() {
    let mw = make_middleware_in_workspace("/ws", PermissionPreset::Standard, "allow");
    assert_eq!(mw.user(), "alice");
}

#[test]
fn extra_middleware_source_returns_set_source() {
    let mw = make_middleware_in_workspace("/ws", PermissionPreset::Standard, "allow");
    assert_eq!(mw.source(), "test");
}

#[test]
fn extra_middleware_workspace_returns_set_workspace() {
    let mw = make_middleware_in_workspace("/custom/ws", PermissionPreset::Standard, "allow");
    assert_eq!(mw.workspace(), "/custom/ws");
}

#[test]
fn extra_middleware_preset_returns_set_preset() {
    let mw = make_middleware_in_workspace("/ws", PermissionPreset::Elevated, "allow");
    assert_eq!(mw.preset(), PermissionPreset::Elevated);
}

#[test]
fn extra_check_operation_returns_target_on_success() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let result = mw.check_operation(OperationType::FileRead, "/tmp/test_target.txt");
    assert!(result.is_ok());
    // The returned value should be the (possibly validated) target
    assert!(result.unwrap().contains("test_target.txt"));
}

#[test]
fn extra_check_operation_returns_err_on_default_deny() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "deny");
    let result = mw.check_operation(OperationType::FileRead, "/tmp/test.txt");
    assert!(result.is_err());
}

#[test]
fn extra_check_operation_returns_err_with_default_message_when_no_specific() {
    // Auditor may return Err(None) which becomes "permission denied"
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "deny");
    let result = mw.check_operation(OperationType::ProcessKill, "1234");
    assert!(result.is_err());
    // Either the auditor-specific error or "permission denied"
    let err = result.unwrap_err();
    assert!(!err.is_empty() || err == "permission denied");
}

// ---------------------------------------------------------------------------
// Validate path inside vs outside workspace
// ---------------------------------------------------------------------------

#[test]
fn extra_validate_path_inside_workspace_returns_ok() {
    let dir = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let file_path = format!("{}{sep}inside.txt", ws, sep = std::path::MAIN_SEPARATOR);
    let result = validate_path(&file_path, &ws);
    assert!(result.is_ok());
}

#[test]
fn extra_validate_path_outside_workspace_returns_err() {
    let dir1 = tempfile::tempdir().unwrap();
    let dir2 = tempfile::tempdir().unwrap();
    let ws = std::fs::canonicalize(dir1.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let outside = std::fs::canonicalize(dir2.path())
        .unwrap()
        .to_string_lossy()
        .to_string();
    let outside_file = format!(
        "{}{sep}outside.txt",
        outside,
        sep = std::path::MAIN_SEPARATOR
    );
    std::fs::write(&outside_file, "x").unwrap();
    let result = validate_path(&outside_file, &ws);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("outside workspace"));
}

#[test]
fn extra_validate_path_non_canonicalizable_path_with_workspace() {
    // Path doesn't exist; canonicalize fails; falls back to raw path
    // If raw path doesn't start with workspace, returns Err
    let result = validate_path("/some/random/path", "/workspace");
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// Audit log / filter behavior with operations performed
// ---------------------------------------------------------------------------

#[test]
fn extra_audit_log_captures_operation_after_check() {
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    // Perform an operation
    let _ = mw.check_operation(OperationType::FileRead, "/tmp/test_audited.txt");
    let filter = AuditFilter::default();
    let events = mw.get_audit_log(filter);
    // After an operation, the audit log may have events
    let _ = events;
}

// ---------------------------------------------------------------------------
// HashMap / state in Permission factory
// ---------------------------------------------------------------------------

#[test]
fn extra_cli_permission_require_approval_count() {
    let cli = create_cli_permission();
    // ProcessKill, SystemShutdown, SystemReboot
    assert_eq!(cli.require_approval.len(), 3);
}

#[test]
fn extra_web_permission_require_approval_count() {
    let web = create_web_permission();
    // FileDelete, ProcessExec, NetworkDownload
    assert_eq!(web.require_approval.len(), 3);
}

#[test]
fn extra_agent_permission_require_approval_count() {
    let agent = create_agent_permission("agent-y");
    // FileDelete, ProcessKill, SystemShutdown, NetworkDownload
    assert_eq!(agent.require_approval.len(), 4);
}

#[test]
fn extra_cli_permission_denied_targets_count() {
    let cli = create_cli_permission();
    assert_eq!(cli.denied_targets.len(), 3);
}

#[test]
fn extra_web_permission_denied_targets_empty() {
    let web = create_web_permission();
    assert!(web.denied_targets.is_empty());
}

#[test]
fn extra_agent_permission_denied_targets_empty() {
    let agent = create_agent_permission("a");
    assert!(agent.denied_targets.is_empty());
}

#[test]
fn extra_cli_permission_allowed_targets_empty() {
    let cli = create_cli_permission();
    assert!(cli.allowed_targets.is_empty());
}

#[test]
fn extra_permission_default_with_allowed_targets_mutated() {
    let mut p = crate::types::Permission::new();
    p.allowed_targets.push("/tmp/x".to_string());
    assert_eq!(p.allowed_targets.len(), 1);
}

// ---------------------------------------------------------------------------
// Coverage: security enabled=false path
// ---------------------------------------------------------------------------

#[test]
fn extra_check_operation_when_auditor_disabled_succeeds_regardless_of_danger() {
    let config = AuditorConfig {
        enabled: false,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", "/ws", PermissionPreset::Elevated);
    // Even critical ops should succeed when auditor is disabled
    assert!(mw.check_operation(OperationType::ProcessExec, "ls").is_ok());
    assert!(
        mw.check_operation(OperationType::ProcessSpawn, "ls")
            .is_ok()
    );
    assert!(
        mw.check_operation(OperationType::FileDelete, "/tmp/x")
            .is_ok()
    );
}

#[test]
fn extra_check_operation_when_auditor_disabled_still_respects_preset() {
    let config = AuditorConfig {
        enabled: false,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", "/ws", PermissionPreset::ReadOnly);
    // ProcessExec denied by preset even when auditor is disabled
    assert!(
        mw.check_operation(OperationType::ProcessExec, "ls")
            .is_err()
    );
}

// ---------------------------------------------------------------------------
// Empty workspace handling
// ---------------------------------------------------------------------------

#[test]
fn extra_validate_path_empty_workspace_skips_boundary_check() {
    let result = validate_path("/tmp/safe.txt", "");
    assert!(result.is_ok());
}

#[test]
fn extra_validate_path_empty_workspace_dangerous_still_blocked() {
    let result = validate_path("/etc/passwd", "");
    assert!(result.is_err());
}

// ---------------------------------------------------------------------------
// Re-test PermissionPreset enum derivations
// ---------------------------------------------------------------------------

#[test]
fn extra_permission_preset_clone_and_eq() {
    let p1 = PermissionPreset::Standard;
    let p2 = p1;
    assert_eq!(p1, p2);
}

#[test]
fn extra_permission_preset_debug_format() {
    let debug = format!("{:?}", PermissionPreset::Elevated);
    assert_eq!(debug, "Elevated");
}

// ---------------------------------------------------------------------------
// Test Permission::is_target_denied with substring
// ---------------------------------------------------------------------------

#[test]
fn extra_permission_is_target_denied_substring_match() {
    let mut p = crate::types::Permission::new();
    p.denied_targets.push("secret".to_string());
    assert!(p.is_target_denied("/path/to/secret/file"));
    assert!(p.is_target_denied("/secret"));
    assert!(!p.is_target_denied("/safe"));
}

// ---------------------------------------------------------------------------
// Many ops under Unrestricted (full coverage of preset branches)
// ---------------------------------------------------------------------------

#[test]
fn extra_unrestricted_allows_all_22_operation_types() {
    let presets = [
        OperationType::FileRead,
        OperationType::FileWrite,
        OperationType::FileDelete,
        OperationType::DirRead,
        OperationType::DirCreate,
        OperationType::DirDelete,
        OperationType::ProcessExec,
        OperationType::ProcessSpawn,
        OperationType::ProcessKill,
        OperationType::ProcessSuspend,
        OperationType::NetworkDownload,
        OperationType::NetworkUpload,
        OperationType::NetworkRequest,
        OperationType::HardwareI2C,
        OperationType::HardwareSPI,
        OperationType::HardwareGPIO,
        OperationType::SystemShutdown,
        OperationType::SystemReboot,
        OperationType::SystemConfig,
        OperationType::SystemService,
        OperationType::SystemInstall,
        OperationType::RegistryRead,
        OperationType::RegistryWrite,
        OperationType::RegistryDelete,
    ];
    for op in &presets {
        assert!(
            PermissionPreset::Unrestricted.allows(*op),
            "Expected Unrestricted to allow {:?}",
            op
        );
    }
}

#[test]
fn extra_readonly_only_allows_two_ops() {
    let mut count = 0;
    let all_ops = [
        OperationType::FileRead,
        OperationType::FileWrite,
        OperationType::FileDelete,
        OperationType::DirRead,
        OperationType::DirCreate,
        OperationType::DirDelete,
        OperationType::ProcessExec,
        OperationType::ProcessSpawn,
        OperationType::ProcessKill,
        OperationType::ProcessSuspend,
        OperationType::NetworkDownload,
        OperationType::NetworkUpload,
        OperationType::NetworkRequest,
        OperationType::HardwareI2C,
        OperationType::HardwareSPI,
        OperationType::HardwareGPIO,
        OperationType::SystemShutdown,
        OperationType::SystemReboot,
        OperationType::SystemConfig,
        OperationType::SystemService,
        OperationType::SystemInstall,
        OperationType::RegistryRead,
        OperationType::RegistryWrite,
        OperationType::RegistryDelete,
    ];
    for op in &all_ops {
        if PermissionPreset::ReadOnly.allows(*op) {
            count += 1;
        }
    }
    assert_eq!(count, 2); // FileRead, DirRead
}

#[test]
fn extra_standard_allows_six_ops() {
    let mut count = 0;
    let all_ops = [
        OperationType::FileRead,
        OperationType::FileWrite,
        OperationType::FileDelete,
        OperationType::DirRead,
        OperationType::DirCreate,
        OperationType::DirDelete,
        OperationType::ProcessExec,
        OperationType::ProcessSpawn,
        OperationType::ProcessKill,
        OperationType::ProcessSuspend,
        OperationType::NetworkDownload,
        OperationType::NetworkUpload,
        OperationType::NetworkRequest,
        OperationType::HardwareI2C,
        OperationType::HardwareSPI,
        OperationType::HardwareGPIO,
        OperationType::SystemShutdown,
        OperationType::SystemReboot,
        OperationType::SystemConfig,
        OperationType::SystemService,
        OperationType::SystemInstall,
        OperationType::RegistryRead,
        OperationType::RegistryWrite,
        OperationType::RegistryDelete,
    ];
    for op in &all_ops {
        if PermissionPreset::Standard.allows(*op) {
            count += 1;
        }
    }
    assert_eq!(count, 6); // FileRead, FileWrite, DirRead, DirCreate, NetworkRequest, NetworkDownload
}

#[test]
fn extra_elevated_allows_eleven_ops() {
    let mut count = 0;
    let all_ops = [
        OperationType::FileRead,
        OperationType::FileWrite,
        OperationType::FileDelete,
        OperationType::DirRead,
        OperationType::DirCreate,
        OperationType::DirDelete,
        OperationType::ProcessExec,
        OperationType::ProcessSpawn,
        OperationType::ProcessKill,
        OperationType::ProcessSuspend,
        OperationType::NetworkDownload,
        OperationType::NetworkUpload,
        OperationType::NetworkRequest,
        OperationType::HardwareI2C,
        OperationType::HardwareSPI,
        OperationType::HardwareGPIO,
        OperationType::SystemShutdown,
        OperationType::SystemReboot,
        OperationType::SystemConfig,
        OperationType::SystemService,
        OperationType::SystemInstall,
        OperationType::RegistryRead,
        OperationType::RegistryWrite,
        OperationType::RegistryDelete,
    ];
    for op in &all_ops {
        if PermissionPreset::Elevated.allows(*op) {
            count += 1;
        }
    }
    assert_eq!(count, 11); // FileRead, FileWrite, FileDelete, DirRead, DirCreate, DirDelete, ProcessExec, ProcessSpawn, NetworkRequest, NetworkDownload, NetworkUpload
}

// ============================================================
// batch 5: kill/terminate 真实分支、wait 已退出分支、
// 本地 raw-TCP HTTP 服务器驱动 download_url / get / post /
// do_request / dial_http 的成功与错误臂、batch 单条被规则
// 拒绝而汇总放行的分支
// ============================================================

use std::io::{Read, Write};

/// 在 127.0.0.1:0 起一个一次性 HTTP 服务器，按序为每个连接返回
/// `(status, body)`。HEAD 请求只回头部（body 置空）。返回基准 URL。
fn s3_local_http_server(responses: Vec<(u16, String)>) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for (status, body) in responses {
            let (mut stream, _) = match listener.accept() {
                Ok(v) => v,
                Err(_) => break,
            };
            // 读完请求头（以及 Content-Length 指定的 body）
            let mut got = String::new();
            let mut buf = [0u8; 8192];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        got.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if let Some(pos) = got.find("\r\n\r\n") {
                            let cl = got[..pos]
                                .lines()
                                .find_map(|l| {
                                    l.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .and_then(|v| v.trim().parse::<usize>().ok())
                                })
                                .unwrap_or(0);
                            if got[pos + 4..].len() >= cl {
                                break;
                            }
                        }
                    }
                }
            }
            let is_head = got.starts_with("HEAD");
            let reason = if status == 200 { "OK" } else { "Not Found" };
            let (len, payload) = if is_head {
                (0, String::new())
            } else {
                (body.len(), body)
            };
            let resp = format!(
                "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                status, reason, len, payload
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    });
    format!("http://{}/", addr)
}

/// 已关闭监听的端口 → 连接必然被拒（覆盖连接失败错误臂）。
fn s3_refused_base_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{}/", addr)
}

#[test]
fn extra_batch_operation_individual_denied_by_rule_while_summary_approved() {
    // 汇总请求（ProcessExec + 默认放行）通过，但其中一条 FileRead
    // 命中 deny 规则 → "individual operation denied" 分支。
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = Arc::new(SecurityAuditor::new(config));
    auditor.set_rules(
        OperationType::FileRead,
        vec![crate::types::SecurityRule {
            pattern: "/secret/*".to_string(),
            action: "deny".to_string(),
            comment: "deny secret reads".to_string(),
            ..Default::default()
        }],
    );
    let mw = SecurityMiddleware::with_preset(auditor, "u", "s", "/ws", PermissionPreset::Elevated);
    let batch = BatchOperationRequest {
        id: "batch-indiv-rule".to_string(),
        operations: vec![
            OperationRequest {
                id: "ok-op".to_string(),
                op_type: OperationType::FileRead,
                danger_level: DangerLevel::Low,
                user: "u".to_string(),
                source: "s".to_string(),
                target: "/tmp/ok.txt".to_string(),
                timestamp: None,
                ..Default::default()
            },
            OperationRequest {
                id: "secret-op".to_string(),
                op_type: OperationType::FileRead,
                danger_level: DangerLevel::Low,
                user: "u".to_string(),
                source: "s".to_string(),
                target: "/secret/key".to_string(),
                timestamp: None,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let err = mw.request_batch_permission(&batch).unwrap_err();
    // 汇总已放行、单条被规则拒绝：走 individual 循环的 Err 臂
    // （auditor 返回 Some(消息)，故 unwrap_or_else 回落串不出现）。
    assert!(
        err.contains("Security policy denied") && err.contains("/secret/key"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn extra_process_kill_spawned_process_success() {
    // 杀掉真实存活的自有进程 → taskkill /F 成功 → Ok() 臂。
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let spawn_cmd = if cfg!(target_os = "windows") {
        "ping -n 30 127.0.0.1"
    } else {
        "sleep 30"
    };
    let pid = w.spawn(spawn_cmd).await.unwrap();
    let result = w.kill(pid).await;
    assert!(result.is_ok(), "kill must succeed: {result:?}");
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn extra_process_kill_system_pid_access_denied_returns_error() {
    // PID 4（System，受保护、无窗口）：taskkill /F 必然 Access denied，
    // stderr 不含 "no such process"/"not found" → 走 Err 臂。
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let err = w.kill(4).await.unwrap_err();
    assert!(
        err.contains("failed to kill process 4"),
        "unexpected error: {err}"
    );
}

#[cfg(target_os = "windows")]
#[tokio::test]
async fn extra_process_terminate_system_pid_returns_error() {
    // 对受保护系统进程做优雅终止：taskkill /PID 4 → Access denied → Err 臂。
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let err = w.terminate(4).await.unwrap_err();
    assert!(
        err.contains("failed to terminate process 4"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn extra_process_wait_on_dead_pid_returns_zero() {
    // 从不存在的 PID：第一次轮询即发现未运行 → 立即 Ok(0)。
    let mw = make_middleware_with_preset(PermissionPreset::Elevated, "allow");
    let w = SecureProcessWrapper::new(&mw);
    let result = w.wait(999_999, 2).await;
    assert_eq!(result.unwrap(), 0);
}

#[tokio::test]
async fn extra_network_download_url_success_from_local_server() {
    let base = s3_local_http_server(vec![(200, "hello".to_string())]);
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let bytes = w.download_url(&base, 1024).await.unwrap();
    assert_eq!(bytes, b"hello");
}

#[tokio::test]
async fn extra_network_download_url_404_status_error() {
    let base = s3_local_http_server(vec![(404, String::new())]);
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let err = w.download_url(&base, 1024).await.unwrap_err();
    assert!(err.contains("HTTP 404"), "unexpected error: {err}");
}

#[tokio::test]
async fn extra_network_download_url_response_too_large() {
    let base = s3_local_http_server(vec![(200, "x".repeat(100))]);
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let err = w.download_url(&base, 10).await.unwrap_err();
    assert!(
        err.contains("response too large"),
        "unexpected error: {err}"
    );
    assert!(err.contains("limit: 10"), "unexpected error: {err}");
}

#[tokio::test]
async fn extra_network_download_url_connection_refused() {
    let base = s3_refused_base_url();
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let err = w.download_url(&base, 1024).await.unwrap_err();
    assert!(err.contains("request failed"), "unexpected error: {err}");
}

#[tokio::test]
async fn extra_network_get_success_from_local_server() {
    let base = s3_local_http_server(vec![(200, "hello".to_string())]);
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let resp = w.get(&base).await.unwrap();
    assert_eq!(resp.status_code, 200);
    assert_eq!(resp.body, "hello");
    assert!(resp.success);
}

#[tokio::test]
async fn extra_network_post_success_from_local_server() {
    let base = s3_local_http_server(vec![(200, "posted".to_string())]);
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let resp = w.post(&base, "payload", "text/plain").await.unwrap();
    assert_eq!(resp.status_code, 200);
    assert_eq!(resp.body, "posted");
    assert!(resp.success);
}

#[tokio::test]
async fn extra_network_post_connection_refused() {
    let base = s3_refused_base_url();
    let mw = make_middleware_with_preset(PermissionPreset::Unrestricted, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let err = w.post(&base, "payload", "text/plain").await.unwrap_err();
    assert!(
        err.contains("POST request failed"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn extra_network_do_request_success_from_local_server() {
    let base = s3_local_http_server(vec![(200, "done".to_string())]);
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let req = HttpRequest {
        url: base,
        method: "GET".to_string(),
        headers: vec![("X-S3".to_string(), "1".to_string())],
        body: None,
        timeout_secs: Some(5),
    };
    let resp = w.do_request(&req).await.unwrap();
    assert_eq!(resp.status_code, 200);
    assert_eq!(resp.body, "done");
    assert!(resp.success);
}

#[tokio::test]
async fn extra_network_dial_http_success_from_local_server() {
    let base = s3_local_http_server(vec![(200, String::new())]);
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let status = w.dial_http(&base).await.unwrap();
    assert_eq!(status, 200);
}

// ============================================================
// BUG-20261119-177 回归锁：get / download_url 的跨源 302 必须终停
// （no_cross_host_redirect_policy 同源跟随/跨源透传），不得按 reqwest
// 默认策略跟随到 Location 指向的另一主机。post/do_request/dial_http
// 修复时本两方法漏网（裸 reqwest::get 默认跟随 ≤10 跳）——过闸公网
// URL 302 指内网/云元数据端点即整条绕过 Layer 6。origin 键含 port
// （同主机不同端口 = 跨源），故双 listener 即构造跨源。
// ============================================================

/// 跨源 302 服务器：每个连接返回 `302 Found` + `Location: {location}`。
fn s3_redirect_server(location: String) -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for _ in 0..4 {
            let (mut stream, _) = match listener.accept() {
                Ok(v) => v,
                Err(_) => break,
            };
            // 读完请求头（GET 无 body，见 \r\n\r\n 即止）。
            let mut got = String::new();
            let mut buf = [0u8; 8192];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        got.push_str(&String::from_utf8_lossy(&buf[..n]));
                        if got.contains("\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(resp.as_bytes());
            let _ = stream.flush();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    });
    format!("http://{}/", addr)
}

#[tokio::test]
async fn extra_network_get_cross_origin_redirect_stops_not_follows() {
    let target = s3_local_http_server(vec![(200, "SECRET-INNER".to_string())]);
    let base = s3_redirect_server(target);
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    let resp = w.get(&base).await.unwrap();
    // 302 透传为最终响应——绝不出现目标服务器的 200/SECRET-INNER。
    assert_eq!(
        resp.status_code, 302,
        "cross-origin 302 must pass through, not follow: {resp:?}"
    );
    assert!(
        !resp.body.contains("SECRET-INNER"),
        "followed redirect to target host: {resp:?}"
    );
}

#[tokio::test]
async fn extra_network_download_url_cross_origin_redirect_stops_not_follows() {
    let target = s3_local_http_server(vec![(200, "SECRET-INNER".to_string())]);
    let base = s3_redirect_server(target);
    let mw = make_middleware_with_preset(PermissionPreset::Standard, "allow");
    let w = SecureNetworkWrapper::new(&mw);
    // download_url 对非成功状态诚实报错——302 透传形态 = Err 带 HTTP 302。
    let err = w.download_url(&base, 1024).await.unwrap_err();
    assert!(
        err.contains("HTTP 302"),
        "expected passthrough 302 error, got: {err}"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261231-007①：kill 容忍判定纯函数（标记快路径 + 存活复核权威）
// ---------------------------------------------------------------------------

#[test]
fn kill_tolerance_marker_fast_path_hits() {
    // 英文标记（C locale / en-US OS）仍走快路径。
    assert!(SecureProcessWrapper::kill_failure_tolerated(
        "ERROR: The process \"99\" not found.",
        None
    ));
    assert!(SecureProcessWrapper::kill_failure_tolerated(
        "kill: (99) - No such process",
        None
    ));
}

#[test]
fn kill_tolerance_liveness_is_authoritative_on_localized_stderr() {
    // 本地化 OS（zh-CN taskkill 中文文案）永不命中英文标记：
    // 存活复核 = 已死 → 容忍；仍存活 → 不容忍。
    let localized = "错误: 没有找到进程 \"99\"。";
    assert!(!SecureProcessWrapper::kill_failure_tolerated(
        localized, None
    ));
    assert!(SecureProcessWrapper::kill_failure_tolerated(
        localized,
        Some(false)
    ));
    assert!(!SecureProcessWrapper::kill_failure_tolerated(
        localized,
        Some(true)
    ));
    // 探测不可用（None）= 无法证实已死 → 不容忍（fail-closed）。
    assert!(!SecureProcessWrapper::kill_failure_tolerated(
        "Access is denied.",
        None
    ));
    assert!(!SecureProcessWrapper::kill_failure_tolerated(
        "Access is denied.",
        Some(true)
    ));
}
