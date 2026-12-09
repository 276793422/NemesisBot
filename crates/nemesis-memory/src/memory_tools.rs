//! Memory tools - agent tool definitions and Execute logic for the memory subsystem.
//!
//! Defines four agent tools: memory_search, memory_store, memory_forget, memory_list.
//! Each tool has a full implementation that delegates to the MemoryManager.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::graph::GraphTriple;
use crate::manager::MemoryManager;

// ---------------------------------------------------------------------------
// Tool definition types
// ---------------------------------------------------------------------------

/// Tool definition for memory operations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryTool {
    /// Tool name.
    pub name: String,
    /// Tool description.
    pub description: String,
    /// Tool parameter schema (JSON Schema).
    pub parameters: serde_json::Value,
}

/// Result of executing a memory tool.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryToolResult {
    /// Whether the execution succeeded.
    pub success: bool,
    /// Result content.
    pub content: String,
}

impl MemoryToolResult {
    /// Create a successful result.
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            success: true,
            content: content.into(),
        }
    }

    /// Create an error result.
    pub fn err(message: impl Into<String>) -> Self {
        Self {
            success: false,
            content: message.into(),
        }
    }
}

/// Returns all memory tool definitions.
pub fn memory_tool_definitions() -> Vec<MemoryTool> {
    vec![
        MemoryTool {
            name: "memory_search".into(),
            description: "Search stored memories. Can search episodic memories (past conversations) or knowledge graph (entities and relationships). Every result line carries a [YYYY-MM-DD] creation date — check it to judge recency before trusting a memory.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Search query text"},
                    "memory_type": {"type": "string", "description": "Type of memory to search: 'episodic', 'graph', or 'all'", "default": "all"},
                    "limit": {"type": "number", "default": 10, "description": "Maximum number of results (1-50)"},
                },
                "required": ["query"],
            }),
        },
        MemoryTool {
            name: "memory_store".into(),
            description: "Store information in memory. Can save episodic memories (conversation experiences) or knowledge graph entities and relationships.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "memory_type": {"type": "string", "description": "Type of memory to store: 'episodic' or 'graph'", "enum": ["episodic", "graph"], "default": "episodic"},
                    "content": {"type": "string", "description": "Content for episodic memory (ignored for graph type)"},
                    "role": {"type": "string", "description": "Role for episodic memory: 'user', 'assistant', 'system'", "default": "assistant"},
                    "tags": {"type": "array", "items": {"type": "string"}, "description": "Tags for the memory entry"},
                    "session_key": {"type": "string", "description": "Session key for episodic memory (auto-generated if empty)"},
                    "entity_name": {"type": "string", "description": "Entity name for graph memory"},
                    "entity_type": {"type": "string", "description": "Entity type for graph: 'person', 'place', 'thing', 'concept'"},
                    "entity_properties": {"type": "object", "description": "Additional properties for the entity (string key-value pairs)"},
                    "triple_subject": {"type": "string", "description": "Subject of a graph triple"},
                    "triple_predicate": {"type": "string", "description": "Predicate (relationship type) of a graph triple"},
                    "triple_object": {"type": "string", "description": "Object of a graph triple"},
                    "confidence": {"type": "number", "description": "Confidence score for the triple (0.0-1.0)"},
                },
                "required": [],
            }),
        },
        MemoryTool {
            name: "memory_forget".into(),
            description: "Remove memories. Can delete by ID, delete episodic sessions, cleanup old memories, or remove knowledge graph entities.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "description": "Action to perform: 'delete_session', 'cleanup', 'delete_entity', 'delete_by_id'", "enum": ["delete_session", "cleanup", "delete_entity", "delete_by_id"]},
                    "session_key": {"type": "string", "description": "Session key to delete (for delete_session action)"},
                    "older_than_days": {"type": "number", "description": "Remove memories older than N days (for cleanup action)", "minimum": 1},
                    "entity_name": {"type": "string", "description": "Entity name to delete (for delete_entity action)"},
                    "id": {"type": "string", "description": "Memory entry ID to delete (for delete_by_id action). Use the ID from memory_search results."},
                },
                "required": ["action"],
            }),
        },
        MemoryTool {
            name: "memory_list".into(),
            description: "List stored memories. Shows episodic memory sessions, knowledge graph entities, or related graph entries.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "list_type": {"type": "string", "description": "What to list: 'episodes', 'graph_query', 'graph_related', or 'status'", "default": "status"},
                    "session_key": {"type": "string", "description": "Session key for listing episodes"},
                    "limit": {"type": "number", "default": 10, "description": "Maximum number of results (1-50)"},
                    "entity_name": {"type": "string", "description": "Entity name for graph_related"},
                    "depth": {"type": "number", "description": "Depth for graph_related search (1-3)", "default": 1},
                    "subject": {"type": "string", "description": "Filter by subject for graph_query"},
                    "predicate": {"type": "string", "description": "Filter by predicate for graph_query"},
                    "object": {"type": "string", "description": "Filter by object for graph_query"},
                },
            }),
        },
    ]
}

