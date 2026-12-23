use super::*;

#[test]
fn episode_new_has_valid_id() {
    let ep = Episode::new(
        "sess-1".to_string(),
        "user".to_string(),
        "hello".to_string(),
    );
    assert_eq!(ep.id.len(), 36);
    assert_eq!(ep.session_key, "sess-1");
    assert_eq!(ep.role, "user");
    assert_eq!(ep.content, "hello");
    assert!(ep.metadata.is_empty());
    assert!(ep.tags.is_empty());
}

#[tokio::test]
async fn file_store_append_and_read() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    let ep1 = Episode::new("s1".into(), "user".into(), "hi there".into());
    let ep2 = Episode::new("s1".into(), "assistant".into(), "hello!".into());

    store.append(ep1.clone()).await.unwrap();
    store.append(ep2.clone()).await.unwrap();

    let episodes = store.get_session("s1").await.unwrap();
    assert_eq!(episodes.len(), 2);
    assert_eq!(episodes[0].content, "hi there");
    assert_eq!(episodes[1].content, "hello!");
}

#[tokio::test]
async fn file_store_list_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    store
        .append(Episode::new("alpha".into(), "user".into(), "a".into()))
        .await
        .unwrap();
    store
        .append(Episode::new("beta".into(), "user".into(), "b".into()))
        .await
        .unwrap();

    let sessions = store.list_sessions().await.unwrap();
    assert_eq!(sessions.len(), 2);
    // Sorted alphabetically.
    assert_eq!(sessions[0], "alpha");
    assert_eq!(sessions[1], "beta");
}

#[tokio::test]
async fn file_store_delete_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    store
        .append(Episode::new("doom".into(), "user".into(), "bye".into()))
        .await
        .unwrap();

    let count = store.delete_session("doom").await.unwrap();
    assert_eq!(count, 1);

    let episodes = store.get_session("doom").await.unwrap();
    assert!(episodes.is_empty());

    // Deleting non-existent session returns 0.
    let count2 = store.delete_session("doom").await.unwrap();
    assert_eq!(count2, 0);
}

// ============================================================
// Additional tests for missing coverage
// ============================================================

#[tokio::test]
async fn episode_serialization_roundtrip() {
    let ep = Episode::new("sess-1".into(), "user".into(), "hello world".into());
    let json = serde_json::to_string(&ep).unwrap();
    let deserialized: Episode = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.id, ep.id);
    assert_eq!(deserialized.session_key, "sess-1");
    assert_eq!(deserialized.role, "user");
    assert_eq!(deserialized.content, "hello world");
}

#[tokio::test]
async fn file_store_get_recent() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    for i in 0..10 {
        store
            .append(Episode::new(
                "sess-recent".into(),
                "user".into(),
                format!("message {}", i),
            ))
            .await
            .unwrap();
    }

    let recent = store.get_recent("sess-recent", 3).await.unwrap();
    assert_eq!(recent.len(), 3);
    // Should be the last 3 messages
    assert!(recent[0].content.contains("message 7"));
    assert!(recent[1].content.contains("message 8"));
    assert!(recent[2].content.contains("message 9"));
}

#[tokio::test]
async fn file_store_get_recent_zero_defaults_to_ten() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    for i in 0..15 {
        store
            .append(Episode::new(
                "sess-zerolim".into(),
                "user".into(),
                format!("m{}", i),
            ))
            .await
            .unwrap();
    }

    let recent = store.get_recent("sess-zerolim", 0).await.unwrap();
    assert_eq!(recent.len(), 10); // defaults to 10
}

#[tokio::test]
async fn file_store_get_recent_more_than_total() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    store
        .append(Episode::new(
            "sess-small".into(),
            "user".into(),
            "only one".into(),
        ))
        .await
        .unwrap();

    let recent = store.get_recent("sess-small", 10).await.unwrap();
    assert_eq!(recent.len(), 1);
}

