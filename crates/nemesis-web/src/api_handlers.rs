//! API route handlers for status, logs, scanner, config, models, and version endpoints.
//!
//! Mirrors the Go `module/web/api_handlers.go`:
//! - `handle_api_status` — system status with version, uptime, sessions, scanner, cluster
//! - `handle_api_logs` — historical log entries from JSONL log files
//! - `handle_api_scanner_status` — scanner engine status from config
//! - `handle_api_config` — sanitized configuration file
//! - `handle_api_version` — version and build info
//! - `handle_api_models` — list configured LLM models
//! - `handle_api_sessions` — active WebSocket session info
//! - `handle_api_events` — recent event hub events
//! - Log reading helpers: `resolve_log_file_path` (+ `_with_home` config-
//!   aware variant), `read_log_entries`, `sanitize_map`
//! - Utility helpers: `write_json_response`, `write_json_error`, `verify_token`

use crate::events::EventHub;
use crate::session::SessionManager;
use crate::websocket_handler::IncomingMessage;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;

use nemesis_agent::cc_hooks::WEB_SESSION_KEY_PREFIX;
use nemesis_services::bot_service::AgentLoopService;
use nemesis_types::utils;
use parking_lot::Mutex;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Instant;
use tokio::sync::mpsc;

// Shared application state

/// Application state shared with all handlers.
#[derive(Clone)]
pub struct AppState {
    pub auth_token: String,
    pub session_count: Arc<AtomicUsize>,
    /// Workspace path for config/log file access.
    pub workspace: Option<String>,
    /// Home directory (e.g. ~/.nemesisbot), where config.json resides.
    pub home: Option<String>,
    /// Application version.
    pub version: String,
    /// Server start time.
    pub start_time: Instant,
    /// Current LLM model name (wrapped in Arc<Mutex> for Clone).
    pub model_name: Arc<Mutex<String>>,
    /// Active model API base URL.
    pub model_base: Arc<Mutex<String>>,
    /// Whether the active model has an API key configured.
    pub model_has_key: Arc<AtomicBool>,
    /// SSE event hub.
    pub event_hub: Arc<EventHub>,
    /// Server running state.
    pub running: Arc<AtomicBool>,
    /// Session manager for WebSocket connections.
    pub session_manager: Arc<SessionManager>,
    /// Sender for forwarding incoming WebSocket messages to the bus bridge.
    pub inbound_tx: Option<mpsc::UnboundedSender<IncomingMessage>>,
    /// Streaming LLM provider for SSE chat endpoint + persona generation
    /// (optional — set via set_streaming_provider).
    ///
    /// 协议感知槽（B 根修）：此前类型钉死 Arc<HttpProvider>（只讲
    /// OpenAI wire），gateway 只能装配裸 HttpProvider——主模型切 anthropic
    /// 协议后 persona 生成与 /api/chat/stream 整条 lane 断粮。改 dyn
    /// LLMProvider 后 gateway 经 factory 装配（同一 resolution + protocol）。
    pub streaming_provider: Option<Arc<dyn nemesis_providers::router::LLMProvider>>,
    /// WS API Router for request/response dispatch (optional — set during server setup).
    pub ws_router: Option<Arc<crate::ws_router::WsRouter>>,
    /// Agent loop service for start/stop/status control.
    pub agent_service: Option<Arc<dyn AgentLoopService>>,
    /// Data store for usage statistics queries.
    pub data_store: Option<Arc<nemesis_data::DataStore>>,
    /// Memory manager for runtime vector store control.
    #[cfg(feature = "memory")]
    pub memory_manager: Option<Arc<nemesis_memory::manager::MemoryManager>>,
    #[cfg(not(feature = "memory"))]
    #[allow(dead_code)]
    pub memory_manager: Option<()>,
    /// Forge self-learning instance for runtime start/stop control.
    #[cfg(feature = "forge")]
    pub forge: Option<Arc<nemesis_forge::forge::Forge>>,
    #[cfg(not(feature = "forge"))]
    pub forge: Option<()>,
    /// Agent loop for runtime model/provider switching.
    /// Shared with AgentLoopServiceAdapter — updated on each start/stop.
    pub agent_loop: Arc<parking_lot::RwLock<Option<Arc<nemesis_agent::r#loop::AgentLoop>>>>,
    /// Cluster runtime instance for dashboard data queries.
    #[cfg(feature = "cluster")]
    pub cluster: Option<Arc<nemesis_cluster::cluster::Cluster>>,
    #[cfg(not(feature = "cluster"))]
    pub cluster: Option<()>,
    /// QUIC 中继运行面句柄（QUIC 插件化：运行面在 plugin_roaming C-ABI
    /// 插件——宿主 nemesisbot 装载后注入；fn 指针 Copy，直接持值不 Arc）。
    /// None = 插件未装载（诚实降级：启停/成员查询报 not loaded）。
    /// 恒编译（cluster-roaming feature 已删）。
    pub quic_relay: Option<nemesis_plugin::roaming::RoamingPluginHandle>,
    /// plugin_mail 运行面句柄（邮件基础设施：SMTP/POP3 服务端 + 客户端发信
    /// + 分库存储在插件内——宿主 nemesisbot 装载后注入，quic_relay 同款）。
    ///
    /// None = 插件未装载（诚实降级：mail.* 命令报「插件未装载」）。
    /// 恒编译（契约 crate 非 optional；`mail` feature 只门 handler 注册面）。
    /// **装配期槽**：gateway 启动时序内注入。运行期热写走 handlers::mail 的
    /// 进程级热槽（2026-11-20 热装载通路）——handler 读两槽合流（热槽优先）。
    pub mail_plugin: Option<nemesis_plugin::mail::MailPluginHandle>,
    /// Cluster lifecycle service for start/stop control.
    pub cluster_service: Option<Arc<dyn nemesis_services::bot_service::LifecycleService>>,
    /// Cluster log directory for JSONL log reader.
    pub cluster_log_dir: Option<String>,
    /// Workflow engine for /api/workflow/* endpoints (milestone 1a-/).
    #[cfg(feature = "workflow")]
    pub workflow_engine: Option<Arc<nemesis_workflow::engine::WorkflowEngine>>,
    #[cfg(not(feature = "workflow"))]
    #[allow(dead_code)]
    pub workflow_engine: Option<()>,
    /// Per-workflow chat password store for the standalone
    /// `/workflow/chat/<index>` page. Lets a workflow be shared with
    /// collaborators (URL + password) without exposing the dashboard token.
    #[cfg(feature = "workflow")]
    pub chat_secret_store: Arc<nemesis_workflow::chat_secrets::ChatSecretStore>,
    #[cfg(not(feature = "workflow"))]
    #[allow(dead_code)]
    pub chat_secret_store: Arc<()>,
    /// Per-IP rate limiter for webhook endpoints (1c-). Keyed by client
    /// IP; tracks request timestamps inside a sliding 1-minute window.
    #[cfg(feature = "workflow")]
    pub webhook_rate_limiter: Arc<crate::handlers::workflow::WebhookRateLimiter>,
    #[cfg(not(feature = "workflow"))]
    #[allow(dead_code)]
    pub webhook_rate_limiter: Arc<()>,
    /// Internal command sender (gateway → web handler bridge).
    pub internal_cmd_tx: Option<tokio::sync::mpsc::Sender<crate::internal::InternalCommand>>,
    /// 全局急停状态。/api/internal 的 estop_* 命令直接操作它（无需 mpsc 往返，
    /// status 能即时返回）。EstopState 是线程安全 Arc<AtomicBool+watch>。
    pub estop: Option<Arc<nemesis_agent::estop::EstopState>>,
    /// 急停触发/释放的审计钩子（BUG-20261118-096）：gateway 注入闭包
    /// （持 SecurityPlugin 真身走 append_direct_audit_event 落 Merkle 审计
    /// 链）。None = 未注入（headless/测试装配）→ 诚实降级，tracing 兜底。
    pub estop_audit: Option<crate::handlers::estop::EstopAuditHook>,
    /// Gateway 级后台进程注册表（background.* WSAPI 投影面；gateway 注入。
    /// None = 未注入（headless/relay/测试装配）→ handler 诚实报错）。
    pub background_registry: Option<Arc<nemesis_agent::BackgroundProcessRegistry>>,
    /// Runtime cron service. Lets `tasks.cron.*` handlers call the live
    /// scheduler (add/list/update/delete/toggle/run) instead of raw file I/O.
    /// nemesis-cron is an unconditional dependency, so no cfg gate.
    pub cron: Option<Arc<std::sync::Mutex<nemesis_cron::CronService>>>,
    /// Managed-agent board service. `board` feature 门控（nemesis-board
    /// 是本 crate 的 optional 依赖）；gateway 注入 `Some` only when the
    /// `board` feature is enabled and the store opened successfully. Carries
    /// the node role (goal 硬约束①：复用 NodeRole) — worker 节点 board 只读。
    /// `Option<>` 占位形态让 `board: None` 初始化器在关态照常编译。
    #[cfg(feature = "board")]
    pub board: Option<nemesis_board::BoardService>,
    #[cfg(not(feature = "board"))]
    #[allow(dead_code)]
    pub board: Option<()>,
    /// 签名验证启动自验状态（接入计划）。gateway 启动时从
    /// verify_policy 快照映射注入；None = 未注入（`--relay` 纯中继 / 测试
    /// 装配），`security.signature_verify_status` 回 `injected: false`。
    pub signature_verify: Option<Arc<crate::handlers::signature_status::SignatureVerifyStatus>>,
    /// 技能装前审批门。gateway 注入 WebApprovalManager 适配器
    /// （复用 dashboard 审批卡基建）；None = 无审批面（`skills.install` 按
    /// AlwaysAllow 语义直装——headless/测试装配），`install_approval` 的
    /// 消费点在 gateway 注入侧。
    pub skills_install_gate: Option<nemesis_skills::install_gate::SharedInstallGate>,
    /// 会话执行统计读侧（flush 未落盘增量 + 读持久层
    /// 总数）。gateway 注入 nemesisbot 聚合器；None = 未装配（`sessions.stats`
    /// 诚实返回 unavailable）。
    pub session_stats: Option<Arc<dyn nemesis_agent::SessionStatsReader>>,
    /// CORS 管理器句柄（cors.* WSAPI 真实现；gateway 启动装配注入）。
    /// None = 未注入（headless/relay/测试装配）→ handler 诚实报错。
    pub cors_manager: Option<Arc<crate::cors::CORSManager>>,
    /// 事件唤醒泵观测快照句柄（events.* WSAPI 读面；`events` feature 门控，
    /// gateway post_agent 注入 `Some`——泵任务每周期覆写，handler 读）。
    /// None = 泵未装配（feature 关 / headless / 测试装配）→ 诚实报错。
    #[cfg(feature = "events")]
    pub events_snapshot: Option<Arc<parking_lot::RwLock<nemesis_events::EventSnapshot>>>,
    #[cfg(not(feature = "events"))]
    #[allow(dead_code)]
    pub events_snapshot: Option<()>,
}

