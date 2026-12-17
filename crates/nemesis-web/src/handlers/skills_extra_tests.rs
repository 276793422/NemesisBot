//! Extra coverage for `skills::SkillsHandler` — exercises commands not covered by `tests.rs`.
//!
//! Focus: `config.*`, `source.*`, `installed` (with metadata / missing dir),
//! `detail`/`uninstall` validation, `search`/`install`/`shop_*`/`browse`
//! error paths (no network), unknown command, and missing-data validation.

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

// Test infra (verbatim copy of helpers in tests.rs)

fn make_ctx(dir: &tempfile::TempDir) -> RequestContext {
    let ws = dir.path().to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.clone()),
        home: Some(ws.clone()),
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
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    });
    RequestContext {
        session_id: "test-session".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

fn make_ctx_no_workspace() -> RequestContext {
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: None,
        home: None,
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
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        internal_cmd_tx: None,
        estop: None,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    });
    RequestContext {
        session_id: "test-session".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: None,
        home: None,
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

fn ensure_config_dir(workspace: &Path) {
    std::fs::create_dir_all(workspace.join("config")).unwrap();
}

/// Write a `config.skills.json` with given cfg into workspace/config/.
fn write_skills_config(workspace: &Path, cfg: &nemesis_config::SkillsFullConfig) {
    ensure_config_dir(workspace);
    let json = serde_json::to_string_pretty(cfg).unwrap();
    std::fs::write(workspace.join("config/config.skills.json"), json).unwrap();
}

// unknown command + missing workspace

#[tokio::test]
async fn test_skills_unknown_command() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("totally_unknown", None, &ctx).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(
        err.contains("unknown command: skills.totally_unknown"),
        "got: {}",
        err
    );
}

#[tokio::test]
async fn test_skills_missing_workspace_installed() {
    let handler = skills::SkillsHandler::new();
    let ctx = make_ctx_no_workspace();
    let result = handler.handle_cmd("installed", None, &ctx).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("workspace not configured"));
}

#[tokio::test]
async fn test_skills_missing_workspace_source_list() {
    let handler = skills::SkillsHandler::new();
    let ctx = make_ctx_no_workspace();
    let result = handler.handle_cmd("source.list", None, &ctx).await;
    assert!(result.is_err());
}

// missing-data / missing-field validation per command

#[tokio::test]
async fn test_skills_detail_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("detail", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_detail_missing_field_name() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "other": "value" });
    let result = handler.handle_cmd("detail", Some(data), &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: name");
}

#[tokio::test]
async fn test_skills_uninstall_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("uninstall", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_uninstall_missing_field_name() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "not_name": "x" });
    let result = handler.handle_cmd("uninstall", Some(data), &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: name");
}

#[tokio::test]
async fn test_skills_search_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("search", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_search_missing_field_query() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "not_query": "x" });
    let result = handler.handle_cmd("search", Some(data), &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: query");
}

#[tokio::test]
async fn test_skills_install_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("install", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_install_missing_field_registry() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "slug": "x" });
    let result = handler.handle_cmd("install", Some(data), &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: registry");
}

#[tokio::test]
async fn test_skills_install_missing_field_slug() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "registry": "test" });
    let result = handler.handle_cmd("install", Some(data), &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: slug");
}

#[tokio::test]
async fn test_skills_shop_detail_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("shop_detail", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_shop_detail_missing_field_registry() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "slug": "x" });
    let result = handler.handle_cmd("shop_detail", Some(data), &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: registry");
}

#[tokio::test]
async fn test_skills_shop_detail_missing_field_slug() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "registry": "r" });
    let result = handler.handle_cmd("shop_detail", Some(data), &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: slug");
}

