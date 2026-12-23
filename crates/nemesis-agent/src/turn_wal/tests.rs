//! L8 turn WAL 单测：三态落盘 / 断头恢复幂等 / TTL 清扫 / 轮转 / 坏行容忍。
//! 独立文件（check-inline-tests 纪律）：`#[cfg(test)] mod tests;` 声明在
//! turn_wal.rs 尾部，全部用例落这里。

use super::*;

fn tmp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "nemesis-turnwal-{}-{}-{tag}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::create_dir_all(&d).expect("create tmp dir");
    d
}

fn call(tag: &str) -> WalCall {
    WalCall {
        session_key: format!("agent:main:session:s-{tag}"),
        channel: "web".into(),
        chat_id: format!("chat-{tag}"),
        user: "tester".into(),
        call_id: format!("call-{tag}"),
        tool: "exec".into(),
    }
}

fn read_lines(p: &Path) -> Vec<WalRecord> {
    match std::fs::File::open(p) {
        Ok(f) => BufReader::new(f)
            .lines()
            .map_while(Result::ok)
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str(&l).ok())
            .collect(),
        Err(_) => Vec::new(),
    }
}

#[tokio::test]
async fn three_state_finished_leaves_no_candidate() {
    let dir = tmp_dir("finished");
    let wal = TurnWal::open(&dir).expect("open");
    let c = call("fin");
    wal.log(&c, STATE_ADMITTED, "echo hi", None);
    wal.log(&c, STATE_STARTED, "echo hi", None);
    wal.log(&c, STATE_FINISHED, "echo hi", Some(true));

    let candidates = wal.recover_and_finalize();
    assert!(
        candidates.is_empty(),
        "finished 调用不该产生续轮候选: {candidates:?}"
    );
    // drain 后当前文件只可能含 interrupted 留痕行（此处为零）。
    let lines = read_lines(wal.path());
    assert!(lines.is_empty(), "drain 后应为空文件，实际 {lines:?}");
    assert!(!wal.old_path.exists() || read_lines(&wal.old_path).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn started_without_finished_becomes_candidate_and_is_idempotent() {
    let dir = tmp_dir("interrupted");
    let wal = TurnWal::open(&dir).expect("open");
    let c = call("itpt");
    wal.log(&c, STATE_ADMITTED, "write_file a.txt", None);
    wal.log(&c, STATE_STARTED, "write_file a.txt", None);

    let candidates = wal.recover_and_finalize();
    assert_eq!(candidates.len(), 1, "断头调用应产生恰好 1 个候选");
    let cand = &candidates[0].record;
    assert_eq!(cand.call_id, "call-itpt");
    assert_eq!(cand.tool, "exec");
    assert_eq!(cand.session_key, "agent:main:session:s-itpt");
    assert_eq!(cand.channel, "web");
    assert_eq!(cand.args_preview, "write_file a.txt");

    // 补写的 interrupted 行已落盘。
    let lines = read_lines(wal.path());
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].state, STATE_INTERRUPTED);

    // 幂等：二次恢复零候选（interrupted 算收尾）。
    let again = wal.recover_and_finalize();
    assert!(again.is_empty(), "二次恢复应幂等: {again:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn admitted_without_start_also_interrupted() {
    let dir = tmp_dir("admitted-only");
    let wal = TurnWal::open(&dir).expect("open");
    let c = call("adm");
    wal.log(&c, STATE_ADMITTED, "exec sleep", None);

    let candidates = wal.recover_and_finalize();
    assert_eq!(candidates.len(), 1, "admitted-only 也是断头调用");
    assert_eq!(candidates[0].record.state, STATE_ADMITTED);
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn args_preview_truncated_by_chars() {
    let dir = tmp_dir("preview");
    let wal = TurnWal::open(&dir).expect("open");
    let c = call("trunc");
    let long = "中".repeat(500);
    wal.log(&c, STATE_ADMITTED, &long, None);
    let lines = read_lines(wal.path());
    assert_eq!(lines.len(), 1);
    let got = &lines[0].args_preview;
    assert_eq!(got.chars().count(), ARGS_PREVIEW_MAX_CHARS + 1); // + 省略号
    assert!(got.ends_with('…'));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ttl_stale_interrupted_not_resumed() {
    let dir = tmp_dir("ttl");
    let wal = TurnWal::open(&dir)
        .expect("open")
        .with_limits(DEFAULT_MAX_BYTES, 1); // TTL=1s
    let c = call("stale");
    wal.log(&c, STATE_STARTED, "old work", None);
    // 等过 TTL。
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;

    let candidates = wal.recover_and_finalize();
    assert!(
        candidates.is_empty(),
        "超龄断头调用不该续轮: {candidates:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ttl_absurd_huge_saturates_and_resumes_instead_of_mass_stale() {
    // BUG-20261107-017 回归锁：ttl_secs=u64::MAX 旧代码 `* 1000` 溢出
    //（debug panic / release 回绕成微小 cutoff → 近期断头调用全判超龄误丢）。
    // saturating 后 cutoff=0 → 全部在窗内 → 正常续轮。
    let dir = tmp_dir("ttl-sat");
    let wal = TurnWal::open(&dir)
        .expect("open")
        .with_limits(DEFAULT_MAX_BYTES, u64::MAX);
    let c = call("fresh");
    wal.log(&c, STATE_STARTED, "recent work", None);

    let candidates = wal.recover_and_finalize();
    assert_eq!(
        candidates.len(),
        1,
        "饱和 TTL 下断头调用应续轮: {candidates:?}"
    );
    assert_eq!(candidates[0].record.call_id, "call-fresh");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn rotation_keeps_newest_generation_and_recovery_spans_both() {
    let dir = tmp_dir("rotate");
    // max_bytes 压到很小强制轮转；TTL 长给足。
    let wal = TurnWal::open(&dir).expect("open").with_limits(512, 3600);
    let done = call("done");
    wal.log(&done, STATE_ADMITTED, "old finished work", None);
    wal.log(&done, STATE_STARTED, "old finished work", None);
    wal.log(&done, STATE_FINISHED, "old finished work", Some(true));
    // 此刻大约 3 行 × ~180B —— 再写一个断头调用，撑过 512B 触发轮转。
    let hung = call("hung");
    for i in 0..3 {
        wal.log(
            &hung,
            STATE_STARTED,
            &format!("long preview payload to push size over the rotation threshold #{i}"),
            None,
        );
    }
    assert!(wal.old_path.exists(), "触顶后应存在 .old 一代");

    let candidates = wal.recover_and_finalize();
    assert_eq!(candidates.len(), 1, "跨代归并后断头调用仍是 1 个");
    assert_eq!(candidates[0].record.call_id, "call-hung");
    // 轮转 + drain 后 .old 应被清掉。
    assert!(!wal.old_path.exists(), "drain 应删除 .old");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn malformed_lines_skipped_during_recovery() {
    let dir = tmp_dir("badlines");
    let wal = TurnWal::open(&dir).expect("open");
    {
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(wal.path())
            .expect("append");
        use std::io::Write;
        writeln!(f, "{{not json").unwrap();
        writeln!(f).unwrap();
        let rec = WalRecord {
            ts_ms: now_ms(),
            session_key: "agent:main:session:s-bad".into(),
            channel: "web".into(),
            chat_id: "chat-bad".into(),
            user: "t".into(),
            call_id: "call-bad".into(),
            tool: "exec".into(),
            args_preview: "x".into(),
            state: STATE_STARTED.into(),
            ok: None,
        };
        writeln!(f, "{}", serde_json::to_string(&rec).unwrap()).unwrap();
    }
    let candidates = wal.recover_and_finalize();
    assert_eq!(candidates.len(), 1, "坏行被跳过后正常恢复");
    assert_eq!(candidates[0].record.call_id, "call-bad");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn call_id_for_empty_raw_generates() {
    let generated = call_id_for("", "exec");
    assert!(generated.ends_with("-exec"));
    assert!(generated.len() > "exec".len());
    assert_eq!(call_id_for("abc", "exec"), "abc");
}

/// BUG-20261106-004：恢复分组键必须是 (session_key, call_id) 二元组。
/// call_id 是模型回传 id，跨会话可碰撞（小模型 per-conversation 计数器
/// 重置 / 空 id 时间戳兜底同毫秒）——单键分组会把 A 会话的 finished 记到
/// B 会话头上，B 的断头调用被误吞（恢复候选静默丢失）。差分：A finished
/// + B started 同 call_id → B 必须出恰好 1 个候选。
#[tokio::test]
async fn cross_session_call_id_collision_does_not_swallow_candidate() {
    let dir = tmp_dir("collision");
    let wal = TurnWal::open(&dir).expect("open");
    let mut a = call("a");
    a.call_id = "call-shared".into();
    let mut b = call("b");
    b.call_id = "call-shared".into();

    // A 会话：admitted → started → finished（正常收尾）。
    wal.log(&a, STATE_ADMITTED, "a work", None);
    wal.log(&a, STATE_STARTED, "a work", None);
    wal.log(&a, STATE_FINISHED, "a work", Some(true));
    // B 会话：同 call_id，断头 started（模拟崩溃）。
    wal.log(&b, STATE_ADMITTED, "b work", None);
    wal.log(&b, STATE_STARTED, "b work", None);

    let candidates = wal.recover_and_finalize();
    assert_eq!(
        candidates.len(),
        1,
        "同 call_id 跨会话碰撞不得吞掉 B 的断头调用: {candidates:?}"
    );
    assert_eq!(candidates[0].record.session_key, b.session_key);
    assert_eq!(candidates[0].record.call_id, "call-shared");

    // 幂等：二次恢复零候选。
    let again = wal.recover_and_finalize();
    assert!(again.is_empty(), "二次恢复应幂等: {again:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// BUG-20261030-204：轮转失败不杀 WAL、不静默丢行。老代码轮转判定+rename
/// 在文件锁外做——rename 失败（.old 位点被占/瞬时句柄）时 guard 永久停在
/// None，此后所有 log 行被 `if let Some` **静默**丢弃（无 per-write warn、
/// degraded 报告永不触发）。修复后轮转在锁内做 + 失败重开原文件续写。
#[tokio::test]
async fn rotation_failure_does_not_kill_wal_or_drop_lines() {
    let dir = tmp_dir("rotate-fail");
    let wal = TurnWal::open(&dir).expect("open").with_limits(512, 3600);
    // .old 位点放一个目录：remove_file 失败（ignored）→ rename 撞目录
    // 在 Windows/Unix 上都必败——确定性的轮转失败注入。
    std::fs::create_dir_all(&wal.old_path).expect("make .old a dir");

    let c = call("rf");
    // 首行 ~700B 撑过 512B 阈值 → 轮转尝试（必失败）→ 行仍须落盘。
    wal.log(&c, STATE_ADMITTED, &"x".repeat(600), None);
    let lines = read_lines(wal.path());
    assert_eq!(lines.len(), 1, "轮转失败当行不得静默丢弃: {lines:?}");
    assert_eq!(lines[0].state, STATE_ADMITTED);

    // 后续行继续可写（轮转失败 ≠ WAL 永久死亡）。
    wal.log(&c, STATE_FINISHED, "done", Some(true));
    let lines = read_lines(wal.path());
    assert_eq!(lines.len(), 2, "轮转失败后 WAL 必须继续可写: {lines:?}");
    assert_eq!(lines[1].state, STATE_FINISHED);

    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// 不可逆工具恢复分流（2026-11-07 runtime 可信化待办 1）
// ---------------------------------------------------------------------------

#[test]
fn irreversible_call_predicate_narrow_list() {
    // 清单四工具命中（BUG-20261223-038：git 臂删除——GitTool 自 D1 起
    // 刻意不暴露 push（push 走 exec），真 push 面经 exec 落默认臂的既有
    // 从窄决策；原 git 臂对本地操作（stash push / message 含 push 字样）
    // 纯假阳性，误伤自动续轮）。
    assert!(is_irreversible_call("cluster_rpc", "{}"));
    assert!(is_irreversible_call("message", "{}"));
    assert!(is_irreversible_call("connector_invoke", "{}"));
    assert!(is_irreversible_call("mcp_call", "{}"));
    // git 本地操作不命中（checkpoint 兜底，可安全续轮）——含真实 schema
    // 形态下含 "push" 字样的两类假阳性前形态（stash push op / commit
    // message 恰含 push 词）。
    assert!(!is_irreversible_call(
        "git",
        r#"{"action":"stash","args":"push"}"#
    ));
    assert!(!is_irreversible_call(
        "git",
        r#"{"action":"commit","message":"fix push notifications"}"#
    ));
    assert!(!is_irreversible_call(
        "git",
        r#"{"action":"commit","message":"wip"}"#
    ));
    assert!(!is_irreversible_call("git", r#"{"action":"status"}"#));
    // 本地写/读族不命中——误伤会把可自动续轮的会话推进人工队列。
    assert!(!is_irreversible_call("write_file", "{}"));
    assert!(!is_irreversible_call("exec", "curl https://x"));
    assert!(!is_irreversible_call("read_file", "{}"));
    assert!(!is_irreversible_call("", "{}"));
}

/// started 后失联 + 不可逆清单命中 → unknown 收尾、零候选（不盲目重放）、
/// 幂等（二次恢复仍零候选）。
#[tokio::test]
async fn irreversible_started_call_marked_unknown_no_candidate() {
    let dir = tmp_dir("irr-unknown");
    let wal = TurnWal::open(&dir).expect("open");
    let mut c = call("irr");
    c.tool = "cluster_rpc".into();
    wal.log(&c, STATE_ADMITTED, r#"{"node":"B","task":"x"}"#, None);
    wal.log(&c, STATE_STARTED, r#"{"node":"B","task":"x"}"#, None);

    let candidates = wal.recover_and_finalize();
    assert!(
        candidates.is_empty(),
        "不可逆断头调用不得产续轮候选（重放=双执行）: {candidates:?}"
    );
    let lines = read_lines(wal.path());
    assert_eq!(lines.len(), 1, "应恰好补一行 unknown 留痕");
    assert_eq!(lines[0].state, STATE_UNKNOWN);
    assert_eq!(lines[0].tool, "cluster_rpc");
    assert_eq!(lines[0].ok, None, "unknown = 结果不可知，ok 不得是 false");
    // 幂等：二次恢复零候选（unknown 算收尾态）。
    let again = wal.recover_and_finalize();
    assert!(again.is_empty(), "二次恢复应幂等: {again:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// 不可逆工具但只有 admitted（执行从未开始）→ 仍走续轮（无副作用可重放）。
#[tokio::test]
async fn irreversible_admitted_only_still_resumes() {
    let dir = tmp_dir("irr-admitted");
    let wal = TurnWal::open(&dir).expect("open");
    let mut c = call("irr-adm");
    c.tool = "message".into();
    wal.log(&c, STATE_ADMITTED, "hello", None);

    let candidates = wal.recover_and_finalize();
    assert_eq!(
        candidates.len(),
        1,
        "未开始执行的不可逆调用可安全续轮: {candidates:?}"
    );
    assert_eq!(candidates[0].record.state, STATE_ADMITTED);
    let _ = std::fs::remove_dir_all(&dir);
}

/// git 差分（BUG-20261223-038 后语义）：GitTool 本地动作全集（含 args/
/// message 恰含 "push" 字样的两类）断头 → 一律续轮，零 unknown。
/// （原 git_push_vs_local_git_split 的 push→unknown 分支针对 CLI 包装
/// 形态 `{"args":"push origin main"}`——GitTool schema 从未产出过该形态，
/// D1 起 push 即不可达、走 exec。）
#[tokio::test]
async fn git_local_ops_with_push_word_all_resume() {
    let dir = tmp_dir("git-split");
    let wal = TurnWal::open(&dir).expect("open");
    let mut stash = call("stash-push");
    stash.tool = "git".into();
    stash.call_id = "call-git-stash".into();
    wal.log(
        &stash,
        STATE_STARTED,
        r#"{"action":"stash","args":"push"}"#,
        None,
    );
    let mut commit = call("commit");
    commit.tool = "git".into();
    commit.call_id = "call-git-commit".into();
    wal.log(
        &commit,
        STATE_STARTED,
        r#"{"action":"commit","message":"fix push notifications"}"#,
        None,
    );

    let candidates = wal.recover_and_finalize();
    assert_eq!(
        candidates.len(),
        2,
        "git 本地动作断头应全部续轮: {candidates:?}"
    );
    let lines = read_lines(wal.path());
    let unknowns: Vec<_> = lines.iter().filter(|l| l.state == STATE_UNKNOWN).collect();
    assert!(
        unknowns.is_empty(),
        "git 本地动作不得标 unknown: {unknowns:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// BUG-20261211-010：读完整性闸——前置读取失败放弃整个恢复面（文件原样保留，
// 下次启动重试）。旧行为：代文件读失败静默当空代，恢复照常执行且 drain
// 无条件删 .old → 读侧漏掉的记录永久丢失（BUG-20261211-001 同族）。
// ---------------------------------------------------------------------------

/// Windows 形态：wal.jsonl 被 AV/索引器瞬时排他锁占用（share_mode(0) 独占
/// 句柄是确定性替身）→ 活跃代读不到。毒化链：.old 照常扫描恢复 + drain
/// 重写 wal.jsonl 失败（rename 被独占锁挡）仍无条件删 .old → .old 记录
/// 永久丢失。修复后：整体 fail-closed（零候选、不 drain、两代原样保留）。
#[cfg(windows)]
#[tokio::test]
async fn recover_open_failure_aborts_and_preserves_generations() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tmp_dir("recover-lock");
    let wal = TurnWal::open(&dir).expect("open");
    // .old 代残留一条 finished 记录（直接落盘，模拟上一代）。
    let old_fin = WalRecord {
        ts_ms: now_ms(),
        session_key: "agent:main:session:s-oldfin".into(),
        channel: "web".into(),
        chat_id: "chat-oldfin".into(),
        user: "tester".into(),
        call_id: "call-oldfin".into(),
        tool: "exec".into(),
        args_preview: "old finished work".into(),
        state: STATE_FINISHED.into(),
        ok: Some(true),
    };
    std::fs::write(
        &wal.old_path,
        format!("{}\n", serde_json::to_string(&old_fin).unwrap()),
    )
    .expect("write .old");
    // 活跃代放断头 started（走真实 log 路径）。
    let c = call("hung");
    wal.log(&c, STATE_ADMITTED, "locked gen work", None);
    wal.log(&c, STATE_STARTED, "locked gen work", None);
    // 释放 wal 自身 append 句柄（子模块直访 file 槽），再拿独占锁模拟
    // AV 瞬时排他占用。
    {
        let mut guard = match wal.file.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = None;
    }
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&wal.path)
        .expect("acquire exclusive handle");
    // sanity：独占数据锁不挡 FILE_READ_ATTRIBUTES——open 失败臂必须可达，
    // 否则测的是别的东西。
    assert!(std::fs::metadata(&wal.path).is_ok(), "metadata 应仍可达");

    let candidates = wal.recover_and_finalize();
    assert!(
        candidates.is_empty(),
        "扫描不完整必须放弃恢复面（零候选）: {candidates:?}"
    );
    drop(lock);
    // .old 记录原样保留（旧行为：drain 重写失败仍无条件删 .old）。
    assert!(wal.old_path.exists(), ".old 代必须原样保留");
    let old_recs = read_lines(&wal.old_path);
    assert_eq!(
        old_recs.len(),
        1,
        ".old finished 记录不得丢失: {old_recs:?}"
    );
    assert_eq!(old_recs[0].state, STATE_FINISHED);
    // 活跃代原样（未被 drain 重写）。
    let cur = read_lines(wal.path());
    assert_eq!(cur.len(), 2, "活跃代不得被重写: {cur:?}");
    assert_eq!(cur[1].state, STATE_STARTED);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Unix 形态：.old 位点是目录——File::open(目录) 成功但首行读 EISDIR =
/// 行读截断臂（Windows 上同注入是 open 拒绝臂，两臂互补；与既有轮转失败
/// 测试同款确定性注入）。旧行为：.old 静默当空代，照常恢复 + drain 重写
/// wal.jsonl（started → 补 interrupted）。修复后：fail-closed，零候选、
/// wal.jsonl 原样。
#[cfg(unix)]
#[tokio::test]
async fn recover_read_failure_aborts_and_preserves_generations() {
    let dir = tmp_dir("recover-trunc");
    let wal = TurnWal::open(&dir).expect("open");
    std::fs::create_dir_all(&wal.old_path).expect("make .old a dir");
    let c = call("hung");
    wal.log(&c, STATE_ADMITTED, "truncated scan work", None);
    wal.log(&c, STATE_STARTED, "truncated scan work", None);

    let candidates = wal.recover_and_finalize();
    assert!(
        candidates.is_empty(),
        "扫描不完整（行读截断）必须放弃恢复面: {candidates:?}"
    );
    let cur = read_lines(wal.path());
    assert_eq!(cur.len(), 2, "活跃代原样保留: {cur:?}");
    assert_eq!(cur[1].state, STATE_STARTED, "不得被 drain 补写收尾");
    let _ = std::fs::remove_dir_all(&dir);
}
