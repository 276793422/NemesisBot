//! 方块小人模型 v2：对齐参考项目比例 —— 总高 32 单位，头 8×8×8 与身体同宽，
//! 双层眼睛（眼白+瞳孔，瞳孔随视线偏移）、动态嘴、鞋子、发帽+后发片、可选长发/裙装。
//! 模型坐标单位 = "MC 像素"，脚底 y=0，前脸朝 +z（相机在 +z 侧）。
//! 关节层级：肩 (y=22) / 髋 (y=12) / 脖 (y=24)。

use crate::skins::{
    Appearance, EyeKind, PartColors, SkinDef, SK_BOX_HIP, SK_BOX_KNEE_LEN, SK_HEAD, SK_HEAD_DY,
};
// 动作域统一注册表（v3 重构一期）：跳舞/姿势/睡眠特效/办公道具迁至
// src/actions/——同名导入让本文件调用点零改动；DanceStyle/sleep_fx_by_name
// 对外 re-export 保持原 API 路径（anim/app/audio 经 crate::model 引用不变）。
pub(crate) use crate::actions::sleep_fx_def; // anim.rs 帧循环经 crate::model 消费
use crate::actions::{
    apply_pose_fx, beat_pulse, build_bonfire, build_office_props, dance_phases, sample_step,
    sleep_root,
};
pub use crate::actions::{sleep_fx_by_name, DanceStyle};
use glam::{Mat4, Quat, Vec3};

const SCLERA: [f32; 3] = [246.0 / 255.0; 3];
const PUPIL: [f32; 3] = [48.0 / 255.0, 36.0 / 255.0, 30.0 / 255.0];
pub(crate) const MOUTH: [f32; 3] = [126.0 / 255.0, 74.0 / 255.0, 62.0 / 255.0];
const SCREEN: [f32; 3] = [27.0 / 255.0, 35.0 / 255.0, 46.0 / 255.0];

/// 每帧由 anim/app 填好的姿势参数。
/// 变形机器人的形态（morph 插值的端点）。
#[derive(Debug, Default, PartialEq, Clone, Copy)]
pub enum AltShape {
    #[default]
    Robot,
    Truck,
    Jet,
    /// 夜刀跑车（仅 Walk 态变形目标，由 app 按皮肤注入 walk_alt）。
    /// 变形故事线全部在 build_lolita 内按 shape_amount 编排；transformer
    /// 装配永不收到 Car（借卡车位姿兜底，仅为 match 穷尽性）。
    Car,
}

pub struct Pose {
    pub t: f32,
    /// 行走相位（moving=false 时忽略）。
    pub walk_phase: f32,
    pub moving: bool,
    /// 睡觉坐下程度 0..1。
    pub sit: f32,
    /// 视线目标，各分量 -1..1（x 正 = 屏幕右，y 正 = 屏幕上）。
    pub gaze: (f32, f32),
    /// 0 睁眼，1 闭眼。
    pub blink: f32,
    pub mouth_open: f32,
    pub eyes_wide: f32,
    pub dragging: bool,
    /// 身体朝向（弧度，行走方向的小幅倾斜）。
    pub lean: f32,
    /// 被拎起时随移动速度的摆动（弧度）。
    pub sway: f32,
    /// 姿势覆盖：(预设名, 进度 0..1)。wave/nod/shake/spin/wiggle/sword
    /// （dance 已升级为独立跳舞会话走 p.dance，不再走姿势覆盖）
    pub over: Option<(String, f32)>,
    /// 跳跃：(进度 0..1, 高度 单位)。
    pub jump: Option<(f32, f32)>,
    /// 落地/受击压缩 0..1。
    pub squash: f32,
    /// 影子缩放 0.3..1。
    pub shadow: f32,
    /// 变形插值：形态从 alt_from 到 alt_to，morph 0..1（1 = 完全处于 alt_to）。
    pub alt_from: AltShape,
    pub alt_to: AltShape,
    pub morph: f32,
    /// 载具朝向（0 = 车头/机头朝 +x，PI = 朝 -x），仅按载具形态完成度生效。
    pub veh_yaw: f32,
    /// 办公坐姿时间线（秒）：>0 = 进行中（自开始起），<0 = 退场倒计时（自结束起），
    /// 0 = 未办公。子相位（转身/桌椅/下坐）由 work_phases() 推导。
    pub work: f32,
    /// 办公下压量（单位）：臀落到椅面、脚踩地所需的 root 下沉，按皮肤几何由 app 层注入。
    pub work_drop: f32,
    /// 跳舞时间线（秒）：>0 = 进行中，<0 = 退场倒计时（谢幕归位），0 = 未跳。
    pub dance: f32,
    /// 跳舞风格（进行中有效；退场沿用，谢幕姿势按风格收）。
    pub dance_style: DanceStyle,
    /// 编舞钟当前浮点拍数（节拍从 t=0 连续起算；退场冻结在最后一整拍上）。
    pub dance_beat: f32,
    /// 睡眠特效选择：0 = 站立歪头（特效一），1 = 棺材（特效二，仅僵尸）。
    pub sleep_fx: f32,
    /// 睡眠故事时钟（秒）：Sleep 中 = 已过秒数；唤醒退场 = 从总时长倒放递减
    /// （model 层取 abs() 复用同一条入场曲线）；0 = 无。仅 sleep_fx=1 消费。
    pub sleep_phase: f32,
    /// Agent set_joint 关节级覆盖：[(关节 id, 覆盖角 rad, 权重 0..1)]，最多
    /// 4 组，权重 0 = 空槽。joints() 尾部按 w 线性混合（1 = 完全替换该关节，
    /// 回弹=权重衰减到 0），其余关节不受影响；行走/跳舞等推导照常先算再被覆盖。
    pub joint_ovr: [(u8, f32, f32); 4],
}

/// set_joint 关节名表（下标 = 覆盖 id）。角度语义与模型内部弧度同向：
/// head_pitch 正=低头；arm_pitch 正=手臂向后摆（负=前抬）；leg_pitch 正=大腿后摆。
pub const JOINT_NAMES: [&str; 13] = [
    "head_yaw",
    "head_pitch",
    "head_roll",
    "arm_roll_l",
    "arm_roll_r",
    "arm_pitch_l",
    "arm_pitch_r",
    "leg_pitch_l",
    "leg_pitch_r",
    "leg_roll_l",
    "leg_roll_r",
    "knee_l",
    "knee_r",
];

