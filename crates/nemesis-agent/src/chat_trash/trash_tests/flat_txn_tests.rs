//! BUG-20261220-012：平面形态软删事务的失败收口——回滚 / 滞留续作 /
//! 滞留条目恢复。夹具与助手复用 [`super`]（trash_tests）。

use super::*;

/// 平面臂全套在场材料（断言面：事务失败后逐一仍在原位 / 成功后逐一在条目）。
const FLAT_SET_ALL: [&str; 7] = [
    "chat.jsonl",
    "boundary.jsonl",
    "meta.json",
    "todo.json",
    "pending.sidecar",
    "wip.jsonl",
    "replay.jsonl",
];

/// 删除成功后条目内的完整文件集（含清单；字典序；原位 `todo.jsonl` 进站
/// 名为 `todo.json`）。
const COMPLETE_ENTRY_FILES: [&str; 8] = [
    "boundary.jsonl",
    "chat.jsonl",
    "meta.json",
    "pending.sidecar",
    "replay.jsonl",
    "todo.json",
    "trash.json",
    "wip.jsonl",
];

struct FlatSet {
    key: String,
    boundary: PathBuf,
    meta: PathBuf,
    todo: PathBuf,
    pending: PathBuf,
    wip: PathBuf,
    replay: PathBuf,
}

impl FlatSet {
    fn origin_path(&self, t: &TempTrash, name: &str) -> PathBuf {
        match name {
            "chat.jsonl" => t.loc.log_path(&self.key),
            "boundary.jsonl" => self.boundary.clone(),
            "meta.json" => self.meta.clone(),
            "todo.json" => self.todo.clone(),
            "pending.sidecar" => self.pending.clone(),
            "wip.jsonl" => self.wip.clone(),
            "replay.jsonl" => self.replay.clone(),
            _ => panic!("未知材料名 {name}"),
        }
    }

    /// 仍在原位的材料名（按 [`FLAT_SET_ALL`] 顺序）。
    fn at_origin(&self, t: &TempTrash) -> Vec<&'static str> {
        FLAT_SET_ALL
            .iter()
            .copied()
            .filter(|n| self.origin_path(t, n).is_file())
            .collect()
    }
}

fn put_flat_set(t: &TempTrash, tag: &str, title: &str) -> FlatSet {
    let key = make_session(t, tag, title, &["问1", "答1"]);
    put_boundary(t, &key, "turn_end");
    put_todo(
        t,
        &key,
        &[serde_json::json!({"content": "待办一", "status": "pending"})],
    );
    put_pending(t, &key, "排队一");
    let sc = put_flat_sidecars(t, &key);
    FlatSet {
        boundary: t.loc.boundary_path(&key),
        meta: t.loc.meta_path(&key),
        todo: t.loc.todo_path(&key),
        pending: pending_src(t, &key),
        wip: sc.wip,
        replay: sc.replay,
        key,
    }
}

fn assert_all_at_origin(t: &TempTrash, s: &FlatSet, ctx: &str) {
    let at = s.at_origin(t);
    assert_eq!(
        at, FLAT_SET_ALL,
        "{ctx}：七件材料须全部在原位（实际 {:?}）",
        at
    );
}

fn assert_origin_clean(t: &TempTrash, s: &FlatSet, ctx: &str) {
    let left = s.at_origin(t);
    assert!(left.is_empty(), "{ctx}：原位须清空，仍剩 {left:?}");
}

