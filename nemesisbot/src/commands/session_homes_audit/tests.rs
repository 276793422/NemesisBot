//! session homes-audit 测试（v3 批次 5 / 新③）。
//!
//! 断言面：五路分类（可删除孤儿 / 有锚活树不列 / 锚漂移 / 形态异常 /
//! 扁平位不进射程）+ 两段式确认 + 删除后类型根空壳摘除。夹具手工合成
//! `home/workspace` 结构（run_audit 经 `common::workspace_path` 解析），
//! 树与 meta 用裸 fs 写（不进分配点——对账面的输入就是「盘上现状」）。

use super::{audit_scan, run_audit};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// 32 位小写 hex 合成 id（`c` 重复 32 次——各夹具用不同字母保唯一）。
fn hex_id(c: char) -> String {
    std::iter::repeat_n(c, 32).collect()
}

/// 合成 home：`<tmp>/workspace`（run_audit 的 home→workspace 公式）。
fn audit_home() -> (TempDir, PathBuf) {
    let tmp = TempDir::new().expect("tempdir");
    let ws = tmp.path().join("workspace");
    fs::create_dir_all(&ws).expect("mkdir workspace");
    (tmp, ws)
}

/// typed 根下铸一棵干净孤儿树：`agents/{seg}/{id}/home/llm/req.md`。
fn put_tree(ws: &Path, seg: &str, id: &str) -> PathBuf {
    let dir = ws.join("agents").join(seg).join(id);
    let home = dir.join("home").join("llm");
    fs::create_dir_all(&home).expect("mkdir tree");
    fs::write(home.join("req.md"), "payload-for-size").expect("write");
    dir
}

/// 手写一份 live meta（对账读侧宽松解析的最小形态）。
fn put_meta(ws: &Path, stem: &str, body: &str) {
    let dir = ws.join("logs").join("session_logs");
    fs::create_dir_all(&dir).expect("mkdir session_logs");
    fs::write(dir.join(format!("{stem}.meta.json")), body).expect("write meta");
}

/// 在报告两臂里找 {seg}/{id}（不存在 = None）。
fn find<'a>(report: &'a super::AuditReport, seg: &str, id: &str) -> Option<&'a super::AuditEntry> {
    report
        .clean
        .iter()
        .chain(report.flagged.iter())
        .find(|e| e.type_segment == seg && e.id == id)
}