impl AppState {
    /// Get a reference to the session manager.
    pub fn session_manager_ref(&self) -> &SessionManager {
        &self.session_manager
    }
}

// Handler: API status

/// `GET /api/status` — returns system status as JSON.
///
/// Returns version, uptime, session count, scanner status, cluster status, model name.
pub async fn handle_api_status(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let uptime = state.start_time.elapsed().as_secs();
    let session_count = state
        .session_count
        .load(std::sync::atomic::Ordering::SeqCst);
    let running = state.running.load(std::sync::atomic::Ordering::SeqCst);
    let model_name = state.model_name.lock().clone();

    let mut response = serde_json::json!({
        "version": state.version,
        "uptime_seconds": uptime,
        "ws_connected": running,
        "session_count": session_count,
    });

    if let Some(ref workspace) = state.workspace {
        response
            .as_object_mut()
            .unwrap()
            .insert("scanner_status".to_string(), load_scanner_status(workspace));
        response.as_object_mut().unwrap().insert(
            "cluster_status".to_string(),
            serde_json::json!({
                "enabled": false,
                "node_count": 0,
            }),
        );
        response
            .as_object_mut()
            .unwrap()
            .insert("model".to_string(), serde_json::Value::String(model_name));
        response.as_object_mut().unwrap().insert(
            "model_base".to_string(),
            serde_json::Value::String(state.model_base.lock().clone()),
        );
        response.as_object_mut().unwrap().insert(
            "model_has_key".to_string(),
            serde_json::Value::Bool(
                state
                    .model_has_key
                    .load(std::sync::atomic::Ordering::SeqCst),
            ),
        );
    }

    Json(response)
}

// Handler: API logs

/// Query parameters for the logs API.
#[derive(Debug, Deserialize)]
pub struct LogsQuery {
    /// Log source: "general" (default), "llm", "security", "cluster".
    pub source: Option<String>,
    /// Number of entries to return (default 200, max 1000).
    pub n: Option<usize>,
}

/// `GET /api/logs?source=general&n=200` — returns historical log entries.
pub async fn handle_api_logs(
    State(state): State<Arc<AppState>>,
    Query(query): Query<LogsQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let workspace = match &state.workspace {
        Some(ws) => ws.clone(),
        None => {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": "workspace not configured"})),
            ));
        }
    };

    let source = query.source.unwrap_or_else(|| "general".to_string());
    let mut n = query.n.unwrap_or(200);
    if n > 1000 {
        n = 1000;
    }
    if n == 0 {
        n = 200;
    }

    let log_file_path = resolve_log_file_path_with_home(state.home.as_deref(), &workspace, &source);
    let entries = match log_file_path {
        Some(path) => read_log_entries(&path, n),
        None => vec![],
    };

    Ok(Json(serde_json::json!({
        "entries": entries,
    })))
}

// Handler: API scanner status

/// `GET /api/scanner/status` — returns scanner engine status.
pub async fn handle_api_scanner_status(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let workspace = match &state.workspace {
        Some(ws) => ws.clone(),
        None => {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": "workspace not configured"})),
            ));
        }
    };

    Ok(Json(load_scanner_status(&workspace)))
}

// Handler: API config

/// `GET /api/config` — returns sanitized configuration.
pub async fn handle_api_config(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let home = match &state.home {
        Some(h) => h.clone(),
        None => {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": "home not configured"})),
            ));
        }
    };

    let config_path = PathBuf::from(&home).join("config.json");
    let data = match nemesis_utils::fsutil::read_config_string(&config_path) {
        Ok(d) => d,
        Err(_) => {
            tracing::debug!(path = %config_path.display(), "[WebServer] Config file not found");
            return Err((
                StatusCode::NOT_FOUND,
                Json(serde_json::json!({"error": "configuration not found"})),
            ));
        }
    };

    let mut raw: serde_json::Value = match serde_json::from_str(&data) {
        Ok(v) => v,
        Err(_) => {
            return Err((
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "invalid configuration format"})),
            ));
        }
    };

    // Sanitize sensitive values
    if let Some(obj) = raw.as_object_mut() {
        sanitize_map(obj);
    }

    Ok(Json(raw))
}

// Handler: API version

/// `GET /api/version` — returns version and build information.
pub async fn handle_api_version(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let uptime = state.start_time.elapsed().as_secs();
    Json(serde_json::json!({
        "version": state.version,
        "uptime_seconds": uptime,
        "model": *state.model_name.lock(),
    }))
}

// Handler: API models

/// `GET /api/models` — returns the list of configured LLM models from config.
pub async fn handle_api_models(
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let home = match &state.home {
        Some(h) => h.clone(),
        None => {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": "home not configured"})),
            ));
        }
    };

    let config_path = PathBuf::from(&home).join("config.json");
    let data = match nemesis_utils::fsutil::read_config_string(&config_path) {
        Ok(d) => d,
        Err(_) => {
            return Ok(Json(serde_json::json!({
                "models": [],
                "default": *state.model_name.lock(),
            })));
        }
    };

    let config: serde_json::Value = match serde_json::from_str(&data) {
        Ok(v) => v,
        Err(_) => {
            return Ok(Json(serde_json::json!({
                "models": [],
                "default": *state.model_name.lock(),
            })));
        }
    };

    let models = config
        .get("model_list")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    // Sanitize API keys in model entries
    let sanitized_models: Vec<serde_json::Value> = models
        .into_iter()
        .map(|mut m| {
            if let Some(obj) = m.as_object_mut()
                && let Some(key) = obj.get_mut("api_key")
                && let Some(s) = key.as_str()
                && !s.is_empty()
            {
                *key = if s.len() <= 4 {
                    serde_json::Value::String("****".to_string())
                } else {
                    let end = utils::floor_char_boundary(s, 4);
                    serde_json::Value::String(format!("{}****", &s[..end]))
                };
            }
            m
        })
        .collect();

    // BUG-20261206-085：默认引用经 resolver 取生效值（env 钉住 > 文件键）。
    let default_llm = nemesis_config::resolve_default_llm_ref(Some(&config));

    let current_model = state.model_name.lock().clone();

    Ok(Json(serde_json::json!({
        "models": sanitized_models,
        "default": default_llm,
        "current": current_model,
    })))
}

// Handler: API sessions

/// `GET /api/sessions` — returns information about active WebSocket sessions.
pub async fn handle_api_sessions(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let session_count = state
        .session_count
        .load(std::sync::atomic::Ordering::SeqCst);
    let active_count = state.session_manager.active_count();

    Json(serde_json::json!({
        "total_connections": session_count,
        "active_sessions": active_count,
    }))
}

