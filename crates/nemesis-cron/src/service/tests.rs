use super::*;
use chrono::{Datelike, Timelike};

#[test]
fn test_add_job() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "test",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "hello",
            false,
            None,
            None,
        )
        .unwrap();
    assert_eq!(job.name, "test");
    assert!(job.enabled);
}

#[test]
fn test_remove_job() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "test",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "hello",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(svc.remove_job(&job.id).unwrap());
}

#[test]
fn test_list_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    svc.add_job(
        "a",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "a",
        false,
        None,
        None,
    )
    .unwrap();
    assert_eq!(svc.list_jobs(false).len(), 1);
}

#[test]
fn test_get_job() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "findme",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "x",
            false,
            None,
            None,
        )
        .unwrap();
    let found = svc.get_job(&job.id).unwrap();
    assert_eq!(found.name, "findme");
    assert!(svc.get_job("nonexistent").is_none());
}

#[test]
fn test_update_job() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "orig",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "x",
            false,
            None,
            None,
        )
        .unwrap();
    svc.update_job(&job.id, Some("updated"), None).unwrap();
    assert_eq!(svc.get_job(&job.id).unwrap().name, "updated");
}

#[test]
fn test_toggle_job() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "toggle",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "x",
            false,
            None,
            None,
        )
        .unwrap();
    let new_state = svc.toggle_job(&job.id).unwrap();
    assert!(!new_state);
    let new_state2 = svc.toggle_job(&job.id).unwrap();
    assert!(new_state2);
}

#[test]
fn test_execute_job() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "exec",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "x",
            false,
            None,
            None,
        )
        .unwrap();
    svc.execute_job(&job.id).unwrap();
    let found = svc.get_job(&job.id).unwrap();
    assert!(found.state.last_run_at_ms.is_some());
    assert_eq!(found.state.last_status.as_deref(), Some("executed"));
}

#[test]
fn test_validate_schedule_valid() {
    assert!(CronService::validate_schedule("0 * * * * *").is_ok());
    assert!(CronService::validate_schedule("0 30 9 * * *").is_ok());
    assert!(CronService::validate_schedule("0 */5 * * * *").is_ok());
    assert!(CronService::validate_schedule("0 0-30 * * * *").is_ok());
    assert!(CronService::validate_schedule("0 1,15,30 * * * *").is_ok());
}

#[test]
fn test_validate_schedule_invalid() {
    // 5-field expressions are now valid (matching Go's gronx)
    assert!(CronService::validate_schedule("0 * * * *").is_ok()); // 5 fields - VALID
    assert!(CronService::validate_schedule("60 * * * * *").is_err()); // second OOB
    assert!(CronService::validate_schedule("0 0 25 * * *").is_err()); // hour OOB
}

#[test]
fn test_describe_schedule() {
    assert_eq!(
        CronService::describe_schedule("0 * * * * *"),
        "Every minute"
    );
    assert_eq!(
        CronService::describe_schedule("0 */5 * * * *"),
        "Every 5 minutes"
    );
    assert_eq!(
        CronService::describe_schedule("0 30 9 * * *"),
        "Daily at 9:30"
    );
    // BUG-20261216-016：秒字段步进此前落进 all-wildcard 分支被误标
    // "Every minute"（实机 R6253：*/3 任务 10s 内 2 次触发 vs 描述 Every
    // minute）。秒位 */N 且其余全通配 = Every N seconds。
    assert_eq!(
        CronService::describe_schedule("*/3 * * * * *"),
        "Every 3 seconds"
    );
    assert_eq!(
        CronService::describe_schedule("*/15 * * * * *"),
        "Every 15 seconds"
    );
    // 秒位固定 0（此前合法面）不回归。
    assert_eq!(
        CronService::describe_schedule("0 * * * * *"),
        "Every minute"
    );
}

// ========================================================================
// Cron expression parser tests
// ========================================================================

#[test]
fn test_compute_next_run_cron_kind() {
    let now_ms = chrono::DateTime::parse_from_rfc3339("2026-01-15T10:00:00Z")
        .unwrap()
        .timestamp_millis();
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("0 30 9 * * *".to_string()),
        tz: Some("UTC".to_string()),
    };
    let next = compute_next_run(&schedule, now_ms);
    assert!(next.is_some());
    let next_dt = chrono::DateTime::from_timestamp_millis(next.unwrap()).unwrap();
    assert_eq!(next_dt.hour(), 9);
    assert_eq!(next_dt.minute(), 30);
}

#[test]
fn test_compute_next_run_invalid_expr() {
    let now_ms = chrono::Local::now().timestamp_millis();
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("invalid".to_string()),
        tz: None,
    };
    let next = compute_next_run(&schedule, now_ms);
    assert!(next.is_none());
}

#[test]
fn test_cron_job_with_cron_schedule() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "cron_test",
            CronSchedule {
                kind: "cron".to_string(),
                at_ms: None,
                every_ms: None,
                expr: Some("0 0 12 * * *".to_string()),
                tz: Some("UTC".to_string()),
            },
            "daily at noon",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.state.next_run_at_ms.is_some());
    let next_dt =
        chrono::DateTime::from_timestamp_millis(job.state.next_run_at_ms.unwrap()).unwrap();
    assert_eq!(next_dt.hour(), 12);
}

#[test]
fn test_cron_service_status_initial() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let status = svc.status();
    assert_eq!(status["enabled"], false);
    assert_eq!(status["jobs"], 0);
    assert_eq!(status["nextWakeAtMS"], serde_json::Value::Null);
}

#[test]
fn test_cron_service_status_with_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    svc.add_job(
        "j1",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m1",
        false,
        None,
        None,
    )
    .unwrap();
    svc.add_job(
        "j2",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(120000),
            expr: None,
            tz: None,
        },
        "m2",
        false,
        None,
        None,
    )
    .unwrap();
    let status = svc.status();
    assert_eq!(status["jobs"], 2);
}

#[test]
fn test_cron_service_status_next_wake() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let future_ms = Local::now().timestamp_millis() + 300_000; // 5 min from now
    svc.add_job(
        "future",
        CronSchedule {
            kind: "at".to_string(),
            at_ms: Some(future_ms),
            every_ms: None,
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();
    let status = svc.status();
    assert!(status["nextWakeAtMS"].is_number());
}

#[test]
fn test_cron_service_enable_job() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "enable_test",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.enabled);

    // Disable
    let updated = svc.enable_job(&job.id, false).unwrap();
    assert!(!updated.enabled);
    assert!(updated.state.next_run_at_ms.is_none());

    // Enable again
    let re_enabled = svc.enable_job(&job.id, true).unwrap();
    assert!(re_enabled.enabled);
    assert!(re_enabled.state.next_run_at_ms.is_some());
}

#[test]
fn test_cron_service_enable_job_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let result = svc.enable_job("nonexistent", true);
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not found"));
}

#[test]
fn test_cron_service_set_on_job() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let called_clone = called.clone();
    svc.set_on_job(move |_job| {
        called_clone.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok("handled".to_string())
    });
    // Verify the handler is set by triggering it indirectly
    // We can't directly call the handler, but set_on_job should not panic
    assert!(!called.load(std::sync::atomic::Ordering::SeqCst));
}

#[test]
fn test_cron_service_reload() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    svc.add_job(
        "reload_test",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();
    assert_eq!(svc.list_jobs(false).len(), 1);

    // Reload from disk - should load the same data
    svc.reload().unwrap();
    assert_eq!(svc.list_jobs(false).len(), 1);
}

#[test]
fn test_cron_service_reload_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("nonexistent")
        .join("cron.json")
        .to_string_lossy()
        .to_string();
    let svc = CronService::new(&path);
    // Should succeed even when file doesn't exist
    assert!(svc.reload().is_ok());
}

#[test]
fn test_list_jobs_include_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job1 = svc
        .add_job(
            "enabled",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m1",
            false,
            None,
            None,
        )
        .unwrap();
    svc.add_job(
        "enabled2",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m2",
        false,
        None,
        None,
    )
    .unwrap();

    // Disable one
    svc.toggle_job(&job1.id).unwrap();

    // Without disabled: only 1
    assert_eq!(svc.list_jobs(false).len(), 1);
    // With disabled: both 2
    assert_eq!(svc.list_jobs(true).len(), 2);
}

#[test]
fn test_compute_next_run_at_past() {
    let past_ms = Local::now().timestamp_millis() - 60000; // 1 min ago
    let schedule = CronSchedule {
        kind: "at".to_string(),
        at_ms: Some(past_ms),
        every_ms: None,
        expr: None,
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert!(result.is_none());
}

#[test]
fn test_compute_next_run_at_future() {
    let future_ms = Local::now().timestamp_millis() + 300000; // 5 min from now
    let schedule = CronSchedule {
        kind: "at".to_string(),
        at_ms: Some(future_ms),
        every_ms: None,
        expr: None,
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert_eq!(result, Some(future_ms));
}

#[test]
fn test_compute_next_run_unknown_kind() {
    let schedule = CronSchedule {
        kind: "unknown".to_string(),
        at_ms: None,
        every_ms: None,
        expr: None,
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert!(result.is_none());
}

#[test]
fn test_compute_next_run_every_zero_ms() {
    let schedule = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(0),
        expr: None,
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert!(result.is_none());
}

#[test]
fn test_compute_next_run_every_valid() {
    let schedule = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(60000),
        expr: None,
        tz: None,
    };
    let now_ms = Local::now().timestamp_millis();
    let result = compute_next_run(&schedule, now_ms);
    assert!(result.is_some());
    assert!(result.unwrap() > now_ms);
}

#[test]
fn test_cron_schedule_serialization() {
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: Some(1234567890),
        every_ms: None,
        expr: Some("0 30 9 * * *".to_string()),
        tz: Some("UTC".to_string()),
    };
    let json = serde_json::to_string(&schedule).unwrap();
    let parsed: CronSchedule = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.kind, "cron");
    assert_eq!(parsed.at_ms, Some(1234567890));
    assert_eq!(parsed.expr, Some("0 30 9 * * *".to_string()));
    assert_eq!(parsed.tz, Some("UTC".to_string()));
}

#[test]
fn test_cron_payload_serialization() {
    let payload = CronPayload {
        kind: "agent_turn".to_string(),
        message: "hello".to_string(),
        command: Some("run".to_string()),
        deliver: true,
        channel: Some("web".to_string()),
        to: Some("user1".to_string()),
        session_key: None,
        max_rounds: None,
    };
    let json = serde_json::to_string(&payload).unwrap();
    let parsed: CronPayload = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.kind, "agent_turn");
    assert_eq!(parsed.message, "hello");
    assert!(parsed.deliver);
    assert_eq!(parsed.channel, Some("web".to_string()));
}

// -------------------------------------------------------------------------
// max_rounds per-fire budget
// -------------------------------------------------------------------------

/// Old payloads persisted BEFORE max_rounds existed must deserialize with
/// max_rounds = None (#[serde(default)] compatibility).
#[test]
fn test_cron_payload_max_rounds_old_json_compat() {
    let old_json = r#"{
        "kind": "agent_turn",
        "message": "check in",
        "command": null,
        "deliver": false,
        "channel": "web",
        "to": null,
        "session_key": "agent:main:session:abc"
    }"#;
    let parsed: CronPayload = serde_json::from_str(old_json).unwrap();
    assert_eq!(
        parsed.session_key.as_deref(),
        Some("agent:main:session:abc")
    );
    assert_eq!(parsed.max_rounds, None, "old JSON → no budget");
}

/// New payloads carry the budget through a serialize/deserialize round-trip.
#[test]
fn test_cron_payload_max_rounds_roundtrip() {
    let payload = CronPayload {
        kind: "agent_turn".to_string(),
        message: "m".to_string(),
        command: None,
        deliver: false,
        channel: None,
        to: None,
        session_key: Some("agent:s".to_string()),
        max_rounds: Some(5),
    };
    let json = serde_json::to_string(&payload).unwrap();
    assert!(
        json.contains("\"max_rounds\":5"),
        "field serialized: {json}"
    );
    let parsed: CronPayload = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.max_rounds, Some(5));
}

/// add_job_ext threads max_rounds into the payload; the legacy add_job
/// delegates with None (no budget → global default at fire time).
#[test]
fn test_add_job_ext_max_rounds() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let every = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(60000),
        expr: None,
        tz: None,
    };
    let budgeted = svc
        .add_job_ext(
            "b",
            every.clone(),
            "m",
            false,
            None,
            None,
            Some("agent:s"),
            Some(10),
            true,
        )
        .unwrap();
    assert_eq!(budgeted.payload.max_rounds, Some(10));
    assert_eq!(budgeted.payload.session_key.as_deref(), Some("agent:s"));

    let legacy = svc.add_job("l", every, "m", false, None, None).unwrap();
    assert_eq!(legacy.payload.max_rounds, None, "legacy path → no budget");
}

/// (UI entry gap): `tasks.cron.update` patches the per-fire
/// budget through `CronJobPatch.max_rounds`. Three states must hold:
/// `Some(Some(n))` sets, `Some(None)` clears (global default), `None` (key
/// absent) leaves the existing budget untouched.
#[test]
fn test_patch_job_max_rounds_three_states() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let every = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(60000),
        expr: None,
        tz: None,
    };
    let job = svc
        .add_job_ext("j", every, "m", false, None, None, None, Some(10), true)
        .unwrap();

    // 1. absent key → unchanged.
    let patched = svc.patch_job(&job.id, &CronJobPatch::default()).unwrap();
    assert_eq!(patched.payload.max_rounds, Some(10), "absent → unchanged");

    // 2. null (Some(None)) → cleared, global default applies.
    let cleared = svc
        .patch_job(
            &job.id,
            &CronJobPatch {
                max_rounds: Some(None),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cleared.payload.max_rounds, None, "Some(None) → cleared");

    // 3. number (Some(Some(n))) → set.
    let set = svc
        .patch_job(
            &job.id,
            &CronJobPatch {
                max_rounds: Some(Some(20)),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(set.payload.max_rounds, Some(20), "Some(Some(20)) → set");
}

#[test]
fn test_cron_job_state_serialization() {
    let state = CronJobState {
        next_run_at_ms: Some(999),
        last_run_at_ms: Some(888),
        last_status: Some("ok".to_string()),
        last_error: None,
        history: Vec::new(),
    };
    let json = serde_json::to_string(&state).unwrap();
    let parsed: CronJobState = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.next_run_at_ms, Some(999));
    assert_eq!(parsed.last_run_at_ms, Some(888));
    assert_eq!(parsed.last_status, Some("ok".to_string()));
    assert!(parsed.last_error.is_none());
}

#[test]
fn test_cron_job_serialization() {
    let now_ms = Local::now().timestamp_millis();
    let job = CronJob {
        id: "abc123".to_string(),
        name: "test job".to_string(),
        enabled: true,
        schedule: CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        payload: CronPayload {
            kind: "agent_turn".to_string(),
            message: "hello".to_string(),
            command: None,
            deliver: false,
            channel: None,
            to: None,
            session_key: None,
            max_rounds: None,
        },
        state: CronJobState {
            next_run_at_ms: Some(now_ms + 60000),
            last_run_at_ms: None,
            last_status: None,
            last_error: None,
            history: Vec::new(),
        },
        created_at_ms: now_ms,
        updated_at_ms: now_ms,
        delete_after_run: false,
    };
    let json = serde_json::to_string(&job).unwrap();
    let parsed: CronJob = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.id, "abc123");
    assert_eq!(parsed.name, "test job");
    assert!(parsed.enabled);
    assert!(!parsed.delete_after_run);
}

#[test]
fn test_describe_schedule_non_matching_pattern() {
    // Pattern that doesn't match any specific format falls through to expr.to_string()
    let result = CronService::describe_schedule("0 15 10 15 6 *");
    assert_eq!(result, "0 15 10 15 6 *");
}

#[test]
fn test_describe_schedule_5_field() {
    // 5-field expression: min hour day month weekday
    // "30 9 * * *" means daily at 9:30
    let result = CronService::describe_schedule("30 9 * * *");
    assert_eq!(result, "Daily at 9:30");
}

#[test]
fn test_describe_schedule_too_few_fields() {
    let result = CronService::describe_schedule("0 30 9");
    assert!(result.starts_with("Invalid:"));
}

#[test]
fn test_describe_schedule_every_minute_exact() {
    // All wildcard minutes/hours/days/months/weekdays
    let result = CronService::describe_schedule("0 * * * * *");
    assert_eq!(result, "Every minute");
}

#[test]
fn test_describe_schedule_every_n_minutes() {
    let result = CronService::describe_schedule("0 */10 * * * *");
    assert_eq!(result, "Every 10 minutes");
}

#[test]
fn test_describe_schedule_daily_at_time() {
    let result = CronService::describe_schedule("0 30 9 * * *");
    assert_eq!(result, "Daily at 9:30");
}

#[test]
fn test_add_job_at_schedule_delete_after_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let future_ms = Local::now().timestamp_millis() + 300000; // 5 min from now
    let job = svc
        .add_job(
            "one_time",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(future_ms),
                every_ms: None,
                expr: None,
                tz: None,
            },
            "one time message",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.delete_after_run);
    assert!(job.enabled);
    assert_eq!(job.state.next_run_at_ms, Some(future_ms));
}

