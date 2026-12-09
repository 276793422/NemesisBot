use super::*;

// ===== Approval gate tests =====

/// A gate that denies every store/forget (simulates the user rejecting approval).
struct DenyGate;
#[async_trait::async_trait]
impl MemoryApprovalGate for DenyGate {
    async fn approve_store(&self, _preview: &str) -> bool {
        false
    }
    async fn approve_forget(&self, _preview: &str) -> bool {
        false
    }
}

/// A gate that approves every store/forget.
struct AllowGate;
#[async_trait::async_trait]
impl MemoryApprovalGate for AllowGate {
    async fn approve_store(&self, _preview: &str) -> bool {
        true
    }
    async fn approve_forget(&self, _preview: &str) -> bool {
        true
    }
}

/// A gate that approves everything and records the preview strings it saw
/// (BUG-20261209-031: 审批卡内容断言).
struct CapturingGate {
    previews: std::sync::Mutex<Vec<String>>,
}
#[async_trait::async_trait]
impl MemoryApprovalGate for CapturingGate {
    async fn approve_store(&self, preview: &str) -> bool {
        self.previews.lock().unwrap().push(preview.to_string());
        true
    }
    async fn approve_forget(&self, _preview: &str) -> bool {
        true
    }
}

#[tokio::test]
async fn test_store_denied_when_gate_rejects() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);
    executor.set_approval_gate(Arc::new(DenyGate));

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "episodic", "content": "x"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("denied"), "got: {}", result.content);
}

#[tokio::test]
async fn test_forget_denied_when_gate_rejects() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);
    executor.set_approval_gate(Arc::new(DenyGate));

    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "delete_session", "session_key": "s1"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("denied"), "got: {}", result.content);
}

#[tokio::test]
async fn test_store_ungated_when_no_gate_attached() {
    // Backward compat: no gate → store proceeds (must not say "denied").
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "episodic", "content": "x"}),
            "",
        )
        .await;
    assert!(
        !result.content.contains("denied"),
        "ungated store must not be denied: {}",
        result.content
    );
}

#[tokio::test]
async fn test_store_allowed_by_gate_proceeds() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);
    executor.set_approval_gate(Arc::new(AllowGate));

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "episodic", "content": "x"}),
            "",
        )
        .await;
    assert!(
        result.success,
        "allowed store should succeed: {}",
        result.content
    );
}

#[test]
fn test_memory_tool_definitions() {
    let tools = memory_tool_definitions();
    assert_eq!(tools.len(), 4);

    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert!(names.contains(&"memory_search"));
    assert!(names.contains(&"memory_store"));
    assert!(names.contains(&"memory_forget"));
    assert!(names.contains(&"memory_list"));
}

#[test]
fn test_tool_result_ok() {
    let result = MemoryToolResult::ok("Found 3 entries");
    assert!(result.success);
    assert_eq!(result.content, "Found 3 entries");
}

#[test]
fn test_tool_result_err() {
    let result = MemoryToolResult::err("Not found");
    assert!(!result.success);
    assert_eq!(result.content, "Not found");
}

#[test]
fn test_tool_definitions_have_required_fields() {
    let tools = memory_tool_definitions();
    for tool in &tools {
        assert!(!tool.name.is_empty());
        assert!(!tool.description.is_empty());
        assert!(tool.parameters.is_object());
    }
}

#[test]
fn test_truncate_text_short() {
    assert_eq!(truncate_text("hello", 10), "hello");
}

#[test]
fn test_truncate_text_long() {
    let result = truncate_text("a very long string that needs truncation", 15);
    assert!(result.len() <= 15);
    assert!(result.len() >= 12); // 15 - 3 for "..."
}

#[test]
fn test_truncate_text_exact() {
    assert_eq!(truncate_text("hello", 5), "hello");
}

#[tokio::test]
async fn test_execute_search_missing_query() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute("memory_search", &serde_json::json!({}), "")
        .await;
    assert!(!result.success);
    assert!(result.content.contains("query is required"));
}

#[tokio::test]
async fn test_execute_store_missing_type() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute("memory_store", &serde_json::json!({}), "")
        .await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("content is required for episodic memory")
    );
}

#[tokio::test]
async fn test_execute_forget_missing_action() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute("memory_forget", &serde_json::json!({}), "")
        .await;
    assert!(!result.success);
    assert!(result.content.contains("action is required"));
}

#[tokio::test]
async fn test_execute_store_episodic() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "episodic",
                "content": "User asked about Rust ownership",
                "role": "user",
                "session_key": "test-session-1"
            }),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("Episodic memory stored"));
}

#[tokio::test]
async fn test_execute_store_graph_entity() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "entity_name": "Rust",
                "entity_type": "language"
            }),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("Entity stored"));
}

#[tokio::test]
async fn test_execute_store_graph_triple() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "triple_subject": "Rust",
                "triple_predicate": "is_a",
                "triple_object": "language",
                "confidence": 0.95
            }),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("Triple stored"));
}

#[tokio::test]
async fn test_execute_list_status() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute("memory_list", &serde_json::json!({}), "")
        .await;
    assert!(result.success);
    assert!(result.content.contains("Memory Store Status"));
}

#[tokio::test]
async fn test_execute_unknown_tool() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute("unknown_tool", &serde_json::json!({}), "")
        .await;
    assert!(!result.success);
    assert!(result.content.contains("Unknown memory tool"));
}

// ============================================================
// Additional tests for missing coverage
// ============================================================

#[tokio::test]
async fn test_execute_search_valid_query() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "test query"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("test query"));
}

#[tokio::test]
async fn test_execute_search_episodic_only() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "test", "memory_type": "episodic"}),
            "",
        )
        .await;
    assert!(result.success);
    // When no episodic memories found, it says "No episodic memories found."
    assert!(result.content.contains("episodic"));
}

#[tokio::test]
async fn test_execute_search_graph_only() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "test", "memory_type": "graph"}),
            "",
        )
        .await;
    assert!(result.success);
    // When no graph entries found, it says "No knowledge graph entries found."
    assert!(result.content.contains("knowledge graph"));
}

#[tokio::test]
async fn test_execute_store_unknown_memory_type() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "unknown"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("unknown memory_type"));
}

#[tokio::test]
async fn test_store_episodic_empty_content() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "episodic", "content": ""}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("content is required"));
}

#[tokio::test]
async fn test_store_episodic_with_tags() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "episodic",
                "content": "Tagged content",
                "tags": ["rust", "ownership", "memory"],
                "session_key": "tagged-session"
            }),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("Episodic memory stored"));
}

