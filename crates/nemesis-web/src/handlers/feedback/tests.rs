//! 投诉举报通道 handler 测试 — submit/list/get/resolve/config 全链 + 审计
//! 钩子留痕 + 逾期投影。台账落真实临时目录（磁盘=真相）。

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::handlers::feedback::FeedbackHandler;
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

async fn submit(h: &FeedbackHandler, ctx: &RequestContext, id_key: &str) -> serde_json::Value {
    let out = h
        .handle_cmd(
            "submit",
            Some(serde_json::json!({
                "category": "内容问题",
                "content": format!("测试投诉 {id_key}"),
            })),
            ctx,
        )
        .await
        .expect("submit 成功臂");
    out.expect("submit 有回执")
}

#[tokio::test]
async fn submit_list_resolve_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = make_ctx(tmp.path());
    let h = FeedbackHandler;

    let e1 = submit(&h, &ctx, "one").await;
    let e2 = submit(&h, &ctx, "two").await;
    assert_eq!(e1["id"].as_str().unwrap(), "FB-1");
    assert_eq!(e2["id"].as_str().unwrap(), "FB-2", "id 自增");
    assert_eq!(e1["status"].as_str().unwrap(), "pending");
    assert_eq!(e1["overdue"], serde_json::json!(false), "新单未逾期");
    // deadline = created + 默认 72h。
    let created = e1["created_ts_ms"].as_i64().unwrap();
    let deadline = e1["deadline_ts_ms"].as_i64().unwrap();
    assert_eq!(deadline - created, 72 * 3_600_000);

    // list：新单在前 + 统计投影。
    let list = h
        .handle_cmd("list", None, &ctx)
        .await
        .expect("list 成功臂")
        .unwrap();
    assert_eq!(list["total"], serde_json::json!(2));
    assert_eq!(list["pending"], serde_json::json!(2));
    assert_eq!(list["overdue"], serde_json::json!(0));
    assert_eq!(list["entries"][0]["id"].as_str().unwrap(), "FB-2");
    // status 过滤臂。
    let resolved_first = h
        .handle_cmd(
            "resolve",
            Some(serde_json::json!({"id": "FB-1", "note": "已核实处理"})),
            &ctx,
        )
        .await
        .expect("resolve 成功臂")
        .unwrap();
    assert_eq!(resolved_first["status"].as_str().unwrap(), "resolved");
    assert!(resolved_first["resolved_ts_ms"].as_i64().is_some());
    let list2 = h
        .handle_cmd("list", Some(serde_json::json!({"status": "pending"})), &ctx)
        .await
        .expect("list 过滤臂")
        .unwrap();
    assert_eq!(list2["total"], serde_json::json!(2), "total 是全量计数");
    assert_eq!(list2["pending"], serde_json::json!(1));
    assert_eq!(list2["entries"].as_array().unwrap().len(), 1);
    assert_eq!(list2["entries"][0]["id"].as_str().unwrap(), "FB-2");

    // get：存在臂 + 不存在臂。
    let got = h
        .handle_cmd("get", Some(serde_json::json!({"id": "FB-1"})), &ctx)
        .await
        .expect("get 成功臂")
        .unwrap();
    assert_eq!(got["note"].as_str().unwrap(), "已核实处理");
    let miss = h
        .handle_cmd("get", Some(serde_json::json!({"id": "FB-999"})), &ctx)
        .await
        .expect_err("不存在单诚实报错");
    assert!(miss.contains("FB-999"), "{miss}");
}

#[tokio::test]
async fn resolve_rejects_double_resolve() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = make_ctx(tmp.path());
    let h = FeedbackHandler;
    submit(&h, &ctx, "x").await;
    h.handle_cmd("resolve", Some(serde_json::json!({"id": "FB-1"})), &ctx)
        .await
        .expect("首处置成功");
    let err = h
        .handle_cmd("resolve", Some(serde_json::json!({"id": "FB-1"})), &ctx)
        .await
        .expect_err("重复处置诚实报错");
    assert!(err.contains("已处理"), "{err}");
}

#[tokio::test]
async fn config_set_updates_deadline_for_new_entries_and_validates() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = make_ctx(tmp.path());
    let h = FeedbackHandler;

    let cfg0 = h
        .handle_cmd("config_get", None, &ctx)
        .await
        .expect("config_get 成功臂")
        .unwrap();
    assert_eq!(cfg0["deadline_hours"], serde_json::json!(72), "缺省 72h");

    let err = h
        .handle_cmd(
            "config_set",
            Some(serde_json::json!({"deadline_hours": 0})),
            &ctx,
        )
        .await
        .expect_err("0 越界拒绝");
    assert!(err.contains("越界"), "{err}");
    let err = h
        .handle_cmd(
            "config_set",
            Some(serde_json::json!({"deadline_hours": 9000})),
            &ctx,
        )
        .await
        .expect_err("超一年越界拒绝");
    assert!(err.contains("越界"), "{err}");

    h.handle_cmd(
        "config_set",
        Some(serde_json::json!({"deadline_hours": 1})),
        &ctx,
    )
    .await
    .expect("config_set 成功臂");
    let e = submit(&h, &ctx, "after-config").await;
    assert_eq!(
        e["deadline_ts_ms"].as_i64().unwrap() - e["created_ts_ms"].as_i64().unwrap(),
        3_600_000,
        "新条目按新时限；已建条目不回溯"
    );
}

