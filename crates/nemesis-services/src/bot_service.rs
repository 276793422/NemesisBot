//! BotService - Main service orchestrator.
//!
//! Initializes all components (bus, config, channels, agent, security, forge)
//! and manages their lifecycle with full restart, error tracking, and
//! component-phase initialization.
//!
//! The initialization follows a 4-phase pattern mirroring the Go code:
//! 1. Load configuration from disk
//! 2. Validate configuration (models, API keys)
//! 3. Initialize components (sequential core + parallel independent)
//! 4. Start services in dependency order

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tracing::{debug, error, info, warn};

use crate::helpers::get_config_path;
use crate::log_hook::LogHookHandle;
use crate::state::BotState;

/// A single component that the BotService manages.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Component {
    Bus,
    Channels,
    Agent,
    Security,
    Forge,
    Cluster,
    Memory,
    Workflow,
    Skills,
    Cron,
    Heartbeat,
    Devices,
    Health,
    Observer,
}

impl Component {
    /// Human-readable label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Bus => "bus",
            Self::Channels => "channels",
            Self::Agent => "agent",
            Self::Security => "security",
            Self::Forge => "forge",
            Self::Cluster => "cluster",
            Self::Memory => "memory",
            Self::Workflow => "workflow",
            Self::Skills => "skills",
            Self::Cron => "cron",
            Self::Heartbeat => "heartbeat",
            Self::Devices => "devices",
            Self::Health => "health",
            Self::Observer => "observer",
        }
    }
}

/// Tracks which components are currently enabled / running.
#[derive(Debug, Clone, Default)]
pub struct EnabledComponents {
    inner: HashMap<Component, bool>,
}

impl EnabledComponents {
    pub fn new() -> Self {
        let mut inner = HashMap::new();
        for comp in [
            Component::Bus,
            Component::Channels,
            Component::Agent,
            Component::Security,
            Component::Forge,
            Component::Cluster,
            Component::Memory,
            Component::Workflow,
            Component::Skills,
            Component::Cron,
            Component::Heartbeat,
            Component::Devices,
            Component::Health,
            Component::Observer,
        ] {
            inner.insert(comp, false);
        }
        Self { inner }
    }

    /// Mark a component as enabled.
    pub fn enable(&mut self, component: Component) {
        self.inner.insert(component, true);
    }

    /// Mark a component as disabled.
    pub fn disable(&mut self, component: Component) {
        self.inner.insert(component, false);
    }

    /// Check whether a component is enabled.
    pub fn is_enabled(&self, component: Component) -> bool {
        self.inner.get(&component).copied().unwrap_or(false)
    }

    /// Return a list of all enabled components.
    pub fn enabled_list(&self) -> Vec<Component> {
        self.inner
            .iter()
            .filter(|&(_, v)| *v)
            .map(|(&k, _)| k)
            .collect()
    }

    /// Disable all components.
    pub fn disable_all(&mut self) {
        for v in self.inner.values_mut() {
            *v = false;
        }
    }
}

// ---------------------------------------------------------------------------
// Service handles - opaque references to initialized subsystems.
//
// In the Go code, BotService holds concrete pointers to each subsystem
// (forgeSvc, memoryMgr, channelMgr, etc.). In Rust, we use trait objects
// behind Arc<dyn...> to decouple the services crate from each subsystem
// crate, avoiding circular dependencies. When the concrete crates are
// wired together at the application layer, they inject their instances
// through the `inject_*` methods.
// ---------------------------------------------------------------------------

/// A service that can be started and stopped.
pub trait LifecycleService: Send + Sync {
    /// Start the service.
    fn start(&self) -> Result<(), String> {
        Ok(())
    }

    /// Stop the service.
    fn stop(&self) -> Result<(), String> {
        Ok(())
    }

    /// Check whether the service is currently running.
    fn is_running(&self) -> bool {
        false
    }
}

/// Type-erased handle for a service with start/stop lifecycle.
pub type ServiceHandle = Arc<dyn LifecycleService>;

/// A forge service providing self-learning capabilities.
pub trait ForgeService: Send + Sync + LifecycleService {
    /// Return the forge service name/identifier.
    fn forge_name(&self) -> &str;
}

/// An observer manager that collects events from the agent loop.
pub trait ObserverManager: Send + Sync {
    /// Check whether any observers are registered.
    fn has_observers(&self) -> bool;
}

/// A memory manager that stores and retrieves memories.
pub trait MemoryService: Send + Sync + LifecycleService {
    /// Close the memory store and release resources.
    fn close(&self) {}
}

/// A heartbeat service that triggers periodic LLM calls.
pub trait HeartbeatService: Send + Sync + LifecycleService {}

/// A device monitoring service.
pub trait DeviceService: Send + Sync + LifecycleService {}

/// A cron/scheduled job service.
pub trait CronService: Send + Sync + LifecycleService {}

/// A health check HTTP server.
pub trait HealthServer: Send + Sync + LifecycleService {}

/// A channel manager that handles all channel lifecycle.
pub trait ChannelManager: Send + Sync + LifecycleService {
    /// Return a list of enabled channel names.
    fn enabled_channels(&self) -> Vec<String>;
}

/// An agent loop that processes inbound messages through LLM + tools.
pub trait AgentLoopService: Send + Sync + LifecycleService {
    /// Process a heartbeat request. Returns a brief response from the LLM
    /// to confirm the agent is operational. Mirrors Go's `ProcessHeartbeat()`.
    fn process_heartbeat(&self) -> Result<String, String> {
        Ok(String::new())
    }

    /// Cancel an in-progress session. Returns true if a session was found and cancelled.
    fn cancel_session(&self, _session_key: &str) -> bool {
        false
    }

    /// Cancel all in-progress sessions. Returns the number of sessions cancelled.
    fn cancel_all_sessions(&self) -> usize {
        0
    }
}

/// A security checker middleware.
pub trait SecurityService: Send + Sync {}

/// A workflow engine.
pub trait WorkflowService: Send + Sync {}

/// A skill loader.
pub trait SkillsService: Send + Sync {}

// ---------------------------------------------------------------------------
// BotService configuration
// ---------------------------------------------------------------------------