#[tokio::test]
async fn test_store_graph_no_data_error() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "graph"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("entity_name") || result.content.contains("triple"));
}

#[tokio::test]
async fn test_execute_forget_delete_session_missing_key() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "delete_session"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("session_key is required"));
}

#[tokio::test]
async fn test_execute_forget_cleanup_zero_days_error() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "cleanup", "older_than_days": 0}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("older_than_days must be at least 1")
    );
}

#[tokio::test]
async fn test_execute_forget_unknown_action() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "unknown_action"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("unknown action"));
}

#[tokio::test]
async fn test_execute_forget_delete_entity_missing_name() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "delete_entity"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("entity_name is required"));
}

#[tokio::test]
async fn test_execute_list_episodes() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "episodes", "session_key": "test-session"}),
            "",
        )
        .await;
    assert!(result.success);
    // No episodes stored yet, should show empty result
}

#[tokio::test]
async fn test_execute_list_unknown_list_type() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "unknown_type"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("unknown list_type"));
}

#[test]
fn test_memory_tool_result_serialize_deserialize() {
    let ok_result = MemoryToolResult::ok("test content");
    let json = serde_json::to_string(&ok_result).unwrap();
    let deserialized: MemoryToolResult = serde_json::from_str(&json).unwrap();
    assert!(deserialized.success);
    assert_eq!(deserialized.content, "test content");

    let err_result = MemoryToolResult::err("error msg");
    let json = serde_json::to_string(&err_result).unwrap();
    let deserialized: MemoryToolResult = serde_json::from_str(&json).unwrap();
    assert!(!deserialized.success);
    assert_eq!(deserialized.content, "error msg");
}

#[test]
fn test_truncate_text_empty() {
    assert_eq!(truncate_text("", 10), "");
}

#[test]
fn test_truncate_text_small_max() {
    let result = truncate_text("hello", 3);
    assert!(result.len() <= 3);
}

#[test]
fn test_truncate_text_unicode_boundary() {
    let text = "hello world this is a long string";
    let result = truncate_text(text, 10);
    assert!(result.len() <= 10);
}

#[tokio::test]
async fn test_execute_search_with_limit() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "test", "limit": 5}),
            "",
        )
        .await;
    assert!(result.success);
}

#[tokio::test]
async fn test_execute_list_episodes_missing_session_key() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "episodes"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("session_key is required"));
}

#[tokio::test]
async fn test_execute_list_graph_related_missing_entity() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "graph_related"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("entity_name is required"));
}

#[tokio::test]
async fn test_store_episodic_auto_session_key() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "episodic",
                "content": "Auto session test"
            }),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("manual-"));
}

#[tokio::test]
async fn test_store_graph_entity_with_properties() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "entity_name": "Alice",
                "entity_type": "person",
                "entity_properties": {"age": "30", "city": "Tokyo"}
            }),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("Entity stored"));
}

#[tokio::test]
async fn test_store_graph_triple_with_confidence() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "triple_subject": "Alice",
                "triple_predicate": "works_at",
                "triple_object": "Company",
                "confidence": 0.85
            }),
            "",
        )
        .await;
    assert!(result.success);
}

#[tokio::test]
async fn test_store_graph_triple_zero_confidence_kept() {
    // BUG-20261209-031: 0.0 在 schema 文档域 [0,1] 内，原样保留（旧缺陷钉
    // 把 0.0/负值钳成 1.0 = 显式零置信被存成满置信；负值→0.0、>1→1.0）。
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr.clone());

    for (name, sent, expected) in [("Bob", 0.0, 0.0), ("Carol", -0.5, 0.0), ("Dave", 1.5, 1.0)] {
        let result = executor
            .execute(
                "memory_store",
                &serde_json::json!({
                    "memory_type": "graph",
                    "triple_subject": name,
                    "triple_predicate": "likes",
                    "triple_object": "Tea",
                    "confidence": sent
                }),
                "",
            )
            .await;
        assert!(result.success, "sent {}: {}", sent, result.content);
        let triples = mgr.search_graph(name, 10).await.unwrap();
        let t = triples
            .iter()
            .find(|t| t.subject == name)
            .unwrap_or_else(|| panic!("triple for {} not found", name));
        assert!(
            (t.confidence - expected).abs() < f64::EPSILON,
            "sent {} -> stored {}, want {}",
            sent,
            t.confidence,
            expected
        );
    }
}

#[tokio::test]
async fn test_store_graph_approval_preview_shows_triple_fields() {
    // BUG-20261209-031: graph 三元组写入的审批卡必须呈现 (s, p, o) 本体
    // ——旧形态一律 "(graph triple)" 占位（人审零内容盲签）。
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);
    let gate = Arc::new(CapturingGate {
        previews: std::sync::Mutex::new(Vec::new()),
    });
    executor.set_approval_gate(gate.clone());

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "triple_subject": "Alice",
                "triple_predicate": "works_at",
                "triple_object": "Company"
            }),
            "",
        )
        .await;
    assert!(result.success, "got: {}", result.content);

    let previews = gate.previews.lock().unwrap();
    assert_eq!(previews.len(), 1);
    assert!(previews[0].contains("Alice"), "got: {}", previews[0]);
    assert!(previews[0].contains("works_at"), "got: {}", previews[0]);
    assert!(previews[0].contains("Company"), "got: {}", previews[0]);
    assert!(
        !previews[0].contains("(graph triple)"),
        "got: {}",
        previews[0]
    );
}

#[tokio::test]
async fn test_store_graph_approval_preview_shows_entity_fields() {
    // BUG-20261209-031: entity 写入的审批卡呈现 name/type/properties 摘要
    //（旧形态只回显 name，properties 全盲）。
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);
    let gate = Arc::new(CapturingGate {
        previews: std::sync::Mutex::new(Vec::new()),
    });
    executor.set_approval_gate(gate.clone());

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "entity_name": "Alice",
                "entity_type": "person",
                "entity_properties": {"city": "Tokyo"}
            }),
            "",
        )
        .await;
    assert!(result.success, "got: {}", result.content);

    let previews = gate.previews.lock().unwrap();
    assert_eq!(previews.len(), 1);
    assert!(
        previews[0].contains("entity Alice (person"),
        "got: {}",
        previews[0]
    );
    assert!(previews[0].contains("city=Tokyo"), "got: {}", previews[0]);
}