pub struct BoxDef {
    pub pivot: Vec3,
    pub offset: Vec3,
    pub half: Vec3,
    pub yaw: f32,
    pub pitch: f32,
    pub roll: f32,
    pub col: [f32; 3],
    pub a: f32,
}

impl BoxDef {
    pub(crate) fn matrix(&self) -> Mat4 {
        let rot = Mat4::from_quat(
            Quat::from_rotation_y(self.yaw)
                * Quat::from_rotation_x(self.pitch)
                * Quat::from_rotation_z(self.roll),
        );
        Mat4::from_translation(self.pivot)
            * rot
            * Mat4::from_translation(self.offset)
            * Mat4::from_scale(self.half)
    }
}

/// 关节角度：由姿势参数算出，方块小人与塞博姑娘两套装配共用。
pub struct Joints {
    pub(crate) head_yaw: f32,
    pub(crate) head_pitch: f32,
    /// 睡觉时的歪头
    pub(crate) head_roll_sit: f32,
    pub(crate) arm_roll_l: f32,
    pub(crate) arm_roll_r: f32,
    pub(crate) arm_pitch_l: f32,
    pub(crate) arm_pitch_r: f32,
    pub(crate) leg_pitch_l: f32,
    pub(crate) leg_pitch_r: f32,
    pub(crate) leg_roll_l: f32,
    pub(crate) leg_roll_r: f32,
    /// 膝弯（正=小腿相对大腿向后折；0=伸直）。腿已拆两截，坐姿类动作驱动
    pub(crate) knee_l: f32,
    pub(crate) knee_r: f32,
}

/// 第二关节（膝）的世界 pivot：大腿绕髋 (pitch,roll) 转后，距髋 klen 的点。
/// 小腿盒 pivot 用它、pitch 用 leg_pitch+knee 即可续链（knee=0 时与单段渲染一致）。
pub(crate) fn hinge_point(hx: f32, hy: f32, klen: f32, pitch: f32, roll: f32) -> Vec3 {
    Vec3::new(
        hx + klen * roll.sin(),
        hy - klen * roll.cos() * pitch.cos(),
        -klen * roll.cos() * pitch.sin(),
    )
}

/// 办公坐姿时间线（w 秒：>0 进行中，<0 退场倒计时，0 未办公）
/// → (转身, 桌椅在场, 下坐) 三个 0..1 相位。
/// 进：转身 0..0.7s → 桌椅滑入 0.5..1.3s → 屈膝下坐 1.1..2.0s（椅子先到位人再坐）。
/// 出：对称展开——起立 → 桌椅退场 → 转回正面。
pub(crate) fn work_phases(wt: f32) -> (f32, f32, f32) {
    let e = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    if wt > 0.0 {
        (e(wt / 0.7), e((wt - 0.5) / 0.8), e((wt - 1.1) / 0.9))
    } else if wt < 0.0 {
        let u = -wt;
        (
            1.0 - e((u - 0.9) / 0.6),
            1.0 - e((u - 0.6) / 0.9),
            1.0 - e(u / 0.9),
        )
    } else {
        (0.0, 0.0, 0.0)
    }
}

// 办公坐姿几何已进皮肤注册表（scheme::SkinDef.work_geo：下压/椅面/桌面/缩放
// 四元组）——按皮肤返回站姿髋高−膝高等骨架事实，桌椅道具与坐深注入共用。

