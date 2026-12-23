//! 项目会话独立配置批（2026-12-19）回归锁：分层装载与字段级合并。
//!
//! 覆盖：overlay 缺席零漂移 / 标量覆盖与主档兜底 / model_list 按名 upsert /
//! 其余数组整体替换 / 对象深合并 / per-model extra 透传 / 坏 overlay
//! fail-closed / merge_config_values 纯函数语义。

use nemesis_config::{Config, load_config, load_config_layered, merge_config_values};
use serde_json::{Value, json};

fn write_file(dir: &std::path::Path, name: &str, content: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, content).expect("write config file");
    path
}

fn serialize(cfg: &Config) -> Value {
    serde_json::to_value(cfg).expect("Config serializes")
}

#[test]
fn overlay_none_matches_load_config_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_file(
        dir.path(),
        "config.json",
        r#"{"agents":{"defaults":{"max_tool_iterations":50}}}"#,
    );
    let plain = load_config(&path).expect("plain load");
    let layered = load_config_layered(&path, None).expect("layered load");
    assert_eq!(serialize(&plain), serialize(&layered), "None = 零漂移");
}

#[test]
fn overlay_file_missing_matches_load_config_exactly() {
    let dir = tempfile::tempdir().unwrap();
    let path = write_file(
        dir.path(),
        "config.json",
        r#"{"agents":{"hidden_tools":["a"]}}"#,
    );
    let plain = load_config(&path).unwrap();
    let layered =
        load_config_layered(&path, Some(&dir.path().join("absent.json"))).expect("layered load");
    assert_eq!(serialize(&plain), serialize(&layered), "文件缺席 = 零漂移");
}

#[test]
fn overlay_scalar_wins_and_base_sibling_survives() {
    let dir = tempfile::tempdir().unwrap();
    let base = write_file(
        dir.path(),
        "config.json",
        r#"{"agents":{"defaults":{"max_tool_iterations":50,"queue_size":8}}}"#,
    );
    let overlay = write_file(
        dir.path(),
        "overlay.json",
        r#"{"agents":{"defaults":{"max_tool_iterations":7}}}"#,
    );
    let cfg = load_config_layered(&base, Some(&overlay)).expect("layered load");
    assert_eq!(cfg.agents.defaults.max_tool_iterations, 7, "覆盖方胜出");
    assert_eq!(cfg.agents.defaults.queue_size, 8, "主档兄弟键保留");
}

#[test]
fn overlay_other_arrays_replaced_wholesale() {
    let dir = tempfile::tempdir().unwrap();
    let base = write_file(
        dir.path(),
        "config.json",
        r#"{"agents":{"hidden_tools":["a","b"]}}"#,
    );
    let overlay = write_file(
        dir.path(),
        "overlay.json",
        r#"{"agents":{"hidden_tools":["c"]}}"#,
    );
    let cfg = load_config_layered(&base, Some(&overlay)).unwrap();
    assert_eq!(
        cfg.agents.hidden_tools,
        vec!["c".to_string()],
        "数组整体替换"
    );
}

#[test]
fn model_list_upsert_replaces_same_name_and_appends_new() {
    let dir = tempfile::tempdir().unwrap();
    let base = write_file(
        dir.path(),
        "config.json",
        r#"{"model_list":[
            {"model":"m1","api_base":"http://b1"},
            {"model":"m2","api_base":"http://b2"}
        ]}"#,
    );
    let overlay = write_file(
        dir.path(),
        "overlay.json",
        r#"{"model_list":[
            {"model":"m1","api_base":"http://b9"},
            {"model":"m3","api_base":"http://b3"}
        ]}"#,
    );
    let cfg = load_config_layered(&base, Some(&overlay)).unwrap();
    let names: Vec<&str> = cfg.model_list.iter().map(|m| m.model.as_str()).collect();
    assert_eq!(names, vec!["m1", "m2", "m3"], "同名原位替换、新名尾部追加");
    assert_eq!(
        cfg.model_list[0].api_base, "http://b9",
        "同名条目整条替换（覆盖方 api_base 生效）"
    );
    assert_eq!(cfg.model_list[1].api_base, "http://b2", "未提及条目不动");
}

