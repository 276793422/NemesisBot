//! record 模块测试（批 C）：assemble 去重/省略计数/job_id、GateResult
//! snake_case 往返、commit 原子写、RecordSink reserve/prune/盘上 seed。

use super::*;
use std::fs;

fn rec_via_assemble(gate: GateResult, entries: &[&str], full_omitted: u32) -> EventRecord {
    let entries: Vec<String> = entries.iter().map(|s| s.to_string()).collect();
    assemble(
        7,
        1_000,
        gate,
        "r",
        "fs",
        "agent:main:session:t",
        3,
        "变化 {paths} 共 3",
        &entries,
        full_omitted,
        true,
        None,
    )
}

#[test]
fn gate_result_snake_case_roundtrip() {
    let cases = [
        (GateResult::Delivered, "\"delivered\""),
        (GateResult::DroppedCooldown, "\"dropped_cooldown\""),
        (GateResult::DroppedHourly, "\"dropped_hourly\""),
        (GateResult::DroppedGlobal, "\"dropped_global\""),
        (GateResult::DroppedDelivery, "\"dropped_delivery\""),
    ];
    for (v, wire) in cases {
        assert_eq!(serde_json::to_string(&v).unwrap(), wire);
        let back: GateResult = serde_json::from_str(wire).unwrap();
        assert_eq!(back, v);
    }
}

#[test]
fn assemble_dedupes_fs_entries_and_counts_omitted() {
    let rec = rec_via_assemble(
        GateResult::Delivered,
        &["a.txt", "a.txt", "b.txt", "a.txt"],
        2,
    );
    assert_eq!(rec.extra.paths, vec!["a.txt", "b.txt"]);
    // 去重只折叠条目，不吞计数——诚实总量 3 + MergeBuffer 侧省略 2
    assert_eq!(rec.count, 3);
    assert_eq!(rec.extra.omitted, 2);
    assert_eq!(rec.full_payload, "a.txt\nb.txt");
    assert_eq!(rec.version, RECORD_VERSION);
    assert_eq!(rec.seq, 7);
    assert_eq!(rec.ts_ms, 1_000);
    assert_eq!(rec.rule_id, "r");
    assert_eq!(rec.kind, "fs");
    assert_eq!(rec.session_key, "agent:main:session:t");
    assert_eq!(rec.gate_result, GateResult::Delivered);
    assert_eq!(rec.extra.job_id, None);
}

#[test]
fn assemble_proc_keeps_duplicate_entries_and_job_id() {
    let entries = vec!["line1".to_string(), "line1".to_string()];
    let rec = assemble(
        1,
        2,
        GateResult::Delivered,
        "p",
        "proc",
        "agent:main:session:t",
        2,
        "行1\n行1",
        &entries,
        0,
        false,
        Some(42),
    );
    // proc 逐事件原文不去重：相同载荷是不同事件
    assert_eq!(rec.extra.paths, vec!["line1", "line1"]);
    assert_eq!(rec.extra.omitted, 0);
    assert_eq!(rec.extra.job_id, Some(42));
    assert_eq!(rec.full_payload, "line1\nline1");
}

#[test]
fn assemble_caps_entries_at_max_with_omitted_honesty() {
    // MergeBuffer 侧 cap 同值（256），此处直灌 300 条验证双层防御的第二层
    let entries: Vec<String> = (0..300).map(|i| format!("e{i}")).collect();
    let rec = assemble(
        1,
        2,
        GateResult::DroppedHourly,
        "r",
        "fs",
        "s",
        300,
        "sum",
        &entries,
        0,
        false,
        None,
    );
    assert_eq!(rec.extra.paths.len(), MAX_ENTRIES_PER_RECORD);
    assert_eq!(rec.extra.omitted, 44);
}

#[test]
fn commit_writes_and_reads_back() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("r").join("123_45.json");
    let rec = rec_via_assemble(GateResult::DroppedGlobal, &["a.txt"], 0);
    commit(&path, &rec).unwrap();
    let raw = fs::read_to_string(&path).unwrap();
    // snake_case wire 形态（消费方可 grep 的字段名）
    assert!(raw.contains("\"gate_result\": \"dropped_global\""));
    assert!(raw.contains("\"full_payload\""));
    let back: EventRecord = serde_json::from_str(&raw).unwrap();
    assert_eq!(back, rec);
    // 无 tmp 残片
    let tmp = path.with_extension("tmp");
    assert!(!tmp.exists());
}

