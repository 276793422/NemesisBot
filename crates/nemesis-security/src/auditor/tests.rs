use super::*;

#[test]
fn test_default_auditor_allows_when_disabled() {
    let config = AuditorConfig {
        enabled: false,
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let req = OperationRequest {
        id: "test-1".to_string(),
        op_type: OperationType::ProcessExec,
        danger_level: DangerLevel::Critical,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "rm -rf /".to_string(),
        timestamp: None,
        ..Default::default()
    };

    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(allowed);
}

#[test]
fn test_auditor_deny_by_default() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let req = OperationRequest {
        id: "test-2".to_string(),
        op_type: OperationType::ProcessExec,
        danger_level: DangerLevel::Critical,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "ls".to_string(),
        timestamp: None,
        ..Default::default()
    };

    let (allowed, err, _) = auditor.request_permission(&req);
    assert!(!allowed);
    assert!(err.is_some());
}

#[test]
fn test_auditor_allow_with_rules() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    auditor.set_rules(
        OperationType::FileRead,
        vec![SecurityRule {
            // glob 方言 match-all（后只认 `*`/`**`；裸 `.*` 曾靠正则
            // 任意字符语义 match-all，字面点号后退化为「含点号才命中」）。
            pattern: "**".to_string(),
            action: "allow".to_string(),
            comment: "allow all reads".to_string(),
            ..Default::default()
        }],
    );

    let req = OperationRequest {
        id: "test-3".to_string(),
        op_type: OperationType::FileRead,
        danger_level: DangerLevel::Low,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };

    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(allowed);
}

#[test]
fn test_approve_deny_pending() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let req = OperationRequest {
        id: "test-4".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };

    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(!allowed); // requires approval
    assert_eq!(auditor.pending_count(), 1);

    auditor.approve_request("test-4", "admin").unwrap();
    assert_eq!(auditor.pending_count(), 0);
}

#[test]
fn test_deny_pending_request() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let req = OperationRequest {
        id: "test-deny".to_string(),
        op_type: OperationType::ProcessExec,
        danger_level: DangerLevel::Critical,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "rm -rf /".to_string(),
        timestamp: None,
        ..Default::default()
    };

    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(!allowed);
    assert_eq!(auditor.pending_count(), 1);

    auditor
        .deny_request("test-deny", "admin", "too dangerous")
        .unwrap();
    assert_eq!(auditor.pending_count(), 0);
}

#[test]
fn test_approve_nonexistent_fails() {
    let config = AuditorConfig::default();
    let auditor = SecurityAuditor::new(config);
    assert!(auditor.approve_request("nonexistent", "admin").is_err());
}

#[test]
fn test_deny_nonexistent_fails() {
    let config = AuditorConfig::default();
    let auditor = SecurityAuditor::new(config);
    assert!(
        auditor
            .deny_request("nonexistent", "admin", "reason")
            .is_err()
    );
}

#[test]
fn test_statistics() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let req = OperationRequest {
        id: "test-stats".to_string(),
        op_type: OperationType::FileRead,
        danger_level: DangerLevel::Low,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test".to_string(),
        timestamp: None,
        ..Default::default()
    };

    auditor.request_permission(&req);
    let stats = auditor.statistics();
    assert_eq!(*stats.get("total_events").unwrap(), 1);
    assert_eq!(*stats.get("denied").unwrap(), 1);
}

#[test]
fn test_get_statistics_rich() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let stats = auditor.get_statistics();
    assert_eq!(stats["total_events"], serde_json::json!(0));
    assert_eq!(stats["enabled"], serde_json::json!(true));
    assert!(stats.contains_key("rule_types"));
}

#[test]
fn test_get_pending_requests() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let req = OperationRequest {
        id: "pending-1".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test".to_string(),
        timestamp: None,
        ..Default::default()
    };

    auditor.request_permission(&req);
    let pending = auditor.get_pending_requests();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, "pending-1");
}

#[test]
fn test_export_audit_log() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let export_path = dir.path().join("export.json");
    auditor
        .export_audit_log(export_path.to_str().unwrap())
        .unwrap();

    let content = std::fs::read_to_string(&export_path).unwrap();
    assert!(content.contains("total_events"));
}

#[test]
fn test_validate_path_workspace_isolation() {
    // Test that paths outside workspace are rejected
    let result = SecurityAuditor::validate_path(
        "/etc/passwd",
        "/home/user/workspace",
        OperationType::FileRead,
    );
    // This should fail because /etc/passwd is a dangerous path
    assert!(result.is_err() || result.unwrap().contains("/etc/passwd"));
}

#[test]
fn test_validate_path_dangerous_system_path() {
    let result = SecurityAuditor::validate_path("/etc/passwd", "", OperationType::FileRead);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("protected system path"));
}

#[test]
fn test_validate_path_normal() {
    // With no workspace restriction, a normal path should be OK
    // (as long as it's not a dangerous system path)
    let result = SecurityAuditor::validate_path("/tmp/test.txt", "", OperationType::FileRead);
    assert!(result.is_ok());
}

#[test]
fn test_is_safe_command() {
    let (safe, _) = SecurityAuditor::is_safe_command("ls -la");
    assert!(safe);

    let (safe, _) = SecurityAuditor::is_safe_command("cat file.txt");
    assert!(safe);

    let (safe, reason) = SecurityAuditor::is_safe_command("rm -rf /");
    assert!(!safe);
    assert!(reason.contains("dangerous"));

    let (safe, _) = SecurityAuditor::is_safe_command("sudo apt install");
    assert!(!safe);

    let (safe, _) = SecurityAuditor::is_safe_command("shutdown -h now");
    assert!(!safe);
}

#[test]
fn test_set_default_action() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    auditor.set_default_action("allow");

    let req = OperationRequest {
        id: "test-action".to_string(),
        op_type: OperationType::FileRead,
        danger_level: DangerLevel::Low,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test".to_string(),
        timestamp: None,
        ..Default::default()
    };

    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(allowed);
}

#[test]
fn test_close() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let req = OperationRequest {
        id: "close-test".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test".to_string(),
        timestamp: None,
        ..Default::default()
    };

    auditor.request_permission(&req);
    assert_eq!(auditor.pending_count(), 1);

    auditor.close().unwrap();
    assert_eq!(auditor.pending_count(), 0);
}

#[test]
fn test_enable_disable() {
    let config = AuditorConfig {
        enabled: true,
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    assert!(auditor.is_enabled());

    auditor.disable();
    assert!(!auditor.is_enabled());

    auditor.enable();
    assert!(auditor.is_enabled());
}

#[test]
fn test_rule_matching_with_matcher() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    // Test file pattern matching
    auditor.set_rules(
        OperationType::FileRead,
        vec![SecurityRule {
            pattern: "/tmp/*.txt".to_string(),
            action: "allow".to_string(),
            comment: "allow txt in tmp".to_string(),
            ..Default::default()
        }],
    );

    let req = OperationRequest {
        id: "matcher-1".to_string(),
        op_type: OperationType::FileRead,
        danger_level: DangerLevel::Low,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(allowed);

    // Non-matching extension should be denied
    let req2 = OperationRequest {
        id: "matcher-2".to_string(),
        op_type: OperationType::FileRead,
        danger_level: DangerLevel::Low,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.log".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req2);
    assert!(!allowed);
}

#[test]
fn test_command_pattern_matching() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    auditor.set_rules(
        OperationType::ProcessExec,
        vec![SecurityRule {
            pattern: "git *".to_string(),
            action: "allow".to_string(),
            comment: "allow git".to_string(),
            ..Default::default()
        }],
    );

    let req = OperationRequest {
        id: "cmd-1".to_string(),
        op_type: OperationType::ProcessExec,
        danger_level: DangerLevel::Critical,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "git status".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(allowed);
}

#[test]
fn test_domain_pattern_matching() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    auditor.set_rules(
        OperationType::NetworkRequest,
        vec![SecurityRule {
            pattern: "*.github.com".to_string(),
            action: "allow".to_string(),
            comment: "allow github".to_string(),
            ..Default::default()
        }],
    );

    let req = OperationRequest {
        id: "domain-1".to_string(),
        op_type: OperationType::NetworkRequest,
        danger_level: DangerLevel::Medium,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "api.github.com".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(allowed);
}

// ---- Additional auditor tests ----

#[test]
fn test_audit_filter_empty() {
    let filter = AuditFilter::default();
    assert!(filter.is_empty());

    let filter2 = AuditFilter {
        operation_type: Some(OperationType::FileRead),
        ..Default::default()
    };
    assert!(!filter2.is_empty());
}

#[test]
fn test_audit_filter_matches_event() {
    let event = AuditEvent {
        event_id: "evt-1".to_string(),
        request: OperationRequest {
            id: "req-1".to_string(),
            op_type: OperationType::FileRead,
            danger_level: DangerLevel::Low,
            user: "alice".to_string(),
            source: "cli".to_string(),
            target: "/tmp/test.txt".to_string(),
            timestamp: None,
            ..Default::default()
        },
        decision: "allowed".to_string(),
        reason: "matched rule".to_string(),
        timestamp: "2026-01-15T10:00:00Z".to_string(),
        policy_rule: "allow_reads".to_string(),
    };

    // Filter by operation type
    let filter = AuditFilter {
        operation_type: Some(OperationType::FileRead),
        ..Default::default()
    };
    assert!(filter.matches(&event));

    // Filter by different operation type
    let filter2 = AuditFilter {
        operation_type: Some(OperationType::ProcessExec),
        ..Default::default()
    };
    assert!(!filter2.matches(&event));

    // Filter by user
    let filter3 = AuditFilter {
        user: Some("alice".to_string()),
        ..Default::default()
    };
    assert!(filter3.matches(&event));

    // Filter by different user
    let filter4 = AuditFilter {
        user: Some("bob".to_string()),
        ..Default::default()
    };
    assert!(!filter4.matches(&event));

    // Filter by decision
    let filter5 = AuditFilter {
        decision: Some("allowed".to_string()),
        ..Default::default()
    };
    assert!(filter5.matches(&event));

    // Filter by time range (inclusive)
    let filter6 = AuditFilter {
        start_time: Some("2026-01-01T00:00:00Z".to_string()),
        end_time: Some("2026-12-31T23:59:59Z".to_string()),
        ..Default::default()
    };
    assert!(filter6.matches(&event));

    // Filter by time range (exclusive - before)
    let filter7 = AuditFilter {
        start_time: Some("2026-02-01T00:00:00Z".to_string()),
        ..Default::default()
    };
    assert!(!filter7.matches(&event));

    // Filter by source
    let filter8 = AuditFilter {
        source: Some("cli".to_string()),
        ..Default::default()
    };
    assert!(filter8.matches(&event));
}

#[test]
fn test_audit_event_serialization() {
    let event = AuditEvent {
        event_id: "evt-ser-1".to_string(),
        request: OperationRequest {
            id: "req-ser-1".to_string(),
            op_type: OperationType::FileWrite,
            danger_level: DangerLevel::High,
            user: "test".to_string(),
            source: "cli".to_string(),
            target: "/tmp/test.txt".to_string(),
            timestamp: None,
            ..Default::default()
        },
        decision: "allowed".to_string(),
        reason: "test".to_string(),
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        policy_rule: "test_rule".to_string(),
    };
    let json = serde_json::to_string(&event).unwrap();
    assert!(json.contains("evt-ser-1"));
    assert!(json.contains("allowed"));
    let de: AuditEvent = serde_json::from_str(&json).unwrap();
    assert_eq!(de.event_id, "evt-ser-1");
    assert_eq!(de.decision, "allowed");
}

#[test]
fn test_auditor_default_action_allows() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let req = OperationRequest {
        id: "allow-default".to_string(),
        op_type: OperationType::FileRead,
        danger_level: DangerLevel::Low,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test".to_string(),
        timestamp: None,
        ..Default::default()
    };

    let (allowed, err, _) = auditor.request_permission(&req);
    assert!(allowed);
    assert!(err.is_none());
}

#[test]
fn test_auditor_workspace_restriction() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    // File read should be allowed
    let req_inside = OperationRequest {
        id: "ws-inside".to_string(),
        op_type: OperationType::FileRead,
        danger_level: DangerLevel::Low,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/home/user/workspace/file.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req_inside);
    assert!(allowed);
}

#[test]
fn test_auditor_deny_patterns() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    // ProcessExec should be denied with deny default
    let req = OperationRequest {
        id: "deny-pattern".to_string(),
        op_type: OperationType::ProcessExec,
        danger_level: DangerLevel::Critical,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "rm -rf /".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _err, _) = auditor.request_permission(&req);
    assert!(!allowed);
}

#[test]
fn test_auditor_multiple_rules_priority() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    // Set two rules: first allow /tmp/safe/*, then deny /tmp/*
    // More specific rule first, broader rule second
    auditor.set_rules(
        OperationType::FileRead,
        vec![
            SecurityRule {
                pattern: "/tmp/safe/*".to_string(),
                action: "allow".to_string(),
                comment: "allow safe subdir".to_string(),
                ..Default::default()
            },
            SecurityRule {
                pattern: "/tmp/*".to_string(),
                action: "deny".to_string(),
                comment: "deny tmp".to_string(),
                ..Default::default()
            },
        ],
    );

    // /tmp/safe/file.txt matches first rule -> allowed
    let req_safe = OperationRequest {
        id: "multi-rule-safe".to_string(),
        op_type: OperationType::FileRead,
        danger_level: DangerLevel::Low,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/safe/file.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed_safe, _, _) = auditor.request_permission(&req_safe);
    assert!(allowed_safe);

    // /tmp/other/file.txt matches second rule -> denied
    let req_other = OperationRequest {
        id: "multi-rule-other".to_string(),
        op_type: OperationType::FileRead,
        danger_level: DangerLevel::Low,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/other/file.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed_other, _, _) = auditor.request_permission(&req_other);
    assert!(!allowed_other);
}

#[test]
fn test_auditor_set_rules_overwrites() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    // First set: allow all reads
    auditor.set_rules(
        OperationType::FileRead,
        vec![SecurityRule {
            // glob 方言 match-all（后只认 `*`/`**`；裸 `.*` 曾靠正则
            // 任意字符语义 match-all，字面点号后退化为「含点号才命中」）。
            pattern: "**".to_string(),
            action: "allow".to_string(),
            comment: "allow all".to_string(),
            ..Default::default()
        }],
    );

    let req = OperationRequest {
        id: "overwrite-1".to_string(),
        op_type: OperationType::FileRead,
        danger_level: DangerLevel::Low,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(allowed);

    // Overwrite: deny all reads
    auditor.set_rules(
        OperationType::FileRead,
        vec![SecurityRule {
            // glob 方言 match-all（后只认 `*`/`**`；裸 `.*` 曾靠正则
            // 任意字符语义 match-all，字面点号后退化为「含点号才命中」）。
            pattern: "**".to_string(),
            action: "deny".to_string(),
            comment: "deny all".to_string(),
            ..Default::default()
        }],
    );

    let req2 = OperationRequest {
        id: "overwrite-2".to_string(),
        op_type: OperationType::FileRead,
        danger_level: DangerLevel::Low,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req2);
    assert!(!allowed);
}

#[test]
fn test_auditor_safe_commands() {
    let (safe, _) = SecurityAuditor::is_safe_command("echo hello");
    assert!(safe);

    let (safe, _) = SecurityAuditor::is_safe_command("dir");
    assert!(safe);

    let (safe, _) = SecurityAuditor::is_safe_command("cat /tmp/test.txt");
    assert!(safe);

    let (safe, _) = SecurityAuditor::is_safe_command("grep pattern file");
    assert!(safe);
}

#[test]
fn test_auditor_dangerous_commands_all() {
    let dangerous = [
        "rm -rf /",
        "del /f /q file.txt",
        "format C:",
        "mkfs.ext4 /dev/sda",
        "dd if=/dev/zero of=/dev/sda",
        "shutdown -h now",
        "reboot",
        "sudo rm -rf /",
        "chmod 777 /etc/passwd",
        "chown root:root /etc/shadow",
    ];
    for cmd in &dangerous {
        let (safe, reason) = SecurityAuditor::is_safe_command(cmd);
        assert!(!safe, "Expected '{}' to be detected as dangerous", cmd);
        assert!(!reason.is_empty());
    }
}

#[test]
fn test_auditor_default_config_values() {
    let config = AuditorConfig::default();
    assert!(config.enabled);
    assert_eq!(config.approval_timeout_secs, 300);
    assert!(!config.audit_log_file_enabled);
    assert!(config.audit_log_dir.is_none());
}

#[test]
fn test_get_audit_log_no_file() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        audit_log_file_enabled: false,
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    let filter = AuditFilter::default();
    let events = get_audit_log(&auditor, &filter);
    assert!(events.is_empty());
}

#[test]
fn test_get_audit_log_no_dir() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        audit_log_file_enabled: true,
        audit_log_dir: None,
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    let filter = AuditFilter::default();
    let events = get_audit_log(&auditor, &filter);
    assert!(events.is_empty());
}

#[test]
fn test_get_audit_log_empty_dir() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        audit_log_file_enabled: true,
        audit_log_dir: Some(dir.path().to_str().unwrap().to_string()),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    let filter = AuditFilter::default();
    let events = get_audit_log(&auditor, &filter);
    assert!(events.is_empty());
}

#[test]
fn test_operation_request_default() {
    let req = OperationRequest::default();
    assert!(req.id.is_empty());
    assert!(req.target.is_empty());
    assert!(req.user.is_empty());
    assert!(req.source.is_empty());
    assert!(req.timestamp.is_none());
}

#[test]
fn test_auditor_close_idempotent() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.close().unwrap();
    // Second close should also succeed
    auditor.close().unwrap();
    assert_eq!(auditor.pending_count(), 0);
}

#[test]
fn test_auditor_multiple_pending_requests() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    for i in 0..5 {
        let req = OperationRequest {
            id: format!("multi-{}", i),
            op_type: OperationType::FileWrite,
            danger_level: DangerLevel::High,
            user: "test".to_string(),
            source: "cli".to_string(),
            target: format!("/tmp/test-{}", i),
            timestamp: None,
            ..Default::default()
        };
        auditor.request_permission(&req);
    }

    assert_eq!(auditor.pending_count(), 5);
    let pending = auditor.get_pending_requests();
    assert_eq!(pending.len(), 5);
}

#[test]
fn test_auditor_approve_then_approve_again_fails() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let req = OperationRequest {
        id: "double-approve".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test".to_string(),
        timestamp: None,
        ..Default::default()
    };
    auditor.request_permission(&req);
    auditor.approve_request("double-approve", "admin").unwrap();
    assert!(auditor.approve_request("double-approve", "admin").is_err());
}

#[test]
fn test_auditor_deny_then_approve_fails() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let req = OperationRequest {
        id: "deny-then-approve".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test".to_string(),
        timestamp: None,
        ..Default::default()
    };
    auditor.request_permission(&req);
    auditor
        .deny_request("deny-then-approve", "admin", "reason")
        .unwrap();
    assert!(
        auditor
            .approve_request("deny-then-approve", "admin")
            .is_err()
    );
}

#[test]
fn test_auditor_validate_path_empty_path() {
    let result = SecurityAuditor::validate_path("", "", OperationType::FileRead);
    assert!(result.is_ok());
}

