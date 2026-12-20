//! alan：通用人形装配路径皮肤（build_humanoid）。

use super::{build_humanoid, look, rgb, HUMAN_ACTIONS, WORK_HUMAN};
use crate::model::{root_params_human, AltShape};
use crate::skins::{EyeKind, PartColors, SkinDef};

/// 皮肤定义（配色/几何照抄原 scheme 表，逐位不变）。
pub const SKIN: SkinDef = SkinDef {
    id: "alan",
    name: "阿蓝",
    colors: PartColors {
        skin: rgb(0xf2cba3),
        hair: rgb(0x2b4a8a),
        shirt: rgb(0x3a7bd5),
        pants: rgb(0x2c3e50),
        shoes: rgb(0x455a75),
        eye: rgb(0x2a6a5a),
    },
    appearance: look(EyeKind::Round, false, false, false, false, false, false),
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
