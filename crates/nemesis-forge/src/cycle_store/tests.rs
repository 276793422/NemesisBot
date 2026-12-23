use super::*;
use nemesis_types::forge::CycleStatus;

fn make_cycle(id: &str) -> LearningCycle {
    LearningCycle {
        id: id.into(),
        started_at: chrono::Local::now().to_rfc3339(),
        completed_at: None,
        patterns_found: 2,
        actions_taken: 1,
        status: CycleStatus::Running,
    }
}

#[tokio::test]
async fn test_fm10_load_latest_cycle_returns_newest_by_started_at() {
    // F-: load_latest_cycle must return the newest by started_at, not
    // arbitrary read_dir order (old code used.last() on unordered read_dir).
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    let mut old = make_cycle("old-cycle");
    old.started_at = "2026-01-01T00:00:00+08:00".into();
    let mut new = make_cycle("new-cycle");
    new.started_at = "2026-07-16T12:00:00+08:00".into();

    // Append in REVERSE chronological order to ensure the sort matters.
    store.append(&new).await.unwrap();
    store.append(&old).await.unwrap();

    let latest = store.load_latest_cycle().await.unwrap();
    assert!(latest.is_some());
    assert_eq!(
        latest.unwrap().id,
        "new-cycle",
        "should return the newest by started_at (F-M10)"
    );
}

#[tokio::test]
async fn test_append_and_read() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    let cycle1 = make_cycle("cycle-001");
    let mut cycle2 = make_cycle("cycle-002");
    cycle2.status = CycleStatus::Completed;
    cycle2.completed_at = Some(chrono::Local::now().to_rfc3339());

    store.append(&cycle1).await.unwrap();
    store.append(&cycle2).await.unwrap();

    let cycles = store.read_all().await.unwrap();
    assert_eq!(cycles.len(), 2);
    assert_eq!(cycles[0].id, "cycle-001");
    assert_eq!(cycles[1].id, "cycle-002");
}

#[tokio::test]
async fn test_append_uses_month_directory() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    // 单一 now() 同源：cycle 的 started_at 与断言用的目录/文件名取自同一
    // 时间戳——两个独立 now() 跨月/跨日边界时，断言目录会与实际写入
    // 目录分叉（append 按 started_at 定文件名）。
    let now = chrono::Local::now();
    let mut cycle = make_cycle("month-test");
    cycle.started_at = now.to_rfc3339();
    store.append(&cycle).await.unwrap();

    // Verify month directory structure was created
    let month_dir = dir.path().join(now.format("%Y%m").to_string());
    assert!(month_dir.exists());

    let file_path = month_dir.join(format!("{}.jsonl", now.format("%Y%m%d")));
    assert!(file_path.exists());
}

#[tokio::test]
async fn test_get_latest() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    store.append(&make_cycle("first")).await.unwrap();
    store.append(&make_cycle("second")).await.unwrap();

    let latest = store.get_latest().await.unwrap().unwrap();
    assert_eq!(latest.id, "second");
}

#[tokio::test]
async fn test_load_latest_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    store.append(&make_cycle("a")).await.unwrap();
    store.append(&make_cycle("b")).await.unwrap();
    store.append(&make_cycle("c")).await.unwrap();

    let latest = store.load_latest_cycle().await.unwrap().unwrap();
    assert_eq!(latest.id, "c");
}

#[tokio::test]
async fn test_empty_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    let cycles = store.read_all().await.unwrap();
    assert!(cycles.is_empty());

    let latest = store.get_latest().await.unwrap();
    assert!(latest.is_none());
}

#[tokio::test]
async fn test_read_cycles_with_since_filter() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    // Create an old file manually
    let old_date = chrono::Local::now() - chrono::Duration::days(100);
    let old_month = dir.path().join(old_date.format("%Y%m").to_string());
    std::fs::create_dir_all(&old_month).unwrap();
    let old_cycle = LearningCycle {
        id: "old-cycle".into(),
        started_at: old_date.to_rfc3339(),
        completed_at: None,
        patterns_found: 1,
        actions_taken: 0,
        status: CycleStatus::Completed,
    };
    let old_file = old_month.join(format!("{}.jsonl", old_date.format("%Y%m%d")));
    std::fs::write(
        &old_file,
        format!("{}\n", serde_json::to_string(&old_cycle).unwrap()),
    )
    .unwrap();

    // Create a recent cycle via append
    store.append(&make_cycle("recent-cycle")).await.unwrap();

    // Read all
    let all = store.read_cycles(None).await.unwrap();
    assert_eq!(all.len(), 2);

    // Read since 7 days ago (should only get recent)
    let since = chrono::Local::now() - chrono::Duration::days(7);
    let recent = store.read_cycles(Some(since)).await.unwrap();
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].id, "recent-cycle");
}