// Handler: API events (recent event hub events)

/// `GET /api/events` — returns recent events from the event hub (snapshot).
pub async fn handle_api_events(State(state): State<Arc<AppState>>) -> Json<serde_json::Value> {
    let subscriber_count = state.event_hub.subscriber_count();
    Json(serde_json::json!({
        "stream_url": "/api/events/stream",
        "subscriber_count": subscriber_count,
    }))
}

// Handler: API readme

/// Embedded README.md content.
static EMBEDDED_README: &str = include_str!("../../../README.md");

/// `GET /api/system/readme` — returns the embedded README.md content.
pub async fn handle_api_readme() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "content": EMBEDDED_README,
    }))
}

// Handler: API license

/// Embedded LICENSE content.
static EMBEDDED_LICENSE: &str = include_str!("../../../LICENSE");

/// `GET /api/system/license` — returns the embedded LICENSE content.
pub async fn handle_api_license() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "content": EMBEDDED_LICENSE,
    }))
}

// Handler: SDK downloads (, UI entry gap)

/// Serve an embedded SDK zip artifact with download headers. Same open-GET
/// policy as /api/system/readme|license (static public artifacts, no
/// secrets); auth for state-changing ops stays on the WS layer.
fn sdk_zip_response(bytes: &'static [u8], filename: String) -> axum::response::Response {
    (
        StatusCode::OK,
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/zip".to_string(),
            ),
            (
                axum::http::header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{filename}\""),
            ),
            (axum::http::header::CACHE_CONTROL, "no-store".to_string()),
        ],
        bytes.to_vec(),
    )
        .into_response()
}

/// `GET /api/sdk/export` — SDK source tree zip (files at zip root), for
/// browsing/extending the SDK locally.
pub async fn handle_sdk_export() -> axum::response::Response {
    sdk_zip_response(
        crate::sdk_embed::SDK_EXPORT_ZIP,
        format!("nemesisbot-sdk-{}.zip", crate::sdk_embed::SDK_VERSION),
    )
}

/// `GET /api/sdk/pip` — sdist-layout zip (single `nemesisbot-<version>/`
/// top-level dir) installable via `pip install./<file>.zip`.
pub async fn handle_sdk_pip() -> axum::response::Response {
    sdk_zip_response(
        crate::sdk_embed::SDK_SDIST_ZIP,
        format!("nemesisbot-sdk-pip-{}.zip", crate::sdk_embed::SDK_VERSION),
    )
}

// Internal helpers