#[tokio::test]
async fn test_skills_shop_code_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("shop_code", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_browse_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("browse", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_config_save_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("config.save", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_config_update_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("config.update", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_source_add_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("source.add", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_source_add_missing_field_url() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "not_url": "x" });
    let result = handler.handle_cmd("source.add", Some(data), &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: url");
}

#[tokio::test]
async fn test_skills_source_add_manual_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("source.add.manual", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_source_add_manual_missing_field_name() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "repo": "owner/repo" });
    let result = handler
        .handle_cmd("source.add.manual", Some(data), &ctx)
        .await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: name");
}

#[tokio::test]
async fn test_skills_source_add_manual_missing_field_repo() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "name": "foo" });
    let result = handler
        .handle_cmd("source.add.manual", Some(data), &ctx)
        .await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: repo");
}

#[tokio::test]
async fn test_skills_source_remove_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("source.remove", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_source_remove_missing_field_name() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "not_name": "x" });
    let result = handler.handle_cmd("source.remove", Some(data), &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: name");
}

#[tokio::test]
async fn test_skills_source_toggle_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("source.toggle", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_open_dir_missing_data() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("open_dir", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_skills_open_dir_missing_field_name() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "other": "x" });
    let result = handler.handle_cmd("open_dir", Some(data), &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: name");
}

// installed (with SKILL.md metadata variants)

#[tokio::test]
async fn test_skills_installed_no_skill_md() {
    // Skill dir without SKILL.md → has_skill_md=false, description=""
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("skills/plain")).unwrap();
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("installed", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let skills = result["skills"].as_array().unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0]["name"], "plain");
    assert!(!skills[0]["has_skill_md"].as_bool().unwrap());
    assert_eq!(skills[0]["description"], "");
}

#[tokio::test]
async fn test_skills_installed_with_frontmatter_yaml() {
    // Skill with YAML frontmatter description
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let skill_dir = ws.join("skills/yaml-meta");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: yaml-meta\ndescription: A YAML-described skill\n---\n# Body\n",
    )
    .unwrap();
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("installed", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let skills = result["skills"].as_array().unwrap();
    assert_eq!(skills.len(), 1);
    assert_eq!(skills[0]["name"], "yaml-meta");
    assert!(skills[0]["has_skill_md"].as_bool().unwrap());
    assert_eq!(skills[0]["description"], "A YAML-described skill");
}

#[tokio::test]
async fn test_skills_installed_multiple() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    for name in ["alpha", "beta", "gamma"] {
        let p = ws.join(format!("skills/{}", name));
        std::fs::create_dir_all(&p).unwrap();
        std::fs::write(p.join("SKILL.md"), format!("# {}", name)).unwrap();
    }
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("installed", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let skills = result["skills"].as_array().unwrap();
    assert_eq!(skills.len(), 3);
}

// detail — happy / non-existent

#[tokio::test]
async fn test_skills_detail_reads_markdown() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let skill_dir = ws.join("skills/reader");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "# Reader\n\nbody text").unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "reader" });
    let result = handler
        .handle_cmd("detail", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["name"], "reader");
    assert_eq!(result["content"], "# Reader\n\nbody text");
}

// open_dir — happy and not-found
// happy 只测决策纯函数 resolve_skill_dir（spawn 臂不进单测，避免每跑一次
// 弹一个【文档】窗口：explorer 对「tempdir 已删路径」参数回落打开 Documents）。
// handle_cmd → open_dir 的分发接线由下方 not_found 等错误路径测试覆盖。

#[test]
fn test_skills_resolve_skill_dir_happy() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("skills/opener")).unwrap();

    let resolved =
        skills::SkillsHandler::resolve_skill_dir(ws.to_str().unwrap(), "opener").unwrap();
    assert_eq!(resolved, ws.join("skills").join("opener"));
    assert!(resolved.exists());
}

#[tokio::test]
async fn test_skills_open_dir_not_found() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "ghost-dir" });
    let result = handler.handle_cmd("open_dir", Some(data), &ctx).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.contains("directory not found"), "got: {}", err);
    assert!(err.contains("ghost-dir"));
}

// config.get — fallback (no config file) + persisted file

#[tokio::test]
async fn test_skills_config_get_fallback_default() {
    // No config file → load_skills_config falls back to defaults.
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    // Default enabled=true
    assert!(result["enabled"].as_bool().unwrap());
}

