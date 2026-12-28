//! Tests for the private migration helper in `handlers/memory.rs`
//! (4b layer-1 gap fill — `migrate_legacy_vector_store` /
//! `vector_store_jsonl_path` had zero coverage; sibling
//! `memory_extra_tests.rs` covers the public commands only).
//!
//! Why a dedicated module: `memory_extra_tests` hangs off `handlers`
//! (sibling module), which cannot see `handlers::memory`'s private fns;
//! this file IS a child of `handlers::memory`, so `super:` reaches them.

use super::{migrate_legacy_vector_store, vector_store_jsonl_path};

fn legacy_path(ws: &std::path::Path) -> std::path::PathBuf {
    ws.join("memory").join("vector").join("vector_store.jsonl")
}

#[test]
fn migrates_legacy_file_to_manager_path_with_same_bytes() {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(legacy_path(ws.path()).parent().unwrap()).unwrap();
    std::fs::write(legacy_path(ws.path()), "line1\nline2\n").unwrap();

    migrate_legacy_vector_store(ws.path().to_str().unwrap());

    let target = vector_store_jsonl_path(ws.path().to_str().unwrap());
    assert!(
        target.is_file(),
        "target {} must exist after migration",
        target.display()
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "line1\nline2\n",
        "copy must be byte-identical"
    );
    assert!(
        legacy_path(ws.path()).is_file(),
        "legacy copy is kept (one-way copy, not a move)"
    );
}

#[test]
fn does_not_overwrite_existing_target() {
    let ws = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(legacy_path(ws.path()).parent().unwrap()).unwrap();
    std::fs::write(legacy_path(ws.path()), "LEGACY-BYTES").unwrap();

    let target = vector_store_jsonl_path(ws.path().to_str().unwrap());
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    std::fs::write(&target, "CURRENT-BYTES").unwrap();

    migrate_legacy_vector_store(ws.path().to_str().unwrap());

    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "CURRENT-BYTES",
        "an existing target must win — migration never overwrites newer data"
    );
}

#[test]
fn missing_legacy_file_is_noop() {
    let ws = tempfile::tempdir().unwrap();
    // No legacy file at all: nothing happens, no target created.
    migrate_legacy_vector_store(ws.path().to_str().unwrap());
    let target = vector_store_jsonl_path(ws.path().to_str().unwrap());
    assert!(
        !target.exists(),
        "noop must not create {}",
        target.display()
    );
}

// ============================================================
// coverage: main-switch read/write, status,
// documents / document.get / document.save, vector.status direct-path testing.
// Private methods callable directly (this file is a child of the memory module).
// ============================================================

use super::{MemoryHandler, read_main_switch, set_main_switch};

use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::RequestContext;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

