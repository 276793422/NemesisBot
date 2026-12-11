//! webchat handler 测试——三命令契约 + model_list 幂等面 + 默认回落。
//!
//! surface 槽是进程级 OnceLock：本测试二进制内所有用例共享同一只装一次
//! 的 `TestSurface` 桩（tiangong 同款纪律）。config.json 写面用逐用例
//! tempdir（home 从 ctx 注入，与 surface 桩解耦），互不串扰。

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::ws_router::RequestContext;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

// ── 共享桩（进程内单只，OnceLock 保护）─────────────────────────────────

/// 桩投影：deepseek（可路由 1 变体，缺省 chat）+ kimi（disabled 占位）。
const STUB_DEEPSEEK: &str = "webchat/deepseek-chat";
const STUB_SITE: &str = "deepseek";

struct TestSurface;

impl TestSurface {
    fn install() {
        static STUB: OnceLock<Arc<TestSurface>> = OnceLock::new();
        let stub = STUB.get_or_init(|| Arc::new(TestSurface)).clone();
        // 槽首装（重复注入首者胜——与生产装配同语义）。
        install_webchat_surface(stub);
    }
}

#[async_trait::async_trait]
impl WebChatSurface for TestSurface {
    async fn status(&self, probe: bool) -> Result<serde_json::Value, String> {
        Ok(serde_json::json!({
            "gateway_mode": true,
            "sites": [
                {
                    "id": STUB_SITE, "name": "DeepSeek", "enabled": true,
                    "url": "https://chat.deepseek.com",
                    "default_variant": "chat",
                    "routable_variants": ["chat"],
                    "model_ids": [STUB_DEEPSEEK],
                    "login": if probe { "ready" } else { "unknown" },
                    "login_hint": serde_json::Value::Null,
                },
                {
                    "id": "kimi", "name": "Kimi", "enabled": false,
                    "url": "https://kimi.moonshot.cn",
                    "default_variant": "",
                    "routable_variants": [],
                    "model_ids": [],
                    "login": "disabled",
                    "login_hint": serde_json::Value::Null,
                }
            ],
        }))
    }

    async fn enable_site(&self, site: &str) -> Result<serde_json::Value, String> {
        if site != STUB_SITE {
            return Err(format!(
                "未知站点 {site:?}——可用站点: [\"deepseek\", \"kimi\"]"
            ));
        }
        Ok(serde_json::json!({
            "login": "ready",
            "model_ids": [STUB_DEEPSEEK],
            "default_variant": "chat",
            "default_model_id": STUB_DEEPSEEK,
        }))
    }

    async fn disable_site(&self, site: &str) -> Result<serde_json::Value, String> {
        if site != STUB_SITE {
            return Err(format!(
                "未知站点 {site:?}——可用站点: [\"deepseek\", \"kimi\"]"
            ));
        }
        Ok(serde_json::json!({ "model_ids": [STUB_DEEPSEEK] }))
    }
}

// ── ctx（AppState 全量字面量——tiangong/l1 同款，home 参数化）──────────

fn make_ctx(home: &str) -> RequestContext {
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(home.to_string()),
        home: Some(home.to_string()),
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
        workspace: Some(home.to_string()),
        home: Some(home.to_string()),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

/// 逐用例隔离 home（tempdir 路径字符串化）。
fn temp_home() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().to_string_lossy().to_string();
    (dir, path)
}

/// 落一份最小 config.json（既有模型条目 + 默认槽指向）。
fn seed_config(home: &str, entries: serde_json::Value, default_llm: &str) {
    let cfg = serde_json::json!({
        "agents": { "defaults": { "llm": default_llm } },
        "model_list": entries,
    });
    std::fs::write(
        std::path::Path::new(home).join("config.json"),
        serde_json::to_string_pretty(&cfg).unwrap(),
    )
    .expect("seed config.json");
}

