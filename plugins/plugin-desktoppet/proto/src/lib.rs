//! 桌宠工具面词表（单一真相源）。
//!
//! 「工具名 / 动作名 → 引擎命令行」只在这里定义一次，两条消费链共用：
//! - 桌宠 MCP 服务（`pet/src/mcp.rs`）：`tools/list` 用 [`tools_json`]，
//!   `tools/call` 用 [`route_tool`]；
//! - 插件壳（`shell`）：action 制工具 `desktoppet_act` / `desktoppet_query` 用
//!   [`ACT_ACTIONS`] / [`QUERY_ACTIONS`] / [`act_schema`] / [`query_schema`] /
//!   [`route_act`] / [`route_query`]。
//!
//! 本 crate 只依赖 serde_json——桌宠与壳都不许在这里长出 GUI / FFI 依赖。
//! 命令行落在行协议上（`pet/src/server.rs` + `engine.rs` 是协议真相源）。

use serde_json::{json, Map, Value};

/// 操作类动作（会改变桌宠状态，或往动作队列里排入内容）
pub const ACT_ACTIONS: &[&str] = &[
    "say",
    "jump",
    "sleep",
    "wake",
    "idle",
    "wait",
    "reset",
    "pose",
    "look",
    "walk_to",
    "emote",
    "set_joint",
    "move_by",
    "set_color",
    "config_set",
    "run",
    "define",
    "undefine",
    "console",
    "auto_start",
    "auto_stop",
    "stop",
];

/// 查询类动作（只读，不改变桌宠状态）
pub const QUERY_ACTIONS: &[&str] = &["state", "config_get", "list_actions"];

/// 每个动作一句话说明（拼进 `act` 工具的 schema 给模型读）
const ACTION_BRIEFS: &[(&str, &str)] = &[
    ("say", "头顶冒气泡说话（支持中文；睡觉中会自动醒来）"),
    ("jump", "跳跃"),
    ("sleep", "睡觉（dur_ms 后自然醒来，wake 可提前唤醒）"),
    ("wake", "唤醒睡着的桌宠"),
    ("idle", "回到待机：唤醒并结束当前定格姿势"),
    ("wait", "在动作队列里插入等待（编排排队动作用）"),
    ("reset", "清空气泡/姿势覆盖/视线覆盖（不清动作队列）"),
    ("pose", "姿势预设：wave 挥手 / nod 点头 / shake 摇头 / spin 转圈 / dance 跳舞 / wiggle 扭动 / sword 挥剑 / work 坐下办公"),
    ("look", "视线看向指定方向（x、y 取 -1..1，正=右/上）"),
    ("walk_to", "走向屏幕上的绝对位置（逻辑坐标，原点=主屏左上角）"),
    ("emote", "表情：happy 开心 / surprised 惊讶 / sleepy 困"),
    ("set_joint", "把某个关节掰到指定角度并保持"),
    ("move_by", "平滑移动一段距离（像素）"),
    ("set_color", "改部件颜色（#RRGGBB）"),
    ("config_set", "设置一项配置（key：scale/anim_speed/auto_roam/gravity/follow/sound/click_through/always_on_top/console_hotkey/long_hair/dress/scheme/roam_area/color.* 等）"),
    ("run", "运行一个动作（含 define 定义的）"),
    ("define", "教一个新动作（steps=原语步骤序列），之后用 run 调用；跨重启持久化（存用户数据目录的 actions.json）"),
    ("undefine", "删除 define 教的动作（内置动作不可删）"),
    ("console", "弹出桌面控制台窗口（给用户看的图形控制面板）"),
    ("auto_start", "开启自主模式：自己散步、做动作、打盹"),
    ("auto_stop", "关闭自主模式并立即停下"),
    ("stop", "清空动作时间线，立即停下（同时关闭自主模式）"),
];

