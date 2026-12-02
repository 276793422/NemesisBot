//! Cluster-specific types.
//!
//! Re-exports canonical types from nemesis-types and adds cluster-level wrappers.

use serde::{Deserialize, Serialize};

// Re-export the canonical types from nemesis-types.
pub use nemesis_types::cluster::{NodeInfo, NodeRole, RpcMessage, Task, TaskStatus};

/// Cluster configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClusterConfig {
    /// Unique identifier for this node.
    pub node_id: String,
    /// Address to bind to (e.g. "0.0.0.0:9000").
    pub bind_address: String,
    /// Known peer addresses.
    pub peers: Vec<String>,
    /// 节点显示名（来自 config.cluster.json `node_name`；空 = 自动
    /// 解析链：hostname → `Bot {id8}` 兜底）。非空时该名免疫撞名后缀
    /// （用户显式意志优先，重名无害——唯一性靠 node_id）。
    #[serde(default)]
    pub node_name: String,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            node_id: String::new(),
            bind_address: "0.0.0.0:9000".into(),
            peers: Vec::new(),
            node_name: String::new(),
        }
    }
}

/// Node status (extends the nemesis-types NodeRole/NodeInfo).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeStatus {
    Online,
    Offline,
    Connecting,
}

/// 节点自报 agent 实体清单条目。wire 最小面：只带身份
/// 与档位——host 路径（exec_root/home_path）绝不出网。
///
/// `state` 词汇表：`running`（常驻执行体存活）/
/// `active`（记录就绪、常驻未在跑）/ `provisioning` / `failed`（后两者=
/// agents 表记录生命周期态）。空串 = 未宣告（旧 wire 兼容——serde
/// default，旧节点/Go 节点缺字段不炸，Go json.Unmarshal 忽略未知键）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentAnnouncement {
    pub agent_id: String,
    pub name: String,
    /// `main` / `project` / `selfbuilt`。
    pub kind: String,
    /// `auto`（空串归一）/ `mini` / `normal` / `big`。
    pub tier: String,
    /// 运行态：常驻执行体存活 → `running`，否则回记录生命周期态。
    #[serde(default)]
    pub state: String,
}

/// Extended node info including status and capabilities.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtendedNodeInfo {
    #[serde(flatten)]
    pub base: NodeInfo,
    pub status: NodeStatus,
    pub capabilities: Vec<String>,
    /// 自报标签（announce 携带；看板派发匹配器的标签数据源）。
    /// serde default 兼容缺字段的旧 state.toml。
    #[serde(default)]
    pub tags: Vec<String>,
    /// 自报职能清单（集群专业职能框架；`family[:spec]` slug，精确匹配
    /// 无继承）。announce 携带；serde default 兼容旧 state.toml / 旧 announce。
    #[serde(default)]
    pub professions: Vec<String>,
    /// 节点自报档位（role_tier 口径：mini/normal/big；`None` = 未宣告，
    /// matcher tier 闸 fail-open 放行）。
    #[serde(default)]
    pub tier: Option<String>,
    /// 自报 agent 实体清单（announce/get_info 携带）。
    /// 旧节点 wire 无此字段 → serde default 空 = 未宣告（兼容 professions
    /// 先例）。不持久化到 state.toml（运行时清单，周期 announce 自会重学）。
    #[serde(default)]
    pub agents: Vec<AgentAnnouncement>,
    /// 自报运行时后端形态（如 `process` / `vm`；None = 未
    /// 宣告）。与 agents 相反这是**静态身份**——持久化到 state.toml，重启
    /// 后经回读种回注册表。本批只宣告不做 matcher 闸（上位）。
    #[serde(default)]
    pub runtime_backend: Option<String>,
    /// 自报安全基线档位（#2 档位基线：basic/standard/strict/off；None =
    /// 未宣告）。静态身份同 runtime_backend——持久化到 state.toml，重启
    /// 后经回读种回注册表。本批只宣告（拓扑安全画像），不做消费闸。
    /// serde default 兼容旧 state.toml / 旧 announce。
    #[serde(default)]
    pub security_level: Option<String>,
    /// 对端自报构建号（git 短 hash； 运行时硬化批）。旧 state.toml /
    /// 旧 announce 无此字段 → serde default 空 = 未宣告（同 professions
    /// 先例）。Dashboard 节点面展示，三机换装偏斜一眼可见。
    #[serde(default)]
    pub build: String,
    /// All known addresses for this node (for multi-address failover).
    /// The primary address is stored in `base.address`.
    #[serde(default)]
    pub addresses: Vec<String>,
    /// Node type: "agent" (full with LLM) or "node" (lightweight, no LLM).
    #[serde(default)]
    pub node_type: String,
}

impl ExtendedNodeInfo {
    /// Returns true if the node is online.
    ///
    /// Mirrors Go's `Node.IsOnline()`.
    pub fn is_online(&self) -> bool {
        self.status == NodeStatus::Online
    }

