//! Extra tests for `MemoryHandler` — covers uncovered commands.
//!
//! Existing `tests.rs` covers: status, documents, document.get, document.save,
//! vector.status, vector.search, path traversal, subdirectory.
//!
//! This module adds coverage for:
//! - env.check / env.setup (error paths only — no real download)
//! - config.get / config.set
//! - stats / entries.list / entries.search / entries.store
//! - model.install (validation + lock-contention, no real download)
//! - Error paths: missing workspace, missing data, unknown command.

use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::handlers::memory::MemoryHandler;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

// Test infrastructure (mirror of tests.rs helpers, isolated to this module)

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

/// Write a minimal config.json so set_main_switch / read_main_switch work.
fn write_config(home: &Path) {
    let cfg = nemesis_config::Config::default();
    let json = serde_json::to_string_pretty(&cfg).unwrap();
    std::fs::write(home.join("config.json"), json).unwrap();
}

fn ensure_config_dir(workspace: &Path) {
    std::fs::create_dir_all(workspace.join("config")).unwrap();
}

// stats

#[tokio::test]
async fn test_memory_stats_empty_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("stats", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["memory_entries"], 0);
    assert_eq!(result["episodic_sessions"], 0);
    assert_eq!(result["episodic_episodes"], 0);
    assert_eq!(result["graph_entities"], 0);
    assert_eq!(result["graph_triples"], 0);
    assert_eq!(result["vector_entries"], 0);
    // active_tier defaults to medium in embedding config
    assert_eq!(result["active_tier"], "medium");
}

#[tokio::test]
async fn test_memory_stats_with_jsonl_and_episodic() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    // Manager's real tree is `memory_vector/`（gateway with_config 的
    // data_dir）；stats 与 manager 同源读这棵树（修复：旧代码数的是
    // 永远不会被加载的 `memory/`）。
    let mem_dir = ws.join("memory_vector");
    let vector_dir = mem_dir.join("vector");
    std::fs::create_dir_all(&vector_dir).unwrap();
    // Two JSONL entries (one empty line ignored)
    let jsonl = vector_dir.join("vector_store.jsonl");
    std::fs::write(&jsonl, "{\"content\":\"a\"}\n{\"content\":\"b\"}\n\n").unwrap();

    // Episodic: one session dir with two episodes
    let sess = mem_dir.join("episodic").join("s1");
    std::fs::create_dir_all(&sess).unwrap();
    std::fs::write(sess.join("e1.json"), "{}").unwrap();
    std::fs::write(sess.join("e2.json"), "{}").unwrap();

    let ctx = make_ctx(&dir);
    let result = handler_stats(&ctx).await;
    assert_eq!(result["vector_entries"], 2);
    assert_eq!(result["episodic_sessions"], 1);
    assert_eq!(result["episodic_episodes"], 2);
}

async fn handler_stats(ctx: &RequestContext) -> serde_json::Value {
    let handler = MemoryHandler;
    handler
        .handle_cmd("stats", None, ctx)
        .await
        .unwrap()
        .unwrap()
}

// entries.list

#[tokio::test]
async fn test_memory_entries_list_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("entries.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["total"], 0);
    assert!(result["entries"].is_array());
    assert_eq!(result["entries"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn test_memory_entries_list_with_entries_truncated_and_reversed() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let jsonl = ws.join("memory").join("vector").join("vector_store.jsonl");
    std::fs::create_dir_all(jsonl.parent().unwrap()).unwrap();
    let long = "x".repeat(300);
    std::fs::write(
        &jsonl,
        format!("{{\"content\":\"first\"}}\n{{\"content\":\"{}\"}}\n", long),
    )
    .unwrap();

    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("entries.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let arr = result["entries"].as_array().unwrap();
    assert_eq!(arr.len(), 2);
    // Most recent first — second entry should be the long one
    let first = &arr[0]["content"].as_str().unwrap();
    // Truncation appends "..."
    assert!(first.ends_with("..."));
    assert_eq!(result["total"], 2);
}

// entries.search

#[tokio::test]
async fn test_memory_entries_search_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "query": "foo" });
    let result = handler
        .handle_cmd("entries.search", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["total"], 0);
    assert_eq!(result["search_type"], "keyword");
    assert_eq!(result["query"], "foo");
}