/// 最小 RequestContext（status 直测用；`with_manager` 臂供召回质量闸
/// 状态段断言——manager 在场 + gate 未装配 = available:true/enabled:false）。
fn make_ctx(
    ws: Option<&str>,
    #[cfg(feature = "memory")] with_manager: bool,
    #[cfg(not(feature = "memory"))] _with_manager: bool,
) -> RequestContext {
    #[cfg(feature = "memory")]
    let manager = if with_manager {
        Some(Arc::new(nemesis_memory::manager::MemoryManager::new(
            &nemesis_memory::manager::Config::new(std::path::Path::new("unused")),
        )))
    } else {
        None
    };
    #[cfg(not(feature = "memory"))]
    let manager = {
        let _ = with_manager;
        None
    };
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: ws.map(|s| s.to_string()),
        home: ws.map(|s| s.to_string()),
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
        memory_manager: manager,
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
        workspace: ws.map(|s| s.to_string()),
        home: ws.map(|s| s.to_string()),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

#[test]
fn read_main_switch_no_config_returns_false() {
    let dir = tempfile::tempdir().unwrap();
    assert!(!read_main_switch(dir.path().to_str().unwrap()));
}

#[test]
fn read_main_switch_parses_flag_and_garbage_is_false() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("config.json");
    std::fs::write(&cfg, r#"{"memory": {"enabled": true}}"#).unwrap();
    assert!(read_main_switch(dir.path().to_str().unwrap()));

    // Garbage JSON / non-boolean values uniformly fall back to false.
    std::fs::write(&cfg, "not json").unwrap();
    assert!(!read_main_switch(dir.path().to_str().unwrap()));
    std::fs::write(&cfg, r#"{"memory": {"enabled": "yes"}}"#).unwrap();
    assert!(!read_main_switch(dir.path().to_str().unwrap()));
}

#[test]
fn set_main_switch_no_config_errors() {
    let dir = tempfile::tempdir().unwrap();
    let err = set_main_switch(dir.path().to_str().unwrap(), true).unwrap_err();
    assert!(err.contains("config.json not found"), "{err}");
}

#[test]
fn set_main_switch_creates_memory_node_and_roundtrips() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("config.json"), r#"{"other": 1}"#).unwrap();
    set_main_switch(dir.path().to_str().unwrap(), true).unwrap();
    assert!(read_main_switch(dir.path().to_str().unwrap()));
    // The existing top-level field must not be lost.
    let raw = std::fs::read_to_string(dir.path().join("config.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(v["other"], 1);

    // Flipping to false also takes effect.
    set_main_switch(dir.path().to_str().unwrap(), false).unwrap();
    assert!(!read_main_switch(dir.path().to_str().unwrap()));
}

// BUG-20261228-089 探针：memory 段非对象时 set_main_switch 此前静默跳过
// insert、原样写回并返回 Ok——`memory.config_set main_enabled` 假成功。
// null（typed save 对缺段工作区的落盘形态）升格写入；标量 loud 拒且文件不动。

#[test]
fn set_main_switch_null_memory_section_upgrades() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("config.json");
    std::fs::write(&main, r#"{"agents": {"max_turns": 3}, "memory": null}"#).unwrap();
    let home = dir.path().to_str().unwrap();
    for enabled in [true, false] {
        set_main_switch(home, enabled)
            .unwrap_or_else(|e| panic!("null 段被拒（enabled={enabled}）: {e}"));
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&main).unwrap()).unwrap();
        assert_eq!(
            v["memory"]["enabled"],
            serde_json::json!(enabled),
            "null 段必须升格落键"
        );
        assert_eq!(
            v["agents"]["max_turns"],
            serde_json::json!(3),
            "顶层 sibling 保留"
        );
        assert_eq!(read_main_switch(home), enabled, "读侧与写侧一致");
    }
}

#[test]
fn set_main_switch_null_top_level_upgrades() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("config.json");
    std::fs::write(&main, r#"null"#).unwrap();
    let home = dir.path().to_str().unwrap();
    set_main_switch(home, true).unwrap();
    let v: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&main).unwrap()).unwrap();
    assert_eq!(v, serde_json::json!({ "memory": { "enabled": true } }));
    assert!(read_main_switch(home));
}

#[test]
fn set_main_switch_scalar_memory_section_loud_rejects() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("config.json");
    let original = r#"{"agents": {"max_turns": 3}, "memory": false}"#;
    std::fs::write(&main, original).unwrap();
    let home = dir.path().to_str().unwrap();
    for enabled in [true, false] {
        let err = set_main_switch(home, enabled).expect_err("标量段必须 Err 而非静默假成功");
        assert!(
            err.contains("memory 段"),
            "自述拒绝原因（enabled={enabled}）: {err}"
        );
        assert_eq!(
            std::fs::read_to_string(&main).unwrap(),
            original,
            "拒绝不改写"
        );
        assert!(!read_main_switch(home));
    }
}

#[test]
fn set_main_switch_non_object_top_level_loud_rejects() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("config.json");
    let original = r#"[1, 2, 3]"#;
    std::fs::write(&main, original).unwrap();
    let home = dir.path().to_str().unwrap();
    let err = set_main_switch(home, true).expect_err("顶层非对象必须 Err 而非静默假成功");
    assert!(err.contains("顶层"), "自述拒绝原因: {err}");
    assert_eq!(
        std::fs::read_to_string(&main).unwrap(),
        original,
        "拒绝不改写"
    );
}

#[test]
fn status_counts_documents_and_switches() {
    let h = MemoryHandler;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();
    let ctx = make_ctx(Some(ws), false);

    // Empty workspace: all zeros/false, but memory dir missing does not count as error.
    let out = h.status(ws, ws, &ctx).unwrap().unwrap();
    assert_eq!(out["document_memory"]["document_count"], 0);
    assert_eq!(out["document_memory"]["directory_exists"], false);
    assert_eq!(out["vector_memory"]["enabled"], false);
    assert_eq!(out["vector_memory"]["main_enabled"], false);

    // Documents present + enhanced config enabled=true + main switch on.
    std::fs::create_dir_all(dir.path().join("memory/sub")).unwrap();
    std::fs::write(dir.path().join("memory/a.md"), "x").unwrap();
    std::fs::write(dir.path().join("memory/sub/b.txt"), "y").unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config/config.enhanced_memory.json"),
        r#"{"enabled": true}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"memory": {"enabled": true}}"#,
    )
    .unwrap();
    let out = h.status(ws, ws, &ctx).unwrap().unwrap();
    assert_eq!(out["document_memory"]["document_count"], 2);
    assert_eq!(out["document_memory"]["directory_exists"], true);
    assert_eq!(out["vector_memory"]["enabled"], true);
    assert_eq!(out["vector_memory"]["main_enabled"], true);
}

