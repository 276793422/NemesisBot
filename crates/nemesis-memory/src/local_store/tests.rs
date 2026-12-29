use super::*;
use crate::types::Entry;

fn make_entry(typ: MemoryType, content: &str) -> Entry {
    Entry::new(typ, content.to_string())
}

#[test]
fn test_tokenize_basic() {
    let tokens = tokenize("Hello, World! This is a test.");
    assert_eq!(tokens, vec!["hello", "world", "this", "is", "a", "test"]);
}

#[test]
fn test_tokenize_empty() {
    let tokens = tokenize("");
    assert!(tokens.is_empty());
}

#[test]
fn test_tokenize_punctuation_only() {
    let tokens = tokenize("!!! ??? ...");
    assert!(tokens.is_empty());
}

#[test]
fn test_tokenize_unicode() {
    let tokens = tokenize("Hello world");
    assert!(tokens.contains(&"hello".to_string()));
    assert!(tokens.contains(&"world".to_string()));
}

#[test]
fn test_tokenize_cjk_split_single_rune() {
    // BUG-20261207-018: CJK 单字切分（retrieval::tokens 真相源），
    // 中文不再整串成单 token。
    let tokens = tokenize("用户喜欢咖啡");
    assert_eq!(tokens, vec!["用", "户", "喜", "欢", "咖", "啡"]);
}

/// BUG-20261207-018: 中文 query 必须命中中文 content（TfIdf 侧，
/// 修复前 keyword 检索恒零命中）。
#[tokio::test]
async fn test_query_matches_chinese_content() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();
    store
        .store(make_entry(MemoryType::LongTerm, "用户喜欢喝咖啡"))
        .await
        .unwrap();
    let result = store.query("咖啡", None, 10).await.unwrap();
    assert!(
        result
            .entries
            .iter()
            .any(|e| e.entry.content == "用户喜欢喝咖啡"),
        "chinese query must hit chinese content, got total={}",
        result.total
    );
}

#[tokio::test]
async fn test_local_store_new_creates_fresh() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();
    // File doesn't exist yet -- no error.
    assert!(!path.exists());
    let entries = store.list(None, 100, 0).await.unwrap();
    assert!(entries.is_empty());
}

#[tokio::test]
async fn test_store_and_get() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();

    let entry = make_entry(MemoryType::LongTerm, "Paris is the capital of France");
    let id = store.store(entry).await.unwrap();

    let retrieved = store.get(&id).await.unwrap().unwrap();
    assert_eq!(retrieved.content, "Paris is the capital of France");
    assert_eq!(retrieved.typ, MemoryType::LongTerm);
}

#[tokio::test]
async fn test_store_persists_to_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");

    let id = {
        let store = TfIdfLocalStore::new(&path).await.unwrap();
        let entry = make_entry(MemoryType::LongTerm, "persisted content");
        let id = store.store(entry).await.unwrap();
        assert!(path.exists());
        id
    };

    // Load again from disk.
    let store2 = TfIdfLocalStore::new(&path).await.unwrap();
    let retrieved = store2.get(&id).await.unwrap().unwrap();
    assert_eq!(retrieved.content, "persisted content");
}

#[tokio::test]
async fn test_delete_removes_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();

    let entry = make_entry(MemoryType::ShortTerm, "temporary");
    let id = store.store(entry).await.unwrap();

    let deleted = store.delete(&id).await.unwrap();
    assert!(deleted);

    let gone = store.get(&id).await.unwrap();
    assert!(gone.is_none());

    // Deleting again returns false.
    let deleted_again = store.delete(&id).await.unwrap();
    assert!(!deleted_again);
}

#[tokio::test]
async fn test_delete_archives_to_sidecar() {
    // archive-on-forget: delete must NOT hard-delete — it appends the entry
    // to <stem>.archive.jsonl so a forgotten memory stays inspectable/recoverable.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();

    let id = store
        .store(make_entry(MemoryType::LongTerm, "important durable fact"))
        .await
        .unwrap();
    assert!(store.delete(&id).await.unwrap());

    // Archive sidecar must exist and contain the deleted entry.
    let archive_path = dir.path().join("store.archive.jsonl");
    assert!(
        archive_path.exists(),
        "archive sidecar must exist after delete"
    );
    let archived = tokio::fs::read_to_string(&archive_path).await.unwrap();
    assert!(
        archived.contains(&id),
        "archive must contain the deleted entry's id"
    );

    // Reloading must NOT bring the archived entry back into the active set.
    let store2 = TfIdfLocalStore::new(&path).await.unwrap();
    assert!(
        store2.get(&id).await.unwrap().is_none(),
        "archived entry must stay inactive on reload"
    );
}

