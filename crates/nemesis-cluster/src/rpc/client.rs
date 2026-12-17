//! RPC client - sends requests to remote cluster nodes.
//!
//! Connects to a remote node and sends a framed RPC request, then waits for
//! the corresponding response. Supports:
//! - Rate limiting per peer (token bucket + sliding window)
//! - Subnet-aware address selection
//! - iroh 漫游会话池（`roaming_pool`：长连接 + 心跳保活 + 断线重连）；
//!   LAN TCP 路径为短寿命连接（每请求拨号，无池）
//! - 60-minute default timeout (outermost timeout for RPC calls)
//! - 二期桥仲裁（goal：桥集群）：可选 [`BridgeSend`] 出口——peer 有桥链路
//!   时按网段仲裁首选路径（同网段直连优先失败兜桥 / 异网段桥优先失败兜
//!   直连）；探针与业务调用共享同一仲裁（桥节点被探针经桥触达，Online
//!   语义自洽）

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::{Mutex, RwLock};
use tokio::net::TcpStream;
use tokio::time;

use crate::rpc_types::{Frame, RPCRequest, RPCResponse};
use crate::transport::conn::{Connection, WireMessage};

/// Error type for RPC client operations.
#[derive(Debug, thiserror::Error)]
pub enum RpcClientError {
    #[error("Connection error: {0}")]
    Connection(String),
    #[error("Timeout waiting for response")]
    Timeout,
    #[error("Serialization error: {0}")]
    Serialization(String),
    #[error("Response error: {0}")]
    RemoteError(String),
    /// 请求帧已成功写出但响应未取得（recv/解密/解码失败，或阻塞线程中途
    /// join 失败）。与 [`RpcClientError::Connection`] 的语义分界：对端
    /// **很可能已收到并受理**本请求——多地址 fallback 与桥仲裁兜底不得把
    /// 同一请求按「未送达」重发（peer_chat 任务类 handler 会重复执行；
    /// 与 RemoteError「对端已应答不重试」同一设计意图，对「对端已受理」
    /// 同样成立）。上层仍可按自身语义用**新请求**重试（board 派发 sweep
    /// 即此形态）。
    #[error("Response lost after send (request may have been delivered): {0}")]
    ResponseLost(String),
    #[error("Rate limited: {0}")]
    RateLimited(String),
    #[error("Context cancelled")]
    Cancelled,
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

impl RpcClientError {
    /// 派发失败分类（看板 ⛔ 评论可读性）：连接/网络面失败
    /// →「节点不可达」（对端下线/网络断/超时/过载，重试有意义；含响应
    /// 丢失——链路中途断，对端可能已受理，用新请求重试仍有意义）；对端明确
    /// 拒绝或协议失配 →「节点配置异常」（鉴权失败/版本不兼容，重试无意义，
    /// 要查配置）。序列化失败是我方请求构造问题，也归配置异常（协议不匹配
    /// 表现一致）。放类型所有处 = 分类口径统一定义。
    pub fn failure_category(&self) -> &'static str {
        match self {
            RpcClientError::Connection(_)
            | RpcClientError::Io(_)
            | RpcClientError::Timeout
            | RpcClientError::RateLimited(_)
            | RpcClientError::Cancelled
            | RpcClientError::ResponseLost(_) => "节点不可达",
            RpcClientError::RemoteError(_) | RpcClientError::Serialization(_) => "节点配置异常",
        }
    }
}

// ---------------------------------------------------------------------------
// Rate limiter (mirrors Go's RateLimiter)
// ---------------------------------------------------------------------------

/// Per-peer token-bucket rate limiter with sliding-window burst detection.
pub struct RateLimiter {
    max_tokens: usize,
    refill_interval: Duration,
    max_requests_per_window: usize,
    window: Duration,
    state: Mutex<RateLimiterState>,
}

struct RateLimiterState {
    tokens: std::collections::HashMap<String, usize>,
    last_refill: std::time::Instant,
    requests: std::collections::HashMap<String, Vec<std::time::Instant>>,
}

impl RateLimiter {
    /// Create a new rate limiter.
    ///
    /// * `max_tokens` - tokens per refill per peer
    /// * `refill_interval` - how often tokens are replenished
    /// * `max_requests_per_window` - max requests per peer in `window`
    /// * `window` - sliding window duration
    pub fn new(
        max_tokens: usize,
        refill_interval: Duration,
        max_requests_per_window: usize,
        window: Duration,
    ) -> Self {
        Self {
            max_tokens,
            refill_interval,
            max_requests_per_window,
            window,
            state: Mutex::new(RateLimiterState {
                tokens: std::collections::HashMap::new(),
                last_refill: std::time::Instant::now(),
                requests: std::collections::HashMap::new(),
            }),
        }
    }

    /// Acquire a token for `peer_id`. Returns `Err` if rate-limited.
    /// Synchronous version for backward compatibility.
    pub fn acquire(&self, peer_id: &str) -> Result<(), RpcClientError> {
        let mut state = self.state.lock();

        // Refill tokens if interval elapsed
        if state.last_refill.elapsed() > self.refill_interval {
            state.last_refill = std::time::Instant::now();
            for tokens in state.tokens.values_mut() {
                *tokens = self.max_tokens;
            }
        }

        // Initialise peer state
        state
            .tokens
            .entry(peer_id.to_string())
            .or_insert(self.max_tokens);
        state.requests.entry(peer_id.to_string()).or_default();

        // Prune old timestamps in the sliding window.
        // checked_sub 而非裸减：`Instant` 是单调时钟（自系统启动起算），
        // window 大于开机时长时 `now - window` 下溢 panic（新开机的机器 /
        // CI runner 上必现，见 test_s4_rate_limiter_window_longer_than_uptime_no_underflow）。
        // 下溢意味着整个窗口都早于开机——窗口内不可能有超限时间戳，保留全部即可。
        let now = std::time::Instant::now();
        let window_start = now.checked_sub(self.window);
        if let Some(timestamps) = state.requests.get_mut(peer_id) {
            timestamps.retain(|ts| match window_start {
                Some(start) => *ts > start,
                None => true,
            });
            if timestamps.len() >= self.max_requests_per_window {
                tracing::warn!(
                    peer_id = peer_id,
                    window_requests = timestamps.len(),
                    max_per_window = self.max_requests_per_window,
                    "[RpcClient] Rate limited: peer exceeded window limit",
                );
                return Err(RpcClientError::RateLimited(format!(
                    "peer {} exceeded {} requests per {:?}",
                    peer_id, self.max_requests_per_window, self.window
                )));
            }
        }

        // Check token availability
        if let Some(tokens) = state.tokens.get_mut(peer_id)
            && *tokens > 0
        {
            *tokens -= 1;
            state
                .requests
                .get_mut(peer_id)
                .unwrap()
                .push(std::time::Instant::now());
            return Ok(());
        }

        Err(RpcClientError::RateLimited(format!(
            "peer {} has no tokens available",
            peer_id
        )))
    }

