//! config_watch 纯逻辑测试：`current_max_tokens_override` 的 u32 值域防护。
//!
//! per-model `max_output_tokens` 是 JSON 直读 i64（resolver 家族契约：值
//! 原样透传），消费侧 `ChatOptions.max_tokens` 是 `Option<u32>`——裸 `as`
//! 会把 -1 回绕成 4294967291，每轮请求带巨值 max_tokens 打爆 provider
//! 400。修复后：值域外的坏值按缺席处理（None → 调用方回落 8192 默认）。
//!
//! 独立测试文件（生产文件只保留声明行，仓库 2026-08-25 纪律）；provider
//! 桩自建（loop/tests.rs 的辅助模块私有，与 length_escalation_tests 同先例）。

use super::*;
use async_trait::async_trait;

fn cw_config() -> AgentConfig {
    AgentConfig {
        model: "test-model".to_string(),
        system_prompt: None,
        system_prompt_split: None,
        max_turns: 5,
        tools: vec![],
        models: std::collections::HashMap::new(),
        tool_fence_profession: None,
    }
}

struct NoopProvider;

#[async_trait]
impl LlmProvider for NoopProvider {
    async fn chat(
        &self,
        _model: &str,
        _messages: Vec<LlmMessage>,
        _options: Option<crate::types::ChatOptions>,
        _tools: Vec<crate::types::ToolDefinition>,
    ) -> Result<LlmResponse, String> {
        Err("not used".to_string())
    }
}

/// 带 config.json 的 loop（TempDir 须与 loop 同寿命，返回持有）。
fn loop_with_config(cfg: serde_json::Value) -> (tempfile::TempDir, Arc<AgentLoop>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.json");
    std::fs::write(&path, serde_json::to_string(&cfg).unwrap()).unwrap();
    let loop_ = Arc::new(AgentLoop::new(Box::new(NoopProvider), cw_config()));
    loop_.set_config_path(path);
    (dir, loop_)
}

fn override_of(loop_: &AgentLoop, alias: &str) -> Option<u32> {
    loop_.current_max_tokens_override(Some(alias))
}

/// BUG-20261206-085：`current_*` 族读 env（进程全局状态）。env 用例与本文件
/// 既有「无 env」断言共用一把模块锁串行化 + 入口清场，防并行互踩。
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn env_clear_085() {
    for k in [
        "NEMESISBOT_AGENTS_DEFAULTS_MAX_TOKENS",
        "NEMESISBOT_AGENTS_DEFAULTS_TEMPERATURE",
        "NEMESISBOT_AGENTS_DEFAULTS_MAX_TOOL_ITERATIONS",
    ] {
        // SAFETY: env 写窗口由 ENV_LOCK 串行化。
        unsafe {
            std::env::remove_var(k);
        }
    }
}

#[test]
fn valid_value_passthrough() {
    let _env = ENV_LOCK.lock().unwrap();
    env_clear_085();
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [
            {"model": "m/ok", "model_name": "m-ok", "max_output_tokens": 1234}
        ]
    }));
    assert_eq!(override_of(&loop_, "m-ok"), Some(1234));
}

#[test]
fn negative_value_treated_as_absent_not_wrapped() {
    let _env = ENV_LOCK.lock().unwrap();
    env_clear_085();
    // 修复前：-1i64 as u32 = 4294967291 → 每轮请求带巨值 max_tokens。
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [
            {"model": "m/neg", "model_name": "m-neg", "max_output_tokens": -1}
        ]
    }));
    assert_eq!(override_of(&loop_, "m-neg"), None);
}

#[test]
fn zero_value_treated_as_absent_reaches_default_fallback() {
    let _env = ENV_LOCK.lock().unwrap();
    env_clear_085();
    // resolver 层补 `.filter(>0)` 前穿透——try_from(0)=Ok(0)
    // 是值域内合法值，unwrap_or(DEFAULT) 不触发 → 请求体 max_tokens: 0 →
    // provider 400（要求 ≥1）。修复后 0 按缺席处理，调用方回落 64K 默认。
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [
            {"model": "m/zero", "model_name": "m-zero", "max_output_tokens": 0}
        ]
    }));
    assert_eq!(override_of(&loop_, "m-zero"), None);
}

#[test]
fn over_u32_value_treated_as_absent_not_truncated() {
    let _env = ENV_LOCK.lock().unwrap();
    env_clear_085();
    // 修复前：99_999_999_999i64 as u32 高位截断成无意义小值。
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [
            {"model": "m/big", "model_name": "m-big",
             "max_output_tokens": 99_999_999_999i64}
        ]
    }));
    assert_eq!(override_of(&loop_, "m-big"), None);
}

#[test]
fn absent_key_still_none() {
    let _env = ENV_LOCK.lock().unwrap();
    env_clear_085();
    // 对照：键缺席 = None（resolver 家族语义不受影响）。
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [
            {"model": "m/plain", "model_name": "m-plain"}
        ]
    }));
    assert_eq!(override_of(&loop_, "m-plain"), None);
}

// ---- G3（2026-11-09）：会话级强度 override（chat.set_effort 链路后端）----

#[test]
fn session_effort_set_get_clear() {
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [{"model": "m/plain", "model_name": "m-plain"}]
    }));
    // 未设置 = None（前端下拉显示「默认」）。
    assert_eq!(loop_.session_effort("web:s1"), None);
    // 设置 → 读回。
    loop_.set_session_effort("web:s1", Some("high".to_string()));
    assert_eq!(loop_.session_effort("web:s1"), Some("high".to_string()));
    // 清除（null 语义）→ 回落 None。
    loop_.set_session_effort("web:s1", None);
    assert_eq!(loop_.session_effort("web:s1"), None);
}