#[tokio::test]
async fn test_delete_nonexistent_does_not_create_archive() {
    // Boundary: deleting an id that was never stored must not create an archive
    // file (and must return false, not panic).
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();

    let deleted = store.delete("ghost-id").await.unwrap();
    assert!(!deleted);
    assert!(
        !dir.path().join("store.archive.jsonl").exists(),
        "no archive must be created when nothing was deleted"
    );
}

#[tokio::test]
async fn test_query_finds_relevant() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();

    store
        .store(make_entry(MemoryType::LongTerm, "The cat sat on the mat"))
        .await
        .unwrap();
    store
        .store(make_entry(MemoryType::LongTerm, "Dogs love to play fetch"))
        .await
        .unwrap();
    store
        .store(make_entry(MemoryType::ShortTerm, "Cat food is expensive"))
        .await
        .unwrap();

    let result = store.query("cat", None, 10).await.unwrap();
    assert_eq!(result.total, 2);
    // Both cat entries should be present.
    assert!(
        result
            .entries
            .iter()
            .all(|e| e.entry.content.contains("Cat") || e.entry.content.contains("cat"))
    );
}

#[tokio::test]
async fn test_query_with_type_filter() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();

    store
        .store(make_entry(MemoryType::LongTerm, "cat info long"))
        .await
        .unwrap();
    store
        .store(make_entry(MemoryType::ShortTerm, "cat info short"))
        .await
        .unwrap();

    let result = store
        .query("cat", Some(MemoryType::ShortTerm), 10)
        .await
        .unwrap();
    assert_eq!(result.total, 1);
    assert_eq!(result.entries[0].entry.typ, MemoryType::ShortTerm);
}

#[tokio::test]
async fn test_query_empty_tokens_returns_empty() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();

    store
        .store(make_entry(MemoryType::LongTerm, "some content"))
        .await
        .unwrap();

    let result = store.query("!!!", None, 10).await.unwrap();
    assert_eq!(result.total, 0);
}

#[tokio::test]
async fn test_list_with_pagination() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();

    for i in 0..5 {
        store
            .store(make_entry(MemoryType::LongTerm, &format!("entry {i}")))
            .await
            .unwrap();
    }

    let page1 = store.list(None, 2, 0).await.unwrap();
    assert_eq!(page1.len(), 2);

    let page2 = store.list(None, 2, 2).await.unwrap();
    assert_eq!(page2.len(), 2);

    let page3 = store.list(None, 2, 4).await.unwrap();
    assert_eq!(page3.len(), 1);

    let page4 = store.list(None, 2, 10).await.unwrap();
    assert!(page4.is_empty());
}

#[tokio::test]
async fn test_list_with_type_filter() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();

    store
        .store(make_entry(MemoryType::LongTerm, "long term entry"))
        .await
        .unwrap();
    store
        .store(make_entry(MemoryType::ShortTerm, "short term entry"))
        .await
        .unwrap();
    store
        .store(make_entry(MemoryType::LongTerm, "another long term"))
        .await
        .unwrap();

    let result = store.list(Some(MemoryType::LongTerm), 10, 0).await.unwrap();
    assert_eq!(result.len(), 2);
    assert!(result.iter().all(|e| e.typ == MemoryType::LongTerm));
}

#[tokio::test]
async fn test_query_uses_tags_and_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();

    // Entry with matching tag but no matching content.
    let entry = Entry::new(MemoryType::LongTerm, "programming language".to_string())
        .with_tags(vec!["rust".to_string()]);
    store.store(entry).await.unwrap();

    let result = store.query("rust", None, 10).await.unwrap();
    assert_eq!(result.total, 1);
}

#[tokio::test]
async fn test_close_is_noop() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();
    assert!(store.close().await.is_ok());
}

