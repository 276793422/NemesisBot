//! Extra coverage tests for the Forge WebSocket handler.
//!
//! Mirrors the helpers used in `tests.rs` so we can construct
//! `RequestContext` instances with a temp workspace. The Forge
//! handler is pure business logic that reads/writes on-disk JSON
//! files, so we exercise every `handle_cmd` arm below.

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

// Test infrastructure (mirror of tests.rs)

/// 最小 AppState（workspace/home 可选；estop 缺省 None——急停用例经
/// `Arc::get_mut` 覆盖，构造期引用计数为 1 必成功）。
fn base_app_state(ws: Option<String>) -> Arc<AppState> {
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: ws.clone(),
        home: ws.clone(),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: None,
        memory_manager: None,
        forge: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster: None,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        #[cfg(feature = "workflow")]
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: Arc::new(()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    })
}

fn ctx_from_state(state: Arc<AppState>, ws: Option<String>) -> RequestContext {
    RequestContext {
        session_id: "test-session".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: ws.clone(),
        home: ws,
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

fn make_ctx(dir: &tempfile::TempDir) -> RequestContext {
    let ws = dir.path().to_string_lossy().to_string();
    ctx_from_state(base_app_state(Some(ws.clone())), Some(ws))
}

fn make_ctx_no_workspace() -> RequestContext {
    ctx_from_state(base_app_state(None), None)
}

fn write_config(workspace: &Path) {
    let config = nemesis_config::Config::default();
    let json = serde_json::to_string_pretty(&config).unwrap();
    std::fs::write(workspace.join("config.json"), json).unwrap();
}

fn ensure_config_dir(workspace: &Path) {
    std::fs::create_dir_all(workspace.join("config")).unwrap();
}

fn write_forge_config(workspace: &Path, json: serde_json::Value) {
    ensure_config_dir(workspace);
    let path = workspace.join("config").join("config.forge.json");
    let pretty = serde_json::to_string_pretty(&json).unwrap();
    std::fs::write(&path, pretty).unwrap();
}

fn forge_dir(workspace: &Path) -> std::path::PathBuf {
    workspace.join("forge")
}

/// Write a single experience line to `forge/experiences/experiences.jsonl`.
fn write_experience_line(workspace: &Path, line: &serde_json::Value) {
    let dir = forge_dir(workspace).join("experiences");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("experiences.jsonl");
    let mut existing = std::fs::read_to_string(&path).unwrap_or_default();
    if !existing.is_empty() && !existing.ends_with('\n') {
        existing.push('\n');
    }
    existing.push_str(&line.to_string());
    existing.push('\n');
    std::fs::write(&path, existing).unwrap();
}

/// Construct a single CollectedExperience record matching what
/// `reflect` deserializes.
fn sample_experience(id: &str, success: bool) -> serde_json::Value {
    serde_json::json!({
        "experience": {
            "id": id,
            "tool_name": "shell",
            "input_summary": "echo hi",
            "output_summary": "hi",
            "success": success,
            "duration_ms": 120,
            "timestamp": "2026-06-16T10:00:00Z",
            "session_key": "sess-1",
        },
        "dedup_hash": "fake-hash",
    })
}

// Module metadata

#[test]
fn test_module_name() {
    let handler = forge::ForgeHandler::new();
    assert_eq!(handler.module_name(), "forge");
}

// require_home / require_workspace error paths

#[tokio::test]
async fn test_status_no_workspace_returns_error() {
    let handler = forge::ForgeHandler::new();
    let ctx = make_ctx_no_workspace();
    let err = handler.handle_cmd("status", None, &ctx).await.unwrap_err();
    assert!(
        err.contains("not configured"),
        "expected not-configured error, got: {}",
        err
    );
}

#[tokio::test]
async fn test_stats_no_workspace_returns_error() {
    let handler = forge::ForgeHandler::new();
    let ctx = make_ctx_no_workspace();
    let err = handler.handle_cmd("stats", None, &ctx).await.unwrap_err();
    assert!(
        err.contains("not configured"),
        "expected not-configured error, got: {}",
        err
    );
}

// status

#[tokio::test]
async fn test_status_missing_config_returns_error() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    // Write a malformed config.json -> load_config fails to parse.
    std::fs::write(dir.path().join("config.json"), "not valid json {{{").unwrap();
    let ctx = make_ctx(&dir);
    let err = handler.handle_cmd("status", None, &ctx).await.unwrap_err();
    assert!(
        err.contains("failed to load config"),
        "expected config load error, got: {}",
        err
    );
}

#[tokio::test]
async fn test_status_no_forge_dir_returns_zeros() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("status", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(!result["enabled"].as_bool().unwrap());
    assert!(!result["running"].as_bool().unwrap());
    assert!(result["started_at"].is_null());
    assert!(!result["forge_dir_exists"].as_bool().unwrap());
    assert_eq!(result["experience_count"], 0);
    assert_eq!(result["reflection_count"], 0);
    assert_eq!(result["artifact_count"], 0);
    assert_eq!(result["cycle_count"], 0);
    // learning_enabled comes from forge instance — None here, defaults to false.
    assert!(!result["learning_enabled"].as_bool().unwrap());
}

#[tokio::test]
async fn test_status_reads_forge_config_file() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    // Use a non-default interval to prove the file is being read.
    write_forge_config(
        dir.path(),
        serde_json::json!({
            "enabled": true,
            "reflection": { "interval_secs": 1234 },
            "storage": { "cleanup_interval_secs": 9876 },
        }),
    );
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("status", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["reflection_interval_secs"], 1234);
    assert_eq!(result["cleanup_interval_secs"], 9876);
}