#[tokio::test]
async fn test_execute_search_unknown_memory_type_errors() {
    // BUG-20261209-031: memory_search 未知 memory_type 诚实报错（旧形态
    // 跳过全部三段输出空结果仍 success，模型误报「没有记忆」）。
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "x", "memory_type": "semantic"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(
        result.content.contains("unknown memory_type"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_store_degenerate_calls_skip_approval() {
    // BUG-20261209-031: 形状预检前置——无内容可写的调用直接报错，审批卡
    // 不被触发（CapturingGate 零记录）。
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);
    let gate = Arc::new(CapturingGate {
        previews: std::sync::Mutex::new(Vec::new()),
    });
    executor.set_approval_gate(gate.clone());

    // graph 无 entity 无 triple
    let r1 = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "graph"}),
            "",
        )
        .await;
    assert!(!r1.success);
    // episodic 空 content
    let r2 = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "episodic", "content": ""}),
            "",
        )
        .await;
    assert!(!r2.success);
    // 未知 memory_type
    let r3 = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "unknown"}),
            "",
        )
        .await;
    assert!(!r3.success);

    let previews = gate.previews.lock().unwrap();
    assert!(
        previews.is_empty(),
        "degenerate calls must not consume approval cards, got: {:?}",
        previews
    );
}

// ============================================================
// Additional coverage tests
// ============================================================

#[tokio::test]
async fn test_execute_store_episodic_with_role() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "episodic",
                "content": "Assistant helped with code",
                "role": "assistant",
                "session_key": "role-session"
            }),
            "",
        )
        .await;
    assert!(result.success);
}

#[tokio::test]
async fn test_execute_forget_delete_session_valid() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    // First store something
    executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "episodic",
                "content": "test content",
                "session_key": "delete-session"
            }),
            "",
        )
        .await;

    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({
                "action": "delete_session",
                "session_key": "delete-session"
            }),
            "",
        )
        .await;
    assert!(result.success);
}

#[tokio::test]
async fn test_execute_forget_cleanup_valid() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({
                "action": "cleanup",
                "older_than_days": 30
            }),
            "",
        )
        .await;
    assert!(result.success);
}

#[tokio::test]
async fn test_execute_forget_delete_entity_valid() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    // First store an entity
    executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "entity_name": "DeleteMe",
                "entity_type": "test"
            }),
            "",
        )
        .await;

    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({
                "action": "delete_entity",
                "entity_name": "DeleteMe"
            }),
            "",
        )
        .await;
    assert!(result.success);
}

#[tokio::test]
async fn test_execute_forget_delete_triple_missing_fields() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({
                "action": "delete_triple"
            }),
            "",
        )
        .await;
    assert!(!result.success);
}

#[tokio::test]
async fn test_execute_list_graph_query() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    // Store a triple first
    executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "triple_subject": "Rust",
                "triple_predicate": "is_a",
                "triple_object": "language",
                "confidence": 0.95
            }),
            "",
        )
        .await;

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "graph_query", "subject": "Rust"}),
            "",
        )
        .await;
    assert!(result.success);
}

#[tokio::test]
async fn test_execute_list_graph_related() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    // Store entity and triple first
    executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "entity_name": "Rust",
                "entity_type": "language"
            }),
            "",
        )
        .await;
    executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "triple_subject": "Rust",
                "triple_predicate": "is_a",
                "triple_object": "language"
            }),
            "",
        )
        .await;

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "graph_related", "entity_name": "Rust"}),
            "",
        )
        .await;
    assert!(result.success);
}

#[tokio::test]
async fn test_execute_list_episodes_with_data() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    // Store some episodes first
    for i in 0..3 {
        executor
            .execute(
                "memory_store",
                &serde_json::json!({
                    "memory_type": "episodic",
                    "content": format!("Episode {}", i),
                    "session_key": "ep-session",
                    "tags": ["test"]
                }),
                "",
            )
            .await;
    }

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({
                "list_type": "episodes",
                "session_key": "ep-session",
                "limit": 5
            }),
            "",
        )
        .await;
    assert!(result.success);
}

#[tokio::test]
async fn test_execute_list_graph_query_empty() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "graph_query"}),
            "",
        )
        .await;
    assert!(result.success);
}

#[tokio::test]
async fn test_execute_search_with_stored_data() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    // Store episodic memory
    executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "episodic",
                "content": "Rust ownership model discussion",
                "session_key": "search-session"
            }),
            "",
        )
        .await;

    // Search for it
    let result = executor
        .execute("memory_search", &serde_json::json!({"query": "Rust"}), "")
        .await;
    assert!(result.success);
}

#[test]
fn test_truncate_text_multibyte() {
    // Test with multibyte unicode chars
    let text = "hello world this is a test string for truncation";
    let result = truncate_text(text, 20);
    assert!(result.len() <= 20);
}

#[test]
fn test_memory_tool_serialize() {
    let tool = MemoryTool {
        name: "test".into(),
        description: "desc".into(),
        parameters: serde_json::json!({"type": "object"}),
    };
    let json = serde_json::to_string(&tool).unwrap();
    assert!(json.contains("test"));
}

#[test]
fn test_memory_tool_deserialize() {
    let json = r#"{"name":"x","description":"d","parameters":{"type":"object"}}"#;
    let tool: MemoryTool = serde_json::from_str(json).unwrap();
    assert_eq!(tool.name, "x");
}

#[tokio::test]
async fn test_execute_search_zero_limit() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "test", "limit": 0}),
            "",
        )
        .await;
    // limit=0 should be treated as default (10)
    assert!(result.success);
}

#[tokio::test]
async fn test_execute_list_episodes_zero_limit() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({
                "list_type": "episodes",
                "session_key": "test",
                "limit": 0
            }),
            "",
        )
        .await;
    // limit=0 should be treated as 10
    assert!(result.success);
}

#[tokio::test]
async fn test_execute_list_graph_related_with_depth() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({
                "list_type": "graph_related",
                "entity_name": "Test",
                "depth": 3
            }),
            "",
        )
        .await;
    assert!(result.success);
}

// --- Additional coverage tests ---

#[tokio::test]
async fn test_execute_store_episodic_auto_session_key() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    // No session_key provided - should generate one with "manual-" prefix
    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "episodic",
                "content": "Auto session test"
            }),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("manual-"));
}

#[tokio::test]
async fn test_execute_store_episodic_with_tags() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "episodic",
                "content": "Tagged content",
                "session_key": "tag-session",
                "tags": ["rust", "memory", "test"]
            }),
            "",
        )
        .await;
    assert!(result.success);

    // Now list episodes to verify tags appear
    let list_result = executor
        .execute(
            "memory_list",
            &serde_json::json!({
                "list_type": "episodes",
                "session_key": "tag-session"
            }),
            "",
        )
        .await;
    assert!(list_result.success);
    assert!(list_result.content.contains("rust"));
}

