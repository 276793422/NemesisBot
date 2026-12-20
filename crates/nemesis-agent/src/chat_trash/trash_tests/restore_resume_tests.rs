//! BUG-20261220-013：恢复续作（事务标记在、同目标重试）不得覆盖「上次恢复
//! 失败之后目标键的新写入」。半成品状态手工构造（与真实事务逐件同形：
//! rename 原子，本事务搬过去的件源即消失——两侧同在只可能是失败之后的
//! 新写入）。夹具与助手复用 [`super`]（trash_tests）。

use super::*;
use std::path::Path;

/// 平面形态各件的目标位（与 [`trash_restore_in`] 搬移落点同一公式）。
fn origin_of(t: &TempTrash, key: &str, name: &str) -> PathBuf {
    match name {
        "chat.jsonl" => t.loc.log_path(key),
        "boundary.jsonl" => t.loc.boundary_path(key),
        "meta.json" => t.loc.meta_path(key),
        "todo.json" => t.loc.todo_path(key),
        "pending.sidecar" => (t.loc.pending_dest)(key),
        "pending.taking" => (t.loc.pending_dest)(key).with_extension("taking"),
        other => panic!("未知材料名 {other}"),
    }
}

/// 盘面摆「恢复中途失败」的半成品：`moved` 各件已到目标位（自条目 rename），
/// 其余留在条目；事务标记指向目标键。
fn plant_half_restored(t: &TempTrash, entry: &str, key: &str, moved: &[&str]) {
    let ed = t.entry_dir(entry);
    for name in moved {
        let dst = origin_of(t, key, name);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::rename(ed.join(name), &dst).unwrap();
    }
    std::fs::write(
        ed.join(RESTORE_MARKER_FILE),
        serde_json::json!({ "target_key": key }).to_string(),
    )
    .unwrap();
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_default()
}

fn boundary_line(kind: &str) -> String {
    format!("{}\n", serde_json::json!({ "kind": kind }))
}

fn todo_body(content: &str) -> String {
    serde_json::json!([{ "content": content }]).to_string()
}

/// pending sidecar 行形（与 [`put_pending`] 配对）。
fn pending_line(key: &str, content: &str) -> String {
    format!(
        "{}\n",
        serde_json::json!({ "session_key": key, "content": content })
    )
}

// ---------------------------------------------------------------------------
// 平面形态（无回滚：中途失败即半成品，会话已重新可见）
// ---------------------------------------------------------------------------