#[tokio::test]
async fn file_store_search_by_content() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    store
        .append(Episode::new(
            "s1".into(),
            "user".into(),
            "The Eiffel Tower is in Paris".into(),
        ))
        .await
        .unwrap();
    store
        .append(Episode::new(
            "s2".into(),
            "user".into(),
            "The Colosseum is in Rome".into(),
        ))
        .await
        .unwrap();
    store
        .append(Episode::new(
            "s3".into(),
            "user".into(),
            "Big Ben is in London".into(),
        ))
        .await
        .unwrap();

    let results = store.search("Eiffel", 10).await.unwrap();
    assert_eq!(results.len(), 1);
    assert!(results[0].content.contains("Eiffel"));
}

#[tokio::test]
async fn file_store_search_case_insensitive() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    store
        .append(Episode::new(
            "s1".into(),
            "user".into(),
            "RUST programming".into(),
        ))
        .await
        .unwrap();

    let results = store.search("rust", 10).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn file_store_search_limit() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    for i in 0..10 {
        store
            .append(Episode::new(
                format!("s{}", i),
                "user".into(),
                "common keyword here".into(),
            ))
            .await
            .unwrap();
    }

    let results = store.search("keyword", 3).await.unwrap();
    assert!(results.len() <= 3);
}

#[tokio::test]
async fn file_store_search_by_tags() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    let mut ep = Episode::new("s1".into(), "user".into(), "some content".into());
    ep.tags.push("important-tag".into());
    store.append(ep).await.unwrap();

    let results = store.search("important-tag", 10).await.unwrap();
    assert_eq!(results.len(), 1);
}

#[tokio::test]
async fn file_store_session_count() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    store
        .append(Episode::new("a".into(), "user".into(), "a".into()))
        .await
        .unwrap();
    store
        .append(Episode::new("b".into(), "user".into(), "b".into()))
        .await
        .unwrap();
    store
        .append(Episode::new("c".into(), "user".into(), "c".into()))
        .await
        .unwrap();

    let count = store.session_count().await.unwrap();
    assert_eq!(count, 3);
}

#[tokio::test]
async fn file_store_episode_count() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    for i in 0..5 {
        store
            .append(Episode::new(
                "s1".into(),
                "user".into(),
                format!("msg {}", i),
            ))
            .await
            .unwrap();
    }
    store
        .append(Episode::new("s2".into(), "user".into(), "other".into()))
        .await
        .unwrap();

    let count = store.episode_count().await.unwrap();
    assert_eq!(count, 6);
}

#[tokio::test]
async fn file_store_cleanup_old_episodes() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    // Old episode
    let mut old = Episode::new("s-old".into(), "user".into(), "old content".into());
    old.timestamp = chrono::Local::now() - chrono::Duration::days(10);
    store.append(old).await.unwrap();

    // Recent episode
    store
        .append(Episode::new(
            "s-recent".into(),
            "user".into(),
            "recent content".into(),
        ))
        .await
        .unwrap();

    let removed = store.cleanup(5).await.unwrap();
    assert_eq!(removed, 1);

    let sessions = store.list_sessions().await.unwrap();
    assert_eq!(sessions.len(), 1);
    assert!(sessions.contains(&"s-recent".to_string()));
}

#[tokio::test]
async fn file_store_cleanup_nothing_old() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    store
        .append(Episode::new("s1".into(), "user".into(), "fresh".into()))
        .await
        .unwrap();

    let removed = store.cleanup(365).await.unwrap();
    assert_eq!(removed, 0);
}

#[tokio::test]
async fn file_store_get_session_nonexistent() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    let episodes = store.get_session("nonexistent").await.unwrap();
    assert!(episodes.is_empty());
}

#[tokio::test]
async fn file_store_list_sessions_empty() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    let sessions = store.list_sessions().await.unwrap();
    assert!(sessions.is_empty());
}