#[test]
fn scan_classifies_five_ways_and_never_lists_anchored_or_flat() {
    let (_tmp, ws) = audit_home();
    let clean_id = hex_id('a');
    let live_id = hex_id('b');
    let drift_id = hex_id('c');
    let foreign_id = hex_id('d');
    let flat_id = hex_id('e');
    let shell_id = hex_id('f');

    // ① 干净孤儿：树在、零引用。
    put_tree(&ws, "chat", &clean_id);
    // ② 有锚活树：(type,id) 精确命中——连列都不列。
    put_tree(&ws, "chat", &live_id);
    put_meta(
        &ws,
        "live",
        &format!(r#"{{"home_agent_id":"{live_id}","home_type":"chat"}}"#),
    );
    // ③ 锚漂移：id 被引用但类型不匹配（树在 chat、meta 指 project）。
    put_tree(&ws, "chat", &drift_id);
    put_meta(
        &ws,
        "drift",
        &format!(r#"{{"home_agent_id":"{drift_id}","home_type":"project"}}"#),
    );
    // ④ 外来内容：home/ 之外还有别的文件（用户数据嫌疑）。
    let foreign_dir = put_tree(&ws, "project", &foreign_id);
    fs::write(foreign_dir.join("extra.txt"), "user data").expect("write");
    // ⑤ 空壳：无 home/。
    fs::create_dir_all(ws.join("agents").join("board").join(&shell_id)).expect("mkdir shell");
    // ⑥ 形态不受控：非 32hex 目录名。
    put_tree(&ws, "im", "zz-not-hex");
    // ⑦ 扁平位（拍板 4 原地承诺）：不进射程。
    let flat = ws.join("agents").join(&flat_id);
    fs::create_dir_all(flat.join("home")).expect("mkdir flat");
    // ⑧ 无 home 字段的 legacy meta：计入份数、不贡献引用。
    put_meta(&ws, "legacy", r#"{"key":"agent:main:session:x"}"#);

    let report = audit_scan(&ws);
    assert_eq!(
        report.meta_count, 3,
        "live meta 份数（live+drift+legacy 宽松解析）"
    );

    let clean = find(&report, "chat", &clean_id).expect("干净孤儿必须列出");
    assert!(clean.deletable, "干净孤儿 = 可删除");
    assert!(clean.size_bytes > 0, "列单带尺寸");

    assert!(
        find(&report, "chat", &live_id).is_none(),
        "有锚活树连列都不列"
    );

    let drift = find(&report, "chat", &drift_id).expect("锚漂移必须列出");
    assert!(
        !drift.deletable && drift.note.contains("锚漂移"),
        "只列不删 + 注记漂移"
    );

    let foreign = find(&report, "project", &foreign_id).expect("外来内容必须列出");
    assert!(
        !foreign.deletable && foreign.note.contains("extra.txt"),
        "注记带外来文件名"
    );

    let shell = find(&report, "board", &shell_id).expect("空壳必须列出");
    assert!(
        !shell.deletable && shell.note.contains("home"),
        "空壳注记指向无 home/"
    );

    let uncontrolled = find(&report, "im", "zz-not-hex").expect("不受控 id 必须列出");
    assert!(!uncontrolled.deletable && uncontrolled.note.contains("不受控"));

    assert!(
        find(&report, "chat", &flat_id).is_none()
            && report
                .clean
                .iter()
                .chain(report.flagged.iter())
                .all(|e| e.id != flat_id),
        "扁平位 agents/{{hex}}/home 永不进射程（拍板 4）"
    );
}

#[test]
fn scan_without_agents_root_is_zero_orphans() {
    let (_tmp, ws) = audit_home();
    let report = audit_scan(&ws);
    assert_eq!(report.meta_count, 0);
    assert!(
        report.clean.is_empty() && report.flagged.is_empty(),
        "根不存在 = 诚实静默"
    );
}

#[test]
fn scan_anchored_only_workspace_reports_zero_orphans() {
    let (_tmp, ws) = audit_home();
    let live_id = hex_id('b');
    put_tree(&ws, "cluster", &live_id);
    put_meta(
        &ws,
        "w",
        &format!(r#"{{"home_agent_id":"{live_id}","home_type":"cluster"}}"#),
    );
    let report = audit_scan(&ws);
    assert!(report.clean.is_empty() && report.flagged.is_empty());
}

#[test]
fn delete_removes_clean_orphans_and_empty_type_shell_only() {
    let (tmp, ws) = audit_home();
    let clean_id = hex_id('a');
    let live_id = hex_id('b');
    let drift_id = hex_id('c');
    // 干净孤儿独占 acp 段（删除后类型根空壳应被摘除）。
    put_tree(&ws, "acp", &clean_id);
    // chat 段混居：有锚活树 + 锚漂移（都不许动）。
    put_tree(&ws, "chat", &live_id);
    put_meta(
        &ws,
        "live",
        &format!(r#"{{"home_agent_id":"{live_id}","home_type":"chat"}}"#),
    );
    put_tree(&ws, "chat", &drift_id);
    put_meta(
        &ws,
        "drift",
        &format!(r#"{{"home_agent_id":"{drift_id}","home_type":"project"}}"#),
    );

    run_audit(tmp.path(), true, true).expect("delete+yes 必须成功");

    assert!(
        !ws.join("agents").join("acp").exists(),
        "孤儿树删除 + 空壳类型根摘除"
    );
    assert!(ws.join("agents").join("chat").is_dir(), "chat 根混居不摘");
    assert!(
        ws.join("agents")
            .join("chat")
            .join(&live_id)
            .join("home")
            .is_dir(),
        "有锚活树原样保留"
    );
    assert!(
        ws.join("agents")
            .join("chat")
            .join(&drift_id)
            .join("home")
            .is_dir(),
        "锚漂移只列不删（人工裁决面）"
    );
}

#[test]
fn delete_without_yes_is_loud_refusal() {
    let (tmp, ws) = audit_home();
    put_tree(&ws, "chat", &hex_id('a'));
    let err = run_audit(tmp.path(), true, false).expect_err("--delete 缺 --yes 必须 loud 拒绝");
    assert!(
        err.to_string().contains("--yes"),
        "拒绝文案指引两段式: {err}"
    );
    assert!(ws.join("agents").join("chat").is_dir(), "拒绝路径零副作用");
    // 列单模式（无 delete）：Ok 且零删除。
    run_audit(tmp.path(), false, false).expect("列单模式必须成功");
    assert!(ws.join("agents").join("chat").join(hex_id('a')).is_dir());
}

// ---------------------------------------------------------------------------
// BUG-20261212-066：目录 symlink 不进候选（跟随链接纪律，R6010 同族）
// ---------------------------------------------------------------------------

/// 双平台建目录 symlink（Windows 无特权/开发者模式时失败）；false = 调用
/// 方诚实 SKIP。
#[cfg(windows)]
fn create_dir_symlink(target: &Path, link: &Path) -> bool {
    std::os::windows::fs::symlink_dir(target, link).is_ok()
}

#[cfg(unix)]
fn create_dir_symlink(target: &Path, link: &Path) -> bool {
    std::os::unix::fs::symlink(target, link).is_ok()
}

/// 目录 symlink 曾被跟随语义的 `is_dir()` 放进候选：内容穿链接读到的是
/// 目标数据（外来数据当分类依据），恰 home/ 形态的目标会被判成可删除
/// 孤儿——删除面 std 不穿链接只摘链接本体，分类与被删对象错位。根修后
/// `DirEntry::file_type()`（不解引用）过滤：symlink 条目与平铺文件同待遇
/// 不进射程（clean/flagged 均不出现）。
#[test]
fn audit_scan_skips_dir_symlinks_under_typed_roots() {
    let (_tmp, ws) = audit_home();
    // 真孤儿（对照臂）：受控 id + 恰 home/ 树 + 零引用 → clean
    put_tree(&ws, "chat", &hex_id('a'));
    // symlink 目标：恰 home/ 形态（放八根外，不参与分类；内容只有 home/）
    let target = ws.join("cache").join("symtarget");
    fs::create_dir_all(target.join("home").join("llm")).expect("mkdir target");
    fs::write(target.join("home").join("llm").join("req.md"), "x").expect("write target");
    // 链接条目：受控 id 形态的目录链接
    let link = ws.join("agents").join("chat").join(hex_id('c'));
    if !create_dir_symlink(&target, &link) {
        eprintln!("SKIP: 本机无 symlink 目录特权（Windows 需开发者模式/管理员）");
        return;
    }

    let report = audit_scan(&ws);
    let all_ids: Vec<&str> = report
        .clean
        .iter()
        .chain(report.flagged.iter())
        .map(|e| e.id.as_str())
        .collect();
    assert!(
        !all_ids.contains(&hex_id('c').as_str()),
        "symlink 条目必须不进候选（clean∪flagged 均不含）: {all_ids:?}"
    );
    assert!(
        report.clean.iter().any(|e| e.id == hex_id('a')),
        "真孤儿对照臂必须在 clean: {:?}",
        report
            .clean
            .iter()
            .map(|e| (&e.type_segment, &e.id))
            .collect::<Vec<_>>()
    );
}