#[test]
fn session_effort_isolated_by_key() {
    // 会话隔离（用户拍板语义）：s1 设 off 不牵连 s2。
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [{"model": "m/plain", "model_name": "m-plain"}]
    }));
    loop_.set_session_effort("web:s1", Some("off".to_string()));
    loop_.set_session_effort("web:s2", Some("high".to_string()));
    assert_eq!(loop_.session_effort("web:s1"), Some("off".to_string()));
    assert_eq!(loop_.session_effort("web:s2"), Some("high".to_string()));
    assert_eq!(loop_.session_effort("web:s3"), None);
}

#[test]
fn session_effort_accepts_extended_tiers() {
    // 7 档值域扩档（2026-11-09）：override 是字符串直存，新档（minimal/
    // xhigh/max）零 loop 改动即生效——值域校验收口在 WSAPI 入口层。
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [{"model": "m/plain", "model_name": "m-plain"}]
    }));
    for tier in ["minimal", "xhigh", "max"] {
        loop_.set_session_effort("web:s1", Some(tier.to_string()));
        assert_eq!(loop_.session_effort("web:s1"), Some(tier.to_string()));
    }
}

#[test]
fn session_effort_priority_over_config() {
    // 取值优先级（run_loop chat_opts 组装同式）：会话 override > config
    // 模型级 reasoning_effort。s1 有 override → off；s2 无 → config 的 high；
    // 清除后回落 config 值。
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [
            {"model": "m/glm", "model_name": "test-model", "reasoning_effort": "high"}
        ]
    }));
    let effective = |lk: &AgentLoop, key: &str| {
        lk.session_effort(key)
            .or_else(|| lk.current_reasoning_effort_override(None))
    };
    loop_.set_session_effort("web:s1", Some("off".to_string()));
    assert_eq!(effective(&loop_, "web:s1"), Some("off".to_string()));
    assert_eq!(effective(&loop_, "web:s2"), Some("high".to_string()));
    loop_.set_session_effort("web:s1", None);
    assert_eq!(effective(&loop_, "web:s1"), Some("high".to_string()));
}

#[test]
fn session_effort_map_is_bounded() {
    // BUG-20261113-170：会话键控有界纪律（与 compact_state/summarizing
    // 同约定）。写入是显式 per-session 动作，此前完全无驱逐。超限后
    // 整体 clear——被清会话回落 config 模型级值（无不变量破坏），触发
    // clear 的本次写入照常生效；overwrite 已有键不触发 clear。
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [{"model": "m/plain", "model_name": "m-plain"}]
    }));
    let max = super::compact::SESSION_STATE_MAX_ENTRIES;
    for i in 0..=max {
        loop_.set_session_effort(&format!("web:s{i}"), Some("high".to_string()));
    }
    assert_eq!(
        loop_.session_effort("web:s0"),
        Some("high".to_string()),
        "恰好在界限上（len == MAX+1）还不 clear——与 compact_state 同形态"
    );
    loop_.set_session_effort("web:overflow", Some("off".to_string()));
    assert_eq!(
        loop_.session_effort("web:s0"),
        None,
        "超限写入触发 clear，旧键全部回落"
    );
    assert_eq!(
        loop_.session_effort("web:overflow"),
        Some("off".to_string()),
        "触发 clear 的本次写入正常生效"
    );
    loop_.set_session_effort("web:overflow", Some("low".to_string()));
    assert_eq!(
        loop_.session_effort("web:overflow"),
        Some("low".to_string()),
        "overwrite 已有键不触发 clear"
    );
}

// --- BUG-20261108-030：外层包裹超时跟随 provider 请求超时（超时阶梯
// 纪律：外层必须大于内层）。显式配置直接采信（含 0=关）——用户预算
// 意志优先；缺省跟随活跃模型 per-model timeout + 30s 余量。 ---

#[test]
fn provider_call_timeout_follows_per_model_timeout_plus_margin() {
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [
            {"model": "slow/big", "model_name": "slow-big", "timeout_secs": 900}
        ]
    }));
    loop_.set_active_model("slow-big");
    assert_eq!(loop_.current_provider_call_timeout_secs(), 930);
}

#[test]
fn provider_call_timeout_alias_timeout_key_same_semantics() {
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [
            {"model": "slow/alias", "model_name": "slow-alias", "timeout": 700}
        ]
    }));
    loop_.set_active_model("slow-alias");
    assert_eq!(loop_.current_provider_call_timeout_secs(), 730);
}

#[test]
fn provider_call_timeout_default_follows_lane_default_plus_margin() {
    // 条目无 per-model timeout（= lane 默认 600）→ 外层 630。旧恒 480
    // 低于内层 600：480~600s 的诚实慢响应被外层误杀、per-model 放宽被
    // 静默截断。
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [
            {"model": "plain/x", "model_name": "plain-x"}
        ]
    }));
    loop_.set_active_model("plain-x");
    assert_eq!(loop_.current_provider_call_timeout_secs(), 630);
}

#[test]
fn provider_call_timeout_explicit_config_wins_over_following() {
    // 显式配置（含低于内层的值）直接采信——用户预算意志优先
    //（与 tier `model_tier != auto` 直接采信同哲学）。
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "agents": {"defaults": {"provider_call_timeout_secs": 60}},
        "model_list": [
            {"model": "slow/big", "model_name": "slow-big", "timeout_secs": 900}
        ]
    }));
    loop_.set_active_model("slow-big");
    assert_eq!(loop_.current_provider_call_timeout_secs(), 60);
}

