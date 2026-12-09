//! OAuth2 provider configuration and authentication flows.
//!
//! Supports browser-based OAuth, device code flow, and token refresh.

use crate::pkce::PkceCodes;
use crate::token::AuthCredential;

use base64::Engine;
use chrono::Local;
use std::collections::HashMap;
use std::time::Duration;

/// 默认请求超时（秒）；`request_timeout_secs == 0` 视作缺省。
const DEFAULT_REQUEST_TIMEOUT_SECS: u64 = 30;

/// 单个回调连接的墙钟上限（横向同族）：真浏览器连上即发
/// GET，10s 上限只淘汰静默/挂死连接（本地扫描、健康检查），不伤真回调。
const CALLBACK_CONN_TIMEOUT: Duration = Duration::from_secs(10);

/// 单个回调请求的累计读取上限（read-cap 纪律同族）：读循环必须带帽
/// 防异常本地客户端灌流。请求行 + 常规头远低于此值。
const CALLBACK_REQUEST_CAP: usize = 64 * 1024;

/// OAuth 成功响应体读取上限（BUG-20261123-043）：device-code / refresh /
/// exchange / poll 四个成功体统一有帽读（`http_cap::read_body_capped` 单一
/// 真相源）。错误体已有 `read_error_body` 256KB 帽（read-cap 纪律同族）；
/// 成功体旧形态无帽 `.text()`/`.bytes()` 是 273/005 横扫的漏网残留——
/// 恶意/失控 issuer 可在 parse 前把任意大 body 灌进内存。合法 token 响应
/// KB 级，1MB 宽裕。
const OAUTH_BODY_LIMIT: u64 = 1024 * 1024;

/// 带 bounded 超时的共享 HTTP client（a：reqwest 默认
/// client 零超时，挂死端点会让 `auth login` 无限卡住）。
///
/// 构建失败 fail-closed 诚实报错（BUG-20261114-040）：不再
/// `unwrap_or_default()` 静默回落零超时默认 client——那会把本函数
/// 要封闭的挂死面原样重新打开。构建失败不是纯理论形态（rustls
/// CryptoProvider 歧义等，本 workspace reqwest 走 rustls-tls，实测
/// 见 BUG-20261114-037）；四调用点均为 `Result<_, String>`，错误
/// 语义与「0 视作缺省、不允许 0=不限」的配置契约同向。
fn http_client(cfg: &OAuthProviderConfig) -> Result<reqwest::Client, String> {
    let secs = resolve_timeout_secs(cfg.request_timeout_secs);
    reqwest::Client::builder()
        .timeout(Duration::from_secs(secs))
        // 凭据随重定向跨主机泄漏防线（BUG-20261117-075；单一真相源
        // `nemesis_utils::http_redirect`——同源跟随/跨源终停）：refresh /
        // code 交换 / device 轮询把 refresh_token / code_verifier /
        // device_code 放请求体，reqwest 默认策略对跨主机 307/308 保方法
        // 转发 body、自定义头原样带去目标主机——凭据直接出站。provider
        // 六 lane / channels / MCP / search 均已挂同款策略，本函数是凭据
        // lane 家族横向扫的最后一个漏网点。
        .redirect(nemesis_utils::http_redirect::no_cross_host_redirect_policy())
        .build()
        .map_err(|e| {
            format!(
                "OAuth HTTP client build failed (refusing zero-timeout default client, \
                 which would hang auth flows indefinitely): {}",
                e
            )
        })
}

/// 请求超时解析：`0` 视作缺省（30s）。配置契约明令不允许 0=不限
/// （重新打开挂死面），见 `OAuthProviderConfig::request_timeout_secs`。
fn resolve_timeout_secs(request_timeout_secs: u64) -> u64 {
    if request_timeout_secs == 0 {
        DEFAULT_REQUEST_TIMEOUT_SECS
    } else {
        request_timeout_secs
    }
}

/// OAuth provider configuration.
#[derive(Debug, Clone)]
pub struct OAuthProviderConfig {
    pub issuer: String,
    pub client_id: String,
    pub scopes: String,
    pub originator: String,
    pub port: u16,
    /// 单个 HTTP 请求的墙钟超时（秒）。reqwest 默认 client 零超时——端点
    /// 接受连接但不响应时 `auth login` 会无限挂死（15 分钟 device-flow
    /// deadline 只罩轮询循环，罩不住首个请求与 token 交换）。
    /// 0 视作缺省（30s），不允许 0=不限（那会重新打开挂死面）。
    pub request_timeout_secs: u64,
}

