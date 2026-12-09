//! BUG-20261206-088 回归网：env overlay 槽位表（io.rs `env_slots`）。
//!
//! 两组不变量：
//! 1. **typed 保存不物化 env 钉住值**——内存 `Config` 由 `load_config` 产出
//!    （已叠 env overlay）时，任何 typed 保存（`ConfigStore::update` /
//!    `save_config` / Dashboard Value 回环）不得把 env 钉住值烤进
//!    config.json（旧形态：改一个无关键，全部钉住键落盘粘滞——
//!    `NEMESISBOT_SECURITY_ENABLED=false` 落盘后撤 env 安全仍关）。
//! 2. **raw 读面访问器与 overlay 镜像**——`env_pinned`（槽位表）与 lib.rs
//!    的 `env_*` / `resolve_*_raw` 对同一 env 输入给出同值
//!    （BUG-20261206-085 曾各写一份解析，键清单/值域两处漂移）。
//!
//! env 是进程级状态：全部用例持 `GLOBAL_STATE_LOCK`（lib.rs 单例，与既有
//! env 测试共用一把锁）+ Drop 守卫清场。

use super::GLOBAL_STATE_LOCK;
use crate::io::{self, SlotKind};
use crate::{Config, ConfigStore};

const FILE_LEVEL_JSON: &str = r#"{
  "agents": {"defaults": {
    "workspace": "D:/r4119-file-ws",
    "restrict_to_workspace": false,
    "llm": "file/model",
    "max_tokens": 1111,
    "temperature": 0.25,
    "max_tool_iterations": 77,
    "concurrent_request_mode": "queue",
    "queue_size": 3,
    "max_concurrent_turns": 2
  }},
  "channels": {"web": {"enabled": false, "host": "127.0.0.1", "port": 18080}},
  "gateway": {"host": "127.0.0.2", "port": 18790},
  "heartbeat": {"enabled": false, "interval": 7},
  "security": {"enabled": true, "level": "standard"},
  "forge": {"enabled": true},
  "session": {"dm_scope": "file-scope"},
  "user_profile": {"enabled": false}
}"#;

// SAFETY 注记：本文件全部 env 写窗口由 GLOBAL_STATE_LOCK 串行化。
fn set_env(key: &str, val: &str) {
    unsafe {
        std::env::set_var(key, val);
    }
}

fn clear_env(key: &str) {
    unsafe {
        std::env::remove_var(key);
    }
}

/// 构造时清场 + 钉住全部 19 键（两个 flag 键取「文件 true / env false」的
/// 反向钉住——粘滞最危险的方向），Drop 时清场。
struct Pins;
impl Pins {
    fn set_all() -> Self {
        clear_all();
        for slot in io::env_slots() {
            let v = match slot.key {
                io::env_keys::SECURITY_ENABLED | io::env_keys::FORGE_ENABLED => "false",
                k => pin_sample(slot.kind(), k),
            };
            set_env(slot.key, v);
        }
        Pins
    }
}
impl Drop for Pins {
    fn drop(&mut self) {
        clear_all();
    }
}

fn pin_sample(kind: SlotKind, key: &str) -> &'static str {
    let _ = key;
    match kind {
        SlotKind::Str => "env-r4119-str",
        SlotKind::Bool => "true",
        // 三态字段（BUG-20261207-021）：env 钉住只落 Some（显式意志）。
        SlotKind::BoolOpt => "true",
        SlotKind::Int => "424242",
        SlotKind::Temperature => "1.25",
    }
}

fn clear_all() {
    for slot in io::env_slots() {
        clear_env(slot.key);
    }
}

/// 只清场的守卫（不动 env 的用例用）。
struct Clean;
impl Clean {
    fn take() -> Self {
        clear_all();
        Clean
    }
}
impl Drop for Clean {
    fn drop(&mut self) {
        clear_all();
    }
}

fn write_file_level(path: &std::path::Path) {
    std::fs::write(path, FILE_LEVEL_JSON).unwrap();
}