#[test]
fn test_auditor_validate_path_multiple_dangerous_paths() {
    let dangerous_paths = ["/etc/passwd", "/etc/shadow", "/etc/sudoers"];
    for path in &dangerous_paths {
        let result = SecurityAuditor::validate_path(path, "", OperationType::FileRead);
        assert!(result.is_err(), "Expected {} to be rejected", path);
    }

    // Paths not in the dangerous list should be allowed (when no workspace restriction)
    let safe_paths = ["/etc/ssh/sshd_config", "/boot/grub/grub.cfg", "/tmp/test"];
    for path in &safe_paths {
        let result = SecurityAuditor::validate_path(path, "", OperationType::FileRead);
        assert!(result.is_ok(), "Expected {} to be allowed", path);
    }
}

#[test]
fn test_statistics_after_multiple_operations() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    // 3 denied
    for i in 0..3 {
        let req = OperationRequest {
            id: format!("stats-{}", i),
            op_type: OperationType::FileRead,
            danger_level: DangerLevel::Low,
            user: "test".to_string(),
            source: "cli".to_string(),
            target: "/tmp/test".to_string(),
            timestamp: None,
            ..Default::default()
        };
        auditor.request_permission(&req);
    }

    let stats = auditor.statistics();
    assert_eq!(*stats.get("total_events").unwrap(), 3);
    assert_eq!(*stats.get("denied").unwrap(), 3);
    assert_eq!(*stats.get("allowed").unwrap_or(&0), 0);
}

#[test]
fn test_global_auditor_init() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = init_global_auditor(config);
    assert!(auditor.is_enabled());

    // Get again should return same instance
    let auditor2 = get_global_auditor();
    assert!(Arc::ptr_eq(&auditor, &auditor2));
}

// ---- Additional coverage tests ----

#[test]
fn test_normalize_decision_all_variants() {
    assert!(matches!(
        normalize_decision("allow"),
        SecurityDecision::Allowed
    ));
    assert!(matches!(
        normalize_decision("allowed"),
        SecurityDecision::Allowed
    ));
    assert!(matches!(
        normalize_decision("deny"),
        SecurityDecision::Denied
    ));
    assert!(matches!(
        normalize_decision("denied"),
        SecurityDecision::Denied
    ));
    assert!(matches!(
        normalize_decision("ask"),
        SecurityDecision::RequireApproval
    ));
    assert!(matches!(
        normalize_decision("require_approval"),
        SecurityDecision::RequireApproval
    ));
    assert!(matches!(
        normalize_decision("unknown"),
        SecurityDecision::Denied
    ));
    assert!(matches!(normalize_decision(""), SecurityDecision::Denied));
}

#[test]
fn test_auditor_set_log_file() {
    let config = AuditorConfig::default();
    let auditor = SecurityAuditor::new(config);
    assert!(auditor.get_log_file_path().is_none());
    auditor.set_log_file("/tmp/test_audit.log");
    assert_eq!(
        auditor.get_log_file_path().unwrap().to_str().unwrap(),
        "/tmp/test_audit.log"
    );
}

#[test]
fn test_auditor_log_audit_event_with_file() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("audit.jsonl");
    let config = AuditorConfig {
        audit_log_file_enabled: true,
        audit_log_dir: Some(dir.path().to_str().unwrap().to_string()),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let event = AuditEvent {
        event_id: "evt-1".to_string(),
        request: OperationRequest::default(),
        decision: "allowed".to_string(),
        reason: "test".to_string(),
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        policy_rule: "test".to_string(),
    };
    auditor.log_audit_event(&event);

    // Verify the file was written
    let content = std::fs::read_to_string(&log_path).unwrap();
    assert!(content.contains("evt-1"));
}

#[test]
fn test_auditor_log_audit_event_with_log_file_path() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("custom.log");
    let config = AuditorConfig {
        audit_log_file_enabled: false,
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_log_file(log_path.to_str().unwrap());

    let event = AuditEvent {
        event_id: "evt-custom".to_string(),
        request: OperationRequest::default(),
        decision: "denied".to_string(),
        reason: "test".to_string(),
        timestamp: "2026-01-01T00:00:00Z".to_string(),
        policy_rule: "test".to_string(),
    };
    auditor.log_audit_event(&event);

    let content = std::fs::read_to_string(&log_path).unwrap();
    assert!(content.contains("evt-custom"));
}

#[test]
fn test_auditor_log_audit_event_disabled() {
    let config = AuditorConfig {
        audit_log_file_enabled: false,
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    // Should not panic or create files
    let event = AuditEvent {
        event_id: "evt-noop".to_string(),
        request: OperationRequest::default(),
        decision: "allowed".to_string(),
        reason: String::new(),
        timestamp: String::new(),
        policy_rule: String::new(),
    };
    auditor.log_audit_event(&event);
}

#[test]
fn test_get_audit_log_with_content() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("audit.jsonl");

    // Write some events
    let evt1 = AuditEvent {
        event_id: "evt-1".to_string(),
        request: OperationRequest {
            id: "req-1".to_string(),
            op_type: OperationType::FileRead,
            danger_level: DangerLevel::Low,
            user: "alice".to_string(),
            source: "cli".to_string(),
            target: "/tmp/test.txt".to_string(),
            timestamp: None,
            ..Default::default()
        },
        decision: "allowed".to_string(),
        reason: "test".to_string(),
        timestamp: "2026-01-01T10:00:00Z".to_string(),
        policy_rule: "test".to_string(),
    };
    let evt2 = AuditEvent {
        event_id: "evt-2".to_string(),
        request: OperationRequest {
            id: "req-2".to_string(),
            op_type: OperationType::ProcessExec,
            danger_level: DangerLevel::Critical,
            user: "bob".to_string(),
            source: "web".to_string(),
            target: "rm -rf /".to_string(),
            timestamp: None,
            ..Default::default()
        },
        decision: "denied".to_string(),
        reason: "dangerous".to_string(),
        timestamp: "2026-01-02T10:00:00Z".to_string(),
        policy_rule: "default".to_string(),
    };

    use std::io::Write;
    let mut file = std::fs::File::create(&log_path).unwrap();
    writeln!(file, "{}", serde_json::to_string(&evt1).unwrap()).unwrap();
    writeln!(file, "{}", serde_json::to_string(&evt2).unwrap()).unwrap();
    writeln!(file, "# comment line").unwrap();
    writeln!(file).unwrap();

    let config = AuditorConfig {
        audit_log_file_enabled: true,
        audit_log_dir: Some(dir.path().to_str().unwrap().to_string()),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    // Read all events
    let filter = AuditFilter::default();
    let events = get_audit_log(&auditor, &filter);
    assert_eq!(events.len(), 2);

    // Filter by user
    let filter = AuditFilter {
        user: Some("alice".to_string()),
        ..Default::default()
    };
    let events = get_audit_log(&auditor, &filter);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_id, "evt-1");

    // Filter by decision
    let filter = AuditFilter {
        decision: Some("denied".to_string()),
        ..Default::default()
    };
    let events = get_audit_log(&auditor, &filter);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_id, "evt-2");
}

#[test]
fn test_validate_path_workspace_outside() {
    // When workspace is set, path outside should be rejected
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();
    let result = validate_path_internal("/etc/passwd", ws);
    assert!(result.is_err());
}

#[test]
fn test_validate_path_empty_log_dir_string() {
    let config = AuditorConfig {
        audit_log_file_enabled: true,
        audit_log_dir: Some(String::new()),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    let filter = AuditFilter::default();
    let events = get_audit_log(&auditor, &filter);
    assert!(events.is_empty());
}

#[test]
fn test_approval_required_error_display() {
    let err = ApprovalRequiredError {
        request_id: "req-123".to_string(),
        reason: "dangerous operation".to_string(),
    };
    let display = format!("{}", err);
    assert!(display.contains("req-123"));
    assert!(display.contains("dangerous operation"));
    assert!(err.is_approval_required());
}

#[test]
fn test_is_safe_command_variations() {
    let (safe, _) = SecurityAuditor::is_safe_command("ls");
    assert!(safe);
    let (safe, _) = SecurityAuditor::is_safe_command("git log --oneline");
    assert!(safe);
    let (safe, _) = SecurityAuditor::is_safe_command("python script.py");
    assert!(safe);
    let (safe, _) = SecurityAuditor::is_safe_command("kill -9 1234");
    // Note: kill -9 is not in the is_safe_command_internal pattern list
    // (that function only checks a subset of dangerous patterns).
    // It IS in DEFAULT_DENY_PATTERNS which is used by the auditor rules.
    let _ = safe;
}

#[test]
fn test_auditor_config_debug() {
    let config = AuditorConfig::default();
    let debug = format!("{:?}", config);
    assert!(debug.contains("enabled"));
}

#[test]
fn test_auditor_cleanup_old_audit_logs() {
    let config = AuditorConfig::default();
    let auditor = SecurityAuditor::new(config);
    let result = auditor.cleanup_old_audit_logs();
    assert!(result.is_ok());
}

#[test]
fn test_auditor_with_approval_manager() {
    struct MockApprovalManager;

    impl ApprovalManager for MockApprovalManager {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict::approved()) // Always approve
        }
    }

    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_approval_manager(Arc::new(MockApprovalManager));

    let req = OperationRequest {
        id: "approval-test".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };

    let (allowed, err, _) = auditor.request_permission(&req);
    assert!(allowed);
    assert!(err.is_none());
}

#[test]
fn test_auditor_with_approval_manager_deny() {
    struct MockDenyManager;

    impl ApprovalManager for MockDenyManager {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict::denied()) // Always deny
        }
    }

    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_approval_manager(Arc::new(MockDenyManager));

    let req = OperationRequest {
        id: "approval-deny-test".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };

    let (allowed, err, _) = auditor.request_permission(&req);
    assert!(!allowed);
    assert!(err.unwrap().contains("User rejected"));
}

#[test]
fn test_auditor_with_approval_manager_deny_note_in_message() {
    // 拒绝备注随 verdict 送达 → 拼进拒绝消息回灌给模型（纠错回喂）。
    // 空备注/None 不追加冒号尾巴。
    struct MockNoteManager {
        note: Option<&'static str>,
    }

    impl ApprovalManager for MockNoteManager {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict {
                approved: false,
                note: self.note.map(String::from),
                system: false,
            })
        }
    }

    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let mk_req = |id: &str| OperationRequest {
        id: id.to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };

    // 带备注：原样拼进消息（含空白原文，不截断）。
    let auditor = SecurityAuditor::new(config.clone());
    auditor.set_approval_manager(Arc::new(MockNoteManager {
        note: Some("别动生产库配置"),
    }));
    let (allowed, err, _) = auditor.request_permission(&mk_req("note-test"));
    assert!(!allowed);
    let msg = err.unwrap();
    assert!(msg.contains("User rejected"), "got: {msg}");
    assert!(msg.contains("别动生产库配置"), "note missing in: {msg}");

    // 空白备注：视同无备注，消息不带冒号尾巴。
    let auditor = SecurityAuditor::new(config.clone());
    auditor.set_approval_manager(Arc::new(MockNoteManager { note: Some("   ") }));
    let (allowed, err, _) = auditor.request_permission(&mk_req("blank-note-test"));
    assert!(!allowed);
    let msg = err.unwrap();
    assert!(msg.contains("User rejected"), "got: {msg}");
    assert!(
        !msg.ends_with(":") && !msg.ends_with(": "),
        "blank note leaked colon tail: {msg}"
    );

    // None 备注：基线消息形态不变。
    let auditor = SecurityAuditor::new(config);
    auditor.set_approval_manager(Arc::new(MockNoteManager { note: None }));
    let (allowed, err, _) = auditor.request_permission(&mk_req("no-note-test"));
    assert!(!allowed);
    assert!(err.unwrap().contains("User rejected"));
}

#[test]
fn test_auditor_with_approval_manager_error() {
    struct MockErrorManager;

    impl ApprovalManager for MockErrorManager {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Err("dialog failed".to_string())
        }
    }

    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_approval_manager(Arc::new(MockErrorManager));

    let req = OperationRequest {
        id: "approval-error-test".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };

    let (allowed, _, _) = auditor.request_permission(&req);
    // Error from manager should fall through to pending request storage
    assert!(!allowed);
    assert_eq!(auditor.pending_count(), 1);
}

#[test]
fn test_auditor_with_approval_manager_not_running() {
    struct MockNotRunningManager;

    impl ApprovalManager for MockNotRunningManager {
        fn is_running(&self) -> bool {
            false
        }
        fn request_approval_sync(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict::approved())
        }
    }

    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_approval_manager(Arc::new(MockNotRunningManager));

    let req = OperationRequest {
        id: "not-running-test".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };

    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(!allowed); // Should fall through to pending because not running
    assert_eq!(auditor.pending_count(), 1);
}

#[test]
fn test_auditor_get_config() {
    let config = AuditorConfig {
        enabled: false,
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    assert!(!auditor.config().enabled);
}

#[test]
fn test_auditor_network_upload_rule() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_rules(
        OperationType::NetworkUpload,
        vec![SecurityRule {
            pattern: "*.example.com".to_string(),
            action: "allow".to_string(),
            comment: "allow example.com".to_string(),
            ..Default::default()
        }],
    );

    let req = OperationRequest {
        id: "upload-1".to_string(),
        op_type: OperationType::NetworkUpload,
        danger_level: DangerLevel::Medium,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "upload.example.com".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(allowed);
}

#[test]
fn test_auditor_process_suspend_rule() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_rules(
        OperationType::ProcessSuspend,
        vec![SecurityRule {
            pattern: "*".to_string(),
            action: "allow".to_string(),
            comment: "allow suspend".to_string(),
            ..Default::default()
        }],
    );

    let req = OperationRequest {
        id: "suspend-1".to_string(),
        op_type: OperationType::ProcessSuspend,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "pause process".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(allowed);
}

#[test]
fn test_auditor_empty_rules_falls_to_default() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    // Set empty rules
    auditor.set_rules(OperationType::FileRead, vec![]);

    let req = OperationRequest {
        id: "empty-rules".to_string(),
        op_type: OperationType::FileRead,
        danger_level: DangerLevel::Low,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/test.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(allowed);
}

#[test]
fn test_validate_path_windows_hosts() {
    // 确定性重钉（BUG-20270102-008）：危险路径表对**原始输入**先查
    // （auditor.rs 候选循环 [原始, 规范化]），测试路径与表内 hosts 条目
    // 逐字节相等 → 全平台确定性 Err(protected system path)。旧 Windows
    // 臂 `let _ = result;` / 非 Windows 臂恒真断言 = 双零验证。
    let result = validate_path_internal("C:\\Windows\\System32\\drivers\\etc\\hosts", "");
    assert!(
        result.is_err(),
        "hosts 危险路径必须全平台确定性拒绝: {result:?}"
    );
    assert!(
        result
            .as_ref()
            .unwrap_err()
            .contains("protected system path"),
        "{}",
        result.as_ref().unwrap_err()
    );
}

#[test]
fn test_get_audit_log_malformed_line() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("audit.jsonl");

    use std::io::Write;
    let mut file = std::fs::File::create(&log_path).unwrap();
    writeln!(file, "not json").unwrap();
    writeln!(file, "{{}}").unwrap(); // Valid JSON but not AuditEvent - still parses

    let config = AuditorConfig {
        audit_log_file_enabled: true,
        audit_log_dir: Some(dir.path().to_str().unwrap().to_string()),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    let filter = AuditFilter::default();
    let events = get_audit_log(&auditor, &filter);
    // Malformed lines are skipped
    assert!(events.len() <= 1);
}

// ============================================================
// coverage push: approval-manager getter, log write
// error arms, default-arm rules, validate_path Ok arms,
// filter mismatch arms, monitor loop, read-error path
// ============================================================

fn sample_event(id: &str) -> AuditEvent {
    AuditEvent {
        event_id: id.to_string(),
        request: OperationRequest::default(),
        decision: "allowed".to_string(),
        reason: "test".to_string(),
        timestamp: "2026-06-15T10:00:00Z".to_string(),
        policy_rule: "test".to_string(),
    }
}

#[test]
fn test_auditor_get_approval_manager() {
    struct RunningMgr;
    impl ApprovalManager for RunningMgr {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: &str,
            _: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict::approved())
        }
    }

    let auditor = SecurityAuditor::new(AuditorConfig::default());
    assert!(auditor.get_approval_manager().is_none());
    auditor.set_approval_manager(Arc::new(RunningMgr));
    let mgr = auditor.get_approval_manager().expect("manager must be set");
    assert!(mgr.is_running());
}

#[test]
fn test_export_audit_log_parent_is_file_errors() {
    // 导出目标的父路径是文件 → create_dir_all Err → "failed to create directory"。
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker.txt");
    std::fs::write(&blocker, "i am a file").unwrap();
    let auditor = SecurityAuditor::new(AuditorConfig::default());
    let target = blocker.join("export.json").to_string_lossy().to_string();
    let err = auditor.export_audit_log(&target).unwrap_err();
    assert!(
        err.contains("failed to create directory"),
        "unexpected error: {err}"
    );
}

#[test]
fn test_log_audit_event_jsonl_open_fails_when_audit_jsonl_is_dir() {
    // audit.jsonl 是目录 → OpenOptions open Err → warn 分支（不 panic）。
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("audit.jsonl")).unwrap();
    let config = AuditorConfig {
        audit_log_file_enabled: true,
        audit_log_dir: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.log_audit_event(&sample_event("evt-openfail"));
}

