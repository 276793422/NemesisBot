//! batch (batch 16): nemesis-cron gap tests.
//!
//! Targets the uncovered surface of `service.rs` found by auditing the
//! existing 140-test suite:
//! - `patch_job` full field matrix (only `max_rounds` was tested)
//! - `CronJobState::push_history` MAX_HISTORY cap + serde `#[serde(default)]`
//! - `add_job_ext(enabled=false)` next_run semantics
//! - fire-loop branches: `at` job with `delete_after_run=false` (disable after
//!   fire), handler error on a `delete_after_run` job (retain), history append
//! - `execute_job` error branch + "does not advance next_run" contract
//! - `compute_next_run` invalid-tz fallback, save error propagation,
//!   `toggle_job` disable asymmetry (stale next_run), whitespace validate

use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// 事件驱动等待 t1 真实进入持锁停顿窗口（消费标志置位），上限 5s
/// （BUG-20261202-036：盲 sleep 时钟假设在慢调度下断言翻转）。
fn wait_persist_delay_entered(svc: &CronService) -> bool {
    for _ in 0..5000 {
        if svc.persist_delay_entered.load(Ordering::SeqCst) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    false
}

fn every_schedule(ms: i64) -> CronSchedule {
    CronSchedule {
        kind: "every".to_string(),
        at_ms: None,
        every_ms: Some(ms),
        expr: None,
        tz: None,
    }
}

fn cron_schedule(expr: &str) -> CronSchedule {
    CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some(expr.to_string()),
        tz: None,
    }
}

fn at_schedule(at_ms: i64) -> CronSchedule {
    CronSchedule {
        kind: "at".to_string(),
        at_ms: Some(at_ms),
        every_ms: None,
        expr: None,
        tz: None,
    }
}

fn tmp_store_path(tag: &str) -> (tempfile::TempDir, String) {
    // Keep the TempDir alive in the caller; drop cleans up.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(tag).to_string_lossy().to_string();
    (dir, path)
}

// ---------------------------------------------------------------------------
// patch_job field matrix (web `tasks.cron.update` path)
// ---------------------------------------------------------------------------

