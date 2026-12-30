//! transparency handler 测试 — get/set roundtrip + 部分更新语义 +
//! workspace 缺失诚实报错。

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::handlers::transparency::TransparencyHandler;
use crate::session::SessionManager;
use crate::ws_router::RequestContext;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_ctx(ws_dir: &std::path::Path) -> RequestContext {
    let ws = ws_dir.to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.clone()),
        home: Some(ws.clone()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("m".to_string())),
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
        session_id: "s".to_string(),
        chat_id: "c".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

#[tokio::test]
async fn get_defaults_then_set_enables_and_persists() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = make_ctx(tmp.path());
    let h = TransparencyHandler;

    let cfg = h
        .handle_cmd("get", None, &ctx)
        .await
        .expect("get 成功臂")
        .unwrap();
    assert_eq!(cfg["enabled"], serde_json::json!(false), "缺省关闭");

    let set = h
        .handle_cmd(
            "set",
            Some(serde_json::json!({
                "enabled": true,
                "service_name": "示例服务",
                "operator": "示例主体",
                "statement": "声明文本",
            })),
            &ctx,
        )
        .await
        .expect("set 成功臂")
        .unwrap();
    assert_eq!(set["enabled"], serde_json::json!(true));
    assert_eq!(set["service_name"], serde_json::json!("示例服务"));
    assert!(
        !set["updated_at"].as_str().unwrap().is_empty(),
        "set 自动盖时间戳"
    );

    // 磁盘真相核验 + 二次 get 一致。
    let cfg2 = h
        .handle_cmd("get", None, &ctx)
        .await
        .expect("get 二次")
        .unwrap();
    assert_eq!(cfg2["service_name"], serde_json::json!("示例服务"));
    assert_eq!(cfg2["statement"], serde_json::json!("声明文本"));
}

#[tokio::test]
async fn set_is_partial_update_preserving_unset_fields() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = make_ctx(tmp.path());
    let h = TransparencyHandler;
    h.handle_cmd(
        "set",
        Some(serde_json::json!({"service_name": "A", "contact": "x@y"})),
        &ctx,
    )
    .await
    .expect("首次 set");
    h.handle_cmd("set", Some(serde_json::json!({"contact": "z@w"})), &ctx)
        .await
        .expect("二次 set 只改 contact");
    let cfg = h.handle_cmd("get", None, &ctx).await.expect("get").unwrap();
    assert_eq!(
        cfg["service_name"],
        serde_json::json!("A"),
        "未提及字段保留"
    );
    assert_eq!(cfg["contact"], serde_json::json!("z@w"), "提及字段更新");
}

#[tokio::test]
async fn missing_workspace_is_honest_error() {
    let h = TransparencyHandler;
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = make_ctx(tmp.path());
    ctx.workspace = None;
    let err = h
        .handle_cmd("get", None, &ctx)
        .await
        .expect_err("workspace 缺失诚实报错");
    assert!(err.contains("workspace"), "{err}");
}

#[test]
fn unknown_command_rejected() {
    // 纯函数面：未知命令形态（不走 async）——handler 契约防笔误。
    let reg = TransparencyHandler.commands();
    assert_eq!(reg, &["get", "set"]);
}

