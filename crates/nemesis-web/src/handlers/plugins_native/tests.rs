//! plugins_native WSAPI 单测：会话作用域闸（call 插件绑定 / trust 自信任
//! 拒绝）+ 槽空诚实态 + 信任位内存态 + 注入透传（桥闭包同款形态）。
//!
//! 槽/信任位是进程级单例——触槽用例共用串行闸（plugins_ui_tests 同款纪律）。

use crate::api_handlers::AppState;
use crate::handlers::plugins_native::{
    NativeUiCall, PluginsNativeHandler, reset_slots_for_test, reset_ui_trusted_for_test,
    set_native_call, set_native_status, set_native_trust, set_ui_trusted, ui_trusted,
};
use crate::session::{AuthMethod, SessionManager};
use crate::ws_router::{ModuleHandler, RequestContext};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

/// 槽/信任位串行闸（进程级单例——触槽用例全走此锁）。
static SLOT_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

fn minimal_state() -> Arc<AppState> {
    Arc::new(AppState {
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
        event_hub: Arc::new(crate::events::EventHub::new()),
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
    })
}

fn ctx_with(method: AuthMethod) -> RequestContext {
    RequestContext {
        session_id: "s-test".to_string(),
        chat_id: "web:test".to_string(),
        workspace: None,
        home: None,
        state: minimal_state(),
        auth_method: method,
    }
}

fn plugin_ui_ctx(plugin: &str) -> RequestContext {
    ctx_with(AuthMethod::PluginUi {
        plugin: plugin.to_string(),
    })
}

fn handler() -> PluginsNativeHandler {
    PluginsNativeHandler
}

