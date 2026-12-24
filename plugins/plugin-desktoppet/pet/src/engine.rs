//! AI 操作引擎：动作注册表 + JSON 协议 + 时间线执行器。
//! 三个通道共用同一个入口 [`Engine::handle_json`]：
//! ① 控制台 TCP ② DLL FFI ③（未来）任意 AI Agent。
//!
//! 协议（每行一个 JSON 对象，字段 `action` 指定动作名）：
//! - 元命令：list / state / stop / define / undefine / config_get / config_set / quit
//! - 自主：  auto_start / auto_stop（LLM 放养/召回：开启后桌宠自己散步做动作，
//!           关闭立即停下不等当前动作结束）
//! - 原语：  say / jump / pose / look / set_color / move_by / wait / run / reset / speed
//!           / sleep / wake / idle
//!   （其中**顶层 say 立即生效、不进时间线**；组合动作里的 Step::Say 仍按时间线排队）
//! - 组合：  define 注册的动作（步骤序列），运行时可用 define 教桌宠新行为
//!
//! 返回值也是 JSON：{"ok":true, ...} 或 {"ok":false,"err":"..."}

use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};

fn d9() -> f32 {
    9.0
}
fn d600() -> f32 {
    600.0
}
fn d2000() -> f32 {
    2000.0
}
fn d1500() -> f32 {
    1500.0
}
fn d1000() -> f32 {
    1000.0
}
fn d500() -> f32 {
    500.0
}

/// 组合动作的一个步骤。原语命令与步骤同构（tag 都是 "action"）。
#[derive(Clone, Debug, serde::Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Step {
    Say {
        text: String,
        #[serde(default = "d2000")]
        dur_ms: f32,
    },
    Jump {
        #[serde(default = "d9")]
        height: f32,
        #[serde(default = "d600")]
        dur_ms: f32,
    },
    Pose {
        name: String,
        #[serde(default = "d1500")]
        dur_ms: f32,
        /// 仅 dance 消费：disco（全皮肤周末狂热）/ robot（机械舞，擎天更配）
        #[serde(default, skip_serializing_if = "Option::is_none")]
        style: Option<String>,
    },
    Look {
        x: f32,
        y: f32,
        #[serde(default = "d1000")]
        dur_ms: f32,
    },
    SetColor {
        part: String,
        hex: String,
    },
    MoveBy {
        dx: f32,
        dy: f32,
        #[serde(default = "d600")]
        dur_ms: f32,
    },
    Wait {
        #[serde(default = "d500")]
        dur_ms: f32,
    },
    Sleep {
        #[serde(default = "d3000")]
        dur_ms: f32,
        #[serde(default)]
        style: Option<String>,
    },
    Wake,
    Idle,
    Console,
    WalkTo {
        x: f32,
        y: f32,
    },
    Emote {
        kind: String,
        #[serde(default = "d1500")]
        dur_ms: f32,
    },
    Run {
        name: String,
    },
    Reset,
    Speed {
        v: f32,
    },
    /// 关节级覆盖（E4）：joint=JOINT_NAMES 之一，deg 与模型内部角度同向，
    /// dur_ms 含最后 0.3s 回弹窗。引擎侧校验关节名后转 id 下发。
    SetJoint {
        joint: String,
        deg: f32,
        #[serde(default = "d1500")]
        dur_ms: f32,
    },
}

fn d3000() -> f32 {
    3000.0
}

/// 顶层命令（元命令 + 原语）。
#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Cmd {
    List,
    State,
    Stop,
    AutoStart,
    AutoStop,
    Quit,
    Define {
        name: String,
        #[serde(default)]
        desc: String,
        steps: Vec<Step>,
        #[serde(default)]
        looped: bool,
    },
    Undefine {
        name: String,
    },
    ConfigGet {
        key: String,
    },
    ConfigSet {
        key: String,
        value: Value,
    },
    Say {
        text: String,
        #[serde(default = "d2000")]
        dur_ms: f32,
    },
    Jump {
        #[serde(default = "d9")]
        height: f32,
        #[serde(default = "d600")]
        dur_ms: f32,
    },
    Pose {
        name: String,
        #[serde(default = "d1500")]
        dur_ms: f32,
        #[serde(default)]
        style: Option<String>,
    },
    Look {
        x: f32,
        y: f32,
        #[serde(default = "d1000")]
        dur_ms: f32,
    },
    SetColor {
        part: String,
        hex: String,
    },
    MoveBy {
        dx: f32,
        dy: f32,
        #[serde(default = "d600")]
        dur_ms: f32,
    },
    Wait {
        #[serde(default = "d500")]
        dur_ms: f32,
    },
    Sleep {
        #[serde(default = "d3000")]
        dur_ms: f32,
        #[serde(default)]
        style: Option<String>,
    },
    Wake,
    Idle,
    Console,
    WalkTo {
        x: f32,
        y: f32,
    },
    Emote {
        kind: String,
        #[serde(default = "d1500")]
        dur_ms: f32,
    },
    Run {
        name: String,
    },
    Reset,
    Speed {
        v: f32,
    },
    SetJoint {
        joint: String,
        deg: f32,
        #[serde(default = "d1500")]
        dur_ms: f32,
    },
}

/// 保留命令名判定（BUG-20261224-008）：`define` 的动作名不许与任何顶层
/// [`Cmd`] 变体重名——否则组合动作分发会抢先吞掉同名命令（`{"action":"state"}`
/// 变 `{"ok":true,"queued":N}`，quit/stop 被劫持、监督探针误判宠物已死触发
/// 重拉风暴），且影子随 actions.json 持久化、每次启动被 import 回来。
///
/// 构造上是「超集探测」：把一个带全所有变体必填字段的探测 JSON 按 `Cmd`
/// 反序列化，能解析即为保留名。serde 默认忽略未知字段，所以一个全字段
/// 探测覆盖全部变体（10 个元命令 + 17 个原语）。未来给 `Cmd` 加变体时，
/// 新必填字段必须同步补进探测——`engine::tests::define_reserved_name_tests`
/// 里的词表测试会红出来。
fn is_command_name(name: &str) -> bool {
    let probe = json!({
        "action": name,
        // 元命令字段：define(name/steps) undefine(name) config_get(key)
        // config_set(key/value) pose/run(name)
        "name": "x", "steps": [], "key": "k", "value": 0,
        // 原语必填字段：say(text) look/walk_to(x/y) set_color(part/hex)
        // move_by(dx/dy) emote(kind) set_joint(joint/deg) speed(v)
        "text": "x", "x": 0, "y": 0, "part": "p", "hex": "#000000",
        "dx": 0, "dy": 0, "kind": "happy", "joint": "head_yaw", "deg": 0, "v": 1,
    });
    serde_json::from_value::<Cmd>(probe).is_ok()
}