// ---------------------------------------------------------------------------
// Tool Executor
// ---------------------------------------------------------------------------

/// Approval gate for agent-initiated memory writes/deletes. Implemented by the
/// agent/gateway layer (which owns the approval middleware) and injected into
/// `MemoryToolExecutor`. YOLO/auto modes must NOT bypass this — memory is a
/// high-trust surface, so every agent store/forget needs a fresh human approval.
/// When no gate is attached, store/forget run ungated (backward compatible).
#[async_trait::async_trait]
pub trait MemoryApprovalGate: Send + Sync {
    /// Approve a `memory_store` call. `preview` is a short human-readable summary
    /// (type + key fields + content snippet) shown in the approval prompt.
    async fn approve_store(&self, preview: &str) -> bool;
    /// Approve a `memory_forget` call. `preview` describes what will be removed.
    async fn approve_forget(&self, preview: &str) -> bool;
}

/// Executes a memory tool by name, delegating to the MemoryManager.
pub struct MemoryToolExecutor {
    manager: Arc<MemoryManager>,
    approval_gate: parking_lot::Mutex<Option<Arc<dyn MemoryApprovalGate>>>,
    /// 会话资产区（2026-11-12，拍板「只在分叉时分叉」）：session_key →
    /// 分域 manager 解析器。装配侧注入（domain 目录 → manager 构造是
    /// nemesisbot 装配职责——增强内存开关/config 路径都在那边）；None =
    /// 恒主域（headless/旧装配，行为零变化）。
    domain_resolver: parking_lot::Mutex<Option<SessionDomainResolver>>,
    /// 分域 manager 缓存（每会话一次构造；forked 会话数量有限，无淘汰）。
    domain_cache: parking_lot::Mutex<std::collections::HashMap<String, Arc<MemoryManager>>>,
}

/// 分域解析器：session_key → Some(独立域 manager)（fork 产物）/
/// None（维持主域）。
pub type SessionDomainResolver = Arc<dyn Fn(&str) -> Option<Arc<MemoryManager>> + Send + Sync>;

