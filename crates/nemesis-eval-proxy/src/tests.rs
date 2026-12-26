//! Tests: spin up a local mock "real endpoint" (axum), start the proxy
//! pointing at it, and verify pass-through + auth substitution + the
//! per-launch token gate.

use axum::Router;
use axum::body::Body;
use axum::http::StatusCode;
use axum::routing::{get, post};

/// 测试用的每启动 fake key（闸比对基准）。
const FAKE: &str = "eval-fake-key-test";

#[tokio::test]
async fn proxy_forwards_and_swaps_auth() {
    // Mock upstream: echoes back the Authorization header it received.
    let upstream = Router::new().route(
        "/v1/chat/completions",
        post(|headers: axum::http::HeaderMap| async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("<none>")
                .to_string();
            axum::Json(serde_json::json!({ "upstream_auth": auth }))
        }),
    );
    let upstream_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = upstream_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, upstream).await;
    });

    // Start the proxy pointing at the mock with a "real" key.
    let handle = crate::start(
        format!("http://127.0.0.1:{upstream_port}"),
        "sk-REAL-KEY".to_string(),
        FAKE.to_string(),
    )
    .await
    .unwrap();

    // Client call with the expected fake key through the proxy.
    let client = reqwest::Client::new();
    let resp = client
        .post(format!(
            "http://127.0.0.1:{}/v1/chat/completions",
            handle.port
        ))
        .header("authorization", format!("Bearer {FAKE}"))
        .json(&serde_json::json!({ "model": "test" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(
        body["upstream_auth"], "Bearer sk-REAL-KEY",
        "proxy must swap the fake key for a Bearer real key"
    );

    handle.shutdown().await;
}

// ==================== 每启动令牌闸 ====================

#[tokio::test]
async fn wrong_or_missing_token_is_401_without_upstream_contact() {
    // 上游计数器：闸必须拦在转发之前——401 请求绝不能触达上游。
    let hit = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hit_for_route = hit.clone();
    let upstream = Router::new().route(
        "/v1/anything",
        get(move || {
            let hit = hit_for_route.clone();
            async move {
                hit.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                "SHOULD_NOT_BE_REACHED"
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, upstream).await;
    });

    let handle = crate::start(
        format!("http://127.0.0.1:{port}"),
        "k".to_string(),
        FAKE.to_string(),
    )
    .await
    .unwrap();
    let client = reqwest::Client::new();
    let base = format!("http://127.0.0.1:{}/v1/anything", handle.port);

    // ① 错 key → 401
    let resp = client
        .get(&base)
        .header("authorization", "Bearer some-other-key")
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "wrong key must 401"
    );

    // ② 静态旧串（真实事故形态：硬编码 "eval-fake-key"）≠ 本次随机值 → 401
    let resp = client
        .get(&base)
        .header("authorization", "Bearer eval-fake-key")
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "stale static key must 401"
    );

    // ③ 无 auth 头 → 401（此前自动补真 key 放行，已移除）
    let resp = client.get(&base).send().await.unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::UNAUTHORIZED,
        "missing auth must 401"
    );

    // ④ x-api-key 形态带对 key → 过闸（Anthropic lane）
    let resp = client
        .get(&base)
        .header("x-api-key", FAKE)
        .send()
        .await
        .unwrap();
    assert_eq!(
        resp.status(),
        StatusCode::OK,
        "matching x-api-key must pass"
    );

    // 上游只被 ④ 触达一次——三个 401 全部拦在转发之前。
    assert_eq!(
        hit.load(std::sync::atomic::Ordering::Relaxed),
        1,
        "401'd requests must never reach the upstream"
    );

    handle.shutdown().await;
}

#[tokio::test]
async fn proxy_passes_query_and_path_verbatim() {
    let upstream = Router::new().route("/v1/anything", get(|| async { "PATH_OK" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, upstream).await;
    });

    let handle = crate::start(
        format!("http://127.0.0.1:{port}"),
        "k".to_string(),
        FAKE.to_string(),
    )
    .await
    .unwrap();

    let resp = reqwest::Client::new()
        .get(format!(
            "http://127.0.0.1:{}/v1/anything?x=1&y=2",
            handle.port
        ))
        .header("authorization", format!("Bearer {FAKE}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.text().await.unwrap(), "PATH_OK");

    handle.shutdown().await;
}

#[tokio::test]
async fn proxy_streaming_body_passthrough() {
    // Upstream returns a chunked body; the proxy must stream it through.
    let upstream = Router::new().route(
        "/v1/stream",
        post(|| async {
            Body::from_stream(futures::stream::iter(
                (0..5).map(|i| Ok::<_, std::io::Error>(format!("chunk{i};"))),
            ))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, upstream).await;
    });

    let handle = crate::start(
        format!("http://127.0.0.1:{port}"),
        "k".to_string(),
        FAKE.to_string(),
    )
    .await
    .unwrap();

    let resp = reqwest::Client::new()
        .post(format!("http://127.0.0.1:{}/v1/stream", handle.port))
        .header("authorization", format!("Bearer {FAKE}"))
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let text = resp.text().await.unwrap();
    assert_eq!(text, "chunk0;chunk1;chunk2;chunk3;chunk4;");

    handle.shutdown().await;
}

// ==================== 补覆盖：api_base / 上游不可达 502 分支 / x-api-key 裸 key 替换 ====================
// 对应 llvm-cov 未达行：64-66（api_base 格式）、136-141（forward 失败 → 502）、
// 182（x-api-key 分支携带【裸】真 key）。全部走本地回环，无外网依赖。

#[tokio::test]
async fn api_base_returns_bare_local_root() {
    // start() 是纯被动代理，构造时不连上游；上游地址给个不可达值也无妨
    let handle = crate::start(
        "http://127.0.0.1:1".to_string(),
        "k".to_string(),
        FAKE.to_string(),
    )
    .await
    .unwrap();
    assert!(handle.port > 0, "proxy should listen on a real port");
    assert_eq!(
        handle.api_base(),
        format!("http://127.0.0.1:{}", handle.port),
        "api_base must be the bare proxy root (callers mirror the real base's path onto it)"
    );
    handle.shutdown().await;
}

/// BUG-20261106-027 合成锁：真实 base 带 path（Zhipu 预设 `/api/paas/v4`
/// 形态）时，「盒内 base = api_base() + 真实 base path」发出的请求必须
/// 原样落进「origin + path + lane 后缀」——镜像组合的端到端不变量。
#[tokio::test]
async fn pathful_real_base_mirror_composition() {
    let upstream = Router::new().route(
        "/api/paas/v4/chat/completions",
        post(|| async { "ZHIPU_PATH_OK" }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, upstream).await;
    });

    // eval.rs 组合：proxy real_base = origin（无 path）。
    let handle = crate::start(
        format!("http://127.0.0.1:{upstream_port}"),
        "k".to_string(),
        FAKE.to_string(),
    )
    .await
    .unwrap();
    // 盒内 base = 代理根 + 真实 base 的 path；盒内 lane 拼 /chat/completions。
    let box_base = format!("{}/api/paas/v4", handle.api_base());
    let resp = reqwest::Client::new()
        .post(format!("{box_base}/chat/completions"))
        .header("authorization", format!("Bearer {FAKE}"))
        .body("")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.text().await.unwrap(), "ZHIPU_PATH_OK");

    handle.shutdown().await;
}

