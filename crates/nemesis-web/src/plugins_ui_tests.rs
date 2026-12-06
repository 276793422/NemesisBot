//! plugins_ui 单测：票据一次性/TTL/插件绑定 + 凭据 TTL/精确匹配 + cookie
//! 形态 + WSAPI 信任边界（Dashboard 专用 list/ticket；whoami 双形态）。
//!
//! 注：TTL 边界（60s/12h）不做真实等待——sweep 与过期判定同式
//! （`duration_since >= TTL`），由 redeem/查询的「remove-后判期」纪律与
//! 注册表条目issued_at 合理性覆盖；真时钟推进归 e2e（夹具桥全链）。

use crate::api_handlers::AppState;
use crate::plugins_ui::*;
use crate::session::AuthMethod;
use crate::session::SessionManager;
use crate::ws_router::{ModuleHandler, RequestContext};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;

// ---------------------------------------------------------------------------
// 票据注册表
// ---------------------------------------------------------------------------

#[test]
fn ticket_issue_redeem_once_and_plugin_bound() {
    // 票据注册表是进程级单例——与所有触票据用例共用串行闸（缺闸实录：
    // 并行用例未兑票据在册 → 绝对零断言假红）。
    let _serial = PROVIDER_SLOT_LOCK.lock();
    let t = issue_ticket("plugin-a");
    // 首兑成功
    assert_eq!(redeem_ticket(&t, "plugin-a"), RedeemOutcome::Valid);
    // 一次性：二兑 Unknown（已焚毁）
    assert_eq!(redeem_ticket(&t, "plugin-a"), RedeemOutcome::Unknown);
    // 未知票据
    assert_eq!(
        redeem_ticket("no-such-ticket", "plugin-a"),
        RedeemOutcome::Unknown
    );
    // 跨插件兑换 = PluginMismatch（且票据已焚毁，回手再对正确插件兑换也不行）
    let t2 = issue_ticket("plugin-a");
    assert_eq!(
        redeem_ticket(&t2, "plugin-b"),
        RedeemOutcome::PluginMismatch
    );
    assert_eq!(redeem_ticket(&t2, "plugin-a"), RedeemOutcome::Unknown);
    // 清理（注册表是全进程静态——测试卫生）
    assert_eq!(pending_ticket_count(), 0, "全部票据兑换后注册表清空");
}

#[test]
fn ticket_uuid_shape_and_uniqueness() {
    let _serial = PROVIDER_SLOT_LOCK.lock();
    let a = issue_ticket("p");
    let b = issue_ticket("p");
    assert_ne!(a, b, "同插件连发两票必须不同（uuid v4）");
    assert_eq!(a.len(), 36, "uuid v4 标准形态 36 字符");
    assert_eq!(redeem_ticket(&a, "p"), RedeemOutcome::Valid);
    assert_eq!(redeem_ticket(&b, "p"), RedeemOutcome::Valid);
}

// ---------------------------------------------------------------------------
// 作用域凭据注册表
// ---------------------------------------------------------------------------

#[test]
fn credential_issue_and_exact_match() {
    let before = pending_credential_count();
    let c = issue_credential("plugin-a");
    assert_eq!(credential_plugin(&c).as_deref(), Some("plugin-a"));
    assert_eq!(credential_plugin("random-garbage"), None);
    assert_eq!(credential_plugin(""), None);
    // 两凭据互不串
    let d = issue_credential("plugin-b");
    assert_eq!(credential_plugin(&c).as_deref(), Some("plugin-a"));
    assert_eq!(credential_plugin(&d).as_deref(), Some("plugin-b"));
    assert_ne!(c, d);
    // 凭据留在注册表（12h TTL 惰性清扫）——计数随发放递增可观测。
    assert_eq!(
        pending_credential_count(),
        before + 2,
        "两次发放后注册表计数 +2"
    );
}

// ---------------------------------------------------------------------------
// Cookie 形态
// ---------------------------------------------------------------------------

#[test]
fn cookie_name_and_header_shape() {
    assert_eq!(plugin_cookie_name("plugin-a"), "npui_plugin-a");
    let h = plugin_cookie_header("plugin-a", "cred-1");
    assert_eq!(
        h,
        "npui_plugin-a=cred-1; HttpOnly; SameSite=Lax; Path=/plugins/plugin-a/ui/"
    );
}

#[test]
fn cookie_value_parses_header() {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        header::HeaderValue::from_static("other=1; npui_plugin-a=cval; tail=2"),
    );
    assert_eq!(
        cookie_value(&headers, "npui_plugin-a").as_deref(),
        Some("cval")
    );
    assert_eq!(cookie_value(&headers, "missing"), None);
    let empty = HeaderMap::new();
    assert_eq!(cookie_value(&empty, "npui_plugin-a"), None);
}

