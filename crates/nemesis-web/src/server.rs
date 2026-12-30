//! Web server setup, lifecycle, route registration, and core handlers.
//!
//! Mirrors the Go `module/web/server.go` including:
//! - Server struct with event hub, session manager, message bus, and status loop
//! - Route registration (WebSocket, SSE, health, API endpoints, static files)
//! - `process_messages` – incoming WebSocket message to bus bridge
//! - `handle_events_stream` – SSE endpoint
//! - `handle_health` – health check endpoint
//! - `publish_status_loop` – periodic status push via SSE

use crate::api_handlers::{
    AppState, handle_api_config, handle_api_events, handle_api_license, handle_api_logs,
    handle_api_models, handle_api_readme, handle_api_scanner_status, handle_api_sessions,
    handle_api_status, handle_api_version,
};
use crate::api_usage::{
    handle_api_usage_logs, handle_api_usage_pricing, handle_api_usage_summary,
    handle_api_usage_trends,
};
use crate::cors::dev_cors_layer;
use crate::events::EventHub;
use crate::session::SessionManager;
use crate::websocket_handler::handle_websocket_upgrade;
use axum::extract::State as AxumState;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use futures::stream::Stream;
use nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX;
use nemesis_bus::MessageBus;
use nemesis_types::channel::InboundMessage;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tower_http::services::ServeDir;

// ---------------------------------------------------------------------------
// Port allocation（bind 失败端口走查）
// ---------------------------------------------------------------------------

/// 网关 Web 端口带下界（单一真相源）。配置端口落在此带内时，bind 走查
/// 从配置端口起 +1 前进、到 [`WEB_PORT_MAX`] 回绕 [`WEB_PORT_MIN`]
/// 循环往复，绕满一整圈仍无可用端口才 loud 失败。
pub const WEB_PORT_MIN: u16 = 49000;

/// 网关 Web 端口带上界（见 [`WEB_PORT_MIN`]）。
pub const WEB_PORT_MAX: u16 = 50000;

/// WebSocket 通道的专属端口（`config.json` `channels.websocket.port` 默认值）。
/// Web 走查让位与否由 [`WebServer::reserve_ws_port`] 决定（BUG-20261205-008）：
/// WebSocket 通道启用时无条件让位（防御纵深：任何装配顺序下 web 都不抢占
/// 此端口）；通道禁用时 49001 是普通候选端口——显式配置的 web 端口 49001
/// 照常尝试，不强行改写用户显式配置的端口段（与带外线性走查同原则）。
const WEBSOCKET_CHANNEL_PORT: u16 = 49001;

/// 配置端口在 [`WEB_PORT_MIN`]..=[`WEB_PORT_MAX`] 之外时的线性走查步数
/// （+1 最多 20 次，不回绕——不强行改写用户显式配置的端口段）。
const OUT_OF_RANGE_WALK_ATTEMPTS: u16 = 20;

/// 生成 bind 走查的端口尝试序列（纯函数，单测锚点）。
///
/// - `0` → `[0]`（OS 随机分配，单次 bind，不进走查）；
/// - 端口带内 → 从 `base_port` 起回绕整圈：带内全部端口按序各出现一次
///   （[`WEB_PORT_MIN`]..=[`WEB_PORT_MAX`] 共 1001 个），到 [`WEB_PORT_MAX`]
///   后回绕 [`WEB_PORT_MIN`]；
/// - 端口带外 → 从 `base_port` 线性向上 [`OUT_OF_RANGE_WALK_ATTEMPTS`] 个。
///
/// `reserve_ws_port` = true 时序列全程跳过 [`WEBSOCKET_CHANNEL_PORT`]
/// （49001，WebSocket 通道专属端口）；false 时 49001 是普通候选端口
/// （BUG-20261205-008：WebSocket 通道禁用时不再让位，显式配置照常尝试）。
fn port_walk_sequence(base_port: u16, reserve_ws_port: bool) -> Vec<u16> {
    let span = WEB_PORT_MAX - WEB_PORT_MIN + 1; // 10001
    let mut seq: Vec<u16> = if base_port == 0 {
        vec![0]
    } else if (WEB_PORT_MIN..=WEB_PORT_MAX).contains(&base_port) {
        (0..span)
            .map(|i| WEB_PORT_MIN + (base_port - WEB_PORT_MIN + i) % span)
            .collect()
    } else {
        (0..OUT_OF_RANGE_WALK_ATTEMPTS)
            .map(|i| base_port.saturating_add(i))
            .collect()
    };
    // 49001 让位 WebSocket 通道（仅预留开启时；port 0 不可能等于 49001，
    // 无需特判）。
    if reserve_ws_port {
        seq.retain(|p| *p != WEBSOCKET_CHANNEL_PORT);
    }
    seq
}

/// bind 失败端口走查：按 [`port_walk_sequence`] 逐个尝试 `ip:port`，
/// 返回第一个绑定成功的 listener；序列耗尽仍全占用则 loud 失败。
/// 落点偏离 `base_port` 时打 warn（运维可见端口漂移）；`base_port` 是
/// 预留跳过（49001 + 预留开启）时 warn 文案如实说 reserved 而非 busy
/// （BUG-20261205-008：预留跳过从未探测该端口，"busy" 是无证据断言）。
async fn bind_with_port_walk(
    ip: std::net::IpAddr,
    base_port: u16,
    reserve_ws_port: bool,
) -> Result<tokio::net::TcpListener, String> {
    let sequence = port_walk_sequence(base_port, reserve_ws_port);
    let mut last_err = String::new();
    for (i, &try_port) in sequence.iter().enumerate() {
        let try_addr = std::net::SocketAddr::new(ip, try_port);
        match tokio::net::TcpListener::bind(try_addr).await {
            Ok(l) => {
                if try_port != base_port {
                    if base_port == WEBSOCKET_CHANNEL_PORT && reserve_ws_port {
                        tracing::warn!(
                            "[WebServer] Port {} reserved for websocket channel, using {} instead",
                            base_port,
                            try_port
                        );
                    } else {
                        tracing::warn!(
                            "[WebServer] Port {} busy, using {} instead",
                            base_port,
                            try_port
                        );
                    }
                }
                return Ok(l);
            }
            Err(e) => {
                last_err = format!("{e}");
                tracing::warn!(
                    "[WebServer] Bind attempt {} failed on '{}': {}",
                    i,
                    try_addr,
                    e
                );
            }
        }
    }
    Err(format!(
        "bind failed: no available port for base {base_port} after trying {} ports: {last_err}",
        sequence.len()
    ))
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Web server configuration.
#[derive(Clone)]
pub struct WebServerConfig {
    pub listen_addr: String,
    pub auth_token: String,
    pub cors_origins: Vec<String>,
    /// Explicit allow-all switch (2026-10-16 hardening). CORS is resolved
    /// three-state in `build_router`: non-empty `cors_origins` → production
    /// layer; else `cors_allow_all` → dev layer (`*`); else restrictive
    /// (no cross-origin). The old "empty list = allow-all" default is gone
    /// — a missing config must not silently become `*`.
    pub cors_allow_all: bool,
    /// WebSocket endpoint path (default: "/ws").
    pub ws_path: String,
    /// Optional workspace path for config/log access.
    pub workspace: Option<String>,
    /// Home directory where config.json resides.
    pub home: Option<String>,
    /// Application version string.
    pub version: String,
    /// Optional path to static files directory for serving the Web UI (legacy disk-based).
    pub static_dir: Option<String>,
    /// Optional in-memory static file provider (preferred over `static_dir`).
    pub static_files: Option<Arc<dyn StaticFiles>>,
    /// Optional index file name (default: "index.html").
    pub index_file: String,
}

impl std::fmt::Debug for WebServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WebServerConfig")
            .field("listen_addr", &self.listen_addr)
            // SEC-002（2026-09-22 审查）：Debug/panic/错误上下文常被整段打进
            // 日志或故障报告，令牌一律脱敏；字段名保留，值只输出形态。
            .field(
                "auth_token",
                &if self.auth_token.is_empty() {
                    "<empty>"
                } else {
                    "<redacted>"
                },
            )
            .field("cors_origins", &self.cors_origins)
            .field("cors_allow_all", &self.cors_allow_all)
            .field("ws_path", &self.ws_path)
            .field("workspace", &self.workspace)
            .field("home", &self.home)
            .field("version", &self.version)
            .field("static_files", &self.static_files.as_ref().map(|_| "..."))
            .field("index_file", &self.index_file)
            .finish()
    }
}

impl Default for WebServerConfig {
    fn default() -> Self {
        Self {
            listen_addr: "127.0.0.1:8080".to_string(),
            auth_token: String::new(),
            cors_origins: vec![],
            cors_allow_all: false,
            ws_path: "/ws".to_string(),
            workspace: None,
            home: None,
            version: String::new(),
            static_dir: None,
            static_files: None,
            index_file: "index.html".to_string(),
        }
    }
}

// ---------------------------------------------------------------------------
// Web server
// ---------------------------------------------------------------------------

// 启动后的 AppState 句柄（进程级 OnceLock，`build_router` 首次构造时
// 存入）。gateway runtime 装配期（web server 已 start）经 `running_app_state()`
// 取用——支撑「启动缺 key question」应答后的写盘+热切接线
// （handlers::models::runtime_fill_model_key 需要 Arc<AppState> 构造
// RequestContext，此前进程内拿不到）。全 Arc 共享槽语义：build_router 时
// 点快照不冻结任何运行时状态（agent_loop/model_name 等全是共享 Arc 槽，
// 后续 setter 更新同 Arc，句柄读到的永远是最新值）。
static RUNNING_APP_STATE: std::sync::OnceLock<std::sync::Arc<AppState>> =
    std::sync::OnceLock::new();

/// 启动后的 AppState 句柄：`build_router` 已运行 → `Some`。
/// 生产 gateway 单台单次构造；测试多实例以首台为准（OnceLock 语义）。
pub fn running_app_state() -> Option<std::sync::Arc<AppState>> {
    RUNNING_APP_STATE.get().cloned()
}

/// Web server. Owns the event hub, session manager, and message bus integration.
pub struct WebServer {
    config: WebServerConfig,
    event_hub: Arc<EventHub>,
    session_manager: Arc<SessionManager>,
    session_count: Arc<AtomicUsize>,
    running: Arc<AtomicBool>,
    start_time: Instant,
    message_bus: Option<Arc<MessageBus>>,
    /// Current LLM model name (shared with AppState via Arc).
    model_name: Arc<parking_lot::Mutex<String>>,
    /// Active model API base URL.
    model_base: Arc<parking_lot::Mutex<String>>,
    /// Whether the active model has an API key configured.
    model_has_key: Arc<std::sync::atomic::AtomicBool>,
    /// Optional streaming LLM provider for SSE chat endpoint + persona
    /// generation（协议感知槽，B 根修 2026-09-17；经 factory 装配）。
    streaming_provider: Option<Arc<dyn nemesis_providers::router::LLMProvider>>,
    /// Agent loop service for start/stop/status control.
    agent_service: Option<Arc<dyn nemesis_services::bot_service::AgentLoopService>>,
    /// Data store for usage statistics queries.
    data_store: Option<Arc<nemesis_data::DataStore>>,
    /// Memory manager for runtime vector store control.
    #[cfg(feature = "memory")]
    memory_manager: Option<Arc<nemesis_memory::manager::MemoryManager>>,
    #[cfg(not(feature = "memory"))]
    #[allow(dead_code)]
    memory_manager: Option<()>,
    /// Forge self-learning instance for runtime start/stop control.
    #[cfg(feature = "forge")]
    forge: Option<Arc<nemesis_forge::forge::Forge>>,
    #[cfg(not(feature = "forge"))]
    forge: Option<()>,
    /// Agent loop for runtime model/provider switching.
    /// Shared with AgentLoopServiceAdapter — updated on each start/stop.
    agent_loop: Option<Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>>,
    /// Cluster runtime instance for dashboard data queries.
    #[cfg(feature = "cluster")]
    cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
    #[cfg(not(feature = "cluster"))]
    cluster: Option<()>,
    /// QUIC 中继运行面句柄（QUIC 插件化 M1：plugin_roaming C-ABI，fn 指针
    /// Copy 直接持值；nemesisbot gateway 装载插件后经 set_roaming_plugin 注入）。
    /// 恒编译（cluster-roaming feature 已删，插件缺席 = None 诚实降级）。
    quic_relay: Option<nemesis_plugin::roaming::RoamingPluginHandle>,
    /// plugin_mail 运行面句柄（邮件基础设施：SMTP/POP3/客户端/存储在插件内；
    /// nemesisbot gateway 装载后经 set_mail_plugin 注入。fn 指针 Copy 持值）。
    /// **装配期槽**（启动时序内注入）；运行期热写走 handlers::mail 进程级
    /// 热槽（2026-11-20 热装载通路），mail.* handler 读两槽合流（热槽优先）。
    mail_plugin: Option<nemesis_plugin::mail::MailPluginHandle>,
    /// Cluster lifecycle service for start/stop control.
    cluster_service: Option<Arc<dyn nemesis_services::bot_service::LifecycleService>>,
    /// Cluster log directory for JSONL log reader.
    cluster_log_dir: Option<String>,
    /// Workflow engine for trigger / execution APIs (milestone 1a-E3/E4).
    #[cfg(feature = "workflow")]
    workflow_engine: Option<Arc<nemesis_workflow::engine::WorkflowEngine>>,
    #[cfg(not(feature = "workflow"))]
    #[allow(dead_code)]
    workflow_engine: Option<()>,
    /// Per-workflow chat password store for the standalone workflow-chat page.
    /// Gateway constructs this from `{home}/workspace/workflow/chat_secrets.json`
    /// and shares it with handlers that verify passwords.
    #[cfg(feature = "workflow")]
    chat_secret_store: Option<Arc<nemesis_workflow::chat_secrets::ChatSecretStore>>,
    #[cfg(not(feature = "workflow"))]
    #[allow(dead_code)]
    chat_secret_store: Option<()>,
    /// Per-IP rate limiter for webhook endpoints (milestone 1c-E5).
    /// Created lazily; shared with AppState.
    #[cfg(feature = "workflow")]
    webhook_rate_limiter: Arc<crate::handlers::workflow::WebhookRateLimiter>,
    #[cfg(not(feature = "workflow"))]
    #[allow(dead_code)]
    webhook_rate_limiter: Arc<()>,
    /// Internal command sender for /api/internal endpoint.
    internal_cmd_tx: Option<tokio::sync::mpsc::Sender<crate::internal::InternalCommand>>,
    /// Global e-stop state for /api/internal estop commands.
    estop: Option<Arc<nemesis_agent::estop::EstopState>>,
    /// 急停触发/释放的审计钩子（BUG-20261118-096）：急停是最高级安全
    /// 动作，此前只走 tracing::info（日志可改）不落 Merkle 审计链——事后
    /// 取证「谁在何时触发/释放了急停」无防篡改记录。gateway 注入闭包
    /// （持 SecurityPlugin 真身走 append_direct_audit_event；审计链未启用
    /// 时 None = 诚实降级，tracing 兜底）。参数 (operation, source)：
    /// operation ∈ {"engage","release"}；source ∈ {"cli","dashboard","tray"}。
    estop_audit: Option<crate::handlers::estop::EstopAuditHook>,
    /// Gateway 级后台进程注册表（background.* WSAPI 投影面；gateway 注入，
    /// flows into AppState。None = 未注入（headless/relay/测试装配）→
    /// handler 诚实报错）。
    background_registry: Option<Arc<nemesis_agent::BackgroundProcessRegistry>>,
    /// 签名验证启动自验状态（接入计划 §4；gateway 从 verify_policy 快照映射
    /// 注入，flows into AppState for security.signature_verify_status）。
    signature_verify: Option<Arc<crate::handlers::signature_status::SignatureVerifyStatus>>,
    /// 技能装前审批门（gateway 注入，flows into AppState）。
    skills_install_gate: Option<nemesis_skills::install_gate::SharedInstallGate>,
    /// 会话执行统计读侧（gateway 注入 nemesisbot 聚合器；flows into
    /// AppState for sessions.stats）。
    session_stats: Option<Arc<dyn nemesis_agent::SessionStatsReader>>,
    /// Runtime cron service (set by gateway; flows into AppState for tasks.cron.*).
    cron: Option<Arc<std::sync::Mutex<nemesis_cron::CronService>>>,
    /// Managed-agent board service (set by gateway when the `board` feature is on;
    /// flows into AppState for board.* WSAPI commands). `Option<()>` 占位形态
    /// 让 `board: None` 结构体初始化器在关态照常编译。
    #[cfg(feature = "board")]
    board: Option<nemesis_board::BoardService>,
    #[cfg(not(feature = "board"))]
    #[allow(dead_code)]
    board: Option<()>,
    /// 事件唤醒泵观测快照句柄（`events` feature 门控；gateway post_agent 注入，
    /// flows into AppState for events.* WSAPI。泵任务每周期覆写，handler 读）。
    #[cfg(feature = "events")]
    events_snapshot: Option<Arc<parking_lot::RwLock<nemesis_events::EventSnapshot>>>,
    #[cfg(not(feature = "events"))]
    #[allow(dead_code)]
    events_snapshot: Option<()>,
    /// Conversation→WS router for cron-initiated live delivery (Opt 2).
    /// Populated on inbound in `process_messages`; read by the gateway cron
    /// fire handler to pick a live `chat_id` for the targeted conversation.
    conv_router: Option<crate::conv_router::SharedConvRouter>,
    /// C5 (2026-09-04): shared LSP manager singleton (same Arc the LspTool
    /// registers with). Held for the Phase-2 diagnostics loop (C1-C3) and
    /// any dashboard-driven LSP operations; gateway shutdown_all lives in
    /// gateway.rs Step 24.
    #[cfg(feature = "lsp")]
    lsp_manager: Option<Arc<nemesis_lsp::LspManager>>,
    /// M1a (2026-09-05): receiving end of the agent tool-event broadcast
    /// channel. gateway injects after creating the channel; `start` spawns
    /// the pump that routes each event to the Dashboard WS session
    /// (`{type:"push", cmd:"tool_event"}`) + EventHub (SSE fallback).
    agent_event_rx: Option<tokio::sync::broadcast::Receiver<nemesis_types::agent::AgentEvent>>,
    /// 反向桥中继服务端（goal：反向桥与多设备汇聚）。`set_relay` 注入后
    /// build_router 挂载 `/bridge`、`/d/<node_id>/`、`/relay` 等桥路由；
    /// None = 接入门不开放（fail-closed，路由不存在）。
    relay: Option<std::sync::Arc<crate::relay::RelayServer>>,
    /// 本机桥身份（goal 批次二）：桥客户端接入中继时用的 node_id。子路径
    /// 中间件据此识别 `/d/<自身 node_id>/` 前缀（剥前缀 + base 注入）；
    /// None = 无身份（`--relay` 纯中继不服务自己的面板），前缀剥离永不
    /// 命中。`set_bridge_identity` 注入。
    bridge_node_id: Option<String>,
    /// `--relay` 纯中继形态开关（2026-09-20，用户裁决：纯中继不暴露 hub
    /// 自身 dashboard——`/api/*` 的信任边界是「本机/内网」，而纯中继绑
    /// 0.0.0.0 公网，暴露即失守；dashboard 静态资源也无装配价值）。
    /// true = build_router 丢弃 dashboard 全量路由（/ws、/api/*、静态
    /// 资源），只保留 /health + 反向桥路由。默认 false，正常模式不变。
    /// `set_relay_only` 打开。
    relay_only: bool,
    /// 入站过滤链（BUG 2026-09-23 项目会话历史修复）：Dashboard WS 消息
    /// 唯一咽喉点（`process_messages_with_router`）在 `bus.publish_inbound`
    /// 之前过链——链上过滤器可就地拦截应答（如 history 只读查询），消息
    /// 不再进入 bus 扇出，与任何 agent loop 的存亡/忙闲解耦。`set_inbound_filter_chain`
    /// 注入；None = 直通（legacy 调用方/测试零影响）。
    inbound_filters: Option<Arc<nemesis_bus::FilterChain<InboundMessage>>>,
    /// 皮肤包目录（exe 同级 `skins/`；None = 未注入/exe 路径不可定位，
    /// `/skins/*` 路由不挂载）。`set_skins` 注入（不进 WebServerConfig——
    /// 该结构有 40+ 处测试字面量装配，加字段即 E0063 面扩大）。
    #[cfg(feature = "skins")]
    skins_dir: Option<String>,
    /// 激活皮肤 id（config `ui.skin`；"default"/空 = 内置皮肤，
    /// `/skins/active.css` 200 空 body——404 会在默认安装的每次页面加载
    /// 记一条 console 资源错误；坏包仍 404）。共享锁句柄：`set_skins` 注入，
    /// `skin_id_handle()` 交给 WSAPI skins handler，`set_active` 免重启
    /// 热翻。`skin_id()` 读快照。
    #[cfg(feature = "skins")]
    skin_id: Arc<parking_lot::RwLock<String>>,
    /// CORS 管理器句柄（cors.* WSAPI 真实现）。`set_cors_manager` 注入
    /// （不进 WebServerConfig——同 skins 理由：测试字面量装配面大），
    /// build_router 时 clone 进 AppState。None = 未注入，handler 诚实报错。
    cors_manager: Option<Arc<crate::cors::CORSManager>>,
    /// 网关流控器（W1，gateway 注入——`set_rate_limiter`；不进
    /// WebServerConfig 同 cors_manager 理由：47 处测试字面量不动）。
    /// None = 流控不挂载（默认部署形态）。
    rate_limiter: Option<Arc<crate::rate_limit::GatewayRateLimiter>>,
    /// bind 走查 49001 预留开关（BUG-20261205-008）。true（缺省）= 走查
    /// 序列剔除 49001（WebSocket 通道专属端口，防御纵深：任何装配顺序下
    /// web 都不抢占）；false = 49001 是普通候选端口（WebSocket 通道禁用
    /// 时 gateway 注入——显式配置的 web 端口 49001 照常尝试，不强行改写
    /// 用户显式配置的端口段）。setter 注入不进 WebServerConfig（同
    /// rate_limiter 理由：测试字面量装配面大）。
    reserve_ws_port: bool,
}

