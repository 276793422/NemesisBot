//! share.rs 测试 —— 分享存储 roundtrip / 撤销 / 白名单投影 / HTTP 三态。
//!
//! 白名单投影是安全命门：images 只透数量、file_changes/checkpoint_turn/
//! cron_* 全丢弃、非 user/assistant 行跳过 —— 每条都有断言钉住。
//!
//! 隔离（家规，同 fork_route_tests.rs）：chat_log 走全局 default path
//! manager，测试用 nanos 唯一 session key + delete_chat_log 清理；分享
//! 存储走独立 tempdir workspace，不碰全局态。

use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

// env 测试竞争锁惯例：起并入全 crate 共享的
// `test_home::HOME_RACE_LOCK`（HTTP 测试经全局 chat_log 单例，与重定向
// home 的模块互相踩会偶发 count 0——模块内私有锁挡不住跨模块窗口）。

fn temp_workspace() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

fn nanos_sid() -> String {
    format!(
        "share{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// 种一个 sessions.list 可见的最小会话（平面位 chat_log 一行；scan 的
/// id = 文件名 stem）。BUG-20261214-005 起 create_share 有存在性闸，
/// 所有 create 臂的 fixture 会话必须先种。
fn seed_session(ws: &std::path::Path, sid: &str) {
    let dir = ws.join("logs").join("session_logs");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("agent_main_session_{sid}.jsonl")),
        "{\"role\":\"user\",\"content\":\"seed\",\"timestamp\":\"t\"}\n",
    )
    .unwrap();
}

