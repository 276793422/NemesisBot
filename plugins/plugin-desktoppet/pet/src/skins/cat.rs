//! cat：通用人形装配路径皮肤（build_humanoid）。

use super::{build_humanoid, look, rgb, HUMAN_ACTIONS, WORK_HUMAN};
use crate::model::{root_params_human, AltShape};
use crate::skins::{EyeKind, PartColors, SkinDef};

/// 皮肤定义（配色/几何照抄原 scheme 表，逐位不变）。
pub const SKIN: SkinDef = SkinDef {
    id: "cat",
    name: "像素猫",
    colors: PartColors {
        skin: rgb(0xe2953f),
        hair: rgb(0xe2953f),
        shirt: rgb(0xe2953f),
        pants: rgb(0xc97f33),
        shoes: rgb(0xf7e6c4),
        eye: rgb(0x9ac268), // 绿色眼底
    },
    appearance: look(EyeKind::Slit, false, false, true, true, false, false),
    build: build_humanoid,
    root_base: root_params_human,
    actions: HUMAN_ACTIONS,
    work_geo: WORK_HUMAN,
    walk_alt: AltShape::Jet,
    dance_default: None,
    office_say: None,
    vehicle_morph: false,
    bonfire_always: false,
};
