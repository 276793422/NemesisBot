//! 状态机 + 程序动画：桌面自由漫游、永远面向主人。
//! 动作引擎（engine.rs）的运行时效果（气泡/姿势覆盖/指定视线/跳跃）注入到这里。

pub const U: f32 = 9.0; // 1 模型单位 = 9 逻辑像素（×缩放）
pub const FALL_G: f32 = 1500.0; // 重力下落的窗口加速度（逻辑像素/秒²）
const WALK_SPEED: f32 = 230.0; // 漫游速度（逻辑像素/秒）
pub const PET_H: f32 = 32.0; // 人物总高（模型单位）

#[derive(Debug, Default, PartialEq, Clone, Copy)]
pub enum PetState {
    #[default]
    Idle,
    Walk,
    Sleep,
    Drag,
    Hop,  // 跳跃（引擎驱动）
    Fall, // 重力开启时拖拽释放后的整窗下落
}

pub struct Bubble {
    pub text: String,
    pub t: f32,
    pub dur: f32,
}

pub use crate::model::{AltShape, DanceStyle, Pose};

/// 变形动画时长（秒）。
const MORPH_DUR: f32 = 0.8;

pub struct Anim {
    pub state: PetState,
    pub pos: (f32, f32),
    pub vy_win: f32,
    pub rel_vy: f32,
    pub view: (f32, f32),
    pub anim_speed: f32,
    pub follow: bool,
    pub auto: bool,

    bounds: (f32, f32),
    /// 当前显示器原点（全局虚拟桌面逻辑坐标；主屏=(0,0)）。pos 是全局
    /// 逻辑坐标——多屏时副屏（负坐标/偏移原点）行走/重力/钳制都靠它平移。
    pub mon_origin: (f32, f32),
    /// 全部显示器的逻辑矩形（x,y,w,h，逐屏按自身缩放折算；主屏=(0,0)）。
    /// 空 = 单屏/未注入——一切跨屏钳制与取点退化为当前屏旧路径（回归安全网）。
    monitors: Vec<(f32, f32, f32, f32)>,
    /// 自定义步行范围（逻辑像素 x,y,w,h）；None = 全屏
    roam_area: Option<(f32, f32, f32, f32)>,
    /// 表情覆盖：(kind, prog, dur)
    emote: Option<(String, f32, f32)>,
    target: (f32, f32),
    t: f32,
    phase: f32,
    sit: f32,
    lean: f32,
    hop: Option<(f32, f32, f32)>, // (prog, height, dur)
    over: Option<(String, f32, f32)>,
    look: Option<((f32, f32), f32, f32)>,
    pub bubble: Option<Bubble>,
    eyes_wide: f32,
    lean_t: f32,
    squash_t: f32,
    blink_in: f32,
    blink_t: f32,
    z_in: f32,
    idle_in: f32,
    gaze_cursor: Option<(f32, f32)>, // 全屏逻辑坐标光标
    drag_vx: f32,
    sway: f32,
    cursor: Option<(f32, f32)>,
    prev_cursor: Option<(f32, f32)>,
    seed: u32,
    /// 变形状态机：morph 从 0（alt_a）到 1（alt_b）插值；只有变形完成后才接受新目标。
    alt_a: AltShape,
    alt_b: AltShape,
    morph: f32,
    /// Walk 态的变形目标（皮肤注入：夜刀=跑车，其余=战斗机）。app 每帧同步。
    pub walk_alt: AltShape,
    /// 载具朝向平滑值（0 或 PI，lerp 过渡 = 掉头动画）。
    veh_yaw: f32,
    /// 办公坐姿会话：(已进行秒数, 时长秒数)。结束后保留 ~1.7s 播起立收桌退场动画。
    work: Option<(f32, f32)>,
    /// 跳舞会话：(已进行秒数, 时长秒数, 风格)。结束后保留 ~1.7s 播谢幕归位退场动画；
    /// 音频同步以本字段有无为准（app.frame 每帧对比启停鼓点）。
    dance: Option<(f32, f32, DanceStyle)>,
    /// 睡眠特效（仅僵尸皮肤消费）：0 站睡 / 1 躺棺 / 2 立棺——sleep_for 掷骰或参数指定
    sleep_kind: u8,
    /// 立棺唤醒：击穿+盖板自飞走段是否已放完（放完才跳 SC_JUMP 进倒放）
    sc_punched: bool,
    /// 棺材故事时钟：Sleep 态正向累加；唤醒后 state≠Sleep 自动递减（倒放
    /// 故事线退场），归零清特效。站睡特效不消费它（累加无害）。
    sleep_clock: f32,
    /// 当前皮肤的动作声明表（app 每帧从 SCHEMES[scheme] 同步）；
    /// sleep_for 掷骰按其中 sleep_* 条目的权重抽选。
    pub sleep_actions: &'static [crate::skins::SkinAction],
    /// Agent set_joint 关节覆盖：(关节 id, 覆盖角 rad, 剩余寿命秒)。
    /// 寿命最后 0.3 秒权重线性衰减（回弹）；归零清除。墙钟衰减（update 的
    /// real_dt），不受 anim_speed 影响。
    joint_ovr: Vec<(u8, f32, f32)>,
}

fn lerp(c: f32, t: f32, rate: f32, dt: f32) -> f32 {
    c + (t - c) * (1.0 - (-rate * dt).exp())
}

impl Default for Anim {
    fn default() -> Self {
        Self::new()
    }
}

impl Anim {
    pub fn new() -> Self {
        Self {
            state: PetState::Idle,
            pos: (0.0, 0.0),
            vy_win: 0.0,
            rel_vy: 0.0,
            view: (260.0, 380.0),
            anim_speed: 1.0,
            follow: true,
            auto: true,
            bounds: (1920.0, 1080.0),
            mon_origin: (0.0, 0.0),
            monitors: Vec::new(),
            roam_area: None,
            emote: None,
            target: (0.0, 0.0),
            t: 0.0,
            phase: 0.0,
            sit: 0.0,
            lean: -0.07,
            hop: None,
            over: None,
            look: None,
            bubble: None,
            eyes_wide: 0.0,
            lean_t: -0.07,
            squash_t: 0.0,
            blink_in: 2.5,
            blink_t: 0.0,
            z_in: 0.0,
            idle_in: 3.0,
            gaze_cursor: None,
            drag_vx: 0.0,
            sway: 0.0,
            cursor: None,
            prev_cursor: None,
            seed: 0x9e3779b9,
            alt_a: AltShape::Robot,
            alt_b: AltShape::Robot,
            morph: 1.0,
            walk_alt: AltShape::Jet,
            veh_yaw: 0.0,
            work: None,
            dance: None,
            sleep_kind: 0,
            sc_punched: false,
            sleep_clock: 0.0,
            sleep_actions: &[],
            joint_ovr: Vec::new(),
        }
    }

