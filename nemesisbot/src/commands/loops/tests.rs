//! BUG-20261202-048 回归锁：loops CLI `update` 子命令
//! （BUG-20261202-042 交付时零测试覆盖）。钉死与 WSAPI loops.update
//! 同源的语义：goal trim 后空=未提供、超长 loud 拒绝、预算按字段合并
//! （缺席保留现值 / 显式 0=不限）、无可更新字段拒绝、id 不存在诚实报错。

use super::cmd_update;
use nemesis_loop::{LoopState, MAX_TEXT_CHARS, load_loop, save_loop};

/// 布置已知预算基线（10/3600/500），逐字段断言合并行为。
fn setup_state(dir: &std::path::Path) {
    let mut st = LoopState::new(
        "l1".into(),
        "old goal".into(),
        "agent:main:session:x".into(),
        1_000,
    );
    st.budget.max_turns_total = 10;
    st.budget.wall_clock_budget_secs = 3_600;
    st.budget.max_tokens = 500;
    save_loop(dir, &st).expect("seed state");
}

#[test]
fn update_merges_fields_and_zero_means_unlimited() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let dir = tmp.path();
    setup_state(dir);
    cmd_update(dir, "l1", Some("  新目标  ".into()), Some(5), None, Some(0))
        .expect("update 应成功");
    let st = load_loop(dir, "l1").expect("load").expect("exists");
    assert_eq!(st.goal, "新目标", "goal 应 trim 后写入");
    assert_eq!(st.budget.max_turns_total, 5, "显式值覆盖现值");
    assert_eq!(st.budget.wall_clock_budget_secs, 3_600, "缺席字段保留现值");
    assert_eq!(st.budget.max_tokens, 0, "显式 0 = 刻意设为不限");
}

#[test]
fn update_overlong_goal_is_loudly_rejected() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let dir = tmp.path();
    setup_state(dir);
    let long = "字".repeat(MAX_TEXT_CHARS + 1);
    let err = cmd_update(dir, "l1", Some(long), None, None, None).unwrap_err();
    assert!(err.to_string().contains("超长"), "实际: {err}");
    // 拒绝后状态不被写坏。
    let st = load_loop(dir, "l1").expect("load").expect("exists");
    assert_eq!(st.goal, "old goal");
}

#[test]
fn update_whitespace_only_goal_counts_as_absent() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let dir = tmp.path();
    setup_state(dir);
    let err = cmd_update(dir, "l1", Some("   ".into()), None, None, None).unwrap_err();
    assert!(err.to_string().contains("无可更新字段"), "实际: {err}");
}

#[test]
fn update_with_no_fields_bails() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let dir = tmp.path();
    setup_state(dir);
    let err = cmd_update(dir, "l1", None, None, None, None).unwrap_err();
    assert!(err.to_string().contains("无可更新字段"), "实际: {err}");
}

#[test]
fn update_missing_id_errors_honestly() {
    let tmp = tempfile::TempDir::new().expect("tmpdir");
    let dir = tmp.path();
    setup_state(dir);
    let err = cmd_update(dir, "l404", Some("g".into()), None, None, None).unwrap_err();
    assert!(err.to_string().contains("不存在"), "实际: {err}");
}
