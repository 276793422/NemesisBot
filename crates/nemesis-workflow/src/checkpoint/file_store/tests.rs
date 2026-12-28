use super::*;
use crate::checkpoint::types::SerializableContext;
use chrono::Utc;
use std::collections::HashMap;
use std::collections::HashSet;
use tempfile::TempDir;

fn make_checkpoint(exec_id: &str, id: &str, ts_offset_secs: i64) -> Checkpoint {
    Checkpoint {
        id: id.to_string(),
        execution_id: exec_id.to_string(),
        saved_at: Utc::now() + chrono::Duration::seconds(ts_offset_secs),
        completed_nodes: HashSet::new(),
        waiting_node: None,
        parent_execution_id: None,
        trigger_source: None,
        terminal: false,
        context_snapshot: SerializableContext {
            variables: HashMap::new(),
            node_results: HashMap::new(),
            input: HashMap::new(),
        },
        workflow_hash: "h".to_string(),
    }
}

fn make_store() -> (TempDir, FileCheckpointStore) {
    let tmp = TempDir::new().unwrap();
    let store = FileCheckpointStore::new(tmp.path()).unwrap();
    (tmp, store)
}

#[tokio::test]
async fn save_and_load_round_trip() {
    let (_tmp, store) = make_store();
    let cp = make_checkpoint("exec_a", "cp1", 0);
    let id = store.save(cp.clone()).await.unwrap();
    assert_eq!(id, "cp1");

    let loaded = store.load("exec_a", "cp1").await.unwrap();
    assert_eq!(loaded.id, "cp1");
    assert_eq!(loaded.execution_id, "exec_a");
    assert_eq!(loaded, cp);
}

#[tokio::test]
async fn load_missing_returns_not_found() {
    let (_tmp, store) = make_store();
    let err = store.load("nope", "nope").await.unwrap_err();
    assert!(matches!(err, StoreError::NotFound { .. }));
}

#[tokio::test]
async fn latest_returns_most_recent() {
    let (_tmp, store) = make_store();
    // Stagger saves with real wall-clock intervals so mtime ordering is
    // stable on filesystems with coarse mtime resolution (HFS+, FAT).
    store.save(make_checkpoint("e", "cp1", 0)).await.unwrap();
    store.save(make_checkpoint("e", "cp2", 10)).await.unwrap();
    store.save(make_checkpoint("e", "cp3", 5)).await.unwrap();

    let latest = store.latest("e").await.unwrap().unwrap();
    assert_eq!(latest.id, "cp2");
}

#[tokio::test]
async fn latest_missing_execution_returns_none() {
    let (_tmp, store) = make_store();
    assert!(store.latest("none").await.unwrap().is_none());
}

#[tokio::test]
async fn list_returns_oldest_first() {
    let (_tmp, store) = make_store();
    store.save(make_checkpoint("e", "cp2", 10)).await.unwrap();
    store.save(make_checkpoint("e", "cp1", 0)).await.unwrap();
    store.save(make_checkpoint("e", "cp3", 20)).await.unwrap();

    let list = store.list("e").await.unwrap();
    let ids: Vec<_> = list.into_iter().map(|m| m.id).collect();
    assert_eq!(ids, vec!["cp1", "cp2", "cp3"]);
}

#[tokio::test]
async fn list_executions_dedup() {
    let (_tmp, store) = make_store();
    store.save(make_checkpoint("e1", "cp1", 0)).await.unwrap();
    store.save(make_checkpoint("e1", "cp2", 1)).await.unwrap();
    store.save(make_checkpoint("e2", "cp3", 2)).await.unwrap();

    let execs = store.list_executions().await.unwrap();
    assert_eq!(execs, vec!["e1".to_string(), "e2".to_string()]);
}

#[tokio::test]
async fn delete_removes_checkpoint() {
    let (_tmp, store) = make_store();
    store.save(make_checkpoint("e", "cp1", 0)).await.unwrap();
    store.delete("e", "cp1").await.unwrap();

    assert!(store.list("e").await.unwrap().is_empty());
    assert!(store.latest("e").await.unwrap().is_none());
}