// ---------------------------------------------------------------------------
// WSAPI 信任边界（AppState 字面量构造——agt_tests 同款最小形态）
// ---------------------------------------------------------------------------

fn minimal_state() -> Arc<AppState> {
    minimal_state_with_token("")
}

/// 带 dashboard token 的最小态（引导态空 token = 放行；正式态 fail-closed
/// 语义测试用）。
fn minimal_state_with_token(token: &str) -> Arc<AppState> {
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: token.to_string(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: None,
        home: None,
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(crate::events::EventHub::new()),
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
    })
}

fn ctx_with(method: AuthMethod) -> RequestContext {
    RequestContext {
        session_id: "s-test".to_string(),
        chat_id: "web:test".to_string(),
        workspace: None,
        home: None,
        state: minimal_state(),
        auth_method: method,
    }
}

fn handler() -> PluginsUiHandler {
    PluginsUiHandler
}

#[tokio::test]
async fn list_and_ticket_denied_for_plugin_ui_scope() {
    let ctx = ctx_with(AuthMethod::PluginUi {
        plugin: "plugin-a".to_string(),
    });
    let err = handler().handle_cmd("list", None, &ctx).await.unwrap_err();
    assert!(
        err.contains("permission_denied"),
        "list 必须拒作用域会话: {err}"
    );
    let err = handler()
        .handle_cmd(
            "ticket",
            Some(serde_json::json!({"plugin": "plugin-a"})),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("permission_denied"),
        "ticket 必须拒作用域会话: {err}"
    );
    // whoami 双形态：作用域会话回自己的插件绑定
    let who = handler()
        .handle_cmd("whoami", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(who["plugin"], "plugin-a");
    assert_eq!(who["scope"], "plugin-ui");
}

#[tokio::test]
async fn whoami_dashboard_reports_null_plugin() {
    let ctx = ctx_with(AuthMethod::Dashboard);
    let who = handler()
        .handle_cmd("whoami", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert!(
        who["plugin"].is_null(),
        "Dashboard 会话 whoami 恒 null（不报任何插件绑定）"
    );
    assert_eq!(who["scope"], "dashboard");
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn ticket_requires_known_plugin_and_returns_ttl() {
    // provider 槽是进程级单例——触槽用例共用串行闸（防并行互踩：
    // reset 后断言「未注入」的窗口被别的用例注入穿插）。
    let _serial = PROVIDER_SLOT_LOCK.lock();
    // 槽空（未注入）= 未知插件 → 拒
    reset_ui_providers_for_test();
    let ctx = ctx_with(AuthMethod::Dashboard);
    let err = handler()
        .handle_cmd(
            "ticket",
            Some(serde_json::json!({"plugin": "plugin-a"})),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("unknown plugin"), "未知插件必须拒: {err}");

    // 注入 provider 后放行 + 票据可兑
    set_ui_providers(
        Arc::new(|| {
            vec![UiPluginSummary {
                plugin: "plugin-a".to_string(),
                title: "工作台".to_string(),
                nav_label: None,
                version: "1.0.0".to_string(),
                sections: vec![UiSectionSummary {
                    id: "overview".to_string(),
                    label: "总览".to_string(),
                    icon: String::new(),
                    group: String::new(),
                    badge: String::new(),
                    entry: true,
                }],
            }]
        }),
        Arc::new(|_p: &str, _n: &str| {
            Box::pin(async { None }) as Pin<Box<dyn Future<Output = ResourceOutcome> + Send>>
        }),
    );
    let out = handler()
        .handle_cmd(
            "ticket",
            Some(serde_json::json!({"plugin": "plugin-a"})),
            &ctx,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out["ttl_secs"], 60);
    let ticket = out["ticket"].as_str().unwrap().to_string();
    assert_eq!(redeem_ticket(&ticket, "plugin-a"), RedeemOutcome::Valid);
    // list 透传 provider 投影（含分区 badge 角标——D4 契约尾插）
    let listed = handler()
        .handle_cmd("list", None, &ctx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(listed["plugins"][0]["plugin"], "plugin-a");
    assert_eq!(listed["plugins"][0]["sections"][0]["badge"], "");
    reset_ui_providers_for_test();
}

#[tokio::test]
async fn unknown_command_is_honest() {
    let ctx = ctx_with(AuthMethod::Dashboard);
    let err = handler().handle_cmd("nope", None, &ctx).await.unwrap_err();
    assert!(err.contains("unknown command"), "{err}");
}

// ---------------------------------------------------------------------------
// HTTP 端点：票据兑换 + 资源服务（票据桥安全语义全链——一次性/绑定/双闸）
// ---------------------------------------------------------------------------

/// provider 槽 + 票据注册表串行闸（两者皆进程级单例——触任一态的用例
/// 全走此锁；票据零断言只在此闸下成立）。
static PROVIDER_SLOT_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

/// 注入单插件（plugin-a）清单 + 定制资源闭包；返回后由调用方 reset。
fn inject_providers_with_resource(resource: ResourceProvider) {
    set_ui_providers(
        Arc::new(|| {
            vec![UiPluginSummary {
                plugin: "plugin-a".to_string(),
                title: "工作台".to_string(),
                nav_label: None,
                version: "1.0.0".to_string(),
                sections: vec![UiSectionSummary {
                    id: "overview".to_string(),
                    label: "总览".to_string(),
                    icon: String::new(),
                    group: String::new(),
                    badge: String::new(),
                    entry: true,
                }],
            }]
        }),
        resource,
    );
}

/// 已知名 index.html → (text/html, 字节)；未知名 → Some(Err)（留痕透传）。
fn canned_resource_provider() -> ResourceProvider {
    Arc::new(|_plugin: &str, name: &str| {
        let name = name.to_string();
        Box::pin(async move {
            if name == "index.html" {
                Some(Ok(UiResourceBody {
                    mime: "text/html".to_string(),
                    bytes: b"<h1>plugin-a</h1>".to_vec(),
                }))
            } else {
                Some(Err(format!("ui resource NULL: {name}")))
            }
        }) as Pin<Box<dyn Future<Output = ResourceOutcome> + Send>>
    })
}

async fn body_json(resp: Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn exchange_happy_path_issues_scoped_credential_cookie_and_manifest() {
    let _serial = PROVIDER_SLOT_LOCK.lock();
    reset_ui_providers_for_test();
    inject_providers_with_resource(canned_resource_provider());

    let ticket = issue_ticket("plugin-a");
    let resp = handle_ui_ticket_exchange(
        axum::extract::Path("plugin-a".to_string()),
        Some(axum::Json(serde_json::json!({ "ticket": ticket }))),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "有效票据必须 200");
    let set_cookie = resp
        .headers()
        .get(header::SET_COOKIE)
        .expect("必须带 Set-Cookie")
        .to_str()
        .unwrap()
        .to_string();
    let body = body_json(resp).await;
    let cred = body["credential"]
        .as_str()
        .expect("credential 在场")
        .to_string();
    assert_eq!(
        body["manifest"]["plugin"], "plugin-a",
        "manifest 随兑换回执（免二次拉取）"
    );
    assert_eq!(
        set_cookie,
        plugin_cookie_header("plugin-a", &cred),
        "cookie 与 body 凭据同值（双载体）"
    );
    assert_eq!(
        credential_plugin(&cred).as_deref(),
        Some("plugin-a"),
        "兑换出的凭据必须在册且绑定本插件"
    );

    // 一次性：同票重放 = 401 unknown ticket（remove-on-redeem 防重放）。
    let replay = handle_ui_ticket_exchange(
        axum::extract::Path("plugin-a".to_string()),
        Some(axum::Json(serde_json::json!({ "ticket": ticket }))),
    )
    .await;
    assert_eq!(replay.status(), StatusCode::UNAUTHORIZED, "重放必须 401");
    let rb = body_json(replay).await;
    assert_eq!(rb["error"], "unknown ticket");
    reset_ui_providers_for_test();
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn exchange_rejects_unknown_plugin_missing_ticket_and_cross_plugin() {
    let _serial = PROVIDER_SLOT_LOCK.lock();
    reset_ui_providers_for_test();
    inject_providers_with_resource(canned_resource_provider());

    // 未知插件：连票据验证都不进——404 not registered（插件面缺席诚实态）。
    let resp = handle_ui_ticket_exchange(
        axum::extract::Path("plugin-ghost".to_string()),
        Some(axum::Json(serde_json::json!({ "ticket": "whatever" }))),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        body_json(resp).await["error"],
        "plugin ui face not registered: plugin-ghost"
    );

    // 已知插件但缺票据（None body / 空对象两形态）→ 400。
    for body in [None, Some(axum::Json(serde_json::json!({})))] {
        let resp =
            handle_ui_ticket_exchange(axum::extract::Path("plugin-a".to_string()), body).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "缺票据必须 400");
        assert_eq!(body_json(resp).await["error"], "missing ticket");
    }

    // 端点次序：未知插件臂先于票据验证（单插件 provider 下跨插件
    // mismatch 臂经端点不可达——redeem_ticket 单测已覆盖该分支）；
    // 且 404 路径不得误焚票据。
    let t = issue_ticket("plugin-a");
    let resp = handle_ui_ticket_exchange(
        axum::extract::Path("plugin-ghost".to_string()),
        Some(axum::Json(serde_json::json!({ "ticket": t }))),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::NOT_FOUND,
        "未知插件臂先于票据验证"
    );
    assert_eq!(
        redeem_ticket(&t, "plugin-a"),
        RedeemOutcome::Valid,
        "404 路径不得误焚票据"
    );
    reset_ui_providers_for_test();
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn ui_resource_gate_token_cookie_and_honest_404() {
    let _serial = PROVIDER_SLOT_LOCK.lock();
    reset_ui_providers_for_test();
    inject_providers_with_resource(canned_resource_provider());
    let state = minimal_state_with_token("sekrit");

    // ① 无任何凭据 → 401（正式态 fail-closed）。
    let resp = handle_ui_resource(
        axum::extract::State(state.clone()),
        axum::extract::Path(("plugin-a".to_string(), "index.html".to_string())),
        HeaderMap::new(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED, "无凭据必须 401");

    // ② 别家插件的作用域 cookie → 401（绑定精确匹配，不认活但异绑凭据）。
    let mut headers = HeaderMap::new();
    let foreign = issue_credential("plugin-b");
    headers.insert(
        header::COOKIE,
        header::HeaderValue::from_str(&format!("{}={foreign}", plugin_cookie_name("plugin-a")))
            .unwrap(),
    );
    let resp = handle_ui_resource(
        axum::extract::State(state.clone()),
        axum::extract::Path(("plugin-a".to_string(), "index.html".to_string())),
        headers,
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "异绑 cookie 必须 401"
    );

    // ③ dashboard token 头 → 200 + mime + private 缓存语义。
    let mut headers = HeaderMap::new();
    headers.insert("x-auth-token", header::HeaderValue::from_static("sekrit"));
    let resp = handle_ui_resource(
        axum::extract::State(state.clone()),
        axum::extract::Path(("plugin-a".to_string(), "index.html".to_string())),
        headers,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::OK, "dashboard token 必须 200");
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/html",
        "mime 透传"
    );
    assert_eq!(
        resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, max-age=60",
        "作用域内容不进共享缓存"
    );
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(&bytes[..], b"<h1>plugin-a</h1>");

    // ④ 本插件作用域 cookie → 200（凭据面 = 子资源装载路径）。
    let cred = issue_credential("plugin-a");
    let mut headers = HeaderMap::new();
    headers.insert(
        header::COOKIE,
        header::HeaderValue::from_str(&plugin_cookie_header("plugin-a", &cred)).unwrap(),
    );
    let resp = handle_ui_resource(
        axum::extract::State(state.clone()),
        axum::extract::Path(("plugin-a".to_string(), "index.html".to_string())),
        headers,
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "本插件作用域 cookie 必须 200"
    );

    // ⑤ 未知名 → 404 + 留痕文本（Some(Err) 透传，不 500 炸页面）。
    let mut headers = HeaderMap::new();
    headers.insert("x-auth-token", header::HeaderValue::from_static("sekrit"));
    let resp = handle_ui_resource(
        axum::extract::State(state.clone()),
        axum::extract::Path(("plugin-a".to_string(), "nope.css".to_string())),
        headers,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body = body_json(resp).await;
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("ui resource unavailable"),
        "留痕文本: {body}"
    );
    reset_ui_providers_for_test();
}

#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn ui_resource_no_provider_and_bootstrap_open() {
    let _serial = PROVIDER_SLOT_LOCK.lock();
    reset_ui_providers_for_test();

    // ① 正式态 + 槽空：gate 先于 provider 检查——401。
    let state = minimal_state_with_token("sekrit");
    let resp = handle_ui_resource(
        axum::extract::State(state.clone()),
        axum::extract::Path(("plugin-a".to_string(), "index.html".to_string())),
        HeaderMap::new(),
    )
    .await;
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "gate 先于 provider"
    );

    // ② 引导态（空 token）+ 槽空：放行到 provider 臂 → 404 no provider。
    let state = minimal_state();
    let resp = handle_ui_resource(
        axum::extract::State(state),
        axum::extract::Path(("plugin-a".to_string(), "index.html".to_string())),
        HeaderMap::new(),
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    let body = body_json(resp).await;
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("no provider installed"),
        "槽空诚实态: {body}"
    );
}
