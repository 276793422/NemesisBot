//! 擎天（optimus）：变形机器人（32 盒×3 位姿插值，build_transformer 装配；root_params_transformer 变形故事线）。

use super::{plain, rgb, Appearance, EyeKind, PartColors, SkinDef, HUMAN_ACTIONS};
use crate::actions::{beat_pulse, dance_phases};
use crate::model::{
    drag_yaw, jump_squash, over_yaw_extra, shape_amount, work_phases, AltShape, BoxDef, Pose,
    RootParams, TriJ,
};
use glam::{Mat4, Quat, Vec3};

/// 皮肤定义（配色/几何照抄原 scheme 表，逐位不变）。
pub const SKIN: SkinDef = SkinDef {
    id: "optimus",
    name: "擎天",
    colors: PartColors {
        skin: rgb(0x2f55c4),  // 主体蓝甲（胸/头盔/机身）
        hair: rgb(0x9aa3b2),  // 金属银（面罩/格栅/前臂/轮毂/机头）
        shirt: rgb(0xc23a2e), // 擎天红（胸车头/肩甲/驾驶舱/垂尾尖）
        pants: rgb(0x233c8e), // 深蓝腿甲（大腿/车厢/机翼根）
        shoes: rgb(0x22252e), // 轮胎黑/底盘
        eye: rgb(0xa8dcff),   // 天蓝发光眼窗
    },
    appearance: plain(EyeKind::Glow),
    build: build_transformer,
    root_base: root_params_transformer,
    actions: HUMAN_ACTIONS,
    // 大腿短（髋14.3→膝10.85）小腿长（脚底距膝10.85），坐得浅；桌面按
    // 臂长（肩25.4、臂8.7、pitch−1.02 手落桌面）定在 16.4；缩放 1.05——
    // 1.2 时桌角 45° 投影 16.0u 超出半窗 14.4u 会被裁
    work_geo: (3.45, 9.3, 16.4, 1.05),
    walk_alt: AltShape::Jet,
    dance_default: None,
    office_say: None,
    vehicle_morph: true,
    bonfire_always: false,
};

// ==================== 变形机器人（擎天） ====================
// 一份盒子清单 × 三套关键位姿（机器人/大卡车/战斗机）：morph 在两套位姿间逐盒
// 插值，变形过程本身是可见的部件轨迹，而不是闪光切换。颜色同样按形态插值
// （机器人胸口红甲 → 卡车红色驾驶舱 → 飞机红色机身前段）。
// 盒子共 32 个；用不到的形态里 half 缩到 0.05（视觉上就是"部件收进身体"）。
// 坐标约定：机器人脚底 y=0、总高 ~31；卡车/飞机侧面视图、车/机头朝 +x、轮底 y=0。

/// 形态关键位姿（BoxDef 去掉颜色/透明度/offset）。
#[derive(Clone, Copy)]
struct TP {
    pivot: Vec3,
    half: Vec3,
    yaw: f32,
    pitch: f32,
    roll: f32,
}

const fn tp(x: f32, y: f32, z: f32, hx: f32, hy: f32, hz: f32) -> TP {
    TP {
        pivot: Vec3::new(x, y, z),
        half: Vec3::new(hx, hy, hz),
        yaw: 0.0,
        pitch: 0.0,
        roll: 0.0,
    }
}

/// 部件：三态各一个颜色索引。0 红 1 蓝 2 深蓝 3 银 4 黑 5 玻璃 6 发光眼
struct TPart {
    col_r: u8,
    col_t: u8,
    col_j: u8,
    robot: TP,
    truck: TP,
    jet: TP,
}

/// 眼窗在 TPARTS 里的下标（眨眼压缝用）。
const T_EYES: usize = 2;