#[tokio::test]
async fn file_store_session_file_sanitization() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    // Session key with special characters
    store
        .append(Episode::new(
            "sess/with:chars*?".into(),
            "user".into(),
            "sanitized".into(),
        ))
        .await
        .unwrap();

    let sessions = store.list_sessions().await.unwrap();
    assert_eq!(sessions.len(), 1);
    // The file should exist with sanitized name
    assert!(!sessions[0].contains('/'));
}

#[tokio::test]
async fn file_store_episodes_ordered_by_timestamp() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    store
        .append(Episode::new("s1".into(), "user".into(), "first".into()))
        .await
        .unwrap();
    store
        .append(Episode::new(
            "s1".into(),
            "assistant".into(),
            "second".into(),
        ))
        .await
        .unwrap();
    store
        .append(Episode::new("s1".into(), "user".into(), "third".into()))
        .await
        .unwrap();

    let episodes = store.get_session("s1").await.unwrap();
    assert_eq!(episodes.len(), 3);
    assert_eq!(episodes[0].content, "first");
    assert_eq!(episodes[1].content, "second");
    assert_eq!(episodes[2].content, "third");
}

#[tokio::test]
async fn file_store_multiple_roles() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    store
        .append(Episode::new(
            "s1".into(),
            "system".into(),
            "system prompt".into(),
        ))
        .await
        .unwrap();
    store
        .append(Episode::new(
            "s1".into(),
            "user".into(),
            "user query".into(),
        ))
        .await
        .unwrap();
    store
        .append(Episode::new(
            "s1".into(),
            "assistant".into(),
            "response".into(),
        ))
        .await
        .unwrap();

    let episodes = store.get_session("s1").await.unwrap();
    assert_eq!(episodes[0].role, "system");
    assert_eq!(episodes[1].role, "user");
    assert_eq!(episodes[2].role, "assistant");
}

#[tokio::test]
async fn file_store_episode_with_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    let mut ep = Episode::new("s1".into(), "user".into(), "with meta".into());
    ep.metadata.insert("source".into(), "api".into());
    ep.metadata.insert("version".into(), "1.0".into());
    store.append(ep).await.unwrap();

    let episodes = store.get_session("s1").await.unwrap();
    assert_eq!(episodes[0].metadata.get("source").unwrap(), "api");
}

// ---- coverage: filesystem error branches ----

#[tokio::test]
async fn append_create_dir_fails_when_data_dir_is_file() {
    // data_dir exists as a FILE → create_dir_all errors.
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("blocker");
    std::fs::write(&file_path, "x").unwrap();

    let store = FileEpisodicStore::new(&file_path);
    let ep = Episode::new("s".to_string(), "user".to_string(), "hi".to_string());
    let err = store.append(ep).await.unwrap_err();
    assert!(err.contains("Failed to create episodic dir"), "got: {err}");
}

#[tokio::test]
async fn append_open_fails_when_session_file_is_directory() {
    // {data_dir}/{session}.jsonl pre-created as a DIRECTORY → append-open fails.
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("s.jsonl")).unwrap();

    let store = FileEpisodicStore::new(dir.path());
    let ep = Episode::new("s".to_string(), "user".to_string(), "hi".to_string());
    let err = store.append(ep).await.unwrap_err();
    assert!(err.contains("Failed to open episode file"), "got: {err}");
}

#[tokio::test]
async fn get_session_read_fails_when_session_file_is_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("s.jsonl")).unwrap();

    let store = FileEpisodicStore::new(dir.path());
    let err = store.get_session("s").await.unwrap_err();
    assert!(err.contains("Failed to read session file"), "got: {err}");
}

#[tokio::test]
async fn delete_session_read_fails_when_session_file_is_directory() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("s.jsonl")).unwrap();

    let store = FileEpisodicStore::new(dir.path());
    let err = store.delete_session("s").await.unwrap_err();
    assert!(err.contains("Failed to read session file"), "got: {err}");
}

// delete_session remove-failure arm (episodic.rs:185) is structural on this
// toolchain: std/tokio fs::remove_file on Windows now clears the read-only
// attribute before deleting, and std exposes no share_mode handle API to hold
// a blocking open handle — the failure is not injectable in-process.