#[test]
fn provider_call_timeout_explicit_zero_disables() {
    // 0 = 关闭超时（旧行为），显式 0 优先于跟随。
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "agents": {"defaults": {"provider_call_timeout_secs": 0}},
        "model_list": [
            {"model": "slow/big", "model_name": "slow-big", "timeout_secs": 900}
        ]
    }));
    loop_.set_active_model("slow-big");
    assert_eq!(loop_.current_provider_call_timeout_secs(), 0);
}

#[test]
fn provider_lane_default_double_write_is_pinned() {
    // PROVIDER_LANE_DEFAULT_TIMEOUT_SECS 与 nemesis_providers::factory::
    // DEFAULT_TIMEOUT_SECS（超时阶梯最内层真相源）是刻意双写——providers
    // 是 dev-dep，lib 代码不可引用。factory 值变化必须同步本侧，否则
    // 外层兜底与内层 lane 默认阶梯错位（外层 < 内层旧形态复发）。
    assert_eq!(
        crate::r#loop::rate_limit::PROVIDER_LANE_DEFAULT_TIMEOUT_SECS,
        nemesis_providers::factory::DEFAULT_TIMEOUT_SECS
    );
}

// mark_effort_probe_stale_at ------------------------------------------------
// effort 探针保鲜层③（2026-11-09）：真实使用 400 → effort_probe.stale
// 标记。自由函数核直测（不必造 AgentLoop）。

fn stale_write_config(dir: &std::path::Path, body: &str) -> std::path::PathBuf {
    let p = dir.join("config.json");
    std::fs::write(&p, body).unwrap();
    p
}

#[test]
fn stale_marks_target_entry_with_probe() {
    let dir = tempfile::tempdir().unwrap();
    let path = stale_write_config(
        dir.path(),
        r#"{
        "model_list": [
            { "model_name": "m1", "model": "x/y", "effort_probe": { "accepted": ["low"], "control": "strict" } },
            { "model_name": "m2", "model": "x/y", "effort_probe": { "accepted": ["high"], "control": "strict" } }
        ]
    }"#,
    );
    crate::r#loop::config_watch::mark_effort_probe_stale_at(&path, "m1");
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        cfg["model_list"][0]["effort_probe"]["stale"], true,
        "目标条目被标"
    );
    assert_eq!(
        cfg["model_list"][0]["effort_probe"]["accepted"],
        serde_json::json!(["low"]),
        "其余字段保留"
    );
    assert!(
        cfg["model_list"][1]["effort_probe"]
            .as_object()
            .unwrap()
            .get("stale")
            .is_none(),
        "兄弟条目不动"
    );
}

#[test]
fn stale_mark_is_idempotent() {
    let dir = tempfile::tempdir().unwrap();
    let path = stale_write_config(
        dir.path(),
        r#"{ "model_list": [ { "model_name": "m1", "effort_probe": { "accepted": [], "stale": true } } ] }"#,
    );
    let before = std::fs::read_to_string(&path).unwrap();
    crate::r#loop::config_watch::mark_effort_probe_stale_at(&path, "m1");
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(before, after, "已 stale = 不重写盘（幂等）");
}

#[test]
fn stale_no_probe_record_is_noop() {
    let dir = tempfile::tempdir().unwrap();
    let path = stale_write_config(
        dir.path(),
        r#"{ "model_list": [ { "model_name": "m1", "model": "x/y" } ] }"#,
    );
    let before = std::fs::read_to_string(&path).unwrap();
    crate::r#loop::config_watch::mark_effort_probe_stale_at(&path, "m1");
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(before, after, "无 effort_probe = 无可失效判定，不写盘");
}