fn trash_dirs_in(root: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(root)
        .map(|rd| {
            rd.flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn trash_dirs(t: &TempTrash) -> Vec<PathBuf> {
    trash_dirs_in(t.loc.trash_root())
}

/// 断言回收站已无条目（短轮询：Windows 删除挂起幻影——RemoveDirectory 已
/// 成功但名字仍可枚举一瞬）。
// 唯一调用者在下方 #[cfg(windows)] 测试（BUG-20261220-012 回归锁）；Linux
// face 不编译该测试，helper 本体须同门，否则 dead_code 炸 clippy -D
// warnings（BUG-20261222-013）。
#[cfg(windows)]
fn wait_trash_dirs_gone(t: &TempTrash, ctx: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = trash_dirs(t);
        if left.is_empty() {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{ctx}：回收站条目未清除，仍剩 {left:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn entry_files(t: &TempTrash, entry: &str) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(t.entry_dir(entry))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// 盘面种植「滞留条目」：`moved` 各件已在条目内、对话主体仍在原键、无清单
/// （旧实现失败遗留 / 回滚未成 / 进程崩溃同形态）。
fn plant_flat_stranded(t: &TempTrash, s: &FlatSet, ms: u64, moved: &[&str]) -> String {
    let name = entry_dir_name(&s.key, ms);
    let entry = create_entry_dir(&t.loc, &name).unwrap();
    for n in moved {
        let src = s.origin_path(t, n);
        assert!(src.is_file(), "前置：{n} 须在原位");
        move_file_retry(&src, &entry.join(n)).unwrap();
    }
    entry
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap()
        .to_string()
}

fn assert_complete_entry(t: &TempTrash, s: &FlatSet, entry: &str, ctx: &str) {
    assert_eq!(
        entry_files(t, entry),
        COMPLETE_ENTRY_FILES,
        "{ctx}：条目 = 七件材料 + 清单"
    );
    assert_origin_clean(t, s, ctx);
    assert_eq!(trash_dirs(t).len(), 1, "{ctx}：同键只有一份条目");
}

/// 回归（删除面，Windows 形态）：对话主体搬移失败（jsonl 被持久句柄锁
/// 卡死）——旧实现先行移入条目的次要件不回滚、条目无清单：会话被摘走
/// meta/boundary/todo/pending/wip/replay 而报错（会话看似还在）。修复后
/// 已搬次要件全部回滚回原位、本次新建的条目清除；解锁后重试收敛为单份
/// 完整条目，恢复往返完整。
#[cfg(windows)]
#[test]
fn flat_delete_jsonl_locked_rolls_back_all_materials() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = TempTrash::new("flat-txn-jsonl-locked");
    let s = put_flat_set(&t, "jsonllock", "主体锁会话");
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // 拒 WRITE|DELETE → rename 穿满重试窗口必败
        .open(t.loc.log_path(&s.key))
        .unwrap();

    let err = trash_chat_log_in(&t.loc, &s.key, "single").unwrap_err();
    drop(lock);
    assert_all_at_origin(&t, &s, &format!("次要件须全部回滚到位 err={err}"));
    wait_trash_dirs_gone(
        &t,
        "BUG-20261220-012：回滚成功 = 本次新建的条目清除（不得留无清单孤儿）",
    );
    assert!(
        err.contains("已回滚") && !err.contains("回滚未成"),
        "错误文案说明已回滚可重试: {err}"
    );

    let entry = trash_chat_log_in(&t.loc, &s.key, "single")
        .unwrap()
        .unwrap();
    assert_complete_entry(&t, &s, &entry, "解锁后重试");
    let out = trash_restore_in(&t.loc, &entry, None).unwrap();
    assert_eq!(out["restored"], serde_json::json!(s.key));
    assert_all_at_origin(&t, &s, "恢复后");
    assert_eq!(read_msgs(&t, &s.key).len(), 2, "消息完整");
    assert!(trash_dirs(&t).is_empty(), "恢复后条目清掉");
}

/// 回归（删除面，Windows 形态）：meta 搬移失败且回滚未成（滞留窗口内
/// 原位 boundary 被新写入占位）——条目保留、Err 点名条目与未覆盖原因；
/// 原位新写入不被回滚覆盖。两侧并存：重试删除 / 滞留条目恢复都诚实拒绝
/// 不移动材料；用户清空原位新写入后滞留条目恢复 = 删除事务的逆操作。
#[cfg(windows)]
#[test]
fn flat_delete_rollback_stuck_keeps_entry_for_resume_and_restore() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = TempTrash::new("flat-txn-stuck");
    let s = put_flat_set(&t, "stuck", "回滚卡死会话");
    let meta_lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(&s.meta)
        .unwrap();
    // 看守线程：boundary 进条目后，在原位落新写入并持句柄（拒 DELETE）。
    let probe_root = t.loc.trash_root().to_path_buf();
    let boundary_origin = s.boundary.clone();
    let origin_in_watcher = boundary_origin.clone();
    let watcher = std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        let entry = loop {
            let hit = trash_dirs_in(&probe_root)
                .into_iter()
                .find(|p| p.join("boundary.jsonl").is_file());
            if let Some(e) = hit {
                break e;
            }
            assert!(std::time::Instant::now() < deadline, "boundary 未进条目");
            std::thread::sleep(Duration::from_millis(1));
        };
        let mut blocker = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(1)
            .open(&origin_in_watcher)
            .unwrap();
        blocker.write_all(b"NEW-WRITE\n").unwrap();
        (entry, blocker)
    });

    let err = trash_chat_log_in(&t.loc, &s.key, "single").unwrap_err();
    let (entry_path, blocker) = watcher.join().unwrap();
    drop(blocker);
    drop(meta_lock);
    let entry_name = entry_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert!(
        err.contains("回滚未成") && err.contains(&entry_name),
        "回滚未成 = Err 点名滞留条目: {err}"
    );
    assert!(err.contains("原位已有新写入"), "点名未覆盖原因: {err}");
    assert_eq!(
        entry_files(&t, &entry_name),
        vec!["boundary.jsonl"],
        "仅回滚未成的 boundary 滞留条目（其余已回位）"
    );
    assert_eq!(
        std::fs::read_to_string(&boundary_origin).unwrap(),
        "NEW-WRITE\n",
        "原位新写入未被回滚覆盖"
    );
    assert_eq!(
        s.at_origin(&t),
        FLAT_SET_ALL,
        "原位 = 对话主体 + meta + 回滚到位的次要件 + 新写入"
    );

    // 两侧并存：重试删除诚实拒绝（不覆盖新写入、不另开条目）。
    let err2 = trash_chat_log_in(&t.loc, &s.key, "single").unwrap_err();
    assert!(
        err2.contains("两侧并存")
            && err2.contains(&entry_name)
            && err2.contains("boundary.jsonl")
            && err2.contains("恢复"),
        "重试删除拒绝文案: {err2}"
    );
    assert_eq!(trash_dirs(&t).len(), 1, "拒绝不另开条目");

    // 两侧并存：滞留条目恢复同样拒绝，点名并存材料。
    let err3 = trash_restore_in(&t.loc, &entry_name, None).unwrap_err();
    assert!(
        err3.contains("两侧并存") && err3.contains("boundary.jsonl"),
        "滞留条目恢复拒绝文案: {err3}"
    );
    assert_eq!(
        entry_files(&t, &entry_name),
        vec!["boundary.jsonl"],
        "两臂拒绝都不移动材料"
    );
    assert!(t.loc.log_path(&s.key).is_file(), "对话主体始终在原键");

    // 用户备份清空原位新写入后：滞留条目恢复 = 删除事务的逆操作。
    std::fs::remove_file(&boundary_origin).unwrap();
    let out = trash_restore_in(&t.loc, &entry_name, None).expect("滞留条目恢复");
    assert_eq!(out["restored"], serde_json::json!(s.key));
    assert_all_at_origin(&t, &s, "滞留条目恢复后");
    assert!(trash_dirs(&t).is_empty(), "恢复后条目清掉");
}

/// 原语锁：回滚不得覆盖原位的新写入（事务窗口内原位被重建 = 两侧都是
/// 用户数据）——点名上浮，两侧文件原样。
#[test]
fn rollback_never_overwrites_new_write_at_origin() {
    let t = TempTrash::new("flat-txn-rollback-guard");
    let origin = t.root.join("session_logs").join("guard.jsonl");
    let cur = t.entry_dir("guard-entry").join("guard.jsonl");
    std::fs::create_dir_all(cur.parent().unwrap()).unwrap();
    std::fs::write(&cur, "OLD\n").unwrap();
    std::fs::create_dir_all(origin.parent().unwrap()).unwrap();
    std::fs::write(&origin, "NEW\n").unwrap();

    let stuck = rollback_moves(&[(cur.clone(), origin.clone(), false)]);

    assert_eq!(
        stuck.len(),
        1,
        "原位已有新写入 = 不覆盖，点名上浮: {stuck:?}"
    );
    assert!(
        stuck[0].contains("原位已有新写入"),
        "点名未覆盖原因: {:?}",
        stuck[0]
    );
    assert_eq!(
        std::fs::read_to_string(&origin).unwrap(),
        "NEW\n",
        "原位新写入原样"
    );
    assert_eq!(
        std::fs::read_to_string(&cur).unwrap(),
        "OLD\n",
        "旧件滞留现位置（用户数据不丢）"
    );
}

/// 回归（删除面，便携形态）：上次删除中途滞留的条目——重试删除续作
/// **同一事务**：不另开条目、删除时刻沿用滞留条目、上次遗留的恢复标记
/// 作废、清单字段如实；旧实现在滞留条目之外另开新条目（同键两份材料
/// 分居两 entry）。
#[test]
fn flat_delete_resumes_stranded_entry_in_place() {
    let t = TempTrash::new("flat-txn-resume");
    let s = put_flat_set(&t, "resume", "续作删除");
    let ms = 1_700_000_000_000u64;
    let name = plant_flat_stranded(
        &t,
        &s,
        ms,
        &[
            "boundary.jsonl",
            "meta.json",
            "todo.json",
            "pending.sidecar",
            "wip.jsonl",
            "replay.jsonl",
        ],
    );
    std::fs::write(
        t.entry_dir(&name).join(RESTORE_MARKER_FILE),
        "{\"target_key\":\"x\"}",
    )
    .unwrap();

    let out = trash_chat_log_in(&t.loc, &s.key, "single")
        .unwrap()
        .unwrap();
    assert_eq!(out, name, "BUG-20261220-012：续作同一滞留条目，不另开条目");
    assert_complete_entry(&t, &s, &name, "续作删除后");
    let mf: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(t.entry_dir(&name).join("trash.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        mf["deleted_at_ms"],
        serde_json::json!(ms),
        "删除时刻沿用滞留条目"
    );
    assert_eq!(mf["original_session_key"], serde_json::json!(s.key));
    assert_eq!(mf["tree"], serde_json::json!(false));
    assert_eq!(
        mf["message_count"],
        serde_json::json!(2),
        "对话主体进站后如实计数"
    );
    assert_eq!(mf["todo"], serde_json::json!(true));
    assert_eq!(
        mf["title"],
        serde_json::json!("续作删除"),
        "标题取条目内 meta"
    );
    assert!(
        !t.entry_dir(&name).join(RESTORE_MARKER_FILE).exists(),
        "上次遗留的恢复标记作废"
    );

    // 列表：一条、非孤儿（清单落位）。
    let list = trash_list_in(&t.loc);
    assert_eq!(list.len(), 1, "回收站只有这一条");
    assert_eq!(list[0]["orphan"], serde_json::json!(false));
    assert_eq!(list[0]["title"], serde_json::json!("续作删除"));

    // 恢复往返。
    let r = trash_restore_in(&t.loc, &name, None).expect("恢复");
    assert_eq!(r["restored"], serde_json::json!(s.key));
    assert_all_at_origin(&t, &s, "恢复后");
    assert_eq!(read_msgs(&t, &s.key).len(), 2, "消息完整");
    assert!(trash_dirs(&t).is_empty(), "恢复后条目清掉");
}

/// 回归（删除面，便携形态）：旧实现在 meta 搬移失败时的遗留形态
/// （pending/boundary 已进条目，meta 与其余仍在原位）——重试删除把它
/// 续作成单份完整条目。
#[test]
fn flat_delete_resumes_legacy_meta_failure_shape() {
    let t = TempTrash::new("flat-txn-legacy-meta");
    let s = put_flat_set(&t, "legacymeta", "旧遗留形态");
    let ms = 1_700_000_000_001u64;
    let name = plant_flat_stranded(&t, &s, ms, &["pending.sidecar", "boundary.jsonl"]);

    let out = trash_chat_log_in(&t.loc, &s.key, "single")
        .unwrap()
        .unwrap();
    assert_eq!(out, name, "BUG-20261220-012：续作同一滞留条目");
    assert_complete_entry(&t, &s, &name, "续作旧遗留形态后");
    let mf: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(t.entry_dir(&name).join("trash.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(mf["deleted_at_ms"], serde_json::json!(ms));

    let r = trash_restore_in(&t.loc, &name, None).expect("恢复");
    assert_eq!(r["restored"], serde_json::json!(s.key));
    assert_all_at_origin(&t, &s, "恢复后");
    assert!(trash_dirs(&t).is_empty(), "恢复后条目清掉");
}

/// 回归（删除面）：滞留期间原位有新写入（两侧并存）——重试删除诚实拒绝
/// 不覆盖；条目、原位数据全部原样。
#[test]
fn flat_delete_stranded_refuses_when_origin_rewritten() {
    let t = TempTrash::new("flat-txn-diverged");
    let s = put_flat_set(&t, "diverged", "分歧拒绝");
    let name = plant_flat_stranded(&t, &s, 1_700_000_000_000, &["boundary.jsonl", "meta.json"]);
    let before = entry_files(&t, &name);
    // 滞留期间会话仍在原键继续使用：新 turn 写了 boundary。
    put_boundary(&t, &s.key, "turn_end");

    let err = trash_chat_log_in(&t.loc, &s.key, "single").unwrap_err();
    assert!(
        err.contains("两侧并存")
            && err.contains(&name)
            && err.contains("boundary.jsonl")
            && err.contains("恢复"),
        "拒绝文案点名条目、并存材料与出路: {err}"
    );
    assert_eq!(entry_files(&t, &name), before, "条目内材料原样");
    assert!(
        t.loc.boundary_path(&s.key).is_file() && t.loc.log_path(&s.key).is_file(),
        "原位数据原样"
    );
    assert_eq!(trash_dirs(&t).len(), 1, "拒绝不另开条目");
}

/// 回归（恢复面）：滞留条目（次要件在条目、对话主体仍在原键）恢复 =
/// 删除事务的逆操作，材料回原键、条目清掉。旧实现把它当「目标已占位」
/// 报 conflict:true（原键恢复永久卡死）。
#[test]
fn flat_stranded_entry_restore_round_trip() {
    let t = TempTrash::new("flat-txn-stranded-restore");
    let s = put_flat_set(&t, "strandedrestore", "滞留恢复");
    let name = plant_flat_stranded(
        &t,
        &s,
        1_700_000_000_000,
        &[
            "boundary.jsonl",
            "meta.json",
            "todo.json",
            "pending.sidecar",
            "wip.jsonl",
            "replay.jsonl",
        ],
    );

    let out = trash_restore_in(&t.loc, &name, None).expect("滞留条目恢复须 Ok");
    assert_ne!(
        out.get("conflict"),
        Some(&serde_json::json!(true)),
        "不得报 conflict: {out}"
    );
    assert_eq!(out["restored"], serde_json::json!(s.key));
    assert_eq!(
        out["title"],
        serde_json::json!("滞留恢复"),
        "标题投影取条目内 meta"
    );
    assert_all_at_origin(&t, &s, "滞留条目恢复后");
    assert!(
        std::fs::read_to_string(&s.meta)
            .unwrap()
            .contains("滞留恢复"),
        "meta 回原键"
    );
    assert!(trash_dirs(&t).is_empty(), "恢复后条目清掉");
}

/// 回归（恢复面守卫）：滞留条目——①对话主体仍在原键，改名恢复 = 材料
/// 与主体分键，诚实拒绝；②滞留期间原位有新写入（两侧并存）无法自动
/// 合并，诚实拒绝不覆盖；两臂拒绝都不移动任何材料、条目保留。
#[test]
fn flat_stranded_restore_refuses_rename_and_both_sides() {
    let t = TempTrash::new("flat-txn-stranded-guards");
    let s = put_flat_set(&t, "strandedguard", "滞留守卫");
    let name = plant_flat_stranded(
        &t,
        &s,
        1_700_000_000_000,
        &["meta.json", "boundary.jsonl", "todo.json"],
    );
    let before = entry_files(&t, &name);
    let elsewhere = format!(
        "{WEB_SESSION_KEY_PREFIX}{}",
        SessionStore::sanitize_session_id("flat-txn-elsewhere")
    );

    // ① 改名恢复拒绝。
    let err = trash_restore_in(&t.loc, &name, Some("flat-txn-elsewhere")).unwrap_err();
    assert!(
        err.contains("滞留") && err.contains("改名"),
        "①改名恢复拒绝: {err}"
    );
    assert!(
        !t.loc.meta_path(&elsewhere).exists()
            && !t.loc.boundary_path(&elsewhere).exists()
            && !t.loc.todo_path(&elsewhere).exists(),
        "拒绝路径不移动任何材料"
    );

    // ② 两侧并存拒绝，点名并存材料。
    put_todo(
        &t,
        &s.key,
        &[serde_json::json!({"content": "新待办", "status": "pending"})],
    );
    let err = trash_restore_in(&t.loc, &name, None).unwrap_err();
    assert!(
        err.contains("新写入") && err.contains("两侧并存") && err.contains("todo.json"),
        "②两侧并存拒绝: {err}"
    );
    assert_eq!(entry_files(&t, &name), before, "条目内材料原样");
    assert!(
        std::fs::read_to_string(t.loc.todo_path(&s.key))
            .unwrap()
            .contains("新待办"),
        "原位新写入原样"
    );
    assert!(t.loc.log_path(&s.key).is_file(), "对话主体始终在原键");

    // 用户备份清空原位新写入后恢复完成。
    std::fs::remove_file(t.loc.todo_path(&s.key)).unwrap();
    let out = trash_restore_in(&t.loc, &name, None).expect("清空原位后恢复");
    assert_eq!(out["restored"], serde_json::json!(s.key));
    assert!(trash_dirs(&t).is_empty(), "恢复后条目清掉");
}

/// 回归（删除面，便携形态）：滞留条目续作时清单写不进（条目内的
/// `trash.json` 写位被目录占位——原子写的 rename 覆盖必败，两平台同形）
/// ——本次搬入的材料全部回滚回原位、滞留条目保持原状；旧实现在清单失败
/// 处直接 return：本次新建的条目带着已搬的次要件成无清单孤儿（复合通道
/// 键的孤儿拒绝恢复），会话被摘走 sidecar 而报错。
#[test]
fn flat_delete_manifest_write_failure_rolls_back() {
    let t = TempTrash::new("flat-txn-manifest-fail");
    let s = put_flat_set(&t, "manifestfail", "清单失败会话");
    let name = plant_flat_stranded(&t, &s, 1_700_000_000_000, &["boundary.jsonl", "meta.json"]);
    let ed = t.entry_dir(&name);
    std::fs::create_dir(ed.join("trash.json")).unwrap();

    let err = trash_chat_log_in(&t.loc, &s.key, "single").unwrap_err();
    assert!(
        err.contains("已回滚") && !err.contains("回滚未成"),
        "清单失败 = 回滚，文案说明可重试: {err}"
    );
    assert_eq!(
        s.at_origin(&t),
        vec![
            "chat.jsonl",
            "todo.json",
            "pending.sidecar",
            "wip.jsonl",
            "replay.jsonl"
        ],
        "本次搬入的材料全部回原位"
    );
    assert_eq!(
        entry_files(&t, &name),
        vec!["boundary.jsonl", "meta.json", "trash.json"],
        "滞留条目保持原状（本次搬入的全部撤回）"
    );
    assert_eq!(trash_dirs(&t).len(), 1, "不另开条目");

    // 占位解除后续作收敛为单份完整条目。
    std::fs::remove_dir(ed.join("trash.json")).unwrap();
    let out = trash_chat_log_in(&t.loc, &s.key, "single")
        .unwrap()
        .unwrap();
    assert_eq!(out, name, "续作同一滞留条目");
    assert_complete_entry(&t, &s, &name, "占位解除后续作");
}

/// 回归（删除面，Windows 形态）：滞留条目内遗留的恢复标记作废不了（被
/// 持久句柄锁卡死）——续作诚实拒绝、材料不动（标记滞留在已完成条目内，
/// 后续恢复会把它当「自己的半成品」跳过冲突检测）。解锁后重试收敛。
#[cfg(windows)]
#[test]
fn flat_delete_resume_refuses_when_stale_marker_undeletable() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = TempTrash::new("flat-txn-marker-locked");
    let s = put_flat_set(&t, "markerlock", "标记锁会话");
    let name = plant_flat_stranded(
        &t,
        &s,
        1_700_000_000_000,
        &["boundary.jsonl", "meta.json", "todo.json"],
    );
    let ed = t.entry_dir(&name);
    std::fs::write(ed.join(RESTORE_MARKER_FILE), "{\"target_key\":\"x\"}").unwrap();
    let lock = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1) // 拒 WRITE|DELETE → 删除穿满重试窗口必败
        .open(ed.join(RESTORE_MARKER_FILE))
        .unwrap();

    let err = trash_chat_log_in(&t.loc, &s.key, "single").unwrap_err();
    drop(lock);
    assert!(
        err.contains("恢复标记"),
        "作废不了 = 不续作，点名恢复标记: {err}"
    );
    assert!(!err.contains("已回滚"), "材料未动，不是回滚文案: {err}");
    assert_eq!(
        entry_files(&t, &name),
        vec![
            "boundary.jsonl",
            "meta.json",
            "restore-in-progress.json",
            "todo.json"
        ],
        "条目原样（标记仍在）"
    );
    assert_eq!(
        s.at_origin(&t),
        vec!["chat.jsonl", "pending.sidecar", "wip.jsonl", "replay.jsonl"],
        "原位材料原样"
    );
    assert_eq!(trash_dirs(&t).len(), 1, "拒绝不另开条目");

    let out = trash_chat_log_in(&t.loc, &s.key, "single")
        .unwrap()
        .unwrap();
    assert_eq!(out, name, "解锁后续作同一滞留条目");
    assert!(!ed.join(RESTORE_MARKER_FILE).exists(), "恢复标记作废");
    let r = trash_restore_in(&t.loc, &name, None).expect("恢复");
    assert_eq!(r["restored"], serde_json::json!(s.key));
    assert_all_at_origin(&t, &s, "恢复后");
}

/// 对照：完整孤儿（对话主体已进站、清单未写——崩溃窗口）与「原位已
/// 干净的次要件孤儿」都不是滞留条目——删除面不认领续作（Ok(None)，
/// 条目原样），恢复面照孤儿语义可恢复。
#[test]
fn complete_orphan_not_claimed_as_stranded() {
    // ① 完整孤儿：主体在条目、原位干净。
    let t = TempTrash::new("flat-txn-orphan");
    let key = make_session(&t, "orphanctl", "完整孤儿", &["m1"]);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    std::fs::remove_file(t.entry_dir(&entry).join("trash.json")).unwrap();
    assert_eq!(
        trash_chat_log_in(&t.loc, &key, "single").unwrap(),
        None,
        "原位全缺席 = 没有可删的东西（不认领完整孤儿）"
    );
    assert_eq!(trash_dirs(&t).len(), 1, "条目原样");
    let out = trash_restore_in(&t.loc, &entry, None).unwrap();
    assert_eq!(out["restored"], serde_json::json!(key), "孤儿恢复照常");
    assert_eq!(read_msgs(&t, &key).len(), 1);

    // ② 次要件孤儿：条目只有 meta、原位干净。
    let t2 = TempTrash::new("flat-txn-orphan-meta");
    let key2 = web_key("orphanmeta");
    let name = entry_dir_name(&key2, 1_700_000_000_000);
    let ed = t2.entry_dir(&name);
    std::fs::create_dir_all(&ed).unwrap();
    std::fs::write(ed.join("meta.json"), "{\"title\":\"旧孤儿\"}").unwrap();
    assert_eq!(
        trash_chat_log_in(&t2.loc, &key2, "single").unwrap(),
        None,
        "原位全缺席 = 没有可删的东西（次要件孤儿不认领）"
    );
    assert!(ed.join("meta.json").is_file(), "条目原样");
    let out = trash_restore_in(&t2.loc, &name, None).unwrap();
    assert_eq!(out["restored"], serde_json::json!(key2), "孤儿恢复照常");
    assert!(t2.loc.meta_path(&key2).is_file());
}
