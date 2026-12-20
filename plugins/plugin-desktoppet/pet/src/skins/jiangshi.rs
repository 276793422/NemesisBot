//! 僵尸（jiangshi）：清代官服（顶戴花翎+黄符+补子朝珠；走=僵尸跳、睡=棺材故事线、办公=巡逻跳，build_jiangshi 装配）。

use super::{
    asm_apart, asm_atri, asm_hpart, asm_htri, asm_lpart, asm_lshin, asm_stat, asm_wtri, plain, rgb,
    Appearance, EyeKind, PartColors, SkinDef, JS_ACTIONS, WORK_HUMAN,
};
use crate::actions::{beat_pulse, dance_phases, stand_coffin_phases};
use crate::model::{
    face, joints, jump_squash, over_yaw_extra, AltShape, BoxDef, FaceP, Joints, Pose, RootParams,
    TriJ, MOUTH,
};
use glam::{Mat4, Vec3};

/// 皮肤定义（配色/几何照抄原 scheme 表，逐位不变）。
pub const SKIN: SkinDef = SkinDef {
    id: "jiangshi",
    name: "僵小宝",
    colors: PartColors {
        skin: rgb(0x9fb8a8),  // 青白尸肤（灰绿白）
        hair: rgb(0x14100e),  // 辫子黑
        shirt: rgb(0x27384f), // 石青官袍主色
        pants: rgb(0x1a2637), // 官袍暗部/帽檐/裤
        shoes: rgb(0x10151c), // 官靴黑
        eye: rgb(0x9fe870),   // 幽绿发光瞳
    },
    appearance: plain(EyeKind::Glow),
    build: build_jiangshi,
    root_base: root_params_jiangshi,
    actions: JS_ACTIONS,
    work_geo: WORK_HUMAN, // 人类标准骨架（办公=巡逻跳，坐深不消费）
    walk_alt: AltShape::Jet,
    dance_default: Some("jiangshi"),
    office_say: Some("巡逻中"),
    vehicle_morph: false,
    bonfire_always: true, // 任何舞风都点篝火（僵尸标志）
};

// 双臂平举僵直、双脚并拢直挺跳、站着歪头睡、wave 左右摇摆、Jiangshi 舞绕篝火。
// 装配：清代官服全套——顶戴花翎凉帽（红缨+后垂孔雀翎）、额前黄符垂脸（朱砂
// 符文，眼睛从符下缘露出）、长辫、补子、朝珠、马蹄袖、长指甲爪、獠牙、
// 四片袍摆。人类标准骨架（腿 pivot±1.8 膝 5.6）⇒ 坐/办公等既有姿势免费继承。

// —— 僵尸固定色（不走色槽：符纸/朱砂/金/翎羽等经典配色，照 LOLITA_CAR_RED 惯例） ——
pub(crate) const JS_TALISMAN: [f32; 3] = [0.92, 0.80, 0.30]; // 黄符纸
pub(crate) const JS_CINNABAR: [f32; 3] = [0.75, 0.15, 0.12]; // 朱砂（符文/红缨/帽塔）
const JS_GOLD: [f32; 3] = [0.78, 0.62, 0.28]; // 金（补子框/顶珠/腰带扣/翎眼斑）
const JS_SHADOW: [f32; 3] = [0.34, 0.40, 0.36]; // 眼窝青晕（淡——太黑太凶，萌化提亮）
const JS_PLUME: [f32; 3] = [0.30, 0.45, 0.24]; // 花翎翎绿
const JS_PLUME_D: [f32; 3] = [0.24, 0.38, 0.19]; // 花翎翎绿（第二根，深半档）
const JS_NAIL: [f32; 3] = [0.78, 0.75, 0.58]; // 长指甲灰黄
const JS_FANG: [f32; 3] = [0.92, 0.93, 0.90]; // 獠牙
const JS_BEAD: [f32; 3] = [0.36, 0.25, 0.16]; // 朝珠沉香色
const JS_PATCH: [f32; 3] = [0.10, 0.14, 0.22]; // 补子内芯（深夜蓝）
const JS_BLUSH: [f32; 3] = [0.82, 0.44, 0.40]; // 腮红（萌系）