pub(crate) fn joints(p: &Pose) -> Joints {
    let t = p.t;
    let (gx, gy) = p.gaze;

    // —— 头部朝向：追着视线看（我们的 rotX 正角 = 低头，所以 pitch 取反） ——
    let head_yaw = (0.55 * gx).clamp(-0.6, 0.6);
    let head_pitch = (-0.38 * gy).clamp(-0.32, 0.32);

    // —— 四肢基础姿势 ——
    let walk = p.moving.then_some(p.walk_phase);
    let sit = p.sit;
    let knee_l = 0.0f32;
    let knee_r = 0.0f32;
    let (
        arm_roll_l,
        arm_roll_r,
        mut leg_pitch_l,
        mut leg_pitch_r,
        leg_roll_l,
        leg_roll_r,
        mut arm_pitch_l,
        mut arm_pitch_r,
    ) = if p.dragging {
        // 悬空挣扎：手臂向外上举乱挥；双腿向外张开自然垂晃，随身体摆动
        (
            -(2.25 + 0.15 * (t * 7.0).sin()),
            2.25 + 0.15 * (t * 7.0 + 1.2).sin(),
            0.22 * (t * 6.0).sin() - p.sway * 1.2,
            0.22 * (t * 6.0 + std::f32::consts::PI).sin() - p.sway * 1.2,
            -(0.24 + 0.05 * (t * 5.0).sin()),
            0.24 + 0.05 * (t * 5.0 + 1.0).sin(),
            0.0,
            0.0,
        )
    } else {
        // 待机：轻微摆动
        (
            0.06 * (t * 1.6).sin(),
            -0.06 * (t * 1.6).sin(),
            0.0,
            0.0,
            0.0,
            0.0,
            0.07 * (t * 1.6 + 0.6).sin(),
            -0.07 * (t * 1.6 + 0.6).sin(),
        )
    };
    if let Some(ph) = walk {
        // 行走：双腿交替，双臂与各自对侧腿协调反摆
        let s = ph.sin();
        leg_pitch_l = sit * 1.35 + (1.0 - sit) * s * 0.5;
        leg_pitch_r = sit * 1.35 - (1.0 - sit) * s * 0.5;
        arm_pitch_l = -s * 0.45;
        arm_pitch_r = s * 0.45;
    } else if sit > 0.0 {
        leg_pitch_l = sit * 1.35;
        leg_pitch_r = sit * 1.35;
    }

    let mut j = Joints {
        head_yaw,
        head_pitch,
        head_roll_sit: if sit > 0.5 { 0.16 } else { 0.0 },
        arm_roll_l,
        arm_roll_r,
        arm_pitch_l,
        arm_pitch_r,
        leg_pitch_l,
        leg_pitch_r,
        leg_roll_l,
        leg_roll_r,
        knee_l, // 办公坐姿驱动（work 分支）
        knee_r,
    };

    // —— 姿势覆盖（动作引擎 pose 预设，注册表在 actions，查表分发） ——
    if let Some((name, ph)) = &p.over {
        let osc = |f: f32| (ph * std::f32::consts::TAU * f).sin();
        apply_pose_fx(name.as_str(), &mut j, *ph, &osc);
    }

    // —— 办公坐姿：转身 45° 坐下敲代码。覆盖上面所有四肢/头部姿势 ——
    if p.work != 0.0 {
        let (turn, _props, sitd) = work_phases(p.work);
        // 小动作调度（确定性，无状态）：15s 一轮，末段 3s 停下来看屏幕想代码
        let rise = |x: f32, a: f32, b: f32| ((x - a) / (b - a)).clamp(0.0, 1.0);
        let cyc = t % 15.0;
        let pause = rise(cyc, 11.5, 12.3) * (1.0 - rise(cyc, 13.7, 14.5));
        let typing = (1.0 - pause) * sitd;
        // 腿：大腿抬平（负 pitch = 腿伸向 +z 身前；正 pitch 是 -z 身后），
        // 膝反向折回使小腿垂直向下（pitch+knee≈0）→ 脚踩地、膝朝桌下
        let th = -1.52 * sitd;
        j.leg_pitch_l = th;
        j.leg_pitch_r = th;
        j.knee_l = 1.52 * sitd;
        j.knee_r = 1.52 * sitd;
        // 臂：前伸到键盘高度小幅交替敲（盒子粗，幅度大了像挥手）
        j.arm_pitch_l = -1.12 * sitd + 0.055 * (t * 10.0).sin() * typing;
        j.arm_roll_l = 0.14 * sitd;
        let mut ap_r = -1.12 * sitd + 0.055 * (t * 10.0 + std::f32::consts::PI).sin() * typing;
        let mut ar_r = -0.14 * sitd;
        // 停顿小动作：右手抬到下巴（托腮想代码）
        ap_r = ap_r * (1.0 - pause) + (-0.62 * sitd) * pause;
        ar_r = ar_r * (1.0 - pause) + (-1.05 * sitd) * pause;
        j.arm_pitch_r = ap_r;
        j.arm_roll_r = ar_r;
        // 头：低头看屏幕（正 pitch = 低头），轻微扫描漂移；工作时不追光标
        j.head_yaw = 0.05 * (t * 0.9).sin() * sitd;
        j.head_pitch = 0.38 * sitd + 0.02 * (t * 1.3).sin() * sitd;
        let _ = turn; // 转身在 root_matrix 里做（root_yaw）
    }

    // —— 跳舞会话：编舞关键帧与底层姿势连续混合（w），叠加每拍 groove 底噪与
    //    退场谢幕亮相（fl）。w 混合保证任何打断（走路/跳跃/下一个姿势）都从
    //    当前姿势平滑过渡，没有硬切 ——
    if p.dance != 0.0 {
        let st = p.dance_style;
        let (w, key, fl, _ent) = dance_phases(p.dance, st, p.dance_beat);
        // 摆臂穿水平位（roll≈π/2 十字相位）翼展最大会撞窗框：检测半拍内的
        // 摆幅速度，大摆幅过渡把目标 roll 按高斯 bell 拉离水平位（贴身扫过=
        // 真舞者换边动作）；静态亮相速度 0 不触发。pitch 微前压增加甩动感
        //（注意 pitch 在 roll 外层、对水平臂的 x 投影无效，收窗只能靠 fold roll）
        let k_prev = sample_step(p.dance_beat - 0.5, st);
        let swing = (key.arl - k_prev.arl)
            .abs()
            .max((key.arr - k_prev.arr).abs());
        let sweep = (swing / 0.9).clamp(0.0, 1.0) * w;
        let fold = |r: f32| {
            let d = r.abs() - std::f32::consts::FRAC_PI_2;
            r - r.signum() * 1.15 * sweep * (-d * d * 4.0).exp()
        };
        let mix = |cur: f32, tgt: f32| cur * (1.0 - w) + tgt * w;
        j.arm_roll_l = mix(j.arm_roll_l, fold(key.arl));
        j.arm_roll_r = mix(j.arm_roll_r, fold(key.arr));
        j.arm_pitch_l = mix(j.arm_pitch_l, key.apl - 0.5 * sweep);
        j.arm_pitch_r = mix(j.arm_pitch_r, key.apr - 0.5 * sweep);
        j.leg_pitch_l = mix(j.leg_pitch_l, key.lpl);
        j.leg_pitch_r = mix(j.leg_pitch_r, key.lpr);
        j.knee_l = mix(j.knee_l, key.knl);
        j.knee_r = mix(j.knee_r, key.knr);
        j.leg_roll_l = mix(j.leg_roll_l, key.lrl);
        j.leg_roll_r = mix(j.leg_roll_r, key.lrr);
        j.head_yaw = mix(j.head_yaw, key.hy);
        j.head_pitch = mix(j.head_pitch, key.hp);
        // groove 底噪：膝弹动+点头+臂律动（只在主段叠；退场谢幕要完全定格）
        if p.dance > 0.0 {
            let bp = beat_pulse(p.dance_beat, st) * w;
            if !st.snap() {
                j.knee_l = (j.knee_l + 0.07 * bp).clamp(0.0, 0.6);
                j.knee_r = (j.knee_r + 0.07 * bp).clamp(0.0, 0.6);
                j.head_pitch = (j.head_pitch + 0.10 * bp).clamp(-0.5, 0.5);
                j.arm_roll_l = (j.arm_roll_l - 0.04 * bp).clamp(-2.9, 2.9);
                j.arm_roll_r = (j.arm_roll_r + 0.04 * bp).clamp(-2.9, 2.9);
            }
        }
        // 退场谢幕：双臂高举+仰头定格半秒（fl 包络起落）
        j.arm_roll_l = (j.arm_roll_l * (1.0 - fl) - 2.90 * fl).clamp(-2.9, 2.9);
        j.arm_roll_r = (j.arm_roll_r * (1.0 - fl) + 2.90 * fl).clamp(-2.9, 2.9);
        j.head_pitch = (j.head_pitch * (1.0 - fl) - 0.30 * fl).clamp(-0.5, 0.5);
    }

    // Agent set_joint 关节级覆盖（E4）：按权重 w 线性混合，w=1 完全替换。
    // 放在所有推导（含跳舞/皮肤钩子）之后 = Agent 的意图优先级最高。
    for &(id, ang, w) in &p.joint_ovr {
        if w <= 0.0 || id as usize >= JOINT_NAMES.len() {
            continue;
        }
        let mix = |base: &mut f32| *base = *base * (1.0 - w) + ang * w;
        match id {
            0 => mix(&mut j.head_yaw),
            1 => mix(&mut j.head_pitch),
            2 => mix(&mut j.head_roll_sit),
            3 => mix(&mut j.arm_roll_l),
            4 => mix(&mut j.arm_roll_r),
            5 => mix(&mut j.arm_pitch_l),
            6 => mix(&mut j.arm_pitch_r),
            7 => mix(&mut j.leg_pitch_l),
            8 => mix(&mut j.leg_pitch_r),
            9 => mix(&mut j.leg_roll_l),
            10 => mix(&mut j.leg_roll_r),
            11 => mix(&mut j.knee_l),
            12 => mix(&mut j.knee_r),
            _ => {}
        }
    }

    j
}

