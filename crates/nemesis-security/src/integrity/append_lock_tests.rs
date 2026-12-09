//! 跨进程并发 append 断链（BUG-20261206-081）回归锁。
//!
//! 历史缺陷：append_lock 只串行本进程——gateway 与 headless run 并存（有意
//! 支持的部署形态）时两个进程各自 load_segments 到同一链尾，各以同一 prev
//! 落盘 ⇒ 第二个写者事件 prev ≠ 盘上前一行，verify 恒红（实机复现）。
//! 修复 = 跨进程文件锁（audit_chain.lock，fd-lock 排他）+ 锁内盘上状态
//! 对齐（align_memory_with_disk_locked：采纳外部推进 / fail-closed 拒绝）。
//!
//! 双实例在同一进程内构造（同进程不同句柄，fd-lock 同样真实互斥——Windows
//! LockFileEx 按句柄、Unix flock 按 open-file-description），语义与双进程
//! 等价且可断言。

use super::*;

fn chain_config(dir: &std::path::Path, max_per_seg: u64) -> AuditChainConfig {
    AuditChainConfig {
        storage_path: dir.join("audit.jsonl"),
        max_events_per_segment: max_per_seg,
        ..Default::default()
    }
}

/// 收集盘上全部可解析事件（主文件 + `_seg` 段文件按序）——与 export 的
/// 遍历语义一致，独立于 AuditChain 私有方法（防被测实现自证）。
fn read_all_disk_events(storage_path: &std::path::Path) -> Vec<AuditEvent> {
    let parent = storage_path.parent().unwrap_or(std::path::Path::new("."));
    let stem = storage_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "audit_chain".to_string());
    let mut files: Vec<PathBuf> = Vec::new();
    if storage_path.exists() {
        files.push(storage_path.to_path_buf());
    }
    if let Ok(entries) = std::fs::read_dir(parent) {
        let mut segs: Vec<PathBuf> = entries
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                n.starts_with(&stem) && n.contains("_seg")
            })
            .map(|e| e.path())
            .collect();
        segs.sort();
        files.extend(segs);
    }
    let mut events = Vec::new();
    for p in files {
        if let Ok(content) = std::fs::read_to_string(&p) {
            for line in content.lines() {
                if let Ok(ev) = serde_json::from_str::<AuditEvent>(line) {
                    events.push(ev);
                }
            }
        }
    }
    events
}

/// 双实例交替 append（模拟 gateway 与 headless run 同窗交错）：链必须全程
/// 连续——修复前 B 以内存尾（与 A 相同的旧尾）作 prev 落盘，第 3 行必断。
#[test]
fn test_two_instances_alternating_appends_chain_continuous() {
    let dir = tempfile::tempdir().unwrap();
    let a = AuditChain::new(chain_config(dir.path(), 100_000));
    let b = AuditChain::new(chain_config(dir.path(), 100_000));
    a.load_segments().unwrap();
    b.load_segments().unwrap();

    for i in 0..3 {
        a.append(
            "file_read",
            "read_file",
            "u",
            "gateway",
            &format!("/a{i}"),
            "allowed",
            "ra",
        )
        .unwrap();
        b.append(
            "file_read",
            "read_file",
            "u",
            "run",
            &format!("/b{i}"),
            "allowed",
            "rb",
        )
        .unwrap();
    }

    let events = read_all_disk_events(&dir.path().join("audit.jsonl"));
    assert_eq!(events.len(), 6, "双实例 6 笔全部落盘且可解析");
    assert!(
        AuditChain::verify_chain(&events),
        "跨进程交错后链必须连续（BUG-20261206-081 修复前第 3 行 prev 必断）"
    );
}

/// 落后实例（未 load_segments 就 append）必须采纳盘上链尾续链，而非以
/// genesis 尾写悬挂 prev。对应实机形态：gateway 已跑一段，headless run
/// 冷启动首笔审计事件。
#[test]
fn test_stale_instance_adopts_disk_tail_without_load() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let a = AuditChain::new(chain_config(dir.path(), 100_000));
    let e1 = a
        .append(
            "file_read",
            "read_file",
            "u",
            "gateway",
            "/x1",
            "allowed",
            "r",
        )
        .unwrap();
    let e2 = a
        .append(
            "file_read",
            "read_file",
            "u",
            "gateway",
            "/x2",
            "allowed",
            "r",
        )
        .unwrap();

    let b = AuditChain::new(chain_config(dir.path(), 100_000)); // 无 load = 内存尾 genesis
    let e3 = b
        .append("file_read", "read_file", "u", "run", "/x3", "allowed", "r")
        .unwrap();

    assert_eq!(
        e3.prev_hash, e2.hash,
        "落后实例必须采纳盘上链尾作 prev（而非 genesis 悬挂）"
    );
    let events = read_all_disk_events(&path);
    assert_eq!(events.len(), 3);
    assert!(AuditChain::verify_chain(&events));
    assert_eq!(e1.hash, events[0].hash);
}