// ---------------------------------------------------------------------------
// 不变量 1：typed 保存不物化 env 钉住值
// ---------------------------------------------------------------------------

/// 核心回归（profile.rs::set_config_enabled / ConfigStore::update 同形触发）：
/// env 全 19 键钉住 + 只改无关键（user_profile.enabled）→ 文件级值全部保持。
#[test]
fn typed_save_under_env_pins_keeps_file_level_values() {
    let _g = GLOBAL_STATE_LOCK.lock().unwrap();
    let _clean = Clean::take();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    write_file_level(&path);

    // 基线（无 env）——文件级真值。
    let before = crate::load_config(&path).unwrap();

    {
        let pins = Pins::set_all();
        let store = ConfigStore::load(&path).unwrap();
        // 内存生效值 = env（19 槽逐一）。
        {
            let handle = store.handle();
            let live = handle.read();
            for slot in io::env_slots() {
                assert_eq!(
                    Some(slot.value_of(&live)),
                    slot.pinned(),
                    "env 钉住键 {} 未生效",
                    slot.key
                );
            }
        }

        store
            .update(|c| {
                c.user_profile
                    .get_or_insert_with(crate::UserProfileConfig::default)
                    .enabled = true;
            })
            .unwrap();
        drop(pins);
    }

    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    // 高危方向抽查：env SECURITY=false / WEB_PORT=424242 / FORGE=false 不得落盘。
    assert_eq!(
        raw.pointer("/security/enabled"),
        Some(&serde_json::Value::Bool(true)),
        "NEMESISBOT_SECURITY_ENABLED=false 被烤进文件（粘滞：撤 env 安全仍关）"
    );
    assert_eq!(
        raw.pointer("/channels/web/port"),
        Some(&serde_json::Value::from(18080)),
        "NEMESISBOT_CHANNELS_WEB_PORT 被烤进文件"
    );
    assert_eq!(
        raw.pointer("/forge/enabled"),
        Some(&serde_json::Value::Bool(true)),
        "NEMESISBOT_FORGE_ENABLED=false 被烤进文件"
    );
    assert_eq!(
        raw.pointer("/agents/defaults/temperature"),
        Some(&serde_json::Value::from(0.25)),
        "NEMESISBOT_AGENTS_DEFAULTS_TEMPERATURE 被烤进文件"
    );
    assert_eq!(
        raw.pointer("/user_profile/enabled"),
        Some(&serde_json::Value::Bool(true)),
        "无关键（本次保存的真实意图）必须落盘"
    );

    // 逐槽：撤 env 后重载 == 保存前基线（文件级真值未被烤写）。
    let after = crate::load_config(&path).unwrap();
    for slot in io::env_slots() {
        assert_eq!(
            slot.value_of(&after),
            slot.value_of(&before),
            "钉住键 {} 的文件级值被改写",
            slot.key
        );
    }
}

/// 钉住键上的显式第三值 = 调用方意志，照落盘（运行期被 env 遮蔽，撤 env 后
/// 生效）。
#[test]
fn explicit_edit_on_pinned_key_lands_on_disk() {
    let _g = GLOBAL_STATE_LOCK.lock().unwrap();
    let _clean = Clean::take();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    write_file_level(&path);

    {
        let pins = Pins::set_all();
        let store = ConfigStore::load(&path).unwrap();
        store.update(|c| c.channels.web.port = 28081).unwrap();
        drop(pins);
    }
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        raw.pointer("/channels/web/port"),
        Some(&serde_json::Value::from(28081)),
        "显式改动必须落盘"
    );
    // 其余钉住键未被牵连。
    assert_eq!(
        raw.pointer("/gateway/port"),
        Some(&serde_json::Value::from(18790))
    );
}