#[tokio::test]
async fn test_status_counts_files_in_forge_dir() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    // 2 experiences
    write_experience_line(dir.path(), &sample_experience("e1", true));
    write_experience_line(dir.path(), &sample_experience("e2", false));

    // 1 reflection report
    let reflections_dir = forge_dir(dir.path()).join("reflections");
    std::fs::create_dir_all(&reflections_dir).unwrap();
    std::fs::write(
        reflections_dir.join("reflection_2026-06-16_100000.md"),
        "# Report",
    )
    .unwrap();

    // 1 registry artifact
    let registry_path = forge_dir(dir.path()).join("registry.json");
    std::fs::write(
        &registry_path,
        serde_json::to_string_pretty(&serde_json::json!([
            { "id": "a-1", "status": "Active" }
        ]))
        .unwrap(),
    )
    .unwrap();

    // 1 learning cycle
    let cycle_dir = forge_dir(dir.path()).join("learning").join("2026-06");
    std::fs::create_dir_all(&cycle_dir).unwrap();
    std::fs::write(
        cycle_dir.join("cycles.jsonl"),
        serde_json::json!({ "id": "c-1" }).to_string() + "\n",
    )
    .unwrap();

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("status", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["experience_count"], 2);
    assert_eq!(result["reflection_count"], 1);
    assert_eq!(result["artifact_count"], 1);
    assert_eq!(result["cycle_count"], 1);
    assert!(result["forge_dir_exists"].as_bool().unwrap());
}

// stats

#[tokio::test]
async fn test_stats_missing_config_returns_error() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    // Write malformed config so load_config fails.
    std::fs::write(dir.path().join("config.json"), "{ broken").unwrap();
    let ctx = make_ctx(&dir);
    let err = handler.handle_cmd("stats", None, &ctx).await.unwrap_err();
    assert!(err.contains("failed to load config"));
}

#[tokio::test]
async fn test_stats_default_values() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("stats", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(!result["enabled"].as_bool().unwrap());
    assert_eq!(result["experiences"]["total"], 0);
    assert_eq!(result["experiences"]["success"], 0);
    assert_eq!(result["experiences"]["failure"], 0);
    assert_eq!(result["reflections"]["total"], 0);
    assert!(result["reflections"]["latest"].is_null());
    assert_eq!(result["artifacts"]["total"], 0);
    assert_eq!(result["artifacts"]["active"], 0);
    assert_eq!(result["artifacts"]["observing"], 0);
    assert_eq!(result["cycles"]["total"], 0);
    assert!(result["cycles"]["last"].is_null());

    // Config section reflects default ForgeConfig.
    assert!(result["config"]["learning_enabled"].is_boolean());
}

#[tokio::test]
async fn test_stats_with_experience_and_artifacts() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    // 2 successes + 1 failure on `shell`, 1 success on `web`.
    write_experience_line(dir.path(), &sample_experience("e1", true));
    write_experience_line(dir.path(), &sample_experience("e2", true));
    write_experience_line(dir.path(), &sample_experience("e3", false));
    let mut web_exp = sample_experience("e4", true);
    web_exp["experience"]["tool_name"] = serde_json::json!("web");
    write_experience_line(dir.path(), &web_exp);

    // Artifacts: 2 Active + 1 Observing + 1 other status.
    let registry_path = forge_dir(dir.path()).join("registry.json");
    std::fs::write(
        &registry_path,
        serde_json::to_string_pretty(&serde_json::json!([
            { "id": "a-1", "status": "Active" },
            { "id": "a-2", "status": "Active" },
            { "id": "a-3", "status": "Observing" },
            { "id": "a-4", "status": "Disabled" }
        ]))
        .unwrap(),
    )
    .unwrap();

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("stats", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["experiences"]["total"], 4);
    assert_eq!(result["experiences"]["success"], 3);
    assert_eq!(result["experiences"]["failure"], 1);

    let tools = result["experiences"]["tools"].as_object().unwrap();
    assert!(tools.contains_key("shell"));
    assert!(tools.contains_key("web"));
    let shell = &tools["shell"];
    assert_eq!(shell["count"], 3);
    assert_eq!(shell["success"], 2);
    assert_eq!(shell["failure"], 1);

    assert_eq!(result["artifacts"]["total"], 4);
    assert_eq!(result["artifacts"]["active"], 2);
    assert_eq!(result["artifacts"]["observing"], 1);
}

#[tokio::test]
async fn test_stats_finds_latest_reflection() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let reflections_dir = forge_dir(dir.path()).join("reflections");
    std::fs::create_dir_all(&reflections_dir).unwrap();
    let path = reflections_dir.join("reflection_2026-06-16_100000.md");
    std::fs::write(&path, "# Report").unwrap();

    // Wait briefly so mtime is non-zero and deterministic comparison is possible.
    std::thread::sleep(std::time::Duration::from_millis(20));
    let later_path = reflections_dir.join("reflection_2026-06-16_100001.md");
    std::fs::write(&later_path, "# Newer").unwrap();

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("stats", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["reflections"]["total"], 2);
    let latest = &result["reflections"]["latest"];
    assert_eq!(
        latest["name"].as_str().unwrap(),
        "reflection_2026-06-16_100001.md"
    );
}

// experiences.stats

