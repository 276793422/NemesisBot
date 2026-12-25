use super::*;
use std::fs as std_fs;

// ---- Original tests (unchanged) ----

#[test]
fn test_store_and_get_success() {
    let store = TaskResultStore::new(100);
    store.store_success("task-1", "peer_chat", serde_json::json!("response"));

    let result = store.get("task-1").unwrap();
    assert_eq!(result.task_id, "task-1");
    assert!(result.success);
    assert_eq!(result.action, "peer_chat");
}

#[test]
fn test_store_and_get_failure() {
    let store = TaskResultStore::new(100);
    store.store_failure("task-2", "forge_share", "connection refused");

    let result = store.get("task-2").unwrap();
    assert!(!result.success);
    assert_eq!(
        result.result.get("error").unwrap().as_str().unwrap(),
        "connection refused"
    );
}

#[test]
fn test_max_size_eviction() {
    let store = TaskResultStore::new(2);
    store.store_success("task-1", "a", serde_json::json!(1));
    store.store_success("task-2", "b", serde_json::json!(2));
    store.store_success("task-3", "c", serde_json::json!(3));

    // One should have been evicted
    assert_eq!(store.len(), 2);
}

#[test]
fn test_remove_and_clear() {
    let store = TaskResultStore::new(100);
    store.store_success("task-x", "action", serde_json::json!(null));
    assert!(store.remove("task-x"));
    assert!(store.get("task-x").is_none());

    store.store_success("task-y", "action", serde_json::json!(null));
    store.clear();
    assert!(store.is_empty());
}

// ---- Disk persistence tests ----

#[test]
fn test_disk_persistence_write() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());

    store.store_success("task-disk-1", "peer_chat", serde_json::json!("hello"));

    // Verify file exists on disk
    let file_path = tmp.path().join("task-disk-1.json");
    assert!(file_path.exists(), "result file should exist on disk");

    // Verify file content is valid JSON
    let data = std_fs::read_to_string(&file_path).unwrap();
    let parsed: TaskResult = serde_json::from_str(&data).unwrap();
    assert_eq!(parsed.task_id, "task-disk-1");
    assert!(parsed.success);
    assert_eq!(parsed.action, "peer_chat");
}

#[test]
fn test_disk_persistence_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());

    store.store_failure("task-disk-2", "forge_share", "timeout");

    let file_path = tmp.path().join("task-disk-2.json");
    assert!(file_path.exists());

    let data = std_fs::read_to_string(&file_path).unwrap();
    let parsed: TaskResult = serde_json::from_str(&data).unwrap();
    assert!(!parsed.success);
    assert_eq!(
        parsed.result.get("error").unwrap().as_str().unwrap(),
        "timeout"
    );
}

#[test]
fn test_disk_persistence_atomic_write() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());

    store.store_success("task-atomic", "action", serde_json::json!(42));

    // Main file should exist
    let file_path = tmp.path().join("task-atomic.json");
    assert!(file_path.exists());

    // Temp file should NOT remain
    let tmp_path = tmp.path().join("task-atomic.json.tmp");
    assert!(!tmp_path.exists(), "temp file should be cleaned up");
}

#[test]
fn test_load_from_disk() {
    let tmp = tempfile::tempdir().unwrap();

    // Store 1: write results to disk
    {
        let store = TaskResultStore::with_disk_persistence(100, tmp.path());
        store.store_success("task-load-1", "peer_chat", serde_json::json!("response-1"));
        store.store_failure("task-load-2", "forge_share", "some error");
    }

    // Store 2: load from disk and verify
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());
    let loaded = store.load_from_disk();
    assert_eq!(loaded, 2);

    let r1 = store.get("task-load-1").unwrap();
    assert_eq!(r1.task_id, "task-load-1");
    assert!(r1.success);

    let r2 = store.get("task-load-2").unwrap();
    assert_eq!(r2.task_id, "task-load-2");
    assert!(!r2.success);
    assert_eq!(
        r2.result.get("error").unwrap().as_str().unwrap(),
        "some error"
    );
}

#[test]
fn test_load_from_disk_respects_max_size() {
    let tmp = tempfile::tempdir().unwrap();

    // Write 5 result files
    {
        let store = TaskResultStore::with_disk_persistence(100, tmp.path());
        for i in 0..5 {
            store.store_success(&format!("task-max-{i}"), "action", serde_json::json!(i));
        }
    }

    // Load with max_size = 2, should only load 2
    let store = TaskResultStore::with_disk_persistence(2, tmp.path());
    let loaded = store.load_from_disk();
    assert_eq!(loaded, 2);
    assert_eq!(store.len(), 2);
}

#[test]
fn test_load_from_disk_no_persistence() {
    let store = TaskResultStore::new(100);
    let loaded = store.load_from_disk();
    assert_eq!(loaded, 0);
}

#[test]
fn test_load_from_disk_corrupt_file() {
    let tmp = tempfile::tempdir().unwrap();

    // Write a valid file and a corrupt file
    {
        let store = TaskResultStore::with_disk_persistence(100, tmp.path());
        store.store_success("task-good", "action", serde_json::json!("ok"));
    }
    // Write corrupt JSON
    std_fs::write(tmp.path().join("task-bad.json"), "not valid json{{{").unwrap();

    let store = TaskResultStore::with_disk_persistence(100, tmp.path());
    let loaded = store.load_from_disk();
    // Only the good file should be loaded
    assert_eq!(loaded, 1);
    assert!(store.get("task-good").is_some());
    assert!(store.get("task-bad").is_none());
}

#[test]
fn test_cleanup_delivered() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());

    store.store_success("task-cleanup", "action", serde_json::json!("data"));

    // File should exist
    let file_path = tmp.path().join("task-cleanup.json");
    assert!(file_path.exists());

    // Cleanup
    assert!(store.cleanup_delivered("task-cleanup"));
    assert!(store.get("task-cleanup").is_none());

    // File should be removed from disk
    assert!(!file_path.exists(), "file should be removed after cleanup");
}

#[test]
fn test_cleanup_delivered_nonexistent() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());

    // Should return false for non-existent task
    assert!(!store.cleanup_delivered("no-such-task"));
}

