use super::*;

async fn snapshot_modify(store: &CheckpointStore, rel: &str, body: &str) {
    tokio::fs::write(store.root.join(rel), body).await.unwrap();
    let change = FileChange {
        path: rel.to_string(),
        kind: FileChangeKind::Modify,
    };
    store.snapshot(&change).await;
}

#[tokio::test]
async fn restore_reverts_modified_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let store = CheckpointStore::new(None, root.clone());

    store.begin(0, "edit the file");
    snapshot_modify(&store, "a.txt", "original").await;
    // Simulate the tool modifying it.
    tokio::fs::write(root.join("a.txt"), "CHANGED")
        .await
        .unwrap();

    let report = store.restore_code(0).await;
    let written = report.written;
    let deleted = report.deleted;
    assert_eq!(written, vec!["a.txt".to_string()]);
    assert!(deleted.is_empty());
    let restored = tokio::fs::read_to_string(root.join("a.txt")).await.unwrap();
    assert_eq!(restored, "original");
}

#[tokio::test]
async fn restore_deletes_created_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let store = CheckpointStore::new(None, root.clone());

    store.begin(0, "create the file");
    // Create kind → snapshot records None (file did not exist).
    let change = FileChange {
        path: "new.txt".to_string(),
        kind: FileChangeKind::Create,
    };
    store.snapshot(&change).await;
    // Simulate the tool creating it.
    tokio::fs::write(root.join("new.txt"), "fresh")
        .await
        .unwrap();
    assert!(root.join("new.txt").exists());

    let report = store.restore_code(0).await;
    let _ = report.written;
    let deleted = report.deleted;
    assert_eq!(deleted, vec!["new.txt".to_string()]);
    assert!(!root.join("new.txt").exists());
}

#[tokio::test]
async fn per_turn_dedup_keeps_turn_start_content() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let store = CheckpointStore::new(None, root.clone());

    store.begin(0, "two edits same file");
    snapshot_modify(&store, "f.txt", "v1").await;
    // Second touch same turn — should NOT overwrite the v1 snapshot.
    let change2 = FileChange {
        path: "f.txt".to_string(),
        kind: FileChangeKind::Modify,
    };
    store.snapshot(&change2).await;
    tokio::fs::write(root.join("f.txt"), "v2-changed")
        .await
        .unwrap();

    store.restore_code(0).await;
    let restored = tokio::fs::read_to_string(root.join("f.txt")).await.unwrap();
    assert_eq!(restored, "v1", "dedup should keep turn-start content");
}

#[tokio::test]
async fn persistence_reloads_across_instances() {
    let dir = tempfile::tempdir().unwrap();
    let ckpt_dir = dir.path().join(".ck");
    let root = dir.path().to_path_buf();

    {
        let store = CheckpointStore::new(Some(ckpt_dir.clone()), root.clone());
        store.begin(0, "persisted turn");
        snapshot_modify(&store, "p.txt", "orig").await;
    }
    // New instance reloads the persisted checkpoint.
    let store2 = CheckpointStore::new(Some(ckpt_dir), root.clone());
    tokio::fs::write(root.join("p.txt"), "modified")
        .await
        .unwrap();
    let report = store2.restore_code(0).await;
    let written = report.written;
    let _ = report.deleted;
    assert_eq!(written, vec!["p.txt".to_string()]);
    let restored = tokio::fs::read_to_string(root.join("p.txt")).await.unwrap();
    assert_eq!(restored, "orig");
}

// ----- boundary /异常 tests -----

#[tokio::test]
async fn snapshot_before_begin_is_noop() {
    // Boundary: snapshot without begin (no active turn) must not panic.
    let dir = tempfile::tempdir().unwrap();
    let store = CheckpointStore::new(None, dir.path().to_path_buf());
    let change = FileChange {
        path: "x.txt".into(),
        kind: FileChangeKind::Modify,
    };
    store.snapshot(&change).await; // must not panic
    assert!(store.list_meta().is_empty());
}

#[tokio::test]
async fn restore_nonexistent_turn_returns_empty() {
    // Boundary: rewinding a turn with no checkpoints must return empty, not panic.
    let dir = tempfile::tempdir().unwrap();
    let store = CheckpointStore::new(None, dir.path().to_path_buf());
    let report = store.restore_code(99).await;
    let w = report.written;
    let d = report.deleted;
    assert!(w.is_empty() && d.is_empty());
}