/// 参数说明（键 = 参数名；类型 / 枚举从 [`tools_json`] 自动取并集）
const PARAM_DOCS: &[(&str, &str)] = &[
    ("text", "要说的话"),
    ("dur_ms", "时长毫秒；各动作默认值不同（say 2000 / jump 600 / sleep 3000 / wait 500 / pose 1500 / look 1000 / emote 1500 / set_joint 1500 / move_by 600）"),
    ("height", "跳跃高度单位（缺省 6）"),
    ("style", "风格：dance 可取 disco / robot / jiangshi；sleep 仅僵小宝皮肤可取 stand / coffin / stand_coffin"),
    ("name", "pose=姿势名；run / undefine / define=动作名"),
    ("x", "look=-1..1 的横向方向（正=右）；walk_to=屏幕横坐标"),
    ("y", "look=-1..1 的纵向方向（正=上）；walk_to=屏幕纵坐标"),
    ("dx", "横向位移像素（正=右）"),
    ("dy", "纵向位移像素（正=下）"),
    ("kind", "表情种类"),
    ("joint", "关节名"),
    ("deg", "角度，与模型内部方向一致：head_pitch 正=低头；arm_pitch 负=前抬（-90=平举向前）；knee 正=小腿后折"),
    ("part", "部件名"),
    ("hex", "颜色，形如 #RRGGBB"),
    ("key", "配置键"),
    ("value", "配置的新值（任意 JSON）"),
    ("steps", "步骤序列，每步一个原语对象（含 action 字段）"),
    ("desc", "动作说明"),
    ("looped", "是否循环播放，缺省 false"),
];

