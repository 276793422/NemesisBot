//! FTS history-search family — ISOLATED test binary (/ debt).
//!
//! WHY a dedicated integration binary instead of `src/history_search/tests.rs`:
//! `default_path_manager()` is a process-global `OnceLock` singleton whose
//! home is baked by the FIRST resolver in the process. In the lib test binary
//! (~1400 sibling tests) that first call belongs to whichever thread wins the
//! startup race, so the home is `~/.nemesisbot` — shared with every other
//! test binary in the workspace (`agent_*.jsonl` / `session1.jsonl`
//! leftovers and a stray `history_index.db-journal` accumulate there). That
//! sharing is the fts_chinese flake family's root cause: ghost rows from
//! crashed prior runs can satisfy unfiltered count assertions
//! (`test_index_append_incremental`'s `len() == 1`), and any concurrent
//! writer to the same SQLite db contends with reindex.
//!
//! In THIS binary the only tests are this family, so a one-time init guard
//! can set `NEMESISBOT_HOME` to a fresh per-process tempdir BEFORE the
//! singleton's first resolution (env-test-race-lock-pattern adapted: the env
//! write happens once, under the family lock, ahead of any path access).
//! Every run starts from an empty home — no cross-run ghosts, no
//! cross-binary contention — without touching production code. The
//! assertions are byte-identical to the ones that used to live in the lib
//! tests; only the isolation harness is new.
//!
//! NOTE for maintainers: do NOT move these back into the lib tests file —
//! they lose home isolation the moment a sibling test resolves the singleton
//! first. Pure helpers (`cjk_bigrams` / `render_hits` / empty-query
//! short-circuit) remain unit-tested in `src/history_search/tests.rs`.

use nemesis_agent::chat_log::{
    append_chat_log, clear_chat_log, delete_chat_log, read_chat_log, truncate_chat_log_rows,
};
use nemesis_agent::history_search::{
    append_guard, reindex_session_logs, search, search_in_session,
};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, OnceLock};

/// Serialize the family: they share the per-process home's session dir and
/// the global FTS index state, so interleaving reindex/search across threads
/// would race (same contract the old in-lib IDX_LOCK had).
static FAMILY_LOCK: Mutex<()> = Mutex::new(());

/// Per-process isolated home (created+set exactly once, before this binary
/// resolves any path). `resolve_home_dir()` joins `.nemesisbot` onto the env
/// value, so the actual home is `<tempdir>/.nemesisbot`.
static FAMILY_HOME: OnceLock<PathBuf> = OnceLock::new();

/// Acquire the family lock AND make sure the isolated home is live.
/// Call at the top of every test; keep the guard alive for the whole body.
fn family_guard() -> MutexGuard<'static, ()> {
    let guard = FAMILY_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let home = FAMILY_HOME.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!(
            "nb_fts_home_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // env mutation happens exactly once in this binary's lifetime, while
        // every other family test is blocked on FAMILY_LOCK — no env race.
        // SAFETY: set_var while other threads may run is UB-adjacent in
        // general; here the FAMILY_LOCK guard (held by the caller) blocks
        // every other test thread in this binary before any of them touch
        // env or paths.
        unsafe { std::env::set_var("NEMESISBOT_HOME", &dir) };
        // Bake the singleton NOW (first resolution in this process) so all
        // chat_log / history_search writes land under the tempdir.
        let _ = nemesis_path::default_path_manager();
        dir
    });
    debug_assert!(home.is_absolute());
    guard
}

