//! 插件 UI 通用服务面（P0.6）——插件自带页面（v2 契约 UI 面）的宿主侧
//! 服务三件套：
//!
//! 1. **票据桥**（`plugins.ui.ticket` → 兑换端点）：Dashboard shell 调
//!    WSAPI 领一次性短时票据（~60s TTL，绑定插件，用后即焚）→ postMessage
//!    投进 iframe → iframe POST `/api/plugins/{plugin}/ui/exchange` 兑换
//!    **作用域限定凭据**（第三种认证方法，用户拍板）。
//! 2. **作用域凭据注册表**：uuid v4 随机凭据，12h 绝对 TTL，绑定单插件。
//!    WS 首帧 auth 接受（registry 先查——引导态 allow-all 不能吞成
//!    Dashboard 全权会话）；ws_router 按认证方法过滤命令面（本插件模块 +
//!    `plugins.ui.*`，其余 permission_denied——fail-closed 最小授权）；
//!    HTTP 侧仅接受绑定插件的 SSE 端点（auth_middleware 特判臂）。
//! 3. **资源服务端点**：`GET /plugins/{plugin}/ui/{*path}` → 插件
//!    `np_ui_resource`（宿主进程级缓存）；`POST /api/plugins/{plugin}/ui/
//!    exchange` → 票据兑换。两路由豁免统一鉴权中间件（票据持有即兑换
//!    凭据；资源端点自带闸 = dashboard token 头**或**本插件作用域 cookie
//!    精确匹配——统一中间件表达不了 per-plugin cookie）。
//!
//! 注入反转（[`handlers::plugins_native`] 数据面同款）：清单/资源取数闭包
//! 住 nemesisbot（依赖方向够不到），gateway 装配期经 [`set_ui_providers`]
//! 注入一次（**通用面，无条件注入**——不 gate 任何 feature）。槽空 =
//! 非 gateway 装配形态，`plugins.ui.list` 诚实报空 + 插件面零服务（404）。
//!
//! 安全语义汇总（fail-closed）：
//! - 票据/凭据一次性/限时、绑定插件，跨插件兑换 = PluginMismatch 拒绝；
//! - 作用域凭据换到的 WS 会话只够调自己插件的模块命令与 `plugins.ui.*`；
//! - 凭据查询 [`credential_plugin`] 是精确匹配（uuid v4 空间），空/坏值
//!   恒 None——引导态 dashboard verify 与它无交互（registry 先查仅加速
//!   命中，不改变 dashboard 臂语义）。
//!
//! 信任模型边界（2026-12-14 用户裁决 D5-A，对齐开发计划「同源信任面·如实
//! 声明」既有裁决）：插件页 iframe 为 `allow-scripts allow-same-origin`
//! 同源形态——同源页 JS 可直读 dashboard localStorage 令牌/cookie，即
//! **插件页实际可达 dashboard 全权主体**。本模块的作用域凭据/命令面过滤/
//! 票据一次性是**纵深防御**（收敛 WS 命令面与子资源闸的常规路径），不是
//! 信任边界；真正的信任边界 = 插件签名 + 安装门（原生 DLL 装载即进程
//! 任意代码）。本注记为诚实声明，不做遮掩。

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};

use crate::api_handlers::AppState;
use crate::ws_router::{ModuleHandler, RequestContext};

// ---------------------------------------------------------------------------
// 注入槽（gateway 装配点 → 本模块消费；plugins_native 数据面同款先例）
// ---------------------------------------------------------------------------

/// UI 插件快照（装载器 `list_ui_plugins` 投影——nemesis-web 不依赖
/// nemesisbot，经注入闭包取数）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct UiPluginSummary {
    /// 注册名（= URL 段 = WSAPI 模块名 = 票据绑定键）。
    pub plugin: String,
    /// 工作台标题（manifest.title）。
    pub title: String,
    /// 侧栏短名（manifest.nav_label，可选）——标签列空间有限，长标题
    /// 插件自报短导航名；缺席 = None 不回传（前端回落 title）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nav_label: Option<String>,
    /// 版本串（manifest.version，资源 URL 缓存参数 `?v=`）。
    pub version: String,
    /// 分区结构（shell 竖导航数据源）。
    pub sections: Vec<UiSectionSummary>,
}

/// 分区条目投影（`NpUiSection` 的 serde 形态）。
#[derive(Debug, Clone, serde::Serialize)]
pub struct UiSectionSummary {
    pub id: String,
    pub label: String,
    pub icon: String,
    pub group: String,
    /// 导航角标短标记（空 = 无徽标；灰置分区批次注记）。
    pub badge: String,
    pub entry: bool,
}