const TPARTS: [TPart; 32] = [
    // 0 头盔：蓝盔（卡车=驾驶舱顶块；飞机=加长机头段）
    TPart {
        col_r: 1,
        col_t: 1,
        col_j: 1,
        robot: tp(0.0, 28.6, 0.0, 1.05, 1.35, 1.1),
        truck: tp(9.5, 9.2, 0.0, 1.0, 0.6, 1.2),
        jet: tp(10.9, 6.1, 0.0, 2.3, 0.75, 0.85),
    },
    // 1 银面罩：口鼻面甲（卡车=前脸银眉；飞机=机头尖座）
    TPart {
        col_r: 3,
        col_t: 3,
        col_j: 3,
        robot: tp(0.0, 28.1, 1.02, 0.72, 0.62, 0.14),
        truck: tp(12.66, 7.4, 0.0, 0.1, 0.3, 1.0),
        jet: tp(12.8, 6.0, 0.0, 0.5, 0.35, 0.55),
    },
    // 2 发光眼窗：眼带（卡车=前大灯；飞机=收起）
    TPart {
        col_r: 6,
        col_t: 6,
        col_j: 6,
        robot: tp(0.0, 28.75, 1.06, 0.78, 0.22, 0.08),
        truck: tp(12.68, 6.6, 0.0, 0.08, 0.2, 1.05),
        jet: tp(0.0, 5.0, 0.0, 0.05, 0.05, 0.05),
    },
    // 3/4 头盔侧耳：暗色通风口（卡车=双排气烟囱；飞机=阶梯式座舱盖）
    TPart {
        col_r: 4,
        col_t: 3,
        col_j: 5,
        robot: tp(-1.12, 28.6, 0.0, 0.14, 0.85, 0.72),
        truck: tp(6.9, 10.9, 0.55, 0.22, 1.6, 0.22),
        jet: tp(10.4, 7.6, 0.0, 0.9, 0.3, 1.05),
    },
    TPart {
        col_r: 4,
        col_t: 3,
        col_j: 5,
        robot: tp(1.12, 28.6, 0.0, 0.14, 0.85, 0.72),
        truck: tp(6.9, 10.9, -0.55, 0.22, 1.6, 0.22),
        jet: tp(11.7, 7.35, 0.0, 0.8, 0.22, 0.85),
    },
    // 5 颈：暗色机械颈（上下衔接胸顶与头底，无黑缝；卡车=驾驶舱后段；飞机=机头颈段）
    TPart {
        col_r: 4,
        col_t: 1,
        col_j: 1,
        robot: tp(0.0, 27.0, 0.0, 0.6, 0.6, 0.6),
        truck: tp(7.4, 5.6, 0.0, 1.6, 2.4, 1.4),
        jet: tp(8.2, 5.9, 0.0, 1.8, 1.1, 1.2),
    },
    // 6 胸主甲（红宽胸，占满躯干——车头读感在胸口不在肚子）：卡车=驾驶舱主体；飞机=机身前中段
    TPart {
        col_r: 0,
        col_t: 0,
        col_j: 0,
        robot: tp(0.0, 22.9, 0.0, 3.6, 3.3, 1.7),
        truck: tp(9.3, 5.8, 0.0, 3.4, 3.8, 3.3),
        jet: tp(2.0, 5.6, 0.0, 5.2, 1.5, 1.7),
    },
    // 7 银中央柱：双风挡之间（卡车=前脸下格栅；飞机=进气道）
    TPart {
        col_r: 3,
        col_t: 3,
        col_j: 3,
        robot: tp(0.0, 24.0, 1.76, 0.32, 1.35, 0.1),
        truck: tp(12.66, 4.2, 0.0, 0.12, 1.8, 2.4),
        jet: tp(6.9, 5.3, 0.0, 0.2, 0.7, 1.3),
    },
    // 8 右风挡玻璃：卡车=挡风玻璃；飞机=脊背玻璃
    TPart {
        col_r: 5,
        col_t: 5,
        col_j: 5,
        robot: tp(1.55, 24.0, 1.78, 1.25, 0.95, 0.06),
        truck: tp(12.66, 8.3, 0.0, 0.12, 0.9, 2.2),
        jet: tp(4.0, 7.0, 0.0, 1.6, 0.35, 0.8),
    },
    // 9 银下格栅：车头格栅段（贴胸底，格栅=胸甲下缘）：卡车=前保险杠；飞机=机身后段
    TPart {
        col_r: 3,
        col_t: 1,
        col_j: 1,
        robot: tp(0.0, 19.1, 0.0, 2.6, 1.0, 1.82),
        truck: tp(12.0, 2.6, 0.0, 1.2, 1.4, 3.2),
        jet: tp(-3.2, 5.5, 0.0, 2.2, 1.4, 1.6),
    },
    // 10 腰：暗蓝窄腰（短，躯干重心留给胸）：卡车=底盘中段；飞机=机尾段
    TPart {
        col_r: 2,
        col_t: 2,
        col_j: 2,
        robot: tp(0.0, 17.6, 0.0, 2.1, 1.1, 1.5),
        truck: tp(2.0, 2.4, 0.0, 5.0, 0.9, 2.4),
        jet: tp(-7.0, 5.5, 0.0, 1.8, 1.2, 1.5),
    },
    // 11 腹纹：银腹板（卡车=底盘前缘；飞机=尾锥）
    TPart {
        col_r: 3,
        col_t: 3,
        col_j: 3,
        robot: tp(0.0, 17.6, 1.52, 1.3, 0.55, 0.08),
        truck: tp(6.9, 2.4, 0.0, 0.15, 0.6, 2.0),
        jet: tp(-9.3, 5.5, 0.0, 0.5, 0.7, 0.9),
    },
    // 12 髋：盆腔（卡车=舱厢连接段；飞机=机腹）
    TPart {
        col_r: 2,
        col_t: 2,
        col_j: 2,
        robot: tp(0.0, 15.7, 0.0, 2.4, 1.1, 1.6),
        truck: tp(5.0, 6.3, 0.0, 1.8, 1.4, 3.4),
        jet: tp(-1.0, 4.6, 0.0, 3.0, 0.5, 1.9),
    },
    // 13 背包厢板：背部机械（卡车=车厢主体；飞机=背脊）
    TPart {
        col_r: 2,
        col_t: 2,
        col_j: 2,
        robot: tp(0.0, 22.5, -2.0, 2.6, 2.4, 0.9),
        truck: tp(-4.7, 6.6, 0.0, 7.4, 3.6, 3.4),
        jet: tp(-6.0, 6.9, 0.0, 3.6, 0.5, 1.2),
    },
    // 14/15 肩甲：大红肩垫顶层（顶低于头盔底，不压头）：卡车=侧裙板；飞机=双垂尾
    TPart {
        col_r: 0,
        col_t: 0,
        col_j: 0,
        robot: tp(-4.9, 25.4, 0.0, 2.15, 1.1, 1.85),
        truck: tp(0.5, 4.2, 2.6, 1.0, 1.4, 0.35),
        jet: tp(-9.2, 8.0, 1.0, 1.2, 1.7, 0.14),
    },
    TPart {
        col_r: 0,
        col_t: 0,
        col_j: 0,
        robot: tp(4.9, 25.4, 0.0, 2.15, 1.1, 1.85),
        truck: tp(0.5, 4.2, -2.6, 1.0, 1.4, 0.35),
        jet: tp(-9.2, 8.0, -1.0, 1.2, 1.7, 0.14),
    },
    // 16/17 上臂：暗色机械臂（藏肩垫下；卡车=后轮；飞机=主翼）
    TPart {
        col_r: 4,
        col_t: 4,
        col_j: 1,
        robot: tp(-5.0, 22.55, 0.0, 0.8, 1.4, 0.9),
        truck: tp(-8.5, 1.45, 2.4, 1.45, 1.45, 0.55),
        jet: tp(-4.5, 7.6, 2.4, 2.6, 0.22, 1.3),
    },
    TPart {
        col_r: 4,
        col_t: 4,
        col_j: 1,
        robot: tp(5.0, 22.55, 0.0, 0.8, 1.4, 0.9),
        truck: tp(-8.5, 1.45, -2.4, 1.45, 1.45, 0.55),
        jet: tp(-4.5, 7.6, -2.4, 2.6, 0.22, 1.3),
    },
    // 18/19 前臂：银色机械前臂（卡车=中轮；飞机=翼下短舱）
    TPart {
        col_r: 3,
        col_t: 4,
        col_j: 1,
        robot: tp(-5.0, 19.45, 0.0, 0.85, 1.8, 0.95),
        truck: tp(2.0, 1.45, 2.4, 1.45, 1.45, 0.55),
        jet: tp(-4.5, 4.3, 1.6, 2.4, 0.3, 0.8),
    },
    TPart {
        col_r: 3,
        col_t: 4,
        col_j: 1,
        robot: tp(5.0, 19.45, 0.0, 0.85, 1.8, 0.95),
        truck: tp(2.0, 1.45, -2.4, 1.45, 1.45, 0.55),
        jet: tp(-4.5, 4.3, -1.6, 2.4, 0.3, 0.8),
    },
    // 20/21 手：蓝拳（卡车=前轮；飞机=喷口核心）
    TPart {
        col_r: 1,
        col_t: 4,
        col_j: 4,
        robot: tp(-5.0, 16.7, 0.0, 0.8, 0.95, 0.9),
        truck: tp(9.8, 1.45, 2.4, 1.45, 1.45, 0.55),
        jet: tp(-10.2, 5.5, 0.0, 0.7, 0.7, 0.8),
    },
    TPart {
        col_r: 1,
        col_t: 4,
        col_j: 4,
        robot: tp(5.0, 16.7, 0.0, 0.8, 0.95, 0.9),
        truck: tp(9.8, 1.45, -2.4, 1.45, 1.45, 0.55),
        jet: tp(-10.2, 5.5, 0.0, 0.7, 0.7, 0.8),
    },
    // 22/23 大腿：银色活塞腿（卡车=底盘侧梁；飞机=机腹进气板）
    TPart {
        col_r: 3,
        col_t: 2,
        col_j: 2,
        robot: tp(-1.75, 12.9, 0.0, 1.05, 2.2, 1.25),
        truck: tp(-4.7, 3.0, 2.7, 7.2, 0.8, 0.3),
        jet: tp(1.5, 4.2, 1.5, 4.5, 0.35, 0.5),
    },
    TPart {
        col_r: 3,
        col_t: 2,
        col_j: 2,
        robot: tp(1.75, 12.9, 0.0, 1.05, 2.2, 1.25),
        truck: tp(-4.7, 3.0, -2.7, 7.2, 0.8, 0.3),
        jet: tp(1.5, 4.2, -1.5, 4.5, 0.35, 0.5),
    },
    // 24/25 小腿：粗蓝胫甲（卡车=车厢尾门/车厢顶板；飞机=起落架舱盖）
    TPart {
        col_r: 1,
        col_t: 1,
        col_j: 1,
        robot: tp(-1.85, 7.9, 0.0, 1.35, 3.1, 1.55),
        truck: tp(-11.9, 6.6, 0.0, 0.35, 3.6, 3.3),
        jet: tp(-2.0, 3.9, 0.0, 3.0, 0.2, 0.6),
    },
    TPart {
        col_r: 1,
        col_t: 2,
        col_j: 1,
        robot: tp(1.85, 7.9, 0.0, 1.35, 3.1, 1.55),
        truck: tp(-4.7, 10.35, 0.0, 7.4, 0.15, 3.4),
        jet: tp(-2.0, 3.9, 0.0, 3.0, 0.2, 0.6),
    },
    // 26/27 膝甲：银膝盖（两态均收起）
    TPart {
        col_r: 3,
        col_t: 3,
        col_j: 3,
        robot: tp(-1.85, 10.4, 1.5, 1.1, 0.75, 0.15),
        truck: tp(0.0, 6.0, 0.0, 0.05, 0.05, 0.05),
        jet: tp(0.0, 5.0, 0.0, 0.05, 0.05, 0.05),
    },
    TPart {
        col_r: 3,
        col_t: 3,
        col_j: 3,
        robot: tp(1.85, 10.4, 1.5, 1.1, 0.75, 0.15),
        truck: tp(0.5, 6.0, 0.0, 0.05, 0.05, 0.05),
        jet: tp(0.5, 5.0, 0.0, 0.05, 0.05, 0.05),
    },
    // 28/29 脚：蓝大靴（顶接小腿底 4.8；卡车=烟囱顶帽；飞机=收起）
    TPart {
        col_r: 1,
        col_t: 3,
        col_j: 3,
        robot: tp(-1.85, 2.4, 0.3, 1.5, 2.4, 2.05),
        truck: tp(6.9, 12.9, 0.55, 0.3, 0.45, 0.3),
        jet: tp(0.0, 5.0, 0.0, 0.05, 0.05, 0.05),
    },
    TPart {
        col_r: 1,
        col_t: 3,
        col_j: 3,
        robot: tp(1.85, 2.4, 0.3, 1.5, 2.4, 2.05),
        truck: tp(6.9, 12.9, -0.55, 0.3, 0.45, 0.3),
        jet: tp(0.5, 5.0, 0.0, 0.05, 0.05, 0.05),
    },
    // 30/31 背排气管：银色竖烟囱（卡车=收起；飞机=平尾）
    TPart {
        col_r: 3,
        col_t: 1,
        col_j: 1,
        robot: tp(-2.2, 23.6, -2.1, 0.45, 3.0, 0.45),
        truck: tp(0.0, 6.0, 0.0, 0.05, 0.05, 0.05),
        jet: tp(-9.6, 7.3, 0.0, 0.6, 0.9, 0.1),
    },
    TPart {
        col_r: 3,
        col_t: 1,
        col_j: 1,
        robot: tp(2.2, 23.6, -2.1, 0.45, 3.0, 0.45),
        truck: tp(0.5, 6.0, 0.0, 0.05, 0.05, 0.05),
        jet: tp(-9.6, 7.3, 0.0, 0.6, 0.9, 0.1),
    },
];

