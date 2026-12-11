//! 网关装配/路由/协议面测试（独立文件；生产文件只留 `#[cfg(test)] mod
//! tests;`）。
//!
//! 形态纪律：**不起真 HTTP 服务**（旧形态 serve 直调会阻塞测试进程——
//! 已废）。全部走 `tower::ServiceExt::oneshot` 打 Router，worker 用脚本
//! 化假 worker（只走 TurnEvent 协议，不触浏览器）。协议契约逐条钉死：
//! 路由三态（Found/Unroutable/Disabled）、SSE 帧纪律（[DONE] 哨兵只在
//! 成功流出现；失败流 = 错误事件后无哨兵）、首事件前失败 = HTTP 状态。

use std::path::Path;

use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::adapter::load_adapters;
use crate::config::{SiteConfig, WebChatConfig};
use crate::engine::TurnOutput;
use crate::error::WebChatError;
use crate::gateway::{
    GatewayState, Lookup, Routes, TurnEvent, TurnJob, assemble, check_loopback_bind, project,
    router,
};
use crate::openai::INTERRUPT_NOTE;
use std::sync::Arc;
use tokio::sync::mpsc;

// ---------------------------------------------------------------------
// 小件
// ---------------------------------------------------------------------

fn builtin_adapters() -> Vec<crate::adapter::AdapterSpec> {
    // 内置适配器目录不存在 = 只返回内置 deepseek（load_adapters 容忍）。
    load_adapters(Path::new("Z:/no/such/dir")).expect("内置装载")
}

/// 装配路由表（内置 deepseek）。
fn assemble_builtin(cfg: &WebChatConfig) -> Routes {
    assemble(cfg, &builtin_adapters()).expect("内置适配器装配必过")
}

/// 组 Router（不 spawn worker——jobs 通道由调用方决定接什么）。
fn test_app(cfg: WebChatConfig, jobs: mpsc::Sender<TurnJob>) -> axum::Router {
    let routes = Arc::new(assemble_builtin(&cfg));
    router(Arc::new(GatewayState { cfg, jobs, routes }))
}

fn post_completions(model: &str, stream: bool) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": model,
                "messages": [{ "role": "user", "content": "你好" }],
                "stream": stream,
            })
            .to_string(),
        ))
        .unwrap()
}

async fn body_string(resp: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(resp.into_body(), 8 * 1024 * 1024)
        .await
        .expect("body 收集");
    String::from_utf8(bytes.to_vec()).expect("utf8")
}

/// 脚本化假 worker：每个 job 回放同一脚本（TurnEvent 协议，不触浏览器）。
fn spawn_scripted_worker(rx: mpsc::Receiver<TurnJob>, script: Vec<TurnEvent>) {
    tokio::spawn(async move {
        let mut rx = rx;
        while let Some(job) = rx.recv().await {
            for ev in &script {
                if job.events.send(ev.clone()).is_err() {
                    break;
                }
            }
        }
    });
}

fn done(content: &str) -> TurnEvent {
    TurnEvent::Done(TurnOutput {
        content: content.to_string(),
        interrupted: false,
        rewritten: false,
    })
}

fn done_interrupted(content: &str) -> TurnEvent {
    TurnEvent::Done(TurnOutput {
        content: content.to_string(),
        interrupted: true,
        rewritten: false,
    })
}

// ---------------------------------------------------------------------
// loopback 绑定守卫（纯函数矩阵）
// ---------------------------------------------------------------------

#[test]
fn check_loopback_bind_matrix() {
    for ok in [
        "127.0.0.1:15750",
        "localhost:15750",
        "LocalHost:1",
        "[::1]:15750",
        "127.0.0.1",
    ] {
        assert!(check_loopback_bind(ok).is_ok(), "{ok} 应放行");
    }
    for bad in [
        "0.0.0.0:15750",
        "192.168.1.5:15750",
        "[::]:15750",
        "example.com:80",
        "127.0.0.2:15750",
    ] {
        let err = check_loopback_bind(bad).expect_err("非 loopback 必须拒绝");
        assert!(err.contains("loopback"), "{bad} 的错误文案: {err}");
    }
}