/// 工具定义（MCP tools/list）
pub fn tools_json() -> Value {
    let schema_obj = |props: Value, required: &[&str]| {
        let mut s = json!({"type": "object", "properties": props});
        if !required.is_empty() {
            s["required"] = json!(required);
        }
        s
    };
    json!([
        {"name": "say", "description": "让桌宠头顶冒气泡说话（支持中文）。若在睡觉会自动醒来。说话时嘴巴张合。",
         "inputSchema": schema_obj(json!({
            "text": {"type": "string", "description": "要说的话"},
            "dur_ms": {"type": "number", "description": "气泡持续毫秒，默认 2000"}
         }), &["text"])},
        {"name": "jump", "description": "让桌宠跳跃",
         "inputSchema": schema_obj(json!({
            "height": {"type": "number", "description": "跳跃高度（单位，默认 6）"},
            "dur_ms": {"type": "number", "description": "时长毫秒，默认 600"}
         }), &[])},
        {"name": "sleep", "description": "让桌宠睡觉（擎天会变形为卡车；僵小宝=特效二选一：站睡歪头 / 棺材入殓故事线，style 可指定）。dur_ms 后自然醒来；也可用 wake 提前唤醒",
         "inputSchema": schema_obj(json!({
            "dur_ms": {"type": "number", "description": "睡眠毫秒，默认 3000"},
            "style": {"type": "string", "enum": ["stand", "coffin", "stand_coffin"], "description": "睡眠特效（仅僵小宝皮肤消费）：stand=站立歪头，coffin=跳起→棺材滑入→坐入→躺平→盖板滑回合棺，stand_coffin=跳起→五板自上下左右后飞围成立棺→闭眼放下→盖板从前面飞来贴三张黄符完全遮住→唤醒时双手击穿盖板出两洞再散板；缺省掷骰 40%躺棺/40%立棺/20%站睡"}
         }), &[])},
        {"name": "wake", "description": "唤醒睡着的桌宠（有 ~2s 伸懒腰醒来过渡）",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "idle", "description": "回到待机：唤醒+结束当前定格姿势，回到自然站立呼吸",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "wait", "description": "在动作队列中插入等待（用于编排多个排队动作之间的停顿）",
         "inputSchema": schema_obj(json!({
            "dur_ms": {"type": "number", "description": "等待毫秒，默认 500"}
         }), &[])},
        {"name": "reset", "description": "立即清空气泡/姿势覆盖/视线覆盖（视觉复位；不清动作队列）",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "pose", "description": "姿势预设：wave挥手 / nod点头 / shake摇头 / spin转圈 / dance跳舞（成套编舞+合成鼓点，style 可选）/ wiggle扭动 / sword挥剑·圆弧斩（擎天专属，建议 dur_ms≥3600）/ work坐下办公（转身打开桌椅电脑敲代码，dur_ms=办公时长，结束后自己起立收桌）",
         "inputSchema": schema_obj(json!({
            "name": {"type": "string", "enum": ["wave","nod","shake","spin","dance","wiggle","sword","work"]},
            "dur_ms": {"type": "number"},
            "style": {"type": "string", "enum": ["disco","robot","jiangshi"],
                      "description": "仅 dance：disco=周末狂热 120BPM（全皮肤）；robot=机械舞 100BPM snap 定格（擎天跳更配）；jiangshi=僵小宝锣鼓点 133BPM（绕篝火蹦跳两圈+现场篝火堆）。缺省：僵小宝皮肤=jiangshi（跳舞必绕篝火），其他皮肤=disco（选 jiangshi=前伸小跳+篝火彩蛋）。dur_ms 建议为 4s 的倍数（乐句对齐）"}
         }), &["name"])},
        {"name": "look", "description": "视线看向指定方向",
         "inputSchema": schema_obj(json!({
            "x": {"type": "number", "description": "-1..1，正=右"},
            "y": {"type": "number", "description": "-1..1，正=上"},
            "dur_ms": {"type": "number"}
         }), &["x", "y"])},
        {"name": "walk_to", "description": "让桌宠走向屏幕上的绝对位置（全局逻辑坐标，原点=主屏左上角，跨多显示器连续——state 可查 monitors 各屏矩形与 mon 当前归属，未设 roam_area 时直接传目标屏内坐标即可跨屏）。会播放行走动画；夜刀（皮肤10）会变身红色跑车前往，到达后下车",
         "inputSchema": schema_obj(json!({
            "x": {"type": "number", "description": "目标 x"},
            "y": {"type": "number", "description": "目标 y"}
         }), &["x", "y"])},
        {"name": "emote", "description": "表情：happy开心 / surprised惊讶 / sleepy困",
         "inputSchema": schema_obj(json!({
            "kind": {"type": "string", "enum": ["happy", "surprised", "sleepy"]},
            "dur_ms": {"type": "number", "description": "默认 1500"}
         }), &["kind"])},
        {"name": "set_joint", "description": "关节级覆盖：把某个关节直接掰到指定角度并保持，dur_ms 含最后 0.3 秒回弹窗（自动滑回默认姿态）。适合定制姿势/定格造型；叠加在当前动画之上（Agent 意图优先），stop/reset 可提前解除",
         "inputSchema": schema_obj(json!({
            "joint": {"type": "string", "enum": ["head_yaw","head_pitch","head_roll","arm_roll_l","arm_roll_r","arm_pitch_l","arm_pitch_r","leg_pitch_l","leg_pitch_r","leg_roll_l","leg_roll_r","knee_l","knee_r"]},
            "deg": {"type": "number", "description": "角度，与模型内部方向一致：head_pitch 正=低头；arm_pitch 负=前抬（-90=平举向前）；knee 正=小腿后折"},
            "dur_ms": {"type": "number", "description": "默认 1500"}
         }), &["joint", "deg"])},
        {"name": "move_by", "description": "让桌宠平滑移动一段距离（像素）",
         "inputSchema": schema_obj(json!({
            "dx": {"type": "number"}, "dy": {"type": "number"},
            "dur_ms": {"type": "number", "description": "默认 600"}
         }), &["dx", "dy"])},
        {"name": "set_color", "description": "改部件颜色",
         "inputSchema": schema_obj(json!({
            "part": {"type": "string", "enum": ["skin","hair","shirt","pants","shoes","eye"]},
            "hex": {"type": "string", "description": "#RRGGBB"}
         }), &["part", "hex"])},
        {"name": "config", "description": "读取或设置配置。键：scale(0.6-1.6)/anim_speed(0.25-3)/auto_roam/autonomy/gravity/follow/sound(音效=跳舞鼓点+跳跃/拿起/放下提示音,默认关)/click_through(全局穿透=点击全落桌面,热键不可用时拒绝开启,默认关)/always_on_top(总在最前=窗口置顶不被遮挡,默认开)/console_hotkey(控制台热键,如 Ctrl+Alt+P,支持 Ctrl/Shift/Alt/Win+字母/数字/F1-F12,必须带至少一个修饰键,裸键拒绝)/long_hair/dress/scheme(0史蒂夫 7霓霓 8薇拉 9擎天 10夜刀 11僵小宝 等0-11，用户肤色包(skins/*.json)追加其后)/roam_area({x,y,w,h} 或 [x,y,w,h] 数组，null=全部屏幕（多显示器可跨屏）；设了即锁定范围禁跨屏；分量须有限数且宽高非负，否则拒绝；与屏幕不相交时钉最近屏幕边缘；get 返回数组)/color.*(skin/hair/shirt/pants/shoes/eye) 等；colors/status 只读。带 value=设置，不带=读取",
         "inputSchema": schema_obj(json!({
            "key": {"type": "string"},
            "value": {"description": "任意 JSON；缺省为读取"}
         }), &["key"])},
        {"name": "state", "description": "查询桌宠完整状态快照",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "list_actions", "description": "列出全部可用动作（含运行时 define 的）",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "run", "description": "运行一个动作（含 define 定义的）",
         "inputSchema": schema_obj(json!({"name": {"type": "string"}}), &["name"])},
        {"name": "define", "description": "运行时教一个新动作（组合动作=步骤序列），之后用 run 调用。steps 每步形如 {\"action\":\"pose\",\"name\":\"wave\",\"dur_ms\":1500}，可用原语：say/jump/pose/look/set_color/move_by/wait/sleep/wake/idle/walk_to/emote/run/reset/speed/console。looped=true 循环播放。跨重启持久化（存用户数据目录的 actions.json）",
         "inputSchema": schema_obj(json!({
            "name": {"type": "string", "description": "动作名（调用名）"},
            "steps": {"type": "array", "items": {"type": "object"},
                      "description": "步骤序列，每步一个原语 JSON（含 action 字段）"},
            "desc": {"type": "string", "description": "动作说明（list_actions 里展示）"},
            "looped": {"type": "boolean", "description": "是否循环播放，默认 false"}
         }), &["name", "steps"])},
        {"name": "undefine", "description": "删除 define 教的动作（内置原语不可删）",
         "inputSchema": schema_obj(json!({"name": {"type": "string"}}), &["name"])},
        {"name": "console", "description": "弹出桌面控制台窗口（给用户看的图形控制面板）",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "auto_start", "description": "开启自主模式：桌宠开始自己散步、做动作、打盹。LLM 仍可随时 say 插话或排队动作（自主模式会让路，队列清空后继续自主）",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "auto_stop", "description": "关闭自主模式并立即停下（打断当前动作，不等它结束）。之后只听你的命令",
         "inputSchema": {"type": "object", "properties": {}}},
        {"name": "stop", "description": "清空动作时间线，立即停下（同时关闭自主模式）",
         "inputSchema": {"type": "object", "properties": {}}},
    ])
}