#[tokio::test]
async fn test_skills_config_get_persisted() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let cfg = nemesis_config::SkillsFullConfig {
        enabled: false,
        search_limit: 123,
        ..Default::default()
    };
    write_skills_config(dir.path(), &cfg);
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(!result["enabled"].as_bool().unwrap());
    assert_eq!(result["search_limit"].as_i64().unwrap(), 123);
}

// config.save — invalid JSON shape

#[tokio::test]
async fn test_skills_config_save_invalid() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    // Pass an array, not an object — the object shape gate (BUG-20261120-027)
    // rejects it before deserialization (an array used to hit serde's
    // visit_seq arm = all-defaults valid value = silent reset).
    let data = serde_json::json!([1, 2, 3]);
    let result = handler.handle_cmd("config.save", Some(data), &ctx).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.contains("must be a JSON object"), "{err}");
}

/// BUG-20261120-027 回归锁：空数组（visit_seq 零元素 = 全字段 default 的
/// 合法值）必须被形状闸拦下，不得静默重置整份 skills 配置。
#[tokio::test]
async fn test_skills_config_save_empty_array_loud_rejected() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("config.save", Some(serde_json::json!([])), &ctx)
        .await;
    let err = result.unwrap_err();
    assert!(err.contains("must be a JSON object"), "{err}");
    assert!(err.contains("array"), "{err}");
    assert!(
        !dir.path().join("config/config.skills.json").exists(),
        "rejected save must not create the skills config file"
    );
}

#[tokio::test]
async fn test_skills_config_save_creates_config_dir() {
    // No config dir exists yet; save should still succeed and create it.
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    let save_data = serde_json::json!({
        "enabled": true,
        "max_concurrent_searches": 7,
    });
    let result = handler
        .handle_cmd("config.save", Some(save_data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["saved"].as_bool().unwrap());
    assert!(dir.path().join("config/config.skills.json").exists());
}

// config.update — selective field updates

#[tokio::test]
async fn test_skills_config_update_enabled() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_skills_config(dir.path(), &nemesis_config::SkillsFullConfig::default());
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "enabled": false });
    let result = handler
        .handle_cmd("config.update", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["updated"].as_bool().unwrap());

    // Verify persisted
    let result = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(!result["enabled"].as_bool().unwrap());
}

#[tokio::test]
async fn test_skills_config_update_search_cache() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_skills_config(dir.path(), &nemesis_config::SkillsFullConfig::default());
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({
        "search_cache": { "enabled": false, "max_size": 999, "ttl_seconds": 42 }
    });
    let result = handler
        .handle_cmd("config.update", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["updated"].as_bool().unwrap());

    let result = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let sc = &result["search_cache"];
    assert!(!sc["enabled"].as_bool().unwrap());
    assert_eq!(sc["max_size"].as_i64().unwrap(), 999);
    assert_eq!(sc["ttl_seconds"].as_i64().unwrap(), 42);
}

#[tokio::test]
async fn test_skills_config_update_max_concurrent() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_skills_config(dir.path(), &nemesis_config::SkillsFullConfig::default());
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "max_concurrent_searches": 11 });
    let result = handler
        .handle_cmd("config.update", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["updated"].as_bool().unwrap());

    let result = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["max_concurrent_searches"].as_i64().unwrap(), 11);
}

#[tokio::test]
async fn test_skills_config_update_clawhub() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_skills_config(dir.path(), &nemesis_config::SkillsFullConfig::default());
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({
        "clawhub": {
            "enabled": true,
            "base_url": "https://example.com",
            "convex_url": "https://convex.example.com",
            "timeout": 99,
        }
    });
    let result = handler
        .handle_cmd("config.update", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["updated"].as_bool().unwrap());

    let result = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let ch = &result["clawhub"];
    assert!(ch["enabled"].as_bool().unwrap());
    assert_eq!(ch["base_url"], "https://example.com");
    assert_eq!(ch["convex_url"], "https://convex.example.com");
    assert_eq!(ch["timeout"].as_i64().unwrap(), 99);
}