#[tokio::test]
async fn test_experiences_stats_no_file_returns_zeros() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("experiences.stats", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["total"], 0);
    assert!(result["tools"].as_object().unwrap().is_empty());
    assert!(result["recent"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_experiences_stats_with_data() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    write_experience_line(dir.path(), &sample_experience("e1", true));
    write_experience_line(dir.path(), &sample_experience("e2", false));

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("experiences.stats", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["total"], 2);
    assert_eq!(result["success"], 1);
    assert_eq!(result["failure"], 1);
    let tools = result["tools"].as_object().unwrap();
    assert_eq!(tools["shell"]["count"], 2);
    let recent = result["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 2);
    // Most recent entry should be the last line written.
    assert_eq!(recent.last().unwrap()["id"].as_str().unwrap(), "e2");
}

// reflections.list / reflections.latest

#[tokio::test]
async fn test_reflections_list_no_dir() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("reflections.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["reports"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_reflections_list_with_files() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let rd = forge_dir(dir.path()).join("reflections");
    std::fs::create_dir_all(&rd).unwrap();
    std::fs::write(rd.join("reflection_2026-06-15_100000.md"), "# a").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(rd.join("reflection_2026-06-16_100000.md"), "# b").unwrap();
    // Non-md file should be filtered out.
    std::fs::write(rd.join("notes.txt"), "ignore me").unwrap();

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("reflections.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let reports = result["reports"].as_array().unwrap();
    assert_eq!(reports.len(), 2);
    // Sorted desc by modified time, so 06-16 should come first.
    assert_eq!(
        reports[0]["name"].as_str().unwrap(),
        "reflection_2026-06-16_100000.md"
    );
    assert_eq!(reports[0]["date"].as_str().unwrap(), "2026-06-16");
    assert!(reports[0]["modified"].as_str().unwrap().contains("T"));
    assert_eq!(reports[0]["size"], 3_u64);
}

#[tokio::test]
async fn test_reflections_latest_no_dir() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("reflections.latest", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(!result["found"].as_bool().unwrap());
    assert_eq!(result["content"].as_str().unwrap(), "");
}

#[tokio::test]
async fn test_reflections_latest_with_file() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let rd = forge_dir(dir.path()).join("reflections");
    std::fs::create_dir_all(&rd).unwrap();
    std::fs::write(rd.join("reflection_2026-06-16_100000.md"), "# hello world").unwrap();

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("reflections.latest", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["found"].as_bool().unwrap());
    assert_eq!(
        result["name"].as_str().unwrap(),
        "reflection_2026-06-16_100000.md"
    );
    assert_eq!(result["content"].as_str().unwrap(), "# hello world");
}

#[tokio::test]
async fn test_reflections_latest_empty_dir_returns_not_found() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let rd = forge_dir(dir.path()).join("reflections");
    std::fs::create_dir_all(&rd).unwrap();

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("reflections.latest", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(!result["found"].as_bool().unwrap());
}

// cycles.list

#[tokio::test]
async fn test_cycles_list_no_dir() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("cycles.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["cycles"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_cycles_list_with_data() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let month_dir = forge_dir(dir.path()).join("learning").join("2026-06");
    std::fs::create_dir_all(&month_dir).unwrap();
    let path = month_dir.join("cycles.jsonl");
    std::fs::write(
        &path,
        serde_json::json!({ "id": "c-1", "n": 1 }).to_string()
            + "\n"
            + &serde_json::json!({ "id": "c-2", "n": 2 }).to_string()
            + "\n",
    )
    .unwrap();

    // A non-jsonl file should be ignored.
    std::fs::write(month_dir.join("notes.txt"), "ignore").unwrap();

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("cycles.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let cycles = result["cycles"].as_array().unwrap();
    assert_eq!(cycles.len(), 2);
    // Newest first.
    assert_eq!(cycles[0]["id"].as_str().unwrap(), "c-2");
}

#[tokio::test]
async fn test_cycles_list_truncates_to_100() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let month_dir = forge_dir(dir.path()).join("learning").join("2026-06");
    std::fs::create_dir_all(&month_dir).unwrap();
    let path = month_dir.join("cycles.jsonl");
    let mut content = String::new();
    for i in 0..150u32 {
        content.push_str(&serde_json::json!({ "id": format!("c-{}", i) }).to_string());
        content.push('\n');
    }
    std::fs::write(&path, content).unwrap();

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("cycles.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let cycles = result["cycles"].as_array().unwrap();
    assert_eq!(cycles.len(), 100);
    // Reversed before take(100) -> newest entries only.
    assert_eq!(cycles[0]["id"].as_str().unwrap(), "c-149");
}

// registry.list / registry.update

#[tokio::test]
async fn test_registry_list_empty() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("registry.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["artifacts"].as_array().unwrap().is_empty());
    assert!(result["skill_directories"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_registry_list_with_artifacts_and_skills() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    // registry.json
    let fd = forge_dir(dir.path());
    std::fs::create_dir_all(&fd).unwrap();
    std::fs::write(
        fd.join("registry.json"),
        serde_json::to_string_pretty(&serde_json::json!([
            { "id": "a-1", "status": "Active" }
        ]))
        .unwrap(),
    )
    .unwrap();

    // skills: one directory with SKILL.md, one without.
    let skills_dir = fd.join("skills");
    std::fs::create_dir_all(skills_dir.join("alpha")).unwrap();
    std::fs::write(skills_dir.join("alpha").join("SKILL.md"), "alpha").unwrap();
    std::fs::create_dir_all(skills_dir.join("beta")).unwrap();

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("registry.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let artifacts = result["artifacts"].as_array().unwrap();
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0]["id"].as_str().unwrap(), "a-1");

    let mut skill_dirs = result["skill_directories"].as_array().unwrap().clone();
    skill_dirs.sort_by(|a, b| a["name"].as_str().unwrap().cmp(b["name"].as_str().unwrap()));
    assert_eq!(skill_dirs.len(), 2);
    assert_eq!(skill_dirs[0]["name"].as_str().unwrap(), "alpha");
    assert!(skill_dirs[0]["has_skill_md"].as_bool().unwrap());
    assert_eq!(skill_dirs[1]["name"].as_str().unwrap(), "beta");
    assert!(!skill_dirs[1]["has_skill_md"].as_bool().unwrap());
}

#[tokio::test]
async fn test_registry_update_missing_data() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let err = handler
        .handle_cmd("registry.update", None, &ctx)
        .await
        .unwrap_err();
    assert_eq!(err, "missing data");
}

#[tokio::test]
async fn test_registry_update_missing_id_field() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "status": "Active" });
    let err = handler
        .handle_cmd("registry.update", Some(data), &ctx)
        .await
        .unwrap_err();
    assert_eq!(err, "missing 'id' field");
}