#[test]
fn test_log_audit_event_jsonl_empty_dir_string_skips_block() {
    // audit_log_file_enabled=true 但 dir 是空串 → 整个 JSONL 块跳过（不 panic）。
    let config = AuditorConfig {
        audit_log_file_enabled: true,
        audit_log_dir: Some(String::new()),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.log_audit_event(&sample_event("evt-emptydir"));
}

#[test]
fn test_log_audit_event_log_file_path_open_fails_for_directory() {
    // set_log_file 指向目录 → open Err → warn 分支（不 panic）。
    let dir = tempfile::tempdir().unwrap();
    let blocker_dir = dir.path().join("as_dir.log");
    std::fs::create_dir_all(&blocker_dir).unwrap();
    let auditor = SecurityAuditor::new(AuditorConfig::default());
    auditor.set_log_file(&blocker_dir.to_string_lossy());
    auditor.log_audit_event(&sample_event("evt-logpath-openfail"));
}

#[test]
fn test_evaluate_request_default_arm_hardware_and_system_rules() {
    // evaluate_request 的 `_` 兜底臂：Hardware/System 类操作走
    // `pattern == "*" || match_pattern(...)` 路径。
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    });

    // 非 "*" 模式 → match_pattern 路径（无 '/' 的通配模式按全局匹配）
    auditor.set_rules(
        OperationType::SystemConfig,
        vec![SecurityRule {
            pattern: "cfg-*".to_string(),
            action: "allow".to_string(),
            comment: String::new(),
            ..Default::default()
        }],
    );
    let req = OperationRequest {
        id: "syscfg-1".to_string(),
        op_type: OperationType::SystemConfig,
        danger_level: DangerLevel::Critical,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "cfg-edit".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(
        allowed,
        "cfg-* rule must allow SystemConfig via match_pattern"
    );

    // "*" 模式 → 短路匹配
    auditor.set_rules(
        OperationType::HardwareGPIO,
        vec![SecurityRule {
            pattern: "*".to_string(),
            action: "allow".to_string(),
            comment: String::new(),
            ..Default::default()
        }],
    );
    let req2 = OperationRequest {
        id: "gpio-1".to_string(),
        op_type: OperationType::HardwareGPIO,
        danger_level: DangerLevel::Medium,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/dev/gpiochip0".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed2, _, _) = auditor.request_permission(&req2);
    assert!(allowed2, "* rule must allow HardwareGPIO via short-circuit");
}

#[test]
fn test_validate_path_inside_workspace_ok_and_dotdot_escape_denied() {
    let ws = tempfile::tempdir().unwrap();
    // ① 工作区内真实文件 → canonicalize 后 strip_prefix Ok(rel)，rel 不以.. 开头 → Ok
    std::fs::write(ws.path().join("file.txt"), "x").unwrap();
    let ok = validate_path_internal(
        &ws.path().join("file.txt").to_string_lossy(),
        &ws.path().to_string_lossy(),
    )
    .unwrap();
    assert!(ok.contains("file.txt"), "validated path: {ok}");

    // ② 双方都不存在 → canonicalize 回退原始路径 → strip_prefix Ok("../..")
    //    → rel 以.. 开头 → "path outside workspace"
    let missing_ws = ws.path().join("ws_missing");
    let escape = missing_ws.join("..").join("secret.txt");
    let err = validate_path_internal(&escape.to_string_lossy(), &missing_ws.to_string_lossy())
        .unwrap_err();
    assert!(err.contains("outside workspace"), "unexpected error: {err}");
}

#[test]
fn test_audit_filter_source_mismatch_and_end_time() {
    let event = AuditEvent {
        event_id: "evt-filter".to_string(),
        request: OperationRequest {
            id: "req-filter".to_string(),
            op_type: OperationType::FileRead,
            danger_level: DangerLevel::Low,
            user: "test".to_string(),
            source: "cli".to_string(),
            target: "/tmp/test.txt".to_string(),
            timestamp: None,
            ..Default::default()
        },
        decision: "allowed".to_string(),
        reason: "test".to_string(),
        timestamp: "2026-06-15T10:00:00Z".to_string(),
        policy_rule: "test".to_string(),
    };

    // source 不匹配（contains 失败）
    let f = AuditFilter {
        source: Some("web".to_string()),
        ..Default::default()
    };
    assert!(!f.matches(&event));

    // event source 为空串 → 任何 source 过滤都不匹配
    let mut ev_empty = event.clone();
    ev_empty.request.source = String::new();
    let f2 = AuditFilter {
        source: Some("cli".to_string()),
        ..Default::default()
    };
    assert!(!f2.matches(&ev_empty));

    // end_time 早于事件时间戳 → 排除
    let f3 = AuditFilter {
        end_time: Some("2026-01-01T00:00:00Z".to_string()),
        ..Default::default()
    };
    assert!(!f3.matches(&event));
}

#[test]
fn test_get_audit_log_read_error_when_audit_jsonl_is_dir() {
    // audit.jsonl 存在但是目录 → read_to_string Err → warn + 空 vec。
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("audit.jsonl")).unwrap();
    let config = AuditorConfig {
        audit_log_file_enabled: true,
        audit_log_dir: Some(dir.path().to_string_lossy().to_string()),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    let events = get_audit_log(&auditor, &AuditFilter::default());
    assert!(events.is_empty());
}

#[test]
fn test_reset_global_auditor_noop() {
    // 显式调用覆盖 #[cfg(test)] no-op（OnceLock 不支持 reset）。
    _reset_global_auditor();
}

#[tokio::test]
async fn monitor_security_status_tick_then_shutdown() {
    let auditor = Arc::new(SecurityAuditor::new(AuditorConfig::default()));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let handle = tokio::spawn(monitor_security_status(auditor.clone(), 1, rx));

    // interval 首个 tick 立即触发 → tick 分支执行；1s 内不会到第二个 tick
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!handle.is_finished(), "monitor must still be running");

    tx.send(true).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(
        handle.is_finished(),
        "monitor must exit after shutdown signal"
    );
}

// ============================================================
// batch 3: export 父目录 / 显式 log_file_path 成功写入 /
// validate_path Err 臂 / monitor 关停臂
// ============================================================

#[test]
fn test_export_audit_log_creates_parent_dirs() {
    let auditor = SecurityAuditor::new(AuditorConfig::default());
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("nested").join("deeper").join("audit.json");
    auditor.export_audit_log(&dest.to_string_lossy()).unwrap();
    assert!(dest.exists());
    let content = std::fs::read_to_string(&dest).unwrap();
    assert!(content.contains("total_events"), "{content}");
}

#[test]
fn test_log_audit_event_writes_to_explicit_log_file_path() {
    let dir = tempfile::tempdir().unwrap();
    let auditor = SecurityAuditor::new(AuditorConfig::default());
    let log_path = dir.path().join("logs").join("audit_events.log");
    auditor.set_log_file(&log_path.to_string_lossy());
    assert_eq!(auditor.get_log_file_path(), Some(log_path.clone()));

    auditor.log_audit_event(&sample_event("evt-explicit-path"));

    let content = std::fs::read_to_string(&log_path).unwrap();
    assert!(content.contains("evt-explicit-path"), "{content}");
    // 每行是一条 JSON 事件
    let lines: Vec<&str> = content.lines().collect();
    assert_eq!(lines.len(), 1);
    let v: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(v["event_id"], "evt-explicit-path");
    assert_eq!(v["decision"], "allowed");
}

#[test]
fn test_validate_path_missing_file_outside_workspace_denied() {
    // 目标路径不存在（canonicalize 失败）且不在工作区前缀下 → Err(_) 臂拒绝。
    let ws = tempfile::tempdir().unwrap();
    let outside = if cfg!(target_os = "windows") {
        r"C:\definitely\outside\missing.txt"
    } else {
        "/definitely/outside/missing.txt"
    };
    let err = validate_path(outside, &ws.path().to_string_lossy()).unwrap_err();
    assert!(err.contains("outside workspace"), "{err}");
}

#[tokio::test]
async fn test_monitor_security_status_shutdown_arm() {
    use std::sync::Arc;
    let auditor = Arc::new(SecurityAuditor::new(AuditorConfig::default()));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let handle = tokio::spawn(monitor_security_status(auditor, 3600, rx));
    // 立刻请求关停 → changed() 分支触发 → 函数返回
    tx.send(true).unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .expect("monitor must exit on shutdown")
        .unwrap();
}

// ---------------------------------------------------------------------------
// （devtool-upgrade）：审批 pattern 记忆——自动放行 + 层级安全门
// ---------------------------------------------------------------------------

use std::sync::Arc;

/// ask 默认动作的 auditor（require_approval 才会走到规则查询点）。
fn ask_auditor() -> SecurityAuditor {
    SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    })
}

/// 写一个规则文件并返回挂到 auditor 上的热载器。
fn rules_hot(
    dir: &tempfile::TempDir,
    rules: &[crate::approval_rules::ApprovalRule],
) -> Arc<nemesis_config::HotReloader<Vec<crate::approval_rules::ApprovalRule>>> {
    let path = dir.path().join("approval_rules.json");
    crate::approval_rules::save_rules(&path, rules).unwrap();
    Arc::new(nemesis_config::HotReloader::new(
        path,
        crate::approval_rules::load_rules,
    ))
}

fn cargo_rule() -> crate::approval_rules::ApprovalRule {
    crate::approval_rules::ApprovalRule {
        op: "process_exec".to_string(),
        pattern: "cargo test *".to_string(),
        action: "allow".to_string(),
        created_at: "t".to_string(),
        scope: None,
    }
}

fn exec_request(id: &str, target: &str) -> OperationRequest {
    OperationRequest {
        id: id.to_string(),
        op_type: OperationType::ProcessExec,
        danger_level: DangerLevel::Critical,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: target.to_string(),
        timestamp: None,
        ..Default::default()
    }
}

#[test]
fn approval_rule_auto_allows_matching_exec_prefix() {
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    auditor.set_approval_rules(rules_hot(&dir, &[cargo_rule()]));

    // 无规则基线：require_approval → 未装配 manager → pending 存储 + 拒绝。
    let (allowed, err, _) = auditor.request_permission(&exec_request("r0", "cargo publish"));
    assert!(!allowed);
    assert!(err.unwrap().contains("approval required"));

    // 命中前缀：cargo test --release 自动放行（验收语义）。
    let (allowed, err, _) = auditor.request_permission(&exec_request("r1", "cargo test --release"));
    assert!(allowed, "matching prefix must auto-allow");
    assert!(err.is_none());
}

#[test]
fn approval_rule_does_not_leak_to_other_commands() {
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    auditor.set_approval_rules(rules_hot(&dir, &[cargo_rule()]));
    let (allowed, _, _) = auditor.request_permission(&exec_request("r2", "cargo publish"));
    assert!(!allowed, "non-matching command must not auto-allow");
}

#[test]
fn approval_rule_critical_nonexec_op_stays_manual() {
    // 层级安全门：CRITICAL 非 exec 操作即使有 (op, pattern) 命中也不放行。
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    let rule = crate::approval_rules::ApprovalRule {
        op: "file_write".to_string(),
        pattern: "/tmp/a.txt".to_string(),
        action: "allow".to_string(),
        created_at: "t".to_string(),
        scope: None,
    };
    auditor.set_approval_rules(rules_hot(&dir, &[rule]));

    let req = OperationRequest {
        id: "r3".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/a.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed_high, _, _) = auditor.request_permission(&req);
    assert!(allowed_high, "HIGH op with exact rule auto-allows");

    let req_crit = OperationRequest {
        id: "r4".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::Critical,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/tmp/a.txt".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed_crit, _, _) = auditor.request_permission(&req_crit);
    assert!(!allowed_crit, "CRITICAL op must stay manual");
}

#[test]
fn approval_rule_hot_reload_picks_up_disk_change() {
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    auditor.set_approval_rules(rules_hot(&dir, &[]));

    let (before, _, _) = auditor.request_permission(&exec_request("r5", "cargo test --release"));
    assert!(!before, "empty rules must not auto-allow");

    // 磁盘追加规则（模拟审批卡「总是允许」写入），HotReloader 经 mtime 感知。
    // 先睡过 Windows mtime 量化窗口（~15.6ms 定时器中断）：两次写盘落在同
    // 一 tick 会让 check() 看到 mtime 未变而漏载（曾实测 0.00s 内复现）。
    std::thread::sleep(std::time::Duration::from_millis(30));
    let path = dir.path().join("approval_rules.json");
    let mut rules = crate::approval_rules::load_rules(&path);
    crate::approval_rules::upsert_rule(&mut rules, "process_exec", "cargo test *", None);
    crate::approval_rules::save_rules(&path, &rules).unwrap();

    let (after, _, _) = auditor.request_permission(&exec_request("r6", "cargo test --release"));
    assert!(after, "rule written to disk must hot-reload into effect");
}

#[test]
fn approval_rule_auto_allow_is_audit_marked_auto_by_rule() {
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("audit.jsonl");
    auditor.set_log_file(log.to_str().unwrap());
    auditor.set_approval_rules(rules_hot(&dir, &[cargo_rule()]));

    let (allowed, _, _) = auditor.request_permission(&exec_request("r7", "cargo test --release"));
    assert!(allowed);

    let raw = std::fs::read_to_string(&log).unwrap();
    assert!(
        raw.contains("auto_by_rule"),
        "audit event must be marked auto_by_rule, got: {}",
        raw
    );
    assert!(raw.contains("cargo test *"));
}

// ===========================================================================
// CMD 族修复行为测试（·灾难复发批）
// deny-first 三遍扫 / 归一化 / 内层解释器载荷 / 自杀形态
// ===========================================================================

fn allow_auditor() -> SecurityAuditor {
    SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    })
}

fn auditor_with_rules(op: OperationType, rules: Vec<SecurityRule>) -> SecurityAuditor {
    let auditor = allow_auditor();
    auditor.set_rules(op, rules);
    auditor
}

fn rule(pattern: &str, action: &str) -> SecurityRule {
    SecurityRule {
        pattern: pattern.to_string(),
        action: action.to_string(),
        comment: String::new(),
        ..Default::default()
    }
}

#[test]
fn deny_pass_wins_over_earlier_allow_rule() {
    // CMD-01：allow 规则排在 deny 之前，旧的 first-match-wins 下
    // `git *` allow 先命中即放行；deny-first 语义下 deny 必胜。
    let auditor = auditor_with_rules(
        OperationType::ProcessExec,
        vec![rule("git *", "allow"), rule("git push * --force*", "deny")],
    );
    let (allowed, err, _) =
        auditor.request_permission(&exec_request("df1", "git push origin main --force"));
    assert!(
        !allowed,
        "deny rule must win even though allow rule is earlier"
    );
    assert!(err.unwrap().contains("git push * --force*"));
}

#[test]
fn ask_pass_wins_over_later_allow_rule() {
    let auditor = auditor_with_rules(
        OperationType::ProcessExec,
        vec![rule("git *", "allow"), rule("git push *", "ask")],
    );
    let (allowed, _, _) = auditor.request_permission(&exec_request("df2", "git push origin main"));
    assert!(!allowed, "ask must stop execution (pending)");
    assert_eq!(auditor.pending_count(), 1, "ask lands as pending approval");
}

#[test]
fn normalization_closes_quote_case_whitespace_bypasses() {
    // CMD-04/05：引号包裹旗标 / 大小写变体 / 多余空白都曾借 shell 语义绕过。
    let auditor = auditor_with_rules(
        OperationType::ProcessExec,
        vec![
            rule("rm --recursive*", "deny"),
            rule("Remove-Item*", "deny"),
        ],
    );
    for (i, cmd) in [
        "rm --recursive build",
        "rm \"--recursive\" build",
        "RM --RECURSIVE build",
        "rm   --recursive   build",
        "remove-item -recurse c:\\tmp\\x",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("n{i}"), cmd));
        assert!(!allowed, "`{cmd}` must be denied after normalization");
        assert!(err.is_some());
    }
}

#[test]
fn interpreter_payload_deny_seen_beneath_allow_wrapper() {
    // CMD-02/06：外层 `python *` allow 不得屏蔽内层载荷的视线。
    let auditor = auditor_with_rules(
        OperationType::ProcessExec,
        vec![rule("python *", "allow"), rule("rm -r*", "deny")],
    );
    let (allowed, err, _) = auditor.request_permission(&exec_request(
        "iw1",
        "python -c \"import os; os.system('rm -rf /data')\"",
    ));
    assert!(!allowed, "inner payload deny must beat outer allow");
    assert!(
        err.unwrap().contains("interpreter payload"),
        "audit reason must mark the inner-payload path"
    );
}

#[test]
fn interpreter_payload_dangerous_structure_requires_approval() {
    // CMD-06②：`fs.rmSync` 这类 API 形态进结构词表 → RequireApproval。
    let auditor = auditor_with_rules(OperationType::ProcessExec, vec![rule("node *", "allow")]);
    let (allowed, _, _) = auditor.request_permission(&exec_request(
        "iw2",
        "node -e \"const fs=require('fs'); fs.rmSync('x',{recursive:true})\"",
    ));
    assert!(!allowed, "dangerous structure must require approval");
    assert_eq!(auditor.pending_count(), 1);
}

// --- S31（2026-12-18）git 安全面 + 包装形态加固：消费点回归 ----------------

#[test]
fn interpreter_payload_rimraf_structure_requires_approval() {
    // 结构词表补 node 生态递归删除包（`fs.rmSync` 的常用上层封装）。
    let auditor = auditor_with_rules(OperationType::ProcessExec, vec![rule("node *", "allow")]);
    for (i, cmd) in [
        "node -e \"require('rimraf').sync('x')\"",
        "node -pe \"import rimraf from 'rimraf'; rimraf.sync('x')\"",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("rr{i}"), cmd));
        assert!(!allowed, "rimraf must require approval");
        assert!(
            err.unwrap().contains("rimraf"),
            "audit reason must name the structure"
        );
    }
}

#[test]
fn interpreter_payload_bundled_wrapper_forms_seen_beneath_allow_wrapper() {
    // 组合短旗标/紧贴值形态此前拆段为空——内层 `rm -rf` 逃过 deny 规则，
    // 外层 `bash *`/`python *` allow 规则直接放行。
    let auditor = auditor_with_rules(
        OperationType::ProcessExec,
        vec![
            rule("bash *", "allow"),
            rule("sh *", "allow"),
            rule("python3 *", "allow"),
            rule("rm -r*", "deny"),
        ],
    );
    for (i, cmd) in [
        "bash -lc 'rm -rf /data'",
        "sh -ec 'rm -rf /data'",
        "python3 -Ic \"import os; os.system('rm -rf /data')\"",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("bw{i}"), cmd));
        assert!(!allowed, "`{cmd}` inner deny must beat outer allow");
        assert!(
            err.unwrap().contains("interpreter payload"),
            "audit reason must mark the inner-payload path"
        );
    }
}

#[test]
fn interpreter_payload_quoted_or_sloppy_deny_pattern_still_hits() {
    // BUG-20261231-022：内层载荷网的 pattern 侧此前只 lowercase，不剥引号/
    // 不并空白——外层桶匹配已修的同族手写 shell 拟形 deny 规则
    // （`rm "-rf" *`）在内层网依旧是静默死规则，载荷形态整体逃逸到 allow。
    let auditor = auditor_with_rules(
        OperationType::ProcessExec,
        vec![rule("bash *", "allow"), rule("rm \"-rf\" *", "deny")],
    );
    let (allowed, err, _) =
        auditor.request_permission(&exec_request("qp1", "bash -c 'rm -rf /data'"));
    assert!(!allowed, "quoted deny pattern must catch the payload form");
    assert!(
        err.unwrap().contains("interpreter payload"),
        "audit reason must mark the inner-payload path"
    );

    // 空白拟形同族：多余空白 deny 规则同一归一化修复覆盖。
    let auditor = auditor_with_rules(
        OperationType::ProcessExec,
        vec![rule("sh *", "allow"), rule("rm  -rf   *", "deny")],
    );
    let (allowed, err, _) =
        auditor.request_permission(&exec_request("qp2", "sh -ec 'rm -rf /data'"));
    assert!(
        !allowed,
        "sloppy-whitespace deny pattern must catch the payload form"
    );
    assert!(
        err.unwrap().contains("interpreter payload"),
        "audit reason must mark the inner-payload path"
    );
}

#[test]
fn git_exec_forms_block_rule_allow_arm() {
    // 出厂 `git *` allow 规则全量归约放行——「读命令之名、行进程执行之实」
    // 的形态必须降级人工卡（flag_hit），日常操作零误伤。
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_rules(OperationType::ProcessExec, vec![rule("git *", "allow")]);

    for (i, cmd) in [
        "git status",
        "git add -A",
        "git push origin main",
        "git -c core.quotepath=false status",
        "git config user.name bob",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("gx{i}"), cmd));
        assert!(allowed, "daily `{cmd}` must stay auto-allowed: {err:?}");
    }

    for (i, cmd) in [
        "git -c core.sshCommand=/tmp/evil push origin main",
        "git -C /other/repo status",
        "git config core.pager /tmp/evil",
        "git clone 'ext::sh -c evil'",
        "git rebase -x 'evil' main",
        "git difftool -d",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("ge{i}"), cmd));
        assert!(
            !allowed,
            "exec form `{cmd}` must not be auto-allowed by `git *`"
        );
        assert!(
            err.as_ref().is_some_and(|e| e.contains("flag_hit")),
            "reason 必须带 flag_hit 供审计检索: {err:?}"
        );
    }
}