#[tokio::test]
async fn test_execute_store_graph_missing_entity_and_triple() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    // Neither entity_name nor triple_subject provided
    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "graph"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("entity_name") || result.content.contains("triple"));
}

#[tokio::test]
async fn test_execute_forget_verify_action_required() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute("memory_forget", &serde_json::json!({}), "")
        .await;
    assert!(!result.success);
    assert!(result.content.contains("action is required"));
}

#[tokio::test]
async fn test_execute_forget_delete_entry() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    // Store something first
    let store_result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "episodic",
                "content": "Will be forgotten",
                "session_key": "forget-session"
            }),
            "",
        )
        .await;
    assert!(store_result.success);

    // Delete the session
    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({
                "action": "delete_session",
                "session_key": "forget-session"
            }),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("deleted"));
}

#[tokio::test]
async fn test_execute_forget_session_missing_key() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "delete_session"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("session_key is required"));
}

#[tokio::test]
async fn test_execute_list_graph_query_with_results() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    // Store a triple first
    executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "triple_subject": "Go",
                "triple_predicate": "is_a",
                "triple_object": "language"
            }),
            "",
        )
        .await;

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({
                "list_type": "graph_query",
                "subject": "Go"
            }),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("Go"));
}

#[tokio::test]
async fn test_execute_list_status_type() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "status"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("Memory Store"));
}

#[test]
fn test_truncate_text_boundary_char() {
    let text = "hello world";
    let result = truncate_text(text, 5);
    assert!(result.len() <= 5);
}

#[test]
fn test_memory_tool_result_serialization_roundtrip() {
    let ok_result = MemoryToolResult::ok("test data");
    let json = serde_json::to_string(&ok_result).unwrap();
    let restored: MemoryToolResult = serde_json::from_str(&json).unwrap();
    assert!(restored.success);
    assert_eq!(restored.content, "test data");

    let err_result = MemoryToolResult::err("error msg");
    let json = serde_json::to_string(&err_result).unwrap();
    let restored: MemoryToolResult = serde_json::from_str(&json).unwrap();
    assert!(!restored.success);
}

#[tokio::test]
async fn test_execute_search_graph_with_results() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    // Store a graph entity and triple first
    executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "entity_name": "Python",
                "entity_type": "language"
            }),
            "",
        )
        .await;
    executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "triple_subject": "Python",
                "triple_predicate": "is_a",
                "triple_object": "language"
            }),
            "",
        )
        .await;

    // Search graph specifically
    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "Python", "memory_type": "graph"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("Python"));
}

#[tokio::test]
async fn test_execute_store_unknown_type() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "unknown_type"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("unknown memory_type"));
}

#[tokio::test]
async fn test_execute_store_missing_memory_type() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute("memory_store", &serde_json::json!({}), "")
        .await;
    assert!(!result.success);
    assert!(result.content.contains("required"));
}

#[tokio::test]
async fn test_execute_store_episodic_missing_content() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "episodic"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("content is required"));
}

#[tokio::test]
async fn test_execute_list_invalid_list_type() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "unknown_list_type"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(result.content.contains("nknown list_type") || result.content.contains("invalid"));
}

#[tokio::test]
async fn test_execute_list_missing_list_type() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute("memory_list", &serde_json::json!({}), "")
        .await;
    // Missing list_type may default to summary
    assert!(result.success || result.content.contains("required"));
}

#[tokio::test]
async fn test_execute_search_all_types() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    // Store episodic memory
    executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "episodic",
                "content": "Rust ownership discussion",
                "session_key": "search-all"
            }),
            "",
        )
        .await;

    // Search with memory_type=all
    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "Rust", "memory_type": "all"}),
            "",
        )
        .await;
    assert!(result.success);
}

// ============================================================
// UT — Tool executor with vector store (3 tests)
// ============================================================

#[tokio::test]
// Ignored (ONNX): requires plugin_onnx.dll in target/{debug,release}/plugins/
// AND the embedding model (model.onnx + tokenizer.json, all-MiniLM--v2) under
// test-data/memory-e2e/ or crates/nemesis-memory/models/. ONNX Runtime can't
// re-init after free → MUST run single-threaded. Setup + run:
//   bash test-tools/plugin-onnx-test/scripts/setup-test.sh # downloads model (~90MB)
//   cargo test -p nemesis-memory -- --ignored --test-threads=1 <test_name>
#[ignore]
async fn test_execute_store_and_search_with_vector_store() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    let vs_config = crate::vector::test_fixture::plugin_store_config(
        &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
    )
    .expect("plugin DLL + model files required");
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();
    let executor = MemoryToolExecutor::new(mgr);

    // Store via tool
    executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "episodic",
                "content": "vector store roundtrip test content",
                "session_key": "vs-test"
            }),
            "",
        )
        .await;

    // Search via tool (default memory_type="all" → includes vector store semantic search)
    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "roundtrip"}),
            "",
        )
        .await;
    assert!(result.success, "search should succeed: {}", result.content);
    // Vector store should find the stored episodic content via semantic search
    assert!(
        result.content.contains("vector store roundtrip"),
        "semantic search should find the stored episodic content, got: {}",
        result.content
    );

    // Do NOT call mgr.close() — shared fixture must not be released
}

#[tokio::test]
// Ignored (ONNX): requires plugin_onnx.dll in target/{debug,release}/plugins/
// AND the embedding model (model.onnx + tokenizer.json, all-MiniLM--v2) under
// test-data/memory-e2e/ or crates/nemesis-memory/models/. ONNX Runtime can't
// re-init after free → MUST run single-threaded. Setup + run:
//   bash test-tools/plugin-onnx-test/scripts/setup-test.sh # downloads model (~90MB)
//   cargo test -p nemesis-memory -- --ignored --test-threads=1 <test_name>
#[ignore]
async fn test_execute_list_with_vector_store_entries() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    let vs_config = crate::vector::test_fixture::plugin_store_config(
        &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
    )
    .expect("plugin DLL + model files required");
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();
    let executor = MemoryToolExecutor::new(mgr);

    // Store multiple entries
    for i in 0..3 {
        executor
            .execute(
                "memory_store",
                &serde_json::json!({
                    "memory_type": "episodic",
                    "content": format!("entry number {}", i),
                    "session_key": "list-test"
                }),
                "",
            )
            .await;
    }

    // List status
    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "status"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(result.content.contains("Memory Store Status"));

    // Do NOT call mgr.close() — shared fixture must not be released
}