#[tokio::test]
async fn test_cleanup_removes_old() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    // Create an old file manually
    let old_date = chrono::Local::now() - chrono::Duration::days(100);
    let old_month = dir.path().join(old_date.format("%Y%m").to_string());
    std::fs::create_dir_all(&old_month).unwrap();
    let old_file = old_month.join(format!("{}.jsonl", old_date.format("%Y%m%d")));
    std::fs::write(&old_file, "test data\n").unwrap();

    // Create a recent file via append
    store.append(&make_cycle("keep-me")).await.unwrap();

    let removed = store.cleanup(30).await.unwrap();
    assert_eq!(removed, 1);
    assert!(!old_file.exists());

    // Recent file should still be readable
    let cycles = store.read_all().await.unwrap();
    assert_eq!(cycles.len(), 1);
    assert_eq!(cycles[0].id, "keep-me");
}

#[tokio::test]
async fn test_cleanup_no_dir() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path().join("nonexistent"));
    let removed = store.cleanup(30).await.unwrap();
    assert_eq!(removed, 0);
}

#[tokio::test]
async fn test_count() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    assert_eq!(store.count().await.unwrap(), 0);

    store.append(&make_cycle("c1")).await.unwrap();
    store.append(&make_cycle("c2")).await.unwrap();
    store.append(&make_cycle("c3")).await.unwrap();

    assert_eq!(store.count().await.unwrap(), 3);
}

#[tokio::test]
async fn test_new_adds_learning_suffix() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::new(dir.path());
    store.append(&make_cycle("test")).await.unwrap();

    // Should have created a "learning" subdirectory
    let learning_dir = dir.path().join("learning");
    assert!(learning_dir.exists());
}

#[tokio::test]
async fn test_read_nonexistent_dir() {
    // tempdir 内的不存在目录——裸 `/nonexistent/...` 在 Windows 上解析到盘根。
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path().join("nonexistent"));
    let cycles = store.read_all().await.unwrap();
    assert!(cycles.is_empty());
}

#[tokio::test]
async fn test_cleanup_keeps_recent() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    store.append(&make_cycle("recent")).await.unwrap();

    // Cleanup with 0 days should remove today's file
    // Actually, 0 days means cutoff is today, so today's file might still be kept
    // depending on exact timestamp. Use 1 day to be safe.
    let _removed = store.cleanup(1).await.unwrap();
    // Recent file should still be readable since it was just created
    let cycles = store.read_all().await.unwrap();
    assert_eq!(cycles.len(), 1);
}

#[tokio::test]
async fn test_read_cycles_ignores_non_jsonl() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    // Create a non-jsonl file in the month directory
    let now = chrono::Local::now();
    let month_dir = dir.path().join(now.format("%Y%m").to_string());
    std::fs::create_dir_all(&month_dir).unwrap();
    std::fs::write(month_dir.join("readme.txt"), "not a cycle").unwrap();

    // Should still work without errors
    let cycles = store.read_all().await.unwrap();
    assert!(cycles.is_empty());
}

#[tokio::test]
async fn test_read_cycles_ignores_malformed_jsonl() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    // Create a valid cycle
    store.append(&make_cycle("valid")).await.unwrap();

    // Append malformed data to the same file
    let now = chrono::Local::now();
    let month_dir = dir.path().join(now.format("%Y%m").to_string());
    let file_path = month_dir.join(format!("{}.jsonl", now.format("%Y%m%d")));
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .open(&file_path)
        .unwrap();
    writeln!(f, "not valid json").unwrap();
    writeln!(f).unwrap();

    // Should still return the valid cycle
    let cycles = store.read_all().await.unwrap();
    assert_eq!(cycles.len(), 1);
    assert_eq!(cycles[0].id, "valid");
}

#[tokio::test]
async fn test_append_multiple_cycles_same_day() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    for i in 0..5 {
        store
            .append(&make_cycle(&format!("cycle-{}", i)))
            .await
            .unwrap();
    }

    let cycles = store.read_all().await.unwrap();
    assert_eq!(cycles.len(), 5);
}