/// Unique session key per call (nanos suffix). Under the per-process home no
/// prior-run leftovers can exist, so no family purge is needed anymore.
fn fresh_session(prefix: &str) -> String {
    format!(
        "test:hs:{}:{}",
        prefix,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// regression (found by the strict-completion final regression):
/// deleting a session's chat log must purge its FTS rows on the next
/// reindex — pre-fix, deleted files' rows lingered forever (ghost hits
/// accumulated across runs until they pushed live sessions out of the
/// search window; in production a deleted session stayed searchable).
#[test]
fn test_reindex_purges_deleted_session_rows() {
    let _g = family_guard();
    let k = fresh_session("ghost");
    append_chat_log(&k, "user", "ghostsessionmarker unique phrase zq7");
    reindex_session_logs();
    assert!(
        !search("ghostsessionmarker", 10).is_empty(),
        "must hit before delete"
    );

    delete_chat_log(&k);
    reindex_session_logs();
    let hits = search("ghostsessionmarker", 10);
    assert!(
        hits.iter().all(|h| h.session_key != k.replace(':', "_")),
        "deleted session's rows must be purged, got {:?}",
        hits.iter().map(|h| &h.session_key).collect::<Vec<_>>()
    );
}

#[test]
fn test_fts_chinese_cross_session() {
    let _g = family_guard();
    let k1 = fresh_session("zh1");
    let k2 = fresh_session("zh2");
    append_chat_log(&k1, "user", "请帮我部署文档系统到测试环境");
    append_chat_log(&k2, "user", "今天天气不错");
    append_chat_log(&k2, "assistant", "是的，适合出门散步");

    // Lazy full index then search a SHORT Chinese phrase that only the
    // bigram column can match (unicode61 would treat 部署文档... as one
    // token).
    reindex_session_logs();
    let hits = search("部署 文档", 20);
    assert!(
        hits.iter().any(|h| h.session_key == k1.replace(':', "_")),
        "must hit the deployment session: {:?}",
        hits.iter().map(|h| &h.session_key).collect::<Vec<_>>()
    );
    assert!(!hits.iter().any(|h| h.session_key == k2.replace(':', "_")));

    delete_chat_log(&k1);
    delete_chat_log(&k2);
}

#[test]
fn test_fts_english_and_snippet() {
    let _g = family_guard();
    let k = fresh_session("en");
    append_chat_log(&k, "user", "the quick brown fox jumps over the lazy dog");
    append_chat_log(&k, "assistant", "a plain reply about something else");
    reindex_session_logs();

    let hits = search("brown fox", 10);
    assert!(!hits.is_empty(), "english phrase hits");
    let h = &hits[0];
    assert_eq!(h.role, "user");
    // Same ghost-row lesson as the incremental test: pin the session so a
    // stale row from a deleted prior-run file can never satisfy the assert.
    assert_eq!(h.session_key, k.replace(':', "_"));
    assert!(h.snippet.contains("brown"), "snippet: {}", h.snippet);

    // No-hit query returns empty (not an error).
    assert!(search("zebraunicorn", 10).is_empty());

    delete_chat_log(&k);
}

#[test]
fn test_reindex_idempotent() {
    let _g = family_guard();
    let k = fresh_session("idem");
    let stem = k.replace(':', "_");
    append_chat_log(&k, "user", "idempotency probe content xyzzy");
    // First index.
    reindex_session_logs();
    // A second full pass must not duplicate this session's rows (the
    // DELETE-before-INSERT per-file contract), even if a concurrent test
    // touched OTHER files (the global "changed" count is racy across tests;
    // per-stem row count is the real correctness invariant).
    reindex_session_logs();
    let hits: Vec<_> = search("xyzzy", 50)
        .into_iter()
        .filter(|h| h.session_key == stem)
        .collect();
    assert_eq!(hits.len(), 1, "no duplicates for this session: {hits:?}");

    delete_chat_log(&k);
}

#[test]
fn test_index_append_incremental() {
    let _g = family_guard();
    let k = fresh_session("incr");
    // Full-index first (marks the file known).
    append_chat_log(&k, "user", "before marker plugh");
    reindex_session_logs();
    // Append AFTER indexing — index_append should pick it up without a
    // full reindex.
    append_chat_log(&k, "assistant", "after marker wabbajack");
    let hits = search("wabbajack", 10);
    assert_eq!(
        hits.len(),
        1,
        "appended row indexed incrementally: {hits:?}"
    );
    assert_eq!(hits[0].role, "assistant");
    // Key assertion: without it a STALE row from a deleted prior-run file
    // could satisfy this test (which is exactly how the raw-key/stem lookup
    // mismatch in index_append stayed masked — ghost rows answered the
    // query while the real append was never indexed).
    assert_eq!(hits[0].session_key, k.replace(':', "_"));

    delete_chat_log(&k);
}

/// The chat_log append path holds the index mutex across file-write +
/// incremental insert. Regression lock: a reindex racing that window must
/// BLOCK (not observe the "written but not yet indexed" state and then let
/// index_append re-insert the same line at a phantom MAX(seq)+1).
/// Deterministic — the shared mutex, not timing, forces the ordering; the
/// only timed part waits for the spawned thread to reach reindex and is
/// allowed to overshoot (a weak "blocked" assert can only over-pass, the
/// "completes after drop" join is the hard half).
#[test]
fn test_append_guard_excludes_reindex() {
    let _g = family_guard();
    let k = fresh_session("race");
    append_chat_log(&k, "user", "race guard probe quux");
    reindex_session_logs();

    let mut guard = append_guard().expect("index lock healthy");
    guard.index_append(&k, "assistant", "locked append frobnicate", "");

    let (tx, rx) = std::sync::mpsc::channel();
    let h = std::thread::spawn(move || {
        tx.send(()).ok(); // reindex entered
        reindex_session_logs();
        tx.send(()).ok(); // reindex finished
    });
    // 30s 预算只兜极端负载下的 spawn 调度延迟（消息到达即返回，正常路径
    // 零成本）；「blocked」断言由互斥保证，与等待预算无关。
    rx.recv_timeout(std::time::Duration::from_secs(30))
        .expect("reindex thread started");
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        rx.recv_timeout(std::time::Duration::from_millis(200))
            .is_err(),
        "reindex must block while the append guard is held"
    );
    drop(guard);
    h.join().expect("reindex thread joins");
    rx.recv_timeout(std::time::Duration::from_secs(30))
        .expect("reindex completes after guard drop");

    // The locked variant indexed the row exactly once (and the racing
    // reindex — which re-read the unchanged file — must not have doubled it).
    let stem = k.replace(':', "_");
    let hits: Vec<_> = search("frobnicate", 50)
        .into_iter()
        .filter(|h| h.session_key == stem)
        .collect();
    assert_eq!(
        hits.len(),
        1,
        "locked append indexed exactly once: {hits:?}"
    );

    delete_chat_log(&k);
}

/// After a truncation the incremental hook's MAX(seq)+1 baseline is stale
/// (DB rows no longer match file line numbers). The hook must skip until
/// the next full reindex — pre-fix it inserted the appended row at a
/// phantom seq (pointing at no file line) and the truncated-away content
/// kept answering queries until the session's next append healed it.
#[test]
fn test_truncate_invalidates_incremental_baseline() {
    let _g = family_guard();
    let k = fresh_session("trunc");
    let stem = k.replace(':', "_");
    append_chat_log(&k, "user", "ancient line doomed qvex");
    append_chat_log(&k, "assistant", "second line slorvex also doomed");
    reindex_session_logs();

    // Keep only the first row (rewind-style truncation). v3 记录面接线后
    // assigned 键的 chat_log 落树内（agents/{类型}/{id}/home/chat_log.jsonl），
    // 平面路径手拼会 NotFound——改走 read_chat_log 分派读（按内容标记取行，
    // 不依赖窗口序）。
    let (rows, _total, _more, _oldest) = read_chat_log(&k, usize::MAX, None);
    let kept: Vec<serde_json::Value> = rows
        .into_iter()
        .filter(|r| r.to_string().contains("ancient line doomed qvex"))
        .collect();
    assert_eq!(kept.len(), 1, "按内容标记恰好取到首行: {kept:?}");
    let written = truncate_chat_log_rows(&k, &kept);
    assert_eq!(written, 1);

    // Append after truncation: the hook must NOT touch the DB (baseline
    // invalidated). Pre-fix this produced a phantom row searchable before
    // any reindex.
    append_chat_log(&k, "user", "fresh tail after truncate zorph");
    let hits = search("zorph", 10);
    assert!(
        hits.is_empty(),
        "post-truncate append must wait for full reindex, got {hits:?}"
    );

    // Full rebuild: searchable with the CORRECT seq (file line 1), and the
    // truncated-away content is gone.
    reindex_session_logs();
    let hits: Vec<_> = search("zorph", 50)
        .into_iter()
        .filter(|h| h.session_key == stem)
        .collect();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].seq, 1, "seq must match the file line index");
    assert!(
        search("slorvex", 50).iter().all(|h| h.session_key != stem),
        "truncated-away content must be purged"
    );

    delete_chat_log(&k);
}

