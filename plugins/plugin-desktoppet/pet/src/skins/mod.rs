//! 皮肤域（v3 重构二期）：一皮肤一文件 + 共享注册表。皮肤 = 套在人物核心
//! 框架上的附加数据——配色/外观（serde 可改）、装配函数指针、根参数基线、
//! 动作声明表（SkinAction：睡眠特效/办公行为挂接）。新增皮肤 = 本目录加一个
//! 文件 + SCHEMES 表加一项；分发层（build/root/anim/app）零改动。

pub mod alan;
pub mod cat;
pub mod humanoid;
pub mod jiangshi;
pub mod lolita;
pub mod momo;
pub mod nemesis;
pub mod nini;
pub mod optimus;
pub mod robot;
pub mod steve;
pub mod vera;
pub mod xiaomei;

pub(crate) use humanoid::build_humanoid;

// 宏体自包含：SK_*/hinge_point/jmat 用 $crate 全路径——macro_rules! 的自由
// 标识符在展开点解析，皮肤文件无需为此导入骨架常量（新皮肤零负担）。
use crate::model::{AltShape, BoxDef, Joints, Pose, RootParams, TriJ};

/// 皮肤装配函数签名（SkinDef.build 字段类型别名，避 clippy::type_complexity）。
pub type BuildFn = fn(&Pose, &PartColors, &Appearance) -> (Vec<BoxDef>, Vec<TriJ>);

#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PartColors {
    pub skin: [f32; 3],
    pub hair: [f32; 3],
    pub shirt: [f32; 3],
    pub pants: [f32; 3],
    pub shoes: [f32; 3],
    pub eye: [f32; 3],
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
pub enum EyeKind {
    /// alias = 肤色包 JSON 的小写写法；序列化输出保持变体名（旧配置兼容）
    #[serde(alias = "round")]
    Round,
    #[serde(alias = "slit")]
    Slit,
    #[serde(alias = "glow")]
    Glow,
}

/// 人形视觉标志（通用装配路径 build_boxes/face 消费）。独立装配路径
/// （cyber/armored/transformer/lolita/jiangshi）的皮肤不需要这些——
/// 它们的造型全部写在自己的装配函数里，用 `plain(eye)` 构造。
#[derive(Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Appearance {
    pub long_hair: bool,
    pub dress: bool,
    pub eye: EyeKind,
    pub cat_ears: bool,
    pub tail: bool,
    pub antenna: bool,
    /// Nemesis 造型：侧耳块 + 红晕 + 胸前三键 + 红球天线
    pub nemesis: bool,
}

/// 皮肤定义 = 身份与配色 + 装配函数 + 动作声明。
#[derive(Clone)]
pub struct SkinDef {
    pub id: &'static str,
    pub name: &'static str,
    pub colors: PartColors,
    pub appearance: Appearance,
    /// 装配：Pose → (盒, 三角)（局部坐标；根矩阵外乘）。
    pub build: BuildFn,
    /// 根参数基线：行走呼吸/坐下/拎摆 + 皮肤级基线（擎天变形/夜刀跑车/
    /// 僵尸跳的家族差异在此进入，统一分发 root() 消费）。
    pub root_base: fn(&Pose) -> RootParams,
    /// 动作声明表：睡眠特效掷骰/办公道具压制的挂接分发（见 SkinAction）。
    pub actions: &'static [SkinAction],
    /// 办公坐姿几何 (坐深, 膝y, 桌面高, 缩放)——桌椅道具与坐深注入共用。
    pub work_geo: (f32, f32, f32, f32),
    /// 行走变形目标（app 帧同步注入 anim.walk_alt：夜刀=跑车，其余=战斗机）。
    pub walk_alt: AltShape,
    /// 缺省舞风名（pose dance 无 style 参数时；None = disco）。
    pub dance_default: Option<&'static str>,
    /// 办公开场台词（None = 不说）。
    pub office_say: Option<&'static str>,
    /// 有载具形态（擎天）：载具变形中桌椅坐不下，桌椅不出现。
    pub vehicle_morph: bool,
    /// 任何舞风都出篝火（僵尸标志）；false = 仅 Jiangshi 舞风出（篝火舞会彩蛋）。
    pub bonfire_always: bool,
}