/// 工具名 / 动作名 → 引擎命令行（一行 JSON）。`None` = 未知名称，或缺必填参数 /
/// 参数类型不对（由 [`route_act`] / [`route_query`] 拆成可读原因）。
///
/// 除 MCP 工具名外，另认三个引擎动作名：`config_get` / `config_set` / `list`。
pub fn route_tool(name: &str, a: &Value) -> Option<String> {
    let g = |k: &str| a.get(k);
    // 必填数字（BUG-20261224-006）：缺了 / null / 不是数字都不行——不许悄悄按
    // 缺省值发出去（move_by dx="左" 静默变 0 = 假成功）
    let rn = |k: &str| g(k).and_then(|x| x.as_f64());
    // 可选数字：缺省或 null → 默认值；给了非数字 → 不合法（None）
    let f = |k: &str, d: f64| -> Option<f64> {
        match g(k) {
            None | Some(Value::Null) => Some(d),
            Some(x) => x.as_f64(),
        }
    };
    let s = |k: &str| g(k).and_then(|x| x.as_str()).map(str::to_string);
    let line = match name {
        "say" => json!({
            "action": "say",
            "text": s("text")?,
            "dur_ms": f("dur_ms", 2000.0)?,
        }),
        "jump" => {
            json!({"action": "jump", "height": f("height", 6.0)?, "dur_ms": f("dur_ms", 600.0)?})
        }
        "sleep" => {
            let mut v = json!({"action": "sleep", "dur_ms": f("dur_ms", 3000.0)?});
            if let Some(st) = g("style").and_then(|x| x.as_str()) {
                v["style"] = json!(st);
            }
            v
        }
        "wake" => json!({"action": "wake"}),
        "idle" => json!({"action": "idle"}),
        "wait" => json!({"action": "wait", "dur_ms": f("dur_ms", 500.0)?}),
        "reset" => json!({"action": "reset"}),
        "console" => json!({"action": "console"}),
        "pose" => {
            let mut v =
                json!({"action": "pose", "name": s("name")?, "dur_ms": f("dur_ms", 1500.0)?});
            if let Some(st) = g("style").and_then(|x| x.as_str()) {
                v["style"] = json!(st);
            }
            v
        }
        "look" => {
            json!({"action": "look", "x": rn("x")?, "y": rn("y")?, "dur_ms": f("dur_ms", 1000.0)?})
        }
        "walk_to" => json!({"action": "walk_to", "x": rn("x")?, "y": rn("y")?}),
        "emote" => json!({"action": "emote", "kind": s("kind")?, "dur_ms": f("dur_ms", 1500.0)?}),
        "set_joint" => {
            json!({"action": "set_joint", "joint": s("joint")?, "deg": rn("deg")?, "dur_ms": f("dur_ms", 1500.0)?})
        }
        "move_by" => {
            json!({"action": "move_by", "dx": rn("dx")?, "dy": rn("dy")?, "dur_ms": f("dur_ms", 600.0)?})
        }
        "set_color" => json!({"action": "set_color", "part": s("part")?, "hex": s("hex")?}),
        "config" => {
            if g("value").is_some() {
                json!({"action": "config_set", "key": s("key")?, "value": g("value")?})
            } else {
                json!({"action": "config_get", "key": s("key")?})
            }
        }
        "config_get" => json!({"action": "config_get", "key": s("key")?}),
        "config_set" => json!({"action": "config_set", "key": s("key")?, "value": g("value")?}),
        "list" => json!({"action": "list"}),
        "state" => json!({"action": "state"}),
        "list_actions" => json!({"action": "list"}),
        "run" => json!({"action": "run", "name": s("name")?}),
        "define" => json!({
            "action": "define",
            "name": s("name")?,
            "desc": s("desc").unwrap_or_default(),
            "steps": g("steps").cloned().unwrap_or(json!([])),
            "looped": g("looped").and_then(|x| x.as_bool()).unwrap_or(false),
        }),
        "undefine" => json!({"action": "undefine", "name": s("name")?}),
        "auto_start" => json!({"action": "auto_start"}),
        "auto_stop" => json!({"action": "auto_stop"}),
        "stop" => json!({"action": "stop"}),
        _ => return None,
    };
    Some(line.to_string())
}

