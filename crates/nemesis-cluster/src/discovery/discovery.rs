//! Discovery service - UDP broadcast peer discovery.
//!
//! Broadcasts periodic announce messages and listens for announce/bye
//! messages from other nodes. Uses `UdpListener` for actual UDP I/O and
//! optional AES-256-GCM encryption for secure LAN discovery.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::discovery::crypto::derive_key;
use crate::discovery::listener::{UdpListener, get_all_local_ips};
use crate::discovery::message::DiscoveryMessage;
use crate::registry::PeerRegistry;

/// Default multicast port for cluster discovery.
pub const DEFAULT_PORT: u16 = 11949;
/// Default broadcast interval.
pub const DEFAULT_INTERVAL_SECS: u64 = 30;

// ---------------------------------------------------------------------------
// ClusterCallbacks - trait for cluster integration
// ---------------------------------------------------------------------------

/// Callbacks the discovery service uses to interact with the cluster.
///
/// Mirrors Go's `ClusterCallbacks` interface. The cluster implementation
/// provides this trait object so the discovery service can report found /
/// departed nodes and access local node information.
pub trait ClusterCallbacks: Send + Sync {
    /// Get the local node ID.
    fn node_id(&self) -> String;
    /// Get the human-readable node name (e.g. "Node-A").
    fn name(&self) -> String;
    /// Get the RPC bind address (e.g. `"0.0.0.0:9000"`).
    fn address(&self) -> String;
    /// Get the RPC port number.
    fn rpc_port(&self) -> u16;
    /// Get all local IP addresses suitable for inclusion in announce messages.
    fn all_local_ips(&self) -> Vec<String>;
    /// Get the cluster role string (e.g. `"worker"`, `"manager"`).
    fn role(&self) -> String;
    /// Get the business category.
    fn category(&self) -> String;
    /// Get custom tags.
    fn tags(&self) -> Vec<String>;
    /// Get the dynamic capabilities (tool names from the AgentLoop).
    fn capabilities(&self) -> Vec<String>;
    /// Get the node type: "agent" (with LLM) or "node" (lightweight).
    fn node_type(&self) -> String {
        "agent".into()
    }
    /// 自报职能清单（集群专业职能框架；`family[:spec]` slug，announce
    /// 携带）。默认空 = 未宣告。
    fn professions(&self) -> Vec<String> {
        Vec::new()
    }
    /// 节点档位（role_tier 口径：mini/normal/big）。默认 `None` = 未宣告
    /// （matcher tier 闸 fail-open）。
    fn tier(&self) -> Option<String> {
        None
    }
    /// 自报运行时后端形态（如 `process` / `vm`，announce
    /// 携带）。默认 `None` = 未宣告（执行体能力未装配时不宣告，不猜）。
    fn runtime_backend(&self) -> Option<String> {
        None
    }
    /// 自报 agent 实体清单（announce 携带）。实现应每次
    /// 现读实体注册表（fresh read），不做启动期快照——运行期增删 agent
    /// 无需回写即随下一个 announce 传播。默认空 = 未宣告。
    fn agent_roster(&self) -> Vec<crate::types::AgentAnnouncement> {
        Vec::new()
    }
    /// 自报 iroh 漫游身份 hex（跨网 P2P 叠加层；announce 携带，对端
    /// 据此把 `iroh:<hex>` 追加进拨号候选池）。默认 `None` = 未启用漫游
    /// 叠加层（announce 不带字段，wire 兼容）。
    fn roaming_id(&self) -> Option<String> {
        None
    }
    /// 自报跨网叠加层**完整拨号地址**（自建中继形态；形如
    /// `iroh:<hex>@<relay_url>`，announce `addresses` 携带）。自建中继
    /// 端点走 Minimal 预设——零发现层，裸 node_id 无解析路径（实测钉死：
    /// `bare_node_id_dial_fails_on_self_relay_minimal_base`），对端必须拿
    /// 到完整形态才能 bridge 解析 → `with_relay_url`。默认空 = 未使用
    /// 自建中继（裸 `iroh:<hex>` 候选经 `iroh_id` 字段照常携带，发现
    /// 层解析）。
    fn roaming_overlay_addresses(&self) -> Vec<String> {
        Vec::new()
    }
    /// 自报构建号（git 短 hash；运行时硬化批，announce 携带）。默认
    /// 空 = 未宣告。对端据此在注册表/Dashboard 展示构建偏斜。
    fn build_hash(&self) -> String {
        String::new()
    }
    /// 自报 mandate 签名公钥（a；P-256 SEC1 hex 66/130，
    /// announce 携带，对端 TOFU 首见钉存）。默认 `None` = 未宣告（静态
    /// config 未声明 / -b 运行时 key 源未装配——announce 不带字段，
    /// wire 兼容）。
    fn mandate_pubkey(&self) -> Option<String> {
        None
    }
    /// 自报安全基线档位（#2 档位基线：basic/standard/strict/off，announce
    /// 携带）。默认 `None` = 未宣告（peers.toml `[node].security_level`
    /// 未声明——手工声明不从 config.json 自动推导，同 tier 先例）。
    fn security_level(&self) -> Option<String> {
        None
    }
    /// Handle a newly discovered or updated node.
    /// Returns `true` if the peer was added or its content actually changed.
    fn handle_discovered_node(
        &self,
        node_id: &str,
        name: &str,
        addresses: &[String],
        rpc_port: u16,
        role: &str,
        category: &str,
        tags: &[String],
        capabilities: &[String],
        node_type: &str,
    ) -> bool;
    /// 扩展形态 [`Self::handle_discovered_node`]：带对端自报职能、档位、
    /// agent 清单、运行时后端形态与 iroh 漫游身份（profession framework、
    /// agent roster、漫游叠加层）。默认实现
    /// 丢弃扩展信息、委托旧形态——不关心的实现零改动对齐旧行为；生产
    /// UDP 发现路径（announce 接收）走本方法。
    ///
    /// `iroh_id`：对端自报 iroh 漫游身份 hex（非法值实现侧忽略）。
    /// `runtime_backend`：对端自报运行时后端形态（如 `process`/`vm`；
    /// 缺省 None = 未宣告，仅宣告面不设 matcher 闸）。
    /// `mandate_pubkey`：对端自报 mandate 签名公钥（缺省 None =
    /// 未宣告，TOFU 钉存由实现侧在簿激活前提下执行）。
    /// `security_level`：对端自报安全基线档位（#2 档位基线；
    /// 缺省 None = 未宣告，仅宣告面——拓扑安全画像，不设消费闸）。
    /// `source_addr`：源地址收割——announce UDP 包的源 IP（发现层亲眼
    /// 可见的可达性证据），最低优先级拨号候选；非 UDP 路径传 `None`。
    fn handle_discovered_node_ex(
        &self,
        node_id: &str,
        name: &str,
        addresses: &[String],
        rpc_port: u16,
        role: &str,
        category: &str,
        tags: &[String],
        capabilities: &[String],
        node_type: &str,
        professions: &[String],
        tier: Option<&str>,
        agents: &[crate::types::AgentAnnouncement],
        iroh_id: Option<&str>,
        runtime_backend: Option<&str>,
        mandate_pubkey: Option<&str>,
        security_level: Option<&str>,
        source_addr: Option<&str>,
        build: &str,
    ) -> bool {
        let _ = (
            professions,
            tier,
            agents,
            iroh_id,
            runtime_backend,
            mandate_pubkey,
            security_level,
            source_addr,
            build,
        );
        self.handle_discovered_node(
            node_id,
            name,
            addresses,
            rpc_port,
            role,
            category,
            tags,
            capabilities,
            node_type,
        )
    }
    /// Handle a node going offline.
    fn handle_node_offline(&self, node_id: &str, reason: &str);
    /// Persist the current peer list to disk.
    fn sync_to_disk(&self) -> Result<(), String>;
    /// Known peer UDP endpoints (`host:port`) for directed announce delivery.
    ///
    /// 子网广播的目标端口是发送者自己的监听端口（`UdpListener::broadcast` /
    /// `send_announce_with`），UDP 端口与自身不同的 peer（同机多实例、自定义
    /// 端口节点）永远收不到广播——真机三节点 tcpdump 实证跨机器同样失聪，
    /// 发现层静默降级为静态 peers + RPC 探针（身份编辑传播 / announce 回线
    /// 恢复 / bye 离线通知全部失效）。实现对异端口 peer 逐个单播补发。
    /// 缺省空 = 纯广播（行为同旧版）。
    fn peer_udp_endpoints(&self) -> Vec<String> {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// NullCallbacks - default no-op implementation for testing
// ---------------------------------------------------------------------------

/// No-op callback implementation for tests or standalone operation.
#[allow(dead_code)]
pub struct NullCallbacks {
    node_id: String,
    address: String,
    rpc_port: u16,
    role: String,
    category: String,
}

impl NullCallbacks {
    #[allow(dead_code)]
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            address: "0.0.0.0:9000".into(),
            rpc_port: 9000,
            role: "worker".into(),
            category: "development".into(),
        }
    }
}