#[tokio::test]
async fn delete_by_id_rewrite_fails_on_readonly_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    let mut ep1 = Episode::new("rw".to_string(), "user".to_string(), "one".to_string());
    ep1.timestamp = chrono::Local::now() - chrono::Duration::days(10);
    let ep2 = Episode::new("rw".to_string(), "user".to_string(), "two".to_string());
    store.append(ep1.clone()).await.unwrap();
    store.append(ep2).await.unwrap();

    let path = dir.path().join("rw.jsonl");
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms).unwrap();

    // 环境探针（trivial probe）：root 语境（CAP_DAC_OVERRIDE）可写只读文件，
    // 失败注入无法生效——诚实跳过而非假红；权限就地恢复。
    if std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, b""))
        .is_ok()
    {
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(false);
        std::fs::set_permissions(&path, perms).unwrap();
        return;
    }

    // Unix 注入点升级（原子重写的连带）：rewrite 经
    // write_file_atomic（同目录 temp + rename），POSIX rename 替换只读目标
    // 只看目录写权限不看文件位——Linux runner 非 root 实证文件位注入失效
    // （delete Ok 假红）。目录摘写位让 create temp 步 EACCES。Windows
    // rename（REPLACE_EXISTING）覆盖只读目标被拒，文件位注入继续有效。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut dperms = std::fs::metadata(dir.path()).unwrap().permissions();
        dperms.set_mode(dperms.mode() & !0o222);
        std::fs::set_permissions(dir.path(), dperms).unwrap();
    }

    // Deleting ep1 leaves ep2 → rewrite path → write fails on readonly file.
    let err = store.delete_by_id(&ep1.id).await.unwrap_err();
    assert!(err.contains("Failed to rewrite session file"), "got: {err}");

    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(false);
    std::fs::set_permissions(&path, perms).unwrap();

    // 目录写位就地恢复，TempDir Drop 才能正常清场。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut dperms = std::fs::metadata(dir.path()).unwrap().permissions();
        dperms.set_mode(dperms.mode() | 0o200);
        std::fs::set_permissions(dir.path(), dperms).unwrap();
    }
}

#[tokio::test]
async fn cleanup_rewrite_fails_on_readonly_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    let mut old = Episode::new("cw".to_string(), "user".to_string(), "old".to_string());
    old.timestamp = chrono::Local::now() - chrono::Duration::days(10);
    let keep = Episode::new("cw".to_string(), "user".to_string(), "new".to_string());
    store.append(old).await.unwrap();
    store.append(keep).await.unwrap();

    let path = dir.path().join("cw.jsonl");
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms).unwrap();

    // 环境探针（trivial probe）：root 语境（CAP_DAC_OVERRIDE）可写只读文件，
    // 失败注入无法生效——诚实跳过而非假红；权限就地恢复。
    if std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .and_then(|mut f| std::io::Write::write_all(&mut f, b""))
        .is_ok()
    {
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_readonly(false);
        std::fs::set_permissions(&path, perms).unwrap();
        return;
    }

    // Unix 注入点升级（原子重写的连带）：rewrite 经
    // write_file_atomic（同目录 temp + rename），POSIX rename 替换只读目标
    // 只看目录写权限不看文件位——Linux runner 非 root 实证文件位注入失效
    // （cleanup Ok 假红）。目录摘写位让 create temp 步 EACCES。Windows
    // rename（REPLACE_EXISTING）覆盖只读目标被拒，文件位注入继续有效。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut dperms = std::fs::metadata(dir.path()).unwrap().permissions();
        dperms.set_mode(dperms.mode() & !0o222);
        std::fs::set_permissions(dir.path(), dperms).unwrap();
    }

    // cleanup(1) → old removed, keep remains → rewrite path → write fails.
    let err = store.cleanup(1).await.unwrap_err();
    assert!(err.contains("Failed to rewrite session file"), "got: {err}");

    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_readonly(false);
    std::fs::set_permissions(&path, perms).unwrap();

    // 目录写位就地恢复，TempDir Drop 才能正常清场。
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut dperms = std::fs::metadata(dir.path()).unwrap().permissions();
        dperms.set_mode(dperms.mode() | 0o200);
        std::fs::set_permissions(dir.path(), dperms).unwrap();
    }
}