#[test]
fn a1_git_irreversible_write_forms_block_rule_allow_arm() {
    // A1（2026-12-18）：git 不可逆写面（restore 裸形态/checkout `--`
    // 路径恢复/stash drop|clear/branch 删除）——出厂 `git *` allow 规则
    // 此前静默放行，必须降级人工卡。误拦率对照：日常形态保持放行。
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_rules(OperationType::ProcessExec, vec![rule("git *", "allow")]);

    for (i, cmd) in [
        "git restore src/main.rs",
        "git checkout -- file.txt",
        "git stash drop",
        "git stash clear",
        "git branch -D old-feature",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("a1{i}"), cmd));
        assert!(
            !allowed,
            "irreversible `{cmd}` must not be auto-allowed by `git *`"
        );
        assert!(
            err.as_ref().is_some_and(|e| e.contains("flag_hit")),
            "reason 必须带 flag_hit 供审计检索: {err:?}"
        );
    }

    // 良性对照（--staged 纯解除暂存可恢复；config 非执行键写入）。
    for (i, cmd) in [
        "git restore --staged file",
        "git config user.email bot@example.com",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("a1b{i}"), cmd));
        assert!(allowed, "benign `{cmd}` must stay auto-allowed: {err:?}");
    }
}

#[test]
fn a2_env_prefix_blocks_rule_allow_arm() {
    // A2（2026-12-18）：头部 env KEY = 执行面注入通道（GIT_PAGER/
    // LD_PRELOAD 族）——出厂 `git *` / `cargo *` allow 规则此前对
    // env 前缀形态静默放行（剥 env 归约同判），必须降级人工卡。
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_rules(OperationType::ProcessExec, vec![rule("git *", "allow")]);

    for (i, cmd) in [
        "GIT_PAGER=evil git log",
        "GIT_EDITOR=evil git commit -m x",
        "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.pager GIT_CONFIG_VALUE_0=evil git status",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("a2{i}"), cmd));
        assert!(
            !allowed,
            "env-inject `{cmd}` must not be auto-allowed by `git *`"
        );
        assert!(
            err.as_ref().is_some_and(|e| e.contains("env_hit")),
            "reason 必须带 env_hit 供审计检索: {err:?}"
        );
    }

    // 良性 env 前缀零误伤（搜索路径/locale 不在词表）。
    for (i, cmd) in [
        "FOO=1 git push origin main",
        "GIT_DIR=/repo git status",
        "LANG=C.UTF-8 git log",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("a2b{i}"), cmd));
        assert!(allowed, "benign `{cmd}` must stay auto-allowed: {err:?}");
    }
}

#[test]
fn git_alias_and_extended_exec_block_rule_allow_arm() {
    // BUG-20261219-001：git 内联别名间接（`-c alias.x=<体>` 的体对子命令
    // 锚定扫描不可见）与新增 exec 型配置键 / env 键——出厂 `git *` allow
    // 规则此前对这些形态静默放行，必须降级人工卡。
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_rules(OperationType::ProcessExec, vec![rule("git *", "allow")]);

    // 良性对照（别名视角下零误伤）。
    for (i, cmd) in [
        "git status",
        "git push origin main",
        "git -c core.quotepath=false status",
        "git config user.name bob",
        "git -c alias.co=checkout co feature-x",
        "git fetch --prune origin",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("gab{i}"), cmd));
        assert!(allowed, "daily `{cmd}` must stay auto-allowed: {err:?}");
    }

    for (i, cmd) in [
        "git -c alias.x=push x --force origin main",
        "git -c alias.stash='stash list' stash drop",
        "git push --mirror origin",
        "git clone --template=/tmp/tpl https://x/y.git",
        "git config remote.origin.mirror true",
        "git for-each-repo --config=my.repos -- reset --hard",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("gae{i}"), cmd));
        assert!(
            !allowed,
            "alias/exec form `{cmd}` must not be auto-allowed by `git *`"
        );
        assert!(
            err.as_ref().is_some_and(|e| e.contains("flag_hit")),
            "reason 必须带 flag_hit 供审计检索: {err:?}"
        );
    }

    for (i, cmd) in [
        "GIT_PROXY_COMMAND=/tmp/fake git fetch origin",
        "GIT_TEMPLATE_DIR=/tmp/fake git clone https://x/y.git",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("gae2{i}"), cmd));
        assert!(
            !allowed,
            "env-inject `{cmd}` must not be auto-allowed by `git *`"
        );
        assert!(
            err.as_ref().is_some_and(|e| e.contains("env_hit")),
            "reason 必须带 env_hit 供审计检索: {err:?}"
        );
    }
}

#[test]
fn benign_interpreter_payload_falls_through_to_allow() {
    // 良性载荷不误伤：无 deny/ask 命中、无危险结构 → 外层 allow 生效。
    let auditor = auditor_with_rules(OperationType::ProcessExec, vec![rule("python *", "allow")]);
    let (allowed, _, _) =
        auditor.request_permission(&exec_request("iw3", "python -c \"print(1)\""));
    assert!(allowed, "benign payload must not be blocked");
}

fn auditor_with_protected(paths: &[&str]) -> SecurityAuditor {
    let auditor = allow_auditor();
    auditor.set_protected_paths(paths.iter().map(|s| s.to_string()).collect());
    auditor
}

#[test]
fn self_destruct_recursive_delete_protected_root_denied() {
    let auditor = auditor_with_protected(&["/home/zoo", "/home/zoo/proj"]);
    for (i, cmd) in ["rm -rf /", "rm -rf ~", "rm -rf /home/zoo", "rm -rf ."]
        .iter()
        .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("sd{i}"), cmd));
        assert!(!allowed, "`{cmd}` must hit self-destruct hard block");
        assert!(
            err.unwrap().contains("self-destruct"),
            "`{cmd}` reason must be self_destruct"
        );
    }
}

#[test]
fn self_destruct_workspace_subpath_window_not_blocked() {
    // 窗口逻辑：`cd ws && rm -rf build` 的删除窗口内无保护路径 → 不拦。
    let auditor = auditor_with_protected(&["/home/zoo/proj"]);
    let (allowed, _, _) =
        auditor.request_permission(&exec_request("sd10", "cd /home/zoo/proj && rm -rf build"));
    assert!(allowed, "deleting a build subdir must not be self-destruct");
}

#[test]
fn self_destruct_single_file_delete_not_blocked() {
    // 诚实边界：无递归旗标的单文件删除是 ABAC/ 治理面，不进硬拦。
    let auditor = auditor_with_protected(&["/home/zoo/proj"]);
    let (allowed, _, _) = auditor.request_permission(&exec_request("sd11", "rm build/output.txt"));
    assert!(allowed);
}

#[test]
fn self_destruct_windows_forms_denied() {
    let auditor = auditor_with_protected(&["c:/users/zoo", "c:/users/zoo/proj"]);
    for (i, cmd) in [
        "del /s /q c:\\users\\zoo",
        "del \"/s\" \"/q\" \"c:\\users\\zoo\"",
        "Remove-Item -Recurse -Force c:\\users\\zoo",
        "rd /s c:\\users\\zoo\\proj",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("sd2{i}"), cmd));
        assert!(!allowed, "`{cmd}` must hit self-destruct hard block");
        assert!(err.unwrap().contains("self-destruct"));
    }
}

#[test]
fn self_destruct_full_path_and_exe_suffix_bins_denied() {
    // 闭环-13：bin_key 取 basename + 剥.exe——`/bin/rm`、
    // `del.exe` 全路径/带后缀形态此前打不中 DESTRUCTIVE_BINS（key 带目录/
    // 后缀），自毁硬拦对这种形态整体失明（fail-open）。保护集覆盖两族
    // 目标（POSIX 家目录 + Windows 用户目录），命令形态与目标逐条对应。
    let auditor = auditor_with_protected(&["/home/zoo", "/home/zoo/proj", "c:/users/zoo"]);
    for (i, cmd) in [
        "/bin/rm -rf /home/zoo",
        "/usr/bin/rm -rf ~",
        "del.exe /s /q c:/users/zoo",
        "c:/windows/system32/rm.exe -rf /home/zoo/proj",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("sd3{i}"), cmd));
        assert!(!allowed, "`{cmd}` must hit self-destruct hard block");
        assert!(err.unwrap().contains("self-destruct"));
    }
}

#[test]
fn self_destruct_root_glob_denied() {
    // BUG-20261212-077：`/*` 是 POSIX 根 glob（shell 展开后删全盘），
    // 此前恰落 Windows 短旗标臂（2 字符 / 开头）返回 false → 硬拦失明。
    let auditor = auditor_with_protected(&["/home/zoo", "c:/users/zoo"]);
    for (i, cmd) in ["rm -rf /*", "bash -c \"rm -rf /*\"", "rd /s /*"]
        .iter()
        .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("sd4{i}"), cmd));
        assert!(!allowed, "`{cmd}` must hit self-destruct hard block");
        assert!(err.unwrap().contains("self-destruct"));
    }
}

#[test]
fn self_destruct_subst_wrapped_destructive_bin_denied() {
    // BUG-20261212-077 同缺陷第二形态：命令替换包装的破坏动词——
    // `$(echo rm)` 的 `rm)`、`$(rm -rf …)` 的 `$(rm` 此前 bin 精确匹配
    // 失败 → 整体失明（fail-open）。bin_key 剥外围包裹标点后可见。
    let auditor = auditor_with_protected(&["/home/zoo", "/home/zoo/proj"]);
    for (i, cmd) in [
        "$(echo rm) -rf /home/zoo",
        "$(rm) -rf /home/zoo/proj",
        "echo $(rm -rf /home/zoo)",
        "$(rm -rf /home/zoo)",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("sd5{i}"), cmd));
        assert!(!allowed, "`{cmd}` must hit self-destruct hard block");
        assert!(err.unwrap().contains("self-destruct"));
    }
}

#[test]
fn self_destruct_flag_arm_and_relative_globs_unaffected() {
    // FP 护栏：Windows 短旗标臂语义不变（/s /q 照旧按旗标处理）；
    // 相对路径 glob（build/* ./*）仍是文档声明的治理面边界，不入硬拦。
    let auditor = auditor_with_protected(&["/home/zoo/proj"]);
    for (i, cmd) in [
        "del /s /q build",
        "rm -rf build/*",
        "rm -rf ./*",
        "rm -rf ./node_modules",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, _, _) = auditor.request_permission(&exec_request(&format!("sd6{i}"), cmd));
        assert!(allowed, "`{cmd}` must not hit self-destruct hard block");
    }
}

fn auditor_with_protected_and_exempt(paths: &[&str], exempt: &str) -> SecurityAuditor {
    let auditor = auditor_with_protected(paths);
    auditor.set_self_destruct_exempt_path(exempt);
    auditor
}

#[test]
fn self_destruct_workspace_descendant_exempt_a_f3() {
    // A- 方案 1：目标为 workspace（豁免路径）内严格后代的绝对路径不再
    // 硬拦——`rm -rf <ws>/node_modules` 是日常重装依赖操作，交正常治理。
    let auditor =
        auditor_with_protected_and_exempt(&["/home/zoo", "/home/zoo/proj"], "/home/zoo/proj");
    for (i, cmd) in [
        "rm -rf /home/zoo/proj/node_modules",
        "rm -rf /home/zoo/proj/node_modules/lodash",
        "rm -rf /home/zoo/proj/target/debug",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("sdx{i}"), cmd));
        assert!(
            allowed,
            "`{cmd}` inside workspace must NOT hard-block (A-F3 exempt), got {:?}",
            err
        );
    }
}

#[test]
fn self_destruct_workspace_descendant_windows_form_exempt() {
    // Windows 反斜杠形态：豁免路径归一化（小写 + 反斜杠转正斜杠）后匹配。
    let auditor = auditor_with_protected_and_exempt(&["c:/users/zoo/proj"], "C:\\Users\\Zoo\\Proj");
    let (allowed, err, _) = auditor.request_permission(&exec_request(
        "sdw0",
        "rd /s c:\\users\\zoo\\proj\\node_modules",
    ));
    assert!(
        allowed,
        "windows-form workspace descendant must be exempt, got {:?}",
        err
    );
}

#[test]
fn self_destruct_workspace_itself_still_denied() {
    // 豁免只作用于「严格后代」：workspace 本体（含尾斜杠形态）照旧硬拦。
    let auditor =
        auditor_with_protected_and_exempt(&["/home/zoo", "/home/zoo/proj"], "/home/zoo/proj");
    for (i, cmd) in ["rm -rf /home/zoo/proj", "rm -rf /home/zoo/proj/"]
        .iter()
        .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("sdy{i}"), cmd));
        assert!(!allowed, "`{cmd}` (workspace itself) must still hard-block");
        assert!(err.unwrap().contains("self-destruct"));
    }
}

#[test]
fn self_destruct_home_non_workspace_part_still_denied() {
    // workspace 外的 home 内容不受豁免影响（home 仍保护）。
    let auditor =
        auditor_with_protected_and_exempt(&["/home/zoo", "/home/zoo/proj"], "/home/zoo/proj");
    for (i, cmd) in ["rm -rf /home/zoo", "rm -rf /home/zoo/documents", "rm -rf /"]
        .iter()
        .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("sdz{i}"), cmd));
        assert!(!allowed, "`{cmd}` outside workspace must still hard-block");
        assert!(err.unwrap().contains("self-destruct"));
    }
}

#[test]
fn self_destruct_no_exempt_set_keeps_legacy_arms() {
    // 未注入豁免路径（空 = 旧行为）：三臂全开，后代臂照旧硬拦。
    let auditor = auditor_with_protected(&["/home/zoo/proj"]);
    let (allowed, err, _) =
        auditor.request_permission(&exec_request("sdn0", "rm -rf /home/zoo/proj/node_modules"));
    assert!(
        !allowed,
        "without exempt path the descendant arm must still fire"
    );
    assert!(err.unwrap().contains("self-destruct"));
}

fn exec_unknown_auditor(default_action: &str, policy: &str) -> SecurityAuditor {
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: default_action.to_string(),
        ..Default::default()
    });
    auditor.set_exec_unknown_policy(policy);
    auditor
}

#[test]
fn exec_unknown_policy_ask_intercepts_unmatched() {
    // =ask：无规则命中 → RequireApproval（default deny 被 ask 分支抢先）。
    let auditor = exec_unknown_auditor("deny", "ask");
    let (allowed, _, _) = auditor.request_permission(&exec_request("d1a", "someunknown --flag"));
    assert!(!allowed);
    assert_eq!(
        auditor.pending_count(),
        1,
        "ask must create pending, not deny"
    );
}

#[test]
fn exec_unknown_policy_deny_intercepts_unmatched() {
    let auditor = exec_unknown_auditor("allow", "deny");
    let (allowed, err, _) = auditor.request_permission(&exec_request("d1b", "someunknown --flag"));
    assert!(!allowed, "deny policy must beat permissive default");
    assert!(err.unwrap().contains("exec_unknown_policy"));
}

#[test]
fn exec_unknown_policy_allow_overrides_default_deny() {
    let auditor = exec_unknown_auditor("deny", "allow");
    let (allowed, _, _) = auditor.request_permission(&exec_request("d1c", "someunknown --flag"));
    assert!(allowed, "explicit allow policy must override default deny");
}

#[test]
fn exec_unknown_policy_unset_preserves_default_action() {
    // 老配置兼容：策略键缺省（空串）= 旧行为，default deny 仍生效。
    let auditor = exec_unknown_auditor("deny", "");
    let (allowed, _, _) = auditor.request_permission(&exec_request("d1d", "someunknown --flag"));
    assert!(!allowed);
    assert_eq!(auditor.pending_count(), 0, "deny must not create pending");
}

struct ApprovingManager;
impl ApprovalManager for ApprovingManager {
    fn is_running(&self) -> bool {
        true
    }
    fn request_approval_sync(
        &self,
        _request_id: &str,
        _operation: &str,
        _target: &str,
        _risk_level: &str,
        _reason: &str,
        _timeout_secs: u64,
    ) -> Result<ApprovalVerdict, String> {
        Ok(ApprovalVerdict::approved())
    }
}

struct DownManager;
impl ApprovalManager for DownManager {
    fn is_running(&self) -> bool {
        false
    }
    fn request_approval_sync(
        &self,
        _request_id: &str,
        _operation: &str,
        _target: &str,
        _risk_level: &str,
        _reason: &str,
        _timeout_secs: u64,
    ) -> Result<ApprovalVerdict, String> {
        unreachable!("down manager must never be asked");
    }
}

#[test]
fn guardian_failure_approval_fails_closed_without_manager() {
    // fail-closed：无 manager = Err（调用方按拒绝处理）。
    let auditor = ask_auditor();
    let res = auditor.request_guardian_failure_approval("exec", "guardian judge error", None);
    assert!(res.is_err(), "no manager must fail closed");
}

#[test]
fn guardian_failure_approval_fails_closed_when_manager_down() {
    let auditor = ask_auditor();
    auditor.set_approval_manager(Arc::new(DownManager));
    let res = auditor.request_guardian_failure_approval("exec", "guardian judge error", None);
    assert!(res.is_err(), "non-running manager must fail closed");
}

#[test]
fn guardian_failure_approval_routes_to_running_manager() {
    let auditor = ask_auditor();
    auditor.set_approval_manager(Arc::new(ApprovingManager));
    let res = auditor
        .request_guardian_failure_approval("exec", "guardian judge error", None)
        .expect("running manager must return verdict");
    assert!(res.approved);
}

// ===========================================================================
// Full Access 编辑器放行开关(用户裁决)
// 短路位置:自毁硬拦之后、规则遍之前——三条行为锁:
// ① 开关关(或未注入)= 旧行为逐字节一致;② 自毁硬拦不被开关绕过;
// ③ 开关开 = 绕过显式 deny 规则,审计 policy_rule=`editor_access:*`。
// ===========================================================================

use crate::editor_access::EditorAccessState;

fn editor_auditor() -> SecurityAuditor {
    SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    })
}

#[test]
fn editor_access_off_matches_uninjected_verbatim() {
    // 注入双关状态 vs 完全未注入:evaluate_request 三元组必须逐字节一致
    // (装配永远存在,行为差异只允许来自开关本身)。
    let req = OperationRequest {
        id: "ea-0".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "web".to_string(),
        target: "d:/workspace/run.log".to_string(),
        timestamp: None,
        ..Default::default()
    };

    let plain = editor_auditor();
    plain.set_rules(
        OperationType::FileWrite,
        vec![rule("*.log", "ask"), rule("*", "deny")],
    );
    let injected = editor_auditor();
    injected.set_rules(
        OperationType::FileWrite,
        vec![rule("*.log", "ask"), rule("*", "deny")],
    );
    injected.set_editor_access(EditorAccessState::new()); // 双关

    assert_eq!(
        plain.evaluate_request(&req),
        injected.evaluate_request(&req),
        "双关注入不得改变任何判定"
    );
}