#[tokio::test]
async fn path_escape_is_rejected_on_restore() {
    // Boundary: a snapshot path containing ".." must never be written/deleted
    // outside the workspace root on restore (safe_path returns None → skipped).
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let store = CheckpointStore::new(None, root.clone());
    store.begin(0, "evil");
    let change = FileChange {
        path: "../outside.txt".into(),
        kind: FileChangeKind::Delete,
    };
    store.snapshot(&change).await;
    let report = store.restore_code(0).await;
    let w = report.written;
    let d = report.deleted;
    assert!(w.is_empty(), "escape path must not be written: {:?}", w);
    assert!(d.is_empty(), "escape path must not be deleted: {:?}", d);
    // And nothing was created outside the workspace.
    assert!(!dir.path().parent().unwrap().join("outside.txt").exists());
}

#[tokio::test]
async fn corrupted_persisted_checkpoint_is_skipped() {
    // Boundary: a malformed turn-N.json must not break loading of the others.
    let dir = tempfile::tempdir().unwrap();
    let ckpt_dir = dir.path().join(".ck");
    std::fs::create_dir_all(&ckpt_dir).unwrap();
    std::fs::write(ckpt_dir.join("turn-0.json"), b"NOT VALID JSON {{{").unwrap();
    let good = serde_json::to_vec(&Checkpoint {
        turn: 1,
        time: "t".into(),
        prompt: "good".into(),
        files: vec![],
        paths: vec![],
        tree: None,
        after: vec![],
        sealed: false,
        session: None,
        extra_trees: vec![],
    })
    .unwrap();
    std::fs::write(ckpt_dir.join("turn-1.json"), good).unwrap();

    let store = CheckpointStore::new(Some(ckpt_dir), dir.path().to_path_buf());
    let metas = store.list_meta();
    assert_eq!(
        metas.len(),
        1,
        "corrupted turn-0 must be skipped, turn-1 kept"
    );
    assert_eq!(metas[0].turn, 1);
}

#[tokio::test]
async fn empty_path_snapshot_is_ignored() {
    // Boundary: empty path must be ignored (no panic, no snapshot).
    let dir = tempfile::tempdir().unwrap();
    let store = CheckpointStore::new(None, dir.path().to_path_buf());
    store.begin(0, "empty");
    let change = FileChange {
        path: String::new(),
        kind: FileChangeKind::Modify,
    };
    store.snapshot(&change).await;
    let meta = store.list_meta();
    assert_eq!(meta.len(), 1);
    assert!(
        meta[0].paths.is_empty(),
        "empty path must not be snapshotted"
    );
}

// ----- branch coverage -----

/// load(): non-`.json` entries are skipped (line 90); a `.json`-named
/// DIRECTORY makes std::fs:read fail → skipped (line 93); both must not break
/// loading of the valid file.
#[tokio::test]
async fn load_skips_non_json_and_unreadable_entries() {
    let dir = tempfile::tempdir().unwrap();
    let ckpt_dir = dir.path().join(".ck");
    std::fs::create_dir_all(&ckpt_dir).unwrap();
    std::fs::write(ckpt_dir.join("notes.txt"), b"not a checkpoint").unwrap();
    // A DIRECTORY named turn-2.json: extension matches, read fails.
    std::fs::create_dir_all(ckpt_dir.join("turn-2.json")).unwrap();
    let good = serde_json::to_vec(&Checkpoint {
        turn: 0,
        time: "t".into(),
        prompt: "good".into(),
        files: vec![],
        paths: vec![],
        tree: None,
        after: vec![],
        sealed: false,
        session: None,
        extra_trees: vec![],
    })
    .unwrap();
    std::fs::write(ckpt_dir.join("turn-0.json"), good).unwrap();

    let store = CheckpointStore::new(Some(ckpt_dir), dir.path().to_path_buf());
    let metas = store.list_meta();
    assert_eq!(metas.len(), 1, "only the valid turn-0 loads");
    assert_eq!(metas[0].turn, 0);
}

/// begin() twice finalizes the previous checkpoint into `done` (line 114):
/// two turns are visible in list_meta.
#[tokio::test]
async fn begin_twice_finalizes_previous_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let store = CheckpointStore::new(None, dir.path().to_path_buf());
    store.begin(0, "first");
    snapshot_modify(&store, "a.txt", "v0").await;
    store.begin(1, "second");

    let metas = store.list_meta();
    assert_eq!(metas.len(), 2, "first turn finalized into done");
    assert_eq!(metas[0].prompt, "first");
    assert_eq!(metas[1].prompt, "second");
}

