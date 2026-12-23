//! 动作域统一注册表：跳舞编舞（风格规格/乐句表/采样/相位包）、姿势预设
//! （POSE_FX 表）、睡眠特效故事线（SLEEP_FX 表）、办公桌椅道具。人物核心
//! 框架（model.rs）只通过本模块消费全部动作事实——新增动作 = 本目录加一个
//! 文件 + 对应表加一行，model.rs 与分发层零改动（v3 重构一期）。

mod dance_disco;
mod dance_jiangshi;
mod dance_robot;
mod nod;
mod shake;
mod sleep_coffin;
mod sleep_stand_coffin;
mod wave;
mod work;

pub(crate) use dance_jiangshi::build_bonfire;
pub(crate) use sleep_coffin::{build_coffin, root_coffin, CX_ALL};
// coffin_phases / SC_PUNCH 仅测试消费（cfg(test) 代码在 cargo check 下不可见）
#[allow(unused_imports)]
pub(crate) use sleep_coffin::coffin_phases;
#[allow(unused_imports)]
pub(crate) use sleep_stand_coffin::SC_PUNCH;
pub(crate) use sleep_stand_coffin::{
    build_stand_coffin, root_stand_coffin, stand_coffin_phases, SC_ALL, SC_END, SC_HANDS, SC_JUMP,
};
pub(crate) use work::build_office_props;

use dance_disco::BARS_DISCO;
use dance_jiangshi::BARS_JIANGSHI;
use dance_robot::BARS_ROBOT;

use crate::model::{BoxDef, Joints, Pose, TriJ};
use glam::Mat4;

/// 跳舞风格：Disco = 周末狂热（120 BPM，流动美学，全皮肤通用）；
/// Robot = 机械舞（100 BPM，snap 定格美学——擎天刚体盒子做 popping 天然契合，
/// 有机皮肤跳起来是"僵硬地跳机械舞"，也是合理的喜剧效果）；
/// Jiangshi = 僵尸蹦跳舞（锣鼓点 133 BPM：双臂前伸蹦跳，僵尸皮肤附加篝火绕圈）。
#[derive(Debug, Default, PartialEq, Clone, Copy)]
pub enum DanceStyle {
    #[default]
    Disco,
    Robot,
    Jiangshi,
}

/// 舞风规格：一个舞风的全部可调参数聚在一行——节拍/过渡窗/snap 美学/
/// 对外名称/乐句编舞/拍脉冲曲线。新舞风 = DanceStyle 加枚举值 + SPEC 表
/// 加一行（+ audio.rs synth 音色分支 + 乐句表），分发层零改动。
struct DanceSpec {
    /// 拍长（秒）。
    pub beat_len: f32,
    /// 拍内过渡窗 (u0, u1)：拍内这段进度里从上一关键帧流向下一帧。
    pub window: (f32, f32),
    /// snap 美学（拍后定格、无持续律动）。
    pub snap: bool,
    /// 对外名称（name() 输出）。
    pub label: &'static str,
    /// from_name 匹配别名集。
    pub names: &'static [&'static str],
    /// 乐句编舞表：4 乐句 × 9 帧（第 9 帧 = 下一乐句首帧，接缝连续）。
    pub bars: &'static [&'static [StepKey; 9]; 4],
    /// 每拍脉冲 0..1（拍点最强；入参 = 拍内相位 fract）。
    pub pulse: fn(fr: f32) -> f32,
}

impl DanceStyle {
    /// 枚举值全集（下标 = SPEC 表下标）：from_name 按下标回映射，
    /// 加舞风时同步加一格——杜绝 `match i{_=>..}` 把新行静默映射到旧风格。
    const ALL: [DanceStyle; 3] = [DanceStyle::Disco, DanceStyle::Robot, DanceStyle::Jiangshi];
    const SPEC: [DanceSpec; 3] = [
        // Disco：周末狂热（120 BPM，流动美学，全皮肤通用）
        DanceSpec {
            beat_len: 0.5,      // 120 BPM
            window: (0.5, 1.0), // 预备半拍、后半拍流动、拍点正中命中
            snap: false,
            label: "disco",
            names: &["disco"],
            bars: &BARS_DISCO,
            pulse: |fr| (std::f32::consts::PI * fr).sin().powi(2),
        },
        // Robot：机械舞（100 BPM，snap 定格美学——擎天刚体盒子做 popping 天然
        // 契合，有机皮肤跳起来是"僵硬地跳机械舞"，也是合理的喜剧效果）
        DanceSpec {
            beat_len: 0.6,       // 100 BPM
            window: (0.0, 0.12), // 拍点后 0.072s 内弹到位、其余时间定住
            snap: true,
            label: "robot",
            names: &["robot"],
            bars: &BARS_ROBOT,
            pulse: |fr| (1.0 - fr / 0.12).clamp(0.0, 1.0),
        },
        // Jiangshi：僵尸蹦跳舞（锣鼓点 133 BPM：双臂前伸蹦跳，僵尸皮肤附加
        // 篝火绕圈）。窗口 = 拍后蹦起、拍尾落地（跳跃包络由 root_jiangshi
        // 按拍相位算）；脉冲同 disco 的 sin²——蹦跳起落直接由 root 按拍相位
        // 算，这里只给手臂随拍的微沉/微浮一个持续律动（jiangshi_cover 消费）
        DanceSpec {
            beat_len: 0.45, // 133 BPM 锣鼓点
            window: (0.0, 0.35),
            snap: false,
            label: "jiangshi",
            names: &["jiangshi", "僵小宝", "僵尸"],
            bars: &BARS_JIANGSHI,
            pulse: |fr| (std::f32::consts::PI * fr).sin().powi(2),
        },
    ];