/// Dashboard Value 回环（config.get → to_value → 改无关键 → from_value →
/// save）同样不得物化钉住值。
#[test]
fn dashboard_value_roundtrip_keeps_file_level_pinned_values() {
    let _g = GLOBAL_STATE_LOCK.lock().unwrap();
    let _clean = Clean::take();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    write_file_level(&path);

    let pins = Pins::set_all();
    let store = ConfigStore::load(&path).unwrap();
    let handle = store.handle();
    let mut v = serde_json::to_value(&*handle.read()).unwrap();
    v["user_profile"]["enabled"] = serde_json::Value::Bool(true);
    let mut cfg: Config = serde_json::from_value(v).unwrap();
    crate::save_config(&path, &mut cfg).unwrap();
    drop(pins);

    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        raw.pointer("/security/enabled"),
        Some(&serde_json::Value::Bool(true))
    );
    assert_eq!(
        raw.pointer("/channels/web/port"),
        Some(&serde_json::Value::from(18080))
    );
    assert_eq!(
        raw.pointer("/channels/web/enabled"),
        Some(&serde_json::Value::Bool(false))
    );
    assert_eq!(
        raw.pointer("/agents/defaults/llm"),
        Some(&serde_json::Value::from("file/model"))
    );
    assert_eq!(
        raw.pointer("/user_profile/enabled"),
        Some(&serde_json::Value::Bool(true)),
        "无关键（本次保存的真实意图）必须落盘"
    );
}

/// 无 env → strip 零效应：保存后各槽位与内存逐值相等（回归锁防 strip 误伤
/// 无 env 场景——绝大多数部署没有钉住）。
#[test]
fn save_without_env_pins_is_unchanged() {
    let _g = GLOBAL_STATE_LOCK.lock().unwrap();
    let _clean = Clean::take();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    write_file_level(&path);

    let before = crate::load_config(&path).unwrap();
    let store = ConfigStore::load(&path).unwrap();
    store
        .update(|c| {
            c.user_profile
                .get_or_insert_with(crate::UserProfileConfig::default)
                .enabled = true;
        })
        .unwrap();
    let after = crate::load_config(&path).unwrap();
    for slot in io::env_slots() {
        assert_eq!(
            slot.value_of(&after),
            slot.value_of(&before),
            "{}",
            slot.key
        );
    }
    assert!(after.user_profile.as_ref().is_some_and(|p| p.enabled));
}

/// 文件缺席（首次落盘）：文件级基线 = 出厂默认，env 值不得写入。
#[test]
fn save_with_env_pins_and_absent_file_restores_factory_level() {
    let _g = GLOBAL_STATE_LOCK.lock().unwrap();
    let _clean = Clean::take();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");

    // 出厂文件级真值（换一个不存在的路径取，避开待写路径）。
    let factory_path = dir.path().join("nonexistent.json");
    let factory = crate::load_config(&factory_path).unwrap();

    let pins = Pins::set_all();
    let mut cfg = crate::load_config(&path).unwrap();
    assert_eq!(
        Some(io::OverlayValue::Bool(false)),
        io::env_slots()
            .iter()
            .find(|s| s.key == io::env_keys::SECURITY_ENABLED)
            .map(|s| s.value_of(&cfg)),
        "env SECURITY=false 必须先生效于内存"
    );
    crate::save_config(&path, &mut cfg).unwrap();
    drop(pins);

    let reloaded = crate::load_config(&path).unwrap();
    for slot in io::env_slots() {
        assert_eq!(
            slot.value_of(&reloaded),
            slot.value_of(&factory),
            "钉住键 {} 落盘值偏离出厂文件级",
            slot.key
        );
    }
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    // 抽查值从 factory 派生（embedded/hardcoded default 内容不进断言）。
    assert_eq!(
        raw.pointer("/channels/web/port"),
        Some(&serde_json::Value::from(factory.channels.web.port)),
        "NEMESISBOT_CHANNELS_WEB_PORT 被烤进文件"
    );
    assert_eq!(
        raw.pointer("/security/enabled"),
        Some(&serde_json::Value::Bool(
            factory.security.as_ref().is_none_or(|s| s.enabled)
        )),
        "NEMESISBOT_SECURITY_ENABLED=false 被烤进文件"
    );
}

// ---------------------------------------------------------------------------
// 温度值域闸（SlotKind::Temperature）
// ---------------------------------------------------------------------------