#[tokio::test]
async fn test_skills_config_update_empty_data() {
    // Empty object should not modify anything (no fields match), but still persist.
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_skills_config(dir.path(), &nemesis_config::SkillsFullConfig::default());
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({});
    let result = handler
        .handle_cmd("config.update", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["updated"].as_bool().unwrap());
}

// source.list — defaults + custom sources

#[tokio::test]
async fn test_skills_source_list_defaults() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("source.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let sources = result["sources"].as_array().unwrap();
    // Default has no github_sources on disk but the factory source merges in
    // append-if-absent（nemesisbot Skills/{slug}/SKILL.md，可关不可丢），
    // plus always includes clawhub + modelscope → 3.
    assert_eq!(sources.len(), 3);
    let types: Vec<&str> = sources
        .iter()
        .map(|s| s["type"].as_str().unwrap())
        .collect();
    assert!(types.contains(&"clawhub"));
    assert!(types.contains(&"modelscope"));
    let factory = sources
        .iter()
        .find(|s| s["name"] == "nemesisbot")
        .expect("factory source missing from source.list");
    assert_eq!(factory["type"], "github");
    assert_eq!(factory["repo"], "276793422/NemesisBot");
    assert_eq!(factory["skill_path_pattern"], "Skills/{slug}/SKILL.md");
}

#[tokio::test]
async fn test_skills_source_list_with_github() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let cfg = nemesis_config::SkillsFullConfig {
        github_sources: vec![nemesis_config::GitHubSourceConfig {
            name: "my-gh".to_string(),
            repo: "owner/repo".to_string(),
            enabled: true,
            branch: "main".to_string(),
            index_type: "github_api".to_string(),
            skill_path_pattern: "skills/{slug}/SKILL.md".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    write_skills_config(dir.path(), &cfg);
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("source.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let sources = result["sources"].as_array().unwrap();
    // 1 github on disk + factory merge (append-if-absent) + clawhub + modelscope = 4.
    assert_eq!(sources.len(), 4);
    let gh = sources.iter().find(|s| s["type"] == "github").unwrap();
    assert_eq!(gh["name"], "my-gh");
    assert_eq!(gh["repo"], "owner/repo");
    assert!(gh["enabled"].as_bool().unwrap());
}

// source.add.manual — happy + duplicate

#[tokio::test]
async fn test_skills_source_add_manual_happy() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_skills_config(dir.path(), &nemesis_config::SkillsFullConfig::default());
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({
        "name": "manual-src",
        "repo": "owner/manual-repo",
        "branch": "develop",
        "index_type": "skills_json",
        "skill_path_pattern": "skills.json",
    });
    let result = handler
        .handle_cmd("source.add.manual", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["success"].as_bool().unwrap());
    assert_eq!(result["source"]["name"], "manual-src");
    assert_eq!(result["source"]["repo"], "owner/manual-repo");

    // Persisted
    let list = handler
        .handle_cmd("source.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let gh = list["sources"]
        .as_array()
        .unwrap()
        .iter()
        // 按名字定位（出厂源 nemesisbot 合流后排在 github 首位，
        // find-by-type 会撞上它）
        .find(|s| s["name"] == "manual-src")
        .unwrap();
    assert_eq!(gh["branch"], "develop");
    assert_eq!(gh["index_type"], "skills_json");
}

#[tokio::test]
async fn test_skills_source_add_manual_defaults() {
    // Omit optional fields: branch / index_type / skill_path_pattern
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_skills_config(dir.path(), &nemesis_config::SkillsFullConfig::default());
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({
        "name": "min-src",
        "repo": "o/r",
    });
    let result = handler
        .handle_cmd("source.add.manual", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["success"].as_bool().unwrap());

    let list = handler
        .handle_cmd("source.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let gh = list["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "min-src")
        .unwrap();
    assert_eq!(gh["branch"], "main");
    assert_eq!(gh["index_type"], "github_api");
    assert_eq!(gh["skill_path_pattern"], "skills/{slug}/SKILL.md");
}

#[tokio::test]
async fn test_skills_source_add_manual_duplicate() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let cfg = nemesis_config::SkillsFullConfig {
        github_sources: vec![nemesis_config::GitHubSourceConfig {
            name: "dup".to_string(),
            repo: "o/r".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    write_skills_config(dir.path(), &cfg);
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "dup", "repo": "o/r" });
    let result = handler
        .handle_cmd("source.add.manual", Some(data), &ctx)
        .await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.contains("已存在"), "got: {}", err);
}

// source.remove — happy + not-found

#[tokio::test]
async fn test_skills_source_remove_happy() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let cfg = nemesis_config::SkillsFullConfig {
        github_sources: vec![nemesis_config::GitHubSourceConfig {
            name: "to-go".to_string(),
            repo: "o/r".to_string(),
            ..Default::default()
        }],
        ..Default::default()
    };
    write_skills_config(dir.path(), &cfg);
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "to-go" });
    let result = handler
        .handle_cmd("source.remove", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["removed"].as_bool().unwrap());
    assert_eq!(result["name"], "to-go");

    // Verify it's gone
    let list = handler
        .handle_cmd("source.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let has = list["sources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["name"] == "to-go");
    assert!(!has);
}