/// 主回归：失败点在次要件——meta / chat 已回原键、会话重新可见并继续在用
/// （新审计行 + 新 todo + 新排队 + 新 wip / replay）；重试恢复 = 续作。旧行为：
/// 条目内的旧副本逐件 rename 覆盖目标位（两平台都替换已存在目标），失败后
/// 的新写入静默丢失、还报恢复成功。修复后如实拒绝、材料未动；清空目标位的
/// 并存件后重试 = 续作完成。
#[test]
fn restore_resume_refuses_instead_of_overwriting_post_failure_writes() {
    let t = TempTrash::new("rr-sidecars");
    let key = make_session(&t, "rrside", "续作覆盖", &["删除前的历史"]);
    put_boundary(&t, &key, "audit_before_delete");
    put_todo(&t, &key, &[serde_json::json!({ "content": "待办_删除前" })]);
    put_pending(&t, &key, "排队_删除前");
    let sc = put_flat_sidecars(&t, &key);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    plant_half_restored(&t, &entry, &key, &["meta.json", "chat.jsonl"]);

    put_msg(&t, &key, "user", "恢复失败后新聊的一句");
    put_boundary(&t, &key, "audit_after_failure");
    put_todo(&t, &key, &[serde_json::json!({ "content": "待办_失败后" })]);
    put_pending(&t, &key, "排队_失败后");
    std::fs::write(&sc.wip, "{\"t\":\"tool_start\",\"call_id\":\"new\"}\n").unwrap();
    std::fs::write(&sc.replay, "{\"kind\":\"new_projection\"}\n").unwrap();

    let err =
        trash_restore_in(&t.loc, &entry, None).expect_err("目标位有新写入的续作须拒绝，不得覆盖");
    assert!(err.contains("两侧并存"), "{err}");
    const BOTH: [&str; 5] = [
        "boundary.jsonl",
        "todo.json",
        "pending.sidecar",
        "wip.jsonl",
        "replay.jsonl",
    ];
    for name in BOTH {
        assert!(err.contains(name), "拒绝文案须点名并存材料 {name}: {err}");
    }
    // 目标位的新写入逐字节原样。
    assert_eq!(
        read(&t.loc.boundary_path(&key)),
        boundary_line("audit_after_failure")
    );
    assert_eq!(read(&t.loc.todo_path(&key)), todo_body("待办_失败后"));
    assert_eq!(
        read(&pending_src(&t, &key)),
        pending_line(&key, "排队_失败后")
    );
    assert_eq!(
        read(&sc.wip),
        "{\"t\":\"tool_start\",\"call_id\":\"new\"}\n"
    );
    assert_eq!(read(&sc.replay), "{\"kind\":\"new_projection\"}\n");
    assert_eq!(
        read_msgs(&t, &key).len(),
        2,
        "chat（已回位，非并存件）的续聊行保留"
    );
    // 条目内旧副本 + 事务标记原样保留（两条出路都还走得通）。
    for name in BOTH {
        assert!(
            t.entry_dir(&entry).join(name).is_file(),
            "条目内 {name} 须保留"
        );
    }
    assert!(
        t.entry_dir(&entry).join(RESTORE_MARKER_FILE).is_file(),
        "事务标记保留"
    );

    // 出路①：清空目标位的并存件 → 重试 = 续作完成（条目内容落位，chat 的
    // 续聊行不受影响）。
    let flat = t.loc.flat_positions(&key);
    for p in [
        t.loc.boundary_path(&key),
        t.loc.todo_path(&key),
        pending_src(&t, &key),
        flat.wip.clone(),
        flat.replay.clone(),
    ] {
        std::fs::remove_file(p).unwrap();
    }
    let out = trash_restore_in(&t.loc, &entry, None).expect("清空目标位并存件后重试须续作完成");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert_eq!(
        read(&t.loc.boundary_path(&key)),
        boundary_line("audit_before_delete")
    );
    assert_eq!(read(&t.loc.todo_path(&key)), todo_body("待办_删除前"));
    assert_eq!(
        read(&pending_src(&t, &key)),
        pending_line(&key, "排队_删除前")
    );
    assert_eq!(
        read(&flat.wip),
        "{\"t\":\"tool_start\",\"ts\":1,\"call_id\":\"c1\",\"tool\":\"write_file\",\"args\":\"{}\"}\n"
    );
    assert_eq!(read(&flat.replay), "{\"kind\":\"request_projection\"}\n");
    assert_eq!(read_msgs(&t, &key).len(), 2);
    assert!(!t.entry_dir(&entry).exists(), "条目清掉");
}

/// 对话主体同款：失败点在 chat 搬移（meta 已回位、chat 留条目）——目标键是
/// 「建了但没消息」的可见会话，用户在它上面新聊的行落进新建的 jsonl；旧行为
/// 续作时条目内的旧历史 rename 覆盖它 = 用户刚说的话静默丢失。
#[test]
fn restore_resume_refuses_instead_of_overwriting_post_failure_chat() {
    let t = TempTrash::new("rr-chat");
    let key = make_session(
        &t,
        "rrchat",
        "续作对话",
        &["删除前的历史一", "删除前的历史二"],
    );
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    plant_half_restored(&t, &entry, &key, &["meta.json"]);

    put_msg(&t, &key, "user", "半途恢复后新聊的一句");

    let err =
        trash_restore_in(&t.loc, &entry, None).expect_err("chat 两侧并存须拒绝，不得覆盖新聊的行");
    assert!(
        err.contains("两侧并存") && err.contains("chat.jsonl"),
        "{err}"
    );
    let msgs = read_msgs(&t, &key);
    assert_eq!(msgs.len(), 1, "新聊的行不得被旧历史覆盖");
    assert_eq!(msgs[0].1, "半途恢复后新聊的一句");
    assert!(
        t.entry_dir(&entry).join("chat.jsonl").is_file(),
        "条目内旧历史保留"
    );
    assert!(
        t.entry_dir(&entry).join(RESTORE_MARKER_FILE).is_file(),
        "事务标记保留"
    );
}

