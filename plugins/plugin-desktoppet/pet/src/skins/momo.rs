//! momo：通用人形装配路径皮肤（build_humanoid）。

use super::{build_humanoid, look, rgb, HUMAN_ACTIONS, WORK_HUMAN};
use crate::model::{root_params_human, AltShape};
use crate::skins::{EyeKind, PartColors, SkinDef};

/// 皮肤定义（配色/几何照抄原 scheme 表，逐位不变）。
pub const SKIN: SkinDef = SkinDef {
    id: "momo",
    name: "墨墨",
    colors: PartColors {
        skin: rgb(0xd9a066),
        hair: rgb(0x1a1a1e),
        shirt: rgb(0x2e2e38),
        pants: rgb(0x4a4a55),
        shoes: rgb(0x1a1a1e),
        eye: rgb(0x8a5a2a),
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
