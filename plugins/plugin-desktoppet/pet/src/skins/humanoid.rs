//! 通用人形装配适配器：build_boxes 只产盒（无三角），包成统一装配签名。

use super::{Appearance, PartColors};
use crate::model::{build_boxes, BoxDef, Pose, TriJ};

/// 通用人形装配适配器：build_boxes 只产盒（无三角），包成统一装配签名。
pub fn build_humanoid(p: &Pose, colors: &PartColors, app: &Appearance) -> (Vec<BoxDef>, Vec<TriJ>) {
    (build_boxes(p, colors, app), Vec::new())
}