impl ClusterCallbacks for NullCallbacks {
    fn node_id(&self) -> String {
        self.node_id.clone()
    }
    fn name(&self) -> String {
        self.node_id.clone()
    }
    fn address(&self) -> String {
        self.address.clone()
    }
    fn rpc_port(&self) -> u16 {
        self.rpc_port
    }
    fn all_local_ips(&self) -> Vec<String> {
        get_all_local_ips()
    }
    fn role(&self) -> String {
        self.role.clone()
    }
    fn category(&self) -> String {
        self.category.clone()
    }
    fn tags(&self) -> Vec<String> {
        Vec::new()
    }
    fn capabilities(&self) -> Vec<String> {
        Vec::new()
    }
    fn node_type(&self) -> String {
        "node".into()
    }
    fn handle_discovered_node(
        &self,
        _node_id: &str,
        _name: &str,
        _addresses: &[String],
        _rpc_port: u16,
        _role: &str,
        _category: &str,
        _tags: &[String],
        _capabilities: &[String],
        _node_type: &str,
    ) -> bool {
        false
    }
    fn handle_node_offline(&self, _node_id: &str, _reason: &str) {}
    fn sync_to_disk(&self) -> Result<(), String> {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// RegistryCallbacks - callbacks backed by PeerRegistry
// ---------------------------------------------------------------------------

/// Cluster callbacks backed by a `PeerRegistry`. Used by the higher-level
/// cluster module to bridge discovery into the peer registry.
pub struct RegistryCallbacks {
    node_id: String,
    address: String,
    rpc_port: u16,
    role: String,
    category: String,
    registry: PeerRegistry,
    /// Optional path for persisting discovered peers to `state.toml`.
    state_path: Option<std::path::PathBuf>,
}

impl RegistryCallbacks {
    pub fn new(
        node_id: impl Into<String>,
        address: impl Into<String>,
        rpc_port: u16,
        role: impl Into<String>,
        category: impl Into<String>,
        registry: PeerRegistry,
    ) -> Self {
        Self {
            node_id: node_id.into(),
            address: address.into(),
            rpc_port,
            role: role.into(),
            category: category.into(),
            registry,
            state_path: None,
        }
    }

    /// Create with a state file path for persisting discovered peers.
    #[allow(dead_code)]
    pub fn with_state_path(
        node_id: impl Into<String>,
        address: impl Into<String>,
        rpc_port: u16,
        role: impl Into<String>,
        category: impl Into<String>,
        registry: PeerRegistry,
        state_path: impl Into<std::path::PathBuf>,
    ) -> Self {
        Self {
            node_id: node_id.into(),
            address: address.into(),
            rpc_port,
            role: role.into(),
            category: category.into(),
            registry,
            state_path: Some(state_path.into()),
        }
    }
}

impl ClusterCallbacks for RegistryCallbacks {
    fn node_id(&self) -> String {
        self.node_id.clone()
    }
    fn name(&self) -> String {
        self.node_id.clone()
    }
    fn address(&self) -> String {
        self.address.clone()
    }
    fn rpc_port(&self) -> u16 {
        self.rpc_port
    }
    fn all_local_ips(&self) -> Vec<String> {
        get_all_local_ips()
    }
    fn role(&self) -> String {
        self.role.clone()
    }
    fn category(&self) -> String {
        self.category.clone()
    }
    fn tags(&self) -> Vec<String> {
        Vec::new()
    }
    fn capabilities(&self) -> Vec<String> {
        Vec::new()
    }

    fn handle_discovered_node(
        &self,
        node_id: &str,
        name: &str,
        addresses: &[String],
        rpc_port: u16,
        role: &str,
        category: &str,
        tags: &[String],
        capabilities: &[String],
        node_type: &str,
    ) -> bool {
        // Preserve all discovered addresses (not just the first) for
        // multi-address failover, matching Go's behavior.
        let primary_address = addresses.first().cloned().unwrap_or_default();
        use nemesis_types::cluster::{NodeInfo, NodeRole};
        let node_role = NodeRole::from_role_str(role);
        let info = crate::types::ExtendedNodeInfo {
            base: NodeInfo {
                id: node_id.to_string(),
                name: name.to_string(),
                role: node_role,
                address: format!("{}:{}", primary_address, rpc_port),
                category: category.to_string(),
                last_seen: chrono::Local::now().to_rfc3339(),
            },
            status: crate::types::NodeStatus::Online,
            capabilities: capabilities.to_vec(),
            tags: tags.to_vec(),
            addresses: addresses.to_vec(),
            professions: Vec::new(),
            tier: None,
            agents: Vec::new(),
            // 旧 9 参回调无 runtime_backend 入参 → None = 未宣告（诚实，
            // 不猜；ex 版回调才携带）。
            runtime_backend: None,
            // 旧形态 adapter（不 override ex）：security_level 未携带，
            // None = 未宣告。
            security_level: None,
            // 旧形态 adapter（不 override ex）：build 未携带，空 = 未宣告。
            build: String::new(),
            node_type: node_type.to_string(),
        };
        self.registry.upsert_if_changed(info)
    }

    fn handle_node_offline(&self, node_id: &str, _reason: &str) {
        self.registry.remove(node_id);
    }

    fn sync_to_disk(&self) -> Result<(), String> {
        let state_path = match &self.state_path {
            Some(p) => p,
            None => return Ok(()), // No state path configured, skip persistence
        };

        let peers = self.registry.list_peers();
        let discovered: Vec<crate::cluster_config::PeerConfig> = peers
            .iter()
            .filter(|p| p.base.id != self.node_id)
            .map(|node| node.to_peer_config())
            .collect();

        let state = crate::cluster_config::DynamicState {
            discovered,
            last_sync: chrono::Local::now().to_rfc3339(),
        };

        crate::cluster_config::save_dynamic_state(state_path, &state)
            .map_err(|e| format!("failed to save state: {}", e))
    }
}

// ---------------------------------------------------------------------------
// DiscoveryConfig
// ---------------------------------------------------------------------------

/// Configuration for the discovery service.
#[derive(Debug, Clone)]
pub struct DiscoveryConfig {
    /// UDP port for discovery broadcasts.
    pub port: u16,
    /// How often to send announce messages.
    pub interval: Duration,
    /// Shared secret for message authentication (empty = no auth).
    pub secret: String,
    /// announce 过期阈值（秒）。超过该时长的入站消息被丢弃（限频 WARN），
    /// ≤0 = 关闭过期丢弃。默认 [`super::message::DEFAULT_EXPIRY_THRESHOLD_SECS`]。
    pub announce_expiry_secs: i64,
    /// AES encryption key derived from the auth token, if any.
    enc_key: Option<[u8; 32]>,
}

impl DiscoveryConfig {
    /// Create a config with an encryption key derived from the given token.
    ///
    /// # 开关语义矩阵
    ///
    /// | `cluster.enabled` | token | 行为 |
    /// |---|---|---|
    /// | true | 非空 | AES-256-GCM 加密广播（主路径）；token 失配的入站帧静默丢弃并计入来源账本（见 [`super::DecryptDropSummary`]） |
    /// | true | 空 | **明文广播运行**（向后兼容行为）：announce 可被局域网内任意主机侦听/伪造，`Cluster::start_discovery` 启动时一次性 WARN 声明 |
    /// | true | 引用解析失败 | **fail-closed 不启动**（拒绝无加密运行，见 `Cluster::start_discovery`） |
    /// | false | 任意 | discovery 不启动 |
    pub fn with_encryption(port: u16, interval: Duration, token: &str) -> Self {
        let enc_key = if token.is_empty() {
            None
        } else {
            Some(derive_key(token))
        };
        Self {
            port,
            interval,
            secret: token.to_string(),
            announce_expiry_secs: super::message::DEFAULT_EXPIRY_THRESHOLD_SECS,
            enc_key,
        }
    }

    /// Get the encryption key, if any.
    pub fn enc_key(&self) -> Option<[u8; 32]> {
        self.enc_key
    }
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            interval: Duration::from_secs(DEFAULT_INTERVAL_SECS),
            secret: String::new(),
            announce_expiry_secs: super::message::DEFAULT_EXPIRY_THRESHOLD_SECS,
            enc_key: None,
        }
    }
}