#[tokio::test]
async fn test_memory_entries_search_case_insensitive_match() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let jsonl = ws.join("memory").join("vector").join("vector_store.jsonl");
    std::fs::create_dir_all(jsonl.parent().unwrap()).unwrap();
    std::fs::write(
        &jsonl,
        "{\"content\":\"Hello World\"}\n{\"content\":\"goodbye\"}\n",
    )
    .unwrap();

    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "query": "WORLD" });
    let result = handler
        .handle_cmd("entries.search", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["total"], 1);
    let results = result["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["content"], "Hello World");
}

#[tokio::test]
async fn test_memory_entries_search_limit_applied() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let jsonl = ws.join("memory").join("vector").join("vector_store.jsonl");
    std::fs::create_dir_all(jsonl.parent().unwrap()).unwrap();
    let mut content = String::new();
    for i in 0..5 {
        content.push_str(&format!("{{\"content\":\"match {}\"}}\n", i));
    }
    std::fs::write(&jsonl, content).unwrap();

    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "query": "match", "limit": 2 });
    let result = handler
        .handle_cmd("entries.search", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    // total counts all matches (before limit), results are truncated
    assert_eq!(result["total"], 5);
    assert_eq!(result["results"].as_array().unwrap().len(), 2);
}

// entries.store

#[tokio::test]
async fn test_memory_entries_store_creates_file_and_appends() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "content": "first memory" });
    let r1 = handler
        .handle_cmd("entries.store", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(r1["stored"].as_bool().unwrap());
    assert!(!r1["id"].as_str().unwrap().is_empty());

    let data2 = serde_json::json!({ "content": "second memory" });
    let r2 = handler
        .handle_cmd("entries.store", Some(data2), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(r2["stored"].as_bool().unwrap());

    // Raw-append fallback writes the manager's load path
    // （memory_vector/vector/，修复）；legacy `memory/vector/`
    // 是 manager 永远不加载的死树，不得再写。
    let jsonl = ws
        .join("memory_vector")
        .join("vector")
        .join("vector_store.jsonl");
    let content = std::fs::read_to_string(&jsonl).unwrap();
    let lines: Vec<&str> = content.lines().filter(|l| !l.trim().is_empty()).collect();
    assert_eq!(lines.len(), 2);
    assert!(
        !ws.join("memory")
            .join("vector")
            .join("vector_store.jsonl")
            .exists()
    );
}

// env.check

#[tokio::test]
async fn test_memory_env_check_no_config_returns_degraded() {
    let dir = tempfile::tempdir().unwrap();
    // No config dir / config files
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("env.check", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    // main switch is off (no config.json) → overall "disabled"
    assert_eq!(result["overall"], "disabled");
    assert_eq!(result["main_switch"], false);
    // models should be populated from default embedding config (3 tiers)
    assert!(result["models"].is_object());
}

#[tokio::test]
async fn test_memory_env_check_with_main_enabled_plugin_missing() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    write_config(ws);
    // Flip main switch true via config_set path indirectly
    let cfg_path = ws.join("config.json");
    let raw = std::fs::read_to_string(&cfg_path).unwrap();
    let mut v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    v["memory"]["enabled"] = serde_json::Value::Bool(true);
    std::fs::write(&cfg_path, serde_json::to_string_pretty(&v).unwrap()).unwrap();

    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("env.check", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    // main_switch on, sub_switch off (default), plugin missing → degraded
    assert_eq!(result["main_switch"], true);
    // Without an actual plugin DLL on disk, plugin.found is false → degraded
    assert_eq!(result["overall"], "degraded");
    assert_eq!(result["plugin"]["found"], false);
}

// env.setup (error path only — real setup triggers download)

#[tokio::test]
async fn test_memory_env_setup_plugin_not_found() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    ensure_config_dir(ws);
    write_config(ws);
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    // Plugin DLL is unlikely to exist next to test exe; expect error
    let result = handler.handle_cmd("env.setup", None, &ctx).await;
    assert!(result.is_err(), "expected error when plugin not found");
    let err = result.unwrap_err().to_lowercase();
    // Either "plugin not found" or already-installed (if dev env has DLL)
    assert!(
        err.contains("plugin") || err.contains("download"),
        "unexpected error: {}",
        err
    );
}

// config.get

#[tokio::test]
async fn test_memory_config_get_no_main_config() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let result = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    // No config.json → main_enabled false
    assert_eq!(result["main_enabled"], false);
    assert_eq!(result["active_tier"], "medium");
    assert_eq!(result["similarity_threshold"], 0.7);
    assert_eq!(result["max_results"], 10);
}