#[tokio::test]
async fn test_skills_source_remove_not_found() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_skills_config(dir.path(), &nemesis_config::SkillsFullConfig::default());
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "ghost" });
    let result = handler.handle_cmd("source.remove", Some(data), &ctx).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.contains("不存在"), "got: {}", err);
}

// source.toggle — github / clawhub / modelscope / unknown

#[tokio::test]
async fn test_skills_source_toggle_github() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let cfg = nemesis_config::SkillsFullConfig {
        github_sources: vec![nemesis_config::GitHubSourceConfig {
            name: "toggleable".to_string(),
            enabled: true,
            ..Default::default()
        }],
        ..Default::default()
    };
    write_skills_config(dir.path(), &cfg);
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "toggleable", "enabled": false });
    let result = handler
        .handle_cmd("source.toggle", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["toggled"].as_bool().unwrap());
    assert!(!result["enabled"].as_bool().unwrap());

    // Persisted
    let list = handler
        .handle_cmd("source.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let gh = list["sources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "toggleable")
        .unwrap();
    assert!(!gh["enabled"].as_bool().unwrap());
}

#[tokio::test]
async fn test_skills_source_toggle_default_enabled_true() {
    // Missing "enabled" field defaults to true
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let cfg = nemesis_config::SkillsFullConfig {
        github_sources: vec![nemesis_config::GitHubSourceConfig {
            name: "x".to_string(),
            enabled: false,
            ..Default::default()
        }],
        ..Default::default()
    };
    write_skills_config(dir.path(), &cfg);
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "x" });
    let result = handler
        .handle_cmd("source.toggle", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["enabled"].as_bool().unwrap());
}

#[tokio::test]
async fn test_skills_source_toggle_clawhub() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_skills_config(dir.path(), &nemesis_config::SkillsFullConfig::default());
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "clawhub", "enabled": false });
    let result = handler
        .handle_cmd("source.toggle", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["toggled"].as_bool().unwrap());

    // Also test capitalized form
    let data = serde_json::json!({ "name": "ClawHub", "enabled": true });
    let result = handler
        .handle_cmd("source.toggle", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["enabled"].as_bool().unwrap());
}

#[tokio::test]
async fn test_skills_source_toggle_modelscope() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_skills_config(dir.path(), &nemesis_config::SkillsFullConfig::default());
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "modelscope", "enabled": false });
    let result = handler
        .handle_cmd("source.toggle", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["toggled"].as_bool().unwrap());

    let data = serde_json::json!({ "name": "ModelScope", "enabled": true });
    let result = handler
        .handle_cmd("source.toggle", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["enabled"].as_bool().unwrap());
}