// --- Additional cycle_store tests ---

#[tokio::test]
async fn test_append_single_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    store.append(&make_cycle("single")).await.unwrap();
    let cycles = store.read_all().await.unwrap();
    assert_eq!(cycles.len(), 1);
    assert_eq!(cycles[0].id, "single");
}

#[tokio::test]
async fn test_append_completed_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    let mut cycle = make_cycle("completed");
    cycle.status = CycleStatus::Completed;
    cycle.completed_at = Some(chrono::Local::now().to_rfc3339());
    cycle.patterns_found = 10;
    cycle.actions_taken = 3;
    store.append(&cycle).await.unwrap();
    let loaded = store.read_all().await.unwrap();
    assert_eq!(loaded[0].status, CycleStatus::Completed);
    assert_eq!(loaded[0].patterns_found, 10);
    assert_eq!(loaded[0].actions_taken, 3);
}

#[tokio::test]
async fn test_append_failed_cycle() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    let mut cycle = make_cycle("failed");
    cycle.status = CycleStatus::Failed;
    store.append(&cycle).await.unwrap();
    let loaded = store.read_all().await.unwrap();
    assert_eq!(loaded[0].status, CycleStatus::Failed);
}

#[tokio::test]
async fn test_read_cycles_since_now() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    store.append(&make_cycle("a")).await.unwrap();
    // Since=now should include just-created entries
    let since = chrono::Local::now() - chrono::Duration::seconds(1);
    let cycles = store.read_cycles(Some(since)).await.unwrap();
    assert_eq!(cycles.len(), 1);
}

#[tokio::test]
async fn test_read_cycles_future_since() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    store.append(&make_cycle("a")).await.unwrap();
    // Since=future should return empty
    let future = chrono::Local::now() + chrono::Duration::days(1);
    let cycles = store.read_cycles(Some(future)).await.unwrap();
    assert!(cycles.is_empty());
}

#[tokio::test]
async fn test_load_latest_cycle_empty() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    let result = store.load_latest_cycle().await.unwrap();
    assert!(result.is_none());
}

#[tokio::test]
async fn test_count_empty() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    assert_eq!(store.count().await.unwrap(), 0);
}

#[tokio::test]
async fn test_count_after_multiple_appends() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    for i in 0..10 {
        store
            .append(&make_cycle(&format!("c-{}", i)))
            .await
            .unwrap();
    }
    assert_eq!(store.count().await.unwrap(), 10);
}

#[tokio::test]
async fn test_cleanup_large_number_old_files() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    // Create multiple old files
    for i in 0..5 {
        let old_date = chrono::Local::now() - chrono::Duration::days(100 + i);
        let old_month = dir.path().join(old_date.format("%Y%m").to_string());
        std::fs::create_dir_all(&old_month).unwrap();
        let old_file = old_month.join(format!("{}.jsonl", old_date.format("%Y%m%d")));
        std::fs::write(&old_file, "old data\n").unwrap();
    }

    let removed = store.cleanup(30).await.unwrap();
    assert_eq!(removed, 5);
}

#[tokio::test]
async fn test_cycle_json_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    let mut cycle = make_cycle("json-test");
    cycle.status = CycleStatus::Completed;
    cycle.completed_at = Some("2026-05-09T12:00:00Z".to_string());
    cycle.patterns_found = 42;
    cycle.actions_taken = 7;

    store.append(&cycle).await.unwrap();
    let loaded = store.read_all().await.unwrap();
    assert_eq!(loaded.len(), 1);
    let c = &loaded[0];
    assert_eq!(c.id, "json-test");
    assert_eq!(c.status, CycleStatus::Completed);
    assert_eq!(c.patterns_found, 42);
    assert_eq!(c.actions_taken, 7);
    assert_eq!(c.completed_at, Some("2026-05-09T12:00:00Z".to_string()));
}

#[tokio::test]
async fn test_from_base_creates_correct_path() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path().join("custom"));
    store.append(&make_cycle("test")).await.unwrap();
    // Should have created custom/ directory
    assert!(dir.path().join("custom").exists());
}

#[tokio::test]
async fn test_new_creates_learning_subdir() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::new(dir.path());
    store.append(&make_cycle("test")).await.unwrap();
    assert!(dir.path().join("learning").exists());
}