#[tokio::test]
async fn list_sessions_fails_when_data_dir_is_file() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("blocker");
    std::fs::write(&file_path, "x").unwrap();

    let store = FileEpisodicStore::new(&file_path);
    let err = store.list_sessions().await.unwrap_err();
    assert!(err.contains("Failed to read episodic dir"), "got: {err}");
}

// ---------------------------------------------------------------------------
// AGT 覆盖率批次：cleanup 的部分清除重写分支（会话内新旧混合
// ——旧 episode 删除、新 episode 重写回文件）；对照全旧 → 整文件删除已有用例。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn agt_cleanup_rewrites_session_with_partial_removal() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    let mut old1 = Episode::new("mix".into(), "user".into(), "old one".into());
    old1.timestamp = chrono::Local::now() - chrono::Duration::days(30);
    let mut old2 = Episode::new("mix".into(), "user".into(), "old two".into());
    old2.timestamp = chrono::Local::now() - chrono::Duration::days(30);
    let fresh = Episode::new("mix".into(), "user".into(), "fresh".into());

    store.append(old1).await.unwrap();
    store.append(old2).await.unwrap();
    store.append(fresh).await.unwrap();

    // 7 天线：2 条 30 天前的被清，新的保留 → 走「重写会话文件」分支
    let removed = store.cleanup(7).await.unwrap();
    assert_eq!(removed, 2);

    let remaining = store.get_session("mix").await.unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].content, "fresh");
}

// BUG-20261112-087 回归锁（M4）：保留设备名会话键前缀化——`CON.jsonl`
// 在 Win32 路径语义里解析成设备，append 恒失败（旧形态该会话在 Windows
// 上从未落盘成功）。命中真相源名单（22 个保留名）即前缀 `_` 合法化；
// 既有 9 字符黑名单与普通键行为不变（D-1 不迁白名单的决策不动）。
#[test]
fn bug87_reserved_device_session_keys_are_prefixed() {
    let store = FileEpisodicStore::new(std::env::temp_dir().join("bug87-episodic"));

    // 保留名（大小写不敏感）：CON / nul / Com1 / lpt9 → 前缀化。
    assert_eq!(
        store.session_file("CON"),
        store.data_dir.join("_CON.jsonl"),
        "reserved device base must be prefixed"
    );
    assert_eq!(store.session_file("nul"), store.data_dir.join("_nul.jsonl"));
    assert_eq!(
        store.session_file("Com1"),
        store.data_dir.join("_Com1.jsonl")
    );
    assert_eq!(
        store.session_file("lpt9"),
        store.data_dir.join("_lpt9.jsonl")
    );
    // 带扩展形态：base 段比对（first-dot 前）。
    assert_eq!(
        store.session_file("CON.archive"),
        store.data_dir.join("_CON.archive.jsonl")
    );

    // 普通键与 9 字符黑名单行为不变。
    assert_eq!(
        store.session_file("normal-key"),
        store.data_dir.join("normal-key.jsonl")
    );
    assert_eq!(
        store.session_file("a/b:c"),
        store.data_dir.join("a_b_c.jsonl")
    );
    // 非保留名含保留子串不误伤。
    assert_eq!(
        store.session_file("console"),
        store.data_dir.join("console.jsonl")
    );
}

// ============================================================
// BUG-20261130-070 F2：io_lock 写互斥（删除复活 / 追加丢失）
// ============================================================