/// 项2 P2：status 的召回质量闸状态段契约。
/// - manager 缺席 = available:false；
/// - manager 在场 + gate 未装配 = available:true / enabled:false（stats:null）。
#[test]
fn status_recall_gate_section_shape() {
    let h = MemoryHandler;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();

    let ctx = make_ctx(Some(ws), false);
    let out = h.status(ws, ws, &ctx).unwrap().unwrap();
    assert_eq!(out["recall_gate"]["available"], false);

    #[cfg(feature = "memory")]
    {
        let ctx = make_ctx(Some(ws), true);
        let out = h.status(ws, ws, &ctx).unwrap().unwrap();
        assert_eq!(out["recall_gate"]["available"], true);
        assert_eq!(out["recall_gate"]["enabled"], false);
        assert!(out["recall_gate"]["stats"].is_null());
    }
}

#[test]
fn documents_empty_and_nested_listing() {
    let h = MemoryHandler;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();

    // No memory directory → empty list.
    let out = h.documents(ws).unwrap().unwrap();
    assert_eq!(out["documents"].as_array().unwrap().len(), 0);

    // Nested directories must recurse into the listing (relative path carries the subdirectory).
    std::fs::create_dir_all(dir.path().join("memory/sub")).unwrap();
    std::fs::write(dir.path().join("memory/top.md"), "top").unwrap();
    std::fs::write(dir.path().join("memory/sub/deep.md"), "deep").unwrap();
    let out = h.documents(ws).unwrap().unwrap();
    let docs = out["documents"].as_array().unwrap();
    assert_eq!(docs.len(), 2);
    let paths: Vec<&str> = docs.iter().map(|d| d["path"].as_str().unwrap()).collect();
    assert!(paths.contains(&"memory/top.md"));
    assert!(paths.contains(&"memory/sub/deep.md"));
}

#[test]
fn document_get_save_roundtrip_and_missing_file() {
    let h = MemoryHandler;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();

    let out = h
        .document_save(ws, "memory/notes.md", "hello")
        .unwrap()
        .unwrap();
    assert_eq!(out["saved"], true);
    assert_eq!(out["path"], "memory/notes.md");

    let got = h.document_get(ws, "memory/notes.md").unwrap().unwrap();
    assert_eq!(got["content"], "hello");

    // Non-existent file → Err (propagated from read_workspace_file).
    assert!(h.document_get(ws, "memory/nope.md").is_err());
}

#[test]
fn vector_status_reflects_embedding_config() {
    let h = MemoryHandler;
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();

    // config missing → load default (enabled=false).
    let out = h.vector_status(ws).unwrap().unwrap();
    assert_eq!(out["enabled"], false);

    // enabled=true must be passed through as-is.
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config/config.enhanced_memory.json"),
        r#"{"enabled": true}"#,
    )
    .unwrap();
    let out = h.vector_status(ws).unwrap().unwrap();
    assert_eq!(out["enabled"], true);
}