/// Model entry from the configuration file.
#[derive(Clone, Serialize, Deserialize)]
pub struct ModelEntry {
    /// Model identifier (e.g. "zhipu/glm-4.7").
    pub model: String,
    /// API key for authentication.
    #[serde(default)]
    pub api_key: String,
    /// Base URL override -- supports both `base_url` and `api_base` (nemesis-config).
    #[serde(default, alias = "api_base")]
    pub base_url: String,
    /// Whether this is the default model.
    #[serde(default)]
    pub is_default: bool,
}

impl std::fmt::Debug for ModelEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // SEC-002（BUG-20261228-100）：api_key 不落 Debug 面；序列化面
        // （config 落盘/回读语义）保持不变。
        f.debug_struct("ModelEntry")
            .field("model", &self.model)
            .field(
                "api_key",
                &if self.api_key.is_empty() {
                    "<empty>"
                } else {
                    "<redacted>"
                },
            )
            .field("base_url", &self.base_url)
            .field("is_default", &self.is_default)
            .finish()
    }
}

/// Configuration accepted by [`BotService::new`].
///
/// Mirrors the subset of `nemesis_config::Config` flags the service
/// orchestrator cares about.
#[derive(Debug, Clone)]
pub struct BotServiceConfig {
    /// Whether forge self-learning is enabled.
    pub forge_enabled: bool,
    /// Whether cluster mode is enabled.
    pub cluster_enabled: bool,
    /// Whether memory subsystem is enabled.
    pub memory_enabled: bool,
    /// Whether workflow engine is enabled.
    pub workflow_enabled: bool,
    /// Path to config file (defaults to GetConfigPath).
    pub config_path: PathBuf,
    /// Workspace path.
    pub workspace: PathBuf,
    /// Configured model list (loaded from config file).
    pub model_list: Vec<ModelEntry>,
    /// Gateway host for health server.
    pub gateway_host: String,
    /// Gateway port for health server.
    pub gateway_port: u16,
    /// Whether LLM logging is enabled.
    pub llm_logging_enabled: bool,
    /// Whether forge trace collection is enabled.
    pub forge_trace_enabled: bool,
    /// Whether forge learning is enabled.
    pub forge_learning_enabled: bool,
    /// Whether devices monitoring is enabled.
    pub devices_enabled: bool,
    /// Whether USB device monitoring is enabled.
    pub devices_monitor_usb: bool,
    /// Whether to restrict file operations to workspace.
    pub restrict_to_workspace: bool,
}

impl Default for BotServiceConfig {
    fn default() -> Self {
        Self {
            forge_enabled: false,
            cluster_enabled: false,
            memory_enabled: false,
            workflow_enabled: false,
            config_path: get_config_path(),
            workspace: PathBuf::new(),
            model_list: Vec::new(),
            gateway_host: "127.0.0.1".to_string(),
            gateway_port: 8080,
            llm_logging_enabled: false,
            forge_trace_enabled: false,
            forge_learning_enabled: false,
            devices_enabled: false,
            devices_monitor_usb: false,
            restrict_to_workspace: true,
        }
    }
}

// ---------------------------------------------------------------------------
// Top-level config file structure for loading from disk.
// ---------------------------------------------------------------------------

/// On-disk config.json structure (minimal subset needed for initialization).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ConfigFile {
    #[serde(default)]
    workspace: Option<String>,
    /// Model list -- supports both `model_list` (nemesis-config) and `models` (legacy).
    #[serde(default, alias = "model_list")]
    models: Vec<ModelEntry>,
    #[serde(default)]
    heartbeat: HeartbeatConfigFile,
    #[serde(default)]
    gateway: GatewayConfigFile,
    #[serde(default)]
    forge: ForgeConfigFile,
    #[serde(default)]
    memory: EnabledConfigFile,
    #[serde(default)]
    workflow: EnabledConfigFile,
    #[serde(default)]
    security: SecurityConfigFile,
    #[serde(default)]
    logging: LoggingConfigFile,
    #[serde(default)]
    devices: DevicesConfigFile,
    #[serde(default)]
    agents: AgentsConfigFile,
    #[serde(default)]
    tools: ToolsConfigFile,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct HeartbeatConfigFile {
    #[serde(default = "default_heartbeat_interval")]
    interval: u64,
    #[serde(default = "default_true")]
    enabled: bool,
}