#[test]
fn stale_missing_file_and_missing_name_no_panic() {
    let dir = tempfile::tempdir().unwrap();
    let ghost = dir.path().join("nope.json");
    crate::r#loop::config_watch::mark_effort_probe_stale_at(&ghost, "m1"); // 文件缺 → 静默
    let path = stale_write_config(dir.path(), r#"{ "model_list": [] }"#);
    crate::r#loop::config_watch::mark_effort_probe_stale_at(&path, "ghost"); // 名缺 → 静默
    let after = std::fs::read_to_string(&path).unwrap();
    assert!(after.contains(r#""model_list": []"#), "内容不变");
}

#[test]
fn stale_mark_holds_config_write_lock() {
    // 锁参与证明（BUG-20261110-043 回归锁）：mark 的 RMW 必须持
    // config_write_lock——否则与 dashboard 保存 / 探针重写交错丢更新。
    // 主线程先持锁，mark 线程必须被挡住（文件不动）；释放后 mark 才落盘。
    let dir = tempfile::tempdir().unwrap();
    let path = stale_write_config(
        dir.path(),
        r#"{ "model_list": [ { "model_name": "m1", "effort_probe": { "accepted": ["low"] } } ] }"#,
    );
    let guard = nemesis_config::config_write_lock();
    let p = path.clone();
    let handle = std::thread::spawn(move || {
        crate::r#loop::config_watch::mark_effort_probe_stale_at(&p, "m1");
    });
    std::thread::sleep(std::time::Duration::from_millis(150));
    let blocked = std::fs::read_to_string(&path).unwrap();
    assert!(
        !blocked.contains("stale"),
        "持锁期间 mark 不得落盘（无锁形态 = 回归）"
    );
    drop(guard);
    handle.join().unwrap();
    let after = std::fs::read_to_string(&path).unwrap();
    let cfg: serde_json::Value = serde_json::from_str(&after).unwrap();
    assert_eq!(cfg["model_list"][0]["effort_probe"]["stale"], true);
}

#[test]
fn stale_mark_concurrent_all_models_survive() {
    // 并发 marks 互不吞：N 线程各标一个模型，锁串行化后全部在案——
    // 无锁 RMW 的读旧快照回写会丢掉部分标记。
    let dir = tempfile::tempdir().unwrap();
    let entries: Vec<String> = (0..8)
        .map(|i| format!(r#"{{ "model_name": "m{i}", "effort_probe": {{ "accepted": [] }} }}"#))
        .collect();
    let path = stale_write_config(
        dir.path(),
        &format!(r#"{{ "model_list": [{}] }}"#, entries.join(",")),
    );
    let mut handles = Vec::new();
    for i in 0..8 {
        let p = path.clone();
        handles.push(std::thread::spawn(move || {
            crate::r#loop::config_watch::mark_effort_probe_stale_at(&p, &format!("m{i}"));
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    let marked = cfg["model_list"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["effort_probe"]["stale"] == true)
        .count();
    assert_eq!(
        marked, 8,
        "8 个并发标记必须全部存活（丢任何一个 = 无锁回写回归）"
    );
}

// 2026-11-10 live 冒烟抓出的时序缝回归锁 -------------------------------

#[test]
fn effort_reader_sees_autofix_after_republish() {
    // C 自动修正写盘后，effort 读者必须经 check_config_reload 见到新值。
    // 修复前 turn 开始的 chat_opts 读的是旧代——探测修了 config、请求仍
    // 发旧档位（多花一轮 400+剥键，B 还会在已修对的配置上误标 stale）。
    let (dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [
            {"model": "test-model", "model_name": "test-model", "reasoning_effort": "minimal"}
        ]
    }));
    // 绑定即发布（set_config_path force）——现行代 = minimal。
    assert_eq!(
        loop_.current_reasoning_effort_override(None),
        Some("minimal".to_string()),
        "绑定后现行代承载初始档位"
    );

    // C 自动修正：盘上 raw 改档（模拟 apply_effort_autofix 的写盘面）。
    let path = dir.path().join("config.json");
    let mut raw: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    raw["model_list"][0]["reasoning_effort"] = serde_json::json!("low");
    std::fs::write(&path, serde_json::to_string(&raw).unwrap()).unwrap();

    // 修复点：turn 开始的对账发布（run_loop TurnState 构造前新增）。
    loop_.check_config_reload();
    assert_eq!(
        loop_.current_reasoning_effort_override(None),
        Some("low".to_string()),
        "写盘 + 对账发布后 effort 读者必须见新档位"
    );
}

// BUG-20261115-036 回归锁：记事本「带 BOM 的 UTF-8」保存的 config.json——
// effort 探针保鲜层两个助手旧形态裸 `read_to_string` → BOM → parse 失败 →
// stale 标记静默不落盘 / accepted 建议静默消失。read_config_string 剥 BOM
// 后照常解析（BUG-20261103-334 同族）。
#[test]
fn stale_mark_and_accepted_read_tolerate_bom_config() {
    let dir = tempfile::tempdir().unwrap();
    let path = stale_write_config(
        dir.path(),
        "\u{feff}{ \"model_list\": [ { \"model_name\": \"m1\", \"effort_probe\": { \"accepted\": [\"low\"] } } ] }",
    );
    // 读臂：BOM config → accepted 照常读出。
    let accepted = crate::r#loop::config_watch::effort_probe_accepted_at(&path, "m1");
    assert_eq!(
        accepted,
        Some(vec!["low".to_string()]),
        "BOM config 的 effort_probe.accepted 必须可读"
    );
    // 写臂：BOM config → stale 标记照常落盘。
    crate::r#loop::config_watch::mark_effort_probe_stale_at(&path, "m1");
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        cfg["model_list"][0]["effort_probe"]["stale"], true,
        "BOM config 的 stale 标记必须落盘"
    );
}

// BUG-20261204-023：current_temperature 世代读包装（agents.defaults.temperature
// → resolve_temperature 单源），主循环 chat_opts 与集群续行共用。

#[test]
fn temperature_reader_follows_config_value() {
    let _env = ENV_LOCK.lock().unwrap();
    env_clear_085();
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "agents": {"defaults": {"temperature": 0.3}}
    }));
    assert!(
        (loop_.current_temperature() - 0.3).abs() < 1e-6,
        "显式 temperature=0.3 必须被世代读读到"
    );
}

#[test]
fn temperature_reader_defaults_when_key_absent() {
    let _env = ENV_LOCK.lock().unwrap();
    env_clear_085();
    let (_dir, loop_) = loop_with_config(serde_json::json!({}));
    let got = loop_.current_temperature();
    let want = nemesis_config::DEFAULT_TEMPERATURE as f32;
    assert!(
        (got - want).abs() < 1e-6,
        "缺键 = 缺省 {}（接活前主循环硬编码同值，零漂移）",
        want
    );
}

// ---- BUG-20261206-085：env overlay 进世代快照读（raw 读面消费点）----
// env overlay 只进 typed Config；世代快照读 raw 的消费点若不经 env 访问器，
// env 显式设置会被静默无视（部署意志丢失）。

#[test]
fn env_max_tokens_is_intermediate_fallback_level() {
    let _env = ENV_LOCK.lock().unwrap();
    env_clear_085();
    // SAFETY: env 写窗口由 ENV_LOCK 串行化。
    unsafe {
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_MAX_TOKENS", "5555");
    }

    // per-model 仍最高（env 是中间级，不顶掉条目级）。
    let (_d1, loop1) = loop_with_config(serde_json::json!({
        "model_list": [{"model": "m/ok", "model_name": "m-ok", "max_output_tokens": 1234}]
    }));
    assert_eq!(override_of(&loop1, "m-ok"), Some(1234), "per-model > env");

    // 无 per-model：env > agents.defaults.max_tokens（旧实现中间级死键）。
    let (_d2, loop2) = loop_with_config(serde_json::json!({
        "agents": {"defaults": {"max_tokens": 777}}
    }));
    assert_eq!(
        loop2.current_max_tokens_override(None),
        Some(5555),
        "env > 文件缺省键"
    );

    // 无世代（standalone）：env 直达。
    let loop3 = Arc::new(AgentLoop::new(Box::new(NoopProvider), cw_config()));
    assert_eq!(
        loop3.current_max_tokens_override(None),
        Some(5555),
        "无代 = env 独臂生效"
    );

    // 撤 env → 文件缺省键接上（env 是可撤的中间级，不是顶掉文件）。
    // SAFETY: env 写窗口由 ENV_LOCK 串行化。
    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_MAX_TOKENS");
    }
    assert_eq!(
        loop2.current_max_tokens_override(None),
        Some(777),
        "撤 env 回文件键"
    );
}

#[test]
fn env_max_tokens_nonpositive_or_unparseable_is_absent() {
    let _env = ENV_LOCK.lock().unwrap();
    env_clear_085();
    let (_d, loop_) = loop_with_config(serde_json::json!({
        "agents": {"defaults": {"max_tokens": 777}}
    }));
    // SAFETY: env 写窗口由 ENV_LOCK 串行化。
    unsafe {
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_MAX_TOKENS", "0");
    }
    assert_eq!(
        loop_.current_max_tokens_override(None),
        Some(777),
        "env ≤0 = 中间级缺席（值域闸与文件键同口径）"
    );
    unsafe {
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_MAX_TOKENS", "abc");
    }
    assert_eq!(
        loop_.current_max_tokens_override(None),
        Some(777),
        "env 非数 = 缺席"
    );
    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_MAX_TOKENS");
    }
}

#[test]
fn env_max_tool_iterations_wins_over_file_and_over_u32_ignored() {
    let _env = ENV_LOCK.lock().unwrap();
    env_clear_085();
    // SAFETY: env 写窗口由 ENV_LOCK 串行化。
    unsafe {
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_MAX_TOOL_ITERATIONS", "42");
    }
    let (_d, loop_) = loop_with_config(serde_json::json!({
        "agents": {"defaults": {"max_tool_iterations": 10}}
    }));
    assert_eq!(
        loop_.current_max_tool_iterations(),
        Some(42),
        "env > 文件键"
    );
    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_MAX_TOOL_ITERATIONS");
    }
    assert_eq!(
        loop_.current_max_tool_iterations(),
        Some(10),
        "撤 env → 文件键"
    );

    // >u32::MAX 的 env 值不得截断成「不限」（None 是不限语义，越域值回落
    // 文件键，绝不放大成不限）。
    unsafe {
        std::env::set_var(
            "NEMESISBOT_AGENTS_DEFAULTS_MAX_TOOL_ITERATIONS",
            "99999999999",
        );
    }
    assert_eq!(
        loop_.current_max_tool_iterations(),
        Some(10),
        "env >u32::MAX = 缺席"
    );
    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_MAX_TOOL_ITERATIONS");
    }

    // env 与文件键都缺席 → None（调用方回落启动值）。
    let (_d2, loop2) = loop_with_config(serde_json::json!({}));
    assert_eq!(loop2.current_max_tool_iterations(), None);
}