#[test]
fn reserve_disabled_is_none() {
    let mut sink = RecordSink::disabled();
    assert!(!sink.enabled());
    assert!(sink.reserve("r", 1).is_none());
}

#[test]
fn reserve_yields_monotonic_seq_and_stable_path_shape() {
    let dir = tempfile::tempdir().unwrap();
    let mut sink = RecordSink::new(dir.path());
    let (s1, p1) = sink.reserve("r1", 100).unwrap();
    let (s2, p2) = sink.reserve("r1", 200).unwrap();
    assert_eq!((s1, s2), (1, 2));
    let want1 = dir.path().join("r1").join("100_1.json");
    assert_eq!(p1, want1);
    assert_eq!(p2, dir.path().join("r1").join("200_2.json"));
}

#[test]
fn reserve_sanitizes_rule_dir_segment() {
    let dir = tempfile::tempdir().unwrap();
    let mut sink = RecordSink::new(dir.path());
    // 路径逃逸面：`../evil` / `a/b` / 空串全部折叠为安全目录段
    let (_, p) = sink.reserve("../evil", 5).unwrap();
    assert_eq!(p, dir.path().join(".._evil").join("5_1.json"));
    let (_, p) = sink.reserve("a/b", 6).unwrap();
    assert_eq!(p, dir.path().join("a_b").join("6_2.json"));
    let (_, p) = sink.reserve("", 7).unwrap();
    assert_eq!(p, dir.path().join("_").join("7_3.json"));
    // BUG-20261212-037 回归锁：纯点形态（白名单放行 '.' 的唯一危险存活形
    // 态——'/' 已折叠使斜杠越权不可达，但 `..` 整段存活 → root.join("..")
    // 逃出 events 根一级）。"." / ".." 必须折 `_`。
    let (_, p) = sink.reserve("..", 8).unwrap();
    assert_eq!(p, dir.path().join("_").join("8_4.json"));
    let (_, p) = sink.reserve(".", 9).unwrap();
    assert_eq!(p, dir.path().join("_").join("9_5.json"));
}

#[test]
fn sink_prunes_to_keep_last_100_with_disk_seed() {
    let dir = tempfile::tempdir().unwrap();
    // 第一进程：写 100 条
    {
        let mut sink = RecordSink::new(dir.path());
        for i in 0..100u64 {
            let (seq, path) = sink.reserve("r", 1_000 + i).unwrap();
            let rec = rec_via_assemble(GateResult::Delivered, &[], 0);
            commit(&path, &rec).unwrap();
            assert_eq!(seq, i + 1);
        }
    }
    let rule_dir = dir.path().join("r");
    assert_eq!(fs::read_dir(&rule_dir).unwrap().count(), 100);
    // 第二进程（新 sink，同 root）：seed 盘上 100 条 → 本条登记后 prune 最老
    let mut sink = RecordSink::new(dir.path());
    let (_, p) = sink.reserve("r", 9_999).unwrap();
    commit(&p, &rec_via_assemble(GateResult::Delivered, &[], 0)).unwrap();
    let mut names: Vec<String> = fs::read_dir(&rule_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names.len(), 100, "keep-last-100 across restart");
    assert!(!names.contains(&"1000_1.json".to_string()), "oldest pruned");
    assert!(names.contains(&"9999_101.json".to_string()));
    // 外来文件（非本族命名）不被清理也不被计数
    fs::write(rule_dir.join("foreign.txt"), "x").unwrap();
    let mut sink = RecordSink::new(dir.path());
    let (_, p) = sink.reserve("r", 10_000).unwrap();
    commit(&p, &rec_via_assemble(GateResult::Delivered, &[], 0)).unwrap();
    assert!(rule_dir.join("foreign.txt").exists());
    assert_eq!(fs::read_dir(&rule_dir).unwrap().count(), 101); // 100 记录 + foreign.txt
}
