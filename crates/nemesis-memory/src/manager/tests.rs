use super::*;

// ===================================================================
// Non-ignored tests (basic memory, no plugin required)
// ===================================================================

#[tokio::test]
async fn unified_store_and_search() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // Store an entry.
    let entry = Entry::new(
        MemoryType::LongTerm,
        "Paris is the capital of France".to_string(),
    );
    let id = mgr.store_entry(entry).await.unwrap();

    // Search for it.
    let results = mgr.search("Paris", None, 10).await.unwrap();
    assert_eq!(results.total, 1);
    assert_eq!(results.entries[0].entry.id, id);
}

#[tokio::test]
async fn unified_forget_and_list() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let e1 = Entry::new(MemoryType::ShortTerm, "temp note 1".to_string());
    let e2 = Entry::new(MemoryType::LongTerm, "important fact".to_string());
    let id1 = mgr.store_entry(e1).await.unwrap();
    let _id2 = mgr.store_entry(e2).await.unwrap();

    // List all.
    let all = mgr.list(None, 10, 0).await.unwrap();
    assert_eq!(all.len(), 2);

    // Forget one.
    let removed = mgr.forget(&id1).await.unwrap();
    assert!(removed);

    let remaining = mgr.list(None, 10, 0).await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].content, "important fact");
}

#[tokio::test]
async fn unified_graph_operations() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.upsert_entity(GraphEntity::new("tokio".into(), "crate".into()))
        .await
        .unwrap();
    mgr.upsert_entity(GraphEntity::new("runtime".into(), "concept".into()))
        .await
        .unwrap();
    mgr.add_triple(GraphTriple::new(
        "tokio".into(),
        "provides".into(),
        "runtime".into(),
    ))
    .await
    .unwrap();

    let result = mgr.query_graph("tokio", 2).await.unwrap();
    assert_eq!(result.paths.len(), 1);
    assert_eq!(result.paths[0][0].object, "runtime");
    assert_eq!(result.entities.len(), 2);
}

#[tokio::test]
async fn unified_store_episodic_helper() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let id = mgr
        .store_episodic("sess-1", "user", "What is Rust?")
        .await
        .unwrap();
    assert!(!id.is_empty());

    let results = mgr.search("Rust", None, 10).await.unwrap();
    assert_eq!(results.total, 1);
}

#[tokio::test]
async fn unified_store_fact_helper() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let id = mgr
        .store_fact("Rust was created by Mozilla", vec!["rust".to_string()])
        .await
        .unwrap();
    assert!(!id.is_empty());

    let results = mgr.search("Mozilla", None, 10).await.unwrap();
    assert_eq!(results.total, 1);
}

#[tokio::test]
async fn unified_graph_search() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.add_triple(GraphTriple::new(
        "rust".into(),
        "is_a".into(),
        "language".into(),
    ))
    .await
    .unwrap();
    mgr.add_triple(GraphTriple::new(
        "python".into(),
        "is_a".into(),
        "language".into(),
    ))
    .await
    .unwrap();

    let results = mgr.search_graph("rust", 10).await.unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].subject, "rust");
}

#[tokio::test]
async fn unified_graph_delete_entity() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.upsert_entity(GraphEntity::new("rust".into(), "language".into()))
        .await
        .unwrap();
    mgr.add_triple(GraphTriple::new(
        "rust".into(),
        "is_a".into(),
        "language".into(),
    ))
    .await
    .unwrap();

    mgr.delete_graph_entity("rust").await.unwrap();

    let entity = mgr.get_graph_entity("rust").await.unwrap();
    assert!(entity.is_none());
}

#[tokio::test]
async fn unified_graph_get_related() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.add_triple(GraphTriple::new("a".into(), "rel".into(), "b".into()))
        .await
        .unwrap();
    mgr.add_triple(GraphTriple::new("b".into(), "rel".into(), "c".into()))
        .await
        .unwrap();

    let related = mgr.get_related_triples("a", 2).await.unwrap();
    assert!(related.len() >= 2);
}

#[tokio::test]
async fn unified_graph_stats() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.upsert_entity(GraphEntity::new("x".into(), "thing".into()))
        .await
        .unwrap();
    mgr.add_triple(GraphTriple::new("x".into(), "has".into(), "y".into()))
        .await
        .unwrap();

    let (entities, triples) = mgr.graph_stats().await.unwrap();
    assert_eq!(entities, 1);
    assert_eq!(triples, 1);
}

#[tokio::test]
async fn unified_query_semantic_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.store_fact("The Eiffel Tower is in Paris", vec![])
        .await
        .unwrap();

    let results = mgr.query_semantic("Eiffel", 5).await.unwrap();
    assert_eq!(results.total, 1);
}

// -- New tests for enabled flag and missing methods --------------------

#[tokio::test]
async fn test_is_enabled_default() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);
    assert!(mgr.is_enabled());
}

#[tokio::test]
async fn test_close_disables_manager() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);
    assert!(mgr.is_enabled());

    mgr.close().await.unwrap();
    assert!(!mgr.is_enabled());
}

#[tokio::test]
async fn test_disabled_store_is_noop() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // Store one entry before disabling.
    mgr.store_entry(Entry::new(MemoryType::LongTerm, "before".to_string()))
        .await
        .unwrap();

    mgr.close().await.unwrap();

    // Store when disabled returns empty string.
    let id = mgr
        .store_entry(Entry::new(MemoryType::LongTerm, "after".to_string()))
        .await
        .unwrap();
    assert!(id.is_empty());

    // Query when disabled returns empty.
    let result = mgr.search("before", None, 10).await.unwrap();
    assert_eq!(result.total, 0);

    // Get when disabled returns None.
    let got = mgr.get("anything").await.unwrap();
    assert!(got.is_none());

    // Delete when disabled returns false.
    let deleted = mgr.delete("anything").await.unwrap();
    assert!(!deleted);
}

#[tokio::test]
async fn test_query_alias() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.store_entry(Entry::new(
        MemoryType::LongTerm,
        "query alias test".to_string(),
    ))
    .await
    .unwrap();

    let result = mgr.query("alias", None, 10).await.unwrap();
    assert_eq!(result.total, 1);
}

#[tokio::test]
async fn test_delete_alias() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let id = mgr
        .store_entry(Entry::new(
            MemoryType::LongTerm,
            "delete alias test".to_string(),
        ))
        .await
        .unwrap();

    let deleted = mgr.delete(&id).await.unwrap();
    assert!(deleted);

    let got = mgr.get(&id).await.unwrap();
    assert!(got.is_none());
}

#[tokio::test]
async fn test_forget_removes_vector_mirror() {
    // BUG-2 回归锁：forget/delete 此前只删 keyword store，
    // 向量镜像残留 → get 落 keyword→vector fallback 仍召回已「遗忘」条目。
    // 桩 embed（恒值向量，相似度恒 1.0）免 ONNX 插件依赖，非忽略可跑。
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let embed: crate::vector::EmbeddingFunc = Box::new(|_: &str| Ok(vec![0.1_f32; 8]));
    let vs_config = crate::vector::StoreConfig {
        storage_path: dir
            .path()
            .join("vector")
            .join("vs.jsonl")
            .to_string_lossy()
            .to_string(),
        ..Default::default()
    };
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();
    // 镜像写入总开关必须显式打开：init_*_with_embed 只装 store 不置 flag，
    // 生产形态由 init_vector_store_from_config 置位；测试显式对齐生产形态，
    // 否则镜像从未写入、断言空转（对快照无判别力）。
    mgr.set_vector_enabled(true);

    let id = mgr
        .store_fact("Berlin is the capital of Germany", vec![])
        .await
        .unwrap();

    // 前置（自验）：语义搜索（vector 优先）能召回 = 镜像确实在；
    // 前置不成立时此处响亮失败，杜绝空转通过。
    let pre = mgr.search("Berlin", None, 10).await.unwrap();
    assert!(
        pre.entries.iter().any(|e| e.entry.id == id),
        "precondition: vector mirror must be searchable before forget"
    );
    assert!(mgr.get(&id).await.unwrap().is_some());

    // forget：必须双删（keyword 主删 + 向量镜像清理）。
    assert!(mgr.forget(&id).await.unwrap());

    // 核心断言：keyword 已删后 get 走向量 fallback 不得再召回
    // （修复前此处 Some = BUG-2 症状）。
    assert!(mgr.get(&id).await.unwrap().is_none());
}