/// `.taking` 崩溃残留同款（槽位独立：base 缺席不等于 taking 缺席）。
#[test]
fn restore_resume_refuses_instead_of_overwriting_post_failure_taking() {
    let t = TempTrash::new("rr-taking");
    let key = make_session(&t, "rrtaking", "续作taking", &["删除前的历史"]);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    std::fs::write(
        ed.join("pending.taking"),
        "{\"content\":\"taking_删除前\"}\n",
    )
    .unwrap();
    plant_half_restored(&t, &entry, &key, &["meta.json", "chat.jsonl"]);
    let new_taking = origin_of(&t, &key, "pending.taking");
    std::fs::write(&new_taking, "{\"content\":\"taking_失败后\"}\n").unwrap();

    let err = trash_restore_in(&t.loc, &entry, None).expect_err("taking 两侧并存须拒绝");
    assert!(
        err.contains("两侧并存") && err.contains("pending.taking"),
        "{err}"
    );
    assert_eq!(read(&new_taking), "{\"content\":\"taking_失败后\"}\n");
    assert!(ed.join("pending.taking").is_file(), "条目内旧残留保留");
}

/// 不误伤：半成品 + 目标位**没有**新写入 = 正常续作，照旧补完（目标上的
/// 在场件都是本事务自己搬过去的：源消失，不构成并存）。
#[test]
fn restore_resume_without_new_writes_completes_as_before() {
    let t = TempTrash::new("rr-clean");
    let key = make_session(&t, "rrclean", "正常续作", &["删除前的历史"]);
    put_boundary(&t, &key, "audit_before_delete");
    put_todo(&t, &key, &[serde_json::json!({ "content": "待办_删除前" })]);
    put_pending(&t, &key, "排队_删除前");
    let sc = put_flat_sidecars(&t, &key);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    plant_half_restored(
        &t,
        &entry,
        &key,
        &["meta.json", "chat.jsonl", "boundary.jsonl"],
    );

    let out = trash_restore_in(&t.loc, &entry, None).expect("无新写入的续作须完成");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert_eq!(read_msgs(&t, &key).len(), 1);
    assert_eq!(
        read(&t.loc.boundary_path(&key)),
        boundary_line("audit_before_delete")
    );
    assert_eq!(read(&t.loc.todo_path(&key)), todo_body("待办_删除前"));
    assert_eq!(
        read(&pending_src(&t, &key)),
        pending_line(&key, "排队_删除前")
    );
    assert!(sc.wip.is_file() && sc.replay.is_file(), "wip / replay 回位");
    assert!(!t.entry_dir(&entry).exists(), "条目清掉");
}

/// 滞留条目（删除中途失败，BUG-20261220-012）的恢复同样可能中途失败 → 走
/// 续作路径：滞留期间原位再写入并存件 = 同款拒绝（012 的两侧并存闸不因
/// 事务标记在场而让路），材料未动。行为锁（修复前后一致）。
#[test]
fn stranded_restore_resume_with_rewritten_origin_refuses() {
    let t = TempTrash::new("rr-stranded");
    let key = make_session(&t, "rrstr", "滞留续作", &["原位的历史"]);
    put_boundary(&t, &key, "audit_before_delete");
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    // 滞留形态：删除在 boundary / meta 搬走后失败回滚未成（无清单、chat 在
    // 原位）。
    std::fs::rename(ed.join("chat.jsonl"), t.loc.log_path(&key)).unwrap();
    std::fs::remove_file(ed.join("trash.json")).unwrap();
    // 滞留条目的恢复中途失败：meta 已回原键，boundary 搬移失败。
    std::fs::rename(ed.join("meta.json"), t.loc.meta_path(&key)).unwrap();
    std::fs::write(
        ed.join(RESTORE_MARKER_FILE),
        serde_json::json!({ "target_key": key }).to_string(),
    )
    .unwrap();
    put_boundary(&t, &key, "audit_after_failure");

    let err = trash_restore_in(&t.loc, &entry, None).expect_err("滞留期间原位有新写入的续作须拒绝");
    assert!(
        err.contains("两侧并存") && err.contains("boundary.jsonl"),
        "{err}"
    );
    assert_eq!(
        read(&t.loc.boundary_path(&key)),
        boundary_line("audit_after_failure")
    );
    assert_eq!(read_msgs(&t, &key).len(), 1);
    assert!(ed.join("boundary.jsonl").is_file(), "条目内旧副本保留");
    assert!(ed.join(RESTORE_MARKER_FILE).is_file(), "事务标记保留");
}

// ---------------------------------------------------------------------------
// 整树形态（失败会回滚：半成品只出自崩溃 / 回滚未成）
// ---------------------------------------------------------------------------

