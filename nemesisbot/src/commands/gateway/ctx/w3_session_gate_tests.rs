//! （2026-10-25 加固）：`cron_parent_session_exists`
//! 单测——磁盘三臂（sessions json ∨ session_logs jsonl ∨ 锚 meta）任一
//! 在场即存在；全 miss = 已删除（触发 pause 的判据）；文件名消毒与写入方
//! 同源。
//!
//! 独立测试文件（仓库纪律：生产文件只留声明行）。纯磁盘函数——临时 home
//! 下造文件即测，无进程单例纠缠。臂3（v3 批次 6 双根聚合，D20）：树会话
//! 记录面在 typed 树内，平面双臂双 miss，唯锚 meta 恒平面位；meta 单独
//! 在场（create 后未言）同样判存在——闸只防「已删会话复活」。

use super::cron_parent_session_exists;
use std::path::PathBuf;

/// 临时 home（workspace 骨架自建），返回 (guard, home)。
fn temp_home(tag: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join(format!(".nemesisbot_{tag}"));
    std::fs::create_dir_all(home.join("workspace")).unwrap();
    (dir, home)
}

fn safe(key: &str) -> String {
    nemesis_utils::sanitize::sanitize_path_segment(key)
}

#[test]
fn exists_when_sessions_json_present() {
    let (_g, home) = temp_home("json");
    let key = "agent:main:session:abc";
    let json = crate::common::sessions_dir(&home).join(format!("{}.json", safe(key)));
    std::fs::create_dir_all(json.parent().unwrap()).unwrap();
    std::fs::write(&json, "{}").unwrap();
    assert!(cron_parent_session_exists(&home, key));
}

#[test]
fn exists_when_chat_log_jsonl_present() {
    let (_g, home) = temp_home("jsonl");
    let key = "agent:main:session:def";
    let log_dir = nemesis_path::resolve_session_logs_dir_in_workspace(&home.join("workspace"));
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(log_dir.join(format!("{}.jsonl", safe(key))), "").unwrap();
    assert!(cron_parent_session_exists(&home, key));
}

#[test]
fn exists_when_anchor_meta_present_tree_session() {
    // v3 批次 6（D20 回归锁）：树会话（记录面全在 typed 树内，平面 store
    // json 与平面 jsonl 双 miss）靠锚 meta 臂存活——批次 6 前本形态被误判
    // 已删，cron job 被自动暂停（真实后果非 UI 瑕疵）。meta 单独在场
    // （create 后未言、树未物化）同样判存在。
    let (_g, home) = temp_home("tree");
    let key = "agent:main:session:tree1";
    let log_dir = nemesis_path::resolve_session_logs_dir_in_workspace(&home.join("workspace"));
    std::fs::create_dir_all(&log_dir).unwrap();
    std::fs::write(
        log_dir.join(format!("{}.meta.json", safe(key))),
        r#"{"key":"agent:main:session:tree1","home_agent_id":"cccccccccccccccccccccccccccccccc","home_type":"chat"}"#,
    )
    .unwrap();
    assert!(
        cron_parent_session_exists(&home, key),
        "锚 meta 在场 = 会话未删（树会话唯一平面资产）"
    );
}

#[test]
fn missing_when_both_files_absent() {
    let (_g, home) = temp_home("gone");
    assert!(!cron_parent_session_exists(
        &home,
        "agent:main:session:deleted"
    ));
}

#[test]
fn sanitization_matches_writers() {
    // 复合键含 `/`：消毒与 chat_log 写入方同源——含 `/` 的键落消毒后的
    // 平面名（不建嵌套目录）；两臂都用同一 safe 名。
    let (_g, home) = temp_home("sanitize");
    let key = "node-x/agent:main:session:p1";
    let json = crate::common::sessions_dir(&home).join(format!("{}.json", safe(key)));
    std::fs::create_dir_all(json.parent().unwrap()).unwrap();
    std::fs::write(&json, "{}").unwrap();
    assert!(cron_parent_session_exists(&home, key), "消毒名命中 json 臂");
    // 不同键消毒名不同 → 不跨键误判存在。
    assert!(!cron_parent_session_exists(
        &home,
        "node-x/agent:main:session:p2"
    ));
}
