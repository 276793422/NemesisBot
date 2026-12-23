//! 会话回收站（2026-10-30）测试：move 三件套+清单回读 / 稀疏会话 /
//! restore 正常+冲突结构化返回+web 键改名恢复+复合键诚实拒绝 / purge /
//! purge_all / 同键二次删除双条目并存 / 孤儿目录列表与恢复语义。
//!
//! 隔离纪律：核心函数全部走 [`TrashLocations::with_dirs`] 注入——**每个测试
//! 一套 tempdir 三目录**（trash/session_logs/boundary），不触碰进程单例
//! home（OnceLock 固化不可重定向；真实 home 是在用数据目录，写它=污染）。
//! 夹具直接按 loc 寻址写盘（文件行格式自洽即可，trash 逻辑只数非空行），
//! 不经 chat_log::append_chat_log 单例。故无需串行锁。

use super::*;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

/// 回归锁（复评，probe 转正）：恢复中途失败（boundary 被
/// share-mode 锁卡死）后——①改道改名恢复 = 材料分裂，诚实拒绝而非假成功
/// 会话分裂；②解除锁后同目标重试 = 按事务标记续作完成，而非 conflict:true
/// 永久卡死。Windows 形态（share_mode 锁 + rename 目标存在即败）。
#[cfg(windows)]
#[test]
fn review_nov02_partial_restore_resumes_and_rename_switch_refused() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = TempTrash::new("nov02-partial-restore");
    let key = web_key("partial");
    put_msg(&t, &key, "user", "keep this history");
    put_boundary(&t, &key, "turn_end");
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let boundary = t.entry_dir(&entry).join("boundary.jsonl");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&boundary)
        .unwrap();

    // 首次恢复：chat 移成功、boundary rename 重试耗尽 → 诚实 Err，条目保留。
    let first = trash_restore_in(&t.loc, &entry, None).unwrap_err();
    assert!(t.loc.log_path(&key).exists(), "chat 已半途移到目标");
    assert!(
        !t.entry_dir(&entry).join("chat.jsonl").exists(),
        "条目内 chat 已走，first={first}"
    );
    assert!(
        t.entry_dir(&entry).join(RESTORE_MARKER_FILE).is_file(),
        "事务标记随失败保留"
    );

    // 回归①（旧行为：假成功，chat 留原键、boundary/meta 去新键 = 会话分裂）。
    let elsewhere = format!(
        "{WEB_SESSION_KEY_PREFIX}{}",
        SessionStore::sanitize_session_id("nov02-elsewhere")
    );
    let err = trash_restore_in(&t.loc, &entry, Some("nov02-elsewhere")).unwrap_err();
    assert!(err.contains("分裂"), "拒绝文案须点名分裂: {err}");
    assert!(
        !t.loc.boundary_path(&elsewhere).exists() && !t.loc.log_path(&elsewhere).exists(),
        "拒绝路径不移动任何材料"
    );
    assert!(t.loc.log_path(&key).exists(), "chat 留在原键");

    // 回归②（旧行为：重试 conflict:true 被自己的半成品永久卡死）。
    drop(lock);
    let retry = trash_restore_in(&t.loc, &entry, None).expect("同目标重试须续作完成");
    assert_eq!(retry["restored"], serde_json::json!(key));
    assert_eq!(read_msgs(&t, &key).len(), 1, "消息完整");
    assert!(t.loc.boundary_path(&key).exists(), "boundary 补齐");
    assert!(
        !t.entry_dir(&entry).exists(),
        "成功后条目整目录清掉（标记随之消失）"
    );
}

/// 回归锁（便携形态，不依赖 Windows 锁）：手工构造半成品状态（chat 已到
/// 目标键 + 事务标记在条目内），恢复须续作完成而非报 conflict。
#[test]
fn review_nov02_trash_marker_resume_completes_instead_of_conflict() {
    let t = TempTrash::new("nov02-resume");
    let key = make_session(&t, "resume", "半途恢复", &["half moved"]);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    std::fs::rename(t.entry_dir(&entry).join("chat.jsonl"), t.loc.log_path(&key)).unwrap();
    std::fs::write(
        t.entry_dir(&entry).join(RESTORE_MARKER_FILE),
        serde_json::json!({ "target_key": key }).to_string(),
    )
    .unwrap();

    let out = trash_restore_in(&t.loc, &entry, None).expect("续作须完成而非 conflict");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert_eq!(read_msgs(&t, &key).len(), 1);
    assert!(
        std::fs::read_to_string(t.loc.meta_path(&key))
            .unwrap()
            .contains("半途恢复"),
        "meta 补齐回原键"
    );
    assert!(!t.entry_dir(&entry).exists(), "条目清掉");
}

/// 回归锁（便携）：材料已分裂（chat 在标记目标、其余在条目）时换键恢复
/// 诚实拒绝，且拒绝不锁死条目——同目标重试仍可完成。
#[test]
fn review_nov02_trash_split_materials_refuse_target_switch() {
    let t = TempTrash::new("nov02-split");
    let key = make_session(&t, "split", "分裂前", &["s1"]);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    std::fs::rename(t.entry_dir(&entry).join("chat.jsonl"), t.loc.log_path(&key)).unwrap();
    std::fs::write(
        t.entry_dir(&entry).join(RESTORE_MARKER_FILE),
        serde_json::json!({ "target_key": key }).to_string(),
    )
    .unwrap();

    let err = trash_restore_in(&t.loc, &entry, Some("nov02-elsewhere")).expect_err("换键须拒绝");
    assert!(err.contains("分裂"), "{err}");
    let elsewhere = format!(
        "{WEB_SESSION_KEY_PREFIX}{}",
        SessionStore::sanitize_session_id("nov02-elsewhere")
    );
    assert!(
        !t.loc.log_path(&elsewhere).exists() && !t.loc.meta_path(&elsewhere).exists(),
        "拒绝路径不移动任何材料"
    );
    assert!(t.entry_dir(&entry).join("meta.json").is_file(), "条目保留");

    // 拒绝 ≠ 锁死：同目标重试照常续作完成。
    let out = trash_restore_in(&t.loc, &entry, None).unwrap();
    assert_eq!(out["restored"], serde_json::json!(key));
    assert!(!t.entry_dir(&entry).exists());
}

/// 区分锁（复评）：meta-only（真实空会话）改名恢复 = 全部材料
/// 一致地到新键、原键清空——与「半途分裂」是两回事，不得误伤。
#[test]
fn review_nov02_meta_only_rename_restore_is_consistent_not_split() {
    let t = TempTrash::new("nov02-metaonly");
    let key = web_key("metaonly");
    put_meta(&t, &key, "只有 meta");
    assert!(!t.loc.log_path(&key).exists(), "前置：无 chat");
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();

    let out = trash_restore_in(&t.loc, &entry, Some("nov02-metaonly-new")).unwrap();
    let new_key = out["restored"].as_str().unwrap();
    assert!(
        new_key.ends_with("nov02-metaonly-new"),
        "改名恢复 {new_key}"
    );
    assert_eq!(out["title"], serde_json::json!("只有 meta"), "投影照常");
    assert!(t.loc.meta_path(new_key).is_file(), "meta 到新键");
    assert!(!t.loc.log_path(new_key).exists(), "无 chat 不造假");
    assert!(!t.loc.meta_path(&key).exists(), "原键清空");
    assert!(!t.entry_dir(&entry).exists(), "条目清掉");
}

/// web 形态测试键（真实前缀 + 无 `_` 的 sid 段：反推无损、display 剥前缀、
/// 改名闸全走真语义）。hex 段让跨 run 残留 tempdir 也不撞名。
fn web_key(tag: &str) -> String {
    format!("{WEB_SESSION_KEY_PREFIX}nbtrash{}-{}", run_hex(), tag)
}

fn composite_key(tag: &str) -> String {
    format!("nbnode{}/chat-{}", run_hex(), tag)
}

fn run_hex() -> String {
    static RUN: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    RUN.get_or_init(|| {
        format!(
            "{:x}{:x}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        )
    })
    .clone()
}

// ---------------------------------------------------------------------------
// 注入夹具
// ---------------------------------------------------------------------------

/// 每测试一套 tempdir 三目录 + Drop 清理守卫（panic 也清，清不掉留 OS temp
/// 不碍事）。
struct TempTrash {
    root: PathBuf,
    loc: TrashLocations,
}

impl TempTrash {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "nb_trash_t_{}_{:x}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            SEQ.fetch_add(1, Ordering::Relaxed),
            tag
        ));
        let logs = root.join("session_logs");
        let boundary = root.join("boundary");
        let trash = root.join("trash");
        let sessions = root.join("sessions"); // todo 文件挂这里（真相源同构）
        let ledger = root.join("event_ledger"); // 软删级联摘除面（真相源同构）
        let capture = root.join("capture"); // capture 根（跟随删面，真相源同构）
        let workspace = root.clone(); // 整树形态寻址根（树摆 {root}/agents/{type}/{id}/home）
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::create_dir_all(&boundary).unwrap();
        std::fs::create_dir_all(&trash).unwrap();
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::create_dir_all(&ledger).unwrap();
        std::fs::create_dir_all(&capture).unwrap();
        let loc =
            TrashLocations::with_dirs(trash, logs, boundary, sessions, ledger, capture, workspace);
        Self { root, loc }
    }

    fn entry_dir(&self, entry: &str) -> PathBuf {
        self.loc.trash_root().join(entry)
    }
}

impl Drop for TempTrash {
    fn drop(&mut self) {
        let _ = nemesis_utils::fsutil::remove_dir_all_retry(&self.root);
    }
}

/// 追加一条 chat.jsonl 行（自洽格式；trash 只数非空行、恢复测试按本格式回读）。
fn put_msg(t: &TempTrash, key: &str, role: &str, content: &str) {
    let p = t.loc.log_path(key);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .unwrap();
    writeln!(
        f,
        "{}",
        serde_json::json!({"role": role, "content": content})
    )
    .unwrap();
}

/// 写 meta sidecar（SessionMeta 全字段 default，最小 JSON 可解析）。
fn put_meta(t: &TempTrash, key: &str, title: &str) {
    let p = t.loc.meta_path(key);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, serde_json::json!({ "title": title }).to_string()).unwrap();
}

/// 追加一条 boundary 行。
fn put_boundary(t: &TempTrash, key: &str, kind: &str) {
    let p = t.loc.boundary_path(key);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .unwrap();
    writeln!(f, "{}", serde_json::json!({"kind": kind})).unwrap();
}

/// 写 todo 文件（TodoWriteTool 落盘格式：TodoItem 数组）。
fn put_todo(t: &TempTrash, key: &str, items: &[serde_json::Value]) {
    let p = t.loc.todo_path(key);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, serde_json::to_string(&items).unwrap()).unwrap();
}

/// 回读恢复后的消息（与 put_msg 格式配对）。
fn read_msgs(t: &TempTrash, key: &str) -> Vec<(String, String)> {
    let raw = std::fs::read_to_string(t.loc.log_path(key)).unwrap();
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let v: serde_json::Value = serde_json::from_str(l).unwrap();
            (
                v["role"].as_str().unwrap_or_default().to_string(),
                v["content"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// 造一个带消息 + meta 的 web 会话。
fn make_session(t: &TempTrash, tag: &str, title: &str, msgs: &[&str]) -> String {
    let key = web_key(tag);
    for m in msgs {
        put_msg(t, &key, "user", m);
    }
    put_meta(t, &key, title);
    key
}

// ---------------------------------------------------------------------------
// 移入 + 清单
// ---------------------------------------------------------------------------

#[test]
fn trash_moves_three_files_and_writes_manifest() {
    let t = TempTrash::new("full");
    let key = make_session(&t, "full", "回收站标题", &["第一问", "第二问"]);
    put_boundary(&t, &key, "turn_end");

    let entry = trash_chat_log_in(&t.loc, &key, "single").expect("移入须成功");
    let entry = entry.expect("三件套在场的会话须产出条目");

    let dir = t.entry_dir(&entry);
    assert!(dir.join("chat.jsonl").is_file(), "chat.jsonl 已移入");
    assert!(dir.join("meta.json").is_file(), "meta.json 已移入");
    assert!(
        dir.join("boundary.jsonl").is_file(),
        "boundary.jsonl 已移入"
    );
    assert!(dir.join("trash.json").is_file(), "清单已写");
    assert!(dir.is_dir());

    // 原三件套消失（jsonl 移走 = sessions.list 不再可）。
    assert!(!t.loc.log_path(&key).exists(), "原 jsonl 已移走");
    assert!(!t.loc.meta_path(&key).exists(), "原 meta 已移走");
    assert!(!t.loc.boundary_path(&key).exists(), "原 boundary 已移走");

    // 清单回读。
    let raw = std::fs::read_to_string(dir.join("trash.json")).unwrap();
    let m: TrashManifest = serde_json::from_str(&raw).unwrap();
    assert_eq!(m.original_session_key, key);
    assert_eq!(m.title.as_deref(), Some("回收站标题"));
    assert_eq!(m.message_count, 2, "两条消息");
    assert!(m.bytes > 0, "三件套字节合计");
    assert_eq!(m.source, "single");
    // web 键 → display_id 剥前缀 = 裸 sid。
    assert_eq!(m.display_id, format!("nbtrash{}-full", run_hex()));

    // 列表投影。
    let list = trash_list_in(&t.loc);
    assert!(list.iter().any(|e| e["entry"] == serde_json::json!(entry)
        && e["title"] == serde_json::json!("回收站标题")
        && e["message_count"] == 2
        && e["source"] == serde_json::json!("single")
        && e["orphan"] == false));

    trash_purge_in(&t.loc, &entry).expect("purge 须成功");
    assert!(!dir.exists());
}

/// 写一条 ledger 行（event_ledger 追加形态；软删级联摘除面）。
fn put_ledger(t: &TempTrash, key: &str) {
    let p = t.loc.ledger_remove_targets(key).swap_remove(0);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, serde_json::json!({"op": "append"}).to_string()).unwrap();
}

/// 预置 capture 目录（带一条证据文件；软删级联跟随删面）。
fn put_capture(t: &TempTrash, key: &str) {
    let dir = crate::capture_sink::capture_dir_at(t.loc.capture_root(), key);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("00.summary.json"), "{}").unwrap();
}

/// 软删级联（2026-11-19 删除残留修复）：ledger 摘除 + capture 跟随删。
/// 回收站收走对话本体后，审计账本不得以孤儿滞留原地（同键重建不得继承
/// 前任审计事件——delete_chat_log 同族语义）；capture 是会话内容副本
/// （隐私面），软删必须同步清且不进回收站（恢复承诺只覆盖四件套）。
#[test]
fn trash_cascades_ledger_and_capture_removal() {
    let t = TempTrash::new("cascade");
    let key = make_session(&t, "cascade", "级联", &["一问"]);
    put_ledger(&t, &key);
    put_capture(&t, &key);

    let entry = trash_chat_log_in(&t.loc, &key, "single")
        .expect("移入须成功")
        .expect("三件套在场即有条目");

    assert!(
        t.loc
            .ledger_remove_targets(&key)
            .iter()
            .all(|p| !p.exists()),
        "ledger 随软删摘除"
    );
    let cap = crate::capture_sink::capture_dir_at(t.loc.capture_root(), &key);
    assert!(!cap.exists(), "capture 目录跟随删（隐私面）");
    // 回收站条目内不含 ledger/capture（恢复承诺只覆盖 chat/boundary/meta/todo）。
    let dir = t.entry_dir(&entry);
    let carried: Vec<_> = std::fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        carried
            .iter()
            .all(|n| n != "ledger.jsonl" && n != "capture"),
        "条目只carry四件套+清单，实得 {carried:?}"
    );
}