/// restore_code(from_turn): checkpoints before from_turn are skipped
/// (line 173); a path already collected from an earlier checkpoint is not
/// overwritten by a later one (line 177 — earliest wins).
#[tokio::test]
async fn restore_respects_from_turn_and_earliest_wins() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let store = CheckpointStore::new(None, root.clone());

    store.begin(0, "old turn");
    snapshot_modify(&store, "shared.txt", "turn0-content").await;
    snapshot_modify(&store, "old-only.txt", "old").await;

    store.begin(1, "new turn");
    snapshot_modify(&store, "shared.txt", "turn1-content").await;
    snapshot_modify(&store, "new-only.txt", "new").await;

    tokio::fs::write(root.join("shared.txt"), "clobbered")
        .await
        .unwrap();

    let report = store.restore_code(1).await;
    let written = report.written;
    let _ = report.deleted;
    // old-only belongs to turn 0 (< from_turn) → skipped.
    assert!(!written.contains(&"old-only.txt".to_string()));
    assert!(written.contains(&"new-only.txt".to_string()));
    // shared.txt appears in both turns; the EARLIEST (turn 1's first touch
    // within scope) is restored — turn-0 content must NOT come back here.
    let shared = tokio::fs::read_to_string(root.join("shared.txt"))
        .await
        .unwrap();
    assert_eq!(shared, "turn1-content", "earliest in-scope snapshot wins");

    // Restoring from turn 0 must pick turn-0 content for shared.txt.
    let report = store.restore_code(0).await;
    let written0 = report.written;
    let _ = report.deleted;
    assert!(written0.contains(&"old-only.txt".to_string()));
    let shared0 = tokio::fs::read_to_string(root.join("shared.txt"))
        .await
        .unwrap();
    assert_eq!(
        shared0, "turn0-content",
        "from_turn=0 restores turn-0 content"
    );
}

/// restore() recreates parent dirs when a snapshot path is nested and its
/// directory was removed (lines 198-200).
#[tokio::test]
async fn restore_recreates_parent_directories() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let store = CheckpointStore::new(None, root.clone());

    store.begin(0, "nested");
    // The snapshot helper writes via tokio::fs::write, which needs the parent
    // to exist — create it explicitly (restore() is the code under test for
    // parent recreation, not snapshot()).
    tokio::fs::create_dir_all(root.join("sub").join("dir"))
        .await
        .unwrap();
    snapshot_modify(&store, "sub/dir/f.txt", "nested-original").await;
    // Simulate the tool deleting the whole subtree.
    let _ = tokio::fs::remove_dir_all(root.join("sub")).await;

    let report = store.restore_code(0).await;
    let written = report.written;
    let _ = report.deleted;
    assert_eq!(written, vec!["sub/dir/f.txt".to_string()]);
    let body = tokio::fs::read_to_string(root.join("sub").join("dir").join("f.txt"))
        .await
        .unwrap();
    assert_eq!(body, "nested-original");
}

/// truncate_from(): in-memory done/cur are trimmed; persisted turn-N.json
/// files >= from_turn are deleted from disk; unrelated names survive.
#[tokio::test]
async fn truncate_from_trims_memory_and_disk() {
    let dir = tempfile::tempdir().unwrap();
    let ckpt_dir = dir.path().join(".ck");
    let root = dir.path().to_path_buf();

    let store = CheckpointStore::new(Some(ckpt_dir.clone()), root.clone());
    store.begin(0, "keep");
    snapshot_modify(&store, "k.txt", "k").await;
    store.begin(1, "drop-cur");
    snapshot_modify(&store, "d1.txt", "d1").await;
    store.begin(2, "drop-done");
    snapshot_modify(&store, "d2.txt", "d2").await;
    // begin(2) finalized turn 1 into done; cur is turn 2.
    // Stray non-checkpoint file under the dir must survive the sweep.
    std::fs::write(ckpt_dir.join("turn-notanumber.json"), b"{}").unwrap();
    std::fs::write(ckpt_dir.join("other.json"), b"{}").unwrap();

    assert!(ckpt_dir.join("turn-1.json").exists());
    assert!(ckpt_dir.join("turn-2.json").exists());

    store.truncate_from(1);

    // Memory: only turn 0 remains.
    let metas = store.list_meta();
    assert_eq!(metas.len(), 1);
    assert_eq!(metas[0].turn, 0);

    // Disk: turn-1/turn-2 gone, turn-0 and strays kept.
    assert!(ckpt_dir.join("turn-0.json").exists());
    assert!(!ckpt_dir.join("turn-1.json").exists());
    assert!(!ckpt_dir.join("turn-2.json").exists());
    assert!(ckpt_dir.join("turn-notanumber.json").exists());
    assert!(ckpt_dir.join("other.json").exists());
}