#[test]
fn temperature_reader_env_pin() {
    let _env = ENV_LOCK.lock().unwrap();
    env_clear_085();
    // SAFETY: env 写窗口由 ENV_LOCK 串行化。
    unsafe {
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_TEMPERATURE", "1.25");
    }
    let (_d, loop_) = loop_with_config(serde_json::json!({
        "agents": {"defaults": {"temperature": 0.3}}
    }));
    assert!(
        (loop_.current_temperature() - 1.25).abs() < 1e-6,
        "env > 文件键（resolve_temperature env 臂）"
    );
    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_TEMPERATURE");
    }
    assert!(
        (loop_.current_temperature() - 0.3).abs() < 1e-6,
        "撤 env → 文件键"
    );
}

// ---------------------------------------------------------------------------
// BUG-20261208-074：detached 模型覆盖回合实效模型归账与 per-model 配置读取
// ---------------------------------------------------------------------------

#[test]
fn bug_20261208_074_override_readers_follow_detached_model() {
    let (_dir, loop_) = loop_with_config(serde_json::json!({
        "model_list": [
            {
                "model": "vendor/main-model",
                "model_name": "main-model",
                "vision": "yes",
                "timeout_secs": 120
            },
            {
                "model": "vendor/detached-model",
                "model_name": "detached-model",
                "vision": "no",
                "timeout_secs": 900
            }
        ]
    }));
    loop_.set_active_model("main-model");

    // 红证对照：None 走主模型；Some("detached-model") 必须命中覆盖模型条目。
    assert!(loop_.current_vision_override(None).supported);
    assert!(
        !loop_
            .current_vision_override(Some("detached-model"))
            .supported,
        "detached 覆盖模型 vision=no 必须生效"
    );

    assert_eq!(loop_.current_provider_call_timeout_secs_override(None), 150);
    assert_eq!(
        loop_.current_provider_call_timeout_secs_override(Some("detached-model")),
        930,
        "detached 覆盖模型外层超时阶梯必须跟随自身 timeout_secs"
    );

    assert_eq!(
        loop_.current_display_model_override(None),
        "vendor/main-model"
    );
    assert_eq!(
        loop_.current_display_model_override(Some("detached-model")),
        "vendor/detached-model",
        "detached 覆盖模型展示名必须解析覆盖模型条目的 model 字段"
    );
}