/// 五官参数：眼白/瞳孔颜色尺寸、视线偏移、嘴形（两套装配共用）。
pub(crate) struct FaceP {
    pub(crate) sclera_col: [f32; 3],
    pub(crate) pupil_col: [f32; 3],
    pub(crate) pupil_w: f32,
    pub(crate) eye_h: f32,
    pub(crate) pupil_h: f32,
    pub(crate) gaze_dx: f32,
    pub(crate) gaze_dy: f32,
    pub(crate) mouth_h: f32,
    pub(crate) mouth_w: f32,
}

pub(crate) fn face(p: &Pose, colors: &PartColors, app: &Appearance) -> FaceP {
    // —— 五官（眼睛类型：普通 / 竖瞳 / 发光） ——
    let (sclera_col, pupil_col, pupil_w, eye_scale) = match app.eye {
        EyeKind::Round => (SCLERA, PUPIL, 0.45, 1.0),
        EyeKind::Slit => (colors.eye, PUPIL, 0.24, 0.9),
        EyeKind::Glow => (SCREEN, colors.eye, 0.6, 1.1),
    };
    // 工作时视线收回屏幕方向（头已在 work 分支转向屏幕，瞳孔别再追光标）；
    // 跳舞时头随编舞甩动，瞳孔同样收正
    let (gx, gy) = if p.work != 0.0 || p.dance != 0.0 {
        (0.0, 0.0)
    } else {
        p.gaze
    };
    FaceP {
        sclera_col,
        pupil_col,
        pupil_w,
        eye_h: 1.1 * (1.0 + 0.25 * p.eyes_wide * eye_scale) * (1.0 - 0.92 * p.blink),
        pupil_h: 0.55 * (1.0 - 0.92 * p.blink),
        gaze_dx: 0.5 * gx, // 正脸朝 +z，视线 x 方向同号
        gaze_dy: 0.4 * gy,
        mouth_h: 0.35 + 0.95 * p.mouth_open,
        mouth_w: 1.25 + 0.45 * p.mouth_open,
    }
}

