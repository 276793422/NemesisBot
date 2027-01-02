//! Degraded-path test for `history_search::search` — ISOLATED binary.
//!
//! WHY a dedicated binary (same rationale as `history_search_fts.rs`,):
//! `search()` first tries the FTS index; on ANY DB failure it must degrade to
//! `search_linear` (a direct grep-style scan of `session_logs/*.jsonl`).
//! The in-lib tests never exercised that fallback — the lib test process has
//! a live shared index, and the FTS-family binary above always opens the DB
//! successfully. To force `open_conn` to fail, this process must make the DB
//! path un-openable BEFORE the `INDEX` singleton is first resolved — hence
//! its own binary (process-global `OnceLock`s start fresh here).
//!
//! Mechanism: `<home>/logs/history_index.db` is created as a DIRECTORY —
//! SQLite cannot open a directory as a database, so `Connection::open`
//! fails, `with_conn` yields `None`, `search_fts` yields `None`, and
//! `search` must fall through to the linear scan and still answer.

use nemesis_agent::chat_log::{append_chat_log, read_chat_log};
use nemesis_agent::history_search::{index_db_path, search, search_in_session};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

static FAMILY_LOCK: Mutex<()> = Mutex::new(());
static FAMILY_HOME: OnceLock<PathBuf> = OnceLock::new();

/// 按记录面分派解析会话 jsonl 真实路径（meta sidecar 树内锚优先，回落
/// 平面）——撕裂行夹具向记录文件追加原始坏字节的落点（与 FTS 家族
/// `history_search_fts.rs` 同款 helper）。
fn session_record_path(stem: &str) -> PathBuf {
    let pm = nemesis_path::default_path_manager();
    let logs_dir = pm.sessions_log_dir();
    let flat = logs_dir.join(format!("{stem}.jsonl"));
    std::fs::read_to_string(logs_dir.join(format!("{stem}.meta.json")))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|meta| {
            let t = meta["home_type"].as_str()?;
            let id = meta["home_agent_id"].as_str()?;
            Some(
                pm.workspace()
                    .join("agents")
                    .join(t)
                    .join(id)
                    .join("home")
                    .join("chat_log.jsonl"),
            )
        })
        .unwrap_or(flat)
}

fn fresh_session(prefix: &str) -> String {
    format!(
        "test:degraded:{prefix}:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

fn family_guard() -> MutexGuard<'static, ()> {
    let guard = FAMILY_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    FAMILY_HOME.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!(
            "nb_fts_degraded_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // SAFETY: set_var happens once, under FAMILY_LOCK, before any other
        // test thread in THIS binary can resolve a path (env-test-race-lock
        // pattern).
        unsafe { std::env::set_var("NEMESISBOT_HOME", &dir) };
        // Bake the singleton to the tempdir BEFORE sabotaging the DB path.
        let _ = nemesis_path::default_path_manager();
        // Sabotage: make the index DB path a directory → open always fails.
        let db = index_db_path();
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        std::fs::create_dir(&db).expect("pre-create history_index.db as a dir");
        dir
    });
    guard
}