/// Load scanner status from the workspace config directory.
/// pub(crate)：security.overview（第⑦层总览聚合）复用同一解析——
/// 单一真相源，scanner 层状态投影不再各写一份。
pub(crate) fn load_scanner_status(workspace: &str) -> serde_json::Value {
    // 委托 nemesis-path 唯一拼接点。
    let scanner_config_path =
        nemesis_path::resolve_scanner_config_path_in_workspace(std::path::Path::new(workspace));

    let data = match nemesis_utils::fsutil::read_config_string(&scanner_config_path) {
        Ok(d) => d,
        Err(_) => {
            return serde_json::json!({
                "enabled": false,
                "engines": [],
            });
        }
    };

    #[derive(serde::Deserialize)]
    struct ScannerConfig {
        #[serde(default)]
        enabled: Vec<String>,
        #[serde(default)]
        engines: HashMap<String, serde_json::Value>,
    }

    let cfg: ScannerConfig = match serde_json::from_str(&data) {
        Ok(c) => c,
        Err(_) => {
            return serde_json::json!({
                "enabled": false,
                "engines": [],
            });
        }
    };

    let mut engines: Vec<serde_json::Value> = cfg
        .engines
        .iter()
        .map(|(name, config)| {
            let is_enabled = cfg.enabled.iter().any(|e| e.eq_ignore_ascii_case(name));
            // Read actual state from config instead of inferring
            let install_status = config
                .get("state")
                .and_then(|s| s.get("install_status"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let db_status = config
                .get("state")
                .and_then(|s| s.get("db_status"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let state = if !is_enabled {
                "disabled"
            } else if install_status == "installed" && db_status == "ready" {
                "ready"
            } else if install_status == "failed" {
                "failed"
            } else if install_status == "pending" || install_status.is_empty() {
                "pending"
            } else {
                "installed"
            };
            let mut engine_json = serde_json::json!({
                "name": name,
                "state": state,
                "enabled": is_enabled,
            });
            // Merge all config fields
            if let Some(obj) = config.as_object() {
                let map = engine_json.as_object_mut().unwrap();
                for (k, v) in obj {
                    map.entry(k.clone()).or_insert(v.clone());
                }
            }
            engine_json
        })
        .collect();

    // Sort engines by name for deterministic output
    engines.sort_by(|a, b| {
        let a_name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let b_name = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
        a_name.cmp(b_name)
    });

    serde_json::json!({
        "enabled": !cfg.enabled.is_empty(),
        "engines": engines,
    })
}

/// Resolve the log file path for a given source type (legacy entry: no home
/// context → hardcoded default dir/prefix for the "general" arm).
/// Production goes through [`resolve_log_file_path_with_home`]; this form is
/// the no-home-context entry kept for the pre-existing default-shape tests.
#[cfg_attr(not(test), allow(dead_code))]
fn resolve_log_file_path(workspace: &str, source: &str) -> Option<String> {
    resolve_log_file_path_with_home(None, workspace, source)
}

/// `resolve_log_file_path` with home context (BUG-20261129-038): the
/// "general" arm derives both the directory and the filename prefix from
/// `config.json` (`/logging/general/file`), mirroring the writer side
/// (nemesisbot/src/common.rs `parse_general_logging` + `init_logger_from_config`:
/// relative paths anchor at `{home}/workspace/`, files land as
/// `{stem}.{YYYY-MM-DD}` — common.rs documents the dashboard contract as
/// `^{stem}\.\d{4}-\d{2}-\d{2}$`). When home is None, config is
/// missing/corrupt, or the key is absent/empty, falls back to the hardcoded
/// legacy defaults (`{workspace}/logs/gateway/` + `nemesisbot` prefix) —
/// the same shape the default config (`logs/gateway/nemesisbot.log`) yields.
fn resolve_log_file_path_with_home(
    home: Option<&str>,
    workspace: &str,
    source: &str,
) -> Option<String> {
    match source {
        "general" => {
            // New JSONL daily rotation: files are `{prefix}.{YYYY-MM-DD}` (no
            // `.log` extension because tracing-appender 0.2 doesn't support
            // suffixes). Match strictly by date pattern to avoid hitting any
            // legacy unrotated `{prefix}.log`.
            // 统一收编：滚动日志移入 logs/gateway/ 子目录（默认形态）；
            // logs 根的旧文件为历史归档，不再被本 glob 匹配。
            let (logs_dir, prefix) = general_log_dir_prefix(home, workspace);
            let mut matches: Vec<String> = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&logs_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if is_daily_log_with_prefix(&name, &prefix) {
                        matches.push(entry.path().to_string_lossy().to_string());
                    }
                }
            }
            if !matches.is_empty() {
                // Lexicographic sort == chronological sort for YYYY-MM-DD.
                matches.sort();
                matches.reverse();
                Some(matches[0].clone())
            } else {
                None
            }
        }
        "llm" => {
            // Phase: 将来由 nemesis-providers 写 logs/llm/ 流式摘要（避免污染 request_logs 的 Markdown 目录）。
            // 在那之前 fallback 到 request_logs 最新目录，返回其 00.request.md（首条 user 消息）。
            let dir = nemesis_path::resolve_request_logs_dir_in_workspace(std::path::Path::new(
                workspace,
            ));
            find_latest_request_summary(&dir)
        }
        "security" => {
            // Phase: audit.jsonl 是固定文件名（不是 glob），路径在 logs/security_logs/
            let audit_file =
                nemesis_path::resolve_audit_log_dir_in_workspace(std::path::Path::new(workspace))
                    .join("audit.jsonl");
            if audit_file.exists() {
                Some(audit_file.to_string_lossy().to_string())
            } else {
                None
            }
        }
        "cluster" => {
            // Phase: cluster_logs/ 下既有平面 cluster_YYYY-MM-DD.log（流式事件），
            // 也有 {device}/{ts}_{task}/ 子目录（LLM 详情）。这里只取平面日志文件。
            let cluster_dir = nemesis_path::resolve_cluster_logs_dir_in_workspace(
                std::path::Path::new(workspace),
            );
            let mut matches: Vec<String> = Vec::new();
            if let Ok(entries) = std::fs::read_dir(&cluster_dir) {
                for entry in entries.flatten() {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.starts_with("cluster_") && name.ends_with(".log") {
                        matches.push(entry.path().to_string_lossy().to_string());
                    }
                }
            }
            if !matches.is_empty() {
                matches.sort();
                matches.reverse();
                Some(matches[0].clone())
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Derive (dir, prefix) for the general JSONL log — the reader-side mirror of
/// the writer (`parse_general_logging` + `init_logger_from_config`, one
/// naming contract both sides must honor): config `/logging/general/file` →
/// dir = resolved path's parent, prefix = file stem. Fallback (home None /
/// config missing or corrupt / key absent or empty) = the hardcoded legacy
/// defaults. Read via the same BOM-tolerant helper the writer uses.
fn general_log_dir_prefix(home: Option<&str>, workspace: &str) -> (PathBuf, String) {
    let legacy_dir =
        nemesis_path::logs_dir_in_workspace(std::path::Path::new(workspace)).join("gateway");
    let legacy = (legacy_dir, "nemesisbot".to_string());
    let Some(home) = home else {
        return legacy;
    };
    let parsed =
        nemesis_utils::fsutil::read_config_string(std::path::Path::new(home).join("config.json"))
            .ok()
            .and_then(|data| serde_json::from_str::<serde_json::Value>(&data).ok())
            .and_then(|cfg| {
                cfg.get("logging")?
                    .get("general")?
                    .get("file")?
                    .as_str()
                    .map(str::to_string)
            })
            .filter(|fp| !fp.is_empty());
    let Some(fp) = parsed else {
        return legacy;
    };
    // Mirror parse_general_logging: absolute as-is, relative anchored at
    // {home}/workspace/.
    let p = std::path::Path::new(&fp);
    let resolved = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::path::Path::new(home).join("workspace").join(p)
    };
    let dir = resolved
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf();
    let prefix = resolved
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("nemesisbot")
        .to_string();
    (dir, prefix)
}

/// Find the most recently modified `.md` file inside the latest `request_logs` subdirectory.
///
/// Each LLM call is stored as `{ts}_{NNN}/` containing multiple Markdown files
/// (00.request.md, 01.AI.Request.md, 02.AI.Response.md, NN.Local.md,...).
/// Here we pick the latest subdir by mtime, then the latest `.md` inside it.
fn find_latest_request_summary(dir: &std::path::Path) -> Option<String> {
    let entries = std::fs::read_dir(dir).ok()?;

    let mut latest_dir: Option<PathBuf> = None;
    let mut latest_dir_time = std::time::UNIX_EPOCH;
    for entry in entries.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        if let Ok(meta) = entry.metadata()
            && let Ok(mtime) = meta.modified()
            && mtime > latest_dir_time
        {
            latest_dir_time = mtime;
            latest_dir = Some(entry.path());
        }
    }

    let target_dir = latest_dir?;

    let mut latest_file: Option<String> = None;
    let mut latest_file_time = std::time::UNIX_EPOCH;
    if let Ok(entries) = std::fs::read_dir(&target_dir) {
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(true) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.ends_with(".md") {
                continue;
            }
            if let Ok(meta) = entry.metadata()
                && let Ok(mtime) = meta.modified()
                && mtime > latest_file_time
            {
                latest_file_time = mtime;
                latest_file = Some(entry.path().to_string_lossy().to_string());
            }
        }
    }

    latest_file
}

/// Match `{prefix}.YYYY-MM-DD` exactly — the JSONL daily-rotation file naming
/// for the (config-derived or default) prefix. The strict date check excludes
/// legacy unrotated `{prefix}.log` files from the dashboard.
fn is_daily_log_with_prefix(name: &str, prefix: &str) -> bool {
    let Some(date) = name
        .strip_prefix(prefix)
        .and_then(|rest| rest.strip_prefix('.'))
    else {
        return false;
    };
    // Strict YYYY-MM-DD (10 chars, dashes at positions 4 and 7, digits elsewhere).
    if date.len() != 10 {
        return false;
    }
    let b = date.as_bytes();
    b[0..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
}

/// Match `nemesisbot.YYYY-MM-DD` exactly (the default general-log prefix).
/// Used to exclude legacy unrotated `nemesisbot.log` files from the dashboard.
/// Production matches via [`is_daily_log_with_prefix`]; this pinned-default
/// form is kept for the matcher contract tests.
#[cfg_attr(not(test), allow(dead_code))]
fn is_daily_nemesisbot_log(name: &str) -> bool {
    is_daily_log_with_prefix(name, "nemesisbot")
}

/// Read the last `n` JSONL entries from a file efficiently.
///
/// Seeks to (file_size - 64KB), reads to end, splits on newlines, drops the first
/// partial line, parses each remaining line as JSON. Files smaller than 64KB are
/// read in full. Bytes are decoded lossily (BUG-20261205-016): the resilient
/// writer's half-line repair leaves a torn multi-byte UTF-8 sequence followed by
/// `\n` and more valid lines, and `read_to_string` would fail wholesale — blanking
/// the entire window (including pipeline-recovery marker lines). With lossy
/// decoding the damaged line fails JSON parse and is dropped like any other
/// corrupt line; valid lines before and after it load normally.
fn read_log_entries(file_path: &str, n: usize) -> Vec<serde_json::Value> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = match std::fs::File::open(file_path) {
        Ok(f) => f,
        Err(_) => return vec![],
    };

    let file_size = file.metadata().map(|m| m.len()).unwrap_or(0);
    if file_size == 0 {
        return vec![];
    }

    let seek_back = std::cmp::min(file_size, 64 * 1024);
    if file.seek(SeekFrom::End(-(seek_back as i64))).is_err() {
        return vec![];
    }

    // BUG-20261205-016：read_to_string 对无效 UTF-8 全量失败 = 整窗历史静默
    // 变空；lossy 解码让坏行落进既有逐行 JSON 容错、好行照常回收。
    let mut raw = Vec::new();
    if file.read_to_end(&mut raw).is_err() {
        return vec![];
    }
    let buf = String::from_utf8_lossy(&raw);

    let lines: Vec<&str> = buf.lines().filter(|l| !l.trim().is_empty()).collect();

    // If we seeked into the middle of the file, the first line is likely a truncated
    // JSON object — drop it. (When seek_back == file_size we read from the start and
    // don't need to drop.)
    let lines = if seek_back < file_size && lines.len() > 1 {
        &lines[1..]
    } else {
        &lines[..]
    };

    let start = if lines.len() > n { lines.len() - n } else { 0 };
    lines[start..]
        .iter()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .map(|mut entry| {
            // BUG-20261129-039: log-event seq = boot_ms<<20 ≈ 1.9e18 超出
            // JS Number.MAX_SAFE_INTEGER（2^53）——数字形态经浏览器 JSON.parse
            // 时相邻 seq 碰撞（该量级 double ulp=256），前端 seq 去重会把
            // ~255/256 的 live 事件当「重复」静默丢弃。seq 以精确十进制
            // 字符串过线。serde 写出的行恒为整数形态（as_u64 覆盖真实
            // 生产者）；异形非整数 seq 值保留原形态（诚实透传不改写）。
            if let Some(seq) = entry.get("seq").and_then(|s| s.as_u64()) {
                entry["seq"] = serde_json::Value::String(seq.to_string());
            }
            entry
        })
        .collect()
}

/// Recursively masks sensitive values in a JSON object map.
///
/// Sensitive keys contain: key, token, secret, password, auth, credential.
/// Values are replaced with the first 4 chars + "****", or "****" if too short.
/// 掩码单个秘密值：前 4 字符 + "****"（≤4 字符全掩）。
fn mask_secret(s: &str) -> String {
    if s.len() <= 4 {
        "****".to_string()
    } else {
        let end = utils::floor_char_boundary(s, 4);
        format!("{}****", &s[..end])
    }
}

fn sanitize_map(map: &mut serde_json::Map<String, serde_json::Value>) {
    let sensitive_keys = ["key", "token", "secret", "password", "auth", "credential"];

    let keys_to_sanitize: Vec<String> = map
        .keys()
        .filter(|k| {
            let lower = k.to_lowercase();
            sensitive_keys.iter().any(|sk| lower.contains(sk))
        })
        .cloned()
        .collect();

    for key in keys_to_sanitize {
        if let Some(value) = map.get_mut(&key) {
            match value {
                serde_json::Value::String(s) if !s.is_empty() => {
                    *value = serde_json::Value::String(mask_secret(s));
                }
                // （审计修复）：敏感键下的对象**和数组**都要递归
                // config 的 `model_list[]` 每项带 `api_key`，此前数组落
                // `_ => {}` 从未被访问，明文原样返回。
                // 复核补严（同日）：数组里的**字符串元素**直接掩码（如
                // `api_keys: ["sk-…"]`），对象/数组元素继续按键递归。
                serde_json::Value::Array(arr) => {
                    for item in arr.iter_mut() {
                        match item {
                            serde_json::Value::String(s) if !s.is_empty() => {
                                *item = serde_json::Value::String(mask_secret(s));
                            }
                            other => sanitize_value(other),
                        }
                    }
                }
                value => sanitize_value(value),
            }
        }
    }

    // Also recurse into any remaining object/array values
    for value in map.values_mut() {
        sanitize_value(value);
    }
}

/// （审计修复）：递归脱敏任意 JSON 值——对象进 `sanitize_map`，
/// 数组逐元素下钻。此前只下钻 `Value::Object`，数组内的对象（如
/// `model_list[]` 条目的 `api_key`）永远不可达，明文泄露。
fn sanitize_value(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Object(inner_map) => sanitize_map(inner_map),
        serde_json::Value::Array(arr) => {
            for item in arr.iter_mut() {
                sanitize_value(item);
            }
        }
        _ => {}
    }
}

// Utility: verify auth token

/// Verify auth token from query or header.
///
/// 实现已下沉 nemesis-utils 单一真相源（nemesis-channels
/// websocket 升级闸需跨 crate 消费同一恒时比较； XOR 折叠形态不变）。
/// 此处 re-export 保持 `crate::api_handlers::verify_token` 路径兼容。
pub use nemesis_utils::verify::verify_token;

/// Write a JSON response body from a serializable value.
/// Returns the serialized JSON bytes suitable for HTTP response bodies.
pub fn write_json_response<T: serde::Serialize>(value: &T) -> Vec<u8> {
    serde_json::to_vec(value).unwrap_or_default()
}

// Handler: /api/internal (undocumented control endpoint)

/// VM 同步内连（`vm` feature 开 = 转发 vm bridge；feature 关 = 诚实
/// 报错不假装成功）。与 handler 的 cfg 闸解耦——调用臂无 cfg、feature 差
/// 异收拢在这一个函数里。
#[allow(unused_variables)]
async fn vm_sync_internal(cmd: &str, project: &str) -> Result<serde_json::Value, String> {
    #[cfg(feature = "vm")]
    {
        let Some(bridge) = crate::handlers::vm::vm_bridge() else {
            return Err(
                "VM 管理未装配（vm bridge 未接线，网关需为装配 gateway 模式且 vm feature 开）"
                    .to_string(),
            );
        };
        match cmd {
            "vm_sync_status" => bridge.sync_status(project).await,
            "vm_sync_commit" => bridge.sync_commit(project).await,
            _ => bridge.sync_resync(project).await,
        }
    }
    #[cfg(not(feature = "vm"))]
    {
        Err("vm feature 未编译：VM 工作副本同步不可用".to_string())
    }
}

/// `POST /api/internal` — internal control endpoint for CLI commands.
///
/// Requires `X-Auth-Token` header matching `web.auth_token`.
/// Body: `{ "cmd": "open_dashboard" }` or `{ "cmd": "shutdown" }`
/// (, quality-hardening goal 冲刺: `shutdown` = graceful-stop
/// request from the CLI; open_dashboard's InternalCommand path is shared).
pub async fn handle_api_internal(
    headers: axum::http::HeaderMap,
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let token = headers
        .get("X-Auth-Token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !verify_token(token, &state.auth_token) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        ));
    }

    let cmd = body.get("cmd").and_then(|v| v.as_str()).unwrap_or("");

    // E-stop commands operate directly on AppState.estop (no mpsc round-trip).
    // EstopState is a thread-safe Arc<AtomicBool + watch>, and `estop_status`
    // needs to return the live value — both reasons rule out the fire-and-forget
    // InternalCommand path used by `open_dashboard`.
    match cmd {
        "estop_engage" | "estop_release" | "estop_status" => {
            let estop = state.estop.as_ref().ok_or_else(|| {
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({"error": "e-stop not available"})),
                )
            })?;
            match cmd {
                "estop_engage" => {
                    estop.trigger();
                    if let Some(hook) = state.estop_audit.as_ref() {
                        hook("engage", "cli");
                    }
                    // 批 C ⑤：estop 强信号观测行（CLI 入口；学习侧旁路）。
                    // 复查 2026-11-25 收编 record_estop_signal 单点（原内联
                    // 重复 json 构造），home/workspace 由 append_signal 总闸
                    // 消费。
                    #[cfg(feature = "forge")]
                    crate::handlers::estop::record_estop_signal(
                        state.home.as_deref(),
                        state.workspace.as_deref(),
                        "engage",
                    );
                    tracing::info!("[Web] E-stop engaged via /api/internal");
                }
                "estop_release" => {
                    estop.release();
                    if let Some(hook) = state.estop_audit.as_ref() {
                        hook("release", "cli");
                    }
                    // 批 C ⑤：estop 强信号观测行（CLI 入口；学习侧旁路）。
                    // 复查 2026-11-25 收编 record_estop_signal 单点。
                    #[cfg(feature = "forge")]
                    crate::handlers::estop::record_estop_signal(
                        state.home.as_deref(),
                        state.workspace.as_deref(),
                        "release",
                    );
                    tracing::info!("[Web] E-stop released via /api/internal");
                }
                _ => {}
            }
            return Ok(Json(serde_json::json!({
                "status": "ok",
                "engaged": estop.is_engaged(),
            })));
        }
        // 项目工作副本同步（CLI `vm commit` / `vm resync` / `vm sync-status`
        // 转发面）：VM 实例常驻 gateway 进程，CLI 进程不持有 supervisor——
        // 与 estop 同款直连（不经 internal_cmd_tx 的 fire-and-forget——同步
        // 是请求-响应形态，结果必须带回）。恒 HTTP 200 `{status: ok|error,
        // ...}`：业务失败（项目不存在 / 非 VM 档 / 冲突清单）不是传输错误，
        // CLI 按体解析，不做状态码二值化。
        "vm_sync_status" | "vm_sync_commit" | "vm_sync_resync" => {
            // BUG-20261209-002：对齐 WSAPI handlers/vm.rs，急停生效中拒绝 commit/resync 写操作，放行只读 vm_sync_status。
            if matches!(cmd, "vm_sync_commit" | "vm_sync_resync")
                && state.estop.as_ref().is_some_and(|e| e.is_engaged())
            {
                return Ok(Json(serde_json::json!({
                    "status": "error",
                    "error": "⛔ 急停（E-STOP）生效中：VM 工作副本同步（commit/resync）已冻结（先释放急停）",
                })));
            }
            let project = body.get("project").and_then(|v| v.as_str()).unwrap_or("");
            if project.trim().is_empty() {
                return Ok(Json(serde_json::json!({
                    "status": "error",
                    "error": "缺少 project（项目 id 或名称）",
                })));
            }
            let r = vm_sync_internal(cmd, project).await;
            return Ok(Json(match r {
                Ok(result) => serde_json::json!({ "status": "ok", "result": result }),
                Err(error) => serde_json::json!({ "status": "error", "error": error }),
            }));
        }
        // Ziwei（紫微系统）：CLI `ziwei attach/detach/status/invoke`
        // 转发面——会话管理器常驻 gateway 进程（管道 server 生命周期与一次性
        // CLI 进程解耦），与 estop/vm_sync 同款直连（不经 fire-and-forget
        // attach 是请求-响应形态，注入+握手结果必须带回）。恒 HTTP 200
        // `{status: ok|error,...}`，业务失败不是传输错误。
        #[cfg(feature = "ziwei")]
        "ziwei_attach" | "ziwei_detach" | "ziwei_status" | "ziwei_invoke" | "ziwei_setup" => {
            // BUG-20261209-002：CLI /api/internal 转发面复用同一急停活性闸，在装配检查前优先拒绝活体操作，放行 detach/status/离线向导步。
            let is_active = matches!(cmd, "ziwei_attach" | "ziwei_invoke")
                || (cmd == "ziwei_setup"
                    && body
                        .get("step")
                        .and_then(|v| v.as_str())
                        .is_some_and(crate::handlers::ziwei::is_estop_blocked_setup_step));
            if is_active
                && let Err(error) =
                    crate::handlers::ziwei::refuse_active_if_estopped(state.estop.as_ref())
            {
                return Ok(Json(serde_json::json!({
                    "status": "error",
                    "error": error,
                })));
            }
            let Some(manager) = nemesis_ziwei::session::global() else {
                return Ok(Json(serde_json::json!({
                    "status": "error",
                    "error": nemesis_ziwei::session::SESSION_MANAGER_NOT_ASSEMBLED_MSG,
                })));
            };
            // 四命令都在此终结——直接 return 内层 match 的结果（外层 match
            // 其余臂以 return 收尾，臂值恒）。
            return match cmd {
                "ziwei_status" => Ok(Json(serde_json::json!({
                    "status": "ok",
                    "sessions": manager.list_sessions(),
                }))),
                "ziwei_detach" => {
                    let id = body
                        .get("profile_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if id.trim().is_empty() {
                        return Ok(Json(serde_json::json!({
                            "status": "error",
                            "error": "缺少 profile_id",
                        })));
                    }
                    Ok(Json(match manager.detach(id).await {
                        Ok(msg) => serde_json::json!({ "status": "ok", "message": msg }),
                        Err(msg) => serde_json::json!({ "status": "error", "error": msg }),
                    }))
                }
                // CLI invoke → 一次性 poll 快照（与 WSAPI ziwei.invoke /
                // agent 子工具同源语义）。
                "ziwei_invoke" => {
                    let id = body
                        .get("profile_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let tool_name = body.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                    if id.trim().is_empty() || tool_name.trim().is_empty() {
                        return Ok(Json(serde_json::json!({
                            "status": "error",
                            "error": "缺少 profile_id 或 tool",
                        })));
                    }
                    let workspace = state.workspace.clone().ok_or_else(|| {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({"error": "workspace not configured"})),
                        )
                    })?;
                    let store =
                        nemesis_ziwei::profile::ProfileStore::new(std::path::Path::new(&workspace));
                    let result =
                        crate::handlers::ziwei::invoke_poll_tool(&manager, &store, id, tool_name)
                            .await;
                    Ok(Json(match result {
                        Ok(v) => serde_json::json!({ "status": "ok", "result": v }),
                        Err(e) => serde_json::json!({ "status": "error", "error": e }),
                    }))
                }
                // CLI `ziwei setup <step>` 转发面（SetupManager 全局槽
                // 惰性自建；向导状态在常驻 gateway 进程里——CLI 进程一次性，
                // 状态必须放这里）。恒 `{status: ok|error, result|error}`。
                "ziwei_setup" => {
                    let workspace = state.workspace.clone().ok_or_else(|| {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({"error": "workspace not configured"})),
                        )
                    })?;
                    let ws = std::path::Path::new(&workspace);
                    let step = body.get("step").and_then(|v| v.as_str()).unwrap_or("");
                    let data = body.get("data").cloned().unwrap_or(serde_json::Value::Null);
                    let mgr = nemesis_ziwei::setup::global();
                    let r = match step {
                        "select_target" => {
                            // BUG-20261123-017：pid u64 域验域再 cast
                            // （nemesis_ziwei::pid 单一真相源）——裸 as u32
                            // 把 2^32+ 回绕成小值附着错进程；超域诚实报错
                            // （错误 JSON 形态与 manager 缺席守卫一致）。
                            let pid = match data
                                .get("pid")
                                .and_then(|v| v.as_u64())
                                .map(nemesis_ziwei::pid::parse)
                            {
                                Some(Ok(pid)) => Some(pid),
                                Some(Err(e)) => {
                                    return Ok(Json(
                                        serde_json::json!({ "status": "error", "error": e }),
                                    ));
                                }
                                None => None,
                            };
                            let exe = data.get("exe").and_then(|v| v.as_str());
                            mgr.select_target(ws, pid, exe).await
                        }
                        "snapshot" => mgr.snapshot(ws).await,
                        "analyze" => mgr.analyze(ws),
                        "diff_window" => {
                            mgr.diff_window(
                                ws,
                                data.get("wait_secs").and_then(|v| v.as_u64()),
                                data.get("hook").and_then(|v| v.as_bool()),
                            )
                            .await
                        }
                        "candidates" => mgr.candidates(ws),
                        "annotate" => mgr.annotate(ws, &data),
                        "define_struct" => mgr.define_struct(ws, &data),
                        "define_tool" => mgr.define_tool(ws, &data),
                        "commit" => mgr.commit(ws).map(|mut out| {
                            if let Some(n) = crate::handlers::ziwei::run_refresh_hook(ws)
                                && let Some(obj) = out.as_object_mut()
                            {
                                obj.insert("tools_registered".into(), serde_json::json!(n));
                            }
                            out
                        }),
                        "abort" => mgr.abort(ws).await,
                        "status" => match mgr.status(ws) {
                            Some(v) => Ok(v),
                            None => Ok(serde_json::json!({ "draft": null })),
                        },
                        other => Err(format!(
                            "未知 setup step {other:?}（select_target/snapshot/analyze/diff_window/candidates/annotate/define_struct/define_tool/commit/abort/status）"
                        )),
                    };
                    Ok(Json(match r {
                        Ok(v) => serde_json::json!({ "status": "ok", "result": v }),
                        Err(e) => serde_json::json!({ "status": "error", "error": e }),
                    }))
                }
                _ => {
                    let id = body
                        .get("profile_id")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let pid = body.get("pid").and_then(|v| v.as_u64());
                    if id.trim().is_empty() || pid.is_none() {
                        return Ok(Json(serde_json::json!({
                            "status": "error",
                            "error": "缺少 profile_id 或 pid",
                        })));
                    }
                    let workspace = state.workspace.clone().ok_or_else(|| {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            Json(serde_json::json!({"error": "workspace not configured"})),
                        )
                    })?;
                    let store =
                        nemesis_ziwei::profile::ProfileStore::new(std::path::Path::new(&workspace));
                    let profile = match store.load(id) {
                        Ok(p) => p,
                        Err(e) => {
                            return Ok(Json(
                                serde_json::json!({ "status": "error", "error": e.to_string() }),
                            ));
                        }
                    };
                    // attach + 按需 poll 调度一站式（结构地址显式注入面
                    // 留给 WSAPI/测试；CLI 附加面前不带地址 = poll 工具
                    // 诚实停用，读写面照常）。
                    let struct_addrs: std::collections::HashMap<String, u64> = body
                        .get("struct_addrs")
                        .and_then(|v| v.as_object())
                        .map(|m| {
                            m.iter()
                                .filter_map(|(k, v)| v.as_u64().map(|a| (k.clone(), a)))
                                .collect()
                        })
                        .unwrap_or_default();
                    // BUG-20261123-017：pid u64 域验域再 cast（nemesis_ziwei::pid
                    // 单一真相源）——超域诚实报错不回绕（错误 JSON 形态与
                    // 上方缺 pid 守卫一致）。
                    let pid = match nemesis_ziwei::pid::parse(pid.unwrap()) {
                        Ok(p) => p,
                        Err(e) => {
                            return Ok(Json(serde_json::json!({ "status": "error", "error": e })));
                        }
                    };
                    Ok(Json(
                        match nemesis_ziwei::scheduler::attach_and_schedule(
                            &manager,
                            &profile,
                            pid,
                            struct_addrs,
                        )
                        .await
                        {
                            Ok(session) => serde_json::json!({
                                "status": "ok",
                                "session": session.snapshot(),
                            }),
                            Err(e) => serde_json::json!({
                                "status": "error",
                                "error": e.to_string(),
                            }),
                        },
                    ))
                }
            };
        }
        _ => {}
    }

    let tx = match &state.internal_cmd_tx {
        Some(tx) => tx,
        None => {
            return Err((
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": "internal channel not available"})),
            ));
        }
    };

    match cmd {
        "open_dashboard" => {
            tx.send(crate::internal::InternalCommand::OpenDashboard)
                .await
                .map_err(|_| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({"error": "send failed"})),
                    )
                })?;
        }
        // (, quality-hardening goal 冲刺) `nemesisbot shutdown`
        // 的 HTTP 臂：此前打 `/api/shutdown`（从未注册，必 404 = 死臂）。
        // 现在落到既有 mpsc 通道 → gateway 接收环走 Ctrl+C 同源的优雅停机。
        "shutdown" => {
            tx.send(crate::internal::InternalCommand::Shutdown)
                .await
                .map_err(|_| {
                    (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(serde_json::json!({"error": "send failed"})),
                    )
                })?;
        }
        // selfupdate：CLI apply 触发（九步编排全在 gateway 侧；受理即回，
        // v4 验签是安全闸，执行进度经 selfupdate-progress SSE / tracing / 审计链可）。
        "selfupdate_apply" => {
            let allow_downgrade = body
                .get("allow_downgrade")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let force = body.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
            tx.send(crate::internal::InternalCommand::SelfUpdateApply {
                allow_downgrade,
                force,
            })
            .await
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "send failed"})),
                )
            })?;
        }
        _ => {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "unknown command"})),
            ));
        }
    }

    Ok(Json(serde_json::json!({"status": "ok"})))
}