/// ledger/capture 缺席（capture 关闭态、无审计写入的会话）：软删照常成功
/// ——级联是 best-effort 跟随，缺席面不阻塞主链。
#[test]
fn trash_succeeds_without_ledger_and_capture() {
    let t = TempTrash::new("noleg");
    let key = make_session(&t, "noleg", "无账本", &["一问"]);
    let entry = trash_chat_log_in(&t.loc, &key, "single").expect("移入须成功");
    assert!(entry.is_some(), "ledger/capture 缺席不阻塞软删");
    assert!(!t.loc.capture_root().join("anything").exists());
}

#[test]
fn trash_sparse_session_meta_only() {
    let t = TempTrash::new("sparse");
    // 只建 meta（无消息会话：sessions.create 即写 meta），无 jsonl/boundary。
    let key = web_key("sparse");
    put_meta(&t, &key, "空会话");
    assert!(!t.loc.log_path(&key).exists());

    let entry = trash_chat_log_in(&t.loc, &key, "batch").expect("移入须成功");
    let entry = entry.expect("meta 在场即有可恢复内容");
    let m: TrashManifest = serde_json::from_str(
        &std::fs::read_to_string(t.entry_dir(&entry).join("trash.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(m.message_count, 0);
    assert_eq!(m.title.as_deref(), Some("空会话"));
    trash_purge_in(&t.loc, &entry).unwrap();
}

#[test]
fn trash_never_materialized_session_returns_none() {
    let t = TempTrash::new("ghost");
    let key = web_key("ghost");
    let entry = trash_chat_log_in(&t.loc, &key, "single").expect("移入须成功");
    assert!(entry.is_none(), "三件套全缺席 = 无可恢复内容，不建条目");
    assert!(trash_list_in(&t.loc).is_empty(), "根目录保持空");
}

#[test]
fn same_key_double_delete_coexists() {
    let t = TempTrash::new("twice");
    let key = make_session(&t, "twice", "第一世", &["m1"]);
    let e1 = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    // 同键再来一次：重建 + 再删。
    put_msg(&t, &key, "user", "m2");
    let e2 = trash_chat_log_in(&t.loc, &key, "batch").unwrap().unwrap();
    assert_ne!(e1, e2, "ms 前缀让两次删除并存");
    assert!(t.entry_dir(&e1).is_dir() && t.entry_dir(&e2).is_dir());
    assert_eq!(trash_list_in(&t.loc).len(), 2);
    trash_purge_in(&t.loc, &e1).unwrap();
    trash_purge_in(&t.loc, &e2).unwrap();
}

// ---------------------------------------------------------------------------
// 恢复
// ---------------------------------------------------------------------------

#[test]
fn restore_moves_back_and_session_reappears() {
    let t = TempTrash::new("restore");
    let key = make_session(&t, "restore", "回魂", &["q1", "q2", "q3"]);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    assert!(!t.loc.log_path(&key).exists());

    let out = trash_restore_in(&t.loc, &entry, None).expect("恢复须成功");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert_eq!(out["renamed"], false);
    assert_eq!(out["title"], serde_json::json!("回魂"));

    // 会话复活：jsonl 在场 + 消息完整 + meta 标题保留。
    let msgs = read_msgs(&t, &key);
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0].1, "q1");
    let meta_raw = std::fs::read_to_string(t.loc.meta_path(&key)).unwrap();
    let meta: SessionMeta = serde_json::from_str(&meta_raw).unwrap();
    assert_eq!(meta.title.as_deref(), Some("回魂"));

    // 条目目录已清。
    assert!(!t.entry_dir(&entry).exists(), "残留清单整目录清掉");
}

#[test]
fn restore_conflict_returns_structured_not_error() {
    let t = TempTrash::new("conflict");
    let key = make_session(&t, "conflict", "同名会话", &["a"]);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();

    // 目标键冲突（同 id 又物化了新会话）。
    put_msg(&t, &key, "user", "新的生命");
    put_meta(&t, &key, "占位者");

    let out = trash_restore_in(&t.loc, &entry, None).expect("冲突是 Ok 不是 Err");
    assert_eq!(out["conflict"], true);
    assert_eq!(out["target_session_key"], serde_json::json!(key));
    let suggested = out["suggested_sid"].as_str().unwrap().to_string();
    assert!(
        suggested.contains("conflict-restored-"),
        "建议 sid 形态 {suggested}"
    );

    // 冲突路径不移动任何文件（三件套仍在回收站）。
    assert!(t.entry_dir(&entry).join("chat.jsonl").is_file());

    // 提示界面带建议 sid 改名恢复。
    let out = trash_restore_in(&t.loc, &entry, Some(&suggested)).expect("改名恢复须成功");
    assert_eq!(out["renamed"], true);
    let new_key = out["restored"].as_str().unwrap().to_string();
    assert!(new_key.starts_with(WEB_SESSION_KEY_PREFIX));
    assert!(new_key.ends_with(&suggested), "新键 = 前缀 + 消毒后 sid");
    let msgs = read_msgs(&t, &new_key);
    assert_eq!(msgs.len(), 1, "恢复的是回收站里的旧内容");
    assert_eq!(msgs[0].1, "a");
    assert!(!t.entry_dir(&entry).exists(), "改名恢复成功后条目也清");
}

#[test]
fn restore_rename_composite_key_honestly_refused() {
    let t = TempTrash::new("renamec");
    let key = composite_key("nodeA");
    put_msg(&t, &key, "user", "集群侧消息");
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();

    let err = trash_restore_in(&t.loc, &entry, Some("new-name")).expect_err("复合键改名须拒绝");
    assert!(err.contains("复合通道键"), "拒绝文案须点名键语义: {err}");
    // 目录原样保留（拒绝 ≠ 破坏）。
    assert!(t.entry_dir(&entry).join("chat.jsonl").is_file());

    // 复合键原名恢复不受限。
    let out = trash_restore_in(&t.loc, &entry, None).expect("原名恢复须成功");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert_eq!(read_msgs(&t, &key).len(), 1);
}

#[test]
fn restore_project_fields_projected() {
    let t = TempTrash::new("proj");
    // 手工写带 project 归属的 meta（模拟项目会话被删）。
    let key = web_key("proj");
    put_msg(&t, &key, "user", "项目里的消息");
    let meta_json = serde_json::json!({
        "title": "项目会话",
        "project_id": "p1",
        "project_path": "C:\\proj\\demo"
    });
    std::fs::write(t.loc.meta_path(&key), meta_json.to_string()).unwrap();

    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let out = trash_restore_in(&t.loc, &entry, None).unwrap();
    assert_eq!(out["project_id"], serde_json::json!("p1"));
    assert_eq!(out["project_path"], serde_json::json!("C:\\proj\\demo"));
    // meta 原样移回，投影只是 handler 编排依据。
    let meta_raw = std::fs::read_to_string(t.loc.meta_path(&key)).unwrap();
    let meta: SessionMeta = serde_json::from_str(&meta_raw).unwrap();
    assert_eq!(meta.project_id.as_deref(), Some("p1"));
}

// ---------------------------------------------------------------------------
// 孤儿目录
// ---------------------------------------------------------------------------

#[test]
fn orphan_dir_listed_and_web_key_restorable() {
    let t = TempTrash::new("orphan-web");
    // 手工造孤儿目录（清单缺失）：目录名按 sanitize 真实形态反推 web 键
    // （sid 段无 `_` → 反推无损）。
    let sid = format!("nbtrash{}-orphanweb", run_hex());
    let name = format!(
        "1700000000000_{}",
        nemesis_utils::sanitize::sanitize_path_segment(&format!("{WEB_SESSION_KEY_PREFIX}{sid}"))
    );
    let dir = t.entry_dir(&name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("chat.jsonl"),
        "{\"role\":\"user\",\"content\":\"孤儿\"}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("meta.json"),
        serde_json::json!({"title": "孤儿标题"}).to_string(),
    )
    .unwrap();

    let key = format!("{WEB_SESSION_KEY_PREFIX}{sid}");
    let list = trash_list_in(&t.loc);
    let found = list.iter().find(|e| e["entry"] == serde_json::json!(name));
    let found = found.expect("孤儿须诚实列出");
    assert_eq!(found["orphan"], true);
    assert_eq!(found["original_session_key"], serde_json::json!(key));
    assert_eq!(found["display_id"], serde_json::json!(sid));
    assert_eq!(found["title"], serde_json::json!("孤儿标题"));
    assert_eq!(found["message_count"], 1, "孤儿消息数按文件实数");

    let out = trash_restore_in(&t.loc, &name, None).expect("web 键孤儿可恢复");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert_eq!(read_msgs(&t, &key).len(), 1);
}

#[test]
fn orphan_composite_key_restore_refused_but_listed() {
    let t = TempTrash::new("orphan-comp");
    // 复合键孤儿：目录名 = 真实 sanitize 形态；反推走 naive `_`→`:`（有损：
    // `/` 段也被替换成 `_` 再翻回 `:`）——诚实列出，恢复拒绝。
    let key = composite_key("n1");
    let name = format!(
        "1700000001000_{}",
        nemesis_utils::sanitize::sanitize_path_segment(&key)
    );
    let dir = t.entry_dir(&name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("chat.jsonl"),
        "{\"role\":\"user\",\"content\":\"x\"}\n",
    )
    .unwrap();

    let list = trash_list_in(&t.loc);
    let found = list.iter().find(|e| e["entry"] == serde_json::json!(name));
    let found = found.expect("孤儿须列出");
    assert_eq!(found["orphan"], true);
    // 反推键非 web 前缀（复合键的 sanitize 形态翻回 `:` 后无 web 前缀）。
    assert!(
        !found["original_session_key"]
            .as_str()
            .unwrap()
            .starts_with(WEB_SESSION_KEY_PREFIX)
    );

    let err = trash_restore_in(&t.loc, &name, None).expect_err("复合键孤儿恢复须拒绝");
    assert!(err.contains("有损") || err.contains("孤儿"), "{err}");
    assert!(dir.is_dir(), "拒绝 ≠ 破坏，目录保留");
}

// ---------------------------------------------------------------------------
// purge / purge_all / 校验
// ---------------------------------------------------------------------------

#[test]
fn purge_all_clears_own_entries() {
    let t = TempTrash::new("pa");
    let k1 = make_session(&t, "pa1", "t1", &["x"]);
    let k2 = make_session(&t, "pa2", "t2", &["y"]);
    let e1 = trash_chat_log_in(&t.loc, &k1, "batch").unwrap().unwrap();
    let e2 = trash_chat_log_in(&t.loc, &k2, "batch").unwrap().unwrap();
    assert_eq!(trash_list_in(&t.loc).len(), 2);

    let n = trash_purge_all_in(&t.loc).expect("清空须成功");
    assert_eq!(n, 2, "清掉本 loc 全部条目");
    assert!(trash_list_in(&t.loc).is_empty());
    assert!(!t.entry_dir(&e1).exists() && !t.entry_dir(&e2).exists());
}

#[test]
fn invalid_entry_names_rejected() {
    let t = TempTrash::new("invalid");
    for bad in ["../escape", "a/b", "a\\b", "..", "", "x/../y"] {
        assert!(
            trash_restore_in(&t.loc, bad, None).is_err(),
            "restore 须拒绝非法条目名 {bad:?}"
        );
        assert!(
            trash_purge_in(&t.loc, bad).is_err(),
            "purge 须拒绝非法条目名 {bad:?}"
        );
    }
    assert!(
        trash_restore_in(&t.loc, "不存在条目", None).is_err(),
        "不存在的条目诚实报错"
    );
}

#[test]
fn entry_name_shows_deleted_at_prefix_and_sort_order() {
    let t = TempTrash::new("order");
    let k = make_session(&t, "order", "序", &["z"]);
    let e = trash_chat_log_in(&t.loc, &k, "single").unwrap().unwrap();
    let (ms, safe) = e.split_once('_').unwrap();
    let ms: u64 = ms.parse().unwrap();
    assert_eq!(
        safe,
        nemesis_utils::sanitize::sanitize_path_segment(&k),
        "目录名 safe 段与生产寻址同源"
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    assert!(
        now >= ms && now - ms < 60_000,
        "目录名 ms 前缀 ≈ 删除时刻（{ms} vs now {now}）"
    );

    // 两条目并存时新删在前（ms desc + entry desc）。
    put_msg(&t, &k, "user", "z2");
    let e2 = trash_chat_log_in(&t.loc, &k, "single").unwrap().unwrap();
    let list = trash_list_in(&t.loc);
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["entry"], serde_json::json!(e2), "新删在前");
    assert_eq!(list[1]["entry"], serde_json::json!(e));
    trash_purge_in(&t.loc, &e).unwrap();
    trash_purge_in(&t.loc, &e2).unwrap();
}

// ---------------------------------------------------------------------------
// 四件套（2026-11-05 BUG①）：todo 文件随会话进出回收站
// ---------------------------------------------------------------------------

/// BUG① 根修回归：软删把 todo 一并移入条目（live 不残留孤儿）。
#[test]
fn trash_moves_todo_into_entry() {
    let t = TempTrash::new("todo-in");
    let k = make_session(&t, "todo-in", "带清单", &["q"]);
    put_todo(
        &t,
        &k,
        &[serde_json::json!({"content": "任务A", "status": "completed"})],
    );

    let entry = trash_chat_log_in(&t.loc, &k, "single").unwrap().unwrap();
    // live todo 已随移入消失（BUG① 的孤儿形态不再产生）。
    assert!(!t.loc.todo_path(&k).exists(), "live todo 须移走");
    // 条目内 todo 副本 + 清单标记。
    assert!(t.entry_dir(&entry).join("todo.json").exists());
    let raw = std::fs::read_to_string(t.entry_dir(&entry).join("trash.json")).unwrap();
    let m: TrashManifest = serde_json::from_str(&raw).unwrap();
    assert!(m.todo, "清单 todo 标记须为 true");
    assert!(m.bytes > 0);
}

/// 无 todo 的会话软删 = 条目形态与旧版逐字节同构（todo:false、无副本）。
#[test]
fn trash_without_todo_keeps_legacy_entry_shape() {
    let t = TempTrash::new("todo-absent");
    let k = make_session(&t, "todo-absent", "无清单", &["q"]);
    let entry = trash_chat_log_in(&t.loc, &k, "single").unwrap().unwrap();
    assert!(!t.entry_dir(&entry).join("todo.json").exists());
    let raw = std::fs::read_to_string(t.entry_dir(&entry).join("trash.json")).unwrap();
    let m: TrashManifest = serde_json::from_str(&raw).unwrap();
    assert!(!m.todo);
}

/// 恢复把 todo 移回原键（且先清目标键 live 孤儿防 rename 撞车卡死）。
#[test]
fn restore_brings_todo_back_to_key() {
    let t = TempTrash::new("todo-restore");
    let k = make_session(&t, "todo-restore", "恢复清单", &["q"]);
    put_todo(
        &t,
        &k,
        &[serde_json::json!({"content": "B", "status": "pending"})],
    );
    let entry = trash_chat_log_in(&t.loc, &k, "single").unwrap().unwrap();
    // 模拟 BUG① 实例形态：条目外残留一份孤儿 live todo（旧版本产物）。
    put_todo(
        &t,
        &k,
        &[serde_json::json!({"content": "孤儿", "status": "pending"})],
    );

    let out = trash_restore_in(&t.loc, &entry, None).unwrap();
    assert_eq!(out["restored"], serde_json::json!(k));
    // 恢复后 todo 以条目内副本为准（孤儿被先清，不被覆盖失败卡死）。
    let raw = std::fs::read_to_string(t.loc.todo_path(&k)).unwrap();
    let todos: Vec<serde_json::Value> = serde_json::from_str(&raw).unwrap();
    assert_eq!(todos[0]["content"], serde_json::json!("B"));
    assert!(!t.entry_dir(&entry).exists());
}

/// 改名恢复：todo 落新键（与 chat/meta 同键）。
#[test]
fn restore_renamed_lands_todo_on_new_key() {
    let t = TempTrash::new("todo-rename");
    let k = make_session(&t, "todo-rename", "改名清单", &["q"]);
    put_todo(
        &t,
        &k,
        &[serde_json::json!({"content": "C", "status": "pending"})],
    );
    let entry = trash_chat_log_in(&t.loc, &k, "single").unwrap().unwrap();

    let out = trash_restore_in(&t.loc, &entry, Some("todo-new-sid")).unwrap();
    let new_key = out["restored"].as_str().unwrap();
    assert!(new_key.starts_with(WEB_SESSION_KEY_PREFIX));
    let raw = std::fs::read_to_string(t.loc.todo_path(new_key)).unwrap();
    let todos: Vec<serde_json::Value> = serde_json::from_str(&raw).unwrap();
    assert_eq!(todos[0]["content"], serde_json::json!("C"));
    assert!(!t.loc.todo_path(&k).exists(), "旧键不得残留");
}

/// purge 顺带清 live 孤儿（旧形态条目：清单无 todo 字段 + 盘上有孤儿残留
/// ——BUG① 实例的收口路径）；清单缺失（孤儿目录）不寻址清 todo。
#[test]
fn purge_clears_live_todo_orphan() {
    let t = TempTrash::new("todo-purge");
    let k = make_session(&t, "todo-purge", "孤儿收口", &["q"]);
    let entry = trash_chat_log_in(&t.loc, &k, "single").unwrap().unwrap();
    // 模拟旧形态：清单被改写为无 todo 字段（serde default = false），
    // live 孤儿残留（2026-11-05 之前删除的产物）。
    let manifest_path = t.entry_dir(&entry).join("trash.json");
    let mut m: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    m.as_object_mut().unwrap().remove("todo");
    std::fs::write(&manifest_path, m.to_string()).unwrap();
    put_todo(
        &t,
        &k,
        &[serde_json::json!({"content": "孤儿", "status": "pending"})],
    );

    trash_purge_in(&t.loc, &entry).expect("purge 须成功");
    assert!(!t.loc.todo_path(&k).exists(), "live 孤儿须随 purge 清掉");
    assert!(!t.entry_dir(&entry).exists());

    // 孤儿目录（清单缺失）：purge 正常删目录，且不按不可信反推键清 todo。
    let k2 = make_session(&t, "todo-purge2", "孤儿目录", &["q"]);
    put_todo(
        &t,
        &k2,
        &[serde_json::json!({"content": "留守", "status": "pending"})],
    );
    let entry2 = trash_chat_log_in(&t.loc, &k2, "single").unwrap().unwrap();
    std::fs::remove_file(t.entry_dir(&entry2).join("trash.json")).unwrap();
    put_todo(
        &t,
        &k2,
        &[serde_json::json!({"content": "新会话", "status": "pending"})],
    );
    trash_purge_in(&t.loc, &entry2).unwrap();
    assert!(!t.entry_dir(&entry2).exists());
    assert!(
        t.loc.todo_path(&k2).exists(),
        "孤儿目录 purge 不得按反推键清 live todo"
    );
}

/// purge_all 走 trash_purge_in 单点（live todo 清扫语义一致）。
#[test]
fn purge_all_clears_live_todo_orphans_too() {
    let t = TempTrash::new("todo-pa");
    let k = make_session(&t, "todo-pa", "批量收口", &["q"]);
    let entry = trash_chat_log_in(&t.loc, &k, "batch").unwrap().unwrap();
    put_todo(
        &t,
        &k,
        &[serde_json::json!({"content": "孤儿", "status": "pending"})],
    );

    let n = trash_purge_all_in(&t.loc).unwrap();
    assert_eq!(n, 1);
    assert!(!t.loc.todo_path(&k).exists(), "批量清空须同样清 live 孤儿");
    assert!(!t.entry_dir(&entry).exists());
}

/// BUG-20261112-100 同键复用守卫：目标键已有在世会话（jsonl/meta 在场，
/// trash_restore 冲突检测同判据）= live todo 归属复用后的**新会话**，
/// purge 旧条目不得清它；键无在世会话的旧纪元孤儿照旧收口
/// （purge_clears_live_todo_orphan 锁住）。R841 修正案前提：复合通道键
/// 同键重开真实可达（BUG-20261107-024 实证）、import 接受自定义 sid——
/// 「键是 uuid 误清不可能」的旧注释前提不成立。
#[test]
fn purge_spares_reincarnated_session_todo() {
    let t = TempTrash::new("todo-reinc");
    let k = make_session(&t, "todo-reinc", "被删会话", &["q"]);
    let entry = trash_chat_log_in(&t.loc, &k, "single").unwrap().unwrap();

    // 同键复用：新会话在原键上重新物化（jsonl 在场即可，meta 等价判据），
    // 并写了自己的在用 todo。
    put_msg(&t, &k, "user", "重生后的第一条消息");
    put_todo(
        &t,
        &k,
        &[serde_json::json!({"content": "新会话在用清单", "status": "pending"})],
    );

    trash_purge_in(&t.loc, &entry).expect("purge 须成功");
    assert!(!t.entry_dir(&entry).exists(), "条目本身照常删除");
    assert!(
        t.loc.todo_path(&k).exists(),
        "复用后新会话的在用 todo 不得被旧条目 purge 清掉"
    );

    // 对照臂：复用会话也删除后（键回到无在世会话态），purge 同形态条目
    // 照旧清孤儿。
    let entry2 = trash_chat_log_in(&t.loc, &k, "single").unwrap().unwrap();
    put_todo(
        &t,
        &k,
        &[serde_json::json!({"content": "又一批孤儿", "status": "pending"})],
    );
    trash_purge_in(&t.loc, &entry2).unwrap();
    assert!(
        !t.loc.todo_path(&k).exists(),
        "键无在世会话时孤儿 todo 照旧收口"
    );
}

/// 行为锁：boundary 残留覆盖语义。目标键 boundary 残留（log/meta 缺席 =
/// 不构成冲突，恢复照常放行）被条目版本覆盖落位——std::fs::rename 两平台
/// 都替换已存在目标（Windows = MoveFileExW + MOVEFILE_REPLACE_EXISTING），
/// 冲突前置检查（log/meta）必要性正依赖该语义（否则恢复静默吞 live 会话）；
/// boundary 作为审计 sidecar 被覆盖是刻意语义（「恢复覆盖之」）。锁住两平台
/// 行为一致，防未来有人按「rename 目标存在即失败」的错误假设改设计。
#[test]
fn restore_succeeds_with_stale_boundary_residue_at_target() {
    let t = TempTrash::new("stale-boundary");
    let key = make_session(&t, "staleb", "残留恢复", &["restored body"]);
    // 先给目标键放一条 boundary（会随 trash 一起进条目——作为条目内容的基座）。
    put_boundary(&t, &key, "turn_end");
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    // 条目内 boundary 保持真实审计行；目标键再造外部残留（log/meta 缺席，
    // 不触发冲突拦截——正是修复前 Windows 卡死的形态）。
    put_boundary(&t, &key, "stale_residue");

    let out = trash_restore_in(&t.loc, &entry, None).expect("残留不得卡死恢复");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert_eq!(read_msgs(&t, &key).len(), 1, "消息完整");
    let boundary = std::fs::read_to_string(t.loc.boundary_path(&key)).unwrap();
    assert!(
        !boundary.contains("stale_residue"),
        "目标残留必须被条目版本覆盖: {boundary}"
    );
    assert!(boundary.contains("turn_end"), "条目版本落位: {boundary}");
    assert!(!t.entry_dir(&entry).exists(), "条目清掉");
}

/// 续作半成品保留锁：目标 boundary 已是本事务上次移入的半成品（源缺席）
/// 时，续作按缺席跳过 + 完成性验证兜底——半成品原样保留、meta 补齐、条目
/// 清掉，不丢件不重移。
#[test]
fn restore_resume_keeps_inflight_boundary_half_moved() {
    let t = TempTrash::new("resume-boundary");
    let key = make_session(&t, "resumeb", "半途boundary", &["s1"]);
    put_boundary(&t, &key, "turn_end");
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    // 手工构造半成品：chat + boundary 已到目标键，meta 留条目 + 事务标记。
    std::fs::rename(t.entry_dir(&entry).join("chat.jsonl"), t.loc.log_path(&key)).unwrap();
    std::fs::rename(
        t.entry_dir(&entry).join("boundary.jsonl"),
        t.loc.boundary_path(&key),
    )
    .unwrap();
    std::fs::write(
        t.entry_dir(&entry).join(RESTORE_MARKER_FILE),
        serde_json::json!({ "target_key": key }).to_string(),
    )
    .unwrap();

    let out = trash_restore_in(&t.loc, &entry, None).expect("续作须完成");
    assert_eq!(out["restored"], serde_json::json!(key));
    let boundary = std::fs::read_to_string(t.loc.boundary_path(&key)).unwrap();
    assert!(
        boundary.contains("turn_end"),
        "半成品 boundary 必须原样保留（不得被清场误删）: {boundary}"
    );
    assert!(!t.entry_dir(&entry).exists(), "条目清掉");
}

// ---------------------------------------------------------------------------
// v3 批次 5：整树回收站（7A）
// ---------------------------------------------------------------------------

/// 受控形态 home id（32 位小写 hex，`is_controlled_home_id` 校验锚）。
fn home_id_hex(tag: &str) -> String {
    let raw = format!("{}{}", run_hex(), tag);
    let mut out = String::new();
    for b in raw.bytes() {
        out.push_str(&format!("{b:02x}"));
        if out.len() >= 32 {
            break;
        }
    }
    out.truncate(32);
    out
}

/// 写锚 meta（home_agent_id + 可选类型段）——整树形态会话的存在性锚。
fn put_tree_meta(t: &TempTrash, key: &str, title: &str, home_id: &str, home_type: Option<&str>) {
    let mut m = serde_json::json!({ "title": title, "home_agent_id": home_id });
    if let Some(ty) = home_type {
        m["home_type"] = serde_json::json!(ty);
    }
    let p = t.loc.meta_path(key);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, m.to_string()).unwrap();
}

