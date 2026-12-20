//! 夜刀（lolita）：哥特萝莉塔（眼罩邪王真眼+双马尾+42 蕾丝齿蛋糕裙；跑车变形 SeatCh 烘焙）。

use super::{plain, rgb, Appearance, EyeKind, PartColors, SkinDef, HUMAN_ACTIONS, WORK_HUMAN};
use crate::actions::dance_phases;
use crate::model::{
    drag_yaw, face, jmat, joints, jump_squash, over_yaw_extra, shape_amount, work_phases, AltShape,
    BoxDef, FaceP, Pose, RootParams, TriJ, MOUTH,
};
use glam::{Mat4, Quat, Vec3};

// ---- 烘焙装配宏（lolita 专用：同骨架几何，push 前过 bake_*/SeatCh 通道
//      ——跑车变形时上半身烘焙进座舱。宏体 $crate 全路径自包含，且必须
//      先于 build_lolita 内的 shim 定义——macro_rules! 只认文本顺序） ----
macro_rules! bake_stat {
    ($b:ident, $ch:expr, $m:expr, $x:expr, $y:expr, $z:expr, $half:expr, $col:expr $(,)?) => {
        if let Some(b) = bake_box(
            BoxDef {
                pivot: Vec3::ZERO,
                offset: Vec3::new($x, $y, $z),
                half: $half,
                yaw: 0.0,
                pitch: 0.0,
                roll: 0.0,
                col: $col,
                a: 1.0,
            },
            &$ch,
            $m,
        ) {
            $b.push(b)
        }
    };
}
macro_rules! bake_hpart {
    ($j:ident, $b:ident, $ch:expr, $m:expr, $dx:expr, $dy:expr, $dz:expr, $half:expr, $col:expr $(,)?) => {
        if let Some(b) = bake_box(
            BoxDef {
                pivot: Vec3::new($crate::skins::SK_HEAD.0, $crate::skins::SK_HEAD.1, 0.0),
                offset: Vec3::new($dx, $crate::skins::SK_HEAD_DY + $dy, $dz),
                half: $half,
                yaw: $j.head_yaw,
                pitch: $j.head_pitch,
                roll: $j.head_roll_sit,
                col: $col,
                a: 1.0,
            },
            &$ch,
            $m,
        ) {
            $b.push(b)
        }
    };
}
macro_rules! bake_htri {
    ($j:ident, $t:ident, $ch:expr, $m:expr, $pts:expr, $col:expr, $a:expr $(,)?) => {
        if let Some(tr) = bake_tri(
            TriJ {
                m: $crate::model::jmat(
                    Vec3::new($crate::skins::SK_HEAD.0, $crate::skins::SK_HEAD.1, 0.0),
                    $j.head_yaw,
                    $j.head_pitch,
                    $j.head_roll_sit,
                    Vec3::new(0.0, $crate::skins::SK_HEAD_DY, 0.0),
                ),
                pts: $pts,
                col: $col,
                a: $a,
            },
            &$ch,
            $m,
        ) {
            $t.push(tr)
        }
    };
}
macro_rules! bake_wtri {
    ($t:ident, $ch:expr, $m:expr, $mm:expr, $pts:expr, $col:expr, $a:expr $(,)?) => {
        if let Some(tr) = bake_tri(
            TriJ {
                m: $mm,
                pts: $pts,
                col: $col,
                a: $a,
            },
            &$ch,
            $m,
        ) {
            $t.push(tr)
        }
    };
}
macro_rules! bake_apart {
    ($j:ident, $b:ident, $ch:expr, $m:expr, $s:expr, $dy:expr, $half:expr, $col:expr $(,)?) => {{
        let (roll, pitch) = if $s < 0.0 {
            ($j.arm_roll_l, $j.arm_pitch_l)
        } else {
            ($j.arm_roll_r, $j.arm_pitch_r)
        };
        if let Some(b) = bake_box(
            BoxDef {
                pivot: Vec3::new(
                    $s * $crate::skins::SK_SHOULDER.0,
                    $crate::skins::SK_SHOULDER.1,
                    0.0,
                ),
                offset: Vec3::new(0.0, $dy, 0.0),
                half: $half,
                yaw: 0.0,
                pitch,
                roll,
                col: $col,
                a: 1.0,
            },
            &$ch,
            $m,
        ) {
            $b.push(b)
        }
    }};
}
macro_rules! bake_lpart {
    ($j:ident, $b:ident, $ch:expr, $m:expr, $s:expr, $dy:expr, $dz:expr, $half:expr, $col:expr $(,)?) => {{
        let (pitch, roll) = if $s < 0.0 {
            ($j.leg_pitch_l, $j.leg_roll_l)
        } else {
            ($j.leg_pitch_r, $j.leg_roll_r)
        };
        if let Some(b) = bake_box(
            BoxDef {
                pivot: Vec3::new(
                    $s * $crate::skins::SK_BOX_HIP.0,
                    $crate::skins::SK_BOX_HIP.1,
                    0.0,
                ),
                offset: Vec3::new(0.0, $dy, $dz),
                half: $half,
                yaw: 0.0,
                pitch,
                roll,
                col: $col,
                a: 1.0,
            },
            &$ch,
            $m,
        ) {
            $b.push(b)
        }
    }};
}
// 小腿段：挂膝点续链（pitch+knee），klen=6.0（膝在 y6.0，通用人形腿链）
macro_rules! bake_lshin {
    ($j:ident, $b:ident, $ch:expr, $m:expr, $s:expr, $dy:expr, $dz:expr, $half:expr, $col:expr $(,)?) => {{
        let (pitch, roll, knee) = if $s < 0.0 {
            ($j.leg_pitch_l, $j.leg_roll_l, $j.knee_l)
        } else {
            ($j.leg_pitch_r, $j.leg_roll_r, $j.knee_r)
        };
        if let Some(b) = bake_box(
            BoxDef {
                pivot: $crate::model::hinge_point(
                    $s * $crate::skins::SK_BOX_HIP.0,
                    $crate::skins::SK_BOX_HIP.1,
                    $crate::skins::SK_BOX_KNEE_LEN,
                    pitch,
                    roll,
                ),
                offset: Vec3::new(0.0, $dy, $dz),
                half: $half,
                yaw: 0.0,
                pitch: pitch + knee,
                roll,
                col: $col,
                a: 1.0,
            },
            &$ch,
            $m,
        ) {
            $b.push(b)
        }
    }};
}