#[test]
fn test_tfidf_score_identical_docs() {
    let tokens = vec!["hello".to_string(), "world".to_string()];
    let total_docs = 5;
    let mut doc_freq: HashMap<String, usize> = HashMap::new();
    doc_freq.insert("hello".to_string(), 3);
    doc_freq.insert("world".to_string(), 2);

    let score = tfidf_score(&tokens, &tokens, total_docs, &doc_freq);
    // Identical documents should score ~1.0.
    assert!((score - 1.0).abs() < 0.01, "Expected ~1.0, got {score}");
}

#[test]
fn test_tfidf_score_no_overlap() {
    let query = vec!["cat".to_string()];
    let doc = vec!["dog".to_string()];
    let total_docs = 5;
    let mut doc_freq: HashMap<String, usize> = HashMap::new();
    doc_freq.insert("cat".to_string(), 2);
    doc_freq.insert("dog".to_string(), 3);

    let score = tfidf_score(&query, &doc, total_docs, &doc_freq);
    assert_eq!(score, 0.0);
}

#[test]
fn test_tfidf_score_partial_overlap() {
    let query = vec!["cat".to_string(), "mat".to_string()];
    let doc = vec!["cat".to_string(), "sat".to_string()];
    let total_docs = 10;
    let mut doc_freq: HashMap<String, usize> = HashMap::new();
    doc_freq.insert("cat".to_string(), 5);
    doc_freq.insert("mat".to_string(), 3);
    doc_freq.insert("sat".to_string(), 4);

    let score = tfidf_score(&query, &doc, total_docs, &doc_freq);
    assert!(score > 0.0 && score < 1.0, "Expected (0, 1), got {score}");
}

// ---- coverage: blank-line skip, flush parent fail, metadata tokens, tfidf edges ----

#[tokio::test]
async fn load_skips_blank_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");

    let store = TfIdfLocalStore::new(&path).await.unwrap();
    store
        .store(make_entry(MemoryType::LongTerm, "hello world"))
        .await
        .unwrap();

    // Inject blank lines, then reload: the valid entry survives, blanks skipped.
    let mut content = std::fs::read_to_string(&path).unwrap();
    content.insert_str(0, "\n\n");
    content.push_str("\n\n");
    std::fs::write(&path, content).unwrap();

    let reloaded = TfIdfLocalStore::new(&path).await.unwrap();
    let res = reloaded.query("hello", None, 10).await.unwrap();
    assert!(
        res.entries
            .iter()
            .any(|se| se.entry.content.contains("hello world")),
        "entry must survive reload across blank lines"
    );
}

#[tokio::test]
async fn store_flush_fails_when_parent_is_file() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, "x").unwrap();
    let path = blocker.join("store.jsonl");

    // load: path does not exist → Ok. store(): flush → atomic write 的
    // create_dir_all(parent=file) 失败（起走统一原子写
    // helper，目录错误从写文件步骤冒出）。
    let store = TfIdfLocalStore::new(&path).await.unwrap();
    let err = store
        .store(make_entry(MemoryType::LongTerm, "x"))
        .await
        .unwrap_err();
    assert!(
        err.contains("Failed to write store file") && err.contains("mkdir"),
        "got: {err}"
    );
}

#[test]
fn entry_tokens_includes_metadata_values() {
    let mut entry = make_entry(MemoryType::LongTerm, "content alpha");
    entry
        .metadata
        .insert("k".to_string(), "metavalue beta".to_string());
    let toks = entry_tokens(&entry);
    assert!(toks.contains(&"metavalue".to_string()), "tokens: {toks:?}");
    assert!(toks.contains(&"beta".to_string()), "tokens: {toks:?}");
    assert!(toks.contains(&"content".to_string()), "tokens: {toks:?}");
    // Tags were already covered elsewhere but assert for completeness.
    let mut tagged = make_entry(MemoryType::LongTerm, "body");
    tagged.tags = vec!["TagWord".to_string()];
    assert!(entry_tokens(&tagged).contains(&"tagword".to_string()));
}