#[tokio::test]
async fn test_skills_source_toggle_unknown() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    write_skills_config(dir.path(), &nemesis_config::SkillsFullConfig::default());
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "no-such-source", "enabled": true });
    let result = handler.handle_cmd("source.toggle", Some(data), &ctx).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.contains("不存在"), "got: {}", err);
}

// search — empty registries (no network)

#[tokio::test]
async fn test_skills_search_no_sources_message() {
    // No sources configured → returns message prompting to add a source.
    // BUG-20261114-034：ModelScope 缺省已启用（与 Dashboard 面收敛）——本测试
    // 验证「无源」管道行为，显式关掉 ModelScope 保持密闭（不打真实 modelscope.cn）。
    // 出厂源 disabled 占位条目压制 apply_factory_sources（CI 密闭，不打真实
    // api.github.com；name/repo 无 serde default，缺 repo 整份解析失败回落
    // default 会复活出厂源）。
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config/config.skills.json"),
        r#"{"modelscope":{"enabled":false},"github_sources":[{"name":"nemesisbot","repo":"276793422/NemesisBot","enabled":false}]}"#,
    )
    .unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "query": "anything" });
    let result = handler
        .handle_cmd("search", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["query"], "anything");
    assert!(result["results"].as_array().unwrap().is_empty());
    assert!(result["message"].as_str().is_some());
}

// install — config.json 在场但读失败（BUG-20261217-033）：skills 安全策略
// 无法确认，安装在任何漏斗动作之前拒绝。repo 同样毒化——修后终局错误必须是
// 配置读取失败而非 GitHub 解析失败（零出网）。
#[tokio::test]
async fn test_skills_install_refuses_when_main_config_unreadable() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"skills": {"allow_unsigned": false"#,
    )
    .unwrap();
    let data = serde_json::json!({ "slug": "demo-skill", "repo": "bad slug" });
    let result = handler
        .handle_cmd("install", Some(data), &ctx)
        .await
        .expect_err("config 读失败必须拒绝安装");
    assert!(result.contains("config.json"), "err: {result}");
    assert!(result.contains("已拒绝安装"), "err: {result}");
    assert!(
        !dir.path().join("skills/demo-skill").exists(),
        "拒绝 = 零落盘"
    );
}

// install — already installed (no network)

#[tokio::test]
async fn test_skills_install_already_installed() {
    // Pre-existing skill dir + force=false → already_installed (no network)
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    std::fs::create_dir_all(ws.join("skills/pre-installed")).unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({
        "registry": "any-registry",
        "slug": "pre-installed",
    });
    let result = handler
        .handle_cmd("install", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["already_installed"].as_bool().unwrap());
    assert_eq!(result["slug"], "pre-installed");
}

#[tokio::test]
async fn test_skills_install_unknown_registry() {
    // No already-installed dir, force=false, but registry doesn't exist
    // → should fail with "源... 不存在"
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({
        "registry": "no-such-registry",
        "slug": "fresh-skill",
    });
    let result = handler.handle_cmd("install", Some(data), &ctx).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.contains("不存在"), "got: {}", err);
}

// shop_detail / shop_code — unknown registry (no network)

#[tokio::test]
async fn test_skills_shop_detail_unknown_registry() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "registry": "ghost-reg", "slug": "ghost-skill" });
    let result = handler.handle_cmd("shop_detail", Some(data), &ctx).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    assert!(err.contains("不存在"), "got: {}", err);
}

#[tokio::test]
async fn test_skills_shop_code_unknown_registry() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "registry": "ghost-reg", "slug": "ghost-skill" });
    let result = handler.handle_cmd("shop_code", Some(data), &ctx).await;
    // shop_code uses manager.get_skill_content which iterates registries;
    // unknown registry yields an error.
    assert!(result.is_err());
}

// browse — no sources configured (no network)

#[tokio::test]
async fn test_skills_browse_empty_results() {
    // Default config has no sources, so browse should return empty items
    // or an error from the registry call. We tolerate either.
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({});
    let result = handler.handle_cmd("browse", Some(data), &ctx).await;
    // Either success with empty items, or error — both fine; no network.
    match result {
        Ok(Some(v)) => {
            let _items = v["items"].as_array().unwrap();
        }
        Ok(None) => {}
        Err(_) => {}
    }
}