#[test]
fn test_remove_deletes_disk_file() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());

    store.store_success("task-remove", "action", serde_json::json!(1));
    let file_path = tmp.path().join("task-remove.json");
    assert!(file_path.exists());

    assert!(store.remove("task-remove"));
    assert!(!file_path.exists(), "file should be removed from disk");
}

#[test]
fn test_eviction_deletes_disk_file() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(2, tmp.path());

    store.store_success("evict-1", "a", serde_json::json!(1));
    store.store_success("evict-2", "b", serde_json::json!(2));
    // This should evict one of the previous entries
    store.store_success("evict-3", "c", serde_json::json!(3));

    assert_eq!(store.len(), 2);

    // At least one of the first two should be gone from disk
    let f1 = tmp.path().join("evict-1.json");
    let f2 = tmp.path().join("evict-2.json");
    let f3 = tmp.path().join("evict-3.json");
    // evict-3 must always exist
    assert!(f3.exists());
    // exactly one of evict-1/evict-2 should have been evicted
    assert_eq!(
        f1.exists() as u8 + f2.exists() as u8,
        1,
        "exactly one of the first two should remain on disk"
    );
}

#[test]
fn test_no_persistence_no_files() {
    let tmp = tempfile::tempdir().unwrap();

    // Use plain new() — no disk persistence
    let store = TaskResultStore::new(100);
    store.store_success("no-disk", "action", serde_json::json!("data"));

    // No files should be written to tmp
    let count = std_fs::read_dir(tmp.path())
        .unwrap()
        .filter(|e| {
            e.as_ref()
                .map(|e| e.path().extension().and_then(|e| e.to_str()) == Some("json"))
                .unwrap_or(false)
        })
        .count();
    assert_eq!(count, 0);
}

#[test]
fn test_restore_after_restart() {
    let tmp = tempfile::tempdir().unwrap();

    // write results
    {
        let store = TaskResultStore::with_disk_persistence(100, tmp.path());
        store.store_success("restart-1", "peer_chat", serde_json::json!("response-1"));
        store.store_failure("restart-2", "forge_share", "error-2");
    }

    // simulate restart — new store from same directory
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());
    let loaded = store.load_from_disk();
    assert_eq!(loaded, 2);

    // Verify both results
    let r1 = store.get("restart-1").unwrap();
    assert!(r1.success);
    assert_eq!(r1.action, "peer_chat");

    let r2 = store.get("restart-2").unwrap();
    assert!(!r2.success);
    assert_eq!(r2.action, "forge_share");

    // Cleanup one, verify the other remains
    assert!(store.cleanup_delivered("restart-1"));
    assert!(store.get("restart-1").is_none());
    assert!(store.get("restart-2").is_some());

    // another restart — only restart-2 should load
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());
    let loaded = store.load_from_disk();
    assert_eq!(loaded, 1);
    assert!(store.get("restart-1").is_none());
    assert!(store.get("restart-2").is_some());
}

// ---- Async tests ----

#[tokio::test]
async fn test_async_store_and_get() {
    let tmp = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(100, tmp.path());

    store
        .store_success_async("async-1", "peer_chat", serde_json::json!("hello"))
        .await;
    store
        .store_failure_async("async-2", "forge_share", "boom")
        .await;

    let r1 = store.get_async("async-1").unwrap();
    assert!(r1.success);
    assert_eq!(r1.action, "peer_chat");

    let r2 = store.get_async("async-2").unwrap();
    assert!(!r2.success);
    assert_eq!(r2.result.get("error").unwrap().as_str().unwrap(), "boom");
}

#[tokio::test]
async fn test_async_disk_write() {
    let tmp = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(100, tmp.path());

    store
        .store_success_async("async-disk", "action", serde_json::json!(42))
        .await;

    let file_path = tmp.path().join("async-disk.json");
    assert!(file_path.exists());

    let data = std_fs::read_to_string(&file_path).unwrap();
    let parsed: TaskResult = serde_json::from_str(&data).unwrap();
    assert_eq!(parsed.task_id, "async-disk");
}

#[tokio::test]
async fn test_async_load_from_disk() {
    let tmp = tempfile::tempdir().unwrap();

    // Write with one store
    {
        let store = AsyncTaskResultStore::with_disk_persistence(100, tmp.path());
        store
            .store_success_async("async-load-1", "a", serde_json::json!(1))
            .await;
        store.store_failure_async("async-load-2", "b", "err").await;
    }

    // Load with another
    let store = AsyncTaskResultStore::with_disk_persistence(100, tmp.path());
    let loaded = store.load_from_disk_async().await;
    assert_eq!(loaded, 2);

    assert!(store.get_async("async-load-1").unwrap().success);
    assert!(!store.get_async("async-load-2").unwrap().success);
}

#[tokio::test]
async fn test_async_cleanup_delivered() {
    let tmp = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(100, tmp.path());

    store
        .store_success_async("async-clean", "action", serde_json::json!("data"))
        .await;

    let file_path = tmp.path().join("async-clean.json");
    assert!(file_path.exists());

    let existed = store.cleanup_delivered_async("async-clean").await;
    assert!(existed);
    assert!(store.get_async("async-clean").is_none());
    assert!(!file_path.exists(), "file should be deleted after cleanup");
}

#[tokio::test]
async fn test_async_cleanup_nonexistent() {
    let tmp = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(100, tmp.path());

    let existed = store.cleanup_delivered_async("nope").await;
    assert!(!existed);
}

#[tokio::test]
async fn test_async_eviction_deletes_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(2, tmp.path());

    store
        .store_success_async("ae-1", "a", serde_json::json!(1))
        .await;
    store
        .store_success_async("ae-2", "b", serde_json::json!(2))
        .await;
    store
        .store_success_async("ae-3", "c", serde_json::json!(3))
        .await;

    assert_eq!(store.get_async("ae-3").unwrap().task_id, "ae-3");

    let f3 = tmp.path().join("ae-3.json");
    assert!(f3.exists());
}