/// Write a JSON error response body with the given message and HTTP status code.
/// Returns the serialized JSON error bytes.
pub fn write_json_error(message: &str, _code: u16) -> Vec<u8> {
    let body = serde_json::json!({"error": message});
    serde_json::to_vec(&body).unwrap_or_default()
}

// Handlers: /api/chat/sessions/{id}/turns + /fork
// (, UI entry gap — session fork dialog backing)

/// Map a dashboard session id to the store session key (same mapping as the
/// sessions WSAPI handler: `agent:main:session:{sanitized}`).
fn chat_session_key(sid: &str) -> String {
    format!(
        "{WEB_SESSION_KEY_PREFIX}{}",
        nemesis_agent::session::SessionStore::sanitize_session_id(sid)
    )
}

/// Reverse of [`chat_session_key`] — lets the frontend switch to the new
/// session after a fork (ids are what the session list WSAPI speaks).
fn chat_session_id(key: &str) -> String {
    key.strip_prefix(WEB_SESSION_KEY_PREFIX)
        .unwrap_or(key)
        .to_string()
}

/// Resolve the store the fork WRITE path materializes the new session into
/// (round 3: the turns endpoint reads jsonl directly and no longer needs a
/// store; only `POST.../fork` comes through here):
/// 1. the LIVE agent's store when the agent is running (authoritative — it
///    holds the in-memory map the running gateway appends to), else
/// 2. a fresh store over `<home>/workspace/sessions` (agent stopped).
///    `new_with_storage` loads existing session files at construction and
///    `get_or_create` falls back to disk on an in-memory miss, so fork
///    files created by other processes are visible — and a fork made against
///    this fallback store survives a running gateway that later re-reads the
///    same directory instead of overwriting it.
fn resolve_fork_store(
    state: &AppState,
) -> Result<Arc<nemesis_agent::session::SessionStore>, (StatusCode, Json<serde_json::Value>)> {
    if let Some(al) = state.agent_loop.read().as_ref()
        && let Some(store) = al.session_store()
    {
        return Ok(store.clone());
    }
    let home = state.home.as_deref().ok_or_else(|| {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({"error": "home not configured"})),
        )
    })?;
    // home 是 home 根：先转 workspace 再取 sessions 目录。
    let dir = nemesis_path::resolve_sessions_dir_in_workspace(&nemesis_path::workspace_dir(
        std::path::Path::new(home),
    ));
    Ok(Arc::new(
        nemesis_agent::session::SessionStore::new_with_storage(dir),
    ))
}