/// 存量扁平绑定的整树条目：条目内仍在场的平面材料（boundary / todo）不得
/// 覆盖目标位的新写入。旧行为续作逐件覆盖 + 报成功 + 清条目。出路②（清除
/// 条目 = 保留目标会话现状）在半成品状态同样走得通：条目清掉、目标位不动。
#[test]
fn tree_restore_resume_refuses_instead_of_overwriting_post_failure_writes() {
    let t = TempTrash::new("tr-resume");
    let (key, hid) = make_legacy_tree_session(&t, "trresume", "树续作覆盖");
    put_msg(&t, &key, "user", "删除前的历史");
    put_boundary(&t, &key, "audit_before_delete");
    put_todo(&t, &key, &[serde_json::json!({ "content": "待办_删除前" })]);
    let tree_dst = t.loc.home_tree_path(None, &hid);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    // 半成品（崩溃形态）：meta + 平面 jsonl 已回位，其余留条目。
    std::fs::rename(ed.join("meta.json"), t.loc.meta_path(&key)).unwrap();
    std::fs::rename(ed.join("chat.jsonl"), t.loc.log_path(&key)).unwrap();
    std::fs::write(
        ed.join(RESTORE_MARKER_FILE),
        serde_json::json!({ "target_key": key }).to_string(),
    )
    .unwrap();
    put_msg(&t, &key, "user", "失败后新聊的一句");
    put_boundary(&t, &key, "audit_after_failure");
    put_todo(&t, &key, &[serde_json::json!({ "content": "待办_失败后" })]);

    let err =
        trash_restore_in(&t.loc, &entry, None).expect_err("目标位有新写入的续作须拒绝，不得覆盖");
    assert!(
        err.contains("两侧并存") && err.contains("boundary.jsonl") && err.contains("todo.json"),
        "{err}"
    );
    assert_eq!(
        read(&t.loc.boundary_path(&key)),
        boundary_line("audit_after_failure")
    );
    assert_eq!(read(&t.loc.todo_path(&key)), todo_body("待办_失败后"));
    assert_eq!(read_msgs(&t, &key).len(), 2, "续聊行保留");
    assert!(ed.join("boundary.jsonl").is_file(), "条目内旧副本保留");
    assert!(ed.join(ENTRY_TREE_SEGMENT).is_dir(), "树仍在条目");
    assert!(!tree_dst.exists(), "拒绝路径不移动任何材料");
    assert!(ed.join(RESTORE_MARKER_FILE).is_file(), "事务标记保留");

    // 出路②：清除条目 = 保留目标会话现状（条目内旧副本随之丢弃）。
    trash_purge_in(&t.loc, &entry).expect("半成品状态清除条目");
    assert!(!ed.exists(), "条目清掉");
    assert_eq!(read_msgs(&t, &key).len(), 2, "目标会话不动");
    assert_eq!(
        read(&t.loc.boundary_path(&key)),
        boundary_line("audit_after_failure")
    );
}

/// 存量扁平绑定的整树条目：半成品 + 目标位没有新写入 = 正常续作（平面
/// 材料各回各位、树回位），不误伤。
#[test]
fn tree_restore_resume_without_new_writes_completes_as_before() {
    let t = TempTrash::new("tr-resume-clean");
    let (key, hid) = make_legacy_tree_session(&t, "trrclean", "树正常续作");
    put_msg(&t, &key, "user", "删除前的历史");
    put_boundary(&t, &key, "audit_before_delete");
    put_todo(&t, &key, &[serde_json::json!({ "content": "待办_删除前" })]);
    let tree_dst = t.loc.home_tree_path(None, &hid);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    std::fs::rename(ed.join("meta.json"), t.loc.meta_path(&key)).unwrap();
    std::fs::rename(ed.join("chat.jsonl"), t.loc.log_path(&key)).unwrap();
    std::fs::write(
        ed.join(RESTORE_MARKER_FILE),
        serde_json::json!({ "target_key": key }).to_string(),
    )
    .unwrap();

    let out = trash_restore_in(&t.loc, &entry, None).expect("无新写入的续作须完成");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert_eq!(
        read(&t.loc.boundary_path(&key)),
        boundary_line("audit_before_delete")
    );
    assert_eq!(read(&t.loc.todo_path(&key)), todo_body("待办_删除前"));
    assert!(tree_dst.join("plans").join("p.md").is_file(), "资产树回位");
    assert!(!ed.exists(), "条目清掉");
}