/// 前扑落地时胸口正面（+z，深 3.6u）转向地面——root 按转角抬升补偿，
/// 载具 TP 在 topple_frame 里按同值预降。root_transformer 与 topple_frame 共用。
const TOPO_LIFT: f32 = 3.6;

/// 变形分段顺序（0..1，小=先变）：腿→髋腰→胸→手臂→肩→头（头最后封口）。
/// 一节一节变身：每部件在全局 morph 的 [order·0.55, +0.45] 窗口内完成自己的插值。
const T_ORDER: [f32; 32] = [
    0.72, // 0 头盔
    0.82, // 1 面罩
    0.80, // 2 眼窗
    0.75, 0.75, // 3/4 耳
    0.60, // 5 颈
    0.45, // 6 胸
    0.55, // 7 中央柱
    0.58, // 8 风挡
    0.50, // 9 格栅
    0.30, // 10 腰
    0.32, // 11 腹板
    0.12, // 12 髋
    0.38, // 13 背包
    0.62, 0.62, // 14/15 肩
    0.42, 0.42, // 16/17 上臂
    0.52, 0.52, // 18/19 前臂
    0.60, 0.60, // 20/21 手
    0.15, 0.15, // 22/23 大腿
    0.22, 0.22, // 24/25 小腿
    0.28, 0.28, // 26/27 膝
    0.34, 0.34, // 28/29 脚
    0.60, 0.60, // 30/31 排气管
];

/// 把世界坐标的载具关键位姿转进"前扑倒地"的模型坐标系。root 在载具形态下
/// 施加转身 90°+前扑 90°（头扫向 +x=车头/机头方向），载具 TP 按逆变换预旋转，
/// 首末帧渲染位置与不转时完全一致——只有变形过程获得"身体整体扑倒"的运动。
/// 轴映射（world→model）：x→y、y→−z、z→−x；朝向用四元数合成后拆回欧拉角。
fn topple_frame(t: TP) -> TP {
    let q = Quat::from_rotation_y(-std::f32::consts::FRAC_PI_2)
        * Quat::from_rotation_z(std::f32::consts::FRAC_PI_2)
        * Quat::from_rotation_y(t.yaw)
        * Quat::from_rotation_x(t.pitch)
        * Quat::from_rotation_z(t.roll);
    let (yaw, pitch, roll) = q.to_euler(glam::EulerRot::YXZ);
    TP {
        pivot: Vec3::new(-t.pivot.z, t.pivot.x, TOPO_LIFT - t.pivot.y),
        // half 不置换：root 的故事旋转与 q 互逆、净旋转恒等，S(half) 又在最内层
        // （恒等旋转下局部系=世界系）——half' 若置换就会直接变成世界尺寸（踩过：
        // 置换后车厢渲染成 14u 竖塔、大腿陷地 3u）。预旋转只给"变形过程"提供
        // 翻滚故事，首末帧上它必须被 root 完全抵消。
        half: t.half,
        yaw,
        pitch,
        roll,
    }
}

