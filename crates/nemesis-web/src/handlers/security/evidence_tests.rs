//! 供应商合规档案 + 义务边界声明证据包 WSAPI 面（国标批 4 2026-12-06）：
//! `security.evidence` 只读投影断言（vendor_registry 全表含未备案/空白
//! 形态 / obligations 义务边界声明段逐机制在场 / 出厂空态诚实 /
//! commands() 清单 drift 锁）。夹具镜像 residency_tests（home ==
//! workspace 同一 tempdir，只读面无需运行态）。

use crate::events::EventHub;
use crate::handlers::security::SecurityHandler;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_ctx(dir: &tempfile::TempDir, config_body: serde_json::Value) -> RequestContext {
    // 预写 config.json（read_raw_config 读 home/config.json）。
    let cfg_path = dir.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string_pretty(&config_body).unwrap(),
    )
    .unwrap();
    let ws = dir.path().to_string_lossy().to_string();
    let state = std::sync::Arc::new(crate::api_handlers::AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: std::sync::Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.clone()),
        home: Some(ws.clone()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: std::sync::Arc::new(parking_lot::Mutex::new(String::new())),
        model_base: std::sync::Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: std::sync::Arc::new(AtomicBool::new(false)),
        event_hub: std::sync::Arc::new(EventHub::new()),
        running: std::sync::Arc::new(AtomicBool::new(true)),
        session_manager: std::sync::Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: None,
        memory_manager: None,
        forge: None,
        agent_loop: std::sync::Arc::new(parking_lot::RwLock::new(None)),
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
        webhook_rate_limiter: std::sync::Arc::new(
            crate::handlers::workflow::WebhookRateLimiter::new(),
        ),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: std::sync::Arc::new(()),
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
        session_id: "s-evidence".to_string(),
        chat_id: "chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

#[tokio::test]
async fn evidence_full_projection() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(
        &dir,
        serde_json::json!({
            "model_list": [
                {
                    "model": "m-full",
                    "vendor_filing": "京网信备 2026-001 号",
                    "vendor_agreement": "已签供应商协议 v2",
                    "vendor_data_source": "供应商自有语料+公开数据集"
                },
                // 部分备案：只有 filing；agreement 为空白串 = 未备案语义。
                {"model": "m-partial", "vendor_filing": "  沪备-77  ", "vendor_agreement": "   "},
                // 完全未备案：三键缺席 = 全 null（覆盖度如实报告）。
                {"model": "m-bare"}
            ]
        }),
    );
    let handler = SecurityHandler::new();
    let resp = handler
        .handle_cmd("evidence", None, &ctx)
        .await
        .unwrap()
        .unwrap();

    // ① vendor 档案全表：条目数随 model_list 全量（未备案条目照常列出）。
    let rows = resp["vendor_registry"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "全表投影含未备案条目（覆盖度可见）");
    let full = rows.iter().find(|r| r["model"] == "m-full").unwrap();
    assert_eq!(full["vendor_filing"], "京网信备 2026-001 号");
    assert_eq!(full["vendor_agreement"], "已签供应商协议 v2");
    assert_eq!(full["vendor_data_source"], "供应商自有语料+公开数据集");
    let partial = rows.iter().find(|r| r["model"] == "m-partial").unwrap();
    assert_eq!(partial["vendor_filing"], "沪备-77", "trim 后落投影");
    assert!(
        partial["vendor_agreement"].is_null(),
        "空白串 = 未备案 null"
    );
    let bare = rows.iter().find(|r| r["model"] == "m-bare").unwrap();
    assert!(bare["vendor_filing"].is_null(), "键缺席 = null");
    assert!(bare["vendor_agreement"].is_null());
    assert!(bare["vendor_data_source"].is_null());

    // ② obligations 义务边界声明段：逐机制在场 + 状态值域枚举封闭。
    let obligations = resp["obligations"].as_array().unwrap();
    assert!(
        obligations.len() >= 5,
        "义务边界声明段覆盖批 3/4 机制族（>=5 项）"
    );
    for ob in obligations {
        assert!(
            ob["item"].as_str().is_some()
                && ob["clause"].as_str().is_some()
                && ob["status"].as_str().is_some()
                && ob["detail"].as_str().is_some_and(|d| !d.is_empty()),
            "obligations 行字段齐全: {ob}"
        );
        assert!(
            matches!(
                ob["status"].as_str().unwrap(),
                "mechanism_present" | "recording_channel" | "config_gate" | "template_present"
            ),
            "status 值域封闭（不美化不判定合规与否）: {ob}"
        );
    }

    // ③ note：拍板③口径载体在场。
    assert!(
        resp["note"]
            .as_str()
            .is_some_and(|n| n.contains("义务边界"))
    );
}

#[tokio::test]
async fn evidence_factory_defaults_honest() {
    let dir = tempfile::tempdir().unwrap();
    // 出厂空 config.json：无 model_list = 空 vendor 表；声明段照常在场
    // （义务边界声明不依赖备案数据）。
    let ctx = make_ctx(&dir, serde_json::json!({}));
    let handler = SecurityHandler::new();
    let resp = handler
        .handle_cmd("evidence", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resp["vendor_registry"].as_array().unwrap().len(),
        0,
        "无 model_list = 空 vendor 表"
    );
    assert!(
        !resp["obligations"].as_array().unwrap().is_empty(),
        "义务边界声明段不依赖备案数据（恒在场）"
    );
}

#[test]
fn commands_list_includes_evidence_drift_lock() {
    let handler = SecurityHandler::new();
    assert!(
        handler.commands().contains(&"evidence"),
        "security.evidence 进清单（L1 表面契约）"
    );
}
