//! Tests for `HooksHandler`. Private-method tests run under every
//! feature combo (module declared from `hooks.rs`, same pattern as
//! `models/tests.rs`); one dispatch-level test proves the `ctx.home` wiring.

use super::*;

fn home_str(dir: &tempfile::TempDir) -> String {
    dir.path().to_string_lossy().to_string()
}

fn hooks_path(workspace: &std::path::Path) -> std::path::PathBuf {
    nemesis_path::resolve_hooks_config_path_in_workspace(workspace)
}

/// Working hooks config: 2 PreToolUse scripts in one group + 1 Stop script.
const GOOD: &str = r#"{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash|Write",
        "hooks": [
          { "type": "command", "command": "python check.py", "timeout": 30 },
          { "type": "command", "command": "echo hi" }
        ]
      }
    ],
    "Stop": [
      { "hooks": [ { "type": "command", "command": "echo done" } ] }
    ]
  }
}"#;

#[tokio::test]
async fn get_missing_file_returns_template_not_error() {
    let dir = tempfile::tempdir().unwrap();
    let h = HooksHandler;
    let r = h.get(&home_str(&dir)).unwrap().unwrap();
    assert_eq!(r["exists"], false, "fresh home is normal, not an error");
    // Template must itself be valid hooks.json format the user can save as-is.
    let content = r["content"].as_str().unwrap();
    assert!(cc_hooks::parse_cc_hooks(content).is_ok());
    assert_eq!(r["valid"], true);
    assert_eq!(r["error"], serde_json::Value::Null);
    assert_eq!(r["summary"]["total"], 0);
    for ev in [
        "PreToolUse",
        "PostToolUse",
        "SessionStart",
        "UserPromptSubmit",
        "Stop",
    ] {
        assert_eq!(r["summary"][ev], 0, "template names all five events: {ev}");
    }
}

/// BUG-20261231-008：读失败（hooks.json 以目录占位 = 确定性非 NotFound
/// 错误，Windows AccessDenied / Unix IsADirectory）必须诚实 Err 不得折叠
/// 成 exists:false 空模板——空模板形态会诱导保存全量覆盖真配置。
#[tokio::test]
async fn get_read_failure_is_honest_error_not_fake_absent() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(hooks_path(&ws)).unwrap();
    let h = HooksHandler;
    let err = h.get(&ws.to_string_lossy()).unwrap_err();
    assert!(err.contains("hooks.json"), "honest read error: {err}");
}

#[tokio::test]
async fn get_existing_file_returns_content_and_summary() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(hooks_path(dir.path()), GOOD).unwrap();
    let h = HooksHandler;
    let r = h.get(&home_str(&dir)).unwrap().unwrap();
    assert_eq!(r["exists"], true);
    assert_eq!(r["valid"], true);
    assert_eq!(r["error"], serde_json::Value::Null);
    // Text round-trips verbatim (byte-for-byte what is on disk).
    assert_eq!(r["content"].as_str().unwrap(), GOOD);
    assert_eq!(r["summary"]["PreToolUse"], 2);
    assert_eq!(r["summary"]["PostToolUse"], 0);
    assert_eq!(r["summary"]["Stop"], 1);
    assert_eq!(r["summary"]["total"], 3);
}

#[tokio::test]
async fn get_invalid_file_returns_raw_content_plus_error() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    // Valid JSON, wrong shape — parse_cc_hooks must reject, get must still
    // hand the original text back so the user can fix it in the editor.
    let broken = r#"{ "hooks": { "PreToolUse": "not-an-array" } }"#;
    std::fs::write(hooks_path(dir.path()), broken).unwrap();
    let h = HooksHandler;
    let r = h.get(&home_str(&dir)).unwrap().unwrap();
    assert_eq!(r["exists"], true);
    assert_eq!(r["valid"], false);
    assert!(
        r["error"]
            .as_str()
            .unwrap()
            .contains("unsupported hooks.json format")
    );
    assert_eq!(r["content"].as_str().unwrap(), broken);
    assert_eq!(
        r["summary"],
        serde_json::Value::Null,
        "no counts for a broken file"
    );
}