/// NaN/inf/越域/非数/空串 = 不钉（NaN 经 typed 序列化会变 `null` 落盘，
/// 重载即拒启——088 的连锁根因）。
#[test]
fn temperature_env_domain_gate() {
    let _g = GLOBAL_STATE_LOCK.lock().unwrap();
    let _clean = Clean::take();
    let key = io::env_keys::AGENTS_TEMPERATURE;
    for bad in [
        "NaN",
        "inf",
        "-inf",
        "infinity",
        "2.5",
        "-0.1",
        "not-a-number",
        "",
    ] {
        set_env(key, bad);
        let mut cfg = Config::default();
        crate::apply_env_overrides(&mut cfg);
        assert_eq!(
            cfg.agents.defaults.temperature,
            crate::DEFAULT_TEMPERATURE,
            "env TEMPERATURE={bad:?} 不应钉住"
        );
        assert!(io::env_pinned(key).is_none(), "env TEMPERATURE={bad:?}");
        assert_eq!(
            crate::resolve_temperature(None),
            crate::DEFAULT_TEMPERATURE,
            "env TEMPERATURE={bad:?}"
        );
        clear_env(key);
    }
    for good in ["0", "2", "1.5"] {
        set_env(key, good);
        let mut cfg = Config::default();
        crate::apply_env_overrides(&mut cfg);
        let expect: f64 = good.parse().unwrap();
        assert_eq!(cfg.agents.defaults.temperature, expect);
        assert_eq!(crate::resolve_temperature(None), expect);
        clear_env(key);
    }
}

/// NaN 链端到端：env TEMPERATURE=NaN 时保存，文件里不得出现
/// `temperature: null`（旧形态会让重载拒启）。
#[test]
fn temperature_env_nan_not_baked_on_save() {
    let _g = GLOBAL_STATE_LOCK.lock().unwrap();
    let _clean = Clean::take();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    write_file_level(&path);

    set_env(io::env_keys::AGENTS_TEMPERATURE, "NaN");
    let mut cfg = crate::load_config(&path).unwrap();
    assert_eq!(
        cfg.agents.defaults.temperature, 0.25,
        "NaN 不钉，文件值生效"
    );
    crate::save_config(&path, &mut cfg).unwrap();
    clear_env(io::env_keys::AGENTS_TEMPERATURE);

    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        raw.pointer("/agents/defaults/temperature"),
        Some(&serde_json::Value::from(0.25)),
        "不得写出 temperature: null"
    );
    // 重载成功（null 会直接拒启）。
    crate::load_config(&path).unwrap();
}

// ---------------------------------------------------------------------------
// 不变量 2：raw 读面访问器与槽位表镜像
// ---------------------------------------------------------------------------

/// 全 19 键钉住 → typed overlay 值 == 表钉住值；lib.rs 访问器/resolver 与表
/// 同值（BUG-20261206-085 曾各写一份解析，镜像漂移在此锁死）。
#[test]
fn raw_accessors_mirror_slot_table() {
    let _g = GLOBAL_STATE_LOCK.lock().unwrap();
    let _clean = Clean::take();
    let pins = Pins::set_all();

    let mut typed = Config::default();
    crate::apply_env_overrides(&mut typed);
    for slot in io::env_slots() {
        let pinned = slot.pinned().expect("已设键必须钉住");
        assert_eq!(
            slot.value_of(&typed),
            pinned,
            "overlay 与表漂移: {}",
            slot.key
        );
    }

    assert_eq!(crate::env_web_enabled(), Some(true));
    assert_eq!(crate::env_web_host().as_deref(), Some("env-r4119-str"));
    assert_eq!(crate::env_web_port(), Some(424242));
    assert_eq!(crate::env_agents_max_tokens(), Some(424242));
    assert_eq!(crate::env_agents_max_tool_iterations(), Some(424242));
    assert_eq!(
        crate::env_default_llm_ref().as_deref(),
        Some("env-r4119-str")
    );
    assert_eq!(crate::resolve_default_llm_ref(None), "env-r4119-str");
    assert_eq!(crate::env_forge_enabled(), Some(false));
    assert!(!crate::resolve_forge_enabled_raw(None));
    assert!(
        !crate::resolve_security_enabled_raw(None),
        "env SECURITY=false 必须压过段缺席缺省 true"
    );
    assert!(crate::resolve_restrict_to_workspace_raw(None));
    assert_eq!(crate::resolve_temperature(None), 1.25);

    drop(pins);
    // 撤钉 → 访问器 None / 回落文件缺省。
    assert_eq!(crate::env_default_llm_ref(), None);
    assert_eq!(crate::resolve_default_llm_ref(None), "");
    assert_eq!(crate::env_web_port(), None);
    assert!(
        crate::resolve_security_enabled_raw(None),
        "段缺席 → 缺省 true"
    );
}

