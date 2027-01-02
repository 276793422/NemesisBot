//! logs.history_search e2e — ISOLATED test binary（对齐 nemesis-agent 侧
//! `tests/history_search_fts.rs` 的隔离模式）。
//!
//! WHY not in-lib (`handlers/logs/history_tests.rs`)：`default_path_manager()`
//! 是进程级 OnceLock 单例，home 由进程内首解析烤定——本 crate lib 测试二进制
//! 三千余个兄弟测试必然先烤掉 home（真实全局 `~/.nemesisbot`），库内任何
//! 重定向都来不及。且 nextest 每测试独立进程，进程内 IDX_LOCK /
//! HOME_RACE_LOCK 全部失效，e2e 与所有 chat_log 追加测试的 append-hook
//! 并发争抢真实全局 `history_index.db`（BUSY 让 reindex/插入静默失败），
//! 3×200ms 重试窗口在满载机器上必漏（2026-10-10：本地全量 nextest
//! `test_history_search_finds_appended_message_e2e` 假红，单测必绿；
//! cargo test 二进制串行掩盖至今）。
//!
//! 本二进制只含本家族：进程首解析前把 `NEMESISBOT_HOME` 钉进一次性
//! tempdir —— 私有 session_logs + 私有 history_index.db，无跨进程争抢、
//! 无跨 run 幽灵行，重试循环随之退役（私有 home 里没有第二个写者）。
//! 不要移回 lib tests——兄弟测试先烤单例 = 隔离即刻丢失（同款告诫见
//! nemesis-agent/tests/history_search_fts.rs 头注）。输入校验 / reindex
//! 计数这类不依赖索引内容的测试仍留在 lib（对竞争不可失败）。
//!
//! history-search 关 = FTS 模块整体退出编译（诚实报「未编译」），本 e2e
//! 无被测物——文件级门随 feature 进出（缺门 2026-10-17：crate 本地
//! 无 feature 跑必红，workspace 全量 feature 统一掩盖）。
#![cfg(feature = "history-search")]

use nemesis_web::api_handlers::AppState;
use nemesis_web::events::EventHub;
use nemesis_web::handlers::logs::LogsHandler;
use nemesis_web::handlers::sessions::SessionsHandler;
use nemesis_web::session::AuthMethod;
use nemesis_web::session::SessionManager;
use nemesis_web::ws_router::{ModuleHandler, RequestContext};
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

/// Per-process isolated home（created+set exactly once，before this process
/// resolves any path）。`resolve_home_dir()` joins `.nemesisbot` onto the env
/// value, so the actual home is `<tempdir>/.nemesisbot`.
fn isolated_home() -> &'static std::path::Path {
    static HOME: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!(
            "nb_web_fts_home_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // SAFETY: 测试进程此刻单线程（无其他线程在解析路径），env 写入先于
        // 单例首解析；随后立即烤单例，把本进程全部 chat_log / history_search
        // 落盘钉进 tempdir。
        unsafe { std::env::set_var("NEMESISBOT_HOME", &dir) };
        let _ = nemesis_path::default_path_manager();
        dir
    })
    .as_path()
}

fn make_ctx(dir: &tempfile::TempDir) -> RequestContext {
    let ws = dir.path().to_string_lossy().to_string();
    let state = std::sync::Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: std::sync::Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.clone()),
        home: Some(ws.clone()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: std::sync::Arc::new(parking_lot::Mutex::new("test-model".to_string())),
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
        // AppState dual-declares these two fields (workflow-gated real /
        // `Arc<>` stub — api_handlers.rs)；同 lib 侧 make_ctx 的双臂处理。
        #[cfg(feature = "workflow")]
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: std::sync::Arc::new(
            nemesis_web::handlers::workflow::WebhookRateLimiter::new(),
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
        session_id: "test-session".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: AuthMethod::default(),
    }
}