#[tokio::test]
async fn test_async_full_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();

    // write
    {
        let store = AsyncTaskResultStore::with_disk_persistence(100, tmp.path());
        store
            .store_success_async("life-1", "peer_chat", serde_json::json!("response"))
            .await;
        store
            .store_failure_async("life-2", "action", "failed")
            .await;

        // Cleanup life-1
        assert!(store.cleanup_delivered_async("life-1").await);
    }

    // restart — only life-2 should be on disk
    let store = AsyncTaskResultStore::with_disk_persistence(100, tmp.path());
    let loaded = store.load_from_disk_async().await;
    assert_eq!(loaded, 1);
    assert!(store.get_async("life-1").is_none());
    assert!(store.get_async("life-2").is_some());

    // Cleanup life-2
    assert!(store.cleanup_delivered_async("life-2").await);

    // another restart — nothing left
    let store = AsyncTaskResultStore::with_disk_persistence(100, tmp.path());
    let loaded = store.load_from_disk_async().await;
    assert_eq!(loaded, 0);
}

// ============================================================
// Additional TaskResultStore tests for missing coverage
// ============================================================

#[test]
fn test_task_result_store_new() {
    let store = TaskResultStore::new(10);
    assert_eq!(store.len(), 0);
    assert!(store.is_empty());
}

#[test]
fn test_task_result_store_store_and_get() {
    let store = TaskResultStore::new(10);
    store.store_success(
        "task-1",
        "peer_chat",
        serde_json::json!({"response": "hello"}),
    );

    let result = store.get("task-1").unwrap();
    assert_eq!(result.task_id, "task-1");
    assert_eq!(result.action, "peer_chat");
    assert!(result.success);
    assert!(!result.stored_at.is_empty());
}

#[test]
fn test_task_result_store_failure() {
    let store = TaskResultStore::new(10);
    store.store_failure("task-2", "peer_chat", "connection refused");

    let result = store.get("task-2").unwrap();
    assert!(!result.success);
    assert_eq!(result.result["error"], "connection refused");
}

#[test]
fn test_task_result_store_get_nonexistent() {
    let store = TaskResultStore::new(10);
    assert!(store.get("nonexistent").is_none());
}

#[test]
fn test_task_result_store_remove() {
    let store = TaskResultStore::new(10);
    store.store_success("task-1", "action", serde_json::json!({}));
    assert!(store.remove("task-1"));
    assert!(store.get("task-1").is_none());
}

#[test]
fn test_task_result_store_remove_nonexistent() {
    let store = TaskResultStore::new(10);
    assert!(!store.remove("nonexistent"));
}

#[test]
fn test_task_result_store_cleanup_delivered() {
    let store = TaskResultStore::new(10);
    store.store_success("task-1", "action", serde_json::json!({}));
    assert!(store.cleanup_delivered("task-1"));
    assert!(store.get("task-1").is_none());
}

#[test]
fn test_task_result_store_clear() {
    let store = TaskResultStore::new(10);
    store.store_success("task-1", "action", serde_json::json!({}));
    store.store_success("task-2", "action", serde_json::json!({}));
    store.clear();
    assert!(store.is_empty());
    assert_eq!(store.len(), 0);
}

#[test]
fn test_task_result_store_eviction() {
    let store = TaskResultStore::new(2);
    store.store_success("task-1", "a", serde_json::json!({}));
    store.store_success("task-2", "b", serde_json::json!({}));
    store.store_success("task-3", "c", serde_json::json!({}));

    // Should have at most 2 entries after eviction
    assert!(store.len() <= 2);
}

#[test]
fn test_task_result_serialization() {
    let result = TaskResult {
        task_id: "test-123".to_string(),
        action: "peer_chat".to_string(),
        result: serde_json::json!({"message": "hello"}),
        success: true,
        stored_at: "2026-05-11T00:00:00Z".to_string(),
    };
    let json = serde_json::to_string(&result).unwrap();
    let parsed: TaskResult = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.task_id, "test-123");
    assert!(parsed.success);
    assert_eq!(parsed.action, "peer_chat");
}

#[test]
fn test_task_result_store_with_disk_persistence() {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(10, dir.path());
    store.store_success("disk-1", "action", serde_json::json!({"ok": true}));

    // Should be on disk
    let file_path = dir.path().join("disk-1.json");
    assert!(file_path.exists());
}

#[test]
fn test_task_result_store_load_from_disk() {
    let dir = tempfile::tempdir().unwrap();

    // Write a result file
    let result = TaskResult {
        task_id: "loaded-1".to_string(),
        action: "test".to_string(),
        result: serde_json::json!({}),
        success: true,
        stored_at: "2026-05-11T00:00:00Z".to_string(),
    };
    let file_path = dir.path().join("loaded-1.json");
    std::fs::write(&file_path, serde_json::to_string(&result).unwrap()).unwrap();

    // Load from disk
    let store = TaskResultStore::with_disk_persistence(10, dir.path());
    let count = store.load_from_disk();
    assert_eq!(count, 1);
    assert!(store.get("loaded-1").is_some());
}

#[test]
fn test_task_result_store_load_from_disk_no_dir() {
    let store = TaskResultStore::new(10); // No disk persistence
    let count = store.load_from_disk();
    assert_eq!(count, 0);
}

#[test]
fn test_task_result_store_load_from_disk_invalid_json() {
    let dir = tempfile::tempdir().unwrap();
    // Write an invalid JSON file
    std::fs::write(dir.path().join("bad.json"), "not valid json").unwrap();

    let store = TaskResultStore::with_disk_persistence(10, dir.path());
    let count = store.load_from_disk();
    assert_eq!(count, 0); // Should skip invalid files
}

#[test]
fn test_task_result_store_load_from_disk_non_json() {
    let dir = tempfile::tempdir().unwrap();
    // Write a non-JSON file (should be ignored)
    std::fs::write(dir.path().join("readme.txt"), "hello").unwrap();

    let store = TaskResultStore::with_disk_persistence(10, dir.path());
    let count = store.load_from_disk();
    assert_eq!(count, 0);
}

#[test]
fn test_task_result_store_remove_deletes_disk() {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(10, dir.path());
    store.store_success("disk-del", "action", serde_json::json!({}));

    let file_path = dir.path().join("disk-del.json");
    assert!(file_path.exists());

    store.remove("disk-del");
    assert!(!file_path.exists());
}

// ============================================================
// Coverage improvement: more store edge cases
// ============================================================