impl WebServer {
    /// Create a new web server.
    pub fn new(config: WebServerConfig) -> Self {
        tracing::info!(
            listen_addr = %config.listen_addr,
            ws_path = %config.ws_path,
            "[WebServer] Creating web server"
        );
        Self {
            config,
            relay_only: false,
            event_hub: Arc::new(EventHub::new()),
            session_manager: Arc::new(SessionManager::with_default_timeout()),
            session_count: Arc::new(AtomicUsize::new(0)),
            running: Arc::new(AtomicBool::new(false)),
            start_time: Instant::now(),
            message_bus: None,
            model_name: Arc::new(parking_lot::Mutex::new(String::new())),
            model_base: Arc::new(parking_lot::Mutex::new(String::new())),
            model_has_key: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            streaming_provider: None,
            agent_service: None,
            data_store: None,
            memory_manager: None,
            forge: None,
            agent_loop: None,
            cluster: None,
            quic_relay: None,
            mail_plugin: None,
            cluster_service: None,
            cluster_log_dir: None,
            workflow_engine: None,
            chat_secret_store: None,
            #[cfg(feature = "workflow")]
            webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
            #[cfg(not(feature = "workflow"))]
            webhook_rate_limiter: std::sync::Arc::new(()),
            internal_cmd_tx: None,
            estop: None,
            estop_audit: None,
            background_registry: None,
            signature_verify: None,
            skills_install_gate: None,
            session_stats: None,
            cron: None,
            board: None,
            conv_router: None,
            #[cfg(feature = "lsp")]
            lsp_manager: None,
            agent_event_rx: None,
            relay: None,
            bridge_node_id: None,
            inbound_filters: None,
            #[cfg(feature = "skins")]
            skins_dir: None,
            #[cfg(feature = "skins")]
            skin_id: Arc::new(parking_lot::RwLock::new("default".to_string())),
            cors_manager: None,
            events_snapshot: None,
            rate_limiter: None,
            reserve_ws_port: true,
        }
    }

    /// 网关流控注入（须在 `build_router` 前调用）：`/api/*` 令牌桶
    /// QPS + SSE 流并发闸。None（缺省/未调用）= 不挂流控中间件。
    pub fn set_rate_limiter(&mut self, limiter: Arc<crate::rate_limit::GatewayRateLimiter>) {
        self.rate_limiter = Some(limiter);
    }

    /// bind 走查 49001 预留开关（BUG-20261205-008；须在 start 前调用）。
    /// gateway 按 `channels.websocket.enabled` 注入：通道禁用时走查不让位
    /// 49001，显式配置的 web 端口 49001 照常尝试。未调用 = true（预留，
    /// 缺省防御纵深不变）。
    pub fn set_reserve_ws_port(&mut self, reserve: bool) {
        self.reserve_ws_port = reserve;
    }

    /// 注入皮肤装配（须在 `build_router` 前调用）：exe 同级 `skins/`
    /// 目录 + 激活 id（config `ui.skin`）。未注入 = `/skins/*` 路由不挂载
    /// （fail-closed，同 relay 路由装配哲学）。激活 id 被包进共享锁，
    /// WSAPI skins handler 经 `skin_id_handle()` 拿同一把锁。
    #[cfg(feature = "skins")]
    pub fn set_skins(&mut self, skins_dir: Option<String>, skin_id: String) {
        self.skins_dir = skins_dir;
        *self.skin_id.write() = skin_id;
    }

    /// skins 目录路径快照（WSAPI skins handler 装配用；None = 未装配）。
    #[cfg(feature = "skins")]
    pub fn skins_dir(&self) -> Option<String> {
        self.skins_dir.clone()
    }

    /// 激活皮肤 id 共享锁句柄——`skins.set_active` 免重启热翻的同一把锁
    ///（router 内 SkinHost 与此同源）。
    #[cfg(feature = "skins")]
    pub fn skin_id_handle(&self) -> Arc<parking_lot::RwLock<String>> {
        Arc::clone(&self.skin_id)
    }

    /// 注入本机桥身份（goal 批次二）：子路径中间件据此识别
    /// `/d/<自身 node_id>/` 前缀。正常启动在桥客户端装配时注入（与
    /// bridge_client 同一身份）；`--relay` 纯中继不注入。
    pub fn set_bridge_identity(&mut self, node_id: String) {
        self.bridge_node_id = Some(node_id);
    }

    /// Set the message bus for inbound message publishing.
    pub fn set_message_bus(&mut self, bus: Arc<MessageBus>) {
        self.message_bus = Some(bus);
    }

    /// 注入入站过滤链（须在 `start`/`build_router` 前调用）。链在
    /// `process_messages_with_router` 内、`bus.publish_inbound` 之前执行；
    /// `Intercepted` = 过滤器已就地应答，消息不进 bus 扇出（continue）。
    /// 谁想拦什么，谁构造 [`nemesis_bus::FilterChain`] 并往里注册过滤器。
    pub fn set_inbound_filter_chain(
        &mut self,
        chain: Arc<nemesis_bus::FilterChain<InboundMessage>>,
    ) {
        self.inbound_filters = Some(chain);
    }

    /// Set model info: name, API base URL, and whether a key is configured.
    pub fn set_model_info(&self, name: &str, base_url: &str, has_key: bool) {
        *self.model_name.lock() = name.to_string();
        *self.model_base.lock() = base_url.to_string();
        self.model_has_key
            .store(has_key, std::sync::atomic::Ordering::Release);
    }

    /// Set the workspace path for config/log access.
    pub fn set_workspace(&mut self, path: PathBuf) {
        self.config.workspace = Some(path.to_string_lossy().to_string());
    }

    /// Set the streaming LLM provider for the SSE chat endpoint.
    pub fn set_streaming_provider(
        &mut self,
        provider: Arc<dyn nemesis_providers::router::LLMProvider>,
    ) {
        self.streaming_provider = Some(provider);
    }

    /// Set the agent loop service for start/stop/status control.
    pub fn set_agent_service(
        &mut self,
        service: Arc<dyn nemesis_services::bot_service::AgentLoopService>,
    ) {
        self.agent_service = Some(service);
    }

    /// Set the data store for usage statistics queries.
    pub fn set_data_store(&mut self, store: Arc<nemesis_data::DataStore>) {
        self.data_store = Some(store);
    }

    /// Set the memory manager for runtime vector store control.
    #[cfg(feature = "memory")]
    pub fn set_memory_manager(&mut self, mgr: Arc<nemesis_memory::manager::MemoryManager>) {
        self.memory_manager = Some(mgr);
    }

    /// Set the Forge self-learning instance for runtime start/stop control.
    #[cfg(feature = "forge")]
    pub fn set_forge(&mut self, forge: Arc<nemesis_forge::forge::Forge>) {
        self.forge = Some(forge);
    }

    /// Set the agent loop ref for runtime model/provider switching.
    pub fn set_agent_loop(
        &mut self,
        agent_loop: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    ) {
        self.agent_loop = Some(agent_loop);
    }

    /// Set the cluster runtime instance for dashboard data queries.
    #[cfg(feature = "cluster")]
    pub fn set_cluster(&mut self, cluster: Arc<nemesis_cluster::cluster::Cluster>) {
        self.cluster = Some(cluster);
    }

    /// Set the QUIC relay plugin handle（QUIC 插件化 M1：nemesisbot gateway
    /// 装载 plugin_roaming 后注入；与 cluster 装配独立）。
    pub fn set_roaming_plugin(&mut self, handle: nemesis_plugin::roaming::RoamingPluginHandle) {
        self.quic_relay = Some(handle);
    }

    /// Set the mail plugin handle（邮件基础设施 B3：nemesisbot gateway 装载
    /// plugin_mail 后注入；`mail` feature 关时本方法无人调用，槽恒 None——
    /// 恒编译与 quic_relay 同款）。
    pub fn set_mail_plugin(&mut self, handle: nemesis_plugin::mail::MailPluginHandle) {
        self.mail_plugin = Some(handle);
    }

    /// Set the cluster lifecycle service for start/stop control.
    pub fn set_cluster_service(
        &mut self,
        svc: Arc<dyn nemesis_services::bot_service::LifecycleService>,
    ) {
        self.cluster_service = Some(svc);
    }

    /// Set the cluster log directory for JSONL log reader.
    pub fn set_cluster_log_dir(&mut self, dir: String) {
        self.cluster_log_dir = Some(dir);
    }

    /// Set the workflow engine for /api/workflow/* endpoints (milestone 1a-E3/E4).
    #[cfg(feature = "workflow")]
    pub fn set_workflow_engine(&mut self, engine: Arc<nemesis_workflow::engine::WorkflowEngine>) {
        self.workflow_engine = Some(engine);
    }

    /// Set the per-workflow chat password store.
    #[cfg(feature = "workflow")]
    pub fn set_chat_secret_store(
        &mut self,
        store: Arc<nemesis_workflow::chat_secrets::ChatSecretStore>,
    ) {
        self.chat_secret_store = Some(store);
    }

    /// Set the internal command sender for /api/internal endpoint.
    pub fn set_internal_cmd_tx(
        &mut self,
        tx: tokio::sync::mpsc::Sender<crate::internal::InternalCommand>,
    ) {
        self.internal_cmd_tx = Some(tx);
    }

    /// Set the global e-stop state for /api/internal estop commands.
    pub fn set_estop(&mut self, estop: Arc<nemesis_agent::estop::EstopState>) {
        self.estop = Some(estop);
    }

    /// Set the e-stop audit hook（触发/释放落 Merkle 审计链；gateway 注入）。
    pub fn set_estop_audit(&mut self, hook: crate::handlers::estop::EstopAuditHook) {
        self.estop_audit = Some(hook);
    }

    /// Set the gateway-level background process registry（background.* WSAPI
    /// 投影面；gateway 注入共享 Arc——与 agent 工具通道同一注册表实例）。
    pub fn set_background_registry(&mut self, reg: Arc<nemesis_agent::BackgroundProcessRegistry>) {
        self.background_registry = Some(reg);
    }

    /// Set the signature-verify startup self-check status（接入计划 §4；
    /// 只读快照，进程内不变——无 set 运行时入口）。
    pub fn set_signature_verify(
        &mut self,
        status: Arc<crate::handlers::signature_status::SignatureVerifyStatus>,
    ) {
        self.signature_verify = Some(status);
    }

    /// Set the skills install approval gate (WS4 P13；gateway 注入
    /// WebApprovalManager 适配器，`skills.install` 经它出审批卡)。
    pub fn set_skills_install_gate(
        &mut self,
        gate: nemesis_skills::install_gate::SharedInstallGate,
    ) {
        self.skills_install_gate = Some(gate);
    }

    /// Set the runtime cron service for `tasks.cron.*` handlers.
    pub fn set_cron(&mut self, cron: Arc<std::sync::Mutex<nemesis_cron::CronService>>) {
        self.cron = Some(cron);
    }

    /// 注入事件唤醒泵观测快照句柄（`events` feature；gateway post_agent 在
    /// 泵 start 前调用——句柄 new() 即存在，AppState 随 build_router 携带）。
    #[cfg(feature = "events")]
    pub fn set_events_snapshot(
        &mut self,
        snap: Arc<parking_lot::RwLock<nemesis_events::EventSnapshot>>,
    ) {
        self.events_snapshot = Some(snap);
    }

    /// （2026-11-01） 注入会话执行统计读侧（nemesisbot 聚合器，
    /// `sessions.stats` 消费）。None = 未装配（诚实返回 unavailable）。
    pub fn set_session_stats(&mut self, reader: Arc<dyn nemesis_agent::SessionStatsReader>) {
        self.session_stats = Some(reader);
    }

    /// 注入 CORS 管理器（gateway 启动装配；cors.* WSAPI 真实现）。
    /// 与 skins 同款注入形态：不进 WebServerConfig，build_router 时
    /// clone 进 AppState。
    pub fn set_cors_manager(&mut self, mgr: Arc<crate::cors::CORSManager>) {
        self.cors_manager = Some(mgr);
    }

    /// 注入 WS 会话闲置逐出超时（`channels.web.session_timeout`，
    /// BUG-20261116-035 接线——此前 WebServer 构造恒 `with_default_timeout()`
    /// 3600s 硬编码，config 键声明后零消费）。
    ///
    /// 与 `set_cors_manager` 同款 setter 形态（不进 WebServerConfig——测试
    /// 字面量装配面大）。必须在 `start()`/`build_router` **之前**调用：
    /// AppState 构造时 clone session_manager 句柄，之后替换不生效。替换
    /// 丢弃默认构造的管理器是安全的——旧 cleanup 线程经 Drop→watch 通道
    /// `changed()` Err 退出（session.rs cleanup_cancel_tx 注释的兜底路径）。
    /// 超时翻译（含 0/负=不限）单一真相源：
    /// `SessionManager::timeout_from_config_secs`。
    pub fn set_session_timeout(&mut self, timeout: std::time::Duration) {
        self.session_manager = Arc::new(crate::session::SessionManager::new(timeout));
    }

    /// Set the managed-agent board service (gateway injects when the `board`
    /// feature is enabled and the store opened successfully).
    #[cfg(feature = "board")]
    pub fn set_board(&mut self, board: nemesis_board::BoardService) {
        self.board = Some(board);
    }

    /// Set the conversation→WS router (Opt 2). Gateway shares the same Arc
    /// with the cron fire handler so binds (here, on inbound) and lookups
    /// (there, on fire) see the same table.
    pub fn set_conv_router(&mut self, router: crate::conv_router::SharedConvRouter) {
        self.conv_router = Some(router);
    }

    /// 反向桥中继服务端（goal：反向桥与多设备汇聚）。注入后 build_router
    /// 挂载桥路由（`/bridge`、`/d/<node_id>/`、`__auth`、`/relay`、
    /// `/api/relay/status`）。不注入 = 接入门不开放。
    pub fn set_relay(&mut self, relay: std::sync::Arc<crate::relay::RelayServer>) {
        self.relay = Some(relay);
    }

    /// `--relay` 纯中继形态开关（须在 `start`/`build_router` 前调用）。
    /// true = build_router 丢弃 dashboard 全量路由（/ws、全量 /api/*、
    /// 静态资源），公网暴露面收敛到 /health + 反向桥路由。见字段 doc。
    pub fn set_relay_only(&mut self, relay_only: bool) {
        self.relay_only = relay_only;
    }

    /// C5 (2026-09-04): hold the shared LSP manager singleton (same Arc as
    /// the registered LspTool). Consumers: Phase-2 diagnostics loop (C1-C3);
    /// process teardown stays in gateway.rs Step 24 (`shutdown_all`).
    #[cfg(feature = "lsp")]
    pub fn set_lsp_manager(&mut self, mgr: Arc<nemesis_lsp::LspManager>) {
        self.lsp_manager = Some(mgr);
    }

    /// The held LSP manager, if injected (C5).
    #[cfg(feature = "lsp")]
    pub fn lsp_manager(&self) -> Option<Arc<nemesis_lsp::LspManager>> {
        self.lsp_manager.clone()
    }

    /// M1a (2026-09-05): hold the receiving end of the agent tool-event
    /// broadcast channel. `start`/`start_with_shutdown` spawn the pump from
    /// it; injecting `None` (default) keeps the pump off.
    pub fn set_agent_event_rx(
        &mut self,
        rx: tokio::sync::broadcast::Receiver<nemesis_types::agent::AgentEvent>,
    ) {
        self.agent_event_rx = Some(rx);
    }

    /// M1a: spawn the tool-event pump if a receiver was injected. Called
    /// from `start`/`start_with_shutdown` alongside the status loop.
    fn start_agent_event_pump(&self) -> Option<tokio::task::JoinHandle<()>> {
        let rx = self.agent_event_rx.as_ref().map(|rx| rx.resubscribe())?;
        let session_manager = self.session_manager.clone();
        let event_hub = self.event_hub.clone();
        let handle = tokio::spawn(async move {
            pump_agent_events(rx, session_manager, event_hub).await;
        });
        tracing::info!("[AgentEventPump] tool-event pump started");
        Some(handle)
    }