#[tokio::test]
// Ignored (ONNX): requires plugin_onnx.dll in target/{debug,release}/plugins/
// AND the embedding model (model.onnx + tokenizer.json, all-MiniLM--v2) under
// test-data/memory-e2e/ or crates/nemesis-memory/models/. ONNX Runtime can't
// re-init after free → MUST run single-threaded. Setup + run:
//   bash test-tools/plugin-onnx-test/scripts/setup-test.sh # downloads model (~90MB)
//   cargo test -p nemesis-memory -- --ignored --test-threads=1 <test_name>
#[ignore]
async fn test_init_vector_store() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // Before init, query_semantic falls back to keyword search.
    mgr.store_fact("Rust is memory safe", vec![]).await.unwrap();
    let results = mgr.query_semantic("Rust", 5).await.unwrap();
    assert_eq!(results.total, 1);

    // Init vector store with shared plugin fixture
    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    let vs_config = crate::vector::test_fixture::plugin_store_config(
        &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
    )
    .expect("plugin DLL + model files required");
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();

    // query_semantic now uses vector store. The previously stored entry
    // is in the LocalStore, not the VectorStore, so we get 0 results
    // from the vector path.
    let vs_results = mgr.query_semantic("Rust", 5).await.unwrap();
    assert_eq!(vs_results.total, 0); // vector store is empty

    // Do NOT call mgr.close() — shared fixture must not be released
}

#[tokio::test]
async fn test_new_with_jsonl() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new_with_jsonl(&config).await.unwrap();
    assert!(mgr.is_enabled());

    let id = mgr
        .store_entry(Entry::new(
            MemoryType::LongTerm,
            "jsonl persisted".to_string(),
        ))
        .await
        .unwrap();

    let got = mgr.get(&id).await.unwrap().unwrap();
    assert_eq!(got.content, "jsonl persisted");

    // Verify the file exists.
    let store_path = dir.path().join("memory").join("store.jsonl");
    assert!(store_path.exists());
}

#[tokio::test]
async fn test_new_with_jsonl_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let id = {
        let mgr = MemoryManager::new_with_jsonl(&config).await.unwrap();
        let entry = Entry::new(MemoryType::LongTerm, "survives restart".to_string());
        mgr.store_entry(entry).await.unwrap()
    };

    // Re-create manager -- should reload from disk.
    let mgr2 = MemoryManager::new_with_jsonl(&config).await.unwrap();
    let got = mgr2.get(&id).await.unwrap().unwrap();
    assert_eq!(got.content, "survives restart");
}

#[tokio::test]
// Ignored (ONNX): requires plugin_onnx.dll in target/{debug,release}/plugins/
// AND the embedding model (model.onnx + tokenizer.json, all-MiniLM--v2) under
// test-data/memory-e2e/ or crates/nemesis-memory/models/. ONNX Runtime can't
// re-init after free → MUST run single-threaded. Setup + run:
//   bash test-tools/plugin-onnx-test/scripts/setup-test.sh # downloads model (~90MB)
//   cargo test -p nemesis-memory -- --ignored --test-threads=1 <test_name>
#[ignore]
async fn test_vector_store_adapter_stores_and_queries() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // Init vector store with shared plugin fixture
    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    let vs_config = crate::vector::test_fixture::plugin_store_config(
        &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
    )
    .expect("plugin DLL + model files required");
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();

    // Store an entry - should go to both keyword and vector stores
    let id = mgr
        .store_fact(
            "Berlin is the capital of Germany",
            vec!["geography".to_string()],
        )
        .await
        .unwrap();
    assert!(!id.is_empty());

    // Query via search should find it through the vector store path
    let results = mgr.search("Berlin", None, 10).await.unwrap();
    assert_eq!(results.total, 1);
    assert_eq!(
        results.entries[0].entry.content,
        "Berlin is the capital of Germany"
    );

    // Get should find it in vector store
    let got = mgr.get(&id).await.unwrap();
    assert!(got.is_some());
    assert_eq!(got.unwrap().content, "Berlin is the capital of Germany");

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
async fn test_vector_store_adapter_query_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // Store entry BEFORE vector store init (only in keyword store)
    let _id_before = mgr
        .store_fact("Tokyo is the capital of Japan", vec![])
        .await
        .unwrap();

    // Init vector store with shared plugin fixture
    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    let vs_config = crate::vector::test_fixture::plugin_store_config(
        &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
    )
    .expect("plugin DLL + model files required");
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();

    // Store entry AFTER vector store init (in both stores)
    let _id_after = mgr
        .store_fact("Paris is the capital of France", vec![])
        .await
        .unwrap();

    // Search should find entries from both stores (vector store falls
    // through to keyword store when vector returns empty for "Tokyo")
    let results = mgr.search("Tokyo", None, 10).await.unwrap();
    assert!(results.total >= 1);

    // Do NOT call mgr.close() — shared fixture must not be released
}

// ============================================================
// Additional tests for missing coverage
// ============================================================

#[test]
fn test_config_new() {
    let config = Config::new("/tmp/test-data");
    assert_eq!(config.data_dir, PathBuf::from("/tmp/test-data"));
}

#[test]
fn test_parse_memory_type_from_str_all_variants() {
    assert_eq!(
        parse_memory_type_from_str("short_term"),
        MemoryType::ShortTerm
    );
    assert_eq!(
        parse_memory_type_from_str("long_term"),
        MemoryType::LongTerm
    );
    assert_eq!(parse_memory_type_from_str(""), MemoryType::LongTerm);
    assert_eq!(parse_memory_type_from_str("episodic"), MemoryType::Episodic);
    assert_eq!(parse_memory_type_from_str("graph"), MemoryType::Graph);
    assert_eq!(parse_memory_type_from_str("daily"), MemoryType::Daily);
    assert_eq!(parse_memory_type_from_str("unknown"), MemoryType::LongTerm);
    assert_eq!(parse_memory_type_from_str("RANDOM"), MemoryType::LongTerm);
}

#[tokio::test]
async fn test_get_returns_none_for_missing() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let got = mgr.get("nonexistent").await.unwrap();
    assert!(got.is_none());
}

#[tokio::test]
async fn test_forget_returns_false_for_missing() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let removed = mgr.forget("nonexistent").await.unwrap();
    assert!(!removed);
}

#[tokio::test]
async fn test_list_empty() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let entries = mgr.list(None, 10, 0).await.unwrap();
    assert!(entries.is_empty());
}

#[tokio::test]
async fn test_list_with_type_filter() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.store_entry(Entry::new(MemoryType::LongTerm, "long term".to_string()))
        .await
        .unwrap();
    mgr.store_entry(Entry::new(MemoryType::ShortTerm, "short term".to_string()))
        .await
        .unwrap();

    let long = mgr.list(Some(MemoryType::LongTerm), 10, 0).await.unwrap();
    assert_eq!(long.len(), 1);
    assert_eq!(long[0].content, "long term");
}

#[tokio::test]
async fn test_list_with_pagination() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    for i in 0..10 {
        mgr.store_entry(Entry::new(MemoryType::LongTerm, format!("entry {}", i)))
            .await
            .unwrap();
    }

    let page1 = mgr.list(None, 3, 0).await.unwrap();
    assert!(page1.len() <= 3);

    let page2 = mgr.list(None, 3, 3).await.unwrap();
    assert!(page2.len() <= 3);
}

#[tokio::test]
async fn test_episodic_operations() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // Append episodes
    let ep1 = Episode::new("s1".into(), "user".into(), "hello".into());
    let ep2 = Episode::new("s1".into(), "assistant".into(), "hi there".into());
    let ep3 = Episode::new("s2".into(), "user".into(), "other session".into());
    mgr.append_episode(ep1).await.unwrap();
    mgr.append_episode(ep2).await.unwrap();
    mgr.append_episode(ep3).await.unwrap();

    // Get session
    let sessions = mgr.get_session("s1").await.unwrap();
    assert_eq!(sessions.len(), 2);

    // Get recent
    let recent = mgr.get_recent_episodes("s1", 1).await.unwrap();
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].content, "hi there");

    // Search
    let found = mgr.search_episodic("hello", 10).await.unwrap();
    assert_eq!(found.len(), 1);

    // Stats
    let (session_count, episode_count) = mgr.episodic_stats().await.unwrap();
    assert_eq!(session_count, 2);
    assert_eq!(episode_count, 3);

    // Delete session
    let deleted = mgr.delete_episode_session("s1").await.unwrap();
    assert_eq!(deleted, 2);

    let remaining = mgr.get_session("s1").await.unwrap();
    assert!(remaining.is_empty());
}

#[tokio::test]
async fn test_episodic_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // Old episode
    let mut old = Episode::new("old-sess".into(), "user".into(), "old content".into());
    old.timestamp = chrono::Local::now() - chrono::Duration::days(10);
    mgr.append_episode(old).await.unwrap();

    // Recent episode
    mgr.append_episode(Episode::new(
        "new-sess".into(),
        "user".into(),
        "new content".into(),
    ))
    .await
    .unwrap();

    let removed = mgr.cleanup_episodic(5).await.unwrap();
    assert_eq!(removed, 1);
}