#[tokio::test]
async fn delete_missing_is_ok() {
    let (_tmp, store) = make_store();
    store.delete("none", "none").await.unwrap();
}

#[tokio::test]
async fn isolation_between_executions() {
    let (_tmp, store) = make_store();
    store.save(make_checkpoint("a", "cp_a", 0)).await.unwrap();
    store.save(make_checkpoint("b", "cp_b", 0)).await.unwrap();

    let err = store.load("a", "cp_b").await.unwrap_err();
    assert!(matches!(err, StoreError::NotFound { .. }));
    assert_eq!(store.latest("a").await.unwrap().unwrap().id, "cp_a");
    assert_eq!(store.latest("b").await.unwrap().unwrap().id, "cp_b");
}

#[tokio::test]
async fn corrupt_file_is_quarantined_and_latest_skips_it() {
    let (_tmp, store) = make_store();
    // Write a good checkpoint, then poison the directory with a corrupt one.
    store.save(make_checkpoint("e", "cp1", 0)).await.unwrap();
    let bad_path = store.checkpoint_path("e", "cp_bad");
    fs::write(&bad_path, b"NOT VALID JSON").unwrap();

    // latest() should still return cp1 (the only valid checkpoint).
    let latest = store.latest("e").await.unwrap().unwrap();
    assert_eq!(latest.id, "cp1");

    // The corrupt file should have been moved into.corrupt/.
    let corrupt_path = store.exec_dir("e").join(".corrupt").join("cp_bad.json");
    assert!(corrupt_path.exists(), "corrupt file should be quarantined");
    assert!(!bad_path.exists(), "original corrupt file should be gone");
}

#[tokio::test]
async fn load_corrupt_returns_corrupt_error() {
    let (_tmp, store) = make_store();
    let bad_path = store.checkpoint_path("e", "cp1");
    fs::create_dir_all(bad_path.parent().unwrap()).unwrap();
    fs::write(&bad_path, b"NOT VALID JSON").unwrap();

    let err = store.load("e", "cp1").await.unwrap_err();
    assert!(matches!(err, StoreError::Corrupt(_)));
}

#[tokio::test]
async fn path_traversal_ids_are_rejected() {
    // An execution_id with `..` or `/` must not escape the checkpoints root.
    let (tmp, store) = make_store();
    // Save with a traversal-style id; sanitize should flatten it to a single
    // safe component rather than producing `../../etc/something`.
    let evil_id = "../../../etc/evil";
    store
        .save(make_checkpoint(evil_id, "cp1", 0))
        .await
        .unwrap();

    // No file should have escaped the checkpoints root. We assert by
    // canonicalizing both paths and checking containment — substring
    // checks would false-positive on the sanitized name (`.._.._evil`).
    let cp_root_canon = store.checkpoints_dir().canonicalize().unwrap();
    let mut all_paths = Vec::new();
    collect_relative_paths(&cp_root_canon, &cp_root_canon, &mut all_paths);
    for rel in &all_paths {
        // Each relative path is computed by stripping the cp_root prefix,
        // so any successful traversal would show up as an absolute path
        // outside the root (strip_prefix would have failed otherwise).
        assert!(
            !rel.starts_with('/') && !rel.starts_with('\\'),
            "path escaped checkpoints root: {rel}"
        );
    }

    // Sanity: at least one file was written somewhere under cp_root.
    assert!(
        !all_paths.is_empty(),
        "save should have produced at least one file under the checkpoints root"
    );

    // The temp dir must not have acquired an `etc/` directory — that would
    // indicate the `..` traversal actually escaped.
    assert!(
        !tmp.path().join("etc").exists(),
        "traversal escaped temp root"
    );
}

fn collect_relative_paths(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let rel = path
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        if path.is_dir() {
            collect_relative_paths(root, &path, out);
        } else {
            out.push(rel);
        }
    }
}