impl SkinDef {
    /// 该皮肤是否渲染指定睡眠特效的道具与故事线（fx = Pose.sleep_fx 离散值）。
    /// 动作表外特效=不渲染（掷骰保证缺省抽不到；style 直指时自然静默站睡）。
    pub fn supports_sleep(&self, fx: f32) -> bool {
        let tag = sleep_tag_of(fx);
        self.actions.iter().any(|a| a.tag == tag)
    }
    /// 办公桌椅是否被皮肤动作压掉（僵尸办公=巡逻跳，无桌椅）。
    pub fn suppress_work_props(&self) -> bool {
        self.actions
            .iter()
            .any(|a| a.tag == "work" && a.suppress_props)
    }
}

const fn rgb(hex: u32) -> [f32; 3] {
    [
        ((hex >> 16) & 255) as f32 / 255.0,
        ((hex >> 8) & 255) as f32 / 255.0,
        (hex & 255) as f32 / 255.0,
    ]
}

/// 人形视觉标志构造器（通用装配路径皮肤）。
#[allow(clippy::too_many_arguments)]
const fn look(
    eye: EyeKind,
    long_hair: bool,
    dress: bool,
    cat_ears: bool,
    tail: bool,
    antenna: bool,
    nemesis: bool,
) -> Appearance {
    Appearance {
        long_hair,
        dress,
        eye,
        cat_ears,
        tail,
        antenna,
        nemesis,
    }
}

/// 独立装配路径皮肤构造器：视觉标志全关（造型在装配函数里）。
const fn plain(eye: EyeKind) -> Appearance {
    Appearance {
        long_hair: false,
        dress: false,
        eye,
        cat_ears: false,
        tail: false,
        antenna: false,
        nemesis: false,
    }
}

/// 人类标准骨架坐姿（僵尸等免费继承）。
const WORK_HUMAN: (f32, f32, f32, f32) = (5.6, 4.3, 10.2, 1.0);

// ==================== 动作挂接（SkinAction） ====================
/// 皮肤动作声明：tag 标记 + 权重 + 挂接点。皮肤注册时把动作挂到标记上；
/// 分发（root()/anim 掷骰/办公道具门控）先查外部注册、无注册才走内部
/// 原始动作——核心、皮肤、动作三层解耦的挂接层。
///
/// tag 语义：`*` 通配（恒命中）；`sleep_stand` / `sleep_coffin` /
/// `sleep_stand_coffin` = 睡眠特效（weight = 掷骰权重）；`work` = 办公
/// （suppress_props = 压掉桌椅道具）；`dance_<style>` / 姿势名 = 预留钩子。
pub struct SkinAction {
    pub tag: &'static str,
    /// 掷骰权重（睡眠特效；其余动作 0）。
    pub weight: u32,
    /// 关节级钩子（预留：joints() 之后按 tag 注入）。
    pub joints: Option<fn(&mut Joints, &Pose)>,
    /// 根级钩子：命中后就地改写根参数包（assemble 之前）。
    pub root: Option<fn(&Pose, &mut RootParams)>,
    /// 压掉默认道具（办公桌椅）。
    pub suppress_props: bool,
}

/// 非僵尸皮肤的动作表：只有站睡（掷骰自然抽不出棺材系特效）。
pub(crate) const HUMAN_ACTIONS: &[SkinAction] = &[SkinAction {
    tag: "sleep_stand",
    weight: 1,
    joints: None,
    root: None,
    suppress_props: false,
}];

/// 僵尸动作表：三档睡眠（20% 站 / 40% 躺棺 / 40% 立棺）+ 办公压桌椅
/// （巡逻跳，无桌椅）。
pub(crate) const JS_ACTIONS: &[SkinAction] = &[
    SkinAction {
        tag: "sleep_stand",
        weight: 2,
        joints: None,
        root: None,
        suppress_props: false,
    },
    SkinAction {
        tag: "sleep_coffin",
        weight: 4,
        joints: None,
        root: None,
        suppress_props: false,
    },
    SkinAction {
        tag: "sleep_stand_coffin",
        weight: 4,
        joints: None,
        root: None,
        suppress_props: false,
    },
    SkinAction {
        tag: "work",
        weight: 0,
        joints: None,
        root: None,
        suppress_props: true,
    },
];

/// 睡眠特效离散值（Pose.sleep_fx）→ 动作 tag。
pub(crate) fn sleep_tag_of(fx: f32) -> &'static str {
    match fx as u8 {
        1 => "sleep_coffin",
        2 => "sleep_stand_coffin",
        _ => "sleep_stand",
    }
}