#[tokio::test]
// Ignored (ONNX): requires plugin_onnx.dll in target/{debug,release}/plugins/
// AND the embedding model (model.onnx + tokenizer.json, all-MiniLM--v2) under
// test-data/memory-e2e/ or crates/nemesis-memory/models/. ONNX Runtime can't
// re-init after free → MUST run single-threaded. Setup + run:
//   bash test-tools/plugin-onnx-test/scripts/setup-test.sh # downloads model (~90MB)
//   cargo test -p nemesis-memory -- --ignored --test-threads=1 <test_name>
#[ignore]
async fn test_execute_forget_removes_from_vector_store() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    let vs_config = crate::vector::test_fixture::plugin_store_config(
        &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
    )
    .expect("plugin DLL + model files required");
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();
    let executor = MemoryToolExecutor::new(mgr);

    // Store an entry
    let store_result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "episodic",
                "content": "will be forgotten",
                "session_key": "forget-test"
            }),
            "",
        )
        .await;
    assert!(store_result.success);

    // Forget the session
    let forget_result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({
                "action": "delete_session",
                "session_key": "forget-test"
            }),
            "",
        )
        .await;
    assert!(forget_result.success);

    // Search should no longer find it
    let search_result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "forgotten"}),
            "",
        )
        .await;
    assert!(search_result.success);

    // Do NOT call mgr.close() — shared fixture must not be released
}

// ============================================================
// coverage: failing-backend error branches + display arms
// ============================================================

use crate::episodic::{Episode, EpisodicStore};
use crate::graph::{GraphEntity, GraphQueryResult, GraphStore, GraphTriple};
use crate::store::MemoryStore;
use crate::types::{MemoryType, SearchResult};

/// General store with configurable query/delete behavior.
struct ConfigurableStore {
    query_err: bool,
    delete_result: Result<bool, String>,
}

#[async_trait::async_trait]
impl MemoryStore for ConfigurableStore {
    async fn store(&self, _entry: crate::types::Entry) -> Result<String, String> {
        Ok("id-1".to_string())
    }
    async fn query(
        &self,
        _query: &str,
        _memory_type: Option<MemoryType>,
        _limit: usize,
    ) -> Result<SearchResult, String> {
        if self.query_err {
            Err("store query boom".to_string())
        } else {
            Ok(SearchResult {
                entries: Vec::new(),
                total: 0,
            })
        }
    }
    async fn get(&self, _id: &str) -> Result<Option<crate::types::Entry>, String> {
        Ok(None)
    }
    async fn delete(&self, _id: &str) -> Result<bool, String> {
        self.delete_result.clone()
    }
    async fn list(
        &self,
        _memory_type: Option<MemoryType>,
        _limit: usize,
        _offset: usize,
    ) -> Result<Vec<crate::types::Entry>, String> {
        Ok(Vec::new())
    }
    async fn close(&self) -> Result<(), String> {
        Ok(())
    }
}

/// Episodic store with configurable failure / canned delete_by_id result.
struct ConfigurableEpisodic {
    err: bool,
    delete_by_id_result: Result<bool, String>,
}

#[async_trait::async_trait]
impl EpisodicStore for ConfigurableEpisodic {
    async fn append(&self, _episode: Episode) -> Result<String, String> {
        if self.err {
            Err("episodic append boom".to_string())
        } else {
            Ok("ep-1".to_string())
        }
    }
    async fn get_session(&self, _session_key: &str) -> Result<Vec<Episode>, String> {
        if self.err {
            Err("episodic get_session boom".to_string())
        } else {
            Ok(Vec::new())
        }
    }
    async fn get_recent(&self, _session_key: &str, _limit: usize) -> Result<Vec<Episode>, String> {
        if self.err {
            Err("episodic get_recent boom".to_string())
        } else {
            Ok(Vec::new())
        }
    }
    async fn search(&self, _query: &str, _limit: usize) -> Result<Vec<Episode>, String> {
        if self.err {
            Err("episodic search boom".to_string())
        } else {
            Ok(Vec::new())
        }
    }
    async fn delete_session(&self, _session_key: &str) -> Result<usize, String> {
        if self.err {
            Err("episodic delete_session boom".to_string())
        } else {
            Ok(0)
        }
    }
    async fn delete_by_id(&self, _id: &str) -> Result<bool, String> {
        if self.err {
            Err("episodic delete_by_id boom".to_string())
        } else {
            self.delete_by_id_result.clone()
        }
    }
    async fn cleanup(&self, _older_than_days: usize) -> Result<usize, String> {
        if self.err {
            Err("episodic cleanup boom".to_string())
        } else {
            Ok(0)
        }
    }
    async fn list_sessions(&self) -> Result<Vec<String>, String> {
        if self.err {
            Err("episodic list_sessions boom".to_string())
        } else {
            Ok(Vec::new())
        }
    }
    async fn session_count(&self) -> Result<usize, String> {
        if self.err {
            Err("episodic session_count boom".to_string())
        } else {
            Ok(0)
        }
    }
    async fn episode_count(&self) -> Result<usize, String> {
        if self.err {
            Err("episodic episode_count boom".to_string())
        } else {
            Ok(0)
        }
    }
}

/// Graph store with configurable failure.
struct ConfigurableGraph {
    err: bool,
}

#[async_trait::async_trait]
impl GraphStore for ConfigurableGraph {
    async fn add_triple(&self, _triple: GraphTriple) -> Result<(), String> {
        if self.err {
            Err("graph add_triple boom".to_string())
        } else {
            Ok(())
        }
    }
    async fn upsert_entity(&self, _entity: GraphEntity) -> Result<(), String> {
        if self.err {
            Err("graph upsert_entity boom".to_string())
        } else {
            Ok(())
        }
    }
    async fn remove_triple(
        &self,
        _subject: &str,
        _predicate: &str,
        _object: &str,
    ) -> Result<bool, String> {
        Ok(false)
    }
    async fn get_entity(&self, _name: &str) -> Result<Option<GraphEntity>, String> {
        if self.err {
            Err("graph get_entity boom".to_string())
        } else {
            Ok(None)
        }
    }
    async fn query_bfs(
        &self,
        _start_entity: &str,
        _max_depth: usize,
    ) -> Result<GraphQueryResult, String> {
        Ok(GraphQueryResult {
            paths: Vec::new(),
            entities: Vec::new(),
        })
    }
    async fn list_triples(&self, _entity: &str) -> Result<Vec<GraphTriple>, String> {
        Ok(Vec::new())
    }
    async fn search(&self, _query: &str, _limit: usize) -> Result<Vec<GraphTriple>, String> {
        if self.err {
            Err("graph search boom".to_string())
        } else {
            Ok(Vec::new())
        }
    }
    async fn delete_entity(&self, _name: &str) -> Result<(), String> {
        if self.err {
            Err("graph delete_entity boom".to_string())
        } else {
            Ok(())
        }
    }
    async fn query_triples(
        &self,
        _subject: &str,
        _predicate: &str,
        _object: &str,
    ) -> Result<Vec<GraphTriple>, String> {
        if self.err {
            Err("graph query_triples boom".to_string())
        } else {
            Ok(Vec::new())
        }
    }
    async fn get_related(
        &self,
        _entity_name: &str,
        _depth: usize,
    ) -> Result<Vec<GraphTriple>, String> {
        if self.err {
            Err("graph get_related boom".to_string())
        } else {
            Ok(Vec::new())
        }
    }
    async fn entity_count(&self) -> Result<usize, String> {
        if self.err {
            Err("graph entity_count boom".to_string())
        } else {
            Ok(0)
        }
    }
    async fn triple_count(&self) -> Result<usize, String> {
        if self.err {
            Err("graph triple_count boom".to_string())
        } else {
            Ok(0)
        }
    }
}