    /// Async acquire that retries with 100ms intervals (matching Go's blocking retry).
    ///
    /// Retries up to 600 times (60 seconds total wait). If no token becomes
    /// available, returns `RateLimited` error. This matches Go's indefinite
    /// Acquire loop which sleeps 100ms between retries.
    pub async fn acquire_async(&self, peer_id: &str) -> Result<(), RpcClientError> {
        const MAX_RETRIES: usize = 600;
        const RETRY_INTERVAL: Duration = Duration::from_millis(100);

        for attempt in 0..MAX_RETRIES {
            if let Ok(()) = self.acquire(peer_id) {
                if attempt > 0 {
                    tracing::debug!(
                        peer_id = peer_id,
                        attempts = attempt,
                        "[RpcClient] Rate limit acquire succeeded after retries",
                    );
                }
                return Ok(());
            }
            tokio::time::sleep(RETRY_INTERVAL).await;
        }

        tracing::warn!(
            peer_id = peer_id,
            max_retries = MAX_RETRIES,
            "[RpcClient] Rate limited, exhausted all retries",
        );
        Err(RpcClientError::RateLimited(format!(
            "peer {} rate limited after {} retries",
            peer_id, MAX_RETRIES
        )))
    }

    /// Release a token back to the bucket.
    pub fn release(&self, peer_id: &str) {
        let mut state = self.state.lock();
        if let Some(tokens) = state.tokens.get_mut(peer_id) {
            *tokens += 1;
        }
    }
}

// ---------------------------------------------------------------------------
// Local network interface (for subnet matching)
// ---------------------------------------------------------------------------

/// A local network interface used for address selection.
#[derive(Debug, Clone)]
pub struct LocalNetworkInterface {
    pub ip: String,
    pub mask: String,
}

/// Trait for resolving peer information (decoupled from Cluster to avoid
/// circular dependencies).
pub trait PeerResolver: Send + Sync {
    /// Get a peer's addresses by ID. Returns `(addresses, rpc_port, is_online)`.
    fn get_peer_info(&self, peer_id: &str) -> Option<(Vec<String>, u16, bool)>;

    /// Get local network interfaces for subnet matching.
    fn get_local_interfaces(&self) -> Vec<LocalNetworkInterface>;

    /// Get the local node ID.
    fn get_node_id(&self) -> String;
}

/// 二期（BridgeTransport）：桥帧 RPC 出口抽象。
///
/// 宿主注入实现（hub 侧 = RelayServer 下行 + pending 匹配；设备侧 = 桥
/// 上行 + pending 匹配）；[`RpcClient`] dispatch 经此在桥与 TCP 直连之间
/// 仲裁。方法返回 boxed future（dyn 兼容）。
pub trait BridgeSend: Send + Sync {
    /// 该 peer 的桥链路是否在线（仲裁依据；peer 不在桥注册表 = false——
    /// 纯直连语义）。
    fn bridge_online(&self, peer_id: &str) -> bool;

    /// 经桥发送 RPC 请求帧（`WireMessage` 与 TCP 路径同构——零语义分叉），
    /// 等待响应帧。实现方负责封 `cluster_rpc` 帧、投递、按 id 匹配响应。
    fn send_over_bridge(
        &self,
        peer_id: &str,
        request: WireMessage,
        timeout: Duration,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<WireMessage, RpcClientError>> + Send + '_>,
    >;
}

/// `ActionType` → wire action 字符串（单一真相源：[`wire_from_request`]
/// 与节点签名绑定共用——签名绑定的 action 必须与线上字节逐字节一致，
/// 两处各写一份 match 迟早漂移）。
pub(crate) fn wire_action_string(action: &crate::rpc_types::ActionType) -> String {
    match action {
        crate::rpc_types::ActionType::Known(k) => match k {
            crate::rpc_types::KnownAction::PeerChat => "peer_chat",
            crate::rpc_types::KnownAction::PeerChatCallback => "peer_chat_callback",
            crate::rpc_types::KnownAction::ForgeShare => "forge_share",
            crate::rpc_types::KnownAction::Ping => "ping",
            crate::rpc_types::KnownAction::Status => "status",
        }
        .to_string(),
        crate::rpc_types::ActionType::Custom(s) => s.clone(),
    }
}

/// `RPCRequest` → `WireMessage` 请求帧。TCP 路径与桥路径共用——同一请求
/// 在两条路径下的线上字节语义一致（action 映射/from/to/id 全同）。
pub(crate) fn wire_from_request(request: &RPCRequest) -> WireMessage {
    WireMessage {
        version: "1.0".into(),
        id: request.id.clone(),
        msg_type: "request".into(),
        from: request.source.clone(),
        to: request.target.clone().unwrap_or_default(),
        action: wire_action_string(&request.action),
        payload: request.payload.clone(),
        timestamp: chrono::Local::now().timestamp(),
        error: String::new(),
    }
}

/// 桥响应帧（`WireMessage`）→ `RPCResponse`。语义与 [`Frame::decode_response`]
/// 的 WireMessage 分支完全一致（error 非空 = 对端 handler 错误 → RemoteError；
/// payload → result）。pub：[`BridgeSend`] 实现方（nemesisbot 桥出口）同样
/// 需要这一转换——转换语义单点定义，两处共用。
pub fn rpc_response_from_wire(wire: &WireMessage) -> Result<RPCResponse, RpcClientError> {
    let err = if wire.error.is_empty() {
        None
    } else {
        Some(wire.error.clone())
    };
    if let Some(e) = err {
        return Err(RpcClientError::RemoteError(e));
    }
    Ok(RPCResponse {
        id: wire.id.clone(),
        result: Some(wire.payload.clone()),
        error: None,
    })
}

/// 二期路径仲裁（纯函数）：peer 任一地址与本地任一网卡同网段 → true
/// （直连优先，失败兜桥）；否则 false（桥优先，失败兜直连）。
/// 异网段的直连注定拨不通（NAT/跨公网），桥才是活路——顺序不能反。
pub(crate) fn peer_in_same_subnet(
    local_interfaces: &[LocalNetworkInterface],
    peer_addresses: &[String],
) -> bool {
    peer_addresses
        .iter()
        .filter_map(|a| extract_ip_from_addr(a))
        .any(|ip| {
            local_interfaces
                .iter()
                .any(|iface| is_same_subnet(&ip.to_string(), &iface.ip, &iface.mask))
        })
}

// ---------------------------------------------------------------------------
// RPC Client
// ---------------------------------------------------------------------------

/// Default RPC timeout: 60 minutes (outermost timeout, matching Go implementation).
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(60 * 60);

/// Socket read/write timeout margin（线程泄漏根修）：blocking
/// 线程内 `Connection::recv()` 的 socket 超时 = 外层 timeout + 此余量。
/// 对端 accept 后静默（断电/VM 暂停/网络黑洞）时，外层 async timeout 先
/// 放弃调用，但 blocking 线程会永久卡死在 read_exact——tokio blocking
/// 池默认 512 线程，探针/派发重试反复命中黑洞对端会逐渐耗尽。socket
/// 超时恒大于外层 timeout：语义边界仍归外层（超时分类/重试判定不变），
/// socket 超时只负责在外层放弃后回收阻塞线程。
const SOCKET_IO_TIMEOUT_MARGIN: Duration = Duration::from_secs(30);

/// RPC client for communicating with remote cluster nodes.
pub struct RpcClient {
    /// Per-peer rate limiter.
    rate_limiter: RateLimiter,
    /// Default timeout for RPC calls.
    timeout: Duration,
    /// Authentication token.
    auth_token: Mutex<Option<String>>,
    /// Peer resolver for looking up addresses.
    resolver: Option<Arc<dyn PeerResolver>>,
    /// 失败 WARN 限频闸（per-peer 60s 一条）——持续失联
    /// 期间探针/推送/查询的周期性失败调用此前每次都打一条
    /// `[RpcClient] Call failed`，同一错误刷屏日志（outbox WARN 刷屏的同
    /// 根缺陷）。状态翻转另有显式 WARN，限频只压重复噪声。
    warn_gate: crate::discovery::AnnounceWarnGate,
    /// 二期桥仲裁（goal：桥集群）：可选桥帧 RPC 出口。宿主（hub 侧/设备侧）
    /// 运行期注入一次；`None` = 纯直连语义（一期行为零变化）。RwLock 因
    /// 装配晚于构造（gateway 组装顺序：RpcClient 先建、桥出口后建）。
    bridge_transport: RwLock<Option<Arc<dyn BridgeSend>>>,
    /// iroh 漫游拨号出口（QUIC 插件化：
    /// 抽象 trait——生产 [`crate::roaming::plugin_bridge::BridgeDialer`] 经桥
    /// 打真插件，测试注入 LocalDialer 直连本地 TCP）。宿主在装配漫游身份后
    /// 注入；`None` = 拨到 `iroh:` 地址诚实报错（不黑洞）。
    roaming_dialer: RwLock<Option<Arc<dyn crate::roaming::plugin_bridge::RoamingDialer>>>,
    /// iroh 漫游会话池（长连接 + 心跳保活 + 断线重连；见
    /// [`super::roaming_pool`]）。iroh 臂帧交换全部经池——同目标请求
    /// 复用同一连接，不再逐请求拨号。
    roaming_pool: Arc<super::roaming_pool::RoamingSessionPool>,
    /// b（三期）：mandate 签名器（gateway 装配期注入一次）。
    /// `None` = 不签名（sign_enabled=false 或密钥不可用）——出站 payload 与
    /// 旧版逐字节一致（开关即回滚）。RwLock 因装配晚于构造（同 bridge_transport）。
    mandate_signer: RwLock<Option<Arc<crate::roaming::mandate::MandateSigner>>>,
    /// #34：节点签名器（gateway 装配期注入一次；密钥复用 mandate_key.json）。
    /// `None` = 不签名（sign_enabled=false 或密钥不可用）——出站 payload 与
    /// 旧版逐字节一致（开关即回滚）。
    node_signer: RwLock<Option<Arc<crate::roaming::node_sig::NodeSigSigner>>>,
}

impl RpcClient {
    /// Create a new RPC client with the default 60-minute timeout.
    pub fn new() -> Self {
        Self {
            rate_limiter: RateLimiter::new(
                20,                      // max_tokens
                Duration::from_secs(1),  // refill_interval
                60,                      // max_requests_per_window
                Duration::from_secs(10), // window
            ),
            timeout: DEFAULT_RPC_TIMEOUT,
            auth_token: Mutex::new(None),
            resolver: None,
            warn_gate: crate::discovery::AnnounceWarnGate::with_cooldown(Duration::from_secs(60)),
            bridge_transport: RwLock::new(None),
            roaming_dialer: RwLock::new(None),
            roaming_pool: Arc::new(super::roaming_pool::RoamingSessionPool::new()),
            mandate_signer: RwLock::new(None),
            node_signer: RwLock::new(None),
        }
    }