/// BUG-20261119-179：hooks.json 是用户可手工编辑的 JSON 配置，记事本
/// 「带 BOM 的 UTF-8」保存形态此前裸读 → serde_json 报无从定位的
/// 「expected value at line 1 column 1」。走 read_config_string 剥 BOM
/// 后 parse 成立、valid=true，编辑器拿到的 content 无 BOM（读写回环
/// 单向清洗）。
#[tokio::test]
async fn get_bom_file_strips_bom_and_parses_valid() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("config")).unwrap();
    std::fs::write(hooks_path(dir.path()), format!("\u{feff}{GOOD}")).unwrap();
    let h = HooksHandler;
    let r = h.get(&home_str(&dir)).unwrap().unwrap();
    assert_eq!(r["exists"], true);
    assert_eq!(r["valid"], true, "BOM must be stripped before parse");
    assert_eq!(r["error"], serde_json::Value::Null);
    assert_eq!(r["summary"]["total"], 3);
    // Editor content is BOM-free so save-back cleans the file.
    assert_eq!(r["content"].as_str().unwrap(), GOOD);
}

#[tokio::test]
async fn set_writes_verbatim_and_reports_summary() {
    let dir = tempfile::tempdir().unwrap();
    let h = HooksHandler;
    let r = h.set(&home_str(&dir), GOOD).unwrap().unwrap();
    assert_eq!(r["written"], true);
    assert_eq!(r["summary"]["PreToolUse"], 2);
    assert_eq!(r["summary"]["total"], 3);
    // Verbatim write: byte-for-byte, key order preserved (no pretty re-shuffle).
    assert_eq!(
        std::fs::read_to_string(hooks_path(dir.path())).unwrap(),
        GOOD
    );
    // get now sees it.
    let g = h.get(&home_str(&dir)).unwrap().unwrap();
    assert_eq!(g["exists"], true);
    assert_eq!(g["valid"], true);
}