fn read_model_names(home: &str) -> Vec<String> {
    let raw = std::fs::read_to_string(std::path::Path::new(home).join("config.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    v["model_list"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["model_name"].as_str().unwrap_or("").to_string())
        .collect()
}

fn read_default_llm(home: &str) -> String {
    let raw = std::fs::read_to_string(std::path::Path::new(home).join("config.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    v["agents"]["defaults"]["llm"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

// ── 纯函数面 ────────────────────────────────────────────────────────────

#[test]
fn upsert_entries_idempotent() {
    let mut list = vec![serde_json::json!({
        "model_name": "glm-5", "model": "zhipu/glm-5", "protocol": "",
    })];
    let added = upsert_webchat_entries(
        &mut list,
        &[STUB_DEEPSEEK.to_string(), "webchat/kimi-chat".to_string()],
    );
    assert_eq!(added, 2);
    assert_eq!(list.len(), 3);
    let wc = list
        .iter()
        .find(|m| m["model_name"] == STUB_DEEPSEEK)
        .expect("webchat entry");
    assert_eq!(wc["protocol"], "webchat");
    assert_eq!(wc["api_base"], "");
    assert_eq!(wc["model_tier"], "auto");
    // 幂等重入：零新增、零重复。
    let added2 = upsert_webchat_entries(&mut list, &[STUB_DEEPSEEK.to_string()]);
    assert_eq!(added2, 0);
    assert_eq!(list.len(), 3);
}

#[test]
fn remove_entries_returns_refs_and_first_remaining() {
    let mut list = vec![
        serde_json::json!({ "model_name": "glm-5", "model": "zhipu/glm-5" }),
        serde_json::json!({ "model_name": STUB_DEEPSEEK, "model": STUB_DEEPSEEK }),
    ];
    let (removed, first) = remove_webchat_entries(&mut list, &[STUB_DEEPSEEK.to_string()]);
    assert_eq!(removed, vec![STUB_DEEPSEEK.to_string()]);
    assert_eq!(first.as_deref(), Some("glm-5"));
    assert_eq!(list.len(), 1);
    // 全删光：first_remaining = None。
    let (removed2, first2) = remove_webchat_entries(&mut list, &["glm-5".to_string()]);
    assert_eq!(removed2, vec!["glm-5".to_string()]);
    assert!(first2.is_none());
    assert!(list.is_empty());
}

// ── 命令契约 ────────────────────────────────────────────────────────────

#[tokio::test]
async fn status_projects_is_default_model() {
    TestSurface::install();
    let (dir, home) = temp_home();
    seed_config(
        &home,
        serde_json::json!([
            { "model_name": STUB_DEEPSEEK, "model": STUB_DEEPSEEK, "protocol": "webchat" },
        ]),
        STUB_DEEPSEEK,
    );
    let ctx = make_ctx(&home);
    let out = WebchatHandler
        .handle_cmd("status", Some(serde_json::json!({ "probe": true })), &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["gateway_mode"], true);
    let sites = out["sites"].as_array().expect("sites array");
    assert_eq!(sites.len(), 2);
    // probe=true 透传（桩回 ready）+ is_default_model 命中默认槽 +
    // in_model_list=true（条目已接入）。
    assert_eq!(sites[0]["login"], "ready");
    assert_eq!(sites[0]["is_default_model"], true);
    assert_eq!(sites[0]["in_model_list"], true);
    // 未启用站点 login=disabled（桩投影）。
    assert_eq!(sites[1]["login"], "disabled");
    assert_eq!(sites[1]["is_default_model"], false);
    drop(dir);
}

#[tokio::test]
async fn status_flags_enabled_but_not_wired_site() {
    TestSurface::install();
    let (dir, home) = temp_home();
    // M1 全新安装形态：config.toml 预置 deepseek enabled=true（surface 投影
    // enabled=true）但 model_list 无条目、默认槽为空——in_model_list 必须
    // 为 false（前端据此显示「启用」而非「设为默认」，否则指向不存在条目）。
    seed_config(
        &home,
        serde_json::json!([
            { "model_name": "glm-5", "model": "zhipu/glm-5", "api_key": "sk-x" },
        ]),
        "glm-5",
    );
    let ctx = make_ctx(&home);
    let out = WebchatHandler
        .handle_cmd("status", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    let sites = out["sites"].as_array().expect("sites array");
    assert_eq!(sites[0]["enabled"], true, "M1 默认态站点投影为已启用");
    assert_eq!(
        sites[0]["in_model_list"], false,
        "未接入 = 卡片动作面回到启用"
    );
    assert_eq!(sites[0]["is_default_model"], false);
    // probe 缺省 false → 已启用站点 login=unknown（桩投影）。
    assert_eq!(sites[0]["login"], "unknown");
    drop(dir);
}

#[tokio::test]
async fn enable_upserts_entry_and_sets_default() {
    TestSurface::install();
    let (dir, home) = temp_home();
    seed_config(
        &home,
        serde_json::json!([
            { "model_name": "glm-5", "model": "zhipu/glm-5", "api_key": "sk-existing" },
        ]),
        "glm-5",
    );
    let ctx = make_ctx(&home);
    let out = WebchatHandler
        .handle_cmd(
            "enable",
            Some(serde_json::json!({ "site": STUB_SITE })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["enabled"], true);
    assert_eq!(out["default_set"], true);
    assert_eq!(out["login"], "ready");
    // 条目落盘 + 默认槽改写（models.set_default 同源链——会把默认条目挪
    // 到 model_list[0]）。
    let names = read_model_names(&home);
    assert!(
        names.contains(&STUB_DEEPSEEK.to_string()),
        "names: {names:?}"
    );
    assert_eq!(read_default_llm(&home), STUB_DEEPSEEK);
    // 协议面正确。
    let raw = std::fs::read_to_string(std::path::Path::new(&home).join("config.json")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let wc = v["model_list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model_name"] == STUB_DEEPSEEK)
        .expect("webchat entry");
    assert_eq!(wc["protocol"], "webchat");
    drop(dir);
}

#[tokio::test]
async fn enable_idempotent_no_duplicates() {
    TestSurface::install();
    let (dir, home) = temp_home();
    seed_config(
        &home,
        serde_json::json!([
            { "model_name": STUB_DEEPSEEK, "model": STUB_DEEPSEEK, "protocol": "webchat" },
        ]),
        STUB_DEEPSEEK,
    );
    let ctx = make_ctx(&home);
    // 第二次 enable：条目已存在 → 不重复（默认槽已指向 → default_set=false
    // 幂等短路）。
    let out = WebchatHandler
        .handle_cmd(
            "enable",
            Some(serde_json::json!({ "site": STUB_SITE })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["default_set"], false, "已是默认 = 幂等短路不重写");
    assert_eq!(read_model_names(&home).len(), 1);
    drop(dir);
}

#[tokio::test]
async fn enable_unknown_site_rejected_before_config_write() {
    TestSurface::install();
    let (dir, home) = temp_home();
    seed_config(
        &home,
        serde_json::json!([
            { "model_name": "glm-5", "model": "zhipu/glm-5" },
        ]),
        "glm-5",
    );
    let ctx = make_ctx(&home);
    let err = WebchatHandler
        .handle_cmd("enable", Some(serde_json::json!({ "site": "nope" })), &ctx)
        .await
        .expect_err("未知站点必须报错");
    assert!(err.contains("nope"), "点名未知站点: {err}");
    // config.json 未被改写（surface 先拒，RMW 未进）。
    assert_eq!(read_model_names(&home), vec!["glm-5".to_string()]);
    drop(dir);
}

#[tokio::test]
async fn disable_removes_entry_and_falls_back() {
    TestSurface::install();
    let (dir, home) = temp_home();
    seed_config(
        &home,
        serde_json::json!([
            { "model_name": "glm-5", "model": "zhipu/glm-5", "api_key": "sk-x" },
            { "model_name": STUB_DEEPSEEK, "model": STUB_DEEPSEEK, "protocol": "webchat" },
        ]),
        STUB_DEEPSEEK,
    );
    let ctx = make_ctx(&home);
    let out = WebchatHandler
        .handle_cmd(
            "disable",
            Some(serde_json::json!({ "site": STUB_SITE })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["enabled"], false);
    assert_eq!(out["removed_models"], 1);
    assert_eq!(out["default_was_removed"], true);
    assert_eq!(out["default_cleared"], false);
    // 条目摘除 + 默认回落到剩余首条（§3.4：model_list 原序第一个）。
    assert_eq!(read_model_names(&home), vec!["glm-5".to_string()]);
    assert_eq!(read_default_llm(&home), "glm-5");
    drop(dir);
}

#[tokio::test]
async fn disable_last_model_clears_default() {
    TestSurface::install();
    let (dir, home) = temp_home();
    seed_config(
        &home,
        serde_json::json!([
            { "model_name": STUB_DEEPSEEK, "model": STUB_DEEPSEEK, "protocol": "webchat" },
        ]),
        STUB_DEEPSEEK,
    );
    let ctx = make_ctx(&home);
    let out = WebchatHandler
        .handle_cmd(
            "disable",
            Some(serde_json::json!({ "site": STUB_SITE })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["default_was_removed"], true);
    assert_eq!(out["default_cleared"], true, "无剩余模型 = 置空注记");
    assert_eq!(read_model_names(&home).len(), 0);
    assert_eq!(read_default_llm(&home), "", "默认槽置空");
    drop(dir);
}

#[tokio::test]
async fn disable_when_not_default_leaves_default_untouched() {
    TestSurface::install();
    let (dir, home) = temp_home();
    seed_config(
        &home,
        serde_json::json!([
            { "model_name": "glm-5", "model": "zhipu/glm-5", "api_key": "sk-x" },
            { "model_name": STUB_DEEPSEEK, "model": STUB_DEEPSEEK, "protocol": "webchat" },
        ]),
        "glm-5",
    );
    let ctx = make_ctx(&home);
    let out = WebchatHandler
        .handle_cmd(
            "disable",
            Some(serde_json::json!({ "site": STUB_SITE })),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["default_was_removed"], false);
    assert_eq!(out["default_cleared"], false);
    assert_eq!(read_default_llm(&home), "glm-5", "默认不在射程 = 不动");
    drop(dir);
}
