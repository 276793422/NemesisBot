//! 霓霓（nini）：肉色紧身衣+霓虹发光饰线的代码小舞娘（build_girl 装配）。

use super::{
    asm_apart, asm_atri, asm_hpart, asm_htri, asm_lpart, asm_lshin, asm_lshin_tri, asm_stat,
    asm_wtri, plain, rgb, Appearance, EyeKind, PartColors, SkinDef, HUMAN_ACTIONS,
};
use crate::model::{
    face, jmat, joints, root_params_human, AltShape, BoxDef, FaceP, Pose, TriJ, MOUTH,
};
use glam::{Mat4, Vec3};

/// 皮肤定义（配色/几何照抄原 scheme 表，逐位不变）。
pub const SKIN: SkinDef = SkinDef {
    id: "nini",
    name: "霓霓",
    colors: PartColors {
        skin: rgb(0xf2c4a0),  // 脸部肤色
        hair: rgb(0x2b2545),  // 深紫黑发
        shirt: rgb(0xeaa887), // 肉色紧身衣（上身，比肤色深半档便于分辨形体）
        pants: rgb(0xe09a78), // 肉色紧身裤袜
        shoes: rgb(0x222838), // 过膝靴深色
        eye: rgb(0x36f1ff),   // 霓虹青（发光瞳 + 全身霓虹饰线同源，可自定义）
    },
    appearance: plain(EyeKind::Glow),
    build: build_girl,
    root_base: root_params_human,
    actions: HUMAN_ACTIONS,
    work_geo: (5.2, 4.7, 10.2, 1.0), // 霓霓：膝 y6.4
    walk_alt: AltShape::Jet,
    dance_default: None,
    office_say: None,
    vehicle_morph: false,
    bonfire_always: false,
};