    /// set_joint 原语落地：设置/替换一个关节的覆盖角（同 id 替换，其余保留）。
    /// dur_ms 含最后 0.3s 的回弹窗。
    pub fn set_joint(&mut self, id: u8, rad: f32, dur_ms: f32) {
        let life = (dur_ms / 1000.0).max(0.05) + 0.3;
        if let Some(e) = self.joint_ovr.iter_mut().find(|(jid, _, _)| *jid == id) {
            *e = (id, rad, life);
        } else {
            self.joint_ovr.push((id, rad, life));
        }
    }

    /// 关节覆盖遥测：[(关节名, 角度 deg, 权重)]（state 快照用）
    pub fn joint_ovr_info(&self) -> Vec<(&'static str, f32, f32)> {
        self.joint_ovr
            .iter()
            .filter_map(|(id, rad, left)| {
                crate::model::JOINT_NAMES
                    .get(*id as usize)
                    .map(|name| (*name, rad.to_degrees(), (*left / 0.3).min(1.0)))
            })
            .collect()
    }

    /// 注入当前皮肤的动作声明表（app 层 scheme 同步通道调用）。
    pub fn set_sleep_actions(&mut self, actions: &'static [crate::skins::SkinAction]) {
        self.sleep_actions = actions;
    }

    fn rnd(&mut self) -> f32 {
        self.seed = self.seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (self.seed >> 8) as f32 / (1u32 << 24) as f32
    }
    fn rnd_range(&mut self, k: f32) -> f32 {
        self.rnd() * k
    }

    pub fn pose(&self) -> Pose {
        let lift = match &self.hop {
            Some((p, h, _)) => h * (std::f32::consts::PI * p.min(1.0)).sin(),
            None => 0.0,
        };
        // 表情覆盖（正弦淡入淡出）：mouth 增强 / 瞪眼 / 闭眼下限
        let (mouth_fx, wide_fx, blink_fx) = match &self.emote {
            Some((k, p, _)) => {
                let fade = (std::f32::consts::PI * p.min(1.0)).sin();
                match k.as_str() {
                    "happy" => (0.3 * fade, 0.0, 0.0),
                    "surprised" => (0.45 * fade, fade, 0.0),
                    "sleepy" => (0.0, 0.0, 0.55 * fade),
                    _ => (0.0, 0.0, 0.0),
                }
            }
            None => (0.0, 0.0, 0.0),
        };
        let base_blink = if self.state == PetState::Sleep {
            // 睡眠特效睁眼窗（SLEEP_FX 注册表）：立棺围板阶段（<SC_HANDS）
            // 眼睛还睁着（草图步4：闭眼在双手放下那一拍）；无睁眼窗的特效
            // 入睡即闭
            match crate::model::sleep_fx_def(self.sleep_kind) {
                Some(def) => match def.eyes_open {
                    Some(t) if self.sleep_clock < t => self.blink_t.max(0.0) * 7.7, // 0.13s → ~1
                    _ => 1.0,
                },
                None => 1.0,
            }
        } else {
            self.blink_t.max(0.0) * 7.7 // 0.13s → ~1
        };
        let (mut dance_v, mut dance_st, mut dance_beat) = (0.0, DanceStyle::Disco, 0.0);
        if let Some((t, dur, st)) = &self.dance {
            dance_st = *st;
            if t < dur {
                dance_v = *t;
                dance_beat = t / st.beat_len();
            } else {
                dance_v = -(*t - *dur); // 退场倒计时（谢幕→归位）
                dance_beat = (dur / st.beat_len()).floor();
            }
        }
        Pose {
            t: self.t,
            walk_phase: self.phase,
            moving: self.state == PetState::Walk,
            sit: self.sit,
            gaze: self.gaze_now(),
            blink: (base_blink + blink_fx).min(1.0),
            mouth_open: (match &self.bubble {
                Some(b) if b.t < b.dur * 0.85 => (b.t * 11.0).sin().mul_add(0.5, 0.5) * 0.85,
                _ => 0.0,
            } + mouth_fx)
                .min(1.0),
            eyes_wide: (self.eyes_wide + wide_fx).min(1.3),
            dragging: self.state == PetState::Drag || self.state == PetState::Fall,
            lean: self.lean,
            sway: self.sway,
            over: self.over.as_ref().map(|(n, p, _)| (n.clone(), *p)),
            jump: self.hop.as_ref().map(|(p, h, _)| (*p, *h)),
            squash: self.squash_t.max(0.0) / 0.18,
            shadow: (1.0 - lift * 0.05).clamp(0.3, 1.0),
            alt_from: self.alt_a,
            alt_to: self.alt_b,
            morph: self.morph,
            veh_yaw: self.veh_yaw,
            // 办公时间线：进行中为正秒数，结束后退场倒计时为负秒数
            work: match &self.work {
                Some((t, dur)) => {
                    if t < dur {
                        *t
                    } else {
                        -(*t - *dur)
                    }
                }
                None => 0.0,
            },
            work_drop: 5.6,
            // 跳舞时间线：进行中 dance>0（beat=浮点拍数），退场 dance<0（beat 冻结在最后一整拍）
            dance: dance_v,
            dance_style: dance_st,
            dance_beat,
            // 睡眠特效（仅僵尸消费）：Sleep 中正播故事线，唤醒退场自动倒放
            // （update 在非 Sleep 态递减 sleep_clock，model 取 abs() 复用同一条曲线）
            sleep_fx: self.sleep_kind as f32,
            sleep_phase: if self.sleep_kind > 0
                && (self.state == PetState::Sleep || self.sleep_clock > 0.0)
            {
                self.sleep_clock
            } else {
                0.0
            },
            // Agent set_joint 关节覆盖：权重=剩余寿命压到回弹窗内线性衰减
            //（最后 0.3 秒从 1 → 0，动画自然滑回默认姿态）
            joint_ovr: {
                let mut ovr = [(0u8, 0.0f32, 0.0f32); 4];
                for (i, (id, rad, left)) in self.joint_ovr.iter().take(4).enumerate() {
                    ovr[i] = (*id, *rad, (*left / 0.3).min(1.0));
                }
                ovr
            },
        }
    }

