//! BUG-20261130-094：HTTP 控制面 drive-by 闸回归（auth_middleware 层）。
//!
//! R3473（BUG-20261130-093）只闸了 WS 升级面；REST 控制面同受
//! 「引导凭据 × 浏览器 drive-by」：CORS 预检放行依赖 config.cors.json
//! （`allow_localhost` 缺省 true = 任意本机端口 origin 可过预检）——
//! 引导态 token 是已知常量/空，预检闸虚设。S26 起 REST 面不收 `?token=`
//! 查询参数（免自定义头免预检的注入通道已整体拆除），凭据只走
//! X-Auth-Token/Bearer 头；本闸在 auth_middleware 内做服务端同源校验
//! （谓词与 WS 面同源 `bootstrap_driveby_allowed`），跑在 token 校验
//! **之前**——引导态持正确凭据头的跨源请求同样 403。零 workflow 依赖
//! （WebServerConfig 装配，无 feature 守卫——与 auth_tests 同款形态）。

use super::*;
use axum::http::HeaderValue;

/// 指定 auth_token 的 router + oneshot 请求（可选带 origin/host/x-auth-token
/// 头；完整 uri 已由调用方拼好）。
async fn driveby_oneshot(
    auth_token: &str,
    uri: &str,
    origin: Option<&str>,
    host: Option<&str>,
    token_header: Option<&str>,
) -> axum::response::Response {
    let config = WebServerConfig {
        auth_token: auth_token.to_string(),
        ..Default::default()
    };
    let app = WebServer::new(config).build_router();
    let mut builder = axum::http::Request::builder().uri(uri);
    if let Some(o) = origin {
        builder = builder.header("origin", HeaderValue::from_str(o).unwrap());
    }
    if let Some(h) = host {
        builder = builder.header("host", HeaderValue::from_str(h).unwrap());
    }
    if let Some(t) = token_header {
        builder = builder.header("x-auth-token", HeaderValue::from_str(t).unwrap());
    }
    use tower::ServiceExt;
    app.oneshot(builder.body(axum::body::Body::empty()).unwrap())
        .await
        .unwrap()
}

/// 红证主案例：引导常量态 + 任意本机端口 origin 跨源 + 正确凭据头
/// → 必须 403（闸在 token 校验之前，凭据正确与否不影响拒绝）。
/// 修复前：token 验证通过 → 200（drive-by 实通）。
#[tokio::test]
async fn driveby_bootstrap_cross_origin_localhost_port_rejected() {
    let resp = driveby_oneshot(
        nemesis_utils::bootstrap::BOOTSTRAP_WEB_TOKEN,
        "/api/status",
        Some("http://localhost:3000"),
        Some("127.0.0.1:49000"),
        Some(nemesis_utils::bootstrap::BOOTSTRAP_WEB_TOKEN),
    )
    .await;
    assert_eq!(
        resp.status(),
        403,
        "引导态 + 本机异端口 origin 的 drive-by 必须被服务端闸拒绝（不依赖 CORS）"
    );
}

/// S26 回归锁：`?token=` 查询参数形态（引导态正确值）也必须拒——query
/// 载体已移除（extract 视同缺 token）+ drive-by 闸先于 token 校验，
/// 双闸都拦（403；若只见 401 = 载体移除但闸序倒退）。
#[tokio::test]
async fn driveby_query_token_form_still_rejected() {
    let resp = driveby_oneshot(
        nemesis_utils::bootstrap::BOOTSTRAP_WEB_TOKEN,
        &format!(
            "/api/status?token={}",
            nemesis_utils::bootstrap::BOOTSTRAP_WEB_TOKEN
        ),
        Some("http://localhost:3000"),
        Some("127.0.0.1:49000"),
        None,
    )
    .await;
    assert_eq!(
        resp.status(),
        403,
        "query token 形态的跨源请求必须拒（S26 载体移除 + drive-by 闸前置）"
    );
}

/// 空引导态（模板缺省，verify_token 空放行）+ 跨源 → 闸拒 403；
/// 同形态无 origin（非浏览器客户端）→ 放行（既有 allow-all 语义不变）。
#[tokio::test]
async fn driveby_empty_token_cross_origin_rejected_absent_origin_open() {
    let rejected = driveby_oneshot(
        "",
        "/api/status",
        Some("http://evil.example"),
        Some("127.0.0.1:49000"),
        None,
    )
    .await;
    assert_eq!(
        rejected.status(),
        403,
        "空引导态跨源必须 403（否则空 token 放行 + drive-by = 全裸）"
    );
    let open = driveby_oneshot("", "/api/status", None, Some("127.0.0.1:49000"), None).await;
    assert_eq!(
        open.status(),
        200,
        "空引导态无 origin（非浏览器）保持既有放行"
    );
}

/// 引导态同源（精确一致）与回环别名（localhost↔127.0.0.1 同端口）放行
/// ——dashboard 正常流不受影响（凭据走 X-Auth-Token 头，S26 后唯一载体）。
#[tokio::test]
async fn driveby_bootstrap_same_origin_and_loopback_alias_pass() {
    let token = nemesis_utils::bootstrap::BOOTSTRAP_WEB_TOKEN;
    let exact = driveby_oneshot(
        token,
        "/api/status",
        Some("http://127.0.0.1:49000"),
        Some("127.0.0.1:49000"),
        Some(token),
    )
    .await;
    assert_eq!(exact.status(), 200, "精确同源放行");
    let alias = driveby_oneshot(
        token,
        "/api/status",
        Some("http://localhost:49000"),
        Some("127.0.0.1:49000"),
        Some(token),
    )
    .await;
    assert_eq!(
        alias.status(),
        200,
        "回环别名等价放行（dashboard 从 location 推导 WS/REST 地址）"
    );
    let absent = driveby_oneshot(
        token,
        "/api/status",
        None,
        Some("127.0.0.1:49000"),
        Some(token),
    )
    .await;
    assert_eq!(absent.status(), 200, "无 origin（非浏览器客户端）放行");
}

/// 正式凭据态闸关：跨源请求（持正确 token 头）照常放行——反代/远程拓扑零影响。
#[tokio::test]
async fn driveby_real_credential_gate_off() {
    let resp = driveby_oneshot(
        "real-secret",
        "/api/status",
        Some("http://localhost:3000"),
        Some("127.0.0.1:49000"),
        Some("real-secret"),
    )
    .await;
    assert_eq!(resp.status(), 200, "正式凭据态 token 即访问控制，闸必须关");
}