#[tokio::test]
async fn test_registry_update_missing_status_field() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "id": "a-1" });
    let err = handler
        .handle_cmd("registry.update", Some(data), &ctx)
        .await
        .unwrap_err();
    assert_eq!(err, "missing 'status' field");
}

#[tokio::test]
async fn test_registry_update_registry_not_found() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "id": "a-1", "status": "Active" });
    let err = handler
        .handle_cmd("registry.update", Some(data), &ctx)
        .await
        .unwrap_err();
    assert_eq!(err, "registry not found");
}

#[tokio::test]
async fn test_registry_update_artifact_not_found() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let fd = forge_dir(dir.path());
    std::fs::create_dir_all(&fd).unwrap();
    std::fs::write(
        fd.join("registry.json"),
        serde_json::to_string_pretty(&serde_json::json!([
            { "id": "a-1", "status": "Active" }
        ]))
        .unwrap(),
    )
    .unwrap();

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "id": "a-unknown", "status": "Observing" });
    let err = handler
        .handle_cmd("registry.update", Some(data), &ctx)
        .await
        .unwrap_err();
    assert_eq!(err, "artifact 'a-unknown' not found");
}

#[tokio::test]
async fn test_registry_update_success() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let fd = forge_dir(dir.path());
    std::fs::create_dir_all(&fd).unwrap();
    let registry_path = fd.join("registry.json");
    std::fs::write(
        &registry_path,
        serde_json::to_string_pretty(&serde_json::json!([
            { "id": "a-1", "status": "Active", "updated_at": "old" },
            { "id": "a-2", "status": "Observing" }
        ]))
        .unwrap(),
    )
    .unwrap();

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "id": "a-2", "status": "Active" });
    let result = handler
        .handle_cmd("registry.update", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["updated"].as_bool().unwrap());
    assert_eq!(result["id"].as_str().unwrap(), "a-2");
    assert_eq!(result["status"].as_str().unwrap(), "Active");

    // Verify file on disk was updated.
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&registry_path).unwrap()).unwrap();
    let arr = on_disk.as_array().unwrap();
    assert_eq!(arr[1]["status"].as_str().unwrap(), "Active");
    assert_ne!(arr[1]["updated_at"].as_str().unwrap(), "old");
}

// config.save (data validation + config.forge.json sync)

#[tokio::test]
async fn test_config_save_missing_data() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let err = handler
        .handle_cmd("config.save", None, &ctx)
        .await
        .unwrap_err();
    assert_eq!(err, "missing data");
}

#[tokio::test]
async fn test_config_save_missing_enabled_field() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "other": true });
    let err = handler
        .handle_cmd("config.save", Some(data), &ctx)
        .await
        .unwrap_err();
    assert_eq!(err, "missing or invalid 'enabled' field");
}

#[tokio::test]
async fn test_config_save_disabled_when_was_disabled_no_runtime() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "enabled": false });
    let result = handler
        .handle_cmd("config.save", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["saved"].as_bool().unwrap());
    assert!(!result["enabled"].as_bool().unwrap());

    // Persisted in config.json.
    let cfg = nemesis_config::load_config(&dir.path().join("config.json")).expect("load ok");
    assert!(!cfg.forge.as_ref().unwrap().enabled);

    // config.forge.json auto-created with enabled=false.
    let fc_path = dir.path().join("config").join("config.forge.json");
    assert!(fc_path.exists());
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&fc_path).unwrap()).unwrap();
    assert_eq!(on_disk["enabled"].as_bool(), Some(false));
}

#[tokio::test]
async fn test_config_save_enable_creates_forge_config_from_default() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "enabled": true });
    let result = handler
        .handle_cmd("config.save", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["enabled"].as_bool().unwrap());

    // config.forge.json should be created from default with enabled=true.
    let fc_path = dir.path().join("config").join("config.forge.json");
    assert!(fc_path.exists());
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&fc_path).unwrap()).unwrap();
    assert_eq!(on_disk["enabled"].as_bool(), Some(true));
}

#[tokio::test]
async fn test_config_save_enable_updates_existing_forge_config() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    // Pre-existing config.forge.json — enabled flag should be toggled.
    write_forge_config(
        dir.path(),
        serde_json::json!({
            "enabled": false,
            "reflection": { "interval_secs": 4242 }
        }),
    );

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "enabled": true });
    handler
        .handle_cmd("config.save", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();

    let fc_path = dir.path().join("config").join("config.forge.json");
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&fc_path).unwrap()).unwrap();
    assert_eq!(on_disk["enabled"].as_bool(), Some(true));
    // Preserved field.
    assert_eq!(on_disk["reflection"]["interval_secs"], 4242);
}

// learning.toggle

#[tokio::test]
async fn test_learning_toggle_missing_data() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let err = handler
        .handle_cmd("learning.toggle", None, &ctx)
        .await
        .unwrap_err();
    assert_eq!(err, "missing data");
}

#[tokio::test]
async fn test_learning_toggle_missing_enabled_field() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "other": 1 });
    let err = handler
        .handle_cmd("learning.toggle", Some(data), &ctx)
        .await
        .unwrap_err();
    assert_eq!(err, "missing 'enabled' field");
}

#[tokio::test]
async fn test_learning_toggle_creates_forge_config_if_missing() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "enabled": true });
    let result = handler
        .handle_cmd("learning.toggle", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["saved"].as_bool().unwrap());
    assert!(result["learning_enabled"].as_bool().unwrap());

    let fc_path = dir.path().join("config").join("config.forge.json");
    assert!(fc_path.exists());
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&fc_path).unwrap()).unwrap();
    assert_eq!(on_disk["learning"]["enabled"].as_bool(), Some(true));
}

