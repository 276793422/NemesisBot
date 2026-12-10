//! Tests for the models handler — (2026-08-24 UI entry gap) attribute
//! editor + catalog glue.
//!
//! Declared from `models.rs` (not the flat `handlers/mod.rs` extra-test list)
//! so the private `update_field`/`catalog_info`/`list` methods are reachable
//! without constructing an AppState — same pattern as `sandbox/tests.rs`.
//! Consequence: these run under EVERY feature combo including
//! `--no-default-features` (the models handler is not feature-gated).

use super::*;

fn write_config(home: &std::path::Path, body: &str) {
    std::fs::write(home.join("config.json"), body).unwrap();
}

fn read_config_raw(home: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap()).unwrap()
}

fn home_str(dir: &tempfile::TempDir) -> String {
    dir.path().to_string_lossy().to_string()
}

/// Two models: m1 carries raw extras (tier + real_name + an unmodeled key),
/// m2 is bare. Both shapes occur in real configs (`model add --default`
/// writes bare entries; the CLI `set-*` commands write the extras).
const SEED: &str = r#"{
  "model_list": [
    {
      "model_name": "m1",
      "model": "qwen/qwen3-30b",
      "api_key": "sk-secret",
      "model_tier": "auto",
      "real_name": "Qwen3-30B",
      "custom_note": "keep-me"
    },
    { "model_name": "m2", "model": "test/testai-1.1" }
  ]
}"#;

/// The whole point of the raw-JSON RMW: tier/size/real_name/context_window
/// are extra keys the typed ModelConfig does not model, so a typed save would
/// DROP them. Editing one field must preserve every other key on disk.
#[test]
fn update_field_tier_roundtrip_preserves_raw_extras() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    let out = h
        .update_field(
            &home_str(&dir),
            &serde_json::json!({ "name": "m1", "field": "model_tier", "value": "mini" }),
            &make_ctx(&dir),
        )
        .unwrap()
        .unwrap();
    assert_eq!(out["updated"], true);
    assert_eq!(out["value"], "mini");

    let cfg = read_config_raw(dir.path());
    let m1 = &cfg["model_list"][0];
    assert_eq!(m1["model_tier"], "mini");
    assert_eq!(m1["real_name"], "Qwen3-30B", "sibling extra must survive");
    assert_eq!(m1["custom_note"], "keep-me", "unmodeled key must survive");
    assert_eq!(m1["api_key"], "sk-secret", "typed fields untouched");
    // m2 untouched (no tier key invented).
    assert_eq!(cfg["model_list"][1]["model_name"], "m2");
    assert!(cfg["model_list"][1].get("model_tier").is_none());
}

/// Matching by the `model` identifier (vendor/model string) must work too —
/// the dashboard list shows both, and set_default accepts either.
#[test]
fn update_field_matches_model_key_too() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    h.update_field(
        &home_str(&dir),
        &serde_json::json!({ "name": "qwen/qwen3-30b", "field": "model_tier", "value": "big" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        read_config_raw(dir.path())["model_list"][0]["model_tier"],
        "big"
    );
}

#[test]
fn update_field_validation_rejects_bad_values() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();
    let home = home_str(&dir);

    let cases: Vec<(&str, &str, serde_json::Value, &str)> = vec![
        (
            "m1",
            "model_tier",
            serde_json::json!("huge"),
            "Invalid tier",
        ),
        (
            "m1",
            "reasoning_effort",
            serde_json::json!("turbo"),
            "Invalid effort",
        ),
        ("m1", "model_size_b", serde_json::json!(0), "> 0"),
        (
            "m1",
            "context_window",
            serde_json::json!(-5),
            "positive number",
        ),
        ("m1", "model_tier", serde_json::json!(3), "must be a string"),
        (
            "m1",
            "no_such_field",
            serde_json::json!("x"),
            "unknown field",
        ),
        (
            "ghost",
            "model_tier",
            serde_json::json!("mini"),
            "not found",
        ),
        ("m1", "real_name", serde_json::json!("  "), "not be empty"),
    ];
    for (name, field, value, want) in cases {
        let err = h
            .update_field(
                &home,
                &serde_json::json!({ "name": name, "field": field, "value": value }),
                &make_ctx(&dir),
            )
            .unwrap_err();
        assert!(
            err.contains(want),
            "field={field} value={value}: expected error containing '{want}', got '{err}'"
        );
    }
    // Every rejection above must have left the file untouched.
    assert_eq!(
        read_config_raw(dir.path())["model_list"][0]["model_tier"],
        "auto"
    );
}

/// Normalization parity with the CLI `model set-*` commands:
/// effort "off" clears to empty string, case-insensitive accepted;
/// numeric fields accept JSON strings and store as numbers.
#[test]
fn update_field_effort_and_size_normalization() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();
    let home = home_str(&dir);

    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "reasoning_effort", "value": "HIGH" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        read_config_raw(dir.path())["model_list"][0]["reasoning_effort"],
        "high"
    );

    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "reasoning_effort", "value": "off" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        read_config_raw(dir.path())["model_list"][0]["reasoning_effort"],
        ""
    );

    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "model_size_b", "value": "30" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    let size = &read_config_raw(dir.path())["model_list"][0]["model_size_b"];
    assert_eq!(
        size.as_u64(),
        Some(30),
        "string input must be stored as a number"
    );

    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "context_window", "value": 131072 }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        read_config_raw(dir.path())["model_list"][0]["context_window"].as_u64(),
        Some(131072)
    );
}

/// per-model 绝对压缩点（compact_context_tokens）：数字落盘 /
/// 0 或空串清除=移键（不是写 null）/ 非法值 loud 拒 / 未知字段报错清单
/// 含新键 / models.list 透传。
#[test]
fn update_field_compact_context_tokens_set_clear_reject() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();
    let home = home_str(&dir);
    let m1 = || read_config_raw(dir.path())["model_list"][0].clone();

    // 数字（含串形态）落盘为数值。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "compact_context_tokens", "value": 200000 }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(m1()["compact_context_tokens"].as_u64(), Some(200000));
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "compact_context_tokens", "value": "131072" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(m1()["compact_context_tokens"].as_u64(), Some(131072));

    // 0 = 清除 → 键被移除（写 null 会留 `"key": null` 字节垃圾）。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "compact_context_tokens", "value": 0 }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert!(
        m1().get("compact_context_tokens").is_none(),
        "0 清除必须移键而非写 null"
    );

    // 空串 = 清除 → 同样移键。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "compact_context_tokens", "value": 400000 }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "compact_context_tokens", "value": "" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert!(m1().get("compact_context_tokens").is_none(), "空串清除移键");

    // 非法值 loud 拒（垃圾串 / 负数），文件不动。
    for bad in [serde_json::json!("abc"), serde_json::json!(-5)] {
        let err = h
            .update_field(
                &home,
                &serde_json::json!({ "name": "m1", "field": "compact_context_tokens", "value": bad }),
                &make_ctx(&dir),
            )
            .unwrap_err();
        assert!(
            err.contains("positive number"),
            "非法值须 loud 拒，got: {err}"
        );
    }

    // 未知字段报错清单含新键（可发现性）。
    let err = h
        .update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "no_such_field", "value": 1 }),
            &make_ctx(&dir),
        )
        .unwrap_err();
    assert!(
        err.contains("compact_context_tokens"),
        "未知字段错误须列出支持字段，got: {err}"
    );
}

/// models.list 透传 `compact_context_tokens`（缺省 null = 未设，前端按未设渲染）。
#[test]
fn list_passthrough_compact_context_tokens() {
    let _env = models_env_lock();
    let dir = tempfile::tempdir().unwrap();
    let home = home_str(&dir);
    write_config(
        dir.path(),
        r#"{
      "model_list": [
        { "model_name": "m1", "model": "qwen/qwen3-30b", "compact_context_tokens": 200000 },
        { "model_name": "m2", "model": "test/testai-1.1" }
      ]
    }"#,
    );
    if nemesis_config::global().is_some() {
        eprintln!(
            "skip list_passthrough_compact_context_tokens: process-global ConfigStore installed"
        );
        return;
    }
    let h = ModelsHandler::new();
    let out = h.list(&home).unwrap().unwrap();
    let models = out["models"].as_array().unwrap();
    assert_eq!(models[0]["compact_context_tokens"], 200000);
    assert!(models[1]["compact_context_tokens"].is_null(), "缺省 = null");
}