#[test]
fn search_degrades_to_linear_when_db_unopenable() {
    let _g = family_guard();
    let key = format!(
        "test:degraded:{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    append_chat_log(&key, "user", "degradedpathmarker unique phrase qq9");
    append_chat_log(&key, "assistant", "linear scan should still see this reply");

    // With the DB un-openable this MUST come from search_linear.
    let hits = search("degradedpathmarker", 10);
    assert!(
        !hits.is_empty(),
        "search must degrade to linear scan and still answer"
    );
    assert_eq!(
        hits[0].session_key,
        key.replace(':', "_"),
        "hit must come from the session we just wrote"
    );
    assert_eq!(hits[0].role, "user");
    assert!(
        hits[0].snippet.contains("degradedpathmarker"),
        "snippet carries the matched content: {}",
        hits[0].snippet
    );

    // The assistant line is findable too (scan covers all lines, not just user).
    let hits2 = search("linear scan should still see", 10);
    assert!(
        hits2
            .iter()
            .any(|h| h.role == "assistant" && h.session_key == key.replace(':', "_")),
        "assistant turn reachable via degraded path"
    );

    // No-hit query stays empty (not an error, not a false positive).
    assert!(search("zebraunicornmissing", 10).is_empty());

    nemesis_agent::chat_log::delete_chat_log(&key);
}

#[test]
fn degraded_db_never_breaks_empty_query_short_circuit() {
    let _g = family_guard();
    // Empty/whitespace query short-circuits before any DB touch — must hold
    // in the degraded state as well.
    assert!(search("", 10).is_empty());
    assert!(search("   ", 10).is_empty());
}

// ---------------------------------------------------------------------------
// （2027-01-02 历史消息选择器）线性降级臂：会话过滤 + 坐标系往返。索引
// 库打不开时选择器搜索全部落到这里——命中 `seq` 必须与 `read_chat_log`
// 的 raw 行号坐标同源（`before_index = seq + 1` 窗口末条即命中行）。
// ---------------------------------------------------------------------------

/// 线性臂的会话过滤：`search_in_session` 只扫目标文件、只回目标会话的
/// 命中（`session_key` = stem，与索引列同值）；其余会话的同词行不进
/// 结果；会话内无此词 / 无此会话 / 空查询 = 空；limit 生效。
#[test]
fn search_in_session_scopes_to_target_session_in_linear_arm() {
    let _g = family_guard();
    let k1 = fresh_session("scope1");
    let k2 = fresh_session("scope2");
    let stem1 = k1.replace(':', "_");
    let stem2 = k2.replace(':', "_");
    append_chat_log(&k1, "user", "linear scope probe bandersnatch one");
    append_chat_log(&k1, "assistant", "linear scope probe bandersnatch two");
    append_chat_log(&k2, "user", "linear scope probe bandersnatch three");

    // 线性臂可达性前提：跨会话形态两侧行都在。
    let all: Vec<_> = search("bandersnatch", 50)
        .into_iter()
        .filter(|h| h.session_key == stem1 || h.session_key == stem2)
        .collect();
    assert_eq!(all.len(), 3, "cross-session linear scan: {all:?}");

    let hits1 = search_in_session("bandersnatch", 50, &k1);
    assert_eq!(hits1.len(), 2, "only session 1: {hits1:?}");
    assert!(hits1.iter().all(|h| h.session_key == stem1));
    assert_eq!(hseq(&hits1), vec![0, 1], "file line order");
    let hits2 = search_in_session("bandersnatch", 50, &k2);
    assert_eq!(hits2.len(), 1, "only session 2: {hits2:?}");
    assert_eq!(hseq(&hits2), vec![0]);

    assert_eq!(search_in_session("bandersnatch", 1, &k1).len(), 1, "limit");
    assert!(search_in_session("bandersnatch", 50, "test:degraded:absent").is_empty());
    assert!(search_in_session("zebraunicorn", 50, &k1).is_empty());
    assert!(search_in_session("   ", 50, &k1).is_empty());

    nemesis_agent::chat_log::delete_chat_log(&k1);
    nemesis_agent::chat_log::delete_chat_log(&k2);
}

/// BUG-20261222-009 同族（线性降级读侧）回归锁：撕裂行（非法 UTF-8）
/// 与纯空白行夹在记录之间，其后记录照常可检索且 `seq` 与
/// `read_chat_log` raw 行号同源。旧行为：`lines().map_while(Result::ok)`
/// 在撕裂行静默截断 → 其后记录不可检索；空白行被计数 → seq 整体后移
/// 一位（命中 → 取行错位）。
#[test]
fn torn_line_does_not_truncate_linear_scan_and_keeps_coordinates() {
    use std::io::Write as _;
    let _g = family_guard();
    let k = fresh_session("torn");
    let stem = k.replace(':', "_");
    append_chat_log(&k, "user", "intact head row frumious");
    let path = session_record_path(&stem);
    assert!(
        path.is_file(),
        "fixture file must exist before raw append: {}",
        path.display()
    );
    {
        // 「撕」的 UTF-8 三字节只写前两字节（非法 UTF-8）+ 换行 + 纯空白
        // 行：崩溃残留的确定性替身。
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open record for raw append");
        f.write_all(b"{\"role\":\"user\",\"content\":\"torn tail zanzibar \xe6\x92\n\n")
            .expect("raw torn bytes written");
    }
    append_chat_log(&k, "assistant", "after torn line mimsy");
    append_chat_log(&k, "user", "last row after torn galumph");

    // 读面（前提，-009 契约）：头行 + 撕裂行 + 其后两行；纯空白行不计。
    let (_, total, _, _) = read_chat_log(&k, 1, None);
    assert_eq!(total, 4, "raw line coordinates");

    // 撕裂行之后的记录可检索（旧行为：线性扫描在撕裂行截断，必红）。
    let mimsy: Vec<_> = search("mimsy", 50)
        .into_iter()
        .filter(|h| h.session_key == stem)
        .collect();
    assert_eq!(mimsy.len(), 1, "{mimsy:?}");
    let hits = search_in_session("galumph", 50, &k);
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(mimsy[0].seq, 2, "torn line occupies raw line 1");
    assert_eq!(hits[0].seq, 3);

    // 往返：命中 seq → 取回同一行。
    let (page, _, _, oldest) = read_chat_log(&k, 1, Some(hits[0].seq + 1));
    assert_eq!(page.len(), 1);
    assert_eq!(page[0]["content"], "last row after torn galumph");
    assert_eq!(oldest, 3);

    nemesis_agent::chat_log::delete_chat_log(&k);
}

/// 命中行的 `seq` 序列（断言辅助）。
fn hseq(hits: &[nemesis_agent::history_search::HistoryHit]) -> Vec<usize> {
    hits.iter().map(|h| h.seq).collect()
}

/// 库位被目录占住时的 open 失败必须零成本（2027-01-02）：恢复阶梯对
/// 目录走 `remove_file` 恒败 → 10 次退避重试约 4.4s/次，且全程持 INDEX
/// 锁——停摆期间每条消息的 append 钩子、每次搜索都白付一遍（本二进制
/// 修复前 4 则用例要跑 88s）。修复 = 目录形态在删除阶梯之前诚实快失败。
/// 回归锁：停摆态连续 20 次检索的墙钟 < 20s（旧形态 ≈ 88s = 20×4.4s，
/// 对上限是 4 倍余量必红；新形态每次 = 一次失败的 open + 一次 is_dir +
/// 线性扫描，毫秒级，对上限三个数量级余量）。
#[test]
fn directory_blocked_open_failure_is_zero_cost() {
    let _g = family_guard();
    let k = fresh_session("fastfail");
    append_chat_log(&k, "user", "zero cost probe tumtum");

    let started = std::time::Instant::now();
    for _ in 0..20 {
        assert_eq!(
            search_in_session("tumtum", 10, &k).len(),
            1,
            "linear arm still answers while the index is down"
        );
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < std::time::Duration::from_secs(20),
        "directory-blocked open must fail fast; 20 searches took {elapsed:?}"
    );

    nemesis_agent::chat_log::delete_chat_log(&k);
}
