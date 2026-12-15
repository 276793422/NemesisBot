//! `GoalsResourceProvider` 单测——会话过滤 / 三态诚实 / 统计口径。
//!
//! 真相源同 resources.rs 头注。夹具走 tempdir 真盘（load_registry 现场读
//! 盘语义），注册表条目用 `GoalEntry::new` 构造后 `save_registry` 落盘。

use super::GoalsResourceProvider;
use crate::state::{GoalCreatedBy, GoalEntry, GoalStatus};
use crate::store::{load_registry, save_registry};
use nemesis_types::resources::{CategoryStatus, GlobalResourceProvider, ResourceCtx};
use std::path::Path;

fn ctx_for<'a>(workspace: &'a Path, session_key: &'a str) -> ResourceCtx<'a> {
    ResourceCtx {
        session_key,
        bare_sid: "s1",
        workspace_root: workspace,
    }
}

fn entry(id: &str, session_key: &str, status: GoalStatus) -> GoalEntry {
    let mut e = GoalEntry::new(
        id.to_string(),
        session_key.to_string(),
        GoalCreatedBy::Human,
        None,
        None,
        1_700_000_000_000,
    );
    e.status = status;
    e
}

#[test]
fn meta_is_goals_label_with_order_79() {
    let p = GoalsResourceProvider;
    let m = p.meta();
    assert_eq!(m.category_id, "goals");
    assert_eq!(m.label, "目标");
    assert_eq!(m.order, 79);
    assert!(!m.transient);
}

#[test]
fn empty_when_registry_file_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let view = GoalsResourceProvider.collect(&ctx_for(tmp.path(), "agent:main:session:s1"));
    assert_eq!(view.status, CategoryStatus::Empty);
    assert_eq!(view.total, 0);
}

#[test]
fn empty_when_no_entry_matches_session() {
    let tmp = tempfile::tempdir().unwrap();
    save_registry(
        tmp.path(),
        &[entry("G1", "agent:main:session:other", GoalStatus::Active)],
    )
    .unwrap();
    let view = GoalsResourceProvider.collect(&ctx_for(tmp.path(), "agent:main:session:s1"));
    assert_eq!(view.status, CategoryStatus::Empty);
}

#[test]
fn ok_view_filters_by_session_and_counts_active() {
    let tmp = tempfile::tempdir().unwrap();
    save_registry(
        tmp.path(),
        &[
            entry("G1", "agent:main:session:s1", GoalStatus::Active),
            entry("G2", "agent:main:session:s1", GoalStatus::Done),
            entry("G3", "agent:main:session:other", GoalStatus::Active),
        ],
    )
    .unwrap();
    let view = GoalsResourceProvider.collect(&ctx_for(tmp.path(), "agent:main:session:s1"));
    assert_eq!(view.status, CategoryStatus::Ok);
    assert_eq!(view.total, 2);
    assert_eq!(view.summary["active"], 1); // done 是终态不计 → 只剩 G1
    let goals = view.summary["goals"].as_array().unwrap();
    assert_eq!(goals.len(), 2);
    assert_eq!(goals[0]["id"], "G1");
    assert_eq!(goals[0]["status"], "active");
    assert_eq!(goals[0]["created_by"], "human");
    assert_eq!(goals[1]["status"], "done");
}

#[test]
fn done_is_not_counted_active_and_blocked_carries_note() {
    let tmp = tempfile::tempdir().unwrap();
    let mut blocked = entry("G1", "agent:main:session:s1", GoalStatus::Blocked);
    blocked.blocked_code = Some("round-limit".to_string());
    blocked.blocked_message = Some("轮数预算耗尽".to_string());
    save_registry(
        tmp.path(),
        &[
            blocked,
            entry("G2", "agent:main:session:s1", GoalStatus::Done),
        ],
    )
    .unwrap();
    let view = GoalsResourceProvider.collect(&ctx_for(tmp.path(), "agent:main:session:s1"));
    assert_eq!(view.status, CategoryStatus::Ok);
    // active 只数非终态（blocked 非终态、done 终态）→ 1。
    assert_eq!(view.summary["active"], 1);
    let goals = view.summary["goals"].as_array().unwrap();
    assert_eq!(goals[0]["blocked_code"], "round-limit");
    assert_eq!(goals[0]["blocked_message"], "轮数预算耗尽");
    assert_eq!(goals[1]["status"], "done");
}

#[test]
fn truncated_window_reports_omitted() {
    let tmp = tempfile::tempdir().unwrap();
    let entries: Vec<GoalEntry> = (0..7)
        .map(|i| {
            entry(
                &format!("G{i}"),
                "agent:main:session:s1",
                GoalStatus::Active,
            )
        })
        .collect();
    save_registry(tmp.path(), &entries).unwrap();
    let view = GoalsResourceProvider.collect(&ctx_for(tmp.path(), "agent:main:session:s1"));
    assert_eq!(view.status, CategoryStatus::Ok);
    assert_eq!(view.total, 7);
    assert_eq!(view.summary["omitted"], 2); // 7 - 5 行窗口
    assert_eq!(view.summary["goals"].as_array().unwrap().len(), 5);
}

#[test]
fn corrupted_registry_is_unavailable_not_silent() {
    let tmp = tempfile::tempdir().unwrap();
    let path = crate::store::registry_path(tmp.path());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "not json at all").unwrap();
    let view = GoalsResourceProvider.collect(&ctx_for(tmp.path(), "agent:main:session:s1"));
    match view.status {
        CategoryStatus::Unavailable { reason } => assert!(reason.contains("注册表读取失败")),
        other => panic!("expected unavailable, got {other:?}"),
    }
}

#[test]
fn registry_roundtrip_matches_provider_filter() {
    // 与 load_registry 对账：provider 的过滤输入就是注册表现场读盘——
    // 落盘后再读，session 键精确相等才命中（防未来键形态漂移静默漏行）。
    let tmp = tempfile::tempdir().unwrap();
    save_registry(
        tmp.path(),
        &[entry("G9", "agent:main:session:s1", GoalStatus::Active)],
    )
    .unwrap();
    let loaded = load_registry(tmp.path()).unwrap();
    assert_eq!(loaded.len(), 1);
    assert_eq!(loaded[0].session_key, "agent:main:session:s1");
    let view = GoalsResourceProvider.collect(&ctx_for(tmp.path(), "agent:main:session:s1"));
    assert_eq!(view.total, 1);
}