// ---------------------------------------------------------------------------
// AnnounceWarnGate - rate-limited WARN logging
// ---------------------------------------------------------------------------

/// 时钟漂移预警阈值（秒）。入站 announce 的 timestamp 与本地时钟偏差超过
/// 该值时限频 WARN —— 漂移过大会让 announce 过期判断失真。
pub const DRIFT_WARN_THRESHOLD_SECS: i64 = 60;

/// 本地时钟与对端时间戳的漂移秒数。对端 `timestamp` 走 wire serde 直解
///（`i64` 无界），裸 `(local - peer).abs()` 在 peer ≈ `i64::MIN` 时减法
/// 溢出（debug panic 打死 UDP 监听/健康探测任务；release 回绕让 abs 再
/// 翻车）。`i64::abs_diff` 在 u64 域全值域无溢出——比较侧
/// `> DRIFT_WARN_THRESHOLD_SECS as u64` 收窄安全（阈值恒为小正数）。
pub fn drift_secs(local_ts: i64, peer_ts: i64) -> u64 {
    local_ts.abs_diff(peer_ts)
}

/// WARN 限频闸门：同一 key（node_id）在一个 cooldown 窗口内只放行一条
/// WARN 日志，防止广播风暴或持续漂移刷屏日志。
///
/// 内部 `Mutex` 保证 `admit(&self)` 可在 `Fn` 消息回调里直接调用。
///
/// 键空间有界（BUG-20261212-075）：node_id 攻击者可控（明文模式无
/// token 校验，`config.cluster.json` 出厂 `token: ""`），过期/漂移丢弃
/// 路径对每包都 `admit(node_id)`——旧实现 HashMap 永不淘汰，随机
/// node_id 按 UDP 包速率无界增长（长期运行内存耗尽；合法场景慢性积累
/// 于节点频繁重装换 id）。现 admit 在达上限时先清扫 cooldown 已过期
/// 条目（它们下次本就会重新放行，清扫零语义损失），仍满则逐出任一
/// 条目兜底——被逐条目的后果只是同 key 下一条多一条 WARN（本闸本职是
/// 日志卫生，不是正确性），有界可接受。
pub struct AnnounceWarnGate {
    last: std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    cooldown: Duration,
}