/// 外部轮转采纳：A 在 B load 之后追加触发段轮转（seg2 文件已在盘上），
/// B 的段游标落后于盘上最高段——对齐必须把游标跳到 seg2 并从其链尾续写，
/// 跨段链连续（BUG-20261120-001 段游标语义在跨进程形态下同样成立）。
#[test]
fn test_external_rotation_adopted_and_chain_continuous() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let a = AuditChain::new(chain_config(dir.path(), 3));
    let b = AuditChain::new(chain_config(dir.path(), 3));
    a.load_segments().unwrap();
    b.load_segments().unwrap();

    // A 追加 5 笔：第 3 笔后轮转（seg1=3 行），第 4/5 笔落 seg2（文件已存在）。
    for i in 0..5 {
        a.append(
            "file_read",
            "read_file",
            "u",
            "gateway",
            &format!("/r{i}"),
            "allowed",
            "r",
        )
        .unwrap();
    }
    assert_eq!(a.segment_count(), 2, "A 已轮转到段 2");

    // B 内存段游标仍为 1——必须采纳盘上游标 2 + seg2 链尾。eb 本身落
    // seg2（采纳后写入）；写入使 seg2 计数达上限（2+1 ≥ 3）→ 随即轮转
    // 到段 3（进程内正常轮转语义，非对齐回滚）。
    let eb = b
        .append("file_read", "read_file", "u", "run", "/rb", "allowed", "r")
        .unwrap();
    assert_eq!(b.segment_count(), 3, "采纳 seg2 写入后达上限再轮转");
    let seg2 = std::fs::read_to_string(dir.path().join("audit_seg0002.jsonl")).unwrap();
    assert_eq!(
        seg2.lines().count(),
        3,
        "B 的事件必须落在采纳的 seg2（游标采纳行为面）"
    );
    let events = read_all_disk_events(&path);
    assert_eq!(events.len(), 6);
    assert!(AuditChain::verify_chain(&events), "跨段续链必须连续");
    assert_eq!(
        eb.prev_hash, events[4].hash,
        "B 的事件必须链到 A 在 seg2 的最后一笔"
    );
}

/// 双实例并发（两线程同时 append）：文件锁互斥下无丢笔、无断链——
/// 修复前两线程各自以同一 prev 落盘是必然交错断链。
#[test]
fn test_interleaved_threads_appends_all_continuous() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let cfg = chain_config(dir.path(), 100_000);
    let a = std::sync::Arc::new(AuditChain::new(cfg.clone()));
    let b = std::sync::Arc::new(AuditChain::new(cfg));
    a.load_segments().unwrap();
    b.load_segments().unwrap();

    let h1 = {
        let chain = a.clone();
        std::thread::spawn(move || {
            for i in 0..25 {
                chain
                    .append(
                        "file_read",
                        "read_file",
                        "u",
                        "t1",
                        &format!("/t1_{i}"),
                        "allowed",
                        "r",
                    )
                    .unwrap();
            }
        })
    };
    let h2 = {
        let chain = b.clone();
        std::thread::spawn(move || {
            for i in 0..25 {
                chain
                    .append(
                        "file_read",
                        "read_file",
                        "u",
                        "t2",
                        &format!("/t2_{i}"),
                        "allowed",
                        "r",
                    )
                    .unwrap();
            }
        })
    };
    h1.join().unwrap();
    h2.join().unwrap();

    let events = read_all_disk_events(&path);
    assert_eq!(events.len(), 50, "50 笔全部落盘（无丢笔）");
    assert!(AuditChain::verify_chain(&events), "并发交错后链必须连续");
}

/// fail-closed：盘上链被外部整链清除（段文件消失）而内存仍持有事件数——
/// 拒绝追加（把内存尾写到空文件上 = 悬挂 prev），由 append_or_observe
/// 降级登记可观测。
#[test]
fn test_append_fail_closed_when_chain_cleared() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audit.jsonl");
    let a = AuditChain::new(chain_config(dir.path(), 100_000));
    a.append(
        "file_read",
        "read_file",
        "u",
        "gateway",
        "/c1",
        "allowed",
        "r",
    )
    .unwrap();
    a.append(
        "file_read",
        "read_file",
        "u",
        "gateway",
        "/c2",
        "allowed",
        "r",
    )
    .unwrap();
    assert_eq!(a.total_event_count(), 2);

    // 外部整链清除（段文件删掉；锁文件与链目录无关收）。
    std::fs::remove_file(&path).unwrap();

    let err = a
        .append(
            "file_read",
            "read_file",
            "u",
            "gateway",
            "/c3",
            "allowed",
            "r",
        )
        .unwrap_err();
    assert!(
        err.contains("fail-closed"),
        "整链被清必须 fail-closed 拒绝追加，实得: {err}"
    );
    // 事件未入盘（无复活文件），内存计数不推进。
    assert!(!path.exists(), "被拒事件不得落盘");
    assert_eq!(a.total_event_count(), 2, "被拒事件不计入内存链");
}