fn make_state(ws: &str) -> Arc<AppState> {
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.to_string()),
        home: Some(ws.to_string()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(crate::events::EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(crate::session::SessionManager::with_default_timeout()),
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
        // AppState 双声明字段（workflow-gated 真 / Arc<> stub）——按
        // feature 组合构造，保证 --no-default-features 也编译。
        #[cfg(feature = "workflow")]
        chat_secret_store: Arc::new(nemesis_workflow::chat_secrets::ChatSecretStore::in_memory()),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: Arc::new(()),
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

#[test]
fn test_create_and_resolve_roundtrip() {
    let _g = crate::test_home::lock_home();
    let ws = temp_workspace();
    seed_session(ws.path(), "abc123");
    let entry = create_share(ws.path().to_str().unwrap(), "abc123").unwrap();
    assert_eq!(entry.session_id, "abc123");
    assert!(!entry.revoked);
    // token = 32 hex（uuid simple）
    assert_eq!(entry.token.len(), 32);
    assert!(entry.token.chars().all(|c| c.is_ascii_hexdigit()));

    let resolved = resolve_share(ws.path().to_str().unwrap(), &entry.token).unwrap();
    assert_eq!(resolved, entry);
}

#[test]
fn test_wrong_token_share_not_resolvable_nor_revocable() {
    // 恒时比较收敛（verify_token 单源）后的行为面回归锁：错 token 既解析
    // 不到也撤不掉；截断形态同样拒（长度不等短路 + 恒时折叠语义不变）。
    let _g = crate::test_home::lock_home();
    let ws = temp_workspace();
    let p = ws.path().to_str().unwrap();
    seed_session(ws.path(), "s1");
    let e = create_share(p, "s1").unwrap();
    assert!(
        resolve_share(p, &"0".repeat(32)).is_none(),
        "错 token 必须解析不到"
    );
    assert!(
        resolve_share(p, &e.token[..31]).is_none(),
        "截断 token 必须解析不到"
    );
    assert!(
        !revoke_share(p, &"0".repeat(32)).unwrap(),
        "错 token 撤销必须 false"
    );
}

#[test]
fn test_empty_token_registry_entry_never_grants_anything() {
    // BUG-20261203-028 回归锁：盘上空 token 条目（手编/损坏直写，绕过
    // create_share——威胁模型同 BUG-20261124-010 直接构造规则）+
    // verify_token 空 expected 恒真语义 → 任意 token 万能通行（公开端点
    // 漏全量会话历史 + 万能撤销）。两处匹配点都必须前置空闸；正常条目
    // 行为不变。
    let _g = crate::test_home::lock_home();
    let ws = temp_workspace();
    let p = ws.path().to_str().unwrap();
    let dir = std::path::Path::new(p).join("data");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("session_shares.json"),
        r#"{"shares":[{"token":"","session_id":"s_empty","created_at":"2026-01-01T00:00:00Z","revoked":false}]}"#,
    )
    .unwrap();
    assert!(
        resolve_share(p, "attacker-guess").is_none(),
        "空 token 条目不得被任意 token 解析到"
    );
    assert!(resolve_share(p, "").is_none(), "空 token 请求同样不得命中");
    assert!(
        !revoke_share(p, "attacker-guess").unwrap(),
        "空 token 条目不得被任意 token 撤销"
    );
    // 正常条目行为不变：create 后照常解析、照常撤销。
    seed_session(ws.path(), "s_ok");
    let e = create_share(p, "s_ok").unwrap();
    let resolved = resolve_share(p, &e.token).unwrap();
    assert_eq!(resolved.session_id, "s_ok");
    assert!(revoke_share(p, &e.token).unwrap());
    assert!(resolve_share(p, &e.token).is_none());
}

#[test]
fn test_create_is_idempotent_per_session() {
    let _g = crate::test_home::lock_home();
    let ws = temp_workspace();
    let p = ws.path().to_str().unwrap();
    seed_session(ws.path(), "s1");
    let a = create_share(p, "s1").unwrap();
    let b = create_share(p, "s1").unwrap();
    assert_eq!(a, b, "同会话重复创建应复用现有 token");
    assert_eq!(list_shares(p).len(), 1);
}

#[test]
fn test_revoked_share_not_resolvable_and_not_reused() {
    let _g = crate::test_home::lock_home();
    let ws = temp_workspace();
    let p = ws.path().to_str().unwrap();
    seed_session(ws.path(), "s1");
    let e = create_share(p, "s1").unwrap();
    assert!(revoke_share(p, &e.token).unwrap());
    assert!(resolve_share(p, &e.token).is_none(), "撤销后必须解析不到");
    // 重新创建 → 新 token（撤销即作废，不复用）
    let e2 = create_share(p, "s1").unwrap();
    assert_ne!(e.token, e2.token);
    assert_eq!(list_shares(p).len(), 2);
    // 未知 token 撤销 → false
    assert!(!revoke_share(p, "nonexistent").unwrap());
}

#[test]
fn test_create_sanitizes_session_id_no_path_traversal() {
    // 安全回归：sid 拼进 read_chat_log 的文件路径
    // （log_path 只替换 `:`），含分隔符的裸 sid 可路径穿越读任意 jsonl。
    // create_share 必须就地消毒（与 sessions export/rewind 臂同源）。
    let _g = crate::test_home::lock_home();
    let ws = temp_workspace();
    let p = ws.path().to_str().unwrap();

    // 显式期望（sanitize 白名单 = [alnum - _]，其余一律 `_`）：
    // `../../evil` = 6 个非白名单字符 + evil → `______evil`。
    seed_session(ws.path(), "______evil");
    let e = create_share(p, "../../evil").unwrap();
    assert_eq!(e.session_id, "______evil");
    // `a/b/c` → `a_b_c`；同形输入幂等复用同一条记录。
    seed_session(ws.path(), "a_b_c");
    let a = create_share(p, "a/b/c").unwrap();
    assert_eq!(a.session_id, "a_b_c");
    let b = create_share(p, "a_b_c").unwrap();
    assert_eq!(a, b, "消毒应让恶意输入与手工合法输入收敛到同一条");
}

#[test]
fn test_projection_whitelist_only() {
    let rows = vec![
        serde_json::json!({
            "role": "user", "content": "帮我看看", "timestamp": "2026-09-07T10:00:00Z",
            "images": [{"path": "C:/secret/local/pic.png"}]
        }),
        serde_json::json!({
            "role": "assistant", "content": "好的", "timestamp": "2026-09-07T10:00:05Z",
            "model": "test/testai-1.1",
            "file_changes": [{"path": "C:/workspace/src/main.rs", "kind": "Edit"}],
            "checkpoint_turn": 3, "cron_job_id": "j1", "cron_job_name": "daily"
        }),
        serde_json::json!({"role": "tool", "content": "tool output", "timestamp": "t"}),
        serde_json::json!({"role": "error", "content": "boom", "timestamp": "t"}),
    ];
    let out = project_messages(&rows);
    assert_eq!(out.len(), 2, "tool/error 行必须跳过");
    let user = &out[0];
    assert_eq!(user["role"], "user");
    assert_eq!(user["content"], "帮我看看");
    assert_eq!(user["image_count"], 1, "images 只透数量");
    let s = user.to_string();
    assert!(
        !s.contains("pic.png"),
        "图片本地路径绝不能出现在投影里: {s}"
    );
    assert!(!s.contains("C:"), "绝对路径泄漏");

    let asst = &out[1];
    let s = asst.to_string();
    assert_eq!(asst["model"], "test/testai-1.1");
    assert!(!s.contains("main.rs"), "file_changes 路径泄漏");
    assert!(!s.contains("file_changes"));
    assert!(!s.contains("checkpoint_turn"));
    assert!(!s.contains("cron_job"));
}

#[test]
fn test_projection_empty_and_no_model() {
    let rows = vec![
        serde_json::json!({"role": "assistant", "content": "无 model 字段", "timestamp": "t"}),
        serde_json::json!({"role": "user", "content": "空 images", "timestamp": "t", "images": []}),
    ];
    let out = project_messages(&rows);
    assert_eq!(out.len(), 2);
    assert!(out[0].get("model").is_none());
    assert!(out[0].get("image_count").is_none());
    assert!(
        out[1].get("image_count").is_none(),
        "空 images 不该写 image_count"
    );
    // 投影是纯函数：rows 为空 → 空
    assert!(project_messages(&[]).is_empty());
}

// HTTP handler 三态（unknown / 会话已删 / live 视图 + 撤销后 404）---

async fn call_share(
    state: Arc<AppState>,
    token: &str,
) -> Result<serde_json::Value, (axum::http::StatusCode, serde_json::Value)> {
    let res = handle_api_share(
        axum::extract::Path(token.to_string()),
        axum::extract::State(state),
    )
    .await;
    match res {
        Ok(axum::Json(v)) => Ok(v),
        Err((status, axum::Json(v))) => Err((status, v)),
    }
}

#[tokio::test]
async fn test_http_share_unknown_token_404() {
    let _g = crate::test_home::lock_home();
    let ws = temp_workspace();
    let state = make_state(ws.path().to_str().unwrap());
    let (status, body) = call_share(state, "deadbeef").await.unwrap_err();
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
    assert!(body["error"].as_str().unwrap().contains("分享"));
}

#[tokio::test]
async fn test_http_share_session_deleted_404() {
    let _g = crate::test_home::lock_home();
    let ws = temp_workspace();
    let p = ws.path().to_str().unwrap();
    let state = make_state(p);
    // BUG-20261214-005 起 create 需会话在场：先种再建，再删 jsonl 模拟
    // 「分享后会话被删」——GET 走 read_chat_log 空 → 404（语义不变）。
    seed_session(ws.path(), "ghost");
    let e = create_share(p, "ghost").unwrap();
    std::fs::remove_file(
        ws.path()
            .join("logs")
            .join("session_logs")
            .join("agent_main_session_ghost.jsonl"),
    )
    .unwrap();
    let (status, body) = call_share(state, &e.token).await.unwrap_err();
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);
    let msg = body["error"].as_str().unwrap();
    assert!(msg.contains("不存在") || msg.contains("为空"), "got: {msg}");
}