/// Same contract as truncation, through `clear_chat_log` (separate write
/// path): after a clear the hook must skip until the next full reindex.
#[test]
fn test_clear_invalidates_incremental_baseline() {
    let _g = family_guard();
    let k = fresh_session("clr");
    append_chat_log(&k, "user", "pre-clear content doomleaf");
    reindex_session_logs();

    clear_chat_log(&k).expect("clear succeeds");
    append_chat_log(&k, "user", "post-clear first row mendicorn");
    let hits = search("mendicorn", 10);
    assert!(
        hits.is_empty(),
        "post-clear append must wait for full reindex, got {hits:?}"
    );

    reindex_session_logs();
    let stem = k.replace(':', "_");
    let hits: Vec<_> = search("mendicorn", 50)
        .into_iter()
        .filter(|h| h.session_key == stem)
        .collect();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].seq, 0);

    delete_chat_log(&k);
}

/// Deleting a session then recreating the SAME key: the old DB rows must
/// not serve as the incremental hook's baseline (pre-fix the recreated
/// session's first append landed at the stale MAX(seq)+1 — a phantom seq
/// that no file line matches).
#[test]
fn test_delete_invalidates_recreated_session_baseline() {
    let _g = family_guard();
    let k = fresh_session("recreate");
    append_chat_log(&k, "user", "first incarnation blenko");
    reindex_session_logs();
    delete_chat_log(&k);

    append_chat_log(&k, "user", "second incarnation cruft");
    let hits = search("cruft", 10);
    assert!(
        hits.is_empty(),
        "post-delete append must wait for full reindex, got {hits:?}"
    );

    reindex_session_logs();
    let stem = k.replace(':', "_");
    let hits: Vec<_> = search("cruft", 50)
        .into_iter()
        .filter(|h| h.session_key == stem)
        .collect();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].seq, 0);

    delete_chat_log(&k);
}