    /// Create a client with a custom timeout.
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            timeout,
            ..Self::new()
        }
    }

    /// Create a client with a peer resolver.
    pub fn with_resolver(resolver: Arc<dyn PeerResolver>) -> Self {
        Self {
            resolver: Some(resolver),
            ..Self::new()
        }
    }

    /// Set the authentication token.
    pub fn set_auth_token(&self, token: String) {
        // 池后台（心跳 ping / 重连拨号）同源喂 token（装配序可能先于
        // set_roaming_dialer 到达，独立存放）。
        self.roaming_pool.set_token(&token);
        *self.auth_token.lock() = Some(token);
    }

    /// Return the configured timeout.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// 对端在线状态只读口（resolver 的 per-peer 探针
    /// 状态）。outbox 健康联动用——离线时暂停推送，省必败 RPC 调用与刷屏
    /// 日志。`None` = resolver 未配置或节点未知（调用方建议按可推处理，
    /// 让 fast-fail 诚实暴露）。
    pub fn is_peer_online(&self, peer_id: &str) -> Option<bool> {
        let resolver = self.resolver.as_ref()?;
        let (_, _, online) = resolver.get_peer_info(peer_id)?;
        Some(online)
    }

    /// 二期桥仲裁：注入桥帧 RPC 出口（hub 侧 = relay 下行 + pending 匹配；
    /// 设备侧 = 桥上行 + pending 匹配）。运行期装配一次；缺省 None = 纯
    /// 直连（一期行为零变化）。限流核对：桥路径与 TCP 路径同经 dispatch
    /// 顶部的 per-peer 限流闸，一次调用恰计数一次——桥不绕过也不重复计数。
    pub fn set_bridge_transport(&self, bridge: Arc<dyn BridgeSend>) {
        *self.bridge_transport.write() = Some(bridge);
    }

    /// 注入漫游拨号出口（QUIC 插件化）。
    /// 注入后 `iroh:<node_id_hex>` 形态地址走插件 QUIC 叠加层（桥 loopback
    /// 交接）；未注入时拨到 `iroh:` 地址诚实报错。同时喂会话池后台
    /// （心跳/重连拨号）并拉起心跳循环（幂等）。
    pub fn set_roaming_dialer(
        &self,
        dialer: Arc<dyn crate::roaming::plugin_bridge::RoamingDialer>,
    ) {
        *self.roaming_dialer.write() = Some(dialer.clone());
        self.roaming_pool.set_dialer(dialer);
    }

    /// 配置漫游会话心跳间隔（秒；0=关）。config.cluster.json
    /// `roaming_heartbeat_interval_secs`；装配期调用，循环每 tick 现读
    /// （测试可在 `set_roaming_dialer` 前注入小值驱动心跳场景）。
    pub fn set_roaming_heartbeat_interval(&self, secs: u64) {
        self.roaming_pool.set_heartbeat_interval(secs);
    }

    /// 注入进程终态令牌（BUG-20261120-009 家族纪律；gateway 经 Cluster
    /// 转发）。必须在 `set_roaming_dialer`（心跳循环 spawn 触发点）之前
    /// 到达。未注入 = never-cancelled 回落，行为不变。
    pub fn set_roaming_terminal_token(&self, token: tokio_util::sync::CancellationToken) {
        self.roaming_pool.set_terminal_token(token);
    }

    /// 注入本节点身份给漫游会话池（BUG-20261217-022：心跳 ping 帧携带
    /// 真实 from/to 过服务端 dispatch 顶部 076 结构校验——空 from 帧恒被
    /// 拒绝）。装配期调用，约定在 `set_roaming_dialer`（心跳循环 spawn
    /// 触发点）之前到达。
    pub fn set_roaming_node_id(&self, node_id: &str) {
        self.roaming_pool.set_node_id(node_id);
    }

    /// b：注入 mandate 签名器（gateway 装配期；重复调用 = 覆盖）。
    pub fn set_mandate_signer(&self, signer: Arc<crate::roaming::mandate::MandateSigner>) {
        *self.mandate_signer.write() = Some(signer);
    }

    /// mandate 签名器状态查询（`cluster status` 显示面）。
    pub fn mandate_signer_state(&self) -> Option<(String, String)> {
        self.mandate_signer
            .read()
            .clone()
            .map(|s| (s.public_key.clone(), s.key_fp.clone()))
    }

    /// #34：注入节点签名器（gateway 装配期；重复调用 = 覆盖）。
    pub fn set_node_sig_signer(&self, signer: Arc<crate::roaming::node_sig::NodeSigSigner>) {
        *self.node_signer.write() = Some(signer);
    }

    /// 节点签名器状态查询（`cluster status` 显示面）。
    pub fn node_sig_signer_state(&self) -> Option<(String, String)> {
        self.node_signer
            .read()
            .clone()
            .map(|s| (s.public_key.clone(), s.key_fp.clone()))
    }

    // -- High-level API -------------------------------------------------------

    /// b（三期）：mandate 签名注入 step 0（dispatch 咽喉）。
    /// A 端单一咽喉——board 派发 / chat 派发 / cluster_rpc 工具三路出站全部
    /// 汇经 dispatch。仅 `Known(PeerChat)` 签：ping/探针/结果查询/回调不签。
    /// 绑定 task_id 取 `payload["task_id"]`（board/chat 派发两路都显式带）
    /// 回落 `request.id`；签名器缺席 = 不注入（payload 与旧版逐字节一致）；
    /// 签名失败 = 诚实放行 + warn（不因授权书故障阻断任务投递，B 端 verify
    /// 模式对缺失 mandate 放行）。pub(crate) 供单测免网络直测注入判定。
    pub(crate) fn inject_mandate_if_needed(&self, request: &mut RPCRequest) {
        if request.action
            != crate::rpc_types::ActionType::Known(crate::rpc_types::KnownAction::PeerChat)
        {
            return;
        }
        let Some(signer) = self.mandate_signer.read().clone() else {
            return;
        };
        let task_id = request
            .payload
            .get("task_id")
            .and_then(|v| v.as_str())
            .unwrap_or(&request.id)
            .to_string();
        match signer.sign_for_task(&task_id) {
            Ok(mandate) => {
                if let Some(obj) = request.payload.as_object_mut() {
                    obj.insert("mandate".to_string(), mandate);
                } else {
                    tracing::warn!(
                        request_id = %request.id,
                        "[RpcClient] payload 非 JSON 对象，mandate 未注入"
                    );
                }
            }
            Err(e) => {
                tracing::warn!(
                    request_id = %request.id,
                    error = %e,
                    "[RpcClient] mandate 签名失败，本次派发不带 mandate（兼容放行）"
                );
            }
        }
    }

    /// #34：节点签名注入 step 0.5（dispatch 咽喉，**mandate 注入之后**——
    /// 签名摘要覆盖含 mandate 在内的全部载荷）。每条出站请求都签（含
    /// 探针/结果查询/回调；服务端 ping 免验故 ping 带不带签名都放行）。
    /// 绑定四元组 (from,to,id,action) 与 [`wire_from_request`] 同源
    /// （`wire_action_string` 单点）；载荷非对象 = 无法承载签名键，跳过
    /// （verify 侧对缺失同语义放行）。先摘旧签再插新签（**幂等新签**）：
    /// 同一 request 对象重试复用时旧 ts 签名被覆盖，对端不会因旧签名过期
    /// 误拒合法重试——签名失败时同样保持无签名态（不留过期旧签）。
    /// 签名器缺席 = 不注入（payload 与旧版逐字节一致）；签名失败 = 诚实
    /// 放行 + warn（mandate 同纪律：宁可不签，不冒充）。pub(crate) 供
    /// 单测免网络直测注入判定。
    pub(crate) fn inject_node_sig_if_needed(&self, request: &mut RPCRequest) {
        let Some(signer) = self.node_signer.read().clone() else {
            return;
        };
        if !request.payload.is_object() {
            return;
        }
        let action = wire_action_string(&request.action);
        let to = request.target.clone().unwrap_or_default();
        // 幂等新签：先摘旧签（无论后续成败——失败时保持无签名态）。
        let _ = crate::roaming::node_sig::extract_sig(&mut request.payload);
        match signer.sign_for_request(&request.source, &to, &request.id, &action, &request.payload)
        {
            Ok(sig) => {
                if let Some(obj) = request.payload.as_object_mut() {
                    obj.insert(crate::roaming::node_sig::PAYLOAD_KEY.to_string(), sig);
                }
            }
            Err(e) => {
                tracing::warn!(
                    request_id = %request.id,
                    error = %e,
                    "[RpcClient] 节点签名失败，本次请求不带签名（兼容放行）"
                );
            }
        }
    }

    /// Send an RPC request to `peer_id` and wait for the response.
    ///
    /// Resolves the peer's address via the configured `PeerResolver`, applies
    /// rate limiting, establishes a TCP connection, sends the framed request,
    /// and waits for the matching response.
    pub async fn call(
        &self,
        peer_id: &str,
        request: RPCRequest,
    ) -> Result<RPCResponse, RpcClientError> {
        self.call_with_timeout(peer_id, request, self.timeout).await
    }

    /// Send an RPC request with a custom timeout.
    pub async fn call_with_timeout(
        &self,
        peer_id: &str,
        request: RPCRequest,
        timeout: Duration,
    ) -> Result<RPCResponse, RpcClientError> {
        self.dispatch(peer_id, request, timeout, true).await
    }

    /// 发送健康探针 RPC，**不受对端 Online 状态门禁限制**。
    ///
    /// [`Self::call_with_timeout`] 会拒绝 Offline 对端（online gate）；而
    /// must-reach 通路恰恰要在对端"看起来离线"时到达它——既确认真故障
    /// 也捕捉自愈。本变体跳过门禁，其余路径（限流/组帧/日志）与普通调用
    /// 完全一致。两类消费方：健康探针（本簇自愈检测）与任务回调
    /// （peer_chat_handler，任务结果唯一交付路径——registry Offline 判定
    /// 滞后于网络恢复时门禁瞬断会丢已完成的任务结果）。
    pub async fn call_probe_with_timeout(
        &self,
        peer_id: &str,
        request: RPCRequest,
        timeout: Duration,
    ) -> Result<RPCResponse, RpcClientError> {
        self.dispatch(peer_id, request, timeout, false).await
    }

    /// Shared dispatch path behind [`Self::call_with_timeout`] and
    /// [`Self::call_probe_with_timeout`].
    ///
    /// `require_online = false` 跳过 registry online 门禁（探针/回调等
    /// must-reach 通路——拨号结果即可达性真值），其余步骤完全共享。
    async fn dispatch(
        &self,
        peer_id: &str,
        mut request: RPCRequest,
        timeout: Duration,
        require_online: bool,
    ) -> Result<RPCResponse, RpcClientError> {
        let start = std::time::Instant::now();

        // 0. -b mandate 签名注入（A 端单一咽喉——board 派发/chat 派发/
        // cluster_rpc 工具三路出站全部汇经本方法）。仅 Known(PeerChat)：
        // ping/探针/结果查询/回调不签。绑定 task_id 取 payload["task_id"]
        // （board/chat 派发两路都显式带）回落 request.id；签名器缺席 =
        // 不注入（payload 与旧版逐字节一致）。签名失败 = 诚实放行 + warn
        // （签名器缺席的同一兼容语义——不因授权书故障阻断任务投递，B 端
        // verify 模式对缺失 mandate 放行）。逻辑抽成
        // [`Self::inject_mandate_if_needed`]——单测免网络直测注入判定。
        self.inject_mandate_if_needed(&mut request);
        // #34：节点签名注入（step 0.5，mandate 之后——签名覆盖 mandate）。
        self.inject_node_sig_if_needed(&mut request);

        // 1. Rate limiting (async retry matching Go's blocking Acquire)
        if let Err(e) = self.rate_limiter.acquire_async(peer_id).await {
            tracing::warn!(
                peer_id = peer_id,
                error = %e,
                "[RpcClient] Rate limited, request rejected",
            );
            return Err(e);
        }
        let needs_release = true;

        let result = async {
            // 2. Resolve peer addresses
            let (addresses, rpc_port, is_online) = self
                .resolver
                .as_ref()
                .and_then(|r| r.get_peer_info(peer_id))
                .ok_or_else(|| {
                    // 自投递防护后全空候选也会走到 None——错误文案同时
                    // 覆盖「未在册」与「仅剩自端点候选被拒拨」两种成因，
                    // 派发失败留痕时不误导排障方向。
                    RpcClientError::Connection(format!(
                        "peer unresolvable: {} (unknown, or all dial candidates \
                         collide with the local endpoint)",
                        peer_id
                    ))
                })?;

            if require_online && !is_online {
                // 同对端失败日志限频（60s 一条）——持续失联期间恢复
                // 轮询/推送的周期性调用此前每次都打一条，同一错误刷屏。
                if self.warn_gate.admit(peer_id) {
                    tracing::warn!(peer_id = peer_id, "[RpcClient] Peer is offline",);
                }
                return Err(RpcClientError::Connection(format!(
                    "peer is offline: {}",
                    peer_id
                )));
            }

            // 二期桥仲裁（goal：桥集群）：快照桥出口并检查该 peer 的桥链路
            // 是否在线。桥不在线/未注入 → None = 纯直连（一期行为零变化）；
            // 桥在线 → 按网段仲裁首选路径（下方步骤 5）。
            // 注意此处只快照 Arc，不在锁内 await。
            let bridge_impl: Option<Arc<dyn BridgeSend>> =
                match self.bridge_transport.read().clone() {
                    Some(b) if b.bridge_online(peer_id) => Some(b),
                    _ => None,
                };

            // 3. Build full addresses (IP:Port)
            let full_addresses: Vec<String> = addresses
                .iter()
                .map(|addr| {
                    if addr.contains(':') {
                        addr.clone()
                    } else {
                        format!("{}:{}", addr, rpc_port)
                    }
                })
                .collect();

            // 4. Select best address and connect
            let best_addr = self.select_best_address(&full_addresses);

            tracing::debug!(
                peer_id = peer_id,
                addr = %best_addr,
                action = ?request.action,
                request_id = %request.id,
                bridge = bridge_impl.is_some(),
                "[RpcClient] Connecting to peer",
            );

            // 5. Execute with timeout（仲裁执行整体包在外层 timeout 内——
            // 首选失败兜备选的总耗时仍受同一 deadline 约束）
            time::timeout(timeout, async {
                // 无桥出口：纯直连（一期行为，零变化）。socket I/O 超时 =
                // 外层 timeout + 余量（只回收阻塞线程，语义仍归外层）。
                let io_timeout = timeout + SOCKET_IO_TIMEOUT_MARGIN;
                let Some(bridge_impl) = bridge_impl else {
                    return self
                        .send_and_receive(&best_addr, &full_addresses, &request, io_timeout)
                        .await;
                };

                // 网段判定：peer 任一地址与本地任一网卡同网段 → 直连优先
                // （同网段直连快且不经第三方），失败兜桥；异网段直连注定
                // 拨不通（NAT/跨公网）→ 桥优先，失败兜直连。
                let same_subnet = self
                    .resolver
                    .as_ref()
                    .map(|r| peer_in_same_subnet(&r.get_local_interfaces(), &addresses))
                    .unwrap_or(false);
                let wire_req = wire_from_request(&request);

                if same_subnet {
                    // 同网段：直连优先。RemoteError = 对端已应答业务错误，
                    // 换路径重发无意义（对端 handler 会给出同样结果），不兜。
                    // ResponseLost（BUG-20261109-004）= 请求已送达但响应丢失，
                    // 兜桥重发同一请求 = 对端重复执行，同样不兜。
                    match self
                        .send_and_receive(&best_addr, &full_addresses, &request, io_timeout)
                        .await
                    {
                        Ok(resp) => Ok(resp),
                        Err(RpcClientError::RemoteError(err)) => {
                            Err(RpcClientError::RemoteError(err))
                        }
                        Err(RpcClientError::ResponseLost(err)) => {
                            tracing::warn!(
                                peer_id = peer_id,
                                action = ?request.action,
                                error = %err,
                                "[RpcClient] Direct path delivered request but lost response, not falling back to bridge (duplicate-execution guard)"
                            );
                            Err(RpcClientError::ResponseLost(err))
                        }
                        Err(direct_err) => {
                            tracing::warn!(
                                peer_id = peer_id,
                                action = ?request.action,
                                error = %direct_err,
                                "[RpcClient] Direct path failed, falling back to bridge"
                            );
                            let wire_resp = bridge_impl
                                .send_over_bridge(peer_id, wire_req, timeout)
                                .await?;
                            rpc_response_from_wire(&wire_resp)
                        }
                    }
                } else {
                    // 异网段：桥优先。RemoteError 同理不兜；ResponseLost
                    // 同门（请求已送达，兜直连重发 = 重复执行）。
                    match bridge_impl
                        .send_over_bridge(peer_id, wire_req, timeout)
                        .await
                    {
                        Ok(wire_resp) => rpc_response_from_wire(&wire_resp),
                        Err(RpcClientError::RemoteError(err)) => {
                            Err(RpcClientError::RemoteError(err))
                        }
                        Err(RpcClientError::ResponseLost(err)) => {
                            tracing::warn!(
                                peer_id = peer_id,
                                action = ?request.action,
                                error = %err,
                                "[RpcClient] Bridge path delivered request but lost response, not falling back to direct (duplicate-execution guard)"
                            );
                            Err(RpcClientError::ResponseLost(err))
                        }
                        Err(bridge_err) => {
                            tracing::warn!(
                                peer_id = peer_id,
                                action = ?request.action,
                                error = %bridge_err,
                                "[RpcClient] Bridge path failed, falling back to direct"
                            );
                            self.send_and_receive(&best_addr, &full_addresses, &request, io_timeout)
                                .await
                        }
                    }
                }
            })
            .await
            .map_err(|_| {
                tracing::error!(
                    peer_id = peer_id,
                    action = ?request.action,
                    timeout_secs = timeout.as_secs(),
                    "[RpcClient] Call timed out",
                );
                RpcClientError::Timeout
            })?
        }
        .await;

        if needs_release {
            self.rate_limiter.release(peer_id);
        }

        let elapsed = start.elapsed();

        // Log outbound RPC call to cluster_{date}.log for Dashboard audit trail.
        // Captures the full round-trip (network + remote handler). Even on
        // failure (peer offline, timeout, handler error) we log so users can
        // see "I clicked diagnostics.system on node-B but it timed out".
        {
            let success = result.is_ok();
            let mut fields = serde_json::json!({
                "direction": "outbound",
                "action": crate::cluster_log::audit_action_name(request.action.as_str()),
                "source": request.source,
                "target": peer_id,
                "request_id": request.id,
                "duration_ms": elapsed.as_millis() as u64,
                "success": success,
            });
            if let Err(e) = &result {
                fields["error"] = serde_json::Value::String(e.to_string());
            }
            crate::cluster_log::write_cluster_log("rpc_call", fields);
        }

        match &result {
            Ok(_) => {
                tracing::info!(
                    peer_id = peer_id,
                    action = ?request.action,
                    duration_ms = elapsed.as_millis() as u64,
                    "[RpcClient] Call completed successfully",
                );
            }
            Err(e) => {
                // 同对端失败日志限频（60s 一条）——持续失联期间的探针
                // /推送失败周期性刷屏点。状态翻转（Offline/Online）另有
                // cluster 层显式 WARN，限频只压重复噪声。
                if self.warn_gate.admit(peer_id) {
                    tracing::warn!(
                        peer_id = peer_id,
                        action = ?request.action,
                        duration_ms = elapsed.as_millis() as u64,
                        error = %e,
                        "[RpcClient] Call failed",
                    );
                }
            }
        }

        result
    }

    // -- Internal helpers -----------------------------------------------------

    /// Try connecting to the best address first, then fall back to others.
    ///
    /// `io_timeout`：单地址阻塞 I/O 的 socket 读写超时（外层 timeout + 余量，
    /// 见 [`SOCKET_IO_TIMEOUT_MARGIN`]）——黑洞对端不再永久占用 blocking 线程。
    async fn send_and_receive(
        &self,
        best_addr: &str,
        all_addresses: &[String],
        request: &RPCRequest,
        io_timeout: Duration,
    ) -> Result<RPCResponse, RpcClientError> {
        // Remember the last underlying failure so the final generic error can
        // carry it. Without this, a single-address peer that WAS reached but
        // failed mid-exchange (e.g. response decrypt failure) reported the
        // same opaque "all connection attempts failed" as an unreachable
        // peer — the same error-masking class as below, on the
        // non-Remote branch. (, quality-hardening goal 冲刺)
        // 无初始值：match 全臂要么早退要么赋值，落到这里必然已持有一条真实错误
        //（消灭 dead initializer 警告：Option + None 兜底在数据流上不可达）。(收尾)
        let mut last_err: String;

        // Try best address first
        match self
            .try_connect_and_send(best_addr, request, io_timeout)
            .await
        {
            Ok(resp) => return Ok(resp),
            // The peer was reached and returned a handler-level error
            // response. Retrying other addresses of the SAME peer cannot
            // change that outcome, and falling through to the generic
            // "all connection attempts failed" would mask the real error
            // (single-address peers lost their handler errors entirely).
            // (, quality-hardening goal)
            Err(RpcClientError::RemoteError(err)) => {
                tracing::warn!(
                    addr = best_addr,
                    peer_error = %err,
                    "[RpcClient] Peer returned an error response, not retrying fallbacks"
                );
                return Err(RpcClientError::RemoteError(err));
            }
            // 请求帧已写出但响应丢失（BUG-20261109-004）：对端很可能已受理
            // 本请求——向同 peer 其他地址重发同一请求 = 重复执行。与
            // RemoteError 同门：立即返回，不再兜底。
            Err(RpcClientError::ResponseLost(err)) => {
                tracing::warn!(
                    addr = best_addr,
                    request_id = %request.id,
                    error = %err,
                    "[RpcClient] Request delivered but response lost, not retrying fallbacks (duplicate-execution guard)"
                );
                return Err(RpcClientError::ResponseLost(err));
            }
            Err(e) => {
                tracing::debug!(
                    addr = best_addr,
                    error = %e,
                    "[RpcClient] Failed to connect to best address, trying fallbacks"
                );
                last_err = e.to_string();
            }
        }

        // Fallback to other addresses (limit to 3 additional attempts)
        let mut attempts = 0;
        for addr in all_addresses {
            if addr == best_addr {
                continue;
            }
            if attempts >= 3 {
                break;
            }
            attempts += 1;

            match self.try_connect_and_send(addr, request, io_timeout).await {
                Ok(resp) => {
                    tracing::info!(addr = addr, "[RpcClient] Connected to fallback address");
                    return Ok(resp);
                }
                // Same as above: peer reached, request itself failed —
                // propagate the real error instead of masking it.
                Err(RpcClientError::RemoteError(err)) => {
                    tracing::warn!(
                        addr = addr,
                        peer_error = %err,
                        "[RpcClient] Fallback peer returned an error response"
                    );
                    return Err(RpcClientError::RemoteError(err));
                }
                // 响应丢失同门：后续地址不再重发同一请求（重复执行防线）。
                Err(RpcClientError::ResponseLost(err)) => {
                    tracing::warn!(
                        addr = addr,
                        request_id = %request.id,
                        error = %err,
                        "[RpcClient] Fallback address delivered request but lost response, stopping (duplicate-execution guard)"
                    );
                    return Err(RpcClientError::ResponseLost(err));
                }
                Err(e) => {
                    tracing::debug!(addr = addr, error = %e, "[RpcClient] Fallback address failed");
                    last_err = e.to_string();
                }
            }
        }

        Err(RpcClientError::Connection(format!(
            "all connection attempts failed for peer: last error: {}",
            last_err,
        )))
    }

    /// Connect to a single address, send the request, receive the response.
    ///
    /// The synchronous TCP I/O (frame send/recv) is offloaded to a blocking
    /// thread via `tokio::task::spawn_blocking` so that it does not stall
    /// the tokio runtime (matching Go's goroutine-per-call model).
    async fn try_connect_and_send(
        &self,
        addr: &str,
        request: &RPCRequest,
        io_timeout: Duration,
    ) -> Result<RPCResponse, RpcClientError> {
        // iroh 形态地址 → QUIC 叠加层拨号（前缀分派第一闸）。TCP 路径
        // 字节不变。
        if crate::roaming::bridge::is_roaming_address(addr) {
            return self
                .roaming_connect_and_send(addr, request, io_timeout)
                .await;
        }

        // Dial TCP with 10-second timeout (matching Go's net.DialTimeout)
        let stream = time::timeout(Duration::from_secs(10), TcpStream::connect(addr))
            .await
            .map_err(|_| RpcClientError::Connection(format!("dial timeout to {}", addr)))?
            .map_err(|e| RpcClientError::Connection(format!("connect to {}: {}", addr, e)))?;

        // Convert to std::net:TcpStream for sync frame I/O
        let std_stream = stream
            .into_std()
            .map_err(|e| RpcClientError::Connection(format!("stream conversion: {}", e)))?;
        std_stream
            .set_nonblocking(false)
            .map_err(|e| RpcClientError::Connection(format!("set blocking: {}", e)))?;

        tracing::debug!(addr = addr, "[RpcClient] Connected to {}", addr,);

        // Derive AES-256 key from auth_token if set. Both sides of the
        // connection derive the same key from the shared token; the server's
        // TcpConn decrypts inbound frames and encrypts outbound responses
        // using this key. Empty token → plaintext frames.
        let cipher_key = self
            .auth_token
            .lock()
            .clone()
            .filter(|t| !t.is_empty())
            .map(|t| crate::transport::frame::derive_key(&t));

        // Clone request data for the blocking closure
        let request_clone = request.clone();
        let addr_owned = addr.to_string();

        // Run synchronous frame I/O on the blocking thread pool
        tokio::task::spawn_blocking(move || {
            Self::sync_send_and_recv(
                std_stream,
                &request_clone,
                &addr_owned,
                cipher_key,
                io_timeout,
            )
        })
        .await
        // join 失败（blocking 线程 panic/被弃）时帧交换可能已完成写出——
        // 按 ResponseLost 处理（宁可不重发，不重复执行）。
        .map_err(|e| RpcClientError::ResponseLost(format!("blocking task join: {}", e)))?
    }

    /// iroh 叠加层帧交换（`iroh:<node_id_hex>`
    /// 地址；QUIC 插件化）。
    ///
    /// 帧交换走会话池（[`super::roaming_pool`]）：同目标请求复用池内
    /// `RoamingConn`（长连接——QUIC 握手 + 打洞只付一次），池缺失才拨号
    /// （per-addr 互斥 + 双重检查，并发只拨一次）。同一 AEAD token 语义
    /// （[`RoamingConn`] 帧内加解密，帧格式字节一致）、同一
    /// [`Frame::decode_response`] 解析与 RemoteError 提升。拨号限时
    /// 10s（插件 DIAL_TIMEOUT）+ loopback connect 余量，下限 `io_timeout`；
    /// 单次帧读写限时 `io_timeout`（外层 tokio timeout 承担——黑洞对端
    /// 不会挂住调用）。语义映射与旧按请求拨号形态逐字对齐：
    /// 拨号/发送失败 → Connection（可重拨重发）；recv/decode 失败 →
    /// ResponseLost（帧已写出，禁止同请求重发——BUG-20261109-004 语义）。
    /// 连接级失败由池摘会话 + 后台重连（心跳保活见 [`super::roaming_pool`]）。
    async fn roaming_connect_and_send(
        &self,
        addr: &str,
        request: &RPCRequest,
        io_timeout: Duration,
    ) -> Result<RPCResponse, RpcClientError> {
        let dialer = self.roaming_dialer.read().clone().ok_or_else(|| {
            RpcClientError::Connection(format!(
                "iroh 地址 {addr} 需要漫游拨号出口（roaming 插件已装载但本节点未装配漫游身份，\
                 无法解析 iroh: 拨号目标）"
            ))
        })?;

        let wire = wire_from_request(request);
        let wire_bytes =
            serde_json::to_vec(&wire).map_err(|e| RpcClientError::Serialization(e.to_string()))?;
        let token = self.auth_token.lock().clone().unwrap_or_default();

        let outcome = self
            .roaming_pool
            .exchange(addr, wire_bytes, io_timeout, dialer, &token)
            .await;

        match outcome {
            super::roaming_pool::PoolExchange::Ok(resp_bytes) => {
                let response: RPCResponse = match Frame::decode_response(&resp_bytes) {
                    Ok(r) => r,
                    Err(e) => {
                        // 2026-11-14 审查发现 #8 延续：decode 失败 = 协议
                        // 流失准，连接已不可信——池侧本次交换失败已摘会话
                        // （连接级失败统一摘除 + 后台重连），此臂按
                        // ResponseLost 不重发。
                        return Err(RpcClientError::ResponseLost(format!(
                            "decode response from {addr}: {e}"
                        )));
                    }
                };
                if let Some(ref err) = response.error {
                    tracing::error!(
                        addr = addr,
                        request_id = %request.id,
                        error = %err,
                        "[RpcClient] Remote error response (iroh path)",
                    );
                    return Err(RpcClientError::RemoteError(err.clone()));
                }
                Ok(response)
            }
            super::roaming_pool::PoolExchange::Broken(e) => Err(RpcClientError::Connection(e)),
            super::roaming_pool::PoolExchange::Lost(e) => Err(RpcClientError::ResponseLost(e)),
        }
    }

    /// Synchronous send-and-receive on a blocking thread.
    ///
    /// If `cipher_key` is set, the outgoing JSON frame is AEAD-encrypted and
    /// the incoming response frame is decrypted. Plaintext path is used when
    /// no auth token is configured (preserves the legacy no-auth mode).
    fn sync_send_and_recv(
        std_stream: std::net::TcpStream,
        request: &RPCRequest,
        addr: &str,
        cipher_key: Option<[u8; crate::transport::frame::AES_KEY_SIZE]>,
        io_timeout: Duration,
    ) -> Result<RPCResponse, RpcClientError> {
        use crate::transport::frame::{decrypt_frame, encrypt_frame};

        // Socket read/write 超时（黑洞对端线程回收，见 SOCKET_IO_TIMEOUT_MARGIN）。
        // 失败不致命（个别平台不支持）——外层 timeout 语义仍在。
        if let Err(e) = std_stream.set_read_timeout(Some(io_timeout)) {
            tracing::debug!(addr = addr, error = %e, "[RpcClient] set_read_timeout unsupported");
        }
        if let Err(e) = std_stream.set_write_timeout(Some(io_timeout)) {
            tracing::debug!(addr = addr, error = %e, "[RpcClient] set_write_timeout unsupported");
        }

        let mut conn = Connection::new(std_stream);

        // Encode request as WireMessage JSON and send with single length prefix.
        // Connection::send adds [4-byte length][data] framing.
        // We send the (possibly encrypted) JSON bytes so the server's
        // AsyncFrameReader reads [4-byte length][payload] — single framing only.
        // 二期：转换逻辑抽至 [`wire_from_request`] 与桥路径共用——同一请求
        // 在 TCP 与桥两条路径下的线上字节语义一致。
        let wire = wire_from_request(request);
        let json_bytes =
            serde_json::to_vec(&wire).map_err(|e| RpcClientError::Serialization(e.to_string()))?;
        let wire_bytes = if let Some(ref key) = cipher_key {
            encrypt_frame(&json_bytes, key)
                .map_err(|e| RpcClientError::Serialization(format!("encrypt request: {}", e)))?
        } else {
            json_bytes
        };
        conn.send(&wire_bytes)
            .map_err(|e| RpcClientError::Connection(format!("send to {}: {}", addr, e)))?;

        // ---- 帧已写出（sent）----
        // 此后任何失败（recv/解密/解码）都按 [`RpcClientError::ResponseLost`]
        // 上报：请求可能已被对端受理，多地址 fallback / 桥仲裁兜底若按
        // 「未送达」重发同一请求 = 对端重复执行（peer_chat 任务类 handler
        // 的实害面）。send_and_receive 与 dispatch 桥仲裁臂据此停止兜底重发。
        // 请求帧写出失败仍归 Connection——TCP 部分写只会留下不完整帧，
        // 服务端 frame reader 等齐长度前缀才分发，不会触发 handler。

        tracing::debug!(
            addr = addr,
            request_id = %request.id,
            "[RpcClient] RPC request sent, waiting for response"
        );

        // Receive response frame: [4-byte length][payload]
        let resp_data = conn
            .recv()
            .map_err(|e| RpcClientError::ResponseLost(format!("recv from {}: {}", addr, e)))?;
        let resp_plaintext = if let Some(ref key) = cipher_key {
            decrypt_frame(&resp_data, key).map_err(|e| {
                RpcClientError::ResponseLost(format!("decrypt response from {}: {}", addr, e))
            })?
        } else {
            resp_data
        };

        let response: RPCResponse = Frame::decode_response(&resp_plaintext).map_err(|e| {
            RpcClientError::ResponseLost(format!("decode response from {}: {}", addr, e))
        })?;

        // Check for remote error
        if let Some(ref err) = response.error {
            tracing::error!(
                addr = addr,
                request_id = %request.id,
                error = %err,
                "[RpcClient] Remote error response",
            );
            return Err(RpcClientError::RemoteError(err.clone()));
        }

        Ok(response)
    }

    /// Select the best address from a list using subnet matching.
    fn select_best_address(&self, addresses: &[String]) -> String {
        if addresses.len() <= 1 {
            return addresses.first().cloned().unwrap_or_default();
        }

        // Try subnet matching if resolver is available
        if let Some(ref resolver) = self.resolver {
            let local_interfaces = resolver.get_local_interfaces();
            if !local_interfaces.is_empty() {
                for addr in addresses {
                    if let Some(remote_ip) = extract_ip_from_addr(addr) {
                        let remote_ip_str = remote_ip.to_string();
                        for local_iface in &local_interfaces {
                            if is_same_subnet(&remote_ip_str, &local_iface.ip, &local_iface.mask) {
                                tracing::debug!(
                                    addr = addr,
                                    local_ip = %local_iface.ip,
                                    "[RpcClient] Selected address in same subnet"
                                );
                                return addr.clone();
                            }
                        }
                    }
                }
            }
        }

        // F9(b) 无子网交集回落：优先 iroh 漫游形态——iroh 自带 node_id 寻址
        // （发现层打洞跨网），是设计上的跨网兜底通路（池序注释同口径）；
        // 此前盲取首个曾把不可达 LAN 地址顶上首选 → SYN 黑洞烧满整个拨号
        // 预算（60s 翻摆节拍器的选址端根因，2026-11-26 生产实锤）。残留
        // 毒池形态（含盘上 state.toml 历史池序）由此自愈。
        if let Some(roaming) = addresses
            .iter()
            .find(|a| crate::roaming::bridge::is_roaming_address(a))
        {
            return roaming.clone();
        }
        addresses.first().cloned().unwrap_or_default()
    }

    /// Close the client: drops all roaming sessions (and their underlying
    /// plugin connections) so background reconnect cannot dial them back.
    /// LAN TCP 路径为短寿命连接（每请求拨号，无池可关）。
    pub fn close(&self) {
        self.roaming_pool.close_all();
    }

    /// Reopen the roaming session pool after a `close()`（Gateway
    /// LifecycleService stop→start 重启语义的复活路径——`Cluster::start`
    /// 重启分支调用：幕帘抬起，会话按需重拨，心跳恢复）。未关闭时 no-op。
    pub fn reopen(&self) {
        self.roaming_pool.reopen();
    }
}