#[tokio::test]
async fn test_http_share_live_view_whitelisted_then_revoke_404() {
    let _g = crate::test_home::lock_home();
    let ws = temp_workspace();
    let p = ws.path().to_str().unwrap();
    let sid = nanos_sid();
    let key = format!("agent:main:session:{sid}");
    nemesis_agent::chat_log::append_chat_log(&key, "user", "你好");
    nemesis_agent::chat_log::append_chat_log_with_model(
        &key,
        "assistant",
        "你好！有什么可以帮你？",
        Some("test/testai-1.1"),
    );

    // scan 判据读 ws 参数侧：平面位 jsonl 种到 ws（chat_log 行在单例家，读面照旧）。
    seed_session(ws.path(), &sid);
    let state = make_state(p);
    let e = create_share(p, &sid).unwrap();
    let body = call_share(state.clone(), &e.token).await.unwrap();
    assert_eq!(body["view"], "live");
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2, "tool/system 行不透出");
    assert_eq!(msgs[0]["role"], "user");
    assert_eq!(msgs[1]["content"], "你好！有什么可以帮你？");
    assert_eq!(msgs[1]["model"], "test/testai-1.1");

    // 撤销后同一 token → 404
    revoke_share(p, &e.token).unwrap();
    let (status, _) = call_share(state, &e.token).await.unwrap_err();
    assert_eq!(status, axum::http::StatusCode::NOT_FOUND);

    nemesis_agent::chat_log::delete_chat_log(&key);
}