impl AnnounceWarnGate {
    /// 键上限：超过即触发过期清扫 + 兜底逐出。4096 ≈ 数百 KB 内存帽，
    /// 远超合法集群规模（多节点 × 换 id 频率）。
    const CAP: usize = 4096;

    /// 10 分钟 cooldown（默认）。
    pub fn new() -> Self {
        Self::with_cooldown(Duration::from_secs(600))
    }

    /// 自定义 cooldown 窗口。
    pub fn with_cooldown(cooldown: Duration) -> Self {
        Self {
            last: std::sync::Mutex::new(std::collections::HashMap::new()),
            cooldown,
        }
    }

    /// 放行判定：key 首次出现或距上次放行已超过 cooldown 时返回 `true`
    /// （并记录本次放行时间），否则返回 `false`。
    pub fn admit(&self, key: &str) -> bool {
        let mut last = self.last.lock().unwrap_or_else(|p| p.into_inner());
        let now = std::time::Instant::now();
        // 键空间帽（BUG-20261212-075）：先扫过期（cooldown 已过 = 本就
        // 会重新放行的死条目），仍满则逐出任一条兜底。
        if last.len() >= Self::CAP {
            last.retain(|_, t| now.duration_since(*t) < self.cooldown);
            if last.len() >= Self::CAP
                && let Some(k) = last.keys().next().cloned()
            {
                last.remove(&k);
            }
        }
        match last.get(key) {
            Some(t) if now.duration_since(*t) < self.cooldown => false,
            _ => {
                last.insert(key.to_string(), now);
                true
            }
        }
    }