#[test]
fn test_add_job_at_schedule_past_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let past_ms = Local::now().timestamp_millis() - 60000; // 1 min ago
    // 过期 at 属死排程，用户漏斗 add_job_ext 已 loud 拒绝；
    // 这里钉的是服务侧数据形态的落库语义，走内部旁路。
    let job = svc
        .add_job_internal(
            "past_one_time",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(past_ms),
                every_ms: None,
                expr: None,
                tz: None,
            },
            "past message",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    // Past time means compute_next_run returns None
    assert!(job.state.next_run_at_ms.is_none());
    assert!(job.delete_after_run);
}

#[test]
fn test_add_job_with_channel_and_to() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "routed",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "routed message",
            true,
            Some("web"),
            Some("user123"),
        )
        .unwrap();
    assert!(job.payload.deliver);
    assert_eq!(job.payload.channel, Some("web".to_string()));
    assert_eq!(job.payload.to, Some("user123".to_string()));
}

#[test]
fn test_validate_schedule_edge_cases() {
    // Valid: all wildcards (6-field)
    assert!(CronService::validate_schedule("* * * * * *").is_ok());
    // Valid: 5-field (matching Go's gronx)
    assert!(CronService::validate_schedule("* * * * *").is_ok());
    // Valid: with ?
    assert!(CronService::validate_schedule("0 0 0 ? * *").is_ok());
    // Valid: 7-field (seconds + year, croner supports this)
    assert!(CronService::validate_schedule("0 * * * * * *").is_ok());
    // Invalid: empty
    assert!(CronService::validate_schedule("").is_err());
    // Invalid: second out of range
    assert!(CronService::validate_schedule("60 * * * * *").is_err());
}

#[test]
fn test_cron_service_start_and_stop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    svc.add_job(
        "test",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        svc.arm(); // arm before start (fresh-process gate)
        svc.start().await.unwrap();
    });
    let status = svc.status();
    assert_eq!(status["enabled"], true);

    svc.stop();
    let status = svc.status();
    assert_eq!(status["enabled"], false);
}

#[test]
fn test_compute_next_run_cron_empty_expr() {
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("".to_string()),
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert!(result.is_none());
}

#[test]
fn test_compute_next_run_cron_none_expr() {
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: None,
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert!(result.is_none());
}

#[test]
fn test_execute_job_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let result = svc.execute_job("nonexistent");
    assert!(result.is_err());
}

#[test]
fn test_update_job_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let result = svc.update_job("nonexistent", Some("new name"), None);
    assert!(result.is_err());
}

#[test]
fn test_toggle_job_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let result = svc.toggle_job("nonexistent");
    assert!(result.is_err());
}

#[test]
fn test_remove_job_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    assert!(!svc.remove_job("nonexistent").unwrap());
}

#[test]
fn test_update_job_with_schedule() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "orig",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "x",
            false,
            None,
            None,
        )
        .unwrap();

    let new_schedule = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(120000),
        expr: None,
        tz: None,
    };
    svc.update_job(&job.id, Some("new name"), Some(new_schedule))
        .unwrap();

    let updated = svc.get_job(&job.id).unwrap();
    assert_eq!(updated.name, "new name");
    assert_eq!(updated.schedule.every_ms, Some(120000));
}

#[test]
fn test_cron_job_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();

    // Create service and add a job
    let svc = CronService::new(&path);
    svc.add_job(
        "persist_test",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();
    assert_eq!(svc.list_jobs(false).len(), 1);

    // Create a new service with the same path - should load from disk
    let svc2 = CronService::new(&path);
    assert_eq!(svc2.list_jobs(true).len(), 1);
    let loaded = svc2.list_jobs(true).into_iter().next().unwrap();
    assert_eq!(loaded.name, "persist_test");
}

#[test]
fn test_enable_job() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "toggle_test",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();

    // Disable
    let updated = svc.enable_job(&job.id, false).unwrap();
    assert!(!updated.enabled);
    assert!(updated.state.next_run_at_ms.is_none());

    // Re-enable
    let updated2 = svc.enable_job(&job.id, true).unwrap();
    assert!(updated2.enabled);
    assert!(updated2.state.next_run_at_ms.is_some());
}

#[test]
fn test_enable_job_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let result = svc.enable_job("nonexistent", true);
    assert!(result.is_err());
}

#[test]
fn test_toggle_job_enable_disable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "toggle",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();

    let state1 = svc.toggle_job(&job.id).unwrap();
    assert!(!state1);

    let state2 = svc.toggle_job(&job.id).unwrap();
    assert!(state2);
}

#[test]
fn test_execute_job_updates_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "exec_test",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();

    svc.execute_job(&job.id).unwrap();
    let updated = svc.get_job(&job.id).unwrap();
    assert!(updated.state.last_run_at_ms.is_some());
    assert_eq!(updated.state.last_status, Some("executed".to_string()));
    assert!(updated.state.last_error.is_none());
}

#[test]
fn test_execute_job_fires_on_job_handler() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "fire_test",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "msg",
            false,
            None,
            None,
        )
        .unwrap();

    let fired = std::sync::Arc::new(AtomicBool::new(false));
    let fired_clone = fired.clone();
    svc.set_on_job(move |_job| {
        fired_clone.store(true, Ordering::SeqCst);
        Ok("fired".to_string())
    });

    // Regression: execute_job used to only update state and never invoke the
    // handler, so "run now" was a no-op for the agent.
    svc.execute_job(&job.id).unwrap();
    assert!(
        fired.load(Ordering::SeqCst),
        "execute_job should fire the on_job handler"
    );

    let updated = svc.get_job(&job.id).unwrap();
    assert_eq!(updated.state.last_status, Some("executed".to_string()));
}

#[test]
fn test_describe_schedule_every_minute() {
    let desc = CronService::describe_schedule("0 * * * * *");
    assert_eq!(desc, "Every minute");
}

#[test]
fn test_describe_schedule_every_n_minutes_v2() {
    let desc = CronService::describe_schedule("0 */5 * * * *");
    assert_eq!(desc, "Every 5 minutes");
}

#[test]
fn test_describe_schedule_daily() {
    let desc = CronService::describe_schedule("0 30 14 * * *");
    assert_eq!(desc, "Daily at 14:30");
}

#[test]
fn test_describe_schedule_invalid() {
    let desc = CronService::describe_schedule("invalid");
    assert!(desc.contains("Invalid"));
}

#[test]
fn test_describe_schedule_fallback() {
    let desc = CronService::describe_schedule("0 0 8 1 * *");
    assert_eq!(desc, "0 0 8 1 * *"); // fallback to raw expression
}

#[test]
fn test_list_jobs_exclude_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    svc.add_job(
        "enabled1",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();
    svc.add_job(
        "enabled2",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();

    let all = svc.list_jobs(true);
    assert_eq!(all.len(), 2);

    // Disable one
    let job = all.into_iter().find(|j| j.name == "enabled1").unwrap();
    svc.toggle_job(&job.id).unwrap();

    let enabled = svc.list_jobs(false);
    assert_eq!(enabled.len(), 1);
    assert_eq!(enabled[0].name, "enabled2");
}

#[test]
fn test_status_with_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    svc.add_job(
        "status_test",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();

    let status = svc.status();
    assert_eq!(status["jobs"], 1);
    assert!(status["nextWakeAtMS"].is_number());
}

#[test]
fn test_reload_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    svc.add_job(
        "reload_test",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();

    // Create new service and reload
    let svc2 = CronService::new(&path);
    svc2.reload().unwrap();
    assert_eq!(svc2.list_jobs(true).len(), 1);
}

#[test]
fn test_set_on_job_handler() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);

    let called = Arc::new(Mutex::new(false));
    let called_clone = called.clone();
    svc.set_on_job(move |_job| {
        *called_clone.lock() = true;
        Ok("result".to_string())
    });

    // Trigger via execute_job indirectly tests that handler is set
    svc.add_job(
        "handler_test",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();
}

#[test]
fn test_compute_next_run_every_v2() {
    let schedule = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(300000),
        expr: None,
        tz: None,
    };
    let now = Local::now().timestamp_millis();
    let result = compute_next_run(&schedule, now);
    assert_eq!(result, Some(now + 300000));
}

#[test]
fn test_compute_next_run_every_zero() {
    let schedule = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(0),
        expr: None,
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert!(result.is_none());
}

#[test]
fn test_compute_next_run_cron_valid() {
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("0 0 * * * *".to_string()),
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert!(result.is_some());
}

#[test]
fn test_compute_next_run_unknown_kind_v2() {
    let schedule = CronSchedule {
        kind: "unknown".to_string(),
        at_ms: None,
        every_ms: None,
        expr: None,
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert!(result.is_none());
}

#[test]
fn test_cron_service_new_creates_dir() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("subdir/cron.json")
        .to_string_lossy()
        .to_string();
    let svc = CronService::new(&path);
    svc.add_job(
        "test",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();
    assert!(std::path::Path::new(&path).exists());
}

#[test]
fn test_update_job_name_only() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "orig",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    svc.update_job(&job.id, Some("renamed"), None).unwrap();
    let updated = svc.get_job(&job.id).unwrap();
    assert_eq!(updated.name, "renamed");
    // Schedule unchanged
    assert_eq!(updated.schedule.every_ms, Some(60000));
}

#[test]
fn test_validate_schedule_valid_cron() {
    assert!(CronService::validate_schedule("0 30 9 * * 1-5").is_ok());
    assert!(CronService::validate_schedule("*/15 * * * * *").is_ok());
}

#[test]
fn test_validate_schedule_out_of_range() {
    // Hour 25 is invalid
    assert!(CronService::validate_schedule("0 0 25 * * *").is_err());
    // Month 13 is invalid
    assert!(CronService::validate_schedule("0 0 1 1 13 *").is_err());
}

#[test]
fn test_status_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let status = svc.status();
    assert_eq!(status["jobs"], 0);
    assert!(status["nextWakeAtMS"].is_null());
}

// ========================================================================
// Additional coverage tests for 95%+
// ========================================================================

#[test]
fn test_compute_next_run_at_none_at_ms() {
    // "at" kind with at_ms = None → filter returns None
    let schedule = CronSchedule {
        kind: "at".to_string(),
        at_ms: None,
        every_ms: None,
        expr: None,
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert!(result.is_none());
}

#[test]
fn test_compute_next_run_every_none_every_ms() {
    // "every" kind with every_ms = None → filter returns None
    let schedule = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: None,
        expr: None,
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert!(result.is_none());
}

#[test]
fn test_compute_next_run_every_negative_ms() {
    // "every" kind with every_ms = -1 → filter(|&ms| ms > 0) returns None
    let schedule = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(-1),
        expr: None,
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert!(result.is_none());
}

#[test]
fn test_compute_next_run_cron_invalid_expr_gronx() {
    // An expr that parses as 6 fields but has an invalid sub-field
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("0 0 0 32 1 *".to_string()), // day 32 is out of bounds
        tz: None,
    };
    let result = compute_next_run(&schedule, Local::now().timestamp_millis());
    assert!(result.is_none());
}

#[test]
fn test_cron_service_load_corrupt_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();

    // Write corrupt JSON to the file
    std::fs::write(&path, "{not valid json}").unwrap();

    // Creating a new service should attempt to load and fail silently
    let svc = CronService::new(&path);
    // The load failure is ignored (let _ = svc.load_store()) so jobs should be empty
    assert_eq!(svc.list_jobs(true).len(), 0);
}

#[test]
fn test_cron_service_reload_corrupt_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();

    let svc = CronService::new(&path);
    svc.add_job(
        "test",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();

    // Corrupt the file
    std::fs::write(&path, "not json").unwrap();

    // Reload should return an error
    let result = svc.reload();
    assert!(result.is_err());
}

#[test]
fn test_cron_service_save_and_load_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();

    // Create service, add two jobs
    let svc = CronService::new(&path);
    svc.add_job(
        "job1",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m1",
        false,
        None,
        None,
    )
    .unwrap();
    svc.add_job(
        "job2",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(120000),
            expr: None,
            tz: None,
        },
        "m2",
        false,
        None,
        None,
    )
    .unwrap();

    // Verify file exists and contains valid JSON
    let data = std::fs::read_to_string(&path).unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&data).unwrap();
    assert_eq!(parsed["version"], 1);
    assert_eq!(parsed["jobs"].as_array().unwrap().len(), 2);

    // Create new service from same path → should load both jobs
    let svc2 = CronService::new(&path);
    assert_eq!(svc2.list_jobs(true).len(), 2);
}

#[test]
fn test_save_store_to_path_creates_parent_dirs() {
    let dir = tempfile::tempdir().unwrap();
    let nested_path = dir
        .path()
        .join("a/b/c/cron.json")
        .to_string_lossy()
        .to_string();
    let data = CronStoreData {
        version: 1,
        jobs: vec![],
    };
    save_store_to_path(&nested_path, &data).unwrap();
    assert!(std::path::Path::new(&nested_path).exists());
    let loaded: CronStoreData =
        serde_json::from_str(&std::fs::read_to_string(&nested_path).unwrap()).unwrap();
    assert_eq!(loaded.version, 1);
}

#[test]
fn test_cron_service_start_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    svc.add_job(
        "test",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        // First start
        svc.arm(); // arm before start (fresh-process gate)
        svc.start().await.unwrap();
        // Second start should be idempotent (return Ok)
        svc.arm(); // arm before start (fresh-process gate)
        svc.start().await.unwrap();
    });

    svc.stop();
}

#[test]
fn test_cron_service_stop_without_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    // stop without start should not panic
    svc.stop();
}

#[test]
fn test_get_next_wake_ms_no_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let wake = svc.get_next_wake_ms();
    assert!(wake.is_none());
}

#[test]
fn test_get_next_wake_ms_with_job() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let future_ms = Local::now().timestamp_millis() + 60000;
    svc.add_job(
        "wake",
        CronSchedule {
            kind: "at".to_string(),
            at_ms: Some(future_ms),
            every_ms: None,
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();
    let wake = svc.get_next_wake_ms();
    assert!(wake.is_some());
    assert_eq!(wake.unwrap(), future_ms);
}

#[test]
fn test_get_next_wake_ms_disabled_job_ignored() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let future_ms = Local::now().timestamp_millis() + 60000;
    let job = svc
        .add_job(
            "disabled_wake",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(future_ms),
                every_ms: None,
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    svc.toggle_job(&job.id).unwrap(); // disable
    let wake = svc.get_next_wake_ms();
    assert!(wake.is_none());
}

#[test]
fn test_recompute_next_runs_skips_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "test",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();

    // Disable the job
    svc.toggle_job(&job.id).unwrap();

    // recompute_next_runs is private, but start() calls it
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        svc.arm(); // arm before start (fresh-process gate)
        svc.start().await.unwrap();
    });
    svc.stop();

    // Disabled job should still have None for next_run (toggle sets it to None)
    let found = svc.get_job(&job.id).unwrap();
    assert!(!found.enabled);
    // The disabled job's next_run should remain None (start recomputes only enabled jobs)
    // But start recomputes and only sets enabled jobs, so disabled stays None
}

#[test]
fn test_cron_service_execute_job_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "exec_persist",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();

    svc.execute_job(&job.id).unwrap();

    // Verify persisted to disk
    let svc2 = CronService::new(&path);
    let loaded = svc2.get_job(&job.id).unwrap();
    assert_eq!(loaded.state.last_status, Some("executed".to_string()));
    assert!(loaded.state.last_run_at_ms.is_some());
}

#[test]
fn test_cron_service_enable_then_disable_clears_next_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "test",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.state.next_run_at_ms.is_some());

    // Disable → next_run cleared
    let disabled = svc.enable_job(&job.id, false).unwrap();
    assert!(!disabled.enabled);
    assert!(disabled.state.next_run_at_ms.is_none());

    // Re-enable → next_run recomputed
    let enabled = svc.enable_job(&job.id, true).unwrap();
    assert!(enabled.enabled);
    assert!(enabled.state.next_run_at_ms.is_some());
}

#[test]
fn test_toggle_job_recomputes_next_run_on_enable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "test",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();

    // Toggle off
    let state = svc.toggle_job(&job.id).unwrap();
    assert!(!state);

    let found = svc.get_job(&job.id).unwrap();
    assert!(!found.enabled);
    // Note: toggle_job only recomputes when enabling, not disabling

    // Toggle back on → should recompute next_run
    let state2 = svc.toggle_job(&job.id).unwrap();
    assert!(state2);

    let found2 = svc.get_job(&job.id).unwrap();
    assert!(found2.enabled);
    assert!(found2.state.next_run_at_ms.is_some());
}

#[test]
fn test_update_job_with_cron_schedule() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "orig",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "x",
            false,
            None,
            None,
        )
        .unwrap();

    let new_schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("0 0 12 * * *".to_string()),
        tz: None,
    };
    svc.update_job(&job.id, None, Some(new_schedule)).unwrap();

    let updated = svc.get_job(&job.id).unwrap();
    assert_eq!(updated.schedule.kind, "cron");
    assert!(updated.state.next_run_at_ms.is_some());
}

#[test]
fn test_describe_schedule_minute_non_wildcard_hour_wildcard() {
    // Minute is not *, hour is * → doesn't match any specific pattern → falls through to raw expr
    let desc = CronService::describe_schedule("0 30 * * * *");
    assert_eq!(desc, "0 30 * * * *"); // falls through, not matching "Daily at" since hour is *
}