// 写串行锁并发回归钉（横扫四期）：SHARE_LOCK 罩 load→改→save，
// create∥create 并发互不丢记录（锁缺席时各持旧快照互写覆盖，N 里只剩 1）。

#[test]
fn test_concurrent_creates_all_survive() {
    let _g = crate::test_home::lock_home();
    let ws = temp_workspace();
    let p = ws.path().to_str().unwrap();

    let concur_sids: Vec<String> = (0..8).map(|i| format!("{}c{i}", nanos_sid())).collect();
    for sid in &concur_sids {
        seed_session(ws.path(), sid);
    }
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let p = p.to_string();
                let sid = concur_sids[i].clone();
                s.spawn(move || create_share(&p, &sid).map(|e| e.token))
            })
            .collect();
        let mut tokens = Vec::new();
        for h in handles {
            tokens.push(h.join().unwrap().expect("create ok"));
        }
        // 8 个并发 create 的 token 全部存活（丢更新形态下会互相冲掉）。
        let shares = load_shares(p);
        for t in &tokens {
            assert!(
                shares.iter().any(|s| &s.token == t),
                "并发 create 丢失 token {t}"
            );
        }
        assert_eq!(shares.len(), 8);
    });
}

#[test]
fn test_concurrent_create_and_revoke_no_loss() {
    let _g = crate::test_home::lock_home();
    let ws = temp_workspace();
    let p = ws.path().to_str().unwrap();

    // 种 2 条（将被并发撤销）；并发臂再 create 2 个**全新 sid**——绕开
    // create 对已撤销会话「不复用、重建新 token」的幂等分支（那条路径
    // 与 revoke 的先后次序不定，终态总数不可精确断言）。全新 sid 无
    // 复用歧义：无锁时 revoke 写回旧快照会抹掉并发新建，create 写回
    // 旧快照会抹掉撤销标记。
    let revoke_sids: Vec<String> = (0..2).map(|_| nanos_sid()).collect();
    let create_sids: Vec<String> = (0..2).map(|_| nanos_sid()).collect();
    for sid in revoke_sids.iter().chain(create_sids.iter()) {
        seed_session(ws.path(), sid);
    }
    let revoke_tokens: Vec<String> = revoke_sids
        .iter()
        .map(|sid| create_share(p, sid).unwrap().token)
        .collect();

    std::thread::scope(|s| {
        for t in &revoke_tokens {
            let p = p.to_string();
            let t = t.clone();
            s.spawn(move || revoke_share(&p, &t).unwrap());
        }
        for sid in &create_sids {
            let p = p.to_string();
            let sid = sid.clone();
            s.spawn(move || create_share(&p, &sid).unwrap());
        }
    });

    let shares = load_shares(p);
    assert_eq!(
        shares.len(),
        4,
        "并发 revoke ∥ create 后 4 条全在（实际 {}）",
        shares.len()
    );
    let revoked = shares.iter().filter(|s| s.revoked).count();
    assert_eq!(revoked, 2, "两条撤销标记保留（实际 {revoked}）");
    // 两条新建（未撤销、sid 匹配）都存活。
    for sid in &create_sids {
        assert!(
            shares.iter().any(|s| !s.revoked && &s.session_id == sid),
            "并发 revoke 写回不得抹掉新建分享（sid={sid}）"
        );
    }
}