#[tokio::test]
async fn test_cleanup_does_not_remove_recent() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    for i in 0..3 {
        store
            .append(&make_cycle(&format!("keep-{}", i)))
            .await
            .unwrap();
    }
    let removed = store.cleanup(1).await.unwrap();
    assert_eq!(removed, 0);
    let cycles = store.read_all().await.unwrap();
    assert_eq!(cycles.len(), 3);
}

#[tokio::test]
async fn test_read_cycles_preserves_order() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    store.append(&make_cycle("first")).await.unwrap();
    store.append(&make_cycle("second")).await.unwrap();
    store.append(&make_cycle("third")).await.unwrap();
    let cycles = store.read_all().await.unwrap();
    assert_eq!(cycles[0].id, "first");
    assert_eq!(cycles[1].id, "second");
    assert_eq!(cycles[2].id, "third");
}

#[tokio::test]
async fn test_read_cycles_skips_stray_files_and_notes() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    store.append(&make_cycle("real")).await.unwrap();

    // Stray FILE at the base dir level (not a month directory) must be skipped.
    tokio::fs::write(dir.path().join("stray.txt"), "not a dir")
        .await
        .unwrap();
    // Non-.jsonl file inside the month directory must be skipped.
    let month_dir = dir
        .path()
        .read_dir()
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.path().is_dir())
        .unwrap()
        .path();
    tokio::fs::write(month_dir.join("notes.txt"), "notes")
        .await
        .unwrap();
    // Blank and malformed JSONL lines are skipped.
    let jsonl = month_dir
        .read_dir()
        .unwrap()
        .filter_map(|e| e.ok())
        .find(|e| e.file_name().to_string_lossy().ends_with(".jsonl"))
        .unwrap()
        .path();
    // 追加（不是覆盖）脏行——真 cycle 的 jsonl 行必须保留，才验证 skip 逻辑。
    // tokio::fs::write 会整文件替换，之前写成 write 导致真 cycle 被抹掉、读回 0 条。
    let mut f = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&jsonl)
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut f, b"\n   \nnot-json\n")
        .await
        .unwrap();

    let cycles = store.read_cycles(None).await.unwrap();
    assert_eq!(cycles.len(), 1);
    assert_eq!(cycles[0].id, "real");
}

#[tokio::test]
async fn test_cleanup_skips_non_jsonl_and_stray_entries() {
    let dir = tempfile::tempdir().unwrap();

    // An old dated jsonl file (2020) plus non-jsonl files at both levels.
    let old_month = dir.path().join("202001");
    tokio::fs::create_dir_all(&old_month).await.unwrap();
    tokio::fs::write(old_month.join("20200101.jsonl"), "{}\n")
        .await
        .unwrap();
    tokio::fs::write(old_month.join("notes.txt"), "notes")
        .await
        .unwrap();
    tokio::fs::write(dir.path().join("stray.bin"), "x")
        .await
        .unwrap();

    let store = CycleStore::from_base(dir.path());
    let removed = store.cleanup(1).await.unwrap();
    // Only the old.jsonl file is removed; notes.txt and the stray file stay.
    assert_eq!(removed, 1);
    assert!(!old_month.join("20200101.jsonl").exists());
    assert!(old_month.join("notes.txt").exists());
    assert!(dir.path().join("stray.bin").exists());
}