#[test]
fn tfidf_score_empty_inputs_return_zero() {
    let doc = vec!["a".to_string(), "b".to_string()];
    let mut df = HashMap::new();
    df.insert("a".to_string(), 1);
    df.insert("b".to_string(), 1);
    // Empty query tokens.
    assert_eq!(tfidf_score(&[], &doc, 5, &df), 0.0);
    // Empty doc tokens.
    let q = vec!["a".to_string()];
    assert_eq!(tfidf_score(&q, &[], 5, &df), 0.0);
    // Zero total docs.
    assert_eq!(tfidf_score(&q, &doc, 0, &df), 0.0);
}

#[test]
fn tfidf_score_df_zero_terms_contribute_nothing() {
    let q = vec!["zz".to_string()];
    let doc = vec!["zz".to_string()];
    let mut df = HashMap::new();
    df.insert("zz".to_string(), 0); // query-side df==0 continue → norms stay 0
    assert_eq!(tfidf_score(&q, &doc, 5, &df), 0.0);

    // Doc-side df==0 continue: query term has df, an extra doc term does not.
    let mut df2 = HashMap::new();
    df2.insert("a".to_string(), 2);
    let q2 = vec!["a".to_string()];
    let doc2 = vec!["a".to_string(), "b".to_string()];
    let score = tfidf_score(&q2, &doc2, 5, &df2);
    assert!(score > 0.0 && score <= 1.0, "got {score}");
}

// ---- coverage: TfIdf flush directory-creation failure arm ----

#[tokio::test]
async fn tfidf_flush_fails_when_parent_is_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"x").unwrap();

    // Constructor only records the path; the parent check fires on flush()
    // （起走统一原子写 helper，目录错误从写文件步骤冒出）。
    let store = TfIdfLocalStore::new(blocker.join("store.jsonl"))
        .await
        .unwrap();
    let err = match store.store(make_entry(MemoryType::LongTerm, "x")).await {
        Err(e) => e,
        Ok(_) => panic!("flushing into a parent-is-file path must fail"),
    };
    assert!(
        err.contains("Failed to write store file") && err.contains("mkdir"),
        "got: {err}"
    );
}

// ---- MemoryStore 契约套件：TfIdfLocalStore 端挂接 ----
// 契约驱动本体在 crate::contract_tests（双后端共享），此处只做实例化。
// 每个契约用独立 tempdir + 独立 store，杜绝用例间状态串扰。

macro_rules! contract_on_tfidf {
    ($fn_name:ident, $contract:path) => {
        #[tokio::test]
        async fn $fn_name() {
            let dir = tempfile::tempdir().unwrap();
            let store = TfIdfLocalStore::new(dir.path().join("contract.jsonl"))
                .await
                .unwrap();
            $contract(&store).await;
        }
    };
}

contract_on_tfidf!(
    contract_tfidf_store_get_roundtrip,
    crate::contract_tests::contract_store_get_roundtrip
);
contract_on_tfidf!(
    contract_tfidf_get_missing_is_none,
    crate::contract_tests::contract_get_missing_is_none
);
contract_on_tfidf!(
    contract_tfidf_delete_true_then_false,
    crate::contract_tests::contract_delete_true_then_false
);
contract_on_tfidf!(
    contract_tfidf_query_match_and_miss,
    crate::contract_tests::contract_query_match_and_miss
);
contract_on_tfidf!(
    contract_tfidf_query_type_filter,
    crate::contract_tests::contract_query_type_filter
);
contract_on_tfidf!(
    contract_tfidf_query_limit_respected_total_kept,
    crate::contract_tests::contract_query_limit_respected_total_kept
);
contract_on_tfidf!(
    contract_tfidf_query_limit_zero_defaults,
    crate::contract_tests::contract_query_limit_zero_defaults
);
contract_on_tfidf!(
    contract_tfidf_list_limit_zero_unlimited,
    crate::contract_tests::contract_list_limit_zero_unlimited
);
contract_on_tfidf!(
    contract_tfidf_query_ranks_full_overlap_first,
    crate::contract_tests::contract_query_ranks_full_overlap_first
);
contract_on_tfidf!(
    contract_tfidf_query_tags_searchable,
    crate::contract_tests::contract_query_tags_searchable
);
contract_on_tfidf!(
    contract_tfidf_update_replaces_in_place,
    crate::contract_tests::contract_update_replaces_in_place
);
contract_on_tfidf!(
    contract_tfidf_update_missing_inserts,
    crate::contract_tests::contract_update_missing_inserts
);
contract_on_tfidf!(
    contract_tfidf_list_type_filter_and_pagination,
    crate::contract_tests::contract_list_type_filter_and_pagination
);
contract_on_tfidf!(
    contract_tfidf_list_empty_store,
    crate::contract_tests::contract_list_empty_store
);
contract_on_tfidf!(
    contract_tfidf_close_ok,
    crate::contract_tests::contract_close_ok
);