pub fn build_jiangshi(p: &Pose, colors: &PartColors, app: &Appearance) -> (Vec<BoxDef>, Vec<TriJ>) {
    let mut j = joints(p);
    jiangshi_cover(&mut j, p); // 双臂前伸/腿并拢/睡歪头/卖萌（见函数文档）
    let f = face(p, colors, app);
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
    let skin = colors.skin;
    let robe = colors.shirt; // 石青官袍
    let dark = colors.pants; // 官袍暗部/帽檐/裤
    let hair = colors.hair; // 辫子黑

    let mut boxes: Vec<BoxDef> = Vec::with_capacity(64);
    let mut tris: Vec<TriJ> = Vec::with_capacity(20);

    // ---- 装配宏：一行 shim 绑定局部名（唯一实现在模块级 asm_*） ----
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

    // ---- 腿：官裤 + 官靴 + 靴底（僵尸腿并拢直挺，关节被 jiangshi_cover 收直） ----
    for s in [-1.0f32, 1.0] {
        lpart!(s, -2.85, 0.0, Vec3::new(1.6, 2.9, 1.6), dark); // 大腿官裤
        lshin!(s, -2.55, 0.0, Vec3::new(1.45, 3.0, 1.45), dark); // 小腿官裤
        lshin!(s, -5.3, 0.35, Vec3::new(1.65, 0.85, 2.05), colors.shoes); // 官靴
        lshin!(
            s,
            -6.1,
            0.35,
            Vec3::new(1.7, 0.25, 2.15),
            [0.05, 0.06, 0.07]
        ); // 靴底
    }

    // ---- 躯干：官袍宽身 + 四片袍摆 + 腰带 + 补子 + 朝珠 ----
    stat!(0.0, 18.0, 0.0, Vec3::new(4.0, 6.0, 2.0), robe); // 袍身
    stat!(0.0, 7.3, 1.85, Vec3::new(3.7, 4.4, 0.4), robe); // 前摆
    stat!(0.0, 7.3, -1.85, Vec3::new(3.7, 4.4, 0.4), robe); // 后摆
    stat!(-3.75, 7.3, 0.0, Vec3::new(0.4, 4.4, 1.9), robe); // 左摆
    stat!(3.75, 7.3, 0.0, Vec3::new(0.4, 4.4, 1.9), robe); // 右摆
    stat!(0.0, 13.4, 0.0, Vec3::new(4.15, 0.45, 2.15), dark); // 腰带
    stat!(0.0, 13.4, 2.2, Vec3::new(0.65, 0.35, 0.12), JS_GOLD); // 金扣
                                                                 // 补子（胸腹前方框金边 + 深夜蓝内芯 + 云纹）
    stat!(0.0, 17.3, 2.06, Vec3::new(1.7, 1.7, 0.1), JS_GOLD);
    stat!(0.0, 17.3, 2.18, Vec3::new(1.4, 1.4, 0.06), JS_PATCH);
    wtri!(
        Mat4::IDENTITY,
        [
            Vec3::new(-0.7, 17.65, 2.27),
            Vec3::new(0.2, 17.65, 2.27),
            Vec3::new(-0.25, 17.15, 2.27),
        ],
        JS_CINNABAR,
        1.0,
    );
    wtri!(
        Mat4::IDENTITY,
        [
            Vec3::new(0.7, 16.95, 2.27),
            Vec3::new(-0.2, 16.95, 2.27),
            Vec3::new(0.25, 17.45, 2.27),
        ],
        JS_GOLD,
        1.0,
    );
    // 朝珠：胸前 U 形 7 珠
    for (bx, by) in [
        (-1.9f32, 21.7f32),
        (-1.25, 21.3),
        (-0.6, 21.05),
        (0.0, 20.95),
        (0.6, 21.05),
        (1.25, 21.3),
        (1.9, 21.7),
    ] {
        stat!(bx, by, 2.15, Vec3::new(0.22, 0.22, 0.22), JS_BEAD);
    }

    // ---- 臂：整条石青袖 + 马蹄袖口 + 手 + 长指甲爪（前伸由 jiangshi_cover） ----
    for s in [-1.0f32, 1.0] {
        apart!(s, -4.0, Vec3::new(1.95, 6.0, 1.95), robe); // 袖筒（全臂）
        apart!(s, -8.7, Vec3::new(2.55, 1.5, 2.55), robe); // 马蹄袖口
        apart!(s, -10.5, Vec3::new(1.05, 0.95, 1.05), skin); // 手
        for c in [-0.55f32, 0.0, 0.55] {
            atri!(
                s,
                -11.6,
                [
                    Vec3::new(c - 0.28, -0.7, 0.0),
                    Vec3::new(c + 0.28, -0.7, 0.0),
                    Vec3::new(c, -2.0, 0.0),
                ],
                JS_NAIL, // 长指甲爪
            );
        }
    }

    // ---- 头：青白颅 + 淡青眼晕 + 放大幽绿发光眼（萌） + 微笑嘴 + 小獠牙 + 腮红 ----
    hpart!(0.0, 0.0, 0.0, Vec3::new(4.0, 4.0, 3.95), skin); // 颅
    for s in [-1.0f32, 1.0] {
        hpart!(s * 2.0, 0.45, 3.86, Vec3::new(1.45, 1.05, 0.22), JS_SHADOW); // 眼窝青晕（淡）
                                                                             // 大眼萌：眼/瞳比人类 Glow 放大 1.25/1.2 倍
        hpart!(
            s * 2.0,
            0.2,
            4.05,
            Vec3::new(1.0, eye_h * 1.25, 0.3),
            sclera_col
        ); // 眼
        hpart!(
            s * 2.0 + gaze_dx,
            0.2 + gaze_dy,
            4.25,
            Vec3::new(pupil_w * 1.1, pupil_h * 1.2, 0.3),
            pupil_col,
        ); // 瞳
           // 腮红：颊侧两点（凸颅面 ≥0.1——贴面件铁律）
        hpart!(s * 3.15, -1.0, 4.0, Vec3::new(0.55, 0.32, 0.1), JS_BLUSH);
    }
    // 微笑嘴：主嘴盒（说话张合不变）+ 两端上翘嘴角盒拼出笑弧
    hpart!(
        0.0,
        -1.9,
        4.05,
        Vec3::new(mouth_w * 0.72, mouth_h, 0.28),
        MOUTH
    );
    for s in [-1.0f32, 1.0] {
        hpart!(
            s * (mouth_w * 0.72 + 0.22),
            -1.62,
            4.05,
            Vec3::new(0.3, 0.3, 0.28),
            MOUTH
        );
    }
    // 小獠牙 ×2（贴嘴角下侧的小白三角——保留僵尸标志但不凶）
    htri!(
        [
            Vec3::new(-1.05, -1.85, 4.32),
            Vec3::new(-0.72, -1.85, 4.32),
            Vec3::new(-0.88, -1.35, 4.32)
        ],
        JS_FANG,
        1.0
    );
    htri!(
        [
            Vec3::new(1.05, -1.85, 4.32),
            Vec3::new(0.72, -1.85, 4.32),
            Vec3::new(0.88, -1.35, 4.32)
        ],
        JS_FANG,
        1.0
    );
    // ---- 黄符：额前垂纸（窄长条——从帽檐垂到嘴上方，两眼之间垂下不遮
    //      眼睛与笑容；half x 0.85 < 眼内缘 1.0）+ 朱砂符文竖排 ----
    hpart!(0.0, 1.18, 4.42, Vec3::new(0.85, 2.32, 0.08), JS_TALISMAN);
    hpart!(0.0, 3.0, 4.56, Vec3::new(0.5, 0.12, 0.02), JS_CINNABAR); // 顶横
    hpart!(0.0, 2.5, 4.56, Vec3::new(0.14, 0.14, 0.02), JS_CINNABAR); // 上点
    hpart!(0.0, 1.7, 4.56, Vec3::new(0.1, 0.62, 0.02), JS_CINNABAR); // 中竖
    hpart!(0.0, 0.85, 4.56, Vec3::new(0.14, 0.14, 0.02), JS_CINNABAR); // 中点
    hpart!(0.0, 0.25, 4.56, Vec3::new(0.42, 0.1, 0.02), JS_CINNABAR); // 底横
    hpart!(0.0, -0.5, 4.56, Vec3::new(0.12, 0.12, 0.02), JS_CINNABAR); // 底点
                                                                       // ---- 顶戴花翎凉帽：宽檐 + 石青圆顶 + 朱红缨塔 + 顶珠 + 垂红缨 ----
    hpart!(0.0, 3.9, 0.0, Vec3::new(4.55, 0.42, 4.55), dark); // 帽檐
    hpart!(0.0, 4.55, 0.0, Vec3::new(3.1, 0.75, 3.1), robe); // 帽顶
    hpart!(0.0, 5.55, 0.0, Vec3::new(0.55, 0.45, 0.55), JS_CINNABAR); // 缨塔
    hpart!(0.0, 6.35, 0.0, Vec3::new(0.35, 0.35, 0.35), JS_GOLD); // 顶珠
    for s in [-1.0f32, 1.0] {
        hpart!(s * 2.4, 3.0, 0.0, Vec3::new(0.16, 1.0, 0.16), JS_CINNABAR); // 垂红缨绳
        hpart!(s * 2.4, 1.8, 0.0, Vec3::new(0.28, 0.5, 0.28), JS_CINNABAR); // 缨穗
    }
    // 花翎：帽后垂孔雀翎 ×2（绿羽三角 + 金眼斑，随头关节摆）
    htri!(
        [
            Vec3::new(0.5, 4.6, -2.6),
            Vec3::new(-0.4, 0.5, -6.6),
            Vec3::new(1.3, 0.2, -5.6)
        ],
        JS_PLUME,
        1.0
    );
    htri!(
        [
            Vec3::new(0.9, 4.4, -2.9),
            Vec3::new(1.9, 0.9, -6.2),
            Vec3::new(0.2, 0.1, -6.8)
        ],
        JS_PLUME_D,
        1.0
    );
    htri!(
        [
            Vec3::new(0.35, 2.6, -4.6),
            Vec3::new(0.75, 2.1, -4.9),
            Vec3::new(0.05, 1.9, -5.0)
        ],
        JS_GOLD,
        1.0
    );
    // ---- 长辫：帽后垂 3 节 + 辫梢红绳（随头关节摆） ----
    hpart!(0.0, -0.6, -4.3, Vec3::new(0.5, 1.5, 0.5), hair);
    hpart!(0.0, -3.3, -4.9, Vec3::new(0.42, 1.4, 0.42), hair);
    hpart!(0.0, -5.8, -5.1, Vec3::new(0.36, 1.3, 0.36), hair);
    hpart!(0.0, -7.2, -5.1, Vec3::new(0.4, 0.16, 0.4), JS_CINNABAR);

    (boxes, tris)
}