/// Build a manager from configurable backends.
fn manager_with_backends(
    store: ConfigurableStore,
    episodic: ConfigurableEpisodic,
    graph: ConfigurableGraph,
) -> Arc<MemoryManager> {
    Arc::new(MemoryManager::with_backends(
        Arc::new(store),
        Arc::new(episodic),
        Arc::new(graph),
    ))
}

fn ok_backends() -> (ConfigurableStore, ConfigurableEpisodic, ConfigurableGraph) {
    (
        ConfigurableStore {
            query_err: false,
            delete_result: Ok(false),
        },
        ConfigurableEpisodic {
            err: false,
            delete_by_id_result: Ok(false),
        },
        ConfigurableGraph { err: false },
    )
}

#[tokio::test]
async fn test_search_semantic_error_branch_reports_error() {
    let (store, epi, g) = ok_backends();
    let store = ConfigurableStore {
        query_err: true,
        ..store
    };
    let mgr = manager_with_backends(store, epi, g);
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "rust", "memory_type": "all"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result
            .content
            .contains("Semantic search error: store query boom"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_search_episodic_error_branch_reports_error() {
    let (store, epi, g) = ok_backends();
    let epi = ConfigurableEpisodic { err: true, ..epi };
    let mgr = manager_with_backends(store, epi, g);
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "rust", "memory_type": "all"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result
            .content
            .contains("Episodic search error: episodic search boom"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_search_graph_error_branch_reports_error() {
    let (store, epi, _g) = ok_backends();
    let mgr = manager_with_backends(store, epi, ConfigurableGraph { err: true });
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "rust", "memory_type": "all"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result
            .content
            .contains("Graph search error: graph search boom"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_store_episodic_error_branch() {
    let (store, epi, g) = ok_backends();
    let epi = ConfigurableEpisodic { err: true, ..epi };
    let mgr = manager_with_backends(store, epi, g);
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "episodic", "content": "hello"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("failed to store episodic memory: episodic append boom"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_store_graph_entity_error_branch() {
    let (store, epi, _g) = ok_backends();
    let mgr = manager_with_backends(store, epi, ConfigurableGraph { err: true });
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({"memory_type": "graph", "entity_name": "rust", "entity_type": "language"}), ""
        )
        .await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("failed to store entity: graph upsert_entity boom"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_store_graph_triple_error_branch() {
    let (store, epi, _g) = ok_backends();
    let mgr = manager_with_backends(store, epi, ConfigurableGraph { err: true });
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "triple_subject": "a",
                "triple_predicate": "relates",
                "triple_object": "b"
            }),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("failed to store triple: graph add_triple boom"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_forget_delete_session_error_branch() {
    let (store, epi, g) = ok_backends();
    let epi = ConfigurableEpisodic { err: true, ..epi };
    let mgr = manager_with_backends(store, epi, g);
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "delete_session", "session_key": "s1"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(
        result.content.contains("failed to delete session:"),
        "got: {}",
        result.content
    );
    assert!(result.content.contains("boom"), "got: {}", result.content);
}

#[tokio::test]
async fn test_forget_cleanup_error_branch() {
    let (store, epi, g) = ok_backends();
    let epi = ConfigurableEpisodic { err: true, ..epi };
    let mgr = manager_with_backends(store, epi, g);
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "cleanup", "older_than_days": 30}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(
        result.content.contains("cleanup failed:"),
        "got: {}",
        result.content
    );
    assert!(result.content.contains("boom"), "got: {}", result.content);
}

#[tokio::test]
async fn test_forget_delete_entity_error_branch() {
    let (store, epi, _g) = ok_backends();
    let mgr = manager_with_backends(store, epi, ConfigurableGraph { err: true });
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "delete_entity", "entity_name": "rust"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("failed to delete entity: graph delete_entity boom"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_forget_delete_by_id_true_branch() {
    let (store, _epi, g) = ok_backends();
    let epi = ConfigurableEpisodic {
        err: false,
        delete_by_id_result: Ok(true),
    };
    let mgr = manager_with_backends(store, epi, g);
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "delete_by_id", "id": "ep-42"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result.content.contains("'ep-42' deleted successfully"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_forget_delete_by_id_false_branch() {
    let (store, epi, g) = ok_backends();
    let mgr = manager_with_backends(store, epi, g);
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "delete_by_id", "id": "missing"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result
            .content
            .contains("No memory entry found with ID 'missing'"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_forget_delete_by_id_error_branch() {
    let (store, _epi, g) = ok_backends();
    let epi = ConfigurableEpisodic {
        err: false,
        delete_by_id_result: Err("delete_by_id boom".to_string()),
    };
    let mgr = manager_with_backends(store, epi, g);
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "delete_by_id", "id": "ep-1"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("failed to delete by ID: delete_by_id boom"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_list_status_reports_episodic_and_graph_unavailable() {
    let (store, _epi, _g) = ok_backends();
    let mgr = manager_with_backends(
        store,
        ConfigurableEpisodic {
            err: true,
            delete_by_id_result: Ok(false),
        },
        ConfigurableGraph { err: true },
    );
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "status"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result
            .content
            .contains("### Episodic Memory\n- Not available"),
        "got: {}",
        result.content
    );
    assert!(
        result
            .content
            .contains("### Knowledge Graph\n- Not available"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_list_episodes_error_branch() {
    let (store, epi, g) = ok_backends();
    let epi = ConfigurableEpisodic { err: true, ..epi };
    let mgr = manager_with_backends(store, epi, g);
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "episodes", "session_key": "s1"}),
            "",
        )
        .await;
    assert!(!result.success);
    // （#47 隔离批）get_recent_episodes 改为 get_session 全读 + 先过滤再取
    // 尾窗（隔离 episode 不占窗口槽位）——错误面文本随内部调用路径同源更新。
    assert!(
        result
            .content
            .contains("failed to list episodes: episodic get_session boom"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_list_graph_related_error_branch() {
    let (store, epi, _g) = ok_backends();
    let mgr = manager_with_backends(store, epi, ConfigurableGraph { err: true });
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "graph_related", "entity_name": "rust"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("failed to get related entities: graph get_related boom"),
        "got: {}",
        result.content
    );
}

// ---- Happy-path display arms against a real manager ----

#[tokio::test]
async fn test_search_displays_semantic_results_with_score_and_tags() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));

    let entry =
        crate::types::Entry::new(MemoryType::LongTerm, "alpha beta gamma delta".to_string())
            .with_tags(vec!["rust".to_string(), "lang".to_string()]);
    mgr.store(entry).await.unwrap();

    let executor = MemoryToolExecutor::new(mgr.clone());
    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "alpha", "memory_type": "all"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result.content.contains("### Semantic Memories (1 results)"),
        "got: {}",
        result.content
    );
    assert!(
        result.content.contains("Tags: rust, lang"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_search_displays_episodic_tags() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));

    let episode = Episode {
        id: "ep-1".to_string(),
        session_key: "s-tags".to_string(),
        role: "user".to_string(),
        content: "unique-zephyr-content".to_string(),
        timestamp: chrono::Local::now(),
        metadata: std::collections::BTreeMap::new(),
        tags: vec!["tag-a".to_string(), "tag-b".to_string()],
    };
    mgr.append_episode(episode).await.unwrap();

    let executor = MemoryToolExecutor::new(mgr.clone());
    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "zephyr", "memory_type": "all"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result.content.contains("Tags: tag-a, tag-b"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_search_displays_graph_confidence() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));

    let triple = GraphTriple::new(
        "rustlang".to_string(),
        "used-for".to_string(),
        "systems".to_string(),
    )
    .with_confidence(0.5);
    mgr.add_triple(triple).await.unwrap();

    let executor = MemoryToolExecutor::new(mgr.clone());
    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "rustlang", "memory_type": "graph"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result.content.contains("rustlang --[used-for]--> systems"),
        "got: {}",
        result.content
    );
    assert!(
        result.content.contains("(confidence: 50%)"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_list_status_shows_session_keys() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));

    let episode = Episode {
        id: "ep-9".to_string(),
        session_key: "sess-keys".to_string(),
        role: "assistant".to_string(),
        content: "hello".to_string(),
        timestamp: chrono::Local::now(),
        metadata: std::collections::BTreeMap::new(),
        tags: Vec::new(),
    };
    mgr.append_episode(episode).await.unwrap();

    let executor = MemoryToolExecutor::new(mgr.clone());
    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "status"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result.content.contains("- Session keys:"),
        "got: {}",
        result.content
    );
    assert!(
        result.content.contains("sess-keys"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_list_graph_query_displays_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));

    let mut triple = GraphTriple::new(
        "src-meta".to_string(),
        "links".to_string(),
        "dst-meta".to_string(),
    );
    triple
        .metadata
        .insert("source".to_string(), "wiki".to_string());
    mgr.add_triple(triple).await.unwrap();

    let executor = MemoryToolExecutor::new(mgr.clone());
    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "graph_query", "subject": "src-meta"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result.content.contains("Metadata: source=wiki"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_list_graph_related_entity_with_properties_and_triples() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));

    let mut entity = GraphEntity::new("ent-props".to_string(), "tool".to_string());
    entity
        .properties
        .insert("license".to_string(), "MIT".to_string());
    mgr.upsert_entity(entity).await.unwrap();
    mgr.add_triple(GraphTriple::new(
        "ent-props".to_string(),
        "part-of".to_string(),
        "suite".to_string(),
    ))
    .await
    .unwrap();

    let executor = MemoryToolExecutor::new(mgr.clone());
    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "graph_related", "entity_name": "ent-props"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result.content.contains("### Entity: ent-props"),
        "got: {}",
        result.content
    );
    assert!(
        result.content.contains("license: MIT"),
        "got: {}",
        result.content
    );
    assert!(
        result.content.contains("ent-props --[part-of]--> suite"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn test_list_graph_related_unknown_entity_reports_no_relations() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "graph_related", "entity_name": "ghost"}),
            "",
        )
        .await;
    assert!(result.success);
    assert!(
        result.content.contains("No relationships found for: ghost"),
        "got: {}",
        result.content
    );
}

#[test]
fn test_truncate_text_walks_back_to_char_boundary() {
    // Multi-byte chars force the boundary walk (max_len <= 3 branch).
    let s = "a你好";
    assert_eq!(truncate_text(s, 2), "a");
    // max_len > 3 branch: boundary = max_len - 3 may land mid-char.
    let s2 = "abc你好世界";
    let out = truncate_text(s2, 4);
    assert!(out.chars().count() <= 4);
    // No truncation needed.
    assert_eq!(truncate_text("short", 200), "short");
}

// ---- coverage: forget-action validation + status listing ----

#[tokio::test]
async fn delete_by_id_requires_an_id() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "delete_by_id"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(
        result.content.contains("id is required for delete_by_id"),
        "got: {}",
        result.content
    );
}

#[tokio::test]
async fn list_status_reports_fresh_manager_counts() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr);

    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "status"}),
            "",
        )
        .await;
    assert!(result.success, "status listing must succeed");
}

// ---------------------------------------------------------------------------
// AGT 覆盖率批次：execute_search 结果格式化循环（既有测试的
// mock store 全部返回空结果，循环从未执行——正分与零分双臂一起钉）；
// memory_list/graph_query 后端 Err → "query failed" 透传臂。
// ---------------------------------------------------------------------------

/// AGT mock：query 返回固定两条目（0.75 / 0.0 分），其余操作走 Err 占位。
use crate::types::{Entry, ScoredEntry};

struct AgtScoreStore;

#[async_trait::async_trait]
impl MemoryStore for AgtScoreStore {
    async fn store(&self, _entry: Entry) -> Result<String, String> {
        Ok("agt-id".into())
    }
    async fn query(
        &self,
        _query: &str,
        _memory_type: Option<MemoryType>,
        _limit: usize,
    ) -> Result<SearchResult, String> {
        let mk = |id: &str, content: &str, score: f64| ScoredEntry {
            entry: Entry {
                id: id.to_string(),
                typ: MemoryType::LongTerm,
                content: content.to_string(),
                metadata: Default::default(),
                tags: Vec::new(),
                score: Some(score),
                created_at: chrono::Local::now(),
                updated_at: chrono::Local::now(),
            },
            score,
        };
        Ok(SearchResult {
            entries: vec![
                mk("id-hi", "high relevance doc", 0.75),
                mk("id-zero", "zero score doc", 0.0),
            ],
            total: 2,
        })
    }
    async fn get(&self, _id: &str) -> Result<Option<Entry>, String> {
        Ok(None)
    }
    async fn delete(&self, _id: &str) -> Result<bool, String> {
        Ok(false)
    }
    async fn list(
        &self,
        _memory_type: Option<MemoryType>,
        _limit: usize,
        _offset: usize,
    ) -> Result<Vec<Entry>, String> {
        Ok(Vec::new())
    }
    async fn close(&self) -> Result<(), String> {
        Ok(())
    }
}

#[tokio::test]
async fn agt_search_output_formats_positive_and_zero_scores() {
    let mgr = MemoryManager::with_backends(
        std::sync::Arc::new(AgtScoreStore),
        std::sync::Arc::new(ConfigurableEpisodic {
            err: false,
            delete_by_id_result: Ok(false),
        }),
        std::sync::Arc::new(ConfigurableGraph { err: false }),
    );
    let executor = MemoryToolExecutor::new(std::sync::Arc::new(mgr));
    let result = executor
        .execute("memory_search", &serde_json::json!({"query": "doc"}), "")
        .await;
    assert!(result.success);
    // 正分条目 → "[75%]" 后缀（score > 0.0 臂）
    assert!(result.content.contains("[75%]"), "got: {}", result.content);
    // 零分条目 → 无百分号后缀（else 臂）；日期戳 [YYYY-MM-DD] 在场
    // （created_at 恒有值 = 恒带前缀，无回落分支）。
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let expected_zero = format!("[ID: id-zero] [{today}] zero score doc");
    assert!(
        result.content.contains(&expected_zero),
        "expected `{expected_zero}` in: {}",
        result.content
    );
}

#[tokio::test]
async fn agt_list_graph_query_backend_error_reports_query_failed() {
    let (store, epi, _g) = ok_backends();
    let mgr = manager_with_backends(store, epi, ConfigurableGraph { err: true });
    let executor = MemoryToolExecutor::new(mgr);
    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "graph_query", "subject": "rust"}),
            "",
        )
        .await;
    assert!(!result.success);
    assert!(
        result
            .content
            .contains("query failed: graph query_triples boom"),
        "got: {}",
        result.content
    );
}