// ---- TfIdfLocalStore 本地语义锁（契约边界之外，见 contract_tests 模块头）----

#[tokio::test]
async fn tfidf_update_does_not_archive() {
    // 关键分歧锁（本契约套件的立项动因）：update 是「原地维护」语义，
    // 必须走覆盖路径——若未来改回默认 delete+store 实现，delete 的
    // archive-on-forget sidecar 会把活跃条目误写进归档文件，此测试即红。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = TfIdfLocalStore::new(&path).await.unwrap();

    let mut e = make_entry(MemoryType::LongTerm, "active living entry");
    e.id = "live-1".to_string();
    store.store(e).await.unwrap();

    let mut updated = make_entry(MemoryType::LongTerm, "active refreshed entry");
    updated.id = "live-1".to_string();
    store.update(updated).await.unwrap();

    assert!(
        !dir.path().join("store.archive.jsonl").exists(),
        "update 不得触碰归档 sidecar（活跃条目不是被遗忘的条目）"
    );
    assert!(store.get("live-1").await.unwrap().is_some());
}

#[tokio::test]
async fn tfidf_store_duplicate_id_replaces() {
    // 本地语义：store 对同 id 是替换（Map 语义）——与 LocalStore 的 Vec
    // 追加语义相反；更新必须走 update（原位替换且不触归档）。
    let dir = tempfile::tempdir().unwrap();
    let store = TfIdfLocalStore::new(dir.path().join("store.jsonl"))
        .await
        .unwrap();

    let mut first = make_entry(MemoryType::LongTerm, "first");
    first.id = "dup-1".to_string();
    store.store(first).await.unwrap();
    let mut second = make_entry(MemoryType::LongTerm, "second");
    second.id = "dup-1".to_string();
    store.store(second).await.unwrap();

    let all = store.list(None, 100, 0).await.unwrap();
    assert_eq!(all.len(), 1, "同 id store 替换不追加");
    let got = store.get("dup-1").await.unwrap().unwrap();
    assert_eq!(got.content, "second");
}

#[tokio::test]
async fn tfidf_query_limit_zero_uses_default_ten() {
    // 本地语义：query limit=0 视为默认档 10（BUG-20261121-038 起 LocalStore
    // 同口径——两族统一，另有 contract_query_limit_zero_defaults 双后端锁）。
    let dir = tempfile::tempdir().unwrap();
    let store = TfIdfLocalStore::new(dir.path().join("store.jsonl"))
        .await
        .unwrap();
    for _i in 0..3 {
        store
            .store(make_entry(MemoryType::LongTerm, "tolpa seed"))
            .await
            .unwrap();
    }
    let res = store.query("tolpa", None, 0).await.unwrap();
    assert_eq!(res.total, 3);
    assert_eq!(res.entries.len(), 3, "limit=0 走默认档，不全空");
}

#[tokio::test]
async fn tfidf_list_limit_zero_is_unlimited() {
    // 本地语义：list limit=0 = 不限（BUG-20261121-038 起 LocalStore
    // 同口径——两族统一，另有 contract_list_limit_zero_unlimited 双后端锁）。
    let dir = tempfile::tempdir().unwrap();
    let store = TfIdfLocalStore::new(dir.path().join("store.jsonl"))
        .await
        .unwrap();
    for i in 0..3 {
        store
            .store(make_entry(MemoryType::LongTerm, &format!("entry {i}")))
            .await
            .unwrap();
    }
    assert_eq!(store.list(None, 0, 0).await.unwrap().len(), 3);
}