/// 引擎产出的效果，由 app 层逐帧应用。
#[derive(Clone, Debug)]
pub enum Effect {
    Say {
        text: String,
        dur_ms: f32,
    },
    Jump {
        height: f32,
        dur_ms: f32,
    },
    Pose {
        name: String,
        dur_ms: f32,
        style: Option<String>,
    },
    Look {
        x: f32,
        y: f32,
        dur_ms: f32,
    },
    SetColor {
        part: String,
        hex: String,
    },
    /// 本帧应发生的位移（逻辑像素）。
    MoveStep {
        dx: f32,
        dy: f32,
    },
    Sleep {
        dur_ms: f32,
        style: Option<String>,
    },
    Wake,
    Idle,
    /// 走向屏幕绝对位置。
    WalkTo {
        x: f32,
        y: f32,
    },
    /// 表情：happy / surprised / sleepy。
    Emote {
        kind: String,
        dur_ms: f32,
    },
    /// 弹出控制台窗口。
    Console,
    Reset,
    Speed {
        v: f32,
    },
    Quit,
    /// 关节级覆盖（已校验：id 是 JOINT_NAMES 下标，rad = deg 转弧度）
    SetJoint {
        id: u8,
        rad: f32,
        dur_ms: f32,
    },
}

/// 注册表条目。
pub enum Entry {
    Primitive {
        desc: &'static str,
    },
    Composite {
        desc: String,
        steps: Vec<Step>,
        looped: bool,
    },
}

/// 展开执行中的一个实例（组合动作的一次运行）。
struct Instance {
    name: String,
    steps: Vec<Step>,
    cursor: usize,
    looped: bool,
    entering: bool,
    move_left: Option<(f32, f32, f32, f32)>,
    /// Sleep 步骤睡满后的"唤醒收场门"：须等 anim 真醒+退场倒放收毕
    /// （棺材滑出/立棺散板）才推进到下一步——僵尸还在棺材里时，
    /// 后续指令（含组合动作内与队列中的下一个）一律等待。
    after_sleep: bool,
}