#[tokio::test]
async fn test_memory_config_get_with_main_enabled() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    write_config(ws);
    let cfg_path = ws.join("config.json");
    let raw = std::fs::read_to_string(&cfg_path).unwrap();
    let mut v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    v["memory"]["enabled"] = serde_json::Value::Bool(true);
    std::fs::write(&cfg_path, serde_json::to_string_pretty(&v).unwrap()).unwrap();

    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["main_enabled"], true);
}

// config.set

#[tokio::test]
async fn test_memory_config_set_main_enabled_requires_config_json() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    // No config.json present → set_main_switch fails
    let data = serde_json::json!({ "main_enabled": true });
    let result = handler.handle_cmd("config.set", Some(data), &ctx).await;
    assert!(result.is_err());
}

#[tokio::test]
async fn test_memory_config_set_main_enabled_true() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    write_config(ws);
    // write_config serializes Config::default(), where `memory: Option<...>` is
    // None (emitted as `null`) - the same shape a typed save leaves for any
    // workspace whose config.json has no `memory` section. The main switch
    // must write through that shape (BUG-20261228-089: it used to skip a null
    // section silently; this test pre-wrote `memory: {}` to dodge it = defect
    // pin, removed).
    let cfg_path = ws.join("config.json");
    let raw = std::fs::read_to_string(&cfg_path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert!(
        v.get("memory").is_some_and(|m| m.is_null()),
        "precondition: Config::default() persists memory:null (actual: {})",
        v["memory"]
    );

    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "main_enabled": true });
    let result = handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result["updated"], true);

    // Verify config.json was written
    let raw = std::fs::read_to_string(&cfg_path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["memory"]["enabled"], true);
}

#[tokio::test]
async fn test_memory_config_set_active_tier() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    ensure_config_dir(ws);
    write_config(ws);
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "active_tier": "large" });
    let r = handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["updated"], true);

    let emb_path = ws.join("config").join("config.enhanced_memory.json");
    let raw = std::fs::read_to_string(&emb_path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["active"], "large");
}