#[tokio::test]
async fn test_graph_query_triples() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.add_triple(GraphTriple::new("a".into(), "knows".into(), "b".into()))
        .await
        .unwrap();
    mgr.add_triple(GraphTriple::new("c".into(), "knows".into(), "d".into()))
        .await
        .unwrap();

    let triples = mgr.query_graph_triples("a", "", "").await.unwrap();
    assert_eq!(triples.len(), 1);
    assert_eq!(triples[0].subject, "a");

    let knows = mgr.query_graph_triples("", "knows", "").await.unwrap();
    assert_eq!(knows.len(), 2);
}

#[tokio::test]
async fn test_get_episodic_store() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let _store = mgr.get_episodic_store();
    // Just verify it returns without panic
}

#[tokio::test]
async fn test_get_graph_store() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let _store = mgr.get_graph_store();
    // Just verify it returns without panic
}

#[tokio::test]
async fn test_search_disabled_returns_empty() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.store_fact("should be searchable", vec![])
        .await
        .unwrap();
    let results = mgr.search("searchable", None, 10).await.unwrap();
    assert_eq!(results.total, 1);

    mgr.close().await.unwrap();

    let results = mgr.search("searchable", None, 10).await.unwrap();
    assert_eq!(results.total, 0);
}

#[tokio::test]
async fn test_query_semantic_disabled_returns_empty() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.close().await.unwrap();

    let results = mgr.query_semantic("anything", 5).await.unwrap();
    assert_eq!(results.total, 0);
}

#[tokio::test]
async fn test_store_disabled_returns_empty_id() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.close().await.unwrap();

    let id = mgr
        .store_entry(Entry::new(MemoryType::LongTerm, "disabled".to_string()))
        .await
        .unwrap();
    assert!(id.is_empty());

    let id2 = mgr
        .store(Entry::new(MemoryType::LongTerm, "disabled".to_string()))
        .await
        .unwrap();
    assert!(id2.is_empty());
}

#[tokio::test]
async fn test_list_disabled_returns_empty() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.store_entry(Entry::new(MemoryType::LongTerm, "test".to_string()))
        .await
        .unwrap();

    mgr.close().await.unwrap();

    let entries = mgr.list(None, 10, 0).await.unwrap();
    assert!(entries.is_empty());
}

#[tokio::test]
// Ignored (ONNX): requires plugin_onnx.dll in target/{debug,release}/plugins/
// AND the embedding model (model.onnx + tokenizer.json, all-MiniLM--v2) under
// test-data/memory-e2e/ or crates/nemesis-memory/models/. ONNX Runtime can't
// re-init after free → MUST run single-threaded. Setup + run:
//   bash test-tools/plugin-onnx-test/scripts/setup-test.sh # downloads model (~90MB)
//   cargo test -p nemesis-memory -- --ignored --test-threads=1 <test_name>
#[ignore]
async fn test_append_episode_writes_to_vector_store() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    // Use low threshold so the query always matches
    let vs_config = StoreConfig {
        similarity_threshold: 0.3,
        ..crate::vector::test_fixture::plugin_store_config(
            &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
        )
        .expect("plugin DLL + model files required")
    };
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();

    // Store an episode — should write to both episodic store AND vector store
    let episode = Episode::new(
        "vs-ep-test".into(),
        "user".into(),
        "episodic vector store write test".into(),
    );
    let id = mgr.append_episode(episode).await.unwrap();
    assert!(!id.is_empty());

    // Verify: semantic search finds the episodic content via vector store
    let results = mgr.search("episodic vector store", None, 10).await.unwrap();
    assert!(
        results.entries.iter().any(|se| se
            .entry
            .content
            .contains("episodic vector store write test")),
        "vector store should contain the episodic entry, got: {:?}",
        results.entries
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
async fn test_init_vector_store_with_custom_config() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    let custom_vs_config = StoreConfig {
        similarity_threshold: 0.5,
        max_results: 5,
        storage_path: dir
            .path()
            .join("custom_vectors.jsonl")
            .to_string_lossy()
            .to_string(),
        ..crate::vector::test_fixture::plugin_store_config(
            &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
        )
        .expect("plugin DLL + model files required")
    };

    mgr.init_vector_store_with_embed(embed, custom_vs_config)
        .unwrap();

    // Store and query - use store_entry which also stores in vector store
    mgr.store_entry(Entry::new(
        MemoryType::LongTerm,
        "custom vector test".to_string(),
    ))
    .await
    .unwrap();
    let results = mgr.query_semantic("vector", 3).await.unwrap();
    assert!(results.total >= 1);

    // Do NOT call mgr.close() — shared fixture must not be released
}

#[tokio::test]
async fn test_with_backends() {
    let store = Arc::new(LocalStore::new());
    let dir = tempfile::tempdir().unwrap();
    let episodic = Arc::new(FileEpisodicStore::new(dir.path()));
    let graph = Arc::new(InMemoryGraphStore::new());

    let mgr = MemoryManager::with_backends(store, episodic, graph);
    assert!(mgr.is_enabled());

    mgr.store_fact("backend test", vec![]).await.unwrap();
    let results = mgr.search("backend", None, 10).await.unwrap();
    assert_eq!(results.total, 1);
}

#[tokio::test]
async fn test_store_entry_with_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let mut meta = BTreeMap::new();
    meta.insert("source".to_string(), "test".to_string());
    let entry = Entry::new(MemoryType::LongTerm, "metadata test".to_string()).with_metadata(meta);

    let id = mgr.store_entry(entry).await.unwrap();
    let got = mgr.get(&id).await.unwrap().unwrap();
    assert_eq!(got.metadata.get("source").unwrap(), "test");
}

#[tokio::test]
async fn test_search_with_memory_type_filter() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.store_entry(Entry::new(
        MemoryType::LongTerm,
        "long term memory".to_string(),
    ))
    .await
    .unwrap();
    mgr.store_entry(Entry::new(
        MemoryType::ShortTerm,
        "short term memory".to_string(),
    ))
    .await
    .unwrap();

    let long = mgr
        .search("memory", Some(MemoryType::LongTerm), 10)
        .await
        .unwrap();
    assert_eq!(long.total, 1);

    let short = mgr
        .search("memory", Some(MemoryType::ShortTerm), 10)
        .await
        .unwrap();
    assert_eq!(short.total, 1);
}

#[tokio::test]
async fn test_store_fact_with_tags() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let id = mgr
        .store_fact(
            "Python is interpreted",
            vec!["python".to_string(), "programming".to_string()],
        )
        .await
        .unwrap();
    let got = mgr.get(&id).await.unwrap().unwrap();
    assert!(got.tags.contains(&"python".to_string()));
    assert!(got.tags.contains(&"programming".to_string()));
}

// ============================================================
// Additional tests for 95%+ coverage
// ============================================================

#[tokio::test]
async fn test_query_semantic_zero_limit_defaults_to_five() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    for i in 0..10 {
        mgr.store_fact(&format!("fact number {} about testing", i), vec![])
            .await
            .unwrap();
    }

    // limit=0 should default to 5
    let results = mgr.query_semantic("testing", 0).await.unwrap();
    assert!(results.entries.len() <= 5);
    assert!(results.total >= 1);
}

#[tokio::test]
async fn test_store_method_delegates_to_store_entry() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // Use store() (Go-style alias) instead of store_entry()
    let entry = Entry::new(
        MemoryType::LongTerm,
        "stored via store() method".to_string(),
    );
    let id = mgr.store(entry).await.unwrap();
    assert!(!id.is_empty());

    let got = mgr.get(&id).await.unwrap().unwrap();
    assert_eq!(got.content, "stored via store() method");
}