    /// Build the Axum router with all routes.
    pub fn build_router(&self) -> Router {
        let (inbound_tx, mut inbound_rx) =
            mpsc::unbounded_channel::<crate::websocket_handler::IncomingMessage>();

        // minimal（无 feature）形态下这四个槽位别名退化为 Option<()>（Copy），
        // 字面量里 .clone() 会触发 clippy::clone_on_copy（2026-09-05 远端
        // minimal clippy 实录；workspace 全量 feature unification 掩盖）。
        // 按 cfg 取值：full 形态 clone Arc 槽，minimal 形态直接 Copy。
        #[cfg(feature = "memory")]
        let memory_manager = self.memory_manager.clone();
        #[cfg(not(feature = "memory"))]
        let memory_manager = self.memory_manager;
        // board 槽同款：off 态 Option<()> 是 Copy，直接移动避 clippy::clone_on_copy。
        #[cfg(feature = "board")]
        let board = self.board.clone();
        #[cfg(not(feature = "board"))]
        let board = self.board;
        #[cfg(feature = "forge")]
        let forge = self.forge.clone();
        #[cfg(not(feature = "forge"))]
        let forge = self.forge;
        #[cfg(feature = "cluster")]
        let cluster = self.cluster.clone();
        #[cfg(not(feature = "cluster"))]
        let cluster = self.cluster;
        // RoamingPluginHandle 是 fn 指针 Copy——Option 也 Copy，clone 塌缩单行。
        let quic_relay = self.quic_relay;
        let mail_plugin = self.mail_plugin;
        #[cfg(feature = "workflow")]
        let workflow_engine = self.workflow_engine.clone();
        #[cfg(not(feature = "workflow"))]
        let workflow_engine = self.workflow_engine;

        let state = AppState {
            auth_token: self.config.auth_token.clone(),
            session_count: self.session_count.clone(),
            workspace: self.config.workspace.clone(),
            home: self.config.home.clone(),
            version: self.config.version.clone(),
            start_time: self.start_time,
            model_name: self.model_name.clone(),
            model_base: self.model_base.clone(),
            model_has_key: self.model_has_key.clone(),
            event_hub: self.event_hub.clone(),
            running: self.running.clone(),
            session_manager: self.session_manager.clone(),
            inbound_tx: Some(inbound_tx),
            streaming_provider: self.streaming_provider.clone(),
            ws_router: {
                let mut ws_router = crate::ws_router::WsRouter::new();
                crate::handlers::register_all(&mut ws_router);
                Some(Arc::new(ws_router))
            },
            agent_service: self.agent_service.clone(),
            data_store: self.data_store.clone(),
            memory_manager,
            forge,
            agent_loop: self
                .agent_loop
                .clone()
                .unwrap_or_else(|| Arc::new(parking_lot::RwLock::new(None))),
            cluster,
            quic_relay,
            mail_plugin,
            cluster_service: self.cluster_service.clone(),
            cluster_log_dir: self.cluster_log_dir.clone(),
            workflow_engine,
            #[cfg(feature = "workflow")]
            chat_secret_store: self.chat_secret_store.clone().unwrap_or_else(|| {
                Arc::new(nemesis_workflow::chat_secrets::ChatSecretStore::in_memory())
            }),
            #[cfg(not(feature = "workflow"))]
            chat_secret_store: std::sync::Arc::new(()),
            webhook_rate_limiter: self.webhook_rate_limiter.clone(),
            internal_cmd_tx: self.internal_cmd_tx.clone(),
            estop: self.estop.clone(),
            estop_audit: self.estop_audit.clone(),
            background_registry: self.background_registry.clone(),
            cors_manager: self.cors_manager.clone(),
            signature_verify: self.signature_verify.clone(),
            skills_install_gate: self.skills_install_gate.clone(),
            session_stats: self.session_stats.clone(),
            cron: self.cron.clone(),
            board,
            #[cfg(feature = "events")]
            events_snapshot: self.events_snapshot.clone(),
            #[cfg(not(feature = "events"))]
            events_snapshot: self.events_snapshot,
        };

        let state = Arc::new(state);

        // 进程级保留启动后的 AppState 句柄——gateway runtime 装配期
        // （web server 已 start）经 `running_app_state()` 取用，支撑「启动
        // 缺 key question」应答后的写盘+热切接线。此前 AppState 构造后即
        // 移入 router，进程内无句柄。重复 build_router 以首次为准
        // （OnceLock 幂等；测试多实例无害——生产 gateway 单台单次）。
        let _ = RUNNING_APP_STATE.set(state.clone());

        // PTY 内嵌终端：模块级会话管理器（terminal feature 门控；
        // 幂等 OnceLock，重复 build_router 不覆盖）。cwd 取自 config
        // 的 workspace（None = 继承进程 cwd）。
        #[cfg(feature = "terminal")]
        crate::pty::ensure_manager(self.config.workspace.clone());

        // Spawn the bus bridge: incoming WebSocket messages -> MessageBus.publish_inbound
        if let Some(ref bus) = self.message_bus {
            let bus = bus.clone();
            let conv_router = self.conv_router.clone();
            let session_manager = self.session_manager.clone();
            let inbound_filters = self.inbound_filters.clone();
            tokio::spawn(async move {
                process_messages_with_router(
                    inbound_rx,
                    bus,
                    conv_router,
                    Some(session_manager),
                    inbound_filters,
                )
                .await;
            });
        } else {
            // No bus configured; drain messages to avoid leaking the sender
            tokio::spawn(async move { while inbound_rx.recv().await.is_some() {} });
        }

        let router = Router::new()
            // WebSocket endpoint
            .route(
                &self.config.ws_path,
                axum::routing::get(handle_websocket_upgrade),
            )
            // Health check
            .route("/health", get(handle_health))
            .route("/api/health", get(handle_health))
            // API endpoints
            .route("/api/status", get(handle_api_status))
            .route("/api/logs", get(handle_api_logs))
            .route("/api/scanner/status", get(handle_api_scanner_status))
            .route("/api/config", get(handle_api_config))
            // API endpoints (extended)
            .route("/api/version", get(handle_api_version))
            .route("/api/models", get(handle_api_models))
            .route("/api/sessions", get(handle_api_sessions))
            .route("/api/events", get(handle_api_events))
            // System info endpoints (readme, license)
            .route("/api/system/readme", get(handle_api_readme))
            .route("/api/system/license", get(handle_api_license))
            // SDK export downloads (P2-2, 二次开发 page)
            .route(
                "/api/sdk/export",
                get(crate::api_handlers::handle_sdk_export),
            )
            .route("/api/sdk/pip", get(crate::api_handlers::handle_sdk_pip))
            // Usage statistics endpoints
            .route("/api/usage/summary", get(handle_api_usage_summary))
            .route("/api/usage/trends", get(handle_api_usage_trends))
            .route("/api/usage/logs", get(handle_api_usage_logs))
            .route(
                "/api/usage/logs/{id}",
                get(crate::api_usage::handle_api_usage_log_detail),
            )
            .route("/api/usage/pricing", get(handle_api_usage_pricing))
            // 价目表管理（A2 在线更新 / 自定义条目 / 离线导入）
            .route(
                "/api/usage/pricing/update",
                post(crate::api_usage::handle_api_usage_pricing_update),
            )
            .route(
                "/api/usage/pricing/custom",
                post(crate::api_usage::handle_api_usage_pricing_custom_upsert),
            )
            .route(
                "/api/usage/pricing/custom/remove",
                post(crate::api_usage::handle_api_usage_pricing_custom_remove),
            )
            // LiteLLM 原始表 ~2MB，默认 body 上限贴边 → 放宽到 16MB。
            .route(
                "/api/usage/pricing/import",
                post(crate::api_usage::handle_api_usage_pricing_import)
                    .layer(axum::extract::DefaultBodyLimit::max(16 * 1024 * 1024)),
            )
            // SSE event stream
            .route("/api/events/stream", get(handle_events_stream))
            // 每插件独立 SSE 事件流（一插件一通道一命名空间硬标准；走主鉴权
            // 中间件 + 流并发闸，未注册插件诚实 404，绝不回落主 EventHub）。
            .route(
                "/api/plugins/{plugin}/events/stream",
                get(handle_plugin_events_stream),
            )
            // 插件 UI 通用服务面（P0.6）：票据兑换 + 资源服务。**豁免统一
            // 鉴权**（auth_exempt_path）：票据持有即兑换凭据；资源端点自带
            // 闸（dashboard token 头或本插件作用域 cookie 精确匹配——统一
            // 中间件表达不了 per-plugin cookie）。见 crate::plugins_ui 模块头。
            .route(
                "/api/plugins/{plugin}/ui/exchange",
                post(crate::plugins_ui::handle_ui_ticket_exchange),
            )
            .route(
                "/plugins/{plugin}/ui/{*path}",
                get(crate::plugins_ui::handle_ui_resource),
            )
            // （多模态） Dashboard 图片上传（raw body + ?name=；25MB 上限
            // 需放宽 axum 默认 2MB body 限制，+1MB 余量留给超限错误路径）。
            .route(
                "/api/upload/image",
                axum::routing::post(crate::handlers::upload::handle_upload_image).layer(
                    axum::extract::DefaultBodyLimit::max(
                        crate::handlers::upload::UPLOAD_BODY_LIMIT_BYTES,
                    ),
                ),
            )
            // SSE chat streaming endpoint
            .route(
                "/api/chat/stream",
                axum::routing::post(crate::sse_chat::handle_chat_stream),
            )
            // S5（2026-10-09）：入站 OpenAI 兼容端点（openai SDK 改 base_url
            // 即接入）。挂在统一鉴权之下（不进豁免清单——触发 agent 执行
            // 与 dashboard 同一信任边界；Bearer 头本就被中间件接受）。
            // body 上限放宽到 26MB（BUG-20261106-035）：裸 lane 合同含
            // base64 内联视觉（MB 级），axum 默认 2MB 会 413 拒合法请求。
            .route(
                "/v1/chat/completions",
                axum::routing::post(crate::openai_compat::handle_chat_completions).layer(
                    axum::extract::DefaultBodyLimit::max(
                        crate::openai_compat::OPENAI_COMPAT_BODY_LIMIT_BYTES,
                    ),
                ),
            )
            // Session fork dialog backing (P3-1, 2026-08-24 UI entry gap)
            .route(
                "/api/chat/sessions/{id}/turns",
                get(crate::api_handlers::handle_api_chat_session_turns),
            )
            .route(
                "/api/chat/sessions/{id}/fork",
                axum::routing::post(crate::api_handlers::handle_api_chat_session_fork),
            )
            // 会话分享（2026-09-07）：公开只读端点。**故意不过
            // verify_token** —— token 即凭据（分享链接发给无凭据的接收方），
            // 未知/撤销/会话已删一律 404；见 crate::share 模块头。
            .route("/api/share/{token}", get(crate::share::handle_api_share));

        // 服务透明度公开页（国标 6.2 批 3）：公开只读端点，**故意不过
        // verify_token**（公众阅读面）——但 config 闸 fail-closed 是唯一
        // 暴露闸（enabled=false / 配置缺席 = 404 不暴露存在性）；见
        // crate::transparency 模块头。compliance 关：路由整体退出编译。
        #[cfg(feature = "compliance")]
        let router = router.route(
            "/api/transparency",
            get(crate::transparency::handle_api_transparency),
        );

        // 配置备份传输面（2026-12-03 off 档批后补）：备份 zip 上传
        // （config.import 浏览器通道，64MB 上限 + 1MB 余量）+ 导出包下载。
        // security 关：路由整体退出编译（IoT 裁剪无 zip 面）。
        #[cfg(feature = "security")]
        let router = router
            .route(
                "/api/upload/config-zip",
                axum::routing::post(crate::handlers::config::handle_config_zip_upload).layer(
                    axum::extract::DefaultBodyLimit::max(
                        crate::handlers::config::CONFIG_ZIP_BODY_LIMIT_BYTES,
                    ),
                ),
            )
            .route(
                "/api/config/export/download",
                axum::routing::get(crate::handlers::config::handle_config_export_download),
            );

        // webhook 事件源（2026-11-16 事件源扩展 P1）：外部系统 POST 推送。
        // **token 即凭据**（/api/share/ 同款公开端点先例）——token 与
        // events.json webhook 规则精确匹配，404=无规则认领、503=泵未装配；
        // events 关：路由整体退出编译。路由构造（handler + 路由层 body 帽 +
        // per-IP 限流）单一构造点在 handlers/events_webhook（BUG-20261212-091）。
        #[cfg(feature = "events")]
        let router = router.merge(crate::handlers::events_webhook::production_route());

        // Swarm M3（§5.4/D6）：看板资产下载——公开端点（asset_token 即
        // 凭据，不认 dashboard token；token 随引用走，见 handlers/board_asset）。
        // board 关：路由与 handlers/board_asset 模块整体退出编译。
        #[cfg(feature = "board")]
        let router = router.route(
            "/api/board/asset/{ref}",
            get(crate::handlers::board_asset::handle_board_asset_download),
        );

        // 皮肤本地导入（P2 第三入口；raw body，落盘走 install_bytes 同一
        // 管线——WSAPI skins.install 覆盖不到浏览器文件选择的形态）。
        #[cfg(feature = "skins")]
        let router = if self.relay_only {
            router
        } else {
            router.route(
                "/api/skins/import",
                axum::routing::post(crate::handlers::skins::handle_import_skin).layer(
                    axum::extract::DefaultBodyLimit::max(
                        crate::handlers::skins::SKIN_IMPORT_BODY_LIMIT_BYTES,
                    ),
                ),
            )
        };

        // `--relay` 纯中继形态（set_relay_only）：丢弃上面构建的 dashboard
        // 全量路由（/ws、全量 /api/*），只保留 /health——/api/* 的信任边界
        // 是「本机/内网」，而纯中继绑 0.0.0.0 公网（FIX-1 绑定语义），暴露
        // 即失守。全量链照常构建一次（AppState 槽位全空，纯内存操作无副
        // 作用），随后整体替换——路由装配保持单链形态，零分叉回归风险。
        let router = if self.relay_only {
            Router::new().route("/health", get(handle_health))
        } else {
            router
        };

        // PTY 内嵌终端端点（terminal feature 门控；config
        // terminal.enabled 运行闸 + token 闸在 handler 内）。
        #[cfg(feature = "terminal")]
        let router = if self.relay_only {
            router
        } else {
            router.route("/ws/pty", get(crate::pty::handle_pty_upgrade))
        };

        // P5-R2 带界面 VM 显示通道（vm-display feature 门控；config
        // executor.vm.display 运行闸 + token 闸 + 插件闸 + estop 闸在 handler 内）。
        #[cfg(feature = "vm-display")]
        let router = if self.relay_only {
            router
        } else {
            router.route(
                "/ws/vm-display",
                get(crate::vm_display::handle_vm_display_upgrade),
            )
        };

        // Workflow REST endpoints (milestone 1a-E3/E4)
        #[cfg(feature = "workflow")]
        let router = if self.relay_only {
            router
        } else {
            router.merge(crate::handlers::workflow::routes())
        };

        // 反向桥路由（goal：反向桥与多设备汇聚）。`set_relay` 注入后才
        // 挂载——None = 接入门不开放（fail-closed：路由不存在，伪装 404
        // 的语义由 handler 再按开关复核）。
        //
        // 路由形态三条（axum 0.8.9 实测语义）：
        // - `{*rest}` catch-all 不匹配空段 → `/d/<id>` 与 `/d/<id>/` 必须
        //   单独注册（`/d/<id>/` 是授权后 redirect 的目标形态，主入口）；
        // - `{*rest}` 路由含两个 path 参数，handler 闭包须以
        //   `Path<(String, String)>` 提取（`Path<String>` 会 500
        //   "Expected 1 but got 2"）；rest 不进 handler——转发的是原样
        //   URI，前缀由设备侧剥离。
        let router = if let Some(ref relay) = self.relay {
            let relay_bridge = relay.clone();
            let relay_dev_root = relay.clone();
            let relay_dev_slash = relay.clone();
            let relay_dev = relay.clone();
            let relay_auth_get = relay.clone();
            let relay_auth_post = relay.clone();
            let relay_challenge = relay.clone();
            let relay_page = relay.clone();
            let relay_login = relay.clone();
            let relay_login_nonce = relay.clone();
            let relay_api = relay.clone();
            router
                .route(
                    "/bridge",
                    get(move |ws: axum::extract::ws::WebSocketUpgrade| {
                        let relay = relay_bridge.clone();
                        async move { crate::relay::handle_bridge_ws(ws, relay).await }
                    }),
                )
                .route(
                    "/d/{node_id}",
                    any(move |node_id: axum::extract::Path<String>,
                              req: axum::extract::Request| {
                        let relay = relay_dev_root.clone();
                        async move {
                            crate::relay::handle_device_request(relay, node_id.0, req).await
                        }
                    }),
                )
                .route(
                    "/d/{node_id}/",
                    any(move |node_id: axum::extract::Path<String>,
                              req: axum::extract::Request| {
                        let relay = relay_dev_slash.clone();
                        async move {
                            crate::relay::handle_device_request(relay, node_id.0, req).await
                        }
                    }),
                )
                .route(
                    "/d/{node_id}/{*rest}",
                    any(move |path: axum::extract::Path<(String, String)>,
                              req: axum::extract::Request| {
                        let relay = relay_dev.clone();
                        async move {
                            crate::relay::handle_device_request(relay, path.0 .0, req).await
                        }
                    }),
                )
                .route(
                    "/d/{node_id}/__auth",
                    get(move |node_id: axum::extract::Path<String>, req: axum::extract::Request| {
                        let relay = relay_auth_get.clone();
                        async move { crate::relay::handle_auth_page(relay, node_id.0, req).await }
                    })
                    .post(
                        move |node_id: axum::extract::Path<String>,
                              req: axum::extract::Request| {
                            let relay = relay_auth_post.clone();
                            async move {
                                crate::relay::handle_auth_submit(relay, node_id.0, req).await
                            }
                        },
                    ),
                )
                .route(
                    "/d/{node_id}/__challenge",
                    get(move |node_id: axum::extract::Path<String>| {
                        let relay = relay_challenge.clone();
                        async move { crate::relay::handle_device_challenge(relay, node_id.0).await }
                    }),
                )
                .route(
                    "/relay",
                    get(move |req: axum::extract::Request| {
                        let relay = relay_page.clone();
                        async move { crate::relay::handle_relay_status_page(relay, req).await }
                    }),
                )
                .route(
                    "/relay/login",
                    post(move |req: axum::extract::Request| {
                        let relay = relay_login.clone();
                        async move { crate::relay::handle_relay_login(relay, req).await }
                    }),
                )
                .route(
                    "/relay/login-nonce",
                    get(move || {
                        let relay = relay_login_nonce.clone();
                        async move { crate::relay::handle_relay_login_nonce(relay).await }
                    }),
                )
                .route(
                    "/api/relay/status",
                    get(move |req: axum::extract::Request| {
                        let relay = relay_api.clone();
                        async move { crate::relay::handle_relay_api_status(relay, req).await }
                    }),
                )
        } else {
            router
        };

        // 批次三：通道页【中继通道】端点。**无条件注册**——overview 的
        // 客户端态与 client/reconnect 独立于服务端配置；relay 未注入时
        // overview 的 server 字段诚实回 null（enabled 端点回 400）。
        // dashboard 信任边界（与 /api/status 同语义：本机/内网）。
        // `--relay` 纯中继例外：无 dashboard 消费这些端点（服务端态走
        // /relay 状态页的 /api/relay/status），不挂。
        let router = if self.relay_only {
            router
        } else {
            let relay_overview = self.relay.clone();
            let relay_enabled = self.relay.clone();
            router
                .route(
                    "/api/relay/overview",
                    get(move || {
                        let relay = relay_overview.clone();
                        async move { crate::relay::handle_relay_api_overview(relay).await }
                    }),
                )
                .route(
                    "/api/relay/enabled",
                    post(move |req: axum::extract::Request| {
                        let relay = relay_enabled.clone();
                        async move { crate::relay::handle_relay_api_enabled(relay, req).await }
                    }),
                )
                .route(
                    "/api/relay/client/reconnect",
                    post(crate::relay::handle_relay_api_client_reconnect),
                )
        };

        let router = if self.relay_only {
            router
        } else {
            // Internal control endpoint (undocumented)
            router.route(
                "/api/internal",
                axum::routing::post(crate::api_handlers::handle_api_internal),
            )
        };

        // （2026-09-22 审计修复） REST 控制面统一鉴权。route_layer 只
        // 作用于其上已注册的路由（含 /api/internal），静态文件 fallback
        // 不受影响；豁免清单见 `auth_exempt_path`。relay-only 形态**不挂**：
        // 其路由面（/bridge、/d/*、/relay、/relay/login、/api/relay/status、
        // /health）是 relay 自有信任边界（设备/管理侧鉴权在 relay 模块内），
        // dashboard token 对其无意义，挂上会把 relay 整体 401。
        // BUG-20261107-006（2026-11-07）：全量（dashboard hub）形态同样注册
        // 这批 relay 路由（set_relay 注入后），却被上面的 route_layer 覆盖且
        // 不在豁免清单——auth_token 非空时 relay 整体 401。修复 = 豁免清单
        // 增补五条 relay 自有信任边界路径（批次三 dashboard 端点保持鉴权）。
        // CORS 装配四态（BUG-20261121-004，2026-10-16 hardening 的扩展）：
        // cors_manager 在位（gateway 生产装配经 set_cors_manager 注入）→
        // managed 层，config.cors.json 完整语义生效（显式 origins 精确 ∨
        // allow_localhost 任意端口 ∨ CDN 子域 ∨ development_mode 分流），
        // 判定单一真相源 origin_allowed（与 CORSManager::check_origin /
        // CLI `cors validate` 同源）。此前三态只读 WebServerConfig 两快照
        // 字段，manager 的 allow_localhost/CDN 在装配层是死键。
        // manager None（测试字面量装配/无 CORS 配置启动）→ 回落旧三态：
        // 显式 origin 列表 → 生产层；显式 allow_all → dev 层（`*`）；二者
        // 皆无 → restrictive（拒绝跨域）。旧「空列表 = allow-all」缺省已
        // 废除——配置缺失不再静默变成 `*`。dashboard/独立页/share 都是同
        // 源服务，restrictive 不影响内建流；跨端开发场景走 development_mode
        // 显式放开。
        let cors_mode = if let Some(mgr) = self.cors_manager.as_ref() {
            let cfg = mgr.config();
            tracing::info!(
                origins = cfg.allowed_origins.len(),
                development_mode = cfg.development_mode,
                allow_localhost = cfg.allow_localhost,
                cdn_domains = cfg.allowed_cdn_domains.len(),
                "[WebServer] CORS: managed config (config.cors.json)"
            );
            crate::cors::cors_layer_from_manager(mgr)
        } else if !self.config.cors_origins.is_empty() {
            tracing::info!(
                origins = self.config.cors_origins.len(),
                "[WebServer] CORS: production (explicit allowlist)"
            );
            crate::cors::production_cors_layer(&self.config.cors_origins)
        } else if self.config.cors_allow_all {
            tracing::warn!(
                "[WebServer] CORS: allow-all enabled explicitly (development_mode) — do not expose to untrusted networks"
            );
            dev_cors_layer()
        } else {
            tracing::info!("[WebServer] CORS: restrictive (same-origin only)");
            crate::cors::restrictive_cors_layer()
        };
        let cors = cors_mode;
        let mut router = if self.relay_only {
            router.layer(cors).with_state(state.clone())
        } else {
            // 闭包捕获 ws_path（AppState 不携带它，且测试里 120+ 处字面量
            // 构造 AppState，加字段会大面积破坏）——workflow_chat 豁免只对
            // WS 路径成立，其余路径照常鉴权。
            let ws_path = self.config.ws_path.clone();
            let auth_state = state.clone();
            let mut router = router.route_layer(axum::middleware::from_fn(
                move |req: axum::extract::Request, next: axum::middleware::Next| {
                    let ws_path = ws_path.clone();
                    let state = auth_state.clone();
                    async move { auth_middleware(AxumState(state), req, next, &ws_path).await }
                },
            ));
            // （2026-11-19） 网关流控——挂在 auth **外层**（洪水
            // 先于鉴权被拒，不给未认证请求消耗鉴权/处理器资源的机会），
            // CORS 再外一层（preflight OPTIONS 不计费）。缺省未注入 =
            // 不挂（enabled 缺省 false，既有部署零行为变化）。
            if let Some(ref limiter) = self.rate_limiter
                && limiter.enabled()
            {
                tracing::info!(
                    "[WebServer] rate limiting: /api/* token bucket + SSE stream concurrency gate"
                );
                let limiter = limiter.clone();
                router =
                    router.route_layer(axum::middleware::from_fn(
                        move |req: axum::extract::Request, next: axum::middleware::Next| {
                            let limiter = limiter.clone();
                            async move {
                                crate::rate_limit::rate_limit_middleware(limiter, req, next).await
                            }
                        },
                    ));
            }
            // CORS layer（外层——preflight OPTIONS 不进鉴权闸）
            router.layer(cors).with_state(state.clone())
        };

        // Add static file serving if configured（`--relay` 纯中继不挂——
        // dashboard 静态资源无装配价值，未匹配路径一律 404；run_relay 侧
        // 也不传 static_files，双保险）。
        if self.relay_only {
            tracing::info!("[WebServer] relay-only：dashboard 静态资源不装配（未匹配路径 404）");
        } else if let Some(ref files) = self.config.static_files {
            // In-memory static file serving (zero disk IO)
            let files = files.clone();
            tracing::info!("[WebServer] Serving static files from embedded memory");
            router = router.fallback(move |req: axum::extract::Request| {
                let files = files.clone();
                async move {
                    // Handle CORS preflight for static assets (WebKitGTK may send
                    // OPTIONS before loading module scripts with crossorigin attr).
                    if req.method() == http::method::Method::OPTIONS {
                        let origin = req
                            .headers()
                            .get(http::header::ORIGIN)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("*")
                            .to_string();
                        return (
                            axum::http::StatusCode::NO_CONTENT,
                            [
                                (http::header::ACCESS_CONTROL_ALLOW_ORIGIN, origin),
                                (
                                    http::header::ACCESS_CONTROL_ALLOW_METHODS,
                                    "GET, OPTIONS".to_string(),
                                ),
                                (http::header::ACCESS_CONTROL_ALLOW_HEADERS, "*".to_string()),
                                (http::header::VARY, "Origin".to_string()),
                            ],
                        )
                            .into_response();
                    }
                    serve_embedded_static(files, req).await
                }
            });
        } else if let Some(ref static_dir) = self.config.static_dir {
            let dir_path = PathBuf::from(static_dir);
            if dir_path.exists() && dir_path.is_dir() {
                tracing::info!(
                    static_dir = %static_dir,
                    "[WebServer] Serving static files from directory"
                );
                let serve_dir = ServeDir::new(&dir_path).append_index_html_on_directories(true);
                // Wrap ServeDir with a response header layer that appends
                // `; charset=utf-8` to text/* Content-Type headers. Without this,
                // browsers in CJK locales (Chinese Windows) may default to GBK
                // and render the Chinese UI text as garbled characters.
                let layered = tower::ServiceBuilder::new()
                    .layer(tower_http::set_header::SetResponseHeaderLayer::overriding(
                        http::header::CONTENT_TYPE,
                        |response: &http::Response<_>| {
                            let ct = response
                                .headers()
                                .get(http::header::CONTENT_TYPE)
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("");
                            if ct.starts_with("text/") && !ct.contains("charset") {
                                format!("{}; charset=utf-8", ct).parse().ok()
                            } else {
                                None
                            }
                        },
                    ))
                    // HTML 壳恒 no-cache（与嵌入路径 apply_html_no_cache 同语义）：
                    // 旧壳引用已删 chunk = 升级后懒加载路由 404。
                    .layer(tower_http::set_header::SetResponseHeaderLayer::overriding(
                        http::header::CACHE_CONTROL,
                        |response: &http::Response<_>| {
                            let ct = response
                                .headers()
                                .get(http::header::CONTENT_TYPE)
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("");
                            ct.starts_with("text/html")
                                .then(|| http::header::HeaderValue::from_static("no-cache"))
                        },
                    ))
                    .service(serve_dir);
                router = router.fallback_service(layered);
            } else {
                tracing::warn!(
                    static_dir = %static_dir,
                    "[WebServer] Static directory not found or not a directory, skipping static file serving"
                );
            }
        }

        // 皮肤包路由（`.nbskin` 分发；挂鉴权层之外——CSS 只是主题变量，
        // 无敏感面，与 index.html 等静态资源同信任级）。`--relay` 纯中继
        // 不挂（dashboard 面整体不存在）；`set_skins` 未注入也不挂。
        // 解析/注入在前端，服务端只做包内 CSS 分发。`skins` feature 关
        // 时整段不编译（IoT 裁剪面）。home 传给脚本闸
        //（`ui.skins.allow_scripts` 每请求现读，fail-closed）。
        #[cfg(feature = "skins")]
        if !self.relay_only
            && let Some(skins) = crate::skins::skin_router(
                self.skins_dir.clone(),
                self.skin_id_handle(),
                self.config.home.clone(),
            )
        {
            router = router.merge(skins);
        }

        // 桥子路径外壳（goal 批次二）：`/d/<自身 node_id>/` 前缀剥离 +
        // HTML `<base href>` 注入。**不能**用 `Router::layer`——axum 0.8
        // 的 layer 运行于路由匹配之后（routing/mod.rs `Router::layer` →
        // path_router.layer 包装 endpoint），改 URI 来不及；外壳形态
        // （无路由 Router + fallback_service）保证改写在匹配前发生。
        // `/d/<他人>/` 转发请求在外壳内原样透传。无身份（--relay）时
        // 前缀剥离永不命中，但直连 base 注入仍生效（相对构建产物在
        // `/chat/` 等子路径入口的正确性必需）。
        let inner = router;
        tracing::info!("[WebServer] Router built, routes registered");
        Router::new().fallback_service(crate::relay::BridgeSubpathService::new(
            self.bridge_node_id.clone(),
            inner,
        ))
    }