    /// 当前键数（测试缝：断言有界性用）。
    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.last.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    /// 键集是否为空（clippy len_without_is_empty 伴生；测试缝同源）。
    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Default for AnnounceWarnGate {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// DiscoveryError
// ---------------------------------------------------------------------------

/// Errors from the discovery service.
#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
    #[error("already running")]
    AlreadyRunning,
    #[error("not running")]
    NotRunning,
}

// ---------------------------------------------------------------------------
// DiscoveryService - full async discovery with broadcast loop
// ---------------------------------------------------------------------------

/// Discovery service with UDP broadcast and periodic announce loop.
///
/// Mirrors Go's `Discovery` struct:
/// - Binds a `UdpListener` for receiving/sending UDP packets
/// - Periodically broadcasts announce messages
/// - Handles incoming announce/bye messages via `ClusterCallbacks`
/// - Sends a bye message on graceful shutdown
pub struct DiscoveryService {
    cluster: Arc<dyn ClusterCallbacks>,
    listener: UdpListener,
    config: DiscoveryConfig,
    running: Arc<AtomicBool>,
    /// 广播间隔秒数（共享原子，②：广播线程每秒 tick 重读——旧实现
    /// spawn 时按值捕获，set_broadcast_interval 运行中改了不生效）。
    /// 亚秒粒度不生效（线程 1s tick，既有语义如此，下限 1s）。
    broadcast_interval_secs: Arc<AtomicU64>,
    broadcast_thread: std::sync::Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl DiscoveryService {
    /// Create a new discovery service.
    ///
    /// The `cluster` argument provides callbacks for accessing local node
    /// info and reporting discovered/offline nodes.
    pub fn new(
        cluster: Arc<dyn ClusterCallbacks>,
        config: DiscoveryConfig,
    ) -> Result<Self, DiscoveryError> {
        let listener = UdpListener::new(config.port, config.enc_key())?;
        Ok(Self {
            cluster,
            listener,
            broadcast_interval_secs: Arc::new(AtomicU64::new(config.interval.as_secs().max(1))),
            config,
            running: Arc::new(AtomicBool::new(false)),
            broadcast_thread: std::sync::Mutex::new(None),
        })
    }

    /// Create a simple discovery service backed by a `PeerRegistry`.
    ///
    /// Convenience constructor for the common case where discovery updates
    /// should go directly into a registry.
    pub fn with_registry(
        node_id: impl Into<String>,
        rpc_port: u16,
        registry: PeerRegistry,
        config: DiscoveryConfig,
    ) -> Result<Self, DiscoveryError> {
        let callbacks = Arc::new(RegistryCallbacks::new(
            node_id,
            "0.0.0.0:9000",
            rpc_port,
            "worker",
            "development",
            registry,
        ));
        Self::new(callbacks, config)
    }

    /// Start the discovery service.
    ///
    /// Spawns the receive loop and broadcast loop. Returns an error if
    /// already running.
    pub fn start(&self) -> Result<(), DiscoveryError> {
        if self.running.load(Ordering::SeqCst) {
            return Err(DiscoveryError::AlreadyRunning);
        }
        self.running.store(true, Ordering::SeqCst);

        // Set message handler
        let cluster = Arc::clone(&self.cluster);
        // 可配置过期阈值 + WARN 限频闸门（过期丢弃 / 时钟漂移各一把）。
        let expiry_secs = self.config.announce_expiry_secs;
        let expiry_gate = AnnounceWarnGate::new();
        let drift_gate = AnnounceWarnGate::new();
        self.listener.set_message_handler(Box::new(move |msg, addr| {
            // Ignore messages from self
            if msg.node_id == cluster.node_id() {
                return;
            }

            // Ignore expired messages (阈值可配置，丢弃时限频 WARN。
            // 正常 LAN 环境不该出现——出现即说明对端时钟漂移大或网络异常积压)。
            if msg.is_expired_with_threshold(expiry_secs) {
                if expiry_gate.admit(&msg.node_id) {
                    tracing::warn!(
                        node_id = %msg.node_id,
                        age_secs = msg.age_secs(),
                        threshold_secs = expiry_secs,
                        "[Discovery] Dropping expired discovery message (peer clock skew or backlog?)"
                    );
                }
                return;
            }

            tracing::debug!(
                msg_type = %msg.msg_type,
                node_id = %msg.node_id,
                "[Discovery] Received discovery message"
            );

            match msg.msg_type {
                super::message::DiscoveryMessageType::Announce => {
                    // 时钟漂移预警 —— announce timestamp 与本地时钟偏差过大会
                    // 让过期判断失真，限频 WARN 提示对端校时。
                    let drift = drift_secs(chrono::Utc::now().timestamp(), msg.timestamp);
                    if drift > DRIFT_WARN_THRESHOLD_SECS as u64 && drift_gate.admit(&msg.node_id) {
                        tracing::warn!(
                            node_id = %msg.node_id,
                            drift_secs = drift,
                            threshold_secs = DRIFT_WARN_THRESHOLD_SECS,
                            "[Discovery] Announce timestamp drift detected (peer clock not synced?)"
                        );
                    }
                    // 源地址收割：包源 IP 入池作最低优先级拨号候选。
                    let source_ip = addr.ip().to_string();
                    let changed = cluster.handle_discovered_node_ex(
                        &msg.node_id,
                        &msg.name,
                        &msg.addresses,
                        msg.rpc_port,
                        &msg.role,
                        &msg.category,
                        &msg.tags,
                        &msg.capabilities,
                        &msg.node_type,
                        &msg.professions,
                        msg.tier.as_deref(),
                        &msg.agents,
                        msg.iroh_id.as_deref(),
                        msg.runtime_backend.as_deref(),
                        msg.mandate_pubkey.as_deref(),
                        msg.security_level.as_deref(),
                        Some(source_ip.as_str()),
                        &msg.build,
                    );
                    if changed {
                        tracing::info!(node_id = %msg.node_id, "[Discovery] Node info updated, syncing to disk");
                        if let Err(e) = cluster.sync_to_disk() {
                            tracing::error!(error = %e, "[Discovery] Failed to sync config");
                        }
                    } else {
                        tracing::trace!(node_id = %msg.node_id, "[Discovery] Node unchanged, health refreshed");
                    }
                }
                super::message::DiscoveryMessageType::Bye => {
                    cluster.handle_node_offline(&msg.node_id, "node shutdown");
                    tracing::info!(node_id = %msg.node_id, "[Discovery] Node marked offline (bye)");
                    if let Err(e) = cluster.sync_to_disk() {
                        tracing::error!(error = %e, "[Discovery] Failed to sync config");
                    }
                }
            }
        }));

        // Start listener
        self.listener.start()?;

        tracing::info!(port = %self.listener.port(), "[Discovery] Discovery started");

        // Send initial announce
        self.send_announce();

        // Start broadcast loop
        let running = Arc::clone(&self.running);
        let interval_secs = Arc::clone(&self.broadcast_interval_secs);
        let cluster = Arc::clone(&self.cluster);
        let listener_port = self.listener.port();
        let enc_key = self.config.enc_key();

        // We need a second UdpSocket for the broadcast loop since the listener
        // already holds the bound socket. We create a separate broadcast sender.
        // bind/set_broadcast 失败走诚实 Err（abort_partial_start 复位状态 +
        // join 接收线程），与上方 listener bind 失败同语义——此前三处
        // expect panic：gateway 同步装配路径直接崩，且 running=true 残留、
        // 接收线程成孤儿。
        let broadcast_socket = match std::net::UdpSocket::bind("0.0.0.0:0") {
            Ok(s) => Arc::new(s),
            Err(e) => return Err(self.abort_partial_start(e)),
        };
        if let Err(e) = broadcast_socket.set_broadcast(true) {
            return Err(self.abort_partial_start(e));
        }

        let bcast_handle = match std::thread::Builder::new()
            .name("discovery-broadcast".into())
            .spawn(move || {
                // Initial announce with jitter
                let jitter_secs = rand::random::<u64>() % 5;
                std::thread::sleep(Duration::from_secs(jitter_secs));
                send_announce_with(&broadcast_socket, listener_port, enc_key, &*cluster);

                let mut tick = 0u64;
                while running.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_secs(1));
                    tick += 1;
                    // ②：每 tick 重读共享间隔——运行中 set_broadcast_interval
                    // 真生效（旧实现 spawn 时按值捕获，改了不生效）。
                    let target = interval_secs.load(Ordering::Relaxed).max(1);
                    if tick >= target {
                        tick = 0;
                        send_announce_with(&broadcast_socket, listener_port, enc_key, &*cluster);
                    }
                }
            }) {
            Ok(handle) => handle,
            Err(e) => return Err(self.abort_partial_start(e)),
        };