impl OAuthProviderConfig {
    /// OpenAI OAuth configuration.
    pub fn openai() -> Self {
        Self {
            issuer: "https://auth.openai.com".to_string(),
            client_id: "app_EMoamEEZ73f0CkXaXp7hrann".to_string(),
            scopes: "openid profile email offline_access".to_string(),
            originator: "nemesisbot".to_string(),
            port: 1455,
            request_timeout_secs: 30,
        }
    }

    /// Build the authorization URL.
    pub fn build_authorize_url(&self, pkce: &PkceCodes, state: &str, redirect_uri: &str) -> String {
        build_authorize_url(self, pkce, state, redirect_uri)
    }

    /// Browser-based OAuth login flow.
    ///
    /// Starts a local HTTP server on the configured port, opens the browser
    /// for the user to authenticate, waits for the callback, and exchanges
    /// the authorization code for tokens.
    pub async fn login_browser(&self) -> Result<AuthCredential, String> {
        let pkce = crate::pkce::generate_pkce();
        let state = generate_state();

        let redirect_uri = format!("http://localhost:{}/auth/callback", self.port);
        let auth_url = self.build_authorize_url(&pkce, &state, &redirect_uri);

        // Start local callback server
        let listener = tokio::net::TcpListener::bind(format!("127.0.0.1:{}", self.port))
            .await
            .map_err(|e| format!("starting callback server on port {}: {}", self.port, e))?;

        println!("Open this URL to authenticate:\n\n{}\n", auth_url);

        if let Err(e) = open_browser_impl(&auth_url) {
            println!(
                "Could not open browser automatically ({}).\nPlease open this URL manually:\n\n{}\n",
                e, auth_url
            );
        }

        println!("If you're running in a headless environment, use device code flow instead.");
        println!("Waiting for authentication in browser...");

        // Wait for callback with 5-minute timeout
        let result = tokio::time::timeout(std::time::Duration::from_secs(300), async {
            self.wait_for_callback(&listener, &state).await
        })
        .await
        .map_err(|_| "authentication timed out after 5 minutes".to_string())??;

        // Exchange authorization code for tokens
        self.exchange_code_for_tokens_impl(&result, &pkce.code_verifier, &redirect_uri)
            .await
    }

    /// Device code OAuth login flow.
    ///
    /// Requests a device code, displays it for the user, and polls
    /// until the user authorizes the request.
    pub async fn login_device_code(&self) -> Result<AuthCredential, String> {
        let client = http_client(self)?;

        // Request device code
        let resp = client
            .post(format!("{}/api/accounts/deviceauth/usercode", self.issuer))
            .json(&serde_json::json!({ "client_id": self.client_id }))
            .send()
            .await
            .map_err(|e| {
                format!(
                    "requesting device code: {}",
                    nemesis_utils::http_redact::reqwest_error_for_log(&e)
                )
            })?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(format!("device code request failed: {}", body));
        }

        // BUG-20261123-043：成功体有帽读（read-cap 纪律同族）。
        let body_bytes = nemesis_utils::http_cap::read_body_capped(resp, OAUTH_BODY_LIMIT)
            .await
            .map_err(|e| format!("reading device code response: {e}"))?;
        let body = String::from_utf8_lossy(&body_bytes).into_owned();

        let device_resp = parse_device_code_response(&body)?;

        println!(
            "\nTo authenticate, open this URL in your browser:\n\n  {}/codex/device\n\nThen enter this code: {}\n\nWaiting for authentication...\n",
            self.issuer, device_resp.user_code
        );