impl MemoryToolExecutor {
    /// Create a new executor backed by the given MemoryManager (no approval gate).
    pub fn new(manager: Arc<MemoryManager>) -> Self {
        Self {
            manager,
            approval_gate: parking_lot::Mutex::new(None),
            domain_resolver: parking_lot::Mutex::new(None),
            domain_cache: parking_lot::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Attach an approval gate (called by the gateway after wiring the approval
    /// middleware). After this, agent `memory_store`/`memory_forget` calls require
    /// human approval via the gate.
    pub fn set_approval_gate(&self, gate: Arc<dyn MemoryApprovalGate>) {
        *self.approval_gate.lock() = Some(gate);
    }

    /// 装配自检读取器（BUG-20261130-104）：闸是否在场。装配测试用——
    /// 集群 loop 审批闸装配曾经双缺陷静默缺席（挂载顺序先于 executor
    /// stash + approval_slot 构建期急读空槽），无读取器则「闸在场」不可断言，
    /// 回归无法钉住。
    pub fn approval_gate(&self) -> Option<Arc<dyn MemoryApprovalGate>> {
        self.approval_gate.lock().as_ref().map(Arc::clone)
    }

    /// 会话资产区：注入分域解析器（装配侧一次性调用）。注入后 fork 产物
    /// 会话（meta 带血缘 + home 绑定）的 memory_* 四工具读写独立域。
    pub fn with_session_domain_resolver(self, resolver: SessionDomainResolver) -> Self {
        *self.domain_resolver.lock() = Some(resolver);
        self
    }

    /// session_key → 生效 manager（fork 分域缓存懒构造；空键/无解析器/
    /// 解析 None = 主域）。锁内调 resolver：resolver 是装配期闭包（读
    /// session meta 小 JSON + 可能构造 manager），无再入本锁路径。
    fn manager_for_session(&self, session_key: &str) -> Arc<MemoryManager> {
        if session_key.is_empty() {
            return self.manager.clone();
        }
        let resolver = self.domain_resolver.lock().clone();
        let Some(resolver) = resolver else {
            return self.manager.clone();
        };
        let mut cache = self.domain_cache.lock();
        if let Some(m) = cache.get(session_key) {
            return m.clone();
        }
        match resolver(session_key) {
            Some(m) => {
                cache.insert(session_key.to_string(), m.clone());
                m
            }
            None => self.manager.clone(),
        }
    }

    /// Returns true if the store is approved (or no gate is attached). The lock is
    /// released before awaiting so the gate can itself await user input safely.
    async fn check_store_approved(&self, preview: &str) -> bool {
        let gate = self.approval_gate.lock().as_ref().map(Arc::clone);
        match gate {
            Some(g) => g.approve_store(preview).await,
            None => true,
        }
    }

    async fn check_forget_approved(&self, preview: &str) -> bool {
        let gate = self.approval_gate.lock().as_ref().map(Arc::clone);
        match gate {
            Some(g) => g.approve_forget(preview).await,
            None => true,
        }
    }

    /// Execute a tool by name with the provided arguments. `session_key`
    /// 选域：fork 产物会话 = 独立记忆域（`with_session_domain_resolver`
    /// 注入解析器后生效），其余 = 主域。视图执行器共享审批闸（同一 Arc）。
    pub async fn execute(
        &self,
        tool_name: &str,
        args: &serde_json::Value,
        session_key: &str,
    ) -> MemoryToolResult {
        let manager = self.manager_for_session(session_key);
        if Arc::ptr_eq(&manager, &self.manager) {
            return self.dispatch(tool_name, args).await;
        }
        let view = MemoryToolExecutor {
            manager,
            approval_gate: parking_lot::Mutex::new(self.approval_gate.lock().clone()),
            domain_resolver: parking_lot::Mutex::new(None),
            domain_cache: parking_lot::Mutex::new(std::collections::HashMap::new()),
        };
        view.dispatch(tool_name, args).await
    }

    /// 主域分发（execute 的内部路由；视图执行器复用）。
    async fn dispatch(&self, tool_name: &str, args: &serde_json::Value) -> MemoryToolResult {
        match tool_name {
            "memory_search" => self.execute_search(args).await,
            "memory_store" => self.execute_store(args).await,
            "memory_forget" => self.execute_forget(args).await,
            "memory_list" => self.execute_list(args).await,
            _ => MemoryToolResult::err(format!("Unknown memory tool: {}", tool_name)),
        }
    }

    // -- memory_search -------------------------------------------------------

    async fn execute_search(&self, args: &serde_json::Value) -> MemoryToolResult {
        let query = args["query"].as_str().unwrap_or("").to_string();
        if query.is_empty() {
            return MemoryToolResult::err("query is required");
        }

        let memory_type = args["memory_type"].as_str().unwrap_or("all").to_string();
        // BUG-20261209-031: 未知 memory_type 此前跳过全部三段、输出空结果
        // 仍 success（模型误报「没有记忆」）——对齐 memory_store/list/forget
        // 的显式报错（全工具面此前唯一的静默空例外）。
        if !matches!(memory_type.as_str(), "all" | "episodic" | "graph") {
            return MemoryToolResult::err(format!(
                "unknown memory_type: {} (use 'all', 'episodic' or 'graph')",
                memory_type
            ));
        }
        let limit = args["limit"].as_u64().unwrap_or(10).min(50) as usize;
        let limit = if limit == 0 { 10 } else { limit };

        let mut output = format!("Memory search results for: {}\n\n", query);

        // Semantic / keyword search over general store (includes vector store)
        if memory_type == "all" {
            // ① 召回记账：agent 主动 memory_search 命中的条目做幂等 touch。
            // 工具层拿不到会话上下文，session_key 以空串 + 每次执行独立 turn
            // token 接线（同一次执行的多个命中共享一个 token = 同轮只计一次）；
            // loop 侧 auto-inject 拿得到会话上下文，未来应切 search_with_recall
            // 带 session_key（挂账）。
            let recall_turn = uuid::Uuid::new_v4().to_string();
            match self
                .manager
                .search_with_recall(&query, None, limit, "", &recall_turn)
                .await
            {
                Ok(results) => {
                    if results.entries.is_empty() {
                        output.push_str("No semantic memories found.\n");
                    } else {
                        output.push_str(&format!(
                            "### Semantic Memories ({} results)\n\n",
                            results.entries.len()
                        ));
                        for (i, se) in results.entries.iter().enumerate() {
                            let score_str = if se.score > 0.0 {
                                format!(" [{:.0}%]", se.score * 100.0)
                            } else {
                                String::new()
                            };
                            // 召回带日期戳——时效
                            // 判断（「这条还作数吗」）不再靠运气。episodic 段
                            // 此前已有时间戳，语义段此前是唯一缺口。
                            output.push_str(&format!(
                                "{}. [ID: {}]{} [{}] {}\n",
                                i + 1,
                                se.entry.id,
                                score_str,
                                se.entry.created_at.format("%Y-%m-%d"),
                                truncate_text(&se.entry.content, 200)
                            ));
                            if !se.entry.tags.is_empty() {
                                output
                                    .push_str(&format!("   Tags: {}\n", se.entry.tags.join(", ")));
                            }
                        }
                        output.push('\n');
                    }
                }
                Err(e) => {
                    output.push_str(&format!("Semantic search error: {}\n", e));
                }
            }
        }

        // Search episodic memories
        if memory_type == "all" || memory_type == "episodic" {
            match self.manager.search_episodic(&query, limit).await {
                Ok(episodes) => {
                    if episodes.is_empty() {
                        output.push_str("No episodic memories found.\n");
                    } else {
                        output.push_str(&format!(
                            "### Episodic Memories ({} results)\n\n",
                            episodes.len()
                        ));
                        for (i, ep) in episodes.iter().enumerate() {
                            output.push_str(&format!(
                                "{}. [ID: {}] [Session: {}] [{}] {}: {}\n",
                                i + 1,
                                ep.id,
                                ep.session_key,
                                ep.timestamp.format("%Y-%m-%d %H:%M"),
                                ep.role,
                                truncate_text(&ep.content, 200)
                            ));
                            if !ep.tags.is_empty() {
                                output.push_str(&format!("   Tags: {}\n", ep.tags.join(", ")));
                            }
                        }
                        output.push('\n');
                    }
                }
                Err(e) => {
                    output.push_str(&format!("Episodic search error: {}\n", e));
                }
            }
        }

        // Search knowledge graph
        if memory_type == "all" || memory_type == "graph" {
            match self.manager.search_graph(&query, limit).await {
                Ok(triples) => {
                    if triples.is_empty() {
                        output.push_str("No knowledge graph entries found.\n");
                    } else {
                        output.push_str(&format!(
                            "### Knowledge Graph ({} results)\n\n",
                            triples.len()
                        ));
                        for (i, t) in triples.iter().enumerate() {
                            let confidence = if t.confidence > 0.0 && t.confidence < 1.0 {
                                format!(" (confidence: {:.0}%)", t.confidence * 100.0)
                            } else {
                                String::new()
                            };
                            // （复核补齐）：graph 段此前是
                            // 修复后唯一不带日期的检索渲染面——三元组
                            // created_at 一直在数据模型上，纯渲染缺口。
                            output.push_str(&format!(
                                "{}. [{}] {} --[{}]--> {}{}\n",
                                i + 1,
                                t.created_at.format("%Y-%m-%d"),
                                t.subject,
                                t.predicate,
                                t.object,
                                confidence
                            ));
                        }
                    }
                }
                Err(e) => {
                    output.push_str(&format!("Graph search error: {}\n", e));
                }
            }
        }

        MemoryToolResult::ok(output)
    }

    // -- memory_store --------------------------------------------------------

    async fn execute_store(&self, args: &serde_json::Value) -> MemoryToolResult {
        let memory_type = args["memory_type"]
            .as_str()
            .unwrap_or("episodic")
            .to_string();

        // BUG-20261209-031: 形状预检前置——无内容可写的调用直接诚实报错，
        // 不消耗审批卡（此前 degenerate 调用先弹审批、批准后才在 store_*
        // 臂失败）。
        let t_sub = args["triple_subject"].as_str().unwrap_or("");
        let t_pred = args["triple_predicate"].as_str().unwrap_or("");
        let t_obj = args["triple_object"].as_str().unwrap_or("");
        match memory_type.as_str() {
            "episodic" => {
                if args["content"].as_str().unwrap_or("").is_empty() {
                    return MemoryToolResult::err("content is required for episodic memory");
                }
            }
            "graph" => {
                let has_entity = args["entity_name"].as_str().is_some_and(|s| !s.is_empty());
                let has_triple = !t_sub.is_empty() && !t_pred.is_empty() && !t_obj.is_empty();
                if !has_entity && !has_triple {
                    return MemoryToolResult::err(
                        "for graph memory, provide entity_name and/or triple_subject+triple_predicate+triple_object",
                    );
                }
            }
            other => {
                return MemoryToolResult::err(format!(
                    "unknown memory_type: {} (use 'episodic' or 'graph')",
                    other
                ));
            }
        }

        // BUG-20261209-031: 审批预览呈现写入内容本体——graph 臂此前无论
        // entity/triple 一律回退 "(graph triple)" 占位（三元组三字段全盲，
        // 人审在零信息上签字）；episodic 臂全量回显不截断。
        let store_body = match memory_type.as_str() {
            "graph" => {
                let mut parts: Vec<String> = Vec::new();
                if let Some(name) = args["entity_name"].as_str().filter(|s| !s.is_empty()) {
                    let typ = args["entity_type"].as_str().unwrap_or("concept");
                    let props = args["entity_properties"].as_object().map(|obj| {
                        obj.iter()
                            .filter_map(|(k, v)| v.as_str().map(|s| format!("{}={}", k, s)))
                            .collect::<Vec<_>>()
                            .join(",")
                    });
                    let props_note = match props.as_deref() {
                        Some(p) if !p.is_empty() => {
                            format!(", props: {}", truncate_text(p, 120))
                        }
                        _ => String::new(),
                    };
                    parts.push(format!("entity {name} ({typ}{props_note})"));
                }
                if !t_sub.is_empty() && !t_pred.is_empty() && !t_obj.is_empty() {
                    parts.push(format!("triple {t_sub} --[{t_pred}]--> {t_obj}"));
                }
                if parts.is_empty() {
                    "(no entity/triple fields)".to_string()
                } else {
                    parts.join("; ")
                }
            }
            _ => truncate_text(args["content"].as_str().unwrap_or(""), 200).to_string(),
        };
        let store_preview = format!("store {} memory: {}", memory_type, store_body);
        if !self.check_store_approved(&store_preview).await {
            return MemoryToolResult::err(
                "memory_store denied: pending human approval (not approved)",
            );
        }

        match memory_type.as_str() {
            "episodic" => self.store_episodic(args).await,
            "graph" => self.store_graph(args).await,
            _ => MemoryToolResult::err(format!(
                "unknown memory_type: {} (use 'episodic' or 'graph')",
                memory_type
            )),
        }
    }

    async fn store_episodic(&self, args: &serde_json::Value) -> MemoryToolResult {
        let content = args["content"].as_str().unwrap_or("").to_string();
        if content.is_empty() {
            return MemoryToolResult::err("content is required for episodic memory");
        }

        let role = args["role"].as_str().unwrap_or("assistant").to_string();

        let session_key = match args["session_key"].as_str() {
            Some(sk) if !sk.is_empty() => sk.to_string(),
            _ => format!("manual-{}", chrono::Local::now().timestamp()),
        };

        let tags: Vec<String> = args["tags"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        let episode = crate::episodic::Episode {
            id: uuid::Uuid::new_v4().to_string(),
            session_key: session_key.clone(),
            role,
            content,
            timestamp: chrono::Local::now(),
            metadata: std::collections::BTreeMap::new(),
            tags,
        };

        // #47 记忆投毒隔离：写入前扫描，命中 = 照常入库但盖 quarantine 章
        // （隔离态：召回面全过滤、留取证现场），对模型诚实回执。
        let mut episode = episode;
        let quarantine_notice = match self
            .manager
            .scan_content_public(&episode.content, "agent-memory_store")
        {
            Some(record) => {
                let matched = record.matched.clone();
                crate::quarantine::mark_quarantine(&mut episode.metadata, &record);
                Some(matched)
            }
            None => None,
        };

        match self.manager.append_episode(episode.clone()).await {
            Ok(id) => {
                let base = format!(
                    "Episodic memory stored successfully (ID: {}, session: {})",
                    id, session_key
                );
                match quarantine_notice {
                    Some(matched) => {
                        let what = if matched.is_empty() {
                            "安全规则".to_string()
                        } else {
                            matched.join(", ")
                        };
                        MemoryToolResult::ok(format!(
                            "{base}\n[记忆隔离] 该内容命中记忆投毒检测（{what}），\
                             已隔离入库：不参与召回，等待人工放行。"
                        ))
                    }
                    None => MemoryToolResult::ok(base),
                }
            }
            Err(e) => MemoryToolResult::err(format!("failed to store episodic memory: {}", e)),
        }
    }

    async fn store_graph(&self, args: &serde_json::Value) -> MemoryToolResult {
        let mut results = Vec::new();

        // Store entity if provided
        let entity_name = args["entity_name"].as_str().unwrap_or("").to_string();
        if !entity_name.is_empty() {
            let entity_type = args["entity_type"]
                .as_str()
                .unwrap_or("concept")
                .to_string();

            let properties: std::collections::BTreeMap<String, String> = args["entity_properties"]
                .as_object()
                .map(|obj| {
                    obj.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();

            // #47 记忆投毒隔离——graph 臂命中**诚实拒绝**不落盘（v1 裁剪的
            // 刻意不对称：图结构没有可隔离的「条目元数据」位——triple 无章
            // 可盖，半吊子隔离比拒绝更危险）。
            let mut scan_text = format!("{entity_name}\n{entity_type}");
            for v in properties.values() {
                scan_text.push('\n');
                scan_text.push_str(v);
            }
            if let Some(record) = self
                .manager
                .scan_content_public(&scan_text, "agent-memory_store")
            {
                return MemoryToolResult::err(format!(
                    "[记忆隔离] 图记忆内容命中记忆投毒检测（{}），已拒绝写入：\
                     图结构无隔离位，命中内容不落盘（可改写内容后重试）。",
                    if record.matched.is_empty() {
                        "安全规则".to_string()
                    } else {
                        record.matched.join(", ")
                    }
                ));
            }

            let entity = crate::graph::GraphEntity {
                name: entity_name.clone(),
                typ: entity_type.clone(),
                properties,
                created_at: chrono::Local::now(),
            };

            match self.manager.upsert_entity(entity).await {
                Ok(()) => {
                    results.push(format!("Entity stored: {} ({})", entity_name, entity_type));
                }
                Err(e) => {
                    return MemoryToolResult::err(format!("failed to store entity: {}", e));
                }
            }
        }

        // Store triple if provided
        let subject = args["triple_subject"].as_str().unwrap_or("").to_string();
        let predicate = args["triple_predicate"].as_str().unwrap_or("").to_string();
        let object = args["triple_object"].as_str().unwrap_or("").to_string();

        if !subject.is_empty() && !predicate.is_empty() && !object.is_empty() {
            // #47：triple 臂同款诚实拒绝（扫描三元组拼接文本）。
            let scan_text = format!("{subject}\n{predicate}\n{object}");
            if let Some(record) = self
                .manager
                .scan_content_public(&scan_text, "agent-memory_store")
            {
                return MemoryToolResult::err(format!(
                    "[记忆隔离] 图三元组命中记忆投毒检测（{}），已拒绝写入：\
                     图结构无隔离位，命中内容不落盘（可改写内容后重试）。",
                    if record.matched.is_empty() {
                        "安全规则".to_string()
                    } else {
                        record.matched.join(", ")
                    }
                ));
            }

            let confidence = args["confidence"].as_f64().unwrap_or(1.0);
            // BUG-20261209-031: 越界钳回 [0,1]（schema 文档域）——旧形态把
            // 0.0/负值反转成 1.0（最大置信），显式零置信被存成满置信。
            let confidence = if confidence.is_finite() {
                confidence.clamp(0.0, 1.0)
            } else {
                1.0
            };

            let triple = GraphTriple::new(subject.clone(), predicate.clone(), object.clone())
                .with_confidence(confidence);

            match self.manager.add_triple(triple).await {
                Ok(()) => {
                    results.push(format!(
                        "Triple stored: {} --[{}]--> {}",
                        subject, predicate, object
                    ));
                }
                Err(e) => {
                    return MemoryToolResult::err(format!("failed to store triple: {}", e));
                }
            }
        }

        if results.is_empty() {
            return MemoryToolResult::err(
                "for graph memory, provide entity_name and/or triple_subject+triple_predicate+triple_object",
            );
        }

        MemoryToolResult::ok(format!("Graph memory stored:\n{}", results.join("\n")))
    }

    // -- memory_forget -------------------------------------------------------

    async fn execute_forget(&self, args: &serde_json::Value) -> MemoryToolResult {
        let action = args["action"].as_str().unwrap_or("").to_string();
        if action.is_empty() {
            return MemoryToolResult::err("action is required");
        }

        // （加固）：delete_by_id 目标
        // 分诊（批准前只读）——general 条目（keyword/向量存储，dreaming 谱系
        // 所在）走「forget + 级联归档派生」路径；否则维持原 episodic
        // delete_by_id。preview 必须在批准前列出将连带归档的派生条目。
        let forget_id = args["id"].as_str().unwrap_or("").to_string();
        // `get()` 命中 ≠ 通用记忆条目——`append_episode`
        // 会把 episodic 记录以同 id 写入向量镜像，`get()` 的向量侧 fallback
        // 能看见它；此前分类只判 `is_some()`，episodic 目标被误送进
        // forget_with_cascade：级联只删向量镜像，episodic 本体（SQLite/文件）
        // 永不清除，却向用户报告「已删除」。episodic 必须走 episodic 专删
        // 通路（delete_by_id 分支的另一半），分类处按 typ 分流。
        let general_target = action == "delete_by_id"
            && !forget_id.is_empty()
            && match self.manager.get(&forget_id).await.unwrap_or(None) {
                Some(e) => e.typ != crate::types::MemoryType::Episodic,
                None => false,
            };
        let derived_preview: Vec<(String, String)> = if general_target {
            self.manager
                .list_derived_of(&forget_id)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|e| (e.id.clone(), e.content))
                .collect()
        } else {
            Vec::new()
        };

        // Approval gate — never bypassed by YOLO/auto (enforced by the gate impl).
        let mut forget_preview = format!("forget memory (action={}", action);
        if let Some(s) = args["session_key"].as_str() {
            forget_preview.push_str(&format!(", session={}", s));
        }
        if let Some(i) = args["id"].as_str() {
            forget_preview.push_str(&format!(", id={}", i));
        }
        if general_target {
            forget_preview.push_str("; 目标为一般记忆条目");
            if derived_preview.is_empty() {
                forget_preview.push_str("; 无 merge 派生条目需连带处理");
            } else {
                forget_preview.push_str(&format!(
                    "; 将连带归档 {} 条 merge 派生条目:",
                    derived_preview.len()
                ));
                for (id, content) in &derived_preview {
                    forget_preview.push_str(&format!(
                        "\n  - [{}] {}",
                        id,
                        truncate_text(content, 60)
                    ));
                }
            }
        }
        forget_preview.push(')');
        if !self.check_forget_approved(&forget_preview).await {
            return MemoryToolResult::err(
                "memory_forget denied: pending human approval (not approved)",
            );
        }

        match action.as_str() {
            "delete_session" => {
                let session_key = args["session_key"].as_str().unwrap_or("").to_string();
                if session_key.is_empty() {
                    return MemoryToolResult::err(
                        "session_key is required for delete_session action",
                    );
                }

                match self.manager.delete_episode_session(&session_key).await {
                    Ok(count) => MemoryToolResult::ok(format!(
                        "Session '{}' deleted successfully ({} episodes removed)",
                        session_key, count
                    )),
                    Err(e) => MemoryToolResult::err(format!("failed to delete session: {}", e)),
                }
            }

            "cleanup" => {
                // 上界钳制（R735 数字恐慌面）：older_than_days 是模型参数
                // （提示词注入可携带任意 u64）——`as i64` 回绕成负值会让
                // cutoff 落到未来（一次调用全删情景记忆+向量库），≥1.07e14
                // 的值直接 Duration::days panic。钳到 100 年上界（单一真相
                // 源 time_bounds::MAX_AGE_DAYS），正常取值恒等。
                let older_than_days = (args["older_than_days"].as_u64().unwrap_or(90) as usize)
                    .min(nemesis_utils::time_bounds::MAX_AGE_DAYS as usize);
                if older_than_days == 0 {
                    return MemoryToolResult::err("older_than_days must be at least 1");
                }

                match self.manager.cleanup_episodic(older_than_days).await {
                    Ok(removed) => MemoryToolResult::ok(format!(
                        "Cleanup completed: removed {} episodes older than {} days",
                        removed, older_than_days
                    )),
                    Err(e) => MemoryToolResult::err(format!("cleanup failed: {}", e)),
                }
            }

            "delete_entity" => {
                let entity_name = args["entity_name"].as_str().unwrap_or("").to_string();
                if entity_name.is_empty() {
                    return MemoryToolResult::err(
                        "entity_name is required for delete_entity action",
                    );
                }

                match self.manager.delete_graph_entity(&entity_name).await {
                    Ok(()) => MemoryToolResult::ok(format!(
                        "Entity '{}' and all related triples deleted",
                        entity_name
                    )),
                    Err(e) => MemoryToolResult::err(format!("failed to delete entity: {}", e)),
                }
            }

            "delete_by_id" => {
                let id = args["id"].as_str().unwrap_or("").to_string();
                if id.is_empty() {
                    return MemoryToolResult::err(
                        "id is required for delete_by_id action. Use memory_search to find the ID first.",
                    );
                }

                // general 条目 → forget + 级联归档 merge 派生条目（归档
                // 非删除；graph 层不级联——诚实边界见 manager 注释）。
                if general_target {
                    return match self.manager.forget_with_cascade(&id).await {
                        Ok(report) => {
                            if !report.source_deleted && report.archived_derived.is_empty() {
                                MemoryToolResult::ok(format!(
                                    "No memory entry found with ID '{}'. It may have already been deleted.",
                                    id
                                ))
                            } else {
                                let mut msg = format!("Memory entry '{}' deleted successfully", id);
                                if !report.archived_derived.is_empty() {
                                    msg.push_str(&format!(
                                        "; {} 条 merge 派生条目已连带归档（归档非删除）: {}",
                                        report.archived_derived.len(),
                                        report
                                            .archived_derived
                                            .iter()
                                            .map(|(i, _)| i.as_str())
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    ));
                                }
                                MemoryToolResult::ok(msg)
                            }
                        }
                        Err(e) => MemoryToolResult::err(format!("failed to delete by ID: {}", e)),
                    };
                }

                match self.manager.delete_by_id(&id).await {
                    Ok(true) => {
                        MemoryToolResult::ok(format!("Memory entry '{}' deleted successfully", id))
                    }
                    Ok(false) => MemoryToolResult::ok(format!(
                        "No memory entry found with ID '{}'. It may have already been deleted.",
                        id
                    )),
                    Err(e) => MemoryToolResult::err(format!("failed to delete by ID: {}", e)),
                }
            }

            _ => MemoryToolResult::err(format!(
                "unknown action: {} (use 'delete_session', 'cleanup', 'delete_entity', or 'delete_by_id')",
                action
            )),
        }
    }

    // -- memory_list ---------------------------------------------------------

    async fn execute_list(&self, args: &serde_json::Value) -> MemoryToolResult {
        let list_type = args["list_type"].as_str().unwrap_or("status").to_string();

        match list_type.as_str() {
            "status" => self.list_status().await,
            "episodes" => self.list_episodes(args).await,
            "graph_query" => self.list_graph_query(args).await,
            "graph_related" => self.list_graph_related(args).await,
            _ => MemoryToolResult::err(format!("unknown list_type: {}", list_type)),
        }
    }

    async fn list_status(&self) -> MemoryToolResult {
        let mut output = String::from("## Memory Store Status\n\n");

        // Episodic status
        match self.manager.episodic_stats().await {
            Ok((session_count, episode_count)) => {
                output.push_str("### Episodic Memory\n");
                output.push_str(&format!("- Sessions: {}\n", session_count));
                output.push_str(&format!("- Total episodes: {}\n", episode_count));
                // List session keys
                if let Ok(sessions) = self.manager.list_episodic_sessions().await
                    && !sessions.is_empty()
                {
                    output.push_str("- Session keys:\n");
                    for sk in &sessions {
                        output.push_str(&format!("  - {}\n", sk));
                    }
                }
                output.push('\n');
            }
            Err(_) => {
                output.push_str("### Episodic Memory\n- Not available\n\n");
            }
        }

        // Graph status
        match self.manager.graph_stats().await {
            Ok((entity_count, triple_count)) => {
                output.push_str("### Knowledge Graph\n");
                output.push_str(&format!("- Entities: {}\n", entity_count));
                output.push_str(&format!("- Triples: {}\n", triple_count));
            }
            Err(_) => {
                output.push_str("### Knowledge Graph\n- Not available\n");
            }
        }

        MemoryToolResult::ok(output)
    }

    async fn list_episodes(&self, args: &serde_json::Value) -> MemoryToolResult {
        let session_key = args["session_key"].as_str().unwrap_or("").to_string();
        if session_key.is_empty() {
            return MemoryToolResult::err("session_key is required for episodes listing");
        }

        let limit = args["limit"].as_u64().unwrap_or(10).min(50) as usize;
        let limit = if limit == 0 { 10 } else { limit };

        match self.manager.get_recent_episodes(&session_key, limit).await {
            Ok(episodes) => {
                if episodes.is_empty() {
                    return MemoryToolResult::ok(format!(
                        "No episodes found for session: {}",
                        session_key
                    ));
                }

                let mut output = format!(
                    "### Recent Episodes for {} ({} results)\n\n",
                    session_key,
                    episodes.len()
                );
                for (i, ep) in episodes.iter().enumerate() {
                    output.push_str(&format!(
                        "{}. [{}] {}: {}\n",
                        i + 1,
                        ep.timestamp.format("%Y-%m-%d %H:%M"),
                        ep.role,
                        truncate_text(&ep.content, 200)
                    ));
                    if !ep.tags.is_empty() {
                        output.push_str(&format!("   Tags: {}\n", ep.tags.join(", ")));
                    }
                }

                MemoryToolResult::ok(output)
            }
            Err(e) => MemoryToolResult::err(format!("failed to list episodes: {}", e)),
        }
    }

    async fn list_graph_query(&self, args: &serde_json::Value) -> MemoryToolResult {
        let subject = args["subject"].as_str().unwrap_or("").to_string();
        let predicate = args["predicate"].as_str().unwrap_or("").to_string();
        let object = args["object"].as_str().unwrap_or("").to_string();

        match self
            .manager
            .query_graph_triples(&subject, &predicate, &object)
            .await
        {
            Ok(triples) => {
                if triples.is_empty() {
                    return MemoryToolResult::ok("No matching triples found");
                }

                let mut output = format!("### Graph Query Results ({} triples)\n\n", triples.len());
                for (i, t) in triples.iter().enumerate() {
                    let confidence = if t.confidence > 0.0 && t.confidence < 1.0 {
                        format!(" ({:.0}%)", t.confidence * 100.0)
                    } else {
                        String::new()
                    };
                    // 同款日期戳（复核补齐，与 search graph 段一致）。
                    output.push_str(&format!(
                        "{}. [{}] {} --[{}]--> {}{}\n",
                        i + 1,
                        t.created_at.format("%Y-%m-%d"),
                        t.subject,
                        t.predicate,
                        t.object,
                        confidence
                    ));
                    if !t.metadata.is_empty() {
                        let meta_str: Vec<String> = t
                            .metadata
                            .iter()
                            .map(|(k, v)| format!("{}={}", k, v))
                            .collect();
                        output.push_str(&format!("   Metadata: {}\n", meta_str.join(", ")));
                    }
                }

                MemoryToolResult::ok(output)
            }
            Err(e) => MemoryToolResult::err(format!("query failed: {}", e)),
        }
    }

    async fn list_graph_related(&self, args: &serde_json::Value) -> MemoryToolResult {
        let entity_name = args["entity_name"].as_str().unwrap_or("").to_string();
        if entity_name.is_empty() {
            return MemoryToolResult::err("entity_name is required for graph_related listing");
        }

        let depth = args["depth"].as_u64().unwrap_or(1).min(3) as usize;
        let depth = if depth == 0 { 1 } else { depth };

        // Show entity info first
        let mut output = String::new();
        match self.manager.get_graph_entity(&entity_name).await {
            Ok(Some(entity)) => {
                output.push_str(&format!("### Entity: {}\n", entity.name));
                output.push_str(&format!("- Type: {}\n", entity.typ));
                if !entity.properties.is_empty() {
                    output.push_str("- Properties:\n");
                    for (k, v) in &entity.properties {
                        output.push_str(&format!("  - {}: {}\n", k, v));
                    }
                }
                output.push('\n');
            }
            Ok(None) => {}
            Err(_) => {}
        }

        match self.manager.get_related_triples(&entity_name, depth).await {
            Ok(triples) => {
                if triples.is_empty() {
                    return MemoryToolResult::ok(format!(
                        "No relationships found for: {}",
                        entity_name
                    ));
                }

                output.push_str(&format!(
                    "### Related to {} (depth={}, {} triples)\n\n",
                    entity_name,
                    depth,
                    triples.len()
                ));
                for (i, t) in triples.iter().enumerate() {
                    // 同款日期戳（复核补齐，与 search graph 段一致）。
                    output.push_str(&format!(
                        "{}. [{}] {} --[{}]--> {}\n",
                        i + 1,
                        t.created_at.format("%Y-%m-%d"),
                        t.subject,
                        t.predicate,
                        t.object
                    ));
                }

                MemoryToolResult::ok(output)
            }
            Err(e) => MemoryToolResult::err(format!("failed to get related entities: {}", e)),
        }
    }
}

/// Truncate text to max_len characters, adding "..." if truncated.
fn truncate_text(s: &str, max_len: usize) -> &str {
    if s.len() <= max_len {
        return s;
    }
    let boundary = if max_len > 3 { max_len - 3 } else { max_len };
    // Find a valid char boundary
    let mut end = boundary;
    while !s.is_char_boundary(end) && end > 0 {
        end -= 1;
    }
    &s[..end]
}

#[cfg(test)]
mod tests;