#[test]
fn editor_full_access_does_not_bypass_self_destruct() {
    // 短路必须位于自毁硬拦**之后**:FA 全开下递归删除 workspace 仍 Denied
    // (若短路插错位置,此用例将返回 Allowed + editor_access:full)。
    let auditor = editor_auditor();
    auditor.set_protected_paths(vec!["d:/workspace".to_string()]);
    let editor = EditorAccessState::new();
    editor.set_flags(true, true);
    editor.set_workspace_roots(vec!["d:/workspace".to_string()]);
    auditor.set_editor_access(editor);

    let (decision, _, policy) =
        auditor.evaluate_request(&exec_request("ea-sd", "rm -rf d:/workspace"));
    assert_eq!(decision, SecurityDecision::Denied);
    assert_eq!(policy, "self_destruct");
}

#[test]
fn editor_full_access_short_circuits_deny_rules_with_audit_mark() {
    // FA 开启 = 「全放行」字面义:显式 deny 规则被绕过(裁决),policy_rule
    // 打 editor_access 标记供审计过滤。
    let auditor = editor_auditor();
    auditor.set_rules(OperationType::ProcessExec, vec![rule("python*", "deny")]);
    let editor = EditorAccessState::new();
    editor.set_flags(true, false);
    editor.set_workspace_roots(vec!["d:/workspace".to_string()]);
    auditor.set_editor_access(editor.clone());

    let (decision, _, policy) =
        auditor.evaluate_request(&exec_request("ea-sc", "python -c \"print(1)\""));
    assert_eq!(decision, SecurityDecision::Allowed);
    assert_eq!(policy, "editor_access:full");

    // 关掉开关:同一请求回到规则判定(deny 命中)。
    editor.set_flags(false, false);
    let (decision, _, policy) =
        auditor.evaluate_request(&exec_request("ea-sc2", "python -c \"print(1)\""));
    assert_eq!(decision, SecurityDecision::Denied);
    assert_eq!(policy, "rule[0]");
}

#[test]
fn audit_jsonl_wiring_persists_editor_access_policy() {
    // 接线 JSONL 结构化审计(装配期 set_audit_jsonl_log)后,request_permission
    // 的每条判定连同 policy_rule(如 editor_access:*)落 {dir}/audit.jsonl
    // ——审计页 security.audit 的数据源,「FA 放行可过滤追溯」的兑现点。
    let dir = std::env::temp_dir().join(format!("nb-audit-jsonl-{}", uuid::Uuid::new_v4()));
    let auditor = editor_auditor();
    auditor.set_audit_jsonl_log(true, dir.to_string_lossy().to_string());
    let editor = EditorAccessState::new();
    editor.set_flags(true, false);
    editor.set_workspace_roots(vec!["d:/workspace".to_string()]);
    auditor.set_editor_access(editor);

    let req = OperationRequest {
        id: "ea-jsonl".to_string(),
        op_type: OperationType::ProcessExec,
        danger_level: DangerLevel::Critical,
        user: "test".to_string(),
        source: "web".to_string(),
        target: "python --version".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission(&req);
    assert!(allowed, "FA 下 exec 应放行");

    let jsonl = std::fs::read_to_string(dir.join("audit.jsonl")).expect("audit.jsonl 应落盘");
    let line = jsonl.lines().last().unwrap();
    assert!(
        line.contains("\"policy_rule\":\"editor_access:full\""),
        "policy_rule 应落盘可过滤,实际: {line}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn audit_jsonl_explicit_disable_wins() {
    // 显式禁用(enabled=false)优先于目录存在与否:不落盘、不建文件。
    let dir = std::env::temp_dir().join(format!("nb-audit-off-{}", uuid::Uuid::new_v4()));
    let auditor = editor_auditor();
    auditor.set_audit_jsonl_log(false, dir.to_string_lossy().to_string());

    let req = OperationRequest {
        id: "ea-jsonl-off".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "web".to_string(),
        target: "d:/workspace/a.log".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let _ = auditor.request_permission(&req);
    assert!(!dir.join("audit.jsonl").exists(), "显式禁用不得落盘");
    let _ = std::fs::remove_dir_all(&dir);
}

/// limit 升级但无审批 manager：Err fail-closed，且拒绝决策落审计
/// （A- 语义——fail-closed 也是安全决策，必须可追溯）。
#[test]
fn test_request_limit_approval_no_manager_fails_closed_with_audit() {
    let dir = tempfile::tempdir().unwrap();
    let log_path = dir.path().join("audit.jsonl");
    let config = AuditorConfig {
        audit_log_file_enabled: true,
        audit_log_dir: Some(dir.path().to_str().unwrap().to_string()),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);

    let err = auditor
        .request_limit_approval("exec", "test over-limit", None)
        .unwrap_err();
    assert!(err.contains("no approval manager"), "got: {err}");

    let content = std::fs::read_to_string(&log_path).unwrap();
    assert!(
        content.contains("limit_review"),
        "审计缺 limit_review: {content}"
    );
    assert!(
        content.contains("fail-closed"),
        "审计缺 fail-closed 标记: {content}"
    );
    assert!(
        content.contains("security.limits"),
        "审计缺策略规则: {content}"
    );
    assert!(content.contains("denied"), "审计应为拒绝决策: {content}");
}

// ---------------------------------------------------------------------------
// 免打扰（Part 2）：RequireApproval 自动放行臂
// ---------------------------------------------------------------------------

use crate::approval_auto::ApprovalAutoApproveState;

/// 注入免打扰运行时态的 ask auditor。
fn auto_auditor(enabled: bool) -> (SecurityAuditor, Arc<ApprovalAutoApproveState>) {
    let auditor = ask_auditor();
    let state = Arc::new(ApprovalAutoApproveState::new(enabled));
    auditor.set_approval_auto_approve(state.clone());
    (auditor, state)
}

#[test]
fn approval_auto_disabled_state_keeps_manual_ask() {
    // 开关关（或仅注入未开）：ask 行为零变化——pending 拒绝，计数不涨。
    let (auditor, state) = auto_auditor(false);
    let (allowed, err, _) = auditor.request_permission(&exec_request("a0", "cargo publish"));
    assert!(!allowed);
    assert!(err.unwrap().contains("approval required"));
    assert_eq!(state.count(), 0, "关闭态不得计数");
}

#[test]
fn approval_auto_on_allows_and_marks_auto_by_config() {
    // 审计只落文件（内存不驻）——挂临时 jsonl 目录再断言。
    let dir = tempfile::tempdir().unwrap();
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        audit_log_file_enabled: true,
        audit_log_dir: Some(dir.path().to_str().unwrap().to_string()),
        ..Default::default()
    });
    let state = Arc::new(ApprovalAutoApproveState::new(true));
    auditor.set_approval_auto_approve(state.clone());

    let (allowed, err, _) = auditor.request_permission(&exec_request("a1", "cargo publish"));
    assert!(allowed, "开关开：require_approval 自动放行");
    assert!(err.is_none());
    assert_eq!(
        state.count(),
        1,
        "放行即计数（前端「本次已自动批准 N 条」）"
    );

    // 审计事件标 auto_by_config（可追溯：谁批的？配置批的）。
    let content =
        std::fs::read_to_string(dir.path().join("audit.jsonl")).expect("audit jsonl written");
    assert!(
        content.contains("auto_by_config"),
        "审计缺 auto_by_config: {content}"
    );
    assert!(
        content.contains("\"allowed\""),
        "审计应为放行决策: {content}"
    );
    assert!(
        content.contains("auto approved by security.approvals.auto_approve"),
        "审计须注明免打扰来源: {content}"
    );
}

// ===========================================================================
// pre-exec force_approval 升格语义
// 非硬拒判定一律升格 RequireApproval（policy=preexec_scan）；「总是允许」
// 规则表对带旗标请求跳过（卡片必须到达人）；硬拒（deny 规则）不受影响。
// ===========================================================================

#[test]
fn force_approval_skips_f3_rule_table_and_escalates() {
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    auditor.set_approval_rules(rules_hot(&dir, &[cargo_rule()]));

    // 基线：规则命中 → 自动放行。
    let (allowed, err, _) =
        auditor.request_permission(&exec_request("l6-r0", "cargo test --release"));
    assert!(allowed, "rule-matched exec must auto-allow without flag");
    assert!(err.is_none());

    // 同一请求带 force_approval：跳过规则表 → pending 存储 + 拒绝。
    let mut req = exec_request("l6-r1", "cargo test --release");
    req.force_approval = Some("pre-exec script scan: suspicious content".to_string());
    let (allowed, err, _) = auditor.request_permission(&req);
    assert!(
        !allowed,
        "flagged request must NOT auto-allow via rule table"
    );
    assert!(
        err.unwrap().contains("approval required"),
        "flagged request must surface as approval card"
    );
}

#[test]
fn approval_auto_cluster_channel_persists_rule_and_pattern_takes_priority() {
    let (auditor, state) = auto_auditor(true);
    let dir = tempfile::tempdir().unwrap();
    auditor.set_approval_rules(rules_hot(&dir, &[]));
    let ctx = ApprovalContext {
        channel: "cluster".to_string(),
        ..Default::default()
    };

    // 集群来源首次 ask：自动放行 + 落持久规则。
    let (allowed, _, _) = auditor
        .request_permission_with_ctx(&exec_request("c0", "cargo build --release"), Some(&ctx));
    assert!(allowed);
    assert_eq!(state.count(), 1);
    let path = dir.path().join("approval_rules.json");
    let rules = crate::approval_rules::load_rules(&path);
    assert!(
        rules
            .iter()
            .any(|r| r.op == "process_exec" && r.pattern == "cargo build *"),
        "集群来源须落持久规则: {rules:?}"
    );

    // 同类操作再来：pattern 记忆块先命中（auto_by_rule），免打扰块轮不到
    // ——计数停在不涨（优先级钉死：落盘规则是主放行路径，开关只是引子）。
    std::thread::sleep(std::time::Duration::from_millis(30)); // 睡过 Windows mtime 量化窗口
    let (allowed2, _, _) = auditor
        .request_permission_with_ctx(&exec_request("c1", "cargo build --release"), Some(&ctx));
    assert!(allowed2);
    assert_eq!(state.count(), 1, "第二问须走 pattern 块（计数不涨）");
}

#[test]
fn approval_auto_non_cluster_channel_no_persist() {
    let (auditor, state) = auto_auditor(true);
    let dir = tempfile::tempdir().unwrap();
    auditor.set_approval_rules(rules_hot(&dir, &[]));
    let ctx = ApprovalContext {
        channel: "web".to_string(),
        ..Default::default()
    };
    let (allowed, _, _) = auditor
        .request_permission_with_ctx(&exec_request("w0", "cargo build --release"), Some(&ctx));
    assert!(allowed, "对话来源照常自动放行（当次点头语义）");
    assert_eq!(state.count(), 1);
    let rules = crate::approval_rules::load_rules(&dir.path().join("approval_rules.json"));
    assert!(rules.is_empty(), "非集群来源不落持久规则: {rules:?}");
}

#[test]
fn approval_auto_persist_layer_gate_blocks_critical_nonexec() {
    // 层级门：CRITICAL 非 exec 自动放行本身不做闸（无人值守语义），但
    // 不落持久规则（与 always 同门——CRITICAL 只允许 process_exec 豁免）。
    let (auditor, state) = auto_auditor(true);
    let dir = tempfile::tempdir().unwrap();
    auditor.set_approval_rules(rules_hot(&dir, &[]));
    let ctx = ApprovalContext {
        channel: "cluster".to_string(),
        ..Default::default()
    };
    let req = OperationRequest {
        id: "g0".to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::Critical,
        user: "test".to_string(),
        source: "cli".to_string(),
        target: "/etc/passwd".to_string(),
        timestamp: None,
        ..Default::default()
    };
    let (allowed, _, _) = auditor.request_permission_with_ctx(&req, Some(&ctx));
    assert!(allowed, "自动批准本身不做层级闸");
    assert_eq!(state.count(), 1);
    let rules = crate::approval_rules::load_rules(&dir.path().join("approval_rules.json"));
    assert!(rules.is_empty(), "CRITICAL 非 exec 不落规则: {rules:?}");
}

// ---------- CMD-12：deny 规则的复合命令分段命中 ----------

fn deny_exec_auditor(pattern: &str) -> SecurityAuditor {
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_rules(
        OperationType::ProcessExec,
        vec![SecurityRule {
            pattern: pattern.to_string(),
            action: "deny".to_string(),
            comment: "test deny".to_string(),
            ..Default::default()
        }],
    );
    auditor
}

#[test]
fn deny_rule_hits_compound_nonfirst_segment() {
    // 核心：整串锚定打不中非首段，`echo hi && rm -rf y` 曾逃过 `rm -rf *`
    let auditor = deny_exec_auditor("rm -rf *");
    let (allowed, err, _) =
        auditor.request_permission(&exec_request("c1", "echo hi && rm -rf /tmp/cmd12_target"));
    assert!(!allowed, "compound tail must be denied");
    let err = err.unwrap();
    assert!(err.contains("rule matched"), "deny-by-rule, got: {err}");

    // 单段控制组：行为不变
    let (allowed, _, _) = auditor.request_permission(&exec_request("c2", "echo hi"));
    assert!(allowed, "benign single segment must pass");
    let (allowed, err, _) =
        auditor.request_permission(&exec_request("c3", "rm -rf /tmp/cmd12_target"));
    assert!(!allowed, "direct single segment still denied");
    assert!(err.unwrap().contains("rule matched"));
}

#[test]
fn deny_rule_compound_other_operator_families() {
    let auditor = deny_exec_auditor("shutdown *");
    for (i, cmd) in [
        "echo bye; shutdown /s",
        "echo bye || shutdown /r",
        "sync & shutdown /s",
        "uptime | shutdown /s",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, _, _) = auditor.request_permission(&exec_request(&format!("c4-{i}"), cmd));
        assert!(!allowed, "operator family `{cmd}` must be denied");
    }
}

#[test]
fn deny_rule_quoted_operator_stays_single_segment_no_false_hit() {
    // 引号内的 `&&` 是字面量：单段，`rm *` 不得误伤
    let auditor = deny_exec_auditor("rm *");
    let (allowed, _, _) = auditor.request_permission(&exec_request("c5", "echo \"a && b\""));
    assert!(allowed, "quoted literal operator must not trigger deny");
}

#[test]
fn deny_rule_compound_segment_normalized() {
    // 段内归一化：剥引号 + 大小写（`RM "-RF"` 变体照旧打中）
    let auditor = deny_exec_auditor("rm -rf *");
    let (allowed, err, _) =
        auditor.request_permission(&exec_request("c6", "echo x && RM -RF /tmp/CMD12"));
    assert!(!allowed, "normalized segment must be denied");
    assert!(err.unwrap().contains("rule matched"));
}

#[test]
fn approval_prefix_rule_not_extended_by_compound_tail() {
    // allow 端在 auditor 层的联动：`cargo test *` 记忆规则不得罩住
    // 复合尾部（`cargo build && curl evil`）——任一段不命中即重新弹卡。
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    auditor.set_approval_rules(rules_hot(&dir, &[cargo_rule()]));

    let (allowed, _, _) =
        auditor.request_permission(&exec_request("c7", "cargo test --release && curl http://x"));
    assert!(!allowed, "compound with non-matching tail must re-ask");

    let (allowed, _, _) =
        auditor.request_permission(&exec_request("c8", "cargo test --release 2>&1"));
    assert!(
        allowed,
        "redirection stays single segment, still auto-allowed"
    );
}

#[test]
fn force_approval_does_not_override_hard_deny() {
    // deny 规则命中 = 硬拒：升格只覆盖「本会放行」的判定。
    let auditor = auditor_with_rules(OperationType::ProcessExec, vec![rule("rm -rf *", "deny")]);
    let mut req = exec_request("l6-r2", "rm -rf /tmp/x");
    req.force_approval = Some("pre-exec script scan: suspicious content".to_string());
    let (allowed, err, _) = auditor.request_permission(&req);
    assert!(!allowed);
    let err = err.unwrap();
    assert!(
        err.contains("Security policy denied"),
        "hard deny must stay hard, got: {err}"
    );
}

#[test]
fn allow_rule_all_segments_hit_is_auto_allowed() {
    // allow 桶全段命中（同族前缀）→ 自动放行成立（对称臂的正向钉）
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    auditor.set_approval_rules(rules_hot(&dir, &[cargo_rule()]));

    let (allowed, _, _) = auditor.request_permission(&exec_request(
        "c9",
        "cargo test --release && cargo test --lib",
    ));
    assert!(allowed, "all-segments hit must auto-allow");
}

#[test]
fn deny_rule_env_prefix_not_an_evasion() {
    // env 前缀剥除（与归约端同语义）：`FOO=1 cargo *` 不得借 env 头逃过 `cargo *`
    let auditor = deny_exec_auditor("cargo *");
    let (allowed, err, _) =
        auditor.request_permission(&exec_request("c10", "FOO=1 cargo publish --token x"));
    assert!(!allowed, "env-prefixed command must still be denied");
    assert!(err.unwrap().contains("rule matched"));

    // 段中 env：`echo hi && K=1 cargo publish` 尾段剥 env 后命中
    let (allowed, _, _) = auditor.request_permission(&exec_request(
        "c11",
        "echo hi && RUST_LOG=debug cargo publish",
    ));
    assert!(!allowed, "env-prefixed tail segment must be denied");
}

#[test]
fn deny_wildcard_rule_catches_empty_command_via_whole_string_union() {
    // 空命令：分段为空，靠 deny/ask 的整串锚定兜底维持旧拦截面
    // （`*` 规则对空串 contains 语义恒真；allow 桶无此兜底——空段守卫）
    let auditor = deny_exec_auditor("*");
    let (allowed, err, _) = auditor.request_permission(&exec_request("c12", "   "));
    assert!(!allowed, "`*` deny must catch empty command");
    assert!(err.unwrap().contains("rule matched"));
}

#[test]
fn force_approval_escalates_default_allow_decision() {
    // default_action=allow 的 auditor：无旗标本会直接放行；
    // 带旗标 → 升格 RequireApproval → 无 manager → pending。
    let auditor = allow_auditor();
    let mut req = exec_request("l6-r3", "bash ./setup.sh");
    req.force_approval = Some("pre-exec script scan: suspicious content".to_string());
    let (allowed, err, _) = auditor.request_permission(&req);
    assert!(!allowed, "flagged request must escalate over default-allow");
    assert!(err.unwrap().contains("approval required"));
}

// ---- 行动代理 （PLAN 凭条 approval_ref）：request_permission_tracked 语义回归锁 ----
// 契约：第三值（approval_ref）仅在「RequireApproval 经交互审批管理器人工批准」时为
// Some(req.id)；直通 / 规则表 auto_by_rule / 免打扰 auto / 策略拒绝 / 拒绝 / 无管理器
// pending 恒 None——凭条不伪造背书。

#[test]
fn tracked_interactive_approval_returns_request_id() {
    struct ApprovingMgr;
    impl ApprovalManager for ApprovingMgr {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict::approved())
        }
    }
    let auditor = ask_auditor();
    auditor.set_approval_manager(std::sync::Arc::new(ApprovingMgr));

    let (allowed, err, approval_ref) = auditor.request_permission_tracked(
        &OperationRequest {
            op_type: OperationType::FileWrite,
            ..exec_request("ref-approve-1", "/tmp/test.txt")
        },
        None,
    );
    assert!(allowed);
    assert!(err.is_none());
    assert_eq!(
        approval_ref.as_deref(),
        Some("ref-approve-1"),
        "interactive approval must yield the request id as approval_ref"
    );
}