// ---------------------------------------------------------------------
// assemble + lookup
// ---------------------------------------------------------------------

#[test]
fn assemble_builtin_shape() {
    let routes = assemble_builtin(&WebChatConfig::default());
    // 可路由 = chat（default=true）；reasoner 在册不可路由。
    assert!(routes.routes.contains_key("webchat/deepseek-chat"));
    assert!(routes.routes.contains_key("webchat/deepseek"));
    assert_eq!(
        routes
            .routes
            .get("webchat/deepseek")
            .map(|r| r.variant.as_str()),
        Some("chat")
    );
    let reason = routes
        .unroutable
        .get("webchat/deepseek-reasoner")
        .expect("reasoner 在册不可路由");
    assert!(reason.contains("toggle") && reason.contains("default"));
    assert!(!routes.unroutable.contains_key("webchat/deepseek-chat"));
    // /v1/models 只列可路由条目。
    let ids: Vec<&str> = routes
        .models
        .iter()
        .filter_map(|m| m.get("id").and_then(|v| v.as_str()))
        .collect();
    assert_eq!(ids, vec!["webchat/deepseek-chat"]);
    assert_eq!(routes.sites, vec!["deepseek".to_string()]);
    assert!(routes.disabled.is_empty());
    assert_eq!(routes.input_caps.get("deepseek"), Some(&60_000));
}

#[test]
fn lookup_matrix() {
    let routes = assemble_builtin(&WebChatConfig::default());
    assert!(matches!(
        routes.lookup("webchat/deepseek-chat"),
        Lookup::Found { .. }
    ));
    // 带空白/裸形态归一。
    assert!(matches!(
        routes.lookup(" deepseek-chat "),
        Lookup::Found { .. }
    ));
    if let Lookup::Found { site, variant } = routes.lookup("webchat/deepseek") {
        assert_eq!((site.as_str(), variant.as_str()), ("deepseek", "chat"));
    } else {
        panic!("裸别名应命中缺省变体");
    }
    if let Lookup::Unroutable(reason) = routes.lookup("webchat/deepseek-reasoner") {
        assert!(reason.contains("toggle"), "{reason}");
    } else {
        panic!("不可路由变体应诚实 400 面");
    }
    assert!(matches!(routes.lookup("webchat/nope"), Lookup::Unknown));
    assert!(matches!(routes.lookup("totally/bogus"), Lookup::Unknown));
}

#[test]
fn assemble_config_default_variant_unroutable_is_loud_err() {
    let mut cfg = WebChatConfig::default();
    cfg.sites.insert(
        "deepseek".to_string(),
        SiteConfig {
            enabled: true,
            default_variant: "reasoner".to_string(),
        },
    );
    let err = assemble(&cfg, &builtin_adapters()).expect_err("指向不可路由变体必须 loud Err");
    assert!(err.contains("不可路由变体"), "{err}");
    assert!(err.contains("reasoner"), "{err}");
}

#[test]
fn assemble_disabled_site_and_lookup_disabled() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("ts.toml"),
        r#"
[site]
id = "ts"
name = "测试站"
url = "https://ts.example.com/"

[input]
selector = "textarea#x"

[send]
enter_to_send = true

[completion]

[reply]
selector = "div.m"

[new_chat]
navigate_url = "https://ts.example.com/"

[challenge]
selectors = "input[type='password']"
hint = "h"

[model_variants.a]
default = true