/// UI 资源体（mime + 解码后字节）。
#[derive(Debug, Clone)]
pub struct UiResourceBody {
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// 资源取用结果：`None` = 插件未装载/无 UI 面（404）；`Some(Err)` =
/// 取用失败（资源不存在/坏信封——留痕文本透传）。
pub type ResourceOutcome = Option<Result<UiResourceBody, String>>;

/// 清单快照闭包（gateway 注入：loader `list_ui_plugins` → 投影）。
pub type ManifestProvider = Arc<dyn Fn() -> Vec<UiPluginSummary> + Send + Sync>;

/// 资源取用闭包（gateway 注入：loader `call_ui_resource`，async 经 boxed
/// future 透传——FFI 的 spawn_blocking 纪律在 loader 侧自守，本模块零 FFI）。
pub type ResourceProvider =
    Arc<dyn Fn(&str, &str) -> Pin<Box<dyn Future<Output = ResourceOutcome> + Send>> + Send + Sync>;

static MANIFEST_PROVIDER: parking_lot::RwLock<Option<ManifestProvider>> =
    parking_lot::RwLock::new(None);
static RESOURCE_PROVIDER: parking_lot::RwLock<Option<ResourceProvider>> =
    parking_lot::RwLock::new(None);

/// 注入清单/资源双 provider（gateway 装配点，**无条件注入**——通用面）。
pub fn set_ui_providers(manifest: ManifestProvider, resource: ResourceProvider) {
    *MANIFEST_PROVIDER.write() = Some(manifest);
    *RESOURCE_PROVIDER.write() = Some(resource);
}

fn manifest_provider() -> Option<ManifestProvider> {
    MANIFEST_PROVIDER.read().clone()
}

fn resource_provider() -> Option<ResourceProvider> {
    RESOURCE_PROVIDER.read().clone()
}

#[cfg(test)]
pub(crate) fn reset_ui_providers_for_test() {
    *MANIFEST_PROVIDER.write() = None;
    *RESOURCE_PROVIDER.write() = None;
}

// ---------------------------------------------------------------------------
// 票据注册表（一次性；~60s TTL；绑定插件）
// ---------------------------------------------------------------------------

const TICKET_TTL: Duration = Duration::from_secs(60);

struct TicketEntry {
    plugin: String,
    issued_at: Instant,
}

static TICKETS: std::sync::OnceLock<parking_lot::Mutex<HashMap<String, TicketEntry>>> =
    std::sync::OnceLock::new();

fn tickets() -> &'static parking_lot::Mutex<HashMap<String, TicketEntry>> {
    TICKETS.get_or_init(|| parking_lot::Mutex::new(HashMap::new()))
}

fn sweep_expired_tickets(now: Instant, map: &mut HashMap<String, TicketEntry>) {
    map.retain(|_, t| now.duration_since(t.issued_at) < TICKET_TTL);
}

/// 领一张一次性票据（uuid v4；绑定插件；60s 后兑换失败）。
pub fn issue_ticket(plugin: &str) -> String {
    let ticket = uuid::Uuid::new_v4().to_string();
    let mut map = tickets().lock();
    sweep_expired_tickets(Instant::now(), &mut map);
    map.insert(
        ticket.clone(),
        TicketEntry {
            plugin: plugin.to_string(),
            issued_at: Instant::now(),
        },
    );
    ticket
}

/// 票据兑换结果（兑换即销毁——无论成败，用过即焚）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedeemOutcome {
    /// 兑换成功。
    Valid,
    /// 未知票据（从未签发 / 已兑换 / 已过期清扫）。
    Unknown,
    /// 票据在册但已过 TTL。
    Expired,
    /// 票据绑定插件与兑换目标不符。
    PluginMismatch,
}

/// 兑换一次性票据（remove-on-redeem：成功/失败都销毁，防重放）。
pub fn redeem_ticket(ticket: &str, plugin: &str) -> RedeemOutcome {
    let mut map = tickets().lock();
    let now = Instant::now();
    let Some(entry) = map.remove(ticket) else {
        return RedeemOutcome::Unknown;
    };
    if now.duration_since(entry.issued_at) >= TICKET_TTL {
        return RedeemOutcome::Expired;
    }
    if entry.plugin != plugin {
        // 票据是 A 插件的、拿到 B 的兑换端点用——拒（票据本体已焚毁）。
        return RedeemOutcome::PluginMismatch;
    }
    RedeemOutcome::Valid
}