/// 每个动作的必填参数（缺一个就不发往桌宠）
pub fn required_args(name: &str) -> &'static [&'static str] {
    match name {
        "say" => &["text"],
        "pose" | "run" | "undefine" => &["name"],
        "look" | "walk_to" => &["x", "y"],
        "move_by" => &["dx", "dy"],
        "emote" => &["kind"],
        "set_joint" => &["joint", "deg"],
        "set_color" => &["part", "hex"],
        "config_get" => &["key"],
        "config_set" => &["key", "value"],
        "define" => &["name", "steps"],
        _ => &[],
    }
}

/// `act` 工具参数拼成引擎命令行。`Err` = 可直接回给调用方的中文原因。
pub fn route_act(action: &str, args: &Value) -> Result<String, String> {
    if !ACT_ACTIONS.contains(&action) {
        return Err(format!("未知动作: {action}（可用动作见工具参数说明）"));
    }
    route_checked(action, args)
}

/// `query` 工具参数拼成引擎命令行。`Err` = 可直接回给调用方的中文原因。
pub fn route_query(query: &str, args: &Value) -> Result<String, String> {
    if !QUERY_ACTIONS.contains(&query) {
        return Err(format!(
            "未知查询: {query}（可用：state / config_get / list_actions）"
        ));
    }
    route_checked(query, args)
}

/// 带校验的路由（必填参数 + set_color hex 格式 + 参数类型）。
/// `Err` = 可直接回给调用方的中文原因。pet 的独立 MCP 面与 shell 的
/// act/query 工具共用同一条校验路径（BUG-20261224-006：不许任何
/// 入口绕过校验把坏参数发往桌宠）。
pub fn route_checked(name: &str, args: &Value) -> Result<String, String> {
    for key in required_args(name) {
        // null 同样算没填（BUG-20261224-006）；唯一例外 config_set 的 value——
        // roam_area null=全部屏幕是文档化的合法写入
        let nullable_value = name == "config_set" && *key == "value";
        let missing = match args.get(*key) {
            Some(v) => !nullable_value && v.is_null(),
            None => true,
        };
        if missing {
            return Err(format!("动作 {name} 缺少必填参数 {key}"));
        }
    }
    // set_color 的 hex 需 #RRGGBB 格式（BUG-20261224-006：旧实现只查了
    // 是字符串，"red" / 长度不对 / 含非十六进制字符照样入队 = 假成功）
    if name == "set_color" {
        let hex_ok = args
            .get("hex")
            .and_then(|v| v.as_str())
            .map(|h| {
                let h = h.trim_start_matches('#');
                h.len() == 6 && h.chars().all(|c| c.is_ascii_hexdigit())
            })
            .unwrap_or(false);
        if !hex_ok {
            return Err("动作 set_color 参数 hex 需 #RRGGBB 颜色（形如 #FF0000）".to_string());
        }
    }
    route_tool(name, args).ok_or_else(|| format!("动作 {name} 的参数类型不合法"))
}