        // Poll for 15 minutes
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(900);
        let client = &client;
        let device_auth_id = &device_resp.device_auth_id;
        let user_code = &device_resp.user_code;
        Self::device_code_poll_loop(
            || self.poll_device_code_impl(client, device_auth_id, user_code),
            device_resp.interval as i64,
            deadline,
        )
        .await
    }

    /// 设备码轮询循环（从 [`Self::login_device_code`] 抽出以便单测——poll
    /// 抽象为闭包参数：生产传 HTTP 轮询实现，测试传桩）。
    async fn device_code_poll_loop<P, Fut>(
        mut poll: P,
        interval_hint_secs: i64,
        deadline: std::time::Instant,
    ) -> Result<AuthCredential, String>
    where
        P: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<Option<AuthCredential>, String>>,
    {
        let interval = if interval_hint_secs < 1 {
            5u64
        } else {
            interval_hint_secs as u64
        };
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(interval));
        // 默认 Burst 会在挂起恢复后把错过的 tick 逐个补发
        // ——token 端点被密集轮询（OAuth 服务器对此限流/锁流）。Delay 从
        // 当前时刻重排。
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err("device code authentication timed out after 15 minutes".to_string());
            }
            // 轮询等待必须被剩余 deadline 有界化。裸
            // tick.tick().await 在间隔 ≥ 剩余时间（间隔是远端可控值：原始
            // i32 上限 ≈68 年；parse_flexible_int 的 i64→i32 截断同样可造
            // 出荒谬大值）时永久挂起——deadline 只在 loop 顶检查，await
            // 期间不生效，15 分钟期限形同虚设。等待封顶后，timeout 触发
            // continue → loop 顶 deadline 检查负责给出超时终态。
            let wait = bounded_poll_wait(std::time::Duration::from_secs(interval), remaining);
            if tokio::time::timeout(wait, tick.tick()).await.is_err() {
                continue;
            }
            match poll().await {
                Ok(Some(cred)) => return Ok(cred),
                Ok(None) => continue, // Still pending
                Err(_) => continue,   // Transient error, keep polling
            }
        }
    }

    /// Refresh an access token using a refresh token.
    pub async fn refresh_access_token(
        &self,
        cred: &AuthCredential,
    ) -> Result<AuthCredential, String> {
        let refresh_token = cred
            .refresh_token
            .as_ref()
            .ok_or_else(|| "no refresh token available".to_string())?;

        if refresh_token.is_empty() {
            return Err("no refresh token available".to_string());
        }

        let client = http_client(self)?;
        let params = [
            ("client_id", self.client_id.as_str()),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token.as_str()),
            ("scope", "openid profile email"),
        ];

        let resp = client
            .post(format!("{}/oauth/token", self.issuer))
            .form(&params)
            .send()
            .await
            .map_err(|e| {
                format!(
                    "refreshing token: {}",
                    nemesis_utils::http_redact::reqwest_error_for_log(&e)
                )
            })?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(format!("token refresh failed: {}", body));
        }

        // BUG-20261123-043：成功体有帽读（read-cap 纪律同族）。
        let body = nemesis_utils::http_cap::read_body_capped(resp, OAUTH_BODY_LIMIT)
            .await
            .map_err(|e| format!("reading refresh response: {e}"))?;

        let mut refreshed = parse_token_response_impl(&body, &cred.provider)?;

        // Preserve refresh token if not returned
        if refreshed
            .refresh_token
            .as_ref()
            .is_none_or(|t| t.is_empty())
        {
            refreshed.refresh_token = Some(refresh_token.clone());
        }
        // Preserve account_id if not returned
        if refreshed.account_id.as_ref().is_none_or(|t| t.is_empty()) {
            refreshed.account_id = cred.account_id.clone();
        }

        Ok(refreshed)
    }

    // ---- Private helpers ----

    /// Wait for the OAuth callback on the local HTTP server.
    ///
    /// 坏连接只淘汰该次连接（accept 错误 / 传输层读错误 /
    /// state 不匹配 / 响应写出失败），warn 后继续监听——5 分钟窗口内任何
    /// 本地进程敲端口（扫描、健康检查、陈旧回调标签页）都不该能打死整个
    /// 登录流程；旧实现一次坏连接即整体 Err 退出。唯一完成路径 = state
    /// 精确匹配 + code 在手；用户显式拒绝（合法 state 的 error 回调）保持
    /// 终态。外层 `login_browser` 的 300s 超时兜底，继续监听不会无界空转。
    async fn wait_for_callback(
        &self,
        listener: &tokio::net::TcpListener,
        expected_state: &str,
    ) -> Result<String, String> {
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(v) => v,
                // accept 常见 per-connection 瞬态（连接在 accept 前被对端
                // 重置等），继续收下一个；外层超时兜底。退避（
                // BUG-20261122-019）：300s 窗口内的 RST 风暴（本地扫描/
                // 健康检查连后即 RST）无退避 continue 就是热自旋。
                Err(e) => {
                    tracing::warn!(error = %e, "[oauth] callback accept failed, continuing");
                    tokio::time::sleep(nemesis_utils::accept_retry::accept_error_backoff(&e)).await;
                    continue;
                }
            };

            // （横向同族）：单连接墙钟上限——旧实现内联
            // await handle_callback，静默连接（本地扫描/健康检查敲端口不发
            // 数据）会把循环挂死到外层 300s 超时，期间真浏览器回调全部无法
            // 被服务；超时按 per-connection 淘汰，继续监听。
            let outcome = tokio::time::timeout(
                CALLBACK_CONN_TIMEOUT,
                self.handle_callback(stream, expected_state),
            )
            .await;
            match outcome {
                Err(_elapsed) => {
                    tracing::warn!("[oauth] callback connection stalled past timeout, continuing");
                    continue;
                }
                Ok(Ok(Some(code))) => return Ok(code),
                Ok(Ok(None)) => continue, // Not the callback path, keep listening
                Ok(Err(CallbackFailure::PerConnection(e))) => {
                    tracing::warn!(error = %e, "[oauth] callback connection failed, continuing");
                    continue;
                }
                Ok(Err(CallbackFailure::Terminal(e))) => return Err(e),
            }
        }
    }

    /// Handle a single callback HTTP request.
    async fn handle_callback(
        &self,
        mut stream: tokio::net::TcpStream,
        expected_state: &str,
    ) -> Result<Option<String>, CallbackFailure> {
        use tokio::io::AsyncReadExt;
        use tokio::io::AsyncWriteExt;

        // 请求读取必须循环到头块终结（\r\n\r\n）或 EOF——TCP 无消息边界，
        // 单次 read 可能只拿到请求行前缀（如 "GET /auth/callb"），半截请求
        // 按完整解析 → 路径不匹配 → 连接被静默丢弃（无任何响应，浏览器只
        // 见 ERR_EMPTY_RESPONSE），真回调被无声吞掉（BUG-20261121-039）。
        // 帽 CALLBACK_REQUEST_CAP 防异常客户端灌流；10s 单连接墙钟上限
        // （CALLBACK_CONN_TIMEOUT）在外层已有界化整个循环。
        let mut buf: Vec<u8> = Vec::with_capacity(4096);
        loop {
            let mut chunk = [0u8; 4096];
            let n = stream.read(&mut chunk).await.map_err(|e| {
                CallbackFailure::PerConnection(format!("reading callback request: {}", e))
            })?;
            if n == 0 {
                break; // EOF：解析手头已有数据（请求行可能已完整）
            }
            buf.extend_from_slice(&chunk[..n]);
            if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() >= CALLBACK_REQUEST_CAP {
                break;
            }
        }

        let request = String::from_utf8_lossy(&buf);

        // Parse the HTTP request line: GET /auth/callback?code=...&state=... HTTP/1.1
        let request_line = request.lines().next().unwrap_or("");
        if !request_line.starts_with("GET ") {
            return Ok(None); // Not a GET request, ignore
        }

        // Extract path with query string
        let parts: Vec<&str> = request_line.split_whitespace().collect();
        if parts.len() < 2 {
            return Ok(None);
        }

        let uri = parts[1];
        if !uri.starts_with("/auth/callback") {
            return Ok(None);
        }

        // Parse query parameters
        let query_str = uri.split('?').nth(1).unwrap_or("");
        let params = parse_query_params(query_str);

        // 响应一律 best-effort：对端提前关连接导致的写出失败不改变结论
        // （code 已到手不该因回显失败作废；拒绝/终态也不因回显失败升级）。
        if params.get("state").is_none_or(|s| s != expected_state) {
            // state 不匹配只拒绝本次连接（RFC 6749 的
            // CSRF 防御语义是丢弃伪造请求，不是终止等待真回调）。
            let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Type: text/html\r\n\r\n<html><body><h2>State mismatch</h2></body></html>").await;
            let _ = stream.flush().await;
            return Err(CallbackFailure::PerConnection("state mismatch".to_string()));
        }
        if let Some(code) = params.get("code") {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\n\r\n<html><body><h2>Authentication successful!</h2><p>You can close this window.</p></body></html>").await;
            let _ = stream.flush().await;
            return Ok(Some(code.clone()));
        }
        let error_msg = params.get("error").cloned().unwrap_or_default();
        // 头块必须 \r\n\r\n 终结（同函数另两臂 348/353
        // 均正确，唯独此臂漏一个 \r\n——body 并进头块，浏览器等不到头块
        // 结束，连接关闭后渲染不出提示页，只见空响应错误）。
        let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Type: text/html\r\n\r\n<html><body><h2>No authorization code received</h2></body></html>").await;
        let _ = stream.flush().await;
        // 合法 state 下的 error 回调（如 access_denied）= 用户显式决定，
        // 终止整个流程让用户拿到反馈。
        Err(CallbackFailure::Terminal(format!(
            "no code received: {}",
            error_msg
        )))
    }

    /// Exchange an authorization code for tokens.
    async fn exchange_code_for_tokens_impl(
        &self,
        code: &str,
        code_verifier: &str,
        redirect_uri: &str,
    ) -> Result<AuthCredential, String> {
        let client = http_client(self)?;
        let params = [
            ("grant_type", "authorization_code".to_string()),
            ("code", code.to_string()),
            ("redirect_uri", redirect_uri.to_string()),
            ("client_id", self.client_id.clone()),
            ("code_verifier", code_verifier.to_string()),
        ];

        let resp = client
            .post(format!("{}/oauth/token", self.issuer))
            .form(&params)
            .send()
            .await
            .map_err(|e| {
                format!(
                    "exchanging code for tokens: {}",
                    nemesis_utils::http_redact::reqwest_error_for_log(&e)
                )
            })?;

        if !resp.status().is_success() {
            let body = nemesis_utils::http_cap::read_error_body(resp).await;
            return Err(format!("token exchange failed: {}", body));
        }

        // BUG-20261123-043：成功体有帽读（read-cap 纪律同族）。
        let body = nemesis_utils::http_cap::read_body_capped(resp, OAUTH_BODY_LIMIT)
            .await
            .map_err(|e| format!("reading token response: {e}"))?;

        parse_token_response_impl(&body, "openai")
    }

    /// Poll the device code token endpoint.
    async fn poll_device_code_impl(
        &self,
        client: &reqwest::Client,
        device_auth_id: &str,
        user_code: &str,
    ) -> Result<Option<AuthCredential>, String> {
        let resp = client
            .post(format!("{}/api/accounts/deviceauth/token", self.issuer))
            .json(&serde_json::json!({
                "device_auth_id": device_auth_id,
                "user_code": user_code,
            }))
            .send()
            .await
            .map_err(|_| "poll request failed".to_string())?;

        if !resp.status().is_success() {
            return Ok(None); // Still pending
        }

        // BUG-20261123-043：成功体有帽读（read-cap 纪律同族）。
        let body_bytes = nemesis_utils::http_cap::read_body_capped(resp, OAUTH_BODY_LIMIT)
            .await
            .map_err(|e| format!("reading poll response: {e}"))?;
        let body = String::from_utf8_lossy(&body_bytes).into_owned();

        let token_resp: DeviceTokenResponse = serde_json::from_str(&body)
            .map_err(|e| format!("parsing device token response: {}", e))?;

        let redirect_uri = format!("{}/deviceauth/callback", self.issuer);
        let cred = self
            .exchange_code_for_tokens_impl(
                &token_resp.authorization_code,
                &token_resp.code_verifier,
                &redirect_uri,
            )
            .await?;

        Ok(Some(cred))
    }
}