#[tokio::test]
// Ignored (ONNX): requires plugin_onnx.dll in target/{debug,release}/plugins/
// AND the embedding model (model.onnx + tokenizer.json, all-MiniLM--v2) under
// test-data/memory-e2e/ or crates/nemesis-memory/models/. ONNX Runtime can't
// re-init after free → MUST run single-threaded. Setup + run:
//   bash test-tools/plugin-onnx-test/scripts/setup-test.sh # downloads model (~90MB)
//   cargo test -p nemesis-memory -- --ignored --test-threads=1 <test_name>
#[ignore]
async fn test_store_and_get_via_vector_store() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // Init vector store with shared plugin fixture
    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    let vs_config = crate::vector::test_fixture::plugin_store_config(
        &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
    )
    .expect("plugin DLL + model files required");
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();

    // Store via store_entry (which also stores to vector)
    let id = mgr
        .store_entry(Entry::new(
            MemoryType::LongTerm,
            "vector store entry".to_string(),
        ))
        .await
        .unwrap();

    // Get should find it in the keyword store first
    let got = mgr.get(&id).await.unwrap();
    assert!(got.is_some());
    assert_eq!(got.unwrap().content, "vector store entry");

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
async fn test_get_falls_back_to_vector_store() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    let vs_config = crate::vector::test_fixture::plugin_store_config(
        &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
    )
    .expect("plugin DLL + model files required");
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();

    // Store an entry (goes to both keyword and vector stores)
    let id = mgr
        .store_entry(Entry::new(
            MemoryType::LongTerm,
            "fallback test".to_string(),
        ))
        .await
        .unwrap();

    // Delete from keyword store only, so get must fall back to vector store
    mgr.store.delete(&id).await.unwrap();

    // get() should still find it in the vector store
    let got = mgr.get(&id).await.unwrap();
    assert!(got.is_some());
    assert_eq!(got.unwrap().content, "fallback test");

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
async fn test_search_with_vector_store_and_type_filter() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    let vs_config = crate::vector::test_fixture::plugin_store_config(
        &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
    )
    .expect("plugin DLL + model files required");
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();

    // Store entries of different types
    mgr.store_entry(Entry::new(
        MemoryType::LongTerm,
        "long term vector content".to_string(),
    ))
    .await
    .unwrap();
    mgr.store_entry(Entry::new(
        MemoryType::ShortTerm,
        "short term vector content".to_string(),
    ))
    .await
    .unwrap();

    // Search with type filter should only return matching type
    let results = mgr
        .search("vector", Some(MemoryType::LongTerm), 10)
        .await
        .unwrap();
    assert!(
        results
            .entries
            .iter()
            .all(|e| e.entry.typ == MemoryType::LongTerm)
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
async fn test_search_vector_store_falls_back_to_keyword() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // Store before vector init (only keyword store)
    mgr.store_fact("pre-vector fact about Rust", vec![])
        .await
        .unwrap();

    // Init vector store with shared plugin fixture (empty, no entries yet)
    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    let vs_config = crate::vector::test_fixture::plugin_store_config(
        &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
    )
    .expect("plugin DLL + model files required");
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();

    // Search should fall back to keyword store since vector is empty
    let results = mgr.search("Rust", None, 10).await.unwrap();
    assert!(results.total >= 1);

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
async fn test_store_to_vector_adapter_path() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // Init vector store with shared plugin fixture
    let embed =
        crate::vector::test_fixture::shared_embed_func().expect("shared plugin not available");
    let vs_config = crate::vector::test_fixture::plugin_store_config(
        &dir.path().join("vector").join("vs.jsonl").to_string_lossy(),
    )
    .expect("plugin DLL + model files required");
    mgr.init_vector_store_with_embed(embed, vs_config).unwrap();

    // Use store() method which also goes through vector adapter
    let entry = Entry::new(
        MemoryType::Episodic,
        "episodic via store method".to_string(),
    )
    .with_tags(vec!["test".to_string()])
    .with_score(0.8);
    let id = mgr.store(entry).await.unwrap();
    assert!(!id.is_empty());

    // Should be findable via get
    let got = mgr.get(&id).await.unwrap();
    assert!(got.is_some());

    // Do NOT call mgr.close() — shared fixture must not be released
}

#[tokio::test]
async fn test_store_disabled_store_method() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.close().await.unwrap();

    let id = mgr
        .store(Entry::new(MemoryType::LongTerm, "disabled".to_string()))
        .await
        .unwrap();
    assert!(id.is_empty());
}

#[tokio::test]
async fn test_forget_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let id = mgr.store_fact("will be forgotten", vec![]).await.unwrap();

    mgr.close().await.unwrap();

    let removed = mgr.forget(&id).await.unwrap();
    assert!(!removed);
}

#[tokio::test]
async fn test_list_disabled() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.store_fact("should be listed", vec![]).await.unwrap();
    mgr.close().await.unwrap();

    let entries = mgr.list(None, 10, 0).await.unwrap();
    assert!(entries.is_empty());
}

#[test]
fn test_vector_store_init_with_default_path() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // Init with None (default path) - just verify it doesn't error
    let result = mgr.init_vector_store(None);
    // May succeed or fail depending on whether an embedding model is available
    // The important thing is it doesn't panic
    let _ = result;
}

#[tokio::test]
async fn test_episodic_get_session_empty() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let episodes = mgr.get_session("nonexistent").await.unwrap();
    assert!(episodes.is_empty());
}

#[tokio::test]
async fn test_episodic_get_recent_empty() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let episodes = mgr.get_recent_episodes("nonexistent", 10).await.unwrap();
    assert!(episodes.is_empty());
}

#[tokio::test]
async fn test_graph_get_entity_nonexistent() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let entity = mgr.get_graph_entity("ghost").await.unwrap();
    assert!(entity.is_none());
}

#[tokio::test]
async fn test_graph_query_triples_all_wildcards() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.add_triple(GraphTriple::new("a".into(), "rel".into(), "b".into()))
        .await
        .unwrap();
    mgr.add_triple(GraphTriple::new("c".into(), "rel".into(), "d".into()))
        .await
        .unwrap();

    let triples = mgr.query_graph_triples("", "", "").await.unwrap();
    assert_eq!(triples.len(), 2);
}

#[tokio::test]
async fn test_get_related_triples_deep() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // a -> b -> c -> d
    mgr.add_triple(GraphTriple::new("a".into(), "next".into(), "b".into()))
        .await
        .unwrap();
    mgr.add_triple(GraphTriple::new("b".into(), "next".into(), "c".into()))
        .await
        .unwrap();
    mgr.add_triple(GraphTriple::new("c".into(), "next".into(), "d".into()))
        .await
        .unwrap();

    // Depth 3 should find all 3 hops
    let related = mgr.get_related_triples("a", 3).await.unwrap();
    assert!(related.len() >= 3);

    // Depth 1 should find only 1 hop
    let shallow = mgr.get_related_triples("a", 1).await.unwrap();
    assert!(shallow.len() < related.len());
}

#[tokio::test]
async fn test_episodic_search_no_results() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let results = mgr.search_episodic("nonexistent query", 10).await.unwrap();
    assert!(results.is_empty());
}

#[tokio::test]
async fn test_delete_episode_session_nonexistent() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let deleted = mgr.delete_episode_session("nonexistent").await.unwrap();
    assert_eq!(deleted, 0);
}

#[tokio::test]
async fn test_cleanup_episodic_nothing_old() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.append_episode(Episode::new("s1".into(), "user".into(), "fresh".into()))
        .await
        .unwrap();
    let removed = mgr.cleanup_episodic(365).await.unwrap();
    assert_eq!(removed, 0);
}

#[tokio::test]
async fn test_search_returns_scored_entries_sorted() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.store_fact("cat cat cat cat", vec![]).await.unwrap();
    mgr.store_fact("cat", vec![]).await.unwrap();
    mgr.store_fact("dog dog dog", vec![]).await.unwrap();

    let results = mgr.search("cat", None, 10).await.unwrap();
    assert!(results.total >= 2);
    // Results should be sorted by score descending
    for i in 1..results.entries.len() {
        assert!(results.entries[i - 1].score >= results.entries[i].score);
    }
}

// --- Additional coverage tests ---

#[tokio::test]
async fn test_store_multiple_and_list() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.store_fact("fact one", vec![]).await.unwrap();
    mgr.store_fact("fact two", vec![]).await.unwrap();
    mgr.store_fact("fact three", vec![]).await.unwrap();

    let entries = mgr.list(None, 2, 0).await.unwrap();
    assert_eq!(entries.len(), 2); // Limited to 2

    let all = mgr.list(None, 10, 0).await.unwrap();
    assert_eq!(all.len(), 3);
}

#[tokio::test]
async fn test_list_with_offset() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    for i in 0..5 {
        mgr.store_fact(&format!("fact {}", i), vec![])
            .await
            .unwrap();
    }

    let page = mgr.list(None, 2, 3).await.unwrap();
    assert!(page.len() <= 2);
}

#[tokio::test]
async fn test_close_and_search() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.store_fact("before close", vec![]).await.unwrap();
    mgr.close().await.unwrap();

    // After close, search should return empty results
    let results = mgr.search("before", None, 10).await.unwrap();
    assert!(results.entries.is_empty());
}

#[tokio::test]
async fn test_search_after_close_returns_empty() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.store_fact("before close", vec![]).await.unwrap();
    mgr.close().await.unwrap();

    let results = mgr.search("before", None, 10).await.unwrap();
    assert!(results.entries.is_empty());
}