#[tokio::test]
async fn test_learning_toggle_updates_existing_learning_section() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    write_forge_config(
        dir.path(),
        serde_json::json!({
            "enabled": true,
            "learning": { "enabled": false, "min_pattern_frequency": 7 }
        }),
    );

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "enabled": true });
    handler
        .handle_cmd("learning.toggle", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();

    let fc_path = dir.path().join("config").join("config.forge.json");
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&fc_path).unwrap()).unwrap();
    assert_eq!(on_disk["learning"]["enabled"].as_bool(), Some(true));
    assert_eq!(on_disk["learning"]["min_pattern_frequency"], 7);
}

#[tokio::test]
async fn test_learning_toggle_inserts_learning_section_when_absent() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    // Forge config exists but has no learning section.
    write_forge_config(dir.path(), serde_json::json!({ "enabled": true }));

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "enabled": true });
    let result = handler
        .handle_cmd("learning.toggle", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["saved"].as_bool().unwrap());

    let fc_path = dir.path().join("config").join("config.forge.json");
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&fc_path).unwrap()).unwrap();
    assert_eq!(
        on_disk["learning"]["enabled"].as_bool(),
        Some(true),
        "learning section should be auto-created"
    );
}

// artifacts (legacy)

#[tokio::test]
async fn test_artifacts_no_forge_dir_returns_empty() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("artifacts", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["artifacts"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn test_artifacts_mixed_files_and_dirs() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let fd = forge_dir(dir.path());
    std::fs::create_dir_all(&fd).unwrap();
    std::fs::write(fd.join("a.txt"), "hi").unwrap();
    std::fs::create_dir_all(fd.join("subdir")).unwrap();

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("artifacts", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let mut arr = result["artifacts"].as_array().unwrap().clone();
    arr.sort_by(|a, b| a["name"].as_str().unwrap().cmp(b["name"].as_str().unwrap()));
    assert_eq!(arr.len(), 2);
    assert_eq!(arr[0]["name"].as_str().unwrap(), "a.txt");
    assert_eq!(arr[0]["type"].as_str().unwrap(), "file");
    assert_eq!(arr[0]["size"], 2_u64);
    assert_eq!(arr[1]["name"].as_str().unwrap(), "subdir");
    assert_eq!(arr[1]["type"].as_str().unwrap(), "directory");
}

// reflect

#[tokio::test]
async fn test_reflect_no_experiences_file_returns_not_triggered() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("reflect", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(!result["triggered"].as_bool().unwrap());
    assert!(result["message"].as_str().unwrap().contains("没有经验数据"));
}

#[tokio::test]
async fn test_reflect_empty_experiences_file_returns_not_triggered() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    // Create file but with only whitespace/blank lines.
    let exp_path = forge_dir(dir.path())
        .join("experiences")
        .join("experiences.jsonl");
    std::fs::create_dir_all(exp_path.parent().unwrap()).unwrap();
    std::fs::write(&exp_path, "\n   \n").unwrap();

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("reflect", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(!result["triggered"].as_bool().unwrap());
    assert!(result["message"].as_str().unwrap().contains("经验数据为空"));
}

#[tokio::test]
async fn test_reflect_runs_analysis_and_writes_report() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    // 1 success, 1 failure -> reflector can produce a report.
    write_experience_line(dir.path(), &sample_experience("e1", true));
    write_experience_line(dir.path(), &sample_experience("e2", false));

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("reflect", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["triggered"].as_bool().unwrap());
    assert!(result["total_records"].as_u64().unwrap() >= 2);
    assert_eq!(result["unique_patterns"].as_u64().unwrap(), 1);

    // Reflection report written to reflections dir.
    let reports = std::fs::read_dir(forge_dir(dir.path()).join("reflections")).unwrap();
    let count = reports
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().map(|x| x == "md").unwrap_or(false))
        .count();
    assert_eq!(count, 1, "exactly one reflection report should be written");
}

// Unknown command

#[tokio::test]
async fn test_unknown_command_returns_error() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let err = handler
        .handle_cmd("nonsense", None, &ctx)
        .await
        .unwrap_err();
    assert_eq!(err, "unknown command: forge.nonsense");
}

#[tokio::test]
async fn test_unknown_command_with_data() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());

    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "whatever": 1 });
    let err = handler
        .handle_cmd("enable", Some(data), &ctx)
        .await
        .unwrap_err();
    assert_eq!(err, "unknown command: forge.enable");
}

// reflect：use_llm 消费（缺陷 21）

/// use_llm=false（用户显式关闭）→ 统计反思，llm_insights=false，且**不带**
/// 「未产出」注记（用户主动关的，不是失败）。
/// 回归钉咬合：摘掉 reflect 的 use_llm 分支（无条件走 LLM 形态），本测试
/// 的无模型环境下行为恰好一致——咬合靠 use_llm=true 对照测试（下方）：
/// 摘掉分支后 true 路径同样静默无注记，对照断言翻红。
#[tokio::test]
async fn test_reflect_use_llm_false_stats_only_without_note() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    write_forge_config(
        dir.path(),
        serde_json::json!({ "reflection": { "use_llm": false } }),
    );

    write_experience_line(dir.path(), &sample_experience("e1", true));
    write_experience_line(dir.path(), &sample_experience("e2", false));

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("reflect", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["triggered"].as_bool().unwrap());
    assert_eq!(result["llm_insights"].as_bool(), Some(false));
    let message = result["message"].as_str().unwrap();
    assert!(
        !message.contains("LLM 语义分析未产出"),
        "用户显式关闭时不应带失败注记: {message}"
    );
}

/// use_llm=true（默认）+ 无可用模型 → 统计反思照跑，llm_insights=false，
/// message 带「未产出」诚实注记（旧实现静默缺失，用户无从得知洞察没生成）。
/// 回归钉咬合：摘掉 resolve_judge_caller 接线（退回纯统计、永不注记），
/// 本断言翻红。
#[tokio::test]
async fn test_reflect_use_llm_true_without_models_reports_honest_note() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    // config.json 存在但无任何模型条目 → judge 链全臂失败 = Ok(None)
    write_config(dir.path());

    write_experience_line(dir.path(), &sample_experience("e1", true));
    write_experience_line(dir.path(), &sample_experience("e2", false));

    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("reflect", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["triggered"].as_bool().unwrap());
    assert_eq!(result["llm_insights"].as_bool(), Some(false));
    let message = result["message"].as_str().unwrap();
    assert!(
        message.contains("LLM 语义分析未产出"),
        "use_llm=true 且无模型时应带诚实注记: {message}"
    );
    // 统计面不受影响
    assert!(result["total_records"].as_u64().unwrap() >= 2);
}