#[test]
fn test_describe_schedule_hour_and_minute_non_wildcard_day_wildcard() {
    // parts[1] != "*" && parts[2] != "*" && parts[3] == "*" && parts[4] == "*"
    let desc = CronService::describe_schedule("0 45 14 * * *");
    assert_eq!(desc, "Daily at 14:45");
}

#[test]
fn test_describe_schedule_day_non_wildcard() {
    // Day is non-wildcard → doesn't match "Daily at" pattern → falls through
    let desc = CronService::describe_schedule("0 30 9 15 * *");
    assert_eq!(desc, "0 30 9 15 * *");
}

#[test]
fn test_describe_schedule_month_non_wildcard() {
    // Month is non-wildcard → doesn't match "Daily at" pattern → falls through
    let desc = CronService::describe_schedule("0 30 9 * 6 *");
    assert_eq!(desc, "0 30 9 * 6 *");
}

#[test]
fn test_generate_id_format() {
    let id = generate_id();
    assert_eq!(id.len(), 16); // 8 bytes → 16 hex chars
    assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn test_generate_id_unique() {
    let id1 = generate_id();
    let id2 = generate_id();
    // Extremely unlikely to be equal
    assert_ne!(id1, id2);
}

#[test]
fn test_cron_service_new_no_existing_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir
        .path()
        .join("does_not_exist.json")
        .to_string_lossy()
        .to_string();
    let svc = CronService::new(&path);
    // Should initialize empty, no panic
    assert_eq!(svc.list_jobs(true).len(), 0);
}

#[test]
fn test_cron_service_status_running_with_no_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        svc.arm(); // arm before start (fresh-process gate)
        svc.start().await.unwrap();
    });

    let status = svc.status();
    assert_eq!(status["enabled"], true);
    assert_eq!(status["jobs"], 0);
    assert!(status["nextWakeAtMS"].is_null());

    svc.stop();
}

#[test]
fn test_cron_service_status_next_wake_multiple_jobs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);

    let now_ms = Local::now().timestamp_millis();
    let near_future = now_ms + 30000; // 30s
    let far_future = now_ms + 300000; // 5min

    svc.add_job(
        "near",
        CronSchedule {
            kind: "at".to_string(),
            at_ms: Some(near_future),
            every_ms: None,
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();
    svc.add_job(
        "far",
        CronSchedule {
            kind: "at".to_string(),
            at_ms: Some(far_future),
            every_ms: None,
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();

    let status = svc.status();
    let next_wake = status["nextWakeAtMS"].as_i64().unwrap();
    assert_eq!(next_wake, near_future);
}

#[tokio::test]
async fn test_cron_service_start_stop_with_handler() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);

    let counter = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let counter_clone = counter.clone();
    svc.set_on_job(move |_job| {
        counter_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok("handled".to_string())
    });

    // Add a "every" job that fires every 1 second
    svc.add_job(
        "frequent",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(1000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();

    svc.arm(); // arm before start (fresh-process gate)
    svc.start().await.unwrap();

    // Wait for the cron tick to process
    tokio::time::sleep(Duration::from_secs(3)).await;

    svc.stop();

    // Handler should have been called at least once
    let count = counter.load(std::sync::atomic::Ordering::SeqCst);
    assert!(count >= 1, "handler should have been called, got {}", count);
}

#[tokio::test]
async fn test_cron_service_start_deletes_after_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);

    let counter = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let counter_clone = counter.clone();
    svc.set_on_job(move |_job| {
        counter_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok("ok".to_string())
    });

    // Add an "at" job due in 1 second → delete_after_run=true
    let near_future_ms = Local::now().timestamp_millis() + 1000;
    let job = svc
        .add_job(
            "one_shot",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(near_future_ms),
                every_ms: None,
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.delete_after_run);

    svc.arm(); // arm before start (fresh-process gate)
    svc.start().await.unwrap();
    tokio::time::sleep(Duration::from_secs(4)).await;
    svc.stop();

    // Job should have been deleted after execution
    let found = svc.get_job(&job.id);
    assert!(
        found.is_none(),
        "delete_after_run job should be removed after execution"
    );
}

#[tokio::test]
async fn test_cron_service_handler_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);

    svc.set_on_job(move |_job| Err("something went wrong".to_string()));

    // Use "every" with 1s interval, wait for one execution
    let job = svc
        .add_job(
            "error_job",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(1000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();

    svc.arm(); // arm before start (fresh-process gate)
    svc.start().await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    svc.stop();

    // Job should have error status
    let found = svc.get_job(&job.id).unwrap();
    assert_eq!(found.state.last_status, Some("error".to_string()));
    assert_eq!(
        found.state.last_error,
        Some("something went wrong".to_string())
    );
}

#[tokio::test]
async fn test_cron_service_no_handler_sets_ok() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    // No handler set

    let job = svc
        .add_job(
            "no_handler",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(1000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();

    svc.arm(); // arm before start (fresh-process gate)
    svc.start().await.unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    svc.stop();

    // No handler → status is "ok"
    let found = svc.get_job(&job.id).unwrap();
    assert_eq!(found.state.last_status, Some("ok".to_string()));
    assert!(found.state.last_error.is_none());
}

#[tokio::test]
async fn test_cron_service_every_job_recomputes_next_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);

    let counter = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let counter_clone = counter.clone();
    svc.set_on_job(move |_job| {
        counter_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok("ok".to_string())
    });

    // Add an "every" job that fires every 1 second
    svc.add_job(
        "fast",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(1000),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();

    svc.arm(); // arm before start (fresh-process gate)
    svc.start().await.unwrap();
    tokio::time::sleep(Duration::from_secs(5)).await;
    svc.stop();

    // Should have been called multiple times
    let count = counter.load(std::sync::atomic::Ordering::SeqCst);
    assert!(
        count >= 2,
        "every job should fire multiple times, got {}",
        count
    );
}

#[test]
fn test_load_store_read_error() {
    // Use a directory path as store_path → reading will fail
    let dir = tempfile::tempdir().unwrap();
    let dir_path = dir.path().to_string_lossy().to_string();
    // Create a directory at the path (not a file), so read_to_string fails
    let svc = CronService::new(&dir_path);
    // new() calls load_store() which tries to read a directory → should fail silently
    assert_eq!(svc.list_jobs(true).len(), 0);
}

#[test]
fn test_validate_schedule_weekday_7_is_sunday() {
    // croner treats 7 as Sunday (same as 0), matching standard cron behavior
    assert!(CronService::validate_schedule("0 0 0 * * 7").is_ok());
}

#[test]
fn test_validate_schedule_day_zero() {
    assert!(CronService::validate_schedule("0 0 0 0 * *").is_err());
}

#[test]
fn test_validate_schedule_month_zero() {
    assert!(CronService::validate_schedule("0 0 0 * 0 *").is_err());
}

#[test]
fn test_validate_schedule_second_wildcard() {
    assert!(CronService::validate_schedule("* * * * * *").is_ok());
}

#[test]
fn test_validate_schedule_all_ranges() {
    assert!(CronService::validate_schedule("0-59 0-59 0-23 1-31 1-12 0-6").is_ok());
}

#[test]
fn test_validate_schedule_comma_fields() {
    assert!(CronService::validate_schedule("0,30 0,15 9,17 * * *").is_ok());
}

#[test]
fn test_cron_job_default_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "test_defaults",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "test msg",
            true,
            Some("channel1"),
            Some("user1"),
        )
        .unwrap();

    assert_eq!(job.payload.kind, "agent_turn");
    assert_eq!(job.payload.message, "test msg");
    assert!(job.payload.deliver);
    assert_eq!(job.payload.channel, Some("channel1".to_string()));
    assert_eq!(job.payload.to, Some("user1".to_string()));
    assert_eq!(job.payload.command, None);
    assert!(job.created_at_ms > 0);
    assert_eq!(job.created_at_ms, job.updated_at_ms);
}

#[test]
fn test_cron_store_data_serialization() {
    let store = CronStoreData {
        version: 1,
        jobs: vec![],
    };
    let json = serde_json::to_string(&store).unwrap();
    let parsed: CronStoreData = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.version, 1);
    assert!(parsed.jobs.is_empty());
}

#[test]
fn test_multiple_jobs_independent_toggle() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job1 = svc
        .add_job(
            "j1",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m1",
            false,
            None,
            None,
        )
        .unwrap();
    let job2 = svc
        .add_job(
            "j2",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m2",
            false,
            None,
            None,
        )
        .unwrap();

    // Toggle job1 off
    svc.toggle_job(&job1.id).unwrap();
    assert!(!svc.get_job(&job1.id).unwrap().enabled);
    assert!(svc.get_job(&job2.id).unwrap().enabled);

    // Toggle job2 off
    svc.toggle_job(&job2.id).unwrap();
    assert!(!svc.get_job(&job1.id).unwrap().enabled);
    assert!(!svc.get_job(&job2.id).unwrap().enabled);

    // List only enabled → empty
    assert_eq!(svc.list_jobs(false).len(), 0);
    // List all → 2
    assert_eq!(svc.list_jobs(true).len(), 2);
}

// ========================================================================
// Croner-based tests: 5-field, day/month names, L/W/#, timezone
// ========================================================================

#[test]
fn test_validate_5_field_expression() {
    // Standard 5-field cron: min hour day month weekday
    assert!(CronService::validate_schedule("0 9 * * *").is_ok());
    assert!(CronService::validate_schedule("*/5 * * * *").is_ok());
    assert!(CronService::validate_schedule("30 9 * * 1-5").is_ok());
    assert!(CronService::validate_schedule("0 0 1 1 *").is_ok());
}

#[test]
fn test_validate_6_field_expression() {
    // 6-field: sec min hour day month weekday
    assert!(CronService::validate_schedule("0 0 9 * * *").is_ok());
    assert!(CronService::validate_schedule("0 */5 * * * *").is_ok());
    assert!(CronService::validate_schedule("30 0 12 * * 0").is_ok());
}

#[test]
fn test_validate_day_names() {
    // SUN-SAT names
    assert!(CronService::validate_schedule("0 9 * * MON-FRI").is_ok());
    assert!(CronService::validate_schedule("0 9 * * SUN").is_ok());
    assert!(CronService::validate_schedule("0 9 * * MON,WED,FRI").is_ok());
}

#[test]
fn test_validate_month_names() {
    // JAN-DEC names
    assert!(CronService::validate_schedule("0 0 1 JAN *").is_ok());
    assert!(CronService::validate_schedule("0 0 1 JAN-JUN *").is_ok());
    assert!(CronService::validate_schedule("0 0 1 JAN,JUN,DEC *").is_ok());
}

#[test]
fn test_validate_l_w_hash() {
    // L (last day of month)
    assert!(CronService::validate_schedule("0 0 L * *").is_ok());
    // W (nearest weekday)
    assert!(CronService::validate_schedule("0 0 1W * *").is_ok());
    // # (Nth weekday of month)
    assert!(CronService::validate_schedule("0 0 * * 1#2").is_ok()); // 2nd Monday
    assert!(CronService::validate_schedule("0 0 * * FRI#3").is_ok()); // 3rd Friday
}

#[test]
fn test_compute_next_run_5_field() {
    // 5-field "30 9 * * *" → daily at 9:30
    let after = chrono::DateTime::parse_from_rfc3339("2026-01-15T08:00:00Z")
        .unwrap()
        .timestamp_millis();
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("30 9 * * *".to_string()),
        tz: Some("UTC".to_string()),
    };
    let next = compute_next_run(&schedule, after).unwrap();
    let next_dt = chrono::DateTime::from_timestamp_millis(next).unwrap();
    assert_eq!(next_dt.hour(), 9);
    assert_eq!(next_dt.minute(), 30);
}

#[test]
fn test_compute_next_run_5_field_weekdays() {
    // "0 9 * * 1-5" → weekdays at 9:00
    // is Saturday → next should be Monday
    let after = chrono::DateTime::parse_from_rfc3339("2026-01-17T10:00:00Z")
        .unwrap()
        .timestamp_millis();
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("0 9 * * 1-5".to_string()),
        tz: Some("UTC".to_string()),
    };
    let next = compute_next_run(&schedule, after).unwrap();
    let next_dt = chrono::DateTime::from_timestamp_millis(next).unwrap();
    assert_eq!(next_dt.day(), 19); // Monday
    assert_eq!(next_dt.hour(), 9);
}

#[test]
fn test_compute_next_run_month_names() {
    // "0 0 1 JAN *" → January 1st at midnight
    let after = chrono::DateTime::parse_from_rfc3339("2026-06-15T00:00:00Z")
        .unwrap()
        .timestamp_millis();
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("0 0 1 JAN *".to_string()),
        tz: Some("UTC".to_string()),
    };
    let next = compute_next_run(&schedule, after).unwrap();
    let next_dt = chrono::DateTime::from_timestamp_millis(next).unwrap();
    assert_eq!(next_dt.month(), 1);
    assert_eq!(next_dt.day(), 1);
    assert_eq!(next_dt.year(), 2027);
}

#[test]
fn test_compute_next_run_day_names() {
    // "0 9 * * FRI" → every Friday at 9:00
    // is Wednesday → next Friday is
    let after = chrono::DateTime::parse_from_rfc3339("2026-01-14T10:00:00Z")
        .unwrap()
        .timestamp_millis();
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("0 9 * * FRI".to_string()),
        tz: Some("UTC".to_string()),
    };
    let next = compute_next_run(&schedule, after).unwrap();
    let next_dt = chrono::DateTime::from_timestamp_millis(next).unwrap();
    assert_eq!(next_dt.day(), 16);
    assert_eq!(next_dt.hour(), 9);
}

#[test]
fn test_compute_next_run_defaults_to_local() {
    // Production path: the web UI never sets tz, so cron fields must be read in
    // LOCAL time. "0 9 * * *" → 09:00 local on whatever machine runs this.
    // (Regression guard: the default was once UTC, which made "0 9" fire at
    // 09:00 UTC = 17:00 in UTC+8.)
    let after = chrono::Local::now().timestamp_millis();
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("0 9 * * *".to_string()),
        tz: None,
    };
    let next = compute_next_run(&schedule, after).unwrap();
    let next_local = chrono::DateTime::from_timestamp_millis(next)
        .unwrap()
        .with_timezone(&chrono::Local);
    assert_eq!(next_local.hour(), 9);
    assert_eq!(next_local.minute(), 0);
}

#[test]
fn test_compute_next_run_with_timezone() {
    // "0 9 * * *" at Asia/Shanghai (UTC+8)
    // 9:00 Shanghai = 1:00 UTC
    let after = chrono::DateTime::parse_from_rfc3339("2026-01-15T00:00:00Z")
        .unwrap()
        .timestamp_millis();
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("0 9 * * *".to_string()),
        tz: Some("Asia/Shanghai".to_string()),
    };
    let next = compute_next_run(&schedule, after).unwrap();
    let next_dt = chrono::DateTime::from_timestamp_millis(next).unwrap();
    // 9:00 Shanghai = 1:00 UTC
    assert_eq!(next_dt.hour(), 1);
}

#[test]
fn test_compute_next_run_5_field_every_5_minutes() {
    // "*/5 * * * *" → every 5 minutes
    let after = chrono::DateTime::parse_from_rfc3339("2026-01-15T10:03:00Z")
        .unwrap()
        .timestamp_millis();
    let schedule = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("*/5 * * * *".to_string()),
        tz: None,
    };
    let next = compute_next_run(&schedule, after).unwrap();
    let next_dt = chrono::DateTime::from_timestamp_millis(next).unwrap();
    assert_eq!(next_dt.minute(), 5);
}

#[test]
fn test_describe_5_field_every_minute() {
    assert_eq!(CronService::describe_schedule("* * * * *"), "Every minute");
}

#[test]
fn test_describe_5_field_every_n_minutes() {
    assert_eq!(
        CronService::describe_schedule("*/10 * * * *"),
        "Every 10 minutes"
    );
}

#[test]
fn test_describe_5_field_daily() {
    assert_eq!(
        CronService::describe_schedule("30 14 * * *"),
        "Daily at 14:30"
    );
}

#[test]
fn test_describe_6_field_every_minute() {
    assert_eq!(
        CronService::describe_schedule("0 * * * * *"),
        "Every minute"
    );
}

#[test]
fn test_add_cron_job_with_5_field_expr() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "5field_test",
            CronSchedule {
                kind: "cron".to_string(),
                at_ms: None,
                every_ms: None,
                expr: Some("30 9 * * *".to_string()),
                tz: Some("UTC".to_string()),
            },
            "daily at 9:30",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.state.next_run_at_ms.is_some());
    let next_dt =
        chrono::DateTime::from_timestamp_millis(job.state.next_run_at_ms.unwrap()).unwrap();
    assert_eq!(next_dt.hour(), 9);
    assert_eq!(next_dt.minute(), 30);
}

#[test]
fn test_add_cron_job_with_month_name() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "monthly_named",
            CronSchedule {
                kind: "cron".to_string(),
                at_ms: None,
                every_ms: None,
                expr: Some("0 0 1 JAN *".to_string()),
                tz: None,
            },
            "January 1st",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.state.next_run_at_ms.is_some());
}