#[tokio::test]
async fn test_graph_query_with_filter() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.add_triple(GraphTriple::new(
        "Go".into(),
        "is_a".into(),
        "language".into(),
    ))
    .await
    .unwrap();
    mgr.add_triple(GraphTriple::new(
        "Rust".into(),
        "is_a".into(),
        "language".into(),
    ))
    .await
    .unwrap();
    mgr.add_triple(GraphTriple::new(
        "Go".into(),
        "created_by".into(),
        "Google".into(),
    ))
    .await
    .unwrap();

    // Filter by subject
    let go_triples = mgr.query_graph_triples("Go", "", "").await.unwrap();
    assert_eq!(go_triples.len(), 2);

    // Filter by predicate
    let is_a_triples = mgr.query_graph_triples("", "is_a", "").await.unwrap();
    assert_eq!(is_a_triples.len(), 2);

    // Filter by object
    let lang_triples = mgr.query_graph_triples("", "", "language").await.unwrap();
    assert_eq!(lang_triples.len(), 2);
}

#[tokio::test]
async fn test_search_empty_query() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.store_fact("some fact", vec![]).await.unwrap();
    let results = mgr.search("", None, 10).await.unwrap();
    let _ = results;
}

#[tokio::test]
async fn test_search_by_memory_type() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let id = mgr.store_fact("long term fact", vec![]).await.unwrap();
    assert!(!id.is_empty());
}

#[tokio::test]
async fn test_double_close_safe() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.close().await.unwrap();
    // Second close should not panic
    mgr.close().await.unwrap();
}

#[tokio::test]
async fn test_append_episode_and_get_session() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let ep1 = Episode::new("s1".into(), "user".into(), "hello".into());
    let ep2 = Episode::new("s1".into(), "assistant".into(), "hi there".into());
    mgr.append_episode(ep1).await.unwrap();
    mgr.append_episode(ep2).await.unwrap();

    let episodes = mgr.get_session("s1").await.unwrap();
    assert_eq!(episodes.len(), 2);
}

#[tokio::test]
async fn test_search_episodic_with_content() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.append_episode(Episode::new(
        "s1".into(),
        "user".into(),
        "Rust memory safety".into(),
    ))
    .await
    .unwrap();
    mgr.append_episode(Episode::new(
        "s1".into(),
        "assistant".into(),
        "Rust is safe".into(),
    ))
    .await
    .unwrap();

    let results = mgr.search_episodic("Rust", 10).await.unwrap();
    assert!(results.len() >= 2);
}

// ============================================================
// Tests for with_config_dir and enhanced memory config loading
// ============================================================

#[test]
fn test_load_embedding_config_missing_file() {
    let dir = tempfile::tempdir().unwrap();
    // load_embedding_config creates default if missing
    let config = embedding_config::load_embedding_config(dir.path());
    assert!(!config.enabled);
    assert_eq!(config.active, "medium");
}

#[test]
fn test_load_embedding_config_valid() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.enhanced_memory.json");
    let content = r#"{"enabled": true, "active": "large", "models": {}}"#;
    std::fs::write(&path, content).unwrap();
    let config = embedding_config::load_embedding_config(dir.path());
    assert!(config.enabled);
    assert_eq!(config.active, "large");
}

#[test]
fn test_load_embedding_config_invalid_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.enhanced_memory.json");
    std::fs::write(&path, "not json").unwrap();
    // Invalid JSON → falls back to default
    let config = embedding_config::load_embedding_config(dir.path());
    assert!(!config.enabled);
}

#[test]
fn test_load_embedding_config_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.enhanced_memory.json");
    let content = r#"{}"#;
    std::fs::write(&path, content).unwrap();
    let config = embedding_config::load_embedding_config(dir.path());
    assert!(!config.enabled);
    assert_eq!(config.active, "medium");
}

#[test]
fn test_detect_plugin_path_returns_none() {
    // In test environment, there's no plugin DLL next to the test binary.
    let result = MemoryManager::detect_plugin_path();
    // This is environment-dependent; just ensure it doesn't panic.
    let _ = result;
}

#[test]
fn test_with_config_dir_basic_memory_no_config() {
    // No config.enhanced_memory.json → basic memory
    let data_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let mgr = MemoryManager::with_config_dir(data_dir.path(), config_dir.path());
    assert!(mgr.is_enabled());
}

#[test]
fn test_with_config_dir_disabled() {
    let data_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let path = config_dir.path().join("config.enhanced_memory.json");
    std::fs::write(&path, r#"{"enabled": false}"#).unwrap();
    let mgr = MemoryManager::with_config_dir(data_dir.path(), config_dir.path());
    assert!(mgr.is_enabled());
    // enabled=false → skip vector store init → basic memory
}

#[test]
fn test_with_config_dir_enabled_no_plugin() {
    let data_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let path = config_dir.path().join("config.enhanced_memory.json");
    std::fs::write(&path, r#"{"enabled": true}"#).unwrap();
    let mgr = MemoryManager::with_config_dir(data_dir.path(), config_dir.path());
    assert!(mgr.is_enabled());
    // enabled=true but no plugin DLL → auto-detect fails → config written as disabled
}

// ============================================================
// UT — EmbeddingConfig JSON parsing (4 tests)
// ============================================================

#[test]
fn test_embedding_config_enabled_true() {
    let json = r#"{"enabled": true, "active": "medium", "models": {}}"#;
    let cfg: embedding_config::EmbeddingConfig = serde_json::from_str(json).unwrap();
    assert!(cfg.enabled);
}

#[test]
fn test_embedding_config_extra_fields_ignored() {
    let json = r#"{"enabled": true, "active": "medium", "unknown_field": "value", "another": 42, "models": {}}"#;
    let cfg: embedding_config::EmbeddingConfig = serde_json::from_str(json).unwrap();
    assert!(cfg.enabled);
}

#[test]
fn test_embedding_config_empty_object() {
    let json = r#"{}"#;
    let cfg: embedding_config::EmbeddingConfig = serde_json::from_str(json).unwrap();
    assert!(!cfg.enabled); // default
}

#[test]
fn test_embedding_config_disabled() {
    let json = r#"{"enabled": false, "active": "small", "models": {}}"#;
    let cfg: embedding_config::EmbeddingConfig = serde_json::from_str(json).unwrap();
    assert!(!cfg.enabled);
    assert_eq!(cfg.active, "small");
}

// ============================================================
// UT — with_config_dir flow (8 tests)
// ============================================================

#[test]
fn test_with_config_dir_no_config_basic_memory() {
    let data_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    // No config file at all
    let mgr = MemoryManager::with_config_dir(data_dir.path(), config_dir.path());
    assert!(mgr.is_enabled());
}

#[test]
fn test_with_config_dir_disabled_basic_works() {
    let data_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let path = config_dir.path().join("config.enhanced_memory.json");
    std::fs::write(&path, r#"{"enabled": false}"#).unwrap();
    let mgr = MemoryManager::with_config_dir(data_dir.path(), config_dir.path());
    assert!(mgr.is_enabled());
    // Manager is always enabled (basic memory always works).
    // enabled field is now only a signal to the caller (gateway.rs).
    // No vector store since no plugin_path and tier != "api".
}

#[test]
fn test_with_config_dir_enabled_but_no_plugin_disables_config() {
    let data_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let path = config_dir.path().join("config.enhanced_memory.json");
    std::fs::write(&path, r#"{"enabled": true}"#).unwrap();
    let mgr = MemoryManager::with_config_dir(data_dir.path(), config_dir.path());
    assert!(mgr.is_enabled());
    // enabled=true, but no plugin DLL in test env → config written as {enabled: false}
    let updated = std::fs::read_to_string(&path).unwrap();
    assert!(
        updated.contains("false"),
        "Config should be disabled after failed init"
    );
}

#[test]
fn test_with_config_dir_invalid_json_falls_back() {
    let data_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let path = config_dir.path().join("config.enhanced_memory.json");
    std::fs::write(&path, "NOT VALID JSON!!!").unwrap();
    let mgr = MemoryManager::with_config_dir(data_dir.path(), config_dir.path());
    assert!(mgr.is_enabled());
    // Invalid JSON → load returns None → basic memory
}

#[test]
fn test_with_config_dir_plugin_missing_dll_disables_config() {
    let data_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let path = config_dir.path().join("config.enhanced_memory.json");
    // enabled=true but no plugin DLL in test env
    std::fs::write(&path, r#"{"enabled": true}"#).unwrap();
    let mgr = MemoryManager::with_config_dir(data_dir.path(), config_dir.path());
    assert!(mgr.is_enabled());
    // No plugin → config auto-disabled
    let updated = std::fs::read_to_string(&path).unwrap();
    assert!(updated.contains("false"));
}

#[test]
fn test_with_config_dir_corrupted_binary_falls_back() {
    let data_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();
    let path = config_dir.path().join("config.enhanced_memory.json");
    std::fs::write(&path, b"\x00\x01\x02\x03\xFF\xFE").unwrap();
    let mgr = MemoryManager::with_config_dir(data_dir.path(), config_dir.path());
    assert!(mgr.is_enabled());
    // Binary content → parse fails → basic memory
}

#[test]
fn test_with_config_dir_storage_path_not_created_without_plugin() {
    let data_dir = tempfile::tempdir().unwrap();
    let config_dir = tempfile::tempdir().unwrap();

    let path = config_dir.path().join("config.enhanced_memory.json");
    std::fs::write(&path, r#"{"enabled": true}"#).unwrap();

    let mgr = MemoryManager::with_config_dir(data_dir.path(), config_dir.path());
    assert!(mgr.is_enabled());

    // No plugin → vector store not created → storage file doesn't exist
    let expected_storage = data_dir.path().join("vector").join("vector_store.jsonl");
    assert!(!expected_storage.exists());
}

// ============================================================
// UT — Vector Store adapter pattern
// (requires real ONNX plugin — see tests/memory_e2e.rs)
// ============================================================

#[test]
fn test_vector_adapter_requires_plugin() {
    // Verify that init_vector_store with no plugin returns an error
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);
    let result = mgr.init_vector_store(None);
    assert!(
        result.is_err(),
        "init_vector_store without plugin should fail"
    );
}

// ---- coverage: set_vector_enabled runtime toggle log arms ----

#[test]
fn set_vector_enabled_toggles_runtime_flag() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.set_vector_enabled(true);
    assert!(mgr.is_vector_enabled(), "enable must flip the flag");

    mgr.set_vector_enabled(false);
    assert!(!mgr.is_vector_enabled(), "disable must flip the flag back");
}

// ---- coverage: init_vector_store_from_config arms + close() blocking drop ----

/// Fresh manager without a detected plugin: `init_vector_store_from_config`
/// must surface the "not found" error instead of panicking.
///
/// Deterministic in tests: detection scans `{test_exe_dir}/plugins/` for
/// plugin_onnx, which never exists under target/debug/deps.
#[test]
fn init_vector_store_from_config_errors_when_plugin_missing() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let err = mgr
        .init_vector_store_from_config(dir.path())
        .expect_err("plugin must be absent from the test exe dir");
    assert!(err.contains("not found"), "unexpected error: {err}");
}

/// Explicit store config whose persist file lives inside the test's tmpdir
/// (never a cwd-relative default path — hygiene).
fn scoped_store_config(dir: &std::path::Path) -> crate::vector::StoreConfig {
    crate::vector::StoreConfig {
        storage_path: dir
            .join("vector")
            .join("vector_store.jsonl")
            .to_string_lossy()
            .to_string(),
        ..Default::default()
    }
}

/// With a live vector store already wired, `init_vector_store_from_config`
/// takes the short-circuit enable-only arm (no plugin re-detection).
#[test]
fn init_vector_store_from_config_reuses_existing_store() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let embed: crate::vector::EmbeddingFunc = Box::new(|_text: &str| Ok(vec![0.0_f32; 4]));
    mgr.init_vector_store_with_embed(embed, scoped_store_config(dir.path()))
        .unwrap();
    assert!(!mgr.is_vector_enabled());

    mgr.init_vector_store_from_config(dir.path())
        .expect("already-initialized manager must short-circuit to enabled");
    assert!(mgr.is_vector_enabled(), "short-circuit arm must enable");
}

/// embed_text routes through the wired store's embed handle; None when no
/// store is initialized.
#[tokio::test]
async fn embed_text_some_with_store_none_without() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);
    assert!(mgr.embed_text("hello").is_none());

    let embed: crate::vector::EmbeddingFunc = Box::new(|text: &str| Ok(vec![text.len() as f32; 3]));
    mgr.init_vector_store_with_embed(embed, scoped_store_config(dir.path()))
        .unwrap();
    let vec = mgr.embed_text("hello").expect("store is live");
    assert_eq!(vec, vec![5.0, 5.0, 5.0]);
}