/// models.list 透传供应商合规档案三键（国标批 4 遗留补齐：attr 编辑器
/// seed/清除面依赖投影；缺省 null = 未设。投影无条件——记录键全构建可用，
/// 与 update_field 写入臂同口径）。
#[test]
fn list_passthrough_vendor_keys() {
    let dir = tempfile::tempdir().unwrap();
    let home = home_str(&dir);
    write_config(
        dir.path(),
        r#"{
      "model_list": [
        { "model_name": "m1", "model": "qwen/qwen3-30b",
          "vendor_filing": "京网信备 2026-001 号",
          "vendor_agreement": "已签协议 v2",
          "vendor_data_source": "供应商自有语料" },
        { "model_name": "m2", "model": "test/testai-1.1" }
      ]
    }"#,
    );
    if nemesis_config::global().is_some() {
        eprintln!("skip list_passthrough_vendor_keys: process-global ConfigStore installed");
        return;
    }
    let h = ModelsHandler::new();
    let out = h.list(&home).unwrap().unwrap();
    let models = out["models"].as_array().unwrap();
    assert_eq!(models[0]["vendor_filing"], "京网信备 2026-001 号");
    assert_eq!(models[0]["vendor_agreement"], "已签协议 v2");
    assert_eq!(models[0]["vendor_data_source"], "供应商自有语料");
    assert!(models[1]["vendor_filing"].is_null(), "缺省 = null");
    assert!(models[1]["vendor_agreement"].is_null(), "缺省 = null");
    assert!(models[1]["vendor_data_source"].is_null(), "缺省 = null");
}

/// C-4（2026-11-08）：api_base 行内编辑——http(s) URL 落盘 /
/// 空串=清除回前缀自动推断 / 非法前缀 loud 拒 / trim 归一 /
/// 未知字段报错清单含新键。注意 api_base 是 typed String（空串=「未设」
/// 语义），与 compact_context_tokens 的「移键」清除形态不同——空串写盘
/// 而非移键（resolver 对空串同样按自动推断处理）。
#[test]
fn update_field_api_base_set_clear_reject() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();
    let home = home_str(&dir);
    let m1 = || read_config_raw(dir.path())["model_list"][0].clone();

    // http/https URL 落盘（含 trim 归一）。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "api_base", "value": "  http://127.0.0.1:8080/v1  " }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(m1()["api_base"], "http://127.0.0.1:8080/v1");

    // https 同样接受。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "api_base", "value": "https://api.example.com/v1" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(m1()["api_base"], "https://api.example.com/v1");

    // 空串 = 清除（写空串 = typed「未设」语义，回 provider 前缀自动推断）。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "api_base", "value": "" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(m1()["api_base"], "", "空串清除必须写空串（typed 未设语义）");

    // 非法前缀 loud 拒（socks 是 proxy 字段的职责，不是端点形态）。
    for bad in [
        serde_json::json!("socks5://127.0.0.1:1080"),
        serde_json::json!("ftp://x"),
        serde_json::json!("api.example.com/v1"),
    ] {
        let err = h
            .update_field(
                &home,
                &serde_json::json!({ "name": "m1", "field": "api_base", "value": bad }),
                &make_ctx(&dir),
            )
            .unwrap_err();
        assert!(
            err.contains("http://"),
            "非法前缀须 loud 拒并提示合法形态，got: {err}"
        );
    }

    // 拒绝路径不动文件。
    assert_eq!(m1()["api_base"], "");

    // 未知字段报错清单含 api_base（可发现性）。
    let err = h
        .update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "no_such_field", "value": "x" }),
            &make_ctx(&dir),
        )
        .unwrap_err();
    assert!(
        err.contains("api_base"),
        "未知字段错误须列出 api_base，got: {err}"
    );
}

#[test]
fn catalog_info_reports_cache_state() {
    let dir = tempfile::tempdir().unwrap();
    let h = ModelsHandler::new();
    let home = home_str(&dir);

    // No cache file → exists=false, not an error (fresh installs).
    let info = h.catalog_info(&home).unwrap().unwrap();
    assert_eq!(info["exists"], false);
    assert_eq!(info["entries"], 0);

    // 权威 = nemesis_path::models_catalog_cache_path（与 CLI 写盘位置同源）。
    let seeded = nemesis_path::models_catalog_cache_path(dir.path());
    std::fs::create_dir_all(seeded.parent().unwrap()).unwrap();
    std::fs::write(
        seeded,
        r#"{ "version": 1, "fetched_at": "2026-08-24T00:00:00Z",
            "entries": [ { "key": "a" }, { "key": "b" } ] }"#,
    )
    .unwrap();
    let info = h.catalog_info(&home).unwrap().unwrap();
    assert_eq!(info["exists"], true);
    assert_eq!(info["entries"], 2);
    assert_eq!(info["fetched_at"], "2026-08-24T00:00:00Z");
}

/// 布局迁移：home 根的 legacy 缓存在首次读取时自动 rename 进
/// workspace/data（零重新下载），与 CLI 侧共用 nemesis-path 的迁移函数同契约。
#[test]
fn catalog_info_migrates_legacy_home_root_cache() {
    let dir = tempfile::tempdir().unwrap();
    let h = ModelsHandler::new();
    let home = home_str(&dir);

    // legacy 位置种缓存 → 读一次 → 搬到新位置且内容可读。
    std::fs::write(
        nemesis_path::legacy_models_catalog_cache_path(dir.path()),
        r#"{ "version": 1, "fetched_at": "2026-08-27T00:00:00Z",
            "entries": [ { "key": "legacy/a" } ] }"#,
    )
    .unwrap();
    let info = h.catalog_info(&home).unwrap().unwrap();
    assert_eq!(info["exists"], true);
    assert_eq!(info["entries"], 1);
    assert!(
        !nemesis_path::legacy_models_catalog_cache_path(dir.path()).exists(),
        "legacy 文件已搬走"
    );
    assert!(nemesis_path::models_catalog_cache_path(dir.path()).exists());
}

/// `list` must surface the raw extras (null when absent) and the exact-key
/// catalog hit — the data the attribute editor renders. Skips when a
/// process-global ConfigStore is installed (load_live would shadow the file),
/// mirroring the sandbox test-isolation stance.
#[test]
fn list_attaches_extras_and_catalog_match() {
    if nemesis_config::global().is_some() {
        eprintln!("skip list_attaches_extras: process-global ConfigStore installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let home = home_str(&dir);

    // Seed a typed-valid config via the real serializer, then raw-inject the
    // extras exactly like the CLI does.
    let mut cfg = nemesis_config::Config::default();
    cfg.model_list.push(nemesis_config::ModelConfig {
        model_name: "m1".to_string(),
        model: "qwen/qwen3-30b".to_string(),
        api_base: String::new(),
        api_key: "sk-secret".to_string(),
        proxy: String::new(),
        auth_method: String::new(),
        connect_mode: String::new(),
        protocol: String::new(),
        role: String::new(),
        workspace: String::new(),
        reasoning_effort: String::new(),
        extra: Default::default(),
    });
    cfg.model_list.push(nemesis_config::ModelConfig {
        model_name: "m2".to_string(),
        model: "test/testai-1.1".to_string(),
        api_base: String::new(),
        api_key: String::new(),
        proxy: String::new(),
        auth_method: String::new(),
        connect_mode: String::new(),
        protocol: String::new(),
        role: String::new(),
        workspace: String::new(),
        reasoning_effort: String::new(),
        extra: Default::default(),
    });
    nemesis_config::save_config(&dir.path().join("config.json"), &mut cfg).unwrap();
    {
        let mut v = read_config_raw(dir.path());
        v["model_list"][0]["model_tier"] = serde_json::json!("mini");
        v["model_list"][0]["real_name"] = serde_json::json!("Qwen3-30B");
        std::fs::write(
            dir.path().join("config.json"),
            serde_json::to_string_pretty(&v).unwrap(),
        )
        .unwrap();
    }

    // Catalog cache with an entry whose key EXACTLY matches m1's `model`.
    // 权威 = nemesis_path::models_catalog_cache_path（与 CLI 写盘位置同源）。
    let seeded = nemesis_path::models_catalog_cache_path(dir.path());
    std::fs::create_dir_all(seeded.parent().unwrap()).unwrap();
    std::fs::write(
        seeded,
        r#"{ "fetched_at": "2026-08-24T00:00:00Z", "entries": [
            { "key": "qwen/qwen3-30b", "context_window": 131072,
              "max_output_tokens": 8192, "family": "qwen" },
            { "key": "other/model", "context_window": 4096 }
        ] }"#,
    )
    .unwrap();

    let h = ModelsHandler::new();
    let out = h.list(&home).unwrap().unwrap();
    let models = out["models"].as_array().unwrap();
    assert_eq!(models.len(), 2);

    let m1 = &models[0];
    assert_eq!(m1["model_name"], "m1");
    assert_eq!(m1["model_tier"], "mini");
    assert_eq!(m1["real_name"], "Qwen3-30B");
    assert_eq!(m1["catalog_match"]["context_window"], 131072);
    assert_eq!(m1["catalog_match"]["max_output_tokens"], 8192);
    assert_eq!(m1["catalog_match"]["family"], "qwen");

    // Bare entry: extras null, no catalog hit, api_key masked.
    let m2 = &models[1];
    assert_eq!(m2["model_tier"], serde_json::Value::Null);
    assert_eq!(m2["model_size_b"], serde_json::Value::Null);
    assert_eq!(m2["context_window"], serde_json::Value::Null);
    assert_eq!(m2["catalog_match"], serde_json::Value::Null);
}

// Raw-RMW migration: add/delete/set_default must NOT erase the raw
// extras — the reason they no longer go through a typed save.

