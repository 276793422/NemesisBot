//! WS 升级 drive-by 闸回归测试（BUG-20261130-093）。
//!
//! 浏览器对 WebSocket 握手不执行 CORS——引导凭据态（空/已知常量 token）
//! 下凭据闸形同虚设，任意网页都能向本机控制面发起 WS 握手并获得
//! 全量 WSAPI（含 approval.respond 自批审批卡 /ws/pty 直接 shell）。
//! 本文件钉死引导态 Origin 闸语义：
//!
//! - 引导态 + 跨源 Origin → 升级 403 拒绝
//! - 引导态 + 同源 Origin（Host 精确一致）→ 放行
//! - 引导态 + 回环别名 Origin（localhost vs 127.0.0.1 同端口）→ 放行
//! - 引导态 + 无 Origin（非浏览器客户端：SDK/CLI/测试工具）→ 放行
//! - 正式凭据态 + 跨源 Origin → 放行（token 即访问控制；闸关，
//!   反向代理/远程桥拓扑零影响）
//!
//! S26 注：升级请求不再携带凭据（URL/头均不收——凭据裁决在连接内
//! 首帧认证态机），握手层只剩 drive-by 闸；本文件只断言握手成败，
//! 首帧认证语义归 ws_auth / websocket_handler 各测试文件。
//!
//! 真实 axum 服务器 + tokio-tungstenite 客户端（s10b_tests 同款），
//! Origin 经自定义握手请求头注入。

use super::*;
use crate::api_handlers::AppState;
use crate::events::EventHub;
use crate::session::SessionManager;
use axum::Router;
use axum::routing::get;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;

fn make_state(auth_token: &str) -> Arc<AppState> {
    Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: auth_token.to_string(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: None,
        home: None,
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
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
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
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

async fn start_server(state: Arc<AppState>) -> std::net::SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = Router::new()
        .route("/ws", get(handle_websocket_upgrade))
        .with_state(state);
    tokio::spawn(async move {
        // BUG-20261206-086：与生产 server.rs 同形挂载（ConnectInfo 扩展在位）——
        // 裸 Router 形态下夹具与生产静默分叉，handler 一旦提取 ConnectInfo
        //（限流/审计）测试必 500。
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    addr
}

/// 带/不带 Origin 头的握手（S26：升级不带任何凭据——query 参数零语义）：
/// 返回 Err 时给出 HTTP 状态码（升级被拒）。
async fn connect_with_origin(
    addr: &std::net::SocketAddr,
    origin: Option<&str>,
) -> Result<
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
    u16,
> {
    let url = format!("ws://{}/ws", addr);
    let mut req = url.into_client_request().expect("build request");
    if let Some(o) = origin {
        req.headers_mut()
            .insert("Origin", HeaderValue::from_str(o).expect("origin header"));
    }
    match tokio_tungstenite::connect_async(req).await {
        Ok((stream, _)) => Ok(stream),
        Err(tokio_tungstenite::tungstenite::Error::Http(resp)) => Err(resp.status().as_u16()),
        Err(e) => panic!("unexpected handshake error: {e}"),
    }
}

/// 引导态 + 跨源 Origin：升级必须被拒（403）。
/// 钉 CSWSH/drive-by 主面——恶意网页携带自身域名 Origin 握手。
#[tokio::test]
async fn bootstrap_state_cross_origin_handshake_rejected() {
    let addr = start_server(make_state("")).await;
    let err = connect_with_origin(&addr, Some("http://evil.example")).await;
    assert_eq!(
        err.err(),
        Some(403),
        "bootstrap credential + cross-origin browser handshake must be rejected"
    );
}

/// 引导态 + 无 Origin（非浏览器客户端）：放行——SDK/CLI/测试工具零影响。
#[tokio::test]
async fn bootstrap_state_absent_origin_allowed() {
    let addr = start_server(make_state("")).await;
    let ws = connect_with_origin(&addr, None).await;
    assert!(ws.is_ok(), "absent Origin (non-browser client) must pass");
}

/// 引导态 + 同源 Origin（与 Host 头精确一致）：放行——浏览器直连 dashboard。
#[tokio::test]
async fn bootstrap_state_same_origin_allowed() {
    let addr = start_server(make_state("")).await;
    let origin = format!("http://{addr}");
    let ws = connect_with_origin(&addr, Some(&origin)).await;
    assert!(ws.is_ok(), "same-origin handshake must pass: {origin}");
}

/// 引导态 + 回环别名 Origin（localhost 页面 × 127.0.0.1 监听，同端口）：
/// 放行——同一监听的不同拼法；drive-by 页面 origin 是攻击者域名，
/// 永远不可能落在回环拼写上。
#[tokio::test]
async fn bootstrap_state_loopback_alias_origin_allowed() {
    let addr = start_server(make_state("")).await;
    let origin = format!("http://localhost:{}", addr.port());
    let ws = connect_with_origin(&addr, Some(&origin)).await;
    assert!(ws.is_ok(), "loopback alias handshake must pass: {origin}");
}

/// 正式凭据态 + 跨源 Origin：放行——token 即访问控制，闸关闭
/// （反向代理/远程桥拓扑 Origin≠Host 是合法形态，零影响）。
#[tokio::test]
async fn real_token_state_cross_origin_allowed() {
    let addr = start_server(make_state("secret-xyz")).await;
    let ws = connect_with_origin(&addr, Some("http://evil.example")).await;
    assert!(
        ws.is_ok(),
        "real credential state: token gate is the access control, origin gate must be off"
    );
}

/// 引导态 + 已知常量 token + 跨源 Origin：拒绝——常量 bootstrap 值与空值
/// 同属引导集（onboard 新装写入形态）。
#[tokio::test]
async fn bootstrap_constant_token_cross_origin_rejected() {
    let addr = start_server(make_state("276793422")).await;
    let err = connect_with_origin(&addr, Some("http://evil.example")).await;
    assert_eq!(
        err.err(),
        Some(403),
        "known-constant bootstrap token + evil origin must be rejected"
    );
}