/// 回归锁（BUG-20261107-023 同族对称面）：软删（trash_chat_log）把 jsonl
/// 移出 session_logs 后，FTS 增量钩子不得再以旧 DB 行为基线推 seq——同键
/// 复用（复合通道键同节点同 chat 重开真实可达）的重建会话第一行若按旧
/// MAX(seq)+1 插入，seq 与文件行号错位。trash 成功后必须摘除索引登记
/// （与 delete_chat_log 的级联 invalidate 同族）。
#[test]
fn test_trash_invalidates_incremental_baseline() {
    let _g = family_guard();
    let k = fresh_session("trashinv");
    append_chat_log(&k, "user", "trashed incarnation deltic");
    reindex_session_logs();

    let entry = nemesis_agent::chat_trash::trash_chat_log(&k, "single")
        .expect("trash succeeds")
        .expect("material moved");
    // 同键重建（复合键复用形态）：增量钩子必须诚实让位（登记已摘）。
    append_chat_log(&k, "user", "reincarnated after trash eurynome");
    let hits = search("eurynome", 10);
    assert!(
        hits.is_empty(),
        "post-trash append must wait for full reindex, got {hits:?}"
    );

    // 全量重建：seq = 新文件行号 0；旧 incarnation 的内容随条目离开
    // session_logs，孤儿清扫不再应答。
    reindex_session_logs();
    let stem = k.replace(':', "_");
    let hits: Vec<_> = search("eurynome", 50)
        .into_iter()
        .filter(|h| h.session_key == stem)
        .collect();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].seq, 0);
    assert!(
        search("deltic", 50).iter().all(|h| h.session_key != stem),
        "trashed incarnation's rows must be purged"
    );

    // 清场：回收站条目 + 重建的 live jsonl。
    nemesis_agent::chat_trash::trash_purge(&entry).unwrap();
    delete_chat_log(&k);
}

// ---------------------------------------------------------------------------
// BUG-20261115-029 回归锁：CLI 与 gateway 并开同一 history_index.db 的
// 跨进程竞争面。外部连接（同进程另一 Connection，锁语义与另一进程一致）
// 持写锁做测试替身。两则测试都以「旧行为必红、新行为绿」设计：
// 旧行为 = 无 busy_timeout（撞锁立即 SQLITE_BUSY 丢行）+ 失败仍登记 mtime
// （半索引文件被恒跳过，尾部缺口持久到 mtime 再变）。
// ---------------------------------------------------------------------------