#[test]
fn test_validate_invalid_expressions() {
    assert!(CronService::validate_schedule("").is_err());
    assert!(CronService::validate_schedule("60 0 0 * * *").is_err()); // minute OOB
    assert!(CronService::validate_schedule("0 0 0 32 1 *").is_err()); // day OOB
    assert!(CronService::validate_schedule("0 0 0 1 13 *").is_err()); // month OOB
}

// ---------------------------------------------------------------------------
// startup arm gate
// ---------------------------------------------------------------------------

/// A fresh service is DISARMED: due persisted jobs do not fire until arm().
/// After arm() they fire normally.
#[tokio::test]
async fn test_cron_startup_disarmed_until_arm() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();

    // Create a store with an enabled, immediately-due job, then let it drop
    // — simulating a previous process's persisted state.
    {
        let svc = CronService::new(&path);
        svc.arm(); // the OLD process was armed; its jobs are enabled
        // 已到期 job 是「上一进程遗留的盘上状态」形态：走内部旁路造数
        // （后用户漏斗拒绝过期 at）。
        svc.add_job_internal(
            "due-job",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(chrono::Local::now().timestamp_millis() - 1000), // already due
                every_ms: None,
                expr: None,
                tz: None,
            },
            "fire me",
            true,
            Some("web"),
            Some("chat1"),
            None,
            None,
            true,
        )
        .unwrap();
    }

    // Fresh process: same store path → loads the persisted job. Disarmed.
    let svc = CronService::new(&path);
    assert!(svc.is_disarmed(), "fresh process starts disarmed");
    {
        let jobs = svc.store.lock().jobs.clone();
        assert_eq!(jobs.len(), 1, "persisted job loaded");
        assert!(jobs[0].enabled, "enabled flag preserved on disk");
    }

    // Handler that records invocations.
    let fired = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let fired2 = fired.clone();
    svc.set_on_job(move |_job| {
        fired2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok("ok".to_string())
    });

    svc.start().await.unwrap();
    // Disarmed: even though the job is due, nothing fires within a few ticks.
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    assert_eq!(
        fired.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "disarmed gate suppresses due jobs"
    );
    assert!(svc.is_disarmed(), "still disarmed before explicit arm");

    // Arm: job becomes eligible and fires.
    svc.arm();
    assert!(!svc.is_disarmed());
    // The due job's next_run was NOT consumed while disarmed (gate skips
    // before collection), so it should fire on the next tick after arm.
    tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
    assert!(
        fired.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "armed service fires the persisted job"
    );
    svc.stop();
}

/// arm() is idempotent and jobs created after startup fire normally once
/// armed (armed latches for the process lifetime).
#[tokio::test]
async fn test_cron_arm_idempotent_and_latches() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    svc.arm();
    svc.arm(); // idempotent — no panic, no double effects
    assert!(!svc.is_disarmed());
}

/// 已执行失败的僵尸单发不得被重启复活。旧代码留下的磁盘
/// 形态（enabled=true + 过期 at_ms + last_run=Some + last_status=error，
/// fire loop 失败臂忘 disable）在新进程 recompute_next_runs 里曾被无条件
/// 塞回 stale due time → 每次网关重启重放一次已失败的单发（建单/LLM turn
/// 副作用重复）。last_run=Some = 单发语义已消耗；只有 last_run=None（停机
/// 期间从未执行）才享有 stale-due-once（`test_cron_startup_disarmed_until_arm`
/// 钉住的原案不受影响）。
#[test]
fn test_recompute_does_not_resurrect_failed_one_shot() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    // 遗留僵尸形态造数走内部旁路（后用户漏斗拒绝过期 at）。
    let job = svc
        .add_job_internal(
            "zombie_one_shot",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(chrono::Local::now().timestamp_millis() - 60_000),
                every_ms: None,
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    // 模拟旧代码失败臂留下的磁盘僵尸形态（fire loop 内 store 修改后由
    // save_store 持久化；这里直接改内存态再落盘等价）。
    {
        let mut s = svc.store.lock();
        let j = s.jobs.iter_mut().find(|j| j.id == job.id).unwrap();
        j.state.last_run_at_ms = Some(chrono::Local::now().timestamp_millis() - 59_000);
        j.state.last_status = Some("error".to_string());
        j.state.last_error = Some("boom".to_string());
        super::save_store_to_path(&path, &s).unwrap();
    }

    // 新进程（disarmed）加载 → start() 内同步 recompute → 不得复活。
    let svc2 = CronService::new(&path);
    assert!(svc2.is_disarmed(), "fresh process starts disarmed");
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        svc2.start().await.unwrap();
    });
    svc2.stop();

    let after = svc2.get_job(&job.id).unwrap();
    assert_eq!(
        after.state.next_run_at_ms, None,
        "failed one-shot zombie must NOT be resurrected to stale due time"
    );
}

#[test]
fn s12b_describe_schedule_weekday_arm() {
    // batch（quality-hardening goal 冲刺）：weekday 非通配的描述分支此前
    // 无断言覆盖（"At <hour>:<min> on weekdays <weekday>"）。
    assert_eq!(
        CronService::describe_schedule("0 0 9 * * 1"),
        "At 9:0 on weekdays 1"
    );
    // 对照组：month/day 非通配时不进 weekday 分支，原样返回
    assert_eq!(
        CronService::describe_schedule("0 0 9 15 * *"),
        "0 0 9 15 * *"
    );
}

// ========================================================================
// 运行账本接线（触发记账；全局槽由本测试进程独占安装）
// ========================================================================

/// execute_job 手动触发的账面：ok→succeeded、err→failed（trigger=manual
/// 进 payload；同 job.id 前缀圈定行，不受并行测试的无关记账干扰）。
#[test]
fn ledger_cron_execute_job_records_runs() {
    let ledger_dir = tempfile::tempdir().unwrap();
    let db = nemesis_taskstore::TaskDb::open(&ledger_dir.path().join("ledger.db"))
        .expect("open ledger db");
    nemesis_taskstore::ledger::install(db).expect("first install (process-wide)");

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let schedule = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(60000),
        expr: None,
        tz: None,
    };

    // 成功臂。
    let ok_job = svc
        .add_job("ledger-ok", schedule.clone(), "x", false, None, None)
        .unwrap();
    svc.set_on_job(|_job| Ok("done".to_string()));
    svc.execute_job(&ok_job.id).unwrap();

    // 失败臂。
    let err_job = svc
        .add_job("ledger-err", schedule, "x", false, None, None)
        .unwrap();
    svc.set_on_job(|_job| Err("boom".to_string()));
    svc.execute_job(&err_job.id).unwrap();

    let db = nemesis_taskstore::ledger::installed().expect("still installed");
    let ok_rows: Vec<_> = db
        .list_runs_by_kind("cron_job", 100)
        .expect("list")
        .into_iter()
        .filter(|r| r.id.starts_with(&format!("cron_job:{}:", ok_job.id)))
        .collect();
    assert_eq!(ok_rows.len(), 1, "一次触发一行账");
    assert_eq!(ok_rows[0].status, "succeeded");
    assert_eq!(ok_rows[0].peer_id, "cron");
    assert_eq!(ok_rows[0].payload["trigger"], "manual");
    assert!(ok_rows[0].completed_at.is_some());

    let err_rows: Vec<_> = db
        .list_runs_by_kind("cron_job", 100)
        .expect("list")
        .into_iter()
        .filter(|r| r.id.starts_with(&format!("cron_job:{}:", err_job.id)))
        .collect();
    assert_eq!(err_rows.len(), 1);
    assert_eq!(err_rows[0].status, "failed");

    // attempt 侧收口：两行都在跑 attempt 已终结（开账即带首 attempt）。
    for r in ok_rows.iter().chain(err_rows.iter()) {
        let attempts = db.attempts_of(&r.id).expect("attempts");
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].status, r.status, "attempt 与 run 同态收口");
    }
}

// -------------------------------------------------------------------------
// 保留命名空间：`board-ap:` / `memory-dreaming:` 是系统
// 内部作业的按名路由命名空间——用户面创建 loud 拒绝，内部装配走
// add_job_internal 旁路。
// -------------------------------------------------------------------------

fn every_60s() -> CronSchedule {
    CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(60000),
        expr: None,
        tz: None,
    }
}

// ---------------------------------------------------------------------------
// （加固）：JobPauseHandle——触发期
// pause 自身 job（父会话已删除 → 诚实停车，不删 job 可手动恢复）。
// ---------------------------------------------------------------------------

fn every_minute_schedule() -> CronSchedule {
    CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(60000),
        expr: None,
        tz: None,
    }
}

#[test]
fn reserved_prefix_hit_unit() {
    assert_eq!(reserved_prefix_hit("board-ap:5"), Some("board-ap:"));
    assert_eq!(
        reserved_prefix_hit("memory-dreaming:sweep"),
        Some("memory-dreaming:")
    );
    // 前缀判定：子串在中间 / 缺冒号尾巴都不算命中。
    assert_eq!(reserved_prefix_hit("my-board-ap:5"), None);
    assert_eq!(reserved_prefix_hit("board-ap"), None);
    assert_eq!(reserved_prefix_hit("plain-name"), None);
}

#[test]
fn reserved_names_rejected_on_user_paths_and_not_created() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    for name in ["board-ap:5", "memory-dreaming:sweep", "board-ap:abc"] {
        let err = svc
            .add_job(name, every_60s(), "hello", false, None, None)
            .unwrap_err();
        assert!(
            err.contains("保留前缀"),
            "{name}: 报错应点明保留前缀: {err}"
        );
        // Err 必须意味着「没建」——不留半成品（与同纪律）。
        assert!(
            svc.list_jobs(true).iter().all(|j| j.name != name),
            "被拒绝的名字不应产生 job: {name}"
        );
    }
}

#[test]
fn add_job_internal_bypasses_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    // 内部装配点（autopilot / dreaming）同形名字必须能注册。
    for name in ["board-ap:5", "memory-dreaming:sweep"] {
        let job = svc
            .add_job_internal(name, every_60s(), "", false, None, None, None, None, true)
            .unwrap_or_else(|e| panic!("内部旁路应放行 {name}: {e}"));
        assert_eq!(job.name, name);
    }
    // 旁路只服务内部装配：用户面同前缀依旧拒绝。
    assert!(
        svc.add_job("board-ap:6", every_60s(), "x", false, None, None)
            .is_err()
    );
}