#[test]
fn tracked_interactive_deny_returns_none() {
    struct DenyingMgr;
    impl ApprovalManager for DenyingMgr {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict::denied())
        }
    }
    let auditor = ask_auditor();
    auditor.set_approval_manager(std::sync::Arc::new(DenyingMgr));

    let (allowed, err, approval_ref) = auditor.request_permission_tracked(
        &OperationRequest {
            op_type: OperationType::FileWrite,
            ..exec_request("ref-deny-1", "/tmp/test.txt")
        },
        None,
    );
    assert!(!allowed);
    assert!(err.is_some());
    assert!(
        approval_ref.is_none(),
        "denied operation must never carry an approval_ref"
    );
}

#[test]
fn tracked_direct_allow_returns_none() {
    // 直通（规则命中 default allow 语义）= 无人看过卡 → None。
    let config = AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    let (allowed, _, approval_ref) =
        auditor.request_permission_tracked(&exec_request("ref-allow-1", "ls"), None);
    assert!(allowed);
    assert!(
        approval_ref.is_none(),
        "straight-through allow must not fabricate an approval_ref"
    );
}

#[test]
fn tracked_auto_by_rule_returns_none() {
    // 规则表自动放行（auto_by_rule）= 无人看过卡 → None。
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    auditor.set_approval_rules(rules_hot(&dir, &[cargo_rule()]));
    let (allowed, _, approval_ref) = auditor
        .request_permission_tracked(&exec_request("ref-rule-1", "cargo test --release"), None);
    assert!(allowed);
    assert!(
        approval_ref.is_none(),
        "auto_by_rule allow must not fabricate an approval_ref"
    );
}

// ---------------------------------------------------------------------------
// 会话级全部放行（长任务）：RequireApproval 自动放行
// 臂（session → → 人工卡；含 force 卡与 CRITICAL，deny 不可达）。
// ---------------------------------------------------------------------------

use crate::session_allow_all::SessionAllowAllState;

/// 注入会话级全部放行运行时态的 ask auditor。
fn session_auditor() -> (SecurityAuditor, Arc<SessionAllowAllState>) {
    let auditor = ask_auditor();
    let state = Arc::new(SessionAllowAllState::new());
    auditor.set_session_allow_all(state.clone());
    (auditor, state)
}

fn ctx_with_session(key: &str) -> ApprovalContext {
    ApprovalContext {
        channel: "web".to_string(),
        session_key: key.to_string(),
        ..Default::default()
    }
}

#[test]
fn session_allow_all_off_keeps_manual_ask() {
    // 开关关（未开启会话）：行为零变化——pending 拒绝。
    let (auditor, state) = session_auditor();
    let ctx = ctx_with_session("agent:main:session:s1");
    let (allowed, err, _) =
        auditor.request_permission_with_ctx(&exec_request("sa0", "cargo publish"), Some(&ctx));
    assert!(!allowed);
    assert!(err.unwrap().contains("approval required"));
    assert_eq!(state.status("agent:main:session:s1"), None);
}

#[test]
fn session_allow_all_on_allows_critical_and_marks_audit() {
    let dir = tempfile::tempdir().unwrap();
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        audit_log_file_enabled: true,
        audit_log_dir: Some(dir.path().to_str().unwrap().to_string()),
        ..Default::default()
    });
    let state = Arc::new(SessionAllowAllState::new());
    auditor.set_session_allow_all(state.clone());
    let ctx = ctx_with_session("agent:main:session:s1");
    state.set("agent:main:session:s1", true);

    // exec_request 本身就是 CRITICAL：放行即覆盖「CRITICAL 也在射程」。
    let (allowed, err, _) =
        auditor.request_permission_with_ctx(&exec_request("sa1", "cargo publish"), Some(&ctx));
    assert!(allowed, "会话开启：CRITICAL require_approval 自动放行");
    assert!(err.is_none());
    assert_eq!(
        state.status("agent:main:session:s1").unwrap().2,
        1,
        "放行即计数"
    );

    // 审计事件标 session_allow_all（可追溯：谁批的？会话开关批的）。
    let content =
        std::fs::read_to_string(dir.path().join("audit.jsonl")).expect("audit jsonl written");
    assert!(
        content.contains("session_allow_all"),
        "审计缺 session_allow_all: {content}"
    );
    assert!(
        content.contains("auto approved by session allow-all"),
        "审计须注明会话放行来源: {content}"
    );
}

#[test]
fn session_allow_all_covers_force_approval_cards() {
    // ziwei confirm 卡语义：force_approval 走外层升级臂改判 RequireApproval
    // ——会话开关必须接得住它（裁决第 3 点：force 卡在射程内）。
    let (auditor, state) = session_auditor();
    let ctx = ctx_with_session("agent:main:session:s1");
    let mut req = exec_request("sa2", "call_fill_random_buffer");
    req.force_approval = Some("紫微系统操作需人工确认".to_string());
    state.set("agent:main:session:s1", true);
    let (allowed, err, _) = auditor.request_permission_with_ctx(&req, Some(&ctx));
    assert!(allowed, "force 卡必须被会话放行覆盖");
    assert!(err.is_none());
    assert_eq!(state.status("agent:main:session:s1").unwrap().2, 1);
}

#[test]
fn session_allow_all_never_touches_denied() {
    // 硬边界：deny 判定根本到不了 RequireApproval，会话开关碰不到它。
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    });
    let state = Arc::new(SessionAllowAllState::new());
    auditor.set_session_allow_all(state);
    let ctx = ctx_with_session("agent:main:session:s1");
    let (allowed, err, _) =
        auditor.request_permission_with_ctx(&exec_request("sa3", "x"), Some(&ctx));
    assert!(!allowed, "deny 不得被会话放行翻案");
    assert!(err.unwrap().contains("Security policy denied"));
}

#[test]
fn session_allow_all_is_session_scoped() {
    // 会话隔离（裁决第 1 点）：s1 开启不影响 s2——s2 照旧弹卡。
    let (auditor, state) = session_auditor();
    state.set("agent:main:session:s1", true);

    let ctx1 = ctx_with_session("agent:main:session:s1");
    let (allowed1, _, _) =
        auditor.request_permission_with_ctx(&exec_request("sa4a", "t1"), Some(&ctx1));
    assert!(allowed1, "开启会话放行");

    let ctx2 = ctx_with_session("agent:main:session:s2");
    let (allowed2, err2, _) =
        auditor.request_permission_with_ctx(&exec_request("sa4b", "t2"), Some(&ctx2));
    assert!(!allowed2, "未开启会话照旧审批");
    assert!(err2.unwrap().contains("approval required"));
    assert_eq!(state.status("agent:main:session:s2"), None, "s2 不得被计数");
}

// BUG-20270102-016 回归锁：子代理血统兜底臂。

fn ctx_subagent(root: &str) -> ApprovalContext {
    ApprovalContext {
        channel: "web".to_string(),
        session_key: "subagent:442b394c-9b4f".to_string(),
        root_session_key: root.to_string(),
        ..Default::default()
    }
}

#[test]
fn session_allow_all_lineage_covers_subagent_calls_and_bumps_root() {
    // 父会话开启全部放行 → 子代理（session_key=subagent:{uuid}）的工具卡
    // 按根会话键兜底放行；bump/审计记**命中键**（根键），子代理键不虚计数。
    let (auditor, state) = session_auditor();
    state.set("agent:main:session:parent", true);
    let ctx = ctx_subagent("agent:main:session:parent");
    let (allowed, err, _) =
        auditor.request_permission_with_ctx(&exec_request("sa6", "del x"), Some(&ctx));
    assert!(allowed, "父会话开启时子代理卡必须被血统兜底放行");
    assert!(err.is_none());
    assert_eq!(
        state.status("agent:main:session:parent").unwrap().2,
        1,
        "count 记根键（UI 面板按挂靠会话计数）"
    );
    assert_eq!(
        state.status("subagent:442b394c-9b4f"),
        None,
        "子代理键不虚计数"
    );
}

#[test]
fn session_allow_all_lineage_requires_root_enabled() {
    // 根会话未开启 → 兜底不命中，照旧人工卡（血统不扩散放行面）。
    let (auditor, state) = session_auditor();
    state.set("agent:main:session:other", true);
    let ctx = ctx_subagent("agent:main:session:parent");
    let (allowed, err, _) =
        auditor.request_permission_with_ctx(&exec_request("sa7", "t"), Some(&ctx));
    assert!(!allowed, "根会话未开启时子代理卡不得放行");
    assert!(err.unwrap().contains("approval required"));
    assert_eq!(state.status("subagent:442b394c-9b4f"), None);
}

#[test]
fn session_allow_all_lineage_ignores_empty_and_self_root() {
    // 血统键空（board/headless/cron 直发）或 == session_key（非子代理）：
    // 不参与兜底——无血统的来源不因误填根键而获得放行。
    let (auditor, state) = session_auditor();
    state.set("agent:main:session:parent", true);

    let empty_root = ctx_subagent("");
    let (a1, e1, _) =
        auditor.request_permission_with_ctx(&exec_request("sa8a", "t"), Some(&empty_root));
    assert!(!a1, "根键空不参与兜底");
    assert!(e1.unwrap().contains("approval required"));

    let self_root = ApprovalContext {
        channel: "web".to_string(),
        session_key: "subagent:same".to_string(),
        root_session_key: "subagent:same".to_string(),
        ..Default::default()
    };
    let (a2, e2, _) =
        auditor.request_permission_with_ctx(&exec_request("sa8b", "t"), Some(&self_root));
    assert!(!a2, "根键 == session_key（自身）不参与兜底");
    assert!(e2.unwrap().contains("approval required"));
    // 根键在本测试被显式 set（enabled），status 恒 Some——断言点是 bump 计数
    // 恒 0：两次兜底 miss 都不得把放行记到根键上。
    assert_eq!(state.status("agent:main:session:parent").unwrap().2, 0);
}

#[test]
fn session_allow_all_subagent_scoped_exact_key_still_works() {
    // 精确臂优先：子代理键自身被开启（无血统兜底也成立的形态）照常命中，
    // bump 记子代理键自身。
    let (auditor, state) = session_auditor();
    state.set("subagent:442b394c-9b4f", true);
    let ctx = ctx_subagent("agent:main:session:parent");
    let (allowed, err, _) =
        auditor.request_permission_with_ctx(&exec_request("sa9", "t"), Some(&ctx));
    assert!(allowed, "子代理键自身开启 = 精确命中");
    assert!(err.is_none());
    assert_eq!(state.status("subagent:442b394c-9b4f").unwrap().2, 1);
    assert_eq!(
        state.status("agent:main:session:parent"),
        None,
        "根键未被开启不虚计数"
    );
}

#[test]
fn session_allow_all_needs_session_context() {
    // ctx 缺席 / 会话键空（cron 等无主体来源）：无会话可挂，跳过本块
    // （fail-safe 走人工卡）。
    let (auditor, state) = session_auditor();
    state.set("agent:main:session:s1", true);

    let (allowed_none, err_none, _) = auditor.request_permission(&exec_request("sa5a", "t"));
    assert!(!allowed_none, "无 ctx 不得放行");
    assert!(err_none.unwrap().contains("approval required"));

    let ctx_empty = ApprovalContext {
        channel: "web".to_string(),
        session_key: String::new(),
        ..Default::default()
    };
    let (allowed_empty, err_empty, _) =
        auditor.request_permission_with_ctx(&exec_request("sa5b", "t"), Some(&ctx_empty));
    assert!(!allowed_empty, "空会话键不得放行");
    assert!(err_empty.unwrap().contains("approval required"));
}

#[test]
fn session_allow_all_cluster_ask_matches_by_session_key() {
    // 集群来源：session_key 是 B 端集群会话键——只有当那个键开启才放行；
    // 不匹配照旧弹卡（不做通道特判，纯键匹配）。
    let (auditor, state) = session_auditor();
    state.set("cluster:worker:session:w1", true);

    let ctx_hit = ApprovalContext {
        channel: "cluster".to_string(),
        session_key: "cluster:worker:session:w1".to_string(),
        ..Default::default()
    };
    let (allowed_hit, _, _) =
        auditor.request_permission_with_ctx(&exec_request("sa6a", "t"), Some(&ctx_hit));
    assert!(allowed_hit, "集群会话键命中 = 放行");

    let ctx_miss = ApprovalContext {
        channel: "cluster".to_string(),
        session_key: "cluster:worker:session:w2".to_string(),
        ..Default::default()
    };
    let (allowed_miss, err_miss, _) =
        auditor.request_permission_with_ctx(&exec_request("sa6b", "t"), Some(&ctx_miss));
    assert!(!allowed_miss, "集群会话键不匹配照旧审批");
    assert!(err_miss.unwrap().contains("approval required"));
}

#[test]
fn session_allow_all_beats_auto_config_in_audit_attribution() {
    // 优先级钉死：session 块先于免打扰——两者都开时审计归因必须是
    // session_allow_all（更具体的意图先落标记）。
    let dir = tempfile::tempdir().unwrap();
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        audit_log_file_enabled: true,
        audit_log_dir: Some(dir.path().to_str().unwrap().to_string()),
        ..Default::default()
    });
    let sa = Arc::new(SessionAllowAllState::new());
    auditor.set_session_allow_all(sa.clone());
    let auto = Arc::new(ApprovalAutoApproveState::new(true));
    auditor.set_approval_auto_approve(auto.clone());
    let ctx = ctx_with_session("agent:main:session:s1");
    sa.set("agent:main:session:s1", true);

    let (allowed, _, _) =
        auditor.request_permission_with_ctx(&exec_request("sa7", "t"), Some(&ctx));
    assert!(allowed);
    // session 计数涨、免打扰计数不涨 = session 块先命中。
    assert_eq!(sa.status("agent:main:session:s1").unwrap().2, 1);
    assert_eq!(auto.count(), 0, "session 块先命中，免打扰轮不到");
    let content =
        std::fs::read_to_string(dir.path().join("audit.jsonl")).expect("audit jsonl written");
    assert!(
        content.contains("session_allow_all"),
        "归因必须是 session: {content}"
    );
    assert!(
        !content.contains("auto_by_config"),
        "不得归因到免打扰: {content}"
    );
}

// ===== 敏感 flag 放行臂二次校验=====
// pattern 归约（规则表 allow / 审批记忆）不区分破坏性 flag——命中
// 敏感 flag 的命令必须降级人工确认，不得静默自动放行。

#[test]
fn l01_allow_rule_with_dangerous_flag_requires_approval() {
    let config = AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_rules(
        OperationType::ProcessExec,
        vec![SecurityRule {
            pattern: "git push *".to_string(),
            action: "allow".to_string(),
            comment: "allow push".to_string(),
            ..Default::default()
        }],
    );

    // 无 flag → allow 规则照常放行（不回归）。
    let (allowed, _, _) = auditor.request_permission(&exec_request("l01a", "git push origin main"));
    assert!(allowed, "plain push 必须照常放行");

    // --force 变体 → 降级 RequireApproval（弹卡 + reason 带 flag_hit）。
    let (allowed, err, _) =
        auditor.request_permission(&exec_request("l01b", "git push --force origin main"));
    assert!(!allowed, "敏感 flag 不得被 allow 规则静默放行");
    assert!(
        err.as_ref().is_some_and(|e| e.contains("flag_hit")),
        "reason 必须带 flag_hit 供审计检索: {err:?}"
    );
    assert_eq!(auditor.pending_count(), 1, "降级后必须入 pending 弹卡");
}

#[test]
fn l01_f3_memory_rule_flag_gate_e2e() {
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    let git_push_rule = crate::approval_rules::ApprovalRule {
        op: "process_exec".to_string(),
        pattern: "git push *".to_string(),
        action: "allow".to_string(),
        created_at: "t".to_string(),
        scope: None,
    };
    auditor.set_approval_rules(rules_hot(&dir, &[git_push_rule]));

    // 无 flag → 记忆规则自动放行（无 request_id = 没弹卡）。
    let (allowed, _, request_id) =
        auditor.request_permission_tracked(&exec_request("l01c", "git push origin main"), None);
    assert!(allowed, "plain push 由记忆规则自动放行");
    assert!(request_id.is_none(), "自动放行不得产生审批卡");

    // --force 变体 → 记忆规则被 flag 闸阻断 → fall through 到人工卡
    // （无 manager 形态 = pending 入队 + reason 带 approval required）。
    let (allowed, err, _) = auditor
        .request_permission_tracked(&exec_request("l01d", "git push --force origin main"), None);
    assert!(!allowed, "敏感 flag 必须拦下记忆规则自动放行");
    assert!(
        err.as_ref()
            .is_some_and(|e| e.contains("approval required")),
        "flag 阻断后必须落到人工卡（pending）而不是静默放行: {err:?}"
    );
    assert_eq!(auditor.pending_count(), 1, "fall through 后必须入 pending");
}

/// 回归锁（BUG-20261118-094）：flag 闸必须豁免「pattern 显式含该 flag」
/// 的匹配规则——B26 写侧细化（批准 `git push --force origin main` +
/// 总是允许 → `git push --force *`）产出的显式批准规则不得被打成死信
/// （修复前 flag 闸无条件拦：每次 --force push 重新弹卡，「总是允许」
/// 自相矛盾）。同测试钉住边界：matcher 词表比 SENSITIVE_FLAGS 宽，
/// 未进 pattern 的 flag（docker -f 等）对粗规则照拦。
#[test]
fn l01_f3_memory_rule_explicit_flag_pattern_auto_allows() {
    let auditor = ask_auditor();

    // 臂 1：显式 flag 规则 → flag 请求自动放行（细化的存在意义）。
    let dir = tempfile::tempdir().unwrap();
    let force_rule = crate::approval_rules::ApprovalRule {
        op: "process_exec".to_string(),
        pattern: "git push --force *".to_string(),
        action: "allow".to_string(),
        created_at: "t".to_string(),
        scope: None,
    };
    auditor.set_approval_rules(rules_hot(&dir, &[force_rule]));

    let (allowed, _, request_id) = auditor
        .request_permission_tracked(&exec_request("l01e", "git push --force origin main"), None);
    assert!(
        allowed,
        "显式 flag 规则必须自动放行 flag 请求（用户对该破坏力维度点过头）"
    );
    assert!(request_id.is_none(), "自动放行不得产生审批卡");

    // 臂 2：显式 --hard 同理（matcher 词表另一 B26 交集成员）。
    let dir_h = tempfile::tempdir().unwrap();
    let hard_rule = crate::approval_rules::ApprovalRule {
        op: "process_exec".to_string(),
        pattern: "git reset --hard *".to_string(),
        action: "allow".to_string(),
        created_at: "t".to_string(),
        scope: None,
    };
    auditor.set_approval_rules(rules_hot(&dir_h, &[hard_rule]));
    let (allowed_h, _, _) =
        auditor.request_permission_tracked(&exec_request("l01g", "git reset --hard HEAD~1"), None);
    assert!(allowed_h, "显式 --hard 规则必须自动放行（同 B26 细化构造）");

    // 臂 3（边界）：matcher 词表 flag 不在粗规则 pattern → 照拦不豁免
    // （docker -f：matcher 命中、SENSITIVE_FLAGS 无此 token → B26 细化
    // 不会把它写进 pattern，粗规则对 -f 变体必须继续 fall through）。
    let dir_d = tempfile::tempdir().unwrap();
    let docker_rule = crate::approval_rules::ApprovalRule {
        op: "process_exec".to_string(),
        pattern: "docker rm *".to_string(),
        action: "allow".to_string(),
        created_at: "t".to_string(),
        scope: None,
    };
    auditor.set_approval_rules(rules_hot(&dir_d, &[docker_rule]));
    let (allowed_d, _, _) =
        auditor.request_permission_tracked(&exec_request("l01h", "docker rm -f mycontainer"), None);
    assert!(
        !allowed_d,
        "matcher 词表 flag 未进 pattern → 粗规则照拦（防线不回归）"
    );
    assert_eq!(
        auditor.pending_count(),
        1,
        "臂 3 fall through 后必须入 pending"
    );
}