/// busy_timeout 通路：外部写锁期间落盘的增量插行必须退避等锁落行，而不
/// 是瞬间 BUSY 丢行。search 不经 reindex 直查——证明行确实由增量路径在
/// 锁窗口内落库（旧行为查不到）。
///
/// 确定性设计（2026-11-30 偶发根治）：提交线程改信道握手，放行点 =
/// 「文件行可见」。write_chat_entry 的写入顺序是取 append_guard → 写
/// 文件行 → 持同锁插索引（chat_log.rs 单一顺序），文件行可见严格先于
/// 索引插入尝试；轮询文件只读不触碰索引互斥。行可见后再给 250ms 余量
/// 确保插入语句已进入锁内尝试（写→插 µs 级；若 busy 通路已坏、插入瞬
/// 间失败，这 250ms 不会让它复活——「旧行为必红」性质保持）。旧形态的
/// 固定 300ms 提交依赖负载下主线程 50ms 内到达插入点——极端负载下插入
/// 晚于提交 = 退避场景形同虚设（回归锁失效方向）；握手后顺序由测试强制。
#[test]
fn test_busy_timeout_lets_incremental_append_through_external_lock() {
    let _g = family_guard();
    let k = fresh_session("busy");
    append_chat_log(&k, "user", "baseline before lock yonder");
    reindex_session_logs();

    let db_path = nemesis_agent::history_search::index_db_path();
    let ext = rusqlite::Connection::open(&db_path).expect("external conn opens");
    ext.execute_batch("BEGIN IMMEDIATE;")
        .expect("external write lock taken");
    // 提交线程等信号：文件行可见 + 余量之前不放行。
    let (commit_tx, commit_rx) = std::sync::mpsc::channel();
    let h = std::thread::spawn(move || {
        commit_rx.recv().expect("commit signal received");
        ext.execute_batch("COMMIT;").expect("external commit");
    });

    // 后台 append：行落文件 → 尝试插索引（被外部锁退避阻塞或已落行）。
    let k2 = k.clone();
    let h2 = std::thread::spawn(move || {
        append_chat_log(&k2, "assistant", "locked window marker xq9z");
    });

    // 放行点 = 文件行可见（严格先于索引插入尝试；30s 预算只兜调度极端
    // 延迟，正常 <10ms）。v3 记录面接线后 assigned 键的 chat_log 落树内
    // （agents/{类型}/{id}/home/chat_log.jsonl），平面路径手拼恒等不到
    // （a40f456b7 sweep 漏改本处；truncate 测试同因已改分派读）——按
    // meta sidecar 锚解析真实记录位（sidecar 定形期先于首行落盘，恒在
    // 场）；sidecar 缺席 = 未分配档回落平面。纯 fs 只读不触碰索引互斥：
    // 放行点必须先于插入尝试可见，不能经任何取锁读法（write_chat_entry
    // 持 fts_guard 跨「文件写 + 索引插行」）。
    let stem = k.replace(':', "_");
    let pm = nemesis_path::default_path_manager();
    let logs_dir = pm.sessions_log_dir();
    let flat = logs_dir.join(format!("{stem}.jsonl"));
    let tree = std::fs::read_to_string(logs_dir.join(format!("{stem}.meta.json")))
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
        });
    let path = tree.unwrap_or(flat);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    loop {
        let seen = std::fs::read_to_string(&path)
            .map(|s| s.contains("xq9z"))
            .unwrap_or(false);
        if seen {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "append never wrote the jsonl line (thread lost?)"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // 余量：插入语句确实到达锁内；commit 之后 busy 退避中的重试必然落行
    // （预算 5s >> 250ms，极端调度延迟下插入晚于提交也只会无竞争落行=绿）。
    std::thread::sleep(std::time::Duration::from_millis(250));
    commit_tx.send(()).expect("commit signal sent");
    h.join().expect("commit thread joins");
    h2.join().expect("append thread joins");

    // 不 reindex 直查：行必须已在增量路径落库。
    let hits: Vec<_> = search("xq9z", 50)
        .into_iter()
        .filter(|hit| hit.session_key == stem)
        .collect();
    assert_eq!(
        hits.len(),
        1,
        "incremental append must survive a short external lock: {hits:?}"
    );

    delete_chat_log(&k);
}

/// 半索引不留死账：外部锁持有超过 busy_timeout 窗口时 reindex 的 DELETE
/// 必然失败——本文件必须诚实让位（不索引、不登记 mtime），锁释放后的
/// 下一轮 reindex 整文件重建成功并可检索。旧行为：失败仍登记 mtime →
/// 后续 reindex 恒按 fresh 跳过 → 尾部缺口持久。
///
/// 确定性设计（2026-11-30 偶发根治，两处）：
/// ① 提交时机改信道握手——rows==0 断言通过之前外部锁绝不释放。SQLite
///    默认 busy handler 的放弃判据是「计划睡眠累计预算」而非墙钟
///    deadline：负载下每次 sleep 实际执行超出计划值，放弃点墙钟漂移
///    （隔离实验 30 样本 5.58~6.34s 双峰，精确劈在锁释放点）——若锁恰
///    在最后一次允许的重试睡醒后才释放，该次重试合法成功（DELETE Ok →
///    rows=1）。固定提交时刻的旧形态在该机制下于负载机上 27% 假红
///    （4/15 复现）；握手后提交时机由主线程在断言前提成立后才放行。
/// ② 注册摘除（invalidate_session）替代「追加触发 mtime 变化」作为
///    reindex 重读本文件的触发器：reindex 的增量判定读 read_dir +
///    DirEntry::metadata 的枚举数据，CPU 饱和下 NTFS 元数据刷新可被
///    系统工作线程饿到秒级以上（独立探针 40 样本实测：19 例追加+关
///    句柄后 30s 内枚举 mtime 不更新）——追加后 mtime 滞后 =
///    skipped_fresh 空转让 rows==0 假通过、rows2 同因归零假红（负载
///    实测 2.10s 快败形态，原版与本用例共用该前提）。摘登记后 reindex
///    恒走「从未索引」路径，DELETE-first/失败不登记/锁释放后重建的
///    契约照常被锁死（旧行为死登记 → rows2 恒 0 仍必红），且断言前提
///    与枚举元数据可见性完全解耦。
#[test]
fn test_reindex_under_external_lock_leaves_no_stale_registration() {
    let _g = family_guard();
    let k = fresh_session("stale");
    append_chat_log(&k, "user", "registered baseline marlinspike");
    reindex_session_logs();
    append_chat_log(&k, "assistant", "tail marker after mtime lemgrino");
    // ② 摘登记：DELETE-first 路径必然执行，不再依赖追加后 mtime 的枚举
    // 可见性（skipped_fresh 空转通道封死）。
    nemesis_agent::history_search::invalidate_session(&k);

    let db_path = nemesis_agent::history_search::index_db_path();
    let ext = rusqlite::Connection::open(&db_path).expect("external conn opens");
    ext.execute_batch("BEGIN IMMEDIATE;")
        .expect("external write lock taken");
    // 提交线程等信号：rows 已定（DELETE 已失败让位）之前不放行。
    let (commit_tx, commit_rx) = std::sync::mpsc::channel();
    let h = std::thread::spawn(move || {
        commit_rx.recv().expect("commit signal received");
        ext.execute_batch("COMMIT;").expect("external commit");
    });

    // 家族内其它文件均已删除/已登记（mtime 未变 → fresh 跳过），计数只
    // 反映本文件：锁持有期间不得计为已索引（旧行为在此 = 1，必红）。
    let rows = reindex_session_logs();
    assert_eq!(rows, 0, "locked file must not be counted as indexed");

    commit_tx.send(()).expect("commit signal sent");
    h.join().expect("commit thread joins");

    // 锁释放后的下一轮 reindex：本文件已变化且未登记 → 整文件重建。
    // 旧行为（死登记）此轮按 fresh 跳过 → 计数 0 且查不到（必红）。
    let rows2 = reindex_session_logs();
    assert!(
        rows2 >= 1,
        "released lock must allow full rebuild, got {rows2}"
    );
    delete_chat_log(&k);
}

/// 按记录面分派解析会话 jsonl 真实路径（meta sidecar 树内锚优先，回落
/// 平面）——v3 记录面接线后 assigned 键的 chat_log 落树内，平面路径手拼
/// 会 NotFound（与 busy 测试的锚定模式同源；本 helper 供读侧失败臂用例
/// 解析「文件在场但不可读」的目标位）+ 撕裂行夹具的落点（下方选择器
/// 坐标系用例跨平台直接向记录文件追加原始坏字节）。
// 调用者：(a) 臂（Windows 形态）+ 撕裂行夹具两则（跨平台）——helper 不设
// 平台门：Linux 上仍有调用者，不会沦为死代码（平台分叉夹具纪律：只门
// 测试漏门 helper = Linux CI 假红）。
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

// ---------------------------------------------------------------------------
// BUG-20261211-009 回归锁：index_one_jsonl 读侧失败臂（BUG-20261115-029
// 修复只堵了 DB 插行臂，读侧两条失败形态仍落穿到 mtime 登记——「半途
// 失败仍登记 mtime」毒化形态的读侧残留）。(a) open 失败（Windows AV/
// 索引器瞬时排他锁的确定性替身 = share_mode 0 独占句柄）；(b) 行读 IO
// 失败（unix 上 File::open(目录) 成功、首行 read EISDIR 的确定性替身）。
// 旧行为两臂都把「旧行已清 + 部分或零行插入 + mtime 登记」固化成持久
// 空/半索引：后续 reindex 按 fresh 跳过，会话在 FTS 里失踪到 mtime 再变
// （静默会话永久失踪；FTS 正常返回空 → 线性兜底不触发）。修复 = open
// 先于 DELETE（open 失败在任何 DB 变更前让位）+ 读完整性闸（行读 Err
// 不登记，与插行失败臂同纪律）。
// ---------------------------------------------------------------------------

/// (a) open 失败臂（Windows 形态）：jsonl 在场但被独占句柄挡住时 reindex
/// 必须 (a1) 旧行原样保留（open 先于 DELETE——陈旧但完整 > 清空）且
/// (a2) 不登记 mtime（句柄释放后下一轮整文件重建）。
#[test]
#[cfg(windows)]
fn test_reindex_open_failure_keeps_rows_and_skips_registration() {
    use std::os::windows::fs::OpenOptionsExt;
    let _g = family_guard();
    let k = fresh_session("openfail");
    let stem = k.replace(':', "_");
    append_chat_log(&k, "user", "open failure keeper avlock");
    reindex_session_logs();
    assert!(!search("avlock", 10).is_empty(), "baseline indexed");
    // 强制重建路径：摘登记后下轮 reindex 必走 DELETE/open，与追加后
    // mtime 的枚举可见性解耦（与 stale-registration 测试同款手法）。
    nemesis_agent::history_search::invalidate_session(&k);

    let path = session_record_path(&stem);
    // AV/索引器瞬时排他锁替身：share_mode 0 = 拒绝一切并发 open。
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&path)
        .expect("exclusive handle taken");
    // sanity：metadata 走 FILE_READ_ATTRIBUTES，排他句柄下仍可达——若连
    // metadata 都失败，index_one_jsonl 在索引闭包之前就让位，本用例的
    // 目标臂（open 失败落穿）根本不可达，用例即失效。
    assert!(
        std::fs::metadata(&path).is_ok(),
        "metadata must stay reachable under an exclusive handle"
    );

    reindex_session_logs();
    // (a1) 旧行保留：旧行为 DELETE 已清 + open 失败落穿 → 此处查不到（必红）。
    assert!(
        !search("avlock", 10).is_empty(),
        "indexed rows must survive an open failure (stale but complete > wiped)"
    );
    drop(lock);

    // (a2) 未登记 mtime → 释放后下一轮整文件重建；旧行为已登记 → fresh
    // 跳过 → 行已被清 → 恒失踪（必红）。
    reindex_session_logs();
    assert!(
        !search("avlock", 10).is_empty(),
        "next reindex after handle release must rebuild the file"
    );

    delete_chat_log(&k);
}

