use super::*;

#[test]
fn test_safe_key_conversion() {
    // v3 双根感知：平面 sanitize 公式只服务不分配档——legacy 键
    // （`agent:{x}:session:legacy`）逐段 ':' → '_' 落平面 .jsonl；分配档键
    // 落 v3 树（键形不参与文件名，home 内固定名 chat_log.jsonl）。
    let flat = log_path("agent:main:session:legacy");
    assert!(flat.to_string_lossy().contains("agent_main_session_legacy"));
    assert!(flat.to_string_lossy().ends_with(".jsonl"));
    let tree = log_path("agent:main:main");
    assert_eq!(
        tree.file_name().unwrap().to_string_lossy(),
        "chat_log.jsonl",
        "tree form uses the fixed home filename: {tree:?}"
    );
    assert_eq!(
        tree.parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy(),
        "home",
        "tree form lands inside a session home: {tree:?}"
    );
}

#[test]
fn test_read_nonexistent() {
    let (msgs, total, has_more, oldest) = read_chat_log("test:nonexistent:session", 10, None);
    assert!(msgs.is_empty());
    assert_eq!(total, 0);
    assert!(!has_more);
    assert_eq!(oldest, 0);
}

#[test]
fn test_append_with_model_round_trip() {
    let key = "test:model-badge:roundtrip";
    delete_chat_log(key); // clean slate

    // user row: no model. assistant row: with model badge.
    append_chat_log_with_model(key, "user", "hi", None);
    append_chat_log_with_model(
        key,
        "assistant",
        "hello back",
        Some("deepseek/deepseek-v4-flash"),
    );

    let (msgs, total, _, _) = read_chat_log(key, 10, None);
    assert_eq!(total, 2);
    assert_eq!(msgs.len(), 2);
    // user row has no model field.
    assert_eq!(msgs[0]["role"].as_str(), Some("user"));
    assert!(msgs[0].get("model").is_none());
    // assistant row carries the model badge.
    assert_eq!(msgs[1]["role"].as_str(), Some("assistant"));
    assert_eq!(
        msgs[1]["model"].as_str(),
        Some("deepseek/deepseek-v4-flash")
    );

    // Legacy append_chat_log (model=None) writes no model field → backward compat.
    append_chat_log(key, "assistant", "legacy-no-model");
    let (msgs2, _, _, _) = read_chat_log(key, 10, None);
    let last = msgs2.last().unwrap();
    assert_eq!(last["content"].as_str(), Some("legacy-no-model"));
    assert!(last.get("model").is_none());

    delete_chat_log(key); // cleanup
}

/// Single-source-of-truth row predicate (2026-08-25 fork-fix round): the
/// fork's chat_log projection and the turns endpoint's `end_preview` MUST
/// use the same rule, or the dialog preview would disagree with what the
/// fork actually ends on. Pin it here.
#[test]
fn test_is_projected_chat_row() {
    use super::is_projected_chat_row;
    assert!(is_projected_chat_row("user", "anything"));
    assert!(is_projected_chat_row("user", "")); // user rows always project
    assert!(is_projected_chat_row("assistant", "reply"));
    assert!(!is_projected_chat_row("assistant", "")); // tool_calls intermediate
    assert!(!is_projected_chat_row("assistant", "   \n ")); // whitespace-only
    assert!(!is_projected_chat_row("tool", "result"));
    assert!(!is_projected_chat_row("system", "prompt"));
}

/// 回退注记行 round-trip + 谓词三态（2026-12-31 回退注记持久面批）：
/// system 角色 + note_kind=rewind 标记；读侧谓词对注记行 true、普通行/缺键
/// 行 false（宽容：缺键不炸）。
#[test]
fn test_append_rewind_note_round_trip() {
    let key = "test:rewind-note:roundtrip";
    delete_chat_log(key);

    // 谓词三态：普通行 false。
    append_chat_log(key, "user", "hello");
    let (rows, total, _, _) = read_chat_log(key, 10, None);
    assert_eq!(total, 1);
    assert!(!row_is_rewind_note(&rows[0]));

    // 注记行：system + note_kind=rewind，content 直通；谓词 true。
    append_rewind_note(key, "已回退：撤掉 2 条消息；文件回滚：写 1 / 删 0");
    let (rows, total, _, _) = read_chat_log(key, 10, None);
    assert_eq!(total, 2);
    let note = rows.last().unwrap();
    assert!(row_is_rewind_note(note), "注记行谓词必须命中: {note}");
    assert_eq!(note["role"].as_str(), Some("system"));
    assert_eq!(
        note["content"].as_str(),
        Some("已回退：撤掉 2 条消息；文件回滚：写 1 / 删 0")
    );
    assert!(note.get("model").is_none());

    // 构造缺 note_kind 键的行（旧格式宽容）：谓词 false 不炸。
    append_chat_log(key, "system", "plain system row");
    let (rows, _, _, _) = read_chat_log(key, 10, None);
    assert!(!row_is_rewind_note(rows.last().unwrap()));

    delete_chat_log(key);
}