// ---------------------------------------------------------------------------
// Standalone functions (matching Go's public API)
// ---------------------------------------------------------------------------

/// Returns the default OpenAI OAuth provider configuration.
///
/// Mirrors Go's `OpenAIOAuthConfig()`.
pub fn open_ai_oauth_config() -> OAuthProviderConfig {
    OAuthProviderConfig::openai()
}

/// Browser-based OAuth login flow.
///
/// Starts a local HTTP server on the configured port, opens the browser
/// for the user to authenticate, waits for the callback, and exchanges
/// the authorization code for tokens.
///
/// Mirrors Go's `LoginBrowser(cfg)`.
pub async fn login_browser(cfg: &OAuthProviderConfig) -> Result<AuthCredential, String> {
    cfg.login_browser().await
}

/// Device code OAuth login flow.
///
/// Requests a device code, displays it for the user, and polls
/// until the user authorizes the request.
///
/// Mirrors Go's `LoginDeviceCode(cfg)`.
pub async fn login_device_code(cfg: &OAuthProviderConfig) -> Result<AuthCredential, String> {
    cfg.login_device_code().await
}

/// Poll the device code token endpoint once.
///
/// Returns `Ok(Some(credential))` on success, `Ok(None)` if still pending.
///
/// Mirrors Go's `pollDeviceCode(cfg, deviceAuthID, userCode)`.
pub async fn poll_device_code(
    cfg: &OAuthProviderConfig,
    device_auth_id: &str,
    user_code: &str,
) -> Result<Option<AuthCredential>, String> {
    let client = http_client(cfg)?;
    cfg.poll_device_code_impl(&client, device_auth_id, user_code)
        .await
}