// ===== 回归锁：损坏注册表装载 loud + 恢复语义 =====

/// 日志捕获 sink（39 同形态）。DefaultGuard 必须由测试体
/// 持有——关在 setup 内会随 setup 返回卸载 thread-local subscriber，
/// 之后的 emit 全部丢失（教训）。
#[derive(Clone)]
struct WarnSink40(std::sync::Arc<std::sync::Mutex<String>>);

impl std::io::Write for WarnSink40 {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().push_str(&String::from_utf8_lossy(b));
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// session_shares.json 损坏（如断电零长度/半截 JSON）时，
/// 装载必须 loud 留痕（静默返空会被下次保存整体覆盖 = 全部分享链接无声
/// 死亡），且恢复语义保持：按空注册表继续后 create/resolve 照常工作。
#[test]
fn test_corrupted_registry_load_warns_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().to_string_lossy().to_string();
    std::fs::create_dir_all(dir.path().join("data")).unwrap();
    std::fs::write(dir.path().join("data/session_shares.json"), "{torn").unwrap();
    let buf = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::WARN)
            .with_writer({
                let buf = buf.clone();
                move || WarnSink40(buf.clone())
            })
            .finish(),
    );
    // 损坏装载：返回空 + loud。
    assert!(super::list_shares(&ws).is_empty());
    // 恢复语义：create/resolve 照常工作（写路径会用新表覆盖盘上残留）。
    seed_session(dir.path(), "sess_a");
    let entry = super::create_share(&ws, "sess_a").unwrap();
    assert_eq!(
        super::resolve_share(&ws, &entry.token).map(|s| s.session_id),
        Some("sess_a".to_string())
    );
    let log = buf.lock().unwrap();
    assert!(
        log.contains("解析失败"),
        "必须 loud 警告解析失败，实际日志：{log}"
    );
    assert!(
        log.contains("按空注册表继续"),
        "警告必须说明按空注册表继续（覆盖风险），实际日志：{log}"
    );
    drop(guard);
}

/// BUG-20261214-005：create_share 对不存在的会话必须响亮拒绝（此前盲发
/// token——幽灵条目入册 + 污染 share_list；对照 revoke 幽灵 token 本就
/// 诚实报错）。已删 jsonl 的死条目不再复用（复用臂在存在性闸之后）。
#[test]
fn test_create_share_nonexistent_session_bails() {
    let _g = crate::test_home::lock_home();
    let ws = temp_workspace();
    let p = ws.path().to_str().unwrap();
    let err = create_share(p, "nope-not-real").expect_err("不存在会话必须 bail");
    assert!(err.contains("nope-not-real"), "错误须含 sid: {err}");
    assert!(list_shares(p).is_empty(), "幽灵条目不得入册");
}
