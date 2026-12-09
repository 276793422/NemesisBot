//! 无人值守自动放行守卫单测（可注入核心 `arm_with_state` 驱动，零全局槽
//! 依赖——`arm()` 全局包装只有 3 行委托，接缝由 gateway 装配面覆盖）。

use std::sync::Arc;

use super::UnattendedApprovalGuard;
use nemesis_security::session_allow_all::SessionAllowAllState;

fn fresh_state() -> Arc<SessionAllowAllState> {
    Arc::new(SessionAllowAllState::new())
}

#[test]
fn arm挂放行_drop摘除_审计臂可见() {
    let state = fresh_state();
    assert!(!state.check("board_dispatch/T1"), "arm 前未放行");

    let guard = UnattendedApprovalGuard::arm_with_state(&state, "board_dispatch/T1")
        .expect("空槽有守卫必须挂上");
    assert!(
        state.check("board_dispatch/T1"),
        "arm 后 auditor check 必须命中"
    );
    drop(guard);
    assert!(
        !state.check("board_dispatch/T1"),
        "Drop 后必须摘除（任务窗生灭）"
    );
}

#[test]
fn 用户已手工启用_不接管不摘除() {
    let state = fresh_state();
    let (user_since, _) = state.set("board_dispatch/T2", true);

    let guard = UnattendedApprovalGuard::arm_with_state(&state, "board_dispatch/T2");
    assert!(guard.is_none(), "用户已接管 = 不接管");
    // since 未被守卫覆盖（set 未被守卫调用）。
    let (_, since, _) = state.status("board_dispatch/T2").expect("条目仍在");
    assert_eq!(since, user_since, "守卫不得覆盖用户条目的 since");
    // 显式摘掉守卫（若有）也应无操作——None 本就无 Drop 体，此处防回归锚。
    assert!(state.check("board_dispatch/T2"), "用户放行态保持");
}

#[test]
fn 任务窗内用户重开_drop失配不删() {
    let state = fresh_state();
    let guard =
        UnattendedApprovalGuard::arm_with_state(&state, "board_dispatch/T3").expect("守卫必须挂上");
    let guard_since = guard.since.clone();
    // 用户在任务窗内手工重开（覆盖 since）。
    let (user_since, _) = state.set("board_dispatch/T3", true);
    assert_ne!(user_since, guard_since, "重开必须换 since");
    drop(guard);
    // since 失配 = 守卫不删用户条目。
    let (enabled, since, _) = state.status("board_dispatch/T3").expect("用户条目不得被摘");
    assert!(enabled, "用户重开的放行态保持");
    assert_eq!(since, user_since, "用户 since 保持");
}

#[test]
fn 任务窗内用户关闭_drop不复活不报错() {
    let state = fresh_state();
    let guard =
        UnattendedApprovalGuard::arm_with_state(&state, "board_dispatch/T4").expect("守卫必须挂上");
    // 用户在任务窗内手工关闭（enabled=false，条目保留 since 不变）。
    state.set("board_dispatch/T4", false);
    drop(guard);
    // status = Some((false, ..)) → 不进摘除臂（remove 一个 disabled 条目
    // 会整条删掉——语义上无害，但守卫按「只摘自己挂的 enabled 条目」收窄）。
    match state.status("board_dispatch/T4") {
        Some((false, _, _)) => {} // 条目保留 = 关闭意志保持
        other => panic!("disabled 条目应保留: {other:?}"),
    }
    assert!(!state.check("board_dispatch/T4"));
}

#[test]
fn 空key_诚实不挂() {
    let state = fresh_state();
    assert!(UnattendedApprovalGuard::arm_with_state(&state, "").is_none());
    assert!(state.enabled_keys().is_empty());
}