/// 变形机器人整帧装配：morph 插值位姿与颜色 + 形态专属动态（眨眼/喷焰）。
pub fn build_transformer(
    p: &Pose,
    colors: &PartColors,
    _app: &Appearance,
) -> (Vec<BoxDef>, Vec<TriJ>) {
    let mut boxes = Vec::with_capacity(TPARTS.len());
    let mut tris = Vec::with_capacity(4);

    let c_red = colors.shirt;
    let c_blue = colors.skin;
    let c_navy = colors.pants;
    let c_silver = colors.hair;
    let c_dark = colors.shoes;
    let c_eye = colors.eye;
    let c_glass = [0.10, 0.16, 0.30];
    let pick = |i: u8| match i {
        0 => c_red,
        1 => c_blue,
        2 => c_navy,
        3 => c_silver,
        4 => c_dark,
        5 => c_glass,
        _ => c_eye,
    };

    let (from, to, mt) = (p.alt_from, p.alt_to, p.morph);
    // 载具比人物宽得多：x 向统一压短（卡车/飞机共用），避免车头/机头出窗
    const TRUCK_X: f32 = 0.85;
    let state = |s: AltShape, part: &TPart| -> (TP, [f32; 3]) {
        let (tp, col) = match s {
            AltShape::Robot => (part.robot, pick(part.col_r)),
            AltShape::Truck => (part.truck, pick(part.col_t)),
            AltShape::Jet => (part.jet, pick(part.col_j)),
            // 擎天永不被注入 Car（walk_alt 只有夜刀=Car）——借卡车位姿纯编译兜底
            AltShape::Car => (part.truck, pick(part.col_t)),
        };
        let tp = match s {
            // 卡车/飞机 x 全长压短防车头/机头出窗（先在世界系缩放，再转进前扑
            // 模型帧——root_transformer 的转身+扑倒旋转会把它转回世界系）
            AltShape::Truck | AltShape::Jet => topple_frame(TP {
                pivot: Vec3::new(tp.pivot.x * TRUCK_X, tp.pivot.y, tp.pivot.z),
                half: Vec3::new(tp.half.x * TRUCK_X, tp.half.y, tp.half.z),
                ..tp
            }),
            AltShape::Robot | AltShape::Car => tp,
        };
        (tp, col)
    };
    // 各形态"完成度"（渐入渐出驱动形态专属动态）
    let jet_amount = shape_amount(p, AltShape::Jet);
    let robot_amount = shape_amount(p, AltShape::Robot);

    // 一节一节变身：每部件在全局 morph 的子窗口内插值（T_ORDER 越小越先变形）
    for (pi, part) in TPARTS.iter().enumerate() {
        let (ta, ca) = state(from, part);
        let (tb, cb) = state(to, part);
        let mut lm = ((mt - T_ORDER[pi] * 0.55) / 0.45).clamp(0.0, 1.0);
        lm = lm * lm * (3.0 - 2.0 * lm); // smoothstep 缓动
        let l = |a: f32, b: f32| a + (b - a) * lm;
        boxes.push(BoxDef {
            pivot: Vec3::new(
                l(ta.pivot.x, tb.pivot.x),
                l(ta.pivot.y, tb.pivot.y),
                l(ta.pivot.z, tb.pivot.z),
            ),
            offset: Vec3::ZERO,
            half: Vec3::new(
                l(ta.half.x, tb.half.x),
                l(ta.half.y, tb.half.y),
                l(ta.half.z, tb.half.z),
            ),
            yaw: l(ta.yaw, tb.yaw),
            pitch: l(ta.pitch, tb.pitch),
            roll: l(ta.roll, tb.roll),
            col: [l(ca[0], cb[0]), l(ca[1], cb[1]), l(ca[2], cb[2])],
            a: 1.0,
        });
    }

    // 机器人眨眼：发光眼窗收成细缝
    if robot_amount > 0.5 {
        let b = p.blink.min(1.0);
        boxes[T_EYES].half.y = boxes[T_EYES].half.y * (1.0 - 0.8 * b) + 0.02;
    }

    // 机器人姿势覆盖：部件绕关节旋转（humanoid 用骨骼关节，这里是刚性盒子，
    // 手动把部件 pivot 绕枢轴转 + 累加同角度 roll/yaw/pitch 让盒子朝向跟随）
    if robot_amount > 0.02 {
        if let Some((name, ph)) = &p.over {
            let osc = |f: f32| (ph * std::f32::consts::TAU * f).sin();
            // 绕 z 轴（矢状面摆动，手臂侧举）
            let mut swing = |idx: usize, cx: f32, cy: f32, th: f32| {
                let b = &mut boxes[idx];
                let (dx, dy) = (b.pivot.x - cx, b.pivot.y - cy);
                let (s, c) = th.sin_cos();
                b.pivot.x = cx + dx * c - dy * s;
                b.pivot.y = cy + dx * s + dy * c;
                b.roll += th;
            };
            match name.as_str() {
                // 右臂链（上臂17/前臂19/手21）绕肩（4.9,25.4）举起挥动
                "wave" => {
                    let th = (2.2 + 0.35 * osc(4.0)) * robot_amount;
                    for i in [17usize, 19, 21] {
                        swing(i, 4.9, 25.4, th);
                    }
                }
                // 头部链（盔0/罩1/眼2/耳3/4）绕颈 yaw 摇头
                "shake" => {
                    let th = 0.55 * osc(3.0) * robot_amount;
                    let (s, c) = th.sin_cos();
                    for i in [0usize, 1, 2, 3, 4] {
                        let b = &mut boxes[i];
                        let (dx, dz) = (b.pivot.x, b.pivot.z);
                        b.pivot.x = dx * c + dz * s;
                        b.pivot.z = -dx * s + dz * c;
                        b.yaw += th;
                    }
                }
                // 头部链绕颈 pitch 点头
                "nod" => {
                    let th = 0.45 * osc(3.0) * robot_amount;
                    let (s, c) = th.sin_cos();
                    for i in [0usize, 1, 2, 3, 4] {
                        let b = &mut boxes[i];
                        let (dy, dz) = (b.pivot.y - 27.0, b.pivot.z);
                        b.pivot.y = 27.0 + dy * c - dz * s;
                        b.pivot.z = dy * s + dz * c;
                        b.pitch += th;
                    }
                }
                // 挥剑·圆弧斩（用户指定轨迹）：弓步蓄力（右腿前屈/左腿伸直）
                // 右转身收剑到右上方 → 向前劈（回正面，剑到身前右下）→ 顺势
                // 画半圆横扫（剑贴身前从下扫向左上）→ 收至左侧身后定格 → 归位
                "sword" => {
                    let e = |x: f32| {
                        let x = x.clamp(0.0, 1.0);
                        x * x * (3.0 - 2.0 * x)
                    };
                    let (th1, th2, thl) = if *ph < 0.20 {
                        let u = e(*ph / 0.20);
                        (1.6 * u, 2.85 * u, -1.2 * u) // 蓄力：举剑右上（近竖直防出窗）+左臂外张
                    } else if *ph < 0.34 {
                        let u = e((*ph - 0.20) / 0.14);
                        (1.6 - 0.7 * u, 2.85 - 2.5 * u, -1.2 + 0.9 * u) // 向前劈到身前右下
                    } else if *ph < 0.52 {
                        let u = e((*ph - 0.34) / 0.18);
                        (0.9 - 1.45 * u, 0.35 - 2.25 * u, -0.3 - 1.1 * u) // 半圆扫向左上
                    } else if *ph < 0.72 {
                        let v = osc(11.0);
                        (-0.55 + 0.03 * v, -1.9 + 0.05 * v, -0.5) // 收势：剑在左肩侧后
                    } else {
                        let u = e((*ph - 0.72) / 0.28);
                        (-0.55 * (1.0 - u), -1.9 * (1.0 - u), -0.5 * (1.0 - u)) // 归位
                    };
                    let slash = ((*ph - 0.20) / 0.06).clamp(0.0, 1.0)
                        * (1.0 - ((*ph - 0.50) / 0.08).clamp(0.0, 1.0));
                    let th1 = th1 * robot_amount;
                    let th2 = th2 * robot_amount;
                    let thl = thl * robot_amount;
                    // 左臂链（上臂16/前臂18/手20）绕左肩：外张-收回-再张开（平衡）
                    for i in [16usize, 18, 20] {
                        swing(i, -4.9, 25.4, thl);
                    }
                    // 头部链反向补偿转身量的 35%（放臂变换后：swing 借用已结束）
                    let yaw_b = if *ph < 0.20 {
                        -0.55 * e(*ph / 0.20)
                    } else if *ph < 0.34 {
                        -0.55 + 0.55 * e((*ph - 0.20) / 0.14)
                    } else if *ph < 0.52 {
                        0.3 * e((*ph - 0.34) / 0.18)
                    } else if *ph < 0.72 {
                        0.2
                    } else {
                        let u = e((*ph - 0.72) / 0.28);
                        0.2 * (1.0 - u)
                    };
                    let hcomp = -yaw_b * 0.35 * robot_amount;
                    // 上臂绕肩；肘点=肩+上臂向量（上臂盒中心距肩 ~3.1u）
                    swing(17usize, 4.9, 25.4, th1);
                    let (ex, ey) = (4.9 + 3.1 * th1.sin(), 25.4 - 3.1 * th1.cos());
                    for i in [19usize, 21] {
                        let b = &mut boxes[i];
                        let (dx, dy) = (b.pivot.x - 4.9, b.pivot.y - 25.4);
                        let (s, c) = th1.sin_cos();
                        b.pivot.x = 4.9 + dx * c - dy * s;
                        b.pivot.y = 25.4 + dx * s + dy * c;
                        b.roll += th1;
                        let (dx, dy) = (b.pivot.x - ex, b.pivot.y - ey);
                        let (s, c) = (th2 - th1).sin_cos();
                        b.pivot.x = ex + dx * c - dy * s;
                        b.pivot.y = ey + dx * s + dy * c;
                        b.roll += th2 - th1;
                    }
                    if hcomp != 0.0 {
                        let (s, c) = hcomp.sin_cos();
                        for i in [0usize, 1, 2, 3, 4] {
                            let b = &mut boxes[i];
                            let (dx, dz) = (b.pivot.x, b.pivot.z);
                            b.pivot.x = dx * c + dz * s;
                            b.pivot.z = -dx * s + dz * c;
                            b.yaw += hcomp;
                        }
                    }
                    // 弓步：右腿链（大腿/小腿/膝甲/脚）绕髋整体外撑 0.14 rad——
                    // 链式旋转保持盒间连续（逐盒平移会断链：脚悬空小腿像踢腿，
                    // 踩过），膝外顶+脚跟微翘读作弓步支撑腿；左腿伸直不动
                    let st = e((*ph / 0.15).min(1.0))
                        * (1.0 - e(((*ph - 0.85) / 0.15).clamp(0.0, 1.0)))
                        * robot_amount;
                    if st > 0.01 {
                        let (cx, cy) = (1.75, 14.0); // 右髋
                        let th = -0.16 * st;
                        let (s, c) = th.sin_cos();
                        for i in [25usize, 27, 29, 31] {
                            let b = &mut boxes[i];
                            let (dx, dy) = (b.pivot.x - cx, b.pivot.y - cy);
                            b.pivot.x = cx + dx * c - dy * s;
                            b.pivot.y = cy + dx * s + dy * c;
                            b.roll += th;
                        }
                    }
                    // 剑随举剑浮现、收势后隐去
                    let a_sw = ((ph - 0.04) / 0.06).clamp(0.0, 1.0)
                        * (1.0 - ((*ph - 0.80) / 0.15).clamp(0.0, 1.0))
                        * robot_amount;
                    if a_sw > 0.01 {
                        // 握点=手心（盒21 pivot 已随臂旋转）。剑盒偏移用"相对
                        // 手的原始偏移"（垂下位竖直向下，by-16.7）绕当前手心
                        // 旋转——不能用垂下位世界坐标减旋转后手心（剑会飞出），
                        // 也不能不转（剑悬在腿间脱手）
                        let (hx, hy) = (boxes[21].pivot.x, boxes[21].pivot.y);
                        let mut part =
                            |by: f32, bhx: f32, bhy: f32, bhz: f32, col: [f32; 3], a: f32| {
                                let dy = by - 16.7;
                                let (s, c) = th2.sin_cos();
                                boxes.push(BoxDef {
                                    pivot: Vec3::new(hx - dy * s, hy + dy * c, 0.0),
                                    offset: Vec3::ZERO,
                                    half: Vec3::new(bhx, bhy, bhz),
                                    yaw: 0.0,
                                    pitch: 0.0,
                                    roll: th2,
                                    col,
                                    a,
                                });
                            };
                        part(17.3, 0.26, 0.26, 0.26, c_dark, a_sw); // 柄尾球
                        part(16.1, 0.28, 1.05, 0.28, c_dark, a_sw); // 握柄
                        part(14.9, 1.1, 0.26, 0.34, c_silver, a_sw); // 护手横梁
                        part(11.9, 0.32, 2.75, 0.2, [0.55, 0.78, 1.0], a_sw); // 能量刃
                        part(8.7, 0.18, 0.45, 0.15, [0.55, 0.78, 1.0], a_sw); // 剑尖
                                                                              // 剑光残影：劈砍瞬间一道滞后于剑的发光长板（快门拖影感）
                        if slash > 0.01 {
                            let th_lag = th2 + 0.5 * slash;
                            let (s, c) = th_lag.sin_cos();
                            boxes.push(BoxDef {
                                pivot: Vec3::new(hx + 4.0 * s, hy - 4.0 * c, 0.0),
                                offset: Vec3::ZERO,
                                half: Vec3::new(0.2, 8.4, 0.1),
                                yaw: 0.0,
                                pitch: 0.0,
                                roll: th_lag,
                                col: [0.8, 0.95, 1.0],
                                a: 0.4 * slash,
                            });
                        }
                    }
                }
                _ => {}
            }
        }

        // 办公坐姿：转身+下坐由 root_transformer 承担，这里折叠四肢——
        // 刚性盒腿两段折：大腿绕髋抬平（pitch −1.52），小腿/膝甲/脚先随链
        // 整转保持相连，再绕新膝点反向折回（pitch 归零=小腿垂直脚踩地）；
        // 臂链绕肩前伸，yaw 内收对准——左手落键盘、右手搭鼠标；头链低头看
        // 屏。15s 周期穿插停顿：敲码手停、右手轻点鼠标、抬头看屏，像人走神
        if p.work != 0.0 && robot_amount > 0.5 {
            let (_, _, sitd) = work_phases(p.work);
            let rise = |x: f32, a: f32, b: f32| ((x - a) / (b - a)).clamp(0.0, 1.0);
            let cyc = p.t % 15.0;
            let pause = rise(cyc, 11.5, 12.3) * (1.0 - rise(cyc, 13.7, 14.5));
            let typing = 1.0 - pause;
            // —— 腿：两段折叠（髋关节 (±1.75,14.3)，膝关节 (±1.85,10.85)） ——
            let th_a = -1.52 * sitd;
            let th_b = 1.52 * sitd;
            for (thigh, chain) in [(22usize, [24usize, 26, 28]), (23usize, [25usize, 27, 29])] {
                let (s, c) = th_a.sin_cos();
                for &i in &[thigh, chain[0], chain[1], chain[2]] {
                    let b = &mut boxes[i];
                    let (dy, dz) = (b.pivot.y - 14.3, b.pivot.z);
                    b.pivot.y = 14.3 + dy * c - dz * s;
                    b.pivot.z = dy * s + dz * c;
                    b.pitch += th_a;
                }
                // 新膝点 = 原膝点随链转后的位置；段 B 绕它反向折回
                let (ky, kz) = (14.3 + (10.85 - 14.3) * c, (10.85 - 14.3) * s);
                let (s2, c2) = th_b.sin_cos();
                for &i in &chain {
                    let b = &mut boxes[i];
                    let (dy, dz) = (b.pivot.y - ky, b.pivot.z - kz);
                    b.pivot.y = ky + dy * c2 - dz * s2;
                    b.pivot.z = kz + dy * s2 + dz * c2;
                    b.pitch += th_b;
                }
            }
            // —— 臂：绕肩前伸至桌面（肩 (±4.9,25.4)，pitch −1.02 手落桌面） ——
            let th_l = -1.02 * sitd + 0.055 * (p.t * 10.0).sin() * typing * sitd;
            let th_r = -1.02 * sitd - 0.03 * pause * sitd; // 停顿：轻点鼠标
            for (chain, sx, th, ty) in [
                ([16usize, 18, 20], -5.0f32, th_l, 0.30f32 * sitd), // 左手→键盘
                ([17usize, 19, 21], 5.0f32, th_r, -0.25f32 * sitd), // 右手→鼠标
            ] {
                let (s, c) = th.sin_cos();
                for &i in &chain {
                    let b = &mut boxes[i];
                    let (dy, dz) = (b.pivot.y - 25.4, b.pivot.z);
                    b.pivot.y = 25.4 + dy * c - dz * s;
                    b.pivot.z = dy * s + dz * c;
                    b.pitch += th;
                    // 前伸后绕肩 yaw 内收（前伸的手在 z 远处，小 yaw 即大横移）
                    let (syw, cyw) = ty.sin_cos();
                    let (dx, dz) = (b.pivot.x - sx, b.pivot.z);
                    b.pivot.x = sx + dx * cyw + dz * syw;
                    b.pivot.z = -dx * syw + dz * cyw;
                    b.yaw += ty;
                }
            }
            // —— 头：低头看键盘方向+轻游移；停顿抬头看显示器 ——
            let th_h = (0.30 + 0.02 * (p.t * 1.3).sin()) * sitd - 0.55 * pause * sitd;
            let th_hy = 0.05 * (p.t * 0.9).sin() * sitd;
            let (s, c) = th_h.sin_cos();
            for i in [0usize, 1, 2, 3, 4] {
                let b = &mut boxes[i];
                let (dy, dz) = (b.pivot.y - 27.0, b.pivot.z);
                b.pivot.y = 27.0 + dy * c - dz * s;
                b.pivot.z = dy * s + dz * c;
                b.pitch += th_h;
            }
            let (s, c) = th_hy.sin_cos();
            for i in [0usize, 1, 2, 3, 4] {
                let b = &mut boxes[i];
                let (dx, dz) = (b.pivot.x, b.pivot.z);
                b.pivot.x = dx * c + dz * s;
                b.pivot.z = -dx * s + dz * c;
                b.yaw += th_hy;
            }
        }

        // 跳舞（擎天特供机器人舞）：编舞关键帧驱动臂 roll 档位+头 yaw 格，
        // 肘点二级 snap（前臂绕肘点每半拍甩向反侧）——popping 的机械关节感
        if p.dance != 0.0 && robot_amount > 0.5 {
            let (w, key, fl, _ent) = dance_phases(p.dance, p.dance_style, p.dance_beat);
            // 谢幕亮相（fl）混进臂目标：双臂高举定格
            let tl = (key.arl * (1.0 - fl) - 2.90 * fl) * w;
            let tr = (key.arr * (1.0 - fl) + 2.90 * fl) * w;
            let mut swing_d = |idx: usize, cx: f32, cy: f32, th: f32| {
                let b = &mut boxes[idx];
                let (dx, dy) = (b.pivot.x - cx, b.pivot.y - cy);
                let (s, c) = th.sin_cos();
                b.pivot.x = cx + dx * c - dy * s;
                b.pivot.y = cy + dx * s + dy * c;
                b.roll += th;
            };
            // 双臂链绕肩到档位角（左右链同摇，编舞表控制左右差）
            for i in [16usize, 18, 20] {
                swing_d(i, -4.9, 25.4, tl);
            }
            for i in [17usize, 19, 21] {
                swing_d(i, 4.9, 25.4, tr);
            }
            // 肘点二级 snap：前臂/手绕肘点每半拍甩向反侧（一手伸一手收），
            // 拍点瞬间换向=机械弹；只在主段做，谢幕定格双臂伸直
            if p.dance > 0.0 && fl < 0.01 {
                let d_el = 0.5 * w;
                let hb = (p.dance_beat * 2.0).floor() as i64;
                let (er, el) = if hb % 2 == 0 {
                    (d_el, -d_el)
                } else {
                    (-d_el, d_el)
                };
                // 右臂肘点（肩 + 上臂向量，上臂 17 已转 tr）
                let (ex, ey) = (4.9 + 3.1 * tr.sin(), 25.4 - 3.1 * tr.cos());
                for i in [19usize, 21] {
                    let b = &mut boxes[i];
                    let (dx, dy) = (b.pivot.x - ex, b.pivot.y - ey);
                    let (s, c) = er.sin_cos();
                    b.pivot.x = ex + dx * c - dy * s;
                    b.pivot.y = ey + dx * s + dy * c;
                    b.roll += er;
                }
                // 左臂肘点（上臂 16 已转 tl）
                let (ex, ey) = (-4.9 + 3.1 * tl.sin(), 25.4 - 3.1 * tl.cos());
                for i in [18usize, 20] {
                    let b = &mut boxes[i];
                    let (dx, dy) = (b.pivot.x - ex, b.pivot.y - ey);
                    let (s, c) = el.sin_cos();
                    b.pivot.x = ex + dx * c - dy * s;
                    b.pivot.y = ey + dx * s + dy * c;
                    b.roll += el;
                }
            }
            // 头链：yaw 走编舞格（每两拍 ±0.55 档），谢幕仰头
            let hy = key.hy * (1.0 - fl) * w;
            let hp = -0.30 * fl * w;
            if hy != 0.0 {
                let (s, c) = hy.sin_cos();
                for i in [0usize, 1, 2, 3, 4] {
                    let b = &mut boxes[i];
                    let (dx, dz) = (b.pivot.x, b.pivot.z);
                    b.pivot.x = dx * c + dz * s;
                    b.pivot.z = -dx * s + dz * c;
                    b.yaw += hy;
                }
            }
            if hp != 0.0 {
                let (s, c) = hp.sin_cos();
                for i in [0usize, 1, 2, 3, 4] {
                    let b = &mut boxes[i];
                    let (dy, dz) = (b.pivot.y - 27.0, b.pivot.z);
                    b.pivot.y = 27.0 + dy * c - dz * s;
                    b.pivot.z = dy * s + dz * c;
                    b.pitch += hp;
                }
            }
        }
    }

    // 头部链（盔0/罩1/眼2/耳3/4）绕颈跟随视线：与 humanoid joints 同系数，
    // 按机器人完成度渐入（载具形态头是车头/机头，不跟随）
    if robot_amount > 0.02 {
        // 办公/跳舞时视线归零（专注屏幕/头随编舞，不追光标）——与 humanoid face() 同款
        let (gx, gy) = if p.work != 0.0 || p.dance != 0.0 {
            (0.0, 0.0)
        } else {
            p.gaze
        };
        let hy = (0.55 * gx).clamp(-0.6, 0.6) * robot_amount;
        let hp = (-0.38 * gy).clamp(-0.32, 0.32) * robot_amount;
        if hy != 0.0 {
            let (s, c) = hy.sin_cos();
            for i in [0usize, 1, 2, 3, 4] {
                let b = &mut boxes[i];
                let (dx, dz) = (b.pivot.x, b.pivot.z);
                b.pivot.x = dx * c + dz * s;
                b.pivot.z = -dx * s + dz * c;
                b.yaw += hy;
            }
        }
        if hp != 0.0 {
            let (s, c) = hp.sin_cos();
            for i in [0usize, 1, 2, 3, 4] {
                let b = &mut boxes[i];
                let (dy, dz) = (b.pivot.y - 27.0, b.pivot.z);
                b.pivot.y = 27.0 + dy * c - dz * s;
                b.pivot.z = dy * s + dz * c;
                b.pitch += hp;
            }
        }
    }

    // 机器人专属细节盒（对照擎天柱正面参考造型；随 robot 完成度从中心展开浮现，
    // 卡车/战斗机形态 alpha=0 不参与）：左风挡+银框、肩甲叠层、格栅竖条、轮胎等
    if robot_amount > 0.02 {
        let k = 0.05 + 0.95 * robot_amount;
        let mut det = |x: f32, y: f32, z: f32, hx: f32, hy: f32, hz: f32, col: [f32; 3]| {
            boxes.push(BoxDef {
                pivot: Vec3::new(x, y, z),
                offset: Vec3::ZERO,
                half: Vec3::new(hx * k, hy * k, hz * k),
                yaw: 0.0,
                pitch: 0.0,
                roll: 0.0,
                col,
                a: robot_amount,
            });
        };
        // 风挡银框（右玻璃是 8 号件，这里补左玻璃和两边的框）
        det(1.55, 24.0, 1.73, 1.4, 1.1, 0.05, c_silver);
        det(-1.55, 24.0, 1.73, 1.4, 1.1, 0.05, c_silver);
        det(-1.55, 24.0, 1.78, 1.25, 0.95, 0.06, c_glass);
        // 胸顶示宽灯（发光）
        det(-0.9, 26.3, 1.5, 0.22, 0.12, 0.12, c_eye);
        det(0.9, 26.3, 1.5, 0.22, 0.12, 0.12, c_eye);
        // 下格栅竖条
        for gx in [-1.2, -0.4, 0.4, 1.2] {
            det(gx, 19.1, 1.88, 0.16, 0.7, 0.06, c_dark);
        }
        // 肩甲叠层（暗色下层+红色中层）与外侧面轮盘
        for sx in [-1.0, 1.0] {
            det(sx * 4.9, 23.9, 0.0, 1.9, 0.5, 1.7, c_dark);
            det(sx * 4.75, 24.65, 0.0, 1.95, 0.55, 1.75, c_red);
            det(sx * 7.05, 24.0, 0.0, 0.14, 0.7, 0.7, c_dark);
        }
        // 颈胸过渡暗柱（短矮，只填肩间一小段——大了会读成"胸口空了一块"）
        det(0.0, 26.2, 0.0, 1.35, 0.85, 1.1, c_dark);
        // 小腿后外侧轮胎（卡车车轮折叠收在腿后）
        for sx in [-1.0, 1.0] {
            det(sx * 3.0, 7.9, -0.55, 0.5, 2.7, 0.95, c_dark);
        }
        // 头顶中央鳍 + 前额银条
        det(0.0, 30.2, -0.05, 0.16, 0.55, 0.7, c_blue);
        det(0.0, 29.55, 1.04, 0.16, 0.35, 0.08, c_silver);
    }

    // 卡车专属细节：驾驶舱两侧侧窗玻璃（与机器人细节盒相反，随 truck 完成度浮现）。
    // 坐标是前扑模型系（世界 z 车宽→模型 x、世界 x 车长→模型 y、世界 y 离地→3.6-z）：
    // 驾驶舱侧面在 x=±3.3，窗贴面凸出 0.15；世界 x≈9.6、y 5.4..8.8（舱门上半部）
    let truck_amount = shape_amount(p, AltShape::Truck);
    if truck_amount > 0.02 {
        let k = 0.05 + 0.95 * truck_amount;
        for sx in [-1.0, 1.0] {
            boxes.push(BoxDef {
                pivot: Vec3::new(sx * 3.38, 9.6, -3.5),
                offset: Vec3::ZERO,
                half: Vec3::new(0.07 * k, 0.95 * k, 1.7 * k),
                yaw: 0.0,
                pitch: 0.0,
                roll: 0.0,
                col: c_glass,
                a: truck_amount,
            });
        }
    }

    // 飞机专属：喷焰双三角（随时间抖动）+ 银色机头尖。三角用绝对坐标（世界系），
    // x 乘 VEH_X 与机身同压缩、悬浮不要在这里加——root 平移里已有 hover，
    // pts 再加会双重悬浮（喷焰/机头尖飘到机身上方 5u，踩过）；矩阵预乘帧逆
    // 变换（root 的转身+扑倒会把载具转回世界系，见 topple_frame）；只在变形
    // 后段渐入（此时转角已接近完成，残余误差不可见）
    let vx = TRUCK_X;
    if jet_amount > 0.8 {
        let fa = (jet_amount - 0.8) / 0.2;
        let flick = (p.t * 21.0).sin() * 0.5 + (p.t * 33.0).cos() * 0.5;
        let fl = (2.2 + 0.9 * flick) * vx;
        let finv = Mat4::from_rotation_y(-std::f32::consts::FRAC_PI_2)
            * Mat4::from_rotation_z(std::f32::consts::FRAC_PI_2)
            * Mat4::from_translation(Vec3::new(0.0, -TOPO_LIFT, 0.0));
        tris.push(TriJ {
            m: finv,
            pts: [
                Vec3::new(-10.9 * vx, 6.15, 0.0),
                Vec3::new(-10.9 * vx, 4.85, 0.0),
                Vec3::new(-10.9 * vx - fl, 5.5, 0.0),
            ],
            col: [1.0, 0.5, 0.12],
            a: 0.8 * fa,
        });
        tris.push(TriJ {
            m: finv,
            pts: [
                Vec3::new(-10.9 * vx, 5.95, 0.0),
                Vec3::new(-10.9 * vx, 5.05, 0.0),
                Vec3::new(-10.9 * vx - fl * 0.55, 5.5, 0.0),
            ],
            col: [1.0, 0.9, 0.55],
            a: 0.95 * fa,
        });
        tris.push(TriJ {
            m: finv,
            pts: [
                Vec3::new(13.3 * vx, 6.45, 0.0),
                Vec3::new(13.3 * vx, 5.55, 0.0),
                Vec3::new(14.4 * vx, 6.0, 0.0),
            ],
            col: c_silver,
            a: fa,
        });
    }

    (boxes, tris)
}

