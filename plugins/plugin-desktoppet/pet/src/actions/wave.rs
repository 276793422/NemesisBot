//! 姿势预设·打招呼（注册于 POSE_FX 表 "wave"）。

use crate::model::Joints;

// 打招呼：右臂高举挥动，左臂归零（前伸臂压下）
pub(crate) fn wave(j: &mut Joints, _ph: f32, osc: &dyn Fn(f32) -> f32) {
    j.arm_roll_r = 2.4 + 0.4 * osc(4.0);
    j.arm_pitch_l = 0.0;
    j.arm_pitch_r = 0.0;
}