/// Refresh an access token using a refresh token.
///
/// Mirrors Go's `RefreshAccessToken(cred, cfg)`.
pub async fn refresh_access_token(
    cred: &AuthCredential,
    cfg: &OAuthProviderConfig,
) -> Result<AuthCredential, String> {
    cfg.refresh_access_token(cred).await
}

/// Build the OAuth authorization URL.
///
/// Includes OpenAI-specific parameters (`id_token_add_organizations`,
/// `codex_cli_simplified_flow`) matching Go's `BuildAuthorizeURL`.
///
/// Mirrors Go's `BuildAuthorizeURL(cfg, pkce, state, redirectURI)`.
pub fn build_authorize_url(
    cfg: &OAuthProviderConfig,
    pkce: &PkceCodes,
    state: &str,
    redirect_uri: &str,
) -> String {
    let mut params = vec![
        ("response_type", "code".to_string()),
        ("client_id", cfg.client_id.clone()),
        ("redirect_uri", redirect_uri.to_string()),
        ("scope", cfg.scopes.clone()),
        ("code_challenge", pkce.code_challenge.clone()),
        ("code_challenge_method", "S256".to_string()),
        ("id_token_add_organizations", "true".to_string()),
        ("codex_cli_simplified_flow", "true".to_string()),
        ("state", state.to_string()),
    ];
    if !cfg.originator.is_empty() {
        params.push(("originator", cfg.originator.clone()));
    }

    let query: String = params
        .iter()
        .map(|(k, v)| format!("{}={}", k, url_encode(v)))
        .collect::<Vec<_>>()
        .join("&");

    format!("{}/oauth/authorize?{}", cfg.issuer, query)
}