#[tokio::test]
async fn test_append_malformed_started_at_falls_back_instead_of_panicking() {
    // Regression lock (BUG-20261109-018): 旧代码 `&date_str_clean[..6]` 在
    // 畸形 started_at 下越界 panic（如 "---------X" → clean "X" 仅 1 字节），
    // 含 '/' 时还会 join 出计划外嵌套目录。守卫升级后畸形值整体回落
    // 19700101，与 get(..10) 既有 fallback 语义一致。
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    // "20261109"（8 字节短串）旧代码同样落 fallback——get(..10) 对 len<10
    // 越界返回 None，与 panic 无关；真正走正常臂的是 RFC3339 十字节形态。
    for malformed in ["---------X", "abc", "a/b/c/d/e/f", "2026-11-0", "20261109"] {
        let mut cycle = make_cycle("malformed");
        cycle.started_at = malformed.into();
        store
            .append(&cycle)
            .await
            .unwrap_or_else(|e| panic!("started_at={malformed:?} append must not fail: {e}"));
    }

    // 全部落入 fallback 文件（get(..10) 对 len<10 或 clean 非 8 位数字都
    // 归一 19700101；"20261109" 8 字节短串旧代码同样走 fallback）。
    assert!(
        dir.path().join("197001/19700101.jsonl").exists(),
        "malformed started_at must fall back to 19700101 file"
    );
    // 目录形状不逃逸：base 下不出现计划外的子目录链（a/、2026- 等）。
    let mut month_entries = tokio::fs::read_dir(dir.path()).await.unwrap();
    let mut months = Vec::new();
    while let Some(e) = month_entries.next_entry().await.unwrap() {
        months.push(e.file_name().to_string_lossy().to_string());
    }
    months.sort();
    assert_eq!(months, vec!["197001"], "no stray nested dirs");

    // 正常臂对照：RFC3339 十字节形态 → 8 位 clean 数字 → 正常路径。
    let normal = make_cycle("normal");
    store.append(&normal).await.unwrap();
    let today = chrono::Local::now().format("%Y%m%d").to_string();
    assert!(
        dir.path()
            .join(&today[..6])
            .join(format!("{today}.jsonl"))
            .exists(),
        "RFC3339 started_at must take the normal path"
    );
}

#[tokio::test]
async fn bug140_load_latest_cycle_mixed_offset_compares_instants() {
    // BUG-20261118-140：load_latest_cycle 旧代码对 started_at 裸字符串
    // 排序（064 同族横扫漏点）。带本地 offset 的 RFC3339 在跨 DST/时区
    // 变更后同批混存不同 offset 形态，字面序 ≠ 真实时刻序——
    // "01:30+00:00"（=01:30Z）实际晚于 "09:00+09:00"（=00:00Z），字面序
    // 却相反。现复用 pattern::rfc3339_order 解析比较，返回真实最新。
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());

    let mut earlier_instant = make_cycle("tz-earlier");
    earlier_instant.started_at = "2026-01-02T09:00:00+09:00".into(); // = 00:00Z
    let mut later_instant = make_cycle("tz-later");
    later_instant.started_at = "2026-01-02T01:30:00+00:00".into(); // = 01:30Z

    // 先写字面序更小、时刻更晚的，再写字面序更大、时刻更早的——
    // 裸字符串排序在此数据形态上必返回 tz-earlier（假最新）。
    store.append(&later_instant).await.unwrap();
    store.append(&earlier_instant).await.unwrap();

    let latest = store.load_latest_cycle().await.unwrap().unwrap();
    assert_eq!(
        latest.id, "tz-later",
        "must compare parsed instants, not string order"
    );
}

#[tokio::test]
async fn bug145_cleanup_continues_past_unremovable_entry() {
    // BUG-20261118-145：单文件删除失败不得中断 sweep。目录伪装成
    // .jsonl（remove_file 全平台失败：Unix EISDIR / Windows 拒绝访问，
    // 等价于 AV/索引器瞬时句柄占用）时，旧代码 `?` 硬上浮 Err——本轮
    // 余下旧文件全部漏删且 caller（run_cleanup_cycle 的 `if let Ok(..)`）
    // 静默吞。现逐文件容错：真旧文件照删、毒条目留在原地、整体 Ok。
    let dir = tempfile::tempdir().unwrap();
    let month = dir.path().join("202001");
    tokio::fs::create_dir_all(&month).await.unwrap();
    let poison = month.join("20200101.jsonl");
    tokio::fs::create_dir(&poison).await.unwrap();
    let real_old = month.join("20200102.jsonl");
    tokio::fs::write(&real_old, "{}\n").await.unwrap();

    let store = CycleStore::from_base(dir.path());
    let removed = store
        .cleanup(1)
        .await
        .expect("cleanup must not hard-fail on one unremovable entry");
    assert_eq!(removed, 1, "the real old file must still be swept");
    assert!(!real_old.exists());
    assert!(
        poison.exists(),
        "poison dir entry stays (remove_file cannot take directories)"
    );
}