/// (b) 行读 IO 失败臂（unix 形态）：session_logs 下的 `.jsonl` 位置放
/// 目录——unix 上 File::open(目录) 成功、首行 read 返回 EISDIR = 行读
/// IO 失败的确定性替身。修复后该条目不计入 rows（读完整性闸让位）；
/// 旧行为读失败落穿 → 登记 + did_index=true → rows 虚计 1（必红）。
/// 隔离 home 此前用例均已清场，reindex 计数只由本条目贡献。
#[test]
#[cfg(unix)]
fn test_reindex_mid_read_failure_does_not_count_or_register() {
    let _g = family_guard();
    let dir = nemesis_path::default_path_manager().sessions_log_dir();
    std::fs::create_dir_all(&dir).expect("sessions dir");
    let decoy = dir.join("nb_midread_decoy.jsonl");
    let _ = std::fs::remove_dir_all(&decoy);
    std::fs::create_dir(&decoy).expect("decoy directory with .jsonl suffix");

    let rows = reindex_session_logs();
    assert_eq!(
        rows, 0,
        "mid-read failure must not count the entry as indexed, got {rows}"
    );

    std::fs::remove_dir(&decoy).expect("decoy removed");
}

/// BUG-20261214-003：单字 CJK 邻 latin 词必须可检索。此前 cjk_bigrams
/// 单字 run flush 不带尾随空格，「帮我在Linux上部署服务」「v3版」粘成
/// 单 unicode61 token，查「在」「版」时 phrase/bigram 双臂全失配 → 恒零
/// 命中（2026-12-14 R6103 CLI 实机取证）。
#[test]
fn test_fts_single_cjk_char_adjacent_latin_findable() {
    let _g = family_guard();
    let k = fresh_session("singlecjk");
    append_chat_log(&k, "user", "帮我在Linux上部署服务");
    append_chat_log(&k, "assistant", "v3版 已发布");
    reindex_session_logs();

    let hits = search("在", 10);
    assert!(
        hits.iter()
            .any(|h| h.session_key == k.replace(':', "_") && h.seq == 0),
        "single CJK char adjacent to latin must be findable: {:?}",
        hits
    );
    let hits2 = search("版", 10);
    assert!(
        hits2
            .iter()
            .any(|h| h.session_key == k.replace(':', "_") && h.seq == 1),
        "trailing single CJK char after latin must be findable: {:?}",
        hits2
    );

    delete_chat_log(&k);
}