#[tokio::test]
async fn concurrent_append_and_delete_both_effects_survive() {
    // 回归锁：append 与 delete_by_id 并发交错时，delete 的旧快照重写会
    // 把刚落盘的新 episode 抹掉（追加丢失，且 append 无重试）。io_lock
    // 串行化后两种交错顺序收敛到同一终态：X 在、Y 不在。
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(FileEpisodicStore::new(dir.path()));
    let y = Episode::new("s".to_string(), "user".to_string(), "victim".to_string());
    store.append(y.clone()).await.unwrap();

    let (s1, s2) = (store.clone(), store.clone());
    let (append_res, del_res) = tokio::join!(
        s1.append(Episode::new(
            "s".to_string(),
            "user".to_string(),
            "survivor".to_string()
        )),
        s2.delete_by_id(y.id.as_str())
    );
    append_res.unwrap();
    assert!(del_res.unwrap(), "既有条目必须被删除");

    let eps = store.get_session("s").await.unwrap();
    assert_eq!(eps.len(), 1, "并发 append 不得被旧快照重写抹掉");
    assert_eq!(eps[0].content, "survivor");
}

#[tokio::test]
async fn concurrent_delete_two_ids_no_resurrection() {
    // 回归锁：两个并发 delete_by_id 各自持旧快照重写会互相复活对方刚删
    // 的条目——旧实现下两个调用都返回 Ok(true)（用户被告知已删除）而
    // 数据复活。io_lock 下终态确定：两条全消失。
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(FileEpisodicStore::new(dir.path()));
    let a = Episode::new("s".to_string(), "user".to_string(), "a".to_string());
    let b = Episode::new("s".to_string(), "user".to_string(), "b".to_string());
    store.append(a.clone()).await.unwrap();
    store.append(b.clone()).await.unwrap();

    let (s1, s2) = (store.clone(), store.clone());
    let (ra, rb) = tokio::join!(
        s1.delete_by_id(a.id.as_str()),
        s2.delete_by_id(b.id.as_str())
    );
    assert!(ra.unwrap());
    assert!(rb.unwrap());

    let eps = store.get_session("s").await.unwrap();
    assert!(eps.is_empty(), "并发删除后不得有复活条目");
}

// ============================================================
// BUG-20261222-005：解析失败行在同会话改写时被静默丢弃
// ============================================================

// 读路径 skip 掉的解析失败行，被同会话的按 id 删除 / 过期清理按「解析子集」
// 重写时从磁盘抹掉。vector/graph 同位置已是「留档写回」，episodic 是漏点
// （当时的判词「重启重读」不成立：重写先于下次重启发生时坏行永久消失）。
#[tokio::test]
async fn unparsable_line_survives_delete_by_id_and_cleanup_rewrite() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    let victim = Episode::new(
        "s1".to_string(),
        "user".to_string(),
        "delete me".to_string(),
    );
    let keep = Episode::new(
        "s1".to_string(),
        "assistant".to_string(),
        "keep me".to_string(),
    );
    let mut old = Episode::new("s2".to_string(), "user".to_string(), "old".to_string());
    old.timestamp = chrono::Local::now() - chrono::Duration::days(30);
    let fresh = Episode::new(
        "s2".to_string(),
        "assistant".to_string(),
        "fresh".to_string(),
    );
    for (file, first, second) in [("s1.jsonl", &victim, &keep), ("s2.jsonl", &old, &fresh)] {
        std::fs::write(
            dir.path().join(file),
            format!(
                "{}\nnot-json-episode\n{}\n",
                serde_json::to_string(first).unwrap(),
                serde_json::to_string(second).unwrap()
            ),
        )
        .unwrap();
    }

    assert!(store.delete_by_id(&victim.id).await.unwrap());
    let raw = std::fs::read_to_string(dir.path().join("s1.jsonl")).unwrap();
    assert!(
        raw.contains("not-json-episode"),
        "delete_by_id rewrite dropped the unparsable line: {raw:?}"
    );
    assert!(
        raw.contains("keep me") && !raw.contains("delete me"),
        "delete must still apply: {raw:?}"
    );

    assert_eq!(store.cleanup(7).await.unwrap(), 1);
    let raw = std::fs::read_to_string(dir.path().join("s2.jsonl")).unwrap();
    assert!(
        raw.contains("not-json-episode"),
        "cleanup rewrite dropped the unparsable line: {raw:?}"
    );
    assert!(
        raw.contains("fresh") && !raw.contains("\"old\""),
        "cleanup must still apply: {raw:?}"
    );
}

