//! 薇拉（vera）：写实装甲少女（SKV_ 真实比例骨架，build_vera 装配）。

use super::{
    plain, rgb, Appearance, EyeKind, PartColors, SkinDef, HUMAN_ACTIONS, SKV_ARM_SPLAY,
    SKV_HEAD_DY, SKV_HEAD_Z, SKV_HIP, SKV_KNEE_LEN, SKV_NECK, SKV_SHOULDER,
};
use crate::model::{
    face, hinge_point, jmat, joints, root_params_human, AltShape, BoxDef, FaceP, Pose, TriJ,
};
use glam::{Mat4, Vec3};

/// 皮肤定义（配色/几何照抄原 scheme 表，逐位不变）。
pub const SKIN: SkinDef = SkinDef {
    id: "vera",
    name: "薇拉",
    colors: PartColors {
        skin: rgb(0x3a5cc2),  // 主装甲：钴蓝金属
        hair: rgb(0x1b2448),  // 暗部/内衬/关节/发色阴影
        shirt: rgb(0x6b93f2), // 高光装甲板与滚边
        pants: rgb(0x33519e), // 腿甲（比主装甲深半档）
        shoes: rgb(0x10152c), // 鞋跟/鞋底深色
        eye: rgb(0xaef4ff),   // 冰蓝发光杏眼
    },
    appearance: plain(EyeKind::Glow),
    build: build_vera,
    root_base: root_params_human,
    actions: HUMAN_ACTIONS,
    work_geo: (6.5, 5.9, 13.3, 1.08), // 腿长（膝 y7.65），坐得高
    walk_alt: AltShape::Jet,
    dance_default: None,
    office_say: None,
    vehicle_morph: false,
    bonfire_always: false,
};

// ==================== 装甲姑娘（薇拉） ====================
// 参考写实系全身装甲手办：钴蓝金属全身甲、真实 7.5 头身（头仅 4.1u，
// 与霓霓的 Q 版大头是两条路线），女性感来自轮廓——胸甲、蜂腰、阔髋、
// 长腿高跟。分段腹甲、尖刺肩甲/护腕/长靴、全封闭头盔+发光杏眼。
// 零贴图不变；金属质感靠同色系三档明度分板 + 少量白色高光三角。

/// 唇色（不随皮肤预设，参考像的唇是唯一的非蓝暖色点）
const VERA_LIP: [f32; 3] = [0.85, 0.45, 0.52];