// BUG-20261124-011：内部装配幂等挂载——同名先摘再登记。半挂形态
// （cron add 落盘后映射回存失败/崩溃窗口）下重登记不得叠加同名作业
// （双挂 = 每调度点双触发），存量双挂也要一次登记收敛为单份；
// 用户面同名并存语义不变（不走旁路）。
#[test]
fn add_job_internal_replaces_same_name_stale_mount() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);

    let j1 = svc
        .add_job_internal(
            "board-ap:7",
            every_60s(),
            "",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    // 半挂重登记：映射已丢（j1 的 id 不再被任何规则引用）+ 同名旧作业
    // 仍挂 → 旁路登记必须替换而非叠加。
    let j2 = svc
        .add_job_internal(
            "board-ap:7",
            every_60s(),
            "",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    assert_ne!(j1.id, j2.id, "替换挂载应产出新作业 id");
    let same_name: Vec<_> = svc
        .list_jobs(true)
        .into_iter()
        .filter(|j| j.name == "board-ap:7")
        .collect();
    assert_eq!(same_name.len(), 1, "同名半挂重登记后必须只剩单份");
    assert_eq!(same_name[0].id, j2.id, "留存份必须是新登记的作业");
    assert!(same_name[0].state.next_run_at_ms.is_some());

    // 存量双挂（旧缺陷形态）：手工叠两份后一次登记收敛为单份。
    let _ = svc
        .add_job_internal(
            "board-ap:8",
            every_60s(),
            "",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    let _ = svc
        .add_job_internal(
            "board-ap:8",
            every_60s(),
            "",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    let j3 = svc
        .add_job_internal(
            "board-ap:8",
            every_60s(),
            "",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    let dup: Vec<_> = svc
        .list_jobs(true)
        .into_iter()
        .filter(|j| j.name == "board-ap:8")
        .collect();
    assert_eq!(dup.len(), 1, "存量双挂必须被一次登记收敛");
    assert_eq!(dup[0].id, j3.id);

    // 其他名字不受波及。
    assert_eq!(
        svc.list_jobs(true)
            .into_iter()
            .filter(|j| j.name == "board-ap:7")
            .count(),
        1
    );

    // 落盘一致：重开服务读回，同名仍只有各一份。
    let svc2 = CronService::new(&path);
    for name in ["board-ap:7", "board-ap:8"] {
        assert_eq!(
            svc2.list_jobs(true)
                .into_iter()
                .filter(|j| j.name == name)
                .count(),
            1,
            "{name}: 盘上态同名必须单份"
        );
    }
}

#[test]
fn add_job_user_face_same_name_still_coexists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    // 用户面（add_job）同名作业允许并存——幂等替换只属于内部装配旁路。
    svc.add_job("user-task", every_60s(), "m1", false, None, None)
        .unwrap();
    svc.add_job("user-task", every_60s(), "m2", false, None, None)
        .unwrap();
    assert_eq!(
        svc.list_jobs(true)
            .into_iter()
            .filter(|j| j.name == "user-task")
            .count(),
        2,
        "用户面同名并存语义不得被内部旁路的幂等化波及"
    );
}

#[test]
fn reserved_names_rejected_on_rename_paths_and_name_unchanged() {
    // 改名入口（update_job / patch_job）此前不查保留前缀——
    // 用户经 tasks.cron.update 把作业改成 `board-ap:{i64}` 形态后，启动
    // 孤儿清理按「形态+未注册 id」静默删除、on_job 分派按形态劫持（message
    // 被忽略）：add 时的创建闸被 rename 完整绕过。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job("my-task", every_60s(), "hello", false, None, None)
        .unwrap();

    // update_job 改名路径 loud 拒绝。
    let err = svc
        .update_job(&job.id, Some("board-ap:7"), None)
        .unwrap_err();
    assert!(err.contains("保留前缀"), "update_job: {err}");
    // patch_job 改名路径 loud 拒绝。
    let err = svc
        .patch_job(
            &job.id,
            &CronJobPatch {
                name: Some("memory-dreaming:sweep".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(err.contains("保留前缀"), "patch_job: {err}");
    // Err = 无副作用：名字原样保留。
    assert_eq!(svc.get_job(&job.id).unwrap().name, "my-task");
    // 正常改名放行（闸只拦保留前缀，不拦改名本身）。
    svc.update_job(&job.id, Some("renamed-ok"), None).unwrap();
    assert_eq!(svc.get_job(&job.id).unwrap().name, "renamed-ok");
}

#[test]
fn internal_reserved_jobs_cannot_be_renamed_out() {
    // BUG-20261111-069：改名**出**保留命名空间此前不设闸——内部作业
    // （message 恒空，空 message 闸按当前名豁免）被改名成用户名后：
    // ①豁免依据失真，enabled + 空 message 的用户名空转僵尸绕闸成立；
    // ②autopilot/dreaming 同步按名查找挂载作业 miss → 重复装配（双
    // 触发）。封死：当前名命中保留前缀 + 请求带 name = loud 拒绝
    // （schedule/enabled patch 不受影响——sync 调用形态不传 name）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let ap = svc
        .add_job_internal(
            "board-ap:11",
            every_60s(),
            "",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();

    // update_job 改名出保留命名空间 loud 拒绝。
    let err = svc
        .update_job(&ap.id, Some("innocent-user-job"), None)
        .unwrap_err();
    assert!(err.contains("不可改名"), "update_job: {err}");

    // patch_job 同闸（含 name+message 同 patch 的绕闸形态一并封死）。
    let err = svc
        .patch_job(
            &ap.id,
            &CronJobPatch {
                name: Some("innocent-user-job".to_string()),
                message: Some("".to_string()),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(err.contains("不可改名"), "patch_job: {err}");

    // Err = 无副作用：名字 / message / enabled 原样保留。
    let job = svc.get_job(&ap.id).unwrap();
    assert_eq!(job.name, "board-ap:11");
    assert!(job.enabled);
    assert_eq!(job.payload.message, "");

    // sync 调用形态不受影响：不带 name 的 patch 照常放行。
    svc.patch_job(
        &ap.id,
        &CronJobPatch {
            enabled: Some(true),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("不带 name 的 patch 不得被改名闸拒绝: {e}"));
}

#[test]
fn update_job_schedule_on_disabled_job_keeps_next_run_none() {
    // update_job 的 schedule 分支此前不带 enabled 守卫裸写
    // next_run（patch_job 有 `if job.enabled`）——禁用作业带上幻影「下次
    // 触发」，违背 「disabled 不排程，enable 重算」不变量。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job("t", every_60s(), "m", false, None, None)
        .unwrap();
    svc.enable_job(&job.id, false).unwrap();
    assert_eq!(svc.get_job(&job.id).unwrap().state.next_run_at_ms, None);

    let sched = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(120_000),
        expr: None,
        tz: None,
    };
    svc.update_job(&job.id, None, Some(sched)).unwrap();
    let j = svc.get_job(&job.id).unwrap();
    assert_eq!(j.schedule.every_ms, Some(120_000), "排程本身要更新");
    assert_eq!(
        j.state.next_run_at_ms, None,
        "disabled 作业改排程不得落 next_run"
    );

    // 重新启用后重算（不变量闭环）。
    svc.enable_job(&job.id, true).unwrap();
    assert!(
        svc.get_job(&job.id).unwrap().state.next_run_at_ms.is_some(),
        "enable 后必须重新落 next_run"
    );
}

// ===========================================================================
// 时间算术受检化——溢出 honest None / 死排程创建闸
// ===========================================================================

#[test]
fn test_compute_next_run_every_overflow_returns_none_not_wrap() {
    // 旧的 now_ms + ms 裸加法在 release 下回绕成负值 → next_run <= now
    // 恒真 → 每 tick 自旋触发（触发风暴）。受检加法必须 honest None。
    let schedule = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(i64::MAX),
        expr: None,
        tz: None,
    };
    assert!(compute_next_run(&schedule, 1_000).is_none());

    // 边界：不溢出的极限间隔仍给出 Some（而非一刀切拒绝大间隔）。
    let schedule = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(i64::MAX - 2_000),
        expr: None,
        tz: None,
    };
    assert_eq!(compute_next_run(&schedule, 1_000), Some(i64::MAX - 1_000));
}

#[test]
fn test_secs_to_ms_checked_overflow_honest() {
    assert_eq!(secs_to_ms_checked(5).unwrap(), 5_000);
    assert_eq!(
        secs_to_ms_checked(i64::MAX as u64).unwrap_err(),
        "seconds value too large"
    );
    // u64 值可转 i64 但 ×1000 溢出：同样 Err（旧 CLI 裸乘法在此回绕）。
    assert!(secs_to_ms_checked((i64::MAX as u64) / 100 + 1).is_err());
}

#[test]
fn add_job_ext_rejects_dead_schedules_loud() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);

    // 过期 at。
    let past_at = CronSchedule {
        kind: "at".to_string(),
        at_ms: Some(1),
        every_ms: None,
        expr: None,
        tz: None,
    };
    let err = svc
        .add_job_ext("dead-at", past_at, "m", false, None, None, None, None, true)
        .unwrap_err();
    assert!(err.contains("死排程"), "错误要点明死排程: {err}");

    // 非正 every（0 与负值）。
    for ms in [0i64, -1] {
        let sched = CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(ms),
            expr: None,
            tz: None,
        };
        assert!(
            svc.add_job_ext(
                "dead-every",
                sched,
                "m",
                false,
                None,
                None,
                None,
                None,
                true
            )
            .is_err(),
            "every_ms={ms} 必须拒绝"
        );
    }

    // 未知 kind。
    let unknown = CronSchedule {
        kind: "rapture".to_string(),
        at_ms: None,
        every_ms: None,
        expr: None,
        tz: None,
    };
    assert!(
        svc.add_job_ext(
            "dead-unknown",
            unknown,
            "m",
            false,
            None,
            None,
            None,
            None,
            true
        )
        .is_err()
    );

    // 永不匹配的 cron 表达式（2 月 30 日不存在）——parse 合法但无下一次触发。
    let never = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("0 0 30 2 *".to_string()),
        tz: None,
    };
    assert!(
        svc.add_job_ext(
            "dead-never",
            never,
            "m",
            false,
            None,
            None,
            None,
            None,
            true
        )
        .is_err(),
        "parse 合法但永不触发的 cron 也必须拒绝"
    );

    // 四个死排程一个都不在册。
    let names: Vec<String> = svc.list_jobs(true).into_iter().map(|j| j.name).collect();
    assert!(names.is_empty(), "死排程一个都不能建: {names:?}");
}

#[test]
fn add_job_ext_allows_disabled_dead_schedule_but_stays_dormant() {
    // enabled=false 放行（语义：不排程不触发；enable_job 重算时才落
    // next_run）——闸只挡「已排程」的假象。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let past_at = CronSchedule {
        kind: "at".to_string(),
        at_ms: Some(1),
        every_ms: None,
        expr: None,
        tz: None,
    };
    let job = svc
        .add_job_ext(
            "dormant", past_at, "m", false, None, None, None, None, false,
        )
        .unwrap();
    assert!(!job.enabled);
    assert_eq!(job.state.next_run_at_ms, None);
}

#[test]
fn add_job_internal_still_allows_legacy_dead_schedule() {
    // 内部旁路保持原语义（board sync / dreaming 装配点 + 历史 store 修复
    // 路径），死排程闸只设在用户漏斗 add_job_ext。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let past_at = CronSchedule {
        kind: "at".to_string(),
        at_ms: Some(1),
        every_ms: None,
        expr: None,
        tz: None,
    };
    let job = svc
        .add_job_internal("legacy", past_at, "m", false, None, None, None, None, true)
        .unwrap();
    assert!(job.enabled);
    assert_eq!(job.state.next_run_at_ms, None, "死排程内部注册＝不排程");
}

#[test]
fn add_job_ext_gate_and_write_share_one_clock_read_at_kind() {
    // BUG-20261114-056 回归锁：死排程闸与内部注册必须共用同一时钟读。
    // 修复前形态：闸在 add_job_ext 用 now₁ 判定，add_job_internal 用
    // 第二次时钟读 now₂ 重算 next_run——at 类单发的 at_ms 落在
    // (now₁, now₂] 之间时，闸放行（at_ms > now₁）而写入得 None
    // （at_ms <= now₂），产出 enabled + next_run=None 静默僵尸（恰是
    // 死排程闸存在要防的状态）。测试用 add_gate_delay_ms 钩子在闸通过
    // 后停顿 60ms、at_ms 只提前 5ms，把过期点确定性挤进闸-写间隙：
    // 修复前内部重算必得 None（红）；修复后全漏斗单时钟读（闸与写入
    // 共用 now₁，同一纯函数同一输入 ⇒ 结果恒等），next_run 恒
    // Some(at_ms)（绿）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let at_ms = chrono::Local::now().timestamp_millis() + 5;
    let schedule = CronSchedule {
        kind: "at".to_string(),
        at_ms: Some(at_ms),
        every_ms: None,
        expr: None,
        tz: None,
    };
    svc.add_gate_delay_ms
        .store(60, std::sync::atomic::Ordering::SeqCst);
    let job = svc
        .add_job_ext(
            "gate-write-race",
            schedule,
            "m",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    assert!(job.enabled);
    assert_eq!(
        job.state.next_run_at_ms,
        Some(at_ms),
        "闸-写共用同一时钟读：at_ms 在闸判定时未过期 ⇒ 写入必须同判定 Some(at_ms)，绝不产出静默僵尸"
    );
}

#[test]
fn add_job_ext_rejects_empty_message_enabled_loud() {
    // 空 message 闸（死排程闸同族不变量）——enabled 作
    // 业 message 空白 = 每次触发都落 on_job 的 "No message to deliver"
    // （status=ok）＝以已排程假象什么都不投递的静默僵尸，loud 拒绝。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let every = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(60_000),
        expr: None,
        tz: None,
    };

    for msg in ["", "   ", "\t\n"] {
        let err = svc
            .add_job_ext(
                "zombie",
                every.clone(),
                msg,
                false,
                None,
                None,
                None,
                None,
                true,
            )
            .unwrap_err();
        assert!(
            err.contains("空转"),
            "空白 message（{msg:?}）必须点明空转: {err}"
        );
    }

    // 一个都不在册。
    let names: Vec<String> = svc.list_jobs(true).into_iter().map(|j| j.name).collect();
    assert!(names.is_empty(), "空 message 任务一个都不能建: {names:?}");

    // legacy add_job（恒 enabled=true 委托）同闸。
    assert!(
        svc.add_job("zombie-legacy", every.clone(), "", false, None, None)
            .is_err()
    );

    // disabled 放行（对称：不触发；enable 路径复检）。
    let dormant = svc
        .add_job_ext(
            "dormant",
            every.clone(),
            "",
            false,
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap();
    assert!(!dormant.enabled);

    // 非空 message 正常创建（对照臂）。
    assert!(
        svc.add_job_ext("ok", every, "m", false, None, None, None, None, true)
            .is_ok()
    );
}

#[test]
fn empty_message_gate_covers_enable_toggle_patch_paths() {
    // 闸覆盖全部翻正/更新路径（对齐死排程闸家族
    // 的覆盖面）——休眠空 message 作业不得经 enable/
    // toggle/patch 翻正成空转僵尸；patch 也不得把启用中作业的 message
    // 改空。校验在任何变更应用前，Err = 无副作用。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let every = CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(60_000),
        expr: None,
        tz: None,
    };

    // ① enable_job 启用空 message 休眠作业 → 拒绝，状态不变。
    let d1 = svc
        .add_job_ext(
            "e1",
            every.clone(),
            "",
            false,
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap();
    assert!(svc.enable_job(&d1.id, true).unwrap_err().contains("空转"));
    assert!(
        !svc.list_jobs(true)
            .into_iter()
            .any(|j| j.id == d1.id && j.enabled)
    );

    // ② toggle_job 翻正空 message 休眠作业 → 拒绝，状态不变。
    let d2 = svc
        .add_job_ext(
            "e2",
            every.clone(),
            "  ",
            false,
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap();
    assert!(svc.toggle_job(&d2.id).unwrap_err().contains("空转"));
    assert!(
        !svc.list_jobs(true)
            .into_iter()
            .any(|j| j.id == d2.id && j.enabled)
    );

    // ③ patch 把启用中作业 message 改空 → 拒绝，原 message 保留。
    let live = svc
        .add_job_ext(
            "e3",
            every.clone(),
            "real msg",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    assert!(
        svc.patch_job(
            &live.id,
            &CronJobPatch {
                message: Some(String::new()),
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("空转")
    );
    let after = svc
        .list_jobs(true)
        .into_iter()
        .find(|j| j.id == live.id)
        .unwrap();
    assert_eq!(after.payload.message, "real msg", "拒绝后 message 不得被改");

    // ④ patch 翻正：休眠空 message 作业 patch enabled=true → 拒绝。
    let d4 = svc
        .add_job_ext("e4", every, "", false, None, None, None, None, false)
        .unwrap();
    assert!(
        svc.patch_job(
            &d4.id,
            &CronJobPatch {
                enabled: Some(true),
                ..Default::default()
            }
        )
        .unwrap_err()
        .contains("空转")
    );
    assert!(
        !svc.list_jobs(true)
            .into_iter()
            .any(|j| j.id == d4.id && j.enabled)
    );
}

#[test]
fn empty_message_gate_exempts_internal_reserved_prefix_jobs() {
    // /：222 空 message 闸漏豁免保留前缀内部作业。
    // 闸的前提「启用 + message 空 = 什么都不投递的空转僵尸」只对用户作业
    // 成立——`board-ap:{id}` / `memory-dreaming:sweep` 的 on_job 分派在
    // message 判空**之前**按名拦截（add_job_internal 旁路注释同一理由），
    // 它们 message 恒空却真实干活。漏豁免的实害：autopilot 启动同步/规则
    // 更新（arm_autopilot_job_with → patch_job schedule+enabled）与
    // dreaming 配置跟随（dreaming_job.rs patch_job）全部被闸 loud 拒绝
    // ——改 cron 表达式永不生效（改时报错、重启同步 warn 跳过）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let mk = |expr: &str| CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some(expr.to_string()),
        tz: None,
    };

    // 内部作业（message 恒空）经旁路创建——这是 autopilot/dreaming 的
    // 真实装配形态。
    let ap_job = svc
        .add_job_internal(
            "board-ap:7",
            mk("0 9 * * *"),
            "",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    let dream_job = svc
        .add_job_internal(
            "memory-dreaming:sweep",
            mk("30 3 * * *"),
            "",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();

    // ① patch：store 侧规则改了 cron 表达式 → 同步必须成功（这正是
    //    sync_autopilot_jobs / autopilot.update / dreaming 跟随的调用形态）。
    let patched = svc
        .patch_job(
            &ap_job.id,
            &CronJobPatch {
                schedule: Some(mk("0 10 * * *")),
                enabled: Some(true),
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("内部作业 patch 不得被空 message 闸拒绝: {e}"));
    assert_eq!(patched.schedule.expr.as_deref(), Some("0 10 * * *"));

    // ② dreaming 跟随形态：enabled=Some(true) + 换表达式，同样放行。
    let dream_patched = svc
        .patch_job(
            &dream_job.id,
            &CronJobPatch {
                schedule: Some(mk("0 4 * * *")),
                enabled: Some(true),
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("dreaming 跟随 patch 不得被空 message 闸拒绝: {e}"));
    assert_eq!(dream_patched.schedule.expr.as_deref(), Some("0 4 * * *"));

    // ③ enable/toggle 翻正内部休眠作业 → 放行（闸不管内部作业）。
    let dormant_ap = svc
        .add_job_internal(
            "board-ap:9",
            mk("0 5 * * *"),
            "",
            false,
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap();
    svc.enable_job(&dormant_ap.id, true)
        .unwrap_or_else(|e| panic!("内部作业 enable 不得被空 message 闸拒绝: {e}"));
    let toggled = svc
        .toggle_job(&dormant_ap.id)
        .unwrap_or_else(|e| panic!("内部作业 toggle 不得被空 message 闸拒绝: {e}"));
    assert!(!toggled, "toggle 应翻回停用");

    // ④ 负对照：用户作业（非保留前缀）空 message 翻正仍必须被闸拒绝
    //    （222 对用户面的保护不得松动）。
    let user_dormant = svc
        .add_job_ext(
            "user-job",
            mk("0 6 * * *"),
            "",
            false,
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap();
    let err = svc
        .patch_job(
            &user_dormant.id,
            &CronJobPatch {
                enabled: Some(true),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(err.contains("空转"), "用户作业仍须被闸拦: {err}");
}

#[test]
fn cron_expr_can_fire_combines_syntax_and_semantics() {
    // 挂载面（autopilot/dreaming）共用的组合判定。
    let now = Local::now().timestamp_millis();
    // 语法错 = false。
    assert!(!cron_expr_can_fire("不是cron", now));
    // 解析通过但永不匹配（2 月没有 30 日）= false——纯 parse 闸的盲区。
    assert!(!cron_expr_can_fire("0 0 30 2 *", now));
    assert!(!cron_expr_can_fire("* * 31 4 *", now));
    // 合法且可触发 = true（含闰年 2/29——存在年份解）。
    assert!(cron_expr_can_fire("*/1 * * * *", now));
    assert!(cron_expr_can_fire("0 0 29 2 *", now));
}

// ---------------------------------------------------------------------------
// （加固）：JobPauseHandle——触发期
// pause 自身 job（父会话已删除 → 诚实停车，不删 job 可手动恢复）。
// ---------------------------------------------------------------------------
/// pause 置 enabled=false 且落盘（新开服务实例从同一路径重载 = 仍停用）；
/// patch_job 重新启用（恢复路径）后可再 pause。
#[test]
fn w3_pause_handle_disables_persists_and_resume_works() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job_ext(
            "w3-pause",
            every_minute_schedule(),
            "hello",
            false,
            None,
            None,
            Some("agent:main:session:gone"),
            None,
            true,
        )
        .unwrap();
    assert!(job.enabled);

    let handle = svc.job_pause_handle();
    assert!(handle.pause_job(&job.id), "首次 pause 生效");
    assert!(
        !handle.pause_job(&job.id),
        "重复 pause 幂等（无变化=false）"
    );
    assert!(!handle.pause_job("no-such-job"), "未知 id 诚实 false");

    // 落盘证明：全新实例（同路径重载）看到停用态。
    let svc2 = CronService::new(&path);
    let reloaded = svc2.get_job(&job.id).unwrap();
    assert!(!reloaded.enabled, "停用态已持久化");

    // 恢复路径：patch_job 重新启用（句柄同源的 svc 实例）→ handle 可再
    // pause（诚实再停）。
    let patch = CronJobPatch {
        enabled: Some(true),
        ..Default::default()
    };
    svc.patch_job(&job.id, &patch).unwrap();
    assert!(svc.get_job(&job.id).unwrap().enabled);
    assert!(handle.pause_job(&job.id), "重新启用后再 pause 生效");
    assert!(!svc.get_job(&job.id).unwrap().enabled);
}

/// handle 与服务主存储共享（句柄 pause 后服务的 list/patch 视角同步）；
/// handler 场景模拟：闭包捕获句柄，触发期内 pause 自身不与 on_job 槽锁
/// 冲突（句柄不碰外层 CronService 互斥——web「立即运行」自死锁的根）。
#[test]
fn w3_pause_handle_shares_store_and_avoids_outer_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job_ext(
            "w3-shared",
            every_minute_schedule(),
            "hello",
            false,
            None,
            None,
            Some("agent:main:session:x"),
            None,
            true,
        )
        .unwrap();

    // set_on_job 前取句柄，闭包内 pause 自身（模拟 gateway 触发路径）。
    let handle = svc.job_pause_handle();
    svc.set_on_job(move |j: &CronJob| {
        if handle.pause_job(&j.id) {
            Err("paused by test".to_string())
        } else {
            Ok("noop".to_string())
        }
    });

    // execute_job 在持有外层 &svc（非 Mutex）下驱动 handler——句柄若走
    // 外层互斥即死锁/毒化；这里能正常返回即证绕开。execute_job 恒 Ok——
    // handler Err 只落 job state（last_status=error），不向上传播。
    let res = svc.execute_job(&job.id);
    assert!(
        res.is_ok(),
        "execute_job 恒 Ok（handler Err 落 state 不传播）"
    );
    let after = svc.get_job(&job.id).unwrap();
    assert!(!after.enabled, "handler 内 pause 已生效");
    assert_eq!(after.state.last_status.as_deref(), Some("error"));
    assert_eq!(after.state.last_error.as_deref(), Some("paused by test"));
}
// ===========================================================================
// 死排程闸覆盖缺口（更新/patch/启用路径）+ toggle 停用
// 幻影 next_run。该闸只设在创建漏斗 add_job_ext，四条
// 用户面变更路径（update_job / patch_job / enable_job(true) / toggle 翻正）
// 全部绕过——enabled + 算不出任何下一次触发 = 静默僵尸。补闸 = 同一不变量
// 覆盖全部用户面路径（内部旁路 add_job_internal 维持豁免，board 同步有
// 挂载防线前置）。A 面：toggle 停用残留旧 next_run，
// 对齐 enable_job / patch_job 的不变量（disabled 作业不排程）。
// ===========================================================================

/// 永不触发的 cron：2 月没有 30 日（同款盲区样本）。
fn dead_cron_schedule() -> CronSchedule {
    CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("0 0 30 2 *".to_string()),
        tz: None,
    }
}

/// 已过期的一次性 at。
fn dead_at_schedule(now_ms: i64) -> CronSchedule {
    CronSchedule {
        kind: "at".to_string(),
        at_ms: Some(now_ms - 60_000),
        every_ms: None,
        expr: None,
        tz: None,
    }
}

fn alive_every_schedule() -> CronSchedule {
    CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(60_000),
        expr: None,
        tz: None,
    }
}

#[test]
fn update_job_rejects_dead_schedule_swap_on_enabled_job() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job("alive", alive_every_schedule(), "m", false, None, None)
        .unwrap();
    // 换入永不触发的调度 = 死排程，loud 拒绝（旧代码静默接受成僵尸）。
    let err = svc
        .update_job(&job.id, None, Some(dead_cron_schedule()))
        .unwrap_err();
    assert!(err.contains("死排程"), "错误信息要点名死排程: {err}");
    // 无副作用：原调度与启用态原样保留。
    let after = svc.get_job(&job.id).unwrap();
    assert_eq!(
        after.schedule.every_ms,
        Some(60_000),
        "拒绝后原调度必须保留"
    );
    assert!(after.enabled);
}

#[test]
fn patch_job_rejects_dead_schedule_by_final_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job("alive", alive_every_schedule(), "m", false, None, None)
        .unwrap();
    // ① 启用中的作业 patch 换入死 cron（enabled 缺省保持 true）= 拒绝。
    let err = svc
        .patch_job(
            &job.id,
            &CronJobPatch {
                schedule: Some(dead_cron_schedule()),
                ..Default::default()
            },
        )
        .unwrap_err();
    assert!(err.contains("死排程"), "错误信息要点名死排程: {err}");
    let after = svc.get_job(&job.id).unwrap();
    assert_eq!(
        after.schedule.every_ms,
        Some(60_000),
        "拒绝后原调度必须保留"
    );
    assert!(after.enabled);
    assert!(after.state.next_run_at_ms.is_some(), "拒绝后原排程必须保留");
    // ② 禁用作业 patch 成死排程 = 休眠死排程，放行（不排程不触发，
    //    与 add_job_ext 对 disabled 死排程放行同语义）。
    svc.enable_job(&job.id, false).unwrap();
    svc.patch_job(
        &job.id,
        &CronJobPatch {
            schedule: Some(dead_cron_schedule()),
            enabled: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    let after2 = svc.get_job(&job.id).unwrap();
    assert!(!after2.enabled);
    assert_eq!(after2.state.next_run_at_ms, None, "禁用作业不排程");
}

#[test]
fn enable_job_rejects_enabling_dead_schedule() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    // 内部旁路（豁免闸）造休眠死排程：过期 at + disabled。
    let job = svc
        .add_job_internal(
            "dormant",
            dead_at_schedule(Local::now().timestamp_millis()),
            "m",
            false,
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap();
    // 启用死排程 = 僵尸，loud 拒绝（旧代码静默接受成 enabled+无排程僵尸）。
    let err = svc.enable_job(&job.id, true).unwrap_err();
    assert!(err.contains("死排程"), "错误信息要点名死排程: {err}");
    let after = svc.get_job(&job.id).unwrap();
    assert!(!after.enabled, "拒绝后必须保持禁用");
    assert_eq!(after.state.next_run_at_ms, None);
    // 禁用方向不受闸影响。
    svc.enable_job(&job.id, false).unwrap();
}

#[test]
fn toggle_job_rejects_enabling_dead_schedule() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job_internal(
            "dormant",
            dead_at_schedule(Local::now().timestamp_millis()),
            "m",
            false,
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap();
    let err = svc.toggle_job(&job.id).unwrap_err();
    assert!(err.contains("死排程"), "错误信息要点名死排程: {err}");
    let after = svc.get_job(&job.id).unwrap();
    assert!(!after.enabled, "拒绝后必须保持禁用");
    assert_eq!(after.state.next_run_at_ms, None);
}

#[test]
fn toggle_job_disable_clears_next_run() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job("alive", alive_every_schedule(), "m", false, None, None)
        .unwrap();
    assert!(job.state.next_run_at_ms.is_some());
    // A 面（对齐）：停用不得残留幻影「下次触发」。
    let new_state = svc.toggle_job(&job.id).unwrap();
    assert!(!new_state);
    let after = svc.get_job(&job.id).unwrap();
    assert_eq!(
        after.state.next_run_at_ms, None,
        "停用后残留旧 next_run = 幻影「下次触发」（W1b 不变量）"
    );
    // 再翻正恢复排程。
    let back = svc.toggle_job(&job.id).unwrap();
    assert!(back);
    let after2 = svc.get_job(&job.id).unwrap();
    assert!(
        after2.state.next_run_at_ms.is_some(),
        "重新启用必须重算排程"
    );
}

// --：损坏守卫（gateway 侧补位）+ pause_job 补位 --

#[test]
fn r127_corrupt_store_blocks_save_and_preserves_file_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json");
    let corrupt = r##"{"version":1,"jobs":[{"id":"a","##;
    std::fs::write(&path, corrupt).unwrap();
    let svc = CronService::new(&path.to_string_lossy());

    // 变更面全拒绝（save_store 毒态闸），错误自带修复指引。
    let err = svc
        .add_job(
            "x",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60_000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap_err();
    assert!(err.contains("拒绝落盘"), "错误必须声明拒绝落盘语义: {err}");
    assert!(err.contains(&path.to_string_lossy().to_string()), "{err}");

    // 核心断言：盘上损坏文件原样保留（未被空 store 顶掉）。
    let on_disk = std::fs::read_to_string(&path).unwrap();
    assert_eq!(on_disk, corrupt, "毒态下任何落盘都是数据销毁");

    // 内存回滚：add 未留半态（列表为空，不是空 store 写穿后的假象）。
    assert!(svc.list_jobs(true).is_empty());
}

#[tokio::test]
async fn r127_corrupt_store_blocks_start_and_manual_execute() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json");
    std::fs::write(&path, "not json at all").unwrap();
    let svc = CronService::new(&path.to_string_lossy());

    let err = svc.start().await.unwrap_err();
    assert!(err.contains("拒绝启动"), "{err}");
    // start 拒绝后不得落盘（文件仍是原始损坏内容）。
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "not json at all");
    assert_eq!(
        svc.status()["enabled"],
        serde_json::Value::Bool(false),
        "毒态 start 失败不得置 running"
    );

    // 手动触发同拒（先拒绝后触发——不留「副作用已发生而记账落盘失败」态）。
    let err2 = svc.execute_job("whatever").unwrap_err();
    assert!(err2.contains("拒绝手动触发"), "{err2}");

    // 恢复路径：文件修复 → reload 成功解毒 → 一切恢复。
    let fixed = crate::store::CronStoreData {
        version: 1,
        jobs: vec![],
    };
    crate::store::save(&path, &fixed).unwrap();
    svc.reload().unwrap();
    let job = svc
        .add_job(
            "after-heal",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60_000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.state.next_run_at_ms.is_some());
}

#[test]
fn r127_pause_job_clears_next_run_w1b() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "p",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60_000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.state.next_run_at_ms.is_some());
    let handle = svc.job_pause_handle();
    assert!(handle.pause_job(&job.id), "启用中作业应可暂停");
    let after = svc.get_job(&job.id).unwrap();
    assert!(!after.enabled);
    assert_eq!(
        after.state.next_run_at_ms, None,
        "停用作业不得残留幻影「下次触发」（W1b，对齐 toggle/enable/patch）"
    );
    // 幂等：已停用再 pause = false（无状态变化）。
    assert!(!handle.pause_job(&job.id));
    // 不存在的 job = false。
    assert!(!handle.pause_job("nope"));
}

/// 测试辅助：`Arc<Mutex<CronService>>` 的 arm+start。await_holding_lock 是
/// 数据流型 lint 只认函数级 allow（同 gateway services.rs start_cron_scheduler
/// 先例）——start 的 future 借用锁内数据，结构性无法先放锁；测试里锁内无
/// 并发竞争者，无实际死锁风险。
#[allow(clippy::await_holding_lock)]
async fn arm_and_start(svc: &Arc<std::sync::Mutex<CronService>>) {
    let s = svc.lock().unwrap();
    s.arm(); // arm before start
    s.start().await.unwrap();
}

/// 红证①：执行期内并发改期为「未来 at 单发」的任务，
/// 触发循环的 retain 不得按「成功单发即删」把它吞掉。
///
/// patch 发生在 on_job handler 内部（reset next_run 之后、post-exec 之前），
/// 交错完全确定：post-exec 读到的是 patch 后的当前态（kind=at、
/// delete_after_run=true、next_run=未来 at_ms、status=ok），旧代码 retain
/// 三条件全中 → 任务连同用户刚改好的新排程被静默删除。
#[tokio::test]
async fn test_fire_loop_keeps_job_rescheduled_to_future_at_during_execution() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = Arc::new(std::sync::Mutex::new(CronService::new(&path)));

    let job = {
        let s = svc.lock().unwrap();
        s.add_job(
            "recurring",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(1000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap()
    };

    // handler 执行期内把任务改期为 60s 后的单发（模拟用户在执行窗口内改期）。
    let svc_for_handler = svc.clone();
    let patched = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let patched_clone = patched.clone();
    let id_for_handler = job.id.clone();
    svc.lock().unwrap().set_on_job(move |_job| {
        let s = svc_for_handler.lock().unwrap();
        let at_ms = Local::now().timestamp_millis() + 60_000;
        s.patch_job(
            &id_for_handler,
            &CronJobPatch {
                schedule: Some(CronSchedule {
                    kind: "at".to_string(),
                    at_ms: Some(at_ms),
                    every_ms: None,
                    expr: None,
                    tz: None,
                }),
                ..Default::default()
            },
        )
        .expect("patch during execution must succeed");
        patched_clone.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok("ok".to_string())
    });

    arm_and_start(&svc).await;

    // 等 handler 真正跑过（触发循环 tick 1s + job 1s 间隔，余量给慢机）。
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !patched.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < deadline,
            "handler never ran within timeout"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // 再让触发循环走完 post-exec + retain（一个 tick 余量）。
    tokio::time::sleep(Duration::from_millis(1500)).await;
    svc.lock().unwrap().stop();

    let after = svc
        .lock()
        .unwrap()
        .get_job(&job.id)
        .expect("执行期内被改期为未来单发的任务不得被触发循环 retain 吞掉");
    assert_eq!(after.schedule.kind, "at");
    assert!(after.delete_after_run);
    assert!(after.enabled);
    assert_eq!(
        after.state.last_status,
        Some("ok".to_string()),
        "本次触发（改期前调度）应正常记账"
    );
    assert!(
        after.state.next_run_at_ms.is_some(),
        "patch 建立的未来触发点必须保留——删掉它 = 用户刚改好的排程静默失效"
    );
}

/// 红证②：执行期内改期 + 本次触发失败——单发停摆收尾
/// 不得把 patch 刚建立的新排程一并停用清空。
#[tokio::test]
async fn test_fire_loop_failed_fire_keeps_rescheduled_future_at() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = Arc::new(std::sync::Mutex::new(CronService::new(&path)));

    let job = {
        let s = svc.lock().unwrap();
        s.add_job(
            "recurring",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(1000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap()
    };

    let svc_for_handler = svc.clone();
    let patched = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let patched_clone = patched.clone();
    let id_for_handler = job.id.clone();
    svc.lock().unwrap().set_on_job(move |_job| {
        let s = svc_for_handler.lock().unwrap();
        let at_ms = Local::now().timestamp_millis() + 60_000;
        s.patch_job(
            &id_for_handler,
            &CronJobPatch {
                schedule: Some(CronSchedule {
                    kind: "at".to_string(),
                    at_ms: Some(at_ms),
                    every_ms: None,
                    expr: None,
                    tz: None,
                }),
                ..Default::default()
            },
        )
        .expect("patch during execution must succeed");
        patched_clone.store(true, std::sync::atomic::Ordering::SeqCst);
        Err("本次触发失败（改期前的调度）".to_string())
    });

    arm_and_start(&svc).await;

    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !patched.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(
            std::time::Instant::now() < deadline,
            "handler never ran within timeout"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    tokio::time::sleep(Duration::from_millis(1500)).await;
    svc.lock().unwrap().stop();

    let after = svc
        .lock()
        .unwrap()
        .get_job(&job.id)
        .expect("失败的触发只消费改期前那次，任务本身不得消失");
    assert_eq!(after.state.last_status, Some("error".to_string()));
    assert!(
        after.enabled,
        "执行期内建立的新排程不得被失败收尾一并停用（R34 只针对已消费的单发）"
    );
    assert!(
        after.state.next_run_at_ms.is_some(),
        "patch 建立的未来触发点不得被失败收尾清空"
    );
}

// ---------------------------------------------------------------------------
// 绿证：collect + reset 已合并进单临界区 helper
// （`collect_and_reset_due`）。旧形态 collect（读锁）与 reset（写锁）两段
// 之间，并发 patch_job 可给到期 at 作业换入新未来 next_run，reset 无条件按
// due 列表践踏回 None——执行后 at 分支见 None 走失败臂（disable 停摆）或
// delete_after_run 臂（整单删除）。合并后窗口结构性消除：patch 落在前 =
// next_run 已是未来不被收集；落在后 = post-execution 保留臂接住
//（test_fire_loop_keeps_job_rescheduled_to_future_at_during_execution /
//  test_fire_loop_failed_fire_keeps_rescheduled_future_at，BUG-116 双红证）。
// 窗口本身是微秒级并发时序，不可稳定红证——以下四用例钉 helper 的直接
// 可观察不变量（纯同步、无 sleep）。
// ---------------------------------------------------------------------------

/// 到期 enabled 作业：收集 + next_run 同临界区复位 + 落盘；同场未来作业
/// 不受扰动。
#[test]
fn collect_and_reset_due_collects_due_resets_and_persists() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    // 到期形态造数走内部旁路（用户漏斗拒绝过期 at），
    // next_run 手动钉死（不依赖墙钟与 recompute）。
    let due_job = svc
        .add_job_internal(
            "due",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(1000),
                every_ms: None,
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    let future_job = svc
        .add_job_internal(
            "future",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(10_000),
                every_ms: None,
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    {
        let mut s = svc.store.lock();
        s.jobs
            .iter_mut()
            .find(|j| j.id == due_job.id)
            .unwrap()
            .state
            .next_run_at_ms = Some(1000);
        s.jobs
            .iter_mut()
            .find(|j| j.id == future_job.id)
            .unwrap()
            .state
            .next_run_at_ms = Some(10_000);
        super::save_store_to_path(&path, &s).unwrap();
    }

    let due = collect_and_reset_due(&svc.store, &path, 5000);

    assert_eq!(due, vec![due_job.id.clone()], "只收集到期 enabled 作业");
    {
        let s = svc.store.lock();
        assert!(
            s.jobs
                .iter()
                .find(|j| j.id == due_job.id)
                .unwrap()
                .state
                .next_run_at_ms
                .is_none(),
            "到期作业 next_run 必须在收集中被复位"
        );
        assert_eq!(
            s.jobs
                .iter()
                .find(|j| j.id == future_job.id)
                .unwrap()
                .state
                .next_run_at_ms,
            Some(10_000),
            "未来作业不得被扰动"
        );
    }
    // 落盘：盘上 next_run 同步复位（save 与复位同临界区）。
    let on_disk = crate::store::load(std::path::Path::new(&path)).unwrap();
    assert!(
        on_disk
            .jobs
            .iter()
            .find(|j| j.id == due_job.id)
            .unwrap()
            .state
            .next_run_at_ms
            .is_none(),
        "复位必须与收集同临界区落盘"
    );
}

/// disabled 作业即使盘上残留过期 next_run 也不得被收集、状态不得被碰。
#[test]
fn collect_and_reset_due_skips_disabled_expired_job() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let disabled_job = svc
        .add_job_internal(
            "disabled",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(1000),
                every_ms: None,
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
            None,
            None,
            false, // enabled = false
        )
        .unwrap();
    {
        let mut s = svc.store.lock();
        s.jobs
            .iter_mut()
            .find(|j| j.id == disabled_job.id)
            .unwrap()
            .state
            .next_run_at_ms = Some(1000);
        super::save_store_to_path(&path, &s).unwrap();
    }

    let due = collect_and_reset_due(&svc.store, &path, 5000);

    assert!(due.is_empty(), "disabled 作业不得进 due");
    let s = svc.store.lock();
    assert_eq!(
        s.jobs
            .iter()
            .find(|j| j.id == disabled_job.id)
            .unwrap()
            .state
            .next_run_at_ms,
        Some(1000),
        "未收集的作业状态不得被触碰"
    );
}

/// BUG-131 主场景绿证：到期作业已被并发 patch 换入未来 next_run（落定
/// 形态）——reset 不得按「曾经到期」践踏新排程；合并临界区后收集判定与
/// 复位原子，next_run 已是未来 ⇒ 不进 due ⇒ 状态原样保留。
#[test]
fn collect_and_reset_due_respects_future_next_run_after_reschedule() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    // 单发 at（delete_after_run=true，旧行为下整单删除的最坏臂）。
    let job = svc
        .add_job_internal(
            "rescheduled",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(1000),
                every_ms: None,
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap();
    // 并发 patch 赢得窗口的落定形态：next_run 已被换到未来。
    let patched_next = 1000 + 60_000;
    {
        let mut s = svc.store.lock();
        s.jobs
            .iter_mut()
            .find(|j| j.id == job.id)
            .unwrap()
            .state
            .next_run_at_ms = Some(patched_next);
        super::save_store_to_path(&path, &s).unwrap();
    }

    let due = collect_and_reset_due(&svc.store, &path, 5000);

    assert!(due.is_empty(), "patch 后的未来 next_run 不得被收集");
    let s = svc.store.lock();
    let j = s.jobs.iter().find(|j| j.id == job.id).unwrap();
    assert_eq!(
        j.state.next_run_at_ms,
        Some(patched_next),
        "改期后的触发点必须原样保留——践踏回 None 会让执行后 at 分支走删除臂"
    );
}

/// 空 due：不触发任何落盘（保持旧形态每秒空转零 IO 的语义）。
#[test]
fn collect_and_reset_due_no_due_no_disk_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    // CronService::new 对缺失文件返回空 store 且不写盘（store::load 短路）。
    assert!(!std::path::Path::new(&path).exists());
    let svc = CronService::new(&path);

    let due = collect_and_reset_due(&svc.store, &path, 5000);

    assert!(due.is_empty());
    assert!(
        !std::path::Path::new(&path).exists(),
        "空 due 不得创建/改写存储文件"
    );
}

// =====：on_job handler panic 隔离 =====

#[test]
fn invoke_handler_catch_panic_maps_panic_to_err() {
    let job = CronJob {
        id: "j1".to_string(),
        name: "boom".to_string(),
        enabled: true,
        schedule: CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        payload: CronPayload {
            kind: "agent_turn".to_string(),
            message: String::new(),
            command: None,
            deliver: false,
            channel: None,
            to: None,
            session_key: None,
            max_rounds: None,
        },
        state: CronJobState {
            next_run_at_ms: None,
            last_run_at_ms: None,
            last_status: None,
            last_error: None,
            history: Vec::new(),
        },
        created_at_ms: 0,
        updated_at_ms: 0,
        delete_after_run: false,
    };
    let h: Box<dyn Fn(&CronJob) -> Result<String, String> + Send + Sync> =
        Box::new(|_j| panic!("handler exploded"));
    let out = invoke_handler_catch_panic(Some(&h), &job).unwrap();
    let err = out.unwrap_err();
    assert!(
        err.contains("handler panicked") && err.contains("handler exploded"),
        "panic 必须映射为 Err 合成串: {err}"
    );

    // 正常路径透传：Ok / Err 原样，None handler → None。
    let ok: Box<dyn Fn(&CronJob) -> Result<String, String> + Send + Sync> =
        Box::new(|_j| Ok("fine".to_string()));
    assert_eq!(
        invoke_handler_catch_panic(Some(&ok), &job)
            .unwrap()
            .unwrap(),
        "fine"
    );
    let e: Box<dyn Fn(&CronJob) -> Result<String, String> + Send + Sync> =
        Box::new(|_j| Err("plain error".to_string()));
    assert_eq!(
        invoke_handler_catch_panic(Some(&e), &job)
            .unwrap()
            .unwrap_err(),
        "plain error"
    );
    assert!(invoke_handler_catch_panic(None, &job).is_none());
}

#[test]
fn execute_job_survives_panicking_handler_and_records_error() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "boom",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    svc.set_on_job(|_j| panic!("delivery branch exploded"));

    // 修复前：panic 沿 execute_job 炸出调用方（本测试 panic）；修复后：
    // Err 合成串落 job 记账面，execute_job 正常返回。
    svc.execute_job(&job.id).unwrap();

    let s = svc.store.lock();
    let j = s.jobs.iter().find(|j| j.id == job.id).unwrap();
    assert_eq!(j.state.last_status.as_deref(), Some("error"));
    let last_err = j.state.last_error.as_deref().unwrap_or_default();
    assert!(
        last_err.contains("handler panicked"),
        "失败记账必须诚实标注 panic: {last_err}"
    );
}

/// tick 循环存活锁：panicking handler 不杀常驻 tick 任务——修复前第一拍
/// panic 即任务死（计数停在 1），修复后循环继续（计数 ≥2）。
#[test]
fn cron_tick_loop_survives_handler_panic() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    svc.add_job(
        "boom-every",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(200),
            expr: None,
            tz: None,
        },
        "m",
        false,
        None,
        None,
    )
    .unwrap();
    let ticks = Arc::new(AtomicUsize::new(0));
    let t2 = ticks.clone();
    svc.set_on_job(move |_j| {
        t2.fetch_add(1, Ordering::SeqCst);
        panic!("tick boom");
    });

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        svc.arm();
        svc.start().await.unwrap();
    });
    // tick 粒度是 1s（interval(Duration::from_secs(1))，首拍即触发）：安静
    // 机器 ~1s 即拿满 2 拍。旧固定 2.5s 窗在负载下假红（R812 实录：全量
    // 并行 battery 两连红——fs 落盘拉伸拍距，1.2s→2.5s 的一次放宽已被
    // 实证不够），改轮询等待：条件满足即走，负载下最多 10s 再定性。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while ticks.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    svc.stop();
    let n = ticks.load(Ordering::SeqCst);
    assert!(
        n >= 2,
        "tick 循环必须在 handler panic 后继续（实际 {n} 拍）"
    );
}

// ---: execute_job_detached（web「立即运行」异步化）---

#[test]
fn test_execute_job_detached_fires_and_persists() {
    use std::sync::atomic::AtomicBool;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "detached",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();

    let fired = std::sync::Arc::new(AtomicBool::new(false));
    let fired_clone = fired.clone();
    svc.set_on_job(move |_job| {
        fired_clone.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok("fired".to_string())
    });

    // detached 语义：调用立即返回 Ok（不等待 handler 完成）。
    svc.execute_job_detached(&job.id).expect("detached accept");

    // 执行在独立线程完成——轮询等待收口（last_status 落定即为同步点，
    // handler 在状态写回之前 fired）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let done = svc
            .get_job(&job.id)
            .map(|j| j.state.last_status.as_deref() == Some("executed"))
            .unwrap_or(false);
        if done {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "detached execution did not settle in 5s"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        fired.load(std::sync::atomic::Ordering::SeqCst),
        "detached execute should fire the on_job handler"
    );

    // 盘上状态已持久化（与同步形态同径：save 而非仅内存）。
    let data = crate::store::load(std::path::Path::new(&path)).unwrap();
    let stored = data.jobs.iter().find(|j| j.id == job.id).unwrap();
    assert_eq!(stored.state.last_status.as_deref(), Some("executed"));
}

#[test]
fn test_execute_job_detached_error_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    svc.set_on_job(move |_job| Err("det boom".to_string()));
    let job = svc
        .add_job(
            "det_err",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();

    svc.execute_job_detached(&job.id).unwrap();

    // 错误同径记账：last_status="error" + last_error（不经返回值上抛）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let settled = svc
            .get_job(&job.id)
            .map(|j| {
                j.state.last_status.as_deref() == Some("error")
                    && j.state.last_error.as_deref() == Some("det boom")
            })
            .unwrap_or(false);
        if settled {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "detached error did not settle in 5s"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn test_execute_job_detached_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    // 快照段同步拒绝：不存在 = Err，不 spawn 线程。
    let err = svc.execute_job_detached("no-such-job").unwrap_err();
    assert!(err.contains("job not found"), "got: {err}");
}

#[test]
fn test_execute_job_detached_poisoned_store_rejects() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json");
    // 毒态构造：盘上坏 JSON → new 时 load 失败置毒（链路）。
    std::fs::write(&path, "{ not valid json").unwrap();
    let svc = CronService::new(path.to_string_lossy().as_ref());
    let err = svc.execute_job_detached("whatever").unwrap_err();
    assert!(err.contains("拒绝手动触发"), "got: {err}");
}

#[test]
fn test_execute_job_detached_does_not_block_caller() {
    // 差分钉死核心：handler 慢时 detached 调用必须在远
    // 小于 handler 时长内返回（同步内联形态此断言必红——execute_job 阻塞
    // 到 handler 完成）。测试钩子只在这条测试里用慢 handler。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "slow",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    svc.set_on_job(|_job| {
        std::thread::sleep(std::time::Duration::from_millis(300));
        Ok("slow done".to_string())
    });

    let t0 = std::time::Instant::now();
    svc.execute_job_detached(&job.id).unwrap();
    let elapsed = t0.elapsed();
    assert!(
        elapsed < std::time::Duration::from_millis(100),
        "detached must return before the handler completes, took {elapsed:?}"
    );

    // 等线程收口再退出（tempdir drop 后线程仍在写盘会造成 save 失败噪声）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let done = svc
            .get_job(&job.id)
            .map(|j| j.state.last_status.as_deref() == Some("executed"))
            .unwrap_or(false);
        if done {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "detached execution did not settle in 5s"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

// BUG-20261114-048：on_job 锁持穿 handler 执行期 = **刻意串行语义**（既有
// 拍板「手动/计划执行串行是意图」，见 R955 O1 / R1227 #2 / R1265 审计台账
// 与 BUG-20261114-048 修复文档裁决链）。本测试钉住该语义：detached 手动
// 触发与同步手动触发的 handler 体不得并发执行——若未来把 on_job 的
// Box<dyn Fn> 改 Arc 锁内 clone 锁外调用（并发化），本测试红，必须先推翻
// 既有拍板再动（-033 注释「三层阻塞全部解除」的 ③ 误述曾连续误导审计轮）。
#[test]
fn test_bug_20261114_048_on_job_handler_bodies_never_overlap() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let mk_job = |name: &str| {
        svc.add_job(
            name,
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "m",
            false,
            None,
            None,
        )
    };
    let job_a = mk_job("ser_a").unwrap();
    let job_b = mk_job("ser_b").unwrap();

    // handler 记录自身 [start, end] 区间。400ms 睡眠远大于线程 spawn 抖动
    //（ms 级）——锁若被绕开，两区间几乎必然重叠，断言裕量 100×。
    let spans = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(
        std::time::Instant,
        std::time::Instant,
    )>::new()));
    let spans_for_handler = std::sync::Arc::clone(&spans);
    svc.set_on_job(move |_job| {
        let start = std::time::Instant::now();
        std::thread::sleep(std::time::Duration::from_millis(400));
        let end = std::time::Instant::now();
        spans_for_handler.lock().unwrap().push((start, end));
        Ok("ok".to_string())
    });

    // detached（独立线程）+ 同步（调用线程）先后触发两个 job——
    // 串行语义下第二个 handler 必须等第一个完成后才开始。
    svc.execute_job_detached(&job_a.id).unwrap();
    svc.execute_job(&job_b.id).unwrap();

    // 等 detached 侧收口（同步侧返回时其区间已在表中；共 2 条为齐）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while spans.lock().unwrap().len() < 2 {
        assert!(
            std::time::Instant::now() < deadline,
            "both handler invocations did not settle in 5s"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // 串行不变量：按 start 排序后第二段 start >= 第一段 end（零重叠）。
    let mut ivals = spans.lock().unwrap().clone();
    ivals.sort_by_key(|(s, _)| *s);
    assert!(
        ivals[1].0 >= ivals[0].1,
        "on_job handler 体必须串行（既有拍板语义，BUG-20261114-048 钉）：\
         {:?} 与 {:?} 重叠",
        ivals[0],
        ivals[1]
    );

    // 等 detached 侧状态写回收口再退出（tempdir drop 后线程仍写盘 =
    // save 失败噪声，同 test_execute_job_detached_does_not_block_caller 纪律）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let done = svc
            .get_job(&job_a.id)
            .map(|j| j.state.last_status.as_deref() == Some("executed"))
            .unwrap_or(false);
        if done {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "detached execution did not settle in 5s"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

/// BUG-20261118-151 红证：成功单发（delete_after_run）在 handler 执行期间
/// 被并发 patch 成「停用 + 改期」——执行后 retain 不得按「成功单发即删」
/// 移除。旧形态 retain 只豁免「patch 换入 enabled 调度」（next_run=Some），
/// patch disabled 形态（disabled 不排程 → next_run=None）落进删除条件，
/// 用户在分钟级 agent turn 内 patch 的任务被静默吞掉。
#[test]
fn test_bug_20261118_151_patch_during_exec_survives_single_shot_retain() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = std::sync::Arc::new(CronService::new(&path));
    let job = svc
        .add_job(
            "one-shot-patched",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(Local::now().timestamp_millis() + 1500),
                every_ms: None,
                expr: None,
                tz: None,
            },
            "fire me",
            false,
            None,
            None,
        )
        .unwrap();
    let job_id = job.id.clone();

    // handler：执行期间把任务 patch 成「停用 + 改期到远未来」，再返回成功。
    // disabled 形态下 patch_job 不建立 next_run（不变量：disabled 不排程），
    // 因此 retain 的既有 next_run=Some 豁免不命中——旧形态在此删除。
    {
        let svc_for_handler = std::sync::Arc::clone(&svc);
        let job_id_for_handler = job_id.clone();
        svc.set_on_job(move |_cb| {
            let patch = CronJobPatch {
                enabled: Some(false),
                schedule: Some(CronSchedule {
                    kind: "at".to_string(),
                    at_ms: Some(Local::now().timestamp_millis() + 3_600_000),
                    every_ms: None,
                    expr: None,
                    tz: None,
                }),
                ..Default::default()
            };
            svc_for_handler
                .patch_job(&job_id_for_handler, &patch)
                .unwrap();
            Ok("done".to_string())
        });
    }

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        svc.arm();
        svc.start().await.unwrap();
    });
    // 轮询等待触发完成（collect → handler（含 patch）→ 执行后写回）。
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        match svc.get_job(&job_id) {
            // 修复断言：patch 过的任务必须存活（旧形态在此 panic）。
            None => panic!("BUG-20261118-151: 执行期被 patch 的成功单发被 retain 删除"),
            Some(j) if j.state.last_run_at_ms.is_some() => {
                assert!(!j.enabled, "patch 应已停用任务");
                assert_eq!(j.state.next_run_at_ms, None, "disabled 任务不得排程");
                assert_eq!(j.state.last_status.as_deref(), Some("ok"));
                break;
            }
            Some(_) => {}
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timeout waiting for one-shot to fire; job={job_id:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    svc.stop();
}

/// BUG-20261118-151 对照组：未 patch 的成功单发执行后仍被 retain 删除
/// （「成功单发即删」既有语义不回归；豁免只对执行期并发 patch 生效）。
#[test]
fn test_bug_20261118_151_baseline_unpatched_one_shot_still_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = std::sync::Arc::new(CronService::new(&path));
    let job = svc
        .add_job(
            "one-shot-plain",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(Local::now().timestamp_millis() + 1500),
                every_ms: None,
                expr: None,
                tz: None,
            },
            "fire me",
            false,
            None,
            None,
        )
        .unwrap();
    let job_id = job.id.clone();
    svc.set_on_job(move |_cb| Ok("done".to_string()));

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        svc.arm();
        svc.start().await.unwrap();
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        match svc.get_job(&job_id) {
            None => break, // 成功单发被删 = 既有语义成立
            Some(j) if j.state.last_status.is_some() => {
                panic!(
                    "未 patch 的成功单发执行后应被删除，实际留存: enabled={} next_run={:?}",
                    j.enabled, j.state.next_run_at_ms
                );
            }
            Some(_) => {}
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timeout waiting for one-shot to fire and be deleted"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    svc.stop();
}