/// 组装全部方块（相对根原点，单位坐标，y 向上）。
pub fn build_boxes(p: &Pose, colors: &PartColors, app: &Appearance) -> Vec<BoxDef> {
    let j = joints(p);
    let f = face(p, colors, app);
    let sit = p.sit;
    let head_yaw = j.head_yaw;
    let head_pitch = j.head_pitch;
    let Joints {
        arm_roll_l,
        arm_roll_r,
        arm_pitch_l,
        arm_pitch_r,
        leg_pitch_l,
        leg_pitch_r,
        leg_roll_l,
        leg_roll_r,
        knee_l,
        knee_r,
        ..
    } = j;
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
    let head_part = |dx: f32, dy: f32, dz: f32, half: Vec3, col: [f32; 3]| BoxDef {
        pivot: Vec3::new(SK_HEAD.0, SK_HEAD.1, 0.0),
        offset: Vec3::new(dx, SK_HEAD_DY + dy, dz),
        half,
        yaw: head_yaw,
        pitch: head_pitch,
        roll: if sit > 0.5 { 0.16 } else { 0.0 },
        col,
        a: 1.0,
    };
    // 腿拆两截：大腿挂髋（pitch/roll），小腿+鞋挂膝点续链（pitch+knee）——
    // knee=0 时两截刚性同转，渲染与原单段一致（通用人形腿链 SK_BOX：膝在腿中点）
    let thigh_part = |side: f32, pitch: f32, roll: f32, half: Vec3, col: [f32; 3]| BoxDef {
        pivot: Vec3::new(side * SK_BOX_HIP.0, SK_BOX_HIP.1, 0.0),
        offset: Vec3::new(0.0, -2.9, 0.0),
        half,
        yaw: 0.0,
        pitch,
        roll,
        col,
        a: 1.0,
    };
    let shin_part =
        |side: f32, pitch: f32, roll: f32, knee: f32, dy: f32, half: Vec3, col: [f32; 3]| BoxDef {
            pivot: hinge_point(
                side * SK_BOX_HIP.0,
                SK_BOX_HIP.1,
                SK_BOX_KNEE_LEN,
                pitch,
                roll,
            ),
            offset: Vec3::new(0.0, dy, 0.0),
            half,
            yaw: 0.0,
            pitch: pitch + knee,
            roll,
            col,
            a: 1.0,
        };
    let arm_part = |side: f32, roll: f32, pitch: f32| BoxDef {
        pivot: Vec3::new(side * 6.0, 22.0, 0.0),
        offset: Vec3::new(0.0, -4.0, 0.0),
        half: Vec3::new(2.0, 6.0, 2.0),
        yaw: 0.0,
        pitch,
        roll,
        col: colors.skin,
        a: 1.0,
    };

    let mut parts: Vec<BoxDef> = vec![
        // 腿：大腿挂髋，小腿+鞋挂膝（拖拽时双腿外八张开自然垂晃）
        thigh_part(
            -1.0,
            leg_pitch_l,
            leg_roll_l,
            Vec3::new(2.0, 2.9, 2.0),
            colors.pants,
        ),
        thigh_part(
            1.0,
            leg_pitch_r,
            leg_roll_r,
            Vec3::new(2.0, 2.9, 2.0),
            colors.pants,
        ),
        shin_part(
            -1.0,
            leg_pitch_l,
            leg_roll_l,
            knee_l,
            -2.8,
            Vec3::new(2.0, 3.2, 2.0),
            colors.pants,
        ),
        shin_part(
            1.0,
            leg_pitch_r,
            leg_roll_r,
            knee_r,
            -2.8,
            Vec3::new(2.0, 3.2, 2.0),
            colors.pants,
        ),
        shin_part(
            -1.0,
            leg_pitch_l,
            leg_roll_l,
            knee_l,
            -5.0,
            Vec3::new(2.3, 1.1, 2.5),
            colors.shoes,
        ),
        shin_part(
            1.0,
            leg_pitch_r,
            leg_roll_r,
            knee_r,
            -5.0,
            Vec3::new(2.3, 1.1, 2.5),
            colors.shoes,
        ),
        // 身体
        BoxDef {
            pivot: Vec3::ZERO,
            offset: Vec3::new(0.0, 18.0, 0.0),
            half: Vec3::new(4.0, 6.0, 2.0),
            yaw: 0.0,
            pitch: 0.0,
            roll: 0.0,
            col: colors.shirt,
            a: 1.0,
        },
        // 手臂
        arm_part(-1.0, arm_roll_l, arm_pitch_l),
        arm_part(1.0, arm_roll_r, arm_pitch_r),
        // 脑袋、头发（发帽 + 后脑发片；我们的后脑是 -z）
        head_part(0.0, 0.0, 0.0, Vec3::new(4.0, 4.0, 4.0), colors.skin),
        head_part(0.0, 3.6, 0.0, Vec3::new(4.15, 0.75, 4.15), colors.hair),
        head_part(0.0, 0.0, -2.9, Vec3::new(4.15, 4.05, 1.35), colors.hair),
        // 眼睛：眼白 + 瞳孔（瞳孔随视线偏移）；正脸朝 +z
        head_part(-2.0, 0.2, 4.05, Vec3::new(0.95, eye_h, 0.3), sclera_col),
        head_part(2.0, 0.2, 4.05, Vec3::new(0.95, eye_h, 0.3), sclera_col),
        head_part(
            -2.0 + gaze_dx,
            0.2 + gaze_dy,
            4.25,
            Vec3::new(pupil_w, pupil_h, 0.3),
            pupil_col,
        ),
        head_part(
            2.0 + gaze_dx,
            0.2 + gaze_dy,
            4.25,
            Vec3::new(pupil_w, pupil_h, 0.3),
            pupil_col,
        ),
        // 嘴
        head_part(0.0, -1.9, 4.05, Vec3::new(mouth_w, mouth_h, 0.28), MOUTH),
    ];

    // 长发外观：两侧发束 + 后颈发片
    if app.long_hair {
        parts.extend([
            head_part(-3.7, -0.9, -0.6, Vec3::new(0.9, 3.4, 3.4), colors.hair),
            head_part(3.7, -0.9, -0.6, Vec3::new(0.9, 3.4, 3.4), colors.hair),
            head_part(0.0, -1.6, -2.4, Vec3::new(4.0, 3.0, 1.5), colors.hair),
        ]);
    }
    // 裙装外观：下半身两段裙摆，双腿仍在下方可见
    if app.dress {
        parts.extend([
            BoxDef {
                pivot: Vec3::ZERO,
                offset: Vec3::new(0.0, 10.6, 0.0),
                half: Vec3::new(4.6, 2.6, 2.7),
                yaw: 0.0,
                pitch: 0.0,
                roll: 0.0,
                col: colors.shirt,
                a: 1.0,
            },
            BoxDef {
                pivot: Vec3::ZERO,
                offset: Vec3::new(0.0, 7.6, 0.0),
                half: Vec3::new(3.9, 1.6, 2.4),
                yaw: 0.0,
                pitch: 0.0,
                roll: 0.0,
                col: colors.shirt,
                a: 1.0,
            },
        ]);
    }
    // 猫耳（挂在头上）
    if app.cat_ears {
        parts.extend([
            head_part(-3.3, 4.7, 0.0, Vec3::new(1.3, 1.1, 0.9), colors.hair),
            head_part(3.3, 4.7, 0.0, Vec3::new(1.3, 1.1, 0.9), colors.hair),
        ]);
    }
    // 天线（挂在头顶；Nemesis 用红球，其他用眼睛色）
    if app.antenna {
        let ball = if app.nemesis {
            [1.0, 0.3, 0.3]
        } else {
            colors.eye
        };
        parts.extend([
            head_part(0.0, 5.3, 0.0, Vec3::new(0.4, 1.4, 0.4), colors.hair),
            head_part(0.0, 6.7, 0.0, Vec3::new(0.7, 0.7, 0.7), ball),
        ]);
    }
    // 猫尾巴（挂在身体后下方，随时间摆动）
    if app.tail {
        parts.push(BoxDef {
            pivot: Vec3::new(0.0, 13.0, -2.0),
            offset: Vec3::new(0.0, 1.6, -1.3),
            half: Vec3::new(0.7, 2.3, 0.7),
            yaw: (p.t * 2.5).sin() * 0.4,
            pitch: 0.0,
            roll: 0.35,
            col: colors.hair,
            a: 1.0,
        });
    }
    // Nemesis 造型：两侧耳块 + 红晕 + 胸前三颗彩色按钮 + 红球天线
    if app.nemesis {
        parts.extend([
            // 侧面耳块
            head_part(-4.75, 0.2, 0.0, Vec3::new(0.8, 1.6, 1.7), colors.skin),
            head_part(4.75, 0.2, 0.0, Vec3::new(0.8, 1.6, 1.7), colors.skin),
            // 脸颊红晕
            head_part(
                -2.55,
                -1.1,
                4.1,
                Vec3::new(0.6, 0.38, 0.08),
                [1.0, 0.42, 0.42],
            ),
            head_part(
                2.55,
                -1.1,
                4.1,
                Vec3::new(0.6, 0.38, 0.08),
                [1.0, 0.42, 0.42],
            ),
            // 胸前三颗按钮：橙 / 绿 / 红
            BoxDef {
                pivot: Vec3::ZERO,
                offset: Vec3::new(-1.6, 17.5, 2.1),
                half: Vec3::new(0.5, 0.5, 0.1),
                yaw: 0.0,
                pitch: 0.0,
                roll: 0.0,
                col: [1.0, 0.55, 0.26],
                a: 1.0,
            },
            BoxDef {
                pivot: Vec3::ZERO,
                offset: Vec3::new(0.0, 17.5, 2.1),
                half: Vec3::new(0.5, 0.5, 0.1),
                yaw: 0.0,
                pitch: 0.0,
                roll: 0.0,
                col: [0.18, 0.8, 0.44],
                a: 1.0,
            },
            BoxDef {
                pivot: Vec3::ZERO,
                offset: Vec3::new(1.6, 17.5, 2.1),
                half: Vec3::new(0.5, 0.5, 0.1),
                yaw: 0.0,
                pitch: 0.0,
                roll: 0.0,
                col: [1.0, 0.42, 0.42],
                a: 1.0,
            },
        ]);
    }

    parts
}