    /// Get the event hub.
    pub fn event_hub(&self) -> &Arc<EventHub> {
        &self.event_hub
    }

    /// Get the session manager.
    pub fn session_manager(&self) -> &Arc<SessionManager> {
        &self.session_manager
    }

    /// Get the running state.
    pub fn is_running(&self) -> bool {
        self.running.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Start the web server. Blocks until the server shuts down.
    /// Returns the actual bound address (useful when port 0 is used for OS-assigned random port).
    pub async fn start(&self) -> Result<SocketAddr, String> {
        tracing::info!(
            listen_addr = %self.config.listen_addr,
            "[WebServer] Starting web server"
        );

        let addr: SocketAddr = self.config.listen_addr.parse().map_err(|e| {
            tracing::error!(
                "[WebServer] Invalid listen address '{}': {}",
                self.config.listen_addr,
                e
            );
            format!("invalid listen address: {}", e)
        })?;
        // 无锚 legacy 大桶启动归档（2026-12-04 根修配套）：无锚 chat.send 已在
        // websocket_handler 读循环拒绝，历史遗留的共享大桶文件在此移出会话
        // 命名空间（幂等，best-effort 不阻塞启动）。
        if let Some(ws) = self.config.workspace.as_deref() {
            crate::handlers::logs::archive_unanchored_legacy_bucket(ws);
        }
        let app = self.build_router();
        // bind 失败端口走查（幽灵占用/TIME_WAIT 恢复）：49000~50000 带内
        // 循环往复、绕满一圈才 loud 失败；详见 bind_with_port_walk。
        let listener = bind_with_port_walk(addr.ip(), addr.port(), self.reserve_ws_port).await?;

        let actual_addr = listener
            .local_addr()
            .map_err(|e| format!("failed to get local addr: {}", e))?;

        self.running
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _bg_guard = ServerBackgroundGuard {
            running: self.running.clone(),
            status_handle: start_publish_status_loop(
                self.event_hub.clone(),
                self.session_count.clone(),
                self.config.version.clone(),
                self.start_time,
                self.running.clone(),
            ),
            // M1a: tool events → Dashboard WS push + EventHub (no-op if the
            // gateway never injected a receiver).
            pump_handle: self.start_agent_event_pump(),
        };

        tracing::info!("[WebServer] Listening on {}", actual_addr);
        // 缺陷 12 修复（2026-09-23）：必须以 with_connect_info 形态挂服务——
        // webhook handler（限流/审计）提取 ConnectInfo<SocketAddr>，裸 Router
        // 形态下该扩展不存在，POST/GET /api/workflow/webhook/:name 必 500，
        // webhook 功能整体不可用。
        let serve_res = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .map_err(|e| {
            tracing::error!("[WebServer] Server error: {}", e);
            format!("server error: {}", e)
        });

        // serve 退出（正常/出错）：唤醒长寿命连接面任务（SSE/WS/relay 泵），
        // running 与状态循环/事件泵由 _bg_guard Drop 对称收口。
        self.event_hub.signal_shutdown();
        crate::plugin_channels::signal_shutdown_all();
        if let Some(ref relay) = self.relay {
            relay.shutdown();
        }
        serve_res?;
        Ok(actual_addr)
    }

    /// Start the web server with graceful shutdown signal.
    /// `bound_tx`: if provided, the actual bound address is sent immediately after bind
    /// (before the serve loop blocks), so callers can discover the real port when using port 0.
    pub async fn start_with_shutdown(
        &self,
        mut shutdown_rx: tokio::sync::broadcast::Receiver<()>,
        bound_tx: Option<tokio::sync::oneshot::Sender<SocketAddr>>,
    ) -> Result<(), String> {
        tracing::info!(
            listen_addr = %self.config.listen_addr,
            "[WebServer] Starting web server with graceful shutdown"
        );

        let addr: SocketAddr = self.config.listen_addr.parse().map_err(|e| {
            tracing::error!(
                "[WebServer] Invalid listen address '{}': {}",
                self.config.listen_addr,
                e
            );
            format!("invalid listen address: {}", e)
        })?;
        // 无锚 legacy 大桶启动归档（2026-12-04 根修配套）：无锚 chat.send 已在
        // websocket_handler 读循环拒绝，历史遗留的共享大桶文件在此移出会话
        // 命名空间（幂等，best-effort 不阻塞启动）。
        if let Some(ws) = self.config.workspace.as_deref() {
            crate::handlers::logs::archive_unanchored_legacy_bucket(ws);
        }
        let app = self.build_router();
        // bind 失败端口走查（幽灵占用/TIME_WAIT 恢复）：49000~50000 带内
        // 循环往复、绕满一圈才 loud 失败；详见 bind_with_port_walk。
        let listener = bind_with_port_walk(addr.ip(), addr.port(), self.reserve_ws_port).await?;

        let actual_addr = listener
            .local_addr()
            .map_err(|e| format!("failed to get local addr: {}", e))?;

        self.running
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let _bg_guard = ServerBackgroundGuard {
            running: self.running.clone(),
            status_handle: start_publish_status_loop(
                self.event_hub.clone(),
                self.session_count.clone(),
                self.config.version.clone(),
                self.start_time,
                self.running.clone(),
            ),
            // M1a: tool events → Dashboard WS push + EventHub (no-op if the
            // gateway never injected a receiver).
            pump_handle: self.start_agent_event_pump(),
        };

        // Send the actual address immediately so the caller knows the real port.
        if let Some(tx) = bound_tx {
            let _ = tx.send(actual_addr);
        }

        tracing::info!("[WebServer] Listening on {}", actual_addr);

        // 停机治理（2026-09-06_gateway-shutdown-tokio-timer-panic-noise）：
        // 此前 `tokio::select!` 裸 drop `axum::serve(...)` 既未通知 hyper 停收连接，
        // 又未取消 SSE/KeepAlive/状态发布定时器/事件泵/relay 维护循环，导致关停尾声
        // 残留带 tokio timer 的脱管任务在 runtime 销毁期撞 timer panic。
        // 改走 `with_graceful_shutdown` + `EventHub::signal_shutdown` + `RelayServer::shutdown`
        // + 有界排空窗（2s，避免 Step 24 drain 窗口内仍保活的 Dashboard WS 或慢客户端
        // 阻塞停机）；running 与状态循环/事件泵由 _bg_guard Drop 对称收口。
        let running_on_shutdown = self.running.clone();
        let event_hub_on_shutdown = self.event_hub.clone();
        let relay_on_shutdown = self.relay.clone();
        let (grace_tx, grace_rx) = tokio::sync::oneshot::channel::<()>();

        let serve_fut = std::future::IntoFuture::into_future(
            axum::serve(
                listener,
                // 缺陷 12 修复（2026-09-23）：同 start()——with_connect_info 挂载，
                // 否则 webhook handler 的 ConnectInfo 提取必 500。
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                let _ = shutdown_rx.recv().await;
                tracing::info!("[WebServer] Shutdown signal received");
                running_on_shutdown.store(false, std::sync::atomic::Ordering::SeqCst);
                event_hub_on_shutdown.signal_shutdown();
                crate::plugin_channels::signal_shutdown_all();
                if let Some(ref relay) = relay_on_shutdown {
                    relay.shutdown();
                }
                let _ = grace_tx.send(());
            }),
        );

        tokio::pin!(serve_fut);

        let serve_res = tokio::select! {
            result = &mut serve_fut => Some(result),
            _ = grace_rx => {
                match tokio::time::timeout(Duration::from_secs(2), &mut serve_fut).await {
                    Ok(result) => Some(result),
                    Err(_) => {
                        tracing::debug!(
                            "[WebServer] Graceful drain timed out after 2s; finishing server task"
                        );
                        None
                    }
                }
            }
        };

        // serve 退出（graceful 完成 / 2s drain 超时 / listener 出错）：幂等补发
        // 停机信号唤醒残留连接面任务；running 与状态循环/事件泵由 _bg_guard
        // Drop 对称收口。
        self.event_hub.signal_shutdown();
        crate::plugin_channels::signal_shutdown_all();
        if let Some(ref relay) = self.relay {
            relay.shutdown();
        }

        if let Some(result) = serve_res {
            result.map_err(|e| format!("server error: {}", e))?;
        }
        Ok(())
    }

    /// Stop the web server.
    pub fn stop(&self) {
        tracing::info!("[WebServer] Stopping web server");
        self.running
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.event_hub.signal_shutdown();
        crate::plugin_channels::signal_shutdown_all();
        if let Some(ref relay) = self.relay {
            relay.shutdown();
        }
    }
}

// ---------------------------------------------------------------------------
// Static files utility
// ---------------------------------------------------------------------------

/// Determine Content-Type for a static file path.
pub(crate) fn content_type_for(path: &str) -> String {
    let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
    let ct = match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "svg" => "image/svg+xml; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        "ico" => "image/x-icon",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "eot" => "application/vnd.ms-fontobject",
        "wasm" => "application/wasm",
        "map" => "application/json; charset=utf-8",
        _ => "application/octet-stream",
    };
    ct.to_string()
}

