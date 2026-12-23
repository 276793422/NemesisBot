//! `apply_speed` 双写回归锁。
//!
//! 背景（speed 命令 pet3 原生缺陷）：frame 每帧用 Shared 配置态同步覆盖
//! anim 运行态（`anim.anim_speed = s.anim_speed`），speed 命令若只写 anim
//! 态则效果只活 1 帧——实测 `{"action":"speed","v":2.0}` 回执 ok 但
//! anim_speed 遥测恒 1.0。修复 = Effect::Speed 双写 Shared + anim，
//! 同步变幂等（pet3 app.rs:737+1338 为原生同款缺陷形态）。

use super::*;

#[test]
fn apply_speed_writes_both_truth_sources() {
    let mut shared = crate::server::Shared::default();
    let mut anim_speed = 1.0f32;
    App::apply_speed(&mut shared, &mut anim_speed, 2.0);
    assert!(
        (shared.anim_speed - 2.0).abs() < 1e-6,
        "Shared 配置真相源必须被写（否则下一帧帧同步把命令效果覆盖回）"
    );
    assert!((anim_speed - 2.0).abs() < 1e-6, "anim 运行态必须立即生效");
    // 模拟 frame 每帧同步（anim.anim_speed = s.anim_speed）：修复后必须幂等
    anim_speed = shared.anim_speed;
    assert!(
        (anim_speed - 2.0).abs() < 1e-6,
        "帧同步之后命令效果必须存活（覆盖回 = 回归到只活 1 帧的缺陷形态）"
    );
}

#[test]
fn apply_speed_clamps_to_025_3() {
    let mut shared = crate::server::Shared::default();
    let mut a = 1.0f32;
    App::apply_speed(&mut shared, &mut a, 10.0);
    assert!((a - 3.0).abs() < 1e-6);
    assert!((shared.anim_speed - 3.0).abs() < 1e-6);
    App::apply_speed(&mut shared, &mut a, 0.0);
    assert!((a - 0.25).abs() < 1e-6);
    assert!((shared.anim_speed - 0.25).abs() < 1e-6);
}