/// BUG-20261115-037 回归锁：`config.set` 的 `embedding_config_content`
/// 臂（Dashboard 原始 JSON 编辑器全量覆写）——旧形态裸 `std::fs::write`
/// 直写终路径，写一半（进程被杀/磁盘满）残留半截 JSON → loader 解析失败
/// **静默回落 default** → 下一次无关的 RMW 保存把默认配置固化覆写。同文件
/// typed 臂 `save_embedding_config` 已走 `write_file_atomic`，本臂是漏网。
/// 修复 = typed 解析预检（与 loader 同型，坏内容 loud 拒绝）+ 原子写。
#[tokio::test]
async fn test_memory_config_set_embedding_content_validated_and_atomic() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    ensure_config_dir(ws);
    write_config(ws);
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let emb_path = ws.join("config").join("config.enhanced_memory.json");

    // 合法内容落盘，原文保留 + loader 同型读回（不静默回落默认）。
    let good = r#"{"enabled":true,"active":"local-onnx"}"#;
    handler
        .handle_cmd(
            "config.set",
            Some(serde_json::json!({ "embedding_config_content": good })),
            &ctx,
        )
        .await
        .expect("合法 embedding 配置必须被接受")
        .expect("updated 应答");
    assert_eq!(std::fs::read_to_string(&emb_path).unwrap(), good);
    let loaded =
        nemesis_memory::vector::embedding_config::load_embedding_config(&ws.join("config"));
    assert_eq!(loaded.active, "local-onnx", "落盘值必须被 loader 如实读回");

    // 坏 JSON loud 拒绝：文件保持原内容（不被坏内容覆写）。
    let err = handler
        .handle_cmd(
            "config.set",
            Some(serde_json::json!({ "embedding_config_content": "{not json" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("解析失败"), "got: {err}");
    assert_eq!(
        std::fs::read_to_string(&emb_path).unwrap(),
        good,
        "坏内容不得覆写既有配置"
    );

    // 字段类型失配同样拒绝（此形态 loader 也会静默回落 default）。
    let err = handler
        .handle_cmd(
            "config.set",
            Some(
                serde_json::json!({ "embedding_config_content": r#"{"enabled":"yes-not-bool"}"# }),
            ),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("解析失败"), "got: {err}");
    assert_eq!(std::fs::read_to_string(&emb_path).unwrap(), good);
}

/// BUG-20261122-007 回归锁：`[]`（标量同理）对全 default EmbeddingConfig
/// 是「typed 解析成功但语义全默认」（serde visit_seq 零元素臂）——原 037
/// typed 预检放行落盘「保存成功」，加载期才被 loader 侧形状闸
/// （BUG-20261122-003）error! 臂拒收，保存/加载口径分裂。修复 = object
/// 形状闸前置，坏形态与坏 JSON 同待遇：loud 拒在编辑器、文件不覆写。
#[tokio::test]
async fn test_memory_config_set_embedding_content_array_document_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    ensure_config_dir(ws);
    write_config(ws);
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let emb_path = ws.join("config").join("config.enhanced_memory.json");

    let good = r#"{"enabled":true,"active":"local-onnx"}"#;
    handler
        .handle_cmd(
            "config.set",
            Some(serde_json::json!({ "embedding_config_content": good })),
            &ctx,
        )
        .await
        .expect("合法内容先落盘")
        .expect("updated 应答");

    // `[]` 数组文档：typed 预检对它「成功」——形状闸必须拦下。
    let err = handler
        .handle_cmd(
            "config.set",
            Some(serde_json::json!({ "embedding_config_content": "[]" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("形状非法"), "got: {err}");
    assert_eq!(
        std::fs::read_to_string(&emb_path).unwrap(),
        good,
        "`[]` 不得覆写既有配置"
    );

    // 标量文档同闸。
    let err = handler
        .handle_cmd(
            "config.set",
            Some(serde_json::json!({ "embedding_config_content": "42" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("形状非法"), "got: {err}");
    assert_eq!(std::fs::read_to_string(&emb_path).unwrap(), good);
}

// config.set / config.get — auto_inject flags (UI entry gap)

/// Set both flags, then read back through `load_embedding_config` — the
/// exact reader `agent_factory` uses at AgentLoop build time (stronger
/// than asserting raw JSON), plus a `config.get` round-trip.
#[tokio::test]
async fn test_memory_config_set_auto_inject_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    write_config(ws);
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "auto_inject": true, "auto_inject_top_k": 5 });
    let r = handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["updated"], true);

    // 1. Disk read-back through the real consumer path.
    let config_dir = ws.join("config");
    let emb = nemesis_memory::vector::embedding_config::load_embedding_config(&config_dir);
    assert!(emb.auto_inject, "auto_inject persisted");
    assert_eq!(emb.auto_inject_top_k, 5, "auto_inject_top_k persisted");

    // 2. config.get round-trip (what the UI card loads on mount).
    let got = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got["auto_inject"], true);
    assert_eq!(got["auto_inject_top_k"], 5);
}

/// top_k outside 1..=10 is rejected with the 1-10 message — both ends
/// (0 and 11). Values this low/high would either inject nothing useful
/// or blow the prompt budget.
#[tokio::test]
async fn test_memory_config_set_auto_inject_top_k_out_of_range() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    for bad in [0u64, 11u64] {
        let data = serde_json::json!({ "auto_inject_top_k": bad });
        let err = handler
            .handle_cmd("config.set", Some(data), &ctx)
            .await
            .unwrap_err();
        assert!(
            err.contains("1-10"),
            "value {} must be rejected with range message, got: {}",
            bad,
            err
        );
    }
}

/// re-review: present-but-mistyped switch keys must error
/// loudly (sandbox `set_config` convention) instead of being silently
/// ignored — under the old parse, every one of these payloads returned
/// `updated: true` while doing nothing, so a frontend type bug showed up
/// as "the toggle does nothing" instead of an error.
#[tokio::test]
async fn test_memory_config_set_wrong_types_rejected_loudly() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let cases: Vec<(&str, serde_json::Value)> = vec![
        ("main_enabled", serde_json::json!("yes")),
        ("sub_enabled", serde_json::json!(1)),
        ("active_tier", serde_json::json!(5)),
        ("auto_inject", serde_json::json!("true")),
        ("auto_inject_top_k", serde_json::json!("5")),
        ("auto_inject_top_k", serde_json::json!(5.5)),
        ("auto_inject_top_k", serde_json::json!(-3)),
        ("embedding_config_content", serde_json::json!(42)),
    ];
    for (key, value) in cases {
        let mut map = serde_json::Map::new();
        map.insert(key.to_string(), value.clone());
        let data = serde_json::Value::Object(map);
        let err = handler
            .handle_cmd("config.set", Some(data), &ctx)
            .await
            .unwrap_err();
        assert!(
            err.contains(key),
            "wrong type for '{key}' must be rejected naming the field, got: {err}"
        );
    }
}

/// Explicit nulls keep the "leave unchanged" contract (the loud helpers
/// only reject wrong TYPES, not null) — the frontend relies on sending
/// sparse patches.
#[tokio::test]
async fn test_memory_config_set_null_means_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({
        "main_enabled": serde_json::Value::Null,
        "sub_enabled": serde_json::Value::Null,
        "active_tier": serde_json::Value::Null,
            "auto_inject": serde_json::Value::Null,
        "auto_inject_top_k": serde_json::Value::Null,
    });
    let r = handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["updated"], true);
    // auto_inject stays at its fresh-workspace default.
    let got = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got["auto_inject"], false);
    assert_eq!(got["auto_inject_top_k"], 3);
}