pub fn build_vera(p: &Pose, colors: &PartColors, app: &Appearance) -> (Vec<BoxDef>, Vec<TriJ>) {
    let j = joints(p);
    let f = face(p, colors, app);
    let armor = colors.skin; // 主装甲钴蓝
    let dark = colors.hair; // 暗部/内衬/关节
    let trim = colors.shirt; // 高光装甲板
    let leg = colors.pants; // 腿甲
    let sole = colors.shoes; // 鞋跟/鞋底
    let glow = colors.eye; // 发光件

    let mut boxes: Vec<BoxDef> = Vec::with_capacity(60);
    let mut tris: Vec<TriJ> = Vec::with_capacity(48);

    // 关节几何在模块级骨架常量表（SKV_*：真实比例，颈 y26.5 / 肩 y25.45 /
    // 髋 y14.6，脚底 0，头顶 ~31.9）

    // ---- 装配宏（同 build_girl 的教训：用宏不用闭包） ----
    macro_rules! stat {
        ($x:expr, $y:expr, $z:expr, $half:expr, $col:expr $(,)?) => {
            boxes.push(BoxDef {
                pivot: Vec3::ZERO,
                offset: Vec3::new($x, $y, $z),
                half: $half,
                yaw: 0.0,
                pitch: 0.0,
                roll: 0.0,
                col: $col,
                a: 1.0,
            })
        };
    }
    // 头部件（随头关节）
    macro_rules! hpart {
        ($dx:expr, $dy:expr, $dz:expr, $half:expr, $col:expr $(,)?) => {
            boxes.push(BoxDef {
                pivot: Vec3::new(SKV_NECK.0, SKV_NECK.1, 0.0),
                offset: Vec3::new($dx, SKV_HEAD_DY + $dy, SKV_HEAD_Z + $dz),
                half: $half,
                yaw: j.head_yaw,
                pitch: j.head_pitch,
                roll: j.head_roll_sit,
                col: $col,
                a: 1.0,
            })
        };
    }
    // 头三角（局部坐标相对头中心）
    macro_rules! htri {
        ($pts:expr, $col:expr, $a:expr $(,)?) => {
            tris.push(TriJ {
                m: jmat(
                    Vec3::new(SKV_NECK.0, SKV_NECK.1, 0.0),
                    j.head_yaw,
                    j.head_pitch,
                    j.head_roll_sit,
                    Vec3::new(0.0, SKV_HEAD_DY, SKV_HEAD_Z),
                ),
                pts: $pts,
                col: $col,
                a: $a,
            })
        };
    }
    macro_rules! wtri {
        ($m:expr, $pts:expr, $col:expr, $a:expr $(,)?) => {
            tris.push(TriJ {
                m: $m,
                pts: $pts,
                col: $col,
                a: $a,
            })
        };
    }
    // 臂部件（随臂关节；pivot ±2.0、y 25.45；恒定外张 0.2 让手臂离开躯干轮廓）
    macro_rules! apart {
        ($s:expr, $dy:expr, $half:expr, $col:expr $(,)?) => {{
            let (roll, pitch) = if $s < 0.0 {
                (j.arm_roll_l, j.arm_pitch_l)
            } else {
                (j.arm_roll_r, j.arm_pitch_r)
            };
            boxes.push(BoxDef {
                pivot: Vec3::new($s * SKV_SHOULDER.0, SKV_SHOULDER.1, 0.0),
                offset: Vec3::new(0.0, $dy, 0.0),
                half: $half,
                yaw: 0.0,
                pitch,
                roll: roll + $s * SKV_ARM_SPLAY,
                col: $col,
                a: 1.0,
            })
        }};
    }
    macro_rules! atri {
        ($s:expr, $dy:expr, $pts:expr, $col:expr $(,)?) => {{
            let (roll, pitch) = if $s < 0.0 {
                (j.arm_roll_l, j.arm_pitch_l)
            } else {
                (j.arm_roll_r, j.arm_pitch_r)
            };
            tris.push(TriJ {
                m: jmat(
                    Vec3::new($s * SKV_SHOULDER.0, SKV_SHOULDER.1, 0.0),
                    0.0,
                    pitch,
                    roll + $s * SKV_ARM_SPLAY,
                    Vec3::new(0.0, $dy, 0.0),
                ),
                pts: $pts,
                col: $col,
                a: 1.0,
            })
        }};
    }
    // 腿部件（随腿关节；pivot ±1.05、y 14.6）
    macro_rules! lpart {
        ($s:expr, $dy:expr, $dz:expr, $half:expr, $col:expr $(,)?) => {{
            let (pitch, roll) = if $s < 0.0 {
                (j.leg_pitch_l, j.leg_roll_l)
            } else {
                (j.leg_pitch_r, j.leg_roll_r)
            };
            boxes.push(BoxDef {
                pivot: Vec3::new($s * SKV_HIP.0, SKV_HIP.1, 0.0),
                offset: Vec3::new(0.0, $dy, $dz),
                half: $half,
                yaw: 0.0,
                pitch,
                roll,
                col: $col,
                a: 1.0,
            })
        }};
    }
    macro_rules! ltri {
        ($s:expr, $dy:expr, $dz:expr, $pts:expr, $col:expr $(,)?) => {{
            let (pitch, roll) = if $s < 0.0 {
                (j.leg_pitch_l, j.leg_roll_l)
            } else {
                (j.leg_pitch_r, j.leg_roll_r)
            };
            tris.push(TriJ {
                m: jmat(
                    Vec3::new($s * SKV_HIP.0, SKV_HIP.1, 0.0),
                    0.0,
                    pitch,
                    roll,
                    Vec3::new(0.0, $dy, $dz),
                ),
                pts: $pts,
                col: $col,
                a: 1.0,
            })
        }};
    }
    // 小腿段部件：挂膝点续链（pitch+knee），klen=6.95（膝甲盒世界 y7.65 即关节标记）。
    // $dy 相对膝点的垂下位偏移（= 原挂髋 dy + 6.95）
    macro_rules! lshin {
        ($s:expr, $dy:expr, $dz:expr, $half:expr, $col:expr $(,)?) => {{
            let (pitch, roll, knee) = if $s < 0.0 {
                (j.leg_pitch_l, j.leg_roll_l, j.knee_l)
            } else {
                (j.leg_pitch_r, j.leg_roll_r, j.knee_r)
            };
            boxes.push(BoxDef {
                pivot: hinge_point($s * SKV_HIP.0, SKV_HIP.1, SKV_KNEE_LEN, pitch, roll),
                offset: Vec3::new(0.0, $dy, $dz),
                half: $half,
                yaw: 0.0,
                pitch: pitch + knee,
                roll,
                col: $col,
                a: 1.0,
            })
        }};
    }
    macro_rules! lshin_tri {
        ($s:expr, $dy:expr, $dz:expr, $pts:expr, $col:expr $(,)?) => {{
            let (pitch, roll, knee) = if $s < 0.0 {
                (j.leg_pitch_l, j.leg_roll_l, j.knee_l)
            } else {
                (j.leg_pitch_r, j.leg_roll_r, j.knee_r)
            };
            tris.push(TriJ {
                m: jmat(
                    hinge_point($s * SKV_HIP.0, SKV_HIP.1, SKV_KNEE_LEN, pitch, roll),
                    0.0,
                    pitch + knee,
                    roll,
                    Vec3::new(0.0, $dy, $dz),
                ),
                pts: $pts,
                col: $col,
                a: 1.0,
            })
        }};
    }

    // ---- 躯干：真脖子 + 胸甲 → 四段渐进收腰 → 阔髋甲（沙漏对比全在这） ----
    stat!(0.0, 27.15, 0.05, Vec3::new(0.42, 0.55, 0.42), armor); // 颈（露出的一截）
    stat!(0.0, 25.0, 0.0, Vec3::new(1.55, 0.8, 1.0), trim); // 锁骨板
    stat!(0.0, 23.5, 0.05, Vec3::new(2.15, 1.25, 1.15), armor); // 胸甲主板
    stat!(0.0, 21.6, 0.0, Vec3::new(1.5, 0.7, 0.98), armor); // 胸下肋板
    stat!(0.0, 20.5, 0.0, Vec3::new(1.45, 0.38, 0.95), trim); // 腹甲带 1
    stat!(0.0, 19.7, 0.0, Vec3::new(1.25, 0.38, 0.9), armor); // 腹甲带 2
    stat!(0.0, 18.95, 0.0, Vec3::new(1.08, 0.38, 0.86), trim); // 腹甲带 3（蜂腰）
    stat!(0.0, 18.1, 0.0, Vec3::new(1.0, 0.35, 0.82), dark); // 腰缝（内衬）
    stat!(0.0, 17.35, 0.0, Vec3::new(1.15, 0.38, 0.88), armor); // 腹甲带 4
    stat!(0.0, 15.55, 0.0, Vec3::new(2.3, 1.35, 1.32), armor); // 髋甲（比胸宽）
    stat!(0.0, 26.15, 0.0, Vec3::new(0.85, 0.42, 0.75), trim); // 低领甲（露出脖子）
    stat!(0.0, 13.95, 0.0, Vec3::new(1.3, 0.5, 1.0), dark); // 内衬短裤（盖髋缝）
    for s in [-1.0f32, 1.0] {
        // 胸型（体积感的主角，前凸 0.68）
        stat!(s * 0.95, 23.15, 0.68, Vec3::new(0.85, 0.92, 1.08), armor);
        // 髋侧翼（髂骨甲，往上收的髂嵴切边）
        stat!(s * 1.9, 16.0, 0.0, Vec3::new(0.6, 1.05, 1.2), armor);
        // 臀（正面藏进髋甲轮廓内，侧面/转身才可见）
        stat!(s * 0.68, 14.9, -0.9, Vec3::new(0.68, 0.8, 0.55), armor);
        // 斜方肌（颈→肩的陡斜坡，窄而不挂衣架）
        for z in [0.45f32, -0.45] {
            wtri!(
                Mat4::IDENTITY,
                [
                    Vec3::new(s * 0.55, 26.45, z),
                    Vec3::new(s * 1.85, 25.55, z),
                    Vec3::new(s * 0.55, 25.15, z),
                ],
                armor,
                1.0,
            );
        }
        // 领翼（领甲向上收到下颌两侧）
        wtri!(
            Mat4::IDENTITY,
            [
                Vec3::new(s * 0.3, 27.5, 0.55),
                Vec3::new(s * 0.9, 25.9, 0.68),
                Vec3::new(s * 0.9, 26.7, 0.58),
            ],
            armor,
            1.0,
        );
        // 胸部高光（金属镜面感的小白三角）
        wtri!(
            Mat4::IDENTITY,
            [
                Vec3::new(s * 0.65, 23.9, 1.64),
                Vec3::new(s * 1.3, 23.5, 1.64),
                Vec3::new(s * 0.9, 22.9, 1.64),
            ],
            [1.0, 1.0, 1.0],
            0.4,
        );
        // 髋甲高光
        wtri!(
            Mat4::IDENTITY,
            [
                Vec3::new(s * 1.1, 16.5, 1.36),
                Vec3::new(s * 2.0, 16.0, 1.36),
                Vec3::new(s * 1.55, 15.2, 1.36),
            ],
            [1.0, 1.0, 1.0],
            0.3,
        );
    }
    // 腹甲中线（分段腹甲的分割阴影线）
    stat!(0.0, 19.7, 0.9, Vec3::new(0.05, 1.2, 0.05), dark);
    // 胸中缝 + 发光徽记
    stat!(0.0, 23.5, 1.52, Vec3::new(0.06, 1.0, 0.05), trim);
    wtri!(
        Mat4::IDENTITY,
        [
            Vec3::new(0.0, 24.41, 1.6),
            Vec3::new(0.16, 24.25, 1.6),
            Vec3::new(0.0, 24.09, 1.6),
        ],
        glow,
        0.9,
    );
    wtri!(
        Mat4::IDENTITY,
        [
            Vec3::new(0.0, 24.41, 1.6),
            Vec3::new(0.0, 24.09, 1.6),
            Vec3::new(-0.16, 24.25, 1.6),
        ],
        glow,
        0.9,
    );

    // ---- 手臂：尖刺肩甲 + 臂甲 + 护手 + 甲手（外张 0.12 离开躯干轮廓） ----
    for s in [-1.0f32, 1.0] {
        apart!(s, -0.52, Vec3::new(0.85, 0.55, 1.0), trim); // 肩甲圆顶
        apart!(s, -1.05, Vec3::new(0.72, 0.16, 0.9), dark); // 肩甲下缘
        apart!(s, -1.65, Vec3::new(0.46, 0.48, 0.46), armor); // 三角肌
        apart!(s, -3.5, Vec3::new(0.38, 1.85, 0.38), armor); // 上臂
        apart!(s, -5.5, Vec3::new(0.44, 0.36, 0.44), trim); // 肘甲
        apart!(s, -7.55, Vec3::new(0.4, 1.7, 0.4), armor); // 前臂护手
        apart!(s, -9.35, Vec3::new(0.47, 0.22, 0.47), trim); // 腕口
        apart!(s, -10.25, Vec3::new(0.34, 0.6, 0.42), armor); // 手
        apart!(s, -11.2, Vec3::new(0.3, 0.42, 0.36), armor); // 指块
        apart!(s, -10.87, Vec3::new(0.31, 0.05, 0.37), dark); // 指缝阴影线
                                                              // 肩甲尖刺 ×3（立起的竖三角）
        for xi in [-0.4f32, 0.0, 0.4] {
            atri!(
                s,
                -0.28,
                [
                    Vec3::new(xi - 0.14, 0.26, -0.3),
                    Vec3::new(xi + 0.14, 0.26, -0.3),
                    Vec3::new(xi, 0.9, -0.3),
                ],
                trim,
            );
        }
        // 护手正面铆钉 ×3（朝相机方向才看得见）
        for dy in [-6.85f32, -7.55, -8.25] {
            atri!(
                s,
                dy,
                [
                    Vec3::new(-0.12, 0.1, 0.42),
                    Vec3::new(0.12, 0.1, 0.42),
                    Vec3::new(0.0, 0.1, 0.68),
                ],
                trim,
            );
        }
    }

    // ---- 腿：过膝高跟长靴（细渐变：大腿→膝→小腿→踝，腿缝并拢） ----
    // 膝点 klen=6.95：大腿段（翻边+靴筒+铆钉）挂髋，膝甲以下（小腿/踝/脚/细跟）挂膝续链
    for s in [-1.0f32, 1.0] {
        lpart!(s, -1.0, 0.0, Vec3::new(0.95, 0.28, 1.05), trim); // 靴口翻边
        lpart!(s, -3.75, 0.0, Vec3::new(0.88, 2.65, 0.9), leg); // 靴筒（大腿段）
        lshin!(s, 0.0, 0.06, Vec3::new(0.62, 0.45, 0.7), trim); // 膝甲（世界 y7.65，即关节标记）
        lshin!(s, -2.9, 0.0, Vec3::new(0.5, 2.45, 0.56), leg); // 小腿
        lshin!(s, -5.7, 0.0, Vec3::new(0.32, 0.42, 0.4), leg); // 踝
        lshin!(s, -6.45, 0.32, Vec3::new(0.44, 0.28, 0.95), leg); // 脚台
        lshin!(s, -7.35, 0.75, Vec3::new(0.36, 0.06, 0.48), sole); // 鞋底前掌
        lshin!(s, -7.2, -0.28, Vec3::new(0.17, 0.4, 0.17), sole); // 细跟
                                                                  // 膝甲前刺
        lshin_tri!(
            s,
            0.0,
            0.8,
            [
                Vec3::new(-0.26, 0.26, 0.0),
                Vec3::new(0.26, 0.26, 0.0),
                Vec3::new(0.0, 0.0, 0.45),
            ],
            trim,
        );
        // 小腿后凸（腓肠肌轮廓）
        lshin_tri!(
            s,
            -2.65,
            -0.58,
            [
                Vec3::new(-0.34, 0.75, 0.0),
                Vec3::new(0.34, 0.75, 0.0),
                Vec3::new(0.0, -0.5, 0.0),
            ],
            leg,
        );
        // 尖鞋头（斜切到地的楔形）
        lshin_tri!(
            s,
            -6.45,
            0.32,
            [
                Vec3::new(-0.38, 0.26, 0.0),
                Vec3::new(0.38, 0.26, 0.0),
                Vec3::new(0.05, -1.05, 0.95),
            ],
            leg,
        );
        // 靴筒正面铆钉 ×3
        for dy in [-2.3f32, -3.1, -3.9] {
            ltri!(
                s,
                dy,
                0.92,
                [
                    Vec3::new(-0.11, 0.09, 0.0),
                    Vec3::new(0.11, 0.09, 0.0),
                    Vec3::new(0.0, 0.09, 0.24),
                ],
                trim,
            );
        }
    }

    // ---- 头：人类头形（宽颅顶+圆顶台阶+四级锥度收窄；盔面只开眼缝，拒绝"摄像头横带"） ----
    hpart!(0.0, 0.75, 0.0, Vec3::new(1.22, 0.75, 1.25), armor); // 颅腔（宽>高，读作椭圆颅顶）
    hpart!(0.0, 1.32, -0.12, Vec3::new(0.8, 0.32, 0.95), armor); // 圆顶二级（破平顶，中央再拱一级）
    hpart!(0.0, 0.84, -0.42, Vec3::new(1.26, 0.72, 0.95), dark); // 后掠发冠（侧后只露薄发层）
    hpart!(0.0, -0.4, 0.02, Vec3::new(0.98, 0.6, 1.1), armor); // 面中区（比颅窄，向下收窄）
    hpart!(-0.72, -0.85, 0.24, Vec3::new(0.34, 0.34, 0.85), armor); // 左颊甲（颧骨外扩点）
    hpart!(0.72, -0.85, 0.24, Vec3::new(0.34, 0.34, 0.85), armor); // 右颊甲
    hpart!(0.0, -1.32, 0.1, Vec3::new(0.44, 0.4, 0.78), armor); // 颌甲（外露的下巴）
    htri!(
        [
            Vec3::new(-0.26, -1.62, 1.0),
            Vec3::new(0.26, -1.62, 1.0),
            Vec3::new(0.0, -2.0, 0.94),
        ],
        armor,
        1.0, // 下巴尖
    );

    // ---- 脸：暗色面甲（visor）+ 发光杏眼 + 睫线 —— 全封闭盔的经典塞博姑娘前脸 ----
    let FaceP {
        sclera_col: _,
        pupil_col,
        pupil_w: _,
        eye_h,
        pupil_h: _,
        gaze_dx,
        gaze_dy,
        mouth_h,
        mouth_w: _,
    } = f;
    // 眼缝（中央窄窗——横贯全脸的暗带+双发光点是"摄像头读感"的元凶，收窄成头盔眼窗）
    hpart!(0.0, 0.34, 1.26, Vec3::new(0.6, 0.38, 0.1), dark);
    // 鼻梁柱（竖起的装甲柱把眼缝切成两个眼窗——"一张脸"的人类结构）
    hpart!(0.0, 0.02, 1.3, Vec3::new(0.13, 0.55, 0.1), armor);
    // 颊柱（眼缝两侧的装甲边柱，纵向框住眼窗）
    hpart!(-0.84, 0.3, 1.26, Vec3::new(0.26, 0.6, 0.12), armor);
    hpart!(0.84, 0.3, 1.26, Vec3::new(0.26, 0.6, 0.12), armor);
    // 盔体眉线板（眼缝上缘的装甲结构线）
    hpart!(0.0, 0.98, 1.28, Vec3::new(1.0, 0.07, 0.09), trim);
    for s in [-1.0f32, 1.0] {
        // 发光杏眼（在眼缝内；高度跟随 eye_h——睡觉闭合成细线；随视线滑动）
        let eh = eye_h.clamp(0.0, 1.2);
        hpart!(
            s * 0.33 + gaze_dx * 0.22,
            0.34 + gaze_dy * 0.25,
            1.35,
            Vec3::new(0.21 * (0.6 + 0.4 * eh), (0.13 * eh).max(0.02), 0.06),
            pupil_col,
        );
        // 上睫线（内低外高，外眼角上挑）
        htri!(
            [
                Vec3::new(s * 0.14, 0.56, 1.44),
                Vec3::new(s * 0.55, 0.7, 1.44),
                Vec3::new(s * 0.55, 0.58, 1.44),
            ],
            dark,
            1.0,
        );
        // 眼角翼（超出外眼角的勾）
        htri!(
            [
                Vec3::new(s * 0.55, 0.7, 1.44),
                Vec3::new(s * 0.72, 0.78, 1.44),
                Vec3::new(s * 0.55, 0.58, 1.44),
            ],
            dark,
            1.0,
        );
        // 两侧发绺（细暗片框住脸缘，垂到颌部）
        hpart!(s * 1.08, -0.42, 0.95, Vec3::new(0.13, 1.0, 0.4), dark);
    }
    // 鼻梁高光（竖向光泽条，落在鼻梁柱左缘）
    htri!(
        [
            Vec3::new(-0.12, 0.5, 1.44),
            Vec3::new(-0.03, 0.56, 1.44),
            Vec3::new(-0.08, 0.05, 1.44),
        ],
        [1.0, 1.0, 1.0],
        0.3,
    );
    // 鼻影（鼻梁柱下端向下收敛的小三角）
    htri!(
        [
            Vec3::new(-0.08, -0.48, 1.18),
            Vec3::new(0.08, -0.48, 1.18),
            Vec3::new(0.0, -0.66, 1.24),
        ],
        dark,
        0.25,
    );
    // 唇（面中区前缘，说话时轻微张开）
    htri!(
        [
            Vec3::new(-0.2, -0.72, 1.18),
            Vec3::new(0.2, -0.72, 1.18),
            Vec3::new(0.0, -0.72 - 0.16 - 0.2 * (mouth_h - 0.35), 1.22),
        ],
        VERA_LIP,
        1.0,
    );
    // 下颌影（向下巴渐暗，暗示收窄的锥形下巴）
    htri!(
        [
            Vec3::new(-0.28, -1.28, 1.0),
            Vec3::new(0.28, -1.28, 1.0),
            Vec3::new(0.0, -1.72, 1.04),
        ],
        dark,
        0.25,
    );

    (boxes, tris)
}