/// registry.update 状态值白名单：非法 status 必须 loud 拒绝且**不改
/// 写 registry.json**——该文件是 Vec<Artifact> 严格反序列化，一个毒值让
/// Registry::load 整体失败且无自愈（web 统计静默归零、CLI 反思去重失效会
/// 追加重复条目）。回归钉咬合：摘掉 ArtifactStatus 反序列化校验，本测试
/// 翻红（"haha" 直写盘上文件）。
#[tokio::test]
async fn test_registry_update_rejects_invalid_status() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let fd = forge_dir(dir.path());
    std::fs::create_dir_all(&fd).unwrap();
    let registry_path = fd.join("registry.json");
    let registry = nemesis_forge::registry::Registry::new(nemesis_forge::types::RegistryConfig {
        index_path: registry_path.to_string_lossy().to_string(),
    });
    let id = registry.add(nemesis_types::forge::Artifact {
        id: "skill-x".into(),
        name: "x".into(),
        kind: nemesis_types::forge::ArtifactKind::Skill,
        version: "1.0".into(),
        status: nemesis_types::forge::ArtifactStatus::Draft,
        content: "content".into(),
        tool_signature: vec![],
        created_at: "t".into(),
        updated_at: "t".into(),
        usage_count: 0,
        last_degraded_at: None,
        success_rate: 0.0,
        consecutive_observing_rounds: 0,
        deployed_at: None,
        last_efficacy: None,
    });
    let before = std::fs::read_to_string(&registry_path).unwrap();

    let ctx = make_ctx(&dir);
    let err = handler
        .handle_cmd(
            "registry.update",
            Some(serde_json::json!({ "id": id, "status": "haha" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("invalid status"),
        "非法状态应 loud 拒绝: {err}"
    );
    let after = std::fs::read_to_string(&registry_path).unwrap();
    assert_eq!(before, after, "被拒请求不得改写 registry.json");

    // 合法状态照常更新（白名单不误伤现有前端 Draft/Active/Observing 契约）。
    handler
        .handle_cmd(
            "registry.update",
            Some(serde_json::json!({ "id": id, "status": "Active" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    let updated = std::fs::read_to_string(&registry_path).unwrap();
    assert!(
        updated.contains("\"Active\""),
        "合法状态应成功落盘: {updated}"
    );
}

/// forge.test 的 name 围栏：`name` 直拼 skills/{name}/SKILL.md，
/// 分隔符/父引用可读 workspace 外任意同名文件并送进沙盒执行面。回归钉
/// 咬合：摘掉围栏校验，本测试翻红（"../outside" 走到 runner 未装配错误）。
#[tokio::test]
async fn test_forge_test_cmd_rejects_traversal_name() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    for bad in ["../outside", "..\\outside", "..", "."] {
        let err = forge::ForgeHandler::new()
            .handle_cmd("test", Some(serde_json::json!({ "name": bad })), &ctx)
            .await
            .unwrap_err();
        assert!(
            err.contains("invalid skill name"),
            "name={bad} 应被围栏拒绝: {err}"
        );
    }
}

// ---------------------------------------------------------------------------
// forge.config.get / forge.config.set（2026-11-08 配置页补全批次 2：
// config.forge.json side-file 白名单 8 键读写面）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_advanced_config_get_missing_file_returns_defaults() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    // side-file 缺席 → defaults=true + 全缺省投影。
    let ctx = make_ctx(&dir);
    let out = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["defaults"], true);
    assert_eq!(out["config"]["replay_auto_ingest"], false);
    // 8 键齐备（前端绑定面不缺键）。
    for key in [
        "replay_auto_ingest",
        "test",
        "optimize",
        "reflection",
        "artifacts",
        "validation",
        "collection",
    ] {
        assert!(out["config"].get(key).is_some(), "缺键 {key}");
    }
}

#[tokio::test]
async fn test_advanced_config_get_existing_file_raw_projection() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    // 深合并投影：raw 键优先不被抹掉（storage.path 未知键保留），
    // 旧模板/手写最小集缺的段补 defaults 值（test 段整段缺席 →
    // test.judge_threshold 落 0.7）——存量 side-file 不再炸裸绑 UI。
    write_forge_config(
        dir.path(),
        serde_json::json!({
            "replay_auto_ingest": true,
            "storage": { "path": "/custom/forge" }
        }),
    );
    let ctx = make_ctx(&dir);
    let out = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["defaults"], false);
    assert_eq!(out["config"]["replay_auto_ingest"], true);
    assert_eq!(out["config"]["storage"]["path"], "/custom/forge");
    // 缺段补 defaults：raw 无 test 段 → judge_threshold 落默认 0.7。
    assert_eq!(out["config"]["test"]["judge_threshold"], 0.7);
    // raw 键优先：raw 无该键时才落 defaults（replay_auto_ingest raw=true 不被覆盖）。
    assert_eq!(out["config"]["validation"]["auto_validate"], true);
}

#[tokio::test]
async fn test_advanced_config_set_creates_side_file_and_roundtrips() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    // side-file 缺席起步：set 应自动落盘并读回一致。
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({
        "values": {
            "replay_auto_ingest": true,
            "test.judge_model": "my-judge",
            "test.judge_threshold": 0.8,
            "optimize.budget_tokens": 4000,
            "reflection.use_llm": true,
            "validation.auto_validate": false,
            "collection.max_experiences": 800
        }
    });
    let out = handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["saved"], true);
    assert_eq!(out["updated"], 7);

    let back = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(back["defaults"], false);
    assert_eq!(back["config"]["replay_auto_ingest"], true);
    assert_eq!(back["config"]["test"]["judge_model"], "my-judge");
    assert_eq!(back["config"]["test"]["judge_threshold"], 0.8);
    assert_eq!(back["config"]["optimize"]["budget_tokens"], 4000);
    assert_eq!(back["config"]["reflection"]["use_llm"], true);
    assert_eq!(back["config"]["validation"]["auto_validate"], false);
    assert_eq!(back["config"]["collection"]["max_experiences"], 800);
}