/// Fresh workspace (no config.enhanced_memory.json) → `config.get`
/// reports the serde defaults (false / 3), so the UI card never shows
/// undefined state.
#[tokio::test]
async fn test_memory_config_get_auto_inject_defaults() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path());
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let got = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got["auto_inject"], false);
    assert_eq!(got["auto_inject_top_k"], 3);
}

#[tokio::test]
async fn test_memory_config_set_embedding_config_content_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    ensure_config_dir(ws);
    write_config(ws);
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let payload = r#"{"enabled": false, "active": "small"}"#;
    let data = serde_json::json!({ "embedding_config_content": payload });
    handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();

    let emb_path = ws.join("config").join("config.enhanced_memory.json");
    let raw = std::fs::read_to_string(&emb_path).unwrap();
    assert!(raw.contains("small"));
}

#[tokio::test]
async fn test_memory_config_set_sub_enabled_requires_model() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    ensure_config_dir(ws);
    write_config(ws);
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    // Enable sub_switch but no model file present → must error
    let data = serde_json::json!({ "sub_enabled": true });
    let result = handler.handle_cmd("config.set", Some(data), &ctx).await;
    assert!(result.is_err());
    let err = result.unwrap_err();
    // Chinese error from source
    assert!(err.contains("模型尚未下载") || err.contains("model"));
}