#[cfg(test)]
pub(crate) fn pending_ticket_count() -> usize {
    tickets().lock().len()
}

// ---------------------------------------------------------------------------
// 作用域凭据注册表（12h 绝对 TTL；绑定单插件）
// ---------------------------------------------------------------------------

const CREDENTIAL_TTL: Duration = Duration::from_secs(12 * 3600);

struct CredentialEntry {
    plugin: String,
    issued_at: Instant,
}

static CREDENTIALS: std::sync::OnceLock<parking_lot::RwLock<HashMap<String, CredentialEntry>>> =
    std::sync::OnceLock::new();

fn credentials() -> &'static parking_lot::RwLock<HashMap<String, CredentialEntry>> {
    CREDENTIALS.get_or_init(|| parking_lot::RwLock::new(HashMap::new()))
}

fn sweep_expired_credentials(now: Instant, map: &mut HashMap<String, CredentialEntry>) {
    map.retain(|_, c| now.duration_since(c.issued_at) < CREDENTIAL_TTL);
}

/// 签发一张作用域凭据（uuid v4 随机；绑定单插件；12h 绝对 TTL）。
pub fn issue_credential(plugin: &str) -> String {
    let credential = uuid::Uuid::new_v4().to_string();
    let mut map = credentials().write();
    sweep_expired_credentials(Instant::now(), &mut map);
    map.insert(
        credential.clone(),
        CredentialEntry {
            plugin: plugin.to_string(),
            issued_at: Instant::now(),
        },
    );
    credential
}

/// 查凭据绑定的插件（`None` = 非凭据 / 已过期；过期条目惰性清除）。
/// WS 首帧 auth / auth_middleware SSE 特判臂的判定入口。
pub fn credential_plugin(token: &str) -> Option<String> {
    let mut map = credentials().write();
    let now = Instant::now();
    sweep_expired_credentials(now, &mut map);
    map.get(token)
        .filter(|c| now.duration_since(c.issued_at) < CREDENTIAL_TTL)
        .map(|c| c.plugin.clone())
}

#[cfg(test)]
pub(crate) fn pending_credential_count() -> usize {
    credentials().read().len()
}

// ---------------------------------------------------------------------------
// Cookie 形态（作用域凭据的浏览器子资源载体——script src/link href 带不了
// 自定义头，双载体：body 值供 WS auth 帧 / SSE fetch 头，cookie 供子资源）
// ---------------------------------------------------------------------------

/// 作用域 cookie 名（注册名词表 `[a-z0-9_-]+` 保证 cookie-name 安全）。
pub fn plugin_cookie_name(plugin: &str) -> String {
    format!("npui_{plugin}")
}

/// Set-Cookie 值（HttpOnly + SameSite=Lax；Path 限本插件 UI 子树）。
pub fn plugin_cookie_header(plugin: &str, credential: &str) -> String {
    format!(
        "{}={}; HttpOnly; SameSite=Lax; Path=/plugins/{}/ui/",
        plugin_cookie_name(plugin),
        credential,
        plugin
    )
}