    /// 当前视线：睡觉或关闭跟随时不看；look 覆盖优先；否则用全屏光标相对头部的方向
    fn gaze_now(&self) -> (f32, f32) {
        if self.state == PetState::Sleep || !self.follow {
            return (0.0, 0.0);
        }
        if let Some(((lx, ly), _, dur)) = &self.look {
            if *dur > 0.0 {
                return (*lx, *ly);
            }
        }
        if let Some(gc) = self.gaze_cursor {
            // 头部中心在屏幕逻辑坐标 (pos.x, pos.y - 27u)，光标相对它的方向
            let hx = self.pos.0;
            let hy = self.pos.1 - 27.0 * U;
            let r = 340.0; // 归一化半径：光标偏离 340px 即看满
            let gx = ((gc.0 - hx) / r).clamp(-1.0, 1.0);
            let gy = ((hy - gc.1) / r).clamp(-1.0, 1.0);
            return (gx, gy);
        }
        let Some(c) = self.cursor else {
            return (0.0, 0.0);
        };
        let (w, h) = self.view;
        let gx = ((c.0 - w * 0.5) / (w * 0.5)).clamp(-1.0, 1.0);
        let gy = ((h * 0.45 - c.1) / (h * 0.5)).clamp(-1.0, 1.0);
        (gx, gy)
    }

    pub fn set_view(&mut self, w: f32, h: f32) {
        self.view = (w, h);
        // 防露头：桌宠 y 不得高于"屏顶+窗高"（窗高在屏内占位）。
        // 仅当脚在当前屏水平域内才应用——跨屏行走/人在别屏时 mon_origin 已切
        // 到新屏，旧语义会把人沿 y 瞬推过去（跨屏硬拽）。
        if self.pos.0 >= self.mon_origin.0 && self.pos.0 < self.mon_origin.0 + self.bounds.0 {
            self.pos.1 = self.pos.1.max(self.mon_origin.1 + h);
        }
    }
    /// 仅更新屏幕尺寸（位置钳制见 clamp_to_monitor / set_monitor）
    pub fn set_bounds(&mut self, w: f32, h: f32) {
        self.bounds = (w, h);
    }
    /// 显示器切换（拖去副屏/DPI 变化）：新屏原点+尺寸（全局逻辑系）。
    /// 不动 pos——悬空/拖拽中的位置交给 clamp_to_monitor 显式钳。
    pub fn set_monitor(&mut self, ox: f32, oy: f32, w: f32, h: f32) {
        self.mon_origin = (ox, oy);
        self.bounds = (w, h);
    }
    /// 位置钳进当前屏（放手/切屏后调用；拖拽/下落中不调）
    pub fn clamp_to_monitor(&mut self) {
        let (ox, oy) = self.mon_origin;
        let (bw, bh) = self.bounds;
        let (vw, _) = self.view;
        // 变量边界不许直接 clamp（BUG-20261224-017：屏比窗窄时区间倒置，
        // f32::clamp 的 min>max 断言会炸 UI 线程）
        self.pos.0 = clamp_span(self.pos.0, ox + vw * 0.5, ox + bw - vw * 0.5);
        self.pos.1 = clamp_span(self.pos.1, oy, oy + bh);
    }
    /// 自定义步行范围（逻辑像素矩形 x,y,w,h）；None = 全屏
    pub fn set_roam_area(&mut self, r: Option<(f32, f32, f32, f32)>) {
        self.roam_area = r;
    }
    /// 落地点允许的活动矩形（屏幕 ∩ 步行范围；总函数—— roam_area/屏幕
    /// 任何组合都返回有限有序矩形，BUG-20261224-017）
    fn eff_bounds(&self) -> (f32, f32, f32, f32) {
        let (bw, bh) = self.bounds;
        let (vw, vh) = self.view;
        let (ox, oy) = self.mon_origin;
        let (sx0, sy0) = (ox + vw * 0.5 + 2.0, oy + vh + 2.0);
        let (sx1, sy1) = (ox + bw - vw * 0.5 - 2.0, oy + bh - 2.0);
        match self.roam_area {
            Some((ax, ay, aw, ah)) => {
                let (x0, x1) = axis_span(ax, ax + aw, sx0, sx1);
                let (y0, y1) = axis_span(ay, ay + ah, sy0, sy1);
                (x0, y0, x1, y1)
            }
            None => {
                let (x0, x1) = axis_span(f32::NEG_INFINITY, f32::INFINITY, sx0, sx1);
                let (y0, y1) = axis_span(f32::NEG_INFINITY, f32::INFINITY, sy0, sy1);
                (x0, y0, x1, y1)
            }
        }
    }
    /// 引擎自主模式取随机散步点用（同 eff_bounds，单一事实来源）
    pub fn roam_rect(&self) -> (f32, f32, f32, f32) {
        self.eff_bounds()
    }

    // ==================== 多显示器（自主跨屏行走） ====================
    // 归属判定以窗口中心物理命中为准（app 侧）；本表供取点/钳制/遥测消费。
    // 单屏（表空）时所有新路径逐点等价旧路径——eff_rect_of(mon_origin+bounds)
    // 无 roam_area 交集 == eff_bounds 的 None 分支。