    fn spec(self) -> &'static DanceSpec {
        &Self::SPEC[self as usize]
    }
    /// 拍长（秒）。
    pub fn beat_len(self) -> f32 {
        self.spec().beat_len
    }
    /// 拍内过渡窗 (u0, u1)。
    pub fn window(self) -> (f32, f32) {
        self.spec().window
    }
    /// snap 美学（拍后定格、无持续律动）。
    pub fn snap(self) -> bool {
        self.spec().snap
    }
    pub fn from_name(s: &str) -> Option<Self> {
        let i = Self::SPEC.iter().position(|sp| sp.names.contains(&s))?;
        Self::ALL.get(i).copied()
    }
    pub fn name(self) -> &'static str {
        self.spec().label
    }
}

// ==================== 跳舞编舞 ====================
// "真正的跳舞"四要素：节拍（beat_len）、词汇（关键帧舞步）、groove（每拍律动
// 底噪）、乐句收势（整乐句时长 + 谢幕退场）。编舞 = 关键帧表 × 拍内过渡窗：
// Disco 用后半拍流动（预备→流动→拍点命中），Robot 用拍点后瞬间弹到位定格
// （popping snap）——同一套插值函数，两种美学只差一个窗口参数。

/// 舞步关键帧：一拍位置上四肢/头/根的关节目标值（字段名对应 Joints 语义）。
/// 符号约定（勿写反）：arm_roll 左臂负=向外举、右臂正=向外举；arm_pitch 负=
/// 向前伸；leg_pitch 负=向前踢；knee 正=小腿向后折；head_pitch 正=低头；
/// ry = 根 yaw（迪斯科转体）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StepKey {
    pub(crate) arl: f32,
    pub(crate) arr: f32,
    pub(crate) apl: f32,
    pub(crate) apr: f32,
    pub(crate) lpl: f32,
    pub(crate) lpr: f32,
    pub(crate) knl: f32,
    pub(crate) knr: f32,
    pub(crate) lrl: f32,
    pub(crate) lrr: f32,
    pub(crate) hy: f32,
    pub(crate) hp: f32,
    pub(crate) ry: f32,
}

#[allow(clippy::too_many_arguments)]
pub(crate) const fn sk(
    arl: f32,
    arr: f32,
    apl: f32,
    apr: f32,
    lpl: f32,
    lpr: f32,
    knl: f32,
    knr: f32,
    lrl: f32,
    lrr: f32,
    hy: f32,
    hp: f32,
    ry: f32,
) -> StepKey {
    StepKey {
        arl,
        arr,
        apl,
        apr,
        lpl,
        lpr,
        knl,
        knr,
        lrl,
        lrr,
        hy,
        hp,
        ry,
    }
}

/// 基准站姿约定（各乐句首帧向它看齐）：臂 ∓0.35 微外张、膝 0.25 微屈——
/// 与 joints() 的 idle 呼吸底噪同量级，w→0 归位时与底层姿势自然连续。

