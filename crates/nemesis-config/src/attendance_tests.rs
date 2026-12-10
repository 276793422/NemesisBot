//! [`BoardAttendanceConfig`] 人工触点考勤配置测试：serde 缺省铁律
//! （缺键不炸全按默认）/ mode 归一（大小写不敏感 / 空串=unattended /
//! 未知值 loud 拒绝不静默纠偏）/ kind 等待窗映射 / roundtrip 保留。

use crate::{AttendanceMode, BoardAttendanceConfig, BoardFlagConfig};

#[test]
fn missing_section_defaults() {
    let cfg: BoardFlagConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(cfg.attendance, BoardAttendanceConfig::default());
    assert_eq!(cfg.attendance.mode, "unattended");
    assert_eq!(cfg.attendance.spec_timeout_secs, 43_200);
    assert_eq!(cfg.attendance.prototype_timeout_secs, 14_400);
    assert_eq!(cfg.attendance.criteria_timeout_secs, 43_200);
    assert_eq!(cfg.attendance.veto_max_rounds, 2);
    assert_eq!(cfg.attendance.blocking_cap_secs, 259_200);
}

#[test]
fn explicit_values_roundtrip() {
    let cfg: BoardFlagConfig = serde_json::from_str(
        r#"{"attendance":{"mode":"checkpoint","spec_timeout_secs":60,
            "prototype_timeout_secs":30,"veto_max_rounds":5,"blocking_cap_secs":0}}"#,
    )
    .unwrap();
    assert_eq!(cfg.attendance.mode, "checkpoint");
    assert_eq!(cfg.attendance.spec_timeout_secs, 60);
    assert_eq!(cfg.attendance.prototype_timeout_secs, 30);
    assert_eq!(cfg.attendance.veto_max_rounds, 5);
    assert_eq!(cfg.attendance.blocking_cap_secs, 0);
    // roundtrip：typed 保存不丢键。
    let back: BoardAttendanceConfig =
        serde_json::from_str(&serde_json::to_string(&cfg.attendance).unwrap()).unwrap();
    assert_eq!(back, cfg.attendance);
}

#[test]
fn mode_parse_normalization() {
    assert_eq!(
        AttendanceMode::parse("unattended"),
        Ok(AttendanceMode::Unattended)
    );
    assert_eq!(
        AttendanceMode::parse("Checkpoint"),
        Ok(AttendanceMode::Checkpoint)
    );
    // 空串 = 未配置 = 默认态无人值守。
    assert_eq!(AttendanceMode::parse(""), Ok(AttendanceMode::Unattended));
    assert_eq!(AttendanceMode::parse("  "), Ok(AttendanceMode::Unattended));
    // 未知值 loud 拒绝。
    let err = AttendanceMode::parse("strict").unwrap_err();
    assert!(err.contains("unattended | checkpoint"), "{err}");
    assert_eq!(
        serde_json::from_str::<BoardAttendanceConfig>(r#"{"mode":"strict"}"#)
            .unwrap()
            .normalized_mode()
            .unwrap_err(),
        err
    );
}

#[test]
fn timeout_secs_by_kind() {
    let cfg = BoardAttendanceConfig::default();
    assert_eq!(cfg.timeout_secs_for("spec"), 43_200);
    assert_eq!(cfg.timeout_secs_for("prototype"), 14_400);
    // 标准确认窗（批 3）：与规格窗同档 12h。
    assert_eq!(cfg.timeout_secs_for("criteria"), 43_200);
    // 未知 kind 回落 spec 窗（值域在类型层保证，此处是纵深防御）。
    assert_eq!(cfg.timeout_secs_for(""), 43_200);
}

// ---- 无人值守自动放行闸（BUG 2026-12-03）----

#[test]
fn unattended_auto_approve_default_true_and_missing_key_defaults() {
    // 默认 true（无人值守默认态 axiom：装好即全自动）。
    assert!(BoardAttendanceConfig::default().unattended_auto_approve);
    // serde 缺键 = 默认（老配置零迁移）。
    let cfg: BoardAttendanceConfig = serde_json::from_str("{}").unwrap();
    assert!(cfg.unattended_auto_approve);
    // 显式 false 落盘 roundtrip 保留。
    let cfg: BoardAttendanceConfig =
        serde_json::from_str(r#"{"unattended_auto_approve":false}"#).unwrap();
    assert!(!cfg.unattended_auto_approve);
    let back: BoardAttendanceConfig =
        serde_json::from_str(&serde_json::to_string(&cfg).unwrap()).unwrap();
    assert!(!back.unattended_auto_approve);
}

#[test]
fn resolve_unattended_pure_issue_overrides_project_overrides_global() {
    let cfg = BoardAttendanceConfig::default(); // mode 默认 unattended
    // 单据显式旗标最高（true/false 都直接采纳）。
    assert_eq!(cfg.resolve_unattended_pure(Some(true), None), Ok(true));
    assert_eq!(cfg.resolve_unattended_pure(Some(false), None), Ok(false));
    assert_eq!(
        cfg.resolve_unattended_pure(Some(false), Some(true)),
        Ok(false),
        "单据旗标压项目旗标"
    );
    // 项目旗标次之。
    assert_eq!(cfg.resolve_unattended_pure(None, Some(true)), Ok(true));
    assert_eq!(cfg.resolve_unattended_pure(None, Some(false)), Ok(false));
    // 双缺 = 全局 mode 裁决（默认态 = unattended = true）。
    assert_eq!(cfg.resolve_unattended_pure(None, None), Ok(true));
    // 全局 checkpoint 模式 = 非无人值守。
    let checkpoint = BoardAttendanceConfig {
        mode: "checkpoint".into(),
        ..BoardAttendanceConfig::default()
    };
    assert_eq!(checkpoint.resolve_unattended_pure(None, None), Ok(false));
    // mode 非法 = Err 透传（调用方裁决——宁多弹卡不静默放行）。
    let bad = BoardAttendanceConfig {
        mode: "strict".into(),
        ..BoardAttendanceConfig::default()
    };
    assert!(bad.resolve_unattended_pure(None, None).is_err());
    // 非法 mode 但单据/项目显式旗标在场 = 旗标仍然说话（不被全局脏值劫持）。
    assert_eq!(bad.resolve_unattended_pure(Some(true), None), Ok(true));
}