/// BUG-20261205-071 红证锁（Windows）：AV/索引器形态——外部线程以
/// share_mode(0) 独占句柄持有过期清扫文件 ~400ms；cleanup 的 fsutil
/// 退避重试窗（~4.4s）内等句柄释放后删净被持有文件与对照文件。
/// 修复前裸单发删除撞独占句柄必败，被持文件残留（removed==1）。
#[cfg(windows)]
#[tokio::test]
async fn bug071_cleanup_survives_transient_handle_hold() {
    let dir = tempfile::tempdir().unwrap();
    let old_date = chrono::Local::now() - chrono::Duration::days(100);
    let month = dir.path().join(old_date.format("%Y%m").to_string());
    std::fs::create_dir_all(&month).unwrap();
    let held = month.join(format!("{}.jsonl", old_date.format("%Y%m%d")));
    std::fs::write(&held, "held\n").unwrap();
    // 对照：同目录第二个过期文件无句柄，直接删（钩住「全删不了」形态）。
    let free_date = old_date - chrono::Duration::days(1);
    let free = month.join(format!("{}.jsonl", free_date.format("%Y%m%d")));
    std::fs::write(&free, "free\n").unwrap();

    let held_path = held.clone();
    let holder = std::thread::spawn(move || {
        use std::os::windows::fs::OpenOptionsExt;
        let f = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&held_path)
            .expect("open exclusive handle");
        std::thread::sleep(std::time::Duration::from_millis(400));
        drop(f);
    });
    // 先等句柄确实建立再起清扫（spill s9 同款纪律——防红证失效形态）。
    std::thread::sleep(std::time::Duration::from_millis(150));

    let store = CycleStore::from_base(dir.path());
    let removed = store.cleanup(30).await.unwrap();
    holder.join().unwrap();
    assert_eq!(removed, 2, "held file via retry, free file directly");
    assert!(!held.exists(), "held expired file must be gone after sweep");
    assert!(!free.exists());
}

// BUG-20261222-006：撕裂尾读侧——单月文件撕裂不毒化 read_all 整体（修复前
// 严格 read_to_string 一个坏月 = 全历史 Err）。
#[tokio::test]
async fn torn_multibyte_tail_read_all_loads_healthy_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let store = CycleStore::from_base(dir.path());
    // 单一 now 同源（test_append_uses_month_directory 同款纪律）。
    let now = chrono::Local::now();
    let mut cycle = make_cycle("healthy");
    cycle.started_at = now.to_rfc3339();
    store.append(&cycle).await.unwrap();

    let month_file = dir
        .path()
        .join(now.format("%Y%m").to_string())
        .join(format!("{}.jsonl", now.format("%Y%m%d")));
    {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&month_file)
            .unwrap();
        f.write_all(b"{\"id\":\"\xE5").unwrap();
    }

    let store2 = CycleStore::from_base(dir.path());
    let all = store2.read_all().await.unwrap();
    assert_eq!(all.len(), 1, "撕裂尾只损失自身，完好月份内容照常加载");
    assert_eq!(all[0].id, "healthy");
}

// BUG-20261222-019：写侧不逐条补尾（BUG-20261222-012 同判据——多写者
// 热路径补尾竞态）。崩溃残留尾行使其后第一条 append 粘行：该物理行
// parse 失败由读端 decode_jsonl_lines 隔离丢弃（只损失粘住的一条），
// 其后 cycle 全部完好。
#[tokio::test]
async fn append_after_torn_tail_glue_loss_is_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let now = chrono::Local::now();
    let month_file = dir
        .path()
        .join(now.format("%Y%m").to_string())
        .join(format!("{}.jsonl", now.format("%Y%m%d")));
    std::fs::create_dir_all(month_file.parent().unwrap()).unwrap();
    // 手工布景：好一行 + 无换行撕裂尾。
    let mut bytes = serde_json::to_string(&make_cycle("healthy"))
        .unwrap()
        .into_bytes();
    bytes.push(b'\n');
    bytes.extend_from_slice(b"{\"id\":\"\xE5");
    std::fs::create_dir_all(month_file.parent().unwrap()).unwrap();
    std::fs::write(&month_file, &bytes).unwrap();

    let store = CycleStore::from_base(dir.path());
    let mut fresh = make_cycle("fresh");
    fresh.started_at = now.to_rfc3339();
    store.append(&fresh).await.unwrap();
    let mut fresh2 = make_cycle("fresh2");
    fresh2.started_at = now.to_rfc3339();
    store.append(&fresh2).await.unwrap();

    let all = store.read_all().await.unwrap();
    assert_eq!(all.len(), 2, "粘行只损失粘住的一条，其余 cycle 完好");
    assert_eq!(all[0].id, "healthy");
    assert_eq!(all[1].id, "fresh2");
}