/// CORS headers appended to every static-file response.
///
/// The main CORS middleware is applied to the route router via `.layer()`,
/// but on Linux/WebKitGTK the fallback handler may not inherit it.
/// WebKitGTK is stricter than WebView2 (Chromium) about `crossorigin`
/// module scripts — without `Access-Control-Allow-Origin` it silently
/// blocks the JS, resulting in a blank page.
fn cors_origin_value(req: &axum::extract::Request) -> String {
    req.headers()
        .get(http::header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("*")
        .to_string()
}

/// Serve a static file request from an in-memory `StaticFiles` provider.
///
/// 1. Exact path match
/// 2. Path-prefix rule: `workflow/chat/<anything>` → `workflow-chat.html`
///    (the standalone entry; the rest of the path is parsed client-side)
/// 3. SPA fallback: paths without a file extension → index.html
/// 4. 404
///
/// Exact `/chat` + `/chat/` are handled inside rule 3's slot: they serve the
/// standalone chat page shell (`chat/index.html`) rather than the dashboard
/// fallback (L2b). Deeper `/chat/<x>` paths keep the SPA fallback.
async fn serve_embedded_static(
    files: Arc<dyn StaticFiles>,
    req: axum::extract::Request,
) -> axum::response::Response {
    apply_html_no_cache(serve_embedded_static_inner(files, req).await)
}

/// HTML 壳响应统一补 `Cache-Control: no-cache`（2026-10-15 部署旧壳缓存三撞
/// 墙根修）：前端每次构建资产文件名换哈希，浏览器启发式缓存的旧 index.html
/// 指向已删除 chunk → 懒加载路由 404（设置页打不开/新页签消失），只能
/// Ctrl+F5 自救。带 hash 的资产内容寻址、缓存安全，不加头维持启发式缓存；
/// 404 等无 Content-Type 的响应不受影响。
fn apply_html_no_cache(mut resp: axum::response::Response) -> axum::response::Response {
    let is_html = resp
        .headers()
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("text/html"));
    if is_html {
        resp.headers_mut().insert(
            http::header::CACHE_CONTROL,
            http::header::HeaderValue::from_static("no-cache"),
        );
    }
    resp
}

async fn serve_embedded_static_inner(
    files: Arc<dyn StaticFiles>,
    req: axum::extract::Request,
) -> axum::response::Response {
    let path = req.uri().path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    let origin = cors_origin_value(&req);

    // 1. Exact match
    if let Some(content) = files.get_file(path) {
        let ct = content_type_for(path);
        return (
            axum::http::StatusCode::OK,
            [
                (http::header::CONTENT_TYPE, ct),
                (http::header::ACCESS_CONTROL_ALLOW_ORIGIN, origin),
                (http::header::VARY, "Origin".to_string()),
            ],
            content,
        )
            .into_response();
    }

    // 2. Path-prefix rule: standalone workflow-chat page.
    //    The 8-hex index lives in the URL path (not query), so any path
    //    beginning with `workflow/chat/` serves the same HTML shell; the
    //    client reads window.location.pathname to know which workflow to
    //    resolve.
    if path.starts_with("workflow/chat/")
        && let Some(content) = files.get_file("workflow-chat/index.html")
    {
        return (
            axum::http::StatusCode::OK,
            [
                (
                    http::header::CONTENT_TYPE,
                    "text/html; charset=utf-8".to_string(),
                ),
                (http::header::ACCESS_CONTROL_ALLOW_ORIGIN, origin),
                (http::header::VARY, "Origin".to_string()),
            ],
            content,
        )
            .into_response();
    }

    // 2b. Standalone chat page（LO2，2026-09-04 四轮盲审）：`/chat` 与
    //     `/chat/` 都直达 chat 壳——旧行为两者都落到 SPA fallback 的
    //     index.html（Dashboard），用户从友好的 /chat 地址进来看到的是
    //     错页面。chat 入口无子路径语义（不像 workflow/chat 的 index 在
    //     path 里），精确匹配两级即可；更深层 /chat/foo 不劫持。
    if (path == "chat" || path == "chat/")
        && let Some(content) = files.get_file("chat/index.html")
    {
        return (
            axum::http::StatusCode::OK,
            [
                (
                    http::header::CONTENT_TYPE,
                    "text/html; charset=utf-8".to_string(),
                ),
                (http::header::ACCESS_CONTROL_ALLOW_ORIGIN, origin),
                (http::header::VARY, "Origin".to_string()),
            ],
            content,
        )
            .into_response();
    }

    // 2c. 会话分享只读页（2026-09-07）：`/share` 与 `/share/` 直达
    //     share 壳（token 在 ?t= 查询参数里，无子路径语义）。不加此规则
    //     两者都会落到 SPA fallback 的 Dashboard index.html——分享链接
    //     打开的是错页面。资产（js/css）带 hash 后缀走规则 1 精确匹配。
    if (path == "share" || path == "share/")
        && let Some(content) = files.get_file("share/index.html")
    {
        return (
            axum::http::StatusCode::OK,
            [
                (
                    http::header::CONTENT_TYPE,
                    "text/html; charset=utf-8".to_string(),
                ),
                (http::header::ACCESS_CONTROL_ALLOW_ORIGIN, origin),
                (http::header::VARY, "Origin".to_string()),
            ],
            content,
        )
            .into_response();
    }

    // 2d. `/workflow-chat` 与 `/workflow-chat/` 直达 workflow-chat 壳
    //     （BUG-20261208-049：同 2b/2c 族，防裸目录形态落 SPA fallback
    //     打开错页面；应用内规范形态 /workflow/chat/<8hex> 走规则 2）。
    if (path == "workflow-chat" || path == "workflow-chat/")
        && let Some(content) = files.get_file("workflow-chat/index.html")
    {
        return (
            axum::http::StatusCode::OK,
            [
                (
                    http::header::CONTENT_TYPE,
                    "text/html; charset=utf-8".to_string(),
                ),
                (http::header::ACCESS_CONTROL_ALLOW_ORIGIN, origin),
                (http::header::VARY, "Origin".to_string()),
            ],
            content,
        )
            .into_response();
    }

    // 2e. `/prompt-viewer` 与 `/prompt-viewer/` 直达 prompt-viewer 壳
    //     （BUG-20261208-049：同 2b/2c 族；应用内链接的
    //     prompt-viewer/index.html?... 相对形态走规则 1 精确匹配）。
    if (path == "prompt-viewer" || path == "prompt-viewer/")
        && let Some(content) = files.get_file("prompt-viewer/index.html")
    {
        return (
            axum::http::StatusCode::OK,
            [
                (
                    http::header::CONTENT_TYPE,
                    "text/html; charset=utf-8".to_string(),
                ),
                (http::header::ACCESS_CONTROL_ALLOW_ORIGIN, origin),
                (http::header::VARY, "Origin".to_string()),
            ],
            content,
        )
            .into_response();
    }

    // 3. SPA fallback: no file extension → serve index.html
    if !path.contains('.')
        && let Some(content) = files.get_file("index.html")
    {
        return (
            axum::http::StatusCode::OK,
            [
                (
                    http::header::CONTENT_TYPE,
                    "text/html; charset=utf-8".to_string(),
                ),
                (http::header::ACCESS_CONTROL_ALLOW_ORIGIN, origin),
                (http::header::VARY, "Origin".to_string()),
            ],
            content,
        )
            .into_response();
    }

    // 4. 404
    (axum::http::StatusCode::NOT_FOUND, "Not Found").into_response()
}

/// Resolve the static files directory.
///
/// Checks in order:
/// 1. Explicit path provided
/// 2. `workspace/static/` directory
/// 3. `./static/` directory
///
/// Returns None if no valid static directory is found.
pub fn resolve_static_dir(explicit_path: Option<&str>, workspace: Option<&str>) -> Option<String> {
    // 1. Explicit path
    if let Some(path) = explicit_path {
        let p = PathBuf::from(path);
        if p.exists() && p.is_dir() {
            return Some(path.to_string());
        }
        tracing::warn!("[WebServer] Explicit static dir not found: {}", path);
    }

    // 2. workspace/static/
    if let Some(ws) = workspace {
        let ws_static = PathBuf::from(ws).join("static");
        if ws_static.exists() && ws_static.is_dir() {
            return Some(ws_static.to_string_lossy().to_string());
        }
    }

    // 3. ./static/
    let local_static = PathBuf::from("static");
    if local_static.exists() && local_static.is_dir() {
        return Some("static".to_string());
    }

    None
}

// ---------------------------------------------------------------------------
// Embedded static files support
// ---------------------------------------------------------------------------

/// Trait for providing static file content.
/// Can be implemented for embedded files or directory-based serving.
pub trait StaticFiles: Send + Sync {
    /// Get a file's content by path (relative to static root).
    fn get_file(&self, path: &str) -> Option<Vec<u8>>;

    /// Check if a file exists.
    fn has_file(&self, path: &str) -> bool {
        self.get_file(path).is_some()
    }

    /// List all files in the static directory.
    fn list_files(&self) -> Vec<String>;
}

/// Directory-based static file provider.
pub struct DirectoryStaticFiles {
    base_dir: PathBuf,
}

impl DirectoryStaticFiles {
    /// Create a new directory-based static file provider.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: dir.into(),
        }
    }
}

impl StaticFiles for DirectoryStaticFiles {
    fn get_file(&self, path: &str) -> Option<Vec<u8>> {
        // Security: prevent path traversal.
        let path = path.trim_start_matches('/');
        if path.contains("..") {
            return None;
        }

        let full_path = self.base_dir.join(path);
        let canonical_base = self.base_dir.canonicalize().ok()?;
        let canonical_target = full_path.canonicalize().ok()?;
        if !canonical_target.starts_with(&canonical_base) {
            return None;
        }

        std::fs::read(&canonical_target).ok()
    }

    fn list_files(&self) -> Vec<String> {
        let mut files = Vec::new();
        let canonical_base = match self.base_dir.canonicalize() {
            Ok(p) => p,
            Err(_) => return files,
        };

        fn walk(dir: &std::path::Path, base: &std::path::Path, files: &mut Vec<String>) {
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    // 链接条目（symlink/junction）不跟进也不列举——目录内
                    // junction 环下 Path::is_dir()（跟随链接）会无限递归栈
                    // 溢出（entry.file_type() 不跟随链接）。
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if ft.is_symlink() {
                        continue;
                    }
                    if ft.is_dir() {
                        walk(&path, base, files);
                    } else if let Ok(rel) = path.strip_prefix(base) {
                        files.push(rel.to_string_lossy().replace('\\', "/"));
                    }
                }
            }
        }

        walk(&canonical_base, &canonical_base, &mut files);
        files
    }
}

// ---------------------------------------------------------------------------
// Handler: Health check
// ---------------------------------------------------------------------------

/// Health check handler. Returns `{"status":"ok","running":true/false,"sessions":N}`.
pub async fn handle_health(AxumState(state): AxumState<Arc<AppState>>) -> Json<serde_json::Value> {
    let session_count = state
        .session_count
        .load(std::sync::atomic::Ordering::SeqCst);
    let running = state.running.load(std::sync::atomic::Ordering::SeqCst);
    Json(serde_json::json!({
        "status": "ok",
        "running": running,
        "sessions": session_count,
    }))
}

// ---------------------------------------------------------------------------
// Handler: SSE event stream
// ---------------------------------------------------------------------------

/// SSE event stream handler.
///
/// Subscribes to the EventHub and streams events to the client as
/// `event: <type>\ndata: <json>\nid: <seq>\n\n` frames. Includes an initial heartbeat.
///
/// （devtool-upgrade 阶段 6） 断线补拉：每帧带 `id: <seq>`；浏览器
/// EventSource 重连时**自动**回传 `Last-Event-ID` header——端点开头从
/// EventHub 环形缓冲重放 seq>last 的事件（先重放后进 live，seq 游标去重）；
/// 缺口已滑出缓冲 → 先发 `resync` 提示事件（前端全量刷新兜底）。
/// broadcast `Lagged`（慢消费者丢帧）同路补偿——从缓冲回捞而非裸 continue。
/// 从任意 [`EventHub`] 构造完整 SSE 响应流（主 hub 与每插件独立 hub 共享
/// 同一实现：断线补拉 / resync / ephemeral / Lagged 回捞 / RAII 订阅计数
/// 守卫 / shutdown 取消令牌，零重复代码）。`headers` 只在构造期读取
/// `last-event-id`（Copy `Option<u64>`）——流体内不持有引用。
pub fn sse_stream_from_hub(
    event_hub: Arc<EventHub>,
    headers: &HeaderMap,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>> + use<>> {
    // 浏览器 EventSource 重连自动回传的断点游标（HeaderMap 键大小写不敏感）。
    let mut receiver = event_hub.subscribe();
    // BUG-20261025-14：订阅计数 RAII 守卫。客户端断连时 axum 直接 drop 流体
    // （不是跑完循环），尾部手工 unsubscribe 永不执行 → subscriber_count 单调
    // 泄漏，board/usage 空闲跳过 watcher 的 `== 0` 闸永久失效。守卫 move 进
    // 生成器：无论自然结束还是中途 drop 都析构归还。
    let subscription_guard = event_hub.subscription_guard();
    let last_id: Option<u64> = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());

    // L2（R32）：重连游标决议收口到 EventHub::resolve_reconnect——重启签名
    // （Last-Event-ID 超前于服务端 latest = 网关重启 seq 域重置）归零游标并
    // 按 0 重放，不再盲目 last_sent = after 让 live 去重闸吞掉整个新域。
    let (mut last_sent, replay, gap) = event_hub.resolve_reconnect(last_id);
    let gap_hint = gap.then(|| {
        serde_json::json!({
            "reason": "events_outside_replay_window",
            "latest_seq": event_hub.latest_seq(),
        })
        .to_string()
    });
    let shutdown_token = event_hub.shutdown_token();

    let stream = async_stream::stream! {
        // 守卫移入生成器状态机：drop 即归还订阅计数（BUG-20261025-14）。
        let _subscription_guard = subscription_guard;
        if shutdown_token.is_cancelled() {
            tracing::debug!("[WebServer] SSE stream skipped (server shutting down)");
            return;
        }
        tracing::debug!("[WebServer] SSE stream started");
        // Send initial heartbeat
        let heartbeat_data = serde_json::json!({"ts": chrono::Local::now().to_rfc3339()});
        yield Ok(SseEvent::default()
            .event("heartbeat")
            .data(heartbeat_data.to_string()));

        // 断线补拉：先重放缓冲内缺口
        if let Some(hint) = gap_hint {
            yield Ok(SseEvent::default().event("resync").data(hint));
        }
        for event in replay {
            last_sent = last_sent.max(event.seq);
            let data = serde_json::to_string(&event.data).unwrap_or_default();
            yield Ok(SseEvent::default()
                .event(event.event_type.clone())
                .id(event.seq.to_string())
                .data(data));
        }

        // Stream events from the event hub
        loop {
            if shutdown_token.is_cancelled() {
                tracing::debug!("[WebServer] SSE stream closing on server shutdown");
                break;
            }
            let recv_res = tokio::select! {
                biased;
                _ = shutdown_token.cancelled() => {
                    tracing::debug!("[WebServer] SSE stream closing on server shutdown");
                    break;
                }
                res = receiver.recv() => res,
            };
            match recv_res {
                Ok(event) => {
                    // ephemeral 事件（seq==0，publish_ephemeral）——无 id、
                    // 不推进 last_sent 游标、不参与重放去重；只投递在线订阅者
                    // （缺省去重分支 `0 <= last_sent` 恒真会把它整类丢掉，故
                    // 前置专发）。
                    if event.seq == 0 {
                        let data = serde_json::to_string(&event.data).unwrap_or_default();
                        yield Ok(SseEvent::default().event(&event.event_type).data(data));
                        continue;
                    }
                    // 重放桥接期已送达的 seq 跳过（订阅先于重放快照所致重叠）
                    if event.seq <= last_sent {
                        continue;
                    }
                    last_sent = event.seq;
                    let data = serde_json::to_string(&event.data).unwrap_or_default();
                    yield Ok(SseEvent::default()
                        .event(&event.event_type)
                        .id(event.seq.to_string())
                        .data(data));
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    // 慢消费者丢帧从环形缓冲回捞（原实现裸 continue=丢事件
                    // 无补偿）；滑出缓冲才 resync。
                    tracing::warn!("[WebServer] SSE client lagged by {} events, backfilling from replay buffer", n);
                    let (backfill, gap) = event_hub.replay_after(last_sent);
                    if gap {
                        yield Ok(SseEvent::default()
                            .event("resync")
                            .data(serde_json::json!({
                                "reason": "lag_beyond_replay_window",
                                "latest_seq": event_hub.latest_seq(),
                            }).to_string()));
                    }
                    for event in backfill {
                        last_sent = last_sent.max(event.seq);
                        let data = serde_json::to_string(&event.data).unwrap_or_default();
                        yield Ok(SseEvent::default()
                            .event(event.event_type.clone())
                            .id(event.seq.to_string())
                            .data(data));
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                    tracing::debug!("[WebServer] SSE event channel closed, ending stream");
                    break;
                }
            }
        }

        // 订阅计数由 _subscription_guard 析构归还（BUG-20261025-14）——
        // 此处曾手工 unsubscribe，断连 drop 路径覆盖不到。
        tracing::debug!("[WebServer] SSE stream ended");
    };

    Sse::new(stream).keep_alive(KeepAlive::default())
}

pub async fn handle_events_stream(
    AxumState(state): AxumState<Arc<AppState>>,
    headers: HeaderMap,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    sse_stream_from_hub(state.event_hub.clone(), &headers)
}

/// 每插件独立 SSE 端点（`GET /api/plugins/{plugin}/events/stream`）。
/// 已注册 → 返回该插件专属 [`EventHub`] 的 SSE 流（独立 seq/重放/订阅面）；
/// 未注册 → `404 Not Found`（诚实降级，绝不回落主 `EventHub`）。
pub async fn handle_plugin_events_stream(
    axum::extract::Path(plugin): axum::extract::Path<String>,
    headers: HeaderMap,
) -> axum::response::Response {
    match crate::plugin_channels::get_plugin_event_hub(&plugin) {
        Some(hub) => sse_stream_from_hub(hub, &headers).into_response(),
        None => (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": format!("plugin event channel not registered: {plugin}")
            })),
        )
            .into_response(),
    }
}

// ---------------------------------------------------------------------------
// Process messages (bus bridge)
// ---------------------------------------------------------------------------

/// Process incoming messages from the WebSocket message channel and publish
/// them to the message bus as InboundMessage. (No conv_router — legacy 2-arg
/// entry point kept for tests / simpler callers.)
pub async fn process_messages(
    rx: mpsc::UnboundedReceiver<crate::websocket_handler::IncomingMessage>,
    bus: Arc<MessageBus>,
) {
    process_messages_with_router(rx, bus, None, None, None).await;
}