#[tokio::test]
async fn unreachable_upstream_returns_bad_gateway() {
    // 挑一个保证无监听的回环端口：bind:0 后立刻 drop → 转发必被拒绝（确定性失败）
    let dead = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead.local_addr().unwrap().port();
    drop(dead);

    let handle = crate::start(
        format!("http://127.0.0.1:{dead_port}"),
        "k".to_string(),
        FAKE.to_string(),
    )
    .await
    .unwrap();

    let resp = reqwest::Client::new()
        .get(format!("http://127.0.0.1:{}/v1/whatever", handle.port))
        .header("authorization", format!("Bearer {FAKE}"))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_GATEWAY);
    let body = resp.text().await.unwrap();
    assert!(
        body.starts_with("eval-proxy:"),
        "error body should carry the proxy prefix, got: {body}"
    );

    handle.shutdown().await;
}

#[tokio::test]
async fn x_api_key_swapped_to_bare_real_key() {
    // 上游回显它实际收到的两个 auth 头，验证替换语义：
    // authorization → "Bearer <real>"；x-api-key → <real>（裸 key，非 Bearer）
    let upstream = Router::new().route(
        "/v1/echo",
        post(|headers: axum::http::HeaderMap| async move {
            let auth = headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("<none>")
                .to_string();
            let xkey = headers
                .get("x-api-key")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("<none>")
                .to_string();
            axum::Json(serde_json::json!({ "auth": auth, "xkey": xkey }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, upstream).await;
    });

    let handle = crate::start(
        format!("http://127.0.0.1:{port}"),
        "sk-REAL".to_string(),
        FAKE.to_string(),
    )
    .await
    .unwrap();
    let url = format!("http://127.0.0.1:{}/v1/echo", handle.port);
    let client = reqwest::Client::new();

    // ① 只带 x-api-key：换成裸真 key（非 Bearer），且不额外注入 authorization
    let body: serde_json::Value = client
        .post(&url)
        .header("x-api-key", FAKE)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        body["xkey"], "sk-REAL",
        "x-api-key must carry the bare real key"
    );
    assert_eq!(
        body["auth"], "<none>",
        "no authorization should be injected"
    );

    // ② 两个头都带：authorization → Bearer 真 key；x-api-key → 裸真 key
    let body: serde_json::Value = client
        .post(&url)
        .header("authorization", format!("Bearer {FAKE}"))
        .header("x-api-key", FAKE)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["auth"], "Bearer sk-REAL");
    assert_eq!(body["xkey"], "sk-REAL");

    handle.shutdown().await;
}

#[tokio::test]
async fn empty_expected_key_fails_closed() {
    // BUG-20261226-031 防御臂：expected 为空时闸必须 fail-closed（旧裸 ==
    // 形态下 Some("") == "" 会放行）。生产生成方（eval.rs UUID simple）恒
    // 非空，此臂是结构性兜底——与 events webhook / share 前置空闸同族纪律。
    let upstream = Router::new().route("/v1/anything", get(|| async { "SHOULD_NOT_BE_REACHED" }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, upstream).await;
    });

    let handle = crate::start(
        format!("http://127.0.0.1:{upstream_port}"),
        "sk-REAL".to_string(),
        String::new(),
    )
    .await
    .unwrap();

    let client = reqwest::Client::new();
    for auth in ["", "Bearer ", format!("Bearer {FAKE}").as_str()] {
        let resp = client
            .post(format!("http://127.0.0.1:{}/v1/anything", handle.port))
            .header("authorization", auth)
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNAUTHORIZED,
            "空 expected 对任何 client key 都必须 401 (auth={auth:?})"
        );
    }
    handle.shutdown().await;
}
