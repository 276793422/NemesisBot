//! sessions.rs AGT 覆盖率批次（2026-09-25）。与 extra/s10b/share 三套互补，
//! 聚焦仍缺的确定性臂：
//! - `mark_delivered` 的缺参/错型臂 + 正常清零臂
//! - `create` 的 binding_key 原子 get-or-create 全链（显式标题、缺省标题、
//!   纯空白键回落 plain create）+ plain create 的标题提取/缺省臂
//! - `set_binding` / `remove_binding` 的缺参/错型臂 + 全链
//! - `rename` 带 title 的 happy path（test_home::lock_home() 重定向单例
//!   home——遵循 s10b 的 clear/delete 同款纪律）
//! - `rewind_to_message` / `redo` 的缺参 bail 臂
//!
//! 归属写盘注意：create/rename 的 meta sidecar 与 chat_log 单例都经
//! test_home::lock_home() 重定向；workspace 侧 artifacts（jsonl/meta）
//! 直接写在调用方 tempdir 的 `<ws>/logs/session_logs/` 下。

use super::sessions::SessionsHandler;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

fn make_ctx(dir: &tempfile::TempDir) -> RequestContext {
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
        session_id: "agt".to_string(),
        chat_id: "agt".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

fn unique_sid(prefix: &str) -> String {
    format!(
        "{prefix}{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

async fn run(
    ctx: &RequestContext,
    cmd: &str,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    SessionsHandler.handle_cmd(cmd, data, ctx).await
}

/// 在 workspace 侧 session_logs 落一个存活标记 + meta 标题
/// （session_artifact_exists / session_title 的读侧都在 workspace）。
fn seed_ws_artifact(ws: &std::path::Path, sid: &str, title: &str) {
    let logs = ws.join("logs").join("session_logs");
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join(format!("agent_main_session_{sid}.jsonl")),
        "{\"role\":\"user\",\"content\":\"hi\",\"timestamp\":\"2026-09-25T00:00:00+08:00\"}\n",
    )
    .unwrap();
    std::fs::write(
        logs.join(format!("agent_main_session_{sid}.meta.json")),
        serde_json::json!({ "title": title }).to_string(),
    )
    .unwrap();
}

// mark_delivered：缺参 / 错型 / 正常清零

#[tokio::test]
async fn agt_mark_delivered_guards_and_clear() {
    let _home = crate::test_home::lock_home();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    // data 缺 / 键缺 / 键非字符串 → 同一 "missing session_id" 诚实报错。
    for data in [
        None,
        Some(serde_json::json!({})),
        Some(serde_json::json!({"session_id": 123})),
    ] {
        let err = run(&ctx, "mark_delivered", data).await.unwrap_err();
        assert_eq!(err, "missing session_id");
    }

    // 正常臂：无未送达记录 → cleared false（幂等，布尔而非计数）。
    let sid = unique_sid("agtdl");
    let out = run(
        &ctx,
        "mark_delivered",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["cleared"], false, "{out}");
    let key = format!(
        "agent:main:session:{}",
        nemesis_agent::session::SessionStore::sanitize_session_id(&sid)
    );
    nemesis_agent::chat_log::delete_chat_log(&key);
}

// create：binding_key 原子 get-or-create 全链 + plain 标题臂

#[tokio::test]
async fn agt_create_binding_key_roundtrip_and_plain_title_arms() {
    let _home = crate::test_home::lock_home();
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_path_buf();
    let ctx = make_ctx(&dir);

    // ① binding_key + 显式标题：新建（manual meta 即写）。
    let out = run(
        &ctx,
        "create",
        Some(serde_json::json!({ "binding_key": "agt-bk-1", "title": " AGT Named " })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["reused"], false, "{out}");
    assert_eq!(out["title"], "AGT Named", "trim 生效");
    let sid1 = out["session_id"].as_str().unwrap().to_string();

    // workspace 侧补存活标记 + live 标题 → 复用臂读得到。
    seed_ws_artifact(&ws, &sid1, "AGT Live");

    // ② 同键再次 create：幂等命中既有会话（零新建），标题实时解析。
    let out = run(
        &ctx,
        "create",
        Some(serde_json::json!({ "binding_key": "agt-bk-1", "title": "ignored" })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["reused"], true, "{out}");
    assert_eq!(out["session_id"], serde_json::json!(sid1));
    assert_eq!(out["title"], "AGT Live");

    // ③ binding_key + 缺标题：占位符标题（unwrap_or_else 闭包臂）。
    let out = run(
        &ctx,
        "create",
        Some(serde_json::json!({ "binding_key": "agt-bk-2" })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["reused"], false);
    assert_eq!(out["title"], nemesis_agent::chat_log::DEFAULT_SESSION_TITLE);
    let sid3 = out["session_id"].as_str().unwrap().to_string();
    let key3 = format!(
        "agent:main:session:{}",
        nemesis_agent::session::SessionStore::sanitize_session_id(&sid3)
    );
    nemesis_agent::chat_log::delete_chat_log(&key3);

    // ④ 纯空白 binding_key：filter 落空 → 回落 plain create（uuid 新会话）。
    let out = run(
        &ctx,
        "create",
        Some(serde_json::json!({ "binding_key": "   " })),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(out.get("reused").is_none(), "plain 形态无 reused: {out}");
    assert_eq!(out["title"], nemesis_agent::chat_log::DEFAULT_SESSION_TITLE);
    let sid4 = out["session_id"].as_str().unwrap().to_string();
    let key4 = format!(
        "agent:main:session:{}",
        nemesis_agent::session::SessionStore::sanitize_session_id(&sid4)
    );
    nemesis_agent::chat_log::delete_chat_log(&key4);

    // ⑤ plain create + 显式标题：提取链 + manual meta（用户意志）。
    let out = run(
        &ctx,
        "create",
        Some(serde_json::json!({ "title": " Plain Named " })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["title"], "Plain Named");
    let sid5 = out["session_id"].as_str().unwrap().to_string();
    let key5 = format!(
        "agent:main:session:{}",
        nemesis_agent::session::SessionStore::sanitize_session_id(&sid5)
    );
    nemesis_agent::chat_log::delete_chat_log(&key5);
}

// set_binding / remove_binding：缺参 / 错型 / 全链

#[tokio::test]
async fn agt_set_and_remove_binding_guards_and_roundtrip() {
    let _home = crate::test_home::lock_home();
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_path_buf();
    let ctx = make_ctx(&dir);

    // set_binding 守卫：键缺 / 键非串 / sid 缺 / sid 非串。
    for data in [
        Some(serde_json::json!({})),
        Some(serde_json::json!({ "binding_key": 5 })),
        Some(serde_json::json!({ "binding_key": "k" })),
        Some(serde_json::json!({ "binding_key": "k", "session_id": 5 })),
    ] {
        let err = run(&ctx, "set_binding", data).await.unwrap_err();
        assert!(
            err == "missing binding_key" || err == "missing session_id",
            "got: {err}"
        );
    }

    // set_binding 全链：目标会话必须存活（workspace 侧 artifact）。
    let sid = unique_sid("agtbind");
    seed_ws_artifact(&ws, &sid, "bound");
    let out = run(
        &ctx,
        "set_binding",
        Some(serde_json::json!({ "binding_key": " agt-bk-r ", "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["ok"], true);
    assert_eq!(out["binding_key"], "agt-bk-r", "trim 生效");
    assert_eq!(out["session_id"], serde_json::json!(sid));

    // remove_binding 守卫：键缺 / 非串。
    for data in [
        Some(serde_json::json!({})),
        Some(serde_json::json!({ "binding_key": 9 })),
    ] {
        let err = run(&ctx, "remove_binding", data).await.unwrap_err();
        assert_eq!(err, "missing binding_key");
    }

    // 摘键：先 true（存在）再 false（幂等缺席）。
    let out = run(
        &ctx,
        "remove_binding",
        Some(serde_json::json!({ "binding_key": "agt-bk-r" })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["removed"], true);
    let out = run(
        &ctx,
        "remove_binding",
        Some(serde_json::json!({ "binding_key": "agt-bk-r" })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["removed"], false);
}

// rename 带 title 的 happy path

#[tokio::test]
async fn agt_rename_with_title_writes_manual_meta() {
    let _home = crate::test_home::lock_home();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    // title 非字符串 → 同一 "missing title"。
    let err = run(
        &ctx,
        "rename",
        Some(serde_json::json!({ "session_id": "s1", "title": 5 })),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "missing title");

    // happy path：session_id 原样回显 + 标题原样透传（handler 不 trim，
    // trim 只发生在 create/rename 的标题提取闭包之外的 meta 写侧语义）。
    let sid = unique_sid("agtrn");
    let out = run(
        &ctx,
        "rename",
        Some(serde_json::json!({ "session_id": sid, "title": " Renamed " })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["session_id"], serde_json::json!(sid));
    assert_eq!(out["title"], " Renamed ");
    let key = format!(
        "agent:main:session:{}",
        nemesis_agent::session::SessionStore::sanitize_session_id(&sid)
    );
    nemesis_agent::chat_log::delete_chat_log(&key);
}

// rewind_to_message / redo：缺参 bail（参数解析在前，loop 检查在后）

#[tokio::test]
async fn agt_rewind_to_message_and_redo_param_guards() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    // rewind_to_message：sid 缺 → index 缺。
    let err = run(&ctx, "rewind_to_message", Some(serde_json::json!({})))
        .await
        .unwrap_err();
    assert_eq!(err, "missing session_id");
    let err = run(
        &ctx,
        "rewind_to_message",
        Some(serde_json::json!({ "session_id": "s1" })),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "missing message_index");
    // index 非数值 → 同一 bail。
    let err = run(
        &ctx,
        "rewind_to_message",
        Some(serde_json::json!({ "session_id": "s1", "message_index": "x" })),
    )
    .await
    .unwrap_err();
    assert_eq!(err, "missing message_index");

    // redo：sid 缺 / 非串。
    let err = run(&ctx, "redo", Some(serde_json::json!({})))
        .await
        .unwrap_err();
    assert_eq!(err, "missing session_id");
    let err = run(&ctx, "redo", Some(serde_json::json!({ "session_id": 7 })))
        .await
        .unwrap_err();
    assert_eq!(err, "missing session_id");
}

// ---------------------------------------------------------------------------
// （2027-01-02 历史消息选择器）`sessions.messages` / `sessions.history_search`
//
// 落点纪律：本文件（lib 测试二进制）只放 (a) 投影纯函数、(b) `sessions.messages`
// 分页/校验/坏行夹具（chat_log 读写，`test_home::lock_home()` 纪律）、(c)
// `history_search` 的输入校验与 history-search 关构建的诚实报错——全部在
// 触及 FTS 索引之前返回。有状态 FTS e2e（append → search → 断言）住专属
// 集成二进制 `tests/history_search_e2e.rs`（`isolated_home()` 钉 per-process
// home）：lib 二进制三千兄弟测试先烤单例 home、nextest 每测试独立进程使
// 进程内 IDX_LOCK/HOME_RACE_LOCK 失效（logs/history_tests.rs 同款纪律）。
// ---------------------------------------------------------------------------

/// 历史消息选择器的会话键（与 handler 推导同式：`WEB_SESSION_KEY_PREFIX +
/// sanitize_session_id`）。
fn picker_key(sid: &str) -> String {
    format!(
        "{}{}",
        nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX,
        nemesis_agent::session::SessionStore::sanitize_session_id(sid)
    )
}

/// 会话记录真实路径：meta 侧车树内锚优先，回落平面 `sessions_log_dir`
/// （与 chat_log `record_read_candidates` 同序）。坏行夹具直写用。
fn picker_record_path(key: &str) -> std::path::PathBuf {
    let pm = nemesis_path::default_path_manager();
    let logs_dir = pm.sessions_log_dir();
    let stem = nemesis_utils::sanitize::sanitize_path_segment(key);
    let flat = logs_dir.join(format!("{stem}.jsonl"));
    std::fs::read_to_string(logs_dir.join(format!("{stem}.meta.json")))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|meta| {
            let t = meta["home_type"].as_str()?;
            let id = meta["home_agent_id"].as_str()?;
            Some(
                pm.workspace()
                    .join("agents")
                    .join(t)
                    .join(id)
                    .join("home")
                    .join("chat_log.jsonl"),
            )
        })
        .unwrap_or(flat)
}

/// `sessions.messages` 一页的内容序列（页内时间升序：旧 → 新）。
fn picker_page_contents(out: &serde_json::Value) -> Vec<String> {
    out["messages"]
        .as_array()
        .unwrap_or_else(|| panic!("messages is not an array: {out}"))
        .iter()
        .map(|m| {
            m["content"]
                .as_str()
                .unwrap_or_else(|| panic!("row content is not a string: {m}"))
                .to_string()
        })
        .collect()
}

#[test]
fn history_picker_project_message_row_is_a_whitelist() {
    use super::sessions::{project_message_row, row_content_text};

    let row = serde_json::json!({
        "role": "assistant",
        "content": "answer body",
        "timestamp": "2027-01-02T10:00:00+08:00",
        "images": ["C:/u/a.png", "C:/u/b.png"],
        "model": "prov/m",
        "cron_job_id": "job-7",
        "cron_job_name": "晨报",
        "source_node": "Node-B",
        "channel": "web",
        "system_notice": "bg_done",
        "steer": true,
        "note_kind": "compaction",
        "checkpoint_turn": 3,
        "file_changes": [{"path": "a.rs", "kind": "modify"}],
        "deliverables": [{"path": "b.md", "title": "t", "note": ""}],
        "work": {"rounds": [{"x": "y"}]},
        "tool_calls": [{"id": "c1", "name": "read_file", "args": {"path": "z"}}],
        "usage": {"input_tokens": 12},
        "mystery": "x".repeat(10_000),
    });
    let p = project_message_row(&row);
    assert_eq!(p["role"], "assistant");
    assert_eq!(p["content"], "answer body");
    // timestamp → ts（原值透传，不重排格式）。
    assert_eq!(p["ts"], "2027-01-02T10:00:00+08:00");
    // 图片路径引用数组原样（不落字节）。
    assert_eq!(p["images"], serde_json::json!(["C:/u/a.png", "C:/u/b.png"]));
    assert_eq!(p["model"], "prov/m");
    assert_eq!(p["cronJobName"], "晨报");
    assert_eq!(p["sourceNode"], "Node-B");
    assert_eq!(p["channel"], "web");
    assert_eq!(p["systemNotice"], "bg_done");
    assert_eq!(p["steer"], true);

    // 白名单封闭：投影键集逐键钉住；行上的其余键（含 snake_case 原键）
    // 一律不透传——大字段透传会把整份 jsonl 投影成一个巨型载荷。
    const ALLOWED: [&str; 10] = [
        "role",
        "content",
        "ts",
        "images",
        "model",
        "cronJobName",
        "sourceNode",
        "channel",
        "systemNotice",
        "steer",
    ];
    let obj = p.as_object().expect("projection is an object");
    for k in obj.keys() {
        assert!(
            ALLOWED.contains(&k.as_str()),
            "unexpected projected key {k}: {p}"
        );
    }
    assert_eq!(obj.len(), ALLOWED.len(), "every allowed key present: {p}");
    for k in [
        "file_changes",
        "deliverables",
        "work",
        "tool_calls",
        "usage",
        "mystery",
        "note_kind",
        "checkpoint_turn",
        "timestamp",
        "cron_job_id",
        "cron_job_name",
        "source_node",
        "system_notice",
    ] {
        assert!(obj.get(k).is_none(), "{k} must not be projected");
    }
    // 体积闸：10KB 夹具字段不进投影。
    assert!(
        serde_json::to_string(&p).unwrap().len() < 300,
        "projection must stay compact"
    );
    // 纯函数不动入参。
    assert_eq!(row["mystery"].as_str().unwrap().len(), 10_000);
    let _ = row_content_text; // 同模块兄弟函数，见下一个测试
}

#[test]
fn history_picker_project_message_row_absent_fields_stay_absent() {
    use super::sessions::project_message_row;

    // 最小行（旧条目）= role/content/ts 三键。
    let p = project_message_row(&serde_json::json!({"role":"user","content":"hi","timestamp":"T"}));
    assert_eq!(
        p,
        serde_json::json!({"role":"user","content":"hi","ts":"T"})
    );
    // 无 timestamp → 无 ts 键（不给伪时间；前端按缺键处理）。
    let p = project_message_row(&serde_json::json!({"role":"user","content":"hi"}));
    assert_eq!(p, serde_json::json!({"role":"user","content":"hi"}));

    // images 非数组 → 不投影（不猜形态）；合法数组（含空）原样。
    for bad in [
        serde_json::json!("a.png"),
        serde_json::json!({"0":"a.png"}),
        serde_json::json!(null),
        serde_json::json!(7),
    ] {
        let p =
            project_message_row(&serde_json::json!({"role":"user","content":"hi","images": bad}));
        assert!(p.get("images").is_none(), "images {bad} must be dropped");
    }
    let p =
        project_message_row(&serde_json::json!({"role":"assistant","content":"hi","images":[]}));
    assert_eq!(p["images"], serde_json::json!([]));

    // steer 只认真值 true（落盘侧只在 true 时写键）。
    for bad in [
        serde_json::json!(false),
        serde_json::json!("true"),
        serde_json::json!(1),
        serde_json::json!(null),
    ] {
        let p =
            project_message_row(&serde_json::json!({"role":"user","content":"hi","steer": bad}));
        assert!(p.get("steer").is_none(), "steer {bad} must be dropped");
    }

    // 徽标/标记类字段非字符串 → 视为缺席。
    let p = project_message_row(&serde_json::json!({
        "role":"user","content":"hi","model":5,"cron_job_name":null,
        "source_node":[],"system_notice":true,"channel":3
    }));
    for k in [
        "model",
        "cronJobName",
        "sourceNode",
        "systemNotice",
        "channel",
    ] {
        assert!(p.get(k).is_none(), "{k} must be dropped on non-string");
    }

    // role 缺/非串 → 空串（不 panic；前端把未知角色当普通行处理）。
    assert_eq!(
        project_message_row(&serde_json::json!({"content":"x"}))["role"],
        ""
    );
    assert_eq!(
        project_message_row(&serde_json::json!({"role":7,"content":"x"}))["role"],
        ""
    );
    // ts 非串 → 无键。
    let p = project_message_row(&serde_json::json!({"role":"user","timestamp":17}));
    assert!(p.get("ts").is_none());
    // 空对象/非对象输入不 panic：恒给 role/content 两键。
    let empty = serde_json::json!({"role":"","content":""});
    assert_eq!(project_message_row(&serde_json::json!({})), empty);
    assert_eq!(project_message_row(&serde_json::json!("str")), empty);
    assert_eq!(project_message_row(&serde_json::json!(null)), empty);
}

#[test]
fn history_picker_row_content_text_shapes() {
    use super::sessions::row_content_text;

    let t = |v: serde_json::Value| row_content_text(Some(&v));
    assert_eq!(t(serde_json::json!("plain")), "plain");
    // 多模态 Parts 数组（宽容读）：text part 以换行拼接；image_url 等非文本
    // part、text 非串、缺 text 的项跳过。
    let parts = serde_json::json!([
        {"type":"text","text":"看这张图"},
        {"type":"image_url","image_url":{"url":"data:image/png;base64,AAAA"}},
        {"type":"text","text":"说明第二段"},
        {"type":"text","text":7},
        {"type":"text"}
    ]);
    assert_eq!(t(parts), "看这张图\n说明第二段");
    assert_eq!(t(serde_json::json!([])), "");
    // 其他形态 = 空串（缺字段/错型不 panic）。
    assert_eq!(t(serde_json::json!(null)), "");
    assert_eq!(t(serde_json::json!(12)), "");
    assert_eq!(t(serde_json::json!({"text":"x"})), "");
    assert_eq!(row_content_text(None), "");
    // 内容原样：不 trim、不折叠换行、不吞尾部空白（重发保真）。
    assert_eq!(t(serde_json::json!("  a\r\nb\n")), "  a\r\nb\n");
    assert_eq!(t(serde_json::json!("")), "");
}

/// `sessions.messages`：首页→翻页→页尾的游标链（`oldestIndex` 即下一页
/// `before_index`），投影只带白名单键，缺省页长 50。
#[tokio::test]
async fn history_picker_messages_pages_newest_first_cursor_chain() {
    let _home = crate::test_home::lock_home();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let sid = unique_sid("hpmsg");
    let key = picker_key(&sid);

    // 8 行 user/assistant 交替，形态对齐生产落盘行（write_chat_entry 单一
    // 真相源）：图片引用只落 **user 行**——轮首行由 admission 的
    // `patch_last_user_row_images` 原位回补（admission.rs，PLAN 234 C4）、
    // steer 行直写（run_loop）；assistant 行恒无图。
    struct Row<'a> {
        role: &'a str,
        content: &'a str,
        meta: nemesis_agent::chat_log::ChatLogMeta<'a>,
    }
    use nemesis_agent::chat_log::ChatLogMeta;
    let steer_imgs = ["C:/uploads/turn2-a.png".to_string()];
    let head = [
        Row {
            role: "user",
            content: "row 0",
            meta: ChatLogMeta {
                channel: Some("web"),
                ..Default::default()
            },
        },
        Row {
            role: "assistant",
            content: "row 1",
            meta: ChatLogMeta::default(),
        },
        Row {
            role: "user",
            content: "row 2",
            meta: ChatLogMeta {
                images: &steer_imgs,
                steer: true,
                channel: Some("web"),
                ..Default::default()
            },
        },
        Row {
            role: "assistant",
            content: "row 3",
            meta: ChatLogMeta {
                model: Some("prov/m3"),
                source_node: Some("Node-B"),
                ..Default::default()
            },
        },
    ];
    for r in &head {
        nemesis_agent::chat_log::append_chat_log_meta(&key, r.role, r.content, &r.meta);
    }
    // 轮首带图行 = 生产同序：早落盘（images 空）→ attach 产出引用后原位回补。
    nemesis_agent::chat_log::append_chat_log_meta(
        &key,
        "user",
        "row 4",
        &ChatLogMeta {
            channel: Some("feishu"),
            ..Default::default()
        },
    );
    nemesis_agent::chat_log::patch_last_user_row_images(
        &key,
        &[
            "C:/uploads/turn4-a.png".to_string(),
            "C:/uploads/turn4-b.png".to_string(),
        ],
    );
    let tail = [
        Row {
            role: "assistant",
            content: "row 5",
            meta: ChatLogMeta {
                model: Some("prov/m5"),
                cron_job_id: Some("job-7"),
                cron_job_name: Some("晨报"),
                ..Default::default()
            },
        },
        Row {
            role: "user",
            content: "row 6",
            meta: ChatLogMeta {
                system_notice: Some("bg_done"),
                channel: Some("system"),
                ..Default::default()
            },
        },
        Row {
            role: "assistant",
            content: "row 7",
            meta: ChatLogMeta::default(),
        },
    ];
    for r in &tail {
        nemesis_agent::chat_log::append_chat_log_meta(&key, r.role, r.content, &r.meta);
    }

    let page = |limit: u64, before: Option<u64>| {
        let mut d = serde_json::json!({ "session_id": sid, "limit": limit });
        if let Some(b) = before {
            d["before_index"] = serde_json::json!(b);
        }
        run(&ctx, "messages", Some(d))
    };

    // 首页（limit=3）：最新 3 行，页内时间升序（旧 → 新）。
    let p1 = page(3, None).await.unwrap().unwrap();
    assert_eq!(picker_page_contents(&p1), ["row 5", "row 6", "row 7"]);
    assert_eq!(p1["total"], 8);
    assert_eq!(p1["hasMore"], true);
    assert_eq!(p1["oldestIndex"], 5);
    assert_eq!(p1["session_id"], sid);

    // 投影逐行钉住（ts 变量另断言）：白名单键 + camelCase 改名
    // （cron_job_name→cronJobName / source_node→sourceNode / system_notice→
    // systemNotice）；cron_job_id 等白名单外键不透传。
    let rows = p1["messages"].as_array().unwrap();
    let no_ts = |i: usize| {
        let mut v = rows[i].clone();
        v.as_object_mut().unwrap().remove("ts");
        v
    };
    assert_eq!(
        no_ts(0),
        serde_json::json!({
            "role": "assistant", "content": "row 5",
            "model": "prov/m5", "cronJobName": "晨报",
        })
    );
    assert_eq!(
        no_ts(1),
        serde_json::json!({
            "role": "user", "content": "row 6",
            "systemNotice": "bg_done", "channel": "system",
        })
    );
    assert_eq!(
        no_ts(2),
        serde_json::json!({"role": "assistant", "content": "row 7"})
    );
    for r in rows {
        assert!(
            r["ts"].as_str().is_some_and(|s| !s.is_empty()),
            "ts missing: {r}"
        );
    }

    // 翻页：oldestIndex → before_index。
    let p2 = page(3, Some(5)).await.unwrap().unwrap();
    assert_eq!(picker_page_contents(&p2), ["row 2", "row 3", "row 4"]);
    assert_eq!(p2["hasMore"], true);
    assert_eq!(p2["oldestIndex"], 2);
    let rows = p2["messages"].as_array().unwrap();
    let no_ts = |i: usize| {
        let mut v = rows[i].clone();
        v.as_object_mut().unwrap().remove("ts");
        v
    };
    // steer 行：带图 + steer 真值 + 来源通道。
    assert_eq!(
        no_ts(0),
        serde_json::json!({
            "role": "user", "content": "row 2", "steer": true,
            "images": ["C:/uploads/turn2-a.png"], "channel": "web",
        })
    );
    // 集群续行回复：模型 + 节点徽章。
    assert_eq!(
        no_ts(1),
        serde_json::json!({
            "role": "assistant", "content": "row 3",
            "model": "prov/m3", "sourceNode": "Node-B",
        })
    );
    // 轮首带图行：原位回补的 images 经读侧照常取到（原子重写不丢引用）。
    assert_eq!(
        no_ts(2),
        serde_json::json!({
            "role": "user", "content": "row 4", "channel": "feishu",
            "images": ["C:/uploads/turn4-a.png", "C:/uploads/turn4-b.png"],
        })
    );

    let p3 = page(3, Some(2)).await.unwrap().unwrap();
    assert_eq!(picker_page_contents(&p3), ["row 0", "row 1"]);
    assert_eq!(p3["hasMore"], false, "reached session start: {p3}");
    assert_eq!(p3["oldestIndex"], 0);
    assert_eq!(p3["total"], 8);

    // 页尾再翻：空页 + hasMore=false + 游标不动（前端据此停止自动加载）。
    let p4 = page(3, Some(0)).await.unwrap().unwrap();
    assert_eq!(p4["messages"], serde_json::json!([]));
    assert_eq!(p4["hasMore"], false);
    assert_eq!(p4["oldestIndex"], 0);
    assert_eq!(p4["total"], 8);

    // 缺省页长 50：8 行一页拿全。
    let all = run(
        &ctx,
        "messages",
        Some(serde_json::json!({ "session_id": sid })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(picker_page_contents(&all).len(), 8);
    assert_eq!(all["hasMore"], false);
    assert_eq!(all["oldestIndex"], 0);

    // before_index 超过 total：钳到 total（等价无 before_index 的末页）。
    let over = page(3, Some(1_000_000)).await.unwrap().unwrap();
    assert_eq!(picker_page_contents(&over), ["row 5", "row 6", "row 7"]);
    assert_eq!(over["oldestIndex"], 5);

    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// `sessions.messages` role 过滤（2027-01-02 历史重发浮层）：data.role='user'
/// 只回 user 行；过滤形态 total/oldestIndex 是**过滤后序**坐标（与不带 role
/// 的 raw 坐标不同源），翻页游标在同一过滤器下自洽递推；systemNotice 注入行
/// （role=user 带标记）后端照回（前端滤）；空 role/空串回落不过滤。
#[tokio::test]
async fn history_picker_messages_role_filter_filtered_order_cursor_chain() {
    let _home = crate::test_home::lock_home();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let sid = unique_sid("hprole");
    let key = picker_key(&sid);

    // 6 行：user/assistant 交替，user 行含 systemNotice 形态。
    let rows = [
        ("user", "u0"),
        ("assistant", "a1"),
        ("user", "u2"),
        ("assistant", "a3"),
        ("user", "u4"),
        ("user", "u5"), // systemNotice 注入行（role=user）
    ];
    for (i, (role, content)) in rows.iter().enumerate() {
        let mut meta = nemesis_agent::chat_log::ChatLogMeta::default();
        if i == 5 {
            meta.system_notice = Some("bg_done");
        }
        nemesis_agent::chat_log::append_chat_log_meta(&key, role, content, &meta);
    }

    let page = |limit: u64, before: Option<u64>| {
        let mut d = serde_json::json!({ "session_id": sid, "limit": limit, "role": "user" });
        if let Some(b) = before {
            d["before_index"] = serde_json::json!(b);
        }
        run(&ctx, "messages", Some(d))
    };

    // 首页 limit=2：过滤后序最新 2 条 user 行（u4、u5），页内旧 → 新。
    let p1 = page(2, None).await.unwrap().unwrap();
    assert_eq!(picker_page_contents(&p1), ["u4", "u5"]);
    assert_eq!(p1["total"], 4, "filtered total counts user rows only: {p1}");
    assert_eq!(p1["hasMore"], true);
    assert_eq!(p1["oldestIndex"], 2, "filtered-order cursor: {p1}");
    // systemNotice 行照回（后端 role 过滤不滤标记行——前端滤）。
    let last = p1["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["systemNotice"], "bg_done");

    // 翻页：过滤序游标递推——before_index=2（过滤后第 2 行排他上界）的
    // 窗口 = 其前最近 limit 条 = [u0, u2]，已到会话头。
    let p2 = page(2, Some(2)).await.unwrap().unwrap();
    assert_eq!(picker_page_contents(&p2), ["u0", "u2"]);
    assert_eq!(p2["hasMore"], false, "reached filtered session start: {p2}");
    assert_eq!(p2["oldestIndex"], 0);
    assert_eq!(p2["total"], 4);

    // 同一会话不带 role：raw 坐标不过滤（assistant 行照回，total=6）——
    // 两条路径坐标互不干扰（FTS 上下文窗口走这边）。
    let all = run(
        &ctx,
        "messages",
        Some(serde_json::json!({ "session_id": sid, "limit": 50 })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        picker_page_contents(&all),
        ["u0", "a1", "u2", "a3", "u4", "u5"]
    );
    assert_eq!(all["total"], 6);

    // 空 role/空白 role：回落不过滤形态。
    let blank = run(
        &ctx,
        "messages",
        Some(serde_json::json!({ "session_id": sid, "limit": 50, "role": "  " })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(blank["total"], 6);

    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// `sessions.messages`：页长钳 1..=200（误传巨型 limit 不把整个 jsonl 投影
/// 成一份载荷）、0 钳到 1、非法值（负数/小数/字符串）回落缺省 50。
#[tokio::test]
async fn history_picker_messages_limit_is_clamped() {
    let _home = crate::test_home::lock_home();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let sid = unique_sid("hplimit");
    let key = picker_key(&sid);
    for i in 0..205u32 {
        nemesis_agent::chat_log::append_chat_log(&key, "user", &format!("r{i}"));
    }
    let get = |limit: serde_json::Value| {
        run(
            &ctx,
            "messages",
            Some(serde_json::json!({ "session_id": sid, "limit": limit })),
        )
    };

    // 上界 200：205 行只回 200，游标落在 5。
    let out = get(serde_json::json!(1_000_000)).await.unwrap().unwrap();
    assert_eq!(out["messages"].as_array().unwrap().len(), 200);
    assert_eq!(out["oldestIndex"], 5);
    assert_eq!(out["hasMore"], true);
    assert_eq!(out["total"], 205);
    // 下界 1。
    let out = get(serde_json::json!(0)).await.unwrap().unwrap();
    assert_eq!(picker_page_contents(&out), ["r204"]);
    assert_eq!(out["oldestIndex"], 204);
    // 非法值回落缺省 50（不响亮报错：limit 是可选便利参数，缺省即合理）。
    for bad in [
        serde_json::json!(-1),
        serde_json::json!(1.5),
        serde_json::json!("10"),
        serde_json::json!(null),
    ] {
        let out = get(bad.clone()).await.unwrap().unwrap();
        assert_eq!(
            out["messages"].as_array().unwrap().len(),
            50,
            "limit {bad} must fall back to the default page size"
        );
    }

    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// `sessions.messages`：入参校验 + 不存在的会话（空载荷，不报错——新会话
/// 打开浮层的常态）。
#[tokio::test]
async fn history_picker_messages_input_guards_and_missing_session() {
    let _home = crate::test_home::lock_home();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    // session_id 缺/非串 → 同一 bail（path 访问之前）。
    for bad in [
        None,
        Some(serde_json::json!({})),
        Some(serde_json::json!({ "session_id": 7 })),
        Some(serde_json::json!({ "session_id": null })),
    ] {
        let err = run(&ctx, "messages", bad.clone()).await.unwrap_err();
        assert_eq!(err, "missing session_id", "input {bad:?}");
    }

    // 不存在的会话：total 0 / 空数组 / hasMore=false / 游标 0。
    let sid = unique_sid("hpmissing");
    let out = run(
        &ctx,
        "messages",
        Some(serde_json::json!({ "session_id": sid, "limit": 50 })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        out,
        serde_json::json!({
            "session_id": sid, "messages": [], "total": 0, "hasMore": false, "oldestIndex": 0
        })
    );

    // before_index 非法值（负数/字符串/小数）= 视为缺省（首页），不报错。
    let sid = unique_sid("hpbi");
    let key = picker_key(&sid);
    nemesis_agent::chat_log::append_chat_log(&key, "user", "only row");
    for bad in [
        serde_json::json!(-3),
        serde_json::json!("9"),
        serde_json::json!(2.5),
        serde_json::json!(null),
    ] {
        let out = run(
            &ctx,
            "messages",
            Some(serde_json::json!({ "session_id": sid, "before_index": bad.clone() })),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            picker_page_contents(&out),
            ["only row"],
            "before_index {bad} must be ignored"
        );
    }
    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// `sessions.messages`：撕裂行（崩溃劈中多字节字符的截断尾）只损失自身
/// ——仍占 raw 行号坐标（total 计入、页内少一条），游标链照常闭合；空白行
/// 不占行号。坐标系契约 = `history_search` 命中 `seq` 的同一坐标系。
#[tokio::test]
async fn history_picker_messages_torn_row_is_isolated_and_coordinates_hold() {
    let _home = crate::test_home::lock_home();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let sid = unique_sid("hptorn");
    let key = picker_key(&sid);

    nemesis_agent::chat_log::append_chat_log(&key, "user", "row zero");
    // 夹具：前后各一个空行 + 非法 UTF-8 的截断 JSON 行（直写真实记录文件）。
    {
        use std::io::Write as _;
        let path = picker_record_path(&key);
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
        f.write_all(b"\n{\"role\":\"user\",\"content\":\"torn tail zanzibar \xe6\x92\n\n")
            .unwrap();
    }
    nemesis_agent::chat_log::append_chat_log(&key, "user", "row after torn");

    let get = |limit: u64, before: Option<u64>| {
        let mut d = serde_json::json!({ "session_id": sid, "limit": limit });
        if let Some(b) = before {
            d["before_index"] = serde_json::json!(b);
        }
        run(&ctx, "messages", Some(d))
    };

    // total 计入撕裂行（raw 行号 1）；空白行不计。
    let out = get(50, None).await.unwrap().unwrap();
    assert_eq!(out["total"], 3);
    assert_eq!(picker_page_contents(&out), ["row zero", "row after torn"]);
    assert_eq!(out["hasMore"], false);
    assert_eq!(out["oldestIndex"], 0);

    // 窗口恰只含撕裂行：空页，但游标/hasMore 照常（未到会话开头）。
    let torn_only = get(1, Some(2)).await.unwrap().unwrap();
    assert_eq!(torn_only["messages"], serde_json::json!([]));
    assert_eq!(torn_only["hasMore"], true);
    assert_eq!(torn_only["oldestIndex"], 1);
    // 撕裂行两侧各自可取。
    let before = get(1, Some(1)).await.unwrap().unwrap();
    assert_eq!(picker_page_contents(&before), ["row zero"]);
    assert_eq!(before["hasMore"], false);
    let after = get(1, Some(3)).await.unwrap().unwrap();
    assert_eq!(picker_page_contents(&after), ["row after torn"]);
    assert_eq!(after["oldestIndex"], 2);
    assert_eq!(after["hasMore"], true);

    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// `sessions.history_search`：入参校验在 path/索引访问之前；history-search
/// 关的构建对合法入参诚实报「未编译」（不冒充无结果）。
#[tokio::test]
async fn history_picker_history_search_input_guards() {
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);

    // session_id 缺/非串 → "missing session_id"。
    for bad in [
        None,
        Some(serde_json::json!({})),
        Some(serde_json::json!({ "query": "x" })),
        Some(serde_json::json!({ "session_id": 7, "query": "x" })),
    ] {
        let err = run(&ctx, "history_search", bad.clone()).await.unwrap_err();
        assert_eq!(err, "missing session_id", "input {bad:?}");
    }
    // query 缺/空/纯空白/非串 → "query must not be empty"。
    for bad in [
        serde_json::json!(null),
        serde_json::json!(""),
        serde_json::json!("   \t "),
        serde_json::json!(12),
        serde_json::json!(["a"]),
    ] {
        let err = run(
            &ctx,
            "history_search",
            Some(serde_json::json!({ "session_id": "s1", "query": bad.clone() })),
        )
        .await
        .unwrap_err();
        assert_eq!(err, "query must not be empty", "query {bad:?}");
    }

    #[cfg(not(feature = "history-search"))]
    {
        let err = run(
            &ctx,
            "history_search",
            Some(serde_json::json!({ "session_id": "s1", "query": "needle" })),
        )
        .await
        .unwrap_err();
        assert!(err.contains("未编译"), "got: {err}");
        assert!(err.contains("history-search"), "got: {err}");
    }

    // history-search 开：合法入参走真检索。不存在的会话恒空——对索引状态
    // 不可失败（有状态命中断言住 tests/history_search_e2e.rs）；回显 query
    // （trim 后）与 limit（钳 1..=100 / 缺省）。
    #[cfg(feature = "history-search")]
    {
        let _home = crate::test_home::lock_home();
        let sid = unique_sid("hpsrch");
        let search = |query: &str, limit: Option<u64>| {
            let mut d = serde_json::json!({ "session_id": sid, "query": query });
            if let Some(l) = limit {
                d["limit"] = serde_json::json!(l);
            }
            run(&ctx, "history_search", Some(d))
        };
        let out = search("  needle phrase  ", Some(0)).await.unwrap().unwrap();
        assert_eq!(
            out,
            serde_json::json!({
                "session_id": sid, "hits": [], "count": 0,
                "query": "needle phrase", "limit": 1,
            })
        );
        let out = search("needle", Some(1_000_000)).await.unwrap().unwrap();
        assert_eq!(out["limit"], 100);
        let out = search("needle", None).await.unwrap().unwrap();
        assert_eq!(out["limit"], 30);
    }
}