/// Same as [`process_messages`] but also records conversation→chat_id
/// bindings into `conv_router` (when provided) so cron jobs can live-push
/// replies to the targeted conversation's open tab (Opt 2). `session_manager`
/// (when provided) enables the P8 user-row echo: the inbound user row is
/// recorded into the chat_event_log ring and echoed back to the sending
/// connection (see the record block below). `inbound_filters` (when
/// provided) runs the 入站过滤链 against each built InboundMessage before
/// `bus.publish_inbound` — `Intercepted` messages are answered in-place by
/// the filter and never fan out on the bus (BUG 2026-09-23 项目会话历史修复).
pub async fn process_messages_with_router(
    mut rx: mpsc::UnboundedReceiver<crate::websocket_handler::IncomingMessage>,
    bus: Arc<MessageBus>,
    conv_router: Option<crate::conv_router::SharedConvRouter>,
    session_manager: Option<Arc<SessionManager>>,
    inbound_filters: Option<Arc<nemesis_bus::FilterChain<InboundMessage>>>,
) {
    while let Some(msg) = rx.recv().await {
        let session_key = match msg.metadata.get("session_id") {
            // Multi-session: client-chosen conversation id → own session_key
            // (agent: prefix is adopted by loop.rs:1623, bypassing routing).
            Some(sid) if !sid.is_empty() => format!(
                "{}{}",
                WEB_SESSION_KEY_PREFIX,
                nemesis_agent::session::SessionStore::sanitize_session_id(sid)
            ),
            // No session_id → the single shared default conversation "legacy".
            // ⚠ 2026-12-04 根修后本臂只剩**历史读**流量：无锚 chat.send 已在
            // websocket_handler 读循环守卫拒绝（is_unanchored_chat_send——
            // 「身份是持久化对话的代价」，协议噪音不再物化进本大桶），本臂
            // 对无锚历史读（handle_history_request 回退，nemesis-agent 侧
            // lockstep）继续成立；历史存量文件由
            // logs::archive_unanchored_legacy_bucket 启动归档移出列表命名
            // 空间。历史设计注记：曾把「无锚会话对列表不可见」当 bug 修掉
            // （"invisible to the list"），从而造出全局共享可列出大桶——
            // standalone 页/编排帧/建会话失败降级三路流量混居正是那次修复
            // 的逆向代价。
            _ => format!("{}legacy", WEB_SESSION_KEY_PREFIX),
        };

        // Opt 2: record conversation → live chat_id binding so a cron job
        // targeting this conversation can live-push its reply to this tab.
        // (The reply is persisted to history via session_key regardless.)
        if let Some(ref router) = conv_router {
            router.bind(&session_key, &msg.chat_id);
        }

        // 补全（2026-09-21）：user 行入环 + 发起连接回声帧。此前 user 行
        // 只落 chat_log（loop.rs turn 开始时）与发送方本地视图，环形补拉窗
        // 口里没有 user 行——多端场景（第二标签）的落后信号即便走增量 sync
        // 也拉不到它，而「游标短路」修掉无谓全量刷新后它就没有任何到达路径
        // （真机 F 剧本 F3 复现：tab2 只见回复不见提问）。入环后 seq 空间完
        // 整（chat 行与工具事件交错），增量通道全覆盖；回声帧推进发送方游标
        // （record 触发的 chat.activity 才能被同 seq 短路），发起方去重靠前
        // 端尾行同文比对（本地已有该行）。纯图消息（content 空）不入环——
        // 本地占位已在发送时渲染，历史恢复走 chat_log 全量，与旧行为一致。
        // ⚠️ 咽喉点流经两类消息：chat.send（用户文本）与 chat.history_request
        // （content 是请求 JSON、metadata 带 request_type="history"）——只对
        // 前者入环+回声。判据用排除式（BUG 修复 2026-09-21：history_request
        // 曾被误当 user 行入环回声，前端每个会话凭空出现一条请求 JSON「消
        // 息」并触发悬空占位「...」）；agent 侧消费惯例即只认
        // request_type=="history"（loop.rs 两处），其余按用户消息处理。
        let is_history_request =
            msg.metadata.get("request_type").map(String::as_str) == Some("history");
        // （改进项三期 2026-11-02） 写入侧幂等键——(session_key,
        // client_msg_id) 命中去重索引 = 不重复入环、不二次触发 agent（短路
        // bus 转发），回声帧带**原 seq + deduped:true**。幂等窗口有界
        // （chat_dedup LRU cap，超窗重复 = 正常重复处理，文档口径）。
        // history_request 恒不参与（查询面无幂等语义）；不带 id = 零变化。
        let client_msg_id = if is_history_request {
            None
        } else {
            msg.metadata
                .get("client_msg_id")
                .map(String::as_str)
                .filter(|s| !s.is_empty())
        };
        if let Some(cmid) = client_msg_id
            && let Some(orig_seq) = crate::chat_dedup::lookup(&session_key, cmid)
        {
            tracing::info!(
                session_key = %session_key,
                client_msg_id = %cmid,
                orig_seq = orig_seq,
                "[Web] chat.send deduped (client_msg_id hit; agent not re-triggered)"
            );
            // 环行回声（seq>0）带 deduped 旗重发（游标推进语义与首投一致）；
            // 纯图消息（seq=0 无环行）沿用 P8 不回声语义，只短路转发。
            if orig_seq > 0
                && let Some(ref sm) = session_manager
            {
                let mut echo = serde_json::json!({
                    "role": "user",
                    "content": msg.content,
                    "seq": orig_seq,
                    "deduped": true,
                });
                if let Some(sid) = session_key.strip_prefix(WEB_SESSION_KEY_PREFIX) {
                    echo["session_id"] = serde_json::Value::String(sid.to_string());
                }
                let frame =
                    crate::protocol::ProtocolMessage::new("message", "chat", "receive", Some(echo));
                if let Ok(bytes) = frame.to_json() {
                    let _ = sm.broadcast_droppable(&msg.session_id, &bytes);
                }
            }
            continue;
        }
        if !msg.content.is_empty() && !is_history_request {
            // user 行占行号锚（旧规则）→ occupies=None 不写帧键。
            let seq = crate::chat_event_log::record(
                &session_key,
                "user",
                &msg.content,
                None,
                None,
                None,
                None,
            );
            // 首投登记幂等键（seq = 本次环行原 seq）。
            if let Some(cmid) = client_msg_id {
                crate::chat_dedup::insert(&session_key, cmid, seq);
            }
            if let Some(ref sm) = session_manager {
                let mut echo = serde_json::json!({
                    "role": "user",
                    "content": msg.content,
                    "seq": seq,
                });
                if let Some(sid) = session_key.strip_prefix(WEB_SESSION_KEY_PREFIX) {
                    echo["session_id"] = serde_json::Value::String(sid.to_string());
                }
                let frame =
                    crate::protocol::ProtocolMessage::new("message", "chat", "receive", Some(echo));
                if let Ok(bytes) = frame.to_json() {
                    // 失败 soft：发起连接已断（切页/关闭）——行已入环，重连
                    // 后 sync 补拉自愈。可丢通道（BUG 2026-09-22）：帧带
                    // seq，慢客户端满队列时丢它可被 sync 补回，不应阻塞
                    // 入站咽喉点。
                    let _ = sm.broadcast_droppable(&msg.session_id, &bytes);
                }
            }
        } else if let Some(cmid) = client_msg_id {
            // 纯图消息（content 空带 media）——不入环不回声（P8 语义
            // 不变），幂等键照常登记（seq=0 标记「无环行」；重复提交仍被
            // 上方 lookup 短路，回声臂 seq>0 闸自动跳过）。
            crate::chat_dedup::insert(&session_key, cmid, 0);
        }

        let inbound = InboundMessage::user_ingress(
            "web".to_string(),
            msg.sender_id.clone(),
            msg.chat_id.clone(),
            msg.content,
        )
        .with_media(msg.media)
        .with_session_key(session_key)
        // 纵深防御（msg_class 单轨 §10-6）：语义伪造键剥离——chat.send 的
        // metadata 是构造式白名单（客户端无透传字段），本闸兜住未来透传
        // 面回归；request_type=history 是服务端自写键不在清单（§10-6）。
        .with_metadata_map(nemesis_types::channel::strip_forge_keys(msg.metadata))
        .with_voice_playback(msg.voice_playback);

        // 入站过滤链（BUG 2026-09-23 项目会话历史修复）：在 bus 扇出之前
        // 过链——`Intercepted` = 过滤器已就地应答（如 history 只读查询经
        // bus.publish_outbound 回帧），消息不再进入扇出，与任何 agent loop
        // 的存亡/忙闲解耦；`Rejected` = 策略拒绝，回执拒绝原因后丢弃；
        // `Pass` = 直通。链为 None（legacy 调用方/未装配）时语义不变。
        if let Some(ref chain) = inbound_filters {
            match chain.run(&inbound).await {
                nemesis_bus::FilterDecision::Intercepted => {
                    // 拦截方负责应答（可观测性契约：FilterChain::run 已记 info）。
                    continue;
                }
                nemesis_bus::FilterDecision::Rejected(reason) => {
                    tracing::warn!(
                        session_id = %msg.session_id,
                        chat_id = %inbound.chat_id,
                        reason = %reason,
                        "[WebServer] Inbound message rejected by filter chain"
                    );
                    bus.publish_outbound(nemesis_types::channel::OutboundMessage::new(
                        "web",
                        &inbound.chat_id,
                        &reason,
                    ));
                    continue;
                }
                nemesis_bus::FilterDecision::Pass => {}
            }
        }

        // BUG-20261230-018（016 同族横扫收尾）：接受度消费——总线拒绝
        // （零入站订阅者）不得谎报「published」；语义见 publish_ingress_inbound。
        publish_ingress_inbound(&bus, inbound, &msg.session_id, &msg.sender_id, &msg.chat_id);
    }
    tracing::debug!("[WebServer] Message processor stopped");
}

/// 入站发布接受度消费（BUG-20261230-018，016 同族横扫收尾）：主聊天入站
/// 泵的 publish 不得语句位 fire-and-forget——总线拒绝（零入站订阅者，
/// agent loop 重启/停机窗口）时用户行已入环并回声（客户端以为已发出），
/// 无条件成功日志谎报投递（「发了怎么没人回」排障被指向假线索）。
/// false 落 warn 注记「入环未处理」，true 维持 debug 现状；返回 bool
/// 供回归锁断言。投递失败的补处理面（重试/告知用户）是设计决策，
/// 不在本修复（见 BUG_FIX 已知边界）。
fn publish_ingress_inbound(
    bus: &nemesis_bus::MessageBus,
    inbound: nemesis_types::channel::InboundMessage,
    session_id: &str,
    sender_id: &str,
    chat_id: &str,
) -> bool {
    let delivered = bus.publish_inbound(inbound);
    if delivered {
        tracing::debug!(
            session_id = %session_id,
            sender_id = %sender_id,
            chat_id = %chat_id,
            "[WebServer] Message published to bus"
        );
    } else {
        tracing::warn!(
            session_id = %session_id,
            sender_id = %sender_id,
            chat_id = %chat_id,
            "[WebServer] Message NOT delivered to bus (no inbound receivers — agent loop restart/shutdown window); user row persisted in chat history but will not be processed"
        );
    }
    delivered
}

// ---------------------------------------------------------------------------
// Send to session helpers
// ---------------------------------------------------------------------------

/// BUG-20261113-139：单帧广播超时（慢/死客户端隔离墙）。
///
/// `SessionManager::broadcast` 的 `queue.send().await` 在 hi 通道满时
/// **可等待任意久**（挂起客户端：TCP 半开、移动端后台——dashboard 30s
/// 心跳的 pong 恒走 hi，约 32 分钟填满 64 槽，此后只进不出）。此等待
/// 的宿主经 `WebServerOpsAdapter`（block_in_place‖block_on）回溯到
/// **manager 出站泵**（dispatch_outbound 单任务串行派发全部通道）——
/// 泵被卡死 = 全部通道全部会话的出站投递停摆。BUG-20261025-84 只修了
/// 守卫跨 await 的锁面（不卡同分片写与 GC），「可等待任意久」的等待
/// 本体保留至今。
///
/// 超时放弃是安全的：chat 行帧已入环（`record` 先于 `broadcast` 的
/// 不变量），`chat.sync` 补拉自愈；超时沿既有失败路径接管——
/// `chat_dirty` hint 全房间扇出 + adapter 层 `mark_undelivered_reply`
/// 未读标记。历史响应不入环，但可由前端重拉。3s 与 `send_sync_mirror`
/// 超时惯例对齐；正常客户端毫秒级入队，永不触及。
pub const WS_BROADCAST_TIMEOUT: Duration = Duration::from_secs(3);

/// Send a chat message to a specific session using the broadcast protocol.
///
/// `model` (optional, `provider/name`) is forwarded into the `receive` frame
/// so the Dashboard can render a per-message "供应商·模型名" badge; `None`
/// omits it (non-assistant / badge-less deliveries).
///
/// `session_key`（optional）是 agent 会话键——chat_event_log 环形缓冲的
/// 记录键。缺省回退到 `session_id`（连接级 id；旧路径/无元数据帧仍可补拉，
/// 只是跨连接补拉要靠会话键才寻址得到）。
///
/// `note_kind`（2026-11-09 压缩提示徽标化，optional）是压缩过程系统注记
/// 标记——帧携带 `note_kind` 键，前端渲染成与工具调用同族的折叠小徽标
/// （实时与历史重载同形态）；`None` 不写帧键，与历史行为逐字节一致。
///
/// `occupies`（2026-11-11 行号锚漂移根修，optional）是帧占行真相——前端
/// 行号锚（rewind/regenerate 的 message_index）按它计数：`Some(true)` 落盘
/// 占锚、`Some(false)` 瞬态回执不占锚、`None` 旧规则（user/assistant 占行）。
/// `None` 不写帧键，与历史行为逐字节一致。
pub async fn send_to_session(
    session_manager: &SessionManager,
    session_id: &str,
    role: &str,
    content: &str,
    model: Option<&str>,
    session_key: Option<&str>,
    source_node: Option<&str>,
    note_kind: Option<&str>,
    occupies: Option<bool>,
) -> Result<(), String> {
    tracing::debug!(
        session_id = %session_id,
        role = %role,
        content_len = content.len(),
        "[WebServer] send_to_session called"
    );

    let mut data = serde_json::json!({
        "role": role,
        "content": content,
    });
    if let Some(m) = model {
        data["model"] = serde_json::Value::String(m.to_string());
    }
    // L6++：帧带 agent 会话 id（session_key=`agent:main:session:{sid}` 前缀
    // 还原）——前端按当前会话过滤 receive 帧：异会话晚到的回复不进当前视图
    // （后端已持久化，切到该会话时从磁盘加载），否则跨组切换时会串台。
    // 无 session_key 的旧路径帧不带该字段，前端保持接受（legacy 兼容）。
    if let Some(sid) = session_key.and_then(|s| s.strip_prefix(WEB_SESSION_KEY_PREFIX)) {
        data["session_id"] = serde_json::Value::String(sid.to_string());
    }
    // 集群续行归属（2026-09-23）：干活的是远端 worker 节点，前端据此渲染
    // 「节点 X」徽章（与模型徽章并列）。缺省不写键——旧前端零感知。
    if let Some(node) = source_node {
        data["source_node"] = serde_json::Value::String(node.to_string());
    }
    // 压缩过程注记（2026-11-09）：帧带 note_kind——前端渲染折叠小徽标，
    // 与历史重载（jsonl note_kind 键）同一渲染分支。
    if let Some(kind) = note_kind {
        data["note_kind"] = serde_json::Value::String(kind.to_string());
    }
    // 帧占行真相（2026-11-11）：前端行号锚三态计数——瞬态回执不占锚、
    // 落盘注记占锚；None 不写键（旧规则 user/assistant 占行）。
    if let Some(o) = occupies {
        data["occupies"] = serde_json::Value::Bool(o);
    }
    // 语音 relay（realtime P1 G3）：语音对话进行中且热态开时，assistant 回复
    // 由后端接力 TTS。帧标 voice_relayed=true 让发起端跳过自身 tts_playback
    // （防双播）；广播成功后清洗入队播放。热态关/未注册 = false = 零改动。
    let voice_relay = crate::voice_relay::relay_should_take_over(session_key, role, content);
    if voice_relay {
        data["voice_relayed"] = serde_json::Value::Bool(true);
    }
    // （devtool-upgrade 阶段 6） chat 帧盖会话内单调 seq 并进 per-session
    // 环形缓冲——`chat.sync {session_id, after_seq}` 断线补拉的数据源。
    // 记录键优先会话键（跨连接稳定），无元数据才退连接 id。
    let record_key = session_key.unwrap_or(session_id);
    let seq = crate::chat_event_log::record(
        record_key,
        role,
        content,
        model,
        source_node,
        note_kind,
        occupies,
    );
    data["seq"] = serde_json::json!(seq);
    let msg = crate::protocol::ProtocolMessage::new("message", "chat", "receive", Some(data));
    let data = msg
        .to_json()
        .map_err(|e| format!("failed to marshal message: {}", e))?;

    // BUG-20261113-139：超时放弃（WS_BROADCAST_TIMEOUT 注释论证）——
    // hi 满时旧实现在此无限期等待，卡死调用宿主（manager 出站泵）。
    let send_result = match tokio::time::timeout(
        WS_BROADCAST_TIMEOUT,
        session_manager.broadcast(session_id, &data),
    )
    .await
    {
        Ok(r) => r,
        Err(_elapsed) => Err(format!(
            "broadcast timed out after {WS_BROADCAST_TIMEOUT:?} (slow/dead client isolation; frame already in ring, chat.sync heals)"
        )),
    };
    send_result.map_err(|e| {
        // BUG②（2026-11-05）死房间 hint：目标房间（连接级 chat_id）已随
        // 页面刷新/断连消亡时（后台子代理续行回复的典型场景——spawn 时
        // 钉死的连接 id 在刷新后失效），帧投递失败但已进环形缓冲（record
        // 先于 broadcast 的不变量）。旧链路只有 WS 重连触发 chat.sync，
        // 活着的其他连接（同会话另一标签页/另一设备）永远看不到这条回复。
        // 向全部活房间扇出 chat_dirty push（只带会话定位 + 原因，不带
        // 内容），前端对当前会话节流触发 chat.sync 补拉。session_key
        // 缺席（无元数据旧帧）不扇出——没有稳定键，前端无法定位会话。
        if let Some(sk) = session_key {
            broadcast_chat_dirty_hint(session_manager, sk);
        }
        format!("failed to broadcast: {}", e)
    })?;

    // 接力入队放在广播成功后：帧先落 UI，TTS 随后出声（顺序可感知）。
    if voice_relay {
        crate::voice_relay::relay_dispatch(content).await;
    }

    tracing::info!(
        session_id = %session_id,
        role = %role,
        "[WebServer] send_to_session completed"
    );
    Ok(())
}

/// BUG②（2026-11-05）：chat_dirty hint 全房间扇出（死房间投递失败时的补拉
/// 信号）。载荷只带 session_id + reason，内容由前端 `chat.sync` 增量拉取
/// （环形缓冲是数据源，seq 游标去重）。低频（仅投递失败触发）、小载荷，
/// droppable 通道满员即丢不背压——hint 是尽力而为的加速器，缺席的最坏
/// 后果 = 前端等下一次 sync 时机（重连/切会话），不丢数据。
fn broadcast_chat_dirty_hint(session_manager: &SessionManager, session_key: &str) {
    let sid = session_key
        .strip_prefix(WEB_SESSION_KEY_PREFIX)
        .unwrap_or(session_key);
    let payload = serde_json::json!({
        "session_id": sid,
        "reason": "delivery_missed",
    });
    let msg = crate::protocol::ProtocolMessage::new("push", "chat", "chat_dirty", Some(payload));
    let Ok(bytes) = msg.to_json() else {
        return;
    };
    let mut rooms = 0usize;
    for s in session_manager.all_sessions() {
        if session_manager.broadcast_droppable(&s.id, &bytes).is_ok() {
            rooms += 1;
        }
    }
    tracing::debug!(
        session_key = %session_key,
        rooms,
        "[WebServer] chat_dirty hint fanned out (delivery missed on dead room)"
    );
}

/// Send a history response to a specific session.
pub async fn send_history_to_session(
    session_manager: &SessionManager,
    session_id: &str,
    json_content: &str,
) -> Result<(), String> {
    let data: serde_json::Value = serde_json::from_str(json_content)
        .map_err(|e| format!("failed to unmarshal history data: {}", e))?;

    let msg = crate::protocol::ProtocolMessage::new("message", "chat", "history", Some(data));
    let bytes = msg
        .to_json()
        .map_err(|e| format!("failed to create protocol message: {}", e))?;

    // BUG-20261113-139：同款慢客户端隔离（WS_BROADCAST_TIMEOUT 注释论证）
    // ——本函数同样经 adapter 桥被 manager 出站泵调用。历史响应不入环，
    // 超时丢弃由前端重拉兜底（本来就有「历史加载失败」重试语义）。
    match tokio::time::timeout(
        WS_BROADCAST_TIMEOUT,
        session_manager.broadcast(session_id, &bytes),
    )
    .await
    {
        Ok(r) => r,
        Err(_elapsed) => Err(format!(
            "broadcast timed out after {WS_BROADCAST_TIMEOUT:?} (slow/dead client isolation; client retries history)"
        )),
    }
    .map_err(|e| format!("failed to broadcast: {}", e))
}