/// 变形机器人专用根参数：sit 不做下压（卡车睡姿就是整车趴地，humanoid 的
/// -3.5u 下压会把轮子压进窗口底以下）；倾斜/拎摆只在机器人形态按完成度生效。
///
/// 变形故事（与 topple_frame 的预旋转互为逆变换）：机器人先原地转身 90°
/// （yaw_a，story 前段），再向前扑倒 90°（roll_a，头扫向 +x 端 =车头/机头、
/// 腿变成车尾）——"人物趴地上变成一辆汽车"；变飞机时在扑倒的同时跃起画弧
/// （arc）——"人物飞起来变成飞机"。载具 TP 在 build_transformer 里按逆变换
/// 预旋转，首末帧渲染位置与朴素 lerp 完全一致，只有变形过程获得整体运动。
pub(crate) fn root_params_transformer(p: &Pose) -> crate::model::RootParams {
    let ra = shape_amount(p, AltShape::Robot);
    // 办公坐姿相位（转身+下坐，与 humanoid root_matrix 同款）
    let (work_turn, _, work_sit) = work_phases(p.work);
    let story = 1.0 - ra; // 0=纯机器人 1=纯载具（变形进度即故事进度）
    let ease = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    let yaw_a = ease(story / 0.55); // 先转身：story 0→0.55 转满 90°
    let roll_a = ease((story - 0.2) / 0.72); // 后扑倒：story 0.2→0.92 倒满 90°
                                             // 扑倒时胸口正面（+z，深 3.6u）会转向地面——按转角的 sin 分量抬升补偿
    let lift = TOPO_LIFT * (std::f32::consts::FRAC_PI_2 * roll_a).sin();
    // 变飞机时跃起画一道弧（纯机器人/纯喷气形态 sin(π·story)=0，不生效）
    let jet_g = if p.alt_from == AltShape::Jet || p.alt_to == AltShape::Jet {
        1.0
    } else {
        0.0
    };
    let arc = 2.5 * (std::f32::consts::PI * story).sin() * jet_g;
    // 飞机贴地掠行：悬浮在世界系 y 上（不能加进装配 pivot——模型系 y 会被
    // 扑倒旋转转到世界 x，悬浮就横移了）
    let hover = shape_amount(p, AltShape::Jet) * 5.0;
    let bob = 0.22 * (p.t * 1.6).sin()
        // 办公下坐：臀落椅面脚踩地（乘 ra——载具形态不下沉）
        - work_sit * p.work_drop * ra;
    let (hop, sx, sy) = jump_squash(p);
    // 载具是侧面模型有明确车头方向：向左走时整体掉头；机器人形态不转。
    let mut root_yaw = drag_yaw(p) * ra + p.veh_yaw * (1.0 - ra);
    // 根级姿势覆盖：spin/wiggle 与 humanoid 同款（按机器人完成度 ra 生效）；
    // 挥剑（sword）是擎天专属根级故事线，就地展开
    root_yaw += over_yaw_extra(p, ra);
    let mut sword_dx = 0.0f32;
    let mut sword_dy = 0.0f32;
    let mut sword_yaw = 0.0f32;
    let mut sword_pitch = 0.0f32;
    if let Some((name, ph)) = &p.over {
        // 挥剑·圆弧斩：右踏步+下沉+右转蓄力 → 向前劈（回正面+身体前倾，
        // 像扑向前劈砍）→ 半圆横扫（跨步左移+左转）→ 剑收左肩侧后定格
        // → 归位。转身是 root_yaw、踏步是平移、重心是下压、前倾是
        // sword_pitch（绕脚底，正=向 +z 观众方向倾）——手臂只是发力链末端
        if name == "sword" {
            let e = |x: f32| {
                let x = x.clamp(0.0, 1.0);
                x * x * (3.0 - 2.0 * x)
            };
            let (px, py_, pyw, pp) = if *ph < 0.20 {
                let u = e(*ph / 0.20);
                (1.2 * u, -0.9 * u, -0.55 * u, -0.09 * u) // 蓄力：右踏+弓步下沉+右转+微后仰
            } else if *ph < 0.34 {
                let u = e((*ph - 0.20) / 0.14);
                (
                    1.2 - 4.4 * u,
                    -0.9 + 0.1 * u,
                    -0.55 + 0.55 * u,
                    -0.09 + 0.39 * u,
                ) // 劈：回正面+前倾扑劈+深沉
            } else if *ph < 0.52 {
                let u = e((*ph - 0.34) / 0.18);
                (-3.2 - 0.7 * u, -0.8, 0.3 * u, 0.30 - 0.06 * u) // 半圆横扫：左移+左转+保持前倾
            } else if *ph < 0.72 {
                let u = e((*ph - 0.52) / 0.20);
                (-3.9, -0.8 + 0.15 * u, 0.3 - 0.1 * u, 0.24 - 0.16 * u) // 定格：微回升
            } else {
                let u = e((*ph - 0.72) / 0.28);
                (
                    -3.9 * (1.0 - u),
                    -0.65 * (1.0 - u),
                    0.2 * (1.0 - u),
                    0.08 * (1.0 - u),
                ) // 归位
            };
            sword_dx = px * ra;
            sword_dy = py_ * ra;
            sword_yaw = pyw * ra;
            sword_pitch = pp * ra;
        }
    }
    let walk_hop = if p.moving {
        -p.walk_phase.cos().abs() * 0.45
    } else {
        0.0
    };
    // 跳舞：根 yaw 转体+入场甩身（乘 ra——载具形态不转）；snap 风格叠每拍
    // 机械 tick（拍点瞬间的顿挫），身体随拍微前倾顶节拍
    if p.dance != 0.0 {
        let (w, key, _fl, ent) = dance_phases(p.dance, p.dance_style, p.dance_beat);
        let bp = if p.dance > 0.0 {
            beat_pulse(p.dance_beat, p.dance_style)
        } else {
            0.0
        };
        let tick = if p.dance_style.snap() { 0.12 * bp } else { 0.0 };
        sword_yaw += ((key.ry + tick) * w + ent * w) * ra;
        sword_pitch += 0.05 * bp * w * ra;
    }
    root_yaw += sword_yaw; // 转身斩的身体朝向（分支内已乘 ra）
                           // 办公转身 45°：正面→斜向观众，配合桌椅从身后滑入（乘 ra 同上）
    if p.work != 0.0 {
        root_yaw = root_yaw * (1.0 - work_turn * ra) - std::f32::consts::FRAC_PI_4 * work_turn * ra;
    }
    let sq = p.squash.clamp(0.0, 1.0);
    // 故事旋转夹在整体 yaw 与缩放之间：veh_yaw/lean 作用于最终载具（外层），
    // 转身+扑倒作用于模型本体（内层），缩放最内层
    RootParams {
        tx: sword_dx,
        ty: bob + hop + walk_hop + lift + arc + hover + sword_dy,
        tz: 0.0,
        yaw: root_yaw,
        roll: 0.0,
        pitch: sword_pitch, // 劈砍前倾（挥剑姿势覆盖）
        inner: Mat4::from_rotation_z(-std::f32::consts::FRAC_PI_2 * roll_a)
            * Mat4::from_rotation_y(std::f32::consts::FRAC_PI_2 * yaw_a),
        sx: sx * (1.0 + 0.18 * sq),
        sy: sy * (1.0 - 0.18 * sq),
        sz: 1.0,
    }
}