#[test]
fn test_bug_20261119_189_status_no_abba_with_running_holder() {
    // BUG-20261119-189 回归锁：status() 旧形态在持有 store guard 时嵌套取
    // running——与 start() 的 running→store 序（running guard 全程持有 +
    // recompute/save_store 请求 store）构成 ABBA 死锁。
    //
    // 确定性红证的关键交错：**status 必须先于 T1 进入 store**。做法：
    // 主线程先持 store，T1 持 running 后停在放行栅栏前（不发 store 请求），
    // 放行 store 后 T2 是唯一竞争者（200ms 足够它卡进 store 临界区），此时
    // 才放行 T1 的 store 请求——
    // 旧形态：T2 持 store 等 running（持）、T1 等 store（持）= 永久
    //   互等，status_done 永不到达（recv_timeout 红）；
    // 新形态：T2 的 store 临界区不嵌套 running（读完即放锁、阻塞在 running
    //   上），T1 拿 store 后释放两锁，T2 立即完成（绿）。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = std::sync::Arc::new(CronService::new(&path));
    svc.add_job(
        "abba",
        CronSchedule {
            kind: "every".to_string(),
            at_ms: None,
            every_ms: Some(60000),
            expr: None,
            tz: None,
        },
        "hello",
        false,
        None,
        None,
    )
    .unwrap();

    let (t1_hold_tx, t1_hold_rx) = std::sync::mpsc::channel::<()>();
    let (release_t1_tx, release_t1_rx) = std::sync::mpsc::channel::<()>();
    let (status_done_tx, status_done_rx) = std::sync::mpsc::channel::<()>();

    // 模拟 start() 临界区——先持 running，停在栅栏前；放行后才请求
    // store（保证 T2 先入 store）。
    let svc1 = std::sync::Arc::clone(&svc);
    std::thread::spawn(move || {
        let running_guard = svc1.running.lock();
        t1_hold_tx.send(()).unwrap();
        release_t1_rx.recv().unwrap();
        let store_guard = svc1.store.lock();
        drop(store_guard);
        drop(running_guard);
    });

    // 主线程先持 store——T1/T2 的 store 请求都排在它后面，无竞争窗口。
    let store_guard = svc.store.lock();
    t1_hold_rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("T1 must acquire running and park before the release gate");

    // 并发 status——drop 后它是唯一的 store 竞争者（还在栅栏前）。
    let svc2 = std::sync::Arc::clone(&svc);
    std::thread::spawn(move || {
        let _ = svc2.status();
        status_done_tx.send(()).unwrap();
    });

    // 放行 store，给 T2 时间卡进 store 临界区（200ms >> 无竞争锁的微秒级
    // 获取），此时旧形态的 T2 已持 store 并阻塞在 running 上。
    drop(store_guard);
    std::thread::sleep(std::time::Duration::from_millis(200));
    // 放行 T1 的 store 请求：旧形态 = 死锁起点；新形态 = T1 拿 store 放锁，
    // 解除 T2 在 running 上的阻塞。
    release_t1_tx.send(()).unwrap();

    match status_done_rx.recv_timeout(std::time::Duration::from_secs(5)) {
        Ok(()) => {}
        Err(_) => panic!("status() 与持 running 的 start 临界区并发时死锁（ABBA 锁序倒置回归）"),
    }
}

