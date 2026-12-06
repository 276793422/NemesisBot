//! #54 行为统计基线 WSAPI 面（W5 2026-12-05）：behavior.run 手动触发真跑
//!（spawn_blocking 链路 + 审计链种子数据 + 偏离检测效果断言）+
//! behavior.get 读回 / 缺席诚实 present:false + commands() 清单 drift 锁。
//! 夹具镜像 baseline_tests（home == workspace 同一 tempdir；链文件经
//! nemesis-path 唯一拼接点落位）。

use crate::events::EventHub;
use crate::handlers::security::SecurityHandler;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_ctx(dir: &tempfile::TempDir) -> RequestContext {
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
        session_id: "s-behavior".to_string(),
        chat_id: "chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

/// 相对今天的本地日期串（offset 天前）。
fn rel_date(offset: i64) -> String {
    (chrono::Local::now().date_naive() - chrono::Duration::days(offset)).to_string()
}

fn chain_line(ts_date: &str, op: &str, decision: &str, user: &str) -> String {
    format!(
        r#"{{"timestamp":"{ts_date}T10:00:00+08:00","operation":"{op}","decision":"{decision}","user":"{user}","hash":"h","prev_hash":"p","hash_version":1,"instance_id":"i","security_level":"basic"}}"#
    )
}

#[tokio::test]
async fn behavior_run_effect_and_get_readback() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    // 种子审计链：2 天前 20 次 exec（活跃日均 20）+ 今天 120 次 exec
    //（frequency）+ 今天 5 次 registry_write（new_operation）。
    let chain = nemesis_path::resolve_audit_chain_path_in_workspace(dir.path());
    std::fs::create_dir_all(chain.parent().unwrap()).unwrap();
    let mut lines = Vec::new();
    for _ in 0..20 {
        lines.push(chain_line(&rel_date(2), "exec", "allow", "u1"));
    }
    for _ in 0..120 {
        lines.push(chain_line(&rel_date(0), "exec", "allow", "u1"));
    }
    for _ in 0..5 {
        lines.push(chain_line(&rel_date(0), "registry_write", "allow", "u1"));
    }
    std::fs::write(&chain, lines.join("\n")).unwrap();

    let handler = SecurityHandler::new();
    let resp = handler
        .handle_cmd("behavior.run", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resp["report"]["trigger"], "manual");
    assert_eq!(resp["report"]["baseline"]["total"], 20, "今天不进基线");
    let kinds: Vec<&str> = resp["report"]["deviations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["kind"].as_str().unwrap())
        .collect();
    assert!(
        kinds.contains(&"frequency"),
        "今日 120 > max(3×20,20)：{kinds:?}"
    );
    assert!(
        kinds.contains(&"new_operation"),
        "registry_write 基线未见：{kinds:?}"
    );

    // 报告落盘 + get 读回。
    assert!(dir.path().join("logs").join("behavior_baseline").is_dir());
    let resp2 = handler
        .handle_cmd("behavior.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resp2["present"], true);
    assert_eq!(resp2["report"]["trigger"], "manual");
    assert_eq!(resp["report_path"], resp2["path"]);
}

#[tokio::test]
async fn behavior_get_absent_is_honest_false() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let handler = SecurityHandler::new();
    let resp = handler
        .handle_cmd("behavior.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        resp["present"], false,
        "从未跑过 = present:false 不猜默认值"
    );
}

#[test]
fn commands_list_includes_behavior_drift_lock() {
    let handler = SecurityHandler::new();
    let cmds = handler.commands();
    assert!(cmds.contains(&"behavior.run"), "behavior.run 进清单");
    assert!(cmds.contains(&"behavior.get"), "behavior.get 进清单");
}

// ---------------------------------------------------------------------------
// #55 UEBA WSAPI 面：user_behavior.run/get 同链路（用户切片 + 匿名跳过 +
// 截断投影 + 缺席诚实 present:false）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn user_behavior_run_effect_and_get_readback() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    // u1 爆量（2 天前 20 + 今天 120 exec）；u2 安静（今天 3 read）；
    // 匿名 99 条（不进用户宇宙）。
    let chain = nemesis_path::resolve_audit_chain_path_in_workspace(dir.path());
    std::fs::create_dir_all(chain.parent().unwrap()).unwrap();
    let mut lines = Vec::new();
    for _ in 0..20 {
        lines.push(chain_line(&rel_date(2), "exec", "allow", "u1"));
    }
    for _ in 0..120 {
        lines.push(chain_line(&rel_date(0), "exec", "allow", "u1"));
    }
    for _ in 0..3 {
        lines.push(chain_line(&rel_date(0), "file_read", "allow", "u2"));
    }
    for _ in 0..99 {
        lines.push(chain_line(&rel_date(0), "exec", "allow", ""));
    }
    std::fs::write(&chain, lines.join("\n")).unwrap();

    let handler = SecurityHandler::new();
    let resp = handler
        .handle_cmd("user_behavior.run", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resp["report"]["users_analyzed"], 2, "匿名不计入用户宇宙");
    assert_eq!(resp["report"]["users"][0]["user"], "u1", "今日量降序");
    let u1_kinds: Vec<&str> = resp["report"]["users"][0]["deviations"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["kind"].as_str().unwrap())
        .collect();
    assert!(u1_kinds.contains(&"frequency"), "{u1_kinds:?}");
    assert_eq!(resp["report"]["users"][1]["user"], "u2");

    // 报告落盘（独立目录）+ get 读回。
    assert!(
        dir.path()
            .join("logs")
            .join("user_behavior_baseline")
            .is_dir()
    );
    let resp2 = handler
        .handle_cmd("user_behavior.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resp2["present"], true);
    assert_eq!(resp2["report"]["users_analyzed"], 2);
    assert_eq!(resp["report_path"], resp2["path"]);
}

#[tokio::test]
async fn user_behavior_get_absent_is_honest_false() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let handler = SecurityHandler::new();
    let resp = handler
        .handle_cmd("user_behavior.get", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resp["present"], false);
}

#[test]
fn commands_list_includes_user_behavior_drift_lock() {
    let handler = SecurityHandler::new();
    let cmds = handler.commands();
    assert!(
        cmds.contains(&"user_behavior.run"),
        "user_behavior.run 进清单"
    );
    assert!(
        cmds.contains(&"user_behavior.get"),
        "user_behavior.get 进清单"
    );
}