fn unique_marker(prefix: &str) -> String {
    format!(
        "zzq{}{}",
        prefix,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// End-to-end through the WSAPI handler: append via chat_log, search through
/// `LogsHandler::handle_cmd`（reindex-before-search 装配的受测行为），assert
/// the hit carries the file-stem session_key that `logs.session_detail`
/// expects。私有 home 下没有第二个写者——首查即命中，无需重试。
#[tokio::test]
async fn test_history_search_finds_appended_message_e2e() {
    let _home = isolated_home();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let h = LogsHandler;

    let marker = unique_marker("marker");
    let key = format!("test:hsearch:{}", marker);
    nemesis_agent::chat_log::delete_chat_log(&key);
    nemesis_agent::chat_log::append_chat_log(&key, "user", &format!("please locate {marker} now"));

    // The handler reindexes (mtime-incremental) before searching, so the
    // freshly appended line is findable on the first call — deterministically
    // here: the private home has no concurrent writer, so the reindex cannot
    // hit SQLITE_BUSY（旧 lib 版本的 3×200ms 重试循环只服务那个竞争面）。
    let stem = key.replace(':', "_");
    let out = h
        .handle_cmd(
            "history_search",
            Some(serde_json::json!({"query": marker, "limit": 20})),
            &ctx,
        )
        .await
        .unwrap()
        .expect("search returns a payload");
    let hits = out
        .get("hits")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    assert!(
        !hits.is_empty(),
        "marker {marker} must be findable via logs.history_search: {out}"
    );

    // Hit shape: stem session_key (== what session_detail expects), role,
    // snippet around the match, plus envelope fields.
    let hit = hits
        .iter()
        .find(|hit| hit.get("session_key").and_then(|s| s.as_str()) == Some(stem.as_str()))
        .unwrap_or_else(|| panic!("our stem {stem} missing from hits: {hits:?}"));
    assert_eq!(
        hit.get("role").and_then(|r| r.as_str()),
        Some("user"),
        "hit role: {hit}"
    );
    let snippet = hit.get("snippet").and_then(|s| s.as_str()).unwrap_or("");
    assert!(snippet.contains(&marker), "snippet: {snippet}");
    // No cross-session leak: every hit's session_key must be our stem or at
    // least contain the unique marker (unique per run, so only ours).
    for other in &hits {
        let sk = other
            .get("session_key")
            .and_then(|s| s.as_str())
            .unwrap_or("");
        assert!(
            sk.contains(&marker),
            "foreign session leaked in: {sk} (marker {marker})"
        );
    }

    // limit=1 caps the result count.
    let out = h
        .handle_cmd(
            "history_search",
            Some(serde_json::json!({"query": marker, "limit": 1})),
            &ctx,
        )
        .await
        .unwrap()
        .expect("search returns a payload");
    let capped = out.get("hits").and_then(|v| v.as_array()).map(|a| a.len());
    assert_eq!(capped, Some(1), "limit=1 must cap hits: {out}");
    assert_eq!(
        out.get("query").and_then(|q| q.as_str()),
        Some(marker.as_str())
    );

    // Unknown subcommand still errors.
    let err = h.handle_cmd("history_nope", None, &ctx).await.unwrap_err();
    assert!(err.contains("unknown command"), "got: {err}");

    nemesis_agent::chat_log::delete_chat_log(&key);
}

/// 会话键推导与 `sessions.rs` handler 同式（`WEB_SESSION_KEY_PREFIX +
/// sanitize_session_id`）。
fn picker_key(sid: &str) -> String {
    format!(
        "{}{}",
        nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX,
        nemesis_agent::session::SessionStore::sanitize_session_id(sid)
    )
}

/// `sessions.history_search` → `sessions.messages{before_index: seq + 1}`
/// 往返 e2e（2027-01-02 历史消息选择器）。
///
/// 钉住的契约：
/// - **会话过滤在内核**（`search_in_session`：`AND session_key = ?`）——另一
///   会话里同样含关键词的行不串进来（索引 session_key 恒为 stem，单 stem
///   过滤即精确）；
/// - **坐标系一致**：命中 `seq` 与 `messages` 的 `before_index` 同为 jsonl
///   raw 行号，`before_index = seq + 1, limit = 1` 恒取回**同一行**（content
///   与 ts 逐字相等），`oldestIndex` 回显该 seq；
/// - **fresh-first**：首搜之后追加的行，不经手工 reindex 再搜即命中；
/// - 命中载荷形状 `{seq, role, ts, snippet}` + 信封回显（query trim 后 /
///   limit 钳 1..=100）；role 不筛（system 注记行可被检索到——展示语义归
///   前端）。
#[tokio::test]
async fn sessions_history_search_scopes_to_session_and_round_trips_to_messages() {
    let _home = isolated_home();
    let dir = tempfile::tempdir().unwrap();
    let ctx = make_ctx(&dir);
    let h = SessionsHandler;

    let marker = unique_marker("scope");
    let s1 = format!("s1-{marker}");
    let s2 = format!("s2-{marker}");
    let k1 = picker_key(&s1);
    let k2 = picker_key(&s2);

    let search = |sid: &str, query: &str, limit: Option<u64>| {
        let mut d = serde_json::json!({ "session_id": sid, "query": query });
        if let Some(l) = limit {
            d["limit"] = serde_json::json!(l);
        }
        h.handle_cmd("history_search", Some(d), &ctx)
    };
    let messages = |sid: &str, limit: u64, before: Option<u64>| {
        let mut d = serde_json::json!({ "session_id": sid, "limit": limit });
        if let Some(b) = before {
            d["before_index"] = serde_json::json!(b);
        }
        h.handle_cmd("messages", Some(d), &ctx)
    };

    // k1：raw 行号 0..5 —— user / assistant / system 注记 / 无关 user /
    // steer 带图 user。每行内容互异，往返时按 seq 精确比对。
    let steer_imgs = ["C:/uploads/turn-a.png".to_string()];
    let expected: [(u64, &str, String); 5] = [
        (0, "user", format!("first question about {marker} alpha")),
        (1, "assistant", format!("answer mentioning {marker} beta")),
        (2, "system", format!("summary keeps {marker} gamma")),
        (3, "user", "unrelated text only".to_string()),
        (4, "user", format!("[steer] please refine {marker} delta")),
    ];
    nemesis_agent::chat_log::append_chat_log_meta(
        &k1,
        "user",
        &expected[0].2,
        &nemesis_agent::chat_log::ChatLogMeta {
            channel: Some("web"),
            ..Default::default()
        },
    );
    nemesis_agent::chat_log::append_chat_log_with_model(
        &k1,
        "assistant",
        &expected[1].2,
        Some("prov/m"),
    );
    nemesis_agent::chat_log::append_compaction_note(&k1, &expected[2].2);
    nemesis_agent::chat_log::append_chat_log(&k1, "user", &expected[3].2);
    nemesis_agent::chat_log::append_chat_log_meta(
        &k1,
        "user",
        &expected[4].2,
        &nemesis_agent::chat_log::ChatLogMeta {
            images: &steer_imgs,
            steer: true,
            channel: Some("web"),
            ..Default::default()
        },
    );
    // k2：同关键词的「别人家」行。
    nemesis_agent::chat_log::append_chat_log(&k2, "user", &format!("other session {marker} echo"));

    // 缺省 limit：4 个命中（0/1/2/4），seq 全部落在 k1 的行上。
    let out = search(&s1, &marker, None).await.unwrap().expect("payload");
    assert_eq!(out["session_id"], s1);
    assert_eq!(out["query"], marker);
    assert_eq!(out["limit"], 30);
    assert_eq!(out["count"], 4, "{out}");
    let hits = out["hits"].as_array().expect("hits array").clone();
    assert_eq!(hits.len(), 4, "{hits:?}");
    let mut seqs: Vec<u64> = hits.iter().map(|x| x["seq"].as_u64().unwrap()).collect();
    seqs.sort_unstable();
    assert_eq!(seqs, [0, 1, 2, 4], "k2 的同词行不得串入: {hits:?}");

    // 逐命中：形状 + 坐标往返（seq → before_index=seq+1, limit=1 恰取回该行）。
    for hit in &hits {
        let seq = hit["seq"].as_u64().unwrap();
        let (_, role, content) = expected
            .iter()
            .find(|(s, _, _)| *s == seq)
            .unwrap_or_else(|| panic!("unexpected seq {seq}"));
        assert_eq!(hit["role"], *role, "{hit}");
        let snippet = hit["snippet"].as_str().unwrap_or("");
        assert!(
            snippet.contains(&marker),
            "snippet must carry the match: {snippet}"
        );
        assert_eq!(
            hit.as_object().unwrap().keys().len(),
            4,
            "hit shape is exactly seq/role/ts/snippet: {hit}"
        );

        let page = messages(&s1, 1, Some(seq + 1))
            .await
            .unwrap()
            .expect("page");
        let rows = page["messages"].as_array().unwrap();
        assert_eq!(
            rows.len(),
            1,
            "seq {seq} must fetch exactly its own row: {page}"
        );
        assert_eq!(rows[0]["content"], *content, "seq {seq} round-trip: {page}");
        assert_eq!(rows[0]["role"], *role);
        assert_eq!(
            rows[0]["ts"], hit["ts"],
            "seq {seq} ts mismatch: hit {hit} row {page}"
        );
        assert_eq!(page["oldestIndex"], seq);
        assert_eq!(page["total"], 5);
        assert_eq!(page["hasMore"], seq > 0);
    }
    // steer 带图行：往返页里图片引用与 steer 标记照常投影（重发复刻的数据面）。
    let page = messages(&s1, 1, Some(5)).await.unwrap().unwrap();
    assert_eq!(
        page["messages"][0]["images"],
        serde_json::json!(["C:/uploads/turn-a.png"])
    );
    assert_eq!(page["messages"][0]["steer"], true);

    // 上下文窗口：命中 seq=4 取前 3 行 = 注记 / 无关 / 命中（命中行是窗口末行）。
    let ctx_page = messages(&s1, 3, Some(5)).await.unwrap().unwrap();
    let contents: Vec<&str> = ctx_page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["content"].as_str().unwrap())
        .collect();
    assert_eq!(
        contents,
        [
            expected[2].2.as_str(),
            expected[3].2.as_str(),
            expected[4].2.as_str()
        ]
    );
    assert_eq!(ctx_page["oldestIndex"], 2);

    // limit 钳：1 → 恰 1 条且是 k1 的行；0 → 钳到 1；巨值 → 钳到 100。
    let out = search(&s1, &marker, Some(1)).await.unwrap().unwrap();
    assert_eq!(out["count"], 1);
    let only = out["hits"][0]["seq"].as_u64().unwrap();
    assert!([0, 1, 2, 4].contains(&only), "{out}");
    assert_eq!(
        search(&s1, &marker, Some(0)).await.unwrap().unwrap()["limit"],
        1
    );
    assert_eq!(
        search(&s1, &marker, Some(10_000)).await.unwrap().unwrap()["limit"],
        100
    );

    // query trim 后回显，命中不变。
    let out = search(&s1, &format!("  {marker}  "), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["query"], marker);
    assert_eq!(out["count"], 4);

    // 无词：空命中数组 + count 0（不报错）。
    let out = search(&s1, &format!("zzq_nomatch_{marker}_nomatch"), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["hits"], serde_json::json!([]));
    assert_eq!(out["count"], 0);

    // fresh-first：首搜之后追加的行，再搜即命中（handler 查询前 reindex）。
    nemesis_agent::chat_log::append_chat_log(
        &k1,
        "user",
        &format!("freshly appended {marker} epsilon"),
    );
    let out = search(&s1, &marker, None).await.unwrap().unwrap();
    assert_eq!(
        out["count"], 5,
        "appended row must be searchable without manual reindex: {out}"
    );
    assert!(
        out["hits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["seq"] == 5),
        "{out}"
    );
    let page = messages(&s1, 1, Some(6)).await.unwrap().unwrap();
    assert_eq!(
        page["messages"][0]["content"],
        format!("freshly appended {marker} epsilon")
    );
    assert_eq!(page["total"], 6);

    // 另一会话：只见自己的行。
    let out = search(&s2, &marker, None).await.unwrap().unwrap();
    assert_eq!(out["count"], 1, "{out}");
    assert_eq!(out["hits"][0]["seq"], 0);
    let page = messages(&s2, 1, Some(1)).await.unwrap().unwrap();
    assert_eq!(
        page["messages"][0]["content"],
        format!("other session {marker} echo")
    );

    // 删除会话后：该会话检索恒空（索引行不残留）。
    nemesis_agent::chat_log::delete_chat_log(&k2);
    let out = search(&s2, &marker, None).await.unwrap().unwrap();
    assert_eq!(
        out["count"], 0,
        "deleted session must not yield hits: {out}"
    );

    // 未知子命令仍然报错（命令清单没有被新臂撑坏）。
    let err = h.handle_cmd("messages_nope", None, &ctx).await.unwrap_err();
    assert!(err.contains("unknown sessions cmd"), "got: {err}");

    nemesis_agent::chat_log::delete_chat_log(&k1);
}