        *self.broadcast_thread.lock().unwrap() = Some(bcast_handle);

        Ok(())
    }

    /// Stop the discovery service and join background threads.
    ///
    /// Sends a bye message before shutting down so peers detect offline
    /// immediately. Joins both the receive and broadcast threads.
    pub fn stop(&self) -> Result<(), DiscoveryError> {
        if !self.running.load(Ordering::SeqCst) {
            return Err(DiscoveryError::NotRunning);
        }
        self.running.store(false, Ordering::SeqCst);

        // Broadcast bye message (best-effort)
        let bye_msg = DiscoveryMessage::new_bye(self.cluster.node_id());
        if let Err(e) = self.listener.broadcast(&bye_msg) {
            tracing::error!(error = %e, "[Discovery] Failed to broadcast bye message");
        }
        // 异端口拓扑 bye 定向单播（根修）：广播只覆盖同
        // 端口监听者，异端口 peer 收不到停机通知（对端只能等探针超时）。
        for endpoint in self.cluster.peer_udp_endpoints() {
            self.listener.send_unicast(&endpoint, &bye_msg);
        }

        // Stop listener (joins receive thread)
        self.listener.stop()?;

        // Join broadcast thread
        if let Some(handle) = self.broadcast_thread.lock().unwrap().take() {
            let _ = handle.join();
        }

        tracing::info!("[Discovery] Discovery stopped");
        Ok(())
    }