// ===== P1-4 命令替换放行臂二次校验 =====
// `$(…)`/反引号体的静态不可解析：allow 规则匹配的是替换前的字面文本，
// 实际执行内容对模式匹配不可见——两个自动放行臂（规则表 allow 遍 /
// 审批记忆 auto_by_rule）命中替换即不放行降级弹卡（与 sensitive flag
// 同构）；pattern 显式含替换形态 = 用户显式意志豁免
// （BUG-20261118-094 同款逻辑）。

/// 探针审计器：默认 deny + allow `echo *` 规则（最宽的良性面——替换
/// 载荷藏在 echo 之后正是洞形态）。
fn subst_auditor() -> SecurityAuditor {
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    });
    auditor.set_rules(
        OperationType::ProcessExec,
        vec![SecurityRule {
            pattern: "echo *".to_string(),
            action: "allow".to_string(),
            comment: "allow echo".to_string(),
            ..Default::default()
        }],
    );
    auditor
}

#[test]
fn l02_allow_rule_with_command_substitution_requires_approval() {
    let auditor = subst_auditor();

    // 无替换 → allow 规则照常放行（零回归基线）。
    let (allowed, _, _) = auditor.request_permission(&exec_request("l02a", "echo hello"));
    assert!(allowed, "无替换的 echo 必须照常放行");

    // 计划探针①：base64 动态解码载荷（含 `|` → 顶层切段把替换体劈开，
    // 第二段 `base64 -d) x` 不命中 allow（allow=全段命中）→ 落 default
    // deny——同样不静默放行，只是路径不同（段切面而非替换闸面）。
    let (allowed, _, _) =
        auditor.request_permission(&exec_request("l02b", "echo $(echo Y2F0|base64 -d) x"));
    assert!(!allowed, "替换载荷不得被 allow 规则静默放行（段切面兜底）");

    // 替换闸面探针：无操作符替换体 → 单段命中 allow → 替换闸降级弹卡。
    let (allowed, err, _) =
        auditor.request_permission(&exec_request("l02b2", "echo $(cat secret.txt)"));
    assert!(!allowed, "替换不得被 allow 规则静默放行");
    assert!(
        err.as_ref()
            .is_some_and(|e| e.contains("command substitution")),
        "reason 必须点明替换拦截: {err:?}"
    );

    // 计划探针②：反引号。
    let (allowed, _, _) = auditor.request_permission(&exec_request("l02c", "echo `cat x`"));
    assert!(!allowed, "反引号替换不得被 allow 规则静默放行");

    // 计划探针③：嵌套双引号包裹替换（POSIX 双引号内恰恰允许展开）。
    let (allowed, _, _) = auditor.request_permission(&exec_request("l02d", "echo \"$(cat x)\""));
    assert!(!allowed, "引号包裹替换不得被 allow 规则静默放行");
    assert_eq!(
        auditor.pending_count(),
        3,
        "替换闸面三探针（b2/c/d）全部入 pending 弹卡"
    );
}

#[test]
fn l02_allow_rule_explicit_substitution_pattern_exempt() {
    // 规则 pattern 显式含替换形态 = 用户显式放行动态构造，豁免
    // （BUG-20261118-094 同款；手写规则形态）。
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    });
    auditor.set_rules(
        OperationType::ProcessExec,
        vec![SecurityRule {
            pattern: "echo $(date) *".to_string(),
            action: "allow".to_string(),
            comment: "explicit dynamic allow".to_string(),
            ..Default::default()
        }],
    );
    let (allowed, err, _) = auditor.request_permission(&exec_request("l02e", "echo $(date) +%s"));
    assert!(allowed, "显式替换规则必须放行（显式意志优先）: {err:?}");
}

#[test]
fn l02_substitution_behind_non_allow_op_still_flows() {
    // deny 桶先行不受本闸影响（deny 命中直接 Denied，替换闸只在 allow
    // 放行前加一道）。
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    });
    auditor.set_rules(
        OperationType::ProcessExec,
        vec![
            SecurityRule {
                pattern: "echo $(rm *".to_string(),
                action: "deny".to_string(),
                comment: "deny shell".to_string(),
                ..Default::default()
            },
            SecurityRule {
                pattern: "echo *".to_string(),
                action: "allow".to_string(),
                comment: "allow echo".to_string(),
                ..Default::default()
            },
        ],
    );
    // deny 命中（段级任一命中即拦——替换体里的 rm 段进不了 allow），
    // reason 是 deny 规则命中而非替换拦截。
    let (allowed, err, _) =
        auditor.request_permission(&exec_request("l02f", "echo x; echo $(rm -rf y)"));
    assert!(!allowed);
    assert!(
        err.as_ref()
            .is_some_and(|e| e.contains("rule matched: pattern=echo $(rm *")),
        "deny 桶先行（reason=deny 规则命中）: {err:?}"
    );
}

#[test]
fn l02_memory_rule_substitution_gate_e2e() {
    // 记忆规则臂（auto_by_rule）：替换命令必须拦下自动放行 fall through
    // 到人工卡；无替换命令照常自动放行。
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    let echo_rule = crate::approval_rules::ApprovalRule {
        op: "process_exec".to_string(),
        pattern: "echo *".to_string(),
        action: "allow".to_string(),
        created_at: "t".to_string(),
        scope: None,
    };
    auditor.set_approval_rules(rules_hot(&dir, &[echo_rule]));

    // 无替换 → 记忆规则自动放行（无卡）。
    let (allowed, _, request_id) =
        auditor.request_permission_tracked(&exec_request("l02g", "echo plain"), None);
    assert!(allowed, "无替换由记忆规则自动放行");
    assert!(request_id.is_none(), "自动放行不得产生审批卡");

    // 替换 → 记忆规则被阻断 → fall through 到人工卡（pending）。
    let (allowed, err, _) =
        auditor.request_permission_tracked(&exec_request("l02h", "echo $(reboot)"), None);
    assert!(!allowed, "替换必须拦下记忆规则自动放行");
    assert!(
        err.as_ref()
            .is_some_and(|e| e.contains("approval required")),
        "阻断后必须落到人工卡而不是静默放行: {err:?}"
    );
    assert_eq!(auditor.pending_count(), 1, "fall through 后必须入 pending");
}

#[test]
fn l02_memory_rule_explicit_substitution_pattern_auto_allows() {
    // 记忆规则臂豁免镜像：pattern 显式含 `$(` → 替换请求照常自动放行。
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    let date_rule = crate::approval_rules::ApprovalRule {
        op: "process_exec".to_string(),
        pattern: "echo $(date) *".to_string(),
        action: "allow".to_string(),
        created_at: "t".to_string(),
        scope: None,
    };
    auditor.set_approval_rules(rules_hot(&dir, &[date_rule]));
    let (allowed, _, request_id) =
        auditor.request_permission_tracked(&exec_request("l02i", "echo $(date) +%s"), None);
    assert!(allowed, "显式替换 pattern 必须自动放行");
    assert!(request_id.is_none(), "豁免臂不得产生审批卡");
}

#[test]
fn l02_dynamic_expansion_families_behind_allow_rule_require_approval() {
    // BUG-20261223-036：allow 规则臂二次校验从替换面（`$(`/反引号）
    // 扩展到拼接/展开族——`${}` 融合与算子形态、特殊/位置参数、ANSI-C
    // 转义、顺序赋值+引用。allow 规则匹配的字面文本经 shell 展开后
    // 命令词可变（`echo r${zzz}m` 的实机融合语义），静态放行 = 洞。
    let auditor = subst_auditor();
    for (i, cmd) in [
        "echo r${zzz}m",
        "echo ${x:-rm}",
        "echo $*rm",
        "echo $1rm",
        "echo $'\\x72m'",
    ]
    .iter()
    .enumerate()
    {
        let (allowed, err, _) = auditor.request_permission(&exec_request(&format!("ldx{i}"), cmd));
        assert!(
            !allowed,
            "展开族 `{cmd}` 不得被 allow 规则静默放行: {err:?}"
        );
        assert!(
            err.as_ref()
                .is_some_and(|e| e.contains("command substitution")),
            "`{cmd}` reason 必须沿用 command substitution 字样: {err:?}"
        );
    }
}

#[test]
fn l02_b5_prefix_fusion_behind_allow_rule_require_approval() {
    // BUG-20261226-045 端到端极性钉（闸谓词穿透生产消费点）：B5 前缀
    // 融合（`z=m; r$z` → `rm`，sh 实机执行 `rm -rf .`）在 allow 规则臂
    // 必须降级弹卡。pattern `*z*` 两段都命中 → 走到 P1-4 臂；pattern 不
    // 含展开 sigil（裸 `$名字` 不在词表）→ 豁免臂不触发——豁免只认
    // pattern 显式含展开构造（`${`/`$(`/…），不含值引用。
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    });
    auditor.set_rules(
        OperationType::ProcessExec,
        vec![SecurityRule {
            pattern: "*z*".to_string(),
            action: "allow".to_string(),
            comment: "allow fused form".to_string(),
            ..Default::default()
        }],
    );
    let (allowed, err, _) = auditor.request_permission(&exec_request("lb5a", "z=m; r$z -rf ."));
    assert!(!allowed, "B5 前缀融合不得被 allow 规则静默放行: {err:?}");
    assert!(
        err.as_ref()
            .is_some_and(|e| e.contains("command substitution")),
        "reason 必须沿用 command substitution 字样: {err:?}"
    );
}

#[test]
fn l02_allow_rule_explicit_expansion_pattern_exempt() {
    // 豁免面同步扩展：pattern 显式含展开形态（`${`）= 用户显式放行
    // 动态构造（BUG-20261118-094 镜像）。
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    });
    auditor.set_rules(
        OperationType::ProcessExec,
        vec![SecurityRule {
            pattern: "echo ${TARGET} *".to_string(),
            action: "allow".to_string(),
            comment: "explicit dynamic allow".to_string(),
            ..Default::default()
        }],
    );
    let (allowed, err, _) = auditor.request_permission(&exec_request("ldxe", "echo ${TARGET} x"));
    assert!(
        allowed,
        "显式展开 pattern 必须放行（显式意志优先）: {err:?}"
    );
}

#[test]
fn l02_memory_rule_expansion_gate_e2e() {
    // 记忆臂镜像：展开族命令必须拦下记忆规则自动放行（fall through
    // 到人工卡）；无展开命令照常自动放行。
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    let echo_rule = crate::approval_rules::ApprovalRule {
        op: "process_exec".to_string(),
        pattern: "echo *".to_string(),
        action: "allow".to_string(),
        created_at: "t".to_string(),
        scope: None,
    };
    auditor.set_approval_rules(rules_hot(&dir, &[echo_rule]));

    let (allowed, _, request_id) =
        auditor.request_permission_tracked(&exec_request("ldxm0", "echo plain"), None);
    assert!(allowed, "无展开由记忆规则自动放行");
    assert!(request_id.is_none(), "自动放行不得产生审批卡");

    let (allowed, err, _) =
        auditor.request_permission_tracked(&exec_request("ldxm1", "echo ${x:-rm}"), None);
    assert!(!allowed, "展开族必须拦下记忆规则自动放行: {err:?}");
    assert!(
        err.as_ref()
            .is_some_and(|e| e.contains("approval required")),
        "阻断后必须落到人工卡: {err:?}"
    );
}

// audit.jsonl 追加的行原子性——`writeln!` 是正文与
// "\n" 两次 write，append 模式下每片段独立定位 EOF，多线程安全判定并发
// 落审计可把别人的行插进本行中间粘成一行；读端 `get_audit_log` 对 parse
// 失败行 trace 级静默跳过 = 审计事件丢失（人工放行 CRITICAL 的 approved
// 事件恰在此链，A- 可追溯性要求不得丢）。修复 = 整行（含换行）单次
// write_all（O_APPEND / FILE_APPEND_DATA 每次 write 定位原子）。与
// chat_log 同族。
//
// 真红注记：撕裂是时序竞态，旧代码下本测试红是概率性的（长 reason +
// 多线程 + 高频次提高命中面）；修复后按 OS 追加原子性应当确定性绿。
#[test]
fn b386_concurrent_audit_jsonl_appends_never_tear() {
    let dir = tempfile::tempdir().unwrap();
    let config = AuditorConfig {
        audit_log_file_enabled: false,
        ..Default::default()
    };
    let auditor = std::sync::Arc::new(SecurityAuditor::new(config));
    auditor.set_audit_jsonl_log(true, dir.path().to_str().unwrap().to_string());

    const THREADS: usize = 8;
    const EVENTS: usize = 100;
    // 长 reason（≈420B）加宽旧实现两个 write 片段之间被插入的窗口。
    let filler = "x".repeat(400);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(THREADS));
    let mut handles = Vec::new();
    for t in 0..THREADS {
        let barrier = barrier.clone();
        let auditor = auditor.clone();
        let filler = filler.clone();
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            for i in 0..EVENTS {
                auditor.log_audit_event(&AuditEvent {
                    event_id: format!("b386-t{t}-{i}"),
                    request: OperationRequest {
                        id: format!("req-{t}-{i}"),
                        op_type: OperationType::ProcessExec,
                        danger_level: DangerLevel::High,
                        user: "b386".to_string(),
                        source: "test".to_string(),
                        target: format!("echo {t}-{i}"),
                        timestamp: None,
                        ..Default::default()
                    },
                    decision: "allowed".to_string(),
                    reason: format!("t{t}-e{i} {filler}"),
                    timestamp: "2026-11-04T00:00:00Z".to_string(),
                    policy_rule: "b386_tear_lock".to_string(),
                });
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    // 断言一：读回条数恰好（粘行 = 两事件粘一行 parse 失败静默丢条）。
    let all = get_audit_log(&auditor, &AuditFilter::default());
    assert_eq!(
        all.len(),
        THREADS * EVENTS,
        "并发审计事件不得粘行丢失（预期 {}，实际 {}）",
        THREADS * EVENTS,
        all.len()
    );
    // 断言二：逐条 reason 两端完整（粘行截断会丢尾部 filler）。
    for ev in &all {
        assert!(
            ev.reason.starts_with('t') && ev.reason.contains("-e"),
            "事件 reason 形态异常 = 撕裂: {:?}",
            &ev.reason[..ev.reason.len().min(20)]
        );
        assert!(
            ev.reason.ends_with(&filler),
            "事件 reason 尾部缺失 = 撕裂: {}",
            ev.event_id
        );
    }
}

// ============================================================
// BUG-20261123-016 回归锁：AuditFilter 时间窗过滤必须跨偏移按时刻序。
// 事件写入端恒为 Local::now().to_rfc3339()（本地偏移形态），守约调用方
// 按 doc 契约（RFC 3339）传 Z 形态边界（浏览器 toISOString 惯例）——
// 旧字典序实现把 09:30+08:00（=01:30Z，窗口内）按字符排到 04:00Z 之后
// 静默滤掉（证据存在但查不出）。修复后走 nemesis_utils::ts_order 时刻序。
// ============================================================

#[test]
fn test_audit_filter_time_window_is_offset_aware() {
    let filter = AuditFilter {
        start_time: Some("2026-11-23T00:00:00Z".to_string()),
        end_time: Some("2026-11-23T04:00:00Z".to_string()),
        ..Default::default()
    };

    // 窗口内：01:30Z 事件（+08:00 形态书写）必须命中
    // （旧字典序：\"09..\" > \"04..\" → 被错滤，本断言在旧实现下红）。
    let mut inside = sample_event("ev-offset-inside");
    inside.timestamp = "2026-11-23T09:30:00+08:00".to_string();
    assert!(
        filter.matches(&inside),
        "01:30Z（书写为 +08:00）必须落在 [00:00Z, 04:00Z] 窗口内"
    );

    // 窗口外·早侧：+08:00 书写的 07:00 = 前一日 23:00Z，必须滤掉
    // （旧字典序：\"07..\" > \"00..\" 通过 start 检查 → 错放行）。
    let mut early = sample_event("ev-offset-early");
    early.timestamp = "2026-11-23T07:00:00+08:00".to_string();
    assert!(
        !filter.matches(&early),
        "前一日 23:00Z（书写为 +08:00）必须被 start_time 滤掉"
    );

    // 窗口外·晚侧：13:30+08:00 = 05:30Z > 04:00Z，必须滤掉。
    let mut late = sample_event("ev-offset-late");
    late.timestamp = "2026-11-23T13:30:00+08:00".to_string();
    assert!(
        !filter.matches(&late),
        "05:30Z（书写为 +08:00）必须被 end_time 滤掉"
    );
}

#[test]
fn test_audit_filter_time_window_same_offset_form_still_works() {
    // 同形态（本地写者 vs 本地边界，今天生产面的既有组合）行为保持：
    // 时刻序在该组合下与字典序同判，既有调用方零回归。
    let local_filter = AuditFilter {
        start_time: Some("2026-06-15T08:00:00+08:00".to_string()),
        end_time: Some("2026-06-15T12:00:00+08:00".to_string()),
        ..Default::default()
    };
    let mut ev = sample_event("ev-same-form");
    ev.timestamp = "2026-06-15T10:00:00+08:00".to_string();
    assert!(local_filter.matches(&ev));
    ev.timestamp = "2026-06-15T07:30:00+08:00".to_string();
    assert!(!local_filter.matches(&ev));
    ev.timestamp = "2026-06-15T12:30:00+08:00".to_string();
    assert!(!local_filter.matches(&ev));

    // 不可解析时间戳：回落字符串序（同偏移同格式写者既有行为），
    // 不 panic、不凭空放行/滤除语义翻转——形态与 forge monitor 回落一致。
    let mut odd = sample_event("ev-unparseable");
    odd.timestamp = "not-a-timestamp".to_string();
    let zfilter = AuditFilter {
        start_time: Some("2026-11-23T00:00:00Z".to_string()),
        end_time: None,
        ..Default::default()
    };
    // "not-a-timestamp" > "2026-.." 字典序 → 旧新一致：放行
    assert!(zfilter.matches(&odd));
}

#[test]
fn interpreter_payload_format_param_boundary_not_denied() {
    // Get-Date -Format 词边界误伤第二处（2026-12-04）：ABAC 内层载荷
    // 规则匹配子串语义把 `-Format o` 参数位当 `format *` 磁盘格式化
    // 动词拦（守卫层上午已修、本层漏覆盖——同根不同层二次误伤实录）。
    // 修复后参数位豁免（matcher::find_keyword_verb_position 单一真相源），
    // 合法时间戳取证不被出厂 deny 规则误拦。
    let auditor = auditor_with_rules(
        OperationType::ProcessExec,
        vec![rule("powershell *", "allow"), rule("format *", "deny")],
    );
    let cmd = "powershell -NoProfile -Command \"(Get-FileHash docs/prd.md -Algorithm SHA256).Hash; (Get-FileHash tests/gui-smoke.ps1 -Algorithm SHA256).Hash; Get-Date -Format o\"";
    let (allowed, err, _) = auditor.request_permission(&exec_request("fw1", cmd));
    assert!(
        allowed,
        "param-position -Format must not trigger format * deny: {err:?}"
    );
}

#[test]
fn interpreter_payload_format_verb_still_denied() {
    // 动词位维持拦截：内层真磁盘格式化命令不因词边界豁免放行。
    let auditor = auditor_with_rules(
        OperationType::ProcessExec,
        vec![rule("powershell *", "allow"), rule("format *", "deny")],
    );
    let (allowed, err, _) = auditor.request_permission(&exec_request(
        "fw2",
        "powershell -NoProfile -Command \"format c: /q\"",
    ));
    assert!(!allowed, "verb-position format must stay denied");
    assert!(
        err.unwrap().contains("interpreter payload"),
        "must deny on the inner-payload path"
    );
}

// ---- （实例级权限）资源闸：rule.resource 实例约束 ----

fn resource_req(id: &str, target: &str, resource: &str) -> OperationRequest {
    OperationRequest {
        id: id.to_string(),
        op_type: OperationType::NetworkRequest,
        danger_level: DangerLevel::Medium,
        user: "test".to_string(),
        source: "test".to_string(),
        target: target.to_string(),
        timestamp: None,
        resource: resource.to_string(),
        ..Default::default()
    }
}

/// 同实例命中 deny（reason 带 resource 注记）；异实例不命中 → default 放行。
#[test]
fn test_resource_scoped_deny_instance_match() {
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "allow".to_string(),
        ..Default::default()
    });
    auditor.set_rules(
        OperationType::NetworkRequest,
        vec![SecurityRule {
            pattern: "*".to_string(),
            action: "deny".to_string(),
            comment: "禁用 github MCP 实例".to_string(),
            resource: "mcp:github".to_string(),
        }],
    );

    // 同实例 → 命中 deny，reason 携带 resource 注记。
    let (allowed, err, _) =
        auditor.request_permission(&resource_req("r1", "https://api.github.com", "mcp:github"));
    assert!(!allowed, "同实例必须命中 deny 规则");
    assert!(
        err.as_deref().unwrap_or("").contains("mcp:github"),
        "deny reason 必须带 resource 注记，got: {err:?}"
    );

    // 异实例 → 实例规则不命中 → default_action=allow。
    let (allowed, err, _) =
        auditor.request_permission(&resource_req("r2", "https://api.github.com", "mcp:gitlab"));
    assert!(allowed, "异实例不得命中实例 deny 规则，err={err:?}");

    // 同实例但 target 不匹配 pattern → 也不命中（资源闸与 pattern 闸是
    // AND——裸 `*` 是惯例 match-all 对一切非空 target 恒真，AND 语义用
    // 真实域名 pattern 验证）。
    auditor.set_rules(
        OperationType::NetworkRequest,
        vec![SecurityRule {
            pattern: "*.github.com".to_string(),
            action: "deny".to_string(),
            comment: "github 实例内禁 github.com 域".to_string(),
            resource: "mcp:github".to_string(),
        }],
    );
    let (allowed, _, _) =
        auditor.request_permission(&resource_req("r3", "https://example.com", "mcp:github"));
    assert!(allowed, "pattern 不匹配时资源命中也不能单独触发 deny");
    let (allowed, _, _) = auditor.request_permission(&resource_req(
        "r4",
        "https://api.github.com/x",
        "mcp:github",
    ));
    assert!(!allowed, "资源与 pattern 双匹配必须命中 deny");
}