// BUG-20261204-010 回归锁：纯点串 id（`..`/`.`/空）折叠为 `_`——`.` 在
// 白名单内逐字通过，`..` 作目录组件即逃出 checkpoints 目录（带斜杠形态
// 既有测试已钉，纯点串是漏网面）。
#[test]
fn sanitize_folds_pure_dot_components() {
    assert_eq!(sanitize_path_component(".."), "_");
    assert_eq!(sanitize_path_component("."), "_");
    assert_eq!(sanitize_path_component(""), "_");
    // 混合形态不折叠（作为文件名组件是安全的）。
    assert_eq!(sanitize_path_component("a..b"), "a..b");
    assert_eq!(sanitize_path_component("...x"), "...x");
}

#[tokio::test]
async fn dot_dot_execution_id_stays_inside_checkpoints_dir() {
    let (tmp, store) = make_store();
    let cp = make_checkpoint("..", "c1", 0);
    store.save(cp.clone()).await.unwrap();

    // 逃逸形态（修复前落点 = store root 下的 c1.json）不得存在。
    assert!(
        !tmp.path().join("c1.json").exists(),
        "`..` execution id escaped the checkpoints dir"
    );
    // 折叠落点在位且可回读（同 id load/save 一致——双方都过同一消毒）。
    let folded = tmp.path().join("checkpoints").join("_").join("c1.json");
    assert!(folded.exists());
    let loaded = store.load("..", "c1").await.unwrap();
    assert_eq!(loaded, cp);
}

// ---------------------------------------------------------------------------
// coverage gap closure (quarantine paths: load() corrupt, latest() scan
// corrupt, quarantine-rename-failure fallback)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn w4a_load_corrupt_file_returns_corrupt_and_quarantines() {
    let (tmp, store) = make_store();
    store.save(make_checkpoint("e", "cp1", 0)).await.unwrap();
    // Corrupt the on-disk JSON behind the store's back
    let cp_path = tmp.path().join("checkpoints").join("e").join("cp1.json");
    assert!(cp_path.exists());
    std::fs::write(&cp_path, b"{ not checkpoint json").unwrap();

    let err = store.load("e", "cp1").await.unwrap_err();
    assert!(matches!(err, StoreError::Corrupt(_)));
    // The bad file was moved into the.corrupt quarantine dir
    assert!(!cp_path.exists());
    let quarantined = tmp
        .path()
        .join("checkpoints")
        .join("e")
        .join(".corrupt")
        .join("cp1.json");
    assert!(quarantined.exists());
}

#[tokio::test]
async fn w4a_latest_scan_skips_and_quarantines_corrupt_file() {
    let (tmp, store) = make_store();
    store.save(make_checkpoint("e", "cp1", 0)).await.unwrap();
    store.save(make_checkpoint("e", "cp2", 10)).await.unwrap();
    // Corrupt the NEWEST checkpoint; latest() must quarantine it and still
    // return the older good one.
    let cp2_path = tmp.path().join("checkpoints").join("e").join("cp2.json");
    std::fs::write(&cp2_path, b"garbage").unwrap();

    let latest = store.latest("e").await.unwrap().unwrap();
    assert_eq!(latest.id, "cp1");
    assert!(!cp2_path.exists());
    assert!(
        tmp.path()
            .join("checkpoints")
            .join("e")
            .join(".corrupt")
            .join("cp2.json")
            .exists()
    );
}

#[tokio::test]
async fn w4a_quarantine_rename_failure_removes_in_place() {
    let (tmp, store) = make_store();
    store.save(make_checkpoint("e", "cp1", 0)).await.unwrap();
    let cp_path = tmp.path().join("checkpoints").join("e").join("cp1.json");
    std::fs::write(&cp_path, b"garbage").unwrap();
    // Pre-create.corrupt as a regular FILE so create_dir_all inside
    // quarantine_corrupt fails -> falls back to removing the file in place.
    let corrupt_as_file = tmp.path().join("checkpoints").join("e").join(".corrupt");
    std::fs::write(&corrupt_as_file, b"i am a file").unwrap();

    let err = store.load("e", "cp1").await.unwrap_err();
    assert!(matches!(err, StoreError::Corrupt(_)));
    // Fallback branch: the corrupt file is gone, quarantine dir never created
    assert!(!cp_path.exists());
    assert!(corrupt_as_file.is_file());
}

