//! gouchen WSAPI 测试（表面契约 + 探针三态语义）。
//!
//! 真链路（DLL 在位 → np_status 往返）归 nemesisbot 侧 e2e（DLL 现场构建，
//! 缺席诚实 SKIP）；本文件钉死**无 DLL 也可断言的宿主侧契约**：
//! - 命令表面（单命令 status + module 名）——L1 `system.commands` 汇总真相；
//! - 槽空（未注入）= `loaded:false` + 未编译兜底文案，绝不误报命令错误；
//! - 探针 Ok = payload 透传 + `loaded:true` 盖章（不覆盖插件自报字段）；
//! - 探针 Err = 精确原因透传为 hint（gateway 侧产四态原因的通路）。
//!
//! **静态槽纪律**：STATUS_PROBE 是进程级全局——触碰的测试必须首行
//! `lock().await` 取 [`PROBE_TEST_LOCK`] 并 `reset_status_probe_for_test()`，
//! 防并行测试互相污染装载态。

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::RequestContext;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

/// 触碰进程级静态槽的测试串行闸（cargo test 默认并行——装载态互相污染即
/// 假红；取锁 + reset 两步配对）。
static PROBE_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn make_ctx() -> RequestContext {
    let ws_str = std::env::temp_dir().to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws_str.clone()),
        home: Some(ws_str.clone()),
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
        session_id: "gouchen-test-session".to_string(),
        chat_id: "gouchen-test-chat".to_string(),
        workspace: Some(ws_str),
        home: None,
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

#[test]
fn gouchen_module_name_and_command_surface() {
    let h = GouchenHandler;
    assert_eq!(h.module_name(), "gouchen");
    assert_eq!(h.commands(), &["status"]);
}

#[tokio::test]
async fn probe_absent_reports_uncompiled_hint_not_error() {
    let _g = PROBE_TEST_LOCK.lock().await;
    reset_status_probe_for_test();
    let h = GouchenHandler;
    let ctx = make_ctx();
    let v = h.handle_cmd("status", None, &ctx).await.unwrap().unwrap();
    assert_eq!(v["loaded"], false);
    assert!(
        v["hint"].as_str().unwrap().contains("未编译"),
        "槽空兜底文案必须指向未编译: got: {v}"
    );
}

#[tokio::test]
async fn probe_ok_passthrough_with_loaded_true() {
    let _g = PROBE_TEST_LOCK.lock().await;
    reset_status_probe_for_test();
    let h = GouchenHandler;
    let ctx = make_ctx();
    set_status_probe(Arc::new(|| {
        Box::pin(async {
            Ok(serde_json::json!({
                "name": "plugin_gouchen",
                "prefix": "gouchen",
                "abi_version": 1,
                "tools": ["gouchen_status"],
            }))
        })
    }));
    let v = h.handle_cmd("status", None, &ctx).await.unwrap().unwrap();
    assert_eq!(v["loaded"], true);
    assert_eq!(v["name"], "plugin_gouchen");
    assert_eq!(v["prefix"], "gouchen");
    assert_eq!(v["abi_version"], 1);
    assert_eq!(v["tools"], serde_json::json!(["gouchen_status"]));
    // 插件自报字段不被 loaded 盖章覆盖（loaded 是 handler 投影键）。
    assert!(v.get("hint").is_none(), "装载态无 hint 字段: got: {v}");
    reset_status_probe_for_test();
}

#[tokio::test]
async fn probe_err_reason_becomes_hint() {
    let _g = PROBE_TEST_LOCK.lock().await;
    reset_status_probe_for_test();
    let h = GouchenHandler;
    let ctx = make_ctx();
    set_status_probe(Arc::new(|| {
        Box::pin(async {
            Err("plugin_gouchen 未装载：DLL 缺席（测试探针）".to_string())
        })
    }));
    let v = h.handle_cmd("status", None, &ctx).await.unwrap().unwrap();
    assert_eq!(v["loaded"], false);
    assert_eq!(
        v["hint"].as_str().unwrap(),
        "plugin_gouchen 未装载：DLL 缺席（测试探针）"
    );
    reset_status_probe_for_test();
}

#[tokio::test]
async fn unknown_command_is_plain_error_not_probe_call() {
    // 未知命令 = 普通命令错误（status 是唯一命令，无句柄闸豁免面——探测
    // 信号差在本模块不成立：装载态本身就是 status 的职责）。
    let _g = PROBE_TEST_LOCK.lock().await;
    reset_status_probe_for_test();
    let h = GouchenHandler;
    let ctx = make_ctx();
    let err = h.handle_cmd("nonexistent", None, &ctx).await.unwrap_err();
    assert_eq!(err, "unknown command: gouchen.nonexistent");
}