    /// 注入显示器逻辑矩形表（app 枚举变化时调用；空表=单屏回退）。
    pub fn set_monitors(&mut self, mons: Vec<(f32, f32, f32, f32)>) {
        self.monitors = mons;
    }
    /// 全部显示器逻辑矩形。
    pub fn monitors(&self) -> &[(f32, f32, f32, f32)] {
        &self.monitors
    }
    /// 单屏 eff 矩形（x0,y0,x1,y1；含窗半宽+2 / 窗高+2 边距；**不含 roam_area**——
    /// 跨屏路径永远无视 roam_area，用户设了范围即限定单矩形语义）。
    fn eff_rect_of(&self, mon: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
        let (mx, my, mw, mh) = mon;
        let (vw, vh) = self.view;
        (
            mx + vw * 0.5 + 2.0,
            my + vh + 2.0,
            mx + mw - vw * 0.5 - 2.0,
            my + mh - 2.0,
        )
    }
    /// 引擎用：逐屏 eff 活动矩形。roam_area 有值时返回空（engine 回退
    /// auto_area 单矩形——用户显式限定范围=禁跨屏）。
    pub fn monitors_eff_rects(&self) -> Vec<(f32, f32, f32, f32)> {
        if !self.monitors.is_empty() && self.roam_area.is_none() {
            self.monitors.iter().map(|&m| self.eff_rect_of(m)).collect()
        } else {
            Vec::new()
        }
    }
    /// 点所在的屏下标（原始逻辑矩形包含判定；并列取最小下标；不在任何屏=None）。
    pub fn mon_index_of(&self, x: f32, y: f32) -> Option<usize> {
        self.monitors
            .iter()
            .position(|&(mx, my, mw, mh)| x >= mx && x < mx + mw && y >= my && y < my + mh)
    }
    /// 点到矩形（x0,y0,x1,y1）的距离平方（矩形外按到边界的直角距离）。
    fn dist_sq_to_rect(x: f32, y: f32, r: (f32, f32, f32, f32)) -> f32 {
        let (x0, y0, x1, y1) = r;
        let dx = if x < x0 {
            x0 - x
        } else if x > x1 {
            x - x1
        } else {
            0.0
        };
        let dy = if y < y0 {
            y0 - y
        } else if y > y1 {
            y - y1
        } else {
            0.0
        };
        dx * dx + dy * dy
    }
    /// 无 roam_area 的目标/位移钳制：点在某屏 eff 矩形内 → 原样；否则钳到
    /// 点距 eff 矩形最近的屏内（并列取最小下标）。monitors 空 → 用当前屏
    /// （与旧 eff_bounds 钳制逐点等价——单屏回归安全网）。
    pub fn clamp_to_any_monitor(&self, x: f32, y: f32) -> (f32, f32) {
        let rects: Vec<(f32, f32, f32, f32)> = if self.monitors.is_empty() {
            vec![self.eff_rect_of((
                self.mon_origin.0,
                self.mon_origin.1,
                self.bounds.0,
                self.bounds.1,
            ))]
        } else {
            self.monitors.iter().map(|&m| self.eff_rect_of(m)).collect()
        };
        for &(x0, y0, x1, y1) in &rects {
            if x >= x0 && x <= x1 && y >= y0 && y <= y1 {
                return (x, y);
            }
        }
        let mut best = 0;
        let mut best_d = f32::INFINITY;
        for (i, &r) in rects.iter().enumerate() {
            let d = Self::dist_sq_to_rect(x, y, r);
            if d < best_d {
                best_d = d;
                best = i;
            }
        }
        let (x0, y0, x1, y1) = rects[best];
        // 倒置矩形（屏比窗还窄）：退化取中点（BUG-20261224-017 收编到
        // clamp_span 单一事实来源）
        (clamp_span(x, x0, x1), clamp_span(y, y0, y1))
    }
    /// 拔屏恢复：pos 吸附到最近屏的 eff 矩形内（pos 已在任何屏内=原样，幂等）。
    pub fn clamp_to_nearest_monitor(&mut self) {
        let (x, y) = self.clamp_to_any_monitor(self.pos.0, self.pos.1);
        self.pos = (x, y);
    }
    /// DPI 重定基：pos 乘 old/new 使**中心物理位置（pos·scale）守恒**——
    /// mixed-DPI 跨屏零瞬移的关键（逻辑坐标系在跨 DPI 边界处存在间隙，
    /// 不重定基会让 poll 的命中判定来回翻转、窗口甩跳数秒）。
    /// Drag/Fall 中 no-op（pos 每帧由 win_pos 重导出，重定基会被覆盖）。
    pub fn rebasis(&mut self, old_scale: f64, new_scale: f64) {
        if (old_scale - new_scale).abs() < 1e-6 {
            return;
        }
        if matches!(self.state, PetState::Drag | PetState::Fall) {
            return;
        }
        let k = (old_scale / new_scale) as f32;
        self.pos.0 *= k;
        self.pos.1 *= k;
    }
    /// 走向屏幕绝对位置（逻辑像素）
    pub fn walk_to(&mut self, x: f32, y: f32) {
        if self.state == PetState::Drag || self.state == PetState::Fall {
            return;
        }
        // 睡眠/退场尾巴拒走（与 Drag/Fall 拒绝同款语义）：睡眠中收 walk_to
        // 原「唤醒即走」分支会拖着合盖棺材满屏跑；引擎队列 walk_to 由
        // after_sleep 收场门保证收场完才放行，不受本守卫影响。
        if self.state == PetState::Sleep || self.sleeping_tail() {
            return;
        }
        self.leave_work(); // 走路前先起立收桌
        self.leave_dance(); // 跳舞优雅退场（谢幕→归位）
                            // 未设范围=可跨屏（钳到任一屏，目标在别的屏就真走过去）；
                            // 设了 roam_area=用户显式限定范围（钳进范围∩当前屏，禁跨屏）
        self.target = if self.roam_area.is_none() {
            self.clamp_to_any_monitor(x, y)
        } else {
            let (x0, y0, x1, y1) = self.eff_bounds();
            (x.clamp(x0, x1), y.clamp(y0, y1))
        };
        self.state = PetState::Walk;
    }
    /// 表情：happy / surprised / sleepy
    pub fn play_emote(&mut self, kind: &str, dur_ms: f32) {
        if self.state == PetState::Drag {
            return;
        }
        if self.state == PetState::Sleep {
            self.enter_idle(0.0);
        }
        self.emote = Some((kind.to_string(), 0.0, dur_ms.max(200.0) / 1000.0));
    }
    pub fn set_cursor(&mut self, c: Option<(f32, f32)>) {
        self.cursor = c;
    }
    /// 全屏光标（逻辑坐标），用于全屏视线跟随
    pub fn set_gaze_cursor(&mut self, c: (f32, f32)) {
        self.gaze_cursor = Some(c);
    }
    pub fn set_pos(&mut self, p: (f32, f32)) {
        self.pos = p;
    }
    pub fn bubble(&self) -> Option<&Bubble> {
        self.bubble.as_ref()
    }