/// config_set 钩子裁决（BUG-20261224-006：值类型不合法必须诚实拒绝，
/// 不许静默取缺省值 = 假成功）
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSetVerdict {
    /// 已应用
    Applied,
    /// 键未识别
    UnknownKey,
    /// 键认识但值类型/格式不合法（未应用）
    BadValue(&'static str),
}

/// config_set 钩子类型
pub type ConfigSetFn = Box<dyn Fn(&str, &Value) -> ConfigSetVerdict + Send>;

/// app 注入的钩子：配置类命令的同步回调。
pub struct EngineHooks {
    pub config_get: Box<dyn Fn(&str) -> Value + Send>,
    /// 裁决 Applied / UnknownKey / BadValue（config_set 按裁决回 ok，Agent 可见）
    pub config_set: ConfigSetFn,
    pub quit: Box<dyn Fn() + Send>,
    pub show_console: Box<dyn Fn() + Send>,
    /// 自主模式开关（引擎不直接碰 Shared，经 app 落账后由 frame 每帧同步回来）
    pub set_autonomy: Box<dyn Fn(bool) + Send>,
    /// 动作事件推送（phase: "start"/"done"，name 为组合动作名）——app 接到
    /// server 的 TCP 广播，Agent 可订阅事件而不是轮询 queue
    pub action_event: Box<dyn Fn(&str, &str) + Send>,
}

impl Default for EngineHooks {
    fn default() -> Self {
        Self {
            config_get: Box::new(|_| json!(null)),
            config_set: Box::new(|_, _| ConfigSetVerdict::Applied),
            quit: Box::new(|| {}),
            show_console: Box::new(|| {}),
            set_autonomy: Box::new(|_| {}),
            action_event: Box::new(|_, _| {}),
        }
    }
}

pub struct Engine {
    registry: BTreeMap<String, Entry>,
    queue: VecDeque<Instance>,
    stack: Vec<Instance>,
    wait_left: f32,
    /// 顶层 say 的插队效果：下帧 update 开头立即生效（说话不等动作时间线，
    /// 否则排在长动作/循环动作后面会被饿死，AI 看着 ok 却永远等不到气泡）
    pending_effects: Vec<Effect>,
    /// app 每帧刷新进来，供 state 命令读取。
    pub state_snapshot: Value,
    /// app 每帧回填：anim 是否在睡眠定格（Sleep 态不自动醒，睡满≠完成）
    pub anim_sleeping: bool,
    /// app 每帧回填：睡眠退场倒放进行中（棺材滑出/立棺散板收场）
    pub tail_busy: bool,
    /// 唤醒收场门控期防重复发 Wake（anim.wake 幂等，但效果流要干净）
    wake_sent: bool,
    pub hooks: EngineHooks,

    // ---- 自主模式（LLM 放养：空闲时自己找事做） ----
    /// 开关本体存 Shared，app 每帧同步进来；靠 auto_prev 检测跳变
    pub autonomy: bool,
    auto_prev: bool,
    /// 距下一个自主行为的休息时间（秒）
    auto_cool: f32,
    /// 外部持续态占用（行走/被拖拽等时间线看不见的状态），app 每帧同步
    pub auto_ext_busy: bool,
    /// 落地点允许的活动矩形（逻辑像素 x0,y0,x1,y1），app 每帧从 anim 同步
    pub auto_area: (f32, f32, f32, f32),
    /// 各屏 eff 矩形（x0,y0,x1,y1，全局逻辑系）——非空（>1 屏）时自主散步等权选屏
    /// 跨屏走；空=单屏/roam_area 限定范围，退化为 auto_area。app 每帧从
    /// anim.monitors_eff_rects 同步
    pub auto_mons: Vec<(f32, f32, f32, f32)>,
    /// 自定义动作注册表已变（define/undefine）——app 帧轮询见脏即落盘
    pub defines_dirty: bool,
    /// 内置动作名单（含原语与内置组合）：持久化导出时跳过——内置动作升级后
    /// 不可被用户文件里的旧版本覆盖回退
    builtins: Vec<String>,
    /// 最近一次命令错误（Agent 轮询 state 可见；下一条错误覆盖）
    pub last_error: Option<String>,
    /// 已广播过 start、尚未广播 done 的动作名（None=空闲）——事件推送去重
    reported_action: Option<String>,
    rng: u32,
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    pub fn new() -> Self {
        let mut registry: BTreeMap<String, Entry> = BTreeMap::new();
        let prim = |desc| Entry::Primitive { desc };
        registry.insert(
            "say".into(),
            prim("头顶冒字，立即显示（不排队，不打断动作）。参数: text, dur_ms"),
        );
        registry.insert("jump".into(), prim("跳一下。参数: height(单位), dur_ms"));
        registry.insert(
            "pose".into(),
            prim("姿势预设 wave/nod/shake/spin/wiggle/sword(擎天专属圆弧斩)/work(办公坐姿;僵小宝皮肤=左右巡逻跳+说巡逻中)/dance(成套编舞+鼓点，style=disco|robot|jiangshi，缺省：僵小宝皮肤=jiangshi 绕篝火、其他=disco，dur 建议为 4s 的倍数)。参数: name, dur_ms, style"),
        );
        registry.insert(
            "look".into(),
            prim("看向方向。参数: x, y (各 -1..1), dur_ms"),
        );
        registry.insert(
            "set_color".into(),
            prim("改部件颜色。参数: part(skin/hair/shirt/pants/shoes), hex"),
        );
        registry.insert("move_by".into(), prim("平滑移动。参数: dx, dy, dur_ms"));
        registry.insert("wait".into(), prim("等待。参数: dur_ms"));
        registry.insert("sleep".into(), prim("睡觉。参数: dur_ms, style(可选 stand=站睡/coffin=棺材入殓/stand_coffin=立棺[均仅僵小宝], 缺省=掷骰 40%躺棺/40%立棺/20%站睡)"));
        registry.insert("wake".into(), prim("醒来"));
        registry.insert("idle".into(), prim("回待机"));
        registry.insert("console".into(), prim("弹出控制台窗口"));
        registry.insert(
            "walk_to".into(),
            prim("走向屏幕绝对位置。参数: x, y（逻辑像素）"),
        );
        registry.insert(
            "emote".into(),
            prim("表情：happy/surprised/sleepy。参数: kind, dur_ms"),
        );
        registry.insert("run".into(), prim("调用另一个动作。参数: name"));
        registry.insert("reset".into(), prim("清空临时效果"));
        registry.insert("speed".into(), prim("动画速度倍率。参数: v"));
        registry.insert(
            "set_joint".into(),
            prim("关节级覆盖：直接掰某个关节到指定角度并保持，dur_ms 含最后 0.3 秒回弹窗（自动滑回默认姿态）。joint=head_yaw/head_pitch/head_roll/arm_roll_l/arm_roll_r/arm_pitch_l/arm_pitch_r/leg_pitch_l/leg_pitch_r/leg_roll_l/leg_roll_r/knee_l/knee_r；deg 与模型内部角度同向（head_pitch 正=低头，arm_pitch 负=前抬）。参数: joint, deg, dur_ms"),
        );
        registry.insert(
            "auto_start".into(),
            prim("开启自主模式：桌宠自己散步/做动作/打盹。LLM 仍可随时 say 插话或排队动作（自主会让路）"),
        );
        registry.insert(
            "auto_stop".into(),
            prim("关闭自主模式并立即停下（打断当前动作，不等它结束）"),
        );

        // 内置组合动作（与 define 注册的完全同构，可被 undefine）
        let comp = |desc: &str, steps: Vec<Step>| Entry::Composite {
            desc: desc.into(),
            steps,
            looped: false,
        };
        registry.insert(
            "wave".into(),
            comp(
                "挥手打招呼",
                vec![
                    Step::Pose {
                        name: "wave".into(),
                        dur_ms: 1800.0,
                        style: None,
                    },
                    Step::Say {
                        text: "你好呀~".into(),
                        dur_ms: 1200.0,
                    },
                ],
            ),
        );
        registry.insert(
            "nod".into(),
            comp(
                "点头",
                vec![Step::Pose {
                    name: "nod".into(),
                    dur_ms: 1000.0,
                    style: None,
                }],
            ),
        );
        registry.insert(
            "shake".into(),
            comp(
                "摇头",
                vec![Step::Pose {
                    name: "shake".into(),
                    dur_ms: 1200.0,
                    style: None,
                }],
            ),
        );
        registry.insert(
            "spin".into(),
            comp(
                "转一圈",
                vec![Step::Pose {
                    name: "spin".into(),
                    dur_ms: 900.0,
                    style: None,
                }],
            ),
        );
        registry.insert(
            "dance".into(),
            comp(
                "跳一段舞（成套编舞+合成鼓点，2 乐句 8 秒）",
                vec![
                    Step::Pose {
                        name: "dance".into(),
                        dur_ms: 8000.0,
                        style: None,
                    },
                    Step::Say {
                        text: "我会跳舞！".into(),
                        dur_ms: 1000.0,
                    },
                ],
            ),
        );

        let builtins: Vec<String> = registry.keys().cloned().collect();
        Self {
            builtins,
            registry,
            queue: VecDeque::new(),
            stack: Vec::new(),
            wait_left: 0.0,
            pending_effects: Vec::new(),
            state_snapshot: Value::Null,
            anim_sleeping: false,
            tail_busy: false,
            wake_sent: false,
            hooks: EngineHooks::default(),
            autonomy: false,
            defines_dirty: false,
            last_error: None,
            reported_action: None,
            auto_prev: false,
            auto_cool: 1.0,
            auto_ext_busy: false,
            auto_area: (0.0, 0.0, 100.0, 100.0),
            auto_mons: Vec::new(),
            // LCG 与 anim 同族；用墙钟播种（每次启动行为序列不同）
            rng: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos() ^ (d.as_secs() as u32))
                .unwrap_or(0x9e37_79b9)
                | 1,
        }
    }

    /// 导出全部自定义动作（持久化用）。内置动作（含内置组合）不入文件——
    /// 否则引擎升级内置动作后会被旧文件覆盖回退。
    pub fn export_defines(&self) -> Value {
        let items: Vec<Value> = self
            .registry
            .iter()
            .filter(|(name, _)| !self.builtins.contains(name))
            .filter_map(|(name, e)| match e {
                Entry::Composite {
                    desc,
                    steps,
                    looped,
                } => Some(json!({
                    "name": name,
                    "desc": desc,
                    "looped": looped,
                    "steps": steps,
                })),
                Entry::Primitive { .. } => None,
            })
            .collect();
        json!({"defines": items})
    }

    /// 启动时导入持久化的自定义动作（绕过 handle_json 的应答路径，直写注册表）。
    /// 单条坏数据跳过，不影响其余。
    pub fn import_defines(&mut self, v: &Value) {
        let Some(items) = v.get("defines").and_then(|d| d.as_array()) else {
            return;
        };
        for item in items {
            let body = json!({
                "action": "define",
                "name": item.get("name").cloned().unwrap_or(Value::Null),
                "desc": item.get("desc").cloned().unwrap_or(json!("")),
                "looped": item.get("looped").cloned().unwrap_or(json!(false)),
                "steps": item.get("steps").cloned().unwrap_or(Value::Null),
            });
            // 数值域防线同 handle_json（BUG-20261224-017）：落盘坏数据
            // （越界数）整条跳过，不进注册表
            if out_of_range_number(&body, "").is_some() {
                continue;
            }
            let parsed = serde_json::from_value::<Cmd>(body);
            if let Ok(Cmd::Define {
                name,
                desc,
                steps,
                looped,
            }) = parsed
            {
                if steps.is_empty()
                    || is_command_name(&name)
                    || self.builtins.iter().any(|b| b == &name)
                    || matches!(self.registry.get(&name), Some(Entry::Primitive { .. }))
                {
                    continue;
                }
                self.registry.insert(
                    name,
                    Entry::Composite {
                        desc: if desc.is_empty() {
                            "自定义动作".into()
                        } else {
                            desc
                        },
                        steps,
                        looped,
                    },
                );
            }
        }
        self.defines_dirty = false; // 导入不视为变更，避免启动即回写
    }

    /// 协议入口：解析并执行一条 JSON 命令，返回 JSON 响应文本。
    pub fn handle_json(&mut self, line: &str) -> String {
        let resp: Value = match serde_json::from_str::<Value>(line) {
            Ok(mut v) => {
                // 数值域防线（BUG-20261224-017）：JSON 数 1e39 经 serde
                // f64→f32 落成 inf，MoveBy 等步骤的变量边界 clamp 下一帧对
                // NaN 钳制（f32::clamp 断言 panic 炸宿主线程）。协议入口
                // 统一拒收不可表示为有限 f32 的数，错误指认字段路径。
                if let Some(path) = out_of_range_number(&v, "") {
                    json!({"ok": false, "err": format!("命令解析失败: 数值超出可表示范围（f32）: {path}")})
                } else {
                    rewrite_composite_refs(&mut v, self);
                    let name = v.get("action").and_then(|a| a.as_str()).map(str::to_string);
                    let is_composite = name
                        .as_deref()
                        .and_then(|n| self.registry.get(n))
                        .map_or(false, |e| matches!(e, Entry::Composite { .. }));
                    if let (Some(n), true) = (name, is_composite) {
                        match self.make_composite_instance(&n) {
                            Some(inst) => {
                                // 组合动作分发与 enqueue 同一上限（否则千步组合可绕过 64 防线）
                                if self.busy_count() >= 64 {
                                    return json!({"ok": false, "err": "动作队列已满(64)，请先 stop 或等待当前动作结束"}).to_string();
                                }
                                self.queue.push_back(inst);
                                json!({"ok": true, "queued": self.busy_count()})
                            }
                            None => json!({"ok": false, "err": "无法启动动作"}),
                        }
                    } else {
                        match serde_json::from_value::<Cmd>(v) {
                            Ok(cmd) => self.dispatch(cmd),
                            Err(e) => json!({"ok": false, "err": format!("命令解析失败: {e}")}),
                        }
                    }
                }
            }
            Err(e) => json!({"ok": false, "err": format!("JSON 解析失败: {e}")}),
        };
        // 错误反馈：最近一次错误进 state（Agent 轮询可见），不自动清除
        if resp.get("ok") == Some(&Value::Bool(false)) {
            if let Some(e) = resp.get("err").and_then(|e| e.as_str()) {
                self.last_error = Some(e.to_string());
            }
        }
        resp.to_string()
    }

    fn dispatch(&mut self, cmd: Cmd) -> Value {
        match cmd {
            Cmd::List => {
                let actions: Vec<Value> = self
                    .registry
                    .iter()
                    .map(|(name, e)| match e {
                        Entry::Primitive { desc } => {
                            json!({"name": name, "kind": "primitive", "desc": desc})
                        }
                        Entry::Composite {
                            desc,
                            steps,
                            looped,
                        } => json!({
                            "name": name, "kind": "composite", "desc": desc,
                            "steps": steps, "looped": looped,
                        }),
                    })
                    .collect();
                json!({"ok": true, "actions": actions})
            }
            Cmd::State => {
                let mut st = self.state_snapshot.clone();
                st["last_error"] = json!(self.last_error);
                json!({"ok": true, "state": st})
            }
            Cmd::Stop => {
                // 停止一切：清时间线 + 关自主（否则停了下一拍又自己动起来）
                // + 打断行走/睡眠（Idle 效果落地到 anim 层，下帧生效）
                (self.hooks.set_autonomy)(false);
                self.queue.clear();
                self.stack.clear();
                self.pending_effects.clear();
                self.wait_left = 0.0;
                self.pending_effects.push(Effect::Reset);
                self.pending_effects.push(Effect::Idle);
                json!({"ok": true})
            }
            Cmd::AutoStart => {
                (self.hooks.set_autonomy)(true);
                json!({"ok": true, "autonomy": true})
            }
            Cmd::AutoStop => {
                (self.hooks.set_autonomy)(false);
                self.queue.clear();
                self.stack.clear();
                self.wait_left = 0.0;
                json!({"ok": true, "autonomy": false})
            }
            Cmd::Quit => {
                (self.hooks.quit)();
                json!({"ok": true})
            }
            Cmd::Console => {
                (self.hooks.show_console)();
                json!({"ok": true})
            }
            Cmd::Define {
                name,
                desc,
                steps,
                looped,
            } => {
                // 保留名不许教（BUG-20261224-008）：遮蔽元命令/原语会让组合
                // 分发抢先吞掉同名命令（state 变哑、quit/stop 被劫持）
                if is_command_name(&name) {
                    return json!({"ok": false, "err": format!("{name} 是保留命令名，不能用作自定义动作名")});
                }
                if steps.is_empty() {
                    return json!({"ok": false, "err": "steps 不能为空"});
                }
                if matches!(self.registry.get(&name), Some(Entry::Primitive { .. })) {
                    return json!({"ok": false, "err": format!("不能覆盖内置原语 {name}")});
                }
                self.registry.insert(
                    name.clone(),
                    Entry::Composite {
                        desc: if desc.is_empty() {
                            "自定义动作".into()
                        } else {
                            desc
                        },
                        steps,
                        looped,
                    },
                );
                self.defines_dirty = true;
                json!({"ok": true, "defined": name})
            }
            Cmd::Undefine { name } => match self.registry.get(&name) {
                Some(Entry::Composite { .. }) => {
                    self.registry.remove(&name);
                    self.queue.retain(|i| i.name != name);
                    self.defines_dirty = true;
                    json!({"ok": true})
                }
                Some(Entry::Primitive { .. }) => json!({"ok": false, "err": "内置原语不可删除"}),
                None => json!({"ok": false, "err": format!("动作 {name} 不存在")}),
            },
            Cmd::ConfigGet { key } => {
                let v = (self.hooks.config_get)(&key);
                json!({"ok": true, "key": key, "value": v})
            }
            Cmd::ConfigSet { key, value } => match (self.hooks.config_set)(&key, &value) {
                ConfigSetVerdict::Applied => json!({"ok": true}),
                ConfigSetVerdict::UnknownKey => {
                    json!({"ok": false, "err": format!("未知配置键: {key}（config_get 可用的键见 INTEGRATION 文档）")})
                }
                ConfigSetVerdict::BadValue(why) => {
                    json!({"ok": false, "err": format!("配置键 {key} 的值不合法：{why}")})
                }
            },
            Cmd::Say { text, dur_ms } => {
                // 顶层 say 立即生效（不进时间线）；组合动作内部的 Step::Say 仍按时间线走
                self.pending_effects.push(Effect::Say { text, dur_ms });
                json!({"ok": true, "immediate": true})
            }
            Cmd::Jump { height, dur_ms } => self.enqueue(vec![Step::Jump { height, dur_ms }]),
            Cmd::Pose {
                name,
                dur_ms,
                style,
            } => self.enqueue(vec![Step::Pose {
                name,
                dur_ms,
                style,
            }]),
            Cmd::Look { x, y, dur_ms } => self.enqueue(vec![Step::Look { x, y, dur_ms }]),
            Cmd::SetColor { part, hex } => self.enqueue(vec![Step::SetColor { part, hex }]),
            Cmd::MoveBy { dx, dy, dur_ms } => self.enqueue(vec![Step::MoveBy { dx, dy, dur_ms }]),
            Cmd::Wait { dur_ms } => self.enqueue(vec![Step::Wait { dur_ms }]),
            Cmd::Sleep { dur_ms, style } => self.enqueue(vec![Step::Sleep { dur_ms, style }]),
            Cmd::Wake => {
                // 顶层 wake 睡眠中立即生效（照 say 先例：排队会被长睡眠饿死
                // ——9s 立棺睡到 4s 时发 wake 得干等 5s 才见击穿棺材盖）；
                // 当前睡眠拍的剩余 wait 一并放行，免得后续排队动作继续
                // 被死时间卡住；空闲/动作中照旧入队（组合动作内的
                // Step::Wake 仍按时间线走，如自主打盹序列）
                if self.is_sleeping() {
                    self.wait_left = 0.0;
                    self.pending_effects.push(Effect::Wake);
                    self.wake_sent = true; // 收场门控不再重复发（anim.wake 幂等，纯求干净）
                    json!({"ok": true, "immediate": true})
                } else {
                    self.enqueue(vec![Step::Wake])
                }
            }
            Cmd::Idle => {
                // 顶层 idle 同 wake：文档语义就是"唤醒+结束当前定格"，
                // 睡眠中不该干等剩余时长
                if self.is_sleeping() {
                    self.wait_left = 0.0;
                    self.pending_effects.push(Effect::Idle);
                    json!({"ok": true, "immediate": true})
                } else {
                    self.enqueue(vec![Step::Idle])
                }
            }
            Cmd::WalkTo { x, y } => self.enqueue(vec![Step::WalkTo { x, y }]),
            Cmd::Emote { kind, dur_ms } => self.enqueue(vec![Step::Emote { kind, dur_ms }]),
            Cmd::Run { name } => self.enqueue(vec![Step::Run { name }]),
            Cmd::Reset => {
                // 逃生舱语义：清掉一切挂起命令再重置。pet3 原生形态是
                // reset 自身入队不清场——队头被堵死（发散位移/超长动作）
                // 时 reset 排在后面永远执行不到，宠物无法自救。
                self.queue.clear();
                self.stack.clear();
                self.wait_left = 0.0;
                self.enqueue(vec![Step::Reset])
            }
            Cmd::Speed { v } => self.enqueue(vec![Step::Speed { v }]),
            Cmd::SetJoint { joint, deg, dur_ms } => {
                // 关节名校验在引擎侧（未知名回 ok:false 可见，不悄悄吞掉）
                match crate::model::JOINT_NAMES.iter().position(|n| *n == joint) {
                    Some(id) => self.enqueue(vec![Step::SetJoint {
                        joint: crate::model::JOINT_NAMES[id].to_string(),
                        deg,
                        dur_ms,
                    }]),
                    None => json!({
                        "ok": false,
                        "err": format!(
                            "未知关节 \"{joint}\"（可用：{}）",
                            crate::model::JOINT_NAMES.join(", ")
                        )
                    }),
                }
            }
        }
    }

    fn enqueue(&mut self, steps: Vec<Step>) -> Value {
        // 队列上限：防失控会话把时间线塞死、后续命令无限延迟（超限直接报错可见）
        if self.busy_count() >= 64 {
            return json!({"ok": false, "err": "动作队列已满(64)，请先 stop 或等待当前动作结束"});
        }
        self.queue.push_back(Instance {
            name: String::new(),
            steps,
            cursor: 0,
            looped: false,
            entering: true,
            move_left: None,
            after_sleep: false,
        });
        json!({"ok": true, "queued": self.busy_count()})
    }

    /// 自主模式专用入队：带名字，状态栏显示“自主·散步 (2/3)”之类
    fn enqueue_named(&mut self, name: &str, steps: Vec<Step>) {
        self.queue.push_back(Instance {
            name: name.to_string(),
            steps,
            cursor: 0,
            looped: false,
            entering: true,
            move_left: None,
            after_sleep: false,
        });
    }

    fn frnd(&mut self) -> f32 {
        self.rng = self.rng.wrapping_mul(1664525).wrapping_add(1013904223);
        (self.rng >> 8) as f32 / (1u32 << 24) as f32
    }

    fn frnd_range(&mut self, k: f32) -> f32 {
        self.frnd() * k
    }

    /// 挑一个自主行为投进时间线（丰富版：散步/姿势/蹦跶/张望/发呆/打盹）。
    /// 只在空闲时被监督器调用；不说话——说话内容留给 LLM。
    fn spawn_auto_behavior(&mut self) {
        // 行为之间的自然休息间隔
        self.auto_cool = 0.6 + self.frnd_range(1.9);

        let r = self.frnd();
        if r < 0.40 {
            // 散步：多屏时等权随机选屏再屏内取点（跨屏闲逛，面积加权会让小屏
            // 形同虚设）；否则活动区内随机一点（区外框已含屏幕边界与窗口半宽余量）
            let (x, y) = if self.auto_mons.len() > 1 {
                let n = self.auto_mons.len();
                let i = (self.frnd_range(n as f32)) as usize % n;
                let (rx0, ry0, rx1, ry1) = self.auto_mons[i];
                let m = 16.0;
                (
                    rx0 + m + self.frnd_range((rx1 - rx0 - m * 2.0).max(1.0)),
                    ry0 + m + self.frnd_range((ry1 - ry0 - m * 2.0).max(1.0)),
                )
            } else {
                let (x0, y0, x1, y1) = self.auto_area;
                let m = 16.0;
                (
                    x0 + m + self.frnd_range((x1 - x0 - m * 2.0).max(1.0)),
                    y0 + m + self.frnd_range((y1 - y0 - m * 2.0).max(1.0)),
                )
            };
            self.enqueue_named("自主·散步", vec![Step::WalkTo { x, y }]);
        } else if r < 0.53 {
            // 随机姿势
            let poses = [
                ("wave", 1600.0),
                ("nod", 1000.0),
                ("shake", 1200.0),
                ("spin", 900.0),
                ("dance", 4000.0),
                ("wiggle", 1400.0),
            ];
            let (name, dur) = poses[(self.frnd_range(poses.len() as f32)) as usize];
            self.enqueue_named(
                "自主·摆姿势",
                vec![Step::Pose {
                    name: name.into(),
                    dur_ms: dur,
                    style: None,
                }],
            );
        } else if r < 0.62 {
            let h = 3.5 + self.frnd_range(3.0);
            self.enqueue_named(
                "自主·蹦跶",
                vec![Step::Jump {
                    height: h,
                    dur_ms: 600.0,
                }],
            );
        } else if r < 0.71 {
            // 东张西望：左看右看再回正
            self.enqueue_named(
                "自主·东张西望",
                vec![
                    Step::Look {
                        x: -0.85,
                        y: 0.15,
                        dur_ms: 900.0,
                    },
                    Step::Look {
                        x: 0.85,
                        y: -0.1,
                        dur_ms: 900.0,
                    },
                    Step::Look {
                        x: 0.0,
                        y: 0.0,
                        dur_ms: 600.0,
                    },
                ],
            );
        } else if r < 0.80 {
            let d = 1500.0 + self.frnd_range(2000.0);
            self.enqueue_named("自主·发呆", vec![Step::Wait { dur_ms: d }]);
        } else if r < 0.90 {
            let d = 3000.0 + self.frnd_range(4000.0);
            self.enqueue_named(
                "自主·打盹",
                vec![
                    Step::Sleep {
                        dur_ms: d,
                        style: None,
                    },
                    Step::Wake,
                ],
            ); // style None=anim 掷骰
        } else {
            // 坐下办公 20~40 秒：转身+桌椅滑入+敲码，结束后自己起立收桌
            let d = 20000.0 + self.frnd_range(20000.0);
            self.enqueue_named(
                "自主·办公",
                vec![Step::Pose {
                    name: "work".into(),
                    dur_ms: d,
                    style: None,
                }],
            );
        }
    }

    fn busy_count(&self) -> usize {
        self.queue.len() + self.stack.len()
    }

    /// 桌宠当前是否在睡觉（state_snapshot 由 app 在每条命令到达前刷新）
    fn is_sleeping(&self) -> bool {
        self.state_snapshot
            .get("pet_state")
            .and_then(|v| v.as_str())
            == Some("Sleep")
    }

    fn make_composite_instance(&self, name: &str) -> Option<Instance> {
        self.registry.get(name).and_then(|e| match e {
            Entry::Composite { steps, looped, .. } => Some(Instance {
                name: name.into(),
                steps: steps.clone(),
                cursor: 0,
                looped: *looped,
                entering: true,
                move_left: None,
                after_sleep: false,
            }),
            Entry::Primitive { .. } => None,
        })
    }

    /// 逐帧推进，返回本帧应应用的效果。
    /// 时长类步骤会阻塞时间线直到结束。
    pub fn update(&mut self, dt: f32) -> Vec<Effect> {
        let mut effects = std::mem::take(&mut self.pending_effects);

        // ---- 自主模式监督器（LLM 放养） ----
        // 队列非空 = LLM 有事要它做，自主让路；行走/拖拽是 anim 层持续态，
        // 时间线看不见，经 auto_ext_busy 同步进来同样让路。
        if self.autonomy != self.auto_prev {
            self.auto_prev = self.autonomy;
            self.queue.clear();
            self.stack.clear();
            self.wait_left = 0.0;
            if self.autonomy {
                // 放养：清掉旧时间线从头开始，稍等片刻再迈第一步
                self.auto_cool = 0.8;
            } else {
                // 召回：立刻停，不等当前动作结束——打断行走/睡眠、清掉残留效果
                self.auto_cool = 0.0;
                effects.push(Effect::Reset);
                effects.push(Effect::Idle);
            }
        }
        if self.autonomy && !self.auto_ext_busy && self.busy_count() == 0 {
            self.auto_cool -= dt;
            if self.auto_cool <= 0.0 {
                self.spawn_auto_behavior();
            }
        }

        const MAX_STEPS_PER_FRAME: usize = 64;
        let mut budget = MAX_STEPS_PER_FRAME;

        loop {
            if self.stack.is_empty() {
                let Some(next) = self.queue.pop_front() else {
                    break;
                };
                self.stack.push(next);
            }
            let Some(mut inst) = self.stack.pop() else {
                break;
            };

            // 唤醒收场门：Sleep 步骤睡满≠完成——anim 在睡眠态不自动醒，
            // 退场倒放（棺材滑出/立棺击穿+散板）也要几秒。门控在此等待：
            // 还睡着 → 补发一次 Wake；倒放中 → 安静等收场；收完才放行推进。
            // （队列后续实例与组合动作内的下一步骤统一在此排队，僵尸还在
            // 棺材里时谁也不会先跑。）
            //
            // 同款门控的第二个入口——位移步骤（walk_to / move_by）撞上 anim 层
            // 睡眠或退场尾巴，而本实例并非刚睡满的 Sleep 步骤：典型是
            // auto_roam 下 Idle 挪骰的打盹（不经引擎时间线，after_sleep 不会
            // 置位）。照「显式命令叫醒宠物」的先例（say/jump/pose 睡中先醒）
            // 先唤醒，但位移要等倒放收完——否则 anim 守卫拒走，位移命令被
            // 静默吞掉（回执 ok、宠物不动）。显式命令与自主行为（"自主·"
            // 前缀）一视同仁：pet3 自主散步撞上打盹同样是叫醒再走。
            // WalkTo 只在进入步那一刻要门控（发效果即完成）；MoveBy 逐帧
            // 位移，中途撞上打盹也要门控（否则余下位移被拒、走一半停住）。
            if !inst.after_sleep
                && (self.anim_sleeping || self.tail_busy)
                && match inst.steps.get(inst.cursor) {
                    Some(Step::WalkTo { .. }) => inst.entering,
                    Some(Step::MoveBy { .. }) => true,
                    _ => false,
                }
            {
                inst.after_sleep = true;
                // 新一轮收场门控从此刻起算：清掉上一轮可能残留的「已发过 Wake」
                self.wake_sent = false;
            }
            if inst.after_sleep {
                if self.anim_sleeping {
                    if !self.wake_sent {
                        self.wake_sent = true;
                        self.pending_effects.push(Effect::Wake);
                    }
                    self.stack.push(inst);
                    break;
                }
                if self.tail_busy {
                    self.stack.push(inst);
                    break;
                }
                self.wake_sent = false;
                inst.after_sleep = false;
            }

            if inst.cursor >= inst.steps.len() {
                if inst.looped {
                    if let Some(mut again) = self.make_composite_instance(&inst.name) {
                        again.looped = true;
                        self.stack.push(again);
                    }
                } else {
                    budget -= 1;
                }
                if budget == 0 {
                    break;
                }
                continue;
            }

            let entering = std::mem::take(&mut inst.entering);
            let Some(step) = inst.steps.get(inst.cursor).cloned() else {
                self.stack.push(inst);
                continue;
            };
            if entering {
                match &step {
                    Step::Wait { dur_ms } => self.wait_left = dur_ms.max(0.0) / 1000.0,
                    Step::MoveBy { dx, dy, dur_ms } => {
                        let dur = (dur_ms.max(16.0)) / 1000.0;
                        inst.move_left = Some((*dx, *dy, *dx / dur, *dy / dur));
                    }
                    Step::Say { text, dur_ms } => {
                        effects.push(Effect::Say {
                            text: text.clone(),
                            dur_ms: *dur_ms,
                        });
                        self.wait_left = dur_ms.max(0.0) / 1000.0;
                    }
                    Step::Jump { height, dur_ms } => {
                        effects.push(Effect::Jump {
                            height: *height,
                            dur_ms: *dur_ms,
                        });
                        self.wait_left = dur_ms.max(0.0) / 1000.0;
                    }
                    Step::Pose {
                        name,
                        dur_ms,
                        style,
                    } => {
                        effects.push(Effect::Pose {
                            name: name.clone(),
                            dur_ms: *dur_ms,
                            style: style.clone(),
                        });
                        // work/dance 的退场动画（起立收桌/谢幕归位，~1.7s）播完才放行下一步
                        self.wait_left = dur_ms.max(0.0) / 1000.0
                            + if name == "work" || name == "dance" {
                                1.8
                            } else {
                                0.0
                            };
                    }
                    Step::Look { x, y, dur_ms } => {
                        effects.push(Effect::Look {
                            x: *x,
                            y: *y,
                            dur_ms: *dur_ms,
                        });
                        self.wait_left = dur_ms.max(0.0) / 1000.0;
                    }
                    Step::Sleep { dur_ms, style } => {
                        effects.push(Effect::Sleep {
                            dur_ms: *dur_ms,
                            style: style.clone(),
                        });
                        self.wait_left = dur_ms.max(0.0) / 1000.0;
                    }
                    Step::Wake => effects.push(Effect::Wake),
                    Step::Idle => effects.push(Effect::Idle),
                    Step::WalkTo { x, y } => effects.push(Effect::WalkTo { x: *x, y: *y }),
                    Step::Emote { kind, dur_ms } => effects.push(Effect::Emote {
                        kind: kind.clone(),
                        dur_ms: *dur_ms,
                    }),
                    Step::SetJoint { joint, deg, dur_ms } => {
                        // 组合动作内的关节覆盖：顶层已校验过名字；define 注入的
                        // 步骤未校验，这里容错跳过未知名
                        if let Some(id) = crate::model::JOINT_NAMES
                            .iter()
                            .position(|n| *n == joint.as_str())
                        {
                            effects.push(Effect::SetJoint {
                                id: id as u8,
                                rad: deg.to_radians(),
                                dur_ms: *dur_ms,
                            });
                        }
                    }
                    Step::Console => effects.push(Effect::Console),
                    Step::Reset => effects.push(Effect::Reset),
                    Step::Speed { v } => effects.push(Effect::Speed { v: *v }),
                    Step::Run { name } => {
                        if self.stack.len() + self.queue.len() >= 16 {
                            effects.push(Effect::Say {
                                text: "(嵌套太深啦)".into(),
                                dur_ms: 1500.0,
                            });
                        } else if let Some(sub) = self.make_composite_instance(name) {
                            self.stack.push(inst);
                            self.stack.push(sub);
                            budget -= 1;
                            if budget == 0 {
                                break;
                            }
                            continue;
                        } else if self.registry.contains_key(name) {
                            self.stack.push(inst);
                            self.stack.push(Instance {
                                name: name.clone(),
                                steps: vec![self.primitive_step(name)],
                                cursor: 0,
                                looped: false,
                                entering: true,
                                move_left: None,
                                after_sleep: false,
                            });
                            budget -= 1;
                            if budget == 0 {
                                break;
                            }
                            continue;
                        } else {
                            effects.push(Effect::Say {
                                text: format!("(不会 {name} 呢)"),
                                dur_ms: 1500.0,
                            });
                        }
                    }
                    _ => {}
                }
            }

            if std::env::var("DBG_GATE").is_ok() {}
            let done = match &step {
                Step::Wait { .. }
                | Step::Say { .. }
                | Step::Jump { .. }
                | Step::Pose { .. }
                | Step::Look { .. }
                | Step::Sleep { .. } => {
                    self.wait_left -= dt;
                    self.wait_left <= 0.0
                }
                Step::MoveBy { .. } => {
                    let mut done = false;
                    if let Some((left_x, left_y, rx, ry)) = inst.move_left.as_mut() {
                        // 步长按剩余量钳制：帧时间抖动（RDP 掉帧/挂起恢复）
                        // 可让单帧步长越过剩余量——过冲后剩余量变负且
                        // |left|<1 永不成立 → 逐帧恒速狂奔永不收敛。
                        let step_x = (*rx * dt).clamp(-left_x.abs(), left_x.abs());
                        let step_y = (*ry * dt).clamp(-left_y.abs(), left_y.abs());
                        effects.push(Effect::MoveStep {
                            dx: step_x,
                            dy: step_y,
                        });
                        *left_x -= step_x;
                        *left_y -= step_y;
                        done = left_x.abs() < 1.0 && left_y.abs() < 1.0;
                        if done {
                            inst.move_left = None;
                        }
                    }
                    done
                }
                _ => true,
            };

            if std::env::var("DBG_GATE").is_ok() {}
            if done {
                // Sleep 步骤睡满：光标直接指到下一步骤，after_sleep 挂起实例
                // 进"唤醒收场门"（循环头部）——等真醒+退场倒放收毕才放行下一步。
                // （不留在 Sleep 步骤上等：耗尽的 wait 会恒判 done，与收场门
                // 互踢死循环；推进后收场完毕自然走下一步骤/完成判定。）
                if matches!(&step, Step::Sleep { .. }) && !inst.after_sleep {
                    inst.after_sleep = true;
                    inst.cursor += 1;
                    inst.entering = true;
                    self.stack.push(inst);
                    break;
                }
                inst.cursor += 1;
                inst.entering = true;
                budget -= 1;
            } else {
                self.stack.push(inst);
                break;
            }

            if std::env::var("DBG_GATE").is_ok() {}
            if inst.cursor >= inst.steps.len() {
                if inst.looped {
                    if let Some(mut again) = self.make_composite_instance(&inst.name) {
                        again.looped = true;
                        self.stack.push(again);
                    }
                }
            } else {
                self.stack.push(inst);
            }

            if budget == 0 {
                break;
            }
        }

        // ---- 动作事件推送：栈顶有名实例变化即事件边界 ----
        // start=实例开始执行；done=实例结束或被 stop/打断（含清队）。
        // 无名实例（顶层原语）不广播——瞬时动作等待语义靠 queue==0 轮询。
        let top_name = self
            .stack
            .last()
            .map(|i| i.name.clone())
            .filter(|n| !n.is_empty());
        if top_name != self.reported_action {
            if let Some(prev) = self.reported_action.take() {
                (self.hooks.action_event)("done", &prev);
            }
            if let Some(n) = &top_name {
                (self.hooks.action_event)("start", n);
            }
            self.reported_action = top_name;
        }
        effects
    }

    fn primitive_step(&self, name: &str) -> Step {
        match name {
            "say" => Step::Say {
                text: "…".into(),
                dur_ms: d2000(),
            },
            "jump" => Step::Jump {
                height: d9(),
                dur_ms: d600(),
            },
            "wake" => Step::Wake,
            "idle" => Step::Idle,
            "reset" => Step::Reset,
            _ => Step::Wait { dur_ms: d500() },
        }
    }

    pub fn queue_len(&self) -> usize {
        self.queue.len() + self.stack.len()
    }

    pub fn current_action(&self) -> String {
        self.stack
            .last()
            .map(|i| {
                if i.name.is_empty() {
                    "(原语)".to_string()
                } else {
                    format!("{} ({}/{})", i.name, i.cursor + 1, i.steps.len())
                }
            })
            .unwrap_or_else(|| "-".into())
    }
}