/// 造整树形态会话：锚 meta + 树 `{workspace}/agents/[{type}/]{id}/home/`，
/// 内含五类内容（chat_log.jsonl 消息 ×2 / ledger.jsonl / plans 资产 /
/// llm 报文轮目录 / capture 诊断目录）。返回 (key, home_id)。
fn make_tree_session(
    t: &TempTrash,
    tag: &str,
    title: &str,
    home_type: Option<&str>,
) -> (String, String) {
    let key = web_key(tag);
    let hid = home_id_hex(tag);
    put_tree_meta(t, &key, title, &hid, home_type);
    let tree = t.loc.home_tree_path(home_type, &hid);
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(
        tree_chat_log_path(&tree),
        "{\"role\":\"user\",\"content\":\"t1\"}\n{\"role\":\"assistant\",\"content\":\"t2\"}\n",
    )
    .unwrap();
    std::fs::write(tree.join("ledger.jsonl"), "{\"event\":\"e1\"}\n").unwrap();
    std::fs::create_dir_all(tree.join("plans")).unwrap();
    std::fs::write(tree.join("plans").join("p.md"), "# plan asset\n").unwrap();
    std::fs::create_dir_all(tree.join("llm").join("20261128_1")).unwrap();
    std::fs::write(
        tree.join("llm").join("20261128_1").join("00.request.md"),
        "req\n",
    )
    .unwrap();
    std::fs::create_dir_all(tree.join("capture").join("cap1")).unwrap();
    std::fs::write(tree.join("capture").join("cap1").join("tool.json"), "{}\n").unwrap();
    (key, hid)
}

/// 递归收集相对路径 + 字节大小清单（排序后比较——树一致性断言面）。
fn tree_listing(root: &std::path::Path) -> Vec<(String, u64)> {
    fn walk(dir: &std::path::Path, rel: &std::path::Path, out: &mut Vec<(String, u64)>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut es: Vec<_> = entries.flatten().collect();
        es.sort_by_key(|e| e.file_name());
        for e in es {
            let p = e.path();
            let r = rel.join(e.file_name());
            if p.is_dir() {
                walk(&p, &r, out);
            } else {
                let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                out.push((r.to_string_lossy().into_owned(), size));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, std::path::Path::new(""), &mut out);
    out
}

/// 行为锁（7A 删除面）：整树形态删除 = 树 + 锚 meta 进**同一个**条目
/// （`entry/home/` + `entry/meta.json`），原位清空（含 `{id}`/`{type}` 空
/// 壳父目录）；清单带 tree:true + C16 三元组 + 树内计数的 message_count；
/// 平面级联面（ledger 摘除 / capture 跟随删）**不消费**——树内 ledger/
/// capture 随树进站（软删语义翻转：恢复回带）。
#[test]
fn tree_trash_whole_tree_into_entry() {
    let t = TempTrash::new("tree-del");
    let (key, hid) = make_tree_session(&t, "treedel", "整树删除", Some("project"));
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);
    let before = tree_listing(&tree_src);
    // 平面级联面摆料：若误走平面臂，这两处会被级联清掉。
    let flat_ledger = t
        .loc
        .ledger_remove_targets(&key)
        .into_iter()
        .next()
        .unwrap();
    std::fs::create_dir_all(flat_ledger.parent().unwrap()).unwrap();
    std::fs::write(&flat_ledger, "{\"event\":\"flat\"}\n").unwrap();
    let flat_capture = t.loc.capture_root().join(format!("cap_{}", hid));
    std::fs::create_dir_all(&flat_capture).unwrap();
    std::fs::write(flat_capture.join("x.json"), "{}\n").unwrap();

    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();

    // 原位清空（树 + 锚 meta + 空壳父目录两层）。
    assert!(!tree_src.exists(), "树已离开原位");
    assert!(!tree_src.parent().unwrap().exists(), "{hid} 壳摘除");
    assert!(
        !t.loc
            .home_tree_path(Some("project"), &hid)
            .parent()
            .unwrap()
            .exists(),
        "类型段壳摘除"
    );
    assert!(!t.loc.meta_path(&key).exists(), "锚 meta 已进条目");

    // 条目布局：home/ 整树 + meta.json + trash.json。
    let entry_dir = t.entry_dir(&entry);
    let in_entry = tree_listing(&entry_dir.join("home"));
    assert_eq!(in_entry, before, "整树逐条目进站（相对路径 + 字节一致）");
    assert!(entry_dir.join("meta.json").is_file(), "锚 meta 进条目");
    assert!(
        !entry_dir.join("chat.jsonl").exists(),
        "平面四件套形态不得出现（记录面在树内）"
    );

    // 清单：tree:true + 三元组 + 计数（chat 2 行）。
    let mf: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(entry_dir.join("trash.json")).unwrap())
            .unwrap();
    assert_eq!(mf["tree"], serde_json::json!(true));
    assert_eq!(mf["home_id"], serde_json::json!(hid));
    assert_eq!(mf["home_type"], serde_json::json!("project"));
    assert_eq!(mf["message_count"], serde_json::json!(2));
    assert!(mf["bytes"].as_u64().unwrap() > 0, "整树字节合计");

    // 平面级联不消费：ledger/capture 原样（语义翻转面）。
    assert!(flat_ledger.is_file(), "树形态不走平面 ledger 摘除");
    assert!(
        flat_capture.join("x.json").is_file(),
        "树形态不走平面 capture 删"
    );
}