#[tokio::test]
async fn call_requires_plugin_and_tool_fields() {
    let ctx = ctx_with(AuthMethod::Dashboard);
    let err = handler()
        .handle_cmd("call", Some(serde_json::json!({"plugin": "p"})), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("missing tool"), "缺 tool 必须点名字段: {err}");
    let err = handler()
        .handle_cmd("call", Some(serde_json::json!({"tool": "t"})), &ctx)
        .await
        .unwrap_err();
    assert!(
        err.contains("missing plugin"),
        "缺 plugin 必须点名字段: {err}"
    );
    // 空 plugin 串同拒
    let err = handler()
        .handle_cmd(
            "call",
            Some(serde_json::json!({"plugin": "", "tool": "t"})),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("missing plugin"), "空 plugin 串必须拒: {err}");
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn call_slot_empty_is_honest() {
    let _serial = SLOT_LOCK.lock();
    reset_slots_for_test();
    reset_ui_trusted_for_test();
    let ctx = ctx_with(AuthMethod::Dashboard);
    // 槽空 = 诚实报「未注入」。
    let err = handler()
        .handle_cmd(
            "call",
            Some(serde_json::json!({"plugin": "ghost", "tool": "t"})),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("未注入"), "槽空必须诚实: {err}");

    // 注入一个立即 Err 的闭包，桥侧失败文本必须透传。
    set_native_call(Arc::new(|call: NativeUiCall| {
        Box::pin(async move {
            Err(format!("plugin not loaded: {}", call.plugin)) as Result<serde_json::Value, String>
        })
    }));
    let err = handler()
        .handle_cmd(
            "call",
            Some(serde_json::json!({"plugin": "ghost", "tool": "t"})),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("plugin not loaded: ghost"),
        "桥 Err 必须透传: {err}"
    );
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn call_plugin_ui_scope_bound_to_own_plugin_only() {
    let _serial = SLOT_LOCK.lock();
    reset_ui_trusted_for_test();
    let ctx = plugin_ui_ctx("plugin-a");
    // 跨插件 = permission_denied（在槽检查之前——不给出站面）。
    let err = handler()
        .handle_cmd(
            "call",
            Some(serde_json::json!({"plugin": "plugin-b", "tool": "t"})),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("permission_denied"), "跨插件必须拒: {err}");

    // 绑定插件放行 + caller 投影 = plugin-ui。
    let seen: Arc<parking_lot::Mutex<Option<NativeUiCall>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let seen2 = seen.clone();
    set_native_call(Arc::new(move |call: NativeUiCall| {
        *seen2.lock() = Some(call);
        Box::pin(async { Ok(serde_json::json!({"ok": true})) })
    }));
    let out = handler()
        .handle_cmd(
            "call",
            Some(serde_json::json!({"plugin": "plugin-a", "tool": "scan", "args": {"x": 1}})),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["ok"], true, "工具结果透传: {out}");
    let seen = seen.lock().take().expect("闭包必须被调");
    assert_eq!(seen.plugin, "plugin-a");
    assert_eq!(seen.tool, "scan");
    assert_eq!(seen.args.as_ref().unwrap()["x"], 1);
    assert_eq!(seen.caller, "plugin-ui", "作用域会话 caller 投影");
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn call_dashboard_caller_projection_and_args_passthrough() {
    let _serial = SLOT_LOCK.lock();
    reset_ui_trusted_for_test();
    let ctx = ctx_with(AuthMethod::Dashboard);
    let seen: Arc<parking_lot::Mutex<Option<NativeUiCall>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let seen2 = seen.clone();
    set_native_call(Arc::new(move |call: NativeUiCall| {
        *seen2.lock() = Some(call);
        Box::pin(async { Ok(serde_json::json!({"content": "done"})) })
    }));
    // Dashboard 可调任意插件 + 无 args 形态 = None。
    handler()
        .handle_cmd(
            "call",
            Some(serde_json::json!({"plugin": "any-plugin", "tool": "t2"})),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    let seen = seen.lock().take().expect("闭包必须被调");
    assert_eq!(seen.plugin, "any-plugin");
    assert!(seen.args.is_none(), "无 args 字段 = None 透传");
    assert_eq!(seen.caller, "dashboard", "Dashboard caller 投影");
}

#[tokio::test]
async fn trust_denies_plugin_ui_scope_and_requires_fields() {
    let ctx = plugin_ui_ctx("plugin-a");
    let err = handler()
        .handle_cmd(
            "trust",
            Some(serde_json::json!({"plugin": "plugin-a", "trusted": true})),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("permission_denied") && err.contains("self-trust"),
        "作用域会话自信任必须拒: {err}"
    );

    // Dashboard 侧字段校验。
    let ctx = ctx_with(AuthMethod::Dashboard);
    let err = handler()
        .handle_cmd("trust", Some(serde_json::json!({"plugin": "p"})), &ctx)
        .await
        .unwrap_err();
    assert!(
        err.contains("missing trusted"),
        "缺 trusted 必须点名: {err}"
    );
    let err = handler()
        .handle_cmd("trust", Some(serde_json::json!({"trusted": true})), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("missing plugin"), "缺 plugin 必须点名: {err}");
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn trust_slot_empty_is_honest() {
    let _serial = SLOT_LOCK.lock();
    reset_slots_for_test();
    reset_ui_trusted_for_test();
    // 槽空态（本用例独占锁内已复位）→ 诚实报「未注入」。
    let ctx = ctx_with(AuthMethod::Dashboard);
    let err = handler()
        .handle_cmd(
            "trust",
            Some(serde_json::json!({"plugin": "p", "trusted": true})),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("信任管理未注入"), "槽空必须诚实: {err}");
}

/// status 三态（P0.7 Batch 3 通用化）：槽空 = loaded:false + hint；探针
/// Err = 原因透传为 hint；探针 Ok = 快照透传 + loaded:true。P0.5 时代
/// 插件专属探针的三态语义在通用参数化形态下逐字保留。
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn status_tri_state_slot_empty_err_and_ok() {
    let _serial = SLOT_LOCK.lock();
    reset_slots_for_test();
    reset_ui_trusted_for_test();
    let ctx = ctx_with(AuthMethod::Dashboard);
    // ① 槽空 = 诚实 hint（非 gateway 装配形态）。
    let out = handler()
        .handle_cmd("status", Some(serde_json::json!({"plugin": "p"})), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["loaded"], false, "槽空 = 未装载: {out}");
    assert!(out["hint"].as_str().unwrap().contains("未注入"), "{out}");
    // ② 探针 Err（未装载精确原因）→ hint 透传。
    set_native_status(Arc::new(|plugin: String| {
        Box::pin(async move {
            Err(format!("{plugin} 未装载（DLL 缺席 / 开关停用 / 装载失败）"))
                as Result<serde_json::Value, String>
        })
    }));
    let out = handler()
        .handle_cmd("status", Some(serde_json::json!({"plugin": "ghost"})), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["loaded"], false, "{out}");
    assert!(
        out["hint"].as_str().unwrap().contains("ghost 未装载"),
        "Err 原因必须透传: {out}"
    );
    // ③ 探针 Ok → 快照透传 + loaded:true 补位（不覆盖插件自报字段）。
    set_native_status(Arc::new(|plugin: String| {
        Box::pin(async move {
            Ok(serde_json::json!({
                "name": plugin, "prefix": "g", "abi_version": 3,
                "path": "/opt/plugins/plugin_g.dll", "tools": ["g_status"],
            }))
        })
    }));
    let out = handler()
        .handle_cmd(
            "status",
            Some(serde_json::json!({"plugin": "plugin_g"})),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["loaded"], true, "{out}");
    assert_eq!(out["name"], "plugin_g");
    assert_eq!(out["prefix"], "g");
    assert_eq!(out["abi_version"], 3);
    assert_eq!(out["tools"][0], "g_status");
}

/// status 作用域闸：PluginUi 会话跨插件查询 = permission_denied（与 call
/// 同边界）；绑定插件放行 + 字段缺失点名。
#[tokio::test]
async fn status_scope_gate_and_missing_field() {
    let ctx = plugin_ui_ctx("plugin-a");
    let err = handler()
        .handle_cmd(
            "status",
            Some(serde_json::json!({"plugin": "plugin-b"})),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("permission_denied") && err.contains("own plugin"),
        "跨插件快照查询必须拒: {err}"
    );
    let ctx = ctx_with(AuthMethod::Dashboard);
    let err = handler()
        .handle_cmd("status", Some(serde_json::json!({})), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("missing plugin"), "缺 plugin 必须点名: {err}");
    let err = handler()
        .handle_cmd("status", Some(serde_json::json!({"plugin": ""})), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("missing plugin"), "空 plugin 串必须拒: {err}");
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn trust_forwards_plugin_and_bool_and_returns_payload() {
    let _serial = SLOT_LOCK.lock();
    reset_slots_for_test();
    reset_ui_trusted_for_test();
    let seen: Arc<parking_lot::Mutex<Option<(String, bool)>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let seen2 = seen.clone();
    set_native_trust(Arc::new(move |plugin: String, trusted: bool| {
        *seen2.lock() = Some((plugin.clone(), trusted));
        Box::pin(async move {
            Ok(serde_json::json!({"plugin": plugin, "trusted": trusted, "reason": "approved"}))
        })
    }));
    let ctx = ctx_with(AuthMethod::Dashboard);
    let out = handler()
        .handle_cmd(
            "trust",
            Some(serde_json::json!({"plugin": "plugin-a", "trusted": true})),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["plugin"], "plugin-a");
    assert_eq!(out["trusted"], true);
    let seen = seen.lock().take().expect("闭包必须被调");
    assert_eq!(seen, ("plugin-a".to_string(), true));
}

#[test]
fn trust_bit_is_memory_state_with_set_get() {
    let _serial = SLOT_LOCK.lock();
    reset_ui_trusted_for_test();
    assert!(!ui_trusted("plugin-a"), "初始未信任");
    set_ui_trusted("plugin-a", true);
    assert!(ui_trusted("plugin-a"));
    set_ui_trusted("plugin-a", false);
    assert!(!ui_trusted("plugin-a"), "撤销后回未信任");
    // 多插件互不串扰
    set_ui_trusted("plugin-b", true);
    assert!(!ui_trusted("plugin-a"));
    assert!(ui_trusted("plugin-b"));
    reset_ui_trusted_for_test();
    assert!(!ui_trusted("plugin-b"), "复位清场");
}

#[tokio::test]
async fn unknown_command_is_honest() {
    let ctx = ctx_with(AuthMethod::Dashboard);
    let err = handler().handle_cmd("nope", None, &ctx).await.unwrap_err();
    assert!(
        err.contains("unknown command: plugins.native.nope"),
        "{err}"
    );
}