/// typed 整树条目：半成品时树仍在条目、目标位的树已被续用重建（非空）。
/// 目录 rename 对非空目标恒失败（不丢数据），但旧行为报「rename 重试耗尽」
/// 不点名原因、回滚时还把事务标记摘掉。修复后首次重试即如实点名两侧并存、
/// 材料与标记未动。
#[test]
fn tree_restore_resume_refuses_when_target_tree_rebuilt() {
    let t = TempTrash::new("tr-tree");
    let (key, hid) = make_tree_session(&t, "trtree", "树续作重建", Some("project"));
    let tree_dst = t.loc.home_tree_path(Some("project"), &hid);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    // 半成品（崩溃形态）：meta 已回位，树留条目。
    std::fs::rename(ed.join("meta.json"), t.loc.meta_path(&key)).unwrap();
    std::fs::write(
        ed.join(RESTORE_MARKER_FILE),
        serde_json::json!({ "target_key": key }).to_string(),
    )
    .unwrap();
    // 续用：目标会话重建了树（新写入）。
    std::fs::create_dir_all(&tree_dst).unwrap();
    let rebuilt = tree_chat_log_path(&tree_dst);
    std::fs::write(&rebuilt, "{\"role\":\"user\",\"content\":\"新聊\"}\n").unwrap();

    let err = trash_restore_in(&t.loc, &entry, None).expect_err("目标树已重建的续作须拒绝");
    assert!(
        err.contains("两侧并存") && err.contains(ENTRY_TREE_SEGMENT),
        "{err}"
    );
    assert_eq!(
        read(&rebuilt),
        "{\"role\":\"user\",\"content\":\"新聊\"}\n",
        "目标树的新写入原样"
    );
    assert!(
        tree_chat_log_path(&ed.join(ENTRY_TREE_SEGMENT)).is_file(),
        "条目内旧树保留"
    );
    assert!(
        ed.join(RESTORE_MARKER_FILE).is_file(),
        "拒绝路径不动事务标记"
    );
}