#[test]
fn test_w1b_patch_job_name_and_message() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let job = svc
        .add_job("orig", every_schedule(60000), "orig msg", false, None, None)
        .unwrap();

    let patched = svc
        .patch_job(
            &job.id,
            &CronJobPatch {
                name: Some("renamed".to_string()),
                message: Some("new message".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(patched.name, "renamed");
    assert_eq!(patched.payload.message, "new message");
    // Untouched fields survive.
    assert!(!patched.payload.deliver);

    // Persisted: fresh service sees the patched values.
    let svc2 = CronService::new(&path);
    let reloaded = svc2.get_job(&job.id).unwrap();
    assert_eq!(reloaded.name, "renamed");
    assert_eq!(reloaded.payload.message, "new message");
}

#[test]
fn test_w1b_patch_job_channel_to_session_key_set_and_clear() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "j",
            every_schedule(60000),
            "m",
            true,
            Some("web"),
            Some("chat1"),
        )
        .unwrap();
    assert_eq!(job.payload.channel.as_deref(), Some("web"));
    assert_eq!(job.payload.to.as_deref(), Some("chat1"));
    assert_eq!(job.payload.session_key, None);

    // Set session_key, change channel/to.
    let patched = svc
        .patch_job(
            &job.id,
            &CronJobPatch {
                channel: Some("telegram".to_string()),
                to: Some("user9".to_string()),
                session_key: Some("agent:main:session:s1".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(patched.payload.channel.as_deref(), Some("telegram"));
    assert_eq!(patched.payload.to.as_deref(), Some("user9"));
    assert_eq!(
        patched.payload.session_key.as_deref(),
        Some("agent:main:session:s1")
    );

    // `Some("")` clears all three nullable string fields.
    let cleared = svc
        .patch_job(
            &job.id,
            &CronJobPatch {
                channel: Some(String::new()),
                to: Some(String::new()),
                session_key: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(cleared.payload.channel, None);
    assert_eq!(cleared.payload.to, None);
    assert_eq!(cleared.payload.session_key, None);
}

#[test]
fn test_w1b_patch_job_enabled_recomputes_next_run() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let job = svc
        .add_job("j", every_schedule(60000), "m", false, None, None)
        .unwrap();
    assert!(job.state.next_run_at_ms.is_some());

    // Disable via patch: next_run cleared.
    let off = svc
        .patch_job(
            &job.id,
            &CronJobPatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!off.enabled);
    assert_eq!(off.state.next_run_at_ms, None);
    // Disabled job hidden from default listing.
    assert!(svc.list_jobs(false).is_empty());
    assert_eq!(svc.list_jobs(true).len(), 1);

    // Re-enable via patch: next_run recomputed fresh (>= now).
    let before_ms = Local::now().timestamp_millis();
    let on = svc
        .patch_job(
            &job.id,
            &CronJobPatch {
                enabled: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(on.enabled);
    let next = on
        .state
        .next_run_at_ms
        .expect("re-enabled recomputes next_run");
    assert!(
        next >= before_ms,
        "next_run must be recomputed, got {}",
        next
    );
}

#[test]
fn test_w1b_patch_job_schedule_enabled_recomputes_disabled_does_not() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let job = svc
        .add_job("j", every_schedule(60000), "m", false, None, None)
        .unwrap();
    let old_next = job.state.next_run_at_ms.unwrap();

    // Enabled job: schedule patch recomputes next_run against the new schedule.
    let patched = svc
        .patch_job(
            &job.id,
            &CronJobPatch {
                schedule: Some(every_schedule(3_600_000)),
                ..Default::default()
            },
        )
        .unwrap();
    let new_next = patched.state.next_run_at_ms.unwrap();
    assert!(
        new_next > old_next,
        "1h schedule must schedule further out than 1m: {} vs {}",
        new_next,
        old_next
    );

    // Disabled job: schedule patch must NOT arm a next_run.
    svc.patch_job(
        &job.id,
        &CronJobPatch {
            enabled: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    let patched_disabled = svc
        .patch_job(
            &job.id,
            &CronJobPatch {
                schedule: Some(cron_schedule("* * * * *")),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(!patched_disabled.enabled);
    assert_eq!(
        patched_disabled.state.next_run_at_ms, None,
        "schedule patch on a disabled job must not arm next_run"
    );
}

#[test]
fn test_w1b_patch_job_not_found_err() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let err = svc.patch_job("nope", &CronJobPatch::default()).unwrap_err();
    assert!(err.contains("job not found"), "got: {}", err);
}

#[test]
fn test_w1b_cron_job_patch_serde_roundtrip() {
    // The web handler deserializes CronJobPatch from JSON — pin the wire shape.
    let patch = CronJobPatch {
        name: Some("n".to_string()),
        schedule: Some(cron_schedule("0 9 * * *")),
        message: Some("m".to_string()),
        channel: Some("web".to_string()),
        to: Some("t".to_string()),
        session_key: Some("sk".to_string()),
        enabled: Some(true),
        max_rounds: Some(Some(5)),
    };
    let json_str = serde_json::to_string(&patch).unwrap();
    let back: CronJobPatch = serde_json::from_str(&json_str).unwrap();
    assert_eq!(back.name.as_deref(), Some("n"));
    assert_eq!(
        back.schedule.as_ref().unwrap().expr.as_deref(),
        Some("0 9 * * *")
    );
    assert_eq!(back.enabled, Some(true));
    assert_eq!(back.max_rounds, Some(Some(5)));

    // Full empty patch (web sends `{}`) → Default::default() equivalent.
    let empty: CronJobPatch = serde_json::from_str("{}").unwrap();
    assert_eq!(empty.name, None);
    assert_eq!(empty.max_rounds, None);
    assert_eq!(empty.enabled, None);

    // Three-state max_rounds wire forms.
    let cleared: CronJobPatch = serde_json::from_str(r#"{"max_rounds": null}"#).unwrap();
    assert_eq!(
        cleared.max_rounds, None,
        "absent key and null are both None"
    );
    let set: CronJobPatch = serde_json::from_str(r#"{"max_rounds": 7}"#).unwrap();
    assert_eq!(set.max_rounds, Some(Some(7)));
}

// ---------------------------------------------------------------------------
// History cap + serde defaults
// ---------------------------------------------------------------------------

#[test]
fn test_w1b_push_history_caps_at_max_history() {
    let mut st = CronJobState {
        next_run_at_ms: None,
        last_run_at_ms: None,
        last_status: None,
        last_error: None,
        history: Vec::new(),
    };
    for i in 0..(MAX_HISTORY + 10) {
        st.push_history(i as i64, "ok".to_string(), None);
    }
    assert_eq!(st.history.len(), MAX_HISTORY);
    // Oldest survivors are the newest MAX_HISTORY entries: first kept = #10.
    assert_eq!(st.history[0].at_ms, 10);
    assert_eq!(st.history.last().unwrap().at_ms, (MAX_HISTORY + 9) as i64);
    // Error entries carry their error text.
    st.push_history(999, "error".to_string(), Some("boom".to_string()));
    assert_eq!(st.history.last().unwrap().status, "error");
    assert_eq!(st.history.last().unwrap().error.as_deref(), Some("boom"));
    assert_eq!(st.history.len(), MAX_HISTORY, "cap holds after error push");
}

#[test]
fn test_w1b_history_serde_default_old_store_json() {
    // Jobs persisted before `history` existed must load with empty history
    // (the `#[serde(default)]` contract), same for payload session_key/max_rounds.
    let (_dir, path) = tmp_store_path("cron.json");
    let legacy = serde_json::json!({
        "version": 1,
        "jobs": [{
            "id": "old1",
            "name": "legacy",
            "enabled": true,
            "schedule": {"kind": "every", "at_ms": null, "every_ms": 60000, "expr": null, "tz": null},
            "payload": {"kind": "agent_turn", "message": "m", "command": null,
                         "deliver": false, "channel": null, "to": null},
            "state": {"next_run_at_ms": 4102444800000i64, "last_run_at_ms": null,
                       "last_status": null, "last_error": null},
            "created_at_ms": 1,
            "updated_at_ms": 1,
            "delete_after_run": false
        }]
    });
    std::fs::write(&path, serde_json::to_string(&legacy).unwrap()).unwrap();

    let svc = CronService::new(&path);
    let jobs = svc.list_jobs(true);
    assert_eq!(jobs.len(), 1);
    assert!(
        jobs[0].state.history.is_empty(),
        "old store → empty history"
    );
    assert_eq!(jobs[0].payload.session_key, None);
    assert_eq!(jobs[0].payload.max_rounds, None);
}

#[test]
fn test_w1b_store_roundtrip_preserves_session_key_max_rounds_history() {
    let (_dir, path) = tmp_store_path("cron.json");
    {
        let svc = CronService::new(&path);
        let job = svc
            .add_job_ext(
                "j",
                every_schedule(60000),
                "m",
                true,
                Some("web"),
                Some("chat1"),
                Some("agent:main:session:sid42"),
                Some(20),
                true,
            )
            .unwrap();
        // Two manual runs → history ["executed", "error"].
        svc.set_on_job(|_j| Ok("done".to_string()));
        svc.execute_job(&job.id).unwrap();
        svc.set_on_job(|_j| Err("late failure".to_string()));
        svc.execute_job(&job.id).unwrap();
        let j = svc.get_job(&job.id).unwrap();
        assert_eq!(j.state.history.len(), 2);
        assert_eq!(j.state.history[0].status, "executed");
        assert_eq!(j.state.history[1].status, "error");
    }

    // Fresh service from the same store: everything survives.
    let svc2 = CronService::new(&path);
    let job = svc2.get_job(&svc2.list_jobs(true)[0].id.clone()).unwrap();
    assert_eq!(
        job.payload.session_key.as_deref(),
        Some("agent:main:session:sid42")
    );
    assert_eq!(job.payload.max_rounds, Some(20));
    assert_eq!(job.state.history.len(), 2);
    assert_eq!(job.state.history[1].status, "error");
    assert_eq!(job.state.history[1].error.as_deref(), Some("late failure"));
    assert_eq!(job.state.last_status.as_deref(), Some("error"));
}

// ---------------------------------------------------------------------------
// add_job_ext enabled=false
// ---------------------------------------------------------------------------

#[test]
fn test_w1b_add_job_ext_disabled_no_next_run_and_hidden_from_default_list() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let job = svc
        .add_job_ext(
            "paused",
            every_schedule(60000),
            "m",
            false,
            None,
            None,
            None,
            None,
            false,
        )
        .unwrap();
    assert!(!job.enabled);
    assert_eq!(
        job.state.next_run_at_ms, None,
        "disabled job must not be scheduled at creation"
    );
    assert!(
        svc.list_jobs(false).is_empty(),
        "hidden from default listing"
    );
    assert_eq!(
        svc.list_jobs(true).len(),
        1,
        "visible with include_disabled"
    );
    // status() must not report a nextWake for the disabled job.
    assert_eq!(svc.status()["nextWakeAtMS"], serde_json::json!(null));
}

// ---------------------------------------------------------------------------
// compute_next_run / validate edge cases
// ---------------------------------------------------------------------------

#[test]
fn test_w1b_compute_next_run_invalid_tz_uses_local() {
    let now_ms = Local::now().timestamp_millis();
    let bogus_tz = CronSchedule {
        kind: "cron".to_string(),
        at_ms: None,
        every_ms: None,
        expr: Some("0 9 * * *".to_string()),
        tz: Some("Definitely/Not_AZone".to_string()),
    };
    let next = compute_next_run(&bogus_tz, now_ms)
        .expect("invalid tz falls back to local, still schedules");
    assert!(next > now_ms);
}

#[test]
fn test_w1b_validate_schedule_whitespace_only() {
    assert!(CronService::validate_schedule("   ").is_err());
    assert!(CronService::validate_schedule("\t\n").is_err());
}

#[test]
fn test_w1b_add_job_store_write_error_propagates() {
    // Parent of the store path is a regular FILE → create_dir_all fails →
    // add_job must surface the error instead of silently dropping the job.
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker.txt");
    std::fs::write(&blocker, "i am a file").unwrap();
    let bad_path = blocker.join("cron.json").to_string_lossy().to_string();

    let svc = CronService::new(&bad_path);
    let err = svc
        .add_job("j", every_schedule(60000), "m", false, None, None)
        .unwrap_err();
    assert!(err.contains("mkdir"), "expected mkdir error, got: {}", err);
    // The job must NOT be in the in-memory store after a failed persist.
    assert!(svc.list_jobs(true).is_empty());
}

#[test]
fn test_w1b_mutators_roll_back_on_save_failure() {
    // sweep: update/patch/toggle/enable must roll their in-memory
    // mutation back when persistence fails — otherwise a caller retrying
    // after Err sees the "failed" mutation applied (toggle would flip back).
    let (_dir, path) = tmp_store_path("cron.json");
    let mut svc = CronService::new(&path);
    let job = svc
        .add_job("j", every_schedule(60000), "m", false, None, None)
        .unwrap();
    // `store_path` is a private field of CronService, reachable from this
    // child module of `service`.
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker.txt");
    std::fs::write(&blocker, "x").unwrap();
    svc.store_path = blocker.join("cron.json").to_string_lossy().to_string();

    // toggle: Err + enabled unchanged (still true).
    assert!(svc.toggle_job(&job.id).is_err());
    assert!(
        svc.get_job(&job.id).unwrap().enabled,
        "toggle rollback must restore pre-toggle state"
    );

    // patch: Err + fields unchanged.
    assert!(
        svc.patch_job(
            &job.id,
            &CronJobPatch {
                name: Some("ghost".to_string()),
                enabled: Some(false),
                ..Default::default()
            }
        )
        .is_err()
    );
    let after = svc.get_job(&job.id).unwrap();
    assert_eq!(after.name, "j", "patch rollback must restore name");
    assert!(after.enabled, "patch rollback must restore enabled");

    // update: Err + name/schedule unchanged.
    assert!(
        svc.update_job(&job.id, Some("ghost2"), Some(cron_schedule("* * * * *")))
            .is_err()
    );
    let after = svc.get_job(&job.id).unwrap();
    assert_eq!(after.name, "j", "update rollback must restore name");
    assert_eq!(
        after.schedule.kind, "every",
        "update rollback must restore schedule"
    );

    // enable(false): Err + still enabled with next_run intact.
    assert!(svc.enable_job(&job.id, false).is_err());
    let after = svc.get_job(&job.id).unwrap();
    assert!(after.enabled, "enable rollback must restore enabled");
    assert!(
        after.state.next_run_at_ms.is_some(),
        "enable rollback must restore next_run"
    );
}

// ---------------------------------------------------------------------------
// execute_job (manual "run now") contracts
// ---------------------------------------------------------------------------

#[test]
fn test_w1b_execute_job_error_status_and_history() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let job = svc
        .add_job("j", every_schedule(60000), "m", false, None, None)
        .unwrap();
    svc.set_on_job(|_j| Err("manual boom".to_string()));

    svc.execute_job(&job.id).unwrap();
    let updated = svc.get_job(&job.id).unwrap();
    assert_eq!(updated.state.last_status.as_deref(), Some("error"));
    assert_eq!(updated.state.last_error.as_deref(), Some("manual boom"));
    assert_eq!(updated.state.history.len(), 1);
    assert_eq!(updated.state.history[0].status, "error");
    assert_eq!(
        updated.state.history[0].error.as_deref(),
        Some("manual boom")
    );
}

#[test]
fn test_w1b_execute_job_does_not_advance_next_run() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let job = svc
        .add_job("j", every_schedule(3_600_000), "m", false, None, None)
        .unwrap();
    let before = job.state.next_run_at_ms.unwrap();

    svc.set_on_job(|_j| Ok("ok".to_string()));
    svc.execute_job(&job.id).unwrap();

    let updated = svc.get_job(&job.id).unwrap();
    assert_eq!(
        updated.state.next_run_at_ms,
        Some(before),
        "manual run must NOT advance the schedule (documented contract)"
    );
    assert_eq!(updated.state.last_status.as_deref(), Some("executed"));
    assert_eq!(
        updated.state.history.last().unwrap().status,
        "executed",
        "manual run history status is 'executed', not 'ok'"
    );
}

// ---------------------------------------------------------------------------
// toggle_job disable = clear next_run（反转旧钉死语义）
// ---------------------------------------------------------------------------

#[test]
fn test_w1b_toggle_disable_clears_next_run() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let job = svc
        .add_job("j", every_schedule(3_600_000), "m", false, None, None)
        .unwrap();
    let next_before = job.state.next_run_at_ms.unwrap();

    // 旧实现 toggle_job 停用不清 next_run（当时评估为
    // 「无害：fire loop + status 都按 enabled 过滤」并钉死）；实际 tasks.rs
    // 的作业 JSON 直接透传 next_run_at_ms，禁用作业带 stale 值 = UI 幻影
    // 「下次触发」。现与 enable_job / patch_job 对齐（不变量：disabled
    // 作业不排程），停用即清除。
    let now_disabled = svc.toggle_job(&job.id).unwrap();
    assert!(!now_disabled);
    let disabled = svc.get_job(&job.id).unwrap();
    assert_eq!(
        disabled.state.next_run_at_ms, None,
        "toggle_job disable must clear next_run (W1b alignment)"
    );
    // status() keeps ignoring disabled jobs either way.
    assert_eq!(svc.status()["nextWakeAtMS"], serde_json::json!(null));

    // Re-toggle recomputes fresh (gate passes: schedule can fire).
    svc.toggle_job(&job.id).unwrap();
    let re_enabled = svc.get_job(&job.id).unwrap();
    let fresh = re_enabled.state.next_run_at_ms.unwrap();
    assert!(fresh >= next_before);
    assert!(svc.status()["nextWakeAtMS"].is_number());
}

// ---------------------------------------------------------------------------
// 回归锁：触发期停用 + delete_after_run 派生
// ---------------------------------------------------------------------------

/// a：作业在 handler 执行期内被停用（pause_job 生产路径
/// ——触发期父会话已删除自动暂停，pause 落盘先于 fire loop 的 post-handler
/// 段）时，post-handler 不得为已停用作业重算 next_run—— 不变量
/// （disabled 作业不排程）必须跨「触发路径」同样成立，幻影 next_run 会
/// 持久化且跨重启存留（recompute_next_runs 只碰 enabled 作业）。
#[tokio::test]
async fn test_bug41_fire_loop_pause_in_handler_leaves_no_phantom_next_run() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let pause_handle = svc.job_pause_handle();
    let fired = Arc::new(AtomicUsize::new(0));
    let paused_out = Arc::new(AtomicUsize::new(0));
    let fired2 = fired.clone();
    let paused2 = paused_out.clone();
    svc.set_on_job(move |job: &CronJob| {
        fired2.fetch_add(1, Ordering::SeqCst);
        // 生产 语义镜像：pause 自己（enabled=false 落盘）+ 诚实 Err。
        let paused = pause_handle.pause_job(&job.id);
        paused2.store(if paused { 1 } else { 2 }, Ordering::SeqCst);
        Err("[定时任务] 已自动暂停".to_string())
    });

    let job = svc
        .add_job("pausable", every_schedule(1000), "m", false, None, None)
        .unwrap();
    assert!(job.enabled);
    assert!(job.state.next_run_at_ms.is_some());

    svc.arm();
    svc.start().await.unwrap();
    // 最多等 8s 观察首次触发（1s tick + 1s 间隔，留足慢机余量）。
    let mut observed = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if svc
            .get_job(&job.id)
            .is_some_and(|j| j.state.last_run_at_ms.is_some())
        {
            observed = true;
            break;
        }
    }
    svc.stop();

    assert!(observed, "job must have fired within the wait window");
    assert_eq!(
        paused_out.load(Ordering::SeqCst),
        1,
        "handler must have paused the job via the pause handle"
    );
    let after = svc.get_job(&job.id).expect("paused job must be retained");
    assert!(
        !after.enabled,
        "pause during handler must leave job disabled"
    );
    assert_eq!(
        after.state.next_run_at_ms, None,
        "post-handler must NOT recompute next_run for a job disabled during its own handler (W1b)"
    );
    assert_eq!(after.state.last_status.as_deref(), Some("error"));
}

/// b：delete_after_run 是 kind=="at" 的派生旗标，换调度必须
/// 重算——at→周期 改期若保留旧 true，任务首次成功触发即被 retain 静默删除
/// （周期任务无声消失）。update_job 与 patch_job 两条改期路径都钉。
#[test]
fn test_bug41_schedule_change_rederives_delete_after_run() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let job = svc
        .add_job(
            "one_shot",
            at_schedule(Local::now().timestamp_millis() + 3_600_000),
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.delete_after_run, "at 创建即带单发删除旗标");

    // update_job：at → every，旗标必须随 kind 重算为 false。
    svc.update_job(&job.id, None, Some(every_schedule(60_000)))
        .unwrap();
    let upd = svc.get_job(&job.id).unwrap();
    assert_eq!(upd.schedule.kind, "every");
    assert!(
        !upd.delete_after_run,
        "update at→every must re-derive delete_after_run=false (else first ok fire deletes the recurring job)"
    );

    // patch_job：every → cron，旗标保持 false。
    svc.patch_job(
        &job.id,
        &CronJobPatch {
            schedule: Some(cron_schedule("*/5 * * * *")),
            ..Default::default()
        },
    )
    .unwrap();
    let patched = svc.get_job(&job.id).unwrap();
    assert!(
        !patched.delete_after_run,
        "patch to cron keeps delete_after_run=false"
    );

    // 反向：周期 → at（未来时刻，过死排程闸），旗标重算回 true（单发语义恢复）。
    svc.update_job(
        &job.id,
        None,
        Some(at_schedule(Local::now().timestamp_millis() + 3_600_000)),
    )
    .unwrap();
    let back = svc.get_job(&job.id).unwrap();
    assert_eq!(back.schedule.kind, "at");
    assert!(
        back.delete_after_run,
        "update back to at re-derives delete_after_run=true"
    );
}

// ---------------------------------------------------------------------------
// Fire-loop branches (async, short waits)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_w1b_fire_loop_at_job_without_delete_disables_after_fire() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let fired = Arc::new(AtomicUsize::new(0));
    let fired2 = fired.clone();
    svc.set_on_job(move |_j| {
        fired2.fetch_add(1, Ordering::SeqCst);
        Ok("ok".to_string())
    });

    // "at" job due ~1.2s out; add_job forces delete_after_run=true for kind
    // "at", so flip it to false to hit the disable-after-fire branch.
    let job = svc
        .add_job(
            "one_shot_keep",
            at_schedule(Local::now().timestamp_millis() + 1200),
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.delete_after_run);
    {
        let mut s = svc.store.lock();
        s.jobs
            .iter_mut()
            .find(|j| j.id == job.id)
            .unwrap()
            .delete_after_run = false;
    }

    svc.arm();
    svc.start().await.unwrap();
    tokio::time::sleep(Duration::from_millis(3500)).await;
    svc.stop();

    assert!(fired.load(Ordering::SeqCst) >= 1, "job must have fired");
    let after = svc.get_job(&job.id).expect("non-delete at job is retained");
    assert!(
        !after.enabled,
        "fired at-job without delete_after_run disables itself"
    );
    assert_eq!(after.state.next_run_at_ms, None);
    assert_eq!(after.state.last_status.as_deref(), Some("ok"));
    assert_eq!(after.state.history.len(), 1);
}

#[tokio::test]
async fn test_w1b_fire_loop_delete_after_run_error_keeps_job() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    svc.set_on_job(|_j| Err("handler exploded".to_string()));

    // delete_after_run "at" job whose handler FAILS must be retained —
    // the retain guard requires last_status == "ok" before removal.
    let job = svc
        .add_job(
            "failing_one_shot",
            at_schedule(Local::now().timestamp_millis() + 1200),
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.delete_after_run);

    svc.arm();
    svc.start().await.unwrap();
    tokio::time::sleep(Duration::from_millis(3500)).await;
    svc.stop();

    let after = svc
        .get_job(&job.id)
        .expect("failed delete_after_run job must NOT be removed");
    assert_eq!(after.state.last_status.as_deref(), Some("error"));
    assert_eq!(after.state.last_error.as_deref(), Some("handler exploded"));
    assert_eq!(after.state.history.len(), 1);
    assert_eq!(after.state.history[0].status, "error");
    // 留证必须伴随停摆——enabled=true + 过期 at_ms 的僵尸
    // 会在下次启动被 recompute_next_runs 的 子句复活，每次重启重放。
    assert!(
        !after.enabled,
        "failed delete_after_run job must be disabled (evidence kept, no restart replay)"
    );
    assert_eq!(after.state.next_run_at_ms, None);
}

#[tokio::test]
async fn test_w1b_fire_loop_appends_history_entries() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    svc.set_on_job(|_j| Ok("ok".to_string()));
    let job = svc
        .add_job("ticker", every_schedule(1000), "m", false, None, None)
        .unwrap();

    svc.arm();
    svc.start().await.unwrap();
    tokio::time::sleep(Duration::from_millis(3300)).await;
    svc.stop();

    let after = svc.get_job(&job.id).unwrap();
    assert!(
        after.state.history.len() >= 2,
        "1s-interval job over ~3s must record >=2 history entries, got {}",
        after.state.history.len()
    );
    for rec in &after.state.history {
        assert_eq!(rec.status, "ok");
        assert!(rec.error.is_none());
    }
    // History is chronological (newest last): at_ms non-decreasing.
    for w in after.state.history.windows(2) {
        assert!(w[0].at_ms <= w[1].at_ms, "history must be ordered");
    }
    // last_run tracks the newest history entry.
    assert_eq!(
        after.state.last_run_at_ms,
        Some(after.state.history.last().unwrap().at_ms)
    );
}