/// 行为锁（7A 恢复面 roundtrip）：整树删除 → 恢复，树逐条目（路径 + 字节
/// + 关键文件内容逐字节）回原位、锚 meta 回原键、条目清掉、软删翻转兑现
///   （ledger/capture 随树回带）。
#[test]
fn tree_restore_roundtrip_byte_exact() {
    let t = TempTrash::new("tree-rt");
    let (key, hid) = make_tree_session(&t, "treert", "整树往返", Some("project"));
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);
    let before = tree_listing(&tree_src);
    let chat_before = std::fs::read(tree_chat_log_path(&tree_src)).unwrap();
    let ledger_before = std::fs::read(tree_src.join("ledger.jsonl")).unwrap();

    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let out = trash_restore_in(&t.loc, &entry, None).expect("整树恢复成功");
    assert_eq!(out["restored"], serde_json::json!(key));

    // 树回原位：清单逐条目一致 + 记录/审计内容逐字节一致。
    assert_eq!(tree_listing(&tree_src), before, "树逐条目回位");
    assert_eq!(
        std::fs::read(tree_chat_log_path(&tree_src)).unwrap(),
        chat_before,
        "chat_log.jsonl 逐字节"
    );
    assert_eq!(
        std::fs::read(tree_src.join("ledger.jsonl")).unwrap(),
        ledger_before,
        "ledger 随树回带（软删翻转兑现）"
    );
    assert!(
        tree_src
            .join("capture")
            .join("cap1")
            .join("tool.json")
            .is_file()
    );
    // 锚 meta 回原键 + title 投影。
    let meta_raw = std::fs::read_to_string(t.loc.meta_path(&key)).unwrap();
    assert!(meta_raw.contains(&hid), "锚回原键");
    assert_eq!(out["title"], serde_json::json!("整树往返"));
    assert!(!t.entry_dir(&entry).exists(), "条目清掉");
}

/// 行为锁（7A 改名恢复）：树按 home_id 寻址、与目标键无关——改名恢复后
/// meta 落新键（锚内容不变）、树回**原位**（不随键搬家）。
#[test]
fn tree_restore_renamed_keeps_tree_in_place() {
    let t = TempTrash::new("tree-rn");
    let (key, hid) = make_tree_session(&t, "treern", "改名树", Some("project"));
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);
    let before = tree_listing(&tree_src);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();

    let new_sid = format!("renamed-{}", home_id_hex("rn"));
    let new_key = format!("{WEB_SESSION_KEY_PREFIX}{new_sid}");
    let out = trash_restore_in(&t.loc, &entry, Some(&new_sid)).expect("改名恢复");
    assert_eq!(out["restored"], serde_json::json!(new_key));
    assert_eq!(out["renamed"], serde_json::json!(true));
    // 树回原位（home_id 未变），meta 落新键且锚不变。
    assert_eq!(tree_listing(&tree_src), before, "树回原位");
    let meta_raw = std::fs::read_to_string(t.loc.meta_path(&new_key)).unwrap();
    assert!(meta_raw.contains(&hid), "新 meta 锚不变");
    assert!(!t.loc.meta_path(&key).exists(), "旧键空");
}

/// 行为锁（7A C10 冲突扩展）：目标键 meta 在场（会话重建）∥ 重算树位被
/// 占——两臂都结构化 conflict（不 Err 不吞件）；清障后恢复成功。
#[test]
fn tree_restore_conflict_when_tree_occupied() {
    let t = TempTrash::new("tree-cf");
    let (key, hid) = make_tree_session(&t, "treecf", "树冲突", Some("project"));
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();

    // 冲突面 A：目标键 meta 在场（同键会话已重建）。
    put_meta(&t, &key, "reborn");
    let out = trash_restore_in(&t.loc, &entry, None).unwrap();
    assert_eq!(out["conflict"], serde_json::json!(true), "meta 在场拦截");
    std::fs::remove_file(t.loc.meta_path(&key)).unwrap();

    // 冲突面 B：重算树位被外部占用（home_id 被占——同名树照拦）。
    std::fs::create_dir_all(&tree_src).unwrap();
    let out2 = trash_restore_in(&t.loc, &entry, None).unwrap();
    assert_eq!(out2["conflict"], serde_json::json!(true), "树位在场拦截");
    std::fs::remove_dir(&tree_src).unwrap();

    // 清障后恢复成功（C10 不误伤）。
    let out3 = trash_restore_in(&t.loc, &entry, None).expect("清障后恢复");
    assert_eq!(out3["restored"], serde_json::json!(key));
    assert!(tree_src.is_dir());
}

/// 行为锁（7A 续作）：树已回位 + meta 留条目 + 事务标记 = 半成品形态，
/// 续作跳过冲突检查补完 meta，条目清掉——树形 marker 协议与平面同语义。
#[test]
fn tree_restore_resume_completes_half_moved() {
    let t = TempTrash::new("tree-rz");
    let (key, hid) = make_tree_session(&t, "treerz", "树续作", Some("project"));
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    // 手工构造半成品：树已回位，meta 留条目 + 事务标记。
    std::fs::create_dir_all(tree_src.parent().unwrap()).unwrap();
    std::fs::rename(t.entry_dir(&entry).join("home"), &tree_src).unwrap();
    std::fs::write(
        t.entry_dir(&entry).join(RESTORE_MARKER_FILE),
        serde_json::json!({ "target_key": key }).to_string(),
    )
    .unwrap();

    let out = trash_restore_in(&t.loc, &entry, None).expect("续作须完成");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert!(t.loc.meta_path(&key).is_file(), "meta 补齐");
    assert!(tree_chat_log_path(&tree_src).is_file(), "树原样保留");
    assert!(!t.entry_dir(&entry).exists(), "条目清掉");
}

/// 行为锁（7A meta-only 条目）：锚 meta 在、树缺席（未物化/外力清理）=
/// 删除只收 meta（清单 tree:true + 0 条），恢复 meta 回键成功不炸树臂。
#[test]
fn tree_trash_meta_only_entry_roundtrip() {
    let t = TempTrash::new("tree-mo");
    let key = web_key("treemo");
    let hid = home_id_hex("treemo");
    put_tree_meta(&t, &key, "只有锚", &hid, Some("chat"));

    let entry = trash_chat_log_in(&t.loc, &key, "single")
        .unwrap()
        .expect("meta 在场 = 有可恢复物");
    let entry_dir = t.entry_dir(&entry);
    assert!(!entry_dir.join("home").exists(), "无树不造假");
    let mf: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(entry_dir.join("trash.json")).unwrap())
            .unwrap();
    assert_eq!(mf["tree"], serde_json::json!(true));
    assert_eq!(mf["message_count"], serde_json::json!(0));

    let out = trash_restore_in(&t.loc, &entry, None).expect("meta-only 恢复");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert!(t.loc.meta_path(&key).is_file(), "meta 回键");
    assert!(!t.entry_dir(&entry).exists());
}

/// 行为锁（7A 空会话）：树与锚 meta 全缺席 = Ok(None)（无物可收）。
#[test]
fn tree_trash_empty_session_returns_none() {
    let t = TempTrash::new("tree-none");
    let key = web_key("treenone");
    let got = trash_chat_log_in(&t.loc, &key, "single").unwrap();
    assert!(got.is_none(), "从未物化的会话无可收");
}

/// 行为锁（7A 孤儿整树条目）：清单丢失的整树条目——列表诚实反推（计数
/// 按树内 chat_log），恢复拒绝（树落点不可重算），purge 照常整条清。
#[test]
fn orphan_tree_entry_listed_restore_refused_purge_ok() {
    let t = TempTrash::new("tree-orph");
    let (key, hid) = make_tree_session(&t, "treeorph", "孤儿树", Some("project"));
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    // 抹清单 → 孤儿。
    std::fs::remove_file(t.entry_dir(&entry).join("trash.json")).unwrap();

    let listed = trash_list_in(&t.loc);
    let hit = listed
        .iter()
        .find(|e| e["entry"] == serde_json::json!(entry))
        .expect("孤儿树条目诚实列出");
    assert_eq!(hit["orphan"], serde_json::json!(true));
    assert_eq!(hit["message_count"], serde_json::json!(2), "树内计数反推");

    let err = trash_restore_in(&t.loc, &entry, None)
        .expect_err("孤儿整树条目恢复必须拒绝（树落点不可重算）");
    assert!(err.contains("清单"), "拒绝理由点名清单缺失: {err}");
    assert!(
        t.entry_dir(&entry).join("home").is_dir(),
        "拒绝后条目原样（可 purge）"
    );

    trash_purge_in(&t.loc, &entry).expect("孤儿树 purge 照常");
    assert!(!t.entry_dir(&entry).exists(), "整条清掉（含树）");
    let _ = hid;
}

/// 行为锁（7A 存量扁平绑定）：锚只有 id 无类型段（home_type 缺席）= 树在
/// 扁平位 `agents/{id}/home`（拍板 4 原地公式），删除/恢复走整树臂、树回
/// 扁平原位——统一「整树」承诺覆盖存量绑定。
#[test]
fn tree_legacy_flat_binding_roundtrip() {
    let t = TempTrash::new("tree-flat");
    let (key, hid) = make_tree_session(&t, "treeflat", "存量扁平", None);
    let tree_src = t.loc.home_tree_path(None, &hid);
    assert!(
        tree_src.starts_with(t.root.join("agents").join(&hid)),
        "存量树在扁平位: {tree_src:?}"
    );
    let before = tree_listing(&tree_src);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    assert!(!tree_src.exists(), "扁平位树进站");

    let mf: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(t.entry_dir(&entry).join("trash.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(mf["tree"], serde_json::json!(true));
    assert_eq!(mf["home_type"], serde_json::Value::Null, "类型段缺席如实记");

    trash_restore_in(&t.loc, &entry, None).expect("存量扁平恢复");
    assert_eq!(tree_listing(&tree_src), before, "树回扁平原位");
    assert!(t.loc.meta_path(&key).is_file(), "锚 meta 回键");
}

/// 行为锁（7A 平面 jsonl 残留）：分型会话定形前的旧半段（锚 meta + 树 +
/// 平面 jsonl 三者并存）——删除把三面收进**一个**条目（树 + meta +
/// chat.jsonl），恢复三面各回各位：树回 home 位、meta 回键、jsonl 回平面
/// 位（树内 chat_log 在场时回位 jsonl 只是惰性残留、读侧遮蔽；缺席时它是
/// 读侧可见记录必须回）。计数 = 树内优先。
#[test]
fn tree_trash_captures_flat_jsonl_residue_and_restores() {
    let t = TempTrash::new("tree-mix");
    let (key, hid) = make_tree_session(&t, "treemix", "新旧半段", Some("project"));
    // 平面旧半段（定形前写入）。
    put_msg(&t, &key, "user", "old half");
    put_msg(&t, &key, "assistant", "old reply");
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);

    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let entry_dir = t.entry_dir(&entry);
    assert!(!t.loc.log_path(&key).exists(), "平面 jsonl 随条目走");
    assert!(entry_dir.join("chat.jsonl").is_file(), "平面 jsonl 进条目");
    // 计数树内优先（树 2 行，非平面 2 行——相同时不可辨，故树内造 3 行）。
    std::fs::write(
        entry_dir
            .join("home")
            .join("chat_log.jsonl"),
        "{\"role\":\"user\",\"content\":\"t1\"}\n{\"role\":\"assistant\",\"content\":\"t2\"}\n{\"role\":\"user\",\"content\":\"t3\"}\n",
    )
    .unwrap();
    let mf: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(entry_dir.join("trash.json")).unwrap())
            .unwrap();
    assert_eq!(
        mf["message_count"],
        serde_json::json!(2),
        "清单在删除时刻冻结"
    );

    trash_restore_in(&t.loc, &entry, None).expect("三面恢复");
    assert!(t.loc.log_path(&key).is_file(), "平面 jsonl 回平面位");
    assert!(tree_chat_log_path(&tree_src).is_file(), "树回位");
    assert!(t.loc.meta_path(&key).is_file(), "meta 回键");
    let restored = read_msgs(&t, &key).len();
    assert_eq!(restored, 2, "平面旧半段完整回位（读侧回落可见）");
    assert!(!t.entry_dir(&entry).exists());
}

/// BUG-20261127-031 回归锁：trash 移动顺序 = 次要件（boundary/meta/todo）
/// 在前、jsonl（对话主体）最后。meta 被持久句柄锁卡死（share_mode(1) 模拟
/// AV/索引器抓高频写的 meta）时 Err 上浮，但 jsonl 必须未动——会话仍可见、
/// 重试收敛；旧顺序（jsonl 先移）同一失败形态 = 对话主体已离开
/// session_logs，调用方拿到不可行动的误报（sessions.list 永无重试路径），
/// 且删除级联被跳过后 cron 按排程复活空会话僵尸。Windows 形态（share_mode
/// 锁；Linux 编译期消失）。BUG-20261220-012 改判：失败 = 整体回滚——先行的
/// boundary/todo 回原位、新建条目清除、Err 说明已回滚可重试（旧断言把
/// 「boundary 留在条目 = 会话被摘走 sidecar」钉成契约）；解锁后重试收敛为
/// 单份完整条目。
#[cfg(windows)]
#[test]
fn trash_meta_locked_err_keeps_jsonl_in_session_logs() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = TempTrash::new("meta-locked");
    let key = make_session(&t, "lockmeta", "锁meta会话", &["问1", "问2"]);
    put_boundary(&t, &key, "turn_end");
    put_todo(
        &t,
        &key,
        &[serde_json::json!({"content": "t1", "status": "pending"})],
    );

    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // 拒 WRITE|DELETE → rename（需 DELETE 权）穿满重试窗口
        .open(t.loc.meta_path(&key))
        .unwrap();

    let err = trash_chat_log_in(&t.loc, &key, "single").unwrap_err();
    drop(lock);
    assert!(
        t.loc.log_path(&key).exists(),
        "jsonl 必须未动（会话可见可重试）: err={err}"
    );
    assert!(
        t.loc.meta_path(&key).exists(),
        "锁着的 meta 未移走: err={err}"
    );
    assert!(
        t.loc.boundary_path(&key).is_file() && t.loc.todo_path(&key).is_file(),
        "BUG-20261220-012：先行的 boundary/todo 回滚回原位（会话不被摘走 sidecar）: err={err}"
    );
    let leftovers: Vec<PathBuf> = std::fs::read_dir(t.loc.trash_root())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    assert!(
        leftovers.is_empty(),
        "BUG-20261220-012：回滚成功 = 本次新建的条目清除（不得留无清单孤儿）: {leftovers:?}"
    );
    assert!(
        err.contains("已回滚") && !err.contains("回滚未成"),
        "Err 说明已回滚可重试: {err}"
    );

    // 解锁后重试 = 可重试收敛：单份完整条目（四件套 + 清单）、原位清空。
    let entry2 = trash_chat_log_in(&t.loc, &key, "single")
        .expect("重试须成功")
        .expect("四件套在场的会话须产出条目");
    let ed2 = t.entry_dir(&entry2);
    for f in [
        "chat.jsonl",
        "meta.json",
        "boundary.jsonl",
        "todo.json",
        "trash.json",
    ] {
        assert!(ed2.join(f).is_file(), "重试后 {f} 入条目（单份完整条目）");
    }
    assert!(
        !t.loc.log_path(&key).exists()
            && !t.loc.meta_path(&key).exists()
            && !t.loc.boundary_path(&key).exists()
            && !t.loc.todo_path(&key).exists(),
        "重试后四件套离开原位"
    );
    let entries = std::fs::read_dir(t.loc.trash_root())
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_dir())
        .count();
    assert_eq!(entries, 1, "同键只有一份条目");
}