// ---------------------------------------------------------------------------
// 历史消息选择器（2027-01-02）：单会话检索 `search_in_session` + 坐标系
// 往返。选择器的核心契约是「搜索命中 → 取回整行」：命中 `seq` 必须与
// `read_chat_log` 的 raw 行号坐标同源（`before_index = seq + 1` 的窗口
// 末条即命中行）。同源的前提 = 索引读侧与读面用同一套行解码
// （decode_jsonl_lines：纯空白行不计、撕裂行逐行隔离占位）。
// ---------------------------------------------------------------------------

/// 单会话检索只回目标会话的命中：同一标记词写进两个会话，
/// `search_in_session` 各自只见自己的行（`session_key` = 索引列的消毒
/// stem）；跨会话 `search` 形态照旧两边都见（改造前行为零漂移）；会话
/// 内无此词 / 无此会话 / 空查询 = 空（不做跨会话兜底）；limit 生效且
/// 下限钳 1（不因传 0 返回空）。
#[test]
fn test_search_in_session_scopes_to_target_session() {
    let _g = family_guard();
    let k1 = fresh_session("scope1");
    let k2 = fresh_session("scope2");
    append_chat_log(&k1, "user", "scoped probe brillig one");
    append_chat_log(&k1, "assistant", "scoped probe brillig two");
    append_chat_log(&k2, "user", "scoped probe brillig three");
    reindex_session_logs();

    let stem1 = k1.replace(':', "_");
    let stem2 = k2.replace(':', "_");
    // 跨会话形态照旧（零漂移）。
    let all: Vec<_> = search("brillig", 50)
        .into_iter()
        .filter(|h| h.session_key == stem1 || h.session_key == stem2)
        .collect();
    assert_eq!(all.len(), 3, "cross-session search unchanged: {all:?}");

    let hits1 = search_in_session("brillig", 50, &k1);
    assert_eq!(hits1.len(), 2, "only session 1: {hits1:?}");
    assert!(
        hits1.iter().all(|h| h.session_key == stem1),
        "no foreign session leaks in: {hits1:?}"
    );
    let hits2 = search_in_session("brillig", 50, &k2);
    assert_eq!(hits2.len(), 1, "only session 2: {hits2:?}");
    assert_eq!(hits2[0].session_key, stem2);
    assert_eq!(hits2[0].seq, 0);
    assert_eq!(hits2[0].role, "user");

    // limit 生效；0 钳到 1。
    assert_eq!(search_in_session("brillig", 1, &k1).len(), 1);
    assert_eq!(search_in_session("brillig", 0, &k1).len(), 1);
    // 会话内无此词 / 无此会话 / 空查询 = 空（不跨会话兜底）。
    assert!(search_in_session("zebraunicorn", 50, &k1).is_empty());
    assert!(search_in_session("brillig", 50, &fresh_session("absent")).is_empty());
    assert!(search_in_session("   ", 50, &k1).is_empty());

    delete_chat_log(&k1);
    delete_chat_log(&k2);
}