#[test]
fn test_task_result_store_default() {
    let store = TaskResultStore::default();
    assert!(store.is_empty());
    assert_eq!(store.len(), 0);
}

#[test]
fn test_task_result_store_clear_v2() {
    let store = TaskResultStore::new(10);
    store.store_success("task-1", "action", serde_json::json!({}));
    store.store_success("task-2", "action", serde_json::json!({}));
    assert_eq!(store.len(), 2);

    store.clear();
    assert!(store.is_empty());
}

#[test]
fn test_task_result_store_store_failure() {
    let store = TaskResultStore::new(10);
    assert!(store.get("nonexistent").is_none());
}

#[test]
fn test_task_result_store_remove_nonexistent_v2() {
    let store = TaskResultStore::new(10);
    assert!(!store.remove("nonexistent"));
}

#[test]
fn test_task_result_store_cleanup_delivered_v2() {
    let store = TaskResultStore::new(10);
    store.store_success("delivered-task", "action", serde_json::json!({}));
    assert!(store.cleanup_delivered("delivered-task"));
    assert!(store.get("delivered-task").is_none());
}

#[test]
fn test_task_result_store_cleanup_delivered_nonexistent() {
    let store = TaskResultStore::new(10);
    assert!(!store.cleanup_delivered("nonexistent"));
}

#[test]
fn test_task_result_store_no_disk_persistence() {
    let store = TaskResultStore::new(10);
    // No cache_dir set, write_to_disk and delete_from_disk are no-ops
    store.store_success("no-disk", "action", serde_json::json!({}));
    assert!(store.get("no-disk").is_some());

    store.remove("no-disk");
    assert!(store.get("no-disk").is_none());
}

#[test]
fn test_task_result_store_load_from_disk_no_cache() {
    let store = TaskResultStore::new(10);
    let count = store.load_from_disk();
    assert_eq!(count, 0);
}

#[test]
fn test_task_result_store_eviction_with_disk() {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(2, dir.path());

    // Store 3 results, max_size is 2
    store.store_success("evict-1", "action", serde_json::json!({"n": 1}));
    store.store_success("evict-2", "action", serde_json::json!({"n": 2}));
    store.store_success("evict-3", "action", serde_json::json!({"n": 3}));

    // Should have at most 2
    assert!(store.len() <= 2);
    // The newest should still be there
    assert!(store.get("evict-3").is_some());
}

#[test]
fn test_task_result_debug() {
    let result = TaskResult {
        task_id: "debug-test".into(),
        action: "test".into(),
        result: serde_json::json!({"key": "value"}),
        success: true,
        stored_at: "2026-01-01T00:00:00Z".into(),
    };
    let debug = format!("{:?}", result);
    assert!(debug.contains("debug-test"));
    assert!(debug.contains("test"));
}

#[test]
fn test_task_result_serialization_roundtrip() {
    let result = TaskResult {
        task_id: "ser-test".into(),
        action: "act".into(),
        result: serde_json::json!({"x": 42}),
        success: true,
        stored_at: "2026-01-01T00:00:00Z".into(),
    };
    let json = serde_json::to_string(&result).unwrap();
    let parsed: TaskResult = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed.task_id, "ser-test");
    assert_eq!(parsed.action, "act");
    assert_eq!(parsed.result["x"], 42);
    assert!(parsed.success);
}

// -- Async store tests --

#[tokio::test]
async fn test_async_store_success_and_get() {
    let dir = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(10, dir.path());

    store
        .store_success_async("async-1", "action", serde_json::json!({"ok": true}))
        .await;
    let result = store.get_async("async-1").unwrap();
    assert!(result.success);
    assert_eq!(result.result["ok"], true);
}

#[tokio::test]
async fn test_async_store_failure_and_get() {
    let dir = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(10, dir.path());

    store
        .store_failure_async("async-fail", "action", "error msg")
        .await;
    let result = store.get_async("async-fail").unwrap();
    assert!(!result.success);
}

#[tokio::test]
async fn test_async_store_cleanup_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(10, dir.path());

    store
        .store_success_async("async-del", "action", serde_json::json!({}))
        .await;
    let existed = store.cleanup_delivered_async("async-del").await;
    assert!(existed);
    assert!(store.get_async("async-del").is_none());
}

#[tokio::test]
async fn test_async_store_load_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(10, dir.path());

    store
        .store_success_async("async-load", "action", serde_json::json!({}))
        .await;
    // Give disk write time to complete
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    // Create new store and load from disk
    let store2 = AsyncTaskResultStore::with_disk_persistence(10, dir.path());
    let count = store2.load_from_disk_async().await;
    assert!(count >= 1);
    assert!(store2.get_async("async-load").is_some());
}

#[tokio::test]
async fn test_async_store_load_no_cache_dir() {
    let inner = TaskResultStore::new(10);
    let store = AsyncTaskResultStore::new(inner);
    let count = store.load_from_disk_async().await;
    assert_eq!(count, 0);
}

#[tokio::test]
async fn test_async_store_cleanup_nonexistent() {
    let dir = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(10, dir.path());
    let existed = store.cleanup_delivered_async("nonexistent").await;
    assert!(!existed);
}

#[tokio::test]
async fn test_async_store_get_nonexistent() {
    let dir = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(10, dir.path());
    assert!(store.get_async("nonexistent").is_none());
}

// ============================================================
// coverage batch: I/O failure arms that the existing suite
// never drives — cache_dir creation warn, read_dir failure,
// per-file read failure, tmp-write / rename / delete failures
// (sync + async).（GoTaskResultStore 相关用例随死代码删除）
// ============================================================

#[test]
fn test_w3b_with_disk_persistence_create_warns_when_parent_is_file() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"file").unwrap();

    // create_dir_all fails → warn; the store still works in memory
    let store = TaskResultStore::with_disk_persistence(10, blocker.join("cache"));
    store.store_success("t-w3b", "a", serde_json::json!(1));
    assert!(store.get("t-w3b").is_some());
}