#[tokio::test]
async fn set_rejects_bad_json_without_touching_disk() {
    let dir = tempfile::tempdir().unwrap();
    let h = HooksHandler;
    // Syntax error.
    let err = h.set(&home_str(&dir), "{ not json").unwrap_err();
    assert!(err.contains("invalid JSON"), "got: {err}");
    // Semantic error: valid JSON, non-dialect shape.
    let err = h
        .set(&home_str(&dir), r#"{ "hooks": { "Stop": 5 } }"#)
        .unwrap_err();
    assert!(err.contains("unsupported hooks.json format"), "got: {err}");
    // Neither attempt created the file.
    assert!(
        !hooks_path(dir.path()).exists(),
        "validation must precede any write"
    );
}

#[tokio::test]
async fn set_accepts_bare_top_level_form() {
    // parse_cc_hooks also accepts the bare form (hand-written files often
    // omit the outer "hooks" key) — set must not reject it.
    let dir = tempfile::tempdir().unwrap();
    let h = HooksHandler;
    let bare =
        r#"{ "PreToolUse": [ { "hooks": [ { "type": "command", "command": "echo x" } ] } ] }"#;
    let r = h.set(&home_str(&dir), bare).unwrap().unwrap();
    assert_eq!(r["summary"]["total"], 1);
}

// Dispatch wiring (ctx.home path)

/// Same AppState scaffold as coding/models tests (agent_loop None etc.).
fn make_ctx(dir: &tempfile::TempDir) -> RequestContext {
    make_ctx_at(dir.path(), dir.path())
}

/// Explicit workspace/home split — the legacy-migration path only exists when
/// the two differ (gateway runs with home = `<dir>/.nemesisbot`, workspace =
/// `<home>/workspace`; tests defaulting to home == workspace make the
/// migration a structural no-op).
fn make_ctx_at(workspace: &std::path::Path, home: &std::path::Path) -> RequestContext {
    use crate::api_handlers::AppState;
    use crate::events::EventHub;
    use crate::session::SessionManager;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Instant;

    let ws = workspace.to_string_lossy().to_string();
    let hm = home.to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.clone()),
        home: Some(hm.clone()),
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
        workspace: Some(ws),
        home: Some(hm),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

#[tokio::test]
async fn dispatch_get_and_set_via_ctx_home() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let h = HooksHandler;

    // get through dispatch: template for a fresh home.
    let r = h.handle_cmd("get", None, &ctx).await.unwrap().unwrap();
    assert_eq!(r["exists"], false);

    // set through dispatch: data.content payload shape.
    let r = h
        .handle_cmd("set", Some(serde_json::json!({ "content": GOOD })), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(r["written"], true);
    assert!(hooks_path(dir.path()).exists());

    // Unknown command errors.
    assert!(h.handle_cmd("bogus", None, &ctx).await.is_err());
}

// Session scoping (2026-11-16) + full 12-event surface through the handler.

/// All 12 agent-side events, one script each; the PreToolUse entry is scoped
/// to two sessions — the full dialect the UI can produce must round-trip
/// through hooks.set/get without the handler narrowing it.
const ALL_TWELVE: &str = r#"{
  "hooks": {
    "PreToolUse": [
      { "matcher": "Bash", "scope": { "sessions": ["sid-a", "sid-b"] },
        "hooks": [ { "type": "command", "command": "echo pre", "timeout": 10 } ] }
    ],
    "PostToolUse": [ { "hooks": [ { "type": "command", "command": "echo post" } ] } ],
    "PostToolUseFailure": [ { "hooks": [ { "type": "command", "command": "echo fail" } ] } ],
    "SessionStart": [ { "hooks": [ { "type": "command", "command": "echo start" } ] } ],
    "UserPromptSubmit": [ { "hooks": [ { "type": "command", "command": "echo prompt" } ] } ],
    "Stop": [ { "hooks": [ { "type": "command", "command": "echo stop" } ] } ],
    "SessionEnd": [ { "hooks": [ { "type": "command", "command": "echo end" } ] } ],
    "PreCompact": [ { "hooks": [ { "type": "command", "command": "echo precompact" } ] } ],
    "PostCompact": [ { "hooks": [ { "type": "command", "command": "echo postcompact" } ] } ],
    "SubagentStart": [ { "hooks": [ { "type": "command", "command": "echo substart" } ] } ],
    "SubagentStop": [ { "hooks": [ { "type": "command", "command": "echo substop" } ] } ],
    "Notification": [ { "hooks": [ { "type": "command", "command": "echo note" } ] } ]
  }
}"#;