[model_variants.b]
toggle = "button.b"
"#,
    )
    .unwrap();
    let adapters = load_adapters(dir.path()).unwrap();
    let mut cfg = WebChatConfig::default();
    cfg.sites.remove("deepseek");
    cfg.sites.insert(
        "deepseek".to_string(),
        SiteConfig {
            enabled: false,
            default_variant: String::new(),
        },
    );
    cfg.sites.insert(
        "ts".to_string(),
        SiteConfig {
            enabled: true,
            default_variant: String::new(),
        },
    );
    let routes = assemble(&cfg, &adapters).expect("装配");
    assert_eq!(routes.disabled, vec!["deepseek".to_string()]);
    assert!(routes.routes.contains_key("webchat/ts-a"));
    // 禁用站点的变体（哪怕可路由）→ Disabled。
    if let Lookup::Disabled(s) = routes.lookup("webchat/deepseek-chat") {
        assert_eq!(s, "deepseek");
    } else {
        panic!("禁用站点应 Disabled");
    }
    assert!(matches!(
        routes.lookup("webchat/ts-b"),
        Lookup::Found { .. }
    ));
    // config 缺省变体指向 ts 的 b（有 toggle 可路由）→ 裸别名命中 b。
    cfg.sites.get_mut("ts").unwrap().default_variant = "b".to_string();
    let routes2 = assemble(&cfg, &adapters).unwrap();
    if let Lookup::Found { site, variant } = routes2.lookup("webchat/ts") {
        assert_eq!((site.as_str(), variant.as_str()), ("ts", "b"));
    } else {
        panic!("config 缺省变体应生效");
    }
}

#[test]
fn assemble_adapter_default_wins_when_config_silent() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("ts.toml"),
        r#"
[site]
id = "ts"
name = "测试站"
url = "https://ts.example.com/"

[input]
selector = "textarea#x"

[send]
enter_to_send = true

[completion]

[reply]
selector = "div.m"

[new_chat]
navigate_url = "https://ts.example.com/"

[challenge]
selectors = "input[type='password']"
hint = "h"

[model_variants.a]
default = true

[model_variants.b]
toggle = "button.b"
"#,
    )
    .unwrap();
    let adapters = load_adapters(dir.path()).unwrap();
    let mut cfg = WebChatConfig::default();
    cfg.sites.remove("deepseek");
    cfg.sites.insert(
        "ts".to_string(),
        SiteConfig {
            enabled: true,
            default_variant: String::new(),
        },
    );
    let routes = assemble(&cfg, &adapters).unwrap();
    if let Lookup::Found { variant, .. } = routes.lookup("webchat/ts") {
        assert_eq!(variant, "a", "config 未配置 → 适配器 default=true 生效");
    } else {
        panic!("裸别名应命中");
    }
}

#[test]
fn assemble_all_sites_disabled_is_error() {
    let mut cfg = WebChatConfig::default();
    if let Some(s) = cfg.sites.get_mut("deepseek") {
        s.enabled = false;
    }
    let err = assemble(&cfg, &builtin_adapters()).expect_err("全部禁用必须拒绝");
    assert!(err.contains("无启用站点"), "{err}");
}

// ---------------------------------------------------------------------
// HTTP 面（oneshot + 脚本化假 worker）
// ---------------------------------------------------------------------