// =========================================================================
// BUG-20261127-038：回收站清空/清单臂链接穿透（BUG-20261127-033 同威胁模型
// 漏网）回归锁。回收站根或条目位是 junction 时，旧形态清空会枚举外部真实
// 子目录逐一 remove_dir_all（数据破坏面）；清单臂穿链接披露外部目录内容。
// 修复后：链接根 = 诚实 no-op（Ok(0)），链接条目整条跳过。
//
// 链接种植：Windows `mklink /J`（junction，无特权）/ unix symlink。
// =========================================================================

fn plant_link(at: &std::path::Path, name: &str, target: &std::path::Path) {
    #[cfg(windows)]
    {
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(at.join(name))
            .arg(target)
            .output()
            .expect("run mklink");
        assert!(
            out.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&out.stdout)
        );
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, at.join(name)).expect("symlink");
}

/// 外部真实树夹具：<root>/sub/f.txt。
fn plant_external_tree(root: &std::path::Path) -> std::path::PathBuf {
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    let f = sub.join("f.txt");
    std::fs::write(&f, b"precious").unwrap();
    f
}

/// 清单形态真实条目夹具（对照：真实条目照常处理）。
fn plant_manifest_entry(trash_root: &std::path::Path, name: &str, key: &str) {
    let dir = trash_root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("chat.jsonl"),
        "{\"role\":\"user\",\"content\":\"x\"}\n",
    )
    .unwrap();
    let manifest = serde_json::json!({
        "original_session_key": key,
        "deleted_at_ms": 1u64,
        "message_count": 1u64,
        "bytes": 30u64,
    });
    std::fs::write(dir.join("trash.json"), manifest.to_string()).unwrap();
}

/// 根位链接锁：回收站根本身是 junction → 清空 = 诚实 no-op（Ok(0)），
/// 外部真实子目录原样留存（remove_dir_all 穿链接 = 数据破坏）。
#[test]
fn purge_all_junction_root_skipped_external_intact() {
    let external = tempfile::tempdir().unwrap();
    let f = plant_external_tree(external.path());

    // 注入夹具：trash 根位换成 junction（真实目录拆除后原位种链接指外部树）。
    let t = TempTrash::new("purge_junc_root");
    let trash = t.loc.trash_root().to_path_buf();
    std::fs::remove_dir(&trash).unwrap();
    plant_link(trash.parent().unwrap(), "trash", external.path());

    let n = trash_purge_all_in(&t.loc).expect("链接根 = 诚实 no-op");
    assert_eq!(n, 0, "链接根必须整目录跳过");
    assert!(f.is_file(), "外部真实文件必须原样留存（数据破坏锁）");
}

/// 条目链接锁：junction 条目整条跳过（外部树原样），真实条目照常清空
/// （守卫不误伤的对照证据）。
#[test]
fn purge_all_junction_entry_skipped_real_entry_still_purged() {
    let external = tempfile::tempdir().unwrap();
    let f = plant_external_tree(external.path());

    let t = TempTrash::new("purge_junc_entry");
    plant_link(t.loc.trash_root(), "junc", external.path());
    plant_manifest_entry(t.loc.trash_root(), "good", "web:t1");

    let n = trash_purge_all_in(&t.loc).expect("清空应成功");
    assert_eq!(n, 1, "真实条目照常清空（守卫不误伤）");
    assert!(
        !t.loc.trash_root().join("good").exists(),
        "真实条目已被清空"
    );
    assert!(
        t.loc.trash_root().join("junc").exists(),
        "链接条目本体留存（跳过非删除）"
    );
    assert!(f.is_file(), "外部真实文件必须原样留存（数据破坏锁）");
}

/// 清单臂链接锁：junction 条目不进清单（读侧不穿链接披露外部目录）。
#[test]
fn trash_list_junction_entry_not_listed() {
    let external = tempfile::tempdir().unwrap();
    let f = plant_external_tree(external.path());

    let t = TempTrash::new("list_junc_entry");
    // 链接名用可派生形态（<ms>_<safe>）——不成形态的名字会被下游
    // 「目录名都不成形态跳过」掩蔽，守卫锁就不咬合了。
    plant_link(t.loc.trash_root(), "1700000000000_web_zz", external.path());
    plant_manifest_entry(t.loc.trash_root(), "good", "web:t2");

    let list = trash_list_in(&t.loc);
    let names: Vec<String> = list
        .iter()
        .filter_map(|v| v.get("entry").and_then(|e| e.as_str()).map(String::from))
        .collect();
    assert!(
        names.iter().all(|n| n != "1700000000000_web_zz"),
        "链接条目不得进清单: {names:?}"
    );
    assert!(
        names.iter().any(|n| n == "good"),
        "真实条目照常列出（守卫不误伤）"
    );
    assert!(f.is_file(), "外部真实文件原样（读侧守卫）");
}

/// 回归锁（2026-12-02）：幽灵键软删零副作用——生产形态
/// （[`TrashLocations::production`] 单例寻址）下守卫若误用写位定址
/// （log_path/boundary_path 定形内联），会给不存在的键物化锚 meta（落
/// 平面位）→ meta.exists() 自激命中 → 移走刚物化的锚 → 幽灵条目
/// （唯一载荷 = 锚 meta；web 并行套件实测污染 sessions_trash 断言两轮）。
/// 守卫契约（四件全缺席 = Ok(None) 零副作用）必须在生产形态下钉住——
/// 注入形态测不出此病（with_dirs 的 log_path 本就零副作用），故本测试
/// 走 nemesis-agent 进程测试 home 重定向（chat_log/session_home 同款）。
#[test]
fn trash_ghost_key_is_zero_side_effect_in_production_form() {
    crate::test_home::ensure_redirected();
    let key = web_key("ghost");
    // 前置：键确无盘上存在物（读位谓词）。
    assert!(
        !crate::chat_log::chat_log_exists(&key),
        "前置：幽灵键无 jsonl"
    );
    let trash_before = trash_entry_count();
    let out = trash_chat_log(&key, "single").expect("幽灵键软删须 Ok");
    assert_eq!(out, None, "四件全缺席 = Ok(None)（守卫契约）");
    // 零副作用三面：键未定形（无锚）、平面位无 meta 侧车、回收站无新条目。
    assert!(
        crate::session_home::resolve_home_agent_id(&key).is_none(),
        "幽灵键不得被定形（锚 meta 未落盘）"
    );
    let safe = nemesis_utils::sanitize::sanitize_path_segment(&key);
    let meta_p = nemesis_path::default_path_manager()
        .sessions_log_dir()
        .join(format!("{safe}.meta.json"));
    assert!(!meta_p.exists(), "锚 meta 侧车不得落盘");
    assert_eq!(trash_entry_count(), trash_before, "回收站不得新增条目");
}

/// 回收站条目计数（生产形态 trash 根；root 缺席 = 0）。
fn trash_entry_count() -> usize {
    std::fs::read_dir(trash_root())
        .map(|rd| rd.filter_map(|e| e.ok()).count())
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// BUG-20261206-095：恢复侧清单可信闸（类型段白名单 + home id 受控形态）
// ---------------------------------------------------------------------------

/// 逃逸测试夹具：workspace 钉在 root 的 `ws/` 子目录——篡改清单的 `../`
/// 逃逸目标落 `root/esc`（root 内随 Drop 自清理、workspace 外可断言）。
struct EscWsTemp {
    root: PathBuf,
    loc: TrashLocations,
}

impl EscWsTemp {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "nb_trash_esc_{}_{:x}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            SEQ.fetch_add(1, Ordering::Relaxed),
            tag
        ));
        let ws = root.join("ws");
        let logs = ws.join("session_logs");
        let boundary = ws.join("boundary");
        let trash = ws.join("trash");
        let sessions = ws.join("sessions");
        let ledger = ws.join("event_ledger");
        let capture = ws.join("capture");
        for d in [&logs, &boundary, &trash, &sessions, &ledger, &capture] {
            std::fs::create_dir_all(d).unwrap();
        }
        let loc = TrashLocations::with_dirs(trash, logs, boundary, sessions, ledger, capture, ws);
        Self { root, loc }
    }

    fn entry_dir(&self, entry: &str) -> PathBuf {
        self.loc.trash_root().join(entry)
    }
}

impl Drop for EscWsTemp {
    fn drop(&mut self) {
        let _ = nemesis_utils::fsutil::remove_dir_all_retry(&self.root);
    }
}

/// 手工造整树回收站条目（清单三元组取受控合法形态 + `home/` 树 + 锚
/// meta），返回 (entry 名, key, home_id)——调用方随后篡改清单模拟盘上
/// 可写域攻击（trash_restore_in 分派树臂需要的最小完整条目）。
fn craft_tree_entry(loc: &TrashLocations, tag: &str) -> (String, String, String) {
    let key = web_key(tag);
    let hid = home_id_hex(tag);
    let entry = format!(
        "1700000000000_{}",
        nemesis_utils::sanitize::sanitize_path_segment(&key)
    );
    let d = loc.trash_root().join(&entry);
    std::fs::create_dir_all(d.join("home")).unwrap();
    std::fs::write(
        d.join("home").join("chat_log.jsonl"),
        "{\"role\":\"user\",\"content\":\"m1\"}\n",
    )
    .unwrap();
    std::fs::write(
        d.join("trash.json"),
        serde_json::json!({
            "original_session_key": key,
            "deleted_at_ms": 1_700_000_000_000u64,
            "message_count": 1,
            "bytes": 33u64,
            "source": "single",
            "todo": false,
            "tree": true,
            "home_id": hid,
            "home_type": "project",
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        d.join("meta.json"),
        serde_json::json!({ "title": "esc", "home_agent_id": hid, "home_type": "project" })
            .to_string(),
    )
    .unwrap();
    (entry, key, hid)
}

/// 篡改条目清单的某字段（清单是盘上文件 = agent 可写域，缺陷前提）。
fn tamper_manifest(entry_dir: &std::path::Path, field: &str, value: serde_json::Value) {
    let p = entry_dir.join("trash.json");
    let mut mf: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    mf[field] = value;
    std::fs::write(&p, mf.to_string()).unwrap();
}

/// BUG-20261206-095 回归锁（红证形态：修复前恢复成功，整树被 rename 到
/// workspace 外 `root/esc/<id>/home`）：清单 `home_type` 是盘上文件内容，
/// 曾不经校验直拼树落点——`../` 相对形态把「恢复」变成对 workspace 外的
/// `create_dir_all` + 整树搬运。修复后必须诚实拒绝（条目保留可 purge），
/// workspace 外零写入、受控原落点零写入。
#[test]
fn restore_rejects_manifest_escape_home_type() {
    let t = EscWsTemp::new("esc-type");
    let (entry, key, hid) = craft_tree_entry(&t.loc, "esctype");
    tamper_manifest(
        &t.entry_dir(&entry),
        "home_type",
        serde_json::json!("../esc"),
    );

    let err = trash_restore_in(&t.loc, &entry, None)
        .expect_err("篡改 home_type 的恢复必须拒绝（树落点不可信）");
    assert!(err.contains("清单损坏"), "{err}");
    assert!(!t.root.join("esc").exists(), "workspace 外不得建目录");
    assert!(
        !t.loc.home_tree_path(Some("project"), &hid).exists(),
        "受控原落点不得被写（拒绝须发生在任何移动之前）"
    );
    assert!(t.entry_dir(&entry).is_dir(), "条目保留（可 purge）");
    assert!(!t.loc.meta_path(&key).exists(), "meta 未回键");
}

/// BUG-20261206-095 回归锁（id 分量）：清单 home_id 非 32-hex 受控形态 =
/// 清单损坏，同诚实拒绝（id 虽经 resolver 消毒不可逃逸，信任边界仍按
/// 三元组整体验——损坏清单不得静默落到消毒后的垃圾位）。
#[test]
fn restore_rejects_manifest_corrupt_home_id() {
    let t = EscWsTemp::new("esc-id");
    let (entry, key, _) = craft_tree_entry(&t.loc, "escid");
    tamper_manifest(
        &t.entry_dir(&entry),
        "home_id",
        serde_json::json!("../other"),
    );

    let err = trash_restore_in(&t.loc, &entry, None).expect_err("损坏 home_id 的恢复必须拒绝");
    assert!(err.contains("清单损坏"), "{err}");
    assert!(t.entry_dir(&entry).is_dir(), "条目保留（可 purge）");
    assert!(!t.loc.meta_path(&key).exists(), "meta 未回键");
}

// ---------------------------------------------------------------------------
// pending sidecar 随条目进站/回站（BUG-20261215-010）
// ---------------------------------------------------------------------------

/// 写 pending sidecar（fixture 平面公式位；行形自洽——trash 只搬文件不解析）。
fn put_pending(t: &TempTrash, key: &str, content: &str) {
    let p = (t.loc.pending_dest)(key);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .unwrap();
    writeln!(
        f,
        "{}",
        serde_json::json!({"session_key": key, "content": content})
    )
    .unwrap();
}

fn pending_src(t: &TempTrash, key: &str) -> PathBuf {
    (t.loc.pending_candidates)(key).into_iter().next().unwrap()
}

#[test]
fn trash_moves_pending_sidecar_and_taking_into_entry() {
    let t = TempTrash::new("pend_move");
    let key = make_session(&t, "pm", "待恢复", &["q1"]);
    put_pending(&t, &key, "排队一");
    // `.taking` 崩溃残留（take rename 后进程终止形态）同款跟走
    let taking = pending_src(&t, &key).with_extension("taking");
    std::fs::write(
        &taking,
        serde_json::json!({"session_key": key, "content": "taking 残留"}).to_string(),
    )
    .unwrap();

    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    assert!(
        ed.join("pending.sidecar").is_file(),
        "pending.sidecar 必须随条目进站"
    );
    assert!(
        ed.join("pending.taking").is_file(),
        "pending.taking 崩溃残留必须随条目进站"
    );
    assert!(
        !pending_src(&t, &key).exists(),
        "原点不得滞留 pending（滞留 = drain 作废窗口）"
    );
    assert!(!taking.exists());
}

#[test]
fn restore_brings_pending_taking_back_to_derived_path() {
    // BUG-20261219-025 回归：`.taking` 崩溃残留 restore 回 with_extension
    // 派生路径（base 回 base 位、残留回残留位，各归各位——take 下一轮
    // 残留优先收走的形态成立）。
    let t = TempTrash::new("pend_taking_restore");
    let key = make_session(&t, "ptr", "暂停中", &["q1"]);
    put_pending(&t, &key, "排队一");
    let taking = pending_src(&t, &key).with_extension("taking");
    std::fs::write(
        &taking,
        serde_json::json!({"session_key": key, "content": "taking 残留"}).to_string(),
    )
    .unwrap();

    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    assert!(!pending_src(&t, &key).exists() && !taking.exists());

    let out = trash_restore_in(&t.loc, &entry, None).unwrap();
    assert_eq!(out["restored"].as_str().unwrap(), key);
    assert!(
        pending_src(&t, &key).is_file(),
        "base pending 必须回 base 位"
    );
    assert!(taking.is_file(), ".taking 残留必须回 with_extension 派生位");
}

#[test]
fn restore_brings_pending_back_to_key() {
    let t = TempTrash::new("pend_restore");
    let key = make_session(&t, "pr", "暂停中", &["q1"]);
    put_pending(&t, &key, "排队一");
    put_pending(&t, &key, "排队二");
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    // 软删窗口不变量：条目在册、原点无 pending（drain 无从作废）
    assert!(!pending_src(&t, &key).exists());

    let out = trash_restore_in(&t.loc, &entry, None).unwrap();
    assert_eq!(out["restored"].as_str().unwrap(), key);
    let back = pending_src(&t, &key);
    assert!(back.is_file(), "restore 必须把 pending 带回原位");
    let raw = std::fs::read_to_string(&back).unwrap();
    assert!(
        raw.contains("排队一") && raw.contains("排队二"),
        "排队内容逐行保全"
    );
}

#[test]
fn restore_renamed_lands_pending_on_new_key() {
    let t = TempTrash::new("pend_rename");
    let key = make_session(&t, "pn", "改名恢复", &["q1"]);
    put_pending(&t, &key, "排队");
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let new_sid = format!("nbtrash{}-renamed", run_hex());
    let out = trash_restore_in(&t.loc, &entry, Some(&new_sid)).unwrap();
    let new_key = out["restored"].as_str().unwrap().to_string();
    assert_ne!(new_key, key);
    let dst = (t.loc.pending_dest)(&new_key);
    assert!(dst.is_file(), "改名恢复 pending 落新键 dest");
    assert!(std::fs::read_to_string(dst).unwrap().contains("排队"));
}

// ---------------------------------------------------------------------------
// 会话错误记录级联（BUG-20261215-013）：软删/purge 隐私清理
// ---------------------------------------------------------------------------

/// 工作区级 session_errors 账本落一行 episode（目录 = dir_for(workspace)，
/// 与记录器 init/级联同源）。
fn put_se_line(t: &TempTrash, key: &str, trace: &str) {
    use crate::r#loop::session_error_recorder;
    let dir = session_error_recorder::dir_for(&t.root);
    std::fs::create_dir_all(&dir).unwrap();
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("2026-12-15.jsonl"))
        .unwrap();
    use std::io::Write;
    writeln!(
        f,
        "{}",
        serde_json::json!({"kind": "occurrence", "trace_id": trace, "sid": key})
    )
    .unwrap();
}

fn se_line_count(t: &TempTrash) -> usize {
    use crate::r#loop::session_error_recorder;
    let dir = session_error_recorder::dir_for(&t.root);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return 0;
    };
    let mut n = 0usize;
    for e in entries.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x == "jsonl") {
            let raw = std::fs::read_to_string(&p).unwrap_or_default();
            n += raw.lines().filter(|l| !l.trim().is_empty()).count();
        }
    }
    n
}