/// RequestContext for set_default (agent_loop None → no runtime swap; only
/// the file effect is asserted). Same dual-decl pattern as
/// handlers/logs/history_tests.rs make_ctx.
// pub(super)：copy_rename_tests（批）复用同一 AppState 形态，
// 免复制 60 行构造体。
pub(super) fn make_ctx(dir: &tempfile::TempDir) -> crate::ws_router::RequestContext {
    make_ctx_with_estop(dir, None)
}

/// BUG-20261206-085：update_field/rename/delete 读 env 钉住的默认引用
///（`NEMESISBOT_AGENTS_DEFAULTS_LLM`，进程全局）。env 用例与断言「无 env」
/// 语义的既有用例共用一把锁串行化 + 入口清场，防并行互踩。
pub(super) static MODELS_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 清掉 models 面消费的 env 键（须持 [`MODELS_ENV_LOCK`] 调用）。
pub(super) fn models_env_clear() {
    // SAFETY: env 写窗口由 MODELS_ENV_LOCK 串行化。
    unsafe {
        std::env::remove_var("NEMESISBOT_AGENTS_DEFAULTS_LLM");
    }
}

/// 取锁的毒锁容忍形态：持锁窗口内的失败已由 [`EnvPinGuard`] 兜底清场，
/// 单一真失败保持可见，而非全组 PoisonError 级联放大。
pub(super) fn models_env_lock() -> std::sync::MutexGuard<'static, ()> {
    MODELS_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// env 清场 RAII 守卫：断言失败 unwind 时 Drop 必然执行，杜绝钉住的
/// NEMESISBOT_AGENTS_DEFAULTS_LLM 泄漏进并行测试（实录：泄漏的悬空
/// env ref 经 typed load overlay 进入 list 显示面 → 默认行 0 假红）。
pub(super) struct EnvPinGuard;
impl Drop for EnvPinGuard {
    fn drop(&mut self) {
        models_env_clear();
    }
}

/// BUG-20261128-016：estop 注入变体（急停冻结门测试专用）。
fn make_ctx_with_estop(
    dir: &tempfile::TempDir,
    estop: Option<Arc<nemesis_agent::estop::EstopState>>,
) -> crate::ws_router::RequestContext {
    use crate::api_handlers::AppState;
    use crate::events::EventHub;
    use crate::session::SessionManager;
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Instant;

    let ws = dir.path().to_string_lossy().to_string();
    let state = Arc::new(AppState {
        cors_manager: None,
        events_snapshot: None,
        auth_token: String::new(),
        session_count: Arc::new(AtomicUsize::new(0)),
        workspace: Some(ws.clone()),
        home: Some(ws.clone()),
        version: "test".to_string(),
        start_time: Instant::now(),
        model_name: Arc::new(parking_lot::Mutex::new("test-model".to_string())),
        model_base: Arc::new(parking_lot::Mutex::new(String::new())),
        model_has_key: Arc::new(AtomicBool::new(false)),
        event_hub: Arc::new(EventHub::new()),
        running: Arc::new(AtomicBool::new(true)),
        session_manager: Arc::new(SessionManager::with_default_timeout()),
        inbound_tx: None,
        streaming_provider: None,
        ws_router: None,
        agent_service: None,
        data_store: None,
        memory_manager: None,
        forge: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(None)),
        cluster: None,
        quic_relay: None,
        mail_plugin: None,
        cluster_service: None,
        cluster_log_dir: None,
        workflow_engine: None,
        #[cfg(feature = "workflow")]
        chat_secret_store: std::sync::Arc::new(
            nemesis_workflow::chat_secrets::ChatSecretStore::in_memory(),
        ),
        #[cfg(not(feature = "workflow"))]
        chat_secret_store: std::sync::Arc::new(()),
        #[cfg(feature = "workflow")]
        webhook_rate_limiter: Arc::new(crate::handlers::workflow::WebhookRateLimiter::new()),
        #[cfg(not(feature = "workflow"))]
        webhook_rate_limiter: Arc::new(()),
        internal_cmd_tx: None,
        estop,
        estop_audit: None,
        background_registry: None,
        signature_verify: None,
        skills_install_gate: None,
        session_stats: None,
        cron: None,
        board: None,
    });
    crate::ws_router::RequestContext {
        session_id: "test-session".to_string(),
        chat_id: "test-chat".to_string(),
        workspace: Some(ws.clone()),
        home: Some(ws),
        state,
        auth_method: crate::session::AuthMethod::default(),
    }
}

fn write_catalog(home: &std::path::Path, entries_json: &str) {
    // 权威 = nemesis_path::models_catalog_cache_path（与 CLI 共用，见
    // models.rs catalog_info 注释）。
    let path = nemesis_path::models_catalog_cache_path(home);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        format!("{{ \"fetched_at\": \"t\", \"entries\": {entries_json} }}"),
    )
    .unwrap();
}

#[tokio::test]
async fn add_preserves_sibling_extras_and_autofills_catalog() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    write_catalog(
        dir.path(),
        r#"[{ "key": "openai/gpt-5", "context_window": 400000, "max_output_tokens": 128000 }]"#,
    );
    let h = ModelsHandler::new();

    // base_url 钉死本机死端口：B39 起 add 写盘后跑保存时轻校验（SaveCheck
    // ping）——无 base_url 会按推断默认端点发起真实网络请求，测试必须
    // 密闭（本机拒绝连接毫秒级失败，断言只看落盘内容不看 verify）。
    h.add(
        &home_str(&dir),
        &serde_json::json!({ "name": "gpt5", "model": "openai/gpt-5", "key": "sk-5",
            "base_url": "http://127.0.0.1:1" }),
    )
    .await
    .unwrap()
    .unwrap();

    let cfg = read_config_raw(dir.path());
    let list = cfg["model_list"].as_array().unwrap();
    assert_eq!(list.len(), 3);
    // m1's raw extras survived the add (the old typed save dropped them).
    let m1 = &list[0];
    assert_eq!(m1["model_tier"], "auto");
    assert_eq!(m1["real_name"], "Qwen3-30B");
    assert_eq!(m1["custom_note"], "keep-me");
    // New entry: CLI parity — explicit auto tier + catalog auto-fill.
    let new = &list[2];
    assert_eq!(new["model_name"], "gpt5");
    assert_eq!(new["model_tier"], "auto");
    assert_eq!(new["context_window"], 400000);
    assert_eq!(new["max_output_tokens"], 128000);
    assert_eq!(new["api_key"], "sk-5");

    // Duplicate model_name still rejected.
    assert!(
        h.add(
            &home_str(&dir),
            &serde_json::json!({ "name": "gpt5", "model": "openai/gpt-5", "key": "x" })
        )
        .await
        .is_err()
    );
}

#[test]
fn delete_preserves_survivor_extras() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    h.delete(&home_str(&dir), "m2").unwrap().unwrap();
    let cfg = read_config_raw(dir.path());
    let list = cfg["model_list"].as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["model_name"], "m1");
    assert_eq!(list[0]["model_tier"], "auto");
    assert_eq!(list[0]["real_name"], "Qwen3-30B");
    assert_eq!(list[0]["custom_note"], "keep-me");
}

#[test]
fn set_default_reorders_and_preserves_extras() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let ctx = make_ctx(&dir);
    let h = ModelsHandler::new();

    h.set_default(&home_str(&dir), "m2", &ctx).unwrap().unwrap();
    let cfg = read_config_raw(dir.path());
    let list = cfg["model_list"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0]["model_name"], "m2", "default moves to head");
    assert_eq!(cfg["agents"]["defaults"]["llm"], "m2");
    // m1's extras survive the reorder (the old typed save dropped them).
    assert_eq!(list[1]["model_tier"], "auto");
    assert_eq!(list[1]["real_name"], "Qwen3-30B");
    assert_eq!(list[1]["custom_note"], "keep-me");
}

/// 集群专业职能框架守卫②：images-openai 条目不能被设为默认对话模型
/// 写盘前 loud 拒绝，config 保持原状（不产生半状态）。
#[test]
fn set_default_rejects_image_protocol_entry() {
    let seed = r#"{
        "model_list": [
            {"model_name": "chat", "model": "glm-5", "api_base": "http://a", "api_key": "k"},
            {"model_name": "img", "model": "dall-e", "api_base": "http://b/v1", "api_key": "k", "protocol": "images-openai"}
        ]
    }"#;
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), seed);
    let ctx = make_ctx(&dir);
    let h = ModelsHandler::new();

    let err = h.set_default(&home_str(&dir), "img", &ctx).unwrap_err();
    assert!(err.contains("images-openai"), "{err}");
    // config 未动：顺序与 agents.defaults.llm 均保持原状。
    let cfg = read_config_raw(dir.path());
    assert_eq!(cfg["model_list"][0]["model_name"], "chat");
    assert_eq!(cfg["agents"]["defaults"]["llm"], serde_json::Value::Null);
}