#[tokio::test]
async fn models_lists_only_routable() {
    let (tx, _rx) = mpsc::channel::<TurnJob>(1);
    let app = test_app(WebChatConfig::default(), tx);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/v1/models")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let v: Value = serde_json::from_str(&body_string(resp).await).unwrap();
    let ids: Vec<&str> = v["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert_eq!(ids, vec!["webchat/deepseek-chat"]);
    assert_eq!(v["object"], "list");
}

#[tokio::test]
async fn healthz_lists_enabled_sites() {
    let (tx, _rx) = mpsc::channel::<TurnJob>(1);
    let app = test_app(WebChatConfig::default(), tx);
    let resp = app
        .oneshot(
            Request::builder()
                .uri("/healthz")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let v: Value = serde_json::from_str(&body_string(resp).await).unwrap();
    assert_eq!(v["ok"], true);
    assert_eq!(v["sites"], json!(["deepseek"]));
}

#[tokio::test]
async fn unknown_model_is_400_with_available_list() {
    let (tx, _rx) = mpsc::channel::<TurnJob>(1);
    let app = test_app(WebChatConfig::default(), tx);
    let resp = app
        .oneshot(post_completions("webchat/nope-1", false))
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let v: Value = serde_json::from_str(&body_string(resp).await).unwrap();
    assert_eq!(v["error"]["type"], "invalid_request_error");
    assert_eq!(v["error"]["code"], 400);
    assert!(v["error"]["message"].as_str().unwrap().contains("可用"));
}

#[tokio::test]
async fn unroutable_variant_is_400_with_calibration_reason() {
    let (tx, _rx) = mpsc::channel::<TurnJob>(1);
    let app = test_app(WebChatConfig::default(), tx);
    let resp = app
        .oneshot(post_completions("webchat/deepseek-reasoner", false))
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let v: Value = serde_json::from_str(&body_string(resp).await).unwrap();
    assert_eq!(v["error"]["type"], "invalid_request_error");
    let msg = v["error"]["message"].as_str().unwrap();
    assert!(msg.contains("toggle") && msg.contains("尚未校准"), "{msg}");
}

#[tokio::test]
async fn disabled_site_is_400_with_site_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("ts.toml"),
        r#"
[site]
id = "ts"
name = "测试站"
url = "https://ts.example.com/"

[input]
selector = "textarea#x"

[send]
enter_to_send = true

[completion]

[reply]
selector = "div.m"

[new_chat]
navigate_url = "https://ts.example.com/"

[challenge]
selectors = "input[type='password']"
hint = "h"

[model_variants.a]
default = true
"#,
    )
    .unwrap();
    let adapters = load_adapters(dir.path()).unwrap();
    let mut cfg = WebChatConfig::default();
    if let Some(s) = cfg.sites.get_mut("deepseek") {
        s.enabled = false;
    }
    cfg.sites.insert(
        "ts".to_string(),
        SiteConfig {
            enabled: true,
            default_variant: String::new(),
        },
    );
    let routes = Arc::new(assemble(&cfg, &adapters).unwrap());
    let (tx, _rx) = mpsc::channel::<TurnJob>(1);
    let app = router(Arc::new(GatewayState {
        cfg,
        jobs: tx,
        routes,
    }));
    let resp = app
        .oneshot(post_completions("webchat/deepseek-chat", false))
        .await
        .unwrap();
    assert_eq!(resp.status(), 400);
    let v: Value = serde_json::from_str(&body_string(resp).await).unwrap();
    assert!(v["error"]["message"].as_str().unwrap().contains("deepseek"));
}

#[tokio::test]
async fn non_stream_turn_happy() {
    let (tx, rx) = mpsc::channel::<TurnJob>(4);
    spawn_scripted_worker(rx, vec![TurnEvent::Delta("hel".into()), done("hello")]);
    let app = test_app(WebChatConfig::default(), tx);
    let resp = app
        .oneshot(post_completions("webchat/deepseek-chat", false))
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let v: Value = serde_json::from_str(&body_string(resp).await).unwrap();
    assert_eq!(v["model"], "webchat/deepseek-chat");
    assert_eq!(v["choices"][0]["message"]["content"], "hello");
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
    // 无 usage（诚实缺省）。
    assert!(v.get("usage").is_none());
}

#[tokio::test]
async fn non_stream_turn_failure_is_status() {
    let (tx, rx) = mpsc::channel::<TurnJob>(4);
    spawn_scripted_worker(
        rx,
        vec![TurnEvent::Failed(WebChatError::action_required("请先登录"))],
    );
    let app = test_app(WebChatConfig::default(), tx);
    let resp = app
        .oneshot(post_completions("webchat/deepseek-chat", false))
        .await
        .unwrap();
    assert_eq!(resp.status(), 403);
    let v: Value = serde_json::from_str(&body_string(resp).await).unwrap();
    assert_eq!(v["error"]["type"], "permission_error");
    assert_eq!(v["error"]["code"], 403);
}