/// 跳跃抛物线的根级投影：hop = 腾空高度、(sx, sy) = 滞空拉伸/落地压扁。
/// 四个皮肤 root（humanoid/夜刀/僵尸/擎天）共用——跳跃 squash 的物理一致。
pub(crate) fn jump_squash(p: &Pose) -> (f32, f32, f32) {
    match p.jump {
        Some((prog, height)) => {
            let s = (std::f32::consts::PI * prog).sin();
            let phase = 0.6 * s * (1.0 - 2.0 * prog);
            (height * s, 1.0 - 0.7 * phase, 1.0 + phase)
        }
        None => (0.0, 1.0, 1.0),
    }
}

/// 姿势覆盖的根 yaw 贡献（weight = 皮肤权重：humanoid/夜刀/僵尸 1，擎天传
/// 机器人完成度 ra——载具形态不转）。spin = 整圈转体、wiggle = 6Hz 摇头。
/// 挥剑（sword）是擎天专属根级故事线，留在 root_transformer 就地写。
pub(crate) fn over_yaw_extra(p: &Pose, weight: f32) -> f32 {
    let mut extra = 0.0f32;
    if let Some((name, ph)) = &p.over {
        let osc = |f: f32| (ph * std::f32::consts::TAU * f).sin();
        match name.as_str() {
            "spin" => extra += std::f32::consts::TAU * ph,
            "wiggle" => extra += 0.18 * osc(6.0),
            _ => {}
        }
    }
    extra * weight
}

/// 被拎起的钟摆 yaw（四皮肤同款：朝向压平 0.3 倍 + 随移动速度反向摆）。
pub(crate) fn drag_yaw(p: &Pose) -> f32 {
    if p.dragging {
        p.lean * 0.3 + p.sway
    } else {
        p.lean
    }
}

// ==================== 根变换统一分发（v3 重构二期） ====================
// 皮肤 root_base 产根参数包，动作钩子（SkinAction.root）按 tag 命中就地
// 改写，assemble 组装最终矩阵；睡眠故事线在顶部直通（SLEEP_FX 注册表，
// 仅皮肤声明支持的特效生效）。所有皮肤的原生根矩阵序都与 assemble 同构：
// 非位移旋转项为零时是精确单位阵（IEEE754 下 M·I = M 逐位恒等）——human/
// lolita/jiangshi 全程逐位一致；擎天变形的 inner=Rz·Ry 预组合相对旧的两步
// 乘是数学恒等的浮点重排（差 ≤几 ulp，全部断言带容差，渲染零差异）。

/// 根参数包：assemble 的输入。皮肤 root_base 产它，动作钩子可就地改写它
/// ——"动作挂接分发"机制的数据基础。
pub struct RootParams {
    pub tx: f32,
    pub ty: f32,
    pub tz: f32,
    pub yaw: f32,
    pub roll: f32,
    pub pitch: f32,
    /// 皮肤内层变换（擎天变形故事 Rz 扑倒·Ry 转身；其余皮肤 = IDENTITY）
    pub inner: Mat4,
    pub sx: f32,
    pub sy: f32,
    pub sz: f32,
}

/// 组装根矩阵：T · Ry(yaw) · Rz(roll) · Rx(pitch) · inner · S。
pub(crate) fn assemble(rp: &RootParams) -> Mat4 {
    Mat4::from_translation(Vec3::new(rp.tx, rp.ty, rp.tz))
        * Mat4::from_rotation_y(rp.yaw)
        * Mat4::from_rotation_z(rp.roll)
        * Mat4::from_rotation_x(rp.pitch)
        * rp.inner
        * Mat4::from_scale(Vec3::new(rp.sx, rp.sy, rp.sz))
}

/// 动作钩子命中判定：`*` 通配恒真；睡眠故事线中按特效 tag、舞中按
/// dance_<style>、办公按 "work"、其余按姿势覆盖名直比。
fn hook_matches(tag: &str, p: &Pose) -> bool {
    if tag == "*" {
        return true;
    }
    if p.sleep_phase != 0.0 {
        return tag == crate::skins::sleep_tag_of(p.sleep_fx);
    }
    if p.dance != 0.0 {
        return tag == format!("dance_{}", p.dance_style.name());
    }
    if p.work != 0.0 {
        return tag == "work";
    }
    match &p.over {
        Some((name, _)) => tag == name,
        None => false,
    }
}