#[tokio::test]
async fn test_advanced_config_set_rejects_unknown_path_without_partial_write() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    write_forge_config(
        dir.path(),
        serde_json::json!({ "replay_auto_ingest": false }),
    );
    let ctx = make_ctx(&dir);
    // 合法键 + 非法键混批 → 整批拒绝，盘上原值不动（不落半批）。
    let data = serde_json::json!({
        "values": {
            "replay_auto_ingest": true,
            "evil.path": 1
        }
    });
    let err = handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("unknown forge config path"), "err={err}");
    let fc_path = dir.path().join("config").join("config.forge.json");
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&fc_path).unwrap()).unwrap();
    assert_eq!(on_disk["replay_auto_ingest"], false);
}

#[tokio::test]
async fn test_advanced_config_set_rejects_out_of_range_values() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    let ctx = make_ctx(&dir);

    // judge_threshold 越界 [0,1]。
    let data = serde_json::json!({ "values": { "test.judge_threshold": 1.5 } });
    let err = handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("[0, 1]"), "err={err}");

    // budget_tokens=0 拒绝。
    let data = serde_json::json!({ "values": { "optimize.budget_tokens": 0 } });
    let err = handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("must be > 0"), "err={err}");

    // bool 键喂字符串拒绝。
    let data = serde_json::json!({ "values": { "reflection.use_llm": "yes" } });
    let err = handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("expects a boolean"), "err={err}");

    // 空批拒绝。
    let data = serde_json::json!({ "values": {} });
    let err = handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("empty"), "err={err}");
}

#[tokio::test]
async fn test_advanced_config_set_empty_judge_model_normalizes_to_null() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    let ctx = make_ctx(&dir);
    // 空串 / 空白串 → null（清除显式别名 = 回落自动链）。
    let data = serde_json::json!({ "values": { "test.judge_model": "  " } });
    handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    let fc_path = dir.path().join("config").join("config.forge.json");
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&fc_path).unwrap()).unwrap();
    assert!(on_disk["test"]["judge_model"].is_null());
}

#[tokio::test]
async fn test_advanced_config_set_preserves_unrelated_keys() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    // 白名单 RMW 不得碰手改键（storage 全段原样保留）。
    write_forge_config(
        dir.path(),
        serde_json::json!({
            "replay_auto_ingest": false,
            "storage": { "path": "/custom/forge", "max_bytes": 1024 }
        }),
    );
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "values": { "replay_auto_ingest": true } });
    handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    let fc_path = dir.path().join("config").join("config.forge.json");
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&fc_path).unwrap()).unwrap();
    assert_eq!(on_disk["replay_auto_ingest"], true);
    assert_eq!(on_disk["storage"]["path"], "/custom/forge");
    assert_eq!(on_disk["storage"]["max_bytes"], 1024);
}

#[tokio::test]
async fn test_advanced_config_set_missing_values_object() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    let ctx = make_ctx(&dir);
    let err = handler
        .handle_cmd("config.set", None, &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("missing"), "err={err}");
    let err = handler
        .handle_cmd("config.set", Some(serde_json::json!({"other": 1})), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("values"), "err={err}");
}

// registry.list —— BUG-20261110-057：skill_directories 输出必须按 name
// 升序（read_dir 顺序是平台实现细节——NTFS 字典序 vs ext4 哈希序；前端
// 无客户端排序：ForgeView 渲染序 + BehaviorTestPanel 默认选中 skills[0]
// 都消费此列表顺序）。不变量断言在字典序文件系统上恒真，但钉住输出契约
// 防回退（顺序敏感消费位点回归时此处先行报红）。