/// 从 Cookie 头取指定 cookie 值（手工解析——无 cookie 依赖）。
pub(crate) fn cookie_value(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for pair in raw.split(';') {
        let pair = pair.trim();
        if let Some(eq) = pair.find('=') {
            let (k, v) = (pair[..eq].trim(), pair[eq + 1..].trim());
            if k == name {
                return Some(v.to_string());
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// HTTP 端点 1：票据兑换（POST /api/plugins/{plugin}/ui/exchange）
// ---------------------------------------------------------------------------

/// 票据兑换端点。**豁免统一鉴权**（auth_exempt_path）：票据持有即兑换
/// 凭据——票据经 Dashboard WS 会话（postMessage）抵达 iframe，能出示
/// 有效票据 = shell 意志；未知/过期/跨插件一律 401（one-time 销毁在
/// redeem 内完成，重放无门）。
///
/// 响应：`{credential, manifest}` + `Set-Cookie`（双载体——body 值供 WS
/// auth 帧/SSE fetch 头，cookie 供 script src 等浏览器子资源装载）。
pub async fn handle_ui_ticket_exchange(
    axum::extract::Path(plugin): axum::extract::Path<String>,
    body: Option<axum::Json<serde_json::Value>>,
) -> Response {
    // 兑换目标必须是已装载 UI 面插件（未知插件连票据都不该被针对签发——
    // 但票据验证先行会把「未知插件 + 任意票据」也挡在门外；此处先验插件
    // 让错误面更诚实）。
    let known = manifest_provider()
        .map(|p| p().iter().any(|s| s.plugin == plugin))
        .unwrap_or(false);
    if !known {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "error": format!("plugin ui face not registered: {plugin}")
            })),
        )
            .into_response();
    }
    let ticket = body
        .as_ref()
        .and_then(|b| b.0.get("ticket"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    if ticket.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            axum::Json(serde_json::json!({ "error": "missing ticket" })),
        )
            .into_response();
    }
    match redeem_ticket(&ticket, &plugin) {
        RedeemOutcome::Valid => {}
        RedeemOutcome::Unknown => {
            return (
                StatusCode::UNAUTHORIZED,
                axum::Json(serde_json::json!({ "error": "unknown ticket" })),
            )
                .into_response();
        }
        RedeemOutcome::Expired => {
            return (
                StatusCode::UNAUTHORIZED,
                axum::Json(serde_json::json!({ "error": "ticket expired" })),
            )
                .into_response();
        }
        RedeemOutcome::PluginMismatch => {
            tracing::warn!(
                plugin = %plugin,
                "[plugins_ui] ticket exchange plugin mismatch (ticket burned)"
            );
            return (
                StatusCode::UNAUTHORIZED,
                axum::Json(serde_json::json!({ "error": "ticket plugin mismatch" })),
            )
                .into_response();
        }
    }
    // 兑换成功：签发作用域凭据 + 回 manifest（iframe 免二次拉取）。
    let credential = issue_credential(&plugin);
    let manifest = manifest_provider().and_then(|p| p().into_iter().find(|s| s.plugin == plugin));
    let mut resp = axum::Json(serde_json::json!({
        "credential": credential,
        "manifest": manifest,
    }))
    .into_response();
    if let Ok(v) = header::HeaderValue::from_str(&plugin_cookie_header(&plugin, &credential)) {
        resp.headers_mut().append(header::SET_COOKIE, v);
    }
    tracing::info!(plugin = %plugin, "[plugins_ui] scoped credential issued (12h ttl)");
    resp
}

// ---------------------------------------------------------------------------
// HTTP 端点 2：UI 资源服务（GET /plugins/{plugin}/ui/{*path}）
// ---------------------------------------------------------------------------

/// 资源端点自带闸：dashboard token 头**或**本插件作用域 cookie 精确匹配。
/// 引导态（auth_token 空）放行——与 verify_token 的文档化约定一致（默认
/// 部署零影响）；正式态 fail-closed。
fn ui_resource_authorized(state: &AppState, plugin: &str, headers: &HeaderMap) -> bool {
    if state.auth_token.is_empty() {
        return true;
    }
    // dashboard token 头（与 auth_middleware 同源提取：X-Auth-Token / Bearer）。
    for key in ["x-auth-token"] {
        if let Some(v) = headers.get(key).and_then(|v| v.to_str().ok())
            && crate::api_handlers::verify_token(v, &state.auth_token)
        {
            return true;
        }
    }
    if let Some(v) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|t| t.strip_prefix("Bearer "))
        && crate::api_handlers::verify_token(v.trim(), &state.auth_token)
    {
        return true;
    }
    // 本插件作用域 cookie 精确匹配（活凭据 + 绑定本插件）。
    if let Some(cred) = cookie_value(headers, &plugin_cookie_name(plugin))
        && credential_plugin(&cred).as_deref() == Some(plugin)
    {
        return true;
    }
    false
}

