//! 办公道具（桌+椅+电脑，世界系）：人物转身 45° 坐下时滑入到位的成套
//! 桌椅 + 滚码显示器。

use crate::model::{shape_amount, work_phases, AltShape, BoxDef, Pose, TriJ};
use crate::skins::SkinDef;
use glam::{Mat4, Vec3};

// ==================== 办公道具（桌+椅+电脑，世界系） ====================
// 人物转身 45° 坐下时滑入到位的成套道具：桌在身前、椅在臀下、显示器屏幕
// 朝向人物（-z），观众从 45° 斜角看到代码屏+侧脸。全部方块拼装，零贴图。
// 代码行 = 屏面上的小色块行，随时间向下滚动（换行时按行号哈希换宽换色）。

const IDE_BG: [f32; 3] = [0.09, 0.11, 0.15]; // 显示器屏底（暗色 IDE）
const CODE_PALETTE: [[f32; 3]; 4] = [
    [0.45, 0.85, 0.60], // 关键字绿
    [0.40, 0.75, 0.95], // 标识符青
    [0.85, 0.85, 0.90], // 正文白
    [0.90, 0.70, 0.35], // 字符串橙
];

// 43758.5453 = 经典 GLSL 伪随机常数，字面按原样保留（clippy 截断建议虽解析到
// 同一 f32，随机常数不动是纪律）
#[allow(clippy::excessive_precision)]
fn hash01(n: f32) -> f32 {
    (n.mul_add(12.9898, 0.0).sin() * 43758.5453).fract().abs()
}

pub(crate) fn build_office_props(p: &Pose, skin: &SkinDef) -> (Vec<BoxDef>, Vec<TriJ>, Mat4) {
    let (mut boxes, tris) = (Vec::new(), Vec::new());
    let (_, props_e, _) = work_phases(p.work);
    if props_e < 0.01 {
        return (boxes, tris, Mat4::IDENTITY);
    }
    // 载具形态（擎天）坐不下：root 不下坐、腿不折叠，桌椅也不出现
    if skin.vehicle_morph && shape_amount(p, AltShape::Robot) < 0.5 {
        return (boxes, tris, Mat4::IDENTITY);
    }
    let (_, seat_top, desk_top, s) = skin.work_geo;
    let e = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };

    // —— 桌 ——（桌面顶面 = desk_top，人物在前 z 小侧，显示器靠后 z 大侧）
    let wood = [0.42, 0.29, 0.19];
    let dleg = [0.16, 0.17, 0.20];
    let mut desk = |dx: f32, dy: f32, dz: f32, half: Vec3, col: [f32; 3]| {
        boxes.push(BoxDef {
            pivot: Vec3::new(dx * s, dy, dz * s),
            offset: Vec3::ZERO,
            half: half * s,
            yaw: 0.0,
            pitch: 0.0,
            roll: 0.0,
            col,
            a: props_e,
        })
    };
    desk(0.0, desk_top - 0.35, 7.0, Vec3::new(7.8, 0.35, 2.7), wood); // 桌面
    let leg_h = (desk_top - 0.7) / 2.0;
    for sx in [-1.0f32, 1.0] {
        desk(sx * 7.2, leg_h, 7.0, Vec3::new(0.35, leg_h, 2.5), dleg); // 侧板
    }
    // 不做挡膝板——桌前的空隙要让人看见"屁股落在椅子上"这个坐姿事实

    // —— 显示器（屏面朝 -z 即朝人物） ——
    let shell = [0.12, 0.13, 0.16];
    desk(0.0, desk_top + 0.10, 8.6, Vec3::new(1.1, 0.10, 0.8), shell); // 底座
    desk(
        0.0,
        desk_top + 0.95,
        8.6,
        Vec3::new(0.16, 0.85, 0.14),
        shell,
    ); // 颈
    desk(0.0, desk_top + 3.0, 8.6, Vec3::new(2.7, 1.95, 0.16), shell); // 边框
    desk(
        0.0,
        desk_top + 3.0,
        8.38,
        Vec3::new(2.45, 1.7, 0.05),
        IDE_BG,
    ); // 屏底
       // 代码行：6 行循环下滚，换行时按哈希换宽换色（左对齐，模拟真实 IDE）
    let line_period = 3.6;
    for i in 0..6 {
        let scroll = i as f32 * 0.55 + p.t * 0.9;
        let y = desk_top + 4.55 - (scroll % line_period);
        if y < desk_top + 1.45 {
            continue; // 已滚出屏底
        }
        let k = (scroll / line_period).floor();
        let w = 0.25 + 1.5 * hash01(i as f32 * 7.0 + k * 13.0);
        let col = CODE_PALETTE[(hash01(i as f32 * 3.1 + k * 5.7) * 4.0) as usize % 4];
        desk(w - 2.2, y, 8.30, Vec3::new(w, 0.14, 0.02), col);
    }
    // 键盘 + 鼠标
    desk(0.0, desk_top + 0.13, 5.9, Vec3::new(1.9, 0.13, 0.65), shell);
    desk(
        2.7,
        desk_top + 0.11,
        5.95,
        Vec3::new(0.32, 0.11, 0.45),
        shell,
    );

    // —— 椅 ——（座面顶 = seat_top，与坐姿臀略相交；靠背在 -z 身后）
    let cleg = [0.15, 0.16, 0.19];
    let cushion = [0.34, 0.39, 0.50];
    let back_c = [0.30, 0.35, 0.46];
    desk(
        0.0,
        seat_top - 0.28,
        -0.4,
        Vec3::new(2.7, 0.28, 2.5),
        cushion,
    ); // 座垫（比臀宽，两侧露出）
    desk(
        0.0,
        seat_top + 3.4,
        -2.55,
        Vec3::new(2.4, 3.6, 0.22),
        back_c,
    ); // 靠背（高到胸口，读得出"椅子"）
    let cl_h = (seat_top - 0.56) / 2.0;
    for (lx, lz) in [(-2.1, -2.2), (2.1, -2.2), (-2.1, 1.2), (2.1, 1.2)] {
        desk(lx, cl_h, lz, Vec3::new(0.22, cl_h, 0.22), cleg); // 椅腿
    }

    // 滑入：从人物身后偏左（-z,-x）弧线到位 + 淡入。到达曲线用 e*1.7 截断——
    // 穿过人物身体的那段路在 alpha 还很低时就走完了，避免"桌子穿腿"
    let arrive = (e(props_e) * 1.7).min(1.0);
    let slide_z = -(1.0 - arrive) * 13.0;
    let slide_x = -(1.0 - arrive) * 4.0;
    let turn = work_phases(p.work).0;
    let root = Mat4::from_translation(Vec3::new(slide_x, 0.0, slide_z))
        * Mat4::from_rotation_y(-std::f32::consts::FRAC_PI_4 * turn);
    let _ = tris;
    (boxes, tris, root)
}