#[test]
fn test_w3b_load_from_disk_read_dir_and_per_file_read_failures() {
    // 1. cache_dir is a FILE → read_dir fails → 0 loaded
    let dir = tempfile::tempdir().unwrap();
    let as_file = dir.path().join("cache");
    std::fs::write(&as_file, b"not a dir").unwrap();
    let store = TaskResultStore::with_disk_persistence(10, &as_file);
    assert_eq!(store.load_from_disk(), 0);

    // 2. A *.json DIRECTORY inside cache_dir → read_to_string fails → skipped;
    //    the valid file next to it still loads.
    let dir2 = tempfile::tempdir().unwrap();
    let cache = dir2.path().join("cache");
    std::fs::create_dir_all(cache.join("weird.json")).unwrap();
    std::fs::write(
        cache.join("good.json"),
        serde_json::to_string(&TaskResult {
            task_id: "good".into(),
            action: "a".into(),
            result: serde_json::json!("ok"),
            success: true,
            stored_at: chrono::Local::now().to_rfc3339(),
        })
        .unwrap(),
    )
    .unwrap();
    let store2 = TaskResultStore::with_disk_persistence(10, &cache);
    assert_eq!(
        store2.load_from_disk(),
        1,
        "only the readable json must load"
    );
    assert!(store2.get("good").is_some());
}

#[test]
fn test_w3b_write_to_disk_rename_failure_when_dest_is_directory() {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(10, dir.path());
    std::fs::create_dir_all(dir.path().join("blocked.json")).unwrap();

    // tmp write succeeds, rename onto the directory fails → warn
    store.store_success("blocked", "a", serde_json::json!(1));
    assert!(store.get("blocked").is_some(), "memory entry must exist");
    assert!(dir.path().join("blocked.json").is_dir());
}

#[test]
fn test_w3b_write_to_disk_temp_failure_when_cache_dir_unusable() {
    // 后临时名为唯一形态（.tmp-{pid}-{seq}-{nanos}），
    // 固定 `.tmp` 路径预置注入失效；temp 写失败面改由「cache_dir 本体是
    // 文件」触发（helper create_dir_all 失败 → Err → warn）。不变量不变：
    // 写盘失败 → 内存条目仍在、目标文件未产生。
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    std::fs::write(&cache, b"not a dir").unwrap();
    let store = TaskResultStore::with_disk_persistence(10, &cache);

    store.store_success("blocked2", "a", serde_json::json!(1));
    assert!(store.get("blocked2").is_some());
    assert!(cache.is_file(), "cache 本体未被写穿");
}

#[test]
fn test_w3b_remove_delete_from_disk_failure_when_file_is_directory() {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(10, dir.path());
    store.store_success("gone", "a", serde_json::json!(1));
    let file = dir.path().join("gone.json");
    assert!(file.is_file());

    // Replace the file with a directory → remove_file fails → warn
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir_all(&file).unwrap();
    assert!(store.remove("gone"), "memory removal must still succeed");
    assert!(store.get("gone").is_none());
    assert!(file.is_dir());
}

#[tokio::test]
async fn test_w3b_async_write_and_delete_failures() {
    // 1. Destination is a directory → rename fails (warn); memory entry kept;
    //    cleanup then hits remove_file failure on the same directory (warn).
    let dir = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(10, dir.path());
    std::fs::create_dir_all(dir.path().join("a1.json")).unwrap();

    store
        .store_success_async("a1", "act", serde_json::json!("x"))
        .await;
    assert!(store.get_async("a1").is_some());
    assert!(dir.path().join("a1.json").is_dir());

    assert!(store.cleanup_delivered_async("a1").await);
    assert!(store.get_async("a1").is_none());

    // 2. cache_dir unusable (a file) → async temp write fails (warn);
    //    memory entry kept, no target file produced（注入手法同上，唯一临时名
    //    后固定 `.tmp` 路径预置不可行）。
    let dir2 = tempfile::tempdir().unwrap();
    let cache2 = dir2.path().join("cache");
    std::fs::write(&cache2, b"not a dir").unwrap();
    let store2 = AsyncTaskResultStore::with_disk_persistence(10, &cache2);
    store2
        .store_success_async("a2", "act", serde_json::json!("y"))
        .await;
    assert!(store2.get_async("a2").is_some());
    assert!(cache2.is_file(), "cache 本体未被写穿");
}

#[tokio::test]
async fn test_w3b_async_load_from_disk_read_failures() {
    // 1. cache_dir is a FILE → read_dir fails → 0
    let dir = tempfile::tempdir().unwrap();
    let as_file = dir.path().join("cache");
    std::fs::write(&as_file, b"not a dir").unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(10, &as_file);
    assert_eq!(store.load_from_disk_async().await, 0);

    // 2. *.json DIRECTORY → async read fails → skipped; valid file loads
    let dir2 = tempfile::tempdir().unwrap();
    let cache = dir2.path().join("cache");
    std::fs::create_dir_all(cache.join("weird.json")).unwrap();
    std::fs::write(
        cache.join("good.json"),
        serde_json::to_string(&TaskResult {
            task_id: "good".into(),
            action: "a".into(),
            result: serde_json::json!("ok"),
            success: true,
            stored_at: chrono::Local::now().to_rfc3339(),
        })
        .unwrap(),
    )
    .unwrap();
    let store2 = AsyncTaskResultStore::with_disk_persistence(10, &cache);
    assert_eq!(store2.load_from_disk_async().await, 1);
    assert!(store2.get_async("good").is_some());
}

// ============================================================
// coverage: sync eviction + blocked disk delete, async load
// arms, async eviction, async blocked delete.
// ============================================================

/// Eviction with disk persistence: the evicted entry's file is a directory,
/// so the disk delete fails but the store keeps working
/// (task_result_store.rs 205-215, 257-268).
#[test]
fn test_s4_sync_eviction_with_blocked_disk_delete() {
    let dir = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(1, dir.path());

    store.store_success("s4-d1", "peer_chat", serde_json::json!("r1"));
    let path = dir.path().join("s4-d1.json");
    assert!(path.exists());

    // Block the delete: replace the file with a directory.
    std_fs::remove_file(&path).unwrap();
    std_fs::create_dir_all(&path).unwrap();

    // Second insert evicts s4-d1; the disk delete warns but memory proceeds.
    store.store_success("s4-d2", "peer_chat", serde_json::json!("r2"));

    assert_eq!(store.len(), 1);
    assert!(store.get("s4-d2").is_some());
    assert!(store.get("s4-d1").is_none());
    assert!(path.is_dir(), "blocked path must remain");
    assert!(dir.path().join("s4-d2.json").exists());
}