/// UI 资源服务端点。路径形态 `/plugins/{plugin}/ui/{*path}`；`{*path}`
/// 不匹配空段 → 根路径请求由前端直接用 `index.html` 全名（夹具/shell
/// 约定，不做隐式补全——少一层歧义）。未装载/无 UI 面/资源不存在 = 404。
pub async fn handle_ui_resource(
    axum::extract::State(state): axum::extract::State<Arc<AppState>>,
    axum::extract::Path((plugin, path)): axum::extract::Path<(String, String)>,
    headers: HeaderMap,
) -> Response {
    if !ui_resource_authorized(&state, &plugin, &headers) {
        return (
            StatusCode::UNAUTHORIZED,
            axum::Json(serde_json::json!({ "error": "unauthorized" })),
        )
            .into_response();
    }
    let Some(provider) = resource_provider() else {
        return (
            StatusCode::NOT_FOUND,
            axum::Json(serde_json::json!({
                "error": format!("plugin ui not available: {plugin} (no provider installed)")
            })),
        )
            .into_response();
    };
    match provider(&plugin, &path).await {
        Some(Ok(body)) => {
            let mime = match header::HeaderValue::from_str(&body.mime) {
                Ok(v) => v,
                Err(_) => header::HeaderValue::from_static("application/octet-stream"),
            };
            let mut resp = Response::new(axum::body::Body::from(body.bytes));
            resp.headers_mut().insert(header::CONTENT_TYPE, mime);
            // 静态只读展示面（进程生命周期缓存；版本变化 = 插件换版 =
            // 重启装载，缓存天然重置）；private = 作用域内容不进共享缓存。
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                header::HeaderValue::from_static("private, max-age=60"),
            );
            resp
        }
        // None = 插件缺席/无 UI 面；Some(Err) = 资源不存在/坏信封——
        // 全部诚实 404 + 留痕文本（不静默降级也不 500 炸页面）。
        outcome => {
            let reason = match outcome {
                None => format!("plugin ui face not loaded: {plugin}"),
                Some(Err(e)) => format!("ui resource unavailable: {e}"),
                Some(Ok(_)) => unreachable!("matched above"),
            };
            (
                StatusCode::NOT_FOUND,
                axum::Json(serde_json::json!({ "error": reason })),
            )
                .into_response()
        }
    }
}

// ---------------------------------------------------------------------------
// WSAPI 模块：plugins.ui（list / ticket / whoami）
// ---------------------------------------------------------------------------

/// `plugins.ui.*` WSAPI 模块。
///
/// 命令面与信任边界（ws_router 按认证方法过滤——fail-closed）：
/// - `list` / `ticket`：**Dashboard 专用**（PluginUi 作用域会话调用 =
///   permission_denied——作用域会话给自己签票据是越权方向，哪怕只对自身）；
/// - `whoami`：双形态——作用域会话回 `{plugin, scope: "plugin-ui"}`（夹具
///   自证链消费）；Dashboard 会话回 `{plugin: null, scope: "dashboard"}`
///   （调试面，永远不报别的插件的绑定）。
pub struct PluginsUiHandler;

#[async_trait::async_trait]
impl ModuleHandler for PluginsUiHandler {
    fn module_name(&self) -> &str {
        "plugins.ui"
    }

    fn commands(&self) -> &'static [&'static str] {
        &["list", "ticket", "whoami"]
    }

    async fn handle_cmd(
        &self,
        cmd: &str,
        data: Option<serde_json::Value>,
        ctx: &RequestContext,
    ) -> Result<Option<serde_json::Value>, String> {
        match cmd {
            "list" => {
                if !matches!(ctx.auth_method, crate::session::AuthMethod::Dashboard) {
                    return Err(
                        "permission_denied: plugin-ui scoped sessions cannot list plugins"
                            .to_string(),
                    );
                }
                match manifest_provider() {
                    Some(p) => Ok(Some(serde_json::json!({ "plugins": p() }))),
                    None => Ok(Some(serde_json::json!({
                        "plugins": [],
                        "hint": "UI provider 未注入（非 gateway 装配形态或无已装载 UI 插件）"
                    }))),
                }
            }
            "ticket" => {
                if !matches!(ctx.auth_method, crate::session::AuthMethod::Dashboard) {
                    return Err(
                        "permission_denied: plugin-ui scoped sessions cannot mint tickets"
                            .to_string(),
                    );
                }
                let plugin = data
                    .as_ref()
                    .and_then(|d| d.get("plugin"))
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                if plugin.is_empty() {
                    return Err("missing plugin".to_string());
                }
                let known = manifest_provider()
                    .map(|p| p().iter().any(|s| s.plugin == plugin))
                    .unwrap_or(false);
                if !known {
                    return Err(format!("unknown plugin ui: {plugin}"));
                }
                let ticket = issue_ticket(&plugin);
                tracing::info!(plugin = %plugin, "[plugins_ui] ticket issued (60s ttl)");
                Ok(Some(serde_json::json!({
                    "ticket": ticket,
                    "ttl_secs": TICKET_TTL.as_secs(),
                    "exchange": format!("/api/plugins/{plugin}/ui/exchange"),
                })))
            }
            "whoami" => match &ctx.auth_method {
                crate::session::AuthMethod::PluginUi { plugin } => Ok(Some(serde_json::json!({
                    "plugin": plugin,
                    "scope": "plugin-ui",
                }))),
                _ => Ok(Some(serde_json::json!({
                    "plugin": null,
                    "scope": "dashboard",
                }))),
            },
            other => Err(format!("unknown command: plugins.ui.{other}")),
        }
    }
}