/// 声明式模型角色守卫②：utility/classifier 条目不能被设
/// 为默认对话模型——写盘前 loud 拒绝；conversation/缺省照常放行。
#[test]
fn set_default_rejects_non_conversation_role_entry() {
    let seed = r#"{
        "model_list": [
            {"model_name": "chat", "model": "glm-5", "api_base": "http://a", "api_key": "k"},
            {"model_name": "util", "model": "glm-4.7-flash", "api_base": "http://b", "api_key": "k", "role": "utility"},
            {"model_name": "cls", "model": "bge-reranker", "api_base": "http://c", "api_key": "k", "role": "classifier"}
        ]
    }"#;
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), seed);
    let ctx = make_ctx(&dir);
    let h = ModelsHandler::new();

    for name in ["util", "cls"] {
        let err = h.set_default(&home_str(&dir), name, &ctx).unwrap_err();
        assert!(
            err.contains(name) && err.contains("role") && err.contains("agents.small_model"),
            "{name} 应被拒并指路 small_model: {err}"
        );
    }
    // config 未动：顺序与 agents.defaults.llm 均保持原状。
    let cfg = read_config_raw(dir.path());
    assert_eq!(cfg["model_list"][0]["model_name"], "chat");
    assert_eq!(cfg["agents"]["defaults"]["llm"], serde_json::Value::Null);

    // conversation 角色与缺省条目照常可坐槽。
    h.set_default(&home_str(&dir), "chat", &ctx)
        .unwrap()
        .unwrap();
    let cfg = read_config_raw(dir.path());
    assert_eq!(cfg["agents"]["defaults"]["llm"], "chat");
}

/// 守卫②b（原地转换面，2026-11-15）：update_field 把**当前默认条目**
/// 的 protocol 原地改成 images-openai 必须写盘前 loud 拒绝——否则盘上
/// 默认条目非法、运行时保持旧 provider、重启 factory 拒绝 → NullProvider
/// 降级（守卫②只拦「设为默认」拦不住「默认原地变质」的旁路）。
/// 非默认条目照常放行（图像条目的正常创建路径就是属性编辑）。
#[test]
fn update_field_rejects_image_protocol_in_place_on_default_entry() {
    let _env = models_env_lock();
    models_env_clear();
    let seed = r#"{
        "agents": {"defaults": {"llm": "chat"}},
        "model_list": [
            {"model_name": "chat", "model": "glm-5", "api_base": "http://a", "api_key": "k"},
            {"model_name": "other", "model": "glm-6", "api_base": "http://b", "api_key": "k"}
        ]
    }"#;
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), seed);
    let ctx = make_ctx(&dir);
    let h = ModelsHandler::new();
    let home = home_str(&dir);

    let err = h
        .update_field(
            &home,
            &serde_json::json!({"name": "chat", "field": "protocol", "value": "images-openai"}),
            &ctx,
        )
        .unwrap_err();
    assert!(err.contains("images-openai"), "{err}");
    // config 未动：protocol 键不存在、默认引用保持。
    let cfg = read_config_raw(dir.path());
    assert!(cfg["model_list"][0].get("protocol").is_none());
    assert_eq!(cfg["agents"]["defaults"]["llm"], "chat");

    // 非默认条目原地转图像协议照常放行。
    h.update_field(
        &home,
        &serde_json::json!({"name": "other", "field": "protocol", "value": "images-openai"}),
        &ctx,
    )
    .unwrap()
    .unwrap();
    let cfg = read_config_raw(dir.path());
    assert_eq!(cfg["model_list"][1]["protocol"], "images-openai");
    assert_eq!(cfg["agents"]["defaults"]["llm"], "chat", "默认引用不受波及");
}

/// 概览页同步（BUG）：set_default 写 config 成功后必须同步
/// AppState 的 model/model_base/model_has_key 快照——否则 /api/status 与
/// 概览页永远显示网关启动时的老模型（agent 实际已热换新模型）。
#[test]
fn set_default_syncs_state_model_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        r#"{ "model_list": [
            { "model_name": "zm", "model": "zhipu/glm-4.7-flash", "api_key": "sk" },
            { "model_name": "nk", "model": "zhipu/glm-4.7-flash" }
        ] }"#,
    );
    let h = ModelsHandler::new();

    // 切到有 key 的模型：三字段跟随 swap（model 去 provider 前缀，与
    // agent start 的 update_model_info 同形态；zhipu 默认 base 推断非空）。
    let ctx = make_ctx(&dir);
    h.set_default(&home_str(&dir), "zm", &ctx).unwrap().unwrap();
    assert_eq!(*ctx.state.model_name.lock(), "glm-4.7-flash");
    assert!(
        !ctx.state.model_base.lock().is_empty(),
        "zhipu 默认 base 推断后非空"
    );
    assert!(
        ctx.state
            .model_has_key
            .load(std::sync::atomic::Ordering::SeqCst)
    );

    // 切到无 key 的模型：has_key 回落 false。
    let ctx2 = make_ctx(&dir);
    h.set_default(&home_str(&dir), "nk", &ctx2)
        .unwrap()
        .unwrap();
    assert_eq!(*ctx2.state.model_name.lock(), "glm-4.7-flash");
    assert!(
        !ctx2
            .state
            .model_has_key
            .load(std::sync::atomic::Ordering::SeqCst)
    );
}

// ============================================================
// 覆盖率补测：delete 默认模型拒绝臂、
// set_default 的运行时 provider 热切（含 api_base 推断/显式/失败
// 三臂 + Forge 桥）、real_name trim 落盘、catalog 无 key 条目跳过。
// ============================================================

#[test]
fn delete_default_model_refused() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    // SEED + agents.defaults.llm 指向 m1 → 删除 m1 必须被拒。
    let mut v: serde_json::Value = serde_json::from_str(SEED).unwrap();
    v["agents"]["defaults"]["llm"] = serde_json::json!("m1");
    std::fs::write(
        dir.path().join("config.json"),
        serde_json::to_string_pretty(&v).unwrap(),
    )
    .unwrap();
    let h = ModelsHandler::new();

    let err = h.delete(&home_str(&dir), "m1").unwrap_err();
    assert!(err.contains("cannot delete default model"), "got: {err}");
    // 文件不动。
    let cfg = read_config_raw(dir.path());
    assert_eq!(cfg["model_list"].as_array().unwrap().len(), 2);
}

// runtime swap：真 AgentLoop ---

struct SwapProvider;
#[async_trait::async_trait]
impl nemesis_agent::r#loop::LlmProvider for SwapProvider {
    async fn chat(
        &self,
        _: &str,
        _: Vec<nemesis_agent::r#loop::LlmMessage>,
        _: Option<nemesis_agent::types::ChatOptions>,
        _: Vec<nemesis_agent::types::ToolDefinition>,
    ) -> Result<nemesis_agent::r#loop::LlmResponse, String> {
        Ok(nemesis_agent::r#loop::LlmResponse {
            finish_reason: None,
            escalated_to: None,
            content: String::new(),
            tool_calls: Vec::new(),
            finished: true,
            reasoning_content: None,
            usage: None,
            raw_request_body: None,
            raw_response_body: None,
        })
    }
}

// 注意：这里不接 forge 参数 —— nemesis-forge 是可选依赖，窄 feature 构建下
// `nemesis_forge` 命名空间不存在，签名一旦引用类型就编不过。forge 专属测试
// 自行组 ctx（见 set_default_syncs_forge_provider_bridge）。
fn ctx_with_loop(dir: &tempfile::TempDir) -> crate::ws_router::RequestContext {
    let mut ctx = make_ctx(dir);
    let al = nemesis_agent::r#loop::AgentLoop::new(
        Box::new(SwapProvider),
        nemesis_agent::types::AgentConfig::default(),
    );
    let state = crate::api_handlers::AppState {
        cors_manager: None,
        events_snapshot: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(Some(Arc::new(al)))),
        ..(*ctx.state).clone()
    };
    ctx.state = Arc::new(state);
    ctx
}

#[test]
fn set_default_with_live_loop_swaps_runtime_provider() {
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        r#"{ "model_list": [
            { "model_name": "zm", "model": "zhipu/glm-4.7-flash", "api_key": "sk" },
            { "model_name": "em", "model": "x/y", "api_key": "sk", "api_base": "http://127.0.0.1:9" }
        ] }"#,
    );
    let h = ModelsHandler::new();

    // 臂 1：api_base 空 → infer_provider("zhipu/...") 推默认 base。
    let ctx = ctx_with_loop(&dir);
    h.set_default(&home_str(&dir), "zm", &ctx).unwrap().unwrap();
    assert_eq!(
        read_config_raw(dir.path())["agents"]["defaults"]["llm"],
        "zm"
    );

    // 臂 2：显式 api_base 原样使用。
    let ctx = ctx_with_loop(&dir);
    h.set_default(&home_str(&dir), "em", &ctx).unwrap().unwrap();
    assert_eq!(
        read_config_raw(dir.path())["agents"]["defaults"]["llm"],
        "em"
    );

    // 臂 3：create_provider 失败（未知 provider 无 base）→ warn 但配置已保存。
    write_config(
        dir.path(),
        r#"{ "model_list": [
            { "model_name": "zm", "model": "zhipu/glm-4.7-flash", "api_key": "sk" },
            { "model_name": "em", "model": "x/y", "api_key": "sk", "api_base": "http://127.0.0.1:9" },
            { "model_name": "uk", "model": "??/totally-unknown", "api_key": "sk" }
        ] }"#,
    );
    let ctx = ctx_with_loop(&dir);
    h.set_default(&home_str(&dir), "uk", &ctx).unwrap().unwrap();
    assert_eq!(
        read_config_raw(dir.path())["agents"]["defaults"]["llm"],
        "uk",
        "provider 创建失败不能吞掉配置写入"
    );
}