#[tokio::test]
async fn test_skills_browse_with_params() {
    // Provide all optional params (registry/sort/limit/cursor); just verify
    // the call doesn't panic on parsing.
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({
        "registry": "clawhub",
        "sort": "newest",
        "limit": 5u64,
        "cursor": "abc",
    });
    let _ = handler.handle_cmd("browse", Some(data), &ctx).await;
}

// uninstall — error removing non-empty dir edge cases

#[tokio::test]
async fn test_skills_uninstall_removes_subdir_contents() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let skill_dir = ws.join("skills/multi");
    std::fs::create_dir_all(skill_dir.join("sub")).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "x").unwrap();
    std::fs::write(skill_dir.join("sub/file.txt"), "y").unwrap();
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "name": "multi" });
    let result = handler
        .handle_cmd("uninstall", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(result["uninstalled"].as_bool().unwrap());
    assert!(!skill_dir.exists());
}

// detail / open_dir 的 name 参数路径安全闸
// （裸拼 skills/<name>：detail 读任意 */SKILL.md；open_dir explorer 打开
// workspace 外任意目录 + 报错泄露绝对路径 = 存在性 oracle）

#[tokio::test]
async fn test_skills_detail_hostile_names_rejected() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    // 种一个真实技能，确保拒绝来自闸而非目录缺席。
    let skill_dir = dir.path().join("skills/demo");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(skill_dir.join("SKILL.md"), "demo content").unwrap();
    let ctx = make_ctx(&dir);

    for hostile in ["", "..", "../..", "a/b", "a\\b", ".", "con"] {
        let data = serde_json::json!({ "name": hostile });
        let result = handler.handle_cmd("detail", Some(data), &ctx).await;
        assert!(
            result.is_err(),
            "hostile name {:?} must be rejected",
            hostile
        );
        let err = result.unwrap_err();
        assert!(
            err.contains("invalid skill name"),
            "hostile name {:?} error must come from the slug gate, got: {}",
            hostile,
            err
        );
    }
    // 合法名不误伤。
    let data = serde_json::json!({ "name": "demo" });
    let result = handler
        .handle_cmd("detail", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["content"].as_str().unwrap(), "demo content");
}

#[tokio::test]
async fn test_skills_open_dir_hostile_names_rejected_before_spawn() {
    let handler = skills::SkillsHandler::new();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    for hostile in ["", "..", "../..", "..\\..\\", "a/b"] {
        let data = serde_json::json!({ "name": hostile });
        // 闸在 resolve_skill_dir 内、进程 spawn 之前——拒绝且不开 explorer。
        assert!(
            handler
                .handle_cmd("open_dir", Some(data), &ctx)
                .await
                .is_err(),
            "hostile name {:?} must be rejected",
            hostile
        );
    }
}

#[tokio::test]
async fn test_skills_resolve_skill_dir_rejects_traversal() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_string_lossy().to_string();
    for hostile in ["", "..", "../..", "a/b", "a\\b", ".", "aux"] {
        let err = skills::SkillsHandler::resolve_skill_dir(&ws, hostile).unwrap_err();
        assert!(
            err.contains("invalid skill name"),
            "resolve_skill_dir({:?}) must fail at the slug gate, got: {}",
            hostile,
            err
        );
    }
    // 合法名照常（目录存在时返回路径）。
    std::fs::create_dir_all(dir.path().join("skills/demo")).unwrap();
    let ok = skills::SkillsHandler::resolve_skill_dir(&ws, "demo").unwrap();
    assert!(ok.ends_with("skills/demo"));
    // 合法名目录缺席照常报 not found（原错误语义不变）。
    let err = skills::SkillsHandler::resolve_skill_dir(&ws, "ghost").unwrap_err();
    assert!(err.contains("not found"), "got: {}", err);
}