/// `desktoppet_act` 工具的 parameters schema（扁平形态：`action` + 各动作参数的并集）。
///
/// 枚举与参数类型从 [`tools_json`] 自动取并集——MCP 工具表加动作 / 改枚举，这里自动跟随。
pub fn act_schema() -> Value {
    let mut props = Map::new();
    props.insert(
        "action".into(),
        json!({
            "type": "string",
            "enum": ACT_ACTIONS,
            "description": format!(
                "要做的动作（括号内为必填参数）：\n{}",
                ACTION_BRIEFS
                    .iter()
                    .map(|(name, brief)| {
                        let req = required_args(name);
                        let req = if req.is_empty() {
                            String::new()
                        } else {
                            format!("（必填 {}）", req.join("、"))
                        };
                        format!("{name}：{brief}{req}")
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            ),
        }),
    );

    let mut param_actions: Vec<(String, Vec<&str>, Vec<Value>)> = Vec::new();
    for action in ACT_ACTIONS {
        // 引擎名 config_set 在工具表里叫 config（读/写合一）
        let lookup = if *action == "config_set" {
            "config"
        } else {
            action
        };
        let Some(def) = tool_def(lookup) else {
            continue;
        };
        let empty = Map::new();
        let props = def
            .get("inputSchema")
            .and_then(|s| s.get("properties"))
            .and_then(|p| p.as_object())
            .unwrap_or(&empty);
        for (key, schema) in props {
            match param_actions.iter_mut().find(|(k, _, _)| k == key) {
                Some((_, actions, schemas)) => {
                    actions.push(action);
                    schemas.push(schema.clone());
                }
                None => param_actions.push((key.clone(), vec![action], vec![schema.clone()])),
            }
        }
    }

    for (key, actions, schemas) in param_actions {
        let mut merged = Map::new();
        // 类型 / items：取第一个定义；枚举：全部定义都有枚举才取并集，否则放开成自由串
        if let Some(ty) = schemas[0].get("type") {
            merged.insert("type".into(), ty.clone());
        }
        if let Some(items) = schemas[0].get("items") {
            merged.insert("items".into(), items.clone());
        }
        if schemas.iter().all(|s| s.get("enum").is_some()) {
            let mut values: Vec<Value> = Vec::new();
            for s in &schemas {
                for v in s["enum"].as_array().into_iter().flatten() {
                    if !values.contains(v) {
                        values.push(v.clone());
                    }
                }
            }
            merged.insert("enum".into(), Value::Array(values));
        }
        let doc = PARAM_DOCS
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, d)| format!("{d}（适用：{}）", actions.join("/")))
            .unwrap_or_else(|| format!("参数（适用：{}）", actions.join("/")));
        merged.insert("description".into(), Value::String(doc));
        props.insert(key, Value::Object(merged));
    }

    json!({
        "type": "object",
        "properties": props,
        "required": ["action"],
    })
}

/// `desktoppet_query` 工具的 parameters schema
pub fn query_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "query": {
                "type": "string",
                "enum": QUERY_ACTIONS,
                "description": "state=完整状态快照；config_get=读一项配置（需 key）；list_actions=全部可用动作（含运行时 define 的）"
            },
            "key": {"type": "string", "description": "config_get 的配置键"},
        },
        "required": ["query"],
    })
}

fn tool_def(name: &str) -> Option<Value> {
    tools_json()
        .as_array()
        .and_then(|a| {
            a.iter()
                .find(|t| t.get("name").and_then(|n| n.as_str()) == Some(name))
        })
        .cloned()
}

#[cfg(test)]
mod tests;