/// First non-empty line of a message, truncated for preview display.
/// char-based truncation (never splits a multi-byte character).
fn first_line_trunc(s: &str, max: usize) -> String {
    let first = s.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let mut out: String = first.chars().take(max).collect();
    if first.chars().count() > max {
        out.push('…');
    }
    out
}

/// `GET /api/chat/sessions/{id}/turns` — turn-boundary table for the fork
/// dialog. Same counting as the CLI `session show`: a turn is one complete
/// user→…→assistant exchange over the **chat_log rows** (round-3 fix,
/// jsonl is the single source of truth for turn semantics —
/// the Dashboard renders these rows and the fork cut lands on them; the
/// SessionStore copy is a lossy cache that compaction folds, tool
/// intermediates pollute and the 7-day TTL deletes, so it must never
/// define what "第 N 轮" means). `kept_messages` is the cumulative row
/// count a fork cut at that turn retains. `end_preview` is the first line
/// of the turn's last non-empty user/assistant row — what the forked
/// session will end on (the fork keeps turns COMPLETE, so the fork ends
/// on the assistant reply, while `preview` shows the user question that
/// starts the turn).
///
/// Requires `X-Auth-Token` matching `web.auth_token`.
pub async fn handle_api_chat_session_turns(
    headers: axum::http::HeaderMap,
    Path(session_id): Path<String>,
    State(state): State<Arc<AppState>>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let token = headers
        .get("X-Auth-Token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !verify_token(token, &state.auth_token) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        ));
    }

    // read the chat_log rows — the same source `fork_session`
    // cuts on and the Dashboard renders. Counting on any other store would
    // re-create the coordinate-mismatch bug this round fixed.
    let key = chat_session_key(&session_id);
    // 整会话全量读（usize::MAX）同步阻塞 IO 直跑 tokio
    // worker，spawn_blocking 移出（read_chat_log_async 同款纪律）。
    let (rows, total, _, _) = {
        let key = key.clone();
        tokio::task::spawn_blocking(move || {
            nemesis_agent::chat_log::read_chat_log(&key, usize::MAX, None)
        })
        .await
        .map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": "session turns task join failed"})),
            )
        })?
    };
    if rows.is_empty() {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": format!("会话 {session_id} 不存在或历史为空")
            })),
        ));
    }

    // Turn table: one row per complete user turn; rows before the first
    // user row lead into turn 1's cumulative count (normally none — jsonl
    // never records the system prompt).
    // `end_preview` = first line of the turn's LAST user/assistant row —
    // exactly what the forked session's Dashboard will display as its
    // final bubble, since the fork copies these same rows verbatim
    // (round-3 fix). The dialog shows both so "what I pick" and "where
    // the fork ends" are visible together.
    struct TurnRow {
        preview: String,
        end_preview: String,
        time: String,
        turn_messages: usize,
    }
    let mut turn_rows: Vec<TurnRow> = Vec::new();
    let mut leading = 0usize;
    for v in &rows {
        let role = v.get("role").and_then(|r| r.as_str()).unwrap_or("");
        let content = v.get("content").and_then(|c| c.as_str()).unwrap_or("");
        if role == "user" {
            turn_rows.push(TurnRow {
                preview: first_line_trunc(content, 60),
                end_preview: first_line_trunc(content, 60),
                time: v
                    .get("timestamp")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string(),
                turn_messages: 1,
            });
        } else if let Some(r) = turn_rows.last_mut() {
            r.turn_messages += 1;
            // Same row-selection predicate as the fork's store mapping
            // (single source of truth — see chat_log::is_projected_chat_row).
            if nemesis_agent::chat_log::is_projected_chat_row(role, content) {
                r.end_preview = first_line_trunc(content, 60);
            }
        } else {
            leading += 1;
        }
    }
    let total_turns = turn_rows.len();
    let mut kept = leading;
    let turns: Vec<serde_json::Value> = turn_rows
        .into_iter()
        .enumerate()
        .map(|(i, r)| {
            kept += r.turn_messages;
            serde_json::json!({
                "turn": i + 1,
                "preview": r.preview,
                "end_preview": r.end_preview,
                "time": r.time,
                "turn_messages": r.turn_messages,
                "kept_messages": kept,
            })
        })
        .collect();

    Ok(Json(serde_json::json!({
        "session_id": session_id,
        "session_key": key,
        "total_turns": total_turns,
        "total_messages": total,
        "turns": turns,
    })))
}