/// `close()` with a live vector store must drop it on a blocking thread (the
/// plugin performs blocking cleanup that would panic inside an async runtime)
/// and succeed; a second close takes the empty-arm path cleanly.
#[tokio::test]
async fn close_drops_live_vector_store_on_blocking_thread() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let embed: crate::vector::EmbeddingFunc = Box::new(|_text: &str| Ok(vec![0.0_f32; 4]));
    mgr.init_vector_store_with_embed(embed, scoped_store_config(dir.path()))
        .unwrap();

    mgr.close()
        .await
        .expect("close with live vector store should succeed");
    assert!(!mgr.is_enabled(), "close must disable the manager");

    // Idempotent: closing again finds no vector store and still succeeds.
    mgr.close()
        .await
        .expect("second close must take the empty-vector-store arm");
}

// ---- coverage: live vector store drives the adapter paths ----

#[tokio::test]
async fn live_store_drives_search_store_forget_vector_paths() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    // A live vector store that always embeds deterministically.
    let embed: crate::vector::EmbeddingFunc = Box::new(|text: &str| Ok(vec![text.len() as f32; 3]));
    mgr.init_vector_store_with_embed(embed, scoped_store_config(dir.path()))
        .unwrap();
    mgr.set_vector_enabled(true);
    assert!(mgr.is_vector_enabled());

    // Semantic query over an EMPTY index finds nothing and falls through
    // to the keyword path.
    let empty = mgr.search("needle", None, 5).await.unwrap();
    assert_eq!(empty.total, 0);

    // store_entry mirrors into the live vector store and persists to disk.
    let id = mgr
        .store_entry(Entry::new(
            MemoryType::LongTerm,
            "the golden needle at dawn".to_string(),
        ))
        .await
        .expect("store_entry with live vector store");

    // Non-empty index now answers from the semantic arm.
    let hits = mgr.search("golden needle", None, 5).await.unwrap();
    assert!(
        hits.total >= 1,
        "vector-backed search should find the entry"
    );

    // delete_by_id reaches the episodic AND vector stores.
    assert!(
        mgr.delete_by_id(&id).await.unwrap(),
        "delete_by_id must report the entry found"
    );
    // BUG-20261130-071 起 delete_by_id 是全删（episodic + vector + keyword
    // 副本一并）——同 id 再 forget 报 false（无残留可删）是新契约。
    let forgot = mgr.forget(&id).await.unwrap();
    assert!(!forgot, "full deletion leaves nothing for forget to remove");

    // forget() 通路仍需独立验证：第二条目直接走 forget。
    let id2 = mgr
        .store_entry(Entry::new(
            MemoryType::LongTerm,
            "second needle for forget path".to_string(),
        ))
        .await
        .expect("store second entry");
    let forgot2 = mgr.forget(&id2).await.unwrap();
    assert!(forgot2, "forget must report the entry deleted");

    let remaining = mgr.list(None, 50, 0).await.unwrap();
    assert!(
        remaining.iter().all(|e| e.id != id && e.id != id2),
        "entries {id}/{id2} survived delete_by_id + forget"
    );
}

// ---------------------------------------------------------------------------
// AGT 覆盖率批次：search_auto_inject 向量路径（零既有测试）、
// search 向量路径条目映射（含 type 过滤）、init_vector_store_from_config 无
// 插件诚实报错、store_entry 的向量后端失败吞噬臂。全部走 ngram/注入 embed，
// 不依赖 plugin_onnx.dll。
// ---------------------------------------------------------------------------

/// AGT 夹具：确定性 embed——"match" 前缀 → [1,0]，其余 → [0,1]（正交 → 余弦 0）。
fn agt_binary_embed() -> crate::vector::EmbeddingFunc {
    Box::new(|text: &str| {
        if text.starts_with("match") {
            Ok(vec![1.0, 0.0])
        } else {
            Ok(vec![0.0, 1.0])
        }
    })
}

/// AGT 夹具：ngram 配置的 StoreConfig（embed 由调用方注入，tier 仅作标签）。
fn agt_vs_config(dir: &tempfile::TempDir) -> StoreConfig {
    StoreConfig {
        embedding_tier: "ngram".into(),
        plugin_path: None,
        config_dir: None,
        max_results: 10,
        similarity_threshold: 0.7,
        storage_path: dir.path().join("v.jsonl").to_string_lossy().to_string(),
    }
}

#[tokio::test]
async fn agt_search_auto_inject_vector_path_and_empty_degrade() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);
    mgr.init_vector_store_with_embed(agt_binary_embed(), agt_vs_config(&dir))
        .unwrap();
    mgr.set_vector_enabled(true);

    // 词条进向量库（store_entry 同步镜像到向量层）
    let entry = Entry::new(MemoryType::LongTerm, "match me please".to_string());
    mgr.store_entry(entry).await.unwrap();

    // 阈值 0.35 的召回契约：cosine 1.0 命中
    let hits = mgr.search_auto_inject("match anything", 5).await.unwrap();
    assert_eq!(hits.total, 1, "向量命中 1 条");
    assert!(hits.entries[0].score > 0.35, "分数 = 向量相似度");

    // 正交向量 → 相似度 0 < 0.35 → 向量路径返回空（不落关键词回退）
    let none = mgr.search_auto_inject("unrelated", 5).await.unwrap();
    assert_eq!(none.total, 0, "无注入候选");
    assert!(none.entries.is_empty());
}

