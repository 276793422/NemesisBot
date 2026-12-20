//! 姿势预设·点头（注册于 POSE_FX 表 "nod"）。

use crate::model::Joints;

// 点头：头部叠加振荡（钳在自然范围）
pub(crate) fn nod(j: &mut Joints, _ph: f32, osc: &dyn Fn(f32) -> f32) {
    j.head_pitch = (j.head_pitch + 0.45 * osc(3.0)).clamp(-0.5, 0.5);
}