/// Exchange an authorization code for tokens.
///
/// Mirrors Go's `exchangeCodeForTokens(cfg, code, codeVerifier, redirectURI)`.
pub async fn exchange_code_for_tokens(
    cfg: &OAuthProviderConfig,
    code: &str,
    code_verifier: &str,
    redirect_uri: &str,
) -> Result<AuthCredential, String> {
    cfg.exchange_code_for_tokens_impl(code, code_verifier, redirect_uri)
        .await
}

/// Parse a token response body into an AuthCredential.
///
/// Mirrors Go's `parseTokenResponse(body, provider)`.
pub fn parse_token_response(body: &[u8], provider: &str) -> Result<AuthCredential, String> {
    parse_token_response_impl(body, provider)
}

/// Extract account ID from a JWT token's claims.
///
/// Returns an empty string if no account ID is found.
/// Mirrors Go's `extractAccountID(token)`.
pub fn extract_account_id(token: &str) -> String {
    extract_account_id_impl(token).unwrap_or_default()
}

/// Parse JWT claims from a token string.
///
/// Returns a HashMap of claim name to JSON value.
/// Mirrors Go's `parseJWTClaims(token)`.
pub fn parse_jwt_claims(token: &str) -> Result<HashMap<String, serde_json::Value>, String> {
    let value = parse_jwt_claims_impl(token)?;
    let map = value
        .as_object()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .collect();
    Ok(map)
}

/// Open a URL in the default browser.
///
/// Mirrors Go's `openBrowser(url)`.
pub fn open_browser(url: &str) -> Result<(), String> {
    open_browser_impl(url)
}

/// Device code response from the API.
///
/// Public type matching Go's `deviceCodeResponse`.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct DeviceCodeResponse {
    /// Device authorization ID.
    #[serde(rename = "device_auth_id")]
    pub device_auth_id: String,
    /// User code to enter in the browser.
    #[serde(rename = "user_code")]
    pub user_code: String,
    /// Polling interval in seconds.
    #[serde(default)]
    pub interval: i32,
}

// ---------------------------------------------------------------------------
// Private types
// ---------------------------------------------------------------------------

/// Device token poll response.
#[derive(serde::Deserialize)]
struct DeviceTokenResponse {
    #[serde(rename = "authorization_code")]
    authorization_code: String,
    #[serde(rename = "code_verifier")]
    code_verifier: String,
}

// BUG-20261207-010:authorization_code/code_verifier 是凭据材料,
// Debug 手写脱敏(SEC-002 纪律)。
impl std::fmt::Debug for DeviceTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let redact = |s: &str| {
            if s.is_empty() {
                "<empty>"
            } else {
                "<redacted>"
            }
        };
        f.debug_struct("DeviceTokenResponse")
            .field("authorization_code", &redact(&self.authorization_code))
            .field("code_verifier", &redact(&self.code_verifier))
            .finish()
    }
}

/// Parsed device code response with flexible interval parsing.
#[derive(Debug)]
struct ParsedDeviceCode {
    device_auth_id: String,
    user_code: String,
    interval: i32,
}

/// 单次回调连接的失败分类。
enum CallbackFailure {
    /// 只淘汰本次连接（accept/读/写 IO 错误、state 不匹配）——继续监听
    /// 等真回调。
    PerConnection(String),
    /// 终态（合法 state 下的 error 回调 / 无 code）——终止整个登录流程。
    Terminal(String),
}

/// Parse the device code API response, handling flexible `interval` field.
fn parse_device_code_response(body: &str) -> Result<ParsedDeviceCode, String> {
    let raw: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("parsing device code response: {}", e))?;

    let device_auth_id = raw["device_auth_id"].as_str().unwrap_or("").to_string();
    let user_code = raw["user_code"].as_str().unwrap_or("").to_string();
    if device_auth_id.is_empty() || user_code.is_empty() {
        return Err(
            "device code response missing device_auth_id/user_code (malformed response)"
                .to_string(),
        );
    }
    let interval = parse_flexible_int(&raw["interval"]);

    Ok(ParsedDeviceCode {
        device_auth_id,
        user_code,
        interval,
    })
}