    /// Returns the current status as a string.
    ///
    /// Mirrors Go's `Node.GetStatus()`.
    pub fn get_status_string(&self) -> &'static str {
        match self.status {
            NodeStatus::Online => "online",
            NodeStatus::Offline => "offline",
            NodeStatus::Connecting => "connecting",
        }
    }

    /// Update the node status and set last_seen to now.
    ///
    /// Mirrors Go's `Node.SetStatus()`.
    pub fn set_status(&mut self, status: NodeStatus) {
        self.status = status;
        self.base.last_seen = chrono::Local::now().to_rfc3339();
    }

    /// Update the last_seen timestamp and set status to Online.
    ///
    /// Mirrors Go's `Node.UpdateLastSeen()`.
    pub fn update_last_seen(&mut self) {
        self.base.last_seen = chrono::Local::now().to_rfc3339();
        if self.status != NodeStatus::Online {
            self.status = NodeStatus::Online;
        }
    }

    /// Mark the node as offline with an optional reason.
    ///
    /// Mirrors Go's `Node.MarkOffline(reason)`.
    pub fn mark_offline(&mut self, reason: &str) {
        self.status = NodeStatus::Offline;
        // Store reason in last_seen field as a convention (Go stores in LastError)
        // We don't have a dedicated last_error field on ExtendedNodeInfo,
        // so we just update status. The reason is logged by the caller.
        let _ = reason;
    }

    /// Convert to a PeerConfig for TOML serialization.
    ///
    /// Mirrors Go's `Node.ToConfig()`.
    pub fn to_peer_config(&self) -> crate::cluster_config::PeerConfig {
        use crate::cluster_config::{PeerConfig, PeerStatus};

        PeerConfig {
            id: self.base.id.clone(),
            name: self.base.name.clone(),
            address: self.base.address.clone(),
            addresses: self.addresses.clone(),
            rpc_port: 0,
            role: self.base.role.as_role_str().into(),
            category: self.base.category.clone(),
            tags: self.tags.clone(),
            professions: self.professions.clone(),
            tier: self.tier.clone(),
            runtime_backend: self.runtime_backend.clone(),
            security_level: self.security_level.clone(),
            priority: 1,
            enabled: true,
            status: PeerStatus {
                state: self.get_status_string().into(),
                last_seen: self.base.last_seen.clone(),
                uptime: format!("{:?}", self.get_uptime()),
                tasks_completed: 0,
                success_rate: 0.0,
                avg_response_time: 0,
                last_error: String::new(),
            },
        }
    }

    /// Check if the node has a specific capability (case-insensitive).
    ///
    /// Mirrors Go's `Node.HasCapability(capability)`.
    pub fn has_capability(&self, capability: &str) -> bool {
        let lower = capability.to_lowercase();
        self.capabilities.iter().any(|c| c.to_lowercase() == lower)
    }

    /// Compare stable content fields, excluding `base.last_seen` timestamp.
    ///
    /// Used by the registry to skip redundant upserts when a periodic
    /// broadcast arrives with identical content.
    pub fn content_eq(&self, other: &ExtendedNodeInfo) -> bool {
        self.base.id == other.base.id
            && self.base.name == other.base.name
            && self.base.role == other.base.role
            && self.base.address == other.base.address
            && self.base.category == other.base.category
            && self.status == other.status
            && self.capabilities == other.capabilities
            && self.tags == other.tags
            && self.professions == other.professions
            && self.tier == other.tier
            && self.agents == other.agents
            && self.runtime_backend == other.runtime_backend
            && self.security_level == other.security_level
            && self.build == other.build
            && self.addresses == other.addresses
            && self.node_type == other.node_type
    }

    /// Returns the node ID.
    ///
    /// Mirrors Go's `Node.GetID()`.
    pub fn get_id(&self) -> &str {
        &self.base.id
    }

    /// Returns the node name.
    ///
    /// Mirrors Go's `Node.GetName()`.
    pub fn get_name(&self) -> &str {
        &self.base.name
    }

    /// Returns the node address.
    ///
    /// Mirrors Go's `Node.GetAddress()`.
    pub fn get_address(&self) -> &str {
        &self.base.address
    }

    /// Returns the node capabilities.
    ///
    /// Mirrors Go's `Node.GetCapabilities()`.
    pub fn get_capabilities(&self) -> &[String] {
        &self.capabilities
    }

    /// Returns the uptime duration since the node was last seen.
    ///
    /// Mirrors Go's `Node.GetUptime()`. Returns `Duration::ZERO` if
    /// `last_seen` is empty or unparsed.
    pub fn get_uptime(&self) -> std::time::Duration {
        if self.base.last_seen.is_empty() {
            return std::time::Duration::ZERO;
        }

        // Try to parse the last_seen timestamp (RFC 3339 format)
        if let Ok(last_seen) = chrono::DateTime::parse_from_rfc3339(&self.base.last_seen) {
            let now = chrono::Local::now();
            let last_seen_local = last_seen.with_timezone(&chrono::Local);
            if now > last_seen_local {
                (now - last_seen_local)
                    .to_std()
                    .unwrap_or(std::time::Duration::ZERO)
            } else {
                std::time::Duration::ZERO
            }
        } else {
            std::time::Duration::ZERO
        }
    }
}

impl std::fmt::Display for ExtendedNodeInfo {
    /// Mirrors Go's `Node.String()`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Node{{id={}, name={}, address={}, status={}}}",
            self.base.id,
            self.base.name,
            self.base.address,
            self.get_status_string()
        )
    }
}

#[cfg(test)]
mod tests;