/// `POST /api/chat/sessions/{id}/fork` — fork at a turn boundary.
/// Body: `{ "at_turn": 2, "title": "新分支" }` (both optional; omitted
/// `at_turn` = fork at head / whole history). Delegates to the
/// `fork_session` (SessionStore + chat_log copy + boundary events) — the UI
/// must NOT reimplement the copy semantics.
///
/// BUG-2 修复（2026-11-23）行号直传形态：body 可选 `message_index`
/// （chat_log jsonl **绝对行号**，与 rewind 族同一坐标系；present 时**优先
/// 于** `at_turn`）+ 可选 `anchor_content`（B2 内容锚，漂移防护与 rewind
/// 对称）。present 时在下方 spawn_blocking 内先读全量行做锚定位 →
/// [`nemesis_agent::session_fork::message_index_to_turn`] 换算 → 走
/// `fork_session_opts` 现有 at_turn 路径不动。此前前端「从此分叉」自己
/// 在已加载窗口内数 user 轮传窗口相对值，后端按绝对轮号切——70 轮会话
/// 被切到第 6 轮的实录根因。
///
/// Requires `X-Auth-Token` matching `web.auth_token`.
pub async fn handle_api_chat_session_fork(
    headers: axum::http::HeaderMap,
    Path(session_id): Path<String>,
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<serde_json::Value>)> {
    let token = headers
        .get("X-Auth-Token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !verify_token(token, &state.auth_token) {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({"error": "unauthorized"})),
        ));
    }

    let at_turn = body
        .get("at_turn")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize);
    // BUG-2 修复（2026-11-23）：行号直传形态（优先于 at_turn）+ B2 内容锚。
    let message_index = body
        .get("message_index")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize);
    let anchor_content = body
        .get("anchor_content")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    let title = body
        .get("title")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    // /：分叉缘由（可选）——落新会话 sidecar meta 的 fork_reason。
    let reason = body
        .get("reason")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string());
    // 「完全独立会话」（可选，默认 false）：勾选后跳过血缘
    // 写入——parent/fork_reason/分支摘要都不落新会话 meta，生来无父分支
    // （UI 谱系视图视为平级独立会话）。boundary 审计事件照常（fork 内部）。
    let independent = body
        .get("independent")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let store = resolve_fork_store(&state)?;
    let key = chat_session_key(&session_id);
    // Pre-check so unknown sessions surface as 404 (fork_session's own
    // empty-check would otherwise collapse into a 500 below). Round 3:
    // existence = a non-empty chat_log jsonl (the fork's truth source);
    // the store json may legitimately be gone (7-day TTL) — that must NOT
    // make a live session unforkable.
    // read_chat_log 即使 limit=1 也要全文件逐行扫描才
    // 能报 total（单遍读完整个 jsonl），同步阻塞 IO 直跑 tokio worker，
    // spawn_blocking 移出。
    let (_, log_total, _, _) = {
        let key = key.clone();
        tokio::task::spawn_blocking(move || nemesis_agent::chat_log::read_chat_log(&key, 1, None))
            .await
            .map_err(|_| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({"error": "fork precheck task join failed"})),
                )
            })?
    };
    if log_total == 0 {
        return Err((
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({
                "error": format!("会话 {session_id} 不存在或历史为空")
            })),
        ));
    }

    // fork 本体 = 整会话全量读 + 行拷贝落盘（全 jsonl
    // 体量 IO），同步直跑 tokio worker——spawn_blocking 移出（precheck 同
    // 款纪律；「一次性管理操作非热路径」不改变占住 worker 的机制）。
    // 会话资产区 copy-on-fork（2026-11-12）同块执行：fork_session_opts 的
    // 锚继承前置已把新会话锚/类型段/项目绑定预写进 meta（定形首触即见
    // 完整裁决），fork_copy_session_home 只做资产合并复制（记录集排除——
    // 源全量 jsonl 不进新 home，切断行不被遮蔽；v3 批次 1 重构）。复制失
    // 败 = fork 整体回退（新会话产物三件套删除），诚实报错——分叉点前的
    // 资产依赖必须随分支带走，半绑定会话（资产仍在源 home）会让历史图片
    // 引用在新分支静默失效。workspace 未装配 = 降级跳过 + WARN（装配异常
    // 下 fork 主流程优先；生产装配 workspace 恒在）。
    let ws_opt = state.workspace.clone();
    let info = tokio::task::spawn_blocking(move || {
        // 行号直传形态（BUG-2 修复，2026-11-23）：锚定位（B2，零命中
        // fail-closed）→ 行号→轮次换算。全量读行在此处做；fork 本体
        // fork_session_opts 内部还会再读一次（一次性管理操作非热路径，
        // 二次读行可接受）。换算不出轮首 / 锚零命中 = Err 透传 500 诚实
        // 报错（与 fork_session 自身的用户面错误同一映射）。
        let at_turn = match message_index {
            Some(mi) => {
                let (rows, _, _, _) =
                    nemesis_agent::chat_log::read_chat_log(&key, usize::MAX, None);
                let anchored = nemesis_agent::chat_log::resolve_anchor_index(
                    &rows,
                    mi,
                    anchor_content.as_deref(),
                )?;
                Some(nemesis_agent::session_fork::message_index_to_turn(&rows, anchored).ok_or(
                    format!("message_index {mi} 不在任何 user 轮内（其前没有轮首边界行），无法换算分叉轮次"),
                )?)
            }
            None => at_turn,
        };
        let info = nemesis_agent::session_fork::fork_session_opts(
            &store,
            &key,
            None,
            at_turn,
            independent,
        )?;
        // 资产树根恒主 workspace（2026-11-16 污染修复）：项目会话的
        // home 不再锚项目目录，fork 复制源/目标同根——与 sessions.create
        // / upload / admission / hydrate 同源。
        let ws = ws_opt.ok_or_else(|| "workspace 未装配".to_string())?;
        if let Err(e) = nemesis_agent::session_home::fork_copy_session_home(
            std::path::Path::new(&ws),
            &info.source_key,
            &info.new_key,
        ) {
            // 回退：新会话全量产物删除（内存 + store json +
            // chat_log 三件套；血缘 meta 残留为孤儿——无 jsonl，
            // sessions.list 不可见，无害）。
            store.delete_session(&info.new_key);
            return Err(format!(
                "fork 会话资产区复制失败（已回退，源会话未受影响）: {e}"
            ));
        }
        Ok(info)
    })
    .await
    .map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": "fork task join failed"})),
        )
    })?
    .map_err(|e| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({"error": e})),
        )
    })?;
    // Optional title for the new session's meta. BUG-20261119-200：请求体
    // 显式传入的 title = 用户意志，对齐家族契约（sessions.create/rename/
    // import 四位点同款）——trim + 空/占位符过滤后走 write_session_meta_
    // manual（E7：自动标题永不覆盖显式命名）。旧形态裸 write_session_meta
    // （无 manual 标记、无 trim）：①title 恰为占位符「新对话」时自动标题
    // 可覆盖显式名；②空白 title 落成伪真标题永久挡住自动标题；旧注释自称
    // 「same call the sessions WSAPI rename uses」失实——rename 用的是
    // manual 形态。
    if let Some(t) = title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != nemesis_agent::chat_log::DEFAULT_SESSION_TITLE)
    {
        nemesis_agent::chat_log::write_session_meta_manual(&info.new_key, t);
    }
    // /：分叉缘由落盘（请求缺省/空白不写——谱系视图回退显示通用
    // 「fork」；write_session_fork_reason 内部同样 trim+空跳过）。完全
    // 独立形态不写（无血缘即无分叉缘由）。
    if !independent && let Some(r) = reason.as_deref() {
        nemesis_agent::chat_log::write_session_fork_reason(&info.new_key, r);
    }
    // /：遗弃后缀 ≥3 轮 → 后台生成分支摘要写入**新会话** meta（新
    // 分支首轮 build_messages 注入 Branch Context 节）。遗弃行直取 ForkInfo
    // 的 fork 时刻快照（修复：此前重读源日志，活会话在 fork 与重读之
    // 间落盘的新行会混进摘要；也不再二次全量读）。主 loop 未运行或
    // small_model 未配置 = prepare 诚实跳过，绝不阻塞 fork 本体。项目
    // 会话也走主 loop 的 small_model 槽位（该槽位读同一份 config/模型
    // 表，实例间等价——诚实边界记入实施报告）。完全独立形态跳过——
    // Branch Context 是血缘派生视图，独立会话不该带上「父会话走后如何」。
    if !independent
        && info.dropped_user_turns >= nemesis_agent::r#loop::BRANCH_SUMMARY_MIN_TURNS
        && let Some(agent_loop) = state.agent_loop.read().clone()
        && let Some(prepared) = nemesis_agent::r#loop::prepare_branch_summary(
            &agent_loop,
            &info.new_key,
            &info.dropped_rows,
            info.dropped_user_turns,
        )
    {
        prepared.spawn_write();
    }

    Ok(Json(serde_json::json!({
        "forked": true,
        "session_id": chat_session_id(&info.new_key),
        "source_session_id": session_id,
        "source_key": info.source_key,
        "new_key": info.new_key,
        "at_turn": info.at_turn,
        "kept_messages": info.kept_messages,
        "dropped_messages": info.dropped_messages,
        "dropped_user_turns": info.dropped_user_turns,
        "summary_kept": info.summary_kept,
        "chat_log_lines": info.chat_log_lines,
        "independent": independent,
    })))
}