#[cfg(feature = "forge")]
#[test]
fn set_default_syncs_forge_provider_bridge() {
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        r#"{ "model_list": [
            { "model_name": "zm", "model": "zhipu/glm-4.7-flash", "api_key": "sk" }
        ] }"#,
    );
    let forge = Arc::new(nemesis_forge::forge::Forge::new(
        <nemesis_forge::config::ForgeConfig as Default>::default(),
        dir.path().to_path_buf(),
    ));
    // forge 测试自组 ctx（helper 不接 forge 参数，见其注释）。
    let mut ctx = make_ctx(&dir);
    let al = nemesis_agent::r#loop::AgentLoop::new(
        Box::new(SwapProvider),
        nemesis_agent::types::AgentConfig::default(),
    );
    let state = crate::api_handlers::AppState {
        cors_manager: None,
        events_snapshot: None,
        agent_loop: Arc::new(parking_lot::RwLock::new(Some(Arc::new(al)))),
        forge: Some(forge),
        ..(*ctx.state).clone()
    };
    ctx.state = Arc::new(state);
    let h = ModelsHandler::new();
    // 走完 Forge 桥分支不 panic + 配置照常落盘。
    h.set_default(&home_str(&dir), "zm", &ctx).unwrap().unwrap();
    assert_eq!(
        read_config_raw(dir.path())["agents"]["defaults"]["llm"],
        "zm"
    );
}

#[test]
fn real_name_is_trimmed_on_update() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();
    h.update_field(
        &home_str(&dir),
        &serde_json::json!({ "name": "m1", "field": "real_name", "value": "  Qwen3-30B  " }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        read_config_raw(dir.path())["model_list"][0]["real_name"],
        "Qwen3-30B"
    );
}

#[test]
fn catalog_entries_without_key_are_skipped() {
    let _env = models_env_lock();
    if nemesis_config::global().is_some() {
        eprintln!("skip catalog_entries_without_key: process-global ConfigStore installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    // 无 key 条目必须被 read_catalog 跳过，不影响同批合法条目命中。
    write_catalog(
        dir.path(),
        r#"[
            { "context_window": 999 },
            { "key": "qwen/qwen3-30b", "context_window": 131072 }
        ]"#,
    );
    let h = ModelsHandler::new();
    let out = h.list(&home_str(&dir)).unwrap().unwrap();
    let m1 = &out["models"][0];
    assert_eq!(m1["catalog_match"]["context_window"], 131072);
}

// key_source 来源徽标 —— list 必须带 key_source（kind + ref），
// 四种来源各就位，且响应中不泄露明文 key。

/// env:/yaml:/inline/空四种 api_key 形态 → classify_key_source 映射正确，
/// ref 只携带引用名（VAR 名 / alias），绝不携带明文。
#[test]
fn list_key_source_covers_all_four_kinds() {
    let _env = models_env_lock();
    if nemesis_config::global().is_some() {
        eprintln!("skip list_key_source: process-global ConfigStore installed");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        r#"{
          "model_list": [
            { "model_name": "m-env", "model": "a/one", "api_key": "env:ZHIPU_API_KEY" },
            { "model_name": "m-yaml", "model": "a/two", "api_key": "yaml:zhipu" },
            { "model_name": "m-inline", "model": "a/three", "api_key": "sk-plain-secret-9999" },
            { "model_name": "m-none", "model": "a/four", "api_key": "" }
          ]
        }"#,
    );
    let h = ModelsHandler::new();
    let out = h.list(&home_str(&dir)).unwrap().unwrap();
    let models = out["models"].as_array().unwrap();
    assert_eq!(models.len(), 4);

    assert_eq!(models[0]["key_source"]["kind"], "env");
    assert_eq!(models[0]["key_source"]["ref"], "ZHIPU_API_KEY");
    assert_eq!(models[1]["key_source"]["kind"], "yaml");
    assert_eq!(models[1]["key_source"]["ref"], "zhipu");
    assert_eq!(models[2]["key_source"]["kind"], "inline");
    // inline 无引用名；且响应整体不泄露明文（api_key 已 mask）。
    assert_eq!(models[2]["key_source"]["ref"], "");
    assert_eq!(models[3]["key_source"]["kind"], "none");

    let out_str = serde_json::to_string(&out).unwrap();
    assert!(!out_str.contains("sk-plain-secret-9999"));
    // ref 字段不能叫 "reference"（serde rename 钉住 wire 契约）。
    assert!(models[0]["key_source"].get("ref").is_some());
    assert!(models[0]["key_source"].get("reference").is_none());
}

// 回归锁（生产实证）：set_default 运行时热切参数与启动路径同源 ---
//
// 此前直接拿裸 model 字段当 llm_ref/模型名：无斜杠名被 factory 默认
// provider=openai → CodexProvider（POST /responses + 重映射 gpt-5.2，
// 第三方 OpenAI 兼容端点全灭）；带 yaml:/env: 引用的 api_key 被当字面量
// 发送。canonical_swap_params 现在统一走 resolve_model_config（provider
// 前缀化 + 去前缀模型名 + 引用解析 + api_base 默认推断）。

#[test]
fn canonical_swap_params_bare_model_name_gets_provider_prefix() {
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        r#"{ "model_list": [
            { "model_name": "bm", "model": "glm-5.3-flash", "api_key": "GLM", "api_base": "http://127.0.0.1:15721" }
        ] }"#,
    );
    let raw = read_config_raw(dir.path());
    let swap = ModelsHandler::canonical_swap_params(&raw, "bm").unwrap();
    // 裸名按 infer 补前缀 → factory 落 HttpCompat（chat/completions）而非 Codex。
    assert_eq!(swap.llm_ref, "zhipu/glm-5.3-flash");
    assert_eq!(swap.model, "glm-5.3-flash");
    assert_eq!(swap.api_key, "GLM");
    assert_eq!(
        swap.api_base, "http://127.0.0.1:15721",
        "显式 api_base 原样保留"
    );
    assert_eq!(swap.protocol, "", "条目未写 protocol → 空 = 自动推断");
}

#[test]
fn canonical_swap_params_prefixed_model_strips_provider() {
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        r#"{ "model_list": [
            { "model_name": "pm", "model": "deepseek/deepseek-v4-flash", "api_key": "sk" }
        ] }"#,
    );
    let raw = read_config_raw(dir.path());
    let swap = ModelsHandler::canonical_swap_params(&raw, "pm").unwrap();
    assert_eq!(swap.llm_ref, "deepseek/deepseek-v4-flash");
    // 请求体模型名必须是去前缀形态（与启动路径同源），不是 "deepseek/..."。
    assert_eq!(swap.model, "deepseek-v4-flash");
    assert_eq!(
        swap.api_base, "https://api.deepseek.com/v1",
        "api_base 空时按 provider 推断默认 base"
    );
}

#[test]
fn canonical_swap_params_passes_explicit_protocol() {
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        r#"{ "model_list": [
            { "model_name": "glm", "model": "glm-5.3-flash", "api_key": "GLM", "api_base": "http://127.0.0.1:15721", "protocol": " Claude " }
        ] }"#,
    );
    let raw = read_config_raw(dir.path());
    let swap = ModelsHandler::canonical_swap_params(&raw, "glm").unwrap();
    // 显式协议归一（trim+lowercase）透传——LLM 协议选择器的核心链路。
    assert_eq!(swap.protocol, "claude");
    // provider 前缀推断照旧（glm→zhipu），protocol 只钉 wire 协议。
    assert_eq!(swap.llm_ref, "zhipu/glm-5.3-flash");
}

#[test]
fn canonical_swap_params_unknown_name_errors_loud() {
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        r#"{ "model_list": [
            { "model_name": "bm", "model": "glm-5.3-flash", "api_key": "GLM" }
        ] }"#,
    );
    let raw = read_config_raw(dir.path());
    let err = ModelsHandler::canonical_swap_params(&raw, "nope").unwrap_err();
    assert!(err.contains("nope"), "got: {err}");
}

// LLM 协议选择器：add / update_field 的 protocol 契约 ---