/// 不可识别布尔 / 空串 = 不钉（访问器与 overlay 同政策）。
#[test]
fn unparseable_and_empty_values_do_not_pin() {
    let _g = GLOBAL_STATE_LOCK.lock().unwrap();
    let _clean = Clean::take();
    set_env(io::env_keys::WEB_ENABLED, "maybe");
    assert_eq!(crate::env_web_enabled(), None);
    assert!(io::env_pinned(io::env_keys::WEB_ENABLED).is_none());
    clear_env(io::env_keys::WEB_ENABLED);

    set_env(io::env_keys::WEB_PORT, "");
    assert_eq!(crate::env_web_port(), None);
    clear_env(io::env_keys::WEB_PORT);

    set_env(io::env_keys::AGENTS_LLM, "");
    assert_eq!(crate::env_default_llm_ref(), None);
    assert_eq!(crate::resolve_default_llm_ref(None), "");
    clear_env(io::env_keys::AGENTS_LLM);

    set_env(io::env_keys::AGENTS_TEMPERATURE, "abc");
    assert!(io::env_pinned(io::env_keys::AGENTS_TEMPERATURE).is_none());
    clear_env(io::env_keys::AGENTS_TEMPERATURE);
}

// ---------------------------------------------------------------------------
// BUG-20261207-011 + BUG-20261207-021：键缺席联动键防物化。011 用落盘剥键
// 打补丁，但 typed bool 无法区分「缺席」与「显式 default 值」，剥键把显式
// default 意志一并吞掉（021 根因）；021 起两字段改三态 `Option<bool>` +
// skip_serializing_if——None=键缺席天然不落盘、Some=显式意志天然落盘，
// 读写两侧无补丁层。以下两测试钉三态语义的全部四象限。
// ---------------------------------------------------------------------------

/// 缺席基线（无 agents.defaults / executor 段）+ 保存无关键：`None` 字段
/// skip 序列化 → 联动键保持缺席形态，resolver 联动仍活。
#[test]
fn typed_save_preserves_absence_of_tier_linked_keys() {
    let _g = GLOBAL_STATE_LOCK.lock().unwrap();
    let _clean = Clean::take();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, r#"{"security": {"level": "off"}}"#).unwrap();

    let store = ConfigStore::load(&path).unwrap();
    store
        .update(|c| {
            c.user_profile
                .get_or_insert_with(crate::UserProfileConfig::default)
                .enabled = true;
        })
        .unwrap();

    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        raw.pointer("/agents/defaults/restrict_to_workspace"),
        None,
        "restrict_to_workspace 不得被 serde default true 物化（off 档联动依赖缺席）"
    );
    assert_eq!(
        raw.pointer("/executor/enabled"),
        None,
        "executor.enabled 不得被 serde default false 物化（档位查表依赖缺席）"
    );
    assert!(!crate::resolve_restrict_to_workspace_raw(Some(&raw)));
    assert!(!crate::resolve_executor_enabled(Some(&raw)));
    assert_eq!(
        raw.pointer("/user_profile/enabled"),
        Some(&serde_json::Value::Bool(true)),
        "无关键（本次保存的真实意图）必须落盘"
    );

    // strict 档：缺席 → 查表开（缺席形态在 strict 下同样保持 + 联动活）。
    std::fs::write(&path, r#"{"security": {"level": "strict"}}"#).unwrap();
    let store = ConfigStore::load(&path).unwrap();
    store.update(|_| {}).unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(raw.pointer("/executor/enabled"), None);
    assert!(
        crate::resolve_executor_enabled(Some(&raw)),
        "strict 档 executor.enabled 缺席 → 查表开（物化 false 会静默关闭执行体分离）"
    );
}