#[tokio::test]
async fn agt_search_vector_path_maps_entries_with_type_filter() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);
    mgr.init_vector_store_with_embed(agt_binary_embed(), agt_vs_config(&dir))
        .unwrap();
    mgr.set_vector_enabled(true);

    let hit = Entry::new(MemoryType::LongTerm, "match alpha".to_string());
    let miss = Entry::new(MemoryType::ShortTerm, "totally orthogonal".to_string());
    mgr.store_entry(hit).await.unwrap();
    mgr.store_entry(miss).await.unwrap();

    // 无类型过滤：向量命中 1 条（另一条正交 → 低于 0.7 阈值被滤）
    let r = mgr.search("match beta", None, 10).await.unwrap();
    assert_eq!(r.total, 1);
    assert_eq!(r.entries[0].entry.content, "match alpha");
    assert!(r.entries[0].score > 0.7, "search 契约 = store 阈值 0.7");
    assert_eq!(r.entries[0].entry.typ, MemoryType::LongTerm);

    // 类型过滤臂：type_filter 非空走过滤分支（类型匹配 → 仍命中）
    let typed = mgr
        .search("match beta", Some(MemoryType::LongTerm), 10)
        .await
        .unwrap();
    assert_eq!(typed.total, 1);

    // 类型不匹配 → 过滤后为空 → 回退关键词路径（无关键词命中 → 空结果）
    let filtered_out = mgr
        .search("match beta", Some(MemoryType::Episodic), 10)
        .await
        .unwrap();
    assert_eq!(filtered_out.total, 0);
}

#[tokio::test]
async fn agt_init_vector_store_from_config_without_plugin_errors() {
    let dir = tempfile::tempdir().unwrap();
    let mgr = MemoryManager::with_backends(
        std::sync::Arc::new(LocalStore::new()),
        std::sync::Arc::new(FileEpisodicStore::new(dir.path().join("epi"))),
        std::sync::Arc::new(InMemoryGraphStore::new()),
    );
    // 测试进程旁无 plugin_onnx.dll → 命名诚实报错（不 panic）
    let err = mgr
        .init_vector_store_from_config(dir.path())
        .expect_err("无插件必须报错");
    assert!(err.contains("plugin_onnx"), "{err}");
}

#[tokio::test]
async fn agt_store_entry_swallows_vector_backend_error() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);
    // embed 恒败 → vs.store_entry Err → debug 日志吞噬，主路径照常 Ok
    let failing: crate::vector::EmbeddingFunc = Box::new(|_: &str| Err("embed down".into()));
    mgr.init_vector_store_with_embed(failing, agt_vs_config(&dir))
        .unwrap();
    mgr.set_vector_enabled(true);

    let id = mgr
        .store_entry(Entry::new(MemoryType::LongTerm, "survives".to_string()))
        .await
        .expect("向量后端失败不得阻断主存储");
    assert!(!id.is_empty());
    // 关键词路径仍可检索该条目（先关向量：embed 恒败时向量查询会传播 Err）
    mgr.set_vector_enabled(false);
    let r = mgr.search("survives", None, 10).await.unwrap();
    assert_eq!(r.total, 1);
}

#[tokio::test]
async fn agt_store_entry_swallows_vector_persist_error() {
    let dir = tempfile::tempdir().unwrap();
    // 持久化父路径是一个普通文件 → persist_entry_sync 的 create_dir_all 失败
    let blocker = dir.path().join("not_a_dir");
    std::fs::write(&blocker, b"x").unwrap();
    let mut cfg = agt_vs_config(&dir);
    cfg.storage_path = blocker.join("v.jsonl").to_string_lossy().to_string();

    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);
    mgr.init_vector_store_with_embed(agt_binary_embed(), cfg)
        .unwrap();
    mgr.set_vector_enabled(true);

    // embed 成功（条目进内存索引）、persist 失败 → 两路失败都被吞噬，主路径 Ok
    let id = mgr
        .store_entry(Entry::new(
            MemoryType::LongTerm,
            "match persist".to_string(),
        ))
        .await
        .expect("向量持久化失败不得阻断主存储");
    assert!(!id.is_empty());
    let r = mgr.search("match", None, 10).await.unwrap();
    assert_eq!(r.total, 1, "内存索引仍可查");
}

// R735 回归锁：cleanup_episodic 数字恐慌面。usize::MAX 修复前 `as i64`
// 回绕成 -1，cutoff 落未来 → 一次调用全删情景记忆+向量库；
// i64::MAX 级巨值修复前直接 Duration::days panic。
#[tokio::test]
async fn r735_cleanup_episodic_usize_max_keeps_recent_entries() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.append_episode(Episode::new("s1".into(), "user".into(), "keep me".into()))
        .await
        .unwrap();

    // 修复前回绕 -1 → cutoff = now + 1 天 → 今日条目被判过期全删。
    let removed = mgr.cleanup_episodic(usize::MAX).await.unwrap();
    assert_eq!(removed, 0, "钳到上界后近期条目不得被清，removed={removed}");

    let sessions = mgr.get_session("s1").await.unwrap();
    assert_eq!(sessions.len(), 1, "usize::MAX 不得清掉现存会话");
}

#[tokio::test]
async fn r735_cleanup_episodic_i64_max_days_does_not_panic() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    mgr.append_episode(Episode::new("s1".into(), "user".into(), "keep me".into()))
        .await
        .unwrap();

    // 修复前 Duration::days(i64::MAX as usize as i64) 进 panic 带。
    let removed = mgr.cleanup_episodic(i64::MAX as usize).await.unwrap();
    assert_eq!(removed, 0);
    let sessions = mgr.get_session("s1").await.unwrap();
    assert_eq!(sessions.len(), 1);
}

// ===================================================================
// BUG-20261112-087 回归锁：embed 后端故障不毙掉搜索（keyword fallback）
// ===================================================================

// vector query Err（embed 后端故障）→ search / query_semantic 落
// keyword fallback 照常命中；search_auto_inject 与 vector inactive 同
// 路径返回空（vector-only 语义，不误用 keyword）。旧实现：三处全部
// `.map_err(..)?` 上抛——embed 故障期间记忆搜索整体不可用。
#[tokio::test]
async fn bug87_vector_query_failure_falls_back_to_keyword() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let entry = Entry::new(
        MemoryType::LongTerm,
        "Paris is the capital of France".to_string(),
    );
    mgr.store_entry(entry).await.unwrap();

    // 注入一个 embed 全故障的 vector store（模拟嵌入后端宕机）。
    let broken: crate::vector::EmbeddingFunc = Box::new(|_| Err("embed backend down".into()));
    let vs = Arc::new(VectorStore::new_from_embed(broken, StoreConfig::default()));
    *mgr.vector_store.write() = Some(vs);
    *mgr.vector_enabled.write() = true;

    // search：vector 故障 → keyword fallback 照常命中。
    let res = mgr.search("Paris", None, 10).await.expect(
        "search must not Err when the embed backend is down (old shape propagated the error)",
    );
    assert!(res.total >= 1, "keyword fallback must still find the entry");

    // query_semantic：同样回落 keyword。
    let res = mgr
        .query_semantic("Paris", 10)
        .await
        .expect("query_semantic must not Err when the embed backend is down");
    assert!(res.total >= 1);

    // search_auto_inject：vector-only 语义 → 故障 = 本轮注入静默跳过（空）。
    let res = mgr
        .search_auto_inject("Paris", 10)
        .await
        .expect("search_auto_inject must not Err when the embed backend is down");
    assert_eq!(res.total, 0, "auto-inject must not fire on embed failure");
}

// ===================================================================
// BUG-20261114-032：vector 守卫纪律回归锁
// ===================================================================