/// 坐标系往返（选择器核心契约）：逐行写 N 行唯一标记，每行经
/// `search_in_session` 命中后 `read_chat_log(key, 1, Some(seq + 1))` 必须
/// 取回**同一行**；上下文窗口（limit>1）的末条 = 命中行、`oldest_index`
/// 即下一页游标。
#[test]
fn test_search_hit_seq_round_trips_to_read_chat_log() {
    let _g = family_guard();
    let k = fresh_session("roundtrip");
    const N: usize = 12;
    for i in 0..N {
        let role = match i % 3 {
            0 => "user",
            1 => "assistant",
            _ => "tool",
        };
        append_chat_log(&k, role, &format!("row {i} unique marker rt{i}q"));
    }
    reindex_session_logs();

    for i in 0..N {
        let hits = search_in_session(&format!("rt{i}q"), 10, &k);
        assert_eq!(hits.len(), 1, "row {i}: {hits:?}");
        assert_eq!(hits[0].seq, i, "row {i} hit seq");
        let content = format!("row {i} unique marker rt{i}q");
        let (page, total, has_more, oldest) = read_chat_log(&k, 1, Some(hits[0].seq + 1));
        assert_eq!(total, N);
        assert_eq!(page.len(), 1);
        assert_eq!(page[0]["content"], content, "row {i}");
        assert_eq!(oldest, i);
        assert_eq!(has_more, i > 0);

        // 上下文窗口：命中行 + 其前 3 行，窗口末条 = 命中行。
        let (ctx, _, _, oldest_ctx) = read_chat_log(&k, 4, Some(hits[0].seq + 1));
        let want = (i + 1).min(4);
        assert_eq!(ctx.len(), want, "row {i} context window");
        assert_eq!(oldest_ctx, i + 1 - want);
        assert_eq!(
            ctx.last().unwrap()["content"],
            content,
            "row {i} window tail"
        );
    }

    delete_chat_log(&k);
}

/// BUG-20261222-009 同族（检索索引读侧）回归锁 + 坐标系同源：撕裂行
/// （崩溃劈中多字节字符的非法 UTF-8 行）与纯空白行夹在记录之间——
/// (1) 其后记录照常入索引可检索。旧行为：索引读侧 `lines()` 在撕裂行
///     Err 即中断 → 其后记录永不了索引，而 FTS「成功返回空」不触发
///     线性兜底 = 会话尾部静语失踪；
/// (2) 坐标不变：空白行不计（旧读侧计了 → seq 整体后移一位、取行错
///     位），撕裂行占位——命中 `seq` 与 `read_chat_log` raw 行号坐标
///     同源，往返取回同一行；
/// (3) 撕裂行不再让本会话掉出增量索引：全量索引已登记 → 其后新追加
///     经增量钩子立即可检索且 seq 正确。
#[test]
fn test_torn_line_is_isolated_and_keeps_read_coordinates() {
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
        // 撕裂尾：「撕」的 UTF-8 三字节只写前两字节（非法 UTF-8）+ 换行
        // + 纯空白行。直写原始字节——生产写路径不会产出这种行，它是
        // 崩溃残留的确定性替身（-012 撤除写侧 repair 后由读侧兜底）。
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .expect("open record for raw append");
        f.write_all(b"{\"role\":\"user\",\"content\":\"torn tail zanzibar \xe6\x92\n\n")
            .expect("raw torn bytes written");
    }
    append_chat_log(&k, "assistant", "after torn line mimsy");
    append_chat_log(&k, "user", "last row after torn galumph");

    // 读面（前提，-009 契约）：raw 行坐标 = 头行 + 撕裂行 + 其后两行；
    // 纯空白行不计。
    let (head, total, _, _) = read_chat_log(&k, 1, None);
    assert_eq!(total, 4, "raw line coordinates");
    assert_eq!(head[0]["content"], "last row after torn galumph");

    reindex_session_logs();

    // (1) 撕裂行之后的记录照常可检索（旧行为：此处 0 命中，必红）。
    let mimsy: Vec<_> = search("mimsy", 50)
        .into_iter()
        .filter(|h| h.session_key == stem)
        .collect();
    assert_eq!(
        mimsy.len(),
        1,
        "rows after a torn line stay indexed: {mimsy:?}"
    );
    let hits = search_in_session("galumph", 50, &k);
    assert_eq!(hits.len(), 1, "{hits:?}");

    // (2) 坐标同源：空白行不计 → seq 与 read_chat_log 行号一致。
    assert_eq!(mimsy[0].seq, 2, "torn line occupies raw line 1");
    assert_eq!(hits[0].seq, 3);
    let (page, t2, _, oldest) = read_chat_log(&k, 1, Some(hits[0].seq + 1));
    assert_eq!(t2, 4);
    assert_eq!(page.len(), 1);
    assert_eq!(page[0]["content"], "last row after torn galumph");
    assert_eq!(oldest, 3);

    // 撕裂行自身不可检索（降级文本解析失败跳行）——只损失它自己。
    assert!(
        search("zanzibar", 50).iter().all(|h| h.session_key != stem),
        "the torn line itself is lost, and nothing else"
    );

    // (3) 增量追加：已登记 → 不经全量 reindex 立即可检索，seq = 4。
    append_chat_log(&k, "assistant", "incremental after torn vorpal");
    let inc = search_in_session("vorpal", 10, &k);
    assert_eq!(inc.len(), 1, "{inc:?}");
    assert_eq!(inc[0].seq, 4);
    let (tail, _, _, _) = read_chat_log(&k, 1, Some(inc[0].seq + 1));
    assert_eq!(tail[0]["content"], "incremental after torn vorpal");

    delete_chat_log(&k);
}
