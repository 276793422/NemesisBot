//! 安全档位 WSAPI 面（2026-12-02 off 档批）：level.get 投影同源契约 +
//! level.set raw 单键补丁（不走 typed 整档——未建模键零丢失）+ typed
//! save 不顶掉 off 语义回归锁 + apply 语义（agent 服务缺席诚实降级）。
//! 夹具镜像 config/tests.rs（AppState 无 Default，字段逐个显式）。

use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::handlers::security::SecurityHandler;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_ctx(dir: &tempfile::TempDir) -> RequestContext {
    // 缺席才写出厂形态（Config::default() 序列化含 `security: null`）；
    // 已有 config.json（预写杂形/自定义段）不覆盖——raw patch 单键语义
    // 的测试正依赖预写内容存活。
    let cfg_path = dir.path().join("config.json");
    if !cfg_path.exists() {
        let config = nemesis_config::Config::default();
        std::fs::write(&cfg_path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
    }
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
        model_name: Arc::new(parking_lot::Mutex::new(String::new())),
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
        chat_secret_store: Arc::new(nemesis_workflow::chat_secrets::ChatSecretStore::in_memory()),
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
        session_id: "s-seclvl".to_string(),
        chat_id: "chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

/// 读 raw config.json（测试断言面——与 resolver 消费形态同源）。
fn read_raw(home: &std::path::Path) -> serde_json::Value {
    let s = std::fs::read_to_string(home.join("config.json")).unwrap();
    serde_json::from_str(&s).unwrap()
}

// ---- level.get ----

#[tokio::test]
async fn level_get_default_basic() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let out = SecurityHandler::new()
        .handle_cmd("level.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["level"], "basic", "缺席（出厂形态）= basic");
    assert_eq!(
        out["effective_enabled"], true,
        "非 off 档显式键缺席 → enabled 缺省 true"
    );
    assert_eq!(
        out["restrict_to_workspace"], true,
        "非 off 档显式键缺席 → 围栏缺省 true（零漂移）"
    );
    assert!(out["invalid_note"].is_null());
    assert_eq!(out["apply_semantics"], "agent-restart");
}

#[tokio::test]
async fn level_get_off_reports_disabled_and_open_boundary() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let mut raw = read_raw(dir.path());
    raw["security"] = serde_json::json!({ "level": "off" });
    // BUG-20261207-021 三态化后出厂序列化（Config::default → None）天然
    // skip 该键；这里的摘键步骤保留为防御性 no-op——测试钉「键缺席」形态，
    // 与夹具序列化形态解耦。
    if let Some(d) = raw
        .get_mut("agents")
        .and_then(|a| a.get_mut("defaults"))
        .and_then(|d| d.as_object_mut())
    {
        d.remove("restrict_to_workspace");
    }
    std::fs::write(
        dir.path().join("config.json"),
        serde_json::to_string_pretty(&raw).unwrap(),
    )
    .unwrap();
    let out = SecurityHandler::new()
        .handle_cmd("level.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["level"], "off");
    assert_eq!(
        out["effective_enabled"], false,
        "off → 主闸恒关（enabled 键不参与裁决）"
    );
    assert_eq!(
        out["restrict_to_workspace"], false,
        "off 缺席 → 围栏缺省放开（档位联动）"
    );
}

#[tokio::test]
async fn level_get_invalid_level_note() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let mut raw = read_raw(dir.path());
    raw["security"] = serde_json::json!({ "level": "paranoid" });
    std::fs::write(
        dir.path().join("config.json"),
        serde_json::to_string_pretty(&raw).unwrap(),
    )
    .unwrap();
    let out = SecurityHandler::new()
        .handle_cmd("level.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["level"], "basic", "非法值回落 basic");
    assert_eq!(
        out["invalid_note"], "paranoid",
        "非法值注记透出（装配面 WARN 的展示投影）"
    );
}

// ---- level.set ----

#[tokio::test]
async fn level_set_invalid_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let err = SecurityHandler::new()
        .handle_cmd(
            "level.set",
            Some(serde_json::json!({ "level": "paranoid", "apply": false })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("invalid security level"),
        "非法档位 loud 拒绝: {err}"
    );
}

/// raw 单键补丁语义：只动 security.level——显式 enabled 与未建模键
/// （custom_thing）原样保留。这是「不走 typed 整档落盘」的锁：typed
/// RMW 会丢 custom_thing 并把 enabled 物化。
#[tokio::test]
async fn level_set_writes_raw_single_key_only() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("config.json"),
        serde_json::json!({
            "custom_thing": { "a": 1 },
            "security": { "enabled": false },
            "default_model": "test/testai-1.1",
            "model_list": [
                { "model": "test/testai-1.1", "api_key": "k", "api_base": "http://127.0.0.1:9" }
            ]
        })
        .to_string(),
    )
    .unwrap();
    let ctx = make_ctx(&dir);
    let out = SecurityHandler::new()
        .handle_cmd(
            "level.set",
            Some(serde_json::json!({ "level": "off", "apply": false })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["saved"], true);
    assert_eq!(out["applied"], false, "apply=false → 只落盘不重启");

    let raw = read_raw(dir.path());
    assert_eq!(raw["security"]["level"], "off");
    assert_eq!(
        raw["security"]["enabled"], false,
        "显式 enabled 原样保留（off 豁免该键=不参与裁决；切回非 off 档恢复语义）"
    );
    assert_eq!(
        raw["custom_thing"]["a"], 1,
        "未建模键零丢失（raw patch 单键——typed RMW 会丢它）"
    );
}

/// **typed save 不顶掉 off 语义（本批核心回归锁）**：level=off 落盘后再
/// 走 config.save（typed 整档编辑臂）——typed 物化 enabled:true 是预期
/// 形态，但 off 档豁免 enabled 键 → resolver 仍恒 false。页面/CLI 后续
/// 任何 typed 保存都不得让安全管线复活。
#[tokio::test]
async fn typed_save_does_not_clobber_off() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    // 先切 off（apply=false 只落盘）
    SecurityHandler::new()
        .handle_cmd(
            "level.set",
            Some(serde_json::json!({ "level": "off", "apply": false })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();

    // typed 整档保存（编辑器同款：typed 读 → 整档回存）
    let typed = crate::handlers::config::load_config(ctx.home.as_deref().expect("home")).unwrap();
    let incoming = serde_json::to_value(&typed).unwrap();
    crate::handlers::config::ConfigHandler::new()
        .handle_cmd("save", Some(incoming), &ctx)
        .await
        .unwrap()
        .unwrap();

    let raw = read_raw(dir.path());
    assert_eq!(
        raw["security"]["level"], "off",
        "typed 保存保留 level 键（typed 字段化）"
    );
    assert_eq!(
        raw["security"]["enabled"], true,
        "typed 物化 enabled:true 是预期形态（bool 无 skip 条件）"
    );
    assert!(
        !nemesis_config::resolve_security_enabled_raw(Some(&raw)),
        "off 豁免 enabled 键 → 管线不复活（本批核心不变量）"
    );
}

/// apply=true 且 agent 服务未接（headless/降级装配）：配置已落盘为准，
/// 重启半边诚实缺席——不谎报 applied:true。
#[tokio::test]
async fn level_set_apply_without_agent_service_honest() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let out = SecurityHandler::new()
        .handle_cmd(
            "level.set",
            Some(serde_json::json!({ "level": "off" })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["saved"], true);
    assert_eq!(out["applied"], false);
    assert!(
        out["note"]
            .as_str()
            .unwrap_or_default()
            .contains("agent service not connected"),
        "缺席原因透出: {}",
        out["note"]
    );
    assert_eq!(read_raw(dir.path())["security"]["level"], "off");
}