/// 拍内过渡窗插值：fract = 拍内进度 0..1，窗口内 smoothstep 从 prev 流向 next。
fn kf_step(prev: &StepKey, next: &StepKey, fract: f32, spec: &DanceSpec) -> StepKey {
    let (u0, u1) = spec.window;
    let u = ((fract - u0) / (u1 - u0)).clamp(0.0, 1.0);
    let e = u * u * (3.0 - 2.0 * u);
    let l = |a: f32, b: f32| a + (b - a) * e;
    // ry 走最短旋转路径（TAU≡0）：乐句边界 SPIN 定格(TAU)→TRAVOLTA(0.12)
    // 读作正向微转 0.12 而非反向回甩一整圈；SPIN 的 0→PI→TAU 整圈转体
    // 每步 delta=PI 恰在边界不折返，不受影响
    let mut dry = next.ry - prev.ry;
    if dry > std::f32::consts::PI {
        dry -= std::f32::consts::TAU;
    } else if dry < -std::f32::consts::PI {
        dry += std::f32::consts::TAU;
    }
    StepKey {
        arl: l(prev.arl, next.arl),
        arr: l(prev.arr, next.arr),
        apl: l(prev.apl, next.apl),
        apr: l(prev.apr, next.apr),
        lpl: l(prev.lpl, next.lpl),
        lpr: l(prev.lpr, next.lpr),
        knl: l(prev.knl, next.knl),
        knr: l(prev.knr, next.knr),
        lrl: l(prev.lrl, next.lrl),
        lrr: l(prev.lrr, next.lrr),
        hy: l(prev.hy, next.hy),
        hp: l(prev.hp, next.hp),
        ry: prev.ry + dry * e,
    }
}

/// 采样编舞：beat（浮点拍数）→ 当前舞步关键帧。32 拍（4 乐句）循环。
pub(crate) fn sample_step(beat: f32, st: DanceStyle) -> StepKey {
    let b = beat.rem_euclid(32.0);
    let spec = st.spec();
    let bars = spec.bars;
    let bar = ((b / 8.0) as usize).min(3);
    let bi = (b % 8.0) as usize; // fract=0 时 bi∈0..7（b 恰为 8 的倍数会进位到下乐句首拍）
    let fr = b % 1.0;
    kf_step(&bars[bar][bi], &bars[bar][bi + 1], fr, spec)
}

/// 每拍脉冲 0..1（拍点最强）：脉冲曲线查 SPEC 表（disco/僵尸 sin² 持续律动、
/// robot 瞬发衰减阶跃）。冻结拍（fract=0 的整数 beat 且退场）由调用方钳到 0。
pub(crate) fn beat_pulse(beat: f32, st: DanceStyle) -> f32 {
    (st.spec().pulse)(beat.rem_euclid(1.0))
}

/// 跳舞相位（d 有符号秒：>0 进行 / <0 退场）
/// → (进场增益 w, 舞步关键帧, 退场亮相包络 fl, 入场甩身角 ent)。
/// 节拍钟从 t=0 就连续跑：进场只是幅度增益，拍点不因入场延迟错位。
/// 退场：0..0.5s 定格谢幕（双臂高举仰头）、0.5..1.5s 与底层姿势连续归位、
/// 1.5..1.7s 纯 idle 余量。
pub(crate) fn dance_phases(d: f32, st: DanceStyle, beat: f32) -> (f32, StepKey, f32, f32) {
    let ss = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    let key = sample_step(beat, st);
    if d >= 0.0 {
        let w = ss(d / 0.8);
        let ent = std::f32::consts::FRAC_PI_2 * (1.0 - ss(d / 0.8)); // 半圈甩身入场
        (w, key, 0.0, ent)
    } else {
        let u = -d;
        let fl = ss(u / 0.35) * (1.0 - ss((u - 0.8) / 0.6));
        let w = 1.0 - ss((u - 0.5) / 1.0);
        (w, key, fl, 0.0)
    }
}

/// 姿势预设注册表：named pose 的关节级覆盖（joints 消费）。spin/wiggle 是
/// 纯根级姿势（见 over_yaw_extra）、sword 是擎天专属根级故事线，均不在此表。
/// 新姿势 = 表加一行（+刚性皮肤的部件摆分支，如有）。
type JointFx = fn(&mut Joints, f32, &dyn Fn(f32) -> f32);
const POSE_FX: &[(&str, JointFx)] = &[
    // 打招呼：右臂高举挥动，左臂归零（前伸臂压下）
    ("wave", wave::wave),
    // 点头 / 摇头：头部叠加振荡（钳在自然范围）
    ("nod", nod::nod),
    ("shake", shake::shake),
];

/// 查表应用姿势覆盖（model::joints 单点调用；osc = 拍内相位振荡器）。
pub(crate) fn apply_pose_fx(name: &str, j: &mut Joints, ph: f32, osc: &dyn Fn(f32) -> f32) {
    for (n, fx) in POSE_FX {
        if *n == name {
            fx(j, ph, osc);
        }
    }
}