/// 目标树目录在场但**为空**（定形慢路径只建了壳、没写进资产）= 不算并存：
/// 没有可丢的数据，续作照常完成（空壳由 [`clear_empty_dir`] 先摘，不依赖
/// 平台「替换空目录」语义）。
#[test]
fn tree_restore_resume_with_empty_target_home_dir_completes() {
    let t = TempTrash::new("tr-tree-empty");
    let (key, hid) = make_tree_session(&t, "trtreee", "树续作空壳", Some("project"));
    let tree_dst = t.loc.home_tree_path(Some("project"), &hid);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    std::fs::rename(ed.join("meta.json"), t.loc.meta_path(&key)).unwrap();
    std::fs::write(
        ed.join(RESTORE_MARKER_FILE),
        serde_json::json!({ "target_key": key }).to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(&tree_dst).unwrap();

    let out = trash_restore_in(&t.loc, &entry, None).expect("空壳目标不算并存，续作完成");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert!(
        tree_dst.join("plans").join("p.md").is_file(),
        "条目内的树回位"
    );
    assert!(!ed.exists(), "条目清掉");
}

/// 滞留条目（BUG-20261220-012）同核同判：目标树位只剩空壳不算并存，恢复
/// 照常完成。
#[test]
fn stranded_tree_restore_with_empty_target_home_dir_completes() {
    let t = TempTrash::new("tr-tree-stranded");
    let (key, hid) = make_tree_session(&t, "trtrees", "树滞留空壳", Some("project"));
    let tree_dst = t.loc.home_tree_path(Some("project"), &hid);
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    // 滞留形态：锚 meta 回原键，材料留条目。
    std::fs::rename(ed.join("meta.json"), t.loc.meta_path(&key)).unwrap();
    std::fs::create_dir_all(&tree_dst).unwrap();

    let out = trash_restore_in(&t.loc, &entry, None).expect("空壳目标不算并存");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert!(
        tree_dst.join("plans").join("p.md").is_file(),
        "条目内的树回位"
    );
    assert!(!ed.exists(), "条目清掉");
}

/// 目录对两侧并存——capture 平面目录：条目内仍有 capture、原位 capture 在
/// 失败之后收了新截图。旧行为续作时 `move_flat_material` 的「既存目标先
/// 清」把新截图连目录删掉再搬旧货，还报成功。修复后如实拒绝、两侧原样；
/// 原位 capture 清空（空目录）后重试 = 续作完成。
#[test]
fn tree_restore_resume_refuses_instead_of_wiping_post_failure_capture() {
    let t = TempTrash::new("tr-capture");
    let (key, _hid) = make_legacy_tree_session(&t, "trcap", "树续作capture");
    put_msg(&t, &key, "user", "删除前的历史");
    let flat = t.loc.flat_positions(&key);
    std::fs::create_dir_all(&flat.capture).unwrap();
    std::fs::write(flat.capture.join("old_shot.png"), "old").unwrap();
    let entry = trash_chat_log_in(&t.loc, &key, "single").unwrap().unwrap();
    let ed = t.entry_dir(&entry);
    assert!(
        ed.join(ENTRY_FLAT_CAPTURE).join("old_shot.png").is_file(),
        "删除时 capture 入条目"
    );
    // 半成品（崩溃形态）：meta + 平面 jsonl 已回位，平面材料与树留条目。
    std::fs::rename(ed.join("meta.json"), t.loc.meta_path(&key)).unwrap();
    std::fs::rename(ed.join("chat.jsonl"), t.loc.log_path(&key)).unwrap();
    std::fs::write(
        ed.join(RESTORE_MARKER_FILE),
        serde_json::json!({ "target_key": key }).to_string(),
    )
    .unwrap();
    // 失败之后原位收了新截图。
    std::fs::create_dir_all(&flat.capture).unwrap();
    std::fs::write(flat.capture.join("new_shot.png"), "new").unwrap();

    let err = trash_restore_in(&t.loc, &entry, None)
        .expect_err("原位 capture 有新写入的续作须拒绝，不得清掉它");
    assert!(
        err.contains("两侧并存") && err.contains(ENTRY_FLAT_CAPTURE),
        "{err}"
    );
    assert_eq!(
        std::fs::read_to_string(flat.capture.join("new_shot.png")).unwrap(),
        "new",
        "原位新截图原样"
    );
    assert_eq!(
        std::fs::read_to_string(ed.join(ENTRY_FLAT_CAPTURE).join("old_shot.png")).unwrap(),
        "old",
        "条目内旧截图保留"
    );
    assert!(ed.join(RESTORE_MARKER_FILE).is_file(), "事务标记保留");

    // 原位 capture 只剩空目录 = 不算并存，续作完成。
    std::fs::remove_file(flat.capture.join("new_shot.png")).unwrap();
    let out = trash_restore_in(&t.loc, &entry, None).expect("空目录目标不算并存");
    assert_eq!(out["restored"], serde_json::json!(key));
    assert!(
        flat.capture.join("old_shot.png").is_file(),
        "条目内旧截图回位"
    );
    assert!(!ed.exists(), "条目清掉");
}

// ---------------------------------------------------------------------------
// 平台事实钉（目录对判据的依据）
// ---------------------------------------------------------------------------

/// 目录 rename 不替换**非空**目标目录（std 文档契约：Windows 目标不得为
/// 目录、Unix 要求目标为空目录）——目标树被续用重建的续作漏拦时也不会被
/// rename 静默覆盖，核验的职责是把「为什么」如实点名，而不是靠它兜底。
#[test]
fn dir_rename_never_replaces_non_empty_target_dir() {
    let t = TempTrash::new("dir-rename-full");
    let src = t.root.join("src_tree");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a.txt"), "x").unwrap();
    let dst = t.root.join("dst_tree");
    std::fs::create_dir_all(&dst).unwrap();
    std::fs::write(dst.join("keep.txt"), "k").unwrap();

    std::fs::rename(&src, &dst).expect_err("非空目标目录不被替换");
    assert!(src.join("a.txt").is_file(), "源树未动");
    assert_eq!(
        std::fs::read_to_string(dst.join("keep.txt")).unwrap(),
        "k",
        "目标新写入未动"
    );
}

/// [`clear_empty_dir`]：空壳摘掉；非空 / 缺席两种形态下绝不动任何东西。
#[test]
fn clear_empty_dir_only_removes_empty_target_dir() {
    let t = TempTrash::new("clear-empty");
    let empty = t.root.join("empty_dir");
    std::fs::create_dir_all(&empty).unwrap();
    clear_empty_dir(&empty).expect("空壳摘掉");
    assert!(!empty.exists());

    clear_empty_dir(&empty).expect("缺席 = no-op");

    let full = t.root.join("full_dir");
    std::fs::create_dir_all(&full).unwrap();
    std::fs::write(full.join("keep.txt"), "k").unwrap();
    clear_empty_dir(&full).expect_err("非空不摘");
    assert_eq!(
        std::fs::read_to_string(full.join("keep.txt")).unwrap(),
        "k",
        "非空目标原样"
    );
}