    // ---- 引擎效果入口 ----
    pub fn say(&mut self, text: String, dur_ms: f32) {
        if self.state == PetState::Sleep {
            self.enter_idle(0.0); // 说话前先醒
        }
        // 防线：超长文本会把气泡顶成任意高纹理，硬截到 500 字符
        let mut text = text;
        if text.chars().count() > 500 {
            text = text.chars().take(500).collect::<String>() + "…";
        }
        self.bubble = Some(Bubble {
            text,
            t: 0.0,
            dur: dur_ms.max(300.0) / 1000.0,
        });
    }
    pub fn start_jump(&mut self, height: f32, dur_ms: f32) {
        if self.state == PetState::Drag || self.state == PetState::Fall {
            return;
        }
        self.leave_work(); // 坐着跳不了：先起立
        self.leave_dance(); // 舞中起跳：先谢幕归位
        if self.state == PetState::Sleep {
            self.enter_idle(0.0); // 睡梦中被叫跳：先醒
        }
        let h = height.clamp(1.0, 7.0);
        self.state = PetState::Hop;
        self.hop = Some((0.0, h, (dur_ms.max(200.0)) / 1000.0));
    }
    pub fn play_pose(&mut self, name: &str, dur_ms: f32) {
        if self.state == PetState::Sleep {
            self.enter_idle(0.0); // 做动作前先醒
        }
        if name != "work" {
            self.leave_work(); // 其他姿势覆盖时先起立（work 本体走 work_for）
            self.leave_dance(); // 其他姿势覆盖时先谢幕
        }
        if self.state != PetState::Drag {
            self.over = Some((name.to_string(), 0.0, dur_ms.max(100.0) / 1000.0));
        }
    }
    pub fn look(&mut self, x: f32, y: f32, dur_ms: f32) {
        self.look = Some((
            (x.clamp(-1.0, 1.0), y.clamp(-1.0, 1.0)),
            0.0,
            dur_ms.max(100.0) / 1000.0,
        ));
    }
    pub fn apply_move_step(&mut self, dx: f32, dy: f32) {
        // 睡眠/退场尾巴拒位移：睡眠中收 move_by 会拖着合盖棺材横移
        if self.state == PetState::Sleep || self.sleeping_tail() {
            return;
        }
        // 同 walk_to：未设范围可跨屏（防 define 混排 walk_to 别屏 + move_by 被
        // 拽回旧屏）；设了 roam_area 钳进范围
        if self.roam_area.is_none() {
            let (x, y) = self.clamp_to_any_monitor(self.pos.0 + dx, self.pos.1 + dy);
            self.pos = (x, y);
        } else {
            let (x0, y0, x1, y1) = self.eff_bounds();
            self.pos.0 = (self.pos.0 + dx).clamp(x0, x1);
            self.pos.1 = (self.pos.1 + dy).clamp(y0, y1);
        }
    }
    /// 睡觉。kind：Some 编码 = 指定特效（0 站睡/1 躺棺/2 立棺）/ None = 按当前
    /// 皮肤的动作表加权抽选（带 sleep_* 前缀的 SkinAction——僵尸
    /// sleep_stand 2/sleep_coffin 4/sleep_stand_coffin 4，其他皮肤表里只有
    /// sleep_stand，自然不会掷出棺材）。
    pub fn sleep_for(&mut self, dur_ms: f32, kind: Option<u8>) {
        if self.state != PetState::Drag {
            self.work = None; // 睡觉直接收摊（不起立动画，睡姿接管）
            self.dance = None; // 同上：音乐同步靠字段清空，鼓点立刻停
            self.state = PetState::Sleep;
            self.idle_in = dur_ms.max(500.0) / 1000.0;
            self.sleep_kind = kind.unwrap_or_else(|| {
                let total: f32 = self
                    .sleep_actions
                    .iter()
                    .filter(|a| a.tag.starts_with("sleep_"))
                    .map(|a| a.weight as f32)
                    .sum();
                let mut r = self.rnd() * total;
                for a in self.sleep_actions {
                    if !a.tag.starts_with("sleep_") {
                        continue;
                    }
                    let w = a.weight as f32;
                    if r < w {
                        return crate::skins::sleep_fx_of_tag(a.tag);
                    }
                    r -= w;
                }
                0
            });
            self.sc_punched = false;
            self.sleep_clock = 0.0; // 故事钟从头播（睡眠中重入即重启故事线）
            self.zzz();
        }
    }
    pub fn wake(&mut self) {
        if self.state == PetState::Sleep {
            self.bubble = None; // 呼噜气泡是睡姿的一部分：醒着挂 "Z z z…" 不对劲
            self.enter_idle(2.0);
        }
    }
    /// 办公坐姿：转身坐下敲代码，dur_ms 毫秒后自己起立收桌转回正面
    pub fn work_for(&mut self, dur_ms: f32) {
        if self.state == PetState::Drag || self.state == PetState::Fall {
            return;
        }
        if self.state == PetState::Sleep {
            self.enter_idle(0.0);
        }
        self.leave_dance(); // 办公打断跳舞：先谢幕
        self.work = Some((0.0, dur_ms.max(3000.0) / 1000.0));
    }
    /// 是否在办公（含进出动画期间）
    pub fn working(&self) -> bool {
        self.work.is_some()
    }
    /// 打断办公：把会话切到退场（起立→桌撤→转回），正在退场则不动
    pub fn leave_work(&mut self) {
        if let Some((t, dur)) = &mut self.work {
            if *t < *dur {
                *dur = *t;
            }
        }
    }
    /// 跳舞会话：成套编舞 + 合成鼓点（app 每帧按 dance 字段启停音频）。
    /// dur_ms 向下圆整到整乐句（disco 4s / robot 4.8s 一乐句，1..6 乐句），
    /// 保证退场起点是乐句末命中帧——定格谢幕姿势稳定明确。
    pub fn dance_for(&mut self, dur_ms: f32, style: DanceStyle) {
        if self.state == PetState::Drag || self.state == PetState::Fall {
            return;
        }
        if self.state == PetState::Sleep {
            self.enter_idle(0.0);
        }
        if self.state == PetState::Walk {
            self.enter_idle(0.0); // 边走边跳不行：停下起舞
        }
        self.leave_work(); // 与办公互斥：先起立收桌
        let bar = 8.0 * style.beat_len();
        let bars = ((dur_ms.max(1000.0) / 1000.0) / bar)
            .round()
            .clamp(1.0, 6.0);
        match &mut self.dance {
            // 同风格进行中续跳：只改时长不重启（舞步无 snap）；退场中重开从头起
            Some((t, dur, s)) if *s == style && *t < *dur => *dur = (*t).max(bars * bar),
            _ => self.dance = Some((0.0, bars * bar, style)),
        }
        self.over = None; // 舞姿接管全身，姿势覆盖让路
    }
    /// 打断跳舞：切退场（定格谢幕→归位 ~1.7s），正在退场则不动
    pub fn leave_dance(&mut self) {
        if let Some((t, dur, _)) = &mut self.dance {
            if *t < *dur {
                *dur = *t;
            }
        }
    }
    /// 跳舞遥测/音频同步：(进行秒数, 总秒数, 风格)；None=没在跳（含退场完毕）。
    /// 所有打断路径最终都汇聚到本字段变化——app.frame 每帧对比它启停鼓点。
    pub fn dance_info(&self) -> Option<(f32, f32, DanceStyle)> {
        self.dance
    }
    /// 行走倾斜信号（state 遥测用：±0.28=行走方向，−0.07=静息）
    pub fn lean_val(&self) -> f32 {
        self.lean
    }
    /// 睡眠特效遥测：(0=站睡 / 1=棺材, 故事钟秒数)
    pub fn sleep_info(&self) -> (f32, f32) {
        (self.sleep_kind as f32, self.sleep_clock)
    }
    /// 睡眠退场尾巴进行中：已醒（非 Sleep 态）但故事线还在倒放（棺材滑出/
    /// 立棺击穿+散板收场）——期间人物不能开始下一个动作，否则僵尸还在
    /// 棺材里棺材就跑了。engine 的实例推进以本信号门控（app 每帧回填）。
    pub fn sleeping_tail(&self) -> bool {
        self.state != PetState::Sleep && self.sleep_clock > 0.0
    }
    pub fn reset_fx(&mut self) {
        self.over = None;
        self.look = None;
        self.bubble = None;
        self.joint_ovr.clear(); // stop/reset 连关节覆盖一并解除
    }