/// persist() with an unusable dir (parent is a FILE): silent no-op, no panic;
/// in-memory state still works.
#[tokio::test]
async fn persist_with_broken_dir_is_silent_noop() {
    let dir = tempfile::tempdir().unwrap();
    let blocker = dir.path().join("blocker");
    std::fs::write(&blocker, b"file").unwrap();
    let bad_dir = blocker.join(".ck"); // create_dir_all will fail

    let store = CheckpointStore::new(Some(bad_dir), dir.path().to_path_buf());
    store.begin(0, "unpersistable"); // must not panic
    snapshot_modify(&store, "x.txt", "v").await;
    let metas = store.list_meta();
    assert_eq!(metas.len(), 1, "in-memory checkpoint still exists");
}

// ---------------------------------------------------------------------------
// 空 turn 不落盘（begin 只开内存 turn，首个文件快照才持久化）
// ---------------------------------------------------------------------------

#[tokio::test]
async fn empty_turn_does_not_create_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = CheckpointStore::new(
        Some(dir.path().join("cp").to_path_buf()),
        dir.path().to_path_buf(),
    );

    store.begin(0, "empty turn");
    // 无任何 snapshot → 不落盘。
    let cp_file = dir.path().join("cp").join("turn-0.json");
    assert!(
        !cp_file.exists(),
        "empty turn must not be persisted: {cp_file:?}"
    );

    // 有文件快照的 turn → 落盘。
    store
        .snapshot(&FileChange {
            path: "f.txt".into(),
            kind: FileChangeKind::Modify,
        })
        .await;
    assert!(
        cp_file.exists(),
        "turn with file changes is persisted: {cp_file:?}"
    );
}

/// SAN-10 复核：工作区外声明路径**照常恢复**——这是 hybrid
/// 的既定契约（restrict=false 部署下声明式工具合法写工作区外文件，undo 必须
/// 能回滚；见 safe_path 文档注释与 d2_tests::git_mode_hybrid_restores_out_of_
/// workspace_paths）。此处钉 JSON 形态下的同款契约防未来误加边界；`..` 相对
/// 逃逸仍被拒（见 path_escape_is_rejected_on_restore）。
#[tokio::test]
async fn out_of_workspace_declared_path_is_restored_d2_hybrid() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("ws");
    std::fs::create_dir_all(&root).unwrap();
    let outside = dir.path().join("outside").join("o.txt");
    std::fs::create_dir_all(outside.parent().unwrap()).unwrap();
    std::fs::write(&outside, "outside-orig").unwrap();

    let store = CheckpointStore::new(None, root);
    store.begin(0, "hybrid-json");
    let change = FileChange {
        path: outside.to_string_lossy().into_owned(),
        kind: FileChangeKind::Modify,
    };
    store.snapshot(&change).await;
    std::fs::write(&outside, "clobbered").unwrap();

    let report = store.restore_code(0).await;
    let w = report.written;
    let _ = report.deleted;
    assert!(
        w.iter().any(|p| p.ends_with("o.txt")),
        "工作区外声明路径照常恢复（D2 hybrid）: {:?}",
        w
    );
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside-orig");
}