// 2026-08-25: delete_chat_log must also remove the title meta sidecar
// (orphan-file fix); clear_chat_log must KEEP it (title survives a clear).
#[test]
fn test_delete_chat_log_removes_meta_but_clear_keeps_it() {
    let key = format!(
        "test:meta:lifecycle:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    crate::chat_log::append_chat_log(&key, "user", "row");
    crate::chat_log::write_session_meta(&key, "title to keep");

    // clear: jsonl emptied, meta survives
    crate::chat_log::clear_chat_log(&key).unwrap();
    let (rows, _, _, _) = crate::chat_log::read_chat_log(&key, 10, None);
    assert_eq!(rows.len(), 0);
    assert_eq!(
        crate::chat_log::read_session_meta(&key).as_deref(),
        Some("title to keep")
    );

    // delete: everything gone including meta
    crate::chat_log::delete_chat_log(&key);
    assert!(crate::chat_log::read_session_meta(&key).is_none());
    let (rows2, _, _, _) = crate::chat_log::read_chat_log(&key, 10, None);
    assert_eq!(rows2.len(), 0);
}

// BUG-20261106-038: occupation predicate for CREATE paths (fork
// `unique_key` / import 预检) — a meta-only residue occupies the key
// (upsert-style meta writes preserve stale allow_all/branch_summary/title);
// a boundary-only sidecar does NOT (audit-only, same exclusion as
// trash_restore's conflict check).
#[test]
fn test_session_occupied_meta_only_counts_boundary_does_not() {
    // 平面臂（不分配档 legacy 键）：boundary sidecar 单独在场 = audit-only
    // 不占锚，meta-only 残留占锚（BUG-20261106-038 原契约——该契约只在
    // 不分配档平面世界成立，分配档见下方 v3 臂）。
    let key = format!(
        "agent:occ{}:session:legacy",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    delete_chat_log(&key); // clean slate
    assert!(!session_occupied(&key));

    // Boundary sidecar alone: audit-only, NOT occupation.
    append_boundary_event(&key, "turn_end", "audit row");
    assert!(boundary_path(&key).exists());
    assert!(!session_occupied(&key), "boundary sidecar must not occupy");

    // Meta alone (trash half-failure shape): occupies.
    write_session_meta(&key, "stale title");
    assert!(session_occupied(&key), "meta-only residue must occupy");

    // jsonl: occupies (baseline behavior unchanged).
    append_chat_log(&key, "user", "row");
    assert!(session_occupied(&key));

    delete_chat_log(&key);

    // v3 分配档臂（语义注记）：分配档键的 boundary 写触点 = 定形 =
    // 锚 meta 物化 → occupied=true 是诚实形态（键已进树、home 在场）。
    let key2 = format!(
        "test:occupied:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    delete_chat_log(&key2);
    assert!(!session_occupied(&key2));
    append_boundary_event(&key2, "turn_end", "audit row");
    assert!(boundary_path(&key2).exists());
    assert!(
        session_occupied(&key2),
        "v3: boundary write shapes the assigned key (anchor meta materialized)"
    );
    delete_chat_log(&key2);
}

// --- W3a: error arms, cron/model markers, fork helpers, boundary sidecar ---

use crate::session::StoredMessage;

fn uniq_key(tag: &str) -> String {
    format!(
        "test:w3a:{}:{}",
        tag,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

fn stored_msg(role: &str, content: &str) -> StoredMessage {
    StoredMessage {
        role: role.to_string(),
        content: content.to_string(),
        tool_calls: Vec::new(),
        tool_call_id: None,
        timestamp: "2026-08-25T10:00:00+08:00".to_string(),
        reasoning_content: None,
        tool_name: None,
        tool_result_projection: None,
        image_refs: Vec::new(),
    }
}

/// append_chat_log_full with cron origin markers: both fields written, and
/// the rows parse back through read_chat_log.
#[test]
fn test_append_full_with_cron_markers() {
    let key = uniq_key("cron");
    append_chat_log_full(
        &key,
        "assistant",
        "from cron",
        Some("prov/model"),
        Some("job-42"),
        Some("nightly report"),
    );
    let (rows, total, _, _) = read_chat_log(&key, 10, None);
    assert_eq!(total, 1);
    assert_eq!(rows[0]["cron_job_id"].as_str(), Some("job-42"));
    assert_eq!(rows[0]["cron_job_name"].as_str(), Some("nightly report"));
    assert_eq!(rows[0]["model"].as_str(), Some("prov/model"));
    delete_chat_log(&key);
}

/// dirblock 挂死诊断（2026-09-02 extended-tests Linux nightly 首跑实录）。
///
/// Linux：后台线程每 90s 检查测试是否完成；未完成就把各线程内核态
/// （stat 的 wchan + syscall 号）经 [`crate::test_support::force_stderr`]
/// 旁路 libtest 捕获直接写 stderr，留挂死现场。其它平台：全 no-op 桩
/// （/proc 依赖，无观测意义），保持测试体平台无关调同一 API。
#[cfg(target_os = "linux")]
mod dirblock_diag {
    use std::io::Write;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    use std::time::Duration;

    const DUMP_INTERVAL_SECS: u64 = 90;
    // 90s × 6 = 9 分钟的现场窗口；之后线程退出，进程留给 job 超时收割。
    const MAX_ROUNDS: u64 = 6;

    pub struct Watchdog {
        done: Arc<AtomicBool>,
        step: Arc<AtomicU8>,
    }

    impl Watchdog {
        pub fn start() -> Self {
            let done = Arc::new(AtomicBool::new(false));
            let step = Arc::new(AtomicU8::new(0));
            let (d2, s2) = (done.clone(), step.clone());
            let _ = std::thread::Builder::new()
                .name("dirblock-watchdog".into())
                .spawn(move || {
                    for round in 1..=MAX_ROUNDS {
                        std::thread::sleep(Duration::from_secs(DUMP_INTERVAL_SECS));
                        if d2.load(Ordering::Relaxed) {
                            return;
                        }
                        Self::dump(round, s2.load(Ordering::Relaxed));
                    }
                });
            Self { done, step }
        }

        pub fn step(&self, n: u8) {
            self.step.store(n, Ordering::Relaxed);
        }

        pub fn finish(&self) {
            self.done.store(true, Ordering::Relaxed);
        }

        fn dump(round: u64, step: u8) {
            let Ok(mut err) = std::fs::OpenOptions::new()
                .write(true)
                .open("/proc/self/fd/2")
            else {
                return;
            };
            let _ = writeln!(
                err,
                "[dirblock-watchdog] round {round}: test hung ~{}s, last step={step} \
                 (1=path 2=mkdir 3=append 4=read 5=asserts); per-thread kernel state:",
                round * DUMP_INTERVAL_SECS
            );
            let Ok(rd) = std::fs::read_dir("/proc/self/task") else {
                return;
            };
            for ent in rd.flatten() {
                let tid = ent.file_name().to_string_lossy().to_string();
                let stat = std::fs::read_to_string(format!("/proc/self/task/{tid}/stat"))
                    .unwrap_or_default();
                // stat 形如 `PID (comm) rest...`：comm 可含空格与 ')'，从最后一
                // 个 ')' 后切字段。rest[0] = state(field 3)，wchan = field 35
                // → rest 下标 32。
                let Some((_, after_lparen)) = stat.split_once('(') else {
                    continue;
                };
                let Some((comm, rest)) = after_lparen.rsplit_once(')') else {
                    continue;
                };
                let f: Vec<&str> = rest.split_whitespace().collect();
                let state = f.first().copied().unwrap_or("?");
                let wchan = f.get(32).copied().unwrap_or("?");
                let syscall = std::fs::read_to_string(format!("/proc/self/task/{tid}/syscall"))
                    .map(|s| s.trim().to_string())
                    .unwrap_or_else(|_| "-".into());
                let _ = writeln!(
                    err,
                    "  tid={tid} comm={comm} state={state} wchan={wchan} syscall={syscall}"
                );
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod dirblock_diag {
    /// 非 Linux no-op 桩：挂死观测依赖 /proc（Linux-only 语义），仅为保持
    /// 测试体平台无关调同一 API。
    pub struct Watchdog;

    impl Watchdog {
        pub fn start() -> Self {
            Watchdog
        }
        pub fn step(&self, _n: u8) {}
        pub fn finish(&self) {}
    }
}

/// A DIRECTORY squatting on the jsonl path: append warns and returns;
/// read_chat_log pass-1 open also fails (empty page, not a panic).
#[test]
fn test_directory_at_log_path_is_tolerated() {
    // 挂死背景：本测试在 CI Linux nightly（bb308f4）第一波挂死 2h（job
    // 120min 超时取消，全程唯一 60s 告警点名本测试）；本地/远端 Linux 单跑
    // 恒绿 0.02s，静态代码全路径有界，无法从代码推理定位 → watchdog 留现场。
    let watchdog = dirblock_diag::Watchdog::start();

    let key = uniq_key("dirblock");
    let path = log_path(&key);
    watchdog.step(1); // path resolved
    std::fs::create_dir_all(&path).unwrap();
    watchdog.step(2); // dir created
    append_chat_log(&key, "user", "blocked"); // warn + report(chat_log) + return
    watchdog.step(3); // append returned
    let (rows, total, _, _) = read_chat_log(&key, 10, None);
    watchdog.step(4); // read returned
    assert_eq!(total, 0);
    assert!(rows.is_empty());
    watchdog.step(5); // asserts passed — 只剩 remove_dir
    std::fs::remove_dir(&path).unwrap();
    watchdog.finish();
}

/// read_boundary_events on a missing sidecar and on a DIRECTORY squatting on
/// the sidecar path: both give an empty vec (open-err arm).
#[test]
fn test_boundary_events_missing_and_unreadable() {
    let key = uniq_key("boundary");
    assert!(read_boundary_events(&key).is_empty(), "missing sidecar");

    let path = boundary_path(&key);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::create_dir_all(&path).unwrap();
    assert!(read_boundary_events(&key).is_empty(), "unreadable sidecar");
    // append_boundary_event hits the same open failure -> warn + return.
    append_boundary_event(&key, "turn_start", "blocked");
    std::fs::remove_dir(&path).unwrap();
}

/// append_boundary_event happy path + read-back through read_boundary_events.
#[test]
fn test_boundary_event_roundtrip() {
    let key = uniq_key("boundary-ok");
    append_boundary_event(&key, "turn_start", "r1");
    append_boundary_event(&key, "turn_end", "done");
    let evs = read_boundary_events(&key);
    assert_eq!(evs.len(), 2);
    assert_eq!(evs[0]["event"].as_str(), Some("turn_start"));
    assert_eq!(evs[1]["detail"].as_str(), Some("done"));
    assert_eq!(evs[0]["role"].as_str(), Some("boundary"));
    delete_chat_log(&key);
}

/// write_chat_log_rows: empty input -> 0; verbatim rows -> written count and
/// byte-faithful round-trip (extra fields survive).
#[test]
fn test_write_chat_log_rows_verbatim() {
    let key = uniq_key("rows");
    assert_eq!(write_chat_log_rows(&key, &[]), 0);

    let row = serde_json::json!({
        "role": "user",
        "content": "pick me",
        "timestamp": "2026-08-25T09:00:00+08:00",
        "model": "prov/keep",
        "cron_job_id": "job-9",
    });
    let n = write_chat_log_rows(&key, &[row]);
    assert_eq!(n, 1);
    let (rows, total, _, _) = read_chat_log(&key, 10, None);
    assert_eq!(total, 1);
    assert_eq!(rows[0]["model"].as_str(), Some("prov/keep"));
    assert_eq!(rows[0]["cron_job_id"].as_str(), Some("job-9"));
    delete_chat_log(&key);
}

/// copy_chat_log_prefix (superseded but kept): cuts at the at_turn-th user
/// row inclusive; at_turn=0 copies nothing.
#[test]
fn test_copy_chat_log_prefix_cuts_at_user_turn() {
    let src = uniq_key("cpsrc");
    let dst = uniq_key("cpdst");
    append_chat_log(&src, "user", "q1");
    append_chat_log(&src, "assistant", "a1");
    append_chat_log(&src, "user", "q2");
    append_chat_log(&src, "assistant", "a2");

    let n = copy_chat_log_prefix(&src, &dst, 1);
    assert_eq!(n, 2, "q1+a1 only");
    let (rows, total, _, _) = read_chat_log(&dst, 10, None);
    assert_eq!(total, 2);
    assert_eq!(rows[0]["content"].as_str(), Some("q1"));
    assert_eq!(rows[1]["content"].as_str(), Some("a1"));

    // at_turn=0: first row is a user row, turns(1) > 0 -> nothing copied.
    let dst2 = uniq_key("cpdst2");
    assert_eq!(copy_chat_log_prefix(&src, &dst2, 0), 0);

    delete_chat_log(&src);
    delete_chat_log(&dst);
    delete_chat_log(&dst2);
}

/// write_chat_log_from_store (superseded but kept): only user/assistant rows
/// with non-empty content project; timestamps come from the store.
#[test]
fn test_write_chat_log_from_store_projection() {
    let key = uniq_key("fromstore");
    let msgs = vec![
        stored_msg("system", "sys prompt"), // never projects
        stored_msg("user", "q1"),
        stored_msg("assistant", "   "), // tool_calls intermediate -> skipped
        stored_msg("tool", "raw result"), // never projects
        stored_msg("assistant", "final answer"),
    ];
    let n = write_chat_log_from_store(&key, &msgs);
    assert_eq!(n, 2);
    let (rows, total, _, _) = read_chat_log(&key, 10, None);
    assert_eq!(total, 2);
    assert_eq!(rows[0]["content"].as_str(), Some("q1"));
    assert_eq!(rows[1]["content"].as_str(), Some("final answer"));
    assert_eq!(
        rows[1]["timestamp"].as_str(),
        Some("2026-08-25T10:00:00+08:00"),
        "no re-stamping"
    );
    delete_chat_log(&key);

    // All-unprojectable input -> 0 lines, nothing written.
    let key2 = uniq_key("fromstore2");
    assert_eq!(
        write_chat_log_from_store(&key2, &[stored_msg("tool", "x")]),
        0
    );
    delete_chat_log(&key2);
}

/// delete_chat_log with DIRECTORIES squatting on all three paths: removal
/// fails per path (warn arm) but must not panic.
#[test]
fn test_delete_chat_log_with_dir_squatters_does_not_panic() {
    let key = uniq_key("delsquatter");
    let lp = log_path(&key);
    let bp = boundary_path(&key);
    let mp = meta_path(&key);
    // 定形副作用：lp/bp 是写侧分派——分配档键在上面两次取路已把
    // 锚 meta **文件**写在 mp 平面位（锚必须落在不知道树的位置才可发现）。
    // 摆目录占位前先摘锚文件，否则 create_dir_all 撞已存在文件
    // （os error 183）。破坏注入必须落在真实写触点才构成失败臂。
    let _ = std::fs::remove_file(&mp);
    for p in [&lp, &bp, &mp] {
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::create_dir_all(p).unwrap();
    }
    delete_chat_log(&key); // warn x3, no panic
    assert!(
        lp.is_dir() && bp.is_dir() && mp.is_dir(),
        "squatters remain"
    );
    for p in [&lp, &bp, &mp] {
        std::fs::remove_dir(p).unwrap();
    }
}

/// clear_chat_log: happy path truncates both the message jsonl and an
/// existing boundary sidecar; a DIRECTORY at the jsonl path only warns.
#[test]
fn test_clear_chat_log_truncates_both_files() {
    let key = uniq_key("clear");
    append_chat_log(&key, "user", "row1");
    append_boundary_event(&key, "turn_start", "r1");
    clear_chat_log(&key).unwrap();
    let (rows, _, _, _) = read_chat_log(&key, 10, None);
    assert!(rows.is_empty());
    assert!(read_boundary_events(&key).is_empty(), "sidecar truncated");
    delete_chat_log(&key);

    // warn arm: jsonl path is a directory.
    let key2 = uniq_key("clearblocked");
    let lp = log_path(&key2);
    std::fs::create_dir_all(&lp).unwrap();
    clear_chat_log(&key2).expect_err("dir squatter = 诚实 Err（BUG-20261030-205）"); // warn + report(chat_log) + Err
    std::fs::remove_dir(&lp).unwrap();
}

/// write_session_meta with a DIRECTORY at the meta path: warn only.
#[test]
fn test_write_session_meta_dir_squatter_warns() {
    let key = uniq_key("metablock");
    let mp = meta_path(&key);
    if let Some(parent) = mp.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::create_dir_all(&mp).unwrap();
    write_session_meta(&key, "t"); // warn + return
    assert!(read_session_meta(&key).is_none());
    std::fs::remove_dir(&mp).unwrap();
}

// --- (2026-09-05): sidecar meta 扩展 fork 血缘（parent/forked_at_turn）---

fn e4_uniq_key(tag: &str) -> String {
    format!(
        "test:meta:e4:{}:{}",
        tag,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// 血缘与 title 双向 upsert：先血缘（fork_session 的写入顺序）后 title
/// （fork endpoint 的写入顺序），两个字段互不覆盖。
#[test]
fn test_e4_lineage_and_title_upsert_both_directions() {
    let key = e4_uniq_key("upsert");
    delete_chat_log(&key); // clean slate（顺带清 meta）

    // fork 顺序：血缘先落，endpoint 随后写 title。
    write_session_parent(&key, "agent:main:session:src-1", 3);
    write_session_meta(&key, "fork title");
    let full = read_session_meta_full(&key).expect("meta present");
    assert_eq!(full.parent.as_deref(), Some("agent:main:session:src-1"));
    assert_eq!(full.forked_at_turn, Some(3));
    assert_eq!(full.title.as_deref(), Some("fork title"));
    // 旧读取口（title-only）不回归。
    assert_eq!(read_session_meta(&key).as_deref(), Some("fork title"));

    // 反向：已有 title 的 meta 补写血缘，title 保留。
    let key2 = e4_uniq_key("upsert-rev");
    delete_chat_log(&key2);
    write_session_meta(&key2, "original title");
    write_session_parent(&key2, "p:q:r", 7);
    let full2 = read_session_meta_full(&key2).expect("meta present");
    assert_eq!(
        full2.title.as_deref(),
        Some("original title"),
        "血缘写入保 title"
    );
    assert_eq!(full2.parent.as_deref(), Some("p:q:r"));
    assert_eq!(full2.forked_at_turn, Some(7));

    delete_chat_log(&key);
    delete_chat_log(&key2);
}

/// pre-E4 形态的 meta 文件（只有 title）兼容读取：血缘字段缺省为 None；
/// 随后补写血缘时 title 保留（不抹旧数据）。
#[test]
fn test_e4_legacy_title_only_meta_compatible() {
    let key = e4_uniq_key("legacy");
    delete_chat_log(&key);
    // 直接落一个 pre-E4 形态文件（无血缘字段）。
    write_session_meta(&key, "legacy");
    let path = meta_path(&key);
    std::fs::write(&path, r#"{"title":"legacy"}"#).unwrap();

    let full = read_session_meta_full(&key).expect("legacy meta parses");
    assert_eq!(full.title.as_deref(), Some("legacy"));
    assert_eq!(full.parent, None, "旧文件无血缘字段");
    assert_eq!(full.forked_at_turn, None);

    // 升级路径：补写血缘不破坏旧 title。
    write_session_parent(&key, "agent:main:session:old-parent", 1);
    let upgraded = read_session_meta_full(&key).unwrap();
    assert_eq!(upgraded.title.as_deref(), Some("legacy"));
    assert_eq!(
        upgraded.parent.as_deref(),
        Some("agent:main:session:old-parent")
    );

    delete_chat_log(&key);
}

/// 缺失的 meta 文件：read_session_meta_full 返回 None（不 panic）。
#[test]
fn test_e4_read_meta_full_missing_file_is_none() {
    let key = e4_uniq_key("missing");
    delete_chat_log(&key);
    assert!(read_session_meta_full(&key).is_none());
    assert!(read_session_meta(&key).is_none());
}

// ===================== E7: 会话标题自动生成（meta 侧语义） =====================

fn e7_uniq_key(tag: &str) -> String {
    format!(
        "test:e7meta:{}:{}",
        tag,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// write_session_meta_manual 置 title_manual 标记；普通写入不置。
#[test]
fn test_e7_manual_flag_roundtrip() {
    let key = e7_uniq_key("manual");
    delete_chat_log(&key);
    write_session_meta(&key, "auto-ish");
    assert!(
        !read_meta_full(&key).unwrap().title_manual,
        "普通写入不置 manual"
    );

    write_session_meta_manual(&key, "用户命名");
    let m = read_meta_full(&key).unwrap();
    assert!(m.title_manual);
    assert_eq!(m.title.as_deref(), Some("用户命名"));

    // lineage upsert 不破坏 manual 标记。
    write_session_parent(&key, "agent:main:session:p", 1);
    assert!(read_meta_full(&key).unwrap().title_manual);
    delete_chat_log(&key);
}

/// auto_title_eligible 四态：无 meta / 占位符 / 真实标题 / 手动标记。
#[test]
fn test_e7_eligibility_matrix() {
    let key = e7_uniq_key("elig");
    delete_chat_log(&key);
    assert!(auto_title_eligible(&key), "无 meta → 可写");

    write_session_meta(&key, DEFAULT_SESSION_TITLE);
    assert!(auto_title_eligible(&key), "占位符 → 可覆盖");

    write_session_meta(&key, "真标题");
    assert!(!auto_title_eligible(&key), "真实标题 → 不覆盖");

    write_session_meta_manual(&key, DEFAULT_SESSION_TITLE);
    assert!(
        !auto_title_eligible(&key),
        "手动命名成占位符也算用户意志 → 不覆盖"
    );

    // pre-E7 旧 meta（无 title_manual 字段）→ 反序列化缺省 false，真实标题仍保护。
    let key2 = e7_uniq_key("legacy");
    delete_chat_log(&key2);
    let path = meta_path(&key2);
    std::fs::write(&path, r#"{"title":"旧标题"}"#).unwrap();
    assert!(!auto_title_eligible(&key2), "legacy 真实标题受保护");

    delete_chat_log(&key);
    delete_chat_log(&key2);
}

/// write_session_meta_auto_title：只写合格会话，返回是否写入。
#[test]
fn test_e7_auto_title_write_guards() {
    let key = e7_uniq_key("write");
    delete_chat_log(&key);
    // 无 meta：直接写（upsert 创建 meta，不置 manual）。
    assert!(write_session_meta_auto_title(&key, "自动标题A"));
    assert_eq!(read_session_meta(&key).as_deref(), Some("自动标题A"));
    assert!(!read_meta_full(&key).unwrap().title_manual);

    // 已有真实标题 → 拒绝。
    assert!(!write_session_meta_auto_title(&key, "不该覆盖"));
    assert_eq!(read_session_meta(&key).as_deref(), Some("自动标题A"));

    // 占位符（非 manual）→ 覆盖。
    let key2 = e7_uniq_key("placeholder");
    delete_chat_log(&key2);
    write_session_meta(&key2, DEFAULT_SESSION_TITLE);
    assert!(write_session_meta_auto_title(&key2, "自动标题B"));
    assert_eq!(read_session_meta(&key2).as_deref(), Some("自动标题B"));

    // 手动标记 → 拒绝（哪怕标题文本恰好是占位符）。
    let key3 = e7_uniq_key("manual");
    delete_chat_log(&key3);
    write_session_meta_manual(&key3, DEFAULT_SESSION_TITLE);
    assert!(!write_session_meta_auto_title(&key3, "自动标题C"));
    assert_eq!(
        read_session_meta(&key3).as_deref(),
        Some(DEFAULT_SESSION_TITLE)
    );

    delete_chat_log(&key);
    delete_chat_log(&key2);
    delete_chat_log(&key3);
}

/// first_user_message：取首条非空 user 行、跳过空行、截断到 max_chars。
#[test]
fn test_e7_first_user_message_extraction() {
    let key = e7_uniq_key("first");
    delete_chat_log(&key);
    use crate::chat_log::ChatLogMeta;
    append_chat_log_meta(&key, "assistant", "先有句回复", &ChatLogMeta::default());
    append_chat_log_meta(&key, "user", "   ", &ChatLogMeta::default());
    append_chat_log_meta(
        &key,
        "user",
        "  帮我修这个编译错误  ",
        &ChatLogMeta::default(),
    );
    append_chat_log_meta(&key, "user", "第二条不该被取", &ChatLogMeta::default());

    let got = first_user_message(&key, 500).expect("有 user 消息");
    assert_eq!(got, "帮我修这个编译错误");

    // max_chars 截断（CJK 安全）。
    let got = first_user_message(&key, 3).unwrap();
    assert_eq!(got, "帮我修");

    // max_chars=0 截空 → sanitize 侧空串兜底 None，这里验证原始契约。
    assert_eq!(first_user_message(&key, 0).as_deref(), Some(""));
    delete_chat_log(&key);
}

// --- L6++（2026-09-08）：项目归属 sidecar ---

/// write_session_project 的 upsert 契约：已有 title meta 上落双字段且
/// title 保留；重复写覆盖（幂等）；无绑定的会话读出双 None。
#[test]
fn test_session_meta_project_roundtrip() {
    let key = format!(
        "test:project:roundtrip:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    // 无绑定态。
    crate::chat_log::write_session_meta(&key, "titled session");
    let m0 = crate::chat_log::read_session_meta_full(&key).unwrap();
    assert_eq!(m0.title.as_deref(), Some("titled session"));
    assert!(m0.project_id.is_none());
    assert!(m0.project_path.is_none());

    // 绑定 upsert：title 保留，两字段就位。
    crate::chat_log::write_session_project(&key, "p-abc12345", r"C:\proj\demo");
    let m1 = crate::chat_log::read_session_meta_full(&key).unwrap();
    assert_eq!(
        m1.title.as_deref(),
        Some("titled session"),
        "upsert 保 title"
    );
    assert_eq!(m1.project_id.as_deref(), Some("p-abc12345"));
    assert_eq!(m1.project_path.as_deref(), Some(r"C:\proj\demo"));

    // 重复写 = 覆盖（幂等 upsert，不残留旧值）。
    crate::chat_log::write_session_project(&key, "p-ffffffff", "/home/zoo/proj");
    let m2 = crate::chat_log::read_session_meta_full(&key).unwrap();
    assert_eq!(m2.project_id.as_deref(), Some("p-ffffffff"));
    assert_eq!(m2.project_path.as_deref(), Some("/home/zoo/proj"));
    assert_eq!(m2.title.as_deref(), Some("titled session"));

    delete_chat_log(&key);
}

/// clear_session_project 契约（sessions.delete/clear 的 forget 联动）：
/// 文件缺失 / 本就无归属 = no-op false；有归属 = true 且摘双字段保 title；
/// 摘除后二次 clear = false（幂等，不空写）。
#[test]
fn test_clear_session_project_semantics() {
    let key = format!(
        "test:project:clear:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );

    // 文件缺失 = no-op（delete 路径 meta 已删的形态）。
    delete_chat_log(&key);
    assert!(!crate::chat_log::clear_session_project(&key));

    // 本就无归属 = no-op false（不空写文件）。
    crate::chat_log::write_session_meta(&key, "clear me");
    assert!(!crate::chat_log::clear_session_project(&key));
    assert!(
        meta_path(&key).exists(),
        "no-op 不得删除或清空 meta 文件（meta 恒平面位，D21）"
    );

    // 有归属 = true，双字段摘除，title 保留。
    crate::chat_log::write_session_project(&key, "p-aaa11111", "/tmp/proj");
    assert!(crate::chat_log::clear_session_project(&key));
    let m = crate::chat_log::read_session_meta_full(&key).unwrap();
    assert!(m.project_id.is_none());
    assert!(m.project_path.is_none());
    assert_eq!(m.title.as_deref(), Some("clear me"), "摘归属必须保 title");

    // 二次 clear = false（幂等）。
    assert!(!crate::chat_log::clear_session_project(&key));
    delete_chat_log(&key);
}

/// 旧形态 meta（pre-L6++ 磁盘上只有 title）加载后新字段为 None——
/// serde default 兼容，不炸不误报绑定。
#[test]
fn test_session_meta_legacy_without_project_loads() {
    let key = format!(
        "test:project:legacy:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    // 直接落一份旧形态 meta 文件（只有 title；meta 恒平面位，D21）。
    let path = meta_path(&key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, r#"{"title":"旧会话"}"#).unwrap();

    let m = crate::chat_log::read_session_meta_full(&key).expect("legacy meta 必须可读");
    assert_eq!(m.title.as_deref(), Some("旧会话"));
    assert!(m.project_id.is_none());
    assert!(m.project_path.is_none());

    delete_chat_log(&key);
}

/// （2026-09-11 真机日志） 未送达标记 round-trip——mark 累加、clear 归零
/// 幂等、既有字段（title）保留、旧形态 meta（无 undelivered 字段）兼容。
#[test]
fn test_undelivered_mark_and_clear_roundtrip() {
    let key = format!(
        "test:undelivered:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    delete_chat_log(&key);

    // 缺席 sidecar：mark 从 0 起步，clear 返回 true。
    crate::chat_log::mark_undelivered_reply(&key);
    crate::chat_log::mark_undelivered_reply(&key);
    let m = crate::chat_log::read_session_meta_full(&key).unwrap();
    assert_eq!(m.undelivered, 2, "两次 mark 必须累加");

    // title 并存：先写 title 再 mark，清零不得吞掉 title。
    crate::chat_log::write_session_meta(&key, "标题保留");
    crate::chat_log::mark_undelivered_reply(&key);
    assert!(crate::chat_log::clear_undelivered_replies(&key));
    let m = crate::chat_log::read_session_meta_full(&key).unwrap();
    assert_eq!(m.undelivered, 0);
    assert_eq!(m.title.as_deref(), Some("标题保留"));

    // 二次 clear = false（幂等，零计数不空写）。
    assert!(!crate::chat_log::clear_undelivered_replies(&key));

    // 旧形态 meta（只有 title；meta 恒平面位，D21）：读为 0，clear 幂等 false。
    let path = meta_path(&key);
    std::fs::write(&path, r#"{"title":"旧形态"}"#).unwrap();
    let m = crate::chat_log::read_session_meta_full(&key).unwrap();
    assert_eq!(m.undelivered, 0, "旧形态 meta 必须按 0 兼容读取");
    assert!(!crate::chat_log::clear_undelivered_replies(&key));

    delete_chat_log(&key);
}

// ---------------------------------------------------------------------------
// BUG 2026-09-22（历史加载秒卡）：read_chat_log 单遍滑窗重写的契约锁。
// 窗口切的是 raw 行号坐标（不可解析行计入 total、boundary 行占位后过滤），
// oldest_index/has_more 与旧两遍实现逐字段一致——E3 rewind 锚与前端行编
// 号链靠它们。
// ---------------------------------------------------------------------------

/// 造一份带「不可解析行 + boundary 行」的原始 jsonl（绕过写 API，精确控
/// 制每行字节）。行布局：
/// idx0 user u0 / idx1 assistant a0 / idx2 user u1 / idx3 assistant a1 /
/// idx4 boundary（parsable 但被过滤）/ idx5 user u2 / idx6 非法 json。
fn write_mixed_rows(key: &str) {
    let rows = [
        r#"{"role":"user","content":"u0","timestamp":"t"}"#,
        r#"{"role":"assistant","content":"a0","timestamp":"t"}"#,
        r#"{"role":"user","content":"u1","timestamp":"t"}"#,
        r#"{"role":"assistant","content":"a1","timestamp":"t"}"#,
        r#"{"role":"boundary","content":"audit","timestamp":"t"}"#,
        r#"{"role":"user","content":"u2","timestamp":"t"}"#,
        "{broken json",
    ];
    let path = log_path(key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!("{}\n", rows.join("\n"))).unwrap();
}

#[test]
fn test_read_chat_log_window_in_raw_line_coordinates() {
    let key = format!(
        "test:window:coords:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    delete_chat_log(&key);
    write_mixed_rows(&key);

    // 尾窗（limit=3）：raw [4..7) = boundary(滤) + u2 + 非法(滤) → 只剩 u2；
    // total=7 含非法行，oldest=4（raw 坐标，不是过滤后坐标）。
    let (page, total, has_more, oldest) = read_chat_log(&key, 3, None);
    assert_eq!(total, 7, "非法行计入 total");
    assert_eq!(page.len(), 1);
    assert_eq!(page[0]["content"].as_str(), Some("u2"));
    assert!(has_more);
    assert_eq!(oldest, 4);

    // 全量小窗（limit 覆盖全部）：5 条可展示行，非法/boundary 不出现。
    let (page, total, has_more, oldest) = read_chat_log(&key, 10, None);
    assert_eq!(total, 7);
    assert_eq!(page.len(), 5);
    assert!(!has_more);
    assert_eq!(oldest, 0);

    // before_index 窗口（bi=5 排他上界）：raw [1..5) → a0,u1,a1。
    let (page, total, has_more, oldest) = read_chat_log(&key, 4, Some(5));
    assert_eq!(total, 7, "bi 之后只计数，total 不变");
    assert_eq!(page.len(), 3);
    assert_eq!(page[0]["content"].as_str(), Some("a0"));
    assert_eq!(page[2]["content"].as_str(), Some("a1"));
    assert!(has_more);
    assert_eq!(oldest, 1);

    // bi=0：空窗，has_more=false，oldest=0。
    let (page, total, has_more, oldest) = read_chat_log(&key, 2, Some(0));
    assert_eq!(page.len(), 0);
    assert_eq!(total, 7);
    assert!(!has_more);
    assert_eq!(oldest, 0);

    delete_chat_log(&key);
}

#[test]
fn test_read_chat_log_whole_log_lane_same_semantics() {
    let key = format!(
        "test:window:whole:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    delete_chat_log(&key);
    write_mixed_rows(&key);

    // usize::MAX（fork/rewind/export/share/CLI 形态）：与全量小窗同结果。
    let (page, total, has_more, oldest) = read_chat_log(&key, usize::MAX, None);
    assert_eq!(total, 7);
    assert_eq!(page.len(), 5);
    assert!(!has_more);
    assert_eq!(oldest, 0);

    // usize::MAX + before_index：Option 占位窗口同样按 raw 坐标对齐
    // （boundary 行占位后过滤），[0..5) → u0,a0,u1,a1。
    let (page, _, _, oldest) = read_chat_log(&key, usize::MAX, Some(5));
    assert_eq!(page.len(), 4);
    assert_eq!(page[3]["content"].as_str(), Some("a1"));
    assert_eq!(oldest, 0);

    delete_chat_log(&key);
}

/// 前端分页行走形态：逐页 Some(上一页 oldest) 向历史深处走，窗口滑过
/// 不可解析行时 oldest/total 坐标必须不错位。
#[test]
fn test_read_chat_log_pagination_walk() {
    let key = format!(
        "test:window:walk:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    delete_chat_log(&key);

    // 12 行干净 user 行（content=行号）。
    let rows: Vec<String> = (0..12)
        .map(|i| format!(r#"{{"role":"user","content":"r{i}","timestamp":"t"}}"#))
        .collect();
    let path = log_path(&key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!("{}\n", rows.join("\n"))).unwrap();

    // 页1：最新 5 行 [7..12)。
    let (page, total, has_more, oldest) = read_chat_log(&key, 5, None);
    assert_eq!(total, 12);
    assert_eq!(oldest, 7);
    assert!(has_more);
    assert_eq!(page[0]["content"].as_str(), Some("r7"));
    assert_eq!(page[4]["content"].as_str(), Some("r11"));

    // 页2：Some(7) → [2..7)。
    let (page, _, has_more, oldest) = read_chat_log(&key, 5, Some(7));
    assert_eq!(oldest, 2);
    assert!(has_more);
    assert_eq!(page[0]["content"].as_str(), Some("r2"));
    assert_eq!(page[4]["content"].as_str(), Some("r6"));

    // 页3：Some(2) → [0..2)（不足一页），has_more=false。
    let (page, _, has_more, oldest) = read_chat_log(&key, 5, Some(2));
    assert_eq!(oldest, 0);
    assert!(!has_more);
    assert_eq!(page.len(), 2);
    assert_eq!(page[0]["content"].as_str(), Some("r0"));

    delete_chat_log(&key);
}

/// async 包装与同步版逐字段一致（wire 路径走 _async，读侧契约只有一份）。
#[tokio::test]
async fn test_read_chat_log_async_parity() {
    let key = format!(
        "test:window:async:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    delete_chat_log(&key);
    write_mixed_rows(&key);

    let sync = read_chat_log(&key, 4, Some(5));
    let asy = crate::chat_log::read_chat_log_async(&key, 4, Some(5)).await;
    assert_eq!(sync.0, asy.0, "page 必须一致");
    assert_eq!(sync.1, asy.1);
    assert_eq!(sync.2, asy.2);
    assert_eq!(sync.3, asy.3);

    // 缺失文件同样四元组全零。
    let (page, total, has_more, oldest) =
        crate::chat_log::read_chat_log_async("test:window:async:none", 10, None).await;
    assert!(page.is_empty());
    assert_eq!((total, has_more, oldest), (0, false, 0));

    delete_chat_log(&key);
}

// ---------------------------------------------------------------------------
// SAN-01/D4：旧「只替换 `:`」映射的嵌套目录平化迁移
// ---------------------------------------------------------------------------

/// 嵌套产物平移 + 平面文件不动 + 空目录顺手删除。
#[test]
fn flatten_legacy_nested_dirs_moves_and_flattens() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    // 旧映射嵌套产物：root/node-x/chat_123.jsonl（B 端键 `node-x/chat:123`）。
    std::fs::create_dir_all(root.join("node-x")).unwrap();
    std::fs::write(root.join("node-x").join("chat_123.jsonl"), "{}\n").unwrap();
    std::fs::write(root.join("node-x").join("chat_123.meta.json"), "{}\n").unwrap();
    // 已是平面的文件必须不动。
    std::fs::write(root.join("flat_session.jsonl"), "{}\n").unwrap();

    super::flatten_legacy_nested_dirs(root).expect("合法根目录迁移应成功");

    assert!(root.join("node-x_chat_123.jsonl").is_file());
    assert!(root.join("node-x_chat_123.meta.json").is_file());
    assert!(root.join("flat_session.jsonl").is_file());
    assert!(!root.join("node-x").exists(), "搬空的目录顺手删除");
}

/// 目标已存在 → 跳过不覆盖，旧文件原地保留（不损坏任何一份）。
#[test]
fn flatten_legacy_nested_dirs_never_overwrites_existing_target() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("node-x")).unwrap();
    std::fs::write(root.join("node-x").join("chat_1.jsonl"), "nested").unwrap();
    std::fs::write(root.join("node-x_chat_1.jsonl"), "existing").unwrap();

    super::flatten_legacy_nested_dirs(root).expect("合法根目录迁移应成功");

    let content = std::fs::read_to_string(root.join("node-x_chat_1.jsonl")).unwrap();
    assert_eq!(content, "existing", "目标已存在 → 不覆盖");
    assert!(
        root.join("node-x").join("chat_1.jsonl").is_file(),
        "旧文件原地保留"
    );
}

/// BUG-20261226-042 回归锁：根级读失败（路径是文件，非 NotFound）必须 Err
/// 上抛、由调用方 migration_log 落 WARN——不得吞成静默零操作（读不到 ≠
/// 没有，迁移无声未执行）。对照臂：NotFound（目录缺席）保持 Ok 零操作。
#[test]
fn flatten_root_read_failure_is_err_not_silent_noop() {
    let tmp = tempfile::tempdir().unwrap();
    let file_root = tmp.path().join("logs_root");
    std::fs::write(&file_root, "not a dir").unwrap();
    let err = super::flatten_legacy_nested_dirs(&file_root).expect_err("根级读失败必须 Err 上抛");
    assert!(err.contains("列根目录"), "{err}");
    assert!(
        err.contains(file_root.display().to_string().as_str()),
        "错误须点名根目录: {err}"
    );

    super::flatten_legacy_nested_dirs(&tmp.path().join("nope")).expect("目录缺席 = 合法零操作");
}

/// 闭环一致性：平化拼接名 == 新白名单对原始键的映射（读写同源）。
#[test]
fn flattened_name_matches_new_sanitized_mapping() {
    assert_eq!(
        nemesis_utils::sanitize::sanitize_path_segment("node-x/chat:123"),
        "node-x_chat_123"
    );
    assert_eq!(
        nemesis_utils::sanitize::sanitize_path_segment("agent:main:session:1726"),
        "agent_main_session_1726"
    );
}

/// BUG-20261030-205 regression lock (contract updated 2026-11-06 after
/// BUG-20261106-003 exclusive-create rework): with create_new, a pre-existing
/// path lands on the **AlreadyExists benign-loser arm** — silent 0 rows by
/// design (losing a concurrent fork race is expected; reporting it would
/// flood the health surface). Injection = FILE squat (deterministic
/// AlreadyExists both platforms); a DIR squat does NOT transfer: Windows
/// create_new on a directory = ACCESS_DENIED(5) → PermissionDenied → generic
/// reported arm (2026-11-06 local evidence), Unix = EEXIST → silent. Real IO
/// failures still warn + degraded-report via the generic arm (mirrors
/// write_chat_entry's reporting).
/// Pins three things: (1) squat -> tolerant wrapper returns 0; (2) loser is
/// SILENT — registry must NOT contain this test's unique tag (unique key, no
/// parallel ambiguity; failure message prints current entries for direct
/// evidence); (3) the key-targeted hook (arm_test_fail_open, the official
/// injection mechanism post-003) is consumed once -> 0, then a fresh write
/// succeeds. Fork rollback atomicity is pinned separately by session_fork's
/// test_fork_jsonl_write_failure_fails_loudly_and_atomic.
#[test]
fn test_write_chat_log_rows_squat_silent_loser_and_hook() {
    // 并行唯一性不能只靠时钟（Windows tick ~15.6ms）：追加进程内原子序号。
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tag = format!(
        "opfail{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let key = format!("test:forkcopy:{tag}");
    let lp = log_path(&key);
    if let Some(parent) = lp.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    // 文件占位（非目录）：create_new 对「已存在路径」两平台同判
    // AlreadyExists（Windows ERROR_FILE_EXISTS / Unix EEXIST）→ 静默败北臂。
    std::fs::write(&lp, b"").unwrap();

    let rows = vec![serde_json::json!({
        "role": "user",
        "content": "x",
        "timestamp": "2026-10-30T00:00:00+08:00"
    })];
    // ① 占位（排他创建下 = AlreadyExists 败北）→ 宽容包装 0 行。
    assert_eq!(write_chat_log_rows(&key, &rows), 0, "败北 = 0 行");
    // ② 败北静默：注册表不得出现本测试独有 tag（独有 key 路径段，无并行
    // 歧义）；若静默契约被破坏（误报降级），tag 立即现身被抓住，失败消息
    // 附当前条目直读现场。
    let chat: Vec<String> = nemesis_utils::degraded::snapshot()
        .iter()
        .filter(|d| d.kind == "chat_log")
        .map(|d| d.detail.clone())
        .collect();
    assert!(
        !chat.iter().any(|d| d.contains(&tag)),
        "AlreadyExists 败北臂必须静默，不得报降级（当前 chat_log 条目：{chat:?}）"
    );
    std::fs::remove_file(&lp).unwrap();

    // ③ 官方注入钩子：消费一次 → 0；摘除后再写即成功（真实文件创建）。
    let key2 = format!("test:forkcopy-hook:{tag}");
    arm_test_fail_open(&key2);
    assert_eq!(write_chat_log_rows(&key2, &rows), 0, "注入钩子 = 0 行");
    assert_eq!(
        write_chat_log_rows(&key2, &rows),
        1,
        "钩子消费一次即摘除，再写应成功"
    );
    delete_chat_log(&key2);
}

// ---------------------------------------------------------------------------
// （2026-11-01） 会话执行统计 sidecar 字段（stats）读写契约
// ---------------------------------------------------------------------------

/// stats round-trip：写入八字段 → 读回逐字段一致；全零不落盘（旧 meta
/// 形态兼容——无 stats 字段的文件读回 Default）。
#[test]
fn test_session_exec_stats_round_trip() {
    let key = format!(
        "test:stats:rt:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    delete_chat_log(&key);
    // 无 meta / 无字段 = Default（旧会话零迁移）。
    assert!(read_session_stats(&key).is_zero());

    update_session_stats(&key, |s| {
        s.tool_calls += 3;
        s.tool_failures += 1;
        s.retries += 2;
        s.validation_failures += 4;
        s.compactions += 1;
        s.approvals_total += 5;
        s.approvals_approved += 3;
        s.approvals_denied += 2;
    });
    let s = read_session_stats(&key);
    assert_eq!(s.tool_calls, 3);
    assert_eq!(s.tool_failures, 1);
    assert_eq!(s.retries, 2);
    assert_eq!(s.validation_failures, 4);
    assert_eq!(s.compactions, 1);
    assert_eq!(s.approvals_total, 5);
    assert_eq!(s.approvals_approved, 3);
    assert_eq!(s.approvals_denied, 2);

    // 增量累加语义：二次写只动目标字段，其余保留。
    update_session_stats(&key, |s| s.tool_calls += 1);
    let s2 = read_session_stats(&key);
    assert_eq!(s2.tool_calls, 4);
    assert_eq!(s2.approvals_total, 5);

    // add()：饱和加、逐字段。
    let mut base = SessionExecStats::default();
    base.tool_calls = u64::MAX;
    let mut delta = SessionExecStats::default();
    delta.tool_calls = 10;
    base.add(&delta);
    assert_eq!(base.tool_calls, u64::MAX, "饱和加不回绕");

    delete_chat_log(&key);
}

/// 并发写安全：多线程同键 update_session_stats 无丢账（META_LOCK 互斥 +
/// RMW 原子）。8 线程 × 25 次 = 恰 200。
#[test]
fn test_session_exec_stats_concurrent_increments() {
    let key = format!(
        "test:stats:conc:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    delete_chat_log(&key);
    let mut handles = Vec::new();
    for _ in 0..8 {
        let k = key.clone();
        handles.push(std::thread::spawn(move || {
            for _ in 0..25 {
                crate::chat_log::update_session_stats(&k, |s| s.tool_calls += 1);
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(read_session_stats(&key).tool_calls, 200);
    delete_chat_log(&key);
}

// 删除残留修复（2026-11-19）：硬删级联摘除 capture 目录（会话内容副本
// 隐私面）。capture 目录在 test home 的 workspace/logs/capture 下，经
// capture_sink::capture_session_dir 同源 sanitize 寻址——与生产删除路径
// 消费的是同一个函数。
#[test]
fn test_delete_chat_log_cascades_capture_dir() {
    let key = format!(
        "test:capture:cascade:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let ws = nemesis_path::default_path_manager().workspace();
    let cap = crate::capture_sink::capture_session_dir(&ws, &key);
    std::fs::create_dir_all(&cap).unwrap();
    std::fs::write(cap.join("00.summary.json"), "{}").unwrap();
    std::fs::write(cap.join("01.tools.json"), "[]").unwrap();

    crate::chat_log::delete_chat_log(&key);
    assert!(!cap.exists(), "capture 目录随硬删级联摘除（隐私面）");

    // 幂等：目录已缺席再删一次不炸不建。
    crate::chat_log::delete_chat_log(&key);
    assert!(!cap.exists());
}

// --- v3 记录面根分派（2026-11-28 计划批次 0 回归锁） ---

fn dispatch_unique_key(tag: &str) -> String {
    format!(
        "test:dispatch:{tag}:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// 直接落一份 meta sidecar（绕过 upsert 助手，精确控制字段）。
fn write_dispatch_meta(key: &str, home_agent_id: Option<&str>, home_type: Option<&str>) {
    let meta = SessionMeta {
        home_agent_id: home_agent_id.map(String::from),
        home_type: home_type.map(String::from),
        ..Default::default()
    };
    let path = meta_path(key);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, serde_json::to_vec(&meta).unwrap()).unwrap();
}

/// 零行为变化面（批次 0 验收线）：meta 缺席时全族恒 GlobalFlat——包括
/// 分配档（home_type 无写入方是本批事实）。十族逐键钉死。
#[test]
fn test_record_root_zero_behavior_without_meta() {
    for key in [
        "agent:main:session:0f3a9c2e8b7d4e1aa2c4d5e6f7081923",
        "cluster_rpc:Node-B/main",
        "board_dispatch:NB-42",
        "wf_chat:myflow",
        "acp:sess-1",
        "heartbeat",
        "8613912345678",
        "telegram:12345",
        "agent:main:telegram:direct:alice",
        "flow:tpl/instance",
    ] {
        assert_eq!(
            resolve_session_record_root(key),
            RecordRoot::GlobalFlat,
            "{key}"
        );
    }
}

/// 会话维锚齐全 → SessionHome（类型段来自 meta.home_type；路径公式
/// `agents/{类型}/{id}/home`）。lenient 双读候选 = [home, 全局平面]。
#[test]
fn test_record_root_session_home_when_anchored() {
    let key = dispatch_unique_key("home");
    write_dispatch_meta(&key, Some("0f3a9c2e8b7d4e1aa2c4d5e6f7081923"), Some("chat"));
    let root = resolve_session_record_root(&key);
    let expected = singleton()
        .workspace()
        .join("agents")
        .join("chat")
        .join("0f3a9c2e8b7d4e1aa2c4d5e6f7081923")
        .join("home");
    assert_eq!(root, RecordRoot::SessionHome(expected.clone()));
    assert_eq!(root.dir(), expected);
    // lenient 双读：home 在场 → [home, 全局平面] 两查
    let cands = root.read_candidates();
    assert_eq!(cands.len(), 2);
    assert_eq!(cands[0], expected);
    assert_eq!(cands[1], singleton().sessions_log_dir());

    // 机器族同构：cluster 类型段
    let ck = dispatch_unique_key("cluster");
    write_dispatch_meta(
        &ck,
        Some("1b2a9c2e8b7d4e1aa2c4d5e6f7081999"),
        Some("cluster"),
    );
    let croot = resolve_session_record_root(&ck);
    assert_eq!(
        croot,
        RecordRoot::SessionHome(
            singleton()
                .workspace()
                .join("agents")
                .join("cluster")
                .join("1b2a9c2e8b7d4e1aa2c4d5e6f7081999")
                .join("home")
        )
    );
}

/// 存量绑定语义（拍板 4）：home_agent_id 在场但 home_type 缺席 = 存量
/// 扁平绑定（agents/{id}/home 资产位）——记录面维持全局平面旧位置。
#[test]
fn test_record_root_existing_binding_without_type_stays_flat() {
    let key = dispatch_unique_key("legacy-binding");
    write_dispatch_meta(&key, Some("0f3a9c2e8b7d4e1aa2c4d5e6f7081923"), None);
    assert_eq!(resolve_session_record_root(&key), RecordRoot::GlobalFlat);
}

/// 不分配档恒胜（回归锁 #1 legacy 臂）：legacy/subagent/eval 键即使锚
/// 齐全也永不进树。
#[test]
fn test_record_root_unassigned_kind_never_home() {
    for key in [
        "agent:main:session:legacy",
        "agent:some-agent:session:legacy",
        "subagent:0f3a9c2e",
        "agent:main:subagent:0f3a9c2e",
        "workflow:agent1",
        "eval:1732768000",
    ] {
        write_dispatch_meta(key, Some("0f3a9c2e8b7d4e1aa2c4d5e6f7081923"), Some("chat"));
        assert_eq!(
            resolve_session_record_root(key),
            RecordRoot::GlobalFlat,
            "{key}"
        );
    }
}

/// 锚非法形态诚实回落：home_type 越值域 / home_agent_id 非受控 uuid
/// → GlobalFlat（不猜不炸）。
#[test]
fn test_record_root_invalid_anchors_stay_flat() {
    let k1 = dispatch_unique_key("bad-type");
    write_dispatch_meta(&k1, Some("0f3a9c2e8b7d4e1aa2c4d5e6f7081923"), Some("bogus"));
    assert_eq!(resolve_session_record_root(&k1), RecordRoot::GlobalFlat);

    let k2 = dispatch_unique_key("evil-type");
    write_dispatch_meta(&k2, Some("0f3a9c2e8b7d4e1aa2c4d5e6f7081923"), Some(".."));
    assert_eq!(resolve_session_record_root(&k2), RecordRoot::GlobalFlat);

    let k3 = dispatch_unique_key("bad-id");
    write_dispatch_meta(&k3, Some("not-a-controlled-uuid"), Some("chat"));
    assert_eq!(resolve_session_record_root(&k3), RecordRoot::GlobalFlat);
}

/// GlobalFlat 双读候选单元素（全局平面，两查只在 home 在场时发生）。
#[test]
fn test_record_root_global_flat_candidates_single() {
    let root = RecordRoot::GlobalFlat;
    let cands = root.read_candidates();
    assert_eq!(cands.len(), 1);
    assert_eq!(cands[0], singleton().sessions_log_dir());
    assert_eq!(root.dir(), singleton().sessions_log_dir());
}

/// 缓存失效：meta 重写（mtime/len 变化）与删除后分派读到新真相，
/// 不吃陈旧缓存（内容长度刻意不同，规避 Windows mtime 粒度同刻碰撞）。
#[test]
fn test_meta_cache_invalidation_on_rewrite_and_delete() {
    let key = dispatch_unique_key("cache");
    let id_a = "0f3a9c2e8b7d4e1aa2c4d5e6f7081923";
    let id_b = "1b2a9c2e8b7d4e1aa2c4d5e6f7081999";
    write_dispatch_meta(&key, Some(id_a), Some("chat"));
    let home_a = singleton()
        .workspace()
        .join("agents")
        .join("chat")
        .join(id_a)
        .join("home");
    assert_eq!(
        resolve_session_record_root(&key),
        RecordRoot::SessionHome(home_a.clone())
    );

    // 重写（不同 id + 不同类型段 → 内容长度不同，len 必变）
    write_dispatch_meta(&key, Some(id_b), Some("cluster"));
    let home_b = singleton()
        .workspace()
        .join("agents")
        .join("cluster")
        .join(id_b)
        .join("home");
    assert_eq!(
        resolve_session_record_root(&key),
        RecordRoot::SessionHome(home_b),
        "重写后缓存失效，读到新锚"
    );

    // 删除 meta → 回落 GlobalFlat（缓存摘除分支）
    std::fs::remove_file(meta_path(&key)).unwrap();
    assert_eq!(resolve_session_record_root(&key), RecordRoot::GlobalFlat);
}

/// home_type serde 形态：有值写盘（round-trip 保真）；缺值 skip
/// （存量文件形态零漂移——批次 0 字节不变承诺）。
#[test]
fn test_home_type_serde_roundtrip_and_skip() {
    let k1 = dispatch_unique_key("serde-present");
    write_dispatch_meta(
        &k1,
        Some("0f3a9c2e8b7d4e1aa2c4d5e6f7081923"),
        Some("project"),
    );
    let raw = std::fs::read_to_string(meta_path(&k1)).unwrap();
    assert!(raw.contains("\"home_type\":\"project\""), "{raw}");
    let back = read_session_meta_full(&k1).unwrap();
    assert_eq!(back.home_type.as_deref(), Some("project"));

    let k2 = dispatch_unique_key("serde-absent");
    write_dispatch_meta(&k2, None, None);
    let raw2 = std::fs::read_to_string(meta_path(&k2)).unwrap();
    assert!(!raw2.contains("home_type"), "{raw2}");
    let back2 = read_session_meta_full(&k2).unwrap();
    assert_eq!(back2.home_type, None);

    // 旧形态 meta（无 home_type 键）反序列化 → None（#[serde(default)] 兼容）
    let k3 = dispatch_unique_key("serde-oldshape");
    std::fs::create_dir_all(meta_path(&k3).parent().unwrap()).unwrap();
    std::fs::write(meta_path(&k3), r#"{"title":"old"}"#).unwrap();
    let back3 = read_session_meta_full(&k3).unwrap();
    assert_eq!(back3.home_type, None);
    assert_eq!(back3.home_agent_id, None);
}

// --- v3 硬删整树回收回归锁（2026-11-28 goal 族4/5 实测抓出） ---

/// 硬删对称语义回归锁：树内会话（锚 meta + 记录面全集在树）→
/// delete_chat_log → `agents/{type}/{id}` 整树消失 + 平面 meta 消失。
/// 此前缺陷：ledger/capture 臂排在 meta 删除之后（锚已失效 → 树内漏删），
/// 且 replay.jsonl / llm/ / boundary_objects/ 无删除臂——树内孤儿残留。
#[test]
fn test_delete_chat_log_removes_typed_tree_symmetric_to_trash() {
    let key = dispatch_unique_key("hard-del-tree");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let id = format!("{:032x}", nanos);
    write_dispatch_meta(&key, Some(&id), Some("chat"));
    let id_dir = singleton()
        .workspace()
        .join("agents")
        .join("chat")
        .join(&id);
    let home = id_dir.join("home");
    // 造树内记录面全集（残留面三态：ledger 时序漏删 + replay/llm/boundary_objects 无臂）
    std::fs::create_dir_all(home.join("llm").join("run1")).unwrap();
    std::fs::create_dir_all(home.join("boundary_objects").join("system_prompt")).unwrap();
    for (name, body) in [
        ("chat_log.jsonl", "{\"role\":\"user\"}"),
        ("ledger.jsonl", "{\"seq\":1}"),
        ("replay.jsonl", "{\"t\":\"wal\"}"),
        ("boundary.jsonl", "{}"),
        ("session.json", "{\"key\":\"k\"}"),
        ("todo.json", "[]"),
    ] {
        std::fs::write(home.join(name), body).unwrap();
    }
    std::fs::write(home.join("llm/run1/00.request.md"), "req").unwrap();
    std::fs::write(home.join("boundary_objects/system_prompt/h.txt"), "sys").unwrap();

    crate::chat_log::delete_chat_log(&key);

    assert!(
        !id_dir.exists(),
        "硬删后 agents/chat/{id} 整树必须消失（对称软删整树进站终态）"
    );
    assert!(!meta_path(&key).exists(), "平面 meta sidecar 随删");
    // 幂等：再删一次不炸不建。
    crate::chat_log::delete_chat_log(&key);
    assert!(!id_dir.exists());
}

/// 平面会话（无锚 meta）硬删行为回归：平面四件套消失、零树内副作用。
#[test]
fn test_delete_chat_log_flat_session_unchanged() {
    let key = dispatch_unique_key("hard-del-flat");
    let flat_jsonl = flat_log_path(&key);
    std::fs::create_dir_all(flat_jsonl.parent().unwrap()).unwrap();
    std::fs::write(&flat_jsonl, "{\"role\":\"user\"}").unwrap();
    let mpath = meta_path(&key);
    std::fs::write(&mpath, r#"{"title":"flat"}"#).unwrap();

    crate::chat_log::delete_chat_log(&key);

    assert!(!flat_jsonl.exists(), "平面 jsonl 随删");
    assert!(!mpath.exists(), "平面 meta 随删");
    assert!(
        !singleton().workspace().join("agents").exists()
            || std::fs::read_dir(singleton().workspace().join("agents"))
                .map(|mut it| it
                    .all(|e| e.as_ref().unwrap().file_name().to_string_lossy()
                        != key.replace(':', "_")))
                .unwrap_or(true),
        "无锚会话不得物化树内位"
    );
}

/// BUG-20261219-030 回归：平面会话硬删，四族平面侧车随删——busy 指令队列
/// `.iqueue` / 通告 stash `.notices`（含 `.taking` 崩溃残留）/ wip 中断
/// 现场 `logs/wip/{safe}.jsonl` / replay 台账 `{safe}.replay.jsonl`。旧实现
/// 的级联面集合早于这三族上线：硬删后它们永久滞留平面位（无 TTL、无
/// 清扫臂），同键重建的会话经 lenient 双读继承前任的排队与中断现场，
/// 且残留把新会话钉死在全局平面档。
#[test]
fn test_delete_chat_log_removes_flat_sidecars() {
    let key = dispatch_unique_key("hard-del-sidecars");
    let flat_jsonl = flat_log_path(&key);
    std::fs::create_dir_all(flat_jsonl.parent().unwrap()).unwrap();
    std::fs::write(&flat_jsonl, "{\"role\":\"user\"}").unwrap();
    std::fs::write(meta_path(&key), r#"{"title":"flat"}"#).unwrap();
    let safe = nemesis_utils::sanitize::sanitize_path_segment(&key);
    // `.taking` 残留 = 追加后缀不换扩展（mirror_take_raw 同公式）。
    fn with_suffix(p: &std::path::Path, suffix: &str) -> std::path::PathBuf {
        let mut os = p.as_os_str().to_os_string();
        os.push(suffix);
        std::path::PathBuf::from(os)
    }
    let iqueue = flat_iqueue_path(&key);
    let notices = flat_notices_path(&key);
    let paths = [
        iqueue.clone(),
        with_suffix(&iqueue, ".taking"),
        with_suffix(&iqueue, ".mirror.tmp"),
        notices.clone(),
        with_suffix(&notices, ".taking"),
        with_suffix(&notices, ".mirror.tmp"),
        singleton()
            .workspace()
            .join("logs")
            .join("wip")
            .join(format!("{safe}.jsonl")),
        singleton()
            .boundary_events_dir()
            .join(format!("{safe}.replay.jsonl")),
    ];
    for p in &paths {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "{}\n").unwrap();
    }

    crate::chat_log::delete_chat_log(&key);

    let left: Vec<&std::path::Path> = paths
        .iter()
        .map(std::path::PathBuf::as_path)
        .filter(|p| p.exists())
        .collect();
    assert!(
        left.is_empty(),
        "BUG-20261219-030：四族平面侧车随硬删级联清，滞留: {left:?}"
    );
    // 幂等：再删一次不炸不建。
    crate::chat_log::delete_chat_log(&key);
    assert!(paths.iter().all(|p| !p.exists()));
}

/// BUG-20261220-001：clear 级联 wip / replay ledger / todo（平面形态）。
/// 此前 clear 只截 jsonl + boundary：wip 滞留 = 同键首轮 consume_previous
/// 注入前任「中断现场」；replay 台账滞留 = 已清对话的注入内容（摘要 /
/// 记忆注入正文）仍列在 Logs 面可读；/clear 与 chat.clear 入口连 todo
/// 也不清（sessions.clear 在 web 层单独清，三入口级联面不一致）。
#[test]
fn test_clear_chat_log_cascades_wip_replay_todo_flat() {
    let key = dispatch_unique_key("clear-sidecars");
    let flat_jsonl = flat_log_path(&key);
    std::fs::create_dir_all(flat_jsonl.parent().unwrap()).unwrap();
    std::fs::write(&flat_jsonl, "{\"role\":\"user\"}\n").unwrap();
    let ws = singleton().workspace();
    let safe = nemesis_utils::sanitize::sanitize_path_segment(&key);
    let wip = ws.join("logs").join("wip").join(format!("{safe}.jsonl"));
    let replay = singleton()
        .boundary_events_dir()
        .join(format!("{safe}.replay.jsonl"));
    let todo = nemesis_path::session_todo_file_in_workspace(&ws, &key);
    std::fs::create_dir_all(wip.parent().unwrap()).unwrap();
    // 合法 WipEvent 行（垃圾行 render 空 = consume_previous false，测不到注入窗口）。
    std::fs::write(&wip, "{\"t\":\"text\",\"ts\":1,\"text\":\"前任现场\"}\n").unwrap();
    std::fs::create_dir_all(replay.parent().unwrap()).unwrap();
    std::fs::write(&replay, "{\"kind\":\"request_projection\"}\n").unwrap();
    std::fs::create_dir_all(todo.parent().unwrap()).unwrap();
    std::fs::write(&todo, "{\"items\":[]}").unwrap();
    // 缺陷窗口实证：前任现场可被消费。
    assert!(crate::wip_journal::WipJournal::default().consume_previous(&ws, &key));

    clear_chat_log(&key).unwrap();

    let (rows, _, _, _) = read_chat_log(&key, 10, None);
    assert!(rows.is_empty(), "jsonl 截空（clear 主语义不变）");
    assert!(!wip.exists(), "BUG-20261220-001：wip 现场随清空级联");
    assert!(
        !replay.exists() && crate::replay::load_projection_records(&key).is_empty(),
        "BUG-20261220-001：replay 台账随清空级联"
    );
    assert!(!todo.exists(), "BUG-20261220-001：todo 随清空级联");
    // 级联后注入闸：同键下轮不再注入前任现场。
    assert!(!crate::wip_journal::WipJournal::default().consume_previous(&ws, &key));
    delete_chat_log(&key);
}

/// BUG-20261220-001 同族（typed 树形态）：树内 wip/replay/todo 随清空级联。
#[test]
fn test_clear_chat_log_cascades_wip_replay_todo_typed() {
    let key = dispatch_unique_key("clear-typed-sidecars");
    let raw = format!(
        "{}clear-typed",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    let mut hid = String::new();
    for b in raw.bytes() {
        hid.push_str(&format!("{b:02x}"));
        if hid.chars().count() >= 32 {
            break;
        }
    }
    hid.truncate(32);
    write_dispatch_meta(&key, Some(&hid), Some("chat"));
    let home = singleton()
        .workspace()
        .join("agents")
        .join("chat")
        .join(&hid)
        .join("home");
    std::fs::create_dir_all(&home).unwrap();
    let jsonl = home.join(crate::chat_log::home_files::CHAT_LOG);
    let wip = home.join(crate::chat_log::home_files::WIP);
    let replay = home.join(crate::chat_log::home_files::REPLAY);
    let todo = home.join(crate::chat_log::home_files::TODO);
    std::fs::write(&jsonl, "{\"role\":\"user\"}\n").unwrap();
    std::fs::write(&wip, "{\"t\":\"text\",\"ts\":1,\"text\":\"前任现场\"}\n").unwrap();
    std::fs::write(&replay, "{\"kind\":\"request_projection\"}\n").unwrap();
    std::fs::write(&todo, "{\"items\":[]}").unwrap();
    let ws = singleton().workspace();
    assert!(crate::wip_journal::WipJournal::default().consume_previous(&ws, &key));

    clear_chat_log(&key).unwrap();

    let (rows, _, _, _) = read_chat_log(&key, 10, None);
    assert!(rows.is_empty());
    assert!(!wip.exists() && !replay.exists() && !todo.exists());
    assert!(crate::replay::load_projection_records(&key).is_empty());
    assert!(!crate::wip_journal::WipJournal::default().consume_previous(&ws, &key));
    delete_chat_log(&key);
}

/// BUG-20261220-001（早退臂）：jsonl 缺席（零历史幂等）不清空主语义，
/// 但异常路径滞留的副产物（wip/replay/todo 平面残留）照清——残留不清
/// 则同键下轮注入前任中断现场。
#[test]
fn test_clear_chat_log_cascades_sidecars_even_without_jsonl() {
    let key = dispatch_unique_key("clear-nolog");
    assert!(!chat_log_exists(&key));
    let ws = singleton().workspace();
    let safe = nemesis_utils::sanitize::sanitize_path_segment(&key);
    let wip = ws.join("logs").join("wip").join(format!("{safe}.jsonl"));
    let replay = singleton()
        .boundary_events_dir()
        .join(format!("{safe}.replay.jsonl"));
    let todo = nemesis_path::session_todo_file_in_workspace(&ws, &key);
    for p in [&wip, &replay, &todo] {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "{}").unwrap();
    }

    clear_chat_log(&key).unwrap();

    assert!(
        [wip, replay, todo].iter().all(|p| !p.exists()),
        "BUG-20261220-001：零历史清空也清副产物残留"
    );
    delete_chat_log(&key);
}

/// BUG-20261220-001 配套断言：清空不动 A3 两族（busy 指令队列 / 通告
/// stash 属未投递面，clear 语义 = 会话保留，排队照常投递）。
#[test]
fn test_clear_chat_log_keeps_a3_queues() {
    let key = dispatch_unique_key("clear-a3keep");
    let msg = nemesis_types::channel::InboundMessage::user_ingress("rpc", "s", "c1", "排队指令");
    crate::chat_log::restore_instruction_queue(&key, std::slice::from_ref(&msg));
    assert_eq!(crate::chat_log::read_instruction_queue(&key).len(), 1);
    // 早退臂（jsonl 缺席）：clear 不动 A3。
    clear_chat_log(&key).unwrap();
    assert_eq!(crate::chat_log::read_instruction_queue(&key).len(), 1);
    // 主路径（jsonl 在场）：同样不动 A3。
    append_chat_log(&key, "user", "row");
    clear_chat_log(&key).unwrap();
    let (rows, _, _, _) = read_chat_log(&key, 10, None);
    assert!(rows.is_empty());
    assert_eq!(crate::chat_log::read_instruction_queue(&key).len(), 1);
    delete_chat_log(&key);
}

/// BUG-20261220-002：硬删补齐会话错误记录级联——软删/purge 臂自
/// BUG-20261215-013 起按 sid/trace_id 过滤本会话 episode 行（含全量对话
/// 快照），硬删（不可恢复语义更强）此前漏级联，报文滞留到写满才轮转。
/// 他会话行必须留存（单会话级联不误伤）；清空（clear）刻意不级联。
#[test]
fn test_delete_chat_log_forgets_session_error_episodes() {
    let key = dispatch_unique_key("delete-sep");
    let ws = singleton().workspace();
    let dir = crate::r#loop::session_error_recorder::dir_for(&ws);
    std::fs::create_dir_all(&dir).unwrap();
    let day = chrono::Local::now().format("%Y-%m-%d").to_string();
    // occurrence 行（sid 精确等值）+ outcome 行（trace_id 内嵌键）+
    // 他会话行（留存对照）。
    let row_occ =
        format!("{{\"sid\":\"{key}\",\"trace_id\":\"{key}-1737\",\"class\":\"timeout\"}}");
    let row_out = format!("{{\"trace_id\":\"{key}-1737\",\"outcome\":\"terminal\"}}");
    let row_other = "{\"sid\":\"other-session\",\"trace_id\":\"other-session-1\"}";
    std::fs::write(
        dir.join(format!("{day}.jsonl")),
        format!("{row_occ}\n{row_out}\n{row_other}\n"),
    )
    .unwrap();

    delete_chat_log(&key);

    let kept = std::fs::read_to_string(dir.join(format!("{day}.jsonl"))).unwrap_or_default();
    assert!(
        !kept.contains(&key),
        "BUG-20261220-002：本会话 episode 行（sid + trace_id 两形态）随硬删级联"
    );
    assert!(
        kept.contains("other-session"),
        "BUG-20261220-002：他会话行留存（单会话级联不误伤）"
    );
}