    fn zzz(&mut self) {
        // 内部呼噜气泡：直接设气泡，不走 say()（say 会唤醒，刚睡着就被自己吵醒）
        self.bubble = Some(Bubble {
            text: "Z z z…".into(),
            t: 0.0,
            dur: 2.0,
        });
    }

    // ---- 交互 ----
    pub fn start_drag(&mut self) {
        self.state = PetState::Drag;
        self.rel_vy = 0.0;
        self.hop = None;
        self.over = None;
        self.work = None; // 被拎走：办公瞬间收摊
        self.dance = None; // 被拎走：跳舞瞬间收摊（鼓点同帧停）
        self.sleep_kind = 0; // 被拎走：棺材瞬收（倒放拖行画面怪异，照办公先例瞬清）
        self.sc_punched = false;
        self.sleep_clock = 0.0;
    }
    pub fn release_stay(&mut self) {
        self.squash_t = 0.12;
        self.enter_idle(1.5);
    }
    pub fn release_fall(&mut self, vy: f32) {
        self.state = PetState::Fall;
        self.vy_win = vy.clamp(-900.0, 300.0).max(0.0);
    }
    pub fn land_fall(&mut self) {
        self.squash_t = 0.18;
        self.enter_idle(1.2);
    }
    fn enter_idle(&mut self, delay: f32) {
        self.state = PetState::Idle;
        self.idle_in = delay;
        self.phase = 0.0;
    }

    /// 矩形内取一个散步坐标（留 margin 边距；BUG-20261224-017：留边后不足
    /// 容纳边距的窄矩形/钉成一点的边退化为矩形中心——原式
    /// `lo+边距+rnd(max(1))` 会取到矩形外，矩形钉在屏幕边时就是屏外）
    fn pick_in(&mut self, lo: f32, hi: f32, margin: f32) -> f32 {
        let inner = hi - lo - margin * 2.0;
        if inner > 0.0 {
            lo + margin + self.rnd_range(inner)
        } else {
            (lo + hi) * 0.5
        }
    }

    fn pick_target(&mut self) {
        // 多屏且未限定范围：等权随机选屏（含当前屏）再屏内取点——面积加权会让
        // 小屏形同虚设，等权让"每块屏约 1/n 的散步"可预期。
        if self.monitors.len() > 1 && self.roam_area.is_none() {
            let n = self.monitors.len();
            let i = (self.rnd() * n as f32) as usize % n;
            let (x0, y0, x1, y1) = self.eff_rect_of(self.monitors[i]);
            if x1 > x0 && y1 > y0 {
                let x = self.pick_in(x0, x1, 4.0);
                let y = self.pick_in(y0, y1, 8.0);
                self.target = (x, y);
            } // 倒置矩形（屏比窗还小）：保持原 target，下轮再掷
            return;
        }
        let (x0, y0, x1, y1) = self.eff_bounds();
        let x = self.pick_in(x0, x1, 4.0);
        let y = self.pick_in(y0, y1, 8.0);
        self.target = (x, y);
    }