// ---------------------------------------------------------------------------
// Agent tool-event pump (M1a)
// ---------------------------------------------------------------------------

/// Dashboard conversation id carried by an [`AgentEvent`] session_key, if any.
///
/// session_key 形态两族（BUG-20261117-073）：
/// - **dashboard 会话**：`agent:main:session:{sid}`——sid 经
///   `SessionStore::sanitize_session_id`（恒无冒号），末段即前端会话 id；
/// - **IM/集群通道键**：`telegram:{chat}` / matrix room_id（`!x:y:z`，含冒号）/
///   `cluster_rpc:{node}/{chat}` 等——没有 dashboard 会话身份，末段是通道
///   数据尾段（room_id 服务器名、node/chat 复合段等）。
///
/// 历史实现按 `rsplit(':').next()` 无差别取末段：对后者产出的尾段可与用户
/// 自选的 dashboard 会话 id 撞名（如 room `!x:y:org` ↔ 会话 id `org`），
/// canvas.open / deliverables / subagent_reply / tool_event 等帧据此把
/// IM 会话事件注进无关 dashboard 会话（跨会话事件串桶）。只有第一族注入。
fn dashboard_session_id(session_key: &str) -> Option<&str> {
    session_key
        .strip_prefix(WEB_SESSION_KEY_PREFIX)
        .filter(|sid| !sid.is_empty())
}

/// Pump agent tool-events to their consumers: every event is published to the
/// [`EventHub`] (SSE fallback / future subscribers), and events whose
/// `chat_id` maps to a live web session (`web:<session_id>`) are additionally
/// delivered to that session as a WS push frame
/// `{type:"push", cmd:"tool_event", data:{...}}`.
///
/// Runs until the broadcast channel closes (gateway shutdown drops the
/// sender). Lagged receivers skip and continue — events are best-effort
/// observability, never correctness.
pub async fn pump_agent_events(
    mut rx: tokio::sync::broadcast::Receiver<nemesis_types::agent::AgentEvent>,
    session_manager: Arc<SessionManager>,
    event_hub: Arc<EventHub>,
) {
    let shutdown_token = event_hub.shutdown_token();
    loop {
        if shutdown_token.is_cancelled() {
            tracing::debug!("[AgentEventPump] stopping on server shutdown");
            break;
        }
        let recv_res = tokio::select! {
            biased;
            _ = shutdown_token.cancelled() => {
                tracing::debug!("[AgentEventPump] stopping on server shutdown");
                break;
            }
            res = rx.recv() => res,
        };
        match recv_res {
            Ok(event) => {
                let mut data = match serde_json::to_value(&event) {
                    Ok(v) => v,
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            "[AgentEventPump] event serialization failed; dropped"
                        );
                        continue;
                    }
                };
                // （devtool-upgrade 阶段 5） 审批请求走独立 SSE 事件类型
                // `approval-requested` 全局广播（useSSE 白名单订阅）——审批不
                // 属于单一会话，不做 web: 定向 ws push；审批卡渲染在 App 级。
                // BUG-B（2026-09-20）：前端契约是 AgentEvent 的**内层 data**
                // （useApprovals.upsertFromPayload 直接读 request_id 等平铺
                // 字段），此处曾把 adjacently tagged 整体
                // `{"kind":..,"data":{..}}` 原样 publish——前端首行类型卫
                // 不命中静默 return，审批卡实时不弹（刷新后 seedPending 走
                // WSAPI 平铺 entry_json 才可见，即用户实测「不刷新看不到」）。
                // 与下方 session.created 分支的平铺先例对齐，取内层展平。
                if matches!(
                    event,
                    nemesis_types::agent::AgentEvent::ApprovalRequested { .. }
                ) {
                    event_hub.publish(
                        "approval-requested",
                        data.get("data").cloned().unwrap_or(data),
                    );
                    continue;
                }
                // （devtool-upgrade 阶段 5） 裁决结果同走全局广播——所有
                // 前端窗口据此摘除本地审批卡（竞速败方不再挂到倒计时结束）。
                if matches!(
                    event,
                    nemesis_types::agent::AgentEvent::ApprovalResolved { .. }
                ) {
                    // BUG-B（2026-09-20）：同 approval-requested，展平内层。
                    event_hub.publish(
                        "approval-resolved",
                        data.get("data").cloned().unwrap_or(data),
                    );
                    continue;
                }
                // （devtool-upgrade 阶段 5） 结构化提问同走全局广播——
                // question 工具阻塞等答，QuestionCard 渲染选项卡；了结事件
                // 让所有窗口摘卡（与 approval-resolved 同语义）。
                if matches!(
                    event,
                    nemesis_types::agent::AgentEvent::QuestionAsked { .. }
                ) {
                    // BUG-B（2026-09-20）：同 approval-requested，展平内层
                    // （useQuestions.upsertFromPayload 期望平铺 question_id 等）。
                    event_hub.publish("question-asked", data.get("data").cloned().unwrap_or(data));
                    continue;
                }
                if matches!(
                    event,
                    nemesis_types::agent::AgentEvent::QuestionResolved { .. }
                ) {
                    // BUG-B（2026-09-20）：同族展平（前端 removeLocal 读平铺
                    // question_id）。
                    event_hub.publish(
                        "question-resolved",
                        data.get("data").cloned().unwrap_or(data),
                    );
                    continue;
                }
                // （2026-10-18 凭据 vault §7） 凭据索要卡同走全局广播——
                // 全局卡（无会话字段），前端凭据卡渲染 key_name/reason +
                // 倒计时；凭据值绝不进事件载荷。展平内层同 BUG-B 族。
                if matches!(
                    event,
                    nemesis_types::agent::AgentEvent::CredentialRequested { .. }
                ) {
                    event_hub.publish(
                        "credential-requested",
                        data.get("data").cloned().unwrap_or(data),
                    );
                    continue;
                }
                if matches!(
                    event,
                    nemesis_types::agent::AgentEvent::CredentialResolved { .. }
                ) {
                    // 同族展平（前端 removeLocal 读平铺 request_id）。
                    event_hub.publish(
                        "credential-resolved",
                        data.get("data").cloned().unwrap_or(data),
                    );
                    continue;
                }
                // 专家无匹配自动降级（2026-11-13 专家总开关与降级）：SSE
                // `expert-degraded` 全局广播（approval 家族同款展平内层）——
                // 前端 toast「专家 X 不存在/停用，已降级为通用子代理」。
                if matches!(
                    event,
                    nemesis_types::agent::AgentEvent::ExpertDegraded { .. }
                ) {
                    event_hub.publish("expert-degraded", data.get("data").cloned().unwrap_or(data));
                    continue;
                }
                // 系统注入行实时推送（2026-11-19）：hook 提示词注入 / cron
                // tick / 后台唤醒的 user 行不走 WS chat.send 入站臂回声
                // （loop 内部队列回灌）——这里转 `chat.receive` 帧（role=
                // user + system_notice + cron_job_id + session_id，seq 入
                // chat_event_log 环）。入环 = 断线 chat.sync 重放同覆盖；
                // 广播走可丢通道同用户回声（环已记录，慢客户端 sync 补拉
                // 自愈）。前端按既有通知条分支渲染（历史行 system_notice
                // 同一标记，2026-11-16）。
                if let nemesis_types::agent::AgentEvent::SystemNotice {
                    session_key,
                    chat_id,
                    content,
                    kind,
                    cron_job_id,
                } = &event
                {
                    let mut payload = serde_json::json!({
                        "role": "user",
                        "content": content,
                        "system_notice": kind,
                    });
                    if let Some(cid) = cron_job_id {
                        payload["cron_job_id"] = serde_json::Value::String(cid.clone());
                    }
                    if let Some(sid) = dashboard_session_id(session_key) {
                        payload["session_id"] = serde_json::Value::String(sid.to_string());
                    }
                    let seq = crate::chat_event_log::record(
                        session_key,
                        "user",
                        content,
                        None,
                        None,
                        None,
                        None,
                    );
                    payload["seq"] = serde_json::json!(seq);
                    let frame = crate::protocol::ProtocolMessage::new(
                        "message",
                        "chat",
                        "receive",
                        Some(payload),
                    );
                    if let Ok(bytes) = frame.to_json()
                        && let Some(session_id) = chat_id.strip_prefix("web:")
                    {
                        let _ = session_manager.broadcast_droppable(session_id, &bytes);
                    }
                    continue;
                }
                // SB（2026-09-17）：会话物化 → SSE `session.created` 全局广播
                // ——前端会话列表 force 刷新（修「隐式会话不进侧栏」）。全局
                // 语义（侧栏是跨会话面），不做 web: 定向 push。
                if let nemesis_types::agent::AgentEvent::SessionCreated { session_id, .. } = &event
                {
                    event_hub.publish(
                        "session.created",
                        serde_json::json!({ "session_id": session_id }),
                    );
                    continue;
                }
                // （WS14） canvas 打开 → SSE `canvas.open`（内层 data 展平
                // + session_id 注入，approval/session.created 同款单发形态）。
                // 刻意不走默认 tool_event 路径：HTML 载荷大（整个 canvas 文档），
                // 不入 chat_event_log 环（重连/切页不重发——面板状态在前端本地
                // 单例，断线窗口内的 canvas 只能靠终答正文里的原代码块回看，
                // v1 诚实边界）；也不发 WS push（SSE 单通道即达）。
                if let nemesis_types::agent::AgentEvent::CanvasOpen {
                    session_key,
                    html,
                    index,
                    ..
                } = &event
                {
                    let mut payload = serde_json::json!({ "html": html, "index": index });
                    if let Some(sid) = dashboard_session_id(session_key) {
                        payload["session_id"] = serde_json::Value::String(sid.to_string());
                    }
                    event_hub.publish("canvas.open", payload);
                    continue;
                }
                // （2026-10-13） provider 流式输出 → SSE `provider_stream_
                // event`（**ephemeral**：publish_ephemeral 不盖章不入补拉环——
                // 流式增量是易逝观测，断线重放半截流无意义，且高频 delta 会
                // 冲刷 1000 帧环挤掉真正需要补拉的事件）+ WS push（**恒可丢**
                // broadcast_droppable：delta 洪泛源，事件泵绝不被慢客户端队列
                // 阻塞）。不入 chat_event_log 环（同 canvas 的前端本地态语义，
                // 断线窗口内的流只能靠终答回看）。载荷 = 内层 data 展平 +
                // session_id 注入（canvas 同款形态）。
                if let nemesis_types::agent::AgentEvent::ProviderStream {
                    session_key,
                    chat_id,
                    seq,
                    phase,
                    text,
                    model,
                    elapsed_ms,
                } = &event
                {
                    let mut payload = serde_json::json!({
                        "seq": seq,
                        "phase": phase,
                        "text": text,
                        "model": model,
                    });
                    if let Some(ms) = elapsed_ms {
                        payload["elapsed_ms"] = serde_json::Value::from(*ms);
                    }
                    if let Some(sid) = dashboard_session_id(session_key) {
                        payload["session_id"] = serde_json::Value::String(sid.to_string());
                    }
                    event_hub.publish_ephemeral("provider_stream_event", payload.clone());
                    if let Some(session_id) = chat_id.strip_prefix("web:") {
                        let frame = crate::protocol::ProtocolMessage::new(
                            "push",
                            "chat",
                            "provider_stream_event",
                            Some(payload),
                        );
                        if let Ok(bytes) = frame.to_json() {
                            let _ = session_manager.broadcast_droppable(session_id, &bytes);
                        }
                    }
                    continue;
                }
                // （2026-10-13 机会项） 交付物登记 → SSE `deliverables` +
                // WS push `deliverables`。不入 chat_event_log 环——交付物已
                // 随 assistant 行持久化在 chat_log（历史映射是权威恢复源，
                // 重连/重载走 loadHistory 即恢复），环内重放只会让前端重复
                // 挂卡；不落环 → 无 seq → 低频事件走必达通道（非洪泛源）。
                if let nemesis_types::agent::AgentEvent::DeliverablesRegistered {
                    session_key,
                    files,
                    ..
                } = &event
                {
                    let mut payload = serde_json::json!({ "files": files });
                    if let Some(sid) = dashboard_session_id(session_key) {
                        payload["session_id"] = serde_json::Value::String(sid.to_string());
                    }
                    event_hub.publish("deliverables", payload.clone());
                    let chat_id = event.chat_id().to_string();
                    if let Some(session_id) = chat_id.strip_prefix("web:") {
                        let frame = crate::protocol::ProtocolMessage::new(
                            "push",
                            "chat",
                            "deliverables",
                            Some(payload),
                        );
                        match frame.to_json() {
                            Ok(bytes) => {
                                // 必达帧带上限等待（BUG-20261120-022）：宿主是
                                // 全局 agent 事件泵单任务，无界等待会让单个慢
                                // 客户端连坐卡死全部会话的事件交付（139 要杀的
                                // 形态）；超时丢弃，带持久化的帧前端可自愈。
                                if let Err(e) = session_manager
                                    .broadcast_bounded(session_id, &bytes, WS_BROADCAST_TIMEOUT)
                                    .await
                                {
                                    tracing::debug!(
                                        session_id = %session_id,
                                        error = %e,
                                        "[AgentEventPump] session broadcast failed (session gone?)"
                                    );
                                }
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "[AgentEventPump] deliverables frame marshal failed; dropped");
                            }
                        }
                    }
                    continue;
                }
                // 委派回执落会话（2026-11-04 委派 UX）：WS push `subagent_reply`
                // 定向父会话房间（broadcast 必达——低频完成信号非洪泛源），
                // 前端 ChatPanel 据此 resyncFromLog 刷新落盘行。不走默认
                // tool_event 路径（语义不同）；不入 chat_event_log 环（回复
                // 正文已持久化在 chat_log——resync 全量重拉即恢复，断线窗口
                // 靠下一次任意 resync 兜底，重放只会让前端重复刷新）；不发
                // SSE（LogsView 不消费）。
                if let nemesis_types::agent::AgentEvent::SubagentReplyLanded {
                    session_key,
                    chat_id,
                    subagent_id,
                    status,
                    summary,
                    ..
                } = &event
                {
                    let mut payload = serde_json::json!({
                        "subagent_id": subagent_id,
                        "status": status,
                        "summary": summary,
                    });
                    if let Some(sid) = dashboard_session_id(session_key) {
                        payload["session_id"] = serde_json::Value::String(sid.to_string());
                    }
                    if let Some(session_id) = chat_id.strip_prefix("web:") {
                        let frame = crate::protocol::ProtocolMessage::new(
                            "push",
                            "chat",
                            "subagent_reply",
                            Some(payload),
                        );
                        match frame.to_json() {
                            Ok(bytes) => {
                                // 同 deliverables 臂：必达帧带上限等待（BUG-20261120-022），
                                // 事件泵单任务宿主不被慢客户端连坐。
                                if let Err(e) = session_manager
                                    .broadcast_bounded(session_id, &bytes, WS_BROADCAST_TIMEOUT)
                                    .await
                                {
                                    tracing::debug!(
                                        session_id = %session_id,
                                        error = %e,
                                        "[AgentEventPump] subagent_reply broadcast failed (session gone?)"
                                    );
                                }
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "[AgentEventPump] subagent_reply frame marshal failed; dropped");
                            }
                        }
                    }
                    continue;
                }
                // （2026-12-10 会话列表实时状态显示）会话忙/闲翻转 → SSE
                // `session_busy` 全局广播（多窗口天然一致）。不入
                // chat_event_log 环（瞬态态不入回放，防旧环帧重放漂过期
                // 状态——重连基线走 `sessions.status` 快照重播种）；不走
                // 默认 tool_event 路径；不发 WS push 定向房间——chat_id 在
                // 状态转移函数处恒空串（cron/IM/其他窗口入口无法定位发起
                // 连接），侧栏消费走 SSE 已覆盖多窗口一致性。
                if let nemesis_types::agent::AgentEvent::SessionBusyChanged {
                    session_key,
                    busy,
                    ..
                } = &event
                {
                    let mut payload = serde_json::json!({ "busy": *busy });
                    if let Some(sid) = dashboard_session_id(session_key) {
                        payload["session_id"] = serde_json::Value::String(sid.to_string());
                    }
                    event_hub.publish("session_busy", payload);
                    continue;
                }
                // （2026-12-04） LLM 请求发起元数据仅服务 WASM observer
                // 事件泵，不推前端 WS / SSE、不入 chat_event_log 环（防污染
                // 前端对话视图与补拉环）。
                if matches!(
                    event,
                    nemesis_types::agent::AgentEvent::LlmRequestStarted { .. }
                ) {
                    continue;
                }
                // BUG-A（2026-09-20）：帧内层注入 web 会话 id。chat_id 是
                // 连接级（`web:{连接id}`，session.rs create_session_with_method
                // 派生），与前端会话 id（sessionStore.currentId，create/list
                // 返回的会话 sid）不同域——前端按 `web:${currentId}` 过滤恒
                // 不等，工具卡/任务清单/模式徽标的实时帧全灭（2026-09-20 实
                // 测：服务端帧全数到达浏览器、UI 零反应）。dashboard 会话键
                // `agent:main:session:{sid}` 末段 = 发起会话 id
                // （handle_chat_send 把前端 session_id 放 metadata，loop 派生
                // session_key），注入后前端可精确过滤；其余形态键（IM/集群）
                // 无 dashboard 身份不注入（`dashboard_session_id`，防尾段撞
                // 名跨会话串桶 BUG-20261117-073）；无 session_key 的事件不
                // 注入（SSE 消费方按字段缺席忽略）。
                if let Some(sk) = event.session_key()
                    && let Some(sid) = dashboard_session_id(sk)
                    && let Some(inner) = data.get_mut("data")
                {
                    inner["session_id"] = serde_json::Value::String(sid.to_string());
                }
                // （2026-09-21） 工具事件入 chat_event_log（与 chat 行同
                // 键空间、同 seq 序列）——sync/replay 回放通道据此恢复工具卡
                // （切页/重连/重载后「中间流程」可见，此前工具事件只走本
                // WS 实时 push、无任何持久化）。键取 session_key，与
                // send_to_session 的 record 同域；无 session_key 的事件不落
                // （归属不到前端会话，回放无意义）。载荷存帧 data 原样
                // （含上方注入的 session_id）——回放端复用实时帧同款处理。
                // 精修：seq 注入实时帧（record_tool 返回值）——前端对
                // chat 行与 tool 条目统一推进补拉游标，chat.activity 信号
                // 的 seq ≤ 游标短路才能生效（否则本端每个工具事件都被误判
                // 「落后」触发无谓全量刷新）。存环条目不注入 seq（回放端
                // 用 ChatEvent.seq，实时帧多出的字段回放端不读）。
                if let Some(sk) = event.session_key() {
                    let tool_seq = crate::chat_event_log::record_tool(sk, data.clone());
                    data["seq"] = serde_json::Value::from(tool_seq);
                }
                // 子代理可见性（2026-11-03）：子代理事件的 chat_id =
                // 注册表 id（detached RequestContext 以 session_key 顶替，
                // `subagent:{uuid}` 形态），天然够不着下面的 `web:` 房间
                // 广播——查注册表取 parent_chat_id 作为投递房间；payload
                // 补 subagent_id（SSE 与 WS 帧同形，前端抽屉/页面按注册表
                // id 精确过滤，不必对 session_key 尾段做字符串手术）。
                // 注册表 miss（重启后失忆的历史事件 / 非子代理的非 web
                // 事件）= 诚实不投递，与 web: 缺席同语义。
                let chat_id = event.chat_id().to_string();
                let subagent_parent = if !chat_id.is_empty() && !chat_id.starts_with("web:") {
                    nemesis_agent::subagent_registry::global()
                        .get(&chat_id)
                        .map(|t| t.parent_chat_id)
                } else {
                    None
                };
                if subagent_parent.is_some() {
                    data["subagent_id"] = serde_json::Value::String(chat_id.clone());
                }
                event_hub.publish("tool_event", data.clone());

                let target_room = chat_id.strip_prefix("web:").or_else(|| {
                    subagent_parent
                        .as_deref()
                        .and_then(|p| p.strip_prefix("web:"))
                });
                if let Some(session_id) = target_room {
                    // BUG 2026-09-22 慢客户端洪泛：带 seq = 已落
                    // chat_event_log 环，丢帧可被前端 chat.sync 补拉自愈
                    // → 走可丢通道（满即丢，事件泵绝不被单个慢客户端的
                    // 满队列阻塞、连坐全部会话）；无 seq（未落环、不可
                    // 补拉）保留必达通道（低频，非洪泛源）。
                    let droppable = data.get("seq").is_some();
                    let frame = crate::protocol::ProtocolMessage::new(
                        "push",
                        "chat",
                        "tool_event",
                        Some(data),
                    );
                    match frame.to_json() {
                        Ok(bytes) => {
                            let result = if droppable {
                                session_manager.broadcast_droppable(session_id, &bytes)
                            } else {
                                // 非可丢臂带上限等待（BUG-20261120-022）：
                                // 事件泵单任务宿主不被慢客户端连坐卡死。
                                session_manager
                                    .broadcast_bounded(session_id, &bytes, WS_BROADCAST_TIMEOUT)
                                    .await
                            };
                            if let Err(e) = result {
                                tracing::debug!(
                                    session_id = %session_id,
                                    error = %e,
                                    "[AgentEventPump] session broadcast failed (session gone?)"
                                );
                            }
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "[AgentEventPump] frame encode failed");
                        }
                    }
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                tracing::warn!(skipped = n, "[AgentEventPump] lagged; events skipped");
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                tracing::info!("[AgentEventPump] channel closed; pump exiting");
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Publish status loop (periodic SSE status push)
// ---------------------------------------------------------------------------