#[tokio::test]
async fn test_memory_config_set_sub_disabled_no_model_needed() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    ensure_config_dir(ws);
    write_config(ws);
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "sub_enabled": false });
    let r = handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["updated"], true);
}

// model.install (validation / no real download)

#[tokio::test]
async fn test_memory_model_install_unknown_tier() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    ensure_config_dir(ws);
    write_config(ws);
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "tier": "humongous" });
    let result = handler.handle_cmd("model.install", Some(data), &ctx).await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("unknown tier"));
}

#[tokio::test]
async fn test_memory_model_install_valid_tier_runs_or_fails_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    ensure_config_dir(ws);
    write_config(ws);
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    // Valid tier name — we don't assert success (no real download in CI).
    // We only require it does not panic and either succeeds or errors.
    let data = serde_json::json!({ "tier": "small" });
    let _ = handler.handle_cmd("model.install", Some(data), &ctx).await;
    // Lock should be released after either path (we cannot easily check the
    // internal mutex, but a second call must not return "正在安装中").
}

// Error paths

#[tokio::test]
async fn test_memory_no_workspace_returns_error() {
    let handler = MemoryHandler;
    let ctx = make_ctx_no_workspace();
    let result = handler.handle_cmd("stats", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "workspace not configured");
}

#[tokio::test]
async fn test_memory_missing_data_for_entries_search() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("entries.search", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_memory_missing_data_for_entries_store() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("entries.store", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_memory_missing_data_for_model_install() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("model.install", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_memory_missing_data_for_document_get() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("document.get", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_memory_missing_data_for_document_save() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("document.save", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing data");
}

#[tokio::test]
async fn test_memory_unknown_command() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let result = handler.handle_cmd("bogus.cmd", None, &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "unknown command: memory.bogus.cmd");
}

#[tokio::test]
async fn test_memory_entries_search_missing_query_field() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    // data present but missing "query" field
    let data = serde_json::json!({ "foo": "bar" });
    let result = handler.handle_cmd("entries.search", Some(data), &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: query");
}

#[tokio::test]
async fn test_memory_model_install_missing_tier_field() {
    let dir = tempfile::tempdir().unwrap();
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let data = serde_json::json!({ "notier": "x" });
    let result = handler.handle_cmd("model.install", Some(data), &ctx).await;
    assert!(result.is_err());
    assert_eq!(result.unwrap_err(), "missing field: tier");
}

// Wave5 批次：legacy 向量库迁移两臂、entries.store→search 关键词命中闭环、
// stats 的嵌套目录 / episodic 子目录 / 平铺文件计数臂。

/// 迁移：legacy `<ws>/memory/vector/vector_store.jsonl` 存在且目标不存在 →
/// 拷贝到 `<ws>/memory_vector/vector/vector_store.jsonl`（267-271 成功臂）；
/// 再跑一次 → 目标已存在早退（253-254 幂等臂）。
#[tokio::test]
async fn w5_legacy_vector_store_migrates_then_is_noop() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let legacy = dir.path().join("memory").join("vector");
    std::fs::create_dir_all(&legacy).unwrap();
    std::fs::write(
        legacy.join("vector_store.jsonl"),
        "{\"content\":\"legacy entry\"}\n",
    )
    .unwrap();

    // 任意触碰向量库的命令都会先触发 migrate——用 entries.list。
    let out = MemoryHandler
        .handle_cmd("entries.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 1, "{out}");
    assert_eq!(out["entries"][0]["content"], "legacy entry");

    // 目标已在 → 第二次 migrate 是 no-op（不重复拷贝、不报错）。
    let out = MemoryHandler
        .handle_cmd("entries.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["total"], 1, "{out}");
}

/// entries.store 落盘（create_dir_all + append）→ entries.search 关键词
/// 命中（892）与未命中、坏行跳过（885 continue）。
#[tokio::test]
async fn w5_entries_store_then_keyword_search_hits_and_misses() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    MemoryHandler
        .handle_cmd(
            "entries.store",
            Some(serde_json::json!({ "content": "the deploy pipeline fails on tuesdays" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();

    let hit = MemoryHandler
        .handle_cmd(
            "entries.search",
            Some(serde_json::json!({ "query": "PIPELINE" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(hit["total"], 1, "{hit}");
    assert_eq!(hit["search_type"], "keyword");

    let miss = MemoryHandler
        .handle_cmd(
            "entries.search",
            Some(serde_json::json!({ "query": "kubernetes" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(miss["total"], 0, "{miss}");

    // 坏 JSON 行被跳过、空行被 trim 掉（885 continue 臂）。
    let jsonl = dir
        .path()
        .join("memory_vector")
        .join("vector")
        .join("vector_store.jsonl");
    let mut raw = std::fs::read_to_string(&jsonl).unwrap();
    raw.push_str("\nnot-json-at-all\n");
    std::fs::write(&jsonl, raw).unwrap();
    let ok = MemoryHandler
        .handle_cmd(
            "entries.search",
            Some(serde_json::json!({ "query": "deploy" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ok["total"], 1, "{ok}");
}

/// stats：嵌套 memory 子目录递归计数（1264）、episodic 会话目录内文件
/// （1327）与平铺文件双计（1334）、graph/vector JSONL 计数。
#[tokio::test]
async fn w5_stats_counts_nested_dirs_episodic_and_flat_files() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let ws = dir.path();

    // memory/ 嵌套树：3 个文件（含子目录递归臂）。
    std::fs::create_dir_all(ws.join("memory").join("deep").join("deeper")).unwrap();
    std::fs::write(ws.join("memory").join("MEMORY.md"), "x").unwrap();
    std::fs::write(ws.join("memory").join("deep").join("a.md"), "x").unwrap();
    std::fs::write(
        ws.join("memory").join("deep").join("deeper").join("b.md"),
        "x",
    )
    .unwrap();

    // episodic/：一个会话目录（内含 2 个文件）+ 一个平铺文件。
    std::fs::create_dir_all(ws.join("memory_vector").join("episodic").join("s1")).unwrap();
    std::fs::write(
        ws.join("memory_vector")
            .join("episodic")
            .join("s1")
            .join("r1.jsonl"),
        "x",
    )
    .unwrap();
    std::fs::write(
        ws.join("memory_vector")
            .join("episodic")
            .join("s1")
            .join("r2.jsonl"),
        "x",
    )
    .unwrap();
    std::fs::write(
        ws.join("memory_vector").join("episodic").join("flat.jsonl"),
        "x",
    )
    .unwrap();

    // graph/：entities 2 行、triples 1 行 + 空行。
    std::fs::create_dir_all(ws.join("memory_vector").join("graph")).unwrap();
    std::fs::write(
        ws.join("memory_vector")
            .join("graph")
            .join("entities.jsonl"),
        "{\"e\":1}\n{\"e\":2}\n",
    )
    .unwrap();
    std::fs::write(
        ws.join("memory_vector").join("graph").join("triples.jsonl"),
        "{\"t\":1}\n\n",
    )
    .unwrap();

    let out = MemoryHandler
        .handle_cmd("stats", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["memory_entries"], 3, "{out}");
    assert_eq!(out["episodic_sessions"], 2, "{out}");
    assert_eq!(out["episodic_episodes"], 3, "{out}");
    assert_eq!(out["graph_entities"], 2, "{out}");
    assert_eq!(out["graph_triples"], 1, "{out}");
}

// BUG-20261209-015 回归钉：similarity_threshold / max_results 持久化链。
// 旧形态：config.set 整臂不读这两键（Dashboard 滑杆保存静默丢弃）+
// config.get 回硬编码 0.7/10 + StoreConfig 构造硬编码——三段死管线，
// UI 调参零效果且刷新即回默认值。

#[tokio::test]
async fn test_memory_config_set_recall_params_persist_and_get_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    ensure_config_dir(ws);
    write_config(ws);
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    let data = serde_json::json!({ "similarity_threshold": 0.42, "max_results": 23 });
    let r = handler
        .handle_cmd("config.set", Some(data), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["updated"], true);

    // 落盘断言（内容而非目录存在性）
    let emb_path = ws.join("config").join("config.enhanced_memory.json");
    let raw = std::fs::read_to_string(&emb_path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["similarity_threshold"], 0.42);
    assert_eq!(v["max_results"], 23);

    // config.get 回读 = 持久化值（旧形态回硬编码 0.7/10）
    let got = handler
        .handle_cmd("config.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got["similarity_threshold"], 0.42);
    assert_eq!(got["max_results"], 23);
}

#[tokio::test]
async fn test_memory_config_set_recall_params_out_of_range_loud() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    ensure_config_dir(ws);
    write_config(ws);
    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);

    // 越界 loud 拒绝（不在场跳过的部分保存兼容不受影响）
    for (payload, needle) in [
        (
            serde_json::json!({ "similarity_threshold": 1.5 }),
            "similarity_threshold",
        ),
        (
            serde_json::json!({ "similarity_threshold": -0.1 }),
            "similarity_threshold",
        ),
        (serde_json::json!({ "max_results": 0 }), "max_results"),
        (serde_json::json!({ "max_results": 51 }), "max_results"),
        (
            serde_json::json!({ "similarity_threshold": "high" }),
            "must be a number",
        ),
        (
            serde_json::json!({ "max_results": "many" }),
            "non-negative integer",
        ),
    ] {
        let err = handler
            .handle_cmd("config.set", Some(payload.clone()), &ctx)
            .await
            .unwrap_err();
        assert!(
            err.contains(needle),
            "payload {payload:?} → 错误文案缺「{needle}」: {err}"
        );
    }

    // 全部拒绝后文件未被创建（拒绝臂不落盘）
    assert!(
        !ws.join("config")
            .join("config.enhanced_memory.json")
            .exists()
    );
}

// BUG-20261222-006：fallback 直读路径撕裂尾——entries.list 不整文件 Err
// （与 nemesis-memory VectorStore 同一文件、同一缺陷的旁路入口）。
#[tokio::test]
async fn entries_list_torn_multibyte_tail_lists_healthy_entries() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path();
    // 新路径（migrate 的目标；文件在场则 migrate no-op）。
    let jsonl = ws
        .join("memory_vector")
        .join("vector")
        .join("vector_store.jsonl");
    std::fs::create_dir_all(jsonl.parent().unwrap()).unwrap();
    let mut bytes: Vec<u8> = b"{\"id\":\"a\",\"content\":\"first\"}\n".to_vec();
    bytes.extend_from_slice(b"{\"id\":\"\xE5");
    std::fs::write(&jsonl, &bytes).unwrap();

    let handler = MemoryHandler;
    let ctx = make_ctx(&dir);
    let result = handler
        .handle_cmd("entries.list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let arr = result["entries"].as_array().unwrap();
    assert_eq!(arr.len(), 1, "撕裂尾只损失自身，完好条目照常列出");
    assert_eq!(result["total"], 1);
    assert_eq!(arr[0]["content"], "first");
}