/// Parse an integer that may be a number or a string.
fn parse_flexible_int(val: &serde_json::Value) -> i32 {
    match val {
        serde_json::Value::Number(n) => n.as_i64().unwrap_or(0) as i32,
        serde_json::Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// 轮询等待时长必须有界——远端可控的轮询间隔（原始
/// i32 ≈68 年上限 / i64→i32 截断荒谬值）不得把等待推出 15 分钟 deadline。
/// 契约：返回值 ≤ remaining 恒成立（旧公式 `Duration::from_secs(interval)`
/// 无此上界）；剩余时间耗尽返回零（loop 顶 deadline 检查随即给出终态，
/// 不会自旋）。
fn bounded_poll_wait(
    interval: std::time::Duration,
    remaining: std::time::Duration,
) -> std::time::Duration {
    interval.min(remaining)
}

/// Parse a token response body into an AuthCredential.
fn parse_token_response_impl(body: &[u8], provider: &str) -> Result<AuthCredential, String> {
    let resp: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("parsing token response: {}", e))?;

    let access_token = resp["access_token"].as_str().unwrap_or("").to_string();

    if access_token.is_empty() {
        return Err("no access token in response".to_string());
    }

    let refresh_token = resp["refresh_token"].as_str().map(|s| s.to_string());
    let expires_in = resp["expires_in"].as_u64().unwrap_or(0);
    let id_token = resp["id_token"].as_str().unwrap_or("").to_string();

    // expires_in 是远端可控值，三层坏带全部诚实落「无过期」（与响应缺
    // expires_in 同语义）：① `as i64` 在 ≥2^63 负回绕（try_from 拒）；
    // ② TimeDelta::try_seconds 在 >~9.2e15s 拒（chrono 内部毫秒 i64 溢出
    // 是 panic 语义）；③ try_seconds 放行带内 (~7.5e12, 9.2e15] 的值
    // `now + d` 仍会溢出 NaDateTime 年域（±26 万年）panic——必须用
    // checked_add_signed 而非 `+`（Add impl 对 None expect panic）。
    // 0 = 缺席/无过期语义保持。
    let expires_at = if expires_in > 0 {
        i64::try_from(expires_in)
            .ok()
            .and_then(chrono::TimeDelta::try_seconds)
            .and_then(|d| Local::now().checked_add_signed(d))
    } else {
        None
    };

    // Extract account ID from tokens
    let account_id =
        extract_account_id_impl(&id_token).or_else(|| extract_account_id_impl(&access_token));

    Ok(AuthCredential {
        access_token,
        refresh_token,
        expires_at,
        provider: provider.to_string(),
        auth_method: "oauth".to_string(),
        account_id,
    })
}

/// Extract account ID from a JWT token's claims.
fn extract_account_id_impl(token: &str) -> Option<String> {
    let claims = parse_jwt_claims_impl(token).ok()?;

    // Direct chatgpt_account_id field
    if let Some(id) = claims.get("chatgpt_account_id").and_then(|v| v.as_str())
        && !id.is_empty()
    {
        return Some(id.to_string());
    }

    // Namespaced claim
    if let Some(id) = claims
        .get("https://api.openai.com/auth.chatgpt_account_id")
        .and_then(|v| v.as_str())
        && !id.is_empty()
    {
        return Some(id.to_string());
    }

    // Nested auth claim
    if let Some(auth) = claims
        .get("https://api.openai.com/auth")
        .and_then(|v| v.as_object())
        && let Some(id) = auth.get("chatgpt_account_id").and_then(|v| v.as_str())
        && !id.is_empty()
    {
        return Some(id.to_string());
    }

    // Organizations array
    if let Some(orgs) = claims.get("organizations").and_then(|v| v.as_array()) {
        for org in orgs {
            if let Some(id) = org
                .as_object()
                .and_then(|o| o.get("id"))
                .and_then(|v| v.as_str())
                && !id.is_empty()
            {
                return Some(id.to_string());
            }
        }
    }

    None
}

/// Parse JWT claims from a token string.
fn parse_jwt_claims_impl(token: &str) -> Result<serde_json::Value, String> {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() < 2 {
        return Err("token is not a JWT".to_string());
    }

    let payload = parts[1];
    let decoded = base64url_decode(payload)?;

    serde_json::from_slice(&decoded).map_err(|e| format!("parsing JWT claims: {}", e))
}

/// Base64url decode with padding.
fn base64url_decode(input: &str) -> Result<Vec<u8>, String> {
    // Add padding if needed
    let padded = match input.len() % 4 {
        2 => format!("{}==", input),
        3 => format!("{}=", input),
        _ => input.to_string(),
    };

    // Convert from URL-safe to standard base64
    let standard = padded.replace('-', "+").replace('_', "/");

    base64::engine::general_purpose::STANDARD
        .decode(&standard)
        .map_err(|e| format!("base64 decode: {}", e))
}

/// Generate a random state parameter for OAuth.
fn generate_state() -> String {
    // BUG-20261117-049：state 是 OAuth CSRF 防护值（RFC 6749 §10.12 要求
    // 不可猜测），thread_rng 是非加密 PRNG——OsRng。
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex_encode(&bytes)
}

/// Encode bytes as hex string.
fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// Parse query parameters from a URL query string.
fn parse_query_params(query: &str) -> HashMap<String, String> {
    let mut params = HashMap::new();
    for pair in query.split('&') {
        let mut kv = pair.splitn(2, '=');
        if let (Some(k), Some(v)) = (kv.next(), kv.next()) {
            params.insert(url_decode(k), url_decode(v));
        }
    }
    params
}

/// URL-decode a string.
///
/// percent-encoding 的解码必须按 UTF-8 字节序列整体重组。
/// 旧实现逐字节 `b as char`，multibyte 序列（如 `中` = %E4%B8%AD）被拆成
/// 三个独立码位产出 mojibake。现按字节收集后 `from_utf8_lossy` 重组——
/// 合法 UTF-8 正确还原，非法序列以 U+FFFD 诚实降级。
///
/// 截断/非法 hex 序列诚实保留字面 `%`（BUG-20261123-020，BUG-20261122-018
/// 家族形态对齐）——旧实现 `unwrap_or(b'0')` + `hex_val` 非法位返 0 会
/// **伪造字节**："%4" → '@'、"%"/"%zz" → NUL，与「不伪造码位」注释相反。
fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex_part = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(v) = u8::from_str_radix(hex_part, 16) {
                    out.push(v);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// URL-encode a string.
///
/// 按 RFC 3986，multibyte 字符必须对其 **UTF-8 字节序列**
/// 逐字节 percent-encode。旧实现 `s.chars()` + `c as u8` 把 char 截断到低
/// 字节（'中' U+4E2D → %2D，恰是 '-'），产出错误编码。改 `s.bytes()` 后
/// 非 ASCII 字节自然落入 %XX 分支；ASCII 输入 byte-identical。
fn url_encode(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'~' {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Open a URL in the default browser.
///
/// 三平台统一走 [`nemesis_utils::spawn_reap::spawn_detached`]（fire-and-forget
/// spawn + 后台收尸线程）：裸 spawn 后 drop `std Child` 在 Unix 上不回收
/// ——gateway 长命进程内每次浏览器唤起留一个僵尸（BUG-20261117-087）。
fn open_browser_impl(url: &str) -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        // 旧实现 `cmd /c start {url}`（raw_arg 原样拼接）把
        // 未加引号的 URL 直通 cmd——查询串里的字面 `&` 是 cmd 命令分隔符，
        // 浏览器只收到第一个 & 之前的残缺 URL（缺 client_id/PKCE/state，
        // OAuth 浏览器登录必败），余下每个 key=value 段被当独立命令执行
        // （本机实证：'client_id' is not recognized）。改 explorer 直启：
        // URL 走单一 argv（无 shell 中间层，& 不经任何解析），explorer 对
        // http(s) 经 ShellExecute 打开默认浏览器；GUI 子系统无控制台窗，
        // 无需 CREATE_NO_WINDOW。
        let url = url.to_string();
        nemesis_utils::spawn_reap::spawn_detached(|| windows_browser_command(&url).spawn())
            .map_err(|e| format!("opening browser: {e}"))?;
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        let url = url.to_string();
        nemesis_utils::spawn_reap::spawn_detached(|| {
            std::process::Command::new("open").arg(&url).spawn()
        })
        .map_err(|e| format!("opening browser: {e}"))?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    {
        let url = url.to_string();
        nemesis_utils::spawn_reap::spawn_detached(|| {
            std::process::Command::new("xdg-open").arg(&url).spawn()
        })
        .map_err(|e| format!("opening browser: {e}"))?;
        Ok(())
    }

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    {
        let _ = url;
        Err("unsupported platform".to_string())
    }
}

/// Windows 默认浏览器命令构造（独立函数便于单测锁定不变量：程序不是
/// shell、完整 URL 是唯一参数—— 回归锁）。
#[cfg(target_os = "windows")]
fn windows_browser_command(url: &str) -> std::process::Command {
    let mut cmd = std::process::Command::new("explorer");
    cmd.arg(url);
    cmd
}

#[cfg(test)]
mod tests;