#[tokio::test]
async fn set_roundtrips_scope_and_all_twelve_events() {
    let dir = tempfile::tempdir().unwrap();
    let h = HooksHandler;

    let r = h.set(&home_str(&dir), ALL_TWELVE).unwrap().unwrap();
    assert_eq!(r["written"], true);
    assert_eq!(r["summary"]["total"], 12);
    for ev in [
        "PreToolUse",
        "PostToolUse",
        "PostToolUseFailure",
        "SessionStart",
        "UserPromptSubmit",
        "Stop",
        "SessionEnd",
        "PreCompact",
        "PostCompact",
        "SubagentStart",
        "SubagentStop",
        "Notification",
    ] {
        assert_eq!(r["summary"][ev], 1, "event {ev} counted");
    }

    // get: verbatim content (scope key untouched), valid, same counts.
    let g = h.get(&home_str(&dir)).unwrap().unwrap();
    assert_eq!(g["valid"], true);
    assert_eq!(g["content"].as_str().unwrap(), ALL_TWELVE);
    assert_eq!(g["summary"]["total"], 12);
    let doc: serde_json::Value = serde_json::from_str(g["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        doc["hooks"]["PreToolUse"][0]["scope"],
        serde_json::json!({ "sessions": ["sid-a", "sid-b"] }),
        "scope.sessions survives the handler round-trip"
    );
}

// Prompt-type entries (unified storage, 2026-11-19): same file, type=prompt.

#[tokio::test]
async fn set_roundtrips_prompt_type_and_rejects_prompt_off_stop() {
    let dir = tempfile::tempdir().unwrap();
    let h = HooksHandler;

    // prompt 型（Stop）+ command 型同文件并存，原样落盘回读。
    let mixed = r#"{
      "hooks": {
        "Stop": [
          { "hooks": [
            { "type": "command", "command": "echo shell" },
            { "type": "prompt", "prompt": "继续检查代码是否正确，确认是否有问题" }
          ] }
        ]
      }
    }"#;
    let r = h.set(&home_str(&dir), mixed).unwrap().unwrap();
    assert_eq!(r["written"], true);
    assert_eq!(
        r["summary"]["total"], 2,
        "prompt 条目与 command 条目同账计数"
    );

    let g = h.get(&home_str(&dir)).unwrap().unwrap();
    assert_eq!(g["valid"], true);
    assert_eq!(g["content"].as_str().unwrap(), mixed, "prompt 条目原样回读");
    let doc: serde_json::Value = serde_json::from_str(g["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        doc["hooks"]["Stop"][0]["hooks"][1],
        serde_json::json!({ "type": "prompt", "prompt": "继续检查代码是否正确，确认是否有问题" }),
        "prompt entry survives verbatim"
    );

    // prompt 型落非 Stop 事件 = 语义校验拒绝，文件未动（fail-closed 不落盘）。
    let bad = r#"{ "hooks": { "PreToolUse": [ { "hooks": [ { "type": "prompt", "prompt": "x" } ] } ] } }"#;
    let err = h.set(&home_str(&dir), bad).unwrap_err();
    assert!(err.contains("only valid on Stop"), "got: {err}");
    assert_eq!(
        std::fs::read_to_string(hooks_path(dir.path())).unwrap(),
        mixed,
        "rejected write must not touch the file"
    );
}

// Legacy migration (<home>/config/hooks.json -> <workspace>/config/hooks.json).

#[tokio::test]
async fn legacy_home_config_migrated_copy_once_idempotent() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path().join("home");
    let workspace = root.path().join("ws");
    let legacy_dir = home.join("config");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::write(legacy_dir.join("hooks.json"), GOOD).unwrap();

    let ctx = make_ctx_at(&workspace, &home);
    let h = HooksHandler;

    // First get: migration copies legacy into the workspace; get serves it.
    let r = h.handle_cmd("get", None, &ctx).await.unwrap().unwrap();
    assert_eq!(
        r["exists"], true,
        "migrated config is served, not the template"
    );
    assert_eq!(r["content"].as_str().unwrap(), GOOD);
    let migrated = hooks_path(&workspace);
    assert!(migrated.exists(), "copy-once landed in workspace config");
    assert_eq!(std::fs::read_to_string(&migrated).unwrap(), GOOD);
    // Copy, not move: legacy stays (source of truth switch is a deploy concern).
    assert!(legacy_dir.join("hooks.json").exists());

    // User edits the workspace copy; a later call must NOT re-copy over it
    // (target-wins guard), and the legacy file must stay untouched.
    let overwritten = GOOD.replace("python check.py", "python rewritten.py");
    std::fs::write(&migrated, &overwritten).unwrap();
    let r2 = h.handle_cmd("get", None, &ctx).await.unwrap().unwrap();
    assert_eq!(
        r2["content"].as_str().unwrap(),
        overwritten,
        "copy-once: target wins"
    );
    assert_eq!(
        std::fs::read_to_string(legacy_dir.join("hooks.json")).unwrap(),
        GOOD,
        "legacy file never rewritten"
    );
}