#[tokio::test]
async fn add_persists_protocol_and_normalizes_alias() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    // claude 别名归一为 anthropic。
    h.add(
        &home_str(&dir),
        &serde_json::json!({
            "name": "glm", "model": "glm-5.3-flash", "key": "GLM",
            "base_url": "http://127.0.0.1:15721", "protocol": "claude"
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let new = read_config_raw(dir.path())["model_list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model_name"] == "glm")
        .unwrap()
        .clone();
    assert_eq!(new["protocol"], "anthropic", "claude 别名必须归一");
    // 兄弟条目不被塞 protocol 键。
    assert!(
        read_config_raw(dir.path())["model_list"][0]
            .get("protocol")
            .is_none()
    );
}

#[tokio::test]
async fn add_without_protocol_stays_empty_and_invalid_rejected() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    // 缺省 = 自动推断（空串落盘，与其他默认空字段一致）。
    h.add(
        &home_str(&dir),
        &serde_json::json!({ "name": "auto1", "model": "zhipu/glm-4.7", "key": "k",
            "base_url": "http://127.0.0.1:1" }),
    )
    .await
    .unwrap()
    .unwrap();
    let new = read_config_raw(dir.path())["model_list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model_name"] == "auto1")
        .unwrap()
        .clone();
    assert_eq!(new["protocol"], "");

    // 未知值 loud 拒绝，不落盘。
    let err = h
        .add(
            &home_str(&dir),
            &serde_json::json!({ "name": "bad", "model": "x/y", "key": "k", "protocol": "grpc" }),
        )
        .await
        .unwrap_err();
    assert!(err.contains("grpc"), "got: {err}");
    assert!(
        read_config_raw(dir.path())["model_list"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["model_name"] != "bad")
    );
}

// BUG-20261210-017：add 面 proxy/api_base 写入闸（与 update_field 两臂同源）---

#[tokio::test]
async fn add_rejects_unsupported_proxy_scheme_loud() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    // socks://（BUG-20261114-064 除名 scheme）写入期 loud 拒绝，不落盘。
    let err = h
        .add(
            &home_str(&dir),
            &serde_json::json!({
                "name": "px1", "model": "zhipu/glm-4.7", "key": "k",
                "base_url": "http://127.0.0.1:1", "proxy": "socks://legacy:1080"
            }),
        )
        .await
        .unwrap_err();
    assert!(err.contains("proxy must start with"), "got: {err}");
    assert!(
        read_config_raw(dir.path())["model_list"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["model_name"] != "px1"),
        "拒绝不落盘"
    );
}

#[tokio::test]
async fn add_rejects_non_http_api_base_loud() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    // 非 http(s):// 端点写入期 loud 拒绝（不拖到首轮 LLM 调用晚失败）。
    let err = h
        .add(
            &home_str(&dir),
            &serde_json::json!({
                "name": "px2", "model": "zhipu/glm-4.7", "key": "k",
                "base_url": "localhost:8080/v1"
            }),
        )
        .await
        .unwrap_err();
    assert!(err.contains("api_base must start with"), "got: {err}");
    assert!(
        read_config_raw(dir.path())["model_list"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["model_name"] != "px2"),
        "拒绝不落盘"
    );
}

#[tokio::test]
async fn add_accepts_valid_proxy_and_base_and_trims() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    h.add(
        &home_str(&dir),
        &serde_json::json!({
            "name": "px3", "model": "zhipu/glm-4.7", "key": "k",
            "base_url": "  http://127.0.0.1:1/v1  ",
            "proxy": "  socks5://127.0.0.1:1080  "
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let e = read_config_raw(dir.path())["model_list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model_name"] == "px3")
        .unwrap()
        .clone();
    assert_eq!(e["api_base"], "http://127.0.0.1:1/v1");
    assert_eq!(e["proxy"], "socks5://127.0.0.1:1080");
}

// per-model 流式开关（stream 键）：add / update_field 契约 ---

#[tokio::test]
async fn add_persists_stream_and_rejects_invalid() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    // true 别名归一为 yes 落盘。
    h.add(
        &home_str(&dir),
        &serde_json::json!({
            "name": "s1", "model": "test/testai-1.1", "key": "k", "stream": "true",
            "base_url": "http://127.0.0.1:1"
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let new = read_config_raw(dir.path())["model_list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model_name"] == "s1")
        .unwrap()
        .clone();
    assert_eq!(new["stream"], "yes", "true 别名必须归一为 yes");

    // 缺省不写 stream 键（= auto，与 CLI 不传 --stream 同形）。
    assert!(
        read_config_raw(dir.path())["model_list"][0]
            .get("stream")
            .is_none(),
        "兄弟条目不得被塞 stream 键"
    );

    // 非法值 loud 拒绝，不落盘。
    let err = h
        .add(
            &home_str(&dir),
            &serde_json::json!({ "name": "bad", "model": "x/y", "key": "k", "stream": "maybe" }),
        )
        .await
        .unwrap_err();
    assert!(err.contains("Invalid stream"), "got: {err}");
    assert!(
        read_config_raw(dir.path())["model_list"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["model_name"] != "bad")
    );
}

#[test]
fn update_field_stream_normalization_and_reset() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();
    let home = home_str(&dir);

    // 大写 YES 归一为 yes；no 直写。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "stream", "value": "YES" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        read_config_raw(dir.path())["model_list"][0]["stream"],
        "yes"
    );

    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "stream", "value": "no" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(read_config_raw(dir.path())["model_list"][0]["stream"], "no");

    // auto / 空串 = 清除（写空串 = 跟随 lane 默认）。
    for reset in ["auto", ""] {
        h.update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "stream", "value": reset }),
            &make_ctx(&dir),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            read_config_raw(dir.path())["model_list"][0]["stream"],
            "",
            "reset value '{reset}' 必须落空串"
        );
    }

    // 非法值 loud 拒绝，文件保持原值。
    let err = h
        .update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "stream", "value": "sometimes" }),
            &make_ctx(&dir),
        )
        .unwrap_err();
    assert!(err.contains("Invalid stream"), "got: {err}");
    assert_eq!(read_config_raw(dir.path())["model_list"][0]["stream"], "");

    // list 透传：stream 以 raw extra 形态回读（空串原样，非 null）。
    let out = h.list(&home).unwrap().unwrap();
    let m1 = out["models"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model_name"] == "m1")
        .unwrap();
    assert_eq!(m1["stream"], "", "list 必须透传 stream extra");
}

#[test]
fn update_field_protocol_set_clear_alias_and_reject() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    // 设（走别名）。
    h.update_field(
        &home_str(&dir),
        &serde_json::json!({ "name": "m1", "field": "protocol", "value": "Claude" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        read_config_raw(dir.path())["model_list"][0]["protocol"],
        "anthropic"
    );

    // 清除（空串 = 自动推断）。
    h.update_field(
        &home_str(&dir),
        &serde_json::json!({ "name": "m1", "field": "protocol", "value": "" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(read_config_raw(dir.path())["model_list"][0]["protocol"], "");

    // 未知值 loud 拒绝 + 错误信息带值集。
    let err = h
        .update_field(
            &home_str(&dir),
            &serde_json::json!({ "name": "m1", "field": "protocol", "value": "grpc" }),
            &make_ctx(&dir),
        )
        .unwrap_err();
    assert!(
        err.contains("grpc") && err.contains("responses"),
        "got: {err}"
    );

    // 兄弟 extra 在 protocol 写入后仍然完好。
    assert_eq!(
        read_config_raw(dir.path())["model_list"][0]["real_name"],
        "Qwen3-30B"
    );
}

// ============================================================
// 统一默认槽联动（方案A）：set_default / update_field(protocol|
// proxy 命中当前默认) 是唯一 chokepoint，必须写
// nemesis_providers::default_slot——集群 loop / workflow 引擎 / guardian
// judge / SSE·persona 的 default_following wrapper 经槽跟随热切。
// 槽是进程级单例，本测试二进制内多个 set_default 测试并行运行会互踩槽值
// 这里只做「槽被写」的弱断言；委派/钉扎/恢复的行为级矩阵在
// nemesis-providers 的 default_slot/tests.rs（独立测试二进制，无互踩）。
// ============================================================

#[test]
fn set_default_writes_default_slot() {
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        r#"{ "model_list": [
            { "model_name": "zm", "model": "zhipu/glm-4.7-flash", "api_key": "sk" }
        ] }"#,
    );
    let h = ModelsHandler::new();
    let ctx = make_ctx(&dir);

    h.set_default(&home_str(&dir), "zm", &ctx).unwrap().unwrap();
    assert!(
        nemesis_providers::default_slot::current().is_some(),
        "set_default 必须写统一默认槽（wrapper 消费者靠它跟随热切）"
    );
}

/// 热切钩子（update_field protocol/proxy 命中默认模型）必须用命中条目的
/// model_name 解析：若把调用方 name（此处是无斜杠的 model 串）直接传给
/// resolve_model_config，会走推断臂拿到**合成 resolution**（openai 默认
/// base + 空 key，不带本条目配置）→ 坏 provider 进统一槽。判据用
/// api_base：条目解析得显式 base，推断臂得 openai 默认 base。
#[test]
fn update_field_proxy_swap_resolves_by_entry_model_name() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        r#"{ "agents": { "defaults": { "llm": "dm" } }, "model_list": [
            { "model_name": "dm", "model": "gpt-x", "api_key": "sk", "api_base": "http://127.0.0.1:9" }
        ] }"#,
    );
    let h = ModelsHandler::new();
    let ctx = make_ctx(&dir);

    h.update_field(
        &home_str(&dir),
        &serde_json::json!({ "name": "gpt-x", "field": "proxy", "value": "" }),
        &ctx,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        *ctx.state.model_base.lock(),
        "http://127.0.0.1:9",
        "热切必须按条目自身配置解析，而非推断臂合成值"
    );
}