    pub fn update(&mut self, real_dt: f32) {
        let dt = real_dt.min(0.06); // 动画环境时间（受速度倍率影响；物理/缓动积分的防跳变帽）
        let dtr = real_dt.min(0.5); // 计时器时间（真实时间；软帽只防极端卡顿——
                                    // 窗口被 DWM 节流到 ~9fps 时 0.06 硬帽会让气泡/姿势/
                                    // 引擎时间线全体虚胖 2 倍，实测 1500ms 气泡活了 2.83s）
        self.t += dt * self.anim_speed;

        // ---- set_joint 覆盖寿命（墙钟衰减；最后 0.3s 权重自动归零=回弹） ----
        for e in &mut self.joint_ovr {
            e.2 -= dtr;
        }
        self.joint_ovr.retain(|(_, _, left)| *left > 0.0);

        // ---- 气泡 ----
        if let Some(b) = &mut self.bubble {
            b.t += dtr;
            if b.t >= b.dur {
                self.bubble = None;
            }
        }
        // ---- 姿势覆盖 ----
        if let Some((_, prog, dur)) = &mut self.over {
            *prog += dtr / *dur;
            if *prog >= 1.0 {
                self.over = None;
            }
        }
        // ---- 表情覆盖 ----
        if let Some((_, prog, dur)) = &mut self.emote {
            *prog += dtr / *dur;
            if *prog >= 1.0 {
                self.emote = None;
            }
        }
        // ---- 视线覆盖 ----
        if let Some((_, t, dur)) = &mut self.look {
            *t += dtr / *dur;
            if *t >= 1.0 {
                self.look = None;
            }
        }
        // ---- 办公坐姿：结束后保留 ~1.7s 播起立收桌退场动画 ----
        if let Some((t, dur)) = &mut self.work {
            *t += dtr;
            if *t - *dur > 1.7 {
                self.work = None;
            }
        }
        // ---- 跳舞：进行→退场 ~1.7s（谢幕定格→归位）→清空 ----
        if let Some((t, dur, _)) = &mut self.dance {
            *t += dtr;
            if *t < *dur {
                // 舞中刷新空闲倒数：自主模式不在乐句中间打断（随机散步会毁掉节拍）
                self.idle_in = (*dur - *t) + 5.0;
            }
            if *t - *dur > 1.7 {
                self.dance = None;
            }
        }
        // ---- 跳跃 ----
        if let Some((prog, _, dur)) = &mut self.hop {
            *prog += dtr / *dur;
            if *prog >= 1.0 {
                self.hop = None;
                if self.state == PetState::Hop {
                    self.squash_t = 0.18;
                    self.enter_idle(1.5);
                }
            }
        }

        let sleeping = self.state == PetState::Sleep;
        if self.state == PetState::Sleep {
            self.sit = lerp(self.sit, 1.0, 6.0, dt);
            if self.sleep_kind > 0 {
                // 特效故事钟（墙钟防节流虚胖，照 work/dance）；封顶值查
                // SLEEP_FX 注册表（立棺钉在 SC_ALL——击穿段只在唤醒后正放）
                if let Some(def) = crate::model::sleep_fx_def(self.sleep_kind) {
                    self.sleep_clock += dtr;
                    if let Some(cap) = def.clock_cap {
                        self.sleep_clock = self.sleep_clock.min(cap);
                    }
                }
            }
            // 周期性冒 Zzz
            self.z_in -= dt;
            if self.z_in <= 0.0 {
                self.zzz();
                self.z_in = 3.5 + self.rnd_range(2.0);
            }
            // 内建打盹按时自醒：sleep_for 把时长写进 idle_in，Sleep 分支递减
            // 到 0 即 wake——否则自主掷骰打盹（无引擎步骤钟）名义 5~10s 实际
            // 永不自醒，长睡眠把躺棺收场时长同步放大。引擎命令 sleep 的唤醒
            // 走引擎侧 after_sleep 门（先到者胜，wake 幂等——两钟不打架）。
            self.idle_in -= dt;
            if self.idle_in <= 0.0 {
                self.wake();
            }
        } else {
            self.sit = lerp(self.sit, 0.0, 8.0, dt);
            self.z_in = 0.0;
            // 棺材退场：唤醒/打断后故事线倒放（节奏查 SLEEP_FX 注册表：
            // 躺棺 ~1.8s 收场——僵尸立起、盖滑开、棺材滑出；立棺先正放
            // 击穿+盖板自飞走再倒放散板），归零清特效。站睡特效 clock 恒
            // 0 不进此分支。
            if self.sleep_clock > 0.0 {
                match crate::model::sleep_fx_def(self.sleep_kind) {
                    Some(def) => {
                        let mut punching = false;
                        if let Some((from, end, back)) = def.punch {
                            if !self.sc_punched && self.sleep_clock >= from {
                                // 立棺完整入睡后唤醒：正放击穿段（盖板不动、
                                // 双手打穿出洞）+ 盖板自行飞走段，放完跳回
                                // 倒放起点（五板围好、手未放下——与击穿末态
                                // 逐位一致）开始倒放散板
                                punching = true;
                                self.sleep_clock += dtr;
                                if self.sleep_clock >= end {
                                    self.sc_punched = true;
                                    self.sleep_clock = back;
                                }
                            }
                        }
                        if !punching {
                            self.sleep_clock = (self.sleep_clock - dtr * def.rewind_rate).max(0.0);
                            if self.sleep_clock == 0.0 {
                                self.sleep_kind = 0;
                            }
                        }
                    }
                    None => {
                        // 未知特效（不该发生）：直接清干净回站睡
                        self.sleep_clock = 0.0;
                        self.sleep_kind = 0;
                    }
                }
            }
        }

        // ---- 变形状态机：Sleep→卡车 / Walk→walk_alt（皮肤注入：夜刀跑车，其余战斗机） / 其余→机器人 ----
        // 变形中不接受新目标（0.8s 内完成当前变形再处理下一个）；
        // 墙钟 dtr 驱动——变形动画同样不能受 DWM 节流虚胖影响。
        // （立棺击穿"头脸穿盖"另有真凶：唤醒后 gaze 追鼠标把帽檐转出盖板
        // 前脸——已在 model jiangshi_cover fx2 分支钉直头部，与此处无关：
        // build_jiangshi 根本不读 morph。）
        let alt_target = match self.state {
            PetState::Sleep => AltShape::Truck,
            PetState::Walk => self.walk_alt,
            _ => AltShape::Robot,
        };
        if self.morph >= 1.0 {
            if self.alt_b != alt_target {
                self.alt_a = self.alt_b;
                self.alt_b = alt_target;
                self.morph = 0.0;
            }
        } else {
            self.morph = (self.morph + dtr / MORPH_DUR).min(1.0);
        }

        // ---- 状态推进 ----
        if self.state == PetState::Walk {
            let dx = self.target.0 - self.pos.0;
            let dy = self.target.1 - self.pos.1;
            let dist = dx.hypot(dy).max(1e-3);
            let step = (WALK_SPEED * dt * self.anim_speed).min(dist);
            self.pos.0 += dx / dist * step;
            self.pos.1 += dy / dist * step;
            self.phase += dt * self.anim_speed * 9.0;
            if dist <= 6.0 {
                let d = 2.0 + self.rnd_range(4.0);
                self.enter_idle(d);
            }
        }
        if self.state == PetState::Fall {
            // 由 app 驱动窗口位移；这里只管落地前的姿势
        }
        if self.state == PetState::Idle && self.auto && !self.sleeping_tail() {
            self.idle_in -= dt;
            if self.idle_in <= 0.0 {
                let r = self.rnd();
                if r < 0.62 {
                    self.pick_target();
                    self.state = PetState::Walk;
                } else if r < 0.82 {
                    let d = (5.0 + self.rnd_range(5.0)) * 1000.0;
                    self.sleep_for(d, None); // 自主打盹同样掷骰（80% 睡棺材）
                } else {
                    let d = 2.5 + self.rnd_range(3.0);
                    self.enter_idle(d);
                }
            }
        }

        // ---- 拖拽：摆动与抛速 ----
        if self.state == PetState::Drag {
            let (vx, vy) = match (self.cursor, self.prev_cursor) {
                (Some(c), Some(p)) => ((c.0 - p.0) / dt.max(1e-3), (c.1 - p.1) / dt.max(1e-3)),
                _ => (0.0, self.rel_vy),
            };
            self.drag_vx = lerp(self.drag_vx, vx, 8.0, dt);
            // 身体随移动速度反向摆（拎着晃的钟摆感）
            self.sway = lerp(
                self.sway,
                (-self.drag_vx * 0.0006).clamp(-0.45, 0.45),
                10.0,
                dt,
            );
            self.rel_vy = vy;
        } else {
            self.drag_vx = lerp(self.drag_vx, 0.0, 8.0, dt);
            self.sway = lerp(self.sway, 0.0, 8.0, dt);
        }

        // ---- 眨眼 ----
        if !sleeping && self.state != PetState::Drag {
            self.blink_in -= dt;
            if self.blink_in <= 0.0 {
                self.blink_t = 0.13;
                self.blink_in = 2.2 + self.rnd_range(3.2);
            }
        }
        if self.blink_t > 0.0 {
            self.blink_t -= dt;
        }

        // ---- 眼睛瞪大（被拎着） ----
        self.eyes_wide = lerp(
            self.eyes_wide,
            if self.state == PetState::Drag {
                1.0
            } else {
                0.0
            },
            10.0,
            dt,
        );

        // ---- 身体倾斜示意行走方向 ----
        self.lean_t = match self.state {
            PetState::Walk => {
                let dx = self.target.0 - self.pos.0;
                if dx > 2.0 {
                    0.28
                } else if dx < -2.0 {
                    -0.28
                } else {
                    -0.07
                }
            }
            PetState::Drag => 0.0,
            _ => -0.07,
        };
        self.lean = lerp(self.lean, self.lean_t, 6.0, dt);

        // ---- 载具朝向：向左走时卡车/战斗机掉头（PI），否则回正 ----
        // |lean|>0.15 才算真在行走（idle 静息 lean=-0.07 不触发）；lerp 平滑，
        // 到站减速跨过阈值时自然转过半圈而不是瞬间跳变。
        let veh_t = if self.lean < -0.15 {
            std::f32::consts::PI
        } else {
            0.0
        };
        self.veh_yaw = lerp(self.veh_yaw, veh_t, 6.0, dt);

        // ---- 落地/压缩恢复 ----
        if self.squash_t > 0.0 {
            self.squash_t -= dt;
        }

        self.prev_cursor = self.cursor;
    }
}

