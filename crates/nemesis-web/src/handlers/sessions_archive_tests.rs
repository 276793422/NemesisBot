//! （B38 会话归档筛选，2026-12-18）sessions.list 归档投影 + 三态筛选。
//!
//! 归档是**纯读盘派生布尔**（lastTime 距今 > 14 天），不落盘、无状态
//! 机、无迁移；请求参数 `archived: all|hide|only` 默认 all = 向后兼容
//! 零行为变化（仅新增行投影字段）。lastTime 解析失败/缺席 = 不归档
//! （诚实缺省——无时间锚宁可不归档也不误归档，与排序键「解析失败
//! 沉底」的仅向前语义刻意分叉）。
//!
//! 老会话 jsonl 手写构造（append_chat_log 只能写当前时刻——等 14 天
//! 不现实）：最后一行 timestamp 直接落 20 天前的 RFC3339。home 单例经
//! HomeGuard 重定向（sessions_list_order_tests 同款）。

use super::sessions::{ArchiveFilter, SessionsHandler, parse_archive_filter, session_is_archived};
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

// ---------- 纯函数面：边界与诚实缺省 ----------

#[test]
fn archived_boundary_is_strictly_greater_than_14_days() {
    let now = 1_800_000_000_000i64;
    let day: i64 = 24 * 60 * 60 * 1000;
    // 恰 14 天 = 不归档（严格大于）。
    assert!(!session_is_archived(Some(now - 14 * day), now));
    // 14 天 + 1ms = 归档。
    assert!(session_is_archived(Some(now - (14 * day + 1)), now));
    // 刚活跃 = 不归档。
    assert!(!session_is_archived(Some(now), now));
    // 13 天 = 不归档。
    assert!(!session_is_archived(Some(now - 13 * day), now));
    // 未来时间戳（时钟偏斜）饱和到 0 = 不归档。
    assert!(!session_is_archived(Some(now + day), now));
}

#[test]
fn archived_parse_failure_is_honest_default_not_archived() {
    let now = 1_800_000_000_000i64;
    // None（缺席/解析失败）= 不归档——与排序键「沉底」刻意分叉。
    assert!(!session_is_archived(None, now));
}

// ---------- 参数解析 ----------

#[test]
fn archive_filter_defaults_to_all_and_rejects_invalid_loudly() {
    // 缺 data / 缺 key / null = all（向后兼容）。
    assert_eq!(parse_archive_filter(None).unwrap(), ArchiveFilter::All);
    assert_eq!(
        parse_archive_filter(Some(&serde_json::json!({}))).unwrap(),
        ArchiveFilter::All
    );
    assert_eq!(
        parse_archive_filter(Some(&serde_json::json!({ "archived": null }))).unwrap(),
        ArchiveFilter::All
    );
    assert_eq!(
        parse_archive_filter(Some(&serde_json::json!({ "archived": "all" }))).unwrap(),
        ArchiveFilter::All
    );
    assert_eq!(
        parse_archive_filter(Some(&serde_json::json!({ "archived": "hide" }))).unwrap(),
        ArchiveFilter::Hide
    );
    assert_eq!(
        parse_archive_filter(Some(&serde_json::json!({ "archived": "only" }))).unwrap(),
        ArchiveFilter::Only
    );
    // 非法值响亮报错，不静默纠偏。
    assert!(parse_archive_filter(Some(&serde_json::json!({ "archived": "yes" }))).is_err());
    assert!(parse_archive_filter(Some(&serde_json::json!({ "archived": 1 }))).is_err());
}

// ---------- handler 三态 ----------

struct HomeGuard {
    old: PathBuf,
    _lock: parking_lot::ReentrantMutexGuard<'static, ()>,
}

impl Drop for HomeGuard {
    fn drop(&mut self) {
        nemesis_path::default_path_manager().set_home_dir(self.old.clone());
    }
}

fn isolate(home: &Path) -> HomeGuard {
    let lock = crate::test_home::lock_home();
    let old = nemesis_path::default_path_manager().home_dir();
    nemesis_path::default_path_manager().set_home_dir(home.to_path_buf());
    HomeGuard { old, _lock: lock }
}