/// 根矩阵统一分发：睡眠故事线（SLEEP_FX 注册表直通，仅皮肤声明支持的
/// 特效生效——池外皮肤 style 直指时自然静默站睡）→ 皮肤 root_base →
/// 动作钩子按 tag 命中就地改写 → assemble。新动作改根 = 皮肤 actions 表
/// 挂一个 root 钩子，本函数与各 root_params_* 零改动。
pub fn root(s: &SkinDef, p: &Pose) -> Mat4 {
    if p.sleep_phase != 0.0 && s.supports_sleep(p.sleep_fx) {
        if let Some(m) = sleep_root(p) {
            return m;
        }
    }
    let mut rp = (s.root_base)(p);
    for a in s.actions {
        if let Some(f) = a.root {
            if hook_matches(a.tag, p) {
                f(p, &mut rp);
            }
        }
    }
    assemble(&rp)
}

/// 人形标准根参数（默认动作）：呼吸/跳跃起伏 + 朝向 + 拉伸压扁。
pub(crate) fn root_params_human(p: &Pose) -> RootParams {
    // 办公：转身+下坐（坐深按皮肤 work_drop，臀落椅面脚踩地）
    let (work_turn, _, work_sit) = work_phases(p.work);
    let bob = 0.22 * (p.t * 1.6).sin() - p.sit * 3.5 - work_sit * p.work_drop;
    let (hop, sx, sy) = jump_squash(p);
    let mut root_yaw = drag_yaw(p);
    if p.work != 0.0 {
        // 办公时消除 idle 倾斜，转身 45°（负 yaw = 面朝屏幕左前方，桌在左前），
        // 桌椅道具用同一相位（见 build_office_props），人椅桌整体一致
        root_yaw = root_yaw * (1.0 - work_turn) - std::f32::consts::FRAC_PI_4 * work_turn;
    }
    root_yaw += over_yaw_extra(p, 1.0);
    // 跳舞：根 yaw 转体（SPIN 乐句整圈/髋 sway）+ 入场半圈甩身，与底层朝向混合
    if p.dance != 0.0 {
        let (w, key, _fl, ent) = dance_phases(p.dance, p.dance_style, p.dance_beat);
        root_yaw = root_yaw * (1.0 - w) + (key.ry + ent) * w;
    }
    let walk_hop = if p.moving {
        -p.walk_phase.cos().abs() * 0.45
    } else {
        0.0
    };
    let sq = p.squash.clamp(0.0, 1.0);
    RootParams {
        tx: 0.0,
        ty: bob + hop + walk_hop,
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

/// 形态完成度：当前插值状态下形态 s 占多少（0..1，驱动形态专属行为）。
pub(crate) fn shape_amount(p: &Pose, s: AltShape) -> f32 {
    if p.alt_to == s {
        p.morph
    } else if p.alt_from == s {
        1.0 - p.morph
    } else {
        0.0
    }
}

/// 夜刀跑车形态完成度（app 层影子加宽用；渲染层语义见 build_lolita）。
pub fn car_amount(p: &Pose) -> f32 {
    shape_amount(p, AltShape::Car)
}

// ==================== 顶点生成 ====================

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Vertex {
    pub pos: [f32; 4], // NDC xyz + 1
    pub col: [f32; 4], // 预乘 alpha
}
unsafe impl bytemuck::Pod for Vertex {}
unsafe impl bytemuck::Zeroable for Vertex {}

pub struct View {
    pub w: f32,
    pub h: f32, // 逻辑像素
    pub u: f32, // 1 模型单位 = u 逻辑像素（U × 用户缩放）
}

/// 6 个面的明暗系数：前、后、右、左、顶、底
const LUM: [f32; 6] = [1.0, 0.55, 0.8, 0.7, 1.3, 0.6];
const FACES_AXIS: [usize; 6] = [2, 2, 0, 0, 1, 1];
const FACES_UV: [(usize, usize); 6] = [(0, 1), (0, 1), (1, 2), (1, 2), (0, 2), (0, 2)];
const D: f32 = 1000.0; // 透视距离（逻辑像素）

pub fn build(
    skin: &SkinDef,
    colors: &PartColors,
    app: &Appearance,
    pose: &Pose,
    view: &View,
) -> Vec<Vertex> {
    let mut out = Vec::with_capacity(2400);
    let ground = 6.0; // 地面离窗口底边（逻辑像素）
    let u = view.u;

    // 影子改由 app 层以屏幕空间软椭圆绘制（见 gfx 纹理管线），
    // 旧的 3D 薄板会在脚底产生一条穿脚黑线。

    // 根矩阵从皮肤表取：擎天变形/夜刀跑车/僵尸跳等皮肤级覆盖都写在
    // 各自的 root 函数里（注册表分发，build 不再 if-else 皮肤）
    let root = root(skin, pose);

    // 统一入列：盒/三角 × 世界矩阵（模型 → 世界，吃根变换）
    let flush = |out: &mut Vec<Vertex>, m: &Mat4, boxes: &[BoxDef], tris: &[TriJ]| {
        for b in boxes {
            push_box(out, &(m * b.matrix()), b.col, b.a, u, view, ground);
        }
        for tr in tris {
            push_tri(out, &(m * tr.m), &tr.pts, tr.col, tr.a, u, view, ground);
        }
    };

    let (boxes, tris) = (skin.build)(pose, colors, app);
    flush(&mut out, &root, &boxes, &tris);

    // 办公桌椅道具：独立 root（跟随转身与滑入，不吃人物的下压/呼吸/摇摆）。
    // 僵尸办公 = 巡逻跳（office_props=false，无桌椅，见 root_jiangshi）
    if pose.work != 0.0 && !skin.suppress_work_props() {
        let (pboxes, ptris, proot) = build_office_props(pose, skin);
        flush(&mut out, &proot, &pboxes, &ptris);
    }
    // 篝火道具：僵尸皮肤跳舞无条件点篝火；其他皮肤选 jiangshi 风格的
    // 篝火舞会彩蛋同享
    let (fboxes, ftris, froot) = build_bonfire(pose, skin);
    flush(&mut out, &froot, &fboxes, &ftris);
    // 棺材道具（僵尸睡眠特效二/三）：查 SLEEP_FX 注册表分发（特效知识
    // 不再散落在 build 的 if-else）。必须在人物之后 push——深度缓冲逐像素
    // 谁近谁赢（与 push 序无关），躺棺盖板挡棺内、立棺盖板遮全身都靠 z 更近
    if pose.sleep_fx != 0.0 && skin.supports_sleep(pose.sleep_fx) {
        if let Some(def) = sleep_fx_def(pose.sleep_fx as u8) {
            let (cboxes, ctris, croot) = (def.props)(pose);
            flush(&mut out, &croot, &cboxes, &ctris);
        }
    }
    out
}

/// 当前帧人物的像素包围盒（逻辑像素，窗口内坐标，y 从窗口顶算）：
/// (x0, y0, x1, y1)。扫描 build() 输出的全部顶点取 NDC 包络后线性换算——
/// 本渲染器为轴测投影（透视系数 pf 只进深度键，push_box 的 NDC x/y 是
/// 世界坐标的纯线性映射），故 NDC → 像素不需要逆透视。None = 本帧无顶点。
///
/// 点击命中消费（app 层悬停穿透 + 鼠标事件双保险）：皮肤无关——任何皮肤
/// 的几何经统一管线出顶点，命中盒自动跟随动画（跳跃离地、挥手伸手、
/// 跑车/战斗机变形都逐帧反映）；道具（桌椅/棺材/篝火）同批顶点一并计入。
pub fn vertex_bounds(verts: &[Vertex], view: &View) -> Option<(f32, f32, f32, f32)> {
    let (mut nx0, mut ny0) = (f32::MAX, f32::MAX);
    let (mut nx1, mut ny1) = (f32::MIN, f32::MIN);
    for v in verts {
        nx0 = nx0.min(v.pos[0]);
        ny0 = ny0.min(v.pos[1]);
        nx1 = nx1.max(v.pos[0]);
        ny1 = ny1.max(v.pos[1]);
    }
    if nx0 > nx1 {
        return None;
    }
    let px = |n: f32| (n * 0.5 + 0.5) * view.w;
    let py = |n: f32| (0.5 - n * 0.5) * view.h; // NDC y=+1 是窗口顶
    Some((px(nx0), py(ny1), px(nx1), py(ny0)))
}

/// 单个三角形部件：pts 为相对 offset 的最终局部坐标（真实单位），
/// m = T(pivot)·R·T(offset)，与 BoxDef 同一套关节机构。
pub struct TriJ {
    pub m: Mat4,
    pub pts: [Vec3; 3],
    pub col: [f32; 3],
    pub a: f32,
}

/// 与 BoxDef::matrix 同构的关节矩阵（pts 不再乘 half，直接用真实坐标）
pub(crate) fn jmat(pivot: Vec3, yaw: f32, pitch: f32, roll: f32, offset: Vec3) -> Mat4 {
    let rot = Mat4::from_quat(
        Quat::from_rotation_y(yaw) * Quat::from_rotation_x(pitch) * Quat::from_rotation_z(roll),
    );
    Mat4::from_translation(pivot) * rot * Mat4::from_translation(offset)
}

/// 把一个单位立方体（矩阵含半尺寸缩放）投影后写进顶点数组
fn push_box(
    out: &mut Vec<Vertex>,
    m: &Mat4,
    col: [f32; 3],
    a: f32,
    u: f32,
    view: &View,
    ground: f32,
) {
    for fi in 0..6 {
        let axis = FACES_AXIS[fi];
        let sgn = if fi % 2 == 0 { 1.0 } else { -1.0 };
        let lum = LUM[fi];
        let prem = [
            (col[0] * lum).min(1.0) * a,
            (col[1] * lum).min(1.0) * a,
            (col[2] * lum).min(1.0) * a,
            a,
        ];
        let (ua, va) = FACES_UV[fi];
        let corner = |i: f32, j: f32| -> [f32; 4] {
            let mut local = Vec3::ZERO;
            local[ua] = i * 2.0 - 1.0;
            local[va] = j * 2.0 - 1.0;
            local[axis] = sgn;
            let p = m.transform_point3(local);
            let pf = D / (D - p.z * u);
            [
                (p.x * u) / (view.w * 0.5),
                (ground + p.y * u) / view.h * 2.0 - 1.0,
                (1.5 - pf).clamp(0.0, 1.0),
                1.0,
            ]
        };
        let (p00, p10, p01, p11) = (
            corner(0.0, 0.0),
            corner(1.0, 0.0),
            corner(0.0, 1.0),
            corner(1.0, 1.0),
        );
        for v in [p00, p10, p01, p01, p10, p11] {
            out.push(Vertex { pos: v, col: prem });
        }
    }
}

/// 把一个三角形（矩阵已含关节变换，pts 为真实单位局部坐标）投影后写进顶点数组。
/// 双面光照：法线点积取绝对值（管线 cull_mode=None，两面都可见）。
// 渲染热路径逐三角形调用，参数打包成 struct 的开销/改动收益不成比例——8 参保留
#[allow(clippy::too_many_arguments)]
fn push_tri(
    out: &mut Vec<Vertex>,
    m: &Mat4,
    pts: &[Vec3; 3],
    col: [f32; 3],
    a: f32,
    u: f32,
    view: &View,
    ground: f32,
) {
    let p0 = m.transform_point3(pts[0]);
    let p1 = m.transform_point3(pts[1]);
    let p2 = m.transform_point3(pts[2]);
    // 平行光方向（模型空间，右上前方），与方块 LUM 的整体明暗取向一致
    let light = Vec3::new(0.330, 0.755, 0.566); // normalize(0.35, 0.8, 0.6)
    let n = (p1 - p0).cross(p2 - p0);
    let len = n.length();
    // 0.62 打底 + 0.5 受光幅度，落回 LUM 的 0.55~1.3 量级区间
    let lum = if len > 1e-6 {
        0.62 + 0.5 * (n.dot(light) / len).abs()
    } else {
        0.8
    };
    let prem = [
        (col[0] * lum).min(1.0) * a,
        (col[1] * lum).min(1.0) * a,
        (col[2] * lum).min(1.0) * a,
        a,
    ];
    for pt in [p0, p1, p2] {
        let pf = D / (D - pt.z * u);
        out.push(Vertex {
            pos: [
                (pt.x * u) / (view.w * 0.5),
                (ground + pt.y * u) / view.h * 2.0 - 1.0,
                (1.5 - pf).clamp(0.0, 1.0),
                1.0,
            ],
            col: prem,
        });
    }
}

#[cfg(test)]
mod tests;