/// embed 推理（tens-of-ms ONNX，reply 通道同步阻塞）必须发生在 manager
/// 的 vector_store 读守卫之外。embed 闭包内用 try_write 探针断言锁无
/// 任何持有者——旧实现四处（store_entry_to_vector / search /
/// search_auto_inject / query_semantic）embed 在守卫内执行，探针当场
/// 失败（红）；新实现 Arc 外提、守卫先丢再推理（绿）。
/// 四条路径一测覆盖：写入镜像、search、auto-inject、query_semantic。
#[tokio::test]
async fn embed_inference_runs_outside_vector_store_guard() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));

    let mgr_for_embed = Arc::clone(&mgr);
    let embed: crate::vector::EmbeddingFunc = Box::new(move |text: &str| {
        assert!(
            mgr_for_embed.vector_store_lock_free_for_write(),
            "embed 推理时 vector_store 锁仍被持有（BUG-20261114-032 守卫纪律被违反：\
             守卫不跨 ONNX 推理——init/close 写者被阻塞，写偏好下搜索互相串行）"
        );
        // 确定性 embedding：[len, 1, 0, 0]——同前缀文本余弦相似度接近 1。
        Ok(vec![text.len() as f32, 1.0, 0.0, 0.0])
    });

    let store_config = StoreConfig {
        embedding_tier: "test".into(),
        plugin_path: None,
        config_dir: None,
        max_results: 10,
        similarity_threshold: 0.1,
        storage_path: dir
            .path()
            .join("vs_guard_probe.jsonl")
            .to_string_lossy()
            .to_string(),
    };
    mgr.init_vector_store_with_embed(embed, store_config)
        .unwrap();
    mgr.set_vector_enabled(true);

    // ① 写入镜像路径（store_entry_to_vector：embed + persist 同步 IO）
    let entry = Entry::new(MemoryType::LongTerm, "alpha memory about paris".to_string());
    mgr.store_entry(entry).await.unwrap();

    // ② search（语义命中路径）
    let res = mgr.search("alpha memory", None, 10).await.unwrap();
    assert!(res.total >= 1, "search 应命中向量结果");

    // ③ search_auto_inject（0.35 低阈值路径）
    let res = mgr.search_auto_inject("alpha memory", 10).await.unwrap();
    assert!(res.total >= 1, "auto-inject 应命中向量结果");

    // ④ query_semantic
    let res = mgr.query_semantic("alpha memory", 10).await.unwrap();
    assert!(res.total >= 1, "query_semantic 应命中向量结果");
}

// ===================================================================
// BUG-20261119-201：manager 三处 delete 路径守卫纪律回归锁
// ===================================================================

/// delete_by_id / delete_episode_session / cleanup_episodic 三路径的
/// delete_entry 命中时做全量重写持久化文件的同步 IO——必须发生在
/// manager vector_store 读守卫之外（BUG-20261114-032 家族纪律；R1257
/// 横向排查把这三处误分类为「瞬时读」的漏网点）。探针挂在
/// VectorStore::set_delete_io_probe（delete_entry 命中、重写 IO 前回调），
/// 回调内断言 manager 级 try_write 探针为 true——守卫在持即当场击发
/// （红）；Arc 外提后绿。三路径一测全覆盖。
/// 注意：回调运行在 VectorStore 自身 docs 写锁持有期内，回调体不得
/// 触碰 VectorStore（会自锁）——只断言 manager 级锁。
#[tokio::test]
async fn delete_paths_run_outside_vector_store_guard() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = Arc::new(MemoryManager::new(&config));

    let embed: crate::vector::EmbeddingFunc =
        Box::new(|text: &str| Ok(vec![text.len() as f32, 1.0, 0.0, 0.0]));
    let store_config = StoreConfig {
        embedding_tier: "test".into(),
        plugin_path: None,
        config_dir: None,
        max_results: 10,
        similarity_threshold: 0.1,
        storage_path: dir
            .path()
            .join("vs_delete_guard_probe.jsonl")
            .to_string_lossy()
            .to_string(),
    };
    mgr.init_vector_store_with_embed(embed, store_config)
        .unwrap();
    mgr.set_vector_enabled(true);

    // 探针：delete_entry 重写 IO 前回调——manager 级锁必须无任何持有者。
    let mgr_for_probe = Arc::clone(&mgr);
    let vs_arc = mgr
        .vector_store
        .read()
        .clone()
        .expect("vector store must be initialized");
    vs_arc.set_delete_io_probe(Some(Arc::new(move || {
        assert!(
            mgr_for_probe.vector_store_lock_free_for_write(),
            "delete_entry 重写 IO 期间 vector_store 锁仍被持有（BUG-20261119-201 \
             守卫纪律被违反：守卫不跨同步 IO——init/close 写者被阻塞，写偏好下 \
             搜索互相串行）"
        );
    })));

    // ① delete_by_id：store_entry 镜像（同 id 进 vector）→ 按 id 删。
    let entry = Entry::new(MemoryType::LongTerm, "fact to be deleted".to_string());
    let id = mgr.store_entry(entry).await.unwrap();
    assert!(mgr.delete_by_id(&id).await.unwrap(), "delete_by_id 应命中");

    // ② delete_episode_session：append_episode 镜像（同 id）→ 按会话删。
    mgr.append_episode(Episode::new(
        "guard-probe-sess".into(),
        "user".into(),
        "episode to be deleted".into(),
    ))
    .await
    .unwrap();
    let removed = mgr
        .delete_episode_session("guard-probe-sess")
        .await
        .unwrap();
    assert!(removed >= 1, "delete_episode_session 应删掉 episode");

    // ③ cleanup_episodic：老 episode（10 天前）→ cleanup(5) 触发删除。
    let mut old = Episode::new(
        "old-guard-probe".into(),
        "user".into(),
        "old content".into(),
    );
    old.timestamp = chrono::Local::now() - chrono::Duration::days(10);
    mgr.append_episode(old).await.unwrap();
    let removed = mgr.cleanup_episodic(5).await.unwrap();
    assert_eq!(removed, 1, "cleanup_episodic 应删掉 10 天前的 episode");
}

/// R2590 回归锁：MemoryManager 必须 `Send + 'static`——gateway ctx.rs /
/// mcp_serve.rs 的装配路径已把 with_config_dir（首启用时含最长 600s/文件
/// 的同步模型下载）移入 `tokio::task::spawn_blocking`，该约束是编译期
/// 前提。此前为纯同步调用无此要求；若未来给 manager 加非 Send 字段，
/// 本断言在编译期失败，防止有人「顺手」改回 async 路径直调形态。
#[test]
fn r2590_memory_manager_is_send_and_static() {
    fn assert_send_static<T: Send + 'static>() {}
    assert_send_static::<crate::manager::MemoryManager>();
}

// ============================================================
// BUG-20261130-071：delete_by_id 必须连带删通用 store（keyword 侧）副本
// ============================================================

#[tokio::test]
async fn delete_by_id_also_removes_keyword_store_copy() {
    // 回归锁：以 Episodic 类型存入通用 store 的条目，memory_tools 分诊按
    // typ 走 episodic 专删通路（manager.delete_by_id）——旧实现只删
    // episodic 文件 + vector 镜像，keyword 副本幸存：get（keyword 优先）
    // 与 search 的 keyword fallback 仍能召回，工具却报「已删除」。
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let entry = Entry::new(
        MemoryType::Episodic,
        "episodic-typed general entry".to_string(),
    );
    let id = mgr.store_entry(entry).await.unwrap();
    assert!(mgr.get(&id).await.unwrap().is_some(), "删除前必须可见");

    let removed = mgr.delete_by_id(&id).await.unwrap();
    assert!(removed, "通用 store 副本命中必须计入删除结果");
    assert!(
        mgr.get(&id).await.unwrap().is_none(),
        "keyword store 副本必须随 delete_by_id 一并清除"
    );
}

// ============================================================
// BUG-20261222-005：forget 通路（manager.delete_by_id → episodic）接线钉
// ============================================================

// manager 层、真实 FileEpisodicStore：按 id 遗忘一条情景记忆时，同会话
// 文件里解析失败的行必须留在盘上（存储层回归锁见 episodic/tests.rs；
// 本钉锁的是生产接线不走旁路）。
#[tokio::test]
async fn manager_delete_by_id_keeps_unparsable_episodic_line() {
    let dir = tempfile::tempdir().unwrap();
    let config = Config::new(dir.path());
    let mgr = MemoryManager::new(&config);

    let victim = Episode::new("s1".into(), "user".into(), "forget me".into());
    let keep = Episode::new("s1".into(), "assistant".into(), "keep me".into());
    let file = dir.path().join("episodic").join("s1.jsonl");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        format!(
            "{}\nnot-json-episode\n{}\n",
            serde_json::to_string(&victim).unwrap(),
            serde_json::to_string(&keep).unwrap()
        ),
    )
    .unwrap();

    assert!(mgr.delete_by_id(&victim.id).await.unwrap());
    let raw = std::fs::read_to_string(&file).unwrap();
    assert!(
        raw.contains("not-json-episode") && raw.contains("keep me") && !raw.contains("forget me"),
        "forget must remove the episode and keep the unparsable line: {raw:?}"
    );
    let (sessions, episodes) = mgr.episodic_stats().await.unwrap();
    assert_eq!((sessions, episodes), (1, 1));
}