// ==================== 睡眠特效注册表 ====================
/// 睡眠特效定义 = 故事线参数（anim 消费）+ 根矩阵/道具装配（model 消费）。
/// 三种特效的全部事实一张表——anim 的故事钟封顶/击穿/倒放速率/睁眼窗与
/// build() 的道具分发不再各自硬编码（v3 重构：SleepFxDef 注册表化）。
pub(crate) struct SleepFxDef {
    /// sleep style 参数接受的全部名字（含中文别名）。
    pub(crate) names: &'static [&'static str],
    /// 入睡故事钟封顶（秒；None = 不封顶——相位函数内部自夹到 0..1）。
    pub(crate) clock_cap: Option<f32>,
    /// 唤醒击穿段（立棺式）：(进入阈值, 击穿终点, 倒放起点)。唤醒时故事
    /// 钟 ≥ 阈值先正放到终点（双手打穿盖板+盖板自飞走），再跳回倒放起点
    /// 倒放散板；None = 唤醒直接倒放。
    pub(crate) punch: Option<(f32, f32, f32)>,
    /// 唤醒倒放速率（故事线秒 / 现实秒）。
    pub(crate) rewind_rate: f32,
    /// 入睡睁眼窗（秒）：故事钟 < 此值眼睛还睁着；None = 入睡即闭。
    pub(crate) eyes_open: Option<f32>,
    /// 睡眠根矩阵覆盖（站睡 = 无覆盖走正常站姿）。
    pub(crate) root: Option<fn(&Pose) -> Mat4>,
    /// 睡眠道具（站睡 = 无）：返回 (盒, 三角, 独立根矩阵)。
    pub(crate) props: PropsFn,
}

/// 睡眠道具构造签名：(盒, 三角, 独立根矩阵)。
pub(crate) type PropsFn = fn(&Pose) -> (Vec<BoxDef>, Vec<TriJ>, Mat4);

/// 站睡无道具（SleepFxDef.props 占位：站睡就是普通站姿 + Zzz）。
fn no_props(_: &Pose) -> (Vec<BoxDef>, Vec<TriJ>, Mat4) {
    (Vec::new(), Vec::new(), Mat4::IDENTITY)
}

/// 睡眠特效表（索引 = SleepFx 判别值 = Pose.sleep_fx 离散值）。
static SLEEP_FX: [SleepFxDef; 3] = [
    SleepFxDef {
        names: &["stand", "站"],
        clock_cap: None,
        punch: None,
        rewind_rate: 1.0,
        eyes_open: None,
        root: None,
        props: no_props,
    },
    SleepFxDef {
        names: &["coffin", "棺材"],
        // 入睡钉钟（与立棺 Some(SC_ALL) 同构）：躺棺故事线 et≥CX_ALL 后
        // 画面恒为完全合盖棺材，钟停在 CX_ALL 无视觉损失；不钉则睡眠钟随
        // 睡眠时长线性增长，唤醒倒放 0.49×T 秒——长睡眠（打盹不自醒累计
        // 数十分钟）唤醒后合盖棺材挂十几分钟才退场。钉钟后收场恒 ~1.8s。
        clock_cap: Some(CX_ALL),
        punch: None,
        rewind_rate: CX_ALL / 1.8, // 3.65s 故事线 → 1.8s 收场
        eyes_open: None,
        root: Some(root_coffin),
        props: build_coffin,
    },
    SleepFxDef {
        names: &["stand_coffin", "立棺"],
        clock_cap: Some(SC_ALL), // 入睡钉钟：击穿段只在唤醒后正放
        punch: Some((SC_ALL - 0.01, SC_END, SC_JUMP)),
        rewind_rate: SC_ALL / 1.2, // 1.65s 散板 → ~0.7s
        eyes_open: Some(SC_HANDS),
        root: Some(root_stand_coffin),
        props: build_stand_coffin,
    },
];

/// 查睡眠特效定义（索引 = Pose.sleep_fx 离散值；越界 = None）。
/// 历史语义：未知值曾意外按立棺渲染半残态——注册表化后统一回退站睡
/// （conformance 未锁此边缘，收紧安全）。
pub(crate) fn sleep_fx_def(kind: u8) -> Option<&'static SleepFxDef> {
    SLEEP_FX.get(kind as usize)
}

/// 睡眠 style 名 → 特效索引（表内 names 全别名）。未知名 = None =
/// 按皮肤掷骰池抽选（旧的 u8::MAX 半残语义收紧为自然回退）。
pub fn sleep_fx_by_name(s: &str) -> Option<u8> {
    SLEEP_FX
        .iter()
        .position(|d| d.names.contains(&s))
        .map(|i| i as u8)
}

/// 睡眠特效根矩阵（躺棺/立棺）：查表分发；站睡/未知特效/故事线未启动
/// （phase 0）= None（正常站姿）。矩阵体见 root_coffin / root_stand_coffin。
pub(crate) fn sleep_root(p: &Pose) -> Option<Mat4> {
    if p.sleep_phase == 0.0 {
        return None;
    }
    let root = sleep_fx_def(p.sleep_fx as u8)?.root?;
    Some(root(p))
}