/// 皮肤定义（配色/几何照抄原 scheme 表，逐位不变）。
pub const SKIN: SkinDef = SkinDef {
    id: "lolita",
    name: "夜刀",
    colors: PartColors {
        skin: rgb(0xf0e4e4),  // 苍白瓷肌（比蕾丝暗半档防糊）
        hair: rgb(0x212a52),  // 蓝黑发（发冠/后发/鬓发/刘海/双马尾）
        shirt: rgb(0x1d1d26), // 黑裙主体 + 黑长袖上身 + 蛋糕裙 T1/T3
        pants: rgb(0x121218), // 裙衬最暗色（束腰 + T2/T4）
        shoes: rgb(0x191922), // 黑玛丽珍鞋 + 鞋扣带
        eye: rgb(0xffd24a),   // 邪王真眼金（发光瞳 + 颈结金宝石）
    },
    appearance: plain(EyeKind::Glow),
    build: build_lolita,
    root_base: root_params_lolita,
    actions: HUMAN_ACTIONS,
    work_geo: WORK_HUMAN,
    walk_alt: AltShape::Car, // 行走变形目标 = 跑车（app 帧同步注入）
    dance_default: None,
    office_say: None,
    vehicle_morph: false,
    bonfire_always: false,
};

pub fn build_lolita(p: &Pose, colors: &PartColors, app: &Appearance) -> (Vec<BoxDef>, Vec<TriJ>) {
    let j = joints(p);
    let f = face(p, colors, app);
    let t = p.t;
    let skin = colors.skin;
    let hair = colors.hair;
    let black = colors.shirt; // 黑裙主体 + 黑长袖
    let darkest = colors.pants; // 裙衬最暗色
    let shoe = colors.shoes;
    let gold = colors.eye; // 邪王真眼金

    let mut boxes: Vec<BoxDef> = Vec::with_capacity(160);
    let mut tris: Vec<TriJ> = Vec::with_capacity(160);

    // ===== 跑车故事线编排：一切分段量都是形态完成度 ca 的纯函数 =====
    // 上车 ca: 0→1（morph 正放）；下车 ca: 1→0（反向变形自动镜像整条故事线）。
    // ca=0（人形常态）时全部通道恒等，装配结果与旧版逐字段相同。
    let ca = shape_amount(p, AltShape::Car);
    let ss = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    let low_a = 1.0 - ss((ca - 0.30) / 0.26); // 0.30-0.56 下半身（裙/蕾丝/腿/髋）淡出
    let s_t = ss((ca - 0.34) / 0.30); // 0.34-0.64 入座（上半身烘焙强度）
    let car_parts = ss((ca - 0.14) / 0.20); // 0.14-0.34 车件渐入
    let slide = 6.0 * (1.0 - ss((ca - 0.10) / 0.32)); // 0.10-0.42 车从 +x 滑入的距离
    let tail_a = 1.0 - ss((ca - 0.20) / 0.22); // 0.20-0.42 站姿长马尾提前淡出（跳起段保留飘动，避免车滑入时长缕甩出窗外）

    // 上半身烘焙 M = T·Ry(π/2·s_t)·S(K)：缩到座舱 + 转身朝行车方向 + 下沉进舱
    let seat_m = Mat4::from_translation(Vec3::new(-1.2 * s_t, -7.26 * s_t, 0.0))
        * Mat4::from_rotation_y(std::f32::consts::FRAC_PI_2 * s_t)
        * Mat4::from_scale(Vec3::splat(1.0 - 0.45 * s_t));
    let mut ch = SeatCh {
        seat: false,
        a: 1.0,
    };

    // ---- 装配宏：一行 shim 绑定局部名（唯一实现在模块级 bake_*；
    //      腿 pivot 用通用人形腿链 SK_BOX（±2.0/6.0），全部 push 前过
    //      bake_* 通道（见 SeatCh）——跑车变形时上半身烘焙进座舱） ----
    macro_rules! stat {
        ($($t:tt)*) => { bake_stat!(boxes, ch, seat_m, $($t)*) };
    }
    macro_rules! hpart {
        ($($t:tt)*) => { bake_hpart!(j, boxes, ch, seat_m, $($t)*) };
    }
    macro_rules! htri {
        ($($t:tt)*) => { bake_htri!(j, tris, ch, seat_m, $($t)*) };
    }
    macro_rules! wtri {
        ($($t:tt)*) => { bake_wtri!(tris, ch, seat_m, $($t)*) };
    }
    macro_rules! apart {
        ($($t:tt)*) => { bake_apart!(j, boxes, ch, seat_m, $($t)*) };
    }
    macro_rules! lpart {
        ($($t:tt)*) => { bake_lpart!(j, boxes, ch, seat_m, $($t)*) };
    }
    macro_rules! lshin {
        ($($t:tt)*) => { bake_lshin!(j, boxes, ch, seat_m, $($t)*) };
    }

    // ---- 躯干：胸 + 束腰（上半身：坐姿烘焙进座舱） ----
    ch.seat = true;
    stat!(0.0, 19.7, 0.0, Vec3::new(3.3, 2.5, 1.85), black); // 胸
    stat!(0.0, 16.1, 0.0, Vec3::new(2.2, 1.7, 1.6), darkest); // 束腰（蜂腰）
    stat!(0.0, 17.6, 0.0, Vec3::new(2.3, 0.16, 1.7), LOLITA_WHITE); // 束腰白缎带线

    // 髋归下半身（随裙淡出）
    ch.seat = false;
    ch.a = low_a;
    stat!(0.0, 12.4, 0.0, Vec3::new(3.5, 2.1, 1.8), black); // 髋

    // ---- 颈前大蝴蝶结（白色双翼 + 飘尾 + 结心金宝石；上半身）----
    ch.seat = true;
    ch.a = 1.0;
    for s in [-1.0f32, 1.0] {
        wtri!(
            Mat4::IDENTITY,
            [
                Vec3::new(s * 0.2, 22.85, 2.05),
                Vec3::new(s * 1.7, 23.6, 2.05),
                Vec3::new(s * 1.7, 22.2, 2.05),
            ],
            LOLITA_WHITE,
            1.0,
        );
        wtri!(
            Mat4::IDENTITY,
            [
                Vec3::new(s * 0.55, 22.6, 2.05),
                Vec3::new(s * 0.15, 22.6, 2.05),
                Vec3::new(s * 0.75, 21.3, 2.05),
            ],
            LOLITA_WHITE,
            1.0,
        );
    }
    stat!(0.0, 22.8, 2.0, Vec3::new(0.30, 0.30, 0.30), LOLITA_WHITE); // 结心
    stat!(0.0, 22.45, 2.32, Vec3::new(0.16, 0.16, 0.12), gold); // 金宝石（凸结心 0.14）

    // ---- 胸前十字架（白银，竖横错面 0.07 防 z-fight）----
    stat!(0.0, 19.15, 1.95, Vec3::new(0.22, 0.95, 0.20), LOLITA_SILVER);
    stat!(0.0, 19.75, 1.98, Vec3::new(0.62, 0.22, 0.24), LOLITA_SILVER);

    // ---- 蛋糕裙 4 层（上窄下宽）+ 每层裙底白蕾丝条（下半身：随车淡出）----
    ch.seat = false;
    ch.a = low_a;
    stat!(0.0, 13.9, 0.0, Vec3::new(4.0, 1.9, 2.5), black); // T1
    stat!(0.0, 11.4, 0.0, Vec3::new(4.6, 1.6, 2.9), darkest); // T2
    stat!(0.0, 9.9, 0.0, Vec3::new(4.68, 0.16, 3.02), LOLITA_WHITE); // T2 蕾丝条
    stat!(0.0, 9.3, 0.0, Vec3::new(5.2, 1.5, 3.3), black); // T3
    stat!(0.0, 7.9, 0.0, Vec3::new(5.28, 0.16, 3.42), LOLITA_WHITE); // T3 蕾丝条
    stat!(0.0, 7.2, 0.0, Vec3::new(5.8, 1.4, 3.7), darkest); // T4
    stat!(0.0, 5.9, 0.0, Vec3::new(5.88, 0.16, 3.82), LOLITA_WHITE); // T4 蕾丝条

    // ---- 腿：白及膝袜 + 黑玛丽珍（鞋扣带）----
    for s in [-1.0f32, 1.0] {
        lpart!(s, -2.9, 0.0, Vec3::new(1.15, 2.9, 1.15), LOLITA_WHITE); // 大腿袜（上端没入裙内）
        lshin!(s, -2.6, 0.0, Vec3::new(1.0, 3.4, 1.0), LOLITA_WHITE); // 小腿袜（膝下到脚踝）
        lshin!(s, -5.25, 0.3, Vec3::new(1.45, 0.85, 2.05), shoe); // 玛丽珍鞋体
        lshin!(s, -4.3, 0.25, Vec3::new(1.55, 0.20, 1.05), shoe); // 鞋扣带（凸鞋 0.1）
    }

    // ---- 臂：黑泡袖 + 绷带环 ×3 + 露肤手（入座前与长马尾同窗淡出——头下沉进舱后站姿臂会悬空脱锚）----
    ch.a = tail_a;
    for s in [-1.0f32, 1.0] {
        apart!(s, -0.4, Vec3::new(1.15, 1.0, 1.15), black); // 泡泡肩
        apart!(s, -3.0, Vec3::new(0.85, 2.8, 0.85), black); // 上臂袖
        apart!(s, -1.4, Vec3::new(0.98, 0.35, 0.98), LOLITA_BAND); // 绷带环·上臂
        apart!(s, -7.7, Vec3::new(0.68, 2.3, 0.68), black); // 前臂袖
        apart!(s, -6.2, Vec3::new(0.80, 0.35, 0.80), LOLITA_BAND); // 绷带环·前臂上
        apart!(s, -8.6, Vec3::new(0.80, 0.35, 0.80), LOLITA_BAND); // 绷带环·前臂下
        apart!(s, -10.6, Vec3::new(0.55, 0.9, 0.55), skin); // 手
    }

    // ---- 头：颅 + V 下巴 + 发冠 + 后发片 + 鬓发 + 齐刘海锯齿（上半身：烘焙进座舱）----
    ch.seat = true;
    ch.a = 1.0;
    hpart!(0.0, 0.0, 0.0, Vec3::new(3.55, 3.6, 3.5), skin); // 颅
    htri!(
        [
            Vec3::new(-2.7, -1.7, 3.2),
            Vec3::new(2.7, -1.7, 3.2),
            Vec3::new(0.0, -5.0, 3.2),
        ],
        skin,
        1.0, // V 下巴
    );
    hpart!(0.0, 3.7, 0.0, Vec3::new(3.8, 0.85, 3.75), hair); // 发冠
    hpart!(0.0, 0.2, -2.85, Vec3::new(3.75, 4.1, 1.25), hair); // 后发片（比霓霓长 0.2）
    for s in [-1.0f32, 1.0] {
        hpart!(s * 3.55, -2.2, 1.8, Vec3::new(0.5, 3.2, 0.9), hair); // 鬓发（垂到胸前）
    }
    // 齐刘海四齿锯齿（上缘齐发际线 y=2.6，尖端垂到 0.7~1.1）
    for (x0, x1, xt, yt) in [
        (-2.6f32, -1.3, -2.0, 0.7),
        (-1.3, 0.0, -0.6, 1.1),
        (0.0, 1.3, 0.6, 0.7),
        (1.3, 2.6, 2.0, 1.1),
    ] {
        htri!(
            [
                Vec3::new(x0, 2.6, 3.62),
                Vec3::new(x1, 2.6, 3.62),
                Vec3::new(xt, yt, 3.62),
            ],
            hair,
            1.0,
        );
    }

    // ---- 眼罩（-x 侧盖住左眼位，凸颅 0.37）+ 绷带缠头三段 ----
    hpart!(-2.0, 0.15, 3.55, Vec3::new(1.35, 1.1, 0.32), LOLITA_PATCH);
    hpart!(-0.2, 1.2, 3.35, Vec3::new(3.3, 0.22, 0.45), LOLITA_BAND); // 额：压刘海前缘（缠发）
    hpart!(0.2, 0.15, -3.9, Vec3::new(3.3, 0.22, 0.38), LOLITA_BAND); // 后脑：凸后发片 0.18
    hpart!(-3.75, 0.15, 0.0, Vec3::new(0.42, 0.22, 3.2), LOLITA_BAND); // 侧：凸鬓发外缘，连额/后

    // ---- 脸：仅露 +x 侧邪王真眼（Glow 金瞳，保留眨眼/视线追踪）+ 三角嘴 + 腮红 ----
    let FaceP {
        sclera_col,
        pupil_col,
        pupil_w,
        eye_h,
        pupil_h,
        gaze_dx,
        gaze_dy,
        mouth_h,
        mouth_w,
    } = f;
    hpart!(
        2.0,
        0.15,
        3.55,
        Vec3::new(1.05, eye_h * 1.25, 0.25),
        sclera_col
    ); // 眼白（Glow=深屏底）
    hpart!(
        2.0 + gaze_dx,
        0.15 + gaze_dy,
        3.72,
        Vec3::new(pupil_w * 1.2, pupil_h * 1.25, 0.25),
        pupil_col, // 邪王真眼金瞳
    );
    htri!(
        [
            Vec3::new(3.3, 1.0, 3.6),
            Vec3::new(0.8, 1.35, 3.6),
            Vec3::new(0.8, 0.65, 3.6),
        ],
        hair,
        1.0, // 眼睫（外斜楔形，同霓霓）
    );
    htri!(
        [
            Vec3::new(-mouth_w * 0.55, -1.7, 3.55),
            Vec3::new(mouth_w * 0.55, -1.7, 3.55),
            Vec3::new(0.0, -1.7 - mouth_h * 0.9, 3.55),
        ],
        MOUTH,
        1.0,
    );
    for s in [-1.0f32, 1.0] {
        htri!(
            [
                Vec3::new(s * 2.2, -0.6, 3.62),
                Vec3::new(s * 3.4, -0.75, 3.62),
                Vec3::new(s * 2.6, -1.2, 3.62),
            ],
            [0.95, 0.62, 0.68], // 苍白肌上的淡血色腮红
            0.55,
        );
    }

    // ---- 头侧大蝴蝶结（-x 侧马尾根处，挂头关节；z 偏前避免被后发片挡住）----
    hpart!(-4.0, 2.4, 0.6, Vec3::new(0.35, 0.30, 0.45), LOLITA_WHITE); // 结心
    htri!(
        [
            Vec3::new(-4.35, 2.55, 0.6),
            Vec3::new(-6.0, 3.35, 0.6),
            Vec3::new(-5.85, 1.95, 0.6),
        ],
        LOLITA_WHITE,
        1.0, // 上翼
    );
    htri!(
        [
            Vec3::new(-4.35, 2.25, 0.6),
            Vec3::new(-6.0, 1.45, 0.6),
            Vec3::new(-5.85, 2.85, 0.6),
        ],
        LOLITA_WHITE,
        1.0, // 下翼
    );
    htri!(
        [
            Vec3::new(-4.05, 2.15, 0.78),
            Vec3::new(-4.35, 2.15, 0.42),
            Vec3::new(-4.2, 0.55, 0.6),
        ],
        LOLITA_WHITE,
        1.0, // 飘带尾
    );

    // ---- 黑长双马尾：发根白缎带 + 主缕/后缕/白缎带丝，左右相位差 sway ----
    // 烘焙跟随头进座舱；入座后由坐姿短马尾接管（长款垂到 y14.6 会拖到车外）
    ch.a = tail_a;
    for s in [-1.0f32, 1.0] {
        if s > 0.0 {
            hpart!(3.9, 2.4, 0.6, Vec3::new(0.5, 0.45, 0.7), LOLITA_WHITE); // 发根缎带
        }
        let sway = s * (0.38 + 0.06 * (t * 1.7 + s * 1.1).sin());
        let flut = -0.10 + 0.05 * (t * 1.3 + s * 0.7).sin(); // 前后轻拂（第二维摆动）
        let m = jmat(Vec3::new(s * 3.4, 30.6, -1.6), sway, flut, 0.0, Vec3::ZERO);
        // 主缕：垂到臀际（world y≈14.6，在裙外不穿裙；z 偏后与鬓发错位）
        wtri!(
            m,
            [
                Vec3::new(s * 0.25, 0.2, 0.35),
                Vec3::new(s * -1.15, 0.2, 0.10),
                Vec3::new(s * 2.6, -16.0, 0.25),
            ],
            hair,
            1.0,
        );
        // 后缕：贴后发片外侧短缕
        wtri!(
            m,
            [
                Vec3::new(s * 0.20, -0.1, -0.85),
                Vec3::new(s * -0.95, -0.1, -0.60),
                Vec3::new(s * 2.0, -12.5, -0.85),
            ],
            hair,
            1.0,
        );
        // 白缎带丝：宽长三角嵌在主缕外缘（黑发在暗背景下的轮廓锚点）
        wtri!(
            m,
            [
                Vec3::new(s * 0.55, -0.8, 0.55),
                Vec3::new(s * 0.10, -0.8, 0.62),
                Vec3::new(s * 2.15, -13.8, 0.48),
            ],
            LOLITA_WHITE,
            1.0,
        );
    }

    // ---- 蕾丝锯齿：T2/T3/T4 裙底一圈三角齿，齿面贴下层宽裙表面之外（+0.12 防 z-fight）----
    // 下半身：随裙淡出
    ch.seat = false;
    ch.a = low_a;
    for (yb, hx, hz, zf, zx) in [
        (9.8f32, 4.6, 2.9, 3.42, 5.32), // T2 齿挂 T3 表面
        (7.8, 5.2, 3.3, 3.82, 5.92),    // T3 齿挂 T4 表面
        (5.8, 5.8, 3.7, 3.82, 5.92),    // T4 齿挂自身外缘
    ] {
        let w = 2.0 * hx / 5.0;
        for i in 0..5 {
            let x0 = -hx + w * i as f32;
            let x1 = x0 + w;
            let xm = (x0 + x1) * 0.5;
            // 前面 5 齿
            wtri!(
                Mat4::IDENTITY,
                [
                    Vec3::new(x0, yb + 0.3, zf),
                    Vec3::new(x1, yb + 0.3, zf),
                    Vec3::new(xm, yb - 0.35, zf),
                ],
                LOLITA_WHITE,
                1.0,
            );
            // 后面 5 齿（镜像）
            wtri!(
                Mat4::IDENTITY,
                [
                    Vec3::new(x1, yb + 0.3, -zf),
                    Vec3::new(x0, yb + 0.3, -zf),
                    Vec3::new(xm, yb - 0.35, -zf),
                ],
                LOLITA_WHITE,
                1.0,
            );
        }
        // 左右侧各 2 齿（平面 x=±zx，凸出下层侧壁 0.12）
        for sz in [-1.0f32, 1.0] {
            for i in 0..2 {
                let z0 = -hz + hz * i as f32;
                let z1 = z0 + hz;
                let zm = (z0 + z1) * 0.5;
                wtri!(
                    Mat4::IDENTITY,
                    [
                        Vec3::new(sz * zx, yb + 0.3, z0),
                        Vec3::new(sz * zx, yb + 0.3, z1),
                        Vec3::new(sz * zx, yb - 0.35, zm),
                    ],
                    LOLITA_WHITE,
                    1.0,
                );
            }
        }
    }

    // ---- 坐姿短马尾：挂点/长度=长款烘焙后终态（垂到 y≈6.8 搭舱沿不拖地），
    //      alpha 随入座渐入，与长款交叉淡化；sway/flut 保留=行驶风中飘 ----
    if s_t > 0.02 {
        for s in [-1.0f32, 1.0] {
            let sway = s * (0.38 + 0.06 * (t * 1.7 + s * 1.1).sin());
            let flut = -0.10 + 0.05 * (t * 1.3 + s * 0.7).sin();
            let m = jmat(
                Vec3::new(-2.08, 9.57, s * 1.87),
                sway,
                flut,
                0.0,
                Vec3::ZERO,
            );
            tris.push(TriJ {
                m,
                pts: [
                    Vec3::new(s * 0.25, 0.2, 0.35),
                    Vec3::new(s * -1.15, 0.2, 0.10),
                    Vec3::new(s * 2.6, -5.0, 0.25),
                ],
                col: hair,
                a: s_t,
            });
            tris.push(TriJ {
                m,
                pts: [
                    Vec3::new(s * 0.20, -0.1, -0.85),
                    Vec3::new(s * -0.95, -0.1, -0.60),
                    Vec3::new(s * 2.0, -4.2, -0.85),
                ],
                col: hair,
                a: s_t,
            });
            tris.push(TriJ {
                m,
                pts: [
                    Vec3::new(s * 0.55, -0.8, 0.55),
                    Vec3::new(s * 0.10, -0.8, 0.62),
                    Vec3::new(s * 2.15, -4.6, 0.48),
                ],
                col: LOLITA_WHITE,
                a: s_t,
            });
        }
    }

    // ---- 坐姿臂：双手前伸握方向盘（9-3 点位）。pivot/角度=站姿臂烘焙终态处
    //      对握点 (1.75,2.0) 的两段铰链 IK 解；roll 让肘向内收 ----
    if s_t > 0.02 {
        for s in [-1.0f32, 1.0] {
            boxes.push(BoxDef {
                pivot: Vec3::new(-1.2, 4.51, s * 2.145), // 肩（烘焙后）
                offset: Vec3::new(0.0, -1.30, 0.0),
                half: Vec3::new(0.47, 1.30, 0.47),
                yaw: 0.0,
                pitch: -0.21,
                roll: s * -0.29,
                col: black,
                a: s_t,
            });
            boxes.push(BoxDef {
                pivot: Vec3::new(-0.65, 1.97, s * 1.40), // 肘
                offset: Vec3::new(0.0, -1.20, 0.0),
                half: Vec3::new(0.40, 1.20, 0.40),
                yaw: 0.0,
                pitch: -1.50,
                roll: s * -0.30,
                col: black,
                a: s_t,
            });
            boxes.push(BoxDef {
                pivot: Vec3::new(-0.65, 1.97, s * 1.40), // 手（接前臂末端）
                offset: Vec3::new(0.0, -2.45, 0.0),
                half: Vec3::new(0.42, 0.50, 0.42),
                yaw: 0.0,
                pitch: -1.50,
                roll: s * -0.30,
                col: skin,
                a: s_t,
            });
        }
    }

    // ---- 红色跑车：写实超跑（低趴楔形车头+大尾翼+窄轮距，全长 15.9u）----
    // 车头 +x、车宽 z、y=0 贴地；slide 从 +x 身侧滑入刹停，ca 淡入。
    // 轮子 roll 绑 walk_phase（Walk 态累加、到站清零=刹停；%TAU 防精度损失）
    if car_parts > 0.02 {
        // pivot=件心 + offset=ZERO：静态件与 (pivot=0,offset=心) 等价，
        // 轮件（roll=wr）则正确绕轮心自转（pivot=0 会变成绕原点公转——实录）
        let mut cbox = |x: f32, y: f32, z: f32, h: Vec3, col: [f32; 3], roll: f32| {
            boxes.push(BoxDef {
                pivot: Vec3::new(x + slide, y, z),
                offset: Vec3::ZERO,
                half: h,
                yaw: 0.0,
                pitch: 0.0,
                roll,
                col,
                a: car_parts,
            });
        };
        cbox(
            0.0,
            0.72,
            0.0,
            Vec3::new(6.9, 0.52, 1.95),
            LOLITA_PATCH,
            0.0,
        ); // 底盘
        cbox(
            0.1,
            1.68,
            0.0,
            Vec3::new(6.6, 0.75, 2.3),
            LOLITA_CAR_RED,
            0.0,
        ); // 车身主壳
        cbox(
            0.1,
            0.85,
            2.12,
            Vec3::new(5.4, 0.28, 0.28),
            LOLITA_PATCH,
            0.0,
        ); // 侧裙板
        cbox(
            0.1,
            0.85,
            -2.12,
            Vec3::new(5.4, 0.28, 0.28),
            LOLITA_PATCH,
            0.0,
        );
        cbox(7.2, 0.62, 0.0, Vec3::new(1.1, 0.30, 1.9), LOLITA_PATCH, 0.0); // 前分流器
        cbox(
            7.15,
            1.62,
            0.0,
            Vec3::new(0.40, 0.16, 2.28),
            LOLITA_LAMP,
            0.0,
        ); // 前灯条
        cbox(
            3.3,
            2.55,
            0.0,
            Vec3::new(0.10, 0.85, 1.70),
            LOLITA_GLASS,
            0.40,
        ); // 风挡（后仰）
        cbox(
            -0.5,
            1.9,
            0.0,
            Vec3::new(2.4, 0.30, 1.95),
            LOLITA_PATCH,
            0.0,
        ); // 座舱内衬
        cbox(-1.5, 2.28, 0.0, Vec3::new(1.1, 0.22, 1.35), darkest, 0.0); // 座垫
        cbox(-2.75, 3.05, 0.0, Vec3::new(0.30, 1.05, 1.30), darkest, 0.0); // 椅背
        cbox(
            -3.35,
            3.60,
            1.0,
            Vec3::new(0.16, 0.65, 0.16),
            LOLITA_SILVER,
            0.0,
        ); // 防滚架
        cbox(
            -3.35,
            3.60,
            -1.0,
            Vec3::new(0.16, 0.65, 0.16),
            LOLITA_SILVER,
            0.0,
        );
        cbox(
            -5.4,
            2.10,
            0.0,
            Vec3::new(1.7, 0.38, 2.15),
            LOLITA_CAR_RED,
            0.0,
        ); // 后甲板
        cbox(
            -6.9,
            0.85,
            0.0,
            Vec3::new(0.65, 0.48, 2.05),
            LOLITA_PATCH,
            0.0,
        ); // 后保险杠
        cbox(
            -7.28,
            1.95,
            0.0,
            Vec3::new(0.10, 0.18, 2.05),
            LOLITA_TAIL,
            0.0,
        ); // 尾灯条
        cbox(
            -6.4,
            2.85,
            1.45,
            Vec3::new(0.16, 0.60, 0.20),
            LOLITA_PATCH,
            0.0,
        ); // 尾翼立柱
        cbox(
            -6.4,
            2.85,
            -1.45,
            Vec3::new(0.16, 0.60, 0.20),
            LOLITA_PATCH,
            0.0,
        );
        cbox(
            -6.6,
            3.50,
            0.0,
            Vec3::new(0.80, 0.13, 2.55),
            LOLITA_CAR_RED,
            0.0,
        ); // 尾翼板
        cbox(
            -6.6,
            3.50,
            2.55,
            Vec3::new(0.85, 0.35, 0.10),
            LOLITA_PATCH,
            0.0,
        ); // 尾翼端板
        cbox(
            -6.6,
            3.50,
            -2.55,
            Vec3::new(0.85, 0.35, 0.10),
            LOLITA_PATCH,
            0.0,
        );
        cbox(
            -7.3,
            1.35,
            0.9,
            Vec3::new(0.30, 0.16, 0.16),
            LOLITA_SILVER,
            0.0,
        ); // 排气管
        cbox(
            -7.3,
            1.35,
            -0.9,
            Vec3::new(0.30, 0.16, 0.16),
            LOLITA_SILVER,
            0.0,
        );
        cbox(
            2.1,
            2.70,
            0.0,
            Vec3::new(0.12, 0.80, 0.80),
            LOLITA_PATCH,
            0.35,
        ); // 方向盘
        cbox(
            2.1,
            2.70,
            0.0,
            Vec3::new(0.16, 0.18, 0.18),
            LOLITA_SILVER,
            0.35,
        ); // 方向盘毂
           // 车轮 ×4：胎（黑盘绕 z 自转=滚动错觉）+ 十字银辐条 ×2 同步转角
        let wr = (1.4 * p.walk_phase) % std::f32::consts::TAU;
        for (wx, wz) in [(4.9f32, 2.35), (4.9, -2.35), (-4.5, 2.35), (-4.5, -2.35)] {
            cbox(wx, 0.95, wz, Vec3::new(0.95, 0.95, 0.50), LOLITA_PATCH, wr); // 胎
            cbox(wx, 0.95, wz, Vec3::new(0.80, 0.15, 0.60), LOLITA_SILVER, wr); // 辐条
            cbox(
                wx,
                0.95,
                wz,
                Vec3::new(0.80, 0.15, 0.60),
                LOLITA_SILVER,
                wr + std::f32::consts::FRAC_PI_2,
            );
        }
        // 楔形车头侧三角 ×2（鼻尖 (8.1,1.28)，下缘斜线留格栅缝）
        for sz in [-1.0f32, 1.0] {
            tris.push(TriJ {
                m: Mat4::IDENTITY,
                col: LOLITA_CAR_RED,
                a: car_parts,
                pts: [
                    Vec3::new(6.5 + slide, 2.43, sz * 2.40),
                    Vec3::new(8.1 + slide, 1.28, sz * 2.40),
                    Vec3::new(6.5 + slide, 0.95, sz * 2.40),
                ],
            });
        }
    }

    (boxes, tris)
}