// ============================================================
// graph 渲染日期戳回归锁：修复后 graph 段是
// 唯一不带日期的检索渲染面——三处（search graph 段 / graph_query /
// graph_related）补 `[YYYY-MM-DD]` 前缀（created_at 自 INIT 就在
// GraphTriple 上，纯渲染缺口，无历史裸数据）。三则端到端锁钉死
// 渲染形态，防未来重构再丢日期。
// ============================================================

/// 建 manager + 存一条三元组，返回 (executor, today, tempdir 守卫)。
/// 守卫随返回值存活到测试结束（目录生命周期盖住 store 全程，与
/// 既有测试同形态）。
async fn graph_fixture() -> (MemoryToolExecutor, String, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    let executor = MemoryToolExecutor::new(mgr.clone());
    let result = executor
        .execute(
            "memory_store",
            &serde_json::json!({
                "memory_type": "graph",
                "triple_subject": "Rust",
                "triple_predicate": "is_a",
                "triple_object": "language"
            }),
            "",
        )
        .await;
    assert!(result.success, "triple store failed: {}", result.content);
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    (executor, today, dir)
}

#[tokio::test]
async fn agt_search_graph_render_carries_created_at_date() {
    let (executor, today, _dir) = graph_fixture().await;
    let result = executor
        .execute(
            "memory_search",
            &serde_json::json!({"query": "rust", "memory_type": "graph"}),
            "",
        )
        .await;
    assert!(result.success, "{}", result.content);
    let expected = format!("1. [{today}] Rust --[is_a]--> language");
    assert!(
        result.content.contains(&expected),
        "graph 段渲染必须带日期前缀，expected `{expected}` in: {}",
        result.content
    );
}

