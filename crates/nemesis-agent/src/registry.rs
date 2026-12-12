//! Agent registry: manages multiple agent instances and routes messages to them.
//!
//! `AgentRegistry` provides a concurrent-safe store of named agents and supports
//! basic routing, default agent lookup, and sub-agent spawn permission checks.

use std::collections::HashMap;
use std::sync::RwLock;

use nemesis_routing::normalize_agent_id;

use crate::instance::AgentInstance;
use crate::types::AgentConfig;

/// Manages multiple agent instances with concurrent access.
pub struct AgentRegistry {
    agents: RwLock<HashMap<String, AgentInstance>>,
    /// Optional mapping of agent ID to sub-agent allow lists.
    subagent_allow: RwLock<HashMap<String, Vec<String>>>,
}

impl AgentRegistry {
    /// Create a new empty agent registry.
    pub fn new() -> Self {
        Self {
            agents: RwLock::new(HashMap::new()),
            subagent_allow: RwLock::new(HashMap::new()),
        }
    }

    /// Create a registry with a single default "main" agent.
    pub fn with_default(config: AgentConfig) -> Self {
        let instance = AgentInstance::new(config);
        let mut agents = HashMap::new();
        agents.insert("main".to_string(), instance);
        Self {
            agents: RwLock::new(agents),
            subagent_allow: RwLock::new(HashMap::new()),
        }
    }

    /// Register an agent instance with the given ID.
    pub fn register(&self, id: String, instance: AgentInstance) {
        let normalized = normalize_agent_id(&id);
        self.agents.write().unwrap().insert(normalized, instance);
    }

    /// Get a clone of the agent instance for a given ID.
    ///
    /// Since `AgentInstance` uses interior mutability (Mutex-based),
    /// cloning is not needed; instead we return a reference-like result.
    /// However, because `AgentInstance` is not `Clone` (it contains non-cloneable fields),
    /// we use a different approach: return a boolean indicating existence.
    ///
    /// For thread-safe access, callers should use `with_agent` instead.
    pub fn contains_agent(&self, agent_id: &str) -> bool {
        let agents = self.agents.read().unwrap();
        let id = normalize_agent_id(agent_id);
        agents.contains_key(&id)
    }

    /// Execute a closure with a reference to the agent, if it exists.
    ///
    /// Returns `Some(result)` if the agent was found, `None` otherwise.
    pub fn with_agent<F, R>(&self, agent_id: &str, f: F) -> Option<R>
    where
        F: FnOnce(&AgentInstance) -> R,
    {
        let agents = self.agents.read().unwrap();
        let id = normalize_agent_id(agent_id);
        agents.get(&id).map(f)
    }

    /// Execute a mutable closure with the agent, if it exists.
    pub fn with_agent_mut<F, R>(&self, agent_id: &str, f: F) -> Option<R>
    where
        F: FnOnce(&AgentInstance) -> R,
    {
        let agents = self.agents.read().unwrap();
        let id = normalize_agent_id(agent_id);
        agents.get(&id).map(f)
    }

    /// Get the ID of the default agent ("main" if it exists, otherwise the
    /// lexicographically smallest registered ID).
    pub fn default_agent_id(&self) -> Option<String> {
        let agents = self.agents.read().unwrap();
        if agents.contains_key("main") {
            return Some("main".to_string());
        }
        // HashMap 无插入序——旧注释「first registered」与实现不符：
        // keys().next() 是 RandomState 随机序，多 agent 无 main 时同一配置
        // 重启会换默认 agent（admission standalone 路由 / commands 兜底
        // 随之漂移）。字典序最小 = 跨进程确定（与 task_result_store
        // LOW-6 逐出治理同纪律：first-pick 必须确定性）。
        agents.keys().min().cloned()
    }

    /// List all registered agent IDs (sorted deterministically — HashMap
    /// 迭代序是实现细节，消费方含 slash 命令 join 输出，见
    /// BUG-20261117-052；与 default_agent_id 字典序兜底同纪律)。
    pub fn list_agent_ids(&self) -> Vec<String> {
        let agents = self.agents.read().unwrap();
        let mut ids: Vec<String> = agents.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Returns the number of registered agents.
    pub fn len(&self) -> usize {
        self.agents.read().unwrap().len()
    }

    /// Returns true if no agents are registered.
    pub fn is_empty(&self) -> bool {
        self.agents.read().unwrap().is_empty()
    }

    /// Set the sub-agent allow list for a parent agent.
    ///
    /// The allow list can contain specific agent IDs or "*" to allow all.
    pub fn set_subagent_allow(&self, parent_id: &str, allowed: Vec<String>) {
        let id = normalize_agent_id(parent_id);
        self.subagent_allow.write().unwrap().insert(id, allowed);
    }

    /// Check if a parent agent is allowed to spawn a target agent.
    pub fn can_spawn_subagent(&self, parent_id: &str, target_id: &str) -> bool {
        let allow_map = self.subagent_allow.read().unwrap();
        let parent_key = normalize_agent_id(parent_id);

        match allow_map.get(&parent_key) {
            Some(allowed) => {
                let target_norm = normalize_agent_id(target_id);
                for a in allowed {
                    if a == "*" {
                        return true;
                    }
                    if normalize_agent_id(a) == target_norm {
                        return true;
                    }
                }
                false
            }
            None => false,
        }
    }

    /// Remove an agent from the registry.
    pub fn remove(&self, agent_id: &str) -> bool {
        let id = normalize_agent_id(agent_id);
        // BUG-20261212-041：授权授予随实例摘除——只摘 agents 不摘
        // subagent_allow，同 id 重注册的新实例会静默继承旧实例的子代理
        // 白名单（跨实例授权残留；最小权限默认，需要者重注册后重设）。
        self.subagent_allow.write().unwrap().remove(&id);
        self.agents.write().unwrap().remove(&id).is_some()
    }
}

// normalize_agent_id 已收编 nemesis-routing 权威实现（顶部 use 导入）：
// 旧本地副本只 lowercase（无 trim/sanitize/长度帽/空回落），与路由侧
// 同名函数语义分叉——registry 键域与路由 agent_id 域同源（default_agent_id
// 供给 admission standalone 路由），两套归一必然漂移（BUG-20261128-035，
// BUG-20261025-46 同族「同名异义误统一」）。生产键当前仅 "main"（行为
// 零变化），非规范 id 键域自此与路由侧一致。

impl Default for AgentRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests;