/// 夜刀（lolita）根参数：与 root_matrix 同逻辑，只在跑车完成度 ca 上加两处覆盖——
/// 1) yaw 混入 veh_yaw（行驶朝向掉头接管；站姿 lean 同步归零——车不能 16° 侧倾）；
/// 2) 加上车故事线的开场小跳（人先跳起避车、车从身侧滑入；sin 包络在 ca=0/1
///    自动归零——人形态与整车形态都无残留）。
///
/// 行驶中的 walk_hop（移动起伏）保留 = 悬挂颠簸感，呼吸 bob 保留 = 怠速感。
pub(crate) fn root_params_lolita(p: &Pose) -> crate::model::RootParams {
    let ca = shape_amount(p, AltShape::Car);
    let (work_turn, _, work_sit) = work_phases(p.work);
    let car_hop = 2.2 * (std::f32::consts::PI * (ca / 0.16).min(1.0)).sin();
    let bob = 0.22 * (p.t * 1.6).sin() - p.sit * 3.5 - work_sit * p.work_drop;
    let (hop, sx, sy) = jump_squash(p);
    let mut root_yaw = drag_yaw(p);
    if p.work != 0.0 {
        root_yaw = root_yaw * (1.0 - work_turn) - std::f32::consts::FRAC_PI_4 * work_turn;
    }
    root_yaw += over_yaw_extra(p, 1.0);
    if p.dance != 0.0 {
        let (w, key, _fl, ent) = dance_phases(p.dance, p.dance_style, p.dance_beat);
        root_yaw = root_yaw * (1.0 - w) + (key.ry + ent) * w;
    }
    root_yaw = root_yaw * (1.0 - ca) + p.veh_yaw * ca;
    let walk_hop = if p.moving {
        -p.walk_phase.cos().abs() * 0.45
    } else {
        0.0
    };
    let sq = p.squash.clamp(0.0, 1.0);
    RootParams {
        tx: 0.0,
        ty: bob + hop + walk_hop + car_hop,
        tz: 0.0,
        yaw: root_yaw,
        roll: 0.0,
        pitch: 0.0,
        inner: Mat4::IDENTITY,
        sx: sx * (1.0 + 0.18 * sq),
        sy: sy * (1.0 - 0.18 * sq),
        sz: 1.0,
    }
}