    /// Check whether the service is running.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// start() 半途失败（广播 socket bind / set_broadcast / 广播线程 spawn）
    /// 的一致性清理：running 幕帘复位 + 已启动的接收线程 join 停机。
    /// 与前置失败（`UdpListener::new` / `listener.start()`，零副作用直接
    /// `?`）同语义——调用方（`Cluster::start_discovery`）Err 臂只打日志、
    /// 不置 discovery_running；无孤儿线程、无假 running 状态。
    fn abort_partial_start(&self, e: std::io::Error) -> DiscoveryError {
        self.running.store(false, Ordering::SeqCst);
        let _ = self.listener.stop();
        DiscoveryError::Io(e)
    }

    /// Dynamically change the broadcast interval.
    ///
    /// Mirrors Go's `Discovery.SetBroadcastInterval`. ②：
    /// 广播线程每秒 tick 重读共享秒数，运行中改动真生效（旧实现 spawn 时
    /// 按值捕获，文档声称 "next broadcast cycle" 是谎话）。亚秒值按 1s
    /// 下限处理——广播线程 tick 粒度就是 1s，与既有语义一致。
    pub fn set_broadcast_interval(&mut self, interval: Duration) {
        self.config.interval = interval;
        self.broadcast_interval_secs
            .store(self.config.interval.as_secs().max(1), Ordering::Relaxed);
    }

    /// Get the port the listener is bound to.
    pub fn port(&self) -> u16 {
        self.listener.port()
    }

    /// 解密失败丢弃摘要（token 失配来源账本，透传自底层 listener）。
    pub fn decrypt_drop_summary(&self) -> crate::discovery::DecryptDropSummary {
        self.listener.decrypt_drop_summary()
    }

    /// Send an announce broadcast.
    fn send_announce(&self) {
        send_announce_direct(&self.listener, &*self.cluster);
    }
}