// 同缺陷的另一分支：末条 episode 被移除时走整文件删除 → 留档行陪葬。遗忘
// 一条记忆 / 清理一批过期记录不是「删除会话」的显式意图；显式
// delete_session 维持整文件删除语义不变。
#[tokio::test]
async fn removing_last_episode_keeps_unparsable_line_unless_session_deleted() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    let only = Episode::new("s1".to_string(), "user".to_string(), "only one".to_string());
    std::fs::write(
        dir.path().join("s1.jsonl"),
        format!(
            "{}\nnot-json-episode\n",
            serde_json::to_string(&only).unwrap()
        ),
    )
    .unwrap();
    assert!(store.delete_by_id(&only.id).await.unwrap());
    let raw = std::fs::read_to_string(dir.path().join("s1.jsonl")).unwrap();
    assert_eq!(
        raw, "not-json-episode\n",
        "forgetting the last episode must keep the unparsable line: {raw:?}"
    );
    assert!(store.get_session("s1").await.unwrap().is_empty());

    let mut old = Episode::new("s2".to_string(), "user".to_string(), "old".to_string());
    old.timestamp = chrono::Local::now() - chrono::Duration::days(30);
    std::fs::write(
        dir.path().join("s2.jsonl"),
        format!(
            "{}\nnot-json-episode\n",
            serde_json::to_string(&old).unwrap()
        ),
    )
    .unwrap();
    assert_eq!(store.cleanup(7).await.unwrap(), 1);
    let raw = std::fs::read_to_string(dir.path().join("s2.jsonl")).unwrap();
    assert_eq!(
        raw, "not-json-episode\n",
        "expiring the last episode must keep the unparsable line: {raw:?}"
    );

    // 显式删除会话：整文件删除语义不变（返回值 = 原非空行数口径）。
    assert_eq!(store.delete_session("s1").await.unwrap(), 1);
    assert!(!dir.path().join("s1.jsonl").exists());
}

// ============================================================
// BUG-20261222-006：追加式记忆存储撕裂尾读写双侧防线缺位（episodic 侧）
// ============================================================

// 写侧：末行是无换行的半行（上一次写中途失败/崩溃残迹）时追加，旧实现
// 直接拼接其后成同一行 → 两条记录逐行解析全丢（append 却返回 Ok）。
#[tokio::test]
async fn append_after_torn_tail_keeps_new_episode_parseable() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());
    let torn = Episode::new(
        "s1".to_string(),
        "user".to_string(),
        "torn tail".to_string(),
    );
    let mut half = serde_json::to_string(&torn).unwrap();
    half.truncate(half.len() - 9);
    std::fs::write(dir.path().join("s1.jsonl"), &half).unwrap();

    let added = Episode::new(
        "s1".to_string(),
        "assistant".to_string(),
        "after torn".to_string(),
    );
    assert_eq!(store.append(added.clone()).await.unwrap(), added.id);

    let eps = store.get_session("s1").await.unwrap();
    assert!(
        eps.iter().any(|e| e.id == added.id),
        "episode appended after a torn tail must stay parseable: {eps:?}"
    );
}