// ==================== 塞博几何姑娘（霓霓） ====================
// 全部由方块（方形）+ 单三角拼装的低多边形造型：肉色紧身衣、V 下巴、
// 三撮刘海、双马尾（随步伐摆动）、沙漏躯干、露肩、过膝靴+三角鞋跟、
// 耳机、胸口发光核心、头顶环绕霓虹三角。不使用任何贴图。

/// 僵尸 idle 卖萌窗：完全静止时每 9s 一次、[7.0,8.6]s 的半正弦包络（0..1）。
/// 头部卖萌在 jiangshi_cover、身体微晃在 root_jiangshi——共用这一个包络源。
fn moe_amount(p: &Pose) -> f32 {
    let idle = !p.moving
        && p.sit < 0.1
        && p.over.is_none()
        && p.dance == 0.0
        && p.jump.is_none()
        && !p.dragging
        && p.work == 0.0;
    if !idle {
        return 0.0;
    }
    let u = p.t.rem_euclid(9.0);
    if (7.0..8.6).contains(&u) {
        (std::f32::consts::PI * (u - 7.0) / 1.6).sin()
    } else {
        0.0
    }
}

/// 巡逻侧身包络（root_jiangshi 转身混合与 jiangshi_cover 压臂共用）：
/// work>0 起步 0.5s 转身到位；work<0 退场随 fade 滑回正面/平举，接缝闭合。
fn patrol_side(p: &Pose) -> f32 {
    if p.work > 0.0 {
        (p.work / 0.5).clamp(0.0, 1.0)
    } else if p.work < 0.0 {
        (1.0 + p.work / 1.5).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// 僵尸关节覆盖（joints() 之后调用）：标志性"双臂平举僵直"贯穿一切状态——
/// 走路/待机/睡觉/被抓/打招呼/跳舞全部覆盖（僵尸的关节是不弯的！）。
/// 办公时间对僵尸 = 左右巡逻跳（见 root_jiangshi），同样保持前伸僵直。
/// 绕篝火/僵尸跳是 root 级运动，在 root_jiangshi。
pub(crate) fn jiangshi_cover(j: &mut Joints, p: &Pose) {
    let t = p.t;

    // —— 立棺睡眠（特效三）：双臂由故事线驱动"前伸(−1.5) ↔ 放下(0)"——
    //     围板时前伸、入睡放下（草图步4）、唤醒击穿段快速抬起打穿盖板；
    //     退场倒放从 SC_JUMP 起步（手未放下）接站姿，臂恒直无 t 项（僵尸
    //     直挺挺不动——击穿末态与倒放起点逐位一致，接缝零闪跳） ——
    if p.sleep_fx >= 1.5 && p.sleep_phase != 0.0 {
        let fx = stand_coffin_phases(p.sleep_phase.abs());
        let down = fx.hands * (1.0 - fx.punch); // 放下量；击穿时快速收回前伸
        let fwd = -1.5 + 1.5 * down;
        j.arm_pitch_l = fwd;
        j.arm_pitch_r = fwd;
        // roll 收直 ±0.03（照躺棺）：垂手时袖口外缘 ~6.3 已比袍身宽（手臂
        // 轮廓可见）；再外张会让 9.3 长的垂臂把袖头甩出侧壁外墙（w 帧实证
        // 深蓝三角穿帮）——梯形壁内 7.5 装不下大外张
        j.arm_roll_l = -0.03;
        j.arm_roll_r = 0.03;
        // 僵尸腿恒直（关节不弯人设），立棺里直挺挺站立
        j.leg_pitch_l = 0.0;
        j.leg_pitch_r = 0.0;
        j.knee_l = 0.0;
        j.knee_r = 0.0;
        j.head_roll_sit = 0.0; // 立棺不歪头（躺棺/站睡才歪）
                               // 头也不转头/不点头：唤醒后回到 Idle 态，gaze 会追鼠标（yaw 最大
                               // 0.55rad）——帽檐前角绕 y 转出 z 6.26 > 盖板前脸 4.9，头脸从盖板
                               // 里"穿帮"（Sleep 中 gaze 恒 0 所以睡着没事）。故事全程钉直，
                               // 与 Sleep 态零视线无缝衔接（僵尸直挺挺人设也本不该转头）。
        j.head_yaw = 0.0;
        j.head_pitch = 0.0;
        return;
    }

    // —— 躺棺睡眠特效（特效二）：直腿沉坐（僵尸关节不弯）。双臂恒前伸贯穿全程
    //     （草图 0/1：跳落、深坐两态臂都前伸——坐时=画面水平平伸搭右沿、
    //     躺平后随身体指向天；合盖后臂尖藏进盖板板厚内不可见，无需放下）——
    if p.sleep_fx < 1.5 && p.sleep_phase != 0.0 {
        j.arm_pitch_l = -1.5 + 0.06 * (t * 1.6).sin();
        j.arm_pitch_r = -1.5 + 0.06 * (t * 1.6).sin();
        // roll 收直（±0.03 照走路）：外张 ±0.25 会把袖口甩到局部 x 8.25，
        // 出窗——shift 预算按直臂袖口 6.4 算的
        j.arm_roll_l = -0.03;
        j.arm_roll_r = 0.03;
        // 盘坐折腿：僵尸腿恒直（关节不弯人设）——身体直挺挺沉进棺内，
        // 腿的下段被棺槽/盖板/窗口底遮挡，无需折腿
        j.leg_pitch_l = 0.0;
        j.leg_pitch_r = 0.0;
        j.knee_l = 0.0;
        j.knee_r = 0.0;
        j.head_roll_sit = 0.0;
        return;
    }

    // —— 双臂：静止 = 恒前伸（-1.5 ≈ 水平偏上 9°，微浮呼吸 + 左右微开）；
    // 移动同样前伸直臂（用户钦定：侧身跳双臂要伸直，像正常时一样——侧身
    // 后臂指移动方向，走路触及 ~14.0 < 半窗 14.44 ✓）；巡逻时中心横移吃
    // AMP 预算，臂随转身包络压到 -0.95 前下伸爪（见 root_jiangshi 的 AMP），
    // 定角不哆嗦（±0.08 浮动会把触及顶到 14.9 出窗）；退场随包络滑回平举
    let (fwd, roll) = if p.moving {
        (-1.5 + 0.08 * (t * 13.0).sin(), 0.03)
    } else if p.work != 0.0 {
        (-1.5 + 0.55 * patrol_side(p), 0.03)
    } else {
        (-1.5 + 0.06 * (t * 1.6).sin(), 0.25)
    };
    j.arm_pitch_l = fwd;
    j.arm_pitch_r = fwd;
    j.arm_roll_l = -roll;
    j.arm_roll_r = roll;

    // —— 腿并拢直挺：不迈步不弯膝（行走/睡觉/被拎全收，拎起时僵尸是僵直的） ——
    j.leg_pitch_l = 0.0;
    j.leg_pitch_r = 0.0;
    j.knee_l = 0.0;
    j.knee_r = 0.0;
    j.leg_roll_l = 0.0;
    j.leg_roll_r = 0.0;

    // —— 睡觉歪头加大：人类 0.16 → 僵尸 0.38（站着枕空气枕头） ——
    if p.sit > 0.5 {
        j.head_roll_sit = 0.38;
    }

    // —— 打招呼：不举手（前伸照旧），头随身体摇摆微反摆 ——
    if let Some((name, ph)) = &p.over {
        if name == "wave" {
            j.head_yaw =
                (j.head_yaw + 0.10 * (ph * std::f32::consts::TAU * 4.0).sin()).clamp(-0.7, 0.7);
        }
    }

    // —— 跳舞：手臂下垂前伸（-1.0，僵尸垂手经典姿态；
    //     兼窗口预算：绕篝火侧向切线时触及 11.4，平举 -1.5 的 13.6 会出窗），
    //     随拍微沉（蹦跳发力感），谢幕改僵硬前躬。
    //     僵尸跳舞无条件绕篝火（任何 style——用户钦定"僵尸跳舞=绕篝火转圈跳"） ——
    if p.dance != 0.0 {
        let (w, _key, fl, _ent) = dance_phases(p.dance, p.dance_style, p.dance_beat);
        let bp = if p.dance > 0.0 {
            beat_pulse(p.dance_beat, p.dance_style) * w
        } else {
            0.0
        };
        // 垂手按 w 混合：进场从平举滑到垂手、退场滑回平举（接缝闭合）。
        // 垂到 -0.5：大圈后 45° 斜朝向是窗口最坏相位（身体对角+斜伸臂），
        // 垂得越深臂的 x 分量越小；拍点抬臂幅压到 0.08（大幅抬臂会把斜
        // 相位顶出窗）
        let fwd = -1.5 + (1.0 + 0.08 * bp) * w + 0.06 * (t * 1.6).sin();
        j.arm_pitch_l = fwd;
        j.arm_pitch_r = fwd;
        // 臂收平行（±0.03）：绕篝火朝切线时刻外八扇形会把右臂推出侧窗
        j.arm_roll_l = -0.03;
        j.arm_roll_r = 0.03;
        j.leg_pitch_l = 0.0;
        j.leg_pitch_r = 0.0;
        j.knee_l = 0.0;
        j.knee_r = 0.0;
        // 谢幕：不仰头举手，改僵硬前躬（正 pitch = 低头前倾）
        j.head_pitch = j.head_pitch * (1.0 - fl) + 0.35 * fl + 0.08 * bp;
        j.head_pitch = j.head_pitch.clamp(-0.5, 0.5);
    }

    // —— idle 卖萌窗：歪头偏头卖萌（root 微晃另算） ——
    let moe = moe_amount(p);
    if moe > 0.0 {
        j.head_yaw = 0.38 * moe;
        j.head_roll_sit = 0.20 * moe;
    }
}

/// 僵尸（jiangshi）根参数：与 root_matrix 同骨架，四处覆盖——
/// 1) 行走 = 双脚并拢直挺跳跃（经典僵尸跳）：2.4·sin²(θ/2)——顶圆润、落地
///    导数 0 有"顿一下再起跳"的停顿感，全程无 squash/stretch（僵尸跳不拉伸）；
/// 2) 睡觉不下压：去掉 -sit·3.5（僵尸站着睡，只加大歪头——jiangshi_cover）；
///    办公 = 巡逻跳（work>0 三角波横跳，见下方巡逻块）；
/// 3) wave = 绕脚底左右摇摆（Rz 夹在 yaw 与缩放之间），行走前倾压到 0.4 倍
///    （僵直身体不前倾）；
/// 4) Jiangshi 舞 = 绕篝火（同心原点）椭圆蹦跳：一圈 = 8 拍 = 一个乐句
///    （dur 取整乐句 = 整圈数），位置沿椭圆、朝向切线、每拍一跳；平移与
///    蹦跳均乘 w——进场从火心滑出、退场 beat 冻结在整拍 ×w 滑回原点，无闪跳。
///
/// 静止卖萌窗：Rz(0.05·moe) 轻微晃身（头部卖萌在 jiangshi_cover）。
/// 躺棺/立棺睡眠故事线矩阵在 root_coffin / root_stand_coffin，经
/// SLEEP_FX 注册表（sleep_root）查表接入——本函数不再手写睡眠分支。
pub(crate) fn root_params_jiangshi(p: &Pose) -> crate::model::RootParams {
    // （睡眠特效故事线的根矩阵走 SLEEP_FX 注册表——root() 顶部 sleep_root
    //     直通分发，本函数只管站姿/走跳/巡逻/舞圈的根参数。）
    let moe = moe_amount(p);
    // 呼吸 bob 保留；睡觉(sit) 不下压。僵尸办公 = 巡逻跳，无下坐无转身
    let bob = 0.22 * (p.t * 1.6).sin();
    let (hop, sx, sy) = jump_squash(p);
    // 僵尸跳：2.4·(1-cosθ)/2 = 2.4·sin²(θ/2)
    let jz = if p.moving {
        2.4 * (1.0 - p.walk_phase.cos()) * 0.5
    } else {
        0.0
    };
    let mut root_yaw = if p.moving {
        // 侧身跳：朝移动方向转身 90°（lean=±0.28 已被 anim 平滑——除以
        // 0.28 归一后过 sigmoid 式权重，起步渐转、到站 lean 回静息 −0.07
        // 权重归零自然转回正面，无闪跳）
        let w_side = ((p.lean.abs() - 0.1) / 0.18).clamp(0.0, 1.0);
        p.lean.signum() * std::f32::consts::FRAC_PI_2 * w_side
    } else {
        p.lean * 0.4 // 僵直身体：行走前倾压到 0.4 倍
    };
    if p.dragging {
        root_yaw = p.lean * 0.3 + p.sway; // 拎起时整体钟摆（关节僵直不挣扎）
    }
    root_yaw += over_yaw_extra(p, 1.0);
    let mut sway = 0.05 * moe; // 卖萌晃身
    if let Some((name, ph)) = &p.over {
        if name == "wave" {
            // 打招呼 = 左右摇摆（绕脚底，4Hz）
            sway += 0.30 * (ph * std::f32::consts::TAU * 4.0).sin();
        }
    }
    // 办公时间对僵尸 = 左右巡逻跳：从窗口中央向右跳出（三角波），
    // 到右端折返向左、到左端再折返——"屏幕上从左往右跳、再从右往左跳"。
    // 振幅 5.0：静态站姿臂外八横向半宽 8.64（袖口 2.55+肩位 3.9+roll 分量），
    // 5.0→2.8+11.5 = 14.3 < 半窗 14.44 ✓（臂前下伸爪触及 ~11.5，见
    // jiangshi_cover）；周期 10s（单程 5s，慢悠悠的僵尸巡逻感）。
    // 跳沿与走路同节奏 0.7s/跳。
    // 退场（work<0）按 1.5s 包络滑回原点（leave_work 打断时无闪移）。
    let mut dx = 0.0f32;
    let mut hop_p = 0.0f32;
    if p.work != 0.0 {
        const P: f32 = 10.0;
        const AMP: f32 = 2.8;
        let u = (p.work / P + 0.25).fract(); // 相位偏移：从中央向右起步
        let tri = if u < 0.5 {
            u * 4.0 - 1.0
        } else {
            3.0 - u * 4.0
        }; // -1..1
        let fade = if p.work > 0.0 {
            1.0
        } else {
            (1.0 + p.work / 1.5).clamp(0.0, 1.0)
        };
        dx = AMP * tri * fade;
        hop_p = 2.4
            * (std::f32::consts::PI * (p.work / 0.7).fract())
                .sin()
                .powi(2)
            * fade;
        // 侧身巡逻：右段朝 +x、左段朝 −x；起步 0.5s 转身包络、退场随 fade
        // 转回正面（配合 dx 滑回原点）。折返处 180° 掉头落在 hop 落地拍——
        // 机械感转身正配僵尸。
        let dir = if u < 0.5 { 1.0 } else { -1.0 };
        let e = patrol_side(p);
        root_yaw = root_yaw * (1.0 - e) + dir * std::f32::consts::FRAC_PI_2 * e;
    }
    // 跳舞：yaw 先按通用混合（转体/入场甩身），再叠加绕篝火
    //（僵尸跳舞无条件绕篝火——任何 style，用户钦定）
    let mut dz = 0.0f32;
    let mut hop_d = 0.0f32;
    if p.dance != 0.0 {
        let (w, key, _fl, ent) = dance_phases(p.dance, p.dance_style, p.dance_beat);
        root_yaw = root_yaw * (1.0 - w) + (key.ry + ent) * w;
        {
            // 参数角：一圈 = 8 拍。椭圆 x 半轴 6.8 / z 半轴 7.5，篝火同心在
            // 原点（build_bonfire root 同步缩 0.8）——旧版半轴 2.5 时人半宽
            // 6.5 身子泡进火圈（用户："就在篝火上面跳"）。现人贴火圈蹦（袖口
            // 偶扫火圈边，旧版是重叠 4u 踩火）。最坏相位是 45° 斜朝向（身体
            // 对角+斜伸臂触及 ~9.0）：0.707·6.8+9.0=13.8 收进半窗 14.44；
            // 左右端 ±6.8+6.5=±13.3；切线时刻位置 x=0 臂全朝 ±x 亦在窗内。
            // 起步 beat0 在 −x 端：进场 w 淡入从火心滑向左端（火同淡入 =
            // "火堆中起舞"）；退场冻结整拍 ×w 滑回原点——谢幕走入熄灭的火堆。
            const DX: f32 = 6.8;
            const DZ: f32 = 7.5;
            let a = p.dance_beat * std::f32::consts::TAU / 8.0;
            dx = -DX * a.cos() * w;
            dz = -DZ * a.sin() * w;
            let yaw_fire = (DX * a.sin()).atan2(-DZ * a.cos());
            root_yaw = root_yaw * (1.0 - w) + yaw_fire * w;
            // 每拍一跳踩鼓点（拍点落地：fract=0 → 贴地，拍中最高）
            hop_d = 2.0 * (std::f32::consts::PI * p.dance_beat.fract()).sin().powi(2) * w;
        }
    }
    RootParams {
        tx: dx,
        ty: bob + hop + jz + hop_p + hop_d,
        tz: dz,
        yaw: root_yaw,
        roll: sway,
        pitch: 0.0,
        inner: Mat4::IDENTITY,
        sx,
        sy,
        sz: 1.0,
    }
}