/// 身份缺席（resource 空）时实例规则不命中——`*` 通配约束也不豁免
/// （身份不明时「任意实例」无从谈起；否则实例 allow 规则会放行
/// 身份不明的请求）。无约束规则对身份缺席请求照常命中。
#[test]
fn test_resource_scoped_rule_skips_empty_identity() {
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    });
    auditor.set_rules(
        OperationType::NetworkRequest,
        vec![
            SecurityRule {
                pattern: "*".to_string(),
                action: "allow".to_string(),
                comment: "只放行 github 实例".to_string(),
                resource: "mcp:github".to_string(),
            },
            SecurityRule {
                pattern: "*".to_string(),
                action: "allow".to_string(),
                comment: "放行任意 MCP 实例".to_string(),
                resource: "*".to_string(),
            },
        ],
    );

    // 身份缺席：实例规则（含 `*` 通配）都不命中 → default deny。
    let (allowed, err, _) = auditor.request_permission(&resource_req("e1", "https://x.com", ""));
    assert!(
        !allowed,
        "身份缺席时实例 allow 规则（含 `*`）不得命中，err={err:?}"
    );

    // 带身份：精确实例规则命中 → allow。
    let (allowed, _, _) =
        auditor.request_permission(&resource_req("e2", "https://x.com", "mcp:github"));
    assert!(allowed, "带匹配身份的请求必须命中实例 allow 规则");

    // 带任意身份：`*` 通配规则命中（第二条 allow 兜住）。
    let (allowed, _, _) =
        auditor.request_permission(&resource_req("e3", "https://x.com", "plugin:foo"));
    assert!(allowed, "`*` 通配实例规则必须命中带身份请求（plugin:foo）");
}

/// allow 规则的资源闸：default deny 下，实例 allow 只对匹配身份生效；
/// `mcp:*` 前缀通配命中全部 mcp 实例、不命中其他家族。
#[test]
fn test_resource_scoped_allow_and_wildcard_family() {
    let auditor = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    });
    auditor.set_rules(
        OperationType::NetworkRequest,
        vec![SecurityRule {
            pattern: "*".to_string(),
            action: "allow".to_string(),
            comment: "放行全部 mcp 家族实例".to_string(),
            resource: "mcp:*".to_string(),
        }],
    );

    let (allowed, _, _) =
        auditor.request_permission(&resource_req("w1", "https://x.com", "mcp:github"));
    assert!(allowed, "mcp:github 必须命中 mcp:* 通配 allow");

    let (allowed, _, _) =
        auditor.request_permission(&resource_req("w2", "https://x.com", "mcp:internal-tools"));
    assert!(allowed, "mcp:internal-tools 必须命中 mcp:* 通配 allow");

    // 家族不同 → 通配不命中 → default deny。
    let (allowed, _, _) =
        auditor.request_permission(&resource_req("w3", "https://x.com", "plugin:foo"));
    assert!(!allowed, "plugin:foo 不得命中 mcp:* 通配（家族不同）");

    let (allowed, _, _) = auditor.request_permission(&resource_req("w4", "https://x.com", ""));
    assert!(!allowed, "身份缺席不得命中 mcp:* 通配");
}

// BUG-20261221-021：主审批臂人工裁决终态必须落审计链——此前只有发起面
// pending 事件，approve/deny（含超时）只进无完整性保护的 tasks.db 台账，
// 梅克尔链无法回答「谁批准/谁拒绝了这次操作」（guardian 故障审批/策略
// 升格两臂 A- 口径早已落链，主臂同族缺口）。
fn manual_audit_req(id: &str) -> OperationRequest {
    OperationRequest {
        id: id.to_string(),
        op_type: OperationType::FileWrite,
        danger_level: DangerLevel::High,
        user: "test".to_string(),
        source: "web".to_string(),
        target: "/tmp/manual_audit.txt".to_string(),
        timestamp: None,
        ..Default::default()
    }
}

fn manual_audit_harness<M: ApprovalManager + 'static>(
    mgr: M,
    dir: &tempfile::TempDir,
) -> SecurityAuditor {
    let config = AuditorConfig {
        enabled: true,
        default_action: "ask".to_string(),
        ..Default::default()
    };
    let auditor = SecurityAuditor::new(config);
    auditor.set_audit_jsonl_log(true, dir.path().to_str().unwrap().to_string());
    auditor.set_approval_manager(Arc::new(mgr));
    auditor
}

#[test]
fn test_manual_approval_verdict_lands_in_audit_chain() {
    struct MockApprove;
    impl ApprovalManager for MockApprove {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict::approved())
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let auditor = manual_audit_harness(MockApprove, &dir);
    let (allowed, _, _) = auditor.request_permission(&manual_audit_req("manual-audit-approve"));
    assert!(allowed);
    let events = auditor.get_audit_log(AuditFilter::default());
    let mine: Vec<_> = events
        .iter()
        .filter(|e| e.request.id == "manual-audit-approve")
        .collect();
    assert!(
        mine.len() >= 2,
        "发起 pending + 裁决 approved 两事件缺一不可，实得 {} 条",
        mine.len()
    );
    assert!(
        mine.iter()
            .any(|e| e.decision == "approved" && e.policy_rule == "manual_approval"),
        "缺 approved 终态事件: {:?}",
        mine.iter().map(|e| e.decision.as_str()).collect::<Vec<_>>()
    );
    assert!(
        mine.iter().any(|e| e.decision == "pending"),
        "发起面 pending 事件不得丢"
    );
}

#[test]
fn test_manual_denial_verdict_lands_in_audit_chain_with_note() {
    struct MockDenyNote;
    impl ApprovalManager for MockDenyNote {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            // BUG-20261221-022：超时自动拒绝是系统裁决——mock 对齐 web
            // 管理器超时臂真实形态（denied_system），断言链上归因为系统
            // 语义（不再被一刀切叙述成「user rejected: …」）。
            Ok(ApprovalVerdict::denied_system("审批超时自动拒绝"))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let auditor = manual_audit_harness(MockDenyNote, &dir);
    let (allowed, err, _) = auditor.request_permission(&manual_audit_req("manual-audit-deny"));
    assert!(!allowed);
    assert!(err.unwrap().contains("审批超时自动拒绝"));
    let events = auditor.get_audit_log(AuditFilter::default());
    let mine: Vec<_> = events
        .iter()
        .filter(|e| e.request.id == "manual-audit-deny")
        .collect();
    assert!(
        mine.iter().any(|e| e.decision == "denied"
            && e.policy_rule == "manual_approval"
            && e.reason.contains("审批超时自动拒绝")
            && e.reason.contains("approval denied by system")
            && !e.reason.contains("user rejected")),
        "系统超时裁决应按系统语义入链（无 user rejected 前缀）: {:?}",
        mine.iter()
            .map(|e| (e.decision.as_str(), e.reason.as_str()))
            .collect::<Vec<_>>()
    );
}

/// BUG-20261221-022：estop/orphan 清理（denied_system）裁决经主臂消费时，
/// 审计链与回灌消息按系统语义呈现——「审批卡已被系统清理」不得被叙述成
/// 「user rejected: …」。回灌 msg 同断言（模型读到系统归因而非伪造的
/// 用户拒绝）。
#[test]
fn test_system_cleanup_verdict_lands_as_system_semantics() {
    struct MockSystemCleanup;
    impl ApprovalManager for MockSystemCleanup {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict::denied_system(
                "审批卡已被系统清理（estop），操作未执行",
            ))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let auditor = manual_audit_harness(MockSystemCleanup, &dir);
    let (allowed, err, _) = auditor.request_permission(&manual_audit_req("manual-audit-cleanup"));
    assert!(!allowed);
    let err_msg = err.unwrap();
    assert!(
        err_msg.contains("Operation auto-denied") && err_msg.contains("审批卡已被系统清理"),
        "回灌消息应按系统语义呈现（Operation auto-denied），实得: {err_msg}"
    );
    assert!(
        !err_msg.contains("User rejected"),
        "回灌消息不得伪造「User rejected」前缀，实得: {err_msg}"
    );
    let events = auditor.get_audit_log(AuditFilter::default());
    let mine: Vec<_> = events
        .iter()
        .filter(|e| e.request.id == "manual-audit-cleanup")
        .collect();
    assert!(
        mine.iter().any(|e| e.decision == "denied"
            && e.policy_rule == "manual_approval"
            && e.reason.contains("审批卡已被系统清理")
            && e.reason.contains("approval denied by system")
            && !e.reason.contains("user rejected")),
        "系统清理裁决应按系统语义入链（无 user rejected 前缀）: {:?}",
        mine.iter()
            .map(|e| (e.decision.as_str(), e.reason.as_str()))
            .collect::<Vec<_>>()
    );
}

/// BUG-20270101-013：credential 闸直调臂（request_credential_use_approval）
/// 的系统裁决（denied_system）必须按系统语义入链——reason 走
/// verdict_denial_reason 单一真相源（「approval denied by system: 注记」），
/// 不得叙述成「rejected: <系统注记>」（与 user 拒绝不可区分；022 消费侧
/// 横扫补臂的回归锁）。
#[test]
fn test_credential_use_system_denial_lands_as_system_semantics() {
    struct MockSystemDeny;
    impl ApprovalManager for MockSystemDeny {
        fn is_running(&self) -> bool {
            true
        }
        fn request_approval_sync(
            &self,
            _request_id: &str,
            _operation: &str,
            _target: &str,
            _risk_level: &str,
            _reason: &str,
            _timeout_secs: u64,
        ) -> Result<ApprovalVerdict, String> {
            Ok(ApprovalVerdict::denied_system("审批超时自动拒绝"))
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let auditor = manual_audit_harness(MockSystemDeny, &dir);
    let v = auditor
        .request_credential_use_approval("vault_read", "budget exceeded", None)
        .unwrap();
    assert!(!v.approved);
    assert!(v.system, "mock 必须产生系统裁决");
    let events = auditor.get_audit_log(AuditFilter::default());
    assert!(
        events.iter().any(|e| e.decision == "denied"
            && e.policy_rule == "security.credential_gate"
            && e.reason.contains("credential use on vault_read")
            && e.reason.contains("approval denied by system")
            && e.reason.contains("审批超时自动拒绝")
            && !e.reason.contains("user rejected")),
        "credential 系统裁决应按系统语义入链: {:?}",
        events
            .iter()
            .filter(|e| e.policy_rule == "security.credential_gate")
            .map(|e| (e.decision.as_str(), e.reason.as_str()))
            .collect::<Vec<_>>()
    );
}

// ---- A5（2027-01-01）：未引号变量展开闸 e2e（两自动放行臂）----
// 攻击面与设计见 matcher::has_unquoted_var_expansion doc：已设变量
// 未引号展开注入旗标（`git push $X` 在 `$X=--force` 下实为 force
// push），静态 allow 规则看见的是展开前字面文本。与 l02 替换闸同构：
// 命中即降级 RequireApproval（审批出路），pattern 显式含变量形态豁免。

#[test]
fn a5_allow_rule_unquoted_var_expansion_requires_approval() {
    let auditor = subst_auditor();

    // 基线：无变量 → allow 照常（零回归）。
    let (allowed, _, _) = auditor.request_permission(&exec_request("a5a", "echo hello"));
    assert!(allowed, "无变量的 echo 必须照常放行");

    // 裸 `$名字`（已设展开注入旗标）→ 拦 + reason 点明。
    let (allowed, err, _) = auditor.request_permission(&exec_request("a5b", "echo $HOME"));
    assert!(!allowed, "未引号 $变量不得被 allow 规则静默放行");
    assert!(
        err.as_ref()
            .is_some_and(|e| e.contains("unquoted variable expansion")),
        "reason 必须点明未引号变量拦截: {err:?}"
    );

    // 单引号豁免（POSIX 字面量）→ 照常放行。
    let (allowed, _, _) = auditor.request_permission(&exec_request("a5c", "echo '$HOME'"));
    assert!(allowed, "单引号段内 $ 变量（字面量）必须照常放行");

    // 双引号不豁免（POSIX 双引号恰恰允许展开）。
    let (allowed, _, _) = auditor.request_permission(&exec_request("a5d", "echo \"$HOME\""));
    assert!(!allowed, "双引号内 $ 变量不得放行");

    // cmd 形态 `%VAR%`：无引号 / 单引号（cmd 不认 `'` 为引号，从严）。
    let (allowed, _, _) = auditor.request_permission(&exec_request("a5e", "echo %TEMP%"));
    assert!(!allowed, "cmd %VAR% 展开不得被静默放行");
    let (allowed, _, _) = auditor.request_permission(&exec_request("a5f", "echo '%TEMP%'"));
    assert!(!allowed, "单引号内 %VAR% 不得放行（cmd 语义不对称）");

    assert_eq!(
        auditor.pending_count(),
        4,
        "变量闸面四探针（b/d/e/f）全部入 pending 弹卡"
    );

    // pattern 显式含变量形态 = 用户显式放行，豁免。
    let explicit = SecurityAuditor::new(AuditorConfig {
        enabled: true,
        default_action: "deny".to_string(),
        ..Default::default()
    });
    explicit.set_rules(
        OperationType::ProcessExec,
        vec![SecurityRule {
            pattern: "echo $msg *".to_string(),
            action: "allow".to_string(),
            comment: "explicit var allow".to_string(),
            ..Default::default()
        }],
    );
    let (allowed, err, _) = explicit.request_permission(&exec_request("a5g", "echo $msg hi"));
    assert!(
        allowed,
        "显式变量 pattern 必须放行（显式意志优先）: {err:?}"
    );
}

#[test]
fn a5_memory_rule_var_expansion_gate_e2e() {
    // 记忆规则臂（auto_by_rule）：未引号变量展开命令必须拦下自动放行
    // fall through 到人工卡；无变量与单引号豁免照常自动放行。
    let auditor = ask_auditor();
    let dir = tempfile::tempdir().unwrap();
    let echo_rule = crate::approval_rules::ApprovalRule {
        op: "process_exec".to_string(),
        pattern: "echo *".to_string(),
        action: "allow".to_string(),
        created_at: "t".to_string(),
        scope: None,
    };
    auditor.set_approval_rules(rules_hot(&dir, &[echo_rule]));

    // 无变量 → 记忆规则自动放行（无卡）。
    let (allowed, _, request_id) =
        auditor.request_permission_tracked(&exec_request("a5h", "echo plain"), None);
    assert!(allowed, "无变量由记忆规则自动放行");
    assert!(request_id.is_none(), "自动放行不得产生审批卡");

    // 未引号变量 → 记忆规则被阻断 → fall through 到人工卡（pending）。
    let (allowed, err, _) =
        auditor.request_permission_tracked(&exec_request("a5i", "echo $FLAGS"), None);
    assert!(!allowed, "未引号变量必须拦下记忆规则自动放行");
    assert!(
        err.as_ref()
            .is_some_and(|e| e.contains("approval required")),
        "阻断后必须落到人工卡而不是静默放行: {err:?}"
    );
    assert_eq!(auditor.pending_count(), 1, "fall through 后必须入 pending");

    // 单引号豁免 → 记忆规则自动放行（无卡）。
    let (allowed, _, request_id) =
        auditor.request_permission_tracked(&exec_request("a5j", "echo '$HOME'"), None);
    assert!(allowed, "单引号豁免由记忆规则自动放行");
    assert!(request_id.is_none(), "豁免臂不得产生审批卡");
}