/// RAII guard for background tasks spawned by `WebServer::start` /
/// `start_with_shutdown`. Guarantees `running` is cleared and both the status
/// publish loop (5s tokio timer) and agent event pump are aborted symmetrically
/// on normal shutdown, serve error, or external future abort/drop.
struct ServerBackgroundGuard {
    running: Arc<AtomicBool>,
    status_handle: tokio::task::JoinHandle<()>,
    pump_handle: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for ServerBackgroundGuard {
    fn drop(&mut self) {
        self.running
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.status_handle.abort();
        if let Some(handle) = self.pump_handle.take() {
            handle.abort();
        }
    }
}

/// Start a background task that periodically publishes status events via SSE.
///
/// The loop terminates immediately when `event_hub` receives a shutdown signal
/// or when the `running` flag is set to `false`.
pub fn start_publish_status_loop(
    event_hub: Arc<EventHub>,
    session_count: Arc<AtomicUsize>,
    version: String,
    start_time: Instant,
    running: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let shutdown_token = event_hub.shutdown_token();
        let mut interval = tokio::time::interval(Duration::from_secs(5));
        loop {
            if shutdown_token.is_cancelled() || !running.load(std::sync::atomic::Ordering::SeqCst) {
                tracing::debug!(
                    "[WebServer] Status publish loop stopping (server no longer running)"
                );
                break;
            }
            tokio::select! {
                biased;
                _ = shutdown_token.cancelled() => {
                    tracing::debug!(
                        "[WebServer] Status publish loop stopping on shutdown signal"
                    );
                    break;
                }
                _ = interval.tick() => {}
            }

            if shutdown_token.is_cancelled() || !running.load(std::sync::atomic::Ordering::SeqCst) {
                tracing::debug!(
                    "[WebServer] Status publish loop stopping (server no longer running)"
                );
                break;
            }

            let uptime = start_time.elapsed().as_secs();
            let sessions = session_count.load(std::sync::atomic::Ordering::SeqCst);
            let is_running = running.load(std::sync::atomic::Ordering::SeqCst);

            event_hub.publish(
                "status",
                serde_json::json!({
                    "version": version,
                    "uptime_seconds": uptime,
                    "ws_connected": is_running,
                    "session_count": sessions,
                }),
            );
        }
    })
}

// ---------------------------------------------------------------------------
// Dispatch outbound (subscribe to bus, route web channel messages to sessions)
// ---------------------------------------------------------------------------

/// Subscribe to outbound messages on the bus and dispatch web channel messages
/// to the appropriate sessions.
pub async fn dispatch_outbound(bus: Arc<MessageBus>, session_manager: Arc<SessionManager>) {
    let mut rx = bus.subscribe_outbound();
    loop {
        match rx.recv().await {
            Ok(msg) => {
                if msg.channel != "web" {
                    continue;
                }

                // Extract session ID from chat ID: "web:<session_id>"
                let session_id = if msg.chat_id.starts_with("web:") {
                    &msg.chat_id[4..]
                } else {
                    tracing::warn!(chat_id = %msg.chat_id, "[WebServer] Invalid chat ID format");
                    continue;
                };

                // Route by message type: history messages use a different
                // protocol command (`cmd: "history"`) so the JavaScript
                // client renders them in the history panel instead of as a
                // regular chat bubble.
                let result = if msg.message_type == "history" {
                    send_history_to_session(&session_manager, session_id, &msg.content).await
                } else {
                    // 压缩过程注记帧（2026-11-09）：note_kind 在场 →
                    // role="system"（不触发前端回合完成语义——压缩发生在
                    // 轮中）；None = 正常回复，role="assistant" 逐字节不变。
                    let role = if msg.meta.note_kind.is_some() {
                        "system"
                    } else {
                        "assistant"
                    };
                    send_to_session(
                        &session_manager,
                        session_id,
                        role,
                        &msg.content,
                        msg.meta.model.as_deref(),
                        msg.meta.session_key.as_deref(),
                        msg.meta.source_node.as_deref(),
                        msg.meta.note_kind.as_deref(),
                        msg.meta.occupies,
                    )
                    .await
                };

                if let Err(e) = result {
                    tracing::error!(
                        error = %e,
                        session_id = %session_id,
                        msg_type = %msg.message_type,
                        "[WebServer] Failed to send outbound message"
                    );
                }
            }
            Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                // P2-1：接收侧真实丢失计入 bus 指标。
                bus.record_outbound_lagged(n);
                tracing::warn!("[WebServer] Outbound dispatch lagged by {} messages", n);
                continue;
            }
            Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                tracing::info!("[WebServer] Outbound bus channel closed, stopping dispatch");
                break;
            }
        }
    }
}

// ---------------------------------------------------------------------------
// （2026-09-22 审计修复） REST 控制面统一鉴权
// ---------------------------------------------------------------------------

/// 统一鉴权豁免路径（[`auth_middleware`] 内短路）。
/// - `/health`、`/api/health`：探活——监控场景无凭据可达是健康检查语义的一部分；
/// - `/api/share/`：L4 会话分享——token 即凭据（`share.rs` 模块头注释）；
/// - `/api/board/asset/`：看板资产下载——asset_token 即凭据（`handlers/board_asset.rs` 模块头注释）；
/// - `/api/workflow/chat/`：独立 workflow-chat 页的公共元数据 + 密码校验
///   （`handlers/workflow.rs` 注册处注释自认 unauthenticated，凭据是 per-workflow 密码）；
/// - `/api/sdk/`：SDK 源码包/pip 包下载——公开静态产物（与 GitHub release 资产同性质，
///   外部消费者没有 dashboard token，token 闸 = 端点失效；2026-09-22 统一鉴权上线
///   时漏列，CI integration-test `ui/p2_sdk_http` 钉住的公开契约当场红）；
/// - `/api/events/webhook/`：事件源 webhook——token 即凭据（events.json webhook
///   规则 `watch.token` 精确匹配；2026-11-16 事件源扩展，`handlers/events_webhook.rs`
///   模块头注释；与 /api/workflow/webhook/ 同类外部回调语义）；
/// - `/api/plugins/{p}/ui/exchange` + `/plugins/{p}/ui/*`：插件 UI 服务面
///   （P0.6）——票据持有即兑换凭据（one-time + 60s TTL）；资源端点自带
///   闸（dashboard token 头或本插件作用域 cookie 精确匹配，`plugins_ui::
///   ui_resource_authorized`——统一中间件表达不了 per-plugin cookie）。
fn auth_exempt_path(path: &str) -> bool {
    path == "/health"
        || path == "/api/health"
        || path.starts_with("/api/share/")
        || path.starts_with("/api/board/asset/")
        || path.starts_with("/api/workflow/chat/")
        // 缺陷 11 修复（2026-09-23）：webhook 是给**外部服务**（GitHub/Slack
        // 等无法持有 dashboard token）裸调的回调端点，自有安全层 = 可选 HMAC
        // 签名（workflow 定义 secret）+ per-IP 限流（60/min）+ 审计日志。统一
        // 鉴权上线时漏列（与 /api/sdk/ 漏列同类事故），外部回调恒 401。
        || path.starts_with("/api/workflow/webhook/")
        || path.starts_with("/api/sdk/")
        // 事件源 webhook（2026-11-16 事件源扩展 P1）：token 即凭据的公开端点。
        || path.starts_with("/api/events/webhook/")
        // 服务透明度公开页（国标 6.2，2026-12-06）：**config 闸即凭据语义**
        // （`transparency.rs` 模块头注释）——部署方显式 enabled 才暴露，关闭/
        // 缺席恒 404 不暴露存在性；无 token 可读是「公众信息披露」语义的一
        // 部分（与 /api/share/ 同类）。统一鉴权豁免清单漏列会在 auth 中间件
        // 恒 401——公开契约失效（/api/sdk/ 漏列同类事故第四次，e2e 实捕）。
        // 路由本身 compliance 门控（feature 关 = 整体退出编译，永不匹配）。
        || path == "/api/transparency"
        // relay 自有信任边界（BUG-20261107-006，2026-11-07）：/bridge、/d/*、
        // /relay、/relay/login、/relay/login-nonce、/api/relay/status 六条路由
        // 面在 relay-only 与全量（dashboard hub）两种形态共用（build_router 里
        // set_relay 后统一注册），设备/管理侧凭据是 relay 自有的 hello token /
        // 设备访问令牌 cookie / admin cookie——dashboard token 对其无意义。统一
        // 鉴权上线时只对 relay-only 形态免挂中间件（见 build_router 注释），漏了
        // 全量形态的同名路由：auth_token 非空时设备桥入/隧道/状态页整体 401
        // （与 /api/sdk/、/api/workflow/webhook/ 漏列同类事故第三次）。
        // 各路由自有闸：/bridge=hello token（10s 内）、/d/*=设备 cookie
        // （__challenge 挑战发放端点无需 cookie——nonce 本身无特权）、
        // /relay+login+login-nonce+status=admin cookie（ws token 挑战-应答）。
        // 批次三 /api/relay/overview|enabled|client/reconnect **不豁免**——
        // dashboard 信任边界（与 /api/status 同语义，见 build_router 批次三注释）。
        || path == "/bridge"
        || path.starts_with("/d/")
        || path == "/relay"
        || path == "/relay/login"
        || path == "/relay/login-nonce"
        || path == "/api/relay/status"
        // 插件 UI 服务面（P0.6）：票据兑换（票据持有即凭据——票据经
        // Dashboard WS 会话 postMessage 抵达 iframe，能出示有效票据 =
        // shell 意志；one-time 销毁 + 60s TTL 防重放）+ 资源服务（端点
        // 自带闸 = dashboard token 头或本插件作用域 cookie 精确匹配，
        // 见 plugins_ui::ui_resource_authorized）。与 /api/share/ 同族
        // 「token 即凭据」形态；统一中间件无法表达 per-plugin cookie。
        || (path.starts_with("/api/plugins/") && path.ends_with("/ui/exchange"))
        || (path.starts_with("/plugins/") && path.contains("/ui/"))
}

/// 从请求提取 token：`X-Auth-Token` 头 → `Authorization: Bearer`。
/// S26：`?token=` 查询参数接受路径已整体移除（凭据不进 URL——代理/访问
/// 日志泄露面；缺凭据 loud 401，不留兼容期）。浏览器 EventSource 的
/// SSE 接入改走 fetch-based（自定义头），前端 `useSSE.ts` 已迁移。
fn extract_request_token(req: &axum::extract::Request) -> Option<String> {
    if let Some(v) = req
        .headers()
        .get("x-auth-token")
        .and_then(|v| v.to_str().ok())
    {
        return Some(v.to_string());
    }
    if let Some(v) = req
        .headers()
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        && let Some(t) = v.strip_prefix("Bearer ")
    {
        return Some(t.trim().to_string());
    }
    None
}

/// 统一 REST 鉴权中间件（`build_router` 里 `route_layer` 挂载，覆盖其上全部
/// 已注册路由）。空 expected token 恒放行（`verify_token` 文档化约定——默认
/// 部署与既有测试零影响）；非空 token 时 REST 与 `/ws` 信任边界一致（此前
/// token 只保护 `/ws`，`/api/config`、`/api/chat/stream` 等全部裸奔）。
/// S26 后三条 WS 升级面的凭据闸整体下沉到连接内首帧认证（见函数体注释）——
/// HTTP 层对升级路径放行、凭据不进 query（workflow-chat 凭据同样在 auth
/// 帧体，query 特判已退役）。
pub(crate) async fn auth_middleware(
    AxumState(state): AxumState<Arc<AppState>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
    ws_path: &str,
) -> axum::response::Response {
    // S26：三条 WS 升级面（主 `/ws`、`/ws/pty`、`/ws/vm-display`）的凭据闸
    // 已下沉到连接内首帧认证态机（`ws_auth::authenticate_socket`）——升级
    // 请求不再携带凭据（query token 接受路径整体移除），HTTP 层放行升级，
    // 未认证连接进不了业务会话（auth_err + 断开；原 401 语义等价迁移）。
    // drive-by 闸对升级请求由各升级 handler 自己跑（三处均在场）。
    // workflow-chat 凭据同样在 auth 帧体（`verify_first_frame_auth`），
    // query 特判退役。
    let is_ws_upgrade = req.uri().path() == ws_path
        || req.uri().path() == "/ws/pty"
        || req.uri().path() == "/ws/vm-display";
    if is_ws_upgrade || auth_exempt_path(req.uri().path()) {
        return next.run(req).await;
    }
    // BUG-20261130-094：HTTP 控制面 drive-by 闸（与 WS 三升级面 + websocket
    // 通道同源谓词 `bootstrap_driveby_allowed`，R3473 只闸了 WS 升级面）。
    // REST 面同样受「引导凭据 × 浏览器 drive-by」：CORS 预检放行依赖
    // config.cors.json（`allow_localhost` 缺省 true = 任意本机端口 origin
    // 可过预检）——引导态 token 是已知常量/空，预检闸虚设（S26 起 REST
    // 面也不收 `?token=`，凭据只走头，此面无旁路）。此处
    // 服务端同源校验不依赖浏览器 CORS 语义；正式凭据态闸关（token 即
    // 访问控制，反代/远程拓扑零影响）。
    if !nemesis_utils::ws_origin::bootstrap_driveby_allowed(
        &state.auth_token,
        req.headers()
            .get(axum::http::header::ORIGIN)
            .and_then(|v| v.to_str().ok()),
        req.headers()
            .get(axum::http::header::HOST)
            .and_then(|v| v.to_str().ok()),
    ) {
        tracing::warn!(
            path = %req.uri().path(),
            "[WebServer] drive-by request rejected: bootstrap credential + cross-origin origin header (remedy: set a real auth token)"
        );
        return (
            axum::http::StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "cross-origin request rejected (bootstrap credential)" })),
        )
            .into_response();
    }
    let token = extract_request_token(&req).unwrap_or_default();
    // LLM 代理调用方 key 回落臂（docs/REPORT/2026-11-03_LLM代理调用方key管理交付报告.md）：
    // 代理 key 匹配在主 token 校验**之前**——master token 为空 = allow-all 的
    // 文档化约定下，先查 key 才能保住代理调用方的身份归属。命中 = 白名单内
    // 代理 lane + enabled key + 恒时比对全过 → 注入 caller 身份放行（白名单
    // 外路径 match 恒 None，代理 key 打 Dashboard API 落回主 token 校验必 401）。
    // 不命中 = 零配置/老行为完全不变。
    if let Some(caller) = crate::proxy_keys::match_proxy_caller(&state, &token, req.uri().path()) {
        let mut req = req;
        req.extensions_mut().insert(caller);
        return next.run(req).await;
    }
    if crate::api_handlers::verify_token(&token, &state.auth_token) {
        next.run(req).await
    } else {
        // 插件 UI 作用域凭据特判臂（P0.6）：仅接受**绑定插件的 SSE 端点**
        // （fetch 自定义头携带——fetch-based SSE 可设头）。其余路径不提前
        // 放行：落 401（fail-closed 最小授权——scoped 凭据不是 dashboard
        // token，别想借道 REST 面）。
        if let Some(plugin) = crate::plugins_ui::credential_plugin(&token)
            && req.uri().path() == format!("/api/plugins/{plugin}/events/stream")
        {
            return next.run(req).await;
        }
        tracing::warn!(
            path = %req.uri().path(),
            "[WebServer] REST request rejected: missing or invalid auth token"
        );
        (
            axum::http::StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "unauthorized" })),
        )
            .into_response()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(all(test, feature = "workflow"))]
mod tests;

// M1a (2026-09-05): tool-event pump routing tests (no workflow dependency).
#[cfg(test)]
mod agent_event_pump_tests;

#[cfg(all(test, feature = "workflow"))]
mod extra_tests;

// （2026-09-22 审计修复） 统一鉴权中间件测试（无 workflow 依赖）。
#[cfg(test)]
mod auth_tests;

// BUG-20261130-094：HTTP 控制面 drive-by 闸回归（引导态 Origin 校验，
// 谓词与 WS 面/通道面同源；WebServerConfig 装配零 workflow 依赖）。
#[cfg(test)]
mod driveby_http_tests;

// R4 覆盖率（2026-08-27）：workflow/chat/ 路径前缀静态壳 + bind-failed 错误路径。
#[cfg(test)]
mod r4_tests;

// BUG-20261230-018（016 同族横扫收尾）：主聊天入站发布接受度消费。
#[cfg(test)]
mod ingress_delivery_tests;

// AGT 覆盖率批次（2026-09-24）：签名/LSP 槽位、resolve_static_dir 与
// DirectoryStaticFiles 越界、start() 成功路径、relay 路由外壳（/d 双变体 +
// overview/enabled）、SSE 断线补拉双形态、process_messages 过滤链三裁决、
// pump SessionCreated+Lagged、dispatch_outbound 路由矩阵。结构性豁免见
// agt_tests 文件头注。
#[cfg(test)]
mod agt_tests;

// BUG②（2026-11-05）死房间补拉 hint：扇出语义单测。
#[cfg(test)]
mod chat_dirty_tests;