#[tokio::test]
async fn non_stream_interrupted_content_carries_note() {
    let (tx, rx) = mpsc::channel::<TurnJob>(4);
    spawn_scripted_worker(rx, vec![done_interrupted("部分输出")]);
    let app = test_app(WebChatConfig::default(), tx);
    let resp = app
        .oneshot(post_completions("webchat/deepseek-chat", false))
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let v: Value = serde_json::from_str(&body_string(resp).await).unwrap();
    let content = v["choices"][0]["message"]["content"].as_str().unwrap();
    assert!(content.contains("部分输出") && content.contains(INTERRUPT_NOTE));
    assert_eq!(
        v["choices"][0]["finish_reason"], "stop",
        "中断不用 length（不触发续写）"
    );
}

#[tokio::test]
async fn stream_turn_happy_has_done_sentinel() {
    let (tx, rx) = mpsc::channel::<TurnJob>(4);
    spawn_scripted_worker(
        rx,
        vec![
            TurnEvent::Delta("he".into()),
            TurnEvent::Delta("llo".into()),
            done("hello"),
        ],
    );
    let app = test_app(WebChatConfig::default(), tx);
    let resp = app
        .oneshot(post_completions("webchat/deepseek-chat", true))
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream"),
        "SSE content-type"
    );
    let body = body_string(resp).await;
    assert!(
        body.contains("\"role\":\"assistant\""),
        "首块 role 声明: {body}"
    );
    assert!(body.contains("he") && body.contains("llo"));
    assert!(body.contains("\"finish_reason\":\"stop\""));
    assert!(body.contains("data: [DONE]"), "成功流必有哨兵: {body}");
}

#[tokio::test]
async fn stream_first_event_failure_is_http_status() {
    let (tx, rx) = mpsc::channel::<TurnJob>(4);
    spawn_scripted_worker(
        rx,
        vec![TurnEvent::Failed(WebChatError::action_required(
            "页面就绪超时",
        ))],
    );
    let app = test_app(WebChatConfig::default(), tx);
    let resp = app
        .oneshot(post_completions("webchat/deepseek-chat", true))
        .await
        .unwrap();
    // 失败在流开启前 = 直接 HTTP 状态（lane 可按语义处置）。
    assert_eq!(resp.status(), 403);
    let v: Value = serde_json::from_str(&body_string(resp).await).unwrap();
    assert_eq!(v["error"]["type"], "permission_error");
}

#[tokio::test]
async fn stream_mid_failure_error_event_and_no_done_sentinel() {
    let (tx, rx) = mpsc::channel::<TurnJob>(4);
    spawn_scripted_worker(
        rx,
        vec![
            TurnEvent::Delta("par".into()),
            TurnEvent::Failed(WebChatError::upstream("CDP 连接丢失")),
        ],
    );
    let app = test_app(WebChatConfig::default(), tx);
    let resp = app
        .oneshot(post_completions("webchat/deepseek-chat", true))
        .await
        .unwrap();
    assert_eq!(resp.status(), 200, "流已开无法回改状态码");
    let body = body_string(resp).await;
    assert!(body.contains("\"error\""), "单错误事件: {body}");
    assert!(body.contains("\"code\":502"));
    assert!(
        !body.contains("data: [DONE]"),
        "失败流不发哨兵（lane 判可重试）: {body}"
    );
}