// 读侧：尾行劈中多字节 UTF-8 字符（中文内容常态）→ 旧实现 read_to_string
// 整文件 Err——该会话读空，且 search / cleanup / delete_by_id 逐会话 `?`
// 上抛 = 一个坏文件毒化全部跨会话操作。
#[tokio::test]
async fn torn_multibyte_tail_is_isolated_not_whole_session_poisoned() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());

    let good1 = Episode::new(
        "s1".to_string(),
        "user".to_string(),
        "healthy one".to_string(),
    );
    let good2 = Episode::new(
        "s1".to_string(),
        "assistant".to_string(),
        "healthy two".to_string(),
    );
    let torn = serde_json::to_string(&Episode::new(
        "s1".to_string(),
        "user".to_string(),
        "撕裂 你好".to_string(),
    ))
    .unwrap();
    let cut = torn.find("好").unwrap() + 1; // 劈在「好」的 3 字节中间
    let mut bytes = format!(
        "{}\n{}\n",
        serde_json::to_string(&good1).unwrap(),
        serde_json::to_string(&good2).unwrap()
    )
    .into_bytes();
    bytes.extend_from_slice(&torn.as_bytes()[..cut]);
    std::fs::write(dir.path().join("s1.jsonl"), &bytes).unwrap();
    let other = Episode::new(
        "s2".to_string(),
        "user".to_string(),
        "other session".to_string(),
    );
    std::fs::write(
        dir.path().join("s2.jsonl"),
        format!("{}\n", serde_json::to_string(&other).unwrap()),
    )
    .unwrap();

    let eps = store.get_session("s1").await.unwrap();
    assert_eq!(
        eps.len(),
        2,
        "healthy episodes before the torn tail must load: {eps:?}"
    );

    // 跨会话操作不被一个撕裂文件毒化。
    let found = store.search("other session", 10).await.unwrap();
    assert_eq!(found.len(), 1);
    store.cleanup(7).await.unwrap();
    assert_eq!(store.episode_count().await.unwrap(), 3);

    // 同会话改写：坏尾区行留档写回，其余改写照常生效。
    assert!(store.delete_by_id(&good1.id).await.unwrap());
    let raw = std::fs::read_to_string(dir.path().join("s1.jsonl")).unwrap();
    assert!(
        raw.contains("healthy two") && !raw.contains("healthy one"),
        "delete must still apply: {raw:?}"
    );
    assert!(
        raw.contains("撕裂"),
        "torn tail line must be kept through the rewrite: {raw:?}"
    );
}

// 读侧极端形态：整个会话文件只有一条撕裂行（首次落盘即断头）——零可加载
// 条目。Err 与「空会话」在这里意义完全不同：Err 让全部 search / cleanup /
// forget 永久不可用（该会话没有后续追加就永远不自愈）。episodic 的重写只
// 作用于「从同一文件解析出的条目」，无空索引覆写面 → 坏行与解析失败行同
// 等对待（留档、无操作时盘上字节不动）。
#[tokio::test]
async fn session_with_only_a_torn_line_reads_empty_without_poisoning_others() {
    let dir = tempfile::tempdir().unwrap();
    let store = FileEpisodicStore::new(dir.path());
    let torn = serde_json::to_string(&Episode::new(
        "s-torn".to_string(),
        "user".to_string(),
        "撕裂 你好".to_string(),
    ))
    .unwrap();
    let cut = torn.find("好").unwrap() + 1; // 劈在「好」的 3 字节中间
    std::fs::write(dir.path().join("s-torn.jsonl"), &torn.as_bytes()[..cut]).unwrap();
    let other = Episode::new(
        "s2".to_string(),
        "user".to_string(),
        "other session".to_string(),
    );
    std::fs::write(
        dir.path().join("s2.jsonl"),
        format!("{}\n", serde_json::to_string(&other).unwrap()),
    )
    .unwrap();
    let before = std::fs::read(dir.path().join("s-torn.jsonl")).unwrap();

    assert!(
        store.get_session("s-torn").await.unwrap().is_empty(),
        "a session holding only a torn line reads as empty, not as an error"
    );
    assert_eq!(store.search("other session", 10).await.unwrap().len(), 1);
    store.cleanup(7).await.unwrap();
    assert_eq!(store.episode_count().await.unwrap(), 1);
    assert!(!store.delete_by_id("no-such-id").await.unwrap());
    assert_eq!(
        std::fs::read(dir.path().join("s-torn.jsonl")).unwrap(),
        before,
        "no-op operations must leave the torn file byte-identical"
    );
}