/// 动作 tag → 睡眠特效离散值（anim 掷骰选出 tag 后映射回 Pose.sleep_fx）。
pub fn sleep_fx_of_tag(tag: &str) -> u8 {
    match tag {
        "sleep_coffin" => 1,
        "sleep_stand_coffin" => 2,
        _ => 0,
    }
}

pub const SCHEMES: [SkinDef; 12] = [
    steve::SKIN,
    xiaomei::SKIN,
    alan::SKIN,
    momo::SKIN,
    cat::SKIN,
    robot::SKIN,
    nemesis::SKIN,
    nini::SKIN,
    vera::SKIN,
    optimus::SKIN,
    lolita::SKIN,
    jiangshi::SKIN,
];

// ==================== 用户肤色包（F1 数据化皮肤） ====================
/// 自定义皮肤目录：%APPDATA%/desktop-pet/skins/*.json——每个文件一个肤色包
/// （人类标准骨架 + 自定义配色/外观标志），启动时加载一次，追加在内置表之后。
/// 运行时皮肤列表一律走 [`all`]；静态索引（测试、内置皮肤互引）继续用
/// SCHEMES——内置 0..11 的索引永不变化，自定义包只会追加在尾部。

#[derive(serde::Deserialize)]
struct CustomSkin {
    /// 菜单/遥测显示名
    name: String,
    /// 皮肤 id（缺省 = 文件名去扩展）
    #[serde(default)]
    id: Option<String>,
    /// 六色槽，"#RRGGBB"
    colors: CustomColors,
    #[serde(default)]
    long_hair: bool,
    #[serde(default)]
    dress: bool,
    #[serde(default)]
    cat_ears: bool,
    #[serde(default)]
    tail: bool,
    #[serde(default)]
    antenna: bool,
    /// round / slit / glow（缺省 round）
    #[serde(default)]
    eye_kind: Option<EyeKind>,
}

#[derive(serde::Deserialize)]
struct CustomColors {
    skin: String,
    hair: String,
    shirt: String,
    pants: String,
    shoes: String,
    eye: String,
}

fn parse_hex(s: &str) -> Option<[f32; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some(rgb(v))
}

/// 全部皮肤 = 内置 SCHEMES + 用户肤色包（首调加载一次，进程内缓存）。
pub fn all() -> &'static [SkinDef] {
    use std::sync::OnceLock;
    static ALL: OnceLock<Vec<SkinDef>> = OnceLock::new();
    ALL.get_or_init(|| {
        let mut v: Vec<SkinDef> = SCHEMES.to_vec();
        v.extend(load_custom());
        v
    })
    .as_slice()
}