// ---------------------------------------------------------------------------
// 横扫五轮（2026-11-06）：终态执行 checkpoint 目录按龄清扫
// （sweep_stale_checkpoint_dirs）。terminal=false（挂起态）永不删；
// 无可解析 checkpoint 回落目录 mtime 闸。带参钟免测试：ZERO=全过期、
// 100 天=全新鲜（夹具 mtime 不可回拨，不引 filetime）。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn sweep_checkpoint_dirs_zero_age_clears_terminal_keeps_suspended() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();

    // 终态执行（terminal=true，60 天前存档）
    let mut done = make_checkpoint("exec_a", "cp_term", -(60 * 24 * 3600));
    done.terminal = true;
    let store = FileCheckpointStore::new(root).unwrap();
    store.save(done).await.unwrap();

    // 挂起执行（terminal=false 最新）——restore 恢复链依赖，永不删
    store
        .save(make_checkpoint("exec_b", "cp_wait", -(60 * 24 * 3600)))
        .await
        .unwrap();

    // 仅损坏文件目录（无可解析 checkpoint）→ mtime 闸
    let corrupt_dir = root.join("checkpoints").join("exec_c");
    std::fs::create_dir_all(&corrupt_dir).unwrap();
    std::fs::write(corrupt_dir.join("bad.json"), b"not json").unwrap();

    // 空目录 → mtime 闸
    std::fs::create_dir_all(root.join("checkpoints").join("exec_d")).unwrap();

    // 隐藏目录与非目录条目不碰
    std::fs::create_dir_all(root.join("checkpoints").join(".hidden")).unwrap();
    std::fs::write(root.join("checkpoints").join("stray.txt"), b"keep").unwrap();

    let removed = super::sweep_stale_checkpoint_dirs(root, std::time::Duration::ZERO);
    // exec_a（终态超龄）+ exec_c（垃圾 mtime 闸）+ exec_d（空目录 mtime 闸）= 3
    assert_eq!(
        removed, 3,
        "terminal + corrupt-only + empty; suspended kept"
    );
    assert!(!root.join("checkpoints").join("exec_a").exists());
    assert!(root.join("checkpoints").join("exec_b").exists());
    assert!(!corrupt_dir.exists());
    assert!(!root.join("checkpoints").join("exec_d").exists());
    assert!(root.join("checkpoints").join(".hidden").exists());
    assert!(root.join("checkpoints").join("stray.txt").exists());

    // 挂起执行对 restore 仍可见
    let restored = store.list_executions().await.unwrap();
    assert_eq!(restored, vec!["exec_b".to_string()]);
}

#[tokio::test]
async fn sweep_checkpoint_dirs_large_age_keeps_everything() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let store = FileCheckpointStore::new(root).unwrap();

    let mut done = make_checkpoint("exec_a", "cp_term", -(60 * 24 * 3600));
    done.terminal = true;
    store.save(done).await.unwrap();
    store
        .save(make_checkpoint("exec_b", "cp_wait", -(60 * 24 * 3600)))
        .await
        .unwrap();

    let removed =
        super::sweep_stale_checkpoint_dirs(root, std::time::Duration::from_secs(100 * 24 * 3600));
    assert_eq!(removed, 0);
    assert!(root.join("checkpoints").join("exec_a").exists());
    assert!(root.join("checkpoints").join("exec_b").exists());
}

#[tokio::test]
async fn sweep_checkpoint_dirs_missing_checkpoints_root_is_zero() {
    let tmp = TempDir::new().unwrap();
    let removed = super::sweep_stale_checkpoint_dirs(tmp.path(), std::time::Duration::ZERO);
    assert_eq!(removed, 0);
}

// ---------------------------------------------------------------------------
// BUG-20261223-043 回归锁：枚举不可信 fail-closed。std ReadDir 两平台均无
// 真 OS 确定性中途失败触发形态（Windows FindNextFileW 失败=迭代器自毁、
// Unix readdir null + errno≠0 恰一次 Some(Err)）——逐项 Err 臂经故障拼接
// 条目流注入。破坏面（修复前形态）：内层清单读失败/截断 → `latest=None`
// → 目录 mtime 闸 → `terminal=false` 挂起执行的 checkpoint 目录被误删。
// ---------------------------------------------------------------------------