#[tokio::test]
async fn test_registry_list_skill_directories_sorted_by_name() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    // 故意按非字典序创建 + 混入散文件（非目录必须被跳过）。
    let skills_dir = dir.path().join("forge").join("skills");
    std::fs::create_dir_all(&skills_dir).unwrap();
    for name in ["zeta", "alpha", "midway"] {
        std::fs::create_dir_all(skills_dir.join(name)).unwrap();
    }
    std::fs::write(skills_dir.join("loose.md"), "not a directory").unwrap();

    let result = handler
        .handle_cmd("registry.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let list = result["skill_directories"].as_array().unwrap();

    let names: Vec<&str> = list.iter().map(|v| v["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["alpha", "midway", "zeta"], "输出必须按 name 升序");
    assert!(
        list.iter().all(|v| v["type"] == "directory"),
        "散文件不得进入 skill_directories"
    );
}

// ---------------------------------------------------------------------------
// forge.insights.list / forge.insights.update（自学习铺路批次一：
// 洞察台账治理面——store 路径视图按调用现构造，表面契约测试）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_insights_list_empty_ledger_and_status_filter() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    // 空台账（文件缺席）→ entries=[] 非报错（合法初态）
    let out = handler
        .handle_cmd("insights.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["entries"].as_array().unwrap().len(), 0);
    // 合法 status 过滤
    let out = handler
        .handle_cmd(
            "insights.list",
            Some(serde_json::json!({ "status": "active" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["entries"].as_array().unwrap().len(), 0);
    // 未知 status loud 拒绝（不静默吞）
    let err = handler
        .handle_cmd(
            "insights.list",
            Some(serde_json::json!({ "status": "bogus" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("status"), "报错应含过滤值现场：{err}");
}

#[tokio::test]
async fn test_insights_update_action_contract() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    // 缺 id / 缺 action → 诚实报错
    assert!(
        handler
            .handle_cmd(
                "insights.update",
                Some(serde_json::json!({"action":"promote"})),
                &ctx
            )
            .await
            .unwrap_err()
            .contains("id")
    );
    assert!(
        handler
            .handle_cmd(
                "insights.update",
                Some(serde_json::json!({"id":"ins-x"})),
                &ctx
            )
            .await
            .unwrap_err()
            .contains("action")
    );
    // 未知 action loud 拒绝（报错列支持集，不给探测面信号差）
    let err = handler
        .handle_cmd(
            "insights.update",
            Some(serde_json::json!({"id":"ins-x","action":"delete"})),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("promote|veto|retire"),
        "未知 action 报错：{err}"
    );
    // 不存在的 id promote → 未找到
    let err = handler
        .handle_cmd(
            "insights.update",
            Some(serde_json::json!({"id":"ins-20990101-999","action":"promote"})),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("未找到条目"), "未知 id 报错：{err}");
}

#[tokio::test]
async fn test_insights_promote_then_veto_roundtrip() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    // store 直落一条 dialogue candidate（批次三之前的合法造数形态）
    let store = nemesis_forge::insights::InsightStore::new(dir.path());
    let e = store
        .add_candidate(
            "先尝试自行解决，确实需要授权再询问",
            "process_constraint",
            "",
            nemesis_forge::insights::InsightSource::Dialogue,
            0.5,
            None,
        )
        .unwrap();
    // candidate 不进 active 视图
    let out = handler
        .handle_cmd(
            "insights.list",
            Some(serde_json::json!({"status":"active"})),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["entries"].as_array().unwrap().len(), 0);
    // WSAPI 晋升 → active
    let out = handler
        .handle_cmd(
            "insights.update",
            Some(serde_json::json!({ "id": e.id, "action": "promote" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["entry"]["status"], "active");
    // active 视图可见
    let out = handler
        .handle_cmd(
            "insights.list",
            Some(serde_json::json!({"status":"active"})),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["entries"].as_array().unwrap().len(), 1);
    // veto → retired(vetoed)
    let out = handler
        .handle_cmd(
            "insights.update",
            Some(serde_json::json!({ "id": e.id, "action": "veto" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["entry"]["status"], "retired");
    assert_eq!(out["entry"]["retire_reason"], "vetoed");
    // 已退役再 promote → 拒绝
    assert!(
        handler
            .handle_cmd(
                "insights.update",
                Some(serde_json::json!({ "id": e.id, "action": "promote" })),
                &ctx,
            )
            .await
            .is_err()
    );
}

// ── learn.run（自学习铺路批次三）──────────────────────────────────────

/// 带 estop 的 ctx（base_app_state 构造期引用计数为 1，`Arc::get_mut`
/// 必成功——estop 槽注入不走第二个 AppState 字面量）。
fn make_ctx_with_estop(
    dir: &tempfile::TempDir,
    estop: Arc<nemesis_agent::estop::EstopState>,
) -> RequestContext {
    let ws = dir.path().to_string_lossy().to_string();
    let mut state = base_app_state(Some(ws.clone()));
    Arc::get_mut(&mut state).unwrap().estop = Some(estop);
    ctx_from_state(state, Some(ws))
}

/// learn.run 命令注册进 commands() 清单（system.commands 发布面契约）。
#[test]
fn test_learn_run_in_commands_list() {
    assert!(forge::ForgeHandler::new().commands().contains(&"learn.run"));
}

/// estop 冻结中 → 手动学习对话入口即拒（显式用户动作也压不过全局急停）。
/// 回归钉咬合：摘掉 estop 预检臂，本断言翻红。
#[tokio::test]
async fn test_learn_run_rejected_when_estop_engaged() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    estop.trigger();
    let ctx = make_ctx_with_estop(&dir, estop);
    let err = handler
        .handle_cmd("learn.run", None, &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("急停"), "got: {err}");
}

/// 无 forge 实例 + 无任何模型条目 → 回落链全臂失败 = 诚实报错「无可用
/// 模型」。间接咬合「手动触发不受 learn.enabled 总闸约束」：默认配置
/// enabled=false 仍推进到 caller 解析（若被总闸拦下，报错文案会是别的）。
#[tokio::test]
async fn test_learn_run_no_models_reports_honest_error() {
    let handler = forge::ForgeHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    let ctx = make_ctx(&dir);
    let err = handler
        .handle_cmd("learn.run", None, &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("无可用模型"), "got: {err}");
    // 失败路径零留痕（trace 目录都不该出现）。
    assert!(!forge_dir(dir.path()).join("learn").exists());
}

// BUG-20261228-091: sync_enabled_into_json_value 形状闸（set_enabled
// side-file best-effort 臂共用内核）。
#[test]
fn sync_enabled_into_json_value_shape_gate() {
    // 标量顶层 → loud Err，值原样（此前静默跳过返回 Ok）。
    let mut v = serde_json::json!("scalar");
    assert!(super::forge::sync_enabled_into_json_value(&mut v, true).is_err());
    assert_eq!(v, serde_json::json!("scalar"), "拒绝后值必须原样");
    // null 顶层 → 升格后真写（044 口径）。
    let mut v = serde_json::Value::Null;
    super::forge::sync_enabled_into_json_value(&mut v, true).unwrap();
    assert_eq!(v["enabled"], serde_json::json!(true));
    // 对象顶层 → 翻转保兄弟。
    let mut v = serde_json::json!({"enabled": false, "auto_ingest": true});
    super::forge::sync_enabled_into_json_value(&mut v, true).unwrap();
    assert_eq!(v["enabled"], serde_json::json!(true));
    assert_eq!(v["auto_ingest"], serde_json::json!(true), "兄弟字段保留");
}
