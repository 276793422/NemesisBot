//! #27 数据跨境证据包 WSAPI 面（W6 2026-12-05）：residency.evidence 只读
//! 投影三段断言（策略快照同源 / model_list region 申报全表含未申报形态 /
//! 审计链违规台账 operation 过滤）+ 出厂空态诚实 + commands() 清单 drift
//! 锁。夹具镜像 behavior_tests（home == workspace 同一 tempdir；链文件经
//! nemesis-path 唯一拼接点落位，明文 JSONL——read_all_audit_events 对
//! 明文行直通解析，加密链读面由 #59 侧测试覆盖）。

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
        session_id: "s-residency".to_string(),
        chat_id: "chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

/// 完整字段链行（AuditEvent 全必填字段齐——缺字段行 parse 失败被读侧
/// 静默跳过，夹具必须自足）。
fn chain_line(ts: &str, op: &str, decision: &str, target: &str, reason: &str) -> String {
    format!(
        r#"{{"id":"e-{ts}","timestamp":"{ts}","operation":"{op}","tool_name":"chat_inbound","user":"user","source":"chat_inbound","target":"{target}","decision":"{decision}","reason":"{reason}","hash":"h-{ts}","prev_hash":"p","hash_version":1}}"#
    )
}

fn seed_chain(dir: &tempfile::TempDir, lines: &[String]) {
    let chain = nemesis_path::resolve_audit_chain_path_in_workspace(dir.path());
    std::fs::create_dir_all(chain.parent().unwrap()).unwrap();
    std::fs::write(&chain, lines.join("\n") + "\n").unwrap();
}

#[tokio::test]
async fn residency_evidence_full_projection() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(
        &dir,
        serde_json::json!({
            "security": {
                "data_residency": {
                    "enabled": true,
                    "allowed_regions": ["cn-mainland"],
                    "action": "block"
                }
            },
            "model_list": [
                {"model": "m-a", "region": "CN-Mainland"},
                {"model": "m-b"},
                {"model": "m-c", "region": "   "}
            ]
        }),
    );
    seed_chain(
        &dir,
        &[
            chain_line(
                "2026-12-05T10:00:00+08:00",
                "data_residency",
                "blocked",
                "m-b",
                "data residency: level=High; model=m-b; region=（未申报）",
            ),
            chain_line(
                "2026-12-05T11:00:00+08:00",
                "data_residency",
                "warned",
                "m-c",
                "data residency: level=Medium; model=m-c",
            ),
            // 干扰项：他种operation 必须被台账过滤掉。
            chain_line("2026-12-05T09:00:00+08:00", "exec", "allow", "cmd", "n"),
        ],
    );
    let handler = SecurityHandler::new();
    let resp = handler
        .handle_cmd("residency.evidence", None, &ctx)
        .await
        .unwrap()
        .unwrap();

    // ① 策略快照（同源投影）。
    assert_eq!(resp["policy"]["enabled"], true);
    assert_eq!(resp["policy"]["allowed_regions"][0], "cn-mainland");
    assert_eq!(resp["policy"]["action"], "block");

    // ② 申报全表：已申报保留原样（大小写不篡改）；缺席/空白申报 = null。
    let decls = resp["declarations"].as_array().unwrap();
    assert_eq!(decls.len(), 3, "全表投影含未申报条目（申报覆盖度可见）");
    let a = decls.iter().find(|d| d["model"] == "m-a").unwrap();
    assert_eq!(a["region"], "CN-Mainland", "已申报原样保留");
    let b = decls.iter().find(|d| d["model"] == "m-b").unwrap();
    assert!(b["region"].is_null(), "缺席申报 = null");
    let c = decls.iter().find(|d| d["model"] == "m-c").unwrap();
    assert!(c["region"].is_null(), "空白申报（trim 后空）= null");

    // ③ 违规台账：只收 data_residency，干扰项过滤；投影字段齐全。
    let viol = resp["violations"].as_array().unwrap();
    assert_eq!(viol.len(), 2, "exec 干扰项被过滤");
    assert!(
        viol.iter().all(|v| v["model"].as_str().is_some()
            && v["decision"].as_str().is_some()
            && v["hash"].as_str().is_some_and(|h| !h.is_empty())
            && v["timestamp"].as_str().is_some()),
        "台账行投影字段齐全（hash-only 证据面）"
    );
    assert!(resp["note"].as_str().is_some());
}

#[tokio::test]
async fn residency_evidence_factory_defaults_honest() {
    let dir = tempfile::tempdir().unwrap();
    // 出厂空 config.json：策略缺省关；无 model_list；无链文件。
    let ctx = make_ctx(&dir, serde_json::json!({}));
    let handler = SecurityHandler::new();
    let resp = handler
        .handle_cmd("residency.evidence", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resp["policy"]["enabled"], false, "缺省关不猜开");
    assert_eq!(resp["policy"]["action"], "block", "缺省 block 档");
    assert_eq!(
        resp["declarations"].as_array().unwrap().len(),
        0,
        "无 model_list = 空申报表"
    );
    assert_eq!(
        resp["violations"].as_array().unwrap().len(),
        0,
        "无链文件 = 空台账（不报错）"
    );
}

#[test]
fn commands_list_includes_residency_evidence_drift_lock() {
    let handler = SecurityHandler::new();
    assert!(
        handler.commands().contains(&"residency.evidence"),
        "residency.evidence 进清单（L1 表面契约）"
    );
}