/// 真目录清单 + 指定序位拼入中途 Err（按文件名排序后注入，序位确定；
/// `None` = 不注入，健康对照）。
fn entries_with_fault_at(
    dir: &std::path::Path,
    fault_index: Option<usize>,
) -> Vec<std::io::Result<std::fs::DirEntry>> {
    let mut entries: Vec<std::io::Result<std::fs::DirEntry>> = std::fs::read_dir(dir)
        .expect("fixture dir must be listable")
        .map(|e| e.map_err(|e| std::io::Error::new(e.kind(), e.to_string())))
        .collect();
    entries.sort_by_key(|e| match e {
        Ok(en) => en.file_name(),
        Err(_) => std::ffi::OsString::new(),
    });
    if let Some(idx) = fault_index {
        assert!(idx <= entries.len(), "fault index out of range");
        entries.insert(
            idx,
            Err(std::io::Error::other("injected mid-iteration fault")),
        );
    }
    entries
}

/// 内层注入核：执行目录枚举中途 Err = Err 上抛（不再落 `latest=None`
/// mtime 闸误删活 checkpoint 目录）。
#[test]
fn latest_checkpoint_in_entries_faults_on_mid_iteration_error() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("exec_x");
    std::fs::create_dir_all(&dir).unwrap();
    let mut cp = make_checkpoint("exec_x", "cp_wait", 0);
    cp.terminal = false;
    std::fs::write(dir.join("cp_wait.json"), serde_json::to_vec(&cp).unwrap()).unwrap();
    std::fs::write(dir.join("cp_old.json"), b"not json").unwrap();

    let stream = entries_with_fault_at(&dir, Some(1));
    let result = super::latest_checkpoint_in_entries(stream.into_iter());
    assert!(
        result.is_err(),
        "枚举不可信必须 Err 上抛（fail-closed），不得落 None mtime 闸"
    );
}

/// 内层注入核健康对照：可信完整清单正常返回最新 checkpoint（重构不破坏
/// 健康路径）。
#[test]
fn latest_checkpoint_in_entries_healthy_returns_latest() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("exec_x");
    std::fs::create_dir_all(&dir).unwrap();
    let mut newer = make_checkpoint("exec_x", "cp_new", 10);
    newer.terminal = true;
    std::fs::write(dir.join("cp_new.json"), serde_json::to_vec(&newer).unwrap()).unwrap();
    let older = make_checkpoint("exec_x", "cp_old", -10);
    std::fs::write(dir.join("cp_old.json"), serde_json::to_vec(&older).unwrap()).unwrap();

    let stream = entries_with_fault_at(&dir, None); // 不注入（健康对照）
    let latest = super::latest_checkpoint_in_entries(stream.into_iter())
        .expect("trusted listing must be Ok");
    let (cp, ts) = latest.expect("two parseable checkpoints must yield Some");
    assert_eq!(cp.id, "cp_new");
    assert_eq!(ts, newer.saved_at);
}

/// BUG-20261228-096 回归锁：saved_at 同刻 tie 用 id 字典序裁决（157 同一
/// 不变量——read_dir 枚举序是平台细节，tie 谁胜不得随平台漂移）。夹具按
/// 文件名排序产生确定性流序：小 id 先入流，旧形态（strict `>` 首遇者胜）
/// 错保小 id = RED，新形态恒取大 id。
#[test]
fn latest_checkpoint_in_entries_tie_breaks_by_id_when_smaller_id_streams_first() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("exec_x");
    std::fs::create_dir_all(&dir).unwrap();
    let small = make_checkpoint("exec_x", "cp_a", 0);
    let mut large = make_checkpoint("exec_x", "cp_b", 0);
    large.saved_at = small.saved_at; // 同刻 tie（构造对齐，不靠时钟粒度）
    std::fs::write(
        dir.join("a_small.json"),
        serde_json::to_vec(&small).unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("z_large.json"),
        serde_json::to_vec(&large).unwrap(),
    )
    .unwrap();

    // 文件名排序 ⇒ cp_a（小 id）先入流。
    let stream = entries_with_fault_at(&dir, None);
    let (cp, ts) = super::latest_checkpoint_in_entries(stream.into_iter())
        .expect("trusted listing must be Ok")
        .expect("two parseable checkpoints must yield Some");
    assert_eq!(
        cp.id, "cp_b",
        "tie 必须按 id 字典序取大者，不得随枚举序漂移"
    );
    assert_eq!(ts, small.saved_at);
}