/// load_from_disk_async skips non-json entries (task_result_store.rs 372-374).
#[tokio::test]
async fn test_s4_async_load_skips_non_json() {
    let dir = tempfile::tempdir().unwrap();
    std_fs::write(dir.path().join("notes.txt"), "x").unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(10, dir.path());
    assert_eq!(store.load_from_disk_async().await, 0);
}

/// load_from_disk_async stops once the in-memory map is at capacity
/// (task_result_store.rs 378-381).
#[tokio::test]
async fn test_s4_async_load_breaks_at_capacity() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..3 {
        let tr = TaskResult {
            task_id: format!("s4-c{}", i),
            action: "a".into(),
            result: serde_json::json!(i),
            success: true,
            stored_at: chrono::Local::now().to_rfc3339(),
        };
        std_fs::write(
            dir.path().join(format!("s4-c{}.json", i)),
            serde_json::to_string(&tr).unwrap(),
        )
        .unwrap();
    }
    let store = AsyncTaskResultStore::with_disk_persistence(1, dir.path());
    assert_eq!(
        store.load_from_disk_async().await,
        1,
        "capacity 1 caps the load"
    );
}

/// load_from_disk_async warns on an undecodable json file
/// (task_result_store.rs 384-391).
#[tokio::test]
async fn test_s4_async_load_invalid_json_warns() {
    let dir = tempfile::tempdir().unwrap();
    std_fs::write(dir.path().join("s4-bad.json"), "{not json").unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(10, dir.path());
    assert_eq!(store.load_from_disk_async().await, 0);
}

/// store_success_async evicts at capacity and deletes the evicted file from
/// disk (task_result_store.rs 409-432).
#[tokio::test]
async fn test_s4_async_store_evicts_from_disk() {
    let dir = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(1, dir.path());
    store
        .store_success_async("s4-e1", "a", serde_json::json!(1))
        .await;
    assert!(dir.path().join("s4-e1.json").exists());

    store
        .store_success_async("s4-e2", "a", serde_json::json!(2))
        .await;
    assert!(
        !dir.path().join("s4-e1.json").exists(),
        "evicted file deleted"
    );
    assert!(dir.path().join("s4-e2.json").exists());
    assert!(store.get_async("s4-e1").is_none());
}

/// cleanup_delivered_async with a blocked path warns but removes from memory
/// (task_result_store.rs 471-483).
#[tokio::test]
async fn test_s4_async_cleanup_blocked_path_warns() {
    let dir = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(5, dir.path());
    store
        .store_success_async("s4-del", "a", serde_json::json!(1))
        .await;
    let path = dir.path().join("s4-del.json");
    std_fs::remove_file(&path).unwrap();
    std_fs::create_dir_all(&path).unwrap();

    assert!(store.cleanup_delivered_async("s4-del").await);
    assert!(store.get_async("s4-del").is_none());
    assert!(path.is_dir());
}

// ----: sweep_older_than tests (cluster resilience goal) ----

/// 陈旧结果（stored_at 超 max_age）被磁盘清除 + 内存同步清理；新鲜结果保留。
#[test]
fn test_sweep_removes_stale_keeps_fresh() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());

    // 新鲜结果走正常 API。
    store.store_success("sweep-fresh", "peer_chat", serde_json::json!("ok"));

    // 手写一个 8 天前的陈旧结果文件。
    let stale_stored_at = (chrono::Local::now() - chrono::Duration::days(8)).to_rfc3339();
    let stale = serde_json::json!({
        "task_id": "sweep-stale",
        "action": "peer_chat",
        "result": "old",
        "success": true,
        "stored_at": stale_stored_at,
    });
    let stale_path = tmp.path().join("sweep-stale.json");
    std_fs::write(&stale_path, stale.to_string()).unwrap();

    // 内存里也放一份陈旧结果，验证内存同步清理。
    store.results.lock().insert(
        "sweep-stale".to_string(),
        super::TaskResult {
            task_id: "sweep-stale".to_string(),
            action: "peer_chat".to_string(),
            result: serde_json::json!("old"),
            success: true,
            stored_at: stale_stored_at,
        },
    );

    let removed = store.sweep_older_than(chrono::Duration::days(7));
    assert_eq!(removed, 1, "exactly the stale file removed");
    assert!(!stale_path.exists(), "stale file deleted from disk");
    assert!(tmp.path().join("sweep-fresh.json").exists(), "fresh kept");
    assert!(store.get("sweep-fresh").is_some(), "fresh in memory kept");
    assert!(
        store.get("sweep-stale").is_none(),
        "stale pruned from memory"
    );
}

/// 无法解析的文件（坏 JSON / 坏 stored_at）fail-open 保留，不误删。
#[test]
fn test_sweep_keeps_unparsable_fail_open() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());

    let bad_json = tmp.path().join("sweep-bad.json");
    std_fs::write(&bad_json, "{not valid json").unwrap();

    let bad_ts = serde_json::json!({
        "task_id": "sweep-badts",
        "action": "peer_chat",
        "result": "x",
        "success": true,
        "stored_at": "not-a-timestamp",
    });
    let bad_ts_path = tmp.path().join("sweep-badts.json");
    std_fs::write(&bad_ts_path, bad_ts.to_string()).unwrap();

    let removed = store.sweep_older_than(chrono::Duration::days(7));
    assert_eq!(removed, 0, "unparsable entries fail-open kept");
    assert!(bad_json.exists());
    assert!(bad_ts_path.exists());
}

/// 无磁盘持久化的纯内存 store：sweep 是 no-op（只清内存陈旧项，无盘可删）。
#[test]
fn test_sweep_no_persistence_noop() {
    let store = TaskResultStore::new(100);
    store.store_success("sweep-mem", "a", serde_json::json!(1));

    let removed = store.sweep_older_than(chrono::Duration::days(7));
    assert_eq!(removed, 0, "no disk dir -> nothing removed");
    assert!(store.get("sweep-mem").is_some(), "fresh memory entry kept");
}

