//! 配置与自定义动作持久化：`%APPDATA%\desktop-pet\{config.json, actions.json}`。
//!
//! - 保存：app 帧轮询做配置快照、与上次不同才写盘（覆盖所有修改路径——
//!   config_set / set_color / 右键菜单切皮肤，无需在每个写点插桩）；
//!   define/undefine 由引擎置脏标记，app 帧轮询见脏即导出写盘。
//! - 加载：run_host 在 `Shared::default()` 后合并 config（纯字段赋值），
//!   运行时副作用（热键注册/窗口层级/步行范围）由既有帧轮询机制自然接管；
//!   define 在 `App::new` 创建引擎后导入。
//! - 写盘原子替换（.tmp → rename），坏文件/缺键一律保持默认值。

use crate::server::Shared;
use serde_json::{json, Value};
use std::path::PathBuf;

fn dir() -> PathBuf {
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    base.join("desktop-pet")
}

pub fn config_path() -> PathBuf {
    dir().join("config.json")
}

pub fn actions_path() -> PathBuf {
    dir().join("actions.json")
}

fn load(path: &std::path::Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn load_config() -> Option<Value> {
    load(&config_path())
}

pub fn save_config(v: &Value) {
    atomic_write(&config_path(), &v.to_string());
}

pub fn load_actions() -> Option<Value> {
    load(&actions_path())
}

pub fn save_actions(v: &Value) {
    atomic_write(&actions_path(), &v.to_string());
}

fn atomic_write(path: &std::path::Path, text: &str) {
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// f32 收 3 位小数再序列化：避免 1.3f32 落盘成 1.2999999523162842。
/// 注意必须先 as f64 再做乘除——在 f32 域算完再转，1.3f32 又会变回长尾巴。
fn r3(x: f32) -> f64 {
    (x as f64 * 1000.0).round() / 1000.0
}

fn hex_of(c: [f32; 3]) -> String {
    let ch = |v: f32| ((v.clamp(0.0, 1.0)) * 255.0).round() as u32;
    format!("#{:02x}{:02x}{:02x}", ch(c[0]), ch(c[1]), ch(c[2]))
}

fn color_of(hex: &str) -> Option<[f32; 3]> {
    let h = hex.strip_prefix('#')?;
    if h.len() != 6 {
        return None;
    }
    let b = u32::from_str_radix(h, 16).ok()?;
    Some([
        ((b >> 16) & 255) as f32 / 255.0,
        ((b >> 8) & 255) as f32 / 255.0,
        (b & 255) as f32 / 255.0,
    ])
}

/// 配置快照（调用方须已持有 Shared 锁）。autonomy（AI 运行态）/hotkey_ok/
/// toast 等瞬态字段不持久化。
pub fn shared_persist_json(s: &Shared) -> Value {
    let c = &s.colors;
    json!({
        "scheme": s.scheme,
        "scale": r3(s.scale),
        "anim_speed": r3(s.anim_speed),
        "auto_roam": s.auto_roam,
        "gravity": s.gravity,
        "follow": s.follow,
        "sound": s.sound,
        "click_through": s.click_through,
        "always_on_top": s.always_on_top,
        "auto_run": s.auto_run,
        "console_hotkey": s.console_hotkey,
        "long_hair": s.appearance.long_hair,
        "dress": s.appearance.dress,
        "roam_area": s
            .roam_area
            .map(|a| a.map(r3)),
        "colors": {
            "skin": hex_of(c.skin), "hair": hex_of(c.hair), "shirt": hex_of(c.shirt),
            "pants": hex_of(c.pants), "shoes": hex_of(c.shoes), "eye": hex_of(c.eye),
        },
    })
}

/// 启动合并：文件里的键逐个覆盖默认值；类型不符/缺键/坏值一律保持现状。
/// 不走 config_set——运行时副作用由帧轮询接管（热键在 resumed 读初值注册，
/// 层级/步行范围/scale 均有帧同步）。
pub fn apply_saved(s: &mut Shared, v: &Value) {
    let g = |k: &str| v.get(k);
    if let Some(x) = g("scheme").and_then(|x| x.as_u64()) {
        let i = (x as usize).min(crate::skins::all().len() - 1);
        s.scheme = i;
        // 皮肤预设三件套一起换：只回填索引的话 appearance/colors 停在
        // SCHEMES[0]——重启后 Glow 眼变 steve 圆眼实录。后面的 long_hair/
        // dress/colors 键仍会逐键覆盖，用户自定义不丢。
        s.colors = crate::skins::all()[i].colors;
        s.appearance = crate::skins::all()[i].appearance;
    }
    if let Some(x) = g("scale").and_then(|x| x.as_f64()) {
        s.scale = (x as f32).clamp(0.6, 1.6);
    }
    if let Some(x) = g("anim_speed").and_then(|x| x.as_f64()) {
        s.anim_speed = (x as f32).clamp(0.25, 3.0);
    }
    if let Some(x) = g("auto_roam").and_then(|x| x.as_bool()) {
        s.auto_roam = x;
    }
    if let Some(x) = g("gravity").and_then(|x| x.as_bool()) {
        s.gravity = x;
    }
    if let Some(x) = g("follow").and_then(|x| x.as_bool()) {
        s.follow = x;
    }
    if let Some(x) = g("sound").and_then(|x| x.as_bool()) {
        s.sound = x;
    }
    if let Some(x) = g("click_through").and_then(|x| x.as_bool()) {
        // 穿透受热键门控：文件里的值不直接生效，交给帧轮询的常规开启路径
        // （热键不可用时它会拒绝并提示，避免重启即死局）
        s.click_through = x && s.hotkey_ok;
    }
    if let Some(x) = g("always_on_top").and_then(|x| x.as_bool()) {
        s.always_on_top = x;
    }
    if let Some(x) = g("auto_run").and_then(|x| x.as_bool()) {
        // 只同步字段；注册表写入只在显式 config_set 时发生（用户手动删了
        // Run 键不应被启动静默写回）
        s.auto_run = x;
    }
    if let Some(x) = g("console_hotkey").and_then(|x| x.as_str()) {
        if crate::app::parse_hotkey(x).is_some() {
            s.console_hotkey = x.to_string();
        }
    }
    if let Some(x) = g("long_hair").and_then(|x| x.as_bool()) {
        s.appearance.long_hair = x;
    }
    if let Some(x) = g("dress").and_then(|x| x.as_bool()) {
        s.appearance.dress = x;
    }
    if let Some(a) = g("roam_area") {
        s.roam_area = match a {
            Value::Null => None,
            Value::Array(a) if a.len() == 4 => Some([
                a[0].as_f64().unwrap_or(0.0) as f32,
                a[1].as_f64().unwrap_or(0.0) as f32,
                a[2].as_f64().unwrap_or(800.0) as f32,
                a[3].as_f64().unwrap_or(600.0) as f32,
            ]),
            _ => None,
        };
    }
    if let Some(cols) = g("colors") {
        let set = |slot: &mut [f32; 3], key: &str| {
            if let Some(c) = cols.get(key).and_then(|x| x.as_str()).and_then(color_of) {
                *slot = c;
            }
        };
        set(&mut s.colors.skin, "skin");
        set(&mut s.colors.hair, "hair");
        set(&mut s.colors.shirt, "shirt");
        set(&mut s.colors.pants, "pants");
        set(&mut s.colors.shoes, "shoes");
        set(&mut s.colors.eye, "eye");
    }
}