// ---------------------------------------------------------------------------
// 触发循环落盘失败存活语义
// ---------------------------------------------------------------------------
// 此前三处 `let _ = save_store_to_path`（pause_job / collect_and_reset_due /
// 执行后状态写回）静默吞错。修复为 warn 留痕（不改控制流）。本测试锁住
// 失败路径的**存活语义**：store 落盘持续失败（路径被同名目录顶替）时，
// 触发循环必须照常收集 due、调用 handler、推进内存状态、完成单发收尾
// （retain 删除）——落盘失败不得阻断调度循环，也不得 panic。

#[tokio::test]
async fn test_fire_loop_survives_persist_failure() {
    let (_dir, path) = tmp_store_path("cron_persist_fail.json");
    let svc = CronService::new(&path);

    let fired = Arc::new(AtomicUsize::new(0));
    let fired_c = fired.clone();
    svc.set_on_job(move |_j| {
        fired_c.fetch_add(1, Ordering::SeqCst);
        Ok("ok".to_string())
    });

    // at 单发（delete_after_run 派生 true）：落盘失败的路径上，本次触发的
    // 完整收尾（last_status=ok → retain 删除）必须仍然在内存层面完成。
    let at_ms = chrono::Local::now().timestamp_millis() + 200;
    let job = svc
        .add_job(
            "one_shot_persist_fail",
            at_schedule(at_ms),
            "m",
            false,
            None,
            None,
        )
        .unwrap();
    assert!(job.state.next_run_at_ms.is_some());

    svc.arm();
    svc.start().await.unwrap();

    // 服务已 start（初始 save 成功）后把 store 文件顶替成同名目录——
    // write_file_atomic 从此恒失败（create_dir_all 目标被文件占位 / open 失败）。
    // Windows 删除挂起幻影纪律：AV/索引器短暂持有刚写完的 store 文件时，
    // remove「成功」后名字仍可 delete-pending 残留，紧随的 create_dir 撞
    // ERROR_ACCESS_DENIED（R812 实录：全量 battery 后 0.3s panic）——两步
    // 合在同一退避重试循环，create_dir 成功才算顶替完成。
    let mut toppled = false;
    let path_ref = std::path::Path::new(&path);
    for attempt in 0..10u32 {
        if path_ref.is_file() {
            let _ = std::fs::remove_file(path_ref);
        }
        match std::fs::create_dir(path_ref) {
            Ok(()) => {
                toppled = true;
                break;
            }
            // PermissionDenied = delete-pending 残留（或 AV 瞬时句柄）；
            // AlreadyExists = 上轮 remove 未生效——都退避后重来。
            Err(e)
                if e.kind() == std::io::ErrorKind::PermissionDenied
                    || e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => panic!("store 文件顶替失败: {e}"),
        }
        std::thread::sleep(Duration::from_millis(100 * (attempt as u64 + 1)));
    }
    assert!(
        toppled,
        "store 文件顶替为目录失败（Windows 删除挂起窗口耗尽）: {}",
        path_ref.display()
    );

    // tick 间隔 1s；等 2.5s 保证至少一次 tick 扫到 due（at_ms=+200ms 早过期）。
    tokio::time::sleep(Duration::from_millis(2500)).await;
    svc.stop();

    // 存活语义三断言：handler 被调、单发收尾（内存删除）完成、服务状态健康。
    assert_eq!(
        fired.load(Ordering::SeqCst),
        1,
        "落盘失败必须不阻断触发（handler 恰好执行一次）"
    );
    assert!(
        svc.get_job(&job.id).is_none(),
        "成功单发的内存收尾（delete_after_run retain）必须在落盘失败下照常完成"
    );
    assert_eq!(svc.status()["enabled"], false, "stop 后服务必须停机");
}