/// 对偶面（021 补齐 011 漏钉臂）：显式意志照落盘——**包括显式值 ==default**
/// （typed bool 时代被 011 剥键吞掉的形态）：strict 缺席基线上显式
/// `enabled=Some(false)` 必须落显式 false 并让 resolver 读到 false（不得被
/// 档位查表顶掉）；off 缺席基线上显式 `restrict=Some(true)` 同理。
#[test]
fn typed_save_explicit_linked_key_values_land() {
    let _g = GLOBAL_STATE_LOCK.lock().unwrap();
    let _clean = Clean::take();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    std::fs::write(&path, r#"{"security": {"level": "off"}}"#).unwrap();

    let store = ConfigStore::load(&path).unwrap();
    store
        .update(|c| {
            c.agents.defaults.restrict_to_workspace = Some(false); // 缺席基线 + 显式 false（≠default true）
            c.executor.get_or_insert_with(Default::default).enabled = Some(true); // 缺席基线 + 显式 true（≠default 查表关）
        })
        .unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        raw.pointer("/agents/defaults/restrict_to_workspace"),
        Some(&serde_json::Value::Bool(false)),
        "显式 false（≠default true）照落盘"
    );
    assert_eq!(
        raw.pointer("/executor/enabled"),
        Some(&serde_json::Value::Bool(true)),
        "显式 true 照落盘"
    );

    // 021 核心回归臂：缺席基线 + 显式值 ==default —— strict 档显式
    // enabled=false 必须落盘生效（档位是起点不是锁死）。
    std::fs::write(&path, r#"{"security": {"level": "strict"}}"#).unwrap();
    let store = ConfigStore::load(&path).unwrap();
    store
        .update(|c| {
            c.executor.get_or_insert_with(Default::default).enabled = Some(false);
        })
        .unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        raw.pointer("/executor/enabled"),
        Some(&serde_json::Value::Bool(false)),
        "strict 档显式 false（==表查 true 的反面）必须落显式键——剥键即静默重开"
    );
    assert!(
        !crate::resolve_executor_enabled(Some(&raw)),
        "strict 档显式 false 经 resolver 必须读到 false（Some 意志永远生效）"
    );

    // 021 核心回归臂（对偶）：off 档遗留 config 显式 restrict=true 必须落盘
    // 生效（安全边界静默丢失 = 021 触发链原案）。
    std::fs::write(&path, r#"{"security": {"level": "off"}}"#).unwrap();
    let store = ConfigStore::load(&path).unwrap();
    store
        .update(|c| {
            c.agents.defaults.restrict_to_workspace = Some(true);
        })
        .unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        raw.pointer("/agents/defaults/restrict_to_workspace"),
        Some(&serde_json::Value::Bool(true)),
        "off 档显式 true（==serde default）必须落显式键——剥键即静默丢失围栏"
    );
    assert!(
        crate::resolve_restrict_to_workspace_raw(Some(&raw)),
        "off 档显式 true 经 resolver 必须读到 true"
    );

    // 基线已有键（==default true）→ 保持显式形态不降级为缺席。
    std::fs::write(
        &path,
        r#"{"agents": {"defaults": {"restrict_to_workspace": true}}}"#,
    )
    .unwrap();
    let store = ConfigStore::load(&path).unwrap();
    store.update(|_| {}).unwrap();
    let raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        raw.pointer("/agents/defaults/restrict_to_workspace"),
        Some(&serde_json::Value::Bool(true)),
        "基线已有键保持显式形态（Some 保真回写）"
    );
}