// ==================== 哥特洛丽塔（夜刀） ====================
// 中二少女×哥特萝莉塔：黑×白蕾丝——单侧眼罩+邪王真眼（露出的单眼金瞳发光）、
// 绷带缠头缠臂、头侧+颈前大蝴蝶结、胸前十字架、四层蛋糕裙+蕾丝锯齿边、
// 黑长双马尾（随 t sway，相位差防同步摆）。体格 = 人类标准（髋 ±2.0 y12、
// 膝 y6），work_geo 自动落人类分支 ⇒ 全部姿势动画（呼吸/行走/坐/办公/跳舞）免费继承。

/// 夜刀专用固定色：白蕾丝/蝴蝶结/白袜 / 绷带 / 白银十字架 / 眼罩黑
const LOLITA_WHITE: [f32; 3] = [0.97, 0.96, 0.98];
const LOLITA_BAND: [f32; 3] = [0.84, 0.82, 0.88];
const LOLITA_SILVER: [f32; 3] = [0.90, 0.92, 0.97];
const LOLITA_PATCH: [f32; 3] = [0.07, 0.07, 0.09];
// 跑车件全部固定常量——色槽是黑白金哥特配色，任何映射都染不出红车
// （且会被用户 set_color 破坏造型识别；VERA_LIP 固定色同例）
const LOLITA_CAR_RED: [f32; 3] = [0.78, 0.10, 0.16]; // 车身主色（深绯红，配哥特黑金）
const LOLITA_LAMP: [f32; 3] = [1.00, 0.92, 0.62]; // 前灯暖金白（呼应邪王真眼金）
const LOLITA_TAIL: [f32; 3] = [1.00, 0.35, 0.30]; // 尾灯红
const LOLITA_GLASS: [f32; 3] = [0.10, 0.14, 0.20]; // 风挡深玻璃