// BUG-20261218-005 回归锁：损坏配置下 get/set 双双诚实拒绝——旧形态 get
// 投影空表单掩盖损坏、set 在缺省基底上合并落盘 = 部署方已声明字段被覆盖
// 销毁。修复后写盘前拒绝，文件字节原样保留；手工修正后 set 照常工作。
#[tokio::test]
async fn corrupt_config_get_set_refuse_and_preserve_file_bug20261218_005() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = make_ctx(tmp.path());
    let h = TransparencyHandler;
    let path = tmp.path().join("config").join("config.transparency.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let corrupt = b"{ not json".to_vec();
    std::fs::write(&path, &corrupt).unwrap();

    let err = h
        .handle_cmd("get", None, &ctx)
        .await
        .expect_err("损坏态 get 拒绝投影");
    assert!(
        err.contains("解析失败") && err.contains("拒绝投影"),
        "{err}"
    );

    let err = h
        .handle_cmd(
            "set",
            Some(serde_json::json!({"enabled": true, "service_name": "svc"})),
            &ctx,
        )
        .await
        .expect_err("损坏态 set 拒绝写入");
    assert!(err.contains("拒绝写入"), "{err}");
    // 文件字节原样保留（拒绝发生在落盘前——未声明字段不被销毁）。
    assert_eq!(std::fs::read(&path).unwrap(), corrupt);
    assert!(
        !path.with_extension("json.tmp").exists(),
        "拒绝路径无 tmp 残留"
    );

    // 手工修正后管理面照常工作（恢复路径 = 手编该文件）。
    std::fs::write(
        &path,
        r#"{"enabled": false, "service_name": "旧声明", "contact": "old@x"}"#.as_bytes(),
    )
    .unwrap();
    h.handle_cmd("set", Some(serde_json::json!({"enabled": true})), &ctx)
        .await
        .expect("修正后 set 成功臂")
        .expect("set 有回执");
    let cfg = h.handle_cmd("get", None, &ctx).await.expect("get").unwrap();
    assert_eq!(cfg["enabled"], serde_json::json!(true));
    assert_eq!(
        cfg["service_name"],
        serde_json::json!("旧声明"),
        "修正后已声明字段保留（PATCH 合并语义不变）"
    );
}

// BUG-20261210-042 回归锁：并发 set 零丢更新。旧形态 load+modify 在锁外
// （仅 save 锁内）——barrier 同步的并发 set 在 load 段互相踩踏，最后 save
// 者覆盖全部前序字段（lost update）；修复后 RMW 全程罩锁 → 串行合并全存活。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_sets_merge_without_lost_update() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = Arc::new(make_ctx(tmp.path()));
    let h = Arc::new(TransparencyHandler);
    let fields = [
        "service_name",
        "operator",
        "contact",
        "statement",
        "ai_disclosure",
        "data_retention",
    ];
    let barrier = Arc::new(tokio::sync::Barrier::new(fields.len()));
    let joins: Vec<_> = fields
        .iter()
        .enumerate()
        .map(|(i, field)| {
            let ctx = ctx.clone();
            let h = h.clone();
            let barrier = barrier.clone();
            let field = *field;
            let val = format!("v-{i}");
            tokio::spawn(async move {
                barrier.wait().await;
                h.handle_cmd("set", Some(serde_json::json!({ field: val })), &ctx)
                    .await
                    .expect("并发 set 成功臂")
                    .expect("set 有回执");
            })
        })
        .collect();
    for j in joins {
        j.await.expect("任务未 panic");
    }
    let cfg = h
        .handle_cmd("get", None, &ctx)
        .await
        .expect("get 成功臂")
        .unwrap();
    for (i, field) in fields.iter().enumerate() {
        assert_eq!(
            cfg[*field],
            serde_json::json!(format!("v-{i}")),
            "并发 set 后字段 {field} 必须全存活（lost update 回归锁）"
        );
    }
}

// BUG-20261230-026 回归锁：updated_at 必须盖**本地**日历日。旧形态
// Utc::now() 在 UTC+8 部署本地 0-8 点（UTC 日期落后于本地）把披露页
// 「最近更新」（SecurityOverviewView 原样显示该串）标成昨日日期。
// 断言锚 = Local 今天；before/after 双捕获吸收测试自身的跨日界时刻漂移。
// 已知边界：UTC==Local 的时段（本地 08:00-24:00）该锁对「回退到 Utc」
// 的变异不红——变异实证须在 0-8 点窗口跑（R6973 当轮在本地跨日界窗口
// 完成红→绿实证）。
#[tokio::test]
async fn set_stamps_updated_at_with_local_calendar_date_bug20261230_026() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = make_ctx(tmp.path());
    let h = TransparencyHandler;
    let before = chrono::Local::now().date_naive().to_string();
    h.handle_cmd(
        "set",
        Some(serde_json::json!({"enabled": true, "service_name": "svc"})),
        &ctx,
    )
    .await
    .expect("set 成功臂")
    .expect("set 有回执");
    let after = chrono::Local::now().date_naive().to_string();
    let cfg = h
        .handle_cmd("get", None, &ctx)
        .await
        .expect("get 成功臂")
        .unwrap();
    let stamped = cfg["updated_at"].as_str().expect("updated_at 是字符串");
    assert!(
        stamped == before || stamped == after,
        "updated_at 必须是本地日历日（期望 {before}|{after}，实得 {stamped}）"
    );
}