#[tokio::test]
async fn stream_interrupted_finish_carries_note() {
    let (tx, rx) = mpsc::channel::<TurnJob>(4);
    spawn_scripted_worker(
        rx,
        vec![TurnEvent::Delta("部".into()), done_interrupted("部分")],
    );
    let app = test_app(WebChatConfig::default(), tx);
    let resp = app
        .oneshot(post_completions("webchat/deepseek-chat", true))
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let body = body_string(resp).await;
    // SSE 线上形态是 JSON 转义串（真实换行 → \n 两字符），按 const 推导
    // 转义形断言（单一真相源不变）。
    let note_wire = INTERRUPT_NOTE.replace('\n', "\\n");
    assert!(body.contains(&note_wire), "{body}");
    assert!(
        body.contains("data: [DONE]"),
        "interrupted 是成功流（部分输出）"
    );
}

#[tokio::test]
async fn queue_full_is_503() {
    // cap 1 + 预填一个不被消费的 job → handler try_send 撞 Full。
    let (tx, rx) = mpsc::channel::<TurnJob>(1);
    let (ev_tx, _ev_rx) = mpsc::unbounded_channel::<TurnEvent>();
    tx.try_send(TurnJob {
        site: "deepseek".to_string(),
        variant: "chat".to_string(),
        prompt: "占位".to_string(),
        events: ev_tx,
    })
    .expect("预填");
    let mut cfg = WebChatConfig::default();
    cfg.queue.cap = 1;
    let app = test_app(cfg, tx);
    let resp = app
        .oneshot(post_completions("webchat/deepseek-chat", false))
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
    let v: Value = serde_json::from_str(&body_string(resp).await).unwrap();
    assert_eq!(v["error"]["type"], "service_unavailable");
    // 收尾：放掉占位 receiver 防 worker 侧无谓等待。
    let _ = rx;
}

#[tokio::test]
async fn worker_channel_closed_is_500() {
    let (tx, rx) = mpsc::channel::<TurnJob>(1);
    drop(rx);
    let app = test_app(WebChatConfig::default(), tx);
    let resp = app
        .oneshot(post_completions("webchat/deepseek-chat", false))
        .await
        .unwrap();
    assert_eq!(resp.status(), 500);
    let v: Value = serde_json::from_str(&body_string(resp).await).unwrap();
    assert_eq!(v["error"]["type"], "api_error");
}

#[tokio::test]
async fn auth_rejects_wrong_and_accepts_right_token() {
    let mut cfg = WebChatConfig::default();
    cfg.server.token = "secret".to_string();
    let (tx, _rx) = mpsc::channel::<TurnJob>(1);
    let app = test_app(cfg, tx);

    let req = Request::builder()
        .uri("/v1/models")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 401);

    let req = Request::builder()
        .uri("/v1/models")
        .header("authorization", "Bearer wrong")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 401);

    let req = Request::builder()
        .uri("/v1/models")
        .header("authorization", "Bearer secret")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), 200);
}

// ---------------------------------------------------------------------
// SSE 投影纯函数
// ---------------------------------------------------------------------

#[test]
fn project_phase_transitions() {
    use crate::gateway::SsePhase;
    // Delta → 停在 Normal（继续流）。
    let (_, next) = project(Some(TurnEvent::Delta("x".into())), "m", SsePhase::Normal);
    assert_eq!(next, SsePhase::Normal);
    // Done → DonePending。
    let (_, next) = project(Some(done("x")), "m", SsePhase::Normal);
    assert_eq!(next, SsePhase::DonePending);
    // Failed → 直接 Finished（无 [DONE] 步）。
    let (_, next) = project(
        Some(TurnEvent::Failed(WebChatError::upstream("x"))),
        "m",
        SsePhase::Normal,
    );
    assert_eq!(next, SsePhase::Finished);
    // DonePending 下收 None → Finished（[DONE] 哨兵步）。
    let (events, next) = project(None, "m", SsePhase::DonePending);
    assert_eq!(next, SsePhase::Finished);
    assert_eq!(events.len(), 1);
    // Finished 相位恒空（unfold 不再询问）。
    let (events, next) = project(Some(done("x")), "m", SsePhase::Finished);
    assert!(events.is_empty());
    assert_eq!(next, SsePhase::Finished);
}
