//! tiangong handler 测试——六命令契约 + 入参校验 + 错误透传。
//!
//! surface 槽是进程级 OnceLock：本测试二进制内所有用例共享同一只装一次
//! 的 `TestSurface` 桩（调用记录 Mutex 追加），各用例用独占 code_root
//! 标记过滤自己的调用，互不串扰。

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::RequestContext;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

// ── 共享桩（进程内单只，OnceLock 保护）─────────────────────────────────

struct TestSurface {
    calls: std::sync::Mutex<Vec<(String, String, String)>>, // (op, code_root, mode)
}

impl TestSurface {
    fn record(&self, op: &str, code_root: &str, mode: &str) {
        self.calls.lock().expect("calls lock").push((
            op.to_string(),
            code_root.to_string(),
            mode.to_string(),
        ));
    }

    fn calls_for(op: &str, code_root: &str) -> Vec<(String, String, String)> {
        test_surface()
            .calls
            .lock()
            .expect("calls lock")
            .iter()
            .filter(|(o, c, _)| o == op && c == code_root)
            .cloned()
            .collect()
    }
}

impl TiangongSurface for TestSurface {
    fn list(&self) -> Vec<serde_json::Value> {
        vec![
            serde_json::json!({
                "code_root": "C:\\proj-a",
                "info_root": "C:\\kb-a",
                "tiangong_load": "pointer",
                "version": 3,
                "status": "done",
                "phase": "idle",
                "files_done": 12,
                "files_gap": 1,
                "generated_at": "2026-12-03T10:00:00Z",
                "is_running": false,
            }),
            serde_json::json!({
                "code_root": "C:\\proj-b",
                "info_root": "C:\\kb-b",
                "tiangong_load": "full",
                "version": 0,
                "status": "idle",
                "phase": "idle",
                "files_done": 0,
                "files_gap": 0,
                "generated_at": null,
                "is_running": false,
            }),
        ]
    }

    fn generate(&self, code_root: &str, mode: &str) -> Result<(), String> {
        self.record("generate", code_root, mode);
        fail_if_err_marker(code_root)
    }

    fn resume(&self, code_root: &str) -> Result<(), String> {
        self.record("resume", code_root, "");
        fail_if_err_marker(code_root)
    }

    fn cancel(&self, code_root: &str) -> Result<(), String> {
        self.record("cancel", code_root, "");
        fail_if_err_marker(code_root)
    }

    fn status(&self, code_root: &str) -> Result<serde_json::Value, String> {
        fail_if_err_marker(code_root)?;
        Ok(serde_json::json!({
            "meta": {
                "version": 3,
                "status": "done",
                "phase": "idle",
            },
            "is_running": false,
        }))
    }

    fn history(&self, code_root: &str) -> Result<Vec<serde_json::Value>, String> {
        fail_if_err_marker(code_root)?;
        Ok(vec![serde_json::json!({
            "outcome": "done",
            "files_done": 12,
            "at_ms": 1764750000000i64,
        })])
    }

    fn backups(&self) -> Result<Vec<serde_json::Value>, String> {
        Ok(vec![
            serde_json::json!({
                "archive": "C__proj-a_v000001_20261204-153012.123.zip",
                "matched_code_root": "C:\\proj-a",
                "version": 1,
                "created_at": "20261204-153012.123",
                "size_bytes": 1024,
            }),
            serde_json::json!({
                "archive": "orphan_v000001_2026.zip",
                "matched_code_root": serde_json::Value::Null,
                "version": serde_json::Value::Null,
                "created_at": serde_json::Value::Null,
                "size_bytes": 8,
            }),
        ])
    }

    fn backup_restore(&self, code_root: &str, archive: &str) -> Result<(), String> {
        self.record("backup_restore", code_root, archive);
        fail_if_err_marker(code_root)
    }

    fn backup_delete(&self, archive: &str) -> Result<(), String> {
        self.record("backup_delete", "", archive);
        fail_if_err_marker(archive)
    }
}