#[tokio::test]
async fn bug_20261208_074_detached_model_swap_attributes_usage_vision_and_stats() {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingImageTool(Arc<AtomicUsize>);
    #[async_trait]
    impl Tool for CountingImageTool {
        async fn execute(&self, _args: &str, _ctx: &RequestContext) -> Result<String, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok("captured".to_string())
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            })
        }
    }

    struct SchemaTool;
    #[async_trait]
    impl Tool for SchemaTool {
        async fn execute(&self, _args: &str, _ctx: &RequestContext) -> Result<String, String> {
            Ok("ok".to_string())
        }
        fn parameters(&self) -> serde_json::Value {
            serde_json::json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": ["path"]
            })
        }
    }

    struct ScriptedSwapProvider {
        responses: std::sync::Mutex<VecDeque<LlmResponse>>,
        seen_models: std::sync::Mutex<Vec<String>>,
    }
    #[async_trait]
    impl LlmProvider for ScriptedSwapProvider {
        async fn chat(
            &self,
            model: &str,
            _messages: Vec<LlmMessage>,
            _options: Option<crate::types::ChatOptions>,
            _tools: Vec<crate::types::ToolDefinition>,
        ) -> Result<LlmResponse, String> {
            self.seen_models.lock().unwrap().push(model.to_string());
            Ok(self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| LlmResponse {
                    content: "done".to_string(),
                    tool_calls: Vec::new(),
                    finished: true,
                    reasoning_content: None,
                    finish_reason: Some("stop".to_string()),
                    escalated_to: None,
                    usage: None,
                    raw_request_body: None,
                    raw_response_body: None,
                }))
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let cfg_path = dir.path().join("config.json");
    std::fs::write(
        &cfg_path,
        serde_json::to_string(&serde_json::json!({
            "model_list": [
                {
                    "model": "vendor/main-model",
                    "model_name": "main-model",
                    "vision": "yes",
                    "timeout_secs": 120
                },
                {
                    "model": "vendor/detached-model",
                    "model_name": "detached-model",
                    "vision": "no",
                    "timeout_secs": 900
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let ds = Arc::new(nemesis_data::DataStore::open(&dir.path().join("data.db")).unwrap());
    let mut cfg = cw_config();
    cfg.model = "main-model".to_string();
    let mut loop_raw = AgentLoop::new(Box::new(NoopProvider), cfg);
    loop_raw.data_store = Some(ds.clone());
    let image_tool_hits = Arc::new(AtomicUsize::new(0));
    loop_raw.register_tool(
        "read_image".to_string(),
        Box::new(CountingImageTool(image_tool_hits.clone())),
    );
    loop_raw.register_tool("schema_tool".to_string(), Box::new(SchemaTool));
    let loop_ = Arc::new(loop_raw);
    loop_.set_config_path(cfg_path);

    let swap_provider: Arc<dyn LlmProvider> = Arc::new(ScriptedSwapProvider {
        responses: std::sync::Mutex::new(VecDeque::from(vec![
            // Round 1: 同时触发 read_image（应被 vision=no 拦截）与缺参 schema_tool（校验失败落账）。
            LlmResponse {
                content: String::new(),
                tool_calls: vec![
                    ToolCallInfo {
                        id: "tc_img".to_string(),
                        name: "read_image".to_string(),
                        arguments: r#"{"path":"a.png"}"#.to_string(),
                    },
                    ToolCallInfo {
                        id: "tc_bad".to_string(),
                        name: "schema_tool".to_string(),
                        arguments: r#"{}"#.to_string(),
                    },
                ],
                finished: false,
                reasoning_content: None,
                finish_reason: Some("tool_calls".to_string()),
                escalated_to: None,
                usage: Some(crate::loop_executor::ObserverUsageInfo {
                    prompt_tokens: 100,
                    completion_tokens: 20,
                    total_tokens: 120,
                    cached_tokens: None,
                    cache_creation_tokens: None,
                    cache_read_tokens: None,
                    reasoning_tokens: None,
                }),
                raw_request_body: None,
                raw_response_body: None,
            },
            // Round 2: 终答（触发 record_round_usage 第二次落账）。
            LlmResponse {
                content: "final answer".to_string(),
                tool_calls: Vec::new(),
                finished: true,
                reasoning_content: None,
                finish_reason: Some("stop".to_string()),
                escalated_to: None,
                usage: Some(crate::loop_executor::ObserverUsageInfo {
                    prompt_tokens: 150,
                    completion_tokens: 30,
                    total_tokens: 180,
                    cached_tokens: None,
                    cache_creation_tokens: None,
                    cache_read_tokens: None,
                    reasoning_tokens: None,
                }),
                raw_request_body: None,
                raw_response_body: None,
            },
        ])),
        seen_models: std::sync::Mutex::new(Vec::new()),
    });

    let swap_pair = (swap_provider.clone(), "detached-model".to_string());
    let events = loop_
        .run_detached_events(
            "inspect image and run tool",
            DetachedOpts {
                model_swap: Some(&swap_pair),
                ..Default::default()
            },
        )
        .await;
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(s) if s == "final answer")),
        "detached 回合应正常收口: {events:?}"
    );

    // 1) vision=no 工具闸：主模型 vision=yes，但覆盖模型 vision=no → read_image 零执行被拒。
    assert_eq!(
        image_tool_hits.load(Ordering::SeqCst),
        0,
        "detached 覆盖模型 vision=no 必须阻断 read_image 执行"
    );

    // 2) RequestLog 用量账本：所有轮次归账至 detached-model，而非 main-model。
    let (logs, total) = ds
        .query_logs(
            0,
            i64::MAX,
            1,
            20,
            &nemesis_data::LogFilter {
                model: None,
                status: None,
                session_key: None,
            },
        )
        .expect("query logs");
    assert_eq!(total, 2, "两轮 LLM 调用应写入两条账本行: {logs:?}");
    assert!(
        logs.iter().all(|r| r.model == "detached-model"),
        "账本行必须归属 detached-model（修复前记成 main-model）: {logs:?}"
    );

    // 3) 工具校验统计落账：归属 detached-model（修复前记成 main-model）。
    let health = ds.query_model_tool_health(1).expect("query health");
    assert_eq!(health.len(), 1, "仅应有一条模型健康行: {health:?}");
    assert_eq!(health[0].model, "detached-model");
    assert_eq!(health[0].tool_calls, 1);
    assert_eq!(health[0].validation_failures, 1);

    // 4) 守卫事件统计落账：显式传 detached 模型名归账至 detached-model。
    loop_.record_guard_events_stats("detached-model", 2);
    let health_after = ds
        .query_model_tool_health(1)
        .expect("query health after guard");
    assert_eq!(health_after.len(), 1);
    assert_eq!(health_after[0].model, "detached-model");
    assert_eq!(health_after[0].guard_events, 2);

    // 5) build_messages_with_memory_annotated_for 视觉投影：红证对照（主模型不投影 vs detached 覆盖模型投影）。
    let main_inst = AgentInstance::new(cw_config());
    let (_, main_ann) =
        loop_.build_messages_with_memory_annotated_for(&main_inst, None, None, None);
    assert!(!main_ann.vision_projected, "主模型 vision=yes 不应投影");

    let det_inst = AgentInstance::new(cw_config());
    det_inst.set_detached_model(Some((swap_provider, "detached-model".to_string())));
    let (_, det_ann) = loop_.build_messages_with_memory_annotated_for(&det_inst, None, None, None);
    assert!(
        det_ann.vision_projected,
        "detached 覆盖模型 vision=no 必须触发 vision_projected"
    );
}

// ===========================================================================
// （vision 闸 lane 感知）：通道载图判定 + 模型∧通道折入
// ===========================================================================

/// `lane_carries_images` 推导矩阵：协议推导与 factory 同源
/// （resolve_provider_selection），此处逐向量钉 alias/protocol → 载图
/// 答案；fail-open 两臂（config 缺席 / 条目缺失）恒放行。
#[test]
fn lane_carries_images_matrix() {
    use crate::r#loop::config_watch::lane_carries_images;
    let carries = |cfg: Option<&serde_json::Value>, alias: &str| lane_carries_images(cfg, alias);
    let cfg = serde_json::json!({
        "model_list": [
            {"model": "openai/gpt-x", "model_name": "gpt-x"},
            {"model": "glm-5", "model_name": "glm5"},
            {"model": "anthropic/claude-x", "model_name": "claude-x"},
            {"model": "claude-cli/claude-code", "model_name": "cli"},
            {"model": "codex-cli/codex", "model_name": "codexcli"},
            {"model": "github_copilot/gh", "model_name": "gh"},
            {"model": "zhipu/x", "model_name": "resp", "protocol": "responses"},
            {"model": "zhipu/y", "model_name": "expl-anthropic", "protocol": "anthropic"},
            {"model": "claude-cli/claude-code", "model_name": "cli-anthropic", "protocol": "anthropic"}
        ]
    });
    // HTTP 型三前缀 + 裸名默认 + 显式协议两向 → 载图。
    assert!(carries(Some(&cfg), "gpt-x"));
    assert!(carries(Some(&cfg), "glm5"));
    assert!(carries(Some(&cfg), "claude-x"));
    assert!(carries(Some(&cfg), "resp"));
    assert!(carries(Some(&cfg), "expl-anthropic"));
    // CLI 型三前缀 → 不载（显式 protocol 不翻转 CLI 型）。
    assert!(!carries(Some(&cfg), "cli"));
    assert!(!carries(Some(&cfg), "codexcli"));
    assert!(!carries(Some(&cfg), "gh"));
    assert!(
        !carries(Some(&cfg), "cli-anthropic"),
        "CLI 是本地进程不是 wire 协议——显式 protocol 不得翻转 CLI 判定"
    );
    // fail-open 两臂：config 缺席 / 条目缺失（别名不存在）。
    assert!(carries(None, "whatever"));
    assert!(carries(Some(&cfg), "no-such-alias"));
}

/// `fold_lane_into_vision` 聚合语义：effective = 模型 ∧ 通道；
/// 模型级判否保留自身 source（原因归因不换手），只有
/// 「模型放行 + 通道判否」才产出 Lane。
#[test]
fn fold_lane_into_vision_aggregation() {
    use crate::r#loop::config_watch::fold_lane_into_vision;
    use nemesis_types::capability::{VisionResolution, VisionSource};
    let res = |supported: bool, source: VisionSource| VisionResolution { supported, source };

    // 模型放行 + 通道判否 → Lane。
    assert_eq!(
        fold_lane_into_vision(res(true, VisionSource::Name), false),
        res(false, VisionSource::Lane)
    );
    // 模型级判否：通道无论是否载图，原样保留（User/DefaultAllow 同理）。
    assert_eq!(
        fold_lane_into_vision(res(false, VisionSource::User), true),
        res(false, VisionSource::User)
    );
    assert_eq!(
        fold_lane_into_vision(res(false, VisionSource::User), false),
        res(false, VisionSource::User)
    );
    assert_eq!(
        fold_lane_into_vision(res(false, VisionSource::DefaultAllow), false),
        res(false, VisionSource::DefaultAllow)
    );
    // 双放行 → 原样。
    assert_eq!(
        fold_lane_into_vision(res(true, VisionSource::Probe), true),
        res(true, VisionSource::Probe)
    );
}

/// AgentLoop 级折入端到端：CLI 型条目（模型级放行）build 时投影生效
/// 且 annotation 记 Lane；vision:no 的 HTTP 条目记模型级 source。
#[test]
fn current_vision_folds_lane_into_projection_annotation() {
    use nemesis_types::capability::VisionSource;

    // CLI 条目 + 名字认不出（DefaultAllow 放行）→ lane 折入判否。
    let (_d, loop_) = loop_with_config(serde_json::json!({
        "model_list": [{"model": "claude-cli/claude-code", "model_name": "cli"}]
    }));
    loop_.set_active_model("cli");
    let vision = loop_.current_vision();
    assert!(
        !vision.supported && vision.source == VisionSource::Lane,
        "CLI 型条目必须折入通道判否（got {:?})",
        vision
    );

    // vision:no 的 HTTP 条目 → 模型级 User source（归因不换手）。
    let (_d2, loop2) = loop_with_config(serde_json::json!({
        "model_list": [{"model": "x/plain", "model_name": "plain", "vision": "no"}]
    }));
    loop2.set_active_model("plain");
    let vision2 = loop2.current_vision();
    assert!(
        !vision2.supported && vision2.source == VisionSource::User,
        "模型级判否保留 User source（got {:?})",
        vision2
    );

    // HTTP + 无 vision 键 + 名字认不出 → 双放行（DefaultAllow）零折入。
    let (_d3, loop3) = loop_with_config(serde_json::json!({
        "model_list": [{"model": "x/plain", "model_name": "plain"}]
    }));
    loop3.set_active_model("plain");
    let vision3 = loop3.current_vision();
    assert!(vision3.supported && vision3.source == VisionSource::DefaultAllow);
}

// BUG-20261225-003：effort 保鲜层③读/标记路径按 model_name（别名键）单层
// 匹配，生产身份 = wire model id（factory resolution.model_name / swap 直存）
// ——无别名条目与别名≠wire id 条目双双漏（BUG-20261221-043 同族残点，043
// 只收编 web 侧写点）。修复 = 复用 find_model_entry 六层单一真相源。

#[test]
fn bug20261225_003_effort_accepted_found_by_wire_id_model_only_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = stale_write_config(
        dir.path(),
        r#"{ "model_list": [ { "model": "vendor/solo-x", "effort_probe": { "accepted": ["low","mid"], "control": "strict" } } ] }"#,
    );
    let accepted = crate::r#loop::config_watch::effort_probe_accepted_at(&path, "vendor/solo-x");
    assert_eq!(
        accepted,
        Some(vec!["low".to_string(), "mid".to_string()]),
        "无别名条目按 wire id 命中（红=单层别名匹配漏）"
    );
}

#[test]
fn bug20261225_003_effort_stale_marks_model_only_entry_by_wire_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = stale_write_config(
        dir.path(),
        r#"{ "model_list": [ { "model": "vendor/solo-x", "effort_probe": { "accepted": ["low"], "control": "strict" } } ] }"#,
    );
    crate::r#loop::config_watch::mark_effort_probe_stale_at(&path, "vendor/solo-x");
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        cfg["model_list"][0]["effort_probe"]["stale"], true,
        "无别名条目按 wire id 被标 stale（红=标记静默丢）"
    );
}

#[test]
fn bug20261225_003_effort_paths_hit_alias_ne_wire_id_entry() {
    let dir = tempfile::tempdir().unwrap();
    let path = stale_write_config(
        dir.path(),
        r#"{ "model_list": [ { "model_name": "alias-x", "model": "vendor/real-x", "effort_probe": { "accepted": ["high"], "control": "strict" } } ] }"#,
    );
    let accepted = crate::r#loop::config_watch::effort_probe_accepted_at(&path, "vendor/real-x");
    assert_eq!(
        accepted,
        Some(vec!["high".to_string()]),
        "别名≠wire id 条目按 wire id 命中（红=单层别名匹配漏）"
    );
    crate::r#loop::config_watch::mark_effort_probe_stale_at(&path, "vendor/real-x");
    let cfg: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        cfg["model_list"][0]["effort_probe"]["stale"], true,
        "别名≠wire id 条目按 wire id 被标 stale（红=标记静默丢）"
    );
}