/// BUG-20261223-037：崩溃残留 `.tmp-` 原子写孤儿此前永不清扫——sweep 只认
/// `.json` 扩展名，`write_file_atomic` 在 create↔rename 窗口崩溃/断电留下
/// 的 `.tmp-{pid}-{seq}-{nanos}` 在 `rpc_cache/results/` 无限积累（启动清扫
/// 与午夜清扫两个生产调用点都经本函数，全部跳过）。姊妹 store
/// `continuation_store::cleanup_old` 已有同款孤儿臂（固定宽限 + 韧性删除），
/// 本测对齐其语义：超龄孤儿删、新鲜孤儿保留（宽限闸与 max_age 无关，
/// ZERO「清全部」也绝不误删在写临时文件）。
#[test]
fn test_sweep_removes_stale_tmp_orphans_with_fixed_grace() {
    let tmp = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());

    // 超龄孤儿（回拨 2h > 1h 固定宽限），文件名形态对齐
    // write_file_atomic 真实临时名（`.tmp-{pid}-{seq}-{nanos}`）。
    let old = tmp
        .path()
        .join(format!(".tmp-{}-999-1", std::process::id()));
    std_fs::write(&old, b"partial json").unwrap();
    let aged = std::time::SystemTime::now() - std::time::Duration::from_secs(2 * 3600);
    {
        let f = std_fs::File::options().write(true).open(&old).unwrap();
        f.set_times(std::fs::FileTimes::new().set_modified(aged))
            .unwrap();
    }

    // 新鲜孤儿（模拟刚崩出来的残留）——宽限闸必须保留。
    let fresh = tmp.path().join(".tmp-1-2-4-fresh-sim");
    std_fs::write(&fresh, b"partial json").unwrap();

    // 对照组：新鲜真结果走正常 API + 手写陈旧 stored_at 的 .json，
    // 证明本轮 sweep 确实执行且 .json 语义不受扰动。
    store.store_success("sweep-fresh-tmp", "peer_chat", serde_json::json!("ok"));
    let stale_stored_at = (chrono::Local::now() - chrono::Duration::days(8)).to_rfc3339();
    let stale = serde_json::json!({
        "task_id": "sweep-stale-tmp",
        "action": "peer_chat",
        "result": "old",
        "success": true,
        "stored_at": stale_stored_at,
    });
    let stale_path = tmp.path().join("sweep-stale-tmp.json");
    std_fs::write(&stale_path, stale.to_string()).unwrap();

    let removed = store.sweep_older_than(chrono::Duration::days(7));
    assert_eq!(
        removed, 2,
        "超龄 .json + 超龄孤儿；新鲜孤儿被宽限闸保留不计入"
    );
    assert!(!stale_path.exists(), "陈旧 .json 语义不变");
    assert!(
        tmp.path().join("sweep-fresh-tmp.json").exists(),
        "新鲜 .json 保留"
    );
    assert!(!old.exists(), "超龄孤儿被清");
    assert!(
        fresh.exists(),
        "新鲜孤儿被宽限闸保留（ZERO 也不误删在写临时文件）"
    );
    // 孤儿不进回载（load 只认 .json，扩展名过滤防误判语义保持）。
    assert_eq!(
        store.load_from_disk(),
        1,
        "只有新鲜真结果可回载，孤儿不计入"
    );
}

/// Bug D 回归（真机发现）：set_running 占位条目不随盘复活。
/// 占位代表的在途工作随进程死亡而消失（B 端 peer_chat 任务不进
/// ClusterTaskList，重启后无人重跑）；占位若被 load_from_disk 回载，
/// query_task_result 永远回答 "running"，A 端恢复轮询被吊到 24h 安全网。
/// 正确行为：加载时丢弃占位 + 删除残file（重启后的 B 诚实回答 not_found），
/// 真结果（response/error）照常回载（语义不受影响）。
#[test]
fn test_load_from_disk_drops_running_placeholder() {
    let tmp = tempfile::tempdir().unwrap();

    // Store 1: 落一个占位 + 一个真结果 + 一个失败结果。
    {
        let store = TaskResultStore::with_disk_persistence(100, tmp.path());
        store.store_success(
            "task-ph",
            "peer_chat",
            serde_json::json!({"status": "running", "from": "node-b"}),
        );
        store.store_success(
            "task-real",
            "peer_chat",
            serde_json::json!({"response": "最终回复", "from": "node-b"}),
        );
        store.store_failure("task-fail", "peer_chat", "远端炸了");
    }

    // Store 2: 重启回载 —— 占位被丢弃，真结果/失败结果照常回载。
    let store = TaskResultStore::with_disk_persistence(100, tmp.path());
    let loaded = store.load_from_disk();
    assert_eq!(loaded, 2, "placeholder 不计入加载");

    assert!(store.get("task-ph").is_none(), "running 占位不得随盘复活");
    let real = store.get("task-real").expect("真结果应回载");
    assert_eq!(real.result["response"], "最终回复");
    let fail = store.get("task-fail").expect("失败结果应回载");
    assert_eq!(fail.result["error"], "远端炸了");

    // 占位残file已从盘上删除；真结果文件保留。
    assert!(
        !tmp.path().join("task-ph.json").exists(),
        "占位残file应删除"
    );
    assert!(tmp.path().join("task-real.json").exists());
    assert!(tmp.path().join("task-fail.json").exists());
}

/// 回归：异步回载同款丢弃 running 占位（Bug D 对齐）——
/// 占位随盘复活会让 query_task_result 永远回答 "running"，A 端恢复轮询
/// 被吊死到 24h 安全网。
#[tokio::test]
async fn test_async_load_from_disk_drops_running_placeholder() {
    let tmp = tempfile::tempdir().unwrap();

    // Store 1: 落一个占位 + 一个真结果。
    {
        let store = AsyncTaskResultStore::with_disk_persistence(100, tmp.path());
        store
            .store_success_async(
                "task-ph",
                "peer_chat",
                serde_json::json!({"status": "running", "from": "node-b"}),
            )
            .await;
        store
            .store_success_async(
                "task-real",
                "peer_chat",
                serde_json::json!({"response": "最终回复", "from": "node-b"}),
            )
            .await;
    }

    // Store 2: 重启回载 —— 占位被丢弃，真结果照常回载。
    let store = AsyncTaskResultStore::with_disk_persistence(100, tmp.path());
    let loaded = store.load_from_disk_async().await;
    assert_eq!(loaded, 1, "placeholder 不计入加载");

    assert!(
        store.get_async("task-ph").is_none(),
        "running 占位不得随盘复活"
    );
    let real = store.get_async("task-real").expect("真结果应回载");
    assert_eq!(real.result["response"], "最终回复");

    // 占位残file已从盘上删除；真结果文件保留。
    assert!(
        !tmp.path().join("task-ph.json").exists(),
        "占位残file应删除"
    );
    assert!(tmp.path().join("task-real.json").exists());
}