// —— （第四次外评）：并发会话 snapshot 归属桶化 ——
//
// 旧实现 Inner.cur 是单槽：A begin(1) → B begin(2) 之后，A 的工具写入
// snapshot 落进 B 名下的 cur——跨会话串档（A 的文件被记到 B 的 checkpoint，
// session-a 视角的 rewind 冲突预检把 a.txt 误列成「其他会话波及面」）。
// 修复 = cur/seen per-session 桶化，生产调用点（tool_dispatch →
// snapshot_for_session）与 admission 的 begin_for_session 同键。
// 回归锁：外评探针 review_oct24_parallel_session_snapshot_is_owned_by_
// last_begin 的安全反转。
#[tokio::test]
async fn r4_concurrent_session_snapshot_lands_in_own_session_bucket() {
    let dir = tempfile::tempdir().unwrap();
    let store = CheckpointStore::new(None, dir.path().to_path_buf());
    std::fs::write(dir.path().join("a.txt"), "A before").unwrap();
    store.begin_for_session(1, "A starts", Some("session-a"));
    store.begin_for_session(2, "B starts while A awaits", Some("session-b"));
    // A 恢复执行写工具（生产形态：tool_dispatch 传会话键，与 begin 同源）。
    store
        .snapshot_for_session(
            &FileChange {
                path: "a.txt".into(),
                kind: FileChangeKind::Modify,
            },
            Some("session-a"),
        )
        .await;

    // ① 归属正确：a.txt 声明落在 session-a 的 turn 1，B 的 turn 2 干净。
    let metas = store.list_meta();
    let turn1 = metas.iter().find(|c| c.turn == 1).unwrap();
    let turn2 = metas.iter().find(|c| c.turn == 2).unwrap();
    assert!(
        turn1.paths.contains(&"a.txt".to_string()),
        "A 的写入未落进自己的桶: {turn1:?}"
    );
    assert!(turn2.paths.is_empty(), "B 的桶被 A 的写入污染: {turn2:?}");

    // ② session-a 视角的冲突预检不得把 a.txt 列成其他会话波及面。
    let report = store.conflict_scan_scoped(2, Some("session-a"));
    assert!(
        !report.other_session_paths.contains(&"a.txt".to_string()),
        "跨会话串档: {:?}",
        report.other_session_paths
    );

    // ③ 桶化封印链路仍闭环：A 的下一 turn finalize 自己的桶（turn 1 进
    // done），封印指纹生效——外部改动可检出（seal/scan 与桶键解耦不断链）。
    store.begin_for_session(3, "B next turn", Some("session-b"));
    store.begin_for_session(4, "A next turn", Some("session-a"));
    store.seal_turn(1);
    std::fs::write(dir.path().join("a.txt"), "externally clobbered").unwrap();
    let report = store.conflict_scan_scoped(1, Some("session-a"));
    assert!(
        report.conflicts.iter().any(|c| c.path == "a.txt"),
        "turn 1 封印指纹未生效（桶化后 seal/scan 断链）: {:?}",
        report.conflicts
    );
}

// BUG-20261110-047：同一文件以不同路径形态（绝对/相对、`\`/`/`）在同一
// turn 内先后声明时，快照去重与 restore 基线去重此前用字面串比较——
// 第二形态的 mid-turn 内容冒充第二份基线，restore 后写覆盖先写，rewind
// 恢复到错误版本。去重键须走 comparable 形态归一（与 base_for_path 同款）。
#[tokio::test]
async fn path_form_variants_restore_lands_on_turn_start_content() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let store = CheckpointStore::new(None, root.clone());

    store.begin(0, "abs then rel same file");
    // 首 touch 走绝对路径（记录 pre-edit 内容 v0）。
    let abs = root.join("mix.txt").to_string_lossy().to_string();
    tokio::fs::write(&abs, "v0").await.unwrap();
    store
        .snapshot(&FileChange {
            path: abs,
            kind: FileChangeKind::Modify,
        })
        .await;
    // 工具写入后，同文件以**相对路径**再声明——必须与首 touch 去重。
    tokio::fs::write(root.join("mix.txt"), "v1").await.unwrap();
    store
        .snapshot(&FileChange {
            path: "mix.txt".to_string(),
            kind: FileChangeKind::Modify,
        })
        .await;

    store.restore_code(0).await;
    let restored = tokio::fs::read_to_string(root.join("mix.txt"))
        .await
        .unwrap();
    assert_eq!(
        restored, "v0",
        "形态变体必须归一去重：restore 必须落在 turn-start 内容而非 mid-turn 内容"
    );
}