#[tokio::test]
async fn overdue_projection_marks_stale_pending_entries() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = make_ctx(tmp.path());
    let h = FeedbackHandler;
    submit(&h, &ctx, "stale").await;

    // 手工把台账条目改陈旧（deadline 划到过去）——逾期投影实核。
    let path = tmp.path().join("feedback").join("ledger.json");
    let mut ledger: Ledger = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    ledger.entries[0].deadline_ts_ms = ledger.entries[0].created_ts_ms - 1000;
    std::fs::write(&path, serde_json::to_vec_pretty(&ledger).unwrap()).unwrap();

    let list = h
        .handle_cmd("list", None, &ctx)
        .await
        .expect("list 成功臂")
        .unwrap();
    assert_eq!(list["overdue"], serde_json::json!(1));
    assert_eq!(list["entries"][0]["overdue"], serde_json::json!(true));
}

#[tokio::test]
async fn audit_hook_receives_actions() {
    // 全局钩子槽跨测试共享——录制向量 + 断言 contains（并发测试的额外
    // 记录无害：按本测试条目 id 定向断言）。
    static RECORDED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    set_audit_hook(Arc::new(|action: &str, detail: &str| {
        RECORDED
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("{action} {detail}"));
    }));

    let tmp = tempfile::tempdir().unwrap();
    let ctx = make_ctx(tmp.path());
    let h = FeedbackHandler;
    let e = submit(&h, &ctx, "audit-hook").await;
    let id = e["id"].as_str().unwrap().to_string();
    h.handle_cmd("resolve", Some(serde_json::json!({"id": id})), &ctx)
        .await
        .expect("resolve 成功臂");

    let rec = RECORDED.lock().unwrap_or_else(|e| e.into_inner());
    assert!(
        rec.iter()
            .any(|r| r.starts_with("submit ") && r.contains(&id)),
        "submit 留痕: {rec:?}"
    );
    assert!(
        rec.iter()
            .any(|r| r.starts_with("resolve ") && r.contains(&id)),
        "resolve 留痕: {rec:?}"
    );
}

#[tokio::test]
async fn missing_workspace_is_honest_error() {
    let h = FeedbackHandler;
    let tmp = tempfile::tempdir().unwrap();
    let mut ctx = make_ctx(tmp.path());
    ctx.workspace = None;
    let err = h
        .handle_cmd(
            "submit",
            Some(serde_json::json!({"category": "c", "content": "x"})),
            &ctx,
        )
        .await
        .expect_err("workspace 缺失诚实报错");
    assert!(err.contains("workspace"), "{err}");
}

#[tokio::test]
async fn content_over_cap_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = make_ctx(tmp.path());
    let h = FeedbackHandler;
    let big = "x".repeat(9000);
    let err = h
        .handle_cmd(
            "submit",
            Some(serde_json::json!({"category": "c", "content": big})),
            &ctx,
        )
        .await
        .expect_err("超限诚实拒绝");
    assert!(err.contains("超限"), "{err}");
    assert!(
        !tmp.path().join("feedback").exists(),
        "拒绝发生在落盘前——目录不创建"
    );
}

// BUG-20261210-043 回归锁：并发 submit 零丢失零重号（LEDGER_WRITE_LOCK
// RMW 纪律）+ save 后无 tmp 残留（write_file_atomic 原子形态——旧形态裸
// std::fs::write 截断覆写，写一半残留半截 JSON 被 load fail-open 放大成
// 台账全量丢失）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_submits_all_persist_without_tmp_leftovers() {
    let tmp = tempfile::tempdir().unwrap();
    let ctx = Arc::new(make_ctx(tmp.path()));
    let h = Arc::new(FeedbackHandler);
    let n = 24;
    let barrier = Arc::new(tokio::sync::Barrier::new(n));
    let joins: Vec<_> = (0..n)
        .map(|i| {
            let ctx = ctx.clone();
            let h = h.clone();
            let barrier = barrier.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                h.handle_cmd(
                    "submit",
                    Some(serde_json::json!({
                        "category": "并发",
                        "content": format!("并发投诉 {i}"),
                    })),
                    &ctx,
                )
                .await
                .expect("并发 submit 成功臂")
                .expect("submit 有回执")
            })
        })
        .collect();
    for j in joins {
        j.await.expect("任务未 panic");
    }
    let list = h
        .handle_cmd("list", None, &ctx)
        .await
        .expect("list 成功臂")
        .unwrap();
    assert_eq!(list["total"], serde_json::json!(n), "并发 submit 零丢失");
    let mut ids: Vec<String> = list["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap().to_string())
        .collect();
    ids.sort();
    let before_dedup = ids.len();
    ids.dedup();
    assert_eq!(ids.len(), before_dedup, "id 无重号（next_id RMW 罩锁）");
    // 原子写形态：save 走 write_file_atomic（create_new 唯一 tmp + rename
    // 内建失败清理）——目录里不允许残留 .tmp。
    let feedback_dir = tmp.path().join("feedback");
    let leftovers: Vec<String> = std::fs::read_dir(&feedback_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
        .filter(|name| name.contains(".tmp"))
        .collect();
    assert!(leftovers.is_empty(), "无 tmp 残留: {leftovers:?}");
}