// Tests

#[cfg(all(test, feature = "workflow"))]
mod tests;

#[cfg(all(test, feature = "workflow"))]
mod extra_tests;

// (UI entry gap): SDK download-route tests are stateless
// (handlers take no State), so they run under every feature combo —
// deliberately NOT behind the workflow gate above.
#[cfg(test)]
mod sdk_route_tests;

// (UI entry gap): session-fork route tests. The handlers
// depend only on nemesis-agent (non-optional), so like sdk_route_tests these
// run under every feature combo (make_state cfg-branches the two
// workflow-typed AppState fields).
#[cfg(test)]
mod fork_route_tests;

// (, quality-hardening goal 冲刺 web): pure helpers
// (request-summary walk, daily-log matcher, log tail reader, sanitize_map,
// first_line_trunc, resolve_fork_store) + api_key masking arms + turns
// leading-row arm + fork title arm. No feature gate needed (same shape as
// fork_route_tests).
#[cfg(test)]
mod s10b_tests;

// AGT 覆盖率批次：find_latest 顶层非目录 continue 臂、
// read_log_entries 撕裂 UTF-8 lossy 回收（BUG-20261205-016）、/api/internal
// shutdown 通道发送失败 500、resolve_fork_store 活 agent 店分支、fork 对
// 「零 user 轮次」日志的 500 诚实上抛。豁免（收括号 lcov 伪零 + seek 防御臂）
// 见 agt_tests 头注。No feature gate（同 fork_route_tests 形状）。
#[cfg(test)]
mod agt_tests;