/// 镜向：大 id 先入流，结果同为大 id（裁决只看 (saved_at, id)，与入流序无关）。
#[test]
fn latest_checkpoint_in_entries_tie_breaks_by_id_when_larger_id_streams_first() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path().join("exec_x");
    std::fs::create_dir_all(&dir).unwrap();
    let small = make_checkpoint("exec_x", "cp_a", 0);
    let mut large = make_checkpoint("exec_x", "cp_b", 0);
    large.saved_at = small.saved_at;
    std::fs::write(
        dir.join("a_large.json"),
        serde_json::to_vec(&large).unwrap(),
    )
    .unwrap();
    std::fs::write(
        dir.join("z_small.json"),
        serde_json::to_vec(&small).unwrap(),
    )
    .unwrap();

    let stream = entries_with_fault_at(&dir, None);
    let (cp, _) = super::latest_checkpoint_in_entries(stream.into_iter())
        .expect("trusted listing must be Ok")
        .expect("two parseable checkpoints must yield Some");
    assert_eq!(cp.id, "cp_b", "tie 裁决与入流序无关");
}

/// 外层注入核：checkpoints 根枚举中途 Err = 按已枚举部分收尾（确定序下
/// 故障位之后的目录不扫、故障位之前照常清扫），不 panic、不删未枚举面。
#[tokio::test]
async fn sweep_outer_mid_iteration_fault_continues_with_enumerated_prefix() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let store = FileCheckpointStore::new(root).unwrap();
    // 故障序位 1 之前：exec_a（终态超龄）应被扫；之后：exec_b（挂起）/
    // exec_c（垃圾 mtime 闸目录）不进本轮。
    let mut done = make_checkpoint("exec_a", "cp_term", -(60 * 24 * 3600));
    done.terminal = true;
    store.save(done).await.unwrap();
    store
        .save(make_checkpoint("exec_b", "cp_wait", -(60 * 24 * 3600)))
        .await
        .unwrap();
    let corrupt_dir = root.join("checkpoints").join("exec_c");
    std::fs::create_dir_all(&corrupt_dir).unwrap();
    std::fs::write(corrupt_dir.join("bad.json"), b"not json").unwrap();

    let stream = entries_with_fault_at(&root.join("checkpoints"), Some(1));
    let removed = super::sweep_stale_checkpoint_dirs_in(
        stream.into_iter(),
        std::time::SystemTime::now(),
        std::time::Duration::ZERO,
    );
    assert_eq!(removed, 1, "仅故障位之前已枚举的 exec_a 被清扫");
    assert!(!root.join("checkpoints").join("exec_a").exists());
    assert!(root.join("checkpoints").join("exec_b").exists());
    assert!(
        corrupt_dir.exists(),
        "故障位之后的目录不进本轮（漏扫下轮重扫）"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261113-157 回归锁：saved_at 等值时 tie-break 确定性。
// 旧实现 latest() 等值保留 read_dir 先枚举到的（NTFS/ext4 枚举序是平台
// 实现细节）、list() sort_by_key 等值序随枚举漂移。修复后两处都以
// checkpoint id 字典序钉死：同内容同盘恒定同结果。
// ---------------------------------------------------------------------------

#[tokio::test]
async fn latest_tie_is_deterministic_regardless_of_save_order() {
    let (_tmp, store) = make_store();
    // 同 saved_at 两张（id 字典序 zzz > aaa）；两种保存顺序都必须收敛到
    // 同一恢复目标（id 字典序最大者）。
    let early = make_checkpoint("e", "aaa", 0);
    let mut late = make_checkpoint("e", "zzz", 0);
    late.saved_at = early.saved_at;

    store.save(early.clone()).await.unwrap();
    store.save(late.clone()).await.unwrap();
    let latest = store.latest("e").await.unwrap().unwrap();
    assert_eq!(latest.id, "zzz", "等值时 id 字典序大者胜（第一次保存序）");

    // 反向保存序——删掉重来，保证读到的不是上一种顺序的残留。
    store.delete("e", "aaa").await.unwrap();
    store.delete("e", "zzz").await.unwrap();
    store.save(late).await.unwrap();
    store.save(early).await.unwrap();
    let latest = store.latest("e").await.unwrap().unwrap();
    assert_eq!(latest.id, "zzz", "等值时 id 字典序大者胜（反向保存序）");
}

#[tokio::test]
async fn list_tie_is_deterministic_by_id() {
    let (_tmp, store) = make_store();
    let cp_a = make_checkpoint("e", "bbb", 0);
    let mut cp_b = make_checkpoint("e", "aaa", 0);
    cp_b.saved_at = cp_a.saved_at;
    store.save(cp_a).await.unwrap();
    store.save(cp_b).await.unwrap();
    // 新时间戳照常排在等值批次之后。
    store.save(make_checkpoint("e", "ccc", 10)).await.unwrap();

    let metas = store.list("e").await.unwrap();
    let ids: Vec<&str> = metas.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(
        ids,
        vec!["aaa", "bbb", "ccc"],
        "等值批次按 id 字典序，新时间戳殿后"
    );
    assert_eq!(metas[0].saved_at, metas[1].saved_at);
}

// BUG-20261126-101 回归锁：atomic_write 必须委托唯一临时名权威 helper
// （write_file_atomic）。旧自制 tmp+rename 用固定临时名
// `final_path.with_extension(<id>.tmp)`——同 checkpoint id 并发写（多实例
// 同 workspace / 同 id 重试）交错在同一 tmp 上，先完成者的 rename 可把
// 另一方写到一半的半截 JSON 提交成正式 checkpoint。

#[tokio::test]
async fn save_leaves_no_tmp_litter() {
    let (_tmp, store) = make_store();
    store.save(make_checkpoint("e", "cp1", 0)).await.unwrap();
    // 同 id 重存（旧实现固定 tmp 名会复用同名 tmp；新实现唯一临时名）。
    let mut again = make_checkpoint("e", "cp1", 5);
    again
        .context_snapshot
        .variables
        .insert("marker".to_string(), serde_json::json!("second"));
    store.save(again).await.unwrap();
    store.save(make_checkpoint("e", "cp2", 0)).await.unwrap();

    let dir = store.exec_dir("e");
    let leftovers: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "save 后 exec 目录不得残留 .tmp 垃圾: {leftovers:?}"
    );
    // 同 id 重存 = 最后写入者胜，final 文件内容完整可解析。
    let loaded = store.load("e", "cp1").await.unwrap();
    assert_eq!(
        loaded.context_snapshot.variables.get("marker"),
        Some(&serde_json::json!("second")),
    );
}

#[tokio::test]
async fn concurrent_same_id_saves_commit_valid_json() {
    use std::sync::Arc as StdArc;
    let (_tmp, store) = make_store();
    let store = StdArc::new(store);
    // 8 个并发任务写同一 checkpoint id（各带独立 marker）——唯一临时名
    // 结构性保证每个 rename 提交的都是一份完整 JSON（旧固定 tmp 名形态
    // 下交错写可把半截内容提交成 final）。
    let mut handles = Vec::new();
    for i in 0..8 {
        let store = store.clone();
        handles.push(tokio::spawn(async move {
            let mut cp = make_checkpoint("e", "hot", 0);
            cp.context_snapshot
                .variables
                .insert("writer".to_string(), serde_json::json!(i));
            store.save(cp).await
        }));
    }
    for h in handles {
        h.await.unwrap().unwrap();
    }
    let path = store.checkpoint_path("e", "hot");
    let bytes = std::fs::read(&path).expect("final checkpoint file must exist");
    let parsed: Checkpoint =
        serde_json::from_slice(&bytes).expect("committed file must be valid JSON");
    assert_eq!(parsed.id, "hot");
}