fn make_ctx(home: &Path) -> RequestContext {
    let ws = home.join("workspace").to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        mail_plugin: None,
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
        session_id: "archive-test".to_string(),
        chat_id: "archive-test".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

/// 老（归档）会话：手写 jsonl，最后一行 timestamp = 20 天前。
fn write_archived_session(home: &Path) {
    let dir = nemesis_path::resolve_session_logs_dir_in_workspace(&home.join("workspace"));
    std::fs::create_dir_all(&dir).unwrap();
    let old_ts = (chrono::Local::now() - chrono::Duration::days(20)).to_rfc3339();
    let line = serde_json::json!({
        "role": "user",
        "content": "ancient",
        "timestamp": old_ts,
    });
    std::fs::write(
        dir.join("agent_main_session_sess_archived.jsonl"),
        format!("{line}\n"),
    )
    .unwrap();
}

async fn list_sessions(
    ctx: &RequestContext,
    data: Option<serde_json::Value>,
) -> Vec<serde_json::Value> {
    let resp = SessionsHandler
        .handle_cmd("list", data, ctx)
        .await
        .expect("sessions.list must succeed");
    resp.as_ref()
        .and_then(|v| v.get("sessions"))
        .and_then(|s| s.as_array())
        .cloned()
        .expect("sessions array")
}

fn archived_flags(sessions: &[serde_json::Value]) -> Vec<(String, bool)> {
    sessions
        .iter()
        .filter_map(|s| {
            let id = s["id"].as_str()?.to_string();
            Some((id, s["archived"].as_bool()?))
        })
        .filter(|(id, _)| id.starts_with("sess_"))
        .collect()
}

#[tokio::test]
async fn list_projects_archived_field_and_defaults_to_all() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let _guard = isolate(&home);

    // 新会话走真实 append（lastTime = now）；老会话手写 20 天前。
    nemesis_agent::chat_log::append_chat_log("agent:main:session:sess_fresh", "user", "hi");
    write_archived_session(&home);

    let ctx = make_ctx(&home);
    // 缺 data = all（向后兼容零行为变化，仅多 archived 字段）。
    let sessions = list_sessions(&ctx, None).await;
    let mut flags = archived_flags(&sessions);
    flags.sort();
    assert_eq!(
        flags,
        vec![
            ("sess_archived".to_string(), true),
            ("sess_fresh".to_string(), false),
        ],
        "默认 all：两会话都在，archived 投影按 lastTime 判定"
    );
}

#[tokio::test]
async fn list_hide_only_and_null_params() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let _guard = isolate(&home);

    nemesis_agent::chat_log::append_chat_log("agent:main:session:sess_fresh", "user", "hi");
    write_archived_session(&home);
    let ctx = make_ctx(&home);

    // hide：只剩活跃。
    let ids: Vec<String> = list_sessions(&ctx, Some(serde_json::json!({ "archived": "hide" })))
        .await
        .iter()
        .filter_map(|s| s["id"].as_str().map(String::from))
        .filter(|i| i.starts_with("sess_"))
        .collect();
    assert_eq!(ids, vec!["sess_fresh".to_string()], "hide 视图滤掉归档行");

    // only：只剩归档。
    let ids: Vec<String> = list_sessions(&ctx, Some(serde_json::json!({ "archived": "only" })))
        .await
        .iter()
        .filter_map(|s| s["id"].as_str().map(String::from))
        .filter(|i| i.starts_with("sess_"))
        .collect();
    assert_eq!(
        ids,
        vec!["sess_archived".to_string()],
        "only 视图只剩归档行"
    );

    // 显式 null = all（缺 key 同语义）。
    let count = list_sessions(&ctx, Some(serde_json::json!({ "archived": null })))
        .await
        .len();
    assert_eq!(
        count,
        archived_flags(&list_sessions(&ctx, None).await).len(),
        "null = all 同语义"
    );

    // 非法值响亮 Err。
    let err = SessionsHandler
        .handle_cmd(
            "list",
            Some(serde_json::json!({ "archived": "bogus" })),
            &ctx,
        )
        .await
        .expect_err("非法 archived 值必须响亮报错");
    assert!(err.contains("invalid archived filter"), "报错自述：{err}");
}

#[tokio::test]
async fn archived_session_with_unparseable_time_stays_unarchived() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let _guard = isolate(&home);

    // lastTime 缺席（空串）= 解析失败 = 不归档（诚实缺省）。
    let dir_logs = nemesis_path::resolve_session_logs_dir_in_workspace(&home.join("workspace"));
    std::fs::create_dir_all(&dir_logs).unwrap();
    let line = serde_json::json!({
        "role": "user",
        "content": "no-time",
        "timestamp": "",
    });
    std::fs::write(
        dir_logs.join("agent_main_session_sess_notime.jsonl"),
        format!("{line}\n"),
    )
    .unwrap();

    let ctx = make_ctx(&home);
    let sessions = list_sessions(&ctx, None).await;
    let flags = archived_flags(&sessions);
    assert_eq!(
        flags,
        vec![("sess_notime".to_string(), false)],
        "无时间锚不归档（宁缺勿滥），且 only 视图也不收它"
    );
    let only: Vec<String> = list_sessions(&ctx, Some(serde_json::json!({ "archived": "only" })))
        .await
        .iter()
        .filter_map(|s| s["id"].as_str().map(String::from))
        .collect();
    assert!(only.is_empty(), "only 视图对无时间锚行诚实为空");
}