#[test]
fn test_w1b_mutator_save_window_cannot_clobber_concurrent_ok_effect() {
    // 红证：(update_job) 在「mutate 后 drop 锁 → save」
    // 的窗口内，(patch_job) 可完成 mutate+save（整 store 快照包含 的
    // mutation 并成功落盘、返回 Ok）；随后 的 save 失败回滚把 已 Ok
    // 的效果从内存抹掉——Ok 方效果丢失 + 内存/盘分叉。修复后 save 与
    // mutate 同锁， 必须排在 完整临界区之后（红断言转绿）。
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = Arc::new(CronService::new(&path));
    let job = svc
        .add_job("j", every_schedule(60000), "m", false, None, None)
        .unwrap();

    // 回归锁（修复后语义）：mutator 的 mutate→save→回滚
    // 全程持同一把 store 锁，save 窗口内并发 mutator 物理上只能排队到临界
    // 区之后——修复前「 update 落盘失败回滚抹掉 已 Ok patch」的交错
    // 可达（红证left:"j" right:"t2-name"， 借 drop-锁-再-save 的
    // 缝隙插队 Ok）；修复后 在 的持锁 save 停顿窗口内发起也必须等
    // 临界区（含回滚）完成，其 Ok 干净落在回滚后的状态上，clobber 结
    // 构性不可达。
    // 事件驱动等 真实进入持锁 save 停顿窗口（此刻 排队等 store 锁）；
    // 盲 sleep 时钟假设在慢调度下让 先消费旗标 → 断言翻转假红
    // （BUG-20261202-036）。 走完临界区后 才 mutate+save（旗标
    // 已被消费光）→ Ok。旗标若移到 之后：主线程自身会阻塞在 的锁
    // 竞争上，永远无法在 save 期间 arm——那正是修复后的世界。
    svc.persist_delay_ms.store(1000, Ordering::SeqCst);
    svc.persist_fail_next.store(true, Ordering::SeqCst);

    let svc1 = Arc::clone(&svc);
    let job_id = job.id.clone();
    let t1 = std::thread::spawn(move || {
        svc1.update_job(
            &job_id,
            Some("t1-rename"),
            Some(cron_schedule("*/5 * * * *")),
        )
    });

    assert!(
        wait_persist_delay_entered(&svc),
        "T1 必须在超时内进入持锁 save 停顿窗口"
    );

    // patch（修复后形态：阻塞排队到 完整临界区之后才执行）。
    let patched = svc.patch_job(
        &job.id,
        &CronJobPatch {
            name: Some("t2-name".to_string()),
            ..Default::default()
        },
    );
    assert!(patched.is_ok(), "T2 patch 必须最终成功返回 Ok");

    let r1 = t1.join().unwrap();
    assert!(r1.is_err(), "T1 update 必须经注入的落盘失败返回 Err");

    // 不变量：Ok 方的效果必须存活，Err 方的效果必须不生效。
    let after = svc.get_job(&job.id).unwrap();
    assert_eq!(
        after.name, "t2-name",
        "BUG-20261103-331: T2 已 Ok 的 patch 不得被 T1 失败落盘的回滚抹掉"
    );
    assert_eq!(
        after.schedule.kind, "every",
        "T1 失败的 update 不得生效（回滚语义）"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261202-036 回归锁：慢启动线程下测试仍确定性
// ---------------------------------------------------------------------------

/// 模拟慢调度：t1 从 spawn 到拿锁延迟 300ms（超旧形态盲 sleep(200ms) 等待
/// 窗口）——修复前 patch 先消费 delay/fail 旗标（patched=Err、t1=Ok），
/// 断言翻转假红；修复后事件驱动等待 t1 真实进窗，结果确定性不变。
#[test]
fn test_w1b_mutator_save_window_slow_t1_thread_still_deterministic() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = Arc::new(CronService::new(&path));
    let job = svc
        .add_job("j", every_schedule(60000), "m", false, None, None)
        .unwrap();

    svc.persist_delay_ms.store(200, Ordering::SeqCst);
    svc.persist_fail_next.store(true, Ordering::SeqCst);

    let svc1 = Arc::clone(&svc);
    let job_id = job.id.clone();
    let t1 = std::thread::spawn(move || {
        // 模拟慢调度（线程 spawn 到拿锁的延迟 > 旧盲 sleep 窗口）。
        std::thread::sleep(Duration::from_millis(300));
        svc1.update_job(
            &job_id,
            Some("t1-rename"),
            Some(cron_schedule("*/5 * * * *")),
        )
    });

    assert!(
        wait_persist_delay_entered(&svc),
        "T1 必须在超时内进入持锁 save 停顿窗口"
    );

    let patched = svc.patch_job(
        &job.id,
        &CronJobPatch {
            name: Some("t2-name".to_string()),
            ..Default::default()
        },
    );
    assert!(patched.is_ok(), "T2 patch 必须最终成功返回 Ok");

    let r1 = t1.join().unwrap();
    assert!(r1.is_err(), "T1 update 必须经注入的落盘失败返回 Err");

    let after = svc.get_job(&job.id).unwrap();
    assert_eq!(
        after.name, "t2-name",
        "BUG-20261202-036: 慢启动 t1 下 T2 已 Ok 的 patch 不得被翻转"
    );
    assert_eq!(
        after.schedule.kind, "every",
        "T1 失败的 update 不得生效（回滚语义）"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261113-132: execute_job_detached 线程名截断必须走 char 边界
// ---------------------------------------------------------------------------

#[test]
fn test_bug_cjk_job_id_detached_execute_no_panic() {
    let (_dir, path) = tmp_store_path("cron.json");

    // 手工落一个含多字节 UTF-8 id 的 store：生产 id 恒为 generate_id() 的
    // hex（ASCII），但 store 是用户可编辑持久化面（legacy 迁移机制的存在即
    // 证明手编/外部写入的 store 在野外存在），合法 UTF-8 id 不得 panic。
    // 「abc任务xyz」共 12 字节：任=bytes 3-5、务=bytes 6-8 —— 字节偏移 8
    // 不是 char 边界，旧实现 `&id[..len.min(8)]` 在此 panic（calling thread
    // 崩，web tasks.cron.run handler 直接失败）。
    let cjk_id = "abc任务xyz".to_string();
    let job = CronJob {
        id: cjk_id.clone(),
        name: "cjk-id".to_string(),
        enabled: true,
        schedule: every_schedule(3_600_000),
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
            next_run_at_ms: Some(i64::MAX / 2), // 永不到期，排除 fire 干扰
            last_run_at_ms: None,
            last_status: None,
            last_error: None,
            history: vec![],
        },
        created_at_ms: 0,
        updated_at_ms: 0,
        delete_after_run: false,
    };
    crate::store::save(
        std::path::Path::new(&path),
        &CronStoreData {
            version: 1,
            jobs: vec![job],
        },
    )
    .unwrap();

    let svc = CronService::new(&path);
    // 旧实现在线程名构造处 panic → 本测试进程直接崩；修复后恒 Ok。
    svc.execute_job_detached(&cjk_id)
        .expect("多字节 UTF-8 id 的 detached 执行必须被接受（无 handler=executed 记账）");

    // detached 线程异步做 mutate+save；给一个短暂窗口让其收尾再清 tempdir，
    // 避免 Windows 上 TempDir 清理撞进行中的落盘句柄（断言不依赖该写回）。
    std::thread::sleep(Duration::from_millis(200));
}

// ---------------------------------------------------------------------------
// BUG-20261122-041：stop() 后触发循环必须终止（gateway 停机收口契约）
// ---------------------------------------------------------------------------

/// 判别形态：停机前作业正常 fire 一次（证明循环活着），stop() 后新增的
/// 即将到期作业在 ≥2 个 tick 窗口内**永不 fire**。此前 stop() 全仓零调用
/// （gateway 停机序列漏收口），循环 detached 横跨 drain+teardown 排空窗
/// 继续注入 turn / 写盘；本契约是停机接线的行为锚点。
#[tokio::test]
async fn test_w1b_stop_terminates_fire_loop_no_fires_after_stop() {
    let (_dir, path) = tmp_store_path("cron.json");
    let svc = CronService::new(&path);
    let fired = Arc::new(AtomicUsize::new(0));
    let fired2 = fired.clone();
    svc.set_on_job(move |_j| {
        fired2.fetch_add(1, Ordering::SeqCst);
        Ok("ok".to_string())
    });

    // 停机前作业：~1.2s 后到期，at 作业 fire 后自删（delete_after_run
    // 默认 true），不给停机后的观测窗口留噪声。
    svc.add_job(
        "pre_stop",
        at_schedule(Local::now().timestamp_millis() + 1200),
        "m",
        false,
        None,
        None,
    )
    .unwrap();

    svc.arm();
    svc.start().await.unwrap();
    let mut waited = 0u64;
    while fired.load(Ordering::SeqCst) == 0 && waited < 5000 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        waited += 100;
    }
    assert_eq!(
        fired.load(Ordering::SeqCst),
        1,
        "pre-stop job must fire exactly once"
    );

    // 停机收口。之后补一个 300ms 后到期的作业：循环已死则永不 fire；
    // 回归形态（循环仍活）下 1s tick 会收集它 → fired=2，断言必红。
    svc.stop();
    svc.add_job(
        "post_stop",
        at_schedule(Local::now().timestamp_millis() + 300),
        "m",
        false,
        None,
        None,
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(
        fired.load(Ordering::SeqCst),
        1,
        "no fires may happen after stop()"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261124-016：add_job_internal 摘除+登记并发原子性
// ---------------------------------------------------------------------------

// save 失败时整体快照回滚：旧同名作业保留（未被摘除）、新作业不出现、
// store 与失败前逐字节同态（Err 必须意味着「没换成」，011 语义加强版）。
#[test]
fn test_bug_20261124_016_internal_replace_rolls_back_atomically_on_save_failure() {
    let (_dir, path) = tmp_store_path("cron-016-rollback.json");
    let svc = CronService::new(&path);
    svc.add_job_internal(
        "board-ap:16",
        every_schedule(60000),
        "old",
        false,
        None,
        None,
        None,
        None,
        true,
    )
    .unwrap();
    let before_jobs = svc.list_jobs(true);

    svc.persist_fail_next.store(true, Ordering::SeqCst);
    let err = svc
        .add_job_internal(
            "board-ap:16",
            every_schedule(60000),
            "new",
            false,
            None,
            None,
            None,
            None,
            true,
        )
        .unwrap_err();
    assert!(err.contains("test-injected"), "unexpected error: {err}");

    let after_jobs = svc.list_jobs(true);
    // CronJob 无 PartialEq derive（生产类型不为测试加），序列化值比对等价。
    assert_eq!(
        serde_json::to_value(&before_jobs).unwrap(),
        serde_json::to_value(&after_jobs).unwrap(),
        "failed replace must leave store untouched (old job survives, no new job)"
    );
    let same_name: Vec<_> = after_jobs
        .iter()
        .filter(|j| j.name == "board-ap:16")
        .collect();
    assert_eq!(same_name.len(), 1);
    assert_eq!(same_name[0].payload.message, "old");
}

// 并发同名挂载恒单份：摘除+登记合并进单锁临界区后，交错线程的「收集」
// 不可再落在他人「摘除后、登记前」的窗口（旧三锁段形态的双挂路径）。
// 无钩子循环交错：绿向由临界区结构确定性保证；红向（旧形态 collect/
// remove/add 三段分离）在本机交错下高概率双挂。
#[test]
fn test_bug_20261124_016_concurrent_same_name_arm_yields_single_job() {
    let (_dir, path) = tmp_store_path("cron-016-race.json");
    let svc = std::sync::Arc::new(CronService::new(&path));
    svc.add_job_internal(
        "board-ap:17",
        every_schedule(60000),
        "seed",
        false,
        None,
        None,
        None,
        None,
        true,
    )
    .unwrap();

    for round in 0..40 {
        let mut handles = Vec::new();
        for i in 0..2 {
            let svc = std::sync::Arc::clone(&svc);
            handles.push(std::thread::spawn(move || {
                svc.add_job_internal(
                    "board-ap:17",
                    every_schedule(60000),
                    &format!("r{round}-t{i}"),
                    false,
                    None,
                    None,
                    None,
                    None,
                    true,
                )
                .unwrap()
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let n = svc
            .list_jobs(true)
            .iter()
            .filter(|j| j.name == "board-ap:17")
            .count();
        assert_eq!(
            n, 1,
            "round {round}: concurrent same-name arm must yield exactly one job, got {n}"
        );
    }
}