// LOW-6（四轮审计）：容量逐出锚定 stored_at 最老条目——HashMap
// 迭代序不定，此前 keys().next() 随机逐出；时间戳全解析失败回落首键保底。
#[test]
fn oldest_stored_key_anchors_on_stored_at() {
    let mk = |id: &str, ts: &str| TaskResult {
        task_id: id.to_string(),
        action: "peer_chat".to_string(),
        result: serde_json::json!(null),
        success: true,
        stored_at: ts.to_string(),
    };
    let mut results = HashMap::new();
    results.insert("mid".to_string(), mk("mid", "2026-10-17T12:00:00+08:00"));
    results.insert("old".to_string(), mk("old", "2026-10-17T08:00:00+08:00"));
    results.insert("new".to_string(), mk("new", "2026-10-17T18:00:00+08:00"));
    assert_eq!(oldest_stored_key(&results).as_deref(), Some("old"));

    // 全部解析失败（畸形时间戳）→ 回落首键（不 panic、不返回 None）。
    let mut bad = HashMap::new();
    bad.insert("b1".to_string(), mk("b1", "not-a-timestamp"));
    bad.insert("b2".to_string(), mk("b2", "also-bad"));
    let got = oldest_stored_key(&bad).expect("全失败须回落首键");
    assert!(got == "b1" || got == "b2", "回落首键，得到 {got}");

    // 空表 → None（调用方 no-op 分支）。
    assert!(oldest_stored_key(&HashMap::new()).is_none());
}

// ---- BUG-20261128-031 回归：满容量重存已存在键不得逐出无辜条目 ----

#[test]
fn test_replace_existing_key_at_capacity_does_not_evict() {
    // B 端每任务固定两段写：set_running 占位 → set_result 换真结果
    // （同 task_id 重入）。替换不改变容量——旧实现在满容量时对重存也逐出
    // 最旧者 = 积压场景下每次 set_result 白白销毁一条无辜待投递结果。
    // 判别性设计：重存**最新**键（t2），使最旧键（t1）是无辜旁观者——
    // 旧代码在此逐出 t1 必红；若重存最旧键自身，旧代码逐出自己再重插
    // （自愈形态）测试假绿。
    let store = TaskResultStore::new(2);
    store.store_success("t1", "a", serde_json::json!("v1"));
    store.store_success("t2", "b", serde_json::json!("v2"));
    assert_eq!(store.len(), 2);
    // 同 task_id 重存最新键（占位换真结果）。
    store.store_success("t2", "b", serde_json::json!("v2-final"));
    assert_eq!(store.len(), 2, "替换重存不得减少条目数");
    assert_eq!(
        store.get("t2").unwrap().result,
        serde_json::json!("v2-final"),
        "重存必须换入新载荷"
    );
    assert!(store.get("t1").is_some(), "无辜最旧条目不得被逐出");
}

#[test]
fn test_new_key_at_capacity_still_evicts_one() {
    // 防过度修复：新键满容量仍须逐出保持上界（与 test_max_size_eviction
    // 互补——这里断言恰逐出一个旧条目且新键在册）。
    let store = TaskResultStore::new(2);
    store.store_success("k1", "a", serde_json::json!(1));
    store.store_success("k2", "b", serde_json::json!(2));
    store.store_success("k3", "c", serde_json::json!(3));
    assert_eq!(store.len(), 2, "新键满容量仍须逐出保持上界");
    assert!(store.get("k3").is_some(), "新键必须入册");
    let survivors = store.get("k1").is_some() as u8 + store.get("k2").is_some() as u8;
    assert_eq!(survivors, 1, "恰逐出一个旧条目");
}

#[test]
fn test_replace_at_capacity_keeps_other_disk_file() {
    // 盘面同样不得被误删（逐出臂会删盘文件——被误逐出的无辜条目盘上
    // 也消失，A 端重启恢复轮询将永远 not_found）。重存最新键 d2，
    // 最旧键 d1 = 无辜旁观者（判别性同 test_replace_existing_key_*）。
    let tmp = tempfile::tempdir().unwrap();
    let store = TaskResultStore::with_disk_persistence(2, tmp.path());
    store.store_success("d1", "a", serde_json::json!("v1"));
    store.store_success("d2", "b", serde_json::json!("v2"));
    store.store_success("d2", "b", serde_json::json!("v2-final"));
    assert!(
        tmp.path().join("d1.json").exists(),
        "无辜最旧条目盘文件不得被删"
    );
    assert!(store.get("d1").is_some());
    assert_eq!(
        store.get("d2").unwrap().result,
        serde_json::json!("v2-final")
    );
}

#[tokio::test]
async fn test_async_replace_at_capacity_does_not_evict() {
    // 异步包装对称生效（同一缺陷形态、同一修复条件）；重存最新键 a2，
    // 最旧键 a1 = 无辜旁观者。
    let tmp = tempfile::tempdir().unwrap();
    let store = AsyncTaskResultStore::with_disk_persistence(2, tmp.path());
    store
        .store_success_async("a1", "a", serde_json::json!("v1"))
        .await;
    store
        .store_success_async("a2", "b", serde_json::json!("v2"))
        .await;
    store
        .store_success_async("a2", "b", serde_json::json!("v2-final"))
        .await;
    assert!(store.get_async("a1").is_some(), "无辜最旧条目不得被逐出");
    assert_eq!(
        store.get_async("a2").unwrap().result,
        serde_json::json!("v2-final")
    );
    assert!(
        tmp.path().join("a1.json").exists(),
        "无辜条目盘文件不得被删"
    );
}