/// stream 与 protocol/proxy 同为构造期消费——update_field 改默认模型的
/// stream 必须触发热切（provider 带 stream_mode 重建进统一槽），不能只落盘
/// 等重启。判据用 model_name 槽：初始 "test-model"，swap 跑过即刷成命中
/// 条目的 model_name（"dm"）；非默认条目改 stream 不触发热切，槽保持不动。
#[test]
fn update_field_stream_swap_fires_for_default_entry() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        r#"{ "agents": { "defaults": { "llm": "dm" } }, "model_list": [
            { "model_name": "dm", "model": "gpt-x", "api_key": "sk", "api_base": "http://127.0.0.1:9" },
            { "model_name": "other", "model": "zhipu/glm-4.7", "api_key": "sk2" }
        ] }"#,
    );
    let h = ModelsHandler::new();

    // 默认条目改 stream：热切触发，槽刷新为命中条目解析后的实际模型 ID
    // （canonical 口径：resolution.model_name = 去前缀 model 字段，非别名；
    // 槽初值 "test-model" 被刷掉即证明 swap 跑过）。
    let ctx = make_ctx(&dir);
    h.update_field(
        &home_str(&dir),
        &serde_json::json!({ "name": "dm", "field": "stream", "value": "yes" }),
        &ctx,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        *ctx.state.model_name.lock(),
        "gpt-x",
        "改默认模型 stream 必须触发热切（构造期消费字段）——槽刷成解析后实际模型 ID"
    );
    // 落盘同时发生（归一值）。
    assert_eq!(
        read_config_raw(dir.path())["model_list"][0]["stream"],
        "yes",
        "热切不得替代落盘"
    );

    // 非默认条目改 stream：只落盘，不触发热切（槽保持初值）。
    let ctx2 = make_ctx(&dir);
    h.update_field(
        &home_str(&dir),
        &serde_json::json!({ "name": "other", "field": "stream", "value": "no" }),
        &ctx2,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        *ctx2.state.model_name.lock(),
        "test-model",
        "非默认条目改 stream 不得触发热切"
    );
    assert_eq!(
        read_config_raw(dir.path())["model_list"][1]["stream"],
        "no",
        "非默认条目仍要落盘"
    );
}

// BUG-20261128-016 红证：交互探针（models.test / models.probe_effort）是
// 真实 LLM 请求（8 题探针族），急停（estop）期间必须冻结。
#[tokio::test]
async fn models_test_frozen_under_estop() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    estop.trigger();
    let ctx = make_ctx_with_estop(&dir, Some(estop));
    let err = ModelsHandler::new()
        .handle_cmd("test", Some(serde_json::json!({ "name": "m1" })), &ctx)
        .await
        .unwrap_err();
    assert!(err.contains("急停"), "err: {err}");
}

#[tokio::test]
async fn models_probe_effort_frozen_under_estop() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let estop = Arc::new(nemesis_agent::estop::EstopState::new());
    estop.trigger();
    let ctx = make_ctx_with_estop(&dir, Some(estop));
    let err = ModelsHandler::new()
        .handle_cmd(
            "probe_effort",
            Some(serde_json::json!({ "name": "m1" })),
            &ctx,
        )
        .await
        .unwrap_err();
    assert!(err.contains("急停"), "err: {err}");
}

/// （BUG-20261201-139 入口补齐）：update_field vision 臂——yes/no 宽容形态
/// 归一落盘（User 钉死）；auto/空串/null = 清除移键（Null 哨兵，不写 null
/// 字节垃圾）；非法值 loud 拒绝文件不动；未知字段报错清单含 vision
/// （可发现性）。
#[test]
fn update_field_vision_pin_set_clear_reject() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();
    let home = home_str(&dir);
    let m1 = || read_config_raw(dir.path())["model_list"][0].clone();

    // 大写 NO 归一为 no 落盘（读取链 User 钉死采信）。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "vision", "value": "NO" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(m1()["vision"], "no");

    // JSON 布尔 true 别名归一为 yes。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "vision", "value": true }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(m1()["vision"], "yes", "布尔 true 必须归一为 yes");

    // auto = 清除 → 键被移除（Null 哨兵移键，不写 `"vision": null`）。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "vision", "value": "auto" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert!(m1().get("vision").is_none(), "auto 清除必须移键");

    // 空串与 JSON null 同样清除移键。
    for clear in [serde_json::json!(""), serde_json::json!(null)] {
        h.update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "vision", "value": "yes" }),
            &make_ctx(&dir),
        )
        .unwrap()
        .unwrap();
        h.update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "vision", "value": clear }),
            &make_ctx(&dir),
        )
        .unwrap()
        .unwrap();
        assert!(
            m1().get("vision").is_none(),
            "清除值 {clear} 必须移键而非写 null"
        );
    }

    // 非法值 loud 拒（垃圾串 / 非字符串非布尔类型），文件不动。
    for bad in [serde_json::json!("maybe"), serde_json::json!(42)] {
        h.update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "vision", "value": "yes" }),
            &make_ctx(&dir),
        )
        .unwrap()
        .unwrap();
        let err = h
            .update_field(
                &home,
                &serde_json::json!({ "name": "m1", "field": "vision", "value": bad }),
                &make_ctx(&dir),
            )
            .unwrap_err();
        assert!(
            err.contains("invalid vision"),
            "非法值须 loud 拒，got: {err}"
        );
        assert_eq!(m1()["vision"], "yes", "非法值拒绝后文件必须保持原值");
    }

    // 未知字段报错清单含 vision（可发现性）。
    let err = h
        .update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "no_such_field", "value": 1 }),
            &make_ctx(&dir),
        )
        .unwrap_err();
    assert!(
        err.contains("vision"),
        "未知字段错误须列出 vision，got: {err}"
    );
}

/// （BUG-20261201-139 入口补齐）：models.add vision 键条件写入——true 别名
/// 归一 yes 落盘 / 缺省不写键走解析链 / 非法值 loud 拒绝不落盘。
#[tokio::test]
async fn add_persists_vision_and_rejects_invalid() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    // "no" 直接落盘（规范形）。
    h.add(
        &home_str(&dir),
        &serde_json::json!({
            "name": "v1", "model": "test/testai-1.1", "key": "k", "vision": "no",
            "base_url": "http://127.0.0.1:1"
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let new = read_config_raw(dir.path())["model_list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model_name"] == "v1")
        .unwrap()
        .clone();
    assert_eq!(new["vision"], "no");

    // true 别名归一为 yes。
    h.add(
        &home_str(&dir),
        &serde_json::json!({
            "name": "v2", "model": "test/testai-1.1", "key": "k", "vision": true,
            "base_url": "http://127.0.0.1:1"
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let new2 = read_config_raw(dir.path())["model_list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model_name"] == "v2")
        .unwrap()
        .clone();
    assert_eq!(new2["vision"], "yes", "布尔 true 必须归一为 yes");

    // 缺省不写 vision 键（走探针/名字/默认放行解析链）。
    assert!(
        read_config_raw(dir.path())["model_list"][0]
            .get("vision")
            .is_none(),
        "兄弟条目不得被塞 vision 键"
    );

    // 非法值 loud 拒绝，不落盘。
    let err = h
        .add(
            &home_str(&dir),
            &serde_json::json!({ "name": "badv", "model": "x/y", "key": "k", "vision": "sometimes" }),
        )
        .await
        .unwrap_err();
    assert!(err.contains("invalid vision"), "got: {err}");
    assert!(
        read_config_raw(dir.path())["model_list"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["model_name"] != "badv")
    );
}

/// （BUG-20261210-015 入口补齐）：update_field data_class 臂——三值宽容形态
/// 归一 canonical 小写落盘；auto/空串/null = 清除移键（Null 哨兵，不写 null
/// 字节垃圾 = 不设限）；非法值 loud 拒绝文件不动（typo 不得把「设闸」钉成
/// 「放行」）。compliance 门控（写入路径同闸，裁剪态 loud 拒绝由 cfg 分支
/// 承担，断言态只对 compliance 构建有意义）。
#[cfg(feature = "compliance")]
#[test]
fn update_field_data_class_set_clear_reject() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();
    let home = home_str(&dir);
    let m1 = || read_config_raw(dir.path())["model_list"][0].clone();

    // 大写 INTERNAL 归一 internal 落盘；trim + 大小写折叠。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "data_class", "value": "INTERNAL" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(m1()["data_class"], "internal");
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "data_class", "value": " Sensitive " }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(m1()["data_class"], "sensitive");

    // auto = 清除 → 键被移除（Null 哨兵移键，不写 `"data_class": null`）。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "data_class", "value": "auto" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert!(m1().get("data_class").is_none(), "auto 清除必须移键");

    // 空串与 JSON null 同样清除移键。
    for clear in [serde_json::json!(""), serde_json::json!(null)] {
        h.update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "data_class", "value": "public" }),
            &make_ctx(&dir),
        )
        .unwrap()
        .unwrap();
        h.update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "data_class", "value": clear }),
            &make_ctx(&dir),
        )
        .unwrap()
        .unwrap();
        assert!(
            m1().get("data_class").is_none(),
            "清除值 {clear} 必须移键而非写 null"
        );
    }

    // 非法值 loud 拒（未知档位 / 非字符串类型），文件不动。
    for bad in [serde_json::json!("top-secret"), serde_json::json!(42)] {
        h.update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "data_class", "value": "public" }),
            &make_ctx(&dir),
        )
        .unwrap()
        .unwrap();
        let err = h
            .update_field(
                &home,
                &serde_json::json!({ "name": "m1", "field": "data_class", "value": bad }),
                &make_ctx(&dir),
            )
            .unwrap_err();
        assert!(
            err.contains("unknown data_class") || err.contains("invalid data_class"),
            "非法值须 loud 拒，got: {err}"
        );
        assert_eq!(m1()["data_class"], "public", "非法值拒绝后文件必须保持原值");
    }

    // 未知字段报错清单含 data_class 与 region（可发现性）。
    let err = h
        .update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "no_such_field", "value": 1 }),
            &make_ctx(&dir),
        )
        .unwrap_err();
    assert!(
        err.contains("data_class") && err.contains("region"),
        "未知字段错误须列出 data_class/region，got: {err}"
    );
}