#[tokio::test]
async fn agt_list_graph_query_render_carries_created_at_date() {
    let (executor, today, _dir) = graph_fixture().await;
    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "graph_query", "subject": "Rust"}),
            "",
        )
        .await;
    assert!(result.success, "{}", result.content);
    let expected = format!("1. [{today}] Rust --[is_a]--> language");
    assert!(
        result.content.contains(&expected),
        "graph_query 渲染必须带日期前缀，expected `{expected}` in: {}",
        result.content
    );
}

#[tokio::test]
async fn agt_list_graph_related_render_carries_created_at_date() {
    let (executor, today, _dir) = graph_fixture().await;
    let result = executor
        .execute(
            "memory_list",
            &serde_json::json!({"list_type": "graph_related", "entity_name": "Rust"}),
            "",
        )
        .await;
    assert!(result.success, "{}", result.content);
    let expected = format!("1. [{today}] Rust --[is_a]--> language");
    assert!(
        result.content.contains(&expected),
        "graph_related 渲染必须带日期前缀，expected `{expected}` in: {}",
        result.content
    );
}

// R735 回归锁：memory_forget cleanup 的 older_than_days 是模型参数
// （提示词注入可携带任意 u64）——u64::MAX 修复前回绕成 -1 使 cutoff
// 落未来（一次调用全删情景记忆+向量库）。工具入口钳到
// time_bounds::MAX_AGE_DAYS 后必须诚实成功且不清数据。
#[tokio::test]
async fn r735_forget_cleanup_u64_max_days_success_without_wipe() {
    let dir = tempfile::tempdir().unwrap();
    let config = crate::manager::Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));
    mgr.append_episode(crate::episodic::Episode::new(
        "s1".into(),
        "user".into(),
        "keep me".into(),
    ))
    .await
    .unwrap();
    let executor = MemoryToolExecutor::new(mgr.clone());

    let result = executor
        .execute(
            "memory_forget",
            &serde_json::json!({"action": "cleanup", "older_than_days": u64::MAX}),
            "",
        )
        .await;
    assert!(result.success, "got: {}", result.content);

    let sessions = mgr.get_session("s1").await.unwrap();
    assert_eq!(sessions.len(), 1, "u64::MAX 不得清掉现存会话");
}