impl Default for RpcClient {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Subnet helpers
// ---------------------------------------------------------------------------

/// Extract the IP portion from an "IP:Port" string.
fn extract_ip_from_addr(addr: &str) -> Option<IpAddr> {
    // iroh 形态——钉址形态（`iroh:<hex>@<ip:port>`）取 `@` 后的直连
    // 地址参与同网段仲裁（跨网候选不误抢局域网直连优先级）；纯 node_id
    // 形态无 IP 可比 → None（落 fallback 序）。字面量前缀判断无需
    // feature：地址池只在 feature 编译且身份校验合法时才会出现 iroh
    // 形态（与 `roaming::bridge::IROH_ADDR_PREFIX` 同源，一致性由
    // tests::test_extract_ip_roaming_pinned 断言钉住）。
    if let Some(rest) = addr.strip_prefix("iroh:") {
        let socket = rest.split_once('@')?.1;
        return extract_ip_from_addr(socket);
    }
    // Handle [IPv6]:Port（必须确认以 '[' 开头才剥——裸 "]:" 会让 idx=0
    // 落成 &addr[1..0]（start>end panic），首字符多字节时也切非边界）
    if addr.starts_with('[')
        && let Some(idx) = addr.rfind("]:")
    {
        let ip_str = &addr[1..idx]; // strip '[' and ']:port'
        return ip_str.parse().ok();
    }
    // Handle IPv4:Port
    let parts: Vec<&str> = addr.rsplitn(2, ':').collect();
    if parts.len() == 2 {
        return parts[1].parse().ok();
    }
    addr.parse().ok()
}

/// Check if two IPv4 addresses are in the same subnet given a mask string.
fn is_same_subnet(ip1: &str, ip2: &str, mask: &str) -> bool {
    let a: IpAddr = match ip1.parse() {
        Ok(a) => a,
        Err(_) => return false,
    };
    let b: IpAddr = match ip2.parse() {
        Ok(b) => b,
        Err(_) => return false,
    };
    let m: IpAddr = match mask.parse() {
        Ok(m) => m,
        Err(_) => return false,
    };

    match (a, b, m) {
        (IpAddr::V4(a4), IpAddr::V4(b4), IpAddr::V4(m4)) => {
            let a_bytes = a4.octets();
            let b_bytes = b4.octets();
            let m_bytes = m4.octets();
            for i in 0..4 {
                if (a_bytes[i] & m_bytes[i]) != (b_bytes[i] & m_bytes[i]) {
                    return false;
                }
            }
            true
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests;

#[cfg(test)]
mod client_extra_tests;

#[cfg(test)]
mod cov_tests;
// trailing newline prevents the auto-formatter from collapsing the two mods