fn default_heartbeat_interval() -> u64 {
    300
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct GatewayConfigFile {
    #[serde(default = "default_host")]
    host: String,
    #[serde(default = "default_port")]
    port: u16,
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

fn default_port() -> u16 {
    8080
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ForgeConfigFile {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    trace: ForgeTraceConfigFile,
    #[serde(default)]
    learning: ForgeLearningConfigFile,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ForgeTraceConfigFile {
    #[serde(default)]
    enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ForgeLearningConfigFile {
    #[serde(default)]
    enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct EnabledConfigFile {
    #[serde(default)]
    enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct SecurityConfigFile {
    #[serde(default = "default_true")]
    enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct LoggingConfigFile {
    #[serde(default)]
    llm: Option<LlmLoggingConfigFile>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct LlmLoggingConfigFile {
    #[serde(default)]
    enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct DevicesConfigFile {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    monitor_usb: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct AgentsConfigFile {
    #[serde(default)]
    defaults: AgentsDefaultsConfigFile,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct AgentsDefaultsConfigFile {
    #[serde(default = "default_true")]
    restrict_to_workspace: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct ToolsConfigFile {}

fn default_true() -> bool {
    true
}

// ---------------------------------------------------------------------------
// BotServiceInner
// ---------------------------------------------------------------------------

/// Internal mutable state behind a lock.
struct BotServiceInner {
    state: BotState,
    last_error: Option<String>,
    config_loaded: bool,
    /// The parsed config file content.
    config_file: Option<ConfigFile>,
    /// Resolved workspace path (may be derived from config).
    resolved_workspace: PathBuf,
}

// ---------------------------------------------------------------------------
// ServiceRegistry - holds type-erased references to all initialized services.
// ---------------------------------------------------------------------------

/// Registry of initialized service handles. Each field is Option because
/// services are created conditionally based on configuration.
#[derive(Default)]
struct ServiceRegistry {
    /// Forge self-learning service.
    forge: Option<Arc<dyn ForgeService>>,
    /// Memory manager.
    memory: Option<Arc<dyn MemoryService>>,
    /// Heartbeat service.
    heartbeat: Option<Arc<dyn HeartbeatService>>,
    /// Device monitoring service.
    devices: Option<Arc<dyn DeviceService>>,
    /// Health HTTP server.
    health: Option<Arc<dyn HealthServer>>,
    /// Channel manager.
    channels: Option<Arc<dyn ChannelManager>>,
    /// Agent loop.
    agent: Option<Arc<dyn AgentLoopService>>,
    /// Cron service.
    cron: Option<Arc<dyn CronService>>,
    /// Security checker.
    security: Option<Arc<dyn SecurityService>>,
    /// Workflow engine.
    workflow: Option<Arc<dyn WorkflowService>>,
    /// Skills loader.
    skills: Option<Arc<dyn SkillsService>>,
    /// Observer manager.
    observer: Option<Arc<dyn ObserverManager>>,
}

// ---------------------------------------------------------------------------
// BotService
// ---------------------------------------------------------------------------

/// Main service orchestrator.
///
/// Holds configuration, tracks component state, and manages the lifecycle
/// of all bot services (bus, channels, agent, security, forge, etc.).
///
/// The service lifecycle is:
/// 1. `new()` - creates a stopped service
/// 2. `start()` - performs 4-phase initialization
/// 3. `stop()` - gracefully shuts down in reverse order
/// 4. `restart()` - stop + start
pub struct BotService {
    config: BotServiceConfig,
    inner: Arc<RwLock<BotServiceInner>>,
    enabled: Arc<RwLock<EnabledComponents>>,
    /// Service cancellation broadcast channel.
    cancel_tx: Arc<Mutex<Option<tokio::sync::broadcast::Sender<()>>>>,
    /// Type-erased service handles, behind a lock for concurrent access.
    services: Arc<RwLock<ServiceRegistry>>,
    /// Optional restart callback for post-save restart (set by application wiring layer).
    restart_callback:
        Arc<Mutex<Option<Box<dyn Fn() -> nemesis_types::error::Result<()> + Send + Sync>>>>,
    /// Log hook chain for bridging log events to external consumers (e.g., SSE).
    log_hooks: Arc<crate::log_hook::LogHookChain>,
}

impl BotService {
    /// Create a new (stopped) BotService from the given config.
    pub fn new(config: BotServiceConfig) -> Self {
        info!("[BotService] BotService created (stopped)");
        Self {
            config,
            inner: Arc::new(RwLock::new(BotServiceInner {
                state: BotState::NotStarted,
                last_error: None,
                config_loaded: false,
                config_file: None,
                resolved_workspace: PathBuf::new(),
            })),
            enabled: Arc::new(RwLock::new(EnabledComponents::new())),
            cancel_tx: Arc::new(Mutex::new(None)),
            services: Arc::new(RwLock::new(ServiceRegistry::default())),
            restart_callback: Arc::new(Mutex::new(None)),
            log_hooks: Arc::new(crate::log_hook::LogHookChain::new()),
        }
    }

    /// Create a BotService with default config using the detected config path.
    pub fn with_default_config() -> Self {
        Self::new(BotServiceConfig::default())
    }

    // -----------------------------------------------------------------------
    // Lifecycle: Start / Stop / Restart
    // -----------------------------------------------------------------------

    /// Start all configured components.
    ///
    /// Performs 4-phase initialization:
    /// 1. Load configuration
    /// 2. Validate configuration
    /// 3. Initialize components
    /// 4. Start services
    pub fn start(&self) -> nemesis_types::error::Result<()> {
        // 同款 check-then-act 占坑原子化（BUG-20261123-008 家族横扫）：检查
        // 与 Starting 占坑同一 write 锁区间，并发第二个生命周期操作诚实拒绝。
        // BUG-20261129-020：拒绝条件统一走 can_start() 谓词（单一真相源，
        // NotStarted|Error 可启动）——旧内联 is_running()||Starting 漏拒
        // Stopping（停机在途）：stop_all 持 services 写锁清空注册表期间
        // 穿透进来的 start，start_services 读到全 None 注册表「空启动」→
        // Ok + Running 假运行。
        {
            let mut inner = self.inner.write();
            if !inner.state.can_start() {
                return Err(nemesis_types::error::NemesisError::Other(format!(
                    "bot is already {}",
                    inner.state
                )));
            }
            inner.state = BotState::Starting;
            inner.last_error = None;
        }

        info!("[BotService] Starting bot service...");

        // Create cancellation channel
        let (cancel_tx, _) = tokio::sync::broadcast::channel(1);
        *self.cancel_tx.lock() = Some(cancel_tx);

        // Load configuration
        debug!("[BotService] Starting component: {}", "load_config");
        if let Err(e) = self.load_config() {
            self.set_state_with_error(BotState::Error, &e);
            return Err(nemesis_types::error::NemesisError::Other(format!(
                "failed to load config: {}",
                e
            )));
        }

        // Validate configuration.
        debug!("[BotService] Starting component: {}", "validate_config");
        // 校验失败不再拦截启动：gateway 对无模型配置走
        // NullProvider 降级哲学（对话面诚实报「未配置模型」，Dashboard 配好
        // 后 set_default 热切恢复），服务面生命周期不应被模型面校验闸死——
        // 此前失败 → state=Error → health/heartbeat/devices 三服务
        // （唯一启动点在本函数）永不启动，且 Error 态 can_stop()=false
        // 令 shutdown 跳过 bot stop。现降级：warn + last_error 记录 + 继续，
        // state 终态 Running（诚实反映「降级运行」）。写路径校验（save_config）
        // 维持严格——「写严格 / 启动宽容」对称。
        let validation_error = match self.validate_config() {
            Ok(()) => None,
            Err(e) => {
                warn!(
                    "[BotService] Config validation failed: {} — degraded start (no LLM; conversation unavailable, services starting normally)",
                    e
                );
                Some(format!("config validation failed: {}", e))
            }
        };

        // Initialize components
        debug!("[BotService] Starting component: {}", "init_components");
        if let Err(e) = self.init_components() {
            self.set_state_with_error(BotState::Error, &e);
            return Err(nemesis_types::error::NemesisError::Other(format!(
                "failed to initialize components: {}",
                e
            )));
        }

        // Start services
        debug!("[BotService] Starting component: {}", "start_services");
        if let Err(e) = self.start_services() {
            self.stop_all();
            self.set_state_with_error(BotState::Error, &e);
            return Err(nemesis_types::error::NemesisError::Other(format!(
                "failed to start services: {}",
                e
            )));
        }

        {
            let mut inner = self.inner.write();
            // BUG-20261129-020 收尾对角边：can_stop 含 Starting（设计允许
            // 停机打断卡死的启动），start_services 期间并发 stop() 已占坑
            // Stopping 时此处不得覆盖为 Running——占坑权归停机流程，start
            // 诚实失败（刚启动的服务由在途 stop_all 统一收走）。
            if inner.state != BotState::Starting {
                let observed = inner.state;
                return Err(nemesis_types::error::NemesisError::Other(format!(
                    "start aborted: state became {} during startup (concurrent stop in flight)",
                    observed
                )));
            }
            inner.state = BotState::Running;
            // 降级启动时保留校验失败记录（get_error 可观测）；正常启动为 None。
            inner.last_error = validation_error;
        }
        info!("[BotService] Bot service started successfully");
        Ok(())
    }

    /// Stop all components gracefully.
    pub fn stop(&self) -> nemesis_types::error::Result<()> {
        // BUG-20261123-008：can_stop 检查与 Stopping 占坑必须在同一 write
        // 锁区间原子完成——此前检查在 read 锁、写回在停机动作之后的 write
        // 锁，check-then-act 竞态窗口内 Ctrl+C 信号臂与 /api/internal mpsc
        // 接收环（双停机源赛跑）可双双通过 can_stop、双调 stop_all（守卫
        // 存在但失效）。Stopping 占坑后 can_stop=false，并发第二个 stop
        // 诚实 Err。
        {
            let mut inner = self.inner.write();
            if !inner.state.can_stop() {
                return Err(nemesis_types::error::NemesisError::Other(format!(
                    "bot is not running (current state: {})",
                    inner.state
                )));
            }
            inner.state = BotState::Stopping;
        }

        info!("[BotService] Stopping bot service...");

        // Cancel context
        if let Some(tx) = self.cancel_tx.lock().as_ref() {
            let _ = tx.send(());
        }

        self.stop_all();

        {
            let mut inner = self.inner.write();
            inner.state = BotState::NotStarted;
        }
        info!("[BotService] Bot service stopped");
        Ok(())
    }

    /// Restart stops and then starts the bot service.
    pub fn restart(&self) -> nemesis_types::error::Result<()> {
        info!("[BotService] Restarting bot service...");

        {
            let inner = self.inner.read();
            if inner.state.is_running() {
                drop(inner);
                self.stop()?;
            }
        }

        // Brief pause for cleanup
        std::thread::sleep(std::time::Duration::from_millis(500));

        self.start()?;

        info!("[BotService] Bot service restarted successfully");
        Ok(())
    }

    /// Set a restart callback for post-save restart.
    ///
    /// The application wiring layer should call this to provide a way for
    /// the BotService to restart itself asynchronously after config save.
    /// The callback wraps `BotService::restart()` in a way that satisfies
    /// Rust's borrow checker (typically by cloning an Arc to the BotService).
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let svc = Arc::new(BotService::new(config));
    /// let svc_clone = svc.clone();
    /// svc.set_restart_callback(Box::new(move || svc_clone.restart()));
    /// ```
    pub fn set_restart_callback(
        &self,
        cb: Box<dyn Fn() -> nemesis_types::error::Result<()> + Send + Sync>,
    ) {
        *self.restart_callback.lock() = Some(cb);
    }

    // -----------------------------------------------------------------------
    // State queries
    // -----------------------------------------------------------------------

    /// Return the current bot state.
    pub fn get_state(&self) -> BotState {
        self.inner.read().state
    }

    /// Return the last error, if any.
    pub fn get_error(&self) -> Option<String> {
        self.inner.read().last_error.clone()
    }

    /// Return a clone of the config.
    pub fn get_config(&self) -> BotServiceConfig {
        self.config.clone()
    }

    /// Return a reference to the config.
    pub fn config(&self) -> &BotServiceConfig {
        &self.config
    }

    /// Return a snapshot of enabled components.
    pub fn enabled_components(&self) -> EnabledComponents {
        self.enabled.read().clone()
    }

    /// Return the core components for external access.
    ///
    /// Returns a map of component name to a JSON object indicating its status.
    /// This mirrors the Go `GetComponents` method that returns a map of
    /// component names to their instances.
    pub fn get_components(&self) -> HashMap<String, serde_json::Value> {
        let enabled = self.enabled.read();
        let mut components = HashMap::new();
        for comp in enabled.enabled_list() {
            components.insert(
                comp.label().to_string(),
                serde_json::json!({ "enabled": true }),
            );
        }
        components
    }

    /// Return the Forge instance if available.
    ///
    /// Mirrors the Go `GetForge()` method. Returns None if Forge is not
    /// enabled or not yet initialized.
    pub fn get_forge(&self) -> Option<Arc<dyn ForgeService>> {
        self.services.read().forge.clone()
    }

    /// Return the memory manager instance if available.
    pub fn get_memory(&self) -> Option<Arc<dyn MemoryService>> {
        self.services.read().memory.clone()
    }

    /// Return the channel manager instance if available.
    pub fn get_channel_manager(&self) -> Option<Arc<dyn ChannelManager>> {
        self.services.read().channels.clone()
    }

    /// Return the agent loop instance if available.
    pub fn get_agent_loop(&self) -> Option<Arc<dyn AgentLoopService>> {
        self.services.read().agent.clone()
    }

    /// Return the resolved workspace path.
    pub fn workspace(&self) -> PathBuf {
        self.inner.read().resolved_workspace.clone()
    }

    /// Create a heartbeat handler callback.
    ///
    /// Mirrors Go's `createHeartbeatHandler()`. Returns a closure that:
    /// 1. Checks if BOOTSTRAP.md exists (if so, skips heartbeat)
    /// 2. Falls back to "cli:direct" session key
    /// 3. Calls `agent_loop.ProcessHeartbeat()`
    ///
    /// The returned closure can be passed to the HeartbeatService.
    pub fn create_heartbeat_handler(&self) -> Box<dyn Fn() + Send + Sync> {
        let workspace = self.inner.read().resolved_workspace.clone();
        let agent_loop = self.services.read().agent.clone();

        Box::new(move || {
            // Check if BOOTSTRAP.md exists (skip heartbeat during initialization).
            let bootstrap_path = workspace.join("BOOTSTRAP.md");
            if bootstrap_path.exists() {
                info!(
                    "[BotService] Skipping heartbeat: BOOTSTRAP.md exists (initialization in progress)"
                );
                return;
            }

            // Process heartbeat through agent loop.
            if let Some(ref agent) = agent_loop {
                match agent.process_heartbeat() {
                    Ok(response) => {
                        if !response.is_empty() {
                            info!(
                                response_len = response.len(),
                                "[BotService] Heartbeat processed"
                            );
                        }
                    }
                    Err(e) => {
                        warn!(error = %e, "[BotService] Heartbeat processing failed");
                    }
                }
            } else {
                warn!("[BotService] Heartbeat skipped: agent loop not initialized");
            }
        })
    }

    /// Return a cancellation token receiver for cooperative shutdown.
    pub fn cancel_receiver(&self) -> Option<tokio::sync::broadcast::Receiver<()>> {
        self.cancel_tx.lock().as_ref().map(|tx| tx.subscribe())
    }

    // -----------------------------------------------------------------------
    // Dependency injection - called by the application wiring layer.
    // -----------------------------------------------------------------------

    /// Inject a Forge service instance.
    ///
    /// Called during of initialization when forge is enabled.
    /// The caller creates the concrete Forge instance and injects it here.
    pub fn inject_forge(&self, forge: Arc<dyn ForgeService>) {
        debug!("[BotService] Injecting {} service", "forge");
        self.services.write().forge = Some(forge);
    }

    /// Inject a Memory service instance.
    pub fn inject_memory(&self, memory: Arc<dyn MemoryService>) {
        debug!("[BotService] Injecting {} service", "memory");
        self.services.write().memory = Some(memory);
    }

    /// Inject a Heartbeat service instance.
    pub fn inject_heartbeat(&self, heartbeat: Arc<dyn HeartbeatService>) {
        debug!("[BotService] Injecting {} service", "heartbeat");
        self.services.write().heartbeat = Some(heartbeat);
    }

    /// Inject a Device service instance.
    pub fn inject_devices(&self, devices: Arc<dyn DeviceService>) {
        debug!("[BotService] Injecting {} service", "devices");
        self.services.write().devices = Some(devices);
    }

    /// Inject a Health server instance.
    pub fn inject_health(&self, health: Arc<dyn HealthServer>) {
        debug!("[BotService] Injecting {} service", "health_server");
        self.services.write().health = Some(health);
    }

    /// Inject a Channel manager instance.
    pub fn inject_channels(&self, channels: Arc<dyn ChannelManager>) {
        debug!("[BotService] Injecting {} service", "channels");
        self.services.write().channels = Some(channels);
    }

    /// Inject an Agent loop instance.
    pub fn inject_agent(&self, agent: Arc<dyn AgentLoopService>) {
        debug!("[BotService] Injecting {} service", "agent");
        self.services.write().agent = Some(agent);
    }

    /// Inject a Cron service instance.
    pub fn inject_cron(&self, cron: Arc<dyn CronService>) {
        debug!("[BotService] Injecting {} service", "cron");
        self.services.write().cron = Some(cron);
    }

    /// Inject a Security service instance.
    pub fn inject_security(&self, security: Arc<dyn SecurityService>) {
        debug!("[BotService] Injecting {} service", "security");
        self.services.write().security = Some(security);
    }

    /// Inject a Workflow service instance.
    pub fn inject_workflow(&self, workflow: Arc<dyn WorkflowService>) {
        debug!("[BotService] Injecting {} service", "workflow");
        self.services.write().workflow = Some(workflow);
    }

    /// Inject a Skills service instance.
    pub fn inject_skills(&self, skills: Arc<dyn SkillsService>) {
        debug!("[BotService] Injecting {} service", "skills");
        self.services.write().skills = Some(skills);
    }

    /// Inject an Observer manager instance.
    pub fn inject_observer(&self, observer: Arc<dyn ObserverManager>) {
        debug!("[BotService] Injecting {} service", "observer");
        self.services.write().observer = Some(observer);
    }

    // -----------------------------------------------------------------------
    // Log hook registration
    // -----------------------------------------------------------------------

    /// Register a log hook to receive log events.
    ///
    /// Multiple hooks can be registered. Each hook receives every log event.
    /// The gateway layer typically registers a hook that bridges log events
    /// to the web server's SSE event stream.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let hook = Arc::new(SseLogHook::new(event_tx));
    /// bot_service.register_log_hook(hook);
    /// ```
    pub fn register_log_hook(&self, hook: LogHookHandle) {
        self.log_hooks.register(hook);
        info!(
            "[BotService] Log hook registered (total: {})",
            self.log_hooks.len()
        );
    }

    /// Return a reference to the log hook chain.
    ///
    /// Allows direct access to the chain for dispatching events or
    /// inspecting the registered hooks.
    pub fn log_hooks(&self) -> &crate::log_hook::LogHookChain {
        &self.log_hooks
    }

    // -----------------------------------------------------------------------
    // Save config
    // -----------------------------------------------------------------------

    /// Save the configuration to disk and optionally restart the bot.
    ///
    /// Mirrors the Go `SaveConfig` method:
    /// 1. Validates the provided config JSON
    /// 2. Writes it to the config file path
    /// 3. If `restart` is true and the bot is running, schedules a restart
    ///
    /// The restart happens asynchronously in a background task (matching
    /// the Go `go func()` pattern).
    pub fn save_config(
        &self,
        config_json: &serde_json::Value,
        restart: bool,
    ) -> nemesis_types::error::Result<()> {
        info!(
            "[BotService] Saving configuration to {:?}",
            self.config.config_path
        );

        // Validate that the config JSON is a valid object
        if !config_json.is_object() {
            return Err(nemesis_types::error::NemesisError::Validation(
                "config must be a JSON object".to_string(),
            ));
        }

        // Attempt to deserialize as ConfigFile to validate structure
        let config_data: ConfigFile = serde_json::from_value(config_json.clone()).map_err(|e| {
            nemesis_types::error::NemesisError::Validation(format!(
                "invalid config structure: {}",
                e
            ))
        })?;

        // Validate models configuration (at least one model with API key)
        if config_data.models.is_empty() {
            return Err(nemesis_types::error::NemesisError::Validation(
                "no models configured".to_string(),
            ));
        }

        let has_valid_model = config_data.models.iter().any(|m| !m.api_key.is_empty());
        if !has_valid_model {
            return Err(nemesis_types::error::NemesisError::Validation(
                "no model with valid API key found".to_string(),
            ));
        }

        // Ensure the parent directory exists
        if let Some(parent) = self.config.config_path.parent()
            && !parent.exists()
        {
            std::fs::create_dir_all(parent).map_err(nemesis_types::error::NemesisError::Io)?;
        }

        // Serialize with pretty formatting
        let config_str = serde_json::to_string_pretty(config_json)
            .map_err(nemesis_types::error::NemesisError::Serialization)?;

        // 落盘走权威 helper（唯一临时名）——旧手搓
        // 固定 `json.tmp` 同名互踩（dashboard 保存 × CLI 写模型等并发/跨进程），
        // 正是文档点名「不在各模块重复自制 tmp+rename」的路径。
        nemesis_utils::file::write_file_atomic(
            &self.config.config_path.to_string_lossy(),
            config_str.as_bytes(),
            0o644,
        )
        .map_err(|e| nemesis_types::error::NemesisError::Io(std::io::Error::other(e)))?;

        info!("[BotService] Configuration saved successfully");

        // Update the cached config file
        {
            let mut inner = self.inner.write();
            inner.config_file = Some(config_data);
            inner.config_loaded = true;
        }

        // Trigger restart if requested and bot is running
        if restart && self.get_state().is_running() {
            info!("[BotService] Restart scheduled after config save");
            let restart_cb = self.restart_callback.clone();
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                let cb = restart_cb.lock();
                if let Some(ref callback) = *cb {
                    match callback() {
                        Ok(()) => info!("[BotService] Post-save restart completed"),
                        Err(e) => error!("[BotService] Post-save restart failed: {}", e),
                    }
                } else {
                    warn!("[BotService] No restart callback set; skipping post-save restart");
                }
            });
        }

        Ok(())
    }

    /// Save the configuration and trigger an async restart with 100ms delay.
    ///
    /// Convenience method that calls `save_config(config_json, true)`.
    /// Mirrors Go's `SaveConfig(cfg, true)` pattern where the restart flag
    /// is always set. The restart happens asynchronously in a background
    /// task after a 100ms delay, matching Go's `go func()` + `time.Sleep(100ms)`.
    pub fn save_config_and_restart(
        &self,
        config_json: &serde_json::Value,
    ) -> nemesis_types::error::Result<()> {
        self.save_config(config_json, true)
    }

    // -----------------------------------------------------------------------
    // Internal lifecycle phases
    // -----------------------------------------------------------------------

    /// Load configuration from disk.
    ///
    /// Reads the config.json file and populates the internal state with
    /// the parsed configuration. The workspace path is derived from the
    /// config's `workspace` field, falling back to the directory containing
    /// the config file.
    fn load_config(&self) -> Result<(), String> {
        info!(
            "[BotService] Loading config from {:?}",
            self.config.config_path
        );

        // Check config file exists
        if !self.config.config_path.exists() {
            return Err(format!(
                "config file not found: {:?}",
                self.config.config_path
            ));
        }

        // Read and parse the config file
        let config_content = nemesis_utils::fsutil::read_config_string(&self.config.config_path)
            .map_err(|e| format!("failed to read config file: {}", e))?;

        let config_file: ConfigFile = serde_json::from_str(&config_content)
            .map_err(|e| format!("failed to parse config file: {}", e))?;

        // Resolve workspace path
        let workspace = if let Some(ref ws) = config_file.workspace {
            PathBuf::from(ws)
        } else if !self.config.workspace.as_os_str().is_empty() {
            self.config.workspace.clone()
        } else {
            // Default: parent directory of config file
            self.config
                .config_path
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(|| PathBuf::from("."))
        };

        info!("[BotService] Config loaded, workspace={:?}", workspace);

        // Update config flags from the loaded file
        {
            let mut inner = self.inner.write();
            inner.config_loaded = true;
            inner.config_file = Some(config_file);
            inner.resolved_workspace = workspace;
        }

        // Update the service config flags based on loaded config
        {
            let inner = self.inner.read();
            if let Some(ref cf) = inner.config_file {
                // These are already set by the caller in most cases,
                // but we update them if the config file says otherwise
                let _ = (
                    cf.security.enabled,
                    cf.forge.enabled,
                    cf.memory.enabled,
                    cf.workflow.enabled,
                );
            }
        }

        Ok(())
    }

    /// Validate the loaded configuration.
    ///
    /// Checks that:
    /// - Configuration has been loaded
    /// - At least one model is configured
    /// - At least one model has a valid API key
    fn validate_config(&self) -> Result<(), String> {
        let inner = self.inner.read();
        if !inner.config_loaded {
            return Err("config not loaded".to_string());
        }

        let config_file = inner
            .config_file
            .as_ref()
            .ok_or_else(|| "config file not parsed".to_string())?;

        // Check if at least one model is configured
        if config_file.models.is_empty() {
            return Err("no models configured".to_string());
        }

        // Check if at least one model has a valid API key
        let has_valid_model = config_file.models.iter().any(|m| !m.api_key.is_empty());

        if !has_valid_model {
            return Err("no model with valid API key found".to_string());
        }

        drop(inner);

        info!("[BotService] Configuration validated");
        Ok(())
    }

    /// Initialize all components.
    ///
    /// Uses the 4-phase initialization pattern from the Go code:
    /// - (sequential): Core components with inter-dependencies
    ///   (provider, message bus, agent loop, channel manager).
    /// - (parallel): Independent services (cron, heartbeat, state,
    ///   health server).
    /// - (sequential): Wire up service dependencies (cron tool,
    ///   heartbeat handler, device service).
    /// - (conditional): Forge, Observer, Memory, LearningEngine.
    ///
    /// In this Rust implementation, the concrete service creation is delegated
    /// to the application wiring layer via dependency injection. The init
    /// phase tracks which components are enabled and validates that required
    /// services have been injected before starting.
    fn init_components(&self) -> Result<(), String> {
        let mut enabled = self.enabled.write();

        // Clone the config file data so we can release the lock before proceeding.
        let config_file_data = {
            let inner = self.inner.read();
            inner
                .config_file
                .clone()
                .ok_or_else(|| "config file not loaded".to_string())?
        };

        let _workspace = self.inner.read().resolved_workspace.clone();

        // ---: Sequential core setup ---
        // These components have inter-dependencies and must be created in order.
        // In the Go code: provider -> msgBus -> agentLoop + channelMgr (parallel)
        // -> wire agent <-> channelMgr.
        //
        // Here we track which components should be enabled. The actual wiring
        // happens at the application layer via inject_* methods.

        // Core components are always required
        enabled.enable(Component::Bus);
        info!(
            "[BotService] Component initialized: {}",
            Component::Bus.label()
        );

        enabled.enable(Component::Agent);
        info!(
            "[BotService] Component initialized: {}",
            Component::Agent.label()
        );

        enabled.enable(Component::Channels);
        info!(
            "[BotService] Component initialized: {}",
            Component::Channels.label()
        );

        // ---: Parallel independent service creation ---
        // In Go, these run in parallel using errgroup. In Rust, the application
        // layer creates them using the parallel_init utilities. Here we just
        // track which ones should be enabled.

        // Cron service (always enabled)
        enabled.enable(Component::Cron);
        info!(
            "[BotService] Component initialized: {}",
            Component::Cron.label()
        );

        // Heartbeat service (check config)
        if config_file_data.heartbeat.enabled {
            enabled.enable(Component::Heartbeat);
            info!(
                "[BotService] Component initialized: {}",
                Component::Heartbeat.label()
            );
        }

        // Health server (always enabled)
        enabled.enable(Component::Health);
        info!(
            "[BotService] Component initialized: {}",
            Component::Health.label()
        );

        // Devices (check config)
        if config_file_data.devices.enabled {
            enabled.enable(Component::Devices);
            info!(
                "[BotService] Component initialized: {}",
                Component::Devices.label()
            );
        }

        // Skills (always enabled)
        enabled.enable(Component::Skills);
        info!(
            "[BotService] Component initialized: {}",
            Component::Skills.label()
        );

        // ---: Wire up service dependencies (sequential) ---
        // These steps depend on the services created in.
        // The actual wiring happens at the application layer.

        // Security (config-driven；off 档批 2026-12-02：raw resolver 单点
        // ——level=off 恒关，组件状态诚实显示关；typed enabled 缺省 true
        // 会假绿，弃用旧 `config 结构 || 文件重读` OR 形态)
        // BUG-20261221-028：read_config_string 剥 BOM（裸读时记事本 BOM →
        // None → 显式 security.enabled 被无视，resolver 落默认值）。
        let security_raw: Option<serde_json::Value> = read_security_raw(&self.config.config_path);
        if nemesis_config::resolve_security_enabled_raw(security_raw.as_ref()) {
            enabled.enable(Component::Security);
            info!(
                "[BotService] Component initialized: {}",
                Component::Security.label()
            );
        }

        // Workflow (config-driven)
        if self.config.workflow_enabled || config_file_data.workflow.enabled {
            enabled.enable(Component::Workflow);
            info!(
                "[BotService] Component initialized: {}",
                Component::Workflow.label()
            );
        }

        // ---: Forge and Observer setup ---
        // These depend on agentLoop + provider being available.

        // Forge self-learning module
        if self.config.forge_enabled || config_file_data.forge.enabled {
            enabled.enable(Component::Forge);
            info!(
                "[BotService] Component initialized: {}",
                Component::Forge.label()
            );
        }

        // Cluster (config-driven)
        if self.config.cluster_enabled {
            enabled.enable(Component::Cluster);
            info!(
                "[BotService] Component initialized: {}",
                Component::Cluster.label()
            );
        }

        // Memory subsystem (config-driven)
        if self.config.memory_enabled || config_file_data.memory.enabled {
            enabled.enable(Component::Memory);
            info!(
                "[BotService] Component initialized: {}",
                Component::Memory.label()
            );
        }

        // Observer (enabled if any observers will be registered)
        enabled.enable(Component::Observer);
        info!(
            "[BotService] Component initialized: {}",
            Component::Observer.label()
        );

        info!("[BotService] Components initialized");
        Ok(())
    }

    /// Start all initialized services in dependency order.
    ///
    /// The start order mirrors the Go code:
    /// 1. Heartbeat service
    /// 2. Device service
    /// 3. Channel manager (StartAll)
    /// 4. Health server (in background)
    /// 5. Agent loop (in background)
    /// 6. Cron service
    /// 7. Forge service
    ///
    /// Each service is started via its `LifecycleService::start()` method.
    /// Services that are not injected (None) are skipped gracefully.
    fn start_services(&self) -> Result<(), String> {
        info!("[BotService] Starting all services...");
        let services = self.services.read();

        // 1. Start heartbeat service
        if let Some(ref heartbeat) = services.heartbeat {
            heartbeat
                .start()
                .map_err(|e| format!("failed to start heartbeat service: {}", e))?;
            info!("[BotService] Heartbeat service started");
        }

        // 2. Start device service
        if let Some(ref devices) = services.devices {
            devices
                .start()
                .map_err(|e| format!("failed to start device service: {}", e))?;
            info!("[BotService] Device service started");
        }

        // 3. Start channel manager
        if let Some(ref channels) = services.channels {
            channels
                .start()
                .map_err(|e| format!("failed to start channel manager: {}", e))?;

            let enabled_channels = channels.enabled_channels();
            if !enabled_channels.is_empty() {
                info!("[BotService] Channels enabled: {:?}", enabled_channels);
            }
        }

        // 4. Start health server (in background)
        if let Some(ref health) = services.health {
            // Health server runs in the background. We clone the Arc to move
            // into the spawned task.
            let health_clone = health.clone();
            tokio::spawn(async move {
                if let Err(e) = health_clone.start() {
                    error!("[BotService] Health server error: {}", e);
                }
            });
            info!(
                "[BotService] Health server started on {}:{}",
                self.config.gateway_host, self.config.gateway_port
            );
        }

        // 5. Start agent loop (in background)
        if let Some(ref agent) = services.agent {
            let agent_clone = agent.clone();
            let cancel_rx = self.cancel_tx.lock().as_ref().map(|tx| tx.subscribe());
            tokio::spawn(async move {
                if let Err(e) = agent_clone.start() {
                    error!("[BotService] Agent loop error: {}", e);
                }
                // Keep running until cancelled
                if let Some(mut rx) = cancel_rx {
                    let _ = rx.recv().await;
                } else {
                    // No cancel channel, run until dropped
                    std::future::pending::<()>().await;
                }
            });
            info!("[BotService] Agent loop started");
        }

        // 6. Start cron service
        if let Some(ref cron) = services.cron {
            match cron.start() {
                Ok(()) => {
                    info!("[BotService] Cron service started");
                }
                Err(e) => {
                    warn!("[BotService] Cron service start failed: {}", e);
                    // Non-fatal: cron failure should not prevent bot from starting
                }
            }
        }

        // 7. Start Forge self-learning module
        if let Some(ref forge) = services.forge {
            forge
                .start()
                .map_err(|e| format!("failed to start forge service: {}", e))?;
            info!("[BotService] Forge service started");
        }

        info!("[BotService] All services started");
        Ok(())
    }

    /// Stop all services in reverse order of initialization.
    ///
    /// Mirrors the Go `stopAll()` method. Each service is stopped via its
    /// `LifecycleService::stop()` method or its specific shutdown method
    /// (e.g., `MemoryService::close()`).
    ///
    /// Stop order (reverse of start):
    /// 1. Forge service
    /// 2. Cron service
    /// 3. Health server
    /// 4. Device service
    /// 5. Heartbeat service
    /// 6. Channel manager
    /// 7. Agent loop
    /// 8. Memory manager (close, not stop)
    fn stop_all(&self) {
        info!("[BotService] Stopping all services (reverse order)...");

        let mut services = self.services.write();

        // Stop in reverse order of start
        // 1. Forge
        if let Some(ref forge) = services.forge {
            if let Err(e) = forge.stop() {
                warn!("[BotService] Error stopping forge service: {}", e);
            } else {
                info!("[BotService] Forge service stopped");
            }
        }

        // 2. Cron
        if let Some(ref cron) = services.cron {
            if let Err(e) = cron.stop() {
                warn!("[BotService] Error stopping cron service: {}", e);
            } else {
                info!("[BotService] Cron service stopped");
            }
        }

        // 3. Health server
        if let Some(ref health) = services.health {
            if let Err(e) = health.stop() {
                warn!("[BotService] Error stopping health server: {}", e);
            } else {
                info!("[BotService] Health server stopped");
            }
        }

        // 4. Device service
        if let Some(ref devices) = services.devices {
            if let Err(e) = devices.stop() {
                warn!("[BotService] Error stopping device service: {}", e);
            } else {
                info!("[BotService] Device service stopped");
            }
        }

        // 5. Heartbeat service
        if let Some(ref heartbeat) = services.heartbeat {
            if let Err(e) = heartbeat.stop() {
                warn!("[BotService] Error stopping heartbeat service: {}", e);
            } else {
                info!("[BotService] Heartbeat service stopped");
            }
        }

        // 6. Channel manager
        if let Some(ref channels) = services.channels {
            if let Err(e) = channels.stop() {
                warn!("[BotService] Error stopping channel manager: {}", e);
            } else {
                info!("[BotService] Channel manager stopped");
            }
        }

        // 7. Agent loop
        if let Some(ref agent) = services.agent {
            if let Err(e) = agent.stop() {
                warn!("[BotService] Error stopping agent loop: {}", e);
            } else {
                info!("[BotService] Agent loop stopped");
            }
        }

        // 8. Memory manager (close, not stop)
        if let Some(ref memory) = services.memory {
            memory.close();
            info!("[BotService] Memory manager closed");
        }

        // Drop all service references
        services.forge = None;
        services.memory = None;
        services.heartbeat = None;
        services.devices = None;
        services.health = None;
        services.channels = None;
        services.agent = None;
        services.cron = None;
        services.security = None;
        services.workflow = None;
        services.skills = None;
        services.observer = None;

        drop(services);

        // Mark all components as disabled
        let mut enabled = self.enabled.write();
        enabled.disable_all();

        info!("[BotService] All services stopped");
    }

    /// Set state and record error.
    fn set_state_with_error(&self, state: BotState, err: &str) {
        let mut inner = self.inner.write();
        inner.state = state;
        inner.last_error = Some(err.to_string());
        error!(
            "[BotService] Bot service error, state={}, error={}",
            state, err
        );
    }
}

/// 读 config.json 原始 JSON 供安全组件门裁决（read_config_string 剥 BOM；
/// 坏文件 = None）。BUG-20261221-028：裸读时记事本 BOM → None → 显式
/// `security.enabled` 被无视，resolver 落默认值。
fn read_security_raw(config_path: &std::path::Path) -> Option<serde_json::Value> {
    let raw = nemesis_utils::fsutil::read_config_string(config_path).ok()?;
    serde_json::from_str(&raw).ok()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;