/// 平面软删：目标会话 episode 行级联摘除，其他会话行幸存。
#[test]
fn soft_delete_cascades_session_error_lines() {
    let t = TempTrash::new("se-flat");
    let key = make_session(&t, "seflat", "会话错误级联", &["问"]);
    let other = make_session(&t, "seother", "别家", &["问"]);
    put_se_line(&t, &key, "trace-del");
    put_se_line(&t, &key, "trace-del-2");
    put_se_line(&t, &other, "trace-keep");
    assert_eq!(se_line_count(&t), 3);

    trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();

    assert_eq!(se_line_count(&t), 1, "目标会话两行摘除、别家会话一行幸存");
    let raw = std::fs::read_to_string(
        crate::r#loop::session_error_recorder::dir_for(&t.root).join("2026-12-15.jsonl"),
    )
    .unwrap();
    assert!(raw.contains("trace-keep"), "幸存行在案");
    assert!(!raw.contains("trace-del"), "被删会话行不在案");
}

/// 整树软删：session_errors 不随树（工作区级按日文件）——同样级联摘除。
#[test]
fn tree_soft_delete_cascades_session_error_lines() {
    let t = TempTrash::new("se-tree");
    let (key, _hid) = make_tree_session(&t, "setree", "整树级联", Some("project"));
    put_se_line(&t, &key, "trace-tree");
    assert_eq!(se_line_count(&t), 1);

    trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();

    assert_eq!(se_line_count(&t), 0, "树形态软删同样级联（账本不在树内）");
}

/// purge 兜存量：级联上线前软删的残留行（软删后手工补摆模拟），
/// purge = 硬删归零（非转世守卫下）。
#[test]
fn purge_removes_legacy_session_error_lines() {
    let t = TempTrash::new("se-purge");
    let key = make_session(&t, "sepg", "存量兜底", &["问"]);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    // 软删级联已清零；补摆 = 级联上线前的存量残留形态
    put_se_line(&t, &key, "trace-legacy");
    assert_eq!(se_line_count(&t), 1);

    trash_purge_in(&t.loc, &entry).unwrap();

    assert_eq!(se_line_count(&t), 0, "purge 兜清存量残留");
}

/// 转世守卫：键被新会话复用时，purge 旧条目不得清新会话的 episode 行。
#[test]
fn purge_reincarnated_keeps_session_error_lines() {
    let t = TempTrash::new("se-rein");
    let key = make_session(&t, "serein", "旧纪元", &["问"]);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    // 键复用：同键新会话在世 + 其 episode 行在账
    let _again = make_session(&t, "serein", "新纪元", &["新问"]);
    put_se_line(&t, &key, "trace-new");

    trash_purge_in(&t.loc, &entry).unwrap();

    assert_eq!(se_line_count(&t), 1, "转世守卫：新会话行幸存");
}

// ---------------------------------------------------------------------------
// BUG-20261219-026/027/028/029：整树臂「存量扁平绑定」会话的平面材料 +
// 回滚保条目 + 滞留树条目恢复
// ---------------------------------------------------------------------------
//
// 存量扁平绑定 = 锚 meta 只带 home id（无类型段），资产树在扁平位
// `agents/{id}/home`，**记录面留在全局平面位**（jsonl/pending/boundary/
// todo/ledger/capture——定形纪律「存量原地」）。整树臂此前只收「树 + 锚
// meta + 写位 log_path」，平面其余材料滞留原位；写位 log_path 在平面残留
// 为空时把存量绑定升格 typed（锚与资产树解绑）。

/// 造「存量扁平绑定」会话：锚 meta 只带 id，扁平位 home 树只装资产
/// （plans/），记录面由调用方按需摆到平面位。返回 (key, home_id)。
fn make_legacy_tree_session(t: &TempTrash, tag: &str, title: &str) -> (String, String) {
    let key = web_key(tag);
    let hid = home_id_hex(tag);
    put_tree_meta(t, &key, title, &hid, None);
    let tree = t.loc.home_tree_path(None, &hid);
    std::fs::create_dir_all(tree.join("plans")).unwrap();
    std::fs::write(tree.join("plans").join("p.md"), "# legacy plan\n").unwrap();
    (key, hid)
}

/// 存量会话的平面记录面四件（boundary/todo/ledger/capture）及其平面位。
struct LegacyFlatRecords {
    boundary: PathBuf,
    todo: PathBuf,
    ledger: PathBuf,
    capture: PathBuf,
}

fn put_legacy_flat_records(t: &TempTrash, key: &str) -> LegacyFlatRecords {
    put_boundary(t, key, "turn_end");
    put_todo(
        t,
        key,
        &[serde_json::json!({"content": "t1", "status": "pending"})],
    );
    put_ledger(t, key);
    put_capture(t, key);
    LegacyFlatRecords {
        boundary: t.loc.boundary_path(key),
        todo: t.loc.todo_path(key),
        ledger: t.loc.ledger_remove_targets(key).swap_remove(0),
        capture: crate::capture_sink::capture_dir_at(t.loc.capture_root(), key),
    }
}

/// 文件或目录树字节合计（清单 bytes 断言基线）。
fn fs_size(p: &std::path::Path) -> u64 {
    if p.is_dir() {
        dir_size_recursive(p)
    } else {
        std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
    }
}

/// BUG-20261219-026 回归：存量扁平绑定会话软删，平面 pending + `.taking`
/// 崩溃残留必须随条目进站。旧实现整树臂不收平面 pending——滞留原点 →
/// pending_sessions 仍列出 → drain「会话已删除」臂在恢复窗口内 take+丢弃
/// → restore 排队丢失（BUG-20261215-010 声称消灭的形态在整树臂存量会话
/// 上复现）。
#[test]
fn tree_legacy_binding_collects_flat_pending_and_restores() {
    let t = TempTrash::new("tree-legacy-pend");
    let (key, hid) = make_legacy_tree_session(&t, "legpend", "存量排队");
    put_msg(&t, &key, "user", "flat q");
    put_pending(&t, &key, "排队一");
    let taking = pending_src(&t, &key).with_extension("taking");
    std::fs::write(&taking, "{\"content\":\"taking 残留\"}\n").unwrap();

    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    assert!(
        ed.join("pending.sidecar").is_file(),
        "BUG-20261219-026：存量扁平绑定的平面 pending 必须随条目进站"
    );
    assert!(
        ed.join("pending.taking").is_file(),
        "BUG-20261219-026：.taking 崩溃残留必须随条目进站"
    );
    assert!(
        !pending_src(&t, &key).exists() && !taking.exists(),
        "原点不得滞留 pending（滞留 = drain 作废窗口）"
    );

    let out = trash_restore_in(&t.loc, &entry, None).expect("恢复");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert!(pending_src(&t, &key).is_file(), "restore 带回 base pending");
    assert!(taking.is_file(), "restore 带回 .taking 残留");
    assert_eq!(read_msgs(&t, &key).len(), 1, "平面 jsonl 回位");
    assert!(
        t.loc
            .home_tree_path(None, &hid)
            .join("plans")
            .join("p.md")
            .is_file(),
        "资产树回扁平位"
    );
    assert!(!ed.exists(), "条目清掉");
}

/// BUG-20261219-028 回归：存量扁平绑定会话软删，平面记录面（boundary /
/// todo / ledger / capture）必须随条目进站、恢复各回各位。旧实现整树臂
/// 把它们留在原位：ledger/boundary 被同键重建的会话继承（平面臂显式
/// 摘除防的形态）、capture（会话内容副本，隐私面）滞留到 capture 族 TTL、
/// todo 无 TTL 只等 purge。
#[test]
fn tree_legacy_binding_collects_flat_records_and_restores() {
    let t = TempTrash::new("tree-legacy-records");
    let (key, hid) = make_legacy_tree_session(&t, "legrec", "存量记录面");
    put_msg(&t, &key, "user", "flat q");
    let flat = put_legacy_flat_records(&t, &key);
    let expected_bytes = fs_size(&t.loc.log_path(&key))
        + fs_size(&t.loc.meta_path(&key))
        + fs_size(&t.loc.home_tree_path(None, &hid))
        + fs_size(&flat.boundary)
        + fs_size(&flat.todo)
        + fs_size(&flat.ledger)
        + fs_size(&flat.capture);

    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    assert!(
        ed.join("boundary.jsonl").is_file(),
        "BUG-20261219-028：平面 boundary 必须随条目进站"
    );
    assert!(ed.join("todo.json").is_file(), "平面 todo 随条目进站");
    assert!(ed.join("ledger.jsonl").is_file(), "平面 ledger 随条目进站");
    assert!(
        ed.join("capture").join("00.summary.json").is_file(),
        "平面 capture 随条目进站"
    );
    assert!(
        !flat.boundary.exists()
            && !flat.todo.exists()
            && !flat.ledger.exists()
            && !flat.capture.exists(),
        "BUG-20261219-028：平面位不得滞留记录面"
    );
    let mf: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(ed.join("trash.json")).unwrap()).unwrap();
    assert_eq!(
        mf["bytes"],
        serde_json::json!(expected_bytes),
        "清单字节合计含平面材料"
    );
    assert_eq!(
        mf["todo"],
        serde_json::json!(true),
        "条目带 todo 副本标记如实"
    );
    assert_eq!(
        mf["message_count"],
        serde_json::json!(1),
        "树内无 chat_log → 计数回落平面 jsonl"
    );

    trash_restore_in(&t.loc, &entry, None).expect("恢复");
    assert!(
        flat.boundary.is_file()
            && flat.todo.is_file()
            && flat.ledger.is_file()
            && flat.capture.join("00.summary.json").is_file(),
        "BUG-20261219-028：平面记录面恢复后各回各位"
    );
    assert_eq!(read_msgs(&t, &key).len(), 1, "平面 jsonl 回位");
    assert!(
        t.loc
            .home_tree_path(None, &hid)
            .join("plans")
            .join("p.md")
            .is_file(),
        "资产树回扁平位"
    );
    assert!(!ed.exists(), "条目清掉");
}

/// BUG-20261219-029 回归（恢复面）：滞留树条目——树在条目、锚 meta 仍在
/// 原键（删除在树搬走后失败且回滚未成 / 崩溃）。旧实现恢复冲突检测把它
/// 当「目标键会话已重建」永久拒绝（只能 purge 丢树）；修复后识别为删除
/// 事务的逆操作续作完成。
#[test]
fn tree_restore_recognizes_stranded_tree_entry() {
    let t = TempTrash::new("tree-stranded");
    let (key, hid) = make_tree_session(&t, "treestranded", "滞留树", Some("project"));
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);
    let before = tree_listing(&tree_src);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    std::fs::rename(ed.join("meta.json"), t.loc.meta_path(&key)).unwrap();

    let out = trash_restore_in(&t.loc, &entry, None).expect("滞留树条目恢复须续作完成");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert_eq!(tree_listing(&tree_src), before, "树回原位");
    assert!(t.loc.meta_path(&key).is_file(), "锚 meta 原样在键");
    assert!(!ed.exists(), "条目清掉");
}