/// 变量边界安全钳（BUG-20261224-017）：区间倒置（lo>hi）时 f32::clamp 的
/// min>max 断言会 panic（UI 线程=整个桌宠进程），退化取中点——原
/// clamp_to_any_monitor 内联防线的单一事实来源。
fn clamp_span(v: f32, lo: f32, hi: f32) -> f32 {
    if lo <= hi {
        v.clamp(lo, hi)
    } else {
        (lo + hi) * 0.5
    }
}

/// 轴区间求交（BUG-20261224-017）：roam 轴区间 [r_lo, r_hi] ∩ 屏幕轴区间
/// [s_lo, s_hi]。总函数：屏幕侧倒置（屏比窗窄）退化取中点；roam 侧 NaN
/// 端点=该侧不约束、负尺寸按 swap 归一；不相交钉在离 roam 最近的屏幕边上
/// （不放养全屏=静默解除限定，也不许落屏外点）。
fn axis_span(r_lo: f32, r_hi: f32, s_lo: f32, s_hi: f32) -> (f32, f32) {
    let (s_lo, s_hi) = if s_lo <= s_hi {
        (s_lo, s_hi)
    } else {
        let m = (s_lo + s_hi) * 0.5;
        (m, m)
    };
    let r_lo = if r_lo.is_nan() {
        f32::NEG_INFINITY
    } else {
        r_lo
    };
    let r_hi = if r_hi.is_nan() { f32::INFINITY } else { r_hi };
    let (r_lo, r_hi) = if r_lo <= r_hi {
        (r_lo, r_hi)
    } else {
        (r_hi, r_lo)
    };
    let lo = r_lo.max(s_lo);
    let hi = r_hi.min(s_hi);
    if lo <= hi {
        (lo, hi)
    } else if r_lo > s_hi {
        (s_hi, s_hi)
    } else {
        (s_lo, s_lo)
    }
}

#[cfg(test)]
mod tests;
