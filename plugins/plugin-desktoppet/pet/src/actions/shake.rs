//! 姿势预设·摇头（注册于 POSE_FX 表 "shake"）。

use crate::model::Joints;

// 摇头：头部叠加振荡（钳在自然范围）
pub(crate) fn shake(j: &mut Joints, _ph: f32, osc: &dyn Fn(f32) -> f32) {
    j.head_yaw = (j.head_yaw + 0.55 * osc(3.0)).clamp(-0.8, 0.8);
}