/// 跑车故事线的装配通道：每个部件 push 前过 bake_* 后处理——
/// `a` 是该装配组的 alpha 乘子（下半身淡出/站姿臂淡出/车件渐入），
/// `seat` 为真时再对几何做"坐进座舱"烘焙（上半身：缩 K + 转身 90° + 下沉）。
/// ca=0（人形常态）时通道恒等，装配结果与无通道版本逐字段相同。
struct SeatCh {
    seat: bool,
    a: f32,
}

/// 座舱烘焙：pivot' = T + q·(K·pivot)、offset' = q·(K·offset)、half' = K·half、
/// 旋转 q' = Ry_bake·R_joint 拆回 YXZ 欧拉（topple_frame 同手法）。
/// alpha 低于 0.02 返回 None（调用处跳过 push，淡出件不进渲染）。
fn bake_box(mut b: BoxDef, ch: &SeatCh, m: Mat4) -> Option<BoxDef> {
    b.a *= ch.a;
    if b.a < 0.02 {
        return None;
    }
    if ch.seat {
        let (s, q, tr) = m.to_scale_rotation_translation();
        b.pivot = tr + q * (b.pivot * s);
        b.offset = q * (b.offset * s);
        b.half *= s;
        let q2 = q
            * Quat::from_rotation_y(b.yaw)
            * Quat::from_rotation_x(b.pitch)
            * Quat::from_rotation_z(b.roll);
        let (yaw, pitch, roll) = q2.to_euler(glam::EulerRot::YXZ);
        b.yaw = yaw;
        b.pitch = pitch;
        b.roll = roll;
    }
    Some(b)
}

/// 三角通道：alpha 同规则；seat 时直接复合 m' = M·m（pts 由 m 变换，无需逐点缩放）。
fn bake_tri(mut tr: TriJ, ch: &SeatCh, m: Mat4) -> Option<TriJ> {
    tr.a *= ch.a;
    if tr.a < 0.02 {
        return None;
    }
    if ch.seat {
        tr.m = m * tr.m;
    }
    Some(tr)
}