#[tokio::test]
async fn tfidf_list_orders_by_created_at_desc() {
    // 本地语义：list 按 created_at 倒序（LocalStore 保持插入序）。
    // 同毫秒创建的条目时间戳可能相同，用显式 created_at 拉开。
    use chrono::Local;
    let dir = tempfile::tempdir().unwrap();
    let store = TfIdfLocalStore::new(dir.path().join("store.jsonl"))
        .await
        .unwrap();

    let mut oldest = make_entry(MemoryType::LongTerm, "oldest");
    oldest.id = "ord-1".to_string();
    oldest.created_at = Local::now() - chrono::Duration::hours(2);
    let mut middle = make_entry(MemoryType::LongTerm, "middle");
    middle.id = "ord-2".to_string();
    middle.created_at = Local::now() - chrono::Duration::hours(1);
    let mut newest = make_entry(MemoryType::LongTerm, "newest");
    newest.id = "ord-3".to_string();

    // 插入顺序故意与时间序相反，证明排序来自 created_at 而非插入序。
    store.store(oldest).await.unwrap();
    store.store(newest).await.unwrap();
    store.store(middle).await.unwrap();

    let ids: Vec<String> = store
        .list(None, 100, 0)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect();
    assert_eq!(ids, vec!["ord-3", "ord-2", "ord-1"]);
}

// ============================================================
// BUG-20261130-070 F3：flush 串行锁（旧快照后完成覆盖新条目）
// ============================================================

#[tokio::test]
async fn concurrent_store_calls_both_persisted() {
    // 回归锁：快照与落盘分离时 A(insert e1)→快照[e1]、B(insert e2)→
    // 快照[e1,e2]、B 落盘、A 落盘会把 e2 从磁盘抹掉——store(e2) 已返回
    // 成功 id，重启即丢。flush_lock 下快照顺序 = 落盘顺序，最后落盘者
    // 快照必然包含全部已确认写入。
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("store.jsonl");
    let store = std::sync::Arc::new(TfIdfLocalStore::new(&path).await.unwrap());
    let e1 = make_entry(MemoryType::LongTerm, "alpha doc");
    let e2 = make_entry(MemoryType::LongTerm, "beta doc");
    let (s1, s2) = (store.clone(), store.clone());
    let (r1, r2) = tokio::join!(s1.store(e1), s2.store(e2));
    let id1 = r1.unwrap();
    let id2 = r2.unwrap();

    // 重开实例从盘回载：两条都必须在。
    let reloaded = TfIdfLocalStore::new(&path).await.unwrap();
    assert!(reloaded.get(&id1).await.unwrap().is_some(), "e1 必须落盘");
    assert!(
        reloaded.get(&id2).await.unwrap().is_some(),
        "e2 不得被陈旧 flush 覆盖抹掉（store 已返回成功 id，重启即丢 = 数据丢失）"
    );
}

// BUG-20261230-002 回归钉：entries 底座 HashMap 迭代序进程随机，created_at
// 同刻平局必须按 id 升序决胜——limit/offset 分页内容逐进程确定。
#[tokio::test]
async fn test_list_created_at_ties_sorted_by_id() {
    let dir = tempfile::tempdir().unwrap();
    let store = TfIdfLocalStore::new(dir.path().join("store.jsonl"))
        .await
        .unwrap();
    let ts = chrono::Local::now();
    let mut ids = Vec::new();
    for name in ["r9", "r2", "r5", "r1", "r7"] {
        let mut e = Entry::new(MemoryType::LongTerm, name.to_string());
        e.id = name.to_string();
        e.created_at = ts;
        e.updated_at = ts;
        store.store(e).await.unwrap();
        ids.push(name.to_string());
    }
    // 全量列表（limit=0 = 取尽）：created_at 平局 → id 升序。
    let all = store.list(None, 0, 0).await.unwrap();
    let got: Vec<String> = all.iter().map(|e| e.id.clone()).collect();
    let mut want = ids.clone();
    want.sort();
    assert_eq!(got, want, "created_at 平局必须按 id 升序");
    // 分页第二页（limit 2, offset 3）= 排序后跳过前 3 条 → ["r7", "r9"]。
    let page = store.list(None, 2, 3).await.unwrap();
    let got2: Vec<String> = page.iter().map(|e| e.id.clone()).collect();
    assert_eq!(got2, vec!["r7".to_string(), "r9".to_string()]);
}