fn load_custom() -> Vec<SkinDef> {
    let mut dir = std::env::var_os("APPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    dir.extend(["desktop-pet", "skins"]);
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<std::path::PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
        .collect();
    files.sort(); // 文件名序 = 索引序（确定性）
    let mut out = Vec::new();
    for f in files {
        let fallback_id = f
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("custom")
            .to_string();
        match std::fs::read_to_string(&f)
            .map_err(|e| e.to_string())
            .and_then(|t| serde_json::from_str::<CustomSkin>(&t).map_err(|e| e.to_string()))
        {
            Ok(c) => {
                out.push(custom_to_def(&c, &fallback_id));
                crate::log::info(&format!("已加载肤色包 {}（{}）", f.display(), c.name));
            }
            Err(e) => {
                crate::log::error(&format!("肤色包 {} 加载失败: {e}", f.display()));
            }
        }
    }
    out
}

fn custom_to_def(c: &CustomSkin, fallback_id: &str) -> SkinDef {
    let hex = |s: &str| parse_hex(s).unwrap_or([0.8, 0.8, 0.8]);
    let mut def = steve::SKIN.clone(); // 人类标准骨架：build/root/actions/几何全套继承
    def.id = Box::leak(
        c.id.clone()
            .unwrap_or_else(|| fallback_id.to_string())
            .into_boxed_str(),
    );
    def.name = Box::leak(c.name.clone().into_boxed_str());
    def.colors = PartColors {
        skin: hex(&c.colors.skin),
        hair: hex(&c.colors.hair),
        shirt: hex(&c.colors.shirt),
        pants: hex(&c.colors.pants),
        shoes: hex(&c.colors.shoes),
        eye: hex(&c.colors.eye),
    };
    def.appearance = Appearance {
        long_hair: c.long_hair,
        dress: c.dress,
        eye: c.eye_kind.unwrap_or(EyeKind::Round),
        cat_ears: c.cat_ears,
        tail: c.tail,
        antenna: c.antenna,
        nemesis: false,
    };
    def
}

#[cfg(test)]
mod tests;

// ==================== 骨架几何常量表 ====================
// 装配宏的关节 pivot 唯一事实来源（joints() 只产角度，骨架几何在这张表）。
// 头/臂链全皮肤同值；腿链有两代——girl/jiangshi 用初代 ±1.8/5.6（膝
// y6.4），通用人形与 lolita 用 ±2.0/6.0（膝 y6.0 = 腿中点）；薇拉独立
// 真实比例骨架。数值即事实（历次钦定的产物），注册表不强行统一。
pub(crate) const SK_HEAD: (f32, f32) = (0.0, 24.0); // 颈根（头链 pivot）
pub(crate) const SK_HEAD_DY: f32 = 4.0; // 头中心相对颈根
pub(crate) const SK_SHOULDER: (f32, f32) = (3.9, 21.4); // 肩（girl/jiangshi/lolita 臂链）
pub(crate) const SK_HIP: (f32, f32) = (1.8, 12.0); // 髋（girl/jiangshi 腿链）
pub(crate) const SK_KNEE_LEN: f32 = 5.6; // girl/jiangshi 大腿长（膝 y = 12−5.6 = 6.4）
pub(crate) const SK_BOX_HIP: (f32, f32) = (2.0, 12.0); // 髋（通用人形/lolita 腿链）
pub(crate) const SK_BOX_KNEE_LEN: f32 = 6.0; // 通用大腿长（膝 y6.0）
pub(crate) const SKV_NECK: (f32, f32) = (0.0, 26.5); // 薇拉颈根（真实比例：肩 y25.45/
                                                     // 髋 y14.6，脚底 0，头顶 ~31.9）
pub(crate) const SKV_HEAD_DY: f32 = 3.4; // 薇拉：头中心相对颈 pivot
pub(crate) const SKV_HEAD_Z: f32 = 0.08; // 薇拉：头链 z 偏移（真实装甲颈）
pub(crate) const SKV_SHOULDER: (f32, f32) = (2.0, 25.45); // 薇拉：肩
pub(crate) const SKV_ARM_SPLAY: f32 = 0.2; // 薇拉：臂恒定外张（离开躯干轮廓）
pub(crate) const SKV_HIP: (f32, f32) = (1.05, 14.6); // 薇拉：髋
pub(crate) const SKV_KNEE_LEN: f32 = 6.95; // 薇拉：大腿长（膝甲盒世界 y7.65 即关节标记）

// ==================== 人形装配宏（唯一实现） ====================
// macro_rules! 的 hygiene：宏体不能引用展开点的局部变量（j/boxes/tris），
// 所以实现宏把这些名字作为 ident 参数收进来，各装配函数用一行本地 shim
// 绑定自己的局部名（stat!(…) → asm_stat!(boxes, …)）——装配体与骨架
// 常量只写一遍，girl/jiangshi/lolita 不再各手抄 130 行宏块。
// （"宏不用闭包"的旧教训仍在：闭包长期持有 &mut boxes/tris，与直接
// push 产生 E0499 借用冲突；宏按次展开无此问题。）

// ---- 通用装配（girl/jiangshi 共用：人类标准骨架，直接 push） ----
macro_rules! asm_stat {
    ($b:ident, $x:expr, $y:expr, $z:expr, $half:expr, $col:expr $(,)?) => {
        $b.push(BoxDef {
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
// 头部件（随头部关节；pivot 颈根 y24，头中心 offset y=4+dy）
macro_rules! asm_hpart {
    ($j:ident, $b:ident, $dx:expr, $dy:expr, $dz:expr, $half:expr, $col:expr $(,)?) => {
        $b.push(BoxDef {
            pivot: Vec3::new($crate::skins::SK_HEAD.0, $crate::skins::SK_HEAD.1, 0.0),
            offset: Vec3::new($dx, $crate::skins::SK_HEAD_DY + $dy, $dz),
            half: $half,
            yaw: $j.head_yaw,
            pitch: $j.head_pitch,
            roll: $j.head_roll_sit,
            col: $col,
            a: 1.0,
        })
    };
}
// 头三角（局部坐标相对头中心）
macro_rules! asm_htri {
    ($j:ident, $t:ident, $pts:expr, $col:expr, $a:expr $(,)?) => {
        $t.push(TriJ {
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
        })
    };
}
// 任意矩阵世界三角（躯干饰线/马尾/悬浮件）
macro_rules! asm_wtri {
    ($t:ident, $m:expr, $pts:expr, $col:expr, $a:expr $(,)?) => {
        $t.push(TriJ {
            m: $m,
            pts: $pts,
            col: $col,
            a: $a,
        })
    };
}
// 臂部件（随臂关节；pivot ±3.9、y 21.4，offset 沿臂轴）
macro_rules! asm_apart {
    ($j:ident, $b:ident, $s:expr, $dy:expr, $half:expr, $col:expr $(,)?) => {{
        let (roll, pitch) = if $s < 0.0 {
            ($j.arm_roll_l, $j.arm_pitch_l)
        } else {
            ($j.arm_roll_r, $j.arm_pitch_r)
        };
        $b.push(BoxDef {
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
        })
    }};
}
// 臂三角（长指甲爪等；local y− = 指尖方向）
macro_rules! asm_atri {
    ($j:ident, $t:ident, $s:expr, $dy:expr, $pts:expr, $col:expr $(,)?) => {{
        let (roll, pitch) = if $s < 0.0 {
            ($j.arm_roll_l, $j.arm_pitch_l)
        } else {
            ($j.arm_roll_r, $j.arm_pitch_r)
        };
        $t.push(TriJ {
            m: $crate::model::jmat(
                Vec3::new(
                    $s * $crate::skins::SK_SHOULDER.0,
                    $crate::skins::SK_SHOULDER.1,
                    0.0,
                ),
                0.0,
                pitch,
                roll,
                Vec3::new(0.0, $dy, 0.0),
            ),
            pts: $pts,
            col: $col,
            a: 1.0,
        })
    }};
}
// 腿部件（随腿关节；pivot ±1.8、y 12）
macro_rules! asm_lpart {
    ($j:ident, $b:ident, $s:expr, $dy:expr, $dz:expr, $half:expr, $col:expr $(,)?) => {{
        let (pitch, roll) = if $s < 0.0 {
            ($j.leg_pitch_l, $j.leg_roll_l)
        } else {
            ($j.leg_pitch_r, $j.leg_roll_r)
        };
        $b.push(BoxDef {
            pivot: Vec3::new($s * $crate::skins::SK_HIP.0, $crate::skins::SK_HIP.1, 0.0),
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
// 小腿段：挂膝点续链（pitch+knee），klen=5.6（膝在 y6.4）。
// $dy 相对膝点的垂下位偏移（膝下为负、膝上为正）
macro_rules! asm_lshin {
    ($j:ident, $b:ident, $s:expr, $dy:expr, $dz:expr, $half:expr, $col:expr $(,)?) => {{
        let (pitch, roll, knee) = if $s < 0.0 {
            ($j.leg_pitch_l, $j.leg_roll_l, $j.knee_l)
        } else {
            ($j.leg_pitch_r, $j.leg_roll_r, $j.knee_r)
        };
        $b.push(BoxDef {
            pivot: $crate::model::hinge_point(
                $s * $crate::skins::SK_HIP.0,
                $crate::skins::SK_HIP.1,
                $crate::skins::SK_KNEE_LEN,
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
        })
    }};
}
// 小腿段三角（蕾丝边等；挂膝点续链）
macro_rules! asm_lshin_tri {
    ($j:ident, $t:ident, $s:expr, $dy:expr, $dz:expr, $pts:expr, $col:expr $(,)?) => {{
        let (pitch, roll, knee) = if $s < 0.0 {
            ($j.leg_pitch_l, $j.leg_roll_l, $j.knee_l)
        } else {
            ($j.leg_pitch_r, $j.leg_roll_r, $j.knee_r)
        };
        $t.push(TriJ {
            m: $crate::model::jmat(
                $crate::model::hinge_point(
                    $s * $crate::skins::SK_HIP.0,
                    $crate::skins::SK_HIP.1,
                    $crate::skins::SK_KNEE_LEN,
                    pitch,
                    roll,
                ),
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
pub(crate) use asm_apart;
pub(crate) use asm_atri;
pub(crate) use asm_hpart;
pub(crate) use asm_htri;
pub(crate) use asm_lpart;
pub(crate) use asm_lshin;
pub(crate) use asm_lshin_tri;
pub(crate) use asm_stat;
pub(crate) use asm_wtri;