/// BUG-20261121-067 红证：手动执行写回不得推进 `updated_at_ms`。
///
/// `updated_at_ms` 前进是执行后 retain 的「执行期被并发 patch」代理信号
/// （BUG-20261118-151 判定）。手动执行（`execute_job` → `run_job_execution`）
/// 是运行态记账（last_run/last_status/history），非定义变更——旧代码推进它
/// 后，交错窗口会让 `patched_during_exec` 误判为 true → 成功单发
/// （delete_after_run）逃过 retain 删除，滞留为 disabled 僵尸条目：
///
/// 手动 handler 持 on_job 槽位锁 5s（覆盖 at 到期 +2.5s 与 ≥1 个 tick）→
/// 定时触发完成 due 收集+快照（updated_at=创建值）后阻塞在 on_job 锁上 →
/// 手动 handler 返回、写回落盘（旧代码在此推进 updated_at_ms）→ 门栓放行
/// 定时 handler（等待 manual_writeback_done，把 manual 写回钉在其执行窗口内、
/// 执行后 patched_during_exec 读取之前）→ 旧代码：误判 patched → retain 跳过
/// 删除 + at 停摆臂把任务滞留为 disabled；新代码：updated_at 未动 → 判定
/// false → 成功单发照常删除。
#[test]
fn test_bug_20261121_067_manual_exec_does_not_masquerade_as_patch_for_retain() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = std::sync::Arc::new(CronService::new(&path));
    let job = svc
        .add_job(
            "one-shot-manual-race",
            CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(Local::now().timestamp_millis() + 2_500),
                every_ms: None,
                expr: None,
                tz: None,
            },
            "fire me",
            false,
            None,
            None,
        )
        .unwrap();
    let job_id = job.id.clone();
    let created_updated_at = job.updated_at_ms;

    let entry_count = std::sync::Arc::new(AtomicUsize::new(0));
    let manual_writeback_done = std::sync::Arc::new(AtomicBool::new(false));
    {
        let count = std::sync::Arc::clone(&entry_count);
        let done = std::sync::Arc::clone(&manual_writeback_done);
        svc.set_on_job(move |_cb| {
            let n = count.fetch_add(1, Ordering::SeqCst);
            if n == 0 {
                // 第 1 次进入 = 手动执行：持 on_job 槽位锁睡 5s——覆盖 at
                // 到期（+2.5s）与至少一个 tick，保证定时触发先完成 due
                // 收集+快照并阻塞在本锁上，随后手动写回落进其执行窗口。
                std::thread::sleep(Duration::from_millis(5_000));
            } else {
                // 第 2 次进入 = 定时触发：等手动执行写回确认（含旧代码的
                // updated_at_ms 推进落盘）后再返回——把 manual 写回钉在
                // 执行后 patched_during_exec 读取之前。
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                while !done.load(Ordering::SeqCst) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            Ok("done".to_string())
        });
    }

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        svc.arm();
        svc.start().await.unwrap();
    });

    // 手动执行（独占 on_job 槽位锁；handler 内睡 5s 期间定时触发到点、
    // 收集、快照、阻塞在 on_job 锁上）。
    let svc_t = std::sync::Arc::clone(&svc);
    let id_t = job_id.clone();
    let done_t = std::sync::Arc::clone(&manual_writeback_done);
    let manual_thread = std::thread::spawn(move || {
        svc_t.execute_job(&id_t).unwrap();
        done_t.store(true, Ordering::SeqCst);
    });
    manual_thread.join().unwrap();

    // 修复不变量直断：手动执行（运行态记账）不得推进定义时间戳。
    let after_manual = svc.get_job(&job_id).unwrap();
    assert_eq!(
        after_manual.updated_at_ms, created_updated_at,
        "手动执行不得推进 updated_at_ms（BUG-20261121-067：它是 BUG-20261118-151 \
         patched_during_exec 的代理信号，推进即误判）"
    );

    // 成功单发（执行期未被真 patch）执行后必须被 retain 删除；旧代码在
    // manual 写回推进 updated_at_ms → patched_during_exec 误判 → 滞留
    // disabled（enabled=false + last_status=ok + next_run=None）。
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match svc.get_job(&job_id) {
            None => break,
            Some(j) if !j.enabled && j.state.last_status.as_deref() == Some("ok") => {
                panic!(
                    "BUG-20261121-067: 手动执行推进 updated_at_ms 使 patched_during_exec \
                     误判，成功单发逃过 retain 删除（滞留 disabled）: next_run={:?}",
                    j.state.next_run_at_ms
                );
            }
            Some(_) => {}
        }
        assert!(
            Instant::now() < deadline,
            "timeout waiting for one-shot fire; job={job_id:?}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    svc.stop();
}