/// BUG-20261219-029 配套：存量扁平绑定的滞留条目（删除前缀做到一半——
/// jsonl + pending 已进站、其余平面材料仍在原位、锚 meta 在键）恢复按
/// 盘面事实续作：条目内有才算期望，各回各位。
#[test]
fn tree_restore_stranded_legacy_entry_resumes_from_disk_facts() {
    let t = TempTrash::new("tree-stranded-legacy");
    let (key, hid) = make_legacy_tree_session(&t, "legstrand", "存量滞留");
    put_msg(&t, &key, "user", "flat q");
    put_pending(&t, &key, "排队一");
    let flat = put_legacy_flat_records(&t, &key);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    std::fs::rename(ed.join("meta.json"), t.loc.meta_path(&key)).unwrap();
    for (name, origin) in [
        ("boundary.jsonl", &flat.boundary),
        ("todo.json", &flat.todo),
        ("ledger.jsonl", &flat.ledger),
        ("capture", &flat.capture),
    ] {
        let src = ed.join(name);
        if src.exists() {
            std::fs::rename(&src, origin).unwrap();
        }
    }

    let out = trash_restore_in(&t.loc, &entry, None).expect("存量滞留条目恢复");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert!(
        flat.boundary.is_file()
            && flat.todo.is_file()
            && flat.ledger.is_file()
            && flat.capture.join("00.summary.json").is_file(),
        "未进站的平面材料原样在位"
    );
    assert!(
        t.loc.log_path(&key).is_file() && pending_src(&t, &key).is_file(),
        "已进站的 jsonl + pending 回位"
    );
    assert!(
        t.loc
            .home_tree_path(None, &hid)
            .join("plans")
            .join("p.md")
            .is_file(),
        "资产树回扁平位"
    );
    assert!(t.loc.meta_path(&key).is_file(), "锚 meta 原样在键");
    assert!(!ed.exists(), "条目清掉");
}

/// BUG-20261219-028 兜底臂：修复前入站的存量整树条目（平面材料滞留原
/// 位）——purge = 硬删归零，滞留的平面材料一并清。
#[test]
fn purge_cascades_stranded_flat_materials_of_legacy_tree_entry() {
    let t = TempTrash::new("tree-legacy-purge");
    let (key, _hid) = make_legacy_tree_session(&t, "legpurge", "存量清除");
    put_msg(&t, &key, "user", "flat q");
    put_pending(&t, &key, "排队一");
    let taking = pending_src(&t, &key).with_extension("taking");
    std::fs::write(&taking, "{}\n").unwrap();
    let flat = put_legacy_flat_records(&t, &key);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    // 修复前入站的条目形态：平面材料滞留原位（条目只含树 + meta + jsonl）。
    for (name, origin) in [
        ("pending.sidecar", pending_src(&t, &key)),
        ("pending.taking", taking.clone()),
        ("boundary.jsonl", flat.boundary.clone()),
        ("todo.json", flat.todo.clone()),
        ("ledger.jsonl", flat.ledger.clone()),
        ("capture", flat.capture.clone()),
    ] {
        let src = ed.join(name);
        if src.exists() {
            std::fs::rename(&src, &origin).unwrap();
        }
    }

    trash_purge_in(&t.loc, &entry).expect("purge");
    assert!(!ed.exists(), "条目清掉");
    assert!(
        !pending_src(&t, &key).exists() && !taking.exists(),
        "BUG-20261219-028：滞留的 pending(+残留) 随 purge 清"
    );
    assert!(
        !flat.boundary.exists()
            && !flat.todo.exists()
            && !flat.ledger.exists()
            && !flat.capture.exists(),
        "BUG-20261219-028：滞留的平面记录面随 purge 清"
    );
}

/// BUG-20261219-029 回归（删除面，Windows 形态）：③ meta 搬移失败且树
/// 回滚不成（原位类型段被占）——旧实现记一条 error 日志后照样
/// `remove_dir_all(entry)`，滞留的 home 树被销毁（日志却声称「恢复可
/// 重试」）。修复后回滚未成 = 条目保留（树在条目内）、Err 点名条目；
/// 解障后恢复走滞留续作把树送回原位。
#[cfg(windows)]
#[test]
fn tree_rollback_failure_keeps_entry_with_tree_for_restore() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = TempTrash::new("tree-rb-fail");
    let (key, hid) = make_tree_session(&t, "treerbfail", "回滚失败", Some("project"));
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);
    let type_dir = tree_src.parent().unwrap().parent().unwrap().to_path_buf();
    let before = tree_listing(&tree_src);
    // meta 持久句柄锁：③ rename 穿满重试窗口必败（≥500ms）。
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(t.loc.meta_path(&key))
        .unwrap();
    // 看守线程：树进条目（②）且类型段壳摘除后，在原位落一个普通文件 →
    // 树回滚（父目录重建 + rename）必败。
    let probe_root = t.loc.trash_root().to_path_buf();
    let blocker_dir = type_dir.clone();
    let watcher = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let entry = loop {
            let hit = std::fs::read_dir(&probe_root).ok().and_then(|rd| {
                rd.flatten()
                    .find(|e| e.path().join("home").is_dir())
                    .map(|e| e.path())
            });
            if let Some(e) = hit {
                break e;
            }
            assert!(std::time::Instant::now() < deadline, "树未进条目");
            std::thread::sleep(Duration::from_millis(1));
        };
        while blocker_dir.exists() {
            assert!(std::time::Instant::now() < deadline, "类型段壳未摘除");
            std::thread::sleep(Duration::from_millis(1));
        }
        std::fs::write(&blocker_dir, "block").unwrap();
        entry
    });

    let err = trash_chat_log_in(&t.loc, &key, "single").unwrap_err();
    let entry_path = watcher.join().unwrap();
    let entry_name = entry_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    drop(lock);
    assert!(
        err.contains(&entry_name),
        "Err 须点名滞留条目（可在回收站恢复）: {err}"
    );
    assert!(
        entry_path.join("home").join("plans").join("p.md").is_file(),
        "BUG-20261219-029：回滚未成时条目必须保留（树在条目内）: {err}"
    );
    assert!(t.loc.meta_path(&key).is_file(), "锚 meta 仍在原键");

    // 解障后恢复：滞留树条目续作完成，树回原位。
    std::fs::remove_file(&type_dir).unwrap();
    let out = trash_restore_in(&t.loc, &entry_name, None).expect("滞留条目恢复");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert_eq!(tree_listing(&tree_src), before, "树回原位");
    assert!(!entry_path.exists(), "条目清掉");
}

// ---------------------------------------------------------------------------
// BUG-20261219-030：平面侧车四族的删除级联
// ---------------------------------------------------------------------------

/// 平面侧车四族的全局平面位（注入目录公式，与生产闭包同形：iqueue/
/// notices 在 session_logs、wip 在 `{workspace}/logs/wip`、replay 在
/// boundary 目录）。
struct FlatSidecars {
    iqueue: PathBuf,
    notices: PathBuf,
    wip: PathBuf,
    replay: PathBuf,
}

/// 侧车崩溃残留位（追加后缀不换扩展——与 `mirror_take_raw` /
/// `mirror_write` 同公式；sanitize 保留点号，`with_extension` 会截错名）。
fn with_suffix(path: &std::path::Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn put_flat_sidecars(t: &TempTrash, key: &str) -> FlatSidecars {
    let safe = nemesis_utils::sanitize::sanitize_path_segment(key);
    let sc = FlatSidecars {
        iqueue: t.root.join("session_logs").join(format!("{safe}.iqueue")),
        notices: t.root.join("session_logs").join(format!("{safe}.notices")),
        wip: t
            .root
            .join("logs")
            .join("wip")
            .join(format!("{safe}.jsonl")),
        replay: t.root.join("boundary").join(format!("{safe}.replay.jsonl")),
    };
    for (p, body) in [
        (&sc.iqueue, "{\"content\":\"queued instruction\"}\n"),
        (&sc.notices, "{\"content\":\"notice\"}\n"),
        (
            &sc.wip,
            "{\"t\":\"tool_start\",\"ts\":1,\"call_id\":\"c1\",\"tool\":\"write_file\",\"args\":\"{}\"}\n",
        ),
        (&sc.replay, "{\"kind\":\"request_projection\"}\n"),
    ] {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, body).unwrap();
    }
    sc
}

/// 仍在场的族名（断言面：空 = 四族平面位全清）。
fn sidecars_present(sc: &FlatSidecars) -> Vec<&'static str> {
    [
        ("iqueue", &sc.iqueue),
        ("notices", &sc.notices),
        ("wip", &sc.wip),
        ("replay", &sc.replay),
    ]
    .into_iter()
    .filter(|(_, p)| p.exists())
    .map(|(name, _)| name)
    .collect()
}

/// A3 两族的镜像 + 崩溃残留共六位是否全清。
fn a3_positions_clear(sc: &FlatSidecars) -> bool {
    [
        sc.iqueue.clone(),
        with_suffix(&sc.iqueue, ".taking"),
        with_suffix(&sc.iqueue, ".mirror.tmp"),
        sc.notices.clone(),
        with_suffix(&sc.notices, ".taking"),
        with_suffix(&sc.notices, ".mirror.tmp"),
    ]
    .into_iter()
    .all(|p| !p.exists())
}

/// BUG-20261219-030 回归（平面形态软删）：四族平面侧车不得滞留原位。
/// 旧实现级联面只到 ledger/capture——iqueue/notices 等 sweeper tick（≤10s
/// 窗口内同键新会话 hydrate 继承前任排队），wip/replay 无任何清扫臂
/// 永久滞留（同键新会话读到前任「中断现场」被要求续做前任未完成的
/// 工作；残留还把新会话钉死在全局平面档）。A3 两族无投递承诺、不随
/// 恢复回带（R6188 口径）；wip/replay 属记录面，随条目进站、恢复回带。
#[test]
fn trash_cascades_flat_sidecars() {
    let t = TempTrash::new("flat-sidecars");
    let key = make_session(&t, "scflat", "侧车级联", &["q1"]);
    let sc = put_flat_sidecars(&t, &key);
    for p in [
        with_suffix(&sc.iqueue, ".taking"),
        with_suffix(&sc.iqueue, ".mirror.tmp"),
        with_suffix(&sc.notices, ".taking"),
        with_suffix(&sc.notices, ".mirror.tmp"),
    ] {
        std::fs::write(&p, "{}\n").unwrap();
    }
    let wip_body = std::fs::read_to_string(&sc.wip).unwrap();
    let replay_body = std::fs::read_to_string(&sc.replay).unwrap();

    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    assert!(
        sidecars_present(&sc).is_empty(),
        "BUG-20261219-030：四族平面侧车不得滞留原位: {:?}",
        sidecars_present(&sc)
    );
    assert!(
        a3_positions_clear(&sc),
        "BUG-20261219-030：A3 两族镜像与崩溃残留即时作废"
    );
    assert!(!ed.join("iqueue").exists() && !ed.join("notices").exists());
    assert_eq!(
        std::fs::read_to_string(ed.join("wip.jsonl")).unwrap(),
        wip_body,
        "wip 中断现场随条目进站"
    );
    assert_eq!(
        std::fs::read_to_string(ed.join("replay.jsonl")).unwrap(),
        replay_body,
        "replay 台账随条目进站"
    );

    let out = trash_restore_in(&t.loc, &entry, None).expect("恢复");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert_eq!(read_msgs(&t, &key).len(), 1, "消息完整");
    assert!(
        sc.wip.is_file() && sc.replay.is_file(),
        "BUG-20261219-030：wip/replay 恢复后回带原位"
    );
    assert!(
        std::fs::read_to_string(&sc.wip).unwrap() == wip_body
            && std::fs::read_to_string(&sc.replay).unwrap() == replay_body,
        "回带内容逐字节一致"
    );
    assert!(a3_positions_clear(&sc), "A3 两族不随恢复复活");
    assert!(!ed.exists(), "条目清掉");
}

/// BUG-20261219-030 配套（整树臂·存量扁平绑定）：记录面留全局平面位的
/// 存量会话，wip/replay 同属平面记录面——随条目进站、恢复各回各位
/// （与 typed 会话树内 wip/replay 随树走对齐）；A3 两族同平面形态即时
/// 作废。
#[test]
fn tree_legacy_binding_carries_flat_wip_and_replay_and_restores() {
    let t = TempTrash::new("tree-legacy-sidecars");
    let (key, hid) = make_legacy_tree_session(&t, "legsc", "存量侧车");
    put_msg(&t, &key, "user", "flat q");
    let sc = put_flat_sidecars(&t, &key);
    std::fs::write(with_suffix(&sc.iqueue, ".taking"), "{}\n").unwrap();
    let wip_body = std::fs::read_to_string(&sc.wip).unwrap();

    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    assert!(
        sidecars_present(&sc).is_empty(),
        "BUG-20261219-030：平面侧车不得滞留原位: {:?}",
        sidecars_present(&sc)
    );
    assert!(
        a3_positions_clear(&sc),
        "BUG-20261219-030：A3 两族镜像与崩溃残留即时作废"
    );
    assert!(
        ed.join("wip.jsonl").is_file() && ed.join("replay.jsonl").is_file(),
        "wip/replay 随条目进站"
    );

    let out = trash_restore_in(&t.loc, &entry, None).expect("恢复");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert!(
        sc.wip.is_file() && sc.replay.is_file(),
        "BUG-20261219-030：wip/replay 恢复后各回各位"
    );
    assert_eq!(std::fs::read_to_string(&sc.wip).unwrap(), wip_body);
    assert!(a3_positions_clear(&sc), "A3 两族不随恢复复活");
    assert_eq!(read_msgs(&t, &key).len(), 1, "平面 jsonl 回位");
    assert!(
        t.loc
            .home_tree_path(None, &hid)
            .join("plans")
            .join("p.md")
            .is_file(),
        "资产树回扁平位"
    );
    assert!(!ed.exists(), "条目清掉");
}

/// BUG-20261219-030 边界锁（typed 整树臂）：typed 会话的四族侧车在树内
/// 随整树进站、恢复随树回位（既有行为，不另搬）；平面位不属 typed
/// 会话——同键平面位的外来残留软删不动、恢复不动。
#[test]
fn tree_typed_trash_carries_tree_sidecars_leaves_flat_residue() {
    use crate::chat_log::home_files;
    let t = TempTrash::new("tree-typed-sidecars");
    let (key, hid) = make_tree_session(&t, "typedsc", "typed 侧车", Some("project"));
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);
    for name in [
        home_files::IQUEUE,
        home_files::NOTICES,
        home_files::WIP,
        home_files::REPLAY,
    ] {
        std::fs::write(tree_src.join(name), format!("{{\"name\":\"{name}\"}}\n")).unwrap();
    }
    let before = tree_listing(&tree_src);
    // 同键平面位的外来残留（存量残留 / 漏网），typed 臂不认领。
    let sc = put_flat_sidecars(&t, &key);

    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    assert_eq!(
        tree_listing(&ed.join(ENTRY_TREE_SEGMENT)),
        before,
        "四族树内侧车随整树进站"
    );
    assert_eq!(
        sidecars_present(&sc).len(),
        4,
        "typed 臂不认领平面位外来残留"
    );

    let out = trash_restore_in(&t.loc, &entry, None).expect("恢复");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert_eq!(tree_listing(&tree_src), before, "树内侧车随树回位");
    assert_eq!(sidecars_present(&sc).len(), 4, "平面位外来残留原样");
    assert!(!ed.exists(), "条目清掉");
}