#[test]
fn env_check_local_model_paths_mark_ready() {
    // local_model_path / local_tokenizer_path pointing to actually-existing files
    // must set model_ready/tokenizer_ready to true (the local path takes priority
    // over the embedding data directory's model.onnx probe). In the test environment
    // the plugin DLL is always missing → overall is at most degraded, but per-model
    // readiness is completely determined by file existence.
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_str().unwrap();
    std::fs::write(
        dir.path().join("config.json"),
        r#"{"memory": {"enabled": true}}"#,
    )
    .unwrap();

    let model_file = dir.path().join("fake.onnx");
    let tok_file = dir.path().join("fake-tok.json");
    std::fs::write(&model_file, "m").unwrap();
    std::fs::write(&tok_file, "t").unwrap();
    let cfg = serde_json::json!({
        "enabled": true,
        "active": "small",
        "models": {
            "small": {
                "name": "mini",
                "dimension": 384,
                "local_model_path": model_file.to_string_lossy(),
                "local_tokenizer_path": tok_file.to_string_lossy()
            }
        }
    });
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(
        dir.path().join("config/config.enhanced_memory.json"),
        cfg.to_string(),
    )
    .unwrap();

    let h = MemoryHandler;
    let out = h
        .env_check(&std::path::PathBuf::from(ws).join("config"), ws)
        .unwrap()
        .unwrap();
    let small = &out["models"]["small"];
    assert_eq!(
        small["model_ready"], true,
        "local_model_path exists → ready"
    );
    assert_eq!(small["tokenizer_ready"], true);
    assert_eq!(small["name"], "mini");
    assert_eq!(small["dimension"], 384);
    assert_eq!(out["active_tier"], "small");
    assert_eq!(out["main_switch"], true);
    assert_eq!(out["sub_switch"], true);
    // No plugin DLL in the test environment → degraded (the ready arm structurally
    // depends on the plugin artifact existing on disk; see).
    assert_eq!(out["overall"], "degraded");

    // Absent local path and no model.onnx under the data directory → not ready.
    let cfg2 = serde_json::json!({
        "enabled": true,
        "active": "small",
        "models": { "small": { "name": "mini2", "dimension": 384 } }
    });
    std::fs::write(
        dir.path().join("config/config.enhanced_memory.json"),
        cfg2.to_string(),
    )
    .unwrap();
    let out = h
        .env_check(&std::path::PathBuf::from(ws).join("config"), ws)
        .unwrap()
        .unwrap();
    assert_eq!(out["models"]["small"]["model_ready"], false);
    assert_eq!(out["models"]["small"]["tokenizer_ready"], false);
    // active model not ready → still degraded.
    assert_eq!(out["overall"], "degraded");
}

// collect_files 遍历顺序契约锁 ---

#[test]
fn bug279_collect_files_dfs_lexicographic_order() {
    // read_dir 顺序是平台实现细节（NTFS 字典序 vs ext4 哈希序）——文件
    // 浏览器列表直回前端。修复语义：DFS + 层内字典序 = 输出全局确定。
    let ws = tempfile::tempdir().unwrap();
    let memory = ws.path().join("memory");
    // 刻意打乱创建序：先建 z 目录、再建根文件、再建 a 目录。
    std::fs::create_dir_all(memory.join("b_dir")).unwrap();
    std::fs::write(memory.join("b_dir").join("file2.txt"), "b").unwrap();
    std::fs::write(memory.join("aaa.txt"), "root").unwrap();
    std::fs::create_dir_all(memory.join("a_dir")).unwrap();
    std::fs::write(memory.join("a_dir").join("file1.txt"), "a").unwrap();

    let workspace = ws.path().to_str().unwrap();
    let mut out = Vec::new();
    super::collect_files(workspace, "memory", &mut out).unwrap();

    let paths: Vec<String> = out
        .iter()
        .map(|d| d["path"].as_str().unwrap().to_string())
        .collect();
    // DFS + 层内字典序：根层文件/目录混排按名排，目录先序进入再递归。
    // collect_files 输出的 path 带 base_relative 前缀。
    assert_eq!(
        paths,
        // 字节序：'_'(0x5F) < 'a'(0x61)，a_dir 在 aaa.txt 之前。
        vec![
            "memory/a_dir/file1.txt".to_string(),
            "memory/aaa.txt".to_string(),
            "memory/b_dir/file2.txt".to_string(),
        ]
    );
}

// BUG-20261218-006：读失败 ≠ 缺席——目录占位读取错误必须上抛，
// 不得以空串为编辑器底稿（config.set 的 embedding_config_content 臂整文件替换）。
#[test]
fn config_get_read_failure_errors_honestly_not_blank() {
    let h = MemoryHandler;
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join("config");
    std::fs::create_dir_all(config_dir.join("config.enhanced_memory.json")).unwrap();
    let err = h
        .config_get(&config_dir, dir.path().to_str().unwrap())
        .unwrap_err();
    assert!(err.contains("读取失败"), "got: {err}");
}

// BUG-20261218-007：RMW 臂防护——现状损坏时拒绝改写，不以 default 为底覆写。
#[test]
fn config_set_rmw_refuses_when_current_config_unreadable() {
    let h = MemoryHandler;
    let dir = tempfile::tempdir().unwrap();
    let config_dir = dir.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    let em_path = config_dir.join("config.enhanced_memory.json");
    std::fs::write(&em_path, "{corrupt").unwrap();
    let data = serde_json::json!({ "similarity_threshold": 0.5 });
    let ctx = make_ctx(Some(dir.path().to_str().unwrap()), false);
    let err = h
        .config_set(&config_dir, dir.path().to_str().unwrap(), &data, &ctx)
        .unwrap_err();
    assert!(err.contains("解析失败"), "got: {err}");
    // 盘上现状未被 default 覆写。
    assert_eq!(std::fs::read_to_string(&em_path).unwrap(), "{corrupt");
}