/// `err:<原因>` 形态 = 桩按标记失败（错误透传用例）。
fn fail_if_err_marker(code_root: &str) -> Result<(), String> {
    if let Some(reason) = code_root.strip_prefix("err:") {
        Err(reason.to_string())
    } else {
        Ok(())
    }
}

fn test_surface() -> Arc<TestSurface> {
    static STUB: OnceLock<Arc<TestSurface>> = OnceLock::new();
    let stub = STUB
        .get_or_init(|| {
            Arc::new(TestSurface {
                calls: std::sync::Mutex::new(Vec::new()),
            })
        })
        .clone();
    // 槽首装（重复注入首者胜——与生产装配同语义）。
    install_tiangong_surface(stub.clone());
    stub
}

// ── ctx（AppState 全量字面量——与 l1_tests 同款双臂）────────────────────

fn make_ctx() -> RequestContext {
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some("C:\\ws".to_string()),
        home: Some("C:\\ws".to_string()),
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
        session_id: "ws-test-session".to_string(),
        chat_id: "chat-test".to_string(),
        workspace: Some("C:\\ws".to_string()),
        home: Some("C:\\ws".to_string()),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

async fn call(
    cmd: &str,
    data: Option<serde_json::Value>,
) -> Result<Option<serde_json::Value>, String> {
    let ctx = make_ctx();
    TiangongHandler.handle_cmd(cmd, data, &ctx).await
}

// ── 用例 ────────────────────────────────────────────────────────────────

#[tokio::test]
async fn six_commands_round_trip() {
    test_surface();

    // list：pairs 数组原样透传。
    let out = call("list", None).await.unwrap().unwrap();
    let pairs = out["pairs"].as_array().expect("pairs array");
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0]["code_root"], "C:\\proj-a");
    assert_eq!(pairs[0]["version"], 3);

    // generate：缺省 mode=full；显式 mode 透传。
    let out = call(
        "generate",
        Some(serde_json::json!({ "code_root": "C:\\proj-a" })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["started"], true);
    assert_eq!(out["mode"], "full");
    let out = call(
        "generate",
        Some(serde_json::json!({ "code_root": "C:\\proj-a", "mode": "incremental" })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["mode"], "incremental");
    let gen_calls = TestSurface::calls_for("generate", "C:\\proj-a");
    assert_eq!(gen_calls.len(), 2);
    assert_eq!(gen_calls[0].2, "full");
    assert_eq!(gen_calls[1].2, "incremental");

    // resume / cancel。
    let out = call(
        "resume",
        Some(serde_json::json!({ "code_root": "C:\\proj-a" })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["resumed"], true);
    let out = call(
        "cancel",
        Some(serde_json::json!({ "code_root": "C:\\proj-a" })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["cancelled"], true);
    assert_eq!(TestSurface::calls_for("resume", "C:\\proj-a").len(), 1);
    assert_eq!(TestSurface::calls_for("cancel", "C:\\proj-a").len(), 1);

    // status：信封 {meta, is_running} 原样透传。
    let out = call(
        "status",
        Some(serde_json::json!({ "code_root": "C:\\proj-a" })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["meta"]["version"], 3);
    assert_eq!(out["is_running"], false);

    // history：数组信封。
    let out = call(
        "history",
        Some(serde_json::json!({ "code_root": "C:\\proj-a" })),
    )
    .await
    .unwrap()
    .unwrap();
    let history = out["history"].as_array().expect("history array");
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["outcome"], "done");
}

#[tokio::test]
async fn generate_rejects_bad_input() {
    test_surface();
    // 缺 code_root。
    let err = call("generate", Some(serde_json::json!({})))
        .await
        .unwrap_err();
    assert!(err.contains("code_root"), "unexpected error: {err}");
    // 无载荷（handler 先拦 missing request data——同为诚实报错面）。
    let err = call("generate", None).await.unwrap_err();
    assert!(
        err.contains("missing request data"),
        "unexpected error: {err}"
    );
    // 空白 code_root。
    let err = call("generate", Some(serde_json::json!({ "code_root": "   " })))
        .await
        .unwrap_err();
    assert!(err.contains("code_root"), "unexpected error: {err}");
    // 非法 mode（不在 {full,incremental} 词表——handler 侧先拦，引擎侧仍有
    // 同源校验兜底）。
    let err = call(
        "generate",
        Some(serde_json::json!({ "code_root": "C:\\proj-x", "mode": "bogus" })),
    )
    .await
    .unwrap_err();
    assert!(err.contains("full"), "unexpected error: {err}");
    // 非法 mode 不产生引擎调用。
    assert!(
        TestSurface::calls_for("generate", "C:\\proj-x").is_empty(),
        "bogus mode must not reach engine"
    );
    // 其余命令缺 code_root 同样诚实报错。
    for cmd in ["resume", "cancel", "status", "history"] {
        let err = call(cmd, Some(serde_json::json!({}))).await.unwrap_err();
        assert!(err.contains("code_root"), "{cmd}: unexpected error: {err}");
    }
}

#[tokio::test]
async fn engine_error_passthrough() {
    test_surface();
    // 引擎 Err（含业务语义文案）原样透传给前端，不吞不包装。
    let err = call(
        "generate",
        Some(serde_json::json!({ "code_root": "err:已有生成任务在跑" })),
    )
    .await
    .unwrap_err();
    assert!(err.contains("已有生成任务在跑"), "unexpected error: {err}");
    let err = call(
        "status",
        Some(serde_json::json!({ "code_root": "err:尚未生成过知识库" })),
    )
    .await
    .unwrap_err();
    assert!(err.contains("尚未生成过知识库"), "unexpected error: {err}");
}

#[tokio::test]
async fn unknown_command_rejected() {
    test_surface();
    let err = call("frobnicate", None).await.unwrap_err();
    assert!(err.contains("unknown command"), "unexpected error: {err}");
}

#[tokio::test]
async fn backup_commands_round_trip() {
    test_surface();

    // backups：清单原样透传（含孤儿标记行）。
    let out = call("backups", None).await.unwrap().unwrap();
    let backups = out["backups"].as_array().expect("backups array");
    assert_eq!(backups.len(), 2);
    assert_eq!(backups[0]["matched_code_root"], "C:\\proj-a");
    assert!(backups[1]["matched_code_root"].is_null(), "孤儿标记透传");

    // backup_restore：archive 透传；缺 archive 诚实报错。
    let out = call(
        "backup_restore",
        Some(serde_json::json!({
            "code_root": "C:\\proj-a",
            "archive": "C__proj-a_v000001_20261204-153012.123.zip",
        })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["restored"], true);
    let calls = TestSurface::calls_for("backup_restore", "C:\\proj-a");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].2, "C__proj-a_v000001_20261204-153012.123.zip");
    let err = call(
        "backup_restore",
        Some(serde_json::json!({ "code_root": "C:\\proj-a" })),
    )
    .await
    .unwrap_err();
    assert!(err.contains("archive"), "缺 archive 应报错: {err}");

    // backup_delete：archive 透传；缺失报错。
    let out = call(
        "backup_delete",
        Some(serde_json::json!({ "archive": "orphan_v000001_2026.zip" })),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out["deleted"], true);
    let err = call("backup_delete", Some(serde_json::json!({})))
        .await
        .unwrap_err();
    assert!(err.contains("archive"), "缺 archive 应报错: {err}");
}

/// commands() 静态清单与模块名（L1 文档生成消费面）。
#[test]
fn commands_manifest() {
    let h = TiangongHandler;
    assert_eq!(h.module_name(), "tiangong");
    assert_eq!(
        h.commands(),
        &[
            "list",
            "generate",
            "resume",
            "cancel",
            "status",
            "history",
            "open_dir",
            "backups",
            "backup_restore",
            "backup_delete"
        ]
    );
    // 清单无重复。
    let mut seen = VecDeque::new();
    for c in h.commands() {
        assert!(!seen.contains(&c), "duplicate command: {c}");
        seen.push_back(c);
    }
}

// ── open_dir：目标解析纯函数（放行集合 = 已知配对根；spawn 臂不测——
//    与 projects.open_dir 同款纪律：解析测死、打开是薄胶水）。
//    resolve 含 is_dir 闸（explorer 对不存在路径静默回落开「文档」，
//    必须入口拦）——命中类断言一律用 tempdir 真目录，虚构路径会撞
//    「目录不存在」假红。────────────────────────────────────────────

#[test]
fn open_dir_resolves_known_pair_roots() {
    let tmp_a = tempfile::tempdir().expect("tempdir a");
    let tmp_b = tempfile::tempdir().expect("tempdir b");
    let a = tmp_a.path().to_string_lossy().to_string();
    let b = tmp_b.path().to_string_lossy().to_string();
    let pairs = vec![
        serde_json::json!({ "code_root": a, "info_root": b }),
        serde_json::json!({ "code_root": "elsewhere-pair-not-exist", "info_root": "x" }),
    ];
    // code / info 两 target 命中各自根。
    assert_eq!(
        resolve_pair_open_target(&pairs, &a, "code").unwrap(),
        tmp_a.path()
    );
    assert_eq!(
        resolve_pair_open_target(&pairs, &a, "info").unwrap(),
        tmp_b.path()
    );
    // 形态漂移归一命中：`\` → `/` + 尾斜杠（语义同路径即放行；
    // Unix 原生 `/` 路径 replace 无伤）。
    let drifted = format!("{}/", a.replace('\\', "/"));
    assert_eq!(
        resolve_pair_open_target(&pairs, &drifted, "info").unwrap(),
        tmp_b.path()
    );
    // 未命中配对诚实报错（不放大放行集合）。
    let err = resolve_pair_open_target(&pairs, "no-such-root", "code").unwrap_err();
    assert!(err.contains("未找到配对"), "unexpected error: {err}");
    // 非法 target。
    let err = resolve_pair_open_target(&pairs, &a, "bogus").unwrap_err();
    assert!(err.contains("target"), "unexpected error: {err}");
}

#[test]
fn open_dir_missing_dir_honest_error() {
    // 真目录命中 + 不存在目录诚实报错（is_dir 闸——explorer 对不存在
    // 路径会静默回落开「文档」，必须在入口拦）。
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_string_lossy().to_string();
    let pairs = vec![serde_json::json!({
        "code_root": root,
        "info_root": format!("{root}/does-not-exist"),
    })];
    assert_eq!(
        resolve_pair_open_target(&pairs, &root, "code").unwrap(),
        tmp.path()
    );
    let err = resolve_pair_open_target(&pairs, &root, "info").unwrap_err();
    assert!(err.contains("目录不存在"), "unexpected error: {err}");
}

#[cfg(not(windows))]
#[test]
fn open_dir_case_sensitive_on_unix() {
    // Unix 大小写敏感：`Proj` 不命中 `proj`（折叠会假匹配放行错目录）。
    // 用真目录——命中臂要过 is_dir 闸。
    let tmp = tempfile::tempdir().expect("tempdir");
    let upper = tmp.path().join("Proj");
    std::fs::create_dir(&upper).expect("create Proj");
    let upper_s = upper.to_string_lossy().to_string();
    let lower_s = format!("{}/proj", tmp.path().to_string_lossy());
    let pairs = vec![serde_json::json!({ "code_root": upper_s, "info_root": upper_s })];
    assert!(resolve_pair_open_target(&pairs, &lower_s, "code").is_err());
    assert!(resolve_pair_open_target(&pairs, &upper_s, "code").is_ok());
}

#[cfg(windows)]
#[test]
fn open_dir_case_insensitive_on_windows() {
    // Windows 大小写不敏感：盘符/目录名大小写漂移照常命中（真目录——
    // 命中臂要过 is_dir 闸）。
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().to_string_lossy().to_string();
    let drifted = format!("{}/", root.replace('\\', "/").to_lowercase());
    let pairs = vec![serde_json::json!({ "code_root": root, "info_root": root })];
    assert_eq!(
        resolve_pair_open_target(&pairs, &drifted, "code").unwrap(),
        tmp.path()
    );
}