/// BUG-20261219-030 兜底臂（平面形态条目）：修复前软删的条目——四族侧车
/// 滞留原位，purge = 硬删归零，一并清；转世守卫（键被新会话复用）不清
/// 新会话的侧车。
#[test]
fn purge_cascades_stranded_flat_sidecars_unless_reincarnated() {
    let t = TempTrash::new("purge-sidecars");
    let key = make_session(&t, "pgsc", "清除侧车", &["q1"]);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    // 修复前入站的条目形态：侧车滞留原位。
    let sc = put_flat_sidecars(&t, &key);
    std::fs::write(with_suffix(&sc.iqueue, ".taking"), "{}\n").unwrap();
    std::fs::write(with_suffix(&sc.notices, ".mirror.tmp"), "{}\n").unwrap();

    trash_purge_in(&t.loc, &entry).expect("purge");
    assert!(!t.entry_dir(&entry).exists(), "条目清掉");
    assert!(
        sidecars_present(&sc).is_empty(),
        "BUG-20261219-030：滞留的四族侧车随 purge 清: {:?}",
        sidecars_present(&sc)
    );
    assert!(
        a3_positions_clear(&sc),
        "BUG-20261219-030：A3 崩溃残留随 purge 清"
    );

    // 转世守卫：键被新会话复用，purge 旧条目不得清新会话的侧车。
    let key2 = make_session(&t, "pgrein", "转世侧车", &["q1"]);
    let entry2 = trash_chat_log_in(&t.loc, &key2, "single").unwrap().unwrap();
    let _again = make_session(&t, "pgrein", "新纪元", &["新问"]);
    let sc2 = put_flat_sidecars(&t, &key2);

    trash_purge_in(&t.loc, &entry2).expect("purge");
    assert_eq!(
        sidecars_present(&sc2).len(),
        4,
        "转世守卫：新会话的四族侧车幸存"
    );
}

/// BUG-20261219-030 兜底臂（存量扁平绑定的整树条目）：同平面条目——
/// 修复前入站的条目四族侧车滞留原位，purge 一并清。
#[test]
fn purge_cascades_stranded_flat_sidecars_of_legacy_tree_entry() {
    let t = TempTrash::new("tree-legacy-purge-sc");
    let (key, _hid) = make_legacy_tree_session(&t, "legpgsc", "存量清除侧车");
    put_msg(&t, &key, "user", "flat q");
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    // 修复前入站的条目形态：侧车滞留原位（条目只含树 + meta + jsonl——
    // 侧车在入站之后才落到原位，模拟旧实现不认领的盘面）。
    let sc = put_flat_sidecars(&t, &key);

    trash_purge_in(&t.loc, &entry).expect("purge");
    assert!(
        sidecars_present(&sc).is_empty(),
        "BUG-20261219-030：滞留的四族侧车随 purge 清: {:?}",
        sidecars_present(&sc)
    );
    assert!(
        a3_positions_clear(&sc),
        "BUG-20261219-030：A3 两族随 purge 作废"
    );
}

/// BUG-20261219-028 转世守卫：键被新会话复用时，purge 存量整树条目不得
/// 清新会话的平面材料。
#[test]
fn purge_reincarnated_keeps_legacy_flat_materials() {
    let t = TempTrash::new("tree-legacy-purge-rein");
    let (key, _hid) = make_legacy_tree_session(&t, "legpgrein", "存量转世");
    put_msg(&t, &key, "user", "flat q");
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    // 键复用：同键新会话在世 + 其平面材料在位。
    let _again = make_session(&t, "legpgrein", "新纪元", &["新问"]);
    let flat = put_legacy_flat_records(&t, &key);
    put_pending(&t, &key, "新会话排队");

    trash_purge_in(&t.loc, &entry).expect("purge");

    assert!(
        pending_src(&t, &key).is_file(),
        "转世守卫：新会话 pending 幸存"
    );
    assert!(
        flat.boundary.is_file()
            && flat.todo.is_file()
            && flat.ledger.is_file()
            && flat.capture.join("00.summary.json").is_file(),
        "转世守卫：新会话平面材料幸存"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261219-029：删除面滞留条目续作与两侧并存守卫（便携形态）
// ---------------------------------------------------------------------------

/// 造滞留树条目（删除在树搬走后失败且回滚未成 / 崩溃的盘面形态）：条目
/// 带清单（tree:true + 三元组）+ 树在条目内；锚 meta 仍在原键。返回条目名。
fn plant_stranded_tree_entry(
    t: &TempTrash,
    key: &str,
    hid: &str,
    home_type: Option<&str>,
    deleted_at_ms: u64,
) -> String {
    let name = entry_dir_name(key, deleted_at_ms);
    let entry = create_entry_dir(&t.loc, &name).unwrap();
    write_manifest(
        &entry,
        &TrashManifest {
            original_session_key: key.to_string(),
            display_id: display_id_of(key),
            title: None,
            deleted_at_ms,
            message_count: 0,
            bytes: 0,
            source: "single".to_string(),
            todo: false,
            tree: true,
            home_id: Some(hid.to_string()),
            home_type: home_type.map(str::to_string),
        },
    )
    .unwrap();
    move_dir_retry(
        &t.loc.home_tree_path(home_type, hid),
        &entry.join(ENTRY_TREE_SEGMENT),
    )
    .unwrap();
    name
}

/// BUG-20261219-029 原语锁：回滚按登记逆序；回滚未成的项点名上浮（滞留
/// 材料是用户数据——调用方据此保留条目），回滚成功的项不出现。
#[test]
fn rollback_moves_reverse_order_reports_stuck_item() {
    let t = TempTrash::new("rollback-order");
    let (key, hid) = make_tree_session(&t, "rborder", "回滚逆序", Some("project"));
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);
    let before = tree_listing(&tree_src);
    let entry = t.entry_dir(&entry_dir_name(&key, 1));
    std::fs::create_dir_all(entry.join(ENTRY_TREE_SEGMENT)).unwrap();
    // 模拟已搬：树 + jsonl 都已在条目内。
    let jsonl_origin = t.loc.flat_positions(&key).log;
    move_dir_retry(&tree_src, &entry.join(ENTRY_TREE_SEGMENT)).unwrap();
    std::fs::create_dir_all(jsonl_origin.parent().unwrap()).unwrap();
    std::fs::write(&jsonl_origin, "{}\n").unwrap();
    move_file_retry(&jsonl_origin, &entry.join("chat.jsonl")).unwrap();
    // 原位类型段壳落普通文件 → 树回滚（父目录重建 + rename）必败。
    let type_dir = tree_src.parent().unwrap().parent().unwrap().to_path_buf();
    std::fs::remove_dir(tree_src.parent().unwrap()).unwrap();
    std::fs::remove_dir(&type_dir).unwrap();
    std::fs::write(&type_dir, "block").unwrap();

    let stuck = rollback_moves(&[
        (entry.join("chat.jsonl"), jsonl_origin.clone(), false),
        (entry.join(ENTRY_TREE_SEGMENT), tree_src.clone(), true),
    ]);

    assert_eq!(stuck.len(), 1, "仅树回滚失败项上浮: {stuck:?}");
    assert!(
        stuck[0].contains(ENTRY_TREE_SEGMENT) && stuck[0].contains("重试耗尽"),
        "滞留项点名现位置与根因: {:?}",
        stuck[0]
    );
    assert!(
        jsonl_origin.is_file() && !entry.join("chat.jsonl").exists(),
        "逆序在后项（jsonl）照常回滚"
    );
    assert_eq!(
        tree_listing(&entry.join(ENTRY_TREE_SEGMENT)),
        before,
        "回滚未成的树滞留条目内（用户数据不丢）"
    );
}

/// BUG-20261219-029 回归（删除面，便携形态）：上次删除中途滞留的条目
/// ——重试删除续作**同一事务**：不另开条目、删除时刻沿用滞留条目、
/// 上次遗留的恢复标记作废，meta 最后进站；旧实现在滞留条目之外另开新
/// 条目（同键两份材料分居两 entry）。
#[test]
fn tree_delete_retry_resumes_stranded_entry_in_place() {
    let t = TempTrash::new("tree-retry-resume");
    let (key, hid) = make_tree_session(&t, "treeresume", "续作删除", Some("project"));
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);
    let before = tree_listing(&tree_src);
    let entry = plant_stranded_tree_entry(&t, &key, &hid, Some("project"), 1_700_000_000_000);
    let ed = t.entry_dir(&entry);
    std::fs::write(ed.join(RESTORE_MARKER_FILE), "{\"target_key\":\"x\"}").unwrap();

    let out = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    assert_eq!(out, entry, "BUG-20261219-029：续作同一滞留条目，不另开条目");
    let entries = std::fs::read_dir(t.loc.trash_root())
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_dir())
        .count();
    assert_eq!(entries, 1, "同键只有一份条目");
    let mf: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(ed.join("trash.json")).unwrap()).unwrap();
    assert_eq!(
        mf["deleted_at_ms"],
        serde_json::json!(1_700_000_000_000u64),
        "删除时刻沿用滞留条目"
    );
    assert!(ed.join("meta.json").is_file(), "锚 meta 最后进站");
    assert!(
        !ed.join(RESTORE_MARKER_FILE).exists(),
        "上次遗留的恢复标记作废"
    );
    assert_eq!(
        tree_listing(&ed.join(ENTRY_TREE_SEGMENT)),
        before,
        "树在条目内完好"
    );

    // 恢复往返。
    let r = trash_restore_in(&t.loc, &entry, None).expect("恢复");
    assert_eq!(r["restored"], serde_json::json!(key));
    assert_eq!(tree_listing(&tree_src), before, "树回原位");
    assert!(!ed.exists(), "条目清掉");
}

/// BUG-20261220-012 回归（删除面，Windows 形态）：滞留条目内遗留的恢复
/// 标记作废不了（被持久句柄锁卡死）——续作诚实拒绝、材料不动。旧实现吞掉
/// 删除失败照常续作：标记滞留在已完成条目内，后续恢复把它当「自己的
/// 半成品」跳过冲突检测。解锁后重试收敛。
#[cfg(windows)]
#[test]
fn tree_delete_resume_refuses_when_stale_marker_undeletable() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = TempTrash::new("tree-retry-marker-locked");
    let (key, hid) = make_tree_session(&t, "treemarker", "标记锁", Some("project"));
    let entry = plant_stranded_tree_entry(&t, &key, &hid, Some("project"), 1_700_000_000_000);
    let ed = t.entry_dir(&entry);
    std::fs::write(ed.join(RESTORE_MARKER_FILE), "{\"target_key\":\"x\"}").unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // 拒 WRITE|DELETE → 删除穿满重试窗口必败
        .open(ed.join(RESTORE_MARKER_FILE))
        .unwrap();

    let err = trash_chat_log_in(&t.loc, &key, "single").unwrap_err();
    drop(lock);
    assert!(
        err.contains("恢复标记"),
        "作废不了 = 不续作，点名恢复标记: {err}"
    );
    assert!(
        ed.join(RESTORE_MARKER_FILE).is_file() && ed.join("trash.json").is_file(),
        "条目原样（标记仍在）"
    );
    assert!(!ed.join("meta.json").exists(), "续作未开始：锚 meta 未进站");
    assert!(t.loc.meta_path(&key).is_file(), "锚 meta 原样在键");
    let entries = std::fs::read_dir(t.loc.trash_root())
        .unwrap()
        .flatten()
        .filter(|e| e.path().is_dir())
        .count();
    assert_eq!(entries, 1, "拒绝不另开条目");

    let out = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    assert_eq!(out, entry, "解锁后续作同一滞留条目");
    assert!(!ed.join(RESTORE_MARKER_FILE).exists(), "恢复标记作废");
    assert!(ed.join("meta.json").is_file(), "锚 meta 最后进站");
    let r = trash_restore_in(&t.loc, &entry, None).expect("恢复");
    assert_eq!(r["restored"], serde_json::json!(key));
    assert!(!ed.exists(), "条目清掉");
}

/// BUG-20261219-029 回归（删除面）：滞留期间原位有新写入（两侧并存）——
/// 重试删除诚实拒绝不覆盖；条目、原位新数据、锚 meta 全部原样。
#[test]
fn tree_delete_retry_refuses_when_origin_rewritten() {
    let t = TempTrash::new("tree-retry-diverged");
    let (key, hid) = make_tree_session(&t, "treediv", "分歧拒绝", Some("project"));
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);
    let entry = plant_stranded_tree_entry(&t, &key, &hid, Some("project"), 1_700_000_000_000);
    let ed = t.entry_dir(&entry);
    // 滞留期间原位重建了树（会话仍在原键——锚未摘，新 turn 写入）。
    std::fs::create_dir_all(tree_src.join("plans")).unwrap();
    std::fs::write(tree_src.join("plans").join("new.md"), "# new\n").unwrap();

    let err = trash_chat_log_in(&t.loc, &key, "single").unwrap_err();
    assert!(
        err.contains("两侧并存") && err.contains("恢复"),
        "拒绝文案点名原因与出路: {err}"
    );
    assert!(
        ed.join(ENTRY_TREE_SEGMENT)
            .join("plans")
            .join("p.md")
            .is_file(),
        "条目内材料原样"
    );
    assert!(
        tree_src.join("plans").join("new.md").is_file(),
        "原位新写入原样"
    );
    assert!(t.loc.meta_path(&key).is_file(), "锚 meta 原样在键");
}

/// BUG-20261219-029 回归（恢复面守卫）：滞留条目——①锚留在原键，改名
/// 恢复 = 锚与材料分键，诚实拒绝；②滞留期间原位有新写入（两侧并存）
/// 无法自动合并，诚实拒绝不覆盖；两臂拒绝都不移动任何材料、条目保留。
#[test]
fn tree_restore_stranded_entry_refuses_rename_and_divergence() {
    let t = TempTrash::new("tree-stranded-guards");
    let (key, hid) = make_tree_session(&t, "treestrguard", "滞留守卫", Some("project"));
    let tree_src = t.loc.home_tree_path(Some("project"), &hid);
    let entry = plant_stranded_tree_entry(&t, &key, &hid, Some("project"), 1_700_000_000_000);
    let ed = t.entry_dir(&entry);
    let before = tree_listing(&ed.join(ENTRY_TREE_SEGMENT));

    let err = trash_restore_in(&t.loc, &entry, Some("stranded-elsewhere")).unwrap_err();
    assert!(err.contains("改名"), "①改名恢复拒绝: {err}");

    std::fs::create_dir_all(tree_src.join("plans")).unwrap();
    std::fs::write(tree_src.join("plans").join("new.md"), "# new\n").unwrap();
    let err = trash_restore_in(&t.loc, &entry, None).unwrap_err();
    assert!(err.contains("新写入"), "②两侧并存拒绝: {err}");
    assert!(err.contains(ENTRY_TREE_SEGMENT), "点名并存的材料: {err}");

    assert_eq!(
        tree_listing(&ed.join(ENTRY_TREE_SEGMENT)),
        before,
        "条目内材料原样"
    );
    assert!(
        tree_src.join("plans").join("new.md").is_file(),
        "原位新写入原样"
    );
    assert!(t.loc.meta_path(&key).is_file(), "锚 meta 原样在键");
    assert!(ed.exists(), "条目保留");
}

// BUG-20261220-012：平面形态软删事务的失败收口（回滚 / 滞留续作 / 滞留
// 条目恢复）。子模块复用本文件的夹具。
mod flat_txn_tests;

// BUG-20261220-013：恢复续作不得覆盖上次恢复失败之后目标键的新写入。
mod restore_resume_tests;