pub fn build_girl(p: &Pose, colors: &PartColors, app: &Appearance) -> (Vec<BoxDef>, Vec<TriJ>) {
    let j = joints(p);
    let f = face(p, colors, app);
    let t = p.t;
    let skin = colors.skin;
    let suit = colors.shirt; // 肉色紧身衣上身
    let tights = colors.pants; // 肉色裤袜
    let hair = colors.hair;
    let boot = colors.shoes;
    let neon = colors.eye;

    let mut boxes: Vec<BoxDef> = Vec::with_capacity(40);
    let mut tris: Vec<TriJ> = Vec::with_capacity(32);

    // ---- 装配宏：一行 shim 绑定局部名（唯一实现在模块级 asm_*；
    //      "宏不用闭包"的 E0499 教训记录在 asm_* 段头） ----
    macro_rules! stat {
        ($($t:tt)*) => { asm_stat!(boxes, $($t)*) };
    }
    macro_rules! hpart {
        ($($t:tt)*) => { asm_hpart!(j, boxes, $($t)*) };
    }
    macro_rules! htri {
        ($($t:tt)*) => { asm_htri!(j, tris, $($t)*) };
    }
    macro_rules! wtri {
        ($($t:tt)*) => { asm_wtri!(tris, $($t)*) };
    }
    macro_rules! apart {
        ($($t:tt)*) => { asm_apart!(j, boxes, $($t)*) };
    }
    macro_rules! atri {
        ($($t:tt)*) => { asm_atri!(j, tris, $($t)*) };
    }
    macro_rules! lpart {
        ($($t:tt)*) => { asm_lpart!(j, boxes, $($t)*) };
    }
    macro_rules! lshin {
        ($($t:tt)*) => { asm_lshin!(j, boxes, $($t)*) };
    }
    macro_rules! lshin_tri {
        ($($t:tt)*) => { asm_lshin_tri!(j, tris, $($t)*) };
    }

    // ---- 躯干：沙漏三段（胸-腰-髋）+ 霓虹腰带 + 露肩 + 胸口核心 ----
    stat!(0.0, 19.7, 0.0, Vec3::new(3.3, 2.5, 1.85), suit); // 胸
    stat!(0.0, 16.1, 0.0, Vec3::new(2.05, 1.5, 1.5), suit); // 腰（收窄）
    stat!(0.0, 12.4, 0.0, Vec3::new(3.5, 2.1, 1.8), tights); // 髋（放开）
    stat!(0.0, 17.35, 0.0, Vec3::new(2.35, 0.22, 1.62), neon); // 发光腰带
    for s in [-1.0f32, 1.0] {
        // 露肩三角肩帽（肤色，衔接胸腔与手臂）
        stat!(s * 3.0, 21.3, 0.0, Vec3::new(0.9, 0.9, 1.5), skin);
        // V 领霓虹线（两条斜条拼成 V）
        wtri!(
            Mat4::IDENTITY,
            [
                Vec3::new(s * 2.3, 22.0, 1.87),
                Vec3::new(s * 0.1, 20.5, 1.87),
                Vec3::new(s * 2.3, 21.3, 1.87),
            ],
            neon,
            1.0,
        );
    }
    // 胸口发光核心（菱形 = 两个对拼三角）
    wtri!(
        Mat4::IDENTITY,
        [
            Vec3::new(0.0, 20.7, 1.95),
            Vec3::new(0.8, 19.9, 1.95),
            Vec3::new(0.0, 19.1, 1.95),
        ],
        neon,
        1.0,
    );
    wtri!(
        Mat4::IDENTITY,
        [
            Vec3::new(0.0, 20.7, 1.95),
            Vec3::new(0.0, 19.1, 1.95),
            Vec3::new(-0.8, 19.9, 1.95),
        ],
        neon,
        1.0,
    );

    // ---- 手臂：裸臂（肤色）+ 霓虹腕带 + 尖角手 + 深色肩甲 ----
    for s in [-1.0f32, 1.0] {
        apart!(s, -3.0, Vec3::new(0.8, 2.8, 0.8), skin); // 上臂
        apart!(s, -7.7, Vec3::new(0.62, 2.3, 0.62), skin); // 前臂
        apart!(s, -9.6, Vec3::new(0.78, 0.2, 0.78), neon); // 腕带
        atri!(
            s,
            -11.3,
            [
                Vec3::new(0.0, 1.0, 0.0),
                Vec3::new(-0.72, -1.15, 0.0),
                Vec3::new(0.72, -1.15, 0.0),
            ],
            skin, // 尖角手
        );
        atri!(
            s,
            0.5,
            [
                Vec3::new(-1.35, 0.4, 0.0),
                Vec3::new(1.35, 0.4, 0.0),
                Vec3::new(0.0, 1.7, 0.0),
            ],
            hair, // 肩甲三角
        );
    }

    // ---- 腿：肉色裤袜 + 过膝霓虹饰边的靴子 + 尖头 + 三角鞋跟 ----
    // 膝在 y6.4：裤袜裁到大腿段（12..6.4），靴筒/饰边/靴尖/鞋跟全部随小腿折
    for s in [-1.0f32, 1.0] {
        lpart!(s, -2.85, 0.0, Vec3::new(1.12, 2.85, 1.12), tights); // 大腿（裤袜，到膝）
        lshin!(s, -2.6, 0.0, Vec3::new(0.95, 3.7, 0.95), boot); // 靴筒（世界 y3.8）
        lshin!(s, 0.25, 0.0, Vec3::new(1.08, 0.2, 1.08), neon); // 过膝饰边（世界 y6.65）
        lshin!(s, -5.85, 0.55, Vec3::new(0.85, 0.6, 1.35), boot); // 靴尖（世界 y0.55）
        lshin_tri!(
            s,
            -5.95,
            -0.75,
            [
                Vec3::new(-0.5, 1.5, 0.0),
                Vec3::new(0.5, 1.5, 0.0),
                Vec3::new(0.0, 0.0, 0.0),
            ],
            boot, // 三角鞋跟
        );
    }

    // ---- 头：V 下巴 + 发冠 + 后发 + 三撮刘海 + 耳机 ----
    hpart!(0.0, 0.0, 0.0, Vec3::new(3.55, 3.6, 3.5), skin); // 颅
    htri!(
        [
            Vec3::new(-2.7, -1.7, 3.2),
            Vec3::new(2.7, -1.7, 3.2),
            Vec3::new(0.0, -5.0, 3.2),
        ],
        skin,
        1.0, // V 下巴平面（尖垂到 y≈23，与颅底衔接成尖下巴）
    );
    hpart!(0.0, 3.7, 0.0, Vec3::new(3.8, 0.85, 3.75), hair); // 发冠
    hpart!(0.0, 0.2, -2.85, Vec3::new(3.75, 3.9, 1.25), hair); // 后发片
                                                               // 刘海三撮尖（锯齿下垂）：上缘齐发际线 y=2.6，尖端垂到 0.5~1.0
    for (x0, x1, xt, yt) in [
        (-2.3f32, -0.6, -1.7, 0.6),
        (-0.6, 1.0, 0.1, 1.0),
        (1.0, 2.5, 1.6, 0.5),
    ] {
        htri!(
            [
                Vec3::new(x0, 2.6, 3.55),
                Vec3::new(x1, 2.6, 3.55),
                Vec3::new(xt, yt, 3.55),
            ],
            hair,
            1.0,
        );
    }
    for s in [-1.0f32, 1.0] {
        // 耳机壳 + 外侧发光点
        hpart!(s * 3.75, 0.3, 0.4, Vec3::new(0.55, 1.05, 0.95), hair);
        hpart!(s * 4.32, 0.3, 0.4, Vec3::new(0.12, 0.28, 0.4), neon);
        // 高光腮红（几何小三角）
        htri!(
            [
                Vec3::new(s * 2.2, -0.6, 3.58),
                Vec3::new(s * 3.4, -0.75, 3.58),
                Vec3::new(s * 2.6, -1.2, 3.58),
            ],
            [1.0, 0.45, 0.5],
            0.85,
        );
    }

    // ---- 脸：发光角眼（深底板+霓虹瞳+斜刘海眼睫）+ 三角嘴 ----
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
    for s in [-1.0f32, 1.0] {
        hpart!(
            s * 2.0,
            0.15,
            3.55,
            Vec3::new(1.05, eye_h * 1.25, 0.25),
            sclera_col
        );
        hpart!(
            s * 2.0 + gaze_dx,
            0.15 + gaze_dy,
            3.72,
            Vec3::new(pupil_w * 1.2, pupil_h * 1.25, 0.25),
            pupil_col,
        );
        // 眼睫：向外斜的楔形三角
        htri!(
            [
                Vec3::new(s * 3.3, 1.0, 3.6),
                Vec3::new(s * 0.8, 1.35, 3.6),
                Vec3::new(s * 0.8, 0.65, 3.6),
            ],
            hair,
            1.0,
        );
    }
    htri!(
        [
            Vec3::new(-mouth_w * 0.55, -1.7, 3.55),
            Vec3::new(mouth_w * 0.55, -1.7, 3.55),
            Vec3::new(0.0, -1.7 - mouth_h * 0.9, 3.55),
        ],
        MOUTH,
        1.0,
    );

    // ---- 双马尾：发根霓虹束带 + 前后两缕长三角 + 一缕霓虹发光丝，随步伐轻摆 ----
    for s in [-1.0f32, 1.0] {
        hpart!(s * 3.9, 2.4, -0.9, Vec3::new(0.4, 0.4, 0.6), neon); // 发束带（颅外侧，马尾根）
        let sway = s * (0.42 + 0.10 * (t * 1.8 + s * 1.3).sin());
        let m = jmat(Vec3::new(s * 3.4, 30.6, -1.0), sway, -0.06, 0.0, Vec3::ZERO);
        // 主缕：从发根向外甩再垂到肩侧（pts 铺在 |x|>3.8 避开颅/发冠遮挡轮廓）
        wtri!(
            m,
            [
                Vec3::new(s * 0.2, -0.1, 0.4),
                Vec3::new(s * -1.2, -0.1, 0.15),
                Vec3::new(s * 1.8, -9.6, 0.3),
            ],
            hair,
            1.0,
        );
        // 后缕：贴后发片外侧的短缕
        wtri!(
            m,
            [
                Vec3::new(s * 0.2, -0.1, -0.9),
                Vec3::new(-s, -0.1, -0.6),
                Vec3::new(s * 1.3, -8.2, -0.9),
            ],
            hair,
            1.0,
        );
        // 霓虹发光丝：细长三角嵌在主缕外缘（塞博感挑染，兼作马尾视觉锚点）
        wtri!(
            m,
            [
                Vec3::new(s * 0.5, -0.6, 0.38),
                Vec3::new(s * 0.2, -0.6, 0.5),
                Vec3::new(s * 1.55, -7.6, 0.45),
            ],
            neon,
            0.55,
        );
    }

    // ---- 头顶环绕霓虹三角（HUD 感的塞博点缀） ----
    // 半径 5.0：三个角必须探出发冠的透视放大轮廓（pf≈1.06 把发冠顶投得
    // 比 y=33 的水平环更高，小半径会被发冠前面整个遮挡——实录）
    wtri!(
        jmat(Vec3::new(0.0, 33.5, 0.0), t * 1.4, -0.3, 0.0, Vec3::ZERO),
        [
            Vec3::new(0.0, 0.0, 4.4),
            Vec3::new(3.8, 0.0, -2.5),
            Vec3::new(-3.8, 0.0, -2.5),
        ],
        neon,
        0.9,
    );

    (boxes, tris)
}