#[test]
fn model_list_per_model_extra_keys_survive_typed_parse() {
    let dir = tempfile::tempdir().unwrap();
    let base = write_file(
        dir.path(),
        "config.json",
        r#"{"model_list":[{"model":"m1","api_base":"http://b1"}]}"#,
    );
    let overlay = write_file(
        dir.path(),
        "overlay.json",
        r#"{"model_list":[{"model":"m1","model_tier":"mini","vision":"yes"}]}"#,
    );
    let cfg = load_config_layered(&base, Some(&overlay)).unwrap();
    assert_eq!(cfg.model_list.len(), 1);
    assert_eq!(
        cfg.model_list[0]
            .extra
            .get("model_tier")
            .and_then(|v| v.as_str()),
        Some("mini"),
        "per-model 未类型化键经 flatten extra 透传"
    );
    assert_eq!(
        cfg.model_list[0]
            .extra
            .get("vision")
            .and_then(|v| v.as_str()),
        Some("yes")
    );
}

#[test]
fn overlay_without_base_file_merges_onto_fallback_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let overlay = write_file(
        dir.path(),
        "overlay.json",
        r#"{"agents":{"defaults":{"max_tool_iterations":9}}}"#,
    );
    let cfg = load_config_layered(&dir.path().join("absent.json"), Some(&overlay)).expect("loads");
    assert_eq!(
        cfg.agents.defaults.max_tool_iterations, 9,
        "主档缺席 = embedded/hardcoded 默认为基，overlay 照常生效"
    );
}

#[test]
fn malformed_overlay_fails_closed_with_path() {
    let dir = tempfile::tempdir().unwrap();
    let base = write_file(dir.path(), "config.json", r#"{"agents":{}}"#);
    let broken = write_file(dir.path(), "broken.json", "{not json");
    let err = load_config_layered(&base, Some(&broken)).unwrap_err();
    assert!(
        format!("{err}").contains("broken.json"),
        "错误信息必须带覆盖档路径（装配失败自描述）: {err}"
    );
    let array_doc = write_file(dir.path(), "array.json", "[]");
    assert!(
        load_config_layered(&base, Some(&array_doc)).is_err(),
        "非 object 覆盖档 loud 拒绝（BUG-20261120-030 同族）"
    );
}

#[test]
fn pure_merge_scalar_null_and_deep_semantics() {
    let mut base = json!({
        "a": {"x": 1, "y": 2},
        "b": "keep",
        "n": "replaced-by-null"
    });
    let overlay = json!({
        "a": {"x": 9},
        "n": null
    });
    merge_config_values(&mut base, &overlay);
    assert_eq!(base, json!({"a": {"x": 9, "y": 2}, "b": "keep", "n": null}));
}

#[test]
fn pure_merge_type_mismatch_overlay_wins() {
    let mut base = json!({"a": {"x": 1}});
    let overlay = json!({"a": "scalar-now"});
    merge_config_values(&mut base, &overlay);
    assert_eq!(
        base,
        json!({"a": "scalar-now"}),
        "类型不一致 = overlay 胜出"
    );
}

#[test]
fn pure_merge_model_list_shape_mismatch_replaces_wholesale() {
    let mut base = json!({"model_list": [{"model": "m1"}]});
    let overlay = json!({"model_list": "not-an-array"});
    merge_config_values(&mut base, &overlay);
    assert_eq!(
        base,
        json!({"model_list": "not-an-array"}),
        "覆盖档 model_list 非数组 = 整体替换（诚实降级不猜）"
    );
}

#[test]
fn pure_merge_model_list_entries_without_name_append() {
    let mut base = json!({"model_list": [{"model": "m1"}, {"api_base": "no-name"}]});
    let overlay =
        json!({"model_list": [{"model": "m1", "api_base": "x"}, {"api_base": "also-no-name"}]});
    merge_config_values(&mut base, &overlay);
    assert_eq!(
        base,
        json!({"model_list": [
            {"model": "m1", "api_base": "x"},
            {"api_base": "no-name"},
            {"api_base": "also-no-name"}
        ]}),
        "缺 model 名条目不参与匹配：overlay 侧按追加处理"
    );
}