/// 从 ClusterCallbacks 构造 announce 消息。
///
/// 广播（`send_announce_direct`/`send_announce_with`）与 ping 探针响应的
/// `announce` 字段（cluster.rs，TCP 身份回传 fallback）共用同一构造——
/// 两通道的载荷字段集必须恒等，否则 UDP 隔离拓扑里两条通道落地身份会
/// 出现形状分叉。空地址守卫留在发送点（构造期不做 IO 判断）。
pub(crate) fn build_announce_from_callbacks(cluster: &dyn ClusterCallbacks) -> DiscoveryMessage {
    // 自建中继完整拨号地址在 LAN IP 之后池尾追加——跨网通路不抢局域网
    // 直连优先级（与 handle_discovered_node_impl 的池序纪律同口径）。
    let mut addresses = cluster.all_local_ips();
    addresses.extend(cluster.roaming_overlay_addresses());
    DiscoveryMessage::new_announce(
        cluster.node_id(),
        cluster.name(),
        addresses,
        cluster.rpc_port(),
        cluster.role(),
        cluster.category(),
        cluster.tags(),
        cluster.capabilities(),
        cluster.node_type(),
    )
    .with_professions(cluster.professions(), cluster.tier())
    .with_runtime_backend(cluster.runtime_backend())
    .with_agents(cluster.agent_roster())
    .with_iroh_id(cluster.roaming_id())
    .with_build(cluster.build_hash())
    .with_mandate_pubkey(cluster.mandate_pubkey())
    .with_security_level(cluster.security_level())
}

/// Send an announce message using the listener's broadcast method.
fn send_announce_direct(listener: &UdpListener, cluster: &dyn ClusterCallbacks) {
    let msg = build_announce_from_callbacks(cluster);
    // 空地址守卫口径 = **合并后载荷地址**（BUG-20261126-138）：守卫若只看
    // `all_local_ips()`，会把「LAN IPv4 枚举为空但配置了 iroh 自建中继
    // （`roaming_overlay_addresses`）」的纯跨网拓扑节点整拍拦掉——广播连同
    // **定向单播**一起不发，发现层 UDP 面对该节点失聪。而载荷地址其实非空
    // （validate 可过），单播通路也完全不依赖本地 LAN IP（UDP send_to 的
    // 源地址由路由表决定）。构造点合并两个地址源（LAN IP + 漫游中继），
    // 发送点守卫必须用同一合并口径；两者皆空时广播与单播才真无意义
    // （validate 也会拒空地址 announce）。
    if msg.addresses.is_empty() {
        tracing::error!(
            "[Discovery] No addresses available for announce (all_local_ips + roaming overlay both empty)"
        );
        return;
    }

    if let Err(e) = listener.broadcast(&msg) {
        tracing::error!(error = %e, "[Discovery] Failed to send announce");
    }

    // 异端口拓扑定向单播（根修）：广播只覆盖与自身同
    // UDP 端口的监听者，对 peers.toml 已知端点逐个补发单播。每 tick 重读
    // 端点列表——新 pair 的 peer 无需重启即可被单播覆盖。自发自收由
    // handler 的 self-check 丢弃。
    for endpoint in cluster.peer_udp_endpoints() {
        listener.send_unicast(&endpoint, &msg);
    }
}

/// Send an announce message using a separate broadcast socket.
/// Used by the broadcast loop thread which doesn't own the UdpListener.
fn send_announce_with(
    socket: &std::net::UdpSocket,
    port: u16,
    enc_key: Option<[u8; 32]>,
    cluster: &dyn ClusterCallbacks,
) {
    let msg = build_announce_from_callbacks(cluster);
    // 同 send_announce_direct（BUG-20261126-138）：守卫口径 = 合并后载荷
    // 地址（LAN IP + iroh 自建中继），纯跨网拓扑不得被 LAN-only 口径整拍
    // 拦掉——定向单播不依赖本地 LAN IP。
    if msg.addresses.is_empty() {
        tracing::error!(
            "[Discovery] No addresses available for announce (all_local_ips + roaming overlay both empty)"
        );
        return;
    }

    let data = match msg.to_bytes() {
        Ok(d) => d,
        Err(e) => {
            tracing::error!(error = %e, "[Discovery] Failed to marshal announce");
            return;
        }
    };

    let send_data = if let Some(key) = enc_key {
        match crate::discovery::crypto::encrypt_data(&key, &data) {
            Ok(encrypted) => encrypted,
            Err(_) => {
                tracing::error!("[Discovery] Failed to encrypt announce");
                return;
            }
        }
    } else {
        data
    };

    let broadcast_addrs = super::listener::get_broadcast_addresses();
    use std::net::SocketAddrV4;
    for addr in &broadcast_addrs {
        let target = SocketAddrV4::new(*addr, port);
        let _ = socket.send_to(&send_data, target);
    }

    // 异端口拓扑定向单播（根修）：同 send_announce_direct——
    // 广播目标端口=自身监听端口，异端口 peer 收不到；对 peers.toml 已知
    // UDP 端点逐个补发。自发自收由 handler 的 self-check 丢弃。
    for endpoint in cluster.peer_udp_endpoints() {
        let _ = socket.send_to(&send_data, &endpoint);
    }

    tracing::debug!(
        node_id = %cluster.node_id(),
        rpc_port = %cluster.rpc_port(),
        "[Discovery] Announce sent"
    );
}

// ===========================================================================
// Tests
// ===========================================================================

#[cfg(test)]
mod cov_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod gate_tests;