/// 递归把步骤里的组合动作引用改写为 run。
fn rewrite_composite_refs(v: &mut Value, engine: &Engine) {
    match v {
        Value::Array(items) => {
            for item in items {
                rewrite_composite_refs(item, engine);
            }
        }
        Value::Object(map) => {
            if let Some(Value::String(action)) = map.get("action") {
                let is_composite =
                    matches!(engine.registry.get(action), Some(Entry::Composite { .. }));
                if is_composite && !map.contains_key("steps") {
                    let name = action.clone();
                    map.remove("action");
                    map.insert("action".into(), Value::String("run".into()));
                    map.insert("name".into(), Value::String(name));
                    return;
                }
            }
            for (_, child) in map.iter_mut() {
                rewrite_composite_refs(child, engine);
            }
        }
        _ => {}
    }
}

/// 数值域防线（BUG-20261224-017）：递归找第一个落不成有限 f32 的 JSON 数，
/// 返回其字段路径（如 `dx` / `steps[0].dy`）。用落 f32 的同一转换当谓词，
/// 与下游消费（serde f64→f32、f32 运算）同口径；全量命令字段（含 config_set
/// 的 value、未知字段）同罩——引擎数值域 = 有限 f32。
fn out_of_range_number(v: &Value, path: &str) -> Option<String> {
    match v {
        Value::Number(n) => match n.as_f64() {
            Some(x) if (x as f32).is_finite() => None,
            _ => Some(path.to_string()),
        },
        Value::Array(a) => a
            .iter()
            .enumerate()
            .find_map(|(i, x)| out_of_range_number(x, &format!("{path}[{i}]"))),
        Value::Object(o) => o.iter().find_map(|(k, x)| {
            let p = if path.is_empty() {
                k.clone()
            } else {
                format!("{path}.{k}")
            };
            out_of_range_number(x, &p)
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests;
