use super::*;
use crate::models::ProjectStatus;

#[test]
fn same_state_is_never_a_transition() {
    for s in [
        ProjectStatus::Active,
        ProjectStatus::PendingConfirm,
        ProjectStatus::InProgress,
        ProjectStatus::Completed,
        ProjectStatus::Archived,
    ] {
        assert!(!can_transition(s, s));
        assert!(validate_transition(s, s).is_err());
    }
}

#[test]
fn legal_transitions_exhaustive() {
    // 主链 + 归档旁路 + 重开 + 预留回退 + 方案确认环节（确认/放弃/归档重开对称恢复）。
    let legal = [
        (ProjectStatus::Active, ProjectStatus::InProgress),
        (ProjectStatus::Active, ProjectStatus::Archived),
        (ProjectStatus::PendingConfirm, ProjectStatus::Active),
        (ProjectStatus::PendingConfirm, ProjectStatus::Archived),
        (ProjectStatus::InProgress, ProjectStatus::Completed),
        (ProjectStatus::InProgress, ProjectStatus::Archived),
        (ProjectStatus::Completed, ProjectStatus::Archived),
        (ProjectStatus::Completed, ProjectStatus::InProgress),
        (ProjectStatus::Archived, ProjectStatus::Active),
        (ProjectStatus::Archived, ProjectStatus::PendingConfirm),
    ];
    for (from, to) in legal {
        assert!(can_transition(from, to), "{from:?} → {to:?} 应合法");
        assert!(validate_transition(from, to).is_ok());
    }
}

#[test]
fn illegal_transitions_exhaustive() {
    // 全笛卡尔积减去合法集与同态，其余全部非法。
    let all = [
        ProjectStatus::Active,
        ProjectStatus::PendingConfirm,
        ProjectStatus::InProgress,
        ProjectStatus::Completed,
        ProjectStatus::Archived,
    ];
    let legal: Vec<(ProjectStatus, ProjectStatus)> = vec![
        (ProjectStatus::Active, ProjectStatus::InProgress),
        (ProjectStatus::Active, ProjectStatus::Archived),
        (ProjectStatus::PendingConfirm, ProjectStatus::Active),
        (ProjectStatus::PendingConfirm, ProjectStatus::Archived),
        (ProjectStatus::InProgress, ProjectStatus::Completed),
        (ProjectStatus::InProgress, ProjectStatus::Archived),
        (ProjectStatus::Completed, ProjectStatus::Archived),
        (ProjectStatus::Completed, ProjectStatus::InProgress),
        (ProjectStatus::Archived, ProjectStatus::Active),
        (ProjectStatus::Archived, ProjectStatus::PendingConfirm),
    ];
    for &from in &all {
        for &to in &all {
            if from == to || legal.contains(&(from, to)) {
                continue;
            }
            assert!(!can_transition(from, to), "{from:?} → {to:?} 应非法");
            assert!(validate_transition(from, to).is_err());
        }
    }
}

#[test]
fn pending_confirm_semantics_are_pinned() {
    // 方案确认环节语义钉死（requirement-dev 批1）：确认 → active（放行
    // 拆解）、放弃 → archived；驳回重起草是状态内动作不走转移表——
    // pending_confirm → in_progress/completed 直接越环节，一律拒绝。
    assert!(can_transition(
        ProjectStatus::PendingConfirm,
        ProjectStatus::Active
    ));
    assert!(can_transition(
        ProjectStatus::PendingConfirm,
        ProjectStatus::Archived
    ));
    assert!(!can_transition(
        ProjectStatus::PendingConfirm,
        ProjectStatus::InProgress
    ));
    assert!(!can_transition(
        ProjectStatus::PendingConfirm,
        ProjectStatus::Completed
    ));
    // 进入本态不走转移表（create_project 按 project_type 分派初始状态），
    // 唯一例外 = 归档重开的对称恢复（Archived → PendingConfirm：方案确认
    // 环节归档的项目恢复回原位；语义守卫在 update_project）。
    for from in [
        ProjectStatus::Active,
        ProjectStatus::InProgress,
        ProjectStatus::Completed,
    ] {
        assert!(!can_transition(from, ProjectStatus::PendingConfirm));
    }
    assert!(can_transition(
        ProjectStatus::Archived,
        ProjectStatus::PendingConfirm
    ));
}

#[test]
fn error_messages_are_actionable() {
    let err = validate_transition(ProjectStatus::Archived, ProjectStatus::Completed).unwrap_err();
    assert!(err.contains("archived"), "报错应含当前状态：{err}");
    assert!(err.contains("completed"), "报错应含目标状态：{err}");
    assert!(
        err.contains(ProjectStatus::Archived.allowed_targets()),
        "报错应含合法目标集提示：{err}"
    );
    let same = validate_transition(ProjectStatus::Active, ProjectStatus::Active).unwrap_err();
    assert!(same.contains("已处于 active"), "同态报错文案：{same}");
    // 新状态的目标集提示进报错（确认/放弃语义可读）。
    let pc =
        validate_transition(ProjectStatus::PendingConfirm, ProjectStatus::InProgress).unwrap_err();
    assert!(
        pc.contains(ProjectStatus::PendingConfirm.allowed_targets()),
        "pending_confirm 报错应含目标集提示：{pc}"
    );
}

#[test]
fn status_str_roundtrip() {
    for s in [
        ProjectStatus::Active,
        ProjectStatus::PendingConfirm,
        ProjectStatus::InProgress,
        ProjectStatus::Completed,
        ProjectStatus::Archived,
    ] {
        assert_eq!(ProjectStatus::from_str(s.as_str()), Some(s));
        assert_eq!(s.to_string(), s.as_str());
    }
    // serde 词形与 as_str 一致（落库/前端同形）。
    let json = serde_json::to_string(&ProjectStatus::InProgress).unwrap();
    assert_eq!(json, "\"in_progress\"");
    let pc = serde_json::to_string(&ProjectStatus::PendingConfirm).unwrap();
    assert_eq!(pc, "\"pending_confirm\"");
    // 词表常量覆盖全部变体（提示文案同源——漏新状态在这里红）。
    for s in [
        ProjectStatus::Active,
        ProjectStatus::PendingConfirm,
        ProjectStatus::InProgress,
        ProjectStatus::Completed,
        ProjectStatus::Archived,
    ] {
        assert!(
            ProjectStatus::ALL_STATUS_VALUES.contains(&s.as_str()),
            "ALL_STATUS_VALUES 缺 {s}"
        );
    }
    assert_eq!(ProjectStatus::ALL_STATUS_VALUES.len(), 5);
}