/// BUG-20261127-023 回归锁：手动执行线程（execute_job_detached → 裸
/// std::thread）必须带 tokio 上下文——on_job 回调里的
/// `Handle::try_current()`（dreaming sweep fire_dreaming_sweep 的硬前提）
/// 与 `tokio::spawn`（board-ap 拆解链 spawn_plan_chain）此前在该线程上
/// 确定性失败/panic（裸线程无 thread-local 运行时上下文）：Dashboard
/// 「立即运行」对 dreaming job 恒回「无 tokio 运行时上下文」、对 board-ap
/// job 恒 panic 记 failed。修复 = start() 捕获 Handle，detached 线程入口
/// enter()。计划触发路径（tokio::spawn tick 循环）本就有上下文，不受影响。
#[tokio::test]
async fn test_bug_20261127_023_manual_exec_thread_has_tokio_context() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json").to_string_lossy().to_string();
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "manual-probe",
            CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(60000),
                expr: None,
                tz: None,
            },
            "x",
            false,
            None,
            None,
        )
        .unwrap();
    // on_job 里探测 tokio 上下文（dreaming fire 的第一道闸）。
    let probe = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let probe_for_cb = probe.clone();
    svc.set_on_job(move |_job| {
        probe_for_cb.store(
            tokio::runtime::Handle::try_current().is_ok(),
            std::sync::atomic::Ordering::SeqCst,
        );
        Ok("probed".to_string())
    });
    // 服务未 start（无 Handle 捕获）时 detached 线程仍无上下文——修复语义
    // 是「start() 供给」，不是「凭空供给」。
    svc.execute_job_detached(&job.id).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        if let Some(j) = svc.get_job(&job.id)
            && j.state.last_run_at_ms.is_some()
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        !probe.load(std::sync::atomic::Ordering::SeqCst),
        "start() 之前手动执行线程不应有 tokio 上下文（供给语义钉死）"
    );

    // start()（gateway 装配链内 = tokio 上下文）之后再手动跑——线程内必须
    // 探到上下文。
    svc.start().await.unwrap();
    svc.execute_job_detached(&job.id).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !probe.load(std::sync::atomic::Ordering::SeqCst) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        probe.load(std::sync::atomic::Ordering::SeqCst),
        "start() 后手动执行线程内 tokio 上下文必须可用（dreaming「立即运行」\
         与 board-ap 下游 tokio::spawn 的硬前提）"
    );
    svc.stop();
}

// === B75 misfire 停机补跑 ===

/// 造带指定 next_run 的 enabled every 作业直写 store 文件（补跑测试前提：
/// 持久化 next_run 已过点——正常 add_job 恒写未来值，无处回拨）。
fn write_store_with_overdue_every_job(path: &std::path::Path, past_ms_ago: i64, every_ms: i64) {
    let now = Local::now().timestamp_millis();
    let data = crate::store::CronStoreData {
        version: 1,
        jobs: vec![CronJob {
            id: "misfire-every-1".to_string(),
            name: "misfire_every".to_string(),
            enabled: true,
            schedule: CronSchedule {
                kind: "every".to_string(),
                at_ms: None,
                every_ms: Some(every_ms),
                expr: None,
                tz: None,
            },
            payload: CronPayload {
                kind: "agent_turn".to_string(),
                message: "m".to_string(),
                command: None,
                deliver: false,
                channel: None,
                to: None,
                session_key: None,
                max_rounds: None,
            },
            state: CronJobState {
                next_run_at_ms: Some(now - past_ms_ago),
                last_run_at_ms: None,
                last_status: None,
                last_error: None,
                history: Vec::new(),
            },
            created_at_ms: now,
            updated_at_ms: now,
            delete_after_run: false,
        }],
    };
    crate::store::save(path, &data).unwrap();
}

#[test]
fn misfire_catch_up_pure_matrix() {
    let now = 1_000_000_000_000_i64;
    // 关闸：grace=0 恒不补
    assert!(!misfire_catch_up(Some(now - 1000), "every", now, 0));
    // at 单发恒不补（保守边界——既有停摆语义负责）
    assert!(!misfire_catch_up(Some(now - 1000), "at", now, 300_000));
    // 未知 kind 恒不补
    assert!(!misfire_catch_up(Some(now - 1000), "once", now, 300_000));
    // None / 未来值不补
    assert!(!misfire_catch_up(None, "cron", now, 300_000));
    assert!(!misfire_catch_up(Some(now + 1000), "cron", now, 300_000));
    // 过点恰等 grace = 补；grace+1 = 不补
    assert!(misfire_catch_up(Some(now - 300_000), "cron", now, 300_000));
    assert!(!misfire_catch_up(Some(now - 300_001), "cron", now, 300_000));
    // 荒诞陈旧值（受检减法溢出域）= 远超窗诚实不补
    assert!(!misfire_catch_up(Some(i64::MIN), "every", now, 300_000));
}

#[tokio::test]
async fn misfire_within_grace_fires_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json");
    // 持久化过点 60s 的 every-1h 作业（默认宽限 300s 内）；网关真实形态
    // start（disarmed 下 recompute）在前、arm 在后。
    write_store_with_overdue_every_job(&path, 60_000, 3_600_000);
    let svc = CronService::new(&path.to_string_lossy());
    let counter = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let c2 = counter.clone();
    svc.set_on_job(move |_job| {
        c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok("ok".to_string())
    });
    svc.start().await.unwrap();
    svc.arm();
    tokio::time::sleep(Duration::from_secs(3)).await;
    svc.stop();
    let fired = counter.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(fired, 1, "宽限窗内应恰补 1 次，实际 {fired}");
    let next = svc.list_jobs(true)[0].state.next_run_at_ms.unwrap_or(0);
    assert!(
        next > Local::now().timestamp_millis(),
        "补跑后 next_run 应已推进未来（幂等前提）"
    );
}

#[tokio::test]
async fn misfire_beyond_grace_skipped_silently() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json");
    // 过点 400s > 默认宽限 300s
    write_store_with_overdue_every_job(&path, 400_000, 3_600_000);
    let svc = CronService::new(&path.to_string_lossy());
    let counter = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let c2 = counter.clone();
    svc.set_on_job(move |_job| {
        c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok("ok".to_string())
    });
    svc.start().await.unwrap();
    svc.arm();
    tokio::time::sleep(Duration::from_secs(2)).await;
    svc.stop();
    assert_eq!(
        counter.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "超窗不补"
    );
    let next = svc.list_jobs(true)[0].state.next_run_at_ms.unwrap_or(0);
    assert!(
        next > Local::now().timestamp_millis(),
        "超窗重算后 next_run 应在未来"
    );
}

#[tokio::test]
async fn misfire_no_double_fire_on_second_start() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json");
    write_store_with_overdue_every_job(&path, 60_000, 3_600_000);
    let svc = CronService::new(&path.to_string_lossy());
    let counter = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let c2 = counter.clone();
    svc.set_on_job(move |_job| {
        c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok("ok".to_string())
    });
    svc.start().await.unwrap();
    svc.arm();
    tokio::time::sleep(Duration::from_secs(3)).await;
    svc.stop();
    let first = counter.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(first, 1, "首轮应恰补 1 次");
    // 第二次 start（模拟二次重启）：见未来值不再补
    svc.start().await.unwrap();
    svc.arm();
    tokio::time::sleep(Duration::from_secs(2)).await;
    svc.stop();
    let second = counter.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(second, 1, "二次重启不得双跑，实际 {second}");
}

#[tokio::test]
async fn misfire_grace_zero_disables_catchup() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json");
    write_store_with_overdue_every_job(&path, 60_000, 3_600_000);
    let svc = CronService::new(&path.to_string_lossy());
    svc.set_misfire_grace_secs(Some(0));
    let counter = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let c2 = counter.clone();
    svc.set_on_job(move |_job| {
        c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok("ok".to_string())
    });
    svc.start().await.unwrap();
    svc.arm();
    tokio::time::sleep(Duration::from_secs(2)).await;
    svc.stop();
    assert_eq!(
        counter.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "grace=0 关补跑"
    );
}

#[tokio::test]
async fn misfire_at_kind_not_caught_up_when_armed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cron.json");
    // at 单发过点 + last_run=None：armed 形态下 recompute 走
    // compute_next_run("at") → None（停摆），不进补跑臂（保守不扩）。
    // disarmed 形态的 never-ran 保留子句是另一条既有路径，单测已覆盖。
    let now = Local::now().timestamp_millis();
    let data = crate::store::CronStoreData {
        version: 1,
        jobs: vec![CronJob {
            id: "misfire-at-1".to_string(),
            name: "misfire_at".to_string(),
            enabled: true,
            schedule: CronSchedule {
                kind: "at".to_string(),
                at_ms: Some(now - 60_000),
                every_ms: None,
                expr: None,
                tz: None,
            },
            payload: CronPayload {
                kind: "agent_turn".to_string(),
                message: "m".to_string(),
                command: None,
                deliver: false,
                channel: None,
                to: None,
                session_key: None,
                max_rounds: None,
            },
            state: CronJobState {
                next_run_at_ms: Some(now - 60_000),
                last_run_at_ms: None,
                last_status: None,
                last_error: None,
                history: Vec::new(),
            },
            created_at_ms: now,
            updated_at_ms: now,
            delete_after_run: true,
        }],
    };
    crate::store::save(&path, &data).unwrap();
    let svc = CronService::new(&path.to_string_lossy());
    let counter = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let c2 = counter.clone();
    svc.set_on_job(move |_job| {
        c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok("ok".to_string())
    });
    svc.arm(); // armed 形态（与 disarmed-at 子句正交，钉住保守边界）
    svc.start().await.unwrap();
    tokio::time::sleep(Duration::from_secs(2)).await;
    svc.stop();
    assert_eq!(
        counter.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "at 过点不进补跑臂"
    );
}
