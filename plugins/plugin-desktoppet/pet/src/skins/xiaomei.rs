//! xiaomei：通用人形装配路径皮肤（build_humanoid）。

use super::{build_humanoid, look, rgb, HUMAN_ACTIONS, WORK_HUMAN};
use crate::model::{root_params_human, AltShape};
use crate::skins::{EyeKind, PartColors, SkinDef};

/// 皮肤定义（配色/几何照抄原 scheme 表，逐位不变）。
pub const SKIN: SkinDef = SkinDef {
    id: "xiaomei",
    name: "小美",
    colors: PartColors {
        skin: rgb(0xf2cba3),
        hair: rgb(0x8a4b2a),
        shirt: rgb(0xe784ab),
        pants: rgb(0xa05ac4),
        shoes: rgb(0xc2496a),
        eye: rgb(0x2a4a9a),
    },
    appearance: look(EyeKind::Round, true, true, false, false, false, false),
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