#[tokio::test]
async fn snapshot_seen_dedupes_path_form_variants() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let store = CheckpointStore::new(None, root.clone());

    store.begin(0, "seen dedup forms");
    let abs = root.join("s.txt").to_string_lossy().to_string();
    tokio::fs::write(&abs, "v0").await.unwrap();
    store
        .snapshot(&FileChange {
            path: abs,
            kind: FileChangeKind::Modify,
        })
        .await;
    tokio::fs::write(root.join("s.txt"), "v1").await.unwrap();
    store
        .snapshot(&FileChange {
            path: "s.txt".to_string(),
            kind: FileChangeKind::Modify,
        })
        .await;

    // 同 turn 的 files 只能有首 touch 一条（turn-start 内容）；第二形态
    // 不得冒充第二份基线（其内容是第一次写之后的 mid-turn 盘面）。
    let guard = store.inner.lock();
    let cp = guard.cur.get(&None).expect("begin 后 cur 桶必在");
    let paths: Vec<&str> = cp.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        cp.files.len(),
        1,
        "同文件不同形态声明被记成多份基线: {paths:?}"
    );
    assert_eq!(cp.files[0].content.as_deref(), Some("v0"));
}

/// BUG-20261112-110 回归锁：restore_code 的零条目信号位。
/// redo 不重建索引（诚实边界），redo 过的区间行标记还在、条目已退役——
/// restore_code 撞到这种区间必须带 `no_checkpoint_from_turn=true`（本次
/// 什么都没做），rewind 编排据此把回执诚实化为「只截断对话不回滚文件」，
/// 不得盖「applied」戳误导用户（文件实盘留着外部修改）。
#[tokio::test]
async fn restore_code_flags_zero_entries_after_truncation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let store = CheckpointStore::new(None, root.clone());

    // 空索引：from_turn 之后没有任何条目 → 信号位 true。
    let report = store.restore_code(5).await;
    assert!(
        report.no_checkpoint_from_turn,
        "空索引必须报零条目信号（written/deleted 恒空）"
    );
    assert!(report.written.is_empty() && report.deleted.is_empty());

    // 条目在场（turn >= 5）→ 信号位 false，正常恢复路径。
    store.begin(5, "turn 5");
    snapshot_modify(&store, "a.txt", "original").await;
    store.seal_turn(5);
    tokio::fs::write(root.join("a.txt"), "CHANGED")
        .await
        .unwrap();
    let report = store.restore_code(5).await;
    assert!(!report.no_checkpoint_from_turn);
    assert_eq!(report.written, vec!["a.txt".to_string()]);

    // 截断退役 turn >= 5（= rewind 后 redo 区间的索引态）→ 信号位回到 true。
    store.truncate_from_scoped(5, None);
    let report = store.restore_code(5).await;
    assert!(report.no_checkpoint_from_turn, "条目退役后必须报零条目信号");
    assert!(report.written.is_empty() && report.deleted.is_empty());
}

// ── BUG-20261218-013：恢复臂原子写回归锁 ─────────────────────────
// 行为锁：恢复内容正确 + 成功路径零 .tmp- 原子写残留（撕裂面由
// helper tmp+rename 消除；此前裸 tokio::fs::write 直写工作区文件，
// 崩溃/断电窗内用户文件半新半旧静默落盘）。
#[tokio::test]
async fn restore_writes_land_atomically_no_tmp_residue() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let store = CheckpointStore::new(None, root.clone());

    store.begin(0, "edit the file");
    snapshot_modify(&store, "a.txt", "original").await;
    tokio::fs::write(root.join("a.txt"), "CHANGED")
        .await
        .unwrap();

    let report = store.restore_code(0).await;
    assert_eq!(report.written, vec!["a.txt".to_string()]);
    let restored = tokio::fs::read_to_string(root.join("a.txt")).await.unwrap();
    assert_eq!(restored, "original");

    let residue: Vec<String> = std::fs::read_dir(&root)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".tmp-"))
        .collect();
    assert!(
        residue.is_empty(),
        "恢复后不得残留原子写临时文件: {residue:?}"
    );
}

// 源码形态锁（memory_writes_route_through_atomic_helper 同族先例）：
// hybrid_restore 的恢复写臂不得回退成裸 tokio::fs::write 直写。
#[test]
fn restore_arm_routes_through_atomic_helper() {
    let src: String = include_str!("../checkpoint.rs")
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    assert!(
        !src.contains("tokio::fs::write(&abs,"),
        "checkpoint.rs 恢复臂出现裸 tokio::fs::write（BUG-20261218-013 回归）：\
         恢复内容必须走 write_file_atomic_async 原子落盘"
    );
}
