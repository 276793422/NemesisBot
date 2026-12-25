//! robot：通用人形装配路径皮肤（build_humanoid）。

use super::{build_humanoid, look, rgb, HUMAN_ACTIONS, WORK_HUMAN};
use crate::model::{root_params_human, AltShape};
use crate::skins::{EyeKind, PartColors, SkinDef};

/// 皮肤定义（配色/几何照抄原 scheme 表，逐位不变）。
pub const SKIN: SkinDef = SkinDef {
    id: "robot",
    name: "机器人",
    colors: PartColors {
        skin: rgb(0xb3bcc8),
        hair: rgb(0x8e99a8),
        shirt: rgb(0x8e99a8),
        pants: rgb(0x6a7480),
        shoes: rgb(0x49525c),
        eye: rgb(0x45e0ff), // 发光瞳
    },
    appearance: look(EyeKind::Glow, false, false, false, false, true, false),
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