/// （BUG-20261210-015 入口补齐）：update_field region 臂——自由文本 trim 落盘
/// （无值集约束，允许集比对在 residency 闸内）；空串/null = 清除移键（未申报
/// 形态）；非字符串 loud 拒绝文件不动。compliance 门控同上。
#[cfg(feature = "compliance")]
#[test]
fn update_field_region_trim_clear_reject() {
    let _env = models_env_lock();
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();
    let home = home_str(&dir);
    let m1 = || read_config_raw(dir.path())["model_list"][0].clone();

    // trim 落盘，大小写原样保留（比对在闸内做）。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "region", "value": "  cn  " }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    assert_eq!(m1()["region"], "cn");

    // 空串与 JSON null 清除移键（未申报形态）。
    for clear in [
        serde_json::json!(""),
        serde_json::json!(null),
        serde_json::json!("   "),
    ] {
        h.update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "region", "value": "eu" }),
            &make_ctx(&dir),
        )
        .unwrap()
        .unwrap();
        h.update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "region", "value": clear }),
            &make_ctx(&dir),
        )
        .unwrap()
        .unwrap();
        assert!(
            m1().get("region").is_none(),
            "清除值 {clear} 必须移键而非写 null"
        );
    }

    // 非字符串 loud 拒，文件不动。
    h.update_field(
        &home,
        &serde_json::json!({ "name": "m1", "field": "region", "value": "cn" }),
        &make_ctx(&dir),
    )
    .unwrap()
    .unwrap();
    let err = h
        .update_field(
            &home,
            &serde_json::json!({ "name": "m1", "field": "region", "value": 42 }),
            &make_ctx(&dir),
        )
        .unwrap_err();
    assert!(err.contains("invalid region"), "got: {err}");
    assert_eq!(m1()["region"], "cn", "非法值拒绝后文件必须保持原值");
}

/// （BUG-20261210-015 入口补齐）：models.add data_class/region 键条件写入
/// ——宽容形态归一落盘 / 缺省不写键 = 未声明 / 非法值 loud 拒绝不落盘。
/// compliance 门控同上。
#[cfg(feature = "compliance")]
#[tokio::test]
async fn add_persists_data_class_and_region() {
    let dir = tempfile::tempdir().unwrap();
    write_config(dir.path(), SEED);
    let h = ModelsHandler::new();

    h.add(
        &home_str(&dir),
        &serde_json::json!({
            "name": "dc1", "model": "test/testai-1.1", "key": "k",
            "data_class": "INTERNAL", "region": "  cn  ",
            "base_url": "http://127.0.0.1:1"
        }),
    )
    .await
    .unwrap()
    .unwrap();
    let new = read_config_raw(dir.path())["model_list"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["model_name"] == "dc1")
        .unwrap()
        .clone();
    assert_eq!(new["data_class"], "internal", "宽容形态归一 canonical 小写");
    assert_eq!(new["region"], "cn", "trim 落盘");

    // 缺省不写键（data_class = 不设限 / region = 未申报语义）。
    assert!(
        read_config_raw(dir.path())["model_list"][0]
            .get("data_class")
            .is_none(),
        "兄弟条目不得被塞 data_class 键"
    );
    assert!(
        read_config_raw(dir.path())["model_list"][0]
            .get("region")
            .is_none(),
        "兄弟条目不得被塞 region 键"
    );

    // 非法值 loud 拒绝，不落盘。
    let err = h
        .add(
            &home_str(&dir),
            &serde_json::json!({ "name": "baddc", "model": "x/y", "key": "k", "data_class": "top-secret" }),
        )
        .await
        .unwrap_err();
    assert!(err.contains("unknown data_class"), "got: {err}");
    assert!(
        read_config_raw(dir.path())["model_list"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["model_name"] != "baddc")
    );

    // list 投影：已声明条目带键，未声明条目 null。
    let listed = h.list(&home_str(&dir)).unwrap().unwrap();
    let rows = listed["models"].as_array().unwrap();
    let dc1 = rows
        .iter()
        .find(|m| m["model_name"] == "dc1")
        .unwrap()
        .clone();
    assert_eq!(dc1["data_class"], "internal");
    assert_eq!(dc1["region"], "cn");
    let m1row = rows.iter().find(|m| m["model_name"] == "m1").unwrap();
    assert!(m1row["data_class"].is_null(), "未声明条目投影 null");
    assert!(m1row["region"].is_null(), "未声明条目投影 null");
}

/// BUG-20261204-029：同名条目 raw extras 索引必须首条优先——typed 面
/// （find_model_by_name）按数组序取首条，raw 面此前末条 insert 覆盖，
/// 属性编辑器显示与 effort probe 判定会读到另一条目的键（手编 config
/// 同名两条无闸，劈半读）。
#[test]
fn read_raw_model_entries_duplicate_name_takes_first() {
    let _env = models_env_lock();
    let dir = tempfile::tempdir().unwrap();
    write_config(
        dir.path(),
        r#"{
  "model_list": [
    {
      "model_name": "dup",
      "model": "v/first",
      "api_key": "k1",
      "model_tier": "mini",
      "real_name": "First"
    },
    {
      "model_name": "dup",
      "model": "v/second",
      "api_key": "k2"
    },
    {
      "model_name": "solo",
      "model": "v/solo",
      "api_key": "k3",
      "custom_note": "keep"
    }
  ]
}"#,
    );
    let map = read_raw_model_entries(&home_str(&dir)).expect("config readable");
    let dup = map.get("dup").expect("dup indexed");
    assert_eq!(
        dup["model"], "v/first",
        "同名条目 raw extras 必须取首条（与 find_model_by_name 数组序对齐）"
    );
    assert_eq!(dup["model_tier"], "mini");
    assert_eq!(dup["real_name"], "First");
    assert_eq!(dup["api_key"], "k1", "整条目投影取首条，字段不得混拼");
    // 唯一名字条目不受影响。
    assert_eq!(map.get("solo").unwrap()["custom_note"], "keep");
}

// ---- BUG-20261206-085：env 钉住默认引用的删除守卫 ----

/// env 钉住的默认条目：文件键改指他人也删不得（is_default 按 env 解析），
/// 拒绝信息点名 env 键；非钉住条目照常删。
#[test]
fn delete_env_pinned_default_refused_even_if_file_points_elsewhere() {
    let _env = models_env_lock();
    let _pin = EnvPinGuard;
    models_env_clear();
    let dir = tempfile::tempdir().unwrap();
    // 文件默认 = m2；env 钉住 m1。
    let mut v: serde_json::Value = serde_json::from_str(SEED).unwrap();
    v["agents"]["defaults"]["llm"] = serde_json::json!("m2");
    std::fs::write(
        dir.path().join("config.json"),
        serde_json::to_string_pretty(&v).unwrap(),
    )
    .unwrap();
    // SAFETY: env 写窗口由 MODELS_ENV_LOCK 串行化。
    unsafe {
        std::env::set_var("NEMESISBOT_AGENTS_DEFAULTS_LLM", "m1");
    }
    let h = ModelsHandler::new();
    let err = h.delete(&home_str(&dir), "m1").unwrap_err();
    assert!(
        err.contains("NEMESISBOT_AGENTS_DEFAULTS_LLM"),
        "拒绝信息必须点名 env 键: {err}"
    );
    assert_eq!(
        read_config_raw(dir.path())["model_list"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "不落盘"
    );
    // 非钉住条目照常删。
    h.delete(&home_str(&dir), "m2").unwrap().unwrap();
    assert_eq!(
        read_config_raw(dir.path())["model_list"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
